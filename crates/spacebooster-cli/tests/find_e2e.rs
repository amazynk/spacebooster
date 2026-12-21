//! `spacebooster find` end to end, against fixture trees only.
//!
//! The binary runs with `SPACEBOOSTER_HOME`, `HOME` and the XDG folders pointed into a
//! temporary directory, and `--fixture-root`, which swaps in a fake layout and a runner that
//! refuses every OS operation. The real home, Trash and system are never touched.

#![allow(clippy::unwrap_used, reason = "test")]

use std::{path::Path, process::Command};

use spacebooster_core::find::{FindResult, TargetOs};
use spacebooster_testkit::{FakeSystem, fixtures};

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

fn fixture_args(fs: &FakeSystem, os: &str) -> Vec<String> {
    vec!["--fixture-root".into(), fs.root().display().to_string(), "--fixture-os".into(), os.into()]
}

#[test]
fn find_json_lists_groups_for_each_os() {
    for (os, name) in [(TargetOs::Linux, "linux"), (TargetOs::Windows, "windows"), (TargetOs::MacOs, "macos")]
    {
        let state = tempfile::tempdir().unwrap();
        let fs = FakeSystem::new(os);
        let d = fixtures::downloads(&fs);
        let out = spacebooster(state.path())
            .args(["find", "--json", "--old-days", "180"])
            .args(fixture_args(&fs, name))
            .output()
            .unwrap();
        assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        let r: FindResult = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(r.summary.os, Some(os));
        assert!(r.groups.iter().any(|g| g.id == "downloads.installers"), "{name}");
        assert!(r.finding(&r.groups[0].items[0].id).is_some());
        assert!(r.groups.iter().flat_map(|g| &g.items).any(|f| f.path == d.installed_installer));
    }
}

#[test]
fn find_clean_quarantines_ticked_items_and_undo_restores() {
    let state = tempfile::tempdir().unwrap();
    let fs = FakeSystem::new(TargetOs::Linux);
    let d = fixtures::downloads(&fs);

    let dry = spacebooster(state.path())
        .args(["find", "--clean", "--dry-run"])
        .args(fixture_args(&fs, "linux"))
        .output()
        .unwrap();
    assert!(dry.status.success(), "{}", String::from_utf8_lossy(&dry.stderr));
    assert!(d.installed_installer.exists(), "a dry run changes nothing");

    let out = spacebooster(state.path())
        .args(["find", "--clean", "--json"])
        .args(fixture_args(&fs, "linux"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["clean"]["quarantine_session"].is_string());
    assert!(!d.installed_installer.exists());
    assert!(!d.stale_partial.exists());
    assert!(d.old_document.exists(), "personal files are never cleaned without an explicit pick");
    assert!(d.iso.exists(), "only SAFE items are ticked");

    let undo = spacebooster(state.path()).args(["undo", "--strategy", "refuse"]).output().unwrap();
    assert!(undo.status.success(), "{}", String::from_utf8_lossy(&undo.stderr));
    assert!(d.installed_installer.exists());
    assert!(d.stale_partial.exists());
}

#[test]
fn explicit_select_and_irreversible_needs_confirmation() {
    let state = tempfile::tempdir().unwrap();
    let mut fs = FakeSystem::new(TargetOs::Linux);
    let d = fixtures::downloads(&fs);
    fixtures::trash(&mut fs);
    let out = spacebooster(state.path())
        .args(["find", "--json"])
        .args(fixture_args(&fs, "linux"))
        .output()
        .unwrap();
    let r: FindResult = serde_json::from_slice(&out.stdout).unwrap();
    let old = r.groups.iter().flat_map(|g| &g.items).find(|f| f.path == d.old_document).unwrap();
    let bin = r.groups.iter().find(|g| g.id == "trash").unwrap().items[0].clone();

    let out = spacebooster(state.path())
        .args(["find", "--json", "--select", &old.id, "--select", &bin.id])
        .args(fixture_args(&fs, "linux"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let outcomes = v["clean"]["outcomes"].as_array().unwrap();
    assert_eq!(outcomes[0]["status"], "done", "an explicit pick of a personal file is honoured");
    assert_eq!(outcomes[1]["status"], "skipped");
    assert_eq!(outcomes[1]["reason"]["id"], "skip-needs-confirmation");
    assert!(!d.old_document.exists());
}

#[test]
fn print_ftl_and_human_output() {
    let state = tempfile::tempdir().unwrap();
    let out = spacebooster(state.path()).args(["find", "--print-ftl"]).output().unwrap();
    let ftl = String::from_utf8(out.stdout).unwrap();
    assert!(ftl.contains("trash-title = Trash"));

    let fs = FakeSystem::new(TargetOs::Linux);
    fixtures::downloads(&fs);
    let out =
        spacebooster(state.path()).args(["find", "--all"]).args(fixture_args(&fs, "linux")).output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("You can safely free"), "{text}");
    assert!(text.contains("Installers you already used"));
    assert!(text.contains("id: downloads.installers:"));
}

#[test]
fn watch_once_does_nothing_while_reminders_are_off() {
    // With no `watch.json` (everything off) the scheduled check exits at once, before it looks
    // at a drive or reaches the notification service.
    let state = tempfile::tempdir().unwrap();
    let out = spacebooster(state.path()).args(["watch", "--once"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    let help = spacebooster(state.path()).args(["watch", "--help"]).output().unwrap();
    assert!(String::from_utf8_lossy(&help.stdout).contains("--once"));
    let help = spacebooster(state.path()).args(["app", "--help"]).output().unwrap();
    assert!(String::from_utf8_lossy(&help.stdout).contains("--summary"));
}
