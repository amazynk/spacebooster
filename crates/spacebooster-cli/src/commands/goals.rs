//! `spacebooster goals` and `spacebooster clean <goal>`: the app's Home and
//! goal screen as text, on the same engine and numbers.
//!
//! - `goals` runs the search for the areas found on this computer and ranks their goals by
//!   what they free, the part not used for the goal's filter first.
//! - `clean <goal>` runs only that goal's detectors and lists its items, ticking only what is
//!   SAFE and past the filter. Nothing moves without `--yes`; items that can't be undone also
//!   need `--allow-permanent` and are listed separately. Exit code 0 listed or cleaned, 1 an
//!   error, 2 nothing to clean.

use std::{process::ExitCode, sync::Arc};

use anyhow::{Result, bail};
use spacebooster_core::{
    config as sb_config,
    find::{
        Area, Detector, ExecOptions, ExecReport, ExecStatus, FindContext, FindOptions, FindResult, GOALS,
        Goal, Layout, NullRunner, Removal, Runner, detect, execute, find_all,
        goals::{self, GoalTotals},
        model::{Action, Finding, Group},
        msg::Msg,
    },
    models::RiskLevel,
};

use super::find::{Paint, developer_targets, search, still_looking};
use crate::{
    cli::{CleanArgs, GoalSearchArgs, GoalsArgs, IncludeRisk},
    theme,
};

/// Exit code when the goal has nothing to clean.
const NOTHING: u8 = 2;
/// Items shown per group without `--all`.
const PREVIEW_ITEMS: usize = 5;

fn context(args: &GoalSearchArgs) -> FindContext {
    if let Some(root) = &args.fixture_root {
        let runner: Arc<dyn Runner> = Arc::new(NullRunner);
        return FindContext::new(Layout::fake(args.fixture_os, root), runner);
    }
    FindContext::system()
}

fn now(args: &GoalSearchArgs) -> i64 {
    args.now.unwrap_or_else(|| chrono::Utc::now().timestamp())
}

/// The areas to show: those found here, plus Developer when asked for.
fn present_areas(ctx: &FindContext, args: &GoalSearchArgs) -> Vec<Area> {
    let mut areas: Vec<Area> =
        detect::areas(&ctx.layout, ctx.runner.as_ref()).into_iter().map(|a| a.area).collect();
    if args.developer && !areas.contains(&Area::Developer) {
        areas.push(Area::Developer);
    }
    areas
}

fn options(args: &GoalSearchArgs, layout: &Layout, developer: bool) -> FindOptions {
    let keep =
        if args.fixture_root.is_none() { spacebooster_core::find::duplicates::Keep::saved() } else { None };
    let mut o = FindOptions { developer, file_roots: args.path.clone(), keep, ..FindOptions::default() };
    if developer && args.fixture_root.is_none() {
        let root = layout.home.clone();
        o.developer_source =
            Some(Arc::new(move |_cancel, wanted, so_far| developer_targets(&root, wanted, so_far)));
    }
    o
}

fn days_text(days: u32) -> String {
    match days {
        0 => "everything".to_string(),
        d if d % 365 == 0 => plural(d / 365, "year"),
        d if d % 30 == 0 => plural(d / 30, "month"),
        d => plural(d, "day"),
    }
}

fn plural(n: u32, unit: &str) -> String {
    if n == 1 { format!("1 {unit}") } else { format!("{n} {unit}s") }
}

fn stale_text(t: &GoalTotals) -> String {
    if t.unused_days == 0 {
        String::new()
    } else {
        format!("{} not used in {}", theme::human_bytes(t.stale_bytes), days_text(t.unused_days))
    }
}

fn goal_by_id(id: &str) -> Result<&'static Goal> {
    match goals::goal(id) {
        Some(g) => Ok(g),
        None => {
            bail!("no goal `{id}`; goals are: {}", GOALS.iter().map(|g| g.id).collect::<Vec<_>>().join(", "))
        }
    }
}

// ───────────────────────────── goals ─────────────────────────────

