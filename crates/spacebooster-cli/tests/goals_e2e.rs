//! `spacebooster goals` and `spacebooster clean <goal>` end to end, against fixture trees only
//! (see `find_e2e.rs` for how the real home, Trash and system stay untouched).

#![allow(clippy::unwrap_used, reason = "test")]

use std::{path::Path, process::Command};

use spacebooster_core::find::{FindResult, TargetOs};
use spacebooster_testkit::{FakeSystem, fixtures};

/// 2100-01-01: everything in the fixtures is past any "not used for" filter.
const NOW: &str = "4102444800";

fn spacebooster(state: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_spacebooster"));
    c.env("SPACEBOOSTER_HOME", state.join("state"))
        .env("HOME", state.join("home"))
        .env("XDG_DATA_HOME", state.join("xdg-data"))
        .env("XDG_CACHE_HOME", state.join("xdg-cache"))
        .env("XDG_CONFIG_HOME", state.join("xdg-config"))
        .env("NO_COLOR", "1")
        .arg("--no-banner");
    c
}

fn fixture_args(fs: &FakeSystem) -> Vec<String> {
    vec![
        "--fixture-root".into(),
        fs.root().display().to_string(),
        "--fixture-os".into(),
        "linux".into(),
        "--now".into(),
        NOW.into(),
    ]
}

