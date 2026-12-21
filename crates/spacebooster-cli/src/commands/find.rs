//! `spacebooster find`: the everyday "find space" summary from the desktop engine.
//!
//! Lists plain-language groups (Downloads, Trash, caches, system junk, unused apps, large and
//! old files, duplicates, cloud). `--clean` acts on the ticked (SAFE, undoable) items only;
//! `--select ID` adds explicit picks. Removal goes to quarantine (or the system Trash with
//! `--no-quarantine`), never a direct delete; OS cleanups that can't be undone also need
//! `--confirm-irreversible`.

use std::{path::PathBuf, sync::Arc};

use anyhow::{Result, bail};
use indicatif::{MultiProgress, ProgressDrawTarget};
use spacebooster_core::{
    config as sb_config, discover,
    find::{
        Detector, ExecOptions, ExecReport, ExecStatus, FindContext, FindEvent, FindOptions, FindResult,
        Layout, NullRunner, Removal, Runner, execute,
        model::{Action, Finding, Group},
        msg, spawn,
    },
    models::ScanTarget,
    targets,
};

use crate::{cli::FindArgs, theme};

/// Styling that honours `--no-color` / `NO_COLOR` (plain `owo_colors` calls always emit ANSI).
pub(crate) trait Paint: std::fmt::Display + Sized {
    fn paint(self, f: fn(&str) -> String) -> String {
        let s = self.to_string();
        if theme::color_enabled() { f(&s) } else { s }
    }
    fn dim(self) -> String {
        self.paint(|s| owo_colors::OwoColorize::bright_black(&s).to_string())
    }
    fn strong(self) -> String {
        self.paint(|s| owo_colors::OwoColorize::bold(&owo_colors::OwoColorize::bright_white(&s)).to_string())
    }
    fn good(self) -> String {
        self.paint(|s| owo_colors::OwoColorize::bright_green(&s).to_string())
    }
    fn good_strong(self) -> String {
        self.paint(|s| owo_colors::OwoColorize::bold(&owo_colors::OwoColorize::bright_green(&s)).to_string())
    }
    fn warn(self) -> String {
        self.paint(|s| owo_colors::OwoColorize::bright_yellow(&s).to_string())
    }
    fn bad(self) -> String {
        self.paint(|s| owo_colors::OwoColorize::bright_red(&s).to_string())
    }
    fn info(self) -> String {
        self.paint(|s| owo_colors::OwoColorize::bright_cyan(&s).to_string())
    }
}

impl<T: std::fmt::Display> Paint for T {}

/// Items shown per group without `--all`.
const PREVIEW_ITEMS: usize = 5;

pub(crate) fn cmd_find(args: &FindArgs, quarantine_override: Option<bool>) -> Result<()> {
    if args.print_ftl {
        print!("{}", msg::fluent_en());
        return Ok(());
    }
    check_paths(&args.path)?;
    let ctx = Arc::new(context(args));
    let opts = options(args, &ctx.layout);

    if args.stream {
        for ev in spawn(Arc::clone(&ctx), opts) {
            println!("{}", serde_json::to_string(&ev)?);
        }
        return Ok(());
    }

    let acting = args.clean || !args.select.is_empty();
    // Text: the scan's groups as soon as it's done, as the app shows its board, then large
    // files and duplicates once their walk is through.
    let text = !args.json && !acting;
    let mut slow_pending = false;
    let result = search(Arc::clone(&ctx), opts, |quick, slow| {
        if text {
            // Large files and duplicates found so far wait for the rest of their walk.
            let mut now = quick.clone();
            now.groups.retain(|g| !Detector::slow_section(g.section));
            now.summary.reclaimable_bytes = now.groups.iter().map(|g| g.reclaimable_bytes).sum();
            now.summary.recommended_bytes = now.groups.iter().map(|g| g.recommended_bytes).sum();
            print_result(&now, args.all);
            slow_pending = !slow.is_empty();
            if slow_pending {
                println!();
                println!("  {}", still_looking(slow).dim());
            }
        }
    });

    if args.json && !acting {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    if text {
        if slow_pending {
            let late: Vec<Group> =
                result.groups.iter().filter(|g| Detector::slow_section(g.section)).cloned().collect();
            print_groups(&late, args.all);
            print_totals(&result.summary);
        }
    } else if !args.json {
        print_result(&result, args.all);
    }
    if !acting {
        if !args.json && result.summary.recommended_bytes > 0 {
            println!();
            println!(
                "  {}",
                "Run `spacebooster find --clean` to move the ticked items to quarantine (undo with `spacebooster undo`)."
                    .dim()
            );
        }
        return Ok(());
    }

    let picked = pick(&result, args)?;
    let cfg = sb_config::Config::load();
    let use_quarantine = quarantine_override.unwrap_or(cfg.quarantine);
    let exec = ExecOptions {
        removal: if use_quarantine { Removal::Quarantine } else { Removal::SystemTrash },
        confirm_irreversible: args.confirm_irreversible,
        dry_run: args.dry_run,
        ttl: cfg.quarantine_ttl,
        tag: args.tag.clone(),
    };
    let report = execute(&ctx, &picked, &exec)?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "result": result, "clean": report }))?
        );
    } else {
        print_report(&report, &picked, args.dry_run);
    }
    Ok(())
}

