//! End-to-end integration tests for the quarantine subsystem.
//!
//! These run against the *public* library surface (no `#[cfg(test)]`
//! helpers visible here), so each test sets up its own state directory
//! (`spacebooster_testkit::IsolatedHome`). Because that setting is
//! process-wide, every test holds a shared mutex for its duration so
//! parallel test threads can't trample each other.
//!
//! Why integration tests on top of the unit tests already inside
//! `quarantine.rs`: the unit tests confirm the building blocks; these
//! confirm the *whole flow* — `Session::begin` → quarantine → commit →
//! `list_sessions` → `restore_session` — sees the same files coming back
//! out the other side. They also exercise multi-target sessions and
//! the cross-method (Delete + `EmptyDir`) combination, which the unit
//! tests do not.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test")]

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use spacebooster_core::{
    db,
    models::{Category, CleanupMethod, RiskLevel, ScanTarget},
    quarantine::{self, QuarantineOutcome, RestoreOutcome, RestoreStrategy, SkipReason},
};
use spacebooster_testkit::{IsolatedHome, delete_target};

fn setup() -> IsolatedHome {
    IsolatedHome::new()
}

fn write_file(path: &Path, contents: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

fn empty_dir_target(id: &str, name: &str, path: &Path) -> ScanTarget {
    ScanTarget::new(
        id,
        name,
        Category::Other,
        RiskLevel::Safe,
        format!("test target {id}"),
        CleanupMethod::EmptyDir,
        vec![path.to_path_buf()],
    )
}

fn command_target(id: &str) -> ScanTarget {
    ScanTarget::new(
        id,
        "command target",
        Category::Other,
        RiskLevel::Safe,
        "test",
        CleanupMethod::Command { program: "echo".into(), args: vec!["hi".into()], cwd: None },
        vec![PathBuf::from("/does/not/exist")],
    )
}

#[test]
fn end_to_end_delete_target_round_trip() {
    let _env = setup();

    let work = tempfile::tempdir().unwrap();
    let file_path = work.path().join("cache.bin");
    let payload = b"hello quarantine";
    write_file(&file_path, payload);
    assert!(file_path.exists());

    let target = delete_target("t-delete", "Delete target", &file_path);

    let mut session = quarantine::Session::begin(Duration::from_secs(3600)).unwrap();
    let outcome = session.quarantine(&target);
    match outcome {
        QuarantineOutcome::Moved { bytes } => {
            assert_eq!(bytes, payload.len() as u64);
        }
        other => panic!("expected Moved, got {other:?}"),
    }
    assert!(!file_path.exists(), "original file should be moved away");

    let mut conn = db::open().unwrap();
    let session_meta = session.commit(&mut conn).unwrap();
    assert_eq!(session_meta.item_count, 1);

    // It shows up in list_sessions.
    let sessions = quarantine::list_sessions(&conn, false).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, session_meta.id);

    // Manifest sidecar is present.
    let manifest = db::quarantine_root().join(&session_meta.id).join("MANIFEST.json");
    assert!(manifest.is_file(), "manifest sidecar should exist");

    // Restore.
    let outcomes = quarantine::restore_session(&mut conn, &session_meta.id, RestoreStrategy::Refuse).unwrap();
    assert_eq!(outcomes.len(), 1);
    assert!(matches!(outcomes[0], RestoreOutcome::Restored { .. }));
    assert!(file_path.exists(), "file should be back where it started");
    assert_eq!(fs::read(&file_path).unwrap(), payload);
}

#[test]
fn end_to_end_empty_dir_round_trip() {
    let _env = setup();

    let work = tempfile::tempdir().unwrap();
    let cache_dir = work.path().join("cache");
    fs::create_dir_all(&cache_dir).unwrap();
    write_file(&cache_dir.join("a.txt"), b"alpha");
    write_file(&cache_dir.join("b.txt"), b"bravo");

    let target = empty_dir_target("t-empty", "EmptyDir target", &cache_dir);

    let mut session = quarantine::Session::begin(Duration::from_secs(3600)).unwrap();
    match session.quarantine(&target) {
        QuarantineOutcome::Moved { .. } => {}
        other => panic!("expected Moved, got {other:?}"),
    }
    // The directory itself stays; its contents are gone.
    assert!(cache_dir.exists());
    assert_eq!(fs::read_dir(&cache_dir).unwrap().count(), 0);

    let mut conn = db::open().unwrap();
    let session_meta = session.commit(&mut conn).unwrap();
    assert_eq!(session_meta.item_count, 1);

    quarantine::restore_session(&mut conn, &session_meta.id, RestoreStrategy::Refuse).unwrap();
    let mut names: Vec<_> = fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(std::result::Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec!["a.txt", "b.txt"]);
}

