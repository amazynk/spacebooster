//! The main window's controller: owns the view model, runs the engine off the UI thread, and
//! keeps the screens' models in step with it.
//!
//! Work happens on helper threads (the search, cleaning, restoring, measuring for the space map,
//! thumbnails); each posts an [`Event`] back to the UI thread. Nothing runs on a timer while the
//! app is idle, so an idle window draws nothing.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use spacebooster_core::{
    config::Config,
    db,
    find::{
        Area, Detector, ExecOptions, ExecReport, ExecStatus, FindContext, FindEvent, FindOptions, Goal,
        Removal,
        engine::{DeveloperSource, FindSummary},
        execute, execute_with, goals,
        model::{Action, Finding, FindingKind, OsCommand, Section},
        runner::DriveSpace,
        spawn,
    },
    history,
    quarantine::{self, QuarantineSession, RestoreOutcome, RestoreStrategy},
    safety,
    watch::{
        self, WatchSettings,
        schedule::{Scheduler, SchedulerKind},
    },
};
use spacebooster_ui_markup::{
    AppCard, AppHint, AppWindow, AreaView, ChoiceView, CrumbView, DriveView, DupSetView, FxPiece,
    GoalCardView, GoalGroupView, GoalItemView, GroupView, ItemView, KindPair, MapRow, NavEntry, Page,
    RankView, ReviewSectionView, SessionView, SideArea, SideGoal, SwitchView, Theme, ThemeMode, TileView,
    TrophyView, Ui, WinChip,
};

use crate::{
    clean_run,
    family::{self, App as FamilyApp, Family, Verb},
    format, fx, goal_views, gpu,
    i18n::{self, tr, trn},
    levels,
    map::{self, MapState},
    mapstore::{self, Store},
    opener,
    prefs::{self, Prefs, ThemeChoice},
    review, scan_bar,
    selection::{self, ADDED_GROUP, Keep, Selection},
    sound::{self, Sfx},
    spacetree::{self, Node, NodeKind, Progress},
    specular::{self, Handoff},
    thumbs::{Decoded, Thumbs},
    timing,
    treemap::{Direction, Rect, Slot},
    trophies,
    views::{self, Ctx, strings, sync},
};

/// A suggestion's target that means "restore this Safety net session first".
const RESTORE_THEN: &str = "restore:";

/// Duplicate sets shown at once.
const SETS_SHOWN: usize = 100;
/// How often the window redraws while a scan sends findings in.
const REFRESH_EVERY: Duration = Duration::from_millis(150);

/// What the app runs against. The real app uses the system; the demo and tests a fake one.
pub struct Options {
    pub ctx: Arc<FindContext>,
    /// Thresholds and folders for the search; sections and developer mode come from Settings.
    pub find: FindOptions,
    /// Produces the developer catalogue (the command line's scanner), when available.
    pub developer_source: Option<DeveloperSource>,
    /// Where settings are saved; `None` keeps them in memory only.
    pub prefs_path: Option<PathBuf>,
    /// How the OS scheduler starts this copy of Spacebooster (`watch --once` is added); `None`
    /// leaves the background check unavailable.
    pub self_command: Option<OsCommand>,
    /// Running inside Flatpak: the scheduler is the host's.
    pub flatpak: bool,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("os", &self.ctx.layout.os)
            .field("home", &self.ctx.layout.home)
            .field("prefs_path", &self.prefs_path)
            .finish_non_exhaustive()
    }
}

/// Work finished on another thread.
enum Event {
    /// Which of Amazynk's other apps are installed.
    Family(Family),
    Startup {
        drives: Vec<DriveSpace>,
        tools: Vec<&'static str>,
        areas: Vec<Area>,
        elevated: bool,
    },
    /// Specular looked for, with the folders photos could be in.
    Handoff(Handoff, Vec<PathBuf>),
    /// The background check registered (with which scheduler), removed (`None`), or failed.
    Scheduled(Result<Option<SchedulerKind>, String>),
    Find {
        search: u64,
        event: FindEvent,
    },
    /// How many of the things being cleaned are done so far.
    CleanProgress(usize),
    Cleaned {
        report: Result<ExecReport, String>,
        findings: Vec<Finding>,
    },
    Restored {
        result: Result<(u64, usize, usize), String>,
        again: bool,
    },
    Purged(Result<u64, String>),
    Sessions(Result<Sessions, String>),
    Thumb(PathBuf, Option<Decoded>),
    /// A top-level folder of a map walk, measured; the walk's thread copies it, one for the kept
    /// map and one for the map on show, so the window's thread doesn't have to.
    MapPart {
        scan: u64,
        part: (Node, Node),
    },
    Measured {
        scan: u64,
        tree: Option<(Node, Node)>,
    },
    Launched(Result<String, String>),
}

/// A screen to come back to: the page, and the goal or area it shows.
#[derive(Clone, Copy, PartialEq)]
struct Place {
    page: Page,
    goal: Option<&'static str>,
    area: Option<Area>,
}

#[derive(Default)]
struct History {
    here: Option<Place>,
    back: Vec<Place>,
    forward: Vec<Place>,
    /// Set while Back or Forward moves, so the move isn't recorded as a new visit.
    moving: bool,
}

/// How many screens Back remembers.
const HISTORY_LIMIT: usize = 50;

struct Sessions {
    list: Vec<QuarantineSession>,
    /// When each cleanup that freed something ran, for the monthly streak.
    times: Vec<i64>,
    lifetime: u64,
    cleanups: u64,
    since: Option<i64>,
}

thread_local! {
    static CURRENT: RefCell<Weak<Controller>> = const { RefCell::new(Weak::new()) };
}

/// Hand `event` to the controller on the UI thread.
fn post(event: Event) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(c) = CURRENT.with(|c| c.borrow().upgrade()) {
            c.handle(event);
        }
    });
}

/// Tiles moving to fresher sizes: where each was, by [`tile_key`], and when the move began.
type Morph = (HashMap<(PathBuf, u8), Rect>, Instant);

/// The map's timing: the short stay on an old folder before it's measured again, and tiles
/// moving to fresher sizes.
#[derive(Default)]
struct MapMotion {
    dwell: slint::Timer,
    morph: RefCell<Option<Morph>>,
    morph_timer: slint::Timer,
    /// Parts of a walk come in bursts (many small folders at once): they're gathered and put on
    /// the map together, a few times a second.
    parts: RefCell<Vec<(Node, Node)>>,
    parts_timer: slint::Timer,
}

/// A walk for the space map in progress.
struct Measuring {
    id: u64,
    /// The folder being measured.
    path: PathBuf,
    cancel: Arc<AtomicBool>,
    progress: Arc<Progress>,
    /// Started without the map on show (the first measure of home, after the search): moving
    /// around the map doesn't stop it.
    background: bool,
}

struct Search {
    id: u64,
    cancel: Arc<AtomicBool>,
    detectors: usize,
    done: usize,
    /// The detectors still running, in the order they started.
    running: Vec<Detector>,
    /// When it began, and the loading bar it shows.
    started: Instant,
    bar: scan_bar::Bar,
    /// The pops played along the bar so far.
    pops: u32,
    /// Undo while it ran put things back under new names: look again once it's done.
    again: bool,
    /// The scan is done ([`FindEvent::QuickDone`]): the bar is gone and only the slow walks
    /// (large files, duplicates) are still looking.
    quick_done: bool,
}

/// The cleaning run on show: its ticks, how far it has played against how far the clean
/// really is, whether it's paced (not with less motion), and the real result once it's in,
/// waiting for the run to end.
struct Cleaning {
    run: clean_run::Run,
    pace: clean_run::Pace,
    started: Instant,
    paced: bool,
    done: Option<(Result<ExecReport, String>, Vec<Finding>)>,
}

#[derive(Default)]
struct Undo {
    session: Option<String>,
    /// The lists' groups the last clean took items out of, as they were: Undo puts them back.
    groups: Vec<spacebooster_core::find::model::Group>,
    /// Those groups while their Undo restores.
    restoring: Vec<spacebooster_core::find::model::Group>,
}

#[derive(Default)]
struct Models {
    nav: Rc<VecModel<NavEntry>>,
    side_areas: Rc<VecModel<SideArea>>,
    drives: Rc<VecModel<DriveView>>,
    found: Rc<VecModel<GroupView>>,
    areas: Rc<VecModel<AreaView>>,
    goal_groups: Rc<VecModel<GoalGroupView>>,
    /// Home's biggest-first rows, kept between updates so a filter click reuses them.
    home_all: Rc<VecModel<GoalItemView>>,
    review: Rc<VecModel<ReviewSectionView>>,
    dup_sets: Rc<VecModel<DupSetView>>,
    large: Rc<VecModel<GroupView>>,
    family: Rc<VecModel<AppCard>>,
    sessions: Rc<VecModel<SessionView>>,
    tiles: Rc<VecModel<TileView>>,
    map_list: Rc<VecModel<MapRow>>,
    crumbs: Rc<VecModel<CrumbView>>,
    roots: Rc<VecModel<ChoiceView>>,
    switches: Rc<VecModel<SwitchView>>,
    /// Item models of groups and duplicate sets, by screen and id, kept between updates.
    items: RefCell<HashMap<String, Rc<VecModel<ItemView>>>>,
}

impl Models {
    fn items(&self, key: &str) -> Rc<VecModel<ItemView>> {
        Rc::clone(self.items.borrow_mut().entry(key.to_string()).or_default())
    }
}

struct Controller {
    ui: AppWindow,
    opts: Options,
    prefs: RefCell<Prefs>,
    sel: RefCell<Selection>,
    models: Models,
    search: RefCell<Option<Search>>,
    searches: Cell<u64>,
    searched: Cell<bool>,
    cleaning: Cell<bool>,
    undo: RefCell<Undo>,
    thumbs: RefCell<Thumbs<Image>>,
    map: RefCell<MapState>,
    /// The map's walks in progress: usually one; a folder opened while a bigger walk hasn't
    /// got to it yet gets one of its own.
    measuring: RefCell<Vec<Measuring>>,
    measures: Cell<u64>,
    map_timer: slint::Timer,
    map_root: RefCell<PathBuf>,
    drives: RefCell<Vec<DriveSpace>>,
    tools: RefCell<Vec<&'static str>>,
    /// The areas found on this computer; the everyday three until known.
    areas: RefCell<Vec<Area>>,
    /// The sidebar area the user opened or closed; until they do (and again after they pick a
    /// goal), the area of the screen on show is the open one.
    side_open: Cell<Option<Area>>,
    side_touched: Cell<bool>,
    /// The area whose page is on show (or was last).
    area_page: Cell<Option<Area>>,
    /// The goal on screen, its filter in days, its expanded rows, and how its tables are
    /// sorted.
    goal: Cell<Option<&'static Goal>>,
    goal_days: Cell<u32>,
    goal_expanded: RefCell<HashSet<String>>,
    goal_sort: Cell<goal_views::Sort>,
    /// Home's biggest-first list: its sort and its "not used for" filter (0: everything).
    home_all_sort: Cell<goal_views::Sort>,
    home_all_days: Cell<u32>,
    /// A redraw is due soon: the scan's findings come many times a second, and redrawing for
    /// each kept the window too busy to take clicks.
    refresh_due: Cell<bool>,
    /// Screens visited, for Back and Forward; `here` is the one on show.
    history: RefCell<History>,
    /// Missions this run emptied, stamped "Cleared" on the board.
    cleared_goals: RefCell<HashSet<&'static str>>,
    /// Freed since Spacebooster opened, and freed over its lifetime (for the board's reward).
    freed_run: Cell<u64>,
    lifetime: Cell<u64>,
    /// Trophies, kept between runs, and where.
    trophies: RefCell<trophies::Saved>,
    trophies_path: Option<PathBuf>,
    /// Months in a row with a cleanup, and how many cleanups so far.
    streak: Cell<u32>,
    cleanups: Cell<u64>,
    /// This run, per area: what was cleaned, and the safe part of it (for the area's stars).
    run_areas: RefCell<HashMap<Area, (u64, u64)>>,
    /// Sound effects, and what they react to: the bag's count and the missions found so far.
    sound: RefCell<sound::Sound>,
    bag_count: Cell<usize>,
    found_count: Cell<usize>,
    /// The effects over the results: what's running, its frame timer, and the GPU drawing it
    /// (rays and confetti on textures of their own), made on first use.
    fx: RefCell<Option<(fx::Burst, Instant)>>,
    fx_timer: slint::Timer,
    /// Moves the scan's loading bar along while a search runs.
    scan_timer: slint::Timer,
    /// The cleaning run, its ticks, and the results' count going up.
    run: RefCell<Option<Cleaning>>,
    run_timer: slint::Timer,
    count_timer: slint::Timer,
    /// The space map's zoom: the tile rect it starts from, in or out, and when it began.
    map_zoom: Cell<Option<(Rect, bool, Instant)>>,
    zoom_timer: slint::Timer,
    /// What the map has measured, kept between runs, and where.
    map_store: RefCell<Store>,
    map_store_path: Option<PathBuf>,
    map_motion: MapMotion,
    fx_gpu: RefCell<Option<(fx::Gpu, fx::Gpu)>>,
    /// The permanent items in Review the user ticked, one by one, for Clean to take.
    review_ok: RefCell<HashSet<String>>,
    /// The goals folded away in Review.
    review_folded: RefCell<HashSet<String>>,
    /// Review's order and search.
    review_view: RefCell<review::View>,
    toast_timer: slint::Timer,
    purge_armed: RefCell<String>,
    watch: RefCell<WatchSettings>,
    /// What Settings says about the background check ("Checks every hour…" or an error).
    watch_status: RefCell<String>,
    handoff: RefCell<Handoff>,
    /// Amazynk's other apps that are installed, for the suggestions and the Amazynk page.
    family: RefCell<Family>,
    photo_folders: RefCell<Vec<PathBuf>>,
    photo_folder: Cell<usize>,
    /// What to do once the window is up: scan (every launch on Home, and the notification's),
    /// or show the welcome first (the first launch).
    on_start: Cell<OnStart>,
    /// A screen to open once start-up is done (`SPACEBOOSTER_PAGE`, for screenshots).
    open_on_start: Cell<Option<Page>>,
    /// A goal to open once start-up is done (`app --goal <id>`).
    goal_on_start: RefCell<Option<String>>,
}

/// The app: one main window.
pub struct App {
    c: Rc<Controller>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App").field("opts", &self.c.opts).finish_non_exhaustive()
    }
}

impl App {
    /// Build the window with saved settings applied. Nothing runs in the background until
    /// [`App::start`].
    #[expect(clippy::too_many_lines, reason = "the app's state, set up field by field")]
    pub fn new(opts: Options) -> Result<Self, slint::PlatformError> {
        let ui = AppWindow::new()?;
        let prefs = Prefs::load(opts.prefs_path.as_deref());
        let layout = &opts.ctx.layout;
        let personal: Vec<PathBuf> = layout.personal_folders().iter().map(|p| p.to_path_buf()).collect();
        let mut sel = Selection::new(false, personal);
        if let Some(rule) = Keep::ALL.get(prefs.keep_rule) {
            sel.set_keep_rule(*rule);
        }
        let home = layout.home.clone();
        let watch = opts.prefs_path.as_deref().and_then(Path::parent).map_or_default(WatchSettings::load);
        let watch_status = if watch.any() {
            kind_text(Scheduler::new(layout, opts.ctx.runner.as_ref()).kind())
        } else {
            String::new()
        };
        let photo_folders = vec![layout.pictures.clone()];
        let c = Rc::new(Controller {
            ui,
            prefs: RefCell::new(prefs),
            sel: RefCell::new(sel),
            models: Models::default(),
            search: RefCell::new(None),
            searches: Cell::new(0),
            searched: Cell::new(false),
            cleaning: Cell::new(false),
            undo: RefCell::new(Undo::default()),
            thumbs: RefCell::new(Thumbs::new(|path, decoded| post(Event::Thumb(path, decoded)))),
            map: RefCell::new(MapState::default()),
            measuring: RefCell::new(Vec::new()),
            measures: Cell::new(0),
            map_timer: slint::Timer::default(),
            map_root: RefCell::new(home),
            drives: RefCell::new(Vec::new()),
            tools: RefCell::new(Vec::new()),
            areas: RefCell::new(vec![Area::Files, Area::Apps, Area::System]),
            side_open: Cell::new(None),
            side_touched: Cell::new(false),
            area_page: Cell::new(None),
            goal: Cell::new(None),
            goal_days: Cell::new(0),
            goal_expanded: RefCell::new(HashSet::new()),
            goal_sort: Cell::new(goal_views::Sort::default()),
            home_all_sort: Cell::new(goal_views::Sort { key: goal_views::SortKey::Size, flipped: false }),
            home_all_days: Cell::new(0),
            refresh_due: Cell::new(false),
            history: RefCell::new(History::default()),
            cleared_goals: RefCell::new(HashSet::new()),
            freed_run: Cell::new(0),
            lifetime: Cell::new(0),
            trophies: RefCell::new(trophies::Saved::load(
                trophies::Saved::path(opts.prefs_path.as_deref()).as_deref(),
            )),
            trophies_path: trophies::Saved::path(opts.prefs_path.as_deref()),
            streak: Cell::new(0),
            cleanups: Cell::new(0),
            run_areas: RefCell::new(HashMap::new()),
            sound: RefCell::new(sound::Sound::default()),
            bag_count: Cell::new(0),
            found_count: Cell::new(0),
            fx: RefCell::new(None),
            fx_timer: slint::Timer::default(),
            scan_timer: slint::Timer::default(),
            run: RefCell::new(None),
            run_timer: slint::Timer::default(),
            count_timer: slint::Timer::default(),
            map_zoom: Cell::new(None),
            zoom_timer: slint::Timer::default(),
            map_store: RefCell::new(
                map_file(opts.prefs_path.as_deref()).as_deref().map_or_else(Store::default, Store::load),
            ),
            map_store_path: map_file(opts.prefs_path.as_deref()),
            map_motion: MapMotion::default(),
            fx_gpu: RefCell::new(None),
            review_ok: RefCell::new(HashSet::new()),
            review_folded: RefCell::new(HashSet::new()),
            review_view: RefCell::new(review::View::default()),
            toast_timer: slint::Timer::default(),
            purge_armed: RefCell::new(String::new()),
            watch: RefCell::new(watch),
            watch_status: RefCell::new(watch_status),
            handoff: RefCell::new(Handoff::default()),
            family: RefCell::new(Family::default()),
            photo_folders: RefCell::new(photo_folders),
            photo_folder: Cell::new(0),
            on_start: Cell::new(OnStart::Nothing),
            open_on_start: Cell::new(None),
            goal_on_start: RefCell::new(None),
            opts,
        });
        CURRENT.with(|cur| *cur.borrow_mut() = Rc::downgrade(&c));
        c.bind_models();
        c.wire();
        c.apply_look();
        c.apply_sound();
        // Until the quarantine is read: nothing held.
        c.show_sessions(&Sessions {
            list: Vec::new(),
            times: Vec::new(),
            lifetime: 0,
            cleanups: 0,
            since: None,
        });
        c.refresh();
        Ok(Self { c })
    }

    pub fn window(&self) -> &AppWindow {
        &self.c.ui
    }

    /// Start the background work: drives, developer tools, quarantine expiry and the list of
    /// sessions. Call once the window is on screen.
    pub fn start(&self) {
        // Developer tools and areas first (a few `stat` calls), so a search started right away
        // already includes the Developer area's goals.
        {
            let ctx = &self.c.opts.ctx;
            *self.c.tools.borrow_mut() =
                spacebooster_core::find::detect::developer_tools(ctx.runner.as_ref());
            *self.c.areas.borrow_mut() =
                spacebooster_core::find::detect::areas(&ctx.layout, ctx.runner.as_ref())
                    .into_iter()
                    .map(|a| a.area)
                    .collect();
        }
        match self.c.on_start.replace(OnStart::Nothing) {
            OnStart::Nothing => {}
            OnStart::Find => {
                self.c.go(Page::Home);
                self.c.find();
            }
            // The scan waits for the welcome's last step, so Full Disk Access can come first.
            OnStart::Welcome => {
                self.c.go(Page::Home);
                self.c.ui.global::<Ui>().set_onboarding(true);
            }
        }
        if let Some(page) = self.c.open_on_start.take() {
            self.c.go(page);
        }
        if let Some(goal) = self.c.goal_on_start.take() {
            self.c.open_goal(&goal);
        }
        let ctx = Arc::clone(&self.c.opts.ctx);
        let cap = self.c.prefs.borrow().cap_gb;
        thread::spawn(move || {
            let drives = ctx.runner.drives();
            let tools = spacebooster_core::find::detect::developer_tools(ctx.runner.as_ref());
            let areas = spacebooster_core::find::detect::areas(&ctx.layout, ctx.runner.as_ref())
                .into_iter()
                .map(|a| a.area)
                .collect();
            let elevated = ctx.runner.is_elevated();
            post(Event::Startup { drives, tools, areas, elevated });
            post(Event::Handoff(
                specular::detect(ctx.runner.as_ref(), &ctx.layout),
                specular::photo_folders(&ctx.layout),
            ));
            post(Event::Family(family::detect(ctx.runner.as_ref(), &ctx.layout)));
            // Quarantine's time limit and size cap, as the command line applies them.
            if let Ok(mut conn) = db::open() {
                let _ = quarantine::purge_expired(&mut conn);
            }
            let _ = safety::safety_pass(&Config { quarantine_cap_gb: cap, ..Config::load() });
            post(Event::Sessions(load_sessions()));
        });
    }

    pub fn show(&self) -> Result<(), slint::PlatformError> {
        timing::watch(self.c.ui.window());
        self.c.ui.show()?;
        // Slint picks the system language when the window is made; this applies the setting.
        i18n::activate_markup(i18n::current());
        Ok(())
    }

    /// Show, run until the window closes, then stop background work.
    pub fn run(&self) -> Result<(), slint::PlatformError> {
        self.show()?;
        let me = Rc::downgrade(&self.c);
        // Background work starts after the first frame so it can't delay it.
        slint::Timer::single_shot(Duration::from_millis(50), move || {
            if let Some(c) = me.upgrade() {
                App { c }.start();
            }
        });
        self.c.ui.run()?;
        self.c.cancel_search();
        Ok(())
    }

