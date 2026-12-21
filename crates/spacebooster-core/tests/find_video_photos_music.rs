//! Video, photos and music, against fake homes, with running
//! apps scripted through the fake runner.

#![allow(clippy::unwrap_used, reason = "test")]

use spacebooster_core::{
    find::{
        FakeRunner, FindOptions, FindResult, Section, TargetOs, find_all,
        model::{Finding, Group},
        runner::CmdOutput,
    },
    models::RiskLevel,
};
use spacebooster_testkit::FakeSystem;

fn search(fs: &FakeSystem, runner: FakeRunner, section: Section) -> FindResult {
    let opts = FindOptions { sections: Some(vec![section]), ..FindOptions::default() };
    find_all(fs.context(runner), opts)
}

fn labelled<'a>(r: &'a FindResult, label: &str) -> (&'a Group, &'a Finding) {
    r.groups
        .iter()
        .flat_map(|g| g.items.iter().map(move |f| (g, f)))
        .find(|(_, f)| f.label.as_ref().is_some_and(|l| l.render_en() == label))
        .unwrap_or_else(|| {
            let all: Vec<String> = r
                .groups
                .iter()
                .flat_map(|g| &g.items)
                .filter_map(|f| f.label.as_ref().map(spacebooster_core::find::Msg::render_en))
                .collect();
            panic!("nothing labelled {label}; have {all:?}")
        })
}

fn running(pattern: &str) -> FakeRunner {
    FakeRunner::new().respond(&format!("pgrep -f {pattern}"), CmdOutput::ok("4242\n"))
}

#[test]
fn final_cut_generated_files_per_library_only_with_final_cut_closed() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let lib = fs.layout.videos.join("Trip/Trip.fcpbundle");
    fs.file(&lib.join("Day 1/Render Files/High Quality Media/a.mov"), 64 * 1024);
    fs.file(&lib.join("Day 2/Render Files/High Quality Media/b.mov"), 32 * 1024);
    fs.file(&lib.join("Day 1/Transcoded Media/Proxy Media/c.mov"), 16 * 1024);
    fs.file(&lib.join("Day 1/Original Media/clip.mov"), 128 * 1024);

    let r = search(&fs, FakeRunner::new(), Section::Video);
    assert!(r.groups.iter().all(|g| g.section == Section::Video));
    let (g, render) = labelled(&r, "Trip: render files");
    assert_eq!(g.id, "video.finalcut");
    assert_eq!(render.risk, RiskLevel::Safe);
    assert!(render.recommended);
    assert_eq!(render.extra_paths.len(), 1, "both events' render files");
    assert!(render.size >= 96 * 1024 && render.size < 128 * 1024, "never the original media");
    let (_, proxy) = labelled(&r, "Trip: optimized and proxy media");
    assert_eq!(proxy.risk, RiskLevel::Low);
    assert!(!proxy.recommended);

    let open = search(&fs, running("Final Cut Pro"), Section::Video);
    assert!(!labelled(&open, "Trip: render files").1.action.frees_space(), "Final Cut is open");
}

#[test]
fn adobe_caches_on_windows_wait_for_premiere_to_close() {
    let fs = FakeSystem::new(TargetOs::Windows);
    fs.file(&fs.layout.roaming_app_data.join("Adobe/Common/Media Cache Files/x.cfa"), 64 * 1024);
    fs.file(&fs.layout.roaming_app_data.join("Adobe/Common/Peak Files/x.pek"), 8 * 1024);
    let r = search(&fs, FakeRunner::new(), Section::Video);
    let (g, cache) = labelled(&r, "Adobe media cache");
    assert_eq!(g.id, "video.caches");
    assert!(cache.recommended && cache.action.is_undoable());
    labelled(&r, "Adobe audio peak files");

    let tasks = FakeRunner::new().respond(
        "tasklist /NH /FO CSV",
        CmdOutput::ok("\"explorer.exe\",\"1\"\n\"Adobe Premiere Pro.exe\",\"2\"\n"),
    );
    let open = search(&fs, tasks, Section::Video);
    assert!(!labelled(&open, "Adobe media cache").1.action.frees_space());
}

