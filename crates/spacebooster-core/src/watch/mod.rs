//! The low-space watcher: an optional check the OS scheduler runs every hour,
//! with no process of ours left running in between.
//!
//! - [`WatchSettings`]: what the app's Settings switched on (`watch.json` in the state folder).
//! - [`check`]: which drives fell under the threshold, and whether the monthly reminder is due,
//!   remembering what was said ([`WatchState`], `watch-state.json`) so nobody is nagged.
//! - [`notify`]: one notification through the [`Runner`], with a button that opens the app on
//!   its summary.
//! - [`schedule`]: registering the hourly `spacebooster watch --once` with the OS scheduler.
//!
//! Every OS call goes through the engine's [`Runner`] and every file under a given folder, so
//! tests never reach the real scheduler or notification service.

pub mod notify;
pub mod schedule;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use crate::find::{
    FindContext, FindOptions, find_all,
    model::{Msg, OsCommand, Section},
    runner::DriveSpace,
};

/// The app's desktop / bundle / Flatpak id, also the scheduler entries' stem.
pub const APP_ID: &str = "com.amazynk.Spacebooster";

/// Free-space thresholds Settings offers, in percent of the drive.
pub const THRESHOLDS: [u8; 4] = [5, 10, 15, 20];

const DAY: i64 = 86_400;
/// A drive that stays low is mentioned again after this long.
pub const REALERT_SECS: i64 = DAY;
/// The reminder's period.
pub const MONTH_SECS: i64 = 30 * DAY;
/// The reminder stays quiet when there's less than this to free.
pub const MIN_REMINDER_BYTES: u64 = 1_000_000_000;
/// Drives smaller than this (boot partitions, card readers) are never watched.
const MIN_DRIVE_BYTES: u64 = 2_000_000_000;

/// What Settings switched on. Both off by default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchSettings {
    /// Warn when a drive's free space falls under `threshold_percent`.
    pub low_space: bool,
    pub threshold_percent: u8,
    /// Once a month: "you could free X".
    pub monthly: bool,
}

impl Default for WatchSettings {
    fn default() -> Self {
        Self { low_space: false, threshold_percent: 10, monthly: false }
    }
}

impl WatchSettings {
    /// Whether the scheduled check is needed at all.
    pub fn any(&self) -> bool {
        self.low_space || self.monthly
    }

    pub fn path(dir: &Path) -> PathBuf {
        dir.join("watch.json")
    }

    /// Read from `dir`; the defaults (everything off) when missing or unreadable.
    pub fn load(dir: &Path) -> Self {
        read_json(&Self::path(dir))
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        write_json(&Self::path(dir), self)
    }

    /// Index of the threshold in [`THRESHOLDS`] (the default when it isn't one of them).
    pub fn threshold_index(&self) -> usize {
        THRESHOLDS.iter().position(|t| *t == self.threshold_percent).unwrap_or(1)
    }
}

/// What the watcher already said, so a drive that stays full is mentioned once a day at most.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchState {
    /// Drives currently under the threshold, with when they were last mentioned.
    pub alerted: BTreeMap<PathBuf, i64>,
    /// When the monthly reminder was last due (or switched on).
    pub last_reminder: Option<i64>,
}

impl WatchState {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join("watch-state.json")
    }

    pub fn load(dir: &Path) -> Self {
        read_json(&Self::path(dir))
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        write_json(&Self::path(dir), self)
    }
}

/// Something worth a notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    LowSpace { drive: DriveSpace },
    Reminder { bytes: u64 },
}

impl Notice {
    pub fn title(&self) -> Msg {
        match self {
            Notice::LowSpace { drive } => Msg::new("watch-low-title").text("drive", drive_label(drive)),
            Notice::Reminder { .. } => Msg::new("watch-reminder-title"),
        }
    }

    pub fn body(&self) -> Msg {
        match self {
            Notice::LowSpace { drive } => Msg::new("watch-low-body").bytes("bytes", drive.free_bytes),
            Notice::Reminder { bytes } => Msg::new("watch-reminder-body").bytes("bytes", *bytes),
        }
    }
}

/// The drive's name as people know it: its label, else where it's mounted.
pub fn drive_label(d: &DriveSpace) -> String {
    if d.name.is_empty() || d.name.starts_with("/dev/") || d.name == "fake" {
        d.mount.display().to_string()
    } else {
        d.name.clone()
    }
}

/// Free space under `threshold_percent` of the drive.
pub fn is_low(d: &DriveSpace, threshold_percent: u8) -> bool {
    d.total_bytes > 0
        && u128::from(d.free_bytes) * 100 < u128::from(d.total_bytes) * u128::from(threshold_percent)
}

