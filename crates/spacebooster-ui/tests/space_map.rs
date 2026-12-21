//! The space map, remembered: a folder measured once opens at once afterwards, even in a new
//! run; an old one is shown at once and measured again after a short stay; Refresh measures
//! now; a folder known only by its size is measured when opened, and the walk stops when the
//! map moves away from it.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use slint::ComponentHandle;
use spacebooster_core::find::{FakeRunner, FindContext, TargetOs, runner::Runner};
use spacebooster_testkit::{FakeSystem, IsolatedHome, fixture_options};
use spacebooster_ui::{
    App, Options,
    mapstore::{self, Store},
    spacetree::{self, Node},
};
use spacebooster_ui_markup::Ui;

struct World {
    _state: IsolatedHome,
    fs: FakeSystem,
    prefs: tempfile::TempDir,
}

fn world() -> World {
    i_slint_backend_testing::init_no_event_loop();
    let state = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Linux);
    let h = fs.home().to_path_buf();
    fs.file(&h.join("Videos/movie.mkv"), 3 << 20);
    fs.file(&h.join("Videos/clip.mp4"), 3 << 19);
    fs.file(&h.join("Documents/report.pdf"), 5 << 18);
    fs.file(&h.join("Pictures/one.raw"), 600 << 10);
    fs.file(&h.join("notes.txt"), 10 << 10);
    World { _state: state, fs, prefs: tempfile::tempdir().unwrap() }
}

fn app(w: &World) -> App {
    let runner: Arc<dyn Runner> = Arc::new(FakeRunner::new());
    let app = App::new(Options {
        ctx: Arc::new(FindContext::new(w.fs.layout.clone(), runner)),
        find: fixture_options(),
        developer_source: None,
        prefs_path: Some(w.prefs.path().join("prefs.toml")),
        self_command: None,
        flatpak: false,
    })
    .unwrap();
    app.show().unwrap();
    app.window().global::<Ui>().invoke_map_resized(900.0, 600.0);
    app
}

fn saved_file(w: &World) -> PathBuf {
    w.prefs.path().join(mapstore::FILE_NAME)
}

/// The map is written out on a helper thread: wait for it.
fn wait_saved(w: &World, want: impl Fn(&Store) -> bool) -> Store {
    let start = Instant::now();
    loop {
        let s = Store::load(&saved_file(w));
        if want(&s) {
            return s;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "the map was never saved");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn names(n: &Node) -> Vec<String> {
    n.children.iter().map(|c| c.name.clone()).collect()
}

#[test]
fn a_map_measured_once_opens_at_once_even_in_a_new_run() {
    let w = world();
    let home = w.fs.home().to_path_buf();
    let first = app(&w);
    first.map_folder(&home);
    // Nothing known yet: measuring starts straight away, no waiting.
    assert!(first.map_busy());
    assert!(!first.map_waiting());
    assert!(first.map_status().starts_with("Measuring"), "{}", first.map_status());
    first.map_walk_now();
    assert!(!first.map_busy());
    let shown = first.map_current().expect("home on the map");
    assert!(shown.is_known());
    assert!(names(&shown).contains(&"Videos".to_string()), "{:?}", names(&shown));
    assert!(first.map_status().contains("measured just now"), "{}", first.map_status());
    let saved = wait_saved(&w, |s| s.get(&home).is_some_and(Node::is_known));
    assert_eq!(saved.get(&home).map(|n| n.size), Some(shown.size));
    drop(first);

    // A new run: shown at once from what was kept, nothing measured, nothing waiting.
    let second = app(&w);
    second.map_folder(&home);
    assert!(!second.map_busy());
    assert!(!second.map_waiting(), "fresh: no stay needed");
    assert_eq!(second.map_current().map(|n| n.size), Some(shown.size));
    assert!(second.map_tile("Videos").is_some(), "its tiles are drawn");
    // A folder inside it opens from the same kept map.
    second
        .window()
        .global::<Ui>()
        .invoke_map_pick_root(home.join("Videos").to_string_lossy().as_ref().into());
    assert!(!second.map_busy());
    assert!(second.map_tile("movie.mkv").is_some());
}

/// Make a kept tree look measured at `at`.
fn age(n: &mut Node, at: i64) {
    if n.measured > 0 {
        n.measured = at;
    }
    for c in &mut n.children {
        age(c, at);
    }
}

#[test]
fn an_old_map_shows_at_once_and_is_measured_after_a_short_stay() {
    let w = world();
    let home = w.fs.home().to_path_buf();
    // What a run an hour ago kept.
    let mut tree =
        spacetree::scan(&home, &std::sync::atomic::AtomicBool::default(), &spacetree::Progress::default())
            .unwrap();
    let hour_ago = spacetree::now() - 3_600;
    age(&mut tree, hour_ago);
    Store { trees: vec![tree.clone()] }.save(&saved_file(&w)).unwrap();

    let app = app(&w);
    app.map_folder(&home);
    assert_eq!(app.map_current().map(|n| n.size), Some(tree.size), "shown at once");
    assert!(app.map_tile("Videos").is_some());
    assert!(app.map_status().contains("measured 1 h ago"), "{}", app.map_status());
    assert!(!app.map_busy());
    assert!(app.map_waiting(), "waiting out the stay");
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1_000));
    assert!(!app.map_busy(), "not before 1.5 s");
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(600));
    assert!(app.map_busy(), "measured after the stay");
    assert!(
        app.map_status().starts_with("Updating"),
        "the old map stays while it updates: {}",
        app.map_status()
    );
    app.map_walk_now();
    assert!(app.map_status().contains("measured just now"), "{}", app.map_status());
    let saved = wait_saved(&w, |s| s.get(&home).is_some_and(|n| n.measured > hour_ago));
    assert!(saved.get(&home).is_some_and(|n| !mapstore::is_stale(n, spacetree::now())));
}

