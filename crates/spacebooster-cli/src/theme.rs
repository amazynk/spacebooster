//! Colour palette, banner (animated), and small formatting helpers.

use std::{
    io::{IsTerminal, Write, stdout},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::sleep,
    time::Duration,
};

use crossterm::{cursor, execute, terminal};
use owo_colors::{OwoColorize, Style};
use spacebooster_core::models::RiskLevel;

/// Set by the scan thread when the scan finishes. The banner animation
/// polls this between phases and, if it's tripped, fast-forwards to the
/// final settled logo so a 200 ms scan isn't gated by a 1.8 s splash.
///
/// "Banner length adapts to scan length" without us having to *predict*
/// anything: small disk → fast scan → short banner. Large disk → slow
/// scan → animation plays out fully, because by the time it ends the
/// user has been looking at it for less time than the scan needs anyway.
static BANNER_EARLY_EXIT: AtomicBool = AtomicBool::new(false);

/// Called by the scan thread once its work is done.
pub(crate) fn signal_banner_early_exit() {
    BANNER_EARLY_EXIT.store(true, Ordering::Relaxed);
}

fn check_banner_early_exit() -> bool {
    BANNER_EARLY_EXIT.load(Ordering::Relaxed)
}

/// Reset the flag — `banner()` calls this on entry so a previous run's
/// signal doesn't bleed into a subsequent invocation.
fn reset_banner_early_exit() {
    BANNER_EARLY_EXIT.store(false, Ordering::Relaxed);
}

/// Set by `--no-color` (and by an inherited `NO_COLOR`) before anything is drawn. Stands in for
/// the `NO_COLOR=1` the command line used to put into its own environment, which is `unsafe`
/// since Rust 2024. Children still get `NO_COLOR=1` through `spacebooster_core::proc::command`.
static NO_COLOR_FORCED: AtomicBool = AtomicBool::new(false);

/// Turn colour and the banner animation off for the rest of the process, in this crate, in
/// the terminal libraries and for child processes.
pub(crate) fn force_no_color() {
    NO_COLOR_FORCED.store(true, Ordering::Relaxed);
    spacebooster_core::proc::set_no_color();
    owo_colors::set_override(false);
    // crossterm (and ratatui on top of it) reads `NO_COLOR` from the environment itself.
    crossterm::style::force_color_output(false);
}

/// `NO_COLOR` is in effect: set in the environment (<https://no-color.org>) or by
/// [`force_no_color`].
fn no_color() -> bool {
    NO_COLOR_FORCED.load(Ordering::Relaxed) || std::env::var_os("NO_COLOR").is_some()
}

/// Runtime "should we colour output?" check. Returns `false` when:
///   - `NO_COLOR` env var is set (<https://no-color.org>)
///   - `--no-color` CLI flag was passed (see [`force_no_color`])
///
/// Cached on first call. Theme helpers consult this to fall back to
/// plain text. Note: this only covers explicitly-styled output going
/// through these helpers — direct `.bright_X()` calls elsewhere in the
/// crate still emit ANSI. Users who need 100 % plain output should pipe
/// through `sed 's/\x1b\[[0-9;]*m//g'`.
pub(crate) fn color_enabled() -> bool {
    static FLAG: OnceLock<bool> = OnceLock::new();
    *FLAG.get_or_init(|| !no_color())
}

/// Terminal background hint. We need this because the default palette
/// (`bright_white`, `bright_yellow`…) is calibrated for dark terminals
/// and becomes washed out / unreadable against a light background.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum TermBg {
    Dark,
    Light,
}

/// Detect the terminal background once and cache the answer. Order:
///   1. `SPACEBOOSTER_THEME=light|dark` — explicit user override.
///   2. `COLORFGBG` — rxvt-style env var some terminals (konsole,
///      urxvt, terminator, gnome-terminal under certain configs) set.
///      Format is `fg;bg` or `fg;default;bg`; bg ∈ {7, 15} is light.
///   3. Fall back to Dark — the safer default since the bright_* palette
///      we ship is visibly degraded but still legible on dark, whereas
///      misclassifying dark→light makes everything look washed out.
pub(crate) fn term_bg() -> TermBg {
    static BG: OnceLock<TermBg> = OnceLock::new();
    *BG.get_or_init(detect_term_bg)
}

