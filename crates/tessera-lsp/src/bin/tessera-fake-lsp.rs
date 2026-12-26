//! Deterministic fake language server used by `tessera-lsp` integration tests
//! and as a test double for the kernel/RPC/CLI diagnostics wiring.
//!
//! Speaks LSP base framing on stdio: answers `initialize` / `shutdown`,
//! ignores `initialized` / `exit` (exits), and publishes diagnostics for
//! `didOpen` / `didChange` documents. A line containing `LSP_ERROR` yields an
//! error diagnostic (code E001); a line containing `LSP_WARN` yields a warning
//! (code W002).
//!
//! Can also be selected manually through `TESSERA_BIN`-style experiments:
//!   tessera-lsp/bin: tessera-fake-lsp (reads stdin, writes stdout)

use serde_json::{json, Value};
use std::io;
use tessera_lsp::protocol::{encode_message, read_message};
use tokio::io::{AsyncWriteExt, BufReader};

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

async fn write_message<W: AsyncWriteExt + Unpin>(out: &mut W, value: &Value) -> io::Result<()> {
    out.write_all(&encode_message(value)).await?;
    out.flush().await
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    // `--version` lets callers probe runnability like a real language server.
    if std::env::args().any(|a| a == "--version") {
        println!("tessera-fake-lsp 0.1.0");
        return Ok(());
    }
    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut stdout = tokio::io::stdout();
    let mut shutdown_seen = false;

    while let Some(msg) = read_message(&mut reader).await? {
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        if let Some(id) = id {
            match method {
                "initialize" => {
                    write_message(
                        &mut stdout,
                        &json!({"jsonrpc": "2.0", "id": id, "result": {"capabilities": {"textDocumentSync": 1}}}),
                    )
                    .await?;
                }
                "shutdown" => {
                    shutdown_seen = true;
                    write_message(&mut stdout, &json!({"jsonrpc": "2.0", "id": id, "result": null})).await?;
                }
                _ => {
                    write_message(&mut stdout, &json!({"jsonrpc": "2.0", "id": id, "result": null})).await?;
                }
            }
            continue;
        }
        match method {
            "exit" => break,
            "textDocument/didOpen" | "textDocument/didChange" => {
                let uri = params
                    .get("textDocument")
                    .and_then(|t| t.get("uri"))
                    .and_then(|u| u.as_str())
                    .unwrap_or("")
                    .to_string();
                let text = if method == "textDocument/didOpen" {
                    params
                        .get("textDocument")
                        .and_then(|t| t.get("text"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string()
                } else {
                    params
                        .get("contentChanges")
                        .and_then(|c| c.as_array())
                        .and_then(|a| a.last())
                        .and_then(|c| c.get("text"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string()
                };
                if uri.is_empty() {
                    continue;
                }
                let diags = diagnostics_for(&text);
                write_message(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": {"uri": uri, "diagnostics": diags}
                    }),
                )
                .await?;
            }
            _ => {}
        }
        let _ = shutdown_seen;
    }
    Ok(())
}
