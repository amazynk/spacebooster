//! What was found and what is ticked: the app's view model, free of Slint so it can be tested.
//!
//! The rules:
//! - Nothing starts ticked. What's ticked is what's in Review, the one place that cleans.
//! - "Select recommended" ticks the engine's recommended items past their goal's age, and never
//!   personal files, duplicates or anything the user can't undo.
//! - Kept copies, info-only items and actions that need administrator rights while not elevated
//!   can't be ticked at all. Apps go to Review with their own button, and are removed by their
//!   uninstaller from there, not by Clean.
//! - Totals always come from what Clean would act on, so it never promises more than it does.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use spacebooster_core::find::{
    Goal,
    engine::sort_groups,
    goals,
    model::{Action, Finding, FindingKind, Group, Msg, RiskLevel, Section, file_type_of, finish_group},
};

/// How many items of a group are ticked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ticks {
    None,
    Some,
    All,
}

pub use spacebooster_core::find::duplicates::Keep;
use spacebooster_core::find::duplicates::{apply_keep, mark_kept};

/// Id of the group holding what the user added from the space map.
pub const ADDED_GROUP: &str = "app.added";

/// What the ticked items add up to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Totals {
    pub items: u64,
    pub bytes: u64,
    /// Ticked items that can't be undone (emptying the Trash, OS cleanups).
    pub irreversible: Vec<String>,
    /// Ticked items that need administrator rights.
    pub admin: Vec<String>,
    /// Every ticked item is a "keep online only".
    pub only_online: bool,
}

#[derive(Debug, Default)]
pub struct Selection {
    groups: Vec<Group>,
    ticked: HashSet<String>,
    expanded: HashSet<String>,
    /// Paths cleaned since the search began: a group the search sends again (as it grows)
    /// leaves them out, so nothing cleaned mid-scan comes back.
    gone: Vec<PathBuf>,
    /// The engine runs with administrator rights.
    pub elevated: bool,
    /// Pictures, Documents, Videos, Music: for the "keep the copy in a personal folder" rule.
    pub personal_dirs: Vec<PathBuf>,
    keep: Option<Keep>,
}

impl Selection {
    pub fn new(elevated: bool, personal_dirs: Vec<PathBuf>) -> Self {
        Self { elevated, personal_dirs, ..Self::default() }
    }

