//! Cloud sync folders: `OneDrive`, iCloud Drive, Dropbox and Google Drive.
//!
//! - Roots are found from the usual folder names, the environment (`%OneDrive%`) and
//!   Dropbox's `info.json`.
//! - Online-only placeholders count as 0 bytes ([`fsinfo::is_placeholder`]) and are never read
//!   (reading one would download it).
//! - Synced files are never offered for removal as junk: removing one here deletes it in the
//!   cloud too. Big synced files are offered "Keep online only" instead, where the OS allows it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{
    fsinfo,
    layout::{Layout, TargetOs},
    model::{CloudProvider, CloudState, OsCommand},
};

/// A detected sync folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudRoot {
    pub provider: CloudProvider,
    pub path: PathBuf,
}

/// Local and online-only totals of one root, for the summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudUsage {
    pub provider: Option<CloudProvider>,
    pub path: PathBuf,
    /// Bytes stored on this computer.
    pub local_bytes: u64,
    /// Files that are online-only placeholders (0 bytes here).
    pub online_only_files: u64,
    /// Their logical size (what they would take if downloaded).
    pub online_only_logical_bytes: u64,
}

/// Sync folders that exist in `layout`.
pub fn detect_roots(layout: &Layout) -> Vec<CloudRoot> {
    let mut found: Vec<CloudRoot> = Vec::new();
    let mut add = |provider: CloudProvider, path: PathBuf| {
        if path.is_dir() && !found.iter().any(|r| r.path == path) {
            found.push(CloudRoot { provider, path });
        }
    };
    for p in &layout.cloud_env {
        add(CloudProvider::OneDrive, p.clone());
    }
    // Folders directly in the home folder: "OneDrive", "OneDrive - Contoso", "Dropbox",
    // "Dropbox (Team)", "Google Drive", "iCloudDrive" (Windows).
    for child in fsinfo::children(&layout.home) {
        let Some(name) = child.file_name().map(|n| n.to_string_lossy().to_string()) else { continue };
        if let Some(provider) = provider_for_name(&name) {
            add(provider, child);
        }
    }
    if layout.os == TargetOs::MacOs {
        // File Provider roots: ~/Library/CloudStorage/OneDrive-Personal, Dropbox, GoogleDrive-…
        for child in fsinfo::children(&layout.library("CloudStorage")) {
            let Some(name) = child.file_name().map(|n| n.to_string_lossy().to_string()) else { continue };
            if let Some(provider) = provider_for_name(&name) {
                add(provider, child);
            }
        }
        add(CloudProvider::ICloudDrive, layout.library("Mobile Documents/com~apple~CloudDocs"));
    }
    for path in dropbox_info_paths(layout) {
        add(CloudProvider::Dropbox, path);
    }
    if layout.os == TargetOs::Windows {
        // Google Drive for desktop mounts a virtual drive with a "My Drive" folder.
        for drive in &layout.drives {
            add(CloudProvider::GoogleDrive, drive.join("My Drive"));
        }
    }
    found
}

fn provider_for_name(name: &str) -> Option<CloudProvider> {
    let lower = name.to_lowercase();
    if lower == "onedrive" || lower.starts_with("onedrive -") || lower.starts_with("onedrive-") {
        Some(CloudProvider::OneDrive)
    } else if lower == "dropbox" || lower.starts_with("dropbox (") || lower.starts_with("dropbox-") {
        Some(CloudProvider::Dropbox)
    } else if lower == "google drive" || lower == "googledrive" || lower.starts_with("googledrive-") {
        Some(CloudProvider::GoogleDrive)
    } else if lower == "iclouddrive" || lower == "icloud drive" || lower.starts_with("icloud drive") {
        Some(CloudProvider::ICloudDrive)
    } else {
        None
    }
}

/// Dropbox records its folders in `info.json` (`{"personal": {"path": "…"}, "business": …}`).
fn dropbox_info_paths(layout: &Layout) -> Vec<PathBuf> {
    let candidates = [
        layout.home.join(".dropbox").join("info.json"),
        layout.local_app_data.join("Dropbox").join("info.json"),
        layout.roaming_app_data.join("Dropbox").join("info.json"),
    ];
    let mut out = Vec::new();
    for c in candidates {
        let Ok(text) = std::fs::read_to_string(&c) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let Some(obj) = v.as_object() else { continue };
        for account in obj.values() {
            if let Some(p) = account.get("path").and_then(serde_json::Value::as_str) {
                out.push(PathBuf::from(p));
            }
        }
    }
    out
}

/// The root containing `path`, if any (the deepest one).
pub fn root_for<'a>(path: &Path, roots: &'a [CloudRoot]) -> Option<&'a CloudRoot> {
    roots.iter().filter(|r| path.starts_with(&r.path)).max_by_key(|r| r.path.as_os_str().len())
}

/// The cloud state of a file at `path` with `stat`, if it is in a sync folder.
pub fn state_for(
    path: &Path,
    stat: &fsinfo::FileStat,
    os: TargetOs,
    roots: &[CloudRoot],
) -> Option<CloudState> {
    let root = root_for(path, roots)?;
    Some(CloudState {
        provider: root.provider,
        root: root.path.clone(),
        online_only: stat.is_placeholder(os, true),
    })
}

/// The OS command that frees the local copy of a synced file, where there is one.
///
/// - Windows (`OneDrive`, and Dropbox on the Cloud Files API): `attrib +U -P <file>` asks the
///   sync engine to dehydrate it.
/// - macOS iCloud Drive: `brctl evict <file>`.
/// - Others: none; the UI points to the provider's app.
pub fn evict_command(os: TargetOs, provider: CloudProvider, path: &Path) -> Option<OsCommand> {
    let p = path.to_string_lossy().into_owned();
    match (os, provider) {
        (TargetOs::Windows, CloudProvider::OneDrive | CloudProvider::Dropbox) => {
            Some(OsCommand::new("attrib", &["+U", "-P", &p]).reversible())
        }
        (TargetOs::MacOs, CloudProvider::ICloudDrive) => {
            Some(OsCommand::new("brctl", &["evict", &p]).reversible())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_map_to_providers() {
        assert_eq!(provider_for_name("OneDrive - Contoso"), Some(CloudProvider::OneDrive));
        assert_eq!(provider_for_name("OneDrive-Personal"), Some(CloudProvider::OneDrive));
        assert_eq!(provider_for_name("Dropbox (Personal)"), Some(CloudProvider::Dropbox));
        assert_eq!(provider_for_name("GoogleDrive-alice@example.com"), Some(CloudProvider::GoogleDrive));
        assert_eq!(provider_for_name("iCloudDrive"), Some(CloudProvider::ICloudDrive));
        assert_eq!(provider_for_name("Documents"), None);
    }

    #[test]
    fn evict_commands_per_os() {
        let p = Path::new("/c/OneDrive/big.mov");
        let w = evict_command(TargetOs::Windows, CloudProvider::OneDrive, p).unwrap();
        assert_eq!(w.program, "attrib");
        assert_eq!(w.args[..2], ["+U".to_string(), "-P".to_string()]);
        let m = evict_command(TargetOs::MacOs, CloudProvider::ICloudDrive, p).unwrap();
        assert_eq!(m.program, "brctl");
        assert!(evict_command(TargetOs::Linux, CloudProvider::Dropbox, p).is_none());
        assert!(evict_command(TargetOs::MacOs, CloudProvider::GoogleDrive, p).is_none());
    }
}
