//! The app on a fake system: `cargo run -p spacebooster-ui --example demo`.
//!
//! Everything it shows comes from the testkit's fake home (a temporary folder laid out like
//! Linux, Windows or macOS) and a scripted fake runner: it never looks at, cleans or opens
//! anything on the real system, and its quarantine and settings live in a temporary folder.
//!
//! - `SPACEBOOSTER_DEMO_THEME=light|dark`, `SPACEBOOSTER_DEMO_LANG=de|es|fr|nl|en`,
//!   `SPACEBOOSTER_DEMO_OS=linux|windows|macos`, `SPACEBOOSTER_DEMO_PAGE=<page>`.
//! - `SPACEBOOSTER_DEMO_SNAPSHOT=<dir>` saves a window-only snapshot of every screen in both
//!   themes as PNG files in `<dir>`, then quits. Snapshots come from the window's own renderer
//!   (`Window::take_snapshot`), never from the screen.
//! - `SPACEBOOSTER_TIMING=1` reports the time to the first frame.
//! - `SPACEBOOSTER_DEMO_STARTUP=1` measures startup as the real app starts: an empty fake home,
//!   from `main` to the window's first frame, printed in milliseconds; then it quits.

#![allow(clippy::print_stdout, reason = "a demo reporting where it saved things")]
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "drawing the demo's pictures in floating point"
)]

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use image::{Rgb, RgbImage};
use slint::ComponentHandle as _;
use spacebooster_core::{
    find::{
        ExecOptions, FindContext, TargetOs, execute, find_all,
        runner::{CmdOutput, DriveSpace},
    },
    watch::WatchSettings,
};
use spacebooster_testkit::{FakeSystem, IsolatedHome, fixture_options, fixtures};
use spacebooster_ui::{
    App, Options, Page,
    gpu::GpuSetup,
    prefs::ThemeChoice,
    specular::{Handoff, Specular},
    timing,
};
use spacebooster_ui_markup::Ui;

const GB: u64 = 1_000_000_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    timing::launched(Instant::now());
    let gpu = GpuSetup::start();
    if std::env::var_os("SPACEBOOSTER_DEMO_STARTUP").is_some() {
        return startup(gpu);
    }

    // The fake system and its state folder; both are deleted when the demo ends.
    let state = IsolatedHome::new();
    let os = match std::env::var("SPACEBOOSTER_DEMO_OS").as_deref() {
        Ok("windows") => TargetOs::Windows,
        Ok("macos") => TargetOs::MacOs,
        _ => TargetOs::Linux,
    };
    let mut fs = FakeSystem::new(os);
    fixtures::downloads(&fs);
    fixtures::trash(&mut fs);
    fixtures::app_caches(&fs);
    let runner = fixtures::system_junk(&fs);
    fixtures::apps(&fs);
    fixtures::large_files(&fs);
    fixtures::duplicates(&fs);
    fixtures::cloud(&fs);
    extras(&fs);
    let runner = runner
        .with_trash_dir(fs.root().join("fake-trash"))
        .respond("xdg-open", CmdOutput::ok(""))
        .with_drive(DriveSpace {
            mount: PathBuf::from("/"),
            name: "System".into(),
            total_bytes: 512 * GB,
            free_bytes: 61 * GB,
            removable: false,
        })
        .with_drive(DriveSpace {
            mount: PathBuf::from("/media/alice/Backup"),
            name: "Backup".into(),
            total_bytes: 2_000 * GB,
            free_bytes: 140 * GB,
            removable: true,
        });
    let ctx = Arc::new(FindContext::new(fs.layout.clone(), Arc::new(runner)));

    // One earlier clean, so Quarantine and the recap have something to show.
    earlier_clean(&ctx);

    gpu.select_renderer()?;
    let app = Rc::new(App::new(Options {
        ctx: Arc::clone(&ctx),
        find: fixture_options(),
        developer_source: None,
        prefs_path: None,
        self_command: Some(spacebooster_core::find::model::OsCommand::new("spacebooster", &[])),
        flatpak: false,
    })?);
    let theme = match std::env::var("SPACEBOOSTER_DEMO_THEME").as_deref() {
        Ok("dark") => ThemeChoice::Dark,
        Ok("light") => ThemeChoice::Light,
        _ => ThemeChoice::System,
    };
    app.set_theme(theme);
    app.set_language(std::env::var("SPACEBOOSTER_DEMO_LANG").ok().as_deref());
    app.show()?;
    app.start();
    let home = fs.home().to_path_buf();
    let a = Rc::clone(&app);
    // Snapshots first catch Missions before the search, once the window is up.
    let start = if std::env::var_os("SPACEBOOSTER_DEMO_SNAPSHOT").is_some() { 900 } else { 300 };
    slint::Timer::single_shot(Duration::from_millis(start), move || a.find());
    if let Some(page) = std::env::var("SPACEBOOSTER_DEMO_PAGE").ok().as_deref().and_then(page_named) {
        let a = Rc::clone(&app);
        let home = home.clone();
        slint::Timer::single_shot(Duration::from_millis(1200), move || {
            if page == Page::Map {
                a.map_folder(&home);
            } else {
                a.go(page);
            }
        });
    }
    if let Some(dir) = std::env::var_os("SPACEBOOSTER_DEMO_SNAPSHOT") {
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir)?;
        snapshots(&app, dir, &home);
    }
    slint::run_event_loop()?;
    drop(app);
    drop(fs);
    drop(state);
    Ok(())
}

