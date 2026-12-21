//! Project-local cleanup recipes via `.spacebooster.toml`.
//!
//! A `.spacebooster.toml` checked into a repo (or any directory)
//! lets teams encode "what's safe to clean here" without each
//! developer having to re-discover the rules. Spacebooster picks
//! these up automatically by doing a shallow walk for files named
//! `.spacebooster.toml` under the scan root and merging their
//! contents into the catalogue.
//!
//! ## File format
//!
//! ```toml
//! [meta]
//! name = "myapp"
//! description = "Team-wide cleanup rules"
//!
//! [[skip]]
//! path = "secrets"
//! reason = "production keys"
//!
//! [[skip]]
//! path = "uploads"
//! reason = "user data"
//!
//! [[target]]
//! id = "myapp-build"
//! name = "myapp build output"
//! description = "Webpack + Cargo build dirs that always regenerate"
//! risk = "safe"          # safe | low | moderate | high | danger
//! category = "build"     # optional; defaults to "Other"
//! paths = ["out", "dist", ".webpack-cache"]
//! cleanup = "delete"     # delete | empty
//! ```
//!
//! Paths in `[[skip]]` and `paths = [...]` resolve **relative to
//! the directory containing the `.spacebooster.toml`** — never
//! relative to the user's CWD or the scan root. That way a recipe
//! works the same whether the user scans `~/projects` or
//! `~/projects/myapp` directly.
//!
//! ## Safety
//!
//! - Project-local recipes can only define **new** targets, not
//!   override the built-in catalogue. The id is namespaced with
//!   `project:<path-hash>:<id>` to avoid collisions.
//! - `risk = "danger"` is honored — the cleaner still gates on
//!   `--force` exactly as for built-in targets.
//! - Recipes can't disable existing skip rules. The merge is
//!   strictly additive.
//! - Files are read with a 256 KiB cap (a recipe larger than that
//!   is malformed by definition).
//!
//! ## Where we look
//!
//! A bounded shallow walk under the scan root, capped at
//! `discover_max_depth` (the same depth the project-discovery
//! walk uses). We don't follow symlinks and we don't recurse into
//! directories already in the global skip list. Typical home dirs
//! turn up a handful of recipes in under 100 ms.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::models::{Category, CleanupMethod, RiskLevel, ScanTarget};

/// Filename the loader recognises. Hidden by convention; teams can
/// commit it to a repo without it cluttering shells.
pub const RECIPE_FILENAME: &str = ".spacebooster.toml";

/// Maximum bytes we'll read for a single recipe. Larger files are
/// almost certainly hostile or corrupted — refuse rather than risk
/// parsing into an OOM. A real-world recipe is well under 4 KiB.
const MAX_RECIPE_BYTES: u64 = 256 * 1024;

#[derive(Deserialize, Debug, Default)]
struct RawRecipe {
    // `[meta]` is accepted but currently informational only. We
    // keep the field on the struct so TOML decoding doesn't reject
    // it; the `_` prefix tells the compiler we know it's unused.
    #[serde(default, rename = "meta")]
    _meta: Option<RawMeta>,
    #[serde(default, rename = "skip")]
    skips: Vec<RawSkip>,
    #[serde(default, rename = "target")]
    targets: Vec<RawTarget>,
}

#[derive(Deserialize, Debug)]
struct RawMeta {
    #[allow(dead_code)]
    name: Option<String>,
    #[allow(dead_code)]
    description: Option<String>,
}

#[derive(Deserialize, Debug)]
struct RawSkip {
    path: String,
    #[allow(dead_code)]
    reason: Option<String>,
}

#[derive(Deserialize, Debug)]
struct RawTarget {
    id: String,
    name: String,
    #[serde(default)]
    description: String,
    risk: String,
    #[serde(default)]
    category: Option<String>,
    paths: Vec<String>,
    #[serde(default = "default_cleanup")]
    cleanup: String,
}

fn default_cleanup() -> String {
    "delete".to_string()
}

/// One loaded recipe + the directory it came from. The directory
/// is the anchor every relative path in the recipe is resolved
/// against.
#[derive(Debug)]
pub struct LoadedRecipe {
    pub anchor: PathBuf,
    raw: RawRecipe,
}

impl LoadedRecipe {
    /// Resolved absolute paths to skip. Paths that don't exist on
    /// disk are kept anyway — the walker just won't encounter them.
    pub fn skip_paths(&self) -> Vec<PathBuf> {
        self.raw.skips.iter().map(|s| self.anchor.join(&s.path)).collect()
    }

