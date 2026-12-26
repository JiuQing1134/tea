//! Deterministic in-process fake DAP adapter (stdio, `Content-Length` framing).
//!
//! Used by unit/integration tests (and usable manually via the
//! `tessera-fake-dap` binary) so the DAP client can be tested without a real
//! debug adapter. Behaviour:
//! - `initialize` → capabilities
//! - `launch` / `attach` → reply + `initialized` event
//! - `setBreakpoints` → verified breakpoints (first requested line becomes the
//!   current line, else 10)
//! - `configurationDone` → `stopped` event (`entry` when `stopOnEntry`, else
//!   `breakpoint`), threadId 1
//! - `threads` → `[{id:1,name:"main"}]`
//! - `stackTrace` → one frame `main` at the current line
//! - `scopes` → `[{name:"Locals",variablesReference:1}]`
//! - `variables` → `[{name:"x",value:"42",type:"int"}]`
//! - `evaluate` → `"43"` for `x+1`, otherwise `"fake:<expr>"`
//! - `next` / `stepIn` / `stepOut` → line + 1 + `stopped{reason:"step"}`
//! - `pause` → `stopped{reason:"pause"}`
//! - `continue` → `output` + `exited{exitCode:0}` + `terminated`
//! - `disconnect` → reply then exit 0

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};

fn read_frame<R: BufRead>(r: &mut R) -> Option<Value> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = r.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        let t = line.trim_end_matches(['\r', '\n']);
        if t.is_empty() {
            if len.is_some() {
                break;
            }
            continue;
        }
        if let Some(v) = t.strip_prefix("Content-Length:").or_else(|| t.strip_prefix("content-length:")) {
            len = v.trim().parse::<usize>().ok();
        }
    }
    let n = len?;
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

fn send(out: &mut impl Write, v: &Value) {
    let body = serde_json::to_vec(v).unwrap_or_default();
    let _ = write!(out, "Content-Length: {}\r\n\r\n", body.len());
    let _ = out.write_all(&body);
    let _ = out.flush();
}

struct Adapter {
    seq: i64,
    program: String,
    current_line: i64,
    stop_on_entry: bool,
    breakpoints: Vec<i64>,
    /// Raw `breakpoints` array from the most recent `setBreakpoints` request
    /// (including optional `condition` fields), exposed via `evaluate` with the
    /// special expression `__tessera_last_set_breakpoints` for tests.
    last_set_breakpoints: Value,
    configuration_done: bool,
    exited: bool,
}

impl Adapter {
    fn next_seq(&mut self) -> i64 {
        self.seq += 1;
        self.seq
    }

    fn respond(&mut self, out: &mut impl Write, req_seq: Option<&Value>, command: &str, body: Value) {
        let seq = self.next_seq();
        send(
            out,
            &json!({
                "seq": seq,
                "type": "response",
                "request_seq": req_seq.cloned().unwrap_or(Value::Null),
                "success": true,
                "command": command,
                "body": body,
            }),
        );
    }

    fn respond_err(&mut self, out: &mut impl Write, req_seq: Option<&Value>, command: &str, message: &str) {
        let seq = self.next_seq();
        send(
            out,
            &json!({
                "seq": seq,
                "type": "response",
                "request_seq": req_seq.cloned().unwrap_or(Value::Null),
                "success": false,
                "command": command,
                "message": message,
            }),
        );
    }

    fn event(&mut self, out: &mut impl Write, event: &str, body: Value) {
        let seq = self.next_seq();
        send(
            out,
            &json!({
                "seq": seq,
                "type": "event",
                "event": event,
                "body": body,
            }),
        );
    }

