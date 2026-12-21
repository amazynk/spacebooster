#![allow(clippy::expect_used, reason = "test")]

//! Integration tests exercising the `WalkSink` contract.
//!
//! Each test builds a fixture in a `tempfile::TempDir`, runs the
//! platform fastpath via [`fastwalk::walk`], and asserts on the
//! events the sink received.

use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use fastwalk::{DirAction, FileMeta, IgnoreList, WalkError, WalkOptions, WalkSink, walk};

/// Test sink that records every callback into shared state so the
/// test can make assertions afterwards. Thread-safe via interior
/// `Mutex`es and atomics — the walker invokes our methods from many
/// rayon workers in parallel.
#[derive(Default)]
struct RecordingSink {
    dirs: Mutex<Vec<(u64, u64, Vec<u8>)>>,
    files: Mutex<Vec<(u64, Vec<u8>, FileMeta)>>,
    errors: Mutex<Vec<WalkError>>,
    exits: Mutex<Vec<u64>>,
    cancelled: AtomicBool,
    files_seen: AtomicU64,
}

impl WalkSink for RecordingSink {
    fn on_dir_enter(&self, dir_id: u64, parent_id: u64, name: &[u8]) -> DirAction {
        self.dirs.lock().expect("dirs mutex").push((dir_id, parent_id, name.to_vec()));
        DirAction::Recurse
    }

    fn on_file(&self, parent_id: u64, name: &[u8], meta: FileMeta) {
        self.files_seen.fetch_add(1, Ordering::Relaxed);
        self.files.lock().expect("files mutex").push((parent_id, name.to_vec(), meta));
    }

    fn on_dir_exit(&self, dir_id: u64) {
        self.exits.lock().expect("exits mutex").push(dir_id);
    }

    fn on_error(&self, err: WalkError) {
        self.errors.lock().expect("errors mutex").push(err);
    }

    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// Build a tree of the form:
///   <root>/a/file1
///   <root>/a/file2
///   <root>/b/file3
///   <root>/c/   (empty)
///   <root>/top_file
fn build_fixture(root: &Path) {
    fs::create_dir_all(root.join("a")).expect("create a");
    fs::create_dir_all(root.join("b")).expect("create b");
    fs::create_dir_all(root.join("c")).expect("create c");
    fs::write(root.join("a/file1"), b"hello").expect("write file1");
    fs::write(root.join("a/file2"), b"world").expect("write file2");
    fs::write(root.join("b/file3"), b"!").expect("write file3");
    fs::write(root.join("top_file"), b"x").expect("write top_file");
}

#[test]
fn walks_a_basic_tree() {
    let tmp = tempfile::tempdir().expect("tempdir");
    build_fixture(tmp.path());

    let sink = RecordingSink::default();
    walk(tmp.path(), &sink, &WalkOptions::default());

    let dirs = sink.dirs.into_inner().expect("dirs lock");
    let files = sink.files.into_inner().expect("files lock");
    let errors = sink.errors.into_inner().expect("errors lock");

    // We expect: root + a + b + c = 4 dir enters.
    assert_eq!(dirs.len(), 4, "expected 4 dir enters, got {dirs:?}");

    // Exactly 4 files at the leaves.
    assert_eq!(sink.files_seen.load(Ordering::Relaxed), 4, "expected 4 files, got {files:?}");

    // No errors.
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");

    // Root has id 0, parent 0.
    let root = dirs.iter().find(|(id, parent, _)| *id == 0 && *parent == 0).expect("root dir enter");
    assert!(root.2.is_empty(), "root name should be empty");

    // Every non-root has a parent that appears in the dirs list.
    let known: std::collections::HashSet<u64> = dirs.iter().map(|(id, _, _)| *id).collect();
    for (id, parent, name) in &dirs {
        if *id == 0 {
            continue;
        }
        assert!(known.contains(parent), "dir {name:?} (id={id}) has unknown parent {parent}");
    }

    // on_dir_exit fires once per entered dir on the happy path.
    let mut sorted_exits = sink.exits.into_inner().expect("exits lock");
    sorted_exits.sort_unstable();
    let mut sorted_dir_ids: Vec<u64> = dirs.iter().map(|(id, _, _)| *id).collect();
    sorted_dir_ids.sort_unstable();
    assert_eq!(sorted_exits, sorted_dir_ids, "on_dir_exit set should match on_dir_enter set");
}

#[test]
fn ignore_list_skips_subtree() {
    let tmp = tempfile::tempdir().expect("tempdir");
    build_fixture(tmp.path());

    let ignore = IgnoreList::from_paths([tmp.path().join("a")]);
    let opts = WalkOptions { ignore: Some(&ignore), ..Default::default() };

    let sink = RecordingSink::default();
    walk(tmp.path(), &sink, &opts);

    // Files in `a/` should be skipped; `b/file3` and `top_file` remain.
    let files = sink.files.into_inner().expect("files lock");
    let names: Vec<String> = files.iter().map(|(_, n, _)| String::from_utf8_lossy(n).into_owned()).collect();

    assert!(!names.contains(&"file1".to_string()), "file1 leaked");
    assert!(!names.contains(&"file2".to_string()), "file2 leaked");
    assert!(names.contains(&"file3".to_string()), "file3 missing");
    assert!(names.contains(&"top_file".to_string()), "top_file missing");
}

#[test]
fn cancellation_stops_walk_quickly() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Build a wider tree so cancellation has something to stop.
    for d in 0..10 {
        let sub = tmp.path().join(format!("d{d}"));
        fs::create_dir_all(&sub).expect("mkdir");
        for f in 0..50 {
            fs::write(sub.join(format!("f{f}")), b"x").expect("write");
        }
    }

