use anyhow::Result;
use owo_colors::OwoColorize;
use spacebooster_core::{
    db,
    quarantine::{self, RestoreStrategy},
};

use crate::theme;

/// Show existing quarantine sessions and offer to restore / purge one.
/// Returns when the user chooses to exit the browser.
/// Outcome of the browse-quarantine flow. `BackToMenu` means we
/// shouldn't print the sponsor ad / exit the process — the caller
/// should re-display the post-scan menu so the user can pick again.
pub(crate) enum BrowseOutcome {
    Done,
    BackToMenu,
}

#[expect(
    clippy::too_many_lines,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
pub(crate) fn run_browse_quarantine(session_cursor: &mut usize) -> Result<BrowseOutcome> {
    let conn = db::open()?;
    let sessions = quarantine::list_sessions(&conn, false)?;
    if sessions.is_empty() {
        // Modal so the user definitely sees that Browse responded —
        // an inline println! flashing past behind a menu re-render
        // looked like nothing happened.
        let body = spacebooster_core::humor::pick(
            spacebooster_core::humor::EMPTY_BROWSE,
            "No active quarantine sessions. Nothing to browse.",
        );
        crate::picker::show_modal_message("Browse quarantine", &body, "press any key to return to the menu")?;
        return Ok(BrowseOutcome::BackToMenu);
    }
    theme::section("Quarantine sessions");
    let now = spacebooster_core::num::u64_to_i64(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
    );
    let labels: Vec<String> = sessions
        .iter()
        .map(|s| {
            let remaining = s.seconds_until_expiry(now);
            let ttl_label = if remaining <= 0 {
                "expired".bright_red().to_string()
            } else if remaining < 86_400 {
                format!("{}h left", remaining / 3600).bright_yellow().to_string()
            } else {
                format!("{}d left", remaining / 86_400).bright_white().to_string()
            };
            format!(
                "{}  {:>10}  {} items  ·  {}",
                s.id,
                theme::human_bytes(s.total_bytes),
                s.item_count,
                ttl_label
            )
        })
        .collect();
    // Custom single-select so `q` and Esc both back out to the menu
    // instead of quitting (dialoguer::Select doesn't bind `q`).
    // session_cursor remembers the row the user landed on last time
    // so re-entering the browse view doesn't snap back to the top.
    let pick = crate::picker::pick_single(
        "Pick a session",
        &labels,
        *session_cursor,
        /*allow_back=*/ true,
        /*inline=*/ false,
        // Every row in this picker drills into the session-action
        // menu — no terminal rows to exclude.
        /*terminal_rows=*/
        &[],
    )?;
    let session = match pick {
        Some(i) => {
            *session_cursor = i;
            &sessions[i]
        }
        None => return Ok(BrowseOutcome::BackToMenu),
    };

    // What now?
    theme::section(&format!("Session {}", session.id));
    let action_opts: Vec<String> = vec![
        "Restore everything in this session".into(),
        "Purge this session immediately (frees disk now)".into(),
        "Back".into(),
    ];
    let action = crate::picker::pick_single(
        "What do you want to do with this session?",
        &action_opts,
        0,
        /*allow_back=*/ true,
        /*inline=*/ false,
        // Restore + Purge are commit actions, Back is terminal.
        // None of them open a further sub-flow — Right would
        // surprise-fire whichever option the cursor is on, which
        // is particularly dangerous when "Purge immediately" is
        // one of the choices. Require Enter for all.
        /*terminal_rows=*/
        &[0, 1, 2],
    )?;

    match action {
        Some(0) => {
            // Restore — default to Refuse strategy (safest); CLI flag overrides
            // could come later.
            let mut conn = db::open()?;
            let outcomes = quarantine::restore_session(&mut conn, &session.id, RestoreStrategy::Refuse)?;
            theme::section("Restore");
            for o in &outcomes {
                match o {
                    quarantine::RestoreOutcome::Restored { to, bytes } => println!(
                        "  {} {:>10}  → {}",
                        "✓".bright_green(),
                        theme::human_bytes(*bytes),
                        to.display()
                    ),
                    quarantine::RestoreOutcome::Skipped { reason } => {
                        println!("  {} {}", "·".bright_black(), format!("skipped ({reason})").bright_black());
                    }
                    quarantine::RestoreOutcome::Conflict { existing_path } => println!(
                        "  {} {} {}",
                        "⚠".bright_yellow(),
                        format!("conflict at {}", existing_path.display()).bright_yellow(),
                        "(rerun with overwrite/rename strategy)".bright_black()
                    ),
                }
            }
        }
        Some(1) => {
            let mut conn = db::open()?;
            let bytes = quarantine::purge_session(&mut conn, &session.id, "manual")?;
            println!(
                "  {} purged {}; reclaimed {}",
                "✓".bright_green(),
                session.id.bright_cyan(),
                theme::bytes_coloured(bytes)
            );
        }
        _ => {}
    }
    Ok(BrowseOutcome::Done)
}

/// Format a unix-epoch expiry into a friendly relative string.
/// "{N}h left" / "{N}d left" with humor-on flavour: < 24 h gets a
/// "clock's ticking" tag, < 1 h gets a sterner one, expired gets the
/// usual red "expired".
pub(crate) fn ttl_label_humorous(remaining: i64) -> String {
    if remaining <= 0 {
        return "expired".bright_red().to_string();
    }
    if remaining < 3600 {
        let mins = remaining / 60;
        let base = format!("{mins}m left");
        return if spacebooster_core::humor::enabled() {
            format!("{base} — last call").bright_red().to_string()
        } else {
            base.bright_red().to_string()
        };
    }
    if remaining < 86_400 {
        let hrs = remaining / 3600;
        let base = format!("{hrs}h left");
        return if spacebooster_core::humor::enabled() {
            format!("{base} — clock's ticking").bright_yellow().to_string()
        } else {
            base.bright_yellow().to_string()
        };
    }
    format!("{}d left", remaining / 86_400).bright_white().to_string()
}

pub(crate) fn format_expiry(epoch: i64) -> String {
    let now = spacebooster_core::num::u64_to_i64(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
    );
    let secs = (epoch - now).max(0);
    if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}
