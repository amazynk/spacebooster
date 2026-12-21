//! Simulators and emulators against fake homes, with `simctl` and `ps`
//! scripted through the fake runner.

#![allow(clippy::unwrap_used, reason = "test")]

use std::path::{Path, PathBuf};

use spacebooster_core::find::{
    FakeRunner, FindOptions, FindResult, Section, TargetOs, find_all, goals,
    model::{Action, Finding, Group},
    runner::CmdOutput,
};
use spacebooster_testkit::FakeSystem;

const DEVICES: [(&str, &str, &str, bool, &str); 4] = [
    ("A1", "iPhone 15", "com.apple.CoreSimulator.SimDeviceType.iPhone-15", true, "Shutdown"),
    ("B2", "iPhone 16", "com.apple.CoreSimulator.SimDeviceType.iPhone-16", true, "Booted"),
    ("C3", "iPad Air", "com.apple.CoreSimulator.SimDeviceType.iPad-Air", false, "Shutdown"),
    ("D4", "Apple Watch Ultra", "com.apple.CoreSimulator.SimDeviceType.Apple-Watch-Ultra", true, "Shutdown"),
];

fn devices_json() -> String {
    let dev = |i: usize| {
        let (udid, name, ty, ok, state) = DEVICES[i];
        format!(
            r#"{{"udid":"{udid}","name":"{name}","deviceTypeIdentifier":"{ty}","isAvailable":{ok},"state":"{state}"}}"#
        )
    };
    format!(
        r#"{{"devices":{{"com.apple.CoreSimulator.SimRuntime.iOS-17-4":[{},{}],"com.apple.CoreSimulator.SimRuntime.iOS-16-0":[{}],"com.apple.CoreSimulator.SimRuntime.watchOS-10-0":[{}]}}}}"#,
        dev(0),
        dev(1),
        dev(2),
        dev(3)
    )
}

fn runtime(id: &str, key: &str, platform: &str, size: u64) -> String {
    format!(
        r#""{id}":{{"identifier":"{id}","runtimeIdentifier":"com.apple.CoreSimulator.SimRuntime.{key}","platformIdentifier":"com.apple.platform.{platform}","build":"B{id}","sizeBytes":{size},"lastUsedAt":"2024-01-02T03:04:05Z","path":"/Library/Developer/CoreSimulator/Images/{id}.dmg","deletable":true}}"#
    )
}

fn runtimes_json() -> String {
    format!(
        "{{{},{},{},{}}}",
        runtime("R1", "iOS-17-4", "iphonesimulator", 7_000_000_000),
        runtime("R2", "iOS-18-0", "iphonesimulator", 8_000_000_000),
        runtime("R3", "iOS-15-0", "iphonesimulator", 6_000_000_000),
        runtime("R4", "watchOS-10-0", "watchsimulator", 3_000_000_000),
    )
}

fn result(fs: &FakeSystem, runner: FakeRunner) -> FindResult {
    let opts =
        FindOptions { developer: true, sections: Some(vec![Section::Simulators]), ..FindOptions::default() };
    find_all(fs.context(runner), opts)
}

fn named<'a>(r: &'a FindResult, needle: &str) -> (&'a Group, &'a Finding) {
    r.groups
        .iter()
        .flat_map(|g| g.items.iter().map(move |f| (g, f)))
        .find(|(_, f)| f.label.as_ref().is_some_and(|l| l.render_en().contains(needle)))
        .unwrap_or_else(|| panic!("nothing labelled {needle}"))
}

fn sized(fs: &FakeSystem, dir: &Path, kib: usize) -> PathBuf {
    fs.file(&dir.join("data/blob"), kib * 1024);
    dir.to_path_buf()
}

