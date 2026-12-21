//! The stable result model shared by the command line (`spacebooster find --json`) and the
//! Slint app: [`Group`]s of [`Finding`]s.
//!
//! Stability rules:
//! - Field names and enum spellings (snake case) are part of the JSON contract. Add fields with
//!   `#[serde(default)]`; never rename or repurpose one. Bump [`MODEL_VERSION`] on a breaking
//!   change.
//! - All text is a [`Msg`] (message id plus arguments), never English baked in.
//! - Sizes are real disk usage in bytes: hard links counted once, cloud placeholders as 0.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use super::msg::{Arg, Msg};
pub use crate::models::RiskLevel;

/// Version of the JSON model. Bumped on breaking changes only.
pub const MODEL_VERSION: u32 = 1;

/// Where a group belongs on the results screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
pub enum Section {
    /// Browser, messaging and game launcher caches.
    Caches,
    /// Temp files, logs, crash dumps, package caches, OS updates.
    System,
    Downloads,
    Trash,
    /// Apps you don't use and leftovers of removed apps.
    Apps,
    /// Large and old files.
    Large,
    Duplicates,
    /// "Keep online only" for synced files.
    Cloud,
    /// The developer catalogue (behind the developer flag).
    Developer,
    /// Simulators, emulators and what they leave behind (behind the developer flag).
    Simulators,
    /// Screenshots and screen recordings.
    Screenshots,
    /// iPhone and iPad backups.
    Backups,
    /// Build outputs and installed dependencies, per project (behind the developer flag).
    Builds,
    /// Installed games, by last played.
    Games,
    /// AI models, one row per model.
    Models,
    /// Container images, containers, volumes and build cache.
    Containers,
    /// Virtual machines.
    Vms,
    /// Video apps' generated files, caches and old recordings.
    Video,
    /// Photo apps' previews and caches, RAW+JPEG pairs.
    Photos,
    /// Music apps' sound libraries, caches and project backups.
    Music,
    /// Package managers' caches, by language (behind the developer flag).
    Packages,
    /// Toolchain and SDK versions, Xcode `DerivedData` and Archives (behind the developer flag).
    Toolchains,
}

impl Section {
    pub const ALL: [Section; 22] = [
        Section::Caches,
        Section::System,
        Section::Downloads,
        Section::Trash,
        Section::Apps,
        Section::Large,
        Section::Duplicates,
        Section::Cloud,
        Section::Developer,
        Section::Simulators,
        Section::Screenshots,
        Section::Backups,
        Section::Builds,
        Section::Games,
        Section::Models,
        Section::Containers,
        Section::Vms,
        Section::Video,
        Section::Photos,
        Section::Music,
        Section::Packages,
        Section::Toolchains,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Section::Caches => "caches",
            Section::System => "system",
            Section::Downloads => "downloads",
            Section::Trash => "trash",
            Section::Apps => "apps",
            Section::Large => "large",
            Section::Duplicates => "duplicates",
            Section::Cloud => "cloud",
            Section::Developer => "developer",
            Section::Simulators => "simulators",
            Section::Screenshots => "screenshots",
            Section::Backups => "backups",
            Section::Builds => "builds",
            Section::Games => "games",
            Section::Models => "models",
            Section::Containers => "containers",
            Section::Vms => "vms",
            Section::Video => "video",
            Section::Photos => "photos",
            Section::Music => "music",
            Section::Packages => "packages",
            Section::Toolchains => "toolchains",
        }
    }
}

/// Icon key for a group. The UI maps each to an image; the names are part of the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Icon {
    Installer,
    DiskImage,
    Archive,
    PartialDownload,
    Clock,
    Trash,
    Browser,
    Chat,
    Game,
    Temp,
    Update,
    CrashReport,
    Thumbnail,
    Logs,
    Phone,
    Mail,
    Package,
    Journal,
    Video,
    Audio,
    Picture,
    Document,
    VirtualMachine,
    File,
    Duplicate,
    App,
    Leftover,
    Cloud,
    Code,
}

