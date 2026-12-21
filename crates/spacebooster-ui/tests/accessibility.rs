//! The accessibility tree and keyboard reach of every screen, on Slint's headless testing
//! backend, with findings from the real engine run against the testkit's fake home.
//!
//! Each interactive element has a role and a label; Tab reaches the controls and Enter or Space
//! works them; nothing that can't be undone is cleaned without its own tick in Review.
//!
//! Element queries need Slint's debug info, which normal builds leave out:
//! `SLINT_EMIT_DEBUG_INFO=1 cargo test -p spacebooster-ui --test accessibility`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use std::{
    fmt::Write as _,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, ElementRoot};
use slint::{
    ComponentHandle, LogicalSize, SharedString,
    platform::{Key, WindowEvent},
};
use spacebooster_core::find::{ExecOptions, FindContext, TargetOs, execute, find_all, model::Group};
use spacebooster_testkit::{FakeSystem, IsolatedHome, fixture_options, fixtures};
use spacebooster_ui::{
    App, Options, Page, spacetree,
    specular::{Handoff, Specular},
};
use spacebooster_ui_markup::{AppWindow, GalleryWindow, Theme, ThemeMode, Ui};

const INTERACTIVE: [AccessibleRole; 7] = [
    AccessibleRole::Button,
    AccessibleRole::Checkbox,
    AccessibleRole::Switch,
    AccessibleRole::Tab,
    AccessibleRole::RadioButton,
    AccessibleRole::ListItem,
    AccessibleRole::Image,
];

const PAGES: [Page; 9] = [
    Page::Home,
    Page::Review,
    Page::Duplicates,
    Page::Large,
    Page::Map,
    Page::Quarantine,
    Page::Trophies,
    Page::Settings,
    Page::Amazynk,
];

/// Without debug info the queries find nothing; say so instead of failing every build.
fn queryable() -> bool {
    let on = option_env!("SLINT_EMIT_DEBUG_INFO").is_some_and(|v| v == "1");
    if !on {
        eprintln!("skipped: build with SLINT_EMIT_DEBUG_INFO=1 to query the accessibility tree");
    }
    on
}

/// A fake Linux home with every fixture, and what the engine finds in it.
struct World {
    _state: IsolatedHome,
    fs: FakeSystem,
    ctx: Arc<FindContext>,
    groups: Vec<Group>,
}

fn world() -> World {
    i_slint_backend_testing::init_no_event_loop();
    let state = IsolatedHome::new();
    let mut fs = FakeSystem::new(TargetOs::Linux);
    fixtures::downloads(&fs);
    fixtures::trash(&mut fs);
    fixtures::app_caches(&fs);
    let runner = fixtures::system_junk(&fs);
    fixtures::apps(&fs);
    fixtures::large_files(&fs);
    fixtures::duplicates(&fs);
    fixtures::cloud(&fs);
    let ctx = fs.context(runner);
    let groups = find_all(Arc::clone(&ctx), fixture_options()).groups;
    assert!(groups.len() > 8, "the fixtures should give many groups: {}", groups.len());
    // One earlier clean (into the temporary quarantine), for the Quarantine screen.
    let games: Vec<_> = groups.iter().filter(|g| g.id == "caches.games").flat_map(|g| &g.items).collect();
    let report = execute(&ctx, &games, &ExecOptions::default()).unwrap();
    assert!(report.quarantine_session.is_some());
    World { _state: state, fs, ctx, groups }
}

fn app(w: &World, page: Page, found: bool) -> App {
    open(w, page, found, true)
}

/// The app on `page`; `found` shows the engine's groups, `expand` opens every group.
fn open(w: &World, page: Page, found: bool, expand: bool) -> App {
    let app = App::new(Options {
        ctx: Arc::clone(&w.ctx),
        find: fixture_options(),
        developer_source: None,
        prefs_path: None,
        self_command: Some(spacebooster_core::find::model::OsCommand::new("spacebooster", &[])),
        flatpak: false,
    })
    .unwrap();
    // Tall enough that nothing is scrolled out of view: queries skip clipped elements.
    app.window().window().set_size(LogicalSize::new(1400.0, 3200.0));
    if found {
        app.show_groups(w.groups.clone());
        for g in &w.groups {
            app.set_expanded(&g.id, expand);
        }
        app.load_sessions_now();
    }
    if page == Page::Map {
        let tree = spacetree::scan(w.fs.home(), &AtomicBool::new(false), &spacetree::Progress::default());
        app.show_map(w.fs.home().to_path_buf(), tree);
        app.map_select(0);
    } else {
        app.go(page);
    }
    app.show().unwrap();
    app
}

fn controls(root: &impl ElementRoot) -> Vec<(AccessibleRole, String, ElementHandle)> {
    let mut out = Vec::new();
    for role in INTERACTIVE {
        for e in ElementQuery::from_root(root).match_accessible_role(role).find_all() {
            out.push((role, e.accessible_label().unwrap_or_default().to_string(), e));
        }
    }
    out
}

fn find(root: &impl ElementRoot, role: AccessibleRole, label: &str) -> Option<ElementHandle> {
    ElementQuery::from_root(root)
        .match_accessible_role(role)
        .find_all()
        .into_iter()
        .find(|e| e.accessible_label().is_some_and(|l| l == label))
}

