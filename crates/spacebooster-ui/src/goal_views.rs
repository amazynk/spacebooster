//! Goals as the screens show them: Home's areas with their
//! goal cards, and one goal's grouped rows, all from the groups the search found.

use std::{cmp::Ordering, path::Path};

use slint::{Model, ModelRc, SharedString, VecModel};
use spacebooster_core::find::{
    Area, Goal,
    goals::{self, GoalTotals},
    model::{Action, Finding, FindingKind, Group, Section, UsedSource},
};
use spacebooster_ui_markup::{
    AreaView, BadgeView, GoalCardView, GoalGroupView, GoalItemView, PartView, WinChip,
};

use crate::{
    format,
    i18n::{self, tr, trn},
    selection::{ADDED_GROUP, Selection, Ticks},
    views,
};

/// The filter's choices, in days; 0 is "any time".
pub const FILTER_DAYS: [u32; 5] = [30, 90, 180, 365, 0];

/// The filter's labels, in the order of [`FILTER_DAYS`].
pub fn filter_labels() -> Vec<String> {
    vec![tr!("1 month"), tr!("3 months"), tr!("6 months"), tr!("12 months"), tr!("View all")]
}

/// The filter choice for `days`: the same, or the nearest longer one.
pub fn filter_index(days: u32) -> usize {
    if days == 0 {
        return FILTER_DAYS.len() - 1;
    }
    FILTER_DAYS.iter().position(|d| *d >= days && *d != 0).unwrap_or(FILTER_DAYS.len() - 1)
}

/// "31 GB not used for 6 months", or empty for "any time".
pub fn stale_text(t: &GoalTotals) -> String {
    if t.unused_days == 0 {
        return String::new();
    }
    let period = filter_labels().get(filter_index(t.unused_days)).cloned().unwrap_or_default();
    tr!("{} not used for {}", format::bytes(t.stale_bytes), period)
}

fn fraction(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        return 0.0;
    }
    #[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation, reason = "a fraction for a bar")]
    let f = (part as f64 / whole as f64) as f32;
    f.clamp(0.0, 1.0)
}

/// What a mission card shows beyond its totals: safe picks not yet in the bag, what's in the
/// bag, and whether this run emptied it.
#[derive(Debug, Default)]
pub struct CardExtras {
    pub safe: u64,
    pub in_bag: u64,
    pub cleared: bool,
    /// For its (i): the highest risk among its groups, and whether any of it can't be undone
    /// or only goes online.
    pub risk: i32,
    pub irreversible: bool,
    pub online_only: bool,
}

fn bytes_or_empty(b: u64) -> SharedString {
    if b == 0 { SharedString::new() } else { format::bytes(b).into() }
}

fn card(goal: &Goal, t: &GoalTotals, measuring: bool, x: &CardExtras) -> GoalCardView {
    // Nothing yet: a skeleton. Some found, more to come: the numbers so far, "Still looking…".
    let loading = measuring && t.total_bytes == 0;
    let looking = measuring && t.total_bytes > 0;
    // Nothing that frees space (list-only items such as sound libraries count as nothing).
    let empty = t.total_bytes == 0 && !loading;
    GoalCardView {
        blurb: i18n::render(&goal.description()).into(),
        tone: views::area_tone(goal.area),
        safe: bytes_or_empty(x.safe),
        in_bag: bytes_or_empty(x.in_bag),
        cleared: empty && x.cleared,
        id: goal.id.into(),
        icon: views::icon_name(goal.icon).into(),
        title: i18n::render(&goal.title()).into(),
        total: if empty { String::new() } else { format::bytes(t.total_bytes) }.into(),
        stale: if empty {
            tr!("Nothing to clean")
        } else if t.unused_days == 0 {
            // No age filter (the Trash, caches): all of it counts, whatever its age.
            tr!("{} at any age", format::bytes(t.total_bytes))
        } else {
            stale_text(t)
        }
        .into(),
        // The share old enough to go: all of it when age doesn't matter.
        stale_fraction: if t.unused_days == 0 { 1.0 } else { fraction(t.stale_bytes, t.total_bytes) },
        empty,
        loading,
        looking,
        risk: x.risk,
        irreversible: x.irreversible,
        online_only: x.online_only,
    }
}

