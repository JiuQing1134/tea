//! The multi-agent hub: merges discovery from every adapter, routes control commands,
//! queues follow-ups for busy background sessions and runs optional auto-guidance
//! directives ("keep this agent working until it reports [TEA_DONE]").

use crate::acp_sessions::{spawn_acp_session_with_servers, AcpSessionHandle};
use crate::capability::{cleanup_stale_sessions, CapabilityBundle, CapabilityInfo};
use crate::claude::{ClaudeAdapter, ClaudeInjection, ClaudeLiveAgent, ClaudeTranscript, SpawnResult};
use crate::codex::{self, CodexRuntime, CodexThreadInfo, RuntimeThread};
use crate::paths::AgentPaths;
use crate::tea;
use crate::types::*;
use crate::util::{collapse_ws, now_ms, now_secs, read_json, truncate_chars};
use crate::worktree;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const TURN_DONE_MARKER: &str = "[TEA_DONE]";
const MAX_TIMELINE_EVENTS: usize = 400;
/// Maximum new timeline entries appended to the interop bus per refresh.
const MAX_BUS_TRANSCRIPT_PER_REFRESH: usize = 200;
/// Maximum characters of one timeline entry text published on the bus.
const MAX_BUS_TRANSCRIPT_CHARS: usize = 2000;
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
    /// Per-agent isolated worktrees (`agent key` → metadata).
    #[serde(default)]
    worktrees: BTreeMap<String, WorktreeInfo>,
}

/// Why an agent's future prompts are paused by the conflict coordinator.
#[derive(Debug, Clone)]
struct PauseInfo {
    path: String,
    other: String,
}

/// What the merge coordinator does when two live agents edit the same file in a shared
/// (non-isolated) workspace. `Warn` (default) never blocks either agent — both features
/// can continue and be integrated later; `Pause` interrupts/blocks the later writer
/// (opt-in via `TEA_AGENT_CONFLICT_POLICY=pause`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConflictPolicy {
    Warn,
    Pause,
}

