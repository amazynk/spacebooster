//! Per-model AI/ML cache explorer.
//!
//! Where the rest of the catalogue lumps "Hugging Face hub cache" into a
//! single line, this module lists **each model** individually:
//!
//!   ~/.cache/huggingface/hub/
//!     models--meta-llama--Llama-3-70B-Instruct      ⟶ 135.2 GiB · 4mo ago
//!     models--stabilityai--stable-diffusion-xl       ⟶  6.5 GiB · 2d ago
//!     models--openai--whisper-large-v3                ⟶  2.9 GiB · 3w ago
//!
//! Same treatment for `~/.ollama/models/`, `~/.lmstudio/models/`, and
//! `~/.cache/torch/hub/`. The
//! resulting per-model `ScanTarget`s flow through the normal pipeline:
//! the scanner sizes each one, the picker shows them as checkboxes, the
//! cleaner deletes the chosen ones.
//!
//! Currently we emit a `CleanupMethod::Delete` for every model. Where a
//! native command exists (e.g. `ollama rm <model>`) we'd be more polite,
//! but for HF and `PyTorch` it's plain rm — there's no built-in eviction.

use std::path::{Path, PathBuf};

use crate::models::{Category, CleanupMethod, RiskLevel, ScanTarget};

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Top-level entry. The scanner fills in size / `file_count` / `last_used`.
pub fn discover() -> Vec<ScanTarget> {
    let mut out = Vec::new();
    out.extend(huggingface());
    out.extend(ollama());
    out.extend(lmstudio());
    out.extend(torch_hub());
    out
}

/// Hugging Face hub caches live in `models--<org>--<name>/`. We unmangle
/// that back to the original `org/name` for display.
fn huggingface() -> Vec<ScanTarget> {
    let mut out = Vec::new();
    let roots = [home().join(".cache/huggingface/hub"), home().join("Library/Caches/huggingface/hub")];
    for root in &roots {
        let Ok(rd) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let dirname = entry.file_name().to_string_lossy().to_string();
            // Recognised prefixes — HF uses these for different repo kinds.
            let (kind, stripped) = if let Some(s) = dirname.strip_prefix("models--") {
                ("model", s)
            } else if let Some(s) = dirname.strip_prefix("datasets--") {
                ("dataset", s)
            } else if let Some(s) = dirname.strip_prefix("spaces--") {
                ("space", s)
            } else {
                continue;
            };
            // The double-dash separator unmangles to `/`.
            let pretty = stripped.replace("--", "/");
            let display = format!("[HF {kind}] {pretty}");
            out.push(ScanTarget::new(
                format!("aiml-hf-{kind}-{dirname}"),
                display,
                Category::AiMl,
                RiskLevel::Moderate,
                aiml_description("Hugging Face cache entry. Redownloads on next use."),
                CleanupMethod::Delete,
                vec![path],
            ));
        }
    }
    out
}

/// Ollama stores model blobs under `~/.ollama/models/blobs/` keyed by
/// SHA, with manifests in `~/.ollama/models/manifests/`. We surface one
/// target per *manifest* (=one user-visible model:tag) and let the user
/// delete it via `ollama rm` so the blob refcounts stay consistent.
fn ollama() -> Vec<ScanTarget> {
    let mut out = Vec::new();
    let manifest_root = home().join(".ollama/models/manifests");
    if !manifest_root.is_dir() {
        return out;
    }

    // Walk: registry/library/<name>/<tag> (file)
    walk_manifests(&manifest_root, &manifest_root, &mut out);
    add_own_blobs(&home().join(".ollama/models/blobs"), &mut out);
    out
}

/// The blob files a manifest names (its layers and config).
fn manifest_blobs(manifest: &Path, blobs: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(manifest) else { return Vec::new() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return Vec::new() };
    let mut out: Vec<PathBuf> = v
        .get("layers")
        .and_then(|l| l.as_array())
        .into_iter()
        .flatten()
        .chain(v.get("config"))
        .filter_map(|l| l.get("digest").and_then(|d| d.as_str()))
        .map(|d| blobs.join(d.replace(':', "-")))
        .collect();
    out.dedup();
    out
}

/// Adds to each model the blobs no other model uses, so its size is what `ollama rm` frees (as
/// the app counts it). Blobs shared with another model stay out: they aren't freed.
fn add_own_blobs(blobs: &Path, out: &mut [ScanTarget]) {
    let per_model: Vec<Vec<PathBuf>> =
        out.iter().map(|t| t.paths.first().map_or_else(Vec::new, |m| manifest_blobs(m, blobs))).collect();
    let mut users: std::collections::HashMap<&Path, usize> = std::collections::HashMap::new();
    for list in &per_model {
        for b in list {
            *users.entry(b.as_path()).or_default() += 1;
        }
    }
    for (t, list) in out.iter_mut().zip(&per_model) {
        for b in list {
            if users.get(b.as_path()) == Some(&1) && b.is_file() && !t.paths.contains(b) {
                t.paths.push(b.clone());
            }
        }
    }
}

