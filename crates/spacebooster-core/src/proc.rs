//! Child processes the engine starts (`cargo clean`, `lsblk`, `diskutil`, …).
//!
//! `--no-color` used to be applied by setting `NO_COLOR=1` in our own environment, which every
//! child then inherited. Changing the process environment is `unsafe` since Rust 2024 (other
//! threads may be reading it), so the front end records the choice here instead, and
//! [`command`] passes it on to each child explicitly.

use std::{
    ffi::OsStr,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};

static NO_COLOR: AtomicBool = AtomicBool::new(false);

/// Ask every child started through [`command`] to print without colour (`NO_COLOR=1`) and
/// without animations (`SPACEBOOSTER_NO_ANIMATE=1`).
pub fn set_no_color() {
    NO_COLOR.store(true, Ordering::Relaxed);
}

/// Whether [`set_no_color`] was called.
pub fn no_color() -> bool {
    NO_COLOR.load(Ordering::Relaxed)
}

/// `Command::new(program)`, plus the environment the user asked children to get.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    if no_color() {
        cmd.env("NO_COLOR", "1").env("SPACEBOOSTER_NO_ANIMATE", "1");
    }
    cmd
}
