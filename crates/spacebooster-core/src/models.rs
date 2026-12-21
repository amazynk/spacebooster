//! Core data types shared between scanner, reporter, cleaner, and the egui frontend.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// How bad would it be if we wrongly deleted this target?
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RiskLevel {
    /// Pure regenerable cache. Deleting always safe.
    Safe,
    /// Regenerable build artefacts; costs CPU/time only.
    Low,
    /// Costs network + CPU + time; possibly project-local state.
    Moderate,
    /// Adjacent to user state; needs care.
    High,
    /// Could destroy data the user actually wants. Refuse without --force.
    Danger,
}

impl RiskLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            RiskLevel::Safe => "safe",
            RiskLevel::Low => "low",
            RiskLevel::Moderate => "moderate",
            RiskLevel::High => "high",
            RiskLevel::Danger => "danger",
        }
    }
}

/// Bucket used in reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Category {
    Rust,
    NodeJs,
    Python,
    Go,
    Java,
    Flutter,
    DotNet,
    Ruby,
    Cpp,
    AiMl,
    Container,
    Mobile,
    Editor,
    Browser,
    SystemCache,
    Trash,
    ProjectBuild,
    LargeFolder,
    Toolchain,
    Other,
}

impl Category {
    pub fn label(&self) -> &'static str {
        match self {
            Category::Rust => "Rust",
            Category::NodeJs => "Node.js / JS",
            Category::Python => "Python",
            Category::Go => "Go",
            Category::Java => "Java / JVM",
            Category::Flutter => "Flutter / Dart",
            Category::DotNet => ".NET",
            Category::Ruby => "Ruby",
            Category::Cpp => "C / C++",
            Category::AiMl => "AI / ML models",
            Category::Container => "Containers",
            Category::Mobile => "Mobile (iOS/Android)",
            Category::Editor => "Editors / IDEs",
            Category::Browser => "Browsers",
            Category::SystemCache => "System caches",
            Category::Trash => "Trash / Temp",
            Category::ProjectBuild => "Project build artefacts",
            Category::LargeFolder => "Big folders",
            Category::Toolchain => "Toolchains",
            Category::Other => "Other",
        }
    }
}

/// Strategy for reclaiming the space.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CleanupMethod {
    /// Delete files / directories listed under `paths`.
    Delete,
    /// Delete the contents but keep the parent directory (e.g. a cache dir).
    EmptyDir,
    /// Run an external tool (cargo clean, flutter clean, docker prune…) from `cwd`.
    Command {
        program: String,
        args: Vec<String>,
        /// Absolute path the command should run in. `None` means current dir.
        cwd: Option<PathBuf>,
    },
}

/// A candidate for reclamation. Built first as a *candidate* (size 0, count 0),
/// then filled in by the scanner.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanTarget {
    pub id: String,
    pub name: String,
    pub category: Category,
    pub description: String,
    pub risk: RiskLevel,
    pub cleanup: CleanupMethod,
    pub paths: Vec<PathBuf>,
    /// Filled in by the scanner — disk bytes used.
    pub size: u64,
    /// Filled in by the scanner — number of files touched.
    pub file_count: u64,
    /// Filled in by the scanner — most recent access/mtime (epoch seconds, 0 = unknown).
    pub last_used: u64,
}

impl ScanTarget {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        category: Category,
        risk: RiskLevel,
        description: impl Into<String>,
        cleanup: CleanupMethod,
        paths: Vec<PathBuf>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            category,
            description: description.into(),
            risk,
            cleanup,
            paths,
            size: 0,
            file_count: 0,
            last_used: 0,
        }
    }
}

/// Final report — what the scan found.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanReport {
    pub started_at: i64,
    /// Wall-clock duration of the full scan (catalogue + big-folders),
    /// in milliseconds. `serde(default)` so older JSON reports without
    /// this field still deserialise.
    #[serde(default)]
    pub elapsed_ms: u64,
    pub root: PathBuf,
    pub ssd_detected: bool,
    pub parallel: bool,
    pub targets: Vec<ScanTarget>,
    pub big_folders: Vec<BigFolder>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BigFolder {
    pub path: PathBuf,
    pub size: u64,
    /// Optional cheeky annotation classifying what the folder appears to be.
    /// We never act on this — purely informational, and politely declines to
    /// touch certain kinds of personal archives.
    #[serde(default)]
    pub note: Option<String>,
}

/// Short, stable id for a path: a 64-bit FNV-1a-style hash of its (lossy UTF-8) bytes, in
/// hex. Used in target ids (`proj-node-node_modules-<hash>`), so it must never change — including
/// the offset basis, which is `1469598103934665603` (FNV's `14695981039346656037` missing its last
/// digit), not the standard one.
pub fn path_hash(p: &std::path::Path) -> String {
    let mut h: u64 = 1_469_598_103_934_665_603;
    for b in p.to_string_lossy().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(1_099_511_628_211);
    }
    format!("{h:x}")
}

#[cfg(test)]
mod path_hash_tests {
    /// Target ids embed this hash and are stored in the history and quarantine databases.
    #[test]
    fn path_hash_is_stable() {
        assert_eq!(super::path_hash(std::path::Path::new("/home/u/proj")), "6a8f4fc4e1b8af4f");
    }
}