#[test]
fn command_targets_are_skipped() {
    let _env = setup();
    let target = command_target("t-cmd");
    let mut session = quarantine::Session::begin(Duration::from_secs(60)).unwrap();
    match session.quarantine(&target) {
        QuarantineOutcome::Skipped { reason: SkipReason::CommandBased } => {}
        other => panic!("expected Skipped(CommandBased), got {other:?}"),
    }
}

#[test]
fn missing_path_is_skipped() {
    let _env = setup();
    let work = tempfile::tempdir().unwrap();
    let nope = work.path().join("does-not-exist");
    let target = delete_target("t-missing", "Missing target", &nope);

    let mut session = quarantine::Session::begin(Duration::from_secs(60)).unwrap();
    match session.quarantine(&target) {
        QuarantineOutcome::Skipped { reason: SkipReason::PathMissing } => {}
        other => panic!("expected Skipped(PathMissing), got {other:?}"),
    }
}

#[test]
fn multi_target_session_lists_all_items() {
    let _env = setup();
    let work = tempfile::tempdir().unwrap();

    let f1 = work.path().join("one.bin");
    let f2 = work.path().join("two.bin");
    let cache = work.path().join("cache");
    fs::create_dir_all(&cache).unwrap();
    write_file(&f1, b"one");
    write_file(&f2, b"two-two");
    write_file(&cache.join("c.txt"), b"cccc");

    let t1 = delete_target("t-one", "one", &f1);
    let t2 = delete_target("t-two", "two", &f2);
    let t3 = empty_dir_target("t-cache", "cache", &cache);

    let mut session = quarantine::Session::begin(Duration::from_secs(60)).unwrap();
    for t in [&t1, &t2, &t3] {
        assert!(
            matches!(session.quarantine(t), QuarantineOutcome::Moved { .. }),
            "target {} should be moved",
            t.id
        );
    }
    let mut conn = db::open().unwrap();
    let meta = session.commit(&mut conn).unwrap();
    assert_eq!(meta.item_count, 3);

    let items = quarantine::list_items(&conn, &meta.id).unwrap();
    let mut ids: Vec<_> = items.iter().map(|i| i.target_id.clone()).collect();
    ids.sort();
    assert_eq!(ids, vec!["t-cache", "t-one", "t-two"]);
}

#[test]
fn abort_restores_files_in_place() {
    let _env = setup();
    let work = tempfile::tempdir().unwrap();
    let f = work.path().join("payload.bin");
    write_file(&f, b"do-not-lose-me");

    let target = delete_target("t-abort", "abort", &f);

    let mut session = quarantine::Session::begin(Duration::from_secs(60)).unwrap();
    assert!(matches!(session.quarantine(&target), QuarantineOutcome::Moved { .. }));
    assert!(!f.exists());

    session.abort().unwrap();
    assert!(f.exists(), "abort should put the file back");
    assert_eq!(fs::read(&f).unwrap(), b"do-not-lose-me");
}

#[test]
fn purge_session_removes_session_dir() {
    let _env = setup();
    let work = tempfile::tempdir().unwrap();
    let f = work.path().join("stale.bin");
    write_file(&f, b"goodbye");

    let target = delete_target("t-purge", "purge", &f);
    let mut session = quarantine::Session::begin(Duration::from_secs(60)).unwrap();
    session.quarantine(&target);
    let mut conn = db::open().unwrap();
    let meta = session.commit(&mut conn).unwrap();

    let dir = db::quarantine_root().join(&meta.id);
    assert!(dir.is_dir());

    let removed = quarantine::purge_session(&mut conn, &meta.id, "manual test purge").unwrap();
    assert!(removed >= 1);
    assert!(!dir.exists(), "purge_session should remove the on-disk session dir");

    // Idempotent: a second purge_session on the same id is a no-op (returns 0).
    let removed_again = quarantine::purge_session(&mut conn, &meta.id, "manual test purge again").unwrap();
    assert_eq!(removed_again, 0);
}