/// From `main` to the first frame of the window on an empty fake home, as the app starts.
fn startup(gpu: GpuSetup) -> Result<(), Box<dyn std::error::Error>> {
    let state = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Linux);
    let runner = spacebooster_core::find::FakeRunner::new().with_drive(DriveSpace {
        mount: PathBuf::from("/"),
        name: "System".into(),
        total_bytes: 512 * GB,
        free_bytes: 61 * GB,
        removable: false,
    });
    let ctx = Arc::new(FindContext::new(fs.layout.clone(), Arc::new(runner)));
    let renderer = gpu.select_renderer()?;
    let app = App::new(Options {
        ctx,
        find: fixture_options(),
        developer_source: None,
        prefs_path: None,
        self_command: None,
        flatpak: false,
    })?;
    app.show()?;
    let poll = slint::Timer::default();
    let started = Instant::now();
    poll.start(slint::TimerMode::Repeated, Duration::from_millis(2), move || {
        if let Some(t) = timing::first_frame() {
            println!("first frame after {:.1} ms ({renderer})", t.as_secs_f64() * 1000.0);
            let _ = slint::quit_event_loop();
        } else if started.elapsed() > Duration::from_secs(5) {
            println!("no frame reported ({renderer})");
            let _ = slint::quit_event_loop();
        }
    });
    slint::run_event_loop()?;
    drop(app);
    drop(fs);
    drop(state);
    Ok(())
}

fn page_named(name: &str) -> Option<Page> {
    Some(match name {
        "home" => Page::Home,
        "review" | "results" => Page::Review,
        "duplicates" => Page::Duplicates,
        "large" => Page::Large,
        "map" => Page::Map,
        "quarantine" => Page::Quarantine,
        "trophies" => Page::Trophies,
        "settings" => Page::Settings,
        _ => return None,
    })
}

