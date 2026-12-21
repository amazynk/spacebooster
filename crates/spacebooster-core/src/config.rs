//! Per-user configuration at `~/.spacebooster/config.toml`.
//!
//! Everything is optional. Missing file → all defaults. Missing field →
//! that one default. Misformatted file → we log a warning to stderr and
//! fall back to defaults rather than refusing to run (the user's disk
//! crisis is more urgent than their TOML hygiene).
//!
//! Resolution order for the `quarantine` toggle:
//!   1. CLI flag (`--no-quarantine` / `--quarantine`).
//!   2. Per-target override in this file (`[targets."<id>"]`).
//!   3. Env var `SPACEBOOSTER_QUARANTINE=0|1`.
//!   4. Global `quarantine` setting in this file.
//!   5. Built-in default (`true`).
//!
//! Example:
//!
//! ```toml
//! # Global defaults
//! quarantine        = true        # quarantine cleanups by default
//! quarantine_ttl    = "30d"       # how long to hold quarantined data
//! quarantine_cap_gb = 50          # warn at, hard-purge above this much
//!
//! # Per-target overrides. Use target IDs from `spacebooster list`.
//! [targets."rust-cargo-registry-cache"]
//! quarantine = false              # safe enough to delete outright
//!
//! [targets."ios-xcode-archives"]
//! quarantine = true               # extra paranoid — keep for full TTL
//! ```

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};