    pub fn go(&self, page: Page) {
        self.c.go(page);
    }

    /// Show the confetti and rays over the results now (the demo's snapshot).
    pub fn celebrate(&self) {
        self.c.celebrate();
    }

    /// Let the app make sounds on the default output (the user can still turn them off).
    pub fn enable_sound(&self) {
        self.c.sound.borrow_mut().enable();
        self.c.apply_sound();
    }

    /// Open on Home and start "Find space" as soon as [`App::start`] runs.
    pub fn find_on_start(&self) {
        self.c.on_start.set(OnStart::Find);
    }

    /// Show the welcome as soon as [`App::start`] runs; its last step starts the scan.
    pub fn welcome_on_start(&self) {
        self.c.on_start.set(OnStart::Welcome);
    }

    /// The welcome was seen before.
    pub fn welcomed(&self) -> bool {
        self.c.prefs.borrow().welcomed
    }

    /// Open on `page` once start-up is done (after `find_on_start`'s Home).
    /// Open the goal `id` once start-up is done (`app --goal <id>`); unknown ids are ignored.
    pub fn open_goal_on_start(&self, id: &str) {
        *self.c.goal_on_start.borrow_mut() = Some(id.to_string());
    }

    /// Open the goal `id` now (as a goal card does).
    pub fn open_goal(&self, id: &str) {
        self.c.open_goal(id);
    }

    pub fn open_on_start(&self, page: Page) {
        self.c.open_on_start.set(Some(page));
    }

    /// Show what Specular detection found (tests; the app looks on a thread).
    pub fn set_handoff(&self, handoff: Handoff, folders: Vec<PathBuf>) {
        self.c.handle(Event::Handoff(handoff, folders));
    }

    /// Say which of Amazynk's apps are installed (tests and the demo).
    pub fn set_family(&self, family: Family) {
        self.c.handle(Event::Family(family));
    }

    /// Switch the background check on or off and wait for the scheduler (tests and the demo).
    pub fn set_watch_now(&self, settings: WatchSettings) {
        *self.c.watch.borrow_mut() = settings;
        let o = &self.c.opts;
        let any = self.c.watch.borrow().any();
        let result =
            self.c.save_watch().and_then(|()| schedule_with(&o.ctx, o.self_command.as_ref(), o.flatpak, any));
        self.c.handle(Event::Scheduled(result));
    }

    /// The background check's status line in Settings.
    pub fn watch_status(&self) -> String {
        self.c.watch_status.borrow().clone()
    }

    /// Start a search, as the Find space button does.
    pub fn find(&self) {
        self.c.find();
    }

    /// Whether a search is running.
    pub fn searching(&self) -> bool {
        self.c.search.borrow().is_some()
    }

    /// Show groups as if a search had found them (tests and the demo).
    pub fn show_groups(&self, groups: Vec<spacebooster_core::find::model::Group>) {
        {
            let mut sel = self.c.sel.borrow_mut();
            for g in groups {
                if g.section == Section::Large {
                    sel.toggle_expanded(&g.id);
                }
                sel.add(g);
            }
        }
        self.c.searched.set(true);
        self.c.refresh();
    }

    /// Open or close a group's list of items.
    pub fn set_expanded(&self, group: &str, open: bool) {
        if self.c.sel.borrow().is_expanded(group) != open {
            self.c.sel.borrow_mut().toggle_expanded(group);
        }
        self.c.refresh();
    }

    pub fn set_theme(&self, theme: ThemeChoice) {
        self.c.prefs.borrow_mut().theme = theme;
        self.c.apply_look();
    }

    pub fn set_language(&self, code: Option<&str>) {
        self.c.prefs.borrow_mut().language = code.map(str::to_owned);
        self.c.apply_look();
        self.c.refresh();
    }

    /// Map this folder (and show the Space map).
    pub fn map_folder(&self, path: &Path) {
        self.c.open_map_root(path);
    }

    /// Measure the folder shown on the map again now (the Refresh button).
    pub fn map_refresh(&self) {
        self.c.map_refresh();
    }

    /// What the map has kept of `path`, if anything (tests).
    pub fn map_saved(&self, path: &Path) -> Option<Node> {
        self.c.map_store.borrow().get(path).cloned()
    }

    /// The folder shown on the map (tests).
    pub fn map_current(&self) -> Option<Node> {
        self.c.map.borrow().current().cloned()
    }

    /// Open the item at this tile index on the map, as a click would (tests).
    pub fn map_open_tile(&self, index: usize) {
        self.c.map.borrow_mut().selected = Some(index);
        if self.c.map.borrow_mut().enter() {
            self.c.map_settle();
            self.c.refresh_map();
        }
    }

    /// The map's status line (tests).
    pub fn map_status(&self) -> String {
        self.c.ui.global::<Ui>().get_map_status().to_string()
    }

    /// Show an already measured tree on the Space map (tests; the app measures on a thread).
    pub fn show_map(&self, root: PathBuf, tree: Option<Node>) {
        *self.c.map_root.borrow_mut() = root;
        self.c.map.borrow_mut().set_root(tree);
        self.c.ui.global::<Ui>().set_page(Page::Map);
        self.c.refresh();
    }

    /// Select the tile at this index on the map.
    pub fn map_select(&self, index: usize) {
        self.c.map.borrow_mut().pick(Some(index));
        self.c.refresh_map();
    }

    /// Whether the map is still measuring.
    pub fn map_busy(&self) -> bool {
        !self.c.measuring.borrow().is_empty()
    }

    /// Run the map's walk in progress here and now, as its thread would (tests, which have no
    /// event loop for the thread's results).
    pub fn map_walk_now(&self) {
        let Some((id, path)) = self.c.measuring.borrow().last().map(|m| (m.id, m.path.clone())) else {
            return;
        };
        let opts = self.c.walk_opts(&path, false);
        let progress = Progress::default();
        let tree = spacetree::scan_parts(&path, &opts, &AtomicBool::new(false), &progress, &mut |part| {
            self.c.handle(Event::MapPart { scan: id, part: (part.clone(), part) });
        });
        self.c.handle(Event::Measured { scan: id, tree: tree.map(|t| (t.clone(), t)) });
    }

    /// The tile of the map called `name` (tests).
    pub fn map_tile(&self, name: &str) -> Option<usize> {
        let m = self.c.map.borrow();
        m.top_tiles().into_iter().find(|i| m.node(*i).is_some_and(|n| n.name == name))
    }

    /// The folders the map's walks in progress are measuring (tests).
    pub fn map_walking(&self) -> Vec<PathBuf> {
        self.c.measuring.borrow().iter().map(|m| m.path.clone()).collect()
    }

    /// Whether the map is waiting out its short stay before measuring an old folder (tests).
    pub fn map_waiting(&self) -> bool {
        self.c.map_motion.dwell.running()
    }

    /// Read the quarantine and history now, on this thread (tests).
    pub fn load_sessions_now(&self) {
        self.c.handle(Event::Sessions(load_sessions()));
    }

    /// Refresh the quarantine screen from the state database.
    pub fn load_sessions(&self) {
        thread::spawn(|| post(Event::Sessions(load_sessions())));
    }

    /// Show the bar that follows a clean (the demo).
    pub fn show_undo(&self, text: &str) {
        let ui = self.c.ui.global::<Ui>();
        ui.set_undo_text(text.into());
        ui.set_can_undo(true);
        ui.set_undo_visible(true);
    }

    pub fn hide_undo(&self) {
        self.c.ui.global::<Ui>().set_undo_visible(false);
    }

    pub fn snapshot(&self) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
        self.c.ui.window().take_snapshot().ok()
    }
}

impl Controller {
    fn bind_models(&self) {
        let ui = self.ui.global::<Ui>();
        let m = &self.models;
        ui.set_nav(ModelRc::from(Rc::clone(&m.nav)));
        ui.set_side_areas(ModelRc::from(Rc::clone(&m.side_areas)));
        ui.set_drives(ModelRc::from(Rc::clone(&m.drives)));
        ui.set_found(ModelRc::from(Rc::clone(&m.found)));
        ui.set_areas(ModelRc::from(Rc::clone(&m.areas)));
        ui.set_goal_groups(ModelRc::from(Rc::clone(&m.goal_groups)));
        ui.set_review(ModelRc::from(Rc::clone(&m.review)));
        ui.set_dup_sets(ModelRc::from(Rc::clone(&m.dup_sets)));
        ui.set_large(ModelRc::from(Rc::clone(&m.large)));
        ui.set_family(ModelRc::from(Rc::clone(&m.family)));
        ui.set_sessions(ModelRc::from(Rc::clone(&m.sessions)));
        ui.set_tiles(ModelRc::from(Rc::clone(&m.tiles)));
        ui.set_map_list(ModelRc::from(Rc::clone(&m.map_list)));
        ui.set_map_crumbs(ModelRc::from(Rc::clone(&m.crumbs)));
        ui.set_map_roots(ModelRc::from(Rc::clone(&m.roots)));
        ui.set_sections(ModelRc::from(Rc::clone(&m.switches)));
    }

