//! `workspace_dependencies` tool backend: read-only facts about the workspace
//! and the local toolchain that Tea's tools rely on.
//!
//! Only executable PATHS and version strings are reported — never environment
//! variable values, tokens or other secrets.

use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

fn probe_command(program: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: probes must never flash a console window.
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

fn command_output(program: &Path, args: &[&str]) -> Option<String> {
    let out = probe_command(program, args).output().ok()?;
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        text = String::from_utf8_lossy(&out.stderr).trim().to_string();
    }
    let first = text.lines().next().unwrap_or("").trim().to_string();
    if first.chars().count() > 160 {
        Some(first.chars().take(160).collect())
    } else {
        Some(first)
    }
}

/// Full stdout of a successful probe (every line, no 160-char cap); `None`
/// when the command cannot run or exits non-zero. Used for multi-line probes
/// such as `rustup toolchain list` and `rustc -vV`.
fn command_stdout(program: &Path, args: &[&str]) -> Option<String> {
    let out = probe_command(program, args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn first_line_tool(name: &str, programs: &[&str], version_args: &[&str]) -> Value {
    for prog in programs {
        if let Some(path) = tea_runner::find_on_path(prog) {
            let version = command_output(&path, version_args).unwrap_or_default();
            return json!({"name": name, "found": true, "program": prog, "path": path.display().to_string(), "version": version});
        }
    }
    json!({"name": name, "found": false})
}

fn git_facts(cwd: &Path) -> Value {
    let git = tea_runner::find_on_path("git");
    let Some(git) = git else {
        return json!({"available": false});
    };
    let root = command_output(&git, &["-C", &cwd.display().to_string(), "rev-parse", "--show-toplevel"]);
    let branch = command_output(&git, &["-C", &cwd.display().to_string(), "rev-parse", "--abbrev-ref", "HEAD"]);
    json!({
        "available": true,
        "root": root.filter(|s| !s.is_empty()),
        "branch": branch.filter(|s| !s.is_empty() && s != "HEAD"),
    })
}

/// Parse `rustup toolchain list` into `(installed, active)`.
///
/// Each non-empty line starts with the toolchain name; rustup appends
/// `(default)` for the default toolchain and `(active)` for a directory
/// override. rustup lists the default before the override, so an `(active)`
/// line must win over a `(default)` line; the first marked line of each kind
/// wins, matching rustup's listing order.
fn parse_rustup_toolchains(list: &str) -> (Vec<String>, Option<String>) {
    let mut installed = Vec::new();
    let mut active: Option<String> = None;
    let mut default: Option<String> = None;
    for line in list.lines() {
        let Some(name) = line.split_whitespace().next() else {
            continue;
        };
        installed.push(name.to_string());
        let lower = line.to_ascii_lowercase();
        let marker = lower.split_once('(').map(|(_, rest)| rest).unwrap_or("");
        if marker.contains("active") {
            if active.is_none() {
                active = Some(name.to_string());
            }
        } else if lower.contains("default") && default.is_none() {
            default = Some(name.to_string());
        }
    }
    (installed, active.or(default))
}

fn rust_facts() -> Value {
    let Some(rustup) = tea_runner::find_on_path("rustup") else {
        return json!({"available": false});
    };
    let listing = command_stdout(&rustup, &["toolchain", "list"]).unwrap_or_default();
    let (installed, active) = parse_rustup_toolchains(&listing);
    let host = tea_runner::find_on_path("rustc")
        .and_then(|rustc| command_stdout(&rustc, &["-vV"]))
        .and_then(|out| out.lines().map(str::trim).find(|line| line.starts_with("host:")).map(str::to_string));
    json!({
        "available": true,
        "active_toolchain": active,
        "host": host,
        "installed_toolchains": installed,
    })
}

fn verify_plan_json(cwd: &Path) -> Value {
    let kind = format!("{:?}", tea_runner::detect_project(cwd)).to_lowercase();
    let plan = tea_runner::detect_verify_plan(cwd);
    let commands: Vec<Value> = plan
        .commands
        .iter()
        .map(|c| {
            json!({
                "name": c.name,
                "kind": format!("{:?}", c.kind).to_lowercase(),
                "command": c.display(),
            })
        })
        .collect();
    json!({
        "project_kind": kind,
        "language": plan.language,
        "commands": commands,
        "notes": plan.notes,
        "empty": commands.is_empty(),
    })
}

/// Probe the workspace at `cwd` and the local toolchain.
///
/// The returned object is deterministic JSON: `cwd`, `git`, `tools`,
/// `missing`, `verify_plan`, `rust`, `tea`, `office`.
pub fn workspace_dependencies(cwd: &Path) -> Value {
    let canonical = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut tools: Vec<Value> = vec![first_line_tool("cargo", &["cargo"], &["--version"])];
    tools.push(first_line_tool("rustc", &["rustc"], &["--version"]));
    tools.push(first_line_tool("python", &["python3", "python"], &["--version"]));
    tools.push(first_line_tool("git", &["git"], &["--version"]));
    tools.push(first_line_tool("node", &["node"], &["--version"]));
    tools.push(first_line_tool("pnpm", &["pnpm"], &["--version"]));
    tools.push(first_line_tool("rust-analyzer", &["rust-analyzer"], &["--version"]));
    tools.push(first_line_tool("pyright", &["pyright"], &["--version"]));
    tools.push(first_line_tool("clangd", &["clangd"], &["--version"]));
    tools.push(first_line_tool("lldb-dap", &["lldb-dap"], &["--version"]));

    // debugpy is a Python module, not an executable: probe with the python found above.
    let debugpy = match tools.iter().find(|t| t["name"] == "python" && t["found"] == true).and_then(|t| t["path"].as_str()) {
        Some(py) => {
            let out = command_output(Path::new(py), &["-c", "import debugpy; print(getattr(debugpy, '__version__', 'installed'))"]);
            json!({"name": "debugpy", "found": out.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false), "version": out.unwrap_or_default()})
        }
        None => json!({"name": "debugpy", "found": false}),
    };
    tools.push(debugpy);

    let missing: Vec<String> = tools.iter().filter(|t| t["found"] != true).filter_map(|t| t["name"].as_str().map(str::to_string)).collect();

    json!({
        "cwd": canonical.display().to_string(),
        "git": git_facts(&canonical),
        "tools": tools,
        "missing": missing,
        "verify_plan": verify_plan_json(&canonical),
        "rust": rust_facts(),
        "tea": {
            "version": env!("CARGO_PKG_VERSION"),
            "executable": std::env::current_exe().ok().map(|p| p.display().to_string()),
        },
        "office": {
            "native": true,
            "tools": ["office_read", "office_create", "office_edit", "office_check"],
            "note": "Tea reads and writes docx/pptx/xlsx natively; no LibreOffice or Python office libraries are required.",
        },
        "note": "Paths and versions only; environment variable values are never read.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn probe_reports_shape_and_finds_cargo() {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("tea_deps_test_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let v = workspace_dependencies(&dir);
        assert!(!v["cwd"].as_str().unwrap().is_empty());
        let tools = v["tools"].as_array().unwrap();
        assert!(tools.len() >= 10);
        // cargo is guaranteed to exist in a cargo test process.
        let cargo = tools.iter().find(|t| t["name"] == "cargo").unwrap();
        assert_eq!(cargo["found"], true, "cargo must be found: {cargo:?}");
        assert!(cargo["version"].as_str().unwrap_or("").to_lowercase().contains("cargo"));
        assert!(v["missing"].is_array());
        assert!(v["verify_plan"].is_object());
        let rust = &v["rust"];
        assert!(rust.is_object(), "rust facts expected: {rust}");
        if rust["available"] == true {
            assert!(rust["installed_toolchains"].is_array(), "installed_toolchains must be an array: {rust}");
            assert!(rust["active_toolchain"].is_string() || rust["active_toolchain"].is_null(), "active_toolchain must be string or null: {rust}");
            assert!(rust["host"].is_string() || rust["host"].is_null(), "host must be string or null: {rust}");
        } else {
            assert_eq!(rust["available"], false, "unavailable rust facts: {rust}");
        }
        assert!(v["office"]["native"] == true);
        assert!(v["tea"]["version"].is_string());
    }

    #[test]
    fn parse_rustup_toolchains_prefers_active_override_over_default() {
        let listing = "stable-x86_64-pc-windows-msvc (default)\n1.99.1-x86_64-pc-windows-gnu (active)\nnightly-x86_64-pc-windows-msvc\n";
        let (installed, active) = parse_rustup_toolchains(listing);
        let installed: Vec<&str> = installed.iter().map(String::as_str).collect();
        assert_eq!(installed, ["stable-x86_64-pc-windows-msvc", "1.99.1-x86_64-pc-windows-gnu", "nightly-x86_64-pc-windows-msvc"]);
        assert_eq!(active.as_deref(), Some("1.99.1-x86_64-pc-windows-gnu"));
    }

    #[test]
    fn parse_rustup_toolchains_falls_back_to_default_and_handles_empty() {
        let (installed, active) = parse_rustup_toolchains("stable-x86_64-pc-windows-msvc (default)\n");
        let installed: Vec<&str> = installed.iter().map(String::as_str).collect();
        assert_eq!(installed, ["stable-x86_64-pc-windows-msvc"]);
        assert_eq!(active.as_deref(), Some("stable-x86_64-pc-windows-msvc"));

        let (installed, active) = parse_rustup_toolchains("foo (default)\nbar (active)\nbaz (active)\n");
        assert_eq!(installed.len(), 3);
        assert_eq!(active.as_deref(), Some("bar"));

        let (installed, active) = parse_rustup_toolchains("qux (active, default)\nfoo (default)\n");
        let installed: Vec<&str> = installed.iter().map(String::as_str).collect();
        assert_eq!(installed, ["qux", "foo"]);
        assert_eq!(active.as_deref(), Some("qux"));

        assert_eq!(parse_rustup_toolchains(""), (Vec::new(), None));
        assert_eq!(parse_rustup_toolchains("  \n\t\n"), (Vec::new(), None));
    }

    #[test]
    fn probe_detects_python_verify_plan() {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("tea_deps_py_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("app.py"), "def add(a, b):\n    return a + b\n").unwrap();
        std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"demo\"\n").unwrap();
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(dir.join("tests").join("test_app.py"), "from app import add\n\ndef test_add():\n    assert add(1, 2) == 3\n").unwrap();
        let v = workspace_dependencies(&dir);
        assert_eq!(v["verify_plan"]["project_kind"], "python");
        assert!(!v["verify_plan"]["commands"].as_array().unwrap().is_empty());
    }
}
