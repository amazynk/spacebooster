//! Turning the engine's model into what the screens show: translated, formatted rows.

use std::{path::Path, rc::Rc};

use slint::{Image, Model, ModelRc, SharedString, VecModel};
use spacebooster_core::find::{
    Area,
    model::{Action, FileType, Finding, FindingKind, Group, Icon, PreviewKind, RiskLevel, Section},
};
use spacebooster_ui_markup::{GroupView, ItemView};

use crate::{
    format,
    i18n::{self, tr, trn},
    selection::{ADDED_GROUP, Selection, Ticks},
};

/// Items shown per expanded group; the rest are counted.
pub const ITEMS_SHOWN: usize = 200;

/// Replace `model`'s rows with `rows`, touching only rows that changed, so repeated elements
/// (and the keyboard focus inside them) survive an update.
pub fn sync<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    let old = model.row_count();
    let new = rows.len();
    for (i, row) in rows.into_iter().enumerate() {
        if i < old {
            if model.row_data(i).as_ref() != Some(&row) {
                model.set_row_data(i, row);
            }
        } else {
            model.push(row);
        }
    }
    for i in (new..old).rev() {
        model.remove(i);
    }
}

pub fn strings(items: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(items.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

/// An area's icon.
pub fn area_icon(area: Area) -> &'static str {
    match area {
        Area::Files => "folder",
        Area::Apps => "app",
        Area::System => "drive",
        Area::Developer => "code",
        Area::Games => "game",
        Area::Video => "video",
        Area::Photos => "picture",
        Area::Music => "audio",
        Area::Ai => "model",
        Area::Vms => "virtual_machine",
    }
}

/// An area's colour: an index into the markup's `Theme.tones`, in the order of [`Area::ALL`].
pub fn area_tone(area: Area) -> i32 {
    let i = Area::ALL.iter().position(|a| *a == area).unwrap_or(0);
    i32::try_from(i % 8).unwrap_or(0)
}

pub fn icon_name(icon: Icon) -> &'static str {
    match icon {
        Icon::Installer => "installer",
        Icon::DiskImage => "disk_image",
        Icon::Archive => "archive",
        Icon::PartialDownload => "partial_download",
        Icon::Clock => "clock",
        Icon::Trash => "trash",
        Icon::Browser => "browser",
        Icon::Chat => "chat",
        Icon::Game => "game",
        Icon::Temp => "temp",
        Icon::Update => "update",
        Icon::CrashReport => "crash_report",
        Icon::Thumbnail => "thumbnail",
        Icon::Logs => "logs",
        Icon::Phone => "phone",
        Icon::Mail => "mail",
        Icon::Package => "package",
        Icon::Journal => "journal",
        Icon::Video => "video",
        Icon::Audio => "audio",
        Icon::Picture => "picture",
        Icon::Document => "document",
        Icon::VirtualMachine => "virtual_machine",
        Icon::File => "file",
        Icon::Duplicate => "duplicate",
        Icon::App => "app",
        Icon::Leftover => "leftover",
        Icon::Cloud => "cloud",
        Icon::Code => "code",
    }
}

pub fn file_icon(t: FileType) -> &'static str {
    match t {
        FileType::Video => "video",
        FileType::Audio => "audio",
        FileType::Picture => "picture",
        FileType::Document => "document",
        FileType::Archive => "archive",
        FileType::DiskImage => "disk_image",
        FileType::Installer => "installer",
        FileType::VirtualMachine => "virtual_machine",
        FileType::Folder => "folder",
        FileType::App => "app",
        FileType::Other => "file",
    }
}

/// 0 safe, 1 check first, 2 careful.
pub fn risk_level(r: RiskLevel) -> i32 {
    match r {
        RiskLevel::Safe | RiskLevel::Low => 0,
        RiskLevel::Moderate => 1,
        RiskLevel::High | RiskLevel::Danger => 2,
    }
}

pub fn risk_text(r: RiskLevel) -> String {
    match risk_level(r) {
        0 => tr!("Safe"),
        1 => tr!("Check first"),
        _ => tr!("Careful"),
    }
}

pub fn size_text(f: &Finding) -> String {
    if f.size_estimated && f.size == 0 { tr!("Size unknown") } else { format::bytes(f.size) }
}

/// The name to show: the engine's label, or the file name.
pub fn item_name(f: &Finding) -> String {
    match &f.label {
        Some(l) => i18n::render(l),
        None => f
            .path
            .file_name()
            .map_or_else(|| f.path.display().to_string(), |n| n.to_string_lossy().into_owned()),
    }
}

/// `path` with the home folder written as `~`.
pub fn shorten(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Context for building rows.
#[allow(missing_debug_implementations, reason = "holds a closure")]
pub struct Ctx<'a> {
    pub sel: &'a Selection,
    pub home: &'a Path,
    pub now: i64,
    pub thumb: &'a mut dyn FnMut(&Path) -> Option<Image>,
    pub with_dates: bool,
}

