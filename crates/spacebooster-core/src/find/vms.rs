//! Virtual machines: each machine with its size and when it was last used,
//! one group per tool. They hold whole systems and the user's files inside them, so nothing is
//! ever ticked; removal goes to quarantine.
//!
//! - Parallels (`~/Parallels`, `~/Documents/Parallels`), UTM (its container's Documents),
//!   `VMware` (`Virtual Machines.localized` on macOS, `Documents\Virtual Machines` on Windows,
//!   `~/vmware` on Linux), `VirtualBox` (`~/VirtualBox VMs`), Lima (`~/.lima`).
//! - Last used: the newest file inside, since a running machine writes its disk.
//! - A running machine is never offered: the tool's own list says so (`prlctl`, `utmctl`,
//!   `vmrun`, `VBoxManage`, Lima's `ha.pid`), and anything written in the last 10 minutes
//!   counts as running when the tool can't be asked.

use std::path::{Path, PathBuf};

use super::{
    engine::Scan,
    fsinfo,
    layout::TargetOs,
    model::{
        Action, FileType, Finding, FindingKind, Group, Icon, Msg, OsCommand, RiskLevel, Section, UsedSource,
    },
};

/// Written this recently means it's running.
const RECENT_SECS: i64 = 10 * 60;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Parallels,
    Utm,
    Vmware,
    VirtualBox,
    Lima,
}

impl Tool {
    const ALL: [Tool; 5] = [Tool::Parallels, Tool::Utm, Tool::Vmware, Tool::VirtualBox, Tool::Lima];

    fn id(self) -> &'static str {
        match self {
            Tool::Parallels => "parallels",
            Tool::Utm => "utm",
            Tool::Vmware => "vmware",
            Tool::VirtualBox => "virtualbox",
            Tool::Lima => "lima",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Tool::Parallels => "Parallels",
            Tool::Utm => "UTM",
            Tool::Vmware => "VMware",
            Tool::VirtualBox => "VirtualBox",
            Tool::Lima => "Lima",
        }
    }

    /// Folders holding machines, and the bundle extension (if machines are bundles).
    fn places(self, scan: &Scan<'_>) -> (Vec<PathBuf>, Option<&'static str>) {
        let l = scan.layout();
        match (self, l.os) {
            (Tool::Parallels, TargetOs::MacOs) => {
                (vec![l.home_path("Parallels"), l.documents.join("Parallels")], Some("pvm"))
            }
            (Tool::Utm, TargetOs::MacOs) => {
                (vec![l.library("Containers/com.utmapp.UTM/Data/Documents")], Some("utm"))
            }
            (Tool::Vmware, TargetOs::MacOs) => (
                vec![
                    l.home_path("Virtual Machines.localized"),
                    l.documents.join("Virtual Machines.localized"),
                ],
                Some("vmwarevm"),
            ),
            (Tool::Vmware, TargetOs::Windows) => (vec![l.documents.join("Virtual Machines")], None),
            (Tool::Vmware, TargetOs::Linux) => (vec![l.home_path("vmware")], None),
            (Tool::VirtualBox, _) => (vec![l.home_path("VirtualBox VMs")], None),
            (Tool::Lima, TargetOs::MacOs | TargetOs::Linux) => (vec![l.home_path(".lima")], None),
            _ => (Vec::new(), None),
        }
    }

    /// What the tool says is running: names, or paths of machine files, lower-cased.
    fn running(self, scan: &Scan<'_>) -> Option<String> {
        let (program, args): (&str, &[&str]) = match self {
            Tool::Parallels => ("prlctl", &["list", "--output", "name", "--no-header"]),
            Tool::Utm => ("utmctl", &["list"]),
            Tool::Vmware => ("vmrun", &["list"]),
            Tool::VirtualBox => ("VBoxManage", &["list", "runningvms"]),
            Tool::Lima => return None,
        };
        if !scan.runner().has_program(program) {
            return None;
        }
        let out = scan
            .runner()
            .run(&OsCommand::new(program, args))
            .ok()
            .filter(super::runner::CmdOutput::success)?;
        Some(match self {
            // `utmctl list`: "UUID  Status  Name"; keep the started ones.
            Tool::Utm => out
                .stdout
                .lines()
                .filter(|l| l.split_whitespace().nth(1).is_some_and(|s| s.eq_ignore_ascii_case("started")))
                .collect::<Vec<_>>()
                .join("\n")
                .to_lowercase(),
            _ => out.stdout.to_lowercase(),
        })
    }
}