/// Home's areas, ranked, each with its goals' cards, plus the "Biggest wins" line.
///
/// `areas` are those found on this computer; `wanted` says whether a goal is switched on in
/// Settings; `measuring` whether its search is still running (the scan, or for large files and
/// duplicates the walk that runs on after it): a skeleton until something turns up, then the
/// numbers so far with "Still looking…".
pub fn areas(
    sel: &Selection,
    areas: &[Area],
    wanted: &dyn Fn(&Goal) -> bool,
    measuring: &dyn Fn(&Goal) -> bool,
    cleared: &dyn Fn(&Goal) -> bool,
    stars: &dyn Fn(Area) -> (i32, u64, f32),
    now: i64,
) -> (Vec<AreaView>, String, Vec<(WinChip, u64)>, u64) {
    let extras = |g: &Goal| {
        let safe = sel.recommended_in(g, now).iter().filter(|f| !sel.is_ticked(&f.id)).map(|f| f.size).sum();
        let in_bag = sel.ticked_in(g).iter().map(|f| f.size).sum();
        let owned: Vec<&Group> =
            sel.groups().iter().filter(|gr| gr.id != ADDED_GROUP && g.owns_group(gr)).collect();
        CardExtras {
            safe,
            in_bag,
            cleared: cleared(g),
            risk: owned.iter().map(|gr| views::risk_level(gr.risk)).max().unwrap_or(0),
            irreversible: owned.iter().any(|gr| gr.items.iter().any(|f| f.action.needs_confirmation())),
            online_only: !owned.is_empty() && owned.iter().all(|gr| gr.section == Section::Cloud),
        }
    };
    let groups: Vec<Group> = sel.groups().iter().filter(|g| g.id != ADDED_GROUP).cloned().collect();
    let mut totals = goals::all_totals(&groups, areas, None, now);
    totals.retain(|t| goals::goal(&t.goal).is_some_and(wanted));
    let views: Vec<AreaView> = goals::rank_areas(&totals)
        .into_iter()
        .map(|(area, stale)| {
            let cards: Vec<GoalCardView> = totals
                .iter()
                .filter(|t| t.area == area)
                .filter_map(|t| goals::goal(&t.goal).map(|g| card(g, t, measuring(g), &extras(g))))
                // A mission with nothing in it isn't shown, unless this run is what emptied it.
                .filter(|c| !c.empty || c.cleared)
                .collect();
            let safe: u64 = totals
                .iter()
                .filter(|t| t.area == area)
                .filter_map(|t| goals::goal(&t.goal))
                .map(|g| extras(g).safe)
                .sum();
            let total: u64 = totals.iter().filter(|t| t.area == area).map(|t| t.total_bytes).sum();
            // As in the prototype: what can go, else the total, else nothing.
            let detail = if stale > 0 {
                tr!("{} to free", format::bytes(stale))
            } else if total > 0 {
                format::bytes(total)
            } else if cards.is_empty() {
                // Its empty missions aren't shown, so say why there's nothing under it.
                tr!("Nothing to clean")
            } else {
                String::new()
            };
            let still = goals::goals_in(area).any(|g| wanted(g) && measuring(g));
            let view = AreaView {
                id: area.as_str().into(),
                title: i18n::render(&area.title()).into(),
                detail: detail.into(),
                cards: ModelRc::new(VecModel::from(cards)),
                icon: views::area_icon(area).into(),
                tone: views::area_tone(area),
                safe: bytes_or_empty(safe),
                stars: stars(area).0,
                safe_left: safe_left(stars(area)).into(),
                safe_done: stars(area).2,
            };
            (view, still)
        })
        // Once its searches are done, an area with nothing to show is left out rather than
        // listed as "Nothing to clean"; while they run, it stays for its skeleton cards.
        .filter(|(v, still)| *still || v.cards.row_count() > 0)
        .map(|(v, _)| v)
        .collect();
    let wins: Vec<String> = totals
        .iter()
        .filter(|t| t.stale_bytes > 0)
        .take(3)
        .filter_map(|t| {
            goals::goal(&t.goal)
                .map(|g| format!("{} {}", i18n::render(&g.title()), format::bytes(t.stale_bytes)))
        })
        .collect();
    let wins = if wins.is_empty() { String::new() } else { tr!("Biggest wins: {}", wins.join(" · ")) };
    let mut ranked: Vec<_> = totals.iter().filter(|t| t.stale_bytes > 0).collect();
    ranked.sort_by_key(|t| std::cmp::Reverse(t.stale_bytes));
    let chips: Vec<(WinChip, u64)> = ranked
        .into_iter()
        .take(3)
        .filter_map(|t| {
            goals::goal(&t.goal).map(|g| {
                let chip = WinChip {
                    id: g.id.into(),
                    icon: views::icon_name(g.icon).into(),
                    title: i18n::render(&g.title()).into(),
                    size: format::bytes(t.stale_bytes).into(),
                    share: 0.0,
                };
                (chip, t.stale_bytes)
            })
        })
        .collect();
    // Everything the goals could free, old or not: the bar's "can be freed" part.
    let freeable: u64 = totals.iter().map(|t| t.total_bytes).sum();
    (views, wins, chips, freeable)
}

