//! Music: sound libraries, caches and project backups.
//!
//! - Logic Pro / `GarageBand` sound libraries (macOS): their size, with removal pointed to the
//!   app's own Sound Library menu. We never touch them.
//! - Ableton Live's decoding cache: SAFE with Live closed.
//! - Ableton project `Backup` folders (inside `… Project` folders in Music and Documents) and FL
//!   Studio's backup folder: Low, never ticked; they're older versions of your own work.

use std::path::{Path, PathBuf};

use super::{
    engine::Scan,
    fsinfo,
    layout::TargetOs,
    model::{Action, FileType, Finding, FindingKind, Group, Icon, Msg, RiskLevel, Section, UsedSource},
    running::{App, Running},
};

const ABLETON: App = App::new("Ableton Live", "Ableton Live");

/// How deep to look for Ableton projects in Music and Documents.
const DEPTH: usize = 4;

fn group(id: &str, icon: Icon) -> Group {
    Group::new(
        &format!("music.{id}"),
        Section::Music,
        icon,
        Msg::new(format!("music-{id}-title")),
        Msg::new(format!("music-{id}-why")),
    )
}

fn is_dir(p: &Path) -> bool {
    fsinfo::lstat(p).is_some_and(|s| s.is_dir)
}

fn sound_libraries(scan: &Scan<'_>) -> Group {
    let mut g = group("sound-library", Icon::Audio);
    if scan.os() != TargetOs::MacOs {
        return g;
    }
    let l = scan.layout();
    for (app, rel) in [
        ("Logic Pro", "Library/Application Support/Logic"),
        ("GarageBand", "Library/Application Support/GarageBand"),
        ("Apple Loops", "Library/Audio/Apple Loops/Apple"),
    ] {
        let path = l.sys(rel);
        if scan.cancelled() || !is_dir(&path) {
            continue;
        }
        let u = fsinfo::usage(&path, scan.os(), scan.cancel);
        if u.bytes == 0 {
            continue;
        }
        g.items.push(
            Finding::new(
                &g.id,
                path,
                u.bytes,
                FindingKind::Folder,
                FileType::Audio,
                RiskLevel::Moderate,
                Action::None { reason: Msg::new("music-sound-library-how") },
            )
            .label(Msg::new("music-sound-library-item").text("app", app))
            .used(u.newest_mtime, UsedSource::Changed)
            .personal(false)
            .recommended(false),
        );
    }
    g
}

fn ableton_cache_dirs(scan: &Scan<'_>) -> Vec<PathBuf> {
    let l = scan.layout();
    let mut out = vec![l.music.join("Ableton/Cache"), l.documents.join("Ableton/Cache")];
    match l.os {
        TargetOs::MacOs => out.push(l.library("Caches/Ableton/Cache")),
        TargetOs::Windows => {
            out.push(l.roaming_app_data.join("Ableton/Cache"));
            out.push(l.local_app_data.join("Ableton/Cache"));
        }
        TargetOs::Linux => {}
    }
    out
}

fn caches(scan: &Scan<'_>, running: &Running) -> Group {
    let mut g = group("caches", Icon::Temp);
    let found: Vec<PathBuf> = ableton_cache_dirs(scan).into_iter().filter(|p| is_dir(p)).collect();
    if found.is_empty() {
        return g;
    }
    let open = running.any(scan, &[ABLETON]);
    for path in found {
        let u = fsinfo::usage(&path, scan.os(), scan.cancel);
        if u.bytes == 0 {
            continue;
        }
        let action = if open {
            Action::None { reason: Msg::new("app-is-open").text("app", "Ableton Live") }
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
            .label(Msg::new("music-ableton-cache"))
            .used(u.newest_mtime, UsedSource::Changed)
            .personal(false)
            .recommended(true),
        );
    }
    g
}

/// `… Project/Backup` folders under `root`, `DEPTH` levels down.
fn ableton_backups(root: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    for p in fsinfo::children(root) {
        if !is_dir(&p) {
            continue;
        }
        let name = fsinfo::name_of(&p);
        if name.starts_with('.') {
            continue;
        }
        if name.ends_with(" Project") {
            let backup = p.join("Backup");
            if is_dir(&backup) {
                out.push(backup);
            }
        } else {
            ableton_backups(&p, depth - 1, out);
        }
    }
}

fn backups(scan: &Scan<'_>) -> Group {
    let mut g = group("backups", Icon::Audio);
    let l = scan.layout();
    let mut found = Vec::new();
    for root in [&l.music, &l.documents] {
        ableton_backups(root, DEPTH, &mut found);
    }
    let fl = l.documents.join("Image-Line/FL Studio/Projects/Backup");
    if is_dir(&fl) {
        found.push(fl);
    }
    for path in found {
        if scan.cancelled() {
            break;
        }
        let u = fsinfo::usage(&path, scan.os(), scan.cancel);
        if u.bytes == 0 {
            continue;
        }
        let project = path.parent().map_or_else(String::new, fsinfo::name_of);
        let project = project.strip_suffix(" Project").unwrap_or(&project).to_string();
        g.items.push(
            Finding::new(
                &g.id,
                path,
                u.bytes,
                FindingKind::FolderContents,
                FileType::Folder,
                RiskLevel::Low,
                Action::quarantine_contents(),
            )
            .label(Msg::new("music-backup-item").text("project", project))
            .used(u.newest_mtime, UsedSource::Changed)
            .personal(false)
            .recommended(false),
        );
    }
    g
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let running = Running::new(scan);
    for mut g in [sound_libraries(scan), caches(scan, &running), backups(scan)] {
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
