//! Package caches by language, toolchains with the
//! keep-newest and pinned-by-a-project rules, and moving to another drive.

#![allow(clippy::unwrap_used, reason = "test")]

use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use spacebooster_core::{
    db,
    find::{
        FakeRunner, FindOptions, FindResult, Section, TargetOs, find_all, goals,
        handoff::{self, MoveError},
        model::{Action, Finding, Group},
    },
    models::{Category, CleanupMethod, RiskLevel, ScanTarget},
    quarantine::{self, RestoreOutcome, RestoreStrategy},
};
use spacebooster_testkit::{FakeSystem, IsolatedHome};

fn target(id: &str, category: Category, risk: RiskLevel, path: PathBuf, size: u64) -> ScanTarget {
    let mut t = ScanTarget::new(id, id, category, risk, "", CleanupMethod::Delete, vec![path]);
    t.size = size;
    t
}

fn catalogue(home: &Path) -> Vec<ScanTarget> {
    let node = home.join(".nvm/versions/node");
    let py = home.join(".pyenv/versions");
    let rust = home.join(".rustup/toolchains");
    let xcode = home.join("Library/Developer/Xcode");
    vec![
        target("npm-cache", Category::NodeJs, RiskLevel::Safe, home.join(".npm/_cacache"), 4000),
        target("cargo-registry", Category::Rust, RiskLevel::Safe, home.join(".cargo/registry"), 3000),
        target("go-mod-cache", Category::Go, RiskLevel::Low, home.join("go/pkg/mod"), 2000),
        target("toolchain-nvm-a1", Category::Toolchain, RiskLevel::Low, node.join("v20.1.0"), 100),
        target("toolchain-nvm-a2", Category::Toolchain, RiskLevel::Moderate, node.join("v20.11.0"), 100),
        target("toolchain-nvm-a3", Category::Toolchain, RiskLevel::Low, node.join("v18.19.0"), 100),
        target("toolchain-pyenv-b1", Category::Toolchain, RiskLevel::Low, py.join("3.11.4"), 100),
        target("toolchain-pyenv-b2", Category::Toolchain, RiskLevel::Moderate, py.join("3.12.1"), 100),
        target(
            "toolchain-rustup-c1",
            Category::Toolchain,
            RiskLevel::Low,
            rust.join("1.75.0-aarch64-apple-darwin"),
            100,
        ),
        target(
            "toolchain-rustup-c2",
            Category::Toolchain,
            RiskLevel::Low,
            rust.join("1.75.1-aarch64-apple-darwin"),
            100,
        ),
        target(
            "toolchain-rustup-c3",
            Category::Toolchain,
            RiskLevel::Moderate,
            rust.join("stable-aarch64-apple-darwin"),
            100,
        ),
        target("toolchain-xcode-sim-d1", Category::Toolchain, RiskLevel::Low, home.join("sim/iOS 17.4"), 100),
        target("ios-xcode-deriveddata", Category::Mobile, RiskLevel::Safe, xcode.join("DerivedData"), 500),
        target("ios-xcode-archives", Category::Mobile, RiskLevel::Moderate, xcode.join("Archives"), 600),
    ]
}

fn search(fs: &FakeSystem, sections: &[Section]) -> FindResult {
    let targets = catalogue(fs.home());
    let opts = FindOptions {
        developer: true,
        developer_source: Some(Arc::new(
            move |_: &AtomicBool, _: &dyn Fn(&str) -> bool, _: &mut dyn FnMut(&[ScanTarget])| targets.clone(),
        )),
        sections: Some(sections.to_vec()),
        ..FindOptions::default()
    };
    find_all(fs.context(FakeRunner::new()), opts)
}

fn labelled<'a>(r: &'a FindResult, label: &str) -> (&'a Group, &'a Finding) {
    r.groups
        .iter()
        .flat_map(|g| g.items.iter().map(move |f| (g, f)))
        .find(|(_, f)| f.label.as_ref().is_some_and(|l| l.render_en() == label))
        .unwrap_or_else(|| panic!("nothing labelled {label}"))
}

#[test]
fn package_caches_are_grouped_by_language() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let r = search(&fs, &[Section::Packages]);
    assert!(r.groups.iter().all(|g| g.section == Section::Packages));
    let ids: Vec<&str> = r.groups.iter().map(|g| g.id.as_str()).collect();
    assert!(
        ids.contains(&"packages.javascript")
            && ids.contains(&"packages.rust")
            && ids.contains(&"packages.go")
    );
    assert_eq!(r.groups.iter().flat_map(|g| &g.items).count(), 3, "toolchains have a goal of their own");
    assert_eq!(
        r.groups.iter().find(|g| g.id == "packages.javascript").unwrap().title.render_en(),
        "JavaScript"
    );
}

