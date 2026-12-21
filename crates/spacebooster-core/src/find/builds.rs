//! Project builds: build outputs and installed dependencies, one group per
//! project, dated by when the project was last worked on.
//!
//! - Projects are found by their manifests under the home folder and the usual project folders.
//!   A git root holding several manifests (a monorepo) is one project.
//! - "Last worked on" comes from git (`.git/HEAD`, `index`, `logs/HEAD`), else the newest source
//!   file, else the manifest — never from the build outputs themselves, which builds touch.
//! - Every artefact goes to quarantine. Rebuilt exactly from a lockfile → SAFE; installed
//!   without a lockfile → one level up, with a note; virtualenvs need their own tick.
//! - A project a running program has open (its working folder is inside) is left alone.

use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use jwalk::{Parallelism, WalkDir};

use super::{
    engine::Scan,
    fsinfo,
    layout::TargetOs,
    model::{
        Action, FileType, Finding, FindingKind, Group, Icon, Msg, OsCommand, RiskLevel, Section, UsedSource,
    },
};

/// One kind of artefact folder.
struct Art {
    /// The folder name; a trailing `*` matches a prefix (`cmake-build-*`).
    dir: &'static str,
    risk: RiskLevel,
    /// When any of these sits next to the manifest the folder comes back exactly; without one
    /// it goes one risk level up. Empty: not installed from a lockfile.
    locks: &'static [&'static str],
    /// How it comes back, as a command or menu (not translated).
    how: &'static str,
}

const fn art(dir: &'static str, risk: RiskLevel, how: &'static str) -> Art {
    Art { dir, risk, locks: &[], how }
}

const fn locked(dir: &'static str, locks: &'static [&'static str], how: &'static str) -> Art {
    Art { dir, risk: RiskLevel::Safe, locks, how }
}

/// A kind of project: its manifests and its artefacts.
struct Kind {
    name: &'static str,
    /// File names; `*.ext` matches an extension; `a/b` a path below the project folder.
    markers: &'static [&'static str],
    arts: &'static [Art],
}

const NODE_LOCKS: &[&str] = &["package-lock.json", "yarn.lock", "pnpm-lock.yaml", "bun.lockb", "bun.lock"];

