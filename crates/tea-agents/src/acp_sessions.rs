//! Managed ACP sessions: one worker thread per ACP agent process.
//!
//! The ACP client is synchronous (`session/prompt` blocks until the turn finishes), so
//! each session owns a thread: prompts are queued over a channel, streamed updates are
//! merged into a shared timeline, and permission requests block the turn until Tea's
//! hub/UI answers them (Approve/Deny cards). This is what lets the fleet drive any
//! ACP-speaking CLI in the catalog (Gemini CLI, OpenCode, Goose, Cline, Cursor, Copilot,
//! Kimi, Droid, Qwen Code, CodeBuddy, Grok, …).

use crate::acp::{AcpClient, AcpLaunch, AcpUpdate};
use crate::catalog::{find_agent, AgentCatalogEntry};
use crate::cli::find_on_path;
use crate::types::{AgentEvent, AgentEventKind, AgentStatus, PendingApproval};
use crate::util::{now_secs, title_from_text, truncate_chars};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const APPROVAL_WAIT: Duration = Duration::from_secs(30 * 60);
const HANDSHAKE_WAIT: Duration = Duration::from_secs(45);

pub enum AcpCmd {
    Prompt(String),
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct AcpPending {
    pub id: String,
    pub title: String,
    pub detail: String,
}

pub struct AcpSessionState {
    pub session_id: String,
    pub agent_id: String,
    pub agent_name: String,
    pub title: String,
    pub cwd: String,
    pub status: AgentStatus,
    pub events: Vec<AgentEvent>,
    pub pending: Vec<AcpPending>,
    pub decisions: HashMap<String, Sender<String>>,
    pub error: Option<String>,
    pub started_at: i64,
    pub updated_at: i64,
    pub active: bool,
    pub turn_open: bool,
    event_seq: u64,
    pending_seq: u64,
    tool_idx: HashMap<String, usize>,
}

impl AcpSessionState {
    fn new(agent_id: &str, agent_name: &str, cwd: &str) -> Self {
        let now = now_secs();
        Self {
            session_id: String::new(),
            agent_id: agent_id.to_string(),
            agent_name: agent_name.to_string(),
            title: agent_name.to_string(),
            cwd: cwd.to_string(),
            status: AgentStatus::Idle,
            events: Vec::new(),
            pending: Vec::new(),
            decisions: HashMap::new(),
            error: None,
            started_at: now,
            updated_at: now,
            active: true,
            turn_open: false,
            event_seq: 0,
            pending_seq: 0,
            tool_idx: HashMap::new(),
        }
    }
    fn next_event_id(&mut self) -> String {
        self.event_seq += 1;
        format!("acp-{}", self.event_seq)
    }
    pub fn pending_approvals(&self, key: &str) -> Vec<PendingApproval> {
        self.pending
            .iter()
            .map(|p| PendingApproval {
                key: key.to_string(),
                request_id: p.id.clone(),
                method: "session/request_permission".into(),
                title: p.title.clone(),
                detail: p.detail.clone(),
            })
            .collect()
    }
}

pub struct AcpSessionHandle {
    pub key: String,
    pub agent_id: String,
    pub session_id: String,
    pub state: Arc<Mutex<AcpSessionState>>,
    tx: Sender<AcpCmd>,
}

impl AcpSessionHandle {
    pub fn prompt(&self, text: &str) -> Result<(), String> {
        self.tx.send(AcpCmd::Prompt(text.to_string())).map_err(|_| "ACP session worker has stopped".to_string())
    }

    pub fn answer(&self, request_id: &str, decision: &str) -> Result<(), String> {
        let sender = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.pending.retain(|p| p.id != request_id);
            st.decisions.remove(request_id)
        };
        let Some(tx) = sender else {
            return Err("approval request not found (it may have been resolved already)".into());
        };
        tx.send(decision.to_string()).map_err(|_| "the ACP agent is no longer waiting for this approval".to_string())
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(AcpCmd::Shutdown);
    }
}

impl Drop for AcpSessionHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(AcpCmd::Shutdown);
    }
}