    /// Connect the markup's callbacks.
    #[expect(clippy::too_many_lines, reason = "one line per callback")]
    fn wire(self: &Rc<Self>) {
        let ui = self.ui.global::<Ui>();
        macro_rules! on {
            ($setter:ident, |$c:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                ui.$setter(move |$($arg),*| {
                    if let Some($c) = weak.upgrade() {
                        $body;
                    }
                });
            }};
        }
        on!(on_go, |c, page| {
            // Duplicates and Large files in the rail start a search, as from Home.
            match SIDE_PAGES.iter().find(|(_, p)| *p == page) {
                Some((id, _)) => c.open_goal(id),
                None => c.go(page),
            }
        });
        on!(on_back, |c| c.step(false));
        on!(on_forward, |c| c.step(true));
        on!(on_toggle_area, |c, id| c.toggle_area(&id));
        on!(on_open_side_goal, |c, id| c.open_side_goal(&id));
        on!(on_find, |c| c.find());
        on!(on_cancel_find, |c| c.stop_search());
        on!(on_select_recommended, |c| c.select_recommended(Pick::All));
        on!(on_select_goal_recommended, |c| {
            if let Some(goal) = c.goal.get() {
                c.select_recommended(Pick::Goal(goal));
            }
        });
        on!(on_quick_clean, |c| {
            let fresh = {
                let sel = c.sel.borrow();
                sel.recommended(c.opts.ctx.now).iter().any(|f| !sel.is_ticked(&f.id))
            };
            if fresh {
                c.select_recommended(Pick::All);
            }
            c.go(Page::Review);
        });
        on!(on_pick_area, |c, id| {
            if let Some(area) = Area::from_id(&id) {
                c.select_recommended(Pick::Area(area));
            }
        });
        on!(on_clear_goal, |c| {
            if let Some(goal) = c.goal.get() {
                c.sel.borrow_mut().clear_in(goal);
                c.refresh();
            }
        });
        on!(on_toggle_goal_group, |c, id| {
            let days = c.goal_days.get();
            let ids = goal_views::shown_tickable(&c.sel.borrow(), &id, days, c.opts.ctx.now);
            let mut sel = c.sel.borrow_mut();
            if ids.iter().all(|i| sel.is_ticked(i)) {
                for i in &ids {
                    sel.untick(i);
                }
            } else {
                sel.tick_all(ids.iter().map(String::as_str));
            }
            drop(sel);
            c.refresh();
        });
        on!(on_review_remove, |c, id| {
            c.sel.borrow_mut().untick(&id);
            c.review_ok.borrow_mut().remove(id.as_str());
            c.refresh();
        });
        on!(on_review_fold, |c, key| {
            let mut folded = c.review_folded.borrow_mut();
            if !folded.remove(key.as_str()) {
                folded.insert(key.to_string());
            }
            drop(folded);
            c.refresh();
        });
        on!(on_review_search, |c, q| {
            c.review_view.borrow_mut().query = q.to_string();
            c.refresh_review();
        });
        on!(on_review_sort_by, |c, i| {
            c.review_view.borrow_mut().sort = review::Sort::from_index(i);
            c.refresh_review();
        });
        on!(on_review_ok, |c, id| {
            let mut ok = c.review_ok.borrow_mut();
            if !ok.remove(id.as_str()) {
                ok.insert(id.to_string());
            }
            drop(ok);
            c.refresh();
        });
        on!(on_review_ok_all, |c| {
            let ids: Vec<String> = c
                .sel
                .borrow()
                .ticked()
                .into_iter()
                .filter(|f| review::Fate::of(f) == review::Fate::Permanent)
                .map(|f| f.id.clone())
                .collect();
            c.review_ok.borrow_mut().extend(ids);
            c.refresh();
        });
        on!(on_review_clear_section, |c, kind| {
            let ids = review::ids(&c.sel.borrow(), kind, None, &c.review_view.borrow());
            c.take_out(&ids);
        });
        on!(on_review_clear_group, |c, key| {
            let kind = key.split(':').next().and_then(|k| k.parse().ok()).unwrap_or(-1);
            let ids = review::ids(&c.sel.borrow(), kind, Some(&key), &c.review_view.borrow());
            c.take_out(&ids);
        });
        on!(on_hold_short, |c| {
            c.play(Sfx::Nope);
            c.toast(&tr!("Keep holding to clean."));
        });
        on!(on_hold_step, |c, p| c.play(Sfx::Hold(p)));
        on!(on_set_sound, |c, on| {
            c.prefs.borrow_mut().sound = on;
            c.save_prefs();
            c.apply_sound();
            c.play(Sfx::Toggle(true));
        });
        on!(on_pick_volume, |c, i| {
            if let Ok(i) = usize::try_from(i) {
                c.prefs.borrow_mut().volume = i.min(sound::VOLUMES.len() - 1);
                c.save_prefs();
                c.apply_sound();
                c.play(Sfx::Coin);
            }
        });
        on!(on_close_results, |c| {
            c.count_timer.stop();
            c.ui.global::<Ui>().set_results_open(false);
            c.stop_fx();
        });
        on!(on_cancel_purge, |c| {
            c.purge_armed.borrow_mut().clear();
            c.ui.global::<Ui>().set_purge_armed(SharedString::new());
        });
        on!(on_review_clear, |c| {
            c.sel.borrow_mut().clear_ticks();
            c.review_ok.borrow_mut().clear();
            c.refresh();
        });
        on!(on_toast_act, |c| {
            c.ui.global::<Ui>().set_toast(SharedString::new());
            c.go(Page::Review);
        });
        on!(on_dismiss_toast, |c| c.ui.global::<Ui>().set_toast(SharedString::new()));
        on!(on_toggle_group, |c, id| {
            c.sel.borrow_mut().toggle_group(&id);
            c.refresh();
        });
        on!(on_expand_group, |c, id| {
            c.sel.borrow_mut().toggle_expanded(&id);
            c.refresh();
        });
        on!(on_toggle_item, |c, id| {
            c.sel.borrow_mut().toggle_item(&id);
            c.refresh();
        });
        on!(on_clean, |c| c.clean());
        on!(on_open_goal, |c, id| c.open_goal(&id));
        on!(on_pick_goal_filter, |c, i| c.pick_goal_filter(i));
        on!(on_sort_goal, |c, key| {
            c.goal_sort.set(c.goal_sort.get().click(goal_views::SortKey::from_index(key)));
            c.refresh();
        });
        on!(on_set_home_flat, |c, flat| c.set_home_flat(flat));
        on!(on_pick_home_all_filter, |c, i| c.pick_home_all_filter(i));
        on!(on_sort_home_all, |c, key| c.sort_home_all(key));
        on!(on_toggle_home_all, |c| c.toggle_home_all());
        on!(on_expand_goal_item, |c, id| {
            let mut open = c.goal_expanded.borrow_mut();
            if !open.remove(id.as_str()) {
                open.insert(id.to_string());
            }
            drop(open);
            c.refresh();
        });
        on!(on_undo, |c| c.undo_last());
        on!(on_dismiss_undo, |c| c.ui.global::<Ui>().set_undo_visible(false));
        on!(on_pick_keep_rule, |c, i| c.pick_keep_rule(i));
        on!(on_keep_copy, |c, id| {
            c.sel.borrow_mut().keep_copy(&id);
            c.refresh();
        });
        on!(on_reveal, |c, id| c.reveal_finding(&id));
        on!(on_open, |c, id| c.open_finding(&id));
        on!(on_uninstall, |c, id| c.uninstall(&id));
        on!(on_restore_session, |c, id| c.restore(&id));
        on!(on_purge_session, |c, id| c.purge(&id));
        on!(on_set_section, |c, key, on| c.set_section(&key, on));
        on!(on_toggle_use, |c, id| {
            let Some(area) = Area::from_id(&id) else { return };
            if area == Area::Developer {
                let on = c.developer_on();
                c.prefs.borrow_mut().developer = Some(!on);
            } else {
                let on = c.prefs.borrow().uses.contains(&area);
                c.prefs.borrow_mut().set_use(area, !on);
            }
            c.save_prefs();
            c.refresh();
            if area == Area::Developer {
                c.find_developer();
            }
        });
        on!(on_clear_uses, |c| {
            {
                let mut p = c.prefs.borrow_mut();
                p.uses.clear();
                p.developer = Some(false);
            }
            c.save_prefs();
            c.refresh();
        });
        // The welcome: its last step scans (Home under it) as Capy flies to the top bar, and
        // it's done, for good, once Capy lands.
        on!(on_onboarding_scan, |c| {
            c.go(Page::Home);
            c.find();
        });
        on!(on_onboarding_done, |c| {
            c.prefs.borrow_mut().welcomed = true;
            c.save_prefs();
            let ui = c.ui.global::<Ui>();
            ui.set_onboarding(false);
            ui.set_onboarding_leaving(false);
        });
        on!(on_show_welcome, |c| {
            let ui = c.ui.global::<Ui>();
            ui.set_onboarding_leaving(false);
            ui.set_onboarding(true);
        });
        // The welcome's sounds, on the animation's beats (pages/onboarding.slint): a step is a
        // 260 ms rumble, a 900 ms flight, the landing, then the bubble; home is a 380 ms rumble
        // and a 1500 ms trip into the logo.
        on!(on_onboarding_sound, |c, what| {
            let beats: &[(u64, Sfx)] = match what.as_str() {
                "hello" => &[(450, Sfx::Liftoff), (900, Sfx::Pop)],
                "step" => &[(0, Sfx::Rumble), (230, Sfx::Liftoff), (1160, Sfx::Land), (1720, Sfx::Pop)],
                "home" => &[(0, Sfx::Rumble), (350, Sfx::Liftoff), (1880, Sfx::Arrive)],
                _ => &[],
            };
            for &(ms, sfx) in beats {
                c.play_at(ms, sfx);
            }
        });
        on!(on_open_disk_access, |c| {
            let ctx = Arc::clone(&c.opts.ctx);
            thread::spawn(move || {
                let r = ctx
                    .runner
                    .launch(&family::open_url(DISK_ACCESS_SETTINGS, ctx.layout.os))
                    .map(|()| tr!("Opened System Settings. Turn on Spacebooster there."))
                    .map_err(|e| tr!("Couldn't open System Settings: {}", e));
                post(Event::Launched(r));
            });
        });
        on!(on_hide_ask, |c| {
            c.prefs.borrow_mut().ask_hidden = true;
            c.save_prefs();
            c.refresh();
        });
        on!(on_set_developer, |c, on| {
            c.prefs.borrow_mut().developer = Some(on);
            c.save_prefs();
            c.refresh_settings();
            c.find_developer();
        });
        on!(on_pick_ttl, |c, i| {
            if let Some(d) = usize::try_from(i).ok().and_then(|i| prefs::TTL_DAYS.get(i)) {
                c.prefs.borrow_mut().ttl_days = *d;
                c.save_prefs();
                c.refresh_settings();
            }
        });
        on!(on_pick_cap, |c, i| {
            if let Some(g) = usize::try_from(i).ok().and_then(|i| prefs::CAP_GB.get(i)) {
                c.prefs.borrow_mut().cap_gb = *g;
                c.save_prefs();
                c.refresh_settings();
            }
        });
        on!(on_pick_language, |c, i| {
            let code = usize::try_from(i)
                .ok()
                .and_then(|i| i.checked_sub(1))
                .and_then(|i| i18n::LANGUAGES.get(i))
                .map(|l| l.0.to_string());
            c.prefs.borrow_mut().language = code;
            c.save_prefs();
            c.apply_look();
            c.refresh();
        });
        on!(on_pick_theme, |c, i| {
            if let Some(t) = usize::try_from(i).ok().and_then(|i| ThemeChoice::ALL.get(i)) {
                c.prefs.borrow_mut().theme = *t;
                c.save_prefs();
                c.apply_look();
                c.refresh_settings();
            }
        });
        on!(on_map_pick_root, |c, key| c.open_map_root(Path::new(key.as_str())));
        on!(on_map_refresh, |c| c.map_refresh());
        on!(on_map_resized, |c, w, h| {
            c.map.borrow_mut().resize(w, h);
            c.refresh_map();
        });
        on!(on_map_point, |c, x, y| {
            let changed = c.map.borrow_mut().point(x, y);
            let (folder, real) = {
                let m = c.map.borrow();
                m.under_pointer().map_or((false, false), |(i, f)| (f, m.is_real(i)))
            };
            c.ui.global::<Ui>().set_map_under_folder(folder);
            c.ui.global::<Ui>().set_map_under_real(real);
            if changed {
                c.refresh_map_info();
            }
        });
        // The right-click menu: choose the tile under the pointer, then do what was picked.
        on!(on_map_menu, |c, action| {
            if !c.map.borrow_mut().pick_at_pointer() {
                return;
            }
            c.refresh_map_info();
            let ui = c.ui.global::<Ui>();
            match action.as_str() {
                "add" => ui.invoke_map_add(),
                "enter" => ui.invoke_map_enter(),
                "reveal" => ui.invoke_map_reveal(),
                "open" => ui.invoke_map_open(),
                _ => {}
            }
        });
        on!(on_map_click, |c, x, y| {
            // The second click of a double-click lands mid-zoom: it shouldn't open another level.
            if c.map_zoom.get().is_some_and(|(_, _, at)| at.elapsed() < Duration::from_millis(300)) {
                return;
            }
            let opened = c.map.borrow_mut().click(x, y);
            match opened {
                Some(from) => {
                    c.zoom_map(from, true);
                    c.map_settle();
                    c.refresh_map();
                }
                None => c.refresh_map_info(),
            }
        });
        on!(on_map_leave, |c| {
            c.map.borrow_mut().leave();
            c.refresh_map_info();
        });
        on!(on_map_select, |c, i| {
            c.map.borrow_mut().pick(usize::try_from(i).ok());
            c.refresh_map_info();
        });
        on!(on_map_key, |c, key| {
            let dir = match key.as_str() {
                "left" => Direction::Left,
                "right" => Direction::Right,
                "up" => Direction::Up,
                _ => Direction::Down,
            };
            c.map.borrow_mut().step(dir);
            c.refresh_map_info();
        });
        on!(on_map_enter, |c| {
            let from = {
                let m = c.map.borrow();
                m.selected.and_then(|s| m.tiles.get(s)).map(|t| t.rect)
            };
            if c.map.borrow_mut().enter() {
                if let Some(from) = from {
                    c.zoom_map(from, true);
                }
                c.map_settle();
                c.refresh_map();
            }
        });
        on!(on_map_up, |c| {
            if c.map.borrow_mut().up() {
                c.zoom_out_map();
                c.map_settle();
                c.refresh_map();
            }
        });
        on!(on_map_crumb, |c, depth| {
            let depth = usize::try_from(depth).unwrap_or(0);
            if depth < c.map.borrow().path.len() {
                c.map.borrow_mut().to_depth(depth);
                c.zoom_out_map();
                c.map_settle();
                c.refresh_map();
            }
        });
        on!(on_map_reveal, |c| {
            if let Some((path, _, _)) = c.map.borrow().target_path() {
                c.reveal(&path);
            }
        });
        on!(on_map_open, |c| {
            if let Some((path, _, _)) = c.map.borrow().target_path() {
                c.open(&path);
            }
        });
        on!(on_map_add, |c| c.map_add());
        on!(on_set_low_space, |c, on| {
            c.watch.borrow_mut().low_space = on;
            c.apply_watch();
        });
        on!(on_set_monthly, |c, on| {
            c.watch.borrow_mut().monthly = on;
            c.apply_watch();
        });
        on!(on_pick_threshold, |c, i| {
            if let Some(t) = usize::try_from(i).ok().and_then(|i| watch::THRESHOLDS.get(i)) {
                c.watch.borrow_mut().threshold_percent = *t;
                // Only the file changes: the scheduled check reads it each time.
                if let Err(e) = c.save_watch() {
                    c.toast(&e);
                }
                c.refresh_settings();
            }
        });
        on!(on_pick_photo_folder, |c, i| {
            c.photo_folder.set(usize::try_from(i).unwrap_or(0));
            c.refresh_duplicates();
        });
        on!(on_open_specular, |c| c.open_specular());
        on!(on_family_launch, |c, id| {
            if let Some(app) = FamilyApp::from_id(&id) {
                c.launch_app(app, None);
            }
        });
        on!(on_open_discord, |c| {
            let ctx = Arc::clone(&c.opts.ctx);
            thread::spawn(move || {
                let r = ctx
                    .runner
                    .launch(&family::open_url(family::DISCORD, ctx.layout.os))
                    .map(|()| tr!("Opened Discord."))
                    .map_err(|e| tr!("Couldn't open Discord: {}", e));
                post(Event::Launched(r));
            });
        });
        on!(on_hint_act, |c, id, target| {
            // Delete for good's card: restore the session, then open Zynk to send a copy.
            if let Some(session) = target.strip_prefix(RESTORE_THEN) {
                c.purge_armed.borrow_mut().clear();
                c.ui.global::<Ui>().set_purge_armed(SharedString::new());
                c.restore(session);
                c.launch_app(FamilyApp::Zynk, None);
                return;
            }
            if let Some(app) = FamilyApp::from_id(&id) {
                c.launch_app(app, (!target.is_empty()).then(|| PathBuf::from(target.as_str())));
            }
        });
        on!(on_open_in_app, |c, item| {
            let found = c
                .sel
                .borrow()
                .finding(&item)
                .map(|f| (f.path.clone(), family::for_file(&f.path, f.file_type)));
            if let Some((path, Some((app, _)))) = found {
                c.launch_app(app, Some(path));
            }
        });
        on!(on_hint_dismiss, |c, id| c.dismiss_app(&id));
        on!(on_set_suggest_apps, |c, on| {
            {
                let mut p = c.prefs.borrow_mut();
                p.suggest_apps = on;
                // Switching them on again brings back the ones said no to.
                if on {
                    p.dismissed_apps.clear();
                }
            }
            c.save_prefs();
            c.refresh();
        });
        on!(on_get_specular, |c| c.get_specular());
    }

    fn handle(self: &Rc<Self>, event: Event) {
        match event {
            Event::Startup { drives, tools, areas, elevated } => {
                *self.drives.borrow_mut() = drives;
                *self.tools.borrow_mut() = tools;
                *self.areas.borrow_mut() = areas;
                self.sel.borrow_mut().elevated = elevated;
                self.refresh();
            }
            Event::Find { search, event } => self.found(search, event),
            Event::Family(f) => self.got_family(f),
            Event::Handoff(handoff, folders) => {
                *self.handoff.borrow_mut() = handoff;
                if !folders.is_empty() {
                    *self.photo_folders.borrow_mut() = folders;
                }
                if self.photo_folder.get() >= self.photo_folders.borrow().len() {
                    self.photo_folder.set(0);
                }
                self.refresh_duplicates();
            }
            Event::Scheduled(result) => {
                let text = match result {
                    Ok(Some(kind)) => kind_text(kind),
                    Ok(None) => String::new(),
                    Err(e) => {
                        let text = tr!("Couldn't set up the background check: {}", e);
                        self.toast(&text);
                        text
                    }
                };
                *self.watch_status.borrow_mut() = text;
                self.refresh_settings();
            }
            Event::CleanProgress(n) => self.clean_progress(n),
            Event::Cleaned { report, findings } => self.clean_done(report, findings),
            Event::Restored { result, again } => self.restored(result, again),
            Event::Purged(result) => {
                match result {
                    Ok(bytes) => {
                        self.play(Sfx::Purge);
                        self.toast(&tr!("Deleted {} for good", format::bytes(bytes)));
                    }
                    Err(e) => self.toast(&tr!("Couldn't delete: {}", e)),
                }
                self.load_sessions();
            }
            Event::Sessions(result) => match result {
                Ok(s) => self.show_sessions(&s),
                Err(e) => self.toast(&tr!("Couldn't read the quarantine: {}", e)),
            },
            Event::Thumb(path, decoded) => {
                self.thumbs.borrow_mut().store(path, decoded, |d| {
                    let buffer =
                        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&d.rgba, d.width, d.height);
                    Image::from_rgba8(buffer)
                });
                self.refresh();
            }
            Event::MapPart { scan, part } => self.map_part(scan, Some(part), false),
            Event::Measured { scan, tree } => self.map_part(scan, tree, true),
            Event::Launched(result) => match result {
                Ok(text) => self.toast(&text),
                Err(e) => self.toast(&e),
            },
        }
    }

    // ── Navigation and look ──

    fn go(self: &Rc<Self>, page: Page) {
        let ui = self.ui.global::<Ui>();
        if ui.get_page() != page {
            self.play(Sfx::Nav);
        }
        self.visit(Place {
            page,
            goal: if page == Page::Goal { self.goal.get().map(|g| g.id) } else { None },
            area: if page == Page::Area { self.area_page.get() } else { None },
        });
        ui.set_page(page);
        if page == Page::Quarantine || page == Page::Trophies {
            self.load_sessions();
        }
        if page == Page::Duplicates {
            // Specular may have been installed since ("Get Specular").
            let ctx = Arc::clone(&self.opts.ctx);
            thread::spawn(move || {
                post(Event::Handoff(
                    specular::detect(ctx.runner.as_ref(), &ctx.layout),
                    specular::photo_folders(&ctx.layout),
                ));
            });
        }
        if page == Page::Map {
            if self.map.borrow().root.is_none() {
                let root = self.map_root.borrow().clone();
                self.open_map_root(&root);
            } else {
                // Back on the map: a stay brings an old folder up to date.
                self.map_settle();
            }
        }
        self.refresh();
    }

    /// Record a visit: the screen that was on show goes on the Back list, and Forward empties.
    fn visit(&self, to: Place) {
        let mut h = self.history.borrow_mut();
        if !h.moving
            && let Some(from) = h.here
            && from != to
        {
            h.back.push(from);
            if h.back.len() > HISTORY_LIMIT {
                h.back.remove(0);
            }
            h.forward.clear();
        }
        h.here = Some(to);
        let ui = self.ui.global::<Ui>();
        ui.set_can_back(!h.back.is_empty());
        ui.set_can_forward(!h.forward.is_empty());
    }

    /// Back (`forward` false) or Forward one screen.
    fn step(self: &Rc<Self>, forward: bool) {
        let place = {
            let mut h = self.history.borrow_mut();
            let Some(to) = (if forward { h.forward.pop() } else { h.back.pop() }) else { return };
            if let Some(here) = h.here {
                if forward { h.back.push(here) } else { h.forward.push(here) }
            }
            h.moving = true;
            to
        };
        if let Some(goal) = place.goal.and_then(goals::goal)
            && self.goal.get().map(|g| g.id) != Some(goal.id)
        {
            self.goal.set(Some(goal));
            self.goal_days.set(goal.default_unused_days);
            self.goal_expanded.borrow_mut().clear();
            self.goal_sort.set(goal_views::Sort::default());
        }
        if let Some(area) = place.area {
            self.area_page.set(Some(area));
        }
        self.side_touched.set(false);
        self.go(place.page);
        self.history.borrow_mut().moving = false;
    }

    /// What trophies are judged on, with `extra` bytes freed that the history doesn't have yet.
    fn facts(&self, saved: &trophies::Saved, extra: u64) -> trophies::Facts {
        trophies::Facts {
            lifetime: self.lifetime.get() + extra,
            streak: self.streak.get().max(u32::from(extra > 0)),
            restored: saved.restored,
            biggest: saved.biggest,
        }
    }

    /// Something came back from the Safety net: Second thoughts.
    fn trophy_for_restore(&self) {
        let fresh = {
            let mut saved = self.trophies.borrow_mut();
            saved.restored += 1;
            let facts = self.facts(&saved, 0);
            saved.check(&facts, spacebooster_core::find::fsinfo::now_secs())
        };
        self.save_trophies();
        self.show_trophies();
        self.announce(&fresh);
    }

    fn save_trophies(&self) {
        self.trophies.borrow().save(self.trophies_path.as_deref());
    }

    /// After a clean: unlock what it earned, save, and the trophies that are new.
    fn trophies_after_clean(&self, events: &[&'static str], freed: u64) -> Vec<&'static trophies::Trophy> {
        let now = spacebooster_core::find::fsinfo::now_secs();
        let mut ids: Vec<&str> = events.to_vec();
        {
            let sel = self.sel.borrow();
            let t = self.opts.ctx.now;
            let gone = |id: &str| goals::goal(id).is_some_and(|g| self.cleared_goals.borrow().contains(g.id));
            if gone("trash")
                && goals::goal("trash").is_some_and(|g| sel.groups().iter().all(|gr| !g.owns_group(gr)))
            {
                ids.push("trash");
            }
            if gone("caches") && goals::goal("caches").is_some_and(|g| sel.recommended_in(g, t).is_empty()) {
                ids.push("cache");
            }
            if self.freed_run.get() > 0 && sel.summary(t).0 == 0 {
                ids.push("spot");
            }
            if self.run_areas.borrow().keys().any(|a| self.area_stars(&sel, *a).0 == 3) {
                ids.push("zone");
            }
        }
        let fresh = {
            let mut saved = self.trophies.borrow_mut();
            let mut fresh: Vec<&'static trophies::Trophy> =
                ids.iter().filter_map(|id| trophies::by_id(id)).filter(|t| saved.unlock(t.id, now)).collect();
            let facts = self.facts(&saved, freed);
            fresh.extend(saved.check(&facts, now));
            fresh
        };
        self.save_trophies();
        self.show_trophies();
        fresh
    }

    /// Say which trophies were just unlocked, when the results panel isn't there to.
    fn announce(&self, fresh: &[&'static trophies::Trophy]) {
        if let Some(t) = fresh.first() {
            self.toast_with(&tr!("Trophy unlocked: {}", t.name()), &tr!("Trophies"));
        }
    }

    fn trophy_views(&self, list: &[&'static trophies::Trophy]) -> Vec<TrophyView> {
        let saved = self.trophies.borrow();
        let facts = self.facts(&saved, 0);
        list.iter()
            .map(|t| {
                let on = saved.has(t.id);
                let (fraction, progress) = match t.progress(&facts) {
                    Some((v, of)) if of > 0 => {
                        #[expect(clippy::cast_precision_loss, reason = "a bar's fill")]
                        let f = v as f32 / of as f32;
                        let text = if t.id.starts_with('g') {
                            tr!("{} / {}", format::bytes(v), format::bytes(of))
                        } else {
                            tr!("{} / {}", v, of)
                        };
                        (f, text)
                    }
                    _ => (if on { 1.0 } else { 0.0 }, String::new()),
                };
                TrophyView {
                    id: t.id.into(),
                    icon: (if on { t.icon } else { "lock" }).into(),
                    name: t.name().into(),
                    say: t.say().into(),
                    on,
                    fraction,
                    progress: progress.into(),
                }
            })
            .collect()
    }

    /// The Trophies page: every trophy, the road of ranks and the tallies.
    fn show_trophies(&self) {
        let ui = self.ui.global::<Ui>();
        let all: Vec<&'static trophies::Trophy> = trophies::TROPHIES.iter().collect();
        let views = self.trophy_views(&all);
        let got = views.iter().filter(|v| v.on).count() as u64;
        ui.set_trophy_count(tr!("{} of {}", got, all.len()).into());
        ui.set_trophies(ModelRc::new(VecModel::from(views)));
        ui.set_ranks(ModelRc::new(VecModel::from(
            levels::ranks()
                .into_iter()
                .map(|(level, xp, name)| RankView {
                    level: i32::try_from(level).unwrap_or(1),
                    name: name.into(),
                    xp: tr!("{} XP", xp).into(),
                })
                .collect::<Vec<_>>(),
        )));
        ui.set_cleanups(format::count(self.cleanups.get()).into());
        ui.set_streak(format::count(u64::from(self.streak.get())).into());
    }

    /// An area's stars this run, what safe space is left in it, and the safe share gone.
    fn area_stars(&self, sel: &Selection, area: Area) -> (i32, u64, f32) {
        let (done, safe_done) = self.run_areas.borrow().get(&area).copied().unwrap_or_default();
        let t = self.opts.ctx.now;
        let safe_left: u64 = goals::GOALS
            .iter()
            .filter(|g| g.area == area)
            .flat_map(|g| sel.recommended_in(g, t))
            .map(|f| f.size)
            .sum();
        let stars = if done == 0 {
            0
        } else if safe_left == 0 {
            3
        } else if safe_done >= safe_left {
            2
        } else {
            1
        };
        #[expect(clippy::cast_precision_loss, reason = "a bar's fill")]
        let frac = if safe_done + safe_left == 0 {
            if done > 0 { 1.0 } else { 0.0 }
        } else {
            safe_done as f32 / (safe_done + safe_left) as f32
        };
        (stars, safe_left, frac)
    }

    /// Take items out of the bag.
    fn take_out(&self, ids: &[String]) {
        {
            let mut sel = self.sel.borrow_mut();
            let mut ok = self.review_ok.borrow_mut();
            for id in ids {
                sel.untick(id);
                ok.remove(id.as_str());
            }
        }
        self.refresh();
    }

    /// Free space on the drive the home folder is on.
    fn home_free(&self) -> u64 {
        let home = &self.opts.ctx.layout.home;
        let drives = self.drives.borrow();
        let live = || drives.iter().filter(|d| d.total_bytes > 0);
        live()
            .filter(|d| home.starts_with(&d.mount))
            .max_by_key(|d| d.mount.components().count())
            .or_else(|| live().next())
            .map_or(0, |d| d.free_bytes)
    }

    /// After a clean: what it freed, the stars and XP it earned, and the level it reached.
    fn show_results(&self, freed: u64, count: u64) {
        const GB: u64 = 1_000_000_000;
        if freed == 0 && count == 0 {
            return;
        }
        let ui = self.ui.global::<Ui>();
        let lifetime = self.lifetime.get();
        let (xp0, xp1) =
            (levels::xp_of(lifetime), levels::xp_of(lifetime + freed).max(levels::xp_of(lifetime) + 1));
        let (before, after) = (levels::Level::at(xp0), levels::Level::at(xp1));
        let left = self.sel.borrow().summary(self.opts.ctx.now).0;
        let stars = if freed >= 50 * GB || left == 0 {
            3
        } else if freed >= 10 * GB {
            2
        } else {
            1
        };
        ui.set_results_amount(format::bytes(freed).into());
        ui.set_results_stars(stars);
        ui.set_results_count(format::count(count).into());
        ui.set_results_count_label(trn!("thing cleaned", "things cleaned", count).into());
        ui.set_results_xp(tr!("+{}", xp1 - xp0).into());
        ui.set_results_free(format::bytes(self.home_free() + freed).into());
        ui.set_results_level(i32::try_from(after.level).unwrap_or(1));
        ui.set_results_rank(after.rank().into());
        ui.set_results_progress(after.progress().into());
        ui.set_results_fraction(after.fraction());
        ui.set_results_up(after.level > before.level);
        ui.set_results_open(true);
    }

    /// While scanning: what can go so far, and each mission found.
    fn show_finds(&self, views: &[AreaView], freeable: u64) {
        let ui = self.ui.global::<Ui>();
        let drops: Vec<GoalCardView> =
            views.iter().flat_map(|v| v.cards.iter()).filter(|c| !c.empty && !c.loading).collect();
        ui.set_found_total(if freeable > 0 { format::bytes(freeable) } else { String::new() }.into());
        // A blip for each mission that turns up while scanning.
        let before = self.found_count.replace(drops.len());
        if ui.get_searching() && drops.len() > before {
            self.play(Sfx::Mission);
        }
        ui.set_drops(ModelRc::new(VecModel::from(drops)));
    }

    /// Missions' run track and reward: what the run has done, and what the safe picks earn.
    fn show_run(&self, sel: &Selection, recommended: u64) {
        let ui = self.ui.global::<Ui>();
        let searched = self.searched.get();
        let freed = self.freed_run.get();
        let steps = [
            searched,
            searched && (!sel.ticked().is_empty() || freed > 0),
            freed > 0,
            searched && freed > 0 && recommended == 0,
        ];
        ui.set_run_done(i32::try_from(steps.iter().take_while(|d| **d).count()).unwrap_or(0));
        ui.set_freed_run(if freed > 0 { format::bytes(freed) } else { String::new() }.into());
        let n = sel.recommended(self.opts.ctx.now).len() as u64;
        ui.set_safe_count(trn!("{n} thing", "{n} things", n).into());
        let xp = levels::xp_of(self.lifetime.get());
        // Anything safe to free earns at least 1 XP.
        let gain = if recommended > 0 { levels::xp_of(recommended).max(1) } else { 0 };
        let (now, after) = (levels::Level::at(xp), levels::Level::at(xp + gain));
        ui.set_reward_xp(tr!("+{} XP", gain).into());
        ui.set_reward_level(
            if after.level > now.level {
                tr!("Level {} → {} · {}", now.level, after.level, after.rank())
            } else {
                tr!("Level {} · {}", now.level, now.rank())
            }
            .into(),
        );
        ui.set_reward_badge(i32::try_from(after.level).unwrap_or(1));
        ui.set_reward_after(after.fraction());
        ui.set_reward_up(after.level > now.level);
        ui.set_next_rank(
            if now.span == 0 {
                tr!("Top rank")
            } else {
                let left = now.span - now.into;
                tr!("{} XP to {}", left, levels::Level::at(xp + left).rank())
            }
            .into(),
        );
    }

    /// The level in the top bar, from the lifetime total.
    fn show_level(&self, lifetime: u64) {
        self.lifetime.set(lifetime);
        let ui = self.ui.global::<Ui>();
        let level = levels::Level::at(levels::xp_of(lifetime));
        ui.set_level(i32::try_from(level.level).unwrap_or(1));
        ui.set_rank(level.rank().into());
        ui.set_xp_text(level.progress().into());
        ui.set_xp_fraction(level.fraction());
        ui.set_freed_total(format::bytes(lifetime).into());
    }

    fn apply_look(&self) {
        let prefs = self.prefs.borrow();
        let mode = match prefs.theme {
            ThemeChoice::System => ThemeMode::System,
            ThemeChoice::Light => ThemeMode::Light,
            ThemeChoice::Dark => ThemeMode::Dark,
        };
        self.ui.global::<Theme>().set_mode(mode);
        let code = i18n::resolve(prefs.language.as_deref());
        i18n::activate(code);
        if self.ui.window().is_visible() {
            i18n::activate_markup(code);
        }
    }

    /// Confetti and rays over the results, for a few seconds (none when the system asks for
    /// less motion).
    fn celebrate(self: &Rc<Self>) {
        if self.ui.global::<Theme>().get_reduce_motion() {
            return;
        }
        let window = self.ui.window();
        let scale = window.scale_factor();
        let size = window.size().to_logical(scale);
        // The rays sit behind the results' stars, near the top of the centred panel.
        let rays = (size.width / 2.0, (size.height / 2.0 - 190.0).max(80.0));
        *self.fx.borrow_mut() = Some((fx::Burst::new(size.width, size.height, Some(rays)), Instant::now()));
        let me = Rc::downgrade(self);
        self.fx_timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
            if let Some(c) = me.upgrade() {
                c.fx_frame();
            }
        });
        self.fx_frame();
    }

    /// One frame of the effects.
    fn fx_frame(&self) {
        let ui = self.ui.global::<Ui>();
        let pieces = {
            let fx = self.fx.borrow();
            let Some((burst, start)) = fx.as_ref() else { return };
            let t = start.elapsed().as_secs_f32();
            if burst.done(t) || !ui.get_results_open() { None } else { Some(burst.pieces(t)) }
        };
        let Some(pieces) = pieces else {
            self.stop_fx();
            return;
        };
        let (rays, confetti): (Vec<fx::Piece>, Vec<fx::Piece>) =
            pieces.into_iter().partition(|p| p.kind == fx::Kind::Rays);
        let mut gpu = self.fx_gpu.borrow_mut();
        if gpu.is_none() {
            *gpu = gpu::shared().map(|(device, queue)| {
                (fx::Gpu::new(device.clone(), queue.clone()), fx::Gpu::new(device, queue))
            });
        }
        if let Some((ray_gpu, confetti_gpu)) = gpu.as_mut() {
            let window = self.ui.window();
            let px = window.size();
            let scale = window.scale_factor();
            // Textures stop at 8192 px here; a window that big gets none.
            if px.width == 0 || px.height == 0 || px.width > 8192 || px.height > 8192 {
                return;
            }
            let image = |t| slint::Image::try_from(t).unwrap_or_default();
            ui.set_fx_rays(image(ray_gpu.draw(&rays, px.width, px.height, scale)));
            ui.set_fx_confetti(image(confetti_gpu.draw(&confetti, px.width, px.height, scale)));
        } else {
            let views: Vec<FxPiece> = confetti
                .iter()
                .map(|p| FxPiece {
                    x: p.x,
                    y: p.y,
                    w: p.w,
                    h: p.h,
                    angle: fx::degrees(p.turn),
                    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "0..255")]
                    color: slint::Color::from_argb_u8(
                        (p.alpha.clamp(0.0, 1.0) * 255.0) as u8,
                        (p.color[0] * 255.0) as u8,
                        (p.color[1] * 255.0) as u8,
                        (p.color[2] * 255.0) as u8,
                    ),
                    dot: p.kind == fx::Kind::Dot,
                })
                .collect();
            ui.set_fx_pieces(ModelRc::new(VecModel::from(views)));
        }
    }

    /// Clear the effects and stop drawing them.
    fn stop_fx(&self) {
        self.fx_timer.stop();
        *self.fx.borrow_mut() = None;
        let ui = self.ui.global::<Ui>();
        ui.set_fx_rays(slint::Image::default());
        ui.set_fx_confetti(slint::Image::default());
        ui.set_fx_pieces(ModelRc::new(VecModel::from(Vec::<FxPiece>::new())));
    }

    /// The user's sound choice, to the player and to Settings.
    fn apply_sound(&self) {
        let prefs = self.prefs.borrow();
        self.sound.borrow_mut().set(prefs.sound, prefs.volume);
        let ui = self.ui.global::<Ui>();
        ui.set_sound_on(prefs.sound);
        ui.set_volume_options(strings(vec![tr!("Quiet"), tr!("Medium"), tr!("Loud")]));
        ui.set_volume_index(i32::try_from(prefs.volume).unwrap_or(1));
    }

    fn play(&self, sfx: Sfx) {
        self.sound.borrow().play(sfx);
    }

    /// Play `sfx` in `ms` milliseconds (now for 0).
    fn play_at(self: &Rc<Self>, ms: u64, sfx: Sfx) {
        if ms == 0 {
            self.play(sfx);
            return;
        }
        let me = Rc::downgrade(self);
        slint::Timer::single_shot(Duration::from_millis(ms), move || {
            if let Some(c) = me.upgrade() {
                c.play(sfx);
            }
        });
    }

    /// The results' sounds: a star at a time, then the win (or the level-up), then a trophy.
    fn play_results(self: &Rc<Self>, stars: i32, up: bool, trophy: bool) {
        let at = |ms: u64, sfx: Sfx| {
            let me = Rc::downgrade(self);
            slint::Timer::single_shot(Duration::from_millis(ms), move || {
                if let Some(c) = me.upgrade() {
                    c.play(sfx);
                }
            });
        };
        for i in 0..u32::try_from(stars).unwrap_or(0) {
            at(220 + u64::from(i) * 280, Sfx::Star(i));
        }
        at(1250, if up { Sfx::Level } else { Sfx::Win });
        if trophy {
            at(2000, Sfx::Trophy);
        }
    }

    fn save_prefs(&self) {
        self.prefs.borrow().save(self.opts.prefs_path.as_deref());
    }

    /// Write the reminder switches where the scheduled check reads them.
    fn save_watch(&self) -> Result<(), String> {
        let Some(dir) = self.opts.prefs_path.as_deref().and_then(Path::parent) else { return Ok(()) };
        self.watch.borrow().save(dir).map_err(|e| tr!("Couldn't save the reminder settings: {}", e))
    }

    /// Save the switches, then register or remove the scheduled check on a helper thread.
    fn apply_watch(&self) {
        if let Err(e) = self.save_watch() {
            self.toast(&e);
        }
        let any = self.watch.borrow().any();
        *self.watch_status.borrow_mut() = if any { tr!("Setting up…") } else { String::new() };
        self.refresh_settings();
        let opts = (Arc::clone(&self.opts.ctx), self.opts.self_command.clone(), self.opts.flatpak);
        thread::spawn(move || {
            let (ctx, self_command, flatpak) = opts;
            post(Event::Scheduled(schedule_with(&ctx, self_command.as_ref(), flatpak, any)));
        });
    }

    // ── Amazynk's other apps ──

    fn got_family(&self, f: Family) {
        *self.family.borrow_mut() = f;
        self.refresh();
    }

    /// Whether `app` may be suggested: suggestions on, and not said no to.
    fn offer(&self, app: FamilyApp) -> bool {
        let p = self.prefs.borrow();
        p.suggest_apps && !p.dismissed_apps.iter().any(|d| d == app.id())
    }

    /// The app a file opens in, and its row button's words ("Watch in Specular: film.mkv"),
    /// when one fits and may be suggested.
    fn file_app(&self, f: &Finding) -> Option<(String, String)> {
        if f.kind != FindingKind::File {
            return None;
        }
        let (app, verb) = family::for_file(&f.path, f.file_type)?;
        if !self.offer(app) {
            return None;
        }
        let button = family::button(app, verb, self.family.borrow().has(app));
        Some((app.id().to_string(), tr!("{}: {}", button, views::item_name(f))))
    }

    /// A suggestion over a list, or none when `app` may not be suggested.
    fn hint(
        &self,
        app: FamilyApp,
        title: String,
        text: String,
        verb: Verb,
        target: Option<&Path>,
    ) -> AppHint {
        if !self.offer(app) {
            return AppHint::default();
        }
        AppHint {
            app: app.id().into(),
            title: title.into(),
            text: text.into(),
            button: family::button(app, verb, self.family.borrow().has(app)).into(),
            target: target.map_or_else(String::new, |p| p.display().to_string()).into(),
        }
    }

    /// No more suggestions of `id`.
    fn dismiss_app(&self, id: &str) {
        {
            let mut p = self.prefs.borrow_mut();
            if !p.dismissed_apps.iter().any(|d| d == id) {
                p.dismissed_apps.push(id.to_string());
            }
        }
        self.save_prefs();
        let name = FamilyApp::from_id(id).map_or("", FamilyApp::name);
        self.toast(&tr!("Spacebooster won't suggest {} again. Settings can bring suggestions back.", name));
        self.refresh();
    }

    /// Open `app` (on `path`, when given), or where to get it when it isn't installed.
    fn launch_app(&self, app: FamilyApp, path: Option<PathBuf>) {
        let fam = self.family.borrow().clone();
        let ctx = Arc::clone(&self.opts.ctx);
        thread::spawn(move || {
            let r = match fam.install(app) {
                Some(install) => ctx
                    .runner
                    .launch(&install.open(path.as_deref()))
                    .map(|()| match &path {
                        Some(p) => tr!("Opened {} in {}.", folder_name(p), app.name()),
                        None => tr!("Opened {}.", app.name()),
                    })
                    .map_err(|e| tr!("Couldn't open {}: {}", app.name(), e)),
                None => ctx
                    .runner
                    .launch(&fam.get_command(app, ctx.layout.os))
                    .map(|()| tr!("Opened where to get {}.", app.name()))
                    .map_err(|e| tr!("Couldn't get {}: {}", app.name(), e)),
            };
            post(Event::Launched(r));
        });
    }

    /// A goal's suggestion: Specular to look through photos, screenshots and music before
    /// they go; Zynk to keep big videos, files and phone backups on another device.
    /// Downloads: Pagebara when there are PDFs in it, Zynk otherwise (`pdfs`: how many).
    fn goal_hint(&self, goal: &str, pdfs: usize) -> AppHint {
        match goal {
            "downloads" if pdfs > 0 => self.hint(
                FamilyApp::Pagebara,
                trn!("A PDF in your downloads", "{n} PDFs in your downloads", pdfs as u64),
                tr!("Read, sign or fill them in with Pagebara before you clean."),
                Verb::Open,
                None,
            ),
            "downloads" => self.hint(
                FamilyApp::Zynk,
                tr!("Files from your other devices"),
                tr!("Zynk sends files between your phone and computers directly, so they don't pile up here."),
                Verb::Open,
                None,
            ),
            "photos" | "screenshots" | "music" => self.hint(
                FamilyApp::Specular,
                tr!("Look before you let go"),
                tr!("Specular shows photos, video and music fast, so you can keep the best and clean the rest."),
                Verb::Open,
                None,
            ),
            "video" | "large" | "backups" => self.hint(
                FamilyApp::Zynk,
                tr!("Keep a copy on another device"),
                tr!("Zynk sends big files to your phone or another computer at full size. Then free the space here."),
                Verb::Open,
                None,
            ),
            _ => AppHint::default(),
        }
    }

    /// The Amazynk page and the suggestions that aren't tied to one list.
    fn refresh_family(&self) {
        const BIG: u64 = 1_000_000_000;
        let ui = self.ui.global::<Ui>();
        ui.set_suggest_apps(self.prefs.borrow().suggest_apps);
        let fam = self.family.borrow().clone();
        let mut cards = vec![AppCard {
            id: "spacebooster".into(),
            name: "Spacebooster".into(),
            blurb: tr!("Finds what's filling your disk and frees space safely, with undo.").into(),
            installed: true,
            current: true,
            button: SharedString::new(),
        }];
        cards.extend(family::APPS.into_iter().map(|a| AppCard {
            id: a.id().into(),
            name: a.name().into(),
            blurb: a.blurb().into(),
            installed: fam.has(a),
            current: false,
            button: family::button(a, Verb::Open, fam.has(a)).into(),
        }));
        sync(&self.models.family, cards);
        // Deleting for good: a copy elsewhere first?
        // Deleting for good: put it back and open Zynk to send a copy first (one button).
        let armed = self.purge_armed.borrow().clone();
        let mut purge = self.hint(
            FamilyApp::Zynk,
            tr!("Keep a copy first"),
            tr!("Put it back, then send a copy with Zynk."),
            Verb::Open,
            None,
        );
        if !purge.app.is_empty() && fam.has(FamilyApp::Zynk) && !armed.is_empty() {
            purge.button = tr!("Restore & open Zynk").into();
            purge.target = format!("{RESTORE_THEN}{armed}").into();
        }
        ui.set_purge_hint(purge);
        // Big personal files in the bag (not caches): Zynk can keep a copy elsewhere.
        let personal: u64 = self.sel.borrow().ticked().iter().filter(|f| f.personal).map(|f| f.size).sum();
        ui.set_bag_hint(if personal >= BIG {
            self.hint(
                FamilyApp::Zynk,
                tr!("{} of your own files in the bag", format::bytes(personal)),
                tr!("Zynk can send a copy to your phone or another computer before they go."),
                Verb::Open,
                None,
            )
        } else {
            AppHint::default()
        });
        ui.set_large_hint(if self.models.large.row_count() > 0 {
            self.hint(
                FamilyApp::Zynk,
                tr!("Keep big files without keeping them here"),
                tr!("Zynk sends them to your phone or another computer at full size. Then free the space here."),
                Verb::Open,
                None,
            )
        } else {
            AppHint::default()
        });
    }

    // ── Specular ──

    fn open_specular(&self) {
        let Some(app) = self.handoff.borrow().specular.clone() else { return };
        let Some(folder) = self.photo_folders.borrow().get(self.photo_folder.get()).cloned() else { return };
        let runner = Arc::clone(&self.opts.ctx.runner);
        thread::spawn(move || {
            let name = folder_name(&folder);
            let r = runner
                .launch(&app.open_folder(&folder))
                .map(|()| tr!("Opened {} in Specular. Choose Similar shots in the View menu.", name))
                .map_err(|e| tr!("Couldn't open Specular: {}", e));
            post(Event::Launched(r));
        });
    }

    fn get_specular(&self) {
        let handoff = self.handoff.borrow().clone();
        let ctx = Arc::clone(&self.opts.ctx);
        thread::spawn(move || {
            let r = ctx
                .runner
                .launch(&handoff.get_command(ctx.layout.os))
                .map(|()| tr!("Opened Specular's website in your browser."))
                .map_err(|e| tr!("Couldn't get Specular: {}", e));
            post(Event::Launched(r));
        });
    }

    fn toast(&self, text: &str) {
        self.toast_with(text, "");
    }

    /// A toast with a button that opens Review (`action` is its text; none when empty).
    fn toast_with(&self, text: &str, action: &str) {
        let ui = self.ui.global::<Ui>();
        ui.set_toast(text.into());
        ui.set_toast_action(action.into());
        let weak = self.ui.as_weak();
        self.toast_timer.start(slint::TimerMode::SingleShot, Duration::from_secs(5), move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<Ui>().set_toast(SharedString::new());
            }
        });
    }

    // ── Searching ──

    fn developer_on(&self) -> bool {
        self.prefs.borrow().developer.unwrap_or_else(|| !self.tools.borrow().is_empty())
    }

    fn find(self: &Rc<Self>) {
        self.find_in(false);
    }

    /// Coding was just turned on: look through the developer sections (which a search only
    /// covers while it's on) and add them to the board, unless they're on it already. Only
    /// after a search (the welcome's choices go into its first one); during one, it looks
    /// again once that's done.
    fn find_developer(self: &Rc<Self>) {
        let dev = |s: Section| {
            matches!(
                s,
                Section::Developer
                    | Section::Simulators
                    | Section::Builds
                    | Section::Packages
                    | Section::Toolchains
            )
        };
        if !self.developer_on() || self.sel.borrow().groups().iter().any(|g| dev(g.section)) {
            return;
        }
        if let Some(s) = self.search.borrow_mut().as_mut() {
            s.again = true;
            return;
        }
        if self.searched.get() {
            self.find_in(true);
        }
    }

    /// A search: of everything (the board starts over), or `developer_only`, added to it.
    fn find_in(self: &Rc<Self>, developer_only: bool) {
        // A scan already running carries on; once it's done, a new one replaces the slow
        // walks still looking (their groups are for a board that starts over).
        if let Some(s) = self.search.borrow_mut().take_if(|s| s.quick_done) {
            s.cancel.store(true, Ordering::Relaxed);
        }
        if self.search.borrow().is_some() {
            return;
        }
        if !developer_only {
            self.sel.borrow_mut().clear();
        }
        self.ui.global::<Ui>().set_undo_visible(false);
        let mut opts = self.opts.find.clone();
        let prefs = self.prefs.borrow().clone();
        let mut sections: Vec<Section> = if developer_only {
            Vec::new()
        } else {
            prefs::SECTIONS.iter().copied().filter(|s| prefs.includes(*s)).collect()
        };
        if self.developer_on() {
            sections.push(Section::Simulators);
            sections.push(Section::Builds);
            opts.developer = true;
            if self.opts.developer_source.is_some() {
                sections.push(Section::Developer);
                sections.push(Section::Packages);
                sections.push(Section::Toolchains);
                opts.developer_source.clone_from(&self.opts.developer_source);
            }
        }
        opts.sections = Some(sections);
        let id = self.searches.get() + 1;
        self.searches.set(id);
        let stream = spawn(Arc::clone(&self.opts.ctx), opts);
        *self.search.borrow_mut() = Some(Search {
            id,
            cancel: stream.cancel_handle(),
            detectors: 0,
            done: 0,
            started: Instant::now(),
            running: Vec::new(),
            bar: scan_bar::Bar::default(),
            pops: 0,
            again: false,
            quick_done: false,
        });
        // The bar moves on its own while the scan runs (and the timer stops with it).
        let me = Rc::downgrade(self);
        self.scan_timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
            if let Some(c) = me.upgrade() {
                c.show_scan();
            }
        });
        thread::spawn(move || {
            for event in stream {
                post(Event::Find { search: id, event });
            }
        });
        self.refresh();
    }

    /// The scan's loading bar: time-driven so it never looks stuck (see [`scan_bar`]).
    fn show_scan(&self) {
        let mut search = self.search.borrow_mut();
        let Some(s) = search.as_mut().filter(|s| !s.quick_done) else {
            self.scan_timer.stop();
            return;
        };
        #[expect(clippy::cast_precision_loss, reason = "a progress fraction")]
        let real = if s.detectors == 0 { 0.0 } else { s.done as f32 / s.detectors as f32 };
        let fraction = s.bar.tick(s.started.elapsed().as_secs_f32(), real);
        // A pop each time the bar passes a step: quick at first, slower as it slows.
        let step = scan_bar::pops(fraction);
        let pop = step > s.pops;
        s.pops = step;
        let ui = self.ui.global::<Ui>();
        // Nothing counted yet: the page says it's getting ready.
        let text = if s.detectors == 0 { String::new() } else { scan_bar::line(&s.running) };
        ui.set_progress(text.into());
        ui.set_progress_fraction(fraction);
        drop(search);
        if pop {
            self.play(Sfx::Found(step));
        }
    }

    fn cancel_search(&self) {
        if let Some(s) = &*self.search.borrow() {
            s.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Stop: ask the detectors to stop and end the search here at once, keeping what it found.
    /// Some detectors (a long walk of large files) only notice the stop between folders, so
    /// waiting for them left Stop looking dead; what they send after is for a search that's
    /// gone, and is dropped.
    fn stop_search(&self) {
        self.cancel_search();
        if self.search.borrow_mut().take().is_none() {
            return;
        }
        self.scan_timer.stop();
        self.searched.set(true);
        self.found_count.set(0);
        self.refresh();
    }

    /// The scan is done: the bar fills and goes, and the board is the result. The slow walks
    /// may still be adding to it.
    fn scan_done(&self, summary: &FindSummary) {
        self.scan_timer.stop();
        self.ui.global::<Ui>().set_progress_fraction(1.0);
        self.searched.set(true);
        self.found_count.set(0);
        self.play(Sfx::Scanned);
        if !summary.drives.is_empty() {
            self.drives.borrow_mut().clone_from(&summary.drives);
        }
        self.sel.borrow_mut().elevated = summary.elevated;
    }

    /// The scan is running (the bar is up).
    fn scanning(&self) -> bool {
        self.search.borrow().as_ref().is_some_and(|s| !s.quick_done)
    }

    /// The scan is done and large files and duplicates are still being looked for.
    fn files_looking(&self) -> bool {
        self.search.borrow().as_ref().is_some_and(|s| s.quick_done && !s.running.is_empty())
    }

    /// Whether `goal`'s search is still running: the scan, or the slow walk after it.
    fn measuring(&self, goal: &Goal) -> bool {
        self.scanning() || (self.files_looking() && goal.sections.iter().any(|s| Detector::slow_section(*s)))
    }

    fn found(self: &Rc<Self>, search: u64, event: FindEvent) {
        let current = self.search.borrow().as_ref().is_some_and(|s| s.id == search);
        if !current {
            return;
        }
        // The scan's end shows at once; findings on the way are redrawn together.
        let settled = matches!(event, FindEvent::QuickDone { .. } | FindEvent::Finished { .. });
        match event {
            FindEvent::Started { detectors } => {
                if let Some(s) = self.search.borrow_mut().as_mut() {
                    s.detectors = detectors.len();
                    s.running = detectors;
                }
            }
            FindEvent::Group { group } => {
                let section = group.section;
                let mut sel = self.sel.borrow_mut();
                // Large files open by default (once: the group arrives again as it grows).
                if section == Section::Large && sel.group(&group.id).is_none() && !sel.is_expanded(&group.id)
                {
                    sel.toggle_expanded(&group.id);
                }
                sel.add(group);
            }
            FindEvent::DetectorDone { detector, .. } => {
                if let Some(s) = self.search.borrow_mut().as_mut() {
                    s.done += 1;
                    s.running.retain(|d| *d != detector);
                }
            }
            FindEvent::QuickDone { summary, slow } => {
                if let Some(s) = self.search.borrow_mut().as_mut() {
                    s.quick_done = true;
                    s.running.clone_from(&slow);
                }
                // What the large files and duplicates pages say while their walk runs on.
                self.ui.global::<Ui>().set_progress(scan_bar::line(&slow).into());
                self.scan_done(&summary);
            }
            FindEvent::Finished { summary } => {
                let search = self.search.borrow_mut().take();
                let again = search.as_ref().is_some_and(|s| s.again);
                if !search.is_some_and(|s| s.quick_done) {
                    self.scan_done(&summary);
                }
                if !summary.drives.is_empty() {
                    *self.drives.borrow_mut() = summary.drives;
                }
                // The first time, home is measured for the map now, so it's ready when opened.
                let home = self.opts.ctx.layout.home.clone();
                let measured = self.map_store.borrow().get(&home).is_some_and(Node::is_known);
                if !measured && self.measuring.borrow().is_empty() && self.map_store_path.is_some() {
                    self.walk(home, true);
                }
                if again {
                    let me = Rc::downgrade(self);
                    slint::Timer::single_shot(Duration::from_millis(0), move || {
                        if let Some(c) = me.upgrade() {
                            c.find();
                        }
                    });
                }
            }
        }
        if settled {
            self.refresh();
        } else {
            self.refresh_soon();
        }
    }

    /// Redraw once a moment from now, however many findings come in meanwhile.
    fn refresh_soon(self: &Rc<Self>) {
        if self.refresh_due.replace(true) {
            return;
        }
        let me = Rc::downgrade(self);
        slint::Timer::single_shot(REFRESH_EVERY, move || {
            if let Some(c) = me.upgrade()
                && c.refresh_due.replace(false)
            {
                c.refresh();
            }
        });
    }

    // ── Goals ──

    /// The areas Home shows: those found here and those the user said they use, with
    /// Developer following the developer switch.
    fn shown_areas(&self) -> Vec<Area> {
        let mut areas = self.areas.borrow().clone();
        for a in &self.prefs.borrow().uses {
            if !areas.contains(a) {
                areas.push(*a);
            }
        }
        let developer = self.developer_on();
        areas.retain(|a| *a != Area::Developer || developer);
        if developer && !areas.contains(&Area::Developer) {
            areas.push(Area::Developer);
        }
        areas
    }

    /// Whether Settings lets the search look for `goal`.
    fn goal_wanted(&self, goal: &Goal) -> bool {
        let prefs = self.prefs.borrow();
        goal.sections.iter().any(|s| {
            matches!(
                s,
                Section::Developer
                    | Section::Simulators
                    | Section::Builds
                    | Section::Packages
                    | Section::Toolchains
            ) || prefs.includes(*s)
        })
    }

    /// The goal whose screen is on show: the goal screen's, or the page a goal opens.
    fn current_goal(&self) -> Option<&'static str> {
        match self.ui.global::<Ui>().get_page() {
            Page::Goal => self.goal.get().map(|g| g.id),
            page => SIDE_PAGES.iter().find(|(_, p)| *p == page).map(|(id, _)| *id),
        }
    }

    /// The area of the screen on show: the area page's, or the current goal's.
    fn current_area(&self) -> Option<Area> {
        if self.ui.global::<Ui>().get_page() == Page::Area {
            return self.area_page.get();
        }
        self.current_goal().and_then(goals::goal).map(|g| g.area)
    }

    /// The sidebar area that's open: the one the user picked, else the current screen's.
    fn open_area(&self) -> Option<Area> {
        if self.side_touched.get() { self.side_open.get() } else { self.current_area() }
    }

    /// An area clicked in the sidebar: its page opens, with its goals under it. Clicking it
    /// again while its page is on show folds its goals away.
    fn toggle_area(self: &Rc<Self>, id: &str) {
        let Some(area) = Area::from_id(id) else { return };
        let on_its_page =
            self.ui.global::<Ui>().get_page() == Page::Area && self.area_page.get() == Some(area);
        if on_its_page && self.open_area() == Some(area) {
            self.side_open.set(None);
            self.side_touched.set(true);
            self.refresh_nav();
            return;
        }
        self.area_page.set(Some(area));
        self.side_touched.set(false);
        self.go(Page::Area);
        if !self.searched.get() && self.search.borrow().is_none() {
            self.find();
        }
    }

    /// A goal picked in the sidebar: Duplicates, Large files and Apps have pages of their own;
    /// every other goal opens the goal screen.
    fn open_side_goal(self: &Rc<Self>, id: &str) {
        self.open_goal(id);
    }

    /// Open a goal, from the sidebar, a Home card or `app --goal`: Duplicates, Large files and
    /// Apps have pages of their own; every other goal opens the goal screen.
    fn open_goal(self: &Rc<Self>, id: &str) {
        self.side_touched.set(false);
        if let Some((_, page)) = SIDE_PAGES.iter().find(|(g, _)| *g == id) {
            self.go(*page);
            if !self.searched.get() && self.search.borrow().is_none() {
                self.find();
            }
            return;
        }
        let Some(goal) = goals::goal(id) else { return };
        self.goal.set(Some(goal));
        self.goal_days.set(goal.default_unused_days);
        self.goal_expanded.borrow_mut().clear();
        self.goal_sort.set(goal_views::Sort::default());
        self.go(Page::Goal);
        if !self.searched.get() && self.search.borrow().is_none() {
            self.find();
        }
    }

    fn pick_goal_filter(self: &Rc<Self>, i: i32) {
        if self.goal.get().is_none() {
            return;
        }
        let Some(days) = usize::try_from(i).ok().and_then(|i| goal_views::FILTER_DAYS.get(i)) else { return };
        self.goal_days.set(*days);
        self.refresh();
    }

    fn refresh_goal(&self) {
        let Some(goal) = self.goal.get() else { return };
        let ui = self.ui.global::<Ui>();
        let sel = self.sel.borrow();
        let days = self.goal_days.get();
        let now = self.opts.ctx.now;
        let totals = goals::totals(goal, sel.groups(), days, now);
        let measuring = self.measuring(goal);
        ui.set_goal_area_id(goal.area.as_str().into());
        ui.set_goal_area_title(i18n::render(&goal.area.title()).into());
        ui.set_goal_title(i18n::render(&goal.title()).into());
        ui.set_goal_description(i18n::render(&goal.description()).into());
        ui.set_goal_icon(views::icon_name(goal.icon).into());
        ui.set_goal_tone(views::area_tone(goal.area));
        ui.set_goal_total(format::bytes(totals.total_bytes).into());
        // "Not used in 6 mo"; nothing for View all, where it would be the total again.
        ui.set_goal_stale(format::bytes(totals.stale_bytes).into());
        ui.set_goal_stale_label(
            if days == 0 { String::new() } else { tr!("Not used in {} mo", days.div_ceil(30)) }.into(),
        );
        ui.set_goal_loading(measuring && totals.is_empty());
        ui.set_goal_filters(strings(goal_views::filter_labels()));
        #[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap, reason = "five choices")]
        ui.set_goal_filter(goal_views::filter_index(days) as i32);
        let home = self.opts.ctx.layout.home.clone();
        let expanded = self.goal_expanded.borrow();
        let sort = self.goal_sort.get();
        ui.set_goal_sort(sort.key.index());
        ui.set_goal_sort_flipped(sort.flipped);
        let app = |f: &Finding| self.file_app(f);
        let rows = goal_views::groups(&sel, goal, &home, &|id| expanded.contains(id), sort, days, now, &app);
        let pdfs = sel
            .groups()
            .iter()
            .filter(|g| goal.owns_group(g))
            .flat_map(|g| &g.items)
            .filter(|f| f.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")))
            .count();
        ui.set_goal_hint(self.goal_hint(goal.id, pdfs));
        ui.set_goal_actions(rows.iter().any(|g| g.actions));
        sync(&self.models.goal_groups, rows);
        let hidden = goal_views::hidden(&sel, goal, days, now);
        ui.set_goal_empty_text(
            if hidden > 0 {
                trn!(
                    "Nothing has gone unused this long. {n} more item under View all.",
                    "Nothing has gone unused this long. {n} more items under View all.",
                    hidden
                )
            } else {
                tr!("Nothing found here.")
            }
            .into(),
        );
        let ticked = sel.ticked_in(goal);
        let bytes: u64 = ticked.iter().map(|f| f.size).sum();
        // "—" until something is picked, as for any figure with nothing in it.
        ui.set_goal_selected(if ticked.is_empty() { "—".to_string() } else { format::bytes(bytes) }.into());
        ui.set_goal_selection(
            if ticked.is_empty() {
                tr!("Nothing selected here")
            } else {
                trn!(
                    "{n} selected here · {}",
                    "{n} selected here · {}",
                    ticked.len() as u64,
                    format::bytes(bytes)
                )
            }
            .into(),
        );
        ui.set_goal_can_clear(!ticked.is_empty());
        #[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation, reason = "a bar's fill")]
        let in_bag = if totals.total_bytes == 0 {
            0.0
        } else {
            (bytes as f64 / totals.total_bytes as f64).min(1.0) as f32
        };
        ui.set_goal_bag_fraction(in_bag);
        let rec: Vec<&Finding> =
            sel.recommended_in(goal, now).into_iter().filter(|f| !sel.is_ticked(&f.id)).collect();
        let rec_bytes: u64 = rec.iter().map(|f| f.size).sum();
        ui.set_goal_recommend_text(
            if rec.is_empty() {
                tr!("Pick the safe ones")
            } else {
                tr!("Pick the safe ones · {}", format::bytes(rec_bytes))
            }
            .into(),
        );
        ui.set_goal_can_recommend(!rec.is_empty());
    }

    /// Tick what's recommended in `goal`, or in every goal (each by its own age, never the
    /// filter on screen), and say what that did.
    fn select_recommended(self: &Rc<Self>, pick: Pick) {
        let now = self.opts.ctx.now;
        let (ids, bytes, goals_touched) = {
            let sel = self.sel.borrow();
            let rec = match pick {
                Pick::Goal(g) => sel.recommended_in(g, now),
                Pick::Area(a) => goals::GOALS
                    .iter()
                    .filter(|g| g.area == a)
                    .flat_map(|g| sel.recommended_in(g, now))
                    .collect(),
                Pick::All => sel.recommended(now),
            };
            let new: Vec<&Finding> = rec.into_iter().filter(|f| !sel.is_ticked(&f.id)).collect();
            let touched: HashSet<&str> = new
                .iter()
                .filter_map(|f| {
                    sel.groups()
                        .iter()
                        .find(|g| g.items.iter().any(|i| i.id == f.id))
                        .and_then(goals::goal_of)
                })
                .map(|g| g.id)
                .collect();
            (
                new.iter().map(|f| f.id.clone()).collect::<Vec<_>>(),
                new.iter().map(|f| f.size).sum::<u64>(),
                touched.len() as u64,
            )
        };
        if ids.is_empty() {
            self.toast(&tr!("Everything recommended is already selected."));
            return;
        }
        self.sel.borrow_mut().tick_all(ids.iter().map(String::as_str));
        let n = ids.len() as u64;
        let text = if matches!(pick, Pick::Goal(_)) {
            trn!("Selected {n} item · {}", "Selected {n} items · {}", n, format::bytes(bytes))
        } else {
            tr!(
                "{} · {} from {}. Safe and unused for months.",
                trn!("Selected {n} item", "Selected {n} items", n),
                format::bytes(bytes),
                trn!("{n} section", "{n} sections", goals_touched)
            )
        };
        self.toast_with(&text, &tr!("Open your bag"));
        self.refresh();
    }

    // ── Cleaning ──

    /// Review's Clean: what can be put back, and the permanent items the user ticked one by
    /// one. Apps stay for their uninstaller.
    fn clean(self: &Rc<Self>) {
        let findings: Vec<Finding> = {
            let sel = self.sel.borrow();
            review::to_clean(&sel, &self.review_ok.borrow()).into_iter().cloned().collect()
        };
        if findings.is_empty() {
            return;
        }
        // Each permanent item was ticked on its own in Review: that's the confirm step.
        let confirm = findings.iter().any(|f| !f.action.is_undoable() || f.action.needs_elevation());
        self.run_clean(findings, confirm);
    }

    fn run_clean(self: &Rc<Self>, findings: Vec<Finding>, confirm: bool) {
        if self.cleaning.replace(true) {
            return;
        }
        self.play(Sfx::Whoosh);
        let names: Vec<(String, u64)> = findings.iter().map(|f| (views::item_name(f), f.size)).collect();
        self.start_run(clean_run::Run::new(&names));
        let ctx = Arc::clone(&self.opts.ctx);
        let prefs = self.prefs.borrow().clone();
        let exec = ExecOptions {
            removal: Removal::Quarantine,
            confirm_irreversible: confirm,
            dry_run: false,
            ttl: Duration::from_secs(u64::from(prefs.ttl_days) * 86_400),
            tag: None,
        };
        let reclaimable = self.sel.borrow().summary(self.opts.ctx.now);
        let home = ctx.layout.home.clone();
        thread::spawn(move || {
            let refs: Vec<&Finding> = findings.iter().collect();
            let report = execute_with(&ctx, &refs, &exec, &mut |n| post(Event::CleanProgress(n)))
                .map_err(|e| format!("{e:#}"));
            if let Ok(r) = &report
                && r.freed_bytes > 0
            {
                history::append(&history_entry(&home, &findings, r, reclaimable.0 + reclaimable.1));
            }
            if prefs.cap_gb > 0 {
                let _ = safety::safety_pass(&Config { quarantine_cap_gb: prefs.cap_gb, ..Config::load() });
            }
            post(Event::Cleaned { report, findings });
        });
        self.refresh();
    }

    /// The cleaning run: a tick at a time through what Clean takes (see [`clean_run`]).
    fn start_run(self: &Rc<Self>, run: clean_run::Run) {
        let ui = self.ui.global::<Ui>();
        ui.set_run_name(SharedString::new());
        ui.set_run_size(SharedString::new());
        ui.set_run_combo(SharedString::new());
        ui.set_run_freed(SharedString::new());
        ui.set_run_fraction(0.03);
        let paced = run.ticks() > 0 && !self.ui.global::<Theme>().get_reduce_motion();
        let pace = clean_run::Pace::new(&run);
        *self.run.borrow_mut() = Some(Cleaning { run, pace, started: Instant::now(), paced, done: None });
        if paced {
            let me = Rc::downgrade(self);
            // Often, so the bar can creep smoothly while a tick waits on the real clean.
            self.run_timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), move || {
                if let Some(c) = me.upgrade() {
                    c.run_tick();
                }
            });
        }
    }

    fn run_tick(self: &Rc<Self>) {
        let mut state = self.run.borrow_mut();
        let Some(c) = state.as_mut() else {
            self.run_timer.stop();
            return;
        };
        let k = c.pace.played();
        let step = c.pace.step(&c.run, c.started.elapsed());
        let ui = self.ui.global::<Ui>();
        let ticked = match step {
            clean_run::Step::Tick(t, fraction) => {
                ui.set_run_name(t.name.into());
                ui.set_run_size(tr!("+{}", format::bytes(t.size)).into());
                ui.set_run_combo(format!("×{}", t.combo).into());
                ui.set_run_freed(format::bytes(t.freed).into());
                ui.set_run_fraction(fraction);
                true
            }
            clean_run::Step::Bar(fraction) => {
                ui.set_run_fraction(fraction);
                false
            }
            clean_run::Step::Idle => false,
        };
        // Over once every tick has played and the real result is in; until then the timer keeps
        // the bar creeping.
        let over = c.pace.played() >= c.run.ticks();
        let done = if over { c.done.take() } else { None };
        if done.is_some() {
            self.run_timer.stop();
            *state = None;
        }
        drop(state);
        if ticked {
            self.play(Sfx::Tick(u32::try_from(k).unwrap_or(0)));
        }
        if let Some((report, findings)) = done {
            self.finish_run(report, findings);
        }
    }

    /// The clean has really done `n` things: the run may play that far. Without the paced run
    /// (less motion), the bar shows it straight away.
    fn clean_progress(self: &Rc<Self>, n: usize) {
        let mut state = self.run.borrow_mut();
        let Some(c) = state.as_mut() else { return };
        c.pace.done(n);
        if !c.paced {
            self.ui.global::<Ui>().set_run_fraction(c.run.fraction_done(n).min(clean_run::HOLD));
        }
    }

    /// Clean is done: show the results now, or once the run has played out.
    fn clean_done(self: &Rc<Self>, report: Result<ExecReport, String>, findings: Vec<Finding>) {
        let mut state = self.run.borrow_mut();
        if let Some(c) = state.as_mut()
            && c.paced
            && c.pace.played() < c.run.ticks()
            && report.is_ok()
        {
            c.pace.done(usize::MAX);
            c.done = Some((report, findings));
            return;
        }
        let paced = state.take().is_some_and(|c| c.paced);
        drop(state);
        self.run_timer.stop();
        if paced {
            self.finish_run(report, findings);
        } else {
            self.cleaned(report, &findings);
        }
    }

    /// A beat on the full bar, then the results.
    fn finish_run(self: &Rc<Self>, report: Result<ExecReport, String>, findings: Vec<Finding>) {
        self.ui.global::<Ui>().set_run_fraction(1.0);
        let me = Rc::downgrade(self);
        slint::Timer::single_shot(Duration::from_millis(380), move || {
            if let Some(c) = me.upgrade() {
                c.cleaned(report, &findings);
            }
        });
    }

    /// The freed amount on the results, counting up with a tick as it goes.
    fn count_results(self: &Rc<Self>, freed: u64) {
        const LENGTH: f32 = 1.1;
        if self.ui.global::<Theme>().get_reduce_motion() || freed == 0 {
            return;
        }
        let start = Instant::now();
        let me = Rc::downgrade(self);
        let show = move |c: &Self, p: f32| {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss,
                reason = "an amount on its way up"
            )]
            let now = (freed as f64 * f64::from(clean_run::count_up(p))) as u64;
            c.ui.global::<Ui>().set_results_amount(format::bytes(now.min(freed)).into());
        };
        show(self, 0.0);
        self.count_timer.start(slint::TimerMode::Repeated, Duration::from_millis(65), move || {
            let Some(c) = me.upgrade() else { return };
            let p = start.elapsed().as_secs_f32() / LENGTH;
            show(&c, p);
            if p >= 1.0 {
                c.count_timer.stop();
            } else {
                c.play(Sfx::Count);
            }
        });
    }

    fn cleaned(self: &Rc<Self>, report: Result<ExecReport, String>, findings: &[Finding]) {
        self.cleaning.set(false);
        let report = match report {
            Ok(r) => r,
            Err(e) => {
                self.toast(&tr!("Couldn't clean: {}", e));
                self.refresh();
                return;
            }
        };
        let done: HashSet<String> = report
            .outcomes
            .iter()
            .filter(|o| matches!(o.status, ExecStatus::Done { .. } | ExecStatus::Partial { .. }))
            .map(|o| o.finding_id.clone())
            .collect();
        let skipped: Vec<String> = report
            .outcomes
            .iter()
            .filter_map(|o| match &o.status {
                ExecStatus::Skipped { reason } => Some(i18n::render(reason)),
                ExecStatus::Failed { error } => Some(error.clone()),
                _ => None,
            })
            .collect();
        let mut events: Vec<&'static str> = Vec::new();
        {
            let sel = self.sel.borrow();
            let mut cleared = self.cleared_goals.borrow_mut();
            let mut areas = self.run_areas.borrow_mut();
            let mut saved = self.trophies.borrow_mut();
            for g in sel.groups() {
                let goal = goals::goal_of(g);
                for f in g.items.iter().filter(|f| done.contains(&f.id)) {
                    saved.biggest = saved.biggest.max(f.size);
                    events.push("first");
                    let Some(goal) = goal else { continue };
                    cleared.insert(goal.id);
                    let a = areas.entry(goal.area).or_default();
                    a.0 += f.size;
                    if selection::starts_ticked(f) {
                        a.1 += f.size;
                    }
                    if goal.id == "duplicates" {
                        events.push("twin");
                    }
                }
            }
        }
        self.freed_run.set(self.freed_run.get() + report.freed_bytes);
        let saved = self.sel.borrow().snapshot(&done);
        self.sel.borrow_mut().remove(&done);
        self.map_cleaned(&report, findings);
        let fresh = self.trophies_after_clean(&events, report.freed_bytes);
        self.show_results(report.freed_bytes, done.len() as u64);
        let ui = self.ui.global::<Ui>();
        ui.set_results_trophies(ModelRc::new(VecModel::from(self.trophy_views(&fresh))));
        if ui.get_results_open() {
            self.play_results(ui.get_results_stars(), ui.get_results_up(), !fresh.is_empty());
            self.count_results(report.freed_bytes);
            self.celebrate();
        } else {
            self.announce(&fresh);
        }
        // What left the bag by cleaning isn't "taken out".
        self.bag_count.set(self.sel.borrow().ticked().len());
        self.review_ok.borrow_mut().retain(|id| !done.contains(id));
        let moved_online = findings
            .iter()
            .filter(|f| done.contains(&f.id) && matches!(f.action, Action::MakeOnlineOnly { .. }))
            .count();
        let mut text = if report.quarantine_session.is_some() {
            tr!(
                "Moved {} to the Safety net. You can undo this for {} days.",
                format::bytes(report.freed_bytes),
                self.prefs.borrow().ttl_days
            )
        } else if moved_online > 0 {
            tr!("Freed {}: kept online only", format::bytes(report.freed_bytes))
        } else {
            tr!("Freed {}", format::bytes(report.freed_bytes))
        };
        if !skipped.is_empty() {
            text = tr!("{} {} skipped: {}", text, format::count(skipped.len() as u64), skipped[0]);
        }
        {
            let mut undo = self.undo.borrow_mut();
            undo.session.clone_from(&report.quarantine_session);
            undo.groups = if report.quarantine_session.is_some() { saved } else { Vec::new() };
        }
        let ui = self.ui.global::<Ui>();
        ui.set_undo_text(text.into());
        ui.set_can_undo(report.quarantine_session.is_some());
        ui.set_undo_visible(true);
        *self.drives.borrow_mut() = self.opts.ctx.runner.drives();
        self.load_sessions();
        self.refresh();
    }

    /// Things came back from the Safety net: say so, and after Undo put them back in the lists.
    fn restored(self: &Rc<Self>, result: Result<(u64, usize, usize), String>, again: bool) {
        // Everything came back where it was (none under a new name).
        let in_place = matches!(result, Ok((_, _, 0)));
        match result {
            Ok((bytes, restored, conflicts)) => {
                let mut text = trn!(
                    "Restored {n} item ({})",
                    "Restored {n} items ({})",
                    restored as u64,
                    format::bytes(bytes)
                );
                if conflicts > 0 {
                    text = tr!(
                        "{}. {} were put back next to newer files, with “.restored” added.",
                        text,
                        format::count(conflicts as u64)
                    );
                }
                self.toast(&text);
                if restored > 0 {
                    self.play(Sfx::Restore);
                    self.trophy_for_restore();
                }
            }
            Err(e) => self.toast(&tr!("Couldn't restore: {}", e)),
        }
        self.ui.global::<Ui>().set_undo_visible(false);
        self.load_sessions();
        // Undo puts the cleaned items back in the lists as they were. Only when some
        // came back under a new name (next to a newer file) do the lists no longer
        // match the disk, and a search runs again.
        let back = std::mem::take(&mut self.undo.borrow_mut().restoring);
        // Mid-scan too: what was cleaned while it ran goes back on the board.
        let scanning = self.search.borrow().is_some();
        if again && (self.searched.get() || scanning) {
            if in_place && !back.is_empty() {
                self.sel.borrow_mut().put_back(back);
                self.bag_count.set(self.sel.borrow().ticked().len());
                *self.drives.borrow_mut() = self.opts.ctx.runner.drives();
                self.refresh();
            } else if let Some(s) = self.search.borrow_mut().as_mut() {
                // The lists no longer match the disk; look again once this scan is done.
                s.again = true;
            } else {
                self.find();
            }
        }
    }

    fn undo_last(self: &Rc<Self>) {
        let Some(session) = self.undo.borrow_mut().session.take() else { return };
        {
            let mut undo = self.undo.borrow_mut();
            undo.restoring = std::mem::take(&mut undo.groups);
        }
        thread::spawn(move || post(Event::Restored { result: restore_session(&session), again: true }));
    }

    // ── Item actions ──

    fn finding_path(&self, id: &str) -> Option<PathBuf> {
        self.sel.borrow().finding(id).map(|f| f.path.clone())
    }

    fn reveal_finding(&self, id: &str) {
        if let Some(p) = self.finding_path(id) {
            self.reveal(&p);
        }
    }

    fn open_finding(&self, id: &str) {
        if let Some(p) = self.finding_path(id) {
            self.open(&p);
        }
    }

    fn reveal(&self, path: &Path) {
        let ctx = Arc::clone(&self.opts.ctx);
        let path = path.to_path_buf();
        thread::spawn(move || {
            let r = opener::reveal(ctx.runner.as_ref(), ctx.layout.os, &path)
                .map(|()| String::new())
                .map_err(|e| tr!("Couldn't show it in the file manager: {}", e));
            if r.is_err() {
                post(Event::Launched(r));
            }
        });
    }

    fn open(&self, path: &Path) {
        let ctx = Arc::clone(&self.opts.ctx);
        let path = path.to_path_buf();
        thread::spawn(move || {
            let specular = ctx.layout.sys("Applications/Specular.app");
            let r = opener::open(ctx.runner.as_ref(), ctx.layout.os, Some(&specular), &path)
                .map(|()| String::new())
                .map_err(|e| tr!("Couldn't open it: {}", e));
            if r.is_err() {
                post(Event::Launched(r));
            }
        });
    }

    fn uninstall(&self, id: &str) {
        let Some(f) = self.sel.borrow().finding(id).cloned() else { return };
        let ctx = Arc::clone(&self.opts.ctx);
        thread::spawn(move || {
            let name = views::item_name(&f);
            let r =
                execute(&ctx, &[&f], &ExecOptions::default()).map_err(|e| e.to_string()).and_then(|report| {
                    match report.outcomes.first().map(|o| &o.status) {
                        Some(ExecStatus::Done { .. }) => Ok(tr!("Opened the uninstaller for {}", name)),
                        Some(ExecStatus::Failed { error }) => {
                            Err(tr!("Couldn't open the uninstaller: {}", error))
                        }
                        Some(ExecStatus::Skipped { reason }) => Err(i18n::render(reason)),
                        _ => Err(tr!("Couldn't open the uninstaller: {}", name)),
                    }
                });
            post(Event::Launched(r));
        });
    }

    fn set_section(&self, key: &str, on: bool) {
        if let Some(s) = prefs::SECTIONS.iter().find(|s| s.as_str() == key) {
            self.prefs.borrow_mut().set_included(*s, on);
            self.save_prefs();
            self.refresh_settings();
        }
    }

    fn pick_keep_rule(self: &Rc<Self>, i: i32) {
        let Some(rule) = usize::try_from(i).ok().and_then(|i| Keep::ALL.get(i)).copied() else { return };
        self.sel.borrow_mut().set_keep_rule(rule);
        self.prefs.borrow_mut().keep_rule = usize::try_from(i).unwrap_or(0);
        self.save_prefs();
        self.refresh();
    }

    // ── Quarantine ──

    #[expect(clippy::unused_self, reason = "an action of the controller, like the others")]
    fn load_sessions(&self) {
        thread::spawn(|| post(Event::Sessions(load_sessions())));
    }

    fn restore(&self, id: &str) {
        let id = id.to_string();
        if self.undo.borrow().session.as_deref() == Some(id.as_str()) {
            self.undo.borrow_mut().session = None;
        }
        thread::spawn(move || post(Event::Restored { result: restore_session(&id), again: false }));
    }

    fn purge(&self, id: &str) {
        // Two steps: the first click arms the button, the second deletes.
        if *self.purge_armed.borrow() != id {
            *self.purge_armed.borrow_mut() = id.to_string();
            self.ui.global::<Ui>().set_purge_armed(id.into());
            // Its card offers to restore this session and open Zynk.
            self.refresh_family();
            self.play(Sfx::Sheet);
            return;
        }
        self.purge_armed.borrow_mut().clear();
        self.ui.global::<Ui>().set_purge_armed(SharedString::new());
        let id = id.to_string();
        thread::spawn(move || {
            let result = db::open()
                .and_then(|mut conn| quarantine::purge_session(&mut conn, &id, "user"))
                .map_err(|e| format!("{e:#}"));
            post(Event::Purged(result));
        });
    }

    fn show_sessions(&self, s: &Sessions) {
        let now = spacebooster_core::find::fsinfo::now_secs();
        let rows: Vec<SessionView> = s
            .list
            .iter()
            .filter(|q| q.is_alive())
            .map(|q| {
                let left = q.seconds_until_expiry(now);
                SessionView {
                    id: q.id.as_str().into(),
                    title: q
                        .tag
                        .clone()
                        .unwrap_or_else(|| tr!("Cleaned on {}", format::date(q.created_at)))
                        .into(),
                    detail: trn!("{n} item", "{n} items", q.item_count as u64).into(),
                    size: format::bytes(q.total_bytes).into(),
                    left: format::time_left(left).into(),
                    expiring: left < 3 * 86_400,
                    alive: q.is_alive(),
                }
            })
            .collect();
        let held: u64 = s.list.iter().filter(|q| q.is_alive()).map(|q| q.total_bytes).sum();
        sync(&self.models.sessions, rows);
        self.show_level(s.lifetime);
        self.streak.set(trophies::streak(&s.times, spacebooster_core::find::fsinfo::now_secs()));
        self.cleanups.set(s.cleanups);
        // Totals from the history may earn trophies (a clean announces its own).
        let fresh = {
            let mut saved = self.trophies.borrow_mut();
            let facts = self.facts(&saved, 0);
            saved.check(&facts, spacebooster_core::find::fsinfo::now_secs())
        };
        if !fresh.is_empty() {
            self.save_trophies();
        }
        self.show_trophies();
        let ui = self.ui.global::<Ui>();
        ui.set_recap_headline(
            if s.lifetime > 0 {
                tr!("Spacebooster has freed {} so far", format::bytes(s.lifetime))
            } else {
                tr!("Nothing cleaned yet")
            }
            .into(),
        );
        ui.set_recap_detail(
            match s.since {
                Some(since) if s.cleanups > 0 => {
                    trn!("{n} cleanup since {}", "{n} cleanups since {}", s.cleanups, format::date(since))
                }
                _ => tr!("Everything you clean is listed here, with a way back."),
            }
            .into(),
        );
        // The Safety net's "Held here now".
        ui.set_held(if held > 0 { format::bytes(held) } else { tr!("Nothing") }.into());
        ui.set_lifetime(format::bytes(s.lifetime).into());
        self.refresh_nav();
    }

    // ── Space map ──

    /// Show `root` on the map: what's kept of it at once, measuring it when nothing is.
    fn open_map_root(self: &Rc<Self>, root: &Path) {
        *self.map_root.borrow_mut() = root.to_path_buf();
        let kept = self.map_store.borrow().get(root).cloned();
        timing::step(if kept.is_some() {
            "map opened from what was kept"
        } else {
            "map opened, nothing kept"
        });
        self.map.borrow_mut().set_root(Some(kept.unwrap_or_else(|| Node::folder(root, 0))));
        *self.map_motion.morph.borrow_mut() = None;
        self.ui.global::<Ui>().set_page(Page::Map);
        self.map_settle();
        self.refresh();
    }

    /// The folder on show changed (or the map came up): measure it at once if nothing is known
    /// of what's in it, after a short stay if what's known is old. A walk of a folder left
    /// behind stops.
    fn map_settle(self: &Rc<Self>) {
        self.map_motion.dwell.stop();
        let Some((path, known, stale)) = self
            .map
            .borrow()
            .current()
            .map(|n| (n.path.clone(), n.is_known(), mapstore::is_stale(n, spacetree::now())))
        else {
            return;
        };
        // Walks of folders left behind stop (one in the background goes on).
        self.stop_walks(|m| !m.background && !path.starts_with(&m.path));
        let (own, covered) = {
            let walks = self.measuring.borrow();
            (walks.iter().any(|m| m.path == path), walks.iter().any(|m| path.starts_with(&m.path)))
        };
        if own {
            return;
        }
        if !known {
            // Measured on its own at once, even when a bigger walk would get to it: that could
            // be a minute away.
            self.walk(path, false);
        } else if stale && !covered {
            let me = Rc::downgrade(self);
            self.map_motion.dwell.start(slint::TimerMode::SingleShot, MAP_DWELL, move || {
                let Some(c) = me.upgrade() else { return };
                let still = c
                    .map
                    .borrow()
                    .current()
                    .is_some_and(|n| n.path == path && mapstore::is_stale(n, spacetree::now()));
                let covered = c.measuring.borrow().iter().any(|m| path.starts_with(&m.path));
                if still && !covered && c.ui.global::<Ui>().get_page() == Page::Map {
                    timing::step("map stay over: measuring again");
                    c.walk(path.clone(), false);
                }
            });
        }
    }

    /// Measure the folder on show again now.
    fn map_refresh(self: &Rc<Self>) {
        let Some(path) = self.map.borrow().current().map(|n| n.path.clone()) else { return };
        if self.measuring.borrow().iter().any(|m| m.path == path) {
            return;
        }
        self.walk(path, false);
    }

    /// Stop the walks that `stop` picks.
    fn stop_walks(&self, stop: impl Fn(&Measuring) -> bool) {
        let stopped = {
            let mut walks = self.measuring.borrow_mut();
            let before = walks.len();
            walks.retain(|m| {
                let go = stop(m);
                if go {
                    m.cancel.store(true, Ordering::Relaxed);
                }
                !go
            });
            before != walks.len()
        };
        if self.measuring.borrow().is_empty() {
            self.map_timer.stop();
        }
        if stopped {
            // What finished before it stopped is kept.
            self.save_map();
        }
    }

    /// Measure `path` on a helper thread, its top-level folders handed over as they finish.
    fn walk(self: &Rc<Self>, path: PathBuf, background: bool) {
        // Its own earlier walk, walks inside it, and walks of folders left behind give way.
        self.stop_walks(|m| m.path.starts_with(&path) || (!m.background && !path.starts_with(&m.path)));
        let id = self.measures.get() + 1;
        self.measures.set(id);
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Progress::default());
        // A folder never measured gets its place at once, for its parts to go into.
        if self.map_store.borrow().get(&path).is_none() {
            self.map_store.borrow_mut().put(Node::folder(&path, 0));
        }
        self.measuring.borrow_mut().push(Measuring {
            id,
            path: path.clone(),
            cancel: Arc::clone(&cancel),
            progress: Arc::clone(&progress),
            background,
        });
        // Nobody waits on a walk in the background, or on bringing a folder on show up to date;
        // a folder with nothing to show yet is being waited on.
        let waited = !background && !self.map_store.borrow().get(&path).is_some_and(Node::is_known);
        let opts = self.walk_opts(&path, !waited);
        timing::step(if waited { "map walk started, waited on" } else { "map walk started, low priority" });
        thread::spawn(move || {
            let tree = spacetree::scan_parts(&path, &opts, &cancel, &progress, &mut |part| {
                post(Event::MapPart { scan: id, part: (part.clone(), part) });
            });
            post(Event::Measured { scan: id, tree: tree.map(|t| (t.clone(), t)) });
        });
        // Progress while measuring; the timer stops when it's done.
        let weak = Rc::downgrade(self);
        self.map_timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
            if let Some(c) = weak.upgrade() {
                c.refresh_map_status();
            }
        });
        self.refresh_map_status();
    }

    fn walk_opts(&self, path: &Path, low: bool) -> spacetree::Opts {
        spacetree::Opts {
            limits: spacetree::Limits::default(),
            // Other drives mounted inside aren't part of it.
            skip: self.drives.borrow().iter().map(|d| d.mount.clone()).filter(|m| m != path).collect(),
            now: spacetree::now(),
            low,
        }
    }

    /// Fresher sizes for the map: change its tree, staying on the same folder and item, and let
    /// the tiles move to their new places.
    fn map_apply(self: &Rc<Self>, change: impl FnOnce(&mut Node)) {
        let before = {
            let m = self.map.borrow();
            (0..m.tiles.len())
                .filter_map(|i| Some((tile_key(&m, i)?, m.tiles[i].rect)))
                .collect::<HashMap<_, _>>()
        };
        self.map.borrow_mut().update(|root| {
            if let Some(r) = root.as_mut() {
                change(r);
            }
        });
        if !before.is_empty() && !self.ui.global::<Theme>().get_reduce_motion() {
            *self.map_motion.morph.borrow_mut() = Some((before, Instant::now()));
            let me = Rc::downgrade(self);
            self.map_motion.morph_timer.start(
                slint::TimerMode::Repeated,
                Duration::from_millis(16),
                move || {
                    let Some(c) = me.upgrade() else { return };
                    let done =
                        c.map_motion.morph.borrow().as_ref().is_none_or(|(_, at)| at.elapsed() >= MAP_MORPH);
                    if done {
                        *c.map_motion.morph.borrow_mut() = None;
                        c.map_motion.morph_timer.stop();
                    }
                    c.refresh_map_tiles();
                },
            );
        }
        self.refresh_map();
    }

    /// Cleaned items leave the map at once: their bytes go from where they were to the
    /// quarantine (or, deleted outright, from the map altogether). A partly cleaned one is
    /// measured again next time it's shown.
    fn map_cleaned(self: &Rc<Self>, report: &ExecReport, findings: &[Finding]) {
        let quarantine = report.quarantine_session.as_ref().map(|_| spacebooster_core::db::quarantine_root());
        let mut moved: Vec<(PathBuf, u64)> = Vec::new();
        let mut partly: Vec<PathBuf> = Vec::new();
        for o in &report.outcomes {
            let Some(f) = findings.iter().find(|f| f.id == o.finding_id) else { continue };
            if !f.action.removes_path() {
                continue;
            }
            match o.status {
                ExecStatus::Done { .. } => moved.push((f.path.clone(), f.size)),
                ExecStatus::Partial { .. } => partly.push(f.path.clone()),
                _ => {}
            }
        }
        if moved.is_empty() && partly.is_empty() {
            return;
        }
        {
            let mut store = self.map_store.borrow_mut();
            for (p, b) in &moved {
                store.moved(p, quarantine.as_deref(), *b);
            }
            for p in &partly {
                store.mark_stale(p);
            }
        }
        if self.map.borrow().root.is_some() {
            self.map_apply(|root| {
                for (p, b) in &moved {
                    root.subtract(p, *b);
                    if let Some(q) = &quarantine {
                        root.add(q, *b);
                    }
                }
                for p in &partly {
                    root.mark_stale(p);
                }
            });
        }
        self.save_map();
    }

    /// A walk's top-level folder measured, or (`last`) the whole folder: into the kept map and
    /// onto the map. Parts wait a moment for others to go with them.
    fn map_part(self: &Rc<Self>, scan: u64, node: Option<(Node, Node)>, last: bool) {
        if !self.measuring.borrow().iter().any(|m| m.id == scan) {
            return;
        }
        if !last {
            let Some(node) = node else { return };
            timing::step(&format!("map part {} ({})", node.0.name, format::bytes(node.0.size)));
            self.map_motion.parts.borrow_mut().push(node);
            if !self.map_motion.parts_timer.running() {
                let me = Rc::downgrade(self);
                self.map_motion.parts_timer.start(slint::TimerMode::SingleShot, MAP_PARTS, move || {
                    if let Some(c) = me.upgrade() {
                        c.map_put(Vec::new());
                    }
                });
            }
            return;
        }
        self.measuring.borrow_mut().retain(|m| m.id != scan);
        if self.measuring.borrow().is_empty() {
            self.map_timer.stop();
        }
        self.map_motion.parts_timer.stop();
        self.map_put(node.into_iter().collect());
        timing::step("map walk done");
        self.save_map();
        self.refresh_map_status();
    }

    /// The parts waiting, then `more`, into the kept map and onto the map at once (each comes
    /// in two copies, one for each).
    fn map_put(self: &Rc<Self>, more: Vec<(Node, Node)>) {
        let mut nodes = std::mem::take(&mut *self.map_motion.parts.borrow_mut());
        nodes.extend(more);
        if nodes.is_empty() {
            return;
        }
        let started = Instant::now();
        let (kept, shown): (Vec<Node>, Vec<Node>) = nodes.into_iter().unzip();
        {
            let mut store = self.map_store.borrow_mut();
            for n in kept {
                store.put(n);
            }
        }
        self.map_apply(|root| {
            for n in shown {
                root.graft(n);
            }
        });
        timing::step(&format!("map updated in {:.1} ms", started.elapsed().as_secs_f64() * 1000.0));
    }

    /// Write the kept map out, off the window's thread.
    fn save_map(&self) {
        static NUMBER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let Some(path) = self.map_store_path.clone() else { return };
        let bytes = mapstore::encode(&self.map_store.borrow());
        let number = NUMBER.fetch_add(1, Ordering::Relaxed) + 1;
        thread::spawn(move || {
            let _ = mapstore::write_in_order(&path, &bytes, number);
        });
    }

    fn map_add(self: &Rc<Self>) {
        let Some((path, size, is_dir)) = self.map.borrow().target_path() else { return };
        self.sel.borrow_mut().add_path(&path, size, is_dir);
        let name =
            path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        self.toast(&tr!("Added {} to the cleanup", name));
        self.refresh();
    }

    // ── Updating the screens ──

    fn refresh(&self) {
        self.refresh_due.set(false);
        self.refresh_nav();
        self.refresh_home();
        self.refresh_goal();
        self.refresh_review();
        self.refresh_duplicates();
        self.refresh_large();
        self.refresh_totals();
        self.refresh_settings();
        self.refresh_map();
        self.refresh_family();
    }

    fn ctx_parts(&self) -> (PathBuf, i64) {
        (self.opts.ctx.layout.home.clone(), self.opts.ctx.now)
    }

    fn refresh_nav(&self) {
        let sel = self.sel.borrow();
        let ticked = sel.ticked().len() as u64;
        let sessions = self.models.sessions.row_count() as u64;
        let badge = |n: u64| if n > 0 { format::count(n) } else { String::new() };
        let entry = |page, label: String, icon: &str, b: String| NavEntry {
            page,
            label: label.into(),
            icon: icon.into(),
            badge: b.into(),
        };
        let rows = vec![
            // The rail, top to bottom: the run, then the whole-computer tools, then Settings.
            entry(Page::Home, tr!("Missions"), "flag", String::new()),
            entry(Page::Review, tr!("Bag"), "bag", badge(ticked)),
            entry(Page::Quarantine, tr!("Safety net"), "shield", badge(sessions)),
            entry(Page::Trophies, tr!("Trophies"), "trophy", String::new()),
            entry(Page::Duplicates, tr!("Duplicates"), "duplicate", String::new()),
            entry(Page::Large, tr!("Large files"), "large", String::new()),
            entry(Page::Map, tr!("Space map"), "map", String::new()),
            entry(Page::Amazynk, tr!("Amazynk"), "sparkle", String::new()),
            entry(Page::Settings, tr!("Settings"), "settings", String::new()),
        ];
        sync(&self.models.nav, rows);
        drop(sel);
        self.refresh_side_areas();
    }

    /// The sidebar's areas: those found here in their usual order, each with what it can free,
    /// and the goals of the open one.
    fn refresh_side_areas(&self) {
        let areas = self.shown_areas();
        let sel = self.sel.borrow();
        let groups: Vec<_> = sel.groups().iter().filter(|g| g.id != ADDED_GROUP).cloned().collect();
        drop(sel);
        let totals = goals::all_totals(&groups, &areas, None, self.opts.ctx.now);
        let open = self.open_area();
        let current_goal = self.current_goal();
        let current_area = self.current_area();
        let mut rows: Vec<(u64, usize, SideArea)> = areas
            .iter()
            .map(|&area| {
                let wanted: Vec<&'static Goal> =
                    goals::goals_in(area).filter(|g| self.goal_wanted(g)).collect();
                let bytes: u64 = totals
                    .iter()
                    .filter(|t| t.area == area && wanted.iter().any(|g| g.id == t.goal))
                    .map(|t| t.total_bytes)
                    .sum();
                let goal_rows: Vec<SideGoal> = wanted
                    .iter()
                    .map(|g| SideGoal {
                        id: g.id.into(),
                        title: i18n::render(&g.title()).into(),
                        active: current_goal == Some(g.id),
                    })
                    .collect();
                if self.area_page.get() == Some(area) {
                    let ui = self.ui.global::<Ui>();
                    ui.set_area_id(area.as_str().into());
                    ui.set_area_title(i18n::render(&area.title()).into());
                    let n = wanted.len();
                    let summary = if bytes == 0 && wanted.iter().any(|g| self.measuring(g)) {
                        tr!("Nothing measured here yet.")
                    } else if bytes == 0 {
                        tr!("Nothing to clean here.")
                    } else if n == 1 {
                        tr!("{} can be freed here.", format::bytes(bytes))
                    } else {
                        tr!("{} can be freed here, across {} goals.", format::bytes(bytes), n)
                    };
                    ui.set_area_summary(summary.into());
                }
                let order = Area::ALL.iter().position(|x| *x == area).unwrap_or(usize::MAX);
                let row = SideArea {
                    id: area.as_str().into(),
                    title: i18n::render(&area.title()).into(),
                    icon: views::area_icon(area).into(),
                    size: if bytes > 0 { format::bytes(bytes).into() } else { SharedString::new() },
                    open: open == Some(area),
                    current: current_area == Some(area),
                    goals: ModelRc::new(VecModel::from(goal_rows)),
                };
                (bytes, order, row)
            })
            .collect();
        // Biggest first, as Home ranks them; the usual order until sizes are known.
        rows.sort_by_key(|(bytes, order, _)| (std::cmp::Reverse(*bytes), *order));
        sync(&self.models.side_areas, rows.into_iter().map(|(_, _, r)| r).collect());
    }

    /// The drive the home folder is on is drawn big on Home, with what can be freed on it.
    fn mark_primary_drive(
        &self,
        drives: &mut [DriveView],
        freeable: u64,
        home: &Path,
        wins: &mut [(WinChip, u64)],
    ) {
        let ui = self.ui.global::<Ui>();
        let primary = self
            .drives
            .borrow()
            .iter()
            .filter(|d| d.total_bytes > 0)
            .enumerate()
            .filter(|(_, d)| home.starts_with(&d.mount))
            .max_by_key(|(_, d)| d.mount.components().count())
            .map_or(0, |(i, _)| i);
        if let Some(d) = drives.get_mut(primary) {
            d.primary = true;
            // Its own name alone ("Macintosh HD"); the mount point only when it has none.
            if let Some(raw) = self.drives.borrow().iter().filter(|d| d.total_bytes > 0).nth(primary)
                && !raw.name.is_empty()
                && raw.name != "fake"
                && !raw.name.starts_with("/dev/")
            {
                d.name = raw.name.clone().into();
            }
            let space = self
                .drives
                .borrow()
                .iter()
                .filter(|d| d.total_bytes > 0)
                .nth(primary)
                .map_or(0, |d| d.total_bytes);
            #[expect(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                reason = "a fraction for a bar"
            )]
            let share_of = |bytes: u64| if space == 0 { 0.0 } else { (bytes as f64 / space as f64) as f32 };
            d.freeable = share_of(freeable).min(d.used);
            d.freeable_text = format::bytes(freeable).into();
            // The biggest wins take their own parts of the green; the rest is "Other".
            let mut in_wins = 0;
            for (chip, bytes) in wins.iter_mut() {
                chip.share = share_of(*bytes);
                in_wins += *bytes;
            }
            let other = freeable.saturating_sub(in_wins);
            d.other = share_of(other).min(d.freeable);
            d.other_text = format::bytes(other).into();
            ui.set_home_drive(d.name.clone());
        }
    }

    /// Each drive with space, as the screens show it.
    fn drive_views(&self) -> Vec<DriveView> {
        self.drives
            .borrow()
            .iter()
            .filter(|d| d.total_bytes > 0)
            .map(|d| {
                let name = drive_name(d);
                let used = d.total_bytes.saturating_sub(d.free_bytes);
                #[expect(clippy::cast_precision_loss, reason = "a fraction for a bar")]
                let fraction = used as f64 / d.total_bytes as f64;
                let detail = tr!("{} free of {}", format::bytes(d.free_bytes), format::bytes(d.total_bytes));
                DriveView {
                    label: tr!("{}: {} used, {}", name, format::percent(used, d.total_bytes), detail).into(),
                    name: name.into(),
                    detail: detail.into(),
                    #[expect(clippy::cast_possible_truncation, reason = "a fraction for a bar")]
                    used: fraction as f32,
                    low: fraction > 0.9,
                    free_text: format::bytes(d.free_bytes).into(),
                    total_text: format::bytes(d.total_bytes).into(),
                    ..DriveView::default()
                }
            })
            .collect()
    }

    /// Home's view: the board, or every item biggest first (remembered).
    fn set_home_flat(&self, flat: bool) {
        self.prefs.borrow_mut().biggest_first = flat;
        self.save_prefs();
        self.refresh();
    }

    fn pick_home_all_filter(&self, i: i32) {
        if let Some(days) = usize::try_from(i).ok().and_then(|i| goal_views::FILTER_DAYS.get(i)) {
            self.home_all_days.set(*days);
            self.refresh_home_all();
        }
    }

    fn sort_home_all(&self, key: i32) {
        self.home_all_sort.set(self.home_all_sort.get().click(goal_views::SortKey::from_index(key)));
        self.refresh_home_all();
    }

    /// The biggest-first list's tick-all: every tickable row on show, or none of them.
    fn toggle_home_all(&self) {
        let goals = self.board_goals();
        let ids = goal_views::everything_tickable(
            &self.sel.borrow(),
            &goals,
            self.home_all_days.get(),
            self.opts.ctx.now,
        );
        let mut sel = self.sel.borrow_mut();
        if ids.iter().all(|i| sel.is_ticked(i)) {
            for i in &ids {
                sel.untick(i);
            }
        } else {
            sel.tick_all(ids.iter().map(String::as_str));
        }
        drop(sel);
        self.refresh();
    }

    /// The missions on Home's board: the goals of the areas shown, switched on in Settings.
    fn board_goals(&self) -> Vec<&'static Goal> {
        self.shown_areas().into_iter().flat_map(goals::goals_in).filter(|g| self.goal_wanted(g)).collect()
    }

    /// Home's biggest-first list.
    fn refresh_home_all(&self) {
        let ui = self.ui.global::<Ui>();
        let flat = self.prefs.borrow().biggest_first;
        ui.set_home_flat(flat);
        if !flat {
            return;
        }
        let goals = self.board_goals();
        let sel = self.sel.borrow();
        let (home, now) = self.ctx_parts();
        let expanded = self.goal_expanded.borrow();
        let sort = self.home_all_sort.get();
        let days = self.home_all_days.get();
        let app = |f: &Finding| self.file_app(f);
        let (mut view, count) =
            goal_views::everything(&sel, &goals, &home, &|id| expanded.contains(id), sort, days, now, &app);
        sync(&self.models.home_all, view.items.iter().collect());
        view.items = ModelRc::from(Rc::clone(&self.models.home_all));
        ui.set_home_all(view);
        ui.set_home_all_sort(sort.key.index());
        ui.set_home_all_sort_flipped(sort.flipped);
        ui.set_home_all_filters(strings(goal_views::filter_labels()));
        #[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap, reason = "five choices")]
        ui.set_home_all_filter(goal_views::filter_index(days) as i32);
        ui.set_home_all_note(
            if count > goal_views::ALL_SHOWN {
                tr!(
                    "Showing {} of {}",
                    format::count(goal_views::ALL_SHOWN as u64),
                    format::count(count as u64)
                )
            } else {
                String::new()
            }
            .into(),
        );
    }

    fn refresh_home(&self) {
        self.refresh_home_all();
        let ui = self.ui.global::<Ui>();
        let drives = self.drive_views();
        let searching = self.scanning();
        ui.set_searching(searching);
        ui.set_files_searching(self.files_looking());
        ui.set_searched(self.searched.get());
        let sel = self.sel.borrow();
        let (recommended, more) = sel.summary(self.opts.ctx.now);
        let headline = if recommended > 0 {
            i18n::render(
                &spacebooster_core::find::model::Msg::new("summary-can-free").bytes("bytes", recommended),
            )
        } else if searching {
            tr!("Looking for space…")
        } else if more > 0 {
            tr!("Nothing is safe to clean without a look first")
        } else {
            i18n::render(&spacebooster_core::find::model::Msg::new("summary-nothing"))
        };
        ui.set_headline(headline.into());
        let subline = if more > 0 {
            i18n::render(
                &spacebooster_core::find::model::Msg::new("summary-more-to-review").bytes("bytes", more),
            )
        } else {
            String::new()
        };
        ui.set_subline(subline.into());
        self.show_scan();
        let (home, now) = self.ctx_parts();
        let mut none = |_: &Path| None;
        let mut ctx = Ctx { sel: &sel, home: &home, now, thumb: &mut none, with_dates: false };
        let rows: Vec<GroupView> = sel
            .groups()
            .iter()
            .filter(|g| g.id != ADDED_GROUP)
            .map(|g| {
                let items = self.models.items(&format!("home:{}", g.id));
                let mut v = views::group(&mut ctx, g, &items, false);
                // Home shows the summary only.
                v.expanded = false;
                v
            })
            .collect();
        sync(&self.models.found, rows);

        let areas = self.shown_areas();
        let shown = searching || self.searched.get();
        let (views, wins, chips, freeable) = if shown {
            goal_views::areas(
                &sel,
                &areas,
                &|g| self.goal_wanted(g),
                &|g| self.measuring(g),
                &|g| self.cleared_goals.borrow().contains(g.id),
                &|a| self.area_stars(&sel, a),
                now,
            )
        } else {
            (Vec::new(), String::new(), Vec::new(), 0)
        };
        // The area page shows its area's cards.
        let area_cards = self
            .area_page
            .get()
            .and_then(|a| views.iter().find(|v| v.id.as_str() == a.as_str()))
            .map_or_else(|| ModelRc::new(VecModel::from(Vec::new())), |v| v.cards.clone());
        ui.set_area_cards(area_cards);
        self.show_finds(&views, freeable);
        sync(&self.models.areas, views);
        self.show_run(&sel, recommended);
        ui.set_wins(wins.into());
        ui.set_safe_amount(if recommended > 0 { format::bytes(recommended) } else { String::new() }.into());

        let mut drives = drives;
        let mut chips = chips;
        self.mark_primary_drive(&mut drives, freeable, &home, &mut chips);
        sync(&self.models.drives, drives);
        ui.set_win_chips(ModelRc::new(VecModel::from(chips.into_iter().map(|(c, _)| c).collect::<Vec<_>>())));
    }

    fn refresh_review(&self) {
        let sel = self.sel.borrow();
        let ok = self.review_ok.borrow();
        let home = self.opts.ctx.layout.home.clone();
        let folded = self.review_folded.borrow();
        // An emptied bag forgets its search, so a new one starts showing everything.
        if sel.ticked().is_empty() && self.review_view.borrow().searching() {
            self.review_view.borrow_mut().query.clear();
            self.ui.global::<Ui>().set_review_query(SharedString::new());
        }
        let view = self.review_view.borrow();
        let sections = review::sections(&sel, &ok, &folded, &home, self.prefs.borrow().ttl_days, &view);
        sync(&self.models.review, sections);
        let f = review::figures(&sel, &ok);
        let ui = self.ui.global::<Ui>();
        // Sort and search once the bag is long enough to need them (or a search is on).
        let (shown, total) = review::shown(&sel, &view);
        ui.set_bag_filled(total > 0);
        ui.set_review_tools(total > REVIEW_TOOLS_FROM || view.searching());
        ui.set_review_sort(view.sort.index());
        ui.set_review_matches(
            if view.searching() {
                tr!("{} of {}", format::count(shown), format::count(total))
            } else {
                String::new()
            }
            .into(),
        );
        ui.set_review_count(format::count(f.count).into());
        ui.set_review_size(format::bytes(f.bytes).into());
        ui.set_review_now(if f.now_items == 0 { "—".to_string() } else { format::bytes(f.now_bytes) }.into());
        let mut summary =
            trn!("{n} to clean · {}", "{n} to clean · {}", f.now_items, format::bytes(f.now_bytes));
        if f.waiting > 0 {
            summary = tr!(
                "{} · {}",
                summary,
                trn!("{n} can't be undone, not ticked", "{n} can't be undone, not ticked", f.waiting)
            );
        }
        ui.set_review_summary(summary.into());
        ui.set_can_clean(f.now_items > 0);
        let free = self.home_free();
        ui.set_free_now(format::bytes(free).into());
        ui.set_free_after(format::bytes(free + f.now_bytes).into());
        let xp = levels::xp_of(self.lifetime.get());
        let gain = if f.now_bytes > 0 { levels::xp_of(f.now_bytes).max(1) } else { 0 };
        let (now, then) = (levels::Level::at(xp), levels::Level::at(xp + gain));
        ui.set_bag_xp(tr!("+{} XP", gain).into());
        ui.set_bag_level_up(then.level > now.level);
        ui.set_bag_level(
            if then.level > now.level {
                tr!("Level {} → {} · {}", now.level, then.level, then.rank())
            } else if then.span == 0 {
                tr!("Top rank")
            } else {
                let left = then.span - then.into;
                tr!("{} XP to {} after this", left, levels::Level::at(xp + gain + left).rank())
            }
            .into(),
        );
        let apps =
            sel.ticked().iter().filter(|f| review::Fate::of(f) == review::Fate::Uninstaller).count() as u64;
        let mut count = trn!("{n} thing in your bag", "{n} things in your bag", f.count);
        if f.waiting > 0 {
            count = tr!("{} · {}", count, trn!("{n} waits for a tick", "{n} wait for a tick", f.waiting));
        }
        if apps > 0 {
            count = tr!("{} · {}", count, trn!("{n} app to uninstall", "{n} apps to uninstall", apps));
        }
        ui.set_bag_count(count.into());
        ui.set_clean_text(
            if f.only_online {
                tr!("Keep online only")
            } else if f.now_items > 0 {
                tr!("Clean {}", format::bytes(f.now_bytes))
            } else {
                tr!("Clean")
            }
            .into(),
        );
    }

    fn refresh_duplicates(&self) {
        let ui = self.ui.global::<Ui>();
        let previews = ui.get_page() == Page::Duplicates;
        let sel = self.sel.borrow();
        let (home, now) = self.ctx_parts();
        let mut thumbs = self.thumbs.borrow_mut();
        let mut get = |p: &Path| thumbs.get(p);
        let mut none = |_: &Path| None;
        let thumb: &mut dyn FnMut(&Path) -> Option<Image> = if previews { &mut get } else { &mut none };
        let mut ctx = Ctx { sel: &sel, home: &home, now, thumb, with_dates: true };
        let sets = sel.duplicate_sets();
        let total_sets = sets.len() as u64;
        let rows: Vec<DupSetView> = sets
            .iter()
            .take(SETS_SHOWN)
            .map(|(set, copies)| {
                let items = self.models.items(&format!("dup:{set}"));
                let rows: Vec<ItemView> = copies.iter().map(|f| views::item(&mut ctx, f, previews)).collect();
                sync(&items, rows);
                let each = copies.first().map_or(0, |f| f.size);
                let name = copies.first().map_or_else(String::new, |f| views::item_name(f));
                DupSetView {
                    index: i32::try_from(*set).unwrap_or(i32::MAX),
                    title: name.into(),
                    detail: trn!(
                        "{n} copy of {}",
                        "{n} copies of {} each",
                        copies.len() as u64,
                        format::bytes(each)
                    )
                    .into(),
                    copies: ModelRc::from(items),
                }
            })
            .collect();
        sync(&self.models.dup_sets, rows);
        let bytes = sel.group("duplicates").map_or(0, |g| g.reclaimable_bytes);
        ui.set_dup_summary(
            if total_sets > 0 {
                trn!(
                    "{n} set of identical files. Removing every extra copy would free {}.",
                    "{n} sets of identical files. Removing every extra copy would free {}.",
                    total_sets,
                    format::bytes(bytes)
                )
            } else {
                tr!("Files that are exactly the same, byte for byte.")
            }
            .into(),
        );
        ui.set_keep_rules(strings([
            tr!("In Pictures or Documents"),
            tr!("The oldest"),
            tr!("The newest"),
            tr!("In a cloud folder"),
        ]));
        let rule = sel.keep_rule().and_then(|r| Keep::ALL.iter().position(|k| *k == r)).unwrap_or(0);
        ui.set_keep_rule(i32::try_from(rule).unwrap_or(0));
        let handoff = self.handoff.borrow();
        ui.set_specular_installed(handoff.specular.is_some());
        ui.set_photo_folders(strings(self.photo_folders.borrow().iter().map(|p| folder_name(p))));
        ui.set_photo_folder(i32::try_from(self.photo_folder.get()).unwrap_or(0));
        ui.set_get_specular_note(tr!("Free. Opens Specular's website, where you can download it.").into());
    }

    fn refresh_large(&self) {
        let ui = self.ui.global::<Ui>();
        let previews = ui.get_page() == Page::Large;
        let sel = self.sel.borrow();
        let (home, now) = self.ctx_parts();
        let mut thumbs = self.thumbs.borrow_mut();
        let mut get = |p: &Path| thumbs.get(p);
        let mut none = |_: &Path| None;
        let thumb: &mut dyn FnMut(&Path) -> Option<Image> = if previews { &mut get } else { &mut none };
        let mut ctx = Ctx { sel: &sel, home: &home, now, thumb, with_dates: false };
        let groups: Vec<_> =
            sel.groups().iter().filter(|g| g.section == Section::Large && g.id != ADDED_GROUP).collect();
        let rows: Vec<GroupView> = groups
            .iter()
            .map(|g| {
                let items = self.models.items(&format!("large:{}", g.id));
                let view = views::group(&mut ctx, g, &items, true);
                // Each video, picture, song or PDF: open it in Specular or Pagebara.
                for i in 0..items.row_count() {
                    let Some(mut row) = items.row_data(i) else { continue };
                    let Some(f) = g.items.iter().find(|f| f.id == row.id.as_str()) else { continue };
                    let (app, label) = self.file_app(f).unwrap_or_default();
                    if row.app != app.as_str() || row.app_label != label.as_str() {
                        row.app = app.into();
                        row.app_label = label.into();
                        items.set_row_data(i, row);
                    }
                }
                view
            })
            .collect();
        sync(&self.models.large, rows);
        let count: usize = groups.iter().map(|g| g.items.len()).sum();
        let bytes: u64 = groups.iter().map(|g| g.reclaimable_bytes).sum();
        ui.set_large_summary(
            if count > 0 {
                trn!(
                    "{n} large file, {} in all. They may be personal, so nothing is ticked.",
                    "{n} large files, {} in all. They may be personal, so nothing is ticked.",
                    count as u64,
                    format::bytes(bytes)
                )
            } else {
                tr!("Your biggest files outside system folders, by type.")
            }
            .into(),
        );
    }

    fn refresh_totals(&self) {
        let ui = self.ui.global::<Ui>();
        let sel = self.sel.borrow();
        let all = sel.ticked();
        // Into the bag (one, or a handful at once) or out of it.
        let before = self.bag_count.replace(all.len());
        match all.len().cmp(&before) {
            std::cmp::Ordering::Greater if all.len() - before > 1 => self.play(Sfx::Coin),
            std::cmp::Ordering::Greater => self.play(Sfx::Pick),
            std::cmp::Ordering::Less => self.play(Sfx::Unpick),
            std::cmp::Ordering::Equal => {}
        }
        let bytes: u64 = all.iter().map(|f| f.size).sum();
        let n = all.len() as u64;
        ui.set_selection(
            if n == 0 {
                tr!("Your bag is empty")
            } else {
                trn!("{n} thing in your bag · {}", "{n} things in your bag · {}", n, format::bytes(bytes))
            }
            .into(),
        );
        ui.set_review_text(
            if n == 0 {
                tr!("Open your bag")
            } else {
                trn!("Open your bag · {n} thing", "Open your bag · {n} things", n)
            }
            .into(),
        );
        ui.set_can_review(n > 0);
        ui.set_cleaning(self.cleaning.get());
    }

    fn refresh_settings(&self) {
        let ui = self.ui.global::<Ui>();
        let prefs = self.prefs.borrow().clone();
        let switches: Vec<SwitchView> = prefs::SECTIONS
            .iter()
            .map(|s| {
                let (label, detail) = section_text(*s);
                SwitchView {
                    key: s.as_str().into(),
                    label: label.into(),
                    detail: detail.into(),
                    on: prefs.includes(*s),
                }
            })
            .collect();
        sync(&self.models.switches, switches);
        // "What do you use this computer for?": on Home (until hidden) and here.
        let uses: Vec<SwitchView> = prefs::USES
            .iter()
            .map(|a| SwitchView {
                key: a.as_str().into(),
                label: use_label(*a).into(),
                detail: SharedString::new(),
                on: if *a == Area::Developer { self.developer_on() } else { prefs.uses.contains(a) },
            })
            .collect();
        ui.set_uses_any(uses.iter().any(|u| u.on));
        ui.set_uses(ModelRc::new(VecModel::from(uses)));
        ui.set_ask_hidden(prefs.ask_hidden);
        ui.set_onboard_mac(self.opts.ctx.layout.os == spacebooster_core::find::TargetOs::MacOs);
        ui.set_reveal_text(
            match self.opts.ctx.layout.os {
                spacebooster_core::find::TargetOs::MacOs => tr!("Show in Finder"),
                spacebooster_core::find::TargetOs::Windows => tr!("Show in File Explorer"),
                spacebooster_core::find::TargetOs::Linux => tr!("Show in folder"),
            }
            .into(),
        );
        ui.set_developer(self.developer_on());
        let tools = self.tools.borrow();
        ui.set_developer_detail(
            if prefs.developer.is_none() && !tools.is_empty() {
                tr!(
                    "On because developer tools were found ({}). Shows build caches and project files.",
                    tools.join(", ")
                )
            } else {
                tr!("Shows build caches and project files of developer tools.")
            }
            .into(),
        );
        ui.set_ttl_options(strings(
            prefs::TTL_DAYS.iter().map(|d| trn!("{n} day", "{n} days", u64::from(*d))),
        ));
        ui.set_ttl_index(i32::try_from(prefs.ttl_index()).unwrap_or(2));
        ui.set_cap_options(strings(
            prefs::CAP_GB
                .iter()
                .map(|g| if *g == 0 { tr!("No limit") } else { tr!("{} GB", format::count(*g)) }),
        ));
        ui.set_cap_index(i32::try_from(prefs.cap_index()).unwrap_or(2));
        let mut languages = vec![tr!("System")];
        languages.extend(i18n::LANGUAGES.iter().map(|l| l.1.to_string()));
        ui.set_languages(strings(languages));
        let lang = prefs
            .language
            .as_deref()
            .and_then(|c| i18n::LANGUAGES.iter().position(|l| l.0 == c))
            .map_or(0, |i| i + 1);
        ui.set_language_index(i32::try_from(lang).unwrap_or(0));
        ui.set_themes(strings([tr!("System"), tr!("Light"), tr!("Dark")]));
        let theme = ThemeChoice::ALL.iter().position(|t| *t == prefs.theme).unwrap_or(0);
        ui.set_theme_index(i32::try_from(theme).unwrap_or(0));
        ui.set_version(tr!("Spacebooster {}", env!("CARGO_PKG_VERSION")).into());
        let w = self.watch.borrow();
        ui.set_low_space(w.low_space);
        ui.set_monthly(w.monthly);
        ui.set_threshold_options(strings(watch::THRESHOLDS.iter().map(|t| tr!("{}%", t))));
        ui.set_threshold_index(i32::try_from(w.threshold_index()).unwrap_or(1));
        ui.set_watch_status(self.watch_status.borrow().as_str().into());
    }

    fn refresh_map_status(&self) {
        let ui = self.ui.global::<Ui>();
        let m = self.map.borrow();
        let current = m.current();
        let measuring = self.measuring.borrow();
        // Measuring the folder on show, or one it's in: the closest.
        let here = measuring
            .iter()
            .filter(|w| current.is_some_and(|n| n.path.starts_with(&w.path)))
            .max_by_key(|w| w.path.components().count());
        ui.set_map_scanning(here.is_some());
        ui.set_map_can_refresh(current.is_some_and(Node::is_folder) && here.is_none());
        let status = match (here, current) {
            (Some(w), Some(n)) if n.is_known() => {
                tr!("Updating… {} files", format::count(w.progress.files.load(Ordering::Relaxed)))
            }
            (Some(w), _) => tr!(
                "Measuring… {} files, {}",
                format::count(w.progress.files.load(Ordering::Relaxed)),
                format::bytes(w.progress.bytes.load(Ordering::Relaxed))
            ),
            (None, Some(n)) if n.is_known() => {
                tr!(
                    "{} in all · measured {}",
                    format::bytes(n.size),
                    measured_ago(n.measured, spacetree::now())
                )
            }
            (None, Some(n)) if n.size > 0 => tr!("{} in all", format::bytes(n.size)),
            _ => String::new(),
        };
        ui.set_map_status(status.into());
    }

    fn refresh_map(&self) {
        let ui = self.ui.global::<Ui>();
        // Roots: the home folder, the personal folders and each drive.
        let layout = &self.opts.ctx.layout;
        let mut roots = vec![(layout.home.clone(), tr!("Home"))];
        for (p, name) in [
            (&layout.downloads, tr!("Downloads")),
            (&layout.documents, tr!("Documents")),
            (&layout.pictures, tr!("Pictures")),
            (&layout.videos, tr!("Videos")),
        ] {
            if p.is_dir() {
                roots.push((p.clone(), name));
            }
        }
        for d in self.drives.borrow().iter() {
            roots.push((d.mount.clone(), drive_name(d)));
        }
        let current = self.map_root.borrow().clone();
        if !roots.iter().any(|r| r.0 == current) {
            let name = current
                .file_name()
                .map_or_else(|| current.display().to_string(), |n| n.to_string_lossy().into_owned());
            roots.push((current.clone(), name));
        }
        sync(
            &self.models.roots,
            roots
                .into_iter()
                .map(|(p, label)| ChoiceView { key: p.display().to_string().into(), label: label.into() })
                .collect(),
        );
        ui.set_map_root(current.display().to_string().into());

        let m = self.map.borrow();
        let crumbs: Vec<CrumbView> = m
            .crumbs()
            .iter()
            .enumerate()
            .map(|(depth, n)| CrumbView {
                name: if depth == 0 { root_label(&n.path, layout) } else { n.name.clone() }.into(),
                depth: i32::try_from(depth).unwrap_or(0),
            })
            .collect();
        sync(&self.models.crumbs, crumbs);
        ui.set_map_can_up(!m.path.is_empty());
        let tiles = self.map_tile_views(&m);
        let list: Vec<MapRow> = m
            .top_tiles()
            .into_iter()
            .filter_map(|i| {
                let t = tiles.get(i)?;
                Some(MapRow {
                    index: i32::try_from(i).ok()?,
                    name: t.name.clone(),
                    size: t.size.clone(),
                    kind: t.kind,
                    kind_text: t.kind_text.clone(),
                    real: m.is_real(i),
                })
            })
            .collect();
        drop(m);
        sync(&self.models.tiles, tiles);
        sync(&self.models.map_list, list);
        ui.set_map_kinds(ModelRc::new(VecModel::from(
            (0..4)
                .map(|row| KindPair {
                    a_kind: row,
                    a_label: kind_label(row).into(),
                    b_kind: row + 4,
                    b_label: kind_label(row + 4).into(),
                })
                .collect::<Vec<_>>(),
        )));
        self.refresh_map_status();
        self.refresh_map_info();
    }

    /// The map's tiles as drawn (mid-zoom, squeezed or blown up into the zoom's frame).
    fn map_tile_views(&self, m: &MapState) -> Vec<TileView> {
        // Mid-zoom, the whole layout is drawn into a frame on its way to the bounds.
        let bounds = m.bounds();
        let frame = self.map_zoom.get().map(|(from, zoom_in, at)| {
            map::zoom_frame(bounds, from, zoom_in, at.elapsed().as_secs_f32() * 1000.0 / map::ZOOM_MS)
        });
        // Moving to fresher sizes: each tile from where it was, eased.
        let morph = self.map_motion.morph.borrow();
        let morph = morph.as_ref().map(|(from, at)| {
            let t = (at.elapsed().as_secs_f32() / MAP_MORPH.as_secs_f32()).min(1.0);
            (from, 1.0 - (1.0 - t).powi(3))
        });
        (0..m.tiles.len())
            .map(|i| {
                let t = &m.tiles[i];
                let mut r = t.rect;
                if let Some((from, k)) = morph
                    && let Some(old) = tile_key(m, i).and_then(|key| from.get(&key))
                {
                    r = Rect::new(
                        old.x + (r.x - old.x) * k,
                        old.y + (r.y - old.y) * k,
                        old.w + (r.w - old.w) * k,
                        old.h + (r.h - old.h) * k,
                    );
                }
                let drawn = map::drawn(frame.map_or(r, |f| map::in_frame(r, bounds, f)));
                let (name, size, kind) = match (t.slot, m.node(i)) {
                    (Slot::Item(_), Some(n)) => (node_name(n), n.size, n.kind),
                    (Slot::Rest(count), _) => (
                        trn!("{n} smaller item", "{n} smaller items", count as u64),
                        rest_bytes(m, i),
                        NodeKind::OtherFiles(count as u64),
                    ),
                    (Slot::Item(_), None) => (String::new(), 0, NodeKind::OtherFiles(0)),
                };
                let k = map::kind_index(kind);
                TileView {
                    x: drawn.x,
                    y: drawn.y,
                    w: drawn.w,
                    h: drawn.h,
                    name: name.into(),
                    size: format::bytes(size).into(),
                    kind: k,
                    kind_text: kind_label(k).into(),
                    // Names wait for the zoom to land.
                    labelled: frame.is_none() && r.w >= 64.0 && r.h >= 36.0,
                    patterned: k != 0 && r.w >= 16.0 && r.h >= 16.0,
                    aggregate: matches!(t.slot, Slot::Rest(_)),
                    inner: t.inside.is_some(),
                    nested: t.nested && frame.is_none(),
                }
            })
            .collect()
    }

    /// Just the tiles: each frame of a zoom.
    fn refresh_map_tiles(&self) {
        let m = self.map.borrow();
        let tiles = self.map_tile_views(&m);
        drop(m);
        sync(&self.models.tiles, tiles);
    }

    /// Zoom the map from `from` (a tile of the old level in, or of the new one out).
    fn zoom_map(self: &Rc<Self>, from: Rect, zoom_in: bool) {
        if self.ui.global::<Theme>().get_reduce_motion() || from.w < 1.0 || from.h < 1.0 {
            return;
        }
        self.map_zoom.set(Some((from, zoom_in, Instant::now())));
        let me = Rc::downgrade(self);
        self.zoom_timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
            let Some(c) = me.upgrade() else { return };
            if c.map_zoom.get().is_some_and(|(_, _, at)| at.elapsed().as_secs_f32() * 1000.0 >= map::ZOOM_MS)
            {
                c.map_zoom.set(None);
                c.zoom_timer.stop();
            }
            c.refresh_map_tiles();
        });
    }

    /// Up a level: the folder we came from (now selected) shrinks back into its tile.
    fn zoom_out_map(self: &Rc<Self>) {
        let from = {
            let m = self.map.borrow();
            m.selected.and_then(|s| m.tiles.get(s)).map(|t| t.rect)
        };
        if let Some(from) = from {
            self.zoom_map(from, false);
        }
    }

    fn refresh_map_info(&self) {
        let ui = self.ui.global::<Ui>();
        let m = self.map.borrow();
        ui.set_map_selected(m.selected.and_then(|s| i32::try_from(s).ok()).unwrap_or(-1));
        ui.set_map_hovered(m.hovered.and_then(|s| i32::try_from(s).ok()).unwrap_or(-1));
        let (name, detail, folder, real) = match m.selected.and_then(|s| m.node(s).map(|n| (s, n))) {
            Some((s, n)) => {
                let parent_size = m.owner(s).map_or(0, |o| o.size);
                let mut detail = tr!(
                    "{} · {} of this folder",
                    format::bytes(n.size),
                    format::percent(n.size, parent_size)
                );
                if n.is_folder() {
                    detail = tr!("{} · {}", detail, trn!("{n} item", "{n} items", n.children.len() as u64));
                }
                (
                    node_name(n),
                    detail,
                    n.is_folder() && !n.children.is_empty(),
                    !matches!(n.kind, NodeKind::OtherFiles(_)),
                )
            }
            None => match m.selected.and_then(|s| m.tiles.get(s).map(|t| (s, t))) {
                Some((sel, t)) => {
                    let Slot::Rest(count) = t.slot else { return };
                    (
                        trn!("{n} smaller item", "{n} smaller items", count as u64),
                        tr!("Too small to show one by one: {}", format::bytes(rest_bytes(&m, sel))),
                        false,
                        false,
                    )
                }
                // Nothing picked: the open folder, which the panel then acts on (not the top,
                // which is what's being mapped).
                None => match m.current() {
                    Some(n) if !m.path.is_empty() => (
                        node_name(n),
                        tr!(
                            "{} · {} · click a folder to open it",
                            format::bytes(n.size),
                            trn!("{n} item", "{n} items", n.children.len() as u64)
                        ),
                        false,
                        true,
                    ),
                    Some(n) => (
                        node_name(n),
                        tr!("{} · click a folder to open it", format::bytes(n.size)),
                        false,
                        false,
                    ),
                    None => (String::new(), String::new(), false, false),
                },
            },
        };
        ui.set_map_info_name(name.into());
        ui.set_map_info_detail(detail.into());
        ui.set_map_info_folder(folder);
        ui.set_map_info_real(real);
        // Mostly photos, video and music, or mostly PDFs: Specular or Pagebara opens it.
        let target =
            m.selected.and_then(|s| m.node(s)).or_else(|| if m.path.is_empty() { None } else { m.current() });
        let fit =
            target.and_then(|n| media_app(n).map(|(app, verb)| (app, verb, n.path.clone(), n.is_folder())));
        drop(m);
        ui.set_map_hint(match fit {
            Some((app, verb, path, folder)) => {
                // The name is on the card above: these stay short so the narrow panel fits them.
                let (title, text) = match (app, folder) {
                    (FamilyApp::Pagebara, true) => {
                        (tr!("Mostly PDFs"), tr!("Pagebara reads, signs and reorganises them."))
                    }
                    (_, true) => {
                        (tr!("Mostly photos and video"), tr!("Look through it in Specular before you clean."))
                    }
                    (_, false) => {
                        (tr!("Have a look first"), tr!("Open it in {} before you clean.", app.name()))
                    }
                };
                self.hint(app, title, text, verb, Some(&path))
            }
            None => AppHint::default(),
        });
    }
}