pub(crate) fn cmd_goals(args: &GoalsArgs) -> Result<ExitCode> {
    let s = &args.search;
    let ctx = Arc::new(context(s));
    let mut areas = present_areas(&ctx, s);
    if let Some(only) = args.area {
        areas.retain(|a| *a == only);
    }
    let developer = areas.contains(&Area::Developer);
    let now = now(s);
    // Text: the board as soon as the scan is done, as the app shows it, with large files and
    // duplicates "still looking"; then those once their walk is through.
    let mut slow_pending = false;
    let result = search(Arc::clone(&ctx), options(s, &ctx.layout, developer), |quick, slow| {
        if s.json {
            return;
        }
        slow_pending = !slow.is_empty();
        let groups: Vec<_> = quick
            .groups
            .iter()
            .filter(|g| !(slow_pending && Detector::slow_section(g.section)))
            .cloned()
            .collect();
        let totals = goals::all_totals(&groups, &areas, None, now);
        let looking = |g: &Goal| slow_pending && g.sections.iter().any(|x| Detector::slow_section(*x));
        print_board(&totals, &looking);
        if slow_pending {
            println!();
            println!("  {}", still_looking(slow).dim());
        }
    });
    let totals = goals::all_totals(&result.groups, &areas, None, now);

    if s.json {
        let ranked_areas: Vec<_> = goals::rank_areas(&totals)
            .into_iter()
            .map(|(a, bytes)| serde_json::json!({ "area": a, "stale_bytes": bytes }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "areas": ranked_areas, "goals": totals }))?
        );
        return Ok(ExitCode::SUCCESS);
    }
    if slow_pending {
        println!();
        for t in totals.iter().filter(|t| {
            goals::goal(&t.goal).is_some_and(|g| g.sections.iter().any(|x| Detector::slow_section(*x)))
        }) {
            print_goal_line(t);
        }
    }
    println!();
    println!(
        "  {}",
        "Run `spacebooster clean <goal>` to see a goal's items, e.g. `spacebooster clean downloads`.".dim()
    );
    Ok(ExitCode::SUCCESS)
}

/// The board as text: the biggest wins, then each area's goals. Goals still `looking` (large
/// files and duplicates while their walk runs on) say so instead of a size.
fn print_board(totals: &[GoalTotals], looking: &dyn Fn(&Goal) -> bool) {
    println!();
    let wins: Vec<String> = totals
        .iter()
        .filter(|t| t.stale_bytes > 0)
        .take(3)
        .filter_map(|t| {
            goals::goal(&t.goal)
                .map(|g| format!("{} {}", g.title().render_en(), theme::human_bytes(t.stale_bytes)))
        })
        .collect();
    if wins.is_empty() {
        println!("  {}", Msg::new("summary-nothing").render_en().strong());
    } else {
        println!("  {} {}", "Biggest wins on this computer:".good_strong(), wins.join(" · ").strong());
    }
    for (area, _) in goals::rank_areas(totals) {
        theme::section(&area.title().render_en());
        for t in totals.iter().filter(|t| t.area == area) {
            let Some(g) = goals::goal(&t.goal) else { continue };
            if looking(g) {
                println!("  {:>10}  {}  {}", "", g.title().render_en().strong(), "still looking…".dim());
                continue;
            }
            print_goal_line(t);
        }
    }
}

/// One goal's line: its size and what of it is old enough to go.
fn print_goal_line(t: &GoalTotals) {
    let Some(g) = goals::goal(&t.goal) else { return };
    let title = g.title().render_en();
    if t.is_empty() {
        println!("  {:>10}  {}  {}", "", title.dim(), "nothing to clean".dim());
        return;
    }
    let stale = stale_text(t);
    println!(
        "  {:>10}  {:<24}  {}",
        theme::human_bytes(t.total_bytes),
        title.strong(),
        if stale.is_empty() { String::new() } else { format!("({stale})").dim() }
    );
}

// ───────────────────────────── clean <goal> ─────────────────────────────

