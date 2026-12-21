//! The engine's only door to the operating system: commands, elevation, the system Trash and
//! drive space.
//!
//! Detectors and the executor never call `Command::new`, `trash::delete` or a purge directly;
//! they go through a [`Runner`]. The app uses [`SystemRunner`]; tests use [`FakeRunner`], which
//! answers from a script and records every call, so no test can reach the real system.

use std::{
    collections::{HashMap, HashSet},
    fmt, io,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock, PoisonError},
};

use super::model::OsCommand;

/// What a command printed and how it ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CmdOutput {
    /// Exit code; `-1` when killed by a signal.
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CmdOutput {
    pub fn ok(stdout: impl Into<String>) -> Self {
        Self { status: 0, stdout: stdout.into(), stderr: String::new() }
    }

    pub fn success(&self) -> bool {
        self.status == 0
    }
}

/// A mounted drive and its space.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DriveSpace {
    pub mount: PathBuf,
    pub name: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub removable: bool,
}

/// The operating-system boundary.
pub trait Runner: Send + Sync + fmt::Debug {
    /// Run `cmd` to completion and capture its output.
    fn run(&self, cmd: &OsCommand) -> io::Result<CmdOutput>;
    /// Start `cmd` without waiting for it (an uninstaller or a Settings page the user drives).
    fn launch(&self, cmd: &OsCommand) -> io::Result<()> {
        self.run(cmd).map(|_| ())
    }
    /// Whether `program` can be found on the search path.
    fn has_program(&self, program: &str) -> bool;
    /// Running with administrator / root rights.
    fn is_elevated(&self) -> bool;
    /// Move `path` to the system Trash / Recycle Bin.
    fn move_to_trash(&self, path: &Path) -> Result<(), String>;
    /// Permanently empty the Trash at `bin` (on `drive`). Returns nothing on success.
    fn empty_trash(&self, bin: &Path, drive: &Path) -> Result<(), String>;
    /// Mounted drives with their space.
    fn drives(&self) -> Vec<DriveSpace>;
}

// ───────────────────────────── the real system ─────────────────────────────

/// The real operating system.
#[derive(Debug, Default)]
pub struct SystemRunner {
    elevated: OnceLock<bool>,
}

