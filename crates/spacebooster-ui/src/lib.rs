//! Spacebooster's desktop app (Slint): Home with each drive's space and one "Find space"
//! button, Results, Duplicates, Large files, the Space map, Apps, Quarantine and history, and
//! Settings.
//!
//! The engine is [`spacebooster_core::find`]; this crate only shows what it finds and carries
//! out what the user picks. Everything removed goes to quarantine first, with one Undo.
//!
//! - Translations: one system, gettext catalogs bundled into the markup; see [`i18n`].
//! - Rendering: femtovg on wgpu, or software (`SPACEBOOSTER_RENDERER=software`); see [`gpu`].

pub mod app;
pub mod clean_run;
pub mod family;
pub mod format;
pub mod fx;
pub mod goal_views;
pub mod gpu;
pub mod i18n;
pub mod levels;
pub mod map;
pub mod mapstore;
pub mod opener;
pub mod prefs;
pub mod review;
pub mod scan_bar;
pub mod selection;
pub mod sound;
pub mod spacetree;
pub mod specular;
pub mod thumbs;
pub mod timing;
pub mod treemap;
pub mod trophies;
pub mod views;

use std::sync::Arc;

pub use app::{App, Options};
use spacebooster_core::{
    find::{FindContext, FindOptions, engine::DeveloperSource},
    watch,
};
pub use spacebooster_ui_markup::Page;

impl Options {
    /// The real system, with settings saved in Spacebooster's state folder.
    pub fn system(developer_source: Option<DeveloperSource>) -> Self {
        Self {
            ctx: Arc::new(FindContext::system()),
            find: FindOptions::default(),
            developer_source,
            prefs_path: Some(prefs::Prefs::default_path()),
            self_command: std::env::current_exe()
                .ok()
                .map(|exe| watch::self_command(&exe, &|k| std::env::var_os(k))),
            flatpak: watch::in_flatpak(&|k| std::env::var_os(k)),
        }
    }
}

/// Open the app on the real system and run until its window closes.
///
/// `gpu` should have been started as early as possible (first thing in `main`), so the driver's
/// setup overlaps the rest of startup.
/// Opening on Home starts "Find space" at once; the very first launch shows the welcome first.
/// `summary` opens on Home and scans even before the welcome (the low-space notification's button);
/// `goal` opens that goal's screen (`app --goal downloads`).
pub fn run(
    gpu: gpu::GpuSetup,
    developer_source: Option<DeveloperSource>,
    summary: bool,
    goal: Option<&str>,
) -> anyhow::Result<()> {
    gpu.select_renderer().map_err(|e| anyhow::anyhow!("no way to draw a window: {e}"))?;
    timing::step("renderer chosen");
    let app = App::new(Options::system(developer_source))
        .map_err(|e| anyhow::anyhow!("opening the window: {e}"))?;
    timing::step("window built");
    // The real app makes sounds (when the user has them on); tests and the demo stay silent.
    app.enable_sound();
    // The first launch shows the welcome, whose last step scans; after that every launch on
    // Home starts scanning straight away (as the low-space notification's button always did).
    let page = std::env::var("SPACEBOOSTER_PAGE").ok().as_deref().and_then(page_named);
    if summary {
        app.find_on_start();
    } else if goal.is_none() && page.is_none() {
        if app.welcomed() { app.find_on_start() } else { app.welcome_on_start() }
    }
    if let Some(goal) = goal {
        app.open_goal_on_start(goal);
    }
    // For scripted screenshots (docs/design): open on another screen.
    if let Some(page) = page {
        app.open_on_start(page);
    }
    // For scripted screenshots: where the window opens, "x,y" in points from the main screen's
    // top left (macOS picks the screen of the app in front otherwise, which may be the wrong one).
    if let Some((x, y)) = std::env::var("SPACEBOOSTER_WINDOW_AT").ok().as_deref().and_then(|v| {
        let (x, y) = v.split_once(',')?;
        Some((x.trim().parse::<f32>().ok()?, y.trim().parse::<f32>().ok()?))
    }) {
        use slint::ComponentHandle as _;
        let at = slint::LogicalPosition::new(x, y);
        app.window().window().set_position(at);
        // Once more after it is shown, in case the system placed it on the first show.
        let weak = app.window().as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(150), move || {
            if let Some(w) = weak.upgrade() {
                w.window().set_position(at);
            }
        });
    }
    app.run().map_err(|e| anyhow::anyhow!("running the window: {e}"))
}

/// A screen by its lower-case name, as `SPACEBOOSTER_PAGE` takes it.
fn page_named(name: &str) -> Option<Page> {
    Some(match name {
        "home" => Page::Home,
        "review" | "results" => Page::Review,
        "duplicates" => Page::Duplicates,
        "large" => Page::Large,
        "map" => Page::Map,
        "quarantine" => Page::Quarantine,
        "trophies" => Page::Trophies,
        "amazynk" => Page::Amazynk,
        "settings" => Page::Settings,
        _ => return None,
    })
}

/// Open the component gallery: every part of the design system in each of
/// its states, light and dark, with sample data. A developer tool; nothing in it touches disk.
pub fn run_gallery(gpu: gpu::GpuSetup) -> anyhow::Result<()> {
    use slint::ComponentHandle as _;
    gpu.select_renderer().map_err(|e| anyhow::anyhow!("no way to draw a window: {e}"))?;
    let window = spacebooster_ui_markup::GalleryWindow::new()
        .map_err(|e| anyhow::anyhow!("opening the gallery: {e}"))?;
    // For scripted screenshots: which section to open and which theme to draw.
    if let Some(section) = std::env::var("SPACEBOOSTER_GALLERY_SECTION").ok().and_then(|v| v.parse().ok()) {
        window.set_section(section);
    }
    let mode = match std::env::var("SPACEBOOSTER_GALLERY_THEME").as_deref() {
        Ok("light") => spacebooster_ui_markup::ThemeMode::Light,
        Ok("dark") => spacebooster_ui_markup::ThemeMode::Dark,
        _ => spacebooster_ui_markup::ThemeMode::System,
    };
    window.global::<spacebooster_ui_markup::Theme<'_>>().set_mode(mode);
    window.run().map_err(|e| anyhow::anyhow!("running the gallery: {e}"))
}

/// Whether this process can open a window: a desktop session on Linux and the BSDs; always
/// on Windows and macOS.
pub fn has_display() -> bool {
    if cfg!(any(target_os = "windows", target_os = "macos")) {
        return true;
    }
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
}

/// Switch Rust-side strings (and engine messages) to the language chosen in Settings, for the
/// scheduled check's notifications; no window needed.
pub fn notification_language() {
    let prefs = prefs::Prefs::load(Some(&prefs::Prefs::default_path()));
    i18n::activate(i18n::resolve(prefs.language.as_deref()));
}