fn detect_term_bg() -> TermBg {
    if let Ok(v) = std::env::var("SPACEBOOSTER_THEME") {
        match v.trim().to_ascii_lowercase().as_str() {
            "light" => return TermBg::Light,
            "dark" => return TermBg::Dark,
            _ => {}
        }
    }
    if let Ok(v) = std::env::var("COLORFGBG") {
        // Last semicolon-separated field is the bg index.
        if let Some(bg) = v.split(';').next_back()
            && let Ok(n) = bg.trim().parse::<u32>()
        {
            // ANSI palette: low colours (0–6) are dark, 7 is light
            // grey, 8–14 are bright variants of dark, 15 is white.
            if matches!(n, 7 | 15) {
                return TermBg::Light;
            }
        }
    }
    TermBg::Dark
}

/// Returns true when the detected terminal background is light. Helpers
/// downstream switch from `bright_white` / `bright_yellow` (unreadable on
/// white) to black / dark-yellow variants.
pub(crate) fn is_light_bg() -> bool {
    term_bg() == TermBg::Light
}

// ───────────────────────── palette helpers ─────────────────────────
//
// Every visible UI string should route through one of these so the
// dark/light switch happens in exactly one place. Each helper falls
// through to the plain text when `color_enabled()` is false (NO_COLOR
// / --no-color), so callers don't have to keep guarding.

/// Strong title / heading — the most emphasized text. Dark: bright
/// white + bold + underline (the "this is the section header" look).
/// Light: black + bold + underline (bright white is invisible on
/// white).
pub(crate) fn palette_heading(s: &str) -> String {
    if !color_enabled() {
        return s.to_string();
    }
    if is_light_bg() {
        s.black().bold().underline().to_string()
    } else {
        s.bright_white().bold().underline().to_string()
    }
}

/// Primary body / value text. Dark: `bright_white`. Light: black.
pub(crate) fn palette_body(s: &str) -> String {
    if !color_enabled() {
        return s.to_string();
    }
    if is_light_bg() { s.black().to_string() } else { s.bright_white().to_string() }
}

/// Secondary / muted / hint text. Dark: `bright_black` (renders as
/// gray). Light: `bright_black` still maps to a darker gray in most
/// light themes, so leave it — the issue we're fixing is `bright_white`
/// becoming invisible, not the muted role.
pub(crate) fn palette_muted(s: &str) -> String {
    if !color_enabled() {
        return s.to_string();
    }
    s.bright_black().to_string()
}

/// Warning / "look at this" text. Dark: `bright_yellow`. Light:
/// `bright_yellow` on white is unreadable, so use the darker yellow
/// (color 3) which still has the warning semantics.
pub(crate) fn palette_warn(s: &str) -> String {
    if !color_enabled() {
        return s.to_string();
    }
    if is_light_bg() { s.yellow().bold().to_string() } else { s.bright_yellow().bold().to_string() }
}

/// Highlight background (used for the picker's active row). Dark:
/// `bright_white` on blue. Light: white on blue still works because the
/// blue background carries the contrast; we just drop the brightness
/// boost on the foreground for consistency.
pub(crate) fn palette_highlight(s: &str) -> String {
    if !color_enabled() {
        return s.to_string();
    }
    if is_light_bg() {
        s.white().on_blue().bold().to_string()
    } else {
        s.bright_white().on_blue().bold().to_string()
    }
}

/// Print the splash banner. Animates an ASCII "SPACE → BOOSTER → SPACEBOOSTER"
/// sequence when stdout is a wide-enough TTY; otherwise drops to the static
/// banner so piped output (CI, `| less`, etc.) stays clean.
///
/// Width-aware behaviour:
///   - term ≥ `COMBINED_W` + `LEFT_PAD`: full SPACE → BOOSTER → SPACEBOOSTER.
///   - term ≥ `BOOSTER_W` + `LEFT_PAD`: animate SPACE → BOOSTER, hold BOOSTER as final.
///   - term ≥ `SPACE_W` + `LEFT_PAD`: animate SPACE alone, hold it.
///   - smaller: plain text fallback.
///
/// Opt out at runtime with `SPACEBOOSTER_NO_ANIMATE=1` or the existing
/// `--no-banner` flag (which skips this whole function).
pub(crate) fn banner() {
    // Reset the "scan finished, skip to the end" flag so it doesn't
    // carry over from a previous run.
    reset_banner_early_exit();

    let interactive =
        stdout().is_terminal() && std::env::var_os("SPACEBOOSTER_NO_ANIMATE").is_none() && !no_color();
    let term_w = terminal::size().map_or(0, |(w, _)| w as usize);

    // Bars are no longer printed standalone — they're stitched onto
    // each mode's art as the first and last row inside `animated()`
    // and `static_art()`, so they participate in the same wave-front
    // sweep as the rest of the logo. See `frame_with_bars`.

    let logo_w = if interactive {
        animated(term_w)
    } else {
        static_art();
        COMBINED_W
    };

    print_title(logo_w, term_w);
}