fn labels(root: &impl ElementRoot, role: AccessibleRole) -> Vec<String> {
    ElementQuery::from_root(root)
        .match_accessible_role(role)
        .find_all()
        .iter()
        .map(|e| e.accessible_label().unwrap_or_default().to_string())
        .collect()
}

/// Everything a screen reader could tell apart, to see whether a key press did something.
fn fingerprint(ui: &AppWindow) -> String {
    let page = ui.global::<Ui>().get_page();
    let mut s =
        format!("{page:?}|{}|{}|", ui.global::<Ui>().get_selection(), ui.global::<Ui>().get_map_selected());
    for (role, label, e) in controls(ui) {
        let _ = write!(
            s,
            "{role:?}:{label}: c={:?} e={:?} s={:?};",
            e.accessible_checked(),
            e.accessible_expanded(),
            e.accessible_item_selected()
        );
    }
    s
}

fn press(ui: &AppWindow, key: impl Into<SharedString>) {
    let text = key.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text });
}

/// For each of the first `n` Tab stops (each from a fresh window): what changed after `key`.
fn tab_effects(w: &World, page: Page, found: bool, n: usize, key: Key) -> Vec<(usize, String, String)> {
    let mut out = Vec::new();
    for k in 1..=n {
        let app = open(w, page, found, false);
        let ui = app.window();
        let before = fingerprint(ui);
        for _ in 0..k {
            press(ui, Key::Tab);
        }
        let focused = fingerprint(ui);
        assert_eq!(before, focused, "Tab alone changed something at stop {k}");
        press(ui, key);
        out.push((k, before, fingerprint(ui)));
    }
    out
}

#[test]
fn every_screen_labels_its_controls() {
    if !queryable() {
        return;
    }
    let w = world();
    for page in PAGES {
        let app = app(&w, page, true);
        let ui = app.window();
        let found = controls(ui);
        let unlabelled: Vec<String> =
            found.iter().filter(|c| c.1.trim().is_empty()).map(|c| format!("{:?}", c.0)).collect();
        assert!(unlabelled.is_empty(), "{page:?}: controls without a label: {unlabelled:?}");
        assert!(found.len() >= 10, "{page:?}: only {} controls found", found.len());
        let images = ElementQuery::from_root(ui).match_accessible_role(AccessibleRole::Image).find_all();
        assert!(
            images.iter().all(|i| i.accessible_label().is_some_and(|l| !l.is_empty())),
            "{page:?}: an image without a label"
        );
        // The rail is on every screen: the run, the whole-computer tools and Settings, the
        // current one selected.
        let tabs = labels(ui, AccessibleRole::Tab);
        for t in [
            "Missions",
            "Bag",
            "Safety net",
            "Trophies",
            "Duplicates",
            "Large files",
            "Space map",
            "Settings",
        ] {
            assert!(tabs.iter().any(|l| l == t), "{page:?}: no {t} tab in {tabs:?}");
        }
        let selected: Vec<_> = ElementQuery::from_root(ui)
            .match_accessible_role(AccessibleRole::Tab)
            .find_all()
            .into_iter()
            .filter(|e| e.accessible_item_selected() == Some(true))
            .collect();
        assert_eq!(selected.len(), 1, "{page:?}: one tab is the current screen");
    }
}

#[test]
fn home_offers_find_space_and_reads_drives() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Home, false);
    let ui = app.window();
    assert!(find(ui, AccessibleRole::Button, "Find space").is_some());
    let bars =
        ElementQuery::from_root(ui).match_accessible_role(AccessibleRole::ProgressIndicator).find_all();
    // Drives arrive from a helper thread in the app; here they're not loaded yet, so the
    // Find space button stands alone. After a search the summary reads as text.
    assert!(bars.iter().all(|b| b.accessible_label().is_some_and(|l| !l.is_empty())));
    // Tab reaches Find space, and Enter starts the search.
    let mut started = false;
    for k in 1..=12 {
        let app = self::app(&w, Page::Home, false);
        for _ in 0..k {
            press(app.window(), Key::Tab);
        }
        press(app.window(), Key::Return);
        if app.searching() {
            started = true;
            break;
        }
    }
    assert!(started, "Tab and Enter never reached Find space");

    let app = self::app(&w, Page::Home, true);
    let ui = app.window();
    let headline = ui.global::<Ui>().get_headline();
    assert!(headline.starts_with("You can safely free"), "{headline}");
    assert!(find(ui, AccessibleRole::Button, "Find space again").is_some());
    // Nothing is ticked until asked. The board's Quick clean puts every safe pick in the
    // bag, says so, and opens it; the run moves on to Pick.
    assert!(!ui.global::<Ui>().get_can_review(), "nothing starts ticked");
    assert_eq!(ui.global::<Ui>().get_run_done(), 1, "scanned");
    let quick = format!("Clean up {}", ui.global::<Ui>().get_safe_amount());
    find(ui, AccessibleRole::Button, &quick).expect("quick clean").invoke_accessible_default_action();
    assert!(ui.global::<Ui>().get_can_review());
    let toast = ui.global::<Ui>().get_toast().to_string();
    assert!(toast.starts_with("Selected "), "{toast}");
    assert_eq!(ui.global::<Ui>().get_page(), Page::Review);
    assert_eq!(ui.global::<Ui>().get_run_done(), 2, "picked");
}

