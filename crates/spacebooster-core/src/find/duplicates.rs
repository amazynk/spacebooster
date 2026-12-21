//! Exact duplicates: same size, then the same partial hash (first and last 16 KiB), then the
//! same full BLAKE3.
//!
//! - Hard links to one file count once (removing a link frees nothing).
//! - Online-only placeholders never get here (the index skips them; reading would download).
//! - A file that changes while it is hashed is dropped from its set.
//! - One copy per set is kept, chosen by the keep-rules; nothing is ticked.

use std::{
    cmp::Ordering as CmpOrdering,
    collections::{HashMap, HashSet},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use rayon::prelude::*;

use super::{
    engine::{KeepRule, Scan},
    files::{IndexEntry, in_personal_folder},
    fsinfo,
    model::{
        Action, DuplicateInfo, Finding, FindingKind, Group, Icon, Msg, RiskLevel, Section, UsedSource,
        file_type_of, finish_group,
    },
};

const EDGE: u64 = 16 * 1024;

/// BLAKE3 of the first and last 16 KiB (the whole file when it is smaller than 32 KiB).
pub fn partial_hash(path: &Path, len: u64) -> io::Result<blake3::Hash> {
    let mut f = fsinfo::open_unnoticed(path)?;
    let mut h = blake3::Hasher::new();
    h.update(&len.to_le_bytes());
    if len <= 2 * EDGE {
        io::copy(&mut f, &mut h)?;
        return Ok(h.finalize());
    }
    let mut buf = vec![0u8; usize::try_from(EDGE).unwrap_or(16 * 1024)];
    f.read_exact(&mut buf)?;
    h.update(&buf);
    f.seek(SeekFrom::End(-i64::try_from(EDGE).unwrap_or(16 * 1024)))?;
    f.read_exact(&mut buf)?;
    h.update(&buf);
    Ok(h.finalize())
}

/// BLAKE3 of the whole content.
pub fn full_hash(path: &Path) -> io::Result<blake3::Hash> {
    let mut f = fsinfo::open_unnoticed(path)?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize())
}

/// Same length and modification time as when indexed: the file didn't change under us.
fn unchanged(e: &IndexEntry) -> bool {
    fsinfo::lstat(&e.path).is_some_and(|s| s.len == e.stat.len && s.mtime == e.stat.mtime)
}

/// Sets of identical files (each set has at least two distinct files), with their hash.
pub fn find_sets<'a>(scan: &Scan<'_>, index: &'a [IndexEntry]) -> Vec<(blake3::Hash, Vec<&'a IndexEntry>)> {
    let min = scan.opts.duplicate_min_bytes.max(1);
    // 1. By size, one entry per file: a hard link is another name for it, not a copy. Only
    //    files that share their size with another are asked which file they are, because on
    //    Windows that means opening each one.
    let mut by_len: HashMap<u64, Vec<&IndexEntry>> = HashMap::new();
    for e in index {
        if e.stat.len < min || e.stat.is_symlink || !e.stat.is_file {
            continue;
        }
        by_len.entry(e.stat.len).or_default().push(e);
    }
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let candidates: Vec<Vec<&IndexEntry>> = by_len
        .into_values()
        .filter(|v| v.len() > 1)
        .map(|mut v| {
            v.retain(|e| fsinfo::file_id(&e.path, &e.stat).is_none_or(|id| seen.insert(id)));
            v
        })
        .filter(|v| v.len() > 1)
        .collect();

    // 2. Partial hash, 3. full hash, in parallel per size bucket.
    let mut sets: Vec<(blake3::Hash, Vec<&IndexEntry>)> = candidates
        .par_iter()
        .flat_map_iter(|bucket| {
            let mut by_partial: HashMap<blake3::Hash, Vec<&IndexEntry>> = HashMap::new();
            for e in bucket {
                if scan.cancelled() {
                    break;
                }
                if let Ok(h) = partial_hash(&e.path, e.stat.len) {
                    by_partial.entry(h).or_default().push(*e);
                }
            }
            let mut out = Vec::new();
            for group in by_partial.into_values().filter(|v| v.len() > 1) {
                let mut by_full: HashMap<blake3::Hash, Vec<&IndexEntry>> = HashMap::new();
                for e in group {
                    if scan.cancelled() {
                        break;
                    }
                    if let Ok(h) = full_hash(&e.path)
                        && unchanged(e)
                    {
                        by_full.entry(h).or_default().push(e);
                    }
                }
                out.extend(by_full.into_iter().filter(|(_, v)| v.len() > 1));
            }
            out
        })
        .collect();
    for (_, v) in &mut sets {
        v.sort_by(|a, b| a.path.cmp(&b.path));
    }
    sets.sort_by(|a, b| b.1[0].stat.disk.cmp(&a.1[0].stat.disk).then_with(|| a.1[0].path.cmp(&b.1[0].path)));
    sets
}