/// A titled set of findings, e.g. "Installers you already used".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    /// Stable id, e.g. `downloads.installers`, `system.win.temp`, `dev.rust`.
    pub id: String,
    pub section: Section,
    pub icon: Icon,
    pub title: Msg,
    /// Why it is safe, or why it needs care.
    pub why: Msg,
    /// The highest risk among the items.
    pub risk: RiskLevel,
    /// Part of the developer catalogue; hidden unless developer mode is on.
    #[serde(default)]
    pub developer: bool,
    /// Bytes the items' actions would free (kept copies and info-only items excluded).
    pub reclaimable_bytes: u64,
    /// Bytes of the items ticked by default.
    pub recommended_bytes: u64,
    /// An extra line for the whole group (e.g. "needs administrator rights").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<Msg>,
    pub items: Vec<Finding>,
}

impl Group {
    /// An empty group; totals and risk are filled in when it is finished.
    pub fn new(id: &str, section: Section, icon: Icon, title: Msg, why: Msg) -> Self {
        Self {
            id: id.to_string(),
            section,
            icon,
            title,
            why,
            risk: RiskLevel::Safe,
            developer: matches!(section, Section::Developer | Section::Packages | Section::Toolchains),
            reclaimable_bytes: 0,
            recommended_bytes: 0,
            notice: None,
            items: Vec::new(),
        }
    }

    #[must_use]
    pub fn notice(mut self, notice: Msg) -> Self {
        self.notice = Some(notice);
        self
    }
}

/// What a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    File,
    Folder,
    /// The contents of a folder; the folder itself stays.
    FolderContents,
    /// An installed app.
    App,
    /// Data left behind by an app that is no longer installed.
    AppLeftover,
    /// A Trash / Recycle Bin on one drive.
    TrashBin,
    /// A cleanup only the OS can do (package caches, journal, Windows Update…).
    SystemCleanup,
    /// A device backup.
    Backup,
}

/// What kind of file it is, for previews and for grouping large files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileType {
    Video,
    Audio,
    Picture,
    Document,
    Archive,
    DiskImage,
    Installer,
    VirtualMachine,
    Folder,
    App,
    Other,
}

impl FileType {
    /// Documents, photos, videos and music: never ticked for the user.
    pub fn is_personal(self) -> bool {
        matches!(self, FileType::Video | FileType::Audio | FileType::Picture | FileType::Document)
    }
}

/// How the UI can preview the item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewKind {
    None,
    Image,
    Video,
    Audio,
    Document,
    /// List the folder's contents.
    Folder,
    /// Show the app's icon and name.
    App,
}

/// A cloud storage provider whose sync folder was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudProvider {
    OneDrive,
    ICloudDrive,
    Dropbox,
    GoogleDrive,
}

impl CloudProvider {
    pub fn msg(self) -> Msg {
        Msg::new(match self {
            CloudProvider::OneDrive => "cloud-provider-onedrive",
            CloudProvider::ICloudDrive => "cloud-provider-icloud-drive",
            CloudProvider::Dropbox => "cloud-provider-dropbox",
            CloudProvider::GoogleDrive => "cloud-provider-google-drive",
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            CloudProvider::OneDrive => "OneDrive",
            CloudProvider::ICloudDrive => "iCloud Drive",
            CloudProvider::Dropbox => "Dropbox",
            CloudProvider::GoogleDrive => "Google Drive",
        }
    }
}

/// A finding inside a cloud sync folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudState {
    pub provider: CloudProvider,
    pub root: PathBuf,
    /// An online-only placeholder: no local data, counted as 0 bytes.
    pub online_only: bool,
}

/// A command the OS runs on the user's behalf (through the engine's [`Runner`](super::runner::Runner)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsCommand {
    pub program: String,
    pub args: Vec<String>,
    /// Needs administrator / root rights.
    pub needs_elevation: bool,
    /// Whether what it removes can be brought back. `false` needs explicit confirmation.
    pub reversible: bool,
    /// Folder to run it in (`cargo clean` in a project).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
}

impl OsCommand {
    pub fn new(program: &str, args: &[&str]) -> Self {
        Self {
            program: program.to_string(),
            args: args.iter().map(|a| (*a).to_string()).collect(),
            needs_elevation: false,
            reversible: false,
            cwd: None,
        }
    }

    #[must_use]
    pub fn elevated(mut self) -> Self {
        self.needs_elevation = true;
        self
    }

    #[must_use]
    pub fn reversible(mut self) -> Self {
        self.reversible = true;
        self
    }

    /// The command line, for display.
    pub fn display(&self) -> String {
        let mut s = self.program.clone();
        for a in &self.args {
            s.push(' ');
            if a.contains(' ') {
                s.push('"');
                s.push_str(a);
                s.push('"');
            } else {
                s.push_str(a);
            }
        }
        s
    }
}

