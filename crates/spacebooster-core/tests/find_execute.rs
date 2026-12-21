//! Carrying out findings: quarantine with undo, the Trash, OS commands only with confirmation,
//! and the safety re-checks. Everything runs in an isolated state home against fake systems
//! and a fake runner.

#![allow(clippy::unwrap_used, reason = "test")]

mod common;

use std::path::PathBuf;

use common::{finding, group, run};
use spacebooster_core::{
    db,
    find::{
        ExecOptions, ExecStatus, FakeRunner, Removal, TargetOs, execute,
        model::{Action, FileType, Finding, FindingKind, OsCommand, RiskLevel},
        runner::CmdOutput,
    },
    quarantine::{self, RestoreOutcome, RestoreStrategy},
};
use spacebooster_testkit::{FakeSystem, IsolatedHome, fixture_options, fixtures};

#[test]
fn recommended_findings_quarantine_and_undo_brings_them_back() {
    let _home = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Linux);
    let d = fixtures::downloads(&fs);
    let c = fixtures::app_caches(&fs);
    let ctx = fs.context(FakeRunner::new());
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let picked: Vec<&Finding> = r.groups.iter().flat_map(|g| &g.items).filter(|f| f.recommended).collect();
    assert!(picked.iter().any(|f| f.path == d.installed_installer));
    assert!(picked.iter().all(|f| f.path != d.old_document), "personal files are never ticked");

    let report = execute(&ctx, &picked, &ExecOptions::default()).unwrap();
    let session = report.quarantine_session.clone().unwrap();
    assert!(report.freed_bytes > 0);
    assert!(
        report.outcomes.iter().all(|o| matches!(o.status, ExecStatus::Done { .. })),
        "{:#?}",
        report.outcomes
    );
    assert!(!d.installed_installer.exists());
    assert!(!d.stale_partial.exists());
    assert!(c.browser_cache.is_dir(), "a cache folder stays; only its contents move");
    assert!(std::fs::read_dir(&c.browser_cache).unwrap().next().is_none());
    assert!(c.signal_messages.exists(), "chat data is untouched");
    assert!(d.old_document.exists());

    // Undo.
    let mut conn = db::open().unwrap();
    let outcomes = quarantine::restore_session(&mut conn, &session, RestoreStrategy::Refuse).unwrap();
    assert!(outcomes.iter().all(|o| matches!(o, RestoreOutcome::Restored { .. })));
    assert!(d.installed_installer.exists());
    assert!(c.browser_cache.join("Cache_Data/data_1").exists());
}

#[test]
fn contents_with_a_minimum_age_leave_fresh_files() {
    let _home = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Windows);
    fixtures::system_junk(&fs);
    let ctx = fs.context(FakeRunner::new());
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let temp = group(&r, "system.win.temp").items.iter().find(|f| f.path == fs.layout.temp).unwrap().clone();
    let report = execute(&ctx, &[&temp], &ExecOptions::default()).unwrap();
    assert!(matches!(report.outcomes[0].status, ExecStatus::Done { bytes } if bytes == 32 * 1024));
    assert!(!fs.layout.temp.join("old-setup.log").exists());
    assert!(fs.layout.temp.join("in-use.tmp").exists(), "files changed in the last day stay");
}

#[test]
fn irreversible_commands_need_confirmation_and_admin() {
    let _home = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Linux);
    let runner = fixtures::system_junk(&fs);
    let r = run(&fs, runner, fixture_options());
    let journal = group(&r, "system.linux.journal").items[0].clone();

    // Not confirmed: skipped, nothing runs.
    let ctx = fs.context(FakeRunner::new().elevated(true));
    let rep = execute(&ctx, &[&journal], &ExecOptions::default()).unwrap();
    let ExecStatus::Skipped { reason } = &rep.outcomes[0].status else { panic!() };
    assert_eq!(reason.id, "skip-needs-confirmation");

    // Confirmed but not elevated: explained, nothing runs.
    let runner = FakeRunner::new().respond("journalctl --vacuum-size=500M", CmdOutput::default());
    let ctx = fs.context(runner);
    let opts = ExecOptions { confirm_irreversible: true, ..ExecOptions::default() };
    let rep = execute(&ctx, &[&journal], &opts).unwrap();
    let ExecStatus::Skipped { reason } = &rep.outcomes[0].status else { panic!() };
    assert_eq!(reason.id, "needs-admin-command");

    // Confirmed and elevated: runs through the runner (a fake: nothing real happens).
    let fake = std::sync::Arc::new(
        FakeRunner::new().elevated(true).respond("journalctl --vacuum-size=500M", CmdOutput::default()),
    );
    let ctx = spacebooster_core::find::FindContext::new(fs.layout.clone(), fake.clone());
    let rep = execute(&ctx, &[&journal], &opts).unwrap();
    assert!(matches!(rep.outcomes[0].status, ExecStatus::Done { .. }));
    assert_eq!(fake.call_lines(), vec!["journalctl --vacuum-size=500M"]);
}

