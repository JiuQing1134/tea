//! End-to-end tests for `te mcp ...` management commands, config-file
//! migration and disabled-server handling through the real `te` binary.

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_te")
}

fn fake_mcp_bin() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) { &["tea-fake-mcp.exe", "tea-fake-mcp"] } else { &["tea-fake-mcp", "tea-fake-mcp.exe"] };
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

struct Env {
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn setup(name: &str) -> Env {
    let root = std::env::temp_dir().join(format!(
        "tea_cli_mcp_{name}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&root);
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    Env { root, ws, cfg }
}

fn run(env: &Env, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin()).args(args).current_dir(&env.ws).env("TEA_CONFIG_DIR", &env.cfg).output().expect("run te");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
}

fn json_stdout(stdout: &str) -> serde_json::Value {
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("invalid JSON stdout: {e}\n{stdout}"))
}

#[test]
fn mcp_servers_crud_roundtrip_and_no_secret_leaks() {
    let env = setup("crud");

    // Empty config.
    let (code, out, err) = run(&env, &["mcp", "servers", "--json"]);
    assert_eq!(code, 0, "stderr: {err}");
    let doc = json_stdout(&out);
    assert_eq!(doc["servers"].as_array().map(|a| a.len()), Some(0), "{doc}");
    assert_eq!(doc["trusted"], false);
    assert!(doc["user_mcp_config_path"].as_str().unwrap().ends_with("mcp_config.toml"), "{doc}");

    // Add via flags: secrets must not be echoed, config written to mcp_config.toml.
    let (code, out, err) = run(
        &env,
        &[
            "mcp",
            "add",
            "docs",
            "--command",
            "mcp-docs",
            "--arg",
            "--stdio",
            "--env",
            "API_TOKEN=s3cret-value",
            "--pass-env",
            "GITHUB_TOKEN",
            "--timeout-ms",
            "5000",
            "--allow-tool",
            "search_*",
            "--json",
        ],
    );
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    assert!(!out.contains("s3cret-value"), "add --json leaked env value: {out}");
    let doc = json_stdout(&out);
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["server"]["name"], "docs");
    assert_eq!(doc["server"]["source"], "user");
    assert_eq!(doc["server"]["enabled"], true);
    assert_eq!(doc["server"]["transport"], "stdio");
    assert_eq!(doc["server"]["args"], serde_json::json!(["--stdio"]));
    assert_eq!(doc["server"]["env_keys"], serde_json::json!(["API_TOKEN"]));
    let cfg_text = std::fs::read_to_string(env.cfg.join("mcp_config.toml")).expect("mcp_config.toml written");
    assert!(cfg_text.contains("[[servers]]"), "{cfg_text}");
    assert!(cfg_text.contains("API_TOKEN = \"s3cret-value\""), "{cfg_text}");
    assert!(!env.cfg.join("config.toml").exists(), "new writes never target legacy config.toml");

