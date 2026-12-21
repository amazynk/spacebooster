//! Review: everything ticked, by what happens to it. Things that can be put back, things that
//! can't be undone (each needs the user's own tick before Clean takes it), and apps, which
//! their uninstaller removes.

use std::{collections::HashSet, hash::BuildHasher, path::Path};

use slint::{ModelRc, SharedString, VecModel};
use spacebooster_core::find::{
    goals,
    model::{Action, Finding},
};
use spacebooster_ui_markup::{BadgeView, ReviewGroupView, ReviewItemView, ReviewSectionView};

use crate::{
    format, goal_views,
    i18n::{self, tr, trn},
    selection::Selection,
    views,
};

/// What happens to an item in Review.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// Quarantine, the Trash, or back online: it can be put back.
    Undoable,
    /// Removed for good.
    Permanent,
    /// Its own uninstaller removes it.
    Uninstaller,
}

impl Fate {
    pub fn of(f: &Finding) -> Self {
        if goal_views::is_app(f) {
            Self::Uninstaller
        } else if f.action.frees_space() && !f.action.is_undoable() {
            Self::Permanent
        } else {
            Self::Undoable
        }
    }

    fn index(self) -> i32 {
        match self {
            Self::Undoable => 0,
            Self::Permanent => 1,
            Self::Uninstaller => 2,
        }
    }
}

/// How Review orders its lines and rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    /// The most space first.
    #[default]
    Biggest,
    /// By name, A to Z.
    Name,
    /// Unused the longest first; never-seen last.
    Oldest,
}

impl Sort {
    pub fn from_index(i: i32) -> Self {
        match i {
            1 => Self::Name,
            2 => Self::Oldest,
            _ => Self::Biggest,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::Biggest => 0,
            Self::Name => 1,
            Self::Oldest => 2,
        }
    }
}

/// What Review shows: its order, and the words typed in its search (empty shows everything).
#[derive(Clone, Debug, Default)]
pub struct View {
    pub sort: Sort,
    pub query: String,
}

impl View {
    pub fn searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// Every word typed is in the item's name, its place, or its line's title.
    fn shows(&self, f: &Finding, line_title: &str) -> bool {
        let q = self.query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        let hay =
            format!("{} {} {}", views::item_name(f), f.path.to_string_lossy(), line_title).to_lowercase();
        q.split_whitespace().all(|w| hay.contains(w))
    }
}

/// A group's line in Review: its key, the goal its title opens, and the title.
fn line(group: &spacebooster_core::find::model::Group) -> (String, SharedString, String) {
    match goals::goal_of(group) {
        Some(g) => (
            g.id.to_string(),
            SharedString::from(g.id),
            tr!("{} › {}", i18n::render(&g.area.title()), i18n::render(&g.title())),
        ),
        None => (group.id.clone(), SharedString::new(), i18n::render(&group.title)),
    }
}

/// What Clean takes now: everything that can be put back, and the permanent items the user
/// ticked (`ok`). Apps stay for their uninstaller.
pub fn to_clean<'a, S: BuildHasher>(sel: &'a Selection, ok: &HashSet<String, S>) -> Vec<&'a Finding> {
    sel.to_clean()
        .into_iter()
        .filter(|f| match Fate::of(f) {
            Fate::Undoable => true,
            Fate::Permanent => ok.contains(&f.id),
            Fate::Uninstaller => false,
        })
        .collect()
}

/// The ticked items in a section (`kind`, as [`ReviewSectionView::kind`]) or, with `key`, in
/// one of its goal lines ([`ReviewGroupView::key`]); while searching, only those that match.
pub fn ids(sel: &Selection, kind: i32, key: Option<&str>, view: &View) -> Vec<String> {
    sel.groups()
        .iter()
        .flat_map(|group| {
            let (line, _, title) = line(group);
            group.items.iter().map(move |f| (f, line.clone(), title.clone()))
        })
        .filter(|(f, line, title)| {
            sel.is_ticked(&f.id)
                && Fate::of(f).index() == kind
                && key.is_none_or(|k| k == format!("{kind}:{line}"))
                && view.shows(f, title)
        })
        .map(|(f, ..)| f.id.clone())
        .collect()
}

