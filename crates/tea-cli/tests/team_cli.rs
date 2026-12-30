//! Integration tests for `te team ...` with an isolated board
//! (`TEA_CONFIG_DIR` + `TEA_TEAM_DIR`), covering task/message/member commands,
//! human vs `--json` output, the `setup` snippet printer (never writes config)
//! and the `mcp` stdio bridge entry point.

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn temp_root(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tea_cli_team_{name}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("cfg")).unwrap();
    dir
}

fn cmd(root: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_te"));
    c.current_dir(root.join("ws"))
        .env("TEA_CONFIG_DIR", root.join("cfg"))
        .env("TEA_TEAM_DIR", root.join("team"))
        .env_remove("TEA_API_KEY")
        .env_remove("DEEPSEEK_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("TEA_TEAM_MEMBER")
        .env_remove("TEA_TEAM_VENDOR")
        .env_remove("TEA_TEAM_NAME")
        .env_remove("TEA_TEAM_MODE");
    c.args(args);
    c
}

/// Run `te` in `<root>/ws` with an isolated Tea home and Team board dir.
fn run(root: &Path, args: &[&str]) -> (i32, String, String) {
    let out = cmd(root, args).output().expect("run te");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
}

fn json_of(stdout: &str) -> Value {
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("stdout is not JSON: {e}\n{stdout}"))
}