    /// Forget everything found (a new search).
    pub fn clear(&mut self) {
        self.groups.clear();
        self.ticked.clear();
        self.expanded.clear();
        self.gone.clear();
    }

    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    pub fn group(&self, id: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == id)
    }

    pub fn finding(&self, id: &str) -> Option<&Finding> {
        self.groups.iter().flat_map(|g| &g.items).find(|f| f.id == id)
    }

    /// A group arrived from the engine: keep groups in order. Nothing in it is ticked. One
    /// sent again replaces the last copy, less anything cleaned since the search began.
    pub fn add(&mut self, mut group: Group) {
        let mut emptied = false;
        if !self.gone.is_empty() {
            let before = group.items.len();
            group.items.retain(|f| !self.gone.iter().any(|p| f.path.starts_with(p)));
            if group.items.len() < before {
                if group.section == Section::Duplicates {
                    drop_lone_copies(&mut group);
                }
                finish_group(&mut group);
                emptied = group.items.is_empty();
            }
        }
        self.groups.retain(|g| g.id != group.id);
        if emptied {
            return;
        }
        if group.section == Section::Duplicates
            && let Some(rule) = self.keep
        {
            apply_keep(&mut group, rule, &self.personal_dirs);
        }
        self.groups.push(group);
        // The app's own group stays last.
        let added = self.take_added();
        sort_groups(&mut self.groups);
        self.groups.extend(added);
    }

    fn take_added(&mut self) -> Option<Group> {
        let at = self.groups.iter().position(|g| g.id == ADDED_GROUP)?;
        Some(self.groups.remove(at))
    }

    /// Whether the user can tick `f` at all.
    pub fn tickable(&self, f: &Finding) -> bool {
        f.action.frees_space()
            && !matches!(f.action, Action::OpenUninstaller { .. })
            && (self.elevated || !f.action.needs_elevation())
    }

    /// Whether `f` can go to Review: tickable, or an app its uninstaller removes.
    pub fn reviewable(&self, f: &Finding) -> bool {
        self.tickable(f) || matches!(f.action, Action::OpenUninstaller { .. })
    }

    pub fn is_ticked(&self, id: &str) -> bool {
        self.ticked.contains(id)
    }

    /// Take `id` out of Review.
    pub fn untick(&mut self, id: &str) {
        self.ticked.remove(id);
    }

    /// Put `ids` in Review (those that can go there).
    pub fn tick_all<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) {
        let ok: Vec<String> = ids
            .into_iter()
            .filter(|id| self.finding(id).is_some_and(|f| self.reviewable(f)))
            .map(str::to_string)
            .collect();
        self.ticked.extend(ok);
    }

    /// Empty Review.
    pub fn clear_ticks(&mut self) {
        self.ticked.clear();
    }

    /// Take everything of `goal` out of Review.
    pub fn clear_in(&mut self, goal: &Goal) {
        let ids: Vec<String> = self.ticked_in(goal).iter().map(|f| f.id.clone()).collect();
        for id in ids {
            self.ticked.remove(&id);
        }
    }

    pub fn toggle_item(&mut self, id: &str) {
        let Some(f) = self.finding(id) else { return };
        if !self.reviewable(f) {
            return;
        }
        if !self.ticked.remove(id) {
            self.ticked.insert(id.to_string());
        }
    }

    /// Tick every tickable item of the group, or untick them all when all are ticked.
    pub fn toggle_group(&mut self, id: &str) {
        let Some(g) = self.group(id) else { return };
        let ids: Vec<String> = g.items.iter().filter(|f| self.tickable(f)).map(|f| f.id.clone()).collect();
        if self.group_ticks(id) == Ticks::All {
            for i in &ids {
                self.ticked.remove(i);
            }
        } else {
            self.ticked.extend(ids);
        }
    }

    pub fn group_ticks(&self, id: &str) -> Ticks {
        let Some(g) = self.group(id) else { return Ticks::None };
        let tickable: Vec<&Finding> = g.items.iter().filter(|f| self.tickable(f)).collect();
        let ticked = tickable.iter().filter(|f| self.ticked.contains(&f.id)).count();
        match ticked {
            0 => Ticks::None,
            n if n == tickable.len() => Ticks::All,
            _ => Ticks::Some,
        }
    }

    pub fn group_tickable(&self, id: &str) -> bool {
        self.group(id).is_some_and(|g| g.items.iter().any(|f| self.tickable(f)))
    }

    pub fn toggle_expanded(&mut self, id: &str) {
        if !self.expanded.remove(id) {
            self.expanded.insert(id.to_string());
        }
    }

    pub fn is_expanded(&self, id: &str) -> bool {
        self.expanded.contains(id)
    }

    /// Everything in Review, in group order: ticked findings and apps added for uninstalling.
    pub fn ticked(&self) -> Vec<&Finding> {
        self.groups.iter().flat_map(|g| &g.items).filter(|f| self.ticked.contains(&f.id)).collect()
    }

    /// Ticked findings in the given sections only.
    pub fn ticked_in(&self, goal: &Goal) -> Vec<&Finding> {
        self.groups
            .iter()
            .filter(|g| goal.owns_group(g))
            .flat_map(|g| &g.items)
            .filter(|f| self.ticked.contains(&f.id))
            .collect()
    }

    /// What Clean acts on: Review without the apps, which their uninstallers remove.
    pub fn to_clean(&self) -> Vec<&Finding> {
        self.ticked().into_iter().filter(|f| self.tickable(f)).collect()
    }

    /// What `goal` has in Review, and its totals.
    pub fn totals_in(&self, goal: &Goal) -> Totals {
        totals_of(&self.ticked_in(goal))
    }

    /// `goal`'s recommended items: safe, and past the goal's own age, whatever the screen's
    /// filter shows.
    pub fn recommended_in(&self, goal: &Goal, now: i64) -> Vec<&Finding> {
        let days = goal.default_unused_days;
        self.groups
            .iter()
            .filter(|g| goal.owns_group(g))
            .flat_map(|g| &g.items)
            .filter(|f| starts_ticked(f) && self.tickable(f) && f.unused_for(days, now))
            .collect()
    }

    /// Every goal's recommended items, each past its goal's own age (Home's "Select
    /// recommended").
    pub fn recommended(&self, now: i64) -> Vec<&Finding> {
        self.groups
            .iter()
            .filter_map(|g| goals::goal_of(g).map(|goal| (g, goal)))
            .flat_map(|(g, goal)| g.items.iter().map(move |f| (f, goal)))
            .filter(|(f, goal)| {
                starts_ticked(f) && self.tickable(f) && f.unused_for(goal.default_unused_days, now)
            })
            .map(|(f, _)| f)
            .collect()
    }

    /// What Clean would act on, added up.
    pub fn totals(&self) -> Totals {
        totals_of(&self.to_clean())
    }

    /// What Home's summary says: what the recommended items free, and what else there is.
    pub fn summary(&self, now: i64) -> (u64, u64) {
        let recommended: u64 = self.recommended(now).iter().map(|f| f.size).sum();
        let all: u64 = self
            .groups
            .iter()
            .filter(|g| g.id != ADDED_GROUP)
            .flat_map(|g| &g.items)
            .filter(|f| f.action.frees_space())
            .map(|f| f.size)
            .sum();
        (recommended, all.saturating_sub(recommended))
    }

    /// After cleaning: drop the findings that are gone, and groups left empty.
    pub fn remove(&mut self, ids: &HashSet<String>) {
        let gone = self.groups.iter().flat_map(|g| &g.items).filter(|f| ids.contains(&f.id));
        let gone: Vec<PathBuf> = gone.map(|f| f.path.clone()).collect();
        self.gone.extend(gone);
        for g in &mut self.groups {
            g.items.retain(|f| !ids.contains(&f.id));
            if g.section == Section::Duplicates {
                drop_lone_copies(g);
            }
            finish_group(g);
        }
        self.groups.retain(|g| !g.items.is_empty());
        self.ticked.retain(|id| !ids.contains(id));
    }

    /// The groups holding any of `ids`, as they are now: kept when a clean takes those out, so
    /// Undo can put them back ([`Selection::put_back`]) without searching again.
    pub fn snapshot(&self, ids: &HashSet<String>) -> Vec<Group> {
        self.groups.iter().filter(|g| g.items.iter().any(|f| ids.contains(&f.id))).cloned().collect()
    }

    /// Put back groups kept by [`Selection::snapshot`] (Undo): their items return, not ticked,
    /// next to anything the group holds now.
    pub fn put_back(&mut self, saved: Vec<Group>) {
        let back: HashSet<&Path> = saved.iter().flat_map(|g| &g.items).map(|f| f.path.as_path()).collect();
        self.gone.retain(|p| !back.contains(p.as_path()));
        for group in saved {
            if let Some(g) = self.groups.iter_mut().find(|g| g.id == group.id) {
                let have: HashSet<String> = g.items.iter().map(|f| f.id.clone()).collect();
                g.items.extend(group.items.into_iter().filter(|f| !have.contains(&f.id)));
                finish_group(g);
            } else {
                self.groups.push(group);
            }
        }
        let added = self.take_added();
        sort_groups(&mut self.groups);
        self.groups.extend(added);
    }

    /// Add a file or folder picked on the space map, ticked.
    pub fn add_path(&mut self, path: &Path, size: u64, is_dir: bool) -> String {
        let ft = if is_dir { spacebooster_core::find::model::FileType::Folder } else { file_type_of(path) };
        let kind = if is_dir { FindingKind::Folder } else { FindingKind::File };
        let f = Finding::new(
            ADDED_GROUP,
            path.to_path_buf(),
            size,
            kind,
            ft,
            RiskLevel::Moderate,
            Action::quarantine(),
        );
        let id = f.id.clone();
        if self.finding(&id).is_some() {
            self.ticked.insert(id.clone());
            return id;
        }
        let at = self.groups.iter().position(|g| g.id == ADDED_GROUP);
        let group = if let Some(at) = at {
            &mut self.groups[at]
        } else {
            let g = Group::new(
                ADDED_GROUP,
                Section::Large,
                spacebooster_core::find::model::Icon::File,
                Msg::new(ADDED_GROUP),
                Msg::new(ADDED_GROUP),
            );
            self.groups.push(g);
            let last = self.groups.len() - 1;
            &mut self.groups[last]
        };
        group.items.push(f);
        finish_group(group);
        self.ticked.insert(id.clone());
        id
    }

    // ── Duplicates ──

    pub fn keep_rule(&self) -> Option<Keep> {
        self.keep
    }

    /// Choose which copy each set keeps by `rule`. Ticks on copies that become kept are dropped.
    pub fn set_keep_rule(&mut self, rule: Keep) {
        self.keep = Some(rule);
        let dirs = self.personal_dirs.clone();
        for g in self.groups.iter_mut().filter(|g| g.section == Section::Duplicates) {
            apply_keep(g, rule, &dirs);
        }
        self.drop_untickable_ticks();
    }

    /// Keep this copy of its set; the others become removable.
    pub fn keep_copy(&mut self, id: &str) {
        let Some((gi, set)) = self.groups.iter().enumerate().find_map(|(gi, g)| {
            g.items.iter().find(|f| f.id == id).and_then(|f| f.duplicate.as_ref()).map(|d| (gi, d.set))
        }) else {
            return;
        };
        let g = &mut self.groups[gi];
        let mut kept = None;
        for f in g.items.iter_mut().filter(|f| f.duplicate.as_ref().is_some_and(|d| d.set == set)) {
            if f.id == id {
                kept = Some(f.path.clone());
            }
        }
        if let Some(kept) = kept {
            mark_kept(g, set, &kept);
        }
        self.drop_untickable_ticks();
    }

    fn drop_untickable_ticks(&mut self) {
        let keep: HashSet<String> = self
            .groups
            .iter()
            .flat_map(|g| &g.items)
            .filter(|f| self.reviewable(f))
            .map(|f| f.id.clone())
            .collect();
        self.ticked.retain(|id| keep.contains(id));
    }

    /// Duplicate sets as (set number, copies), in group order.
    pub fn duplicate_sets(&self) -> Vec<(u32, Vec<&Finding>)> {
        let mut sets: Vec<(u32, Vec<&Finding>)> = Vec::new();
        let mut at: HashMap<u32, usize> = HashMap::new();
        for g in self.groups.iter().filter(|g| g.section == Section::Duplicates) {
            for f in &g.items {
                let Some(d) = &f.duplicate else { continue };
                let i = *at.entry(d.set).or_insert_with(|| {
                    sets.push((d.set, Vec::new()));
                    sets.len() - 1
                });
                sets[i].1.push(f);
            }
        }
        sets
    }
}

