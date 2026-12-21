//! System junk per OS.
//!
//! What the user's own rights allow (Temp, caches, logs, crash dumps) moves to quarantine.
//! What only the OS may do (package caches, the journal, Windows Update cleanup, Windows.old,
//! snap and Flatpak) is an [`OsCommand`] through the runner: marked as irreversible, never
//! ticked, and explained when it needs administrator rights the engine doesn't have.

use std::path::{Path, PathBuf};

use super::{
    app_caches,
    engine::Scan,
    fsinfo,
    layout::TargetOs,
    model::{
        Action, FileType, Finding, FindingKind, Group, Icon, Msg, OsCommand, PreviewKind, RiskLevel, Section,
        UsedSource,
    },
};

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    match scan.os() {
        TargetOs::Windows => windows(scan, emit),
        TargetOs::MacOs => macos(scan, emit),
        TargetOs::Linux => linux(scan, emit),
    }
}

fn group(id: &str, icon: Icon, msg: &str) -> Group {
    Group::new(id, Section::System, icon, Msg::new(format!("{msg}-title")), Msg::new(format!("{msg}-why")))
}

/// Time Machine's local snapshots ("System Data" on macOS): one per snapshot, removed with
/// `tmutil deletelocalsnapshots`, which can't be undone. macOS doesn't say how big each is.
fn snapshots(scan: &Scan<'_>) -> Group {
    let mut g = group("system.mac.snapshots", Icon::Clock, "mac-snapshots");
    let Ok(out) = scan.runner().run(&OsCommand::new("tmutil", &["listlocalsnapshots", "/"])) else {
        return g;
    };
    if !out.success() {
        return g;
    }
    for line in out.stdout.lines() {
        // "com.apple.TimeMachine.2026-11-20-101112.local"
        let Some(date) =
            line.trim().strip_prefix("com.apple.TimeMachine.").and_then(|s| s.strip_suffix(".local"))
        else {
            continue;
        };
        let made = chrono::NaiveDateTime::parse_from_str(date, "%Y-%m-%d-%H%M%S")
            .ok()
            .map(|d| d.and_utc().timestamp());
        let f = Finding::new(
            &g.id,
            std::path::PathBuf::from(line.trim()),
            0,
            FindingKind::SystemCleanup,
            FileType::Other,
            RiskLevel::Moderate,
            Action::OsCommand { command: OsCommand::new("tmutil", &["deletelocalsnapshots", date]) },
        )
        .label(Msg::new("mac-snapshot").text("date", date))
        .used(made, UsedSource::Changed)
        .estimated()
        .personal(false);
        g.items.push(f);
    }
    g
}

/// The children of `dir` not changed for `min_age_days`, as one "contents" finding.
fn contents(
    scan: &Scan<'_>,
    group_id: &str,
    dir: &Path,
    risk: RiskLevel,
    min_age_days: Option<u32>,
) -> Option<Finding> {
    if fsinfo::lstat(dir).is_none_or(|s| !s.is_dir) {
        return None;
    }
    let cutoff = min_age_days.map(|d| scan.ctx.now - fsinfo::days(u64::from(d)));
    let mut size = 0;
    let mut newest: Option<i64> = None;
    for child in fsinfo::children(dir) {
        if scan.cancelled() {
            break;
        }
        let u = fsinfo::usage(&child, scan.os(), scan.cancel);
        if let Some(c) = cutoff
            && u.newest_mtime.is_none_or(|m| m >= c)
        {
            continue;
        }
        size += u.bytes;
        newest = newest.max(u.newest_used);
    }
    let mut f = Finding::new(
        group_id,
        dir.to_path_buf(),
        size,
        FindingKind::FolderContents,
        FileType::Folder,
        risk,
        Action::Quarantine { contents_only: true, min_age_days },
    )
    .last_used(newest)
    .personal(false);
    f.preview = PreviewKind::Folder;
    Some(f)
}