#[test]
fn team_tasks_messages_and_member_read_roundtrip_on_isolated_board() {
    let root = temp_root("roundtrip");
    let ws = root.join("ws");
    let ws_s = ws.to_string_lossy().to_string();

    // Create a task; auto-registers the human `user` member and returns T-1.
    let (code, stdout, stderr) = run(&root, &["team", "task", "create", "Wire seam", "--description", "d", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let created = json_of(&stdout);
    assert_eq!(created["task"]["id"], "T-1", "{created}");
    assert_eq!(created["task"]["title"], "Wire seam", "{created}");
    assert_eq!(created["task"]["description"], "d", "{created}");
    assert_eq!(created["task"]["status"], "todo", "{created}");
    assert_eq!(created["task"]["created_by"], "user", "{created}");
    assert_eq!(created["task"]["rev"], 1, "{created}");
    assert!(root.join("team").join("board.jsonl").is_file(), "board must live in TEA_TEAM_DIR");

    // `team tasks --json` shows it; human output renders the task line.
    let (code, stdout, stderr) = run(&root, &["team", "tasks", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let listed = json_of(&stdout);
    let tasks = listed["tasks"].as_array().expect("tasks array");
    assert_eq!(tasks.len(), 1, "{listed}");
    assert_eq!(tasks[0]["id"], "T-1", "{listed}");
    let (code, stdout, stderr) = run(&root, &["team", "tasks", "--cwd", &ws_s]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("T-1 [todo] (-) Wire seam"), "{stdout}");

    // Send a message to `user` (as a peer, so it lands in user's inbox).
    let (code, stdout, stderr) = run(&root, &["team", "message", "user", "hi there", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let msg = json_of(&stdout);
    assert_eq!(msg["message"]["id"], "M-1", "{msg}");
    assert_eq!(msg["message"]["from"], "user", "{msg}");
    assert_eq!(msg["message"]["to"], "user", "{msg}");
    assert_eq!(msg["message"]["text"], "hi there", "{msg}");
    assert_eq!(msg["message"]["kind"], "note", "{msg}");
    let (code, stdout, stderr) = run(&root, &["team", "--as-member", "claude:peer", "message", "user", "peer ping", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let peer_msg = json_of(&stdout);
    assert_eq!(peer_msg["message"]["id"], "M-2", "{peer_msg}");
    assert_eq!(peer_msg["message"]["from"], "claude:peer", "{peer_msg}");
    assert_eq!(peer_msg["message"]["to"], "user", "{peer_msg}");

    // `member-read user --json` returns the member record, owned tasks and comments.
    let (code, stdout, stderr) = run(&root, &["team", "member-read", "user", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let member = json_of(&stdout);
    assert_eq!(member["member"]["member_id"], "user", "{member}");
    assert_eq!(member["member"]["name"], "User", "{member}");
    assert_eq!(member["member"]["vendor"], "human", "{member}");
    assert_eq!(member["member"]["status"], "idle", "{member}");
    assert!(member["tasks"].as_array().unwrap().is_empty(), "{member}");

    // Inbox reports the peer's unread message (own messages are never in your inbox);
    // human format is `[seq N] from <from>: <text>`.
    let (code, stdout, stderr) = run(&root, &["team", "inbox", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let inbox = json_of(&stdout);
    let messages = inbox["messages"].as_array().expect("inbox messages");
    assert_eq!(messages.len(), 1, "{inbox}");
    assert_eq!(messages[0]["from"], "claude:peer", "{inbox}");
    assert_eq!(messages[0]["text"], "peer ping", "{inbox}");
    assert!(messages[0]["seq"].as_u64().unwrap() >= 1);
    let (code, stdout, stderr) = run(&root, &["team", "inbox", "--cwd", &ws_s]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("from claude:peer: peer ping"), "{stdout}");

    // Claim then Done via the convenience subcommands (optimistic revisions).
    let (code, stdout, stderr) = run(&root, &["team", "task", "claim", "T-1", "--rev", "1", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let claimed = json_of(&stdout);
    assert_eq!(claimed["task"]["owner"], "user", "{claimed}");
    assert_eq!(claimed["task"]["rev"], 2, "{claimed}");
    let (code, stdout, stderr) = run(&root, &["team", "task", "done", "T-1", "--rev", "2", "--result", "shipped", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let done = json_of(&stdout);
    assert_eq!(done["task"]["status"], "done", "{done}");
    assert_eq!(done["task"]["result"], "shipped", "{done}");
    assert_eq!(done["task"]["rev"], 3, "{done}");

    // Comment + Task Get.
    let (code, stdout, stderr) = run(&root, &["team", "task", "comment", "T-1", "looks good", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let commented = json_of(&stdout);
    assert_eq!(commented["task"]["comments"][0]["text"], "looks good", "{commented}");
    let (code, stdout, stderr) = run(&root, &["team", "task", "get", "T-1", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let got = json_of(&stdout);
    assert_eq!(got["task"]["id"], "T-1", "{got}");
    assert_eq!(got["task"]["status"], "done", "{got}");
    let (code, stdout, stderr) = run(&root, &["team", "task", "get", "T-1", "--cwd", &ws_s]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(json_of(&stdout)["id"] == "T-1", "human task get prints the task JSON: {stdout}");

    // Status / members / board overview.
    let (code, stdout, stderr) = run(&root, &["team", "status", "--cwd", &ws_s]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("you: user"), "{stdout}");
    assert!(stdout.contains("members: 2"), "{stdout}");
    assert!(stdout.contains("user [idle] (human) User"), "{stdout}");
    assert!(stdout.contains("claude:peer [idle] (claude) claude:peer"), "{stdout}");
    assert!(stdout.contains("total 1"), "{stdout}");
    assert!(stdout.contains("done 1"), "{stdout}");
    let (code, stdout, stderr) = run(&root, &["team", "members", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let members = json_of(&stdout);
    let member_ids: Vec<&str> = members["members"].as_array().unwrap().iter().filter_map(|m| m["member_id"].as_str()).collect();
    assert!(member_ids.contains(&"user") && member_ids.contains(&"claude:peer"), "{members}");
    let (code, stdout, stderr) = run(&root, &["team", "board", "--cwd", &ws_s, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let board = json_of(&stdout);
    assert!(board["tasks"]["T-1"].is_object(), "{board}");
    assert!(board["last_seq"].as_u64().unwrap() > 0, "{board}");

    // Domain errors exit with code 1 and a message on stderr.
    let (code, stdout, stderr) = run(&root, &["team", "task", "get", "T-99", "--cwd", &ws_s]);
    assert_eq!(code, 1, "stdout: {stdout} stderr: {stderr}");
    assert!(stderr.contains("T-99"), "{stderr}");
    let (code, _, stderr) = run(&root, &["team", "task", "done", "T-1", "--rev", "1", "--cwd", &ws_s]);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("revision conflict"), "{stderr}");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn team_setup_prints_client_snippets_without_touching_configs() {
    let root = temp_root("setup");
    let bridge = root.join("bin").join(if cfg!(windows) { "tea-mcp-bridge.exe" } else { "tea-mcp-bridge" });
    let bridge_s = bridge.to_string_lossy().to_string();
    let run_setup = |args: &[&str]| -> (i32, String, String) {
        let out = cmd(&root, args).env("TEA_BRIDGE_BIN", &bridge).output().expect("run te team setup");
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
    };

    let (code, stdout, stderr) = run_setup(&["team", "setup", "--client", "claude"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let snippet: Value = serde_json::from_str(&stdout[stdout.find('{').expect("json snippet")..stdout.rfind('}').expect("json end") + 1])
        .expect("claude snippet must be valid JSON");
    assert_eq!(snippet["mcpServers"]["tea_team"]["type"], "stdio");
    assert_eq!(snippet["mcpServers"]["tea_team"]["command"], bridge_s.as_str());
    assert_eq!(snippet["mcpServers"]["tea_team"]["args"], serde_json::json!(["team"]));
    assert!(!stdout.contains("[mcp_servers.tea_team]"), "claude output only: {stdout}");

    let (code, stdout, stderr) = run_setup(&["team", "setup", "--client", "codex"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("[mcp_servers.tea_team]"), "{stdout}");
    assert!(stdout.contains("args = [\"team\"]"), "{stdout}");
    assert!(stdout.contains(&format!("command = \"{}\"", bridge_s.replace('\\', "\\\\"))), "{stdout}");
    assert!(!stdout.contains("\"mcpServers\""), "codex output only: {stdout}");

    let (code, stdout, stderr) = run_setup(&["team", "setup"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("cc-switch"), "{stdout}");
    assert!(stdout.contains("tea_team"), "{stdout}");
    assert!(stdout.contains(&bridge_s), "{stdout}");
    assert!(stdout.contains("[mcp_servers.tea_team]"), "{stdout}");

    // Setup prints only: no board, no config edits.
    assert!(!root.join("team").exists(), "setup must not create the board");
    assert!(!root.join("cfg").join("mcp_config.toml").exists(), "setup must not write config files");
    assert!(!root.join("ws").join(".tea").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn team_mcp_subcommand_serves_the_bridge_and_joins_then_leaves_the_board() {
    let root = temp_root("mcp");
    let ws = root.join("ws");
    let ws_s = ws.to_string_lossy().to_string();
    let mut child = cmd(&root, &["team", "mcp", "--cwd", &ws_s, "--member", "claude:cli", "--vendor", "claude", "--name", "CLI Agent"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn te team mcp");
    let mut stdin = child.stdin.take().expect("mcp stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("mcp stdout"));
    let mut send = |v: Value| {
        writeln!(stdin, "{v}").expect("write mcp stdin");
        stdin.flush().expect("flush mcp stdin");
    };
    let mut read = || -> Value {
        let mut line = String::new();
        let n = stdout.read_line(&mut line).expect("read mcp stdout");
        assert!(n > 0, "bridge closed stdout unexpectedly");
        serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("stdout line not JSON ({e}): {line:?}"))
    };

    send(serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}));
    send(serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    send(serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    send(
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"team_task_create","arguments":{"title":"From MCP","description":"via te team mcp"}}}),
    );

    let init = read();
    assert_eq!(init["id"], 1, "{init}");
    let instructions = init["result"]["instructions"].as_str().unwrap_or("");
    assert!(instructions.contains("team_status") && instructions.contains("Team board"), "{init}");

    let list = read();
    assert_eq!(list["id"], 2, "{list}");
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"team_status") && names.contains(&"team_task_create"), "{names:?}");

    let created = read();
    assert_eq!(created["id"], 3, "{created}");
    assert_eq!(created["result"]["isError"], false, "{created}");
    assert!(created["result"]["content"][0]["text"].as_str().unwrap().contains("T-1"), "{created}");

    drop(stdin);
    let out = child.wait_with_output().expect("te team mcp exits on EOF");
    assert!(out.status.success(), "exit status: {:?} stderr: {}", out.status, String::from_utf8_lossy(&out.stderr));
    assert!(out.stdout.is_empty(), "stray stdout after last response: {:?}", String::from_utf8_lossy(&out.stdout));

    // The bridge joined as claude:cli and left ("bridge closed") when stdin hit EOF.
    let board_log = std::fs::read_to_string(root.join("team").join("board.jsonl")).expect("board log written");
    assert!(board_log.contains("\"claude:cli\""), "{board_log}");
    assert!(board_log.contains("member/joined"), "{board_log}");
    assert!(board_log.contains("CLI Agent"), "{board_log}");
    assert!(board_log.contains("member/left"), "{board_log}");
    assert!(board_log.contains("bridge closed"), "{board_log}");
    assert!(board_log.contains("task/created"), "{board_log}");
    let _ = std::fs::remove_dir_all(&root);
}
