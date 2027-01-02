//! Programs change files without saying so. Those changes need verification
//! like the ones made by file tools.

mod common;

use common::TempDir;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tea_core::{RunConfig, Runner};
use tea_llm::mock::MockProvider as Mock;
use tea_llm::provider::StreamEvent;
use tea_protocol::EventLog;
use tea_tools::tool::ToolCtx;
use tokio_util::sync::CancellationToken;

struct Session {
    dir: TempDir,
    log: Arc<Mutex<EventLog>>,
    cfg: RunConfig,
    checks: Vec<String>,
}

impl Session {
    /// The project's own check passes while `ok.txt` exists.
    fn new() -> Self {
        let check = if cfg!(windows) { "if not exist ok.txt exit 1" } else { "test -f ok.txt" };
        Self { dir: TempDir::new("programs"), log: Arc::new(Mutex::new(EventLog::new("programs"))), cfg: RunConfig::new("mock"), checks: vec![check.into()] }
    }

    fn write(&self, name: &str) {
        std::fs::write(self.dir.path().join(name), "x\n").unwrap();
    }

    async fn run(&self, script: Vec<Vec<StreamEvent>>) {
        let artifacts = self.dir.path().join("artifacts");
        let mut ctx = ToolCtx::new(self.dir.path(), artifacts.clone());
        ctx.verify_commands = self.checks.clone();
        let tools = Arc::new(tea_tools::default_registry(artifacts));
        Runner::new(Arc::new(Mock::new(script)), tools, self.log.clone(), ctx).run_turn("go", &self.cfg, CancellationToken::new()).await;
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        self.log.lock().unwrap().events().iter().filter(|e| e.kind == kind).map(|e| e.data.clone()).collect()
    }

    fn verified(&self) -> String {
        self.events("turn/ended")[0]["verified"].as_str().unwrap().to_string()
    }
}

fn shell(id: &str, command: &str) -> Vec<StreamEvent> {
    Mock::tool_call(id, "shell", json!({"command": command}))
}

fn write(id: &str, text: &str) -> Vec<StreamEvent> {
    Mock::tool_call(id, "write", json!({"path": "app.py", "content": text}))
}

#[tokio::test]
async fn a_source_file_written_by_a_command_has_to_pass_the_checks() {
    let s = Session::new();
    s.run(vec![shell("s", "echo x> app.py"), Mock::text("done")]).await;
    assert_eq!(s.verified(), "failed");
    let changed = s.events("workspace/changed");
    assert_eq!(changed.len(), 1);
    assert_eq!((&changed[0]["call_id"], &changed[0]["files"]), (&json!("s"), &json!([{"path": "app.py", "change": "created"}])));
    assert_eq!(s.events("deliverables/changed")[0]["files"][0]["path"], "app.py");

    let s = Session::new();
    s.write("ok.txt");
    s.run(vec![shell("s", "echo x> app.py"), Mock::text("done")]).await;
    assert_eq!(s.verified(), "passed");
}

#[tokio::test]
async fn a_command_that_edits_after_the_checks_makes_them_run_again() {
    let s = Session::new();
    s.write("ok.txt");
    let break_it = if cfg!(windows) { "del ok.txt& echo y>> app.py" } else { "rm ok.txt; echo y>> app.py" };
    s.run(vec![write("w", "x"), Mock::tool_call("v", "verify", json!({})), shell("s", break_it), Mock::text("done")]).await;
    assert_eq!(s.events("verify/result")[0]["status"], "passed");
    assert_eq!(s.verified(), "failed");
}

#[tokio::test]
async fn what_a_program_prints_or_looks_at_is_no_edit() {
    let s = Session::new();
    s.write("app.py");
    s.run(vec![shell("s", "echo x> report.txt"), shell("t", "echo {}> results.json"), Mock::text("done")]).await;
    assert_eq!(s.verified(), "not_required");
    assert!(s.events("workspace/changed").is_empty());
}

#[tokio::test]
async fn switching_branches_is_no_edit() {
    let s = Session::new();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args).current_dir(s.dir.path()).output();
        out.is_ok_and(|out| out.status.success())
    };
    if !git(&["init", "-q"]) {
        eprintln!("skipped: git is not available");
        return;
    }
    s.write("app.py");
    assert!(git(&["add", "app.py"]) && git(&["commit", "-qm", "one"]) && git(&["checkout", "-qb", "other"]));
    s.write("more.py");
    assert!(git(&["add", "more.py"]) && git(&["commit", "-qm", "two"]));
    s.run(vec![shell("s", "git checkout -q HEAD~1"), Mock::text("done")]).await;
    assert!(!s.dir.path().join("more.py").exists());
    assert_eq!(s.events("workspace/changed")[0]["from_git"], true);
    assert_eq!(s.verified(), "not_required");
}

#[tokio::test]
async fn a_background_job_is_seen_when_it_is_waited_for() {
    let s = Session::new();
    let slow = if cfg!(windows) { "ping -n 2 127.0.0.1 >nul& echo x> app.py" } else { "sleep 0.5; echo x> app.py" };
    let start = Mock::tool_call("s", "shell", json!({"command": slow, "background": true}));
    s.run(vec![start, Mock::tool_call("j", "job", json!({"action": "wait", "id": "job_1"})), Mock::text("done")]).await;
    assert_eq!(s.events("workspace/changed")[0]["call_id"], "j");
    assert_eq!(s.verified(), "failed");
}

#[tokio::test]
async fn a_command_picked_by_the_model_does_not_replace_the_checks() {
    let s = Session::new();
    let pick = |id: &str| Mock::tool_call(id, "verify", json!({"commands": ["echo ok"]}));
    s.run(vec![write("w", "x"), pick("v"), Mock::text("All tests passed."), pick("v2"), Mock::text("All tests passed.")]).await;
    let results: Vec<(Value, Value)> = s.events("verify/result").iter().map(|e| (e["call_id"].clone(), e["status"].clone())).collect();
    let expected = [("v", "passed"), ("auto_verify_1", "failed"), ("v2", "passed"), ("auto_verify_2", "failed")];
    assert_eq!(results, expected.map(|(id, status)| (json!(id), json!(status))));
    let picked: Vec<Value> = s.events("verify/result").iter().filter(|e| e["project"] == false).map(|e| e["call_id"].clone()).collect();
    assert_eq!(picked, ["v", "v2"]);
    assert_eq!(s.verified(), "failed");
}

#[tokio::test]
async fn checks_that_take_too_long_are_started_once() {
    let mut s = Session::new();
    s.checks = vec![if cfg!(windows) { "ping -n 20 127.0.0.1 >nul" } else { "sleep 20" }.into()];
    s.cfg.step_timeout_ms = 500;
    s.run(vec![write("w", "x"), Mock::text("done"), Mock::text("done"), Mock::text("done")]).await;
    assert_eq!(s.events("verify/auto").len(), 1);
    assert_eq!(s.verified(), "failed");
}

#[tokio::test]
async fn the_same_test_command_may_run_after_every_edit() {
    let s = Session::new();
    s.write("ok.txt");
    let steps = (1..=6).flat_map(|i| [write(&format!("w{i}"), &format!("version = {i}")), shell(&format!("t{i}"), "echo failed")]);
    s.run(steps.chain([Mock::text("done")]).collect()).await;
    let blocked = s.events("tool/result").iter().filter(|e| e["status"] != "ok").count();
    assert_eq!(blocked, 0);
    assert!(s.events("loop/detected").is_empty());
}