#[test]
fn review_starts_empty_and_lists_what_is_selected_by_what_happens_to_it() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Review, true);
    let ui = app.window();
    // Empty: it says how things get here, and offers what's recommended.
    assert_eq!(slint::Model::row_count(&ui.global::<Ui>().get_review()), 0);
    find(ui, AccessibleRole::Button, "Select recommended")
        .expect("select")
        .invoke_accessible_default_action();
    let sections: Vec<String> =
        slint::Model::iter(&ui.global::<Ui>().get_review()).map(|s| s.title.to_string()).collect();
    assert!(sections.iter().any(|t| t.starts_with("Comes back if you want it")), "{sections:?}");
    assert!(!sections.iter().any(|t| t.starts_with("Gone for good")), "recommended never can't be undone");
    assert!(ui.global::<Ui>().get_can_clean());
    for (role, label, _) in controls(ui) {
        assert!(!label.trim().is_empty(), "an unlabelled {role:?} in Review");
    }
    // Each item can be taken out again; Clear all empties it.
    let removes: Vec<_> = ElementQuery::from_root(ui)
        .match_accessible_role(AccessibleRole::Button)
        .find_all()
        .into_iter()
        .filter(|e| e.accessible_label().is_some_and(|l| l.starts_with("Take ")))
        .collect();
    assert!(!removes.is_empty(), "every item has its Remove");
    // A goal's header folds its rows away, and opens them again.
    let header = ElementQuery::from_root(ui)
        .match_accessible_role(AccessibleRole::Button)
        .find_all()
        .into_iter()
        .find(|e| e.accessible_expandable() == Some(true) && e.accessible_expanded() == Some(true))
        .expect("a goal's header in Review");
    let rows = |ui: &AppWindow| {
        ElementQuery::from_root(ui).match_accessible_role(AccessibleRole::ListItem).find_all().len()
    };
    let open = rows(ui);
    header.invoke_accessible_default_action();
    assert!(rows(ui) < open, "folding hides the goal's rows");
    ElementQuery::from_root(ui)
        .match_accessible_role(AccessibleRole::Button)
        .find_all()
        .into_iter()
        .find(|e| e.accessible_expanded() == Some(false) && e.accessible_expandable() == Some(true))
        .expect("the folded header")
        .invoke_accessible_default_action();
    assert_eq!(rows(ui), open);
    let before = ui.global::<Ui>().get_review_count();
    ElementQuery::from_root(ui)
        .match_accessible_role(AccessibleRole::Button)
        .find_all()
        .into_iter()
        .find(|e| e.accessible_label().is_some_and(|l| l.starts_with("Take ")))
        .expect("a Remove")
        .invoke_accessible_default_action();
    assert_ne!(ui.global::<Ui>().get_review_count(), before);
    find(ui, AccessibleRole::Button, "Empty bag").expect("empty bag").invoke_accessible_default_action();
    assert_eq!(slint::Model::row_count(&ui.global::<Ui>().get_review()), 0);
    // A section's Clear takes just that section out.
    find(ui, AccessibleRole::Button, "Select recommended")
        .expect("select")
        .invoke_accessible_default_action();
    let clear = labels(ui, AccessibleRole::Button)
        .into_iter()
        .find(|l| l.starts_with("Clear Comes back"))
        .expect("the section's Clear");
    find(ui, AccessibleRole::Button, &clear).unwrap().invoke_accessible_default_action();
    assert_eq!(slint::Model::row_count(&ui.global::<Ui>().get_review()), 0);
}

#[test]
fn keys_tick_items_into_review_and_open_groups() {
    if !queryable() {
        return;
    }
    let w = world();
    // Tab and Space on Large files: some stop ticks a box, some opens a group, some another screen.
    let effects = tab_effects(&w, Page::Large, true, 30, Key::Space);
    let count = |fp: &str, what: &str| fp.matches(what).count();
    let changed: Vec<_> = effects.iter().filter(|e| e.1 != e.2).collect();
    assert!(changed.len() >= 15, "only {} of 30 Tab stops do something", changed.len());
    let ticks = changed
        .iter()
        .any(|e| count(&e.1, "c=Some(true)") != count(&e.2, "c=Some(true)") && e.2.starts_with("Large"));
    assert!(ticks, "Tab and Space never tick or untick anything");
    let opens = changed.iter().any(|e| count(&e.2, "e=Some(true)") != count(&e.1, "e=Some(true)"));
    assert!(opens, "Tab and Space never open or close a group");
    assert!(changed.iter().any(|e| !e.2.starts_with("Large")), "Tab never reaches another screen");
}

