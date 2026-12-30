//! Lazy, isolated Node/Bun extension host. The Rust process never links V8/QuickJS: it spawns a
//! child process only when an IDE extension actually needs to activate or run a command, and
//! talks to it over newline-delimited JSON on stdio.

use crate::host_js::HOST_JS;
use crate::store::ExtensionsStore;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_LOG_LINES: usize = 400;
const ACTIVATE_TIMEOUT: Duration = Duration::from_secs(60);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeKind {
    Bun,
    Node,
}

#[derive(Debug, Clone)]
pub struct Runtime {
    pub program: String,
    pub kind: RuntimeKind,
    pub version: String,
}

/// Detect an external JS runtime. `TEA_EXT_RUNTIME` overrides lookup; otherwise Bun (faster,
/// native TS) is preferred over Node.
pub fn detect_runtime() -> Option<Runtime> {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(explicit) = std::env::var("TEA_EXT_RUNTIME") {
        let trimmed = explicit.trim().to_string();
        if !trimmed.is_empty() {
            candidates.push(trimmed);
        }
    }
    candidates.push("bun".to_string());
    candidates.push("node".to_string());
    for prog in candidates {
        if let Some(rt) = probe_runtime(&prog) {
            return Some(rt);
        }
    }
    None
}

fn probe_runtime(prog: &str) -> Option<Runtime> {
    let out = Command::new(prog).arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let kind = if version.to_ascii_lowercase().contains("bun") { RuntimeKind::Bun } else { RuntimeKind::Node };
    Some(Runtime { program: prog.to_string(), kind, version })
}

/// Environment variables exposed to the extension host child. Everything else (API keys,
/// tokens, credentials from the parent process) is withheld on purpose.
const SAFE_ENV: &[&str] = &[
    "PATH",
    "Path",
    "PATHEXT",
    "SystemRoot",
    "SYSTEMROOT",
    "SystemDrive",
    "windir",
    "WINDIR",
    "ComSpec",
    "COMSPEC",
    "OS",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "TEMP",
    "TMP",
    "TMPDIR",
    "USERPROFILE",
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramData",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "XDG_RUNTIME_DIR",
    "LANG",
    "LC_ALL",
    "TERM",
    "USER",
    "LOGNAME",
    "SHELL",
];

fn is_sensitive_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "AUTH", "CREDENTIAL", "COOKIE", "SESSION"].iter().any(|needle| upper.contains(needle))
}

enum Outcome {
    Reply(Value),
    Error(String),
    Timeout,
    Disconnected,
}

pub struct ExtensionHost {
    config_dir: PathBuf,
    workspace: Option<PathBuf>,
    runtime: Option<Runtime>,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    rx: Option<Receiver<Value>>,
    logs: Arc<Mutex<VecDeque<String>>>,
    next_id: u64,
}

impl ExtensionHost {
    pub fn new(config_dir: impl Into<PathBuf>, workspace: Option<PathBuf>) -> Self {
        Self {
            config_dir: config_dir.into(),
            workspace,
            runtime: detect_runtime(),
            child: None,
            stdin: None,
            rx: None,
            logs: Arc::new(Mutex::new(VecDeque::new())),
            next_id: 0,
        }
    }

    pub fn runtime_info(&self) -> Option<String> {
        self.runtime.as_ref().map(|r| {
            format!(
                "{} {}",
                match r.kind {
                    RuntimeKind::Bun => "bun",
                    RuntimeKind::Node => "node",
                },
                r.version
            )
        })
    }

    pub fn is_running(&self) -> bool {
        self.child.is_some()
    }

    pub fn logs(&self) -> Vec<String> {
        self.logs.lock().map(|l| l.iter().cloned().collect()).unwrap_or_default()
    }

    fn logs_tail(&self) -> String {
        let Ok(logs) = self.logs.lock() else { return String::new() };
        let skip = logs.len().saturating_sub(8);
        logs.iter().skip(skip).cloned().collect::<Vec<_>>().join(" | ")
    }

    fn push_log(logs: &Arc<Mutex<VecDeque<String>>>, line: String) {
        if let Ok(mut guard) = logs.lock() {
            if guard.len() >= MAX_LOG_LINES {
                guard.pop_front();
            }
            guard.push_back(line);
        }
    }