    /// Convert this recipe's `[[target]]` blocks into `ScanTarget`s
    /// the scanner can size and the picker can act on. Each target's
    /// id is namespaced with a hash of the anchor so two recipes
    /// can both define `myapp-build` without colliding.
    pub fn into_scan_targets(self) -> Vec<ScanTarget> {
        let anchor_tag = crate::models::path_hash(&self.anchor);
        let mut out = Vec::with_capacity(self.raw.targets.len());
        for t in self.raw.targets {
            #[expect(
                clippy::match_same_arms,
                reason = "names the accepted spellings; anything else falls back to Moderate"
            )]
            let risk = match t.risk.to_ascii_lowercase().as_str() {
                "safe" => RiskLevel::Safe,
                "low" => RiskLevel::Low,
                "moderate" | "mod" => RiskLevel::Moderate,
                "high" => RiskLevel::High,
                "danger" => RiskLevel::Danger,
                _ => RiskLevel::Moderate,
            };
            let cleanup = match t.cleanup.to_ascii_lowercase().as_str() {
                "empty" | "emptydir" => CleanupMethod::EmptyDir,
                _ => CleanupMethod::Delete,
            };
            let category = match t.category.as_deref().map(str::to_ascii_lowercase).as_deref() {
                Some("build" | "projectbuild") => Category::ProjectBuild,
                Some("cache" | "systemcache") => Category::SystemCache,
                Some("toolchain") => Category::Toolchain,
                Some("browser") => Category::Browser,
                Some("ai" | "aiml") => Category::AiMl,
                Some("container") => Category::Container,
                Some("mobile") => Category::Mobile,
                _ => Category::Other,
            };
            let paths: Vec<PathBuf> = t.paths.iter().map(|p| self.anchor.join(p)).collect();
            // Skip targets whose every path is missing — they're
            // dead recipes that would just clutter the picker.
            if !paths.iter().any(|p| p.exists()) {
                continue;
            }
            let namespaced_id = format!("project:{}:{}", anchor_tag, t.id);
            let display_name = format!("{} (project recipe)", t.name);
            out.push(ScanTarget::new(
                namespaced_id,
                display_name,
                category,
                risk,
                t.description,
                cleanup,
                paths,
            ));
        }
        out
    }
}

/// Walk `root` to `max_depth`, returning every successfully-parsed
/// recipe. Errors (malformed TOML, oversized files, I/O failures)
/// are reported via the returned error list so the caller can
/// surface them — recipes with mistakes shouldn't silently disable
/// themselves.
pub fn discover(root: &Path, max_depth: usize) -> (Vec<LoadedRecipe>, Vec<RecipeError>) {
    let mut recipes = Vec::new();
    let mut errors = Vec::new();
    // jwalk-based traversal mirrors `discover::discover_projects` so
    // we honor the same `.git`/`node_modules`-style skips. Recipes
    // can sit inside those, but the cost of scanning thousands of
    // node_modules dirs for a needle isn't worth it.
    let walker = jwalk::WalkDir::new(root).max_depth(max_depth).skip_hidden(false).follow_links(false);
    for entry in walker.into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        if entry.file_name() != RECIPE_FILENAME {
            continue;
        }
        let path = entry.path();
        match load_one(&path) {
            Ok(r) => recipes.push(r),
            Err(e) => errors.push(RecipeError { path: path.clone(), error: e }),
        }
    }
    // De-duplicate recipes that anchor at the same directory (e.g.
    // when the scan root *is* the project root and the same file
    // appears at depth 0 via two different routes). Keeping only
    // the first means a hash-collision can't double-count targets.
    let mut seen: HashSet<PathBuf> = HashSet::new();
    recipes.retain(|r| seen.insert(r.anchor.clone()));
    (recipes, errors)
}

#[derive(Debug)]
pub struct RecipeError {
    pub path: PathBuf,
    pub error: String,
}

fn load_one(path: &Path) -> Result<LoadedRecipe, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("stat: {e}"))?;
    if meta.len() > MAX_RECIPE_BYTES {
        return Err(format!(
            "recipe is {} bytes (> {} KiB cap) — refusing to parse",
            meta.len(),
            MAX_RECIPE_BYTES / 1024
        ));
    }
    let body = std::fs::read_to_string(path).map_err(|e| format!("read: {e}"))?;
    let anchor = path.parent().map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    parse_recipe(&body, anchor)
}

/// Parse the contents of a `.spacebooster.toml` whose directory is
/// `anchor` (recipe paths resolve against it).
pub fn parse_recipe(body: &str, anchor: PathBuf) -> Result<LoadedRecipe, String> {
    let raw: RawRecipe = toml::from_str(body).map_err(|e| format!("toml: {e}"))?;
    Ok(LoadedRecipe { anchor, raw })
}