/// A single file or folder moved to quarantine as a whole.
fn whole(scan: &Scan<'_>, group_id: &str, path: &Path, risk: RiskLevel) -> Option<Finding> {
    let st = fsinfo::lstat(path)?;
    let u = fsinfo::usage(path, scan.os(), scan.cancel);
    let (kind, ft) = if st.is_dir {
        (FindingKind::Folder, FileType::Folder)
    } else {
        (FindingKind::File, FileType::Other)
    };
    Some(
        Finding::new(group_id, path.to_path_buf(), u.bytes, kind, ft, risk, Action::quarantine())
            .last_used(u.newest_used)
            .personal(false),
    )
}

/// An OS cleanup finding; `measure` is the folder whose size it frees (estimate).
fn os_cleanup(group_id: &str, path: PathBuf, size: u64, risk: RiskLevel, command: OsCommand) -> Finding {
    Finding::new(
        group_id,
        path,
        size,
        FindingKind::SystemCleanup,
        FileType::Other,
        risk,
        Action::OsCommand { command },
    )
    .estimated()
    .personal(false)
    .note(Msg::new("cannot-undo"))
}

/// Mark a finding that needs administrator rights the engine doesn't have.
fn admin_only(mut f: Finding, scan: &Scan<'_>) -> Finding {
    if !scan.elevated {
        f.recommended = false;
        f.note = Some(Msg::new("needs-admin"));
    }
    f
}

// ───────────────────────────── Windows ─────────────────────────────

fn windows(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let l = scan.layout();

    let mut temp = group("system.win.temp", Icon::Temp, "win-temp");
    if let Some(f) = contents(scan, &temp.id, &l.temp, RiskLevel::Safe, Some(1)) {
        temp.items.push(f.recommended(true));
    }
    if let Some(f) = contents(scan, &temp.id, &l.windir.join("Temp"), RiskLevel::Safe, Some(1)) {
        temp.items.push(admin_only(f.recommended(scan.elevated), scan));
    }
    emit(temp);

    let mut dumps = group("system.win.crash-dumps", Icon::CrashReport, "win-crash-dumps");
    if let Some(f) = contents(scan, &dumps.id, &l.local_app_data.join("CrashDumps"), RiskLevel::Safe, None) {
        dumps.items.push(f.recommended(true));
    }
    if let Some(f) = contents(scan, &dumps.id, &l.windir.join("Minidump"), RiskLevel::Safe, None) {
        dumps.items.push(admin_only(f.recommended(scan.elevated), scan));
    }
    if let Some(f) = whole(scan, &dumps.id, &l.windir.join("MEMORY.DMP"), RiskLevel::Safe) {
        dumps.items.push(admin_only(f.recommended(scan.elevated), scan));
    }
    emit(dumps);

    let mut thumbs = group("system.win.thumbnails", Icon::Thumbnail, "win-thumbnails");
    for f in fsinfo::children(&l.local_app_data.join("Microsoft/Windows/Explorer")) {
        let name = fsinfo::name_of(&f).to_lowercase();
        if (name.starts_with("thumbcache_") || name.starts_with("iconcache_"))
            && fsinfo::has_ext(&name, "db")
            && let Some(fd) = whole(scan, &thumbs.id, &f, RiskLevel::Safe)
        {
            thumbs.items.push(fd.recommended(true).note(Msg::new("in-use-skip")));
        }
    }
    emit(thumbs);

    let mut wer = group("system.win.error-reports", Icon::CrashReport, "win-error-reports");
    for sub in ["ReportArchive", "ReportQueue"] {
        if let Some(f) = contents(
            scan,
            &wer.id,
            &l.local_app_data.join("Microsoft/Windows/WER").join(sub),
            RiskLevel::Safe,
            None,
        ) {
            wer.items.push(f.recommended(true));
        }
        if let Some(f) = contents(
            scan,
            &wer.id,
            &l.program_data.join("Microsoft/Windows/WER").join(sub),
            RiskLevel::Safe,
            None,
        ) {
            wer.items.push(admin_only(f.recommended(scan.elevated), scan));
        }
    }
    emit(wer);

    windows_os_cleanups(scan, emit);
}

