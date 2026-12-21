//! The cleaning run (the Arcade design, `prototype/arcade.html`, playClean): while Clean
//! works, the panel ticks through what it takes, one thing at a time, each with a click that
//! rises with the combo. Moving things into the Safety net is often over in a blink, so the
//! run is paced, between 1.3 and 3.4 seconds, and the results wait for it. It never runs ahead
//! of the real clean, though: a tick only plays once the things it stands for are done, and
//! while it waits the bar creeps on, slower and slower, short of full ([`Pace`]).

use std::time::Duration;

/// The most ticks a run plays; a big clean shows a sample of what it takes.
pub const MAX_TICKS: usize = 30;

/// What the run ticks through, worked out once from the things being cleaned.
#[derive(Debug, Clone, Default)]
pub struct Run {
    /// Name and size of each thing ticked, in order.
    items: Vec<(String, u64)>,
    /// How many things in all, and their total size.
    count: usize,
    total: u64,
    /// The things (in all) that each tick stands for, and the bytes they add up to so far.
    upto: Vec<(usize, u64)>,
    /// The bytes the first `n` things add up to, for each `n` from 0.
    sums: Vec<u64>,
}

/// One tick, for the panel: what it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tick {
    pub name: String,
    pub size: u64,
    /// Things done and bytes freed so far.
    pub combo: usize,
    pub freed: u64,
}

impl Run {
    /// A run over `items` (name and size each), in the order they're cleaned.
    #[must_use]
    pub fn new(items: &[(String, u64)]) -> Self {
        let count = items.len();
        let total = items.iter().map(|i| i.1).sum();
        let ticks = count.min(MAX_TICKS);
        let mut upto = Vec::with_capacity(ticks);
        let mut shown = Vec::with_capacity(ticks);
        let mut freed = 0;
        let mut at = 0;
        for k in 1..=ticks {
            // Each tick takes an even share of the things.
            let to = count * k / ticks;
            freed += items[at..to].iter().map(|i| i.1).sum::<u64>();
            shown.push(items[to - 1].clone());
            upto.push((to, freed));
            at = to;
        }
        let sums = std::iter::once(0)
            .chain(items.iter().scan(0, |sum, i| {
                *sum += i.1;
                Some(*sum)
            }))
            .collect();
        Self { items: shown, count, total, upto, sums }
    }

    /// How many things must really be done before tick `k` may play.
    #[must_use]
    pub fn needs(&self, k: usize) -> usize {
        self.upto.get(k).map_or(0, |u| u.0)
    }

    /// How many ticks it plays.
    #[must_use]
    pub fn ticks(&self) -> usize {
        self.upto.len()
    }

    /// How long the run lasts: longer for more things, as in the design.
    #[must_use]
    pub fn length(&self) -> Duration {
        let ms = (700 + self.count as u64 * 100).clamp(1300, 3400);
        Duration::from_millis(ms)
    }

    /// The time between ticks.
    #[must_use]
    pub fn every(&self) -> Duration {
        let ticks = u32::try_from(self.ticks().max(1)).unwrap_or(1);
        self.length() / ticks
    }

    /// Tick `k` (from 0), if the run has one.
    #[must_use]
    pub fn tick(&self, k: usize) -> Option<Tick> {
        let (name, size) = self.items.get(k)?.clone();
        let (combo, freed) = self.upto[k];
        Some(Tick { name, size, combo, freed })
    }

    /// How full the bar is after tick `k`: part count, part bytes, as in the design.
    #[must_use]
    pub fn fraction(&self, k: usize) -> f32 {
        let Some((combo, freed)) = self.upto.get(k) else { return 0.0 };
        self.mix(*combo, *freed)
    }

    /// How full the bar is once `n` things are really done.
    #[must_use]
    pub fn fraction_done(&self, n: usize) -> f32 {
        let n = n.min(self.count);
        self.mix(n, self.sums.get(n).copied().unwrap_or(self.total))
    }

    #[expect(clippy::cast_precision_loss, reason = "a fraction for a bar")]
    fn mix(&self, combo: usize, freed: u64) -> f32 {
        let by_count = combo as f32 / self.count.max(1) as f32;
        let by_size = if self.total == 0 { by_count } else { freed as f32 / self.total as f32 };
        (0.4 * by_count + 0.6 * by_size).clamp(0.03, 1.0)
    }
}

/// The most the bar shows while the clean is still going: it fills only when it's really over.
pub const HOLD: f32 = 0.96;
/// Where the bar creeps towards once every tick has played and only the last of the work
/// (writing it down, tidying the Safety net) is left.
const LAST: f32 = 0.99;

/// What a step of the run does.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Play a tick, and fill the bar to this much.
    Tick(Tick, f32),
    /// No tick yet; the bar moves to this much.
    Bar(f32),
    /// Nothing to change.
    Idle,
}

/// The run as it plays: which tick is next and when it's due, how many things are really done,
/// and the bar on show. Stepped often (every few dozen milliseconds) with the time since the
/// run began.
#[derive(Debug, Clone)]
pub struct Pace {
    every: Duration,
    next: Duration,
    at: usize,
    real: usize,
    bar: f32,
    /// Since when, and from how full, the bar has been creeping while it waits.
    waiting: Option<(Duration, f32)>,
}

impl Pace {
    #[must_use]
    pub fn new(run: &Run) -> Self {
        let every = run.every();
        Self { every, next: every, at: 0, real: 0, bar: 0.03, waiting: None }
    }

    /// The clean has really done `n` things.
    pub fn done(&mut self, n: usize) {
        self.real = self.real.max(n);
    }

    /// How many ticks have played.
    #[must_use]
    pub fn played(&self) -> usize {
        self.at
    }

