//! End-to-end wiring of plugin-contributed hooks and MCP servers through the
//! `tessera` binary: `tessera doctor` shows plugin hooks / MCP servers with
//! their source plugin, `tessera mcp list --json` connects to a plugin MCP
//! server, and disabling the plugin removes both.

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tessera")
}

fn fake_mcp_bin() -> Option<PathBuf> {
    // Test binaries live under `target/<profile>/deps/` (classic layout) or
    // `target/<profile>/build/<pkg>/<hash>/out/` (newer Cargo layouts); the normally built
    // `tessera-fake-mcp` binary sits in `target/<profile>/`. Walk ancestors to find it.
    let names: &[&str] = if cfg!(windows) { &["tessera-fake-mcp.exe", "tessera-fake-mcp"] } else { &["tessera-fake-mcp", "tessera-fake-mcp.exe"] };
    let exe = Path::new(bin());
    let mut dir = exe.parent();
    while let Some(d) = dir {
        for name in names {
            let p = d.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
        dir = d.parent();
    }
    None
}

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "tessera_cli_it_{name}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("ws")).unwrap();
    std::fs::create_dir_all(root.join("cfg").join("plugins").join("wired")).unwrap();
    root
}

fn run_cli(cwd: &Path, cfg: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(bin()).args(args).current_dir(cwd).env("TESSERA_CONFIG_DIR", cfg).output().expect("run tessera");
    (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
}

#[test]
fn plugin_hooks_and_mcp_are_visible_in_doctor_and_mcp_list() {
    let root = temp_root("wiring");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let fake = fake_mcp_bin();
    let mcp_entry = match &fake {
        Some(p) => {
            serde_json::json!({"name": "pfake", "command": p.display().to_string(), "args": [], "timeout_ms": 5000, "pass_env": ["TESSERA_PLUGIN_PASS_ENV_TEST"]})
        }
        // Still a structurally valid MCP entry when the fake server binary is
        // not built; `mcp list` would only report it unavailable.
        None => serde_json::json!({"name": "pfake", "command": "tessera-fake-mcp-not-built", "args": []}),
    };
    let manifest = serde_json::json!({
        "name": "wired",
        "version": "1.0.0",
        "description": "plugin wiring integration test",
        "hooks": [
            {"event": "pre_tool", "command": "exit 2", "matcher": "shell", "timeout_ms": 2000},
            {"event": "turn_end", "command": "echo done"}
        ],
        "mcp": [mcp_entry]
    });
    std::fs::write(cfg.join("plugins").join("wired").join("plugin.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

    // (1) doctor lists the plugin hook and MCP server with their source.
    let (ok, stdout, stderr) = run_cli(&ws, &cfg, &["doctor"]);
    assert!(ok, "doctor failed: {stderr}");
    assert!(stdout.contains("plugin hook `pre_tool` (plugin:wired, matcher=shell): exit 2"), "doctor stdout missing plugin hook line:\n{stdout}");
    assert!(stdout.contains("plugin hook `turn_end` (plugin:wired): echo done"), "doctor stdout missing plugin turn_end hook:\n{stdout}");
    assert!(stdout.contains("plugin mcp server `pfake` (plugin:wired):"), "doctor stdout missing plugin mcp line:\n{stdout}");
    if fake.is_some() {
        assert!(
            stdout.contains("env: baseline only") && stdout.contains("pass_env: TESSERA_PLUGIN_PASS_ENV_TEST"),
            "doctor plugin mcp line must report the child env policy (never values):\n{stdout}"
        );
    }

    // (2) mcp list connects to the plugin MCP server and lists its tools.
    if fake.is_some() {
        let (ok, stdout, stderr) = run_cli(&ws, &cfg, &["mcp", "list", "--json"]);
        assert!(ok, "mcp list failed: {stderr}\n{stdout}");
        let rows: serde_json::Value = serde_json::from_str(stdout.trim()).expect("mcp list JSON");
        let servers = rows.as_array().expect("array");
        let row = servers
            .iter()
            .find(|r| r.get("server").and_then(|s| s.as_str()) == Some("pfake"))
            .unwrap_or_else(|| panic!("plugin MCP server `pfake` missing from mcp list: {stdout}"));
        assert_eq!(row.get("connected").and_then(|c| c.as_bool()), Some(true), "row: {row}");
        assert_eq!(row.get("inherit_env").and_then(|v| v.as_bool()), Some(false), "row: {row}");
        assert_eq!(row.get("pass_env").and_then(|v| v.as_array()).map(|a| a.len()), Some(1), "mcp list --json must expose pass_env names: {row}");
        assert!(row.get("env_keys").map(|v| v.is_array()).unwrap_or(false), "row: {row}");
        let tools = row.get("tools").and_then(|t| t.as_array()).expect("tools array");
        assert!(tools.iter().any(|t| t.get("name").and_then(|n| n.as_str()) == Some("echo")), "tools: {tools:?}");
    } else {
        eprintln!("skipping mcp list connection check: tessera-fake-mcp binary not found next to tessera");
    }

    // (3) Disabling the plugin removes its hooks and MCP server everywhere.
    std::fs::write(cfg.join("plugins").join("state.json"), r#"{"wired": false}"#).unwrap();
    let (ok, stdout, stderr) = run_cli(&ws, &cfg, &["doctor"]);
    assert!(ok, "doctor failed: {stderr}");
    assert!(stdout.contains("plugin hooks: none"), "disabled plugin hooks still listed:\n{stdout}");
    assert!(stdout.contains("plugin mcp servers: none"), "disabled plugin mcp still listed:\n{stdout}");
    if fake.is_some() {
        let (ok, stdout, stderr) = run_cli(&ws, &cfg, &["mcp", "list", "--json"]);
        assert!(ok, "mcp list failed: {stderr}");
        let rows: serde_json::Value = serde_json::from_str(stdout.trim()).expect("mcp list JSON");
        assert!(rows.as_array().map(|a| a.is_empty()).unwrap_or(true), "disabled plugin MCP server still connected: {stdout}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn plugin_mcp_env_and_cwd_reach_the_server_and_never_leak_values() {
    let root = temp_root("envcwd");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let fake = fake_mcp_bin();
    // Relative `cwd` must resolve against the plugin directory. Only the
    // plugin-side directory exists (`ws/server_dir` does NOT), so a successful
    // connect in `mcp list` proves the resolved cwd was applied to the child.
    std::fs::create_dir_all(cfg.join("plugins").join("wired").join("server_dir")).unwrap();
    let mcp_entry = match &fake {
        Some(p) => serde_json::json!({
            "name": "penv",
            "command": p.display().to_string(),
            "args": ["--env-tool"],
            "timeout_ms": 5000,
            "env": {"TESSERA_PLUGIN_TEST": "s3cret-value", "TESSERA_PLUGIN_MODE": "ro"},
            "cwd": "server_dir"
        }),
        None => serde_json::json!({"name": "penv", "command": "tessera-fake-mcp-not-built", "args": []}),
    };
    let manifest = serde_json::json!({
        "name": "wired",
        "version": "1.0.0",
        "description": "plugin env/cwd integration test",
        "mcp": [mcp_entry]
    });
    std::fs::write(cfg.join("plugins").join("wired").join("plugin.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

    // doctor prints env KEY NAMES and cwd, never the env values.
    let (ok, stdout, stderr) = run_cli(&ws, &cfg, &["doctor"]);
    assert!(ok, "doctor failed: {stderr}");
    assert!(stdout.contains("plugin mcp server `penv` (plugin:wired):"), "doctor stdout missing plugin mcp line:\n{stdout}");
    assert!(stdout.contains("env keys: TESSERA_PLUGIN_MODE, TESSERA_PLUGIN_TEST"), "doctor stdout:\n{stdout}");
    assert!(stdout.contains("cwd:"), "doctor stdout:\n{stdout}");
    assert!(!stdout.contains("s3cret-value"), "doctor leaked env value:\n{stdout}");
    assert!(!stderr.contains("s3cret-value"), "doctor stderr leaked env value:\n{stderr}");

    if fake.is_some() {
        let (ok, stdout, stderr) = run_cli(&ws, &cfg, &["mcp", "list", "--json"]);
        assert!(ok, "mcp list failed: {stderr}\n{stdout}");
        assert!(!stdout.contains("s3cret-value"), "mcp list leaked env value:\n{stdout}");
        let rows: serde_json::Value = serde_json::from_str(stdout.trim()).expect("mcp list JSON");
        let row = rows
            .as_array()
            .and_then(|a| a.iter().find(|r| r.get("server").and_then(|s| s.as_str()) == Some("penv")))
            .unwrap_or_else(|| panic!("plugin MCP server `penv` missing from mcp list: {stdout}"));
        assert_eq!(row.get("connected").and_then(|c| c.as_bool()), Some(true), "row: {row}");
        let tools = row.get("tools").and_then(|t| t.as_array()).expect("tools array");
        let tool_names: Vec<&str> = tools.iter().filter_map(|t| t.get("name").and_then(|n| n.as_str())).collect();
        assert!(tool_names.contains(&"get_env") && tool_names.contains(&"get_cwd"), "tools: {tool_names:?}");
        assert!(tool_names.contains(&"echo"), "default tools missing: {tool_names:?}");
    } else {
        eprintln!("skipping mcp list connection check: tessera-fake-mcp binary not found next to tessera");
    }
    let _ = std::fs::remove_dir_all(&root);
}
