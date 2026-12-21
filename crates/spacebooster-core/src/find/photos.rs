//! Photos: what photo apps make again, RAW+JPEG pairs, and the size of the
//! Photos library.
//!
//! - Lightroom Classic: per catalog (`*.lrcat` in Pictures, three levels down), its previews
//!   (SAFE: rebuilt on demand) and smart previews (Low: they're what you edit with while the
//!   originals are offline). Only with Lightroom closed and the catalog not locked.
//! - Capture One caches (macOS): SAFE with Capture One closed.
//! - RAW+JPEG pairs: per folder, two rows, the JPEGs that have a RAW and the RAWs that have a
//!   JPEG. The user picks which kind to keep; neither is ever ticked.
//! - The Photos library: its size, and where to turn on "Optimize Mac Storage". We never touch
//!   the library itself.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use super::{
    engine::Scan,
    fsinfo,
    layout::TargetOs,
    model::{Action, FileType, Finding, FindingKind, Group, Icon, Msg, RiskLevel, Section, UsedSource},
    running::{App, Running},
};

const LIGHTROOM: App = App::new("Lightroom Classic", "Lightroom.exe");
const CAPTURE_ONE: App = App::new("Capture One", "CaptureOne.exe");

const RAW: &[&str] =
    &["cr2", "cr3", "nef", "nrw", "arw", "raf", "orf", "rw2", "dng", "pef", "srw", "x3f", "3fr", "iiq"];
const JPEG: &[&str] = &["jpg", "jpeg"];

/// How deep to look in Pictures for catalogs and pairs.
const DEPTH: usize = 4;

fn group(id: &str, icon: Icon) -> Group {
    Group::new(
        &format!("photos.{id}"),
        Section::Photos,
        icon,
        Msg::new(format!("photos-{id}-title")),
        Msg::new(format!("photos-{id}-why")),
    )
}

fn is_dir(p: &Path) -> bool {
    fsinfo::lstat(p).is_some_and(|s| s.is_dir)
}

/// Folders we never look inside: libraries and app bundles of their own.
fn is_package(name: &str) -> bool {
    ["photoslibrary", "lrdata", "cosessiondb", "cocatalog", "app", "fcpbundle"]
        .iter()
        .any(|e| fsinfo::has_ext(name, e))
}

/// Folders under Pictures, `DEPTH` levels down, not inside packages.
fn picture_dirs(scan: &Scan<'_>) -> Vec<PathBuf> {
    let root = scan.layout().pictures.clone();
    let mut out = Vec::new();
    let mut level = vec![root];
    for _ in 0..DEPTH {
        let mut next = Vec::new();
        for dir in level {
            if scan.cancelled() {
                return out;
            }
            next.extend(fsinfo::children(&dir).into_iter().filter(|p| {
                is_dir(p) && !is_package(&fsinfo::name_of(p)) && !fsinfo::name_of(p).starts_with('.')
            }));
            out.push(dir);
        }
        level = next;
    }
    out.extend(level);
    out
}

// ───────────────────────────── Lightroom ─────────────────────────────

fn lightroom(scan: &Scan<'_>, dirs: &[PathBuf], running: &Running) -> Group {
    let mut g = group("lightroom", Icon::Picture);
    let catalogs: Vec<PathBuf> = dirs
        .iter()
        .flat_map(|d| fsinfo::children(d))
        .filter(|p| {
            fsinfo::has_ext(&fsinfo::name_of(p), "lrcat") && fsinfo::lstat(p).is_some_and(|s| s.is_file)
        })
        .collect();
    if catalogs.is_empty() {
        return g;
    }
    let app_open = running.any(scan, &[LIGHTROOM]);
    for cat in catalogs {
        let dir = cat.parent().map_or_else(PathBuf::new, Path::to_path_buf);
        let stem = cat.file_stem().map_or_default(|s| s.to_string_lossy().into_owned());
        let locked = dir.join(format!("{stem}.lrcat.lock")).exists();
        for (suffix, risk, label) in [
            ("Previews.lrdata", RiskLevel::Safe, "photos-lr-previews"),
            ("Smart Previews.lrdata", RiskLevel::Low, "photos-lr-smart-previews"),
        ] {
            let path = dir.join(format!("{stem} {suffix}"));
            if scan.cancelled() || !is_dir(&path) {
                continue;
            }
            let u = fsinfo::usage(&path, scan.os(), scan.cancel);
            if u.bytes == 0 {
                continue;
            }
            let action = if app_open || locked {
                Action::None { reason: Msg::new("app-is-open").text("app", "Lightroom Classic") }
            } else {
                Action::quarantine()
            };
            g.items.push(
                Finding::new(&g.id, path, u.bytes, FindingKind::Folder, FileType::Folder, risk, action)
                    .label(Msg::new(label).text("catalog", stem.clone()))
                    .used(u.newest_mtime, UsedSource::Changed)
                    .personal(false)
                    .recommended(risk == RiskLevel::Safe),
            );
        }
    }
    g
}

// ───────────────────────────── Capture One ─────────────────────────────

