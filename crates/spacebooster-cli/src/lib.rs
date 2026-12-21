//! Spacebooster's command line: argument parsing, the interactive picker and TUI, report
//! printing, shell integration, and the subcommands behind the `spacebooster` binary.
//!
//! The engine lives in `spacebooster-core`; this crate only talks to the terminal.

#![expect(clippy::print_stdout, reason = "a terminal program: stdout is its interface")]

mod cli;
mod commands;
pub mod doctor;
mod engine_scan;
mod picker;
mod profile;
mod quips;
mod report;
mod safety;
mod shell_integration;
mod theme;
mod tui;

use std::process::ExitCode;

/// Mark the moment the process started, for the desktop app's startup timing
/// (`SPACEBOOSTER_TIMING=1`).
pub fn launched() {
    #[cfg(feature = "app")]
    spacebooster_ui::timing::launched(std::time::Instant::now());
}

/// Run the `spacebooster` command line with the process arguments.
///
/// Errors are printed the way `fn main() -> Result<()>` prints them (`Error: {err:?}`), with
/// exit code 1.
pub fn run() -> ExitCode {
    match commands::app::run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Error: {err:?}");
            ExitCode::FAILURE
        }
    }
}
