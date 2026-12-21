//! Toolchains and SDKs: every installed version of a language toolchain
//! one by one, grouped by tool, plus Xcode's `DerivedData` and Archives.
//!
//! Versions sit on *lines*: a Node major (20), a Python or Rust minor (3.11, 1.75), a Java major,
//! an Android build-tools major; each Android platform and each rolling Rust channel (`stable`,
//! `nightly`) is a line of its own.
//! - Older versions on a line are offered (Low): the newest on that line does the same job.
//! - The newest on each line is offered but never ticked (Moderate).
//! - A version a project pins (`.nvmrc`, `.node-version`, `.python-version`, `rust-toolchain`,
//!   `rust-toolchain.toml`, `.fvmrc`, `.sdkmanrc`) is kept, with how many projects use it.
//! - `DerivedData` is SAFE (Xcode builds it again); Archives are never ticked (they hold the
//!   symbols crash reports need).
//!
//! The targets come from the developer catalogue (`crate::toolchains`), which already knows
//! each tool's own removal command.

use std::{cmp::Ordering, collections::BTreeMap, path::Path};

use super::{
    developer,
    engine::Scan,
    fsinfo,
    model::{Action, Group, Icon, Msg, RiskLevel, Section},
};
use crate::models::ScanTarget;

const DERIVED_DATA: &str = "ios-xcode-deriveddata";
const ARCHIVES: &str = "ios-xcode-archives";

/// Catalogue targets this goal owns (the simulator ones belong to Simulators).
pub fn owns_target(id: &str) -> bool {
    (id.starts_with("toolchain-") && !super::simulators::replaces_target(id))
        || id == DERIVED_DATA
        || id == ARCHIVES
}

/// `toolchain-<manager>-<hash>` → `<manager>`.
fn manager_of(id: &str) -> &str {
    let rest = id.strip_prefix("toolchain-").unwrap_or(id);
    rest.rsplit_once('-').map_or(rest, |(m, _)| m)
}

/// (group id, tool name, pin kind) for a manager.
fn family(manager: &str) -> (&'static str, &'static str, Option<&'static str>) {
    match manager {
        "rustup" => ("rust", "Rust", Some("rust")),
        "nvm" | "n" => ("node", "Node.js", Some("node")),
        "pyenv" => ("python", "Python", Some("python")),
        "fvm" => ("flutter", "Flutter", Some("flutter")),
        "sdkman" => ("java", "Java", Some("java")),
        m if m.starts_with("android") => ("android", "Android SDK", None),
        _ => ("other", "Other toolchains", None),
    }
}

/// What a version row calls the tool: Android's components by name.
fn tool_name(manager: &str, family_name: &'static str) -> &'static str {
    match manager {
        m if m.ends_with("ndk") => "Android NDK",
        m if m.ends_with("build-tools") => "Android build-tools",
        m if m.ends_with("cmdline-tools") => "Android command-line tools",
        m if m.contains("platform") => "Android platform",
        _ => family_name,
    }
}

/// The version as the tool names it: `v20.11.0` → `20.11.0`, a rustup folder → its channel.
fn version_of(manager: &str, dir: &str) -> String {
    match manager {
        "rustup" => crate::toolchains::rustup_channel(dir).to_string(),
        _ => dir.trim_start_matches('v').to_string(),
    }
}

/// The leading `n` numbers of a version, if it starts with one: `3.11.4`, 2 → `3.11`.
fn numeric_prefix(v: &str, n: usize) -> Option<String> {
    let parts: Vec<&str> = v.split(['.', '-', '_']).take(n).collect();
    (parts.len() == n && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())))
        .then(|| parts.join("."))
}

/// The line a version belongs to (see the module docs).
fn line_of(manager: &str, version: &str) -> String {
    let parts = match manager {
        // Python's minor versions run side by side; Rust and Flutter replace theirs.
        "pyenv" => 2,
        m if m.contains("platform") => return format!("{manager}:{version}"),
        _ => 1,
    };
    if manager == "rustup" && version.starts_with("nightly-") {
        return format!("{manager}:nightly-dated");
    }
    numeric_prefix(version, parts)
        .map_or_else(|| format!("{manager}:{version}"), |p| format!("{manager}:{p}"))
}

/// What one project pins: (kind, version).
fn pins_in(dir: &Path) -> Vec<(&'static str, String)> {
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
    let mut out = Vec::new();
    for name in [".nvmrc", ".node-version"] {
        if let Some(v) =
            read(name).and_then(|t| t.lines().next().map(|l| l.trim().trim_start_matches('v').to_string()))
            && !v.is_empty()
            && v.bytes().next().is_some_and(|b| b.is_ascii_digit())
        {
            out.push(("node", v));
        }
    }
    if let Some(t) = read(".python-version") {
        out.extend(t.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| ("python", l.to_string())));
    }
    if let Some(t) = read("rust-toolchain.toml") {
        let channel = t.lines().find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == "channel").then(|| v.trim().trim_matches('"').to_string())
        });
        out.extend(channel.map(|c| ("rust", c)));
    } else if let Some(t) = read("rust-toolchain") {
        out.extend(t.lines().next().map(|l| ("rust", l.trim().to_string())));
    }
    if let Some(v) = read(".fvmrc")
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|j| j.get("flutter").and_then(|f| f.as_str()).map(str::to_string))
    {
        out.push(("flutter", v));
    }
    if let Some(t) = read(".sdkmanrc") {
        out.extend(t.lines().filter_map(|l| l.strip_prefix("java=")).map(|v| ("java", v.trim().to_string())));
    }
    out
}

