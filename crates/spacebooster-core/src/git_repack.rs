//! Git repack opportunity detector.
//!
//! Walks under the scan root looking for `.git` directories, sizes each
//! one, and emits a `ScanTarget` for any that looks bloated enough that
//! `git gc --aggressive` (and/or `git repack -a -d -f --depth=250
//! --window=250`) would meaningfully shrink it.
//!
//! Heuristic: a `.git` dir is a candidate if **any** of the below holds:
//!   - Total size ≥ 1 GiB (size in absolute terms is suspicious for a
//!     git repo unless it's the Linux kernel or you've committed binary
//!     blobs).
//!   - `objects/pack/` ≥ 100 MiB **and** the dir has more than 5 .pack
//!     files (repack would consolidate them into one).
//!   - `objects/` loose objects directory contains > 4 GiB of loose
//!     blobs (gc would pack them).
//!
//! The cleanup method is **`Command`** running `git gc --aggressive
//! --prune=now` in the *repo* directory (parent of .git). Quarantine
//! doesn't apply (Command-method by design — see the quarantine README
//! section for why). The user can always do `git reflog expire` / `git
//! gc` themselves; we just surface candidates they wouldn't have noticed.

use std::path::Path;

use crate::models::{Category, CleanupMethod, RiskLevel, ScanTarget};

const ABS_BLOAT_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB
const LOOSE_BLOAT_BYTES: u64 = 4 * 1024 * 1024 * 1024; // 4 GiB
const PACK_BLOAT_BYTES: u64 = 100 * 1024 * 1024; // 100 MiB
const PACK_FILE_COUNT_THRESHOLD: usize = 5;

/// Walk `root` to `max_depth` looking for `.git/` directories worth
/// repacking. Each found candidate becomes one `ScanTarget`.
pub fn discover(root: &Path, max_depth: usize) -> Vec<ScanTarget> {
    let mut out = Vec::new();
    let walker = jwalk::WalkDir::new(root)
        .max_depth(max_depth)
        .skip_hidden(false)
        .follow_links(false)
        .parallelism(jwalk::Parallelism::RayonDefaultPool {
            busy_timeout: std::time::Duration::from_secs(60),
        })
        .process_read_dir(|_depth, _path, _state, children| {
            children.retain(|res| {
                if let Ok(entry) = res {
                    let n = entry.file_name().to_string_lossy().to_string();
                    if entry.file_type().is_dir() {
                        // Never descend into these — common giant siblings of .git.
                        return !matches!(
                            n.as_str(),
                            "node_modules"
                                | "target"
                                | "build"
                                | ".dart_tool"
                                | ".next"
                                | ".turbo"
                                | "vendor"
                        );
                    }
                    true
                } else {
                    false
                }
            });
        });

    for entry in walker.into_iter().flatten() {
        if !entry.file_type().is_dir() {
            continue;
        }
        if entry.file_name() != ".git" {
            continue;
        }
        let path = entry.path();
        if let Some(target) = analyse_git_dir(&path) {
            out.push(target);
        }
    }
    out
}

/// Examine a single `.git` directory; return a `ScanTarget` if it's
/// worth flagging. We avoid expensive walks beyond what's needed — for
/// the absolute-size check we sum the full tree once; for the pack
/// heuristic we only stat `objects/pack/`; loose-objects scan only
/// touches `objects/[0-9a-f][0-9a-f]/`.
fn analyse_git_dir(git_dir: &Path) -> Option<ScanTarget> {
    let total = dir_size(git_dir);
    let pack_dir = git_dir.join("objects").join("pack");
    let (pack_size, pack_count) = pack_summary(&pack_dir);
    let loose_size = loose_objects_size(&git_dir.join("objects"));

    let trigger = if total >= ABS_BLOAT_BYTES {
        Some(format!("{} total in .git — `git gc --aggressive` may pack it tighter", human(total)))
    } else if pack_count > PACK_FILE_COUNT_THRESHOLD && pack_size >= PACK_BLOAT_BYTES {
        Some(format!(
            "{} packs totalling {} — consolidating them via `git repack -a -d` should shrink this",
            pack_count,
            human(pack_size)
        ))
    } else if loose_size >= LOOSE_BLOAT_BYTES {
        Some(format!("{} of loose objects — `git gc` will pack them", human(loose_size)))
    } else {
        None
    };

    let reason = trigger?;

    let repo_dir = git_dir.parent()?.to_path_buf();
    let label = repo_dir.file_name().and_then(|s| s.to_str()).unwrap_or("?").to_string();

    Some(ScanTarget::new(
        format!("git-repack-{}", crate::models::path_hash(git_dir)),
        format!("[git] {label} — repack opportunity"),
        Category::ProjectBuild,
        // Moderate risk: gc rewrites the object DB. Safe for normal
        // repos but interrupts ongoing pushes/merges and prunes the
        // reflog. Never auto-clean without user assent.
        RiskLevel::Moderate,
        format!("{}. Run from {}.", reason, repo_dir.display()),
        CleanupMethod::Command {
            program: "git".into(),
            args: vec!["gc".into(), "--aggressive".into(), "--prune=now".into()],
            cwd: Some(repo_dir),
        },
        vec![git_dir.to_path_buf()],
    ))
}

fn dir_size(p: &Path) -> u64 {
    let mut total = 0u64;
    for e in jwalk::WalkDir::new(p).skip_hidden(false).follow_links(false).into_iter().flatten() {
        if e.file_type().is_file()
            && let Ok(m) = e.metadata()
        {
            total += m.len();
        }
    }
    total
}

fn pack_summary(pack_dir: &Path) -> (u64, usize) {
    let mut total = 0u64;
    let mut count = 0usize;
    let Ok(rd) = std::fs::read_dir(pack_dir) else {
        return (0, 0);
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|s| s.to_str()) == Some("pack") {
            count += 1;
            if let Ok(m) = e.metadata() {
                total += m.len();
            }
        }
    }
    (total, count)
}

fn loose_objects_size(objects_dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(objects_dir) else {
        return 0;
    };
    let mut total = 0u64;
    for e in rd.flatten() {
        let name = e.file_name();
        let name_str = name.to_string_lossy();
        // The 256 fanout subdirs are 2-hex-char names like "ab", "cd", ...
        if name_str.len() == 2 && name_str.chars().all(|c| c.is_ascii_hexdigit()) {
            total += dir_size(&e.path());
        }
    }
    total
}

fn human(b: u64) -> String {
    humansize::format_size(b, humansize::DECIMAL)
}
