//! AI models: one row per model, grouped by the tool that downloaded it,
//! with its size and when it was last used. Nothing is ticked; everything goes to quarantine,
//! so a model can be brought back without downloading it again.
//!
//! - Ollama: one row per `model:tag` manifest. Its blobs go with it; blobs another model also
//!   uses stay, and the row says how much is shared. A model Ollama has loaded right now
//!   (`ollama ps`) is left alone.
//! - Hugging Face hub: one row per model, dataset or space repo.
//! - LM Studio, Jan: one row per model folder. `GPT4All`, `PyTorch` hub, Whisper: one per file.
//! - Other model caches (Keras, TensorFlow Hub, fastai, MLC, MLX, llama.cpp, Cortex): one row
//!   per cache folder.
//!
//! This replaces the developer catalogue's AI targets, so nothing is counted twice.

use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
};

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
    id.starts_with("ai-") || id.starts_with("aiml-")
}

fn group(id: &str, tool: &str) -> Group {
    Group::new(
        &format!("models.{id}"),
        Section::Models,
        Icon::Package,
        Msg::new("models-tool-title").text("tool", tool),
        Msg::new(format!("models-{id}-why")),
    )
}

fn row(
    g: &Group,
    path: PathBuf,
    size: u64,
    risk: RiskLevel,
    name: &str,
    used: Option<i64>,
    now: i64,
) -> Finding {
    let kind = if path.is_dir() { FindingKind::Folder } else { FindingKind::File };
    Finding::new(&g.id, path, size, kind, FileType::Other, risk, Action::quarantine())
        .label(Msg::new("models-model").text("name", name))
        .used(used.filter(|t| *t <= now + 86_400), UsedSource::Used)
        .personal(false)
        .recommended(false)
}

/// One row per child of `root` that `keep` accepts, named by `name_of`.
fn child_rows(
    scan: &Scan<'_>,
    g: &mut Group,
    root: &Path,
    risk: RiskLevel,
    keep: impl Fn(&Path) -> bool,
    name_of: impl Fn(&Path) -> String,
) {
    for p in fsinfo::children(root) {
        if scan.cancelled() {
            return;
        }
        if !keep(&p) || g.items.iter().any(|f| f.path == p) {
            continue;
        }
        let u = fsinfo::usage(&p, scan.os(), scan.cancel);
        if u.bytes == 0 {
            continue;
        }
        let f = row(g, p.clone(), u.bytes, risk, &name_of(&p), u.newest_used, scan.ctx.now);
        g.items.push(f);
    }
}

fn is_dir(p: &Path) -> bool {
    fsinfo::lstat(p).is_some_and(|s| s.is_dir)
}

fn model_file(p: &Path) -> bool {
    let n = fsinfo::name_of(p);
    fsinfo::lstat(p).is_some_and(|s| s.is_file)
        && ["gguf", "bin", "pt", "pth", "safetensors", "ckpt", "onnx"].iter().any(|e| fsinfo::has_ext(&n, e))
}

// ───────────────────────────── Ollama ─────────────────────────────

struct OllamaModel {
    name: String,
    manifest: PathBuf,
    blobs: Vec<PathBuf>,
}

/// `registry.ollama.ai/library/llama3.1/8b` → `llama3.1:8b`; other namespaces and registries
/// keep their prefix, as `ollama list` shows them.
fn ollama_name(rel: &[String]) -> Option<String> {
    let [prefix @ .., model, tag] = rel else { return None };
    let prefix: Vec<&str> = match prefix {
        [registry, ns] if registry == "registry.ollama.ai" && ns == "library" => vec![],
        [registry, rest @ ..] if registry == "registry.ollama.ai" => {
            rest.iter().map(String::as_str).collect()
        }
        all => all.iter().map(String::as_str).collect(),
    };
    let mut name = prefix.join("/");
    if !name.is_empty() {
        name.push('/');
    }
    Some(format!("{name}{model}:{tag}"))
}

fn ollama_models(models: &Path) -> Vec<OllamaModel> {
    let mut out = Vec::new();
    for dir in ["manifests", "manifests-v2"] {
        let root = models.join(dir);
        for entry in walkdir::WalkDir::new(&root).follow_links(false).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let Ok(rel) = entry.path().strip_prefix(&root) else { continue };
            let parts: Vec<String> =
                rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            let Some(name) = ollama_name(&parts) else { continue };
            let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
            let digests = v
                .get("layers")
                .and_then(|l| l.as_array())
                .into_iter()
                .flatten()
                .chain(v.get("config"))
                .filter_map(|l| l.get("digest").and_then(|d| d.as_str()));
            let blobs = digests.map(|d| models.join("blobs").join(d.replace(':', "-"))).collect();
            out.push(OllamaModel { name, manifest: entry.path().to_path_buf(), blobs });
        }
    }
    out
}