pub(crate) fn cmd_clean(args: &CleanArgs, quarantine_override: Option<bool>) -> Result<ExitCode> {
    let Some(id) = &args.goal else {
        list_goals();
        return Ok(ExitCode::SUCCESS);
    };
    if id == "update" {
        return cmd_room(args, quarantine_override);
    }
    let goal = goal_by_id(id)?;
    let s = &args.search;
    let ctx = Arc::new(context(s));
    let developer = goal.area == Area::Developer;
    let base = options(s, &ctx.layout, developer);
    let mut result = find_all(Arc::clone(&ctx), goals::scoped_options(goal, &base));
    result.groups.retain(|g| goal.owns_group(g));
    let days = args.unused.unwrap_or(goal.default_unused_days);
    let now = now(s);
    let totals = goals::totals(goal, &result.groups, days, now);

    let picked = pick(&result, args, days, now)?;
    let (permanent, undoable): (Vec<&Finding>, Vec<&Finding>) =
        picked.iter().partition(|f| !f.action.is_undoable());
    let acting = args.yes || args.dry_run;

    if s.json && !acting {
        print_json(goal, &totals, &result, days, now)?;
        return Ok(code(&totals));
    }
    if !s.json {
        print_goal(goal, &totals, &result, args.all, days, now);
    }
    if !acting {
        if !s.json && totals.preticked_bytes > 0 {
            println!();
            println!(
                "  {}",
                format!("Run `spacebooster clean {} --yes` to move the ticked items to quarantine.", goal.id)
                    .dim()
            );
        }
        return Ok(code(&totals));
    }

    let mut chosen: Vec<&Finding> = undoable;
    if !permanent.is_empty() {
        if !s.json {
            theme::section("Can't be undone");
            for f in &permanent {
                println!("    {:>10}  {}", theme::human_bytes(f.size), name(f));
            }
            if !args.allow_permanent {
                println!("  {}", "Skipped: add --allow-permanent to remove these too.".warn());
            }
        }
        if args.allow_permanent {
            chosen.extend(permanent.iter().copied());
        }
    }
    if chosen.is_empty() {
        if !s.json {
            println!();
            println!("  {}", "Nothing to clean with these options.".strong());
        }
        return Ok(ExitCode::from(NOTHING));
    }

    let cfg = sb_config::Config::load();
    let exec = ExecOptions {
        removal: if quarantine_override.unwrap_or(cfg.quarantine) {
            Removal::Quarantine
        } else {
            Removal::SystemTrash
        },
        confirm_irreversible: args.allow_permanent,
        dry_run: args.dry_run,
        ttl: cfg.quarantine_ttl,
        tag: args.tag.clone().or_else(|| Some(format!("clean {}", goal.id))),
    };
    let report = execute(&ctx, &chosen, &exec)?;
    if s.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "goal": totals, "clean": report }))?
        );
        return Ok(ExitCode::SUCCESS);
    }
    Ok(print_clean(&report, &chosen, args.dry_run))
}

