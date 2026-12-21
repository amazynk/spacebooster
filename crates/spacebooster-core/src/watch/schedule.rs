//! Registering the hourly `spacebooster watch --once` with the OS scheduler, so nothing of ours
//! keeps running in between:
//!
//! - Linux with systemd: a user service and timer in `~/.config/systemd/user`.
//! - Linux without systemd: an XDG autostart entry (the check then runs when you sign in).
//! - macOS: a `LaunchAgent` in `~/Library/LaunchAgents`.
//! - Windows: a Task Scheduler task, created with `schtasks`.
//!
//! Files are written under the paths of a [`Layout`]; commands go through the [`Runner`]. In a
//! Flatpak the files go to the host's config folder and the commands run on the host through
//! `flatpak-spawn --host`.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
};

use super::APP_ID;
use crate::find::{
    Layout, TargetOs,
    model::OsCommand,
    runner::{Runner, command_line},
};

/// The systemd units' and autostart entry's stem.
pub const UNIT: &str = "spacebooster-watch";
/// The `LaunchAgent` label.
pub const AGENT_LABEL: &str = "com.amazynk.Spacebooster.watch";
/// The Windows task.
pub const TASK_NAME: &str = r"Spacebooster\Low space check";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerKind {
    SystemdUser,
    XdgAutostart,
    LaunchAgent,
    TaskScheduler,
}

/// The OS scheduler as seen from one layout and runner.
#[derive(Debug)]
pub struct Scheduler<'a> {
    runner: &'a dyn Runner,
    os: TargetOs,
    sys_root: PathBuf,
    home: PathBuf,
    config: PathBuf,
    uid: Option<u32>,
    /// Put in front of every command (`flatpak-spawn --host`).
    host: Vec<String>,
}

impl<'a> Scheduler<'a> {
    pub fn new(layout: &Layout, runner: &'a dyn Runner) -> Self {
        Self {
            runner,
            os: layout.os,
            sys_root: layout.sys_root.clone(),
            home: layout.home.clone(),
            config: layout.xdg_config.clone(),
            uid: layout.uid,
            host: Vec::new(),
        }
    }

    /// Reach the host's scheduler from inside a Flatpak sandbox, whose own config folder is
    /// private to it.
    #[must_use]
    pub fn from_flatpak(mut self) -> Self {
        self.config = self.home.join(".config");
        self.host = vec!["flatpak-spawn".into(), "--host".into()];
        self
    }

    pub fn kind(&self) -> SchedulerKind {
        match self.os {
            TargetOs::Linux if self.sys_root.join("run/systemd/system").is_dir() => {
                SchedulerKind::SystemdUser
            }
            TargetOs::Linux => SchedulerKind::XdgAutostart,
            TargetOs::MacOs => SchedulerKind::LaunchAgent,
            TargetOs::Windows => SchedulerKind::TaskScheduler,
        }
    }

    pub fn service_file(&self) -> PathBuf {
        self.config.join("systemd/user").join(format!("{UNIT}.service"))
    }

    pub fn timer_file(&self) -> PathBuf {
        self.config.join("systemd/user").join(format!("{UNIT}.timer"))
    }

    pub fn autostart_file(&self) -> PathBuf {
        self.config.join("autostart").join(format!("{UNIT}.desktop"))
    }

    pub fn agent_file(&self) -> PathBuf {
        self.home.join("Library/LaunchAgents").join(format!("{AGENT_LABEL}.plist"))
    }