/// Recommended: the engine's recommendation, never for personal files or duplicates, and only
/// for things that can be undone.
pub fn starts_ticked(f: &Finding) -> bool {
    f.recommended
        && !f.personal
        && f.duplicate.is_none()
        && f.action.is_undoable()
        && !f.action.needs_confirmation()
}

pub fn totals_of(ticked: &[&Finding]) -> Totals {
    let mut t = Totals {
        items: ticked.len() as u64,
        bytes: ticked.iter().map(|f| f.size).sum(),
        only_online: !ticked.is_empty(),
        ..Totals::default()
    };
    for f in ticked {
        if f.action.needs_confirmation() {
            t.irreversible.push(f.id.clone());
        }
        if f.action.needs_elevation() {
            t.admin.push(f.id.clone());
        }
        if !matches!(f.action, Action::MakeOnlineOnly { .. }) {
            t.only_online = false;
        }
    }
    t
}

/// A set with one copy left isn't a duplicate any more.
fn drop_lone_copies(g: &mut Group) {
    let mut counts: HashMap<u32, usize> = HashMap::new();
    for f in &g.items {
        if let Some(d) = &f.duplicate {
            *counts.entry(d.set).or_default() += 1;
        }
    }
    g.items.retain(|f| f.duplicate.as_ref().is_none_or(|d| counts.get(&d.set).copied().unwrap_or(0) > 1));
}

