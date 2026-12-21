//! Video: what video apps make and can make again, and old recordings.
//!
//! - Final Cut Pro: per library (`*.fcpbundle` in Movies), its render files (SAFE: Final Cut
//!   renders again) and its optimized and proxy media (Low: they're made from the original
//!   media, which may since be gone). The row also points to Final Cut's own "Delete Generated
//!   Library Files".
//! - Premiere Pro / After Effects / Media Encoder media cache and peak files, After Effects'
//!   disk cache and `DaVinci Resolve`'s `CacheClip`: SAFE.
//! - OBS recordings in its recording folder, named the way OBS names them: personal, never
//!   ticked.
//!
//! An app's files are offered only while it's closed; otherwise they're listed only.

use std::path::{Path, PathBuf};

use super::{
    engine::Scan,
    fsinfo,
    layout::TargetOs,
    model::{Action, FileType, Finding, FindingKind, Group, Icon, Msg, RiskLevel, Section, UsedSource},
    running::{App, Running},
};

const FINAL_CUT: App = App::new("Final Cut Pro", "Final Cut Pro.exe");
const PREMIERE: App = App::new("Adobe Premiere Pro", "Adobe Premiere Pro.exe");
const AFTER_EFFECTS: App = App::new("After Effects", "AfterFX.exe");
const MEDIA_ENCODER: App = App::new("Adobe Media Encoder", "Adobe Media Encoder.exe");
const RESOLVE: App = App::new("DaVinci Resolve", "Resolve.exe");

fn group(id: &str, icon: Icon) -> Group {
    Group::new(
        &format!("video.{id}"),
        Section::Video,
        icon,
        Msg::new(format!("video-{id}-title")),
        Msg::new(format!("video-{id}-why")),
    )
}

/// The action for an app's own files: quarantine while it's closed, listed only while open.
fn while_closed(open: bool, action: Action, app: &str) -> Action {
    if open { Action::None { reason: Msg::new("app-is-open").text("app", app) } } else { action }
}

fn is_dir(p: &Path) -> bool {
    fsinfo::lstat(p).is_some_and(|s| s.is_dir)
}

// ───────────────────────────── Final Cut Pro ─────────────────────────────

/// Render files and transcoded media inside a library's events.
fn generated(library: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut render = Vec::new();
    let mut transcoded = Vec::new();
    for event in fsinfo::children(library).into_iter().filter(|p| is_dir(p)) {
        let r = event.join("Render Files");
        if is_dir(&r) {
            render.push(r);
        }
        let t = event.join("Transcoded Media");
        if is_dir(&t) {
            transcoded.push(t);
        }
    }
    (render, transcoded)
}

fn final_cut(scan: &Scan<'_>, running: &Running) -> Group {
    let mut g = group("finalcut", Icon::Video);
    if scan.os() != TargetOs::MacOs {
        return g;
    }
    let movies = &scan.layout().videos;
    let mut libraries: Vec<PathBuf> = fsinfo::children(movies);
    // One level down too: people keep libraries in a folder per project.
    for sub in fsinfo::children(movies).into_iter().filter(|p| is_dir(p)) {
        if !fsinfo::has_ext(&fsinfo::name_of(&sub), "fcpbundle") {
            libraries.extend(fsinfo::children(&sub));
        }
    }
    libraries.retain(|p| is_dir(p) && fsinfo::has_ext(&fsinfo::name_of(p), "fcpbundle"));
    let open = !libraries.is_empty() && running.any(scan, &[FINAL_CUT]);
    for lib in libraries {
        if scan.cancelled() {
            break;
        }
        let name = lib.file_stem().map_or_default(|s| s.to_string_lossy().into_owned());
        let (render, transcoded) = generated(&lib);
        for (paths, risk, label) in [
            (render, RiskLevel::Safe, "video-fcp-render"),
            (transcoded, RiskLevel::Low, "video-fcp-transcoded"),
        ] {
            let Some(first) = paths.first().cloned() else { continue };
            let mut size = 0;
            let mut newest = None;
            for p in &paths {
                let u = fsinfo::usage(p, scan.os(), scan.cancel);
                size += u.bytes;
                newest = newest.max(u.newest_mtime);
            }
            let mut f = Finding::new(
                &g.id,
                first,
                size,
                FindingKind::Folder,
                FileType::Video,
                risk,
                while_closed(open, Action::quarantine(), "Final Cut Pro"),
            )
            .discriminated(&g.id, label)
            .label(Msg::new(label).text("library", name.clone()))
            .note(Msg::new("video-fcp-how"))
            .used(newest, UsedSource::Changed)
            .personal(false)
            .recommended(risk == RiskLevel::Safe);
            f.extra_paths = paths.into_iter().skip(1).collect();
            g.items.push(f);
        }
    }
    g
}

// ───────────────────────────── caches ─────────────────────────────

