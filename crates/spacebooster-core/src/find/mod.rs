//! The desktop engine: "find space" for everyday users, with the developer catalogue behind a
//! flag.
//!
//! - [`model`]: the stable, serialisable [`Group`](model::Group) / [`Finding`](model::Finding)
//!   model with translatable text ([`msg`]).
//! - [`detect`]: which areas this computer has, from quick signals.
//! - [`goals`]: areas and goals on top of the sections.
//! - [`engine`]: run the detectors and stream groups as they are found ([`engine::spawn`]).
//! - [`execute`]: carry out chosen findings (quarantine or Trash with undo; OS cleanups only
//!   with explicit confirmation).
//! - [`runner`]: the only door to the OS (commands, elevation, Trash), faked in tests.
//! - [`layout`]: where things are, per OS, so tests run against fake homes for every OS.
//!
//! Detectors: [`downloads`], [`trash_bins`], [`app_caches`] (browsers, messaging, games),
//! [`system`] (per-OS junk), [`unused_apps`] (with [`apps`]), [`files`] (large and old files,
//! [`duplicates`], cloud "keep online only" via [`cloud`]), [`developer`], [`simulators`],
//! [`builds`], [`games`], [`models`], [`containers`], [`vms`], [`video`], [`photos`]
//! and [`music`].

pub mod app_caches;
pub mod apps;
pub mod backups;
pub mod builds;
pub mod cloud;
pub mod containers;
pub mod detect;
pub mod developer;
pub mod downloads;
pub mod duplicates;
pub mod engine;
pub mod execute;
pub mod files;
pub mod fsinfo;
pub mod games;
pub mod goals;
pub mod handoff;
pub mod layout;
pub mod model;
pub mod models;
pub mod msg;
pub mod music;
pub mod photos;
pub mod policy;
pub mod runner;
pub mod running;
pub mod screenshots;
pub mod simulators;
pub mod system;
pub mod toolchains;
pub mod trash_bins;
pub mod unused_apps;
pub mod video;
pub mod vms;

pub use engine::{
    Detector, FindContext, FindEvent, FindOptions, FindResult, FindStream, FindSummary, KeepRule, find_all,
    spawn,
};
pub use execute::{ExecOptions, ExecOutcome, ExecReport, ExecStatus, Removal, execute, execute_with};
pub use goals::{Area, GOALS, Goal};
pub use layout::{Layout, TargetOs};
pub use model::{Action, Finding, Group, Msg, Section, UsedSource};
pub use runner::{FakeRunner, NullRunner, Runner, SystemRunner};
