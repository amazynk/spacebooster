//! Translatable text: a message id plus named arguments, never an English sentence.
//!
//! Every user-facing line in the [`find`](super) model is a [`Msg`]. Front ends look the id up
//! in their translation catalogue (the Slint app uses Fluent files; the command line uses the
//! English table here through [`Msg::render_en`]) and fill in the arguments, formatting bytes,
//! counts and dates for the reader's locale.
//!
//! Ids are Fluent-compatible (`[a-z0-9-]`), so [`fluent_en`] can write the English catalogue as an
//! `en.ftl` file for the app's translators.

use std::{collections::BTreeMap, fmt::Write as _, path::PathBuf};

use serde::{Deserialize, Serialize};

/// One argument of a [`Msg`], typed so each front end formats it for its locale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Arg {
    /// Verbatim text: an app, device or folder name. Never translated.
    Text(String),
    /// A byte count.
    Bytes(u64),
    /// A plain count.
    Count(u64),
    /// A point in time, in seconds since the Unix epoch (UTC).
    Date(i64),
    /// A number of days.
    Days(u64),
    /// A file system path.
    Path(PathBuf),
}

/// A message id and its arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Msg {
    pub id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub args: BTreeMap<String, Arg>,
}

impl Msg {
    /// A message with no arguments.
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into(), args: BTreeMap::new() }
    }

    /// Add (or replace) the argument `name`.
    #[must_use]
    pub fn arg(mut self, name: &str, value: Arg) -> Self {
        self.args.insert(name.to_string(), value);
        self
    }

    #[must_use]
    pub fn text(self, name: &str, value: impl Into<String>) -> Self {
        self.arg(name, Arg::Text(value.into()))
    }

    #[must_use]
    pub fn bytes(self, name: &str, value: u64) -> Self {
        self.arg(name, Arg::Bytes(value))
    }

    #[must_use]
    pub fn count(self, name: &str, value: u64) -> Self {
        self.arg(name, Arg::Count(value))
    }

    #[must_use]
    pub fn date(self, name: &str, epoch_secs: i64) -> Self {
        self.arg(name, Arg::Date(epoch_secs))
    }

    #[must_use]
    pub fn days(self, name: &str, value: u64) -> Self {
        self.arg(name, Arg::Days(value))
    }

    #[must_use]
    pub fn path(self, name: &str, value: impl Into<PathBuf>) -> Self {
        self.arg(name, Arg::Path(value.into()))
    }

    /// The English text, with arguments filled in. An id missing from the table renders as the
    /// id itself, so a gap shows up instead of an empty line.
    pub fn render_en(&self) -> String {
        let Some(template) = english(&self.id) else {
            return self.id.clone();
        };
        let mut out = String::with_capacity(template.len() + 16);
        let mut rest = template;
        while let Some(start) = rest.find('{') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            let Some(end) = after.find('}') else {
                out.push_str(&rest[start..]);
                return out;
            };
            let name = &after[..end];
            if let Some(arg) = self.args.get(name) {
                out.push_str(&render_arg_en(arg));
            } else {
                out.push('{');
                out.push_str(name);
                out.push('}');
            }
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        out
    }

    /// Placeholder names the English template uses.
    pub fn placeholders(id: &str) -> Vec<&'static str> {
        let Some(template) = english(id) else { return Vec::new() };
        let mut names = Vec::new();
        let mut rest = template;
        while let Some(start) = rest.find('{') {
            let after = &rest[start + 1..];
            let Some(end) = after.find('}') else { break };
            names.push(&after[..end]);
            rest = &after[end + 1..];
        }
        names
    }
}

/// English rendering of one argument.
pub fn render_arg_en(arg: &Arg) -> String {
    match arg {
        Arg::Text(s) => s.clone(),
        Arg::Bytes(b) => humansize::format_size(*b, humansize::DECIMAL),
        Arg::Count(n) | Arg::Days(n) => n.to_string(),
        Arg::Date(t) => chrono::DateTime::from_timestamp(*t, 0)
            .map_or_else(|| t.to_string(), |d| d.format("%Y-%m-%d").to_string()),
        Arg::Path(p) => p.display().to_string(),
    }
}