#[cfg(test)]
mod tests {
    use spacebooster_core::find::model::{
        CloudProvider, CloudState, DuplicateInfo, FileType, Icon, OsCommand,
    };

    use super::*;

    fn finding(group: &str, path: &str, size: u64, recommended: bool) -> Finding {
        Finding::new(
            group,
            PathBuf::from(path),
            size,
            FindingKind::File,
            FileType::Other,
            RiskLevel::Safe,
            Action::quarantine(),
        )
        .recommended(recommended)
    }

    fn group(id: &str, section: Section, items: Vec<Finding>) -> Group {
        let mut g = Group::new(id, section, Icon::File, Msg::new("trash-title"), Msg::new("trash-why"));
        g.items = items;
        finish_group(&mut g);
        g
    }

    fn dup(path: &str, set: u32, keep: bool, size: u64) -> Finding {
        let mut f = Finding::new(
            "duplicates",
            PathBuf::from(path),
            size,
            FindingKind::File,
            FileType::Picture,
            RiskLevel::High,
            if keep { Action::Keep } else { Action::quarantine() },
        );
        f.duplicate = Some(DuplicateInfo { set, copies: 2, keep, hash: format!("h{set}") });
        f
    }

    #[test]
    fn nothing_starts_ticked_and_only_safe_items_are_recommended() {
        let mut s = Selection::new(false, Vec::new());
        let personal = finding("downloads.old", "/h/Downloads/photo.jpg", 50, true).personal(true);
        let irreversible = Finding::new(
            "linux.journal",
            PathBuf::from("/var/log/journal"),
            70,
            FindingKind::SystemCleanup,
            FileType::Other,
            RiskLevel::Safe,
            Action::OsCommand { command: OsCommand::new("journalctl", &["--vacuum-size=500M"]) },
        )
        .recommended(true);
        s.add(group(
            "caches.browsers",
            Section::Caches,
            vec![
                finding("caches.browsers", "/h/.cache/chrome", 100, true),
                finding("caches.browsers", "/h/.cache/x", 10, false),
            ],
        ));
        s.add(group("downloads.old", Section::Downloads, vec![personal]));
        s.add(group("linux.journal", Section::System, vec![irreversible]));
        s.add(group(
            "duplicates",
            Section::Duplicates,
            vec![dup("/h/a.jpg", 1, true, 5), dup("/h/b.jpg", 1, false, 5)],
        ));
        assert!(s.ticked().is_empty(), "nothing is ticked until the user asks");
        let rec: Vec<&str> = s.recommended(0).iter().map(|f| f.path.to_str().unwrap_or_default()).collect();
        assert_eq!(rec, ["/h/.cache/chrome"]);
        let ids: Vec<String> = s.recommended(0).iter().map(|f| f.id.clone()).collect();
        s.tick_all(ids.iter().map(String::as_str));
        assert_eq!(s.totals().bytes, 100);
        assert_eq!(s.group_ticks("caches.browsers"), Ticks::Some);
        assert_eq!(s.group_ticks("duplicates"), Ticks::None);
        s.clear_ticks();
        assert_eq!(s.totals().items, 0);
    }

