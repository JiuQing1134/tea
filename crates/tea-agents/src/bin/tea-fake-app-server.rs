//! Fake Codex app-server for Tea hub tests (`tea-fake-app-server`).
//!
//! Speaks newline-delimited JSON-RPC on stdio and implements the subset the hub uses:
//! initialize, thread/start, thread/resume, thread/fork, thread/list, turn/start,
//! turn/steer, turn/interrupt, plus optional approval requests
//! (`TEA_FAKE_CODEX_APPROVAL=1`). Rollout files are written under
//! `$TEA_FAKE_CODEX_DIR/sessions/...` in the same shape as real Codex rollouts, so the
//! hub's real scanner/timeline code parses them. Per-thread `config` override objects
//! passed to `thread/start` / `thread/fork` / `thread/resume` are stored on the thread
//! as `injected_config` in `fake-threads.json` for assertions.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Thread {
    id: String,
    cwd: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    preview: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    path: String,
    /// `config` overrides received on `thread/start`, `thread/fork` or `thread/resume`
    /// (captured for assertions: Tea injects `mcp_servers.*` here per thread).
    #[serde(default)]
    injected_config: Value,
}

struct ActiveTurn {
    turn_id: String,
}

struct PendingApproval {
    thread_id: String,
    turn_id: String,
    prompt: String,
}

struct Proc {
    dir: PathBuf,
    threads: Vec<Thread>,
    active: HashMap<String, ActiveTurn>,
    pending: HashMap<u64, PendingApproval>,
    next_thread: u32,
    next_turn: u32,
    next_req: u64,
    approval_mode: bool,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}
fn now_secs() -> i64 {
    (now_ms() / 1000) as i64
}

fn rollout_path(dir: &Path, id: &str) -> PathBuf {
    dir.join("sessions").join("2026").join("12").join("29").join(format!("rollout-2026-12-29T00-00-00-{id}.jsonl"))
}

fn append(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{}", value);
    }
}

impl Proc {
    fn new(dir: PathBuf) -> Self {
        let mut p = Self {
            dir,
            threads: Vec::new(),
            active: HashMap::new(),
            pending: HashMap::new(),
            next_thread: 1,
            next_turn: 1,
            next_req: 900,
            approval_mode: std::env::var("TEA_FAKE_CODEX_APPROVAL").map(|v| v == "1").unwrap_or(false),
        };
        p.load_threads();
        p
    }

    fn load_threads(&mut self) {
        for name in ["threads.json", "fake-threads.json"] {
            let path = self.dir.join(name);
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let Ok(value) = serde_json::from_slice::<Value>(&bytes) else { continue };
            let arr = value.get("threads").cloned().unwrap_or(value);
            let Ok(list) = serde_json::from_value::<Vec<Thread>>(arr) else { continue };
            for t in list {
                let mut t = t;
                if t.path.is_empty() {
                    t.path = rollout_path(&self.dir, &t.id).to_string_lossy().to_string();
                }
                if t.created_at == 0 {
                    t.created_at = now_secs();
                }
                if t.updated_at == 0 {
                    t.updated_at = t.created_at;
                }
                if let Some(slot) = self.threads.iter_mut().find(|x| x.id == t.id) {
                    *slot = t;
                } else {
                    self.threads.push(t);
                }
            }
        }
        // Ensure referenced rollout files exist for seeded threads.
        for t in &self.threads {
            let path = PathBuf::from(&t.path);
            if !path.is_file() {
                append(
                    &path,
                    &json!({"timestamp":t.created_at,"type":"session_meta","payload":{"id":t.id,"cwd":t.cwd,"timestamp":t.created_at,"source":"vscode","originator":"tea-fake","model":t.model}}),
                );
            }
        }
    }

    fn save_threads(&self) {
        let _ = std::fs::create_dir_all(&self.dir);
        if let Ok(bytes) = serde_json::to_vec_pretty(&self.threads) {
            let _ = std::fs::write(self.dir.join("fake-threads.json"), bytes);
        }
    }

    fn find(&self, id: &str) -> Option<&Thread> {
        self.threads.iter().find(|t| t.id == id)
    }

    fn thread_json(&self, t: &Thread) -> Value {
        let active = self.active.contains_key(&t.id);
        let status = if active { json!({"type":"active","activeFlags":[]}) } else { json!({"type":"idle"}) };
        json!({
            "id": t.id, "name": if t.name.is_empty() { Value::Null } else { json!(t.name) },
            "preview": t.preview, "cwd": t.cwd, "status": status, "source": "appServer",
            "sessionId": t.id, "updatedAt": t.updated_at, "createdAt": t.created_at,
            "path": t.path, "model": t.model, "modelProvider": "fake"
        })
    }

