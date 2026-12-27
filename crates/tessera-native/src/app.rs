//! Native Tessera desktop application state + actions (no WebView, no JS).
//!
//! The UI thread owns this struct. Background threads (sidecar readers, CLI helpers,
//! search workers) send `UiMsg` values through a channel drained at the top of every
//! frame; each message requests a repaint so the UI reacts immediately.

use eframe::egui;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tessera_host::sidecar::{self, RpcStartOptions};
use tessera_host::{fsops, office_view, providers};
use tessera_workspace::index::SharedIndex;
use tessera_workspace::symbols::SharedSymbolIndex;

use crate::i18n::{self, t, tv, Lang};
use crate::rpc::{self, CliResult, RpcHandle, Terminal, UiMsg};
use crate::settings::{self, UiSettings};
use crate::state::{ChatState, Connection};
use crate::theme::{Palette, ThemeId};

/// The four views of the left sidebar, picked from the activity rail at the far left
/// (icon strip: Skills · Plugins · Files · Changes).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LeftView {
    #[default]
    Skills,
    Plugins,
    Files,
    Changes,
}

impl LeftView {
    pub fn key(self) -> &'static str {
        match self {
            LeftView::Skills => "skills",
            LeftView::Plugins => "plugins",
            LeftView::Files => "files",
            LeftView::Changes => "changes",
        }
    }
    pub fn from_key(s: &str) -> LeftView {
        match s.trim().to_ascii_lowercase().as_str() {
            "plugins" => LeftView::Plugins,
            "files" => LeftView::Files,
            "changes" => LeftView::Changes,
            _ => LeftView::Skills,
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            LeftView::Skills => "Skills",
            LeftView::Plugins => "Plugins",
            LeftView::Files => "Files",
            LeftView::Changes => "Changes",
        }
    }
}

/// Tabs of the right sidebar. Debug is the default (the right sidebar is the debugging panel;
/// Items and Activity share the same column as secondary tabs).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RightTab {
    Debug,
    Items,
    Activity,
}

impl RightTab {
    pub fn label_key(self) -> &'static str {
        match self {
            RightTab::Debug => "Debug",
            RightTab::Items => "Items",
            RightTab::Activity => "Activity",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ActivityTab {
    Problems,
    Events,
    Output,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SettingsPage {
    Home,
    Appearance,
    Providers,
    Prompts,
    SessionDefaults,
    Trust,
    About,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ComposerMode {
    Chat,
    Task,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TabKind {
    Agent,
    File,
    Terminal,
}

#[derive(Clone, Debug)]
pub struct Tab {
    pub id: String,
    pub kind: TabKind,
    pub title: String,
    pub path: Option<String>,
}

#[derive(Clone, Default)]
pub struct FileBuf {
    pub content: String,
    pub original: String,
    pub dirty: bool,
    pub truncated: bool,
    pub size: u64,
    pub error: Option<String>,
    pub office: Option<Value>,
    /// 1-based (line, column) jump target coming from Quick Open / Problems / Search.
    pub jump: Option<(usize, usize)>,
}

/// Title-bar global search state: one query, four background parts (files, symbols, text
/// content, past sessions) merged in the dropdown in priority order.
#[derive(Default)]
pub struct SearchState {
    pub query: String,
    /// Request keyboard focus for the title-bar search box on the next frame.
    pub focus: bool,
    /// Index of the keyboard-selected row in the flattened dropdown hit list.
    pub active: usize,
    /// Set when the user dismissed the dropdown (Esc / opened a result); cleared on typing.
    pub hide_dropdown: bool,
    /// Scroll the active row into view on the next dropdown frame (keyboard navigation).
    pub scroll_active: bool,
    /// Screen rects recorded by the dropdown each frame (title-bar box + dropdown panel).
    pub anchor: Option<egui::Rect>,
    pub dropdown: Option<egui::Rect>,
    /// egui id of the title-bar search TextEdit (to surrender focus after opening a hit).
    pub box_id: Option<egui::Id>,
    pub file_results: Vec<Value>,
    pub symbol_results: Vec<Value>,
    pub session_results: Vec<Value>,
    pub content_results: Vec<Value>,
    pub content_files_scanned: u64,
    pub content_truncated: bool,
    pub indexed: Option<u64>,
    pub error: Option<String>,
    pub loading: bool,
    /// Background parts still in flight for the current query (0..=4).
    pub pending_parts: u8,
    pub seq: u64,
    pub last_change: Option<Instant>,
    pub pending: bool,
}

#[derive(Default)]
pub struct ChangesState {
    pub scope: String,
    pub files: Vec<Value>,
    pub truncated: bool,
    pub loading: bool,
    /// When the in-flight `GitDiff` request started; drives the stuck-spinner timeout
    /// so a panicked/never-reporting worker cannot leave `loading` true forever.
    pub loading_since: Option<Instant>,
    pub error: Option<String>,
    pub seq: u64,
    pub last_change: Option<Instant>,
    pub pending: bool,
}

/// Give up on a `GitDiff` worker after this long and surface an error instead of
/// leaving the Changes panel stuck on "Loading".
pub const CHANGES_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default, Clone)]
pub struct CatalogState {
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub query: String,
    pub results: Vec<Value>,
    pub installed: Vec<Value>,
    pub detail: Option<Value>,
}

#[derive(Clone)]
pub struct ProfileView {
    pub id: String,
    pub name: String,
    pub note: String,
    pub website: String,
    pub kind: String,
    pub base_url: String,
    pub auth: String,
    pub model: String,
    /// Models selectable for this provider in the chat model picker (multi-select in the
    /// provider editor; the default `model` is used for new sessions).
    pub models: Vec<String>,
    pub has_key: bool,
    pub key_hint: String,
}

impl ProfileView {
    fn from_profile(p: &providers::ProviderProfile) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            note: p.note.clone(),
            website: p.website.clone(),
            kind: p.kind.clone(),
            base_url: p.base_url.clone(),
            auth: p.auth.clone(),
            model: p.model.clone(),
            models: p.models.clone(),
            has_key: !p.api_key.trim().is_empty(),
            key_hint: p.key_hint(),
        }
    }
}

#[derive(Clone, Default)]
pub struct ProfileDraft {
    pub editing_id: Option<String>,
    pub name: String,
    pub note: String,
    pub website: String,
    pub kind: String,
    pub base_url: String,
    pub auth: String,
    pub model: String,
    pub api_key: String,
    /// Masked hint of the already-saved key (shown while editing; blank input keeps it).
    pub key_hint: String,
    pub show_key: bool,
    pub busy: bool,
    pub error: Option<String>,
    pub models: Vec<String>,
    /// Models picked (multi-select) from `models`; saved with the profile and listed in the
    /// chat model picker. Fetched models are all picked automatically.
    pub picked: Vec<String>,
    pub models_loading: bool,
    pub models_seq: u64,
}

impl ProfileDraft {
    pub fn from_view(p: &ProfileView) -> Self {
        Self {
            editing_id: Some(p.id.clone()),
            name: p.name.clone(),
            note: p.note.clone(),
            website: p.website.clone(),
            kind: p.kind.clone(),
            base_url: p.base_url.clone(),
            auth: if p.kind == "anthropic" && p.auth == "bearer" { "bearer".into() } else { "x-api-key".into() },
            model: p.model.clone(),
            models: p.models.clone(),
            picked: p.models.clone(),
            key_hint: p.key_hint.clone(),
            ..Default::default()
        }
    }
    pub fn blank() -> Self {
        Self { kind: "anthropic".into(), auth: "x-api-key".into(), ..Default::default() }
    }
}

#[derive(Clone)]
pub struct ItemDraft {
    pub editing_id: Option<String>,
    pub title: String,
    pub goal: String,
    pub brief: String,
    pub project: String,
}

#[derive(Clone)]
pub struct PromptDraft {
    pub index: Option<usize>,
    pub title: String,
    pub text: String,
}

#[derive(Clone)]
pub struct BranchDraft {
    pub session: String,
    pub mode: String,
    pub seq: String,
}

#[derive(Clone)]
pub struct SessionMenu {
    pub id: String,
    pub last_seq: u64,
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Split {
    Side,
    Right,
    Terminal,
}

/// Continuation for a pending RPC response, keyed by request id (`c1`, `c2`, …).
pub enum Pending {
    GetState,
    GetEvents,
    /// Page in the window of events older than the currently loaded history.
    GetEventsOlder,
    Prompt,
    Approval { id: String, decision: String, feedback: Option<String> },
    /// Live policy mode switch sent to the running sidecar.
    SetPolicyMode { mode: String },
    Compact,
    ItemList,
    TaskList,
    Dispatch,
    TaskAction { verb: String },
    ItemSave { editing_id: Option<String> },
    ItemDelete { id: String },
    Other,
}

pub struct NativeApp {
    pub settings: UiSettings,
    pub cfg_dir: PathBuf,
    pub theme: ThemeId,
    pub theme_applied: Option<ThemeId>,
    pub state: ChatState,
    pub tx: Sender<UiMsg>,
    pub rx: Receiver<UiMsg>,
    pub rpc: Option<RpcHandle>,
    pub pending: HashMap<String, Pending>,
    pub next_req_id: u64,
    pub expecting_exit: bool,
    pub start_in_flight: u8,
    pub pending_prompt: Option<String>,
    pub pending_dispatch: Option<(String, Option<String>)>,
    /// Session history events loaded for this session (the newest window plus
    /// any older pages paged in). Kept separate from `state.events`, which is
    /// capped at `MAX_EVENTS` and also holds live events.
    pub history_events: Vec<Value>,
    pub started_resumed: bool,
    pub connecting: bool,
    pub start_error: String,
    // chrome
    pub sidebar_open: bool,
    pub right_open: bool,
    pub side_w: f32,
    pub right_w: f32,
    pub left_view: LeftView,
    pub right_tab: RightTab,
    pub activity_tab: ActivityTab,
    pub settings_open: bool,
    pub settings_page: SettingsPage,
    pub dragging_split: Option<Split>,
    // tabs & files
    pub tabs: Vec<Tab>,
    pub active_tab: String,
    pub files: HashMap<String, FileBuf>,
    // explorer
    pub root_path: Option<PathBuf>,
    pub tree_children: HashMap<String, Vec<fsops::DirEntryInfo>>,
    pub tree_expanded: HashSet<String>,
    pub tree_error: Option<String>,
    // sessions
    pub sessions: Vec<Value>,
    pub sessions_error: Option<String>,
    pub session_menu: Option<SessionMenu>,
    pub branch_dialog: Option<BranchDraft>,
    // composer
    pub composer_text: String,
    pub composer_mode: ComposerMode,
    pub task_item_id: Option<String>,
    pub model_popup: bool,
    pub ws_popup: bool,
    pub ws_path_input: String,
    pub ctx_popup: bool,
    pub composer_focus: bool,
    /// Sent prompts (oldest first) recalled with ↑ / ↓ in the composer.
    pub composer_history: Vec<String>,
    /// Index into `composer_history` while browsing it with ↑ / ↓ (None = editing live text).
    pub composer_hist_idx: Option<usize>,
    /// Text that was in the composer before history browsing started (restored on ↓ past newest).
    pub composer_draft: Option<String>,
    /// Move the composer caret to the end after a programmatic text change (history recall).
    pub composer_cursor_end: bool,
    // profiles / providers
    pub profiles: Vec<ProfileView>,
    pub providers_path: String,
    pub profile_draft: Option<ProfileDraft>,
    pub fetch_seq: u64,
    // trust / balance
    pub trust: Option<Value>,
    pub trust_error: Option<String>,
    pub balance: Option<Value>,
    pub balance_loading: bool,
    // title-bar search / changes
    pub search: SearchState,
    pub changes: ChangesState,
    pub file_index: Option<(PathBuf, Arc<SharedIndex>)>,
    pub symbol_index: Option<(PathBuf, Arc<SharedSymbolIndex>)>,
    // catalogs
    pub skills: CatalogState,
    pub plugins: CatalogState,
    // right panel
    pub item_search: String,
    pub item_modal: Option<ItemDraft>,
    pub task_detail: Option<String>,
    // terminal
    pub terminal: Terminal,
    pub terminal_open: bool,
    pub terminal_input: String,
    pub terminal_history: Vec<String>,
    pub terminal_hist_idx: Option<usize>,
    pub terminal_output: String,
    pub terminal_seq_seen: u64,
    pub terminal_error: Option<String>,
    pub terminal_height: f32,
    // debug (DAP) — worker thread snapshot + panel form state (persisted in UiSettings)
    pub debug: crate::debug::DebugBridge,
    pub debug_seq_seen: u64,
    pub debug_state: Value,
    pub debug_error: Option<String>,
    pub debug_program: String,
    pub debug_args: String,
    pub debug_adapter: String,
    pub debug_stop_on_entry: bool,
    pub debug_bps: Vec<settings::DebugBp>,
    pub debug_bp_path: String,
    pub debug_bp_line: String,
    pub debug_bp_cond: String,
    pub debug_bp_edit: Option<(usize, String)>,
    pub debug_expr: String,
    pub debug_watch_input: String,
    pub debug_frame: i64,
    // popup anchors (per-frame screen rects)
    pub model_anchor: Option<egui::Rect>,
    pub model_popup_rect: Option<egui::Rect>,
    pub ws_anchor: Option<egui::Rect>,
    pub ws_popup_rect: Option<egui::Rect>,
    pub ctx_anchor: Option<egui::Rect>,
    pub ctx_popup_rect: Option<egui::Rect>,
    pub subagent_anchor: Option<egui::Rect>,
    pub subagent_popup_rect: Option<egui::Rect>,
    pub subagent_popup: bool,
    // prompt template editor
    pub prompt_draft: Option<PromptDraft>,
    // approvals
    pub approval_feedback: String,
    pub approval_busy: bool,
    // misc
    pub last_clipboard_msg: Option<String>,
}

impl NativeApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        crate::platform::round_corners(cc);
        Self::with_ctx(&cc.egui_ctx)
    }

