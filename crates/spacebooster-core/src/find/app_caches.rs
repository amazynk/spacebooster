//! Browser, messaging and game-launcher caches, per OS.
//!
//! Messaging apps: caches only. Chats, message databases and attachments (Signal's `sql/` and
//! `attachments.noindex`, `WhatsApp`'s `IndexedDB`, Telegram's account data) are never listed.

use std::path::{Path, PathBuf};

use super::{
    engine::Scan,
    fsinfo,
    layout::{Layout, TargetOs},
    model::{Action, FileType, Finding, FindingKind, Group, Icon, Msg, RiskLevel, Section},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Browser,
    Messaging,
    Game,
}

/// One app's cache folders.
#[derive(Debug, Clone)]
pub struct CacheEntry {
    kind: Kind,
    pub app: &'static str,
    pub risk: RiskLevel,
    /// Folders whose contents are the cache (may contain one `*` segment).
    pub paths: Vec<PathBuf>,
}

fn entry(kind: Kind, app: &'static str, risk: RiskLevel, paths: Vec<PathBuf>) -> CacheEntry {
    CacheEntry { kind, app, risk, paths }
}

/// Electron's cache folders under an app's data folder.
fn electron(base: &Path) -> Vec<PathBuf> {
    [
        "Cache",
        "Code Cache",
        "GPUCache",
        "DawnCache",
        "DawnGraphiteCache",
        "DawnWebGPUCache",
        "Service Worker/CacheStorage",
    ]
    .iter()
    .map(|c| base.join(c))
    .collect()
}

/// Chromium-style browser caches under a "User Data" folder (every profile).
fn chromium(user_data: &Path) -> Vec<PathBuf> {
    vec![
        user_data.join("*").join("Cache"),
        user_data.join("*").join("Code Cache"),
        user_data.join("*").join("GPUCache"),
    ]
}

/// Every cache this layout's OS knows about (existing or not).
pub fn entries(l: &Layout) -> Vec<CacheEntry> {
    use Kind::{Browser, Game, Messaging};
    use RiskLevel::{Low, Safe};
    match l.os {
        TargetOs::Linux => {
            let c = &l.xdg_cache;
            let cfg = &l.xdg_config;
            let flat = l.home.join(".var/app");
            vec![
                entry(Browser, "Google Chrome", Safe, vec![c.join("google-chrome")]),
                entry(Browser, "Chromium", Safe, vec![c.join("chromium")]),
                entry(Browser, "Brave", Safe, vec![c.join("BraveSoftware")]),
                entry(Browser, "Microsoft Edge", Safe, vec![c.join("microsoft-edge")]),
                entry(Browser, "Vivaldi", Safe, vec![c.join("vivaldi")]),
                entry(Browser, "Firefox", Safe, vec![c.join("mozilla/firefox/*/cache2")]),
                entry(
                    Browser,
                    "Firefox (Flatpak)",
                    Safe,
                    vec![flat.join("org.mozilla.firefox/cache/mozilla/firefox/*/cache2")],
                ),
                entry(Messaging, "Signal", Safe, electron(&cfg.join("Signal"))),
                entry(Messaging, "WhatsApp", Safe, electron(&cfg.join("WhatsApp"))),
                entry(
                    Messaging,
                    "Telegram",
                    Low,
                    vec![
                        l.xdg_data.join("TelegramDesktop/tdata/user_data/cache"),
                        l.xdg_data.join("TelegramDesktop/tdata/user_data/media_cache"),
                        flat.join("org.telegram.desktop/data/TelegramDesktop/tdata/user_data/cache"),
                        flat.join("org.telegram.desktop/data/TelegramDesktop/tdata/user_data/media_cache"),
                    ],
                ),
                entry(Messaging, "Slack", Safe, electron(&cfg.join("Slack"))),
                entry(Messaging, "Discord", Safe, electron(&cfg.join("discord"))),
                entry(
                    Game,
                    "Steam",
                    Safe,
                    vec![
                        l.home.join(".steam/steam/steamapps/shadercache"),
                        l.xdg_data.join("Steam/steamapps/shadercache"),
                        flat.join("com.valvesoftware.Steam/.local/share/Steam/steamapps/shadercache"),
                    ],
                ),
                entry(
                    Game,
                    "Steam downloads",
                    Low,
                    vec![l.xdg_data.join("Steam/steamapps/temp"), l.home.join(".steam/steam/steamapps/temp")],
                ),
            ]
        }
        TargetOs::MacOs => {
            let caches = l.library("Caches");
            let support = l.library("Application Support");
            vec![
                entry(Browser, "Google Chrome", Safe, vec![caches.join("Google/Chrome")]),
                entry(Browser, "Brave", Safe, vec![caches.join("BraveSoftware")]),
                entry(Browser, "Microsoft Edge", Safe, vec![caches.join("Microsoft Edge")]),
                entry(Browser, "Firefox", Safe, vec![caches.join("Firefox/Profiles/*/cache2")]),
                entry(Browser, "Safari", Safe, vec![caches.join("com.apple.Safari")]),
                entry(Messaging, "Signal", Safe, electron(&support.join("Signal"))),
                entry(Messaging, "WhatsApp", Safe, vec![caches.join("net.whatsapp.WhatsApp")]),
                entry(
                    Messaging,
                    "Telegram",
                    Low,
                    vec![
                        support.join("Telegram Desktop/tdata/user_data/cache"),
                        support.join("Telegram Desktop/tdata/user_data/media_cache"),
                    ],
                ),
                entry(Messaging, "Slack", Safe, electron(&support.join("Slack"))),
                entry(Messaging, "Discord", Safe, electron(&support.join("discord"))),
                entry(Game, "Steam", Safe, vec![support.join("Steam/steamapps/shadercache")]),
                entry(
                    Game,
                    "Epic Games Launcher",
                    Safe,
                    vec![caches.join("com.epicgames.EpicGamesLauncher")],
                ),
            ]
        }
        TargetOs::Windows => {
            let local = &l.local_app_data;
            let roaming = &l.roaming_app_data;
            let steam: Vec<PathBuf> =
                l.program_files.iter().map(|p| p.join("Steam/steamapps/shadercache")).collect();
            vec![
                entry(Browser, "Google Chrome", Safe, chromium(&local.join("Google/Chrome/User Data"))),
                entry(Browser, "Microsoft Edge", Safe, chromium(&local.join("Microsoft/Edge/User Data"))),
                entry(Browser, "Brave", Safe, chromium(&local.join("BraveSoftware/Brave-Browser/User Data"))),
                entry(Browser, "Firefox", Safe, vec![local.join("Mozilla/Firefox/Profiles/*/cache2")]),
                entry(Messaging, "Signal", Safe, electron(&roaming.join("Signal"))),
                entry(Messaging, "WhatsApp", Safe, electron(&roaming.join("WhatsApp"))),
                entry(
                    Messaging,
                    "Telegram",
                    Low,
                    vec![
                        roaming.join("Telegram Desktop/tdata/user_data/cache"),
                        roaming.join("Telegram Desktop/tdata/user_data/media_cache"),
                    ],
                ),
                entry(Messaging, "Slack", Safe, electron(&roaming.join("Slack"))),
                entry(Messaging, "Discord", Safe, electron(&roaming.join("discord"))),
                entry(Game, "Steam", Safe, steam),
                entry(
                    Game,
                    "Epic Games Launcher",
                    Safe,
                    vec![local.join("EpicGamesLauncher/Saved/webcache*")],
                ),
                entry(
                    Game,
                    "Battle.net",
                    Low,
                    vec![
                        l.program_data.join("Battle.net/Setup"),
                        l.program_data.join("Blizzard Entertainment/Battle.net/Cache"),
                    ],
                ),
            ]
        }
    }
}

