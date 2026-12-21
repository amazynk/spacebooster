//! `spacebooster watch --once`: the hourly check the OS scheduler runs when Settings →
//! Reminders is on. Reads the switches from `watch.json` in the state folder, notifies, and
//! exits; nothing keeps running.

use std::{process::ExitCode, sync::Arc};

use spacebooster_core::{
    db,
    find::{FindContext, Msg},
    watch,
};

pub(crate) fn cmd_watch_once() -> ExitCode {
    let dir = db::data_dir();
    if !watch::WatchSettings::load(&dir).any() {
        // Switched off since the scheduler entry was made: nothing to do.
        return ExitCode::SUCCESS;
    }
    let ctx = Arc::new(FindContext::system());
    let exe = std::env::current_exe().unwrap_or_else(|_| "spacebooster".into());
    let app = watch::self_command(&exe, &|k| std::env::var_os(k));
    let render = renderer();
    for (notice, sent) in watch::run_once(&ctx, &dir, &app, render.as_ref()) {
        if let Err(e) = sent {
            eprintln!("spacebooster: couldn't show “{}”: {e}", notice.title().render_en());
        }
    }
    ExitCode::SUCCESS
}

/// The notification's words in the app's language when the app is built in, else English.
#[cfg(feature = "app")]
fn renderer() -> Box<dyn Fn(&Msg) -> String> {
    spacebooster_ui::notification_language();
    Box::new(spacebooster_ui::i18n::render)
}

#[cfg(not(feature = "app"))]
fn renderer() -> Box<dyn Fn(&Msg) -> String> {
    Box::new(Msg::render_en)
}