const KINDS: &[Kind] = &[
    Kind { name: "Rust", markers: &["Cargo.toml"], arts: &[art("target", RiskLevel::Safe, "cargo build")] },
    Kind {
        name: "Node",
        markers: &["package.json"],
        arts: &[
            locked("node_modules", NODE_LOCKS, "npm install"),
            art(".next", RiskLevel::Safe, "the next build"),
            art(".nuxt", RiskLevel::Safe, "the next build"),
            art(".turbo", RiskLevel::Safe, "the next build"),
            art(".parcel-cache", RiskLevel::Safe, "the next build"),
            art(".svelte-kit", RiskLevel::Safe, "the next build"),
            art(".angular", RiskLevel::Safe, "the next build"),
            art("dist", RiskLevel::Low, "the next build"),
            art("build", RiskLevel::Low, "the next build"),
        ],
    },
    Kind {
        name: "Flutter",
        markers: &["pubspec.yaml"],
        arts: &[
            art("build", RiskLevel::Safe, "flutter build"),
            art(".dart_tool", RiskLevel::Safe, "flutter pub get"),
        ],
    },
    Kind {
        name: "Gradle",
        markers: &["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts"],
        arts: &[
            art("build", RiskLevel::Safe, "gradle build"),
            art(".gradle", RiskLevel::Safe, "gradle build"),
        ],
    },
    Kind { name: "Maven", markers: &["pom.xml"], arts: &[art("target", RiskLevel::Safe, "mvn package")] },
    Kind {
        name: "Python",
        markers: &["pyproject.toml", "setup.py", "requirements.txt"],
        arts: &[
            art(".venv", RiskLevel::Moderate, "your installer (pip, uv, poetry)"),
            art("venv", RiskLevel::Moderate, "your installer (pip, uv, poetry)"),
            art(".tox", RiskLevel::Safe, "tox"),
            art(".pytest_cache", RiskLevel::Safe, "the next test run"),
            art(".mypy_cache", RiskLevel::Safe, "the next type check"),
            art(".ruff_cache", RiskLevel::Safe, "the next lint"),
            art("__pycache__", RiskLevel::Safe, "the next run"),
        ],
    },
    Kind {
        name: ".NET",
        markers: &["*.sln", "*.csproj", "*.fsproj"],
        arts: &[art("bin", RiskLevel::Safe, "dotnet build"), art("obj", RiskLevel::Safe, "dotnet build")],
    },
    Kind {
        name: "Swift",
        markers: &["Package.swift"],
        arts: &[art(".build", RiskLevel::Safe, "swift build")],
    },
    Kind {
        name: "CocoaPods",
        markers: &["Podfile"],
        arts: &[locked("Pods", &["Podfile.lock"], "pod install")],
    },
    Kind {
        name: "PHP",
        markers: &["composer.json"],
        arts: &[locked("vendor", &["composer.lock"], "composer install")],
    },
    Kind {
        name: "Ruby",
        markers: &["Gemfile"],
        arts: &[
            locked(".bundle", &["Gemfile.lock"], "bundle install"),
            locked("vendor/bundle", &["Gemfile.lock"], "bundle install"),
        ],
    },
    Kind {
        name: "Elixir",
        markers: &["mix.exs"],
        arts: &[art("_build", RiskLevel::Safe, "mix compile"), locked("deps", &["mix.lock"], "mix deps.get")],
    },
    Kind {
        name: "Haskell",
        markers: &["stack.yaml", "*.cabal"],
        arts: &[
            art(".stack-work", RiskLevel::Safe, "stack build"),
            art("dist-newstyle", RiskLevel::Safe, "cabal build"),
        ],
    },
    Kind {
        name: "Zig",
        markers: &["build.zig"],
        arts: &[
            art("zig-cache", RiskLevel::Safe, "zig build"),
            art(".zig-cache", RiskLevel::Safe, "zig build"),
            art("zig-out", RiskLevel::Safe, "zig build"),
        ],
    },
    Kind {
        name: "Unity",
        markers: &["ProjectSettings/ProjectVersion.txt"],
        arts: &[
            art("Library", RiskLevel::Low, "opening the project in Unity (a long reimport)"),
            art("Temp", RiskLevel::Safe, "opening the project in Unity"),
            art("Obj", RiskLevel::Safe, "opening the project in Unity"),
        ],
    },
    Kind {
        name: "Terraform",
        markers: &["*.tf"],
        arts: &[locked(".terraform", &[".terraform.lock.hcl"], "terraform init")],
    },
    Kind {
        name: "CMake",
        markers: &["CMakeLists.txt"],
        arts: &[
            art("build", RiskLevel::Safe, "cmake --build"),
            art("cmake-build-*", RiskLevel::Safe, "cmake --build"),
        ],
    },
];

/// Folders the walk never goes into: artefacts, caches, version control, and the big folders
/// in the home folder that hold no projects.
const PRUNE: &[&str] = &[
    "node_modules",
    "target",
    "build",
    "dist",
    "vendor",
    "Pods",
    "venv",
    "__pycache__",
    "DerivedData",
    "bin",
    "obj",
    "_build",
    "deps",
    "zig-cache",
    "zig-out",
    "dist-newstyle",
];

/// Top-level home folders without projects.
const HOME_SKIP: &[&str] = &["Library", "Applications", "Movies", "Music", "Pictures", "AppData", "snap"];

/// Folders people keep their projects in, searched deeper than the rest of the home folder.
const PROJECT_DIRS: &[&str] = &["Work", "dev", "src", "code", "projects", "Developer", "repos", "git"];

