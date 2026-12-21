//! Carrying out chosen findings.
//!
//! - Files and folders go to quarantine (one session, undone with `spacebooster undo`) or to
//!   the system Trash. Never a direct delete: where quarantine can't take an item (another
//!   drive), it goes to the Trash instead.
//! - Everything is re-checked first: the path still exists, isn't a protected folder, isn't in a
//!   cloud sync folder or an online-only placeholder.
//! - Irreversible actions (OS cleanups, emptying the Trash) need `confirm_irreversible`;
//!   actions that need administrator rights are skipped with an explanation when not elevated.

use std::{path::PathBuf, sync::atomic::AtomicBool, time::Duration};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::{
    cloud,
    engine::FindContext,
    fsinfo,
    model::{Action, Finding, Msg, OsCommand},
    runner::Runner,
};
use crate::{
    db,
    models::{Category, CleanupMethod, ScanTarget},
    quarantine::{QuarantineOutcome, Session, SkipReason},
};

/// Where removed files go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Removal {
    /// Spacebooster's quarantine (default; restore with `spacebooster undo`).
    Quarantine,
    /// The system Trash / Recycle Bin.
    SystemTrash,
}

#[derive(Debug, Clone)]
pub struct ExecOptions {
    pub removal: Removal,
    /// The user explicitly agreed to actions that can't be undone.
    pub confirm_irreversible: bool,
    pub dry_run: bool,
    pub ttl: Duration,
    pub tag: Option<String>,
}

impl Default for ExecOptions {
    fn default() -> Self {
        Self {
            removal: Removal::Quarantine,
            confirm_irreversible: false,
            dry_run: false,
            ttl: Duration::from_hours(30 * 24),
            tag: None,
        }
    }
}

