//! Running the detectors and streaming their groups.
//!
//! [`spawn`] starts every detector on its own thread and returns a [`FindStream`] at once; each
//! group is sent the moment its detector finishes it, so the cheap ones (Trash, Downloads,
//! caches) reach the screen well under a second while the home-folder walk for large files and
//! duplicates is still running.

use std::{
    collections::HashMap,
    fmt,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use super::{
    apps::{self, InstalledApp},
    cloud::{self, CloudRoot, CloudUsage},
    layout::{Layout, TargetOs},
    model::{Group, MODEL_VERSION, Section},
    policy,
    runner::{DriveSpace, Runner, SystemRunner},
};
use crate::models::ScanTarget;

/// What the engine runs against: where things are and how to reach the OS.
#[derive(Debug, Clone)]
pub struct FindContext {
    pub layout: Layout,
    pub runner: Arc<dyn Runner>,
    /// "Now" in seconds since the epoch (fixed in tests so ages are deterministic).
    pub now: i64,
}

impl FindContext {
    pub fn new(layout: Layout, runner: Arc<dyn Runner>) -> Self {
        Self { layout, runner, now: super::fsinfo::now_secs() }
    }

    /// The machine this runs on, with the real OS runner.
    pub fn system() -> Self {
        let runner: Arc<dyn Runner> = Arc::new(SystemRunner::new());
        let drives = runner.drives().into_iter().map(|d| d.mount).collect();
        Self::new(Layout::detect(drives), runner)
    }
}

/// Which copy of a duplicate set to keep, in order of preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
pub enum KeepRule {
    /// The copy inside a cloud sync folder.
    Synced,
    /// The copy in Pictures, Documents, Videos or Music.
    PersonalFolder,
    /// The oldest copy.
    Oldest,
}

/// Produces the developer catalogue's scanned targets (the front end runs the existing scanner).
/// The second argument says which target ids are wanted: those other detectors report on their
/// own (simulators, project builds, models, containers) are not, and a source should drop them
/// before measuring anything (a target id prefix such as `proj-` asks about a whole family).
/// The third is told the targets measured so far, now and then, so their groups can show
/// before the whole catalogue is done.
pub type DeveloperSource = Arc<
    dyn Fn(&AtomicBool, &dyn Fn(&str) -> bool, &mut dyn FnMut(&[ScanTarget])) -> Vec<ScanTarget>
        + Send
        + Sync,
>;

/// What to look for.
#[derive(Clone)]
pub struct FindOptions {
    /// Include the developer catalogue (needs `developer_source`).
    pub developer: bool,
    pub developer_source: Option<DeveloperSource>,
    /// Only these sections (`None`: all).
    pub sections: Option<Vec<Section>>,
    /// Downloads not opened for this many days are "old".
    pub old_download_days: u64,
    /// Partial downloads untouched for this many hours are abandoned.
    pub partial_download_hours: u64,
    /// Files at least this big are "large".
    pub large_file_min_bytes: u64,
    /// Files at least this big and not opened for `old_file_days` are "large and old".
    pub old_file_min_bytes: u64,
    pub old_file_days: u64,
    pub duplicate_min_bytes: u64,
    pub keep_rules: Vec<KeepRule>,
    /// The copy of each duplicate set to keep, as chosen on the app's Duplicates screen
    /// ([`super::duplicates::Keep::saved`]); `None`: by `keep_rules`.
    pub keep: Option<super::duplicates::Keep>,
    /// Apps not used for this many days are "unused"; leftovers unchanged this long are offered.
    pub stale_app_days: u64,
    pub leftover_min_bytes: u64,
    /// Trim the Linux journal down to this size.
    pub journal_limit_bytes: u64,
    /// Synced files at least this big are offered "Keep online only".
    pub online_only_min_bytes: u64,
    /// Folders to search for large files and duplicates (default: the home folder).
    pub file_roots: Vec<std::path::PathBuf>,
}

impl fmt::Debug for FindOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FindOptions")
            .field("developer", &self.developer)
            .field("developer_source", &self.developer_source.as_ref().map(|_| "…"))
            .field("sections", &self.sections)
            .field("old_download_days", &self.old_download_days)
            .field("large_file_min_bytes", &self.large_file_min_bytes)
            .field("duplicate_min_bytes", &self.duplicate_min_bytes)
            .field("keep_rules", &self.keep_rules)
            .field("file_roots", &self.file_roots)
            .finish_non_exhaustive()
    }
}