const HOME_DEPTH: usize = 6;
const PROJECT_DEPTH: usize = 10;
/// Source entries looked at for "files last changed", per project.
const SOURCE_CAP: usize = 20_000;

/// Whether `path` is a project's build output or installed dependencies, as this detector finds
/// them: an artefact folder next to its kind's manifest (`target/` beside `Cargo.toml`). The
/// Files walk leaves these to the Builds groups while developer mode is on.
pub fn is_artefact(path: &Path) -> bool {
    let name = fsinfo::name_of(path);
    KINDS.iter().any(|kind| {
        kind.arts.iter().any(|a| {
            let dir = if a.dir.contains('/') {
                let depth = a.dir.split('/').count();
                if !path.ends_with(a.dir) {
                    return false;
                }
                path.ancestors().nth(depth)
            } else if art_matches(a, &name) {
                path.parent()
            } else {
                return false;
            };
            dir.is_some_and(|d| has_marker(d, kind))
        })
    })
}

fn has_marker(dir: &Path, kind: &Kind) -> bool {
    kind.markers.iter().any(|m| {
        if m.starts_with("*.") {
            fsinfo::children(dir).iter().any(|c| matches_marker(m, dir, &fsinfo::name_of(c)) && c.is_file())
        } else {
            dir.join(m).is_file()
        }
    })
}

/// Developer-catalogue targets this detector replaces, so nothing is counted twice.
pub fn replaces_target(id: &str) -> bool {
    id.starts_with("proj-")
}

fn matches_marker(marker: &str, dir: &Path, name: &str) -> bool {
    if let Some(ext) = marker.strip_prefix("*.") {
        return name.rsplit_once('.').is_some_and(|(_, e)| e == ext);
    }
    if marker.contains('/') {
        return dir.join(marker).is_file();
    }
    marker == name
}

/// Manifest hits: folder → kinds found there.
fn find_manifests(scan: &Scan<'_>) -> BTreeMap<PathBuf, Vec<usize>> {
    let home = scan.layout().home.clone();
    let mut roots: Vec<(PathBuf, usize)> = vec![(home.clone(), HOME_DEPTH)];
    for d in PROJECT_DIRS {
        let p = home.join(d);
        if p.is_dir() {
            roots.push((p, PROJECT_DEPTH));
        }
    }
    // SDKs and caches the developer catalogue lists (fvm's Flutter versions hold example apps
    // with their own `.dart_tool`): theirs, not the user's projects.
    let sdks: std::sync::Arc<HashSet<PathBuf>> =
        std::sync::Arc::new(if scan.opts.developer_source.is_some() && scan.opts.wants(Section::Developer) {
            super::developer::claimed(scan.layout()).into_iter().collect()
        } else {
            HashSet::new()
        });
    let mut hits: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
    for (root, depth) in roots {
        let is_home = root == home;
        let sdks = std::sync::Arc::clone(&sdks);
        let walker = WalkDir::new(&root)
            .max_depth(depth)
            .skip_hidden(false)
            .follow_links(false)
            .parallelism(Parallelism::RayonDefaultPool { busy_timeout: Duration::from_secs(60) })
            .process_read_dir(move |d, path, _state, children| {
                children.retain(|res| match res {
                    Ok(e) if e.file_type().is_dir() => {
                        let n = e.file_name().to_string_lossy();
                        let top = is_home && d == Some(0);
                        !n.starts_with('.')
                            && !PRUNE.iter().any(|p| n == *p)
                            && !sdks.contains(&path.join(&*n))
                            && !(top
                                && (HOME_SKIP.iter().any(|p| n == *p)
                                    || PROJECT_DIRS.iter().any(|p| n == *p)))
                    }
                    Ok(_) => true,
                    Err(_) => false,
                });
            });
        for entry in walker.into_iter().flatten() {
            if scan.cancelled() {
                return hits;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(dir) = entry.path().parent().map(Path::to_path_buf) else { continue };
            for (i, kind) in KINDS.iter().enumerate() {
                let hit = kind.markers.iter().any(|m| {
                    if m.contains('/') {
                        name == "ProjectVersion.txt" && dir.ends_with("ProjectSettings")
                    } else {
                        matches_marker(m, &dir, &name)
                    }
                });
                if hit {
                    // Unity's marker sits in ProjectSettings/; the project is its parent.
                    let at = if kind.name == "Unity" {
                        dir.parent().map_or(dir.clone(), Path::to_path_buf)
                    } else {
                        dir.clone()
                    };
                    let kinds = hits.entry(at).or_default();
                    if !kinds.contains(&i) {
                        kinds.push(i);
                    }
                }
            }
        }
    }
    hits
}

/// The git root at or above `dir`, not above `limit`.
fn git_root(dir: &Path, limit: &Path) -> Option<PathBuf> {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        if d.join(".git").exists() {
            return Some(d.to_path_buf());
        }
        if d == limit {
            return None;
        }
        cur = d.parent().filter(|p| p.starts_with(limit));
    }
    None
}