/// One-line title under the rendered logo. Left-aligned with `LEFT_PAD`
/// so it sits flush with the logo's left edge. Includes a permanent
/// `by https://zynk.it` credit alongside the version, and a *rotating*
/// subtitle so every run feels a little less identical.
fn print_title(_logo_w: usize, _term_w: usize) {
    let subtitle = random_subtitle();
    if !color_enabled() {
        println!(
            "{}{} v{} by https://zynk.it  ·  {}",
            LEFT_PAD,
            spacebooster_core::APP_NAME,
            spacebooster_core::APP_VERSION,
            subtitle
        );
        return;
    }
    println!(
        "{}{} {} {} {}  {}  {}",
        LEFT_PAD,
        spacebooster_core::APP_NAME.bright_white().bold(),
        format!("v{}", spacebooster_core::APP_VERSION).bright_black(),
        "by".bright_black(),
        "https://zynk.it".bright_cyan().underline(),
        "·".bright_black(),
        format!("⚡ {subtitle} ⚡").bright_yellow().italic()
    );
}

/// Pool of one-line subtitles. With humor on we rotate among the
/// dry asides; humor off pins to `APP_TAGLINE` for stable CI output.
fn random_subtitle() -> &'static str {
    const SUBTITLES: &[&str] = &[
        spacebooster_core::APP_TAGLINE, // "cleaner on steroids"
        "the disk you didn't know you had",
        "hated by cloud-storage providers since 2026",
        "your hard drive's therapist",
        "now with 30% less hoarding",
        "professional-grade regret reclamation",
        "modern computing was a mistake — let's at least tidy up",
        "smaller is the new bigger",
        "in space, no one can hear your fan spin up",
        "today's caches are tomorrow's free space",
        "battle-tested against deadlines",
    ];
    if !spacebooster_core::humor::enabled() {
        return spacebooster_core::APP_TAGLINE;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as usize);
    SUBTITLES[nanos % SUBTITLES.len()]
}

/// Width of the left-side indent used by the animation. Same indent
/// everywhere so the art aligns with the rest of the report.
const LEFT_PAD: &str = "  ";

// ───────────────────────── ASCII art ─────────────────────────

const SPACE_ART: &[&str] = &[
    "███████╗██████╗  █████╗  ██████╗███████╗",
    "██╔════╝██╔══██╗██╔══██╗██╔════╝██╔════╝",
    "███████╗██████╔╝███████║██║     █████╗  ",
    "╚════██║██╔═══╝ ██╔══██║██║     ██╔══╝  ",
    "███████║██║     ██║  ██║╚██████╗███████╗",
    "╚══════╝╚═╝     ╚═╝  ╚═╝ ╚═════╝╚══════╝",
];

const BOOSTER_ART: &[&str] = &[
    "██████╗  ██████╗  ██████╗ ███████╗████████╗███████╗██████╗ ",
    "██╔══██╗██╔═══██╗██╔═══██╗██╔════╝╚══██╔══╝██╔════╝██╔══██╗",
    "██████╔╝██║   ██║██║   ██║███████╗   ██║   █████╗  ██████╔╝",
    "██╔══██╗██║   ██║██║   ██║╚════██║   ██║   ██╔══╝  ██╔══██╗",
    "██████╔╝╚██████╔╝╚██████╔╝███████║   ██║   ███████╗██║  ██║",
    "╚═════╝  ╚═════╝  ╚═════╝ ╚══════╝   ╚═╝   ╚══════╝╚═╝  ╚═╝",
];

