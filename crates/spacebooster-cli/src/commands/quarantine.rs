use anyhow::Result;
use owo_colors::OwoColorize;
use spacebooster_core::{
    config as sb_config, db,
    quarantine::{self, RestoreStrategy},
};

use super::browse::ttl_label_humorous;
use crate::theme;

/// `spacebooster undo` — restore the most recent quarantine session.
/// This is a quality-of-life shortcut over `quarantine restore <id>`:
/// the user doesn't have to look up the id (and at the precise moment
/// they realise they shouldn't have cleaned something, looking up an
/// id is the last thing they want to do).
/// Resolve a CLI-supplied `--strategy <…>` against the config-level
/// default. CLI flag wins when present; otherwise we read
/// `default_restore_strategy` from `config.toml`. Unknown / unset
/// values fall back to `Prompt`.
pub(crate) fn resolve_restore_strategy(cli: Option<crate::cli::RestoreStrategyArg>) -> RestoreStrategy {
    if let Some(s) = cli {
        return s.into();
    }
    let cfg = sb_config::Config::load();
    match cfg.default_restore_strategy.as_str() {
        "refuse" => RestoreStrategy::Refuse,
        "rename" => RestoreStrategy::Rename,
        "overwrite" => RestoreStrategy::Overwrite,
        _ => RestoreStrategy::Prompt,
    }
}

pub(crate) fn cmd_undo(strategy: RestoreStrategy) -> Result<()> {
    let mut conn = db::open()?;
    let sessions = quarantine::list_sessions(&conn, /*include_purged=*/ false)?;
    let latest = if let Some(s) = sessions.first() {
        s.clone()
    } else {
        println!(
            "  {} {}",
            "·".bright_black(),
            spacebooster_core::humor::pick(
                spacebooster_core::humor::EMPTY_UNDO,
                "No active quarantine sessions — nothing to undo.",
            )
            .bright_white()
        );
        return Ok(());
    };

    theme::section(&format!("Undoing most recent quarantine session ({})", latest.id));
    let outcomes = quarantine::restore_session(&mut conn, &latest.id, strategy)?;

    let mut restored = 0usize;
    let mut conflicts = 0usize;
    let mut skipped = 0usize;
    for o in &outcomes {
        match o {
            spacebooster_core::quarantine::RestoreOutcome::Restored { to, bytes } => {
                println!(
                    "  {} {:>10}  {}",
                    "↩".bright_green(),
                    theme::human_bytes(*bytes),
                    to.display().to_string().bright_cyan()
                );
                restored += 1;
            }
            spacebooster_core::quarantine::RestoreOutcome::Conflict { existing_path } => {
                println!(
                    "  {} {} {}",
                    "⚠".bright_yellow(),
                    existing_path.display().to_string().bright_cyan(),
                    "(something already there — pass --strategy overwrite|rename)".bright_black()
                );
                conflicts += 1;
            }
            spacebooster_core::quarantine::RestoreOutcome::Skipped { reason } => {
                println!("  {} {}", "·".bright_black(), reason.bright_black());
                skipped += 1;
            }
        }
    }

    // If we got conflicts AND we're attached to a TTY AND the initial
    // strategy was the default Refuse, give the user a one-shot
    // interactive retry — picking a non-Refuse strategy and replaying
    // the restore just for the conflicting items.
    if conflicts > 0
        && matches!(strategy, RestoreStrategy::Refuse)
        && std::io::IsTerminal::is_terminal(&std::io::stdout())
        && let Some(retry) = prompt_conflict_strategy(conflicts)
    {
        let again = quarantine::restore_session(&mut conn, &latest.id, retry)?;
        let mut more = 0usize;
        for o in &again {
            if let spacebooster_core::quarantine::RestoreOutcome::Restored { to, bytes } = o {
                println!(
                    "  {} {:>10}  {}",
                    "↩".bright_green(),
                    theme::human_bytes(*bytes),
                    to.display().to_string().bright_cyan()
                );
                more += 1;
            }
        }
        restored += more;
        conflicts = conflicts.saturating_sub(more);
    }

    println!();
    println!(
        "  {} {} restored · {} conflicts · {} skipped",
        "Undo:".bright_white().bold(),
        restored.to_string().bright_green(),
        conflicts.to_string().bright_yellow(),
        skipped.to_string().bright_black(),
    );
    theme::print_sponsor_ad();
    Ok(())
}

