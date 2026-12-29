//! Integration tests for the ACP client (`tea_agents::acp`) against the `tea-fake-acp` bin.
//!
//! Every test spawns the fake server in a fresh temp directory; nothing touches the real
//! user home or any real agent CLI.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tea_agents::acp::{stop_reason_from_str, AcpClient, AcpLaunch, AcpStop, AcpUpdate};

const FAKE: &str = env!("CARGO_BIN_EXE_tea-fake-acp");

/// Unique temp directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("tea-acp-it-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn launch(cwd: &Path, env: &[(&str, &str)], args: &[&str]) -> AcpLaunch {
    AcpLaunch {
        command: PathBuf::from(FAKE),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        cwd: cwd.to_path_buf(),
        env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
    }
}

fn messages(updates: &[AcpUpdate]) -> Vec<String> {
    updates
        .iter()
        .filter_map(|update| match update {
            AcpUpdate::AgentMessage(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn acp_stop_reason_helper_maps_wire_strings() {
    assert_eq!(stop_reason_from_str("end_turn"), AcpStop::EndTurn);
    assert_eq!(stop_reason_from_str("max_tokens"), AcpStop::MaxTokens);
    assert_eq!(stop_reason_from_str("max_turn_requests"), AcpStop::MaxTurnRequests);
    assert_eq!(stop_reason_from_str("refusal"), AcpStop::Refusal);
    assert_eq!(stop_reason_from_str("cancelled"), AcpStop::Cancelled);
    assert_eq!(stop_reason_from_str("weird"), AcpStop::Other("weird".to_string()));
}

#[test]
fn acp_handshake_prompt_streams_updates_and_ends_turn() {
    let dir = TempDir::new("basic");
    let mut client = AcpClient::spawn(&launch(dir.path(), &[], &[])).expect("spawn fake acp");

    assert!(client.initialize_result().is_none());
    let init = client.initialize().expect("initialize");
    assert_eq!(init["protocolVersion"], 1);
    assert_eq!(init["agentCapabilities"]["loadSession"], true);
    assert_eq!(client.initialize_result().and_then(|value| value.get("protocolVersion")).and_then(Value::as_u64), Some(1));
    assert!(client.is_alive());

    let session = client.new_session(dir.path()).expect("new session");
    assert!(session.starts_with("fake-session-"), "unexpected session id: {session}");

    let mut updates: Vec<AcpUpdate> = Vec::new();
    let mut approve_calls = 0usize;
    let stop = client
        .prompt(&session, "hello acp", &mut |update| updates.push(update), &mut |_params| {
            approve_calls += 1;
            "accept_once".to_string()
        })
        .expect("prompt");
    assert_eq!(stop, AcpStop::EndTurn);
    assert_eq!(approve_calls, 0, "no permission request is sent without TEA_FAKE_ACP_PERMISSION");

    assert!(updates.contains(&AcpUpdate::AgentThought("thinking".to_string())), "thought chunk missing: {updates:?}");
    assert!(updates.contains(&AcpUpdate::AgentMessage("echo: hello acp".to_string())), "echo message missing: {updates:?}");

    let tool_call = updates
        .iter()
        .find_map(|update| match update {
            AcpUpdate::ToolCall { id, title, kind, status, detail } => Some((id.clone(), title.clone(), kind.clone(), status.clone(), detail.clone())),
            _ => None,
        })
        .expect("tool_call update missing");
    assert_eq!(tool_call.0, "fake-tool-1");
    assert_eq!(tool_call.1, "Fake tool");
    assert_eq!(tool_call.2.as_deref(), Some("execute"));
    assert_eq!(tool_call.3.as_deref(), Some("pending"));
    assert!(tool_call.4.as_deref().unwrap_or("").contains("echo hi"), "tool_call detail should carry rawInput: {tool_call:?}");

    let tool_update = updates
        .iter()
        .find_map(|update| match update {
            AcpUpdate::ToolCallUpdate { id, status, detail } => Some((id.clone(), status.clone(), detail.clone())),
            _ => None,
        })
        .expect("tool_call_update update missing");
    assert_eq!(tool_update.0, "fake-tool-1");
    assert_eq!(tool_update.1.as_deref(), Some("completed"));
    assert_eq!(tool_update.2.as_deref(), Some("fake tool output"));

    // Ordering: thought → message → tool_call → tool_call_update.
    let position = |predicate: &dyn Fn(&AcpUpdate) -> bool| -> usize { updates.iter().position(predicate).expect("expected update") };
    assert!(position(&|u| matches!(u, AcpUpdate::AgentThought(_))) < position(&|u| matches!(u, AcpUpdate::AgentMessage(_))));
    assert!(position(&|u| matches!(u, AcpUpdate::ToolCall { .. })) < position(&|u| matches!(u, AcpUpdate::ToolCallUpdate { .. })));

    // A second prompt on the same session advances the fake's per-session turn counter.
    let mut second: Vec<AcpUpdate> = Vec::new();
    let stop = client.prompt(&session, "again", &mut |update| second.push(update), &mut |_| String::new()).expect("second prompt");
    assert_eq!(stop, AcpStop::EndTurn);
    assert!(second.contains(&AcpUpdate::AgentMessage("echo: again".to_string())), "{second:?}");
    assert!(
        second.iter().any(|update| matches!(update, AcpUpdate::ToolCall { id, .. } if id == "fake-tool-2")),
        "second turn should use fake-tool-2: {second:?}"
    );

    client.cancel(&session).expect("cancel notification");
    assert!(client.is_alive());
    client.shutdown();
    assert!(!client.is_alive());
    // Shutdown is idempotent and subsequent calls fail cleanly instead of panicking.
    client.shutdown();
    let error = client.new_session(dir.path()).expect_err("closed client must reject calls");
    assert!(error.contains("closed"), "{error}");
}

#[test]
fn acp_load_session_resumes_existing_and_unknown_sessions() {
    let dir = TempDir::new("load");
    let mut client = AcpClient::spawn(&launch(dir.path(), &[], &[])).expect("spawn fake acp");
    client.initialize().expect("initialize");

    let session = client.new_session(dir.path()).expect("new session");
    let stop = client.prompt(&session, "remember me", &mut |_| {}, &mut |_| String::new()).expect("first prompt");
    assert_eq!(stop, AcpStop::EndTurn);

    // Replaying the stored conversation (ignored notifications) must not disturb load_session.
    client.load_session(&session, dir.path()).expect("load existing session");

    // The fake also accepts a session id it has never seen, as a resumed-at-rest session.
    client.load_session("fake-loaded-session", dir.path()).expect("load fresh session id");

    let mut updates: Vec<AcpUpdate> = Vec::new();
    let stop = client.prompt("fake-loaded-session", "after load", &mut |update| updates.push(update), &mut |_| String::new()).expect("prompt loaded session");
    assert_eq!(stop, AcpStop::EndTurn);
    assert!(updates.contains(&AcpUpdate::AgentMessage("echo: after load".to_string())), "{updates:?}");

    let stop = client.prompt(&session, "still here", &mut |_| {}, &mut |_| String::new()).expect("prompt reloaded session");
    assert_eq!(stop, AcpStop::EndTurn);

    client.shutdown();
}

#[test]
fn acp_new_and_load_session_inject_mcp_servers() {
    let dir = TempDir::new("mcp");
    let capture = dir.path().join("capture.jsonl");
    let capture_str = capture.to_string_lossy().to_string();
    let mut client = AcpClient::spawn(&launch(dir.path(), &[("TEA_FAKE_ACP_MCP_CAPTURE", &capture_str)], &[])).expect("spawn fake acp");
    client.initialize().expect("initialize");
    let servers = vec![
        serde_json::json!({"name": "docs", "command": "docs-mcp", "args": ["--stdio"], "env": [{"name": "TOKEN", "value": "x"}]}),
        serde_json::json!({"type": "http", "name": "remote", "url": "https://example.invalid/mcp", "headers": []}),
    ];
    let session = client.new_session_with_servers(dir.path(), &servers).expect("new session with mcp servers");
    client.load_session_with_servers(&session, dir.path(), &servers).expect("load session with mcp servers");
    client.shutdown();

    let records: Vec<Value> = std::fs::read_to_string(&capture).unwrap().lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0]["method"], "session/new");
    assert_eq!(records[0]["sessionId"], serde_json::json!(session));
    assert_eq!(records[0]["mcpServers"], Value::Array(servers.clone()));
    assert_eq!(records[1]["method"], "session/load");
    assert_eq!(records[1]["sessionId"], serde_json::json!(session));
    assert_eq!(records[1]["mcpServers"], Value::Array(servers));

    // The default helpers keep sending an empty mcpServers array (backwards compatible).
    let capture2 = dir.path().join("capture2.jsonl");
    let capture2_str = capture2.to_string_lossy().to_string();
    let mut plain = AcpClient::spawn(&launch(dir.path(), &[("TEA_FAKE_ACP_MCP_CAPTURE", &capture2_str)], &[])).expect("spawn fake acp 2");
    plain.initialize().expect("initialize");
    plain.new_session(dir.path()).expect("plain session");
    plain.shutdown();
    let rec: Value = serde_json::from_str(std::fs::read_to_string(&capture2).unwrap().lines().next().unwrap()).unwrap();
    assert_eq!(rec["mcpServers"], serde_json::json!([]));
}

#[test]
fn acp_permission_callback_choice_is_sent_and_reflected() {
    let dir = TempDir::new("perm");
    let mut client = AcpClient::spawn(&launch(dir.path(), &[("TEA_FAKE_ACP_PERMISSION", "1")], &[])).expect("spawn fake acp");
    client.initialize().expect("initialize");
    let session = client.new_session(dir.path()).expect("new session");

    for choice in ["accept_once", "deny_once"] {
        let mut seen: Vec<Value> = Vec::new();
        let mut updates: Vec<AcpUpdate> = Vec::new();
        let stop = client
            .prompt(&session, "needs approval", &mut |update| updates.push(update), &mut |params| {
                seen.push(params.clone());
                choice.to_string()
            })
            .expect("prompt with permission");
        assert_eq!(stop, AcpStop::EndTurn);
        assert_eq!(seen.len(), 1, "approve must be called exactly once per prompt");
        let params = &seen[0];
        assert_eq!(params["sessionId"], session.as_str());
        let tool_id = params["toolCall"]["toolCallId"].as_str().expect("toolCall.toolCallId");
        assert!(tool_id.starts_with("fake-tool-"), "tool id: {tool_id}");
        let option_ids: Vec<&str> = params["options"].as_array().expect("options array").iter().filter_map(|option| option["optionId"].as_str()).collect();
        assert!(option_ids.contains(&"accept_once"), "options: {option_ids:?}");
        assert!(option_ids.contains(&"deny_once"), "options: {option_ids:?}");

        let expected = format!("permission selected: {choice}");
        assert!(updates.contains(&AcpUpdate::AgentMessage(expected.clone())), "fake should confirm the chosen option id {choice}: {updates:?}");
        // The follow-up tool update reflects the completed tool.
        assert!(
            updates.iter().any(|update| matches!(
                update,
                AcpUpdate::ToolCallUpdate { id, status: Some(status), .. } if id == tool_id && status == "completed"
            )),
            "{updates:?}"
        );
    }

    client.shutdown();
}

#[test]
fn acp_cancelling_permission_sends_cancelled_outcome() {
    let dir = TempDir::new("perm-cancel");
    let mut client = AcpClient::spawn(&launch(dir.path(), &[("TEA_FAKE_ACP_PERMISSION", "1")], &[])).expect("spawn fake acp");
    client.initialize().expect("initialize");
    let session = client.new_session(dir.path()).expect("new session");

    for choice in ["cancel", "", "not-an-offered-option"] {
        let mut seen = 0usize;
        let mut updates: Vec<AcpUpdate> = Vec::new();
        let stop = client
            .prompt(&session, "needs approval", &mut |update| updates.push(update), &mut |_params| {
                seen += 1;
                choice.to_string()
            })
            .expect("prompt with cancelled permission");
        assert_eq!(seen, 1, "approve must be called once for {choice:?}");
        assert_eq!(stop, AcpStop::EndTurn);
        assert!(updates.contains(&AcpUpdate::AgentMessage("permission cancelled".to_string())), "choice {choice:?} must be answered as cancelled: {updates:?}");
        assert!(
            !messages(&updates).iter().any(|message| message.starts_with("permission selected")),
            "choice {choice:?} must not be forwarded as a selection: {updates:?}"
        );
        assert!(
            updates.iter().any(|update| matches!(
                update,
                AcpUpdate::ToolCallUpdate { status: Some(status), .. } if status == "failed"
            )),
            "cancelled permission should mark the tool failed: {updates:?}"
        );
    }

    client.shutdown();
}

#[test]
fn acp_server_requests_fs_read_write_and_unknown_are_answered() {
    let dir = TempDir::new("probe");
    let read_file = dir.path().join("notes.txt");
    std::fs::write(&read_file, "alpha\nbeta\ngamma\n").expect("write fixture");
    let write_target = dir.path().join("must-not-exist.txt");
    let env = [
        ("TEA_FAKE_ACP_FS_READ", read_file.to_str().expect("utf8 path")),
        ("TEA_FAKE_ACP_FS_WRITE", write_target.to_str().expect("utf8 path")),
        ("TEA_FAKE_ACP_UNKNOWN_REQUEST", "1"),
    ];
    let mut client = AcpClient::spawn(&launch(dir.path(), &env, &[])).expect("spawn fake acp");
    client.initialize().expect("initialize");
    let session = client.new_session(dir.path()).expect("new session");

    let mut updates: Vec<AcpUpdate> = Vec::new();
    let stop = client.prompt(&session, "probe the client", &mut |update| updates.push(update), &mut |_| String::new()).expect("prompt with probes");
    assert_eq!(stop, AcpStop::EndTurn);

    let texts = messages(&updates);
    assert!(texts.iter().any(|text| text == "fs read: alpha\nbeta\ngamma\n"), "fs/read_text_file should return the file content: {texts:?}");
    assert!(!write_target.exists(), "fs/write_text_file must never write to disk");
    let write_reply = texts.iter().find(|text| text.starts_with("fs write")).expect("fs write probe reply missing");
    assert!(write_reply.starts_with("fs write error: -32601"), "{write_reply}");
    let unknown_reply = texts.iter().find(|text| text.starts_with("unknown request")).expect("unknown request probe reply missing");
    assert!(unknown_reply.starts_with("unknown request error: -32601"), "{unknown_reply}");

    client.shutdown();
}

#[test]
fn acp_plan_unknown_updates_noise_and_garbage_lines_are_handled() {
    let dir = TempDir::new("extras");
    let env = [("TEA_FAKE_ACP_EXTRAS", "1"), ("TEA_FAKE_ACP_NOISE", "1"), ("TEA_FAKE_ACP_GARBAGE", "1"), ("TEA_FAKE_ACP_PERMISSION", "0")];
    let mut client = AcpClient::spawn(&launch(dir.path(), &env, &[])).expect("spawn fake acp");
    // The fake prints a non-JSON line before serving; initialize must still succeed.
    client.initialize().expect("initialize past garbage line");
    let session = client.new_session(dir.path()).expect("new session");

    let mut updates: Vec<AcpUpdate> = Vec::new();
    let stop = client.prompt(&session, "extras please", &mut |update| updates.push(update), &mut |_| String::new()).expect("prompt");
    assert_eq!(stop, AcpStop::EndTurn);

    let plan = updates
        .iter()
        .find_map(|update| match update {
            AcpUpdate::Plan(text) => Some(text.clone()),
            _ => None,
        })
        .expect("plan update missing");
    assert!(plan.contains("- [completed] Inspect the request"), "{plan}");
    assert!(plan.contains("- [in_progress] Run the fake tool"), "{plan}");
    assert!(plan.contains("- [pending] Report back"), "{plan}");

    let unknown = updates
        .iter()
        .find_map(|update| match update {
            AcpUpdate::Other(value) => Some(value.clone()),
            _ => None,
        })
        .expect("unknown update missing");
    assert_eq!(unknown["sessionUpdate"], "available_commands_update");

    // `noise` is emitted for another session id and must be filtered out; `helper`/`echo` remain.
    let texts = messages(&updates);
    assert!(!texts.iter().any(|text| text.contains("other session noise")), "updates for other sessions must be ignored: {texts:?}");
    assert!(texts.contains(&"echo: extras please".to_string()), "{texts:?}");

    client.shutdown();
}

#[test]
fn acp_initialize_failure_is_reported_as_json_rpc_error() {
    let dir = TempDir::new("fail-init");
    let mut client = AcpClient::spawn(&launch(dir.path(), &[("TEA_FAKE_ACP_FAIL", "init")], &[])).expect("spawn fake acp");
    let error = client.initialize().expect_err("initialize must fail");
    assert!(error.contains("initialize"), "{error}");
    assert!(error.contains("fake failure"), "{error}");
    assert!(error.contains("-32603"), "{error}");
    // The agent is still alive after a JSON-RPC error, so the same client could retry.
    assert!(client.initialize_result().is_none());
    assert!(client.is_alive());
    client.shutdown();
}

#[test]
fn acp_prompt_failure_is_reported_as_json_rpc_error() {
    let dir = TempDir::new("fail-prompt");
    let mut client = AcpClient::spawn(&launch(dir.path(), &[("TEA_FAKE_ACP_FAIL", "prompt")], &[])).expect("spawn fake acp");
    client.initialize().expect("initialize");
    let session = client.new_session(dir.path()).expect("new session");
    let error = client.prompt(&session, "doomed", &mut |_| {}, &mut |_| String::new()).expect_err("prompt must fail");
    assert!(error.contains("session/prompt"), "{error}");
    assert!(error.contains("fake failure"), "{error}");
    assert!(error.contains("-32603"), "{error}");
    // A JSON-RPC error does not kill the connection: a second call still reaches the agent.
    let error = client.new_session(dir.path()).expect("new session still works");
    assert!(error.starts_with("fake-session-"));
    client.shutdown();
}

#[test]
fn acp_fail_arg_selects_the_failure_stage() {
    let dir = TempDir::new("fail-arg");
    let mut client = AcpClient::spawn(&launch(dir.path(), &[], &["--fail", "init"])).expect("spawn fake acp");
    let error = client.initialize().expect_err("initialize must fail with --fail init");
    assert!(error.contains("fake failure"), "{error}");
    assert!(error.contains("init"), "{error}");
    client.shutdown();

    let mut client = AcpClient::spawn(&launch(dir.path(), &[], &["--fail=load"])).expect("spawn fake acp");
    client.initialize().expect("initialize");
    let error = client.load_session("whatever", dir.path()).expect_err("load must fail with --fail=load");
    assert!(error.contains("session/load"), "{error}");
    assert!(error.contains("fake failure"), "{error}");
    client.shutdown();
}

#[test]
fn acp_crash_mid_prompt_fails_with_stderr_tail() {
    let dir = TempDir::new("fail-crash");
    let mut client = AcpClient::spawn(&launch(dir.path(), &[("TEA_FAKE_ACP_FAIL", "crash")], &[])).expect("spawn fake acp");
    client.initialize().expect("initialize");
    let session = client.new_session(dir.path()).expect("new session");

    let mut updates: Vec<AcpUpdate> = Vec::new();
    let error = client
        .prompt(&session, "boom", &mut |update| updates.push(update), &mut |_| String::new())
        .expect_err("prompt must fail when the agent exits mid-turn");

    assert!(error.contains("session/prompt"), "{error}");
    assert!(error.contains("exit code 7"), "exit status missing from error: {error}");
    assert!(error.contains("deliberate crash"), "stderr tail missing from error: {error}");
    // Updates emitted before the crash were still delivered to the caller.
    assert!(updates.contains(&AcpUpdate::AgentThought("thinking".to_string())), "{updates:?}");

    // After the process is gone further calls fail fast instead of hanging.
    let again = client.prompt(&session, "again", &mut |_| {}, &mut |_| String::new()).expect_err("closed client must reject prompt");
    assert!(again.contains("closed"), "{again}");
    assert!(!client.is_alive());
    client.shutdown();
}

#[test]
fn acp_startup_exit_fails_initialize_with_stderr_tail() {
    let dir = TempDir::new("fail-exit");
    let mut client = AcpClient::spawn(&launch(dir.path(), &[("TEA_FAKE_ACP_FAIL", "exit")], &[])).expect("spawn fake acp");
    let error = client.initialize().expect_err("initialize must fail when the agent exits at startup");
    assert!(error.contains("initialize"), "{error}");
    assert!(error.contains("exit code 3"), "exit status missing from error: {error}");
    assert!(error.contains("exiting at startup"), "stderr tail missing from error: {error}");
    client.shutdown();
}

#[test]
fn acp_spawn_error_for_missing_command_is_reported() {
    let dir = TempDir::new("missing");
    let launch = AcpLaunch { command: PathBuf::from("tea-definitely-missing-acp-agent-xyz"), args: Vec::new(), cwd: dir.path().to_path_buf(), env: Vec::new() };
    let error = AcpClient::spawn(&launch).err().expect("spawn must fail for a missing command");
    assert!(error.contains("failed to start"), "{error}");
}

#[test]
fn acp_cancel_notification_aborts_a_pending_permission_turn() {
    // Drive the fake directly over stdio to exercise `session/cancel` while it waits on a
    // permission request, which a single-threaded AcpClient cannot do mid-`prompt`.
    let dir = TempDir::new("wire-cancel");
    let mut child = Command::new(FAKE)
        .env("TEA_FAKE_ACP_PERMISSION", "1")
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fake acp directly");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = std::sync::mpsc::channel::<Value>();
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                if tx.send(value).is_err() {
                    break;
                }
            }
        }
    });
    let send = |stdin: &mut std::process::ChildStdin, value: Value| {
        use std::io::Write;
        stdin.write_all(format!("{value}\n").as_bytes()).unwrap();
        stdin.flush().unwrap();
    };
    let recv = || rx.recv_timeout(Duration::from_secs(20)).expect("fake response timed out");

    send(&mut stdin, serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1}}));
    let init = recv();
    assert_eq!(init["id"], 1);
    send(&mut stdin, serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": ".", "mcpServers": []}}));
    let new_session = recv();
    assert_eq!(new_session["id"], 2);
    let session_id = new_session["result"]["sessionId"].as_str().expect("session id").to_string();

    send(
        &mut stdin,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {"sessionId": session_id, "prompt": [{"type": "text", "text": "hi"}]}
        }),
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut got_permission = false;
    while Instant::now() < deadline && !got_permission {
        let message = recv();
        if message["method"] == "session/request_permission" {
            assert_eq!(message["id"], 900);
            got_permission = true;
        }
    }
    assert!(got_permission, "fake never sent session/request_permission");

    send(&mut stdin, serde_json::json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session_id}}));

    let mut stop_reason = None;
    while Instant::now() < deadline && stop_reason.is_none() {
        let message = recv();
        if message.get("method").is_none() && message["id"] == 3 {
            stop_reason = message["result"]["stopReason"].as_str().map(str::to_string);
        }
    }
    assert_eq!(stop_reason.as_deref(), Some("cancelled"));

    drop(stdin);
    let status = child.wait().expect("wait for fake");
    assert!(status.success(), "fake should exit cleanly on stdin EOF: {status:?}");
}