/// Pictures (so duplicates have real previews) and a folder tree for the space map.
fn extras(fs: &FakeSystem) {
    let pictures = &fs.layout.pictures;
    let downloads = &fs.layout.downloads;
    let desktop = fs.home().join("Desktop");
    for (i, (name, hue)) in
        [("lake.png", 0u8), ("mountains.png", 1), ("city-night.png", 2)].iter().enumerate()
    {
        let img = picture(*hue);
        let original = pictures.join(name);
        let _ = img.save(&original);
        fs.age(&original, 400 + i as u64 * 30);
        let copy = downloads.join(format!("IMG_20{}{}.png", 23 + i, 1));
        let _ = std::fs::copy(&original, &copy);
        if i == 0 {
            let _ = std::fs::create_dir_all(&desktop);
            let _ = std::fs::copy(&original, desktop.join("lake (copy).png"));
        }
    }
    // A home with folders of different weights.
    let h = fs.home();
    for (path, kib) in [
        ("Projects/website/node_modules/react/index.js", 900),
        ("Projects/website/build/app.js", 600),
        ("Projects/game/assets/music.ogg", 2_400),
        ("Projects/game/assets/sprites.png", 700),
        ("Music/album/01.flac", 3_200),
        ("Music/album/02.flac", 2_900),
        ("Music/album/03.flac", 2_600),
        ("Documents/taxes/2023.pdf", 420),
        ("Documents/letters/notes.odt", 160),
        ("Videos/clips/birthday.mp4", 3_600),
        // A long name with no spaces, as downloaded videos have: the map's card cuts it off.
        (
            "Videos/Family.Holiday.Trip.2019.Dubrovnik.Split.Hvar.Island.Hopping.4K.HDR.Drone.Footage/day1.mp4",
            9_000,
        ),
        ("Archive/backup-2022.tar.gz", 2_200),
    ] {
        fs.file(&h.join(path), kib * 1024);
    }
}

/// A gradient landscape with a sun: enough detail to tell the copies apart from other sets.
fn picture(hue: u8) -> RgbImage {
    let (w, h) = (480u32, 320u32);
    RgbImage::from_fn(w, h, |x, y| {
        // A little grain, as photos have (and so the files are big enough to count).
        let grain = ((x.wrapping_mul(7_919) ^ y.wrapping_mul(104_729)).wrapping_mul(2_654_435_761) >> 27)
            as f32
            - 16.0;
        let t = y as f32 / h as f32;
        let sky = match hue {
            0 => [70.0 + 120.0 * t, 140.0 + 80.0 * t, 220.0],
            1 => [230.0, 150.0 + 60.0 * t, 90.0 + 80.0 * t],
            _ => [20.0 + 40.0 * t, 20.0 + 30.0 * t, 60.0 + 70.0 * t],
        };
        let ground = y > h * 2 / 3 + (x as f32 / 18.0).sin().abs() as u32 * 12;
        let (sx, sy) = (w as f32 * 0.72, h as f32 * 0.3);
        let sun = ((x as f32 - sx).powi(2) + (y as f32 - sy).powi(2)).sqrt() < 26.0;
        let px = if sun {
            [255.0, 226.0, 120.0]
        } else if ground {
            [40.0 + 30.0 * f32::from(hue), 90.0, 60.0]
        } else {
            sky
        };
        Rgb(px.map(|v| (v + grain).clamp(0.0, 255.0) as u8))
    })
}

/// Clean the browser cache fixture into the (temporary) quarantine, as if done last week.
fn earlier_clean(ctx: &Arc<FindContext>) {
    let found = find_all(Arc::clone(ctx), fixture_options());
    let picked: Vec<_> =
        found.groups.iter().filter(|g| g.id == "caches.games").flat_map(|g| &g.items).collect();
    if let Ok(report) = execute(ctx, &picked, &ExecOptions { tag: None, ..ExecOptions::default() })
        && report.freed_bytes > 0
    {
        spacebooster_core::history::append(&spacebooster_core::history::HistoryEntry {
            timestamp: ctx.now - 9 * 86_400,
            root: ctx.layout.home.clone(),
            total_reclaimable: report.freed_bytes,
            by_category: std::collections::BTreeMap::new(),
            top_targets: Vec::new(),
            bytes_cleaned_this_session: 3_400_000_000,
        });
    }
}

/// Save each screen in both themes, then quit.
type Step = Box<dyn FnOnce(&App, &Path)>;

