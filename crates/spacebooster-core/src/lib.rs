//! Spacebooster's engine: the catalogue of cleanup targets, project discovery, scanning and
//! honest sizing, cleaning, quarantine, history, and configuration.
//!
//! Front ends (the command line in `spacebooster-cli`, later the Slint app) drive it; nothing
//! here draws a picker or parses arguments.

pub mod adaptive;
pub mod aiml;
pub mod big_dirs;
pub mod cancel;
pub mod cleaner;
pub mod config;
pub mod db;
pub mod discover;
pub mod diskstats;
pub mod find;
pub mod git_repack;
pub mod growth;
pub mod history;
pub mod html_report;
pub mod humor;
pub mod models;
pub mod num;
pub mod opportunity;
pub mod proc;
pub mod profile;
pub mod progress;
pub mod project_config;
pub mod quarantine;
pub mod safety;
pub mod scan_sink;
pub mod scanner;
pub mod sizing;
pub mod ssd;
pub mod stale_apps;
pub mod targets;
pub mod tmp_status;
pub mod toolchains;
pub mod walk_stats;
pub mod watch;

pub const APP_NAME: &str = "Spacebooster";
pub const APP_TAGLINE: &str = "cleaner on steroids";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