    #[test]
    fn recommended_follows_the_age_and_apps_go_to_review_but_not_to_clean() {
        let day = 86_400;
        let now = 400 * day;
        let mut s = Selection::new(false, Vec::new());
        let mut old = finding("sim.iphone", "/sim/old", 30, true);
        old.last_used = Some(now - 300 * day);
        let mut new = finding("sim.iphone", "/sim/new", 20, true);
        new.last_used = Some(now - 10 * day);
        s.add(group("sim.iphone", Section::Simulators, vec![old, new]));
        let app = Finding::new(
            "apps.unused",
            PathBuf::from("/Applications/X.app"),
            50,
            FindingKind::App,
            FileType::Other,
            RiskLevel::Safe,
            Action::OpenUninstaller { command: OsCommand::new("open", &[]) },
        );
        s.add(group("apps.unused", Section::Apps, vec![app]));
        let Some(sims) = goals::goal("simulators") else { panic!("no simulators goal") };
        let names = |v: Vec<&Finding>| v.iter().map(|f| f.path.display().to_string()).collect::<Vec<_>>();
        // The goal's own age decides, not the filter on screen.
        assert_eq!(names(s.recommended_in(sims, now)), ["/sim/old"]);
        let app_id = s.groups().iter().find(|g| g.id == "apps.unused").map(|g| g.items[0].id.clone());
        let Some(app_id) = app_id else { panic!("no app") };
        s.toggle_item(&app_id);
        let ids: Vec<String> = s.recommended_in(sims, now).iter().map(|f| f.id.clone()).collect();
        s.tick_all(ids.iter().map(String::as_str));
        assert_eq!(s.ticked().len(), 2, "the app is in Review");
        assert_eq!(s.totals().items, 1, "but Clean leaves it to its uninstaller");
        s.clear_in(sims);
        assert_eq!(s.ticked().len(), 1);
        s.untick(&app_id);
        assert_eq!(s.ticked().len(), 0);
    }

