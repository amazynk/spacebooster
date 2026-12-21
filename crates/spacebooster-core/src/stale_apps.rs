//! Stale-application detection.
//!
//! Surfaces installed applications the user hasn't launched in a
//! long while, so they can decide whether to uninstall via the
//! platform's own tooling. This module **never** uninstalls
//! anything — each platform's uninstaller is the right tool for
//! that, and trying to delete app bundles / app data / shortcuts /
//! registry entries from a generic Rust binary is a recipe for
//! breaking the OS.
//!
//! Implementation per platform:
//!
//! - **macOS**: enumerate `/Applications/*.app` and
//!   `~/Applications/*.app`. Use the bundle's last-modified time
//!   as a coarse "haven't touched" proxy. (`LaunchServices` has a
//!   precise "last opened" but it lives behind private APIs we
//!   don't want to ship a binding to.)
//! - **Linux**: enumerate `.desktop` files in standard XDG
//!   locations plus Flatpak's user app dir. Use the desktop entry's
//!   atime/mtime as the staleness proxy.
//! - **Windows**: scan `%ProgramFiles%`, `%ProgramFiles(x86)%`, and
//!   `%LOCALAPPDATA%\Programs` for top-level vendor/product dirs.
//!   Use the directory mtime as a proxy. (`HKCU\…\UserAssist` has
//!   accurate last-run timestamps but is ROT13-obfuscated and
//!   requires reading binary registry values — not worth the
//!   complexity for an informational hint.)
//!
//! The everyday "apps you don't use" section builds on this with a rooted, per-OS inventory
//! (sizes, last use, the OS uninstaller, leftovers of removed apps): see
//! [`crate::find::apps`] and [`crate::find::unused_apps`]. `discover()` here keeps serving the
//! classic report unchanged.
//!
//! Tunable threshold via `SPACEBOOSTER_STALE_APP_DAYS` (default
//! 180 days). Output is a `Vec<StaleApp>` consumed by the report
//! layer; we deliberately don't expose these as `ScanTarget`s so
//! they can't be silently quarantined.

use std::{
    path::PathBuf,
    time::{Duration, SystemTime},
};

/// One stale application surfaced to the user.
///
/// `last_used` carries a real runtime signal (data-dir mtime, app
/// bundle mtime on macOS) when we found one; `None` means we have no
/// usage signal at all — the entry only shows up because the install
/// is older than the threshold. The renderer uses this distinction
/// to say "never opened on this machine" instead of a bogus day count
/// (some package managers preserve upstream tarball mtimes that
/// pre-date the software's existence).
///
/// `bundle_bytes` is the on-disk footprint we attribute to the app
/// (matched data-dir size on Linux, shallow bundle size on macOS).
/// `0` means we couldn't determine it — caller should hide the
/// number rather than print "0 B".
#[derive(Debug, Clone)]
pub struct StaleApp {
    pub name: String,
    pub install_path: PathBuf,
    pub bundle_bytes: u64,
    pub last_touched: SystemTime,
    pub last_used: Option<SystemTime>,
}

/// Threshold for "stale" — default 180 days, overridable via env.
fn stale_threshold() -> Duration {
    let days: u64 =
        std::env::var("SPACEBOOSTER_STALE_APP_DAYS").ok().and_then(|s| s.parse().ok()).unwrap_or(180);
    Duration::from_secs(days * 86_400)
}

/// Cross-platform entry point. Always cheap — bounded directory
/// reads, no recursion into app contents (we only read the
/// `.app` bundle mtime, not the full tree).
pub fn discover() -> Vec<StaleApp> {
    let threshold = stale_threshold();
    let now = SystemTime::now();
    let cutoff = now.checked_sub(threshold).unwrap_or(now);
    let mut found = platform::scan();
    found.retain(|a| a.last_touched <= cutoff);
    // Real "last used" signals first (oldest of those at the top);
    // "never opened" entries trail. They're more abstract — the
    // user probably wants to see "I used this 3 years ago and forgot"
    // before "this came pre-installed and I've never run it".
    found.sort_by_key(|a| (a.last_used.is_none(), a.last_touched));
    found
}

// ───────────────────────── macOS ─────────────────────────
#[cfg(target_os = "macos")]
mod platform {
    use std::{fs, path::PathBuf};

    use super::StaleApp;

