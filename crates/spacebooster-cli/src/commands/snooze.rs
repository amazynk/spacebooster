use std::path::PathBuf;

use anyhow::Result;
use owo_colors::OwoColorize;

use crate::{cli::SnoozeCmd, theme};

/// `spacebooster snooze` dispatcher. All variants are SQLite-only —
/// no filesystem walk.
pub(crate) fn cmd_snooze(sub: SnoozeCmd) -> Result<()> {
    use crate::cli::SnoozeCmd::{Add, Clear, List, Remove};
    let conn = spacebooster_core::db::open()?;
    let default_root = || -> std::path::PathBuf { dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")) };
    match sub {
        List { all, root } => {
            let rows = spacebooster_core::db::list_snoozes(&conn, root.as_deref(), all);
            if rows.is_empty() {
                println!("  {} {}", "·".bright_black(), "No snoozes recorded.".bright_white());
                return Ok(());
            }
            theme::section("Snoozed targets");
            let now = chrono::Utc::now().timestamp();
            for r in &rows {
                let remaining = r.until - now;
                let status = if remaining > 0 {
                    let days = remaining / 86_400;
                    let hours = (remaining % 86_400) / 3600;
                    if days > 0 {
                        format!("{days}d {hours}h left").bright_green().to_string()
                    } else {
                        format!("{hours}h left").bright_yellow().to_string()
                    }
                } else {
                    "expired".bright_black().to_string()
                };
                println!(
                    "  {}  {}  {}  {}",
                    status,
                    r.target_id.bright_cyan(),
                    r.target_name.bright_white(),
                    format!("({})", r.root.display()).bright_black()
                );
            }
        }
        Add { target_id, days, root } => {
            let root = root.unwrap_or_else(default_root);
            // Look up a friendly display name if the catalogue
            // happens to know about this id; otherwise we record
            // the id itself so `list` is still legible.
            let name = spacebooster_core::targets::builtin()
                .into_iter()
                .find(|t| t.id == target_id)
                .map_or_else(|| target_id.clone(), |t| t.name);
            spacebooster_core::db::snooze_target(&conn, &target_id, &name, &root, days)?;
            println!(
                "  {} snoozed {} for {} days at {}.",
                "✓".bright_green(),
                target_id.bright_cyan(),
                days.to_string().bright_white(),
                root.display().to_string().bright_black()
            );
        }
        Remove { target_id, root } => {
            let root = root.unwrap_or_else(default_root);
            spacebooster_core::db::unsnooze_target(&conn, &target_id, &root)?;
            println!(
                "  {} cleared snooze on {} at {}.",
                "✓".bright_green(),
                target_id.bright_cyan(),
                root.display().to_string().bright_black()
            );
        }
        Clear { root } => {
            let n = spacebooster_core::db::clear_snoozes(&conn, root.as_deref())?;
            println!(
                "  {} cleared {} snooze row(s){}.",
                "✓".bright_green(),
                n.to_string().bright_white(),
                root.map_or_default(|r| format!(" under {}", r.display()))
            );
        }
    }
    Ok(())
}
