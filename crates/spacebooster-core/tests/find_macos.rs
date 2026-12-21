//! The desktop engine against a fake macOS home (`/Users/alice`), on any host.

#![allow(clippy::unwrap_used, reason = "test")]

mod common;

use common::{anything_under, finding, group, in_group, run};
use spacebooster_core::find::{FakeRunner, TargetOs, model::Action};
use spacebooster_testkit::{FakeSystem, fixture_options, fixtures};

#[test]
fn downloads_and_trash() {
    let mut fs = FakeSystem::new(TargetOs::MacOs);
    let d = fixtures::downloads(&fs);
    let bins = fixtures::trash(&mut fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    assert!(in_group(&r, "downloads.installers", &d.installed_installer));
    assert!(in_group(&r, "downloads.extracted", &d.extracted_archive));
    let trash = group(&r, "trash");
    assert_eq!(trash.notice.as_ref().unwrap().id, "trash-empties-all");
    for b in bins {
        assert!(trash.items.iter().any(|f| f.path == b));
    }
}

#[test]
fn caches_logs_backups_installers_and_mail() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    fixtures::app_caches(&fs);
    fixtures::system_junk(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let l = &fs.layout;

    assert!(in_group(&r, "system.mac.user-caches", &l.library("Caches/com.spotify.client")));
    assert!(!anything_under(&r, &l.library("Caches/com.apple.bird")), "iCloud's sync cache is kept");
    // Chrome's cache is in the browsers group, not counted twice under app caches.
    assert!(in_group(&r, "caches.browsers", &l.library("Caches/Google/Chrome")));
    assert!(!in_group(&r, "system.mac.user-caches", &l.library("Caches/Google")));
    assert!(in_group(&r, "system.mac.logs", &l.library("Logs/Zoom")));

    let backups = group(&r, "system.mac.ios-backups");
    let b = &backups.items[0];
    assert!(b.personal && !b.recommended);
    assert_eq!(b.label.as_ref().unwrap().render_en(), "Alice's iPhone, backed up 2023-05-01");

    let inst = &group(&r, "system.mac.installers").items[0];
    assert_eq!(inst.label.as_ref().unwrap().render_en(), "Install macOS Sonoma");
    assert!(!inst.recommended);
    let mail = &group(&r, "system.mac.mail-downloads").items[0];
    assert!(mail.personal && !mail.recommended);
}

#[test]
fn apps_reveal_in_finder_and_skip_apple_apps() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let a = fixtures::apps(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let (_, app) = finding(&r, &a.unused_app).unwrap();
    let Action::OpenUninstaller { command } = &app.action else { panic!() };
    assert_eq!(command.program, "open");
    assert_eq!(command.args[0], "-R");
    assert!(app.size >= 256 * 1024);
    assert!(
        finding(&r, &fs.layout.sys("Applications/Safari.app")).is_none(),
        "Apple's own apps are not offered"
    );
    assert!(in_group(&r, "apps.leftovers", &a.leftover));
    assert!(finding(&r, &a.live_data).is_none());
}

#[test]
fn icloud_files_offer_brctl_evict() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let c = fixtures::cloud(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let (_, f) = finding(&r, &c.big_local).unwrap();
    let Action::MakeOnlineOnly { command, .. } = &f.action else { panic!() };
    assert_eq!(command.program, "brctl");
    assert_eq!(command.args[0], "evict");
    // iCloud Drive lives under ~/Library, which the large-file walk skips, but cloud roots are
    // walked on their own for duplicates too.
    let (_, kept) = finding(&r, &c.synced_copy).unwrap();
    assert_eq!(kept.action, Action::Keep);
}

/// Apps that start at login or are opened by another app have no Spotlight date; their data
/// folders say when they last ran.
#[test]
fn apps_without_a_spotlight_date_are_dated_by_their_data() {
    use spacebooster_core::find::{FindOptions, Section, UsedSource, runner::CmdOutput};

    let fs = FakeSystem::new(TargetOs::MacOs);
    let l = &fs.layout;
    let app = |name: &str, id: &str| {
        let path = l.sys(&format!("Applications/{name}.app"));
        fs.file_with(
            &path.join("Contents/Info.plist"),
            format!("<plist><dict><key>CFBundleIdentifier</key><string>{id}</string></dict></plist>")
                .as_bytes(),
        );
        fs.file(&path.join(format!("Contents/MacOS/{name}")), 64 * 1024);
        fs.age_tree(&path, 400);
        path
    };
    let old = app("OldChat", "com.example.oldchat");
    let daily = app("Daily", "com.example.daily");
    let stale_spotlight = app("Agent", "com.example.agent");
    let silent = app("Silent", "com.example.silent");
    // Old data, by name in Application Support (case differs from the app's name).
    fs.file(&l.library("Application Support/oldchat/state.json"), 1024);
    fs.age_tree(&l.library("Application Support/oldchat"), 300);
    // Ran today, in its sandbox container.
    fs.file(&l.library("Containers/com.example.daily/Data/today.db"), 1024);
    // Opened from the Dock 300 days ago, but its preferences changed 250 days ago.
    fs.file(&l.library("Preferences/com.example.agent.plist"), 512);
    fs.age(&l.library("Preferences/com.example.agent.plist"), 250);

    let mut runner = FakeRunner::new();
    for p in [&old, &daily, &silent] {
        runner = runner.respond(
            &format!("mdls -raw -name kMDItemLastUsedDate {}", p.display()),
            CmdOutput::ok("(null)\n"),
        );
    }
    let then = chrono::Utc::now() - chrono::Duration::days(300);
    runner = runner.respond(
        &format!("mdls -raw -name kMDItemLastUsedDate {}", stale_spotlight.display()),
        CmdOutput::ok(format!("{}\n", then.format("%Y-%m-%d %H:%M:%S +0000"))),
    );
    let opts = FindOptions { sections: Some(vec![Section::Apps]), ..fixture_options() };
    let r = run(&fs, runner, opts);
    let now = chrono::Utc::now().timestamp();

    let (_, f) = finding(&r, &old).expect("old data: still unused");
    assert_eq!(f.used_source, Some(UsedSource::Used));
    assert!((now - f.last_used.unwrap()) / 86_400 >= 299);
    assert!(f.note.is_none(), "it has a date now, not \"no sign of use\"");

    assert!(finding(&r, &daily).is_none(), "its data changed today: in use");

    let (_, f) = finding(&r, &stale_spotlight).expect("still unused at 250 days");
    assert_eq!(f.used_source, Some(UsedSource::Used), "the newer of the two dates");
    assert!((now - f.last_used.unwrap()) / 86_400 <= 251);

    let (_, f) = finding(&r, &silent).expect("no signal at all");
    assert!(f.last_used.is_none());
    assert_eq!(f.note.as_ref().unwrap().id, "apps-never-opened");
}

#[test]
fn developer_mode_keeps_its_folders_and_build_outputs_out_of_everyday_groups() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let l = &fs.layout;
    fs.file(&l.library("Caches/pip/http/blob"), 64 * 1024);
    fs.file(&l.library("Caches/com.spotify.client/data"), 64 * 1024);
    let project = fs.home().join("Work/app");
    fs.file(&project.join("Cargo.toml"), 10);
    let big = fs.file(&project.join("target/release/app"), 3 * 1024 * 1024);
    fs.age_tree(&project.join("target"), 400);
    let source: spacebooster_core::find::engine::DeveloperSource = std::sync::Arc::new(|_, _, _| Vec::new());
    let mut opts = fixture_options();
    opts.developer_source = Some(source);

    // Without developer mode, the everyday groups have it all.
    let r = run(&fs, FakeRunner::new(), opts.clone());
    assert!(in_group(&r, "system.mac.user-caches", &l.library("Caches/pip")));
    assert!(finding(&r, &big).is_some(), "the big build output is a large file");

    // With it, pip's cache and the build output are the developer groups' alone.
    opts.developer = true;
    let r = run(&fs, FakeRunner::new(), opts);
    assert!(!in_group(&r, "system.mac.user-caches", &l.library("Caches/pip")));
    assert!(in_group(&r, "system.mac.user-caches", &l.library("Caches/com.spotify.client")));
    assert!(finding(&r, &big).is_none(), "counted once, under Builds");
    assert!(
        r.groups
            .iter()
            .any(|g| g.id.starts_with("builds.") && g.items.iter().any(|f| f.path == project.join("target")))
    );
}