const COMBINED_ART: &[&str] = &[
    "███████╗██████╗  █████╗  ██████╗███████╗██████╗  ██████╗  ██████╗ ███████╗████████╗███████╗██████╗ ",
    "██╔════╝██╔══██╗██╔══██╗██╔════╝██╔════╝██╔══██╗██╔═══██╗██╔═══██╗██╔════╝╚══██╔══╝██╔════╝██╔══██╗",
    "███████╗██████╔╝███████║██║     █████╗  ██████╔╝██║   ██║██║   ██║███████╗   ██║   █████╗  ██████╔╝",
    "╚════██║██╔═══╝ ██╔══██║██║     ██╔══╝  ██╔══██╗██║   ██║██║   ██║╚════██║   ██║   ██╔══╝  ██╔══██╗",
    "███████║██║     ██║  ██║╚██████╗███████╗██████╔╝╚██████╔╝╚██████╔╝███████║   ██║   ███████╗██║  ██║",
    "╚══════╝╚═╝     ╚═╝  ╚═╝ ╚═════╝╚══════╝╚═════╝  ╚═════╝  ╚═════╝ ╚══════╝   ╚═╝   ╚══════╝╚═╝  ╚═╝",
];

const SPACE_W: usize = 40;
const BOOSTER_W: usize = 58;
const COMBINED_W: usize = 99;
const ART_H: usize = 6;
/// Height of the bar-framed art block: `ART_H` plus one row each
/// for the top and bottom bars.
const FRAMED_H: usize = ART_H + 2;

/// Stitch a top + bottom bar (`━`-repeats sized to `width + 1`)
/// onto an art array. The owned `Vec<String>` is needed because the
/// bar width depends on the art's width and can't be a static
/// `&[&str]`. Callers also build a `Vec<&str>` of references for the
/// animation primitives which all take `&[&str]`.
fn frame_with_bars(art: &[&str], width: usize) -> Vec<String> {
    let bar = "━".repeat(width + 1);
    let mut out = Vec::with_capacity(art.len() + 2);
    out.push(bar.clone());
    for line in art {
        out.push((*line).to_string());
    }
    out.push(bar);
    out
}

fn static_art() {
    let framed = frame_with_bars(COMBINED_ART, COMBINED_W);
    for (i, line) in framed.iter().enumerate() {
        let is_bar = i == 0 || i == framed.len() - 1;
        if color_enabled() {
            // Bars stay magenta — they're the bracket, not part of
            // the wordmark. Body keeps the original solid bright-
            // cyan look.
            let coloured = if is_bar {
                line.bright_magenta().to_string()
            } else {
                line.bright_cyan().bold().to_string()
            };
            println!("{LEFT_PAD}{coloured}");
        } else {
            println!("{LEFT_PAD}{line}");
        }
    }
}

// ───────────────────────── animation ─────────────────────────

/// Two palettes for the "wave-front" sweep effect: cyan for SPACE, magenta
/// for BOOSTER. The leading edge is always bright-white for that "neon
/// being drawn" feeling.
#[derive(Clone, Copy)]
enum Palette {
    Cyan,
    Magenta,
}

/// Hides the cursor on creation, restores on Drop — so Ctrl-C during the
/// animation doesn't leave the user staring at a hidden cursor forever.
struct CursorGuard;
impl CursorGuard {
    fn new() -> Self {
        let _ = execute!(stdout(), cursor::Hide);
        Self
    }
}
impl Drop for CursorGuard {
    fn drop(&mut self) {
        let _ = execute!(stdout(), cursor::Show);
    }
}

#[derive(Clone, Copy)]
enum Mode {
    /// Full SPACE → BOOSTER → SPACEBOOSTER sequence (wide terminal).
    Full,
    /// SPACE then BOOSTER, hold BOOSTER as final (medium terminal).
    SpaceThenBooster,
    /// SPACE only (narrow terminal).
    SpaceOnly,
    /// Plain text — terminal too narrow even for SPACE.
    PlainText,
}

/// Width (in display columns) of the plain-text fallback wordmark.
const WORDMARK_W: usize = 23;