    fn new_thread(&mut self, cwd: &str, source_id: Option<&str>, model: &str, injected_config: Value) -> Thread {
        self.next_thread += 1;
        let n = self.next_thread;
        let id = format!("{:08x}-0000-7000-8000-{:012x}", 0xabc00000u32.wrapping_add(n), n);
        let path = rollout_path(&self.dir, &id);
        let ts = now_secs();
        let mut name = String::new();
        let mut preview = String::new();
        if let Some(src) = source_id.and_then(|s| self.find(s)).cloned() {
            name = src.name.clone();
            preview = src.preview.clone();
            if let Ok(body) = std::fs::read(&src.path) {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(&path, body);
            }
        }
        let t = Thread {
            id,
            cwd: cwd.to_string(),
            name,
            preview,
            model: model.to_string(),
            created_at: ts,
            updated_at: ts,
            path: path.to_string_lossy().to_string(),
            injected_config,
        };
        if !Path::new(&t.path).is_file() {
            append(
                &path,
                &json!({"timestamp":ts,"type":"session_meta","payload":{"id":t.id,"cwd":t.cwd,"timestamp":ts,"source":"appServer","originator":"tea-fake","model":t.model}}),
            );
        }
        self.threads.push(t.clone());
        self.save_threads();
        t
    }

    fn record_user(&self, t: &Thread, turn_id: &str, text: &str) {
        let path = PathBuf::from(&t.path);
        let ts = now_secs();
        append(
            &path,
            &json!({"timestamp":ts,"type":"event_msg","payload":{"type":"item_completed","thread_id":t.id,"turn_id":turn_id,"item":{"type":"UserMessage","id":format!("u-{turn_id}-{}", now_ms()),"content":[{"type":"text","text":text}]}}}),
        );
    }

    fn record_assistant(&self, t: &Thread, turn_id: &str, text: &str) {
        let path = PathBuf::from(&t.path);
        let ts = now_secs();
        append(
            &path,
            &json!({"timestamp":ts,"type":"event_msg","payload":{"type":"item_completed","thread_id":t.id,"turn_id":turn_id,"item":{"type":"AgentMessage","id":format!("a-{turn_id}-{}", now_ms()),"content":[{"type":"text","text":text}],"phase":"final"}}}),
        );
    }

    fn task_started(&self, t: &Thread, turn_id: &str) {
        let path = PathBuf::from(&t.path);
        let ts = now_secs();
        append(&path, &json!({"timestamp":ts,"type":"event_msg","payload":{"type":"task_started","turn_id":turn_id,"started_at":ts}}));
    }

    fn task_complete(&self, t: &Thread, turn_id: &str, aborted: bool) {
        let path = PathBuf::from(&t.path);
        let ts = now_secs();
        if aborted {
            append(&path, &json!({"timestamp":ts,"type":"event_msg","payload":{"type":"turn_aborted","turn_id":turn_id,"reason":"interrupted"}}));
        } else {
            append(&path, &json!({"timestamp":ts,"type":"event_msg","payload":{"type":"task_complete","turn_id":turn_id}}));
        }
    }
}

fn write_json<W: Write>(out: &mut W, value: &Value) {
    let _ = writeln!(out, "{}", value);
    let _ = out.flush();
}

fn respond<W: Write>(out: &mut W, id: &Value, result: Value) {
    write_json(out, &json!({"jsonrpc":"2.0","id":id,"result":result}));
}

fn error<W: Write>(out: &mut W, id: &Value, code: i64, message: &str) {
    write_json(out, &json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}));
}

fn notify<W: Write>(out: &mut W, method: &str, params: Value) {
    write_json(out, &json!({"jsonrpc":"2.0","method":method,"params":params}));
}

fn input_text(params: &Value) -> String {
    params
        .get("input")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|i| i.get("text").and_then(|t| t.as_str())).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default()
}

fn complete_turn<W: Write>(p: &mut Proc, out: &mut W, thread_id: &str, turn_id: &str, reply: &str, status: &str) {
    p.active.remove(thread_id);
    if let Some(t) = p.find(thread_id).cloned() {
        p.record_assistant(&t, turn_id, reply);
        p.task_complete(&t, turn_id, status == "interrupted");
        notify(
            out,
            "item/completed",
            json!({"threadId":thread_id,"turnId":turn_id,"completedAtMs":now_ms(),"item":{"type":"AgentMessage","id":format!("a-{turn_id}"),"content":[{"type":"text","text":reply}],"phase":"final"}}),
        );
        notify(out, "turn/completed", json!({"threadId":thread_id,"turn":{"id":turn_id,"status":status}}));
    }
}

