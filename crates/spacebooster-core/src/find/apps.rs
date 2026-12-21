//! Installed apps, rooted in a [`Layout`]: the everyday extension of [`crate::stale_apps`].
//!
//! Used three ways: "apps you don't use" (size and last use, uninstall through the OS),
//! matching installers in Downloads to apps already installed, and finding leftovers of apps
//! that were removed.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use super::{
    fsinfo,
    layout::{Layout, TargetOs},
    model::OsCommand,
    runner::{CmdOutput, Runner},
};

/// One installed app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub name: String,
    /// The bundle, install folder, `.desktop` file or `AppImage`.
    pub path: PathBuf,
    /// Normalised names to match installers and data folders against (see [`norm`]).
    pub keys: Vec<String>,
    /// Bytes on disk, 0 when unknown.
    pub size: u64,
    /// Where the size was measured, when that isn't `path` (a Flatpak app folder, snap files).
    pub size_paths: Vec<PathBuf>,
    /// Last use, seconds since the epoch; `None` when there's no signal.
    pub last_used: Option<i64>,
    /// Installed (or last updated) at, seconds since the epoch.
    pub installed: Option<i64>,
    /// How to uninstall it through the OS.
    pub uninstall: Option<OsCommand>,
    /// Part of the OS or not something to suggest removing (still used for matching).
    pub system: bool,
    /// A single-file app (`AppImage`) that is removed by moving the file away.
    pub single_file: bool,
}