/// "4 GB safe left" under an area's stars, "No safe picks left" once they're all taken.
fn safe_left((stars, left, _): (i32, u64, f32)) -> String {
    if left > 0 {
        tr!("{} safe left", format::bytes(left))
    } else if stars > 0 {
        tr!("No safe picks left")
    } else {
        String::new()
    }
}

fn badge(text: String, tone: i32) -> BadgeView {
    BadgeView { text: text.into(), tone }
}

/// A row's second line: why it's left alone, else what to know about it, else where it is.
pub fn detail(f: &Finding, home: &Path) -> String {
    if let Action::None { reason } = &f.action {
        i18n::render(reason)
    } else if let Some(note) = &f.note {
        i18n::render(note)
    } else if f.label.is_some() {
        views::shorten(&f.path, home)
    } else {
        f.path.parent().map_or_else(String::new, |p| views::shorten(p, home))
    }
}

/// An app to open a finding in, and its button's words (from [`crate::family`]).
pub type AppFor<'a> = &'a dyn Fn(&Finding) -> Option<(String, String)>;

fn item(
    sel: &Selection,
    f: &Finding,
    home: &Path,
    expanded: bool,
    now: i64,
    app: AppFor<'_>,
) -> GoalItemView {
    let (app, app_label) = app(f).unwrap_or_default();
    let detail = detail(f, home);
    // Just the date: the group's column says what it is.
    let last_used = match (f.used_source, f.last_used) {
        (Some(_), Some(t)) => format::date(t),
        _ => String::new(),
    };
    // Apps go through the system's uninstaller, not a clean here, so no tag for them. Review
    // says it properly; here it's a quiet tag.
    let permanent = f.action.frees_space() && !f.action.is_undoable() && !is_app(f);
    let mut badges = Vec::new();
    if permanent {
        badges.push(badge(tr!("Permanent"), 0));
    }
    if f.personal {
        badges.push(badge(tr!("Personal"), 4));
    }
    if f.action.needs_elevation() {
        badges.push(badge(tr!("Needs administrator"), 1));
    }
    let parts: Vec<PartView> = f
        .extra_paths
        .iter()
        .map(|p| PartView { name: views::shorten(p, home).into(), size: "".into(), how: "".into() })
        .collect();
    GoalItemView {
        id: f.id.as_str().into(),
        icon: views::file_icon(f.file_type).into(),
        name: views::item_name(f).into(),
        detail: detail.into(),
        size: views::size_text(f).into(),
        ago: if last_used.is_empty() {
            SharedString::new()
        } else {
            f.last_used.map_or_else(String::new, |t| format::ago(t, now)).into()
        },
        last_used: last_used.into(),
        badges: ModelRc::new(VecModel::from(badges)),
        parts: ModelRc::new(VecModel::from(parts)),
        ticked: sel.is_ticked(&f.id),
        locked: !sel.tickable(f),
        permanent,
        expanded,
        // Apps go to Review with a button, and their uninstaller removes them from there. One
        // with no uninstaller gets no button: its detail says why.
        action: match (sel.reviewable(f) && is_app(f), sel.is_ticked(&f.id)) {
            (false, _) => String::new(),
            (true, false) => tr!("Add to bag"),
            (true, true) => tr!("In your bag"),
        }
        .into(),
        action_label: match (sel.reviewable(f) && is_app(f), sel.is_ticked(&f.id)) {
            (false, _) => String::new(),
            (true, false) => tr!("Add {} to your bag", views::item_name(f)),
            (true, true) => tr!("Take {} out of your bag", views::item_name(f)),
        }
        .into(),
        can_act: matches!(f.action, Action::OpenUninstaller { .. }),
        app: app.into(),
        app_label: app_label.into(),
    }
}