/// Group manifest folders into projects: the git root when there is one, and any folder
/// inside another project's folder joins it.
fn projects(hits: &BTreeMap<PathBuf, Vec<usize>>, home: &Path) -> BTreeMap<PathBuf, Vec<(PathBuf, usize)>> {
    let mut by_root: BTreeMap<PathBuf, Vec<(PathBuf, usize)>> = BTreeMap::new();
    for (dir, kinds) in hits {
        let root = git_root(dir, home).filter(|r| r != home).unwrap_or_else(|| dir.clone());
        let e = by_root.entry(root).or_default();
        e.extend(kinds.iter().map(|k| (dir.clone(), *k)));
    }
    // Merge nested roots into the outermost one (BTreeMap order puts parents first).
    let roots: Vec<PathBuf> = by_root.keys().cloned().collect();
    for r in &roots {
        if let Some(outer) = roots.iter().find(|o| *o != r && r.starts_with(o))
            && let Some(items) = by_root.remove(r)
        {
            by_root.entry(outer.clone()).or_default().extend(items);
        }
    }
    by_root
}

fn art_matches(a: &Art, name: &str) -> bool {
    match a.dir.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => a.dir == name,
    }
}

/// The artefact folders of one manifest folder.
fn artefacts(dir: &Path, kind: &Kind) -> Vec<(PathBuf, &'static Art)> {
    let mut out = Vec::new();
    for a in kind.arts {
        if a.dir.contains('/') || !a.dir.ends_with('*') {
            let p = dir.join(a.dir);
            if fsinfo::lstat(&p).is_some_and(|s| s.is_dir) {
                out.push((p, a));
            }
        } else {
            for p in fsinfo::children(dir) {
                if art_matches(a, &fsinfo::name_of(&p)) && fsinfo::lstat(&p).is_some_and(|s| s.is_dir) {
                    out.push((p, a));
                }
            }
        }
    }
    out
}

/// When the project was last worked on, and how we know.
fn last_worked(root: &Path, arts: &HashSet<PathBuf>, manifests: &[PathBuf]) -> Option<(i64, UsedSource)> {
    let git = root.join(".git");
    let from_git = ["HEAD", "index", "logs/HEAD"]
        .iter()
        .filter_map(|f| fsinfo::lstat(&git.join(f)).and_then(|s| s.mtime))
        .max();
    if let Some(t) = from_git {
        return Some((t, UsedSource::Git));
    }
    let mut newest: Option<i64> = None;
    let walker = walkdir::WalkDir::new(root).follow_links(false).into_iter().filter_entry(|e| {
        let n = e.file_name().to_string_lossy();
        e.depth() == 0
            || !(arts.contains(e.path())
                || n.starts_with('.')
                || (e.file_type().is_dir() && PRUNE.iter().any(|p| n == *p)))
    });
    for e in walker.flatten().take(SOURCE_CAP) {
        if e.file_type().is_file()
            && let Some(t) = fsinfo::lstat(e.path()).and_then(|s| s.mtime)
        {
            newest = Some(newest.map_or(t, |n: i64| n.max(t)));
        }
    }
    newest
        .or_else(|| manifests.iter().filter_map(|m| fsinfo::lstat(m).and_then(|s| s.mtime)).max())
        .map(|t| (t, UsedSource::Changed))
}