/// Run the animation appropriate for the given terminal width. Returns the
/// visible width of the *final settled* logo so callers (the title line)
/// can center themselves underneath it.
fn animated(term_w: usize) -> usize {
    let pad_len = LEFT_PAD.len();
    let (mode, final_w) = if term_w >= COMBINED_W + pad_len {
        (Mode::Full, COMBINED_W)
    } else if term_w >= BOOSTER_W + pad_len {
        (Mode::SpaceThenBooster, BOOSTER_W)
    } else if term_w >= SPACE_W + pad_len {
        (Mode::SpaceOnly, SPACE_W)
    } else {
        (Mode::PlainText, WORDMARK_W)
    };

    if matches!(mode, Mode::PlainText) {
        // Terminal too narrow for any of the art. Just print the wordmark.
        println!("{}{}", LEFT_PAD, "S P A C E B O O S T E R".bright_cyan().bold());
        return final_w;
    }

    let mut out = stdout().lock();
    let _guard = CursorGuard::new();

    // Build owned bar-framed versions of every art mode up front.
    // The bar lines participate in the same sweep as the rest of
    // the rows, which means the magenta bars draw / fade with the
    // wave-front instead of being printed all-at-once outside the
    // animation. We keep `Vec<String>` (owns the bar strings) and
    // a parallel `Vec<&str>` (refs the animation primitives take).
    let framed_space_owned = frame_with_bars(SPACE_ART, SPACE_W);
    let framed_booster_owned = frame_with_bars(BOOSTER_ART, BOOSTER_W);
    let framed_combined_owned = frame_with_bars(COMBINED_ART, COMBINED_W);
    let space_refs: Vec<&str> = framed_space_owned.iter().map(std::string::String::as_str).collect();
    let booster_refs: Vec<&str> = framed_booster_owned.iter().map(std::string::String::as_str).collect();
    let combined_refs: Vec<&str> = framed_combined_owned.iter().map(std::string::String::as_str).collect();

    // The sweep span is the art's content width *plus one* — the
    // overhang the bar has on the right edge. Same number used to
    // pad short rows in `frame_line`.
    let space_span = SPACE_W + 1;
    let booster_span = BOOSTER_W + 1;
    let combined_span = COMBINED_W + 1;

    // Reserve the vertical region we'll redraw in-place — now
    // includes the top + bottom bars (`FRAMED_H = ART_H + 2`).
    for _ in 0..FRAMED_H {
        let _ = writeln!(out);
    }
    let _ = execute!(out, cursor::MoveUp(u16::try_from(FRAMED_H).unwrap_or(u16::MAX)));

    // Macro: between every animation phase we poll the early-exit flag.
    // If the scan thread has already finished, we paint the final art for
    // the active mode and return immediately. This means: small/fast
    // scans → short banner; long scans → banner plays through naturally
    // since by then it'd be done anyway.
    macro_rules! short_circuit_to_final {
        ($art:expr_2021, $width:expr_2021) => {
            if check_banner_early_exit() {
                paint_final(&mut out, $art, LEFT_PAD, $width);
                return final_w;
            }
        };
    }

    // Run the appropriate sequence. Timings are intentionally brisk so the
    // banner doesn't outlast the scan it's running concurrently with.
    match mode {
        Mode::SpaceOnly => {
            sweep_in(&mut out, &space_refs, LEFT_PAD, space_span, 18, 25, Palette::Cyan);
            short_circuit_to_final!(&space_refs, space_span);
            hold_ms(280);
            paint_final(&mut out, &space_refs, LEFT_PAD, space_span);
        }
        Mode::SpaceThenBooster => {
            sweep_in(&mut out, &space_refs, LEFT_PAD, space_span, 18, 25, Palette::Cyan);
            short_circuit_to_final!(&booster_refs, booster_span);
            hold_ms(180);
            short_circuit_to_final!(&booster_refs, booster_span);
            sweep_out(&mut out, &space_refs, LEFT_PAD, space_span, 9, 22, Palette::Cyan);
            short_circuit_to_final!(&booster_refs, booster_span);
            sweep_in(&mut out, &booster_refs, LEFT_PAD, booster_span, 22, 25, Palette::Magenta);
            short_circuit_to_final!(&booster_refs, booster_span);
            hold_ms(280);
            paint_final(&mut out, &booster_refs, LEFT_PAD, booster_span);
        }
        Mode::Full => {
            sweep_in(&mut out, &space_refs, LEFT_PAD, space_span, 18, 25, Palette::Cyan);
            short_circuit_to_final!(&combined_refs, combined_span);
            hold_ms(180);
            short_circuit_to_final!(&combined_refs, combined_span);
            sweep_out(&mut out, &space_refs, LEFT_PAD, space_span, 9, 22, Palette::Cyan);
            short_circuit_to_final!(&combined_refs, combined_span);
            sweep_in(&mut out, &booster_refs, LEFT_PAD, booster_span, 22, 25, Palette::Magenta);
            short_circuit_to_final!(&combined_refs, combined_span);
            hold_ms(180);
            short_circuit_to_final!(&combined_refs, combined_span);
            sweep_out(&mut out, &booster_refs, LEFT_PAD, booster_span, 9, 22, Palette::Magenta);
            short_circuit_to_final!(&combined_refs, combined_span);
            gentle_reveal(&mut out, &combined_refs, LEFT_PAD, combined_span);
            paint_final(&mut out, &combined_refs, LEFT_PAD, combined_span);
        }
        Mode::PlainText => unreachable!(),
    }
    final_w
}

