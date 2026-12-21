//! Move to another drive: copy a file or folder to a folder on another drive,
//! check every copied file against the original with BLAKE3, then quarantine the original, so
//! the move can be undone like any other clean-up.
//!
//! Refused when the destination is on the same drive (nothing would be freed), when it lacks
//! room, or when something is already there under the same name. A copy that fails or doesn't
//! match is removed again and the original is left alone.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use super::{
    engine::FindContext,
    execute::{ExecOptions, ExecStatus, execute},
    fsinfo,
    model::{Action, FileType, Finding, FindingKind, RiskLevel},
};

/// Room kept free on the destination beyond the copy itself.
const HEADROOM: u64 = 512 * 1024 * 1024;

/// What a move would do, checked before anything is copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovePlan {
    pub from: PathBuf,
    pub to: PathBuf,
    pub bytes: u64,
    pub files: u64,
}

/// What a move did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    pub plan: MovePlan,
    /// The quarantine session holding the original, when it went there.
    pub quarantine_session: Option<String>,
    /// Why the original stayed, when it did (the copy is complete and checked either way).
    pub original_kept: Option<String>,
}

/// Why a move can't start or didn't finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveError {
    Missing(PathBuf),
    NotAFolder(PathBuf),
    SameDrive,
    AlreadyThere(PathBuf),
    NoRoom { needed: u64, free: u64 },
    Copy(String),
    Mismatch(PathBuf),
    Cancelled,
}

impl std::fmt::Display for MoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MoveError::Missing(p) => write!(f, "{} doesn't exist", p.display()),
            MoveError::NotAFolder(p) => write!(f, "{} isn't a folder", p.display()),
            MoveError::SameDrive => {
                write!(f, "the destination is on the same drive, so nothing would be freed")
            }
            MoveError::AlreadyThere(p) => write!(f, "{} already exists", p.display()),
            MoveError::NoRoom { needed, free } => write!(
                f,
                "not enough room: {} needed, {} free",
                humansize::format_size(*needed, humansize::DECIMAL),
                humansize::format_size(*free, humansize::DECIMAL)
            ),
            MoveError::Copy(e) => write!(f, "copy failed: {e}"),
            MoveError::Mismatch(p) => write!(f, "{} didn't match the original after copying", p.display()),
            MoveError::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for MoveError {}

/// The device a path lives on: the device number on Unix, the drive prefix elsewhere.
fn device_of(path: &Path) -> Option<String> {
    if let Some((dev, _)) = fsinfo::lstat(path).and_then(|s| s.dev_ino) {
        return Some(dev.to_string());
    }
    path.components().next().map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
}

/// Free space on the drive holding `dir`, from the runner's drive list (longest mount match).
fn free_on(ctx: &FindContext, dir: &Path) -> Option<u64> {
    ctx.runner
        .drives()
        .into_iter()
        .filter(|d| dir.starts_with(&d.mount))
        .max_by_key(|d| d.mount.components().count())
        .map(|d| d.free_bytes)
}

/// Check a move of `from` into the folder `to_dir` without changing anything.
pub fn plan(
    ctx: &FindContext,
    from: &Path,
    to_dir: &Path,
    cancel: &AtomicBool,
) -> Result<MovePlan, MoveError> {
    plan_with(ctx, from, to_dir, cancel, false)
}

fn plan_with(
    ctx: &FindContext,
    from: &Path,
    to_dir: &Path,
    cancel: &AtomicBool,
    same_drive_ok: bool,
) -> Result<MovePlan, MoveError> {
    let st = fsinfo::lstat(from).ok_or_else(|| MoveError::Missing(from.to_path_buf()))?;
    if !fsinfo::lstat(to_dir).is_some_and(|s| s.is_dir) {
        return Err(MoveError::NotAFolder(to_dir.to_path_buf()));
    }
    if !same_drive_ok && device_of(from) == device_of(to_dir) {
        return Err(MoveError::SameDrive);
    }
    let name = from.file_name().ok_or_else(|| MoveError::Missing(from.to_path_buf()))?;
    let to = to_dir.join(name);
    if to.symlink_metadata().is_ok() {
        return Err(MoveError::AlreadyThere(to));
    }
    let (bytes, files) = if st.is_dir {
        let u = fsinfo::usage(from, ctx.layout.os, cancel);
        (u.bytes, u.files)
    } else {
        (st.disk, 1)
    };
    if let Some(free) = free_on(ctx, to_dir) {
        let needed = bytes.saturating_add(HEADROOM);
        if free < needed {
            return Err(MoveError::NoRoom { needed, free });
        }
    }
    Ok(MovePlan { from: from.to_path_buf(), to, bytes, files })
}