    /// Build the app state against an egui context (used by `new` and by headless UI tests).
    pub fn with_ctx(ctx: &egui::Context) -> Self {
        crate::fonts::install(ctx);
        let cfg_dir = settings::config_dir();
        let mut settings = UiSettings::load(&cfg_dir);
        // Layout migration (round 26): the right sidebar became the debugging panel and is
        // open by default; existing configs (layout_version < 2) are migrated once.
        if settings.layout_version < 2 {
            settings.layout_version = 2;
            settings.right_open = true;
            settings.right_w = Some(settings.right_w.unwrap_or(300.0).clamp(crate::ui::RIGHT_W_MIN, crate::ui::RIGHT_W_MAX));
            let _ = settings.save(&cfg_dir);
        }
        let theme = ThemeId::from_id(&settings.theme);
        i18n::set_lang(i18n::detect_lang(&settings.lang));
        theme.palette().install(ctx);
        let (tx, rx) = channel();
        let side_w = settings.side_w.unwrap_or(240.0).clamp(184.0, 360.0);
        let right_w = settings.right_w.unwrap_or(300.0).clamp(crate::ui::RIGHT_W_MIN, crate::ui::RIGHT_W_MAX);
        let left_view = LeftView::from_key(&settings.left_view);
        let mut app = Self {
            theme,
            theme_applied: Some(theme),
            sidebar_open: settings.sidebar_open,
            right_open: settings.right_open,
            side_w,
            right_w,
            left_view,
            right_tab: RightTab::Debug,
            activity_tab: ActivityTab::Problems,
            settings_open: false,
            settings_page: SettingsPage::Home,
            dragging_split: None,
            tabs: vec![Tab { id: "agent".into(), kind: TabKind::Agent, title: "Chat".into(), path: None }],
            active_tab: "agent".into(),
            files: HashMap::new(),
            root_path: None,
            tree_children: HashMap::new(),
            tree_expanded: HashSet::new(),
            tree_error: None,
            sessions: Vec::new(),
            sessions_error: None,
            session_menu: None,
            branch_dialog: None,
            composer_text: String::new(),
            composer_mode: ComposerMode::Chat,
            task_item_id: None,
            model_popup: false,
            ws_popup: false,
            ws_path_input: settings.last_workspace.clone(),
            ctx_popup: false,
            composer_focus: false,
            composer_history: Vec::new(),
            composer_hist_idx: None,
            composer_draft: None,
            composer_cursor_end: false,
            profiles: Vec::new(),
            providers_path: String::new(),
            profile_draft: None,
            fetch_seq: 0,
            trust: None,
            trust_error: None,
            balance: None,
            balance_loading: false,
            search: SearchState::default(),
            changes: ChangesState { scope: "working".into(), ..Default::default() },
            file_index: None,
            symbol_index: None,
            skills: CatalogState::default(),
            plugins: CatalogState::default(),
            item_search: String::new(),
            item_modal: None,
            task_detail: None,
            terminal: Terminal::default(),
            terminal_open: false,
            terminal_input: String::new(),
            terminal_history: Vec::new(),
            terminal_hist_idx: None,
            terminal_output: String::new(),
            terminal_seq_seen: 0,
            terminal_error: None,
            terminal_height: 190.0,
            debug: crate::debug::DebugBridge::spawn(),
            debug_seq_seen: 0,
            debug_state: crate::debug::idle_value(),
            debug_error: None,
            debug_program: settings.debug_program.clone(),
            debug_args: settings.debug_args.clone(),
            debug_adapter: settings.debug_adapter.clone(),
            debug_stop_on_entry: settings.debug_stop_on_entry,
            debug_bps: settings.debug_bps.clone(),
            debug_bp_path: String::new(),
            debug_bp_line: String::new(),
            debug_bp_cond: String::new(),
            debug_bp_edit: None,
            debug_expr: String::new(),
            debug_watch_input: String::new(),
            debug_frame: 0,
            model_anchor: None,
            model_popup_rect: None,
            ws_anchor: None,
            ws_popup_rect: None,
            ctx_anchor: None,
            ctx_popup_rect: None,
            subagent_anchor: None,
            subagent_popup_rect: None,
            subagent_popup: false,
            prompt_draft: None,
            approval_feedback: String::new(),
            approval_busy: false,
            last_clipboard_msg: None,
            state: ChatState::new(),
            tx,
            rx,
            rpc: None,
            pending: HashMap::new(),
            next_req_id: 0,
            expecting_exit: false,
            start_in_flight: 0,
            pending_prompt: None,
            pending_dispatch: None,
            history_events: Vec::new(),
            started_resumed: false,
            connecting: false,
            start_error: String::new(),
            settings,
            cfg_dir,
        };
        app.refresh_profiles();
        app.debug.set_watch(app.settings.debug_watch.clone());
        // Restore the last workspace if it still exists.
        let last = app.settings.last_workspace.clone();
        if !last.is_empty() && Path::new(&last).is_dir() {
            app.set_workspace(last, ctx);
        }
        // Load the data for whichever left-sidebar view is active on startup.
        match app.left_view {
            LeftView::Skills => app.load_skills(ctx),
            LeftView::Plugins => app.load_plugins(ctx),
            _ => {}
        }
        app
    }