fn hold_ms(ms: u64) {
    sleep(Duration::from_millis(ms));
}

/// Print the settled gradient state and let the cursor advance below the art.
fn paint_final<W: Write>(out: &mut W, art: &[&str], pad: &str, width: usize) {
    for line in art {
        let mut s = String::new();
        s.push_str(pad);
        for (i, c) in line.chars().enumerate() {
            if c == ' ' {
                s.push(' ');
            } else {
                s.push_str(&gradient_char(c, i, width));
            }
        }
        let _ = writeln!(out, "{s}");
    }
}

/// One smooth dim→white→gradient fade-up, no rapid flashing. Replaces the
/// older multi-flash reveal that was visually busy.
fn gentle_reveal<W: Write>(out: &mut W, art: &[&str], pad: &str, width: usize) {
    let frames = 7;
    for f in 0..frames {
        let progress = spacebooster_core::num::i32_to_f32(f) / spacebooster_core::num::i32_to_f32(frames - 1); // 0.0 → 1.0
        let lines: Vec<String> = art
            .iter()
            .map(|line| {
                let mut s = String::new();
                s.push_str(pad);
                for (i, c) in line.chars().enumerate() {
                    if c == ' ' {
                        s.push(' ');
                        continue;
                    }
                    // Brightness curve: starts dim, peaks at ~75 % progress
                    // (bright white), then settles into the final gradient.
                    let coloured = if progress < 0.25 {
                        c.bright_black().to_string()
                    } else if progress < 0.6 {
                        gradient_char(c, i, width)
                    } else if progress < 0.8 {
                        c.bright_white().bold().to_string()
                    } else {
                        gradient_char(c, i, width)
                    };
                    s.push_str(&coloured);
                }
                s
            })
            .collect();
        render_frame(out, &lines);
        sleep(Duration::from_millis(45));
    }
}

/// Render the 6-line frame in-place: write each line, then move the cursor
/// back to the top of the region so the next frame overwrites it.
fn render_frame<W: Write>(out: &mut W, lines: &[String]) {
    for line in lines {
        let _ = writeln!(out, "{line}");
    }
    let _ = execute!(
        out,
        cursor::MoveUp(u16::try_from(lines.len()).unwrap_or(u16::MAX)),
        cursor::MoveToColumn(0)
    );
    let _ = out.flush();
}

/// Sweep `art` in from the left over `steps` frames. The 2-column rightmost
/// edge is bright white (the "wave-front"), the next 4 are bright-base,
/// the rest are dim-base.
fn sweep_in<W: Write>(
    out: &mut W,
    art: &[&str],
    pad: &str,
    width: usize,
    steps: usize,
    frame_ms: u64,
    palette: Palette,
) {
    for step in 0..=steps {
        let visible = (width * step) / steps;
        let lines: Vec<String> =
            art.iter().map(|line| frame_line(line, pad, visible, EdgeMode::FromLeft, palette)).collect();
        render_frame(out, &lines);
        sleep(Duration::from_millis(frame_ms));
    }
}

/// Collapse `art` away from right to left, leaving an empty region behind.
fn sweep_out<W: Write>(
    out: &mut W,
    art: &[&str],
    pad: &str,
    width: usize,
    steps: usize,
    frame_ms: u64,
    palette: Palette,
) {
    for step in 0..=steps {
        // visible shrinks from `width` down to 0
        let visible = width - (width * step) / steps;
        let lines: Vec<String> =
            art.iter().map(|line| frame_line(line, pad, visible, EdgeMode::FadingRight, palette)).collect();
        render_frame(out, &lines);
        sleep(Duration::from_millis(frame_ms));
    }
}

