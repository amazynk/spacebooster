//! Trophies (the Arcade design, `prototype/arcade.html`): twelve of them, kept between runs in
//! `trophies.json` beside the app's settings. Those about totals (the GB clubs, months in a
//! row) come from the cleanup history; the rest unlock when they happen and are written down.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::i18n::tr;

const GB: u64 = 1_000_000_000;

/// What's saved: the trophies unlocked (with when), and the counts trophies need.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Saved {
    #[serde(default)]
    pub unlocked: BTreeMap<String, i64>,
    /// Times something came back from the Safety net.
    #[serde(default)]
    pub restored: u64,
    /// The biggest single thing ever cleaned, in bytes.
    #[serde(default)]
    pub biggest: u64,
}

impl Saved {
    /// The file beside the settings file.
    pub fn path(prefs: Option<&Path>) -> Option<PathBuf> {
        prefs.and_then(Path::parent).map(|d| d.join("trophies.json"))
    }

    pub fn load(path: Option<&Path>) -> Self {
        path.and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Best effort, like the settings.
    pub fn save(&self, path: Option<&Path>) {
        let Some(path) = path else { return };
        let Ok(text) = serde_json::to_string_pretty(self) else { return };
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

/// What the trophies are judged on.
#[derive(Debug, Default, Clone, Copy)]
pub struct Facts {
    /// Freed over Spacebooster's lifetime, in bytes.
    pub lifetime: u64,
    /// Months in a row with a cleanup, up to this one or the last.
    pub streak: u32,
    pub restored: u64,
    pub biggest: u64,
}

/// How a trophy is earned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// Unlocks when it happens (the app calls [`Saved::unlock`]).
    Event,
    /// Anything freed, ever (cleanups from before trophies count too).
    Any,
    /// Freed this many GB all-time.
    Gb(u64),
    /// One thing this big, in GB.
    Biggest(u64),
    Restored,
    /// Months in a row.
    Streak(u32),
}

/// One trophy.
#[derive(Debug, Clone, Copy)]
pub struct Trophy {
    pub id: &'static str,
    pub icon: &'static str,
    rule: Rule,
}

pub const TROPHIES: [Trophy; 12] = [
    Trophy { id: "first", icon: "sparkle", rule: Rule::Any },
    Trophy { id: "g50", icon: "gem", rule: Rule::Gb(50) },
    Trophy { id: "g100", icon: "gem", rule: Rule::Gb(100) },
    Trophy { id: "g250", icon: "gem", rule: Rule::Gb(250) },
    Trophy { id: "big", icon: "large", rule: Rule::Biggest(10) },
    Trophy { id: "cache", icon: "layers", rule: Rule::Event },
    Trophy { id: "trash", icon: "trash", rule: Rule::Event },
    Trophy { id: "twin", icon: "duplicate", rule: Rule::Event },
    Trophy { id: "zone", icon: "star", rule: Rule::Event },
    Trophy { id: "spot", icon: "check", rule: Rule::Event },
    Trophy { id: "undo", icon: "undo", rule: Rule::Restored },
    Trophy { id: "streak", icon: "flame", rule: Rule::Streak(3) },
];

impl Trophy {
    pub fn name(&self) -> String {
        match self.id {
            "first" => tr!("First sweep"),
            "g50" => tr!("50 GB club"),
            "g100" => tr!("100 GB club"),
            "g250" => tr!("Quarter terabyte"),
            "big" => tr!("Heavy lifter"),
            "cache" => tr!("Cache crusher"),
            "trash" => tr!("Taking out the trash"),
            "twin" => tr!("Seeing double"),
            "zone" => tr!("Zone master"),
            "spot" => tr!("Spotless"),
            "undo" => tr!("Second thoughts"),
            _ => tr!("On a roll"),
        }
    }

    pub fn say(&self) -> String {
        match self.id {
            "first" => tr!("Clean anything"),
            "g50" => tr!("Free 50 GB all-time"),
            "g100" => tr!("Free 100 GB all-time"),
            "g250" => tr!("Free 250 GB all-time"),
            "big" => tr!("Clean one thing over 10 GB"),
            "cache" => tr!("Clear every safe app cache"),
            "trash" => tr!("Empty the Trash"),
            "twin" => tr!("Remove a duplicate"),
            "zone" => tr!("Get 3 stars in an area"),
            "spot" => tr!("Leave no safe space behind"),
            "undo" => tr!("Bring something back from the Safety net"),
            _ => tr!("Clean 3 months in a row"),
        }
    }

    /// How far along: done and needed, for a bar (`None` for a one-off).
    pub fn progress(&self, facts: &Facts) -> Option<(u64, u64)> {
        match self.rule {
            Rule::Event | Rule::Any | Rule::Restored | Rule::Biggest(_) => None,
            Rule::Gb(gb) => Some((facts.lifetime.min(gb * GB), gb * GB)),
            Rule::Streak(n) => Some((u64::from(facts.streak.min(n)), u64::from(n))),
        }
    }

    /// Whether the facts alone earn it (event trophies are earned by being unlocked).
    fn earned_by(&self, facts: &Facts) -> bool {
        match self.rule {
            Rule::Event => false,
            Rule::Any => facts.lifetime > 0,
            Rule::Gb(gb) => facts.lifetime >= gb * GB,
            Rule::Biggest(gb) => facts.biggest >= gb * GB,
            Rule::Restored => facts.restored > 0,
            Rule::Streak(n) => facts.streak >= n,
        }
    }
}

impl Saved {
    /// Unlock `id` now, if it isn't yet; true if it's new.
    pub fn unlock(&mut self, id: &str, now: i64) -> bool {
        if self.unlocked.contains_key(id) {
            return false;
        }
        self.unlocked.insert(id.to_string(), now);
        true
    }

    /// Unlock every trophy the facts earn; the ones that are new.
    pub fn check(&mut self, facts: &Facts, now: i64) -> Vec<&'static Trophy> {
        TROPHIES.iter().filter(|t| t.earned_by(facts) && self.unlock(t.id, now)).collect()
    }

    pub fn has(&self, id: &str) -> bool {
        self.unlocked.contains_key(id)
    }
}

/// The trophy with this id.
pub fn by_id(id: &str) -> Option<&'static Trophy> {
    TROPHIES.iter().find(|t| t.id == id)
}

