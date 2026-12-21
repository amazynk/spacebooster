//! One desktop notification, through the [`Runner`], with an "Open Spacebooster" button.
//!
//! - Linux: `notify-send` (its `--action … --wait` reports the click, and the app is started
//!   then); without it, the notification service over `gdbus` (no button, the Flatpak case).
//! - macOS: `terminal-notifier` when installed (a click runs the app), else `AppleScript`'s
//!   `display notification`.
//! - Windows: a toast from PowerShell whose click opens `spacebooster:summary`, the URL scheme
//!   the installer registers.

use std::fmt::Write as _;

use super::APP_ID;
use crate::find::{
    TargetOs,
    model::OsCommand,
    runner::{Runner, command_line},
};

/// The URL scheme the Windows installer registers to open the app on its summary.
pub const SUMMARY_URL: &str = "spacebooster:summary";

/// Show `title` and `body`; a click on `action` (where the system has buttons) launches `open`.
pub fn send(
    runner: &dyn Runner,
    os: TargetOs,
    title: &str,
    body: &str,
    action: &str,
    open: &OsCommand,
) -> Result<(), String> {
    match os {
        TargetOs::Linux => linux(runner, title, body, action, open),
        TargetOs::MacOs => macos(runner, title, body, open),
        TargetOs::Windows => {
            let script = toast_script(title, body, action);
            let cmd = OsCommand::new(
                "powershell",
                &[
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-EncodedCommand",
                    &encode_powershell(&script),
                ],
            );
            checked(runner, &cmd)
        }
    }
}

fn linux(runner: &dyn Runner, title: &str, body: &str, action: &str, open: &OsCommand) -> Result<(), String> {
    let app_name = "--app-name=Spacebooster";
    let icon = format!("--icon={APP_ID}");
    if runner.has_program("notify-send") {
        let with_button = OsCommand::new(
            "notify-send",
            &[app_name, &icon, &format!("--action=open={action}"), "--wait", "--", title, body],
        );
        match runner.run(&with_button) {
            Ok(out) if out.success() => {
                if out.stdout.trim() == "open" {
                    return runner.launch(open).map_err(|e| e.to_string());
                }
                return Ok(());
            }
            // An older notify-send without actions: the plain notification.
            _ => {
                return checked(
                    runner,
                    &OsCommand::new("notify-send", &[app_name, &icon, "--", title, body]),
                );
            }
        }
    }
    if runner.has_program("gdbus") {
        let cmd = OsCommand::new(
            "gdbus",
            &[
                "call",
                "--session",
                "--dest=org.freedesktop.Notifications",
                "--object-path=/org/freedesktop/Notifications",
                "--method=org.freedesktop.Notifications.Notify",
                "Spacebooster",
                "0",
                APP_ID,
                title,
                body,
                "[]",
                "{}",
                "-1",
            ],
        );
        return checked(runner, &cmd);
    }
    Err("no notification service (notify-send or gdbus) found".into())
}

fn macos(runner: &dyn Runner, title: &str, body: &str, open: &OsCommand) -> Result<(), String> {
    if runner.has_program("terminal-notifier") {
        let cmd = OsCommand::new(
            "terminal-notifier",
            &["-title", title, "-message", body, "-group", APP_ID, "-execute", &shell_line(open)],
        );
        return checked(runner, &cmd);
    }
    let script =
        format!("display notification {} with title {}", applescript_string(body), applescript_string(title));
    checked(runner, &OsCommand::new("osascript", &["-e", &script]))
}

fn checked(runner: &dyn Runner, cmd: &OsCommand) -> Result<(), String> {
    let out = runner.run(cmd).map_err(|e| e.to_string())?;
    if out.success() { Ok(()) } else { Err(format!("{} failed: {}", command_line(cmd), out.stderr.trim())) }
}