fn json(out: &std::process::Output) -> serde_json::Value {
    assert!(out.status.code() != Some(1), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn goals_rank_the_everyday_areas_with_find_s_numbers() {
    let state = tempfile::tempdir().unwrap();
    let mut fs = FakeSystem::new(TargetOs::Linux);
    fixtures::downloads(&fs);
    fixtures::trash(&mut fs);

    let v =
        json(&spacebooster(state.path()).args(["goals", "--json"]).args(fixture_args(&fs)).output().unwrap());
    let goals = v["goals"].as_array().unwrap();
    let areas: Vec<&str> =
        v["areas"].as_array().unwrap().iter().map(|a| a["area"].as_str().unwrap()).collect();
    assert!(areas.contains(&"files") && areas.contains(&"apps") && areas.contains(&"system"));
    assert!(!areas.contains(&"developer"), "no developer tools in the fixture");
    let by_stale: Vec<u64> = goals.iter().map(|g| g["stale_bytes"].as_u64().unwrap()).collect();
    assert!(by_stale.windows(2).all(|w| w[0] >= w[1]), "ranked by what they free: {by_stale:?}");

    let find: FindResult = serde_json::from_slice(
        &spacebooster(state.path())
            .args([
                "find",
                "--json",
                "--fixture-root",
                &fs.root().display().to_string(),
                "--fixture-os",
                "linux",
            ])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let total: u64 = goals.iter().map(|g| g["total_bytes"].as_u64().unwrap()).sum();
    assert_eq!(total, find.summary.reclaimable_bytes, "goals and find agree");

    let text = spacebooster(state.path()).arg("goals").args(fixture_args(&fs)).output().unwrap();
    assert!(text.status.success());
    let out = String::from_utf8_lossy(&text.stdout);
    assert!(out.contains("Biggest wins on this computer:") && out.contains("Downloads"), "{out}");
}

#[test]
fn clean_lists_by_default_and_moves_only_ticked_items_with_yes() {
    let state = tempfile::tempdir().unwrap();
    let fs = FakeSystem::new(TargetOs::Linux);
    let d = fixtures::downloads(&fs);

    let listed =
        spacebooster(state.path()).args(["clean", "downloads"]).args(fixture_args(&fs)).output().unwrap();
    assert!(listed.status.success(), "{}", String::from_utf8_lossy(&listed.stderr));
    assert!(String::from_utf8_lossy(&listed.stdout).contains("--yes"));
    assert!(d.installed_installer.exists(), "listing changes nothing");

    let v = json(
        &spacebooster(state.path())
            .args(["clean", "downloads", "--json"])
            .args(fixture_args(&fs))
            .output()
            .unwrap(),
    );
    assert_eq!(v["goal"], "downloads");
    let items: Vec<&serde_json::Value> =
        v["groups"].as_array().unwrap().iter().flat_map(|g| g["items"].as_array().unwrap()).collect();
    assert!(items.iter().any(|i| i["ticked"] == true));
    assert!(
        items.iter().all(|i| i["id"].as_str().unwrap().starts_with("downloads.")),
        "only this goal's groups"
    );

    let cleaned = spacebooster(state.path())
        .args(["clean", "downloads", "--yes"])
        .args(fixture_args(&fs))
        .output()
        .unwrap();
    assert!(cleaned.status.success(), "{}", String::from_utf8_lossy(&cleaned.stderr));
    assert!(String::from_utf8_lossy(&cleaned.stdout).contains("spacebooster undo"));
    assert!(!d.installed_installer.exists());
    assert!(d.old_document.exists(), "personal files are never ticked");
    assert!(d.iso.exists(), "only SAFE items are ticked");

    let undo = spacebooster(state.path()).args(["undo", "--strategy", "refuse"]).output().unwrap();
    assert!(undo.status.success(), "{}", String::from_utf8_lossy(&undo.stderr));
    assert!(d.installed_installer.exists());
}

#[test]
fn items_that_can_t_be_undone_need_their_own_flag() {
    let state = tempfile::tempdir().unwrap();
    let mut fs = FakeSystem::new(TargetOs::Linux);
    let bins = fixtures::trash(&mut fs);

    let yes = spacebooster(state.path())
        .args(["clean", "trash", "--yes"])
        .args(fixture_args(&fs))
        .output()
        .unwrap();
    assert_eq!(yes.status.code(), Some(2), "the Trash is never ticked, so --yes alone takes nothing");

    let v = json(
        &spacebooster(state.path())
            .args(["clean", "trash", "--json"])
            .args(fixture_args(&fs))
            .output()
            .unwrap(),
    );
    let bin = &v["groups"][0]["items"][0];
    assert_eq!(bin["undoable"], false);
    let id = bin["id"].as_str().unwrap();
    let out = spacebooster(state.path())
        .args(["clean", "trash", "--yes", "--only", id])
        .args(fixture_args(&fs))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stdout));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Can't be undone") && text.contains("--allow-permanent"), "{text}");
    assert!(bins.iter().all(|b| b.exists()), "nothing permanent happens without --allow-permanent");
}

#[test]
fn goal_names_ages_and_exit_codes() {
    let state = tempfile::tempdir().unwrap();
    let fs = FakeSystem::new(TargetOs::Linux);

    let list = spacebooster(state.path()).arg("clean").output().unwrap();
    assert!(list.status.success());
    let text = String::from_utf8_lossy(&list.stdout);
    assert!(text.contains("downloads") && text.contains("developer"), "{text}");

    let bad = spacebooster(state.path()).args(["clean", "nope"]).args(fixture_args(&fs)).output().unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("no goal `nope`"));

    let empty =
        spacebooster(state.path()).args(["clean", "caches"]).args(fixture_args(&fs)).output().unwrap();
    assert_eq!(empty.status.code(), Some(2), "nothing to clean");

    let wrong_age =
        spacebooster(state.path()).args(["clean", "downloads", "--unused", "6x"]).output().unwrap();
    assert_eq!(wrong_age.status.code(), Some(2), "clap rejects the age");
    assert!(String::from_utf8_lossy(&wrong_age.stderr).contains("d, w, m or y"));
}

#[test]
fn making_room_for_an_update_lists_then_cleans_with_yes() {
    let state = tempfile::tempdir().unwrap();
    let fs = FakeSystem::new(TargetOs::Linux);
    let d = fixtures::downloads(&fs);

    let missing =
        spacebooster(state.path()).args(["clean", "update"]).args(fixture_args(&fs)).output().unwrap();
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("--need"));

    let v = json(
        &spacebooster(state.path())
            .args(["clean", "update", "--need", "1K", "--json"])
            .args(fixture_args(&fs))
            .output()
            .unwrap(),
    );
    assert_eq!(v["enough"], true);
    assert_eq!(v["picks"].as_array().unwrap().len(), 1, "one item is enough for 1 KiB");
    assert!(d.installed_installer.exists(), "listing changes nothing");

    let out = spacebooster(state.path())
        .args(["clean", "update", "--need", "1T", "--yes"])
        .args(fixture_args(&fs))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!d.installed_installer.exists(), "a SAFE installer goes to quarantine");
    assert!(d.old_document.exists(), "personal files are never taken to make room");
}
