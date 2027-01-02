use crate::protocol::{encode_message, parse_publish_diagnostics, path_to_uri, read_message, Diagnostic};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspSpec {
    pub language: String,
    pub command: String,
    pub args: Vec<String>,
    pub available: bool,
}

/// Detect the diagnostics language server for a project, if known.
/// Availability is checked on PATH; missing servers are reported, never fatal.
pub fn detect_lsp_specs(root: &Path) -> Vec<LspSpec> {
    use tea_runner::{detect_project, find_on_path, ProjectKind};
    let mk = |lang: &str, cmd: &str, args: &[&str]| LspSpec {
        language: lang.to_string(),
        command: cmd.to_string(),
        args: args.iter().map(|s| s.to_string()).collect(),
        available: find_on_path(cmd).is_some(),
    };
    match detect_project(root) {
        ProjectKind::Rust => vec![mk("rust", "rust-analyzer", &[])],
        ProjectKind::Python => {
            for cmd in ["basedpyright-langserver", "pyright-langserver"] {
                let s = mk("python", cmd, &["--stdio"]);
                if s.available {
                    return vec![s];
                }
            }
            vec![mk("python", "pyright-langserver", &["--stdio"])]
        }
        ProjectKind::Cpp => vec![mk("cpp", "clangd", &[])],
        ProjectKind::Unknown => Vec::new(),
    }
}

/// Rust projects choose the programs that rust-analyzer starts, in
/// `rust-toolchain.toml`, `.cargo/config.toml` and `rust-project.json`. It is
/// only for trusted workspaces, as in its own editor extension.
pub fn needs_trust(spec: &LspSpec) -> bool {
    spec.language == "rust"
}

/// By default rust-analyzer runs `build.rs`, procedural macros and `cargo check`
/// without asking. The agent may write those files without an approval, so this
/// would run code that nobody approved. `verify` runs the same checks with one.
fn rust_options() -> Value {
    json!({"cargo": {"buildScripts": {"enable": false}}, "procMacro": {"enable": false}, "checkOnSave": false})
}

/// Reports about what [`rust_options`] switches off, not about the code.
pub(crate) fn is_about_options(d: &Diagnostic) -> bool {
    d.message.contains("proc-macro expansion is disabled") || d.message.contains("`OUT_DIR` not set")
}

/// What a server reports on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    /// `publishDiagnostics`. The URI is kept even when the list is empty: a
    /// publish with `[]` *clears* the diagnostics for that document and must
    /// still wake a waiting caller.
    Published { uri: String, version: Option<i64>, items: Vec<Diagnostic> },
    /// rust-analyzer: false while the project is loading. Its diagnostics are
    /// empty until then.
    Ready(bool),
}

fn server_event(message: &Value) -> Option<ServerEvent> {
    let params = message.get("params")?;
    match message.get("method")?.as_str()? {
        "textDocument/publishDiagnostics" => Some(ServerEvent::Published {
            uri: params.get("uri").and_then(|u| u.as_str()).unwrap_or("").to_string(),
            version: params.get("version").and_then(|v| v.as_i64()),
            items: parse_publish_diagnostics(params),
        }),
        "experimental/serverStatus" => Some(ServerEvent::Ready(params.get("quiescent")?.as_bool()?)),
        _ => None,
    }
}

/// Diagnostics-only LSP client over a spawned language server's stdio.
pub struct LspClient {
    child: Child,
    stdin: ChildStdin,
    /// Messages that are not yet written. A pass can be cancelled halfway
    /// through one; the rest goes out first next time, so that the next message
    /// does not start in the middle of it.
    unsent: VecDeque<u8>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    events: mpsc::UnboundedReceiver<ServerEvent>,
    next_id: u64,
    language: String,
    ready: bool,
    reports_status: bool,
    pulls: bool,
}

/// The command that starts `spec`, including servers that npm installs as
/// `.cmd` files on Windows.
pub fn server_command(spec: &LspSpec) -> Command {
    let mut cmd = Command::new(tea_runner::launch::program(&spec.command));
    cmd.args(&spec.args);
    tea_runner::env::restrict(cmd.as_std_mut());
    tea_runner::launch::search_path_only(cmd.as_std_mut());
    cmd
}

pub(crate) fn exited() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "LSP server closed before responding")
}

