//! Printing the start-up safety report from `spacebooster_core::safety::safety_pass`.

use owo_colors::OwoColorize;
use spacebooster_core::safety::SafetyReport;

use crate::theme;

/// Print the report in a compact form. Silent when there's nothing
/// interesting to say.
pub(crate) fn print_safety_summary(rpt: &SafetyReport) {
    if rpt.orphan_sessions.is_empty() && !rpt.cap_warning && rpt.cap_purged == 0 && !rpt.stale_lock_dropped {
        return;
    }
    theme::section("Safety check");
    if !rpt.orphan_sessions.is_empty() {
        println!(
            "  {} {} orphan quarantine director(y/ies) detected — run `spacebooster doctor --reconstruct`",
            "⚠".bright_yellow(),
            rpt.orphan_sessions.len()
        );
    }
    if rpt.cap_purged > 0 {
        println!(
            "  {} quarantine hit cap; purged oldest sessions to free {}",
            "→".bright_cyan(),
            theme::human_bytes(rpt.cap_purged)
        );
    } else if rpt.cap_warning {
        println!(
            "  {} quarantine is {} of {} cap (>80%) — consider `spacebooster quarantine purge`",
            "⚠".bright_yellow(),
            theme::human_bytes(rpt.quarantine_bytes),
            theme::human_bytes(rpt.quarantine_cap_bytes),
        );
    }
    if rpt.stale_lock_dropped {
        println!("  {} dropped a stale lock from a previous crashed run", "·".bright_black());
    }
}
