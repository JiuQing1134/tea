//! Integration tests for the `tea-mcp-bridge` binary: newline-delimited JSON-RPC
//! MCP over stdio, read-only harness tools, clean exit on stdin EOF.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("tea-bridge-it-{}-{tag}-{n}", std::process::id()));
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

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

fn read_msg(reader: &mut BufReader<ChildStdout>) -> Value {
    let mut line = String::new();
    let n = reader.read_line(&mut line).expect("read bridge stdout");
    assert!(n > 0, "bridge closed stdout unexpectedly");
    serde_json::from_str::<Value>(line.trim()).unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {line:?}"))
}

#[test]
fn bridge_binary_serves_mcp_on_stdio_and_exits_on_eof() {
    let dir = TempDir::new("bin");
    let ws = dir.path().join("ws");
    let tea = dir.path().join(".tea");
    let home = dir.path();
    write(&ws.join(".tea/skills/bin-skill/SKILL.md"), "---\nname: bin-skill\ndescription: Skill loaded through the bridge binary\n---\n\nBINARY SKILL BODY\n");
    write(&ws.join("AGENTS.md"), "PROJECT RULE FROM BRIDGE BIN\n");
    write(&tea.join("AGENTS.md"), "GLOBAL RULE FROM BRIDGE BIN\n");
    write(&tea.join("plugins/demo/plugin.json"), &json!({"name": "demo", "version": "1.0.0", "description": "Demo plugin"}).to_string());
    write(&tea.join("plugins/demo/skills/demo-skill/SKILL.md"), "---\nname: demo-skill\ndescription: Plugin skill\n---\n\nDEMO BODY\n");
    write(&tea.join("plugins/demo/commands/hello.md"), "Hello from the demo plugin command.\n");
    write(&tea.join("plugins/state.json"), &json!({"demo": true}).to_string());

    let mut child = Command::new(env!("CARGO_BIN_EXE_tea-mcp-bridge"))
        .args(["--cwd", ws.to_str().unwrap(), "--config-dir", tea.to_str().unwrap(), "--session", "claude:bin-test", "--home", home.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tea-mcp-bridge");
    let mut stdin = child.stdin.take().expect("bridge stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("bridge stdout"));
    let send = |stdin: &mut std::process::ChildStdin, value: Value| {
        writeln!(stdin, "{value}").expect("write to bridge stdin");
        stdin.flush().expect("flush bridge stdin");
    };

    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","clientInfo":{"name":"tea-test","version":"0"}}}),
    );
    // Notification: must NOT produce a response line.
    send(&mut stdin, json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    send(&mut stdin, json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    send(&mut stdin, json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"tea_skill_load","arguments":{"name":"bin-skill"}}}));
    send(&mut stdin, json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"tea_rules_load","arguments":{"name":"agents:global"}}}));
    send(&mut stdin, json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"tea_command_load","arguments":{"name":"demo:hello"}}}));
    send(&mut stdin, json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"tea_skills_search","arguments":{"query":"plugin"}}}));

    let init = read_msg(&mut stdout);
    assert_eq!(init["id"], 1, "{init}");
    assert_eq!(init["result"]["serverInfo"]["name"], "tea-mcp-bridge");
    assert!(init["result"]["capabilities"]["tools"].is_object(), "{init}");

    let list = read_msg(&mut stdout);
    assert_eq!(list["id"], 2, "notification must not produce a response: {list}");
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    for expected in [
        "tea_harness_info",
        "tea_skills_list",
        "tea_skills_search",
        "tea_skill_load",
        "tea_rules_list",
        "tea_rules_load",
        "tea_plugins_list",
        "tea_commands_list",
        "tea_command_load",
    ] {
        assert!(names.contains(&expected), "missing tool {expected}: {names:?}");
    }

    let load = read_msg(&mut stdout);
    assert_eq!(load["id"], 3, "{load}");
    assert_eq!(load["result"]["isError"], false, "{load}");
    assert!(load["result"]["content"][0]["text"].as_str().unwrap().contains("BINARY SKILL BODY"), "{load}");
    assert_eq!(load["result"]["structuredContent"]["scope"], "project");

    let rule = read_msg(&mut stdout);
    assert_eq!(rule["id"], 4, "{rule}");
    assert_eq!(rule["result"]["content"][0]["text"], "GLOBAL RULE FROM BRIDGE BIN\n");

    let cmd = read_msg(&mut stdout);
    assert_eq!(cmd["id"], 5, "{cmd}");
    assert!(cmd["result"]["content"][0]["text"].as_str().unwrap().contains("Hello from the demo plugin command."), "{cmd}");

    let search = read_msg(&mut stdout);
    assert_eq!(search["id"], 6, "{search}");
    let s = search["result"]["content"][0]["text"].as_str().unwrap();
    assert!(s.contains("demo-skill"), "{s}");

    // Closing stdin (the owning agent session ended) makes the bridge exit cleanly;
    // stdout carried only JSON-RPC responses and stderr carries no skill content.
    drop(stdin);
    let out = child.wait_with_output().expect("bridge exits on EOF");
    assert!(out.status.success(), "bridge exit status: {:?}", out.status);
    assert!(out.stdout.is_empty(), "stray stdout after last response: {:?}", String::from_utf8_lossy(&out.stdout));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("BINARY SKILL BODY"), "diagnostics must stay off payloads: {err}");
}

#[test]
fn bridge_binary_rejects_bad_json_and_unknown_tools_without_crashing() {
    let dir = TempDir::new("errors");
    let mut child = Command::new(env!("CARGO_BIN_EXE_tea-mcp-bridge"))
        .args(["--cwd", dir.path().to_str().unwrap(), "--config-dir", dir.path().join(".tea").to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tea-mcp-bridge");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    writeln!(stdin, "this is not json {{").unwrap();
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"nope","arguments":{}}})).unwrap();
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":3,"method":"ping"})).unwrap();
    stdin.flush().unwrap();

    let parse_err = read_msg(&mut stdout);
    assert_eq!(parse_err["error"]["code"], -32700, "{parse_err}");
    let unknown = read_msg(&mut stdout);
    assert_eq!(unknown["id"], 2);
    assert_eq!(unknown["error"]["code"], -32602, "{unknown}");
    let ping = read_msg(&mut stdout);
    assert_eq!(ping["id"], 3);
    assert_eq!(ping["result"], json!({}));

    drop(stdin);
    let out = child.wait_with_output().expect("bridge exits on EOF");
    assert!(out.status.success(), "{:?}", out.status);
}
