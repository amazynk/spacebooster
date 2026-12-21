//! Streaming: the first groups arrive quickly, the stream ends with a summary, and it can be
//! cancelled. Plus the JSON contract.

#![allow(clippy::unwrap_used, reason = "test")]

use std::time::{Duration, Instant};

use spacebooster_core::find::{
    FakeRunner, FindEvent, FindResult, TargetOs,
    engine::Detector,
    model::{Action, FileType, Finding, FindingKind, MODEL_VERSION, RiskLevel, Section},
    spawn,
};
use spacebooster_testkit::{FakeSystem, fixture_options, fixtures};

#[test]
fn first_group_arrives_under_a_second_and_summary_last() {
    let mut fs = FakeSystem::new(TargetOs::Linux);
    fixtures::downloads(&fs);
    fixtures::trash(&mut fs);
    fixtures::app_caches(&fs);
    fixtures::large_files(&fs);
    fixtures::duplicates(&fs);
    let t0 = Instant::now();
    let stream = spawn(fs.context(FakeRunner::new()), fixture_options());
    let mut first_group: Option<Duration> = None;
    let mut events = Vec::new();
    for ev in stream {
        if matches!(ev, FindEvent::Group { .. }) && first_group.is_none() {
            first_group = Some(t0.elapsed());
        }
        events.push(ev);
    }
    assert!(first_group.unwrap() < Duration::from_secs(1), "first group after {first_group:?}");
    assert!(matches!(events.first(), Some(FindEvent::Started { .. })));
    let Some(FindEvent::Finished { summary }) = events.last() else { panic!("no summary") };
    assert_eq!(summary.model_version, MODEL_VERSION);
    let groups = events.iter().filter(|e| matches!(e, FindEvent::Group { .. })).count();
    assert_eq!(summary.groups, groups);
    assert!(summary.recommended_bytes > 0 && summary.reclaimable_bytes >= summary.recommended_bytes);
    assert_eq!(summary.drives.len(), 1);
}

#[test]
fn the_scan_is_done_before_the_slow_walks() {
    let mut fs = FakeSystem::new(TargetOs::Linux);
    fixtures::downloads(&fs);
    fixtures::trash(&mut fs);
    fixtures::large_files(&fs);
    fixtures::duplicates(&fs);
    let events: Vec<FindEvent> = spawn(fs.context(FakeRunner::new()), fixture_options()).collect();
    let quick: Vec<usize> =
        (0..events.len()).filter(|i| matches!(events[*i], FindEvent::QuickDone { .. })).collect();
    assert_eq!(quick.len(), 1, "sent once");
    let at = quick[0];
    let Some(FindEvent::QuickDone { slow, .. }) = events.get(at) else { unreachable!() };
    assert_eq!(slow, &vec![Detector::Files]);
    // Every quick detector is done by then; only the slow walks may finish after it.
    for (i, ev) in events.iter().enumerate() {
        if let FindEvent::DetectorDone { detector, .. } = ev
            && !detector.is_slow()
        {
            assert!(i < at, "{detector:?} finished after the scan was done");
        }
    }
    assert!(matches!(events.last(), Some(FindEvent::Finished { .. })));
    assert!(Detector::slow_section(Section::Large) && Detector::slow_section(Section::Duplicates));
    assert!(!Detector::slow_section(Section::Downloads));
}

#[test]
fn cancelling_ends_the_stream() {
    let fs = FakeSystem::new(TargetOs::Linux);
    fixtures::large_files(&fs);
    let stream = spawn(fs.context(FakeRunner::new()), fixture_options());
    stream.cancel();
    let r = FindResult::collect(stream);
    assert!(r.summary.cancelled);
}

#[test]
fn json_contract_is_stable() {
    let f = Finding::new(
        "downloads.partial",
        "/home/alice/Downloads/a.part".into(),
        4096,
        FindingKind::File,
        FileType::Other,
        RiskLevel::Safe,
        Action::quarantine(),
    )
    .recommended(true);
    let v = serde_json::to_value(&f).unwrap();
    assert!(v["id"].as_str().unwrap().starts_with("downloads.partial:"));
    // `RiskLevel` keeps the spelling the classic `report` JSON has always used.
    assert_eq!(v["kind"], "file");
    assert_eq!(v["file_type"], "other");
    assert_eq!(v["preview"], "none");
    assert_eq!(v["risk"], "Safe");
    assert_eq!(v["action"]["type"], "quarantine");
    assert_eq!(v["recommended"], true);
    assert!(v.get("cloud").is_none(), "absent optionals are omitted");

    let ev = FindEvent::Started { detectors: vec![] };
    assert_eq!(serde_json::to_value(&ev).unwrap()["event"], "started");
}