/// Cleanups only Windows' own tools may do (administrator rights, can't be undone).
fn windows_os_cleanups(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let l = scan.layout();
    // Delivery Optimization: Windows' own cmdlet clears it (admin).
    let mut dopt = group("system.win.delivery-optimization", Icon::Update, "win-delivery-optimization");
    let do_cache = l
        .windir
        .join("ServiceProfiles/NetworkService/AppData/Local/Microsoft/Windows/DeliveryOptimization/Cache");
    if do_cache.is_dir() {
        let size = fsinfo::usage(&do_cache, scan.os(), scan.cancel).bytes;
        dopt.items.push(os_cleanup(
            &dopt.id,
            do_cache,
            size,
            RiskLevel::Safe,
            OsCommand::new(
                "powershell.exe",
                &["-NoProfile", "-Command", "Delete-DeliveryOptimizationCache -Force"],
            )
            .elevated(),
        ));
    }
    emit(dopt);

    // Windows Update component cleanup: DISM only (admin). The size isn't known in advance.
    let mut wu = group("system.win.update-cleanup", Icon::Update, "win-update-cleanup");
    let winsxs = l.windir.join("WinSxS");
    if winsxs.is_dir() {
        wu.items.push(
            os_cleanup(
                &wu.id,
                winsxs,
                0,
                RiskLevel::Low,
                OsCommand::new("dism.exe", &["/Online", "/Cleanup-Image", "/StartComponentCleanup"])
                    .elevated(),
            )
            .note(Msg::new("size-unknown")),
        );
    }
    if !scan.elevated {
        wu = wu.notice(Msg::new("needs-admin"));
    }
    emit(wu);

    // Windows.old: only through Disk Cleanup (admin); afterwards there's no going back.
    let mut old = group("system.win.windows-old", Icon::Update, "win-windows-old");
    let wold = l.sys_root.join("Windows.old");
    if wold.is_dir() {
        let size = fsinfo::usage(&wold, scan.os(), scan.cancel).bytes;
        old.items.push(os_cleanup(
            &old.id,
            wold,
            size,
            RiskLevel::High,
            OsCommand::new("cleanmgr.exe", &["/AUTOCLEAN"]).elevated(),
        ));
    }
    if !scan.elevated {
        old = old.notice(Msg::new("needs-admin"));
    }
    emit(old);
}

// ───────────────────────────── macOS ─────────────────────────────

/// Caches the user's session depends on (iCloud sync state, in-flight downloads, Family).
const MAC_CACHE_KEEP: &[&str] = &[
    "cloudkit",
    "com.apple.bird",
    "com.apple.cloudkit",
    "com.apple.nsurlsessiond",
    "familycircle",
    "com.apple.findmy.fmipcore",
    "com.apple.homed",
    "com.apple.akd",
];

fn macos(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let l = scan.layout();
    let mut claimed = app_caches::claimed(l);
    // Developer mode lists these in its own groups (pip, JetBrains, simulator logs…).
    if scan.opts.developer_source.is_some() && scan.opts.wants(Section::Developer) {
        claimed.extend(super::developer::claimed(l));
    }

    let mut caches = group("system.mac.user-caches", Icon::Temp, "mac-user-caches");
    for child in fsinfo::children(&l.library("Caches")) {
        let name = fsinfo::name_of(&child).to_lowercase();
        if MAC_CACHE_KEEP.contains(&name.as_str()) || claimed.iter().any(|c| c.starts_with(&child)) {
            continue;
        }
        let Some(st) = fsinfo::lstat(&child) else { continue };
        let f = if st.is_dir {
            contents(scan, &caches.id, &child, RiskLevel::Safe, None)
        } else {
            whole(scan, &caches.id, &child, RiskLevel::Safe)
        };
        if let Some(f) = f {
            caches.items.push(f.recommended(true));
        }
    }
    emit(caches);

    let mut logs = group("system.mac.logs", Icon::Logs, "mac-logs");
    for child in fsinfo::children(&l.library("Logs")) {
        if claimed.iter().any(|c| c.starts_with(&child)) {
            continue;
        }
        let Some(st) = fsinfo::lstat(&child) else { continue };
        let f = if st.is_dir {
            contents(scan, &logs.id, &child, RiskLevel::Safe, None)
        } else {
            whole(scan, &logs.id, &child, RiskLevel::Safe)
        };
        if let Some(f) = f {
            logs.items.push(f.recommended(true));
        }
    }
    emit(logs);

    emit(snapshots(scan));

    let mut installers = group("system.mac.installers", Icon::Installer, "mac-installers");
    for app in fsinfo::children(&l.sys("Applications")) {
        let name = fsinfo::name_of(&app);
        if (name.starts_with("Install macOS") || name.starts_with("Install OS X"))
            && fsinfo::has_ext(&name, "app")
            && let Some(mut f) = whole(scan, &installers.id, &app, RiskLevel::Low)
        {
            f.kind = FindingKind::App;
            f.file_type = FileType::Installer;
            f.preview = PreviewKind::App;
            installers
                .items
                .push(f.label(Msg::new("cache-of-app").text("app", name.trim_end_matches(".app"))));
        }
    }
    emit(installers);

    let mut mail = group("system.mac.mail-downloads", Icon::Mail, "mac-mail-downloads");
    for dir in
        [l.library("Containers/com.apple.mail/Data/Library/Mail Downloads"), l.library("Mail Downloads")]
    {
        if let Some(f) = contents(scan, &mail.id, &dir, RiskLevel::Low, None) {
            mail.items.push(f.personal(true));
        }
    }
    emit(mail);
}