/// Names of the models Ollama has loaded now (`ollama ps`, first column).
fn ollama_loaded(scan: &Scan<'_>) -> Vec<String> {
    if !scan.runner().has_program("ollama") {
        return Vec::new();
    }
    let Ok(out) = scan.runner().run(&OsCommand::new("ollama", &["ps"])) else { return Vec::new() };
    if !out.success() {
        return Vec::new();
    }
    out.stdout.lines().skip(1).filter_map(|l| l.split_whitespace().next()).map(str::to_string).collect()
}

fn ollama(scan: &Scan<'_>) -> Group {
    let mut g = group("ollama", "Ollama");
    let root = scan.layout().home_path(".ollama/models");
    let models = ollama_models(&root);
    let mut users: HashMap<&Path, Vec<&str>> = HashMap::new();
    for m in &models {
        for b in &m.blobs {
            users.entry(b.as_path()).or_default().push(&m.name);
        }
    }
    let loaded = ollama_loaded(scan);
    for m in &models {
        let mut own = 0;
        let mut shared = 0;
        let mut shared_with: Vec<&str> = Vec::new();
        let mut own_blobs = Vec::new();
        let mut used = fsinfo::lstat(&m.manifest).and_then(|s| s.mtime);
        for b in &m.blobs {
            let Some(st) = fsinfo::lstat(b) else { continue };
            let others: Vec<&str> =
                users.get(b.as_path()).into_iter().flatten().copied().filter(|n| *n != m.name).collect();
            if others.is_empty() {
                own += st.disk;
                if !own_blobs.contains(b) {
                    own_blobs.push(b.clone());
                }
            } else {
                shared += st.disk;
                for o in others {
                    if !shared_with.contains(&o) {
                        shared_with.push(o);
                    }
                }
            }
            used = used.max(st.last_used());
        }
        let manifest_size = fsinfo::lstat(&m.manifest).map_or(0, |s| s.disk);
        let mut f =
            row(&g, m.manifest.clone(), own + manifest_size, RiskLevel::Low, &m.name, used, scan.ctx.now);
        f.kind = FindingKind::File;
        f.extra_paths = own_blobs;
        if loaded.contains(&m.name) {
            f.action = Action::None { reason: Msg::new("models-loaded") };
        }
        if shared > 0 {
            f.note =
                Some(Msg::new("models-shared").bytes("size", shared).text("names", shared_with.join(", ")));
        }
        g.items.push(f);
    }
    g
}

// ───────────────────────────── the rest ─────────────────────────────

/// `models--meta-llama--Llama-3-8B` → `meta-llama/Llama-3-8B` and what kind of repo it is.
fn hf_repo(name: &str) -> Option<(&'static str, String)> {
    for (prefix, kind) in [("models--", "model"), ("datasets--", "dataset"), ("spaces--", "space")] {
        if let Some(rest) = name.strip_prefix(prefix) {
            return Some((kind, rest.replace("--", "/")));
        }
    }
    None
}

fn huggingface(scan: &Scan<'_>) -> Group {
    let l = scan.layout();
    let mut g = group("huggingface", "Hugging Face");
    let mut roots = vec![l.home_path(".cache/huggingface/hub"), l.xdg_cache.join("huggingface/hub")];
    if l.os == TargetOs::MacOs {
        roots.push(l.library("Caches/huggingface/hub"));
    }
    for root in roots {
        child_rows(
            scan,
            &mut g,
            &root,
            RiskLevel::Low,
            |p| is_dir(p) && hf_repo(&fsinfo::name_of(p)).is_some(),
            |p| {
                let name = fsinfo::name_of(p);
                match hf_repo(&name) {
                    Some(("model", repo)) => repo,
                    Some((kind, repo)) => format!("{repo} ({kind})"),
                    None => name,
                }
            },
        );
    }
    g
}

fn lmstudio(scan: &Scan<'_>) -> Group {
    let l = scan.layout();
    let mut g = group("lmstudio", "LM Studio");
    for root in [l.home_path(".lmstudio/models"), l.home_path(".cache/lm-studio/models")] {
        for publisher in fsinfo::children(&root).into_iter().filter(|p| is_dir(p)) {
            let who = fsinfo::name_of(&publisher);
            child_rows(scan, &mut g, &publisher, RiskLevel::Moderate, is_dir, |p| {
                format!("{who}/{}", fsinfo::name_of(p))
            });
        }
    }
    g
}

fn gpt4all(scan: &Scan<'_>) -> Group {
    let l = scan.layout();
    let mut g = group("gpt4all", "GPT4All");
    let root = match l.os {
        TargetOs::MacOs => l.library("Application Support/nomic.ai/GPT4All"),
        TargetOs::Windows => l.local_app_data.join("nomic.ai/GPT4All"),
        TargetOs::Linux => l.xdg_data.join("nomic.ai/GPT4All"),
    };
    child_rows(scan, &mut g, &root, RiskLevel::Moderate, model_file, fsinfo::name_of);
    g
}