#[test]
fn what_cant_be_undone_needs_its_own_tick_in_review() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Home, true);
    let ui = app.window();
    // The Trash can't be undone: ticking it on its screen only puts it in Review.
    app.open_goal("trash");
    find(ui, AccessibleRole::RadioButton, "View all").expect("view all").invoke_accessible_default_action();
    find(ui, AccessibleRole::Checkbox, "Trash").expect("the group's tick").invoke_accessible_default_action();
    assert!(ui.global::<Ui>().get_can_review());
    ui.global::<Ui>().invoke_go(Page::Review);
    let sections: Vec<String> =
        slint::Model::iter(&ui.global::<Ui>().get_review()).map(|s| s.title.to_string()).collect();
    assert!(sections.iter().any(|t| t.starts_with("Gone for good")), "{sections:?}");
    assert!(!ui.global::<Ui>().get_can_clean(), "nothing permanent is ticked yet");
    let bins: Vec<_> = ElementQuery::from_root(ui)
        .match_accessible_role(AccessibleRole::Checkbox)
        .find_all()
        .into_iter()
        .filter(|e| e.accessible_label().is_some_and(|l| l.ends_with(" for good")))
        .collect();
    assert!(!bins.is_empty(), "each bin has its own tick");
    bins[0].invoke_accessible_default_action();
    assert!(ui.global::<Ui>().get_can_clean());
    assert!(w.fs.home().join(".local/share/Trash/files/deleted.txt").exists(), "nothing was emptied");
}

#[test]
fn duplicates_start_unticked_and_offer_keep_rules() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Duplicates, true);
    let ui = app.window();
    let ticks = ElementQuery::from_root(ui).match_accessible_role(AccessibleRole::Checkbox).find_all();
    assert!(!ticks.is_empty());
    assert!(ticks.iter().all(|t| t.accessible_checked() == Some(false)), "nothing is ticked by default");
    let rules = labels(ui, AccessibleRole::RadioButton);
    assert_eq!(rules, ["In Pictures or Documents", "The oldest", "The newest", "In a cloud folder"]);
    let keep: Vec<_> =
        labels(ui, AccessibleRole::Button).into_iter().filter(|l| l.starts_with("Keep this copy")).collect();
    assert_ne!(keep.len(), 0);
    // Choosing a rule by its default action selects it.
    let oldest = find(ui, AccessibleRole::RadioButton, "The oldest").expect("rule");
    oldest.invoke_accessible_default_action();
    assert_eq!(oldest.accessible_checked(), Some(true));
}

#[test]
fn large_files_apps_quarantine_and_settings() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Large, true);
    let ui = app.window();
    let reveal = labels(ui, AccessibleRole::Button).into_iter().filter(|l| l.starts_with("Show ")).count();
    let open = labels(ui, AccessibleRole::Button).into_iter().filter(|l| l.starts_with("Open ")).count();
    assert!(reveal >= 3 && open >= 3, "large files can be shown and opened: {reveal} {open}");
    let ticks = ElementQuery::from_root(ui).match_accessible_role(AccessibleRole::Checkbox).find_all();
    assert!(ticks.iter().all(|t| t.accessible_checked() == Some(false)), "personal files are never ticked");

    // Apps are a goal: each row goes to Review with a button instead of a tick, and the
    // leftovers are a goal of their own, ticked as usual.
    let app = self::app(&w, Page::Home, true);
    app.open_goal("apps");
    let ui = app.window();
    find(ui, AccessibleRole::RadioButton, "View all").expect("view all").invoke_accessible_default_action();
    assert!(labels(ui, AccessibleRole::Checkbox).len() <= 1, "apps have no ticks");
    // Here the fake system has no uninstaller; where there is one, the button adds the app.
    if let Some(add) = labels(ui, AccessibleRole::Button).into_iter().find(|l| l.ends_with(" to your bag")) {
        find(ui, AccessibleRole::Button, &add).unwrap().invoke_accessible_default_action();
        assert!(ui.global::<Ui>().get_can_review(), "the app is in Review");
    }
    assert!(find(ui, AccessibleRole::Button, "Apps").is_some(), "the breadcrumbs lead back to Apps");
    app.open_goal("leftovers");
    find(ui, AccessibleRole::RadioButton, "View all").expect("view all").invoke_accessible_default_action();
    assert_eq!(ui.global::<Ui>().get_goal_title(), "Leftovers of removed apps");
    assert!(!labels(ui, AccessibleRole::Checkbox).is_empty(), "leftovers can be ticked");

    let app = self::app(&w, Page::Quarantine, true);
    let ui = app.window();
    let recap = ui.global::<Ui>().get_recap_headline();
    assert!(
        recap.starts_with("Nothing cleaned yet") || recap.starts_with("Spacebooster has freed"),
        "{recap}"
    );
    let restore: Vec<_> =
        labels(ui, AccessibleRole::Button).into_iter().filter(|l| l.starts_with("Restore ")).collect();
    assert_eq!(restore.len(), 1, "the earlier clean is listed with Restore");
    // Deleting for good takes two steps; the first only arms the button.
    let delete =
        labels(ui, AccessibleRole::Button).into_iter().find(|l| l.starts_with("Delete ")).expect("delete");
    find(ui, AccessibleRole::Button, &delete).expect("delete").invoke_accessible_default_action();
    assert!(
        labels(ui, AccessibleRole::Button).iter().any(|l| l.starts_with("Confirm: delete")),
        "no second step"
    );
    // Its Zynk card says Get Zynk until Zynk is installed; then one button restores this
    // session and opens Zynk to send a copy.
    let g = ui.global::<Ui>();
    assert_eq!(g.get_purge_hint().button, "Get Zynk");
    app.set_family(spacebooster_ui::family::Family {
        installed: vec![(
            spacebooster_ui::family::App::Zynk,
            spacebooster_ui::family::Install::Program("zynk".into()),
        )],
    });
    let hint = g.get_purge_hint();
    assert_eq!(hint.button, "Restore & open Zynk");
    assert_eq!(hint.target.as_str(), format!("restore:{}", g.get_purge_armed()));
    // The dialog's Keep it backs out.
    find(ui, AccessibleRole::Button, "Keep it").expect("keep it").invoke_accessible_default_action();
    assert!(!labels(ui, AccessibleRole::Button).iter().any(|l| l.starts_with("Confirm: delete")));

    let app = self::app(&w, Page::Settings, true);
    let ui = app.window();
    let switches = labels(ui, AccessibleRole::Switch);
    assert!(switches.contains(&"Developer mode".to_string()), "{switches:?}");
    assert!(switches.len() >= 9);
    let radios = labels(ui, AccessibleRole::RadioButton);
    for wanted in ["30 days", "English", "Deutsch", "Español", "Français", "Nederlands"] {
        assert!(radios.iter().any(|r| r == wanted), "Settings lacks {wanted}: {radios:?}");
    }
    // Switching a section off by its default action. There is no theme choice: the Arcade
    // look has one art direction, drawn dark.
    let dups = find(ui, AccessibleRole::Switch, "Duplicates").expect("duplicates switch");
    dups.invoke_accessible_default_action();
    assert_eq!(dups.accessible_checked(), Some(false));
    assert!(!radios.iter().any(|r| r == "Light"), "Settings still offers a theme: {radios:?}");
    assert!(ui.global::<spacebooster_ui_markup::Theme>().get_dark());
    // Switching the language translates the Rust side and the markup.
    find(ui, AccessibleRole::RadioButton, "Deutsch").expect("de").invoke_accessible_default_action();
    let tabs = labels(ui, AccessibleRole::Tab);
    assert!(tabs.contains(&"Einstellungen".to_string()), "{tabs:?}");
    find(ui, AccessibleRole::RadioButton, "English").expect("en").invoke_accessible_default_action();
}

