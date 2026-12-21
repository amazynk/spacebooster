//! Printing the `SPACEBOOSTER_PROFILE` phase breakdown.

use owo_colors::OwoColorize;
use spacebooster_core::profile::{self, Snapshot};

/// Dump the full `SPACEBOOSTER_PROFILE` breakdown to stdout. Called once
/// at end of scan. No-op when profiling is off.
pub(crate) fn print() {
    let Some(Snapshot { total, phases, targets }) = profile::global().snapshot() else {
        return;
    };

    println!();
    println!("{}", "▌ Profile (SPACEBOOSTER_PROFILE)".bright_magenta().bold().underline());
    if phases.is_empty() {
        println!("  {} (no phase markers recorded yet)", "·".bright_black());
    } else {
        for (lab, dur) in &phases {
            let pct =
                if total.as_secs_f64() > 0.0 { dur.as_secs_f64() / total.as_secs_f64() * 100.0 } else { 0.0 };
            println!("  {:>8.2}s  {:>5.1}%   {}", dur.as_secs_f64(), pct, lab.bright_white());
        }
    }
    if !targets.is_empty() {
        println!();
        println!(
            "  {} (top {} by wall time)",
            "Slowest targets".bright_white().bold(),
            targets.len().min(10)
        );
        for (name, dur) in targets.iter().take(10) {
            println!("    {:>8.2}s   {}", dur.as_secs_f64(), name);
        }
    }
    println!();
    println!("  {} {:.2}s", "Total measured".bright_white().bold(), total.as_secs_f64());
    println!(
        "  {} {}",
        "·".bright_black(),
        "unset SPACEBOOSTER_PROFILE to silence this breakdown.".bright_black()
    );
    println!();
}
