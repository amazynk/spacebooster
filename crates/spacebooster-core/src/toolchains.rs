//! Toolchain version reaper — enumerate every installed language
//! toolchain, runtime, and SDK as an individual `ScanTarget`.
//!
//! The scanner then sizes each one normally and the picker lets the user
//! prune individual versions with the *right* removal command (e.g.
//! `rustup toolchain uninstall 1.74.0` rather than a blind `rm -rf`).
//!
//! Today we cover:
//!   - `rustup` toolchains (~/.rustup/toolchains/)
//!   - `nvm` Node versions   (~/.nvm/versions/node/)
//!   - `n`   Node versions   (/usr/local/n/versions/node/, ~/.n/versions/node/)
//!   - `pyenv` Python versions (~/.pyenv/versions/)
//!   - `fvm`  Flutter versions (~/fvm/versions/, ~/.fvm/versions/)
//!   - `jenv`/`sdkman` JVM installs (~/.sdkman/candidates/java/)
//!   - macOS Xcode `CoreSimulator` runtimes
//!
//! Adding a new toolchain is a one-function affair — produce a list of
//! `ToolchainVersion { name, path }` and the rest of the pipeline (size,
//! risk, command dispatch) plugs in for free.

use std::path::{Path, PathBuf};

use crate::models::{Category, CleanupMethod, RiskLevel, ScanTarget};

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Single installed toolchain version.
struct ToolchainVersion {
    /// Short ecosystem name, e.g. "rustup", "nvm". Used in the entry id.
    manager: &'static str,
    /// Full label shown in the picker (e.g. "[Rust] 1.74.0 (rustup)").
    display: String,
    /// On-disk root we'll size & potentially delete.
    path: PathBuf,
    /// Tool-aware removal command if available; falls back to directory
    /// delete when `None`.
    remove: Option<(String, Vec<String>)>,
}

fn list_versioned_dirs(
    root: &Path,
    manager: &'static str,
    fmt_display: impl Fn(&str) -> String,
) -> Vec<ToolchainVersion> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| {
            let path = e.path();
            if !path.is_dir() {
                return None;
            }
            let name = path.file_name()?.to_string_lossy().to_string();
            // Skip hidden / staging / current marker dirs that toolchains use.
            if name.starts_with('.') || name == "current" || name == "stable" {
                return None;
            }
            Some(ToolchainVersion { manager, display: fmt_display(&name), path, remove: None })
        })
        .collect()
}

fn rustup() -> Vec<ToolchainVersion> {
    let mut v: Vec<ToolchainVersion> =
        list_versioned_dirs(&home().join(".rustup/toolchains"), "rustup", |n| format!("[Rust] {n} (rustup)"));
    for t in &mut v {
        let name = t.path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
        t.remove = Some(("rustup".into(), vec!["toolchain".into(), "uninstall".into(), name]));
    }
    v
}

fn nvm() -> Vec<ToolchainVersion> {
    let mut v =
        list_versioned_dirs(&home().join(".nvm/versions/node"), "nvm", |n| format!("[Node] {n} (nvm)"));
    for t in &mut v {
        let name = t.path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
        t.remove = Some(("bash".into(), vec!["-lc".into(), format!("nvm uninstall {}", name)]));
    }
    v
}

fn n_node() -> Vec<ToolchainVersion> {
    let candidates = [PathBuf::from("/usr/local/n/versions/node"), home().join(".n/versions/node")];
    let mut out = Vec::new();
    for root in candidates {
        out.extend(list_versioned_dirs(&root, "n", |n| format!("[Node] {n} (n)")));
    }
    for t in &mut out {
        let name = t.path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
        t.remove = Some(("n".into(), vec!["rm".into(), name]));
    }
    out
}

fn pyenv() -> Vec<ToolchainVersion> {
    let mut v =
        list_versioned_dirs(&home().join(".pyenv/versions"), "pyenv", |n| format!("[Python] {n} (pyenv)"));
    for t in &mut v {
        let name = t.path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
        t.remove = Some(("pyenv".into(), vec!["uninstall".into(), "-f".into(), name]));
    }
    v
}