/// Expand one `*` segment (a whole segment, or a prefix like `webcache*`).
pub fn expand(pattern: &Path) -> Vec<PathBuf> {
    let mut base = PathBuf::new();
    let comps: Vec<_> = pattern.components().collect();
    for (i, c) in comps.iter().enumerate() {
        let s = c.as_os_str().to_string_lossy();
        if let Some(prefix) = s.strip_suffix('*') {
            let rest: PathBuf = comps[i + 1..].iter().collect();
            return fsinfo::children(&base)
                .into_iter()
                .filter(|p| {
                    p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(prefix))
                        && fsinfo::lstat(p).is_some_and(|st| st.is_dir)
                })
                .map(|p| p.join(&rest))
                .filter(|p| p.exists())
                .collect();
        }
        base.push(c);
    }
    if base.exists() { vec![base] } else { Vec::new() }
}

/// Existing cache folders this detector claims (so broader detectors can skip them).
pub fn claimed(l: &Layout) -> Vec<PathBuf> {
    entries(l).iter().flat_map(|e| e.paths.iter().flat_map(|p| expand(p))).collect()
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let mut browsers = Group::new(
        "caches.browsers",
        Section::Caches,
        Icon::Browser,
        Msg::new("caches-browsers-title"),
        Msg::new("caches-browsers-why"),
    );
    let mut messaging = Group::new(
        "caches.messaging",
        Section::Caches,
        Icon::Chat,
        Msg::new("caches-messaging-title"),
        Msg::new("caches-messaging-why"),
    );
    let mut games = Group::new(
        "caches.games",
        Section::Caches,
        Icon::Game,
        Msg::new("caches-games-title"),
        Msg::new("caches-games-why"),
    );
    let mut live = super::engine::Live::new();
    for e in entries(scan.layout()) {
        for pattern in &e.paths {
            for path in expand(pattern) {
                if scan.cancelled() {
                    return;
                }
                if fsinfo::lstat(&path).is_none_or(|s| !s.is_dir) {
                    continue;
                }
                let size = fsinfo::usage(&path, scan.os(), scan.cancel).bytes;
                let group = match e.kind {
                    Kind::Browser => &mut browsers,
                    Kind::Messaging => &mut messaging,
                    Kind::Game => &mut games,
                };
                let f = Finding::new(
                    &group.id,
                    path,
                    size,
                    FindingKind::FolderContents,
                    FileType::Folder,
                    e.risk,
                    Action::quarantine_contents(),
                )
                .label(Msg::new("cache-of-app").text("app", e.app))
                .note(Msg::new("in-use-skip"))
                .personal(false)
                .recommended(e.risk == RiskLevel::Safe);
                group.items.push(f);
                live.send(&[&browsers, &messaging, &games], emit);
            }
        }
    }
    for g in [browsers, messaging, games] {
        emit(g);
    }
}