/// What "clean" does with a finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// Move into Spacebooster's quarantine (undo for 30 days by default). With `contents_only`,
    /// the folder stays and its children move; `min_age_days` limits that to children not
    /// changed for that long.
    Quarantine {
        #[serde(default)]
        contents_only: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_age_days: Option<u32>,
    },
    /// Move to the system Trash / Recycle Bin.
    Trash,
    /// Empty a Trash / Recycle Bin through the OS. Cannot be undone.
    EmptyTrash { bin: PathBuf, drive: PathBuf },
    /// Run an OS command (package manager, DISM, journalctl…).
    OsCommand { command: OsCommand },
    /// Free the local copy of a synced file; it stays in the cloud.
    MakeOnlineOnly { provider: CloudProvider, command: OsCommand },
    /// Open the OS uninstaller or Settings page for an app.
    OpenUninstaller { command: OsCommand },
    /// Kept on purpose (the kept copy of a duplicate set).
    Keep,
    /// Listed for information only.
    None { reason: Msg },
}

impl Action {
    /// Moved to quarantine or Trash: the user can bring it back.
    pub fn is_undoable(&self) -> bool {
        match self {
            Action::Quarantine { .. } | Action::Trash | Action::MakeOnlineOnly { .. } => true,
            Action::OsCommand { command } => command.reversible,
            Action::EmptyTrash { .. }
            | Action::OpenUninstaller { .. }
            | Action::Keep
            | Action::None { .. } => false,
        }
    }

    /// Frees space when carried out (or, for an uninstaller, when the user finishes it).
    pub fn frees_space(&self) -> bool {
        !matches!(self, Action::Keep | Action::None { .. })
    }

    /// Cannot be undone, so the user must confirm it explicitly (`--confirm-irreversible`).
    pub fn needs_confirmation(&self) -> bool {
        match self {
            Action::EmptyTrash { .. } => true,
            Action::OsCommand { command } => !command.reversible,
            _ => false,
        }
    }

    /// Needs administrator / root rights.
    pub fn needs_elevation(&self) -> bool {
        match self {
            Action::OsCommand { command }
            | Action::MakeOnlineOnly { command, .. }
            | Action::OpenUninstaller { command } => command.needs_elevation,
            _ => false,
        }
    }

    /// Removes the file or folder at the finding's path (as opposed to running a command).
    pub fn removes_path(&self) -> bool {
        matches!(self, Action::Quarantine { .. } | Action::Trash)
    }

    pub fn quarantine() -> Self {
        Action::Quarantine { contents_only: false, min_age_days: None }
    }

    pub fn quarantine_contents() -> Self {
        Action::Quarantine { contents_only: true, min_age_days: None }
    }
}

/// Membership of a duplicate set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DuplicateInfo {
    /// Set number within the duplicates group.
    pub set: u32,
    /// Copies in the set.
    pub copies: u32,
    /// The copy the keep-rules chose to keep.
    pub keep: bool,
    /// BLAKE3 of the content, hex.
    pub hash: String,
}

/// Where a finding's `last_used` date comes from, so the row says it honestly ("last opened",
/// "last changed") and the goal filter never guesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsedSource {
    /// Last opened, or last changed when the system doesn't record opening.
    Opened,
    /// Last changed (build outputs, caches).
    Changed,
    /// Last launched (apps).
    Launched,
    /// Last used, as the tool that made it records it (simulators, runtimes, emulators).
    Used,
    /// When a backup was made.
    BackedUp,
    /// The project's last git activity (checkout, commit, staging).
    Git,
    /// When a game was last played, as its launcher records it.
    Played,
}

impl UsedSource {
    /// "Last opened {date}", "Last changed {date}", "Last launched {date}".
    pub fn msg(self, epoch_secs: i64) -> Msg {
        let id = match self {
            UsedSource::Opened => "used-opened",
            UsedSource::Changed => "used-changed",
            UsedSource::Launched => "used-launched",
            UsedSource::Used => "used-any",
            UsedSource::BackedUp => "used-backed-up",
            UsedSource::Git => "used-git",
            UsedSource::Played => "used-played",
        };
        Msg::new(id).date("date", epoch_secs)
    }
}

