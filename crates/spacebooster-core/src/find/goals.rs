//! Goals and areas: the words people think in ("Downloads",
//! "Apps you don't use", "Developer") on top of the engine's sections.
//!
//! - An [`Area`] is a part of the computer: Files, Apps and System are always there; the others
//!   appear only when their signals are found.
//! - A [`Goal`] is one thing to clean inside an area. It owns one or more [`Section`]s, and
//!   every section belongs to exactly one goal, so a group is never counted twice and a goal's
//!   scan only runs the detectors it needs.
//!
//! Ids are part of the contract: the CLI (`spacebooster clean <goal>`), `app --goal <id>` and
//! the app's preferences use them.

use serde::{Deserialize, Serialize};

use super::{
    engine::FindOptions,
    model::{Finding, Group, Icon, Msg, Section},
};

/// A part of the computer that holds goals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
pub enum Area {
    Files,
    Apps,
    System,
    Developer,
    Games,
    Video,
    Photos,
    Music,
    /// AI models and their runtimes.
    Ai,
    /// Virtual machines and containers.
    Vms,
}

impl Area {
    pub const ALL: [Area; 10] = [
        Area::Files,
        Area::Apps,
        Area::System,
        Area::Developer,
        Area::Games,
        Area::Video,
        Area::Photos,
        Area::Music,
        Area::Ai,
        Area::Vms,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Area::Files => "files",
            Area::Apps => "apps",
            Area::System => "system",
            Area::Developer => "developer",
            Area::Games => "games",
            Area::Video => "video",
            Area::Photos => "photos",
            Area::Music => "music",
            Area::Ai => "ai",
            Area::Vms => "vms",
        }
    }

    pub fn from_id(id: &str) -> Option<Area> {
        Area::ALL.into_iter().find(|a| a.as_str() == id)
    }

    /// Present on every computer, whatever is installed.
    pub fn always_present(self) -> bool {
        matches!(self, Area::Files | Area::Apps | Area::System)
    }

    pub fn title(self) -> Msg {
        Msg::new(format!("area-{}", self.as_str()))
    }
}

/// One thing to clean: its words, where it lives, which sections it owns and its default
/// "not used for" filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Goal {
    pub id: &'static str,
    pub area: Area,
    pub icon: Icon,
    /// Sections whose groups make up this goal.
    pub sections: &'static [Section],
    /// The filter's default, in days; 0 means "everything", for goals where age doesn't matter
    /// (the Trash, caches, duplicates).
    pub default_unused_days: u32,
    /// The groups of those sections it's limited to, by id; empty for all of them. Lets two
    /// goals share a section, as "Apps you don't use" and "Leftovers of removed apps" do.
    pub groups: &'static [&'static str],
}

impl Goal {
    pub fn title(&self) -> Msg {
        Msg::new(format!("goal-{}-title", self.id))
    }

    /// One line on what this is and what removing it means.
    pub fn description(&self) -> Msg {
        Msg::new(format!("goal-{}-why", self.id))
    }

    /// Whether `section` is searched for this goal (some of its groups may go to another).
    pub fn owns(&self, section: Section) -> bool {
        self.sections.contains(&section)
    }

    /// Whether `group` is listed under this goal.
    pub fn owns_group(&self, group: &Group) -> bool {
        self.owns(group.section) && (self.groups.is_empty() || self.groups.contains(&group.id.as_str()))
    }
}