    fn materialize_host_script(&self) -> Result<PathBuf, String> {
        let host_dir = self.config_dir.join("extensions").join(".host");
        std::fs::create_dir_all(&host_dir).map_err(|e| format!("create {}: {e}", host_dir.display()))?;
        let host_path = host_dir.join("host.js");
        let up_to_date = std::fs::read_to_string(&host_path).map(|s| s == HOST_JS).unwrap_or(false);
        if !up_to_date {
            std::fs::write(&host_path, HOST_JS).map_err(|e| format!("write {}: {e}", host_path.display()))?;
        }
        Ok(host_path)
    }

    fn write_enabled_config(&self, state_dir: &Path) -> Result<PathBuf, String> {
        let store = ExtensionsStore::new(self.config_dir.clone());
        let enabled: Vec<Value> = store.list().into_iter().filter(|e| e.enabled).map(|e| json!({ "id": e.id, "path": e.dir })).collect();
        let config_path = state_dir.join("extensions.json");
        let bytes = serde_json::to_vec(&json!({ "extensions": enabled })).map_err(|e| e.to_string())?;
        std::fs::write(&config_path, bytes).map_err(|e| format!("write {}: {e}", config_path.display()))?;
        Ok(config_path)
    }

    /// Start the child process (idempotent). Called lazily by `activate`/`execute_command`.
    pub fn start(&mut self) -> Result<(), String> {
        if self.child.is_some() {
            return Ok(());
        }
        let rt = self.runtime.clone().ok_or_else(|| "no JavaScript runtime found: install Node.js or Bun (or set TEA_EXT_RUNTIME)".to_string())?;
        let host_path = self.materialize_host_script()?;
        let state_dir = self.config_dir.join("extensions").join(".state");
        std::fs::create_dir_all(&state_dir).map_err(|e| format!("create {}: {e}", state_dir.display()))?;
        let config_path = self.write_enabled_config(&state_dir)?;

        let mut cmd = Command::new(&rt.program);
        cmd.arg(&host_path);
        cmd.env_clear();
        for key in SAFE_ENV {
            if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }
        // Belt-and-braces: even if a safe-list entry were ever extended with a sensitive name.
        for (key, _) in std::env::vars() {
            if is_sensitive_env(&key) {
                cmd.env_remove(&key);
            }
        }
        cmd.env("TEA_EXT_STATE_DIR", &state_dir);
        cmd.env("TEA_EXT_CONFIG", &config_path);
        if let Some(ws) = &self.workspace {
            cmd.env("TEA_EXT_WORKSPACE", ws);
        }
        let cwd = match &self.workspace {
            Some(ws) if ws.is_dir() => ws.clone(),
            _ => self.config_dir.clone(),
        };
        cmd.current_dir(cwd);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| format!("failed to start extension host ({}): {e}", rt.program))?;
        let stdin = child.stdin.take().ok_or_else(|| "extension host stdin unavailable".to_string())?;
        let stdout = child.stdout.take().ok_or_else(|| "extension host stdout unavailable".to_string())?;
        let stderr = child.stderr.take();

