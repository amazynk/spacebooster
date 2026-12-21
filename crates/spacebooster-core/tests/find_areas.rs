//! Area detection against fake homes for every OS.

#![allow(clippy::unwrap_used, reason = "test")]

use spacebooster_core::find::{
    Area, FakeRunner, TargetOs,
    detect::{self, FoundArea},
};
use spacebooster_testkit::FakeSystem;

fn found(fs: &FakeSystem, runner: &FakeRunner) -> Vec<FoundArea> {
    detect::areas(&fs.layout, runner)
}

fn area_ids(areas: &[FoundArea]) -> Vec<Area> {
    areas.iter().map(|a| a.area).collect()
}

fn signals(areas: &[FoundArea], area: Area) -> Vec<&'static str> {
    areas.iter().find(|a| a.area == area).map_or_else(Vec::new, |a| a.signals.clone())
}

#[test]
fn an_empty_computer_has_only_the_everyday_areas() {
    for os in [TargetOs::MacOs, TargetOs::Windows, TargetOs::Linux] {
        let fs = FakeSystem::new(os);
        let areas = found(&fs, &FakeRunner::new());
        assert_eq!(area_ids(&areas), vec![Area::Files, Area::Apps, Area::System], "{os:?}");
        assert!(areas.iter().all(|a| a.signals.is_empty()));
    }
}

#[test]
fn mac_apps_and_folders_reveal_their_areas() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    fs.mkdir(&fs.root().join("Applications/Steam.app"));
    fs.mkdir(&fs.root().join("Applications/Final Cut Pro.app"));
    fs.mkdir(&fs.home().join("Applications/Logic Pro X.app"));
    fs.mkdir(&fs.home().join(".cache/huggingface"));
    fs.mkdir(&fs.root().join("Applications/Xcode.app"));
    let runner = FakeRunner::new().with_program("docker").with_program("cargo");

    let areas = found(&fs, &runner);
    assert_eq!(
        area_ids(&areas),
        vec![
            Area::Files,
            Area::Apps,
            Area::System,
            Area::Developer,
            Area::Games,
            Area::Video,
            Area::Music,
            Area::Ai,
            Area::Vms
        ]
    );
    assert_eq!(signals(&areas, Area::Developer), vec!["cargo", "docker", "Xcode"]);
    assert_eq!(signals(&areas, Area::Games), vec!["Steam"], "Steam found twice is named once");
    assert_eq!(signals(&areas, Area::Music), vec!["Logic Pro"]);
    assert_eq!(signals(&areas, Area::Ai), vec!["Hugging Face"]);
    assert_eq!(signals(&areas, Area::Vms), vec!["Docker"]);
}

#[test]
fn windows_program_files_and_vendor_folders() {
    let fs = FakeSystem::new(TargetOs::Windows);
    let pf = fs.layout.program_files[0].clone();
    fs.mkdir(&pf.join("Epic Games"));
    fs.mkdir(&pf.join("Oracle/Java"));
    fs.mkdir(&pf.join("Adobe/Adobe Acrobat"));
    let areas = found(&fs, &FakeRunner::new());
    assert_eq!(signals(&areas, Area::Games), vec!["Epic Games"]);
    assert!(!area_ids(&areas).contains(&Area::Vms), "Java under Oracle is not VirtualBox");
    assert!(!area_ids(&areas).contains(&Area::Video), "Acrobat under Adobe is not Premiere");

    fs.mkdir(&pf.join("Oracle/VirtualBox"));
    fs.mkdir(&pf.join("Adobe/Adobe Premiere Pro 2025"));
    let areas = found(&fs, &FakeRunner::new());
    assert_eq!(signals(&areas, Area::Vms), vec!["VirtualBox"]);
    assert_eq!(signals(&areas, Area::Video), vec!["Premiere Pro"]);
}

#[test]
fn linux_home_folders_and_programs() {
    let fs = FakeSystem::new(TargetOs::Linux);
    fs.mkdir(&fs.home().join(".local/share/Steam"));
    fs.mkdir(&fs.home().join(".ollama"));
    let runner = FakeRunner::new().with_program("darktable").with_program("node");
    let areas = found(&fs, &runner);
    assert_eq!(signals(&areas, Area::Games), vec!["Steam"]);
    assert_eq!(signals(&areas, Area::Ai), vec!["Ollama"]);
    assert_eq!(signals(&areas, Area::Photos), vec!["darktable"]);
    assert_eq!(signals(&areas, Area::Developer), vec!["node"]);
    assert_eq!(detect::developer_tools(&runner), vec!["node"]);
}