/// Every goal, in the fallback order used before sizes are measured.
pub const GOALS: &[Goal] = &[
    Goal {
        id: "downloads",
        area: Area::Files,
        icon: Icon::Installer,
        sections: &[Section::Downloads],
        default_unused_days: 90,
        groups: &[],
    },
    Goal {
        id: "trash",
        area: Area::Files,
        icon: Icon::Trash,
        sections: &[Section::Trash],
        default_unused_days: 0,
        groups: &[],
    },
    Goal {
        id: "large",
        area: Area::Files,
        icon: Icon::File,
        sections: &[Section::Large],
        default_unused_days: 180,
        groups: &[],
    },
    Goal {
        id: "duplicates",
        area: Area::Files,
        icon: Icon::Duplicate,
        sections: &[Section::Duplicates],
        default_unused_days: 0,
        groups: &[],
    },
    Goal {
        id: "screenshots",
        area: Area::Files,
        icon: Icon::Picture,
        sections: &[Section::Screenshots],
        default_unused_days: 90,
        groups: &[],
    },
    Goal {
        id: "backups",
        area: Area::Files,
        icon: Icon::Phone,
        sections: &[Section::Backups],
        default_unused_days: 180,
        groups: &[],
    },
    Goal {
        id: "cloud",
        area: Area::Files,
        icon: Icon::Cloud,
        sections: &[Section::Cloud],
        default_unused_days: 90,
        groups: &[],
    },
    Goal {
        id: "apps",
        area: Area::Apps,
        icon: Icon::App,
        sections: &[Section::Apps],
        default_unused_days: 180,
        groups: &["apps.unused"],
    },
    Goal {
        id: "leftovers",
        area: Area::Apps,
        icon: Icon::Leftover,
        sections: &[Section::Apps],
        default_unused_days: 30,
        groups: &["apps.leftovers"],
    },
    Goal {
        id: "caches",
        area: Area::System,
        icon: Icon::Browser,
        sections: &[Section::Caches],
        default_unused_days: 0,
        groups: &[],
    },
    Goal {
        id: "system",
        area: Area::System,
        icon: Icon::Temp,
        sections: &[Section::System],
        default_unused_days: 0,
        groups: &[],
    },
    Goal {
        id: "simulators",
        area: Area::Developer,
        icon: Icon::Phone,
        sections: &[Section::Simulators],
        default_unused_days: 180,
        groups: &[
            "sim.iphone",
            "sim.ipad",
            "sim.watch",
            "sim.tv",
            "sim.vision",
            "sim.runtimes",
            "sim.device-support",
            "sim.previews",
        ],
    },
    Goal {
        id: "emulators",
        area: Area::Developer,
        icon: Icon::Phone,
        sections: &[Section::Simulators],
        default_unused_days: 180,
        groups: &["sim.android", "sim.images"],
    },
    Goal {
        id: "builds",
        area: Area::Developer,
        icon: Icon::Code,
        sections: &[Section::Builds],
        default_unused_days: 90,
        groups: &[],
    },
    Goal {
        id: "games",
        area: Area::Games,
        icon: Icon::Game,
        sections: &[Section::Games],
        default_unused_days: 90,
        groups: &[],
    },
    Goal {
        id: "models",
        area: Area::Ai,
        icon: Icon::Package,
        sections: &[Section::Models],
        default_unused_days: 90,
        groups: &[],
    },
    Goal {
        id: "containers",
        area: Area::Vms,
        icon: Icon::Package,
        sections: &[Section::Containers],
        default_unused_days: 90,
        groups: &[],
    },
    Goal {
        id: "vms",
        area: Area::Vms,
        icon: Icon::VirtualMachine,
        sections: &[Section::Vms],
        default_unused_days: 90,
        groups: &[],
    },
    Goal {
        id: "video",
        area: Area::Video,
        icon: Icon::Video,
        sections: &[Section::Video],
        default_unused_days: 90,
        groups: &[],
    },
    Goal {
        id: "photos",
        area: Area::Photos,
        icon: Icon::Picture,
        sections: &[Section::Photos],
        default_unused_days: 180,
        groups: &[],
    },
    Goal {
        id: "music",
        area: Area::Music,
        icon: Icon::Audio,
        sections: &[Section::Music],
        default_unused_days: 90,
        groups: &[],
    },
    Goal {
        id: "packages",
        area: Area::Developer,
        icon: Icon::Package,
        sections: &[Section::Packages],
        default_unused_days: 0,
        groups: &[],
    },
    Goal {
        id: "toolchains",
        area: Area::Developer,
        icon: Icon::Code,
        sections: &[Section::Toolchains],
        default_unused_days: 0,
        groups: &[],
    },
    Goal {
        id: "developer",
        area: Area::Developer,
        icon: Icon::Code,
        sections: &[Section::Developer],
        default_unused_days: 90,
        groups: &[],
    },
];

/// The goal with this id.
pub fn goal(id: &str) -> Option<&'static Goal> {
    GOALS.iter().find(|g| g.id == id)
}

