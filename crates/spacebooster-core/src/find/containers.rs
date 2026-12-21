//! Containers: what Docker keeps, from `docker system df -v`, each removed
//! with Docker's own command. None of it can be undone, and every row says so through the
//! confirm sheet; nothing is ticked, since only what can be undone is.
//!
//! - Images no container uses: dangling ones (`<none>`) are SAFE; tagged ones are
//!   offered. Size is what removing it frees (`UniqueSize`), not layers shared with others.
//! - Stopped containers are offered; running ones are listed only.
//! - Volumes no container uses are offered and never ticked (they hold databases and the
//!   like); used ones are listed only.
//! - Build cache not in use: one row, `docker builder prune`, SAFE.
//!
//! When Docker is installed but not running, one row says so, with the size of its disk image.

use std::path::PathBuf;

use serde_json::Value;

use super::{
    engine::Scan,
    layout::TargetOs,
    model::{
        Action, FileType, Finding, FindingKind, Group, Icon, Msg, OsCommand, RiskLevel, Section, UsedSource,
    },
};

/// Developer-catalogue targets this detector replaces, so nothing is counted twice.
pub fn replaces_target(id: &str) -> bool {
    matches!(id, "docker-system-prune" | "docker-builder-prune")
}

/// Docker's sizes: `0B`, `1.09kB`, `187MB`, `1.2GB` (powers of 1000), and `MiB`-style just in
/// case.
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    let (num, unit) = s.split_at(split);
    let n: f64 = num.parse().ok()?;
    let mult: f64 = match unit.trim().to_ascii_lowercase().as_str() {
        "b" => 1.0,
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        "kib" => 1024.0,
        "mib" => 1024.0 * 1024.0,
        "gib" => 1024.0 * 1024.0 * 1024.0,
        "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a size, rounded")]
    Some((n * mult).round() as u64)
}

/// `2024-05-01 10:20:30 +0000 UTC` (or RFC 3339) → seconds.
fn parse_time(s: &str) -> Option<i64> {
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(t.timestamp());
    }
    let head = s.get(..25)?;
    chrono::DateTime::parse_from_str(head, "%Y-%m-%d %H:%M:%S %z").ok().map(|t| t.timestamp())
}