    #[test]
    fn groups_stay_in_section_order_biggest_first() {
        let mut s = Selection::new(false, Vec::new());
        s.add(group("trash", Section::Trash, vec![finding("trash", "/t", 5, false)]));
        s.add(group("caches.small", Section::Caches, vec![finding("caches.small", "/a", 1, false)]));
        s.add(group("caches.big", Section::Caches, vec![finding("caches.big", "/b", 9, false)]));
        s.add_path(Path::new("/h/big.iso"), 40, false);
        s.add(group("system.x", Section::System, vec![finding("system.x", "/c", 3, false)]));
        let ids: Vec<&str> = s.groups().iter().map(|g| g.id.as_str()).collect();
        assert_eq!(ids, ["caches.big", "caches.small", "system.x", "trash", ADDED_GROUP]);
    }

    #[test]
    fn group_toggle_ticks_all_then_none_and_skips_untickable() {
        let mut s = Selection::new(false, Vec::new());
        let admin = Finding::new(
            "g",
            PathBuf::from("/x"),
            7,
            FindingKind::SystemCleanup,
            FileType::Other,
            RiskLevel::Safe,
            Action::OsCommand { command: OsCommand::new("apt-get", &["clean"]).elevated() },
        );
        let info = Finding::new(
            "g",
            PathBuf::from("/y"),
            3,
            FindingKind::File,
            FileType::Other,
            RiskLevel::Safe,
            Action::None { reason: Msg::new("dev-danger-info-only") },
        );
        s.add(group(
            "g",
            Section::System,
            vec![finding("g", "/a", 1, false), finding("g", "/b", 2, false), admin, info],
        ));
        assert!(s.group_tickable("g"));
        s.toggle_group("g");
        assert_eq!(s.group_ticks("g"), Ticks::All);
        assert_eq!(s.totals().items, 2, "the admin and info-only items stay unticked");
        s.toggle_group("g");
        assert_eq!(s.group_ticks("g"), Ticks::None);
        // Elevated, the admin item can be ticked, and the totals say so.
        s.elevated = true;
        s.toggle_group("g");
        let t = s.totals();
        assert_eq!((t.items, t.bytes, t.admin.len(), t.irreversible.len()), (3, 10, 1, 1));
    }

    #[test]
    fn totals_flag_irreversible_and_online_only() {
        let empty = Finding::new(
            "trash",
            PathBuf::from("/t"),
            9,
            FindingKind::TrashBin,
            FileType::Other,
            RiskLevel::Safe,
            Action::EmptyTrash { bin: PathBuf::from("/t"), drive: PathBuf::from("/") },
        );
        let cloud = Finding::new(
            "cloud",
            PathBuf::from("/h/Dropbox/v.mov"),
            50,
            FindingKind::File,
            FileType::Video,
            RiskLevel::Safe,
            Action::MakeOnlineOnly { provider: CloudProvider::Dropbox, command: OsCommand::new("x", &[]) },
        );
        let t = totals_of(&[&cloud]);
        assert!(t.only_online);
        let t = totals_of(&[&cloud, &empty]);
        assert!(!t.only_online);
        assert_eq!(t.irreversible, std::slice::from_ref(&empty.id));
        assert_eq!(t.bytes, 59);
        assert_eq!(totals_of(&[]), Totals::default());
    }

