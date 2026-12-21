//! The copy of a duplicate set the app keeps (its Duplicates screen's choice) is the copy the
//! engine keeps when told the same choice, so the command line lists the same copies.

#![allow(clippy::unwrap_used, reason = "test")]

use std::path::Path;

use spacebooster_core::find::{
    FakeRunner, FindOptions, TargetOs,
    duplicates::Keep,
    find_all,
    model::{Action, Section},
};
use spacebooster_testkit::{FakeSystem, fixture_options, fixtures};

fn kept(fs: &FakeSystem, keep: Option<Keep>) -> std::path::PathBuf {
    let opts = FindOptions { keep, sections: Some(vec![Section::Duplicates]), ..fixture_options() };
    let r = find_all(fs.context(FakeRunner::new()), opts);
    let g = r.groups.iter().find(|g| g.section == Section::Duplicates).unwrap();
    g.items.iter().find(|f| matches!(f.action, Action::Keep)).unwrap().path.clone()
}

#[test]
fn the_engine_keeps_the_copy_the_app_was_told_to_keep() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let d = fixtures::duplicates(&fs);
    let name = |p: &Path| p.file_name().unwrap().to_string_lossy().to_string();
    // In Pictures (30 days old), in Downloads (60 days), on the Desktop (new).
    // The Pictures copy, or its hard link in Documents (one file, listed once).
    let personal = kept(&fs, Some(Keep::PersonalFolder));
    assert!(personal == d.kept || Some(&personal) == d.hard_link.as_ref(), "{}", personal.display());
    assert_eq!(name(&kept(&fs, Some(Keep::Oldest))), name(&d.copies[0]));
    assert_eq!(name(&kept(&fs, Some(Keep::Newest))), name(&d.copies[1]));
    assert_eq!(Keep::from_index(3), Some(Keep::Synced), "the app saves its choice by place");
}