#[derive(Clone, Copy)]
enum EdgeMode {
    FromLeft,
    FadingRight,
}

/// Build one rendered line for a frame, given how many columns of `line`
/// are visible and which side the wave-front is on.
fn frame_line(line: &str, pad: &str, visible: usize, mode: EdgeMode, palette: Palette) -> String {
    let mut s = String::with_capacity(pad.len() + line.len() + 16);
    s.push_str(pad);
    for (i, c) in line.chars().enumerate() {
        if i >= visible || c == ' ' {
            s.push(' ');
            continue;
        }
        let dist_from_edge = match mode {
            EdgeMode::FromLeft | EdgeMode::FadingRight => visible - i,
        };
        // Bar character (`━`) stays in the magenta palette through
        // every phase, so the frame reads as a bracket rather than
        // as part of the wordmark — even while the body underneath
        // is being painted cyan during the SPACE phase.
        let effective_palette = if c == '━' { Palette::Magenta } else { palette };
        let coloured = if dist_from_edge <= 2 {
            c.bright_white().bold().to_string()
        } else if dist_from_edge <= 6 {
            match effective_palette {
                Palette::Cyan => c.bright_cyan().bold().to_string(),
                Palette::Magenta => c.bright_magenta().bold().to_string(),
            }
        } else {
            match effective_palette {
                Palette::Cyan => c.cyan().bold().to_string(),
                Palette::Magenta => c.magenta().bold().to_string(),
            }
        };
        s.push_str(&coloured);
    }
    s
}

/// Final logo colour: solid bright cyan. The function signature still
/// takes a column index so callers (`paint_final`, `gentle_reveal`) don't need
/// to change, but the colour no longer varies across columns. A confident,
/// uniform wordmark renders predictably on every terminal — old SSH
/// sessions, tmux, retro xterms — without truecolour gradients to
/// down-convert.
fn gradient_char(c: char, _col: usize, _width: usize) -> String {
    // Bar chars stay magenta; the wordmark body stays bright-cyan.
    // Same split `frame_line` uses for the sweep phases — keeps
    // colours consistent between the sweep-final transition and
    // the settled state.
    if c == '━' {
        return c.bright_magenta().bold().to_string();
    }
    c.bright_cyan().bold().to_string()
}

// ───────────────────────── badges / sections / info ─────────────────────────

/// Pretty risk badge.
pub(crate) fn risk_badge(risk: RiskLevel) -> String {
    // All badges are 8 visible chars wide with a single leading space so the
    // first letter of every label lands in the same column.
    let (label, style) = match risk {
        RiskLevel::Safe => (" SAFE   ", Style::new().bright_green().bold()),
        RiskLevel::Low => (" LOW    ", Style::new().green().bold()),
        RiskLevel::Moderate => (" MEDIUM ", Style::new().yellow().bold()),
        RiskLevel::High => (" HIGH   ", Style::new().bright_red().bold()),
        RiskLevel::Danger => (" DANGER ", Style::new().on_red().white().bold()),
    };
    if !color_enabled() {
        return label.to_string();
    }
    label.style(style).to_string()
}

/// Headline / section title.
pub(crate) fn section(title: &str) {
    println!();
    if !color_enabled() {
        println!("> {title}");
        return;
    }
    // bright_magenta works on both light and dark backgrounds; only
    // the title text needs the dark/light switch.
    println!("{} {}", "▌".bright_magenta().bold(), palette_heading(title));
}

/// Tiny info line.
pub(crate) fn info(label: &str, value: &str) {
    if !color_enabled() {
        println!("  {label}: {value}");
        return;
    }
    println!("  {} {}", palette_muted(&format!("{label}:")), palette_body(value));
}

/// Format bytes in a fixed-width, colour-graded way.
pub(crate) fn human_bytes(bytes: u64) -> String {
    use humansize::{DECIMAL, format_size};
    format_size(bytes, DECIMAL)
}

