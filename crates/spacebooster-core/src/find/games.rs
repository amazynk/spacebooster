//! Installed games: each game with its size and when it was last
//! played, one group per launcher. Games are removed **through the launcher**, so they stay in
//! the library and can be installed again; nothing here is ever ticked.
//!
//! - Steam: every library in `steamapps/libraryfolders.vdf`; each `appmanifest_<id>.acf` gives
//!   the name, folder and `LastPlayed`. When the manifest has no date, `localconfig.vdf` (per
//!   Steam user) has one; else the install folder's date stands in. Removal opens
//!   `steam://uninstall/<appid>`. Steam's own tools (Proton, runtimes, redistributables) are
//!   listed but not offered.
//! - Epic: the launcher's `*.item` manifests; removal is in the launcher's library.
//!
//! Shader caches and download leftovers stay in Caches (`app_caches`).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use super::{
    engine::Scan,
    fsinfo,
    layout::TargetOs,
    model::{
        Action, FileType, Finding, FindingKind, Group, Icon, Msg, OsCommand, RiskLevel, Section, UsedSource,
    },
};

// ───────────────────────────── VDF ─────────────────────────────

/// Valve's `KeyValues` text format: `"key" "value"` and `"key" { … }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vdf {
    Str(String),
    Map(Vec<(String, Vdf)>),
}

impl Vdf {
    /// Parse a whole file; unreadable parts are skipped rather than failing it.
    pub fn parse(text: &str) -> Vdf {
        let tokens = tokenize(text);
        let mut pos = 0;
        Vdf::Map(parse_map(&tokens, &mut pos))
    }

    /// The child `key`, ignoring case (Steam isn't consistent about it).
    pub fn get(&self, key: &str) -> Option<&Vdf> {
        match self {
            Vdf::Map(entries) => entries.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v),
            Vdf::Str(_) => None,
        }
    }

    /// The child at `path`, one key per level.
    pub fn at(&self, path: &[&str]) -> Option<&Vdf> {
        path.iter().try_fold(self, |node, key| node.get(key))
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Vdf::Str(s) => Some(s),
            Vdf::Map(_) => None,
        }
    }

    pub fn entries(&self) -> &[(String, Vdf)] {
        match self {
            Vdf::Map(e) => e,
            Vdf::Str(_) => &[],
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Str(String),
    Open,
    Close,
}

fn tokenize(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => out.push(Token::Open),
            '}' => out.push(Token::Close),
            '"' => {
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(other) => s.push(other),
                            None => {}
                        },
                        '"' => break,
                        _ => s.push(c),
                    }
                }
                out.push(Token::Str(s));
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            c if c.is_whitespace() => {}
            _ => {
                // An unquoted word.
                let mut s = String::from(c);
                while let Some(&n) = chars.peek() {
                    if n.is_whitespace() || n == '{' || n == '}' || n == '"' {
                        break;
                    }
                    s.push(n);
                    chars.next();
                }
                out.push(Token::Str(s));
            }
        }
    }
    out
}

fn parse_map(tokens: &[Token], pos: &mut usize) -> Vec<(String, Vdf)> {
    let mut entries = Vec::new();
    while let Some(t) = tokens.get(*pos) {
        *pos += 1;
        let key = match t {
            Token::Str(k) => k.clone(),
            Token::Close => return entries,
            Token::Open => {
                // A block without a key: keep its contents under an empty key.
                entries.push((String::new(), Vdf::Map(parse_map(tokens, pos))));
                continue;
            }
        };
        match tokens.get(*pos) {
            Some(Token::Str(v)) => {
                *pos += 1;
                entries.push((key, Vdf::Str(v.clone())));
            }
            Some(Token::Open) => {
                *pos += 1;
                entries.push((key, Vdf::Map(parse_map(tokens, pos))));
            }
            Some(Token::Close) | None => {}
        }
    }
    entries
}

fn read_vdf(path: &Path) -> Option<Vdf> {
    std::fs::read_to_string(path).ok().map(|t| Vdf::parse(&t))
}

// ───────────────────────────── Steam ─────────────────────────────

