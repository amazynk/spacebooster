//! iPhone and iPad backups: one per device and date, from Finder or
//! iTunes on macOS and from iTunes / Apple Devices on Windows. Personal, never ticked.

use std::path::PathBuf;

use super::{
    engine::Scan,
    fsinfo,
    layout::TargetOs,
    model::{
        Action, FileType, Finding, FindingKind, Group, Icon, Msg, PreviewKind, RiskLevel, Section, UsedSource,
    },
};

/// Where backups are kept on this system.
fn roots(scan: &Scan<'_>) -> Vec<PathBuf> {
    let l = scan.layout();
    match l.os {
        TargetOs::MacOs => vec![l.library("Application Support/MobileSync/Backup")],
        TargetOs::Windows => vec![
            l.roaming_app_data.join("Apple Computer").join("MobileSync").join("Backup"),
            l.home.join("Apple").join("MobileSync").join("Backup"),
        ],
        TargetOs::Linux => Vec::new(),
    }
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    // The id predates the Files area; it stays for anything that saved it.
    let mut backups = Group::new(
        "system.mac.ios-backups",
        Section::Backups,
        Icon::Phone,
        Msg::new("mac-ios-backups-title"),
        Msg::new("mac-ios-backups-why"),
    );
    for root in roots(scan) {
        for dir in fsinfo::children(&root) {
            if scan.cancelled() {
                return;
            }
            if fsinfo::lstat(&dir).is_none_or(|s| !s.is_dir) {
                continue;
            }
            let plist = std::fs::read_to_string(dir.join("Info.plist")).unwrap_or_default();
            let device = super::apps::plist_string(&plist, "Device Name");
            let u = fsinfo::usage(&dir, scan.os(), scan.cancel);
            let date = super::apps::plist_string(&plist, "Last Backup Date")
                .and_then(|d| chrono::DateTime::parse_from_rfc3339(&d).ok().map(|d| d.timestamp()))
                .or(u.newest_mtime)
                .unwrap_or(0);
            let label = match device {
                Some(d) => Msg::new("mac-ios-backup-of").text("device", d).date("date", date),
                None => Msg::new("mac-ios-backup-unknown").date("date", date),
            };
            let mut f = Finding::new(
                &backups.id,
                dir.clone(),
                u.bytes,
                FindingKind::Backup,
                FileType::Folder,
                RiskLevel::High,
                Action::quarantine(),
            )
            .label(label)
            .used(Some(date), UsedSource::BackedUp)
            .personal(true);
            f.preview = PreviewKind::None;
            backups.items.push(f);
        }
    }
    if !backups.items.is_empty() {
        emit(backups);
    }
}
