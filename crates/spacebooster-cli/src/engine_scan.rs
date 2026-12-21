//! The terminal's scan on the app's engine: `scan`, `report` and `tui` run the same search
//! as the desktop app (and `find` / `goals`), so the rows, sizes and totals are the same
//! everywhere.
//!
//! - [`LiveScan`] runs the search in the background. The scan is done once every detector but
//!   the slow walks (large files, duplicates) is through; those keep looking and their rows
//!   join later, as the app fills its Large files and Duplicates pages after the scan.
//! - [`rows`] turns the engine's items into the picker's rows ([`ScanTarget`]s), one per item
//!   the app lists, and remembers each item so a picked row is cleaned by the engine
//!   ([`clean`]), into the same Safety net the app uses.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, OnceLock, PoisonError},
    thread,
    time::Duration,
};

use anyhow::Result;
use spacebooster_core::{
    find::{
        Area, Detector, ExecOptions, ExecReport, ExecStatus, FindContext, FindEvent, FindOptions, Removal,
        detect,
        engine::FindSummary,
        execute, goals,
        model::{Finding, Group, Section},
        spawn,
    },
    models::{Category, CleanupMethod, RiskLevel, ScanTarget},
};

use crate::{commands::developer_targets, theme};

/// What the search has found so far.
#[derive(Default)]
struct State {
    groups: Vec<Group>,
    /// Detectors still running.
    running: Vec<Detector>,
    /// The scan is done: its totals, and the slow walks still looking.
    quick: Option<(FindSummary, Vec<Detector>)>,
    finished: Option<FindSummary>,
}

/// A search running in the background, as the app runs it.
pub(crate) struct LiveScan {
    state: Arc<(Mutex<State>, Condvar)>,
}

/// The options the app searches with on this computer: every section, and the developer ones
/// when developer tools are found here (as the app's Developer area, and `goals`).
pub(crate) fn app_options(ctx: &FindContext, file_roots: Vec<PathBuf>) -> FindOptions {
    let developer =
        detect::areas(&ctx.layout, ctx.runner.as_ref()).into_iter().any(|a| a.area == Area::Developer);
    let keep = spacebooster_core::find::duplicates::Keep::saved();
    let mut o = FindOptions { developer, file_roots, keep, ..FindOptions::default() };
    if developer {
        let root = ctx.layout.home.clone();
        o.developer_source =
            Some(Arc::new(move |_cancel, wanted, so_far| developer_targets(&root, wanted, so_far)));
    }
    o
}

impl LiveScan {
    /// Start the app's search on this computer. `file_roots`: where to look for large files
    /// and duplicates (empty: the home folder).
    pub(crate) fn start(file_roots: Vec<PathBuf>) -> Self {
        let ctx = Arc::new(FindContext::system());
        let opts = app_options(&ctx, file_roots);
        let _ = CTX.set(Arc::clone(&ctx));
        let state: Arc<(Mutex<State>, Condvar)> = Arc::default();
        let feed = Arc::clone(&state);
        thread::spawn(move || {
            for ev in spawn(ctx, opts) {
                let (lock, cv) = &*feed;
                let mut s = lock.lock().unwrap_or_else(PoisonError::into_inner);
                match ev {
                    FindEvent::Started { detectors } => s.running = detectors,
                    FindEvent::Group { group } => {
                        s.groups.retain(|g| g.id != group.id);
                        s.groups.push(group);
                    }
                    FindEvent::DetectorDone { detector, .. } => s.running.retain(|d| *d != detector),
                    FindEvent::QuickDone { summary, slow } => {
                        s.quick = Some((summary, slow));
                        // A fast scan isn't held up by the splash.
                        theme::signal_banner_early_exit();
                    }
                    FindEvent::Finished { summary } => {
                        if s.quick.is_none() {
                            s.quick = Some((summary.clone(), Vec::new()));
                        }
                        s.finished = Some(summary);
                    }
                }
                cv.notify_all();
            }
            // The stream ended without a summary (it can't, but never leave a waiter hanging).
            let (lock, cv) = &*feed;
            let mut s = lock.lock().unwrap_or_else(PoisonError::into_inner);
            if s.finished.is_none() {
                s.quick.get_or_insert_with(|| (FindSummary::default(), Vec::new()));
                s.finished = Some(FindSummary::default());
            }
            cv.notify_all();
        });
        Self { state }
    }

