//! The subcommands and the interactive flows behind `spacebooster scan`.
//!
//! `app` parses the command line and dispatches; the other modules each own one subcommand
//! or one step of the post-scan loop.

pub(crate) mod app;
mod big_folders;
mod browse;
mod catalogue;
mod cleanup;
mod find;
pub(crate) use find::developer_targets;
mod goals;
mod growth;
mod guided;
mod handoff;
mod knapsack;
mod post_scan;
mod quarantine;
mod recap;
mod scan;
mod snooze;
mod tui;
mod watch;