/// How one finding went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ExecStatus {
    Done {
        bytes: u64,
    },
    /// Dry run: what would have happened.
    WouldRun {
        bytes: u64,
    },
    Skipped {
        reason: Msg,
    },
    /// Partly done (some children of a folder were in use, say).
    Partial {
        bytes: u64,
        failed: u64,
        error: String,
    },
    Failed {
        error: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecOutcome {
    pub finding_id: String,
    pub path: PathBuf,
    #[serde(flatten)]
    pub status: ExecStatus,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecReport {
    /// The quarantine session holding what was moved (undo with `spacebooster undo`).
    pub quarantine_session: Option<String>,
    pub freed_bytes: u64,
    pub outcomes: Vec<ExecOutcome>,
}

/// Why a finding can't be carried out now, if it can't.
fn precheck(ctx: &FindContext, f: &Finding, opts: &ExecOptions, roots: &[cloud::CloudRoot]) -> Option<Msg> {
    let a = &f.action;
    if !a.frees_space() {
        return Some(Msg::new("skip-not-actionable"));
    }
    if a.needs_confirmation() && !opts.confirm_irreversible {
        return Some(Msg::new("skip-needs-confirmation"));
    }
    if a.needs_elevation() && !ctx.runner.is_elevated() {
        return Some(match a {
            Action::OsCommand { command } => {
                Msg::new("needs-admin-command").text("command", command.display())
            }
            _ => Msg::new("skip-not-elevated"),
        });
    }
    if a.removes_path() {
        for p in std::iter::once(&f.path).chain(&f.extra_paths) {
            if fsinfo::lstat(p).is_none() && f.extra_paths.is_empty() {
                return Some(Msg::new("skip-missing"));
            }
            if ctx.layout.is_protected(p) && !matches!(a, Action::Quarantine { contents_only: true, .. }) {
                return Some(Msg::new("skip-protected"));
            }
            let placeholder =
                fsinfo::lstat(p).is_some_and(|s| s.is_file && s.is_placeholder(ctx.layout.os, false));
            if cloud::root_for(p, roots).is_some() || placeholder {
                return Some(Msg::new("skip-synced"));
            }
        }
    }
    None
}

/// Carry out `findings`. Never panics on a single failure; each finding gets an outcome.
pub fn execute(ctx: &FindContext, findings: &[&Finding], opts: &ExecOptions) -> Result<ExecReport> {
    execute_with(ctx, findings, opts, &mut |_| {})
}

/// [`execute`], calling `done` with how many findings are finished each time one is, so a
/// window can show how far it has got.
pub fn execute_with(
    ctx: &FindContext,
    findings: &[&Finding],
    opts: &ExecOptions,
    done: &mut dyn FnMut(usize),
) -> Result<ExecReport> {
    let roots = cloud::detect_roots(&ctx.layout);
    let mut report = ExecReport::default();
    let mut session: Option<Session> = None;
    let mut moved_any = false;

    for f in findings {
        let status = if let Some(reason) = precheck(ctx, f, opts, &roots) {
            ExecStatus::Skipped { reason }
        } else if opts.dry_run {
            ExecStatus::WouldRun { bytes: f.size }
        } else {
            match &f.action {
                Action::Quarantine { contents_only, min_age_days } => {
                    let paths = removal_paths(ctx, f, *contents_only, *min_age_days);
                    if opts.removal == Removal::Quarantine && session.is_none() {
                        let mut s = Session::begin(opts.ttl)?;
                        if let Some(tag) = &opts.tag {
                            s = s.with_tag(tag.clone());
                        }
                        session = Some(s);
                    }
                    let st = remove_paths(ctx.runner.as_ref(), session.as_mut(), f, &paths);
                    if matches!(st, ExecStatus::Done { .. } | ExecStatus::Partial { .. }) {
                        moved_any = true;
                    }
                    st
                }
                Action::Trash => remove_paths(ctx.runner.as_ref(), None, f, std::slice::from_ref(&f.path)),
                Action::EmptyTrash { bin, drive } => match ctx.runner.empty_trash(bin, drive) {
                    Ok(()) => ExecStatus::Done { bytes: f.size },
                    Err(error) => ExecStatus::Failed { error },
                },
                Action::OsCommand { command } | Action::MakeOnlineOnly { command, .. } => {
                    run_command(ctx.runner.as_ref(), command, f.size)
                }
                // The user finishes the uninstall in the OS's own window: nothing freed yet.
                Action::OpenUninstaller { command } => match ctx.runner.launch(command) {
                    Ok(()) => ExecStatus::Done { bytes: 0 },
                    Err(e) => ExecStatus::Failed { error: format!("{}: {e}", command.display()) },
                },
                Action::Keep | Action::None { .. } => {
                    ExecStatus::Skipped { reason: Msg::new("skip-not-actionable") }
                }
            }
        };
        if let ExecStatus::Done { bytes } | ExecStatus::Partial { bytes, .. } = &status {
            report.freed_bytes += bytes;
        }
        report.outcomes.push(ExecOutcome { finding_id: f.id.clone(), path: f.path.clone(), status });
        done(report.outcomes.len());
    }

    if let Some(s) = session {
        if moved_any {
            let mut conn = db::open()?;
            let info = s.commit(&mut conn)?;
            report.quarantine_session = Some(info.id);
        } else {
            s.abort()?;
        }
    }
    Ok(report)
}

/// The paths a quarantine action moves: the finding's paths, or the (old enough) children of
/// its folder.
fn removal_paths(
    ctx: &FindContext,
    f: &Finding,
    contents_only: bool,
    min_age_days: Option<u32>,
) -> Vec<PathBuf> {
    let all: Vec<PathBuf> = std::iter::once(f.path.clone()).chain(f.extra_paths.iter().cloned()).collect();
    if !contents_only {
        return all.into_iter().filter(|p| fsinfo::lstat(p).is_some()).collect();
    }
    let cutoff = min_age_days.map(|d| ctx.now - fsinfo::days(u64::from(d)));
    let never = AtomicBool::new(false);
    let mut out = Vec::new();
    for dir in all {
        for child in fsinfo::children(&dir) {
            if let Some(c) = cutoff {
                let u = fsinfo::usage(&child, ctx.layout.os, &never);
                if u.newest_mtime.is_none_or(|m| m >= c) {
                    continue;
                }
            }
            out.push(child);
        }
    }
    out
}

/// Move each path to quarantine (when a session is given) or the Trash. A path quarantine
/// can't take (another drive) goes to the Trash; nothing is ever deleted outright.
fn remove_paths(
    runner: &dyn Runner,
    mut session: Option<&mut Session>,
    f: &Finding,
    paths: &[PathBuf],
) -> ExecStatus {
    if paths.is_empty() {
        return ExecStatus::Skipped { reason: Msg::new("skip-missing") };
    }
    let never = AtomicBool::new(false);
    let (mut bytes, mut failed, mut last_error) = (0u64, 0u64, String::new());
    for (i, p) in paths.iter().enumerate() {
        let size = fsinfo::usage(p, fsinfo_os(), &never).bytes;
        let to_trash = match session.as_deref_mut() {
            Some(s) => {
                let target = ScanTarget::new(
                    format!("{}-{i}", f.id.replace(':', "-")),
                    p.display().to_string(),
                    Category::Other,
                    f.risk,
                    String::new(),
                    CleanupMethod::Delete,
                    vec![p.clone()],
                );
                match s.quarantine(&target) {
                    QuarantineOutcome::Moved { .. } => {
                        bytes += size;
                        false
                    }
                    QuarantineOutcome::Skipped { reason: SkipReason::CrossFilesystem } => true,
                    QuarantineOutcome::Skipped { .. } => false,
                    QuarantineOutcome::Failed { reason } => {
                        failed += 1;
                        last_error = reason;
                        false
                    }
                }
            }
            None => true,
        };
        if to_trash {
            match runner.move_to_trash(p) {
                Ok(()) => bytes += size,
                Err(e) => {
                    failed += 1;
                    last_error = e;
                }
            }
        }
    }
    let total = u64::try_from(paths.len()).unwrap_or(u64::MAX);
    if failed == 0 {
        ExecStatus::Done { bytes }
    } else if failed == total {
        ExecStatus::Failed { error: last_error }
    } else {
        ExecStatus::Partial { bytes, failed, error: last_error }
    }
}

/// The host OS's placeholder rules apply to real files on disk.
fn fsinfo_os() -> super::layout::TargetOs {
    super::layout::TargetOs::current()
}

fn run_command(runner: &dyn Runner, cmd: &OsCommand, bytes: u64) -> ExecStatus {
    match runner.run(cmd) {
        Ok(out) if out.success() => ExecStatus::Done { bytes },
        Ok(out) => ExecStatus::Failed {
            error: format!("{} exited with {}: {}", cmd.program, out.status, out.stderr.trim()),
        },
        Err(e) => ExecStatus::Failed { error: format!("{}: {e}", cmd.display()) },
    }
}
