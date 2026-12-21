//! Where things live on a given system.
//!
//! Detectors take every path from a [`Layout`], never from `dirs::home_dir()` or a hard-coded
//! `/var/...`. The real one comes from [`Layout::detect`]; tests build one with [`Layout::fake`]
//! under a temporary directory, for any of the three OSes on any host.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The OS whose conventions a layout follows (not necessarily the host's).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
pub enum TargetOs {
    Windows,
    #[serde(rename = "macos")]
    #[cfg_attr(feature = "clap", value(name = "macos"))]
    MacOs,
    Linux,
}

impl TargetOs {
    /// The host OS (Linux for the other Unixes).
    pub fn current() -> Self {
        if cfg!(windows) {
            TargetOs::Windows
        } else if cfg!(target_os = "macos") {
            TargetOs::MacOs
        } else {
            TargetOs::Linux
        }
    }
}

/// Paths a scan needs, for one user on one system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    pub os: TargetOs,
    pub home: PathBuf,
    /// `/` on Unix, the system drive (`C:\`) on Windows. Fake layouts put it in a temp dir.
    pub sys_root: PathBuf,
    /// Mounted drives / drive roots (for per-drive Trash and Windows.old).
    pub drives: Vec<PathBuf>,
    /// Numeric user id (Unix), for per-drive Trash folders.
    pub uid: Option<u32>,
    pub downloads: PathBuf,
    pub documents: PathBuf,
    pub pictures: PathBuf,
    pub videos: PathBuf,
    pub music: PathBuf,
    pub desktop: PathBuf,
    /// Windows `%LOCALAPPDATA%`; on other systems unused.
    pub local_app_data: PathBuf,
    /// Windows `%APPDATA%`.
    pub roaming_app_data: PathBuf,
    /// Windows `%ProgramData%`.
    pub program_data: PathBuf,
    /// Windows `%windir%`.
    pub windir: PathBuf,
    /// Windows `%TEMP%`.
    pub temp: PathBuf,
    /// Windows Program Files folders.
    pub program_files: Vec<PathBuf>,
    /// Linux `$XDG_CONFIG_HOME`.
    pub xdg_config: PathBuf,
    /// Linux `$XDG_DATA_HOME`.
    pub xdg_data: PathBuf,
    /// Linux `$XDG_CACHE_HOME`.
    pub xdg_cache: PathBuf,
    /// Folders on the search path (to tell command-line tools from app leftovers).
    pub path_dirs: Vec<PathBuf>,
    /// Cloud folders named by the environment (`%OneDrive%` and friends).
    pub cloud_env: Vec<PathBuf>,
}

impl Layout {
    /// A system path under [`sys_root`](Self::sys_root): `sys("var/cache/apt")`.
    pub fn sys(&self, rel: &str) -> PathBuf {
        join_rel(&self.sys_root, rel)
    }

    /// A path under the home folder.
    pub fn home_path(&self, rel: &str) -> PathBuf {
        join_rel(&self.home, rel)
    }

    /// macOS `~/Library/<rel>`.
    pub fn library(&self, rel: &str) -> PathBuf {
        join_rel(&self.home.join("Library"), rel)
    }

    /// A layout for `os` inside `root`, as a fixture: user `alice`, the usual folder names.
    pub fn fake(os: TargetOs, root: &Path) -> Self {
        let (sys_root, home) = match os {
            TargetOs::Windows => {
                let c = root.join("C");
                let home = c.join("Users").join("alice");
                (c, home)
            }
            TargetOs::MacOs => (root.to_path_buf(), root.join("Users").join("alice")),
            TargetOs::Linux => (root.to_path_buf(), root.join("home").join("alice")),
        };
        let local = home.join("AppData").join("Local");
        let roaming = home.join("AppData").join("Roaming");
        let mut path_dirs =
            vec![sys_root.join("usr/bin"), sys_root.join("usr/local/bin"), home.join(".local/bin")];
        if os == TargetOs::Windows {
            path_dirs = vec![sys_root.join("Windows").join("System32")];
        }
        Self {
            os,
            downloads: home.join("Downloads"),
            documents: home.join("Documents"),
            pictures: home.join("Pictures"),
            videos: home.join(if os == TargetOs::MacOs { "Movies" } else { "Videos" }),
            music: home.join("Music"),
            desktop: home.join("Desktop"),
            temp: local.join("Temp"),
            local_app_data: local,
            roaming_app_data: roaming,
            program_data: sys_root.join("ProgramData"),
            windir: sys_root.join("Windows"),
            program_files: vec![sys_root.join("Program Files"), sys_root.join("Program Files (x86)")],
            xdg_config: home.join(".config"),
            xdg_data: home.join(".local").join("share"),
            xdg_cache: home.join(".cache"),
            path_dirs,
            cloud_env: Vec::new(),
            drives: vec![sys_root.clone()],
            uid: Some(1000),
            home,
            sys_root,
        }
    }