    let sink = RecordingSink::default();
    sink.cancelled.store(true, Ordering::Relaxed);
    walk(tmp.path(), &sink, &WalkOptions::default());

    // With pre-cancellation set, almost nothing should be reported.
    let files = sink.files.into_inner().expect("files lock");
    assert!(files.len() < 100, "cancelled walk reported {} files", files.len());
}

#[test]
fn captures_file_sizes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    fs::write(tmp.path().join("small"), b"ab").expect("write small");
    fs::write(tmp.path().join("big"), vec![0u8; 8192]).expect("write big");

    let sink = RecordingSink::default();
    walk(tmp.path(), &sink, &WalkOptions::default());

    let files = sink.files.into_inner().expect("files lock");
    let by_name: HashMap<String, FileMeta> =
        files.into_iter().map(|(_, n, m)| (String::from_utf8_lossy(&n).into_owned(), m)).collect();

    let small = by_name.get("small").expect("small reported");
    let big = by_name.get("big").expect("big reported");
    assert!(small.is_file);
    assert!(big.is_file);
    assert!(big.size >= small.size, "big.size={} should be >= small.size={}", big.size, small.size);
}

#[test]
fn fallback_walker_matches_fastpath_file_count() {
    // Run the same tree through both the fastpath and the fallback,
    // verify identical file counts. This guarantees the fallback
    // stays correct even if the fastpath gets faster.
    let tmp = tempfile::tempdir().expect("tempdir");
    build_fixture(tmp.path());

    let fast = RecordingSink::default();
    walk(tmp.path(), &fast, &WalkOptions::default());
    let fast_files = fast.files_seen.load(Ordering::Relaxed);

    let slow = RecordingSink::default();
    let opts = WalkOptions { force_fallback: true, ..Default::default() };
    walk(tmp.path(), &slow, &opts);
    let slow_files = slow.files_seen.load(Ordering::Relaxed);

    assert_eq!(fast_files, slow_files, "fastpath saw {fast_files}, fallback saw {slow_files}");
}

/// A hard-linked file is reported with its device, its inode (the same for both names) and
/// its link count, on every walker, so consumers can count it once.
#[cfg(unix)]
#[test]
fn hard_links_report_inode_device_and_link_count() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("one"), vec![7u8; 10_000]).expect("write");
    std::fs::hard_link(tmp.path().join("one"), tmp.path().join("two")).expect("link");
    std::fs::write(tmp.path().join("alone"), b"x").expect("write");

    let sink = RecordingSink::default();
    walk(tmp.path(), &sink, &WalkOptions::default());
    let files = sink.files.into_inner().expect("files lock");
    let meta = |n: &str| files.iter().find(|(_, name, _)| name == n.as_bytes()).map(|(_, _, m)| *m).expect(n);
    let (one, two, alone) = (meta("one"), meta("two"), meta("alone"));
    assert_eq!(one.nlink, 2, "{one:?}");
    assert_eq!(two.nlink, 2);
    assert_ne!(one.inode, 0);
    assert_eq!(one.inode, two.inode, "both names are one file");
    assert_ne!(one.inode, alone.inode);
    assert_eq!(alone.nlink, 1);
    assert_ne!(one.dev, 0);
    assert_eq!(one.dev, alone.dev);
    assert!(one.size >= 10_000, "sizes still read after the new attributes: {one:?}");
}