// ───────────────────────────── Linux ─────────────────────────────

fn linux(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let l = scan.layout();
    let runner = scan.runner();

    let mut thumbs = group("system.linux.thumbnails", Icon::Thumbnail, "linux-thumbnails");
    if let Some(f) = contents(scan, &thumbs.id, &l.xdg_cache.join("thumbnails"), RiskLevel::Safe, None) {
        thumbs.items.push(f.recommended(true));
    }
    emit(thumbs);

    // Package caches: through the package manager, as root.
    let pkg = [
        ("system.linux.apt", "linux-apt", "var/cache/apt/archives", "apt-get", vec!["clean"]),
        ("system.linux.dnf", "linux-dnf", "var/cache/dnf", "dnf", vec!["clean", "packages"]),
        ("system.linux.dnf5", "linux-dnf", "var/cache/libdnf5", "dnf", vec!["clean", "packages"]),
    ];
    for (id, msg, dir, program, args) in pkg {
        let path = l.sys(dir);
        if !path.is_dir() || !runner.has_program(program) {
            continue;
        }
        let mut g = group(id, Icon::Package, msg);
        let size = fsinfo::usage(&path, scan.os(), scan.cancel).bytes;
        g.items.push(os_cleanup(
            &g.id,
            path,
            size,
            RiskLevel::Safe,
            OsCommand::new(program, &args).elevated(),
        ));
        emit(g);
    }
    let pacman = l.sys("var/cache/pacman/pkg");
    if pacman.is_dir() && runner.has_program("pacman") {
        let mut g = group("system.linux.pacman", Icon::Package, "linux-pacman");
        let size = fsinfo::usage(&pacman, scan.os(), scan.cancel).bytes;
        let cmd = if runner.has_program("paccache") {
            OsCommand::new("paccache", &["-rk2"])
        } else {
            OsCommand::new("pacman", &["-Sc", "--noconfirm"])
        };
        g.items.push(os_cleanup(&g.id, pacman, size, RiskLevel::Safe, cmd.elevated()));
        emit(g);
    }

    if runner.has_program("snap") {
        emit(snap_revisions(scan));
    }
    if runner.has_program("flatpak") {
        emit(flatpak_unused(scan));
    }
    if runner.has_program("journalctl")
        && let Some(g) = journal(scan)
    {
        emit(g);
    }
}

/// `snap list --all`: disabled revisions are the old ones snap keeps for rollback.
fn snap_revisions(scan: &Scan<'_>) -> Group {
    let l = scan.layout();
    let mut g = group("system.linux.snap", Icon::Package, "linux-snap");
    let Ok(out) = scan.runner().run(&OsCommand::new("snap", &["list", "--all"])) else { return g };
    if !out.success() {
        return g;
    }
    for (name, rev) in parse_snap_list(&out.stdout) {
        let file = l.sys("var/lib/snapd/snaps").join(format!("{name}_{rev}.snap"));
        let size = fsinfo::lstat(&file).map_or(0, |s| s.disk);
        let f = os_cleanup(
            &g.id,
            file,
            size,
            RiskLevel::Low,
            OsCommand::new("snap", &["remove", &name, &format!("--revision={rev}")]).elevated(),
        )
        .label(Msg::new("linux-snap-revision").text("app", name.clone()).text("revision", rev.clone()));
        g.items.push(Finding { size_estimated: false, ..f });
    }
    g
}