#[test]
fn the_space_map_works_from_the_keyboard() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Map, true);
    let ui = app.window();
    // The list beside the map is the screen reader's way in: one item per tile, labelled.
    let items = labels(ui, AccessibleRole::ListItem);
    assert!(items.len() >= 3, "{items:?}");
    assert!(items.iter().any(|l| l == "Videos"), "{items:?}");
    let map = ElementQuery::from_root(ui)
        .match_accessible_role(AccessibleRole::Image)
        .find_all()
        .into_iter()
        .find(|e| e.accessible_label().is_some_and(|l| l.starts_with("Space map of")));
    assert!(map.is_some_and(|m| m.accessible_description().is_some_and(|d| d.contains("Arrow keys"))));
    assert!(
        find(ui, AccessibleRole::Button, "Up one folder")
            .is_some_and(|b| b.accessible_enabled() == Some(false))
    );
    assert!(
        labels(ui, AccessibleRole::Button)
            .iter()
            .any(|l| l.starts_with("Add ") && l.ends_with(" to the cleanup"))
    );

    // Tab to the map, then arrows move the cursor and Enter opens a folder.
    let mut moved = false;
    let mut entered = false;
    for k in 1..=40 {
        let app = self::app(&w, Page::Map, true);
        let ui = app.window();
        for _ in 0..k {
            press(ui, Key::Tab);
        }
        let before = ui.global::<Ui>().get_map_selected();
        press(ui, Key::RightArrow);
        press(ui, Key::DownArrow);
        if ui.global::<Ui>().get_map_selected() != before {
            moved = true;
            // Whatever is selected now: go to the biggest tile (a folder) and open it.
            app.map_select(0);
            let crumbs = slint::Model::row_count(&ui.global::<Ui>().get_map_crumbs());
            press(ui, Key::Return);
            entered = slint::Model::row_count(&ui.global::<Ui>().get_map_crumbs()) == crumbs + 1;
            if entered {
                press(ui, Key::Backspace);
                assert_eq!(
                    slint::Model::row_count(&ui.global::<Ui>().get_map_crumbs()),
                    crumbs,
                    "Backspace goes up"
                );
            }
            break;
        }
    }
    assert!(moved, "Tab never reaches the map, or arrows don't move");
    assert!(entered, "Enter doesn't open the selected folder");
}

#[test]
fn every_screen_shows_in_every_language() {
    if !queryable() {
        return;
    }
    let w = world();
    for lang in ["de", "es", "fr", "nl"] {
        let app = app(&w, Page::Settings, true);
        app.set_language(Some(lang));
        let ui = app.window();
        for page in PAGES {
            app.go(page);
            let unlabelled = controls(ui).iter().filter(|c| c.1.trim().is_empty()).count();
            assert_eq!(unlabelled, 0, "{lang} {page:?}");
        }
        let tabs = labels(ui, AccessibleRole::Tab);
        assert!(!tabs.contains(&"Settings".to_string()), "{lang}: navigation still in English: {tabs:?}");
        app.set_language(Some("en"));
    }
    let _ = PathBuf::new();
}