#[test]
fn refresh_measures_now_and_a_folder_known_by_size_is_measured_when_opened() {
    let w = world();
    let home = w.fs.home().to_path_buf();
    let app = app(&w);
    app.map_folder(&home);
    app.map_walk_now();
    assert!(!app.map_busy());
    // Refresh: measured again now, without waiting.
    app.window().global::<Ui>().invoke_map_refresh();
    assert!(app.map_busy());
    assert!(!app.window().global::<Ui>().get_map_can_refresh(), "not twice at once");
    app.map_walk_now();
    assert!(app.window().global::<Ui>().get_map_can_refresh());

    // Pictures is under the 1 MB a folder needs to keep its contents: known by size only.
    let pictures = app.map_current().and_then(|h| h.children.iter().find(|c| c.name == "Pictures").cloned());
    let pictures = pictures.expect("Pictures listed");
    assert!(!pictures.is_known() && pictures.can_open(), "{pictures:?}");
    app.map_open_tile(app.map_tile("Pictures").expect("a Pictures tile"));
    assert_eq!(app.map_current().map(|n| n.name), Some("Pictures".to_string()));
    assert!(app.map_busy(), "measured as soon as it's opened");
    assert!(!app.map_waiting());
    // Back up before it's done: its walk stops.
    app.window().global::<Ui>().invoke_map_up();
    assert!(!app.map_busy(), "the walk of a folder left behind stops");
    // In again, measured this time.
    app.map_open_tile(app.map_tile("Pictures").unwrap());
    app.map_walk_now();
    let inside = app.map_current().unwrap();
    assert!(inside.is_known());
    assert_eq!(names(&inside), ["one.raw"]);
    assert!(app.map_tile("one.raw").is_some());
    // Kept with home, in the same tree.
    let saved = wait_saved(&w, |s| s.get(&home.join("Pictures")).is_some_and(Node::is_known));
    assert_eq!(
        saved.trees.len(),
        1,
        "{:?}",
        saved.trees.iter().map(|t| (&t.path, t.measured, t.children.len())).collect::<Vec<_>>()
    );
    assert_eq!(saved.trees[0].path, home);
}

#[test]
fn a_damaged_saved_map_is_measured_again() {
    let w = world();
    std::fs::write(saved_file(&w), b"SBMAP\x01not really").unwrap();
    let app = app(&w);
    app.map_folder(Path::new(w.fs.home()));
    assert!(app.map_busy(), "nothing usable kept: measured");
    app.map_walk_now();
    assert!(app.map_current().is_some_and(|n| n.is_known()));
}

#[test]
fn a_folder_opened_while_home_is_being_measured_gets_its_own_walk() {
    let w = world();
    let home = w.fs.home().to_path_buf();
    let videos = home.join("Videos");
    let app = app(&w);
    app.map_folder(&home);
    assert_eq!(app.map_walking(), std::slice::from_ref(&home));
    // Home's walk could take a minute to reach Videos: Videos is measured on its own, now,
    // and home's walk goes on.
    app.window().global::<Ui>().invoke_map_pick_root(videos.to_string_lossy().as_ref().into());
    assert_eq!(app.map_walking(), [home.clone(), videos.clone()]);
    assert!(app.map_status().starts_with("Measuring"), "{}", app.map_status());
    app.map_walk_now();
    assert_eq!(app.map_walking(), std::slice::from_ref(&home), "Videos done, home still going");
    assert!(app.map_current().is_some_and(|n| n.is_known() && n.path == videos));
    assert!(app.map_tile("movie.mkv").is_some(), "Videos drawn before home is done");
    // Back to home: its walk is still the one on it.
    app.window().global::<Ui>().invoke_map_pick_root(home.to_string_lossy().as_ref().into());
    assert_eq!(app.map_walking(), std::slice::from_ref(&home));
    app.map_walk_now();
    assert_eq!(app.map_walking(), Vec::<PathBuf>::new());
    assert!(app.map_current().is_some_and(|n| n.is_known() && n.path == home));
}