/// The app a map tile opens in: a video, picture, song or PDF itself, or a folder that is
/// mostly media (Specular) or mostly PDFs (Pagebara), by size. Looks at up to 20 000 items.
fn media_app(n: &Node) -> Option<(FamilyApp, Verb)> {
    if let NodeKind::File(ft) = n.kind {
        return family::for_file(&n.path, ft);
    }
    if !n.is_folder() || n.size == 0 {
        return None;
    }
    let (mut media, mut pdf, mut seen) = (0u64, 0u64, 0usize);
    let mut stack = vec![n];
    while let Some(node) = stack.pop() {
        seen += 1;
        if seen > 20_000 {
            break;
        }
        if let NodeKind::File(ft) = node.kind {
            match family::for_file(&node.path, ft) {
                Some((FamilyApp::Pagebara, _)) => pdf += node.size,
                Some(_) => media += node.size,
                None => {}
            }
        }
        stack.extend(node.children.iter());
    }
    if media * 2 >= n.size {
        Some((FamilyApp::Specular, Verb::View))
    } else if pdf * 2 >= n.size {
        Some((FamilyApp::Pagebara, Verb::Read))
    } else {
        None
    }
}

fn node_name(n: &Node) -> String {
    match n.kind {
        NodeKind::OtherFiles(count) => trn!("{n} other file", "{n} other files", count),
        _ => n.name.clone(),
    }
}

