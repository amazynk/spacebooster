//! End-to-end verification for `big_dirs::find_biggest`.
//!
//! Builds a synthetic directory tree with known on-disk sizes and
//! checks the walker's output against what `du -B1` would report.
//! Exercises the bits that unit tests don't:
//!   - intra-directory parallelism (one subdir gets `> 2 × qd` files
//!     so the walker shards stat work across rayon workers);
//!   - subtree propagation (deeply nested subdir; total must roll
//!     up through every ancestor);
//!   - hardlink dedupe (a file linked N times into one subdir
//!     should be counted once, not N times);
//!   - sparse files (`set_len` on an empty file makes the logical
//!     size huge but `st_blocks` near zero; the reported size must
//!     match the allocated, not the logical, length).
//!
//! Sizes use `st_blocks * 512` (the on-disk allocated bytes) — the
//! same arithmetic the walker does — so tests round trivial-sized
//! files to the filesystem's block boundary (typically 4 KiB on
//! ext4 / xfs / btrfs). Each assertion compares the walker's result
//! against a recomputed expected total that uses the same rounding,
//! so we don't depend on the filesystem's exact block size.

// Checks allocated sizes against `st_blocks`, which only Unix has.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test")]

use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use spacebooster_core::big_dirs;
use tempfile::TempDir;

/// On-disk allocated bytes for a single file (matches what fastwalk
/// reports as `meta.size`).
fn alloc_bytes(p: &Path) -> u64 {
    fs::metadata(p).map_or(0, |m| m.blocks() * 512)
}

/// Recursive sum of `alloc_bytes` for every regular file under `p`.
fn walk_alloc(p: &Path) -> u64 {
    let mut total = 0u64;
    if p.is_file() {
        return alloc_bytes(p);
    }
    let Ok(rd) = fs::read_dir(p) else { return 0 };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file() {
            total += meta.blocks() * 512;
        } else if meta.is_dir() {
            total += walk_alloc(&path);
        }
    }
    total
}

fn write_file(path: &Path, bytes: usize) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut f = File::create(path).unwrap();
    let buf = vec![0xa5u8; bytes];
    f.write_all(&buf).unwrap();
    f.sync_all().unwrap();
}

/// Find a `BigFolder` by path in the returned ranking.
fn find_by_path<'a>(
    folders: &'a [spacebooster_core::models::BigFolder],
    p: &Path,
) -> Option<&'a spacebooster_core::models::BigFolder> {
    folders.iter().find(|f| f.path == p)
}

#[test]
fn subtree_propagation_rolls_up_through_ancestors() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Tree:
    //   <root>/a/        ← 200 KiB direct
    //         /a/x.dat
    //         /a/b/      ← 100 KiB direct
    //             /b/y.dat
    //             /b/c/  ← 50 KiB direct (deepest leaf)
    //                /c/z.dat
    write_file(&root.join("a/x.dat"), 200 * 1024);
    write_file(&root.join("a/b/y.dat"), 100 * 1024);
    write_file(&root.join("a/b/c/z.dat"), 50 * 1024);

    let result = big_dirs::find_biggest(root, /*max_depth=*/ 4, /*top_n=*/ 10, true);

    let a = find_by_path(&result, &root.join("a")).expect("dir a missing from ranking");
    let b = find_by_path(&result, &root.join("a/b")).expect("dir a/b missing");
    let c = find_by_path(&result, &root.join("a/b/c")).expect("dir a/b/c missing");

    // Subtree(c) = c's direct file.
    let expect_c = walk_alloc(&root.join("a/b/c"));
    assert_eq!(c.size, expect_c, "leaf subtree mismatch");
    // Subtree(b) = b's direct + c's subtree.
    let expect_b = walk_alloc(&root.join("a/b"));
    assert_eq!(b.size, expect_b, "mid subtree mismatch");
    // Subtree(a) = a's direct + b's subtree (which includes c).
    let expect_a = walk_alloc(&root.join("a"));
    assert_eq!(a.size, expect_a, "top subtree mismatch");
}

#[test]
fn wide_directory_intra_dir_parallel_walk_is_correct() {
    const N_FILES: usize = 1024;
    const SIZE_PER: usize = 256; // small — what matters is the count, not bytes
    // Wide directory: > 2 × io_uring queue_depth (default 256) so
    // the walker hits the par_chunks branch and stats across
    // multiple workers concurrently. Tests that the new
    // sharded-HashMap accumulator doesn't lose bytes from any
    // worker.
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let wide_dir = root.join("wide");
    fs::create_dir_all(&wide_dir).unwrap();

    for i in 0..N_FILES {
        write_file(&wide_dir.join(format!("f{i:05}.dat")), SIZE_PER);
    }

    let result = big_dirs::find_biggest(root, 4, 10, true);
    let found = find_by_path(&result, &wide_dir).expect("wide dir missing");
    let expect = walk_alloc(&wide_dir);
    assert_eq!(
        found.size, expect,
        "wide-dir sum mismatch (expected {}, got {}) — intra-dir parallel walker losing bytes",
        expect, found.size,
    );
}

#[test]
fn hardlinks_are_counted_once() {
    // Hardlink dedupe: 4 hardlinks to the same inode under one
    // subdir should be counted as one file's worth of disk space.
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let dir = root.join("hardlinks");
    fs::create_dir_all(&dir).unwrap();

    let original = dir.join("orig.dat");
    write_file(&original, 64 * 1024);
    for i in 0..3 {
        let link = dir.join(format!("link{i}.dat"));
        fs::hard_link(&original, &link).unwrap();
    }

    let result = big_dirs::find_biggest(root, 4, 10, true);
    let found = find_by_path(&result, &dir).expect("hardlink dir missing");
    let single_file = alloc_bytes(&original);

    // The walker should report one file's worth of disk usage,
    // not four. `single_file` is the allocated size of the actual
    // backing inode.
    assert_eq!(
        found.size, single_file,
        "hardlink subtree counted {} bytes; expected {} (one inode's worth)",
        found.size, single_file,
    );
}

#[test]
fn sparse_files_report_allocated_not_logical() {
    // A 1 GiB sparse file with no data written allocates near-zero
    // blocks. The walker should report the allocated size, not the
    // logical length.
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let dir = root.join("sparse");
    fs::create_dir_all(&dir).unwrap();

    let sparse = dir.join("hole.img");
    let f = File::create(&sparse).unwrap();
    f.set_len(1024 * 1024 * 1024).unwrap(); // 1 GiB logical
    drop(f);

    let result = big_dirs::find_biggest(root, 4, 10, true);
    let found = find_by_path(&result, &dir).expect("sparse dir missing");
    let expect = walk_alloc(&dir);

    // Allocated should be well under 64 KiB even though logical
    // is 1 GiB — this is the whole point of using `st_blocks`.
    assert!(
        found.size < 64 * 1024,
        "sparse-file dir reported {} bytes; should be near 0 since blocks aren't allocated",
        found.size,
    );
    assert_eq!(
        found.size, expect,
        "sparse-file walker output diverged from `du`-equivalent: walker={}, du-equivalent={}",
        found.size, expect,
    );
}

#[test]
fn empty_root_returns_no_folders() {
    let tmp = TempDir::new().unwrap();
    let result = big_dirs::find_biggest(tmp.path(), 4, 10, true);
    assert!(result.is_empty(), "empty root produced {} entries (expected 0): {:#?}", result.len(), result);
}

fn _unused_pathbuf_constructor() -> PathBuf {
    PathBuf::new()
}