#[test]
fn obs_recordings_from_its_recording_folder() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let recs = fs.home().join("Recs");
    fs.file_with(
        &fs.layout.xdg_config.join("obs-studio/basic/profiles/Untitled/basic.ini"),
        format!("[AdvOut]\nRecFilePath={}\n", recs.display()).as_bytes(),
    );
    fs.file(&recs.join("2026-01-02 10-11-12.mkv"), 64 * 1024);
    fs.file(&recs.join("holiday.mkv"), 64 * 1024);
    fs.file(&fs.layout.videos.join("2025-05-06 07-08-09.mp4"), 32 * 1024);
    let r = search(&fs, FakeRunner::new(), Section::Video);
    let g = r.groups.iter().find(|g| g.id == "video.obs").unwrap();
    assert_eq!(g.items.len(), 2, "only files named the way OBS names them");
    assert!(g.items.iter().all(|f| f.personal && !f.recommended));
}

#[test]
fn lightroom_previews_per_catalog_unless_it_is_open() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let dir = fs.layout.pictures.join("Lightroom");
    fs.file(&dir.join("Family.lrcat"), 1024);
    fs.file(&dir.join("Family Previews.lrdata/0/a.lrprev"), 64 * 1024);
    fs.file(&dir.join("Family Smart Previews.lrdata/0/b.dng"), 32 * 1024);
    let r = search(&fs, FakeRunner::new(), Section::Photos);
    let (g, previews) = labelled(&r, "Family: previews");
    assert_eq!(g.id, "photos.lightroom");
    assert!(previews.recommended);
    let (_, smart) = labelled(&r, "Family: smart previews");
    assert!(smart.risk == RiskLevel::Low && !smart.recommended);

    fs.file(&dir.join("Family.lrcat.lock"), 1);
    let locked = search(&fs, FakeRunner::new(), Section::Photos);
    assert!(!labelled(&locked, "Family: previews").1.action.frees_space(), "the catalog is open");
}

#[test]
fn raw_and_jpeg_pairs_are_offered_as_two_rows_never_ticked() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let trip = fs.layout.pictures.join("2026 Trip");
    for name in ["a.CR3", "a.JPG", "b.cr3", "c.jpg", "d.NEF", "d.jpeg"] {
        fs.file(&trip.join(name), 8 * 1024);
    }
    fs.file(&fs.layout.pictures.join("Photos Library.photoslibrary/database/Photos.sqlite"), 4096);
    let r = search(&fs, FakeRunner::new(), Section::Photos);
    let (g, jpegs) = labelled(&r, "JPEGs that have a RAW: 2 · 2026 Trip");
    assert_eq!(g.id, "photos.pairs");
    assert_eq!(jpegs.extra_paths.len(), 1);
    assert!(jpegs.personal && !jpegs.recommended);
    let (_, raws) = labelled(&r, "RAWs that have a JPEG: 2 · 2026 Trip");
    assert!(!raws.extra_paths.iter().chain([&raws.path]).any(|p| p.ends_with("b.cr3")), "b has no JPEG");

    let (_, library) = labelled(&r, "Photos Library");
    assert!(!library.action.frees_space(), "we never touch the Photos library");
    assert_eq!(library.risk, RiskLevel::Moderate);
}

#[test]
fn sound_libraries_ableton_cache_and_project_backups() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    fs.file(&fs.layout.sys("Library/Application Support/GarageBand/Instrument Library/x.caf"), 64 * 1024);
    fs.file(&fs.layout.music.join("Ableton/Cache/Decoding/a.asd"), 32 * 1024);
    fs.file(&fs.layout.music.join("Ableton/Projects/Song Project/Song.als"), 4096);
    fs.file(&fs.layout.music.join("Ableton/Projects/Song Project/Backup/Song [2026-01-01].als"), 8 * 1024);

    let r = search(&fs, FakeRunner::new(), Section::Music);
    assert!(r.groups.iter().all(|g| g.section == Section::Music));
    let (_, gb) = labelled(&r, "GarageBand");
    assert!(!gb.action.frees_space(), "removed in the app itself");
    let (_, cache) = labelled(&r, "Ableton Live decoding cache");
    assert!(cache.recommended);
    let (g, backup) = labelled(&r, "Song");
    assert_eq!(g.id, "music.backups");
    assert!(backup.risk == RiskLevel::Low && !backup.recommended);

    let open = search(&fs, running("Ableton Live"), Section::Music);
    assert!(!labelled(&open, "Ableton Live decoding cache").1.action.frees_space());
}
