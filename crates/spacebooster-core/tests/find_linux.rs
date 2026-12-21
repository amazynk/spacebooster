//! The desktop engine against a fake Linux home.

#![allow(clippy::unwrap_used, reason = "test")]

mod common;

use common::{anything_under, finding, group, has_group, in_group, run};
use spacebooster_core::find::{
    FakeRunner, Section, TargetOs,
    model::{Action, RiskLevel},
};
use spacebooster_testkit::{FakeSystem, fixture_options, fixtures};

#[test]
fn downloads_are_sorted_into_plain_groups() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let d = fixtures::downloads(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());

    let (_, inst) = finding(&r, &d.installed_installer).unwrap();
    assert!(inst.id.starts_with("downloads.installers:"));
    assert!(inst.recommended, "an installer of an installed app is SAFE to tick");
    assert_eq!(inst.note.as_ref().unwrap().render_en(), "Installed as Google Chrome");

    assert!(
        finding(&r, &d.unknown_installer).is_none(),
        "a recent installer of an unknown app is left alone"
    );
    assert!(in_group(&r, "downloads.disk-images", &d.iso));
    assert!(in_group(&r, "downloads.extracted", &d.extracted_archive));
    assert!(in_group(&r, "downloads.partial", &d.stale_partial));
    assert!(finding(&r, &d.fresh_partial).is_none(), "a download in progress is never offered");

    let (g, old) = finding(&r, &d.old_document).unwrap();
    assert_eq!(g.id, "downloads.old");
    assert!(old.personal && !old.recommended, "old personal files are listed, never ticked");
    assert!(finding(&r, &d.recent_document).is_none());
}

#[test]
fn trash_per_drive_empties_through_the_os() {
    let mut fs = FakeSystem::new(TargetOs::Linux);
    let bins = fixtures::trash(&mut fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let g = group(&r, "trash");
    assert_eq!(g.items.len(), 2);
    for bin in &bins {
        let f = g.items.iter().find(|f| f.path == *bin).unwrap();
        assert!(matches!(f.action, Action::EmptyTrash { .. }));
        assert!(f.action.needs_confirmation() && !f.recommended);
        assert!(f.size > 0);
    }
}

#[test]
fn messaging_caches_never_include_chats() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let c = fixtures::app_caches(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    assert!(in_group(&r, "caches.browsers", &c.browser_cache));
    assert!(in_group(&r, "caches.messaging", &c.signal_cache));
    assert!(in_group(&r, "caches.messaging", &c.telegram_cache));
    assert!(in_group(&r, "caches.games", &c.game_cache));
    assert!(!anything_under(&r, &c.signal_messages), "Signal's message database must never be listed");
    assert!(!anything_under(&r, &c.signal_attachments), "Signal's attachments must never be listed");
    let (_, f) = finding(&r, &c.signal_cache).unwrap();
    assert!(matches!(f.action, Action::Quarantine { contents_only: true, .. }));
}

#[test]
fn system_junk_goes_through_package_managers() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let runner = fixtures::system_junk(&fs);
    let r = run(&fs, runner, fixture_options());

    let thumbs = group(&r, "system.linux.thumbnails");
    assert!(thumbs.items[0].recommended);

    let apt = &group(&r, "system.linux.apt").items[0];
    let Action::OsCommand { command } = &apt.action else { panic!("apt is an OS command") };
    assert_eq!(command.display(), "apt-get clean");
    assert!(command.needs_elevation && !command.reversible);
    assert!(!apt.recommended);
    assert!(
        apt.note.as_ref().unwrap().id.starts_with("needs-admin"),
        "explains it needs admin when not elevated"
    );

    let snap = &group(&r, "system.linux.snap").items[0];
    let Action::OsCommand { command } = &snap.action else { panic!() };
    assert_eq!(command.display(), "snap remove core20 --revision=2182");
    assert!(snap.size > 0);

    let flatpak = group(&r, "system.linux.flatpak");
    assert_eq!(flatpak.items.len(), 1, "only the user installation has unused runtimes");
    let Action::OsCommand { command } = &flatpak.items[0].action else { panic!() };
    assert_eq!(command.display(), "flatpak uninstall --user --unused -y --noninteractive");
    assert_eq!(flatpak.items[0].size, 1_100_000_000);
    assert!(flatpak.items[0].size_estimated);

    let journal = &group(&r, "system.linux.journal").items[0];
    let Action::OsCommand { command } = &journal.action else { panic!() };
    assert_eq!(command.display(), "journalctl --vacuum-size=500M");
    assert_eq!(journal.size, 1_610_612_736 - 500 * 1024 * 1024);
    assert!(journal.action.needs_confirmation());
}

