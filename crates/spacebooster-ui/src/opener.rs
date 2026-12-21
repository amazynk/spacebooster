//! "Show in file manager" and "Open", through the engine's [`Runner`], so tests and the demo
//! (which use a fake runner) never start anything on the real system.
//!
//! Pictures open in Specular, the family's image viewer, when it is installed; everything else
//! (and pictures without Specular) opens with the system's handler.

use std::{fmt::Write as _, path::Path};

use spacebooster_core::find::{
    TargetOs,
    model::{FileType, OsCommand, file_type_of},
    runner::Runner,
};

/// Show `path` selected in the file manager.
pub fn reveal(runner: &dyn Runner, os: TargetOs, path: &Path) -> Result<(), String> {
    let p = path.display().to_string();
    let cmd = match os {
        TargetOs::Windows => OsCommand::new("explorer", &[&format!("/select,{p}")]),
        TargetOs::MacOs => OsCommand::new("open", &["-R", &p]),
        TargetOs::Linux => {
            if runner.has_program("dbus-send") {
                // The freedesktop file manager interface selects the item, as Files, Dolphin
                // and Nemo implement it.
                let uri = file_uri(path);
                OsCommand::new(
                    "dbus-send",
                    &[
                        "--session",
                        "--dest=org.freedesktop.FileManager1",
                        "--type=method_call",
                        "/org/freedesktop/FileManager1",
                        "org.freedesktop.FileManager1.ShowItems",
                        &format!("array:string:{uri}"),
                        "string:",
                    ],
                )
            } else {
                let folder = path.parent().unwrap_or(path).display().to_string();
                OsCommand::new("xdg-open", &[&folder])
            }
        }
    };
    runner.launch(&cmd).map_err(|e| e.to_string())
}

/// Open `path` with Specular (pictures, when installed) or the system's handler.
pub fn open(
    runner: &dyn Runner,
    os: TargetOs,
    specular_app: Option<&Path>,
    path: &Path,
) -> Result<(), String> {
    let p = path.display().to_string();
    let picture = file_type_of(path) == FileType::Picture;
    let cmd = if picture && runner.has_program("specular") {
        OsCommand::new("specular", &[&p])
    } else if picture && os == TargetOs::MacOs && specular_app.is_some_and(Path::exists) {
        OsCommand::new("open", &["-a", "Specular", &p])
    } else {
        match os {
            TargetOs::Windows => OsCommand::new("explorer", &[&p]),
            TargetOs::MacOs => OsCommand::new("open", &[&p]),
            TargetOs::Linux => OsCommand::new("xdg-open", &[&p]),
        }
    };
    runner.launch(&cmd).map_err(|e| e.to_string())
}

/// `file://` URI with the characters a URI can't hold percent-encoded.
fn file_uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use spacebooster_core::find::FakeRunner;

    use super::*;

    #[test]
    fn commands_per_system() {
        let r = FakeRunner::new();
        // The fake records the command and answers that it isn't scripted.
        let _ = reveal(&r, TargetOs::MacOs, Path::new("/Users/a/x.mov"));
        // The fake records the command and answers that it isn't scripted.
        let _ = reveal(&r, TargetOs::Windows, Path::new("C:\\x.mov"));
        // The fake records the command and answers that it isn't scripted.
        let _ = reveal(&r, TargetOs::Linux, Path::new("/home/a/My File.mov"));
        // The fake records the command and answers that it isn't scripted.
        let _ = open(&r, TargetOs::Linux, None, Path::new("/home/a/doc.pdf"));
        // The fake records the command and answers that it isn't scripted.
        let _ = open(&r, TargetOs::Linux, None, Path::new("/home/a/photo.jpg"));
        let lines = r.call_lines();
        assert_eq!(lines[0], "open -R /Users/a/x.mov");
        assert_eq!(lines[1], "explorer /select,C:\\x.mov");
        assert_eq!(lines[2], "xdg-open /home/a");
        assert_eq!(lines[3], "xdg-open /home/a/doc.pdf");
        assert_eq!(lines[4], "xdg-open /home/a/photo.jpg");

        let r = FakeRunner::new().with_program("specular").with_program("dbus-send");
        // The fake records the command and answers that it isn't scripted.
        let _ = open(&r, TargetOs::Linux, None, Path::new("/home/a/photo.jpg"));
        // The fake records the command and answers that it isn't scripted.
        let _ = reveal(&r, TargetOs::Linux, Path::new("/home/a/My File.mov"));
        let lines = r.call_lines();
        assert_eq!(lines[0], "specular /home/a/photo.jpg");
        assert!(lines[1].contains("array:string:file:///home/a/My%20File.mov"), "{}", lines[1]);
    }
}