    /// The layout of the machine this runs on. `drives` are the mount points to consider.
    pub fn detect(drives: Vec<PathBuf>) -> Self {
        let os = TargetOs::current();
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let env_path = |k: &str| std::env::var_os(k).map(PathBuf::from);
        let sys_root = if os == TargetOs::Windows {
            env_path("SystemDrive")
                .map_or_else(|| PathBuf::from("C:\\"), |d| PathBuf::from(format!("{}\\", d.display())))
        } else {
            PathBuf::from("/")
        };
        let local = env_path("LOCALAPPDATA").unwrap_or_else(|| home.join("AppData").join("Local"));
        let roaming = env_path("APPDATA").unwrap_or_else(|| home.join("AppData").join("Roaming"));
        let mut program_files = Vec::new();
        for k in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(p) = env_path(k)
                && !program_files.contains(&p)
            {
                program_files.push(p);
            }
        }
        let mut cloud_env = Vec::new();
        for k in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
            if let Some(p) = env_path(k)
                && !cloud_env.contains(&p)
            {
                cloud_env.push(p);
            }
        }
        let path_dirs = std::env::var_os("PATH").map_or_default(|p| std::env::split_paths(&p).collect());
        let mut drives = drives;
        if drives.is_empty() {
            drives.push(sys_root.clone());
        }
        Self {
            os,
            downloads: dirs::download_dir().unwrap_or_else(|| home.join("Downloads")),
            documents: dirs::document_dir().unwrap_or_else(|| home.join("Documents")),
            pictures: dirs::picture_dir().unwrap_or_else(|| home.join("Pictures")),
            videos: dirs::video_dir().unwrap_or_else(|| home.join("Videos")),
            music: dirs::audio_dir().unwrap_or_else(|| home.join("Music")),
            desktop: dirs::desktop_dir().unwrap_or_else(|| home.join("Desktop")),
            temp: if os == TargetOs::Windows {
                env_path("TEMP").unwrap_or_else(|| local.join("Temp"))
            } else {
                std::env::temp_dir()
            },
            local_app_data: local,
            roaming_app_data: roaming,
            program_data: env_path("ProgramData").unwrap_or_else(|| sys_root.join("ProgramData")),
            windir: env_path("windir")
                .or_else(|| env_path("SystemRoot"))
                .unwrap_or_else(|| sys_root.join("Windows")),
            program_files,
            xdg_config: env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")),
            xdg_data: env_path("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local").join("share")),
            xdg_cache: env_path("XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache")),
            path_dirs,
            cloud_env,
            drives,
            uid: current_uid(),
            home,
            sys_root,
        }
    }

    /// Folders where people keep their own files (for the duplicate keep-rules).
    pub fn personal_folders(&self) -> [&Path; 4] {
        [&self.pictures, &self.documents, &self.videos, &self.music]
    }

    /// Paths that must never be removed as a whole.
    pub fn is_protected(&self, path: &Path) -> bool {
        let fixed = [
            &self.home,
            &self.sys_root,
            &self.downloads,
            &self.documents,
            &self.pictures,
            &self.videos,
            &self.music,
            &self.desktop,
            &self.local_app_data,
            &self.roaming_app_data,
            &self.program_data,
            &self.windir,
            &self.xdg_config,
            &self.xdg_data,
            &self.xdg_cache,
        ];
        if fixed.iter().any(|p| *p == path) || self.drives.iter().any(|d| d == path) {
            return true;
        }
        // The filesystem root and its direct children (`/usr`, `C:\Windows`…).
        path.parent().is_none_or(|p| p.parent().is_none())
    }
}

fn join_rel(base: &Path, rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for part in rel.split(['/', '\\']).filter(|p| !p.is_empty()) {
        out.push(part);
    }
    out
}

#[cfg(unix)]
#[expect(clippy::unnecessary_wraps, reason = "`None` on systems without numeric user ids")]
fn current_uid() -> Option<u32> {
    Some(rustix::process::getuid().as_raw())
}

#[cfg(not(unix))]
fn current_uid() -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_layouts_follow_each_os() {
        let root = Path::new("/fx");
        let w = Layout::fake(TargetOs::Windows, root);
        assert_eq!(w.home, Path::new("/fx/C/Users/alice"));
        assert_eq!(w.local_app_data, Path::new("/fx/C/Users/alice/AppData/Local"));
        assert_eq!(w.sys("Windows\\Temp"), Path::new("/fx/C/Windows/Temp"));
        let m = Layout::fake(TargetOs::MacOs, root);
        assert_eq!(m.library("Caches"), Path::new("/fx/Users/alice/Library/Caches"));
        let l = Layout::fake(TargetOs::Linux, root);
        assert_eq!(l.sys("var/cache/apt/archives"), Path::new("/fx/var/cache/apt/archives"));
        assert!(l.is_protected(&l.home));
        assert!(l.is_protected(Path::new("/usr")));
        assert!(!l.is_protected(&l.home.join("Downloads/x.iso")));
    }
}