const MIB: u64 = 1024 * 1024;

impl Default for FindOptions {
    fn default() -> Self {
        Self {
            developer: false,
            developer_source: None,
            sections: None,
            old_download_days: 180,
            partial_download_hours: 24,
            large_file_min_bytes: 500 * MIB,
            old_file_min_bytes: 100 * MIB,
            old_file_days: 365,
            duplicate_min_bytes: MIB,
            keep_rules: vec![KeepRule::Synced, KeepRule::PersonalFolder, KeepRule::Oldest],
            keep: None,
            stale_app_days: 180,
            leftover_min_bytes: 10 * MIB,
            journal_limit_bytes: 500 * MIB,
            online_only_min_bytes: 100 * MIB,
            file_roots: Vec::new(),
        }
    }
}

impl FindOptions {
    pub fn wants(&self, section: Section) -> bool {
        if matches!(
            section,
            Section::Developer
                | Section::Simulators
                | Section::Builds
                | Section::Packages
                | Section::Toolchains
        ) && !self.developer
        {
            return false;
        }
        self.sections.as_ref().is_none_or(|s| s.contains(&section))
    }
}

/// The detectors, each on its own thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Detector {
    Trash,
    Downloads,
    Caches,
    System,
    Apps,
    /// Large files, duplicates and "keep online only" (one walk of the home folder).
    Files,
    Developer,
    Simulators,
    Screenshots,
    Backups,
    Builds,
    Games,
    Models,
    Containers,
    Vms,
    Video,
    Photos,
    Music,
}

impl Detector {
    fn sections(self) -> &'static [Section] {
        match self {
            Detector::Trash => &[Section::Trash],
            Detector::Downloads => &[Section::Downloads],
            Detector::Caches => &[Section::Caches],
            Detector::System => &[Section::System],
            Detector::Apps => &[Section::Apps],
            Detector::Files => &[Section::Large, Section::Duplicates, Section::Cloud],
            Detector::Developer => &[Section::Developer, Section::Packages, Section::Toolchains],
            Detector::Simulators => &[Section::Simulators],
            Detector::Screenshots => &[Section::Screenshots],
            Detector::Backups => &[Section::Backups],
            Detector::Builds => &[Section::Builds],
            Detector::Games => &[Section::Games],
            Detector::Models => &[Section::Models],
            Detector::Containers => &[Section::Containers],
            Detector::Vms => &[Section::Vms],
            Detector::Video => &[Section::Video],
            Detector::Photos => &[Section::Photos],
            Detector::Music => &[Section::Music],
        }
    }

    /// The slow walks that run on after the scan: large files, duplicates and "keep online
    /// only" look through every file in the home folder. The scan is done without them
    /// ([`FindEvent::QuickDone`]); their groups arrive later, before [`FindEvent::Finished`].
    pub fn is_slow(self) -> bool {
        self == Detector::Files
    }

    /// Whether `section` comes from a slow walk (see [`Detector::is_slow`]).
    pub fn slow_section(section: Section) -> bool {
        Detector::ALL.iter().any(|d| d.is_slow() && d.sections().contains(&section))
    }

    const ALL: [Detector; 18] = [
        Detector::Trash,
        Detector::Downloads,
        Detector::Caches,
        Detector::System,
        Detector::Apps,
        Detector::Files,
        Detector::Developer,
        Detector::Simulators,
        Detector::Screenshots,
        Detector::Backups,
        Detector::Builds,
        Detector::Games,
        Detector::Models,
        Detector::Containers,
        Detector::Vms,
        Detector::Video,
        Detector::Photos,
        Detector::Music,
    ];
}

/// Totals for the home screen.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindSummary {
    pub model_version: u32,
    pub os: Option<TargetOs>,
    pub elevated: bool,
    pub groups: usize,
    pub findings: usize,
    /// Everything the findings' actions could free.
    pub reclaimable_bytes: u64,
    /// What the default ticks free ("You can safely free …").
    pub recommended_bytes: u64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
    pub drives: Vec<DriveSpace>,
    pub cloud: Vec<CloudUsage>,
}