/// One-line ad at the end of a scan/clean run. Politely visible, easily
/// suppressed (`SPACEBOOSTER_NO_AD=1` or `NO_COLOR=1`).
///
/// A random tagline is picked from `ZYNK_TAGLINES` each run so users who
/// run Spacebooster often see variety instead of the same one-liner over
/// and over. The "random" is cheap pseudo-random based on the current
/// nanosecond — no `rand` dependency needed.
///
/// Spacebooster's development is sponsored by Zynk; this line is our
/// in-tool credit for that. Single line, dim styling, no scroll
/// hijacking, easy to ignore — and easy to disable entirely.
pub(crate) fn print_sponsor_ad() {
    // If today's a culturally significant day, surface a one-line
    // reminder just above the sponsor ad. Off when humor is off.
    if let Some(msg) = spacebooster_core::humor::special_day_reminder() {
        println!();
        if color_enabled() {
            println!("  {} {}", "·".bright_yellow(), msg.bright_yellow().italic());
        } else {
            println!("  · {msg}");
        }
    }
    if std::env::var_os("SPACEBOOSTER_NO_AD").is_some() {
        return;
    }
    let tagline = pick_zynk_tagline();
    println!();
    if !color_enabled() {
        println!("  * {tagline} · https://zynk.it");
        println!();
        return;
    }
    println!(
        "  {} {} {} {}",
        "✦".bright_magenta(),
        tagline.bright_black().italic(),
        "·".bright_black(),
        "https://zynk.it".bright_cyan().underline()
    );
    // Trailing blank line so the shell prompt that comes next gets some
    // breathing room and the ad isn't visually pinned to the prompt.
    println!();
}

/// Tasteful Zynk taglines. Add more freely; the picker just modulos the
/// current nanosecond against the array length. Each one should:
///   - Tie back to Spacebooster in some way (shared philosophy, makers,
///     "frees space ↔ moves data") so the ad reads as a natural follow-on.
///   - Mention "unlimited" or "between machines and users" — that's the
///     concrete differentiator the sponsor wants surfaced.
///   - Be one line that fits on a 100-column terminal.
const ZYNK_TAGLINES: &[&str] = &[
    "Spacebooster is made by Zynk · unlimited transfers between machines & users",
    "Spacebooster frees the disk; Zynk moves what's left · unlimited, machine-to-machine, user-to-user",
    "Made by Zynk · the same careful engineering, applied to moving data instead of erasing it",
    "Liked Spacebooster? Try Zynk · unlimited file transfers between machines and users",
    "Made by Zynk · unlimited transfers, no caps, no fuss, machine-to-machine, user-to-user",
    "Spacebooster frees space; Zynk relocates the bits that should be elsewhere — unlimited",
    "Whatever you couldn't bring yourself to delete, Zynk moves · unlimited transfers",
    "Big files between two laptops? A whole project to a teammate? Zynk · unlimited",
    "Made by Zynk · the 'don't ruin your disk' people also make 'don't lose your data' tools",
    "Zynk · unlimited transfers between machines & users · the team that taught Spacebooster manners",
    "From the Zynk team · unlimited file transfers between machines, between users, between everything",
    "Spacebooster cleaned, Zynk moves · same careful approach, same engineers, unlimited transfers",
];

/// Cheap pseudo-random index into `ZYNK_TAGLINES`. Uses the current
/// nanosecond — good enough for shuffling slogans, not for anything
/// security-sensitive.
fn pick_zynk_tagline() -> &'static str {
    use std::time::SystemTime;
    let nanos =
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() as usize);
    let pid = std::process::id() as usize;
    let idx = (nanos.wrapping_mul(2_654_435_761) ^ pid) % ZYNK_TAGLINES.len();
    ZYNK_TAGLINES[idx]
}

/// Colour bytes by magnitude.
pub(crate) fn bytes_coloured(bytes: u64) -> String {
    let s = human_bytes(bytes);
    if !color_enabled() {
        return s;
    }
    let light = is_light_bg();
    if bytes >= 5 * 1024 * 1024 * 1024 {
        if light { s.red().bold().to_string() } else { s.bright_red().bold().to_string() }
    } else if bytes >= 1024 * 1024 * 1024 {
        // bright_yellow is the worst offender on white — switch to
        // the darker yellow for legibility.
        if light { s.yellow().bold().to_string() } else { s.bright_yellow().bold().to_string() }
    } else if bytes >= 100 * 1024 * 1024 {
        if light { s.cyan().to_string() } else { s.bright_cyan().to_string() }
    } else if bytes >= 10 * 1024 * 1024 {
        s.cyan().to_string()
    } else {
        s.bright_black().to_string()
    }
}
