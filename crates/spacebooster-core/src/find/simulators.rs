//! Simulators and emulators: one row per iOS / watchOS / tvOS / visionOS
//! simulator and per Android emulator, each with its size and when it was last used, plus the
//! runtimes, system images, device support and previews they leave behind.
//!
//! Rules:
//! - A simulator or emulator that is running is never offered.
//! - Simulators whose runtime is gone ("unavailable") are SAFE and ticked.
//! - Runtimes: never the newest per platform, never one a simulator uses; removing one can't be
//!   undone (`xcrun simctl runtime delete`), so it says how to get it back.
//! - Device support: the newest per platform is kept; older ones are SAFE (Xcode copies them
//!   again when a device connects).
//! - Android system images no emulator uses are SAFE.
//!
//! Everything else goes to quarantine, so it can be brought back.

use std::{
    cmp::Ordering,
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use super::{
    engine::Scan,
    fsinfo,
    layout::TargetOs,
    model::{
        Action, FileType, Finding, FindingKind, Group, Icon, Msg, OsCommand, RiskLevel, Section, UsedSource,
    },
};

/// Developer-catalogue targets this detector replaces, so nothing is counted twice.
pub fn replaces_target(id: &str) -> bool {
    matches!(id, "android-avd" | "ios-device-support")
        || id.starts_with("toolchain-xcode-sim-")
        || id.starts_with("toolchain-xcode-ios-devsupport-")
        || id.starts_with("toolchain-android-sysimage-")
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    if scan.os() == TargetOs::MacOs {
        apple(scan, emit);
    }
    if !scan.cancelled() {
        android(scan, emit);
    }
}

fn group(id: &str, icon: Icon, msg: &str) -> Group {
    Group::new(
        id,
        Section::Simulators,
        icon,
        Msg::new(format!("{msg}-title")),
        Msg::new(format!("{msg}-why")),
    )
}

fn emit_all(groups: impl IntoIterator<Item = Group>, emit: &mut dyn FnMut(Group)) {
    for g in groups {
        if !g.items.is_empty() {
            emit(g);
        }
    }
}

/// The folders directly inside `dir`, sorted.
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    fsinfo::children(dir).into_iter().filter(|p| fsinfo::lstat(p).is_some_and(|s| s.is_dir)).collect()
}

/// Natural order of dotted versions: "17.4" < "18.10" < "26.0".
fn version_cmp(a: &str, b: &str) -> Ordering {
    let parts = |s: &str| -> Vec<u64> {
        s.split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse().ok())
            .collect()
    };
    parts(a).cmp(&parts(b))
}

// ───────────────────────────── Apple ─────────────────────────────

