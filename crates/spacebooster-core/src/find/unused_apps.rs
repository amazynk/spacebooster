//! "Apps you don't use" (uninstalled through the OS, never by us) and leftovers of apps that
//! are already gone.

use std::path::PathBuf;

use super::{
    apps::{self, InstalledApp, norm},
    engine::Scan,
    fsinfo,
    layout::{Layout, TargetOs},
    model::{
        Action, FileType, Finding, FindingKind, Group, Icon, Msg, PreviewKind, RiskLevel, Section, UsedSource,
    },
};

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    emit(unused(scan));
    if scan.cancelled() {
        return;
    }
    emit(leftovers(scan));
}

fn unused(scan: &Scan<'_>) -> Group {
    let days = scan.opts.stale_app_days;
    let cutoff = scan.ctx.now - fsinfo::days(days);
    let mut g = Group::new(
        "apps.unused",
        Section::Apps,
        Icon::App,
        Msg::new("apps-unused-title"),
        Msg::new("apps-unused-why").days("days", days),
    );
    let stale: Vec<InstalledApp> = scan
        .installed_apps()
        .iter()
        .filter(|a| !a.system)
        .filter(|a| match a.last_used {
            Some(t) => t < cutoff,
            None => a.installed.is_some_and(|t| t < cutoff),
        })
        .cloned()
        .collect();
    let support = support_index(scan.layout());
    for mut app in stale {
        if scan.cancelled() {
            break;
        }
        // Apps that start at login or are opened by another app never get a Spotlight date,
        // and Spotlight's date can be older than the last time the app ran: its data folders
        // say when it last wrote anything.
        let mut budget = DATA_WALK_CAP;
        let data = newest_data(scan, &app, &support, &mut budget);
        let source = match (app.last_used, data) {
            (_, Some(d)) if d >= cutoff => continue,
            (Some(l), Some(d)) if d > l => {
                app.last_used = Some(d);
                UsedSource::Used
            }
            (None, Some(d)) => {
                app.last_used = Some(d);
                UsedSource::Used
            }
            _ => UsedSource::Launched,
        };
        apps::measure(&mut app, scan.os(), scan.cancel);
        let action = if app.single_file {
            Action::quarantine()
        } else if let Some(cmd) = app.uninstall.clone() {
            Action::OpenUninstaller { command: cmd }
        } else {
            Action::None { reason: Msg::new("apps-uninstall-hint").text("app", app.name.clone()) }
        };
        let mut f = Finding::new(
            &g.id,
            app.path.clone(),
            app.size,
            FindingKind::App,
            FileType::App,
            RiskLevel::Moderate,
            action,
        )
        .label(Msg::new("cache-of-app").text("app", app.name.clone()))
        .used(app.last_used, source)
        .personal(false);
        if app.last_used.is_none() {
            f = f.note(Msg::new("apps-never-opened"));
        }
        f.extra_paths.clone_from(&app.size_paths);
        f.preview = PreviewKind::App;
        g.items.push(f);
    }
    // Longest unused first; never opened before everything.
    g.items.sort_by_key(|f| f.last_used.unwrap_or(i64::MIN));
    g
}

/// Entries looked at per app for its data-folder date: one huge folder can't stall the search;
/// an app with more than this keeps the newest date found so far.
const DATA_WALK_CAP: usize = 5_000;

/// `Application Support` children by normalised name, to match apps whose folder name differs
/// in case or punctuation ("discord" for Discord).
fn support_index(l: &Layout) -> Vec<(String, PathBuf)> {
    if l.os != TargetOs::MacOs {
        return Vec::new();
    }
    fsinfo::children(&l.library("Application Support"))
        .into_iter()
        .map(|p| (norm(&fsinfo::name_of(&p)), p))
        .collect()
}

/// Where a macOS app keeps its data: by bundle id (Containers, Caches, preferences…) and by
/// name (Application Support).
fn data_folders(l: &Layout, app: &InstalledApp, support: &[(String, PathBuf)]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let plist = std::fs::read_to_string(app.path.join("Contents/Info.plist")).unwrap_or_default();
    if let Some(id) = apps::plist_string(&plist, "CFBundleIdentifier") {
        for dir in ["Application Support", "Containers", "Caches", "HTTPStorages", "WebKit"] {
            out.push(l.library(&format!("{dir}/{id}")));
        }
        out.push(l.library(&format!("Preferences/{id}.plist")));
        // Group containers are named "<team>.<id>" or "group.<id>".
        for g in fsinfo::children(&l.library("Group Containers")) {
            if fsinfo::name_of(&g).ends_with(&id) {
                out.push(g);
            }
        }
    }
    for (name, path) in support {
        if app.keys.iter().any(|k| k == name) && !out.contains(path) {
            out.push(path.clone());
        }
    }
    out.retain(|p| p.symlink_metadata().is_ok());
    out
}

/// The newest file date in an app's data folders (macOS), within `budget` entries.
fn newest_data(
    scan: &Scan<'_>,
    app: &InstalledApp,
    support: &[(String, PathBuf)],
    budget: &mut usize,
) -> Option<i64> {
    if scan.os() != TargetOs::MacOs {
        return None;
    }
    let mut newest: Option<i64> = None;
    for root in data_folders(scan.layout(), app, support) {
        for entry in walkdir::WalkDir::new(&root).follow_links(false).into_iter().flatten() {
            if *budget == 0 || scan.cancelled() {
                return newest;
            }
            *budget -= 1;
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let t = fsinfo::stat_of(&meta).mtime.filter(|t| *t <= scan.ctx.now + 86_400);
            newest = newest.max(t);
        }
    }
    newest
}

