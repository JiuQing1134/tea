//! The multi-agent hub: merges discovery from every adapter, routes control commands,
//! queues follow-ups for busy background sessions and runs optional auto-guidance
//! directives ("keep this agent working until it reports [TEA_DONE]").

use crate::acp_sessions::{spawn_acp_session, AcpSessionHandle};
use crate::claude::{ClaudeAdapter, ClaudeLiveAgent, ClaudeTranscript, SpawnResult};
use crate::codex::{self, CodexRuntime, CodexThreadInfo, RuntimeThread};
use crate::paths::AgentPaths;
use crate::tea;
use crate::types::*;
use crate::util::{collapse_ws, now_secs, read_json, truncate_chars};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const TURN_DONE_MARKER: &str = "[TEA_DONE]";
const MAX_TIMELINE_EVENTS: usize = 400;
const SCAN_INTERVAL: Duration = Duration::from_secs(3);
const CLAUDE_RETRY_INTERVAL: Duration = Duration::from_secs(8);
const CODEX_OP_TIMEOUT: Duration = Duration::from_secs(30);
const NUDGE_COOLDOWN: Duration = Duration::from_millis(2500);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedState {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    directives: BTreeMap<String, Directive>,
    /// `claude:<session-id>` → Claude background short id.
    #[serde(default)]
    claude_bg: BTreeMap<String, String>,
    /// Codex thread ids Tea has started / forked / adopted.
    #[serde(default)]
    codex_owned: Vec<String>,
}

struct PendingRaw {
    approval: PendingApproval,
    raw_id: Value,
}

pub struct Hub {
    paths: AgentPaths,
    claude: ClaudeAdapter,
    codex: Option<CodexRuntime>,
    /// Codex threads currently loaded into our app-server (active or idle).
    runtime_threads: HashMap<String, RuntimeThread>,
    /// Persisted Codex threads owned by Tea (may need `thread/resume` after restart).
    managed_codex: HashSet<String>,
    /// Claude background sessions managed/tracked by Tea: key → short id.
    managed_bg: BTreeMap<String, String>,
    /// Managed ACP sessions (one worker thread each), keyed `acp:<agent-id>:<session-id>`.
    acp: HashMap<String, AcpSessionHandle>,
    pending_raw: HashMap<(String, String), PendingRaw>,
    directives: BTreeMap<String, Directive>,
    outbox: HashMap<String, VecDeque<String>>,
    queue_retry: HashMap<String, Instant>,
    last_nudge_at: HashMap<String, Instant>,
    agents: Vec<AgentSummary>,
    snapshot: HubSnapshot,
    claude_live: Vec<ClaudeLiveAgent>,
    claude_transcripts: HashMap<String, ClaudeTranscript>,
    codex_rollouts: HashMap<String, CodexThreadInfo>,
    /// Extra Codex home used when the real home failed cloud-config (isolated config copy).
    codex_extra_home: Option<PathBuf>,
    /// Force the isolated Codex home after a cloud-config failure on the real home.
    codex_force_isolated: bool,
    tea_sessions: Vec<AgentSummary>,
    timeline_cache: HashMap<String, (u64, i64, AgentTimeline)>,
    events: Vec<HubEvent>,
    last_full_scan: Option<Instant>,
    force_scan: bool,
    claude_error_until: Option<Instant>,
    claude_warning: Option<String>,
    codex_warning: Option<String>,
}

impl Hub {
    pub fn new(paths: AgentPaths) -> Self {
        let claude = ClaudeAdapter::new(paths.clone());
        let state: PersistedState = read_json(&paths.state_path).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        let mut directives = state.directives;
        let isolated_ready = paths.tea_home.join("codex-home").join("config.toml").is_file();
        for d in directives.values_mut() {
            // After a restart an active directive with prior nudges should re-check the
            // agent as soon as it is idle again.
            d.last_busy = d.active && d.nudges > 0;
        }
        let h = Self {
            paths,
            claude,
            codex: None,
            runtime_threads: HashMap::new(),
            managed_codex: state.codex_owned.into_iter().collect(),
            managed_bg: state.claude_bg,
            acp: HashMap::new(),
            pending_raw: HashMap::new(),
            directives,
            outbox: HashMap::new(),
            queue_retry: HashMap::new(),
            last_nudge_at: HashMap::new(),
            agents: Vec::new(),
            snapshot: HubSnapshot::default(),
            claude_live: Vec::new(),
            claude_transcripts: HashMap::new(),
            codex_rollouts: HashMap::new(),
            codex_extra_home: None,
            codex_force_isolated: isolated_ready,
            tea_sessions: Vec::new(),
            timeline_cache: HashMap::new(),
            events: Vec::new(),
            last_full_scan: None,
            force_scan: true,
            claude_error_until: None,
            claude_warning: None,
            codex_warning: None,
        };
        h.save_state();
        h
    }

    pub fn paths(&self) -> &AgentPaths {
        &self.paths
    }
    pub fn agents(&self) -> &[AgentSummary] {
        &self.agents
    }
    pub fn snapshot(&self) -> HubSnapshot {
        self.snapshot.clone()
    }
    pub fn take_events(&mut self) -> Vec<HubEvent> {
        std::mem::take(&mut self.events)
    }
    fn emit(&mut self, ev: HubEvent) {
        self.events.push(ev);
    }

    fn save_state(&self) {
        let state = PersistedState {
            version: 1,
            directives: self.directives.clone(),
            claude_bg: self.managed_bg.clone(),
            codex_owned: self.managed_codex.iter().cloned().collect(),
        };
        if let Ok(mut bytes) = serde_json::to_vec_pretty(&state) {
            bytes.push(b'\n');
            let _ = tea_config::write_private_atomic(&self.paths.state_path, &bytes);
        }
    }

    // ------------------------------------------------------------------ discovery

    fn refresh_claude_live(&mut self, now: Instant) {
        if let Some(until) = self.claude_error_until {
            if now < until {
                return;
            }
        }
        match self.claude.list_live() {
            Ok(list) => {
                self.claude_live = list;
                self.claude_warning = None;
                self.claude_error_until = None;
            }
            Err(e) => {
                self.claude_warning = Some(format!("Claude Code: {e}"));
                self.claude_error_until = Some(now + CLAUDE_RETRY_INTERVAL);
            }
        }
    }

    fn codex_scan_homes(&self) -> Vec<PathBuf> {
        let mut homes = vec![self.paths.codex_home.clone()];
        let isolated = self.paths.tea_home.join("codex-home");
        if isolated.is_dir() && !homes.contains(&isolated) {
            homes.push(isolated);
        }
        if let Some(extra) = &self.codex_extra_home {
            if !homes.contains(extra) {
                homes.push(extra.clone());
            }
        }
        homes
    }

    fn scan_all_codex_rollouts(&self) -> Vec<CodexThreadInfo> {
        let mut out: Vec<CodexThreadInfo> = Vec::new();
        for home in self.codex_scan_homes() {
            let mut p = self.paths.clone();
            p.codex_home = home;
            for info in codex::scan_rollouts(&p) {
                if !out.iter().any(|x| x.id == info.id) {
                    out.push(info);
                }
            }
        }
        out
    }

    fn find_codex_rollout(&self, id: &str) -> Option<PathBuf> {
        for home in self.codex_scan_homes() {
            let mut p = self.paths.clone();
            p.codex_home = home;
            if let Some(path) = codex::find_rollout_path(&p, id) {
                return Some(path);
            }
        }
        None
    }