/// Lower-case ASCII letters and digits only: `"Google Chrome"` → `"googlechrome"`.
pub fn norm(s: &str) -> String {
    s.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

/// Words in installer names that say nothing about which app it is.
const NOISE: &[&str] = &[
    "setup",
    "installer",
    "install",
    "user",
    "win",
    "windows",
    "mac",
    "macos",
    "osx",
    "darwin",
    "universal",
    "linux",
    "stable",
    "latest",
    "current",
    "release",
    "full",
    "offline",
    "online",
    "web",
    "portable",
    "deb",
    "rpm",
    "noarch",
    "signed",
    "bin",
    "x",
    "v",
    "amd",
    "arm",
    "intel",
    "apple",
    "silicon",
    "client",
    "desktop",
    "app",
    "the",
    "for",
    "and",
    "en",
    "us",
    "msi",
    "exe",
    "dmg",
    "pkg",
    "appimage",
    "beta",
    "nightly",
    "lts",
    "free",
    "pro",
    "ubuntu",
    "debian",
    "fedora",
    "el",
    "fc",
];

/// The app name hidden in an installer's file name:
/// `"Firefox Setup 120.0.exe"` → `"firefox"`, `"google-chrome-stable_current_amd64.deb"` →
/// `"googlechrome"`, `"VSCodeUserSetup-x64-1.85.exe"` → `"vscode"`.
pub fn installer_key(file_name: &str) -> String {
    let stem = file_name.rsplit_once('.').map_or(file_name, |(s, _)| s);
    let mut key = String::new();
    for raw in stem.split(|c: char| !c.is_ascii_alphanumeric()) {
        for word in split_camel(raw) {
            let w = word.to_ascii_lowercase();
            if w.is_empty() || w.chars().any(|c| c.is_ascii_digit()) || NOISE.contains(&w.as_str()) {
                continue;
            }
            key.push_str(&w);
        }
    }
    key
}

/// `"VSCodeUserSetup"` → `["VS", "Code", "User", "Setup"]`.
fn split_camel(s: &str) -> Vec<&str> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    for i in 1..b.len() {
        let (p, c) = (b[i - 1], b[i]);
        let next_lower = b.get(i + 1).is_some_and(u8::is_ascii_lowercase);
        let boundary = (p.is_ascii_lowercase() && c.is_ascii_uppercase())
            || (p.is_ascii_uppercase() && c.is_ascii_uppercase() && next_lower)
            || (p.is_ascii_alphabetic() != c.is_ascii_alphabetic());
        if boundary {
            out.push(&s[start..i]);
            start = i;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// Whether the installer key matches one of an app's keys.
pub fn key_matches(key: &str, app_key: &str) -> bool {
    if key.len() < 3 || app_key.len() < 3 {
        return false;
    }
    key == app_key
        || (key.len() >= 4 && app_key.starts_with(key))
        || (app_key.len() >= 5 && key.starts_with(app_key))
        || (key.len() >= 5 && app_key.contains(key))
}

/// The installed app an installer file name belongs to.
pub fn app_for_installer<'a>(file_name: &str, apps: &'a [InstalledApp]) -> Option<&'a InstalledApp> {
    let key = installer_key(file_name);
    if key.len() < 3 {
        return None;
    }
    apps.iter().find(|a| a.keys.iter().any(|k| key_matches(&key, k)))
}

/// Every installed app in `layout` (sizes are measured later, for the few that are listed).
/// Once `cancel` is set it stops asking Spotlight (a process per app, seconds in all), so a
/// stopped search isn't held up by it.
pub fn inventory(layout: &Layout, runner: &dyn Runner, cancel: &AtomicBool) -> Vec<InstalledApp> {
    match layout.os {
        TargetOs::MacOs => mac_inventory(layout, runner, cancel),
        TargetOs::Windows => windows_inventory(layout),
        TargetOs::Linux => linux_inventory(layout, runner),
    }
}

/// Measure the apps' sizes (bundle, install folder, Flatpak folder or snap files).
pub fn measure(app: &mut InstalledApp, os: TargetOs, cancel: &AtomicBool) {
    let paths = if app.size_paths.is_empty() { vec![app.path.clone()] } else { app.size_paths.clone() };
    app.size = paths.iter().map(|p| fsinfo::usage(p, os, cancel).bytes).sum();
}

fn push_key(keys: &mut Vec<String>, s: &str) {
    let k = norm(s);
    if k.len() >= 3 && !keys.contains(&k) {
        keys.push(k);
    }
}

// ───────────────────────────── macOS ─────────────────────────────

fn mac_inventory(layout: &Layout, runner: &dyn Runner, cancel: &AtomicBool) -> Vec<InstalledApp> {
    let mut out = Vec::new();
    let use_mdls = runner.has_program("mdls");
    let roots = [layout.sys("Applications"), layout.home.join("Applications")];
    for root in &roots {
        for path in fsinfo::children(root) {
            let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else { continue };
            let Some(display) = name.strip_suffix(".app") else { continue };
            let plist = std::fs::read_to_string(path.join("Contents/Info.plist")).unwrap_or_default();
            let bundle_id = plist_string(&plist, "CFBundleIdentifier");
            let mut keys = Vec::new();
            push_key(&mut keys, display);
            if let Some(id) = &bundle_id
                && let Some(last) = id.rsplit('.').next()
            {
                push_key(&mut keys, last);
            }
            if let Some(exe) = plist_string(&plist, "CFBundleExecutable") {
                push_key(&mut keys, &exe);
            }
            let stat = fsinfo::lstat(&path);
            let mtime = stat.and_then(|s| s.mtime);
            let system = bundle_id.as_deref().is_some_and(|id| id.starts_with("com.apple."));
            out.push(InstalledApp {
                name: display.to_string(),
                uninstall: Some(OsCommand::new("open", &["-R", &path.to_string_lossy()]).reversible()),
                path,
                keys,
                size: 0,
                size_paths: Vec::new(),
                last_used: None,
                installed: mtime,
                system,
                single_file: false,
            });
        }
    }
    if cancel.load(Ordering::Relaxed) || out.is_empty() {
        return out;
    }
    // One Spotlight query for every app's date; `mdls` only when that can't be had (it waits
    // about ten seconds a call on some Macs, which held the whole search up).
    if let Some(dates) = mdfind_last_used(runner, &roots) {
        for app in &mut out {
            app.last_used = dates.get(&app.path).copied().flatten();
        }
    } else if use_mdls {
        let paths: Vec<&Path> = out.iter().map(|a| a.path.as_path()).collect();
        let dates = mdls_last_used_all(runner, &paths, cancel);
        for (app, date) in out.iter_mut().zip(dates) {
            app.last_used = date;
        }
    }
    out
}

/// `<key>K</key><string>V</string>` from an XML property list (binary plists give `None`).
pub fn plist_string(xml: &str, key: &str) -> Option<String> {
    let tag = format!("<key>{key}</key>");
    let after = &xml[xml.find(&tag)? + tag.len()..];
    let after = after.trim_start();
    let rest = after.strip_prefix("<string>").or_else(|| after.strip_prefix("<date>"))?;
    let end = rest.find('<')?;
    Some(rest[..end].trim().to_string())
}

/// The attribute `mdfind -attr` prints after each path.
const MDFIND_ATTR: &str = "   kMDItemLastUsedDate = ";

/// Spotlight's last-used date for every app bundle under `roots`, from one `mdfind`
/// (a fraction of a second). `None` when it can't be asked or knows no apps (Spotlight off),
/// so the caller can try `mdls`.
fn mdfind_last_used(runner: &dyn Runner, roots: &[PathBuf]) -> Option<HashMap<PathBuf, Option<i64>>> {
    if !runner.has_program("mdfind") {
        return None;
    }
    let mut args: Vec<String> = Vec::new();
    for root in roots.iter().filter(|r| r.is_dir()) {
        args.push("-onlyin".into());
        args.push(root.to_string_lossy().into_owned());
    }
    if args.is_empty() {
        return None;
    }
    args.push("kMDItemContentType == \"com.apple.application-bundle\"".into());
    args.push("-attr".into());
    args.push("kMDItemLastUsedDate".into());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = runner.run(&OsCommand::new("mdfind", &args)).ok().filter(CmdOutput::success)?;
    let dates = parse_mdfind(&out.stdout);
    (!dates.is_empty()).then_some(dates)
}

/// `mdfind -attr kMDItemLastUsedDate` lines: `<path>   kMDItemLastUsedDate = <date or (null)>`.
fn parse_mdfind(stdout: &str) -> HashMap<PathBuf, Option<i64>> {
    stdout
        .lines()
        .filter_map(|line| line.rsplit_once(MDFIND_ATTR))
        .map(|(path, date)| (PathBuf::from(path), parse_mdls_date(date)))
        .collect()
}

/// How many apps one `mdls` is asked about.
const MDLS_BATCH: usize = 64;

/// Spotlight's last-used date for each of `paths`, in order. One `mdls` per batch of apps
/// (a process per app took seconds); `-raw` separates the answers with NULs. `mdls` gives up
/// at a path it can't find, so a batch that comes back short is asked again an app at a time.
/// Once `cancel` is set it stops asking, so a stopped search isn't held up.
fn mdls_last_used_all(runner: &dyn Runner, paths: &[&Path], cancel: &AtomicBool) -> Vec<Option<i64>> {
    let mut dates = Vec::with_capacity(paths.len());
    for batch in paths.chunks(MDLS_BATCH) {
        if cancel.load(Ordering::Relaxed) {
            dates.resize(paths.len(), None);
            break;
        }
        let mut args = vec!["-raw".to_string(), "-name".to_string(), "kMDItemLastUsedDate".to_string()];
        args.extend(batch.iter().map(|p| p.to_string_lossy().to_string()));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let answers = runner
            .run(&OsCommand::new("mdls", &args))
            .ok()
            .filter(CmdOutput::success)
            .map(|out| out.stdout.split('\0').map(parse_mdls_date).collect::<Vec<_>>())
            .filter(|a| a.len() == batch.len());
        match answers {
            Some(a) => dates.extend(a),
            None => {
                for p in batch {
                    let asking = !cancel.load(Ordering::Relaxed);
                    dates.push(if asking { mdls_last_used(runner, p) } else { None });
                }
            }
        }
    }
    dates
}

/// `mdls -raw -name kMDItemLastUsedDate <app>` → a date, or "(null)" when Spotlight never saw
/// the app opened.
fn mdls_last_used(runner: &dyn Runner, path: &Path) -> Option<i64> {
    let cmd = OsCommand::new("mdls", &["-raw", "-name", "kMDItemLastUsedDate", &path.to_string_lossy()]);
    let out = runner.run(&cmd).ok()?;
    if !out.success() {
        return None;
    }
    parse_mdls_date(&out.stdout)
}

/// `mdls` follows the user's clock setting: "2024-03-01 10:22:33 +0000", or with a 12-hour
/// clock "2024-03-01 1:22:33\u{202f}pm +0000" (a narrow no-break space before am/pm).
fn parse_mdls_date(text: &str) -> Option<i64> {
    let words: Vec<String> =
        text.split(char::is_whitespace).filter(|w| !w.is_empty()).map(str::to_uppercase).collect();
    let line = words.join(" ");
    ["%Y-%m-%d %H:%M:%S %z", "%Y-%m-%d %I:%M:%S %p %z"]
        .iter()
        .find_map(|f| chrono::DateTime::parse_from_str(&line, f).ok())
        .map(|d| d.timestamp())
}

// ───────────────────────────── Windows ─────────────────────────────

/// Program Files entries that are part of Windows or shared runtimes.
const WINDOWS_SYSTEM_DIRS: &[&str] = &[
    "common files",
    "windowsapps",
    "windows defender",
    "windows defender advanced threat protection",
    "windows mail",
    "windows media player",
    "windows multimedia platform",
    "windows nt",
    "windows photo viewer",
    "windows portable devices",
    "windows security",
    "windows sidebar",
    "windowspowershell",
    "internet explorer",
    "modifiablewindowsapps",
    "uninstall information",
    "reference assemblies",
    "msbuild",
    "dotnet",
    "microsoft.net",
    "microsoft update health tools",
    "package cache",
    "installshield installation information",
];

fn windows_inventory(layout: &Layout) -> Vec<InstalledApp> {
    let mut out = Vec::new();
    let mut roots = layout.program_files.clone();
    roots.push(layout.local_app_data.join("Programs"));
    for root in roots {
        for path in fsinfo::children(&root) {
            let Some(stat) = fsinfo::lstat(&path) else { continue };
            if !stat.is_dir {
                continue;
            }
            let name = fsinfo::name_of(&path);
            let lower = name.to_lowercase();
            let system = WINDOWS_SYSTEM_DIRS.contains(&lower.as_str()) || lower.starts_with("windows ");
            let mut keys = Vec::new();
            push_key(&mut keys, &name);
            // Vendor folders hold product folders: "Mozilla Firefox", "Google\Chrome".
            let mut newest_exe: Option<i64> = None;
            for (depth, entry) in walkdir::WalkDir::new(&path).max_depth(3).into_iter().flatten().enumerate()
            {
                if depth > 2000 {
                    break;
                }
                let p = entry.path();
                if entry.depth() == 1 && entry.file_type().is_dir() {
                    push_key(&mut keys, &entry.file_name().to_string_lossy());
                }
                if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
                    if let Some(stem) = p.file_stem() {
                        let stem = stem.to_string_lossy();
                        if !stem.to_lowercase().starts_with("unins") {
                            push_key(&mut keys, &stem);
                        }
                    }
                    if let Ok(m) = entry.metadata() {
                        let s = fsinfo::stat_of(&m);
                        if let Some(t) = s.atime.or(s.mtime)
                            && newest_exe.is_none_or(|n| t > n)
                        {
                            newest_exe = Some(t);
                        }
                    }
                }
            }
            out.push(InstalledApp {
                name,
                path,
                keys,
                size: 0,
                size_paths: Vec::new(),
                last_used: newest_exe,
                installed: stat.mtime,
                uninstall: Some(OsCommand::new("explorer.exe", &["ms-settings:appsfeatures"]).reversible()),
                system,
                single_file: false,
            });
        }
    }
    // Start-menu shortcuts name apps installed anywhere (for matching only).
    for menu in [
        layout.program_data.join("Microsoft/Windows/Start Menu/Programs"),
        layout.roaming_app_data.join("Microsoft/Windows/Start Menu/Programs"),
    ] {
        for entry in walkdir::WalkDir::new(&menu).max_depth(3).into_iter().flatten() {
            let p = entry.path();
            if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
                continue;
            }
            let Some(stem) = p.file_stem().map(|s| s.to_string_lossy().to_string()) else { continue };
            let mut keys = Vec::new();
            push_key(&mut keys, &stem);
            out.push(InstalledApp {
                name: stem,
                path: p.to_path_buf(),
                keys,
                size: 0,
                size_paths: Vec::new(),
                last_used: None,
                installed: None,
                uninstall: None,
                system: true,
                single_file: false,
            });
        }
    }
    out
}