fn start_turn<W: Write>(p: &mut Proc, out: &mut W, thread_id: &str, turn_id: String, prompt: &str) {
    if let Some(t) = p.find(thread_id).cloned() {
        p.task_started(&t, &turn_id);
        p.record_user(&t, &turn_id, prompt);
        notify(out, "turn/started", json!({"threadId":thread_id,"turn":{"id":turn_id,"status":"inProgress"}}));
        if p.approval_mode {
            p.next_req += 1;
            let req_id = p.next_req;
            p.pending.insert(req_id, PendingApproval { thread_id: thread_id.to_string(), turn_id: turn_id.clone(), prompt: prompt.to_string() });
            write_json(
                out,
                &json!({"jsonrpc":"2.0","id":req_id,"method":"item/commandExecution/requestApproval","params":{"threadId":thread_id,"turnId":turn_id,"itemId":"cmd-1","command":"echo hi","cwd":t.cwd,"reason":"fake approval"}}),
            );
        } else {
            complete_turn(p, out, thread_id, &turn_id, &format!("ack: {prompt}"), "completed");
        }
    }
}

fn main() {
    if let Ok(path) = std::env::var("TEA_FAKE_CODEX_ARGV_FILE") {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let record = json!({
            "args": args,
            "codex_home": std::env::var("CODEX_HOME").ok(),
        });
        let _ = std::fs::write(path, serde_json::to_vec(&record).unwrap_or_default());
    }
    let dir = std::env::var("TEA_FAKE_CODEX_DIR").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir().join("tea-fake-codex"));
    let _ = std::fs::create_dir_all(&dir);
    let mut p = Proc::new(dir);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(line) else { continue };
        let method = msg.get("method").and_then(|v| v.as_str()).map(str::to_string);
        let id = msg.get("id").cloned();
        match method.as_deref() {
            Some("initialize") => {
                if let Some(id) = &id {
                    respond(
                        &mut out,
                        id,
                        json!({"userAgent":"tea-fake/0.180.0","codexHome":p.dir.to_string_lossy(),"platformFamily":"windows","platformOs":"windows"}),
                    );
                }
            }
            Some("initialized") => {}
            Some("thread/start") => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let cwd = params.get("cwd").and_then(|v| v.as_str()).unwrap_or(".").to_string();
                let model = params.get("model").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let injected = params.get("config").cloned().unwrap_or(Value::Null);
                let t = p.new_thread(&cwd, None, &model, injected);
                if let Some(id) = &id {
                    let tj = p.thread_json(&t);
                    respond(
                        &mut out,
                        id,
                        json!({"thread": tj, "cwd": t.cwd, "model": t.model, "modelProvider": "fake", "approvalPolicy": "on-request", "approvalsReviewer": "user", "sandbox": {"type":"workspaceWrite"}}),
                    );
                }
            }
            Some("thread/resume") => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let tid = params.get("threadId").and_then(|v| v.as_str()).unwrap_or("");
                let mut config_updated = false;
                if let Some(cfg) = params.get("config").filter(|c| c.is_object()) {
                    if let Some(slot) = p.threads.iter_mut().find(|t| t.id == tid) {
                        slot.injected_config = cfg.clone();
                        config_updated = true;
                    }
                }
                if config_updated {
                    p.save_threads();
                }
                match p.find(tid).cloned() {
                    Some(t) => {
                        if let Some(id) = &id {
                            let tj = p.thread_json(&t);
                            respond(
                                &mut out,
                                id,
                                json!({"thread": tj, "cwd": t.cwd, "model": t.model, "modelProvider": "fake", "approvalPolicy": "on-request", "approvalsReviewer": "user", "sandbox": {"type":"workspaceWrite"}}),
                            );
                        }
                    }
                    None => {
                        if let Some(id) = &id {
                            error(&mut out, id, -32602, &format!("thread not found: {tid}"));
                        }
                    }
                }
            }
            Some("thread/fork") => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let tid = params.get("threadId").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let Some(src) = p.find(&tid).cloned() else {
                    if let Some(id) = &id {
                        error(&mut out, id, -32602, &format!("thread not found: {tid}"));
                    }
                    continue;
                };
                let model = params.get("model").and_then(|v| v.as_str()).map(str::to_string).unwrap_or_else(|| src.model.clone());
                let injected = params.get("config").cloned().unwrap_or(Value::Null);
                let t = p.new_thread(&src.cwd, Some(&tid), &model, injected);
                if let Some(id) = &id {
                    let tj = p.thread_json(&t);
                    respond(
                        &mut out,
                        id,
                        json!({"thread": tj, "cwd": t.cwd, "model": t.model, "modelProvider": "fake", "approvalPolicy": "on-request", "approvalsReviewer": "user", "sandbox": {"type":"workspaceWrite"}}),
                    );
                }
            }
            Some("thread/list") => {
                let data: Vec<Value> = p.threads.iter().map(|t| p.thread_json(t)).collect();
                if let Some(id) = &id {
                    respond(&mut out, id, json!({"data": data, "nextCursor": Value::Null}));
                }
            }
            Some("thread/loaded/list") => {
                let data: Vec<String> = p.threads.iter().map(|t| t.id.clone()).collect();
                if let Some(id) = &id {
                    respond(&mut out, id, json!({"data": data, "nextCursor": Value::Null}));
                }
            }
            Some("turn/start") => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let tid = params.get("threadId").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let text = input_text(&params);
                let Some(_t) = p.find(&tid).cloned() else {
                    if let Some(id) = &id {
                        error(&mut out, id, -32602, &format!("thread not found: {tid}"));
                    }
                    continue;
                };
                if let Some(active) = p.active.get(&tid) {
                    // schema: adding input to an active turn steers it instead of starting a new one.
                    let turn_id = active.turn_id.clone();
                    let t = p.find(&tid).cloned().unwrap();
                    p.record_user(&t, &turn_id, &format!("steer: {text}"));
                    notify(
                        &mut out,
                        "item/agentMessage/delta",
                        json!({"threadId":tid,"turnId":turn_id,"itemId":format!("a-{turn_id}"),"delta":format!(" (steer: {text})")}),
                    );
                    if let Some(id) = &id {
                        respond(&mut out, id, json!({"turn":{"id":turn_id,"status":"inProgress"}}));
                    }
                    continue;
                }
                p.next_turn += 1;
                let turn_id = format!("{:08x}-0000-7000-8000-{:012x}", 0xdef00000u32.wrapping_add(p.next_turn), p.next_turn);
                p.active.insert(tid.clone(), ActiveTurn { turn_id: turn_id.clone() });
                if let Some(id) = &id {
                    respond(&mut out, id, json!({"turn":{"id":turn_id,"status":"inProgress"}}));
                }
                start_turn(&mut p, &mut out, &tid, turn_id, &text);
            }
            Some("turn/steer") => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let tid = params.get("threadId").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let expected = params.get("expectedTurnId").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let text = input_text(&params);
                let active = p.active.get(&tid).map(|a| a.turn_id.clone());
                if active.as_deref() != Some(expected.as_str()) {
                    if let Some(id) = &id {
                        error(&mut out, id, -32600, "expectedTurnId does not match the active turn");
                    }
                    continue;
                }
                if let Some(t) = p.find(&tid).cloned() {
                    p.record_user(&t, &expected, &format!("steer: {text}"));
                }
                if let Some(id) = &id {
                    respond(&mut out, id, json!({"turnId": expected}));
                }
            }
            Some("turn/interrupt") => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let tid = params.get("threadId").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let turn = params.get("turnId").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let active = p.active.get(&tid).map(|a| a.turn_id.clone());
                if active.as_deref() != Some(turn.as_str()) {
                    if let Some(id) = &id {
                        error(&mut out, id, -32600, "no active turn with that id");
                    }
                    continue;
                }
                p.pending.retain(|_, pend| !(pend.thread_id == tid && pend.turn_id == turn));
                if let Some(id) = &id {
                    respond(&mut out, id, json!({}));
                }
                complete_turn(&mut p, &mut out, &tid, &turn, "(interrupted)", "interrupted");
            }
            Some(other) => {
                if let Some(id) = &id {
                    error(&mut out, id, -32601, &format!("method not found: {other}"));
                }
            }
            None => {
                // Response to a server-initiated approval request.
                let Some(id_val) = &id else { continue };
                let req_id = id_val.as_u64().unwrap_or(0);
                if let Some(pend) = p.pending.remove(&req_id) {
                    let decision = msg.pointer("/result/decision").and_then(|v| v.as_str()).unwrap_or("decline").to_string();
                    let reply = format!("ack after {decision}: {}", pend.prompt);
                    complete_turn(&mut p, &mut out, &pend.thread_id, &pend.turn_id, &reply, "completed");
                }
            }
        }
    }
    p.save_threads();
}
