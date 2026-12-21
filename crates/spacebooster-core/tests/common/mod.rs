//! Helpers shared by the desktop-engine tests.

#![allow(dead_code, reason = "each test binary uses a different subset")]

use std::path::Path;

use spacebooster_core::find::{
    FakeRunner, FindOptions, FindResult, Finding, Group, Msg, find_all,
    model::{Action, RiskLevel},
    msg,
};
use spacebooster_testkit::FakeSystem;

pub(crate) fn run(fs: &FakeSystem, runner: FakeRunner, opts: FindOptions) -> FindResult {
    let r = find_all(fs.context(runner), opts);
    check_invariants(&r);
    r
}

pub(crate) fn group<'a>(r: &'a FindResult, id: &str) -> &'a Group {
    r.groups.iter().find(|g| g.id == id).unwrap_or_else(|| {
        panic!("no group {id}; groups: {:?}", r.groups.iter().map(|g| &g.id).collect::<Vec<_>>())
    })
}

pub(crate) fn has_group(r: &FindResult, id: &str) -> bool {
    r.groups.iter().any(|g| g.id == id)
}

pub(crate) fn finding<'a>(r: &'a FindResult, path: &Path) -> Option<(&'a Group, &'a Finding)> {
    r.groups.iter().flat_map(|g| g.items.iter().map(move |f| (g, f))).find(|(_, f)| f.path == path)
}

pub(crate) fn in_group(r: &FindResult, id: &str, path: &Path) -> bool {
    has_group(r, id) && group(r, id).items.iter().any(|f| f.path == path)
}

/// Any finding at or under `path`.
pub(crate) fn anything_under(r: &FindResult, path: &Path) -> bool {
    r.groups.iter().flat_map(|g| &g.items).any(|f| f.path.starts_with(path))
}

fn check_msg(m: &Msg) {
    assert!(msg::english(&m.id).is_some(), "message id {} has no English text", m.id);
    for name in Msg::placeholders(&m.id) {
        assert!(m.args.contains_key(name), "message {} misses argument {name}", m.id);
    }
}

/// Rules every result must keep, whatever the fixture.
pub(crate) fn check_invariants(r: &FindResult) {
    let mut ids = std::collections::HashSet::new();
    for g in &r.groups {
        check_msg(&g.title);
        check_msg(&g.why);
        if let Some(n) = &g.notice {
            check_msg(n);
        }
        assert!(!g.items.is_empty(), "group {} is empty", g.id);
        let reclaim: u64 = g.items.iter().filter(|f| f.action.frees_space()).map(|f| f.size).sum();
        assert_eq!(g.reclaimable_bytes, reclaim, "group {} total", g.id);
        let rec: u64 = g.items.iter().filter(|f| f.recommended).map(|f| f.size).sum();
        assert_eq!(g.recommended_bytes, rec, "group {} recommended total", g.id);
        for f in &g.items {
            assert!(ids.insert(f.id.clone()), "finding id {} is not unique", f.id);
            for m in [&f.label, &f.note].into_iter().flatten() {
                check_msg(m);
            }
            if let Action::None { reason } = &f.action {
                check_msg(reason);
            }
            if f.recommended {
                assert_eq!(f.risk, RiskLevel::Safe, "{} ticked but not SAFE", f.path.display());
                assert!(!f.personal, "{} is personal but ticked", f.path.display());
                assert!(f.action.is_undoable(), "{} ticked but not undoable", f.path.display());
                assert!(f.duplicate.is_none(), "duplicate {} ticked", f.path.display());
                assert!(f.cloud.is_none(), "synced {} ticked", f.path.display());
            }
            if f.cloud.is_some() {
                assert!(!f.action.removes_path(), "synced file {} offered for removal", f.path.display());
            }
            if f.action.needs_confirmation() {
                assert!(!f.recommended);
            }
        }
    }
    // The JSON contract round-trips.
    let json = serde_json::to_string(r).unwrap();
    let back: FindResult = serde_json::from_str(&json).unwrap();
    assert_eq!(&back, r);
}