/// The figures and lines Review shows.
#[derive(Debug, Default)]
pub struct Figures {
    pub count: u64,
    pub bytes: u64,
    /// What Clean takes now, and how many items that is.
    pub now_bytes: u64,
    pub now_items: u64,
    /// Permanent items not ticked yet.
    pub waiting: u64,
    /// Everything Clean takes is "keep online only".
    pub only_online: bool,
}

pub fn figures<S: BuildHasher>(sel: &Selection, ok: &HashSet<String, S>) -> Figures {
    let all = sel.ticked();
    let now = to_clean(sel, ok);
    Figures {
        count: all.len() as u64,
        bytes: all.iter().map(|f| f.size).sum(),
        now_bytes: now.iter().map(|f| f.size).sum(),
        now_items: now.len() as u64,
        waiting: all.iter().filter(|f| Fate::of(f) == Fate::Permanent && !ok.contains(&f.id)).count() as u64,
        only_online: !now.is_empty() && now.iter().all(|f| matches!(f.action, Action::MakeOnlineOnly { .. })),
    }
}

/// Review's sections, each with a line per goal its items come from.
pub fn sections<S: BuildHasher>(
    sel: &Selection,
    ok: &HashSet<String, S>,
    folded: &HashSet<String, S>,
    home: &Path,
    ttl_days: u32,
    view: &View,
) -> Vec<ReviewSectionView> {
    let ticked = sel.ticked();
    [Fate::Undoable, Fate::Permanent, Fate::Uninstaller]
        .into_iter()
        .filter_map(|fate| {
            let items: Vec<&Finding> = ticked.iter().copied().filter(|f| Fate::of(f) == fate).collect();
            if items.is_empty() {
                return None;
            }
            let (title, note) = match fate {
                Fate::Undoable => (
                    tr!("Comes back if you want it"),
                    trn!(
                        "These wait in the Safety net for {n} day, and Restore puts them back.",
                        "These wait in the Safety net for {n} days, and Restore puts them back.",
                        u64::from(ttl_days)
                    ),
                ),
                Fate::Permanent => (
                    tr!("Gone for good"),
                    tr!("These skip the Safety net and can't be undone. Tick each one you're sure about; the rest stay in your bag."),
                ),
                Fate::Uninstaller => (
                    tr!("Opens the app's uninstaller"),
                    tr!("Each app removes itself properly, settings and all. Start them one at a time; Clean doesn't touch them."),
                ),
            };
            let groups = by_goal(sel, &items, ok, folded, fate, home, view);
            // Searching: a section with nothing that matches stays out of the way.
            if groups.is_empty() {
                return None;
            }
            Some(ReviewSectionView {
                kind: fate.index(),
                title: tr!("{} · {}", title, format::count(items.len() as u64)).into(),
                note: note.into(),
                size: format::bytes(items.iter().map(|f| f.size).sum()).into(),
                groups: ModelRc::new(VecModel::from(groups)),
            })
        })
        .collect()
}

