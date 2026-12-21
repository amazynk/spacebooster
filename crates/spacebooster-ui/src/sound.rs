//! Sound effects (the Arcade design, `prototype/arcade.html`): every sound is synthesised, so
//! there are no files to ship. A sound is a few short tones and noise bursts with a soft attack,
//! some with a short echo, rendered into samples here and mixed on the default output by a
//! player thread ([`Player`], with the `sound` feature).
//!
//! Nothing opens an audio device until the app turns sound on ([`Sound::enable`]), so tests and
//! the demo stay silent. The UI thread never waits on audio: the device opens, and each sound
//! is rendered, on the player's thread; a sound asked for before the device is ready is dropped.

use std::{cell::RefCell, f32::consts::TAU};

/// One sound, as the design names them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sfx {
    /// Switching screens.
    Nav,
    /// A switch or chip, on or off.
    Toggle(bool),
    /// Something into the bag, or out of it.
    Pick,
    Unpick,
    /// Safe picks land in the bag.
    Coin,
    /// The n-th step of the scan's loading bar: a soft pop, a little higher each time.
    Found(u32),
    /// A mission turned up while scanning: brighter than the pops.
    Mission,
    /// The scan finished.
    Scanned,
    /// Holding Clean, 0 to 1.
    Hold(f32),
    /// Let go too early.
    Nope,
    /// The clean starts.
    Whoosh,
    /// The n-th thing cleaned in the cleaning run: a click, rising with the combo.
    Tick(u32),
    /// The freed amount counting up on the results.
    Count,
    /// The n-th star on the results.
    Star(u32),
    Win,
    Level,
    Trophy,
    /// Things come back from the Safety net.
    Restore,
    /// Deleted for good.
    Purge,
    /// A dialog opens.
    Sheet,
    /// Capy's jetpack warming up (the onboarding's rumble before lift-off).
    Rumble,
    /// Capy lifts off: a rising whoosh.
    Liftoff,
    /// Capy lands: a soft thump.
    Land,
    /// A speech bubble or a held thing pops in.
    Pop,
    /// Capy settles into the logo: a little sparkle.
    Arrive,
}

#[derive(Debug, Clone, Copy)]
enum Wave {
    Sine,
    Triangle,
    Square,
}

/// A tone: frequency, length, wave, loudness, start, a slide to `f * slide` (0 for none), and
/// whether it goes through the echo.
#[derive(Debug, Clone, Copy)]
struct Tone {
    f: f32,
    t: f32,
    wave: Wave,
    vol: f32,
    when: f32,
    slide: f32,
    wet: bool,
}

/// A burst of noise through a band-pass that sweeps `from` → `to` Hz.
#[derive(Debug, Clone, Copy)]
struct Noise {
    t: f32,
    vol: f32,
    when: f32,
    from: f32,
    to: f32,
}

const fn tone(f: f32, t: f32, wave: Wave, vol: f32) -> Tone {
    Tone { f, t, wave, vol, when: 0.0, slide: 0.0, wet: false }
}

/// Notes `fs` one after another, `step` apart.
fn arp(fs: &[f32], step: f32, t: f32, wave: Wave, vol: f32, wet: bool) -> Vec<Tone> {
    fs.iter()
        .zip(0u16..)
        .map(|(f, i)| Tone { when: f32::from(i) * step, wet, ..tone(*f, t, wave, vol) })
        .collect()
}