/// The clean's outcome as text; failures make the exit code 1.
fn print_clean(report: &ExecReport, chosen: &[&Finding], dry_run: bool) -> ExitCode {
    theme::section(if dry_run { "Clean (dry run — nothing changed)" } else { "Clean" });
    let mut failed = 0usize;
    for o in &report.outcomes {
        let n = chosen
            .iter()
            .find(|f| f.id == o.finding_id)
            .map_or_else(|| o.path.display().to_string(), |f| name(f));
        match &o.status {
            ExecStatus::Done { bytes } | ExecStatus::WouldRun { bytes } => {
                println!("  {} {:>10}  {n}", "✓".good(), theme::human_bytes(*bytes));
            }
            ExecStatus::Partial { bytes, failed: f, error } => {
                println!(
                    "  {} {:>10}  {n} {}",
                    "◐".warn(),
                    theme::human_bytes(*bytes),
                    format!("({f} failed: {error})").dim()
                );
            }
            ExecStatus::Skipped { reason } => {
                println!("  {} {:>10}  {n} {}", "↷".warn(), "", format!("({})", reason.render_en()).dim());
            }
            ExecStatus::Failed { error } => {
                failed += 1;
                println!("  {} {:>10}  {n} {}", "✗".bad(), "", format!("({error})").bad());
            }
        }
    }
    println!();
    if dry_run {
        println!("  {} {}", "Would free:".strong(), theme::human_bytes(report.freed_bytes));
    } else if report.quarantine_session.is_some() {
        println!(
            "  {} {}",
            format!("Moved {} to quarantine", theme::human_bytes(report.freed_bytes)).good_strong(),
            "· `spacebooster undo` brings it back".dim()
        );
    } else {
        println!("  {} {}", "Freed:".strong(), theme::bytes_coloured(report.freed_bytes));
    }
    if failed > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

/// `clean update --need 25G`: the safest items across every goal until the number is reached.
fn cmd_room(args: &CleanArgs, quarantine_override: Option<bool>) -> Result<ExitCode> {
    let Some(need) = args.need else {
        bail!("say how much room is needed, e.g. `spacebooster clean update --need 25G`")
    };
    let s = &args.search;
    let ctx = Arc::new(context(s));
    let areas = present_areas(&ctx, s);
    let developer = areas.contains(&Area::Developer);
    let result = find_all(Arc::clone(&ctx), options(s, &ctx.layout, developer));
    let room = goals::room_for(&result.groups, need);
    if s.json && !args.yes {
        let picks: Vec<_> = room
            .picks
            .iter()
            .map(|f| serde_json::json!({ "id": f.id, "name": name(f), "path": f.path, "size": f.size }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({ "need": need, "bytes": room.bytes, "enough": room.enough, "picks": picks })
            )?
        );
        return Ok(if room.picks.is_empty() { ExitCode::from(NOTHING) } else { ExitCode::SUCCESS });
    }
    if !s.json {
        println!();
        println!(
            "  {} {}",
            format!("Make room for {}:", theme::human_bytes(need)).good_strong(),
            if room.enough {
                format!("{} from {} safe items", theme::human_bytes(room.bytes), room.picks.len())
            } else {
                format!(
                    "only {} can go safely; review the goals for the rest (`spacebooster goals`)",
                    theme::human_bytes(room.bytes)
                )
            }
            .strong()
        );
        for f in room.picks.iter().take(if args.all { usize::MAX } else { 15 }) {
            println!("    {:>10}  {}", theme::human_bytes(f.size), name(f));
        }
        if !args.all && room.picks.len() > 15 {
            println!("              {}", format!("… and {} more (--all)", room.picks.len() - 15).dim());
        }
    }
    if room.picks.is_empty() {
        return Ok(ExitCode::from(NOTHING));
    }
    if !args.yes && !args.dry_run {
        println!();
        println!("  {}", "Run it again with --yes to move these to quarantine.".dim());
        return Ok(ExitCode::SUCCESS);
    }
    let cfg = sb_config::Config::load();
    let exec = ExecOptions {
        removal: if quarantine_override.unwrap_or(cfg.quarantine) {
            Removal::Quarantine
        } else {
            Removal::SystemTrash
        },
        confirm_irreversible: false,
        dry_run: args.dry_run,
        ttl: cfg.quarantine_ttl,
        tag: Some("make room for an update".into()),
    };
    let report = execute(&ctx, &room.picks, &exec)?;
    if s.json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "clean": report }))?);
        return Ok(ExitCode::SUCCESS);
    }
    Ok(print_clean(&report, &room.picks, args.dry_run))
}

fn code(t: &GoalTotals) -> ExitCode {
    if t.total_bytes == 0 { ExitCode::from(NOTHING) } else { ExitCode::SUCCESS }
}

/// What `--yes` takes: ticked items, plus `--include moderate` and `--only` picks.
fn pick<'a>(result: &'a FindResult, args: &CleanArgs, days: u32, now: i64) -> Result<Vec<&'a Finding>> {
    let mut picked: Vec<&Finding> = Vec::new();
    for f in result.groups.iter().flat_map(|g| &g.items).filter(|f| f.action.frees_space()) {
        let wider = args.include == Some(IncludeRisk::Moderate)
            && f.risk <= RiskLevel::Moderate
            && !f.personal
            && f.unused_for(days, now);
        if goals::preticked(f, days, now) || wider {
            picked.push(f);
        }
    }
    for id in &args.only {
        let Some(f) = result.finding(id) else {
            bail!("no item with id {id} in this goal (ids are listed by --all)")
        };
        if !picked.iter().any(|p| p.id == f.id) {
            picked.push(f);
        }
    }
    Ok(picked)
}

