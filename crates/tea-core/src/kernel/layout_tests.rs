use super::*;
use serde_json::json;
use tea_layout::{LayoutMode, LayoutRules};
use tea_llm::mock::MockProvider;

type Call = (&'static str, &'static str, serde_json::Value);

fn project(name: &str) -> PathBuf {
    let dir = temp_dir(name);
    for file in ["Cargo.toml", "src/main.rs", "src/parser.rs", "docs/guide.md"] {
        std::fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
        std::fs::write(dir.join(file), "\n").unwrap();
    }
    dir
}

/// One turn with these steps, in which each step may have several calls.
fn prepare(dir: &PathBuf, rules: LayoutRules, steps: Vec<Vec<Call>>) -> (Runner, Arc<Mutex<EventLog>>) {
    let step = |calls: Vec<Call>| {
        let calls = calls.into_iter().map(|(id, tool, args)| StreamEvent::tool_call_done(id, tool, args));
        calls.chain([StreamEvent::finish(FinishReason::ToolCalls)]).collect()
    };
    let script = steps.into_iter().map(step).chain([MockProvider::text("done")]).collect();
    let (runner, log) = runner(script, dir);
    (runner.with_layout(Arc::new(rules)), log)
}

async fn run(runner: Runner, log: Arc<Mutex<EventLog>>, task: &str) -> Vec<Event> {
    let mut cfg = RunConfig::new("mock");
    cfg.verify_gate = false;
    let run = runner.run_turn(task, &cfg, CancellationToken::new()).await;
    assert!(matches!(run, RunOutcome::Finished { .. }), "{run:?}");
    let events = log.lock().unwrap().events().to_vec();
    events
}

async fn turn(dir: &PathBuf, mode: LayoutMode, task: &str, steps: Vec<Vec<Call>>) -> Vec<Event> {
    let (runner, log) = prepare(dir, LayoutRules::build(dir, None, Some(mode), None, false), steps);
    run(runner, log, task).await
}

fn write(id: &'static str, path: &str) -> Call {
    (id, "write", json!({"path": path, "content": "pub fn f() {}\n"}))
}

fn shell(id: &'static str, command: &str) -> Call {
    (id, "shell", json!({"command": command}))
}

/// What the model gets to see of a call.
fn preview(events: &[Event], call_id: &str) -> String {
    let result = events.iter().find(|e| e.kind == "tool/result" && e.data["call_id"] == call_id).unwrap();
    result.data["preview"].as_str().unwrap_or_default().to_string()
}

fn count(events: &[Event], kind: &str) -> usize {
    events.iter().filter(|e| e.kind == kind).count()
}

#[tokio::test]
async fn the_user_can_ask_for_any_file() {
    let dir = project("layout_asked");
    let steps = vec![vec![write("top", "helper.rs"), write("name", "src/parser_new.rs"), write("folder", "misc/table.rs")]];
    let events = turn(&dir, LayoutMode::Enforce, "Create ./helper.rs, parser_new.rs and a table.rs.", steps).await;
    assert!(dir.join("helper.rs").is_file() && dir.join("src/parser_new.rs").is_file());
    // The name says nothing about the folder.
    assert!(!dir.join("misc").exists(), "{}", preview(&events, "folder"));
    assert_eq!(count(&events, "layout/violation"), 1);

    // A subagent gets its messages from another model.
    let dir = project("layout_asked_by_model");
    let mut rules = LayoutRules::build(&dir, None, None, None, false);
    rules.problem = Some("the layout file is broken".into());
    let (mut runner, log) = prepare(&dir, rules, vec![vec![write("top", "helper.rs")]]);
    runner.ctx.subagent_depth = 1;
    let events = run(runner, log, "Create helper.rs").await;
    let refusal = preview(&events, "top");
    assert!(refusal.contains("[layout] blocked") && refusal.contains("Tell the user: the layout file is broken."), "{refusal}");
}