/// Data-folder names that belong to the OS, shared runtimes or vendors with many products.
const NEVER_LEFTOVER: &[&str] = &[
    // Windows
    "microsoft",
    "packages",
    "temp",
    "programs",
    "comms",
    "connecteddevicesplatform",
    "d3dscache",
    "virtualstore",
    "publishers",
    "crashdumps",
    "microsoftedge",
    "windows",
    "nvidia",
    "nvidiacorporation",
    "intel",
    "amd",
    "placeholdertilelogofolder",
    "peerdistrepub",
    "fontcache",
    "identitynexusintegration",
    "squirreltemp",
    // macOS
    "apple",
    "addressbook",
    "callhistorytransactions",
    "cloudkit",
    "crashreporter",
    "dock",
    "icdd",
    "knowledge",
    "mobilesync",
    "syncservices",
    "filesystemui",
    "networkserviceproxy",
    "cloudstorage",
    "fileprovider",
    "familycircle",
    "accounts",
    "assistant",
    "caches",
    "containers",
    "groupcontainers",
    "logs",
    "preferences",
    "spotlight",
    "savedapplicationstate",
    "webkit",
    "homekit",
    "animoji",
    "quicklook",
    // Linux
    "autostart",
    "dconf",
    "systemd",
    "pulse",
    "fontconfig",
    "ibus",
    "keyrings",
    "applications",
    "icons",
    "mime",
    "trash",
    "flatpak",
    "nautilus",
    "gvfsmetadata",
    "tracker",
    "tracker3",
    "sounds",
    "fonts",
    "themes",
    "backgrounds",
    "containers",
    "user-dirs",
    "gtk20",
    "gtk30",
    "gtk40",
    "kdeconnect",
    "evolution",
    "goa10",
    "gnomeshell",
    "gnomesettingsdaemon",
    "recentlyused",
    "xorg",
    "session",
    "menus",
    "environmentd",
    "desktopdirectories",
    "nemo",
    "dolphin",
    "plasma",
    "kde",
    "kdedefaults",
    "baloo",
    "akonadi",
    "kwin",
    "pipewire",
    "wireplumber",
    "mozilla",
    "google",
    "chromium",
    "vlc",
    "gnome",
    "gnomeboxes",
];

fn leftover_roots(l: &Layout) -> Vec<PathBuf> {
    match l.os {
        TargetOs::MacOs => vec![l.library("Application Support")],
        TargetOs::Windows => vec![l.roaming_app_data.clone(), l.local_app_data.clone()],
        TargetOs::Linux => vec![l.xdg_config.clone(), l.xdg_data.clone(), l.home.join(".var/app")],
    }
}

/// Names of programs on the search path (a data folder of a command-line tool is in use).
fn path_programs(l: &Layout) -> Vec<String> {
    let mut out = Vec::new();
    for d in &l.path_dirs {
        for p in fsinfo::children(d) {
            if let Some(stem) = p.file_stem() {
                out.push(norm(&stem.to_string_lossy()));
            }
        }
    }
    out
}

fn leftovers(scan: &Scan<'_>) -> Group {
    let l = scan.layout();
    let days = scan.opts.stale_app_days;
    let cutoff = scan.ctx.now - fsinfo::days(days);
    let mut g = Group::new(
        "apps.leftovers",
        Section::Apps,
        Icon::Leftover,
        Msg::new("apps-leftovers-title"),
        Msg::new("apps-leftovers-why").days("days", days),
    );
    let installed: Vec<&str> =
        scan.installed_apps().iter().flat_map(|a| a.keys.iter().map(String::as_str)).collect();
    let programs = path_programs(l);
    let claimed = super::app_caches::claimed(l);
    for root in leftover_roots(l) {
        for dir in fsinfo::children(&root) {
            if scan.cancelled() {
                return g;
            }
            let Some(st) = fsinfo::lstat(&dir) else { continue };
            if !st.is_dir || l.is_protected(&dir) {
                continue;
            }
            let raw = fsinfo::name_of(&dir);
            if raw.starts_with('.') {
                continue;
            }
            // Reverse-DNS ids (`com.vendor.App`, Flatpak `org.example.App`): match on the last part.
            let last = raw.rsplit('.').next().unwrap_or(&raw);
            let keys = [norm(&raw), norm(last)];
            let lower = raw.to_lowercase();
            if keys.iter().any(|k| k.len() < 3 || NEVER_LEFTOVER.iter().any(|n| norm(n) == *k))
                || lower.starts_with("com.apple.")
                || lower.starts_with("microsoft")
                || lower.starts_with("gnome-")
                || lower.starts_with("org.gnome.")
                || lower.starts_with("org.kde.")
                || lower.starts_with("org.freedesktop.")
            {
                continue;
            }
            let matched = keys.iter().any(|k| {
                installed.iter().any(|a| apps::key_matches(k, a) || apps::key_matches(a, k))
                    || programs.iter().any(|p| p == k)
            });
            if matched || claimed.iter().any(|c| c.starts_with(&dir)) {
                continue;
            }
            let u = fsinfo::usage(&dir, scan.os(), scan.cancel);
            if u.bytes < scan.opts.leftover_min_bytes || u.newest_mtime.is_none_or(|m| m >= cutoff) {
                continue;
            }
            let mut f = Finding::new(
                &g.id,
                dir.clone(),
                u.bytes,
                FindingKind::AppLeftover,
                FileType::Folder,
                RiskLevel::Moderate,
                Action::quarantine(),
            )
            .label(Msg::new("apps-leftover-of").text("app", raw.clone()))
            .last_used(u.newest_used)
            .personal(false);
            f.preview = PreviewKind::Folder;
            g.items.push(f);
        }
    }
    g
}