/// Where Steam keeps itself, per OS.
fn steam_roots(scan: &Scan<'_>) -> Vec<PathBuf> {
    let l = scan.layout();
    match l.os {
        TargetOs::MacOs => vec![l.library("Application Support/Steam")],
        TargetOs::Windows => l.program_files.iter().map(|p| p.join("Steam")).collect(),
        TargetOs::Linux => vec![
            l.home_path(".steam/steam"),
            l.xdg_data.join("Steam"),
            l.home_path(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        ],
    }
}

/// Steam's own pieces: listed, never offered.
const STEAM_TOOL_IDS: &[&str] = &["228980", "1070560", "1391110", "1628350", "1493710"];
const STEAM_TOOL_PREFIXES: &[&str] = &["Proton", "Steam Linux Runtime", "Steamworks Common"];

fn is_steam_tool(appid: &str, name: &str) -> bool {
    STEAM_TOOL_IDS.contains(&appid) || STEAM_TOOL_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// The same folder reached two ways (`~/.steam/steam` is often a link) counts once.
fn same_place(seen: &mut Vec<PathBuf>, p: &Path) -> bool {
    let key = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if seen.contains(&key) {
        return true;
    }
    seen.push(key);
    false
}

/// Library folders: the Steam folder itself and every `path` in `libraryfolders.vdf`.
fn libraries(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![root.to_path_buf()];
    if let Some(v) = read_vdf(&root.join("steamapps/libraryfolders.vdf"))
        && let Some(list) = v.get("libraryfolders")
    {
        for (_, lib) in list.entries() {
            if let Some(p) = lib.str("path") {
                out.push(PathBuf::from(p));
            }
        }
    }
    out
}

/// `appid → LastPlayed` from every user's `localconfig.vdf`, newest across users.
fn played_dates(root: &Path) -> BTreeMap<String, i64> {
    let mut out: BTreeMap<String, i64> = BTreeMap::new();
    for user in fsinfo::children(&root.join("userdata")) {
        let Some(v) = read_vdf(&user.join("config/localconfig.vdf")) else { continue };
        let Some(apps) = v.at(&["UserLocalConfigStore", "Software", "Valve", "Steam", "apps"]) else {
            continue;
        };
        for (id, app) in apps.entries() {
            if let Some(t) = app.str("LastPlayed").and_then(|s| s.parse::<i64>().ok()).filter(|t| *t > 0) {
                let slot = out.entry(id.clone()).or_insert(t);
                *slot = (*slot).max(t);
            }
        }
    }
    out
}

/// Open a launcher link the way the OS does.
fn open_url(os: TargetOs, url: &str) -> OsCommand {
    match os {
        TargetOs::MacOs => OsCommand::new("open", &[url]),
        TargetOs::Windows => OsCommand::new("cmd", &["/C", "start", "", url]),
        TargetOs::Linux => OsCommand::new("xdg-open", &[url]),
    }
}

fn steam(scan: &Scan<'_>) -> Group {
    let mut g = Group::new(
        "games.steam",
        Section::Games,
        Icon::Game,
        Msg::new("games-launcher-title").text("launcher", "Steam"),
        Msg::new("games-steam-why"),
    );
    let mut seen_roots = Vec::new();
    let mut seen_libs = Vec::new();
    let mut seen_games = Vec::new();
    for root in steam_roots(scan) {
        if !root.join("steamapps").is_dir() || same_place(&mut seen_roots, &root) {
            continue;
        }
        let played = played_dates(&root);
        for lib in libraries(&root) {
            let apps = lib.join("steamapps");
            if !apps.is_dir() || same_place(&mut seen_libs, &apps) {
                continue;
            }
            for manifest in fsinfo::children(&apps) {
                if scan.cancelled() {
                    return g;
                }
                let name = fsinfo::name_of(&manifest);
                if !(name.starts_with("appmanifest_") && fsinfo::has_ext(&name, "acf")) {
                    continue;
                }
                let Some(v) = read_vdf(&manifest) else { continue };
                let Some(state) = v.get("AppState") else { continue };
                let (Some(appid), Some(dir)) = (state.str("appid"), state.str("installdir")) else {
                    continue;
                };
                let folder = apps.join("common").join(dir);
                if !folder.is_dir() || seen_games.contains(&appid.to_string()) {
                    continue;
                }
                seen_games.push(appid.to_string());
                let title = state.str("name").unwrap_or(dir).to_string();
                let usage = fsinfo::usage(&folder, scan.os(), scan.cancel);
                let last_played = state
                    .str("LastPlayed")
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|t| *t > 0)
                    .or_else(|| played.get(appid).copied());
                let (when, source) = match last_played {
                    Some(t) => (Some(t), UsedSource::Played),
                    None => (usage.newest_mtime, UsedSource::Changed),
                };
                let action = if is_steam_tool(appid, &title) {
                    Action::None { reason: Msg::new("games-steam-tool") }
                } else {
                    Action::OpenUninstaller {
                        command: open_url(scan.os(), &format!("steam://uninstall/{appid}")),
                    }
                };
                let f = Finding::new(
                    &g.id,
                    folder,
                    usage.bytes,
                    FindingKind::Folder,
                    FileType::Folder,
                    RiskLevel::Moderate,
                    action,
                )
                .label(Msg::new("games-game").text("name", title))
                .used(when.filter(|t| *t <= scan.ctx.now + 86_400), source)
                .note(Msg::new("games-steam-how"))
                .personal(false)
                .recommended(false);
                g.items.push(f);
            }
        }
    }
    g
}

// ───────────────────────────── Epic ─────────────────────────────

fn epic_manifests(scan: &Scan<'_>) -> Option<PathBuf> {
    let l = scan.layout();
    match l.os {
        TargetOs::MacOs => Some(l.library("Application Support/Epic/EpicGamesLauncher/Data/Manifests")),
        TargetOs::Windows => Some(l.program_data.join("Epic/EpicGamesLauncher/Data/Manifests")),
        TargetOs::Linux => None,
    }
}

fn epic(scan: &Scan<'_>) -> Group {
    let mut g = Group::new(
        "games.epic",
        Section::Games,
        Icon::Game,
        Msg::new("games-launcher-title").text("launcher", "Epic Games"),
        Msg::new("games-epic-why"),
    );
    let Some(dir) = epic_manifests(scan) else { return g };
    let open = match scan.os() {
        TargetOs::MacOs => OsCommand::new("open", &["-a", "Epic Games Launcher"]),
        os => open_url(os, "com.epicgames.launcher://store/library"),
    };
    for item in fsinfo::children(&dir) {
        if scan.cancelled() {
            break;
        }
        if !fsinfo::has_ext(&fsinfo::name_of(&item), "item") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&item) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let Some(location) = v.get("InstallLocation").and_then(|s| s.as_str()).map(PathBuf::from) else {
            continue;
        };
        if !location.is_dir() {
            continue;
        }
        let name = v
            .get("DisplayName")
            .and_then(|s| s.as_str())
            .map_or_else(|| fsinfo::name_of(&location), str::to_string);
        let usage = fsinfo::usage(&location, scan.os(), scan.cancel);
        g.items.push(
            Finding::new(
                &g.id,
                location,
                usage.bytes,
                FindingKind::Folder,
                FileType::Folder,
                RiskLevel::Moderate,
                Action::OpenUninstaller { command: open.clone() },
            )
            .label(Msg::new("games-game").text("name", name))
            .used(usage.newest_mtime.filter(|t| *t <= scan.ctx.now + 86_400), UsedSource::Changed)
            .note(Msg::new("games-epic-how"))
            .personal(false)
            .recommended(false),
        );
    }
    g
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    for mut g in [steam(scan), epic(scan)] {
        if scan.cancelled() {
            return;
        }
        if g.items.is_empty() {
            continue;
        }
        // Played longest ago first; never played (no date) at the very top.
        g.items.sort_by_key(|f| f.last_used.unwrap_or(i64::MIN));
        emit(g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vdf_reads_nested_blocks_quotes_and_comments() {
        let v = Vdf::parse(
            r#"// a comment
"libraryfolders"
{
    "0"
    {
        "path"      "C:\\Program Files (x86)\\Steam"
        "apps" { "228980" "1234" }
    }
    "1" { "path" "D:\\Games" }
}"#,
        );
        let list = v.get("LibraryFolders").unwrap();
        assert_eq!(list.entries().len(), 2);
        assert_eq!(list.at(&["0", "path"]), Some(&Vdf::Str(r"C:\Program Files (x86)\Steam".into())));
        assert_eq!(list.at(&["1"]).unwrap().str("path"), Some(r"D:\Games"));
        assert_eq!(list.at(&["0", "apps"]).unwrap().str("228980"), Some("1234"));
    }

    #[test]
    fn steam_tools_are_recognised() {
        assert!(is_steam_tool("228980", "Steamworks Common Redistributables"));
        assert!(is_steam_tool("999", "Proton 9.0"));
        assert!(!is_steam_tool("620", "Portal 2"));
    }
}