/// One event of a running search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum FindEvent {
    Started {
        detectors: Vec<Detector>,
    },
    /// A group found. A detector still filling a group may send it again as it grows; each
    /// copy replaces the last one with the same id.
    Group {
        group: Group,
    },
    DetectorDone {
        detector: Detector,
        elapsed_ms: u64,
        groups: usize,
    },
    /// The scan is done: every detector but the slow walks ([`Detector::is_slow`]) has
    /// finished. Totals so far; `slow` lists the walks still looking (their groups and then
    /// [`FindEvent::Finished`] follow). Always sent, once, before `Finished`.
    QuickDone {
        summary: FindSummary,
        slow: Vec<Detector>,
    },
    Finished {
        summary: FindSummary,
    },
}

/// A running search. Iterate it for events; dropping it cancels the search.
#[derive(Debug)]
pub struct FindStream {
    rx: mpsc::Receiver<FindEvent>,
    cancel: Arc<AtomicBool>,
}

impl FindStream {
    /// Ask the detectors to stop; the stream then ends with `Finished { cancelled: true }`.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// A handle that can cancel from another thread.
    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    /// Wait for the next event; `None` once the search is over.
    pub fn next_event(&self) -> Option<FindEvent> {
        self.rx.recv().ok()
    }
}

impl Iterator for FindStream {
    type Item = FindEvent;
    fn next(&mut self) -> Option<FindEvent> {
        self.rx.recv().ok()
    }
}

impl Drop for FindStream {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The finished result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindResult {
    pub summary: FindSummary,
    pub groups: Vec<Group>,
}

impl FindResult {
    /// Collect a stream, groups in section order and biggest first within a section.
    pub fn collect(stream: FindStream) -> Self {
        let mut out = FindResult::default();
        for ev in stream {
            match ev {
                FindEvent::Group { group } => {
                    out.groups.retain(|g| g.id != group.id);
                    out.groups.push(group);
                }
                FindEvent::Finished { summary } => out.summary = summary,
                FindEvent::Started { .. } | FindEvent::DetectorDone { .. } | FindEvent::QuickDone { .. } => {}
            }
        }
        sort_groups(&mut out.groups);
        out
    }

    /// The finding with this id.
    pub fn finding(&self, id: &str) -> Option<&super::model::Finding> {
        self.groups.iter().flat_map(|g| &g.items).find(|f| f.id == id)
    }
}

/// Section order, then biggest first.
pub fn sort_groups(groups: &mut [Group]) {
    groups.sort_by(|a, b| {
        a.section.cmp(&b.section).then(b.reclaimable_bytes.cmp(&a.reclaimable_bytes)).then(a.id.cmp(&b.id))
    });
}

/// Run a search to completion.
pub fn find_all(ctx: Arc<FindContext>, opts: FindOptions) -> FindResult {
    FindResult::collect(spawn(ctx, opts))
}

/// State the detectors share during one search.
#[derive(Debug)]
pub struct Scan<'a> {
    pub ctx: &'a FindContext,
    pub opts: &'a FindOptions,
    pub cancel: &'a AtomicBool,
    pub cloud: Vec<CloudRoot>,
    pub elevated: bool,
    apps: OnceLock<Vec<InstalledApp>>,
    cloud_usage: Mutex<Vec<CloudUsage>>,
}

impl<'a> Scan<'a> {
    /// Shared state for running detectors directly (tests and embedders).
    pub fn new(ctx: &'a FindContext, opts: &'a FindOptions, cancel: &'a AtomicBool) -> Self {
        Self {
            ctx,
            opts,
            cancel,
            cloud: cloud::detect_roots(&ctx.layout),
            elevated: ctx.runner.is_elevated(),
            apps: OnceLock::new(),
            cloud_usage: Mutex::new(Vec::new()),
        }
    }

    pub fn layout(&self) -> &Layout {
        &self.ctx.layout
    }

    pub fn os(&self) -> TargetOs {
        self.ctx.layout.os
    }

    pub fn runner(&self) -> &dyn Runner {
        self.ctx.runner.as_ref()
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Installed apps, listed once per search (on first use).
    pub fn installed_apps(&self) -> &[InstalledApp] {
        self.apps.get_or_init(|| apps::inventory(&self.ctx.layout, self.runner(), self.cancel))
    }

    pub fn set_cloud_usage(&self, usage: Vec<CloudUsage>) {
        *self.cloud_usage.lock().unwrap_or_else(PoisonError::into_inner) = usage;
    }
}

/// How often a detector still filling its groups sends what it has so far.
pub const LIVE_EVERY: Duration = Duration::from_millis(1200);

/// Paces a detector's sends of groups it's still filling (see [`FindEvent::Group`]).
pub(super) struct Live(Instant);

impl Live {
    pub(super) fn new() -> Self {
        Self(Instant::now())
    }

