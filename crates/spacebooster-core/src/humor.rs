//! Global on/off switch for the app's wisecracks.
//!
//! Some users find the dry asides comforting. Some find them grating
//! at 2 AM during an incident. Both camps are valid. We default to
//! humor enabled and let the user flip it via:
//!
//!   - `config.toml`: `humor = false`
//!   - CLI: `--serious`
//!   - In-picker key: `H` toggles for the current session
//!
//! The toggle is a process-wide `AtomicBool`. Every site that emits a
//! quip should consult `enabled()` and fall back to a literal,
//! laconic message when humor is off.

use std::sync::atomic::{AtomicBool, Ordering};

static HUMOR_ON: AtomicBool = AtomicBool::new(true);
// Verbose lives next to humor since both are global UX toggles
// resolved at startup. Defaults to false (concise output).
static VERBOSE: AtomicBool = AtomicBool::new(false);

pub fn enabled() -> bool {
    HUMOR_ON.load(Ordering::Relaxed)
}

pub fn set_enabled(on: bool) {
    HUMOR_ON.store(on, Ordering::Relaxed);
}

pub fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

pub fn set_verbose(on: bool) {
    VERBOSE.store(on, Ordering::Relaxed);
}

/// Flip the current state. Returns the *new* value so callers can
/// produce an immediate "you just turned this on/off" notification.
pub fn toggle() -> bool {
    let new = !enabled();
    set_enabled(new);
    new
}

/// Pick a string from `funny` when humor is on; return `serious`
/// otherwise. The funny pool is rotated by clock nanoseconds so the
/// same code path produces different output across runs.
pub fn say(funny: &[&str], serious: &str) -> String {
    if !enabled() {
        return serious.to_string();
    }
    if funny.is_empty() {
        return serious.to_string();
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as usize);
    funny[nanos % funny.len()].to_string()
}

/// Status line printed when the user toggles humor in-app. The toggle
/// notification *itself* is allowed to be a little funny on the
/// switching-off side, because (a) the user just opted in to that one
/// last line, and (b) deadpan irony is exactly the right send-off.
pub fn toggle_message(now_on: bool) -> &'static str {
    if now_on {
        "Humor: ON. Hope you brought a sense of one."
    } else {
        "Humor: OFF. From here on we communicate exclusively in `du -sh`."
    }
}

// ─── ready-made quip pools for the rest of the app ──────────────────

pub const EMPTY_UNDO: &[&str] = &[
    "Nothing to undo. Either you're extremely careful or you haven't done anything yet.",
    "No quarantine sessions in flight. Suspiciously clean record.",
    "Undo would imply a do. There hasn't been one.",
    "The closet is empty. No skeletons to put back.",
];

pub const EMPTY_BROWSE: &[&str] = &[
    "No active quarantine sessions. There is nothing in the holding pen.",
    "Quarantine is empty. Spacebooster has nothing to confess.",
    "No detained files. They're all out there, living their best lives.",
];

pub const EMPTY_PICKS: &[&str] = &[
    "No targets selected — bold choice, doing nothing.",
    "Nothing picked. We will respect that.",
    "An empty cart, exited cleanly. Stoic.",
    "Zero items selected. Maybe next time.",
];

pub const CANCELLED: &[&str] = &[
    "Cleanup cancelled — nothing was touched. Your disk lives to clutter another day.",
    "Cancelled. The bytes remain where they were, smug.",
    "Backed out. The targets exhale.",
];

pub const DOCTOR_ALL_OK: &[&str] = &[
    "All checks passed.",
    "All checks passed. Alarmingly healthy.",
    "All checks passed. No drama detected.",
    "All checks passed. We checked twice.",
    "All checks passed. The disk is in disgustingly good shape.",
];

pub const SCAN_SPINNER: &[&str] = &[
    "rummaging",
    "judging your Downloads folder",
    "counting cargo targets",
    "asking caches if they're alright",
    "weighing your AI model collection",
    "tallying node_modules",
    "interrogating .git directories",
    "looking under the rug",
    "consulting the file gods",
];