/// Order two copies by the keep-rules: `Less` means `a` is the better one to keep.
pub fn keep_order(scan: &Scan<'_>, rules: &[KeepRule], a: &IndexEntry, b: &IndexEntry) -> CmpOrdering {
    for rule in rules {
        let ord = match rule {
            KeepRule::Synced => b.cloud.is_some().cmp(&a.cloud.is_some()),
            KeepRule::PersonalFolder => {
                in_personal_folder(scan.layout(), &b.path).cmp(&in_personal_folder(scan.layout(), &a.path))
            }
            KeepRule::Oldest => a.stat.mtime.unwrap_or(i64::MAX).cmp(&b.stat.mtime.unwrap_or(i64::MAX)),
        };
        if ord != CmpOrdering::Equal {
            return ord;
        }
    }
    a.path.cmp(&b.path)
}

/// The duplicates group: every copy, the kept one marked; nothing ticked.
pub fn group(scan: &Scan<'_>, index: &[IndexEntry]) -> Group {
    let mut g = Group::new(
        "duplicates",
        Section::Duplicates,
        Icon::Duplicate,
        Msg::new("duplicates-title"),
        Msg::new("duplicates-why"),
    );
    let sets = find_sets(scan, index);
    for (n, (hash, mut copies)) in sets.into_iter().enumerate() {
        copies.sort_by(|a, b| keep_order(scan, &scan.opts.keep_rules, a, b));
        let set = u32::try_from(n + 1).unwrap_or(u32::MAX);
        let count = u32::try_from(copies.len()).unwrap_or(u32::MAX);
        let kept_path = copies[0].path.clone();
        for (i, e) in copies.iter().enumerate() {
            let keep = i == 0;
            let ft = file_type_of(&e.path);
            let action = if keep { Action::Keep } else { Action::quarantine() };
            let risk = if ft.is_personal() { RiskLevel::High } else { RiskLevel::Moderate };
            let mut f = Finding::new(&g.id, e.path.clone(), e.stat.disk, FindingKind::File, ft, risk, action)
                .used(e.stat.last_used(), UsedSource::Opened)
                .personal(ft.is_personal());
            f.note = Some(if keep {
                Msg::new("duplicates-keep")
            } else {
                Msg::new("duplicates-copy-of").path("path", kept_path.clone())
            });
            f.cloud.clone_from(&e.cloud);
            f.duplicate = Some(DuplicateInfo { set, copies: count, keep, hash: hash.to_hex().to_string() });
            g.items.push(f);
        }
    }
    // The copy the user chose to keep on the app's Duplicates screen, as the app keeps it.
    if let Some(rule) = scan.opts.keep {
        let personal: Vec<PathBuf> =
            scan.layout().personal_folders().iter().map(|p| p.to_path_buf()).collect();
        apply_keep(&mut g, rule, &personal);
    }
    g
}

// ───────────────────────────── which copy to keep ─────────────────────────────