/// The Arcade screens past Missions: a mission, a filled bag, the results after a clean, and
/// the Safety net's delete dialog.
fn arcade_steps(steps: &mut Vec<(u64, Step)>) {
    steps.push((100, Box::new(|app, _| app.open_goal("downloads"))));
    steps.push((500, Box::new(|app, dir| save(app, dir, "goal"))));
    steps.push((
        100,
        Box::new(|app, _| {
            let ui = app.window().global::<Ui>();
            ui.invoke_select_recommended();
            app.go(Page::Review);
        }),
    ));
    steps.push((600, Box::new(|app, dir| save(app, dir, "bag"))));
    steps.push((
        100,
        Box::new(|app, _| {
            let ui = app.window().global::<Ui>();
            ui.set_results_amount("4.2 GB".into());
            ui.set_results_stars(2);
            ui.set_results_count("14".into());
            ui.set_results_count_label("things cleaned".into());
            ui.set_results_xp("+42".into());
            ui.set_results_free("65.2 GB".into());
            ui.set_results_level(2);
            ui.set_results_rank("Tidier".into());
            ui.set_results_progress("12 / 150 XP".into());
            ui.set_results_fraction(0.08);
            ui.set_results_up(true);
            ui.set_results_open(true);
            app.celebrate();
        }),
    ));
    steps.push((1_400, Box::new(|app, dir| save(app, dir, "results"))));
    steps.push((
        100,
        Box::new(|app, _| {
            let ui = app.window().global::<Ui>();
            ui.set_results_open(false);
            app.go(Page::Quarantine);
            // As if Zynk were installed: its card restores the session and opens Zynk.
            app.set_family(spacebooster_ui::family::Family {
                installed: vec![(
                    spacebooster_ui::family::App::Zynk,
                    spacebooster_ui::family::Install::Program("zynk".into()),
                )],
            });
            if let Some(s) = slint::Model::row_data(&ui.get_sessions(), 0) {
                ui.invoke_purge_session(s.id);
            }
        }),
    ));
    steps.push((500, Box::new(|app, dir| save(app, dir, "delete-dialog"))));
    steps.push((
        100,
        Box::new(|app, _| {
            let ui = app.window().global::<Ui>();
            ui.invoke_cancel_purge();
            ui.invoke_review_clear();
        }),
    ));
}