    /// Wait until the scan is done, calling `tick` with the detectors still running now and
    /// then (for a progress line); it returns `false` to stop waiting (Ctrl-C).
    pub(crate) fn wait_scan(&self, mut tick: impl FnMut(&[Detector]) -> bool) {
        let (lock, cv) = &*self.state;
        let mut s = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while s.quick.is_none() {
            if !tick(&s.running) {
                return;
            }
            s = cv.wait_timeout(s, Duration::from_millis(120)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Wait until everything, the slow walks too, is through (as [`LiveScan::wait_scan`]).
    pub(crate) fn wait_all(&self, mut tick: impl FnMut(&[Detector]) -> bool) {
        let (lock, cv) = &*self.state;
        let mut s = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while s.finished.is_none() {
            if !tick(&s.running) {
                return;
            }
            s = cv.wait_timeout(s, Duration::from_millis(120)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Whether the slow walks are through too.
    pub(crate) fn all_done(&self) -> bool {
        self.state.0.lock().unwrap_or_else(PoisonError::into_inner).finished.is_some()
    }

    /// The groups found so far: those of the scan, plus large files and duplicates once their
    /// walk is through (not half-way, so a list never shows half a walk).
    pub(crate) fn groups(&self) -> Vec<Group> {
        let s = self.state.0.lock().unwrap_or_else(PoisonError::into_inner);
        let all = s.finished.is_some();
        let mut out: Vec<Group> =
            s.groups.iter().filter(|g| all || !Detector::slow_section(g.section)).cloned().collect();
        spacebooster_core::find::engine::sort_groups(&mut out);
        out
    }
}

/// "Still looking for large files and duplicates…" while the slow walks run.
pub(crate) const STILL_LOOKING: &str = "Still looking for large files and duplicates…";

/// The line under a progress spinner: what the scan is still looking through.
pub(crate) fn running_line(running: &[Detector]) -> String {
    let names: Vec<&str> = running.iter().filter(|d| !d.is_slow()).map(|d| detector_name(*d)).collect();
    match names.as_slice() {
        [] => "Wrapping up…".to_string(),
        [one] => format!("Still looking: {one}"),
        [one, two] => format!("Still looking: {one} and {two}"),
        [one, two, rest @ ..] => format!("Still looking: {one}, {two} and {} more", rest.len()),
    }
}

fn detector_name(d: Detector) -> &'static str {
    match d {
        Detector::Trash => "Trash",
        Detector::Downloads => "Downloads",
        Detector::Caches => "App caches",
        Detector::System => "System junk",
        Detector::Apps => "Apps",
        Detector::Files => "Large files and duplicates",
        Detector::Developer => "Developer tools",
        Detector::Simulators => "Simulators",
        Detector::Screenshots => "Screenshots",
        Detector::Backups => "Phone backups",
        Detector::Builds => "Project builds",
        Detector::Games => "Games",
        Detector::Models => "AI models",
        Detector::Containers => "Containers",
        Detector::Vms => "Virtual machines",
        Detector::Video => "Videos",
        Detector::Photos => "Photos",
        Detector::Music => "Music",
    }
}

// ───────────────────────────── rows ─────────────────────────────

/// The engine's items behind the rows handed out, by row id, for [`clean`].
static ITEMS: OnceLock<Mutex<HashMap<String, Finding>>> = OnceLock::new();
/// Where each row sits on the app's board, by row id.
static PLACES: OnceLock<Mutex<HashMap<String, Place>>> = OnceLock::new();

/// Where a row sits on the app's board: its area and goal (ranked as the app ranks them,
/// biggest "to free" first), and whether it counts toward "to free" (not used for the goal's
/// filter, as on the app's cards).
#[derive(Debug, Clone)]
pub(crate) struct Place {
    pub(crate) area_rank: usize,
    pub(crate) goal_rank: usize,
    /// "Developer · Package caches · 51.2 GB · 10.5 GB to free", the goal's header in the
    /// picker (the goal's numbers, as its card in the app shows them).
    pub(crate) header: String,
    pub(crate) area: String,
    pub(crate) goal: String,
    pub(crate) goal_total: u64,
    pub(crate) goal_stale: u64,
    pub(crate) stale: bool,
}

/// Where row `id` sits on the app's board, if it came from the engine.
pub(crate) fn place(id: &str) -> Option<Place> {
    PLACES.get()?.lock().unwrap_or_else(PoisonError::into_inner).get(id).cloned()
}
/// The search's context, for [`clean`].
static CTX: OnceLock<Arc<FindContext>> = OnceLock::new();

fn items() -> std::sync::MutexGuard<'static, HashMap<String, Finding>> {
    ITEMS.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

/// The picker's rows: one per item the app lists that frees space (info-only rows, such as
/// a project open in an editor's note or a copy kept of a duplicate, are left out, as they
/// count for nothing in the app's totals either). Biggest first.
pub(crate) fn rows(groups: &[Group]) -> Vec<ScanTarget> {
    let mut out = Vec::new();
    let mut map = items();
    let now = CTX.get().map_or_else(spacebooster_core::find::fsinfo::now_secs, |c| c.now);
    // The board's order: areas by what they free, goals by what they free within them.
    let totals = goals::all_totals(groups, &Area::ALL, None, now);
    let areas: Vec<Area> = goals::rank_areas(&totals).into_iter().map(|(a, _)| a).collect();
    let mut places = PLACES.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner);
    for g in groups {
        let place = goals::goal_of(g).and_then(|goal| {
            let goal_rank = totals.iter().position(|t| t.goal == goal.id)?;
            let t = &totals[goal_rank];
            let area = goal.area.title().render_en();
            let title = goal.title().render_en();
            let header = if t.unused_days > 0 && t.stale_bytes > 0 {
                format!(
                    "{area} · {title} · {} · {} to free",
                    theme::human_bytes(t.total_bytes),
                    theme::human_bytes(t.stale_bytes)
                )
            } else {
                format!("{area} · {title} · {}", theme::human_bytes(t.total_bytes))
            };
            Some((
                goal,
                Place {
                    area_rank: areas.iter().position(|a| *a == goal.area).unwrap_or(usize::MAX),
                    goal_rank,
                    header,
                    area,
                    goal: title,
                    goal_total: t.total_bytes,
                    goal_stale: t.stale_bytes,
                    stale: false,
                },
            ))
        });
        let title = g.title.render_en();
        for f in g.items.iter().filter(|f| f.action.frees_space()) {
            let name = format!("{title} · {}", item_name(f));
            let mut t = ScanTarget::new(
                f.id.clone(),
                name,
                category(g.section),
                row_risk(f),
                f.note
                    .as_ref()
                    .map_or_else(|| g.why.render_en(), spacebooster_core::find::msg::Msg::render_en),
                CleanupMethod::Delete,
                std::iter::once(f.path.clone()).chain(f.extra_paths.iter().cloned()).collect(),
            );
            t.size = f.size;
            t.file_count = 1;
            t.last_used = f.last_used.and_then(|s| u64::try_from(s).ok()).unwrap_or(0);
            map.insert(f.id.clone(), f.clone());
            if let Some((goal, p)) = &place {
                places.insert(
                    f.id.clone(),
                    Place { stale: f.unused_for(goal.default_unused_days, now), ..p.clone() },
                );
            }
            out.push(t);
        }
    }
    out.sort_by(|a, b| b.size.cmp(&a.size).then(a.id.cmp(&b.id)));
    out
}

/// A row's risk. SAFE is what the CLI cleans on its own (`--auto-clean-safe`, `--auto-safe`),
/// so only items the app would tick are SAFE: a SAFE item it leaves unticked (a project
/// open in an editor, a personal file) shows as LOW, and one that can't be undone as HIGH.
fn row_risk(f: &Finding) -> RiskLevel {
    if f.action.needs_confirmation() {
        f.risk.max(RiskLevel::High)
    } else if f.risk == RiskLevel::Safe && !f.recommended {
        RiskLevel::Low
    } else {
        f.risk
    }
}

/// What a row is called: the item's own name, else its file or folder name.
fn item_name(f: &Finding) -> String {
    f.label.as_ref().map_or_else(
        || {
            f.path
                .file_name()
                .map_or_else(|| f.path.display().to_string(), |n| n.to_string_lossy().to_string())
        },
        spacebooster_core::find::msg::Msg::render_en,
    )
}

/// The picker's category for a section (its rows also carry the group's title).
fn category(section: Section) -> Category {
    match section {
        Section::Trash => Category::Trash,
        Section::Caches | Section::System => Category::SystemCache,
        Section::Builds | Section::Developer | Section::Packages => Category::ProjectBuild,
        Section::Toolchains => Category::Toolchain,
        Section::Simulators => Category::Mobile,
        Section::Models => Category::AiMl,
        Section::Containers | Section::Vms => Category::Container,
        Section::Large => Category::LargeFolder,
        _ => Category::Other,
    }
}

/// Whether a row came from the engine (and is cleaned by [`clean`]).
pub(crate) fn is_engine_row(id: &str) -> bool {
    ITEMS.get().is_some_and(|_| items().contains_key(id))
}

/// Clean the engine rows among `picked` as the app does: into the Safety net (quarantine), or
/// the system Trash when quarantine is off. Items that can't be undone (emptying the Trash,
/// OS cleanups) only go with `confirm_irreversible`. Returns the bytes freed.
pub(crate) fn clean(
    picked: &[&ScanTarget],
    quarantine: bool,
    confirm_irreversible: bool,
    dry_run: bool,
    ttl: Duration,
    tag: Option<String>,
) -> Result<u64> {
    let chosen: Vec<Finding> = {
        let map = items();
        picked.iter().filter_map(|t| map.get(&t.id).cloned()).collect()
    };
    if chosen.is_empty() {
        return Ok(0);
    }
    let Some(ctx) = CTX.get() else { return Ok(0) };
    let opts = ExecOptions {
        removal: if quarantine { Removal::Quarantine } else { Removal::SystemTrash },
        confirm_irreversible,
        dry_run,
        ttl,
        tag,
    };
    let refs: Vec<&Finding> = chosen.iter().collect();
    let report = execute(ctx, &refs, &opts)?;
    print_report(&report, &chosen, dry_run);
    if !dry_run {
        let done: Vec<&String> = report
            .outcomes
            .iter()
            .filter(|o| matches!(o.status, ExecStatus::Done { .. } | ExecStatus::Partial { .. }))
            .map(|o| &o.finding_id)
            .collect();
        items().retain(|id, _| !done.contains(&id));
    }
    Ok(report.freed_bytes)
}

fn print_report(report: &ExecReport, chosen: &[Finding], dry_run: bool) {
    use owo_colors::OwoColorize;
    theme::section(if dry_run { "Clean (dry run — nothing changed)" } else { "Clean" });
    for o in &report.outcomes {
        let name = chosen
            .iter()
            .find(|f| f.id == o.finding_id)
            .map_or_else(|| o.path.display().to_string(), item_name);
        match &o.status {
            ExecStatus::Done { bytes } | ExecStatus::WouldRun { bytes } => {
                println!(
                    "  {} {:>10}  {}",
                    "✓".bright_green(),
                    theme::human_bytes(*bytes),
                    name.bright_cyan()
                );
            }
            ExecStatus::Skipped { reason } => println!(
                "  {} {:>10}  {} {}",
                "↷".bright_yellow(),
                "",
                name,
                format!("({})", reason.render_en()).bright_black()
            ),
            ExecStatus::Partial { bytes, failed, error } => println!(
                "  {} {:>10}  {} {}",
                "◐".bright_yellow(),
                theme::human_bytes(*bytes),
                name,
                format!("({failed} in use or failed: {error})").bright_black()
            ),
            ExecStatus::Failed { error } => {
                println!("  {} {:>10}  {} {}", "✗".bright_red(), "", name, format!("({error})").bright_red());
            }
        }
    }
    if let Some(id) = &report.quarantine_session {
        println!(
            "  {}",
            format!("Held in the Safety net ({id}); bring it all back with `spacebooster undo`.")
                .bright_black()
        );
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "test")]

    use spacebooster_core::find::{Area, FakeRunner, TargetOs, find_all, goals};
    use spacebooster_testkit::{FakeSystem, fixture_options, fixtures};

    use super::*;

    /// The picker lists what the app lists: a row for every item that frees space, nothing
    /// twice, and the rows add up to the app's goals.
    #[test]
    fn the_picker_rows_add_up_to_the_apps_goals() {
        let mut fs = FakeSystem::new(TargetOs::Linux);
        fixtures::downloads(&fs);
        fixtures::trash(&mut fs);
        fixtures::app_caches(&fs);
        fixtures::large_files(&fs);
        fixtures::duplicates(&fs);
        let result = find_all(fs.context(FakeRunner::new()), fixture_options());
        let rows = rows(&result.groups);

        let freeing: Vec<&Finding> =
            result.groups.iter().flat_map(|g| &g.items).filter(|f| f.action.frees_space()).collect();
        assert_eq!(rows.len(), freeing.len(), "a row per item that frees space");
        for f in &freeing {
            assert!(rows.iter().any(|t| t.id == f.id && t.size == f.size), "{} has a row", f.id);
            assert!(is_engine_row(&f.id), "{} is cleaned by the engine", f.id);
        }
        let mut ids: Vec<&str> = rows.iter().map(|t| t.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), rows.len(), "nothing twice");

        let totals = goals::all_totals(&result.groups, &Area::ALL, None, fs.context(FakeRunner::new()).now);
        let in_goals: u64 = totals.iter().map(|t| t.total_bytes).sum();
        assert_eq!(rows.iter().map(|t| t.size).sum::<u64>(), in_goals, "the same total as the app");
        assert!(rows.windows(2).all(|w| w[0].size >= w[1].size), "biggest first");
        // Each row sits under its goal on the app's board, and a goal's rows add up to it.
        let mut by_goal: HashMap<String, (u64, u64)> = HashMap::new();
        for t in &rows {
            let p = place(&t.id).unwrap_or_else(|| panic!("{} has no place on the board", t.id));
            let e = by_goal.entry(p.goal.clone()).or_default();
            e.0 += t.size;
            e.1 = p.goal_total;
            assert!(p.header.contains(&p.goal) && p.header.contains(&p.area), "{}", p.header);
        }
        for (goal, (sum, total)) in by_goal {
            assert_eq!(sum, total, "{goal}'s rows add up to its card");
        }
        // SAFE rows are the ones the app ticks: the CLI cleans those on its own.
        for t in rows.iter().filter(|t| t.risk == RiskLevel::Safe) {
            assert!(freeing.iter().any(|f| f.id == t.id && f.recommended), "{} is SAFE but unticked", t.id);
        }
    }
}
