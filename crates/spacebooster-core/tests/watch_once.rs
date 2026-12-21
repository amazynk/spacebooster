//! One scheduled check from start to finish against a fake system: a low drive gets one
//! notification, its button opens the app on the summary, and an hour later it stays quiet.

#![allow(clippy::unwrap_used, reason = "test")]

use std::{path::PathBuf, sync::Arc};

use spacebooster_core::{
    find::{
        FakeRunner, FindContext, Layout, TargetOs,
        model::OsCommand,
        runner::{CmdOutput, DriveSpace, Runner},
    },
    watch::{self, WatchSettings, WatchState},
};

const GB: u64 = 1_000_000_000;

#[test]
fn a_low_drive_notifies_once_and_opens_the_summary() {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let notify = "notify-send --app-name=Spacebooster --icon=com.amazynk.Spacebooster \
                  --action=open=Open Spacebooster --wait -- System is almost full \
                  Only 20 GB free. Open Spacebooster to see what you can safely remove.";
    let runner = Arc::new(
        FakeRunner::new()
            .respond(notify, CmdOutput::ok("open"))
            .respond("/opt/sb/spacebooster app --summary", CmdOutput::ok(""))
            .with_drive(DriveSpace {
                mount: PathBuf::from("/"),
                name: "System".into(),
                total_bytes: 500 * GB,
                free_bytes: 20 * GB,
                removable: false,
            }),
    );
    let dynamic: Arc<dyn Runner> = Arc::clone(&runner) as Arc<dyn Runner>;
    let ctx = Arc::new(FindContext::new(Layout::fake(TargetOs::Linux, root.path()), dynamic));
    let app = OsCommand::new("/opt/sb/spacebooster", &[]);
    let render = |m: &spacebooster_core::find::Msg| m.render_en();

    // Switched off: nothing at all.
    assert_eq!(watch::run_once(&ctx, state.path(), &app, &render).len(), 0);
    assert_eq!(runner.call_lines(), Vec::<String>::new());

    WatchSettings { low_space: true, ..WatchSettings::default() }.save(state.path()).unwrap();
    let sent = watch::run_once(&ctx, state.path(), &app, &render);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, Ok(()));
    assert_eq!(runner.call_lines(), [notify.to_string(), "/opt/sb/spacebooster app --summary".into()]);
    assert!(WatchState::load(state.path()).alerted.contains_key(&PathBuf::from("/")));

    // The next hourly run: already said today.
    assert_eq!(watch::run_once(&ctx, state.path(), &app, &render).len(), 0);
    assert_eq!(runner.call_lines().len(), 2);
}