#[test]
fn toolchains_keep_the_newest_per_line_and_what_projects_pin() {
    let fs = FakeSystem::new(TargetOs::MacOs);
    let app = fs.home().join("code/app");
    fs.file_with(&app.join("package.json"), b"{}");
    fs.file_with(&app.join(".nvmrc"), b"18\n");
    let r = search(&fs, &[Section::Toolchains]);
    assert!(r.groups.iter().all(|g| g.section == Section::Toolchains));

    let (g, old) = labelled(&r, "Node.js 20.1.0");
    assert_eq!(g.id, "toolchains.node");
    assert_eq!(old.risk, RiskLevel::Low);
    assert_eq!(old.note.as_ref().unwrap().render_en(), "20.11.0 is also installed");
    let (_, newest) = labelled(&r, "Node.js 20.11.0");
    assert!(newest.risk == RiskLevel::Moderate && !newest.recommended && newest.action.frees_space());
    let (_, pinned) = labelled(&r, "Node.js 18.19.0");
    let Action::None { reason } = &pinned.action else { panic!("{:?}", pinned.action) };
    assert_eq!(reason.render_en(), "Projects using it: 1");

    assert_eq!(
        labelled(&r, "Python 3.11.4").1.note.as_ref().unwrap().id,
        "toolchains-newest",
        "its own line"
    );
    assert_eq!(labelled(&r, "Rust 1.75.0").1.note.as_ref().unwrap().render_en(), "1.75.1 is also installed");
    assert_eq!(labelled(&r, "Rust stable").1.note.as_ref().unwrap().id, "toolchains-newest");

    let xcode = r.groups.iter().find(|g| g.id == "toolchains.xcode").unwrap();
    let derived = xcode.items.iter().find(|f| f.path.ends_with("DerivedData")).unwrap();
    assert!(derived.recommended, "Xcode builds it again");
    let archives = xcode.items.iter().find(|f| f.path.ends_with("Archives")).unwrap();
    assert!(!archives.recommended);
    assert!(
        !r.groups.iter().flat_map(|g| &g.items).any(|f| f.path.ends_with("iOS 17.4")),
        "simulator runtimes belong to Simulators"
    );

    let goal = goals::goal("toolchains").unwrap();
    assert_eq!(goals::totals(goal, &r.groups, 0, 0).total_bytes, r.summary.reclaimable_bytes);
}

#[test]
fn moving_copies_checks_and_quarantines_the_original_which_undo_brings_back() {
    let _home = IsolatedHome::new();
    let fs = FakeSystem::new(TargetOs::Linux);
    let vm = fs.home().join("VirtualBox VMs/old");
    fs.file(&vm.join("old.vdi"), 256 * 1024);
    fs.file(&vm.join("Logs/VBox.log"), 1024);
    let drive = fs.root().join("external");
    fs.mkdir(&drive);
    let ctx = fs.context(FakeRunner::new());
    let cancel = AtomicBool::new(false);

    assert_eq!(
        handoff::plan(&ctx, &vm, &drive, &cancel),
        Err(MoveError::SameDrive),
        "nothing would be freed"
    );

    let moved = handoff::move_within_drive_for_tests(&ctx, &vm, &drive, &cancel).unwrap();
    assert_eq!(moved.plan.to, drive.join("old"));
    assert_eq!(moved.plan.files, 2);
    assert_eq!(std::fs::read(drive.join("old/old.vdi")).unwrap().len(), 256 * 1024);
    assert!(drive.join("old/Logs/VBox.log").exists());
    assert!(!vm.exists(), "the original went to quarantine");
    let session = moved.quarantine_session.unwrap();

    assert!(
        matches!(handoff::plan(&ctx, &vm, &drive, &cancel), Err(MoveError::Missing(_))),
        "nothing left to move"
    );

    let mut conn = db::open().unwrap();
    let outcomes = quarantine::restore_session(&mut conn, &session, RestoreStrategy::Refuse).unwrap();
    assert!(outcomes.iter().all(|o| matches!(o, RestoreOutcome::Restored { .. })));
    assert!(vm.join("old.vdi").exists(), "undo brings the original back");
}

#[test]
fn a_move_is_refused_when_something_is_already_there() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let model = fs.home().join("models/llama.gguf");
    fs.file(&model, 1024);
    let drive = fs.root().join("external");
    fs.file(&drive.join("llama.gguf"), 10);
    let ctx = fs.context(FakeRunner::new());
    let cancel = AtomicBool::new(false);
    assert!(matches!(
        handoff::move_within_drive_for_tests(&ctx, &model, &drive, &cancel),
        Err(MoveError::AlreadyThere(_))
    ));
    assert!(model.exists());
}