#[tokio::test]
async fn a_refused_call_passes_when_it_is_sent_again() {
    let dir = project("layout_again");
    let steps = vec![vec![write("first", "helper.rs")], vec![write("second", "helper.rs")]];
    let events = turn(&dir, LayoutMode::Enforce, "go", steps.clone()).await;
    assert!(preview(&events, "first").contains("send the same call again"), "{}", preview(&events, "first"));
    assert!(preview(&events, "second").contains("`helper.rs` was created because you sent the call again"), "{}", preview(&events, "second"));
    assert!(dir.join("helper.rs").is_file());

    // Not if the user has written the rules down ...
    let dir = project("layout_configured");
    let file = serde_json::from_value(json!({"mode": "enforce"})).unwrap();
    let (runner, log) = prepare(&dir, LayoutRules::build(&dir, Some(file), None, None, false), steps);
    let events = run(runner, log, "go").await;
    assert!(preview(&events, "second").contains("The user has set these rules"), "{}", preview(&events, "second"));
    assert!(!dir.join("helper.rs").exists());

    // ... or if the file is in the right place by now.
    let dir = project("layout_moved");
    let steps = vec![vec![write("first", "helper.rs")], vec![write("better", "src/helper.rs")], vec![write("second", "helper.rs")]];
    let events = turn(&dir, LayoutMode::Enforce, "go", steps).await;
    assert!(preview(&events, "second").contains("`src/helper.rs` already exists"), "{}", preview(&events, "second"));
    assert!(!dir.join("helper.rs").exists());
}

#[tokio::test]
async fn files_that_commands_create_are_pointed_out() {
    let dir = project("layout_command");
    let command = r#"echo x > "src/parser_new.rs" && echo x > "src/lexer.rs" && mkdir tool && echo x > "tool/Cargo.toml" && echo x > "tool/aaa.rs" && mkdir target && echo x > "target/b.rs""#;
    // The model sees a result of `read` before the command runs.
    let steps = vec![vec![("read", "read", json!({"path": "src/main.rs"})), shell("make", command)], vec![shell("top", "echo x > notes.md")]];
    let events = turn(&dir, LayoutMode::Enforce, "go", steps).await;
    let text = preview(&events, "make");
    assert!(text.contains("a command created files that need another place or name") && text.contains("`src/parser_new.rs` looks like a copy"), "{text}");
    assert!(!text.contains("lexer") && !text.contains("aaa") && !text.contains("target"), "{text}");
    assert!(preview(&events, "top").contains("Suggested path: `docs/notes.md`"), "{}", preview(&events, "top"));
    assert_eq!(count(&events, "layout/suspicious"), 2);

    // A file tool has already said what is wrong with its file.
    let dir = project("layout_command_and_write");
    let events = turn(&dir, LayoutMode::Warn, "go", vec![vec![write("write", "helper.rs"), shell("run", "echo x")]]).await;
    assert!(preview(&events, "write").contains("not blocked"), "{}", preview(&events, "write"));
    assert!(!preview(&events, "run").contains("[layout]"), "{}", preview(&events, "run"));
}

#[tokio::test]
async fn every_file_of_a_corrected_patch_is_recorded() {
    let dir = project("layout_patch");
    let patch = "*** Begin Patch\n*** Add File: helper.rs\n+a\n*** Add File: src/table.rs\n+b\n*** End Patch";
    let events = turn(&dir, LayoutMode::Fix, "go", vec![vec![("patch", "apply_patch", json!({"patch": patch}))]]).await;
    assert!(preview(&events, "patch").contains("wrote `src/helper.rs` automatically (moved from `helper.rs`)"), "{}", preview(&events, "patch"));
    let mut recorded: Vec<String> = tea_layout::agent_created_files(&dir).into_iter().map(|entry| entry.path).collect();
    recorded.sort();
    assert_eq!(recorded, ["src/helper.rs", "src/table.rs"]);
}