/// A field as text: Docker writes most as strings, but numbers and true/false turn up too.
fn field(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn group(id: &str, icon: Icon) -> Group {
    Group::new(
        &format!("containers.{id}"),
        Section::Containers,
        icon,
        Msg::new(format!("containers-{id}-title")),
        Msg::new(format!("containers-{id}-why")),
    )
}

/// Docker objects have no file to point at; the row's path names the object, the way the
/// snapshot rows do.
fn item(g: &Group, what: &str, size: u64, risk: RiskLevel, action: Action) -> Finding {
    Finding::new(
        &g.id,
        PathBuf::from(format!("docker://{what}")),
        size,
        FindingKind::SystemCleanup,
        FileType::Other,
        risk,
        action,
    )
    .personal(false)
}

fn docker(args: &[&str]) -> Action {
    Action::OsCommand { command: OsCommand::new("docker", args) }
}

fn images(v: &Value) -> Group {
    let mut g = group("images", Icon::DiskImage);
    for i in list(v, "Images") {
        let id = &field(i, "ID");
        if id.is_empty() {
            continue;
        }
        let repo = &field(i, "Repository");
        let tag = &field(i, "Tag");
        let dangling = repo == "<none>" || repo.is_empty();
        let name = if dangling { short(id).to_string() } else { format!("{repo}:{tag}") };
        let users: u64 = field(i, "Containers").parse().unwrap_or(0);
        let size = parse_size(&field(i, "UniqueSize")).or_else(|| parse_size(&field(i, "Size"))).unwrap_or(0);
        let action = if users > 0 {
            Action::None { reason: Msg::new("containers-image-used").count("count", users) }
        } else {
            docker(&["image", "rm", id])
        };
        let risk = if dangling { RiskLevel::Safe } else { RiskLevel::Low };
        g.items.push(
            item(&g, &format!("image/{id}"), size, risk, action)
                .label(
                    Msg::new(if dangling { "containers-image-dangling" } else { "containers-image" })
                        .text("name", name),
                )
                .used(parse_time(&field(i, "CreatedAt")), UsedSource::Changed)
                .recommended(false),
        );
    }
    g
}

fn short(id: &str) -> &str {
    let id = id.strip_prefix("sha256:").unwrap_or(id);
    id.get(..12).unwrap_or(id)
}

fn containers(v: &Value) -> Group {
    let mut g = group("containers", Icon::Package);
    for c in list(v, "Containers") {
        let id = &field(c, "ID");
        if id.is_empty() {
            continue;
        }
        let state = field(c, "State").to_ascii_lowercase();
        let action = if matches!(state.as_str(), "exited" | "created" | "dead") {
            docker(&["rm", id])
        } else {
            Action::None { reason: Msg::new("containers-running") }
        };
        let size = parse_size(&field(c, "Size")).unwrap_or(0);
        g.items.push(
            item(&g, &format!("container/{id}"), size, RiskLevel::Low, action)
                .label(
                    Msg::new("containers-container")
                        .text("name", field(c, "Names"))
                        .text("image", field(c, "Image")),
                )
                .note(Msg::new("containers-status").text("status", field(c, "Status")))
                .used(parse_time(&field(c, "CreatedAt")), UsedSource::Changed)
                .recommended(false),
        );
    }
    g
}

fn volumes(v: &Value) -> Group {
    let mut g = group("volumes", Icon::Package);
    for vol in list(v, "Volumes") {
        let name = &field(vol, "Name");
        if name.is_empty() {
            continue;
        }
        let links: u64 = field(vol, "Links").parse().unwrap_or(0);
        let action = if links > 0 {
            Action::None { reason: Msg::new("containers-volume-used").count("count", links) }
        } else {
            docker(&["volume", "rm", name])
        };
        let size = parse_size(&field(vol, "Size")).unwrap_or(0);
        g.items.push(
            item(&g, &format!("volume/{name}"), size, RiskLevel::Moderate, action)
                .label(Msg::new("containers-volume").text("name", short(name)))
                .personal(true)
                .recommended(false),
        );
    }
    g
}

fn build_cache(v: &Value) -> Group {
    let mut g = group("build-cache", Icon::Temp);
    let mut size = 0;
    let mut newest: Option<i64> = None;
    for b in list(v, "BuildCache") {
        if &field(b, "InUse") == "true" {
            continue;
        }
        size += parse_size(&field(b, "Size")).unwrap_or(0);
        newest = newest.max(parse_time(&field(b, "LastUsedAt")));
    }
    if size > 0 {
        g.items.push(
            item(&g, "build-cache", size, RiskLevel::Safe, docker(&["builder", "prune", "-f"]))
                .label(Msg::new("containers-build-cache"))
                .used(newest, UsedSource::Used)
                .recommended(false),
        );
    }
    g
}

/// Docker Desktop's disk image, where it has one.
fn disk_image(scan: &Scan<'_>) -> Option<PathBuf> {
    let l = scan.layout();
    let candidates = match l.os {
        TargetOs::MacOs => vec![l.library("Containers/com.docker.docker/Data/vms/0/data/Docker.raw")],
        TargetOs::Windows => vec![
            l.local_app_data.join("Docker/wsl/disk/docker_data.vhdx"),
            l.local_app_data.join("Docker/wsl/data/ext4.vhdx"),
        ],
        TargetOs::Linux => vec![l.home_path(".docker/desktop/vms/0/data/Docker.raw")],
    };
    candidates.into_iter().find(|p| p.is_file())
}

fn not_running(scan: &Scan<'_>) -> Group {
    let mut g = group("docker", Icon::Package);
    let (path, size) = match disk_image(scan) {
        Some(p) => {
            let size = super::fsinfo::lstat(&p).map_or(0, |s| s.disk);
            (p, size)
        }
        None => (PathBuf::from("docker://engine"), 0),
    };
    let mut f = Finding::new(
        &g.id,
        path,
        size,
        FindingKind::File,
        FileType::DiskImage,
        RiskLevel::Moderate,
        Action::None { reason: Msg::new("containers-not-running") },
    )
    .label(Msg::new("containers-disk-image"))
    .personal(false)
    .recommended(false);
    if size == 0 {
        // No disk image to measure: still say Docker isn't running, size unknown.
        f = f.estimated().label(Msg::new("containers-docker-title"));
    }
    g.items.push(f);
    g
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    if !scan.runner().has_program("docker") {
        return;
    }
    let out = scan.runner().run(&OsCommand::new("docker", &["system", "df", "-v", "--format", "{{json .}}"]));
    let parsed = out
        .ok()
        .filter(super::runner::CmdOutput::success)
        .and_then(|o| serde_json::from_str::<Value>(o.stdout.trim()).ok());
    let Some(v) = parsed else {
        emit(not_running(scan));
        return;
    };
    for mut g in [images(&v), containers(&v), volumes(&v), build_cache(&v)] {
        if g.items.is_empty() {
            continue;
        }
        g.items.sort_by_key(|f| std::cmp::Reverse(f.size));
        emit(g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_sizes_and_dates() {
        assert_eq!(parse_size("0B"), Some(0));
        assert_eq!(parse_size("1.09kB"), Some(1090));
        assert_eq!(parse_size("187MB"), Some(187_000_000));
        assert_eq!(parse_size("1.2GB"), Some(1_200_000_000));
        assert_eq!(parse_size("2MiB"), Some(2 * 1024 * 1024));
        assert_eq!(parse_size("N/A"), None);
        assert_eq!(parse_time("2024-05-01 10:20:30 +0000 UTC"), Some(1_714_558_830));
        assert_eq!(parse_time("2024-05-01T10:20:30Z"), Some(1_714_558_830));
        assert_eq!(short("sha256:0123456789abcdef"), "0123456789ab");
    }
}