    /// Whether it's time to send what there is so far; if so, the clock starts again.
    pub(super) fn due(&mut self) -> bool {
        let due = self.0.elapsed() >= LIVE_EVERY;
        if due {
            self.0 = Instant::now();
        }
        due
    }

    /// Send copies of `groups` (those with anything in them) when it's time.
    pub(super) fn send(&mut self, groups: &[&Group], emit: &mut dyn FnMut(Group)) {
        if self.due() {
            for g in groups.iter().filter(|g| !g.items.is_empty()) {
                emit((*g).clone());
            }
        }
    }
}

/// Threads each detector's walks get (measured on an 8-core Mac: 2 left the big walks slow,
/// more than 4 gave nothing back).
const DETECTOR_THREADS: usize = 4;

/// Start a search. Returns at once; groups arrive on the stream as they are found.
pub fn spawn(ctx: Arc<FindContext>, opts: FindOptions) -> FindStream {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_worker = Arc::clone(&cancel);
    let spawned = thread::Builder::new().name("spacebooster-find".into()).spawn(move || {
        run(&ctx, &opts, &cancel_worker, &tx);
    });
    if spawned.is_err() {
        // No thread: end the stream at once with an empty, cancelled summary.
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(FindEvent::Finished {
            summary: FindSummary { model_version: MODEL_VERSION, cancelled: true, ..FindSummary::default() },
        });
        return FindStream { rx, cancel };
    }
    FindStream { rx, cancel }
}

#[derive(Default)]
struct Totals {
    groups: usize,
    findings: usize,
    reclaimable: u64,
    recommended: u64,
}

fn run(ctx: &FindContext, opts: &FindOptions, cancel: &AtomicBool, tx: &mpsc::Sender<FindEvent>) {
    let started = Instant::now();
    let detectors: Vec<Detector> = Detector::ALL
        .into_iter()
        .filter(|d| d.sections().iter().any(|s| opts.wants(*s)))
        .filter(|d| *d != Detector::Developer || opts.developer_source.is_some())
        .collect();
    let _ = tx.send(FindEvent::Started { detectors: detectors.clone() });
    let scan = Scan::new(ctx, opts, cancel);
    let totals = Mutex::new(Totals::default());
    // Quick detectors still running; the last one to finish says the scan is done.
    let quick_left = Mutex::new(detectors.iter().filter(|d| !d.is_slow()).count());
    let slow: Vec<Detector> = detectors.iter().copied().filter(|d| d.is_slow()).collect();
    let summary_now = |t: &Totals| FindSummary {
        model_version: MODEL_VERSION,
        os: Some(ctx.layout.os),
        elevated: scan.elevated,
        groups: t.groups,
        findings: t.findings,
        reclaimable_bytes: t.reclaimable,
        recommended_bytes: t.recommended,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        cancelled: cancel.load(Ordering::Relaxed),
        drives: Vec::new(),
        cloud: Vec::new(),
    };
    let quick_done = |tx: &mpsc::Sender<FindEvent>| {
        let mut summary = summary_now(&totals.lock().unwrap_or_else(PoisonError::into_inner));
        summary.drives = ctx.runner.drives();
        let _ = tx.send(FindEvent::QuickDone { summary, slow: slow.clone() });
    };
    if *quick_left.lock().unwrap_or_else(PoisonError::into_inner) == 0 {
        quick_done(tx);
    }
    thread::scope(|s| {
        for det in &detectors {
            let det = *det;
            let tx = tx.clone();
            let scan = &scan;
            let totals = &totals;
            let quick_left = &quick_left;
            let quick_done = &quick_done;
            let _ = thread::Builder::new().name(format!("spacebooster-find-{det:?}")).spawn_scoped(
                s,
                move || {
                    let t0 = Instant::now();
                    // What each group counted when last sent: a group sent again replaces it.
                    let mut sent: HashMap<String, (usize, u64, u64)> = HashMap::new();
                    let mut emit = |group: Group| {
                        if !scan.opts.wants(group.section) {
                            return;
                        }
                        let Some(group) = policy::finalize(group, scan) else { return };
                        let now = (group.items.len(), group.reclaimable_bytes, group.recommended_bytes);
                        let before = sent.insert(group.id.clone(), now);
                        {
                            let mut t = totals.lock().unwrap_or_else(PoisonError::into_inner);
                            let (items, reclaimable, recommended) = before.unwrap_or_default();
                            if before.is_none() {
                                t.groups += 1;
                            }
                            t.findings = t.findings - items + now.0;
                            t.reclaimable = t.reclaimable - reclaimable + now.1;
                            t.recommended = t.recommended - recommended + now.2;
                        }
                        let _ = tx.send(FindEvent::Group { group });
                    };
                    // Its own few threads for its walks: on rayon's shared pool one big walk
                    // queued ahead of every small one, and quick detectors waited seconds.
                    match rayon::ThreadPoolBuilder::new()
                        .num_threads(DETECTOR_THREADS)
                        .thread_name(move |i| format!("spacebooster-{det:?}-{i}"))
                        .build()
                    {
                        Ok(pool) => pool.install(|| run_detector(det, scan, &mut emit)),
                        Err(_) => run_detector(det, scan, &mut emit),
                    }
                    let elapsed_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let groups = sent.len();
                    let _ = tx.send(FindEvent::DetectorDone { detector: det, elapsed_ms, groups });
                    if !det.is_slow() {
                        let mut left = quick_left.lock().unwrap_or_else(PoisonError::into_inner);
                        *left -= 1;
                        if *left == 0 {
                            quick_done(&tx);
                        }
                    }
                },
            );
        }
    });
    // A detector whose thread couldn't start never counted down: the scan is still done.
    if *quick_left.lock().unwrap_or_else(PoisonError::into_inner) > 0 {
        quick_done(tx);
    }
    let mut summary = summary_now(&totals.lock().unwrap_or_else(PoisonError::into_inner));
    summary.drives = ctx.runner.drives();
    summary.cloud = std::mem::take(&mut *scan.cloud_usage.lock().unwrap_or_else(PoisonError::into_inner));
    let _ = tx.send(FindEvent::Finished { summary });
}

fn run_detector(det: Detector, scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    match det {
        Detector::Trash => super::trash_bins::detect(scan, emit),
        Detector::Downloads => super::downloads::detect(scan, emit),
        Detector::Caches => super::app_caches::detect(scan, emit),
        Detector::System => super::system::detect(scan, emit),
        Detector::Apps => super::unused_apps::detect(scan, emit),
        Detector::Files => super::files::detect(scan, emit),
        Detector::Simulators => super::simulators::detect(scan, emit),
        Detector::Screenshots => super::screenshots::detect(scan, emit),
        Detector::Backups => super::backups::detect(scan, emit),
        Detector::Builds => super::builds::detect(scan, emit),
        Detector::Games => super::games::detect(scan, emit),
        Detector::Models => super::models::detect(scan, emit),
        Detector::Containers => super::containers::detect(scan, emit),
        Detector::Vms => super::vms::detect(scan, emit),
        Detector::Video => super::video::detect(scan, emit),
        Detector::Photos => super::photos::detect(scan, emit),
        Detector::Music => super::music::detect(scan, emit),
        Detector::Developer => {
            if let Some(source) = &scan.opts.developer_source {
                // Other detectors list these one by one; don't measure or count them twice.
                let o = scan.opts;
                let wanted = |id: &str| {
                    !(o.wants(Section::Simulators) && super::simulators::replaces_target(id)
                        || o.wants(Section::Builds) && super::builds::replaces_target(id)
                        || o.wants(Section::Models) && super::models::replaces_target(id)
                        || o.wants(Section::Containers) && super::containers::replaces_target(id))
                };
                // The package caches so far, while the rest is measured (the toolchains wait for
                // the end: telling versions apart looks through the projects).
                let mut live = Live::new();
                let mut so_far = |targets: &[ScanTarget]| {
                    if live.due() {
                        let mine: Vec<ScanTarget> =
                            targets.iter().filter(|t| wanted(&t.id)).cloned().collect();
                        for g in super::developer::groups(&mine) {
                            emit(g);
                        }
                    }
                };
                let mut targets = source(scan.cancel, &wanted, &mut so_far);
                targets.retain(|t| wanted(&t.id));
                if scan.opts.wants(Section::Toolchains) {
                    for g in super::toolchains::groups(scan, &targets) {
                        emit(g);
                    }
                }
                for g in super::developer::groups(&targets) {
                    emit(g);
                }
            }
        }
    }
}