pub fn item(ctx: &mut Ctx<'_>, f: &Finding, previews: bool) -> ItemView {
    let detail = if f.label.is_some() {
        shorten(&f.path, ctx.home)
    } else {
        f.path.parent().map_or_else(String::new, |p| shorten(p, ctx.home))
    };
    let mut notes = Vec::new();
    if let Some(n) = &f.note {
        notes.push(i18n::render(n));
    }
    if let Action::None { reason } = &f.action {
        notes.push(i18n::render(reason));
    }
    if let Some(c) = &f.cloud
        && c.online_only
    {
        notes.push(tr!("Online only: takes no space here"));
    }
    let thumb = if previews && f.preview == PreviewKind::Image { (ctx.thumb)(&f.path) } else { None };
    let file_like = matches!(
        f.kind,
        FindingKind::File
            | FindingKind::Folder
            | FindingKind::FolderContents
            | FindingKind::AppLeftover
            | FindingKind::Backup
    );
    ItemView {
        id: f.id.as_str().into(),
        name: item_name(f).into(),
        detail: detail.into(),
        note: notes.join(" · ").into(),
        size: size_text(f).into(),
        date: if ctx.with_dates {
            f.last_used.map_or_else(String::new, |t| format::last_used(t, ctx.now))
        } else {
            String::new()
        }
        .into(),
        icon: file_icon(f.file_type).into(),
        ticked: ctx.sel.is_ticked(&f.id),
        tickable: ctx.sel.tickable(f),
        personal: f.personal,
        irreversible: f.action.needs_confirmation(),
        admin: f.action.needs_elevation(),
        online_only: matches!(f.action, Action::MakeOnlineOnly { .. }),
        kept: f.duplicate.as_ref().is_some_and(|d| d.keep),
        can_open: f.kind == FindingKind::File,
        can_reveal: file_like,
        has_thumb: thumb.is_some(),
        thumb: thumb.unwrap_or_default(),
        // Filled in where an app is suggested (Large files).
        app: SharedString::new(),
        app_label: SharedString::new(),
    }
}

/// A group's card. `items` is the group's own item model, kept between updates.
pub fn group(ctx: &mut Ctx<'_>, g: &Group, items: &Rc<VecModel<ItemView>>, previews: bool) -> GroupView {
    let expanded = ctx.sel.is_expanded(&g.id);
    let rows: Vec<ItemView> = if expanded {
        g.items.iter().take(ITEMS_SHOWN).map(|f| item(ctx, f, previews)).collect()
    } else {
        Vec::new()
    };
    sync(items, rows);
    let (title, why) = if g.id == ADDED_GROUP {
        (
            tr!("Added from the space map"),
            tr!("Files and folders you picked on the space map. They go to quarantine, so you can undo."),
        )
    } else {
        (i18n::render(&g.title), i18n::render(&g.why))
    };
    let count = g.items.len() as u64;
    GroupView {
        id: g.id.as_str().into(),
        icon: icon_name(g.icon).into(),
        title: title.into(),
        why: why.into(),
        notice: g.notice.as_ref().map_or_else(String::new, i18n::render).into(),
        size: format::bytes(g.reclaimable_bytes).into(),
        count: trn!("{n} item", "{n} items", count).into(),
        risk: risk_level(g.risk),
        risk_text: risk_text(g.risk).into(),
        tick: match ctx.sel.group_ticks(&g.id) {
            Ticks::None => 0,
            Ticks::Some => 1,
            Ticks::All => 2,
        },
        tickable: ctx.sel.group_tickable(&g.id),
        expanded,
        irreversible: g.items.iter().any(|f| f.action.needs_confirmation()),
        admin: !ctx.sel.elevated && g.items.iter().any(|f| f.action.needs_elevation()),
        online_only: g.section == Section::Cloud,
        items: ModelRc::from(Rc::clone(items)),
        more: if expanded && g.items.len() > ITEMS_SHOWN {
            tr!("Showing {} of {}", format::count(ITEMS_SHOWN as u64), format::count(count))
        } else {
            String::new()
        }
        .into(),
    }
}

/// Where a group is shown: Results, or a screen of its own.
pub fn on_results(g: &Group) -> bool {
    g.id == ADDED_GROUP || !matches!(g.section, Section::Duplicates | Section::Large | Section::Apps)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use spacebooster_core::find::model::{Msg, OsCommand};

    use super::*;

    #[test]
    fn rows_say_what_they_are() {
        let mut sel = Selection::new(false, Vec::new());
        let mut g = Group::new(
            "system.x",
            Section::System,
            Icon::Journal,
            Msg::new("linux-journal-title"),
            Msg::new("linux-journal-why"),
        );
        g.items.push(
            Finding::new(
                "system.x",
                PathBuf::from("/var/log/journal"),
                1_500_000_000,
                FindingKind::SystemCleanup,
                FileType::Other,
                RiskLevel::Moderate,
                Action::OsCommand {
                    command: OsCommand::new("journalctl", &["--vacuum-size=500M"]).elevated(),
                },
            )
            .note(Msg::new("cannot-undo")),
        );
        spacebooster_core::find::model::finish_group(&mut g);
        sel.add(g);
        sel.toggle_expanded("system.x");
        let mut none = |_: &Path| None;
        let mut ctx =
            Ctx { sel: &sel, home: Path::new("/home/a"), now: 0, thumb: &mut none, with_dates: false };
        let items = Rc::new(VecModel::default());
        let view = group(&mut ctx, &sel.groups()[0], &items, false);
        assert_eq!(view.size, "1.5 GB");
        assert_eq!(view.count, "1 item");
        assert_eq!(view.risk, 1);
        assert!(view.irreversible && view.admin && !view.tickable);
        assert_eq!(items.row_count(), 1);
        let row = items.row_data(0).unwrap_or_default();
        assert_eq!(row.name, "journal");
        assert_eq!(row.note, "This can't be undone");
        assert!(row.irreversible && row.admin && !row.tickable && !row.ticked);
    }

    #[test]
    fn sync_touches_only_changes() {
        let model = VecModel::from(vec![1, 2, 3]);
        sync(&model, vec![1, 5]);
        assert_eq!(model.iter().collect::<Vec<_>>(), [1, 5]);
        sync(&model, vec![1, 5, 7, 8]);
        assert_eq!(model.iter().collect::<Vec<_>>(), [1, 5, 7, 8]);
    }
}