#[expect(clippy::struct_excessive_bools, reason = "independent on/off settings of the config file")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Global "quarantine cleanups by default" toggle. Default: `true`.
    pub quarantine: bool,
    /// How long to hold quarantined data before auto-purge. Accepts
    /// `"30d"`, `"12h"`, `"2w"`, `"3600s"` etc. Default: 30 days.
    #[serde(deserialize_with = "parse_duration")]
    pub quarantine_ttl: Duration,
    /// Soft cap in GiB. At 80 % we warn; at 100 % we purge oldest
    /// sessions regardless of TTL. `0` disables the cap. Default: 50 GiB.
    pub quarantine_cap_gb: u64,
    /// When doing a *direct* delete (no quarantine), route through the OS
    /// trash (Recycle Bin on Windows, .Trash on macOS, XDG Trash on Linux)
    /// instead of `unlink`. Slower for big trees but keeps OS-level recovery.
    /// Default: `true`. Override at runtime with `--trash` / `--no-trash`
    /// or `SPACEBOOSTER_TRASH=0|1`.
    pub use_os_trash: bool,
    /// Default sort order for the report. One of `"size"`, `"opportunity"`,
    /// `"age"`. Default: `"size"`. Override at runtime with `--sort`.
    pub default_sort: String,
    /// Suppress the random Zynk sponsor tagline at the end of every run.
    /// Default: `false`. Override at runtime with `SPACEBOOSTER_NO_AD=1`.
    pub no_ad: bool,
    /// Suppress the animated splash banner. Default: `false`. Override at
    /// runtime with `--no-banner` or `SPACEBOOSTER_NO_ANIMATE=1`.
    pub no_banner: bool,
    /// Whether the app makes wisecracks (rotating subtitles, empty-state
    /// quips, classifier asides). Default: `true`. Turn off with
    /// `humor = false` here, `--serious` on the CLI, or by pressing
    /// `H` inside the picker. Off-mode keeps the same code paths, just
    /// substitutes laconic literal messages.
    pub humor: bool,
    /// Default strategy for `spacebooster quarantine restore` /
    /// `spacebooster undo` when no `--strategy` flag is passed. One of
    /// `"prompt"`, `"refuse"`, `"rename"`, `"overwrite"`. Default
    /// `"prompt"` (interactive when a TTY is attached, else `"refuse"`).
    pub default_restore_strategy: String,
    /// Absolute paths the scanner should not descend into. Walkers
    /// drop these silently (no "permission denied" surfacing). Useful
    /// for network mounts (NFS, SMB), large reference datasets you
    /// don't want in the report, or anything else that's expensive
    /// to read and uninteresting. Also extendable per-run via
    /// `--skip-path <path>` (repeatable).
    #[serde(default)]
    pub skip_paths: Vec<std::path::PathBuf>,
    /// Hide per-item cleanup result lines that freed fewer than this
    /// many bytes; the totals still include them but the list isn't
    /// cluttered by 8 KB items. Default: 1 MiB. Set to 0 to show every
    /// outcome. Override per-run with `--show-small`.
    pub small_item_threshold_bytes: u64,
    /// Per-target-id overrides. Key is the `ScanTarget.id`.
    pub targets: BTreeMap<String, TargetOverride>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TargetOverride {
    /// Override the global `quarantine` toggle for this specific target.
    pub quarantine: Option<bool>,
    /// Free-form note shown when the target appears in the picker.
    pub note: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            quarantine: true,
            quarantine_ttl: Duration::from_hours(720),
            quarantine_cap_gb: 50,
            use_os_trash: true,
            default_sort: "size".to_string(),
            no_ad: false,
            no_banner: false,
            humor: true,
            default_restore_strategy: "prompt".to_string(),
            skip_paths: Vec::new(),
            // 5 MiB threshold — anything smaller collapses into a summary
            // line. Empirically the "show every 8 KB item" output is just
            // noise: the user cares about the GB-scale stuff and a single
            // "+N small items, X total" line for the rest.
            small_item_threshold_bytes: 5 * 1024 * 1024,
            targets: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Parse the contents of a `config.toml`. Missing keys take their
    /// defaults.
    pub fn from_toml(s: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(s)
    }

    /// Load `<data_dir>/config.toml`. Returns the parsed config, or
    /// `Default` (with a stderr warning) if the file is missing or malformed.
    pub fn load() -> Self {
        let path = path();
        if !path.exists() {
            return Self::default();
        }
        match std::fs::read_to_string(&path) {
            Ok(s) => match Self::from_toml(&s) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!(
                        "spacebooster: warning — config at {} is malformed ({}). \
                         Using defaults.",
                        path.display(),
                        e
                    );
                    Self::default()
                }
            },
            Err(e) => {
                eprintln!(
                    "spacebooster: warning — could not read config at {} ({}). \
                     Using defaults.",
                    path.display(),
                    e
                );
                Self::default()
            }
        }
    }

    /// Final decision: should the cleanup for `target_id` go to quarantine?
    /// `cli_override` is `Some(true)` for `--quarantine`, `Some(false)` for
    /// `--no-quarantine`, `None` if neither flag was passed.
    pub fn quarantine_for(&self, target_id: &str, cli_override: Option<bool>) -> bool {
        self.quarantine_for_with_env(target_id, cli_override, std::env::var("SPACEBOOSTER_QUARANTINE").ok())
    }

    /// [`Self::quarantine_for`] with the `SPACEBOOSTER_QUARANTINE` value
    /// passed in, so tests don't have to change the process environment.
    fn quarantine_for_with_env(
        &self,
        target_id: &str,
        cli_override: Option<bool>,
        env: Option<String>,
    ) -> bool {
        if let Some(c) = cli_override {
            return c;
        }
        if let Some(t) = self.targets.get(target_id)
            && let Some(q) = t.quarantine
        {
            return q;
        }
        if let Some(env) = env {
            return matches!(env.trim(), "1" | "true" | "yes" | "on");
        }
        self.quarantine
    }

    /// Final decision for "should direct-delete go through OS trash?"
    /// Resolution: CLI flag > env var > config field > default (`true`).
    pub fn use_os_trash(&self, cli_override: Option<bool>) -> bool {
        if let Some(c) = cli_override {
            return c;
        }
        if let Ok(env) = std::env::var("SPACEBOOSTER_TRASH") {
            return matches!(env.trim(), "1" | "true" | "yes" | "on");
        }
        self.use_os_trash
    }
}

fn path() -> PathBuf {
    crate::db::data_dir().join("config.toml")
}

/// Accept human-friendly durations: "30d", "12h", "1w", "3600s", "500ms", or
/// a raw number of seconds.
fn parse_duration<'de, D>(d: D) -> Result<Duration, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    let raw = String::deserialize(d)?;
    let s = raw.trim();
    if s.is_empty() {
        return Ok(Duration::from_hours(720));
    }
    // Split into number + suffix.
    let split_at = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
    let (num_part, suffix) = s.split_at(split_at);
    let n: f64 = num_part.parse().map_err(|e| Error::custom(format!("not a number: {e}")))?;
    let multiplier_secs = match suffix.trim() {
        "" | "s" => 1.0,
        "ms" => 0.001,
        "m" => 60.0,
        "h" => 3600.0,
        "d" => 86_400.0,
        "w" => 604_800.0,
        other => return Err(Error::custom(format!("unknown duration suffix: {other}"))),
    };
    let secs = (n * multiplier_secs).max(0.0);
    Ok(Duration::from_secs_f64(secs))
}