/// When a folder was measured: "just now", "5 min ago", "3 h ago", or in days and longer.
fn measured_ago(at: i64, now: i64) -> String {
    let secs = (now - at).max(0);
    match secs {
        0..60 => tr!("just now"),
        60..3_600 => trn!("{n} min ago", "{n} min ago", (secs / 60).unsigned_abs()),
        3_600..86_400 => trn!("{n} h ago", "{n} h ago", (secs / 3_600).unsigned_abs()),
        _ => format::ago(at, now).to_lowercase(),
    }
}

/// Where the map is kept: next to the settings (nowhere when they aren't saved).
fn map_file(prefs: Option<&Path>) -> Option<PathBuf> {
    prefs.and_then(Path::parent).map(|d| d.join(mapstore::FILE_NAME))
}

/// How long the map waits on an old folder before measuring it again.
const MAP_DWELL: Duration = Duration::from_millis(1500);
/// How long parts of a walk wait for others before they go on the map together.
const MAP_PARTS: Duration = Duration::from_millis(200);
/// How long tiles take to move to fresher sizes.
const MAP_MORPH: Duration = Duration::from_millis(300);

/// What a tile stands for, the same before and after fresher sizes: the item's path, or its
/// folder's for the "smaller items" entry (1) and for the tiles too small to draw (2).
fn tile_key(m: &MapState, i: usize) -> Option<(PathBuf, u8)> {
    match m.tiles.get(i)?.slot {
        Slot::Item(_) => {
            let n = m.node(i)?;
            Some((n.path.clone(), u8::from(n.is_rest())))
        }
        Slot::Rest(_) => Some((m.owner(i)?.path.clone(), 2)),
    }
}