impl SystemRunner {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Runner for SystemRunner {
    fn run(&self, cmd: &OsCommand) -> io::Result<CmdOutput> {
        let mut c = crate::proc::command(&cmd.program);
        c.args(&cmd.args).stdin(std::process::Stdio::null());
        if let Some(dir) = &cmd.cwd {
            c.current_dir(dir);
        }
        let out = c.output()?;
        Ok(CmdOutput {
            status: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    fn launch(&self, cmd: &OsCommand) -> io::Result<()> {
        let mut c = crate::proc::command(&cmd.program);
        c.args(&cmd.args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = c.spawn()?;
        // Reap it when it exits so it doesn't linger as a zombie.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    fn has_program(&self, program: &str) -> bool {
        find_on_path(program).is_some()
    }

    fn is_elevated(&self) -> bool {
        *self.elevated.get_or_init(detect_elevated)
    }

    fn move_to_trash(&self, path: &Path) -> Result<(), String> {
        trash::delete(path).map_err(|e| e.to_string())
    }

    fn empty_trash(&self, bin: &Path, drive: &Path) -> Result<(), String> {
        let mounts: Vec<PathBuf> = self.drives().into_iter().map(|d| d.mount).collect();
        empty_trash_os(bin, drive, &mounts)
    }

    fn drives(&self) -> Vec<DriveSpace> {
        let disks = sysinfo::Disks::new_with_refreshed_list();
        let mut out: Vec<DriveSpace> = Vec::new();
        for d in disks.list() {
            let mount = d.mount_point().to_path_buf();
            if out.iter().any(|o| o.mount == mount)
                || is_pseudo_mount(&mount, &d.file_system().to_string_lossy())
            {
                continue;
            }
            out.push(DriveSpace {
                mount,
                name: d.name().to_string_lossy().into_owned(),
                total_bytes: d.total_space(),
                free_bytes: d.available_space(),
                removable: d.is_removable(),
            });
        }
        out
    }
}

/// Snap squashfs mounts, boot partitions, container helpers and the like: not where people keep
/// files. `fs` is the mount's file system type (`ext4`, `fuse.lxcfs`, …).
fn is_pseudo_mount(mount: &Path, fs: &str) -> bool {
    // Memory, kernel and package-image file systems; the root stays, whatever it is (a
    // container's root is an overlay).
    const PSEUDO_FS: [&str; 14] = [
        "squashfs",
        "tmpfs",
        "devtmpfs",
        "ramfs",
        "proc",
        "sysfs",
        "cgroup",
        "cgroup2",
        "autofs",
        "efivarfs",
        "nsfs",
        "fuse.lxcfs",
        "fuse.portal",
        "fuse.gvfsd-fuse",
    ];
    let s = mount.to_string_lossy();
    if s != "/" && PSEUDO_FS.contains(&fs) {
        return true;
    }
    s.starts_with("/snap/")
        || s.starts_with("/boot")
        || s.starts_with("/var/lib/snapd")
        // Snap apps' views of host folders (`/var/snap/firefox/common/host-hunspell`).
        || s.starts_with("/var/snap/")
        || s.starts_with("/var/lib/lxcfs")
        || s.starts_with("/run/")
        || s.starts_with("/sys")
        || s.starts_with("/proc")
        || s.starts_with("/System/Volumes/")
        || s == "/dev"
}

/// Search `PATH` (and `PATHEXT` on Windows) for `program`.
pub fn find_on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into())
            .split(';')
            .map(str::to_string)
            .chain(std::iter::once(String::new()))
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path) {
        for ext in &exts {
            let candidate = dir.join(format!("{program}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(unix)]
fn detect_elevated() -> bool {
    rustix::process::geteuid().is_root()
}

#[cfg(windows)]
fn detect_elevated() -> bool {
    // A high (S-1-16-12288) or system (S-1-16-16384) integrity level means an elevated token.
    // `whoami` ships with every Windows since Vista; no unsafe token APIs needed.
    crate::proc::command("whoami")
        .arg("/groups")
        .output()
        .map(|o| {
            let s = String::from_utf8_lossy(&o.stdout);
            s.contains("S-1-16-12288") || s.contains("S-1-16-16384")
        })
        .unwrap_or(false)
}

#[cfg(not(any(unix, windows)))]
fn detect_elevated() -> bool {
    false
}

/// Purge the items of one Trash through the `trash` crate (Windows Recycle Bin, freedesktop
/// Trash): only items whose original location is on `drive`, never a raw delete of the bin.
#[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
fn empty_trash_os(_bin: &Path, drive: &Path, mounts: &[PathBuf]) -> Result<(), String> {
    let items = trash::os_limited::list().map_err(|e| e.to_string())?;
    let on_drive: Vec<trash::TrashItem> = items
        .into_iter()
        .filter(|i| mount_for(&i.original_parent, mounts).as_deref() == Some(drive))
        .collect();
    if on_drive.is_empty() {
        return Ok(());
    }
    trash::os_limited::purge_all(on_drive).map_err(|e| e.to_string())
}

/// macOS: the Finder empties the Trash (all drives at once; there is no per-drive purge).
#[cfg(target_os = "macos")]
fn empty_trash_os(_bin: &Path, _drive: &Path, _mounts: &[PathBuf]) -> Result<(), String> {
    let out = crate::proc::command("osascript")
        .args(["-e", "tell application \"Finder\" to empty trash"])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).into_owned()) }
}

#[cfg(any(target_os = "ios", target_os = "android", not(any(unix, windows))))]
fn empty_trash_os(_bin: &Path, _drive: &Path, _mounts: &[PathBuf]) -> Result<(), String> {
    Err("emptying the Trash is not supported on this system".into())
}

/// The longest mount point containing `path`.
pub fn mount_for(path: &Path, mounts: &[PathBuf]) -> Option<PathBuf> {
    mounts.iter().filter(|m| path.starts_with(m)).max_by_key(|m| m.as_os_str().len()).cloned()
}

// ───────────────────────────── the fake ─────────────────────────────

/// A scripted [`Runner`] for tests and fixture runs. It never touches the system: commands get
/// the scripted output (or an error), Trash operations are recorded (and, if a Trash folder was
/// given, simulated by moving the file there).
#[derive(Debug, Default)]
pub struct FakeRunner {
    elevated: bool,
    programs: HashSet<String>,
    responses: HashMap<String, CmdOutput>,
    calls: Mutex<Vec<OsCommand>>,
    trashed: Mutex<Vec<PathBuf>>,
    emptied: Mutex<Vec<PathBuf>>,
    trash_dir: Option<PathBuf>,
    drives: Vec<DriveSpace>,
}

impl FakeRunner {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn elevated(mut self, on: bool) -> Self {
        self.elevated = on;
        self
    }

    /// Pretend `program` is installed.
    #[must_use]
    pub fn with_program(mut self, program: &str) -> Self {
        self.programs.insert(program.to_string());
        self
    }

    /// Answer `command_line` (program and arguments joined by single spaces) with `output`; the
    /// program counts as installed.
    #[must_use]
    pub fn respond(mut self, command_line: &str, output: CmdOutput) -> Self {
        if let Some(program) = command_line.split(' ').next() {
            self.programs.insert(program.to_string());
        }
        self.responses.insert(command_line.to_string(), output);
        self
    }

    /// Simulate the system Trash by moving trashed paths into `dir`.
    #[must_use]
    pub fn with_trash_dir(mut self, dir: PathBuf) -> Self {
        self.trash_dir = Some(dir);
        self
    }

    #[must_use]
    pub fn with_drive(mut self, drive: DriveSpace) -> Self {
        self.drives.push(drive);
        self
    }

    /// Every command run so far.
    pub fn calls(&self) -> Vec<OsCommand> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Command lines run so far (program and arguments joined by spaces).
    pub fn call_lines(&self) -> Vec<String> {
        self.calls().iter().map(command_line).collect()
    }

    /// Paths sent to the Trash so far.
    pub fn trashed(&self) -> Vec<PathBuf> {
        self.trashed.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Trash bins emptied so far.
    pub fn emptied(&self) -> Vec<PathBuf> {
        self.emptied.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Program and arguments joined by single spaces.
pub fn command_line(cmd: &OsCommand) -> String {
    let mut s = cmd.program.clone();
    for a in &cmd.args {
        s.push(' ');
        s.push_str(a);
    }
    s
}

impl Runner for FakeRunner {
    fn run(&self, cmd: &OsCommand) -> io::Result<CmdOutput> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).push(cmd.clone());
        let line = command_line(cmd);
        self.responses
            .get(&line)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("not scripted: {line}")))
    }

    fn has_program(&self, program: &str) -> bool {
        self.programs.contains(program)
    }

    fn is_elevated(&self) -> bool {
        self.elevated
    }

    fn move_to_trash(&self, path: &Path) -> Result<(), String> {
        let Some(dir) = &self.trash_dir else {
            return Err("no Trash in this fake".into());
        };
        let name = path.file_name().ok_or("no file name")?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        std::fs::rename(path, dir.join(name)).map_err(|e| e.to_string())?;
        self.trashed.lock().unwrap_or_else(PoisonError::into_inner).push(path.to_path_buf());
        Ok(())
    }

    fn empty_trash(&self, bin: &Path, _drive: &Path) -> Result<(), String> {
        self.emptied.lock().unwrap_or_else(PoisonError::into_inner).push(bin.to_path_buf());
        Ok(())
    }

    fn drives(&self) -> Vec<DriveSpace> {
        self.drives.clone()
    }
}

/// A runner that refuses everything: for showing fixture results from the command line.
#[derive(Debug, Default)]
pub struct NullRunner;

impl Runner for NullRunner {
    fn run(&self, cmd: &OsCommand) -> io::Result<CmdOutput> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("commands are disabled: {}", command_line(cmd)),
        ))
    }
    fn has_program(&self, _program: &str) -> bool {
        false
    }
    fn is_elevated(&self) -> bool {
        false
    }
    fn move_to_trash(&self, _path: &Path) -> Result<(), String> {
        Err("the Trash is disabled".into())
    }
    fn empty_trash(&self, _bin: &Path, _drive: &Path) -> Result<(), String> {
        Err("the Trash is disabled".into())
    }
    fn drives(&self) -> Vec<DriveSpace> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn container_and_snap_mounts_are_not_drives() {
        use std::path::Path;
        assert!(super::is_pseudo_mount(Path::new("/var/snap/firefox/common/host-hunspell"), "ext4"));
        assert!(super::is_pseudo_mount(Path::new("/var/lib/lxcfs"), "fuse.lxcfs"));
        assert!(super::is_pseudo_mount(Path::new("/mnt/ram"), "tmpfs"));
        assert!(!super::is_pseudo_mount(Path::new("/"), "overlay"));
        assert!(!super::is_pseudo_mount(Path::new("/"), "tmpfs"));
        assert!(!super::is_pseudo_mount(Path::new("/home"), "btrfs"));
        assert!(!super::is_pseudo_mount(Path::new("/media/usb"), "vfat"));
    }

    use super::*;

    #[test]
    fn fake_runner_answers_only_scripted_commands() {
        let r = FakeRunner::new().respond("snap list --all", CmdOutput::ok("x"));
        assert!(r.has_program("snap"));
        assert_eq!(r.run(&OsCommand::new("snap", &["list", "--all"])).unwrap().stdout, "x");
        assert!(r.run(&OsCommand::new("rm", &["-rf", "/"])).is_err());
        assert_eq!(r.call_lines(), vec!["snap list --all", "rm -rf /"]);
    }

    #[test]
    fn mount_for_picks_longest() {
        let mounts = vec![PathBuf::from("/"), PathBuf::from("/media/usb")];
        assert_eq!(mount_for(Path::new("/media/usb/x"), &mounts), Some(PathBuf::from("/media/usb")));
        assert_eq!(mount_for(Path::new("/home/u"), &mounts), Some(PathBuf::from("/")));
    }
}