/// An app, which gets an Uninstall button instead of a tick: the uninstaller's own, or one
/// that can't be removed from here.
pub fn is_app(f: &Finding) -> bool {
    matches!(f.action, Action::OpenUninstaller { .. })
        || (f.kind == FindingKind::App && !matches!(f.action, Action::Quarantine { .. }))
}

/// The date column's title: what the group's dates are, or "Last used" when they're mixed.
fn when_label(g: &Group) -> String {
    let mut sources = g.items.iter().filter(|f| f.last_used.is_some()).filter_map(|f| f.used_source);
    let first = sources.next();
    let label = |s: UsedSource| match s {
        UsedSource::Opened | UsedSource::Launched => tr!("Last opened"),
        UsedSource::Changed => tr!("Last changed"),
        UsedSource::Used => tr!("Last used"),
        UsedSource::BackedUp => tr!("Backed up"),
        UsedSource::Git => tr!("Last git activity"),
        UsedSource::Played => tr!("Last played"),
    };
    match first {
        Some(s) if sources.all(|o| o == s) => label(s),
        _ => tr!("Last used"),
    }
}

/// What a goal's tables are sorted by: as found, the date column, or size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortKey {
    #[default]
    Found,
    When,
    Size,
}

impl SortKey {
    /// The header's number in the markup: 0 as found, 1 the date, 2 size.
    pub fn from_index(i: i32) -> Self {
        match i {
            1 => Self::When,
            2 => Self::Size,
            _ => Self::Found,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::Found => 0,
            Self::When => 1,
            Self::Size => 2,
        }
    }
}

/// How a goal's tables are sorted. Unflipped is oldest first, or biggest first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub flipped: bool,
}

impl Sort {
    /// A click on `key`'s header: sort by it, or turn it round if it's sorted by it already.
    #[must_use]
    pub fn click(self, key: SortKey) -> Self {
        Self { key, flipped: self.key == key && !self.flipped }
    }

    /// `items` in this order. Items without a date go last either way.
    pub fn apply(self, items: &[Finding]) -> Vec<&Finding> {
        let mut v: Vec<&Finding> = items.iter().collect();
        if self.key != SortKey::Found {
            v.sort_by(|a, b| self.cmp(a, b));
        }
        v
    }