#[test]
fn similar_photos_hand_off_to_specular_by_keyboard_and_reader() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Duplicates, true);
    let ui = app.window();
    // Not installed: one labelled button to get it.
    assert!(
        find(ui, AccessibleRole::Button, "Get Specular").is_some(),
        "{:?}",
        labels(ui, AccessibleRole::Button)
    );
    let layout = &w.fs.layout;
    app.set_handoff(
        Handoff { specular: Some(Specular::Program("specular".into())) },
        vec![layout.pictures.clone(), layout.downloads.clone()],
    );
    assert!(find(ui, AccessibleRole::Button, "Get Specular").is_none());
    assert!(find(ui, AccessibleRole::Button, "Open Pictures in Specular").is_some());
    let folder = find(ui, AccessibleRole::RadioButton, "Downloads").expect("folder choice");
    assert_eq!(folder.accessible_description().as_deref(), Some("Photos folder"));
    folder.invoke_accessible_default_action();
    assert_eq!(folder.accessible_checked(), Some(true));
    assert!(find(ui, AccessibleRole::Button, "Open Downloads in Specular").is_some());
}

#[test]
fn reminders_are_off_by_default_and_reachable() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Settings, true);
    let ui = app.window();
    for name in ["Warn me when a drive is almost full", "Monthly reminder"] {
        let s = find(ui, AccessibleRole::Switch, name).expect(name);
        assert_eq!(s.accessible_checked(), Some(false), "{name} is off by default");
        assert!(!s.accessible_description().unwrap_or_default().is_empty(), "{name} explains itself");
    }
    assert!(find(ui, AccessibleRole::RadioButton, "10%").is_none(), "no threshold while off");
    app.set_watch_now(spacebooster_core::watch::WatchSettings { low_space: true, ..Default::default() });
    let ten = find(ui, AccessibleRole::RadioButton, "10%").expect("threshold");
    assert_eq!(ten.accessible_checked(), Some(true));
    assert_eq!(ten.accessible_description().as_deref(), Some("Warn when free space is below"));
    // The fake Linux has no systemd: an autostart entry in the fake home.
    assert_eq!(app.watch_status(), "Checks each time you sign in.");
    assert!(w.fs.layout.xdg_config.join("autostart/spacebooster-watch.desktop").exists());
    app.set_watch_now(spacebooster_core::watch::WatchSettings::default());
    assert!(!w.fs.layout.xdg_config.join("autostart/spacebooster-watch.desktop").exists());
}

/// The component gallery builds every section in both themes, and every
/// control in it, from every component family, has a role and a label: a component that loses
/// its label fails here before any page uses it.
#[test]
fn every_gallery_component_is_labelled() {
    if !queryable() {
        return;
    }
    i_slint_backend_testing::init_no_event_loop();
    let gallery = GalleryWindow::new().unwrap();
    gallery.window().set_size(LogicalSize::new(1240.0, 2400.0));
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        gallery.global::<Theme<'_>>().set_mode(mode);
        for section in 0..7 {
            gallery.set_section(section);
            let found = controls(&gallery);
            let unlabelled: Vec<String> =
                found.iter().filter(|c| c.1.trim().is_empty()).map(|c| format!("{:?}", c.0)).collect();
            assert!(unlabelled.is_empty(), "section {section}: controls without a label: {unlabelled:?}");
            assert!(found.len() >= 7, "section {section}: only {} controls found", found.len());
        }
    }
    // The slider (forms) reads its value.
    gallery.set_section(5);
    let sliders = ElementQuery::from_root(&gallery).match_accessible_role(AccessibleRole::Slider).find_all();
    assert_eq!(sliders.len(), 1);
    assert_eq!(sliders[0].accessible_value().as_deref(), Some("25 GB"));
    // The confirm sheet's Clean stays disabled until each permanent item is ticked.
    gallery.set_section(4);
    let clean = find(&gallery, AccessibleRole::Button, "Clean 18.8 GB").unwrap();
    assert_eq!(clean.accessible_enabled(), Some(false));
    for item in
        ["iOS 16.4 runtime: download again in Xcode → Settings → Components (≈7 GB)", "Docker build cache"]
    {
        find(&gallery, AccessibleRole::Checkbox, item).unwrap().invoke_accessible_default_action();
    }
    let clean = find(&gallery, AccessibleRole::Button, "Clean 18.8 GB").unwrap();
    assert_eq!(clean.accessible_enabled(), Some(true));
}

#[test]
fn goals_open_from_home_show_by_filter_and_select_recommended() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Home, true);
    let ui = app.window();
    // Home lists the everyday areas' goals as cards, each a labelled button.
    for title in ["Downloads", "Trash", "App caches", "System leftovers"] {
        assert!(find(ui, AccessibleRole::Button, title).is_some(), "no goal card {title}");
    }
    // A goal with nothing in it has no card: the fake home has no unused apps.
    assert!(find(ui, AccessibleRole::Button, "Apps you don't use").is_none(), "an empty goal's card");
    find(ui, AccessibleRole::Button, "Downloads").unwrap().invoke_accessible_default_action();
    assert_eq!(ui.global::<Ui>().get_page(), Page::Goal);
    assert_eq!(ui.global::<Ui>().get_goal_title(), "Downloads");
    for (role, label, _) in controls(ui) {
        assert!(!label.trim().is_empty(), "an unlabelled {role:?} on the goal screen");
    }
    // Nothing is ticked until asked; "View all" shows everything; the filter is radio buttons.
    find(ui, AccessibleRole::RadioButton, "View all").unwrap().invoke_accessible_default_action();
    assert_eq!(ui.global::<Ui>().get_goal_filter(), 4);
    let ticked = |ui: &AppWindow| {
        ElementQuery::from_root(ui)
            .match_accessible_role(AccessibleRole::Checkbox)
            .find_all()
            .into_iter()
            .filter(|e| e.accessible_checked() == Some(true))
            .count()
    };
    assert_eq!(ticked(ui), 0, "nothing starts ticked");
    // App caches have no age: Select recommended ticks the SAFE ones.
    app.open_goal("caches");
    let select = ui.global::<Ui>().get_goal_recommend_text().to_string();
    find(ui, AccessibleRole::Button, &select).expect("select recommended").invoke_accessible_default_action();
    assert!(ticked(ui) > 0, "SAFE caches are ticked when asked");
    assert!(ui.global::<Ui>().get_can_review());
    find(ui, AccessibleRole::Button, "Clear selection").unwrap().invoke_accessible_default_action();
    assert_eq!(ticked(ui), 0);
}

