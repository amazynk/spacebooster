//! Fake systems for the desktop engine: a temporary root laid out like Windows, macOS or Linux
//! (user `alice`), and fixtures that fill it, one per category.
//!
//! Nothing here touches the real home, Trash, cloud clients or the OS: paths live under the
//! temporary root, and the OS is reached only through a scripted [`FakeRunner`].

use std::{
    fs::{self, File, FileTimes},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use spacebooster_core::find::{
    FakeRunner, FindContext, FindOptions, Layout, TargetOs,
    runner::{CmdOutput, DriveSpace},
};
use tempfile::TempDir;

const KIB: usize = 1024;
const MIB: usize = 1024 * 1024;

/// Open a file or folder so its times can be set. Unix sets them through any descriptor;
/// Windows wants the right to write attributes, and a flag to open a folder at all.
#[cfg(not(windows))]
fn open_for_times(path: &Path) -> std::io::Result<File> {
    File::open(path)
}

#[cfg(windows)]
fn open_for_times(path: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// A temporary root laid out like `os`.
#[derive(Debug)]
pub struct FakeSystem {
    dir: TempDir,
    pub layout: Layout,
}

impl FakeSystem {
    /// # Panics
    /// If the temporary directory can't be created.
    pub fn new(os: TargetOs) -> Self {
        let dir = match tempfile::tempdir() {
            Ok(d) => d,
            Err(e) => panic!("creating a fake system: {e}"),
        };
        let layout = Layout::fake(os, dir.path());
        let me = Self { dir, layout };
        for d in [&me.layout.home, &me.layout.downloads, &me.layout.documents, &me.layout.pictures] {
            me.mkdir(d);
        }
        me
    }

    pub fn os(&self) -> TargetOs {
        self.layout.os
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    pub fn home(&self) -> &Path {
        &self.layout.home
    }

    /// # Panics
    /// If the directory can't be created.
    pub fn mkdir(&self, path: &Path) -> PathBuf {
        if let Err(e) = fs::create_dir_all(path) {
            panic!("mkdir {}: {e}", path.display());
        }
        path.to_path_buf()
    }

    /// Write `len` bytes of content unique to `path` (so unrelated fixtures are never duplicates).
    pub fn file(&self, path: &Path, len: usize) -> PathBuf {
        self.file_with(path, &content(&path.to_string_lossy(), len))
    }

    /// # Panics
    /// If the file can't be written.
    pub fn file_with(&self, path: &Path, contents: &[u8]) -> PathBuf {
        if let Err(e) = crate::write_file(path, contents) {
            panic!("write {}: {e}", path.display());
        }
        path.to_path_buf()
    }

    /// Set the access and modification times of `path` to `days` ago.
    ///
    /// # Panics
    /// If the times can't be set.
    pub fn age(&self, path: &Path, days: u64) {
        let t = SystemTime::now() - Duration::from_hours(days * 24);
        let times = FileTimes::new().set_accessed(t).set_modified(t);
        let f = match open_for_times(path) {
            Ok(f) => f,
            Err(e) => panic!("open {}: {e}", path.display()),
        };
        if let Err(e) = f.set_times(times) {
            panic!("set times on {}: {e}", path.display());
        }
    }

    /// Age `path` and everything under it (children first, so folder times stick).
    pub fn age_tree(&self, path: &Path, days: u64) {
        let mut all: Vec<PathBuf> = walkdir(path);
        all.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        for p in all {
            self.age(&p, days);
        }
    }

    /// Add a second drive (a mount point inside the fake root).
    pub fn add_drive(&mut self, rel: &str) -> PathBuf {
        let p = self.root().join(rel);
        self.mkdir(&p);
        self.layout.drives.push(p.clone());
        p
    }

    /// A context for the engine with this layout and `runner`.
    pub fn context(&self, runner: FakeRunner) -> Arc<FindContext> {
        let runner = runner.with_drive(DriveSpace {
            mount: self.layout.sys_root.clone(),
            name: "fake".into(),
            total_bytes: 100 * 1024 * MIB as u64,
            free_bytes: 10 * 1024 * MIB as u64,
            removable: false,
        });
        Arc::new(FindContext::new(self.layout.clone(), Arc::new(runner)))
    }
}

fn walkdir(path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    if let Ok(rd) = fs::read_dir(path) {
        for e in rd.flatten() {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                out.extend(walkdir(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

/// Deterministic bytes seeded by `seed` (xorshift), so distinct seeds never collide.
pub fn content(seed: &str, len: usize) -> Vec<u8> {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for b in seed.bytes() {
        x = (x ^ u64::from(b)).wrapping_mul(0x0100_0000_01B3);
    }
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// Options with thresholds small enough for fixtures (MiB-sized "large" files).
pub fn fixture_options() -> FindOptions {
    FindOptions {
        large_file_min_bytes: 2 * MIB as u64,
        old_file_min_bytes: MIB as u64,
        duplicate_min_bytes: 8 * KIB as u64,
        online_only_min_bytes: MIB as u64,
        leftover_min_bytes: 16 * KIB as u64,
        ..FindOptions::default()
    }
}

/// Fixtures, one per category. Each returns the paths tests check against.
pub mod fixtures {
    use super::{CmdOutput, FakeRunner, FakeSystem, KIB, MIB, PathBuf, TargetOs, content};

    /// What [`downloads`] created.
    #[derive(Debug)]
    pub struct Downloads {
        pub installed_installer: PathBuf,
        pub unknown_installer: PathBuf,
        pub iso: PathBuf,
        pub extracted_archive: PathBuf,
        pub stale_partial: PathBuf,
        pub fresh_partial: PathBuf,
        pub old_document: PathBuf,
        pub recent_document: PathBuf,
    }

    /// Downloads with an installer of an installed app, an ISO, an unpacked archive, partial
    /// downloads (stale and in progress) and old and recent files.
    pub fn downloads(fs: &FakeSystem) -> Downloads {
        let d = fs.layout.downloads.clone();
        let installed_installer = match fs.os() {
            TargetOs::Windows => {
                fs.file(&fs.layout.program_files[0].join("Mozilla Firefox/firefox.exe"), 4 * KIB);
                fs.file(&d.join("Firefox Setup 120.0.exe"), 64 * KIB)
            }
            TargetOs::MacOs => {
                fs.file_with(
                    &fs.layout.sys("Applications/Firefox.app/Contents/Info.plist"),
                    b"<plist><dict><key>CFBundleIdentifier</key><string>org.mozilla.firefox</string></dict></plist>",
                );
                fs.file(&d.join("Firefox 120.0.dmg"), 64 * KIB)
            }
            TargetOs::Linux => {
                fs.file_with(
                    &fs.layout.sys("usr/share/applications/google-chrome.desktop"),
                    b"[Desktop Entry]\nName=Google Chrome\nExec=/usr/bin/google-chrome-stable %U\n",
                );
                fs.file(&d.join("google-chrome-stable_current_amd64.deb"), 64 * KIB)
            }
        };
        let unknown_installer = fs.file(
            &d.join(match fs.os() {
                TargetOs::Windows => "Zorblax-Setup-2.0.exe",
                TargetOs::MacOs => "Zorblax-2.0.pkg",
                TargetOs::Linux => "zorblax_2.0_amd64.deb",
            }),
            32 * KIB,
        );
        let iso = fs.file(&d.join("ubuntu-24.04-desktop-amd64.iso"), 96 * KIB);
        let extracted_archive = fs.file(&d.join("photos-2023.zip"), 48 * KIB);
        fs.age(&extracted_archive, 10);
        fs.file(&d.join("photos-2023/img_001.jpg"), 16 * KIB);
        let stale_partial = fs.file(&d.join("movie.mkv.crdownload"), 40 * KIB);
        fs.age(&stale_partial, 3);
        let fresh_partial = fs.file(&d.join("inprogress.iso.part"), 40 * KIB);
        let old_document = fs.file(&d.join("old-report.pdf"), 24 * KIB);
        fs.age(&old_document, 400);
        let recent_document = fs.file(&d.join("recent-notes.pdf"), 24 * KIB);
        Downloads {
            installed_installer,
            unknown_installer,
            iso,
            extracted_archive,
            stale_partial,
            fresh_partial,
            old_document,
            recent_document,
        }
    }

    /// A Trash on the home drive (with content) and one on a second drive.
    pub fn trash(fs: &mut FakeSystem) -> Vec<PathBuf> {
        match fs.os() {
            TargetOs::Linux => {
                let home_bin = fs.layout.xdg_data.join("Trash");
                fs.file(&home_bin.join("files/deleted.txt"), 32 * KIB);
                fs.file_with(&home_bin.join("info/deleted.txt.trashinfo"), b"[Trash Info]\nPath=/x\n");
                let usb = fs.add_drive("media/usb");
                let usb_bin = usb.join(".Trash-1000");
                fs.file(&usb_bin.join("files/old-video.mp4"), 64 * KIB);
                vec![home_bin, usb_bin]
            }
            TargetOs::MacOs => {
                let bin = fs.home().join(".Trash");
                fs.file(&bin.join("deleted.txt"), 32 * KIB);
                let ext = fs.add_drive("Volumes/External");
                let ext_bin = ext.join(".Trashes/1000");
                fs.file(&ext_bin.join("old.mov"), 64 * KIB);
                vec![bin, ext_bin]
            }
            TargetOs::Windows => {
                let bin = fs.layout.sys_root.join("$Recycle.Bin");
                fs.file(&bin.join("S-1-5-21-1000/$RABC123.txt"), 32 * KIB);
                fs.file_with(&bin.join("S-1-5-21-1000/desktop.ini"), b"[.ShellClassInfo]");
                let d = fs.add_drive("D");
                let d_bin = d.join("$Recycle.Bin");
                fs.file(&d_bin.join("S-1-5-21-1000/$RXYZ.mp4"), 64 * KIB);
                vec![bin, d_bin]
            }
        }
    }

    /// What [`app_caches`] created.
    #[derive(Debug)]
    pub struct AppCaches {
        pub browser_cache: PathBuf,
        pub signal_cache: PathBuf,
        /// Chat data that must never be listed.
        pub signal_messages: PathBuf,
        pub signal_attachments: PathBuf,
        pub telegram_cache: PathBuf,
        pub game_cache: PathBuf,
    }

    /// Browser, messaging and game caches, plus chat data next to them that must not be listed.
    pub fn app_caches(fs: &FakeSystem) -> AppCaches {
        let l = &fs.layout;
        let (browser_cache, signal, telegram, game) = match fs.os() {
            TargetOs::Linux => (
                l.xdg_cache.join("google-chrome"),
                l.xdg_config.join("Signal"),
                l.xdg_data.join("TelegramDesktop/tdata/user_data/media_cache"),
                l.home.join(".steam/steam/steamapps/shadercache"),
            ),
            TargetOs::MacOs => (
                l.library("Caches/Google/Chrome"),
                l.library("Application Support/Signal"),
                l.library("Application Support/Telegram Desktop/tdata/user_data/media_cache"),
                l.library("Application Support/Steam/steamapps/shadercache"),
            ),
            TargetOs::Windows => (
                l.local_app_data.join("Google/Chrome/User Data/Default/Cache"),
                l.roaming_app_data.join("Signal"),
                l.roaming_app_data.join("Telegram Desktop/tdata/user_data/media_cache"),
                l.program_files[1].join("Steam/steamapps/shadercache"),
            ),
        };
        fs.file(&browser_cache.join("Cache_Data/data_1"), 128 * KIB);
        let signal_cache = signal.join("Cache");
        fs.file(&signal_cache.join("Cache_Data/f_000001"), 64 * KIB);
        let signal_messages = fs.file(&signal.join("sql/db.sqlite"), 64 * KIB);
        let signal_attachments = fs.file(&signal.join("attachments.noindex/ab/cdef"), 64 * KIB);
        fs.file(&telegram.join("blob_1"), 64 * KIB);
        fs.file(&game.join("570/fozpipelinesv6/steamapp_pipeline_cache.foz"), 64 * KIB);
        AppCaches {
            browser_cache,
            signal_cache,
            signal_messages,
            signal_attachments,
            telegram_cache: telegram,
            game_cache: game,
        }
    }

    /// System junk for the layout's OS. Returns a runner scripted with the OS's command output
    /// (snap, flatpak, journalctl on Linux) for the caller to finish configuring.
    pub fn system_junk(fs: &FakeSystem) -> FakeRunner {
        let l = &fs.layout;
        match fs.os() {
            TargetOs::Windows => {
                let old_tmp = fs.file(&l.temp.join("old-setup.log"), 32 * KIB);
                fs.age(&old_tmp, 5);
                fs.file(&l.temp.join("in-use.tmp"), 32 * KIB);
                let sys_tmp = fs.file(&l.windir.join("Temp/cbs.log"), 32 * KIB);
                fs.age(&sys_tmp, 5);
                fs.file(&l.local_app_data.join("CrashDumps/app.exe.1234.dmp"), 48 * KIB);
                fs.file(&l.local_app_data.join("Microsoft/Windows/Explorer/thumbcache_256.db"), 48 * KIB);
                fs.file(&l.local_app_data.join("Microsoft/Windows/Explorer/notacache.db"), 8 * KIB);
                fs.file(
                    &l.local_app_data.join("Microsoft/Windows/WER/ReportArchive/AppCrash_x/Report.wer"),
                    16 * KIB,
                );
                fs.file(
                    &l.windir.join(
                        "ServiceProfiles/NetworkService/AppData/Local/Microsoft/Windows/DeliveryOptimization/Cache/abc",
                    ),
                    64 * KIB,
                );
                fs.mkdir(&l.windir.join("WinSxS"));
                fs.file(&l.sys_root.join("Windows.old/Windows/System32/old.dll"), 128 * KIB);
                FakeRunner::new()
            }
            TargetOs::MacOs => {
                fs.file(&l.library("Caches/com.spotify.client/Data/cache.bin"), 64 * KIB);
                fs.file(&l.library("Caches/com.apple.bird/session.db"), 16 * KIB);
                fs.file(&l.library("Logs/Zoom/zoom.log"), 16 * KIB);
                let backup = l.library("Application Support/MobileSync/Backup/00008030-001A");
                fs.file_with(
                    &backup.join("Info.plist"),
                    b"<plist><dict><key>Device Name</key><string>Alice's iPhone</string>\
                      <key>Last Backup Date</key><date>2023-05-01T10:00:00Z</date></dict></plist>",
                );
                fs.file(&backup.join("00/00aa"), 256 * KIB);
                fs.file(
                    &l.sys("Applications/Install macOS Sonoma.app/Contents/SharedSupport/SharedSupport.dmg"),
                    256 * KIB,
                );
                fs.file(
                    &l.library("Containers/com.apple.mail/Data/Library/Mail Downloads/ABC/invoice.pdf"),
                    32 * KIB,
                );
                FakeRunner::new()
            }
            TargetOs::Linux => {
                fs.file(&l.xdg_cache.join("thumbnails/large/abc.png"), 32 * KIB);
                fs.file(&l.sys("var/cache/apt/archives/firefox_120_amd64.deb"), 128 * KIB);
                fs.file(&l.sys("var/lib/snapd/snaps/core20_2182.snap"), 96 * KIB);
                FakeRunner::new()
                    .with_program("apt-get")
                    .respond(
                        "snap list --all",
                        CmdOutput::ok(
                            "Name    Version   Rev    Tracking       Publisher   Notes\n\
                             core20  20240111  2182   latest/stable  canonical✓  base,disabled\n\
                             core20  20240416  2318   latest/stable  canonical✓  base\n",
                        ),
                    )
                    .respond(
                        "flatpak list --user --runtime --columns=ref,size",
                        CmdOutput::ok("org.gnome.Platform/x86_64/45\t1.1\u{a0}GB\norg.gnome.Platform/x86_64/46\t1.2\u{a0}GB\n"),
                    )
                    .respond("flatpak list --user --app --columns=runtime", CmdOutput::ok("org.gnome.Platform/x86_64/46\n"))
                    .respond(
                        "flatpak list --system --runtime --columns=ref,size",
                        CmdOutput::ok("org.freedesktop.Platform/x86_64/23.08\t500\u{a0}MB\n"),
                    )
                    .respond(
                        "flatpak list --system --app --columns=runtime",
                        CmdOutput::ok("org.freedesktop.Platform/x86_64/23.08\n"),
                    )
                    .respond(
                        "journalctl --disk-usage",
                        CmdOutput::ok("Archived and active journals take up 1.5G in the file system."),
                    )
            }
        }
    }

    /// What [`apps`] created.
    #[derive(Debug)]
    pub struct Apps {
        pub unused_app: PathBuf,
        pub leftover: PathBuf,
        /// Data of an installed app: must not be a leftover.
        pub live_data: PathBuf,
    }

    /// An app not used for over a year, a leftover of a removed app, and data of an installed
    /// app.
    pub fn apps(fs: &FakeSystem) -> Apps {
        let l = &fs.layout;
        match fs.os() {
            TargetOs::Linux => {
                let flatpak = l.xdg_data.join("flatpak");
                let desktop = fs.file_with(
                    &flatpak.join("exports/share/applications/org.gimp.GIMP.desktop"),
                    b"[Desktop Entry]\nName=GNU Image Manipulation Program\nExec=/usr/bin/flatpak run org.gimp.GIMP\n",
                );
                fs.file(&flatpak.join("app/org.gimp.GIMP/x86_64/stable/files/bin/gimp"), 256 * KIB);
                fs.age(&desktop, 400);
                let var = fs.file(&l.home.join(".var/app/org.gimp.GIMP/config/gimprc"), 4 * KIB);
                fs.age_tree(&l.home.join(".var/app/org.gimp.GIMP"), 400);
                let _ = var;
                let leftover = l.xdg_config.join("OldEditor");
                fs.file(&leftover.join("state.db"), 64 * KIB);
                fs.age_tree(&leftover, 400);
                fs.file_with(
                    &l.sys("usr/share/applications/google-chrome.desktop"),
                    b"[Desktop Entry]\nName=Google Chrome\nExec=/usr/bin/google-chrome-stable %U\n",
                );
                let live_data = l.xdg_config.join("google-chrome");
                fs.file(&live_data.join("Default/Preferences"), 64 * KIB);
                fs.age_tree(&live_data, 400);
                // A command-line tool's data: on the search path, so not a leftover.
                fs.file(&l.sys("usr/bin/nvim"), KIB);
                let nvim = l.xdg_config.join("nvim");
                fs.file(&nvim.join("init.lua"), 64 * KIB);
                fs.age_tree(&nvim, 400);
                Apps { unused_app: desktop, leftover, live_data }
            }
            TargetOs::Windows => {
                let app = l.program_files[0].join("OldGame");
                fs.file(&app.join("oldgame.exe"), 256 * KIB);
                fs.age_tree(&app, 400);
                let leftover = l.roaming_app_data.join("RemovedThing");
                fs.file(&leftover.join("settings.json"), 64 * KIB);
                fs.age_tree(&leftover, 400);
                let live = l.program_files[0].join("Notepad++");
                fs.file(&live.join("notepad++.exe"), 64 * KIB);
                let live_data = l.roaming_app_data.join("Notepad++");
                fs.file(&live_data.join("config.xml"), 64 * KIB);
                fs.age_tree(&live_data, 400);
                Apps { unused_app: app, leftover, live_data }
            }
            TargetOs::MacOs => {
                let app = l.sys("Applications/OldApp.app");
                fs.file_with(
                    &app.join("Contents/Info.plist"),
                    b"<plist><dict><key>CFBundleIdentifier</key><string>com.example.OldApp</string></dict></plist>",
                );
                fs.file(&app.join("Contents/MacOS/OldApp"), 256 * KIB);
                fs.age_tree(&app, 400);
                let safari = l.sys("Applications/Safari.app");
                fs.file_with(
                    &safari.join("Contents/Info.plist"),
                    b"<plist><dict><key>CFBundleIdentifier</key><string>com.apple.Safari</string></dict></plist>",
                );
                fs.age_tree(&safari, 400);
                let leftover = l.library("Application Support/GoneApp");
                fs.file(&leftover.join("data.sqlite"), 64 * KIB);
                fs.age_tree(&leftover, 400);
                let live_data = l.library("Application Support/OldApp");
                fs.file(&live_data.join("prefs.json"), 64 * KIB);
                fs.age_tree(&live_data, 400);
                Apps { unused_app: app, leftover, live_data }
            }
        }
    }

    /// What [`large_files`] created.
    #[derive(Debug)]
    pub struct LargeFiles {
        pub video: PathBuf,
        pub vm: PathBuf,
        pub old_document: PathBuf,
        /// Big, but inside an app or system folder: must not be listed.
        pub hidden: PathBuf,
    }

    pub fn large_files(fs: &FakeSystem) -> LargeFiles {
        let h = fs.home().to_path_buf();
        let video = fs.file(&fs.layout.videos.join("holiday.mkv"), 3 * MIB);
        let vm = fs.file(&h.join("VMs/win11.vdi"), 3 * MIB);
        let old_document = fs.file(&fs.layout.documents.join("thesis-scan.pdf"), 3 * MIB / 2);
        fs.age(&old_document, 400);
        let hidden = match fs.os() {
            TargetOs::MacOs => fs.file(&fs.layout.library("Application Support/Big/blob.bin"), 3 * MIB),
            TargetOs::Windows => fs.file(&fs.layout.local_app_data.join("Big/blob.bin"), 3 * MIB),
            TargetOs::Linux => fs.file(&h.join(".local/share/Big/blob.bin"), 3 * MIB),
        };
        LargeFiles { video, vm, old_document, hidden }
    }

    /// What [`duplicates`] created.
    #[derive(Debug)]
    pub struct Duplicates {
        /// The copy the default keep-rules keep (in Pictures).
        pub kept: PathBuf,
        pub copies: Vec<PathBuf>,
        /// A hard link to `kept`: the same file, never a duplicate.
        pub hard_link: Option<PathBuf>,
        /// Same size and same start as the copies, different end.
        pub near_miss: PathBuf,
    }

    pub fn duplicates(fs: &FakeSystem) -> Duplicates {
        let body = content("beach", 96 * KIB);
        let kept = fs.file_with(&fs.layout.pictures.join("beach.jpg"), &body);
        fs.age(&kept, 30);
        let c1 = fs.file_with(&fs.layout.downloads.join("beach (1).jpg"), &body);
        fs.age(&c1, 60);
        let c2 = fs.file_with(&fs.home().join("Desktop/beach-copy.jpg"), &body);
        let hard_link = fs.layout.documents.join("beach-link.jpg");
        let hard_link = std::fs::hard_link(&kept, &hard_link).ok().map(|()| hard_link);
        let mut near = body.clone();
        if let Some(last) = near.last_mut() {
            *last ^= 0xff;
        }
        let near_miss = fs.file_with(&fs.home().join("Desktop/beach-edited.jpg"), &near);
        Duplicates { kept, copies: vec![c1, c2], hard_link, near_miss }
    }

    /// What [`cloud`] created.
    #[derive(Debug)]
    pub struct Cloud {
        pub root: PathBuf,
        /// A big, locally stored synced file.
        pub big_local: PathBuf,
        /// An online-only placeholder (sparse on Linux, so it has no blocks on disk).
        pub placeholder: Option<PathBuf>,
        /// A duplicate pair: one copy synced, one not.
        pub synced_copy: PathBuf,
        pub unsynced_copy: PathBuf,
    }

    pub fn cloud(fs: &FakeSystem) -> Cloud {
        let root = match fs.os() {
            TargetOs::Windows => fs.home().join("OneDrive"),
            TargetOs::MacOs => fs.layout.library("Mobile Documents/com~apple~CloudDocs"),
            TargetOs::Linux => fs.home().join("Dropbox"),
        };
        let big_local = fs.file(&root.join("Videos/wedding.mov"), 2 * MIB);
        // Online-only on Linux: content but no blocks, inside a cloud folder. Only a Unix host
        // can make one: elsewhere a file's size on disk is its length.
        let placeholder = (fs.os() == TargetOs::Linux && cfg!(unix)).then(|| {
            let p = root.join("Archive/raw-footage.mov");
            fs.mkdir(&root.join("Archive"));
            if let Ok(f) = std::fs::File::create(&p) {
                let _ = f.set_len(8 * MIB as u64);
            }
            p
        });
        let body = content("contract", 48 * KIB);
        let synced_copy = fs.file_with(&root.join("Contracts/lease.pdf"), &body);
        let unsynced_copy = fs.file_with(&fs.home().join("Desktop/lease.pdf"), &body);
        Cloud { root, big_local, placeholder, synced_copy, unsynced_copy }
    }
}
