//! Trash / Recycle Bin, per drive. Emptying always goes through the OS (the `trash` crate's
//! purge, or the Finder on macOS), never a raw delete of the bin; it can't be undone, so it is
//! never ticked and needs explicit confirmation.

use std::path::{Path, PathBuf};

use super::{
    engine::Scan,
    fsinfo,
    layout::TargetOs,
    model::{Action, FileType, Finding, FindingKind, Group, Icon, Msg, PreviewKind, RiskLevel, Section},
    runner::mount_for,
};

/// One Trash folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashBin {
    /// The folder holding the trashed files (what gets measured).
    pub path: PathBuf,
    /// The drive it belongs to.
    pub drive: PathBuf,
}

/// The Trash folders of the user in this layout.
pub fn bins(scan: &Scan<'_>) -> Vec<TrashBin> {
    let l = scan.layout();
    let mut out = Vec::new();
    match l.os {
        TargetOs::Linux => {
            let home_drive = mount_for(&l.home, &l.drives).unwrap_or_else(|| l.sys_root.clone());
            out.push(TrashBin { path: l.xdg_data.join("Trash"), drive: home_drive.clone() });
            if let Some(uid) = l.uid {
                for d in &l.drives {
                    if *d == home_drive {
                        continue;
                    }
                    out.push(TrashBin { path: d.join(format!(".Trash-{uid}")), drive: d.clone() });
                    out.push(TrashBin { path: d.join(".Trash").join(uid.to_string()), drive: d.clone() });
                }
            }
        }
        TargetOs::MacOs => {
            out.push(TrashBin { path: l.home.join(".Trash"), drive: l.sys_root.clone() });
            if let Some(uid) = l.uid {
                for d in &l.drives {
                    if *d == l.sys_root {
                        continue;
                    }
                    out.push(TrashBin { path: d.join(".Trashes").join(uid.to_string()), drive: d.clone() });
                }
            }
        }
        TargetOs::Windows => {
            for d in &l.drives {
                out.push(TrashBin { path: d.join("$Recycle.Bin"), drive: d.clone() });
            }
        }
    }
    out.retain(|b| b.path.is_dir());
    out
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let mut group =
        Group::new("trash", Section::Trash, Icon::Trash, Msg::new("trash-title"), Msg::new("trash-why"));
    if scan.os() == TargetOs::MacOs {
        group = group.notice(Msg::new("trash-empties-all"));
    }
    for bin in bins(scan) {
        if scan.cancelled() {
            return;
        }
        let size = bin_usage(&bin.path, scan);
        let mut f = Finding::new(
            &group.id,
            bin.path.clone(),
            size,
            FindingKind::TrashBin,
            FileType::Folder,
            RiskLevel::Moderate,
            Action::EmptyTrash { bin: bin.path.clone(), drive: bin.drive.clone() },
        )
        .label(Msg::new("trash-bin-on-drive").text("drive", bin.drive.display().to_string()))
        .note(Msg::new("cannot-undo"));
        f.preview = PreviewKind::Folder;
        f.personal = false;
        group.items.push(f);
    }
    emit(group);
}

/// Size of a bin's trashed files: freedesktop keeps them under `files/` (and metadata under
/// `info/`); Windows bins skip `desktop.ini`.
fn bin_usage(path: &Path, scan: &Scan<'_>) -> u64 {
    let files = path.join("files");
    let root = if files.is_dir() { files } else { path.to_path_buf() };
    let mut seen = std::collections::HashSet::new();
    fsinfo::usage_with(&root, scan.os(), scan.cancel, &mut seen, |e| {
        !e.file_name().to_string_lossy().eq_ignore_ascii_case("desktop.ini")
    })
    .bytes
}