#[derive(Debug, Deserialize)]
struct DeviceList {
    devices: BTreeMap<String, Vec<SimDevice>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SimDevice {
    udid: String,
    name: String,
    #[serde(default)]
    state: String,
    #[serde(default = "yes")]
    is_available: bool,
    #[serde(default)]
    device_type_identifier: String,
    #[serde(default)]
    last_booted_at: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SimRuntime {
    identifier: String,
    runtime_identifier: String,
    #[serde(default)]
    platform_identifier: String,
    #[serde(default)]
    build: String,
    #[serde(default)]
    size_bytes: u64,
    #[serde(default)]
    last_used_at: Option<String>,
    #[serde(default)]
    path: Option<PathBuf>,
    #[serde(default = "yes")]
    deletable: bool,
}

fn parse_time(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|t| t.timestamp())
}

/// "com.apple.CoreSimulator.SimRuntime.iOS-26-4" → "iOS 26.4"; the iPhone-specific
/// "iOS-27-2-iPhone19-4" keeps its suffix.
fn runtime_name(key: &str) -> String {
    let tail = key.rsplit('.').next().unwrap_or(key);
    let mut parts = tail.split('-');
    let platform = parts.next().unwrap_or(tail);
    let rest: Vec<&str> = parts.collect();
    let numbers: Vec<&str> =
        rest.iter().take_while(|p| p.chars().all(|c| c.is_ascii_digit())).copied().collect();
    let extra: Vec<&str> = rest[numbers.len()..].to_vec();
    let mut out = format!("{platform} {}", numbers.join("."));
    if !extra.is_empty() {
        out = format!("{out} ({})", extra.join("-"));
    }
    out
}

/// The version numbers of a runtime key: "…SimRuntime.iOS-27-2-iPhone19-4" → [27, 2].
fn runtime_version(key: &str) -> Vec<u64> {
    let tail = key.rsplit('.').next().unwrap_or(key);
    tail.split('-').skip(1).map_while(|p| p.parse().ok()).collect()
}

/// Which family group a simulator belongs to.
fn family(device_type: &str, runtime: &str) -> (&'static str, &'static str) {
    let t = device_type.to_ascii_lowercase();
    let r = runtime.to_ascii_lowercase();
    if t.contains("ipad") {
        ("sim.ipad", "sim-ipad")
    } else if t.contains("watch") || r.contains("watchos") {
        ("sim.watch", "sim-watch")
    } else if t.contains("tv") || r.contains("tvos") {
        ("sim.tv", "sim-tv")
    } else if t.contains("vision") || r.contains("xros") || r.contains("visionos") {
        ("sim.vision", "sim-vision")
    } else {
        ("sim.iphone", "sim-iphone")
    }
}

fn simctl(scan: &Scan<'_>, args: &[&str]) -> Option<String> {
    let out = scan.runner().run(&OsCommand::new("xcrun", args)).ok()?;
    out.success().then_some(out.stdout)
}

fn apple(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let devices_dir = scan.layout().library("Developer/CoreSimulator/Devices");
    let device_list: Option<DeviceList> =
        simctl(scan, &["simctl", "list", "devices", "--json"]).and_then(|s| serde_json::from_str(&s).ok());
    // Per runtime: how many simulators use it, and whether one of them is running.
    let mut used_runtimes: BTreeMap<String, (u64, bool)> = BTreeMap::new();
    let mut families: Vec<Group> = [
        ("sim.iphone", Icon::Phone, "sim-iphone"),
        ("sim.ipad", Icon::Phone, "sim-ipad"),
        ("sim.watch", Icon::Phone, "sim-watch"),
        ("sim.tv", Icon::Phone, "sim-tv"),
        ("sim.vision", Icon::Phone, "sim-vision"),
    ]
    .into_iter()
    .map(|(id, icon, msg)| group(id, icon, msg))
    .collect();

    let mut live = super::engine::Live::new();
    if let Some(list) = device_list {
        for (runtime_key, devices) in &list.devices {
            let runtime = runtime_name(runtime_key);
            for d in devices {
                if scan.cancelled() {
                    return;
                }
                if d.is_available {
                    let u = used_runtimes.entry(runtime_key.clone()).or_default();
                    u.0 += 1;
                    u.1 |= d.state.eq_ignore_ascii_case("booted");
                }
                let dir = devices_dir.join(&d.udid);
                if !dir.is_dir() {
                    continue;
                }
                let (gid, _) = family(&d.device_type_identifier, runtime_key);
                let usage = fsinfo::usage(&dir, scan.os(), scan.cancel);
                let last = plausible(
                    d.last_booted_at.as_deref().and_then(parse_time).or(usage.newest_mtime),
                    scan.ctx.now,
                );
                let booted = d.state.eq_ignore_ascii_case("booted");
                let (risk, action, recommended) = if booted {
                    (RiskLevel::Low, Action::None { reason: Msg::new("sim-running") }, false)
                } else if !d.is_available {
                    (RiskLevel::Safe, Action::quarantine(), true)
                } else {
                    (RiskLevel::Low, Action::quarantine(), false)
                };
                let mut f =
                    Finding::new(gid, dir, usage.bytes, FindingKind::Folder, FileType::Other, risk, action)
                        .label(
                            Msg::new("sim-device")
                                .text("name", d.name.clone())
                                .text("runtime", runtime.clone()),
                        )
                        .used(last, UsedSource::Used)
                        .recommended(recommended)
                        .personal(false);
                if !d.is_available {
                    f = f.note(Msg::new("sim-unavailable").text("runtime", runtime.clone()));
                }
                if let Some(g) = families.iter_mut().find(|g| g.id == gid) {
                    g.items.push(f);
                }
                live.send(&families.iter().collect::<Vec<_>>(), emit);
            }
        }
    }
    emit_all(families, emit);
    if scan.cancelled() {
        return;
    }
    emit_all([runtimes(scan, &used_runtimes)], emit);
    emit_all([device_support(scan), previews(scan)], emit);
}

fn runtimes(scan: &Scan<'_>, used: &BTreeMap<String, (u64, bool)>) -> Group {
    let mut g = group("sim.runtimes", Icon::DiskImage, "sim-runtimes");
    let Some(list) = simctl(scan, &["simctl", "runtime", "list", "--json"])
        .and_then(|s| serde_json::from_str::<BTreeMap<String, SimRuntime>>(&s).ok())
    else {
        return g;
    };
    let runtimes: Vec<&SimRuntime> = list.values().collect();
    // The newest version of each platform stays (every runtime of that version).
    let mut newest: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    for r in &runtimes {
        let v = runtime_version(&r.runtime_identifier);
        let cur = newest.entry(r.platform_identifier.as_str()).or_default();
        if v > *cur {
            *cur = v;
        }
    }
    let mut seen: Vec<&PathBuf> = Vec::new();
    for r in runtimes {
        // Xcode can list one runtime twice (ready and unusable) at the same place.
        if let Some(p) = &r.path {
            if seen.contains(&p) {
                continue;
            }
            seen.push(p);
        }
        let name = runtime_name(&r.runtime_identifier);
        let label = Msg::new("sim-runtime").text("name", name.clone()).text("build", r.build.clone());
        let is_newest =
            newest.get(r.platform_identifier.as_str()) == Some(&runtime_version(&r.runtime_identifier));
        let (users, running) = used.get(&r.runtime_identifier).copied().unwrap_or_default();
        let action = if is_newest {
            Action::None { reason: Msg::new("sim-runtime-newest") }
        } else if running {
            Action::None { reason: Msg::new("sim-runtime-in-use") }
        } else if !r.deletable {
            Action::None { reason: Msg::new("sim-runtime-system") }
        } else {
            Action::OsCommand {
                command: OsCommand::new("xcrun", &["simctl", "runtime", "delete", &r.identifier]),
            }
        };
        let path = r.path.clone().unwrap_or_else(|| PathBuf::from(&r.runtime_identifier));
        let mut f = Finding::new(
            "sim.runtimes",
            path,
            r.size_bytes,
            FindingKind::SystemCleanup,
            FileType::Other,
            RiskLevel::Moderate,
            action,
        )
        .discriminated("sim.runtimes", &r.identifier)
        .label(label)
        .note(Msg::new("sim-runtime-redownload"))
        .used(r.last_used_at.as_deref().and_then(parse_time), UsedSource::Used)
        .personal(false);
        if users > 0 && f.action.frees_space() {
            f = f.note(Msg::new("sim-runtime-users").count("count", users));
        }
        g.items.push(f);
    }
    g
}

/// "iPhone16,1 26.5 (23F77)" or "17.4 (21E219)" → "26.5" / "17.4".
fn support_version(name: &str) -> &str {
    name.split_whitespace()
        .find(|t| t.contains('.') && t.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .unwrap_or(name)
}

fn device_support(scan: &Scan<'_>) -> Group {
    let mut g = group("sim.device-support", Icon::Phone, "sim-device-support");
    for platform in ["iOS", "watchOS", "tvOS", "visionOS", "macOS"] {
        let root = scan.layout().library(&format!("Developer/Xcode/{platform} DeviceSupport"));
        let mut dirs: Vec<(String, PathBuf)> = subdirs(&root)
            .into_iter()
            .map(|p| (fsinfo::name_of(&p), p))
            .filter(|(n, _)| !n.starts_with('.'))
            .collect();
        dirs.sort_by(|a, b| version_cmp(support_version(&b.0), support_version(&a.0)));
        for (i, (name, path)) in dirs.into_iter().enumerate() {
            if scan.cancelled() {
                return g;
            }
            let usage = fsinfo::usage(&path, scan.os(), scan.cancel);
            let newest = i == 0;
            let action = if newest {
                Action::None { reason: Msg::new("sim-support-newest") }
            } else {
                Action::quarantine()
            };
            let f = Finding::new(
                "sim.device-support",
                path.clone(),
                usage.bytes,
                FindingKind::Folder,
                FileType::Other,
                if newest { RiskLevel::Low } else { RiskLevel::Safe },
                action,
            )
            .label(Msg::new("sim-support").text("platform", platform).text("name", name))
            .used(fsinfo::lstat(&path).and_then(|s| s.mtime), UsedSource::Changed)
            .note(Msg::new("sim-support-again"))
            .recommended(!newest)
            .personal(false);
            g.items.push(f);
        }
    }
    g
}

fn previews(scan: &Scan<'_>) -> Group {
    let mut g = group("sim.previews", Icon::Thumbnail, "sim-previews");
    let dir = scan.layout().library("Developer/Xcode/UserData/Previews");
    if !dir.is_dir() {
        return g;
    }
    let usage = fsinfo::usage(&dir, scan.os(), scan.cancel);
    if usage.bytes == 0 {
        return g;
    }
    g.items.push(
        Finding::new(
            "sim.previews",
            dir,
            usage.bytes,
            FindingKind::FolderContents,
            FileType::Other,
            RiskLevel::Safe,
            Action::quarantine_contents(),
        )
        .label(Msg::new("sim-previews-item"))
        .used(usage.newest_mtime, UsedSource::Changed)
        .recommended(true)
        .personal(false),
    );
    g
}

// ───────────────────────────── Android ─────────────────────────────

/// `key=value` lines.
fn ini(path: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

/// "system-images/android-36/google_apis/arm64-v8a/" → "system-images/android-36/google_apis/arm64-v8a".
fn norm_sysdir(s: &str) -> String {
    s.replace('\\', "/").trim_matches('/').to_string()
}

/// "android-36" or "android-35-ext15" → "36" / "35".
fn api_of(platform: &str) -> String {
    platform.trim_start_matches("android-").split('-').next().unwrap_or(platform).to_string()
}

fn sdk_root(scan: &Scan<'_>) -> PathBuf {
    let l = scan.layout();
    match l.os {
        TargetOs::MacOs => l.library("Android/sdk"),
        TargetOs::Windows => l.local_app_data.join("Android").join("Sdk"),
        TargetOs::Linux => l.home_path("Android/Sdk"),
    }
}

fn android(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let avd_home = scan.layout().home_path(".android/avd");
    let mut emulators = group("sim.android", Icon::Phone, "sim-android");
    let mut used_images: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for ini_path in fsinfo::children(&avd_home) {
        if scan.cancelled() {
            return;
        }
        let Some(ini_stat) = fsinfo::lstat(&ini_path).filter(|s| s.is_file) else { continue };
        if ini_path.extension().is_none_or(|e| e != "ini") {
            continue;
        }
        let stem = ini_path.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        let top = ini(&ini_path);
        let dir = top
            .get("path")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| avd_home.join(format!("{stem}.avd")));
        if !dir.is_dir() {
            continue;
        }
        let config = ini(&dir.join("config.ini"));
        let name = config.get("avd.ini.displayname").cloned().unwrap_or_else(|| stem.replace('_', " "));
        let sysdir = config.get("image.sysdir.1").map_or_else(String::new, |s| norm_sysdir(s));
        let api = top
            .get("target")
            .map(|t| api_of(t))
            .or_else(|| sysdir.split('/').nth(1).map(api_of))
            .unwrap_or_default();
        if !sysdir.is_empty() {
            used_images.entry(sysdir).or_default().push(name.clone());
        }
        let usage = fsinfo::usage(&dir, scan.os(), scan.cancel);
        let last = ["userdata-qemu.img", "userdata-qemu.img.qcow2", "snapshots", "cache.img"]
            .iter()
            .filter_map(|n| fsinfo::lstat(&dir.join(n)).and_then(|s| s.mtime))
            .filter(|t| *t <= scan.ctx.now + 86_400)
            .max()
            .or_else(|| fsinfo::lstat(&dir).and_then(|s| s.mtime));
        let running = emulator_running(scan, &dir);
        let action =
            if running { Action::None { reason: Msg::new("sim-running") } } else { Action::quarantine() };
        let mut f = Finding::new(
            "sim.android",
            dir,
            usage.bytes + ini_stat.disk,
            FindingKind::Folder,
            FileType::Other,
            RiskLevel::Low,
            action,
        )
        .label(Msg::new("sim-avd").text("name", name).text("api", api))
        .used(last, UsedSource::Used)
        .personal(false);
        f.extra_paths.push(ini_path.clone());
        emulators.items.push(f);
    }
    emit_all([emulators], emit);
    if !scan.cancelled() {
        emit_all([system_images(scan, &used_images)], emit);
    }
}

/// The emulator writes its process id into `hardware-qemu.ini.lock` while it runs, and the file
/// can outlive a crash. Running means that process is still an emulator; when that can't be
/// checked, a lock touched in the last day counts as running, to be safe.
fn emulator_running(scan: &Scan<'_>, avd: &Path) -> bool {
    let lock = avd.join("hardware-qemu.ini.lock");
    let Some(st) = fsinfo::lstat(&lock) else { return false };
    let pid = std::fs::read_to_string(&lock).ok().and_then(|s| s.trim().parse::<u32>().ok());
    let cmd = pid.map(|pid| match scan.os() {
        TargetOs::Windows => OsCommand::new("tasklist", &["/FI", &format!("PID eq {pid}"), "/NH"]),
        _ => OsCommand::new("ps", &["-p", &pid.to_string(), "-o", "comm="]),
    });
    match cmd.map(|c| scan.runner().run(&c)) {
        Some(Ok(out)) => {
            let text = out.stdout.to_ascii_lowercase();
            out.success() && (text.contains("qemu") || text.contains("emulator"))
        }
        _ => st.mtime.is_some_and(|m| scan.ctx.now - m < 86_400),
    }
}

/// A date from a file that lies in the future is no date at all.
fn plausible(t: Option<i64>, now: i64) -> Option<i64> {
    t.filter(|t| *t <= now + 86_400)
}

fn system_images(scan: &Scan<'_>, used: &BTreeMap<String, Vec<String>>) -> Group {
    let mut g = group("sim.images", Icon::DiskImage, "sim-images");
    let root = sdk_root(scan);
    for platform in subdirs(&root.join("system-images")) {
        for tag in subdirs(&platform) {
            for abi in subdirs(&tag) {
                if scan.cancelled() {
                    return g;
                }
                let rel = abi
                    .strip_prefix(&root)
                    .map_or_else(|_| String::new(), |r| norm_sysdir(&r.to_string_lossy()));
                let usage = fsinfo::usage(&abi, scan.os(), scan.cancel);
                if usage.bytes == 0 {
                    continue;
                }
                let name = |p: &Path| fsinfo::name_of(p);
                let users = used.get(&rel);
                let action = match users {
                    Some(names) => {
                        Action::None { reason: Msg::new("sim-image-used").text("names", names.join(", ")) }
                    }
                    None => Action::quarantine(),
                };
                g.items.push(
                    Finding::new(
                        "sim.images",
                        abi.clone(),
                        usage.bytes,
                        FindingKind::Folder,
                        FileType::Other,
                        RiskLevel::Safe,
                        action,
                    )
                    .label(
                        Msg::new("sim-image")
                            .text("api", api_of(&name(&platform)))
                            .text("tag", name(&tag))
                            .text("abi", name(&abi)),
                    )
                    .used(usage.newest_mtime, UsedSource::Changed)
                    .recommended(users.is_none())
                    .personal(false),
                );
            }
        }
    }
    g
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_names_read_like_xcode() {
        assert_eq!(runtime_name("com.apple.CoreSimulator.SimRuntime.iOS-26-4"), "iOS 26.4");
        assert_eq!(runtime_name("com.apple.CoreSimulator.SimRuntime.watchOS-26-2"), "watchOS 26.2");
        assert_eq!(
            runtime_name("com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4"),
            "iOS 27.2 (iPhone19-4)"
        );
        assert_eq!(runtime_version("com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4"), vec![27, 2]);
        assert_eq!(runtime_version("com.apple.CoreSimulator.SimRuntime.watchOS-26-4"), vec![26, 4]);
    }

    #[test]
    fn versions_compare_naturally() {
        assert_eq!(version_cmp("17.4", "18.10"), Ordering::Less);
        assert_eq!(version_cmp("iOS-27-2", "iOS-9-3"), Ordering::Greater);
        assert_eq!(support_version("iPhone16,1 26.5 (23F77)"), "26.5");
        assert_eq!(support_version("17.4 (21E219)"), "17.4");
    }

    #[test]
    fn families_and_replaced_targets() {
        assert_eq!(
            family("com.apple.CoreSimulator.SimDeviceType.iPad-Air-5th-generation", "iOS-17-4").0,
            "sim.ipad"
        );
        assert_eq!(
            family("com.apple.CoreSimulator.SimDeviceType.Apple-Watch-Series-11-46mm", "").0,
            "sim.watch"
        );
        assert_eq!(family("com.apple.CoreSimulator.SimDeviceType.iPhone-17", "iOS-26-5").0, "sim.iphone");
        assert!(replaces_target("android-avd") && replaces_target("toolchain-xcode-sim-abc"));
        assert!(!replaces_target("ios-simulator-caches"));
        assert_eq!(api_of("android-35-ext15"), "35");
        assert_eq!(
            norm_sysdir("system-images\\android-34\\google-tv\\arm64-v8a\\"),
            "system-images/android-34/google-tv/arm64-v8a"
        );
    }
}