/// Build the launch specification for a catalog agent (binary + static ACP args + env).
/// `TEA_ACP_BIN_<AGENT_ID>` overrides binary discovery (useful for custom installs and
/// hermetic tests).
pub fn acp_launch(entry: &AgentCatalogEntry, cwd: &Path) -> Result<AcpLaunch, String> {
    if !entry.supports_acp || entry.acp_args.is_empty() {
        return Err(format!("{} does not advertise ACP support (no launch args in the catalog).", entry.name));
    }
    let override_var = format!("TEA_ACP_BIN_{}", entry.id.to_uppercase().replace('-', "_"));
    let command: PathBuf = std::env::var(&override_var)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| entry.binaries.iter().find_map(|b| find_on_path(b)))
        .ok_or_else(|| format!("{} CLI was not found on PATH. Install it or set {override_var} to the executable path.", entry.name))?;
    let mut env: Vec<(String, String)> = Vec::new();
    match entry.id {
        "opencode" | "opencode2" => {
            env.push(("OPENCODE_CLIENT".into(), "acp".into()));
            env.push(("OPENCODE_ENABLE_QUESTION_TOOL".into(), "false".into()));
        }
        "omp" => env.push(("PI_NO_PTY".into(), "1".into())),
        _ => {}
    }
    Ok(AcpLaunch { command, args: entry.acp_args.iter().map(|s| s.to_string()).collect(), cwd: cwd.to_path_buf(), env })
}

/// Spawn an ACP agent, perform the handshake + `session/new`, and optionally send the
/// first prompt. Blocks until the handshake finishes (or fails).
pub fn spawn_acp_session(agent_id: &str, cwd: &Path, initial_prompt: Option<String>) -> Result<AcpSessionHandle, String> {
    spawn_acp_session_with_servers(agent_id, cwd, initial_prompt, Vec::new())
}

/// Like [`spawn_acp_session`], but passes session-scoped `mcp_servers` (ACP
/// `McpServer` JSON entries: Tea MCP servers + the ephemeral `tea_harness` bridge)
/// in `session/new`. The ACP agent owns those stdio children for the session.
pub fn spawn_acp_session_with_servers(agent_id: &str, cwd: &Path, initial_prompt: Option<String>, mcp_servers: Vec<Value>) -> Result<AcpSessionHandle, String> {
    let entry = find_agent(agent_id).ok_or_else(|| format!("unknown agent `{agent_id}` (not in the catalog)"))?;
    if !entry.supports_acp {
        return Err(format!("{} is in the catalog but has no ACP launch mode.", entry.name));
    }
    if !cwd.is_dir() {
        return Err(format!("workspace is not a directory: {}", cwd.display()));
    }
    let launch = acp_launch(entry, cwd)?;
    let cwd_str = cwd.to_string_lossy().to_string();
    let state = Arc::new(Mutex::new(AcpSessionState::new(entry.id, entry.name, &cwd_str)));
    let (tx, rx) = mpsc::channel::<AcpCmd>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<String, String>>();
    {
        let state = state.clone();
        let agent_id = agent_id.to_string();
        std::thread::spawn(move || run_session(launch, agent_id, state, rx, ready_tx, initial_prompt, mcp_servers));
    }
    match ready_rx.recv_timeout(HANDSHAKE_WAIT) {
        Ok(Ok(session_id)) => {
            let key = format!("acp:{agent_id}:{session_id}");
            Ok(AcpSessionHandle { key, agent_id: agent_id.to_string(), session_id, state, tx })
        }
        Ok(Err(e)) => Err(e),
        Err(_) => Err(format!("{} did not complete the ACP handshake within {}s.", entry.name, HANDSHAKE_WAIT.as_secs())),
    }
}

fn fail_startup(state: &Arc<Mutex<AcpSessionState>>, ready: &mut Option<Sender<Result<String, String>>>, msg: String) -> String {
    {
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.status = AgentStatus::Failed;
        st.active = false;
        st.error = Some(msg.clone());
        st.updated_at = now_secs();
    }
    if let Some(tx) = ready.take() {
        let _ = tx.send(Err(msg.clone()));
    }
    msg
}

fn run_session(
    launch: AcpLaunch,
    agent_id: String,
    state: Arc<Mutex<AcpSessionState>>,
    rx: mpsc::Receiver<AcpCmd>,
    ready_tx: Sender<Result<String, String>>,
    initial_prompt: Option<String>,
    mcp_servers: Vec<Value>,
) {
    let mut ready = Some(ready_tx);
    let mut client = match AcpClient::spawn(&launch) {
        Ok(c) => c,
        Err(e) => {
            fail_startup(&state, &mut ready, e);
            return;
        }
    };
    if let Err(e) = client.initialize() {
        let msg = fail_startup(&state, &mut ready, e);
        let _ = msg;
        client.shutdown();
        return;
    }
    let session_id = match client.new_session_with_servers(&launch.cwd, &mcp_servers) {
        Ok(s) => s,
        Err(e) => {
            let _ = fail_startup(&state, &mut ready, e);
            client.shutdown();
            return;
        }
    };
    {
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.session_id = session_id.clone();
        st.status = AgentStatus::Idle;
        st.updated_at = now_secs();
    }
    if let Some(tx) = ready.take() {
        let _ = tx.send(Ok(session_id.clone()));
    }
    if let Some(prompt) = initial_prompt {
        run_prompt(&mut client, &session_id, &prompt, &state);
    }
    while let Ok(cmd) = rx.recv() {
        match cmd {
            AcpCmd::Prompt(text) => run_prompt(&mut client, &session_id, &text, &state),
            AcpCmd::Shutdown => break,
        }
    }
    client.shutdown();
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    st.active = false;
    st.turn_open = false;
    if matches!(st.status, AgentStatus::Working | AgentStatus::WaitingApproval | AgentStatus::WaitingInput) {
        st.status = AgentStatus::Stopped;
    }
    st.updated_at = now_secs();
    let _ = agent_id;
}