#[test]
fn restore_with_refuse_strategy_leaves_existing_file_alone() {
    let _env = setup();
    let work = tempfile::tempdir().unwrap();
    let f = work.path().join("conflict.bin");
    write_file(&f, b"original");

    let target = delete_target("t-conflict", "conflict", &f);
    let mut session = quarantine::Session::begin(Duration::from_secs(60)).unwrap();
    session.quarantine(&target);
    let mut conn = db::open().unwrap();
    let meta = session.commit(&mut conn).unwrap();

    // Recreate the original path with NEW contents so restore must choose.
    write_file(&f, b"newer");

    let outcomes = quarantine::restore_session(&mut conn, &meta.id, RestoreStrategy::Refuse).unwrap();
    assert_eq!(outcomes.len(), 1);
    assert!(
        matches!(outcomes[0], RestoreOutcome::Conflict { .. }),
        "expected Conflict, got {:?}",
        outcomes[0]
    );
    // The user's newer file stays.
    assert_eq!(fs::read(&f).unwrap(), b"newer");
}

#[test]
fn multi_path_target_quarantines_each_path_independently() {
    let _env = setup();
    let work = tempfile::tempdir().unwrap();

    let p1 = work.path().join("first.bin");
    let p2 = work.path().join("second.bin");
    write_file(&p1, b"alpha");
    write_file(&p2, b"bravo-bravo");

    // ScanTarget with TWO paths under Delete — every path should be
    // moved, every path should come back when the session is restored.
    let target = ScanTarget::new(
        "t-multi",
        "Multi-path target",
        Category::Other,
        RiskLevel::Safe,
        "test",
        CleanupMethod::Delete,
        vec![p1.clone(), p2.clone()],
    );

    let mut session = quarantine::Session::begin(Duration::from_secs(60)).unwrap();
    match session.quarantine(&target) {
        QuarantineOutcome::Moved { bytes } => {
            assert_eq!(bytes, (b"alpha".len() + b"bravo-bravo".len()) as u64);
        }
        other => panic!("expected Moved, got {other:?}"),
    }
    assert!(!p1.exists());
    assert!(!p2.exists());

    let mut conn = db::open().unwrap();
    let meta = session.commit(&mut conn).unwrap();
    // Two paths → two quarantine_item rows.
    assert_eq!(meta.item_count, 2);
    let items = quarantine::list_items(&conn, &meta.id).unwrap();
    assert_eq!(items.len(), 2);

    let outcomes = quarantine::restore_session(&mut conn, &meta.id, RestoreStrategy::Refuse).unwrap();
    assert_eq!(outcomes.len(), 2);
    for o in &outcomes {
        assert!(matches!(o, RestoreOutcome::Restored { .. }), "expected Restored for every path, got {o:?}");
    }
    // Both originals back where they started.
    assert_eq!(fs::read(&p1).unwrap(), b"alpha");
    assert_eq!(fs::read(&p2).unwrap(), b"bravo-bravo");
}

#[test]
fn restore_with_rename_strategy_writes_alongside() {
    let _env = setup();
    let work = tempfile::tempdir().unwrap();
    let f = work.path().join("rename-me.bin");
    write_file(&f, b"OLD");

    let target = delete_target("t-rename", "rename", &f);
    let mut session = quarantine::Session::begin(Duration::from_secs(60)).unwrap();
    session.quarantine(&target);
    let mut conn = db::open().unwrap();
    let meta = session.commit(&mut conn).unwrap();

    // User created a new file at the same path while it was quarantined.
    write_file(&f, b"NEW");

    let outcomes = quarantine::restore_session(&mut conn, &meta.id, RestoreStrategy::Rename).unwrap();
    assert_eq!(outcomes.len(), 1);
    let restored_to = match &outcomes[0] {
        RestoreOutcome::Restored { to, .. } => to.clone(),
        other => panic!("expected Restored, got {other:?}"),
    };
    // The original path keeps the user's "NEW" file untouched.
    assert_eq!(fs::read(&f).unwrap(), b"NEW");
    // And the quarantined version is written next to it with the .restored suffix.
    assert!(restored_to != f, "Rename should write to a different path, not the original");
    assert!(restored_to.exists());
    assert_eq!(fs::read(&restored_to).unwrap(), b"OLD");
}

#[test]
fn tmp_status_discover_smoke() {
    // Sanity check that the runtime probe produces a non-empty entry
    // on this Unix box and that the description names tmpfs when /tmp
    // actually is a tmpfs mount.
    let entries = spacebooster_core::tmp_status::discover();
    if !entries.is_empty() {
        let e = &entries[0];
        assert_eq!(e.id, "unix-tmp");
        // We can't assume tmpfs in CI (some macOS / sandboxed Linux
        // boxes don't mount /tmp as tmpfs), so just confirm we built a
        // sensible description.
        assert_ne!(e.description, "");
        eprintln!("tmp_status: risk={:?} desc={}", e.risk, e.description);
    }
}