impl ConflictPolicy {
    fn from_env() -> Self {
        match std::env::var("TEA_AGENT_CONFLICT_POLICY").map(|v| v.trim().to_ascii_lowercase()) {
            Ok(v) if v == "pause" || v == "1" || v == "strict" => ConflictPolicy::Pause,
            _ => ConflictPolicy::Warn,
        }
    }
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
    /// Session-scoped harness capability bundles (MCP servers + bridge + hooks +
    /// temp config dir) for managed Claude / Codex / ACP sessions. Dropping an
    /// entry removes its temp dir; `Hub` drop cleans all of them.
    capabilities: HashMap<String, CapabilityBundle>,
    capability_seq: u64,
    capability_warning: Option<String>,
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
    /// Isolated git worktrees assigned to hub-spawned agents.
    worktrees: BTreeMap<String, WorktreeInfo>,
    worktree_seq: u64,
    /// Agents paused by the conflict coordinator (key → pause reason).
    paused: HashMap<String, PauseInfo>,
    /// Detected file overlaps (conflict map key → info).
    conflicts: BTreeMap<String, ConflictInfo>,
    conflict_policy: ConflictPolicy,
    tea_sessions: Vec<AgentSummary>,
    /// Last Team board fingerprint published per member id (`<provider>:<id>`),
    /// so unchanged agents do not append duplicate `member/updated` events.
    team_seen: HashMap<String, String>,
    /// Number of normalized timeline entries already published to the interop
    /// bus per agent key, so each refresh only appends the delta.
    bus_transcript_seen: HashMap<String, usize>,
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
        // Sweep temp capability dirs left behind by crashed/unclean previous runs.
        let _ = cleanup_stale_sessions(&paths.tea_home);
        let h = Self {
            paths,
            claude,
            codex: None,
            runtime_threads: HashMap::new(),
            managed_codex: state.codex_owned.into_iter().collect(),
            managed_bg: state.claude_bg,
            acp: HashMap::new(),
            capabilities: HashMap::new(),
            capability_seq: 0,
            capability_warning: None,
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
            worktrees: state.worktrees,
            worktree_seq: 0,
            paused: HashMap::new(),
            conflicts: BTreeMap::new(),
            conflict_policy: ConflictPolicy::from_env(),
            tea_sessions: Vec::new(),
            team_seen: HashMap::new(),
            bus_transcript_seen: HashMap::new(),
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
    pub(crate) fn worktrees(&self) -> &BTreeMap<String, WorktreeInfo> {
        &self.worktrees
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
            worktrees: self.worktrees.clone(),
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
            warnings: [self.claude_warning.clone(), self.codex_warning.clone(), self.capability_warning.clone()].into_iter().flatten().collect(),
            conflicts: self.conflicts.values().cloned().collect(),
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
        for s in map.values_mut() {
            s.worktree = self.worktrees.get(&s.key).cloned();
            let paused = self.paused.get(&s.key);
            s.paused = paused.is_some();
            s.pause_reason = paused.map(|p| PauseReason::Conflict { path: p.path.clone(), other: p.other.clone() });
            if let Some(p) = paused {
                s.conflict_note = Some(format!("Paused: file conflict on `{}` with {} (resolve it, then resume this agent)", p.path, p.other));
            }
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
                    worktree: None,
                    paused: false,
                    conflict_note: None,
                    pause_reason: None,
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
                    worktree: None,
                    paused: false,
                    conflict_note: None,
                    pause_reason: None,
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
                    worktree: None,
                    paused: false,
                    conflict_note: None,
                    pause_reason: None,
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
                    worktree: None,
                    paused: false,
                    conflict_note: None,
                    pause_reason: None,
                    transcript_path: None,
                },
            );
        }
    }

    /// Full snapshot refresh: discovery, then queued follow-ups and auto-guidance.
    pub fn refresh(&mut self) -> HubSnapshot {
        self.pump_codex();
        self.reap_exited_acp_capabilities();
        let now_i = Instant::now();
        self.run_discovery(now_i);
        self.build_agents(now_secs());
        // Merge coordinator: detect overlapping file edits, pause shared-workspace later
        // writers, and record merge risks for isolated worktrees.
        self.update_conflicts();
        self.build_agents(now_secs());
        self.flush_queues(Instant::now());
        self.process_directives(Instant::now());
        if self.force_scan {
            self.pump_codex();
            self.run_discovery(Instant::now());
        }
        // Sends/nudges may have spawned or changed state; refresh summaries (and conflicts
        // only on the next refresh so a just-sent turn is not interrupted immediately).
        self.build_agents(now_secs());
        self.sync_team_board();
        self.sync_bus();
        self.auto_nudge_team_inbox();
        self.snapshot.clone()
    }

    /// Publish the current agent roster to each agent workspace's shared Team
    /// board (best effort; every error is ignored so refresh never fails on it).
    /// Unchanged agents are skipped via [`Hub::team_seen`] fingerprints.
    fn sync_team_board(&mut self) {
        let agents = self.agents.clone();
        let tea_home = self.paths.tea_home.clone();
        for agent in &agents {
            let Some(ws) = agent.workspace.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(PathBuf::from) else {
                continue;
            };
            let member_id = if agent.key.contains(':') { agent.key.clone() } else { format!("{}:{}", agent.provider.as_str(), agent.native_id) };
            let state = agent.canonical_state();
            let fingerprint = format!(
                "{state:?}|{:?}|{}|{}|{:?}|{:?}|{}",
                agent.status,
                agent.last_assistant,
                agent.title,
                agent.worktree,
                agent.conflict_note,
                agent.model.as_deref().unwrap_or("")
            );
            if self.team_seen.get(&member_id).map(String::as_str) == Some(fingerprint.as_str()) {
                continue;
            }
            self.team_seen.insert(member_id.clone(), fingerprint);
            let board = tea_team::Board::discover(&ws, &tea_home);
            let branch = agent.worktree.as_ref().map(|w| w.branch.clone()).filter(|b| !b.is_empty());
            let worktree = agent.worktree.as_ref().map(|w| w.path.clone()).filter(|p| !p.is_empty());
            // Best effort: a read-only or vanished workspace must never fail refresh.
            let _ = board.join_member(&tea_team::MemberJoin {
                member_id: member_id.clone(),
                vendor: agent.provider.as_str().to_string(),
                name: agent.display_title(),
                attached: true,
                session_key: Some(agent.key.clone()),
                session_id: Some(agent.native_id.clone()),
                cwd: Some(ws.display().to_string()),
                branch,
                worktree,
            });
            // Canonical projection: paused -> Blocked, WaitingInput -> WaitingApproval,
            // Failed -> Blocked, Stopped/Unknown -> Offline (see `From<AgentState> for MemberStatus`).
            let status = Some(tea_team::MemberStatus::from(state));
            let context_summary = if agent.last_assistant.trim().is_empty() { None } else { Some(Some(truncate_chars(&agent.last_assistant, 2000))) };
            let note = agent.conflict_note.clone().map(Some);
            let patch = tea_team::MemberPatch { status, context_summary, note, ..Default::default() };
            let _ = board.update_member(&member_id, &patch);
        }
    }

    /// Publish every discovered agent (Tea, Claude Code, Codex, ACP) to its
    /// workspace's interop bus and append the new normalized timeline entries
    /// of external agents (Claude / Codex / ACP) as transcript deltas (best
    /// effort; every error is ignored so refresh never fails on it).
    ///
    /// Tea peers discovered from disk publish state only — the Tea kernel
    /// publishes their transcripts itself. Once the kernel has published a
    /// `tea:<session>` peer, the hub is not a writer for it: its richer state
    /// (tasks, progress, usage, operation) is left untouched and only Tea
    /// sessions without a bus entry get a minimal hub-published state.
    /// `bus_transcript_seen` remembers how many timeline entries were already
    /// appended per agent so each refresh only appends the delta (at most the
    /// last [`MAX_BUS_TRANSCRIPT_PER_REFRESH`] entries per refresh).
    ///
    /// After syncing, every unique agent workspace is swept with
    /// [`tea_bus::Bus::expire_stale`] so peers that stopped reporting (crashed
    /// agents) go offline instead of staying "online working" forever.
    fn sync_bus(&mut self) {
        let agents = self.agents.clone();
        let tea_home = self.paths.tea_home.clone();
        let mut workspaces: BTreeSet<PathBuf> = BTreeSet::new();
        for agent in &agents {
            let Some(ws) = agent.workspace.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(PathBuf::from) else {
                continue;
            };
            workspaces.insert(ws.clone());
            let peer = agent.key.clone();
            let bus = tea_bus::Bus::discover(&ws, &tea_home);
            // Single writer: the Tea kernel owns its bus peer once it exists.
            if agent.provider == Provider::Tea && bus.peer(&peer).is_some() {
                continue;
            }
            let provider = peer
                .split_once(':')
                .map(|(prefix, _)| prefix.trim().to_string())
                .filter(|prefix| !prefix.is_empty())
                .unwrap_or_else(|| agent.provider.as_str().to_string());
            // Canonical projection: a conflict-paused agent publishes `Paused`
            // (even when its coarse status is still Working); `Unknown` maps to
            // `Offline` and is never published as an online idle peer.
            let state = agent.canonical_state();
            let status = bus_status_for(agent);
            let current_task = bus_current_task(agent);
            let mut entries: Vec<tea_bus::TranscriptEntry> = Vec::new();
            let mut operation: Option<tea_bus::Operation> = None;
            let mut new_seen: Option<usize> = None;
            // Non-Tea agents need their timeline for transcript deltas; Tea
            // agents only need it when working (to derive the current operation).
            if agent.provider != Provider::Tea || state == AgentState::Working {
                let timeline = self.timeline_for(agent, MAX_TIMELINE_EVENTS);
                if state == AgentState::Working {
                    operation = bus_operation_from_timeline(&timeline);
                }
                if agent.provider != Provider::Tea {
                    let seen = self.bus_transcript_seen.get(&peer).copied().unwrap_or(0);
                    // If the timeline shrank (session reset / rewritten file)
                    // start over from the current window.
                    let start = seen.min(timeline.events.len());
                    let mut mapped: Vec<tea_bus::TranscriptEntry> = timeline.events[start..].iter().map(bus_transcript_entry).collect();
                    if mapped.len() > MAX_BUS_TRANSCRIPT_PER_REFRESH {
                        let drop_n = mapped.len() - MAX_BUS_TRANSCRIPT_PER_REFRESH;
                        mapped.drain(..drop_n);
                    }
                    entries = mapped;
                    new_seen = Some(timeline.events.len());
                }
            }
            let state = tea_bus::PeerState {
                peer: peer.clone(),
                provider,
                name: agent.display_title(),
                status,
                current_task,
                operation,
                updated_ms: now_ms() as u64,
                ..Default::default()
            };
            if !entries.is_empty() {
                let _ = bus.append_transcript(&peer, &entries);
            }
            let _ = bus.publish_state(&state);
            if let Some(seen) = new_seen {
                self.bus_transcript_seen.insert(peer, seen);
            }
        }
        // Expire peers whose lease lapsed (one sweep per workspace). Tea peers
        // are owned and published by the Tea kernel itself (it has no periodic
        // heartbeat while idle), so the hub only expires the external agents it
        // tracks; expiring tea peers would report an idle live session as offline.
        let now = now_ms() as u64;
        for ws in &workspaces {
            let bus = tea_bus::Bus::discover(ws, &tea_home);
            let _ = bus.expire_stale_except(now, tea_bus::DEFAULT_LEASE_MS, |p| p.provider == "tea");
        }
    }

    /// Deliver unread Team-board messages addressed to managed live agents by
    /// queueing a `[team] ...` follow-up through the normal send path
    /// (`[team] auto_nudge = true` by default; best effort, errors ignored).
    /// The member's read cursor advances only when the send succeeded.
    fn auto_nudge_team_inbox(&mut self) {
        let agents = self.agents.clone();
        let tea_home = self.paths.tea_home.clone();
        for agent in &agents {
            if !agent.managed || !agent.live {
                continue;
            }
            let Some(ws) = agent.workspace.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(PathBuf::from) else {
                continue;
            };
            if !tea_config::load_effective_in(&ws, &tea_home).config.team.auto_nudge {
                continue;
            }
            let member_id = if agent.key.contains(':') { agent.key.clone() } else { format!("{}:{}", agent.provider.as_str(), agent.native_id) };
            let board = tea_team::Board::discover(&ws, &tea_home);
            let Ok(msgs) = board.inbox(&member_id, None) else {
                continue;
            };
            if msgs.is_empty() {
                continue;
            }
            let mut text = String::from("[team] Unread messages from the shared Team board (reply with team_message_send; check team_status/team_inbox):");
            let mut last_seq = 0u64;
            for m in msgs.iter().take(5) {
                text.push_str(&format!("\n- from {}: {}", m.from, truncate_chars(&m.text, 240)));
                last_seq = last_seq.max(m.seq);
            }
            if msgs.len() > 5 {
                text.push_str(&format!("\n(+{} more)", msgs.len() - 5));
            }
            if self.send(&agent.key, &text, false).is_ok() {
                let _ = board.mark_read(&member_id, last_seq);
            }
        }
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
                        self.drop_codex_capabilities();
                        self.codex_force_isolated = true;
                        attempt += 1;
                        continue;
                    }
                    let alive = self.codex.as_mut().map(|rt| rt.is_alive()).unwrap_or(false);
                    if !alive {
                        self.codex = None;
                        self.drop_codex_capabilities();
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
        if let Some(p) = self.paused.get(key) {
            return Err(format!(
                "Agent {key} is paused because of a file conflict on `{}` with {}; resolve the overlap and run `te agents resume {key}` first.",
                p.path, p.other
            ));
        }
        let outcome = match agent.provider {
            Provider::Claude => self.send_claude(&agent, text, force),
            Provider::Codex => self.send_codex(&agent, text),
            Provider::Acp => self.send_acp(&agent, text),
            Provider::Tea => Err("Tea sessions are answered in Tea Chats; open this session there (or use `te rpc`).".into()),
        }?;
        // A copy goes on in the same folder, and its changes are the ones to merge.
        if outcome.key != key {
            if let Some(worktree) = self.worktrees.remove(key) {
                self.worktrees.insert(outcome.key.clone(), worktree);
                self.save_state();
            }
        }
        Ok(outcome)
    }

    // ------------------------------------------------------------------ capabilities

    fn pending_capability_key(&mut self, kind: &str) -> String {
        self.capability_seq += 1;
        format!("pending:{kind}:{}", self.capability_seq)
    }

    fn capability_warn(&mut self, msg: String) {
        self.capability_warning = Some(msg.clone());
        self.emit(HubEvent::Toast { level: "warning".into(), text: msg });
    }

    /// Build a capability bundle for `key` (best effort: a failure records a
    /// warning instead of blocking the agent session).
    fn build_capability(&mut self, key: &str, workspace: &Path) -> Option<CapabilityBundle> {
        match CapabilityBundle::build(&self.paths, key, workspace) {
            Ok(bundle) => {
                let warnings: Vec<String> = bundle.warnings().to_vec();
                for w in warnings {
                    self.emit(HubEvent::Toast { level: "warning".into(), text: format!("Harness capability injection: {w}") });
                }
                Some(bundle)
            }
            Err(e) => {
                self.capability_warn(format!("Harness capability injection unavailable: {e}"));
                None
            }
        }
    }

    /// Create + store a bundle under `key`. For Claude sessions also materialise
    /// the temp `--mcp-config` / `--settings` / `--plugin-dir` payloads and return
    /// the flag set to pass.
    fn install_capability(&mut self, key: &str, workspace: &Path, for_claude: bool) -> Option<ClaudeInjection> {
        let mut bundle = self.build_capability(key, workspace)?;
        let injection = if for_claude {
            match bundle.claude_injection() {
                Ok(inj) => Some(inj),
                Err(e) => {
                    self.capability_warn(format!("Harness capability injection unavailable: {e}"));
                    None
                }
            }
        } else {
            None
        };
        self.capabilities.insert(key.to_string(), bundle);
        injection
    }

    /// Refresh an existing bundle in place (capability changes apply on the next
    /// start/wake/resume) and return its Claude injection flags.
    fn refresh_capability_for_claude(&mut self, key: &str) -> Option<ClaudeInjection> {
        let mut bundle = self.capabilities.remove(key)?;
        let result = bundle.claude_injection();
        let injection = match result {
            Ok(inj) => Some(inj),
            Err(e) => {
                self.capability_warn(format!("Harness capability injection unavailable: {e}"));
                None
            }
        };
        self.capabilities.insert(key.to_string(), bundle);
        injection
    }

    /// Move a bundle from a temporary key to the resolved native session key.
    fn rebind_capability(&mut self, from: &str, to: &str) {
        if from == to {
            return;
        }
        if let Some(mut bundle) = self.capabilities.remove(from) {
            if let Err(e) = bundle.rebind(to) {
                self.capability_warn(format!("Harness capability injection metadata refresh failed: {e}"));
            }
            if let Some(old) = self.capabilities.insert(to.to_string(), bundle) {
                drop(old);
            }
        }
    }

    /// Ensure a Codex thread bundle exists for `key` (refreshed from current
    /// effective config) and return its per-thread `config` overrides. `None` when
    /// nothing (no Tea MCP server, no bridge) can be injected.
    fn ensure_codex_capability(&mut self, key: &str, workspace: &Path) -> Option<Value> {
        if !self.capabilities.contains_key(key) {
            let ws = if workspace.is_dir() { workspace.to_path_buf() } else { std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")) };
            if let Some(bundle) = self.build_capability(key, &ws) {
                self.capabilities.insert(key.to_string(), bundle);
            }
        }
        let cfg = {
            let bundle = self.capabilities.get_mut(key)?;
            let _ = bundle.refresh();
            bundle.codex_thread_config()
        };
        if cfg.as_object().map(|o| o.is_empty()).unwrap_or(true) {
            None
        } else {
            Some(cfg)
        }
    }

    /// Drop all Codex bundles (threads vanish with the app-server process).
    fn drop_codex_capabilities(&mut self) {
        let keys: Vec<String> = self.capabilities.keys().filter(|k| k.starts_with("codex:") || k.starts_with("pending:codex")).cloned().collect();
        for k in keys {
            self.capabilities.remove(&k);
        }
    }

    /// Release capability temp dirs of ACP sessions whose worker thread has exited.
    fn reap_exited_acp_capabilities(&mut self) {
        let mut exited: Vec<String> = Vec::new();
        for (key, handle) in &self.acp {
            if !key.starts_with("acp:") {
                continue;
            }
            let active = handle.state.lock().unwrap_or_else(|e| e.into_inner()).active;
            if !active && self.capabilities.contains_key(key) {
                exited.push(key.clone());
            }
        }
        for k in exited {
            self.capabilities.remove(&k);
        }
    }

    /// Description of the capabilities currently injected into a managed session.
    pub fn capability_info(&self, key: &str) -> Option<CapabilityInfo> {
        self.capabilities.get(key).map(|b| b.info())
    }

    /// All currently active session capability injections.
    pub fn capability_infos(&self) -> Vec<CapabilityInfo> {
        let mut out: Vec<CapabilityInfo> = self.capabilities.values().map(|b| b.info()).collect();
        out.sort_by(|a, b| a.session_key.cmp(&b.session_key));
        out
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
            worktree: None,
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

    fn default_capability_workspace(&self) -> PathBuf {
        std::env::current_dir().unwrap_or_else(|_| self.paths.tea_home.clone())
    }

    fn send_claude(&mut self, agent: &AgentSummary, text: &str, force: bool) -> Result<SendOutcome, String> {
        let key = agent.key.clone();
        let sid = agent.native_id.clone();
        let live = self.claude_live.iter().find(|l| l.session_id == sid).cloned();
        let is_bg = live.as_ref().map(|l| l.is_background()).unwrap_or(false) || self.managed_bg.contains_key(&key);
        let workspace = agent.workspace.clone().map(PathBuf::from);
        let caps_workspace = workspace.clone().filter(|p| p.is_dir());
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
                    worktree: None,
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
            // A bundle created when the session was first started/adopted keeps its
            // temp `--mcp-config` / `--settings` / `--plugin-dir` files alive across
            // wakes; waking without flags makes Claude reuse its saved options and
            // keep the same session id. Refresh the files in place so capability
            // changes apply to this turn. Only when no bundle exists yet (session
            // from an older Tea run, after an explicit stop, ...) do we create one
            // and pass injection flags — Claude may then start a copy, handled below.
            let injection = if self.capabilities.contains_key(&key) {
                let _ = self.refresh_capability_for_claude(&key);
                None
            } else {
                let ws = caps_workspace.clone().unwrap_or_else(|| self.default_capability_workspace());
                self.install_capability(&key, &ws, true)
            };
            let res = match self.claude.wake_existing_with_injection(&sid, text, workspace.as_deref(), injection.as_ref()) {
                Ok(r) => r,
                Err(e) => {
                    if injection.is_some() {
                        self.capabilities.remove(&key);
                    }
                    return Err(e);
                }
            };
            let (final_sid, final_short) = self.resolve_claude_background(&sid, &res, 10)?;
            let forked = final_sid != sid;
            let new_key = format!("claude:{final_sid}");
            self.rebind_capability(&key, &new_key);
            return Ok(SendOutcome {
                key: new_key,
                provider: Provider::Claude,
                queued: false,
                forked,
                short_id: Some(final_short),
                worktree: None,
                message: if forked {
                    "Claude started a copy; Tea continues in the copy.".into()
                } else {
                    "Message sent to the Claude background session.".into()
                },
            });
        }
        // External interactive session (Claude copies automatically while running) or a
        // closed history session. Injection flags are passed so the Tea-controlled
        // session (or its copy) receives the harness capabilities; a running original
        // process is never touched. Without an existing bundle the injectable config
        // (MCP + bridge + hooks + plugin overlay) may make Claude create a copy, which
        // Tea adopts as the managed continuation.
        let pending = if self.capabilities.contains_key(&key) { None } else { Some(self.pending_capability_key("claude-adopt")) };
        let bundle_key = pending.clone().unwrap_or_else(|| key.clone());
        let ws = caps_workspace.clone().unwrap_or_else(|| self.default_capability_workspace());
        let injection = if pending.is_some() { self.install_capability(&bundle_key, &ws, true) } else { self.refresh_capability_for_claude(&bundle_key) };
        let res = match self.claude.adopt_with_injection(&sid, text, workspace.as_deref(), None, None, false, injection.as_ref()) {
            Ok(r) => r,
            Err(e) => {
                if pending.is_some() {
                    self.capabilities.remove(&bundle_key);
                }
                return Err(e);
            }
        };
        let (final_sid, final_short) = self.resolve_claude_background(&sid, &res, 10)?;
        let forked = final_sid != sid;
        let new_key = format!("claude:{final_sid}");
        self.rebind_capability(&bundle_key, &new_key);
        let message = if forked {
            "Claude started a managed copy carrying the harness capabilities; Tea now controls the copy (the original is untouched).".into()
        } else {
            "Session resumed in the background under the same id with harness capabilities.".into()
        };
        Ok(SendOutcome { key: new_key, provider: Provider::Claude, queued: false, forked, short_id: Some(final_short), worktree: None, message })
    }

    fn send_codex(&mut self, agent: &AgentSummary, text: &str) -> Result<SendOutcome, String> {
        let requested_id = agent.native_id.clone();
        let owned = self.managed_codex.contains(&requested_id) || self.runtime_threads.get(&requested_id).map(|t| t.owned).unwrap_or(false);
        self.ensure_codex()?;
        let mut forked = false;
        let mut thread_id = requested_id.clone();
        if !owned {
            let rollout_path = agent.transcript_path.clone().or_else(|| self.find_codex_rollout(&requested_id));
            // Fork into a Tea-managed copy with session-scoped Tea MCP + bridge config
            // overrides. The external original thread/process is untouched
            // (non-interrupting takeover).
            let pending = self.pending_capability_key("codex-fork");
            let caps_ws = agent.workspace.clone().map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| self.default_capability_workspace());
            let caps = self.ensure_codex_capability(&pending, &caps_ws);
            let mut fork_params = json!({"threadId": requested_id, "excludeTurns": true});
            if let Some(path) = &rollout_path {
                fork_params["path"] = json!(path.to_string_lossy());
            }
            if let Some(cfg) = caps {
                fork_params["config"] = cfg;
            }
            let result = match self.codex_request("thread/fork", fork_params, CODEX_OP_TIMEOUT) {
                Ok(v) => v,
                Err(e) => {
                    self.capabilities.remove(&pending);
                    return Err(e);
                }
            };
            let parsed = codex::thread_from_result(&result);
            if parsed.is_none() {
                self.capabilities.remove(&pending);
            }
            let (new_id, cwd, path) = parsed.ok_or_else(|| "codex thread/fork returned no thread".to_string())?;
            thread_id = new_id;
            forked = true;
            self.rebind_capability(&pending, &format!("codex:{thread_id}"));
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
            // Cold resume of an owned thread: pass the per-thread capability config again
            // (Codex ignores `config` on a thread that is currently loaded/running).
            let caps_key = format!("codex:{thread_id}");
            let caps_ws = agent.workspace.clone().map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| self.default_capability_workspace());
            let caps = self.ensure_codex_capability(&caps_key, &caps_ws);
            let mut resume_params = json!({"threadId": thread_id, "excludeTurns": true});
            if let Some(path) = &rollout_path {
                resume_params["path"] = json!(path.to_string_lossy());
            }
            if let Some(cfg) = caps {
                resume_params["config"] = cfg;
            }
            let result = self.codex_request("thread/resume", resume_params, CODEX_OP_TIMEOUT)?;
            let (rid, cwd, path) = codex::thread_from_result(&result).ok_or_else(|| "codex thread/resume returned no thread".to_string())?;
            thread_id = rid;
            self.rebind_capability(&caps_key, &format!("codex:{thread_id}"));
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
            worktree: None,
            message: if forked {
                "External Codex session forked; Tea now controls the copy (the original is untouched).".into()
            } else {
                "Sent to the Codex thread.".into()
            },
        })
    }

    // ------------------------------------------------------------------ spawn / interrupt / stop

    fn next_worktree_id(&mut self) -> String {
        self.worktree_seq = self.worktree_seq.wrapping_add(1);
        let x = (now_ms() as u64) ^ ((std::process::id() as u64) << 17) ^ self.worktree_seq.wrapping_mul(0x9e37_79b9);
        format!("{:08x}", (x as u32) ^ ((x >> 32) as u32))
    }

    /// Spawn a new agent. In a git repository with at least one commit the new agent gets
    /// its own worktree (`.tea/worktrees/agents/<id>`, branch `tea/agent-<id>`) unless
    /// isolation is disabled (`isolate: Some(false)` or `TEA_AGENT_ISOLATE=0`).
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
        let supported = worktree::worktree_supported(&cwd_path);
        let env_disabled = std::env::var("TEA_AGENT_ISOLATE").map(|v| v.trim() == "0").unwrap_or(false);
        let isolate = match req.isolate {
            Some(true) => {
                if !supported {
                    return Err("worktree isolation requires a git repository with at least one commit".into());
                }
                true
            }
            Some(false) => false,
            None => supported && !env_disabled,
        };
        let prepared: Option<worktree::CreatedWorktree> = if isolate {
            let mut last_err = String::new();
            let mut created = None;
            for _ in 0..5 {
                let id = self.next_worktree_id();
                match worktree::create_worktree(&cwd_path, &id) {
                    Ok(w) => {
                        created = Some(w);
                        break;
                    }
                    Err(e) => {
                        let retry = e.contains("already exists");
                        last_err = e;
                        if !retry {
                            break;
                        }
                    }
                }
            }
            match created {
                Some(w) => Some(w),
                None => return Err(format!("could not create isolated git worktree: {last_err}")),
            }
        } else {
            None
        };
        // The agent works where the user is, which need not be the top of the repository.
        let folder = if prepared.is_some() { worktree::folder_in_repo(&cwd_path).unwrap_or_default() } else { String::new() };
        let effective_cwd = match &prepared {
            Some(w) if folder.is_empty() => w.path.clone(),
            Some(w) => w.path.join(folder),
            None => cwd_path.clone(),
        };
        // Git knows no empty folders. If this fails, so does the start, with the same reason.
        let _ = std::fs::create_dir_all(&effective_cwd);
        // Claude Code keys linked-worktree trust on the main checkout root; record it so a
        // freshly created Tea worktree does not stall on an interactive trust prompt.
        let mut trust_note: Option<String> = None;
        if let Some(w) = &prepared {
            if req.provider == Provider::Claude {
                match crate::claude::grant_claude_workspace_trust(&self.paths, &w.repo_root) {
                    Ok(true) => trust_note = Some(format!("Claude workspace trust recorded for {}.", w.repo_root.display())),
                    Ok(false) => {}
                    Err(_) => {} // best effort: Claude may already trust it, or will ask the user
                }
            }
        }
        let result = self.spawn_with_provider(&req, &effective_cwd, &prompt);
        match result {
            Ok(mut out) => {
                if let Some(w) = prepared {
                    let info = WorktreeInfo {
                        id: w.worktree_id.clone(),
                        repo_root: w.repo_root.to_string_lossy().to_string(),
                        path: w.path.to_string_lossy().to_string(),
                        branch: w.branch.clone(),
                        base_ref: w.base_ref.clone(),
                        created_at: now_secs(),
                    };
                    out.message.push_str(&format!(" Isolated git worktree: {} (branch {}).", w.path.display(), w.branch));
                    if let Some(note) = &trust_note {
                        out.message.push_str(&format!(" {note}"));
                    }
                    out.worktree = Some(info.clone());
                    self.worktrees.insert(out.key.clone(), info);
                    self.save_state();
                    self.force_scan = true;
                }
                Ok(out)
            }
            Err(e) => {
                if let Some(w) = prepared {
                    let _ = worktree::remove_worktree(&w.repo_root, &w.path, &w.branch, true, true);
                }
                Err(e)
            }
        }
    }

    fn spawn_with_provider(&mut self, req: &SpawnRequest, cwd_path: &Path, prompt: &str) -> Result<SendOutcome, String> {
        let model = req.model.clone().map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
        let permission = req.permission.clone().map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
        let cwd_str = cwd_path.to_string_lossy().to_string();
        match req.provider {
            Provider::Claude => {
                let pending = self.pending_capability_key("claude");
                let injection = self.install_capability(&pending, cwd_path, true);
                let res = match self.claude.start_new_with_injection(prompt, cwd_path, model.as_deref(), permission.as_deref(), injection.as_ref()) {
                    Ok(r) => r,
                    Err(e) => {
                        self.capabilities.remove(&pending);
                        return Err(e);
                    }
                };
                let (sid, short) = match self.resolve_claude_background("", &res, 12) {
                    Ok(v) => v,
                    Err(e) => {
                        self.capabilities.remove(&pending);
                        return Err(e);
                    }
                };
                let key = format!("claude:{sid}");
                self.rebind_capability(&pending, &key);
                Ok(SendOutcome {
                    key,
                    provider: Provider::Claude,
                    queued: false,
                    forked: false,
                    short_id: Some(short),
                    worktree: None,
                    message: "Claude Code background session started.".into(),
                })
            }
            Provider::Codex => {
                let pending = self.pending_capability_key("codex");
                let caps = self.ensure_codex_capability(&pending, cwd_path);
                let mut params = json!({"cwd": cwd_str.clone()});
                if let Some(m) = &model {
                    params["model"] = json!(m);
                }
                if let Some(cfg) = caps {
                    params["config"] = cfg;
                }
                let result = match self.codex_request("thread/start", params, CODEX_OP_TIMEOUT) {
                    Ok(v) => v,
                    Err(e) => {
                        self.capabilities.remove(&pending);
                        return Err(e);
                    }
                };
                let parsed = codex::thread_from_result(&result);
                if parsed.is_none() {
                    self.capabilities.remove(&pending);
                }
                let (tid, cwd2, path) = parsed.ok_or_else(|| "codex thread/start returned no thread".to_string())?;
                self.rebind_capability(&pending, &format!("codex:{tid}"));
                self.managed_codex.insert(tid.clone());
                self.runtime_threads.insert(
                    tid.clone(),
                    RuntimeThread {
                        id: tid.clone(),
                        cwd: cwd2.or(Some(cwd_str)),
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
                Ok(SendOutcome {
                    key,
                    provider: Provider::Codex,
                    queued: false,
                    forked: false,
                    short_id: None,
                    worktree: None,
                    message: "Codex thread started.".into(),
                })
            }
            Provider::Acp => {
                let agent_id = req
                    .agent_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "ACP spawn requires an agent id (for example gemini, opencode, goose).".to_string())?
                    .to_string();
                // Build the session-scoped MCP server list (Tea MCP + bridge) before
                // `session/new`; the ACP agent starts/stops those stdio children itself.
                let pending = self.pending_capability_key("acp");
                let bundle = self.build_capability(&pending, cwd_path);
                let mcp_servers = bundle.as_ref().map(|b| b.acp_mcp_servers()).unwrap_or_default();
                if let Some(b) = bundle {
                    self.capabilities.insert(pending.clone(), b);
                }
                let handle = match spawn_acp_session_with_servers(&agent_id, cwd_path, Some(prompt.to_string()), mcp_servers) {
                    Ok(h) => h,
                    Err(e) => {
                        self.capabilities.remove(&pending);
                        return Err(e);
                    }
                };
                let key = handle.key.clone();
                self.rebind_capability(&pending, &key);
                self.acp.insert(key.clone(), handle);
                self.force_scan = true;
                Ok(SendOutcome {
                    key,
                    provider: Provider::Acp,
                    queued: false,
                    forked: false,
                    short_id: None,
                    worktree: None,
                    message: format!("ACP agent {agent_id} started."),
                })
            }
            Provider::Tea => Err("Tea sessions are started from Tea Chats; choose Claude Code, Codex or an ACP agent here.".into()),
        }
    }

    fn require_worktree(&mut self, key: &str) -> Result<(AgentSummary, WorktreeInfo), String> {
        if !self.agents.iter().any(|a| a.key == key) {
            self.refresh();
        }
        let agent = self.agents.iter().find(|a| a.key == key).cloned().ok_or_else(|| format!("unknown agent: {key}"))?;
        let wt = self
            .worktrees
            .get(key)
            .cloned()
            .ok_or_else(|| format!("Agent {key} has no isolated worktree (it was not spawned with isolation, or its worktree was cleaned up)."))?;
        Ok((agent, wt))
    }

    /// Base commit for showing/applying an agent's own delta: the merge-base of its branch
    /// and the current main HEAD, so commits synced from main are not attributed to the agent.
    fn wt_delta_base(wt: &WorktreeInfo) -> String {
        worktree::agent_delta_base(Path::new(&wt.path), Path::new(&wt.repo_root), &wt.base_ref)
    }

    /// Unified diff of an isolated agent's worktree against its base (its own changes only).
    pub fn agent_diff(&mut self, key: &str) -> Result<String, String> {
        let (_agent, wt) = self.require_worktree(key)?;
        let path = PathBuf::from(&wt.path);
        if !path.is_dir() {
            return Err(format!("agent worktree does not exist: {}", wt.path));
        }
        let base = Self::wt_delta_base(&wt);
        worktree::diff_worktree(&path, &base)
    }

    /// Apply the complete worktree delta to the clean main workspace (unstaged, checked
    /// first). Refuses while the agent is still busy or when the main workspace is dirty.
    pub fn agent_apply(&mut self, key: &str) -> Result<String, String> {
        let (agent, wt) = self.require_worktree(key)?;
        if agent.status.is_occupied() {
            return Err("Agent is still working; wait for it to finish, stop it, or interrupt before applying its worktree.".into());
        }
        let repo = PathBuf::from(&wt.repo_root);
        let path = PathBuf::from(&wt.path);
        let base = Self::wt_delta_base(&wt);
        worktree::apply_worktree(&repo, &path, &base)?;
        self.force_scan = true;
        let msg = format!("Applied worktree {} ({}) to {}; changes are unstaged in the main workspace.", wt.id, wt.branch, wt.repo_root);
        self.emit(HubEvent::Toast { level: "success".into(), text: msg.clone() });
        Ok(msg)
    }

    /// CI-verified merge (Orca-style worktree → checks → land): the patch is replayed in a
    /// temporary detached integration worktree, `checks` run there, and only when every
    /// check passes and the main workspace is still clean is the same patch applied to the
    /// main workspace. A failing check or conflict leaves the main workspace untouched.
    /// With `commit`, the merged paths are staged and committed on the current branch.
    pub fn agent_merge(&mut self, key: &str, checks: &[String], commit: bool, timeout_secs: u64) -> Result<worktree::MergeOutcome, String> {
        self.merge_one(key, checks, commit, timeout_secs).map_err(|failure| failure.message)
    }

    pub(crate) fn merge_one(
        &mut self,
        key: &str,
        checks: &[String],
        commit: bool,
        timeout_secs: u64,
    ) -> Result<worktree::MergeOutcome, worktree::MergeFailure> {
        let (agent, wt) = self.require_worktree(key)?;
        if agent.status.is_occupied() {
            return Err("Agent is still working; wait for it to finish, stop it, or interrupt before merging its worktree.".into());
        }
        let integration_id = format!("merge_{}", self.next_worktree_id());
        let timeout = Duration::from_secs(timeout_secs.clamp(1, 3600));
        let outcome =
            worktree::merge_worktree(Path::new(&wt.repo_root), Path::new(&wt.path), &wt.branch, &wt.base_ref, checks, commit, timeout, &integration_id)?;
        self.force_scan = true;
        let msg = if commit {
            format!(
                "Merged {} ({}) into {} and committed ({} CI check(s) passed). Worktree kept for cleanup.",
                wt.id,
                wt.branch,
                wt.repo_root,
                outcome.checks.len()
            )
        } else {
            format!(
                "Merged {} ({}) into {} as unstaged changes ({} CI check(s) passed). Worktree kept for cleanup.",
                wt.id,
                wt.branch,
                wt.repo_root,
                outcome.checks.len()
            )
        };
        self.emit(HubEvent::Toast { level: "success".into(), text: msg });
        Ok(outcome)
    }

    /// GitHub-style "update branch": merge the current main HEAD into the agent's branch
    /// inside its worktree so newer commits are included and conflicts surface as normal
    /// conflict markers there (resolve + `git add`, then `te agents merge` again).
    pub fn agent_sync(&mut self, key: &str, abort: bool) -> Result<worktree::SyncOutcome, String> {
        let (agent, wt) = self.require_worktree(key)?;
        if agent.status.is_occupied() {
            return Err("Agent is still working; wait for it to finish, stop it, or interrupt before syncing its worktree with main.".into());
        }
        let outcome = worktree::sync_worktree_with_main(Path::new(&wt.path), Path::new(&wt.repo_root), &wt.branch, abort)?;
        self.force_scan = true;
        let level = if outcome.clean { "info" } else { "warning" };
        self.emit(HubEvent::Toast { level: level.into(), text: outcome.message.clone() });
        Ok(outcome)
    }

    /// Remove an agent's isolated worktree and branch (refuses dirty worktrees unless forced).
    pub fn agent_cleanup(&mut self, key: &str, force: bool) -> Result<String, String> {
        let (agent, wt) = self.require_worktree(key)?;
        if !force && agent.status.is_occupied() {
            return Err("Agent is still working; stop it first or pass force to clean up its worktree.".into());
        }
        let branch_deleted = worktree::remove_worktree(Path::new(&wt.repo_root), Path::new(&wt.path), &wt.branch, force, false)?;
        self.worktrees.remove(key);
        self.conflicts.retain(|_, c| !c.agents.contains(&key.to_string()));
        self.paused.remove(key);
        self.sync_paused_from_conflicts();
        self.save_state();
        self.force_scan = true;
        let msg = if branch_deleted {
            format!("Removed worktree {} ({}) and branch {}.", wt.path, wt.id, wt.branch)
        } else {
            format!("Removed worktree {} ({}); branch {} was kept because it has unmerged commits (merge it or delete it manually).", wt.path, wt.id, wt.branch)
        };
        self.emit(HubEvent::Toast { level: "info".into(), text: msg.clone() });
        Ok(msg)
    }

    /// Acknowledge a file-conflict pause and allow future prompts for this agent again.
    pub fn resume_agent(&mut self, key: &str) -> Result<String, String> {
        let Some(p) = self.paused.remove(key) else {
            return Ok(format!("Agent {key} is not paused."));
        };
        for c in self.conflicts.values_mut() {
            if c.later.as_deref() == Some(key) || c.agents.iter().any(|a| a == key) {
                c.paused = false;
            }
        }
        self.force_scan = true;
        let msg =
            format!("Resumed {key}; conflict on `{}` with {} acknowledged. Apply/merge or clean up the worktrees before sending new edits.", p.path, p.other);
        self.emit(HubEvent::Toast { level: "info".into(), text: msg.clone() });
        Ok(msg)
    }

    pub fn interrupt(&mut self, key: &str) -> Result<String, String> {
        if !self.agents.iter().any(|a| a.key == key) {
            self.refresh();
        }
        let agent = self.agents.iter().find(|a| a.key == key).cloned().ok_or_else(|| format!("unknown agent: {key}"))?;
        match agent.provider {
            Provider::Claude => self.stop_claude_and_release(&agent),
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

    /// Explicit `stop` / `interrupt` of a Claude session: stop the background
    /// process and release its injected capability files (the capabilities end
    /// with the session; a later wake creates a fresh bundle).
    fn stop_claude_and_release(&mut self, agent: &AgentSummary) -> Result<String, String> {
        let out = self.stop_claude(agent);
        if out.is_ok() {
            self.capabilities.remove(&agent.key);
        }
        out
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
            let caps_key = format!("codex:{tid}");
            let caps_ws = agent.workspace.clone().map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| self.default_capability_workspace());
            let caps = self.ensure_codex_capability(&caps_key, &caps_ws);
            let mut resume_params = json!({"threadId": tid, "excludeTurns": true});
            if let Some(path) = &rollout_path {
                resume_params["path"] = json!(path.to_string_lossy());
            }
            if let Some(cfg) = caps {
                resume_params["config"] = cfg;
            }
            let result = self.codex_request("thread/resume", resume_params, CODEX_OP_TIMEOUT)?;
            let (rid, cwd, path) = codex::thread_from_result(&result).ok_or_else(|| "codex thread/resume returned no thread".to_string())?;
            self.rebind_capability(&caps_key, &format!("codex:{rid}"));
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
        if self.paused.contains_key(key) {
            return Err(format!(
                "Agent {key} is paused because of a file conflict; resolve it and run `te agents resume {key}` before enabling auto-guidance."
            ));
        }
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
            if self.paused.contains_key(&key) {
                continue;
            }
            if !agent.capabilities.follow_up || agent.capabilities.fork_required {
                continue;
            }
            if agent.status.is_occupied() {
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
            if self.paused.contains_key(&key) {
                continue;
            }
            if !agent.capabilities.follow_up || agent.capabilities.fork_required {
                continue;
            }
            if agent.status.is_occupied() {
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

    // ------------------------------------------------------------------ merge coordinator

    /// Detect agents that modified the same repository/workspace path:
    /// - two agents sharing one working directory → pause the later writer (interrupt it
    ///   when Tea controls it) and notify;
    /// - isolated worktrees → record a merge-conflict risk (they never share files; the
    ///   conflict is resolved when applying the second worktree).
    fn update_conflicts(&mut self) {
        let now = now_secs();
        let agents = self.agents.clone();
        // (scope, relative path) → agent key → (isolated, first_touch_ts)
        let mut overlaps: BTreeMap<(String, String), BTreeMap<String, (bool, i64)>> = BTreeMap::new();
        for agent in &agents {
            if agent.provider == Provider::Tea {
                continue;
            }
            if let Some(wt) = self.worktrees.get(&agent.key) {
                let wt_path = PathBuf::from(&wt.path);
                if !wt_path.is_dir() {
                    continue;
                }
                let scope = normalize_scope(Path::new(&wt.repo_root));
                let touched = agent.started_at.unwrap_or(now);
                let base = Self::wt_delta_base(wt);
                for path in worktree::changed_paths(&wt_path, &base) {
                    overlaps.entry((scope.clone(), path)).or_default().entry(agent.key.clone()).or_insert((true, touched));
                }
                continue;
            }
            // Shared-workspace agents: infer written paths from write-like tool calls in
            // the timeline. Only live sessions participate in write-conflict pausing.
            if !agent.live {
                continue;
            }
            let Some(ws) = agent.workspace.clone() else { continue };
            let ws_path = PathBuf::from(&ws);
            let scope = normalize_scope(&ws_path);
            let timeline = self.timeline_for(agent, 240);
            let busy = agent.status.is_busy();
            let mut per_path: BTreeMap<String, i64> = BTreeMap::new();
            for ev in &timeline.events {
                if ev.kind != AgentEventKind::ToolCall {
                    continue;
                }
                let ts = ev.timestamp.unwrap_or(agent.updated_at.unwrap_or(now));
                if !busy && now.saturating_sub(ts) > 3600 {
                    continue;
                }
                for raw in write_paths_from_event(ev) {
                    if let Some(rel) = normalize_relative_path(&raw, &ws_path) {
                        per_path.entry(rel).and_modify(|t| *t = (*t).min(ts)).or_insert(ts);
                    }
                }
            }
            for (path, ts) in per_path {
                overlaps.entry((scope.clone(), path)).or_default().entry(agent.key.clone()).or_insert((false, ts));
            }
        }

        let existing = self.conflicts.clone();
        let mut next: BTreeMap<String, ConflictInfo> = BTreeMap::new();
        for ((scope, path), claims) in overlaps {
            if claims.len() < 2 {
                continue;
            }
            let mut list: Vec<(String, bool, i64)> = claims.into_iter().map(|(k, (iso, ts))| (k, iso, ts)).collect();
            list.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
            let mut involved: Vec<String> = list.iter().map(|c| c.0.clone()).collect();
            involved.sort();
            involved.dedup();
            let all_shared = list.iter().all(|c| !c.1);
            let kind = if all_shared { "shared_write" } else { "merge_risk" };
            let map_key = format!("{kind}|{scope}|{path}");
            let prev = existing.get(&map_key).cloned();
            if all_shared {
                let (later, _, _) = list.last().cloned().expect("at least two claims");
                let other = list.iter().filter(|c| c.0 != later).map(|c| c.0.clone()).collect::<Vec<_>>().join(", ");
                if self.conflict_policy == ConflictPolicy::Pause {
                    // Keep an existing entry for the same later writer (including an
                    // acknowledged paused=false from `te agents resume`), refreshing membership.
                    // A new later writer is a fresh conflict and gets paused.
                    if let Some(mut old) = prev.clone() {
                        if old.kind == "shared_write" && old.later.as_deref() == Some(later.as_str()) {
                            old.agents = involved;
                            next.insert(map_key, old);
                            continue;
                        }
                    }
                    let mut notes: Vec<String> = Vec::new();
                    if let Some(later_agent) = agents.iter().find(|a| a.key == later).cloned() {
                        if later_agent.status.is_busy() {
                            match later_agent.provider {
                                Provider::Claude => {
                                    if let Err(e) = self.stop_claude(&later_agent) {
                                        notes.push(format!("could not interrupt: {e}"));
                                    }
                                }
                                Provider::Codex => {
                                    if let Err(e) = self.interrupt_codex(&later_agent) {
                                        notes.push(format!("could not interrupt: {e}"));
                                    }
                                }
                                Provider::Acp => notes.push("ACP turns cannot be interrupted yet; its current turn may still write".into()),
                                Provider::Tea => {}
                            }
                        }
                    }
                    let mut message = format!(
                        "File conflict on `{path}`: {other} and {later} both modified it in the shared workspace. Paused {later} to prevent an overwrite; resolve the overlap, then run `te agents resume {later}`."
                    );
                    if !notes.is_empty() {
                        message.push_str(&format!(" ({})", notes.join("; ")));
                    }
                    next.insert(
                        map_key,
                        ConflictInfo {
                            path: path.clone(),
                            agents: involved,
                            kind: "shared_write".into(),
                            later: Some(later.clone()),
                            paused: true,
                            message: message.clone(),
                        },
                    );
                    self.emit(HubEvent::Toast { level: "warning".into(), text: message });
                } else {
                    // Default: inform only. Both agents keep working (the user may need both
                    // features); same-file edits in a shared directory are applied
                    // sequentially and should be reviewed/merged afterwards. Worktree
                    // isolation (the default for new agents in git repos) avoids this and
                    // lets `te agents merge` combine non-overlapping edits automatically.
                    let names = involved.join(", ");
                    let message = format!(
                        "Shared-file overlap on `{path}`: {names} both changed it in the shared workspace (later: {later}). Both continue; review and combine their changes when done, or use isolated worktrees (`te agents spawn` auto-isolates in git repos) so `te agents merge` can three-way merge them. Set TEA_AGENT_CONFLICT_POLICY=pause to pause the later writer automatically."
                    );
                    let changed = match &prev {
                        None => true,
                        Some(old) => old.kind != "shared_write" || old.later.as_deref() != Some(later.as_str()) || old.agents != involved,
                    };
                    next.insert(
                        map_key,
                        ConflictInfo {
                            path: path.clone(),
                            agents: involved,
                            kind: "shared_write".into(),
                            later: Some(later.clone()),
                            paused: false,
                            message: message.clone(),
                        },
                    );
                    if changed {
                        self.emit(HubEvent::Toast { level: "warning".into(), text: message });
                    }
                }
            } else {
                let names = list.iter().map(|c| c.0.clone()).collect::<Vec<_>>().join(" and ");
                let message = format!(
                    "Same-file change by {names} on `{path}` in isolated worktrees. Both continue safely; `te agents merge` now three-way merges each branch in turn, auto-combining non-overlapping edits and reporting conflicts without touching the main workspace."
                );
                let changed = match &prev {
                    None => true,
                    Some(old) => old.kind != "merge_risk" || old.agents != involved,
                };
                next.insert(
                    map_key,
                    ConflictInfo { path: path.clone(), agents: involved, kind: "merge_risk".into(), later: None, paused: false, message: message.clone() },
                );
                if changed {
                    self.emit(HubEvent::Toast { level: "warning".into(), text: message });
                }
            }
        }
        self.conflicts = next;
        self.sync_paused_from_conflicts();
    }

    /// Maintain `paused` from conflict entries; auto-resume agents whose overlap cleared.
    fn sync_paused_from_conflicts(&mut self) {
        let mut next: HashMap<String, PauseInfo> = HashMap::new();
        for c in self.conflicts.values() {
            if c.kind == "shared_write" && c.paused {
                if let Some(later) = &c.later {
                    let other = c.agents.iter().filter(|a| *a != later).cloned().collect::<Vec<_>>().join(", ");
                    next.entry(later.clone()).or_insert_with(|| PauseInfo { path: c.path.clone(), other });
                }
            }
        }
        let cleared: Vec<String> = self.paused.keys().filter(|k| !next.contains_key(*k)).cloned().collect();
        self.paused = next;
        for key in cleared {
            self.emit(HubEvent::Toast { level: "info".into(), text: format!("File conflict cleared; resumed {key}.") });
        }
    }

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
            HubCommand::Spawn { provider, agent_id, cwd, prompt, model, permission, isolate } => {
                let outcome = self.spawn(SpawnRequest { provider, agent_id, cwd, prompt, model, permission, isolate })?;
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
            HubCommand::AgentDiff { key } => {
                let diff = self.agent_diff(&key)?;
                self.emit(HubEvent::Diff { key, diff });
                Ok(())
            }
            HubCommand::AgentApply { key } => {
                self.agent_apply(&key)?;
                Ok(())
            }
            HubCommand::AgentMerge { key, checks, commit, timeout_secs } => {
                self.agent_merge(&key, &checks, commit, timeout_secs)?;
                Ok(())
            }
            HubCommand::AgentCleanup { key, force } => {
                self.agent_cleanup(&key, force)?;
                Ok(())
            }
            HubCommand::SyncAgent { key, abort } => {
                self.agent_sync(&key, abort)?;
                Ok(())
            }
            HubCommand::ResumeAgent { key } => {
                self.resume_agent(&key)?;
                Ok(())
            }
            HubCommand::Shutdown => {
                // Release every session-scoped capability bundle (temp config dirs).
                // Codex threads live inside our app-server child, so stop it as well;
                // Claude background daemon sessions persist but lose their injected
                // temp config, as designed (capabilities end with the managed session).
                self.capabilities.clear();
                if let Some(mut rt) = self.codex.take() {
                    rt.shutdown();
                }
                Ok(())
            }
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
        AgentStatus::Idle | AgentStatus::WaitingApproval | AgentStatus::WaitingInput | AgentStatus::Stopped | AgentStatus::Failed | AgentStatus::Offline => {
            AgentStatus::Offline
        }
    }
}

pub(crate) fn normalize_scope(path: &Path) -> String {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canon.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s).trim_end_matches('/').to_string();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

/// Normalize a path reported by an agent tool call to a workspace-relative slash path.
/// Returns None for paths outside the workspace or under `.tea/`.
fn normalize_relative_path(raw: &str, workspace: &Path) -> Option<String> {
    let raw = raw.trim().trim_matches('"').trim_matches('\'');
    if raw.is_empty() || raw.contains('\n') || raw.len() > 1024 {
        return None;
    }
    let p = Path::new(raw);
    let rel = if p.is_absolute() {
        let ws = normalize_scope(workspace);
        let target = normalize_scope(p);
        if target == ws {
            return None;
        }
        let prefix = format!("{ws}/");
        target.strip_prefix(&prefix)?.to_string()
    } else {
        let s = raw.replace('\\', "/");
        let s = s.trim_start_matches("./").to_string();
        if s.is_empty() || s == ".." || s.starts_with("../") {
            return None;
        }
        s
    };
    if rel.is_empty() || rel.starts_with(".tea/") {
        None
    } else {
        Some(rel)
    }
}

fn collect_paths_from_json(v: &Value, out: &mut Vec<String>, depth: usize) {
    if depth > 6 {
        return;
    }
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                match k.as_str() {
                    "path" | "file_path" | "filePath" | "notebook_path" | "target_file" | "filename" | "file" => {
                        if let Some(s) = val.as_str() {
                            if !s.trim().is_empty() {
                                out.push(s.to_string());
                            }
                        }
                    }
                    "changes" => {
                        if let Some(obj) = val.as_object() {
                            for p in obj.keys() {
                                out.push(p.clone());
                            }
                        }
                    }
                    _ => {}
                }
                collect_paths_from_json(val, out, depth + 1);
            }
        }
        Value::Array(arr) => {
            for x in arr {
                collect_paths_from_json(x, out, depth + 1);
            }
        }
        _ => {}
    }
}

/// Extract file paths a write-like tool call touched. Read-only tools (Read/Grep/Glob …)
/// are ignored via the title filter.
fn write_paths_from_event(ev: &AgentEvent) -> Vec<String> {
    let title = ev.title.clone().unwrap_or_default();
    let tl = title.to_ascii_lowercase();
    let write_like = ["write", "edit", "patch", "file change", "filechange", "create", "delete", "move", "rename", "notebook"].iter().any(|k| tl.contains(k));
    if !write_like {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    if let Some(detail) = ev.detail.as_deref() {
        if let Ok(v) = serde_json::from_str::<Value>(detail) {
            collect_paths_from_json(&v, &mut out, 0);
        }
        if tl.contains("file change") || tl.contains("filechange") || tl.contains("patch") {
            for line in detail.lines() {
                if let Some(idx) = line.rfind(" (") {
                    let p = line[..idx].trim();
                    if !p.is_empty() && (p.contains('/') || p.contains('\\') || p.contains('.')) {
                        out.push(p.to_string());
                    }
                }
            }
        }
    }
    if (tl.contains("file change") || tl.contains("filechange")) && out.is_empty() {
        for part in ev.text.split(',') {
            let p = part.trim();
            let p = p
                .strip_prefix("add ")
                .or_else(|| p.strip_prefix("update "))
                .or_else(|| p.strip_prefix("delete "))
                .or_else(|| p.strip_prefix("move "))
                .unwrap_or(p)
                .trim();
            if !p.is_empty() {
                out.push(p.to_string());
            }
        }
    }
    out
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

/// Map a hub agent summary to a bus peer status through the canonical
/// [`AgentState`] (`AgentStatus -> AgentState -> PeerStatus`).
///
/// A conflict-paused agent publishes `Paused` even when its coarse status is
/// still `Working`; `Unknown` maps to `Offline` so it never appears online;
/// `WaitingInput` keeps its own waiting status instead of being folded into
/// `WaitingApproval`.
fn bus_status_for(agent: &AgentSummary) -> tea_bus::PeerStatus {
    tea_bus::PeerStatus::from(agent.canonical_state())
}

/// Current task label for a bus peer derived from the agent summary (title,
/// falling back to the first line of the prompt preview).
fn bus_current_task(agent: &AgentSummary) -> Option<String> {
    let title = agent.title.trim();
    if !title.is_empty() {
        return Some(truncate_chars(title, 200));
    }
    let first = agent.preview.trim().lines().next().unwrap_or("").trim();
    if first.is_empty() {
        None
    } else {
        Some(truncate_chars(&collapse_ws(first), 200))
    }
}

/// Convert one normalized timeline event into a bus transcript entry: text is
/// capped at [`MAX_BUS_TRANSCRIPT_CHARS`]; tool_call / tool_result carry the
/// event title as the tool name; timestamps convert Unix seconds to
/// milliseconds (`0` when unknown, filled by the bus clock on append).
fn bus_transcript_entry(event: &AgentEvent) -> tea_bus::TranscriptEntry {
    let role = match event.kind {
        AgentEventKind::User => tea_bus::TranscriptRole::User,
        AgentEventKind::Assistant => tea_bus::TranscriptRole::Assistant,
        AgentEventKind::Reasoning => tea_bus::TranscriptRole::Reasoning,
        AgentEventKind::ToolCall => tea_bus::TranscriptRole::ToolCall,
        AgentEventKind::ToolResult => tea_bus::TranscriptRole::ToolResult,
        AgentEventKind::Approval | AgentEventKind::Notice | AgentEventKind::Error => tea_bus::TranscriptRole::Notice,
    };
    let tool = match event.kind {
        AgentEventKind::ToolCall | AgentEventKind::ToolResult => event.title.as_deref().map(str::trim).filter(|title| !title.is_empty()).map(str::to_string),
        _ => None,
    };
    let ts_ms = event.timestamp.filter(|ts| *ts > 0).map(|ts| (ts as u64).saturating_mul(1000)).unwrap_or(0);
    tea_bus::TranscriptEntry { role, tool, text: truncate_chars(&event.text, MAX_BUS_TRANSCRIPT_CHARS), ts_ms, ..Default::default() }
}

/// Operation for a working agent from the latest tool call in its normalized
/// timeline (`None` when there is no tool call).
fn bus_operation_from_timeline(timeline: &AgentTimeline) -> Option<tea_bus::Operation> {
    let event = timeline.events.iter().rev().find(|event| event.kind == AgentEventKind::ToolCall)?;
    let tool = event.title.as_deref().map(str::trim).filter(|title| !title.is_empty()).unwrap_or("tool").to_string();
    let summary = truncate_chars(&collapse_ws(&event.text), 200);
    let since_ms = event.timestamp.filter(|ts| *ts > 0).map(|ts| (ts as u64).saturating_mul(1000)).unwrap_or(0);
    Some(tea_bus::Operation { tool, summary, resource: None, since_ms })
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

    /// Seed a bus log with one exact `peer/state` event (plus `bus/created`),
    /// so lease-expiry tests do not have to wait for time to pass.
    fn seed_bus_peer(bus: &tea_bus::Bus, state: &tea_bus::PeerState) {
        let created = serde_json::json!({"seq": 1, "ts": "2026-01-01T00:00:00Z", "actor": "bus", "kind": "bus/created", "data": {"version": 1}});
        let event = serde_json::json!({
            "seq": 2,
            "ts": "2026-01-01T00:00:00Z",
            "actor": state.peer,
            "kind": "peer/state",
            "data": state,
        });
        let log = format!("{}\n{}\n", serde_json::to_string(&created).unwrap(), serde_json::to_string(&event).unwrap());
        std::fs::write(bus.dir().join("bus.jsonl"), log).unwrap();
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

    #[test]
    fn sync_team_board_publishes_agents_and_skips_unchanged() {
        let root = tmp("team-sync");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let paths = AgentPaths::for_root(&root);
        let mut hub = Hub::new(paths.clone());
        hub.agents = vec![
            AgentSummary {
                key: "claude:abc".into(),
                provider: Provider::Claude,
                native_id: "abc".into(),
                title: "Fix the parser".into(),
                workspace: Some(ws.display().to_string()),
                model: Some("claude-sonnet".into()),
                status: AgentStatus::Working,
                last_assistant: "Editing the parser".into(),
                conflict_note: Some("paused: another agent edits parser.rs".into()),
                worktree: Some(WorktreeInfo {
                    id: "wt-1".into(),
                    repo_root: ws.display().to_string(),
                    path: ws.join(".tea/worktrees/agents/wt-1").display().to_string(),
                    branch: "tea/agent-wt-1".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            AgentSummary {
                key: "codex:xyz".into(),
                provider: Provider::Codex,
                native_id: "xyz".into(),
                workspace: Some(ws.display().to_string()),
                status: AgentStatus::WaitingApproval,
                ..Default::default()
            },
            AgentSummary {
                key: "claude:noworkspace".into(),
                provider: Provider::Claude,
                native_id: "noworkspace".into(),
                status: AgentStatus::Working,
                workspace: None,
                ..Default::default()
            },
        ];

        hub.sync_team_board();
        let board = tea_team::Board::discover(&ws, &paths.tea_home);
        let state = board.snapshot().unwrap();
        let member = state.members.get("claude:abc").expect("claude member synced");
        assert_eq!(member.vendor, "claude");
        assert_eq!(member.name, "Fix the parser");
        assert!(member.attached);
        assert_eq!(member.status, tea_team::MemberStatus::Working);
        assert_eq!(member.session_key.as_deref(), Some("claude:abc"));
        assert_eq!(member.session_id.as_deref(), Some("abc"));
        assert_eq!(member.context_summary.as_deref(), Some("Editing the parser"));
        assert_eq!(member.note.as_deref(), Some("paused: another agent edits parser.rs"));
        assert_eq!(member.branch.as_deref(), Some("tea/agent-wt-1"));
        assert_eq!(member.worktree.as_deref(), Some(ws.join(".tea/worktrees/agents/wt-1").display().to_string().as_str()));
        let codex = state.members.get("codex:xyz").expect("codex member synced");
        assert_eq!(codex.vendor, "codex");
        assert_eq!(codex.status, tea_team::MemberStatus::WaitingApproval);
        assert!(codex.name.contains("Codex") || !codex.name.is_empty(), "{}", codex.name);
        assert!(!state.members.contains_key("claude:noworkspace"), "agents without a workspace are skipped");

        // Unchanged agents append nothing on the next sync.
        let seq_before = state.last_seq;
        hub.sync_team_board();
        assert_eq!(board.snapshot().unwrap().last_seq, seq_before);

        // A status change appends an update; an empty last_assistant keeps the summary.
        hub.agents[0].status = AgentStatus::Idle;
        hub.agents[0].last_assistant.clear();
        hub.sync_team_board();
        let state3 = board.snapshot().unwrap();
        assert!(state3.last_seq > seq_before);
        let member3 = state3.members.get("claude:abc").unwrap();
        assert_eq!(member3.status, tea_team::MemberStatus::Idle);
        assert_eq!(member3.context_summary.as_deref(), Some("Editing the parser"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bus_status_and_event_mapping() {
        // AgentStatus -> AgentState -> PeerStatus is exhaustive and faithful:
        // Stopped/Failed keep their own peer status, WaitingInput is preserved
        // and Unknown maps to Offline (never to an online Idle peer).
        let summary = |status: AgentStatus| AgentSummary { status, ..Default::default() };
        assert_eq!(bus_status_for(&summary(AgentStatus::Working)), tea_bus::PeerStatus::Working);
        assert_eq!(bus_status_for(&summary(AgentStatus::Idle)), tea_bus::PeerStatus::Idle);
        assert_eq!(bus_status_for(&summary(AgentStatus::WaitingApproval)), tea_bus::PeerStatus::WaitingApproval);
        assert_eq!(bus_status_for(&summary(AgentStatus::WaitingInput)), tea_bus::PeerStatus::WaitingInput);
        assert_eq!(bus_status_for(&summary(AgentStatus::Stopped)), tea_bus::PeerStatus::Stopped);
        assert_eq!(bus_status_for(&summary(AgentStatus::Failed)), tea_bus::PeerStatus::Failed);
        assert_eq!(bus_status_for(&summary(AgentStatus::Offline)), tea_bus::PeerStatus::Offline);
        assert_eq!(bus_status_for(&summary(AgentStatus::Unknown)), tea_bus::PeerStatus::Offline);
        assert_ne!(bus_status_for(&summary(AgentStatus::Unknown)), tea_bus::PeerStatus::Idle);

        // A conflict pause overrides the coarse status on the bus.
        let paused = AgentSummary { status: AgentStatus::Working, paused: true, ..Default::default() };
        assert_eq!(bus_status_for(&paused), tea_bus::PeerStatus::Paused);
        assert_ne!(bus_status_for(&paused), tea_bus::PeerStatus::Working);

        let user = AgentEvent::new("u", AgentEventKind::User, "hello").with_ts(Some(1_700_000_000));
        let e = bus_transcript_entry(&user);
        assert_eq!(e.role, tea_bus::TranscriptRole::User);
        assert_eq!(e.text, "hello");
        assert_eq!(e.tool, None);
        assert_eq!(e.ts_ms, 1_700_000_000_000);
        assert_eq!(e.peer, "");

        let call = AgentEvent::new("c", AgentEventKind::ToolCall, "cargo test").with_title("Bash").with_ts(Some(1_700_000_001));
        let e = bus_transcript_entry(&call);
        assert_eq!(e.role, tea_bus::TranscriptRole::ToolCall);
        assert_eq!(e.tool.as_deref(), Some("Bash"));
        assert_eq!(e.text, "cargo test");

        let result = AgentEvent::new("r", AgentEventKind::ToolResult, "ok").with_title("Bash");
        let e = bus_transcript_entry(&result);
        assert_eq!(e.role, tea_bus::TranscriptRole::ToolResult);
        assert_eq!(e.tool.as_deref(), Some("Bash"));
        assert_eq!(e.ts_ms, 0, "unknown timestamps let the bus fill the clock");

        for (kind, role) in [
            (AgentEventKind::Assistant, tea_bus::TranscriptRole::Assistant),
            (AgentEventKind::Reasoning, tea_bus::TranscriptRole::Reasoning),
            (AgentEventKind::Approval, tea_bus::TranscriptRole::Notice),
            (AgentEventKind::Notice, tea_bus::TranscriptRole::Notice),
            (AgentEventKind::Error, tea_bus::TranscriptRole::Notice),
        ] {
            let e = bus_transcript_entry(&AgentEvent::new("x", kind, "text"));
            assert_eq!(e.role, role, "{kind:?}");
            assert_eq!(e.tool, None, "{kind:?}");
        }

        // Text is capped at 2000 chars.
        let long = AgentEvent::new("l", AgentEventKind::Assistant, "x".repeat(2500));
        let e = bus_transcript_entry(&long);
        assert_eq!(e.text.chars().count(), MAX_BUS_TRANSCRIPT_CHARS);
        assert!(e.text.ends_with('…'));

        // Latest tool call becomes the operation for a working agent.
        let timeline = AgentTimeline {
            key: "claude:abc".into(),
            events: vec![
                AgentEvent::new("u", AgentEventKind::User, "do it"),
                AgentEvent::new("c1", AgentEventKind::ToolCall, "cargo build").with_title("Bash").with_ts(Some(1_700_000_010)),
                AgentEvent::new("c2", AgentEventKind::ToolCall, "cargo   test\n--all").with_title("Bash").with_ts(Some(1_700_000_020)),
                AgentEvent::new("r2", AgentEventKind::ToolResult, "ok"),
            ],
            ..Default::default()
        };
        let op = bus_operation_from_timeline(&timeline).expect("operation from latest tool call");
        assert_eq!(op.tool, "Bash");
        assert_eq!(op.summary, "cargo test --all");
        assert_eq!(op.since_ms, 1_700_000_020_000);
        assert!(bus_operation_from_timeline(&AgentTimeline::default()).is_none());
    }

    #[test]
    fn sync_bus_and_team_project_every_canonical_state() {
        let root = tmp("canonical-projection");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let paths = AgentPaths::for_root(&root);
        let mut hub = Hub::new(paths.clone());
        let ws_str = ws.display().to_string();
        let statuses = [
            AgentStatus::Working,
            AgentStatus::Idle,
            AgentStatus::WaitingApproval,
            AgentStatus::WaitingInput,
            AgentStatus::Stopped,
            AgentStatus::Failed,
            AgentStatus::Offline,
            AgentStatus::Unknown,
        ];
        let mut agents: Vec<AgentSummary> = statuses
            .iter()
            .enumerate()
            .map(|(i, status)| AgentSummary {
                key: format!("claude:a{i}"),
                provider: Provider::Claude,
                native_id: format!("a{i}"),
                workspace: Some(ws_str.clone()),
                status: *status,
                ..Default::default()
            })
            .collect();
        agents.push(AgentSummary {
            key: "claude:paused".into(),
            provider: Provider::Claude,
            native_id: "paused".into(),
            workspace: Some(ws_str.clone()),
            status: AgentStatus::Working,
            paused: true,
            pause_reason: Some(PauseReason::Conflict { path: "src/lib.rs".into(), other: "claude:a0".into() }),
            conflict_note: Some("Paused: file conflict on `src/lib.rs` with claude:a0".into()),
            ..Default::default()
        });
        hub.agents = agents;

        hub.sync_team_board();
        hub.sync_bus();

        let board = tea_team::Board::discover(&ws, &paths.tea_home);
        let board_state = board.snapshot().unwrap();
        let bus = tea_bus::Bus::discover(&ws, &paths.tea_home);
        for (i, status) in statuses.iter().enumerate() {
            let key = format!("claude:a{i}");
            let state = AgentState::from(*status);
            let member = board_state.members.get(&key).unwrap_or_else(|| panic!("member synced: {key}"));
            assert_eq!(member.status, tea_team::MemberStatus::from(state), "{key} {status:?}");
            let peer = bus.peer(&key).unwrap_or_else(|| panic!("peer published: {key}"));
            assert_eq!(peer.status, tea_bus::PeerStatus::from(state), "{key} {status:?}");
            assert_eq!(peer.online, state.is_online(), "{key} {status:?}");
        }
        // Unknown never becomes an online idle peer on the bus or a live member on the board.
        let unknown = bus.peer("claude:a7").unwrap();
        assert_eq!(unknown.status, tea_bus::PeerStatus::Offline);
        assert!(!unknown.online);
        assert!(!unknown.is_live(crate::util::now_ms() as u64, tea_bus::DEFAULT_LEASE_MS));
        assert_eq!(board_state.members["claude:a7"].status, tea_team::MemberStatus::Offline);

        // An explicit conflict pause overrides the coarse Working status on both surfaces.
        let paused_member = &board_state.members["claude:paused"];
        assert_eq!(paused_member.status, tea_team::MemberStatus::Blocked);
        assert_eq!(paused_member.note.as_deref(), Some("Paused: file conflict on `src/lib.rs` with claude:a0"));
        let paused_peer = bus.peer("claude:paused").unwrap();
        assert_eq!(paused_peer.status, tea_bus::PeerStatus::Paused);
        assert!(paused_peer.online);
        assert!(paused_peer.is_live(crate::util::now_ms() as u64, tea_bus::DEFAULT_LEASE_MS));

        // Resuming toggles both projections back to the coarse status.
        hub.agents[8].paused = false;
        hub.agents[8].pause_reason = None;
        hub.agents[8].status = AgentStatus::Idle;
        hub.sync_team_board();
        hub.sync_bus();
        assert_eq!(board.snapshot().unwrap().members["claude:paused"].status, tea_team::MemberStatus::Idle);
        let resumed = bus.peer("claude:paused").unwrap();
        assert_eq!(resumed.status, tea_bus::PeerStatus::Idle);
        assert!(resumed.online);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn build_agents_applies_conflict_pause_and_structured_reason() {
        let root = tmp("pause-fields");
        let mut hub = Hub::new(AgentPaths::for_root(&root));
        hub.tea_sessions = vec![AgentSummary {
            key: "tea:ses_1".into(),
            provider: Provider::Tea,
            native_id: "ses_1".into(),
            status: AgentStatus::Working,
            ..Default::default()
        }];
        hub.paused.insert("tea:ses_1".into(), PauseInfo { path: "src/lib.rs".into(), other: "codex:t1".into() });
        hub.build_agents(crate::util::now_secs());

        let agent = hub.agents.iter().find(|a| a.key == "tea:ses_1").unwrap();
        assert!(agent.paused);
        assert_eq!(agent.pause_reason, Some(PauseReason::Conflict { path: "src/lib.rs".into(), other: "codex:t1".into() }));
        assert_eq!(agent.canonical_state(), AgentState::Paused);
        assert!(agent.conflict_note.as_deref().unwrap().contains("src/lib.rs"));
        assert_eq!(bus_status_for(agent), tea_bus::PeerStatus::Paused);
        assert_eq!(tea_team::MemberStatus::from(agent.canonical_state()), tea_team::MemberStatus::Blocked);

        // Clearing the coordinator pause drops the flag and the structured reason.
        hub.paused.clear();
        hub.build_agents(crate::util::now_secs());
        let agent = hub.agents.iter().find(|a| a.key == "tea:ses_1").unwrap();
        assert!(!agent.paused);
        assert_eq!(agent.pause_reason, None);
        assert_eq!(agent.canonical_state(), AgentState::Working);
        assert_eq!(bus_status_for(agent), tea_bus::PeerStatus::Working);
        assert_eq!(tea_team::MemberStatus::from(agent.canonical_state()), tea_team::MemberStatus::Working);

        let _ = std::fs::remove_dir_all(&root);
    }

    fn claude_record(ty: &str, uuid: &str, ts: &str, message: Value) -> Value {
        serde_json::json!({"type": ty, "uuid": uuid, "timestamp": ts, "message": message})
    }

    fn write_claude_transcript(path: &Path, records: &[Value]) {
        let mut out = String::new();
        for record in records {
            out.push_str(&serde_json::to_string(record).unwrap());
            out.push('\n');
        }
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn sync_bus_publishes_agents_and_appends_transcript_deltas() {
        let root = tmp("bus-sync");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let paths = AgentPaths::for_root(&root);
        let mut hub = Hub::new(paths.clone());
        let transcript_path = root.join("claude-abc.jsonl");
        let mut lines = vec![
            claude_record("user", "u1", "2026-12-29T03:00:00.000Z", serde_json::json!({"role":"user","content":"Fix the bug"})),
            claude_record(
                "assistant",
                "a1",
                "2026-12-29T03:00:01.000Z",
                serde_json::json!({"role":"assistant","content":[{"type":"text","text":"I will read the file."},{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"src/lib.rs"}}]}),
            ),
            claude_record(
                "user",
                "u2",
                "2026-12-29T03:00:02.000Z",
                serde_json::json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"fn main() {}","is_error":false}]}),
            ),
        ];
        write_claude_transcript(&transcript_path, &lines);

        hub.agents = vec![
            AgentSummary {
                key: "claude:abc".into(),
                provider: Provider::Claude,
                native_id: "abc".into(),
                title: "Fix the parser".into(),
                workspace: Some(ws.display().to_string()),
                status: AgentStatus::Working,
                transcript_path: Some(transcript_path.clone()),
                ..Default::default()
            },
            AgentSummary {
                key: "tea:ses_1".into(),
                provider: Provider::Tea,
                native_id: "ses_1".into(),
                title: "Tea task".into(),
                workspace: Some(ws.display().to_string()),
                status: AgentStatus::Idle,
                ..Default::default()
            },
            AgentSummary {
                key: "claude:noworkspace".into(),
                provider: Provider::Claude,
                native_id: "noworkspace".into(),
                status: AgentStatus::Working,
                workspace: None,
                ..Default::default()
            },
        ];

        hub.sync_bus();
        let bus = tea_bus::Bus::discover(&ws, &paths.tea_home);
        let state = bus.snapshot().unwrap();
        let claude = state.peers.get("claude:abc").expect("claude peer published");
        assert_eq!(claude.provider, "claude");
        assert_eq!(claude.name, "Fix the parser");
        assert_eq!(claude.status, tea_bus::PeerStatus::Working);
        assert_eq!(claude.current_task.as_deref(), Some("Fix the parser"));
        assert!(claude.online);
        assert!(claude.updated_ms > 0);
        let op = claude.operation.as_ref().expect("operation from latest tool call");
        assert_eq!(op.tool, "Read");
        assert!(op.summary.contains("src/lib.rs"), "{}", op.summary);
        assert!(op.since_ms > 0);

        let tea_peer = state.peers.get("tea:ses_1").expect("tea peer published");
        assert_eq!(tea_peer.provider, "tea");
        assert_eq!(tea_peer.name, "Tea task");
        assert_eq!(tea_peer.status, tea_bus::PeerStatus::Idle);
        assert!(tea_peer.operation.is_none());
        assert!(!state.peers.contains_key("claude:noworkspace"), "agents without a workspace are skipped");

        // External transcript entries are appended once; Tea transcripts stay kernel-owned.
        let entries = bus.transcript("claude:abc", 0, 100);
        let roles: Vec<tea_bus::TranscriptRole> = entries.iter().map(|e| e.role).collect();
        assert!(roles.contains(&tea_bus::TranscriptRole::User), "{roles:?}");
        assert!(roles.contains(&tea_bus::TranscriptRole::Assistant), "{roles:?}");
        assert!(roles.contains(&tea_bus::TranscriptRole::ToolCall), "{roles:?}");
        assert!(roles.contains(&tea_bus::TranscriptRole::ToolResult), "{roles:?}");
        let call = entries.iter().find(|e| e.role == tea_bus::TranscriptRole::ToolCall).unwrap();
        assert_eq!(call.tool.as_deref(), Some("Read"));
        assert_eq!(entries.iter().find(|e| e.role == tea_bus::TranscriptRole::User).unwrap().text, "Fix the bug");
        assert!(bus.transcript("tea:ses_1", 0, 100).is_empty(), "Tea transcripts are owned by the kernel");
        let first_len = entries.len();

        // A refresh with no new timeline events appends nothing.
        hub.sync_bus();
        assert_eq!(bus.transcript("claude:abc", 0, 100).len(), first_len);

        // Appending a new timeline record publishes only the delta.
        lines.push(claude_record(
            "assistant",
            "a2",
            "2026-12-29T03:00:05.000Z",
            serde_json::json!({"role":"assistant","content":[{"type":"text","text":"Done."}]}),
        ));
        write_claude_transcript(&transcript_path, &lines);
        hub.sync_bus();
        let entries = bus.transcript("claude:abc", 0, 100);
        assert_eq!(entries.len(), first_len + 1, "only the new entry is appended");
        assert_eq!(entries.last().unwrap().role, tea_bus::TranscriptRole::Assistant);
        assert_eq!(entries.last().unwrap().text, "Done.");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_bus_keeps_kernel_owned_tea_peer_and_publishes_new_tea_sessions() {
        let root = tmp("bus-tea-single-writer");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let paths = AgentPaths::for_root(&root);
        let bus = tea_bus::Bus::discover(&ws, &paths.tea_home);
        let kernel = bus
            .publish_state(&tea_bus::PeerState {
                peer: "tea:ses_1".into(),
                provider: "tea".into(),
                name: "Kernel-owned".into(),
                status: tea_bus::PeerStatus::WaitingInput,
                current_task: Some("kernel task".into()),
                progress: Some(tea_bus::Progress { done: 2, total: 5, step: Some("asking user".into()) }),
                operation: Some(tea_bus::Operation { tool: "read".into(), summary: "read foo.rs".into(), resource: Some("foo.rs".into()), since_ms: 0 }),
                tasks: vec![tea_bus::BusTask {
                    id: "T-1".into(),
                    title: "Kernel task".into(),
                    status: "in_progress".into(),
                    owner: Some("tea:ses_1".into()),
                    updated_ms: 0,
                }],
                usage: Some(tea_bus::UsageSummary { tokens_in: 10, tokens_out: 20, cost_cny: Some(0.1) }),
                ..Default::default()
            })
            .unwrap();

        let mut hub = Hub::new(paths.clone());
        hub.agents = vec![
            AgentSummary {
                key: "tea:ses_1".into(),
                provider: Provider::Tea,
                native_id: "ses_1".into(),
                title: "Stale hub title".into(),
                workspace: Some(ws.display().to_string()),
                status: AgentStatus::Working,
                ..Default::default()
            },
            AgentSummary {
                key: "tea:ses_2".into(),
                provider: Provider::Tea,
                native_id: "ses_2".into(),
                title: "Finished session".into(),
                workspace: Some(ws.display().to_string()),
                status: AgentStatus::Idle,
                ..Default::default()
            },
        ];
        hub.sync_bus();

        // The kernel-owned peer is untouched: no hub publish at all.
        assert_eq!(bus.peer("tea:ses_1").unwrap(), kernel);
        let events = bus.tail_events(0, 1000).unwrap();
        let tea_state_events = events.iter().filter(|e| e["actor"] == "tea:ses_1" && e["kind"] == "peer/state").count();
        assert_eq!(tea_state_events, 1, "hub must not publish over the kernel peer");

        // A Tea session with no bus entry yet still gets a minimal hub state.
        let fresh = bus.peer("tea:ses_2").expect("unpublished Tea session gets a bus entry");
        assert_eq!(fresh.provider, "tea");
        assert_eq!(fresh.name, "Finished session");
        assert_eq!(fresh.status, tea_bus::PeerStatus::Idle);
        assert!(fresh.online);
        assert!(fresh.tasks.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_bus_maps_unknown_status_to_offline_peer() {
        let root = tmp("bus-unknown");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let paths = AgentPaths::for_root(&root);
        let mut hub = Hub::new(paths.clone());
        hub.agents = vec![AgentSummary {
            key: "claude:unknown".into(),
            provider: Provider::Claude,
            native_id: "unknown".into(),
            workspace: Some(ws.display().to_string()),
            status: AgentStatus::Unknown,
            ..Default::default()
        }];
        hub.sync_bus();

        let bus = tea_bus::Bus::discover(&ws, &paths.tea_home);
        let peer = bus.peer("claude:unknown").expect("unknown-status agent is still recorded");
        assert_eq!(peer.status, tea_bus::PeerStatus::Offline);
        assert!(!peer.online);
        assert!(!peer.is_live(crate::util::now_ms() as u64, tea_bus::DEFAULT_LEASE_MS));

        // Tools report it as offline, never as a live idle peer.
        let listed = tea_bus::tools::call_tool(&bus, "tea:observer", "agent_list", &serde_json::json!({})).unwrap();
        let entry = listed.as_array().unwrap().iter().find(|p| p["peer"] == "claude:unknown").expect("unknown peer listed");
        assert_eq!(entry["status"], "offline");
        assert_eq!(entry["live"], false);
        assert_eq!(entry["stale"], false);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_bus_expires_stale_peers_on_refresh() {
        let root = tmp("bus-expire");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let paths = AgentPaths::for_root(&root);
        let bus = tea_bus::Bus::discover(&ws, &paths.tea_home);
        let now_before = crate::util::now_ms() as u64;
        let stale_last_seen = now_before.saturating_sub(tea_bus::DEFAULT_LEASE_MS + 60_000);
        let stale = tea_bus::PeerState {
            peer: "claude:dead".into(),
            provider: "claude".into(),
            name: "Dead Claude".into(),
            status: tea_bus::PeerStatus::Working,
            current_task: Some("crashed mid-task".into()),
            online: true,
            updated_ms: stale_last_seen,
            last_seen_ms: stale_last_seen,
            ..Default::default()
        };
        seed_bus_peer(&bus, &stale);

        let mut hub = Hub::new(paths.clone());
        hub.agents = vec![AgentSummary {
            key: "claude:alive".into(),
            provider: Provider::Claude,
            native_id: "alive".into(),
            workspace: Some(ws.display().to_string()),
            status: AgentStatus::Working,
            ..Default::default()
        }];
        hub.sync_bus();

        let state = bus.snapshot().unwrap();
        let dead = state.peers.get("claude:dead").expect("expired peer is kept");
        assert_eq!(dead.status, tea_bus::PeerStatus::Offline);
        assert!(!dead.online);
        assert!(dead.updated_ms >= now_before, "expiry bumps updated_ms to the refresh clock");
        assert_eq!(dead.last_seen_ms, stale_last_seen, "last_seen_ms keeps the last report time");
        assert_eq!(dead.current_task.as_deref(), Some("crashed mid-task"), "other fields are preserved");
        assert!(!dead.is_live(crate::util::now_ms() as u64, tea_bus::DEFAULT_LEASE_MS));

        let alive = state.peers.get("claude:alive").expect("live peer published");
        assert_eq!(alive.status, tea_bus::PeerStatus::Working);
        assert!(alive.online);
        assert!(alive.is_live(crate::util::now_ms() as u64, tea_bus::DEFAULT_LEASE_MS));

        // A second refresh expires nothing more and does not rewrite the dead peer.
        hub.sync_bus();
        let dead_events = bus.tail_events(0, 1000).unwrap().into_iter().filter(|e| e["actor"] == "claude:dead" && e["kind"] == "peer/state").count();
        assert_eq!(dead_events, 2, "seed state + one expiry event; a second refresh appends nothing for it");
        assert_eq!(bus.peer("claude:dead").as_ref(), Some(dead));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_bus_caps_transcript_delta_per_refresh() {
        let root = tmp("bus-cap");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let paths = AgentPaths::for_root(&root);
        let mut hub = Hub::new(paths.clone());
        let transcript_path = root.join("claude-many.jsonl");
        let lines: Vec<Value> = (0..210)
            .map(|i| claude_record("user", &format!("u{i}"), "2026-12-29T03:00:00.000Z", serde_json::json!({"role":"user","content":format!("msg {i}")})))
            .collect();
        write_claude_transcript(&transcript_path, &lines);
        hub.agents = vec![AgentSummary {
            key: "claude:many".into(),
            provider: Provider::Claude,
            native_id: "many".into(),
            workspace: Some(ws.display().to_string()),
            status: AgentStatus::Idle,
            transcript_path: Some(transcript_path),
            ..Default::default()
        }];
        hub.sync_bus();
        let bus = tea_bus::Bus::discover(&ws, &paths.tea_home);
        let entries = bus.transcript("claude:many", 0, 500);
        assert_eq!(entries.len(), MAX_BUS_TRANSCRIPT_PER_REFRESH);
        assert_eq!(entries.first().unwrap().text, "msg 10", "oldest 10 entries dropped by the per-refresh cap");
        assert_eq!(entries.last().unwrap().text, "msg 209");
        // A later refresh resumes from the full timeline count (no duplicates).
        hub.sync_bus();
        assert_eq!(bus.transcript("claude:many", 0, 500).len(), MAX_BUS_TRANSCRIPT_PER_REFRESH);
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
#[path = "hub_props.rs"]
mod props;