/// A pin matches a version when it's the same or a prefix on a version boundary (`20` matches
/// `20.11.0`).
fn pin_matches(pin: &str, version: &str) -> bool {
    version == pin || version.starts_with(&format!("{pin}.")) || version.starts_with(&format!("{pin}-"))
}

/// The catalogue's toolchain targets as groups, one per tool.
pub fn groups(scan: &Scan<'_>, targets: &[ScanTarget]) -> Vec<Group> {
    let owned: Vec<&ScanTarget> = targets.iter().filter(|t| owns_target(&t.id) && t.size > 0).collect();
    if owned.is_empty() {
        return Vec::new();
    }
    let needs_pins = owned.iter().any(|t| family(manager_of(&t.id)).2.is_some());
    let pins: Vec<(&'static str, String)> = if needs_pins {
        super::builds::project_folders(scan).iter().flat_map(|d| pins_in(d)).collect()
    } else {
        Vec::new()
    };

    // The newest version on each line.
    let mut newest: BTreeMap<String, String> = BTreeMap::new();
    for t in owned.iter().filter(|t| t.id.starts_with("toolchain-")) {
        let manager = manager_of(&t.id);
        let dir = t.paths.first().map_or_default(|p| fsinfo::name_of(p));
        let v = version_of(manager, &dir);
        let slot = newest.entry(line_of(manager, &v)).or_insert_with(|| v.clone());
        if crate::toolchains::natural_cmp(&v, slot) == Ordering::Greater {
            *slot = v;
        }
    }

    let mut out: Vec<Group> = Vec::new();
    for t in owned {
        let (gid, tool, kind) = if t.id == DERIVED_DATA || t.id == ARCHIVES {
            ("xcode", "Xcode", None)
        } else {
            family(manager_of(&t.id))
        };
        let id = format!("toolchains.{gid}");
        let idx = out.iter().position(|g| g.id == id).unwrap_or_else(|| {
            out.push(Group::new(
                &id,
                Section::Toolchains,
                Icon::Code,
                Msg::new("toolchains-group-title").text("tool", tool),
                Msg::new(if gid == "xcode" { "toolchains-xcode-why" } else { "toolchains-why" }),
            ));
            out.len() - 1
        });
        let mut f = developer::finding(t, &id);
        if t.id == DERIVED_DATA {
            f.risk = RiskLevel::Safe;
            f.recommended = true;
            f.note = Some(Msg::new("toolchains-derived-data"));
        } else if t.id == ARCHIVES {
            f.risk = RiskLevel::Moderate;
            f.recommended = false;
            f.note = Some(Msg::new("toolchains-archives"));
        } else {
            let manager = manager_of(&t.id);
            let dir = t.paths.first().map_or_default(|p| fsinfo::name_of(p));
            let v = version_of(manager, &dir);
            let line = line_of(manager, &v);
            let users =
                kind.map_or(0, |k| pins.iter().filter(|(pk, pv)| *pk == k && pin_matches(pv, &v)).count());
            f.label = Some(
                Msg::new("toolchains-version")
                    .text("tool", tool_name(manager, tool))
                    .text("version", v.clone()),
            );
            f.note = None;
            f.recommended = false;
            if users > 0 {
                f.action = Action::None {
                    reason: Msg::new("toolchains-pinned")
                        .count("count", u64::try_from(users).unwrap_or(u64::MAX)),
                };
                f.risk = RiskLevel::Moderate;
            } else if newest.get(&line).is_some_and(|n| *n == v) {
                f.risk = RiskLevel::Moderate;
                f.note = Some(Msg::new("toolchains-newest"));
            } else {
                f.risk = RiskLevel::Low;
                let newer = newest.get(&line).cloned().unwrap_or_default();
                f.note = Some(Msg::new("toolchains-older").text("newer", newer));
            }
        }
        out[idx].items.push(f);
    }
    for g in &mut out {
        g.items.sort_by(|a, b| {
            let la = a.label.as_ref().map_or_default(Msg::render_en);
            let lb = b.label.as_ref().map_or_default(Msg::render_en);
            crate::toolchains::natural_cmp(&la, &lb)
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_pins() {
        assert_eq!(manager_of("toolchain-android-build-tools-ab12"), "android-build-tools");
        assert_eq!(line_of("nvm", "20.11.0"), "nvm:20");
        assert_eq!(line_of("pyenv", "3.11.4"), "pyenv:3.11");
        assert_eq!(line_of("pyenv", "miniconda3-latest"), "pyenv:miniconda3-latest");
        assert_eq!(line_of("rustup", "1.75.0"), "rustup:1");
        assert_eq!(line_of("fvm", "3.32.8"), "fvm:3");
        assert_eq!(line_of("rustup", "stable"), "rustup:stable");
        assert_eq!(line_of("rustup", "nightly-2024-01-02"), "rustup:nightly-dated");
        assert_eq!(line_of("android-platform", "android-34"), "android-platform:android-34");
        assert_eq!(line_of("sdkman", "21.0.2-tem"), "sdkman:21");
        assert!(
            pin_matches("20", "20.11.0")
                && pin_matches("3.11", "3.11.4")
                && pin_matches("21.0.2-tem", "21.0.2-tem")
        );
        assert!(!pin_matches("2", "20.11.0"));
        assert!(owns_target("toolchain-nvm-abc") && owns_target(ARCHIVES));
        assert!(!owns_target("toolchain-xcode-sim-abc"), "Simulators owns these");
    }
}