fn context(args: &FindArgs) -> FindContext {
    if let Some(root) = &args.fixture_root {
        // A fixture tree: fake layout, and a runner that refuses every OS operation.
        let runner: Arc<dyn Runner> = Arc::new(NullRunner);
        return FindContext::new(Layout::fake(args.fixture_os, root), runner);
    }
    FindContext::system()
}

fn options(args: &FindArgs, layout: &Layout) -> FindOptions {
    let mut o = FindOptions {
        developer: args.developer,
        sections: (!args.section.is_empty()).then(|| args.section.clone()),
        file_roots: args.path.clone(),
        // The copies the app keeps (its Duplicates screen's choice), unless --keep says.
        keep: if args.keep.is_empty() && args.fixture_root.is_none() {
            spacebooster_core::find::duplicates::Keep::saved()
        } else {
            None
        },
        ..FindOptions::default()
    };
    if let Some(mb) = args.large_min_mb {
        o.large_file_min_bytes = mb * 1024 * 1024;
    }
    if let Some(days) = args.old_days {
        o.old_download_days = days;
        o.old_file_days = days;
    }
    if !args.keep.is_empty() {
        o.keep_rules.clone_from(&args.keep);
    }
    if args.developer && args.fixture_root.is_none() {
        let root = layout.home.clone();
        o.developer_source =
            Some(Arc::new(move |_cancel, wanted, so_far| developer_targets(&root, wanted, so_far)));
    }
    o
}

/// The classic catalogue, scanned without progress bars: the developer section's input.
/// Targets `wanted` turns down are dropped before they're measured, and the walk for projects
/// is skipped when project builds are reported on their own. They're measured side by side,
/// and `so_far` is told what's measured as each one finishes.
pub(crate) fn developer_targets(
    root: &std::path::Path,
    wanted: &dyn Fn(&str) -> bool,
    so_far: &mut dyn FnMut(&[ScanTarget]),
) -> Vec<ScanTarget> {
    let mut candidates = targets::all();
    if wanted("proj-") {
        candidates.extend(discover::discover_projects(root, 6));
    }
    candidates.extend(spacebooster_core::toolchains::discover());
    if wanted("aiml-") {
        candidates.extend(spacebooster_core::aiml::discover());
    }
    if candidates.iter().any(|t| t.id.starts_with("aiml-hf-") || t.id.starts_with("aiml-ollama-")) {
        candidates
            .retain(|t| !matches!(t.id.as_str(), "ai-huggingface-hub" | "ai-ollama-models" | "ai-torch-hub"));
    }
    if candidates.iter().any(|t| t.id.starts_with("toolchain-xcode-ios-devsupport-")) {
        candidates.retain(|t| t.id != "ios-device-support");
    }
    // Only what the developer sections show: browsers, system caches, Downloads and the like
    // are measured by their own detectors, and measuring them here too doubled the work.
    candidates.retain(|t| {
        wanted(&t.id)
            && (spacebooster_core::find::developer::is_developer_category(t.category)
                || spacebooster_core::find::toolchains::owns_target(&t.id))
    });
    // Each target is measured on its own below, so make the rows add up first (the Flutter
    // engine cache holds every fvm version, which Toolchains lists one by one).
    spacebooster_core::scanner::resolve_overlaps(&mut candidates);
    let mp = MultiProgress::with_draw_target(ProgressDrawTarget::hidden());
    let mut measured: Vec<ScanTarget> = Vec::new();
    let (tx, rx) = std::sync::mpsc::channel();
    let mp = &mp;
    rayon::in_place_scope(|s| {
        s.spawn(move |_| {
            use rayon::prelude::*;
            candidates.into_par_iter().for_each_with(tx, |tx, t| {
                let _ = tx.send(spacebooster_core::scanner::scan(vec![t], true, mp).0);
            });
        });
        // Ends when every target is measured (the senders are gone).
        for done in rx {
            measured.extend(done);
            so_far(&measured);
        }
    });
    measured.sort_by_key(|t| std::cmp::Reverse(t.size));
    measured
}

