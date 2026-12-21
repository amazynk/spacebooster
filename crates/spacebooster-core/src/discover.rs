//! Walk the filesystem and surface project-local artefact directories
//! (target/, `node_modules`/, .next/, build/, .`dart_tool`/, etc.) as
//! individually-actionable scan targets — preferring tool-aware cleanups
//! where available.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use jwalk::{Parallelism, WalkDir};

use crate::models::{Category, CleanupMethod, RiskLevel, ScanTarget};

/// Sentinel files that mark a project root. When we see one, we examine the
/// directory for the corresponding artefact paths.
struct Marker {
    file: &'static str,
    project_kind: ProjectKind,
}

#[derive(Clone, Copy)]
enum ProjectKind {
    Cargo,
    Node,
    Flutter,
    Gradle,
    Maven,
    Python,
    DotNet,
    Go,
    Ios,
}

const MARKERS: &[Marker] = &[
    Marker { file: "Cargo.toml", project_kind: ProjectKind::Cargo },
    Marker { file: "package.json", project_kind: ProjectKind::Node },
    Marker { file: "pubspec.yaml", project_kind: ProjectKind::Flutter },
    Marker { file: "build.gradle", project_kind: ProjectKind::Gradle },
    Marker { file: "build.gradle.kts", project_kind: ProjectKind::Gradle },
    Marker { file: "pom.xml", project_kind: ProjectKind::Maven },
    Marker { file: "pyproject.toml", project_kind: ProjectKind::Python },
    Marker { file: "setup.py", project_kind: ProjectKind::Python },
    Marker { file: "go.mod", project_kind: ProjectKind::Go },
    Marker { file: "Package.swift", project_kind: ProjectKind::Ios },
    Marker { file: ".sln", project_kind: ProjectKind::DotNet },
];

/// Directory names we should NEVER descend into during discovery — speed and
/// safety. (We may still target *them* if their parent is a project root.)
const PRUNE_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "build",
    ".dart_tool",
    ".next",
    ".turbo",
    ".parcel-cache",
    ".cache",
    ".gradle",
    ".m2",
    ".cargo",
    ".rustup",
    ".npm",
    ".yarn",
    ".bun",
    ".pnpm-store",
    ".pub-cache",
    ".pyenv",
    "venv",
    ".venv",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    ".tox",
    "DerivedData",
    "Pods",
    ".idea",
    ".git",
    "vendor",
];