/// `items` under a line per goal, in `view`'s order; while searching, only the rows that match,
/// and only the lines that have any.
fn by_goal<S: BuildHasher>(
    sel: &Selection,
    items: &[&Finding],
    ok: &HashSet<String, S>,
    folded: &HashSet<String, S>,
    fate: Fate,
    home: &Path,
    view: &View,
) -> Vec<ReviewGroupView> {
    struct Line<'a> {
        key: String,
        view: ReviewGroupView,
        rows: Vec<&'a Finding>,
        total: usize,
    }
    let wanted: HashSet<&str> = items.iter().map(|f| f.id.as_str()).collect();
    let mut out: Vec<Line> = Vec::new();
    for group in sel.groups() {
        let mine: Vec<&Finding> = group.items.iter().filter(|f| wanted.contains(f.id.as_str())).collect();
        if mine.is_empty() {
            continue;
        }
        let (key, goal, title) = line(group);
        let at = out.iter().position(|l| l.key == key).unwrap_or_else(|| {
            // A goal can have rows in more than one section: each folds on its own.
            let fold = format!("{}:{key}", fate.index());
            out.push(Line {
                view: ReviewGroupView {
                    expanded: !folded.contains(&fold),
                    key: fold.into(),
                    goal,
                    title: title.clone().into(),
                    ..ReviewGroupView::default()
                },
                key,
                rows: Vec::new(),
                total: 0,
            });
            out.len() - 1
        });
        out[at].total += mine.len();
        out[at].rows.extend(mine.into_iter().filter(|f| view.shows(f, &title)));
    }
    out.retain(|l| !l.rows.is_empty());
    let bytes = |l: &Line| l.rows.iter().map(|f| f.size).sum::<u64>();
    // Never-used-yet sorts after everything with a date.
    let age = |f: &Finding| f.last_used.unwrap_or(i64::MAX);
    for l in &mut out {
        match view.sort {
            Sort::Biggest => l.rows.sort_by_key(|f| std::cmp::Reverse(f.size)),
            Sort::Name => l.rows.sort_by_cached_key(|f| views::item_name(f).to_lowercase()),
            Sort::Oldest => l.rows.sort_by_key(|f| (age(f), std::cmp::Reverse(f.size))),
        }
    }
    match view.sort {
        Sort::Biggest => out.sort_by_key(|l| std::cmp::Reverse(bytes(l))),
        Sort::Name => out.sort_by_cached_key(|l| l.view.title.to_lowercase()),
        Sort::Oldest => out.sort_by_key(|l| l.rows.iter().map(|f| age(f)).min().unwrap_or(i64::MAX)),
    }
    out.into_iter()
        .map(|l| {
            let size = bytes(&l);
            let Line { mut view, rows, total, .. } = l;
            view.count = if rows.len() < total {
                tr!("{} of {}", format::count(rows.len() as u64), format::count(total as u64))
            } else {
                format::count(total as u64)
            }
            .into();
            view.size = format::bytes(size).into();
            view.items =
                ModelRc::new(VecModel::from(rows.into_iter().map(|f| item(f, ok, home)).collect::<Vec<_>>()));
            view
        })
        .collect()
}

/// How many ticked items `view` shows, and how many there are.
pub fn shown(sel: &Selection, view: &View) -> (u64, u64) {
    let mut shown = 0;
    let mut total = 0;
    for group in sel.groups() {
        let (_, _, title) = line(group);
        for f in group.items.iter().filter(|f| sel.is_ticked(&f.id)) {
            total += 1;
            if view.shows(f, &title) {
                shown += 1;
            }
        }
    }
    (shown, total)
}

fn item<S: BuildHasher>(f: &Finding, ok: &HashSet<String, S>, home: &Path) -> ReviewItemView {
    let mut badges = Vec::new();
    if f.personal {
        badges.push(BadgeView { text: tr!("Personal").into(), tone: 4 });
    }
    if f.action.needs_elevation() {
        badges.push(BadgeView { text: tr!("Needs administrator").into(), tone: 1 });
    }
    let app = Fate::of(f) == Fate::Uninstaller;
    let name = views::item_name(f);
    let can_uninstall = matches!(f.action, Action::OpenUninstaller { .. });
    ReviewItemView {
        id: f.id.as_str().into(),
        detail: goal_views::detail(f, home).into(),
        size: views::size_text(f).into(),
        ok: ok.contains(&f.id),
        action: if app && can_uninstall { tr!("Uninstall…") } else { String::new() }.into(),
        action_label: if app && can_uninstall { tr!("Uninstall {}", name) } else { String::new() }.into(),
        badges: ModelRc::new(VecModel::from(badges)),
        name: name.into(),
    }
}