/// A machine folder: a bundle with the right extension, or any folder for tools without one
/// (Lima's `_config` and `_cache` are its own).
fn machines(dir: &Path, ext: Option<&str>) -> Vec<PathBuf> {
    fsinfo::children(dir)
        .into_iter()
        .filter(|p| fsinfo::lstat(p).is_some_and(|s| s.is_dir))
        .filter(|p| {
            let n = fsinfo::name_of(p);
            match ext {
                Some(e) => fsinfo::has_ext(&n, e),
                None => !n.starts_with('_') && !n.starts_with('.'),
            }
        })
        .collect()
}

fn display_name(p: &Path) -> String {
    p.file_stem().map_or_else(|| fsinfo::name_of(p), |s| s.to_string_lossy().into_owned())
}

fn is_running(
    tool: Tool,
    path: &Path,
    name: &str,
    listed: Option<&str>,
    newest: Option<i64>,
    now: i64,
) -> bool {
    if tool == Tool::Lima && path.join("ha.pid").exists() {
        return true;
    }
    match listed {
        Some(text) => {
            let name = name.to_lowercase();
            let path = path.to_string_lossy().to_lowercase();
            text.lines().any(|l| {
                let l = l.trim().trim_matches('"');
                l == name
                    || l.starts_with(&format!("{name}\" "))
                    || l.contains(&path)
                    || l.ends_with(&format!(" {name}"))
            })
        }
        None => newest.is_some_and(|t| now - t < RECENT_SECS),
    }
}

fn tool_group(scan: &Scan<'_>, tool: Tool) -> Group {
    let mut g = Group::new(
        &format!("vms.{}", tool.id()),
        Section::Vms,
        Icon::VirtualMachine,
        Msg::new("vms-tool-title").text("tool", tool.name()),
        Msg::new("vms-why"),
    );
    let (places, ext) = tool.places(scan);
    let found: Vec<PathBuf> = places.iter().flat_map(|d| machines(d, ext)).collect();
    if found.is_empty() {
        return g;
    }
    let listed = tool.running(scan);
    let now = scan.ctx.now;
    for path in found {
        if scan.cancelled() {
            break;
        }
        if g.items.iter().any(|f| f.path == path) {
            continue;
        }
        let u = fsinfo::usage(&path, scan.os(), scan.cancel);
        if u.bytes == 0 {
            continue;
        }
        let name = display_name(&path);
        let newest = u.newest_mtime.filter(|t| *t <= now + 86_400);
        let action = if is_running(tool, &path, &name, listed.as_deref(), newest, now) {
            Action::None { reason: Msg::new("vms-running") }
        } else {
            Action::quarantine()
        };
        g.items.push(
            Finding::new(
                &g.id,
                path,
                u.bytes,
                FindingKind::Folder,
                FileType::VirtualMachine,
                RiskLevel::Moderate,
                action,
            )
            .label(Msg::new("vms-machine").text("name", name))
            .used(newest, UsedSource::Used)
            .personal(true)
            .recommended(false),
        );
    }
    g
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    for tool in Tool::ALL {
        if scan.cancelled() {
            return;
        }
        let mut g = tool_group(scan, tool);
        if g.items.is_empty() {
            continue;
        }
        g.items.sort_by_key(|f| f.last_used.unwrap_or(i64::MIN));
        emit(g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_machines_are_matched_by_name_or_path() {
        let p = Path::new("/Users/a/Parallels/Windows 11.pvm");
        assert!(is_running(Tool::Parallels, p, "Windows 11", Some("windows 11\n"), None, 0));
        assert!(!is_running(Tool::Parallels, p, "Windows 11", Some("ubuntu\n"), None, 0));
        let vbox = "\"ubuntu\" {1234-5678}\n";
        assert!(is_running(
            Tool::VirtualBox,
            Path::new("/h/VirtualBox VMs/ubuntu"),
            "ubuntu",
            Some(vbox),
            None,
            0
        ));
        let vmrun = "total running vms: 1\n/users/a/virtual machines.localized/win.vmwarevm/win.vmx\n";
        let vm = Path::new("/Users/a/Virtual Machines.localized/win.vmwarevm");
        assert!(is_running(Tool::Vmware, vm, "win", Some(vmrun), None, 0));
        // Nobody to ask: written just now means running.
        assert!(is_running(Tool::VirtualBox, Path::new("/x"), "x", None, Some(1000), 1100));
        assert!(!is_running(Tool::VirtualBox, Path::new("/x"), "x", None, Some(0), 100_000));
    }
}