    pub fn pal(&self) -> &'static Palette {
        self.theme.palette()
    }

    /// Collapse/expand a settings card header, remembered across restarts.
    pub fn toggle_section(&mut self, title: &str) {
        if let Some(i) = self.settings.collapsed_sections.iter().position(|s| s == title) {
            self.settings.collapsed_sections.remove(i);
        } else {
            self.settings.collapsed_sections.push(title.to_string());
        }
        self.save_settings();
    }

    pub fn save_settings(&mut self) {
        self.settings.sidebar_open = self.sidebar_open;
        self.settings.right_open = self.right_open;
        self.settings.side_w = Some(self.side_w);
        self.settings.right_w = Some(self.right_w);
        self.settings.left_view = self.left_view.key().to_string();
        self.settings.theme = self.theme.id().to_string();
        self.settings.debug_program = self.debug_program.clone();
        self.settings.debug_args = self.debug_args.clone();
        self.settings.debug_adapter = self.debug_adapter.clone();
        self.settings.debug_stop_on_entry = self.debug_stop_on_entry;
        self.settings.debug_bps = self.debug_bps.clone();
        let _ = self.settings.save(&self.cfg_dir);
    }

    pub fn set_theme(&mut self, id: ThemeId, ctx: &egui::Context) {
        self.theme = id;
        id.palette().install(ctx);
        self.theme_applied = Some(id);
        self.settings.theme = id.id().to_string();
        let _ = self.settings.save(&self.cfg_dir);
    }

    pub fn set_lang(&mut self, l: Lang, ctx: &egui::Context) {
        i18n::set_lang(l);
        self.settings.lang = l.code().to_string();
        let _ = self.settings.save(&self.cfg_dir);
        ctx.request_repaint();
    }

    pub fn root(&self) -> Option<PathBuf> {
        self.root_path.clone()
    }

    pub fn workspace_name(&self) -> String {
        let ws = &self.state.workspace;
        if ws.is_empty() {
            return String::new();
        }
        let p = ws.replace('\\', "/");
        let name = p.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
        if name.is_empty() { ws.clone() } else { name }
    }

    // ------------------------------------------------------------------ workspace

    pub fn open_workspace(&mut self, path: &str, ctx: &egui::Context) {
        let p = path.trim().to_string();
        if p.is_empty() {
            self.state.toast("warn", t("Enter a workspace folder path"));
            return;
        }
        match std::fs::canonicalize(&p) {
            Ok(c) if c.is_dir() => self.set_workspace(display_path(&c), ctx),
            Ok(_) => self.state.toast("error", format!("not a directory: {p}")),
            Err(e) => self.state.toast("error", format!("{p}: {e}")),
        }
    }

    /// Open the system folder picker on a background thread (the dialog is modal and
    /// blocking); the chosen folder comes back as `UiMsg::FolderPicked` and opens as the
    /// workspace.
    pub fn pick_workspace_folder(&mut self) {
        let initial = if !self.state.workspace.is_empty() {
            Some(PathBuf::from(self.state.workspace.clone()))
        } else if !self.ws_path_input.trim().is_empty() {
            Some(PathBuf::from(self.ws_path_input.trim().to_string()))
        } else {
            None
        };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let picked = crate::folder_picker::pick_folder(initial.as_deref());
            let _ = tx.send(UiMsg::FolderPicked(picked.map(|p| p.to_string_lossy().to_string())));
        });
    }

    pub fn set_workspace(&mut self, root: String, ctx: &egui::Context) {
        self.state.workspace = root.clone();
        self.settings.last_workspace = root.clone();
        self.settings.recent_workspaces.retain(|x| x != &root);
        self.settings.recent_workspaces.insert(0, root.clone());
        self.settings.recent_workspaces.truncate(6);
        let _ = self.settings.save(&self.cfg_dir);
        self.ws_path_input = root.clone();
        self.root_path = Path::new(&root).canonicalize().ok();
        self.tree_children.clear();
        self.tree_expanded.clear();
        self.tree_error = None;
        self.file_index = None;
        self.symbol_index = None;
        self.bulk_refresh(&root);
        self.refresh_trust();
        self.refresh_sessions(ctx);
        self.refresh_balance(ctx);
        self.refresh_changes(ctx);
    }

    fn bulk_refresh(&mut self, root: &str) {
        let p = PathBuf::from(root);
        match fsops::list_dir(&p, None) {
            Ok(entries) => {
                self.tree_children.insert(String::new(), entries);
            }
            Err(e) => self.tree_error = Some(e),
        }
    }

    pub fn refresh_explorer(&mut self) {
        let root = match &self.root_path {
            Some(r) => r.clone(),
            None => return,
        };
        let expanded: Vec<String> = self.tree_expanded.iter().cloned().collect();
        self.tree_children.clear();
        self.tree_error = None;
        match fsops::list_dir(&root, None) {
            Ok(e) => {
                self.tree_children.insert(String::new(), e);
            }
            Err(e) => self.tree_error = Some(e),
        }
        for rel in expanded {
            if let Ok(e) = fsops::list_dir(&root, Some(&rel)) {
                self.tree_children.insert(rel, e);
            }
        }
    }

    pub fn toggle_dir(&mut self, rel: &str) {
        if self.tree_expanded.contains(rel) {
            self.tree_expanded.remove(rel);
            return;
        }
        let Some(root) = self.root_path.clone() else { return };
        if !self.tree_children.contains_key(rel) {
            match fsops::list_dir(&root, Some(rel)) {
                Ok(e) => {
                    self.tree_children.insert(rel.to_string(), e);
                }
                Err(e) => self.tree_error = Some(e),
            }
        }
        self.tree_expanded.insert(rel.to_string());
    }

    // ------------------------------------------------------------------ tabs / files

    pub fn set_active_tab(&mut self, id: &str) {
        self.active_tab = id.to_string();
        if id == "terminal" {
            // Selecting the terminal tab must keep the terminal running (and
            // start it on first use); it must never bounce back to the chat.
            self.ensure_terminal_running();
        }
    }

    pub fn open_file(&mut self, path: &str) {
        let id = format!("file:{path}");
        if let Some(tab) = self.tabs.iter().find(|t| t.id == id) {
            self.active_tab = tab.id.clone();
            return;
        }
        let title = path.replace('\\', "/").rsplit('/').next().unwrap_or(path).to_string();
        self.tabs.push(Tab { id: id.clone(), kind: TabKind::File, title, path: Some(path.to_string()) });
        self.active_tab = id;
        self.load_file(path);
    }

    /// Normalise a path for tabs/files: absolute paths inside the workspace
    /// become workspace-relative (`/`-separated) so `fsops` can read them;
    /// everything else is returned with forward slashes.
    pub fn workspace_rel(&self, path: &str) -> String {
        let p = Path::new(path);
        if let Some(root) = &self.root_path {
            if let Ok(rel) = p.strip_prefix(root) {
                return rel.to_string_lossy().replace('\\', "/");
            }
            if let (Ok(rp), Ok(rr)) = (p.canonicalize(), root.canonicalize()) {
                if let Ok(rel) = rp.strip_prefix(&rr) {
                    return rel.to_string_lossy().replace('\\', "/");
                }
            }
        }
        path.replace('\\', "/")
    }

    pub fn open_file_at(&mut self, path: &str, line: usize, col: usize) {
        // Paths from debug frames (DAP) and diagnostics may be absolute.
        let path = self.workspace_rel(path);
        let path = path.as_str();
        self.open_file(path);
        if let Some(buf) = self.files.get_mut(path) {
            buf.jump = Some((line.max(1), col.max(1)));
        }
        self.active_tab = format!("file:{path}");
    }

    fn load_file(&mut self, path: &str) {
        let Some(root) = self.root_path.clone() else {
            self.files.insert(path.to_string(), FileBuf { error: Some("no workspace is open".into()), ..Default::default() });
            return;
        };
        let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        if matches!(ext.as_str(), "docx" | "pptx" | "xlsx") {
            let buf = match office_view::preview(&root, path) {
                Ok(view) => FileBuf { office: Some(view), ..Default::default() },
                Err(e) => FileBuf { error: Some(e), ..Default::default() },
            };
            self.files.insert(path.to_string(), buf);
            return;
        }
        let buf = match fsops::read_text(&root, path) {
            Ok(r) => FileBuf {
                content: r.content.clone(),
                original: r.content,
                dirty: false,
                truncated: r.truncated,
                size: r.size,
                ..Default::default()
            },
            Err(e) => FileBuf { error: Some(e), ..Default::default() },
        };
        self.files.insert(path.to_string(), buf);
    }

    pub fn close_tab(&mut self, id: &str) {
        if id == "agent" {
            return;
        }
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else { return };
        let gone = self.tabs.remove(idx);
        if gone.kind == TabKind::File {
            if let Some(p) = &gone.path {
                self.files.remove(p);
            }
        }
        if gone.kind == TabKind::Terminal {
            self.terminal.stop();
        }
        if self.active_tab == id {
            let next = self.tabs.get(idx.saturating_sub(1)).map(|t| t.id.clone()).unwrap_or_else(|| "agent".into());
            self.active_tab = next;
        }
    }

    pub fn active_file(&self) -> Option<(&str, &FileBuf)> {
        let tab = self.tabs.iter().find(|t| t.id == self.active_tab && t.kind == TabKind::File)?;
        let p = tab.path.as_deref()?;
        self.files.get(p).map(|b| (p, b))
    }

    pub fn save_active_file(&mut self) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == self.active_tab && t.kind == TabKind::File) else { return };
        let Some(path) = tab.path.clone() else { return };
        let Some(root) = self.root_path.clone() else { return };
        let Some(buf) = self.files.get(&path) else { return };
        if buf.truncated || buf.office.is_some() {
            return;
        }
        if !buf.dirty {
            return;
        }
        let content = buf.content.clone();
        match fsops::write_text(&root, &path, &content) {
            Ok(_) => {
                if let Some(buf) = self.files.get_mut(&path) {
                    buf.original = content;
                    buf.dirty = false;
                    buf.size = buf.original.len() as u64;
                }
                self.state.toast("success", tv("Saved {path}", &[("path", &path)]));
            }
            Err(e) => self.state.toast("error", tv("Save failed: {error}", &[("error", &e)])),
        }
    }

    // ------------------------------------------------------------------ sessions

    pub fn refresh_sessions(&mut self, ctx: &egui::Context) {
        if self.state.workspace.is_empty() {
            self.sessions.clear();
            return;
        }
        let root = self.state.workspace.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = (|| -> Result<Value, String> {
                let bin = sidecar::resolve_tessera_bin()?;
                let args: Vec<String> = vec!["sessions".into(), "list".into(), "--json".into(), "--cwd".into(), root];
                rpc::run_cli_json(&bin, &args)
            })();
            CliResult::Sessions(res)
        });
    }

    pub fn branch_session(&mut self, session: &str, upto: u64, mode: &str, ctx: &egui::Context) {
        let root = self.state.workspace.clone();
        let session = session.to_string();
        let mode = mode.to_string();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = (|| -> Result<Value, String> {
                let bin = sidecar::resolve_tessera_bin()?;
                let mut args: Vec<String> = vec!["sessions".into()];
                match mode.as_str() {
                    "fork" => args.extend(["fork".into(), session.clone(), "--upto".into(), upto.to_string()]),
                    "rewind" => args.extend(["rewind".into(), session.clone(), "--to".into(), upto.to_string()]),
                    other => return Err(format!("unknown mode `{other}` (use fork | rewind)")),
                }
                args.extend(["--json".into(), "--cwd".into(), root]);
                rpc::run_cli_json(&bin, &args)
            })();
            CliResult::Branch(res)
        });
    }

    // ------------------------------------------------------------------ trust / balance

    pub fn refresh_trust(&mut self) {
        match &self.root_path {
            Some(root) => {
                self.trust = Some(trust_view(root));
                self.trust_error = None;
            }
            None => self.trust = None,
        }
    }

    pub fn set_trust(&mut self, trusted: bool) {
        let Some(root) = self.root_path.clone() else { return };
        let cfg = self.cfg_dir.clone();
        let r = if trusted {
            tessera_config::allow_workspace(&root, &cfg).map_err(|e| format!("failed to trust workspace: {e}"))
        } else {
            tessera_config::revoke_workspace(&root, &cfg).map(|_| ()).map_err(|e| format!("failed to revoke trust: {e}"))
        };
        match r {
            Ok(_) => {
                self.refresh_trust();
                self.state.toast("success", t(if trusted { "Workspace trusted — project config will load for new sessions" } else { "Workspace trust revoked" }));
            }
            Err(e) => self.state.toast("error", tv("Trust update failed: {error}", &[("error", &e)])),
        }
    }

    pub fn refresh_balance(&mut self, ctx: &egui::Context) {
        if self.state.workspace.is_empty() {
            return;
        }
        let root = self.state.workspace.clone();
        self.balance_loading = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = (|| -> Result<Value, String> {
                let bin = sidecar::resolve_tessera_bin()?;
                let args: Vec<String> = vec!["balance".into(), "--json".into(), "--cwd".into(), root];
                rpc::run_cli_json_lenient(&bin, &args)
            })();
            CliResult::Balance(res)
        });
    }

    // ------------------------------------------------------------------ provider profiles

    pub fn refresh_profiles(&mut self) {
        let list = providers::load_profiles(&self.cfg_dir);
        self.profiles = list.iter().map(ProfileView::from_profile).collect();
        self.providers_path = providers::providers_path(&self.cfg_dir).display().to_string();
    }

    pub fn save_profile_draft(&mut self, ctx: &egui::Context) {
        let Some(draft) = self.profile_draft.clone() else { return };
        // Models the chat picker offers for this provider: everything ticked in the editor;
        // if nothing was ticked, fall back to the default model so it stays selectable.
        let mut models = draft.picked.clone();
        if models.is_empty() && !draft.model.trim().is_empty() {
            models.push(draft.model.trim().to_string());
        }
        let payload = json!({
            "id": draft.editing_id.clone().unwrap_or_default(),
            "name": draft.name,
            "note": draft.note,
            "website": draft.website,
            "kind": draft.kind,
            "base_url": draft.base_url,
            "api_key": draft.api_key,
            "auth": draft.auth,
            "model": draft.model,
            "models": models,
        });
        match providers::upsert(&self.cfg_dir, &payload) {
            Ok(_) => {
                self.refresh_profiles();
                self.profile_draft = None;
                self.state.toast("success", t("Provider saved"));
                ctx.request_repaint();
            }
            Err(e) => {
                if let Some(d) = self.profile_draft.as_mut() {
                    d.error = Some(e);
                }
            }
        }
    }

    pub fn delete_profile(&mut self, id: &str) {
        match providers::delete(&self.cfg_dir, id) {
            Ok(_) => {
                self.refresh_profiles();
                if self.settings.provider == format!("profile:{id}") {
                    self.settings.provider = "mock".into();
                    self.settings.model.clear();
                    self.settings.active_profile_id = None;
                }
                self.state.toast("success", t("Provider deleted"));
            }
            Err(e) => self.state.toast("error", tv("Delete failed: {error}", &[("error", &e)])),
        }
    }

    pub fn fetch_models_for_draft(&mut self, ctx: &egui::Context) {
        let Some(draft) = self.profile_draft.clone() else { return };
        let kind = if draft.kind == "openai" { "openai" } else { "anthropic" };
        let base_url = draft.base_url.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            self.state.toast("warn", t("Enter the request URL first"));
            return;
        }
        let mut key = draft.api_key.trim().to_string();
        if key.is_empty() {
            if let Some(id) = &draft.editing_id {
                key = providers::load_profiles(&self.cfg_dir).into_iter().find(|p| &p.id == id).map(|p| p.api_key).unwrap_or_default();
            }
        }
        if key.is_empty() {
            self.state.toast("warn", t("Enter the API key first"));
            return;
        }
        let auth = providers::normalize_auth(kind, &draft.auth);
        self.fetch_seq += 1;
        let seq = self.fetch_seq;
        if let Some(d) = self.profile_draft.as_mut() {
            d.models_loading = true;
            d.models_seq = seq;
            d.error = None;
        }
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = (|| -> Result<Value, String> {
                let bin = sidecar::resolve_tessera_bin()?;
                let mut args: Vec<String> = vec!["models".into(), "--kind".into(), kind.into(), "--base-url".into(), base_url];
                if kind == "anthropic" && auth == "bearer" {
                    args.push("--bearer".into());
                }
                let out = rpc::hidden_command(&bin)
                    .args(&args)
                    .env("TESSERA_API_KEY", &key)
                    .stdin(std::process::Stdio::null())
                    .output()
                    .map_err(|e| format!("failed to run {}: {e}", bin.display()))?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let msg: String = stderr.trim().chars().take(300).collect();
                    return Err(if msg.is_empty() { "tessera models failed".into() } else { msg });
                }
                serde_json::from_slice::<Value>(&out.stdout).map_err(|e| format!("tessera models returned invalid JSON: {e}"))
            })();
            CliResult::FetchModels { seq, result: res }
        });
    }

    // ------------------------------------------------------------------ RPC requests

    pub fn rpc_request(&mut self, mut cmd: Value, pending: Pending) -> Option<String> {
        self.next_req_id += 1;
        let id = format!("c{}", self.next_req_id);
        if let Some(o) = cmd.as_object_mut() {
            o.insert("id".into(), Value::String(id.clone()));
        }
        let Some(rpc) = self.rpc.as_mut() else {
            self.state.toast("error", "no rpc session is running");
            return None;
        };
        if let Err(e) = rpc.send_line(&cmd.to_string()) {
            self.state.toast("error", e);
            return None;
        }
        self.pending.insert(id.clone(), pending);
        Some(id)
    }

    // ------------------------------------------------------------------ session control

    pub fn start_session(&mut self, resume: Option<String>, ctx: &egui::Context) {
        if self.connecting {
            return;
        }
        let ws = self.state.workspace.clone();
        if ws.is_empty() {
            self.start_error = t("Open a workspace folder first (use the workspace button in the composer).");
            return;
        }
        self.connecting = true;
        self.start_error.clear();
        self.active_tab = "agent".into();
        if self.state.connection == Connection::Connected || self.state.connection == Connection::Starting || self.rpc.is_some() {
            self.shutdown_rpc();
        }
        self.state.reset_timeline();
        // The sidecar's `get_state` response is the source of truth for the
        // policy label; until it arrives, fall back to the saved setting.
        self.state.policy_mode.clear();
        self.history_events.clear();
        self.state.connection = Connection::Starting;

        self.started_resumed = resume.is_some();
        let mut envs: Vec<(String, String)> = Vec::new();
        let provider = self.settings.provider.clone();
        let profile_id = provider.strip_prefix("profile:").map(str::to_string);
        let mut provider_arg = provider.clone();
        let mut base_url: Option<String> = None;
        let mut model: Option<String> = if self.settings.model.trim().is_empty() { None } else { Some(self.settings.model.trim().to_string()) };
        if let Some(pid) = &profile_id {
            match providers::resolve_start(&self.cfg_dir, pid) {
                Ok(sp) => {
                    provider_arg = sp.provider.clone();
                    base_url = Some(sp.base_url.clone());
                    if model.is_none() && !sp.model.trim().is_empty() {
                        model = Some(sp.model.clone());
                    }
                    if !sp.api_key.trim().is_empty() {
                        envs.push(("TESSERA_API_KEY".into(), sp.api_key.clone()));
                    }
                    envs.push((
                        "TESSERA_ANTHROPIC_AUTH".into(),
                        if sp.auth == "bearer" { "bearer".into() } else { "x-api-key".into() },
                    ));
                }
                Err(e) => {
                    self.connecting = false;
                    self.state.connection = Connection::Disconnected;
                    self.start_error = e.clone();
                    self.state.toast("error", tv("Failed to start session: {error}", &[("error", &e)]));
                    return;
                }
            }
        } else if !self.settings.base_url.trim().is_empty() {
            base_url = Some(self.settings.base_url.trim().to_string());
        }
        let opts = RpcStartOptions {
            cwd: ws,
            provider: Some(provider_arg),
            model,
            base_url,
            policy_mode: Some(self.settings.policy_mode.clone()),
            context_window: self.settings.context_window.trim().parse::<u64>().ok().filter(|n| *n > 0),
            no_verify: !self.settings.verify_gate,
            no_plan: !self.settings.plan_first,
            resume,
            profile_id: None,
        };
        self.expecting_exit = false;
        match rpc::spawn_rpc(&opts, &envs, ctx, self.tx.clone()) {
            Ok(handle) => {
                self.rpc = Some(handle);
                self.state.connection = Connection::Connected;
                self.start_in_flight = 2;
                self.rpc_request(json!({"type": "get_state"}), Pending::GetState);
                // Load the NEWEST window of the session history (`latest: true`):
                // long sessions can have far more than 4000 events, and the
                // legacy get_events returns the oldest slice first. Older pages
                // are paged in on demand from the "older events omitted" strip.
                self.rpc_request(
                    json!({"type": "get_events", "after_seq": 0, "limit": 4000, "latest": true}),
                    Pending::GetEvents,
                );
                self.refresh_orch();
                self.refresh_sessions(ctx);
            }
            Err(e) => {
                self.connecting = false;
                self.state.connection = Connection::Disconnected;
                self.start_error = e.clone();
                self.state.toast("error", tv("Failed to start session: {error}", &[("error", &e)]));
            }
        }
    }

    /// Ask the sidecar to shut down and close its stdin; the exit notice arrives via `UiMsg::Exit`.
    pub fn shutdown_rpc(&mut self) {
        if let Some(rpc) = self.rpc.as_mut() {
            self.expecting_exit = true;
            let _ = rpc.send_line("{\"type\":\"shutdown\"}");
            rpc.stdin.take(); // closing stdin lets `tessera rpc` exit cleanly on EOF
        }
    }

    pub fn stop_session(&mut self) {
        self.shutdown_rpc();
        self.state.connection = Connection::Disconnected;
        self.state.busy = false;
        self.state.stream.clear();
        self.state.pending_approvals.clear();
    }

    pub fn new_chat(&mut self) {
        if self.connecting {
            return;
        }
        self.stop_session();
        self.state.reset_timeline();
        self.history_events.clear();
        self.state.session_id = None;
        self.state.session = None;
        self.state.connection = Connection::Disconnected;
        self.active_tab = "agent".into();
    }

    /// Returns true when the text was accepted (and the composer can be cleared).
    pub fn send_prompt(&mut self, text: String, ctx: &egui::Context) -> bool {
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() || self.connecting {
            return false;
        }
        if self.composer_mode == ComposerMode::Task {
            let ok = self.dispatch_task(trimmed.clone(), ctx);
            if ok {
                self.remember_prompt(&trimmed);
            }
            return ok;
        }
        if self.state.connection != Connection::Connected {
            if self.state.workspace.is_empty() {
                self.state.toast("warn", t("Open a workspace folder first"));
                return false;
            }
            self.pending_prompt = Some(trimmed.clone());
            self.start_session(None, ctx);
            self.remember_prompt(&trimmed);
            return true;
        }
        if self.state.is_busy() {
            self.state.toast("warn", t("Tessera is still working — wait or press Stop first"));
            return false;
        }
        self.rpc_request(json!({"type": "prompt", "text": trimmed.clone()}), Pending::Prompt);
        self.remember_prompt(&trimmed);
        true
    }

    /// Record a sent prompt for ↑/↓ recall in the composer (consecutive duplicates collapse,
    /// history is capped at 200 entries).
    pub fn remember_prompt(&mut self, text: &str) {
        let t = text.trim();
        if !t.is_empty() && self.composer_history.last().map(|s| s.as_str()) != Some(t) {
            self.composer_history.push(t.to_string());
            if self.composer_history.len() > 200 {
                self.composer_history.remove(0);
            }
        }
        self.composer_hist_idx = None;
        self.composer_draft = None;
    }

    pub fn cancel_turn(&mut self) {
        self.rpc_request(json!({"type": "cancel"}), Pending::Other);
    }

    pub fn respond_approval(&mut self, id: &str, decision: &str, feedback: &str) {
        if self.approval_busy || id.is_empty() {
            return;
        }
        let fb = if decision == "deny_with_feedback" { feedback.trim().to_string() } else { String::new() };
        let mut cmd = json!({"type": "approval_response", "request_id": id, "decision": decision});
        if !fb.is_empty() {
            cmd["feedback"] = json!(fb);
        }
        self.approval_busy = true;
        let norm = if decision.starts_with("deny") { "deny" } else { decision }.to_string();
        let pending = Pending::Approval { id: id.to_string(), decision: norm, feedback: if fb.is_empty() { None } else { Some(fb) } };
        self.rpc_request(cmd, pending);
    }

    pub fn compact_context(&mut self) {
        self.rpc_request(json!({"type": "compact"}), Pending::Compact);
    }

    /// Policy mode actually enforced by the running sidecar (server state from
    /// `get_state` / the `set_policy_mode` response). Falls back to the saved
    /// setting when no session is connected.
    pub fn active_policy_mode(&self) -> &str {
        if self.state.connection == Connection::Connected && !self.state.policy_mode.is_empty() {
            &self.state.policy_mode
        } else {
            &self.settings.policy_mode
        }
    }

    /// Change the permission policy: persists it as the new session default and,
    /// when a session is running, asks the sidecar to switch the live policy for
    /// subsequent turns (`set_policy_mode`). The UI keeps showing the confirmed
    /// server mode (`state.policy_mode`) until the sidecar answers.
    pub fn set_policy_mode(&mut self, mode: &str) {
        if self.settings.policy_mode == mode {
            return;
        }
        self.settings.policy_mode = mode.to_string();
        let _ = self.settings.save(&self.cfg_dir);
        if self.state.connection == Connection::Connected && self.rpc.is_some() {
            self.rpc_request(
                json!({"type": "set_policy_mode", "mode": mode}),
                Pending::SetPolicyMode { mode: mode.to_string() },
            );
        }
    }

    /// Lowest event seq among the loaded history and live events (for paging
    /// older events with `get_events` + `before_seq`).
    fn oldest_loaded_seq(&self) -> Option<u64> {
        self.history_events
            .iter()
            .chain(self.state.events.iter())
            .filter_map(|e| e.get("seq").and_then(|v| v.as_u64()))
            .min()
    }

    /// Ask the sidecar for the page of events just older than the loaded window.
    pub fn request_older_events(&mut self) {
        if self.state.connection != Connection::Connected || !self.state.has_older {
            return;
        }
        let Some(first) = self.oldest_loaded_seq() else { return };
        self.rpc_request(
            json!({"type": "get_events", "limit": 4000, "before_seq": first}),
            Pending::GetEventsOlder,
        );
    }

    pub fn refresh_orch(&mut self) {
        if self.state.connection != Connection::Connected {
            return;
        }
        self.rpc_request(json!({"type": "item_list"}), Pending::ItemList);
        self.rpc_request(json!({"type": "task_list"}), Pending::TaskList);
    }

    pub fn dispatch_task(&mut self, prompt: String, ctx: &egui::Context) -> bool {
        if self.state.connection != Connection::Connected {
            if self.state.workspace.is_empty() {
                self.state.toast("warn", t("Open a workspace folder first"));
                return false;
            }
            self.pending_dispatch = Some((prompt, self.task_item_id.clone()));
            self.start_session(None, ctx);
            return true;
        }
        let mut cmd = json!({"type": "task_dispatch", "prompt": prompt});
        if let Some(id) = &self.task_item_id {
            cmd["item_id"] = json!(id);
        }
        self.rpc_request(cmd, Pending::Dispatch);
        true
    }

    pub fn task_action(&mut self, verb: &str, task_id: &str) {
        let cmd = json!({"type": format!("task_{verb}"), "task_id": task_id});
        self.rpc_request(cmd, Pending::TaskAction { verb: verb.to_string() });
    }

    pub fn save_item_draft(&mut self, draft: ItemDraft) {
        let editing = draft.editing_id.clone();
        let cmd = if let Some(id) = &editing {
            json!({"type": "item_update", "item_id": id, "title": draft.title, "goal": draft.goal, "brief": draft.brief, "projects": project_list(&draft.project)})
        } else {
            json!({"type": "item_create", "title": draft.title, "goal": draft.goal, "brief": draft.brief, "projects": project_list(&draft.project)})
        };
        self.rpc_request(cmd, Pending::ItemSave { editing_id: editing });
    }

    pub fn delete_item(&mut self, id: &str) {
        self.rpc_request(json!({"type": "item_delete", "item_id": id}), Pending::ItemDelete { id: id.to_string() });
    }

    // ------------------------------------------------------------------ RPC / background messages

    pub fn handle_msg(&mut self, msg: UiMsg, ctx: &egui::Context) {
        match msg {
            UiMsg::Record(v) => self.handle_record(v, ctx),
            UiMsg::Log { stream, line } => self.state.push_log(&stream, &line),
            UiMsg::Exit { pid, code, success } => {
                if self.rpc.as_ref().map(|r| r.pid) == Some(pid) {
                    self.rpc = None;
                }
                self.pending.clear();
                self.state.rpc_exit();
                self.connecting = false;
                if self.start_in_flight > 0 {
                    self.start_in_flight = 0;
                }
                if !self.expecting_exit && code.is_some() && code != Some(0) {
                    self.state.toast("warn", tv("Sidecar exited with code {code}", &[("code", &code.unwrap_or(0).to_string())]));
                }
                let _ = success;
                self.expecting_exit = false;
            }
            UiMsg::Cli(c) => self.handle_cli(c, ctx),
            UiMsg::FolderPicked(path) => {
                if let Some(p) = path {
                    self.open_workspace(&p, ctx);
                    self.ws_popup = false;
                }
                ctx.request_repaint();
            }
        }
    }

    fn handle_record(&mut self, record: Value, ctx: &egui::Context) {
        let rtype = record.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
        self.state.apply_record(&record);
        if rtype == "event" {
            if record.pointer("/event/type").and_then(|v| v.as_str()) == Some("turn/ended") {
                self.refresh_sessions(ctx);
            }
            return;
        }
        if rtype == "response" {
            let id = record.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if let Some(p) = self.pending.remove(&id) {
                self.handle_response(p, &record, ctx);
            }
        }
    }

    /// Insert or replace an orchestration task by id in `state.orch.tasks`.
    fn upsert_orch_task(&mut self, task: &Value) {
        let id = task.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if !id.is_empty() {
            if let Some(slot) = self.state.orch.tasks.iter_mut().find(|x| x.get("id").and_then(|v| v.as_str()) == Some(id.as_str())) {
                *slot = task.clone();
            } else {
                self.state.orch.tasks.push(task.clone());
            }
        }
    }

    /// Insert or replace an orchestration item by id in `state.orch.items`.
    fn upsert_orch_item(&mut self, item: &Value) {
        let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if !id.is_empty() {
            if let Some(slot) = self.state.orch.items.iter_mut().find(|x| x.get("id").and_then(|v| v.as_str()) == Some(id.as_str())) {
                *slot = item.clone();
            } else {
                self.state.orch.items.push(item.clone());
            }
        }
    }

    /// Apply a `FetchModels` CLI result to the profile draft when it is still
    /// the latest request (`seq` matches).
    fn apply_fetch_models(&mut self, seq: u64, result: Result<Value, String>) {
        if let Some(d) = self.profile_draft.as_mut() {
            if d.models_seq == seq {
                d.models_loading = false;
                match result {
                    Ok(v) => {
                        let models: Vec<String> = v
                            .get("models")
                            .and_then(|m| m.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|m| {
                                        m.get("id")
                                            .and_then(|x| x.as_str())
                                            .or_else(|| m.as_str())
                                            .map(str::to_string)
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let n = models.len();
                        d.models = models;
                        // Pick everything the provider offers by default; keep an explicit
                        // earlier selection if any of it still exists in the new list.
                        let keep: Vec<String> = d.picked.iter().filter(|m| d.models.contains(m)).cloned().collect();
                        d.picked = if keep.is_empty() { d.models.clone() } else { keep };
                        d.error = if n == 0 { Some(t("Fetch failed")) } else { None };
                        if n > 0 {
                            self.state.toast("success", tv("{n} model(s) fetched", &[("n", &n.to_string())]));
                        }
                    }
                    Err(e) => d.error = Some(e),
                }
            }
        }
    }

    /// Shared stale-response guard for the four search-panel result arms:
    /// returns false when a newer query has superseded `seq` (caller drops the
    /// response completely), otherwise marks this search part finished.
    fn accept_search_response(&mut self, seq: u64) -> bool {
        if self.search.seq != seq {
            return false;
        }
        self.finish_search_part();
        true
    }

    fn handle_response(&mut self, pending: Pending, resp: &Value, ctx: &egui::Context) {
        let ok = resp.get("success").and_then(|v| v.as_bool()).unwrap_or(false);
        let data = resp.get("data").cloned().unwrap_or(Value::Null);
        match pending {
            Pending::GetState => {
                if ok && !data.is_null() {
                    self.state.session_from_state(&data);
                }
                self.finish_start_step();
            }
            Pending::GetEvents => {
                if ok {
                    if let Some(events) = data.get("events").and_then(|v| v.as_array()) {
                        let has_older = data.get("has_more").and_then(|v| v.as_bool()).unwrap_or(false);
                        self.history_events = events.clone();
                        if !events.is_empty() {
                            // Only the newest window was fetched; `has_older` drives the
                            // "older events omitted" strip above the timeline.
                            self.state.hydrate_window(events, has_older);
                        } else {
                            self.state.has_older = false;
                        }
                    }
                }
                self.finish_start_step();
            }
            Pending::GetEventsOlder => {
                if ok {
                    let older: Vec<Value> = data.get("events").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                    let more = data.get("has_more").and_then(|v| v.as_bool()).unwrap_or(false);
                    if !older.is_empty() {
                        // Prepend the older page to the loaded history and re-fold
                        // history + live events so the timeline stays chronological.
                        let mut all: Vec<Value> = Vec::with_capacity(older.len() + self.history_events.len() + self.state.events.len());
                        all.extend(older);
                        all.extend(self.history_events.drain(..));
                        self.history_events = all.clone();
                        all.extend(self.state.events.iter().cloned());
                        self.state.hydrate_window(&all, more);
                    } else if !more {
                        self.state.has_older = false;
                    }
                } else if let Some(err) = resp.get("error").and_then(|v| v.as_str()) {
                    self.state.toast("error", err.to_string());
                }
            }
            Pending::SetPolicyMode { mode } => {
                if ok {
                    if let Some(pm) = data.get("policy_mode").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        self.state.policy_mode = pm.to_string();
                    }
                    self.state.toast("success", tv("Policy mode: {mode}", &[("mode", &mode)]));
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error").to_string();
                    // Sidecars that cannot switch the policy mid-session: restart the
                    // session with the same id so the new mode takes effect (the same
                    // path as "Apply to this session").
                    let sid = self.state.session_id.clone();
                    if !self.connecting && !self.state.is_busy() {
                        if let Some(sid) = sid {
                            self.start_session(Some(sid), ctx);
                        } else {
                            self.state.toast("error", tv("Policy mode change failed: {error}", &[("error", &err)]));
                        }
                    } else {
                        self.state.toast("error", tv("Policy mode change failed: {error}", &[("error", &err)]));
                    }
                }
            }
            Pending::Prompt => {}
            Pending::Approval { id, decision, feedback } => {
                self.approval_busy = false;
                if ok {
                    self.state.answer_approval(&id, &decision, feedback.as_deref());
                    self.approval_feedback.clear();
                }
            }
            Pending::Compact => {
                if ok {
                    let compacted = data.get("compacted").and_then(|v| v.as_bool()).unwrap_or(false);
                    if compacted {
                        let dropped = data.get("dropped_messages").and_then(|v| v.as_u64()).unwrap_or(0);
                        self.state.toast(
                            "success",
                            tv("Context compacted — {dropped} messages folded; usage refreshes on the next model call.", &[("dropped", &dropped.to_string())]),
                        );
                    } else {
                        self.state.toast("info", t("Nothing to compact yet."));
                    }
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.state.toast("error", tv("Compact failed: {error}", &[("error", err)]));
                }
            }
            Pending::ItemList => {
                if ok {
                    if let Some(items) = data.get("items").and_then(|v| v.as_array()) {
                        self.state.orch.items = items.clone();
                    }
                }
            }
            Pending::TaskList => {
                if ok {
                    if let Some(tasks) = data.get("tasks").and_then(|v| v.as_array()) {
                        self.state.orch.tasks = tasks.clone();
                    }
                }
            }
            Pending::Dispatch => {
                if ok {
                    if let Some(task) = data.get("task") {
                        self.upsert_orch_task(task);
                    }
                    if let Some(item) = data.get("item") {
                        self.upsert_orch_item(item);
                    }
                }
            }
            Pending::TaskAction { verb } => {
                if ok {
                    if let Some(task) = data.get("task") {
                        self.upsert_orch_task(task);
                    }
                    let _ = verb;
                }
            }
            Pending::ItemSave { editing_id } => {
                if ok {
                    if let Some(item) = data.get("item") {
                        self.upsert_orch_item(item);
                    }
                    self.item_modal = None;
                    self.state.toast("success", t(if editing_id.is_some() { "Item saved" } else { "Item created" }));
                }
            }
            Pending::ItemDelete { id } => {
                if ok {
                    self.state.orch.items.retain(|x| x.get("id").and_then(|v| v.as_str()) != Some(id.as_str()));
                    self.state.toast("success", t("Item deleted"));
                }
            }
            Pending::Other => {}
        }
        ctx.request_repaint();
    }

    fn finish_start_step(&mut self) {
        if self.start_in_flight == 0 {
            return;
        }
        self.start_in_flight -= 1;
        if self.start_in_flight == 0 {
            self.connecting = false;
            self.start_error.clear();
            let pid = self.rpc.as_ref().map(|r| r.pid).unwrap_or(0);
            let resumed = self.started_resumed;
            let mut msg = t("Session started");
            if resumed {
                if let Some(sid) = &self.state.session_id {
                    msg.push_str(&tv(" (resumed {session})", &[("session", sid)]));
                }
            }
            if pid > 0 {
                msg.push_str(&tv(" — pid {pid}", &[("pid", &pid.to_string())]));
            }
            self.state.toast("success", msg);
            if let Some(p) = self.pending_prompt.take() {
                self.send_prompt(p, &egui::Context::default());
            }
            if let Some((prompt, item_id)) = self.pending_dispatch.take() {
                let mut cmd = json!({"type": "task_dispatch", "prompt": prompt});
                if let Some(id) = item_id {
                    cmd["item_id"] = json!(id);
                }
                self.rpc_request(cmd, Pending::Dispatch);
            }
        }
    }

    fn handle_cli(&mut self, c: CliResult, ctx: &egui::Context) {
        match c {
            CliResult::Sessions(res) => match res {
                Ok(v) => {
                    let list = if let Some(arr) = v.as_array() {
                        arr.clone()
                    } else if let Some(arr) = v.get("sessions").and_then(|x| x.as_array()) {
                        arr.clone()
                    } else {
                        Vec::new()
                    };
                    self.sessions = list;
                    self.sessions_error = None;
                }
                Err(e) => self.sessions_error = Some(e),
            },
            CliResult::Balance(res) => {
                self.balance_loading = false;
                self.balance = Some(match res {
                    Ok(v) => v,
                    Err(e) => json!({"supported": false, "error": e}),
                });
            }
            CliResult::Branch(res) => match res {
                Ok(v) => {
                    let sid = v.get("session").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let events = v.get("events").and_then(|x| x.as_u64()).unwrap_or(0);
                    self.state.toast("success", format!("{} → {sid} ({events} events)", t("Forked")));
                    self.refresh_sessions(ctx);
                }
                Err(e) => self.state.toast("error", e),
            },
            CliResult::SkillsList(res) => {
                self.skills.loading = false;
                self.skills.loaded = true;
                match res {
                    Ok(v) => {
                        self.skills.installed = v.get("skills").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                        // Listing also refreshes the catalog search results (installed first).
                        self.skills.results = self.skills.installed.iter().map(|s| {
                            let mut o = s.clone();
                            o["source"] = json!("installed");
                            o["installed"] = json!(true);
                            o
                        }).collect();
                        self.skills.error = None;
                    }
                    Err(e) => self.skills.error = Some(e),
                }
            }
            CliResult::SkillsSearch { query, result } => {
                self.skills.loading = false;
                if self.skills.query == query {
                    match result {
                        Ok(v) => {
                            self.skills.results = v.get("results").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                            self.skills.error = None;
                        }
                        Err(e) => self.skills.error = Some(e),
                    }
                }
            }
            CliResult::SkillsChanged(res) => {
                self.skills.loading = false;
                match res {
                    Ok(_) => {
                        self.state.toast("success", t("Done"));
                        self.load_skills(ctx);
                    }
                    Err(e) => self.state.toast("error", e),
                }
            }
            CliResult::PluginsList(res) => {
                self.plugins.loading = false;
                self.plugins.loaded = true;
                match res {
                    Ok(v) => {
                        self.plugins.installed = v.get("plugins").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                        self.plugins.results = self.plugins.installed.clone();
                        self.plugins.error = None;
                    }
                    Err(e) => self.plugins.error = Some(e),
                }
            }
            CliResult::PluginsSearch { query, result } => {
                self.plugins.loading = false;
                if self.plugins.query == query {
                    match result {
                        Ok(v) => {
                            self.plugins.results = v.get("results").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                            self.plugins.error = None;
                        }
                        Err(e) => self.plugins.error = Some(e),
                    }
                }
            }
            CliResult::PluginsChanged(res) => {
                self.plugins.loading = false;
                match res {
                    Ok(_) => {
                        self.state.toast("success", t("Done"));
                        self.load_plugins(ctx);
                    }
                    Err(e) => self.state.toast("error", e),
                }
            }
            CliResult::FetchModels { seq, result } => {
                self.apply_fetch_models(seq, result);
            }
            CliResult::FileSearch { seq, query, result } => {
                // Part of the unified Search panel (Quick Open uses `QuickSearch`).
                // Stale responses (a newer query was typed) are dropped completely.
                if !self.accept_search_response(seq) {
                    return;
                }
                match result {
                    Ok(v) => {
                        let files = v.get("files").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                        self.search.indexed = v.get("indexed").and_then(|x| x.as_u64());
                        if self.search.query.trim() == query {
                            self.search.file_results = files;
                        }
                    }
                    Err(e) => {
                        if self.search.error.is_none() {
                            self.search.error = Some(e);
                        }
                    }
                }
            }
            CliResult::SymbolSearch { seq, query, result } => {
                if !self.accept_search_response(seq) {
                    return;
                }
                match result {
                    Ok(v) => {
                        let syms = v.get("symbols").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                        if self.search.indexed.is_none() {
                            self.search.indexed = v.get("indexed").and_then(|x| x.as_u64());
                        }
                        if self.search.query.trim() == query {
                            self.search.symbol_results = syms;
                        }
                    }
                    Err(e) => {
                        if self.search.error.is_none() {
                            self.search.error = Some(e);
                        }
                    }
                }
            }
            CliResult::ContentSearch { seq, query, result } => {
                if !self.accept_search_response(seq) {
                    return;
                }
                let _ = query;
                match result {
                    Ok(v) => {
                        self.search.content_results = v.get("matches").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                        self.search.content_truncated = v.get("truncated").and_then(|x| x.as_bool()).unwrap_or(false);
                        self.search.content_files_scanned = v.get("files_scanned").and_then(|x| x.as_u64()).unwrap_or(0);
                    }
                    Err(e) => {
                        self.search.content_results.clear();
                        if self.search.error.is_none() {
                            self.search.error = Some(e);
                        }
                    }
                }
            }
            CliResult::SessionSearch { seq, query, result } => {
                if !self.accept_search_response(seq) {
                    return;
                }
                let _ = query;
                match result {
                    Ok(v) => {
                        self.search.session_results = v.get("hits").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                    }
                    Err(e) => {
                        self.search.session_results.clear();
                        if self.search.error.is_none() {
                            self.search.error = Some(e);
                        }
                    }
                }
            }
            CliResult::GitDiff { scope, result } => {
                self.changes.loading = false;
                self.changes.loading_since = None;
                if self.changes.scope == scope {
                    match result {
                        Ok(v) => {
                            self.changes.files = v.get("files").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                            self.changes.truncated = v.get("truncated").and_then(|x| x.as_bool()).unwrap_or(false);
                            self.changes.error = None;
                        }
                        Err(e) => self.changes.error = Some(e),
                    }
                }
            }
        }
        ctx.request_repaint();
    }

    // ------------------------------------------------------------------ search / quick open / changes

    fn ensure_file_index(&mut self, root: &Path) -> Arc<SharedIndex> {
        if let Some((r, idx)) = &self.file_index {
            if r == root {
                return idx.clone();
            }
        }
        let idx = Arc::new(SharedIndex::with_watch(root));
        self.file_index = Some((root.to_path_buf(), idx.clone()));
        idx
    }

    fn ensure_symbol_index(&mut self, root: &Path) -> Arc<SharedSymbolIndex> {
        if let Some((r, idx)) = &self.symbol_index {
            if r == root {
                return idx.clone();
            }
        }
        let idx = Arc::new(SharedSymbolIndex::with_watch(root));
        self.symbol_index = Some((root.to_path_buf(), idx.clone()));
        idx
    }

    /// One background part of the global search finished: clear `loading` once all
    /// four parts for the current query have reported.
    fn finish_search_part(&mut self) {
        self.search.pending_parts = self.search.pending_parts.saturating_sub(1);
        self.search.loading = self.search.pending_parts > 0;
    }

    pub fn run_search(&mut self, ctx: &egui::Context) {
        let Some(root) = self.root_path.clone() else { return };
        let query = self.search.query.trim().to_string();
        self.search.seq += 1;
        let seq = self.search.seq;
        if query.is_empty() {
            self.search.file_results.clear();
            self.search.symbol_results.clear();
            self.search.content_results.clear();
            self.search.session_results.clear();
            self.search.error = None;
            self.search.pending_parts = 0;
            self.search.loading = false;
            return;
        }
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        // Kick off all four parts with the same sequence number; each result is merged
        // into its own list and the UI renders them in priority order
        // (files → symbols → text content → past sessions).
        self.search.pending_parts = 4;
        self.search.loading = true;
        self.search.error = None;
        self.search.file_results.clear();
        self.search.symbol_results.clear();
        self.search.content_results.clear();
        self.search.session_results.clear();
        // 1) files: index fuzzy search, re-ranked (exact name > prefix > contains > path > fuzzy)
        {
            let idx = self.ensure_file_index(&root);
            let q = query.clone();
            rpc::spawn_work(&ctx, tx.clone(), move || {
                let (files, indexed) = idx.search(&q, 80);
                let mut list: Vec<Value> = files.iter().map(|m| json!({"path": m.path, "score": m.score, "indices": m.matched_indices})).collect();
                rank_file_hits(&mut list, &q);
                CliResult::FileSearch { seq, query: q, result: Ok(json!({"files": list, "indexed": indexed})) }
            });
        }
        // 2) symbols
        {
            let sidx = self.ensure_symbol_index(&root);
            let q = query.clone();
            rpc::spawn_work(&ctx, tx.clone(), move || {
                let (syms, indexed) = sidx.search(&q, 40);
                let mut list: Vec<Value> = syms
                    .iter()
                    .map(|s| json!({"name": s.name, "kind": s.kind, "path": s.path, "line": s.line, "col": s.col}))
                    .collect();
                rank_symbol_hits(&mut list, &q);
                CliResult::SymbolSearch { seq, query: q, result: Ok(json!({"symbols": list, "indexed": indexed})) }
            });
        }
        // 3) text content (case-insensitive literal search across workspace files)
        {
            let q = query.clone();
            let root_c = root.clone();
            rpc::spawn_work(&ctx, tx.clone(), move || {
                let res = tessera_workspace::index::search_content(&root_c, &q, false, false, 120).map(|r| {
                    let matches: Vec<Value> = r.matches.iter().map(|m| json!({"path": m.path, "line": m.line, "col": m.col, "preview": m.preview})).collect();
                    json!({"matches": matches, "truncated": r.truncated, "files_scanned": r.files_scanned})
                });
                CliResult::ContentSearch { seq, query: q, result: res }
            });
        }
        // 4) past sessions
        {
            let q = query.clone();
            rpc::spawn_work(&ctx, tx, move || {
                let hits = tessera_workspace::sessions::search_sessions(&root, &q, 30);
                CliResult::SessionSearch { seq, query: q, result: Ok(json!({"hits": hits})) }
            });
        }
    }

    pub fn refresh_changes(&mut self, ctx: &egui::Context) {
        let Some(root) = self.root_path.clone() else { return };
        let scope = self.changes.scope.clone();
        self.changes.loading = true;
        self.changes.loading_since = Some(Instant::now());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            CliResult::GitDiff { scope: scope.clone(), result: Ok(crate::diff::git_diff_in(&root, Some(&scope))) }
        });
    }

    /// Clear a Changes request that never reported back (worker panicked or hung).
    /// Polled every frame via `poll_terminal`, which `ui::draw` calls unconditionally.
    pub fn check_changes_timeout(&mut self) {
        if !self.changes.loading || self.changes.pending {
            return;
        }
        let Some(since) = self.changes.loading_since else { return };
        if since.elapsed() >= CHANGES_TIMEOUT {
            self.changes.loading = false;
            self.changes.loading_since = None;
            self.changes.error = Some(t("Changes timed out").to_string());
        }
    }

    // ------------------------------------------------------------------ skills / plugins

    pub fn load_skills(&mut self, ctx: &egui::Context) {
        self.skills.loading = true;
        let root = self.root_path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cfg = tessera_workspace::config_dir();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let list = tessera_workspace::skills::list_installed(&root, &cfg);
            CliResult::SkillsList(serde_json::to_value(json!({"skills": list})).map_err(|e| e.to_string()))
        });
    }

    pub fn search_skills(&mut self, ctx: &egui::Context) {
        let root = self.root_path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cfg = tessera_workspace::config_dir();
        let q = self.skills.query.clone();
        self.skills.loading = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = tessera_workspace::skills::search(&root, &cfg, &q);
            CliResult::SkillsSearch { query: q, result: serde_json::to_value(json!({"results": res})).map_err(|e| e.to_string()) }
        });
    }

    pub fn skill_action(&mut self, name: Option<&str>, path: Option<&str>, url: Option<&str>, remove: bool, ctx: &egui::Context) {
        let root = self.root_path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cfg = tessera_workspace::config_dir();
        let name = name.map(str::to_string);
        let path = path.map(str::to_string);
        let url = url.map(str::to_string);
        self.skills.loading = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = if remove {
                tessera_workspace::skills::remove(&root, &cfg, name.as_deref().unwrap_or("")).map(|_| json!({}))
            } else {
                tessera_workspace::skills::install(&root, &cfg, name.as_deref(), path.as_deref(), url.as_deref()).map(|_| json!({}))
            };
            CliResult::SkillsChanged(res.map_err(|e| e.to_string()))
        });
    }

    pub fn load_plugins(&mut self, ctx: &egui::Context) {
        self.plugins.loading = true;
        let root = self.root_path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cfg = tessera_workspace::config_dir();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let list = tessera_workspace::plugins::list(&root, &cfg);
            CliResult::PluginsList(serde_json::to_value(json!({"plugins": list})).map_err(|e| e.to_string()))
        });
    }

    pub fn search_plugins(&mut self, ctx: &egui::Context) {
        let root = self.root_path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cfg = tessera_workspace::config_dir();
        let q = self.plugins.query.clone();
        self.plugins.loading = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = tessera_workspace::plugins::search(&root, &cfg, &q);
            CliResult::PluginsSearch { query: q, result: serde_json::to_value(json!({"results": res})).map_err(|e| e.to_string()) }
        });
    }

    pub fn plugin_action(&mut self, verb: &str, name: &str, ctx: &egui::Context) {
        let root = self.root_path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cfg = tessera_workspace::config_dir();
        let verb = verb.to_string();
        let name = name.to_string();
        self.plugins.loading = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = match verb.as_str() {
                "remove" => tessera_workspace::plugins::remove(&root, &cfg, &name).map(|_| json!({})),
                "enable" => tessera_workspace::plugins::set_enabled(&cfg, &name, true).map(|_| json!({})),
                "disable" => tessera_workspace::plugins::set_enabled(&cfg, &name, false).map(|_| json!({})),
                _ => tessera_workspace::plugins::install(&root, &cfg, Some(&name), None, None).map(|_| json!({})),
            };
            CliResult::PluginsChanged(res.map_err(|e| e.to_string()))
        });
    }

    // ------------------------------------------------------------------ debug (DAP)

    /// Copy the worker snapshot into the app when it changed. Returns true when
    /// a repaint is needed soon (changed, or a request is still in flight).
    pub fn poll_debug(&mut self) -> bool {
        let (seq, busy, state, err) = {
            let s = self.debug.snapshot.lock().unwrap();
            (s.seq, s.busy, s.state.clone(), s.error.clone())
        };
        let changed = seq != self.debug_seq_seen;
        if changed {
            self.debug_seq_seen = seq;
            self.debug_state = state;
            self.debug_error = err;
            let top = self.debug_state.pointer("/stopped/frame/id").and_then(|v| v.as_i64()).unwrap_or(0);
            let still = self
                .debug_state
                .get("frames")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().any(|f| f.get("id").and_then(|v| v.as_i64()) == Some(self.debug_frame)))
                .unwrap_or(false);
            if !still {
                self.debug_frame = top;
            }
        }
        changed || busy
    }

    pub fn debug_active_session(&self) -> Option<String> {
        self.debug_state.get("active_id").and_then(|v| v.as_str()).map(str::to_string)
    }

    pub fn debug_launch(&mut self) {
        let root = self
            .root_path
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let program = self.debug_program.trim().to_string();
        if program.is_empty() {
            self.debug_error = Some(t("Program is required"));
            return;
        }
        let bps = self.debug_bps.iter().map(|b| (b.path.clone(), b.line, b.condition.clone())).collect();
        self.debug_error = None;
        self.debug.launch(
            root,
            crate::debug::DebugLaunchParams {
                program,
                args: crate::debug::split_args(&self.debug_args),
                cwd: None,
                adapter: if self.debug_adapter.trim().is_empty() { None } else { Some(self.debug_adapter.clone()) },
                breakpoints: bps,
                stop_on_entry: self.debug_stop_on_entry,
            },
        );
        self.save_settings();
    }

    /// Drive the active (or given) debug session.
    pub fn debug_action(&mut self, action: &str, session_id: Option<String>) {
        let fid = if self.debug_frame > 0 { Some(self.debug_frame) } else { None };
        self.debug.action(action, None, fid, None, session_id);
    }

    pub fn debug_select_session(&mut self, id: &str) {
        self.debug.action("select", None, None, None, Some(id.to_string()));
    }

    pub fn debug_eval(&mut self, expr: String) {
        let expr = expr.trim().to_string();
        if expr.is_empty() {
            return;
        }
        let fid = if self.debug_frame > 0 { Some(self.debug_frame) } else { None };
        let sid = self.debug_active_session();
        self.debug.action("eval", Some(expr), fid, None, sid);
    }

    pub fn debug_toggle_bp(&mut self, path: &str, line: u32) {
        if let Some(i) = self.debug_bps.iter().position(|b| b.path == path && b.line == line) {
            self.debug_bps.remove(i);
        } else {
            self.debug_bps.push(settings::DebugBp { path: path.to_string(), line, condition: None });
        }
        self.debug_sync_bps();
    }

    pub fn debug_remove_bp(&mut self, idx: usize) {
        if idx < self.debug_bps.len() {
            self.debug_bps.remove(idx);
            if let Some((edit_idx, _)) = self.debug_bp_edit.take() {
                if edit_idx < idx {
                    self.debug_bp_edit = Some((edit_idx, String::new()));
                }
            }
            self.debug_sync_bps();
        }
    }

    pub fn debug_set_bp_condition(&mut self, idx: usize, cond: String) {
        if let Some(b) = self.debug_bps.get_mut(idx) {
            let c = cond.trim().to_string();
            b.condition = if c.is_empty() { None } else { Some(c) };
        }
        self.debug_sync_bps();
    }

    pub fn debug_add_bp(&mut self, path: String, line: u32, cond: Option<String>) {
        let path = path.trim().to_string();
        if path.is_empty() || line == 0 {
            return;
        }
        let cond = cond.and_then(|c| {
            let c = c.trim().to_string();
            if c.is_empty() { None } else { Some(c) }
        });
        if let Some(b) = self.debug_bps.iter_mut().find(|b| b.path == path && b.line == line) {
            b.condition = cond;
        } else {
            self.debug_bps.push(settings::DebugBp { path, line, condition: cond });
        }
        self.debug_sync_bps();
    }

    /// Persist breakpoints and push them to the active debug session (if any)
    /// so toggling a gutter breakpoint while stopped updates the adapter live.
    pub fn debug_sync_bps(&mut self) {
        self.save_settings();
        let has_active = self.debug_state.get("active_id").and_then(|v| v.as_str()).is_some();
        if has_active {
            if let Some(root) = self.root_path.clone() {
                let bps = self.debug_bps.iter().map(|b| (b.path.clone(), b.line, b.condition.clone())).collect();
                self.debug.set_breakpoints(root, self.debug_active_session(), bps);
            }
        }
    }

    pub fn debug_set_watch(&mut self, exprs: Vec<String>) {
        let cleaned: Vec<String> = exprs.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        self.settings.debug_watch = cleaned.clone();
        let _ = self.settings.save(&self.cfg_dir);
        self.debug.set_watch(cleaned);
    }

    // ------------------------------------------------------------------ terminal

    pub fn terminal_toggle(&mut self) {
        // A terminal editor tab exists → flip focus between it and the chat (VS Code style).
        if self.tabs.iter().any(|t| t.kind == TabKind::Terminal) {
            if self.active_tab == "terminal" {
                self.active_tab = "agent".into();
            } else {
                self.set_active_tab("terminal");
            }
            return;
        }
        // Otherwise toggle the terminal dock at the bottom of the right panel.
        self.terminal_open = !self.terminal_open;
        if self.terminal_open {
            self.right_open = true;
            self.ensure_terminal_running();
        }
        self.save_settings();
    }

    /// Open (or focus) the terminal as a full editor tab. The dock is hidden
    /// while the tab is active so the terminal is rendered only once.
    pub fn open_terminal_tab(&mut self) {
        if !self.tabs.iter().any(|t| t.kind == TabKind::Terminal) {
            self.tabs.push(Tab { id: "terminal".into(), kind: TabKind::Terminal, title: "Terminal".into(), path: None });
        }
        if self.terminal_open {
            self.terminal_open = false;
            self.save_settings();
        }
        self.ensure_terminal_running();
        self.active_tab = "terminal".into();
    }

    pub fn ensure_terminal_running(&mut self) {
        let running = self.terminal.shared.lock().map(|s| s.running).unwrap_or(false);
        if !running && self.root_path.is_some() {
            self.terminal_start();
        }
    }

    pub fn terminal_start(&mut self) {
        let Some(root) = self.root_path.clone() else {
            self.terminal_error = Some(t("Open a workspace first — the terminal starts in the workspace folder."));
            return;
        };
        self.terminal_error = None;
        if let Err(e) = self.terminal.start(&root, None, None) {
            self.terminal_error = Some(e.clone());
            self.state.toast("error", tv("Terminal failed to start: {error}", &[("error", &e)]));
        }
    }

    pub fn terminal_submit(&mut self) {
        let line = self.terminal_input.trim_end().to_string();
        if line.is_empty() {
            return;
        }
        let running = self.terminal.shared.lock().unwrap().running;
        if !running {
            self.terminal_start();
            if self.terminal_error.is_some() {
                return;
            }
        }
        if let Err(e) = self.terminal.write(&format!("{line}\n")) {
            self.terminal_error = Some(e);
            return;
        }
        self.terminal_history.push(line);
        self.terminal_hist_idx = None;
        self.terminal_input.clear();
    }

    pub fn poll_terminal(&mut self) -> bool {
        // `ui::draw` calls this once per frame; use it to reap a stuck Changes spinner.
        self.check_changes_timeout();
        let s = self.terminal.shared.lock().unwrap();
        if s.seq != self.terminal_seq_seen || s.output.len() != self.terminal_output.len() {
            self.terminal_seq_seen = s.seq;
            self.terminal_output = s.output.clone();
            self.terminal_error = None;
        }
        // Always report whether the shell is alive: the caller keeps a light repaint timer
        // running while it is, so output that arrives asynchronously shows up promptly.
        s.running
    }

    /// Copy text to the system clipboard (through egui's clipboard integration).
    pub fn copy_text(&mut self, ctx: &egui::Context, text: &str) {
        if text.is_empty() {
            return;
        }
        ctx.copy_text(text.to_string());
        self.state.toast("info", tv("Copied {text}", &[("text", text)]));
    }
}

