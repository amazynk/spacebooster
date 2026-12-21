//! The Downloads folder: installers already installed, disk images, archives already
//! unpacked, unfinished downloads and old files.
//!
//! Each entry lands in at most one group, in that order of precedence.

use std::path::{Path, PathBuf};

use super::{
    apps,
    engine::Scan,
    fsinfo::{self, FileStat},
    model::{
        Action, FileType, Finding, FindingKind, Group, Icon, Msg, RiskLevel, Section, UsedSource,
        extension_of, file_type_of,
    },
};

const PARTIAL_EXTS: &[&str] = &["crdownload", "part", "partial", "download", "opdownload", "tmp"];
const ARCHIVE_EXTS: &[&str] = &["zip", "7z", "rar", "tar", "tgz", "tar.gz", "tar.xz", "tar.bz2", "tar.zst"];

#[expect(clippy::too_many_lines, reason = "one pass over Downloads, one branch per group")]
pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let dir = scan.layout().downloads.clone();
    let entries = fsinfo::children(&dir);
    if entries.is_empty() {
        return;
    }
    let now = scan.ctx.now;
    let partial_cutoff = now - i64::try_from(scan.opts.partial_download_hours * 3600).unwrap_or(i64::MAX);
    let old_cutoff = now - fsinfo::days(scan.opts.old_download_days);

    let mut installers = new_group("downloads.installers", Icon::Installer, "downloads-installers");
    let mut images = new_group("downloads.disk-images", Icon::DiskImage, "downloads-disk-images");
    let mut extracted = new_group("downloads.extracted", Icon::Archive, "downloads-extracted");
    let mut partial = new_group("downloads.partial", Icon::PartialDownload, "downloads-partial");
    let mut old = Group::new(
        "downloads.old",
        Section::Downloads,
        Icon::Clock,
        Msg::new("downloads-old-title"),
        Msg::new("downloads-old-why").days("days", scan.opts.old_download_days),
    );

    for path in &entries {
        if scan.cancelled() {
            return;
        }
        let Some(st) = fsinfo::lstat(path) else { continue };
        if st.is_symlink {
            continue;
        }
        let name = fsinfo::name_of(path);
        if name.starts_with('.') || name.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let ext = extension_of(path);
        let (size, last_used) = if st.is_dir {
            let u = fsinfo::usage(path, scan.os(), scan.cancel);
            (u.bytes, u.newest_used)
        } else {
            (st.disk, st.last_used())
        };
        let kind = if st.is_dir { FindingKind::Folder } else { FindingKind::File };

        // 1. Unfinished downloads that stopped changing.
        if PARTIAL_EXTS.contains(&ext.as_str()) && st.mtime.is_some_and(|m| m < partial_cutoff) {
            partial.items.push(
                Finding::new(
                    &partial.id,
                    path.clone(),
                    size,
                    kind,
                    FileType::Other,
                    RiskLevel::Safe,
                    Action::quarantine(),
                )
                .used(last_used, UsedSource::Opened)
                .recommended(true),
            );
            continue;
        }
        // 2. Installers of apps that are installed.
        if !st.is_dir
            && (file_type_of(path) == FileType::Installer || ext == "dmg")
            && let Some(app) = apps::app_for_installer(&name, scan.installed_apps())
        {
            installers.items.push(
                Finding::new(
                    &installers.id,
                    path.clone(),
                    size,
                    kind,
                    FileType::Installer,
                    RiskLevel::Safe,
                    Action::quarantine(),
                )
                .used(last_used, UsedSource::Opened)
                .note(Msg::new("downloads-installer-installed-as").text("app", app.name.clone()))
                .recommended(true),
            );
            continue;
        }
        // 3. Archives with an unpacked folder next to them.
        if !st.is_dir
            && ARCHIVE_EXTS.contains(&ext.as_str())
            && let Some(folder) = extracted_sibling(path, &ext, &st)
        {
            let folder_name = fsinfo::name_of(&folder);
            extracted.items.push(
                Finding::new(
                    &extracted.id,
                    path.clone(),
                    size,
                    kind,
                    FileType::Archive,
                    RiskLevel::Low,
                    Action::quarantine(),
                )
                .used(last_used, UsedSource::Opened)
                .note(Msg::new("downloads-extracted-into").text("folder", folder_name)),
            );
            continue;
        }
        // 4. Disk images.
        if !st.is_dir && ext == "iso" {
            images.items.push(
                Finding::new(
                    &images.id,
                    path.clone(),
                    size,
                    kind,
                    FileType::DiskImage,
                    RiskLevel::Low,
                    Action::quarantine(),
                )
                .used(last_used, UsedSource::Opened),
            );
            continue;
        }
        // 5. Anything not opened for a long time. Possibly personal: never ticked.
        if last_used.is_some_and(|t| t < old_cutoff) {
            let ft = if st.is_dir { FileType::Folder } else { file_type_of(path) };
            let mut f = Finding::new(
                &old.id,
                path.clone(),
                size,
                kind,
                ft,
                RiskLevel::Moderate,
                Action::quarantine(),
            )
            .used(last_used, UsedSource::Opened)
            .personal(ft.is_personal() || ft == FileType::Folder || ft == FileType::Other);
            if let Some(t) = last_used {
                f = f.note(Msg::new("downloads-not-opened-since").date("date", t));
            }
            old.items.push(f);
        }
    }
    for g in [partial, installers, extracted, images, old] {
        emit(g);
    }
}

fn new_group(id: &str, icon: Icon, msg: &str) -> Group {
    Group::new(id, Section::Downloads, icon, Msg::new(format!("{msg}-title")), Msg::new(format!("{msg}-why")))
}

/// The folder an archive was unpacked into: a non-empty sibling folder named like the archive
/// (`foo.zip` → `foo/`, `foo-1.2.tar.gz` → `foo-1.2/`), created after the archive.
fn extracted_sibling(path: &Path, ext: &str, st: &FileStat) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy().to_string();
    let stem = &name[..name.len().checked_sub(ext.len() + 1)?];
    if stem.is_empty() {
        return None;
    }
    let parent = path.parent()?;
    let candidates = [stem.to_string(), format!("{stem} (1)")];
    for c in candidates {
        let folder = parent.join(&c);
        let Some(fst) = fsinfo::lstat(&folder) else { continue };
        if !fst.is_dir || fsinfo::children(&folder).is_empty() {
            continue;
        }
        // Unpacked after (or around) the download: the folder isn't older than the archive.
        let archive_m = st.mtime.unwrap_or(0);
        if fst.mtime.is_some_and(|m| m + 60 >= archive_m) {
            return Some(folder);
        }
    }
    None
}
