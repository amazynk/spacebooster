//! Exact duplicates: hard links, sparse files, files changing mid-scan, keep-rules.

#![allow(clippy::unwrap_used, reason = "test")]

mod common;

use std::sync::atomic::AtomicBool;

use common::{finding, group, run};
use spacebooster_core::find::{
    FakeRunner, KeepRule, Section, TargetOs, duplicates, engine::Scan, files, model::Action,
};
use spacebooster_testkit::{FakeSystem, fixture_options, fixtures};

fn dup_options() -> spacebooster_core::find::FindOptions {
    let mut o = fixture_options();
    o.sections = Some(vec![Section::Duplicates]);
    o
}

#[test]
fn exact_copies_found_hard_links_once_near_misses_not() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let d = fixtures::duplicates(&fs);
    let r = run(&fs, FakeRunner::new(), dup_options());
    let g = group(&r, "duplicates");

    // One set: the kept copy (or its hard link, which is the same file) plus two copies.
    assert_eq!(g.items.len(), 3, "{:#?}", g.items.iter().map(|f| &f.path).collect::<Vec<_>>());
    let kept: Vec<_> = g.items.iter().filter(|f| f.action == Action::Keep).collect();
    assert_eq!(kept.len(), 1);
    let link_paths = [Some(d.kept.clone()), d.hard_link.clone()];
    assert!(link_paths.contains(&Some(kept[0].path.clone())), "a copy in Pictures/Documents is kept");
    let both_links = g.items.iter().filter(|f| link_paths.contains(&Some(f.path.clone()))).count();
    assert_eq!(both_links, 1, "hard links to one file count once");
    for c in &d.copies {
        let (_, f) = finding(&r, c).unwrap();
        assert!(f.action.removes_path());
        assert!(!f.recommended, "duplicates are never ticked");
        assert_eq!(f.duplicate.as_ref().unwrap().copies, 3);
    }
    assert!(finding(&r, &d.near_miss).is_none(), "same size and start, different end: not a duplicate");
    assert_eq!(g.recommended_bytes, 0);
    assert_eq!(g.reclaimable_bytes, d.copies.iter().map(|_| 96 * 1024).sum::<u64>());
}

#[test]
fn keep_rule_oldest() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let d = fixtures::duplicates(&fs);
    let mut opts = dup_options();
    opts.keep_rules = vec![KeepRule::Oldest];
    let r = run(&fs, FakeRunner::new(), opts);
    // `beach (1).jpg` in Downloads was aged 60 days, the oldest.
    let (_, f) = finding(&r, &d.copies[0]).unwrap();
    assert_eq!(f.action, Action::Keep);
}

#[test]
fn sparse_files_hash_by_content() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let a = fs.home().join("Documents/a.img");
    let b = fs.home().join("Desktop/b.img");
    fs.mkdir(a.parent().unwrap());
    fs.mkdir(b.parent().unwrap());
    // Same logical content (all zeros), one sparse and one written out.
    std::fs::File::create(&a).unwrap().set_len(64 * 1024).unwrap();
    fs.file_with(&b, &vec![0u8; 64 * 1024]);
    let r = run(&fs, FakeRunner::new(), dup_options());
    let g = group(&r, "duplicates");
    assert_eq!(g.items.len(), 2);
    // The sizes are disk blocks: the sparse one may take none.
    let fb = g.items.iter().find(|f| f.path == b).unwrap();
    assert!(fb.size >= 64 * 1024);
}

#[test]
fn a_file_changing_mid_scan_is_dropped() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let d = fixtures::duplicates(&fs);
    let ctx = fs.context(FakeRunner::new());
    let opts = dup_options();
    let cancel = AtomicBool::new(false);
    let scan = Scan::new(&ctx, &opts, &cancel);
    let (index, _) = files::build_index(&scan, opts.duplicate_min_bytes);
    // Between indexing and hashing, one copy is rewritten with the same size.
    let changed = &d.copies[1];
    let mut body = std::fs::read(changed).unwrap();
    body[0] ^= 1;
    std::fs::write(changed, &body).unwrap();
    fs.age(changed, 1);
    let g = duplicates::group(&scan, &index);
    assert!(g.items.iter().all(|f| f.path != *changed), "a changed file must not be offered as a copy");
    assert_eq!(g.items.len(), 2);
}

#[test]
fn online_only_placeholders_are_never_read() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let c = fixtures::cloud(&fs);
    let Some(p) = c.placeholder else { return };
    // A same-size, all-zero twin outside the cloud folder would hash equal if the placeholder
    // were read.
    fs.file_with(&fs.home().join("Desktop/zeros.mov"), &vec![0u8; 8 * 1024 * 1024]);
    let r = run(&fs, FakeRunner::new(), dup_options());
    assert!(finding(&r, &p).is_none());
}