/// What a sound is made of.
fn parts(sfx: Sfx) -> (Vec<Tone>, Vec<Noise>) {
    use Wave::{Sine, Square, Triangle};
    let none = Vec::new;
    #[expect(clippy::cast_precision_loss, reason = "small counts")]
    match sfx {
        Sfx::Nav => (vec![tone(1240.0, 0.035, Sine, 0.025)], none()),
        Sfx::Toggle(on) => (
            vec![Tone {
                slide: if on { 1.2 } else { 0.85 },
                ..tone(if on { 880.0 } else { 620.0 }, 0.06, Triangle, 0.035)
            }],
            none(),
        ),
        Sfx::Pick => (
            vec![
                Tone { slide: 1.35, ..tone(660.0, 0.09, Triangle, 0.05) },
                Tone { when: 0.03, ..tone(1320.0, 0.05, Sine, 0.015) },
            ],
            none(),
        ),
        Sfx::Unpick => (vec![Tone { slide: 0.7, ..tone(520.0, 0.09, Triangle, 0.04) }], none()),
        Sfx::Coin => (arp(&[1568.0, 2093.0], 0.05, 0.08, Square, 0.018, false), none()),
        Sfx::Found(i) => (vec![tone(520.0 + i.min(40) as f32 * 22.0, 0.06, Sine, 0.035)], none()),
        Sfx::Mission => (
            vec![
                Tone { slide: 1.25, ..tone(988.0, 0.08, Triangle, 0.04) },
                Tone { when: 0.05, wet: true, ..tone(1976.0, 0.09, Sine, 0.02) },
            ],
            none(),
        ),
        Sfx::Scanned => {
            (arp(&[523.0, 659.0, 784.0, 1047.0, 1319.0], 0.07, 0.18, Triangle, 0.045, true), none())
        }
        Sfx::Hold(p) => (vec![tone(220.0 + p.clamp(0.0, 1.0) * 500.0, 0.06, Sine, 0.03)], none()),
        Sfx::Nope => (
            vec![
                Tone { slide: 0.8, ..tone(196.0, 0.12, Square, 0.02) },
                Tone { slide: 0.8, when: 0.09, ..tone(185.0, 0.12, Square, 0.02) },
            ],
            none(),
        ),
        Sfx::Whoosh => (Vec::new(), vec![Noise { t: 0.35, vol: 0.06, when: 0.0, from: 600.0, to: 3200.0 }]),
        Sfx::Tick(i) => (
            vec![tone(440.0 * 1.05_f32.powi(i.min(28).cast_signed()), 0.06, Square, 0.02)],
            vec![Noise { t: 0.03, vol: 0.02, when: 0.0, from: 4000.0, to: 2500.0 }],
        ),
        Sfx::Count => (vec![tone(1800.0, 0.02, Square, 0.008)], none()),
        Sfx::Star(i) => {
            let f = [784.0, 988.0, 1319.0][(i as usize).min(2)];
            (vec![Tone { wet: true, ..tone(f, 0.3, Triangle, 0.06) }], none())
        }
        Sfx::Win => (arp(&[523.0, 659.0, 784.0, 1047.0], 0.09, 0.22, Triangle, 0.05, true), none()),
        Sfx::Level => {
            let mut t = arp(&[659.0, 784.0, 988.0, 1319.0, 1568.0], 0.08, 0.22, Square, 0.026, true);
            t.push(Tone { when: 0.42, wet: true, ..tone(2093.0, 0.5, Triangle, 0.04) });
            (t, none())
        }
        Sfx::Trophy => (arp(&[880.0, 1175.0, 1760.0], 0.1, 0.2, Triangle, 0.05, true), none()),
        Sfx::Restore => (arp(&[392.0, 523.0, 659.0], 0.06, 0.14, Sine, 0.05, true), none()),
        Sfx::Purge => (
            vec![Tone { slide: 0.5, ..tone(110.0, 0.25, Sine, 0.07) }],
            vec![Noise { t: 0.22, vol: 0.07, when: 0.0, from: 900.0, to: 120.0 }],
        ),
        Sfx::Sheet => (vec![Tone { slide: 1.1, ..tone(740.0, 0.1, Sine, 0.035) }], none()),
        Sfx::Rumble => (
            vec![Tone { slide: 1.4, ..tone(70.0, 0.28, Triangle, 0.05) }],
            vec![Noise { t: 0.28, vol: 0.045, when: 0.0, from: 90.0, to: 260.0 }],
        ),
        Sfx::Liftoff => (
            vec![Tone { slide: 2.4, ..tone(160.0, 0.5, Sine, 0.04) }],
            vec![Noise { t: 0.6, vol: 0.06, when: 0.0, from: 300.0, to: 2600.0 }],
        ),
        Sfx::Land => (
            vec![Tone { slide: 0.55, ..tone(150.0, 0.14, Sine, 0.07) }],
            vec![Noise { t: 0.09, vol: 0.035, when: 0.0, from: 500.0, to: 150.0 }],
        ),
        Sfx::Pop => (
            vec![
                Tone { slide: 1.6, ..tone(620.0, 0.07, Sine, 0.045) },
                Tone { when: 0.03, ..tone(1240.0, 0.04, Sine, 0.012) },
            ],
            none(),
        ),
        Sfx::Arrive => (arp(&[1319.0, 1760.0, 2637.0], 0.06, 0.18, Sine, 0.035, true), none()),
    }
}