/// Bytes of the items folded into tile `i` ("smaller items"): what its siblings don't cover.
fn rest_bytes(m: &MapState, i: usize) -> u64 {
    let Some(owner) = m.owner(i) else { return 0 };
    let inside = m.tiles.get(i).and_then(|t| t.inside);
    let shown: u64 = m
        .tiles
        .iter()
        .filter(|t| t.inside == inside)
        .filter_map(|t| if let Slot::Item(c) = t.slot { owner.children.get(c).map(|n| n.size) } else { None })
        .sum();
    owner.size.saturating_sub(shown)
}

fn kind_label(k: i32) -> String {
    match k {
        0 => tr!("Folders"),
        1 => tr!("Videos"),
        2 => tr!("Pictures"),
        3 => tr!("Music"),
        4 => tr!("Documents"),
        5 => tr!("Archives"),
        6 => tr!("Apps and VMs"),
        _ => tr!("Other"),
    }
}

fn root_label(path: &Path, layout: &spacebooster_core::find::Layout) -> String {
    if path == layout.home {
        tr!("Home")
    } else {
        path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
    }
}

/// Register (`on`) or remove the scheduled check. `self_command` starts this copy of
/// Spacebooster; without it there is nothing to schedule.
fn schedule_with(
    ctx: &FindContext,
    self_command: Option<&OsCommand>,
    flatpak: bool,
    on: bool,
) -> Result<Option<SchedulerKind>, String> {
    let mut scheduler = Scheduler::new(&ctx.layout, ctx.runner.as_ref());
    if flatpak {
        scheduler = scheduler.from_flatpak();
    }
    if on {
        let Some(app) = self_command else {
            return Err(tr!("this copy of Spacebooster can't be started by the system"));
        };
        scheduler.install(&watch::with_args(app, &["watch", "--once"])).map(Some)
    } else {
        scheduler.remove().map(|()| None)
    }
}