#[test]
fn emptying_the_trash_goes_through_the_os_only_when_confirmed() {
    let _home = IsolatedHome::new();
    let mut fs = FakeSystem::new(TargetOs::Linux);
    let bins = fixtures::trash(&mut fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let items: Vec<&Finding> = group(&r, "trash").items.iter().collect();
    let fake = std::sync::Arc::new(FakeRunner::new());
    let ctx = spacebooster_core::find::FindContext::new(fs.layout.clone(), fake.clone());

    execute(&ctx, &items, &ExecOptions::default()).unwrap();
    assert_eq!(fake.emptied(), [] as [std::path::PathBuf; 0]);

    let opts = ExecOptions { confirm_irreversible: true, ..ExecOptions::default() };
    execute(&ctx, &items, &opts).unwrap();
    let mut emptied = fake.emptied();
    emptied.sort();
    let mut expected = bins.clone();
    expected.sort();
    assert_eq!(emptied, expected);
    assert!(bins[0].join("files/deleted.txt").exists(), "the engine itself never deletes from a bin");
}

#[test]
fn keep_online_only_runs_the_provider_command() {
    let _home = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Windows);
    let c = fixtures::cloud(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let (_, f) = finding(&r, &c.big_local).unwrap();
    // The path as the search found it: on Windows the fixture's own spelling mixes separators.
    let line = format!("attrib +U -P {}", f.path.display());
    let fake = std::sync::Arc::new(FakeRunner::new().respond(&line, CmdOutput::default()));
    let ctx = spacebooster_core::find::FindContext::new(fs.layout.clone(), fake.clone());
    let rep = execute(&ctx, &[f], &ExecOptions::default()).unwrap();
    assert!(matches!(rep.outcomes[0].status, ExecStatus::Done { .. }), "{:?}", rep.outcomes[0].status);
    assert_eq!(fake.call_lines(), vec![line]);
    assert!(c.big_local.exists(), "nothing is deleted");
}

fn handmade(path: PathBuf) -> Finding {
    Finding::new("test", path, 1, FindingKind::File, FileType::Other, RiskLevel::Safe, Action::quarantine())
}

#[test]
fn synced_and_protected_paths_are_refused_even_if_asked() {
    let _home = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Linux);
    let c = fixtures::cloud(&fs);
    let ctx = fs.context(FakeRunner::new());
    let synced = handmade(c.synced_copy.clone());
    let home = handmade(fs.home().to_path_buf());
    let docs = handmade(fs.layout.documents.clone());
    let rep = execute(&ctx, &[&synced, &home, &docs], &ExecOptions::default()).unwrap();
    let ids: Vec<String> = rep
        .outcomes
        .iter()
        .map(|o| match &o.status {
            ExecStatus::Skipped { reason } => reason.id.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(ids, ["skip-synced", "skip-protected", "skip-protected"]);
    assert!(c.synced_copy.exists() && fs.layout.documents.exists());
    assert!(rep.quarantine_session.is_none(), "no empty session is recorded");
}

#[test]
fn system_trash_removal_and_dry_run() {
    let _home = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Linux);
    let d = fixtures::downloads(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let (_, iso) = finding(&r, &d.iso).unwrap();

    let ctx = fs.context(FakeRunner::new());
    let dry = ExecOptions { dry_run: true, ..ExecOptions::default() };
    let rep = execute(&ctx, &[iso], &dry).unwrap();
    assert!(matches!(rep.outcomes[0].status, ExecStatus::WouldRun { .. }));
    assert!(d.iso.exists());

    let trash_dir = fs.root().join("fake-trash");
    let fake = std::sync::Arc::new(FakeRunner::new().with_trash_dir(trash_dir.clone()));
    let ctx = spacebooster_core::find::FindContext::new(fs.layout.clone(), fake.clone());
    let opts = ExecOptions { removal: Removal::SystemTrash, ..ExecOptions::default() };
    let rep = execute(&ctx, &[iso], &opts).unwrap();
    assert!(matches!(rep.outcomes[0].status, ExecStatus::Done { .. }));
    assert_eq!(fake.trashed(), vec![d.iso.clone()]);
    assert!(trash_dir.join(d.iso.file_name().unwrap()).exists());
    assert!(rep.quarantine_session.is_none());
}

#[test]
fn info_only_and_kept_items_do_nothing() {
    let _home = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Linux);
    let p = fs.file(&fs.home().join("x.bin"), 10);
    let mut keep = handmade(p.clone());
    keep.action = Action::Keep;
    let mut cmd = handmade(p.clone());
    cmd.action = Action::OsCommand { command: OsCommand::new("rm", &["-rf", "/"]).reversible() };
    let fake = std::sync::Arc::new(FakeRunner::new());
    let ctx = spacebooster_core::find::FindContext::new(fs.layout.clone(), fake.clone());
    let rep = execute(&ctx, &[&keep], &ExecOptions::default()).unwrap();
    assert!(matches!(rep.outcomes[0].status, ExecStatus::Skipped { .. }));
    // An unscripted command fails in the fake instead of running.
    let rep = execute(&ctx, &[&cmd], &ExecOptions::default()).unwrap();
    assert!(matches!(rep.outcomes[0].status, ExecStatus::Failed { .. }));
    assert!(p.exists());
}

#[test]
fn uninstallers_are_launched_not_awaited() {
    let _home = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Windows);
    let a = fixtures::apps(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let (_, app) = finding(&r, &a.unused_app).unwrap();
    let fake = std::sync::Arc::new(
        FakeRunner::new().respond("explorer.exe ms-settings:appsfeatures", CmdOutput::default()),
    );
    let ctx = spacebooster_core::find::FindContext::new(fs.layout.clone(), fake.clone());
    let rep = execute(&ctx, &[app], &ExecOptions::default()).unwrap();
    assert_eq!(
        rep.outcomes[0].status,
        ExecStatus::Done { bytes: 0 },
        "nothing is freed until the user uninstalls"
    );
    assert_eq!(fake.call_lines(), vec!["explorer.exe ms-settings:appsfeatures"]);
    assert!(a.unused_app.exists(), "the engine never uninstalls anything itself");
}