/// The project's name from its manifest, else its folder.
fn project_name(root: &Path) -> String {
    let read = |f: &str| std::fs::read_to_string(root.join(f)).ok();
    if let Some(s) = read("package.json")
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&s)
        && let Some(n) = v.get("name").and_then(|n| n.as_str())
    {
        return n.to_string();
    }
    for (file, table) in [("Cargo.toml", "package"), ("pyproject.toml", "project")] {
        if let Some(s) = read(file)
            && let Ok(v) = s.parse::<toml::Table>()
            && let Some(n) = v.get(table).and_then(|t| t.get("name")).and_then(|n| n.as_str())
        {
            return n.to_string();
        }
    }
    if let Some(s) = read("pubspec.yaml")
        && let Some(n) = s.lines().find_map(|l| l.strip_prefix("name:"))
    {
        return n.trim().trim_matches('"').to_string();
    }
    if let Some(s) = read("go.mod")
        && let Some(m) = s.lines().find_map(|l| l.strip_prefix("module "))
    {
        return m.trim().rsplit('/').next().unwrap_or(m).to_string();
    }
    fsinfo::name_of(root)
}

/// Working folders of running programs (macOS and Linux, through `lsof`).
fn open_folders(scan: &Scan<'_>) -> Vec<PathBuf> {
    if scan.os() == TargetOs::Windows {
        return Vec::new();
    }
    let Ok(out) = scan.runner().run(&OsCommand::new("lsof", &["-a", "-d", "cwd", "-F", "n"])) else {
        return Vec::new();
    };
    out.stdout.lines().filter_map(|l| l.strip_prefix('n')).map(PathBuf::from).collect()
}