/// Walk `root` to `max_depth` looking for project markers; emit per-project
/// artefact targets. Uses `jwalk` for parallel readdir+stat — typical
/// `$HOME` discovery is ~5–10× faster than the old single-threaded walk.
pub fn discover_projects(root: &Path, max_depth: usize) -> Vec<ScanTarget> {
    let walker = WalkDir::new(root)
        .max_depth(max_depth)
        .skip_hidden(false)
        .follow_links(false)
        .parallelism(Parallelism::RayonDefaultPool { busy_timeout: Duration::from_secs(60) })
        // Filter directories *during* the walk so we never descend into
        // node_modules / target / .cargo / etc. — those eat 99 % of the
        // time on a typical home directory.
        .process_read_dir(|_depth, _path, _state, children| {
            children.retain(|res| match res {
                Ok(entry) => {
                    let n = entry.file_name().to_string_lossy();
                    if entry.file_type().is_dir() {
                        !PRUNE_DIRS.iter().any(|p| n == *p) && !n.starts_with('.')
                    } else {
                        true
                    }
                }
                Err(_) => false,
            });
        });

    let mut out = Vec::new();
    for entry in walker.into_iter().flatten() {
        // Cooperative Ctrl-C: bail out of the project-discovery
        // walk early. The walker itself can't be cancelled from
        // outside (jwalk has no signal), but stopping the
        // consuming loop drains its channel and lets the workers
        // wind down. Caller then sees `cancel::requested()` and
        // exits cleanly.
        if crate::cancel::requested() {
            return out;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        let marker = MARKERS.iter().find(|m| {
            // m.file starting with '.' means extension match (e.g. ".sln").
            if let Some(ext) = m.file.strip_prefix('.') {
                fname.rsplit_once('.').is_some_and(|(_, e)| e == ext)
            } else {
                m.file == fname
            }
        });
        let Some(marker) = marker else {
            continue;
        };
        let full_path = entry.path();
        let Some(proj_dir) = full_path.parent() else {
            continue;
        };
        out.extend(targets_for_project(proj_dir, marker.project_kind));
    }

    out
}

#[expect(clippy::too_many_lines, reason = "one branch per project marker")]
fn targets_for_project(dir: &Path, kind: ProjectKind) -> Vec<ScanTarget> {
    let label = dir.file_name().and_then(|s| s.to_str()).unwrap_or("?").to_string();
    let mut v = Vec::new();
    match kind {
        ProjectKind::Cargo => {
            let target = dir.join("target");
            if target.is_dir() {
                v.push(mk(
                    format!("proj-cargo-target-{}", crate::models::path_hash(dir)),
                    format!("[Rust] {label} / target"),
                    Category::ProjectBuild,
                    RiskLevel::Low,
                    "Cargo build artefacts. Cleaned via `cargo clean`.".to_string(),
                    CleanupMethod::Command {
                        program: "cargo".into(),
                        args: vec!["clean".into()],
                        cwd: Some(dir.to_path_buf()),
                    },
                    vec![target],
                ));
            }
        }
        ProjectKind::Node => {
            for sub in [
                "node_modules",
                ".next",
                ".nuxt",
                ".turbo",
                ".parcel-cache",
                "dist",
                "build",
                ".svelte-kit",
                ".angular",
            ] {
                let p = dir.join(sub);
                if p.is_dir() {
                    v.push(mk(
                        format!(
                            "proj-node-{}-{}",
                            sub.trim_start_matches('.'),
                            crate::models::path_hash(dir)
                        ),
                        format!("[Node] {label} / {sub}"),
                        Category::ProjectBuild,
                        if sub == "node_modules" { RiskLevel::Low } else { RiskLevel::Safe },
                        match sub {
                            "node_modules" => "Recreated by `npm/yarn/pnpm install`.",
                            _ => "Build / framework output. Recreated by build.",
                        }
                        .to_string(),
                        CleanupMethod::Delete,
                        vec![p],
                    ));
                }
            }
        }
        ProjectKind::Flutter => {
            for sub in ["build", ".dart_tool"] {
                let p = dir.join(sub);
                if p.is_dir() {
                    v.push(mk(
                        format!(
                            "proj-flutter-{}-{}",
                            sub.trim_start_matches('.'),
                            crate::models::path_hash(dir)
                        ),
                        format!("[Flutter] {label} / {sub}"),
                        Category::ProjectBuild,
                        RiskLevel::Safe,
                        "Cleaned via `flutter clean`.".to_string(),
                        CleanupMethod::Command {
                            program: "flutter".into(),
                            args: vec!["clean".into()],
                            cwd: Some(dir.to_path_buf()),
                        },
                        vec![p],
                    ));
                }
            }
            // iOS Pods if present
            let pods = dir.join("ios").join("Pods");
            if pods.is_dir() {
                v.push(mk(
                    format!("proj-flutter-pods-{}", crate::models::path_hash(dir)),
                    format!("[Flutter] {label} / ios/Pods"),
                    Category::ProjectBuild,
                    RiskLevel::Low,
                    "CocoaPods install dir. Recreated via `pod install`.".to_string(),
                    CleanupMethod::Delete,
                    vec![pods],
                ));
            }
        }
        ProjectKind::Gradle => {
            for sub in ["build", ".gradle"] {
                let p = dir.join(sub);
                if p.is_dir() {
                    v.push(mk(
                        format!(
                            "proj-gradle-{}-{}",
                            sub.trim_start_matches('.'),
                            crate::models::path_hash(dir)
                        ),
                        format!("[Gradle] {label} / {sub}"),
                        Category::ProjectBuild,
                        RiskLevel::Low,
                        "Gradle build output / local daemon cache.".to_string(),
                        CleanupMethod::Delete,
                        vec![p],
                    ));
                }
            }
        }
        ProjectKind::Maven => {
            let p = dir.join("target");
            if p.is_dir() {
                v.push(mk(
                    format!("proj-mvn-target-{}", crate::models::path_hash(dir)),
                    format!("[Maven] {label} / target"),
                    Category::ProjectBuild,
                    RiskLevel::Low,
                    "Maven build output. Cleaned via `mvn clean`.".to_string(),
                    CleanupMethod::Command {
                        program: "mvn".into(),
                        args: vec!["clean".into(), "-q".into()],
                        cwd: Some(dir.to_path_buf()),
                    },
                    vec![p],
                ));
            }
        }
        ProjectKind::Python => {
            for sub in [
                ".venv",
                "venv",
                "env",
                ".tox",
                ".pytest_cache",
                ".mypy_cache",
                ".ruff_cache",
                "build",
                "dist",
                "__pycache__",
            ] {
                let p = dir.join(sub);
                if p.is_dir() {
                    let risk = match sub {
                        ".venv" | "venv" | "env" => RiskLevel::Moderate,
                        _ => RiskLevel::Safe,
                    };
                    v.push(mk(
                        format!("proj-py-{}-{}", sub.trim_start_matches('.'), crate::models::path_hash(dir)),
                        format!("[Python] {label} / {sub}"),
                        Category::ProjectBuild,
                        risk,
                        match sub {
                            ".venv" | "venv" | "env" => "Project virtualenv. Recreate with your installer.",
                            _ => "Tool cache / build output.",
                        }
                        .to_string(),
                        CleanupMethod::Delete,
                        vec![p],
                    ));
                }
            }
        }
        ProjectKind::DotNet => {
            for sub in ["bin", "obj"] {
                let p = dir.join(sub);
                if p.is_dir() {
                    v.push(mk(
                        format!("proj-dotnet-{}-{}", sub, crate::models::path_hash(dir)),
                        format!("[.NET] {label} / {sub}"),
                        Category::ProjectBuild,
                        RiskLevel::Low,
                        ".NET build output. Cleaned via `dotnet clean`.".to_string(),
                        CleanupMethod::Command {
                            program: "dotnet".into(),
                            args: vec!["clean".into()],
                            cwd: Some(dir.to_path_buf()),
                        },
                        vec![p],
                    ));
                }
            }
        }
        ProjectKind::Go => {
            // No common project-local build dir, but binaries can live next to source.
        }
        ProjectKind::Ios => {
            let p = dir.join(".build");
            if p.is_dir() {
                v.push(mk(
                    format!("proj-swift-build-{}", crate::models::path_hash(dir)),
                    format!("[Swift] {label} / .build"),
                    Category::ProjectBuild,
                    RiskLevel::Low,
                    "Swift Package Manager build dir.".to_string(),
                    CleanupMethod::Delete,
                    vec![p],
                ));
            }
        }
    }
    v
}

fn mk(
    id: String,
    name: String,
    cat: Category,
    risk: RiskLevel,
    desc: String,
    cleanup: CleanupMethod,
    paths: Vec<PathBuf>,
) -> ScanTarget {
    ScanTarget::new(id, name, cat, risk, desc, cleanup, paths)
}