    /// What to show `now` (time since the run began).
    pub fn step(&mut self, run: &Run, now: Duration) -> Step {
        let over = self.at >= run.ticks();
        if !over && now < self.next {
            return Step::Idle;
        }
        if !over && self.real >= run.needs(self.at) {
            let Some(tick) = run.tick(self.at) else { return Step::Idle };
            self.bar = self.bar.max(run.fraction(self.at).min(HOLD));
            self.at += 1;
            // Keep the beat; after a wait, the held-back ticks follow at half of it.
            self.next = (self.next + self.every).max(now + self.every / 2);
            self.waiting = None;
            return Step::Tick(tick, self.bar);
        }
        // Waiting on the real clean: creep towards the next tick (or nearly full once they've
        // all played), a gap that halves after a second, is a tenth after nine, and so on, so
        // it always moves and never claims it's done.
        let target = if over { LAST } else { run.fraction(self.at).min(HOLD) }.max(self.bar);
        let (since, from) = *self.waiting.get_or_insert((now, self.bar));
        let waited = now.saturating_sub(since).as_secs_f32();
        let bar = target - (target - from) / (1.0 + waited);
        if (bar - self.bar).abs() < 1e-4 {
            return Step::Idle;
        }
        self.bar = bar;
        Step::Bar(bar)
    }
}

/// How far the results' count has got at `p` (0 to 1) of the way: fast, then easing in.
#[must_use]
pub fn count_up(p: f32) -> f32 {
    1.0 - (1.0 - p.clamp(0.0, 1.0)).powi(3)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(n: usize) -> Vec<(String, u64)> {
        (0..n).map(|i| (format!("thing {i}"), 10)).collect()
    }

    #[test]
    fn a_small_run_ticks_once_per_thing() {
        let run = Run::new(&items(3));
        assert_eq!(run.ticks(), 3);
        assert_eq!(run.length(), Duration::from_millis(1300));
        let last = run.tick(2).unwrap();
        assert_eq!((last.name.as_str(), last.combo, last.freed), ("thing 2", 3, 30));
        assert!(run.tick(3).is_none());
        assert!((run.fraction(2) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_big_run_samples_and_still_adds_up() {
        let run = Run::new(&items(1000));
        assert_eq!(run.ticks(), MAX_TICKS);
        assert_eq!(run.length(), Duration::from_millis(3400));
        let last = run.tick(MAX_TICKS - 1).unwrap();
        assert_eq!((last.combo, last.freed), (1000, 10_000));
        // It only goes up.
        assert!((1..MAX_TICKS).all(|k| run.fraction(k) >= run.fraction(k - 1)));
    }

    #[test]
    fn nothing_to_tick_is_an_empty_run() {
        let run = Run::new(&[]);
        assert_eq!(run.ticks(), 0);
        assert!(run.tick(0).is_none());
    }

    fn play(run: &Run, pace: &mut Pace, until: Duration) -> Vec<Step> {
        let mut out = Vec::new();
        let mut t = Duration::ZERO;
        while t <= until {
            match pace.step(run, t) {
                Step::Idle => {}
                s => out.push(s),
            }
            t += Duration::from_millis(50);
        }
        out
    }

    #[test]
    fn a_quick_clean_plays_at_the_beat_and_holds_short_of_full() {
        let run = Run::new(&items(3));
        let mut pace = Pace::new(&run);
        pace.done(3);
        let steps = play(&run, &mut pace, run.length());
        let ticks = steps.iter().filter(|s| matches!(s, Step::Tick(..))).count();
        assert_eq!(ticks, 3);
        assert_eq!(pace.played(), 3);
        // The last tick stops at HOLD; only the real end fills it.
        assert!(steps.iter().all(|s| match s {
            Step::Tick(_, f) | Step::Bar(f) => *f < 1.0,
            Step::Idle => true,
        }));
    }

    #[test]
    fn ticks_wait_for_the_real_clean() {
        let run = Run::new(&items(4));
        let mut pace = Pace::new(&run);
        pace.done(1);
        play(&run, &mut pace, Duration::from_secs(5));
        assert_eq!(pace.played(), 1, "only the thing that's done has ticked");
        pace.done(4);
        play(&run, &mut pace, Duration::from_secs(10));
        assert_eq!(pace.played(), 4);
    }

    #[test]
    fn a_slow_thing_creeps_on_and_never_fills() {
        // One big folder: no tick until it's moved, but the bar keeps going, slower and slower.
        let run = Run::new(&items(1));
        let mut pace = Pace::new(&run);
        let bars: Vec<f32> = play(&run, &mut pace, Duration::from_secs(60))
            .into_iter()
            .filter_map(|s| if let Step::Bar(f) = s { Some(f) } else { None })
            .collect();
        assert!(bars.windows(2).all(|w| w[1] >= w[0]), "it only goes up");
        let last = *bars.last().unwrap();
        assert!(last > 0.8 && last < HOLD, "{last}");
        let early = bars[20];
        assert!(early > 0.3 && early < 0.8, "{early}");
    }

    #[test]
    fn real_progress_fraction_adds_up() {
        let run = Run::new(&[("a".into(), 90), ("b".into(), 10)]);
        assert!((run.fraction_done(0) - 0.03).abs() < 1e-6);
        assert!((run.fraction_done(1) - (0.4 * 0.5 + 0.6 * 0.9)).abs() < 1e-6);
        assert!((run.fraction_done(2) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn the_count_eases_in() {
        assert!(count_up(0.0) < 1e-6);
        assert!(count_up(0.5) > 0.8);
        assert!((count_up(1.0) - 1.0).abs() < 1e-6);
    }
}