/// An `AppleScript` string literal.
fn applescript_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `cmd` as one POSIX shell line, every word single-quoted.
pub fn shell_line(cmd: &OsCommand) -> String {
    std::iter::once(&cmd.program)
        .chain(&cmd.args)
        .map(|w| format!("'{}'", w.replace('\'', r"'\''")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The PowerShell that shows the toast under the app's `AppUserModelID` (set on the Start menu
/// shortcut by the installer).
fn toast_script(title: &str, body: &str, action: &str) -> String {
    let xml = format!(
        "<toast activationType=\"protocol\" launch=\"{SUMMARY_URL}\"><visual><binding template=\"ToastGeneric\">\
         <text>{}</text><text>{}</text></binding></visual><actions><action content=\"{}\" \
         activationType=\"protocol\" arguments=\"{SUMMARY_URL}\"/></actions></toast>",
        xml_escape(title),
        xml_escape(body),
        xml_escape(action)
    );
    // Single-quoted PowerShell strings only need their quotes doubled.
    let xml = xml.replace('\'', "''");
    let mut s = String::new();
    s.push_str("$ErrorActionPreference = 'Stop'\n");
    s.push_str(
        "[void][Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]\n",
    );
    s.push_str(
        "[void][Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom, ContentType = WindowsRuntime]\n",
    );
    s.push_str("$x = New-Object Windows.Data.Xml.Dom.XmlDocument\n");
    let _ = writeln!(s, "$x.LoadXml('{xml}')");
    let _ = writeln!(
        s,
        "[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{APP_ID}').Show([Windows.UI.Notifications.ToastNotification]::new($x))"
    );
    s
}

/// PowerShell's `-EncodedCommand`: base64 of the script in UTF-16LE, so no quoting can break it.
fn encode_powershell(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64(&bytes)
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(ABC[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::{FakeRunner, runner::CmdOutput};

    fn open() -> OsCommand {
        OsCommand::new("/usr/bin/spacebooster", &["app", "--summary"])
    }

    #[test]
    fn linux_click_opens_the_app() {
        let line = "notify-send --app-name=Spacebooster --icon=com.amazynk.Spacebooster \
                    --action=open=Open Spacebooster --wait -- / is almost full Only 1 GB free.";
        let r = FakeRunner::new()
            .respond(line, CmdOutput::ok("open\n"))
            .respond("/usr/bin/spacebooster app --summary", CmdOutput::ok(""));
        send(&r, TargetOs::Linux, "/ is almost full", "Only 1 GB free.", "Open Spacebooster", &open())
            .unwrap();
        let lines = r.call_lines();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[1], "/usr/bin/spacebooster app --summary");
    }

    #[test]
    fn linux_falls_back_to_plain_and_to_gdbus() {
        // notify-send without actions answers with an error: the plain notification follows.
        let r = FakeRunner::new().with_program("notify-send").respond(
            "notify-send --app-name=Spacebooster --icon=com.amazynk.Spacebooster -- T B",
            CmdOutput::ok(""),
        );
        send(&r, TargetOs::Linux, "T", "B", "Open", &open()).unwrap();
        assert_eq!(r.call_lines().len(), 2);
        let r = FakeRunner::new().with_program("gdbus");
        assert!(send(&r, TargetOs::Linux, "T", "B", "Open", &open()).is_err(), "unscripted gdbus fails");
        assert!(r.call_lines()[0].starts_with("gdbus call --session --dest=org.freedesktop.Notifications"));
        assert!(send(&FakeRunner::new(), TargetOs::Linux, "T", "B", "Open", &open()).is_err());
    }

    #[test]
    fn macos_and_windows_commands() {
        let r = FakeRunner::new();
        let _ = send(&r, TargetOs::MacOs, "Say \"hi\"", "B", "Open", &open());
        assert_eq!(r.call_lines()[0], r#"osascript -e display notification "B" with title "Say \"hi\"""#);
        let r = FakeRunner::new().with_program("terminal-notifier");
        let _ = send(&r, TargetOs::MacOs, "T", "B", "Open", &open());
        assert!(r.call_lines()[0].ends_with("-execute '/usr/bin/spacebooster' 'app' '--summary'"));
        let r = FakeRunner::new();
        let _ = send(&r, TargetOs::Windows, "Disk <C:> 'full'", "B & C", "Open", &open());
        let call = &r.calls()[0];
        assert_eq!(call.program, "powershell");
        assert_eq!(call.args[4], "-EncodedCommand");
        let script = toast_script("Disk <C:> 'full'", "B & C", "Open");
        assert!(script.contains("<text>Disk &lt;C:&gt; &apos;full&apos;</text>"), "{script}");
        assert!(script.contains("<text>B &amp; C</text>"));
        assert!(script.contains("launch=\"spacebooster:summary\""));
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        // "a" in UTF-16LE.
        assert_eq!(encode_powershell("a"), "YQA=");
    }
}