fn pick<'a>(result: &'a FindResult, args: &FindArgs) -> Result<Vec<&'a Finding>> {
    let mut picked: Vec<&Finding> = Vec::new();
    if args.clean {
        picked.extend(result.groups.iter().flat_map(|g| &g.items).filter(|f| f.recommended));
    }
    for id in &args.select {
        let Some(f) = result.finding(id) else {
            bail!("no finding with id {id} (ids are listed by `find --all`)")
        };
        if !picked.iter().any(|p| p.id == f.id) {
            picked.push(f);
        }
    }
    Ok(picked)
}

fn risk_word(g: &Group) -> String {
    theme::risk_badge(g.risk)
}

/// Run a search the way the app does: `quick` is called once the scan is done (every
/// detector but the slow walks), with what it found so far and the walks still looking; the
/// whole result comes back once they're through too. Groups in section order.
pub(crate) fn search(
    ctx: Arc<FindContext>,
    opts: FindOptions,
    mut quick: impl FnMut(&FindResult, &[Detector]),
) -> FindResult {
    let mut result = FindResult::default();
    for ev in spawn(ctx, opts) {
        match ev {
            FindEvent::Group { group } => {
                result.groups.retain(|g| g.id != group.id);
                result.groups.push(group);
            }
            FindEvent::QuickDone { summary, slow } => {
                let mut so_far = FindResult { summary, groups: result.groups.clone() };
                spacebooster_core::find::engine::sort_groups(&mut so_far.groups);
                quick(&so_far, &slow);
            }
            FindEvent::Finished { summary } => result.summary = summary,
            FindEvent::Started { .. } | FindEvent::DetectorDone { .. } => {}
        }
    }
    spacebooster_core::find::engine::sort_groups(&mut result.groups);
    result
}

/// "Still looking for large files and duplicates…", for the walks after the scan.
pub(crate) fn still_looking(slow: &[Detector]) -> String {
    if slow.is_empty() {
        String::new()
    } else {
        "Still looking for large files and duplicates…".to_string()
    }
}

fn print_result(r: &FindResult, all: bool) {
    let s = &r.summary;
    println!();
    if s.recommended_bytes == 0 && s.reclaimable_bytes == 0 && r.groups.is_empty() {
        println!("  {}", msg::Msg::new("summary-nothing").render_en().strong());
        return;
    }
    print_headline(s);
    print_groups(&r.groups, all);
}

fn print_headline(s: &spacebooster_core::find::engine::FindSummary) {
    let headline = msg::Msg::new("summary-can-free").bytes("bytes", s.recommended_bytes).render_en();
    println!("  {}", headline.good_strong());
    let more = s.reclaimable_bytes.saturating_sub(s.recommended_bytes);
    if more > 0 {
        println!("  {}", msg::Msg::new("summary-more-to-review").bytes("bytes", more).render_en().dim());
    }
}

/// The totals again once large files and duplicates are in.
fn print_totals(s: &spacebooster_core::find::engine::FindSummary) {
    println!();
    println!("  {}", "With large files and duplicates:".dim());
    print_headline(s);
}

fn print_groups(groups: &[Group], all: bool) {
    let mut last_section = None;
    for g in groups {
        if last_section != Some(g.section) {
            theme::section(section_title(g.section));
            last_section = Some(g.section);
        }
        println!(
            "  {:>10}  {}  {}",
            theme::human_bytes(g.reclaimable_bytes),
            g.title.render_en().strong(),
            risk_word(g)
        );
        for line in crate::report::textwrap_lines(&g.why.render_en(), 90) {
            println!("              {}", line.dim());
        }
        if let Some(n) = &g.notice {
            println!("              {}", n.render_en().warn());
        }
        let shown = if all { g.items.len() } else { PREVIEW_ITEMS.min(g.items.len()) };
        for f in &g.items[..shown] {
            print_item(f, all);
        }
        if shown < g.items.len() {
            println!("              {}", format!("… and {} more (--all)", g.items.len() - shown).dim());
        }
    }
}