/// The id of the goal that owns `section`: a full match, so a new section can't be left out.
pub fn goal_id_for_section(section: Section) -> &'static str {
    match section {
        Section::Downloads => "downloads",
        Section::Trash => "trash",
        Section::Large => "large",
        Section::Duplicates => "duplicates",
        Section::Cloud => "cloud",
        Section::Apps => "apps",
        Section::Caches => "caches",
        Section::System => "system",
        Section::Developer => "developer",
        Section::Simulators => "simulators",
        Section::Screenshots => "screenshots",
        Section::Backups => "backups",
        Section::Builds => "builds",
        Section::Games => "games",
        Section::Models => "models",
        Section::Containers => "containers",
        Section::Vms => "vms",
        Section::Video => "video",
        Section::Photos => "photos",
        Section::Music => "music",
        Section::Packages => "packages",
        Section::Toolchains => "toolchains",
    }
}

/// The goal that owns `section`.
pub fn goal_for_section(section: Section) -> Option<&'static Goal> {
    goal(goal_id_for_section(section))
}

/// The goal a group is part of.
pub fn goal_of(group: &Group) -> Option<&'static Goal> {
    GOALS.iter().find(|g| g.owns_group(group)).or_else(|| goal_for_section(group.section))
}

/// The goals of `area`, in fallback order.
pub fn goals_in(area: Area) -> impl Iterator<Item = &'static Goal> {
    GOALS.iter().filter(move |g| g.area == area)
}

/// `base` narrowed to `goal`: only its sections, so only the detectors it needs run
///.
pub fn scoped_options(goal: &Goal, base: &FindOptions) -> FindOptions {
    let mut opts = base.clone();
    opts.sections = Some(goal.sections.to_vec());
    opts.developer =
        ((goal.owns(Section::Developer) || goal.owns(Section::Packages) || goal.owns(Section::Toolchains))
            && base.developer_source.is_some())
            || ((goal.owns(Section::Simulators) || goal.owns(Section::Builds)) && base.developer);
    opts
}

/// Ticked on a goal screen: SAFE (the engine's recommendation) *and* past the filter
///. Everything else is suggested, never chosen.
pub fn preticked(f: &Finding, unused_days: u32, now: i64) -> bool {
    f.recommended && f.unused_for(unused_days, now)
}

/// A goal's numbers on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalTotals {
    pub goal: String,
    pub area: Area,
    /// What the goal's findings could free: the same number `find` shows for these groups.
    pub total_bytes: u64,
    /// The part not used for `unused_days` (all of it when the filter is "everything").
    pub stale_bytes: u64,
    /// What would be ticked: SAFE and past the filter.
    pub preticked_bytes: u64,
    pub unused_days: u32,
    pub groups: usize,
    pub findings: usize,
}

impl GoalTotals {
    pub fn is_empty(&self) -> bool {
        self.findings == 0
    }
}

/// `goal`'s totals over `groups` (other goals' groups are ignored).
pub fn totals(goal: &Goal, groups: &[Group], unused_days: u32, now: i64) -> GoalTotals {
    let mut t = GoalTotals {
        goal: goal.id.to_string(),
        area: goal.area,
        total_bytes: 0,
        stale_bytes: 0,
        preticked_bytes: 0,
        unused_days,
        groups: 0,
        findings: 0,
    };
    for g in groups.iter().filter(|g| goal.owns_group(g)) {
        t.groups += 1;
        for f in &g.items {
            t.findings += 1;
            // Info-only rows (kept copies, "can't remove" notes) free nothing, as in `find`.
            if !f.action.frees_space() {
                continue;
            }
            t.total_bytes += f.size;
            if f.unused_for(unused_days, now) {
                t.stale_bytes += f.size;
            }
            if preticked(f, unused_days, now) {
                t.preticked_bytes += f.size;
            }
        }
    }
    t
}

/// Totals for every goal of the given areas, each with its default filter (or `unused_days`
/// for all of them), ranked (see [`rank`]).
pub fn all_totals(groups: &[Group], areas: &[Area], unused_days: Option<u32>, now: i64) -> Vec<GoalTotals> {
    let mut out: Vec<GoalTotals> = GOALS
        .iter()
        .filter(|g| areas.contains(&g.area))
        .map(|g| totals(g, groups, unused_days.unwrap_or(g.default_unused_days), now))
        .collect();
    rank(&mut out);
    out
}