    pub(super) fn scan() -> Vec<StaleApp> {
        let mut roots: Vec<PathBuf> = vec![PathBuf::from("/Applications")];
        if let Some(home) = dirs::home_dir() {
            roots.push(home.join("Applications"));
        }
        let mut out = Vec::new();
        for root in roots {
            let Ok(rd) = fs::read_dir(&root) else { continue };
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                #[expect(
                    clippy::case_sensitive_file_extension_comparisons,
                    reason = "bundles are named `.app`; kept exact as before"
                )]
                if !name.ends_with(".app") {
                    continue;
                }
                let path = entry.path();
                let Ok(meta) = entry.metadata() else { continue };
                // App bundle mtime bumps on install / update / launch
                // on macOS — good enough as a "real" usage signal.
                let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                let bundle_bytes = shallow_size(&path);
                let display = name.trim_end_matches(".app").to_string();
                out.push(StaleApp {
                    name: display,
                    install_path: path,
                    bundle_bytes,
                    last_touched: mtime,
                    last_used: Some(mtime),
                });
            }
        }
        out
    }

    fn shallow_size(p: &std::path::Path) -> u64 {
        let mut total = 0u64;
        if let Ok(rd) = fs::read_dir(p.join("Contents")) {
            for e in rd.flatten() {
                if let Ok(m) = e.metadata()
                    && m.is_file()
                {
                    total += m.len();
                }
            }
        }
        total
    }
}

// ───────────────────────── Linux ─────────────────────────
#[cfg(target_os = "linux")]
mod platform {
    use std::{collections::HashMap, fs, path::PathBuf, time::SystemTime};

    use super::StaleApp;

    pub(super) fn scan() -> Vec<StaleApp> {
        let mut out = Vec::new();
        let mut roots: Vec<PathBuf> = Vec::new();
        let home = dirs::home_dir();
        if let Some(h) = &home {
            roots.push(h.join(".local/share/applications"));
            roots.push(h.join(".local/share/flatpak/exports/share/applications"));
        }
        roots.push(PathBuf::from("/usr/share/applications"));
        roots.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));

        // Pre-index ~/.cache, ~/.config, ~/.local/share — the dirs apps
        // actually write to as they run. The mtime of `~/.cache/<app>/`
        // is a far better "last launched" proxy than the .desktop file's
        // atime (which is bulk-touched by indexers, backups, and previous
        // scans, so it tells us nothing about real use).
        let data_index = build_data_dir_index(home.as_deref());
        for root in roots {
            let Ok(rd) = fs::read_dir(&root) else { continue };
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !name.ends_with(".desktop") {
                    continue;
                }
                let path = entry.path();
                let Ok(meta) = entry.metadata() else { continue };
                let install_mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);

                // Pull display name + Exec target out of the desktop file.
                let parsed = parse_desktop_file(&path).unwrap_or_default();
                let display =
                    parsed.display_name.unwrap_or_else(|| name.trim_end_matches(".desktop").to_string());

                // Probe runtime data dirs for the best "last used" signal.
                // Distinguish a real hit (last_used: Some) from a
                // fallback to install_mtime — the .desktop file mtime
                // can be the upstream tarball's preserved timestamp
                // (e.g. 2006-07-24 for Alacritty's `.desktop`), which
                // is meaningless as a "last touched" answer.
                let mut last_used: Option<SystemTime> = None;
                let mut probes: Vec<&str> = Vec::new();
                if let Some(bin) = &parsed.exec_basename {
                    probes.push(bin.as_str());
                }
                let stem = name.trim_end_matches(".desktop");
                probes.push(stem);
                for probe in probes {
                    if let Some(t) = data_index.lookup(probe) {
                        last_used = Some(match last_used {
                            Some(prev) if prev > t => prev,
                            _ => t,
                        });
                    }
                }
                let last_touched = last_used.unwrap_or(install_mtime);

                out.push(StaleApp {
                    name: display,
                    install_path: path,
                    // The .desktop file's own size isn't a meaningful
                    // app footprint (it's ~hundreds of bytes), and we
                    // don't size the matched data dir yet. Hide the
                    // number rather than mislead.
                    bundle_bytes: 0,
                    last_touched,
                    last_used,
                });
            }
        }
        out
    }

    /// What we extract from a `.desktop` file: display name and the
    /// program basename derived from the `Exec=` line. Both optional —
    /// the caller falls back to the filename stem if either is missing.
    #[derive(Default)]
    struct DesktopInfo {
        display_name: Option<String>,
        exec_basename: Option<String>,
    }

    fn parse_desktop_file(p: &std::path::Path) -> Option<DesktopInfo> {
        let content = fs::read_to_string(p).ok()?;
        let mut info = DesktopInfo::default();
        for line in content.lines() {
            if let Some(rest) = line.strip_prefix("Name=") {
                if info.display_name.is_none() {
                    info.display_name = Some(rest.trim().to_string());
                }
            } else if let Some(rest) = line.strip_prefix("Exec=")
                && info.exec_basename.is_none()
            {
                info.exec_basename = exec_basename(rest);
            }
        }
        Some(info)
    }

    /// Pull the program basename out of an `Exec=` value. Strips field
    /// codes (`%U`, `%F`, …), `env VAR=val` prefixes, quoting, and any
    /// directory portion. `Exec=env LANG=C /usr/bin/foo --flag %U`
    /// yields `Some("foo")`.
    fn exec_basename(exec_line: &str) -> Option<String> {
        // Drop wrapper-launcher noise (`sh`, `bash`, `python3`, …) — these
        // run *another* program; without parsing further, the basename
        // isn't useful as an app identity. Leave the field empty so the
        // caller falls back to the filename stem.
        const WRAPPERS: &[&str] = &["sh", "bash", "zsh", "fish", "python", "python2", "python3", "perl"];
        let line = exec_line.trim();
        let toks: Vec<&str> = line.split_whitespace().collect();
        let mut i = 0;
        // Skip env-style prefix: `env`, `KEY=value`, ...
        while i < toks.len() {
            let t = toks[i];
            if t == "env" || (t.contains('=') && !t.starts_with('-')) {
                i += 1;
            } else {
                break;
            }
        }
        let prog = toks.get(i)?;
        let prog = prog.trim_matches('"').trim_matches('\'');
        let path = std::path::Path::new(prog);
        let base = path.file_name()?.to_str()?.to_string();
        if WRAPPERS.contains(&base.as_str()) {
            return None;
        }
        Some(base)
    }

    /// Indexed view of `~/.cache/*`, `~/.config/*`, `~/.local/share/*` —
    /// for each child directory, store the most-recent mtime. Looked
    /// up case-insensitively with a few common naming-convention
    /// variants (kebab ↔ camel ↔ lowercase).
    struct DataDirIndex {
        // Lowercased dir name → most recent mtime across all source roots.
        by_name: HashMap<String, SystemTime>,
    }

    impl DataDirIndex {
        fn lookup(&self, key: &str) -> Option<SystemTime> {
            // Try direct, lowercase, and a few normalisations. Some
            // apps register as `google-chrome.desktop` but write to
            // `~/.config/google-chrome` (direct), and others like
            // `code` write to `~/.config/Code` (case mismatch).
            let candidates = [
                key.to_lowercase(),
                key.replace('-', "").to_lowercase(),
                key.replace('_', "").to_lowercase(),
            ];
            let mut best: Option<SystemTime> = None;
            for c in candidates {
                if let Some(&t) = self.by_name.get(&c) {
                    best = Some(best.map_or(t, |b| if t > b { t } else { b }));
                }
            }
            best
        }
    }

    fn build_data_dir_index(home: Option<&std::path::Path>) -> DataDirIndex {
        let mut by_name: HashMap<String, SystemTime> = HashMap::new();
        let Some(home) = home else {
            return DataDirIndex { by_name };
        };
        let roots = [
            home.join(".cache"),
            home.join(".config"),
            home.join(".local/share"),
            // App-specific top-level dirs that pre-date XDG and are
            // still where some major apps actually store live data
            // (Firefox/Thunderbird profiles, Flatpak per-app dirs).
            // Pre-indexing their children lets the lookup catch
            // `firefox.desktop` → `~/.mozilla/firefox/` etc.
            home.join(".mozilla"),
            home.join(".thunderbird"),
            home.join(".var/app"),
        ];
        for root in &roots {
            let Ok(rd) = fs::read_dir(root) else { continue };
            for entry in rd.flatten() {
                let Ok(meta) = entry.metadata() else { continue };
                if !meta.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                // Index under several normalisations so the lookup
                // side doesn't have to know every variant.
                for key in [
                    name.to_lowercase(),
                    name.replace('-', "").to_lowercase(),
                    name.replace('_', "").to_lowercase(),
                ] {
                    by_name
                        .entry(key)
                        .and_modify(|t| {
                            if mtime > *t {
                                *t = mtime;
                            }
                        })
                        .or_insert(mtime);
                }
            }
        }
        DataDirIndex { by_name }
    }
}