pub const BIG_FREED_PREFIX: &[&str] =
    &["freed", "liberated", "exfiltrated", "evicted", "rescued from the disk"];

pub const KNAPSACK_HEADER: &[&str] = &[
    "Picking your cheapest set of regrets at this budget",
    "Optimising for the path of least re-download",
    "Computing the minimum-effort haul",
    "Choosing what to part with — minimising future tears",
];

pub const BENCH_FAST: &[&str] = &[
    "That's the kind of speed that makes SSD manufacturers proud.",
    "Cheetah numbers. Tell your friends.",
    "If this were a car you'd lose your license.",
];

pub const BENCH_MID: &[&str] = &[
    "Respectable. Disk's keeping up.",
    "Solid showing — neither fast enough to brag nor slow enough to complain.",
];

pub const BENCH_SLOW: &[&str] = &[
    "Please tell us this is an HDD.",
    "Was there a spinning sound? There was a spinning sound.",
    "Your disk seems to have feelings about being scanned.",
];

/// Convenience: same as `say(&pool, fallback)` but takes the fallback
/// as a `&str` and returns `String`, matching the common call shape.
pub fn pick(pool: &[&str], fallback: &str) -> String {
    say(pool, fallback)
}

/// If today is a culturally significant day, return a one-line
/// reminder. Returns `None` when humor is off or no day matches.
///
/// The list is intentionally conservative: only widely-observed
/// fixed-date holidays plus a couple of US/UK floating ones
/// (Mother's/Father's Day) computed from the rules. Cultural
/// neutrality is impossible; we err on the side of dryness.
pub fn special_day_reminder() -> Option<&'static str> {
    use chrono::{Datelike, Local, Weekday};
    if !enabled() {
        return None;
    }
    let today = Local::now().date_naive();
    let (month, day, weekday) = (today.month(), today.day(), today.weekday());

    // Fixed dates.
    let fixed: &[((u32, u32), &str)] = &[
        ((1, 1), "Happy new year. The disk you're cleaning is the same one as yesterday."),
        ((2, 14), "Valentine's Day. Hope you didn't forget. (We did mention it.)"),
        ((3, 8), "International Women's Day. Maybe call someone."),
        ((4, 1), "April 1st. Whatever else is in your terminal today, this report is sincere."),
        (
            (4, 22),
            "Earth Day. Reclaimed bytes don't reduce your carbon footprint, but they feel like they should.",
        ),
        ((10, 31), "Halloween. The scariest thing on this disk is the size of node_modules."),
        ((12, 24), "Christmas Eve. Reclaim some space before relatives ask why your laptop is slow."),
        ((12, 25), "Merry Christmas. The presents are wrapped, the disk is cleaner — well done."),
        ((12, 31), "New Year's Eve. End the year with fewer .DS_Store files than you started."),
    ];
    if let Some(&(_, msg)) = fixed.iter().find(|&&(d, _)| d == (month, day)) {
        return Some(msg);
    }

    // Mother's Day — US/UK/AU/CA convention: second Sunday of May.
    // (Other locales differ; we only flag the second Sunday.)
    if month == 5 && weekday == Weekday::Sun && (8..=14).contains(&day) {
        return Some("Mother's Day. You didn't forget your mom today, did you?");
    }

    // Father's Day — US/UK/CA convention: third Sunday of June.
    if month == 6 && weekday == Weekday::Sun && (15..=21).contains(&day) {
        return Some("Father's Day. Dad would appreciate a call before the disk does.");
    }

    // US Thanksgiving — fourth Thursday of November.
    if month == 11 && weekday == Weekday::Thu && (22..=28).contains(&day) {
        return Some("Happy Thanksgiving. Be grateful — your SSD doesn't complain.");
    }

    None
}