/// The echo: 110 ms, fed back at 22 %, mixed in at 18 %.
const ECHO_DELAY: f32 = 0.11;
const ECHO_FEEDBACK: f32 = 0.22;
const ECHO_WET: f32 = 0.18;
/// How long the echo rings on after a wet sound.
const ECHO_TAIL: f32 = 0.5;

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "sample counts"
)]
fn samples(seconds: f32, rate: u32) -> usize {
    (seconds.max(0.0) * rate as f32) as usize
}

/// The `PolyBLEP` correction near a step at phase 0, for a phase advancing `dt` per sample.
fn blep(phase: f32, dt: f32) -> f32 {
    if phase < dt {
        let x = phase / dt;
        2.0 * x - x * x - 1.0
    } else if phase > 1.0 - dt {
        let x = (phase - 1.0) / dt;
        x * x + 2.0 * x + 1.0
    } else {
        0.0
    }
}

/// A sound as mono samples at `rate`, before the volume.
#[must_use]
#[expect(clippy::cast_precision_loss, reason = "sample positions")]
pub fn render(sfx: Sfx, rate: u32) -> Vec<f32> {
    let (tones, noises) = parts(sfx);
    let wet_any = tones.iter().any(|t| t.wet);
    let end = tones
        .iter()
        .map(|t| t.when + t.t + 0.03)
        .chain(noises.iter().map(|n| n.when + n.t))
        .fold(0.0, f32::max)
        + if wet_any { ECHO_TAIL } else { 0.0 };
    let mut dry = vec![0.0_f32; samples(end, rate)];
    let mut wet = vec![0.0_f32; dry.len()];
    let hz = rate as f32;
    for t in &tones {
        let (start, len) = (samples(t.when, rate), samples(t.t, rate).max(1));
        let mut phase = 0.0_f32;
        for k in 0..len {
            let Some(i) = start.checked_add(k).filter(|i| *i < dry.len()) else { break };
            let pos = k as f32 / len as f32;
            // Exponential slide, as WebAudio's exponentialRamp.
            let f = if t.slide > 0.0 { t.f * t.slide.powf(pos) } else { t.f };
            phase = (phase + f / hz).fract();
            let s = match t.wave {
                Wave::Sine => (phase * TAU).sin(),
                Wave::Triangle => 1.0 - 4.0 * (phase - 0.5).abs(),
                // Band-limited (PolyBLEP), so it doesn't buzz the way a bare step does.
                Wave::Square => {
                    let dt = (f / hz).min(0.5);
                    let naive = if phase < 0.5 { 1.0 } else { -1.0 };
                    naive + blep(phase, dt) - blep((phase + 0.5).fract(), dt)
                }
            };
            // 8 ms attack, then (as WebAudio's ramps, one after the other) an exponential fall
            // from full to silence by the end.
            let rise = (0.008 * hz).min(len as f32 * 0.5);
            let env = if (k as f32) < rise {
                k as f32 / rise
            } else {
                (1e-4_f32 / t.vol).powf((k as f32 - rise) / (len as f32 - rise).max(1.0))
            };
            let v = s * t.vol * env;
            dry[i] += v;
            if t.wet {
                wet[i] += v;
            }
        }
    }
    let mut seed = 0x9E37_79B9_u32;
    for n in &noises {
        let (start, len) = (samples(n.when, rate), samples(n.t, rate).max(1));
        let (mut z1, mut z2) = (0.0_f32, 0.0_f32);
        for k in 0..len {
            let Some(i) = start.checked_add(k).filter(|i| *i < dry.len()) else { break };
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let white = (seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
            let pos = k as f32 / len as f32;
            // A state-variable band-pass, Q 1.4, sweeping exponentially.
            let f = n.from * (n.to / n.from).powf(pos);
            let g = (std::f32::consts::PI * f / hz).tan().min(1.5);
            let q = 1.0 / 1.4;
            let hp = (white - z2 - (q + g) * z1) / (1.0 + g * (q + g));
            let bp = g * hp + z1;
            let lp = g * bp + z2;
            z1 = g * hp + bp;
            z2 = g * bp + lp;
            dry[i] += bp * n.vol * (1.0 - pos);
        }
    }
    if wet_any {
        let d = samples(ECHO_DELAY, rate).max(1);
        let mut line = vec![0.0_f32; d];
        for (i, s) in dry.iter_mut().enumerate() {
            let echoed = line[i % d];
            line[i % d] = wet[i] + echoed * ECHO_FEEDBACK;
            *s += echoed * ECHO_WET;
        }
    }
    dry
}

/// The three volumes Settings offers, as a share of [`PEAK`].
pub const VOLUMES: [f32; 3] = [0.5, 0.75, 1.0];

/// How loud every sound peaks at the loudest volume. The design's levels (a browser's) were
/// barely audible on a real output, and its faint ones (the count, the ticks) all but lost,
/// so every sound is brought to the same big peak; the player's soft limit keeps a pile-up
/// of sounds from clipping.
pub const PEAK: f32 = 0.7;

/// A rendered sound brought to `volume` (from [`VOLUMES`]) of [`PEAK`].
#[must_use]
pub fn loud(mut samples: Vec<f32>, volume: f32) -> Vec<f32> {
    let peak = samples.iter().fold(0.0_f32, |m, x| m.max(x.abs()));
    if peak > 0.0 {
        let gain = PEAK * volume / peak;
        for s in &mut samples {
            *s *= gain;
        }
    }
    samples
}

/// The app's sounds: off until [`Sound::enable`], and silent while the user has them off.
#[derive(Debug, Default)]
pub struct Sound {
    on: bool,
    volume: f32,
    player: RefCell<Option<Player>>,
}

impl Sound {
    /// Let sounds play on the default output (the real app; tests and the demo never call it).
    pub fn enable(&mut self) {
        self.on = true;
    }

    /// The user's choice: on or off, and the volume (an index into [`VOLUMES`]). With sound on,
    /// the device starts opening now, in the background, so the first sound is ready in time.
    pub fn set(&mut self, on: bool, volume: usize) {
        self.volume = if on { VOLUMES.get(volume).copied().unwrap_or(VOLUMES[1]) } else { 0.0 };
        if self.on && self.volume > 0.0 {
            self.player();
        }
    }

    pub fn play(&self, sfx: Sfx) {
        if !self.on || self.volume <= 0.0 {
            return;
        }
        self.player();
        if let Some(p) = self.player.borrow().as_ref() {
            p.play(sfx, self.volume);
        }
    }

    /// Start the player once (it returns at once; the device opens on its thread).
    fn player(&self) {
        let mut player = self.player.borrow_mut();
        if player.is_none() {
            *player = Player::start();
        }
    }
}

#[cfg(feature = "sound")]
pub use output::Player;

#[cfg(not(feature = "sound"))]
#[derive(Debug)]
pub struct Player;

#[cfg(not(feature = "sound"))]
impl Player {
    fn start() -> Option<Self> {
        None
    }

    fn play(&self, _: Sfx, _: f32) {}
}

#[cfg(feature = "sound")]
mod output {
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    use super::{Sfx, render};

    /// New sounds, on their way to the audio thread.
    type Queue = mpsc::Receiver<Vec<f32>>;

    /// A sound older than this when the player gets to it (the device was still opening) is
    /// dropped rather than played late.
    const STALE: Duration = Duration::from_millis(150);

    /// Plays sounds on the default output. Opening the device can take seconds, so it happens on
    /// the player's own thread, which also keeps the stream (it can't move between threads on
    /// every platform) and renders each sound: asking for one never waits.
    #[derive(Debug)]
    pub struct Player {
        asks: mpsc::Sender<(Sfx, f32, Instant)>,
    }

    impl Player {
        pub(super) fn start() -> Option<Self> {
            let (asks, inbox) = mpsc::channel::<(Sfx, f32, Instant)>();
            thread::Builder::new()
                .name("sound".into())
                .spawn(move || {
                    let (voices, queue) = mpsc::channel();
                    let Some((stream, rate)) = open(queue) else { return };
                    // Until the player goes (and its sender with it).
                    while let Ok((sfx, volume, asked)) = inbox.recv() {
                        if asked.elapsed() < STALE {
                            let _ = voices.send(super::loud(render(sfx, rate), volume));
                        }
                    }
                    drop(stream);
                })
                .ok()?;
            Some(Self { asks })
        }

        pub(super) fn play(&self, sfx: Sfx, volume: f32) {
            let _ = self.asks.send((sfx, volume, Instant::now()));
        }
    }

    fn open(queue: Queue) -> Option<(cpal::Stream, u32)> {
        let device = cpal::default_host().default_output_device()?;
        let config = device.default_output_config().ok()?;
        let rate = config.sample_rate();
        let channels = usize::from(config.channels()).max(1);
        if config.sample_format() != cpal::SampleFormat::F32 {
            return None;
        }
        let mut v: Vec<(Vec<f32>, usize)> = Vec::new();
        let stream = device
            .build_output_stream(
                &config.into(),
                move |out: &mut [f32], _| {
                    // What's sounding: each sound's samples and how far it has got. New ones
                    // come down the queue, which never blocks (a lock here was a dropout).
                    while let Ok(samples) = queue.try_recv() {
                        // A burst of the same sound (ticks) shouldn't pile up without end.
                        if v.len() < 24 {
                            v.push((samples, 0));
                        }
                    }
                    for frame in out.chunks_mut(channels) {
                        let mut s = 0.0;
                        for (samples, at) in &mut v {
                            if let Some(x) = samples.get(*at) {
                                s += x;
                                *at += 1;
                            }
                        }
                        // A soft limit rather than a hard clip when many sounds stack up.
                        frame.fill(s.tanh());
                    }
                    v.retain(|(samples, at)| *at < samples.len());
                },
                |_| {},
                None,
            )
            .ok()?;
        stream.play().ok()?;
        Some((stream, rate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Sfx; 25] = [
        Sfx::Nav,
        Sfx::Toggle(true),
        Sfx::Pick,
        Sfx::Unpick,
        Sfx::Coin,
        Sfx::Found(3),
        Sfx::Scanned,
        Sfx::Hold(0.5),
        Sfx::Nope,
        Sfx::Whoosh,
        Sfx::Star(2),
        Sfx::Win,
        Sfx::Level,
        Sfx::Trophy,
        Sfx::Restore,
        Sfx::Purge,
        Sfx::Sheet,
        Sfx::Rumble,
        Sfx::Liftoff,
        Sfx::Land,
        Sfx::Pop,
        Sfx::Arrive,
        Sfx::Mission,
        Sfx::Tick(5),
        Sfx::Count,
    ];

    #[test]
    fn every_sound_is_as_big_as_the_next() {
        for sfx in ALL {
            let s = loud(render(sfx, 48_000), VOLUMES[1]);
            let peak = s.iter().fold(0.0_f32, |m, x| m.max(x.abs()));
            assert!((peak - PEAK * VOLUMES[1]).abs() < 1e-4, "{sfx:?} peaks at {peak}");
        }
    }

    #[test]
    fn squares_are_band_limited() {
        // A bare square jumps by twice its height in one sample; a band-limited one doesn't.
        let s = render(Sfx::Count, 48_000);
        let peak = s.iter().fold(0.0_f32, |m, x| m.max(x.abs()));
        let jump = s.windows(2).fold(0.0_f32, |m, w| m.max((w[1] - w[0]).abs()));
        assert!(jump < 1.6 * peak, "jump {jump}, peak {peak}");
    }

    #[test]
    fn every_sound_is_short_audible_and_never_clips() {
        for sfx in ALL {
            let s = render(sfx, 48_000);
            assert!(!s.is_empty(), "{sfx:?}");
            assert!(s.len() < 48_000 * 2, "{sfx:?} runs on");
            let peak = s.iter().fold(0.0_f32, |m, x| m.max(x.abs()));
            assert!(peak > 0.005, "{sfx:?} is silent");
            assert!(peak < 0.5, "{sfx:?} peaks at {peak}");
            assert!(s.iter().all(|x| x.is_finite()), "{sfx:?}");
        }
    }

    #[test]
    fn sounds_start_and_end_quietly() {
        for sfx in ALL {
            let s = render(sfx, 48_000);
            assert!(s[0].abs() < 0.01, "{sfx:?} clicks in");
            assert!(s[s.len() - 1].abs() < 0.01, "{sfx:?} clicks out");
        }
    }

    #[test]
    fn the_echo_rings_on_after_a_wet_sound() {
        let rate = 48_000;
        let star = render(Sfx::Star(0), rate);
        let after = samples(0.33 + 0.05, rate);
        assert!(star[after..].iter().any(|x| x.abs() > 1e-4), "no echo tail");
    }

    /// Opens the default output and plays the win: run by hand on a machine with speakers
    /// (`cargo test -p spacebooster-ui sound -- --ignored`).
    #[test]
    #[ignore = "needs an audio device"]
    #[cfg(feature = "sound")]
    fn plays_on_this_machine() {
        let player = Player::start().expect("the sound thread starts");
        // Give the device time to open, or the sound is dropped as stale.
        std::thread::sleep(std::time::Duration::from_millis(1_500));
        player.play(Sfx::Win, VOLUMES[0]);
        std::thread::sleep(std::time::Duration::from_millis(900));
    }

    #[test]
    fn sound_is_off_until_enabled() {
        let mut s = Sound::default();
        s.set(true, 1);
        s.play(Sfx::Nav);
        assert!(s.player.borrow().is_none(), "no device opened");
    }
}