/// One thing that could be cleaned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// Stable id: the group id and a hash of the path (plus a discriminator where one path
    /// carries several findings).
    pub id: String,
    pub path: PathBuf,
    /// Further paths the action covers (developer targets with several locations).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_paths: Vec<PathBuf>,
    /// Display name when the path alone isn't telling (an app, a device backup, a snap revision).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<Msg>,
    /// Bytes on disk the action frees.
    pub size: u64,
    /// `size` is an estimate (or 0 for "unknown") rather than measured.
    #[serde(default)]
    pub size_estimated: bool,
    pub kind: FindingKind,
    pub file_type: FileType,
    /// Last opened (or modified, when the system doesn't record opening), seconds since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<i64>,
    /// What `last_used` measures; `None` when there is no date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_source: Option<UsedSource>,
    pub preview: PreviewKind,
    pub risk: RiskLevel,
    /// Ticked by default. Only ever true for SAFE, undoable, non-personal items.
    pub recommended: bool,
    /// Documents, photos, videos, music or backups: never ticked for the user.
    #[serde(default)]
    pub personal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<CloudState>,
    pub action: Action,
    /// Extra explanation ("Installed as Firefox", "Not opened since…").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<Msg>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate: Option<DuplicateInfo>,
}

impl Finding {
    /// A finding with the common defaults: not recommended, not personal, no note.
    pub fn new(
        group_id: &str,
        path: PathBuf,
        size: u64,
        kind: FindingKind,
        file_type: FileType,
        risk: RiskLevel,
        action: Action,
    ) -> Self {
        Self {
            id: finding_id(group_id, &path, ""),
            path,
            extra_paths: Vec::new(),
            label: None,
            size,
            size_estimated: false,
            kind,
            file_type,
            last_used: None,
            used_source: None,
            preview: preview_for(file_type),
            risk,
            recommended: false,
            personal: file_type.is_personal(),
            cloud: None,
            action,
            note: None,
            duplicate: None,
        }
    }

    #[must_use]
    pub fn recommended(mut self, on: bool) -> Self {
        self.recommended = on;
        self
    }

    #[must_use]
    pub fn personal(mut self, on: bool) -> Self {
        self.personal = on;
        self
    }

    #[must_use]
    pub fn label(mut self, label: Msg) -> Self {
        self.label = Some(label);
        self
    }

    #[must_use]
    pub fn note(mut self, note: Msg) -> Self {
        self.note = Some(note);
        self
    }

    #[must_use]
    pub fn last_used(mut self, t: Option<i64>) -> Self {
        self.last_used = t;
        self
    }

    /// `last_used` together with where it comes from.
    #[must_use]
    pub fn used(mut self, t: Option<i64>, source: UsedSource) -> Self {
        self.used_source = t.map(|_| source);
        self.last_used = t;
        self
    }

    /// Not used for at least `days` days (true when there is no date and `days` is 0).
    pub fn unused_for(&self, days: u32, now: i64) -> bool {
        if days == 0 {
            return true;
        }
        self.last_used.is_some_and(|t| now - t >= i64::from(days) * 86_400)
    }

    #[must_use]
    pub fn estimated(mut self) -> Self {
        self.size_estimated = true;
        self
    }

    /// Give the finding a distinct id when one path carries several findings.
    #[must_use]
    pub fn discriminated(mut self, group_id: &str, extra: &str) -> Self {
        self.id = finding_id(group_id, &self.path, extra);
        self
    }
}

/// `<group>:<hash of path + extra>`.
pub fn finding_id(group_id: &str, path: &std::path::Path, extra: &str) -> String {
    if extra.is_empty() {
        format!("{group_id}:{}", crate::models::path_hash(path))
    } else {
        format!("{group_id}:{}", crate::models::path_hash(&path.join(extra)))
    }
}

/// The natural preview for a file type.
pub fn preview_for(t: FileType) -> PreviewKind {
    match t {
        FileType::Video => PreviewKind::Video,
        FileType::Audio => PreviewKind::Audio,
        FileType::Picture => PreviewKind::Image,
        FileType::Document => PreviewKind::Document,
        FileType::Folder => PreviewKind::Folder,
        FileType::App => PreviewKind::App,
        FileType::Archive
        | FileType::DiskImage
        | FileType::Installer
        | FileType::VirtualMachine
        | FileType::Other => PreviewKind::None,
    }
}

/// Lower-case extension handling `.tar.gz` style double extensions.
pub fn extension_of(path: &std::path::Path) -> String {
    let name = super::fsinfo::name_of(path).to_lowercase();
    for double in ["tar.gz", "tar.xz", "tar.bz2", "tar.zst", "tar.lz", "tar.lzma"] {
        if name.ends_with(&format!(".{double}")) {
            return double.to_string();
        }
    }
    name.rsplit_once('.').map_or_default(|(_, e)| e.to_string())
}

