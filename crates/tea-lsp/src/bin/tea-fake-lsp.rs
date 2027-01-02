//! Deterministic fake language server used by `tea-lsp` integration tests
//! and as a test double for the kernel/RPC/CLI diagnostics wiring.
//!
//! Speaks LSP base framing on stdio: answers `initialize` / `shutdown`,
//! ignores `initialized` / `exit` (exits), and publishes diagnostics for
//! `didOpen` / `didChange` documents. A line containing `LSP_ERROR` yields an
//! error diagnostic (code E001); a line containing `LSP_WARN` yields a warning
//! (code W002).
//!
//! Options:
//! - `--versioned-diagnostics`: put the document version on each publish.
//! - `--pull`: answer `textDocument/diagnostic` instead of publishing.
//! - `--loading-ms N`: start like rust-analyzer, which reports its status and
//!   finds nothing until the project is loaded after N ms.
//! - `--exit-on-open`: exit as soon as a document is opened.
//! - `--record FILE`: write the `initialize` options and the names of the
//!   environment variables to FILE.
//!
//! Can also be selected manually through `TEA_BIN`-style experiments:
//!   tea-lsp/bin: tea-fake-lsp (reads stdin, writes stdout)

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tea_lsp::protocol::{encode_message, read_message};
use tokio::io::{AsyncWriteExt, BufReader, Stdout};
use tokio::sync::Mutex;

fn diagnostics_for(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u64;
        if let Some(byte_pos) = line.find("LSP_ERROR") {
            let col = line[..byte_pos].chars().count() as u64;
            out.push(json!({
                "range": {
                    "start": {"line": line_no, "character": col},
                    "end": {"line": line_no, "character": col + 9}
                },
                "severity": 1,
                "code": "E001",
                "source": "fake-lsp",
                "message": "fake error: unexpected token `LSP_ERROR`"
            }));
        }
        if let Some(byte_pos) = line.find("LSP_WARN") {
            let col = line[..byte_pos].chars().count() as u64;
            out.push(json!({
                "range": {
                    "start": {"line": line_no, "character": col},
                    "end": {"line": line_no, "character": col + 8}
                },
                "severity": 2,
                "code": "W002",
                "source": "fake-lsp",
                "message": "fake warning: unused value `LSP_WARN`"
            }));
        }
    }
    out
}

async fn write_message(out: &Mutex<Stdout>, value: &Value) -> io::Result<()> {
    let mut out = out.lock().await;
    out.write_all(&encode_message(value)).await?;
    out.flush().await
}

fn status(quiescent: bool) -> Value {
    json!({"jsonrpc": "2.0", "method": "experimental/serverStatus", "params": {"health": "ok", "quiescent": quiescent, "message": null}})
}

fn publish(uri: &str, version: Option<&Value>, diagnostics: Vec<Value>) -> Value {
    let mut params = json!({"uri": uri, "diagnostics": diagnostics});
    if let Some(version) = version {
        params["version"] = version.clone();
    }
    json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": params})
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    // `--version` lets callers probe runnability like a real language server.
    if std::env::args().any(|a| a == "--version") {
        println!("tea-fake-lsp 0.1.0");
        return Ok(());
    }
    let args: Vec<String> = std::env::args().collect();
    let flag = |name: &str| args.iter().any(|a| a == name);
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|at| args.get(at + 1)).cloned();
    let versioned = flag("--versioned-diagnostics");
    let pull = flag("--pull");
    let loading = value("--loading-ms").and_then(|v| v.parse().ok()).map(Duration::from_millis);
    let mut loaded_at = Instant::now();

    let mut reader = BufReader::new(tokio::io::stdin());
    let stdout = Arc::new(Mutex::new(tokio::io::stdout()));
    let mut texts: HashMap<String, String> = HashMap::new();

    while let Some(msg) = read_message(&mut reader).await? {
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let uri = params.pointer("/textDocument/uri").and_then(|u| u.as_str()).unwrap_or("").to_string();
        let ready = Instant::now() >= loaded_at;
        let found = |text: Option<&String>| if ready { text.map(|t| diagnostics_for(t)).unwrap_or_default() } else { Vec::new() };
        if let Some(id) = msg.get("id").cloned() {
            let result = match method {
                "initialize" => {
                    if let Some(file) = value("--record") {
                        let names: Vec<String> = std::env::vars_os().map(|(name, _)| name.to_string_lossy().into_owned()).collect();
                        std::fs::write(file, json!({"options": params.get("initializationOptions"), "env": names}).to_string())?;
                    }
                    let mut result = json!({"capabilities": {"textDocumentSync": 1}});
                    if pull {
                        result["capabilities"]["diagnosticProvider"] = json!({"interFileDependencies": true, "workspaceDiagnostics": false});
                    }
                    if loading.is_some() {
                        result["serverInfo"] = json!({"name": "rust-analyzer"});
                    }
                    result
                }
                "textDocument/diagnostic" => json!({"kind": "full", "items": found(texts.get(&uri))}),
                _ => Value::Null,
            };
            write_message(&stdout, &json!({"jsonrpc": "2.0", "id": id, "result": result})).await?;
            continue;
        }
        match method {
            "exit" => break,
            "initialized" => {
                if let Some(wait) = loading {
                    loaded_at = Instant::now() + wait;
                    write_message(&stdout, &status(false)).await?;
                    let stdout = stdout.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(wait).await;
                        write_message(&stdout, &status(true)).await
                    });
                }
            }
            "textDocument/didOpen" | "textDocument/didChange" => {
                if flag("--exit-on-open") {
                    break;
                }
                let text = params.pointer("/textDocument/text").or_else(|| params.pointer("/contentChanges/0/text")).and_then(|t| t.as_str()).unwrap_or("");
                if uri.is_empty() {
                    continue;
                }
                texts.insert(uri.clone(), text.to_string());
                if !pull {
                    let version = params.pointer("/textDocument/version").filter(|_| versioned);
                    write_message(&stdout, &publish(&uri, version, found(texts.get(&uri)))).await?;
                    if !ready {
                        // The real result follows once the project is loaded.
                        let (stdout, late) = (stdout.clone(), publish(&uri, version, diagnostics_for(text)));
                        tokio::spawn(async move {
                            tokio::time::sleep_until((loaded_at + Duration::from_millis(50)).into()).await;
                            write_message(&stdout, &late).await
                        });
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}