    #[test]
    fn summary_and_removal() {
        let mut s = Selection::new(false, Vec::new());
        s.add(group(
            "caches.browsers",
            Section::Caches,
            vec![finding("caches.browsers", "/a", 100, true), finding("caches.browsers", "/b", 40, false)],
        ));
        assert_eq!(s.summary(0), (100, 40));
        let gone: HashSet<String> = s.recommended(0).iter().map(|f| f.id.clone()).collect();
        s.remove(&gone);
        assert_eq!(s.summary(0), (0, 40));
        assert_eq!(s.group("caches.browsers").map(|g| g.reclaimable_bytes), Some(40));
        let rest: HashSet<String> = s.groups()[0].items.iter().map(|f| f.id.clone()).collect();
        s.remove(&rest);
        assert_eq!(s.groups().len(), 0);
    }

    #[test]
    fn keep_rules_choose_the_kept_copy() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let pictures = dir.path().join("Pictures");
        std::fs::create_dir_all(&pictures).unwrap_or_else(|e| panic!("{e}"));
        let old = dir.path().join("Downloads-old.jpg");
        let new = pictures.join("new.jpg");
        let synced = dir.path().join("Dropbox-copy.jpg");
        for p in [&old, &new, &synced] {
            std::fs::write(p, b"same").unwrap_or_else(|e| panic!("{e}"));
        }
        let at = |p: &Path, secs: u64| {
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
            let f = std::fs::File::options().write(true).open(p).unwrap_or_else(|e| panic!("{e}"));
            f.set_modified(t).unwrap_or_else(|e| panic!("{e}"));
        };
        at(&old, 1_000_000);
        at(&new, 3_000_000);
        at(&synced, 2_000_000);
        let mut cloud_copy = dup(synced.to_str().unwrap_or_default(), 1, false, 4);
        cloud_copy.cloud = Some(CloudState {
            provider: CloudProvider::Dropbox,
            root: dir.path().to_path_buf(),
            online_only: false,
        });
        cloud_copy.action = Action::None { reason: Msg::new("cloud-synced-not-removed") };
        let items = vec![
            dup(new.to_str().unwrap_or_default(), 1, true, 4),
            dup(old.to_str().unwrap_or_default(), 1, false, 4),
            cloud_copy,
        ];
        let mut s = Selection::new(false, vec![pictures.clone()]);
        s.add(group("duplicates", Section::Duplicates, items));
        let kept = |s: &Selection| {
            s.duplicate_sets()[0].1.iter().find(|f| matches!(f.action, Action::Keep)).map(|f| f.path.clone())
        };
        // Nothing is ticked by default; tick the old copy, then make it the kept one.
        assert_eq!(s.ticked().len(), 0);
        let old_id =
            s.duplicate_sets()[0].1.iter().find(|f| f.path == old).map_or_else(String::new, |f| f.id.clone());
        s.toggle_item(&old_id);
        assert_eq!(s.totals().items, 1);
        s.set_keep_rule(Keep::Oldest);
        assert_eq!(kept(&s), Some(old.clone()));
        assert_eq!(s.ticked().len(), 0, "a copy that becomes kept loses its tick");
        s.set_keep_rule(Keep::Newest);
        assert_eq!(kept(&s), Some(new.clone()));
        s.set_keep_rule(Keep::Synced);
        assert_eq!(kept(&s), Some(synced.clone()));
        s.set_keep_rule(Keep::PersonalFolder);
        assert_eq!(kept(&s), Some(new.clone()));
        // The synced copy, not kept, can't be removed here: removing it deletes it everywhere.
        let synced_copy = s.duplicate_sets()[0].1.iter().find(|f| f.path == synced).map(|f| (*f).clone());
        assert!(synced_copy.is_some_and(|f| !s.tickable(&f)));
        s.keep_copy(&old_id);
        assert_eq!(kept(&s), Some(old.clone()));
        let g = s.group("duplicates").unwrap_or_else(|| panic!("no group"));
        assert_eq!(g.reclaimable_bytes, 4, "only the one removable copy counts");
    }

    #[test]
    fn removing_a_copy_drops_sets_left_alone() {
        let mut s = Selection::new(false, Vec::new());
        s.add(group(
            "duplicates",
            Section::Duplicates,
            vec![
                dup("/a", 1, true, 5),
                dup("/b", 1, false, 5),
                dup("/c", 2, true, 7),
                dup("/d", 2, false, 7),
                dup("/e", 2, false, 7),
            ],
        ));
        let b = s.duplicate_sets()[0].1[1].id.clone();
        s.remove(&HashSet::from([b]));
        let sets = s.duplicate_sets();
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].1.len(), 3);
    }

    #[test]
    fn added_paths_are_ticked_once() {
        let mut s = Selection::new(false, Vec::new());
        let id = s.add_path(Path::new("/h/Videos/old.mkv"), 1_000, false);
        let again = s.add_path(Path::new("/h/Videos/old.mkv"), 1_000, false);
        assert_eq!(id, again);
        assert_eq!(s.totals().items, 1);
        assert!(s.finding(&id).is_some_and(|f| f.personal && matches!(f.action, Action::Quarantine { .. })));
    }

    #[test]
    fn what_is_cleaned_mid_scan_stays_gone_when_its_group_grows() {
        let mut s = Selection::default();
        let g = |paths: &[&str]| {
            let mut g =
                Group::new("downloads.old", Section::Downloads, Icon::Clock, Msg::new("t"), Msg::new("w"));
            g.items = paths.iter().map(|p| finding("downloads.old", p, 10, false)).collect();
            g
        };
        s.add(g(&["/d/a", "/d/b"]));
        let a = s.group("downloads.old").unwrap().items[0].id.clone();
        s.remove(&HashSet::from([a]));
        // The group comes again, bigger: what was cleaned isn't back.
        s.add(g(&["/d/a", "/d/b", "/d/c"]));
        let paths: Vec<_> = s.group("downloads.old").unwrap().items.iter().map(|f| f.path.clone()).collect();
        assert_eq!(paths, [PathBuf::from("/d/b"), PathBuf::from("/d/c")]);
        // Undo puts it back, and then it may come again.
        let mut snap = g(&["/d/a"]);
        snap.items.retain(|f| f.path == Path::new("/d/a"));
        s.put_back(vec![snap]);
        s.add(g(&["/d/a", "/d/b", "/d/c"]));
        assert_eq!(s.group("downloads.old").unwrap().items.len(), 3);
        // A new search forgets it all.
        s.clear();
        assert_eq!(s.gone, Vec::<PathBuf>::new());
    }

    #[test]
    fn undo_puts_cleaned_items_back() {
        let mut sel = Selection::default();
        let first = finding("trash", "/t/a", 10, true);
        let second = finding("trash", "/t/b", 20, true);
        let (first_id, second_id) = (first.id.clone(), second.id.clone());
        sel.add(group("trash", Section::Trash, vec![first, second]));
        // Cleaning one copy of a pair drops the other (no longer a duplicate); Undo brings both.
        let kept = dup("/p/one.jpg", 1, true, 5);
        let copy = dup("/p/two.jpg", 1, false, 5);
        let copy_id = copy.id.clone();
        sel.add(group("duplicates", Section::Duplicates, vec![kept, copy]));
        sel.tick_all([first_id.as_str(), copy_id.as_str()]);

        let done = HashSet::from([first_id.clone(), copy_id]);
        let saved = sel.snapshot(&done);
        sel.remove(&done);
        assert!(sel.finding(&first_id).is_none());
        assert!(sel.group("duplicates").is_none(), "the lone kept copy leaves with its twin");

        sel.put_back(saved);
        assert!(sel.finding(&first_id).is_some() && sel.finding(&second_id).is_some());
        assert_eq!(sel.group("duplicates").map(|g| g.items.len()), Some(2));
        assert_eq!(sel.group("trash").map(|g| g.items.len()), Some(2));
        // Back in the lists, not in the bag.
        assert_eq!(sel.ticked().len(), 0);
    }
}