fn jan(scan: &Scan<'_>) -> Group {
    let l = scan.layout();
    let mut g = group("jan", "Jan");
    let data = match l.os {
        TargetOs::MacOs => l.library("Application Support/Jan/data"),
        TargetOs::Windows => l.roaming_app_data.join("Jan/data"),
        TargetOs::Linux => l.xdg_config.join("Jan/data"),
    };
    for root in [l.home_path("jan/models"), data.join("models"), data.join("llamacpp/models")] {
        child_rows(scan, &mut g, &root, RiskLevel::Moderate, |p| is_dir(p) || model_file(p), fsinfo::name_of);
    }
    g
}

fn torch(scan: &Scan<'_>) -> Group {
    let l = scan.layout();
    let mut g = group("torch", "PyTorch");
    let mut roots = vec![l.home_path(".cache/torch")];
    if l.os == TargetOs::MacOs {
        roots.push(l.library("Caches/torch"));
    }
    for root in roots {
        child_rows(scan, &mut g, &root.join("hub/checkpoints"), RiskLevel::Low, model_file, fsinfo::name_of);
        child_rows(scan, &mut g, &root.join("sentence_transformers"), RiskLevel::Low, is_dir, |p| {
            fsinfo::name_of(p).replace('_', "/")
        });
    }
    g
}

fn whisper(scan: &Scan<'_>) -> Group {
    let mut g = group("whisper", "Whisper");
    let root = scan.layout().home_path(".cache/whisper");
    child_rows(scan, &mut g, &root, RiskLevel::Low, model_file, fsinfo::name_of);
    g
}

/// Model caches without a per-model layout worth reading: one row per folder.
const OTHER: &[(&str, &[&str])] = &[
    ("Keras", &[".keras/models", ".keras/datasets"]),
    ("TensorFlow Hub", &[".cache/tfhub_modules"]),
    ("fastai", &[".fastai"]),
    ("MLC LLM", &[".cache/mlc_llm", ".cache/mlc_chat"]),
    ("MLX", &[".cache/mlx_lm"]),
    ("llama.cpp", &[".cache/llama.cpp"]),
    ("Cortex", &[".cortex/models"]),
];

fn other(scan: &Scan<'_>) -> Group {
    let mut g = group("other", "Other model caches");
    g.title = Msg::new("models-other-title");
    for (tool, rels) in OTHER {
        for rel in *rels {
            if scan.cancelled() {
                return g;
            }
            let p = scan.layout().home_path(rel);
            if !is_dir(&p) {
                continue;
            }
            let u = fsinfo::usage(&p, scan.os(), scan.cancel);
            if u.bytes == 0 {
                continue;
            }
            let f = row(&g, p, u.bytes, RiskLevel::Moderate, tool, u.newest_used, scan.ctx.now);
            g.items.push(f);
        }
    }
    g
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    type Source = fn(&Scan<'_>) -> Group;
    let sources: [Source; 8] = [ollama, huggingface, lmstudio, gpt4all, jan, torch, whisper, other];
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    for source in sources {
        if scan.cancelled() {
            return;
        }
        let mut g = source(scan);
        // `~/.cache` and the XDG cache are often the same folder.
        g.items.retain(|f| seen.insert(f.path.clone()));
        if g.items.is_empty() {
            continue;
        }
        g.items.sort_by_key(|f| std::cmp::Reverse(f.size));
        emit(g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(s: &str) -> Vec<String> {
        s.split('/').map(str::to_string).collect()
    }

    #[test]
    fn ollama_names_read_like_ollama_list() {
        assert_eq!(ollama_name(&parts("registry.ollama.ai/library/llama3.1/8b")).unwrap(), "llama3.1:8b");
        assert_eq!(ollama_name(&parts("registry.ollama.ai/ana/tiny/latest")).unwrap(), "ana/tiny:latest");
        assert_eq!(ollama_name(&parts("hf.co/org/repo/Q4_K_M")).unwrap(), "hf.co/org/repo:Q4_K_M");
        assert!(ollama_name(&parts("x")).is_none());
    }

    #[test]
    fn hugging_face_repos_unmangle() {
        assert_eq!(
            hf_repo("models--meta-llama--Llama-3-8B"),
            Some(("model", "meta-llama/Llama-3-8B".into()))
        );
        assert_eq!(hf_repo("datasets--squad"), Some(("dataset", "squad".into())));
        assert_eq!(hf_repo(".locks"), None);
        assert!(replaces_target("ai-ollama-models") && replaces_target("aiml-hf-model-x"));
        assert!(!replaces_target("docker-system-prune"));
    }
}