/// Write a starter config file with comments to help users customise. No-op
/// if a file already exists. Used by `spacebooster config init`.
pub fn write_default_if_missing() -> std::io::Result<bool> {
    let p = path();
    if p.exists() {
        return Ok(false);
    }
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&p, DEFAULT_TOML)?;
    Ok(true)
}

const DEFAULT_TOML: &str = r#"# ─── Spacebooster · user configuration ──────────────────────────────────
#
# Auto-generated on first run. Every field below is COMMENTED OUT and
# shows its built-in default. Uncomment + edit any line to override.
#
# Resolution order (highest wins):
#   1. CLI flag                  (--no-quarantine, --no-trash, ...)
#   2. Per-target override       ([targets."<id>"] blocks below)
#   3. Environment variable      (SPACEBOOSTER_QUARANTINE=0, NO_COLOR=1, ...)
#   4. This file                 (global defaults below)
#   5. Built-in defaults         (what you'd get with an empty config)
#
# Locations:
#   config file:        ~/.spacebooster/config.toml  (this file)
#   state DB:           ~/.spacebooster/state.db     (history + quarantine index)
#   quarantine root:    ~/.spacebooster/quarantine/  (held data, sidecar manifests)
# Set SPACEBOOSTER_HOME=/some/path to relocate all of the above.
#
# ─── cleanup behaviour ──────────────────────────────────────────────────

# Default cleanup mode. `true` = quarantine (recommended; reversible until
# TTL fires). `false` = direct delete (no safety net but immediate disk
# recovery).
# Override per-run with --quarantine / --no-quarantine, or with
# SPACEBOOSTER_QUARANTINE=0|1.
# quarantine = true

# How long quarantined data is held before auto-purge.
# Accepts:  "30d"  "12h"  "2w"  "500ms"  "3600s"  or a bare number of seconds.
# quarantine_ttl = "30d"

# Soft cap on the quarantine root, in GiB. At 80 % of this we warn; at
# 100 % we purge oldest sessions regardless of their TTL. Set to 0 to
# disable the cap entirely.
# quarantine_cap_gb = 50

# When doing a *direct* delete (i.e. quarantine = false), route through
# the OS trash (Recycle Bin on Windows, .Trash on macOS, XDG Trash on
# Linux) instead of `unlink`. Slower for very large trees, but keeps the
# OS-level recovery story intact.
# Override per-run with --trash / --no-trash, or with SPACEBOOSTER_TRASH=0|1.
# use_os_trash = true

# ─── reporting ──────────────────────────────────────────────────────────

# How to rank the report. One of "size", "opportunity" (bytes × age ÷
# regen-cost — the items where cleaning genuinely pays off), or "age"
# (oldest first).
# Override per-run with --sort {size|opportunity|age}.
# default_sort = "size"

# Suppress the random Zynk sponsor tagline at the end of every run.
# Override per-run with SPACEBOOSTER_NO_AD=1.
# no_ad = false

# Suppress the animated splash banner. Override per-run with --no-banner
# or SPACEBOOSTER_NO_ANIMATE=1.
# no_banner = false

# Whether the app makes wisecracks. The splash subtitle rotates, the
# big-folder classifier adds context, the post-clean ad picks one of a
# dozen taglines, and so on. Tone is dry; nothing here ever lies about
# what was found, only how it's phrased. Off-mode (`humor = false`) is
# strictly laconic — useful in CI, scripted runs, or 2 AM incidents.
# You can also flip it per-run with `--serious`, or temporarily with
# `H` inside the picker.
# humor = true

# Hide per-item cleanup result lines that freed fewer than this many bytes.
# Totals still include everything; the list just doesn't show the 8-KB
# noise. Default: 5 MiB (5242880). Set to 0 to always show every result.
# Override per-run with --show-small.
# small_item_threshold_bytes = 5242880

