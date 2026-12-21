//! Goals over a full search and scoped searches: a goal scanned on its
//! own finds exactly what the full search finds for it, so the app, the CLI and `find` agree.

#![allow(clippy::unwrap_used, reason = "test")]

use std::sync::Arc;

use spacebooster_core::find::{
    Area, FindContext, GOALS, TargetOs, find_all,
    goals::{self, GoalTotals},
};
use spacebooster_testkit::{FakeSystem, fixture_options, fixtures};

const NOW: i64 = 4_102_444_800; // 2100-01-01: everything in the fixtures is "old"

/// A fake home with every everyday fixture, and one search context shared by all scans.
fn fixture_home(os: TargetOs) -> (FakeSystem, Arc<FindContext>) {
    let mut fs = FakeSystem::new(os);
    fixtures::downloads(&fs);
    fixtures::trash(&mut fs);
    fixtures::app_caches(&fs);
    fixtures::large_files(&fs);
    fixtures::duplicates(&fs);
    let runner = fixtures::system_junk(&fs);
    let ctx = fs.context(runner);
    (fs, ctx)
}

#[test]
fn each_goal_scanned_alone_matches_the_full_search() {
    for os in [TargetOs::Linux, TargetOs::MacOs, TargetOs::Windows] {
        let (_fs, ctx) = fixture_home(os);
        let full = find_all(ctx.clone(), fixture_options());
        let areas = [Area::Files, Area::Apps, Area::System];
        let from_full = goals::all_totals(&full.groups, &areas, None, NOW);

        for goal in GOALS.iter().filter(|g| areas.contains(&g.area)) {
            let scoped = find_all(ctx.clone(), goals::scoped_options(goal, &fixture_options()));
            assert!(
                scoped.groups.iter().all(|g| goal.owns(g.section)),
                "{os:?}: scoping {} ran other goals' detectors",
                goal.id
            );
            let alone = goals::totals(goal, &scoped.groups, goal.default_unused_days, NOW);
            let in_full = from_full.iter().find(|t| t.goal == goal.id).unwrap();
            assert_eq!(&alone, in_full, "{os:?}: {} alone differs from the full search", goal.id);
        }

        let found: u64 = from_full.iter().map(|t| t.total_bytes).sum();
        assert_eq!(found, full.summary.reclaimable_bytes, "{os:?}: every group belongs to one goal");
    }
}

#[test]
fn goals_are_ranked_by_what_they_free() {
    let (_fs, ctx) = fixture_home(TargetOs::Linux);
    let full = find_all(ctx, fixture_options());
    let ranked: Vec<GoalTotals> =
        goals::all_totals(&full.groups, &[Area::Files, Area::Apps, Area::System], None, NOW);
    assert!(ranked.windows(2).all(|w| w[0].stale_bytes >= w[1].stale_bytes));
    assert!(ranked.iter().any(|t| !t.is_empty()), "the fixtures fill some goals");
}