/// Copy `src` to `dst`, hashing what was read; then hash `dst` as written and compare.
fn copy_checked(src: &Path, dst: &Path, cancel: &AtomicBool) -> Result<(), MoveError> {
    let io_err = |e: io::Error| MoveError::Copy(format!("{}: {e}", src.display()));
    let mut input = fs::File::open(src).map_err(io_err)?;
    let mut output = fs::File::create(dst).map_err(io_err)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(MoveError::Cancelled);
        }
        let n = input.read(&mut buf).map_err(io_err)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        output.write_all(&buf[..n]).map_err(io_err)?;
    }
    output.sync_all().map_err(io_err)?;
    drop(output);
    if let Ok(meta) = fs::metadata(src)
        && let Ok(t) = meta.modified()
        && let Ok(f) = fs::File::options().write(true).open(dst)
    {
        let _ = f.set_modified(t);
    }
    let mut check = blake3::Hasher::new();
    check.update_reader(fs::File::open(dst).map_err(io_err)?).map_err(io_err)?;
    if check.finalize() != hasher.finalize() {
        return Err(MoveError::Mismatch(dst.to_path_buf()));
    }
    Ok(())
}

#[cfg(unix)]
fn copy_link(src: &Path, dst: &Path) -> Result<(), MoveError> {
    let target = fs::read_link(src).map_err(|e| MoveError::Copy(e.to_string()))?;
    std::os::unix::fs::symlink(target, dst).map_err(|e| MoveError::Copy(e.to_string()))
}

#[cfg(not(unix))]
fn copy_link(src: &Path, _dst: &Path) -> Result<(), MoveError> {
    Err(MoveError::Copy(format!("{} is a link, which can't be moved here", src.display())))
}

fn copy_tree(from: &Path, to: &Path, cancel: &AtomicBool) -> Result<(), MoveError> {
    for entry in walkdir::WalkDir::new(from).follow_links(false) {
        let entry = entry.map_err(|e| MoveError::Copy(e.to_string()))?;
        let rel = entry.path().strip_prefix(from).map_err(|e| MoveError::Copy(e.to_string()))?;
        let dst = if rel.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rel) };
        let ft = entry.file_type();
        if ft.is_dir() {
            fs::create_dir_all(&dst).map_err(|e| MoveError::Copy(e.to_string()))?;
        } else if ft.is_symlink() {
            copy_link(entry.path(), &dst)?;
        } else {
            copy_checked(entry.path(), &dst, cancel)?;
        }
    }
    Ok(())
}

/// Move `from` into the folder `to_dir`: check, copy, verify, quarantine the original.
pub fn move_to(
    ctx: &FindContext,
    from: &Path,
    to_dir: &Path,
    cancel: &AtomicBool,
) -> Result<Moved, MoveError> {
    move_with(ctx, from, to_dir, cancel, false)
}

/// [`move_to`] without the other-drive check, for tests, which only have one drive.
#[doc(hidden)]
pub fn move_within_drive_for_tests(
    ctx: &FindContext,
    from: &Path,
    to_dir: &Path,
    cancel: &AtomicBool,
) -> Result<Moved, MoveError> {
    move_with(ctx, from, to_dir, cancel, true)
}

fn move_with(
    ctx: &FindContext,
    from: &Path,
    to_dir: &Path,
    cancel: &AtomicBool,
    same_drive_ok: bool,
) -> Result<Moved, MoveError> {
    let plan = plan_with(ctx, from, to_dir, cancel, same_drive_ok)?;
    if let Err(e) = copy_tree(&plan.from, &plan.to, cancel) {
        // Never leave half a copy behind.
        let _ = if plan.to.is_dir() { fs::remove_dir_all(&plan.to) } else { fs::remove_file(&plan.to) };
        return Err(e);
    }
    let is_dir = plan.from.is_dir();
    let original = Finding::new(
        "handoff.move",
        plan.from.clone(),
        plan.bytes,
        if is_dir { FindingKind::Folder } else { FindingKind::File },
        if is_dir { FileType::Folder } else { super::model::file_type_of(&plan.from) },
        RiskLevel::Low,
        Action::quarantine(),
    );
    let opts = ExecOptions { tag: Some("moved".into()), ..ExecOptions::default() };
    let (session, kept) = match execute(ctx, &[&original], &opts) {
        Ok(report) => match report.outcomes.first().map(|o| &o.status) {
            Some(ExecStatus::Done { .. }) => (report.quarantine_session, None),
            Some(other) => (None, Some(format!("{other:?}"))),
            None => (None, Some("nothing was done".into())),
        },
        Err(e) => (None, Some(e.to_string())),
    };
    Ok(Moved { plan, quarantine_session: session, original_kept: kept })
}