/// `(name, revision)` of each disabled snap revision.
pub fn parse_snap_list(stdout: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in stdout.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 6 && cols[5..].iter().any(|c| c.split(',').any(|n| n == "disabled")) {
            out.push((cols[0].to_string(), cols[2].to_string()));
        }
    }
    out
}

/// Unused Flatpak runtimes, per installation.
///
/// `flatpak uninstall --unused` has no dry-run mode (flatpak 1.18), and without `-y` it asks on
/// the terminal. So the preview is worked out from `flatpak list` instead: runtimes no installed
/// app uses (directly or as an extension of its runtime). Flatpak itself makes the final list
/// when the command runs, so the size is an estimate.
fn flatpak_unused(scan: &Scan<'_>) -> Group {
    let mut g = group("system.linux.flatpak", Icon::Package, "linux-flatpak");
    for (flag, label, elevated) in [
        ("--user", "linux-flatpak-installation-user", false),
        ("--system", "linux-flatpak-installation-system", true),
    ] {
        let runtimes = OsCommand::new("flatpak", &["list", flag, "--runtime", "--columns=ref,size"]);
        let apps = OsCommand::new("flatpak", &["list", flag, "--app", "--columns=runtime"]);
        let (Ok(r), Ok(a)) = (scan.runner().run(&runtimes), scan.runner().run(&apps)) else { continue };
        if !r.success() || !a.success() {
            continue;
        }
        let unused = unused_runtimes(&r.stdout, &a.stdout);
        if unused.is_empty() {
            continue;
        }
        let size: u64 = unused.iter().map(|(_, s)| *s).sum();
        let refs: Vec<&str> = unused.iter().map(|(r, _)| r.as_str()).collect();
        let mut cmd = OsCommand::new("flatpak", &["uninstall", flag, "--unused", "-y", "--noninteractive"]);
        cmd.needs_elevation = elevated;
        let base = if elevated {
            scan.layout().sys("var/lib/flatpak")
        } else {
            scan.layout().xdg_data.join("flatpak")
        };
        let f = os_cleanup(&g.id, base, size, RiskLevel::Low, cmd)
            .discriminated(&g.id, flag)
            .label(Msg::new(label))
            .note(
                Msg::new("linux-flatpak-unused-refs")
                    .count("count", u64::try_from(refs.len()).unwrap_or(u64::MAX))
                    .text("refs", refs.join(", ")),
            );
        g.items.push(f);
    }
    g
}

/// Runtimes (ref, bytes) not used by any app: `runtimes` is `flatpak list --runtime
/// --columns=ref,size`, `apps` is `flatpak list --app --columns=runtime`.
pub fn unused_runtimes(runtimes: &str, apps: &str) -> Vec<(String, u64)> {
    let used: Vec<(String, String)> = apps
        .lines()
        .filter_map(|l| {
            let r = l.trim();
            let (name, rest) = r.split_once('/')?;
            let branch = rest.rsplit('/').next()?;
            Some((name.to_string(), branch.to_string()))
        })
        .collect();
    let mut out = Vec::new();
    for line in runtimes.lines() {
        let mut cols = line.split('\t');
        let Some(rref) = cols.next().map(str::trim) else { continue };
        let size = cols.next().map_or(0, parse_human_size);
        let parts: Vec<&str> = rref.split('/').collect();
        if parts.len() < 3 {
            continue;
        }
        let (name, branch) = (parts[0], parts[parts.len() - 1]);
        // Used directly, or an extension of a used runtime (`org.gnome.Platform.Locale`), or a
        // shared GL / codec extension (kept whenever any app is installed: an under-estimate).
        let shared_extension =
            [".GL.", ".GL32.", ".VAAPI.", "codecs", "ffmpeg"].iter().any(|m| name.contains(m))
                && !used.is_empty();
        let is_used = shared_extension
            || used
                .iter()
                .any(|(un, ub)| (un == name && ub == branch) || name.starts_with(&format!("{un}.")));
        if !is_used {
            out.push((rref.to_string(), size));
        }
    }
    out
}