/// Biggest win first: stale bytes, then total, then the fallback order of [`GOALS`], so ties
/// and goals still measuring keep a stable place.
pub fn rank(totals: &mut [GoalTotals]) {
    let order = |id: &str| GOALS.iter().position(|g| g.id == id).unwrap_or(usize::MAX);
    totals.sort_by(|a, b| {
        b.stale_bytes
            .cmp(&a.stale_bytes)
            .then(b.total_bytes.cmp(&a.total_bytes))
            .then(order(&a.goal).cmp(&order(&b.goal)))
    });
}

/// Areas by the stale bytes of their goals, biggest first; ties keep [`Area::ALL`] order.
pub fn rank_areas(totals: &[GoalTotals]) -> Vec<(Area, u64)> {
    let mut areas: Vec<(Area, u64)> = Vec::new();
    for t in totals {
        match areas.iter_mut().find(|(a, _)| *a == t.area) {
            Some((_, bytes)) => *bytes += t.stale_bytes,
            None => areas.push((t.area, t.stale_bytes)),
        }
    }
    areas.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    areas
}

/// What "make room for a system update" would clean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room<'a> {
    /// Safest first, biggest first within the same safety.
    pub picks: Vec<&'a Finding>,
    pub bytes: u64,
    /// The picks reach the number asked for.
    pub enough: bool,
}