fn kind_text(kind: SchedulerKind) -> String {
    match kind {
        SchedulerKind::SystemdUser => tr!("Checks every hour with a systemd timer. Nothing keeps running."),
        SchedulerKind::XdgAutostart => tr!("Checks each time you sign in."),
        SchedulerKind::LaunchAgent => {
            tr!("Checks every hour with a macOS LaunchAgent. Nothing keeps running.")
        }
        SchedulerKind::TaskScheduler => tr!("Checks every hour with Task Scheduler. Nothing keeps running."),
    }
}

/// A folder's own name ("Pictures").
fn folder_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

fn drive_name(d: &DriveSpace) -> String {
    let mount = d.mount.display().to_string();
    if d.name.is_empty() || d.name == "fake" || d.name.starts_with("/dev/") {
        mount
    } else {
        format!("{} ({mount})", d.name)
    }
}

fn section_text(s: Section) -> (String, String) {
    match s {
        Section::Caches => {
            (tr!("Browser and app caches"), tr!("Web caches, chat app caches and game launcher leftovers."))
        }
        Section::System => {
            (tr!("System leftovers"), tr!("Temporary files, logs, crash reports and package caches."))
        }
        Section::Downloads => {
            (tr!("Downloads"), tr!("Installers you already used, disk images and unfinished downloads."))
        }
        Section::Trash => (tr!("Trash"), tr!("What's in the Trash on each drive.")),
        Section::Apps => {
            (tr!("Apps you don't use"), tr!("Apps not opened for months, and leftovers of removed apps."))
        }
        Section::Large => (tr!("Large files"), tr!("Your biggest files, by type.")),
        Section::Duplicates => (tr!("Duplicates"), tr!("Files that are exactly the same.")),
        Section::Cloud => (tr!("Cloud files"), tr!("Synced files you can keep online only.")),
        Section::Screenshots => {
            (tr!("Screenshots"), tr!("Screenshots and screen recordings where the system saves them."))
        }
        Section::Backups => (tr!("Phone backups"), tr!("Backups of iPhones and iPads on this computer.")),
        Section::Games => (tr!("Games"), tr!("Installed games, by when you last played them.")),
        Section::Models => {
            (tr!("AI models"), tr!("Models downloaded by Ollama, LM Studio, Hugging Face and others."))
        }
        Section::Containers => {
            (tr!("Containers"), tr!("Docker images, containers, volumes and build cache."))
        }
        Section::Vms => {
            (tr!("Virtual machines"), tr!("Parallels, UTM, VMware, VirtualBox and Lima machines."))
        }
        Section::Video => (
            tr!("Video"),
            tr!("Final Cut Pro, Premiere, After Effects and Resolve files, and old OBS recordings."),
        ),
        Section::Photos => {
            (tr!("Photos"), tr!("Lightroom and Capture One previews and caches, and RAW+JPEG pairs."))
        }
        Section::Music => (tr!("Music"), tr!("Sound libraries, Ableton's cache and project backups.")),
        Section::Developer
        | Section::Simulators
        | Section::Builds
        | Section::Packages
        | Section::Toolchains => (tr!("Developer mode"), String::new()),
    }
}