#[test]
fn home_asks_what_the_computer_is_for_and_keeps_the_answer() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Home, true);
    let ui = app.window();
    let areas = |ui: &AppWindow| -> Vec<String> {
        slint::Model::iter(&ui.global::<Ui>().get_areas()).map(|a| a.title.to_string()).collect()
    };
    assert!(!areas(ui).iter().any(|t| t == "Games"), "the fake home has no games");
    let games = find(ui, AccessibleRole::Checkbox, "Games").expect("the Games chip");
    assert_eq!(games.accessible_checked(), Some(false));
    games.invoke_accessible_default_action();
    let games = find(ui, AccessibleRole::Checkbox, "Games").expect("the Games chip");
    assert_eq!(games.accessible_checked(), Some(true));
    // The search is done and found no games, so Home leaves the empty area out.
    assert!(!areas(ui).iter().any(|t| t == "Games"), "an area with nothing found is left out");
    // Hide takes the question off Home; Settings still has it, with the same answers.
    find(ui, AccessibleRole::Button, "Hide this question").expect("hide").invoke_accessible_default_action();
    assert!(find(ui, AccessibleRole::Checkbox, "Games").is_none());
    ui.global::<Ui>().invoke_go(Page::Settings);
    let games = find(ui, AccessibleRole::Checkbox, "Games").expect("Settings' Games chip");
    assert_eq!(games.accessible_checked(), Some(true));
}

#[test]
fn the_rail_leads_to_each_screen_and_back_and_forward_retrace_them() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Home, true);
    let ui = app.window();
    let page = || ui.global::<Ui>().get_page();
    let tab = |label: &str| find(ui, AccessibleRole::Tab, label).unwrap_or_else(|| panic!("no {label} tab"));
    let back = || find(ui, AccessibleRole::Button, "Back").expect("Back");
    let forward = || find(ui, AccessibleRole::Button, "Forward").expect("Forward");

    // An area and a goal are part of Home: its tab stays selected.
    ui.global::<Ui>().invoke_toggle_area("files".into());
    assert_eq!(page(), Page::Area);
    assert_eq!(ui.global::<Ui>().get_area_title(), "Files");
    ui.global::<Ui>().invoke_open_goal("downloads".into());
    assert_eq!(page(), Page::Goal);
    assert_eq!(tab("Missions").accessible_item_selected(), Some(true));

    // The tools have screens of their own.
    tab("Duplicates").invoke_accessible_default_action();
    assert_eq!(page(), Page::Duplicates);
    tab("Space map").invoke_accessible_default_action();
    assert_eq!(page(), Page::Map);
    assert_eq!(tab("Space map").accessible_item_selected(), Some(true));

    // Back retraces them, goal and area included; Forward goes the other way.
    back().invoke_accessible_default_action();
    assert_eq!(page(), Page::Duplicates);
    back().invoke_accessible_default_action();
    assert_eq!((page(), ui.global::<Ui>().get_goal_title().to_string()), (Page::Goal, "Downloads".into()));
    back().invoke_accessible_default_action();
    assert_eq!(page(), Page::Area);
    assert!(ui.global::<Ui>().get_can_forward());
    forward().invoke_accessible_default_action();
    assert_eq!(page(), Page::Goal);
    // A new visit drops what Forward held.
    tab("Settings").invoke_accessible_default_action();
    assert!(!ui.global::<Ui>().get_can_forward());
    assert!(ui.global::<Ui>().get_can_back());
}

/// A goal with one long table: its rows scroll under the header (the scroll area must know how
/// tall they are, or it squeezes them into the window).
#[test]
fn a_single_long_table_scrolls() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = open(&w, Page::Home, true, false);
    let ui = app.window();
    app.open_goal("leftovers");
    ui.window().set_size(LogicalSize::new(1180.0, 700.0));
    let items: Vec<spacebooster_ui_markup::GoalItemView> = (0..30)
        .map(|i| spacebooster_ui_markup::GoalItemView {
            id: format!("i{i}").into(),
            name: format!("Item {i}").into(),
            detail: "/x".into(),
            size: "1 GB".into(),
            ..Default::default()
        })
        .collect();
    let g = spacebooster_ui_markup::GoalGroupView {
        id: "g".into(),
        title: "G".into(),
        items: slint::ModelRc::new(slint::VecModel::from(items)),
        ..Default::default()
    };
    ui.global::<Ui>().set_goal_groups(slint::ModelRc::new(slint::VecModel::from(vec![g])));
    assert!(find(ui, AccessibleRole::ListItem, "Item 29").is_none(), "the last row starts out of view");
    let p = find(ui, AccessibleRole::ListItem, "Item 2").unwrap().absolute_position();
    let at = slint::LogicalPosition::new(p.x + 50.0, p.y + 10.0);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: at });
    for _ in 0..20 {
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: at,
            delta_x: 0.0,
            delta_y: -120.0,
        });
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(100));
    }
    assert!(find(ui, AccessibleRole::ListItem, "Item 29").is_some(), "scrolling reaches the last row");
}

