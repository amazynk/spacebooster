//! Shared fixtures for Spacebooster's integration tests.
//!
//! - [`IsolatedHome`] points Spacebooster's state directory (`state.db`, quarantine, config) at a
//!   fresh temporary directory, so no test ever reads or writes the real `~/.spacebooster`.
//! - [`FakeSystem`] lays out a fake Windows, macOS or Linux system (user `alice`) in a
//!   temporary directory, and [`fixtures`] fills it per category for the desktop engine.
//! - [`write_file`] builds fixture trees inside such temporary directories, and
//!   [`delete_target`] makes a catalogue entry for them.
//!
//! The state directory is process-global, so an `IsolatedHome` also holds a lock: tests in the
//! same binary that use one run one after the other.

use std::{
    fs, io,
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
};

use spacebooster_core::{
    db,
    models::{Category, CleanupMethod, RiskLevel, ScanTarget},
};
use tempfile::TempDir;

pub mod fake_system;

pub use fake_system::{FakeSystem, fixture_options, fixtures};

static HOME_LOCK: Mutex<()> = Mutex::new(());

/// A temporary Spacebooster state directory.
///
/// Dropping it deletes the directory but leaves the override in place (pointing at a path that
/// no longer exists) rather than falling back to the real `~/.spacebooster`: a stray state access
/// after the test then lands in the temp directory, never in the user's home.
#[derive(Debug)]
pub struct IsolatedHome {
    dir: TempDir,
    _lock: MutexGuard<'static, ()>,
}

impl IsolatedHome {
    /// Create a fresh temporary directory and point [`db::data_dir`] at it.
    ///
    /// # Panics
    /// If the temporary directory can't be created.
    pub fn new() -> Self {
        let lock = HOME_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(e) => panic!("creating a temporary Spacebooster home: {e}"),
        };
        db::set_data_dir_override(Some(dir.path().to_path_buf()));
        Self { dir, _lock: lock }
    }

    /// The temporary state directory.
    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

impl Default for IsolatedHome {
    fn default() -> Self {
        Self::new()
    }
}

/// Write `contents` to `path`, creating its parent directories.
pub fn write_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, contents)
}

/// A SAFE `Delete` target named `name` covering `path`, as the catalogue would build it.
pub fn delete_target(id: &str, name: &str, path: &Path) -> ScanTarget {
    ScanTarget::new(
        id,
        name,
        Category::Other,
        RiskLevel::Safe,
        format!("test target {id}"),
        CleanupMethod::Delete,
        vec![path.to_path_buf()],
    )
}