/// "1.2 GB", "540.3 MB", "12 kB" (SI units as flatpak prints them; a no-break space may separate).
pub fn parse_human_size(s: &str) -> u64 {
    let s = s.trim().replace('\u{a0}', " ");
    let (num, unit) = s.split_once(' ').unwrap_or((&s, "B"));
    let Ok(n) = num.replace(',', ".").parse::<f64>() else { return 0 };
    let mult: f64 = match unit.trim().to_ascii_lowercase().as_str() {
        "kb" | "k" => 1e3,
        "mb" | "m" => 1e6,
        "gb" | "g" => 1e9,
        "tb" | "t" => 1e12,
        "kib" => 1024.0,
        "mib" => 1_048_576.0,
        "gib" => 1_073_741_824.0,
        _ => 1.0,
    };
    crate::num::f64_to_u64(n * mult)
}

/// `journalctl --disk-usage` → "Archived and active journals take up 1.2G in the file system."
fn journal(scan: &Scan<'_>) -> Option<Group> {
    let out = scan.runner().run(&OsCommand::new("journalctl", &["--disk-usage"])).ok()?;
    let used = parse_journal_usage(&out.stdout)?;
    let limit = scan.opts.journal_limit_bytes;
    let mut g = Group::new(
        "system.linux.journal",
        Section::System,
        Icon::Journal,
        Msg::new("linux-journal-title").bytes("limit", limit),
        Msg::new("linux-journal-why").bytes("limit", limit),
    );
    if used <= limit {
        return Some(g);
    }
    let mib = limit / (1024 * 1024);
    g.items.push(os_cleanup(
        &g.id,
        scan.layout().sys("var/log/journal"),
        used - limit,
        RiskLevel::Low,
        OsCommand::new("journalctl", &[&format!("--vacuum-size={mib}M")]).elevated(),
    ));
    Some(g)
}

/// Bytes from journalctl's "take up 1.2G" (binary suffixes K, M, G, T).
pub fn parse_journal_usage(stdout: &str) -> Option<u64> {
    let after = stdout.split("take up ").nth(1)?;
    let token = after.split_whitespace().next()?;
    let (num, suffix) = token.split_at(token.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(token.len()));
    let n: f64 = num.parse().ok()?;
    let mult: f64 = match suffix.chars().next() {
        Some('K') => 1024.0,
        Some('M') => 1_048_576.0,
        Some('G') => 1_073_741_824.0,
        Some('T') => 1_099_511_627_776.0,
        _ => 1.0,
    };
    Some(crate::num::f64_to_u64(n * mult))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_list_parsing() {
        let out = "Name    Version   Rev    Tracking       Publisher   Notes\n\
                   core20  20240111  2182   latest/stable  canonical✓  base,disabled\n\
                   core20  20240416  2318   latest/stable  canonical✓  base\n\
                   firefox 124.0     4090   latest/stable  mozilla✓    disabled\n";
        assert_eq!(
            parse_snap_list(out),
            vec![("core20".into(), "2182".into()), ("firefox".into(), "4090".into())]
        );
    }

    #[test]
    fn journal_usage_parsing() {
        let s = "Archived and active journals take up 1.5G in the file system.";
        assert_eq!(parse_journal_usage(s), Some(1_610_612_736));
        assert_eq!(parse_journal_usage("No journal files were found."), None);
    }

    #[test]
    fn flatpak_unused_preview() {
        let runtimes = "org.gnome.Platform/x86_64/45\t1.1\u{a0}GB\n\
                        org.gnome.Platform/x86_64/46\t1.2\u{a0}GB\n\
                        org.gnome.Platform.Locale/x86_64/46\t20\u{a0}kB\n\
                        org.freedesktop.Platform.GL.default/x86_64/23.08\t300\u{a0}MB\n\
                        org.freedesktop.Platform/x86_64/23.08\t500\u{a0}MB\n";
        let apps = "org.gnome.Platform/x86_64/46\norg.freedesktop.Platform/x86_64/23.08\n";
        let unused = unused_runtimes(runtimes, apps);
        assert_eq!(unused, vec![("org.gnome.Platform/x86_64/45".to_string(), 1_100_000_000)]);
        assert_eq!(parse_human_size("12 kB"), 12_000);
    }
}
