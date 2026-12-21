//! Levels and ranks from what Spacebooster has freed over its lifetime (the Arcade design,
//! `prototype/arcade.html`): 10 XP per GB freed, ten levels from Rookie to Zero-Clutter Hero.

use crate::i18n::tr;

/// XP needed to reach each level; level 1 starts at 0.
const LEVELS: [u64; 10] = [0, 100, 250, 500, 900, 1500, 2400, 3600, 5200, 7500];

/// Every level: its number, the XP it starts at, and its rank.
pub fn ranks() -> Vec<(u32, u64, String)> {
    LEVELS
        .iter()
        .zip(1u32..)
        .map(|(xp, level)| (level, *xp, Level { level, into: 0, span: 0 }.rank()))
        .collect()
}

/// XP for bytes freed: 10 per GB (decimal), rounded.
#[must_use]
pub fn xp_of(bytes: u64) -> u64 {
    (bytes + 50_000_000) / 100_000_000
}

/// Where some XP puts you.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    /// 1 to 10.
    pub level: u32,
    /// XP past the start of this level, and how much the level spans (0 at the top level).
    pub into: u64,
    pub span: u64,
}

impl Level {
    #[must_use]
    pub fn at(xp: u64) -> Self {
        let i = LEVELS.iter().rposition(|&need| xp >= need).unwrap_or(0);
        let span = LEVELS.get(i + 1).map_or(0, |next| next - LEVELS[i]);
        Self { level: u32::try_from(i + 1).unwrap_or(1), into: xp - LEVELS[i], span }
    }

    /// How far through the level, 0 to 1 (1 at the top level).
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "a bar's fill")]
    pub fn fraction(&self) -> f32 {
        if self.span == 0 { 1.0 } else { self.into as f32 / self.span as f32 }
    }

    /// The rank's name, in the shown language.
    #[must_use]
    pub fn rank(&self) -> String {
        match self.level {
            1 => tr!("Rookie"),
            2 => tr!("Tidier"),
            3 => tr!("Sweeper"),
            4 => tr!("Declutterer"),
            5 => tr!("Space Maker"),
            6 => tr!("Deep Cleaner"),
            7 => tr!("Storage Ace"),
            8 => tr!("Disk Whisperer"),
            9 => tr!("Spotless Legend"),
            _ => tr!("Zero-Clutter Hero"),
        }
    }

    /// "40 / 150 XP", or "Top rank".
    #[must_use]
    pub fn progress(&self) -> String {
        if self.span == 0 { tr!("Top rank") } else { tr!("{} / {} XP", self.into, self.span) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    #[test]
    fn xp_is_ten_per_gb() {
        assert_eq!(xp_of(0), 0);
        assert_eq!(xp_of(GB), 10);
        assert_eq!(xp_of(GB / 20), 1);
        assert_eq!(xp_of(12 * GB + GB / 2), 125);
    }

    #[test]
    fn levels_follow_the_thresholds() {
        assert_eq!(Level::at(0), Level { level: 1, into: 0, span: 100 });
        assert_eq!(Level::at(99).level, 1);
        assert_eq!(Level::at(100), Level { level: 2, into: 0, span: 150 });
        assert_eq!(Level::at(260), Level { level: 3, into: 10, span: 250 });
        let top = Level::at(10_000);
        assert_eq!((top.level, top.span), (10, 0));
        assert!((top.fraction() - 1.0).abs() < f32::EPSILON);
        assert!((Level::at(175).fraction() - 0.5).abs() < f32::EPSILON);
    }
}