#[test]
fn unused_apps_and_leftovers() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let a = fixtures::apps(&fs);
    let r = run(&fs, FakeRunner::new().with_program("gnome-software"), fixture_options());
    let (g, app) = finding(&r, &a.unused_app).unwrap();
    assert_eq!(g.id, "apps.unused");
    assert!(app.size > 0, "a Flatpak app's size is measured");
    let Action::OpenUninstaller { command } = &app.action else { panic!("{:?}", app.action) };
    assert_eq!(command.display(), "gnome-software --details=org.gimp.GIMP");
    assert!(app.last_used.is_some());

    assert!(in_group(&r, "apps.leftovers", &a.leftover));
    assert!(finding(&r, &a.live_data).is_none(), "data of an installed app is not a leftover");
    assert!(!anything_under(&r, &fs.layout.xdg_config.join("nvim")), "a tool on the search path is in use");
    let (_, left) = finding(&r, &a.leftover).unwrap();
    assert!(!left.recommended && left.risk == RiskLevel::Moderate);
}

#[test]
fn large_files_skip_system_folders_and_are_never_ticked() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let l = fixtures::large_files(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    assert!(in_group(&r, "large.videos", &l.video));
    assert!(in_group(&r, "large.vms", &l.vm));
    let (g, doc) = finding(&r, &l.old_document).unwrap();
    assert_eq!(g.id, "large.documents");
    assert!(doc.last_used.is_some() && doc.note.is_some());
    assert!(finding(&r, &l.hidden).is_none());
    for g in r.groups.iter().filter(|g| g.section == Section::Large) {
        assert!(g.items.iter().all(|f| !f.recommended));
        assert_eq!(g.recommended_bytes, 0);
    }
}

#[test]
fn cloud_folders_count_placeholders_as_zero_and_are_never_junk() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let c = fixtures::cloud(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let usage = r.summary.cloud.iter().find(|u| u.path == c.root).unwrap();
    assert!(usage.local_bytes >= 2 * 1024 * 1024);
    if let Some(p) = &c.placeholder {
        // Sparse on this filesystem: counted online-only, 0 bytes, never read.
        if std::fs::symlink_metadata(p).map_or(1, |m| spacebooster_core::sizing::actual_size(&m)) == 0 {
            assert_eq!(usage.online_only_files, 1);
            assert_eq!(usage.online_only_logical_bytes, 8 * 1024 * 1024);
            assert!(finding(&r, p).is_none());
        }
    }
    // Linux providers have no "online only" command: nothing to offer, and the big synced
    // file is not listed as a large file to delete either.
    assert!(!has_group(&r, "cloud.online-only"));
    assert!(finding(&r, &c.big_local).is_none());
    // Duplicates: the synced copy is kept; the other one can go.
    let (_, kept) = finding(&r, &c.synced_copy).unwrap();
    assert_eq!(kept.action, Action::Keep);
    let (_, other) = finding(&r, &c.unsynced_copy).unwrap();
    assert!(other.action.removes_path());
}

#[test]
fn developer_groups_only_with_the_flag() {
    use std::sync::Arc;

    use spacebooster_core::models::{Category, CleanupMethod, RiskLevel as R, ScanTarget};

    let fs = FakeSystem::new(TargetOs::Linux);
    let mut t = ScanTarget::new(
        "rust-cargo-registry-cache",
        "Cargo registry cache",
        Category::Rust,
        R::Safe,
        "Compressed crate downloads.",
        CleanupMethod::EmptyDir,
        vec![fs.home().join(".cargo/registry/cache")],
    );
    t.size = 4096;
    let mut browser = t.clone();
    browser.id = "br-chrome-cache".into();
    browser.category = Category::Browser;
    let source: spacebooster_core::find::engine::DeveloperSource =
        Arc::new(move |_, _, _| vec![t.clone(), browser.clone()]);

    let mut opts = fixture_options();
    opts.developer_source = Some(source.clone());
    let r = run(&fs, FakeRunner::new(), opts.clone());
    assert!(!r.groups.iter().any(|g| g.developer), "developer groups are hidden without the flag");

    opts.developer = true;
    let r = run(&fs, FakeRunner::new(), opts);
    let dev = group(&r, "packages.rust");
    assert!(dev.developer);
    assert_eq!(dev.items.len(), 1);
    assert!(dev.items[0].recommended);
    assert_eq!(dev.items[0].label.as_ref().unwrap().render_en(), "Cargo registry cache");
    assert!(!has_group(&r, "dev.browsers"), "browser caches belong to the everyday section");
}
