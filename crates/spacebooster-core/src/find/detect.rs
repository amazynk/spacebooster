//! Which areas this computer has: quick checks for programs on the `PATH`,
//! installed apps and a few well-known folders, through the [`Layout`] and [`Runner`] so tests
//! run against fake homes for every OS. No scanning; a few hundred `stat` calls at most.
//!
//! Files, Apps and System are always present. The other areas are shown only when at least one
//! of their signals is found, so an everyday user never sees "Developer" or "VMs & containers".

use std::path::{Path, PathBuf};

use super::{
    goals::Area,
    layout::{Layout, TargetOs},
    runner::Runner,
};

/// Programs whose presence turns developer mode on by itself.
pub const DEVELOPER_TOOLS: [&str; 12] = [
    "cargo",
    "go",
    "node",
    "npm",
    "python3",
    "java",
    "dotnet",
    "gradle",
    "mvn",
    "flutter",
    "xcodebuild",
    "docker",
];

/// One way to tell an area is used here.
#[derive(Debug, Clone, Copy)]
enum Check {
    /// A program on the `PATH`.
    Program(&'static str),
    /// A path under the home folder (`/` separated), on any OS.
    Home(&'static str),
    /// An installed app whose name starts with this: `Name*.app` in `/Applications` or
    /// `~/Applications` on macOS, a folder in Program Files on Windows. `Vendor/Name` looks one
    /// folder down.
    App(&'static str),
}

/// A signal: what to show ("Steam") and how to check it, on which systems.
struct Signal {
    name: &'static str,
    check: Check,
    os: &'static [TargetOs],
}

const ALL: &[TargetOs] = &[TargetOs::MacOs, TargetOs::Windows, TargetOs::Linux];
const MAC: &[TargetOs] = &[TargetOs::MacOs];
const WIN: &[TargetOs] = &[TargetOs::Windows];
const LINUX: &[TargetOs] = &[TargetOs::Linux];
const MAC_WIN: &[TargetOs] = &[TargetOs::MacOs, TargetOs::Windows];

const fn s(name: &'static str, check: Check, os: &'static [TargetOs]) -> Signal {
    Signal { name, check, os }
}

use Check::{App, Home, Program};

const DEVELOPER: &[Signal] = &[
    s("Xcode", App("Xcode"), MAC),
    s("Android Studio", App("Android Studio"), MAC_WIN),
    s("Android SDK", Home("Library/Android/sdk"), MAC),
    s("Android SDK", Home("Android/Sdk"), LINUX),
];

const GAMES: &[Signal] = &[
    s("Steam", App("Steam"), MAC),
    s("Steam", Home("Library/Application Support/Steam"), MAC),
    s("Steam", App("Steam"), WIN),
    s("Steam", Home(".steam"), LINUX),
    s("Steam", Home(".local/share/Steam"), LINUX),
    s("Epic Games", App("Epic Games Launcher"), MAC),
    s("Epic Games", App("Epic Games"), WIN),
    s("Battle.net", App("Battle.net"), MAC_WIN),
    s("GOG Galaxy", App("GOG Galaxy"), MAC_WIN),
    s("EA app", App("EA Games"), WIN),
    s("Ubisoft Connect", App("Ubisoft"), WIN),
    s("Heroic", Home(".config/heroic"), LINUX),
    s("Lutris", Program("lutris"), LINUX),
];

const VIDEO: &[Signal] = &[
    s("Final Cut Pro", App("Final Cut Pro"), MAC),
    s("Premiere Pro", App("Adobe Premiere Pro"), MAC),
    s("Premiere Pro", App("Adobe/Adobe Premiere Pro"), WIN),
    s("DaVinci Resolve", App("DaVinci Resolve"), MAC),
    s("DaVinci Resolve", App("Blackmagic Design"), WIN),
    s("DaVinci Resolve", Program("resolve"), LINUX),
    s("OBS", App("OBS"), MAC),
    s("OBS", App("obs-studio"), WIN),
    s("OBS", Program("obs"), LINUX),
    s("Kdenlive", Program("kdenlive"), LINUX),
];

const PHOTOS: &[Signal] = &[
    s("Lightroom Classic", App("Adobe Lightroom Classic"), MAC),
    s("Lightroom", Home("Pictures/Lightroom"), MAC_WIN),
    s("Capture One", App("Capture One"), MAC_WIN),
    s("darktable", Program("darktable"), LINUX),
    s("darktable", Home(".config/darktable"), LINUX),
];

const MUSIC: &[Signal] = &[
    s("Logic Pro", App("Logic Pro"), MAC),
    s("GarageBand", App("GarageBand"), MAC),
    s("Ableton Live", App("Ableton Live"), MAC),
    s("Ableton Live", App("Ableton"), WIN),
    s("FL Studio", App("FL Studio"), MAC),
    s("FL Studio", App("Image-Line"), WIN),
    s("Native Instruments", App("Native Access"), MAC),
    s("Native Instruments", App("Native Instruments"), WIN),
    s("Ardour", Program("ardour"), LINUX),
    s("Bitwig Studio", Program("bitwig-studio"), LINUX),
];

const AI: &[Signal] = &[
    s("Ollama", Program("ollama"), ALL),
    s("Ollama", Home(".ollama"), ALL),
    s("LM Studio", App("LM Studio"), MAC_WIN),
    s("LM Studio", Home(".lmstudio"), ALL),
    s("Hugging Face", Home(".cache/huggingface"), ALL),
    s("GPT4All", App("GPT4All"), MAC_WIN),
    s("Jan", App("Jan"), MAC_WIN),
    s("conda", Program("conda"), ALL),
    s("mamba", Program("mamba"), ALL),
];

const VMS: &[Signal] = &[
    s("Docker", Program("docker"), ALL),
    s("Podman", Program("podman"), ALL),
    s("OrbStack", Program("orbctl"), MAC),
    s("Lima", Program("limactl"), MAC_WIN),
    s("Parallels", App("Parallels Desktop"), MAC),
    s("Parallels", Home("Parallels"), MAC),
    s("VMware", App("VMware"), MAC_WIN),
    s("UTM", App("UTM"), MAC),
    s("VirtualBox", Program("VBoxManage"), ALL),
    s("VirtualBox", App("Oracle/VirtualBox"), WIN),
    s("Vagrant", Program("vagrant"), ALL),
];

fn signals(area: Area) -> &'static [Signal] {
    match area {
        Area::Files | Area::Apps | Area::System => &[],
        Area::Developer => DEVELOPER,
        Area::Games => GAMES,
        Area::Video => VIDEO,
        Area::Photos => PHOTOS,
        Area::Music => MUSIC,
        Area::Ai => AI,
        Area::Vms => VMS,
    }
}

/// An area found on this computer, with what gave it away ("Steam", "cargo").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundArea {
    pub area: Area,
    /// Names of the signals found, without repeats; empty for the always-present areas.
    pub signals: Vec<&'static str>,
}

/// Every area present here, in [`Area::ALL`] order.
pub fn areas(layout: &Layout, runner: &dyn Runner) -> Vec<FoundArea> {
    let apps = AppFolders::new(layout);
    Area::ALL
        .into_iter()
        .filter_map(|area| {
            let mut found: Vec<&'static str> = Vec::new();
            if area == Area::Developer {
                found.extend(DEVELOPER_TOOLS.iter().copied().filter(|t| runner.has_program(t)));
            }
            for sig in signals(area).iter().filter(|s| s.os.contains(&layout.os)) {
                if !found.contains(&sig.name) && check(sig.check, layout, runner, &apps) {
                    found.push(sig.name);
                }
            }
            (area.always_present() || !found.is_empty()).then_some(FoundArea { area, signals: found })
        })
        .collect()
}

/// The developer tools on the `PATH`, as the developer switch reports them.
pub fn developer_tools(runner: &dyn Runner) -> Vec<&'static str> {
    DEVELOPER_TOOLS.iter().copied().filter(|t| runner.has_program(t)).collect()
}