    /// How `a` and `b` go in this order (as found: level).
    pub fn cmp(self, a: &Finding, b: &Finding) -> Ordering {
        let turn = |o: Ordering| if self.flipped { o.reverse() } else { o };
        match self.key {
            SortKey::Found => Ordering::Equal,
            SortKey::When => match (dated(a), dated(b)) {
                (Some(x), Some(y)) => turn(x.cmp(&y)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            },
            SortKey::Size => turn(b.size.cmp(&a.size)),
        }
    }
}

/// The date the row shows, if any.
fn dated(f: &Finding) -> Option<i64> {
    f.used_source.and(f.last_used)
}

/// A goal's groups as the goal screen lists them: the rows not used for `unused_days` (0: all
/// of them), and whatever is ticked whatever the filter says. Groups with nothing to show are
/// left out.
#[expect(clippy::too_many_arguments, reason = "what the goal screen shows, each its own setting")]
pub fn groups(
    sel: &Selection,
    goal: &Goal,
    home: &Path,
    expanded: &dyn Fn(&str) -> bool,
    sort: Sort,
    unused_days: u32,
    now: i64,
    app: AppFor<'_>,
) -> Vec<GoalGroupView> {
    sel.groups()
        .iter()
        .filter(|g| goal.owns_group(g) && g.id != ADDED_GROUP)
        .filter_map(|g| {
            let shown: Vec<&Finding> =
                sort.apply(&g.items).into_iter().filter(|f| is_shown(sel, f, unused_days, now)).collect();
            if shown.is_empty() {
                return None;
            }
            // The tick-all is about the rows on show.
            let ticks = ticks_of(sel, shown.iter().copied());
            let count = shown.len() as u64;
            let items: Vec<GoalItemView> = shown
                .into_iter()
                .take(views::ITEMS_SHOWN)
                .map(|f| item(sel, f, home, expanded(&f.id), now, app))
                .collect();
            Some(GoalGroupView {
                id: g.id.as_str().into(),
                title: i18n::render(&g.title).into(),
                detail: trn!("{n} item", "{n} items", count).into(),
                size: format::bytes(g.reclaimable_bytes).into(),
                ticked: ticks == Ticks::All,
                mixed: ticks == Ticks::Some,
                tickable: g.items.iter().any(|f| sel.tickable(f) && !is_app(f)),
                when_label: when_label(g).into(),
                actions: g.items.iter().any(is_app),
                items: ModelRc::new(VecModel::from(items)),
            })
        })
        .collect()
}

/// How many rows Home's biggest-first list shows at most (the rest: "Showing … of …").
pub const ALL_SHOWN: usize = 200;

/// Home's biggest-first view: every item of `goals` (the missions on the board) in one table,
/// sorted by `sort` (biggest first unless the date is picked), each row naming its mission.
/// Rows not used for `unused_days` (0: all of them), and whatever is ticked. Also how many
/// there are in all, for "Showing … of …".
#[expect(clippy::too_many_arguments, reason = "what the list shows, each its own setting")]
pub fn everything(
    sel: &Selection,
    goals: &[&'static Goal],
    home: &Path,
    expanded: &dyn Fn(&str) -> bool,
    sort: Sort,
    unused_days: u32,
    now: i64,
    app: AppFor<'_>,
) -> (GoalGroupView, usize) {
    let mut rows: Vec<(&'static Goal, &Finding)> = Vec::new();
    let mut total = 0;
    let mut stale = 0;
    for g in sel.groups().iter().filter(|g| g.id != ADDED_GROUP) {
        let Some(goal) = goals.iter().copied().find(|goal| goal.owns_group(g)) else { continue };
        for f in &g.items {
            if f.action.frees_space() {
                total += f.size;
                if f.unused_for(goal.default_unused_days, now) {
                    stale += f.size;
                }
            }
            if is_shown(sel, f, unused_days, now) {
                rows.push((goal, f));
            }
        }
    }
    // As found is biggest first here: there's no order of finding across missions.
    let sort =
        if sort.key == SortKey::Found { Sort { key: SortKey::Size, flipped: sort.flipped } } else { sort };
    rows.sort_by(|(_, a), (_, b)| sort.cmp(a, b));
    let count = rows.len();
    let ticks = ticks_of(sel, rows.iter().map(|(_, f)| *f));
    let items: Vec<GoalItemView> = rows
        .iter()
        .take(ALL_SHOWN)
        .map(|(goal, f)| {
            let mut v = item(sel, f, home, expanded(&f.id), now, app);
            let mission = i18n::render(&goal.title());
            v.detail = if v.detail.is_empty() {
                mission.into()
            } else {
                format!("{mission} · {}", v.detail).into()
            };
            v
        })
        .collect();
    let detail = if stale > 0 {
        tr!("{} · {} to free", trn!("{n} item", "{n} items", count as u64), format::bytes(stale))
    } else {
        trn!("{n} item", "{n} items", count as u64)
    };
    let view = GoalGroupView {
        id: "home.all".into(),
        title: tr!("Everything").into(),
        detail: detail.into(),
        size: format::bytes(total).into(),
        ticked: ticks == Ticks::All,
        mixed: ticks == Ticks::Some,
        tickable: rows.iter().any(|(_, f)| sel.tickable(f) && !is_app(f)),
        when_label: tr!("Last used").into(),
        actions: rows.iter().any(|(_, f)| is_app(f)),
        items: ModelRc::new(VecModel::from(items)),
    };
    (view, count)
}

/// The ids Home's biggest-first tick-all ticks: the tickable rows on show.
pub fn everything_tickable(
    sel: &Selection,
    goals: &[&'static Goal],
    unused_days: u32,
    now: i64,
) -> Vec<String> {
    sel.groups()
        .iter()
        .filter(|g| g.id != ADDED_GROUP && goals.iter().any(|goal| goal.owns_group(g)))
        .flat_map(|g| &g.items)
        .filter(|f| sel.tickable(f) && !is_app(f) && is_shown(sel, f, unused_days, now))
        .map(|f| f.id.clone())
        .collect()
}

/// A row the goal screen shows: past the filter's age, or ticked.
fn is_shown(sel: &Selection, f: &Finding, unused_days: u32, now: i64) -> bool {
    f.unused_for(unused_days, now) || sel.is_ticked(&f.id)
}

/// How many of `items` that can be ticked are.
fn ticks_of<'a>(sel: &Selection, items: impl Iterator<Item = &'a Finding>) -> Ticks {
    let (mut n, mut on) = (0, 0);
    for f in items.filter(|f| sel.tickable(f)) {
        n += 1;
        on += usize::from(sel.is_ticked(&f.id));
    }
    match on {
        0 => Ticks::None,
        x if x == n => Ticks::All,
        _ => Ticks::Some,
    }
}

/// The ids a group's tick-all ticks on the goal screen: its tickable rows on show.
pub fn shown_tickable(sel: &Selection, group: &str, unused_days: u32, now: i64) -> Vec<String> {
    sel.group(group).map_or_else(Vec::new, |g| {
        g.items
            .iter()
            .filter(|f| sel.tickable(f) && is_shown(sel, f, unused_days, now))
            .map(|f| f.id.clone())
            .collect()
    })
}

/// How many of `goal`'s items the filter hides.
pub fn hidden(sel: &Selection, goal: &Goal, unused_days: u32, now: i64) -> u64 {
    sel.groups()
        .iter()
        .filter(|g| goal.owns_group(g) && g.id != ADDED_GROUP)
        .flat_map(|g| &g.items)
        .filter(|f| !is_shown(sel, f, unused_days, now))
        .count() as u64
}

/// What can't be undone among `ticked`.
pub fn permanent<'a>(ticked: &[&'a Finding]) -> Vec<&'a Finding> {
    ticked.iter().copied().filter(|f| f.action.frees_space() && !f.action.is_undoable()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn biggest_first_lists_every_mission_in_one_table() {
        use spacebooster_core::find::model::{FileType, Icon, Msg, RiskLevel};
        let group = |id: &str, section: Section, sizes: &[u64]| {
            let mut g = Group::new(id, section, Icon::Code, Msg::new("t"), Msg::new("w"));
            for (n, size) in sizes.iter().enumerate() {
                g.items.push(Finding::new(
                    id,
                    std::path::PathBuf::from(format!("/h/{id}/{n}")),
                    *size,
                    FindingKind::File,
                    FileType::Other,
                    RiskLevel::Safe,
                    Action::quarantine(),
                ));
            }
            g
        };
        let mut sel = Selection::new(false, Vec::new());
        sel.add(group("large", Section::Large, &[5_000, 1_000]));
        sel.add(group("caches.x", Section::Caches, &[3_000]));
        let goals: Vec<&'static Goal> = sel.groups().iter().filter_map(goals::goal_of).collect::<Vec<_>>();
        let none = |_: &Finding| None;
        let (view, count) =
            everything(&sel, &goals, Path::new("/h"), &|_| false, Sort::default(), 0, 0, &none);
        assert_eq!(count, 3);
        let sizes: Vec<String> = view.items.iter().map(|i| i.size.to_string()).collect();
        assert_eq!(
            sizes,
            [format::bytes(5_000), format::bytes(3_000), format::bytes(1_000)],
            "biggest first"
        );
        // Each row says which mission it's from.
        let large = i18n::render(&goals::goal("large").unwrap().title());
        assert!(view.items.iter().next().unwrap().detail.starts_with(large.as_str()));
        assert_eq!(view.size.as_str(), format::bytes(9_000));
        // The tick-all covers every row on show.
        let ids = everything_tickable(&sel, &goals, 0, 0);
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn a_card_still_looking_shows_what_it_has_so_far() {
        let goal = goals::goal("large").unwrap();
        let mut t = GoalTotals {
            goal: goal.id.to_string(),
            area: goal.area,
            total_bytes: 0,
            stale_bytes: 0,
            preticked_bytes: 0,
            unused_days: goal.default_unused_days,
            groups: 0,
            findings: 0,
        };
        let x = CardExtras::default();
        // Nothing yet: a skeleton.
        let c = card(goal, &t, true, &x);
        assert!(c.loading && !c.looking && !c.empty);
        // Some found, more to come: the size so far, and "Still looking…".
        t.total_bytes = 5_000_000_000;
        let c = card(goal, &t, true, &x);
        assert!(!c.loading && c.looking && !c.total.is_empty());
        // Done.
        let c = card(goal, &t, false, &x);
        assert!(!c.loading && !c.looking);
    }

    #[test]
    fn filter_index_picks_the_same_or_the_next_longer_choice() {
        assert_eq!(filter_index(0), 4);
        assert_eq!(filter_index(30), 0);
        assert_eq!(filter_index(90), 1);
        assert_eq!(filter_index(100), 2);
        assert_eq!(filter_index(180), 2);
        assert_eq!(filter_index(400), 4);
        assert_eq!(filter_labels().len(), FILTER_DAYS.len());
    }

    fn dated(name: &str, size: u64, used: Option<i64>) -> Finding {
        use spacebooster_core::find::model::{FileType, RiskLevel};
        let mut f = Finding::new(
            "g",
            std::path::PathBuf::from(name),
            size,
            FindingKind::File,
            FileType::Other,
            RiskLevel::Safe,
            Action::quarantine(),
        );
        f.last_used = used;
        f.used_source = used.map(|_| UsedSource::Used);
        f
    }

    fn names(sort: Sort, items: &[Finding]) -> Vec<String> {
        sort.apply(items).iter().map(|f| f.path.display().to_string()).collect()
    }

    #[test]
    fn sorting_by_date_or_size_and_turning_it_round() {
        let items = [dated("a", 20, Some(300)), dated("b", 50, None), dated("c", 10, Some(100))];
        let found = Sort::default();
        assert_eq!(names(found, &items), ["a", "b", "c"]);
        let when = found.click(SortKey::When);
        assert_eq!(names(when, &items), ["c", "a", "b"]);
        let back = when.click(SortKey::When);
        assert!(back.flipped);
        // Undated rows stay last whichever way round.
        assert_eq!(names(back, &items), ["a", "c", "b"]);
        let size = back.click(SortKey::Size);
        assert!(!size.flipped);
        assert_eq!(names(size, &items), ["b", "a", "c"]);
        assert_eq!(names(size.click(SortKey::Size), &items), ["c", "a", "b"]);
        assert_eq!(SortKey::from_index(SortKey::Size.index()), SortKey::Size);
    }

    #[test]
    fn fractions_stay_in_range() {
        assert!((fraction(1, 0)).abs() < f32::EPSILON);
        assert!((fraction(5, 10) - 0.5).abs() < 1e-6);
        assert!((fraction(20, 10) - 1.0).abs() < f32::EPSILON);
    }
}