/// The English template for `id`, if there is one.
pub fn english(id: &str) -> Option<&'static str> {
    EN.iter().find(|(k, _)| *k == id).map(|(_, v)| *v)
}

/// Every message id with its English template, in table order.
pub fn english_catalogue() -> &'static [(&'static str, &'static str)] {
    EN
}

/// The English catalogue as a Fluent (`.ftl`) file: `{name}` becomes `{ $name }`.
pub fn fluent_en() -> String {
    let mut out = String::from("# Spacebooster engine messages (generated from spacebooster-core).\n\n");
    for (id, template) in EN {
        let ftl = template.replace('{', "{ $").replace('}', " }");
        let _ = writeln!(out, "{id} = {ftl}");
    }
    out
}

/// The English table. Keep ids Fluent-compatible: lowercase ASCII, digits and hyphens.
const EN: &[(&str, &str)] = &[
    // ── Summary ──
    ("summary-can-free", "You can safely free {bytes}"),
    ("summary-more-to-review", "{bytes} more to review"),
    ("summary-nothing", "Nothing to clean up right now"),
    // ── Background check (notifications) ──
    ("watch-low-title", "{drive} is almost full"),
    ("watch-low-body", "Only {bytes} free. Open Spacebooster to see what you can safely remove."),
    ("watch-reminder-title", "Time for a tidy-up"),
    ("watch-reminder-body", "You could free {bytes}. Open Spacebooster to review it."),
    ("watch-open", "Open Spacebooster"),
    // ── Areas and goals ──
    ("area-files", "Files"),
    ("area-apps", "Apps"),
    ("area-system", "System"),
    ("area-developer", "Developer"),
    ("area-games", "Games"),
    ("area-video", "Video"),
    ("area-photos", "Photos"),
    ("area-music", "Music"),
    ("area-ai", "AI & models"),
    ("area-vms", "VMs & containers"),
    ("goal-downloads-title", "Downloads"),
    ("goal-downloads-why", "Installers, disk images and old downloads you probably don't need any more."),
    ("goal-trash-title", "Trash"),
    ("goal-trash-why", "Things you already deleted. Emptying the Trash can't be undone."),
    ("goal-large-title", "Large files"),
    ("goal-large-why", "Your biggest files. They may be personal, so nothing is ticked for you."),
    ("goal-duplicates-title", "Duplicates"),
    ("goal-duplicates-why", "Files that are exactly the same. One copy is always kept."),
    ("goal-cloud-title", "Cloud files"),
    (
        "goal-cloud-why",
        "Synced files you can keep online only. They stay in the cloud and download again when opened.",
    ),
    ("goal-apps-title", "Apps you don't use"),
    (
        "goal-apps-why",
        "Apps not opened for months. Uninstalling opens your system's own uninstaller, so the app is removed properly.",
    ),
    ("goal-leftovers-title", "Leftovers of removed apps"),
    ("goal-leftovers-why", "Settings and support files of apps that are no longer installed."),
    ("goal-caches-title", "App caches"),
    ("goal-caches-why", "Browser, chat and game launcher caches. Apps rebuild them when needed."),
    ("goal-system-title", "System leftovers"),
    ("goal-system-why", "Temporary files, logs, crash reports and old updates."),
    ("goal-developer-title", "Developer files"),
    ("goal-developer-why", "Build outputs and package caches. Your tools rebuild them when needed."),
    ("used-opened", "Last opened {date}"),
    ("used-changed", "Last changed {date}"),
    ("used-launched", "Last launched {date}"),
    // ── Simulators and emulators ──
    ("goal-simulators-title", "Simulators"),
    (
        "goal-simulators-why",
        "Simulators Xcode made, and the runtimes they run on. Removing one erases the apps and data inside it.",
    ),
    ("goal-emulators-title", "Android emulators"),
    (
        "goal-emulators-why",
        "Emulators Android Studio made, and the system images they run on. Removing one erases the apps and data inside it.",
    ),
    ("used-any", "Last used {date}"),
    ("sim-iphone-title", "iPhone simulators"),
    ("sim-iphone-why", "Each keeps its own apps and data. Xcode makes a new one when you need it."),
    ("sim-ipad-title", "iPad simulators"),
    ("sim-ipad-why", "Each keeps its own apps and data. Xcode makes a new one when you need it."),
    ("sim-watch-title", "Apple Watch simulators"),
    ("sim-watch-why", "Each keeps its own apps and data. Xcode makes a new one when you need it."),
    ("sim-tv-title", "Apple TV simulators"),
    ("sim-tv-why", "Each keeps its own apps and data. Xcode makes a new one when you need it."),
    ("sim-vision-title", "Apple Vision Pro simulators"),
    ("sim-vision-why", "Each keeps its own apps and data. Xcode makes a new one when you need it."),
    ("sim-android-title", "Android emulators"),
    (
        "sim-android-why",
        "Each keeps its own apps and data. Android Studio's Device Manager makes a new one when you need it.",
    ),
    ("sim-runtimes-title", "Simulator runtimes"),
    (
        "sim-runtimes-why",
        "The iOS and watchOS versions simulators run on, several GB each. Removing one can't be undone, but Xcode downloads it again.",
    ),
    ("sim-images-title", "Android system images"),
    (
        "sim-images-why",
        "The Android versions emulators run on. Android Studio's SDK Manager downloads them again.",
    ),
    ("sim-device-support-title", "Device support"),
    (
        "sim-device-support-why",
        "Files Xcode copied from each phone or watch you connected, per system version.",
    ),
    ("sim-previews-title", "Xcode previews"),
    ("sim-previews-why", "What SwiftUI previews leave behind. Xcode makes it again when you open a preview."),
    ("sim-device", "{name} · {runtime}"),
    ("sim-running", "Running now, so it's left alone"),
    ("sim-unavailable", "{runtime} is no longer installed, so this simulator can't start"),
    ("sim-runtime", "{name} ({build})"),
    ("sim-runtime-newest", "The newest runtime for this platform is kept"),
    ("sim-runtime-in-use", "A running simulator uses it"),
    (
        "sim-runtime-users",
        "Simulators that use it: {count}. They won't start until it's downloaded again in Xcode → Settings → Components",
    ),
    ("sim-runtime-system", "Part of Xcode itself: remove it from Xcode's settings"),
    ("sim-runtime-redownload", "Download it again in Xcode → Settings → Components"),
    ("sim-support", "{platform} · {name}"),
    ("sim-support-newest", "The newest for this platform is kept"),
    ("sim-support-again", "Xcode copies it again when the device connects"),
    ("sim-previews-item", "SwiftUI preview data"),
    ("sim-avd", "{name} · Android {api}"),
    ("sim-image", "Android {api} · {tag} · {abi}"),
    ("sim-image-used", "Used by {names}"),
    // ── Project builds ──
    ("goal-builds-title", "Project builds"),
    (
        "goal-builds-why",
        "Build outputs and installed dependencies, per project. Your tools make them again; your code is never touched.",
    ),
    ("used-git", "Last git activity {date}"),
    ("builds-project", "{name} · {kinds}"),
    ("builds-project-why", "{path}"),
    ("builds-artefact", "{folder}"),
    ("builds-how", "Comes back with {how}"),
    ("builds-no-lockfile", "No lockfile: reinstalling may fetch different versions"),
    ("builds-in-use", "A running program has this project open"),
    // ── Games ──
    ("goal-games-title", "Games you haven't played"),
    (
        "goal-games-why",
        "Installed games, by when you last played them. Removing one keeps it in your library to install again.",
    ),
    ("used-played", "Last played {date}"),
    ("games-launcher-title", "{launcher}"),
    ("games-steam-why", "Steam removes the game and keeps it in your library."),
    ("games-epic-why", "Remove games in the Epic Games Launcher; they stay in your library."),
    ("games-game", "{name}"),
    ("games-steam-tool", "Steam needs this to run games"),
    ("games-steam-how", "Opens Steam to uninstall it"),
    ("games-epic-how", "Opens the Epic Games Launcher: Library, then Uninstall"),
    // ── AI models ──
    ("goal-models-title", "AI models"),
    (
        "goal-models-why",
        "Models downloaded to run AI on this computer, one by one. They go to the Safety net, so you can bring one back without downloading it again.",
    ),
    ("models-tool-title", "{tool}"),
    ("models-other-title", "Other model caches"),
    ("models-ollama-why", "Models pulled with Ollama. Pull one again with ollama pull."),
    (
        "models-huggingface-why",
        "Models and datasets your code downloaded from Hugging Face. They download again the next time they're used.",
    ),
    ("models-lmstudio-why", "Models downloaded in LM Studio. Download one again from its Discover tab."),
    ("models-gpt4all-why", "Models downloaded in GPT4All."),
    ("models-jan-why", "Models downloaded in Jan."),
    ("models-torch-why", "Checkpoints PyTorch downloaded. They download again the next time they're used."),
    (
        "models-whisper-why",
        "Speech recognition models Whisper downloaded. They download again the next time they're used.",
    ),
    (
        "models-other-why",
        "Caches of other machine learning tools. They download again the next time they're used.",
    ),
    ("models-model", "{name}"),
    ("models-loaded", "Ollama is running this model"),
    ("models-shared", "Another {size} is shared with {names} and stays"),
    // ── Containers ──
    ("goal-containers-title", "Containers"),
    (
        "goal-containers-why",
        "Docker images, stopped containers, volumes and build cache. Removed with Docker's own commands, which can't be undone.",
    ),
    ("containers-images-title", "Images"),
    ("containers-images-why", "Images no container uses. Docker downloads or builds them again when needed."),
    ("containers-containers-title", "Stopped containers"),
    (
        "containers-containers-why",
        "Containers that aren't running. Removing one loses what was changed inside it.",
    ),
    ("containers-volumes-title", "Volumes"),
    ("containers-volumes-why", "Data containers keep, such as databases. Check before removing one."),
    ("containers-build-cache-title", "Build cache"),
    (
        "containers-build-cache-why",
        "Left from building images. Builds take longer once, then it fills again.",
    ),
    ("containers-docker-title", "Docker"),
    ("containers-docker-why", "Start Docker to see its images, containers and volumes."),
    ("containers-image", "{name}"),
    ("containers-image-dangling", "Untagged image {name}"),
    ("containers-image-used", "Containers using it: {count}"),
    ("containers-container", "{name} · {image}"),
    ("containers-status", "{status}"),
    ("containers-running", "This container is running"),
    ("containers-volume", "{name}"),
    ("containers-volume-used", "Containers using it: {count}"),
    ("containers-build-cache", "Build cache not in use"),
    ("containers-disk-image", "Docker's disk image"),
    ("containers-not-running", "Docker isn't running"),
    // ── Virtual machines ──
    ("goal-vms-title", "Virtual machines"),
    (
        "goal-vms-why",
        "Whole computers inside this one, with the files saved in them. Nothing is ticked; they go to the Safety net.",
    ),
    ("vms-tool-title", "{tool}"),
    ("vms-why", "Each machine holds its own system and files. Remove only the ones you no longer need."),
    ("vms-machine", "{name}"),
    ("vms-running", "This machine is running"),
    // ── Video, Photos, Music ──
    ("app-is-open", "{app} is open; close it to remove this"),
    ("goal-video-title", "Video files"),
    (
        "goal-video-why",
        "What video apps make and can make again, and old recordings. Your projects and original media stay.",
    ),
    ("video-finalcut-title", "Final Cut Pro libraries"),
    (
        "video-finalcut-why",
        "Render files and optimized and proxy media inside your libraries. Final Cut makes them again when needed.",
    ),
    ("video-fcp-render", "{library}: render files"),
    ("video-fcp-transcoded", "{library}: optimized and proxy media"),
    ("video-fcp-how", "Or in Final Cut: File, then Delete Generated Library Files"),
    ("video-caches-title", "Video app caches"),
    ("video-caches-why", "Caches Premiere, After Effects and Resolve fill again as you work."),
    ("video-media-cache", "Adobe media cache"),
    ("video-peak-files", "Adobe audio peak files"),
    ("video-ae-cache", "After Effects disk cache"),
    ("video-resolve-cache", "DaVinci Resolve render cache"),
    ("video-obs-title", "OBS recordings"),
    ("video-obs-why", "Recordings OBS saved. Check before removing one."),
    ("goal-photos-title", "Photo files"),
    (
        "goal-photos-why",
        "Previews photo apps make again, and RAW+JPEG pairs where you may only need one. Your photos library is never touched.",
    ),
    ("photos-lightroom-title", "Lightroom Classic"),
    (
        "photos-lightroom-why",
        "Previews of your catalogs. Lightroom makes them again when you look at a photo.",
    ),
    ("photos-lr-previews", "{catalog}: previews"),
    ("photos-lr-smart-previews", "{catalog}: smart previews"),
    ("photos-captureone-title", "Capture One"),
    ("photos-captureone-why", "Capture One's cache. It fills again as you work."),
    ("photos-captureone-cache", "Capture One cache"),
    ("photos-pairs-title", "RAW+JPEG pairs"),
    (
        "photos-pairs-why",
        "Photos saved twice, as RAW and as JPEG. Keep the kind you need in each folder; nothing here is ticked.",
    ),
    ("photos-pairs-jpegs", "JPEGs that have a RAW: {count} · {folder}"),
    ("photos-pairs-raws", "RAWs that have a JPEG: {count} · {folder}"),
    ("photos-pairs-how", "Keep the RAWs to edit later, or the JPEGs to save space"),
    ("photos-library-title", "Photos library"),
    ("photos-library-why", "Photos can keep full-size originals in iCloud and smaller copies here."),
    ("photos-library-item", "{name}"),
    ("photos-library-how", "In Photos: Settings, iCloud, then Optimize Mac Storage"),
    ("goal-music-title", "Music files"),
    ("goal-music-why", "Sound libraries, caches music apps fill again, and old project backups."),
    ("music-sound-library-title", "Sound libraries"),
    ("music-sound-library-why", "Instruments and loops for Logic Pro and GarageBand."),
    (
        "music-sound-library-how",
        "Remove sounds in Logic Pro or GarageBand: Sound Library, then Delete Installed Sounds",
    ),
    ("music-sound-library-item", "{app}"),
    ("music-caches-title", "Music app caches"),
    ("music-caches-why", "Ableton Live's decoding cache. Live fills it again as you work."),
    ("music-ableton-cache", "Ableton Live decoding cache"),
    ("music-backups-title", "Project backups"),
    (
        "music-backups-why",
        "Older versions your music apps saved of your projects. Check before removing them.",
    ),
    ("music-backup-item", "{project}"),
    // ── Package caches and toolchains ──
    ("goal-packages-title", "Package caches"),
    (
        "goal-packages-why",
        "Packages your tools downloaded, by language. The next install downloads what it needs again.",
    ),
    ("packages-group-title", "{language}"),
    ("packages-why", "Downloaded packages and build caches. The next install downloads what it needs."),
    ("goal-toolchains-title", "Toolchains and SDKs"),
    (
        "goal-toolchains-why",
        "Installed versions of languages and SDKs, one by one. Versions your projects use are kept.",
    ),
    ("toolchains-group-title", "{tool}"),
    (
        "toolchains-why",
        "Older versions on the same line are offered first; the newest of each line is never ticked.",
    ),
    ("toolchains-xcode-why", "Xcode's build data and the archives of apps you built."),
    ("toolchains-version", "{tool} {version}"),
    ("toolchains-newest", "Newest of its line"),
    ("toolchains-older", "{newer} is also installed"),
    ("toolchains-pinned", "Projects using it: {count}"),
    ("toolchains-derived-data", "Xcode builds it again"),
    ("toolchains-archives", "Holds the symbols crash reports need; keep the ones you shipped"),
    // ── Files, Apps, System ──
    ("goal-screenshots-title", "Screenshots"),
    (
        "goal-screenshots-why",
        "Screenshots and screen recordings, by month. They may matter to you, so nothing is ticked.",
    ),
    ("goal-backups-title", "Phone backups"),
    (
        "goal-backups-why",
        "Backups of iPhones and iPads, one per device. Keep the newest of a phone you still use.",
    ),
    ("used-backed-up", "Backed up {date}"),
    ("screenshots-month-title", "Screenshots from {month}"),
    ("screenshots-why", "Taken that month and still where the system saved them."),
    ("mac-snapshots-title", "Time Machine local snapshots"),
    (
        "mac-snapshots-why",
        "Part of \"System Data\". macOS keeps them until it needs the space; removing one can't be undone, and macOS doesn't say how big each is.",
    ),
    ("mac-snapshot", "Snapshot of {date}"),
    // ── Downloads ──
    ("downloads-installers-title", "Installers you already used"),
    (
        "downloads-installers-why",
        "These installers set up apps that are already installed. You can download them again if you ever need them.",
    ),
    ("downloads-installer-installed-as", "Installed as {app}"),
    ("downloads-disk-images-title", "Disk images"),
    (
        "downloads-disk-images-why",
        "Disk images (.iso) are usually used once to install or burn something. Check you don't need them.",
    ),
    ("downloads-extracted-title", "Archives you already unpacked"),
    (
        "downloads-extracted-why",
        "Each of these archives sits next to a folder with its unpacked contents. Check the folder is complete before removing the archive.",
    ),
    ("downloads-extracted-into", "Unpacked into {folder}"),
    ("downloads-partial-title", "Unfinished downloads"),
    (
        "downloads-partial-why",
        "Downloads that stopped part-way and haven't changed for a day. They can't be opened as they are.",
    ),
    ("downloads-old-title", "Old downloads"),
    (
        "downloads-old-why",
        "Files in Downloads you haven't opened for over {days} days. They may be personal, so nothing is ticked.",
    ),
    ("downloads-not-opened-since", "Not opened since {date}"),
    // ── Trash ──
    ("trash-title", "Trash"),
    (
        "trash-why",
        "Files you already deleted. Emptying the Trash removes them for good: this can't be undone.",
    ),
    ("trash-bin-on-drive", "Trash on {drive}"),
    ("trash-empties-all", "macOS empties the Trash on every drive at once"),
    // ── Browser, messaging and game caches ──
    ("caches-browsers-title", "Browser caches"),
    (
        "caches-browsers-why",
        "Copies of web pages and images your browsers keep to load sites faster. They are downloaded again as needed. Bookmarks, passwords and history are not touched.",
    ),
    ("caches-messaging-title", "Messaging app caches"),
    (
        "caches-messaging-why",
        "Temporary files of chat apps. Only caches are listed: your chats, messages and their database are never touched.",
    ),
    ("caches-games-title", "Game launcher leftovers"),
    (
        "caches-games-why",
        "Shader caches and leftover installer files of game launchers. Games rebuild or download them when needed.",
    ),
    ("cache-of-app", "{app}"),
    // ── System junk: Windows ──
    ("win-temp-title", "Temporary files"),
    ("win-temp-why", "Files apps left in the Temp folders more than a day ago. Files in use are skipped."),
    ("win-delivery-optimization-title", "Delivery Optimization files"),
    (
        "win-delivery-optimization-why",
        "Windows Update pieces kept to share with other PCs. Windows downloads them again if needed.",
    ),
    ("win-crash-dumps-title", "Crash dumps"),
    (
        "win-crash-dumps-why",
        "Memory snapshots written when apps or Windows crashed. Only useful for debugging.",
    ),
    ("win-thumbnails-title", "Thumbnail cache"),
    ("win-thumbnails-why", "Small previews of your pictures and videos. Windows recreates them when needed."),
    ("win-error-reports-title", "Error reports"),
    ("win-error-reports-why", "Reports about past problems, kept after they were sent or archived."),
    ("win-update-cleanup-title", "Windows Update cleanup"),
    (
        "win-update-cleanup-why",
        "Old versions of Windows components replaced by updates. Windows' own tool (DISM) removes them; afterwards those updates can't be uninstalled.",
    ),
    ("win-windows-old-title", "Previous Windows installation"),
    (
        "win-windows-old-why",
        "Windows.old holds your previous version of Windows. Removing it with Windows' own Disk Cleanup means you can no longer go back to it.",
    ),
    // ── System junk: macOS ──
    ("mac-user-caches-title", "App caches"),
    ("mac-user-caches-why", "Files apps keep to work faster. Apps recreate them when needed."),
    ("mac-logs-title", "Logs"),
    ("mac-logs-why", "Records apps write about what they did. Only useful for troubleshooting."),
    ("mac-ios-backups-title", "iPhone and iPad backups"),
    (
        "mac-ios-backups-why",
        "Backups of your devices made by Finder or iTunes. Keep the latest one of each device you still use. Nothing is ticked.",
    ),
    ("mac-ios-backup-of", "{device}, backed up {date}"),
    ("mac-ios-backup-unknown", "Unknown device, backed up {date}"),
    ("mac-installers-title", "macOS installers"),
    ("mac-installers-why", "Installers for macOS versions. They can be downloaded again from the App Store."),
    ("mac-mail-downloads-title", "Mail attachments you opened"),
    (
        "mac-mail-downloads-why",
        "Copies of attachments saved when you opened them in Mail. The originals stay in your mail.",
    ),
    // ── System junk: Linux ──
    ("linux-apt-title", "Downloaded packages (APT)"),
    (
        "linux-apt-why",
        "Package files kept after installing updates. `apt-get clean` removes them; they are downloaded again if needed.",
    ),
    ("linux-dnf-title", "Downloaded packages (DNF)"),
    ("linux-dnf-why", "Package files kept after installing updates. `dnf clean packages` removes them."),
    ("linux-pacman-title", "Downloaded packages (pacman)"),
    ("linux-pacman-why", "Old package files kept by pacman. Recent versions are kept so you can roll back."),
    ("linux-snap-title", "Old snap versions"),
    (
        "linux-snap-why",
        "Snap keeps disabled older versions of each app to roll back to. Removing them can't be undone.",
    ),
    ("linux-snap-revision", "{app} (revision {revision})"),
    ("linux-flatpak-title", "Unused Flatpak runtimes"),
    (
        "linux-flatpak-why",
        "Shared runtimes no installed Flatpak app needs any more. Flatpak decides the final list; the size is an estimate.",
    ),
    ("linux-flatpak-installation-user", "Your Flatpak installation"),
    ("linux-flatpak-installation-system", "System-wide Flatpak installation"),
    ("linux-flatpak-unused-refs", "{count} runtimes: {refs}"),
    ("linux-journal-title", "System logs over {limit}"),
    (
        "linux-journal-why",
        "The system journal keeps logs until a size limit. Trimming it to {limit} removes the oldest entries for good.",
    ),
    ("linux-thumbnails-title", "Thumbnail cache"),
    ("linux-thumbnails-why", "Small previews of your pictures and videos. They are recreated when needed."),
    // ── Large and old files ──
    ("large-videos-title", "Large videos"),
    ("large-disk-images-title", "Large disk images"),
    ("large-archives-title", "Large archives"),
    ("large-vms-title", "Virtual machines"),
    ("large-audio-title", "Large audio files"),
    ("large-pictures-title", "Large pictures"),
    ("large-documents-title", "Large documents"),
    ("large-other-title", "Other large files"),
    (
        "large-why",
        "Your biggest files outside system folders. They may be personal, so nothing is ticked: only remove what you recognise.",
    ),
    ("large-last-opened", "Last opened {date}"),
    // ── Duplicates ──
    ("duplicates-title", "Duplicate files"),
    (
        "duplicates-why",
        "Files whose content is exactly the same, byte for byte. One copy of each is kept. Nothing is ticked.",
    ),
    ("duplicates-keep", "Kept copy"),
    ("duplicates-copy-of", "Same as {path}"),
    // ── Apps ──
    ("apps-unused-title", "Apps you don't use"),
    (
        "apps-unused-why",
        "Apps you haven't opened for over {days} days. Uninstalling opens your system's own uninstaller.",
    ),
    ("apps-never-opened", "No sign of use on this computer"),
    ("apps-uninstall-hint", "Uninstall {app} with your software centre"),
    ("apps-leftovers-title", "Leftovers of removed apps"),
    (
        "apps-leftovers-why",
        "Settings and data folders of apps that are no longer installed and haven't changed for over {days} days. Check the names before removing.",
    ),
    ("apps-leftover-of", "{app}"),
    // ── Cloud ──
    ("cloud-online-only-title", "Keep online only"),
    (
        "cloud-online-only-why",
        "Big files in your cloud folders that are also stored on this computer. Keeping them online only frees the space; nothing is deleted, and they download again when you open them.",
    ),
    ("cloud-in-provider", "In {provider}"),
    (
        "cloud-synced-not-removed",
        "In {provider}: removing it here would delete it everywhere, so it is not offered",
    ),
    ("cloud-provider-onedrive", "OneDrive"),
    ("cloud-provider-icloud-drive", "iCloud Drive"),
    ("cloud-provider-dropbox", "Dropbox"),
    ("cloud-provider-google-drive", "Google Drive"),
    // ── Developer ──
    ("dev-group-title", "Developer: {category}"),
    (
        "dev-group-why",
        "Caches and build outputs of developer tools. They are rebuilt or downloaded again on demand.",
    ),
    ("dev-target", "{name}"),
    ("dev-target-description", "{text}"),
    ("dev-danger-info-only", "Listed for information only"),
    // ── Notices and refusals ──
    ("needs-admin", "Needs administrator rights: run Spacebooster as administrator to clean this"),
    ("needs-admin-command", "Needs administrator rights: run `{command}` from an administrator terminal"),
    ("cannot-undo", "This can't be undone"),
    ("size-unknown", "Size unknown until it runs"),
    ("in-use-skip", "Files in use are skipped"),
    ("skip-not-elevated", "Skipped: needs administrator rights"),
    ("skip-needs-confirmation", "Skipped: can't be undone; confirm with --confirm-irreversible"),
    ("skip-missing", "Skipped: no longer there"),
    ("skip-synced", "Skipped: in a cloud folder, removing it would delete it everywhere"),
    ("skip-protected", "Skipped: a protected folder"),
    ("skip-not-actionable", "Skipped: nothing to do for this item"),
    ("skip-dry-run", "Would run (dry run)"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_fluent_compatible() {
        let mut seen = std::collections::HashSet::new();
        for (id, _) in EN {
            assert!(seen.insert(*id), "duplicate message id {id}");
            assert!(
                id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "id {id} is not Fluent-compatible"
            );
        }
    }

    #[test]
    fn render_fills_arguments() {
        let m = Msg::new("downloads-installer-installed-as").text("app", "Firefox");
        assert_eq!(m.render_en(), "Installed as Firefox");
        let m = Msg::new("summary-can-free").bytes("bytes", 1024 * 1024);
        assert_eq!(m.render_en(), "You can safely free 1.05 MB");
        assert_eq!(Msg::new("no-such-id").render_en(), "no-such-id");
    }

    #[test]
    fn fluent_export_uses_variables() {
        let ftl = fluent_en();
        assert!(ftl.contains("downloads-installer-installed-as = Installed as { $app }"));
    }
}