    /// Register `job` (the full command line of the check) to run every hour.
    pub fn install(&self, job: &OsCommand) -> Result<SchedulerKind, String> {
        let kind = self.kind();
        match kind {
            SchedulerKind::SystemdUser => {
                write(&self.service_file(), &systemd_service(job))?;
                write(&self.timer_file(), &systemd_timer())?;
                self.run("systemctl", &["--user", "daemon-reload"])?;
                self.run("systemctl", &["--user", "enable", "--now", &format!("{UNIT}.timer")])?;
            }
            SchedulerKind::XdgAutostart => write(&self.autostart_file(), &autostart_entry(job))?,
            SchedulerKind::LaunchAgent => {
                let file = self.agent_file();
                write(&file, &launch_agent(job))?;
                let domain = self.gui_domain();
                // Replace an earlier registration; it's fine if there was none.
                let _ = self.run("launchctl", &["bootout", &format!("{domain}/{AGENT_LABEL}")]);
                self.run("launchctl", &["bootstrap", &domain, &file.display().to_string()])?;
            }
            SchedulerKind::TaskScheduler => {
                // `conhost --headless` keeps a console window from flashing up every hour.
                let tr = format!("conhost.exe --headless {}", windows_line(job));
                self.run("schtasks", &["/Create", "/F", "/SC", "HOURLY", "/TN", TASK_NAME, "/TR", &tr])?;
            }
        }
        Ok(kind)
    }

    /// Remove the registration (of every kind this system could have, so a switch from one
    /// to another leaves nothing behind).
    pub fn remove(&self) -> Result<(), String> {
        match self.os {
            TargetOs::Linux => {
                if self.timer_file().exists() {
                    // A timer that systemd no longer knows is fine to delete anyway.
                    let _ = self.run("systemctl", &["--user", "disable", "--now", &format!("{UNIT}.timer")]);
                    remove(&self.timer_file())?;
                    remove(&self.service_file())?;
                    let _ = self.run("systemctl", &["--user", "daemon-reload"]);
                }
                remove(&self.autostart_file())
            }
            TargetOs::MacOs => {
                let file = self.agent_file();
                if file.exists() {
                    let _ =
                        self.run("launchctl", &["bootout", &format!("{}/{AGENT_LABEL}", self.gui_domain())]);
                    remove(&file)?;
                }
                Ok(())
            }
            TargetOs::Windows => {
                if self.installed() {
                    self.run("schtasks", &["/Delete", "/F", "/TN", TASK_NAME])?;
                }
                Ok(())
            }
        }
    }

    /// Whether the check is registered.
    pub fn installed(&self) -> bool {
        match self.kind() {
            SchedulerKind::SystemdUser => self.timer_file().exists(),
            SchedulerKind::XdgAutostart => self.autostart_file().exists(),
            SchedulerKind::LaunchAgent => self.agent_file().exists(),
            SchedulerKind::TaskScheduler => self.run("schtasks", &["/Query", "/TN", TASK_NAME]).is_ok(),
        }
    }

