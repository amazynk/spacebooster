//! Execute cleanups safely with a fancy multi-progress UI.
//!
//! Rules:
//!   - DANGER risk → refuse unless `force == true`.
//!   - For `Command` targets we shell out to the real tool (cargo, flutter,
//!     docker, …) and surface its exit status.
//!   - For `Delete` / `EmptyDir` we walk each path with a per-target spinner
//!     showing bytes-freed in real time.
//!   - When `CleanOptions::use_os_trash` is `true`, those `Delete`/`EmptyDir`
//!     paths are routed through the OS trash (Recycle Bin on Windows,
//!     `.Trash` on macOS, XDG Trash on Linux) via the `trash` crate. The
//!     user keeps the OS-level recovery story.
//!   - `dry_run` = print the plan, touch nothing.
//!
//! The function returns a per-target outcome.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use indicatif::{DecimalBytes, MultiProgress, ProgressBar, ProgressStyle};
use owo_colors::OwoColorize;
use rayon::prelude::*;
use walkdir::WalkDir;

use crate::models::{CleanupMethod, RiskLevel, ScanTarget};

/// Options controlling how `clean` behaves. Default = direct unlink,
/// no trash, sequential. Use the builder helpers to flip switches.
#[derive(Debug, Clone, Copy, Default)]
pub struct CleanOptions {
    /// Reroute Delete/EmptyDir to the OS trash instead of `unlink`.
    pub use_os_trash: bool,
    /// Run Delete/EmptyDir targets in parallel via rayon. Caller
    /// should only enable this when the underlying drive can take
    /// concurrent IO without thrashing — typically because the scan
    /// step already detected SSD. Command-method targets (cargo clean,
    /// docker prune, …) still run one at a time even with this on,
    /// because the tools they shell out to are not safe to invoke
    /// concurrently against shared state.
    pub parallel: bool,
}

impl CleanOptions {
    #[must_use]
    pub fn with_os_trash(mut self, on: bool) -> Self {
        self.use_os_trash = on;
        self
    }
    #[must_use]
    pub fn with_parallel(mut self, on: bool) -> Self {
        self.parallel = on;
        self
    }
}

#[derive(Debug, Clone)]
pub struct CleanOutcome {
    pub id: String,
    pub name: String,
    pub bytes_freed: u64,
    pub success: bool,
    pub message: String,
}

fn style_main() -> ProgressStyle {
    crate::progress::style(
        "{spinner:.bright_red} {prefix:.bright_white.bold} {wide_msg} \
         {bytes:.bright_green.bold} freed in {elapsed:.bright_black}",
    )
    .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✓"])
}

fn style_target() -> ProgressStyle {
    crate::progress::style(
        "  {spinner:.yellow} {prefix:.bright_white} {wide_msg:.bright_black} {bytes:.cyan}",
    )
    .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✔"])
}

/// Back-compat wrapper. New code should call `clean_with_options`.
pub fn clean(targets: &[&ScanTarget], dry_run: bool, force: bool) -> Vec<CleanOutcome> {
    clean_with_options(targets, dry_run, force, CleanOptions::default())
}

