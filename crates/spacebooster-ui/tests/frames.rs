//! Frame checks without a display, on Slint's software renderer: an idle window draws nothing,
//! the first frame comes quickly, and the space map stays cheap to draw however many files a
//! folder holds.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use std::{
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use slint::{
    ComponentHandle, PhysicalSize, PlatformError,
    platform::{
        Platform, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
    },
};
use spacebooster_core::find::{FakeRunner, FindContext, Layout, TargetOs, model::FileType};
use spacebooster_testkit::fixture_options;
use spacebooster_ui::{
    App, Options, Page,
    spacetree::{Node, NodeKind},
};

const SIZE: PhysicalSize = PhysicalSize::new(1280, 820);

/// CPU time from building the window to its first frame. Debug builds run the generated UI
/// code unoptimised; the release figure is the one that matters (`cargo test --release`).
const FIRST_FRAME: Duration =
    if cfg!(debug_assertions) { Duration::from_millis(600) } else { Duration::from_millis(120) };

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(Rc::clone(&self.0) as Rc<dyn WindowAdapter>)
    }
}

fn headless() -> Rc<MinimalSoftwareWindow> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    window.set_size(SIZE);
    slint::platform::set_platform(Box::new(Headless(Rc::clone(&window)))).unwrap();
    window
}

/// Draw if anything asked for a frame; true if it did.
fn frame(window: &MinimalSoftwareWindow, pixels: &mut [PremultipliedRgbaColor]) -> bool {
    slint::platform::update_timers_and_animations();
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, SIZE.width as usize);
    })
}

fn cpu() -> Option<Duration> {
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").ok()?;
    Some(Duration::from_nanos(stat.split_whitespace().next()?.parse().ok()?))
}

/// An app on an empty fake system: no files, a runner that answers nothing.
fn app() -> (App, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let layout = Layout::fake(TargetOs::Linux, dir.path());
    let ctx = Arc::new(FindContext::new(layout, Arc::new(FakeRunner::new())));
    let app = App::new(Options {
        ctx,
        find: fixture_options(),
        developer_source: None,
        prefs_path: None,
        self_command: None,
        flatpak: false,
    })
    .unwrap();
    (app, dir)
}

/// One test, so the three checks share the thread's platform.
#[test]
fn frames() {
    let window = headless();
    let mut pixels = vec![PremultipliedRgbaColor::default(); (SIZE.width * SIZE.height) as usize];

    // First frame.
    let (wall, cpu_at) = (Instant::now(), cpu());
    let (app, _dir) = app();
    app.show().unwrap();
    assert!(frame(&window, &mut pixels), "no first frame");
    let took = cpu_at.zip(cpu()).map_or_else(|| wall.elapsed(), |(a, b)| b.saturating_sub(a));
    eprintln!("first frame: {took:?} CPU, {:?} wall", wall.elapsed());
    assert!(took < FIRST_FRAME, "first frame took {took:?} of CPU, over {FIRST_FRAME:?}");

    // Idle: nothing redraws.
    let until = Instant::now() + Duration::from_secs(2);
    let mut frames = 0;
    while Instant::now() < until {
        frames += u32::from(frame(&window, &mut pixels));
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(frames, 0, "an idle window drew {frames} frames in 2 s");
    // The check can see frames: a change is drawn.
    app.go(Page::Settings);
    assert!(frame(&window, &mut pixels), "a change wasn't drawn");
    let mut settle = 0;
    while frame(&window, &mut pixels) && settle < 100 {
        settle += 1;
        thread::sleep(Duration::from_millis(20));
    }
    assert!(settle < 100, "the window never settled");

    // The space map with 5,000 files in one folder: tiles are capped, and a frame stays cheap.
    let children: Vec<Node> = (0..5_000u64)
        .map(|i| Node {
            name: format!("file-{i}.bin"),
            path: PathBuf::from(format!("/big/file-{i}.bin")),
            size: 1_000 + (i * 7_919) % 1_000_003,
            kind: NodeKind::File(if i % 3 == 0 { FileType::Video } else { FileType::Other }),
            children: Vec::new(),
            measured: 0,
        })
        .collect();
    let mut children = children;
    children.sort_by_key(|c| std::cmp::Reverse(c.size));
    let size = children.iter().map(|c| c.size).sum();
    let tree = Node {
        name: "big".into(),
        path: PathBuf::from("/big"),
        size,
        kind: NodeKind::Folder,
        children,
        measured: 1,
    };
    let started = Instant::now();
    app.show_map(PathBuf::from("/big"), Some(tree));
    // The map learns its size from the first layout, then lays out its tiles.
    frame(&window, &mut pixels);
    frame(&window, &mut pixels);
    let layout = started.elapsed();
    let tiles = slint::Model::row_count(&app.window().global::<spacebooster_ui_markup::Ui>().get_tiles());
    assert!(tiles > 50 && tiles <= spacebooster_ui::map::MAX_TILES, "{tiles} tiles");
    // Redraw the whole map a few times, as hovering does.
    let mut worst = Duration::ZERO;
    for i in 0..5 {
        app.map_select(i);
        window.request_redraw();
        let t = Instant::now();
        frame(&window, &mut pixels);
        worst = worst.max(t.elapsed());
    }
    eprintln!("space map: 5,000 files → {tiles} tiles; shown in {layout:?}, worst full frame {worst:?}");
    let budget = if cfg!(debug_assertions) { Duration::from_millis(400) } else { Duration::from_millis(16) };
    assert!(worst < budget, "a space map frame took {worst:?}, over {budget:?}");
}
