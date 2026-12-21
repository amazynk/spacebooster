//! The desktop engine against a fake Windows system (`C:\Users\alice`), on any host.

#![allow(clippy::unwrap_used, reason = "test")]

mod common;

use common::{anything_under, finding, group, has_group, in_group, run};
use spacebooster_core::find::{FakeRunner, TargetOs, model::Action};
use spacebooster_testkit::{FakeSystem, fixture_options, fixtures};

#[test]
fn downloads_match_installers_against_program_files() {
    let fs = FakeSystem::new(TargetOs::Windows);
    let d = fixtures::downloads(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let (g, f) = finding(&r, &d.installed_installer).unwrap();
    assert_eq!(g.id, "downloads.installers");
    assert_eq!(f.note.as_ref().unwrap().render_en(), "Installed as Mozilla Firefox");
    assert!(finding(&r, &d.unknown_installer).is_none());
    assert!(in_group(&r, "downloads.disk-images", &d.iso));
    assert!(in_group(&r, "downloads.partial", &d.stale_partial));
}

#[test]
fn recycle_bin_per_drive() {
    let mut fs = FakeSystem::new(TargetOs::Windows);
    let bins = fixtures::trash(&mut fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let g = group(&r, "trash");
    for bin in &bins {
        let f = g.items.iter().find(|f| f.path == *bin).unwrap();
        assert!(matches!(&f.action, Action::EmptyTrash { drive, .. } if bin.starts_with(drive)));
    }
}

#[test]
fn system_junk_user_parts_quarantine_and_os_parts_need_admin() {
    let fs = FakeSystem::new(TargetOs::Windows);
    fixtures::system_junk(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());

    let temp = group(&r, "system.win.temp");
    let user_temp = temp.items.iter().find(|f| f.path == fs.layout.temp).unwrap();
    assert!(user_temp.recommended);
    assert_eq!(user_temp.action, Action::Quarantine { contents_only: true, min_age_days: Some(1) });
    assert_eq!(user_temp.size, 32 * 1024, "only files older than a day count; the fresh one is skipped");
    let sys_temp = temp.items.iter().find(|f| f.path == fs.layout.windir.join("Temp")).unwrap();
    assert!(!sys_temp.recommended, "system Temp needs admin");
    assert_eq!(sys_temp.note.as_ref().unwrap().id, "needs-admin");

    assert!(has_group(&r, "system.win.crash-dumps"));
    let thumbs = group(&r, "system.win.thumbnails");
    assert_eq!(thumbs.items.len(), 1, "only thumbcache_*/iconcache_* files");
    assert!(has_group(&r, "system.win.error-reports"));

    let dopt = &group(&r, "system.win.delivery-optimization").items[0];
    let Action::OsCommand { command } = &dopt.action else { panic!() };
    assert!(command.needs_elevation && command.program == "powershell.exe");

    let wu = group(&r, "system.win.update-cleanup");
    assert_eq!(wu.notice.as_ref().unwrap().id, "needs-admin");
    let Action::OsCommand { command } = &wu.items[0].action else { panic!() };
    assert_eq!(command.display(), "dism.exe /Online /Cleanup-Image /StartComponentCleanup");
    assert!(wu.items[0].size_estimated);

    let old = &group(&r, "system.win.windows-old").items[0];
    let Action::OsCommand { command } = &old.action else { panic!() };
    assert_eq!(command.display(), "cleanmgr.exe /AUTOCLEAN");
    assert!(old.size > 0 && !old.recommended && old.action.needs_confirmation());
}

#[test]
fn elevated_engine_can_tick_admin_only_user_level_items() {
    let fs = FakeSystem::new(TargetOs::Windows);
    fixtures::system_junk(&fs);
    let r = run(&fs, FakeRunner::new().elevated(true), fixture_options());
    let temp = group(&r, "system.win.temp");
    let sys_temp = temp.items.iter().find(|f| f.path == fs.layout.windir.join("Temp")).unwrap();
    assert!(sys_temp.note.is_none());
    assert!(group(&r, "system.win.update-cleanup").notice.is_none());
}

#[test]
fn caches_apps_and_leftovers() {
    let fs = FakeSystem::new(TargetOs::Windows);
    let c = fixtures::app_caches(&fs);
    let a = fixtures::apps(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    assert!(in_group(&r, "caches.browsers", &c.browser_cache));
    assert!(in_group(&r, "caches.messaging", &c.signal_cache));
    assert!(in_group(&r, "caches.games", &c.game_cache));
    assert!(!anything_under(&r, &c.signal_messages));

    let (g, app) = finding(&r, &a.unused_app).unwrap();
    assert_eq!(g.id, "apps.unused");
    let Action::OpenUninstaller { command } = &app.action else { panic!() };
    assert_eq!(command.display(), "explorer.exe ms-settings:appsfeatures");
    assert!(app.size >= 256 * 1024);
    assert!(in_group(&r, "apps.leftovers", &a.leftover));
    assert!(finding(&r, &a.live_data).is_none());
}

#[test]
fn onedrive_files_offer_keep_online_only() {
    let fs = FakeSystem::new(TargetOs::Windows);
    let cloud = fixtures::cloud(&fs);
    let large = fixtures::large_files(&fs);
    let r = run(&fs, FakeRunner::new(), fixture_options());
    let (g, f) = finding(&r, &cloud.big_local).unwrap();
    assert_eq!(g.id, "cloud.online-only");
    let Action::MakeOnlineOnly { command, .. } = &f.action else { panic!() };
    assert_eq!(command.program, "attrib");
    assert_eq!(command.args[..2], ["+U".to_string(), "-P".to_string()]);
    assert!(!f.recommended, "offered, not ticked");
    assert!(in_group(&r, "large.videos", &large.video));
    assert!(finding(&r, &large.hidden).is_none(), "AppData is never searched for large files");
}