    /// Handle one request. Returns `false` when the adapter should exit.
    fn handle(&mut self, out: &mut impl Write, msg: &Value) -> bool {
        let Some(command) = msg.get("command").and_then(|c| c.as_str()) else {
            return true;
        };
        let req_seq = msg.get("seq");
        let args = msg.get("arguments").cloned().unwrap_or_else(|| json!({}));
        match command {
            "initialize" => {
                self.respond(
                    out,
                    req_seq,
                    command,
                    json!({
                        "supportsConfigurationDoneRequest": true,
                        "supportsEvaluateForHovers": true,
                        "supportsStepBack": false,
                        "supportsSetVariable": false,
                    }),
                );
            }
            "launch" | "attach" => {
                if let Some(p) = args.get("program").and_then(|p| p.as_str()) {
                    self.program = p.to_string();
                }
                self.stop_on_entry = args.get("stopOnEntry").and_then(|v| v.as_bool()).unwrap_or(false);
                self.respond(out, req_seq, command, json!({}));
                self.event(out, "initialized", json!({}));
            }
            "setBreakpoints" => {
                let path = args
                    .pointer("/source/path")
                    .and_then(|p| p.as_str())
                    .unwrap_or("")
                    .to_string();
                let lines: Vec<i64> = args
                    .get("breakpoints")
                    .and_then(|b| b.as_array())
                    .map(|arr| arr.iter().filter_map(|b| b.get("line").and_then(|l| l.as_i64())).collect())
                    .unwrap_or_default();
                self.last_set_breakpoints = Value::Array(
                    args.get("breakpoints")
                        .and_then(|b| b.as_array())
                        .cloned()
                        .unwrap_or_default(),
                );
                if let Some(first) = lines.first() {
                    self.current_line = *first;
                }
                self.breakpoints = lines.clone();
                let bps: Vec<Value> = lines
                    .iter()
                    .enumerate()
                    .map(|(i, l)| {
                        json!({
                            "id": i + 1,
                            "verified": true,
                            "line": l,
                            "source": {"path": path},
                        })
                    })
                    .collect();
                self.respond(out, req_seq, command, json!({"breakpoints": bps}));
            }
            "setExceptionBreakpoints" => {
                self.respond(out, req_seq, command, json!({"breakpoints": []}));
            }
            "configurationDone" => {
                self.configuration_done = true;
                self.respond(out, req_seq, command, json!({}));
                let reason = if self.stop_on_entry { "entry" } else { "breakpoint" };
                self.event(out, "stopped", json!({"reason": reason, "threadId": 1, "allThreadsStopped": true}));
            }
            "threads" => {
                self.respond(out, req_seq, command, json!({"threads": [{"id": 1, "name": "main"}]}));
            }
            "stackTrace" => {
                let frame = json!({
                    "id": 1,
                    "name": "main",
                    "line": self.current_line,
                    "column": 1,
                    "source": {"path": self.program, "name": self.program.rsplit(['/', '\\']).next().unwrap_or(&self.program)},
                });
                self.respond(out, req_seq, command, json!({"stackFrames": [frame], "totalFrames": 1}));
            }
            "scopes" => {
                self.respond(
                    out,
                    req_seq,
                    command,
                    json!({"scopes": [{"name": "Locals", "variablesReference": 1, "expensive": false}]}),
                );
            }
            "variables" => {
                let reference = args.get("variablesReference").and_then(|r| r.as_i64()).unwrap_or(0);
                if reference == 1 {
                    self.respond(
                        out,
                        req_seq,
                        command,
                        json!({"variables": [{"name": "x", "value": "42", "type": "int", "variablesReference": 0}]}),
                    );
                } else {
                    self.respond(out, req_seq, command, json!({"variables": []}));
                }
            }
            "evaluate" => {
                let expr = args.get("expression").and_then(|e| e.as_str()).unwrap_or("");
                let result = if expr.trim() == "x+1" {
                    "43".to_string()
                } else if expr.trim() == "__tessera_last_set_breakpoints" {
                    serde_json::to_string(&self.last_set_breakpoints).unwrap_or_else(|_| "[]".to_string())
                } else {
                    format!("fake:{expr}")
                };
                self.respond(out, req_seq, command, json!({"result": result, "variablesReference": 0}));
            }
            "next" | "stepIn" | "stepOut" => {
                self.respond(out, req_seq, command, json!({}));
                self.current_line += 1;
                self.event(out, "stopped", json!({"reason": "step", "threadId": 1, "allThreadsStopped": true}));
            }
            "pause" => {
                self.respond(out, req_seq, command, json!({}));
                self.event(out, "stopped", json!({"reason": "pause", "threadId": 1, "allThreadsStopped": true}));
            }
            "continue" => {
                self.respond(out, req_seq, command, json!({"allThreadsContinued": true}));
                self.event(out, "output", json!({"category": "stdout", "output": "continued\n"}));
                self.event(out, "exited", json!({"exitCode": 0}));
                self.event(out, "terminated", json!({}));
                self.exited = true;
            }
            "disconnect" | "terminate" => {
                self.respond(out, req_seq, command, json!({}));
                return false;
            }
            other => {
                self.respond_err(out, req_seq, other, &format!("unsupported request: {other}"));
            }
        }
        let _ = (&self.breakpoints, &self.configuration_done, &self.exited);
        true
    }
}

/// Run the fake adapter on stdin/stdout until disconnect or EOF.
pub fn run_stdio() {
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut adapter = Adapter {
        seq: 0,
        program: String::new(),
        current_line: 10,
        stop_on_entry: false,
        breakpoints: Vec::new(),
        last_set_breakpoints: Value::Array(Vec::new()),
        configuration_done: false,
        exited: false,
    };
    while let Some(msg) = read_frame(&mut reader) {
        if !adapter.handle(&mut out, &msg) {
            break;
        }
    }
}
