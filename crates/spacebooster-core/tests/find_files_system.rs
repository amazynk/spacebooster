//! Screenshots, phone backups, Time Machine local snapshots and
//! making room for an update, against fake homes.

#![allow(clippy::unwrap_used, reason = "test")]

use spacebooster_core::find::{
    FakeRunner, FindOptions, FindResult, Section, TargetOs, find_all, goals,
    model::{Action, UsedSource},
    runner::CmdOutput,
};
use spacebooster_testkit::{FakeSystem, fixture_options, fixtures};

fn search(fs: &FakeSystem, runner: FakeRunner, sections: &[Section]) -> FindResult {
    let opts = FindOptions { sections: Some(sections.to_vec()), ..FindOptions::default() };
    find_all(fs.context(runner), opts)
}

#[test]
fn mac_screenshots_come_from_the_configured_folder_and_the_desktop() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let shots = fs.home().join("Pictures/Shots");
    fs.file(&shots.join("anything.png"), 2048);
    fs.file(&shots.join("notes.txt"), 2048);
    let desktop = fs.home().join("Desktop");
    fs.file(&desktop.join("Screenshot 2026-03-05 at 10.11.12.png"), 4096);
    fs.file(&desktop.join("Screen Recording 2026-03-05 at 10.12.00.mov"), 8192);
    fs.file(&desktop.join("holiday.png"), 4096);
    let runner = FakeRunner::new().respond(
        "defaults read com.apple.screencapture location",
        CmdOutput::ok(format!("{}\n", shots.display())),
    );

    let r = search(&fs, runner, &[Section::Screenshots]);
    let items: Vec<_> = r.groups.iter().flat_map(|g| &g.items).collect();
    let names: Vec<String> =
        items.iter().map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert!(names.contains(&"anything.png".to_string()), "everything in the screenshot folder counts");
    assert!(names.iter().any(|n| n.starts_with("Screen Recording")));
    assert!(!names.contains(&"holiday.png".to_string()), "a Desktop picture not named like a screenshot");
    assert!(!names.contains(&"notes.txt".to_string()), "only pictures and videos");
    assert!(items.iter().all(|f| f.personal && !f.recommended), "never ticked");
    assert!(r.groups.iter().all(|g| g.id.starts_with("screenshots.") && g.section == Section::Screenshots));
}

#[test]
fn windows_screenshots_and_game_bar_captures() {
    let fs = FakeSystem::new(TargetOs::Windows);
    fs.file(&fs.layout.pictures.join("Screenshots/Screenshot (12).png"), 2048);
    fs.file(&fs.layout.videos.join("Captures/Game 2026-01-01.mp4"), 4096);
    let r = search(&fs, FakeRunner::new(), &[Section::Screenshots]);
    assert_eq!(r.groups.iter().flat_map(|g| &g.items).count(), 2);
}

#[test]
fn phone_backups_on_mac_and_windows() {
    let mac = FakeSystem::new(TargetOs::MacOs);
    let dir = mac.home().join("Library/Application Support/MobileSync/Backup/0000-AAAA");
    mac.file_with(
        &dir.join("Info.plist"),
        b"<plist><dict><key>Device Name</key><string>Ana's iPhone</string><key>Last Backup Date</key><date>2025-01-02T03:04:05Z</date></dict></plist>",
    );
    mac.file(&dir.join("Manifest.db"), 64 * 1024);
    let r = search(&mac, FakeRunner::new(), &[Section::Backups]);
    let f = &r.groups[0].items[0];
    assert_eq!(r.groups[0].section, Section::Backups);
    assert!(f.personal && !f.recommended);
    assert_eq!(f.used_source, Some(UsedSource::BackedUp));
    assert!(f.label.as_ref().unwrap().render_en().starts_with("Ana's iPhone"));

    let win = FakeSystem::new(TargetOs::Windows);
    win.file(
        &win.layout.roaming_app_data.join("Apple Computer/MobileSync/Backup/0000-BBBB/Manifest.db"),
        4096,
    );
    win.file(&win.home().join("Apple/MobileSync/Backup/0000-CCCC/Manifest.db"), 4096);
    let r = search(&win, FakeRunner::new(), &[Section::Backups]);
    assert_eq!(r.groups[0].items.len(), 2, "both places iTunes and Apple Devices use");
}

#[test]
fn time_machine_local_snapshots_but_not_os_update_ones() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let runner = FakeRunner::new().respond(
        "tmutil listlocalsnapshots /",
        CmdOutput::ok(
            "Snapshots for volume group containing disk /:\n\
             com.apple.TimeMachine.2026-11-20-101112.local\n\
             com.apple.os.update-182F06D70C9D02A9\n",
        ),
    );
    let r = search(&fs, runner, &[Section::System]);
    let g = r.groups.iter().find(|g| g.id == "system.mac.snapshots").expect("snapshots group");
    assert_eq!(g.items.len(), 1, "update snapshots belong to macOS");
    let f = &g.items[0];
    assert!(f.action.needs_confirmation(), "can't be undone");
    assert!(f.size_estimated && !f.recommended);
    let Action::OsCommand { command } = &f.action else { panic!("{:?}", f.action) };
    assert_eq!(command.args, vec!["deletelocalsnapshots", "2026-11-20-101112"]);
}

#[test]
fn making_room_takes_safe_items_only_and_stops_at_the_number() {
    let mut fs = FakeSystem::new(TargetOs::Linux);
    fixtures::downloads(&fs);
    fixtures::trash(&mut fs);
    fixtures::app_caches(&fs);
    let runner = fixtures::system_junk(&fs);
    let r = find_all(fs.context(runner), fixture_options());
    let all = goals::room_for(&r.groups, u64::MAX);
    assert!(!all.enough && !all.picks.is_empty());
    assert!(all.picks.iter().all(|f| f.action.is_undoable() && !f.personal), "only what can be undone");
    let first = all.picks[0].size;
    let some = goals::room_for(&r.groups, first);
    assert_eq!(some.picks.len(), 1, "stops as soon as the number is reached");
    assert!(some.enough);
}
