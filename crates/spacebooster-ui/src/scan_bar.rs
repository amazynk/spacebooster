//! The scan's loading bar. Counting finished detectors leaves it parked for a long while on
//! the slow ones (duplicates, large files), so the bar shows time instead: it climbs fast,
//! then slows, keeps creeping, and never reaches the end until the scan does. Each finished
//! detector still nudges it on, so a quick scan looks quick.

use spacebooster_core::find::engine::Detector;

use crate::i18n::tr;

/// The highest the bar goes before the scan is done.
const CAP: f32 = 0.97;
/// Where the curve levels out, and how fast it gets there (seconds).
const LEVEL: f32 = 0.9;
const PACE: f32 = 6.0;
/// The slow creep on top, toward the cap, so it never looks stopped (seconds).
const CREEP: f32 = 60.0;

/// What the bar shows `secs` into the scan, with `real` (0 to 1) of the detectors done.
#[must_use]
pub fn shown(secs: f32, real: f32) -> f32 {
    let secs = secs.max(0.0);
    let time = LEVEL * (1.0 - (-secs / PACE).exp()) + (CAP - LEVEL) * (1.0 - (-secs / CREEP).exp());
    // Finished detectors take it part of the way to the cap.
    let nudged = time + (CAP - time).max(0.0) * real.clamp(0.0, 1.0) * 0.5;
    nudged.min(CAP)
}

/// The bar's state through one scan: it only goes up.
#[derive(Debug, Default, Clone, Copy)]
pub struct Bar {
    at: f32,
}

impl Bar {
    /// Move on to `secs` in, with `real` done; the fraction to show.
    pub fn tick(&mut self, secs: f32, real: f32) -> f32 {
        self.at = self.at.max(shown(secs, real));
        self.at
    }
}

/// How many pops the bar has earned by `fraction`: one per step of [`STEPS`].
pub const STEPS: f32 = 25.0;

#[must_use]
pub fn pops(fraction: f32) -> u32 {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "0 to 25")]
    let n = (fraction.clamp(0.0, 1.0) * STEPS).floor() as u32;
    n
}

/// The line over the bar: what's still being looked through, by name ("Still looking: Large
/// files and Developer tools"), so the wait says what it's waiting on.
#[must_use]
pub fn line(running: &[Detector]) -> String {
    let mut names: Vec<String> = Vec::new();
    for d in running {
        let n = name(*d);
        if !names.contains(&n) {
            names.push(n);
        }
    }
    match names.as_slice() {
        [] => tr!("Wrapping up…"),
        [one] => tr!("Still looking: {}", one),
        [one, two] => tr!("Still looking: {} and {}", one, two),
        [one, two, rest @ ..] => tr!("Still looking: {}, {} and {} more", one, two, rest.len()),
    }
}

/// What a detector looks through, as the line names it.
fn name(d: Detector) -> String {
    match d {
        Detector::Trash => tr!("Trash"),
        Detector::Downloads => tr!("Downloads"),
        Detector::Caches => tr!("App caches"),
        Detector::System => tr!("System junk"),
        Detector::Apps => tr!("Apps"),
        Detector::Files => tr!("Large files and duplicates"),
        Detector::Developer => tr!("Developer tools"),
        Detector::Simulators => tr!("Simulators"),
        Detector::Screenshots => tr!("Screenshots"),
        Detector::Backups => tr!("Phone backups"),
        Detector::Builds => tr!("Project builds"),
        Detector::Games => tr!("Games"),
        Detector::Models => tr!("AI models"),
        Detector::Containers => tr!("Containers"),
        Detector::Vms => tr!("Virtual machines"),
        Detector::Video => tr!("Video apps"),
        Detector::Photos => tr!("Photo apps"),
        Detector::Music => tr!("Music apps"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_climbs_fast_then_creeps_and_never_finishes_alone() {
        assert!(shown(0.0, 0.0) < 0.01);
        let five = shown(5.0, 0.0);
        let twelve = shown(12.0, 0.0);
        assert!((0.5..0.65).contains(&five), "{five}");
        assert!((0.75..0.9).contains(&twelve), "{twelve}");
        // Still moving after a minute, but short of the end.
        assert!(shown(61.0, 0.0) > shown(60.0, 0.0));
        assert!(shown(10_000.0, 1.0) <= CAP);
    }

    #[test]
    fn finished_detectors_push_it_on() {
        assert!(shown(2.0, 0.8) > shown(2.0, 0.0));
    }

    #[test]
    fn it_never_goes_back() {
        let mut bar = Bar::default();
        let a = bar.tick(10.0, 0.9);
        // Time went on but the push from the detectors is smaller (more were found).
        let b = bar.tick(10.1, 0.1);
        assert!(b >= a);
    }

    #[test]
    fn pops_come_one_per_step() {
        assert_eq!(pops(0.0), 0);
        assert_eq!(pops(0.5), 12);
        assert_eq!(pops(1.0), 25);
    }

    #[test]
    fn the_line_names_what_is_still_running() {
        assert_eq!(line(&[]), "Wrapping up…");
        assert_eq!(line(&[Detector::Files]), "Still looking: Large files and duplicates");
        assert_eq!(
            line(&[Detector::Files, Detector::Developer]),
            "Still looking: Large files and duplicates and Developer tools"
        );
        assert_eq!(
            line(&[Detector::Caches, Detector::Builds, Detector::Files, Detector::Developer]),
            "Still looking: App caches, Project builds and 2 more"
        );
    }
}
