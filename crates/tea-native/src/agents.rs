//! Native bridge + UI state for the multi-agent hub.
//!
//! A background worker thread owns `tea_agents::Hub` and pushes `AgentMsg`s through
//! the app's existing `UiMsg` channel. The chat state, RPC sidecars and background
//! chats are never touched from here: the Agents view keeps its own list, timelines,
//! draft and directive fields.

use eframe::egui;
use std::collections::HashMap;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use tea_agents::types::{AgentStatus, AgentSummary, AgentTimeline, Directive, HubCommand, HubEvent, HubSnapshot, PendingApproval, Provider};

/// Sentinel selection that opens the "new agent" form in the main column.
pub const NEW_AGENT_KEY: &str = "__new__";

#[derive(Debug, Clone)]
pub enum AgentMsg {
    Snapshot(HubSnapshot),
    Timeline(AgentTimeline),
    Focus(String),
    Status(String),
    Toast {
        level: String,
        text: String,
    },
    Error(String),
    /// Interop bus peer states read from every workspace the hub knows about.
    BusPeers(Vec<BusPeerView>),
}

/// Compact projection of a `tea_bus::PeerState` for the Agents view: what another agent
/// is doing right now (operation, progress, current task) and its lifecycle status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusPeerView {
    pub peer: String,
    /// Canonical snake_case bus status (`working`, `idle`, `waiting_approval`,
    /// `waiting_input`, `done`, `offline`).
    pub status: String,
    /// `(tool, summary)` of the operation currently executing.
    pub operation: Option<(String, String)>,
    /// `(done, total, current step)` of the current task.
    pub progress: Option<(u32, u32, Option<String>)>,
    pub current_task: Option<String>,
}

impl BusPeerView {
    pub fn from_peer(state: &tea_bus::PeerState) -> Self {
        let operation = state
            .operation
            .as_ref()
            .map(|o| (o.tool.trim().to_string(), o.summary.trim().to_string()))
            .filter(|(tool, summary)| !tool.is_empty() || !summary.is_empty());
        let progress = state.progress.as_ref().map(|p| (p.done, p.total, p.step.clone()));
        let current_task = state.current_task.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        Self { peer: state.peer.trim().to_string(), status: state.status.as_str().to_string(), operation, progress, current_task }
    }
}

