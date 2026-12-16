//! End-to-end tests exercise a real Cargo binary and two local Git worktrees.
use serde_json::Value;
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

#[path = "session/additions.rs"]
mod additions;
#[path = "session/traits.rs"]
mod traits;

const CLI: &str = env!("CARGO_BIN_EXE_cargo-recast");
const MAIN: &str = include_str!("../../../examples/dashboard/src/main.rs");
const VIEW: &str = include_str!("../../../examples/dashboard/src/view.rs");
const TIMEOUT: Duration = Duration::from_secs(30);

fn command(exe: &str, root: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.current_dir(root);
    for key in [
        "GIT_DIR",
        "GIT_INDEX_FILE",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
        "CARGO_TARGET_DIR",
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "RUSTC_WORKSPACE_WRAPPER",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("GIT_CONFIG_GLOBAL", root.join(".empty-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1");
    cmd
}

fn output(out: Output) -> String {
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn git(root: &Path, args: &[&str]) -> String {
    output(command("git", root).args(args).output().unwrap())
}

fn cli(root: &Path, args: &[&str]) -> Output {
    command(CLI, root)
        .arg("recast")
        .args(args)
        .env("CARGO", root.join("unavailable-cargo"))
        .output()
        .unwrap()
}

fn json(root: &Path, action: &str) -> Value {
    let result = cli(root, &[action, "--json"]);
    assert!(result.stdout.len() < 16_384);
    let value: Value =
        serde_json::from_slice(&result.stdout).unwrap_or_else(|_| panic!("{result:?}"));
    assert_eq!(result.status.success(), value["error"].is_null());
    value
}

fn project(git_repo: bool) -> TempDir {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("main");
    fs::create_dir_all(root.join("src")).unwrap();
    let state = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("recast-state");
    let manifest = include_str!("../../../examples/dashboard/Cargo.toml").replace(
        "../../crates/recast-state",
        &state.to_string_lossy().replace('\\', "/"),
    );
    fs::write(root.join("Cargo.toml"), manifest).unwrap();
    fs::write(
        root.join("Cargo.lock"),
        include_str!("../../../examples/dashboard/Cargo.lock"),
    )
    .unwrap();
    fs::write(root.join("src/main.rs"), MAIN).unwrap();
    fs::write(root.join("src/view.rs"), VIEW).unwrap();
    fs::write(root.join("AGENTS.md"), "# Existing rules\n").unwrap();
    if git_repo {
        git(&root, &["init", "-q", "--initial-branch=main"]);
        git(&root, &["config", "user.name", "Recast Test"]);
        git(&root, &["config", "user.email", "test@example.org"]);
        git(&root, &["add", "Cargo.toml", "Cargo.lock", "src"]);
        git(&root, &["commit", "-qm", "Initial"]);
    }
    temp
}

struct Live {
    root: PathBuf,
    proc: Child,
    lines: Receiver<String>,
}

impl Live {
    fn start(root: &Path, follow: bool) -> Self {
        let mut cmd = command(CLI, root);
        cmd.args([
            "recast",
            "--locked",
            "--offline",
            "--bin",
            "recast-dashboard",
        ]);
        if follow {
            cmd.args(["--follow", "main"]);
        }
        let mut proc = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = proc.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        Self {
            proc,
            lines,
            root: root.to_owned(),
        }
    }

    fn frame(&self) -> String {
        self.lines.recv_timeout(TIMEOUT).unwrap()
    }
    fn input(&mut self, line: &str) {
        writeln!(self.proc.stdin.as_mut().unwrap(), "{line}").unwrap();
    }
    fn result(&self, condition: impl Fn(&Value) -> bool) -> Value {
        let start = Instant::now();
        loop {
            let status = json(&self.root, "status");
            if condition(&status) {
                return status;
            }
            assert!(start.elapsed() < TIMEOUT, "last report {status}");
            thread::sleep(Duration::from_millis(30));
        }
    }
    fn save(&self, text: &str) {
        let temp = self.root.join("src/temp.swp");
        fs::write(&temp, text).unwrap();
        fs::rename(temp, self.root.join("src/view.rs")).unwrap();
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let _ = writeln!(self.proc.stdin.as_mut().unwrap(), "quit");
        let start = Instant::now();
        while self.proc.try_wait().unwrap().is_none() {
            if start.elapsed() > Duration::from_secs(5) {
                let _ = self.proc.kill();
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = self.proc.wait();
    }
}

#[test]
fn saves_reverts_and_bounded_failure_recovery() {
    let temp = project(false);
    let root = temp.path().join("main");
    assert_eq!(json(&root, "status")["status"], "unavailable");
    for _ in 0..2 {
        output(cli(&root, &["init"]));
    }
    let instructions = fs::read_to_string(root.join("AGENTS.md")).unwrap();
    assert!(instructions.starts_with("# Existing rules\n"));
    assert_eq!(instructions.matches("<!-- cargo-recast -->").count(), 1);
    let mut live = Live::start(&root, false);
    let initial = live.frame();
    let original = live.result(|r| r["status"] == "running");
    assert!(initial.contains("Sound  x=40  page=settings/audio/device  volume=50"));
    live.input("walk 2");
    assert_eq!(live.frame(), initial.replace("x=40", "x=42"));
    let report = output(cli(&root, &["status"]));
    assert!(report.contains("Running"));
    let valid = VIEW
        .replace("Sound", "Mixer")
        .replace("        \"settings/audio/device\",\n", "");
    live.save(&valid);
    let new = live.frame();
    assert_eq!(
        new,
        initial
            .replace("x=40", "x=42")
            .replace("Sound", "Mixer")
            .replace("/device", "")
    );
    let accepted = live.result(|r| r["status"] == "updated");
    assert_eq!(accepted["pid"], original["pid"]);
    assert_eq!(accepted["changed"], 2);
    assert_eq!(accepted["loaded"], 1);
    for bad in ["missing_name".to_owned(), "wrong_".repeat(1200)] {
        live.save(&valid.replace("\"Mixer\"", &bad));
        let error = live.result(|r| {
            r["status"] == "rejected" && r["error"].as_str().unwrap().contains(&bad[..5])
        });
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .contains("view.rs:4:5: E0425")
        );
        assert_eq!(error["running"], accepted["running"]);
        assert_eq!(error["loaded"], 1);
        assert_eq!(json(&root, "check")["status"], "rejected");
    }
    live.save("fn broken(){let invalid = ;}");
    let syntax = live.result(|r| {
        r["error"]
            .as_str()
            .is_some_and(|s| s.contains("view.rs:1:"))
    });
    assert_eq!(syntax["running"], accepted["running"]);
    live.input("volume 79");
    assert_eq!(live.frame(), new.replace("volume=50", "volume=79"));
    fs::write(
        root.join("src/main.rs"),
        MAIN.replace("position: i32", "position: i64"),
    )
    .unwrap();
    live.save(&valid);
    let layout = live.result(|r| r["status"] == "rebuild_required");
    assert_eq!(layout["loaded"], 1);
    fs::write(root.join("src/main.rs"), MAIN).unwrap();
    live.save(VIEW);
    assert_eq!(
        live.frame(),
        new.replace("Mixer", "Sound")
            .replace("volume=50", "volume=79")
    );
    live.result(|r| r["loaded"] == 2);
    live.save(&format!("// harmless\n{VIEW}"));
    live.result(|r| r["status"] == "unchanged");
    assert_eq!(json(&root, "check")["changed"], 0);
    assert_eq!(json(&root, "status")["loaded"], 2);
    drop(live);
    assert_eq!(json(&root, "status")["status"], "unavailable");
    assert!(
        !fs::read_dir(root.join("target/recast"))
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("session-"))
    );
}

#[test]
fn merges_leave_local_files_and_preview_state_isolated() {
    let temp = project(true);
    let main = temp.path().join("main");
    let agent = temp.path().join("agent");
    git(
        &main,
        &["worktree", "add", "-q", "-b", "feature", "../agent"],
    );
    let mut live = Live::start(&main, true);
    let original = live.frame();
    live.input("walk 9");
    live.frame();
    live.input("volume 81");
    let before = live.frame();
    assert!(before.contains("x=49"));
    let active = live.result(|r| r["status"] == "running");
    assert_eq!(json(&agent, "status"), active);
    let edit = VIEW.replace("Sound", "Headphones");
    fs::write(agent.join("src/view.rs"), &edit).unwrap();
    let dry = json(&agent, "check");
    assert_eq!(dry["functions"], serde_json::json!(["view::title"]));
    assert_eq!(dry["status"], "checked");
    assert_eq!(json(&main, "status"), active);
    let copy = output(cli(
        &agent,
        &["preview", "--from-live", "--", "walk 8", "volume 10"],
    ));
    assert!(copy.contains("Headphones  x=57  page=settings/audio/device  volume=10"));
    assert_ne!(copy.split("pid=").last(), before.split("pid=").last());
    let clean = output(cli(&agent, &["preview"]));
    assert!(clean.contains("Headphones  x=40  page=settings/audio/device  volume=50"));
    live.input("walk 1");
    assert_eq!(live.frame(), before.replace("x=49", "x=50"));
    let change = VIEW.replace("        \"settings/audio/device\",\n", "");
    live.save(&change);
    git(&main, &["commit", "-qam", "Remove device page"]);
    let first = live.frame();
    assert_eq!(first, before.replace("x=49", "x=50").replace("/device", ""));
    live.result(|r| r["loaded"] == 1);
    let staged = output(cli(&agent, &["preview", "--from-live"]));
    assert!(staged.contains("Headphones  x=50  page=settings/audio  volume=81"));
    assert_eq!(fs::read_to_string(agent.join("src/view.rs")).unwrap(), edit);
    assert_eq!(json(&agent, "check")["changed"], 1);
    git(&agent, &["commit", "-qam", "Rename title"]);
    git(
        &main,
        &["merge", "-q", "--no-ff", "-m", "Merge feature", "feature"],
    );
    assert_eq!(live.frame(), first.replace("Sound", "Headphones"));
    let head = git(&main, &["rev-parse", "HEAD"]);
    let good = live.result(|r| r["running"] == head);
    assert_eq!(good["changed"], 1);
    assert_eq!(good["pid"], active["pid"]);
    let merged = change.replace("Sound", "Headphones");
    live.save(&merged.replace("\"Headphones\"", "missing"));
    assert_eq!(json(&main, "check")["status"], "rejected");
    assert_eq!(json(&main, "status"), good);
    git(&main, &["commit", "-qam", "Broken"]);
    live.save(&merged.replace("Headphones", "Uncommitted"));
    let rejected = live.result(|r| r["status"] == "rejected");
    assert_eq!(rejected["running"], head);
    assert_eq!(rejected["attempted"], git(&main, &["rev-parse", "HEAD"]));
    live.input("walk 1");
    assert_eq!(
        live.frame(),
        first.replace("Sound", "Headphones").replace("x=50", "x=51")
    );
    live.save(&merged.replace("Headphones", "Speakers"));
    git(&main, &["commit", "-qam", "Repair"]);
    assert_eq!(
        live.frame(),
        first.replace("Sound", "Speakers").replace("x=50", "x=51")
    );
    live.result(|r| r["loaded"] == 3);
    fs::write(
        agent.join("src/view.rs"),
        VIEW.replace("Sound", "Conflicting"),
    )
    .unwrap();
    assert_eq!(json(&agent, "check")["status"], "conflict");
    assert_eq!(json(&main, "status")["pid"], active["pid"]);
    assert!(original.contains("Sound"));
}

#[test]
fn grouped_local_imports_can_add_a_helper_without_shadowing_the_host() {
    let temp = project(false);
    let root = temp.path().join("main");
    let main = root.join("src/main.rs");
    fs::write(
        &main,
        format!("{MAIN}\nmod labels {{ pub fn existing()->&'static str {{ \"Warm\" }} }}"),
    )
    .unwrap();
    let live = Live::start(&root, false);
    let initial = live.frame();
    let grouped = VIEW
        .replace(
            "use crate::World;",
            "use crate::{labels::existing as panel_title, World};",
        )
        .replace("\"Sound\"", "panel_title()");
    live.save(&grouped);
    let first = live.result(|r| r["loaded"] == 1 || r["error"].is_string());
    assert_eq!(first["status"], "updated", "{first}");
    assert_eq!(live.frame(), initial.replace("Sound", "Warm"));
    fs::write(
        &main,
        format!(
            "{}\npub fn custom_title()->&'static str {{ \"Custom\" }}",
            fs::read_to_string(&main).unwrap()
        ),
    )
    .unwrap();
    live.result(|r| r["loaded"] == 2);
    live.save(&grouped.replace(
        "labels::existing as panel_title",
        "custom_title as panel_title",
    ));
    let second = live.result(|r| r["loaded"] == 3 || r["error"].is_string());
    assert_eq!(second["status"], "updated", "{second}");
    assert_eq!(live.frame(), initial.replace("Sound", "Custom"));
    live.save(&VIEW.replace(
        "use crate::World;",
        "use crate::custom_title as title;\nuse crate::World;",
    ));
    let collision = live.result(|r| r["error"].is_string() || r["loaded"] == 4);
    assert_eq!(collision["status"], "rebuild_required", "{collision}");
    assert!(collision["error"].as_str().unwrap().contains("title"));
    assert!(collision["suggestion"].as_str().unwrap().contains("inside"));
    live.save(&VIEW.replace("use crate::World;", "use crate::World as State;"));
    let removed = live.result(|r| r["attempted"] != collision["attempted"]);
    assert_eq!(removed["status"], "rebuild_required", "{removed}");
    live.save(VIEW);
    live.result(|r| r["loaded"] == 4);
    assert_eq!(live.frame(), initial);
}

#[test]
fn documented_public_methods_keep_working_with_missing_docs_denied() {
    let temp = project(false);
    let root = temp.path().join("main");
    let before = r#"#![deny(missing_docs)]
//! A documented screen.
/// Title renderer.
pub struct Caption;
/// Paint the current title.
pub fn draw(_world: &mut crate::World) -> String { "Original".into() }"#;
    fs::write(root.join("src/view.rs"), before).unwrap();
    let live = Live::start(&root, false);
    assert_eq!(live.frame(), "Original");
    live.save(&format!("{}\nimpl Caption {{\n/// New title.\npub fn title_text(&self) -> String {{ \"Updated\".into() }}\n}}", before.replace("\"Original\".into()", "Caption.title_text()")));
    let result = live.result(|r| r["error"].is_string() || r["loaded"] == 1);
    assert_eq!(result["status"], "updated", "{result}");
    assert_eq!(live.frame(), "Updated");
}

#[test]
fn extension_names_respect_included_items_and_opaque_generated_code() {
    for include in [
        "include!(\"helper.rs\");",
        "include!(concat!(\"helper\",\".rs\"));",
    ] {
        let temp = project(false);
        let root = temp.path().join("main");
        let before = format!("{include}\nstruct Caption;\n{VIEW}");
        fs::write(root.join("src/view.rs"), &before).unwrap();
        fs::write(
            root.join("src/helper.rs"),
            "impl Caption { pub fn prior_label(&self) -> &'static str { \"Hidden\" } }",
        )
        .unwrap();
        let live = Live::start(&root, false);
        assert!(live.frame().contains("Sound"));
        let edit = before.replace("\"Sound\"", "Caption.prior_label()");
        live.save(&format!(
            "{edit}\nimpl Caption {{ pub fn prior_label(&self) -> &'static str {{ \"Changed\" }} }}"
        ));
        let report = live.result(|r| r["error"].is_string() || r["loaded"] == 1);
        assert_eq!(report["status"], "rebuild_required", "{report}");
        assert!(
            report["error"].as_str().unwrap().contains("prior_label"),
            "{report}"
        );
        assert!(
            report["suggestion"]
                .as_str()
                .unwrap()
                .contains("free helper")
        );
        live.save(&before.replace("Sound", "Recovered"));
        assert!(live.frame().contains("Recovered"));
    }
}

#[test]
fn added_methods_obey_sibling_visibility_lints_and_shadow_checks() {
    let temp = project(false);
    let root = temp.path().join("main");
    let main = format!(
        "mod model;\n{}",
        MAIN.lines().skip(1).collect::<Vec<_>>().join("\n")
    );
    fs::write(root.join("src/main.rs"), &main).unwrap();
    let model = root.join("src/model.rs");
    let initial = r#"#![forbid(unsafe_code)]
        pub struct Model;
        pub trait InUse { fn existing_label(&self) -> &'static str; }
        impl InUse for Model { fn existing_label(&self) -> &'static str { "Original" } }
        pub fn label() -> &'static str { Model.existing_label() }"#;
    fs::write(&model, initial).unwrap();
    let view = VIEW.replace("\"Sound\"", "crate::model::label()");
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let live = Live::start(&root, false);
    let frame = live.frame();
    assert!(frame.contains("Original"));
    let method =
        "\nimpl Model { pub(super) fn fresh_caption(&self) -> &'static str { \"Updated\" } }";
    fs::write(
        &model,
        format!(
            "{initial}{}",
            method.replace("fresh_caption", "existing_label")
        ),
    )
    .unwrap();
    let frozen = live.result(|r| r["status"] != "running");
    assert_eq!(frozen["status"], "rebuild_required", "{frozen}");
    assert!(
        frozen["error"].as_str().unwrap().contains("existing_label"),
        "{frozen}"
    );
    assert!(
        frozen["suggestion"]
            .as_str()
            .unwrap()
            .contains("free helper")
    );
    fs::write(&model, format!("{initial}{method}")).unwrap();
    live.result(|r| r["loaded"] == 1);
    live.save(&view.replace(
        "crate::model::label()",
        "crate::model::Model.fresh_caption()",
    ));
    let good = live.result(|r| r["loaded"] == 2 || r["error"].is_string());
    assert_eq!(good["status"], "updated", "{good}");
    assert_eq!(live.frame(), frame.replace("Original", "Updated"));
    fs::write(
        &model,
        format!("{initial}{}", method.replace("pub(super) ", "")),
    )
    .unwrap();
    let private = live.result(|r| r["error"].is_string() || r["loaded"] == 3);
    assert_eq!(private["status"], "rejected", "{private}");
    fs::write(
        &model,
        format!(
            "{initial}{}",
            method.replace("\"Updated\"", "unsafe { \"No\" }")
        ),
    )
    .unwrap();
    let lint = live.result(|r| r["attempted"] != private["attempted"]);
    assert_eq!(lint["status"], "rejected", "{lint}");
    assert!(lint["error"].as_str().unwrap().contains("unsafe"));
    assert_eq!(lint["running"], good["running"]);
}

#[test]
fn new_world_methods_follow_callers_across_modules_and_revert_together() {
    let temp = project(true);
    let root = temp.path().join("main");
    let agent = temp.path().join("agent");
    git(&root, &["worktree", "add", "-q", "-b", "trial", "../agent"]);
    let mut live = Live::start(&root, true);
    let original = live.frame();
    live.input("walk 2");
    let walked = live.frame();
    assert_eq!(walked, original.replace("x=40", "x=42"));
    let main = MAIN.replace(
        "impl World {",
        r#"impl World {
    /// A field first read after startup.
    fn new_gain(&mut self) -> &mut u8 {
        self.fields.with("volume", || 2_u8)
    }"#,
    );
    let main = format!(
        "{main}\nimpl World {{ pub(crate) fn plus_gain(&mut self) -> u8 {{ *self.new_gain() + 3 }} }}"
    );
    let view = VIEW.replace(
        "*world.fields.with(\"volume\", || 50_u8)",
        "world.plus_gain()",
    );
    fs::write(agent.join("src/main.rs"), &main).unwrap();
    fs::write(agent.join("src/view.rs"), &view).unwrap();
    let check = json(&agent, "check");
    assert_eq!(check["status"], "checked", "{check}");
    assert_eq!(check["changed"], 3);
    let trial = output(cli(
        &agent,
        &["preview", "--from-live", "--timeout-ms", "5000"],
    ));
    assert!(
        trial.contains("x=42") && trial.contains("volume=53"),
        "{trial}"
    );
    assert_eq!(json(&root, "status")["loaded"], 0);
    git(&agent, &["commit", "-qam", "Show extra volume"]);
    git(&root, &["merge", "--ff-only", "trial"]);
    live.result(|r| r["loaded"] == 1);
    assert_eq!(live.frame(), walked.replace("volume=50", "volume=53"));
    fs::write(root.join("src/main.rs"), main.replace("+ 3", "+ 4")).unwrap();
    git(&root, &["commit", "-qam", "Adjust the method only"]);
    live.result(|r| r["loaded"] == 2);
    assert_eq!(live.frame(), walked.replace("volume=50", "volume=54"));
    fs::write(root.join("src/main.rs"), MAIN).unwrap();
    git(&root, &["commit", "-qam", "Leave a dangling call"]);
    let failed = live.result(|r| r["error"].is_string());
    assert_eq!(failed["status"], "rejected", "{failed}");
    assert!(failed["error"].as_str().unwrap().contains("plus_gain"));
    live.input("volume 55");
    assert_eq!(live.frame(), walked.replace("volume=50", "volume=59"));
    live.save(VIEW);
    git(&root, &["commit", "-qam", "Finish reverting"]);
    live.result(|r| r["loaded"] == 3);
    assert_eq!(live.frame(), walked.replace("volume=50", "volume=55"));
}

#[test]
fn documentation_and_generic_helpers_do_not_force_a_relaunch() {
    let temp = project(false);
    let root = temp.path().join("main");
    let live = Live::start(&root, false);
    let initial = live.frame();
    let main = MAIN
        .replace("A tiny game loop", "A small game loop")
        .replace("mod view;", "/// Our display.\nmod view;")
        .replace("impl World {", "/// Commands.\nimpl World {")
        .replace("fn apply(", "/// Handle one command.\n    fn apply(");
    fs::write(root.join("src/main.rs"), main).unwrap();
    let docs = live.result(|r| r["status"] != "running");
    assert_eq!(docs["status"], "unchanged", "{docs}");
    let helper = format!(
        "//! Appearance.\n{}\n/// Caption.\nfn caption<T>(f: impl Fn() -> T) -> T {{ f() }}",
        VIEW.replace("fn title()", "/// Window title.\nfn title()")
            .replace("\"Sound\"", "caption(|| \"Studio\")")
    );
    live.save(&helper);
    let active = live.result(|r| r["running"] != docs["running"] || r["error"].is_string());
    assert_eq!(active["status"], "updated", "{active}");
    assert_eq!(active["changed"], 2);
    assert_eq!(live.frame(), initial.replace("Sound", "Studio"));
    let changed = helper
        .replace("Caption.", "New caption.")
        .replace("Appearance.", "Display.");
    live.save(&changed);
    let docs = live.result(|r| r["running"] != active["running"] || r["error"].is_string());
    assert_eq!(docs["status"], "unchanged", "{docs}");
    assert_eq!(docs["loaded"], 1);
    live.save(&changed.replace(
        "caption<T>(f: impl Fn() -> T) -> T { f() }",
        "caption(_f: impl Fn() -> &'static str) -> &'static str { \"Garden\" }",
    ));
    let report = live.result(|r| r["loaded"] == 2 || r["error"].is_string());
    assert_eq!(report["pid"], active["pid"]);
    assert_eq!(report["status"], "updated", "{report}");
    assert_eq!(live.frame(), initial.replace("Sound", "Garden"));
}

#[test]
fn helpers_and_tests_work_in_an_unsafe_free_host() {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(
        root.join("src/main.rs"),
        format!("#![forbid(unsafe_code)]\n{MAIN}"),
    )
    .unwrap();
    let live = Live::start(&root, false);
    let before = live.frame();
    let next = format!(
        "{}\nfn caption()->&'static str {{ \"Spatial\" }}\n#[cfg(test)] mod tests {{ #[test] fn it_works(){{assert_eq!(super::caption(),\"Spatial\");}} }}",
        VIEW.replace("\"Sound\"", "caption()")
    );
    live.save(&next);
    assert_eq!(live.frame(), before.replace("Sound", "Spatial"));
    assert_eq!(live.result(|r| r["status"] == "updated")["changed"], 2);
    live.save(&next.replace("Spatial", "Stereo"));
    assert_eq!(live.frame(), before.replace("Sound", "Stereo"));
    live.result(|r| r["loaded"] == 2);
    live.save(&next.replace("\"Spatial\"", "missing_name"));
    let failed = live.result(|r| r["status"] == "rejected");
    assert!(failed["error"].as_str().unwrap().contains("view.rs"));
    let edit = VIEW.replace("\"Sound\"", r#"unsafe { "Sound" }"#);
    live.save(&edit);
    let lint = live.result(|r| {
        r["status"] == "rejected" && r["attempted"] != failed["attempted"] || r["loaded"] == 3
    });
    assert_eq!(lint["status"], "rejected");
    assert!(lint["error"].as_str().unwrap().contains("unsafe"));
    live.save(VIEW);
    assert_eq!(live.frame(), before);
}

#[test]
fn compiler_inputs_cover_local_libraries_includes_macros_and_build_script_env() {
    let temp = project(true);
    let root = temp.path().join("main");
    let lib = root.join("engine");
    fs::create_dir_all(lib.join("src")).unwrap();
    fs::write(
        lib.join("Cargo.toml"),
        "[package]\nname='engine'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    let engine = "pub fn quality()->&'static str {\"HD\"}\n";
    fs::write(lib.join("src/lib.rs"), engine).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(root.join("Cargo.toml"))
        .unwrap()
        .write_all(b"\nengine={path='engine'}\n")
        .unwrap();
    fs::write(
        root.join("build.rs"),
        r#"fn main(){println!("cargo:rustc-env=FEATURE_TAG=Wave");}"#,
    )
    .unwrap();
    fs::write(root.join("src/tests.rs"), "").unwrap();
    fs::write(
        root.join("src/main.rs"),
        format!("{MAIN}\n#[cfg(test)] mod tests;\n"),
    )
    .unwrap();
    fs::write(root.join("src/asset name.txt"), " loud").unwrap();
    fs::write(root.join("src/sample.bin"), [0xffu8, 0xab]).unwrap();
    let tagline = r#"macro_rules! tag { ($name:literal) => { concat!(env!("FEATURE_TAG"), $name, include_str!("asset name.txt")) }; }"#;
    let body = VIEW.replace(
        "\"Sound\"",
        r#"
        assert_eq!(engine::quality(),"HD");
        assert_eq!(include_bytes!("sample.bin"), &[255,171]);
        tag!(" one")"#,
    );
    let view = format!("{tagline}\n{body}");
    fs::write(root.join("src/view.rs"), &view).unwrap();
    output(
        command("cargo", &root)
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap(),
    );
    git(
        &root,
        &[
            "add",
            "engine",
            "src",
            "build.rs",
            "Cargo.toml",
            "Cargo.lock",
        ],
    );
    git(&root, &["commit", "-qm", "Use local inputs"]);
    let live = Live::start(&root, true);
    let original = live.frame();
    assert!(original.starts_with("Wave one loud"));
    fs::write(
        root.join("src/tests.rs"),
        "#[test] fn check(){assert!(true);}",
    )
    .unwrap();
    let good = view.replace(" one", " two");
    live.save(&good);
    git(&root, &["commit", "-qam", "Test and function changes"]);
    assert_eq!(live.frame(), original.replace("one", "two"));
    let applied = live.result(|r| r["loaded"] == 1);
    for (path, new) in [
        (
            "engine/src/lib.rs",
            "pub fn quality()->&'static str {\"SD\"}",
        ),
        ("src/asset name.txt", " quiet"),
    ] {
        let path = root.join(path);
        let previous = fs::read(&path).unwrap();
        fs::write(&path, new).unwrap();
        git(&root, &["commit", "-qam", "Change frozen inputs"]);
        let head = git(&root, &["rev-parse", "HEAD"]);
        let blocked = live.result(|r| r["attempted"] == head);
        assert_eq!(blocked["status"], "rebuild_required", "{blocked}");
        assert_eq!(blocked["running"], applied["running"]);
        fs::write(path, previous).unwrap();
    }
    fs::write(root.join("src/extra.rs"), "pub fn extra(){}").unwrap();
    live.save(&format!("mod extra;\n{good}"));
    assert_eq!(json(&root, "check")["status"], "rebuild_required");
}

#[test]
fn private_names_lifetimes_inferred_types_and_active_modules() {
    let temp = project(false);
    let root = temp.path().join("main");
    let source = r#"
use std::io::{self, BufRead};
mod a { fn helper()->u32{1} pub fn first()->u32 { helper() } }
mod b { pub fn helper()->u32 { 2 } }
use a::*;
use b::*;
mod shared { pub struct Item(pub u32); }
use shared::Item;
thread_local! { static TICKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
trait Has {type Out;}
impl Has for Item { type Out = u32; }
impl Item {
    fn choose(&self,_other:&str)->&u32{&self.0}
    fn finish(mut self)->u32{ self.0+=1; self.0 }
    fn emit(&self)-><Self as Has>::Out { self.0 + 1 }
}
#[cfg(any(unix,windows))]
mod platform;
fn calc()->u32 {
    TICKS.with(|n| n.set(n.get()+1));
    let v=[3,4].into_iter().collect::<Vec<_>>();
    let item=Item(v[0]);
    first()+helper()+platform::render(&item)+item.emit()+item.finish()+TICKS.with(|n|n.get())
}
fn main(){
    println!("{}",calc());
    for cmd in io::stdin().lock().lines().map_while(Result::ok){
        if cmd=="quit"{return;}
        println!("{}",calc());
    }
}
"#;
    fs::create_dir_all(root.join("src/platform")).unwrap();
    fs::write(root.join("src/main.rs"), source).unwrap();
    fs::write(
        root.join("src/platform.rs"),
        "mod detail; pub fn render(x:&crate::Item)->u32{detail::show(x)}",
    )
    .unwrap();
    let sub = root.join("src/platform/detail.rs");
    fs::write(
        &sub,
        "use crate::Item;pub fn show(x:&Item)->u32{*x.choose(\"x\")}",
    )
    .unwrap();
    let mut live = Live::start(&root, false);
    assert_eq!(live.frame(), "15");
    let changed = source
        .replace("+=1", "+=2")
        .replace(".0 + 1", ".0 + 2")
        .replace("[3,4]", "[4,5]")
        .replace("&self.0}", "&self.0 /* borrow */ }")
        .replace("fn calc()", "fn bonus()->u32 { 10 }\nfn calc()");
    fs::write(root.join("src/main.rs"), changed).unwrap();
    fs::write(
        &sub,
        "use crate::Item;pub fn show(x:&Item)->u32{*x.choose(\"x\")+crate::bonus()}",
    )
    .unwrap();
    let result = live.result(|r| {
        r["status"] == "rejected"
            || r["status"] == "rebuild_required"
            || r["status"] == "updated"
                && r["functions"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|x| x == "platform::detail::show"))
    });
    assert_eq!(result["status"], "updated", "{result}");
    live.input("read");
    assert_eq!(live.frame(), "31");
}

#[cfg(unix)]
#[test]
fn paused_application_does_not_accept_obsolete_acknowledgements() {
    struct Paused(String);
    impl Drop for Paused {
        fn drop(&mut self) {
            let _ = Command::new("kill").args(["-CONT", &self.0]).status();
        }
    }
    let temp = project(false);
    let root = temp.path().join("main");
    let live = Live::start(&root, false);
    let original = live.frame();
    let first = live.result(|r| r["status"] == "running");
    let pid = first["pid"].as_u64().unwrap().to_string();
    output(Command::new("kill").args(["-STOP", &pid]).output().unwrap());
    let paused = Paused(pid);
    let base = root.join("target/recast");
    let current: String = serde_json::from_slice(&fs::read(base.join("current")).unwrap()).unwrap();
    let dir = base.join(current);
    for name in ["response", "response-0"] {
        fs::write(dir.join(name), b"null").unwrap();
    }
    live.save(&VIEW.replace("Sound", "Listening"));
    let mid = live.result(|r| r["status"] != "running");
    assert_eq!(mid["status"], "activating", "{mid}");
    assert_eq!(mid["loaded"], 0);
    assert_eq!(mid["running"], first["running"]);
    assert_eq!(json(&root, "check")["status"], "busy");
    drop(paused);
    assert_eq!(live.frame(), original.replace("Sound", "Listening"));
    live.result(|r| r["loaded"] == 1);
    live.save(VIEW);
    assert_eq!(live.frame(), original);
    let latest = live.result(|r| r["loaded"] == 2);
    assert_eq!(latest["running"], first["running"]);
    assert_eq!(latest["pid"], first["pid"]);
}

#[test]
fn simultaneous_edits_do_not_bind_callers_to_an_obsolete_revision() {
    let temp = project(false);
    let root = temp.path().join("main");
    let source = format!("{VIEW}\nfn label()->&'static str {{ \"A\" }}\n");
    fs::write(root.join("src/view.rs"), &source).unwrap();
    let mut live = Live::start(&root, false);
    let original = live.frame();
    let both = source
        .replace("\"A\"", "\"B\"")
        .replace("\"Sound\"", "label()");
    live.save(&both);
    assert_eq!(live.frame(), original.replace("Sound", "B"));
    live.result(|r| r["loaded"] == 1);
    live.save(&both.replace("\"B\"", "\"C\""));
    live.result(|r| r["loaded"] == 2);
    live.input("walk 1");
    let next = live.frame();
    assert!(next.starts_with('C'), "{next}");
}

#[test]
fn follows_tracked_sources_even_when_the_lockfile_is_untracked() {
    let temp = project(true);
    let root = temp.path().join("main");
    git(&root, &["rm", "--cached", "Cargo.lock"]);
    git(&root, &["commit", "-qm", "Leave Cargo.lock local"]);
    let live = Live::start(&root, true);
    let original = live.frame();
    live.save(&VIEW.replace("Sound", "Mix"));
    git(&root, &["commit", "-qam", "Rename"]);
    assert_eq!(live.frame(), original.replace("Sound", "Mix"));
    let head = git(&root, &["rev-parse", "HEAD"]);
    live.result(|r| r["running"] == head);
}

#[test]
fn virtual_workspace_picks_the_requested_binary_and_watches_the_member() {
    let temp = project(false);
    let ws = temp.path();
    let member = ws.join("main");
    let manifest = member.join("Cargo.toml");
    let source = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, source.replace("[workspace]", "")).unwrap();
    fs::rename(member.join("Cargo.lock"), ws.join("Cargo.lock")).unwrap();
    fs::write(
        ws.join("Cargo.toml"),
        "[workspace]\nmembers=['main']\ndefault-members=['main']\nresolver='3'\n",
    )
    .unwrap();
    let live = Live::start(ws, false);
    let initial = live.frame();
    fs::write(member.join("src/view.rs"), VIEW.replace("Sound", "Volume")).unwrap();
    let current = live.result(|r| r["loaded"] == 1 || r["error"].is_string());
    assert_eq!(current["status"], "updated", "{current}");
    assert_eq!(live.frame(), initial.replace("Sound", "Volume"));
    assert_eq!(json(&member, "check")["status"], "checked");
}

#[test]
fn virtual_workspace_respects_default_members_and_never_guesses_on_ties() {
    let temp = tempfile::tempdir().unwrap();
    let ws = temp.path();
    for member in ["one", "two"] {
        let package = ws.join(member);
        fs::create_dir_all(package.join("examples")).unwrap();
        fs::write(package.join("Cargo.toml"), format!("[package]\nname='{member}'\nversion='0.1.0'\nedition='2024'\ndefault-run='game'\n[[bin]]\nname='game'\npath='entry.rs'\n[[bin]]\nname='{member}'\npath='other.rs'\n")).unwrap();
        for path in ["entry.rs", "other.rs", "examples/menu.rs"] {
            fs::write(
                package.join(path),
                format!("fn main() {{ println!(\"{member}/{path}\"); }}"),
            )
            .unwrap();
        }
    }
    let run = |dir: &Path, args: &[&str]| {
        command(CLI, dir)
            .arg("--offline")
            .args(args)
            .output()
            .unwrap()
    };
    let manifest = "[workspace]\nmembers=['one','two']\nresolver='3'\n";
    fs::write(ws.join("Cargo.toml"), manifest).unwrap();
    let ambiguous = run(ws, &["--bin", "game"]);
    assert!(!ambiguous.status.success());
    assert!(
        String::from_utf8_lossy(&ambiguous.stderr).contains("-p PACKAGE"),
        "{ambiguous:?}"
    );
    assert_eq!(output(run(ws, &["--bin", "two"])), "two/other.rs");
    assert_eq!(
        output(run(ws, &["-p", "one", "--bin", "game"])),
        "one/entry.rs"
    );
    fs::write(
        ws.join("Cargo.toml"),
        format!("{manifest}default-members=['one']\n"),
    )
    .unwrap();
    assert_eq!(output(run(ws, &[])), "one/entry.rs");
    assert_eq!(
        output(run(ws, &["--example", "menu"])),
        "one/examples/menu.rs"
    );
    assert_eq!(output(run(&ws.join("two"), &[])), "two/entry.rs");
    assert_eq!(output(run(ws, &["-p", "two"])), "two/entry.rs");
    assert_eq!(output(run(ws, &["-p", "two@0.1.0"])), "two/entry.rs");
    let absent = run(&ws.join("two"), &["--bin", "one"]);
    assert!(
        !absent.status.success(),
        "ran a different package: {absent:?}"
    );
    assert!(String::from_utf8_lossy(&absent.stderr).contains("-p PACKAGE"));
}

#[test]
fn member_with_root_level_bin_and_transitive_deps_outside_git() {
    let temp = tempfile::tempdir().unwrap();
    let ws = temp.path();
    fs::write(
        ws.join("Cargo.toml"),
        "[workspace]\nmembers=['app','mid','leaf']\nresolver='3'\n",
    )
    .unwrap();
    let root = ws.join("app");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname='recast-dashboard'\nversion='0.1.0'\nedition='2024'\n[[bin]]\nname='recast-dashboard'\npath='main.rs'\n[dependencies]\nmid={path='../mid'}\n").unwrap();
    for (name, deps, code) in [
        (
            "mid",
            "leaf={path='../leaf'}",
            "pub fn get()->u32{leaf::value()}",
        ),
        ("leaf", "", "pub fn value()->u32{4}"),
    ] {
        let lib = ws.join(name);
        fs::create_dir_all(lib.join("src")).unwrap();
        fs::write(lib.join("Cargo.toml"), format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n[dependencies]\n{deps}\n")).unwrap();
        fs::write(lib.join("src/lib.rs"), code).unwrap();
    }
    fs::write(
        root.join("main.rs"),
        r#"mod view;
fn main() {
    println!("{}",view::count());
    for command in std::io::stdin().lines().map_while(Result::ok) {
        if command == "quit" { break; }
        println!("{}",view::count());
    }
}"#,
    )
    .unwrap();
    let view = root.join("view.rs");
    fs::write(&view, "pub fn count()->u32{mid::get()}").unwrap();
    output(
        command("cargo", &root)
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap(),
    );
    let mut live = Live::start(&root, false);
    assert_eq!(live.frame(), "4");
    fs::write(&view, "pub fn count()->u32{mid::get()+1}").unwrap();
    live.result(|r| r["loaded"] == 1);
    live.input("read");
    assert_eq!(live.frame(), "5");
    fs::write(ws.join("leaf/src/lib.rs"), "pub fn value()->u32{9}").unwrap();
    assert_eq!(json(&root, "check")["status"], "rebuild_required");
}

#[test]
fn preview_reports_the_first_field_reset_without_disclosing_its_value() {
    let temp = project(true);
    let root = temp.path().join("main");
    let mut live = Live::start(&root, true);
    let initial = live.frame();
    live.input("walk 9");
    let moved = live.frame();
    assert_eq!(moved, initial.replace("x=40", "x=49"));
    let field = "*world.fields.with(\"volume\", || 50_u8)";
    let preview = || cli(&root, &["preview", "--from-live", "--timeout-ms", "5000"]);
    for (fallback, hint, excluded) in [
        (
            "world.fields.field::<String>(\"volume\")",
            "Default::default",
            "supplied fallback",
        ),
        (
            "world.fields.with(\"volume\", || String::from(\"private value\"))",
            "supplied fallback",
            "Default::default",
        ),
    ] {
        let change = format!(
            r#"{{ for _ in 0..100 {{
            let _ = {fallback};
            let _ = world.fields.field::<u8>("volume");
        }} 99 }}"#
        );
        live.save(&VIEW.replace(field, &change));
        let result = preview();
        let stderr = String::from_utf8(result.stderr.clone()).unwrap();
        assert!(output(result).contains("volume=99"));
        assert_eq!(stderr.matches("preview reset").count(), 1, "{stderr}");
        assert!(!stderr.contains(excluded), "{stderr}");
        for expected in ["volume", "u8", "String", hint, "Fields::migrate"] {
            assert!(stderr.contains(expected), "{stderr}");
        }
        assert!(
            !stderr.contains("private value") && stderr.len() < 1024,
            "{stderr}"
        );
    }
    let migrated = r#"{ world.fields.migrate("volume", |v: &u8| u32::from(*v) + 2); *world.fields.field::<u32>("volume") }"#;
    live.save(&VIEW.replace(field, migrated));
    let result = preview();
    assert!(!String::from_utf8_lossy(&result.stderr).contains("preview reset"));
    assert!(output(result).contains("volume=52"));
    live.input("walk 1");
    assert_eq!(live.frame(), initial.replace("x=40", "x=50"));
}

#[test]
fn preview_output_directory_is_disposable_and_separate_per_invocation() {
    let temp = project(true);
    let root = temp.path().join("main");
    let live = Live::start(&root, true);
    let initial = live.frame();
    let changed = VIEW.replace(
        "    \"Sound\"",
        r#"    let session = recast_state::Session::current();
    let dir = session.preview_dir().unwrap().unwrap();
    let output = dir.join("slot.save");
    std::fs::write(&output, "trial").unwrap();
    assert_eq!(std::fs::read_to_string(&output).unwrap(), "trial");
    println!("{}", dir.display());
    "Preview""#,
    );
    live.save(&changed);
    let preview = || {
        let out = output(cli(&root, &["preview", "--timeout-ms", "5000"]));
        assert!(out.contains("Preview  x=40"));
        let dir = PathBuf::from(out.lines().next().unwrap());
        assert!(!dir.exists());
        dir
    };
    assert_ne!(preview(), preview());
    live.save(&changed.replace(
        "\"Preview\"",
        "std::thread::sleep(std::time::Duration::from_secs(30)); \"Preview\"",
    ));
    let timed = cli(&root, &["preview", "--timeout-ms", "1200"]);
    assert!(
        String::from_utf8_lossy(&timed.stderr).contains("preview timed out"),
        "{timed:?}"
    );
    let path = String::from_utf8(timed.stdout).unwrap();
    let private = PathBuf::from(path.trim());
    assert!(private.is_absolute() && !private.exists(), "{private:?}");
    assert!(!root.join("slot.save").exists());
    assert_eq!(json(&root, "status")["loaded"], 0);
    assert!(initial.contains("Sound"));
}

#[test]
fn timed_preview_reaps_only_its_private_process() {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(
        root.join("src/main.rs"),
        MAIN.replace(
            "let mut once = session.is_preview();",
            "let mut once = false;",
        ),
    )
    .unwrap();
    let mut live = Live::start(&root, false);
    let first = live.frame();
    let attempt = cli(&root, &["preview", "--timeout-ms", "300"]);
    assert!(!attempt.status.success());
    assert!(
        String::from_utf8_lossy(&attempt.stderr).contains("preview timed out"),
        "{attempt:?}"
    );
    assert_ne!(String::from_utf8(attempt.stdout).unwrap().trim(), first);
    live.input("walk 1");
    assert_eq!(live.frame(), first.replace("x=40", "x=41"));
    let base = root.join("target/recast");
    let current: String = serde_json::from_slice(&fs::read(base.join("current")).unwrap()).unwrap();
    assert_eq!(
        fs::read_dir(base.join(current).join("requests"))
            .unwrap()
            .count(),
        0
    );
}

#[cfg(unix)]
#[test]
fn killing_watcher_does_not_leave_its_application_running() {
    let temp = project(false);
    let root = temp.path().join("main");
    let mut live = Live::start(&root, false);
    live.frame();
    live.proc.kill().unwrap();
    let closed = live.lines.recv_timeout(Duration::from_secs(3));
    // On an older watcher, allow the test process to shut down cleanly.
    if closed == Err(mpsc::RecvTimeoutError::Timeout) {
        live.input("quit");
    }
    assert_eq!(closed, Err(mpsc::RecvTimeoutError::Disconnected));
}

#[test]
fn macro_use_and_shadowing_preserve_textual_order_in_edits() {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(
        root.join("src/macros.rs"),
        r#"macro_rules! render { ($s:expr) => { concat!("old ", $s) }; }"#,
    )
    .unwrap();
    let main = MAIN.replace(
        "mod view;",
        r#"
#[macro_use]
mod macros;
mod view;
macro_rules! render { ($s:expr) => { concat!("new ", $s) }; }
fn later()->&'static str { render!("sound") }
"#,
    );
    fs::write(root.join("src/main.rs"), &main).unwrap();
    let source = VIEW.replace("\"Sound\"", "render!(\"view\")");
    fs::write(root.join("src/view.rs"), &source).unwrap();
    let live = Live::start(&root, false);
    let original = live.frame();
    assert!(original.starts_with("old view"));
    live.save(&source.replace(
        "render!(\"view\")",
        r#"{assert_eq!(crate::later(),"new sound"); render!("label")}"#,
    ));
    let report = live.result(|r| r["loaded"] == 1 || r["error"].is_string());
    assert_eq!(report["status"], "updated", "{report}");
    assert_eq!(live.frame(), original.replace("old view", "old label"));
    fs::write(
        root.join("src/main.rs"),
        main.replace("render!(\"sound\")", "render!(\"audio\")"),
    )
    .unwrap();
    live.save(&source.replace("render!(\"view\")", "crate::later()"));
    let report = live.result(|r| r["loaded"] == 2 || r["error"].is_string());
    assert_eq!(report["status"], "updated", "{report}");
    assert_eq!(live.frame(), original.replace("old view", "new audio"));
}

#[test]
fn cargo_generated_sources_stay_outside_follow_even_with_a_custom_target() {
    let temp = project(true);
    let root = temp.path().join("main");
    fs::create_dir(root.join(".cargo")).unwrap();
    fs::write(
        root.join(".cargo/config.toml"),
        "[build]\ntarget-dir='build'\n",
    )
    .unwrap();
    fs::write(
        root.join("build.rs"),
        r#"fn main() {
        std::fs::write(std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("gen.rs"),
                       "const TITLE:&str = \"Custom\";").unwrap();
    }"#,
    )
    .unwrap();
    let view = format!(
        r#"include!(concat!(env!("OUT_DIR"), "/gen.rs"));
{}"#,
        VIEW.replace("\"Sound\"", "TITLE")
    );
    fs::write(root.join("src/view.rs"), &view).unwrap();
    git(
        &root,
        &["add", ".cargo/config.toml", "build.rs", "src/view.rs"],
    );
    git(&root, &["commit", "-qm", "Use a custom target directory"]);
    let live = Live::start(&root, true);
    let original = live.frame();
    assert!(original.starts_with("Custom"));
    live.save(&view.replace("    TITLE", "    \"Music\""));
    git(&root, &["commit", "-qam", "Edit title"]);
    assert_eq!(live.frame(), original.replace("Custom", "Music"));
}

#[test]
fn non_git_nested_standalone_packages_have_separate_sessions() {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(
        temp.path().join("Cargo.toml"),
        "[package]\nname='unrelated'\nversion='0.1.0'\n",
    )
    .unwrap();
    let live = Live::start(&root, false);
    live.frame();
    assert_eq!(json(temp.path(), "status")["status"], "unavailable");
    assert_eq!(json(&root, "status")["status"], "running");
}

fn check_app(main: &str, title: &str, expected: &str) {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(root.join("src/main.rs"), main).unwrap();
    let view = VIEW.replace("\"Sound\"", title);
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let live = Live::start(&root, false);
    let proof = live.frame();
    assert!(proof.starts_with("Sound"), "{proof}");
    live.save(&view.replace("Sound", expected));
    let report = live.result(|r| r["loaded"] == 1 || r["error"].is_string());
    assert_eq!(report["status"], "updated", "{report}");
    assert_eq!(live.frame(), proof.replace("Sound", expected));
}

#[test]
fn generated_aliases_respect_strict_import_lints() {
    let main = format!(
        "#![forbid(unused_imports,unsafe_code)]\n{MAIN}\n#[allow(dead_code)]fn unused(){{}}"
    );
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(root.join("src/main.rs"), main).unwrap();
    let view = format!(
        "fn label()->&'static str {{ \"Sound\" }}\n{}",
        VIEW.replace("\"Sound\"", "label()")
    );
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let live = Live::start(&root, false);
    let original = live.frame();
    live.save(&view.replace("Sound", "Test"));
    let report = live.result(|r| r["loaded"] == 1 || r["error"].is_string());
    assert_eq!(report["status"], "updated", "{report}");
    assert_eq!(live.frame(), original.replace("Sound", "Test"));
    live.save(&view.replace("\"Sound\"", "unsafe { \"Bad\" }"));
    let error = live.result(|r| r["error"].is_string() || r["loaded"] == 2);
    assert!(error["error"].as_str().unwrap().contains("unsafe"));
}

#[test]
fn callback_lifetimes_and_pinned_receivers_do_not_break_the_host() {
    let main = format!(
        r#"{MAIN}
struct Value(u32);
impl Value {{
    fn make(&self) -> Box<dyn Fn(&str) -> &str> {{ Box::new(|s| s) }}
    fn get(self: std::pin::Pin<&Self>, _o:&str)->&u32 {{ &self.get_ref().0 }}
}}
"#
    );
    check_app(
        &main,
        r#"{ let x=crate::Value(7); assert_eq!(*std::pin::Pin::new(&x).get("x"),7); assert_eq!(x.make()("ok"),"ok"); "Sound" }"#,
        "Callback",
    );
}

#[test]
fn thread_local_without_semicolon_and_function_local_state() {
    let main = format!(
        r#"{MAIN}
thread_local! {{ static COUNT: std::cell::Cell<u32> = const {{ std::cell::Cell::new(5) }} }}
"#
    );
    check_app(
        &main,
        r#"{ assert_eq!(crate::COUNT.with(|v|v.get()),5); "Sound" }"#,
        "Counter",
    );
    let temp = project(false);
    let root = temp.path().join("main");
    let initial = VIEW.replace("\"Sound\"",r#"{ thread_local!{static C:std::cell::Cell<u8>=const{std::cell::Cell::new(0)};} C.with(|v|v.set(9)); "Sound" }"#);
    fs::write(root.join("src/view.rs"), &initial).unwrap();
    let live = Live::start(&root, false);
    live.frame();
    live.save(&initial.replace("Sound", "Counter"));
    let result = live.result(|r| r["error"].is_string() || r["loaded"] == 1);
    assert_eq!(result["status"], "rebuild_required", "{result}");
}

#[test]
fn includes_follow_the_call_site_and_ignore_inactive_code() {
    let temp = project(false);
    let root = temp.path().join("main");
    let main = MAIN.replace(
        "mod view;",
        r#"
#[cfg(any())]
fn disabled() -> &'static str { include_str!("../../outside.txt") }
#[macro_export]
macro_rules! get_label { () => { include_str!("data.txt",) }; }
mod view;"#,
    );
    fs::write(root.join("src/main.rs"), main).unwrap();
    fs::create_dir(root.join("src/view")).unwrap();
    fs::remove_file(root.join("src/view.rs")).unwrap();
    fs::write(root.join("src/view/data.txt"), "Sound").unwrap();
    fs::write(root.join("src/view/constants.rs"), "const NUMBER:u32=77;").unwrap();
    let path = root.join("src/view/mod.rs");
    let source = format!(
        "include!(\"constants.rs\");\n{}",
        VIEW.replace("\"Sound\"", r#"{ assert_eq!(NUMBER,77); get_label!() }"#)
    );
    fs::write(&path, &source).unwrap();
    let live = Live::start(&root, false);
    let old = live.frame();
    fs::write(
        &path,
        source.replace(
            "assert_eq!(NUMBER,77); get_label!()",
            r#"assert_eq!(NUMBER,77); assert_eq!(get_label!(), "Sound"); "New""#,
        ),
    )
    .unwrap();
    let report = live.result(|r| r["loaded"] == 1 || r["error"].is_string());
    assert_eq!(report["status"], "updated", "{report}");
    assert_eq!(live.frame(), old.replace("Sound", "New"));
}

#[test]
fn private_items_do_not_leak_through_glob_imports() {
    let main = format!(
        r#"{MAIN}
mod left {{
    const K:u32=3; static N:u32=7; struct Data(u32); type Number=u32;
    fn hidden<T>(x:T)->T{{x}} pub(self) fn limited()->u32{{ 5 }}
    pub fn one()->u32 {{ let d=Data(K); let n:Number=hidden(N); d.0+n+limited() }}
}}
mod right {{
    pub const K:u32=4; pub static N:u32=9; pub struct Data(pub u32); pub type Number=u32;
    pub fn hidden()->u32{{1}} pub fn limited()->u32{{ 6 }}
}}
use left::*;
use right::*;
fn result()->Number {{ one()+hidden()+limited()+K+N+Data(1).0 }}
"#
    );
    check_app(
        &main,
        r#"{ assert_eq!(crate::result(),36); "Sound" }"#,
        "Glob",
    );
}

#[test]
fn duplicate_cfg_declarations_share_the_active_module() {
    let main = MAIN.replace(
        "mod view;",
        "#[cfg(unix)] mod view;\n#[cfg(windows)] mod view;",
    );
    check_app(&main, "\"Sound\"", "Cfg");
}

#[test]
fn listener_failure_cannot_leave_agents_waiting_forever() {
    let temp = project(false);
    let root = temp.path().join("main");
    let mut live = Live::start(&root, false);
    let initial = live.frame();
    let base = root.join("target/recast");
    let current: String = serde_json::from_slice(&fs::read(base.join("current")).unwrap()).unwrap();
    let dir = base.join(current);
    fs::write(dir.join("update"), "malformed").unwrap();
    thread::sleep(Duration::from_millis(100));
    live.save(&VIEW.replace("Sound", "Never"));
    let start = Instant::now();
    let report =
        live.result(|r| r["error"].is_string() || start.elapsed() > Duration::from_secs(3));
    assert_eq!(report["status"], "activation_unknown", "{report}");
    assert!(report["error"].as_str().unwrap().contains("listener"));
    assert_eq!(json(&root, "check")["status"], "activation_unknown");
    live.input("walk 3");
    assert_eq!(live.frame(), initial.replace("x=40", "x=43"));
}
#[test]

fn regression_macro_use_dir_module_then_include() {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::create_dir(root.join("src/macros")).unwrap();
    fs::write(
        root.join("src/macros/mod.rs"),
        "macro_rules! m { () => { 1 } }",
    )
    .unwrap();
    fs::write(root.join("src/data.txt"), "Sound").unwrap();
    let main = MAIN.replace(
        "mod view;",
        "#[macro_use]\nmod macros;\nconst DATA: &str = include_str!(\"data.txt\");\nmod view;",
    );
    fs::write(root.join("src/main.rs"), &main).unwrap();
    let view = VIEW.replace("\"Sound\"", "{ let _ = m!(); crate::DATA }");
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let live = Live::start(&root, false);
    let proof = live.frame();
    assert!(proof.starts_with("Sound"), "{proof}");
}

#[test]
fn regression_private_struct_debug_name() {
    let temp = project(false);
    let root = temp.path().join("main");
    let view = format!(
        "#[derive(Debug)] struct Data(u32);\n{}",
        VIEW.replace(
            "\"Sound\"",
            "Box::leak(format!(\"{:?}\", Data(1)).into_boxed_str())"
        )
    );
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let live = Live::start(&root, false);
    let proof = live.frame();
    assert!(proof.starts_with("Data(1)"), "{proof}");
}

#[test]
fn regression_module_level_deny_unused() {
    let temp = project(false);
    let root = temp.path().join("main");
    let view = format!(
        "#![deny(unused_imports)]\n#[allow(dead_code)] fn unused() {{}}\n{}",
        VIEW
    );
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let live = Live::start(&root, false);
    let proof = live.frame();
    assert!(proof.starts_with("Sound"), "{proof}");
}

#[test]
fn regression_lints_follow_the_module_into_live_code() {
    for (outer, inner) in [
        ("", "#![forbid(unsafe_code)]"),
        ("#[forbid(unsafe_code)]", ""),
    ] {
        let temp = project(false);
        let root = temp.path().join("main");
        fs::write(
            root.join("src/main.rs"),
            MAIN.replace("mod view;", &format!("{outer} mod view;")),
        )
        .unwrap();
        let view = format!("{inner}\n{VIEW}");
        fs::write(root.join("src/view.rs"), &view).unwrap();
        let live = Live::start(&root, false);
        let original = live.frame();
        live.save(&view.replace("\"Sound\"", "unsafe { \"Bad\" }"));
        let report = live.result(|r| r["error"].is_string() || r["loaded"] == 1);
        assert_eq!(report["status"], "rejected", "{report}");
        assert!(
            report["error"].as_str().unwrap().contains("unsafe"),
            "{report}"
        );
        live.save(&view.replace("Sound", "Fixed"));
        assert_eq!(live.frame(), original.replace("Sound", "Fixed"));
    }
}

#[test]
fn regression_attributes_and_relative_paths_in_the_same_crate() {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(root.join("src/doc.txt"), "Sound").unwrap();
    let main = format!(
        "#![doc = include_str!(\"doc.txt\")]\n#![forbid(unused_macros)]\n{}",
        MAIN.replace("mod view;", "#[doc = include_str!(\"doc.txt\")]\nmod view;")
    );
    fs::write(root.join("src/main.rs"), main).unwrap();
    let view = VIEW.replace("\"Sound\"", "include_str!(\"doc.txt\")");
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let live = Live::start(&root, false);
    let initial = live.frame();
    assert!(initial.starts_with("Sound"), "{initial}");
    live.save(&view.replace(
        "include_str!(\"doc.txt\")",
        "concat!(include_str!(\"doc.txt\"), \"s\")",
    ));
    let report = live.result(|r| r["error"].is_string() || r["loaded"] == 1);
    assert_eq!(report["status"], "updated", "{report}");
    assert_eq!(live.frame(), initial.replace("Sound", "Sounds"));
}

#[test]
fn regression_item_includes_bind_names_in_both_inline_and_external_modules() {
    let temp = project(true);
    let root = temp.path().join("main");
    fs::write(
        root.join("src/defs.rs"),
        r#"use std::collections::BTreeMap; macro_rules! tag { () => { "Sound" }; }"#,
    )
    .unwrap();
    fs::write(root.join("src/constants.rs"), "const K:u32=42;").unwrap();
    let main = format!(
        r#"{MAIN}
mod left {{
    include!("constants.rs");
    pub fn number()->u32 {{ K }}
}}
mod right {{ pub const K:u32=3; }}
use left::*;
use right::*;
fn total()->u32 {{number()+K}}
"#
    );
    fs::write(root.join("src/main.rs"), &main).unwrap();
    let view = format!(
        "include!(\"defs.rs\");\n{}",
        VIEW.replace(
            "\"Sound\"",
            r#"{let _v = BTreeMap::<u8,u8>::new(); assert_eq!(crate::total(),45); tag!()}"#
        )
    );
    fs::write(root.join("src/view.rs"), &view).unwrap();
    git(&root, &["add", "src"]);
    git(&root, &["commit", "-qm", "Include declarations"]);
    let live = Live::start(&root, true);
    let initial = live.frame();
    assert!(initial.starts_with("Sound"));
    fs::write(root.join("src/main.rs"), main.replace("{ K }", "{ K + 1 }")).unwrap();
    live.save(&view.replace("45); tag!()", r#"46); concat!(tag!(), "s")"#));
    git(&root, &["commit", "-qam", "Edit both modules"]);
    let report = live.result(|r| r["error"].is_string() || r["loaded"] == 1);
    assert_eq!(report["changed"], 2);
    assert_eq!(report["status"], "updated", "{report}");
    assert_eq!(live.frame(), initial.replace("Sound", "Sounds"));
}

#[test]
fn regression_tls_and_private_modules_do_not_escape_through_globs() {
    let main = format!(
        r#"{MAIN}
mod left {{
    mod inner {{pub fn get()->u32 {{2}}}}
    thread_local! {{ static X:std::cell::Cell<u32> = const {{std::cell::Cell::new(3)}} }}
    pub fn local()->u32 {{ inner::get()+X.with(|x|x.get()) }}
}}
mod right {{
    pub mod inner {{pub fn get()->u32 {{5}}}}
    pub const X:u32=7;
}}
use left::*;
use right::*;
fn total()->u32 {{ local()+X+inner::get() }}
"#
    );
    check_app(
        &main,
        r#"{assert_eq!(crate::total(),17);"Sound"}"#,
        "Scoped",
    );
}

#[test]
fn regression_inactive_first_cfg_keeps_macro_imports_and_lints() {
    let temp = project(false);
    let root = temp.path().join("main");
    let main = MAIN.replace(
        "mod view;",
        r#"
#[cfg(any())] mod macros;
#[cfg(all())] #[macro_use] mod macros;
#[cfg(any())] mod view;
#[cfg(all())] mod view;
"#,
    );
    fs::write(
        root.join("src/main.rs"),
        format!("#![deny(unused_variables)]\n{main}"),
    )
    .unwrap();
    fs::write(
        root.join("src/macros.rs"),
        "macro_rules! label { ($s:expr)=>{ $s }; }",
    )
    .unwrap();
    let view = format!(
        "#![allow(unused_variables)]\n{}",
        VIEW.replace("\"Sound\"", r#"{let unused = 1; label!("Sound")}"#)
    );
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let live = Live::start(&root, false);
    let original = live.frame();
    live.save(&view.replace("Sound", "New"));
    let report = live.result(|r| r["error"].is_string() || r["loaded"] == 1);
    assert_eq!(report["status"], "updated", "{report}");
    assert_eq!(live.frame(), original.replace("Sound", "New"));
}

#[test]
fn first_frame_follows_the_published_pid_and_status() {
    let temp = project(false);
    let root = temp.path().join("main");
    // The application itself checks, before its first frame, that the session
    // already names this process and has accepted the baseline.
    let main = MAIN.replacen(
        "fn main() -> io::Result<()> {",
        r#"fn main() -> io::Result<()> {
    if let Some(dir) = std::env::var_os("RECAST_SESSION") {
        let dir = std::path::Path::new(&dir);
        assert!(dir.join("accepted.json").is_file());
        println!("{}", std::fs::read_to_string(dir.join("status.json"))?);
    }"#,
        1,
    );
    fs::write(root.join("src/main.rs"), main).unwrap();
    let live = Live::start(&root, false);
    let at_entry: Value = serde_json::from_str(&live.frame()).unwrap();
    let frame = live.frame();
    assert!(frame.starts_with("Sound"), "{frame}");
    let status = json(&root, "status");
    let pid: u64 = frame.rsplit("pid=").next().unwrap().trim().parse().unwrap();
    assert_eq!(at_entry["pid"], pid, "{at_entry}");
    assert_eq!(status["pid"], pid, "{status}");
}

#[test]
fn regression_cargo_import_and_naming_lints() {
    let temp = project(false);
    let root = temp.path().join("main");
    let manifest = root.join("Cargo.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest,format!("{original}\n[lints.rust]\nunused_imports='forbid'\nnon_upper_case_globals='deny'\nnon_camel_case_types='deny'\n")).unwrap();
    let view = format!(
        "#![forbid(unused_imports)]\n#[allow(dead_code)]fn unused(){{}}\nstruct Label(u32);\nconst GOOD:u32=13;\n{}",
        VIEW.replace(
            "\"Sound\"",
            r#"{let Label(x)=Label(GOOD); assert_eq!(x,13); "Sound"}"#
        )
    );
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let live = Live::start(&root, false);
    let original = live.frame();
    live.save(&view.replace("Sound", "Fixed"));
    let report = live.result(|r| r["error"].is_string() || r["loaded"] == 1);
    assert_eq!(report["status"], "updated", "{report}");
    assert_eq!(live.frame(), original.replace("Sound", "Fixed"));
}

#[test]
fn regression_excluded_package_does_not_share_the_workspace_session() {
    let temp = project(false);
    let root = temp.path().join("main");
    let manifest = root.join("Cargo.toml");
    let source = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, source.replace("[workspace]", "")).unwrap();
    fs::write(
        temp.path().join("Cargo.toml"),
        "[workspace]\nexclude=['main']\nresolver='3'\n",
    )
    .unwrap();
    let live = Live::start(&root, false);
    live.frame();
    assert_eq!(json(&root, "status")["status"], "running");
    assert_eq!(json(temp.path(), "status")["status"], "unavailable");
}

#[test]
fn cargo_forbid_unsafe_applies_to_edits_without_blocking_the_linker() {
    let temp = project(false);
    let root = temp.path().join("main");
    let manifest = root.join("Cargo.toml");
    let old = fs::read_to_string(&manifest).unwrap();
    fs::write(
        manifest,
        format!("{old}\n[lints.rust]\nunsafe_code='forbid'\n"),
    )
    .unwrap();
    let live = Live::start(&root, false);
    let original = live.frame();
    live.save(&VIEW.replace(
        "\"Sound\"",
        r#"{ #[allow(unsafe_code)] let v=unsafe { "Bad" }; v }"#,
    ));
    let report = live.result(|r| r["error"].is_string() || r["loaded"] == 1);
    assert_eq!(report["status"], "rejected", "{report}");
    assert!(report["error"].as_str().unwrap().contains("unsafe_code"));
    live.save(&VIEW.replace("Sound", "OK"));
    assert_eq!(live.frame(), original.replace("Sound", "OK"));
}

#[test]
fn file_and_module_names_are_stable_across_edits() {
    check_app(
        MAIN,
        r#"{assert!(file!().replace('\\',"/").ends_with("src/view.rs")); assert_eq!(module_path!(),"recast_dashboard::view"); "Sound"}"#,
        "Same",
    );
}

#[test]
fn accepted_edits_share_only_overridden_slots_and_survive_rejection() {
    let temp = project(false);
    let root = temp.path().join("main");
    let live = Live::start(&root, false);
    let first = live.frame();
    let base = root.join("target/recast");
    let current: String = serde_json::from_slice(&fs::read(base.join("current")).unwrap()).unwrap();
    let path = base.join(current).join("accepted.json");
    let read = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    let initial = read();
    assert_eq!(initial["applied"]["bodies"], serde_json::json!({}));
    let edit = VIEW.replace("\"Sound\"", "fresh_caption()")
        + "\nfn fresh_caption() -> &'static str { \"Studio\" }\n";
    live.save(&edit);
    assert_eq!(live.frame(), first.replace("Sound", "Studio"));
    let active = live.result(|r| r["loaded"] == 1);
    let saved = read();
    assert_eq!(saved["source"]["id"], active["running"]);
    assert_eq!(saved["applied"]["bodies"].as_object().unwrap().len(), 1);
    assert!(saved["applied"]["extra"]["view::fresh_caption"].is_string());
    assert_eq!(json(&root, "check")["changed"], 0);

    live.save(&edit.replace("\"Studio\"", "missing_function()"));
    live.result(|r| r["status"] == "rejected");
    assert_eq!(read(), saved);
    let check = json(&root, "check");
    assert_eq!(check["status"], "rejected", "{check}");
    assert_eq!(check["changed"], 2);
    live.save(VIEW);
    assert_eq!(live.frame(), first);
    live.result(|r| r["loaded"] == 2);
    assert_eq!(read(), initial);
    assert_eq!(json(&root, "check")["changed"], 0);
}

#[test]
fn nested_edits_checks_and_reverts_keep_the_same_slots_across_processes() {
    let temp = project(true);
    let root = temp.path().join("main");
    fs::write(
        root.join("src/main.rs"),
        MAIN.replace("mod view;", "mod rules; mod view;"),
    )
    .unwrap();
    fs::create_dir(root.join("src/rules")).unwrap();
    let rule = root.join("src/rules/volume.rs");
    let original = "pub fn label() -> &'static str { \"Sound\" }";
    fs::write(&rule, original).unwrap();
    fs::write(
        root.join("src/rules.rs"),
        "mod volume; pub fn title() -> &'static str { volume::label() }",
    )
    .unwrap();
    let view = VIEW.replace("\"Sound\"", "crate::rules::title()");
    fs::write(root.join("src/view.rs"), &view).unwrap();
    git(&root, &["add", "src"]);
    git(&root, &["commit", "-qm", "Nested rules"]);
    let mut live = Live::start(&root, true);
    let first = live.frame();
    live.input("walk 4");
    let moved = live.frame();
    assert_eq!(moved, first.replace("x=40", "x=44"));
    live.save(&view.replace("  page=", "  screen="));
    git(
        &root,
        &["commit", "-qam", "Edit the sibling after the nested rules"],
    );
    let renamed = moved.replace("  page=", "  screen=");
    assert_eq!(live.frame(), renamed);
    live.result(|r| r["loaded"] == 1);
    fs::write(&rule, original.replace("Sound", "Mixer")).unwrap();
    let check = json(&root, "check");
    assert_eq!(check["status"], "checked", "{check}");
    assert_eq!(check["functions"][0], "rules::volume::label");
    assert_eq!(check["changed"], 1);
    let preview = output(cli(
        &root,
        &[
            "preview",
            "--from-live",
            "--timeout-ms",
            "5000",
            "--",
            "walk 1",
        ],
    ));
    assert_eq!(
        preview.split("  pid=").next(),
        renamed
            .replace("Sound", "Mixer")
            .replace("x=44", "x=45")
            .split("  pid=")
            .next()
    );
    assert_eq!(json(&root, "status")["loaded"], 1);
    git(&root, &["commit", "-qam", "Change the nested rule"]);
    assert_eq!(live.frame(), renamed.replace("Sound", "Mixer"));
    live.result(|r| r["loaded"] == 2);
    fs::write(&rule, original).unwrap();
    git(&root, &["commit", "-qam", "Revert only the nested rule"]);
    assert_eq!(live.frame(), renamed);
    live.result(|r| r["loaded"] == 3);
    live.save(&view);
    git(&root, &["commit", "-qam", "Revert the sibling too"]);
    assert_eq!(live.frame(), moved);
    let final_report = live.result(|r| r["loaded"] == 4);
    assert_eq!(final_report["pid"], check["pid"]);
}