impl LspClient {
    pub async fn spawn(spec: &LspSpec, root: &Path) -> std::io::Result<Self> {
        let debug = std::env::var("TEA_LSP_DEBUG").map(|v| v == "1").unwrap_or(false);
        let mut cmd = server_command(spec);
        cmd.current_dir(root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(if debug { Stdio::inherit() } else { Stdio::null() }).kill_on_drop(true);
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("LSP stdin unavailable"))?;
        let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("LSP stdout unavailable"))?;
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> = Arc::new(Mutex::new(HashMap::new()));
        let pending_reader = pending.clone();
        let (event_tx, events) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                let read_res = read_message(&mut reader).await;
                if debug {
                    match &read_res {
                        Ok(Some(m)) => eprintln!("[lsp-debug] <- {}", serde_json::to_string(m).unwrap_or_default().chars().take(160).collect::<String>()),
                        Ok(None) => eprintln!("[lsp-debug] <- EOF"),
                        Err(e) => eprintln!("[lsp-debug] <- read error: {e}"),
                    }
                }
                match read_res {
                    Ok(Some(msg)) => {
                        if let Some(id) = msg.get("id").and_then(|v| v.as_u64()) {
                            if msg.get("method").is_none() {
                                if let Some(tx) = pending_reader.lock().unwrap().remove(&id) {
                                    let _ = tx.send(msg);
                                }
                                continue;
                            }
                        }
                        if let Some(event) = server_event(&msg) {
                            let _ = event_tx.send(event);
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
            // Server exited: wake any in-flight requests with an error instead
            // of letting them wait for the full request timeout.
            pending_reader.lock().unwrap().clear();
        });
        Ok(Self {
            child,
            stdin,
            unsent: VecDeque::new(),
            pending,
            events,
            next_id: 0,
            language: spec.language.clone(),
            ready: true,
            reports_status: false,
            pulls: false,
        })
    }

    async fn send_raw(&mut self, value: &Value) -> std::io::Result<()> {
        self.unsent.extend(encode_message(value));
        self.stdin.write_all_buf(&mut self.unsent).await?;
        self.stdin.flush().await
    }

    pub async fn request(&mut self, method: &str, params: Value) -> std::io::Result<Value> {
        self.request_within(method, params, Duration::from_secs(10)).await
    }

    pub async fn request_within(&mut self, method: &str, params: Value, limit: Duration) -> std::io::Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        self.send_raw(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await?;
        match timeout(limit, rx).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) => Err(exited()),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "LSP request timed out"))
            }
        }
    }

    pub async fn notify(&mut self, method: &str, params: Value) -> std::io::Result<()> {
        self.send_raw(&json!({"jsonrpc": "2.0", "method": method, "params": params})).await
    }

    pub async fn initialize(&mut self, root: &Path) -> std::io::Result<()> {
        let mut params = json!({
            "processId": null,
            "rootUri": path_to_uri(root),
            "capabilities": {
                "textDocument": {
                    "publishDiagnostics": {"relatedInformation": false},
                    "diagnostic": {"dynamicRegistration": false, "relatedDocumentSupport": false}
                },
                "experimental": {"serverStatusNotification": true}
            },
            "workspaceFolders": null
        });
        if self.language == "rust" {
            params["initializationOptions"] = rust_options();
        }
        let reply = self.request("initialize", params).await?;
        if let Some(message) = reply.pointer("/error/message").and_then(|m| m.as_str()) {
            return Err(std::io::Error::other(message.to_string()));
        }
        self.pulls = reply.pointer("/result/capabilities/diagnosticProvider").is_some_and(|p| p.is_object());
        self.reports_status = reply.pointer("/result/serverInfo/name").and_then(|n| n.as_str()) == Some("rust-analyzer");
        self.ready = !self.reports_status;
        self.notify("initialized", json!({})).await
    }

    /// Whether the server has loaded the project, as far as it tells.
    pub fn is_ready(&self) -> bool {
        self.ready
    }

    /// Whether the server says when it has loaded the project.
    pub fn reports_status(&self) -> bool {
        self.reports_status
    }

    /// Whether the server answers `textDocument/diagnostic` requests.
    pub fn answers_pulls(&self) -> bool {
        self.pulls
    }

    /// False once the server has closed its output and every report was read.
    pub fn is_running(&self) -> bool {
        !(self.events.is_closed() && self.events.is_empty())
    }

    pub async fn did_open(&mut self, path: &Path, language_id: &str) -> std::io::Result<()> {
        let text = tea_workspace::text_file::TextFile::read(path, None)?.text;
        let uri = path_to_uri(path);
        self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {"uri": uri, "languageId": language_id, "version": 1, "text": text}
            }),
        )
        .await
    }

    pub async fn did_change(&mut self, path: &Path, version: i64, text: String) -> std::io::Result<()> {
        let uri = path_to_uri(path);
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": version},
                "contentChanges": [{"text": text}]
            }),
        )
        .await
    }

    /// Wait up to `timeout_ms` for the next publishDiagnostics batch as
    /// `(uri, diagnostics)`. An empty `diagnostics` list is a valid batch: it
    /// clears the diagnostics previously published for that URI.
    pub async fn next_diagnostics(&mut self, timeout_ms: u64) -> Option<(String, Vec<Diagnostic>)> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            if let ServerEvent::Published { uri, items, .. } = self.next_event(deadline.saturating_duration_since(Instant::now())).await? {
                return Some((uri, items));
            }
        }
    }

    /// The next report of the server. `None` when `wait` passes without one or
    /// the server has exited.
    pub async fn next_event(&mut self, wait: Duration) -> Option<ServerEvent> {
        let event = timeout(wait, self.events.recv()).await.ok()??;
        if let ServerEvent::Ready(ready) = event {
            self.ready = ready;
        }
        Some(event)
    }

    pub async fn shutdown(mut self) {
        let _ = timeout(Duration::from_secs(2), self.request("shutdown", json!(null))).await;
        let _ = self.notify("exit", json!(null)).await;
        let _ = timeout(Duration::from_secs(2), self.child.wait()).await;
        let _ = self.child.kill().await;
    }
}