fn load_sessions() -> Result<Sessions, String> {
    let conn = db::open().map_err(|e| format!("{e:#}"))?;
    let list = quarantine::list_sessions(&conn, false).map_err(|e| format!("{e:#}"))?;
    let entries = history::load_all();
    let cleaned: Vec<_> = entries.iter().filter(|e| e.bytes_cleaned_this_session > 0).collect();
    Ok(Sessions {
        list,
        times: cleaned.iter().map(|e| e.timestamp).collect(),
        lifetime: history::lifetime_reclaimed(),
        cleanups: cleaned.len() as u64,
        since: cleaned.iter().map(|e| e.timestamp).min(),
    })
}

/// Restore a whole session. Something new where an item was is never overwritten: the item
/// comes back beside it with `.restored` added.
fn restore_session(id: &str) -> Result<(u64, usize, usize), String> {
    let mut conn = db::open().map_err(|e| format!("{e:#}"))?;
    let outcomes =
        quarantine::restore_session(&mut conn, id, RestoreStrategy::Rename).map_err(|e| format!("{e:#}"))?;
    let (mut bytes, mut restored, mut renamed) = (0, 0, 0);
    for o in &outcomes {
        if let RestoreOutcome::Restored { to, bytes: b } = o {
            bytes += b;
            restored += 1;
            if to.extension().is_some_and(|e| e == "restored") {
                renamed += 1;
            }
        }
    }
    Ok((bytes, restored, renamed))
}

fn history_entry(
    home: &Path,
    findings: &[Finding],
    report: &ExecReport,
    reclaimable: u64,
) -> history::HistoryEntry {
    let mut by_category = std::collections::BTreeMap::new();
    for o in &report.outcomes {
        let (ExecStatus::Done { bytes } | ExecStatus::Partial { bytes, .. }) = o.status else { continue };
        let key = findings
            .iter()
            .find(|f| f.id == o.finding_id)
            .map_or("other", |f| f.id.split('.').next().unwrap_or("other"))
            .to_string();
        *by_category.entry(key).or_insert(0) += bytes;
    }
    history::HistoryEntry {
        timestamp: spacebooster_core::find::fsinfo::now_secs(),
        root: home.to_path_buf(),
        total_reclaimable: reclaimable,
        by_category,
        top_targets: Vec::new(),
        bytes_cleaned_this_session: report.freed_bytes,
    }
}

/// Goals that open a page of their own rather than the goal screen.
/// A chip of "What do you use this computer for?".
fn use_label(a: Area) -> String {
    match a {
        Area::Video => tr!("Video"),
        Area::Games => tr!("Games"),
        Area::Photos => tr!("Photos"),
        Area::Music => tr!("Music"),
        Area::Ai => tr!("AI"),
        Area::Developer => tr!("Coding"),
        _ => i18n::render(&a.title()),
    }
}

/// Which safe picks Select recommended puts in the bag.
#[derive(Clone, Copy)]
enum Pick {
    All,
    Goal(&'static Goal),
    Area(Area),
}

const SIDE_PAGES: [(&str, Page); 2] = [("duplicates", Page::Duplicates), ("large", Page::Large)];

/// Review shows its sort and search from this many items on.
const REVIEW_TOOLS_FROM: u64 = 15;

/// What the app does once its window is up.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OnStart {
    Nothing,
    Find,
    Welcome,
}

/// macOS's Privacy & Security → Full Disk Access pane.
const DISK_ACCESS_SETTINGS: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";
