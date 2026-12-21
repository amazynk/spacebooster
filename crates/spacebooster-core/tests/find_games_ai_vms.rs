//! Games, AI models, containers and virtual machines,
//! against fake homes, with launchers' and tools' commands scripted through the fake runner.

#![allow(clippy::unwrap_used, reason = "test")]

use std::path::Path;

use spacebooster_core::{
    find::{
        FakeRunner, FindOptions, FindResult, Section, TargetOs, find_all, goals,
        model::{Action, Finding, Group, UsedSource},
        runner::CmdOutput,
    },
    models::RiskLevel,
};
use spacebooster_testkit::FakeSystem;

fn search(fs: &FakeSystem, runner: FakeRunner, section: Section) -> FindResult {
    let opts = FindOptions { sections: Some(vec![section]), ..FindOptions::default() };
    find_all(fs.context(runner), opts)
}

fn labelled<'a>(r: &'a FindResult, label: &str) -> (&'a Group, &'a Finding) {
    r.groups
        .iter()
        .flat_map(|g| g.items.iter().map(move |f| (g, f)))
        .find(|(_, f)| f.label.as_ref().is_some_and(|l| l.render_en() == label))
        .unwrap_or_else(|| panic!("nothing labelled {label}"))
}

fn manifest(fs: &FakeSystem, apps: &Path, id: &str, name: &str, dir: &str, last_played: Option<i64>) {
    let played = last_played.map_or_else(String::new, |t| format!("\"LastPlayed\" \"{t}\"\n"));
    fs.file_with(
        &apps.join(format!("appmanifest_{id}.acf")),
        format!("\"AppState\"\n{{\n\"appid\" \"{id}\"\n\"name\" \"{name}\"\n\"installdir\" \"{dir}\"\n{played}}}\n")
            .as_bytes(),
    );
    fs.file(&apps.join("common").join(dir).join("game.pak"), 64 * 1024);
}

/// A path as Steam writes it in its files: each backslash doubled.
fn vdf(path: &Path) -> String {
    path.display().to_string().replace('\\', "\\\\")
}

#[test]
fn steam_games_from_every_library_by_last_played() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let root = fs.home().join(".steam/steam");
    let other = fs.root().join("mnt/games/SteamLibrary");
    fs.file_with(
        &root.join("steamapps/libraryfolders.vdf"),
        format!(
            "\"libraryfolders\"\n{{\n\"0\" {{ \"path\" \"{}\" }}\n\"1\" {{ \"path\" \"{}\" }}\n}}\n",
            vdf(&root),
            vdf(&other)
        )
        .as_bytes(),
    );
    let now = fs.context(FakeRunner::new()).now;
    manifest(&fs, &root.join("steamapps"), "620", "Portal 2", "Portal 2", Some(now - 400 * 86_400));
    manifest(&fs, &other.join("steamapps"), "570", "Dota 2", "dota 2 beta", None);
    manifest(&fs, &other.join("steamapps"), "1493710", "Proton Experimental", "Proton - Experimental", None);
    fs.file_with(
        &root.join("userdata/42/config/localconfig.vdf"),
        format!(
            "\"UserLocalConfigStore\" {{ \"Software\" {{ \"Valve\" {{ \"Steam\" {{ \"apps\" {{ \"570\" {{ \"LastPlayed\" \"{}\" }} }} }} }} }} }}",
            now - 10 * 86_400
        )
        .as_bytes(),
    );

    let r = search(&fs, FakeRunner::new(), Section::Games);
    assert!(r.groups.iter().all(|g| g.section == Section::Games && g.id == "games.steam"));
    let items = &r.groups[0].items;
    assert_eq!(items.len(), 3);
    assert!(items.iter().all(|f| !f.recommended), "games are never ticked");

    let (_, portal) = labelled(&r, "Portal 2");
    assert_eq!(portal.used_source, Some(UsedSource::Played));
    assert!(!goals::preticked(portal, 0, now), "never ticked, however old");
    let Action::OpenUninstaller { command } = &portal.action else { panic!("{:?}", portal.action) };
    assert_eq!(command.program, "xdg-open");
    assert_eq!(command.args, vec!["steam://uninstall/620"]);
    assert!(portal.size >= 64 * 1024);

    let (_, dota) = labelled(&r, "Dota 2");
    assert_eq!(dota.used_source, Some(UsedSource::Played), "from localconfig.vdf");
    assert!(now - dota.last_used.unwrap() < 11 * 86_400);
    assert!(!labelled(&r, "Proton Experimental").1.action.frees_space(), "Steam needs it");
    assert_eq!(items[0].label.as_ref().unwrap().render_en(), "Portal 2", "played longest ago first");
}