/// Helper for callers that only need a path check.
pub fn command_available(cmd: &str) -> Option<PathBuf> {
    tea_runner::find_on_path(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_lsp_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detects_specs_per_project_kind() {
        let rust = tmp("rust");
        std::fs::write(rust.join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        let specs = detect_lsp_specs(&rust);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].language, "rust");
        assert_eq!(specs[0].command, "rust-analyzer");

        let py = tmp("python");
        std::fs::write(py.join("pyproject.toml"), "[tool.pytest.ini_options]\n").unwrap();
        let specs = detect_lsp_specs(&py);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].language, "python");
        assert!(specs[0].command.ends_with("pyright-langserver"));
        assert_eq!(specs[0].args, vec!["--stdio"]);

        let cpp = tmp("cpp");
        std::fs::write(cpp.join("CMakeLists.txt"), "cmake_minimum_required(VERSION 3.10)\n").unwrap();
        let specs = detect_lsp_specs(&cpp);
        assert_eq!(specs[0].language, "cpp");
        assert_eq!(specs[0].command, "clangd");

        let unknown = tmp("unknown");
        assert!(detect_lsp_specs(&unknown).is_empty());
        let _ = std::fs::remove_dir_all(&rust);
        let _ = std::fs::remove_dir_all(&py);
        let _ = std::fs::remove_dir_all(&cpp);
        let _ = std::fs::remove_dir_all(&unknown);
    }

    #[tokio::test]
    async fn spawn_missing_server_returns_error() {
        let dir = tmp("missing");
        let spec = LspSpec { language: "rust".into(), command: "__definitely_missing_lsp_server__".into(), args: vec![], available: false };
        assert!(LspClient::spawn(&spec, &dir).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Real smoke test: runs only if rust-analyzer is installed on PATH.
    #[tokio::test]
    async fn rust_analyzer_smoke_when_installed() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/rust-app");
        let Some(spec) = detect_lsp_specs(&root).into_iter().find(|s| s.language == "rust" && s.available) else {
            return;
        };
        // rustup's rust-analyzer proxy exists on PATH even when the component
        // is not installed; skip unless `--version` actually succeeds.
        let runnable = std::process::Command::new(&spec.command).arg("--version").output().map(|o| o.status.success() && !o.stdout.is_empty()).unwrap_or(false);
        if !runnable {
            return;
        }
        let mut client = LspClient::spawn(&spec, &root).await.expect("spawn rust-analyzer");
        client.initialize(&root).await.expect("initialize");
        client.did_open(&root.join("src/lib.rs"), "rust").await.expect("did_open");
        if client.answers_pulls() {
            let reply = client.request("textDocument/diagnostic", json!({"textDocument": {"uri": path_to_uri(&root.join("src/lib.rs"))}})).await;
            assert!(reply.is_ok(), "rust-analyzer should answer: {reply:?}");
        } else {
            let (uri, _items) = client.next_diagnostics(20_000).await.expect("rust-analyzer should publish diagnostics");
            assert!(uri.starts_with("file://"), "publish should carry a file URI: {uri}");
        }
        client.shutdown().await;
    }
}
