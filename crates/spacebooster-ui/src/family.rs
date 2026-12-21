//! Amazynk's other apps, which Spacebooster suggests where they fit (and they suggest it):
//! Zynk sends files to your other devices or to other people, Specular views photos, video
//! and music, Pagebara reads and edits PDFs. This finds each one installed (as `specular.rs`
//! does for Specular), opens a file or folder in it, or opens where to get it.
//!
//! Everything goes through the engine's [`Runner`] and the paths of a [`Layout`], so tests
//! never start an app.

use std::path::{Path, PathBuf};

use spacebooster_core::find::{
    Layout, TargetOs,
    model::{FileType, OsCommand},
    runner::Runner,
};

use crate::{i18n::tr, specular};

/// One of the family's apps (Spacebooster itself aside).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum App {
    Zynk,
    Specular,
    Pagebara,
}

/// In the order the Amazynk page lists them.
pub const APPS: [App; 3] = [App::Zynk, App::Specular, App::Pagebara];

impl App {
    /// The id the markup and the settings use.
    pub fn id(self) -> &'static str {
        match self {
            App::Zynk => "zynk",
            App::Specular => "specular",
            App::Pagebara => "pagebara",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        APPS.into_iter().find(|a| a.id() == id)
    }

    pub fn name(self) -> &'static str {
        match self {
            App::Zynk => "Zynk",
            App::Specular => "Specular",
            App::Pagebara => "Pagebara",
        }
    }

    /// One line on what it's for.
    pub fn blurb(self) -> String {
        match self {
            App::Zynk => tr!("Send files between your devices, or to anyone, without size limits."),
            App::Specular => tr!("A fast viewer for photos, camera RAW, video and music: 400+ formats."),
            App::Pagebara => {
                tr!("Read, fill in, sign, annotate and reorganise PDFs, privately and securely.")
            }
        }
    }

    pub fn homepage(self) -> &'static str {
        match self {
            App::Zynk => "https://zynk.it",
            App::Specular => specular::HOMEPAGE,
            App::Pagebara => "https://amazynk.com/pagebara/",
        }
    }

    /// Its program name.
    fn bin(self) -> &'static str {
        self.id()
    }

    /// Its Flatpak id.
    fn flatpak_id(self) -> &'static str {
        match self {
            App::Zynk => "app.zynk.Zynk",
            App::Specular => specular::FLATPAK_ID,
            App::Pagebara => "com.amazynk.Pagebara",
        }
    }
}

/// The app to suggest for a file, and the verb for its button ("Watch", "View", "Play",
/// "Read"): photos, video and music go to Specular, PDFs to Pagebara.
pub fn for_file(path: &Path, file_type: FileType) -> Option<(App, Verb)> {
    let pdf = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    match file_type {
        _ if pdf => Some((App::Pagebara, Verb::Read)),
        FileType::Video => Some((App::Specular, Verb::Watch)),
        FileType::Picture => Some((App::Specular, Verb::View)),
        FileType::Audio => Some((App::Specular, Verb::Play)),
        _ => None,
    }
}

/// What a suggestion's button does with a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Watch,
    View,
    Play,
    Read,
    Open,
}

/// The button: "Watch in Specular" when it's installed, "Get Specular" when not.
pub fn button(app: App, verb: Verb, installed: bool) -> String {
    if !installed {
        return tr!("Get {}", app.name());
    }
    match verb {
        Verb::Watch => tr!("Watch in {}", app.name()),
        Verb::View => tr!("View in {}", app.name()),
        Verb::Play => tr!("Play in {}", app.name()),
        Verb::Read => tr!("Read in {}", app.name()),
        Verb::Open => tr!("Open {}", app.name()),
    }
}

/// How to start an installed app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Install {
    /// An executable (on the search path, or a full path).
    Program(String),
    /// A Flatpak, by id.
    Flatpak(String),
    /// A macOS bundle, opened with `open -a`.
    Bundle(PathBuf),
}

impl Install {
    /// The command that starts it, with `path` to open when there is one.
    pub fn open(&self, path: Option<&Path>) -> OsCommand {
        let p = path.map(|p| p.display().to_string());
        let mut args: Vec<String> = Vec::new();
        let program = match self {
            Install::Program(p) => p.clone(),
            Install::Flatpak(id) => {
                args.extend(["run".to_string(), id.clone()]);
                "flatpak".to_string()
            }
            Install::Bundle(app) => {
                args.extend(["-a".to_string(), app.display().to_string()]);
                "open".to_string()
            }
        };
        args.extend(p);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        OsCommand::new(&program, &args)
    }
}

/// Which of the apps are installed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Family {
    pub installed: Vec<(App, Install)>,
}

impl Family {
    pub fn install(&self, app: App) -> Option<&Install> {
        self.installed.iter().find(|(a, _)| *a == app).map(|(_, i)| i)
    }

    pub fn has(&self, app: App) -> bool {
        self.install(app).is_some()
    }