#[test]
fn epic_games_on_windows_are_removed_in_the_launcher() {
    let fs = FakeSystem::new(TargetOs::Windows);
    let game = fs.root().join("Games/Fortnite");
    fs.file(&game.join("FortniteGame/pak.bin"), 32 * 1024);
    fs.file_with(
        &fs.layout.program_data.join("Epic/EpicGamesLauncher/Data/Manifests/ABC.item"),
        format!(
            r#"{{"DisplayName":"Fortnite","InstallLocation":{},"AppName":"Fortnite"}}"#,
            serde_json::to_string(&game.display().to_string()).unwrap()
        )
        .as_bytes(),
    );
    let r = search(&fs, FakeRunner::new(), Section::Games);
    let (g, f) = labelled(&r, "Fortnite");
    assert_eq!(g.id, "games.epic");
    assert!(matches!(f.action, Action::OpenUninstaller { .. }) && !f.recommended);
    assert_eq!(f.note.as_ref().unwrap().id, "games-epic-how");
}

fn ollama_manifest(fs: &FakeSystem, name: &str, digests: &[&str]) {
    let layers: Vec<String> =
        digests.iter().map(|d| format!(r#"{{"digest":"sha256:{d}","size":1}}"#)).collect();
    fs.file_with(
        &fs.home().join(".ollama/models/manifests/registry.ollama.ai/library").join(name),
        format!(r#"{{"schemaVersion":2,"layers":[{}]}}"#, layers.join(",")).as_bytes(),
    );
}

#[test]
fn ollama_models_one_by_one_with_shared_blobs_counted_once() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let blobs = fs.home().join(".ollama/models/blobs");
    fs.file(&blobs.join("sha256-shared"), 256 * 1024);
    fs.file(&blobs.join("sha256-big"), 512 * 1024);
    fs.file(&blobs.join("sha256-small"), 128 * 1024);
    ollama_manifest(&fs, "llama3/8b", &["shared", "big"]);
    ollama_manifest(&fs, "llama3/instruct", &["shared", "small"]);
    let hf = fs.home().join(".cache/huggingface/hub");
    fs.file(&hf.join("models--meta-llama--Llama-3-8B/blobs/abc"), 64 * 1024);
    fs.file(&hf.join("datasets--squad/blobs/def"), 16 * 1024);
    fs.file(&hf.join(".locks/x"), 10);
    fs.file(&fs.home().join(".lmstudio/models/lmstudio-community/Qwen-GGUF/q4.gguf"), 32 * 1024);
    let runner = FakeRunner::new().respond(
        "ollama ps",
        CmdOutput::ok("NAME               ID    SIZE    PROCESSOR    UNTIL\nllama3:instruct    1     1 GB    100% GPU     4 minutes\n"),
    );

    let r = search(&fs, runner, Section::Models);
    assert!(r.groups.iter().all(|g| g.section == Section::Models));
    let (g, big) = labelled(&r, "llama3:8b");
    assert_eq!(g.id, "models.ollama");
    assert!(matches!(big.action, Action::Quarantine { .. }) && !big.recommended);
    assert_eq!(big.extra_paths, vec![blobs.join("sha256-big")], "the shared blob stays");
    assert!(big.size >= 512 * 1024 && big.size < 700 * 1024, "{}", big.size);
    assert_eq!(big.note.as_ref().unwrap().id, "models-shared");
    assert!(!labelled(&r, "llama3:instruct").1.action.frees_space(), "Ollama has it loaded");

    let (g, llama) = labelled(&r, "meta-llama/Llama-3-8B");
    assert_eq!(g.id, "models.huggingface");
    assert_eq!(llama.risk, RiskLevel::Low);
    labelled(&r, "squad (dataset)");
    assert_eq!(g.items.len(), 2, ".locks is not a repo");
    assert_eq!(labelled(&r, "lmstudio-community/Qwen-GGUF").0.id, "models.lmstudio");

    let goal = goals::goal("models").unwrap();
    assert_eq!(goals::totals(goal, &r.groups, 0, 0).total_bytes, r.summary.reclaimable_bytes);
}

const DOCKER_DF: &str = r#"{"Images":[
 {"Containers":"1","CreatedAt":"2026-01-01 10:00:00 +0000 UTC","ID":"sha256:aaaaaaaaaaaaaaaa","Repository":"postgres","Tag":"16","Size":"400MB","UniqueSize":"400MB","SharedSize":"0B"},
 {"Containers":"0","CreatedAt":"2025-06-01 10:00:00 +0000 UTC","ID":"sha256:bbbbbbbbbbbbbbbb","Repository":"node","Tag":"20","Size":"1.1GB","UniqueSize":"900MB","SharedSize":"200MB"},
 {"Containers":"0","CreatedAt":"2025-06-01 10:00:00 +0000 UTC","ID":"sha256:cccccccccccccccc","Repository":"<none>","Tag":"<none>","Size":"50MB","UniqueSize":"50MB","SharedSize":"0B"}],
 "Containers":[
 {"ID":"c1","Names":"db","Image":"postgres:16","State":"running","Status":"Up 2 days","Size":"10MB","CreatedAt":"2026-01-01 10:00:00 +0000 UTC"},
 {"ID":"c2","Names":"old-web","Image":"node:20","State":"exited","Status":"Exited (0) 3 months ago","Size":"5MB","CreatedAt":"2025-06-01 10:00:00 +0000 UTC"}],
 "Volumes":[
 {"Name":"pgdata","Links":"1","Size":"2GB"},
 {"Name":"oldcache","Links":"0","Size":"300MB"}],
 "BuildCache":[
 {"ID":"b1","InUse":"false","Size":"100MB","LastUsedAt":"2025-09-01T10:00:00Z"},
 {"ID":"b2","InUse":"true","Size":"999MB","LastUsedAt":"2026-11-01T10:00:00Z"},
 {"ID":"b3","InUse":"false","Size":"20MB","LastUsedAt":"2025-10-01T10:00:00Z"}]}"#;