// ───────────────────────────── Linux ─────────────────────────────

#[derive(Default)]
struct DesktopEntry {
    name: Option<String>,
    exec: Option<String>,
    no_display: bool,
}

fn parse_desktop(text: &str) -> DesktopEntry {
    let mut e = DesktopEntry::default();
    let mut in_main = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        if let Some(v) = line.strip_prefix("Name=") {
            e.name.get_or_insert_with(|| v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("Exec=") {
            e.exec.get_or_insert_with(|| v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("NoDisplay=") {
            e.no_display = v.trim().eq_ignore_ascii_case("true");
        }
    }
    e
}

/// Program basename of an `Exec=` line, skipping `env VAR=…` and launchers like `flatpak run`.
fn exec_program(exec: &str) -> Option<String> {
    let toks: Vec<&str> = exec.split_whitespace().collect();
    let mut i = 0;
    while i < toks.len() && (toks[i] == "env" || (toks[i].contains('=') && !toks[i].starts_with('-'))) {
        i += 1;
    }
    let prog = toks.get(i)?.trim_matches(['"', '\'']);
    let base = Path::new(prog).file_name()?.to_string_lossy().to_string();
    if ["sh", "bash", "python3", "python", "flatpak", "snap"].contains(&base.as_str()) {
        return None;
    }
    Some(base)
}

/// Most recent change of each folder in the places apps write to as they run
/// (`~/.config/<app>`, `~/.cache/<app>`, `~/.local/share/<app>`, `~/.var/app/<id>`), by [`norm`]
/// name: a far better "last used" signal than the `.desktop` file's own times.
fn data_dir_index(layout: &Layout) -> HashMap<String, i64> {
    let mut idx: HashMap<String, i64> = HashMap::new();
    for root in [
        layout.xdg_config.clone(),
        layout.xdg_cache.clone(),
        layout.xdg_data.clone(),
        layout.home.join(".mozilla"),
        layout.home.join(".var/app"),
    ] {
        for child in fsinfo::children(&root) {
            let Some(st) = fsinfo::lstat(&child) else { continue };
            if !st.is_dir {
                continue;
            }
            let Some(t) = st.mtime else { continue };
            let name = fsinfo::name_of(&child);
            for key in [norm(&name), norm(name.rsplit('.').next().unwrap_or(&name))] {
                idx.entry(key).and_modify(|v| *v = (*v).max(t)).or_insert(t);
            }
        }
    }
    idx
}

fn linux_inventory(layout: &Layout, runner: &dyn Runner) -> Vec<InstalledApp> {
    let index = data_dir_index(layout);
    let user_flatpak = layout.xdg_data.join("flatpak");
    let system_flatpak = layout.sys("var/lib/flatpak");
    let roots = [
        (layout.sys("usr/share/applications"), Source::Package),
        (layout.sys("usr/local/share/applications"), Source::Package),
        (layout.xdg_data.join("applications"), Source::User),
        (user_flatpak.join("exports/share/applications"), Source::Flatpak(user_flatpak.clone())),
        (system_flatpak.join("exports/share/applications"), Source::Flatpak(system_flatpak.clone())),
        (layout.sys("var/lib/snapd/desktop/applications"), Source::Snap),
    ];
    let mut out: Vec<InstalledApp> = Vec::new();
    for (root, source) in &roots {
        for path in fsinfo::children(root) {
            let Some(file) = path.file_name().map(|n| n.to_string_lossy().to_string()) else { continue };
            let Some(stem) = file.strip_suffix(".desktop") else { continue };
            let entry = parse_desktop(&std::fs::read_to_string(&path).unwrap_or_default());
            let name = entry.name.clone().unwrap_or_else(|| stem.to_string());
            let mut keys = Vec::new();
            push_key(&mut keys, stem);
            push_key(&mut keys, &name);
            push_key(&mut keys, stem.rsplit('.').next().unwrap_or(stem));
            if let Some(p) = entry.exec.as_deref().and_then(exec_program) {
                push_key(&mut keys, &p);
            }
            let last_used = keys.iter().filter_map(|k| index.get(k).copied()).max();
            let installed = fsinfo::lstat(&path).and_then(|s| s.mtime);
            let mut size_paths = Vec::new();
            let mut uninstall = None;
            match source {
                Source::Flatpak(base) => {
                    size_paths.push(base.join("app").join(stem));
                    uninstall = software_centre(runner, stem);
                }
                Source::Snap => {
                    // `firefox_firefox.desktop` → snap `firefox`.
                    let snap = stem.split('_').next().unwrap_or(stem);
                    for f in fsinfo::children(&layout.sys("var/lib/snapd/snaps")) {
                        let n = fsinfo::name_of(&f);
                        if n.starts_with(&format!("{snap}_")) && fsinfo::has_ext(&n, "snap") {
                            size_paths.push(f);
                        }
                    }
                    uninstall = software_centre(runner, snap);
                }
                Source::Package | Source::User => {}
            }
            let measurable = !size_paths.is_empty();
            out.push(InstalledApp {
                name,
                path,
                keys,
                size: 0,
                size_paths,
                last_used,
                installed,
                uninstall,
                // Only apps whose size we can measure (Flatpak, snap, AppImage) are suggested.
                system: entry.no_display || !measurable,
                single_file: false,
            });
        }
    }
    // AppImages kept in ~/Applications (or ~/.local/bin).
    for dir in [layout.home.join("Applications"), layout.home.join(".local/bin")] {
        for path in fsinfo::children(&dir) {
            let Some(file) = path.file_name().map(|n| n.to_string_lossy().to_string()) else { continue };
            if !file.to_lowercase().ends_with(".appimage") {
                continue;
            }
            let st = fsinfo::lstat(&path);
            let mut keys = Vec::new();
            push_key(&mut keys, &installer_key(&file));
            out.push(InstalledApp {
                name: file.clone(),
                path,
                keys,
                size: 0,
                size_paths: Vec::new(),
                last_used: st.and_then(|s| s.atime),
                installed: st.and_then(|s| s.mtime),
                uninstall: None,
                system: false,
                single_file: true,
            });
        }
    }
    out
}

enum Source {
    Package,
    User,
    Flatpak(PathBuf),
    Snap,
}

/// GNOME Software or KDE Discover on the app's page, where one is installed.
fn software_centre(runner: &dyn Runner, id: &str) -> Option<OsCommand> {
    if runner.has_program("gnome-software") {
        Some(OsCommand::new("gnome-software", &[&format!("--details={id}")]).reversible())
    } else if runner.has_program("plasma-discover") {
        Some(OsCommand::new("plasma-discover", &[&format!("appstream://{id}")]).reversible())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotlight_is_asked_once_for_every_app() {
        use crate::find::runner::FakeRunner;
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::fake(TargetOs::MacOs, dir.path());
        for name in ["One.app", "Two.app"] {
            std::fs::create_dir_all(layout.sys("Applications").join(name).join("Contents")).unwrap();
        }
        // Stopped: the apps are still listed, but Spotlight isn't asked.
        let runner = FakeRunner::new().with_program("mdls");
        let apps = inventory(&layout, &runner, &AtomicBool::new(true));
        assert_eq!(apps.len(), 2);
        assert_eq!(runner.calls().len(), 0);

        let paths: Vec<String> = apps.iter().map(|a| a.path.to_string_lossy().to_string()).collect();
        let batch = format!("mdls -raw -name kMDItemLastUsedDate {}", paths.join(" "));
        let runner = FakeRunner::new().respond(&batch, CmdOutput::ok("2026-10-30 13:50:09 +0000\0(null)"));
        let apps = inventory(&layout, &runner, &AtomicBool::new(false));
        assert_eq!(runner.calls().len(), 1, "one mdls for both");
        assert_eq!(apps[0].last_used, Some(1_793_368_209));
        assert_eq!(apps[1].last_used, None);

        // A short answer (mdls gave up on a path) is asked again an app at a time.
        let one = format!("mdls -raw -name kMDItemLastUsedDate {}", paths[1]);
        let runner = FakeRunner::new()
            .respond(&batch, CmdOutput::ok("2026-10-30 13:50:09 +0000"))
            .respond(&one, CmdOutput::ok("2026-10-30 13:50:09 +0000"));
        let apps = inventory(&layout, &runner, &AtomicBool::new(false));
        assert_eq!(runner.calls().len(), 3);
        assert_eq!(apps[1].last_used, Some(1_793_368_209));
    }

    #[test]
    fn one_mdfind_dates_every_app() {
        use crate::find::runner::FakeRunner;
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::fake(TargetOs::MacOs, dir.path());
        for name in ["One.app", "Two Words.app"] {
            std::fs::create_dir_all(layout.sys("Applications").join(name).join("Contents")).unwrap();
        }
        let root = layout.sys("Applications");
        let query = format!(
            "mdfind -onlyin {} kMDItemContentType == \"com.apple.application-bundle\" -attr kMDItemLastUsedDate",
            root.display()
        );
        let answer = format!(
            "{}{MDFIND_ATTR}2026-10-30 1:50:09\u{202f}pm +0000\n{}{MDFIND_ATTR}(null)\n",
            root.join("One.app").display(),
            root.join("Two Words.app").display()
        );
        let runner = FakeRunner::new().with_program("mdls").respond(&query, CmdOutput::ok(answer));
        let apps = inventory(&layout, &runner, &AtomicBool::new(false));
        assert_eq!(runner.calls().len(), 1, "no mdls: {:?}", runner.call_lines());
        let one = apps.iter().find(|a| a.name == "One").unwrap();
        let two = apps.iter().find(|a| a.name == "Two Words").unwrap();
        assert_eq!(one.last_used, Some(1_793_368_209));
        assert_eq!(two.last_used, None);
    }

    #[test]
    fn spotlight_dates_with_either_clock() {
        // 30 Oct 2026 13:50:09 UTC.
        let t = 1_793_368_209;
        assert_eq!(parse_mdls_date("2026-10-30 13:50:09 +0000\n"), Some(t));
        assert_eq!(
            parse_mdls_date("2026-10-30 1:50:09\u{202f}pm +0000\n"),
            Some(t),
            "12-hour clock, as macOS prints it"
        );
        assert_eq!(parse_mdls_date("2026-10-30 1:50:09 PM +0000"), Some(t));
        assert_eq!(parse_mdls_date("2026-10-30 12:05:00\u{202f}am +0000"), Some(t - 13 * 3600 - 45 * 60 - 9));
        assert_eq!(parse_mdls_date("(null)"), None);
    }

    #[test]
    fn installer_keys() {
        assert_eq!(installer_key("Firefox Setup 120.0.exe"), "firefox");
        assert_eq!(installer_key("google-chrome-stable_current_amd64.deb"), "googlechrome");
        assert_eq!(installer_key("VSCodeUserSetup-x64-1.85.1.exe"), "vscode");
        assert_eq!(installer_key("discord-0.0.40.deb"), "discord");
        assert_eq!(installer_key("VLC-3.0.20-universal.dmg"), "vlc");
    }

    #[test]
    fn matching_is_conservative() {
        assert!(key_matches("vscode", "microsoftvscode"));
        assert!(key_matches("googlechrome", "googlechrome"));
        assert!(key_matches("firefox", "firefoxdeveloperedition"));
        assert!(!key_matches("codeblocks", "code"), "a short app key must not swallow longer names");
        assert!(!key_matches("ab", "ab"));
    }

    #[test]
    fn plist_and_desktop_parsing() {
        let xml = "<dict>\n<key>CFBundleIdentifier</key>\n\t<string>org.mozilla.firefox</string></dict>";
        assert_eq!(plist_string(xml, "CFBundleIdentifier").as_deref(), Some("org.mozilla.firefox"));
        let d =
            parse_desktop("[Desktop Entry]\nName=Files\nExec=env A=b /usr/bin/nautilus %U\nNoDisplay=true\n");
        assert_eq!(d.name.as_deref(), Some("Files"));
        assert_eq!(d.exec.as_deref().and_then(exec_program).as_deref(), Some("nautilus"));
        assert!(d.no_display);
    }
}