/// Caches the apps fill again: (label, folder, apps that use it).
fn caches(scan: &Scan<'_>) -> Vec<(&'static str, PathBuf, &'static [App])> {
    const ADOBE: &[App] = &[PREMIERE, AFTER_EFFECTS, MEDIA_ENCODER];
    let l = scan.layout();
    let common = match l.os {
        TargetOs::MacOs => Some(l.library("Application Support/Adobe/Common")),
        TargetOs::Windows => Some(l.roaming_app_data.join("Adobe/Common")),
        TargetOs::Linux => None,
    };
    let mut out = Vec::new();
    if let Some(common) = common {
        out.push(("video-media-cache", common.join("Media Cache Files"), ADOBE));
        out.push(("video-media-cache", common.join("Media Cache"), ADOBE));
        out.push(("video-peak-files", common.join("Peak Files"), ADOBE));
    }
    match l.os {
        TargetOs::MacOs => out.push(("video-ae-cache", l.library("Caches/Adobe/After Effects"), ADOBE)),
        TargetOs::Windows => {
            out.push(("video-ae-cache", l.temp.join("Adobe/After Effects Disk Cache"), ADOBE));
        }
        TargetOs::Linux => {}
    }
    out.push(("video-resolve-cache", l.videos.join("CacheClip"), &[RESOLVE]));
    out
}

fn app_caches(scan: &Scan<'_>, running: &Running) -> Group {
    let mut g = group("caches", Icon::Temp);
    for (label, path, apps) in caches(scan) {
        if scan.cancelled() || !is_dir(&path) {
            continue;
        }
        let u = fsinfo::usage(&path, scan.os(), scan.cancel);
        if u.bytes == 0 {
            continue;
        }
        let open = running.any(scan, apps);
        g.items.push(
            Finding::new(
                &g.id,
                path,
                u.bytes,
                FindingKind::FolderContents,
                FileType::Folder,
                RiskLevel::Safe,
                while_closed(open, Action::quarantine_contents(), apps.first().map_or("", |a| a.pattern)),
            )
            .label(Msg::new(label))
            .used(u.newest_mtime, UsedSource::Changed)
            .personal(false)
            .recommended(true),
        );
    }
    g
}

// ───────────────────────────── OBS ─────────────────────────────

fn obs_config(scan: &Scan<'_>) -> PathBuf {
    let l = scan.layout();
    match l.os {
        TargetOs::MacOs => l.library("Application Support/obs-studio"),
        TargetOs::Windows => l.roaming_app_data.join("obs-studio"),
        TargetOs::Linux => l.xdg_config.join("obs-studio"),
    }
}

/// Recording folders named in OBS's profiles, else the Movies / Videos folder.
fn obs_folders(scan: &Scan<'_>, config: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for profile in fsinfo::children(&config.join("basic/profiles")) {
        let text = std::fs::read_to_string(profile.join("basic.ini")).unwrap_or_default();
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=')
                && matches!(k.trim(), "FilePath" | "RecFilePath")
                && !v.trim().is_empty()
            {
                let p = PathBuf::from(v.trim());
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }
    let videos = scan.layout().videos.clone();
    if !out.contains(&videos) {
        out.push(videos);
    }
    out
}

/// `2026-03-05 10-11-12.mkv`: how OBS names recordings by default.
fn obs_named(name: &str) -> bool {
    let b = name.as_bytes();
    let digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    b.len() >= 19
        && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18].iter().all(|i| digit(*i))
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b' '
        && b[13] == b'-'
        && b[16] == b'-'
}

fn obs(scan: &Scan<'_>) -> Group {
    let mut g = group("obs", Icon::Video);
    let config = obs_config(scan);
    if !is_dir(&config) {
        return g;
    }
    for dir in obs_folders(scan, &config) {
        for path in fsinfo::children(&dir) {
            if scan.cancelled() {
                return g;
            }
            let Some(st) = fsinfo::lstat(&path).filter(|s| s.is_file) else { continue };
            let name = fsinfo::name_of(&path);
            if !obs_named(&name) || super::model::file_type_of(&path) != FileType::Video {
                continue;
            }
            g.items.push(
                Finding::new(
                    &g.id,
                    path,
                    st.disk,
                    FindingKind::File,
                    FileType::Video,
                    RiskLevel::Moderate,
                    Action::quarantine(),
                )
                .used(st.mtime, UsedSource::Changed)
                .personal(true)
                .recommended(false),
            );
        }
    }
    g
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let running = Running::new(scan);
    let groups = [final_cut(scan, &running), app_caches(scan, &running), obs(scan)];
    for mut g in groups {
        if scan.cancelled() {
            return;
        }
        if g.items.is_empty() {
            continue;
        }
        if g.id == "video.obs" {
            g.items.sort_by_key(|f| f.last_used.unwrap_or(0));
        } else {
            g.items.sort_by_key(|f| std::cmp::Reverse(f.size));
        }
        emit(g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obs_names_are_recognised() {
        assert!(obs_named("2026-03-05 10-11-12.mkv"));
        assert!(!obs_named("Screen Recording 2026-03-05.mov"));
        assert!(!obs_named("2026-03-05.mkv"));
    }
}