    fn run_discovery(&mut self, now: Instant) {
        self.refresh_claude_live(now);
        let due = self.force_scan || self.last_full_scan.map(|t| now.saturating_duration_since(t) >= SCAN_INTERVAL).unwrap_or(true);
        if !due {
            return;
        }
        self.claude_transcripts = self.claude.scan_transcripts().into_iter().map(|t| (t.session_id.clone(), t)).collect();
        self.codex_rollouts = self.scan_all_codex_rollouts().into_iter().map(|i| (i.id.clone(), i)).collect();
        self.tea_sessions = tea::scan_tea_sessions(&self.paths, now_secs());
        self.last_full_scan = Some(now);
        self.force_scan = false;
    }

    fn all_approvals(&self) -> Vec<PendingApproval> {
        let mut approvals: Vec<PendingApproval> = self.pending_raw.values().map(|p| p.approval.clone()).collect();
        for (key, handle) in &self.acp {
            let st = handle.state.lock().unwrap_or_else(|e| e.into_inner());
            approvals.extend(st.pending_approvals(key));
        }
        approvals.sort_by(|a, b| a.key.cmp(&b.key).then_with(|| a.request_id.cmp(&b.request_id)));
        approvals
    }

    fn rebuild_snapshot(&mut self) {
        let approvals = self.all_approvals();
        self.snapshot = HubSnapshot {
            agents: self.agents.clone(),
            approvals,
            directives: self.directives.iter().map(|(k, d)| (k.clone(), d.clone())).collect(),
            warnings: [self.claude_warning.clone(), self.codex_warning.clone()].into_iter().flatten().collect(),
        };
    }

    fn build_agents(&mut self, now: i64) {
        let mut map: BTreeMap<String, AgentSummary> = BTreeMap::new();
        self.merge_claude(&mut map);
        self.merge_codex(&mut map, now);
        self.merge_acp(&mut map);
        for s in self.tea_sessions.clone() {
            map.insert(s.key.clone(), s);
        }
        let mut counts: HashMap<String, u32> = HashMap::new();
        for p in self.all_approvals() {
            *counts.entry(p.key).or_insert(0) += 1;
        }
        for s in map.values_mut() {
            let c = counts.get(&s.key).copied().unwrap_or(0);
            s.pending_approvals = c;
            if c > 0 {
                s.status = AgentStatus::WaitingApproval;
            }
        }
        let mut agents: Vec<AgentSummary> = map.into_values().collect();
        agents.sort_by(|a, b| {
            a.status
                .priority()
                .cmp(&b.status.priority())
                .then_with(|| b.updated_at.unwrap_or(0).cmp(&a.updated_at.unwrap_or(0)))
                .then_with(|| a.key.cmp(&b.key))
        });
        self.agents = agents;
        self.rebuild_snapshot();
    }

    fn merge_claude(&self, map: &mut BTreeMap<String, AgentSummary>) {
        for tr in self.claude_transcripts.values() {
            let key = format!("claude:{}", tr.session_id);
            let short = self.managed_bg.get(&key).cloned();
            let managed = short.is_some();
            let caps = claude_caps(None, managed);
            map.insert(
                key.clone(),
                AgentSummary {
                    key,
                    provider: Provider::Claude,
                    native_id: tr.session_id.clone(),
                    agent_id: None,
                    short_id: short,
                    title: tr.title.clone(),
                    preview: tr.preview.clone(),
                    workspace: tr.cwd.clone(),
                    model: None,
                    status: if managed { AgentStatus::Stopped } else { AgentStatus::Offline },
                    state_detail: Some(if managed { "stopped background".into() } else { "history".into() }),
                    started_at: tr.started_at,
                    updated_at: Some(tr.updated_at),
                    live: false,
                    managed,
                    source: if managed { "background".into() } else { "transcript".into() },
                    capabilities: caps,
                    last_assistant: tr.last_assistant.clone(),
                    pending_approvals: 0,
                    transcript_path: Some(tr.path.clone()),
                },
            );
        }
        for live in &self.claude_live {
            let key = format!("claude:{}", live.session_id);
            let tr = self.claude_transcripts.get(&live.session_id);
            let mut s = map.remove(&key).unwrap_or_default();
            s.key = key.clone();
            s.provider = Provider::Claude;
            s.native_id = live.session_id.clone();
            if let Some(t) = tr {
                if s.title.is_empty() {
                    s.title = t.title.clone();
                }
                if s.preview.is_empty() {
                    s.preview = t.preview.clone();
                }
                if s.last_assistant.is_empty() {
                    s.last_assistant = t.last_assistant.clone();
                }
                if s.workspace.is_none() {
                    s.workspace = t.cwd.clone();
                }
                s.updated_at = Some(s.updated_at.unwrap_or(0).max(t.updated_at));
                s.started_at = s.started_at.or(t.started_at);
                s.transcript_path = Some(t.path.clone());
            }
            if s.workspace.is_none() {
                s.workspace = live.cwd.clone();
            }
            let name = live.name.clone().unwrap_or_default();
            if !name.trim().is_empty() {
                s.title = truncate_chars(&collapse_ws(&name), 80);
            }
            let short = live.id.clone().or_else(|| self.managed_bg.get(&key).cloned());
            let managed = match (&short, self.managed_bg.get(&key)) {
                (Some(sh), Some(m)) => sh == m,
                _ => live.is_background() && self.managed_bg.contains_key(&key),
            };
            s.short_id = short;
            s.live = true;
            s.managed = managed || s.managed;
            s.source = if live.kind.trim().is_empty() { "live".into() } else { live.kind.clone() };
            let detail: Vec<&str> = [live.status.as_deref(), live.state.as_deref()].into_iter().flatten().filter(|x| !x.is_empty()).collect();
            s.state_detail = if detail.is_empty() { None } else { Some(detail.join("/")) };
            s.status = claude_status(live);
            s.started_at = s.started_at.or(live.started_at);
            s.capabilities = claude_caps(Some(live), managed);
            map.insert(key, s);
        }
        for (key, short) in &self.managed_bg {
            if map.contains_key(key) {
                continue;
            }
            let sid = key.strip_prefix("claude:").unwrap_or(key).to_string();
            map.insert(
                key.clone(),
                AgentSummary {
                    key: key.clone(),
                    provider: Provider::Claude,
                    native_id: sid,
                    agent_id: None,
                    short_id: Some(short.clone()),
                    title: "Claude Code session".into(),
                    preview: String::new(),
                    workspace: None,
                    model: None,
                    status: AgentStatus::Stopped,
                    state_detail: Some("stopped background".into()),
                    started_at: None,
                    updated_at: None,
                    live: false,
                    managed: true,
                    source: "background".into(),
                    capabilities: claude_caps(None, true),
                    last_assistant: String::new(),
                    pending_approvals: 0,
                    transcript_path: None,
                },
            );
        }
    }