    fn gui_domain(&self) -> String {
        format!("gui/{}", self.uid.unwrap_or(501))
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<(), String> {
        let cmd = if let Some((first, rest)) = self.host.split_first() {
            let mut all: Vec<&str> = rest.iter().map(String::as_str).collect();
            all.push(program);
            all.extend_from_slice(args);
            OsCommand::new(first, &all)
        } else {
            OsCommand::new(program, args)
        };
        let out = self.runner.run(&cmd).map_err(|e| format!("{}: {e}", command_line(&cmd)))?;
        if out.success() {
            Ok(())
        } else {
            Err(format!("{} failed: {}", command_line(&cmd), out.stderr.trim()))
        }
    }
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

fn remove(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// One word of a systemd `ExecStart=` (or desktop `Exec=`) line: quoted when it needs to be,
/// `%` doubled for the specifier expansion both formats do.
fn unit_word(w: &str) -> String {
    let w = w.replace('%', "%%");
    if !w.is_empty() && !w.contains([' ', '\t', '"', '\'', '\\', '$', '`', ';']) {
        return w;
    }
    let mut out = String::from("\"");
    for c in w.chars() {
        if matches!(c, '"' | '\\' | '$' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn unit_line(job: &OsCommand) -> String {
    std::iter::once(&job.program).chain(&job.args).map(|w| unit_word(w)).collect::<Vec<_>>().join(" ")
}

fn systemd_service(job: &OsCommand) -> String {
    format!(
        "# Written by Spacebooster (Settings → Reminders). Switch it off there to remove it.\n\
         [Unit]\n\
         Description=Spacebooster low-space check\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart={}\n\
         Nice=19\n\
         IOSchedulingClass=idle\n",
        unit_line(job)
    )
}

fn systemd_timer() -> String {
    format!(
        "# Written by Spacebooster (Settings → Reminders). Switch it off there to remove it.\n\
         [Unit]\n\
         Description=Spacebooster low-space check, every hour\n\
         \n\
         [Timer]\n\
         OnCalendar=hourly\n\
         RandomizedDelaySec=10min\n\
         Persistent=true\n\
         Unit={UNIT}.service\n\
         \n\
         [Install]\n\
         WantedBy=timers.target\n"
    )
}

fn autostart_entry(job: &OsCommand) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Spacebooster low-space check\n\
         Comment=Warns when a drive is almost full. Switch it off in Spacebooster's Settings.\n\
         Exec={}\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         NoDisplay=true\n\
         X-GNOME-Autostart-Delay=120\n",
        unit_line(job)
    )
}

fn plist_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn launch_agent(job: &OsCommand) -> String {
    let mut args = String::new();
    for w in std::iter::once(&job.program).chain(&job.args) {
        let _ = writeln!(args, "\t\t<string>{}</string>", plist_escape(w));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>Label</key>\n\
         \t<string>{AGENT_LABEL}</string>\n\
         \t<key>ProgramArguments</key>\n\
         \t<array>\n\
         {args}\
         \t</array>\n\
         \t<key>StartInterval</key>\n\
         \t<integer>3600</integer>\n\
         \t<key>RunAtLoad</key>\n\
         \t<false/>\n\
         \t<key>ProcessType</key>\n\
         \t<string>Background</string>\n\
         \t<key>LowPriorityIO</key>\n\
         \t<true/>\n\
         \t<key>Nice</key>\n\
         \t<integer>10</integer>\n\
         </dict>\n\
         </plist>\n"
    )
}

/// A Windows command line: words with spaces or quotes in double quotes.
fn windows_line(job: &OsCommand) -> String {
    std::iter::once(&job.program)
        .chain(&job.args)
        .map(|w| {
            if w.is_empty() || w.contains([' ', '\t', '"']) {
                format!("\"{}\"", w.replace('"', "\\\""))
            } else {
                w.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::{FakeRunner, runner::CmdOutput};

    fn job(program: &str) -> OsCommand {
        OsCommand::new(program, &["watch", "--once"])
    }

    #[test]
    fn systemd_timer_is_written_enabled_and_removed() {
        let root = tempfile::tempdir().unwrap();
        let layout = Layout::fake(TargetOs::Linux, root.path());
        std::fs::create_dir_all(root.path().join("run/systemd/system")).unwrap();
        let r = FakeRunner::new()
            .respond("systemctl --user daemon-reload", CmdOutput::ok(""))
            .respond("systemctl --user enable --now spacebooster-watch.timer", CmdOutput::ok(""))
            .respond("systemctl --user disable --now spacebooster-watch.timer", CmdOutput::ok(""));
        let s = Scheduler::new(&layout, &r);
        assert_eq!(s.kind(), SchedulerKind::SystemdUser);
        assert!(!s.installed());
        assert_eq!(s.install(&job("/opt/My Apps/spacebooster")).unwrap(), SchedulerKind::SystemdUser);
        assert!(s.installed());
        let service = std::fs::read_to_string(s.service_file()).unwrap();
        assert!(service.contains("ExecStart=\"/opt/My Apps/spacebooster\" watch --once\n"), "{service}");
        assert!(s.timer_file().starts_with(&layout.xdg_config));
        assert!(std::fs::read_to_string(s.timer_file()).unwrap().contains("OnCalendar=hourly"));
        s.remove().unwrap();
        assert!(!s.installed() && !s.service_file().exists());
        assert_eq!(
            r.call_lines(),
            [
                "systemctl --user daemon-reload",
                "systemctl --user enable --now spacebooster-watch.timer",
                "systemctl --user disable --now spacebooster-watch.timer",
                "systemctl --user daemon-reload",
            ]
        );
    }

    #[test]
    fn without_systemd_an_autostart_entry() {
        let root = tempfile::tempdir().unwrap();
        let layout = Layout::fake(TargetOs::Linux, root.path());
        let r = FakeRunner::new();
        let s = Scheduler::new(&layout, &r);
        assert_eq!(s.install(&job("/usr/bin/spacebooster")).unwrap(), SchedulerKind::XdgAutostart);
        let entry = std::fs::read_to_string(s.autostart_file()).unwrap();
        assert!(entry.contains("Exec=/usr/bin/spacebooster watch --once\n"));
        s.remove().unwrap();
        assert!(!s.installed());
        assert!(r.call_lines().is_empty(), "no commands for autostart");
    }

    #[test]
    fn flatpak_reaches_the_host() {
        let root = tempfile::tempdir().unwrap();
        let mut layout = Layout::fake(TargetOs::Linux, root.path());
        layout.xdg_config = layout.home.join(".var/app").join(APP_ID).join("config");
        std::fs::create_dir_all(root.path().join("run/systemd/system")).unwrap();
        let r = FakeRunner::new()
            .respond("flatpak-spawn --host systemctl --user daemon-reload", CmdOutput::ok(""))
            .respond(
                "flatpak-spawn --host systemctl --user enable --now spacebooster-watch.timer",
                CmdOutput::ok(""),
            );
        let s = Scheduler::new(&layout, &r).from_flatpak();
        s.install(&job("flatpak")).unwrap();
        assert!(s.timer_file().starts_with(layout.home.join(".config")));
    }

    #[test]
    fn launch_agent_and_task_scheduler() {
        let root = tempfile::tempdir().unwrap();
        let layout = Layout::fake(TargetOs::MacOs, root.path());
        let r = FakeRunner::new();
        let s = Scheduler::new(&layout, &r);
        // launchctl isn't scripted, so loading fails, but the plist was written first.
        assert!(s.install(&job("/Applications/Spacebooster.app/Contents/MacOS/spacebooster")).is_err());
        let plist = std::fs::read_to_string(s.agent_file()).unwrap();
        assert!(plist.contains("<string>com.amazynk.Spacebooster.watch</string>"));
        assert!(plist.contains("<integer>3600</integer>"));
        assert_eq!(r.call_lines()[1], format!("launchctl bootstrap gui/1000 {}", s.agent_file().display()));

        let layout = Layout::fake(TargetOs::Windows, root.path());
        let tr = r#"conhost.exe --headless "C:\Program Files\Spacebooster\spacebooster.exe" watch --once"#;
        let create = format!(r"schtasks /Create /F /SC HOURLY /TN Spacebooster\Low space check /TR {tr}");
        let r = FakeRunner::new().respond(&create, CmdOutput::ok("SUCCESS"));
        let s = Scheduler::new(&layout, &r);
        assert_eq!(
            s.install(&job(r"C:\Program Files\Spacebooster\spacebooster.exe")).unwrap(),
            SchedulerKind::TaskScheduler
        );
        assert!(!s.installed(), "the query isn't scripted: not registered");
        s.remove().unwrap();
    }

    #[test]
    fn unit_words_are_quoted() {
        assert_eq!(unit_word("plain"), "plain");
        assert_eq!(unit_word("100%"), "100%%");
        assert_eq!(unit_word("a b"), "\"a b\"");
        assert_eq!(unit_word("say \"x\""), "\"say \\\"x\\\"\"");
    }
}
