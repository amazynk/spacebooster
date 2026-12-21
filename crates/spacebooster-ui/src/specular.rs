//! Similar photos and bursts are Specular's job (the family's image viewer, whose gallery has
//! "Similar shots"); Spacebooster only finds exact copies. This finds an installed Specular to
//! open a photos folder in, through the engine's [`Runner`] and the paths of a [`Layout`], so
//! tests never start it.
//!
//! Specular has no command-line switch to open straight into Similar shots yet, so the app says
//! where to find it (the View menu).

use std::path::{Path, PathBuf};

use spacebooster_core::find::{Layout, TargetOs, model::OsCommand, runner::Runner};

/// Specular's Flatpak and desktop id.
pub const FLATPAK_ID: &str = "app.specular.Specular";
/// Where "Get Specular" goes.
pub const HOMEPAGE: &str = "https://amazynk.com/specular";

/// How to start Specular, when it's installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Specular {
    /// An executable (on the search path, or a full path); the folder is its argument.
    Program(String),
    /// The Flatpak.
    Flatpak,
    /// A macOS bundle, opened with `open -a`.
    Bundle(PathBuf),
}

impl Specular {
    /// The command that opens `folder` in Specular.
    pub fn open_folder(&self, folder: &Path) -> OsCommand {
        let f = folder.display().to_string();
        match self {
            Specular::Program(p) => OsCommand::new(p, &[&f]),
            Specular::Flatpak => OsCommand::new("flatpak", &["run", FLATPAK_ID, &f]),
            Specular::Bundle(app) => OsCommand::new("open", &["-a", &app.display().to_string(), &f]),
        }
    }
}

/// What this system has: Specular, when it's installed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Handoff {
    pub specular: Option<Specular>,
}

impl Handoff {
    /// "Get Specular": its homepage opens in the browser.
    pub fn get_command(&self, os: TargetOs) -> OsCommand {
        match os {
            TargetOs::Linux => OsCommand::new("xdg-open", &[HOMEPAGE]),
            TargetOs::MacOs => OsCommand::new("open", &[HOMEPAGE]),
            TargetOs::Windows => OsCommand::new("rundll32", &["url.dll,FileProtocolHandler", HOMEPAGE]),
        }
    }
}

/// Look for Specular: on the search path, as a Flatpak, as a macOS bundle, and where its
/// Windows installer puts it.
pub fn detect(runner: &dyn Runner, layout: &Layout) -> Handoff {
    Handoff { specular: find_specular(runner, layout) }
}

fn file(p: &Path) -> Option<String> {
    p.is_file().then(|| p.display().to_string())
}

fn find_specular(runner: &dyn Runner, layout: &Layout) -> Option<Specular> {
    if runner.has_program("specular") {
        return Some(Specular::Program("specular".into()));
    }
    let home = &layout.home;
    match layout.os {
        TargetOs::Linux => {
            let exports = [
                layout.xdg_data.join("flatpak/exports/bin").join(FLATPAK_ID),
                layout.sys("var/lib/flatpak/exports/bin").join(FLATPAK_ID),
            ];
            exports.iter().any(|p| p.exists()).then_some(Specular::Flatpak)
        }
        TargetOs::MacOs => [home.join("Applications/Specular.app"), layout.sys("Applications/Specular.app")]
            .into_iter()
            .find(|p| p.is_dir())
            .map(Specular::Bundle),
        TargetOs::Windows => {
            let mut candidates = vec![layout.local_app_data.join("Programs/Specular/specular.exe")];
            candidates.extend(layout.program_files.iter().map(|p| p.join("Specular/specular.exe")));
            candidates.iter().find_map(|p| file(p)).map(Specular::Program)
        }
    }
}

/// Folders worth offering for "similar photos": Pictures first, then the other places photos
/// pile up, the ones that exist.
pub fn photo_folders(layout: &Layout) -> Vec<PathBuf> {
    let mut out = vec![layout.pictures.clone()];
    for p in [&layout.desktop, &layout.downloads, &layout.documents] {
        if p.is_dir() && !out.contains(p) {
            out.push(p.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use spacebooster_core::find::FakeRunner;

    use super::*;

    fn touch(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"").unwrap();
    }

    #[test]
    fn on_the_path_wins() {
        let root = tempfile::tempdir().unwrap();
        let l = Layout::fake(TargetOs::Linux, root.path());
        let r = FakeRunner::new().with_program("specular");
        let h = detect(&r, &l);
        assert_eq!(h.specular, Some(Specular::Program("specular".into())));
        assert_eq!(h.specular.unwrap().open_folder(&l.pictures).program, "specular");
    }

    #[test]
    fn flatpak_installs_on_linux() {
        let root = tempfile::tempdir().unwrap();
        let l = Layout::fake(TargetOs::Linux, root.path());
        let r = FakeRunner::new();
        let none = detect(&r, &l);
        assert_eq!(none, Handoff::default());
        assert_eq!(none.get_command(TargetOs::Linux).display(), "xdg-open https://amazynk.com/specular");

        touch(&l.sys("var/lib/flatpak/exports/bin").join(FLATPAK_ID));
        let h = detect(&r, &l);
        assert_eq!(h.specular, Some(Specular::Flatpak));
        assert_eq!(
            h.specular.unwrap().open_folder(Path::new("/home/a/Pictures")).display(),
            "flatpak run app.specular.Specular /home/a/Pictures"
        );
    }

    #[test]
    fn macos_bundles_and_windows_installs() {
        let root = tempfile::tempdir().unwrap();
        let m = Layout::fake(TargetOs::MacOs, root.path());
        let app = m.home.join("Applications/Specular.app");
        std::fs::create_dir_all(&app).unwrap();
        let h = detect(&FakeRunner::new(), &m);
        let cmd = h.specular.unwrap().open_folder(&m.pictures);
        assert_eq!(cmd.program, "open");
        assert_eq!(cmd.args[..2], ["-a".to_string(), app.display().to_string()]);

        let w = Layout::fake(TargetOs::Windows, root.path());
        let exe = w.program_files[0].join("Specular/specular.exe");
        touch(&exe);
        let h = detect(&FakeRunner::new(), &w);
        assert_eq!(h.specular, Some(Specular::Program(exe.display().to_string())));
        assert_eq!(h.get_command(TargetOs::Windows).program, "rundll32");
    }

    #[test]
    fn photo_folders_start_with_pictures() {
        let root = tempfile::tempdir().unwrap();
        let l = Layout::fake(TargetOs::Linux, root.path());
        std::fs::create_dir_all(&l.downloads).unwrap();
        assert_eq!(photo_folders(&l), [l.pictures.clone(), l.downloads.clone()]);
    }
}
