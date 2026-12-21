//! The developer catalogue (the existing scanner's targets) mapped onto the same model, one
//! group per category, behind the developer flag.
//!
//! Categories everyday sections already cover (browsers and chat apps, Trash, system caches,
//! big folders) are left out here so nothing is counted twice.

use super::model::{
    Action, FileType, Finding, FindingKind, Group, Icon, Msg, OsCommand, RiskLevel, Section, UsedSource,
};
use crate::models::{Category, CleanupMethod, ScanTarget};

/// Folders the developer catalogue lists, for `layout` (the catalogue names them under the real
/// home folder). Everyday groups that sweep a whole folder (macOS's user caches and logs) leave
/// these to the developer groups while developer mode is on, so nothing shows up twice.
pub fn claimed(layout: &super::layout::Layout) -> Vec<std::path::PathBuf> {
    let home = dirs::home_dir();
    crate::targets::all()
        .into_iter()
        .filter(|t| is_developer_category(t.category))
        .flat_map(|t| t.paths)
        .map(|p| match home.as_deref().and_then(|h| p.strip_prefix(h).ok()) {
            Some(rel) => layout.home.join(rel),
            None => p,
        })
        .collect()
}

/// Categories that belong to developer mode.
pub fn is_developer_category(c: Category) -> bool {
    matches!(
        c,
        Category::Rust
            | Category::NodeJs
            | Category::Python
            | Category::Go
            | Category::Java
            | Category::Flutter
            | Category::DotNet
            | Category::Ruby
            | Category::Cpp
            | Category::AiMl
            | Category::Container
            | Category::Mobile
            | Category::Editor
            | Category::ProjectBuild
            | Category::Toolchain
    )
}

/// Stable id fragment for a category.
fn category_id(c: Category) -> &'static str {
    match c {
        Category::Rust => "rust",
        Category::NodeJs => "node",
        Category::Python => "python",
        Category::Go => "go",
        Category::Java => "java",
        Category::Flutter => "flutter",
        Category::DotNet => "dotnet",
        Category::Ruby => "ruby",
        Category::Cpp => "cpp",
        Category::AiMl => "ai-ml",
        Category::Container => "containers",
        Category::Mobile => "mobile",
        Category::Editor => "editors",
        Category::Browser => "browsers",
        Category::SystemCache => "system-caches",
        Category::Trash => "trash",
        Category::ProjectBuild => "project-builds",
        Category::LargeFolder => "big-folders",
        Category::Toolchain => "toolchains",
        Category::Other => "other",
    }
}

/// Package caches by language: the language categories' targets, except
/// toolchains and per-project folders, which have goals of their own.
fn package_language(t: &ScanTarget) -> Option<(&'static str, &'static str)> {
    if super::toolchains::owns_target(&t.id) || super::builds::replaces_target(&t.id) {
        return None;
    }
    Some(match t.category {
        Category::NodeJs => ("javascript", "JavaScript"),
        Category::Rust => ("rust", "Rust"),
        Category::Python => ("python", "Python"),
        Category::Java => ("jvm", "Java / JVM"),
        Category::Go => ("go", "Go"),
        Category::Flutter => ("dart", "Dart / Flutter"),
        Category::DotNet => ("dotnet", ".NET"),
        Category::Ruby => ("ruby", "Ruby"),
        Category::Cpp => ("cpp", "C / C++"),
        _ => return None,
    })
}

/// One finding per scanned target: package caches grouped by language (the Packages section),
/// the rest by category (the Developer section). Toolchains are left to
/// [`super::toolchains`].
pub fn groups(targets: &[ScanTarget]) -> Vec<Group> {
    let mut out: Vec<Group> = Vec::new();
    for t in targets {
        if !is_developer_category(t.category) || t.size == 0 || super::toolchains::owns_target(&t.id) {
            continue;
        }
        let (id, section, title, why) = match package_language(t) {
            Some((lang, name)) => (
                format!("packages.{lang}"),
                Section::Packages,
                // Language names are product names: not translated.
                Msg::new("packages-group-title").text("language", name),
                Msg::new("packages-why"),
            ),
            None => (
                format!("dev.{}", category_id(t.category)),
                Section::Developer,
                Msg::new("dev-group-title").text("category", t.category.label()),
                Msg::new("dev-group-why"),
            ),
        };
        let idx = out.iter().position(|g| g.id == id).unwrap_or_else(|| {
            let icon = if section == Section::Packages { Icon::Package } else { Icon::Code };
            out.push(Group::new(&id, section, icon, title, why));
            out.len() - 1
        });
        out[idx].items.push(finding(t, &id));
    }
    out
}

/// A catalogue target as a finding in group `id`.
pub fn finding(t: &ScanTarget, id: &str) -> Finding {
    {
        let action = match &t.cleanup {
            _ if t.risk == RiskLevel::Danger => Action::None { reason: Msg::new("dev-danger-info-only") },
            CleanupMethod::Delete => Action::quarantine(),
            CleanupMethod::EmptyDir => Action::quarantine_contents(),
            CleanupMethod::Command { program, args, cwd } => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let mut command = OsCommand::new(program, &args);
                command.cwd.clone_from(cwd);
                Action::OsCommand { command }
            }
        };
        let kind = match t.cleanup {
            CleanupMethod::EmptyDir => FindingKind::FolderContents,
            CleanupMethod::Command { .. } => FindingKind::SystemCleanup,
            CleanupMethod::Delete => FindingKind::Folder,
        };
        let path = t.paths.first().cloned().unwrap_or_default();
        let mut f = Finding::new(id, path, t.size, kind, FileType::Folder, t.risk, action)
            .discriminated(id, &t.id)
            .label(Msg::new("dev-target").text("name", t.name.clone()))
            .note(Msg::new("dev-target-description").text("text", t.description.clone()))
            .used(
                (t.last_used > 0).then(|| i64::try_from(t.last_used).unwrap_or(i64::MAX)),
                UsedSource::Changed,
            )
            .personal(false)
            .recommended(t.risk == RiskLevel::Safe);
        f.extra_paths = t.paths.iter().skip(1).cloned().collect();
        f
    }
}