fn walk_manifests(root: &Path, cur: &Path, out: &mut Vec<ScanTarget>) {
    let Ok(rd) = std::fs::read_dir(cur) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            walk_manifests(root, &p, out);
        } else if p.is_file() {
            // The manifest file's path encodes the model coordinates.
            // e.g.   <root>/registry.ollama.ai/library/llama3.1/8b
            let Ok(rel) = p.strip_prefix(root) else {
                continue;
            };
            let comps: Vec<String> =
                rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            if comps.len() < 3 {
                continue;
            }
            // last = tag; second-to-last = model name; everything before
            // the model name is the registry/namespace path.
            let tag = comps.last().cloned().unwrap_or_default();
            let model = comps.get(comps.len() - 2).cloned().unwrap_or_default();
            let display = format!("[Ollama] {model}:{tag}");
            let id = format!("aiml-ollama-{model}-{tag}");
            // We delete the manifest *file* — the user should follow up
            // with `ollama prune` to GC the orphaned blobs, but the
            // remove command does it natively if `ollama` is on PATH.
            let cleanup = CleanupMethod::Command {
                program: "ollama".into(),
                args: vec!["rm".into(), format!("{}:{}", model, tag)],
                cwd: None,
            };
            out.push(ScanTarget::new(
                id,
                display,
                Category::AiMl,
                RiskLevel::High,
                aiml_description("Ollama model. Removing via `ollama rm` frees its blobs too."),
                cleanup,
                vec![p],
            ));
        }
    }
}

/// LM Studio organises downloads as `~/.lmstudio/models/<publisher>/<repo>/`,
/// with one or more `.gguf` quantizations inside each repo directory. We
/// surface one target per `<publisher>/<repo>` — that matches HF's
/// repo-level granularity and is the typical "delete this model" unit.
fn lmstudio() -> Vec<ScanTarget> {
    let mut out = Vec::new();
    let root = home().join(".lmstudio/models");
    let Ok(rd) = std::fs::read_dir(&root) else {
        return out;
    };
    for pub_entry in rd.flatten() {
        let pub_path = pub_entry.path();
        if !pub_path.is_dir() {
            continue;
        }
        let publisher = pub_entry.file_name().to_string_lossy().to_string();
        let Ok(repos) = std::fs::read_dir(&pub_path) else {
            continue;
        };
        for repo_entry in repos.flatten() {
            let repo_path = repo_entry.path();
            if !repo_path.is_dir() {
                continue;
            }
            let repo = repo_entry.file_name().to_string_lossy().to_string();
            let display = format!("[LM Studio] {publisher}/{repo}");
            out.push(ScanTarget::new(
                format!("aiml-lmstudio-{publisher}-{repo}"),
                display,
                Category::AiMl,
                RiskLevel::High,
                aiml_description(
                    "LM Studio model. Redownloads via the app's discover view if you want it back.",
                ),
                CleanupMethod::Delete,
                vec![repo_path],
            ));
        }
    }
    out
}

/// `PyTorch` hub stores model checkpoints in `~/.cache/torch/hub/checkpoints/`.
/// Each file is one model, named like `resnet50-19c8e357.pth`.
fn torch_hub() -> Vec<ScanTarget> {
    let mut out = Vec::new();
    let roots =
        [home().join(".cache/torch/hub/checkpoints"), home().join("Library/Caches/torch/hub/checkpoints")];
    for root in &roots {
        let Ok(rd) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("model").to_string();
            let display = format!("[Torch Hub] {name}");
            out.push(ScanTarget::new(
                format!("aiml-torch-{name}"),
                display,
                Category::AiMl,
                RiskLevel::Moderate,
                aiml_description("PyTorch hub checkpoint. Re-fetched on next torch.hub.load()."),
                CleanupMethod::Delete,
                vec![p],
            ));
        }
    }
    out
}

/// Append a one-line aside to AI/ML target descriptions when humor
/// is on. Strictly cosmetic — the cleanup logic only consults paths
/// and methods. Off-mode returns the plain description unchanged so
/// scripts depending on exact strings still get them.
fn aiml_description(base: &str) -> String {
    const ASIDES: &[&str] = &[
        "You ran it twice, then forgot it existed.",
        "Briefly impressed you in 2024.",
        "Took up GPU space, then disk space.",
        "Made one cool demo, then nothing.",
        "Refuses to leave the laptop on its own.",
        "Tomorrow there will be a better one anyway.",
    ];
    if !crate::humor::enabled() {
        return base.to_string();
    }
    format!("{} {}", base, crate::humor::pick(ASIDES, ""))
}

#[cfg(test)]
mod own_blob_tests {
    #![allow(clippy::unwrap_used, reason = "tests")]
    use super::*;

    #[test]
    fn a_model_counts_only_the_blobs_no_other_model_uses() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = dir.path().join("blobs");
        std::fs::create_dir(&blobs).unwrap();
        for b in ["sha256-a", "sha256-b", "sha256-c"] {
            std::fs::write(blobs.join(b), b"x").unwrap();
        }
        let manifest = |name: &str, layers: &[&str]| {
            let p = dir.path().join(name);
            let layers: Vec<String> = layers.iter().map(|d| format!("{{\"digest\":\"{d}\"}}")).collect();
            std::fs::write(
                &p,
                format!("{{\"config\":{{\"digest\":\"sha256:c\"}},\"layers\":[{}]}}", layers.join(",")),
            )
            .unwrap();
            ScanTarget::new(name, name, Category::AiMl, RiskLevel::High, "", CleanupMethod::Delete, vec![p])
        };
        let mut out = vec![manifest("one", &["sha256:a", "sha256:b"]), manifest("two", &["sha256:b"])];
        add_own_blobs(&blobs, &mut out);
        // `b` and the config `c` are shared, so only `a` is one's own; two has nothing of its own.
        assert_eq!(out[0].paths, vec![dir.path().join("one"), blobs.join("sha256-a")]);
        assert_eq!(out[1].paths, vec![dir.path().join("two")]);
    }
}
