//! `spacebooster move`: move files or folders to another drive.

use std::{process::ExitCode, sync::atomic::AtomicBool};

use spacebooster_core::find::{FindContext, handoff};

use super::find::Paint;
use crate::{cli::MoveArgs, theme};

/// Exit code when nothing could be moved.
const FAILED: u8 = 1;

pub(crate) fn cmd_move(args: &MoveArgs) -> ExitCode {
    let ctx = FindContext::system();
    let cancel = AtomicBool::new(false);
    let mut failed = 0;
    println!();
    for path in &args.paths {
        let plan = match handoff::plan(&ctx, path, &args.to, &cancel) {
            Ok(p) => p,
            Err(e) => {
                println!("  {}  {}: {e}", "✗".warn(), path.display());
                failed += 1;
                continue;
            }
        };
        let size = theme::human_bytes(plan.bytes);
        if !args.yes {
            println!("  {:>10}  {} → {}", size.strong(), plan.from.display(), plan.to.display());
            continue;
        }
        match handoff::move_to(&ctx, path, &args.to, &cancel) {
            Ok(moved) => {
                println!(
                    "  {}  {:>10}  {} → {}",
                    "✓".good_strong(),
                    size,
                    plan.from.display(),
                    plan.to.display()
                );
                match (&moved.quarantine_session, &moved.original_kept) {
                    (Some(session), _) => {
                        println!(
                            "{}",
                            format!(
                                "      Original in quarantine (session {session}); `spacebooster undo` brings it back"
                            )
                            .dim()
                        );
                    }
                    (None, Some(why)) => {
                        println!(
                            "{}",
                            format!("      Copied and checked, but the original stayed: {why}").warn()
                        );
                    }
                    (None, None) => {}
                }
            }
            Err(e) => {
                println!("  {}  {}: {e}", "✗".warn(), path.display());
                failed += 1;
            }
        }
    }
    if !args.yes && failed < args.paths.len() {
        println!();
        println!(
            "{}",
            "  Nothing moved yet. Add --yes to copy, check and move the originals to quarantine.".dim()
        );
    }
    println!();
    if failed == args.paths.len() { ExitCode::from(FAILED) } else { ExitCode::SUCCESS }
}