fn snapshots(app: &Rc<App>, dir: PathBuf, home: &Path) {
    let mut steps: Vec<(u64, Step)> = Vec::new();
    // Missions before the search (it starts at 900 ms) and while it runs, then wait for it.
    steps.push((700, Box::new(|app, dir| save(app, dir, "home-start"))));
    steps.push((300, Box::new(|app, dir| save(app, dir, "home-scan"))));
    steps.push((2_100, Box::new(|_, _| {})));
    // The whole board, tall.
    steps.push((
        100,
        Box::new(|app, _| {
            slint::ComponentHandle::window(app.window()).set_size(slint::LogicalSize::new(1180.0, 1700.0));
        }),
    ));
    steps.push((400, Box::new(|app, dir| save(app, dir, "home-board"))));
    arcade_steps(&mut steps);
    steps.push((
        100,
        Box::new(|app, _| {
            slint::ComponentHandle::window(app.window()).set_size(slint::LogicalSize::new(1180.0, 780.0));
        }),
    ));
    for theme in [ThemeChoice::Light, ThemeChoice::Dark] {
        let name = if theme == ThemeChoice::Light { "light" } else { "dark" };
        steps.push((200, Box::new(move |app, _| app.set_theme(theme))));
        for (page, label) in [
            (Page::Home, "home"),
            (Page::Review, "review"),
            (Page::Duplicates, "duplicates"),
            (Page::Large, "large"),
            (Page::Quarantine, "quarantine"),
            (Page::Trophies, "trophies"),
            (Page::Settings, "settings"),
        ] {
            steps.push((900, Box::new(move |app, _| app.go(page))));
            steps.push((100, Box::new(move |app, dir| save(app, dir, &format!("{label}-{name}")))));
        }
        // Reminders switched on (an autostart entry in the fake home) and the whole Settings page.
        steps.push((
            300,
            Box::new(|app, _| {
                app.set_watch_now(WatchSettings {
                    low_space: true,
                    monthly: true,
                    ..WatchSettings::default()
                });
                slint::ComponentHandle::window(app.window())
                    .set_size(slint::LogicalSize::new(1180.0, 1900.0));
            }),
        ));
        steps.push((400, Box::new(move |app, dir| save(app, dir, &format!("settings-reminders-{name}")))));
        // Specular installed: the hand-off for similar photos (set after the page's own detection).
        steps.push((
            300,
            Box::new(|app, _| {
                app.set_watch_now(WatchSettings::default());
                slint::ComponentHandle::window(app.window()).set_size(slint::LogicalSize::new(1180.0, 780.0));
                app.go(Page::Duplicates);
            }),
        ));
        steps.push((
            600,
            Box::new(|app, _| {
                app.set_handoff(Handoff { specular: Some(Specular::Program("specular".into())) }, Vec::new());
            }),
        ));
        steps.push((200, Box::new(move |app, dir| save(app, dir, &format!("duplicates-specular-{name}")))));
        steps.push((100, Box::new(|app, _| app.set_handoff(Handoff::default(), Vec::new()))));
        let h = home.to_path_buf();
        steps.push((1_500, Box::new(move |app, _| app.map_folder(&h))));
        steps.push((200, Box::new(|app, _| app.map_select(1))));
        steps.push((100, Box::new(move |app, dir| save(app, dir, &format!("map-{name}")))));
        steps.push((
            600,
            Box::new(|app, _| {
                app.go(Page::Review);
                app.set_expanded("caches.browsers", true);
                app.set_expanded("trash", true);
            }),
        ));
        steps.push((100, Box::new(move |app, dir| save(app, dir, &format!("review-{name}")))));
        steps.push((
            300,
            Box::new(|app, _| app.show_undo("Moved 1.2 GB to quarantine. You can undo this for 30 days.")),
        ));
        steps.push((100, Box::new(move |app, dir| save(app, dir, &format!("undo-{name}")))));
        steps.push((
            100,
            Box::new(|app, _| {
                app.hide_undo();
                app.set_expanded("caches.browsers", false);
                app.set_expanded("trash", false);
            }),
        ));
    }
    steps.push((
        100,
        Box::new(|_, _| {
            let _ = slint::quit_event_loop();
        }),
    ));
    run_steps(Rc::clone(app), Rc::new(dir), Rc::new(RefCell::new(steps.into_iter())));
}

fn run_steps<I>(app: Rc<App>, dir: Rc<PathBuf>, steps: Rc<RefCell<I>>)
where
    I: Iterator<Item = (u64, Box<dyn FnOnce(&App, &Path)>)> + 'static,
{
    let next = steps.borrow_mut().next();
    let Some((wait, step)) = next else { return };
    slint::Timer::single_shot(Duration::from_millis(wait), move || {
        step(&app, &dir);
        run_steps(app, dir, steps);
    });
}

fn save(app: &App, dir: &Path, name: &str) {
    let Some(shot) = app.snapshot() else {
        eprintln!("no snapshot of {name}");
        return;
    };
    let img = image::RgbaImage::from_raw(shot.width(), shot.height(), shot.as_bytes().to_vec());
    // Other languages get their code in front, so English snapshots keep their names.
    let lang = std::env::var("SPACEBOOSTER_DEMO_LANG").ok().filter(|l| l != "en");
    let path = dir.join(lang.map_or_else(|| format!("{name}.png"), |l| format!("{l}-{name}.png")));
    match img.map(|i| i.save(&path)) {
        Some(Ok(())) => println!("{}", path.display()),
        _ => eprintln!("couldn't save {}", path.display()),
    }
}