// ───────────────────────── Windows ─────────────────────────
#[cfg(target_os = "windows")]
mod platform {
    use std::{fs, path::PathBuf};

    use super::StaleApp;

    pub(super) fn scan() -> Vec<StaleApp> {
        let mut roots: Vec<PathBuf> = Vec::new();
        if let Some(p) = std::env::var_os("ProgramFiles") {
            roots.push(PathBuf::from(p));
        }
        if let Some(p) = std::env::var_os("ProgramFiles(x86)") {
            roots.push(PathBuf::from(p));
        }
        if let Some(p) = std::env::var_os("LOCALAPPDATA") {
            roots.push(PathBuf::from(p).join("Programs"));
        }
        let mut out = Vec::new();
        for root in roots {
            let Ok(rd) = fs::read_dir(&root) else { continue };
            for entry in rd.flatten() {
                let Ok(meta) = entry.metadata() else { continue };
                if !meta.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                let path = entry.path();
                let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                out.push(StaleApp {
                    name,
                    install_path: path,
                    bundle_bytes: 0,
                    last_touched: mtime,
                    last_used: Some(mtime),
                });
            }
        }
        out
    }
}

// ───────────────────────── Other / fallback ─────────────────────────
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod platform {
    use super::StaleApp;
    pub fn scan() -> Vec<StaleApp> {
        Vec::new()
    }
}