/// Fill `need` bytes from `groups` with the safest items first, across every goal: what the
/// engine recommends, then other SAFE items, then LOW ones. Only items that go to quarantine
/// (so they can be undone), never personal files and never anything needing administrator
/// rights; it stops as soon as `need` is reached.
pub fn room_for(groups: &[Group], need: u64) -> Room<'_> {
    use crate::models::RiskLevel;
    let mut candidates: Vec<&Finding> = groups
        .iter()
        .flat_map(|g| &g.items)
        .filter(|f| {
            f.action.frees_space()
                && f.action.is_undoable()
                && !f.action.needs_elevation()
                && !f.personal
                && f.risk <= RiskLevel::Low
                && f.size > 0
        })
        .collect();
    let tier = |f: &Finding| match (f.recommended, f.risk) {
        (true, _) => 0,
        (false, RiskLevel::Safe) => 1,
        _ => 2,
    };
    candidates.sort_by(|a, b| tier(a).cmp(&tier(b)).then(b.size.cmp(&a.size)).then(a.id.cmp(&b.id)));
    let mut room = Room { picks: Vec::new(), bytes: 0, enough: need == 0 };
    for f in candidates {
        if room.enough {
            break;
        }
        room.bytes += f.size;
        room.picks.push(f);
        room.enough = room.bytes >= need;
    }
    room
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::msg;

    #[test]
    fn every_section_belongs_to_exactly_one_goal() {
        for s in Section::ALL {
            let owners: Vec<_> = GOALS.iter().filter(|g| g.owns(s)).collect();
            // Goals that share a section split it by group, and the first stands for it.
            assert!(
                owners.len() == 1 || owners.iter().all(|g| !g.groups.is_empty()),
                "{s:?} is owned by {} goals",
                owners.len()
            );
            let owners: Vec<_> = owners.iter().map(|g| g.id).collect();
            assert_eq!(goal_for_section(s).map(|g| g.id), Some(owners[0]));
        }
    }

    #[test]
    fn ids_are_unique_and_lookups_agree() {
        for (i, g) in GOALS.iter().enumerate() {
            assert!(GOALS[..i].iter().all(|o| o.id != g.id), "duplicate goal id {}", g.id);
            assert_eq!(goal(g.id).map(|x| x.id), Some(g.id));
            assert!(g.id.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'), "{}", g.id);
        }
        for a in Area::ALL {
            assert_eq!(Area::from_id(a.as_str()), Some(a));
        }
        assert!(goal("nope").is_none());
    }

    #[test]
    fn every_goal_and_area_has_english_text() {
        for g in GOALS {
            for m in [g.title(), g.description()] {
                assert!(msg::english(&m.id).is_some(), "missing English for {}", m.id);
            }
        }
        for a in Area::ALL {
            assert!(msg::english(&a.title().id).is_some(), "missing English for area {}", a.as_str());
        }
    }

    fn finding(group: &str, size: u64, last_used: Option<i64>, recommended: bool) -> Finding {
        use crate::find::model::{Action, FileType, FindingKind, RiskLevel};
        Finding::new(
            group,
            std::path::PathBuf::from(format!("/x/{group}/{size}")),
            size,
            FindingKind::File,
            FileType::Other,
            RiskLevel::Safe,
            Action::quarantine(),
        )
        .last_used(last_used)
        .recommended(recommended)
    }

    fn group(id: &str, section: Section, items: Vec<Finding>) -> Group {
        let mut g = Group::new(id, section, Icon::File, Msg::new("x"), Msg::new("x"));
        g.items = items;
        g
    }

    const DAY: i64 = 86_400;
    const NOW: i64 = 1_000 * DAY;

    #[test]
    fn totals_split_stale_and_preticked_by_the_filter() {
        let groups = vec![
            group(
                "downloads.old",
                Section::Downloads,
                vec![
                    finding("downloads.old", 100, Some(NOW - 200 * DAY), true),
                    finding("downloads.old", 40, Some(NOW - 10 * DAY), true),
                    finding("downloads.old", 7, None, false),
                ],
            ),
            group("trash", Section::Trash, vec![finding("trash", 1000, None, true)]),
        ];
        let downloads = goal("downloads").unwrap_or(&GOALS[0]);
        let t = totals(downloads, &groups, 90, NOW);
        assert_eq!((t.total_bytes, t.stale_bytes, t.preticked_bytes), (147, 100, 100));
        assert_eq!((t.groups, t.findings), (1, 3));

        let all = totals(downloads, &groups, 0, NOW);
        assert_eq!(
            (all.stale_bytes, all.preticked_bytes),
            (147, 140),
            "\"everything\" keeps only SAFE ticks"
        );
    }

    #[test]
    fn ranking_is_by_stale_then_total_then_fallback_order() {
        let groups = vec![
            group("trash", Section::Trash, vec![finding("trash", 500, None, true)]),
            group("downloads.old", Section::Downloads, vec![finding("downloads.old", 500, Some(0), true)]),
            group("caches.browsers", Section::Caches, vec![finding("caches.browsers", 900, None, true)]),
        ];
        let ranked = all_totals(&groups, &[Area::Files, Area::System], None, NOW);
        let ids: Vec<&str> = ranked.iter().map(|t| t.goal.as_str()).collect();
        assert_eq!(&ids[..3], &["caches", "downloads", "trash"], "ties keep the fallback order");
        assert!(ranked[3..].iter().all(GoalTotals::is_empty));
        assert_eq!(
            rank_areas(&ranked),
            vec![(Area::Files, 1000), (Area::System, 900)],
            "areas add up their goals"
        );
    }

    #[test]
    fn room_fills_the_number_with_the_safest_items_first() {
        use crate::models::RiskLevel;
        let mut low = finding("caches.browsers", 900, None, false);
        low.risk = RiskLevel::Low;
        let mut personal = finding("downloads.old", 5_000, None, false);
        personal.personal = true;
        let groups = vec![group(
            "caches.browsers",
            Section::Caches,
            vec![
                finding("caches.browsers", 100, None, true),
                low,
                finding("caches.browsers", 300, None, false),
                personal,
            ],
        )];
        let r = room_for(&groups, 350);
        assert_eq!(
            r.picks.iter().map(|f| f.size).collect::<Vec<_>>(),
            vec![100, 300],
            "recommended, then SAFE"
        );
        assert!(r.enough && r.bytes == 400);
        let all = room_for(&groups, 10_000);
        assert!(!all.enough, "personal files are never taken to make room");
        assert_eq!(all.bytes, 1_300);
    }

    #[test]
    fn scoped_options_run_only_the_goal_s_sections() {
        let base = FindOptions::default();
        let large = goal("large").unwrap_or(&GOALS[0]);
        let o = scoped_options(large, &base);
        assert!(o.wants(Section::Large) && !o.wants(Section::Duplicates) && !o.wants(Section::Downloads));
        let dev = goal("developer").unwrap_or(&GOALS[0]);
        assert!(!scoped_options(dev, &base).developer, "no developer source, no developer scan");
    }

    #[test]
    fn today_s_areas_are_always_present_except_developer() {
        let used: Vec<Area> = GOALS.iter().map(|g| g.area).collect();
        for a in [Area::Files, Area::Apps, Area::System] {
            assert!(a.always_present() && used.contains(&a));
        }
        assert!(!Area::Developer.always_present());
    }
}