    fn merge_codex(&self, map: &mut BTreeMap<String, AgentSummary>, now: i64) {
        for info in self.codex_rollouts.values() {
            let key = format!("codex:{}", info.id);
            let managed = self.managed_codex.contains(&info.id);
            let status = if managed { AgentStatus::Idle } else { codex_rollout_status(info, now) };
            let caps = if managed { managed_codex_caps(false) } else { external_codex_caps() };
            map.insert(
                key.clone(),
                AgentSummary {
                    key,
                    provider: Provider::Codex,
                    native_id: info.id.clone(),
                    agent_id: None,
                    short_id: None,
                    title: info.title.clone(),
                    preview: info.preview.clone(),
                    workspace: info.cwd.clone(),
                    model: info.model.clone(),
                    status,
                    state_detail: Some(if managed { "saved (Tea)".into() } else { info.source.clone() }),
                    started_at: info.started_at,
                    updated_at: Some(info.updated_at),
                    live: false,
                    managed,
                    source: info.source.clone(),
                    capabilities: caps,
                    last_assistant: info.last_assistant.clone(),
                    pending_approvals: 0,
                    transcript_path: info.path.clone(),
                },
            );
        }
        for rt in self.runtime_threads.values() {
            let key = format!("codex:{}", rt.id);
            let info = self.codex_rollouts.get(&rt.id);
            let mut s = map.remove(&key).unwrap_or_default();
            s.key = key.clone();
            s.provider = Provider::Codex;
            s.native_id = rt.id.clone();
            if let Some(i) = info {
                if s.title.is_empty() {
                    s.title = i.title.clone();
                }
                if s.preview.is_empty() {
                    s.preview = i.preview.clone();
                }
                if s.last_assistant.is_empty() {
                    s.last_assistant = i.last_assistant.clone();
                }
                s.updated_at = Some(s.updated_at.unwrap_or(0).max(i.updated_at));
                s.started_at = s.started_at.or(i.started_at);
                s.transcript_path = s.transcript_path.or_else(|| i.path.clone());
            }
            if let Some(cwd) = &rt.cwd {
                if s.workspace.is_none() {
                    s.workspace = Some(cwd.clone());
                }
            }
            if s.workspace.is_none() {
                s.workspace = rt.cwd.clone();
            }
            if rt.model.is_some() {
                s.model = rt.model.clone();
            }
            if rt.path.is_some() {
                s.transcript_path = rt.path.clone();
            }
            s.live = true;
            s.managed = s.managed || rt.owned || self.managed_codex.contains(&rt.id);
            s.source = "app-server".into();
            let active = rt.active_turn.is_some();
            s.state_detail = Some(if active { "active".into() } else { "loaded".into() });
            s.updated_at = Some(s.updated_at.unwrap_or(0).max(rt.updated_at.unwrap_or(0)));
            s.started_at = s.started_at.or(rt.started_at);
            s.status = if rt.last_error.is_some() {
                AgentStatus::Failed
            } else if active {
                AgentStatus::Working
            } else {
                AgentStatus::Idle
            };
            s.capabilities = managed_codex_caps(active);
            map.insert(key, s);
        }
        for id in &self.managed_codex {
            let key = format!("codex:{id}");
            if let Some(s) = map.get_mut(&key) {
                s.managed = true;
                if !self.runtime_threads.contains_key(id) {
                    s.capabilities = managed_codex_caps(false);
                }
            }
        }
    }

    fn merge_acp(&self, map: &mut BTreeMap<String, AgentSummary>) {
        for (key, handle) in &self.acp {
            let st = handle.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.session_id.is_empty() && st.events.is_empty() {
                continue;
            }
            let caps = Capabilities {
                follow_up: st.active,
                steer: false,
                steer_interrupts: false,
                interrupt: false,
                stop: false,
                fork: false,
                fork_required: false,
                same_session: true,
            };
            let preview = st.events.iter().find(|e| e.kind == AgentEventKind::User).map(|e| truncate_chars(&collapse_ws(&e.text), 240)).unwrap_or_default();
            let last_assistant =
                st.events.iter().rev().find(|e| e.kind == AgentEventKind::Assistant).map(|e| truncate_chars(&collapse_ws(&e.text), 240)).unwrap_or_default();
            let mut status = st.status;
            if !st.active && !matches!(status, AgentStatus::Failed | AgentStatus::Stopped) {
                status = AgentStatus::Stopped;
            }
            map.insert(
                key.clone(),
                AgentSummary {
                    key: key.clone(),
                    provider: Provider::Acp,
                    native_id: st.session_id.clone(),
                    agent_id: Some(st.agent_id.clone()),
                    short_id: None,
                    title: st.title.clone(),
                    preview,
                    workspace: Some(st.cwd.clone()),
                    model: None,
                    status,
                    state_detail: Some(if st.active { "ACP".into() } else { st.error.clone().unwrap_or_else(|| "exited".into()) }),
                    started_at: Some(st.started_at),
                    updated_at: Some(st.updated_at),
                    live: st.active,
                    managed: true,
                    source: "acp".into(),
                    capabilities: caps,
                    last_assistant,
                    pending_approvals: st.pending.len() as u32,
                    transcript_path: None,
                },
            );
        }
    }

    /// Full snapshot refresh: discovery, then queued follow-ups and auto-guidance.
    pub fn refresh(&mut self) -> HubSnapshot {
        self.pump_codex();
        let now_i = Instant::now();
        self.run_discovery(now_i);
        self.build_agents(now_secs());
        self.flush_queues(Instant::now());
        self.process_directives(Instant::now());
        if self.force_scan {
            self.pump_codex();
            self.run_discovery(Instant::now());
            self.build_agents(now_secs());
        } else {
            // Directive nudges / queue sends may have changed counts; refresh summaries.
            self.build_agents(now_secs());
        }
        self.snapshot.clone()
    }

    // ------------------------------------------------------------------ codex runtime

    fn ensure_codex(&mut self) -> Result<(), String> {
        if self.codex.is_some() {
            return Ok(());
        }
        let cwd = self.paths.tea_home.parent().filter(|p| p.is_dir());
        let spawned = if self.codex_force_isolated { CodexRuntime::spawn_isolated(&self.paths, cwd) } else { CodexRuntime::spawn(&self.paths, cwd) };
        match spawned {
            Ok(rt) => {
                self.codex_extra_home = rt.home_override.clone();
                self.codex = Some(rt);
                self.codex_warning = None;
                Ok(())
            }
            Err(e) => {
                self.codex_warning = Some(format!("Codex: {e}"));
                Err(e)
            }
        }
    }