        let logs = self.logs.clone();
        let (tx, rx) = mpsc::channel::<Value>();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(value) => {
                        if value.get("event").is_some() {
                            let formatted = format_event(&value);
                            Self::push_log(&logs, formatted);
                        } else if tx.send(value).is_err() {
                            break;
                        }
                    }
                    Err(_) => Self::push_log(&logs, format!("[stdout] {trimmed}")),
                }
            }
        });

        if let Some(stderr) = stderr {
            let logs = self.logs.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let formatted = match serde_json::from_str::<Value>(trimmed) {
                        Ok(value) if value.get("event").is_some() => format_event(&value),
                        _ => format!("[stderr] {trimmed}"),
                    };
                    Self::push_log(&logs, formatted);
                }
            });
        }

        self.child = Some(child);
        self.stdin = Some(stdin);
        self.rx = Some(rx);
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        if self.child.is_none() {
            self.start()?;
        }
        self.next_id += 1;
        let id = self.next_id;
        let message = json!({ "id": id, "method": method, "params": params });
        let mut line = serde_json::to_string(&message).map_err(|e| e.to_string())?;
        line.push('\n');
        {
            let stdin = self.stdin.as_mut().ok_or_else(|| "extension host stdin unavailable".to_string())?;
            if let Err(e) = stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()) {
                self.kill();
                return Err(format!("failed to write to extension host: {e}"));
            }
        }
        let outcome = {
            let deadline = Instant::now() + timeout;
            match self.rx.as_ref() {
                None => Outcome::Disconnected,
                Some(rx) => loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break Outcome::Timeout;
                    }
                    match rx.recv_timeout(remaining) {
                        Ok(value) => {
                            if value.get("id").and_then(Value::as_u64) == Some(id) {
                                if let Some(err) = value.get("error") {
                                    let msg = err.get("message").and_then(Value::as_str).unwrap_or("extension host error").to_string();
                                    break Outcome::Error(msg);
                                }
                                break Outcome::Reply(value.get("result").cloned().unwrap_or(Value::Null));
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => break Outcome::Timeout,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break Outcome::Disconnected,
                    }
                },
            }
        };
        match outcome {
            Outcome::Reply(v) => Ok(v),
            Outcome::Error(msg) => Err(msg),
            Outcome::Timeout => {
                let tail = self.logs_tail();
                self.kill();
                Err(format!(
                    "extension host timed out after {:?} on {method}{}",
                    timeout,
                    if tail.is_empty() { String::new() } else { format!(" (recent logs: {tail})") }
                ))
            }
            Outcome::Disconnected => {
                let tail = self.logs_tail();
                self.kill();
                Err(format!(
                    "extension host exited unexpectedly during {method}{}",
                    if tail.is_empty() { String::new() } else { format!(" (recent logs: {tail})") }
                ))
            }
        }
    }

    pub fn ping(&mut self) -> Result<Value, String> {
        self.request("ping", json!({}), Duration::from_secs(10))
    }

    pub fn activate(&mut self, id: &str) -> Result<Value, String> {
        self.request("activate", json!({ "id": id }), ACTIVATE_TIMEOUT)
    }

    pub fn deactivate(&mut self, id: &str) -> Result<Value, String> {
        self.request("deactivate", json!({ "id": id }), Duration::from_secs(15))
    }

    pub fn execute_command(&mut self, command: &str, args: &[Value]) -> Result<Value, String> {
        self.request("executeCommand", json!({ "command": command, "args": args }), COMMAND_TIMEOUT)
    }

    pub fn list_commands(&mut self) -> Result<Vec<String>, String> {
        let v = self.request("listCommands", json!({}), Duration::from_secs(10))?;
        Ok(v.get("commands").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default())
    }

    pub fn list_extensions(&mut self) -> Result<Vec<(String, bool)>, String> {
        let v = self.request("listExtensions", json!({}), Duration::from_secs(10))?;
        Ok(v.get("extensions")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|e| Some((e.get("id")?.as_str()?.to_string(), e.get("active").and_then(Value::as_bool).unwrap_or(false)))).collect())
            .unwrap_or_default())
    }

    pub fn shutdown(&mut self) {
        if self.child.is_some() {
            let _ = self.request("shutdown", json!({}), Duration::from_secs(3));
        }
        self.kill();
    }

    pub fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.stdin = None;
        self.rx = None;
    }
}

impl Drop for ExtensionHost {
    fn drop(&mut self) {
        self.kill();
    }
}

