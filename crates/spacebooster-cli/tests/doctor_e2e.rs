//! `spacebooster doctor --reconstruct` against a real quarantine session whose state
//! database was lost. Moved here from spacebooster-core's quarantine e2e tests when
//! `doctor` moved into the command-line crate.

#![allow(clippy::unwrap_used, reason = "test")]

use std::time::Duration;

use spacebooster_core::{
    db,
    quarantine::{self, QuarantineOutcome},
};
use spacebooster_testkit::{IsolatedHome, delete_target, write_file};

#[test]
fn doctor_reconstruct_rebuilds_session_from_manifest() {
    let _env = IsolatedHome::new();
    let work = tempfile::tempdir().unwrap();

    // 1. Set up a real quarantine session with one item.
    let f = work.path().join("payload.bin");
    write_file(&f, b"do-not-lose-me-after-db-loss").unwrap();
    let target = delete_target("t-recon", "recon test", &f);

    let mut session = quarantine::Session::begin(Duration::from_secs(3600)).unwrap();
    assert!(matches!(session.quarantine(&target), QuarantineOutcome::Moved { .. }));
    let mut conn = db::open().unwrap();
    let meta = session.commit(&mut conn).unwrap();
    drop(conn);

    let session_dir = db::quarantine_root().join(&meta.id);
    let manifest = session_dir.join("MANIFEST.json");
    assert!(manifest.is_file(), "manifest sidecar should exist pre-nuke");

    // 2. Disaster: nuke state.db (and WAL/SHM sidecars). The
    //    quarantine *files* and the MANIFEST.json sidecar survive,
    //    because they live in a different directory.
    let db_path = db::db_path();
    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_file(db_path.with_extension("db-wal"));
    let _ = std::fs::remove_file(db_path.with_extension("db-shm"));

    // 3. Doctor with --reconstruct should re-import from manifests.
    //    (It opens its own connection via db::open, which honours our
    //    isolated state directory.)
    let verdict = spacebooster_cli::doctor::run(/*reconstruct=*/ true).unwrap();
    // Verdict can be Healthy or Warnings; the contract we care about
    // is that nothing failed catastrophically.
    assert!(
        !matches!(verdict, spacebooster_cli::doctor::DoctorVerdict::Errors),
        "doctor should not return Errors after a clean reimport"
    );

    // 4. The session should be back in the DB and the item rows too.
    let conn = db::open().unwrap();
    let sessions = quarantine::list_sessions(&conn, false).unwrap();
    assert!(sessions.iter().any(|s| s.id == meta.id), "reimported session should show up in list_sessions");
    let items = quarantine::list_items(&conn, &meta.id).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].target_id, "t-recon");
}