/// One-line operation summary for a bus peer: `tool · summary` plus `(done/total)` when
/// progress is known. `None` when the peer reports neither an operation nor progress.
pub fn bus_line(view: &BusPeerView) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some((tool, summary)) = &view.operation {
        let op = match (tool.is_empty(), summary.is_empty()) {
            (false, false) => format!("{tool} · {summary}"),
            (false, true) => tool.clone(),
            (true, false) => summary.clone(),
            (true, true) => String::new(),
        };
        if !op.is_empty() {
            parts.push(op);
        }
    }
    if let Some((done, total, _)) = &view.progress {
        parts.push(if *total > 0 { format!("({done}/{total})") } else { format!("({done})") });
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Detail-view status line: [`bus_line`] plus the peer's current task.
pub fn bus_detail_line(view: &BusPeerView) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(line) = bus_line(view) {
        parts.push(line);
    }
    if let Some(task) = &view.current_task {
        parts.push(task.clone());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Existing status-pill copy for bus states that need the user's attention. `None` for
/// statuses the agent summary already conveys (or that have no dedicated label).
pub fn bus_status_override(status: &str) -> Option<&'static str> {
    match status {
        "waiting_approval" => Some("Needs approval"),
        "waiting_input" => Some("Needs input"),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentFilter {
    #[default]
    All,
    Working,
    Claude,
    Codex,
    Acp,
    Tea,
}

impl AgentFilter {
    pub const ALL: [AgentFilter; 6] = [AgentFilter::All, AgentFilter::Working, AgentFilter::Claude, AgentFilter::Codex, AgentFilter::Acp, AgentFilter::Tea];
    pub fn key(self) -> &'static str {
        match self {
            AgentFilter::All => "all",
            AgentFilter::Working => "working",
            AgentFilter::Claude => "claude",
            AgentFilter::Codex => "codex",
            AgentFilter::Acp => "acp",
            AgentFilter::Tea => "tea",
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            AgentFilter::All => "All",
            AgentFilter::Working => "Working",
            AgentFilter::Claude => "Claude",
            AgentFilter::Codex => "Codex",
            AgentFilter::Acp => "ACP",
            AgentFilter::Tea => "Tea",
        }
    }
}

#[derive(Debug, Clone)]
pub struct NewAgentForm {
    pub provider: Provider,
    pub cwd: String,
    pub prompt: String,
    pub model: String,
    /// Claude permission mode (`acceptEdits` | `plan` | `auto` | `bypassPermissions`).
    pub permission: String,
    /// Catalog agent id when `provider == Provider::Acp` (e.g. `gemini`, `opencode`, `goose`).
    pub agent_id: String,
}

impl Default for NewAgentForm {
    fn default() -> Self {
        Self {
            provider: Provider::Claude,
            cwd: String::new(),
            prompt: String::new(),
            model: String::new(),
            permission: "acceptEdits".into(),
            agent_id: String::new(),
        }
    }
}

/// UI-only state for the Agents view. Kept on `NativeApp` as `pub agents: AgentsState`.
pub struct AgentsState {
    pub agents: Vec<AgentSummary>,
    pub approvals: Vec<PendingApproval>,
    pub directives: Vec<(String, Directive)>,
    pub warnings: Vec<String>,
    /// File-level overlaps / merge risks reported by the hub coordinator.
    pub conflicts: Vec<tea_agents::types::ConflictInfo>,
    pub timelines: HashMap<String, AgentTimeline>,
    pub selected: Option<String>,
    pub filter: AgentFilter,
    pub drafts: HashMap<String, String>,
    pub new_agent: NewAgentForm,
    pub directive_open: bool,
    pub directive_goal: String,
    pub directive_auto: bool,
    pub directive_max: u32,
    pub status: String,
    /// Interop bus peers keyed by peer id (same shape as agent keys: `claude:<id>`,
    /// `tea:<sid>`, `codex:<id>`, `acp:<agent>:<session>`).
    pub bus_peers: HashMap<String, BusPeerView>,
    /// Decoded PNG brand icons (agent/provider keys → texture).
    pub icon_textures: HashMap<String, Option<egui::TextureHandle>>,
    // Rects recorded for headless UI tests.
    pub row_rects: Vec<(String, egui::Rect)>,
    pub new_rect: Option<egui::Rect>,
    pub list_rect: Option<egui::Rect>,
    pub filter_rects: Vec<(AgentFilter, egui::Rect)>,
    pub detail_rect: Option<egui::Rect>,
    pub composer_rect: Option<egui::Rect>,
    pub send_rect: Option<egui::Rect>,
    pub steer_rect: Option<egui::Rect>,
    pub stop_rect: Option<egui::Rect>,
    pub launch_rect: Option<egui::Rect>,
    pub back_rect: Option<egui::Rect>,
    pub directive_toggle_rect: Option<egui::Rect>,
    pub directive_submit_rect: Option<egui::Rect>,
    pub approve_rects: Vec<(String, String, egui::Rect)>,
    pub provider_tab_rects: Vec<(Provider, egui::Rect)>,
    pub resume_rect: Option<egui::Rect>,
}

impl Default for AgentsState {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentsState {
    pub fn new() -> Self {
        Self {
            agents: Vec::new(),
            approvals: Vec::new(),
            directives: Vec::new(),
            warnings: Vec::new(),
            conflicts: Vec::new(),
            timelines: HashMap::new(),
            selected: None,
            filter: AgentFilter::All,
            drafts: HashMap::new(),
            new_agent: NewAgentForm::default(),
            directive_open: false,
            directive_goal: String::new(),
            directive_auto: true,
            directive_max: 8,
            status: String::new(),
            bus_peers: HashMap::new(),
            icon_textures: HashMap::new(),
            row_rects: Vec::new(),
            new_rect: None,
            list_rect: None,
            filter_rects: Vec::new(),
            detail_rect: None,
            composer_rect: None,
            send_rect: None,
            steer_rect: None,
            stop_rect: None,
            launch_rect: None,
            back_rect: None,
            directive_toggle_rect: None,
            directive_submit_rect: None,
            approve_rects: Vec::new(),
            provider_tab_rects: Vec::new(),
            resume_rect: None,
        }
    }

    pub fn directive_for(&self, key: &str) -> Option<&Directive> {
        self.directives.iter().find(|(k, _)| k == key).map(|(_, d)| d)
    }

    pub fn filtered(&self) -> Vec<&AgentSummary> {
        self.agents
            .iter()
            .filter(|a| match self.filter {
                AgentFilter::All => true,
                AgentFilter::Working => a.status.is_busy() || a.status.needs_attention(),
                AgentFilter::Claude => a.provider == Provider::Claude,
                AgentFilter::Codex => a.provider == Provider::Codex,
                AgentFilter::Acp => a.provider == Provider::Acp,
                AgentFilter::Tea => a.provider == Provider::Tea,
            })
            .collect()
    }

    pub fn draft(&self, key: &str) -> &str {
        self.drafts.get(key).map(String::as_str).unwrap_or("")
    }

    pub fn draft_mut(&mut self, key: &str) -> &mut String {
        self.drafts.entry(key.to_string()).or_default()
    }

    pub fn reset_detail_rects(&mut self) {
        self.detail_rect = None;
        self.composer_rect = None;
        self.send_rect = None;
        self.steer_rect = None;
        self.stop_rect = None;
        self.launch_rect = None;
        self.back_rect = None;
        self.directive_toggle_rect = None;
        self.directive_submit_rect = None;
        self.approve_rects.clear();
        self.provider_tab_rects.clear();
        self.resume_rect = None;
    }

    pub fn clear_sidebar_rects(&mut self) {
        self.row_rects.clear();
        self.new_rect = None;
        self.list_rect = None;
        self.filter_rects.clear();
    }
}

/// Handle to the background hub worker. Detached in headless tests (`cmd_tx: None`).
pub struct AgentsBridge {
    cmd_tx: Option<Sender<HubCommand>>,
}

impl AgentsBridge {
    pub fn detached() -> Self {
        Self { cmd_tx: None }
    }

    pub fn start(ctx: &egui::Context, tx: Sender<crate::rpc::UiMsg>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<HubCommand>();
        let ctx = ctx.clone();
        std::thread::spawn(move || worker_loop(ctx, tx, cmd_rx));
        Self { cmd_tx: Some(cmd_tx) }
    }

    pub fn send(&self, cmd: HubCommand) -> bool {
        self.cmd_tx.as_ref().map(|tx| tx.send(cmd).is_ok()).unwrap_or(false)
    }
}

fn emit(ctx: &egui::Context, tx: &Sender<crate::rpc::UiMsg>, msg: AgentMsg) {
    let _ = tx.send(crate::rpc::UiMsg::Agents(msg));
    ctx.request_repaint();
}

fn drain_events(hub: &mut tea_agents::Hub, ctx: &egui::Context, tx: &Sender<crate::rpc::UiMsg>) {
    for ev in hub.take_events() {
        match ev {
            HubEvent::Snapshot(s) => emit(ctx, tx, AgentMsg::Snapshot(s)),
            HubEvent::Timeline(tl) => emit(ctx, tx, AgentMsg::Timeline(tl)),
            HubEvent::Focus { key } => emit(ctx, tx, AgentMsg::Focus(key)),
            HubEvent::Status { text } => emit(ctx, tx, AgentMsg::Status(text)),
            HubEvent::Toast { level, text } => emit(ctx, tx, AgentMsg::Toast { level, text }),
            HubEvent::Error(e) => emit(ctx, tx, AgentMsg::Error(e)),
            HubEvent::Diff { .. } => {}
            HubEvent::Directive { .. } => {}
        }
    }
}

/// Read every interop bus peer state relevant to the hub: one bus per workspace the hub's
/// agents live in, or the `TEA_BUS_DIR` override when that variable is set. Peers are
/// merged by peer id (sorted for deterministic UI updates).
fn read_bus_peers(hub: &tea_agents::Hub) -> Vec<BusPeerView> {
    let tea_home = hub.paths().tea_home.clone();
    let mut workspaces: Vec<std::path::PathBuf> = Vec::new();
    if std::env::var_os("TEA_BUS_DIR").is_some_and(|v| !v.is_empty()) {
        workspaces.push(std::env::current_dir().unwrap_or_default());
    } else {
        for agent in hub.agents() {
            if let Some(ws) = agent.workspace.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let path = std::path::PathBuf::from(ws);
                if !workspaces.contains(&path) {
                    workspaces.push(path);
                }
            }
        }
    }
    let mut by_peer: std::collections::BTreeMap<String, BusPeerView> = std::collections::BTreeMap::new();
    for ws in workspaces {
        let bus = tea_bus::Bus::discover(&ws, &tea_home);
        for peer in bus.peers() {
            let view = BusPeerView::from_peer(&peer);
            if !view.peer.is_empty() {
                by_peer.insert(view.peer.clone(), view);
            }
        }
    }
    by_peer.into_values().collect()
}

fn publish_snapshot(hub: &mut tea_agents::Hub, ctx: &egui::Context, tx: &Sender<crate::rpc::UiMsg>) {
    let snap = hub.refresh();
    emit(ctx, tx, AgentMsg::Snapshot(snap));
    drain_events(hub, ctx, tx);
    emit(ctx, tx, AgentMsg::BusPeers(read_bus_peers(hub)));
}

fn worker_loop(ctx: egui::Context, tx: Sender<crate::rpc::UiMsg>, cmd_rx: mpsc::Receiver<HubCommand>) {
    let mut hub = tea_agents::Hub::new(tea_agents::AgentPaths::detect());
    publish_snapshot(&mut hub, &ctx, &tx);
    let mut last_refresh = Instant::now();
    loop {
        let cmd = match cmd_rx.recv_timeout(Duration::from_millis(350)) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if let Some(cmd) = cmd {
            if matches!(cmd, HubCommand::Shutdown) {
                break;
            }
            let kind = cmd.kind();
            let slow = matches!(kind, "send" | "spawn" | "interrupt" | "stop" | "set_directive" | "clear_directive" | "answer_approval");
            if slow {
                emit(&ctx, &tx, AgentMsg::Status(crate::i18n::t("Working…")));
            }
            let res = hub.handle_command(cmd);
            if let Err(e) = res {
                emit(&ctx, &tx, AgentMsg::Error(e));
            }
            if kind != "load_timeline" {
                publish_snapshot(&mut hub, &ctx, &tx);
            } else {
                drain_events(&mut hub, &ctx, &tx);
            }
            if slow {
                emit(&ctx, &tx, AgentMsg::Status(String::new()));
            }
            last_refresh = Instant::now();
        }
        if last_refresh.elapsed() >= Duration::from_millis(1600) {
            publish_snapshot(&mut hub, &ctx, &tx);
            last_refresh = Instant::now();
        }
    }
}

/// Decode (once) an embedded PNG brand icon to an egui texture. `bytes` comes from
/// `tea_agents::catalog::agent_icon_png` / `provider_catalog::provider_icon_png`.
pub fn brand_texture(
    ctx: &egui::Context,
    cache: &mut HashMap<String, Option<egui::TextureHandle>>,
    key: &str,
    bytes: Option<&'static [u8]>,
) -> Option<egui::TextureHandle> {
    if let Some(hit) = cache.get(key) {
        return hit.clone();
    }
    let tex = bytes.and_then(|raw| {
        let img = image::load_from_memory(raw).ok()?.to_rgba8();
        let size = [img.width() as usize, img.height() as usize];
        let pixels = img.into_raw();
        let color = egui::ColorImage::from_rgba_unmultiplied(size, &pixels);
        Some(ctx.load_texture(format!("tea-brand-{key}"), color, egui::TextureOptions::LINEAR))
    });
    cache.insert(key.to_string(), tex.clone());
    tex
}

/// Paint a brand icon inside a small rounded light tile (the style used by the provider
/// and agent configuration lists). Falls back to a monogram tile when no PNG exists.
pub fn paint_brand_tile(ui: &egui::Ui, rect: egui::Rect, pal: &crate::theme::Palette, texture: Option<&egui::TextureHandle>, fallback: &str) {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, egui::CornerRadius::same(6), pal.surface);
    painter.rect_stroke(rect, egui::CornerRadius::same(6), egui::Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
    match texture {
        Some(tex) => {
            let inner = rect.shrink(rect.width() * 0.17);
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            painter.image(tex.id(), inner, uv, egui::Color32::WHITE);
        }
        None => {
            let letter = fallback.chars().next().unwrap_or('?').to_ascii_uppercase().to_string();
            painter.text(rect.center(), egui::Align2::CENTER_CENTER, letter, egui::FontId::proportional(rect.height() * 0.48), pal.primary_ink);
        }
    }
}

/// Status dot color for an agent row / header.
pub fn status_color(pal: &crate::theme::Palette, status: AgentStatus) -> egui::Color32 {
    match status {
        AgentStatus::Working => pal.warning,
        AgentStatus::Idle => pal.success,
        AgentStatus::WaitingApproval | AgentStatus::WaitingInput => pal.warning,
        AgentStatus::Failed => pal.danger,
        AgentStatus::Stopped | AgentStatus::Offline | AgentStatus::Unknown => pal.muted,
    }
}

// ------------------------------------------------------------------ NativeApp integration

use crate::app::{LeftView, NativeApp};

impl NativeApp {
    /// Start the hub worker on first use (never in headless tests or when disabled).
    pub fn ensure_agents_bridge(&mut self, ctx: &egui::Context) {
        if self.agents_bridge.is_some() {
            return;
        }
        if cfg!(test) || std::env::var("TEA_AGENTS_DISABLE").is_ok() {
            self.agents_bridge = Some(AgentsBridge::detached());
        } else {
            let bridge = AgentsBridge::start(ctx, self.tx.clone());
            bridge.send(HubCommand::Refresh);
            self.agents_bridge = Some(bridge);
        }
    }

    fn agent_cmd_quiet(&mut self, cmd: HubCommand) {
        #[cfg(test)]
        self.agent_cmd_log.push(cmd.clone());
        if let Some(bridge) = &self.agents_bridge {
            bridge.send(cmd);
        }
    }

    /// Send a command to the hub worker (starts it if needed) and record it in tests.
    pub fn agent_cmd(&mut self, cmd: HubCommand, ctx: &egui::Context) {
        self.ensure_agents_bridge(ctx);
        self.agent_cmd_quiet(cmd);
    }

    pub fn refresh_agents(&mut self, ctx: &egui::Context) {
        self.agent_cmd(HubCommand::Refresh, ctx);
    }

    pub fn select_agent(&mut self, key: &str, ctx: &egui::Context) {
        if key == NEW_AGENT_KEY {
            self.open_new_agent(ctx);
            return;
        }
        self.left_view = LeftView::Agents;
        self.sidebar_open = true;
        self.ensure_agents_bridge(ctx);
        self.agents.selected = Some(key.to_string());
        self.agents.directive_open = false;
        if let Some(d) = self.agents.directive_for(key).cloned() {
            self.agents.directive_goal = d.goal;
            self.agents.directive_auto = d.auto_continue;
            self.agents.directive_max = d.max_nudges;
        } else {
            self.agents.directive_goal.clear();
            self.agents.directive_auto = true;
            self.agents.directive_max = 8;
        }
        self.agent_cmd_quiet(HubCommand::LoadTimeline { key: key.to_string() });
    }

    pub fn open_new_agent(&mut self, ctx: &egui::Context) {
        self.ensure_agents_bridge(ctx);
        self.open_new_agent_form();
    }

    /// Open the "New agent" form in the main column (without starting the hub bridge, so
    /// callers that have no egui context — e.g. `start_subscription_agent` — can use it).
    pub fn open_new_agent_form(&mut self) {
        self.left_view = LeftView::Agents;
        self.sidebar_open = true;
        self.agents.selected = Some(NEW_AGENT_KEY.to_string());
        self.agents.directive_open = false;
        if self.agents.new_agent.cwd.trim().is_empty() {
            if let Some(root) = &self.root_path {
                self.agents.new_agent.cwd = root.to_string_lossy().to_string();
            } else if !self.settings.last_workspace.trim().is_empty() {
                self.agents.new_agent.cwd = self.settings.last_workspace.clone();
            } else if let Ok(cwd) = std::env::current_dir() {
                self.agents.new_agent.cwd = cwd.to_string_lossy().to_string();
            }
        }
        if self.agents.new_agent.permission.trim().is_empty() {
            self.agents.new_agent.permission = "acceptEdits".into();
        }
        if self.agents.new_agent.agent_id.trim().is_empty() {
            self.agents.new_agent.agent_id = tea_agents::catalog::AGENT_CATALOG
                .iter()
                .find(|e| e.supports_acp && tea_agents::cli::find_on_path(e.binaries.first().copied().unwrap_or(e.id)).is_some())
                .or_else(|| tea_agents::catalog::AGENT_CATALOG.iter().find(|e| e.supports_acp))
                .map(|e| e.id.to_string())
                .unwrap_or_default();
        }
    }

    pub fn close_agent_detail(&mut self) {
        self.agents.selected = None;
        self.agents.status.clear();
    }

    pub fn launch_new_agent(&mut self, ctx: &egui::Context) {
        let form = self.agents.new_agent.clone();
        let prompt = form.prompt.trim().to_string();
        let cwd = form.cwd.trim().to_string();
        if prompt.is_empty() || cwd.is_empty() {
            self.state.toast("error", format!("{} {}", crate::i18n::t("Enter a prompt to launch this agent."), crate::i18n::t("Workspace not found")).trim());
            return;
        }
        if !std::path::Path::new(&cwd).is_dir() {
            self.state.toast("error", crate::i18n::t("Workspace not found"));
            return;
        }
        let model = if form.model.trim().is_empty() { None } else { Some(form.model.trim().to_string()) };
        let permission = if form.provider == Provider::Claude && !form.permission.trim().is_empty() { Some(form.permission.trim().to_string()) } else { None };
        let agent_id = if form.provider == Provider::Acp {
            let id = form.agent_id.trim().to_string();
            let Some(entry) = tea_agents::catalog::find_agent(&id) else {
                self.state.toast("error", crate::i18n::t("Choose an ACP agent from the catalog."));
                return;
            };
            if !entry.supports_acp {
                self.state.toast("error", crate::i18n::t("This catalog agent has no ACP launch mode."));
                return;
            }
            Some(entry.id.to_string())
        } else {
            None
        };
        self.ensure_agents_bridge(ctx);
        self.agents.status = crate::i18n::t("Starting agent…");
        self.agent_cmd_quiet(HubCommand::Spawn { provider: form.provider, agent_id, cwd, prompt, model, permission, isolate: None });
        self.agents.new_agent.prompt.clear();
    }

    pub fn send_agent_prompt(&mut self, force: bool, ctx: &egui::Context) {
        let Some(key) = self.agents.selected.clone() else { return };
        if key == NEW_AGENT_KEY {
            self.launch_new_agent(ctx);
            return;
        }
        let text = self.agents.draft(&key).trim().to_string();
        if text.is_empty() {
            return;
        }
        self.ensure_agents_bridge(ctx);
        self.agents.status = crate::i18n::t("Sending…");
        self.agent_cmd_quiet(HubCommand::Send { key: key.clone(), text, force });
        self.agents.draft_mut(&key).clear();
    }

    pub fn stop_selected_agent(&mut self, ctx: &egui::Context) {
        let Some(key) = self.agents.selected.clone() else { return };
        if key == NEW_AGENT_KEY {
            return;
        }
        self.agent_cmd(HubCommand::Stop { key }, ctx);
    }

    pub fn set_selected_directive(&mut self, ctx: &egui::Context) {
        let Some(key) = self.agents.selected.clone() else { return };
        if key == NEW_AGENT_KEY {
            return;
        }
        let goal = self.agents.directive_goal.trim().to_string();
        if goal.is_empty() {
            self.state.toast("error", crate::i18n::t("What should this agent achieve?"));
            return;
        }
        let auto_continue = self.agents.directive_auto;
        let max_nudges = self.agents.directive_max.clamp(1, 50);
        self.agent_cmd(HubCommand::SetDirective { key, goal, auto_continue, max_nudges }, ctx);
        self.agents.directive_open = false;
    }

    pub fn clear_selected_directive(&mut self, ctx: &egui::Context) {
        let Some(key) = self.agents.selected.clone() else { return };
        if key == NEW_AGENT_KEY {
            return;
        }
        self.agent_cmd(HubCommand::ClearDirective { key }, ctx);
        self.agents.directive_open = false;
    }

    pub fn resume_selected_agent(&mut self, ctx: &egui::Context) {
        let Some(key) = self.agents.selected.clone() else { return };
        if key == NEW_AGENT_KEY {
            return;
        }
        self.agent_cmd(HubCommand::ResumeAgent { key }, ctx);
    }

    pub fn answer_agent_approval(&mut self, key: &str, request_id: &str, decision: &str, ctx: &egui::Context) {
        self.agent_cmd(HubCommand::AnswerApproval { key: key.to_string(), request_id: request_id.to_string(), decision: decision.to_string() }, ctx);
    }

    pub fn handle_agents_msg(&mut self, msg: AgentMsg) {
        match msg {
            AgentMsg::Snapshot(snap) => {
                self.agents.agents = snap.agents;
                self.agents.approvals = snap.approvals;
                self.agents.directives = snap.directives;
                self.agents.warnings = snap.warnings;
                self.agents.conflicts = snap.conflicts;
            }
            AgentMsg::Timeline(tl) => {
                self.agents.timelines.insert(tl.key.clone(), tl);
            }
            AgentMsg::Focus(key) => {
                self.agents.selected = Some(key.clone());
                self.agents.directive_open = false;
                self.agent_cmd_quiet(HubCommand::LoadTimeline { key });
            }
            AgentMsg::Status(text) => {
                self.agents.status = text;
            }
            AgentMsg::Toast { level, text } => {
                self.state.toast(&level, text);
            }
            AgentMsg::Error(e) => {
                self.agents.status.clear();
                self.state.toast("error", e);
            }
            AgentMsg::BusPeers(peers) => {
                self.agents.bus_peers = peers.into_iter().map(|p| (p.peer.clone(), p)).collect();
            }
        }
    }

    pub fn shutdown_agents(&mut self) {
        if let Some(bridge) = &self.agents_bridge {
            bridge.send(HubCommand::Shutdown);
        }
        self.agents_bridge = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tea_agents::types::{AgentStatus, AgentSummary, Provider};

    fn peer_view(peer: &str, status: tea_bus::PeerStatus) -> BusPeerView {
        let state = tea_bus::PeerState {
            peer: peer.into(),
            provider: "claude".into(),
            name: "Claude Code".into(),
            status,
            current_task: Some("Fix the parser".into()),
            progress: Some(tea_bus::Progress { done: 2, total: 5, step: Some("cargo test".into()) }),
            operation: Some(tea_bus::Operation { tool: "bash".into(), summary: "cargo test".into(), resource: None, since_ms: 0 }),
            ..Default::default()
        };
        BusPeerView::from_peer(&state)
    }

    #[test]
    fn bus_peer_view_projects_state_and_formats_compact_lines() {
        let view = peer_view("claude:cc1", tea_bus::PeerStatus::Working);
        assert_eq!(view.peer, "claude:cc1");
        assert_eq!(view.status, "working");
        assert_eq!(view.operation.as_ref().map(|(t, s)| (t.as_str(), s.as_str())), Some(("bash", "cargo test")));
        assert_eq!(view.progress.as_ref().map(|(d, t, _)| (*d, *t)), Some((2, 5)));
        assert_eq!(view.current_task.as_deref(), Some("Fix the parser"));
        assert_eq!(bus_line(&view).as_deref(), Some("bash · cargo test (2/5)"));
        assert_eq!(bus_detail_line(&view).as_deref(), Some("bash · cargo test (2/5) · Fix the parser"));

        // A peer with only a current task still gets a detail line but no fleet row line.
        let quiet = BusPeerView {
            peer: "tea:s1".into(),
            status: "waiting_input".into(),
            operation: None,
            progress: None,
            current_task: Some("Answer the question".into()),
        };
        assert_eq!(bus_line(&quiet), None);
        assert_eq!(bus_detail_line(&quiet).as_deref(), Some("Answer the question"));
        // Empty operation/progress components never produce dangling separators.
        let sparse =
            BusPeerView { peer: "codex:x".into(), status: "idle".into(), operation: Some((String::new(), String::new())), progress: None, current_task: None };
        assert_eq!(bus_line(&sparse), None);
        assert_eq!(bus_detail_line(&sparse), None);
    }

    #[test]
    fn agents_state_joins_bus_peers_with_agent_summaries_by_key() {
        let agent =
            AgentSummary { key: "claude:cc1".into(), provider: Provider::Claude, native_id: "cc1".into(), status: AgentStatus::Working, ..Default::default() };
        let mut state = AgentsState::new();
        let view = peer_view("claude:cc1", tea_bus::PeerStatus::WaitingApproval);
        state.bus_peers.insert(view.peer.clone(), view);
        let joined = state.bus_peers.get(&agent.key).expect("bus peer keyed like the agent summary");
        assert_eq!(joined.status, "waiting_approval");
        assert_eq!(bus_line(joined).as_deref(), Some("bash · cargo test (2/5)"));
        assert_eq!(bus_status_override(&joined.status), Some("Needs approval"));
        assert_eq!(bus_status_override("waiting_input"), Some("Needs input"));
        assert_eq!(bus_status_override("working"), None);
        assert_eq!(bus_status_override("idle"), None);
        assert!(state.bus_peers.get("codex:cx1").and_then(bus_line).is_none());
    }
}