    // Add HTTP via --json-config, disabled.
    let (code, out, err) = run(&env, &["mcp", "add", "remote", "--json-config", r#"{"url":"https://example.com/mcp","enabled":false}"#, "--json"]);
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    let doc = json_stdout(&out);
    assert_eq!(doc["server"]["name"], "remote");
    assert_eq!(doc["server"]["transport"], "http");
    assert_eq!(doc["server"]["enabled"], false);
    assert_eq!(doc["server"]["active"], false);

    // Duplicate add is rejected.
    let (code, _, err) = run(&env, &["mcp", "add", "docs", "--command", "other"]);
    assert_ne!(code, 0);
    assert!(err.contains("already exists"), "{err}");

    // Listing shows both without secrets.
    let (code, out, err) = run(&env, &["mcp", "servers", "--json"]);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(!out.contains("s3cret-value"));
    let doc = json_stdout(&out);
    let servers = doc["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 2, "{doc}");
    assert_eq!(servers[0]["name"], "docs");
    assert_eq!(servers[0]["active"], true);
    assert_eq!(servers[0]["readonly"], false);
    assert_eq!(servers[1]["name"], "remote");
    assert_eq!(servers[1]["enabled"], false);

    // Disable / enable.
    let (code, out, err) = run(&env, &["mcp", "disable", "docs", "--json"]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(json_stdout(&out)["server"]["enabled"], false);
    let (code, out, err) = run(&env, &["mcp", "servers", "--json"]);
    assert_eq!(code, 0, "stderr: {err}");
    let doc = json_stdout(&out);
    assert_eq!(doc["servers"][0]["enabled"], false, "{doc}");
    assert_eq!(doc["servers"][0]["active"], false, "{doc}");
    let (code, out, err) = run(&env, &["mcp", "enable", "docs", "--json"]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(json_stdout(&out)["server"]["enabled"], true);

    // Update with flags: replaces args and env, keeps name/command.
    let (code, out, err) = run(&env, &["mcp", "update", "docs", "--arg", "-y", "--arg", "pkg", "--env", "MODE=ro", "--json"]);
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    let doc = json_stdout(&out);
    assert_eq!(doc["server"]["args"], serde_json::json!(["-y", "pkg"]));
    assert_eq!(doc["server"]["env_keys"], serde_json::json!(["MODE"]), "env is replaced by --env flags");
    assert_eq!(doc["server"]["command"], "mcp-docs");

    // Update with --json-config is a full replacement (positional name wins).
    let (code, out, err) =
        run(&env, &["mcp", "update", "remote", "--json-config", r#"{"name":"ignored","url":"https://example.org/mcp","timeout_ms":1234}"#, "--json"]);
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    let doc = json_stdout(&out);
    assert_eq!(doc["server"]["name"], "remote");
    assert_eq!(doc["server"]["url"], "https://example.org/mcp");
    assert_eq!(doc["server"]["timeout_ms"], 1234);
    assert_eq!(doc["server"]["enabled"], true, "enabled defaults to true in --json-config replacement");

    // Update of a missing server fails.
    let (code, _, err) = run(&env, &["mcp", "update", "missing", "--command", "x"]);
    assert_ne!(code, 0);
    assert!(err.contains("not found"), "{err}");

    // Remove.
    let (code, out, err) = run(&env, &["mcp", "remove", "docs", "--json"]);
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    assert_eq!(json_stdout(&out)["removed"], "docs");
    let (code, _, err) = run(&env, &["mcp", "remove", "docs"]);
    assert_ne!(code, 0);
    assert!(err.contains("not found"), "{err}");
    let (code, out, _) = run(&env, &["mcp", "servers", "--json"]);
    assert_eq!(code, 0);
    let doc = json_stdout(&out);
    assert_eq!(doc["servers"].as_array().unwrap().len(), 1);
    assert_eq!(doc["servers"][0]["name"], "remote");
    let _ = std::fs::remove_dir_all(&env.root);
}

#[test]
fn legacy_config_and_mcp_files_migrate_and_disabled_servers_are_skipped_by_list() {
    let env = setup("legacy");
    std::fs::write(
        env.cfg.join("config.toml"),
        "model = \"legacy-model\"\n[[mcp.servers]]\nname = \"legacy-docs\"\ncommand = \"mcp-docs\"\n[[mcp.servers]]\nname = \"legacy-off\"\ncommand = \"mcp-off\"\nenabled = false\n",
    )
    .unwrap();

    // `servers --json` loads legacy config and migrates both files.
    let (code, out, err) = run(&env, &["mcp", "servers", "--json"]);
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    let doc = json_stdout(&out);
    let servers = doc["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 2, "{doc}");
    assert_eq!(servers[0]["name"], "legacy-docs");
    assert_eq!(servers[0]["active"], true);
    assert_eq!(servers[1]["name"], "legacy-off");
    assert_eq!(servers[1]["enabled"], false);
    assert!(env.cfg.join("tea_config.toml").is_file(), "legacy config.toml migrated");
    assert!(env.cfg.join("config.toml").is_file(), "legacy config.toml kept");
    assert!(env.cfg.join("mcp_config.toml").is_file(), "legacy [mcp] migrated to mcp_config.toml");
    let migrated_text = std::fs::read_to_string(env.cfg.join("mcp_config.toml")).unwrap();
    assert!(!migrated_text.contains("[mcp"), "mcp_config.toml uses top-level [[servers]]: {migrated_text}");
    assert_eq!(migrated_text.matches("[[servers]]").count(), 2, "{migrated_text}");

    // `te doctor` reports the general config and both servers (disabled marked).
    let (code, out, err) = run(&env, &["doctor"]);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(out.contains("config model: legacy-model"), "{out}");
    assert!(out.contains("mcp server `legacy-docs`:"), "{out}");
    assert!(out.contains("mcp server `legacy-off` (disabled):"), "{out}");

    // `mcp list --json` does not attempt to connect disabled servers: with only
    // the disabled server left, the list is empty and succeeds even though its
    // command does not exist.
    let (code, out, err) = run(&env, &["mcp", "remove", "legacy-docs", "--json"]);
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    let (code, out, err) = run(&env, &["mcp", "list", "--json"]);
    assert_eq!(code, 0, "disabled server must not be connected: stderr={err} stdout={out}");
    let rows = json_stdout(&out);
    assert_eq!(rows.as_array().map(|a| a.len()), Some(0), "{rows}");
    let _ = std::fs::remove_dir_all(&env.root);
}

#[test]
fn mcp_servers_lists_trusted_project_and_plugin_sources_readonly() {
    let env = setup("sources");
    std::fs::write(env.cfg.join("mcp_config.toml"), "[[servers]]\nname = \"docs\"\ncommand = \"user-docs\"\n").unwrap();
    std::fs::create_dir_all(env.ws.join(".tea")).unwrap();
    std::fs::write(
        env.ws.join(".tea/mcp_config.toml"),
        "[[servers]]\nname = \"repo\"\ncommand = \"proj-repo\"\n[[servers]]\nname = \"docs\"\ncommand = \"proj-override\"\n",
    )
    .unwrap();
    let plugin_dir = env.cfg.join("plugins/wired");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let manifest = serde_json::json!({
        "name": "wired", "version": "1.0.0", "description": "mcp listing test",
        "mcp": [
            {"name": "pfake", "command": "plugin-fake", "env": {"PLUGIN_SECRET": "s3cret-plugin-value"}, "pass_env": ["GITHUB_TOKEN"]},
            {"name": "docs", "command": "plugin-shadowed"},
            {"name": "bad", "command": "x", "url": "http://127.0.0.1:1/mcp"}
        ]
    });
    std::fs::write(plugin_dir.join("plugin.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

    // Untrusted: project entries are hidden, plugins are shown readonly.
    let (code, out, err) = run(&env, &["mcp", "servers", "--json"]);
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    assert!(!out.contains("s3cret-plugin-value"), "servers --json leaked plugin env value: {out}");
    let doc = json_stdout(&out);
    assert_eq!(doc["trusted"], false);
    let rows = doc["servers"].as_array().unwrap();
    let names: Vec<&str> = rows.iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["docs", "pfake", "docs", "bad"], "{rows:?}");
    assert_eq!(rows[0]["source"], "user");
    assert_eq!(rows[0]["active"], true);
    assert_eq!(rows[1]["source"], "plugin:wired");
    assert_eq!(rows[1]["readonly"], true);
    assert_eq!(rows[1]["active"], true);
    assert_eq!(rows[1]["env_keys"], serde_json::json!(["PLUGIN_SECRET"]));
    assert_eq!(rows[1]["pass_env"], serde_json::json!(["GITHUB_TOKEN"]));
    // Plugin `docs` is shadowed by the user server; `bad` is invalid (both transports).
    assert_eq!(rows[2]["source"], "plugin:wired");
    assert_eq!(rows[2]["active"], false);
    assert_eq!(rows[2]["valid"], true);
    assert!(rows[2]["error"].as_str().unwrap().contains("already in use"), "{rows:?}");
    assert_eq!(rows[3]["valid"], false);
    assert_eq!(rows[3]["active"], false);

    // Trust the workspace via the CLI: project entries appear readonly, and the
    // project server colliding with the user `docs` is omitted.
    let (code, _, err) = run(&env, &["trust", "allow"]);
    assert_eq!(code, 0, "stderr: {err}");
    let (code, out, err) = run(&env, &["mcp", "servers", "--json"]);
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    let doc = json_stdout(&out);
    assert_eq!(doc["trusted"], true);
    let rows = doc["servers"].as_array().unwrap();
    let repo = rows.iter().find(|r| r["name"] == "repo").expect("project server listed");
    assert_eq!(repo["source"], "project");
    assert_eq!(repo["readonly"], true);
    assert_eq!(repo["active"], true);
    assert!(rows.iter().filter(|r| r["name"] == "docs").all(|r| r["source"] != "project"), "project must not override user `docs`: {rows:?}");
    let _ = std::fs::remove_dir_all(&env.root);
}

#[test]
fn mcp_test_and_list_with_fake_server() {
    let env = setup("test");
    let Some(fake) = fake_mcp_bin() else {
        eprintln!("skipping fake MCP connection checks: tea-fake-mcp binary not found next to te");
        let (code, out, _) = run(&env, &["mcp", "test", "missing", "--json"]);
        assert_eq!(code, 1);
        let doc = json_stdout(&out);
        assert_eq!(doc["connected"], false);
        assert_eq!(doc["server"], "missing");
        assert!(doc["error"].as_str().unwrap().contains("not found"), "{doc}");
        let _ = std::fs::remove_dir_all(&env.root);
        return;
    };
    let fake_arg = fake.display().to_string();
    let (code, out, err) = run(&env, &["mcp", "add", "fake", "--command", fake_arg.as_str(), "--env", "FAKE_ENV=not-printed", "--disabled", "--json"]);
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    assert!(!out.contains("not-printed"));

    // `mcp test` connects to the named server even while it is disabled.
    let (code, out, err) = run(&env, &["mcp", "test", "fake", "--json"]);
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    let doc = json_stdout(&out);
    assert_eq!(doc["server"], "fake");
    assert_eq!(doc["source"], "user");
    assert_eq!(doc["connected"], true, "{doc}");
    assert_eq!(doc["transport"], "stdio");
    let tools = doc["tools"].as_array().expect("tools array");
    assert!(tools.iter().any(|t| t["name"] == "echo" && t["full_name"] == "mcp__fake__echo"), "{tools:?}");
    assert!(doc["server_info"].is_object(), "{doc}");

    // Disabled -> `mcp list --json` does not connect it.
    let (code, out, err) = run(&env, &["mcp", "list", "--json"]);
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    assert_eq!(json_stdout(&out).as_array().map(|a| a.len()), Some(0), "disabled server must not be listed/connected: {out}");

    // Enable -> `mcp list --json` connects and lists tools.
    let (code, _, err) = run(&env, &["mcp", "enable", "fake"]);
    assert_eq!(code, 0, "stderr: {err}");
    let (code, out, err) = run(&env, &["mcp", "list", "--json"]);
    assert_eq!(code, 0, "stderr: {err}\nstdout: {out}");
    let rows = json_stdout(&out);
    let row = rows.as_array().and_then(|a| a.iter().find(|r| r["server"] == "fake")).unwrap_or_else(|| panic!("fake server missing from list: {out}"));
    assert_eq!(row["connected"], true, "{row}");
    assert_eq!(row["env_keys"], serde_json::json!(["FAKE_ENV"]), "{row}");
    assert!(!out.contains("not-printed"));
    let tools = row["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["full_name"] == "mcp__fake__echo"), "{tools:?}");

    // Unknown server: JSON failure with exit code 1.
    let (code, out, _) = run(&env, &["mcp", "test", "missing", "--json"]);
    assert_eq!(code, 1);
    let doc = json_stdout(&out);
    assert_eq!(doc["connected"], false);
    assert!(doc["error"].as_str().unwrap().contains("not found"), "{doc}");
    let _ = std::fs::remove_dir_all(&env.root);
}