#[test]
fn docker_images_containers_volumes_and_build_cache() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let runner = FakeRunner::new()
        .respond("docker system df -v --format {{json .}}", CmdOutput::ok(DOCKER_DF.replace('\n', "")));
    let r = search(&fs, runner, Section::Containers);
    assert!(r.groups.iter().all(|g| g.section == Section::Containers));

    assert!(!labelled(&r, "postgres:16").1.action.frees_space(), "a container uses it");
    let (_, node) = labelled(&r, "node:20");
    assert_eq!(node.size, 900_000_000, "what removing it frees, not shared layers");
    assert!(node.action.needs_confirmation() && !node.recommended);
    let Action::OsCommand { command } = &node.action else { panic!() };
    assert_eq!(command.args, vec!["image", "rm", "sha256:bbbbbbbbbbbbbbbb"]);
    let (_, dangling) = labelled(&r, "Untagged image cccccccccccc");
    assert_eq!(dangling.risk, RiskLevel::Safe);
    assert!(!dangling.recommended, "nothing that can't be undone is ticked");

    assert!(!labelled(&r, "db · postgres:16").1.action.frees_space(), "running");
    assert!(labelled(&r, "old-web · node:20").1.action.frees_space());

    assert!(!labelled(&r, "pgdata").1.action.frees_space());
    let (_, vol) = labelled(&r, "oldcache");
    assert!(vol.action.frees_space() && !vol.recommended, "volumes are never ticked");

    let (_, cache) = labelled(&r, "Build cache not in use");
    assert_eq!(cache.size, 120_000_000, "only what isn't in use");
    assert!(cache.risk == RiskLevel::Safe && !cache.recommended);
}