/// What to say now. `estimate` (what a search could safely free) runs only when the monthly
/// reminder is due. Updates `state`.
pub fn check(
    drives: &[DriveSpace],
    settings: &WatchSettings,
    state: &mut WatchState,
    now: i64,
    estimate: impl FnOnce() -> u64,
) -> Vec<Notice> {
    let mut out = Vec::new();
    if settings.low_space {
        let watched: Vec<&DriveSpace> =
            drives.iter().filter(|d| !d.removable && d.total_bytes >= MIN_DRIVE_BYTES).collect();
        // Forget drives that recovered (or went away), so they're mentioned at once next time.
        state
            .alerted
            .retain(|m, _| watched.iter().any(|d| &d.mount == m && is_low(d, settings.threshold_percent)));
        for d in watched {
            if !is_low(d, settings.threshold_percent) {
                continue;
            }
            let due = state.alerted.get(&d.mount).is_none_or(|t| now - t >= REALERT_SECS);
            if due {
                state.alerted.insert(d.mount.clone(), now);
                out.push(Notice::LowSpace { drive: d.clone() });
            }
        }
    } else {
        state.alerted.clear();
    }
    if settings.monthly {
        match state.last_reminder {
            // Just switched on: the first reminder comes a month from now.
            None => state.last_reminder = Some(now),
            Some(t) if now - t >= MONTH_SECS => {
                state.last_reminder = Some(now);
                let bytes = estimate();
                if bytes >= MIN_REMINDER_BYTES {
                    out.push(Notice::Reminder { bytes });
                }
            }
            Some(_) => {}
        }
    } else {
        state.last_reminder = None;
    }
    out
}

/// What the default "Find space" would safely free: the sections whose findings can be ticked
/// for the user (large files and duplicates never are).
pub fn estimate(ctx: &Arc<FindContext>) -> u64 {
    let opts = FindOptions {
        sections: Some(vec![Section::Caches, Section::System, Section::Downloads, Section::Trash]),
        ..FindOptions::default()
    };
    find_all(Arc::clone(ctx), opts).summary.recommended_bytes
}

/// One scheduled run: check, notify, remember. `render` turns messages into the user's
/// language; `app` is the command that starts Spacebooster (`app --summary` is added).
pub fn run_once(
    ctx: &Arc<FindContext>,
    dir: &Path,
    app: &OsCommand,
    render: &dyn Fn(&Msg) -> String,
) -> Vec<(Notice, Result<(), String>)> {
    let settings = WatchSettings::load(dir);
    let mut state = WatchState::load(dir);
    let drives = ctx.runner.drives();
    let notices = check(&drives, &settings, &mut state, ctx.now, || estimate(ctx));
    let _ = state.save(dir);
    let open = with_args(app, &["app", "--summary"]);
    let label = render(&Msg::new("watch-open"));
    notices
        .into_iter()
        .map(|n| {
            let sent = notify::send(
                ctx.runner.as_ref(),
                ctx.layout.os,
                &render(&n.title()),
                &render(&n.body()),
                &label,
                &open,
            );
            (n, sent)
        })
        .collect()
}

/// How this copy of Spacebooster is started from outside: inside Flatpak through `flatpak run`,
/// as an `AppImage` through the `AppImage` file, else the executable itself. `var` reads the
/// environment (a closure, so tests give their own).
pub fn self_command(exe: &Path, var: &dyn Fn(&str) -> Option<OsString>) -> OsCommand {
    if let Some(id) = var("FLATPAK_ID").filter(|v| !v.is_empty()) {
        let id = id.to_string_lossy().into_owned();
        return OsCommand::new("flatpak", &["run", "--command=spacebooster", &id]);
    }
    if let Some(image) = var("APPIMAGE").filter(|v| !v.is_empty()) {
        return OsCommand::new(&image.to_string_lossy(), &[]);
    }
    OsCommand::new(&exe.to_string_lossy(), &[])
}

/// Whether this runs inside a Flatpak sandbox (the scheduler is then reached on the host).
pub fn in_flatpak(var: &dyn Fn(&str) -> Option<OsString>) -> bool {
    var("FLATPAK_ID").is_some_and(|v| !v.is_empty())
}

/// `cmd` with `extra` arguments appended.
pub fn with_args(cmd: &OsCommand, extra: &[&str]) -> OsCommand {
    let mut out = cmd.clone();
    out.args.extend(extra.iter().map(|a| (*a).to_string()));
    out
}