fn format_event(value: &Value) -> String {
    let event = value.get("event").and_then(Value::as_str).unwrap_or("event");
    match event {
        "log" => {
            let level = value.get("level").and_then(Value::as_str).unwrap_or("info");
            let message = value.get("message").and_then(Value::as_str).unwrap_or("");
            format!("[{level}] {message}")
        }
        "stdout" => format!("[stdout] {}", value.get("text").and_then(Value::as_str).unwrap_or("")),
        _ => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!(
            "tea_ext_host_{tag}_{}_{}_{n}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn install_fake(cfg: &Path, name: &str, pkg: Value, js: &str, enable: bool) -> String {
        let src = temp_dir("src");
        std::fs::create_dir_all(src.join("out")).unwrap();
        std::fs::write(src.join("package.json"), serde_json::to_vec_pretty(&pkg).unwrap()).unwrap();
        std::fs::write(src.join("out/extension.js"), js).unwrap();
        let store = ExtensionsStore::new(cfg.to_path_buf());
        let info = store.install_dir(&src).unwrap();
        if enable {
            store.set_enabled(&info.id, true).unwrap();
        }
        let _ = std::fs::remove_dir_all(&src);
        let _ = name;
        info.id
    }

    fn fake_pkg(name: &str, commands: &[&str]) -> Value {
        json!({
            "publisher": "test",
            "name": name,
            "version": "1.0.0",
            "displayName": name,
            "main": "./out/extension.js",
            "engines": { "vscode": "^1.90.0" },
            "activationEvents": [],
            "contributes": { "commands": commands.iter().map(|c| json!({"command": c, "title": c})).collect::<Vec<_>>() }
        })
    }

    const FAKE_JS: &str = r#"
const vscode = require('vscode');
exports.activate = function (context) {
  console.log('noise from console');
  process.stdout.write('raw stdout noise\n');
  let n = context.globalState.get('count', 0) + 1;
  context.globalState.update('count', n);
  context.subscriptions.push(vscode.commands.registerCommand('fake.echo', (a, b) => {
    return { sum: a + b, count: n, hasVscode: !!vscode.commands, secret: process.env.TEA_FAKE_API_TOKEN || null, runtime: typeof Bun !== 'undefined' ? 'bun' : 'node' };
  }));
  context.subscriptions.push(vscode.commands.registerCommand('fake.count', () => context.globalState.get('count', 0)));
  return { hello: 'world' };
};
exports.deactivate = function () {};
"#;

    #[test]
    fn host_activates_extension_runs_commands_and_persists_state() {
        if detect_runtime().is_none() {
            eprintln!("skipping: no node/bun runtime available");
            return;
        }
        std::env::set_var("TEA_FAKE_API_TOKEN", "must-not-leak");
        let root = temp_dir("main");
        let cfg = root.join("cfg");
        let id = install_fake(&cfg, "fake", fake_pkg("fake", &["fake.echo", "fake.count"]), FAKE_JS, true);
        assert_eq!(id, "test.fake");

        {
            let mut host = ExtensionHost::new(&cfg, None);
            assert!(!host.is_running(), "host must start lazily");
            let activated = host.activate(&id).unwrap();
            assert!(host.is_running());
            assert_eq!(activated["exports"]["hello"], "world");
            let r = host.execute_command("fake.echo", &[json!(2), json!(3)]).unwrap();
            assert_eq!(r["sum"], 5);
            assert_eq!(r["count"], 1);
            assert_eq!(r["hasVscode"], true);
            assert!(r["secret"].is_null(), "sensitive parent env vars must not reach extensions");
            let logs = host.logs();
            let joined = logs.join("\n");
            assert!(joined.contains("noise from console") || host.is_running());
            host.deactivate(&id).unwrap();
            host.shutdown();
            assert!(!host.is_running());
        }
        {
            // globalState survives host restart.
            let mut host = ExtensionHost::new(&cfg, None);
            let r = host.execute_command("fake.echo", &[json!(1), json!(1)]).unwrap();
            assert_eq!(r["count"], 2, "globalState should persist across host restarts");
            assert_eq!(r["sum"], 2);
            assert!(host.logs().iter().any(|l| l.contains("noise from console")), "console.log must be routed to logs, not protocol: {:?}", host.logs());
            host.shutdown();
        }
        std::env::remove_var("TEA_FAKE_API_TOKEN");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn command_execution_lazily_activates_from_contributes_and_reports_unknown() {
        if detect_runtime().is_none() {
            eprintln!("skipping: no node/bun runtime available");
            return;
        }
        let root = temp_dir("lazy");
        let cfg = root.join("cfg");
        let js = r#"
const vscode = require('vscode');
exports.activate = function (context) {
  context.subscriptions.push(vscode.commands.registerCommand('lazy.hello', (who) => 'hello ' + who));
};
"#;
        let id = install_fake(&cfg, "lazy", fake_pkg("lazy", &["lazy.hello"]), js, true);
        let mut host = ExtensionHost::new(&cfg, None);
        let r = host.execute_command("lazy.hello", &[json!("tea")]).unwrap();
        assert_eq!(r, "hello tea");
        let listed = host.list_extensions().unwrap();
        assert!(listed.iter().any(|(i, active)| i == &id && *active));
        let cmds = host.list_commands().unwrap();
        assert!(cmds.contains(&"lazy.hello".to_string()));
        let err = host.execute_command("nope.missing", &[]).unwrap_err();
        assert!(err.contains("command not found"), "unexpected error: {err}");
        host.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn disabled_extensions_are_not_loaded_into_host() {
        if detect_runtime().is_none() {
            eprintln!("skipping: no node/bun runtime available");
            return;
        }
        let root = temp_dir("disabled");
        let cfg = root.join("cfg");
        let js = "const v = require('vscode'); exports.activate = (ctx) => { ctx.subscriptions.push(v.commands.registerCommand('off.cmd', () => 1)); };";
        let id = install_fake(&cfg, "off", fake_pkg("off", &["off.cmd"]), js, false);
        let mut host = ExtensionHost::new(&cfg, None);
        let err = host.activate(&id).unwrap_err();
        assert!(err.contains("not enabled"), "unexpected: {err}");
        let err = host.execute_command("off.cmd", &[]).unwrap_err();
        assert!(err.contains("command not found"), "unexpected: {err}");
        host.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn typescript_entry_runs_via_node_type_stripping_or_bun() {
        let Some(rt) = detect_runtime() else {
            eprintln!("skipping: no node/bun runtime available");
            return;
        };
        let ts_supported = match rt.kind {
            RuntimeKind::Bun => true,
            RuntimeKind::Node => {
                let v = rt.version.trim().trim_start_matches('v');
                let mut it = v.split('.');
                let major: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                let minor: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                major > 23 || (major == 23 && minor >= 6) || (major == 22 && minor >= 18)
            }
        };
        if !ts_supported {
            eprintln!("skipping: runtime {} cannot strip TypeScript types", rt.version);
            return;
        }
        let root = temp_dir("ts");
        let cfg = root.join("cfg");
        let src = temp_dir("src-ts");
        std::fs::create_dir_all(src.join("out")).unwrap();
        let pkg = fake_pkg("ts-ext", &["ts.answer"]);
        std::fs::write(src.join("package.json"), serde_json::to_vec(&pkg).unwrap()).unwrap();
        std::fs::write(
            src.join("out/extension.ts"),
            "const vscode = require('vscode');\nexports.activate = (ctx: any) => { const n: number = 41; ctx.subscriptions.push(vscode.commands.registerCommand('ts.answer', () => n + 1)); return { answer: n + 1 }; };\n",
        )
        .unwrap();
        let mut pkg_json: Value = serde_json::from_slice(&std::fs::read(src.join("package.json")).unwrap()).unwrap();
        pkg_json["main"] = json!("./out/extension.ts");
        std::fs::write(src.join("package.json"), serde_json::to_vec(&pkg_json).unwrap()).unwrap();
        let store = ExtensionsStore::new(cfg.clone());
        let info = store.install_dir(&src).unwrap();
        store.set_enabled(&info.id, true).unwrap();
        let mut host = ExtensionHost::new(&cfg, None);
        let r = host.execute_command("ts.answer", &[]).unwrap();
        assert_eq!(r, 42);
        host.shutdown();
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&src);
    }

    #[test]
    fn workspace_fs_documents_and_workspace_edit_work() {
        if detect_runtime().is_none() {
            eprintln!("skipping: no node/bun runtime available");
            return;
        }
        let root = temp_dir("ws");
        let cfg = root.join("cfg");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("hello.txt"), "hello world\n").unwrap();
        let js = r#"
const vscode = require('vscode');
exports.activate = function (context) {
  context.subscriptions.push(vscode.commands.registerCommand('ws.edit', async () => {
    const folder = vscode.workspace.workspaceFolders[0].uri;
    const uri = vscode.Uri.joinPath(folder, 'hello.txt');
    const doc = await vscode.workspace.openTextDocument(uri);
    const before = doc.getText();
    const idx = before.indexOf('world');
    const start = doc.positionAt(idx);
    const edit = new vscode.WorkspaceEdit();
    edit.replace(uri, new vscode.Range(start, start.translate(0, 5)), 'tea');
    const applied = await vscode.workspace.applyEdit(edit);
    await doc.save();
    const bytes = await vscode.workspace.fs.readFile(uri);
    await vscode.workspace.fs.writeFile(vscode.Uri.joinPath(folder, 'out.txt'), Buffer.from('written', 'utf8'));
    const entries = await vscode.workspace.fs.readDirectory(folder);
    return { applied, text: Buffer.from(bytes).toString('utf8'), names: entries.map(e => e[0]).sort() };
  }));
};
"#;
        install_fake(&cfg, "ws", fake_pkg("ws", &["ws.edit"]), js, true);
        let mut host = ExtensionHost::new(&cfg, Some(ws.clone()));
        let r = host.execute_command("ws.edit", &[]).unwrap();
        assert_eq!(r["applied"], true);
        assert_eq!(r["text"], "hello tea\n");
        assert_eq!(std::fs::read_to_string(ws.join("hello.txt")).unwrap(), "hello tea\n");
        assert_eq!(std::fs::read_to_string(ws.join("out.txt")).unwrap(), "written");
        let names: Vec<&str> = r["names"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(names.contains(&"hello.txt") && names.contains(&"out.txt"));
        host.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }
}
