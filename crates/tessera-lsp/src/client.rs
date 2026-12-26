use crate::protocol::{encode_message, parse_publish_diagnostics, path_to_uri, read_message, Diagnostic};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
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
    use tessera_runner::{detect_project, find_on_path, ProjectKind};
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

/// Diagnostics-only LSP client over a spawned language server's stdio.
pub struct LspClient {
    child: Child,
    stdin: ChildStdin,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    /// Batches of `(uri, diagnostics)` from `publishDiagnostics`. The URI is
    /// kept even when the list is empty: a publish with `[]` *clears* the
    /// diagnostics for that document and must still wake a waiting caller.
    diagnostics_rx: mpsc::UnboundedReceiver<(String, Vec<Diagnostic>)>,
    next_id: u64,
}

/// Quote one argument for a `cmd /C` command line (only when needed).
#[cfg(windows)]
fn cmd_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':' | '=' | '@' | '+' | ','))
    {
        arg.to_string()
    } else {
        format!("\"{}\"", arg.replace('"', "\\\""))
    }
}

/// Build the tokio command for a language-server spec. On Windows, npm and
/// other global installs are `.cmd`/`.bat` shims which CreateProcess cannot
/// start directly, so they are launched via `cmd /C "<shim>" <args...>`.
pub fn server_command(spec: &LspSpec) -> Command {
    #[cfg(windows)]
    {
        if let Some(path) = tessera_runner::find_on_path(&spec.command) {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            if matches!(ext.as_deref(), Some("cmd") | Some("bat")) {
                let mut line = format!("\"{}\"", path.display());
                for a in &spec.args {
                    line.push(' ');
                    line.push_str(&cmd_quote(a));
                }
                let mut c = Command::new("cmd");
                c.raw_arg("/C");
                c.raw_arg(line);
                return c;
            }
        }
        let mut c = Command::new(&spec.command);
        c.args(&spec.args);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new(&spec.command);
        c.args(&spec.args);
        c
    }
}

impl LspClient {
    pub async fn spawn(spec: &LspSpec, root: &Path) -> std::io::Result<Self> {
        let debug = std::env::var("TESSERA_LSP_DEBUG").map(|v| v == "1").unwrap_or(false);
        let mut cmd = server_command(spec);
        cmd.current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if debug { Stdio::inherit() } else { Stdio::null() })
            .kill_on_drop(true);
        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "LSP stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "LSP stdout unavailable"))?;
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_reader = pending.clone();
        let (diag_tx, diag_rx) = mpsc::unbounded_channel();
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
                        if msg.get("method").and_then(|m| m.as_str())
                            == Some("textDocument/publishDiagnostics")
                        {
                            if let Some(params) = msg.get("params") {
                                let uri = params
                                    .get("uri")
                                    .and_then(|u| u.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let _ = diag_tx.send((uri, parse_publish_diagnostics(params)));
                            }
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
        Ok(Self { child, stdin, pending, diagnostics_rx: diag_rx, next_id: 0 })
    }

    async fn send_raw(&mut self, value: &Value) -> std::io::Result<()> {
        let bytes = encode_message(value);
        self.stdin.write_all(&bytes).await?;
        self.stdin.flush().await
    }

    pub async fn request(&mut self, method: &str, params: Value) -> std::io::Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        self.send_raw(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        match timeout(Duration::from_secs(10), rx).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) => Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "LSP server closed before responding",
            )),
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
        let root_uri = path_to_uri(root);
        let _ = self
            .request(
                "initialize",
                json!({
                    "processId": null,
                    "rootUri": root_uri,
                    "capabilities": {
                        "textDocument": {
                            "publishDiagnostics": {"relatedInformation": false}
                        }
                    },
                    "workspaceFolders": null
                }),
            )
            .await?;
        self.notify("initialized", json!({})).await
    }

    pub async fn did_open(&mut self, path: &Path, language_id: &str) -> std::io::Result<()> {
        let text = std::fs::read_to_string(path)?;
        let uri = path_to_uri(path);
        self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {"uri": uri, "languageId": language_id, "version": 1, "text": text}
            }),
        )
        .await
    }

    pub async fn did_change(
        &mut self,
        path: &Path,
        version: i64,
        text: String,
    ) -> std::io::Result<()> {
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
        match timeout(Duration::from_millis(timeout_ms), self.diagnostics_rx.recv()).await {
            Ok(v) => v,
            Err(_) => None,
        }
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
    tessera_runner::find_on_path(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tessera_lsp_test_{name}_{}", std::process::id()));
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
        let spec = LspSpec {
            language: "rust".into(),
            command: "__definitely_missing_lsp_server__".into(),
            args: vec![],
            available: false,
        };
        assert!(LspClient::spawn(&spec, &dir).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Real smoke test: runs only if rust-analyzer is installed on PATH.
    #[tokio::test]
    async fn rust_analyzer_smoke_when_installed() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/rust-app");
        let Some(spec) = detect_lsp_specs(&root)
            .into_iter()
            .find(|s| s.language == "rust" && s.available)
        else {
            return;
        };
        // rustup's rust-analyzer proxy exists on PATH even when the component
        // is not installed; skip unless `--version` actually succeeds.
        let runnable = std::process::Command::new(&spec.command)
            .arg("--version")
            .output()
            .map(|o| o.status.success() && !o.stdout.is_empty())
            .unwrap_or(false);
        if !runnable {
            return;
        }
        let mut client = LspClient::spawn(&spec, &root).await.expect("spawn rust-analyzer");
        client.initialize(&root).await.expect("initialize");
        client.did_open(&root.join("src/lib.rs"), "rust").await.expect("did_open");
        let diags = client.next_diagnostics(20_000).await;
        assert!(diags.is_some(), "rust-analyzer should publish diagnostics");
        let (uri, _items) = diags.unwrap();
        assert!(uri.starts_with("file://"), "publish should carry a file URI: {uri}");
        client.shutdown().await;
    }
}