fn read_json<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> T {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(value).map_err(std::io::Error::other)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;
    const NONE: Vec<Notice> = Vec::new();

    fn drive(mount: &str, total: u64, free: u64) -> DriveSpace {
        DriveSpace {
            mount: PathBuf::from(mount),
            name: String::new(),
            total_bytes: total * GB,
            free_bytes: free * GB,
            removable: false,
        }
    }

    #[test]
    fn low_drives_are_mentioned_once_a_day() {
        let on = WatchSettings { low_space: true, ..WatchSettings::default() };
        let drives = vec![drive("/", 500, 20), drive("/data", 1000, 300)];
        let mut st = WatchState::default();
        let n = check(&drives, &on, &mut st, 1_000, || 0);
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].title().render_en(), "/ is almost full");
        assert!(n[0].body().render_en().starts_with("Only 20 GB free"), "{}", n[0].body().render_en());
        // An hour later: quiet. A day later: again.
        assert_eq!(check(&drives, &on, &mut st, 1_000 + 3_600, || 0), NONE);
        assert_eq!(check(&drives, &on, &mut st, 1_000 + DAY, || 0).len(), 1);
        // It recovers, then falls again: mentioned at once.
        let better = vec![drive("/", 500, 200)];
        assert_eq!(check(&better, &on, &mut st, 1_000 + DAY + 60, || 0), NONE);
        assert!(st.alerted.is_empty());
        assert_eq!(check(&drives, &on, &mut st, 1_000 + DAY + 120, || 0).len(), 1);
        // Off: nothing, and nothing remembered.
        assert_eq!(check(&drives, &WatchSettings::default(), &mut st, 9_999_999, || 0), NONE);
        assert!(st.alerted.is_empty());
    }

    #[test]
    fn removable_and_tiny_drives_are_ignored_and_thresholds_apply() {
        let mut usb = drive("/media/usb", 64, 1);
        usb.removable = true;
        let boot = drive("/efi", 1, 0);
        let st = &mut WatchState::default();
        let s = WatchSettings { low_space: true, threshold_percent: 5, ..WatchSettings::default() };
        assert_eq!(check(&[usb, boot, drive("/", 100, 6)], &s, st, 0, || 0), NONE);
        let s = WatchSettings { threshold_percent: 10, ..s };
        assert_eq!(check(&[drive("/", 100, 6)], &s, st, 0, || 0).len(), 1);
        assert!(!is_low(&drive("/", 0, 0), 20));
    }

    #[test]
    fn the_reminder_comes_monthly_and_only_when_worth_it() {
        let s = WatchSettings { monthly: true, ..WatchSettings::default() };
        let mut st = WatchState::default();
        let mut asked = 0;
        // Switched on: nothing yet, no search.
        assert_eq!(check(&[], &s, &mut st, 0, || panic!("no search on the first run")), NONE);
        assert_eq!(check(&[], &s, &mut st, MONTH_SECS - 1, || panic!("not due")), NONE);
        let n = check(&[], &s, &mut st, MONTH_SECS, || {
            asked += 1;
            5 * GB
        });
        assert_eq!(n, vec![Notice::Reminder { bytes: 5 * GB }]);
        assert_eq!(n[0].body().render_en(), "You could free 5 GB. Open Spacebooster to review it.");
        // Less than a gigabyte to free: quiet, but the month still counts.
        assert_eq!(check(&[], &s, &mut st, 2 * MONTH_SECS, || GB / 2), NONE);
        assert_eq!(st.last_reminder, Some(2 * MONTH_SECS));
        assert_eq!(asked, 1);
        check(&[], &WatchSettings::default(), &mut st, 3 * MONTH_SECS, || 0);
        assert_eq!(st.last_reminder, None);
    }

    #[test]
    fn settings_and_state_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(WatchSettings::load(dir.path()), WatchSettings::default());
        assert!(!WatchSettings::default().any());
        let s = WatchSettings { low_space: true, threshold_percent: 15, monthly: false };
        s.save(dir.path()).unwrap();
        assert_eq!(WatchSettings::load(dir.path()), s);
        assert_eq!(s.threshold_index(), 2);
        let mut st = WatchState::default();
        st.alerted.insert(PathBuf::from("/"), 42);
        st.save(dir.path()).unwrap();
        assert_eq!(WatchState::load(dir.path()), st);
        std::fs::write(WatchSettings::path(dir.path()), "{ broken").unwrap();
        assert_eq!(WatchSettings::load(dir.path()), WatchSettings::default());
    }

    #[test]
    fn self_command_per_packaging() {
        let none = |_: &str| None;
        assert_eq!(
            self_command(Path::new("/usr/bin/spacebooster"), &none).display(),
            "/usr/bin/spacebooster"
        );
        let flatpak = |k: &str| (k == "FLATPAK_ID").then(|| OsString::from(APP_ID));
        assert_eq!(
            self_command(Path::new("/app/bin/spacebooster"), &flatpak).display(),
            "flatpak run --command=spacebooster com.amazynk.Spacebooster"
        );
        assert!(in_flatpak(&flatpak));
        let appimage = |k: &str| (k == "APPIMAGE").then(|| OsString::from("/home/a/Spacebooster.AppImage"));
        let c =
            with_args(&self_command(Path::new("/tmp/.mount_x/usr/bin/spacebooster"), &appimage), &["watch"]);
        assert_eq!(c.display(), "/home/a/Spacebooster.AppImage watch");
    }
}