#[expect(
    clippy::too_many_lines,
    reason = "dispatch over cleanup methods; moved unchanged in milestone 0, split with the milestone-1 engine work"
)]
pub fn clean_with_options(
    targets: &[&ScanTarget],
    dry_run: bool,
    force: bool,
    opts: CleanOptions,
) -> Vec<CleanOutcome> {
    let mp = MultiProgress::new();
    let main = mp.add(ProgressBar::new_spinner());
    main.set_style(style_main());
    main.set_prefix(if dry_run {
        "◆ DRY RUN  "
    } else if opts.use_os_trash {
        "◆ TRASHING "
    } else if opts.parallel {
        "◆ CLEANING·∥"
    } else {
        "◆ CLEANING "
    });
    main.enable_steady_tick(std::time::Duration::from_millis(80));

    // Pre-filter the danger-skip cases so the parallel pass below
    // doesn't have to special-case them. Output ordering for the
    // serial path is preserved; for the parallel path we rebuild it
    // explicitly at the end.
    let mut outcomes: Vec<CleanOutcome> = Vec::with_capacity(targets.len());
    let mut runnable: Vec<&&ScanTarget> = Vec::with_capacity(targets.len());
    for t in targets {
        if t.risk == RiskLevel::Danger && !force {
            let bar = mp.insert_before(&main, ProgressBar::new_spinner());
            bar.set_style(style_target());
            bar.set_prefix(t.name.clone());
            bar.finish_with_message("skipped (DANGER — pass --force to allow)".bright_red().to_string());
            outcomes.push(CleanOutcome {
                id: t.id.clone(),
                name: t.name.clone(),
                bytes_freed: 0,
                success: false,
                message: "danger-skipped".into(),
            });
        } else {
            runnable.push(t);
        }
    }

    // Command-method targets always run sequentially. Tools like
    // `cargo clean`, `flutter clean`, `docker system prune` mutate
    // shared state on disk that another concurrent invocation would
    // happily race against. Parallel mode only fans out Delete /
    // EmptyDir items.
    let (parallel_targets, serial_targets): (Vec<_>, Vec<_>) = if opts.parallel && !dry_run {
        runnable
            .iter()
            .copied()
            .partition(|t| matches!(t.cleanup, CleanupMethod::Delete | CleanupMethod::EmptyDir))
    } else {
        (Vec::new(), runnable.clone())
    };

    let mp_arc = Arc::new(mp);
    let main_arc = Arc::new(main);
    let total = Arc::new(AtomicU64::new(0));

    // ─── parallel pass (fs-level deletes only) ───
    let parallel_outcomes: Vec<CleanOutcome> = parallel_targets
        .par_iter()
        .map(|t| {
            // Ctrl-C check before starting a new target. We finish the
            // ones already in flight (their bytes_freed are real); just
            // stop picking up new work.
            if crate::cancel::requested() {
                return CleanOutcome {
                    id: t.id.clone(),
                    name: t.name.clone(),
                    bytes_freed: 0,
                    success: false,
                    message: "cancelled".into(),
                };
            }
            let bar = mp_arc.insert_before(&main_arc, ProgressBar::new_spinner());
            bar.set_style(style_target());
            bar.set_prefix(t.name.clone());
            bar.enable_steady_tick(std::time::Duration::from_millis(80));

            let outcome = match &t.cleanup {
                CleanupMethod::Delete => {
                    exec_delete(t, &bar, dry_run, /*empty_only=*/ false, opts.use_os_trash)
                }
                CleanupMethod::EmptyDir => {
                    exec_delete(t, &bar, dry_run, /*empty_only=*/ true, opts.use_os_trash)
                }
                // unreachable: partition above filtered Command out.
                CleanupMethod::Command { .. } => unreachable!(),
            };
            total.fetch_add(outcome.bytes_freed, Ordering::Relaxed);
            main_arc.set_position(total.load(Ordering::Relaxed));
            outcome
        })
        .collect();
    outcomes.extend(parallel_outcomes);

    // ─── sequential pass (everything else) ───
    for t in serial_targets {
        if crate::cancel::requested() {
            outcomes.push(CleanOutcome {
                id: t.id.clone(),
                name: t.name.clone(),
                bytes_freed: 0,
                success: false,
                message: "cancelled".into(),
            });
            continue;
        }
        let bar = mp_arc.insert_before(&main_arc, ProgressBar::new_spinner());
        bar.set_style(style_target());
        bar.set_prefix(t.name.clone());
        bar.enable_steady_tick(std::time::Duration::from_millis(80));

        let outcome = match &t.cleanup {
            CleanupMethod::Delete => {
                exec_delete(t, &bar, dry_run, /*empty_only=*/ false, opts.use_os_trash)
            }
            CleanupMethod::EmptyDir => {
                exec_delete(t, &bar, dry_run, /*empty_only=*/ true, opts.use_os_trash)
            }
            CleanupMethod::Command { program, args, cwd } => {
                exec_command(t, &bar, dry_run, program, args, cwd.as_deref())
            }
        };
        total.fetch_add(outcome.bytes_freed, Ordering::Relaxed);
        main_arc.set_position(total.load(Ordering::Relaxed));
        outcomes.push(outcome);
    }

    main_arc.finish_with_message(format!(
        "{} — {} freed",
        if dry_run { "dry run complete" } else { "all done" },
        DecimalBytes(total.load(Ordering::Relaxed))
    ));
    outcomes
}