/// The file type from the extension.
pub fn file_type_of(path: &std::path::Path) -> FileType {
    let ext = extension_of(path);
    match ext.as_str() {
        "mp4" | "mkv" | "mov" | "avi" | "wmv" | "m4v" | "webm" | "flv" | "mpg" | "mpeg" | "m2ts" | "mts"
        | "3gp" | "vob" | "ogv" | "mxf"
        // Camera formats: Insta360, GoPro (360 and its low-res proxies), Blackmagic and RED RAW.
        | "insv" | "360" | "lrv" | "braw" | "r3d" => FileType::Video,
        "mp3" | "flac" | "wav" | "aac" | "m4a" | "ogg" | "opus" | "wma" | "aiff" | "alac" => FileType::Audio,
        "jpg" | "jpeg" | "png" | "gif" | "heic" | "heif" | "webp" | "tif" | "tiff" | "bmp" | "raw"
        | "cr2" | "cr3" | "nef" | "arw" | "dng" | "orf" | "rw2" | "psd" | "raf" | "pef" | "srw" | "3fr"
        | "avif" | "jxl" | "insp" => FileType::Picture,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp" | "txt" | "rtf"
        | "pages" | "numbers" | "key" | "epub" | "csv" => FileType::Document,
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "zst" | "tar.gz" | "tar.xz"
        | "tar.bz2" | "tar.zst" | "tar.lz" | "tar.lzma" | "cab" => FileType::Archive,
        "iso" | "img" | "dmg" | "toast" | "cdr" => FileType::DiskImage,
        "exe" | "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" | "pkg" | "mpkg" | "deb" | "rpm"
        | "appimage" | "flatpakref" | "snap" => FileType::Installer,
        "vdi" | "vmdk" | "vhd" | "vhdx" | "qcow2" | "qcow" | "ova" | "hdd" | "vmem" | "vmsn" | "utm"
        | "pvm" => FileType::VirtualMachine,
        _ => FileType::Other,
    }
}

/// Sort items biggest first and fill in the group totals and risk.
pub fn finish_group(group: &mut Group) {
    if group.id != "duplicates" {
        group.items.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    }
    group.reclaimable_bytes = group.items.iter().filter(|f| f.action.frees_space()).map(|f| f.size).sum();
    group.recommended_bytes = group.items.iter().filter(|f| f.recommended).map(|f| f.size).sum();
    if let Some(max) = group.items.iter().map(|f| f.risk).max() {
        group.risk = max;
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn extensions_and_types() {
        assert_eq!(extension_of(Path::new("/d/a.TAR.GZ")), "tar.gz");
        assert_eq!(file_type_of(Path::new("/d/movie.MKV")), FileType::Video);
        assert_eq!(file_type_of(Path::new("/d/VID_20260428_152508_00_017.insv")), FileType::Video);
        assert_eq!(file_type_of(Path::new("/d/IMG_0001.insp")), FileType::Picture);
        assert_eq!(file_type_of(Path::new("/d/app.ts")), FileType::Other, "TypeScript, not video");
        assert_eq!(file_type_of(Path::new("/d/setup.exe")), FileType::Installer);
        assert_eq!(file_type_of(Path::new("/d/noext")), FileType::Other);
        assert!(FileType::Picture.is_personal());
        assert!(!FileType::Installer.is_personal());
    }

    #[test]
    fn action_classification() {
        assert!(Action::quarantine().is_undoable());
        assert!(!Action::quarantine().needs_confirmation());
        let journal =
            Action::OsCommand { command: OsCommand::new("journalctl", &["--vacuum-size=500M"]).elevated() };
        assert!(!journal.is_undoable());
        assert!(journal.needs_confirmation());
        assert!(journal.needs_elevation());
        let empty = Action::EmptyTrash { bin: PathBuf::from("/t"), drive: PathBuf::from("/") };
        assert!(empty.needs_confirmation());
        assert!(!Action::Keep.frees_space());
    }

    #[test]
    fn action_json_is_tagged() {
        let json = serde_json::to_string(&Action::quarantine_contents()).unwrap();
        assert_eq!(json, r#"{"type":"quarantine","contents_only":true}"#);
    }
}