# Default strategy when restoring a quarantine session and no
# --strategy is passed on the CLI. One of:
#   "prompt"    — ask interactively if there are conflicts (default).
#   "refuse"    — leave conflicting destinations alone.
#   "rename"    — restore conflicts as <orig>.restored, .restored.1, …
#   "overwrite" — replace whatever is currently at the destination.
# Override per-run with `--strategy <…>`.
# default_restore_strategy = "prompt"

# Absolute paths the scanner should never descend into. Useful for
# network mounts (NFS, SMB, sshfs), large reference datasets you don't
# want in the report, or anything else slow and uninteresting. Walkers
# drop these silently — no permission-denied warning. Also extendable
# per-run with one or more `--skip-path <path>` flags.
# skip_paths = ["/mnt/nas", "/Volumes/external-photos"]

# ─── per-target overrides ───────────────────────────────────────────────
#
# Keys are target IDs as printed by `spacebooster list`. Both fields are
# optional. Use these to lock in choices you keep making by hand.

# [targets."rust-cargo-registry-cache"]
# quarantine = false              # safe enough to delete outright
# note       = "regenerated automatically by cargo on next build"

# [targets."ios-xcode-archives"]
# quarantine = true               # extra paranoid: always quarantine

# [targets."ai-ollama-models"]
# quarantine = false              # too big to ever quarantine sensibly

# ─── end ────────────────────────────────────────────────────────────────
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::isolated_home;

    #[test]
    fn defaults_when_missing() {
        let (_td, _lock) = isolated_home();
        let c = Config::load();
        assert!(c.quarantine);
        assert_eq!(c.quarantine_ttl, Duration::from_hours(720));
        assert_eq!(c.quarantine_cap_gb, 50);
        assert!(c.targets.is_empty());
    }

    #[test]
    fn parses_full_config() {
        let (_td, _lock) = isolated_home();
        std::fs::write(
            crate::db::data_dir().join("config.toml"),
            r#"
quarantine = false
quarantine_ttl = "7d"
quarantine_cap_gb = 10
[targets."rust-cargo-registry-cache"]
quarantine = true
note = "Local override"
"#,
        )
        .unwrap();
        let c = Config::load();
        assert!(!c.quarantine);
        assert_eq!(c.quarantine_ttl, Duration::from_hours(168));
        assert_eq!(c.quarantine_cap_gb, 10);
        assert_eq!(c.targets.get("rust-cargo-registry-cache").unwrap().quarantine, Some(true));
    }

    #[test]
    fn override_resolution_order() {
        let (_td, _lock) = isolated_home();
        std::fs::write(
            crate::db::data_dir().join("config.toml"),
            r#"
quarantine = false
[targets."foo"]
quarantine = true
"#,
        )
        .unwrap();
        let c = Config::load();
        // CLI flag wins
        assert!(!c.quarantine_for("foo", Some(false)));
        assert!(c.quarantine_for("foo", Some(true)));
        // Per-target wins over global
        assert!(c.quarantine_for("foo", None));
        // Global wins for un-overridden target
        assert!(!c.quarantine_for("bar", None));
    }

    #[test]
    fn env_var_overrides_global() {
        let (_td, _lock) = isolated_home();
        std::fs::write(crate::db::data_dir().join("config.toml"), "quarantine = false\n").unwrap();
        let c = Config::load();
        assert!(c.quarantine_for_with_env("foo", None, Some("1".to_owned())));
        assert!(!c.quarantine_for_with_env("foo", None, None));
    }

    #[test]
    fn malformed_config_falls_back() {
        let (_td, _lock) = isolated_home();
        std::fs::write(crate::db::data_dir().join("config.toml"), "not valid {{ toml").unwrap();
        let c = Config::load();
        assert!(c.quarantine); // default
    }

    #[test]
    fn duration_suffixes() {
        let (_td, _lock) = isolated_home();
        for (suffix, secs) in [("30d", 30 * 86400u64), ("2w", 14 * 86400), ("12h", 12 * 3600)] {
            std::fs::write(
                crate::db::data_dir().join("config.toml"),
                format!("quarantine_ttl = \"{suffix}\"\n"),
            )
            .unwrap();
            let c = Config::load();
            assert_eq!(c.quarantine_ttl, Duration::from_secs(secs), "suffix {suffix}");
        }
    }
}