fn exec_delete(
    t: &ScanTarget,
    bar: &ProgressBar,
    dry_run: bool,
    empty_only: bool,
    use_trash: bool,
) -> CleanOutcome {
    let mut freed: u64 = 0;
    let mut errs: Vec<String> = Vec::new();

    for path in &t.paths {
        if !path.exists() {
            continue;
        }
        bar.set_message(path.display().to_string());

        // Compute size we expect to free (so the progress shows movement).
        let expected = dir_size(path);

        if dry_run {
            freed += expected;
            continue;
        }

        // Decide which delete strategy to use.
        //   - `use_trash`: route the path (or its children, for EmptyDir)
        //     through the OS trash. We can't show byte-level progress
        //     because `trash` is opaque; we just credit `expected` at the end.
        //   - else: walk + per-file unlink so progress is smooth.
        let result = if use_trash {
            trash_delete(path, empty_only).map(|()| {
                freed += expected;
                bar.set_position(freed);
            })
        } else if empty_only {
            delete_contents(path, |b| {
                freed += b;
                bar.set_position(freed);
            })
        } else {
            delete_path(path, |b| {
                freed += b;
                bar.set_position(freed);
            })
        };

        if let Err(e) = result {
            errs.push(format!("{}: {}", path.display(), e));
        }
    }

    let success = errs.is_empty();
    let base_label: &str = if use_trash { "to trash" } else { "freed" };
    // When humor is on AND this was a big cleanup (≥ 10 GiB), pick a
    // more emphatic verb. Strictly cosmetic — bytes_freed is still
    // reported exactly.
    let label_string: String =
        if !use_trash && success && crate::humor::enabled() && freed >= 10 * 1024 * 1024 * 1024 {
            crate::humor::pick(crate::humor::BIG_FREED_PREFIX, base_label)
        } else {
            base_label.to_string()
        };
    bar.finish_with_message(if success {
        format!("✓ {} {}", DecimalBytes(freed), label_string).bright_green().to_string()
    } else {
        format!("⚠ partial: {} {} ({} errs)", DecimalBytes(freed), base_label, errs.len())
            .bright_yellow()
            .to_string()
    });
    CleanOutcome {
        id: t.id.clone(),
        name: t.name.clone(),
        bytes_freed: freed,
        success,
        message: if success {
            if use_trash { "moved to OS trash".into() } else { "ok".into() }
        } else {
            errs.join("; ")
        },
    }
}

/// Move `path` (or its children, when `empty_only`) to the OS trash.
/// On Linux this is the XDG trash spec, on macOS `.Trash`, on Windows
/// the Recycle Bin. Each call is one `trash::delete` invocation; we
/// don't get progress callbacks from the crate, so the caller credits
/// the expected size after the move succeeds.
fn trash_delete(path: &Path, empty_only: bool) -> std::io::Result<()> {
    if !empty_only {
        return trash::delete(path).map_err(|e| std::io::Error::other(e.to_string()));
    }
    // EmptyDir: trash every direct child individually, leave the parent dir.
    let entries: Vec<PathBuf> = std::fs::read_dir(path)?.filter_map(|e| e.ok().map(|e| e.path())).collect();
    if entries.is_empty() {
        return Ok(());
    }
    trash::delete_all(&entries).map_err(|e| std::io::Error::other(e.to_string()))
}