#[test]
fn docker_not_running_says_so_with_its_disk_image() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let raw = fs.home().join("Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw");
    fs.file(&raw, 64 * 1024);
    let runner = FakeRunner::new().respond(
        "docker system df -v --format {{json .}}",
        CmdOutput { status: 1, stdout: String::new(), stderr: "Cannot connect to the Docker daemon".into() },
    );
    let r = search(&fs, runner, Section::Containers);
    let (g, f) = labelled(&r, "Docker's disk image");
    assert_eq!(g.items.len(), 1);
    assert_eq!(f.path, raw);
    assert!(!f.action.frees_space() && f.size >= 64 * 1024);

    let none = search(&FakeSystem::new(TargetOs::MacOs), FakeRunner::new(), Section::Containers);
    assert!(none.groups.is_empty(), "no Docker, nothing to say");
}

#[test]
fn virtual_machines_with_running_ones_left_alone() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let pvm = fs.home().join("Parallels");
    for name in ["Windows 11", "Ubuntu"] {
        let vm = pvm.join(format!("{name}.pvm"));
        fs.file(&vm.join("harddisk.hdd/data.hds"), 256 * 1024);
        fs.age_tree(&vm, 200);
    }
    let utm = fs.home().join("Library/Containers/com.utmapp.UTM/Data/Documents/Debian.utm");
    fs.file(&utm.join("Data/disk.qcow2"), 128 * 1024);
    let runner =
        FakeRunner::new().respond("prlctl list --output name --no-header", CmdOutput::ok("Windows 11\n"));

    let r = search(&fs, runner, Section::Vms);
    assert!(r.groups.iter().all(|g| g.section == Section::Vms));
    let (g, win) = labelled(&r, "Windows 11");
    assert_eq!(g.id, "vms.parallels");
    assert!(!win.action.frees_space(), "Parallels says it runs");
    let (_, ubuntu) = labelled(&r, "Ubuntu");
    assert!(matches!(ubuntu.action, Action::Quarantine { .. }));
    assert!(ubuntu.personal && !ubuntu.recommended);
    assert!(ubuntu.unused_for(180, fs.context(FakeRunner::new()).now));
    let (g, debian) = labelled(&r, "Debian");
    assert_eq!(g.id, "vms.utm");
    assert!(!debian.action.frees_space(), "written just now and no utmctl to ask: running");
}

#[test]
fn virtualbox_and_lima_on_linux() {
    let fs = FakeSystem::new(TargetOs::Linux);
    for name in ["dev", "old"] {
        let vm = fs.home().join("VirtualBox VMs").join(name);
        fs.file(&vm.join(format!("{name}.vdi")), 64 * 1024);
        fs.age_tree(&vm, 100);
    }
    let lima = fs.home().join(".lima");
    fs.file(&lima.join("default/diffdisk"), 64 * 1024);
    fs.file(&lima.join("default/ha.pid"), 4);
    fs.file(&lima.join("_config/user"), 4);
    fs.age_tree(&lima, 30);
    let runner =
        FakeRunner::new().respond("VBoxManage list runningvms", CmdOutput::ok("\"dev\" {0000-1111}\n"));
    let r = search(&fs, runner, Section::Vms);
    assert!(!labelled(&r, "dev").1.action.frees_space());
    assert!(labelled(&r, "old").1.action.frees_space());
    let (g, lima_vm) = labelled(&r, "default");
    assert_eq!(g.items.len(), 1, "_config is Lima's own");
    assert!(!lima_vm.action.frees_space(), "ha.pid: running");
}