    fn codex_request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        // A real Codex home with stale ChatGPT credentials can initialize and then reject
        // the first thread call because its cloud-config bundle is unreachable. Retry once
        // with Tea's isolated CODEX_HOME (copied config, no auth.json).
        let mut attempt = 0;
        loop {
            self.ensure_codex()?;
            let res = {
                let rt = self.codex.as_mut().ok_or_else(|| "codex app-server is not running".to_string())?;
                rt.request(method, params.clone(), timeout)
            };
            match res {
                Ok(v) => {
                    self.codex_warning = None;
                    return Ok(v);
                }
                Err(e) => {
                    if attempt == 0 && !self.codex_force_isolated && self.codex_extra_home.is_none() && codex::needs_isolated_home(&e) {
                        self.codex = None;
                        self.codex_force_isolated = true;
                        attempt += 1;
                        continue;
                    }
                    let alive = self.codex.as_mut().map(|rt| rt.is_alive()).unwrap_or(false);
                    if !alive {
                        self.codex = None;
                        self.codex_warning = Some(format!("Codex app-server stopped: {e}"));
                    }
                    return Err(e);
                }
            }
        }
    }

    fn pump_codex(&mut self) {
        let msgs = match self.codex.as_mut() {
            Some(rt) => rt.poll(),
            None => return,
        };
        for msg in msgs {
            let Some(method) = msg.get("method").and_then(|v| v.as_str()).map(str::to_string) else { continue };
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            if msg.get("id").is_some() {
                // Server-initiated request (approval / elicitation). Never auto-approve.
                let tid = params
                    .get("threadId")
                    .and_then(|v| v.as_str())
                    .or_else(|| params.get("conversationId").and_then(|v| v.as_str()))
                    .map(str::to_string)
                    .or_else(|| self.runtime_threads.values().find(|t| t.active_turn.is_some()).map(|t| t.id.clone()))
                    .unwrap_or_default();
                let key = format!("codex:{tid}");
                if let Some(ap) = codex::approval_from_request(&key, &msg) {
                    if let Some(raw_id) = msg.get("id").cloned() {
                        self.pending_raw.insert((ap.key.clone(), ap.request_id.clone()), PendingRaw { approval: ap, raw_id });
                    }
                }
                continue;
            }
            let tid = params.get("threadId").and_then(|v| v.as_str()).unwrap_or("").to_string();
            match method.as_str() {
                "turn/started" => {
                    if tid.is_empty() {
                        continue;
                    }
                    let turn_id = params.pointer("/turn/id").and_then(|v| v.as_str()).map(str::to_string);
                    let owned = self.managed_codex.contains(&tid);
                    let e = self.runtime_threads.entry(tid.clone()).or_insert_with(|| RuntimeThread { id: tid.clone(), owned, ..Default::default() });
                    if turn_id.is_some() {
                        e.active_turn = turn_id;
                    }
                    e.last_error = None;
                    e.updated_at = Some(now_secs());
                }
                "turn/completed" => {
                    if tid.is_empty() {
                        continue;
                    }
                    let status = params.pointer("/turn/status").and_then(|v| v.as_str()).unwrap_or("completed").to_string();
                    if let Some(e) = self.runtime_threads.get_mut(&tid) {
                        e.active_turn = None;
                        e.updated_at = Some(now_secs());
                        if status == "failed" {
                            e.last_error = Some("Codex turn failed".into());
                        }
                    }
                    self.force_scan = true;
                }
                "thread/started" => {
                    if !tid.is_empty() {
                        let owned = self.managed_codex.contains(&tid);
                        self.runtime_threads.entry(tid.clone()).or_insert_with(|| RuntimeThread { id: tid, owned, ..Default::default() });
                    }
                }
                "error" => {
                    let message = params
                        .get("message")
                        .and_then(|v| v.as_str())
                        .or_else(|| params.get("error").and_then(|e| e.get("message")).and_then(|v| v.as_str()))
                        .unwrap_or("Codex error")
                        .to_string();
                    if tid.is_empty() {
                        self.codex_warning = Some(format!("Codex: {message}"));
                    } else if let Some(e) = self.runtime_threads.get_mut(&tid) {
                        e.last_error = Some(message);
                    }
                }
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------------ timeline

    fn timeline_for(&mut self, agent: &AgentSummary, limit: usize) -> AgentTimeline {
        if agent.provider == Provider::Acp {
            let Some(handle) = self.acp.get(&agent.key) else {
                return AgentTimeline { key: agent.key.clone(), updated_at: agent.updated_at.unwrap_or(0), ..Default::default() };
            };
            let st = handle.state.lock().unwrap_or_else(|e| e.into_inner());
            let total = st.events.len();
            let mut events = st.events.clone();
            let mut truncated = false;
            if limit > 0 && events.len() > limit {
                let drop = events.len() - limit;
                events.drain(..drop);
                truncated = true;
            }
            return AgentTimeline { key: agent.key.clone(), events, total_events: total, truncated, updated_at: st.updated_at, turn_open: st.turn_open };
        }
        let path: Option<PathBuf> = agent.transcript_path.clone().or_else(|| match agent.provider {
            Provider::Claude => self.claude_transcripts.get(&agent.native_id).map(|t| t.path.clone()),
            Provider::Codex => self
                .runtime_threads
                .get(&agent.native_id)
                .and_then(|t| t.path.clone())
                .or_else(|| self.codex_rollouts.get(&agent.native_id).and_then(|i| i.path.clone()))
                .or_else(|| self.find_codex_rollout(&agent.native_id)),
            Provider::Tea | Provider::Acp => None,
        });
        let limit = if limit == 0 { MAX_TIMELINE_EVENTS } else { limit.min(MAX_TIMELINE_EVENTS) };
        let Some(path) = path else {
            return AgentTimeline { key: agent.key.clone(), updated_at: agent.updated_at.unwrap_or(0), ..Default::default() };
        };
        let len = crate::util::file_len(&path);
        let mtime = crate::util::mtime_secs(&path);
        if let Some((cl, cm, cached)) = self.timeline_cache.get(&agent.key) {
            if *cl == len && *cm == mtime {
                let mut tl = cached.clone();
                if tl.events.len() > limit {
                    let drop = tl.events.len() - limit;
                    tl.events.drain(..drop);
                    tl.truncated = true;
                }
                return tl;
            }
        }
        let tl = match agent.provider {
            Provider::Claude => self.claude.read_timeline(&agent.key, &path, MAX_TIMELINE_EVENTS),
            Provider::Codex => codex::read_codex_timeline(&agent.key, &path, MAX_TIMELINE_EVENTS),
            Provider::Tea => tea::read_tea_timeline(&agent.key, &path, MAX_TIMELINE_EVENTS),
            Provider::Acp => AgentTimeline { key: agent.key.clone(), updated_at: agent.updated_at.unwrap_or(0), ..Default::default() },
        };
        self.timeline_cache.insert(agent.key.clone(), (len, mtime, tl.clone()));
        let mut out = tl;
        if out.events.len() > limit {
            let drop = out.events.len() - limit;
            out.events.drain(..drop);
            out.truncated = true;
        }
        out
    }

    pub fn timeline(&mut self, key: &str) -> Result<AgentTimeline, String> {
        if !self.agents.iter().any(|a| a.key == key) {
            self.refresh();
        }
        let agent = self.agents.iter().find(|a| a.key == key).cloned().ok_or_else(|| format!("unknown agent: {key}"))?;
        Ok(self.timeline_for(&agent, MAX_TIMELINE_EVENTS))
    }

    fn latest_assistant_text(&mut self, key: &str) -> String {
        let _ = self.timeline(key);
        let Some(agent) = self.agents.iter().find(|a| a.key == key).cloned() else { return String::new() };
        let tl = self.timeline_for(&agent, 40);
        tl.events.iter().rev().find(|e| e.kind == AgentEventKind::Assistant).map(|e| e.text.clone()).unwrap_or_default()
    }

    // ------------------------------------------------------------------ sending

    pub fn send(&mut self, key: &str, text: &str, force: bool) -> Result<SendOutcome, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("message is empty".into());
        }
        if !self.agents.iter().any(|a| a.key == key) {
            self.refresh();
        }
        let agent = self.agents.iter().find(|a| a.key == key).cloned().ok_or_else(|| format!("unknown agent: {key}"))?;
        match agent.provider {
            Provider::Claude => self.send_claude(&agent, text, force),
            Provider::Codex => self.send_codex(&agent, text),
            Provider::Acp => self.send_acp(&agent, text),
            Provider::Tea => Err("Tea sessions are answered in Tea Chats; open this session there (or use `te rpc`).".into()),
        }
    }

    fn send_acp(&mut self, agent: &AgentSummary, text: &str) -> Result<SendOutcome, String> {
        let Some(handle) = self.acp.get(&agent.key) else {
            return Err("This ACP session is no longer running in this Tea process; start a new ACP agent.".into());
        };
        let (busy, active) = {
            let st = handle.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.status.is_busy() || matches!(st.status, AgentStatus::WaitingApproval | AgentStatus::WaitingInput), st.active)
        };
        if !active {
            return Err("The ACP agent process has exited; start a new ACP agent.".into());
        }
        handle.prompt(text)?;
        self.force_scan = true;
        Ok(SendOutcome {
            key: agent.key.clone(),
            provider: Provider::Acp,
            queued: busy,
            forked: false,
            short_id: None,
            message: if busy { "Message queued for the ACP agent's next turn.".into() } else { "Sent to the ACP agent.".into() },
        })
    }

    fn resolve_claude_background(&mut self, requested_sid: &str, res: &SpawnResult, attempts: usize) -> Result<(String, String), String> {
        let short = res.short_id.clone().ok_or_else(|| "Claude did not report a background session id".to_string())?;
        for i in 0..attempts {
            if let Ok(list) = self.claude.list_live() {
                let found = list.iter().find(|l| l.id.as_deref() == Some(short.as_str())).cloned();
                if let Some(l) = found {
                    self.claude_live = list;
                    let sid = l.session_id.clone();
                    let key = format!("claude:{sid}");
                    self.managed_bg.insert(key, short.clone());
                    self.save_state();
                    self.force_scan = true;
                    return Ok((sid, short));
                }
            }
            if i + 1 < attempts {
                std::thread::sleep(Duration::from_millis(180));
            }
        }
        // Claude's short id is the 8-hex prefix of the session UUID.
        if !requested_sid.is_empty() && requested_sid.starts_with(&short) {
            let key = format!("claude:{requested_sid}");
            self.managed_bg.insert(key, short.clone());
            self.save_state();
            self.force_scan = true;
            return Ok((requested_sid.to_string(), short));
        }
        Err(format!("Claude started background session {short}, but it has not appeared in `claude agents --json` yet; refresh in a moment."))
    }

    fn send_claude(&mut self, agent: &AgentSummary, text: &str, force: bool) -> Result<SendOutcome, String> {
        let key = agent.key.clone();
        let sid = agent.native_id.clone();
        let live = self.claude_live.iter().find(|l| l.session_id == sid).cloned();
        let is_bg = live.as_ref().map(|l| l.is_background()).unwrap_or(false) || self.managed_bg.contains_key(&key);
        let workspace = agent.workspace.clone().map(PathBuf::from);
        if is_bg {
            let busy = live.as_ref().map(|l| l.is_busy()).unwrap_or(false);
            if busy && !force {
                self.outbox.entry(key.clone()).or_default().push_back(text.to_string());
                return Ok(SendOutcome {
                    key,
                    provider: Provider::Claude,
                    queued: true,
                    forked: false,
                    short_id: agent.short_id.clone(),
                    message: format!("{} is working; message queued until the turn ends.", agent.display_title()),
                });
            }
            if let Some(l) = &live {
                if l.holds_background() {
                    if let Some(short) = l.id.clone().or_else(|| agent.short_id.clone()) {
                        self.claude.stop_bg(&short)?;
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
            }
            let res = self.claude.wake_existing(&sid, text, workspace.as_deref())?;
            let (final_sid, final_short) = self.resolve_claude_background(&sid, &res, 10)?;
            let forked = final_sid != sid;
            let new_key = format!("claude:{final_sid}");
            return Ok(SendOutcome {
                key: new_key,
                provider: Provider::Claude,
                queued: false,
                forked,
                short_id: Some(final_short),
                message: if forked {
                    "Claude started a copy; Tea continues in the copy.".into()
                } else {
                    "Message sent to the Claude background session.".into()
                },
            });
        }
        // External interactive session (Claude copies automatically while running) or a
        // closed history session (resumed in place under the same id).
        let res = self.claude.adopt(&sid, text, workspace.as_deref(), None, None, false)?;
        let (final_sid, final_short) = self.resolve_claude_background(&sid, &res, 10)?;
        let forked = final_sid != sid;
        let new_key = format!("claude:{final_sid}");
        let message = if forked {
            "The session was still running, so Claude started a copy with the full context; Tea now controls the copy.".into()
        } else {
            "Session resumed in the background under the same id.".into()
        };
        Ok(SendOutcome { key: new_key, provider: Provider::Claude, queued: false, forked, short_id: Some(final_short), message })
    }

    fn send_codex(&mut self, agent: &AgentSummary, text: &str) -> Result<SendOutcome, String> {
        let requested_id = agent.native_id.clone();
        let owned = self.managed_codex.contains(&requested_id) || self.runtime_threads.get(&requested_id).map(|t| t.owned).unwrap_or(false);
        self.ensure_codex()?;
        let mut forked = false;
        let mut thread_id = requested_id.clone();
        if !owned {
            let rollout_path = agent.transcript_path.clone().or_else(|| self.find_codex_rollout(&requested_id));
            let mut fork_params = json!({"threadId": requested_id, "excludeTurns": true});
            if let Some(path) = &rollout_path {
                fork_params["path"] = json!(path.to_string_lossy());
            }
            let result = self.codex_request("thread/fork", fork_params, CODEX_OP_TIMEOUT)?;
            let (new_id, cwd, path) = codex::thread_from_result(&result).ok_or_else(|| "codex thread/fork returned no thread".to_string())?;
            thread_id = new_id;
            forked = true;
            self.managed_codex.insert(thread_id.clone());
            self.runtime_threads.insert(
                thread_id.clone(),
                RuntimeThread {
                    id: thread_id.clone(),
                    cwd: cwd.or_else(|| agent.workspace.clone()),
                    model: agent.model.clone(),
                    path,
                    active_turn: None,
                    owned: true,
                    started_at: Some(now_secs()),
                    updated_at: Some(now_secs()),
                    last_error: None,
                },
            );
            self.save_state();
        } else if !self.runtime_threads.contains_key(&thread_id) {
            let rollout_path = agent.transcript_path.clone().or_else(|| self.find_codex_rollout(&thread_id));
            let mut resume_params = json!({"threadId": thread_id, "excludeTurns": true});
            if let Some(path) = &rollout_path {
                resume_params["path"] = json!(path.to_string_lossy());
            }
            let result = self.codex_request("thread/resume", resume_params, CODEX_OP_TIMEOUT)?;
            let (rid, cwd, path) = codex::thread_from_result(&result).ok_or_else(|| "codex thread/resume returned no thread".to_string())?;
            thread_id = rid;
            self.managed_codex.insert(thread_id.clone());
            self.runtime_threads.insert(
                thread_id.clone(),
                RuntimeThread {
                    id: thread_id.clone(),
                    cwd: cwd.or_else(|| agent.workspace.clone()),
                    model: agent.model.clone(),
                    path,
                    active_turn: None,
                    owned: true,
                    started_at: Some(now_secs()),
                    updated_at: Some(now_secs()),
                    last_error: None,
                },
            );
            self.save_state();
        }
        let active = self.runtime_threads.get(&thread_id).and_then(|t| t.active_turn.clone());
        let input = json!([{"type": "text", "text": text}]);
        let result = if let Some(turn_id) = active.clone() {
            match self.codex_request("turn/steer", json!({"threadId": thread_id, "expectedTurnId": turn_id, "input": input}), CODEX_OP_TIMEOUT) {
                Ok(v) => Ok(v),
                Err(e) if codex_steer_miss(&e) => self.codex_request("turn/start", json!({"threadId": thread_id, "input": input}), CODEX_OP_TIMEOUT),
                Err(e) => Err(e),
            }
        } else {
            self.codex_request("turn/start", json!({"threadId": thread_id, "input": input}), CODEX_OP_TIMEOUT)
        }?;
        if active.is_none() {
            let new_turn = result
                .pointer("/turn/id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| result.get("turnId").and_then(|v| v.as_str()).map(str::to_string));
            if let Some(t) = self.runtime_threads.get_mut(&thread_id) {
                t.active_turn = new_turn;
                t.updated_at = Some(now_secs());
                t.last_error = None;
            }
        } else if let Some(t) = self.runtime_threads.get_mut(&thread_id) {
            t.updated_at = Some(now_secs());
        }
        self.pump_codex();
        self.force_scan = true;
        let key = format!("codex:{thread_id}");
        Ok(SendOutcome {
            key,
            provider: Provider::Codex,
            queued: false,
            forked,
            short_id: None,
            message: if forked {
                "External Codex session forked; Tea now controls the copy (the original is untouched).".into()
            } else {
                "Sent to the Codex thread.".into()
            },
        })
    }

    // ------------------------------------------------------------------ spawn / interrupt / stop

    pub fn spawn(&mut self, req: SpawnRequest) -> Result<SendOutcome, String> {
        let cwd = req.cwd.trim().to_string();
        let prompt = req.prompt.trim().to_string();
        if prompt.is_empty() {
            return Err("prompt is empty".into());
        }
        if cwd.is_empty() {
            return Err("workspace is empty".into());
        }
        let cwd_path = PathBuf::from(&cwd);
        if !cwd_path.is_dir() {
            return Err(format!("workspace is not a directory: {cwd}"));
        }
        let model = req.model.map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
        let permission = req.permission.map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
        match req.provider {
            Provider::Claude => {
                let res = self.claude.start_new(&prompt, &cwd_path, model.as_deref(), permission.as_deref())?;
                let (sid, short) = self.resolve_claude_background("", &res, 12)?;
                let key = format!("claude:{sid}");
                Ok(SendOutcome {
                    key,
                    provider: Provider::Claude,
                    queued: false,
                    forked: false,
                    short_id: Some(short),
                    message: "Claude Code background session started.".into(),
                })
            }
            Provider::Codex => {
                let mut params = json!({"cwd": cwd});
                if let Some(m) = &model {
                    params["model"] = json!(m);
                }
                let result = self.codex_request("thread/start", params, CODEX_OP_TIMEOUT)?;
                let (tid, cwd2, path) = codex::thread_from_result(&result).ok_or_else(|| "codex thread/start returned no thread".to_string())?;
                self.managed_codex.insert(tid.clone());
                self.runtime_threads.insert(
                    tid.clone(),
                    RuntimeThread {
                        id: tid.clone(),
                        cwd: cwd2.or(Some(cwd)),
                        model: model.clone(),
                        path,
                        active_turn: None,
                        owned: true,
                        started_at: Some(now_secs()),
                        updated_at: Some(now_secs()),
                        last_error: None,
                    },
                );
                self.save_state();
                let input = json!([{"type": "text", "text": prompt}]);
                let turn = self.codex_request("turn/start", json!({"threadId": tid, "input": input}), CODEX_OP_TIMEOUT)?;
                let turn_id = turn.pointer("/turn/id").and_then(|v| v.as_str()).map(str::to_string);
                if let Some(t) = self.runtime_threads.get_mut(&tid) {
                    t.active_turn = turn_id;
                    t.updated_at = Some(now_secs());
                }
                self.pump_codex();
                self.force_scan = true;
                let key = format!("codex:{tid}");
                Ok(SendOutcome { key, provider: Provider::Codex, queued: false, forked: false, short_id: None, message: "Codex thread started.".into() })
            }
            Provider::Acp => {
                let agent_id = req
                    .agent_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "ACP spawn requires an agent id (for example gemini, opencode, goose).".to_string())?
                    .to_string();
                let handle = spawn_acp_session(&agent_id, &cwd_path, Some(prompt.clone()))?;
                let key = handle.key.clone();
                self.acp.insert(key.clone(), handle);
                self.force_scan = true;
                Ok(SendOutcome {
                    key,
                    provider: Provider::Acp,
                    queued: false,
                    forked: false,
                    short_id: None,
                    message: format!("ACP agent {agent_id} started."),
                })
            }
            Provider::Tea => Err("Tea sessions are started from Tea Chats; choose Claude Code, Codex or an ACP agent here.".into()),
        }
    }

    pub fn interrupt(&mut self, key: &str) -> Result<String, String> {
        if !self.agents.iter().any(|a| a.key == key) {
            self.refresh();
        }
        let agent = self.agents.iter().find(|a| a.key == key).cloned().ok_or_else(|| format!("unknown agent: {key}"))?;
        match agent.provider {
            Provider::Claude => self.stop_claude(&agent),
            Provider::Codex => self.interrupt_codex(&agent),
            Provider::Acp => Err("ACP sessions do not support interrupt from Tea yet; wait for the turn to finish or answer its approval card.".into()),
            Provider::Tea => Err("Tea sessions are cancelled from Tea Chats (Esc / Stop).".into()),
        }
    }

    pub fn stop(&mut self, key: &str) -> Result<String, String> {
        self.interrupt(key)
    }

    fn stop_claude(&mut self, agent: &AgentSummary) -> Result<String, String> {
        let live = self.claude_live.iter().find(|l| l.session_id == agent.native_id).cloned();
        let is_bg = live.as_ref().map(|l| l.is_background()).unwrap_or(false) || self.managed_bg.contains_key(&agent.key);
        if !is_bg {
            return Err("This Claude session is an external interactive process; stop it in its own terminal. Tea can observe it, or send a message to take over a copy.".into());
        }
        let short = agent.short_id.clone().or_else(|| live.as_ref().and_then(|l| l.id.clone())).or_else(|| self.managed_bg.get(&agent.key).cloned());
        let Some(short) = short else {
            return Err("No Claude background id is known for this session; refresh the list first.".into());
        };
        self.claude.stop_bg(&short)?;
        self.force_scan = true;
        Ok(format!("Stopped Claude background session {short}; the conversation is kept and can be woken with a new message."))
    }

    fn interrupt_codex(&mut self, agent: &AgentSummary) -> Result<String, String> {
        let tid = agent.native_id.clone();
        let owned = self.managed_codex.contains(&tid) || self.runtime_threads.get(&tid).map(|t| t.owned).unwrap_or(false);
        if !owned {
            return Err("This Codex session is external. Send a message first to take it over (Tea forks a managed copy), then interrupt the copy.".into());
        }
        self.ensure_codex()?;
        if !self.runtime_threads.contains_key(&tid) {
            let rollout_path = agent.transcript_path.clone().or_else(|| self.find_codex_rollout(&tid));
            let mut resume_params = json!({"threadId": tid, "excludeTurns": true});
            if let Some(path) = &rollout_path {
                resume_params["path"] = json!(path.to_string_lossy());
            }
            let result = self.codex_request("thread/resume", resume_params, CODEX_OP_TIMEOUT)?;
            let (rid, cwd, path) = codex::thread_from_result(&result).ok_or_else(|| "codex thread/resume returned no thread".to_string())?;
            self.runtime_threads.insert(
                rid.clone(),
                RuntimeThread { id: rid, cwd: cwd.or_else(|| agent.workspace.clone()), model: agent.model.clone(), path, owned: true, ..Default::default() },
            );
        }
        let Some(turn_id) = self.runtime_threads.get(&tid).and_then(|t| t.active_turn.clone()) else {
            return Err("No active turn to interrupt.".into());
        };
        self.codex_request("turn/interrupt", json!({"threadId": tid, "turnId": turn_id}), CODEX_OP_TIMEOUT)?;
        if let Some(t) = self.runtime_threads.get_mut(&tid) {
            t.active_turn = None;
            t.updated_at = Some(now_secs());
        }
        self.pump_codex();
        self.force_scan = true;
        Ok(format!("Interrupted Codex turn {turn_id}."))
    }

    // ------------------------------------------------------------------ approvals

    pub fn answer_approval(&mut self, key: &str, request_id: &str, decision: &str) -> Result<(), String> {
        if let Some(handle) = self.acp.get(key) {
            let waiting = {
                let st = handle.state.lock().unwrap_or_else(|e| e.into_inner());
                st.pending.iter().any(|p| p.id == request_id)
            };
            if waiting {
                return handle.answer(request_id, decision);
            }
        }
        let (raw_id, method) = {
            let p = self
                .pending_raw
                .get(&(key.to_string(), request_id.to_string()))
                .ok_or_else(|| "approval request not found (it may have been resolved already)".to_string())?;
            (p.raw_id.clone(), p.approval.method.clone())
        };
        self.ensure_codex()?;
        let result = codex::approval_response_value(&method, decision);
        {
            let rt = self.codex.as_mut().ok_or_else(|| "codex app-server is not running".to_string())?;
            rt.respond(&raw_id, result)?;
        }
        self.pending_raw.remove(&(key.to_string(), request_id.to_string()));
        self.pump_codex();
        Ok(())
    }

    // ------------------------------------------------------------------ directives / queues

    pub fn set_directive(&mut self, key: &str, goal: &str, auto_continue: bool, max_nudges: u32) -> Result<Directive, String> {
        let goal = goal.trim();
        if goal.is_empty() {
            return Err("goal is empty".into());
        }
        if goal.chars().count() > 4000 {
            return Err("goal is too long (max 4000 characters)".into());
        }
        if !self.agents.iter().any(|a| a.key == key) {
            self.refresh();
        }
        let agent = self.agents.iter().find(|a| a.key == key).cloned().ok_or_else(|| format!("unknown agent: {key}"))?;
        if !agent.capabilities.follow_up || agent.capabilities.fork_required {
            return Err("Take this agent over first (send it a message so Tea has a managed copy), then enable auto-guidance.".into());
        }
        let d = Directive {
            goal: goal.to_string(),
            auto_continue,
            max_nudges: max_nudges.clamp(1, 50),
            nudges: 0,
            active: true,
            completed: false,
            last_busy: agent.status.is_busy(),
        };
        self.directives.insert(key.to_string(), d.clone());
        self.save_state();
        self.emit(HubEvent::Directive { key: key.to_string(), directive: Some(d.clone()) });
        Ok(d)
    }

    pub fn clear_directive(&mut self, key: &str) -> Result<(), String> {
        if self.directives.remove(key).is_some() {
            self.save_state();
            self.emit(HubEvent::Directive { key: key.to_string(), directive: None });
        }
        Ok(())
    }

    fn flush_queues(&mut self, now: Instant) {
        let keys: Vec<String> = self.outbox.keys().cloned().collect();
        for key in keys {
            let Some(q) = self.outbox.get(&key) else { continue };
            if q.is_empty() {
                self.outbox.remove(&key);
                continue;
            }
            if let Some(at) = self.queue_retry.get(&key) {
                if now < *at {
                    continue;
                }
            }
            let Some(agent) = self.agents.iter().find(|a| a.key == key).cloned() else { continue };
            if !agent.capabilities.follow_up || agent.capabilities.fork_required {
                continue;
            }
            if agent.status.is_busy() || matches!(agent.status, AgentStatus::WaitingApproval | AgentStatus::WaitingInput) {
                continue;
            }
            let Some(text) = self.outbox.get_mut(&key).and_then(|q| q.pop_front()) else { continue };
            if text.trim().is_empty() {
                continue;
            }
            match self.send(&key, &text, true) {
                Ok(out) => {
                    if out.key != key {
                        if let Some(mut rest) = self.outbox.remove(&key) {
                            let target = self.outbox.entry(out.key.clone()).or_default();
                            while let Some(t) = rest.pop_front() {
                                target.push_back(t);
                            }
                        }
                    }
                    self.emit(HubEvent::Toast { level: "info".into(), text: format!("Queued message sent to {}.", agent.display_title()) });
                    // One queued message per key per refresh; the next refresh observes the
                    // busy transition before sending the next.
                    break;
                }
                Err(e) => {
                    if let Some(q) = self.outbox.get_mut(&key) {
                        q.push_front(text);
                    }
                    self.queue_retry.insert(key.clone(), now + Duration::from_secs(3));
                    self.emit(HubEvent::Toast { level: "error".into(), text: format!("Could not send queued message: {e}") });
                    break;
                }
            }
        }
    }

    fn process_directives(&mut self, now: Instant) {
        let keys: Vec<String> = self.directives.iter().filter(|(_, d)| d.active && d.auto_continue && !d.completed).map(|(k, _)| k.clone()).collect();
        for key in keys {
            let Some(mut d) = self.directives.get(&key).cloned() else { continue };
            let Some(agent) = self.agents.iter().find(|a| a.key == key).cloned() else { continue };
            if !agent.capabilities.follow_up || agent.capabilities.fork_required {
                continue;
            }
            if agent.status.is_busy() || matches!(agent.status, AgentStatus::WaitingApproval | AgentStatus::WaitingInput) {
                if !d.last_busy {
                    d.last_busy = true;
                    self.directives.insert(key.clone(), d.clone());
                    self.emit(HubEvent::Directive { key: key.clone(), directive: Some(d) });
                    self.save_state();
                }
                continue;
            }
            if d.nudges > 0 {
                let last = self.latest_assistant_text(&key);
                if last.contains(TURN_DONE_MARKER) {
                    d.completed = true;
                    d.active = false;
                    d.last_busy = false;
                    self.directives.insert(key.clone(), d.clone());
                    self.save_state();
                    self.emit(HubEvent::Directive { key: key.clone(), directive: Some(d) });
                    self.emit(HubEvent::Toast { level: "success".into(), text: format!("Goal completed for {}.", agent.display_title()) });
                    continue;
                }
            }
            if d.nudges > 0 && d.nudges >= d.max_nudges {
                d.active = false;
                let max = d.max_nudges;
                self.directives.insert(key.clone(), d.clone());
                self.save_state();
                self.emit(HubEvent::Directive { key: key.clone(), directive: Some(d) });
                self.emit(HubEvent::Toast {
                    level: "warning".into(),
                    text: format!("Auto-guidance stopped for {}: reached {} nudges.", agent.display_title(), max),
                });
                continue;
            }
            let should_send = d.nudges == 0 || d.last_busy;
            if !should_send {
                continue;
            }
            if let Some(at) = self.last_nudge_at.get(&key) {
                if now.saturating_duration_since(*at) < NUDGE_COOLDOWN {
                    continue;
                }
            }
            let text = if d.nudges == 0 {
                format!(
                    "[Tea supervisor] Goal:\n{}\n\nWork until the goal is fully done and verified. When (and only when) it is complete, end your final message with {TURN_DONE_MARKER}. Do not stop early; if blocked, say exactly what is blocking you.",
                    d.goal
                )
            } else {
                format!(
                    "[Tea supervisor · nudge {}/{}]\nCheck your progress on this goal:\n{}\n\nIf it is fully done and verified, end your final message with {TURN_DONE_MARKER}. Otherwise continue with the next concrete step. Do not stop early; if blocked, say exactly what is blocking you.",
                    d.nudges + 1,
                    d.max_nudges,
                    d.goal
                )
            };
            match self.send(&key, &text, true) {
                Ok(out) => {
                    d.nudges += 1;
                    // "Await completion": if the turn finishes before the next refresh, the
                    // idle state still triggers a marker check / follow-up nudge.
                    d.last_busy = true;
                    self.last_nudge_at.insert(key.clone(), Instant::now());
                    if out.key != key {
                        self.directives.remove(&key);
                        self.directives.insert(out.key.clone(), d.clone());
                        self.emit(HubEvent::Directive { key: key.clone(), directive: None });
                        self.emit(HubEvent::Directive { key: out.key.clone(), directive: Some(d.clone()) });
                        self.last_nudge_at.insert(out.key.clone(), Instant::now());
                    } else {
                        self.directives.insert(key.clone(), d.clone());
                        self.emit(HubEvent::Directive { key: key.clone(), directive: Some(d.clone()) });
                    }
                    self.save_state();
                    self.emit(HubEvent::Toast {
                        level: "info".into(),
                        text: format!(
                            "Supervisor {} {} ({}/{}).",
                            if d.nudges == 1 { "started guiding" } else { "nudged" },
                            agent.display_title(),
                            d.nudges,
                            d.max_nudges
                        ),
                    });
                }
                Err(e) => {
                    d.active = false;
                    self.directives.insert(key.clone(), d.clone());
                    self.save_state();
                    self.emit(HubEvent::Directive { key: key.clone(), directive: Some(d) });
                    self.emit(HubEvent::Toast { level: "error".into(), text: format!("Supervisor stopped for {}: {e}", agent.display_title()) });
                }
            }
        }
    }

    // ------------------------------------------------------------------ worker command entry

    pub fn handle_command(&mut self, cmd: HubCommand) -> Result<(), String> {
        match cmd {
            HubCommand::Refresh => {
                self.refresh();
                Ok(())
            }
            HubCommand::LoadTimeline { key } => {
                let tl = self.timeline(&key)?;
                self.emit(HubEvent::Timeline(tl));
                Ok(())
            }
            HubCommand::Send { key, text, force } => {
                let outcome = self.send(&key, &text, force)?;
                if outcome.key != key && !outcome.queued {
                    self.emit(HubEvent::Focus { key: outcome.key.clone() });
                }
                self.emit(HubEvent::Toast { level: "info".into(), text: outcome.message.clone() });
                Ok(())
            }
            HubCommand::Interrupt { key } => {
                let msg = self.interrupt(&key)?;
                self.emit(HubEvent::Toast { level: "info".into(), text: msg });
                Ok(())
            }
            HubCommand::Stop { key } => {
                let msg = self.stop(&key)?;
                self.emit(HubEvent::Toast { level: "info".into(), text: msg });
                Ok(())
            }
            HubCommand::Spawn { provider, agent_id, cwd, prompt, model, permission } => {
                let outcome = self.spawn(SpawnRequest { provider, agent_id, cwd, prompt, model, permission })?;
                self.emit(HubEvent::Focus { key: outcome.key.clone() });
                self.emit(HubEvent::Toast { level: "success".into(), text: outcome.message.clone() });
                Ok(())
            }
            HubCommand::SetDirective { key, goal, auto_continue, max_nudges } => {
                self.set_directive(&key, &goal, auto_continue, max_nudges)?;
                self.emit(HubEvent::Toast {
                    level: "info".into(),
                    text: "Auto-guidance enabled. Tea will keep checking until the agent reports completion.".into(),
                });
                Ok(())
            }
            HubCommand::ClearDirective { key } => {
                self.clear_directive(&key)?;
                self.emit(HubEvent::Toast { level: "info".into(), text: "Auto-guidance stopped.".into() });
                Ok(())
            }
            HubCommand::AnswerApproval { key, request_id, decision } => {
                self.answer_approval(&key, &request_id, &decision)?;
                Ok(())
            }
            HubCommand::Shutdown => Ok(()),
        }
    }
}

fn claude_caps(live: Option<&ClaudeLiveAgent>, is_bg: bool) -> Capabilities {
    match live {
        Some(l) if l.is_background() => Capabilities {
            follow_up: true,
            steer: true,
            steer_interrupts: true,
            interrupt: true,
            stop: true,
            fork: true,
            fork_required: false,
            same_session: true,
        },
        Some(_) => Capabilities {
            follow_up: true,
            steer: false,
            steer_interrupts: false,
            interrupt: false,
            stop: false,
            fork: true,
            fork_required: true,
            same_session: false,
        },
        None if is_bg => Capabilities {
            follow_up: true,
            steer: true,
            steer_interrupts: true,
            interrupt: true,
            stop: true,
            fork: true,
            fork_required: false,
            same_session: true,
        },
        None => Capabilities {
            follow_up: true,
            steer: false,
            steer_interrupts: false,
            interrupt: false,
            stop: false,
            fork: true,
            fork_required: false,
            same_session: true,
        },
    }
}

fn claude_status(live: &ClaudeLiveAgent) -> AgentStatus {
    let state = live.state.as_deref().unwrap_or("").to_ascii_lowercase();
    let status = live.status.as_deref().unwrap_or("").to_ascii_lowercase();
    if state == "stopped" || status == "stopped" {
        return AgentStatus::Stopped;
    }
    if live.is_failed() || state == "failed" {
        return AgentStatus::Failed;
    }
    if live.is_busy() {
        return AgentStatus::Working;
    }
    if live.is_background() {
        return AgentStatus::Idle;
    }
    match status.as_str() {
        "idle" => AgentStatus::Idle,
        "waiting" | "waiting_input" | "waitinginput" => AgentStatus::WaitingInput,
        "waiting_approval" | "waitingapproval" => AgentStatus::WaitingApproval,
        _ => AgentStatus::Idle,
    }
}

fn external_codex_caps() -> Capabilities {
    Capabilities { follow_up: true, steer: false, steer_interrupts: false, interrupt: false, stop: false, fork: true, fork_required: true, same_session: false }
}

fn managed_codex_caps(active: bool) -> Capabilities {
    Capabilities {
        follow_up: true,
        steer: active,
        steer_interrupts: false,
        interrupt: active,
        stop: active,
        fork: true,
        fork_required: false,
        same_session: true,
    }
}

fn codex_rollout_status(info: &CodexThreadInfo, now: i64) -> AgentStatus {
    match codex::rollout_status(info, now) {
        AgentStatus::Working => AgentStatus::Working,
        AgentStatus::Unknown => AgentStatus::Unknown,
        _ => AgentStatus::Offline,
    }
}

fn codex_steer_miss(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("no active turn")
        || e.contains("expected turn")
        || e.contains("turn id")
        || e.contains("does not match")
        || e.contains("not active")
        || e.contains("unknown turn")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tea-agents-hub-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn persisted_directives_and_ownership_reload() {
        let root = tmp("persist");
        let paths = AgentPaths::for_root(&root);
        let mut hub = Hub::new(paths.clone());
        hub.managed_bg.insert("claude:s1".into(), "abcd1234".into());
        hub.managed_codex.insert("th1".into());
        hub.save_state();
        let hub2 = Hub::new(paths);
        assert_eq!(hub2.managed_bg.get("claude:s1").map(String::as_str), Some("abcd1234"));
        assert!(hub2.managed_codex.contains("th1"));
    }

    #[test]
    fn directive_rejects_unknown_agent() {
        let root = tmp("directive");
        let mut hub = Hub::new(AgentPaths::for_root(&root));
        let err = hub.set_directive("claude:nope", "do it", true, 3).unwrap_err();
        assert!(err.contains("unknown agent"), "{err}");
    }

    #[test]
    fn codex_steer_error_detection() {
        assert!(codex_steer_miss("codex `turn/steer` error -32600: no active turn"));
        assert!(codex_steer_miss("expectedTurnId does not match"));
        assert!(!codex_steer_miss("codex app-server closed"));
    }
}