pub(crate) fn cmd_quarantine(sub: crate::cli::QuarantineCmd) -> Result<()> {
    use crate::cli::QuarantineCmd as Q;
    match sub {
        Q::List { all } => quarantine_list(all),
        Q::Show { session_id } => quarantine_show(&session_id),
        Q::Restore { target, strategy } => quarantine_restore(&target, resolve_restore_strategy(strategy)),
        Q::Purge { session_id, all } => quarantine_purge(session_id, all),
    }
}

pub(crate) fn quarantine_list(all: bool) -> Result<()> {
    let conn = db::open()?;
    let sessions = quarantine::list_sessions(&conn, all)?;
    theme::section(if all { "Quarantine sessions (including purged)" } else { "Active quarantine sessions" });
    if sessions.is_empty() {
        println!("  {}", "(none)".bright_black());
        return Ok(());
    }
    let now = spacebooster_core::num::u64_to_i64(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
    );
    for s in &sessions {
        let when = chrono::DateTime::from_timestamp(s.created_at, 0)
            .map_or_else(|| s.created_at.to_string(), |dt| dt.format("%Y-%m-%d %H:%M").to_string());
        let ttl = if let Some(purged) = s.purged_at {
            let p_when = chrono::DateTime::from_timestamp(purged, 0)
                .map_or_else(|| purged.to_string(), |dt| dt.format("%Y-%m-%d %H:%M").to_string());
            format!("purged {} ({})", p_when, s.purge_reason.as_deref().unwrap_or("?"))
                .bright_black()
                .to_string()
        } else {
            let remaining = s.seconds_until_expiry(now);
            ttl_label_humorous(remaining)
        };
        let tag_part = match s.tag.as_deref() {
            Some(t) if !t.is_empty() => format!("  ⌗ {}", t.bright_magenta()),
            _ => String::new(),
        };
        println!(
            "  {}{}  {} items · {}  ({}  ·  {})",
            s.id.bright_cyan(),
            tag_part,
            s.item_count.to_string().bright_white(),
            theme::bytes_coloured(s.total_bytes),
            when.bright_black(),
            ttl,
        );
    }
    println!();
    println!(
        "  {} session(s){}",
        sessions.len().to_string().bright_white().bold(),
        if all { "" } else { " — pass --all to include purged" }
    );
    Ok(())
}

pub(crate) fn quarantine_show(session_id: &str) -> Result<()> {
    let conn = db::open()?;
    let Some(session) = quarantine::get_session(&conn, session_id)? else {
        return Err(anyhow::anyhow!(
            "no session with id '{session_id}' (use `spacebooster quarantine list`)"
        ));
    };
    let items = quarantine::list_items(&conn, session_id)?;
    theme::section(&format!("Session {session_id}"));
    println!(
        "  {} items · {} total · created {}",
        items.len(),
        theme::bytes_coloured(session.total_bytes),
        chrono::DateTime::from_timestamp(session.created_at, 0)
            .map_or_default(|d| d.format("%Y-%m-%d %H:%M").to_string())
    );
    println!();
    for it in &items {
        let restored =
            if it.restored_at.is_some() { " · restored".bright_green().to_string() } else { String::new() };
        println!(
            "  #{} {} [{}] [{}/{}] {}{}",
            it.id.to_string().bright_black(),
            theme::human_bytes(it.original_bytes),
            it.cleanup_method.as_str().bright_black(),
            it.risk.bright_black(),
            it.category.bright_black(),
            it.original_path.display().to_string().bright_cyan(),
            restored
        );
    }
    Ok(())
}

pub(crate) fn quarantine_restore(
    target: &str,
    strategy: spacebooster_core::quarantine::RestoreStrategy,
) -> Result<()> {
    let mut conn = db::open()?;
    // Accept `<session_id>` or `<session_id>/<item_id>`.
    if let Some((session_id, item_part)) = target.split_once('/') {
        let item_id: i64 = item_part
            .parse()
            .map_err(|_| anyhow::anyhow!("expected `<session_id>/<item_id>`, got '{target}'"))?;
        if quarantine::get_session(&conn, session_id)?.is_none() {
            return Err(anyhow::anyhow!("no session with id '{session_id}'"));
        }
        let strategy = resolve_strategy_for_terminal(strategy);
        let outcome = quarantine::restore_item(&mut conn, item_id, strategy)?;
        print_restore_outcome(&outcome);
    } else {
        if quarantine::get_session(&conn, target)?.is_none() {
            return Err(anyhow::anyhow!("no session with id '{target}'"));
        }
        let strategy = resolve_strategy_for_terminal(strategy);
        let outcomes = quarantine::restore_session(&mut conn, target, strategy)?;
        theme::section(&format!("Restoring session {target}"));
        for o in &outcomes {
            print_restore_outcome(o);
        }
        println!("  {} {} item(s) processed", "·".bright_black(), outcomes.len().to_string().bright_white());
    }
    Ok(())
}