fn fvm() -> Vec<ToolchainVersion> {
    let candidates = [home().join("fvm/versions"), home().join(".fvm/versions")];
    let mut out = Vec::new();
    for root in candidates {
        out.extend(list_versioned_dirs(&root, "fvm", |n| format!("[Flutter] {n} (fvm)")));
    }
    for t in &mut out {
        let name = t.path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
        t.remove = Some(("fvm".into(), vec!["remove".into(), name]));
    }
    out
}

fn sdkman_jvm() -> Vec<ToolchainVersion> {
    let mut v = list_versioned_dirs(&home().join(".sdkman/candidates/java"), "sdkman", |n| {
        format!("[JDK] {n} (sdkman)")
    });
    for t in &mut v {
        let name = t.path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
        t.remove = Some(("bash".into(), vec!["-lc".into(), format!("sdk uninstall java {}", name)]));
    }
    v
}

/// Android SDK: build-tools, platforms, system-images (the big ones — each
/// emulator image is ~3–10 GiB), NDK versions, and the loose `extras/`
/// store. We surface each *versioned* component individually so users
/// can drop the abandoned ones.
///
/// Where `sdkmanager` is on PATH, we prefer it for removal (keeps the
/// package db consistent); otherwise we fall back to a directory delete.
fn android_sdk() -> Vec<ToolchainVersion> {
    let mut out = Vec::new();

    // Try the standard install locations across platforms / install styles.
    // ANDROID_HOME / ANDROID_SDK_ROOT env vars trump everything.
    let env_root = std::env::var_os("ANDROID_HOME")
        .or_else(|| std::env::var_os("ANDROID_SDK_ROOT"))
        .map(std::path::PathBuf::from);
    let candidates: Vec<PathBuf> = [
        env_root,
        Some(home().join("Android/Sdk")),         // Linux / Windows default
        Some(home().join("Library/Android/sdk")), // macOS default
        std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Android").join("Sdk")), // Windows alt
    ]
    .into_iter()
    .flatten()
    .filter(|p| p.is_dir())
    .collect();

    // De-duplicate (env_root often equals one of the conventional paths).
    let mut sdk_roots: Vec<PathBuf> = Vec::new();
    for p in candidates {
        let canon = std::fs::canonicalize(&p).unwrap_or(p);
        if !sdk_roots.contains(&canon) {
            sdk_roots.push(canon);
        }
    }

    for sdk in sdk_roots {
        // Resolve `sdkmanager` to an absolute path inside this SDK.
        // The PATH-relative "sdkmanager" works on dev machines where
        // someone added `cmdline-tools/latest/bin` to PATH, but lots
        // of installs (especially Android Studio's bundled SDK on
        // macOS / Linux) don't — they expect tools to be invoked by
        // their absolute path inside the SDK. Falling back to the
        // bare name preserves the old behaviour where PATH does
        // contain it.
        let sm = find_sdkmanager(&sdk)
            .map_or_else(|| "sdkmanager".to_string(), |p| p.to_string_lossy().to_string());

        // build-tools/<version>/  — multiple of these often pile up.
        let sm_bt = sm.clone();
        out.extend(android_versioned(
            &sdk.join("build-tools"),
            "android-build-tools",
            |v| format!("[Android] build-tools {v}"),
            move |v| (sm_bt.clone(), vec!["--uninstall".into(), format!("build-tools;{}", v)]),
        ));
        // platforms/android-<api>/
        let sm_pl = sm.clone();
        out.extend(android_versioned(
            &sdk.join("platforms"),
            "android-platform",
            |v| format!("[Android] platform {v}"),
            move |v| {
                let api = v.strip_prefix("android-").unwrap_or(v);
                (sm_pl.clone(), vec!["--uninstall".into(), format!("platforms;android-{}", api)])
            },
        ));
        // ndk/<version>/  — NDKs are big (≥1 GiB each).
        let sm_ndk = sm.clone();
        out.extend(android_versioned(
            &sdk.join("ndk"),
            "android-ndk",
            |v| format!("[Android] NDK {v}"),
            move |v| (sm_ndk.clone(), vec!["--uninstall".into(), format!("ndk;{}", v)]),
        ));
        // cmdline-tools/<channel>/ — usually only one but folks have stale ones.
        out.extend(android_versioned(
            &sdk.join("cmdline-tools"),
            "android-cmdline-tools",
            |v| format!("[Android] cmdline-tools {v}"),
            |_| ("rm".to_string(), Vec::new()), // no sdkmanager package name; fall back to delete
        ));
        // system-images/android-<api>/<variant>/<arch>/  — the *huge* ones.
        // Walk one extra level so each individual emulator image is its own
        // pickable target.
        if let Ok(rd) = std::fs::read_dir(sdk.join("system-images")) {
            for api_dir in rd.flatten() {
                let api_name = api_dir.file_name().to_string_lossy().to_string();
                if !api_dir.path().is_dir() {
                    continue;
                }
                if let Ok(variants) = std::fs::read_dir(api_dir.path()) {
                    for variant in variants.flatten() {
                        let variant_name = variant.file_name().to_string_lossy().to_string();
                        if !variant.path().is_dir() {
                            continue;
                        }
                        if let Ok(archs) = std::fs::read_dir(variant.path()) {
                            for arch in archs.flatten() {
                                let arch_name = arch.file_name().to_string_lossy().to_string();
                                let path = arch.path();
                                if !path.is_dir() {
                                    continue;
                                }
                                let label =
                                    format!("[Android] sys-image {api_name}/{variant_name}/{arch_name}");
                                out.push(ToolchainVersion {
                                    manager: "android-sysimage",
                                    display: label,
                                    path,
                                    remove: Some((
                                        sm.clone(),
                                        vec![
                                            "--uninstall".into(),
                                            format!(
                                                "system-images;{};{};{}",
                                                api_name, variant_name, arch_name
                                            ),
                                        ],
                                    )),
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

/// Locate `sdkmanager` inside an Android SDK root. Android has
/// shipped this binary in several places over the years, and which
/// one ships depends on which install style the user picked (Android
/// Studio bundle, `cmdline-tools` zip, legacy `tools` zip). We probe
/// the conventional layouts in newest-first order so a modern
/// install isn't dragged down to a stale `tools/bin/sdkmanager`. On
/// Windows the binary has a `.bat` suffix; we check both.
///
/// Returns the first absolute path that exists and is a regular file
/// (no PATH fallback — the caller handles that).
fn find_sdkmanager(sdk_root: &std::path::Path) -> Option<PathBuf> {
    // Filenames to try at each candidate `bin` directory. On Unix
    // there's no extension; on Windows the launcher is a `.bat`. We
    // probe both unconditionally — costs nothing and saves us from
    // a platform conditional that's already wrong half the time
    // (cygwin / WSL / git-bash all blur the line).
    let names: &[&str] = &["sdkmanager", "sdkmanager.bat"];

    // Candidate `bin` directories, newest install style first:
    //   cmdline-tools/latest/bin      — the recommended modern layout
    //   cmdline-tools/<version>/bin   — version-pinned modern installs
    //   tools/bin                     — the legacy SDK layout that the
    //                                   user pointed out is still common
    let mut bin_dirs: Vec<PathBuf> = vec![sdk_root.join("cmdline-tools/latest/bin")];
    if let Ok(rd) = std::fs::read_dir(sdk_root.join("cmdline-tools")) {
        for e in rd.flatten() {
            let p = e.path();
            // Skip `latest` (already first) and obvious non-dirs.
            if !p.is_dir() {
                continue;
            }
            if p.file_name().is_some_and(|n| n == "latest") {
                continue;
            }
            bin_dirs.push(p.join("bin"));
        }
    }
    bin_dirs.push(sdk_root.join("tools/bin"));

    for dir in bin_dirs {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Helper for the simple `<root>/<version>/` layout used by build-tools,
/// platforms, NDK, cmdline-tools.
fn android_versioned(
    root: &Path,
    manager: &'static str,
    fmt_display: impl Fn(&str) -> String,
    fmt_remove: impl Fn(&str) -> (String, Vec<String>),
) -> Vec<ToolchainVersion> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| {
            let path = e.path();
            if !path.is_dir() {
                return None;
            }
            let name = path.file_name()?.to_string_lossy().to_string();
            let (prog, args) = fmt_remove(&name);
            let remove = if args.is_empty() { None } else { Some((prog, args)) };
            Some(ToolchainVersion { manager, display: fmt_display(&name), path, remove })
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn xcode_simulator_runtimes() -> Vec<ToolchainVersion> {
    let mut out = Vec::new();
    // Modern path (Xcode 11+): per-runtime under CoreSimulator/Volumes.
    let mut runtimes = home().join("Library/Developer/CoreSimulator/Volumes");
    if !runtimes.exists() {
        runtimes = home().join("Library/Developer/CoreSimulator/Profiles/Runtimes");
    }
    out.extend(list_versioned_dirs(&runtimes, "xcode-sim", |n| format!("[iOS Sim] {n}")));
    for t in &mut out {
        // `simctl runtime delete` accepts a runtime identifier; we don't
        // have it cheaply, so leave `remove` as None — falls back to
        // directory delete (which is what most folks want anyway).
        let _ = t;
    }
    out
}
#[cfg(not(target_os = "macos"))]
fn xcode_simulator_runtimes() -> Vec<ToolchainVersion> {
    Vec::new()
}

/// Each subdir under `~/Library/Developer/Xcode/iOS DeviceSupport` is
/// the symbol bundle for one iOS build (e.g. "17.5.1 (21F90)"). Multi-
/// GB each; users on long-running iOS dev machines often have a dozen.
/// We emit one `ToolchainVersion` per dir so the outdated logic flags
/// older ones (the highest version stays, everything else is marked
/// outdated and drops a risk notch).
#[cfg(target_os = "macos")]
fn xcode_ios_device_support() -> Vec<ToolchainVersion> {
    let root = home().join("Library/Developer/Xcode/iOS DeviceSupport");
    list_versioned_dirs(&root, "xcode-ios-devsupport", |n| format!("[iOS DeviceSupport] {n}"))
}
#[cfg(not(target_os = "macos"))]
fn xcode_ios_device_support() -> Vec<ToolchainVersion> {
    Vec::new()
}

/// All detected toolchain versions, converted to `ScanTarget`s ready to be
/// merged into the candidate list.
///
/// **Outdated detection**: where a manager has more than one version
/// installed (e.g. three rustup channels, four Android build-tools
/// versions), we mark everything except the highest as *outdated* — the
/// display label gets an `(outdated)` suffix and the risk drops a notch.
/// The "highest" is computed by natural-version comparison so
/// `android-30` correctly sorts after `android-9`.
pub fn discover() -> Vec<ScanTarget> {
    let mut all: Vec<ToolchainVersion> = Vec::new();
    all.extend(rustup());
    all.extend(nvm());
    all.extend(n_node());
    all.extend(pyenv());
    all.extend(fvm());
    all.extend(sdkman_jvm());
    all.extend(android_sdk());
    all.extend(xcode_simulator_runtimes());
    all.extend(xcode_ios_device_support());

    // Keep only versions whose install path exists, indexed for outdated lookup.
    let mut existing: Vec<ToolchainVersion> = all.into_iter().filter(|v| v.path.exists()).collect();

    // Group by (manager, subgroup) → find which indices are "outdated".
    // For most managers, subgroup is just "" (the whole manager bucket).
    // For rustup we split into "rolling" / "nightly-dated" / "numbered" so a
    // rolling `nightly-x86_64-...` doesn't get flagged outdated when `stable`
    // is also installed — the channels are independently maintained.
    let mut by_group: std::collections::HashMap<(&'static str, &'static str), Vec<usize>> =
        std::collections::HashMap::new();
    for (i, v) in existing.iter().enumerate() {
        let dirname = v.path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let subgroup = if v.manager == "rustup" { rustup_subgroup(dirname) } else { Some("") };
        if let Some(sg) = subgroup {
            by_group.entry((v.manager, sg)).or_default().push(i);
        }
        // subgroup == None means "rolling channel" → never outdated, skip.
    }
    let mut outdated: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for ((manager, _), mut indices) in by_group {
        if indices.len() <= 1 {
            continue;
        }
        // Sort key (latest first):
        //   - rustup: compare just the channel portion (target triple stripped)
        //   - other:  compare the full dir name (existing behaviour)
        indices.sort_by(|a, b| {
            let na = existing[*a].path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let nb = existing[*b].path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let (ka, kb) =
                if manager == "rustup" { (rustup_channel(na), rustup_channel(nb)) } else { (na, nb) };
            natural_cmp(kb, ka)
        });
        for &i in indices.iter().skip(1) {
            outdated.insert(i);
        }
    }

    let mut out = Vec::with_capacity(existing.len());
    for (i, v) in existing.drain(..).enumerate() {
        let is_outdated = outdated.contains(&i);
        let id = format!("toolchain-{}-{}", v.manager, crate::models::path_hash(&v.path));
        let cleanup = match v.remove {
            Some((p, args)) => CleanupMethod::Command { program: p, args, cwd: None },
            None => CleanupMethod::Delete,
        };
        let display = if is_outdated {
            // Roast outdated versions a little harder than just "(outdated)".
            // The per-manager quip is purely cosmetic; cleanup logic doesn't
            // care about the label.
            let quip = outdated_quip(v.manager);
            if crate::humor::enabled() && !quip.is_empty() {
                format!("{} (outdated · {})", v.display, quip)
            } else {
                format!("{} (outdated)", v.display)
            }
        } else {
            v.display
        };
        let description = if is_outdated {
            "Older version of an installed toolchain. A newer one is also installed; \
             removing this reclaims its space without affecting your current default."
                .to_string()
        } else {
            "Installed toolchain version. Removing reclaims its space; reinstalling \
             later requires a fresh download."
                .to_string()
        };
        // Outdated → Low risk (we know a newer one is there to fall back on).
        // Current → Moderate (you might still rely on it).
        let risk = if is_outdated { RiskLevel::Low } else { RiskLevel::Moderate };
        out.push(ScanTarget::new(id, display, Category::Toolchain, risk, description, cleanup, vec![v.path]));
    }
    out
}

/// Natural-key version comparison: `android-30 > android-9`,
/// `1.74.0 > 1.7.0`, etc. Splits each string into alternating runs of
/// digits (compared numerically) and text (compared lexicographically).
/// Strip the `-<target-triple>` suffix off a rustup toolchain dir name and
/// return just the channel: `"stable"`, `"beta"`, `"nightly"`,
/// `"nightly-YYYY-MM-DD"`, or a version like `"1.75.0"`. Returns the input
/// unchanged if it doesn't match any known shape.
pub(crate) fn rustup_channel(dirname: &str) -> &str {
    if let Some(rest) = dirname.strip_prefix("nightly-") {
        // Dated nightly looks like "nightly-2025-07-20-x86_64-..." — the date
        // is exactly YYYY-MM-DD followed by '-'.
        if rest.len() > 10 && rest.as_bytes()[10] == b'-' && is_yyyy_mm_dd(&rest[..10]) {
            return &dirname[..("nightly-".len() + 10)];
        }
        return "nightly";
    }
    if dirname.starts_with("stable-") {
        return "stable";
    }
    if dirname.starts_with("beta-") {
        return "beta";
    }
    // Numbered (e.g. "1.75.0-x86_64-..."). Take the leading digit/dot run
    // before the first hyphen.
    let bytes = dirname.as_bytes();
    let mut end = 0;
    while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
        end += 1;
    }
    if end > 0 && end < bytes.len() && bytes[end] == b'-' {
        return &dirname[..end];
    }
    dirname
}

/// Classify a rustup toolchain into an outdated-detection subgroup:
///   - `None` → rolling channel (`stable` / `beta` / bare `nightly`),
///     never marked outdated — rustup updates these in place.
///   - `Some("nightly-dated")` → dated nightly snapshots; older ones get
///     flagged when a newer dated one is also installed.
///   - `Some("numbered")` → pinned version releases like `1.75.0`.
///   - `Some("unknown")` → anything else (custom toolchains etc.); they
///     compete among themselves but not with the standard buckets.
fn rustup_subgroup(dirname: &str) -> Option<&'static str> {
    let channel = rustup_channel(dirname);
    if channel == "stable" || channel == "beta" || channel == "nightly" {
        return None;
    }
    if channel.starts_with("nightly-") {
        return Some("nightly-dated");
    }
    if channel.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return Some("numbered");
    }
    Some("unknown")
}

fn is_yyyy_mm_dd(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
}

pub(crate) fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek(), bi.peek()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(&ca), Some(&cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let mut na: u64 = 0;
                let mut nb: u64 = 0;
                while let Some(&c) = ai.peek() {
                    if !c.is_ascii_digit() {
                        break;
                    }
                    na = na.saturating_mul(10).saturating_add(u64::from(c as u8 - b'0'));
                    ai.next();
                }
                while let Some(&c) = bi.peek() {
                    if !c.is_ascii_digit() {
                        break;
                    }
                    nb = nb.saturating_mul(10).saturating_add(u64::from(c as u8 - b'0'));
                    bi.next();
                }
                match na.cmp(&nb) {
                    std::cmp::Ordering::Equal => {}
                    ord => return ord,
                }
            }
            (Some(&ca), Some(&cb)) => {
                ai.next();
                bi.next();
                match ca.cmp(&cb) {
                    std::cmp::Ordering::Equal => {}
                    ord => return ord,
                }
            }
        }
    }
}

/// Per-manager flavour line appended to the `(outdated)` suffix.
/// Strictly cosmetic — no cleanup logic depends on the string.
fn outdated_quip(manager: &str) -> &'static str {
    match manager {
        "rustup" => "from before MSRV stopped being controversial",
        "nvm" | "n-node" => "eligible for retirement",
        "pyenv" => "older than the type-hint discourse",
        "fvm" => "predates the current Material spec",
        "sdkman" => "the JVM has many — too many — pasts",
        "android-sdk-build-tools" => "Android changed its build system since",
        "android-sdk-platforms" => "a phone generation behind",
        "android-sdk-ndk" => "natives from another era",
        "android-sdk-cmdline-tools" => "preserved for the historian",
        "xcode-sim" => "iOS Sim from a forgotten WWDC",
        "xcode-ios-devsupport" => "you don't develop for this iOS anymore, do you?",
        _ => "older sibling, recently surpassed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rustup_channel_extracts_channel() {
        assert_eq!(rustup_channel("stable-x86_64-unknown-linux-gnu"), "stable");
        assert_eq!(rustup_channel("beta-aarch64-apple-darwin"), "beta");
        assert_eq!(rustup_channel("nightly-x86_64-unknown-linux-gnu"), "nightly");
        assert_eq!(rustup_channel("nightly-2025-07-20-x86_64-unknown-linux-gnu"), "nightly-2025-07-20");
        assert_eq!(rustup_channel("1.75.0-x86_64-unknown-linux-gnu"), "1.75.0");
        assert_eq!(rustup_channel("1.75-x86_64-unknown-linux-gnu"), "1.75");
    }

    #[test]
    fn rustup_subgroup_classifies_correctly() {
        assert_eq!(rustup_subgroup("stable-x86_64-unknown-linux-gnu"), None);
        assert_eq!(rustup_subgroup("beta-x86_64-unknown-linux-gnu"), None);
        assert_eq!(rustup_subgroup("nightly-x86_64-unknown-linux-gnu"), None);
        assert_eq!(rustup_subgroup("nightly-2025-07-20-x86_64-unknown-linux-gnu"), Some("nightly-dated"),);
        assert_eq!(rustup_subgroup("1.75.0-x86_64-unknown-linux-gnu"), Some("numbered"),);
    }

    #[test]
    fn dated_nightlies_compare_by_date() {
        // Newer date beats older when both are dated nightlies.
        let new = rustup_channel("nightly-2025-07-20-x86_64-unknown-linux-gnu");
        let old = rustup_channel("nightly-2025-06-01-x86_64-unknown-linux-gnu");
        assert_eq!(natural_cmp(new, old), std::cmp::Ordering::Greater);
    }
}