fn run_prompt(client: &mut AcpClient, session_id: &str, text: &str, state: &Arc<Mutex<AcpSessionState>>) {
    let now = now_secs();
    {
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.status = AgentStatus::Working;
        st.turn_open = true;
        st.error = None;
        st.updated_at = now;
        st.tool_idx.clear();
        if st.title == st.agent_name || st.title.is_empty() {
            let t = title_from_text(text, 80);
            if !t.is_empty() {
                st.title = t;
            }
        }
        let id = st.next_event_id();
        st.events.push(AgentEvent::new(id, AgentEventKind::User, text).with_ts(Some(now)));
    }
    let st_updates = state.clone();
    let mut on_update = |u: AcpUpdate| apply_update(&st_updates, u);
    let st_perm = state.clone();
    let mut approve = |params: &Value| handle_permission(&st_perm, params);
    let result = client.prompt(session_id, text, &mut on_update, &mut approve);
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    st.turn_open = false;
    st.updated_at = now_secs();
    match result {
        Ok(stop) => {
            st.status = AgentStatus::Idle;
            let label = match stop {
                crate::acp::AcpStop::EndTurn => "Turn finished".to_string(),
                crate::acp::AcpStop::Cancelled => "Turn cancelled".to_string(),
                crate::acp::AcpStop::MaxTokens => "Turn stopped: max tokens".to_string(),
                crate::acp::AcpStop::MaxTurnRequests => "Turn stopped: max turn requests".to_string(),
                crate::acp::AcpStop::Refusal => "Turn ended: agent refused".to_string(),
                crate::acp::AcpStop::Other(s) => format!("Turn finished ({s})"),
            };
            let id = st.next_event_id();
            st.events.push(AgentEvent::new(id, AgentEventKind::Notice, label).with_ts(Some(now_secs())));
        }
        Err(e) => {
            st.status = AgentStatus::Failed;
            st.error = Some(e.clone());
            let id = st.next_event_id();
            st.events.push(AgentEvent::new(id, AgentEventKind::Error, e).with_ts(Some(now_secs())).error());
        }
    }
}

fn append_text(st: &mut AcpSessionState, kind: AgentEventKind, text: String) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = st.events.last_mut() {
        if last.kind == kind {
            last.text.push_str(&text);
            st.updated_at = now_secs();
            return;
        }
    }
    let id = st.next_event_id();
    st.events.push(AgentEvent::new(id, kind, text).with_ts(Some(now_secs())));
    st.updated_at = now_secs();
}