fn name(f: &Finding) -> String {
    f.label.as_ref().map_or_else(|| f.path.display().to_string(), Msg::render_en)
}

fn list_goals() {
    println!();
    println!("  {}", "Goals (spacebooster clean <goal>):".strong());
    for area in Area::ALL {
        let mut in_area = goals::goals_in(area).peekable();
        if in_area.peek().is_none() {
            continue;
        }
        theme::section(&area.title().render_en());
        for g in in_area {
            println!("  {:<12} {}", g.id.strong(), g.title().render_en().dim());
        }
    }
}

fn print_goal(goal: &Goal, t: &GoalTotals, r: &FindResult, all: bool, days: u32, now: i64) {
    println!();
    println!("  {}  {}", goal.title().render_en().good_strong(), theme::human_bytes(t.total_bytes).strong());
    let stale = stale_text(t);
    if !stale.is_empty() {
        println!("  {}", stale.dim());
    }
    println!("  {}", goal.description().render_en().dim());
    if t.is_empty() {
        println!();
        println!("  {}", "Nothing to clean.".strong());
        return;
    }
    for g in &r.groups {
        print_group(g, all, days, now);
    }
    println!();
    let why = if days == 0 {
        "(the safe items)".to_string()
    } else {
        format!("(safe and not used for {})", days_text(days))
    };
    println!(
        "  {} {}",
        format!("Ticked: {}", theme::human_bytes(t.preticked_bytes)).good_strong(),
        why.dim()
    );
}

fn print_group(g: &Group, all: bool, days: u32, now: i64) {
    theme::section(&g.title.render_en());
    println!(
        "              {}  {}",
        theme::human_bytes(g.reclaimable_bytes).strong(),
        theme::risk_badge(g.risk)
    );
    let shown = if all { g.items.len() } else { PREVIEW_ITEMS.min(g.items.len()) };
    for f in &g.items[..shown] {
        let tick = if goals::preticked(f, days, now) { "[x]".good() } else { "[ ]".dim() };
        let size = if f.size_estimated && f.size == 0 { "?".to_string() } else { theme::human_bytes(f.size) };
        println!("    {tick} {size:>10}  {}", name(f));
        let mut extra: Vec<String> = Vec::new();
        if let (Some(src), Some(t)) = (f.used_source, f.last_used) {
            extra.push(src.msg(t).render_en());
        }
        if let Action::None { reason } = &f.action {
            extra.push(reason.render_en());
        }
        if let Some(n) = &f.note {
            extra.push(n.render_en());
        }
        if !f.action.is_undoable() && f.action.frees_space() {
            extra.push(Msg::new("cannot-undo").render_en());
        }
        if f.label.is_some() {
            extra.push(f.path.display().to_string());
        }
        if !extra.is_empty() {
            println!("                    {}", extra.join(" · ").dim());
        }
        if all {
            println!("                    {}", format!("id: {}", f.id).dim());
        }
    }
    if shown < g.items.len() {
        println!("              {}", format!("… and {} more (--all)", g.items.len() - shown).dim());
    }
}

fn print_json(goal: &Goal, t: &GoalTotals, r: &FindResult, days: u32, now: i64) -> Result<()> {
    let groups: Vec<_> = r
        .groups
        .iter()
        .map(|g| {
            let items: Vec<_> = g
                .items
                .iter()
                .map(|f| {
                    serde_json::json!({
                        "id": f.id,
                        "name": name(f),
                        "path": f.path,
                        "size": f.size,
                        "last_used": f.last_used,
                        "used_source": f.used_source,
                        "risk": f.risk,
                        "ticked": goals::preticked(f, days, now),
                        "undoable": f.action.is_undoable(),
                        "frees_space": f.action.frees_space(),
                    })
                })
                .collect();
            serde_json::json!({ "id": g.id, "title": g.title.render_en(), "bytes": g.reclaimable_bytes, "items": items })
        })
        .collect();
    let out = serde_json::json!({
        "goal": goal.id,
        "title": goal.title().render_en(),
        "totals": t,
        "groups": groups,
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}