pub fn display_path(p: &Path) -> String {
    let s = p.display().to_string();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

pub fn project_list(s: &str) -> Vec<String> {
    s.split('\n').map(|x| x.trim()).filter(|x| !x.is_empty()).map(str::to_string).collect()
}

/// Trust / effective-config view shown in Settings → Workspace trust (port of the host's `trust_view`).
pub fn trust_view(root: &Path) -> Value {
    let config_dir = tessera_config::default_config_dir();
    let eff = tessera_config::load_effective_in(root, &config_dir);
    json!({
        "root": display_path(root),
        "config_dir": config_dir.display().to_string(),
        "user_config_path": eff.user_config_path.display().to_string(),
        "project_config_path": eff.project_config_path.display().to_string(),
        "trusted": eff.trusted,
        "project_config_loaded": eff.project_config_loaded,
        "warnings": eff.warnings,
        "effective": {
            "provider": eff.config.provider,
            "model": eff.config.model,
            "planner_model": eff.config.planner_model,
            "verifier_model": eff.config.verifier_model,
            "policy_mode": eff.config.policy_mode,
            "context_window": eff.config.context_window,
            "plan_first": eff.config.plan_first,
            "no_verify": eff.config.no_verify,
            "scope_allow": eff.config.scope_allow,
            "verify_commands": eff.verify_commands(),
            "lsp_enabled": eff.config.lsp_enabled,
        },
    })
}

// ------------------------------------------------------------------ unified search ranking

/// Relevance tier of a search hit: exact name (0) > name prefix (1) > name contains (2)
/// > path contains (3) > other fuzzy match (4).
fn hit_tier(query: &str, name: &str, path: &str) -> u8 {
    let q = query.to_lowercase();
    let n = name.to_lowercase();
    if q.is_empty() {
        4
    } else if n == q {
        0
    } else if n.starts_with(&q) {
        1
    } else if n.contains(&q) {
        2
    } else if path.to_lowercase().contains(&q) {
        3
    } else {
        4
    }
}

/// Re-rank file hits by [`hit_tier`] (file name, then stem, then path), tie-broken by
/// the index score (higher first) and then by path length (shorter first).
fn rank_file_hits(hits: &mut [Value], query: &str) {
    hits.sort_by_key(|v| {
        let path = v.get("path").and_then(|x| x.as_str()).unwrap_or("");
        let name = path.rsplit('/').next().unwrap_or(path);
        let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
        let score = v.get("score").and_then(|x| x.as_i64()).unwrap_or(0);
        let tier = hit_tier(query, name, path).min(hit_tier(query, stem, path));
        (tier, -score, path.len())
    });
}

/// Re-rank symbol hits by [`hit_tier`] on the symbol name, then by name length.
fn rank_symbol_hits(hits: &mut [Value], query: &str) {
    hits.sort_by_key(|v| {
        let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("");
        let path = v.get("path").and_then(|x| x.as_str()).unwrap_or("");
        (hit_tier(query, name, path), name.chars().count())
    });
}

#[cfg(test)]
mod search_rank_tests {
    use super::*;

    #[test]
    fn file_hits_ranked_by_name_then_score() {
        let mut hits = vec![
            json!({"path": "src/other.rs", "score": 40}),
            json!({"path": "src/mailer.rs", "score": 5}),
            json!({"path": "src/email_list.rs", "score": 30}),
            json!({"path": "docs/mail.txt", "score": 10}),
        ];
        rank_file_hits(&mut hits, "mail");
        let order: Vec<&str> = hits.iter().map(|v| v["path"].as_str().unwrap()).collect();
        // exact stem "mail" > stem prefix ("mailer") > name contains ("email_list") > fuzzy-only
        assert_eq!(order, vec!["docs/mail.txt", "src/mailer.rs", "src/email_list.rs", "src/other.rs"]);
    }

    #[test]
    fn symbol_hits_ranked_by_tier_then_length() {
        let mut hits = vec![
            json!({"name": "handle_mail", "kind": "fn", "path": "a.rs", "line": 1, "col": 1}),
            json!({"name": "mailer", "kind": "fn", "path": "a.rs", "line": 2, "col": 1}),
            json!({"name": "mail", "kind": "fn", "path": "a.rs", "line": 3, "col": 1}),
        ];
        rank_symbol_hits(&mut hits, "mail");
        let order: Vec<&str> = hits.iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(order, vec!["mail", "mailer", "handle_mail"]);
    }
}
