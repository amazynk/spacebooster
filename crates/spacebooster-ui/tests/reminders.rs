//! Settings → Reminders and the Specular hand-off, on Slint's headless testing backend with a
//! fake home and a scripted runner: the scheduler, notifications and Specular are never reached.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use std::{path::PathBuf, sync::Arc};

use slint::{ComponentHandle, Model};
use spacebooster_core::{
    find::{
        FakeRunner, FindContext, TargetOs,
        model::OsCommand,
        runner::{CmdOutput, Runner},
    },
    watch::WatchSettings,
};
use spacebooster_testkit::{FakeSystem, IsolatedHome, fixture_options};
use spacebooster_ui::{
    App, Options,
    specular::{Handoff, Specular},
};
use spacebooster_ui_markup::Ui;

fn app(
    fs: &FakeSystem,
    runner: &Arc<FakeRunner>,
    prefs: Option<PathBuf>,
    self_command: Option<OsCommand>,
) -> App {
    i_slint_backend_testing::init_no_event_loop();
    let dynamic: Arc<dyn Runner> = Arc::clone(runner) as Arc<dyn Runner>;
    let ctx = Arc::new(FindContext::new(fs.layout.clone(), dynamic));
    App::new(Options {
        ctx,
        find: fixture_options(),
        developer_source: None,
        prefs_path: prefs,
        self_command,
        flatpak: false,
    })
    .unwrap()
}

#[test]
fn switching_reminders_registers_and_removes_the_scheduled_check() {
    let state = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Linux);
    std::fs::create_dir_all(fs.root().join("run/systemd/system")).unwrap();
    let runner = Arc::new(
        FakeRunner::new()
            .respond("systemctl --user daemon-reload", CmdOutput::ok(""))
            .respond("systemctl --user enable --now spacebooster-watch.timer", CmdOutput::ok(""))
            .respond("systemctl --user disable --now spacebooster-watch.timer", CmdOutput::ok("")),
    );
    let prefs = state.path().join("app.json");
    let app = app(&fs, &runner, Some(prefs), Some(OsCommand::new("/opt/sb/spacebooster", &[])));
    let ui = app.window().global::<Ui>();
    // Off by default, nothing registered.
    assert!(!ui.get_low_space() && !ui.get_monthly());
    assert_eq!(app.watch_status(), "");
    let timer = fs.layout.xdg_config.join("systemd/user/spacebooster-watch.timer");
    let service = fs.layout.xdg_config.join("systemd/user/spacebooster-watch.service");

    app.set_watch_now(WatchSettings { low_space: true, threshold_percent: 15, monthly: false });
    assert!(ui.get_low_space());
    assert_eq!(ui.get_threshold_index(), 2);
    let options: Vec<String> = ui.get_threshold_options().iter().map(|s| s.to_string()).collect();
    assert_eq!(options, ["5%", "10%", "15%", "20%"]);
    assert!(
        app.watch_status().starts_with("Checks every hour with a systemd timer"),
        "{}",
        app.watch_status()
    );
    assert!(timer.exists());
    let unit = std::fs::read_to_string(&service).unwrap();
    assert!(unit.contains("ExecStart=/opt/sb/spacebooster watch --once"), "{unit}");
    // The scheduled check reads the switches from the state folder.
    assert_eq!(WatchSettings::load(state.path()).threshold_percent, 15);

    app.set_watch_now(WatchSettings::default());
    assert_eq!(app.watch_status(), "");
    assert!(!timer.exists() && !service.exists());
    assert_eq!(
        runner.call_lines(),
        [
            "systemctl --user daemon-reload",
            "systemctl --user enable --now spacebooster-watch.timer",
            "systemctl --user disable --now spacebooster-watch.timer",
            "systemctl --user daemon-reload",
        ]
    );
}

#[test]
fn a_copy_that_cant_be_started_says_so() {
    let _state = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Linux);
    let runner = Arc::new(FakeRunner::new());
    let app = app(&fs, &runner, None, None);
    app.set_watch_now(WatchSettings { monthly: true, ..WatchSettings::default() });
    assert!(app.watch_status().starts_with("Couldn't set up the background check"), "{}", app.watch_status());
    assert_eq!(runner.call_lines(), Vec::<String>::new());
}

#[test]
fn duplicates_offer_specular_for_similar_photos() {
    let _state = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Linux);
    let runner = Arc::new(
        FakeRunner::new().respond(&format!("specular {}", fs.layout.downloads.display()), CmdOutput::ok("")),
    );
    let app = app(&fs, &runner, None, None);
    let ui = app.window().global::<Ui>();
    assert!(!ui.get_specular_installed(), "nothing found before the detection runs");
    assert!(ui.get_get_specular_note().contains("website"));

    let folders = vec![fs.layout.pictures.clone(), fs.layout.downloads.clone()];
    app.set_handoff(Handoff { specular: Some(Specular::Program("specular".into())) }, folders);
    assert!(ui.get_specular_installed());
    let names: Vec<String> = ui.get_photo_folders().iter().map(|s| s.to_string()).collect();
    assert_eq!(names, ["Pictures", "Downloads"]);
    ui.invoke_pick_photo_folder(1);
    assert_eq!(ui.get_photo_folder(), 1);
    ui.invoke_open_specular();
    // Specular starts on a helper thread, through the fake runner.
    let wanted = format!("specular {}", fs.layout.downloads.display());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !runner.call_lines().contains(&wanted) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(runner.call_lines(), [wanted]);
}