/// Which copy of a duplicate set to keep, as the Duplicates screen offers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// The copy in Pictures, Documents, Videos or Music; then the oldest.
    PersonalFolder,
    Oldest,
    Newest,
    /// The copy in a cloud sync folder; then the oldest.
    Synced,
}

impl Keep {
    pub const ALL: [Keep; 4] = [Keep::PersonalFolder, Keep::Oldest, Keep::Newest, Keep::Synced];
}

impl Keep {
    /// The choice saved as its place in [`Keep::ALL`] (the app's `keep_rule` setting).
    pub fn from_index(i: usize) -> Option<Keep> {
        Keep::ALL.get(i).copied()
    }

    /// The choice the app has saved in its settings (`app.json` next to Spacebooster's
    /// state), for the command line to keep the same copies; `None` when there's none.
    pub fn saved() -> Option<Keep> {
        let text = std::fs::read_to_string(crate::db::data_dir().join("app.json")).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        v.get("keep_rule")
            .and_then(serde_json::Value::as_u64)
            .and_then(|i| usize::try_from(i).ok())
            .and_then(Keep::from_index)
    }
}

fn modified(f: &Finding) -> i64 {
    std::fs::metadata(&f.path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .or(f.last_used)
        .unwrap_or(i64::MAX)
}

/// Re-choose the kept copy of every set in a duplicates group, as the app does with the
/// user's choice on its Duplicates screen (and the command line with the same choice).
pub fn apply_keep(g: &mut Group, rule: Keep, personal_dirs: &[PathBuf]) {
    let mut sets: Vec<u32> = g.items.iter().filter_map(|f| f.duplicate.as_ref().map(|d| d.set)).collect();
    sets.sort_unstable();
    sets.dedup();
    for set in sets {
        let copies: Vec<&Finding> =
            g.items.iter().filter(|f| f.duplicate.as_ref().is_some_and(|d| d.set == set)).collect();
        let Some(best) = choose(&copies, rule, personal_dirs) else { continue };
        let best = best.path.clone();
        mark_kept(g, set, &best);
    }
}

/// The copy `rule` keeps; ties go to the oldest, then the shortest path.
fn choose<'a>(copies: &[&'a Finding], rule: Keep, personal_dirs: &[PathBuf]) -> Option<&'a Finding> {
    let in_personal = |f: &Finding| personal_dirs.iter().any(|d| f.path.starts_with(d));
    copies
        .iter()
        .min_by(|a, b| {
            let primary = match rule {
                Keep::PersonalFolder => in_personal(b).cmp(&in_personal(a)),
                Keep::Synced => b.cloud.is_some().cmp(&a.cloud.is_some()),
                Keep::Oldest => modified(a).cmp(&modified(b)),
                Keep::Newest => modified(b).cmp(&modified(a)),
            };
            primary
                .then_with(|| modified(a).cmp(&modified(b)))
                .then_with(|| a.path.as_os_str().len().cmp(&b.path.as_os_str().len()))
                .then_with(|| a.path.cmp(&b.path))
        })
        .copied()
}

/// Make `kept` the kept copy of `set`: it gets `Keep`, the others become removable (or
/// info-only when they're synced: removing a synced copy deletes it everywhere).
pub fn mark_kept(g: &mut Group, set: u32, kept: &Path) {
    for f in &mut g.items {
        let Some(d) = f.duplicate.as_mut() else { continue };
        if d.set != set {
            continue;
        }
        d.keep = f.path == kept;
        if d.keep {
            f.action = Action::Keep;
            f.note = Some(Msg::new("duplicates-keep"));
        } else {
            f.action = match &f.cloud {
                Some(c) => Action::None {
                    reason: Msg::new("cloud-synced-not-removed").text("provider", c.provider.name()),
                },
                None => Action::quarantine(),
            };
            f.note = Some(Msg::new("duplicates-copy-of").path("path", kept.to_path_buf()));
        }
    }
    finish_group(g);
}