fn check(c: Check, layout: &Layout, runner: &dyn Runner, apps: &AppFolders) -> bool {
    match c {
        Program(p) => runner.has_program(p),
        Home(rel) => layout.home_path(rel).symlink_metadata().is_ok(),
        App(prefix) => apps.has(prefix),
    }
}

/// The names in the folders where apps are installed, read once.
struct AppFolders {
    dirs: Vec<PathBuf>,
    names: Vec<String>,
}

impl AppFolders {
    fn new(layout: &Layout) -> Self {
        let dirs: Vec<PathBuf> = match layout.os {
            TargetOs::MacOs => vec![layout.sys("Applications"), layout.home_path("Applications")],
            TargetOs::Windows => layout.program_files.clone(),
            TargetOs::Linux => Vec::new(),
        };
        let names = dirs.iter().flat_map(|d| list(d)).collect();
        Self { dirs, names }
    }

    fn has(&self, prefix: &str) -> bool {
        match prefix.split_once('/') {
            Some((vendor, name)) => {
                self.dirs.iter().any(|d| list(&d.join(vendor)).iter().any(|n| n.starts_with(name)))
            }
            None => self.names.iter().any(|n| n.starts_with(prefix)),
        }
    }
}

fn list(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir).map_or_else(
        |_| Vec::new(),
        |rd| rd.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_optional_area_has_signals_on_every_os() {
        for area in Area::ALL.into_iter().filter(|a| !a.always_present()) {
            for os in ALL {
                let n = signals(area).iter().filter(|s| s.os.contains(os)).count()
                    + if area == Area::Developer { DEVELOPER_TOOLS.len() } else { 0 };
                assert!(n > 0, "{area:?} has no signal on {os:?}");
            }
        }
    }
}