#[test]
fn trophies_lists_every_trophy_and_the_ranks() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Trophies, true);
    let ui = app.window();
    let ui_state = ui.global::<Ui>();
    assert_eq!(slint::Model::row_count(&ui_state.get_trophies()), 12);
    assert_eq!(slint::Model::row_count(&ui_state.get_ranks()), 10);
    assert!(ui_state.get_trophy_count().ends_with(" of 12"), "{}", ui_state.get_trophy_count());
    let texts: Vec<String> = ElementQuery::from_root(ui)
        .match_accessible_role(AccessibleRole::Text)
        .find_all()
        .into_iter()
        .filter_map(|e| e.accessible_label().map(|l| l.to_string()))
        .collect();
    assert!(texts.iter().any(|t| t.starts_with("First sweep")), "each trophy reads as text");
    assert!(texts.iter().any(|t| t.starts_with("Level 1: Rookie")), "the road of ranks reads too");
}

#[test]
fn confetti_falls_over_the_results_and_clears_when_they_close() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Review, true);
    let ui = app.window().global::<Ui>();
    ui.set_results_open(true);
    app.celebrate();
    // No GPU here: the window draws the confetti itself, from pieces.
    std::thread::sleep(std::time::Duration::from_millis(600));
    // The test backend's clock only moves when told to; that fires the frame timer.
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(600));
    assert!(slint::Model::row_count(&ui.get_fx_pieces()) > 10, "confetti is falling");
    ui.invoke_close_results();
    assert_eq!(slint::Model::row_count(&ui.get_fx_pieces()), 0, "and gone with the results");
}

#[test]
fn stop_ends_the_scan_at_once() {
    let w = world();
    let app = app(&w, Page::Home, false);
    app.find();
    assert!(app.searching());
    app.window().global::<Ui>().invoke_cancel_find();
    // No waiting for the detectors to notice: the scan is over, and the page says so.
    assert!(!app.searching());
    assert!(!app.window().global::<Ui>().get_searching());
}

#[test]
fn a_click_on_the_space_map_opens_the_folder() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Map, true);
    let ui = app.window();
    let g = ui.global::<Ui>();
    let crumbs = slint::Model::row_count(&g.get_map_crumbs());
    // The biggest tile is a folder: one click opens it.
    let tile = slint::Model::row_data(&g.get_tiles(), 0).expect("a tile");
    assert_eq!(tile.kind, 0, "{} is a folder", tile.name);
    g.invoke_map_click(tile.x + 4.0, tile.y + 4.0);
    assert_eq!(slint::Model::row_count(&g.get_map_crumbs()), crumbs + 1, "one click opens it");
    // Nothing picked inside: the panel acts on the open folder.
    assert_eq!(g.get_map_info_name(), tile.name);
    let add = format!("Add {} to the cleanup", tile.name);
    assert!(find(ui, AccessibleRole::Button, &add).is_some_and(|b| b.accessible_enabled() == Some(true)));
    g.invoke_map_up();
    assert_eq!(slint::Model::row_count(&g.get_map_crumbs()), crumbs);
}

#[test]
fn amazynk_lists_the_family_and_its_suggestions_can_be_turned_off() {
    if !queryable() {
        return;
    }
    let w = world();
    let app = app(&w, Page::Amazynk, true);
    let ui = app.window();
    let g = ui.global::<Ui>();
    let cards: Vec<String> = ElementQuery::from_root(ui)
        .match_accessible_role(AccessibleRole::Groupbox)
        .find_all()
        .iter()
        .filter_map(|e| e.accessible_label().map(|l| l.to_string()))
        .collect();
    for name in ["Spacebooster", "Zynk", "Specular", "Pagebara"] {
        assert!(cards.contains(&name.to_string()), "no {name} card: {cards:?}");
    }
    // Nothing is installed on the test machine: each one offers Get.
    assert!(find(ui, AccessibleRole::Button, "Get Zynk").is_some());
    assert!(find(ui, AccessibleRole::Button, "Get Pagebara").is_some());

    // Large files suggests keeping big files with Zynk; × stops that, the switch brings it back.
    app.go(Page::Large);
    assert_eq!(g.get_large_hint().app, "zynk");
    g.invoke_hint_dismiss("zynk".into());
    assert_eq!(g.get_large_hint().app, "", "said no to Zynk");
    g.invoke_set_suggest_apps(true);
    assert_eq!(g.get_large_hint().app, "zynk", "switching suggestions on brings it back");
    g.invoke_set_suggest_apps(false);
    assert_eq!(g.get_large_hint().app, "");
    assert!(!g.get_suggest_apps());
    g.invoke_set_suggest_apps(true);
}