pub(crate) fn resolve_strategy_for_terminal(
    s: spacebooster_core::quarantine::RestoreStrategy,
) -> spacebooster_core::quarantine::RestoreStrategy {
    use std::io::IsTerminal;

    use spacebooster_core::quarantine::RestoreStrategy as R;
    if matches!(s, R::Prompt) && !std::io::stdin().is_terminal() {
        return R::Refuse;
    }
    s
}

pub(crate) fn print_restore_outcome(o: &spacebooster_core::quarantine::RestoreOutcome) {
    use spacebooster_core::quarantine::RestoreOutcome as O;
    match o {
        O::Restored { to, bytes } => println!(
            "  {} {:>10}  → {}",
            "✓".bright_green(),
            theme::human_bytes(*bytes),
            to.display().to_string().bright_cyan()
        ),
        O::Skipped { reason } => {
            println!("  {} {}", "·".bright_black(), format!("skipped — {reason}").bright_black());
        }
        O::Conflict { existing_path } => println!(
            "  {} {} {}",
            "⚠".bright_yellow(),
            format!("conflict at {}", existing_path.display()).bright_yellow(),
            "(rerun with --strategy overwrite|rename)".bright_black()
        ),
    }
}

pub(crate) fn quarantine_purge(session_id: Option<String>, all: bool) -> Result<()> {
    let mut conn = db::open()?;
    if let Some(id) = session_id {
        if quarantine::get_session(&conn, &id)?.is_none() {
            return Err(anyhow::anyhow!("no session with id '{id}'"));
        }
        let bytes = quarantine::purge_session(&mut conn, &id, "manual")?;
        println!(
            "  {} purged session {} — reclaimed {}",
            "✓".bright_green(),
            id.bright_cyan(),
            theme::bytes_coloured(bytes)
        );
    } else if all {
        let stats = quarantine::purge_all(&mut conn, "manual-all")?;
        println!(
            "  {} purged {} session(s), {} item(s) — reclaimed {}",
            "✓".bright_green(),
            stats.sessions_purged.to_string().bright_white(),
            stats.items_purged.to_string().bright_white(),
            theme::bytes_coloured(stats.bytes_freed)
        );
    } else {
        let stats = quarantine::purge_expired(&mut conn)?;
        if stats.sessions_purged == 0 {
            println!("  {}", "no expired sessions".bright_black());
        } else {
            println!(
                "  {} purged {} expired session(s) — reclaimed {}",
                "✓".bright_green(),
                stats.sessions_purged.to_string().bright_white(),
                theme::bytes_coloured(stats.bytes_freed)
            );
        }
    }
    Ok(())
}

/// Ask the user what to do after the scan. Default highlights the
/// safest option (quarantine, when enabled). Arrow keys + Enter.
///
/// Non-TTY stdin (piped, CI, `</dev/null`) gets `PostScanAction::Quit`
/// instead of erroring — the user clearly isn't able to answer.
/// Interactive picker for the "what do you want to do about these
/// conflicts?" question raised after a restore with `Refuse` strategy.
/// Returns `None` if the user backs out — caller should leave the
/// conflicting items unrestored.
pub(crate) fn prompt_conflict_strategy(n_conflicts: usize) -> Option<RestoreStrategy> {
    use dialoguer::{Select, theme::ColorfulTheme};
    println!();
    let options = vec![
        "Rename: write conflicting items as <orig>.restored, .restored.1, …",
        "Overwrite: replace whatever is currently at the target paths",
        "Refuse: leave the conflicts alone (no further action)",
    ];
    let pick = Select::with_theme(&ColorfulTheme::default())
        .with_prompt(format!("{n_conflicts} conflicts found — how should they be handled?"))
        .items(&options)
        .default(0)
        .interact_opt()
        .ok()
        .flatten()?;
    Some(match pick {
        0 => RestoreStrategy::Rename,
        1 => RestoreStrategy::Overwrite,
        _ => RestoreStrategy::Refuse,
    })
}