    /// Where "Get" goes: the app's website.
    pub fn get_command(&self, app: App, os: TargetOs) -> OsCommand {
        open_url(app.homepage(), os)
    }
}

/// The Amazynk Discord, from the rail's Discord button: Amazynk's own link, which sends on to
/// the current invite (`source=spacebooster` says where people came from).
pub const DISCORD: &str = "https://amazynk.com/discord/?source=spacebooster";

/// The command that opens `url` in the browser.
pub fn open_url(url: &str, os: TargetOs) -> OsCommand {
    match os {
        TargetOs::Linux => OsCommand::new("xdg-open", &[url]),
        TargetOs::MacOs => OsCommand::new("open", &[url]),
        TargetOs::Windows => OsCommand::new("rundll32", &["url.dll,FileProtocolHandler", url]),
    }
}

/// Look for every app (once, on a helper thread).
pub fn detect(runner: &dyn Runner, layout: &Layout) -> Family {
    Family { installed: APPS.into_iter().filter_map(|a| find(a, runner, layout).map(|i| (a, i))).collect() }
}

fn file(p: &Path) -> Option<String> {
    p.is_file().then(|| p.display().to_string())
}

/// One app: on the search path, a Flatpak, or the usual install places.
pub fn find(app: App, runner: &dyn Runner, layout: &Layout) -> Option<Install> {
    if runner.has_program(app.bin()) {
        return Some(Install::Program(app.bin().into()));
    }
    let id = app.id();
    let name = app.name();
    let home = &layout.home;
    match layout.os {
        TargetOs::Linux => {
            let flatpak = app.flatpak_id();
            let exports = [
                layout.xdg_data.join("flatpak/exports/bin").join(flatpak),
                layout.sys("var/lib/flatpak/exports/bin").join(flatpak),
            ];
            exports.iter().any(|p| p.exists()).then(|| Install::Flatpak(flatpak.into()))
        }
        TargetOs::MacOs => {
            let bundle = format!("{name}.app");
            [home.join("Applications").join(&bundle), layout.sys("Applications").join(&bundle)]
                .into_iter()
                .find(|p| p.is_dir())
                .map(Install::Bundle)
        }
        TargetOs::Windows => {
            let exe = format!("{id}.exe");
            let mut candidates = vec![layout.local_app_data.join("Programs").join(name).join(&exe)];
            candidates.extend(layout.program_files.iter().map(|p| p.join(name).join(&exe)));
            candidates.iter().find_map(|p| file(p)).map(Install::Program)
        }
    }
}

#[cfg(test)]
mod tests {
    use spacebooster_core::find::FakeRunner;

    use super::*;

    #[test]
    fn files_go_to_the_app_that_fits() {
        assert_eq!(for_file(Path::new("/a/scan.PDF"), FileType::Document), Some((App::Pagebara, Verb::Read)));
        assert_eq!(for_file(Path::new("/a/film.mkv"), FileType::Video), Some((App::Specular, Verb::Watch)));
        assert_eq!(for_file(Path::new("/a/song.flac"), FileType::Audio), Some((App::Specular, Verb::Play)));
        assert_eq!(for_file(Path::new("/a/notes.docx"), FileType::Document), None);
        assert_eq!(for_file(Path::new("/a/disk.dmg"), FileType::DiskImage), None);
    }

    #[test]
    fn finds_installs_and_builds_commands() {
        let root = tempfile::tempdir().unwrap();
        let l = Layout::fake(TargetOs::MacOs, root.path());
        let r = FakeRunner::new();
        let none = detect(&r, &l);
        assert!(!none.has(App::Pagebara));
        assert_eq!(none.get_command(App::Zynk, TargetOs::MacOs).display(), "open https://zynk.it");

        let bundle = l.sys("Applications/Pagebara.app");
        std::fs::create_dir_all(&bundle).unwrap();
        let fam = detect(&r, &l);
        let pb = fam.install(App::Pagebara).unwrap();
        assert_eq!(pb, &Install::Bundle(bundle.clone()));
        assert_eq!(
            pb.open(Some(Path::new("/x/a.pdf"))).args,
            ["-a".to_string(), bundle.display().to_string(), "/x/a.pdf".to_string()]
        );

        // On the search path.
        let r = FakeRunner::new().with_program("zynk");
        let fam = detect(&r, &l);
        assert_eq!(fam.install(App::Zynk), Some(&Install::Program("zynk".into())));
        assert_eq!(fam.get_command(App::Zynk, TargetOs::MacOs).display(), "open https://zynk.it");
        assert_eq!(Install::Flatpak("app.x.X".into()).open(None).display(), "flatpak run app.x.X");
    }

    #[test]
    fn buttons_say_get_until_installed() {
        assert_eq!(button(App::Specular, Verb::Watch, true), "Watch in Specular");
        assert_eq!(button(App::Specular, Verb::Watch, false), "Get Specular");
    }
}
