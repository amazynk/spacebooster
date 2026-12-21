//! Project builds against a fake home.

#![allow(clippy::unwrap_used, reason = "test")]

use std::path::Path;

use spacebooster_core::{
    find::{
        FakeRunner, FindOptions, FindResult, Section, TargetOs, find_all, goals,
        model::{Finding, Group, UsedSource},
        runner::CmdOutput,
    },
    models::RiskLevel,
};
use spacebooster_testkit::FakeSystem;

fn search(fs: &FakeSystem, runner: FakeRunner) -> FindResult {
    let opts =
        FindOptions { developer: true, sections: Some(vec![Section::Builds]), ..FindOptions::default() };
    find_all(fs.context(runner), opts)
}

fn item<'a>(r: &'a FindResult, path: &Path) -> (&'a Group, &'a Finding) {
    r.groups
        .iter()
        .flat_map(|g| g.items.iter().map(move |f| (g, f)))
        .find(|(_, f)| f.path == path)
        .unwrap_or_else(|| panic!("nothing at {}", path.display()))
}

#[test]
fn projects_are_grouped_dated_and_rated() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let home = fs.home().to_path_buf();

    // A Node project with a lockfile, last worked on through git a year ago.
    let shop = home.join("code-a/shop");
    fs.file_with(&shop.join("package.json"), br#"{"name":"shop-web"}"#);
    fs.file(&shop.join("package-lock.json"), 100);
    fs.file(&shop.join("node_modules/react/index.js"), 64 * 1024);
    fs.file(&shop.join(".git/HEAD"), 10);
    fs.age(&shop.join(".git/HEAD"), 365);
    fs.age(&shop.join("node_modules/react/index.js"), 1);

    // No lockfile: one level up, with a note.
    let loose = home.join("code-a/loose");
    fs.file(&loose.join("package.json"), 10);
    fs.file(&loose.join("node_modules/x/index.js"), 32 * 1024);

    // A monorepo: one git root, a Rust crate and a Python tool inside.
    let mono = home.join("code-a/mono");
    fs.file(&mono.join(".git/HEAD"), 10);
    fs.file_with(&mono.join("engine/Cargo.toml"), b"[package]\nname = \"engine\"\n");
    fs.file(&mono.join("engine/target/debug/engine"), 128 * 1024);
    fs.file(&mono.join("tools/pyproject.toml"), 10);
    fs.file(&mono.join("tools/.venv/lib/site.py"), 16 * 1024);

    // Deep inside ~/Work, beyond the home folder's depth.
    let deep = home.join("Work/a/b/c/d/e/f/app");
    fs.file(&deep.join("Cargo.toml"), 10);
    fs.file(&deep.join("target/out.bin"), 8 * 1024);

    let r = search(&fs, FakeRunner::new());
    assert!(r.groups.iter().all(|g| g.section == Section::Builds));

    let (g, nm) = item(&r, &shop.join("node_modules"));
    assert!(g.title.render_en().starts_with("shop-web · Node"), "{}", g.title.render_en());
    assert_eq!(nm.risk, RiskLevel::Safe, "a lockfile brings it back exactly");
    assert_eq!(nm.used_source, Some(UsedSource::Git));
    let now = fs.context(FakeRunner::new()).now;
    // node_modules was touched yesterday; the project itself, a year ago.
    assert!(now - nm.last_used.unwrap() > 300 * 86_400, "dated by git, not by the artefact");
    assert!(goals::preticked(nm, 90, now), "SAFE and a year old: ticked");

    let (_, loose_nm) = item(&r, &loose.join("node_modules"));
    assert_eq!(loose_nm.risk, RiskLevel::Low);
    assert_eq!(loose_nm.note.as_ref().unwrap().id, "builds-no-lockfile");
    assert!(!loose_nm.recommended);

    let (g1, target) = item(&r, &mono.join("engine/target"));
    let (g2, venv) = item(&r, &mono.join("tools/.venv"));
    assert_eq!(g1.id, g2.id, "one git root is one project");
    assert_eq!(
        target.label.as_ref().unwrap().render_en(),
        format!("engine{}target", std::path::MAIN_SEPARATOR)
    );
    assert_eq!(venv.risk, RiskLevel::Moderate, "virtualenvs need their own tick");

    assert!(
        r.groups.iter().any(|g| g.items.iter().any(|f| f.path == deep.join("target"))),
        "~/Work is searched deeper"
    );
}

#[test]
fn a_project_open_in_a_running_program_is_counted_but_never_ticked() {
    let fs = FakeSystem::new(TargetOs::Linux);
    let app = fs.home().join("code-b/app");
    fs.file(&app.join("Cargo.toml"), 10);
    fs.file(&app.join("target/out.bin"), 8 * 1024);
    let runner = FakeRunner::new().respond(
        "lsof -a -d cwd -F n",
        CmdOutput::ok(format!("p123\nn{}\np456\nn/tmp\n", app.join("src").display())),
    );
    let r = search(&fs, runner);
    let (_, target) = item(&r, &app.join("target"));
    // Listed and counted, so a working project's `target/` doesn't vanish from the total...
    assert!(target.action.frees_space(), "still yours to clean once it's closed");
    // ...but never ticked, and in use now, so nothing "to free".
    assert!(!target.recommended, "a shell or editor is working in it");
    assert_eq!(target.note.as_ref().unwrap().id, "builds-in-use");
    assert!(!target.unused_for(1, fs.context(FakeRunner::new()).now), "in use counts as used today");
}