/// Every project folder found (git roots and the folders holding a manifest), for goals that
/// care which projects pin what (toolchains).
pub(super) fn project_folders(scan: &Scan<'_>) -> Vec<PathBuf> {
    let hits = find_manifests(scan);
    let home = scan.layout().home.clone();
    let mut out: Vec<PathBuf> = projects(&hits, &home).into_keys().collect();
    for dir in hits.into_keys() {
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let home = scan.layout().home.clone();
    let hits = find_manifests(scan);
    if hits.is_empty() || scan.cancelled() {
        return;
    }
    let open = open_folders(scan);
    for (root, members) in projects(&hits, &home) {
        if scan.cancelled() {
            return;
        }
        // Every artefact once, outermost first.
        let mut found: Vec<(PathBuf, &Art, PathBuf, &Kind)> = Vec::new();
        for (dir, k) in &members {
            let kind = &KINDS[*k];
            for (p, a) in artefacts(dir, kind) {
                if !found.iter().any(|(q, ..)| p.starts_with(q) || q.starts_with(&p)) {
                    found.push((p, a, dir.clone(), kind));
                }
            }
        }
        if found.is_empty() {
            continue;
        }
        let art_set: HashSet<PathBuf> = found.iter().map(|(p, ..)| p.clone()).collect();
        let manifests: Vec<PathBuf> = members.iter().map(|(d, _)| d.clone()).collect();
        let worked = last_worked(&root, &art_set, &manifests);
        let in_use = open.iter().any(|o| o.starts_with(&root));
        let name = project_name(&root);
        let mut kinds: Vec<&str> = members.iter().map(|(_, k)| KINDS[*k].name).collect();
        kinds.sort_unstable();
        kinds.dedup();
        let id = format!("builds.{}", crate::models::path_hash(&root));
        let mut g = Group::new(
            &id,
            Section::Builds,
            Icon::Code,
            Msg::new("builds-project").text("name", name).text("kinds", kinds.join(" + ")),
            Msg::new("builds-project-why").path("path", root.clone()),
        );
        for (path, a, dir, _) in found {
            let usage = fsinfo::usage(&path, scan.os(), scan.cancel);
            if usage.bytes == 0 {
                continue;
            }
            let has_lock = a.locks.is_empty() || a.locks.iter().any(|l| dir.join(l).exists());
            let risk = if has_lock {
                a.risk
            } else {
                match a.risk {
                    RiskLevel::Safe => RiskLevel::Low,
                    _ => RiskLevel::Moderate,
                }
            };
            let rel =
                path.strip_prefix(&root).map_or_else(|_| fsinfo::name_of(&path), |r| r.display().to_string());
            // A project a running program has open (a terminal, an editor, a dev server) is
            // listed and counted like any other, so its builds don't vanish from the total, but
            // never ticked: it's in use now, so it's nothing "to free" either.
            let mut f = Finding::new(
                &id,
                path.clone(),
                usage.bytes,
                FindingKind::Folder,
                FileType::Other,
                risk,
                Action::quarantine(),
            )
            .label(Msg::new("builds-artefact").text("folder", rel))
            .note(if in_use {
                Msg::new("builds-in-use")
            } else if has_lock {
                Msg::new("builds-how").text("how", a.how)
            } else {
                Msg::new("builds-no-lockfile")
            })
            .recommended(risk == RiskLevel::Safe && !in_use)
            .personal(false);
            if in_use {
                f = f.used(Some(scan.ctx.now), UsedSource::Used);
            } else if let Some((t, src)) = worked {
                f = f.used(Some(t), src);
            }
            g.items.push(f);
        }
        if !g.items.is_empty() {
            g.items.sort_by_key(|f| std::cmp::Reverse(f.size));
            emit(g);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_and_artefact_names() {
        assert!(matches_marker("*.sln", Path::new("/x"), "App.sln"));
        assert!(!matches_marker("*.sln", Path::new("/x"), "App.slnx"));
        assert!(matches_marker("Cargo.toml", Path::new("/x"), "Cargo.toml"));
        let cmake = &KINDS.iter().find(|k| k.name == "CMake").unwrap_or(&KINDS[0]).arts[1];
        assert!(art_matches(cmake, "cmake-build-debug"));
        assert!(!art_matches(cmake, "build"));
        assert!(replaces_target("proj-node-node_modules-abc") && !replaces_target("npm-cache"));
    }
}

#[cfg(test)]
mod artefact_tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    #[test]
    fn an_artefact_folder_sits_next_to_its_manifest() {
        let d = tempfile::tempdir().unwrap();
        let rust = d.path().join("rust");
        std::fs::create_dir_all(rust.join("target")).unwrap();
        std::fs::write(rust.join("Cargo.toml"), "").unwrap();
        let dotnet = d.path().join("dotnet");
        std::fs::create_dir_all(dotnet.join("bin")).unwrap();
        std::fs::write(dotnet.join("App.csproj"), "").unwrap();
        let ruby = d.path().join("ruby");
        std::fs::create_dir_all(ruby.join("vendor/bundle")).unwrap();
        std::fs::write(ruby.join("Gemfile"), "").unwrap();
        std::fs::create_dir_all(d.path().join("plain/target")).unwrap();

        assert!(super::is_artefact(&rust.join("target")));
        assert!(super::is_artefact(&dotnet.join("bin")));
        assert!(super::is_artefact(&ruby.join("vendor/bundle")));
        // A folder that happens to be called `target`, with no project around it, is the user's.
        assert!(!super::is_artefact(&d.path().join("plain/target")));
        assert!(!super::is_artefact(&rust.join("src")));
    }
}