/// Months in a row with a cleanup, counting back from this month (or the last, so a streak
/// isn't lost before this month's cleanup). `times` are Unix seconds.
pub fn streak(times: &[i64], now: i64) -> u32 {
    let month = |t: i64| {
        let (y, m) = year_month(t);
        y * 12 + i64::from(m)
    };
    let mut months: Vec<i64> = times.iter().map(|t| month(*t)).collect();
    months.sort_unstable();
    months.dedup();
    let this = month(now);
    let mut at = if months.contains(&this) { this } else { this - 1 };
    let mut n = 0;
    while months.contains(&at) {
        n += 1;
        at -= 1;
    }
    n
}

/// The UTC year and month (1 to 12) of Unix seconds `t`.
fn year_month(t: i64) -> (i64, u32) {
    // Howard Hinnant's days-to-civil.
    let z = t.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, u32::try_from(m).unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;
    // 15 Nov 2026, 12:00 UTC.
    const NOV: i64 = 1_794_744_000;

    #[test]
    fn months_are_utc_calendar_months() {
        assert_eq!(year_month(0), (1970, 1));
        assert_eq!(year_month(NOV), (2026, 11));
        assert_eq!(year_month(NOV + 20 * DAY), (2026, 12));
    }

    #[test]
    fn a_streak_counts_months_in_a_row() {
        assert_eq!(streak(&[], NOV), 0);
        assert_eq!(streak(&[NOV], NOV), 1);
        // October and September, nothing yet in November: still a streak of two.
        assert_eq!(streak(&[NOV - 31 * DAY, NOV - 61 * DAY], NOV), 2);
        // A gap breaks it.
        assert_eq!(streak(&[NOV, NOV - 61 * DAY], NOV), 1);
        assert_eq!(streak(&[NOV, NOV - 31 * DAY, NOV - 61 * DAY, NOV - 62 * DAY], NOV), 3);
    }

    #[test]
    fn facts_unlock_trophies_once() {
        let mut saved = Saved::default();
        let facts = Facts { lifetime: 60 * GB, streak: 3, restored: 0, biggest: 0 };
        let new: Vec<&str> = saved.check(&facts, 1).iter().map(|t| t.id).collect();
        assert_eq!(new, ["first", "g50", "streak"]);
        assert!(saved.check(&facts, 2).is_empty(), "already unlocked");
        assert!(saved.unlock("trash", 3));
        assert!(!saved.unlock("trash", 4));
        assert_eq!(by_id("g100").and_then(|t| t.progress(&facts)), Some((60 * GB, 100 * GB)));
    }

    #[test]
    fn saved_trophies_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trophies.json");
        let mut saved = Saved { restored: 2, ..Saved::default() };
        saved.unlock("trash", 5);
        saved.save(Some(&path));
        let back = Saved::load(Some(&path));
        assert!(back.has("trash"));
        assert_eq!(back.restored, 2);
        assert!(Saved::load(Some(&dir.path().join("missing.json"))).unlocked.is_empty());
    }
}