fn exec_command(
    t: &ScanTarget,
    bar: &ProgressBar,
    dry_run: bool,
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
) -> CleanOutcome {
    let cmdline =
        format!("{} {}{}", program, args.join(" "), cwd.map_or_default(|p| format!(" (in {})", p.display())));
    bar.set_message(format!("→ {cmdline}"));

    // Size *before* running tool so we can estimate what was freed.
    let before: u64 = t.paths.iter().filter(|p| p.exists()).map(|p| dir_size(p)).sum();

    if dry_run {
        bar.finish_with_message(format!("would run: {cmdline}").bright_yellow().to_string());
        return CleanOutcome {
            id: t.id.clone(),
            name: t.name.clone(),
            bytes_freed: before,
            success: true,
            message: format!("dry-run: {cmdline}"),
        };
    }

    let mut cmd = crate::proc::command(program);
    cmd.args(args);
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    let output = cmd.output();

    let after: u64 = t.paths.iter().filter(|p| p.exists()).map(|p| dir_size(p)).sum();
    let freed = before.saturating_sub(after);
    bar.set_position(freed);

    match output {
        Ok(o) if o.status.success() => {
            bar.finish_with_message(
                format!("✓ {} freed via `{}`", DecimalBytes(freed), program).bright_green().to_string(),
            );
            CleanOutcome {
                id: t.id.clone(),
                name: t.name.clone(),
                bytes_freed: freed,
                success: true,
                message: format!("ran {cmdline}"),
            }
        }
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
            bar.finish_with_message(format!("✗ `{}` exit {}", program, o.status).bright_red().to_string());
            CleanOutcome {
                id: t.id.clone(),
                name: t.name.clone(),
                bytes_freed: freed,
                success: false,
                message: if err.is_empty() { format!("exit {}", o.status) } else { err },
            }
        }
        Err(e) => {
            // The most common failure mode is "executable not on
            // PATH" (sdkmanager / rustup / brew / etc. not installed
            // or not in the user's PATH). The raw OS message ("No
            // such file or directory (os error 2)") doesn't tell the
            // user anything useful — phrase it directly instead.
            let (short, long) = if e.kind() == std::io::ErrorKind::NotFound {
                (
                    format!("`{program}` is not installed or not on PATH"),
                    format!(
                        "`{program}` is not installed or not on PATH — install it (or add its \
                         install location to PATH) and re-run, or pick a different cleanup \
                         method."
                    ),
                )
            } else {
                (format!("failed to run `{program}`: {e}"), e.to_string())
            };
            bar.finish_with_message(format!("✗ {short}").bright_red().to_string());
            CleanOutcome {
                id: t.id.clone(),
                name: t.name.clone(),
                bytes_freed: 0,
                success: false,
                message: long,
            }
        }
    }
}

/// Sum size of a path on disk (file or dir).
fn dir_size(p: &Path) -> u64 {
    if let Ok(m) = std::fs::symlink_metadata(p)
        && m.is_file()
    {
        return crate::sizing::actual_size(&m);
    }
    let mut total = 0u64;
    for e in WalkDir::new(p).follow_links(false).into_iter().flatten() {
        if e.file_type().is_file()
            && let Ok(m) = e.metadata()
        {
            total += crate::sizing::actual_size(&m);
        }
    }
    total
}

/// Delete a path entirely (file or directory tree), invoking `tick(bytes)`
/// per file removed so callers can drive a progress bar.
fn delete_path(path: &Path, mut tick: impl FnMut(u64)) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || meta.is_file() {
        let sz = crate::sizing::actual_size(&meta);
        std::fs::remove_file(path)?;
        tick(sz);
        return Ok(());
    }
    delete_dir_tree(path, &mut tick);
    let _ = std::fs::remove_dir(path); // best-effort
    Ok(())
}

/// Empty a directory but keep the directory itself.
fn delete_contents(path: &Path, mut tick: impl FnMut(u64)) -> std::io::Result<()> {
    if !path.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let p = entry.path();
        let meta = entry.metadata()?;
        if meta.file_type().is_symlink() || meta.is_file() {
            let sz = crate::sizing::actual_size(&meta);
            let _ = std::fs::remove_file(&p);
            tick(sz);
        } else {
            delete_dir_tree(&p, &mut tick);
            let _ = std::fs::remove_dir(&p);
        }
    }
    Ok(())
}

/// Best effort: entries that can't be removed are left in place.
fn delete_dir_tree(dir: &Path, tick: &mut impl FnMut(u64)) {
    // First pass: delete all files (deepest first so dirs end up empty).
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in WalkDir::new(dir).contents_first(true).follow_links(false).into_iter().flatten() {
        let p = entry.path();
        if entry.file_type().is_symlink() || entry.file_type().is_file() {
            let sz = entry.metadata().map_or(0, |m| crate::sizing::actual_size(&m));
            let _ = std::fs::remove_file(p);
            tick(sz);
        } else if entry.file_type().is_dir() && p != dir {
            dirs.push(p.to_path_buf());
        }
    }
    for d in dirs {
        let _ = std::fs::remove_dir(d);
    }
}