fn capture_one(scan: &Scan<'_>, running: &Running) -> Group {
    let mut g = group("captureone", Icon::Picture);
    if scan.os() != TargetOs::MacOs {
        return g;
    }
    let caches = scan.layout().library("Caches");
    let found: Vec<PathBuf> = fsinfo::children(&caches)
        .into_iter()
        .filter(|p| {
            let n = fsinfo::name_of(p).to_lowercase();
            (n.starts_with("com.captureone.") || n.starts_with("com.phaseone.captureone")) && is_dir(p)
        })
        .collect();
    if found.is_empty() {
        return g;
    }
    let open = running.any(scan, &[CAPTURE_ONE]);
    for path in found {
        let u = fsinfo::usage(&path, scan.os(), scan.cancel);
        if u.bytes == 0 {
            continue;
        }
        let action = if open {
            Action::None { reason: Msg::new("app-is-open").text("app", "Capture One") }
        } else {
            Action::quarantine_contents()
        };
        g.items.push(
            Finding::new(
                &g.id,
                path,
                u.bytes,
                FindingKind::FolderContents,
                FileType::Folder,
                RiskLevel::Safe,
                action,
            )
            .label(Msg::new("photos-captureone-cache"))
            .used(u.newest_mtime, UsedSource::Changed)
            .personal(false)
            .recommended(true),
        );
    }
    g
}

// ───────────────────────────── RAW + JPEG ─────────────────────────────

fn ext_of(name: &str) -> Option<String> {
    Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase())
}

fn stem_of(name: &str) -> String {
    Path::new(name).file_stem().map_or_default(|s| s.to_string_lossy().to_lowercase())
}

/// `(jpegs, raws)` in `dir` whose stem has both kinds.
fn pairs_in(dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut by_stem: BTreeMap<String, (Vec<PathBuf>, Vec<PathBuf>)> = BTreeMap::new();
    for p in fsinfo::children(dir) {
        let name = fsinfo::name_of(&p);
        let Some(ext) = ext_of(&name) else { continue };
        let slot = by_stem.entry(stem_of(&name)).or_default();
        if JPEG.contains(&ext.as_str()) {
            slot.0.push(p);
        } else if RAW.contains(&ext.as_str()) {
            slot.1.push(p);
        }
    }
    let mut jpegs = Vec::new();
    let mut raws = Vec::new();
    for (_, (j, r)) in by_stem {
        if !j.is_empty() && !r.is_empty() {
            jpegs.extend(j);
            raws.extend(r);
        }
    }
    (jpegs, raws)
}

fn pairs(scan: &Scan<'_>, dirs: &[PathBuf]) -> Group {
    let mut g = group("pairs", Icon::Picture);
    let pictures = &scan.layout().pictures;
    for dir in dirs {
        if scan.cancelled() {
            break;
        }
        let (jpegs, raws) = pairs_in(dir);
        if jpegs.is_empty() {
            continue;
        }
        let folder = dir
            .strip_prefix(pictures)
            .ok()
            .filter(|r| !r.as_os_str().is_empty())
            .map_or_else(|| fsinfo::name_of(dir), |r| r.to_string_lossy().into_owned());
        for (files, label) in [(jpegs, "photos-pairs-jpegs"), (raws, "photos-pairs-raws")] {
            let mut size = 0;
            let mut newest = None;
            for f in &files {
                if let Some(st) = fsinfo::lstat(f) {
                    size += st.disk;
                    newest = newest.max(st.mtime);
                }
            }
            let count = files.len() as u64;
            let mut it = files.into_iter();
            let Some(first) = it.next() else { continue };
            let mut f = Finding::new(
                &g.id,
                first,
                size,
                FindingKind::File,
                FileType::Picture,
                RiskLevel::Moderate,
                Action::quarantine(),
            )
            .discriminated(&g.id, label)
            .label(Msg::new(label).count("count", count).text("folder", folder.clone()))
            .note(Msg::new("photos-pairs-how"))
            .used(newest, UsedSource::Changed)
            .personal(true)
            .recommended(false);
            f.extra_paths = it.collect();
            g.items.push(f);
        }
    }
    g
}

// ───────────────────────────── Photos library ─────────────────────────────

fn photos_library(scan: &Scan<'_>) -> Group {
    let mut g = group("library", Icon::Picture);
    if scan.os() != TargetOs::MacOs {
        return g;
    }
    for path in fsinfo::children(&scan.layout().pictures) {
        if !(fsinfo::has_ext(&fsinfo::name_of(&path), "photoslibrary") && is_dir(&path)) {
            continue;
        }
        let u = fsinfo::usage(&path, scan.os(), scan.cancel);
        let name = path.file_stem().map_or_default(|s| s.to_string_lossy().into_owned());
        let mut f = Finding::new(
            &g.id,
            path,
            u.bytes,
            FindingKind::Folder,
            FileType::Picture,
            RiskLevel::Moderate,
            Action::None { reason: Msg::new("photos-library-how") },
        )
        .label(Msg::new("photos-library-item").text("name", name))
        .personal(true)
        .recommended(false);
        if u.bytes == 0 {
            // macOS keeps the library private unless Spacebooster has Full Disk Access.
            f = f.estimated();
        }
        g.items.push(f);
    }
    g
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let running = Running::new(scan);
    let dirs = picture_dirs(scan);
    let groups = [
        lightroom(scan, &dirs, &running),
        capture_one(scan, &running),
        pairs(scan, &dirs),
        photos_library(scan),
    ];
    for mut g in groups {
        if scan.cancelled() {
            return;
        }
        if g.items.is_empty() {
            continue;
        }
        g.items.sort_by_key(|f| std::cmp::Reverse(f.size));
        emit(g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_are_not_searched() {
        assert!(is_package("Photos Library.photoslibrary"));
        assert!(is_package("Cat Previews.lrdata"));
        assert!(!is_package("2026 Holiday"));
        assert_eq!(stem_of("IMG_0001.CR3"), "img_0001");
        assert_eq!(ext_of("IMG_0001.JPG").as_deref(), Some("jpg"));
    }
}
