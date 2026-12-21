//! Whether an app is running, so its own files are only offered while it's closed.
//!
//! macOS and Linux: `pgrep -f <pattern>` (the pattern is matched against the command line, so
//! "Adobe Premiere Pro" finds every version). Windows: `tasklist /NH /FO CSV`, read once per
//! scan, searched for the program's `.exe` name.

use super::{engine::Scan, layout::TargetOs, model::OsCommand};

/// An app to look for: a command-line pattern (macOS, Linux) and its `.exe` name (Windows).
#[derive(Debug, Clone, Copy)]
pub struct App {
    pub pattern: &'static str,
    pub exe: &'static str,
}

impl App {
    pub const fn new(pattern: &'static str, exe: &'static str) -> Self {
        Self { pattern, exe }
    }
}

/// Running processes, asked once and checked many times.
#[derive(Debug)]
pub struct Running {
    os: TargetOs,
    /// Windows: the lower-cased task list.
    tasks: Option<String>,
}

impl Running {
    pub fn new(scan: &Scan<'_>) -> Self {
        let tasks = (scan.os() == TargetOs::Windows)
            .then(|| scan.runner().run(&OsCommand::new("tasklist", &["/NH", "/FO", "CSV"])).ok())
            .flatten()
            .filter(super::runner::CmdOutput::success)
            .map(|o| o.stdout.to_lowercase());
        Self { os: scan.os(), tasks }
    }

    /// Whether any of `apps` is running. A check that can't be made counts as not running:
    /// `pgrep` and `tasklist` come with the system.
    pub fn any(&self, scan: &Scan<'_>, apps: &[App]) -> bool {
        apps.iter().any(|a| self.one(scan, *a))
    }

    fn one(&self, scan: &Scan<'_>, app: App) -> bool {
        match self.os {
            TargetOs::Windows => {
                let exe = format!("\"{}\"", app.exe.to_lowercase());
                self.tasks.as_ref().is_some_and(|t| t.contains(&exe))
            }
            _ => scan
                .runner()
                .run(&OsCommand::new("pgrep", &["-f", app.pattern]))
                .is_ok_and(|o| o.success() && !o.stdout.trim().is_empty()),
        }
    }
}
