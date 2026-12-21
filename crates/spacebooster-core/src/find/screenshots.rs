//! Old screenshots and screen recordings: from where the system
//! saves them, grouped by month. Personal, never ticked; they go to quarantine.
//!
//! - macOS: the folder `com.apple.screencapture location` names, else the Desktop.
//! - Windows: `Pictures\Screenshots` and the Game Bar's `Videos\Captures`.
//! - Linux: `Pictures/Screenshots`, and screenshots saved straight into `Pictures`.
//!
//! In a folder only screenshots go to, every picture and video counts; elsewhere (the Desktop,
//! `Pictures`) only files named the way the system names them.

use std::{collections::BTreeMap, path::PathBuf};

use super::{
    engine::Scan,
    fsinfo,
    layout::TargetOs,
    model::{
        Action, FileType, Finding, FindingKind, Group, Icon, Msg, OsCommand, RiskLevel, Section, UsedSource,
    },
};

/// How systems name screenshots and recordings, lower-cased, in the languages we ship and a
/// few more.
const NAME_PREFIXES: &[&str] = &[
    "screenshot",
    "screen shot",
    "screen recording",
    "bildschirmfoto",
    "bildschirmaufnahme",
    "capture d’écran",
    "capture d'écran",
    "enregistrement de l’écran",
    "enregistrement de l'écran",
    "captura de pantalla",
    "grabación de pantalla",
    "schermafbeelding",
    "schermopname",
];

/// A folder to look in, and whether everything in it is a screenshot.
fn folders(scan: &Scan<'_>) -> Vec<(PathBuf, bool)> {
    let l = scan.layout();
    match l.os {
        TargetOs::MacOs => {
            let configured = scan
                .runner()
                .run(&OsCommand::new("defaults", &["read", "com.apple.screencapture", "location"]))
                .ok()
                .filter(super::runner::CmdOutput::success)
                .map(|o| o.stdout.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(|s| match s.strip_prefix("~/") {
                    Some(rest) => l.home_path(rest),
                    None => PathBuf::from(s),
                });
            match configured {
                Some(dir) if dir != l.desktop => vec![(dir, true), (l.desktop.clone(), false)],
                _ => vec![(l.desktop.clone(), false)],
            }
        }
        TargetOs::Windows => vec![(l.pictures.join("Screenshots"), true), (l.videos.join("Captures"), true)],
        TargetOs::Linux => vec![(l.pictures.join("Screenshots"), true), (l.pictures.clone(), false)],
    }
}

fn is_named_like_one(name: &str) -> bool {
    let lower = name.to_lowercase();
    NAME_PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// "2026-03" for the month a file was made in.
fn month_of(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map_or_else(|| "?".into(), |d| d.format("%Y-%m").to_string())
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let mut months: BTreeMap<String, Group> = BTreeMap::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for (dir, all) in folders(scan) {
        if seen.contains(&dir) {
            continue;
        }
        seen.push(dir.clone());
        for path in fsinfo::children(&dir) {
            if scan.cancelled() {
                return;
            }
            let Some(st) = fsinfo::lstat(&path).filter(|s| s.is_file) else { continue };
            let name = fsinfo::name_of(&path);
            let file_type = super::model::file_type_of(&path);
            let media = matches!(file_type, FileType::Picture | FileType::Video);
            if !media || (!all && !is_named_like_one(&name)) {
                continue;
            }
            let made = st.mtime.unwrap_or(0);
            let month = month_of(made);
            let g = months.entry(month.clone()).or_insert_with(|| {
                Group::new(
                    &format!("screenshots.{month}"),
                    Section::Screenshots,
                    if file_type == FileType::Video { Icon::Video } else { Icon::Picture },
                    Msg::new("screenshots-month-title").text("month", month.clone()),
                    Msg::new("screenshots-why"),
                )
            });
            let f = Finding::new(
                &g.id,
                path.clone(),
                st.disk,
                FindingKind::File,
                file_type,
                RiskLevel::Moderate,
                Action::quarantine(),
            )
            .used(Some(made), UsedSource::Changed)
            .personal(true);
            g.items.push(f);
        }
    }
    // Newest month first, as a photo app lists them.
    for (_, g) in months.into_iter().rev() {
        emit(g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_names_are_recognised() {
        assert!(is_named_like_one("Screenshot 2026-03-05 at 10.11.12.png"));
        assert!(is_named_like_one("Screen Recording 2026-03-05 at 10.11.12.mov"));
        assert!(is_named_like_one("Bildschirmfoto 2026-03-05 um 10.11.12.png"));
        assert!(is_named_like_one("Capture d’écran 2026-03-05 à 10.11.12.png"));
        assert!(!is_named_like_one("holiday.png"));
        assert_eq!(month_of(1_772_668_800), "2026-03");
    }
}