fn print_item(f: &Finding, show_id: bool) {
    let tick = if f.recommended { "[x]".good() } else { "[ ]".dim() };
    let name = f.label.as_ref().map_or_else(|| f.path.display().to_string(), msg::Msg::render_en);
    let mut extra = Vec::new();
    if let Some(n) = &f.note {
        extra.push(n.render_en());
    }
    match &f.action {
        Action::None { reason } => extra.push(reason.render_en()),
        a if a.needs_confirmation() && f.note.as_ref().is_none_or(|n| n.id != "cannot-undo") => {
            extra.push(msg::Msg::new("cannot-undo").render_en());
        }
        _ => {}
    }
    let size = if f.size_estimated && f.size == 0 { "?".to_string() } else { theme::human_bytes(f.size) };
    println!("    {tick} {size:>10}  {name}");
    if f.label.is_some() {
        println!("                    {}", f.path.display().to_string().dim());
    }
    if !extra.is_empty() {
        println!("                    {}", extra.join(" · ").dim());
    }
    if show_id {
        println!("                    {}", format!("id: {}", f.id).dim());
    }
}

fn section_title(s: spacebooster_core::find::Section) -> &'static str {
    use spacebooster_core::find::Section;
    match s {
        Section::Caches => "Browser and app caches",
        Section::System => "System junk",
        Section::Downloads => "Downloads",
        Section::Trash => "Trash",
        Section::Apps => "Apps",
        Section::Large => "Large and old files",
        Section::Duplicates => "Duplicates",
        Section::Cloud => "Cloud",
        Section::Developer => "Developer",
        Section::Simulators => "Simulators and emulators",
        Section::Screenshots => "Screenshots",
        Section::Backups => "Phone backups",
        Section::Builds => "Project builds",
        Section::Games => "Games",
        Section::Models => "AI models",
        Section::Containers => "Containers",
        Section::Vms => "Virtual machines",
        Section::Video => "Video",
        Section::Photos => "Photos",
        Section::Music => "Music",
        Section::Packages => "Package caches",
        Section::Toolchains => "Toolchains and SDKs",
    }
}

fn print_report(report: &ExecReport, picked: &[&Finding], dry_run: bool) {
    theme::section(if dry_run { "Clean (dry run — nothing changed)" } else { "Clean" });
    for o in &report.outcomes {
        let name = picked
            .iter()
            .find(|f| f.id == o.finding_id)
            .and_then(|f| f.label.as_ref().map(msg::Msg::render_en))
            .unwrap_or_else(|| o.path.display().to_string());
        let line = match &o.status {
            ExecStatus::Done { bytes } => {
                format!("{} {:>10}  {name}", "✓".good(), theme::human_bytes(*bytes))
            }
            ExecStatus::WouldRun { bytes } => {
                format!("{} {:>10}  {name}", "·".info(), theme::human_bytes(*bytes))
            }
            ExecStatus::Skipped { reason } => {
                format!("{} {:>10}  {name} {}", "↷".warn(), "", format!("({})", reason.render_en()).dim())
            }
            ExecStatus::Partial { bytes, failed, error } => format!(
                "{} {:>10}  {name} {}",
                "◐".warn(),
                theme::human_bytes(*bytes),
                format!("({failed} in use or failed: {error})").dim()
            ),
            ExecStatus::Failed { error } => {
                format!("{} {:>10}  {name} {}", "✗".bad(), "", format!("({error})").bad())
            }
        };
        println!("  {line}");
    }
    println!();
    println!("  {} {}", "Freed:".strong(), theme::bytes_coloured(report.freed_bytes));
    if let Some(id) = &report.quarantine_session {
        println!(
            "  {}",
            format!("Held in quarantine session {id}; bring it all back with `spacebooster undo`.").dim()
        );
    }
}

/// Paths given with `--path` must exist.
fn check_paths(paths: &[PathBuf]) -> Result<()> {
    for p in paths {
        if !p.is_dir() {
            bail!("--path {} is not a folder", p.display());
        }
    }
    Ok(())
}
