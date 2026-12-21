//! The app's settings, saved as `app.json` next to Spacebooster's state (`~/.spacebooster`).
//!
//! The command line's `config.toml` stays the user's file: the app reads its quarantine
//! defaults once, when there is no `app.json` yet, and never rewrites it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use spacebooster_core::find::{Area, model::Section};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [ThemeChoice; 3] = [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark];
}

/// The sections Settings lets people switch off (the developer one has its own switch).
pub const SECTIONS: [Section; 17] = [
    Section::Caches,
    Section::System,
    Section::Downloads,
    Section::Trash,
    Section::Apps,
    Section::Large,
    Section::Duplicates,
    Section::Cloud,
    Section::Screenshots,
    Section::Backups,
    Section::Games,
    Section::Models,
    Section::Containers,
    Section::Vms,
    Section::Video,
    Section::Photos,
    Section::Music,
];

/// The areas people can say they use, to show ones the search might miss ("Coding" is the
/// developer switch).
pub const USES: [Area; 6] = [Area::Video, Area::Games, Area::Photos, Area::Music, Area::Ai, Area::Developer];

pub const TTL_DAYS: [u32; 5] = [7, 14, 30, 60, 90];
pub const CAP_GB: [u64; 5] = [10, 25, 50, 100, 0];

// A settings file is mostly switches.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub theme: ThemeChoice,
    /// A language code, or `None` to follow the system.
    pub language: Option<String>,
    /// `None`: on when developer tools are found.
    pub developer: Option<bool>,
    /// Sections switched off.
    pub excluded: Vec<Section>,
    pub ttl_days: u32,
    /// Most space quarantine may use, in GB; 0 for no limit.
    pub cap_gb: u64,
    /// Index into the Duplicates screen's keep rules.
    pub keep_rule: usize,
    /// Areas the user said they use: shown even when the search finds nothing for them.
    pub uses: Vec<Area>,
    /// Home's "What do you use this computer for?" was hidden (Settings still has it).
    pub ask_hidden: bool,
    /// Sound effects, and their volume (an index into `sound::VOLUMES`).
    pub sound: bool,
    pub volume: usize,
    /// Suggest Amazynk's other apps where they fit, and the apps the user said no more to.
    pub suggest_apps: bool,
    pub dismissed_apps: Vec<String>,
    /// The first launch's welcome (Capy's onboarding) was seen to the end.
    pub welcomed: bool,
    /// Home shows every item in one list, biggest first, instead of the board.
    pub biggest_first: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::System,
            language: None,
            developer: None,
            excluded: Vec::new(),
            ttl_days: 30,
            cap_gb: 50,
            keep_rule: 0,
            uses: Vec::new(),
            ask_hidden: false,
            sound: true,
            volume: 1,
            suggest_apps: true,
            dismissed_apps: Vec::new(),
            welcomed: false,
            biggest_first: false,
        }
    }
}

impl Prefs {
    /// Read `path`; defaults (seeded from `config.toml`'s quarantine settings) when it's
    /// missing or unreadable.
    pub fn load(path: Option<&Path>) -> Self {
        let Some(path) = path else { return Self::default() };
        if let Ok(text) = std::fs::read_to_string(path) {
            serde_json::from_str(&text).unwrap_or_default()
        } else {
            let cfg = spacebooster_core::config::Config::load();
            let days = u32::try_from(cfg.quarantine_ttl.as_secs() / 86_400).unwrap_or(30).max(1);
            Self { ttl_days: days, cap_gb: cfg.quarantine_cap_gb, ..Self::default() }
        }
    }

    /// Write to `path` (best effort: a settings file that can't be written isn't worth an error
    /// dialog; the setting still applies until the app closes).
    pub fn save(&self, path: Option<&Path>) {
        let Some(path) = path else { return };
        let Ok(text) = serde_json::to_string_pretty(self) else { return };
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    /// Where the app keeps them by default.
    pub fn default_path() -> PathBuf {
        spacebooster_core::db::data_dir().join("app.json")
    }

    pub fn includes(&self, s: Section) -> bool {
        !self.excluded.contains(&s)
    }

    pub fn set_included(&mut self, s: Section, on: bool) {
        self.excluded.retain(|x| *x != s);
        if !on {
            self.excluded.push(s);
        }
    }

    /// Say the user uses `area`, or not.
    pub fn set_use(&mut self, area: Area, on: bool) {
        self.uses.retain(|a| *a != area);
        if on {
            self.uses.push(area);
        }
    }

    pub fn ttl_index(&self) -> usize {
        TTL_DAYS.iter().position(|d| *d == self.ttl_days).unwrap_or(2)
    }

    pub fn cap_index(&self) -> usize {
        CAP_GB.iter().position(|g| *g == self.cap_gb).unwrap_or(2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let path = dir.path().join("app.json");
        let mut p = Prefs { theme: ThemeChoice::Dark, language: Some("nl".into()), ..Prefs::default() };
        p.set_included(Section::Duplicates, false);
        p.set_use(Area::Games, true);
        p.set_use(Area::Music, true);
        p.set_use(Area::Games, false);
        p.save(Some(&path));
        let back = Prefs::load(Some(&path));
        assert_eq!(back, p);
        assert!(!back.includes(Section::Duplicates));
        assert!(back.includes(Section::Trash));
        assert_eq!(back.uses, [Area::Music]);
        std::fs::write(&path, "{ not json").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(Prefs::load(Some(&path)), Prefs::default());
        assert_eq!(Prefs::load(None), Prefs::default());
        assert_eq!(Prefs { ttl_days: 13, ..Prefs::default() }.ttl_index(), 2);
    }
}