#[test]
fn apple_simulators_runtimes_device_support_and_previews() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let devices = fs.home().join("Library/Developer/CoreSimulator/Devices");
    for (udid, ..) in DEVICES {
        sized(&fs, &devices.join(udid), 64);
    }
    let support = fs.home().join("Library/Developer/Xcode/iOS DeviceSupport");
    sized(&fs, &support.join("iPhone16,1 17.4 (21E219)"), 32);
    sized(&fs, &support.join("iPhone16,1 18.10 (22A1)"), 32);
    sized(&fs, &fs.home().join("Library/Developer/Xcode/UserData/Previews"), 16);
    let runner = FakeRunner::new()
        .respond("xcrun simctl list devices --json", CmdOutput::ok(devices_json()))
        .respond("xcrun simctl runtime list --json", CmdOutput::ok(runtimes_json()));

    let r = result(&fs, runner);
    assert!(r.groups.iter().all(|g| g.section == Section::Simulators));

    let (g, iphone) = named(&r, "iPhone 15 · iOS 17.4");
    assert_eq!(g.id, "sim.iphone");
    assert!(matches!(iphone.action, Action::Quarantine { .. }) && !iphone.recommended);
    assert!(iphone.last_used.is_some(), "the data folder's date stands in for last booted");

    let (_, booted) = named(&r, "iPhone 16");
    assert!(!booted.action.frees_space(), "a running simulator is never offered");

    let (g, gone) = named(&r, "iPad Air · iOS 16.0");
    assert_eq!(g.id, "sim.ipad");
    assert!(gone.recommended, "an unavailable simulator is SAFE and ticked");

    assert_eq!(named(&r, "Apple Watch Ultra").0.id, "sim.watch");

    // Runtimes: the newest per platform stays; one a running simulator uses stays; one in use
    // by stopped simulators is offered with a warning; an unused older one is offered.
    let (_, newest) = named(&r, "iOS 18.0");
    assert!(!newest.action.frees_space());
    let (_, running) = named(&r, "iOS 17.4 (BR1)");
    assert!(!running.action.frees_space(), "iPhone 16 runs on it");
    let (_, old) = named(&r, "iOS 15.0");
    assert!(old.action.needs_confirmation() && !old.recommended, "can't be undone, never ticked");
    assert_eq!(old.size, 6_000_000_000);
    assert!(!named(&r, "watchOS 10.0").1.action.frees_space(), "the only watchOS runtime is the newest");

    // Device support: newest kept, older SAFE.
    assert!(!named(&r, "18.10").1.action.frees_space(), "18.10 is newer than 17.4");
    assert!(named(&r, "17.4 (21E219)").1.recommended);
    assert!(named(&r, "SwiftUI preview data").1.recommended);

    // The goal sees the same numbers.
    let goal = goals::goal("simulators").unwrap();
    let t = goals::totals(goal, &r.groups, 0, 0);
    assert_eq!(t.total_bytes, r.summary.reclaimable_bytes);
}

#[test]
fn android_emulators_and_system_images() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let avd = fs.home().join(".android/avd");
    let sdk = fs.home().join("Android/Sdk");
    for (name, image, pid) in [
        ("Pixel_7", "system-images/android-34/google_apis/x86_64/", None),
        ("Wear", "system-images/android-33/android-wear/x86_64/", Some("4242")),
        ("Stale_Lock", "system-images/android-34/google_apis/x86_64/", Some("999")),
    ] {
        let dir = sized(&fs, &avd.join(format!("{name}.avd")), 128);
        fs.file_with(
            &dir.join("config.ini"),
            format!("avd.ini.displayname={name}\nimage.sysdir.1={image}\n").as_bytes(),
        );
        fs.file_with(
            &avd.join(format!("{name}.ini")),
            format!("path={}\ntarget=android-{}\n", dir.display(), &image[22..24]).as_bytes(),
        );
        if let Some(pid) = pid {
            fs.file_with(&dir.join("hardware-qemu.ini.lock"), pid.as_bytes());
        }
    }
    sized(&fs, &sdk.join("system-images/android-34/google_apis/x86_64"), 256);
    sized(&fs, &sdk.join("system-images/android-30/default/x86_64"), 256);
    let runner = FakeRunner::new()
        .respond("ps -p 4242 -o comm=", CmdOutput::ok("qemu-system-x86_64\n"))
        .respond("ps -p 999 -o comm=", CmdOutput { status: 1, stdout: String::new(), stderr: String::new() });

    let r = result(&fs, runner);
    let (g, pixel) = named(&r, "Pixel_7 · Android 34");
    assert_eq!(g.id, "sim.android");
    assert!(matches!(pixel.action, Action::Quarantine { .. }));
    assert_eq!(pixel.extra_paths, vec![avd.join("Pixel_7.ini")], "the .ini goes with the folder");
    assert!(pixel.size >= 128 * 1024);

    assert!(!named(&r, "Wear").1.action.frees_space(), "its emulator is running");
    assert!(named(&r, "Stale_Lock").1.action.frees_space(), "a lock left by a crash doesn't count");

    let (g, used) = named(&r, "Android 34 · google_apis");
    assert_eq!(g.id, "sim.images");
    assert!(!used.action.frees_space(), "Pixel_7 uses it");
    assert!(named(&r, "Android 30 · default").1.recommended, "no emulator uses it");

    // Android has a goal of its own; Simulators (Xcode) sees none of it.
    let emulators = goals::totals(goals::goal("emulators").unwrap(), &r.groups, 0, 0);
    assert_eq!(emulators.total_bytes, r.summary.reclaimable_bytes);
    assert_eq!(goals::totals(goals::goal("simulators").unwrap(), &r.groups, 0, 0).groups, 0);
}