fn apply_update(state: &Arc<Mutex<AcpSessionState>>, update: AcpUpdate) {
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    match update {
        AcpUpdate::AgentThought(t) => append_text(&mut st, AgentEventKind::Reasoning, t),
        AcpUpdate::AgentMessage(t) => append_text(&mut st, AgentEventKind::Assistant, t),
        AcpUpdate::ToolCall { id, title, kind, status, detail } => {
            let idx = st.events.len();
            let mut ev = AgentEvent::new(st.next_event_id(), AgentEventKind::ToolCall, detail.clone().unwrap_or_default())
                .with_title(title.clone())
                .with_ts(Some(now_secs()));
            if let Some(k) = kind.as_deref().filter(|k| !k.is_empty()) {
                ev.title = Some(format!("{title} · {k}"));
            }
            if let Some(s) = status.as_deref().filter(|s| !s.is_empty()) {
                let base = ev.title.clone().unwrap_or_else(|| title.clone());
                ev.title = Some(format!("{base} · {s}"));
                ev.is_error = s == "failed";
            }
            if let Some(d) = detail {
                ev.detail = Some(d);
            }
            st.events.push(ev);
            st.tool_idx.insert(id, idx);
            st.updated_at = now_secs();
        }
        AcpUpdate::ToolCallUpdate { id, status, detail } => {
            if let Some(&idx) = st.tool_idx.get(&id) {
                if let Some(ev) = st.events.get_mut(idx) {
                    if let Some(s) = status.as_deref().filter(|s| !s.is_empty()) {
                        let base = ev.title.clone().unwrap_or_else(|| "Tool".into());
                        let base = base.split(" · ").next().unwrap_or("Tool").to_string();
                        ev.title = Some(format!("{base} · {s}"));
                        ev.is_error = s == "failed";
                    }
                    if let Some(d) = detail.filter(|d| !d.trim().is_empty()) {
                        match ev.detail.as_mut() {
                            Some(existing) if !existing.is_empty() => {
                                if !existing.contains(&d) {
                                    existing.push('\n');
                                    existing.push_str(&d);
                                }
                            }
                            _ => ev.detail = Some(d),
                        }
                    }
                }
            } else {
                let id_new = st.next_event_id();
                let mut ev = AgentEvent::new(id_new, AgentEventKind::ToolResult, detail.unwrap_or_default()).with_ts(Some(now_secs()));
                if let Some(s) = status {
                    ev.title = Some(format!("Tool · {s}"));
                    ev.is_error = s == "failed";
                }
                st.events.push(ev);
            }
            st.updated_at = now_secs();
        }
        AcpUpdate::Plan(text) => {
            let id = st.next_event_id();
            st.events.push(AgentEvent::new(id, AgentEventKind::Notice, truncate_chars(&text, 2000)).with_title("Plan").with_ts(Some(now_secs())));
            st.updated_at = now_secs();
        }
        AcpUpdate::Other(_) => {}
    }
}

fn choose_option(options: &[(String, String)], decision: &str) -> String {
    let d = decision.trim().to_ascii_lowercase();
    if matches!(d.as_str(), "cancel" | "abort" | "cancelled") {
        return "cancel".into();
    }
    let allow = matches!(d.as_str(), "accept" | "approve" | "allow" | "yes" | "acceptforsession" | "allow_session");
    let candidates: Vec<&(String, String)> = if allow {
        options.iter().filter(|(_, k)| k.contains("allow")).collect()
    } else {
        options.iter().filter(|(_, k)| k.contains("reject") || k.contains("deny")).collect()
    };
    let pick: Option<&(String, String)> = candidates.iter().find(|(_, k)| k.contains("once")).copied().or_else(|| candidates.first().copied()).or_else(|| {
        if allow {
            options.first()
        } else {
            options.last()
        }
    });
    pick.map(|(id, _)| id.clone()).unwrap_or_else(|| if allow { "accept_once".into() } else { "deny_once".into() })
}

fn handle_permission(state: &Arc<Mutex<AcpSessionState>>, params: &Value) -> String {
    let tool = params.get("toolCall").cloned().unwrap_or(Value::Null);
    let title = tool.get("title").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).unwrap_or("Tool permission").to_string();
    let raw = tool.get("rawInput").map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).unwrap_or_default();
    let options: Vec<(String, String)> = params
        .get("options")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|o| {
                    let id = o.get("optionId").and_then(|v| v.as_str())?.to_string();
                    let kind = o.get("kind").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    Some((id, kind))
                })
                .collect()
        })
        .unwrap_or_default();
    let opts_text = options.iter().map(|(id, kind)| if kind.is_empty() { id.clone() } else { format!("{id} ({kind})") }).collect::<Vec<_>>().join(", ");
    let detail = if raw.trim().is_empty() { format!("Options: {opts_text}") } else { format!("{}\nOptions: {opts_text}", truncate_chars(raw.trim(), 700)) };
    let (tx, rx) = mpsc::channel::<String>();
    let approval_id = {
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending_seq += 1;
        let id = format!("acp-perm-{}", st.pending_seq);
        st.pending.push(AcpPending { id: id.clone(), title: title.clone(), detail });
        st.decisions.insert(id.clone(), tx);
        st.status = AgentStatus::WaitingApproval;
        st.updated_at = now_secs();
        id
    };
    let decision = rx.recv_timeout(APPROVAL_WAIT).unwrap_or_else(|_| "cancel".to_string());
    {
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending.retain(|p| p.id != approval_id);
        st.decisions.remove(&approval_id);
        if st.status == AgentStatus::WaitingApproval {
            st.status = AgentStatus::Working;
        }
        st.updated_at = now_secs();
    }
    choose_option(&options, &decision)
}
