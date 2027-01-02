//! Native Tea desktop application state + actions (no WebView, no JS).
//!
//! The UI thread owns this struct. Background threads (sidecar readers, CLI helpers,
//! search workers) send `UiMsg` values through a channel drained at the top of every
//! frame; each message requests a repaint so the UI reacts immediately.

use eframe::egui;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tea_host::sidecar::{self, RpcStartOptions};
use tea_host::{fsops, office_view, providers};
use tea_workspace::index::SharedIndex;
use tea_workspace::lock::{acquire_workspace_lock, default_lock_timeout, FileLockGuard};
use tea_workspace::symbols::SharedSymbolIndex;
use tea_workspace::text_file::TextFile;

use crate::i18n::{self, t, tv, Lang};
use crate::rpc::{self, CliResult, RpcHandle, UiMsg};
use crate::settings::{self, UiSettings};
use crate::state::{blockquote_lines, clamp_quote, compose_prompt_text, prefix_quote_block, ChatState, Connection, SideChatState, SideMessage, TeamState};
use crate::theme::{Palette, ThemeId};

/// The views of the left sidebar, picked from the activity rail at the far left
/// (icon strip: Skills · Plugins · Files · Source Control · Items · Memory · Chats).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LeftView {
    #[default]
    Skills,
    Plugins,
    Files,
    SourceControl,
    Items,
    Memory,
    /// Full-sidebar chat history + New chat manager (the dedicated Chats rail icon).
    Chats,
    /// Multi-agent fleet (Tea / Claude Code / Codex sessions) + detail view.
    Agents,
    /// Shared Team board (crate `tea-team`). Shown on the activity rail only when
    /// `UiSettings::team_view_placement` is `"activity_bar"`; with `"agents_tab"` the
    /// board lives in the Team tab of the Agents view instead.
    Team,
}

impl LeftView {
    /// Every left-sidebar view in the built-in activity-rail order (also the default order
    /// of the customizable rail).
    pub const ALL: [LeftView; 9] = [
        LeftView::Skills,
        LeftView::Plugins,
        LeftView::Files,
        LeftView::SourceControl,
        LeftView::Items,
        LeftView::Memory,
        LeftView::Chats,
        LeftView::Agents,
        LeftView::Team,
    ];

    pub fn key(self) -> &'static str {
        match self {
            LeftView::Skills => "skills",
            LeftView::Plugins => "plugins",
            LeftView::Files => "files",
            LeftView::SourceControl => "source_control",
            LeftView::Items => "items",
            LeftView::Memory => "memory",
            LeftView::Chats => "chats",
            LeftView::Agents => "agents",
            LeftView::Team => "team",
        }
    }
    /// Parse a persisted view key; `None` for unknown keys. The old `"changes"` value
    /// (round ≤ 30) maps to the renamed Source Control view.
    pub fn parse_key(s: &str) -> Option<LeftView> {
        match s.trim().to_ascii_lowercase().as_str() {
            "skills" => Some(LeftView::Skills),
            "plugins" => Some(LeftView::Plugins),
            "files" => Some(LeftView::Files),
            "changes" | "source_control" => Some(LeftView::SourceControl),
            "items" => Some(LeftView::Items),
            "memory" => Some(LeftView::Memory),
            "chats" => Some(LeftView::Chats),
            "agents" => Some(LeftView::Agents),
            "team" => Some(LeftView::Team),
            _ => None,
        }
    }
    /// Parse a persisted view key; unknown values fall back to Skills.
    pub fn from_key(s: &str) -> LeftView {
        Self::parse_key(s).unwrap_or(LeftView::Skills)
    }
    pub fn label_key(self) -> &'static str {
        match self {
            LeftView::Skills => "Skills",
            LeftView::Plugins => "Plugins",
            LeftView::Files => "Files",
            LeftView::SourceControl => "Source Control",
            LeftView::Items => "Items",
            LeftView::Memory => "Memory",
            LeftView::Chats => "Chats",
            LeftView::Agents => "Agents",
            LeftView::Team => "Team",
        }
    }
}

/// Canonical activity-rail order: keep the known keys in their persisted order (first
/// occurrence wins, unknown keys dropped), then append every missing view in the built-in
/// [`LeftView::ALL`] order so the stored order always names all nine views exactly once.
pub fn normalize_rail_order(raw: &[String]) -> Vec<LeftView> {
    let mut out: Vec<LeftView> = Vec::with_capacity(LeftView::ALL.len());
    for s in raw {
        if let Some(v) = LeftView::parse_key(s) {
            if !out.contains(&v) {
                out.push(v);
            }
        }
    }
    for v in LeftView::ALL {
        if !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

/// Canonical hidden-icon set: known keys only, deduplicated, and never all nine views
/// (at least one rail icon always stays visible).
pub fn normalize_rail_hidden(raw: &[String]) -> Vec<LeftView> {
    let mut out: Vec<LeftView> = Vec::new();
    for s in raw {
        if let Some(v) = LeftView::parse_key(s) {
            if !out.contains(&v) {
                out.push(v);
            }
        }
    }
    if out.len() >= LeftView::ALL.len() {
        out.truncate(LeftView::ALL.len() - 1);
    }
    out
}

/// The views actually drawn on the activity rail, top to bottom: `order` minus the
/// `hidden` views, with Team dropped while the Team board lives in the Agents view
/// (`team_in_rail == false`). Never empty.
pub fn rail_visible_views(order: &[LeftView], hidden: &[LeftView], team_in_rail: bool) -> Vec<LeftView> {
    let visible: Vec<LeftView> = order.iter().copied().filter(|v| !hidden.contains(v) && (*v != LeftView::Team || team_in_rail)).collect();
    if visible.is_empty() {
        return LeftView::ALL.to_vec();
    }
    visible
}

/// Right-click menu entries on the activity rail.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RailMenuAction {
    /// Hide one view's icon from the rail.
    Hide(LeftView),
    /// Open the "Customize sidebar icons" dialog.
    Customize,
    /// Restore the built-in icon order and show all icons again.
    Reset,
}

/// Open right-click menu on the activity rail (`view` = the right-clicked icon, or `None`
/// when the empty rail strip was right-clicked).
#[derive(Clone, Debug)]
pub struct RailMenu {
    pub view: Option<LeftView>,
    pub x: f32,
    pub y: f32,
    /// egui time when the menu was opened; the overlay must not treat the click that
    /// opened it as an outside-click that immediately dismisses it.
    pub opened_at: f64,
}

/// Tabs of the Problems / Events / Output dialog.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ActivityTab {
    Problems,
    Events,
    Output,
}

/// Small centered dialogs (round 31: the former right-panel Activity tabs and the former
/// Settings pages for session defaults / workspace trust / host status).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dialog {
    SessionDefaults,
    Trust,
    HostStatus,
    Problems,
    EventsOutput,
    Sources,
    /// Customize the activity-rail icons: show/hide each view, reorder them, reset defaults.
    SidebarIcons,
}

impl Dialog {
    pub fn title_key(self) -> &'static str {
        match self {
            Dialog::SessionDefaults => "New session settings",
            Dialog::Trust => "Workspace trust & configuration",
            Dialog::HostStatus => "Host, balance & session",
            Dialog::Problems => "Problems",
            Dialog::EventsOutput => "Events & output",
            // The Sources dialog is scoped (skills or plugins); `ui::sources::scope_title_key`
            // picks the actual title from `app.sources.scope`. This default is the skills title.
            Dialog::Sources => "Skill repositories",
            Dialog::SidebarIcons => "Customize sidebar icons",
        }
    }
}

/// Top-level title-bar menus (plus the `…` overflow holding the trailing menus when the
/// window is too narrow to show them all).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Menu {
    File,
    Edit,
    Run,
    Help,
    Overflow,
}

impl Menu {
    pub fn key(self) -> &'static str {
        match self {
            Menu::File => "file",
            Menu::Edit => "edit",
            Menu::Run => "run",
            Menu::Help => "help",
            Menu::Overflow => "overflow",
        }
    }
}

/// Commands in the Run menu: compile / run / test the detected workspace project in an
/// external terminal window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProjectAction {
    Build,
    Run,
    Test,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SettingsPage {
    Home,
    Appearance,
    Providers,
    Prompts,
    Skills,
    Plugins,
    /// Installed MCP servers (user / trusted project / plugin-provided) and the
    /// Claude Code / Codex / DeepSeek marketplaces (Tools → MCP services).
    Mcp,
    /// Computer Use: master enable switch, system-input toggle and the
    /// per-application consent grants persisted in `cua_config.json`
    /// (Tools → Computer Use, next to MCP services).
    ComputerUse,
    AgentSession,
    Trust,
    Host,
    Agents,
    /// Agent Trace capture proxy settings and the entry point to the independent
    /// trace viewer window (Data → Agent Trace).
    AgentTrace,
    /// App version, `~/.tea` location and sidecar binary (last nav group "Tea").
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
    /// Side-by-side review of one AI file change (`diff:<path>`): before/after columns
    /// with Confirm / Revert actions. Drawn full width even while split mode is on.
    Diff,
    /// Built-in catalog detail page (skill / plugin / MCP server market or installed row),
    /// opened from the compact Skills / Plugins / MCP lists like a VS Code extension tab.
    Catalog,
}

#[derive(Clone, Debug)]
pub struct Tab {
    pub id: String,
    pub kind: TabKind,
    pub title: String,
    pub path: Option<String>,
}

/// What the main column currently shows. Resolved once per frame by
/// [`NativeApp::resolve_surface`] from `left_view` + `active_tab` + `split_file` +
/// `agents.selected`, so the renderer dispatches on one explicit value instead of
/// re-deriving the decision from independent flags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MainSurface {
    /// Chat column (chat alone, chat beside the split file pane, or the docked-chat hint).
    Chat,
    /// A file shown by the editor: the split-pane file in split mode, or the active file
    /// tab in tabs mode (and the full-width editor while the chat is docked elsewhere).
    File { path: String },
    /// Side-by-side AI change review (`diff:<path>` tab).
    Diff { path: String },
    /// Catalog detail tab (key into `NativeApp::catalog_details`).
    Catalog { key: String },
    /// Selected agent detail in the Agents view.
    AgentDetail { key: String },
    /// New-agent form in the Agents view.
    NewAgentForm,
    /// Team board (activity-bar view, or the Agents view's Team tab).
    Team,
}

/// A file changed by a tool or command since the last accept or revert.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiChange {
    /// Workspace-relative path with forward slashes (normalized for matching).
    pub path: String,
    /// The tool that changed the file last.
    pub tool: String,
    /// Artifact handle of what the file held before the first of its pending changes
    /// (`None` for a brand-new file).
    pub handle: Option<String>,
    /// Commands do not save a pre-image. Only an explicit edit can enable undo.
    pub command_only: bool,
    /// False when the first edit created the file (no pre-image existed).
    pub existed: bool,
    pub call_id: String,
    /// Sequence number of the latest change for this path.
    pub seq: u64,
}

/// Normalize a change path for event matching: forward slashes and no leading `./`
/// (mirrors the sidecar's `change_accept` / `change_revert` normalization).
pub fn normalize_change_path(path: &str) -> String {
    let slashed = path.trim().replace('\\', "/");
    let mut s = slashed.as_str();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s.to_string()
}

/// Fingerprint/hash helper for the `ai_changes` cache key (FNV-1a 64-bit; keys are compared
/// for exact equality of the cheap summaries below, not used for security).
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn events_signature(list: &[Value]) -> (usize, Option<u64>, Option<u64>) {
    let seq = |v: &Value| v.get("seq").and_then(Value::as_u64);
    (list.len(), list.first().and_then(seq), list.last().and_then(seq))
}

/// O(1) signature of every input of [`fold_ai_changes`]. Within a session `state.events`
/// only grows by appending and shrinking from the front (plus explicit cache
/// invalidation on hydration/reset in this file), so `(len, first seq, last seq)` changes
/// on every mutation; `history_events` is only appended/prepended/cleared in the same
/// places. `session_fp`, the event-id set size and `last_seq` guard against a replaced
/// list coincidentally having the same shape.
#[derive(Clone, PartialEq, Eq)]
struct AiChangesKey {
    hist: (usize, Option<u64>, Option<u64>),
    live: (usize, Option<u64>, Option<u64>),
    session_fp: u64,
    known_seqs: usize,
    last_seq: u64,
}

impl AiChangesKey {
    fn new(history: &[Value], live: &[Value], session_id: Option<&str>, known_seqs: usize, last_seq: u64) -> Self {
        Self { hist: events_signature(history), live: events_signature(live), session_fp: fnv1a64(session_id.unwrap_or("").as_bytes()), known_seqs, last_seq }
    }
}

#[derive(Default)]
struct AiChangesCache {
    key: Option<AiChangesKey>,
    changes: Vec<AiChange>,
}

/// Fold history + live session events (both lists of `{seq, type, data}` envelopes) into
/// the pending AI changes: dedupe by `seq`, sort by `seq`, upsert on edits and non-Git commands, and
/// drop the path on `change/accepted` / `change/reverted`. Newest change first.
///
/// A path keeps the pre-image of its first pending change, so that the diff shows
/// everything that accepting or reverting is about.
fn fold_ai_changes(history: &[Value], live: &[Value]) -> Vec<AiChange> {
    let mut by_seq: BTreeMap<u64, &Value> = BTreeMap::new();
    for ev in history.iter().chain(live.iter()) {
        if let Some(seq) = ev.get("seq").and_then(|v| v.as_u64()) {
            by_seq.entry(seq).or_insert(ev);
        }
    }
    let mut pending: HashMap<String, AiChange> = HashMap::new();
    for ev in by_seq.values() {
        let etype = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let data = ev.get("data");
        match etype {
            "file/changed" | "workspace/changed" => {
                let Some(d) = data else { continue };
                let command = etype == "workspace/changed";
                let files = if command {
                    if d["from_git"] == true {
                        continue;
                    }
                    let Some(files) = d["files"].as_array() else { continue };
                    files.as_slice()
                } else {
                    std::slice::from_ref(d)
                };
                for file in files {
                    let Some(raw_path) = file["path"].as_str() else { continue };
                    let path = normalize_change_path(raw_path);
                    if path.is_empty() {
                        continue;
                    }
                    // A formatter after an edit keeps the edit's undo point. An edit
                    // after a command starts its own undo history at that first edit.
                    let first_edit = pending.remove(&path).filter(|c| !c.command_only);
                    let command_only = command && first_edit.is_none();
                    let (handle, existed) = match (file.get("original"), first_edit) {
                        (None, Some(first)) => (first.handle, first.existed),
                        (original, _) => {
                            let original = original.unwrap_or(file);
                            let handle = original["handle"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
                            (handle, original["existed"].as_bool().unwrap_or(true))
                        }
                    };
                    // The AI has put the file back itself: there is nothing left to review.
                    let original = if existed { handle.as_deref().map(Some) } else { Some(None) };
                    if original.is_some_and(|original| file.get("after").map(Value::as_str) == Some(original)) {
                        continue;
                    }
                    pending.insert(
                        path.clone(),
                        AiChange {
                            path,
                            tool: d["tool"].as_str().unwrap_or("").to_string(),
                            handle,
                            existed,
                            command_only,
                            call_id: d["call_id"].as_str().unwrap_or("").to_string(),
                            seq: ev["seq"].as_u64().unwrap_or(0),
                        },
                    );
                }
            }
            "change/accepted" | "change/reverted" => {
                if let Some(raw_path) = data.and_then(|d| d.get("path")).and_then(|v| v.as_str()) {
                    pending.remove(&normalize_change_path(raw_path));
                }
            }
            _ => {}
        }
    }
    let mut out: Vec<AiChange> = pending.into_values().collect();
    out.sort_by(|a, b| b.seq.cmp(&a.seq).then_with(|| a.path.cmp(&b.path)));
    out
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchScope {
    #[default]
    All,
    Files,
    Symbols,
    Content,
}

impl SearchScope {
    pub fn hint_key(self) -> &'static str {
        match self {
            SearchScope::All => "Search files, symbols, content…",
            SearchScope::Files => "Jump to file…",
            SearchScope::Symbols => "Go to symbol…",
            SearchScope::Content => "Search file content…",
        }
    }
}

/// Command palette (Ctrl+Shift+P) state: the typed query, the selected row in the
/// filtered command list, and a one-shot request to focus the input when it opens.
#[derive(Clone, Debug, Default)]
pub struct CmdPaletteState {
    pub query: String,
    pub sel: usize,
    /// Request keyboard focus for the palette input on the next frame (set on open and
    /// cleared once the TextEdit has been drawn).
    pub focus_input: bool,
    /// egui time the palette opened; a click from that same frame must not dismiss it.
    pub opened_at: f64,
}

#[derive(Default)]
pub struct SearchState {
    pub query: String,
    /// Scope selected by the shortcut that opened the command box. Background
    /// searches may still complete for every part, but only this scope is
    /// displayed/navigable until the user invokes a different shortcut.
    pub scope: SearchScope,
    /// Request keyboard focus for the title-bar search box on the next frame.
    pub focus: bool,
    /// Last observed focus state. Kept separately because egui may process
    /// Escape and clear the live TextEdit focus before the frame closure runs.
    pub focused: bool,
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
    pub last_change: Option<Instant>,
    pub pending: bool,
}

/// Give up on a `GitDiff` worker after this long and surface an error instead of
/// leaving the Changes panel stuck on "Loading".
pub const CHANGES_TIMEOUT: Duration = Duration::from_secs(30);
/// A sent prompt should make the sidecar emit `turn/started` promptly. If it never
/// does, the soft `awaiting_turn_start` latch is released after this grace period so the
/// composer and prompt queue cannot stay stuck in queue mode forever.
pub const AWAITING_TURN_START_TIMEOUT: Duration = Duration::from_secs(30);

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

/// Kind of a compact catalog row / detail tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CatalogKind {
    Skill,
    Plugin,
    McpInstalled,
    McpMarket,
    /// VS Code-compatible IDE extension (package.json contributes + JS/TS host).
    IdeExtension,
}

impl CatalogKind {
    pub fn key_prefix(self) -> &'static str {
        match self {
            CatalogKind::Skill => "skill",
            CatalogKind::Plugin => "plugin",
            CatalogKind::McpInstalled => "mcp-installed",
            CatalogKind::McpMarket => "mcp-market",
            CatalogKind::IdeExtension => "ide-ext",
        }
    }
}

/// Primary tab of the Plugins page: Agent plugins (`plugin.json`: skills/hooks/MCP/prompts)
/// and IDE extensions (VS Code `package.json` contributes + `vscode` API) are completely
/// separate catalogs with separate directories, state and loaders.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PluginsTab {
    #[default]
    Agent,
    Ide,
}

/// Open gear menu anchored to a compact list row.
#[derive(Clone)]
pub struct CatalogMenu {
    pub kind: CatalogKind,
    /// Row item payload (current state at click time).
    pub item: Value,
    /// Anchor position of the gear button; used for outside-click detection.
    pub anchor: egui::Rect,
}

/// Build the catalog row / detail payload for one IDE extension (installed or candidate).
/// `installed == false` marks an importable extension discovered in a local VS Code-family
/// extension directory; its `origin` is the source directory the UI installs from.
fn ide_ext_item(info: &tea_ext::ExtInfo, installed: bool, runtime: Option<&str>) -> Value {
    let mut item = info.detail_value();
    item["installed"] = json!(installed);
    item["enabled"] = json!(installed && info.enabled);
    item["removable"] = json!(installed);
    item["candidate"] = json!(!installed);
    item["source"] = json!(if installed { "VS Code" } else { "VS Code (local)" });
    item["ecosystem"] = json!("VS Code");
    item["author"] = json!(info.publisher);
    item["origin"] = json!(info.dir);
    item["runtime"] = json!(runtime.unwrap_or(""));
    item["compatibility_ok"] = json!(runtime.is_some());
    if let Some(existing) = item.get("content").and_then(|v| v.as_str()).map(str::to_string) {
        let mut content = existing;
        content.push_str("\n## Tea\n");
        content.push_str(&format!("- runtime: {}\n", runtime.unwrap_or("none (install Node.js or Bun, or set TEA_EXT_RUNTIME)")));
        content.push_str(&format!("- compatibility: {}\n", if runtime.is_some() { "compatible" } else { "requires a JavaScript runtime" }));
        item["content"] = json!(content);
    }
    item
}

/// Build the IDE extensions list payload on a background worker: installed extensions
/// from Tea's store plus importable candidates from local VS Code-family directories,
/// sorted installed-first, and the detected JavaScript runtime. Runs off the UI thread so
/// the first switch to the IDE extensions tab never freezes the window.
fn ide_extensions_snapshot(cfg_dir: std::path::PathBuf) -> Value {
    let store = tea_ext::ExtensionsStore::new(cfg_dir);
    let runtime = tea_ext::runtime_info();
    let mut rows: Vec<Value> = Vec::new();
    for e in store.list() {
        rows.push(ide_ext_item(&e, true, runtime.as_deref()));
    }
    // Never scan the developer's real VS Code installs in unit tests.
    let home = if cfg!(test) { None } else { tea_workspace::home_dir() };
    for c in store.scan_vscode_installed(home.as_deref()) {
        if c.installed {
            continue;
        }
        let info = tea_ext::ExtInfo::from_manifest(&c.manifest, &c.dir, false, "vscode");
        rows.push(ide_ext_item(&info, false, runtime.as_deref()));
    }
    rows.sort_by(|a, b| {
        let ka = (!a["installed"].as_bool().unwrap_or(false), a["name"].as_str().unwrap_or("").to_ascii_lowercase());
        let kb = (!b["installed"].as_bool().unwrap_or(false), b["name"].as_str().unwrap_or("").to_ascii_lowercase());
        ka.cmp(&kb)
    });
    json!({"rows": rows, "runtime": runtime})
}

/// A prompt queued client-side (sent while a turn is running / connecting, or
/// kept for retry when the sidecar rejected it). Images travel with the prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedPrompt {
    pub text: String,
    pub images: Vec<crate::images::PendingImage>,
}

impl QueuedPrompt {
    /// RPC `prompt` command with optional image attachments.
    pub fn command(&self) -> Value {
        let mut v = json!({"type": "prompt", "text": self.text});
        if !self.images.is_empty() {
            let imgs: Vec<Value> = self.images.iter().map(|i| json!({"path": i.path, "media_type": i.media_type})).collect();
            v["images"] = json!(imgs);
        }
        v
    }
}

/// RPC `side_question` command. The question id travels as the request `id` so the final
/// `side_question` response echoes it; streamed pieces arrive as `side_question_delta`
/// records (no id) and cancellation/reset are acknowledged separately.
pub fn side_question_command(id: &str, text: &str) -> Value {
    json!({"type": "side_question", "id": id, "text": text})
}

/// Connected skill / plugin repositories (sources) shown in the Sources dialog.
///
/// Connections are scoped: the Skills view / Settings → Skills manages skill repositories
/// (`scope == "skills"`) and the Plugins view / Settings → Plugins manages plugin
/// repositories (`scope == "plugins"`). The dialog only ever lists, connects, refreshes
/// and removes records of its current scope.
#[derive(Clone)]
pub struct SourcesState {
    /// Repository scope the dialog currently shows: `skills` or `plugins`
    /// (`tea_workspace::sources::SCOPE_SKILLS` / `SCOPE_PLUGINS`). Normalize with `scope_id`.
    pub scope: String,
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
    /// Connected sources of the current scope (`SourceRecord` JSON).
    pub list: Vec<Value>,
    /// Built-in presets of the current scope with their connected flag (`PresetInfo` JSON).
    pub presets: Vec<Value>,
    /// Free-form repository URL or local folder input (one target per line).
    pub add_input: String,
    /// Preset ids checked (multi-select) for the next batch connect.
    pub selected: std::collections::BTreeSet<String>,
    /// Targets currently being fetched / connected by a running batch.
    pub in_flight: Vec<String>,
    /// Screen rects of the dialog's buttons recorded each frame (`connect`,
    /// `select-all`, `connect-selected`, `preset-select:<id>`, `preset-connect:<id>`).
    /// Used by the headless UI tests to click the batch-connect controls.
    pub action_rects: HashMap<String, egui::Rect>,
}

impl Default for SourcesState {
    fn default() -> Self {
        Self {
            scope: tea_workspace::sources::SCOPE_SKILLS.to_string(),
            loaded: false,
            loading: false,
            error: None,
            list: Vec::new(),
            presets: Vec::new(),
            add_input: String::new(),
            selected: std::collections::BTreeSet::new(),
            in_flight: Vec::new(),
            action_rects: HashMap::new(),
        }
    }
}

impl SourcesState {
    /// Canonical scope (`skills` / `plugins`) of the dialog; unknown/empty values fall back
    /// to the skills scope (the default).
    pub fn scope_id(&self) -> &'static str {
        tea_workspace::sources::normalize_scope(&self.scope).unwrap_or(tea_workspace::sources::SCOPE_SKILLS)
    }
}

// ------------------------------------------------------------------ MCP services (Settings → MCP services)

/// Active tab of the Settings → MCP services page.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum McpTab {
    #[default]
    Installed,
    Market,
}

/// Where an installed MCP server comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpSource {
    /// `~/.tea/mcp_config.toml` (editable, enable/disable/delete).
    User,
    /// Trusted project `.tea/mcp_config.toml` (read-only).
    Project,
    /// Enabled plugin manifest (read-only; follow the plugin's enabled state).
    Plugin(String),
}

/// One row of the installed MCP servers list.
#[derive(Clone, Debug)]
pub struct McpInstalledRow {
    pub source: McpSource,
    /// Entry shown in the UI and used for connection tests. Plugin entries are converted
    /// to this shape (relative `cwd` already resolved against the plugin directory).
    pub entry: tea_config::McpServerEntry,
    /// Validation / name-conflict error; the server is inactive while set.
    pub error: Option<String>,
}

impl McpInstalledRow {
    pub fn name(&self) -> &str {
        self.entry.name.trim()
    }
    pub fn transport(&self) -> &'static str {
        if self.entry.url.as_deref().map(str::trim).is_some_and(|u| !u.is_empty()) {
            "http"
        } else {
            "stdio"
        }
    }
    pub fn is_user(&self) -> bool {
        matches!(self.source, McpSource::User)
    }
    /// Summary line: command plus args for stdio servers, or the endpoint URL.
    pub fn summary(&self) -> String {
        if self.transport() == "http" {
            self.entry.url.clone().unwrap_or_default()
        } else {
            let mut parts = vec![self.entry.command.trim().to_string()];
            parts.extend(self.entry.args.iter().cloned());
            parts.join(" ")
        }
    }
}

/// One tool reported by a successful MCP connection test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpTestTool {
    pub name: String,
    pub full_name: String,
    pub exposed: bool,
    pub description: String,
}

/// Result of "Test" on an MCP server row.
#[derive(Clone, Debug)]
pub enum McpTestResult {
    Running,
    Connected { transport: String, tools: Vec<McpTestTool>, server_info: Option<Value> },
    Failed(String),
}

/// Editable form state for adding / editing a user MCP server.
#[derive(Clone, Debug, Default)]
pub struct McpDraft {
    /// Original name when editing an existing user server (the name is fixed).
    pub editing: Option<String>,
    pub name: String,
    /// `"stdio"` or `"http"`.
    pub transport: String,
    pub command: String,
    /// One argument per line.
    pub args: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub env: Vec<(String, String)>,
    pub pass_env: String,
    pub inherit_env: bool,
    pub cwd: String,
    pub timeout_ms: String,
    pub allow_tools: String,
    pub oauth_enabled: bool,
    pub oauth_authorization_server: String,
    pub oauth_client_id: String,
    pub oauth_client_secret_env: String,
    pub oauth_client_secret: String,
    pub oauth_scopes: String,
    pub oauth_redirect_port: String,
    pub oauth_token_file: String,
    pub error: Option<String>,
}

impl McpDraft {
    pub fn blank() -> Self {
        Self { transport: "stdio".into(), ..Default::default() }
    }

    pub fn from_entry(entry: &tea_config::McpServerEntry) -> Self {
        let transport = if entry.url.as_deref().map(str::trim).is_some_and(|u| !u.is_empty()) { "http" } else { "stdio" };
        let oauth = entry.oauth.as_ref();
        Self {
            editing: Some(entry.name.trim().to_string()),
            name: entry.name.trim().to_string(),
            transport: transport.into(),
            command: entry.command.clone(),
            args: entry.args.join("\n"),
            url: entry.url.clone().unwrap_or_default(),
            headers: entry.headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            env: entry.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            pass_env: entry.pass_env.join("\n"),
            inherit_env: entry.inherit_env,
            cwd: entry.cwd.clone().unwrap_or_default(),
            timeout_ms: entry.timeout_ms.map(|v| v.to_string()).unwrap_or_default(),
            allow_tools: entry.allow_tools.as_ref().map(|v| v.join("\n")).unwrap_or_default(),
            oauth_enabled: oauth.is_some(),
            oauth_authorization_server: oauth.and_then(|o| o.authorization_server.clone()).unwrap_or_default(),
            oauth_client_id: oauth.and_then(|o| o.client_id.clone()).unwrap_or_default(),
            oauth_client_secret_env: oauth.and_then(|o| o.client_secret_env.clone()).unwrap_or_default(),
            oauth_client_secret: oauth.and_then(|o| o.client_secret.clone()).unwrap_or_default(),
            oauth_scopes: oauth.and_then(|o| o.scopes.as_ref()).map(|v| v.join(" ")).unwrap_or_default(),
            oauth_redirect_port: oauth.and_then(|o| o.redirect_port).map(|p| p.to_string()).unwrap_or_default(),
            oauth_token_file: oauth.and_then(|o| o.token_file.clone()).unwrap_or_default(),
            error: None,
        }
    }

    /// Parse the form into a validated config entry. `existing` supplies the preserved
    /// `enabled` flag when editing an existing server.
    pub fn to_entry(&self, existing: Option<&tea_config::McpServerEntry>) -> Result<tea_config::McpServerEntry, String> {
        let name = match &self.editing {
            Some(orig) => orig.trim().to_string(),
            None => self.name.trim().to_string(),
        };
        if name.is_empty() {
            return Err(t("MCP server name is required"));
        }
        let mut entry = tea_config::McpServerEntry { name, enabled: existing.map(|e| e.enabled).unwrap_or(true), ..Default::default() };
        entry.timeout_ms = if self.timeout_ms.trim().is_empty() {
            None
        } else {
            Some(self.timeout_ms.trim().parse::<u64>().map_err(|_| t("Timeout must be whole milliseconds (for example 30000)"))?)
        };
        let allow_tools = mcp_split_tools(&self.allow_tools);
        entry.allow_tools = if allow_tools.is_empty() { None } else { Some(allow_tools) };
        if self.transport == "http" {
            if self.url.trim().is_empty() {
                return Err(t("Enter the server URL"));
            }
            entry.url = Some(self.url.trim().to_string());
            entry.headers = mcp_parse_kv_rows(&self.headers, true)?;
            if self.oauth_enabled {
                let redirect_port = if self.oauth_redirect_port.trim().is_empty() {
                    None
                } else {
                    Some(self.oauth_redirect_port.trim().parse::<u16>().map_err(|_| t("Redirect port must be a whole number between 0 and 65535"))?)
                };
                let scopes = mcp_split_list(&self.oauth_scopes);
                entry.oauth = Some(tea_config::McpOAuthEntry {
                    authorization_server: mcp_non_empty(&self.oauth_authorization_server),
                    client_id: mcp_non_empty(&self.oauth_client_id),
                    client_secret_env: mcp_non_empty(&self.oauth_client_secret_env),
                    client_secret: mcp_non_empty(&self.oauth_client_secret),
                    scopes: if scopes.is_empty() { None } else { Some(scopes) },
                    redirect_port,
                    token_file: mcp_non_empty(&self.oauth_token_file),
                });
            }
        } else {
            if self.command.trim().is_empty() {
                return Err(t("Enter a command for the stdio server"));
            }
            entry.command = self.command.trim().to_string();
            entry.args = self.args.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
            entry.env = mcp_parse_kv_rows(&self.env, false)?;
            entry.pass_env = mcp_split_list(&self.pass_env);
            entry.inherit_env = self.inherit_env;
            entry.cwd = mcp_non_empty(&self.cwd);
        }
        tea_config::mcp_config::validate_server(&entry)?;
        Ok(entry)
    }
}

fn mcp_non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

/// Split comma / whitespace separated names (`pass_env`, OAuth scopes).
fn mcp_split_list(s: &str) -> Vec<String> {
    s.split(|c: char| c.is_whitespace() || c == ',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// Split tool names given one per line or comma separated (`allow_tools`).
fn mcp_split_tools(s: &str) -> Vec<String> {
    s.split(['\n', '\r', ',']).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// Parse key/value form rows into a map (headers when `header` is true, otherwise env
/// variables). Empty rows (empty key and value) are skipped; duplicate keys are rejected
/// without echoing values.
fn mcp_parse_kv_rows(rows: &[(String, String)], header: bool) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for (k, v) in rows {
        let key = k.trim();
        if key.is_empty() {
            if v.is_empty() {
                continue;
            }
            return Err(t(if header { "Header name cannot be empty" } else { "Environment variable name cannot be empty" }));
        }
        if out.contains_key(key) {
            return Err(if header { tv("Duplicate header `{key}`", &[("key", key)]) } else { tv("Duplicate environment variable `{key}`", &[("key", key)]) });
        }
        out.insert(key.to_string(), v.clone());
    }
    Ok(out)
}

/// Cached marketplace listing for one ecosystem.
#[derive(Clone, Default)]
pub struct McpMarketState {
    pub entries: Vec<tea_workspace::mcp_market::McpMarketEntry>,
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
}

/// Settings → MCP services UI state.
pub struct McpUiState {
    pub tab: McpTab,
    pub installed: Vec<McpInstalledRow>,
    pub installed_loaded: bool,
    /// Workspace the installed list was built for (reloaded when the workspace changes).
    pub installed_workspace: Option<PathBuf>,
    pub installed_error: Option<String>,
    /// Path caption shown under the page toolbar (`.../mcp_config.toml`).
    pub config_path: String,
    pub test_results: HashMap<String, McpTestResult>,
    pub form: Option<McpDraft>,
    pub confirm_delete: Option<String>,
    /// Current marketplace ecosystem (`claude` / `codex` / `deepseek`).
    pub market_ecosystem: String,
    pub market: HashMap<String, McpMarketState>,
    pub market_query: String,
    /// Monotonic request tag: only the latest `McpMarket` response is applied.
    pub market_seq: u64,
    /// Required environment values typed for marketplace entries, keyed by entry id.
    pub market_env: HashMap<String, BTreeMap<String, String>>,
    /// Entry ids whose inline required-env form is expanded.
    pub market_env_open: HashSet<String>,
    /// Entry id whose "Replace existing server" confirmation is armed.
    pub market_replace_armed: Option<String>,
    /// Inline install errors keyed by marketplace entry id (never contain secrets).
    pub market_install_error: HashMap<String, String>,
    /// Screen rects of buttons/controls drawn by the MCP page (headless UI tests).
    pub action_rects: HashMap<String, egui::Rect>,
}

impl Default for McpUiState {
    fn default() -> Self {
        Self {
            tab: McpTab::Installed,
            installed: Vec::new(),
            installed_loaded: false,
            installed_workspace: None,
            installed_error: None,
            config_path: String::new(),
            test_results: HashMap::new(),
            form: None,
            confirm_delete: None,
            market_ecosystem: "claude".to_string(),
            market: HashMap::new(),
            market_query: String::new(),
            market_seq: 0,
            market_env: HashMap::new(),
            market_env_open: HashSet::new(),
            market_replace_armed: None,
            market_install_error: HashMap::new(),
            action_rects: HashMap::new(),
        }
    }
}

/// Raw plugin-contributed MCP entry parsed from a plugin manifest (same lenient shape
/// the CLI accepts).
#[derive(serde::Deserialize)]
struct PluginMcpEntry {
    #[serde(default)]
    name: String,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    allow_tools: Option<Vec<String>>,
    #[serde(default)]
    oauth: Option<PluginMcpOAuth>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    inherit_env: bool,
    #[serde(default)]
    pass_env: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(serde::Deserialize)]
struct PluginMcpOAuth {
    #[serde(default)]
    authorization_server: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    client_secret_env: Option<String>,
    #[serde(default)]
    scopes: Option<Vec<String>>,
    #[serde(default)]
    redirect_port: Option<u16>,
    #[serde(default)]
    token_file: Option<String>,
}

fn plugin_mcp_entry(value: &Value) -> Option<tea_config::McpServerEntry> {
    let entry: PluginMcpEntry = serde_json::from_value(value.clone()).ok()?;
    Some(tea_config::McpServerEntry {
        name: entry.name,
        command: entry.command.unwrap_or_default(),
        args: entry.args,
        url: entry.url.filter(|u| !u.trim().is_empty()),
        headers: Default::default(),
        oauth: entry.oauth.map(|o| tea_config::McpOAuthEntry {
            authorization_server: o.authorization_server,
            client_id: o.client_id,
            client_secret: o.client_secret,
            client_secret_env: o.client_secret_env,
            scopes: o.scopes,
            redirect_port: o.redirect_port,
            token_file: o.token_file,
        }),
        timeout_ms: entry.timeout_ms,
        allow_tools: entry.allow_tools,
        env: entry.env,
        inherit_env: entry.inherit_env,
        pass_env: entry.pass_env,
        cwd: entry.cwd,
        enabled: true,
    })
}

fn mcp_server_config(s: &tea_config::McpServerEntry) -> tea_mcp::McpServerConfig {
    tea_mcp::McpServerConfig {
        name: s.name.clone(),
        command: s.command.clone(),
        args: s.args.clone(),
        url: s.url.clone(),
        headers: s.headers.clone(),
        oauth: s.oauth.clone().map(|o| tea_mcp::McpOAuthConfig {
            authorization_server: o.authorization_server,
            client_id: o.client_id,
            client_secret: o.client_secret,
            client_secret_env: o.client_secret_env,
            scopes: o.scopes,
            redirect_port: o.redirect_port,
            token_file: o.token_file,
        }),
        timeout_ms: s.timeout_ms,
        allow_tools: s.allow_tools.clone(),
        env: s.env.clone(),
        inherit_env: s.inherit_env,
        pass_env: s.pass_env.clone(),
        cwd: s.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(PathBuf::from),
    }
}

/// Connect to one MCP server on a private tokio runtime and list its tools. Runs on a
/// worker thread (`rpc::spawn_work`), never on the UI thread.
fn mcp_test_connect(cfg: &tea_mcp::McpServerConfig) -> Result<Value, String> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().map_err(|e| format!("MCP test runtime: {e}"))?;
    rt.block_on(async move {
        let session = tea_mcp::McpSession::connect(cfg).await?;
        let transport = if cfg.url.as_deref().map(str::trim).is_some_and(|u| !u.is_empty()) { "http" } else { "stdio" };
        let tools: Vec<Value> = session
            .tools()
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "full_name": tea_mcp::full_tool_name(&session.name, &t.name),
                    "exposed": session.tool_allowed(&t.name),
                    "description": t.description,
                })
            })
            .collect();
        let server_info = session.server_info.clone();
        session.shutdown().await;
        Ok(json!({"transport": transport, "tools": tools, "server_info": server_info}))
    })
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

/// Inline rename dialog for one chat session (session menu → "Rename…").
#[derive(Clone)]
pub struct SessionRenameDialog {
    pub id: String,
    pub title: String,
}

#[derive(Clone)]
pub struct SessionMenu {
    pub id: String,
    pub last_seq: u64,
    pub x: f32,
    pub y: f32,
    /// egui time when the menu was opened; the overlay must not treat the click that
    /// opened it as an outside-click that immediately dismisses it.
    pub opened_at: f64,
}

/// Continuation for a pending RPC response, keyed by request id (`c1`, `c2`, …).
pub enum Pending {
    GetState,
    GetEvents,
    /// Page in the window of events older than the currently loaded history.
    GetEventsOlder,
    Prompt {
        /// Prompt text, kept so a rejected request can be re-queued instead of lost.
        text: String,
        /// Image attachments of the prompt (also re-queued on rejection).
        images: Vec<crate::images::PendingImage>,
    },
    Approval {
        id: String,
        decision: String,
        feedback: Option<String>,
    },
    /// Live policy mode switch sent to the running sidecar.
    SetPolicyMode {
        mode: String,
    },
    /// Live reasoning-effort switch (applies to the next turn of the running sidecar).
    SetReasoningEffort {
        effort: String,
    },
    /// Live per-tool-step timeout switch (`set_step_timeout`, 0 = no limit; applies
    /// to the next turn of the running sidecar).
    SetStepTimeout {
        secs: u32,
    },
    /// Live PTC-mode switch (`set_ptc_mode`; applies to the next turn of the
    /// running sidecar).
    SetPtcMode {
        enabled: bool,
    },
    /// Live layout-convention mode switch (`set_layout_mode`; applies to the
    /// next turn of the running sidecar).
    SetLayoutMode {
        mode: String,
    },
    ClearTaint,
    ApprovalsList,
    ApprovalRevoke,
    Compact,
    ItemList,
    TaskList,
    Dispatch,
    TaskAction {
        verb: String,
        id: String,
    },
    ItemSave {
        editing_id: Option<String>,
    },
    ItemDelete {
        id: String,
    },
    TaskDiff {
        id: String,
    },
    TaskApply,
    TaskSteer,
    /// `change_accept` response: marks the path accepted and toasts.
    ChangeAccept {
        path: String,
    },
    /// `change_revert` response: marks the path reverted, reloads open buffers and toasts.
    ChangeRevert {
        path: String,
        /// The text in the editor when the undo was requested.
        editor: Option<String>,
    },
    /// `artifact_read` response for a Diff tab: caches the pre-image content for `path`.
    ArtifactRead {
        path: String,
        handle: String,
    },
    Other,
}

struct PendingRpcStart {
    resume: Option<String>,
    since: Instant,
    force_killed: bool,
}

/// Which "send as soon as the new session is ready" slot the current `start_session`
/// call armed (`send_prompt` → `Prompt`, `dispatch_task` → `Dispatch`). Any other armed
/// slot belongs to an earlier start attempt and is dropped when the new session spawns so
/// it can never fire into an unrelated session.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StartPending {
    None,
    Prompt,
    Dispatch,
}

/// A detached sidecar that keeps running while another chat is shown. Created when
/// the user switches chats or starts a new chat: the child process, its stdin and its
/// reader threads stay alive, so a turn in flight keeps running and its events keep
/// landing in this session's own `.tea/sessions/<id>/events.jsonl` log. Selecting the
/// session again promotes this handle back into the active slot (no duplicate spawn,
/// no cancel); its records resume streaming into the timeline live.
pub struct BackgroundSession {
    pub handle: RpcHandle,
    /// Session id when known (from `get_state`, a live event, or the resume id).
    pub session_id: Option<String>,
    /// A turn is in flight (`turn/started` seen and not yet `turn/ended`) or a prompt
    /// was sent and the turn has not announced itself yet.
    pub busy: bool,
    /// Client-side queued follow-up prompts that belonged to this chat when it was
    /// detached; restored when the chat is shown again.
    pub queued_prompts: Vec<QueuedPrompt>,
    /// Deferred "compact now" request belonging to this chat.
    pub pending_compact: bool,
    /// Raw `approval_request` records that arrived while detached and are still
    /// unanswered; replayed so the approval card reappears when the user returns.
    pub pending_approvals: Vec<Value>,
    /// Raw `consent_request` response records that arrived while detached and are
    /// still unanswered; replayed so the consent card reappears on return.
    pub pending_consents: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloseIntent {
    Tab(String),
    App,
}

pub struct CloseConfirm {
    pub intent: CloseIntent,
    pub paths: Vec<String>,
}

/// Where the chat panel lives: the main column (default, the pre-existing layout), docked
/// at the bottom of the left sidebar, or a movable/resizable floating panel. Persisted in
/// `UiSettings::chat_dock`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ChatDock {
    #[default]
    Main,
    Sidebar,
    Float,
}

impl ChatDock {
    /// Stable settings key (`"main"` / `"sidebar"` / `"float"`).
    pub fn key(self) -> &'static str {
        match self {
            ChatDock::Main => settings::CHAT_DOCK_MAIN,
            ChatDock::Sidebar => settings::CHAT_DOCK_SIDEBAR,
            ChatDock::Float => settings::CHAT_DOCK_FLOAT,
        }
    }

    /// Parse a persisted dock key; unknown values fall back to `Main`.
    pub fn from_key(raw: &str) -> ChatDock {
        match settings::normalize_chat_dock(raw).as_str() {
            settings::CHAT_DOCK_SIDEBAR => ChatDock::Sidebar,
            settings::CHAT_DOCK_FLOAT => ChatDock::Float,
            _ => ChatDock::Main,
        }
    }
}

/// In-progress drag of a chat dock grip: the drop zones (sidebar / main area / float strip)
/// are derived from the pointer position when the button is released.
#[derive(Clone, Copy, Debug)]
pub struct ChatDrag {
    /// Latest pointer position while the drag is active.
    pub pointer: egui::Pos2,
    /// Dock the chat was dragged from.
    pub origin: ChatDock,
}

/// Open right-click menu of chat dock actions: screen position + open time (the right-click
/// that opened it is still in the same frame's input and must not dismiss the menu).
#[derive(Clone, Debug)]
pub struct ChatMenu {
    pub x: f32,
    pub y: f32,
    pub opened_at: f64,
}

/// Right-click context menu opened on the current global text selection. The selected
/// text is captured at open time so the menu actions survive even if the selection is
/// cleared by the click itself.
#[derive(Clone)]
pub struct SelectionContextMenu {
    pub x: f32,
    pub y: f32,
    pub text: String,
    pub opened_at: f64,
}

pub struct NativeApp {
    pub settings: UiSettings,
    pub cfg_dir: PathBuf,
    /// Startup milestones and per-frame timings (recorded by `ui::draw`, exposed through
    /// `ui_snapshot`; verbose `PERF app ...` lines only when `TEA_PERF` is set).
    pub perf: crate::perf::PerfMetrics,
    /// Agent Trace capture proxy (Claude Code / Codex loopback capture; see `trace_service`).
    #[allow(dead_code)] // read by the Agent Trace view UI (follow-up task)
    pub trace_capture: crate::trace_service::TraceCapture,
    pub theme: ThemeId,
    pub theme_applied: Option<ThemeId>,
    pub state: ChatState,
    pub tx: Sender<UiMsg>,
    pub rx: Receiver<UiMsg>,
    pub rpc: Option<RpcHandle>,
    /// Detached sidecars (session switch / new chat) that keep running in the
    /// background. Keyed by session id, or `pid:<pid>` for a brand-new sidecar whose
    /// `get_state` answer has not arrived yet (re-keyed as soon as the id is known).
    pub background: HashMap<String, BackgroundSession>,
    pending_rpc_start: Option<PendingRpcStart>,
    pub pending: HashMap<String, Pending>,
    pub next_req_id: u64,
    pub expecting_exit: bool,
    pub start_in_flight: u8,
    /// Session id requested at spawn / promote (`resume`), remembered so a sidecar can
    /// be keyed in `background` before its `get_state` response arrives.
    active_resume: Option<String>,
    /// Suppress the "Session started" toast while re-attaching a promoted background
    /// sidecar (the chat is continuing, not starting).
    suppress_start_toast: bool,
    /// Approval requests stashed while the session was in the background; re-applied
    /// after the `get_events` hydration response (which rebuilds `state` from history).
    pending_approval_restore: Vec<Value>,
    /// Computer Use consent requests stashed while the session was in the background;
    /// re-applied after the `get_events` hydration response, like approvals.
    pending_consent_restore: Vec<Value>,
    pub pending_prompt: Option<QueuedPrompt>,
    pub pending_dispatch: Option<(String, Option<String>)>,
    /// Session history events loaded for this session (the newest window plus
    /// any older pages paged in). Kept separate from `state.events`, which is
    /// capped at `MAX_EVENTS` and also holds live events.
    pub history_events: Vec<Value>,
    /// Memoized [`NativeApp::ai_changes`] fold (invalidated automatically via its event
    /// signature and explicitly on hydration / reset / session switch).
    ai_changes_cache: std::sync::Mutex<AiChangesCache>,
    pub started_resumed: bool,
    pub connecting: bool,
    pub start_error: String,
    // chrome
    pub sidebar_open: bool,
    pub side_w: f32,
    /// Where the chat panel is docked right now (main column / sidebar bottom / floating).
    pub chat_dock: ChatDock,
    /// Floating chat panel rect while `chat_dock == ChatDock::Float` (None = centred default).
    pub chat_float: Option<egui::Rect>,
    /// Share of the sidebar height given to the chat while docked in the sidebar (0.25..=0.75).
    pub chat_sidebar_ratio: f32,
    /// In-progress chat dock drag (grip handle), resolved into a drop zone on release.
    pub chat_drag: Option<ChatDrag>,
    /// Open right-click context menu for the chat dock actions.
    pub chat_menu: Option<ChatMenu>,
    /// Dock change requested by a chat panel header button; applied at the start of the next
    /// frame by `ui::draw` so the current frame never draws the chat twice (the header is
    /// drawn before the surface the chat is moving to).
    pub pending_chat_dock: Option<ChatDock>,
    /// Screen rects recorded each frame for the headless UI tests: the chat body (`None`
    /// when the chat is not drawn), the active chat drag grip, the sidebar/chat split sash,
    /// the dock buttons in the sidebar / floating chat headers, the floating chat move
    /// area + resize grip, and the open dock-menu entries (with their target dock).
    pub chat_panel_rect: Option<egui::Rect>,
    pub chat_handle_rect: Option<egui::Rect>,
    pub chat_sash_rect: Option<egui::Rect>,
    pub chat_dock_main_rect: Option<egui::Rect>,
    pub chat_dock_sidebar_rect: Option<egui::Rect>,
    pub chat_dock_float_rect: Option<egui::Rect>,
    pub chat_float_move_rect: Option<egui::Rect>,
    pub chat_float_resize_rect: Option<egui::Rect>,
    pub chat_menu_hits: Vec<(ChatDock, egui::Rect)>,
    pub left_view: LeftView,
    pub dialog: Option<Dialog>,
    /// Remembered top-left positions of floating (draggable, non-modal) windows, keyed by
    /// window id (`dialog-sources`, `settings-sheet`, `item`, `catalog-detail`, …). Positions
    /// start centered and are clamped back into the screen on every draw.
    pub floating_positions: HashMap<String, egui::Pos2>,
    /// Screen rects of the floating windows drawn in the last frame (used by headless tests
    /// to hit-test title rows and buttons).
    pub window_rects: HashMap<String, egui::Rect>,
    /// Screen rects and scroll state recorded by the pinned Skills/Plugins toolbars
    /// (headless tests verify the search box stays fixed while the list scrolls).
    pub skills_search_rect: Option<egui::Rect>,
    pub skills_list_rect: Option<egui::Rect>,
    pub skills_scroll_offset: f32,
    pub plugins_search_rect: Option<egui::Rect>,
    pub plugins_list_rect: Option<egui::Rect>,
    pub plugins_scroll_offset: f32,
    /// Screen rects of the Settings → Plugins → security-audit-plugin card buttons
    /// (`install` / `enable` / `disable` / `remove`), recorded each frame for the
    /// headless UI tests.
    pub audit_plugin_rects: HashMap<String, egui::Rect>,
    /// Screen rect of the "Skill repositories" / "Plugin repositories" toolbar entry inside
    /// the Skills / Plugins views, keyed by scope (`"skills"` / `"plugins"`), recorded for
    /// the headless UI tests to click it.
    pub sources_entry_rects: HashMap<String, egui::Rect>,
    /// Screen rects recorded by the full-sidebar Chats view (New chat button + history list),
    /// used by the headless UI tests to click them without hard-coded coordinates.
    pub chats_new_rect: Option<egui::Rect>,
    /// Screen rects recorded by Settings → Computer Use for headless tests:
    /// the enable checkbox, the system-input checkbox and each Revoke button
    /// keyed by app id.
    pub cua_enable_rect: Option<egui::Rect>,
    pub cua_system_input_rect: Option<egui::Rect>,
    pub cua_revoke_rects: Vec<(String, egui::Rect)>,
    pub chats_list_rect: Option<egui::Rect>,
    /// Visible session row rects and their trailing "…" action rects in the Chats view
    /// (`(session id, rect)`), recorded for headless tests.
    pub chats_row_rects: Vec<(String, egui::Rect)>,
    pub chats_more_rects: Vec<(String, egui::Rect)>,
    pub dialog_tab: ActivityTab,
    /// Window id to raise in `overlays::draw` on the next pass. Lets open paths that have no
    /// `egui::Context` at hand (e.g. `close_tab` on a dirty tab) still bring an already-open
    /// floating window back to the front.
    pub pending_window_raise: Option<&'static str>,
    pub settings_open: bool,
    /// Whether the settings sheet was the front-most window just before the current pointer
    /// press (captured at frame start, before the click on the main UI raises the main
    /// window). The rail gear closes settings when it was already in front, otherwise it
    /// brings it back to the front.
    pub settings_front_on_press: bool,
    /// Desktop outer position for the settings OS window (immediate viewport). Computed
    /// near the main window when settings opens so the new window appears on the same
    /// monitor; kept stable for the lifetime of the open window so the OS owns its position
    /// (the builder must not send a fresh `OuterPosition` every frame).
    pub settings_window_pos: Option<egui::Pos2>,
    /// Whether the settings OS window currently has OS focus / is in front of the main Tea
    /// window. Updated from the settings viewport's `ViewportInfo::focused` and pointer
    /// presses; clicking the main window clears it so the rail gear can tell "close the
    /// front-most settings window" from "bring a buried settings window back to the front".
    pub settings_window_front: bool,
    pub settings_page: SettingsPage,
    // title-bar menus
    pub menu_open: Option<Menu>,
    pub menu_title_rects: Vec<(Menu, egui::Rect)>,
    pub menu_popup_rect: Option<egui::Rect>,
    pub menu_item_hits: Vec<(Option<crate::ui::menu::MenuAction>, egui::Rect)>,
    /// Last focused widget, so Edit-menu commands (Undo / Cut / Copy / Paste / …) can
    /// restore the editor focus that the menu click surrendered.
    pub last_text_focus: Option<egui::Id>,
    /// One-shot: restore `last_text_focus` at the start of the next frame.
    pub focus_restore: bool,
    /// Key events queued by Edit-menu commands, injected into the input at the next frame.
    pub pending_edit_keys: Vec<egui::Event>,
    /// Independent OS debug window (eframe immediate viewport); closed → false, re-open
    /// from Run → Open debug window.
    pub debug_window_open: bool,
    /// Independent Agent Trace viewer window (eframe immediate viewport, separate from the
    /// debug window); opened from Settings → Agent Trace or `TEA_UI_STATE=trace=1`.
    pub trace_window_open: bool,
    /// Test knob: explicit `(claude_home, codex_home)` directories used by
    /// [`Self::reload_trace_sessions`] instead of the real user homes. `None` in normal use.
    pub trace_homes_override: Option<(PathBuf, PathBuf)>,
    /// Trace sessions listed for the current config dir / workspace (newest first).
    pub trace_sessions: Vec<crate::trace_service::TraceSessionSummary>,
    /// Session id selected in the trace viewer (`None` = no session selected yet).
    pub trace_selected_session: Option<String>,
    /// Records loaded on demand for the selected trace session.
    pub trace_records: Vec<tea_trace::TraceRecord>,
    /// `(path, file byte length, mtime_ms)` for the loaded trace snapshot so
    /// unchanged refreshes do not re-read and re-parse the entire JSONL file.
    trace_loaded_signature: Option<(String, u64, u64)>,
    /// Bumped whenever `trace_records` is replaced/cleared, so the trace viewer's
    /// derived caches (filtered indices, rows, pretty detail text) invalidate exactly.
    pub trace_records_version: u64,
    /// Keyword query filtering the selected session's trace records.
    pub trace_query: String,
    /// Active role filter (`""` = all roles; otherwise a [`tea_trace::TraceRecord::role_key`]).
    pub trace_role_filter: String,
    /// Index into `trace_records` of the record shown in the trace detail pane.
    pub trace_selected_record: Option<usize>,
    /// Screen rects recorded by the trace viewer for headless tests: session rows
    /// `(session id, rect)`, record rows `(record index, rect)` and role filter chips
    /// `(role key, rect; "" = All roles)`.
    pub trace_session_rects: Vec<(String, egui::Rect)>,
    pub trace_record_rects: Vec<(usize, egui::Rect)>,
    pub trace_role_rects: Vec<(String, egui::Rect)>,
    /// Screen rects of the Settings → Agent Trace controls for headless tests.
    pub trace_open_button_rect: Option<egui::Rect>,
    pub trace_capture_toggle_rect: Option<egui::Rect>,
    /// Per-frame caches for the Agent Trace viewer (filtered rows, row previews/search
    /// hits, pretty-printed detail sections), keyed by `trace_records_version` + query +
    /// role filter. Keeps steady-state repaints O(visible rows) instead of re-searching
    /// and re-serializing every record on every frame.
    pub(crate) trace_view: crate::ui::trace::TraceViewState,
    /// Screen rects of the theme-dot options drawn by Settings → Appearance (used by the
    /// headless UI tests to click a theme).
    pub theme_item_rects: Vec<(crate::theme::ThemeId, egui::Rect)>,
    /// Screen rects of the grouped page rows in the Settings nav (Appearance / Providers /
    /// … / About), recorded for the headless UI tests.
    pub settings_nav_rects: Vec<(SettingsPage, egui::Rect)>,
    /// Screen rect of the Settings nav "Back" row.
    pub settings_nav_back_rect: Option<egui::Rect>,
    /// Screen rects of the "File opening" option cards drawn by Settings → Appearance
    /// (`"split"` / `"tabs"`), recorded for the headless UI tests.
    pub file_mode_item_rects: Vec<(String, egui::Rect)>,
    /// Screen rects of clickable file references in the visible chat timeline, recorded by
    /// the Markdown renderer each frame (headless UI tests click these to open a file).
    pub link_rects: Vec<(crate::ui::markdown::FileLink, egui::Rect)>,
    // tabs & files
    pub tabs: Vec<Tab>,
    pub active_tab: String,
    /// Workspace-relative path shown in the right-hand file pane while file opening is in
    /// `"split"` mode (the default). `None` → the chat uses the full main column. In
    /// `"tabs"` mode `active_tab` decides what the main column shows instead.
    pub split_file: Option<String>,
    pub files: HashMap<String, FileBuf>,
    /// AI change review (Diff tabs): cached pre-image / current content per change path.
    pub diff_before: HashMap<String, String>,
    pub diff_after: HashMap<String, String>,
    /// Paths whose pre-image `artifact_read` RPC is still in flight.
    pub diff_loading: HashSet<String>,
    pub diff_before_error: HashMap<String, String>,
    pub diff_after_error: HashMap<String, String>,
    /// Local decision recorded when change_accept / change_revert succeeds
    /// (`"accepted"` | `"reverted"`).
    pub diff_decisions: HashMap<String, String>,
    /// Tool name cached when a Diff tab is opened (kept after the change leaves the
    /// pending list so the header chip stays meaningful).
    pub diff_tool: HashMap<String, String>,
    /// Sequence number of the change the cached pre-image belongs to; a newer
    /// `file/changed` for the same path invalidates the cached pre-image.
    pub diff_seq: HashMap<String, u64>,
    /// Screen rects recorded each frame for the headless UI tests: pending AI change rows
    /// `(path, rect)` in the Source Control sidebar and Diff header actions (`accept`,
    /// `revert`, `close`), plus the Diff tab / body rects.
    pub ai_change_rects: Vec<(String, egui::Rect)>,
    pub diff_button_rects: Vec<(String, egui::Rect)>,
    pub diff_view_rect: Option<egui::Rect>,
    pub diff_tab_rect: Option<egui::Rect>,
    /// Local CLI subscription detection (Claude Code / Codex). `None` while the
    /// background probe is running.
    pub cli_subs: Option<Vec<tea_agents::subscription::CliSubscription>>,
    pub close_confirm: Option<CloseConfirm>,
    pub revert_confirm: Option<crate::ui::revert_confirm::RevertConfirm>,
    // explorer
    pub root_path: Option<PathBuf>,
    pub tree_children: HashMap<String, Vec<fsops::DirEntryInfo>>,
    pub tree_expanded: HashSet<String>,
    pub tree_error: Option<String>,
    /// Workspace-relative paths recorded in `.tea/agent-files.jsonl` (created by
    /// the agent) — the explorer shows a small badge for them.
    pub agent_files: HashSet<String>,
    // sessions
    pub sessions: Vec<Value>,
    pub sessions_error: Option<String>,
    pub session_menu: Option<SessionMenu>,
    // activity-rail customization (drag to reorder, show / hide icons)
    /// Order of all left-sidebar views on the activity rail (hidden views keep their slot
    /// so re-showing them restores their position).
    pub rail_order: Vec<LeftView>,
    /// Left views hidden from the activity rail.
    pub rail_hidden: Vec<LeftView>,
    /// View currently being dragged on the rail (drag-reorder in progress).
    pub rail_drag: Option<LeftView>,
    /// Open right-click menu on the activity rail.
    pub rail_menu: Option<RailMenu>,
    /// Screen rects recorded each frame for headless tests: the rail icons, the open rail
    /// menu entries, the rail's "Customize" button, and the customize dialog's rows.
    pub rail_icon_rects: Vec<(LeftView, egui::Rect)>,
    pub rail_menu_hits: Vec<(RailMenuAction, egui::Rect)>,
    pub rail_customize_btn_rect: Option<egui::Rect>,
    pub rail_dialog_toggle_rects: Vec<(LeftView, egui::Rect)>,
    pub rail_dialog_up_rects: Vec<(LeftView, egui::Rect)>,
    pub rail_dialog_down_rects: Vec<(LeftView, egui::Rect)>,
    pub rail_dialog_reset_rect: Option<egui::Rect>,
    pub branch_dialog: Option<BranchDraft>,
    /// Open "Rename chat" dialog (session menu → Rename…), holding the draft text.
    pub session_rename: Option<SessionRenameDialog>,
    /// Session id awaiting the destructive "Delete chat" confirmation dialog.
    pub delete_session_confirm: Option<String>,
    // composer
    pub composer_text: String,
    pub composer_mode: ComposerMode,
    pub task_item_id: Option<String>,
    pub model_popup: bool,
    pub ws_popup: bool,
    /// True while the native OS folder picker spawned by `pick_workspace_folder` is open.
    /// Single-instance guard: re-triggering workspace selection raises the existing dialog
    /// instead of spawning a duplicate; cleared when `UiMsg::FolderPicked` arrives.
    pub folder_picker_open: bool,
    /// Which field receives the folder when the open picker returns.
    pub folder_picker_target: FolderPickTarget,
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
    /// True while an IME preedit (composition) is active in the composer, so plain Enter
    /// only confirms the composition instead of sending the message.
    pub composer_ime_active: bool,
    /// Soft "turn is about to start" latch between sending a prompt and `turn/started`,
    /// so a second Enter in that window queues instead of racing the sidecar.
    pub awaiting_turn_start: bool,
    /// When `awaiting_turn_start` was armed; drives the timeout in
    /// [`Self::check_awaiting_turn_start_timeout`] so a provider that never emits
    /// `turn/started` cannot leave the composer/queue latched forever.
    pub awaiting_since: Option<Instant>,
    /// Messages submitted while a turn is running; sent automatically when it ends
    /// (or immediately with Esc when idle).
    pub queued_prompts: Vec<QueuedPrompt>,
    /// Images attached to the next prompt (pasted from the clipboard or dropped
    /// onto the window). Cleared when the prompt is accepted/queued.
    pub pending_images: Vec<crate::images::PendingImage>,
    /// Decoded textures for thumbnails, keyed by attachment path (composer + timeline).
    pub image_textures: HashMap<String, egui::TextureHandle>,
    /// Attachment paths whose texture could not be decoded (avoid retrying every frame).
    pub image_texture_failed: HashSet<String>,
    /// Right-hand side-question panel state (see `ui/sidechat.rs`).
    pub side_chat: SideChatState,
    /// Right-click menu opened on a text selection (Add to conversation / Copy / Side question).
    pub selection_menu: Option<SelectionContextMenu>,
    pub selection_menu_rect: Option<egui::Rect>,
    /// Per-frame menu item hit rects: `(action key, rect)` where key is one of
    /// `selection_menu_add`, `selection_menu_copy`, `selection_menu_side`.
    pub selection_menu_hits: Vec<(String, egui::Rect)>,
    /// Composer quote card and its remove × button (headless test rects).
    pub composer_quote_rect: Option<egui::Rect>,
    pub composer_quote_remove_rect: Option<egui::Rect>,
    /// Screen rects recorded by the side-question panel: the panel itself, its header
    /// buttons (`reset` / `close`), its composer (`input` / `send` / `stop`) and each
    /// completed answer's "Quote to composer" button (`(message index, rect)`).
    pub side_chat_rect: Option<egui::Rect>,
    pub side_chat_reset_rect: Option<egui::Rect>,
    pub side_chat_close_rect: Option<egui::Rect>,
    pub side_chat_input_rect: Option<egui::Rect>,
    pub side_chat_send_rect: Option<egui::Rect>,
    pub side_chat_stop_rect: Option<egui::Rect>,
    pub side_chat_quote_rects: Vec<(usize, egui::Rect)>,
    /// Connected repositories dialog state (Skills / Plugins views).
    pub sources: SourcesState,
    /// A manual "Compact now" requested while a turn was running: runs on turn end.
    pub pending_compact: bool,
    /// When the last queued/deferred request was rejected with "turn already running"
    /// (the sidecar was still finishing turn-end hooks), retry draining at this instant.
    pub drain_retry_at: Option<Instant>,
    /// Composer agent-permissions popover (opened from the shield chip).
    pub policy_popup: bool,
    pub policy_anchor: Option<egui::Rect>,
    pub policy_popup_rect: Option<egui::Rect>,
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
    // command palette (Ctrl+Shift+P)
    pub cmd_palette: Option<CmdPaletteState>,
    /// Screen rects recorded each frame for the headless UI tests: the palette panel and
    /// its visible rows `(index into the filtered command list, row rect)`.
    pub cmd_palette_rect: Option<egui::Rect>,
    pub cmd_palette_row_rects: Vec<(usize, egui::Rect)>,
    pub file_index: Option<(PathBuf, Arc<SharedIndex>)>,
    pub symbol_index: Option<(PathBuf, Arc<SharedSymbolIndex>)>,
    // catalogs
    pub skills: CatalogState,
    pub plugins: CatalogState,
    /// Active primary tab of the Plugins page (Agent plugins vs IDE extensions).
    pub plugins_tab: PluginsTab,
    /// Installed + locally importable VS Code IDE extensions (separate from `plugins`).
    pub ide_ext: CatalogState,
    /// Detected external JS runtime (cached; `None` when Node/Bun is missing).
    pub ide_ext_runtime: Option<String>,
    /// Catalog detail tab payloads keyed by tab id (`catalog:<kind>:<name>`).
    pub catalog_details: HashMap<String, Value>,
    /// Open gear menu on a Skills / Plugins / MCP row.
    pub catalog_menu: Option<CatalogMenu>,
    /// Per-frame row hit rects for headless UI tests: `(row key, rect)`.
    pub catalog_row_rects: Vec<(String, egui::Rect)>,
    /// Per-frame gear menu item rects: `(action key, rect)`.
    pub catalog_action_rects: Vec<(String, egui::Rect)>,
    /// Per-frame Plugins primary tab rects: `(tab key, rect)`.
    pub plugins_tab_rects: Vec<(String, egui::Rect)>,
    // MCP services (Settings → MCP services)
    pub mcp: McpUiState,
    // items & tasks (left sidebar Items view)
    pub item_search: String,
    pub item_modal: Option<ItemDraft>,
    pub task_diff: Option<(String, String)>,
    pub task_steer: Option<(String, String)>,
    /// Task whose worktree was kept because it holds work that would be lost.
    pub task_cleanup_refused: Option<String>,
    // agent memory (`<workspace>/.tea/MEMORY.md`)
    pub memory_text: String,
    /// What the file held when it was last loaded or saved.
    memory_saved: String,
    pub memory_loaded: bool,
    pub memory_error: Option<String>,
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
    /// Persisted always-allow grants for the current workspace.
    pub persisted_approvals: Vec<Value>,
    pub persisted_approvals_loading: bool,
    pub persisted_approvals_error: Option<String>,
    pub approval_clear_confirm: bool,
    // multi-agent hub (Agents view)
    pub agents: crate::agents::AgentsState,
    pub agents_bridge: Option<crate::agents::AgentsBridge>,
    #[cfg(test)]
    pub agent_cmd_log: Vec<tea_agents::types::HubCommand>,
    // shared Team board (crate tea-team; see ui/team.rs)
    /// Board projection + view state for the Team board.
    pub team: TeamState,
    /// In `agents_tab` placement: `true` selects the Team tab inside the Agents view.
    pub team_tab: bool,
    /// Hermetic tests: when set, the Team board is read/written in this directory
    /// instead of the workspace-discovered board.
    pub team_dir_override: Option<PathBuf>,
    /// Hermetic tests: when set, `cua_config.json` is read/written in this
    /// directory instead of `tea_config::default_config_dir()`.
    pub cua_dir_override: Option<PathBuf>,
    // misc
}

/// Which field the native folder picker currently open (if any) fills in when the user
/// chooses a folder: the main workspace (`pick_workspace_folder`) or the New agent form's
/// workspace path (`pick_new_agent_folder`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FolderPickTarget {
    MainWorkspace,
    NewAgentWorkspace,
}

/// Single-instance guard for the native folder picker. Returns `true` when the caller may
/// spawn a new picker (flipping the flag on); `false` when one is already open and the
/// existing dialog should be raised instead.
fn begin_folder_picker(open: &mut bool) -> bool {
    if *open {
        return false;
    }
    *open = true;
    true
}

impl NativeApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        crate::platform::round_corners(cc);
        Self::with_ctx(&cc.egui_ctx)
    }

    /// Build the app state against an egui context (used by `new` and by headless UI tests).
    pub fn with_ctx(ctx: &egui::Context) -> Self {
        Self::with_ctx_in(ctx, settings::config_dir())
    }

    /// Build the app state against an explicit config directory (unit tests use a temp
    /// dir so they never read or write the developer's real `~/.tea`).
    #[cfg(test)]
    pub(crate) fn with_ctx_test(ctx: &egui::Context, cfg_dir: PathBuf) -> Self {
        Self::with_ctx_in(ctx, cfg_dir)
    }

    fn with_ctx_in(ctx: &egui::Context, cfg_dir: PathBuf) -> Self {
        let mut perf = crate::perf::PerfMetrics::new();
        crate::fonts::install(ctx);
        perf.mark_fonts_done();
        let mut settings = UiSettings::load(&cfg_dir);
        // Make sure the Tea home has a visible `skills/` directory right after launch and
        // mirror skills installed by other agents (Claude Code / Codex / DeepSeek) into it
        // as Tea-managed copies for unified file-level management (sources stay untouched).
        let _ = tea_workspace::skills::ensure_global_dir(&cfg_dir);
        if !cfg!(test) {
            if let Some(home) = tea_workspace::home_dir() {
                let root =
                    if settings.last_workspace.is_empty() { std::env::current_dir().unwrap_or_default() } else { PathBuf::from(&settings.last_workspace) };
                let _ = tea_workspace::skills::sync_external_skills(&root, &cfg_dir, &home);
            }
        }
        // Layout migration (round 31): the right sidebar is gone (old `right_open` /
        // `right_w` keys are ignored by serde). Bump the layout generation once; the old
        // `left_view` string `"changes"` is mapped to Source Control by `LeftView::from_key`.
        if settings.layout_version < 3 {
            settings.layout_version = 3;
            let _ = settings.save(&cfg_dir);
        }
        let theme = ThemeId::from_id(&settings.theme);
        i18n::set_lang(i18n::detect_lang(&settings.lang));
        theme.palette().install(ctx);
        let (tx, rx) = channel();
        // Keep wide sidebar sizes across restarts; draw_body clamps to the current window's
        // available width / 75% share each frame.
        let side_w = settings.side_w.unwrap_or(240.0).clamp(184.0, 4096.0);
        let mut left_view = LeftView::from_key(&settings.left_view);
        let mut team_tab = false;
        // Chat dock placement persists across restarts: main column (default), bottom of the
        // sidebar, or a floating panel seeded with the last known rect.
        let chat_dock = ChatDock::from_key(&settings.chat_dock);
        let chat_float = settings.chat_float.and_then(|f| {
            (f.iter().all(|v| v.is_finite()) && f[2] > 0.0 && f[3] > 0.0).then(|| egui::Rect::from_min_size(egui::pos2(f[0], f[1]), egui::vec2(f[2], f[3])))
        });
        let chat_sidebar_ratio = settings::normalize_chat_sidebar_ratio(settings.chat_sidebar_ratio);
        // In the agents_tab placement the Team view lives inside the Agents view: a persisted
        // `team` view key falls back to Agents with the Team tab selected.
        if left_view == LeftView::Team && settings.team_view_placement == settings::TEAM_PLACEMENT_AGENTS_TAB {
            left_view = LeftView::Agents;
            team_tab = true;
        }
        // Activity-rail customization: canonicalize the persisted icon order / hidden set,
        // and if the remembered view is hidden on the rail, fall back to the first visible icon.
        let rail_order = normalize_rail_order(&settings.rail_order);
        let rail_hidden = normalize_rail_hidden(&settings.rail_hidden);
        let rail_visible = rail_visible_views(&rail_order, &rail_hidden, settings.team_view_placement != settings::TEAM_PLACEMENT_AGENTS_TAB);
        if !rail_visible.contains(&left_view) {
            left_view = rail_visible.first().copied().unwrap_or(LeftView::Skills);
            team_tab = false;
        }
        // Agent Trace capture: start the loopback proxy on startup when enabled. Headless
        // tests stay hermetic (stopped) and can start it explicitly via
        // `set_agent_trace_capture`.
        let trace_capture = if !cfg!(test) && settings.agent_trace_capture {
            crate::trace_service::TraceCapture::start_with(&cfg_dir, crate::trace_service::default_bind_addr())
        } else {
            crate::trace_service::TraceCapture::stopped(&cfg_dir)
        };
        let mut app = Self {
            theme,
            theme_applied: Some(theme),
            sidebar_open: settings.sidebar_open,
            side_w,
            chat_dock,
            chat_float,
            chat_sidebar_ratio,
            chat_drag: None,
            chat_menu: None,
            pending_chat_dock: None,
            chat_panel_rect: None,
            chat_handle_rect: None,
            chat_sash_rect: None,
            chat_dock_main_rect: None,
            chat_dock_sidebar_rect: None,
            chat_dock_float_rect: None,
            chat_float_move_rect: None,
            chat_float_resize_rect: None,
            chat_menu_hits: Vec::new(),
            left_view,
            dialog: None,
            floating_positions: HashMap::new(),
            window_rects: HashMap::new(),
            skills_search_rect: None,
            skills_list_rect: None,
            skills_scroll_offset: 0.0,
            plugins_search_rect: None,
            plugins_list_rect: None,
            plugins_scroll_offset: 0.0,
            audit_plugin_rects: HashMap::new(),
            sources_entry_rects: HashMap::new(),
            chats_new_rect: None,
            cua_enable_rect: None,
            cua_system_input_rect: None,
            cua_revoke_rects: Vec::new(),
            chats_list_rect: None,
            chats_row_rects: Vec::new(),
            chats_more_rects: Vec::new(),
            dialog_tab: ActivityTab::Problems,
            pending_window_raise: None,
            settings_open: false,
            settings_front_on_press: false,
            settings_window_pos: None,
            settings_window_front: false,
            settings_page: SettingsPage::Home,
            menu_open: None,
            menu_title_rects: Vec::new(),
            theme_item_rects: Vec::new(),
            settings_nav_rects: Vec::new(),
            settings_nav_back_rect: None,
            file_mode_item_rects: Vec::new(),
            link_rects: Vec::new(),
            menu_popup_rect: None,
            menu_item_hits: Vec::new(),
            last_text_focus: None,
            focus_restore: false,
            pending_edit_keys: Vec::new(),
            debug_window_open: false,
            trace_window_open: false,
            trace_homes_override: None,
            trace_sessions: Vec::new(),
            trace_selected_session: None,
            trace_records: Vec::new(),
            trace_loaded_signature: None,
            trace_records_version: 0,
            trace_query: String::new(),
            trace_role_filter: String::new(),
            trace_selected_record: None,
            trace_session_rects: Vec::new(),
            trace_record_rects: Vec::new(),
            trace_role_rects: Vec::new(),
            trace_open_button_rect: None,
            trace_capture_toggle_rect: None,
            trace_view: Default::default(),
            tabs: vec![Tab { id: "agent".into(), kind: TabKind::Agent, title: "Chat".into(), path: None }],
            active_tab: "agent".into(),
            split_file: None,
            files: HashMap::new(),
            diff_before: HashMap::new(),
            diff_after: HashMap::new(),
            diff_loading: HashSet::new(),
            diff_before_error: HashMap::new(),
            diff_after_error: HashMap::new(),
            diff_decisions: HashMap::new(),
            diff_tool: HashMap::new(),
            diff_seq: HashMap::new(),
            ai_change_rects: Vec::new(),
            diff_button_rects: Vec::new(),
            diff_view_rect: None,
            diff_tab_rect: None,
            cli_subs: None,
            close_confirm: None,
            revert_confirm: None,
            root_path: None,
            tree_children: HashMap::new(),
            tree_expanded: HashSet::new(),
            tree_error: None,
            agent_files: HashSet::new(),
            sessions: Vec::new(),
            sessions_error: None,
            session_menu: None,
            rail_order,
            rail_hidden,
            rail_drag: None,
            rail_menu: None,
            rail_icon_rects: Vec::new(),
            rail_menu_hits: Vec::new(),
            rail_customize_btn_rect: None,
            rail_dialog_toggle_rects: Vec::new(),
            rail_dialog_up_rects: Vec::new(),
            rail_dialog_down_rects: Vec::new(),
            rail_dialog_reset_rect: None,
            branch_dialog: None,
            session_rename: None,
            delete_session_confirm: None,
            composer_text: String::new(),
            composer_mode: ComposerMode::Chat,
            task_item_id: None,
            model_popup: false,
            ws_popup: false,
            folder_picker_open: false,
            folder_picker_target: FolderPickTarget::MainWorkspace,
            ws_path_input: settings.last_workspace.clone(),
            ctx_popup: false,
            composer_focus: false,
            composer_history: Vec::new(),
            composer_hist_idx: None,
            composer_draft: None,
            composer_cursor_end: false,
            composer_ime_active: false,
            awaiting_turn_start: false,
            awaiting_since: None,
            queued_prompts: Vec::new(),
            pending_images: Vec::new(),
            image_textures: HashMap::new(),
            image_texture_failed: HashSet::new(),
            side_chat: SideChatState::default(),
            selection_menu: None,
            selection_menu_rect: None,
            selection_menu_hits: Vec::new(),
            composer_quote_rect: None,
            composer_quote_remove_rect: None,
            side_chat_rect: None,
            side_chat_reset_rect: None,
            side_chat_close_rect: None,
            side_chat_input_rect: None,
            side_chat_send_rect: None,
            side_chat_stop_rect: None,
            side_chat_quote_rects: Vec::new(),
            sources: SourcesState::default(),
            pending_compact: false,
            drain_retry_at: None,
            policy_popup: false,
            policy_anchor: None,
            policy_popup_rect: None,
            profiles: Vec::new(),
            providers_path: String::new(),
            profile_draft: None,
            fetch_seq: 0,
            trust: None,
            trust_error: None,
            balance: None,
            balance_loading: false,
            search: SearchState::default(),
            changes: ChangesState { scope: "ai".into(), ..Default::default() },
            cmd_palette: None,
            cmd_palette_rect: None,
            cmd_palette_row_rects: Vec::new(),
            file_index: None,
            symbol_index: None,
            skills: CatalogState::default(),
            plugins: CatalogState::default(),
            plugins_tab: PluginsTab::default(),
            ide_ext: CatalogState::default(),
            ide_ext_runtime: None,
            catalog_details: HashMap::new(),
            catalog_menu: None,
            catalog_row_rects: Vec::new(),
            catalog_action_rects: Vec::new(),
            plugins_tab_rects: Vec::new(),
            mcp: McpUiState::default(),
            item_search: String::new(),
            item_modal: None,
            task_diff: None,
            task_steer: None,
            task_cleanup_refused: None,
            memory_text: String::new(),
            memory_saved: String::new(),
            memory_loaded: false,
            memory_error: None,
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
            persisted_approvals: Vec::new(),
            persisted_approvals_loading: false,
            persisted_approvals_error: None,
            approval_clear_confirm: false,
            agents: crate::agents::AgentsState::new(),
            agents_bridge: None,
            #[cfg(test)]
            agent_cmd_log: Vec::new(),
            team: TeamState::new(),
            team_tab,
            team_dir_override: None,
            cua_dir_override: None,
            state: ChatState::new(),
            tx,
            rx,
            rpc: None,
            background: HashMap::new(),
            pending_rpc_start: None,
            pending: HashMap::new(),
            next_req_id: 0,
            expecting_exit: false,
            start_in_flight: 0,
            active_resume: None,
            suppress_start_toast: false,
            pending_approval_restore: Vec::new(),
            pending_consent_restore: Vec::new(),
            pending_prompt: None,
            pending_dispatch: None,
            history_events: Vec::new(),
            ai_changes_cache: std::sync::Mutex::new(AiChangesCache::default()),
            started_resumed: false,
            connecting: false,
            start_error: String::new(),
            settings,
            trace_capture,
            cfg_dir,
            perf,
        };
        // Old / hand-edited settings may pair a collapsed sidebar with the chat docked in
        // it, which would start with the chat invisible. Re-dock to the main column.
        if app.sync_chat_dock_with_sidebar() {
            app.save_settings();
        }
        app.refresh_profiles();
        app.debug.set_watch(app.settings.debug_watch.clone());
        // Detect the local Claude Code / Codex CLI installs and login state off the UI
        // thread (it runs `<cli> --version` subprocesses). Headless tests skip the
        // probe so they never spawn external CLIs; they inject `cli_subs` directly.
        if !cfg!(test) {
            let ctx = ctx.clone();
            let tx = app.tx.clone();
            std::thread::spawn(move || {
                let subs = tea_agents::subscription::detect_all();
                let _ = tx.send(UiMsg::CliSubs(subs));
                ctx.request_repaint();
            });
        }
        // Restore the last workspace if it still exists.
        let last = app.settings.last_workspace.clone();
        if !last.is_empty() && Path::new(&last).is_dir() {
            app.set_workspace(last, ctx);
        }
        // Load the data for whichever left-sidebar view is active on startup.
        match app.left_view {
            LeftView::Skills => app.load_skills(ctx),
            LeftView::Plugins => app.load_plugins(ctx),
            LeftView::Files => app.refresh_explorer(),
            LeftView::Memory => app.load_memory(),
            LeftView::Chats => app.refresh_sessions(ctx),
            LeftView::Team if !app.team.loading => app.refresh_team(ctx),
            LeftView::Agents if app.team_tab && !app.team.loading => app.refresh_team(ctx),
            _ => {}
        }
        app.apply_shot_state(ctx);
        app.perf.mark_app_built();
        app
    }

    /// Diagnostic hook for automated screenshots (headless CI / release review): when
    /// `TEA_UI_STATE` is set, apply a comma-separated list of UI states once at
    /// startup, e.g. `left=memory,menu=run`, `settings=appearance`, `dialog=trust`,
    /// `debugwin=1`, `trace=1`. Never set during normal use, so it has no effect on the app.
    fn apply_shot_state(&mut self, ctx: &egui::Context) {
        let Ok(raw) = std::env::var("TEA_UI_STATE") else { return };
        self.apply_shot_state_str(ctx, &raw);
    }

    /// Apply one comma-separated `TEA_UI_STATE` list. Split out from `apply_shot_state` so
    /// tests can exercise the parser/apply path without touching the process environment.
    pub(crate) fn apply_shot_state_str(&mut self, ctx: &egui::Context, raw: &str) {
        for token in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (key, value) = token.split_once('=').unwrap_or((token, "1"));
            match key {
                "left" => crate::ui::sidebar::select_view(self, LeftView::from_key(value), ctx),
                "sidebar" => {
                    self.sidebar_open = value != "0";
                    let _ = self.sync_chat_dock_with_sidebar();
                }
                "menu" => {
                    self.menu_open = match value {
                        "file" => Some(Menu::File),
                        "edit" => Some(Menu::Edit),
                        "run" => Some(Menu::Run),
                        "help" => Some(Menu::Help),
                        _ => None,
                    }
                }
                "settings" => {
                    self.settings_open = true;
                    self.settings_page = match value {
                        "providers" => SettingsPage::Providers,
                        "prompts" => SettingsPage::Prompts,
                        "skills" => SettingsPage::Skills,
                        "plugins" => SettingsPage::Plugins,
                        "mcp" => SettingsPage::Mcp,
                        "computer_use" | "computer-use" | "cua" => SettingsPage::ComputerUse,
                        "agent" => SettingsPage::AgentSession,
                        "trust" => SettingsPage::Trust,
                        "host" | "usage" | "runtime" => SettingsPage::Host,
                        "agents" => SettingsPage::Agents,
                        "agent_trace" | "agent-trace" | "trace" => SettingsPage::AgentTrace,
                        "about" => SettingsPage::About,
                        _ => SettingsPage::Appearance,
                    };
                    self.refresh_trust();
                    if self.settings_page == SettingsPage::Providers {
                        self.refresh_profiles();
                    }
                    if self.settings_page == SettingsPage::Mcp {
                        self.reload_mcp_installed();
                    }
                }
                "dialog" => {
                    let (dlg, tab) = match value {
                        "session" => (Dialog::SessionDefaults, ActivityTab::Problems),
                        "trust" => (Dialog::Trust, ActivityTab::Problems),
                        "host" => (Dialog::HostStatus, ActivityTab::Problems),
                        "events" => (Dialog::EventsOutput, ActivityTab::Events),
                        "output" => (Dialog::EventsOutput, ActivityTab::Output),
                        _ => (Dialog::Problems, ActivityTab::Problems),
                    };
                    self.open_dialog(ctx, dlg, tab);
                    if matches!(dlg, Dialog::Trust) {
                        self.refresh_trust();
                        self.refresh_persisted_approvals();
                    }
                }
                "debugwin" => self.debug_window_open = true,
                "trace" => {
                    if value != "0" {
                        self.open_trace_window();
                    }
                }
                "chatdock" => {
                    let dock = match value {
                        "sidebar" => ChatDock::Sidebar,
                        "float" => ChatDock::Float,
                        _ => ChatDock::Main,
                    };
                    self.set_chat_dock(dock, ctx);
                }
                "palette" => {
                    self.cmd_palette = Some(CmdPaletteState { focus_input: true, ..Default::default() });
                }
                _ => {}
            }
        }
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
        self.settings.side_w = Some(self.side_w);
        self.settings.chat_dock = self.chat_dock.key().to_string();
        self.settings.chat_float = self.chat_float.map(|r| [r.min.x, r.min.y, r.width(), r.height()]);
        self.settings.chat_sidebar_ratio = settings::normalize_chat_sidebar_ratio(self.chat_sidebar_ratio);
        self.settings.left_view = self.left_view.key().to_string();
        self.settings.rail_order = self.rail_order.iter().map(|v| v.key().to_string()).collect();
        self.settings.rail_hidden = self.rail_hidden.iter().map(|v| v.key().to_string()).collect();
        self.settings.theme = self.theme.id().to_string();
        self.settings.debug_program = self.debug_program.clone();
        self.settings.debug_args = self.debug_args.clone();
        self.settings.debug_adapter = self.debug_adapter.clone();
        self.settings.debug_stop_on_entry = self.debug_stop_on_entry;
        self.settings.debug_bps = self.debug_bps.clone();
        let _ = self.settings.save(&self.cfg_dir);
    }

    /// Enable or disable Agent Trace capture (Claude Code / Codex traffic through the
    /// loopback capture proxy). Persists the choice in `ui_config.json` and starts or
    /// stops the proxy immediately; the live state is in `self.trace_capture.status()`.
    pub fn set_agent_trace_capture(&mut self, enabled: bool) {
        self.settings.agent_trace_capture = enabled;
        self.save_settings();
        if enabled {
            if self.trace_capture.status().running {
                return;
            }
            // Stop any failed/previous instance first so its Drop cannot clear the env
            // variables of the instance we are about to start.
            self.trace_capture.stop();
            let capture = crate::trace_service::TraceCapture::start_with(&self.cfg_dir, crate::trace_service::default_bind_addr());
            self.trace_capture = capture;
        } else {
            self.trace_capture.stop();
        }
    }

    /// Open the independent Agent Trace viewer window and reload the session list.
    pub fn open_trace_window(&mut self) {
        self.trace_window_open = true;
        self.reload_trace_sessions();
    }

    /// Reload the trace session list for the current config dir and workspace root
    /// (`cfg_dir` is used when no workspace root is open). `trace_homes_override` supplies
    /// explicit Claude Code / Codex homes in tests; otherwise the real user homes are read.
    /// When the selected session is still listed its records are reloaded on demand.
    pub fn reload_trace_sessions(&mut self) {
        let workspace = self.root_path.clone().unwrap_or_else(|| self.cfg_dir.clone());
        let sessions = match &self.trace_homes_override {
            Some((claude_home, codex_home)) => {
                crate::trace_service::list_trace_sessions_in_with_homes(&self.cfg_dir, &workspace, Some(claude_home.as_path()), Some(codex_home.as_path()))
            }
            None => crate::trace_service::list_trace_sessions_in(&self.cfg_dir, &workspace),
        };
        self.trace_sessions = sessions;
        let still_listed = self.trace_selected_session.as_deref().is_some_and(|id| self.trace_sessions.iter().any(|summary| summary.id == id));
        if still_listed {
            self.load_selected_trace_records();
        } else {
            if !self.trace_records.is_empty() || self.trace_loaded_signature.is_some() {
                self.trace_records_version = self.trace_records_version.wrapping_add(1);
            }
            self.trace_selected_session = None;
            self.trace_records.clear();
            self.trace_loaded_signature = None;
            self.trace_selected_record = None;
        }
    }

    /// Load the records of the currently selected trace session on demand.
    fn load_selected_trace_records(&mut self) {
        let summary = self.trace_selected_session.as_deref().and_then(|id| self.trace_sessions.iter().find(|summary| summary.id == id)).cloned();
        let Some(summary) = summary else {
            if !self.trace_records.is_empty() || self.trace_loaded_signature.is_some() {
                self.trace_records_version = self.trace_records_version.wrapping_add(1);
            }
            self.trace_records.clear();
            self.trace_loaded_signature = None;
            self.trace_selected_record = None;
            return;
        };
        let source_path = if summary.source == tea_trace::TraceSource::Tea {
            let dir = std::path::Path::new(&summary.path);
            let trace = tea_trace::trace_path(dir);
            if trace.is_file() {
                trace
            } else {
                dir.join("events.jsonl")
            }
        } else {
            std::path::PathBuf::from(&summary.path)
        };
        let (len, mtime_ms) = std::fs::metadata(&source_path)
            .map(|meta| {
                let ms = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0);
                (meta.len(), ms)
            })
            .unwrap_or((0, summary.updated_ms));
        let signature = (summary.path.clone(), len, mtime_ms);
        if self.trace_loaded_signature.as_ref() == Some(&signature) {
            return;
        }
        self.trace_records_version = self.trace_records_version.wrapping_add(1);
        self.trace_records = crate::trace_service::load_trace_records(&summary);
        self.trace_loaded_signature = Some(signature);
        if !self.trace_role_filter.is_empty() && !self.trace_records.iter().any(|record| record.role_key() == self.trace_role_filter) {
            self.trace_role_filter.clear();
        }
        self.normalize_trace_selection();
    }

    /// Select a listed trace session and load its records on demand.
    pub fn load_trace_session(&mut self, session_id: &str) {
        if !self.trace_sessions.iter().any(|summary| summary.id == session_id) {
            return;
        }
        self.trace_selected_session = Some(session_id.to_string());
        self.load_selected_trace_records();
    }

    /// Select one record of the loaded session for the trace detail pane.
    pub fn select_trace_record(&mut self, index: usize) {
        if index < self.trace_records.len() {
            self.trace_selected_record = Some(index);
        }
    }

    /// Indices into `trace_records` matching the current keyword query and role filter.
    /// The query is matched with [`tea_trace::search`] (empty query matches every record).
    ///
    /// Cached by `(trace_records_version, query, role filter)` so per-frame callers (the
    /// trace viewer calls this from both `draw_view` and `normalize_trace_selection`)
    /// never re-run the full-text search over every record on every repaint.
    pub fn filtered_trace_records(&mut self) -> Vec<usize> {
        let query = self.trace_query.trim().to_string();
        let role = self.trace_role_filter.clone();
        let key = (self.trace_records_version, query.clone(), role.clone());
        if let Some(cache) = &self.trace_view.filter_cache {
            if cache.key == key {
                return cache.indices.clone();
            }
        }
        let matcher = tea_trace::TraceSearchQuery::new(&query);
        let indices: Vec<usize> = self
            .trace_records
            .iter()
            .enumerate()
            .filter_map(|(index, record)| {
                let role_matches = role.is_empty() || record.role_key() == role;
                (role_matches && (query.is_empty() || matcher.matches_record(record))).then_some(index)
            })
            .collect();
        self.trace_view.filter_cache = Some(crate::ui::trace::TraceFilterCache { key, indices: indices.clone() });
        indices
    }

    /// Keep `trace_selected_record` on a record visible under the current search and role
    /// filter; when the previous selection is filtered out select the first visible record.
    pub fn normalize_trace_selection(&mut self) {
        let visible = self.filtered_trace_records();
        let keep = self.trace_selected_record.filter(|index| visible.contains(index));
        self.trace_selected_record = keep.or_else(|| visible.first().copied());
    }

    /// Change the role filter chip (`""` = all roles) and normalize the record selection.
    pub fn set_trace_role_filter(&mut self, role_key: &str) {
        if self.trace_role_filter != role_key {
            self.trace_role_filter = role_key.to_string();
            self.normalize_trace_selection();
        }
    }

    /// Keep the chat panel reachable: if the left sidebar is collapsed while the chat is
    /// docked in it (the chat would vanish from the window), re-dock the chat to the main
    /// column. Returns `true` when the dock changed; callers that persist the layout save
    /// afterwards.
    pub(crate) fn sync_chat_dock_with_sidebar(&mut self) -> bool {
        if !self.sidebar_open && self.chat_dock == ChatDock::Sidebar {
            self.chat_dock = ChatDock::Main;
            self.chat_drag = None;
            self.chat_menu = None;
            self.pending_chat_dock = None;
            true
        } else {
            false
        }
    }

    /// Open or collapse the left sidebar and persist the choice. Collapsing the sidebar
    /// while the chat is docked in it re-docks the chat to the main column (see
    /// [`Self::sync_chat_dock_with_sidebar`]) so the chat panel never disappears with the
    /// sidebar. Sidebar toggles should route through here; the render pass also repairs
    /// any direct assignment that bypassed it.
    pub fn set_sidebar_open(&mut self, open: bool, ctx: &egui::Context) {
        self.sidebar_open = open;
        self.sync_chat_dock_with_sidebar();
        self.save_settings();
        ctx.request_repaint();
    }

    // ------------------------------------------------------------------ chat dock placement

    /// Dock the chat panel to `dock` (main column / bottom of the sidebar / floating),
    /// persist the choice in `ui_config.json` and repaint. Docking to the sidebar opens the
    /// sidebar so the chat is visible; floating seeds the centred default rect when the chat
    /// has never been floated before. The drag, context menu and header buttons all go
    /// through here.
    pub fn set_chat_dock(&mut self, dock: ChatDock, ctx: &egui::Context) {
        self.chat_dock = dock;
        self.chat_drag = None;
        self.chat_menu = None;
        self.pending_chat_dock = None;
        match dock {
            ChatDock::Main => {}
            ChatDock::Sidebar => self.sidebar_open = true,
            ChatDock::Float => {
                if self.chat_float.is_none() {
                    self.chat_float = Some(crate::ui::default_chat_float_rect(ctx.content_rect()));
                }
            }
        }
        self.save_settings();
        ctx.request_repaint();
    }

    /// Reset the sidebar/chat vertical split to the default 50/50 share and persist it.
    pub fn reset_chat_sidebar_ratio(&mut self, ctx: &egui::Context) {
        self.chat_sidebar_ratio = settings::CHAT_SIDEBAR_RATIO_DEFAULT;
        self.save_settings();
        ctx.request_repaint();
    }

    // ------------------------------------------------------------------ activity-rail customization

    /// Views shown on the activity rail right now, in the user's order: hidden views are
    /// skipped and Team is dropped while its board lives in the Agents view.
    pub fn rail_visible_views(&self) -> Vec<LeftView> {
        rail_visible_views(&self.rail_order, &self.rail_hidden, self.team_in_activity_bar())
    }

    pub fn rail_view_hidden(&self, view: LeftView) -> bool {
        self.rail_hidden.contains(&view)
    }

    /// Can `view`'s icon be hidden? Hiding the last visible rail icon is never allowed.
    pub fn rail_can_hide(&self, view: LeftView) -> bool {
        let visible = self.rail_visible_views();
        !visible.contains(&view) || visible.len() > 1
    }

    /// Whether the rail differs from the built-in order / visibility.
    pub fn rail_customized(&self) -> bool {
        self.rail_order != LeftView::ALL.to_vec() || !self.rail_hidden.is_empty()
    }

    /// Show or hide one view on the activity rail. Hiding the active view switches the
    /// sidebar (and its loaded data) to the first remaining visible view; hiding the last
    /// visible icon is refused. Persisted immediately.
    pub fn set_rail_hidden(&mut self, view: LeftView, hidden: bool, ctx: &egui::Context) {
        if hidden {
            if self.rail_hidden.contains(&view) || !self.rail_can_hide(view) {
                return;
            }
            self.rail_hidden.push(view);
            if self.left_view == view {
                if let Some(&next) = self.rail_visible_views().first() {
                    let was_open = self.sidebar_open;
                    crate::ui::sidebar::select_view(self, next, ctx);
                    self.sidebar_open = was_open;
                    let _ = self.sync_chat_dock_with_sidebar();
                }
            }
            if self.rail_drag == Some(view) {
                self.rail_drag = None;
            }
        } else if let Some(i) = self.rail_hidden.iter().position(|v| *v == view) {
            self.rail_hidden.remove(i);
        } else {
            return;
        }
        self.save_settings();
        ctx.request_repaint();
    }

    /// Move `view` to final position `target` in the visible rail order (0-based index
    /// into the visible list as it will look afterwards). Hidden views keep their stored
    /// slot relative to the visible anchors. Persisted immediately.
    pub fn move_rail_view(&mut self, view: LeftView, target: usize) {
        let visible = self.rail_visible_views();
        let Some(from) = visible.iter().position(|v| *v == view) else { return };
        let target = target.min(visible.len().saturating_sub(1));
        if target == from {
            return;
        }
        let mut remaining = visible.clone();
        remaining.remove(from);
        self.rail_order.retain(|v| *v != view);
        if target < remaining.len() {
            let anchor = remaining[target];
            let pos = self.rail_order.iter().position(|v| *v == anchor).unwrap_or(self.rail_order.len());
            self.rail_order.insert(pos, view);
        } else if let Some(last) = remaining.last() {
            let pos = self.rail_order.iter().position(|v| *v == *last).map(|i| i + 1).unwrap_or(self.rail_order.len());
            let pos = pos.min(self.rail_order.len());
            self.rail_order.insert(pos, view);
        } else {
            self.rail_order.push(view);
        }
        self.save_settings();
    }

    /// Move one entry one step up/down in the full stored rail order (drives the
    /// customize dialog's ↑ / ↓ buttons, which list hidden views too).
    pub fn move_rail_order_entry(&mut self, view: LeftView, up: bool, ctx: &egui::Context) {
        let Some(i) = self.rail_order.iter().position(|v| *v == view) else { return };
        let j = if up {
            i.checked_sub(1)
        } else if i + 1 < self.rail_order.len() {
            Some(i + 1)
        } else {
            None
        };
        let Some(j) = j else { return };
        self.rail_order.swap(i, j);
        self.save_settings();
        ctx.request_repaint();
    }

    /// Restore the built-in rail order and show every icon again.
    pub fn reset_rail_order(&mut self, ctx: &egui::Context) {
        self.rail_order = LeftView::ALL.to_vec();
        self.rail_hidden.clear();
        self.rail_drag = None;
        self.rail_menu = None;
        self.save_settings();
        ctx.request_repaint();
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

    pub fn workspace_name(&self) -> String {
        let ws = &self.state.workspace;
        if ws.is_empty() {
            return String::new();
        }
        let p = ws.replace('\\', "/");
        let name = p.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
        if name.is_empty() {
            ws.clone()
        } else {
            name
        }
    }

    // ------------------------------------------------------------------ floating windows (single instance)

    /// Open one of the small floating dialogs, or raise the existing window when the same
    /// dialog is already open. `NativeApp::dialog` holds a single slot, so opening a
    /// different dialog replaces it; re-triggering the open one keeps its current activity
    /// tab and body state and just moves it back to the front. Like the title-bar menu
    /// entries, opening a dialog closes the composer popovers and the embedded settings
    /// sheet.
    pub fn open_dialog(&mut self, ctx: &egui::Context, dlg: Dialog, tab: ActivityTab) {
        self.settings_open = false;
        self.model_popup = false;
        self.ws_popup = false;
        self.ctx_popup = false;
        if self.dialog != Some(dlg) {
            self.dialog = Some(dlg);
            self.dialog_tab = tab;
        }
        crate::ui::overlays::raise_window(ctx, crate::ui::overlays::dialog_window_id(dlg));
    }

    /// Open or raise the Fork/Rewind dialog. Re-triggering it for the same session and
    /// mode keeps the event number already typed; another session/mode replaces the draft.
    pub fn open_branch_dialog(&mut self, ctx: &egui::Context, draft: BranchDraft) {
        let same = self.branch_dialog.as_ref().map(|d| d.session == draft.session && d.mode == draft.mode).unwrap_or(false);
        if !same {
            self.branch_dialog = Some(draft);
        }
        crate::ui::overlays::raise_window(ctx, "branch");
    }

    /// Open or raise the Item editor. Re-triggering the same target (same editing id, or
    /// New item again) keeps the in-progress draft; editing another item replaces it.
    pub fn open_item_modal(&mut self, ctx: &egui::Context, draft: ItemDraft) {
        let same = self.item_modal.as_ref().map(|d| d.editing_id == draft.editing_id).unwrap_or(false);
        if !same {
            self.item_modal = Some(draft);
        }
        crate::ui::overlays::raise_window(ctx, "item");
    }

    /// Open the blank New-item editor, or raise the existing one without discarding what
    /// was already typed into it.
    pub fn open_new_item(&mut self, ctx: &egui::Context) {
        self.open_item_modal(ctx, ItemDraft { editing_id: None, title: String::new(), goal: String::new(), brief: String::new(), project: String::new() });
    }

    /// Open or raise the task steering dialog. Re-triggering it for the same task keeps
    /// the typed instruction; another task replaces the draft.
    pub fn open_task_steer(&mut self, ctx: &egui::Context, task_id: String) {
        let same = self.task_steer.as_ref().map(|(id, _)| id == &task_id).unwrap_or(false);
        if !same {
            self.task_steer = Some((task_id, String::new()));
        }
        crate::ui::overlays::raise_window(ctx, "task-steer");
    }

    /// Current catalog row for a detail-tab key, so the detail page reflects the live
    /// install / enable state instead of the snapshot taken when the tab opened. Missing
    /// detail-only fields (notably `content`) are filled from the stored snapshot.
    pub fn catalog_item_live(&self, key: &str) -> Option<Value> {
        let merge_snapshot = |mut item: Value| -> Value {
            if let Some(stored) = self.catalog_details.get(key) {
                fn empty_or_missing(item: &Value, k: &str) -> bool {
                    item.get(k).is_none_or(|v| v.is_null() || v.as_str() == Some(""))
                }
                if empty_or_missing(&item, "content") {
                    if let Some(c) = stored.get("content").cloned() {
                        item["content"] = c;
                    }
                }
                for k in ["description", "homepage", "source_url", "origin", "ecosystem", "author", "version", "managed", "removable", "skills", "hooks", "mcp"]
                {
                    if empty_or_missing(&item, k) {
                        if let Some(v) = stored.get(k).filter(|v| !v.is_null()) {
                            item[k] = v.clone();
                        }
                    }
                }
            }
            item
        };
        if let Some(name) = key.strip_prefix("catalog:plugin:") {
            let row = self
                .plugins
                .results
                .iter()
                .find(|r| r.get("name").and_then(Value::as_str) == Some(name))
                .or_else(|| self.plugins.installed.iter().find(|r| r.get("name").and_then(Value::as_str) == Some(name)));
            if let Some(row) = row {
                let mut item = merge_snapshot(row.clone());
                if item.get("installed").is_none() {
                    item["installed"] = json!(true);
                }
                return Some(item);
            }
        } else if let Some(name) = key.strip_prefix("catalog:skill:") {
            if let Some(row) = self.skills.results.iter().find(|r| r.get("name").and_then(Value::as_str) == Some(name)) {
                return Some(merge_snapshot(row.clone()));
            }
            if let Some(row) = self.skills.installed.iter().find(|r| r.get("name").and_then(Value::as_str) == Some(name)) {
                let mut item = merge_snapshot(row.clone());
                item["installed"] = json!(true);
                return Some(item);
            }
        } else if let Some(id) = key.strip_prefix("catalog:ide-ext:") {
            if let Some(row) = self.ide_ext.results.iter().find(|r| r.get("id").and_then(Value::as_str).is_some_and(|s| s.eq_ignore_ascii_case(id))) {
                return Some(merge_snapshot(row.clone()));
            }
        }
        None
    }

    /// Open (or focus) a catalog detail tab in the main column (VS Code-style extension
    /// detail editor). `item` must carry at least `name` (and `description`/`content`).
    pub fn open_catalog_tab(&mut self, kind: CatalogKind, item: Value) {
        let raw_name = item.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let raw_id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let suffix = if matches!(kind, CatalogKind::McpMarket | CatalogKind::IdeExtension) && !raw_id.is_empty() { raw_id } else { raw_name.clone() };
        let id = format!("catalog:{}:{}", kind.key_prefix(), suffix);
        let title = if raw_name.is_empty() { suffix.clone() } else { raw_name };
        self.catalog_details.insert(id.clone(), item);
        self.agents.selected = None;
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.title = title;
        } else {
            self.tabs.push(Tab { id: id.clone(), kind: TabKind::Catalog, title, path: None });
        }
        self.active_tab = id;
        self.catalog_menu = None;
        // Settings is a separate OS window on desktop; surface the detail tab in the main
        // window instead of opening it behind the settings sheet.
        self.settings_open = false;
    }

    /// Open the single shared skill/plugin detail window and raise it. Skills and plugins
    /// share the window, so opening one kind clears the other kind's stale detail (otherwise
    /// the skill would keep winning in `draw_catalog_detail` and hide the clicked plugin).
    #[allow(dead_code)]
    pub fn open_catalog_detail(&mut self, ctx: &egui::Context, item: Value, is_plugin: bool) {
        if is_plugin {
            self.skills.detail = None;
            self.plugins.detail = Some(item);
        } else {
            self.plugins.detail = None;
            self.skills.detail = Some(item);
        }
        crate::ui::overlays::raise_window(ctx, "catalog-detail");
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
    ///
    /// Only one native picker may be open at a time: a second trigger while the picker is
    /// still open raises that existing dialog (Windows) instead of spawning a duplicate
    /// window. Returns `true` when a new picker was spawned, `false` when the existing one
    /// was focused (or nothing new was opened).
    pub fn pick_workspace_folder(&mut self) -> bool {
        // Single-instance guard: never spawn a second native folder picker.
        if !begin_folder_picker(&mut self.folder_picker_open) {
            crate::folder_picker::focus_folder_dialog();
            self.ws_popup = false;
            return false;
        }
        // The workspace popup closes as soon as the native dialog opens so it does not
        // linger behind/after the picker (it is reopened only by an explicit chip click).
        self.ws_popup = false;
        self.folder_picker_target = FolderPickTarget::MainWorkspace;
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
        true
    }

    /// Open the native folder picker for the New agent form's workspace field on a
    /// background thread. The chosen folder fills `agents.new_agent.cwd`; the app's own
    /// current workspace stays unchanged. Shares the single-instance guard with
    /// `pick_workspace_folder`.
    pub fn pick_new_agent_folder(&mut self) -> bool {
        if !begin_folder_picker(&mut self.folder_picker_open) {
            crate::folder_picker::focus_folder_dialog();
            return false;
        }
        self.folder_picker_target = FolderPickTarget::NewAgentWorkspace;
        let typed = self.agents.new_agent.cwd.trim().to_string();
        let initial = if !typed.is_empty() && Path::new(&typed).is_dir() {
            Some(PathBuf::from(typed))
        } else if let Some(root) = &self.root_path {
            Some(root.clone())
        } else if !self.settings.last_workspace.trim().is_empty() {
            Some(PathBuf::from(self.settings.last_workspace.trim()))
        } else {
            None
        };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let picked = crate::folder_picker::pick_folder(initial.as_deref());
            let _ = tx.send(UiMsg::FolderPicked(picked.map(|p| p.to_string_lossy().to_string())));
        });
        true
    }

    pub fn set_workspace(&mut self, root: String, ctx: &egui::Context) {
        let dirty = self.dirty_file_paths();
        if !dirty.is_empty() {
            self.state.toast("warn", tv("Save or discard {count} unsaved editor file(s) before switching workspaces.", &[("count", &dirty.len().to_string())]));
            return;
        }
        // Sessions (active + background) live under the workspace's `.tea/sessions`
        // directory, so switching to a different workspace shuts them all down cleanly.
        // Re-opening the same workspace keeps them running.
        if !self.state.workspace.is_empty() && !same_workspace_path(&self.state.workspace, &root) {
            self.stop_session();
        }
        self.state.workspace = root.clone();
        self.settings.last_workspace = root.clone();
        self.settings.recent_workspaces.retain(|x| x != &root);
        self.settings.recent_workspaces.insert(0, root.clone());
        self.settings.recent_workspaces.truncate(6);
        let _ = self.settings.save(&self.cfg_dir);
        self.ws_path_input = root.clone();
        self.root_path = Path::new(&root).canonicalize().ok();
        // Chat file links resolve against the workspace root: drop cached markdown blocks
        // and link resolutions from the previous workspace.
        crate::ui::markdown::invalidate_link_cache(ctx);
        self.load_persisted_approvals_local();
        self.tabs.retain(|t| t.kind == TabKind::Agent);
        self.catalog_details.clear();
        self.catalog_menu = None;
        self.active_tab = "agent".into();
        self.split_file = None;
        self.link_rects.clear();
        self.files.clear();
        self.tree_children.clear();
        self.tree_expanded.clear();
        self.tree_error = None;
        self.file_index = None;
        self.symbol_index = None;
        self.bulk_refresh(&root);
        self.load_agent_files();
        self.restore_editor_drafts();
        self.refresh_trust();
        self.refresh_sessions(ctx);
        self.refresh_balance(ctx);
        self.refresh_changes(ctx);
        self.memory_text.clear();
        self.memory_saved.clear();
        self.memory_loaded = false;
        self.memory_error = None;
        self.load_memory();
        // The Team board is per-workspace: drop the previous projection and reload when
        // one of the Team placements is currently visible.
        self.team.loaded = None;
        self.team.error = None;
        self.team.selected_task = None;
        self.team.selected_member = None;
        if self.left_view == LeftView::Team || (self.left_view == LeftView::Agents && self.team_in_agents_tab() && self.team_tab) {
            self.refresh_team(ctx);
        }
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
        self.load_agent_files();
    }

    /// Reload the agent-files ledger (`.tea/agent-files.jsonl`) for the explorer badge.
    pub fn load_agent_files(&mut self) {
        self.agent_files.clear();
        let Some(root) = self.root_path.clone() else { return };
        for e in tea_layout::agent_created_files(&root) {
            self.agent_files.insert(e.path);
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

    /// True when files open in the right-hand split pane beside the chat (the default);
    /// false for `"tabs"` mode (file tabs replace the chat in the main column).
    pub fn file_mode_split(&self) -> bool {
        self.settings.file_open_mode != "tabs"
    }

    /// Path currently shown in the right-hand split pane, if any (split mode only).
    pub fn split_file_path(&self) -> Option<&str> {
        if self.file_mode_split() {
            self.split_file.as_deref()
        } else {
            None
        }
    }

    /// Resolve what the main column shows from the navigation state in one place:
    /// `left_view` + `active_tab` + `split_file` + `agents.selected`.
    ///
    /// Priority: Team board (activity-bar view, or the Agents view's Team tab), then the
    /// Agents detail / new-agent form (only while the Agents view is current — a stale
    /// selection must not hijack another rail view), then a Diff tab, then the split-pane
    /// file / active file tab, and finally the chat.
    pub fn resolve_surface(&self) -> MainSurface {
        if self.left_view == LeftView::Team || (self.left_view == LeftView::Agents && self.team_in_agents_tab() && self.team_tab) {
            return MainSurface::Team;
        }
        if self.left_view == LeftView::Agents {
            if let Some(key) = self.agents.selected.as_deref() {
                return if key == crate::agents::NEW_AGENT_KEY { MainSurface::NewAgentForm } else { MainSurface::AgentDetail { key: key.to_string() } };
            }
        }
        if let Some(key) = self.tabs.iter().find(|t| t.id == self.active_tab && t.kind == TabKind::Catalog).map(|t| t.id.clone()) {
            return MainSurface::Catalog { key };
        }
        if let Some(path) = self.tabs.iter().find(|t| t.id == self.active_tab && t.kind == TabKind::Diff).and_then(|t| t.path.clone()) {
            return MainSurface::Diff { path };
        }
        if let Some(path) = self.split_file_path() {
            return MainSurface::File { path: path.to_string() };
        }
        if let Some(path) = self.tabs.iter().find(|t| t.id == self.active_tab && t.kind == TabKind::File).and_then(|t| t.path.clone()) {
            return MainSurface::File { path };
        }
        MainSurface::Chat
    }

    /// True while a blocking modal is active: a fail-closed pending interaction (approval,
    /// question or Computer Use consent prompt) or a destructive/unsaved confirmation
    /// (delete chat, undo, unsaved changes). Blocking modals sit above the command palette and
    /// every other overlay, suspend global shortcuts except Esc, and are handled first by
    /// the single Esc dispatcher.
    pub fn blocking_modal_active(&self) -> bool {
        !self.state.pending_approvals.is_empty()
            || !self.state.pending_questions.is_empty()
            || !self.state.pending_consents.is_empty()
            || self.close_confirm.is_some()
            || self.revert_confirm.is_some()
            || self.delete_session_confirm.is_some()
    }

    /// Switch how files open (`"split"` right-hand pane or `"tabs"` in-place tabs),
    /// transition already-open files to the new layout, and persist the choice in
    /// `native-ui.json`.
    pub fn set_file_open_mode(&mut self, mode: &str) {
        let mode = if mode.trim().eq_ignore_ascii_case("tabs") { "tabs" } else { "split" };
        if self.settings.file_open_mode == mode {
            return;
        }
        self.settings.file_open_mode = mode.to_string();
        self.apply_file_open_mode();
        let _ = self.settings.save(&self.cfg_dir);
    }

    /// Live layout transition when the file-opening setting changes:
    /// - tabs → split: the active file tab (or the remembered split file) moves into the
    ///   right-hand pane while the chat stays on the left; with no file open the chat fills
    ///   the main column.
    /// - split → tabs: the split file becomes the active tab in the main column (its tab is
    ///   created if needed); the chat tab is one click away.
    fn apply_file_open_mode(&mut self) {
        if self.file_mode_split() {
            if let Some(path) = self.active_tab.strip_prefix("file:").map(str::to_string) {
                if self.files.contains_key(&path) && self.tabs.iter().any(|t| t.id == format!("file:{path}")) {
                    self.split_file = Some(path);
                }
            }
            if let Some(path) = self.split_file.clone() {
                let id = format!("file:{path}");
                if self.files.contains_key(&path) && self.tabs.iter().any(|t| t.id == id) {
                    // Keep `active_tab` on the file so the File menu's Save / Close keep
                    // targeting the right pane's file; the split layout follows `split_file`.
                    self.active_tab = id;
                } else {
                    self.split_file = None;
                    if self.active_tab != "agent" && !self.tabs.iter().any(|t| t.id == self.active_tab) {
                        self.active_tab = "agent".into();
                    }
                }
            }
        } else if let Some(path) = self.split_file.clone() {
            let id = format!("file:{path}");
            if !self.tabs.iter().any(|t| t.id == id) {
                let title = path.replace('\\', "/").rsplit('/').next().unwrap_or(&path).to_string();
                self.tabs.push(Tab { id: id.clone(), kind: TabKind::File, title, path: Some(path.clone()) });
            }
            if !self.files.contains_key(&path) {
                self.load_file(&path);
            }
            self.active_tab = id;
        } else if self.active_tab != "agent" && !self.tabs.iter().any(|t| t.id == self.active_tab) {
            self.active_tab = "agent".into();
        }
    }

    /// Reset the main-column view to the chat (new chat / session start). In split mode
    /// with a file open the chat is already in the left pane, so `active_tab` keeps
    /// tracking the right-pane file (File-menu Save / Close stay enabled for it).
    fn focus_chat_tab(&mut self) {
        if !(self.file_mode_split() && self.split_file.is_some()) {
            self.active_tab = "agent".into();
        }
    }

    pub fn set_active_tab(&mut self, id: &str) {
        self.agents.selected = None;
        self.active_tab = id.to_string();
        // In split mode the file tabs in the top bar act as the right-pane selector.
        if self.file_mode_split() {
            if let Some(path) = self.tabs.iter().find(|t| t.id == id && t.kind == TabKind::File).and_then(|t| t.path.clone()) {
                if !self.files.contains_key(&path) {
                    self.load_file(&path);
                }
                self.split_file = Some(path);
            }
        }
    }

    pub fn open_file(&mut self, path: &str) {
        self.agents.selected = None;
        let id = format!("file:{path}");
        if self.tabs.iter().any(|t| t.id == id) {
            self.active_tab = id.clone();
            if self.file_mode_split() {
                if !self.files.contains_key(path) {
                    self.load_file(path);
                }
                self.split_file = Some(path.to_string());
            }
            return;
        }
        let title = path.replace('\\', "/").rsplit('/').next().unwrap_or(path).to_string();
        self.tabs.push(Tab { id: id.clone(), kind: TabKind::File, title, path: Some(path.to_string()) });
        self.active_tab = id;
        if self.file_mode_split() {
            self.split_file = Some(path.to_string());
        }
        self.load_file(path);
    }

    // ------------------------------------------------------------------ AI change review

    /// Drop the memoized `ai_changes` fold. Called whenever the event sources are replaced
    /// or reset (session start / background promote / detach / hydration / older-page load).
    fn invalidate_ai_changes(&self) {
        if let Ok(mut cache) = self.ai_changes_cache.lock() {
            cache.key = None;
        }
    }

    /// Pending AI file changes for the active session, newest first: every `file/changed`
    /// event not yet followed by `change/accepted` or `change/reverted` for the same path.
    /// Walks loaded history first, then live events, deduping by `seq` and folding in
    /// sequence order so both sources agree regardless of arrival interleaving.
    /// The fold is memoized by an O(1) event-list signature: at most one fold per event
    /// change instead of one per frame (Diff tab / Source Control are drawn every frame).
    pub fn ai_changes(&self) -> Vec<AiChange> {
        let key =
            AiChangesKey::new(&self.history_events, &self.state.events, self.state.session_id.as_deref(), self.state.event_seqs.len(), self.state.last_seq);
        if let Ok(mut cache) = self.ai_changes_cache.lock() {
            if cache.key.as_ref() == Some(&key) {
                return cache.changes.clone();
            }
            let changes = fold_ai_changes(&self.history_events, &self.state.events);
            cache.key = Some(key);
            cache.changes = changes.clone();
            return changes;
        }
        fold_ai_changes(&self.history_events, &self.state.events)
    }

    /// Workspace root used to resolve change paths: the session workspace when known,
    /// else the opened folder.
    fn diff_workspace_root(&self) -> Option<PathBuf> {
        let ws = self.state.workspace.trim();
        if !ws.is_empty() {
            return Some(PathBuf::from(ws));
        }
        self.root_path.clone()
    }

    /// Read a workspace-relative (or absolute) file as display text, truncated to 512 KiB
    /// on a UTF-8 char boundary. Returns the text, the size of the file and whether the text
    /// was truncated, which the size does not tell for other encodings.
    fn read_display_file(root: &Path, path: &str) -> std::io::Result<(String, u64, bool)> {
        let p = Path::new(path);
        let full = if p.is_absolute() { p.to_path_buf() } else { root.join(path) };
        let file = TextFile::read(&full, None)?;
        let whole = file.text.len();
        let text = truncate_utf8_bytes(file.text, 512 * 1024);
        let truncated = text.len() < whole;
        Ok((text, file.bytes.len() as u64, truncated))
    }

    fn read_diff_after(&mut self, path: &str) {
        self.diff_after_error.remove(path);
        let Some(root) = self.diff_workspace_root() else {
            self.diff_after_error.insert(path.to_string(), "no workspace is open".to_string());
            return;
        };
        match Self::read_display_file(&root, path) {
            Ok((content, ..)) => {
                self.diff_after.insert(path.to_string(), content);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // A reverted newly-created file was deleted: the "after" side is empty.
                self.diff_after.insert(path.to_string(), String::new());
            }
            Err(e) => {
                self.diff_after.remove(path);
                self.diff_after_error.insert(path.to_string(), format!("{path}: {e}"));
            }
        }
    }

    /// Open (or activate) the side-by-side Diff tab for one AI file change and make sure
    /// its before/after text is available (pre-image fetched via `artifact_read` when the
    /// change has a snapshot handle).
    pub fn open_diff_change(&mut self, path: &str) {
        let path = normalize_change_path(path);
        if path.is_empty() {
            return;
        }
        self.agents.selected = None;
        let id = format!("diff:{path}");
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        let title = format!("{} · {}", t("Diff"), name);
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.title = title;
            tab.path = Some(path.clone());
        } else {
            self.tabs.push(Tab { id: id.clone(), kind: TabKind::Diff, title, path: Some(path.clone()) });
        }
        self.active_tab = id;
        self.read_diff_after(&path);
        let change = self.ai_changes().into_iter().find(|c| c.path == path);
        let Some(c) = change else { return };
        self.diff_tool.insert(path.clone(), c.tool.clone());
        let stale = self.diff_seq.get(&path).copied() != Some(c.seq);
        if stale {
            // A newer change replaced the cached one: drop the old pre-image and any
            // accept/revert decision recorded for the previous change.
            self.diff_before.remove(&path);
            self.diff_before_error.remove(&path);
            self.diff_loading.remove(&path);
            self.diff_decisions.remove(&path);
            self.diff_seq.insert(path.clone(), c.seq);
        }
        if !c.existed {
            // Brand-new file: the pre-image is empty; no snapshot fetch needed.
            self.diff_before.insert(path.clone(), String::new());
            self.diff_loading.remove(&path);
            self.diff_before_error.remove(&path);
        } else if let Some(handle) = c.handle.clone() {
            let need = !self.diff_before.contains_key(&path) && !self.diff_loading.contains(&path);
            if need && self.rpc.is_some() {
                self.diff_loading.insert(path.clone());
                self.diff_before_error.remove(&path);
                let pending = Pending::ArtifactRead { path: path.clone(), handle: handle.clone() };
                if self.rpc_request(json!({"type": "artifact_read", "handle": handle}), pending).is_none() {
                    self.diff_loading.remove(&path);
                }
            }
            // No sidecar: leave the pre-image unknown ("pre-image unavailable").
        }
        // `existed && handle == None`: no snapshot exists — the view shows the note.
    }

    /// Send `change_accept` for a pending AI change. Without a running session, toast
    /// and do nothing.
    pub fn request_change_accept(&mut self, path: &str) {
        if self.rpc.is_none() {
            self.state.toast("error", t("No session running"));
            return;
        }
        let path = normalize_change_path(path);
        self.rpc_request(json!({"type": "change_accept", "path": path.clone()}), Pending::ChangeAccept { path });
    }

    /// Refresh an open editor buffer from disk after an AI revert restored (or deleted)
    /// the file, clearing the dirty flag.
    fn reload_open_file_from_disk(&mut self, path: &str) {
        if !self.files.contains_key(path) {
            return;
        }
        let Some(root) = self.diff_workspace_root() else { return };
        match Self::read_display_file(&root, path) {
            Ok((content, size, truncated)) => {
                if let Some(buf) = self.files.get_mut(path) {
                    buf.content = content.clone();
                    buf.original = content;
                    buf.dirty = false;
                    buf.truncated = truncated;
                    buf.size = size;
                    buf.error = None;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(buf) = self.files.get_mut(path) {
                    buf.content.clear();
                    buf.original.clear();
                    buf.dirty = false;
                    buf.size = 0;
                    buf.error = None;
                }
            }
            Err(e) => {
                if let Some(buf) = self.files.get_mut(path) {
                    buf.dirty = false;
                    buf.error = Some(e.to_string());
                }
            }
        }
    }

    /// Open the Agents "New agent" form pre-selected for a local CLI subscription
    /// (`"claude"` or `"codex"`); used by Settings → Local CLI subscriptions.
    pub fn start_subscription_agent(&mut self, provider: &str) {
        self.left_view = LeftView::Agents;
        self.sidebar_open = true;
        self.agents.selected = None;
        self.agents.new_agent.provider = match provider.trim().to_ascii_lowercase().as_str() {
            "codex" => tea_agents::types::Provider::Codex,
            _ => tea_agents::types::Provider::Claude,
        };
        self.open_new_agent_form();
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
            Ok(r) => FileBuf { content: r.content.clone(), original: r.content, dirty: false, truncated: r.truncated, size: r.size, ..Default::default() },
            Err(e) => FileBuf { error: Some(e), ..Default::default() },
        };
        self.files.insert(path.to_string(), buf);
    }

    pub fn dirty_file_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self.files.iter().filter(|(_, b)| b.dirty && !b.truncated && b.office.is_none()).map(|(p, _)| p.clone()).collect();
        paths.sort();
        paths
    }

    /// Close the right-hand split file pane (editor header ×). Unsaved manual edits go
    /// through the same confirmation as closing a file tab; afterwards the chat fills the
    /// main column again.
    pub fn close_split_file(&mut self) {
        let Some(path) = self.split_file.clone() else { return };
        let id = format!("file:{path}");
        if self.tabs.iter().any(|t| t.id == id.as_str()) {
            self.close_tab(&id);
        } else {
            self.files.remove(&path);
            self.split_file = None;
            if self.active_tab == id {
                self.active_tab = "agent".into();
            }
        }
    }

    /// Close a tab unless it contains an unsaved manual edit.
    pub fn close_tab(&mut self, id: &str) {
        if id == "agent" {
            return;
        }
        let dirty = self.tabs.iter().find(|t| t.id == id).and_then(|t| {
            if t.kind != TabKind::File {
                return None;
            }
            let p = t.path.as_ref()?;
            self.files.get(p).filter(|b| b.dirty && !b.truncated && b.office.is_none()).map(|_| p.clone())
        });
        if let Some(path) = dirty {
            // One confirmation window: while another confirmation is open it is raised as-is
            // instead of being overwritten; otherwise open it for this tab.
            if self.close_confirm.is_none() {
                self.close_confirm = Some(CloseConfirm { intent: CloseIntent::Tab(id.to_string()), paths: vec![path] });
            }
            // `close_tab` has no egui context; `overlays::draw` raises this window next pass.
            self.pending_window_raise = Some("close-confirm");
            return;
        }
        self.force_close_tab(id);
    }

    fn force_close_tab(&mut self, id: &str) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else { return };
        let gone = self.tabs.remove(idx);
        if gone.kind == TabKind::Catalog {
            self.catalog_details.remove(&gone.id);
        }
        let mut closed_split = false;
        if gone.kind == TabKind::File {
            if let Some(p) = &gone.path {
                self.files.remove(p);
                if self.split_file.as_deref() == Some(p.as_str()) {
                    self.split_file = None;
                    closed_split = true;
                }
            }
        }
        if closed_split && self.file_mode_split() {
            // Closing the split pane returns to the full-width chat; any other file tabs
            // stay in the top bar and reopen the pane when clicked.
            if self.active_tab == id {
                self.active_tab = "agent".into();
            }
            return;
        }
        if self.active_tab == id {
            let next = self.tabs.get(idx.saturating_sub(1)).map(|t| t.id.clone()).unwrap_or_else(|| "agent".into());
            self.active_tab = next;
        }
    }

    /// Request closing the application; manual edits are never discarded
    /// without an explicit Save/Discard decision.
    pub fn request_window_close(&mut self, ctx: &egui::Context) {
        let dirty = self.dirty_file_paths();
        if dirty.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            if self.close_confirm.is_none() {
                self.close_confirm = Some(CloseConfirm { intent: CloseIntent::App, paths: dirty });
            }
            crate::ui::overlays::raise_window(ctx, "close-confirm");
        }
    }

    pub fn save_and_confirm_close(&mut self, ctx: &egui::Context) {
        let Some((intent, paths)) = self.close_confirm.as_ref().map(|c| (c.intent.clone(), c.paths.clone())) else {
            return;
        };
        let result = match &intent {
            CloseIntent::Tab(_) => paths.first().map(|p| self.save_file(p)).unwrap_or(Ok(())),
            CloseIntent::App => self.save_all_dirty(),
        };
        if let Err(e) = result {
            self.state.toast("error", tv("Save failed: {error}", &[("error", &e)]));
            return;
        }
        self.close_confirm = None;
        match intent {
            CloseIntent::Tab(id) => self.force_close_tab(&id),
            CloseIntent::App => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    pub fn discard_and_confirm_close(&mut self, ctx: &egui::Context) {
        let Some(confirm) = self.close_confirm.take() else { return };
        for path in &confirm.paths {
            if let Some(root) = &self.root_path {
                settings::clear_editor_draft(&self.cfg_dir, root, path);
            }
            if let Some(buf) = self.files.get_mut(path) {
                buf.dirty = false;
            }
        }
        match confirm.intent {
            CloseIntent::Tab(id) => self.force_close_tab(&id),
            CloseIntent::App => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    pub fn cancel_close_confirm(&mut self) {
        self.close_confirm = None;
    }

    fn restore_editor_drafts(&mut self) {
        let Some(root) = self.root_path.clone() else { return };
        let drafts = settings::load_editor_drafts(&self.cfg_dir, &root);
        for draft in drafts {
            if draft.content == draft.original {
                settings::clear_editor_draft(&self.cfg_dir, &root, &draft.path);
                continue;
            }
            self.open_file(&draft.path);
            let path = self.workspace_rel(&draft.path);
            if let Some(buf) = self.files.get_mut(&path) {
                buf.content = draft.content;
                buf.original = draft.original;
                buf.dirty = buf.content != buf.original;
                buf.size = buf.content.len() as u64;
                buf.error = None;
                buf.office = None;
                buf.truncated = false;
            }
        }
    }

    fn save_file(&mut self, path: &str) -> Result<(), String> {
        let Some(root) = self.root_path.clone() else {
            return Err("no workspace is open".into());
        };
        let Some(buf) = self.files.get(path) else {
            return Ok(());
        };
        if buf.truncated || buf.office.is_some() {
            return Err("truncated/Office buffers are read-only".into());
        }
        if !buf.dirty {
            return Ok(());
        }
        let content = buf.content.clone();
        let original = buf.original.clone();
        let _lock = lock_for_saving(&root, &root.join(path))?;
        let disk = fsops::read_text(&root, path).map_err(|e| format!("cannot verify the file on disk before saving: {e}"))?;
        // A file that has grown beyond what the editor loads looks the same up to there.
        if disk.truncated || disk.content != original {
            return Err("file changed on disk since it was opened; reopen it to load the external version or discard your local edits".into());
        }
        let written = fsops::write_text(&root, path, &content)?;
        if let Some(buf) = self.files.get_mut(path) {
            buf.original = content;
            buf.dirty = false;
            buf.size = written.bytes as u64;
        }
        settings::clear_editor_draft(&self.cfg_dir, &root, path);
        Ok(())
    }

    fn save_all_dirty(&mut self) -> Result<(), String> {
        for path in self.dirty_file_paths() {
            self.save_file(&path)?;
        }
        Ok(())
    }

    /// Save the workspace-relative file `path` and toast the result (editor header Save).
    pub fn save_file_path(&mut self, path: &str) {
        match self.save_file(path) {
            Ok(()) => self.state.toast("success", tv("Saved {path}", &[("path", path)])),
            Err(e) => self.state.toast("error", tv("Save failed: {error}", &[("error", &e)])),
        }
    }

    pub fn save_active_file(&mut self) {
        // In split mode the right-pane file is what the user sees and edits; in tabs mode
        // it is the active file tab.
        let path = if self.file_mode_split() { self.split_file.clone() } else { None }
            .or_else(|| self.tabs.iter().find(|t| t.id == self.active_tab && t.kind == TabKind::File).and_then(|t| t.path.clone()));
        if let Some(path) = path {
            self.save_file_path(&path);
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
                let bin = sidecar::resolve_tea_bin()?;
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
                let bin = sidecar::resolve_tea_bin()?;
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

    /// Ordered display names of the workspace's sessions: a user rename or the
    /// agent-summarised title when present, otherwise `session-N` numbered by creation
    /// order (oldest = `session-1`, ties broken by session id so the numbering is stable).
    pub fn session_display_names(&self) -> HashMap<String, String> {
        let mut rows: Vec<&Value> = self.sessions.iter().filter(|s| s.get("session").and_then(|v| v.as_str()).is_some_and(|id| !id.is_empty())).collect();
        let key = |row: &Value| {
            (row.get("created_at").and_then(|v| v.as_str()).unwrap_or("").to_string(), row.get("session").and_then(|v| v.as_str()).unwrap_or("").to_string())
        };
        rows.sort_by_key(|r| key(r));
        let mut out = HashMap::new();
        for (i, row) in rows.iter().enumerate() {
            let id = row.get("session").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let title = row.get("title").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
            let name = match title {
                Some(title) => title.to_string(),
                None => format!("session-{}", i + 1),
            };
            out.insert(id, name);
        }
        out
    }

    /// Open the Rename chat dialog for `id` (prefilled with the current user title, if any).
    pub fn open_session_rename(&mut self, id: &str) {
        self.session_menu = None;
        let title = self
            .sessions
            .iter()
            .find(|s| s.get("session").and_then(|v| v.as_str()) == Some(id))
            .filter(|s| s.get("renamed").and_then(|v| v.as_bool()).unwrap_or(false))
            .and_then(|s| s.get("title").and_then(|v| v.as_str()))
            .unwrap_or("")
            .to_string();
        self.session_rename = Some(SessionRenameDialog { id: id.to_string(), title });
    }

    /// Save the user-chosen title of a session (`title.json` in the session directory) and
    /// refresh the session list. A blank title clears the rename.
    pub fn rename_session(&mut self, id: &str, title: &str, ctx: &egui::Context) -> bool {
        let dir = self
            .sessions
            .iter()
            .find(|s| s.get("session").and_then(|v| v.as_str()) == Some(id))
            .and_then(|s| s.get("dir").and_then(|v| v.as_str()))
            .map(str::to_string);
        let Some(dir) = dir else {
            self.state.toast("error", t("Session not found"));
            return false;
        };
        match tea_workspace::sessions::write_session_title(Path::new(&dir), title) {
            Ok(()) => {
                self.session_rename = None;
                self.refresh_sessions(ctx);
                true
            }
            Err(e) => {
                self.state.toast("error", e);
                false
            }
        }
    }

    /// Open the confirmation dialog for deleting a chat session (right-click → Delete chat).
    pub fn request_delete_session(&mut self, session: &str, ctx: &egui::Context) {
        self.session_menu = None;
        self.delete_session_confirm = Some(session.to_string());
        crate::ui::overlays::raise_window(ctx, "delete-session-confirm");
    }

    pub fn cancel_delete_session(&mut self) {
        self.delete_session_confirm = None;
    }

    /// Confirmed destructive delete: stop any sidecar that owns this session (so its event
    /// log is released and a running background turn cannot recreate files), then remove
    /// the session directory via `te sessions delete`. Other background chats are untouched.
    pub fn confirm_delete_session(&mut self, ctx: &egui::Context) {
        let Some(id) = self.delete_session_confirm.take() else { return };
        let active_matches = self.state.session_id.as_deref() == Some(id.as_str()) || self.active_resume.as_deref() == Some(id.as_str());
        if active_matches {
            if let Some(mut handle) = self.rpc.take() {
                let pid = handle.pid;
                let _ = handle.send_line("{\"type\":\"shutdown\"}");
                handle.stdin.take();
                rpc::terminate_process_tree(pid);
            }
            self.pending_rpc_start = None;
            self.pending.clear();
            self.expecting_exit = false;
            self.new_chat();
            self.state.busy = false;
        }
        if let Some(key) = self.find_background_key(&id) {
            if let Some(mut bg) = self.background.remove(&key) {
                let _ = bg.handle.send_line("{\"type\":\"shutdown\"}");
                bg.handle.stdin.take();
                rpc::terminate_process_tree(bg.handle.pid);
            }
        }
        let root = self.state.workspace.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = (|| -> Result<Value, String> {
                let bin = sidecar::resolve_tea_bin()?;
                let args: Vec<String> = vec!["sessions".into(), "delete".into(), id, "--json".into(), "--cwd".into(), root];
                rpc::run_cli_json(&bin, &args)
            })();
            CliResult::SessionDeleted(res)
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
            tea_config::allow_workspace(&root, &cfg).map_err(|e| format!("failed to trust workspace: {e}"))
        } else {
            tea_config::revoke_workspace(&root, &cfg).map(|_| ()).map_err(|e| format!("failed to revoke trust: {e}"))
        };
        match r {
            Ok(_) => {
                self.refresh_trust();
                self.state
                    .toast("success", t(if trusted { "Workspace trusted — project config will load for new sessions" } else { "Workspace trust revoked" }));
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
                let bin = sidecar::resolve_tea_bin()?;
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

    /// Save a provider profile built by the Models & API preset quick setup (`payload`
    /// is a `providers::upsert` draft). Refreshes the saved list; when no real provider
    /// is configured yet (unconfigured, legacy `mock`, or pointing at a deleted profile) the
    /// saved profile becomes the active provider and its default model is selected.
    /// `set_provider` clears the explicit model first so the profile default applies;
    /// the default is then written explicitly. Shows a success toast.
    pub fn save_preset_profile(&mut self, payload: &Value, ctx: &egui::Context) -> Result<String, String> {
        let (_, id) = providers::upsert(&self.cfg_dir, payload)?;
        self.refresh_profiles();
        let saved = self.profiles.iter().find(|p| p.id == id).cloned();
        let has_key = saved.as_ref().map(|p| p.has_key).unwrap_or(false);
        let provider_ref = format!("profile:{id}");
        let active_missing = self.settings.provider.strip_prefix("profile:").map(|pid| !self.profiles.iter().any(|p| p.id == pid)).unwrap_or(false);
        let unconfigured = self.settings.provider.trim().is_empty() || self.settings.provider == "mock";
        if has_key && (unconfigured || active_missing) && self.settings.provider != provider_ref {
            crate::settings::set_provider(&mut self.settings, &provider_ref);
            self.settings.model = saved.map(|p| p.model).unwrap_or_default();
            self.save_settings();
        }
        self.state.toast("success", t("Provider saved"));
        ctx.request_repaint();
        Ok(id)
    }

    pub fn delete_profile(&mut self, id: &str) {
        match providers::delete(&self.cfg_dir, id) {
            Ok(_) => {
                self.refresh_profiles();
                if self.settings.provider == format!("profile:{id}") {
                    // Fall back to another configured profile (if any) or to "unconfigured";
                    // the desktop app has no local mock provider any more.
                    if let Some(next) = self.profiles.iter().find(|p| p.has_key).map(|p| (p.id.clone(), p.model.clone())) {
                        crate::settings::set_provider(&mut self.settings, &format!("profile:{}", next.0));
                        self.settings.model = next.1;
                    } else {
                        self.settings.provider.clear();
                        self.settings.model.clear();
                        self.settings.active_profile_id = None;
                    }
                    let _ = self.settings.save(&self.cfg_dir);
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
                let bin = sidecar::resolve_tea_bin()?;
                let mut args: Vec<String> = vec!["models".into(), "--kind".into(), kind.into(), "--base-url".into(), base_url];
                if kind == "anthropic" && auth == "bearer" {
                    args.push("--bearer".into());
                }
                let out = rpc::hidden_command(&bin)
                    .args(&args)
                    .env("TEA_API_KEY", &key)
                    .stdin(std::process::Stdio::null())
                    .output()
                    .map_err(|e| format!("failed to run {}: {e}", bin.display()))?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let msg: String = stderr.trim().chars().take(300).collect();
                    return Err(if msg.is_empty() { "te models failed".into() } else { msg });
                }
                serde_json::from_slice::<Value>(&out.stdout).map_err(|e| format!("te models returned invalid JSON: {e}"))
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
        self.start_session_with_pending(resume, StartPending::None, ctx);
    }

    fn start_session_with_pending(&mut self, resume: Option<String>, fresh: StartPending, ctx: &egui::Context) {
        self.agents.selected = None;
        // Clicking the chat that is already on screen must never cancel or restart a
        // running / starting conversation: treat it as a no-op.
        let active_sid = self.state.session_id.clone();
        let same_as_active = matches!((resume.as_deref(), active_sid.as_deref()), (Some(r), Some(a)) if !a.is_empty() && r == a);

        if self.pending_rpc_start.is_some() {
            // Coalesce rapid session/model clicks while the old sidecar is
            // shutting down; the last requested target wins.
            if let Some(p) = self.pending_rpc_start.as_mut() {
                p.resume = resume;
            }
            return;
        }

        if same_as_active && self.rpc.is_some() && (self.state.is_busy() || self.awaiting_turn_start || self.connecting) {
            return;
        }

        let ws = self.state.workspace.clone();
        if ws.is_empty() {
            // A prompt armed for a brand-new session must never leak into a later chat.
            self.pending_prompt = None;
            self.pending_dispatch = None;
            self.start_error = t("Open a workspace folder first (use the workspace button in the composer).");
            return;
        }

        if same_as_active && self.rpc.is_some() {
            // Explicit restart of the active session (e.g. "Apply to this session"
            // to switch model/provider): shut the active sidecar down and spawn a
            // replacement with the same session id once it exits. Background
            // conversations are not touched.
            self.reset_side_chat();
            self.queued_prompts.clear();
            self.pending_compact = false;
            self.drain_retry_at = None;
            self.clear_awaiting_turn_start();
            self.connecting = true;
            self.shutdown_active_rpc();
            self.pending_rpc_start = Some(PendingRpcStart { resume, since: Instant::now(), force_killed: false });
            ctx.request_repaint_after(std::time::Duration::from_secs(8));
            return;
        }

        if self.connecting && self.rpc.is_none() {
            return;
        }

        // Switching chats / starting a fresh session: the side-question context belongs to
        // the chat being left, so hide the panel and drop its conversation.
        self.reset_side_chat();
        // Switching chats: keep the currently shown conversation alive in the
        // background (a turn in flight finishes there and its events keep landing in
        // its own session log) instead of shutting its sidecar down.
        if self.rpc.is_some() {
            self.detach_active();
        } else {
            // Nothing to detach: drop the session-scoped client state of the chat
            // we are leaving (a new / resumed / restarted session never inherits the
            // previous chat's queued messages, pending retry or deferred compaction).
            self.queued_prompts.clear();
            self.pending_compact = false;
            self.drain_retry_at = None;
            self.clear_awaiting_turn_start();
            if resume.is_some() {
                // `pending_prompt` / `pending_dispatch` are only armed for a brand-new
                // session (`send_prompt` / `dispatch_task` → `start_session(None)`);
                // they must never leak into a resumed chat.
                self.pending_prompt = None;
                self.pending_dispatch = None;
            }
        }

        // Re-attach an existing background sidecar for the requested session rather
        // than spawning a duplicate; otherwise start a normal resume sidecar.
        if let Some(sid) = resume.as_deref() {
            if let Some(key) = self.find_background_key(sid) {
                self.promote_background(key, Some(sid.to_string()), ctx);
                return;
            }
        }
        self.spawn_session_now(resume, fresh, ctx);
    }

    fn spawn_session_now(&mut self, resume: Option<String>, fresh: StartPending, ctx: &egui::Context) {
        // A prompt / task dispatch left armed by an earlier failed start belongs to that
        // old chat: drop it before this new session spawns. Only the slot armed by the
        // current call is kept for `finish_start_step`.
        if fresh != StartPending::Prompt {
            self.pending_prompt = None;
        }
        if fresh != StartPending::Dispatch {
            self.pending_dispatch = None;
        }
        let ws = self.state.workspace.clone();
        self.connecting = true;
        self.start_error.clear();
        self.clear_awaiting_turn_start();
        self.approval_busy = false;
        self.approval_feedback.clear();
        self.focus_chat_tab();
        self.state.reset_timeline();
        // The sidecar's `get_state` response is the source of truth for the
        // policy label; until it arrives, fall back to the saved setting.
        self.state.policy_mode.clear();
        self.history_events.clear();
        self.invalidate_ai_changes();
        self.pending_approval_restore.clear();
        self.pending_consent_restore.clear();
        self.pending.clear();
        self.state.connection = Connection::Starting;

        self.started_resumed = resume.is_some();
        self.active_resume = resume.clone();
        self.suppress_start_toast = false;
        let mut envs: Vec<(String, String)> = Vec::new();
        let provider = self.settings.provider.clone();
        if provider.trim().is_empty() || provider == "mock" {
            self.connecting = false;
            self.state.connection = Connection::Disconnected;
            self.pending_prompt = None;
            self.pending_dispatch = None;
            self.start_error = t("No providers yet. Add one to use OpenAI / Anthropic endpoints with your own API key.");
            self.state.toast("warn", self.start_error.clone());
            return;
        }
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
                        envs.push(("TEA_API_KEY".into(), sp.api_key.clone()));
                    }
                    envs.push(("TEA_ANTHROPIC_AUTH".into(), if sp.auth == "bearer" { "bearer".into() } else { "x-api-key".into() }));
                }
                Err(e) => {
                    self.connecting = false;
                    self.state.connection = Connection::Disconnected;
                    self.start_error = e.clone();
                    // Starting failed: drop any prompt/task armed for this session so it
                    // can never fire into the next unrelated session.
                    self.pending_prompt = None;
                    self.pending_dispatch = None;
                    self.state.toast("error", tv("Failed to start session: {error}", &[("error", &e)]));
                    return;
                }
            }
        } else if !self.settings.base_url.trim().is_empty() {
            base_url = Some(self.settings.base_url.trim().to_string());
        }
        // The Command Code gateway requires a stable `CommandCode-Session-Id` header per
        // conversation (its `/messages` and `/chat/completions` routes answer 400
        // `session_id_required` otherwise). Key resumed conversations to their session id
        // and give each new conversation one fresh id for the lifetime of its sidecar.
        let cc_session = match resume.as_deref().map(str::trim) {
            Some(sid) if !sid.is_empty() => format!("tea-{sid}"),
            _ => format!("tea-{}", uuid::Uuid::new_v4().simple()),
        };
        envs.push(("TEA_COMMANDCODE_SESSION_ID".into(), cc_session));
        // The OpenCode Go gateway uses x-opencode-session for routing and prompt
        // caching: one stable id per conversation (same scheme as Command Code).
        let oc_session = match resume.as_deref().map(str::trim) {
            Some(sid) if !sid.is_empty() => format!("tea-{sid}"),
            _ => format!("tea-{}", uuid::Uuid::new_v4().simple()),
        };
        envs.push(("TEA_OPENCODE_SESSION_ID".into(), oc_session));
        let opts = RpcStartOptions {
            cwd: ws,
            provider: Some(provider_arg),
            model,
            base_url,
            policy_mode: Some(self.settings.policy_mode.clone()),
            context_window: crate::settings::parse_context_window(&self.settings.context_window),
            // The desktop app imposes no step limit (unlimited steps); only the
            // per-tool-step timeout is configured.
            max_steps: None,
            step_timeout_secs: Some(self.settings.step_timeout_secs.min(3600)),
            reasoning_effort: if self.settings.reasoning_effort.is_empty() { None } else { Some(self.settings.reasoning_effort.clone()) },
            no_verify: !self.settings.verify_gate,
            no_plan: !self.settings.plan_first,
            ptc: self.settings.ptc,
            layout_mode: if self.settings.layout_mode.is_empty() { None } else { Some(self.settings.layout_mode.clone()) },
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
                self.rpc_request(json!({"type": "get_events", "after_seq": 0, "limit": 4000, "latest": true}), Pending::GetEvents);
                self.refresh_orch();
                self.refresh_sessions(ctx);
            }
            Err(e) => {
                self.connecting = false;
                self.state.connection = Connection::Disconnected;
                self.start_error = e.clone();
                // Starting failed: drop any task dispatch armed for this session, and a
                // stale prompt that did not come from this spawn call, so neither can fire
                // into the next unrelated session. A prompt just armed by `send_prompt`
                // stays pending because that call already reported the send as accepted;
                // any later start clears it before spawning (see the top of this fn).
                if fresh != StartPending::Prompt {
                    self.pending_prompt = None;
                }
                self.pending_dispatch = None;
                self.state.toast("error", tv("Failed to start session: {error}", &[("error", &e)]));
            }
        }
    }

    /// Background-session key for `session_id`: the map key when the session is
    /// already indexed by id, otherwise the entry whose learned id matches.
    fn find_background_key(&self, session_id: &str) -> Option<String> {
        if self.background.contains_key(session_id) {
            return Some(session_id.to_string());
        }
        self.background.iter().find(|(_, bg)| bg.session_id.as_deref() == Some(session_id)).map(|(k, _)| k.clone())
    }

    /// Background-session key owning the sidecar `pid`.
    fn background_key_for_pid(&self, pid: u32) -> Option<String> {
        self.background.iter().find(|(_, bg)| bg.handle.pid == pid).map(|(k, _)| k.clone())
    }

    /// True when `session_id` has a detached sidecar that is currently running a turn
    /// (drives the "running in background" indicator in the chat list).
    pub fn background_busy(&self, session_id: &str) -> bool {
        self.background.iter().any(|(k, bg)| bg.busy && (k.as_str() == session_id || bg.session_id.as_deref() == Some(session_id)))
    }

    /// Move the active sidecar into the background registry without shutting it down.
    /// The sidecar keeps running (a turn in flight finishes and keeps appending to its
    /// own session log); the active slot's pending requests, queued prompts and busy
    /// latches are stashed with it / reset so nothing bleeds into the next chat shown.
    fn detach_active(&mut self) {
        let Some(mut handle) = self.rpc.take() else { return };
        let pid = handle.pid;
        let sid = self.state.session_id.clone().filter(|s| !s.is_empty()).or_else(|| self.active_resume.clone().filter(|s| !s.is_empty()));

        // A prompt (or task dispatch) still waiting for this session to finish
        // starting belongs to this conversation: send it to the detached sidecar now
        // instead of letting the next session's start step pick it up.
        let mut queued: Vec<QueuedPrompt> = std::mem::take(&mut self.queued_prompts);
        if let Some(p) = self.pending_prompt.take() {
            self.next_req_id += 1;
            let mut cmd = p.command();
            if let Some(o) = cmd.as_object_mut() {
                o.insert("id".into(), Value::String(format!("bg{}", self.next_req_id)));
            }
            if handle.send_line(&cmd.to_string()).is_err() {
                // The sidecar's stdin is already gone; keep the prompt queued so a
                // later re-attach still sends it instead of losing it.
                queued.insert(0, p);
            }
        }
        if let Some((prompt, item_id)) = self.pending_dispatch.take() {
            self.next_req_id += 1;
            let mut cmd = json!({"type": "task_dispatch", "prompt": prompt});
            if let Some(id) = item_id {
                cmd["item_id"] = json!(id);
            }
            if let Some(o) = cmd.as_object_mut() {
                o.insert("id".into(), Value::String(format!("bg{}", self.next_req_id)));
            }
            let _ = handle.send_line(&cmd.to_string());
        }

        let busy = self.state.is_busy() || self.awaiting_turn_start;
        let pending_compact = std::mem::take(&mut self.pending_compact);
        let pending_approvals: Vec<Value> = self.state.pending_approvals.iter().map(approval_request_record).collect();
        let pending_consents: Vec<Value> = self.state.pending_consents.iter().map(consent_request_record).collect();

        let key = sid.clone().unwrap_or_else(|| format!("pid:{pid}"));
        if sid.is_none() {
            // Brand-new sidecar whose `get_state` answer hasn't arrived yet: ask again
            // so the background entry can be found by its session id (live event
            // records also carry `session_id` and re-key it).
            self.next_req_id += 1;
            let probe = json!({"type": "get_state", "id": format!("bg{}", self.next_req_id)});
            let _ = handle.send_line(&probe.to_string());
        }
        let bg = BackgroundSession { handle, session_id: sid, busy, queued_prompts: queued, pending_compact, pending_approvals, pending_consents };
        if let Some(mut old) = self.background.insert(key, bg) {
            // Only reachable after a race (two sidecars bound to the same session):
            // stop the stale one so it cannot keep appending to the same session log.
            let _ = old.handle.send_line("{\"type\":\"shutdown\"}");
            old.handle.stdin.take();
        }

        // Reset the session-scoped client state of the active slot; the sidecar
        // itself is untouched.
        self.pending.clear();
        self.connecting = false;
        self.start_in_flight = 0;
        self.clear_awaiting_turn_start();
        self.drain_retry_at = None;
        self.expecting_exit = false;
        self.started_resumed = false;
        self.suppress_start_toast = false;
        self.active_resume = None;
        self.start_error.clear();
        self.pending_approval_restore.clear();
        self.pending_consent_restore.clear();
        self.approval_busy = false;
        self.approval_feedback.clear();
    }

    /// Re-attach a detached sidecar as the active chat. Its live turn (if any) keeps
    /// running: `get_state` + `get_events` restore the session metadata and the
    /// timeline from the sidecar's own log, and subsequent records from its pid are
    /// applied live again.
    fn promote_background(&mut self, key: String, sid_hint: Option<String>, ctx: &egui::Context) {
        let Some(bg) = self.background.remove(&key) else { return };
        if self.rpc.is_some() {
            // Defensive: never drop an active sidecar on the floor.
            self.detach_active();
        }
        self.connecting = true;
        self.start_error.clear();
        self.focus_chat_tab();
        self.state.reset_timeline();
        // The sidecar's `get_state` response is the source of truth for the
        // policy label; until it arrives, fall back to the saved setting.
        self.state.policy_mode.clear();
        self.history_events.clear();
        self.invalidate_ai_changes();
        self.pending.clear();
        self.pending_prompt = None;
        self.pending_dispatch = None;
        self.clear_awaiting_turn_start();
        self.drain_retry_at = None;
        self.expecting_exit = false;
        self.approval_busy = false;
        self.approval_feedback.clear();

        let BackgroundSession { handle, session_id, busy, queued_prompts, pending_compact, pending_approvals, pending_consents } = bg;
        let sid = session_id.or(sid_hint);
        self.state.session_id = sid.clone();
        self.active_resume = sid;
        self.state.busy = busy;
        self.queued_prompts = queued_prompts;
        self.pending_compact = pending_compact;
        // Show already-requested approvals/consents immediately and replay them again
        // after the `get_events` hydration (which rebuilds `state` from history).
        self.pending_approval_restore = pending_approvals.clone();
        for rec in &pending_approvals {
            self.state.apply_record(rec);
        }
        self.pending_consent_restore = pending_consents.clone();
        for rec in &pending_consents {
            self.state.apply_record(rec);
        }

        self.rpc = Some(handle);
        self.state.connection = Connection::Connected;
        self.started_resumed = true;
        self.suppress_start_toast = true;
        self.start_in_flight = 2;
        self.rpc_request(json!({"type": "get_state"}), Pending::GetState);
        self.rpc_request(json!({"type": "get_events", "after_seq": 0, "limit": 4000, "latest": true}), Pending::GetEvents);
        self.refresh_orch();
        self.refresh_sessions(ctx);
    }

    /// Re-key a background entry once its session id is known (brand-new sidecars
    /// are provisionally keyed `pid:<pid>` until `get_state` or an event answers).
    fn note_background_session_id(&mut self, key: &str, session_id: &str) -> String {
        if session_id.is_empty() {
            return key.to_string();
        }
        if key == session_id {
            if let Some(bg) = self.background.get_mut(key) {
                bg.session_id = Some(session_id.to_string());
            }
            return key.to_string();
        }
        let Some(mut bg) = self.background.remove(key) else { return key.to_string() };
        bg.session_id = Some(session_id.to_string());
        if self.background.contains_key(session_id) {
            // Another sidecar already owns this session id (only possible after a
            // rapid switch during startup): keep both alive under separate keys.
            self.background.insert(key.to_string(), bg);
            return key.to_string();
        }
        self.background.insert(session_id.to_string(), bg);
        session_id.to_string()
    }

    /// Fold a record emitted by a background sidecar: track its busy state and pending
    /// approvals, alert on turn completion, and refresh the chat list on `turn/ended`.
    /// Everything else (deltas, responses, task snapshots) is intentionally ignored so
    /// it can never reach the active chat.
    fn handle_background_record(&mut self, pid: u32, record: Value, ctx: &egui::Context) {
        let Some(mut key) = self.background_key_for_pid(pid) else { return };
        let rtype = record.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
        match rtype.as_str() {
            "event" => {
                if let Some(sid) = record.pointer("/event/session_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    key = self.note_background_session_id(&key, sid);
                }
                let etype = record.pointer("/event/type").and_then(|v| v.as_str()).unwrap_or("");
                match etype {
                    "turn/started" => {
                        if let Some(bg) = self.background.get_mut(&key) {
                            bg.busy = true;
                        }
                    }
                    "turn/ended" => {
                        if let Some(bg) = self.background.get_mut(&key) {
                            bg.busy = false;
                            bg.pending_approvals.clear();
                            bg.pending_consents.clear();
                        }
                        // Same alert rules as the active chat: only `finished` is a
                        // normal completion; cancelled / error / max_steps / blocked
                        // are early exits and use the separate alert tone.
                        let outcome = record.pointer("/event/data/outcome").and_then(|v| v.as_str()).unwrap_or("");
                        if outcome == "finished" {
                            crate::sound::play(&self.settings.sound_done);
                        } else {
                            crate::sound::play(&self.settings.sound_exit);
                        }
                        // Keep the chat list's outcome / ordering current without
                        // touching the active chat.
                        self.refresh_sessions(ctx);
                    }
                    "session/titled" | "session/created" => self.refresh_sessions(ctx),
                    _ => {}
                }
            }
            "approval_request" => {
                if let Some(bg) = self.background.get_mut(&key) {
                    let dup = record
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(|id| bg.pending_approvals.iter().any(|r| r.get("id").and_then(|v| v.as_str()) == Some(id)))
                        .unwrap_or(false);
                    if !dup {
                        bg.pending_approvals.push(record);
                    }
                }
            }
            // Learn the session id of a freshly started sidecar (the `get_state`
            // answer or the probe sent on detach).
            "response"
                if record.get("command").and_then(|v| v.as_str()) == Some("get_state") && record.get("success").and_then(|v| v.as_bool()) == Some(true) =>
            {
                if let Some(sid) = record.pointer("/data/session_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    let _ = self.note_background_session_id(&key, sid);
                }
            }
            // Computer Use consent prompt from a background chat: stash it so the
            // card reappears when the user returns to that chat.
            "response"
                if record.get("command").and_then(|v| v.as_str()) == Some("consent_request")
                    && record.get("success").and_then(|v| v.as_bool()) != Some(false) =>
            {
                if let Some(bg) = self.background.get_mut(&key) {
                    let rid = record.pointer("/data/request_id").and_then(|v| v.as_str()).unwrap_or("");
                    let dup = !rid.is_empty() && bg.pending_consents.iter().any(|r| r.pointer("/data/request_id").and_then(|v| v.as_str()) == Some(rid));
                    if !dup && !rid.is_empty() {
                        bg.pending_consents.push(record);
                    }
                }
            }
            _ => {}
        }
    }

    /// Ask only the active sidecar to shut down and close its stdin (used when
    /// restarting the active session with the same id); background conversations
    /// keep running.
    fn shutdown_active_rpc(&mut self) {
        if let Some(rpc) = self.rpc.as_mut() {
            self.expecting_exit = true;
            let _ = rpc.send_line("{\"type\":\"shutdown\"}");
            rpc.stdin.take(); // closing stdin lets `te rpc` exit cleanly on EOF
        }
    }

    /// Ask the active sidecar and every background sidecar to shut down and close
    /// their stdin; the exit notices arrive via `UiMsg::Exit`. Used when the app
    /// closes and by `stop_session` (explicit stop / workspace switch).
    pub fn shutdown_rpc(&mut self) {
        self.shutdown_active_rpc();
        for (_, mut bg) in self.background.drain() {
            let _ = bg.handle.send_line("{\"type\":\"shutdown\"}");
            bg.handle.stdin.take();
        }
    }

    pub fn stop_session(&mut self) {
        self.pending_rpc_start = None;
        // Sessions are scoped to the workspace's `.tea/sessions` directory: an
        // explicit stop (or workspace switch) closes the active sidecar and every
        // background conversation.
        self.shutdown_rpc();
        self.rpc = None;
        self.pending.clear();
        self.expecting_exit = false;
        self.start_in_flight = 0;
        self.state.connection = Connection::Disconnected;
        self.state.busy = false;
        if let Some(s) = self.state.session.as_mut().and_then(|v| v.as_object_mut()) {
            s.insert("active_turn".into(), Value::Bool(false));
        }
        self.state.stream.clear();
        self.state.pending_approvals.clear();
        self.connecting = false;
        self.clear_awaiting_turn_start();
        self.queued_prompts.clear();
        self.pending_prompt = None;
        self.pending_dispatch = None;
        self.pending_compact = false;
        self.drain_retry_at = None;
        self.started_resumed = false;
        self.suppress_start_toast = false;
        self.active_resume = None;
        self.pending_approval_restore.clear();
        self.pending_consent_restore.clear();
        self.approval_busy = false;
        self.approval_feedback.clear();
        self.reset_side_chat();
    }

    /// Close the active chat and start a blank one. Any running conversation is
    /// detached into the background (never cancelled): it stays reachable in the
    /// chat list with its turn continuing / its final result.
    pub fn new_chat(&mut self) {
        self.agents.selected = None;
        if self.pending_rpc_start.is_some() {
            // The previous sidecar is already shutting down for a same-session
            // restart; drop the pending restart so it does not respawn on exit.
            self.pending_rpc_start = None;
            self.rpc = None;
            self.pending.clear();
            self.expecting_exit = false;
        } else if self.rpc.is_some() {
            self.detach_active();
        }
        self.connecting = false;
        self.start_in_flight = 0;
        self.clear_awaiting_turn_start();
        self.pending_compact = false;
        self.drain_retry_at = None;
        self.queued_prompts.clear();
        self.pending_prompt = None;
        self.pending_dispatch = None;
        self.started_resumed = false;
        self.suppress_start_toast = false;
        self.active_resume = None;
        self.start_error.clear();
        self.pending_approval_restore.clear();
        self.pending_consent_restore.clear();
        self.approval_busy = false;
        self.approval_feedback.clear();
        self.expecting_exit = false;
        self.reset_side_chat();
        self.state.reset_timeline();
        self.history_events.clear();
        self.invalidate_ai_changes();
        self.state.session_id = None;
        self.state.session = None;
        self.state.connection = Connection::Disconnected;
        self.focus_chat_tab();
    }

    // ------------------------------------------------------------------ session observability

    /// Stable key describing what the session lifecycle is doing right now. The first
    /// matching rule wins:
    ///
    /// 1. `"starting"` — a session start / re-attach is in flight (`connecting` is true or
    ///    `start_in_flight > 0`, i.e. `get_state` / `get_events` are still unanswered).
    /// 2. `"failed"` — no RPC handle and `start_error` is non-empty (the last start failed).
    /// 3. `"exited"` — no RPC handle and the connection ended in `Connection::Exited`.
    /// 4. `"idle"` — no RPC handle and no other condition applies (no session running).
    /// 5. `"waiting_approval"` — a tool approval request is pending.
    /// 6. `"waiting_input"` — an `ask_user_question` request is pending.
    /// 7. `"turn_pending"` — a prompt was sent and `turn/started` has not arrived yet.
    /// 8. `"running"` — a turn is in flight (`ChatState::is_busy`).
    /// 9. `"ready"` — connected and idle, ready for the next prompt.
    ///
    /// This is a pure view over existing state: it never mutates the app and never
    /// returns a value outside the documented set.
    // Observability API consumed by diagnostics and headless tests; the render loop
    // reads the underlying fields directly.
    #[allow(dead_code)]
    pub fn session_phase(&self) -> &'static str {
        if self.connecting || self.start_in_flight > 0 {
            "starting"
        } else if self.rpc.is_none() && !self.start_error.is_empty() {
            "failed"
        } else if self.rpc.is_none() && self.state.connection == Connection::Exited {
            "exited"
        } else if self.rpc.is_none() {
            "idle"
        } else if !self.state.pending_approvals.is_empty() {
            "waiting_approval"
        } else if !self.state.pending_questions.is_empty() {
            "waiting_input"
        } else if self.awaiting_turn_start {
            "turn_pending"
        } else if self.state.is_busy() {
            "running"
        } else {
            "ready"
        }
    }

    /// Serializable snapshot of the session lifecycle and UI chrome for observability,
    /// diagnostics and tests. Keys:
    ///
    /// - `session_phase`: [`Self::session_phase`] key.
    /// - `connection`: `"disconnected"` / `"starting"` / `"connected"` / `"exited"` (the
    ///   [`Connection`] state, independent of whether an RPC handle is alive).
    /// - `awaiting_turn_start`, `busy`, `start_error`: booleans.
    /// - `queued_prompts`, `pending_approvals`, `pending_questions`: counts.
    /// - `sidebar_open`: left sidebar visibility.
    /// - `chat_dock`: [`ChatDock::key`] (`"main"` / `"sidebar"` / `"float"`).
    /// - `left_view`: [`LeftView::key`].
    /// - `active_tab`: active tab id.
    /// - `dialog`: [`Dialog::title_key`] of the open dialog, or `null`.
    /// - `settings_open`, `cmd_palette`: booleans.
    /// - `search_open`: the title-bar search box is focused, or shows a non-empty query
    ///   with its dropdown not dismissed.
    /// - `agents_selected`: selected agent key in the Agents view, or `null`.
    /// - `frames`, `frame_ms_last`, `frame_ms_max`, `frame_ms_avg`, `startup_fonts_ms`,
    ///   `startup_app_built_ms`, `startup_first_draw_ms`: performance counters from
    ///   [`crate::perf::PerfMetrics`] (startup milestones are `null` until measured).
    // Observability API consumed by diagnostics and headless tests.
    #[allow(dead_code)]
    pub fn ui_snapshot(&self) -> Value {
        let connection = match self.state.connection {
            Connection::Disconnected => "disconnected",
            Connection::Starting => "starting",
            Connection::Connected => "connected",
            Connection::Exited => "exited",
        };
        let search_open = self.search.focused || (!self.search.query.trim().is_empty() && !self.search.hide_dropdown);
        let agents_selected = self.agents.selected.clone();
        let mut snap = json!({
            "session_phase": self.session_phase(),
            "connection": connection,
            "awaiting_turn_start": self.awaiting_turn_start,
            "busy": self.state.is_busy(),
            "queued_prompts": self.queued_prompts.len(),
            "pending_approvals": self.state.pending_approvals.len(),
            "pending_questions": self.state.pending_questions.len(),
            "start_error": !self.start_error.is_empty(),
            "sidebar_open": self.sidebar_open,
            "chat_dock": self.chat_dock.key(),
            "left_view": self.left_view.key(),
            "active_tab": self.active_tab,
            "dialog": self.dialog.map(|d| d.title_key()),
            "settings_open": self.settings_open,
            "cmd_palette": self.cmd_palette.is_some(),
            "search_open": search_open,
            "agents_selected": agents_selected,
        });
        if let (Some(obj), Value::Object(perf)) = (snap.as_object_mut(), self.perf.snapshot()) {
            obj.extend(perf);
        }
        snap
    }

    // ------------------------------------------------------------------ image attachments

    fn pending_image_bytes(&self) -> usize {
        self.pending_images.iter().filter_map(|img| std::fs::metadata(&img.path).ok()).map(|m| m.len() as usize).fold(0usize, usize::saturating_add)
    }

    /// Refuse an attachment that would push the message's total image bytes over
    /// the shared protocol budget, with a warning toast.
    fn image_budget_exceeded(&mut self, new_bytes: usize) -> bool {
        if self.pending_image_bytes().saturating_add(new_bytes) > tea_protocol::MAX_TOTAL_IMAGE_BYTES {
            let mib = (tea_protocol::MAX_TOTAL_IMAGE_BYTES / (1024 * 1024)).to_string();
            self.state.toast("warn", tv("Image attachments exceed the {n} MiB total limit.", &[("n", &mib)]));
            return true;
        }
        false
    }

    /// Save PNG bytes into the workspace attachment folder and add it to the composer's
    /// pending images. Returns true when attached.
    pub fn attach_image_png(&mut self, png: &[u8], width: u32, height: u32, ctx: &egui::Context) -> bool {
        if self.pending_images.len() >= crate::images::MAX_PENDING_IMAGES {
            self.state.toast("warn", tv("Up to {n} images per message.", &[("n", &crate::images::MAX_PENDING_IMAGES.to_string())]));
            return false;
        }
        if self.image_budget_exceeded(png.len()) {
            return false;
        }
        let ws = self.root_path.clone();
        let path = match crate::images::save_png(ws.as_deref(), png) {
            Ok(p) => p,
            Err(e) => {
                self.state.toast("error", format!("{}: {e}", t("Could not attach image")));
                return false;
            }
        };
        let key = path.display().to_string();
        self.pending_images.push(crate::images::PendingImage { path: key.clone(), media_type: "image/png".into(), width, height });
        self.ensure_image_texture(&key, png, ctx);
        true
    }

    fn ensure_image_texture(&mut self, key: &str, png_bytes: &[u8], ctx: &egui::Context) {
        if self.image_textures.contains_key(key) {
            return;
        }
        if self.image_texture_failed.contains(key) {
            return;
        }
        match crate::images::texture_from_image_bytes(ctx, key, png_bytes) {
            Some(tex) => {
                self.image_textures.insert(key.to_string(), tex);
            }
            None => {
                self.image_texture_failed.insert(key.to_string());
            }
        }
    }

    /// Try to attach an image from the system clipboard (Ctrl+V). Returns true when an
    /// image was attached (the caller should swallow the text paste).
    pub fn attach_clipboard_image(&mut self, ctx: &egui::Context) -> bool {
        if self.pending_images.len() >= crate::images::MAX_PENDING_IMAGES {
            self.state.toast("warn", tv("Up to {n} images per message.", &[("n", &crate::images::MAX_PENDING_IMAGES.to_string())]));
            return false;
        }
        let Some((png, w, h)) = crate::images::read_clipboard_image_png() else { return false };
        if self.attach_image_png(&png, w, h, ctx) {
            self.state.toast("info", tv("Image attached ({w}×{h})", &[("w", &w.to_string()), ("h", &h.to_string())]));
            true
        } else {
            false
        }
    }

    /// Attach an image file (e.g. dropped onto the window). The original file is
    /// referenced in place (not copied). Returns true when attached.
    pub fn attach_image_file(&mut self, path: &Path, ctx: &egui::Context) -> bool {
        if self.pending_images.len() >= crate::images::MAX_PENDING_IMAGES {
            self.state.toast("warn", tv("Up to {n} images per message.", &[("n", &crate::images::MAX_PENDING_IMAGES.to_string())]));
            return false;
        }
        if !path.is_file() || !crate::images::is_image_path(path) {
            return false;
        }
        if self.pending_images.iter().any(|i| Path::new(&i.path) == path) {
            return false;
        }
        let file_bytes = std::fs::metadata(path).map(|m| m.len() as usize).unwrap_or(0);
        if self.image_budget_exceeded(file_bytes) {
            return false;
        }
        // Validate the real image content/dimensions (PNG/JPEG/GIF/WebP) here,
        // like Claude Code does on paste, instead of trusting the extension.
        let (media_type, w, h) = match tea_protocol::probe_image_file(path) {
            Ok(probed) => probed,
            Err(err) => {
                self.state.toast("error", format!("{}: {err}", t("Could not attach image")));
                return false;
            }
        };
        let key = path.display().to_string();
        self.pending_images.push(crate::images::PendingImage { path: key.clone(), media_type, width: w, height: h });
        if let Ok(bytes) = std::fs::read(path) {
            self.ensure_image_texture(&key, &bytes, ctx);
        }
        true
    }

    /// Remove a pending image (before sending). Files saved into the attachments folder
    /// are deleted; referenced original files are left alone.
    pub fn remove_pending_image(&mut self, idx: usize) {
        if idx >= self.pending_images.len() {
            return;
        }
        let img = self.pending_images.remove(idx);
        let attachments = crate::images::attachments_dir(self.root_path.as_deref());
        if Path::new(&img.path).starts_with(&attachments) {
            let _ = std::fs::remove_file(&img.path);
        }
        self.image_textures.remove(&img.path);
        self.image_texture_failed.remove(&img.path);
    }

    /// Cached thumbnail texture for an image path (used by the timeline user bubbles).
    pub fn texture_for_image(&mut self, ctx: &egui::Context, path: &str) -> Option<egui::TextureHandle> {
        if let Some(t) = self.image_textures.get(path) {
            return Some(t.clone());
        }
        if self.image_texture_failed.contains(path) || path.is_empty() {
            return None;
        }
        match crate::images::texture_from_file(ctx, path, Path::new(path)) {
            Some(tex) => {
                self.image_textures.insert(path.to_string(), tex.clone());
                Some(tex)
            }
            None => {
                self.image_texture_failed.insert(path.to_string());
                None
            }
        }
    }

    /// Returns true when the text was accepted (and the composer can be cleared).
    /// While a turn is running (or a session is still starting) the message is queued and
    /// sent automatically when the turn ends (also triggered with Esc).
    /// Any images attached to the composer (`pending_images`) travel with the prompt.
    /// True when the active provider is not usable yet (unconfigured, legacy `mock`, a
    /// missing profile, or a profile with no saved API key).
    pub fn provider_needs_setup(&self) -> bool {
        let p = self.settings.provider.trim();
        if p.is_empty() || p == "mock" {
            return true;
        }
        if let Some(id) = p.strip_prefix("profile:") {
            return !self.profiles.iter().any(|x| x.id == id && x.has_key);
        }
        false
    }

    /// Arm the soft "turn is about to start" latch and start its timeout clock.
    fn begin_awaiting_turn_start(&mut self) {
        self.awaiting_turn_start = true;
        self.awaiting_since = Some(Instant::now());
    }

    /// Release the soft "turn is about to start" latch and its timeout clock.
    pub fn clear_awaiting_turn_start(&mut self) {
        self.awaiting_turn_start = false;
        self.awaiting_since = None;
    }

    /// Time left before an armed `awaiting_turn_start` latch times out, if armed.
    pub fn awaiting_turn_start_remaining(&self) -> Option<Duration> {
        self.awaiting_since.map(|since| AWAITING_TURN_START_TIMEOUT.saturating_sub(since.elapsed()))
    }

    /// Release an `awaiting_turn_start` latch whose prompt never produced `turn/started`
    /// within [`AWAITING_TURN_START_TIMEOUT`], with a warning toast, so the composer and
    /// queue are usable again instead of staying queued forever.
    fn check_awaiting_turn_start_timeout(&mut self) {
        if !self.awaiting_turn_start {
            return;
        }
        let since = *self.awaiting_since.get_or_insert_with(Instant::now);
        if since.elapsed() > AWAITING_TURN_START_TIMEOUT {
            self.clear_awaiting_turn_start();
            self.state.toast("warn", t("No response from the session — the prompt was not accepted"));
        }
    }

    pub fn send_prompt(&mut self, text: String, ctx: &egui::Context) -> bool {
        // A pending quote ("引用") is sent as a Markdown blockquote block before the typed
        // draft; an empty draft still sends the quote alone. The quote is only consumed when
        // the prompt is accepted (a rejected send keeps the quote card in the composer).
        let draft = text.trim().to_string();
        let quote = self.state.composer_quote.clone().filter(|q| !q.trim().is_empty());
        let trimmed = compose_prompt_text(quote.as_deref(), &draft);
        let images = std::mem::take(&mut self.pending_images);
        if trimmed.is_empty() && images.is_empty() {
            return false;
        }
        if self.provider_needs_setup() {
            self.pending_images = images;
            self.state.toast("warn", t("No providers yet. Add one to use OpenAI / Anthropic endpoints with your own API key."));
            return false;
        }
        if self.composer_mode == ComposerMode::Task {
            if !images.is_empty() {
                self.pending_images = images;
                self.state.toast("warn", t("Images are only supported in Chat mode"));
                return false;
            }
            if self.connecting {
                self.pending_images = images;
                return false;
            }
            let ok = self.dispatch_task(trimmed.clone(), ctx);
            if ok {
                self.remember_prompt(&trimmed);
                self.state.composer_quote = None;
            }
            return ok;
        }
        let prompt = QueuedPrompt { text: trimmed.clone(), images };
        if self.state.connection != Connection::Connected {
            if self.state.workspace.is_empty() {
                self.pending_images = prompt.images;
                self.state.toast("warn", t("Open a workspace folder first"));
                return false;
            }
            if self.connecting || self.pending_rpc_start.is_some() {
                self.queued_prompts.push(prompt);
                self.remember_prompt(&trimmed);
                self.state.composer_quote = None;
                return true;
            }
            self.pending_prompt = Some(prompt);
            self.start_session_with_pending(None, StartPending::Prompt, ctx);
            self.remember_prompt(&trimmed);
            self.state.composer_quote = None;
            return true;
        }
        if self.state.is_busy() || self.awaiting_turn_start || self.connecting {
            self.queued_prompts.push(prompt);
            self.remember_prompt(&trimmed);
            self.state.composer_quote = None;
            let n = self.queued_prompts.len();
            self.state.toast("info", tv("Queued ({n}) — it will be sent when the current turn ends.", &[("n", &n.to_string())]));
            return true;
        }
        let cmd = prompt.command();
        let pending = Pending::Prompt { text: prompt.text.clone(), images: prompt.images.clone() };
        if self.rpc_request(cmd, pending).is_none() {
            // The prompt never reached a sidecar (no RPC session or the write failed; the
            // helper already toasted the reason). Keep the attachments with the draft so
            // the caller's `false` leaves the whole message in the composer.
            self.pending_images = prompt.images;
            return false;
        }
        self.begin_awaiting_turn_start();
        self.remember_prompt(&trimmed);
        self.state.composer_quote = None;
        true
    }

    /// Send the next queued message (or deferred manual compaction) when the session is
    /// idle and connected. Called on `turn/ended`, after session start, and on Esc.
    /// Returns true when a queued prompt was sent.
    pub fn drain_queued(&mut self) -> bool {
        if self.state.connection != Connection::Connected || self.state.is_busy() || self.awaiting_turn_start || self.connecting || self.rpc.is_none() {
            return false;
        }
        if self.pending_compact && self.compact_context() {
            self.pending_compact = false;
        }
        let Some(item) = self.queued_prompts.first().cloned() else { return false };
        let pending = Pending::Prompt { text: item.text.clone(), images: item.images.clone() };
        if self.rpc_request(item.command(), pending).is_some() {
            self.queued_prompts.remove(0);
            self.begin_awaiting_turn_start();
            true
        } else {
            false
        }
    }

    /// Schedule a retry of `drain_queued` shortly (used when the sidecar rejects the
    /// next request with "turn already running" because turn-end hooks are still running).
    fn schedule_drain_retry(&mut self, ctx: &egui::Context) {
        if self.drain_retry_at.is_none() {
            self.drain_retry_at = Some(Instant::now() + Duration::from_millis(300));
        }
        ctx.request_repaint_after(Duration::from_millis(300));
    }

    /// After a turn ends: honor a deferred manual compaction / send the next queued chat
    /// message.
    fn on_turn_ended(&mut self) {
        self.clear_awaiting_turn_start();
        // `drain_queued` runs a pending manual compaction first, then the head of the
        // queue, so both happen in the requested order when the session is idle.
        let _ = self.drain_queued();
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

    /// Stop the running turn or compaction.
    pub fn cancel_turn(&mut self) {
        self.rpc_request(json!({"type": "cancel"}), Pending::Other);
    }

    /// A compaction that the user asked for is running.
    pub fn is_compacting(&self) -> bool {
        self.pending.values().any(|pending| matches!(pending, Pending::Compact))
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
        if self.rpc_request(cmd, pending).is_none() {
            // The response never reached a sidecar (no RPC / write failed, already
            // toasted): release the busy latch so the approval card stays answerable.
            self.approval_busy = false;
        }
    }

    /// Answer a pending `ask_user_question` request with one or more selected labels.
    pub fn respond_question_selected(&mut self, id: &str, selected: Vec<String>) {
        let cmd = json!({"type": "user_question_response", "id": id, "selected": selected});
        self.send_question_command(id, cmd);
    }

    /// Answer a pending `ask_user_question` request with free text.
    pub fn respond_question_text(&mut self, id: &str, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let cmd = json!({"type": "user_question_response", "id": id, "text": text});
        self.send_question_command(id, cmd);
    }

    /// Cancel a pending `ask_user_question` request.
    pub fn cancel_question(&mut self, id: &str) {
        let cmd = json!({"type": "user_question_cancel", "id": id});
        self.send_question_command(id, cmd);
    }

    fn send_question_command(&mut self, id: &str, cmd: Value) {
        if id.is_empty() {
            return;
        }
        // The question id travels in `id` (not the outer request-correlation id),
        // so write the record directly instead of going through `rpc_request`.
        let Some(rpc) = self.rpc.as_mut() else {
            self.state.toast("error", t("no rpc session is running"));
            return;
        };
        if let Err(e) = rpc.send_line(&cmd.to_string()) {
            self.state.toast("error", e);
            return;
        }
        self.state.answer_question(id);
    }

    // ------------------------------------------------------------------ quote + side question

    /// "引用": put `text` (selected chat text) into the main composer's pending quote block
    /// (replacing any previous quote), reveal the chat composer and focus it.
    pub fn quote_to_composer(&mut self, text: &str, ctx: &egui::Context) {
        let quote = clamp_quote(text);
        if quote.is_empty() {
            return;
        }
        self.state.composer_quote = Some(quote);
        self.set_active_tab("agent");
        self.composer_focus = true;
        self.composer_cursor_end = true;
        ctx.request_repaint();
    }

    /// "旁问": open the right-hand side-question panel, optionally pre-quoting `quote`
    /// (as a `> ` blockquote block) at the top of its input and focusing the input.
    pub fn open_side_question(&mut self, quote: Option<&str>, ctx: &egui::Context) {
        self.side_chat.open = true;
        if let Some(q) = quote.map(clamp_quote).filter(|q| !q.is_empty()) {
            let quoted = blockquote_lines(&q);
            self.side_chat.draft = prefix_quote_block(&self.side_chat.draft, &quoted);
        }
        self.side_chat.focus = true;
        ctx.request_repaint();
    }

    /// Hide the side-question panel (the conversation is kept and keeps streaming).
    pub fn close_side_question(&mut self) {
        self.side_chat.open = false;
        self.side_chat.focus = false;
    }

    /// Move the side-question draft into a new streaming message and return its question
    /// id (`side_q_<n>`, incrementing per app). Returns `None` while another question is
    /// streaming or the draft is empty. Does not write to the RPC connection — see
    /// [`Self::send_side_question`].
    pub fn queue_side_question(&mut self) -> Option<String> {
        if self.side_chat.streaming {
            return None;
        }
        let question = self.side_chat.draft.trim().to_string();
        if question.is_empty() {
            return None;
        }
        self.side_chat.next_seq += 1;
        let id = format!("side_q_{}", self.side_chat.next_seq);
        self.side_chat.draft.clear();
        self.side_chat.messages.push(SideMessage { question, streaming: true, ..SideMessage::default() });
        self.side_chat.streaming = true;
        self.side_chat.pending_id = Some(id.clone());
        Some(id)
    }

    /// Send the side-question draft through the active chat's RPC connection. The question
    /// id (`side_q_<n>`) is the RPC request id; the final `side_question` response echoes it.
    pub fn send_side_question(&mut self) {
        let Some(id) = self.queue_side_question() else { return };
        let question = self.side_chat.messages.last().map(|m| m.question.clone()).unwrap_or_default();
        let cmd = side_question_command(&id, &question);
        let sent = match self.rpc.as_mut() {
            Some(rpc) => rpc.send_line(&cmd.to_string()),
            None => Err(t("not connected")),
        };
        if let Err(e) = sent {
            self.fail_side_question(&e);
        }
        // Keep the side input focused for the next follow-up question.
        self.side_chat.focus = true;
    }

    /// Ask the sidecar to stop the in-flight side question; the panel stays streaming until
    /// the final `side_question` response (`cancelled: true`) resolves it.
    pub fn cancel_side_question(&mut self) {
        if !self.side_chat.streaming {
            return;
        }
        if let Some(rpc) = self.rpc.as_mut() {
            let _ = rpc.send_line(&json!({"type": "side_question_cancel"}).to_string());
        }
    }

    /// Clear the side-question conversation (and tell the sidecar to drop its side context).
    pub fn reset_side_question(&mut self) {
        if let Some(rpc) = self.rpc.as_mut() {
            let _ = rpc.send_line(&json!({"type": "side_question_reset"}).to_string());
        }
        self.side_chat.messages.clear();
        self.side_chat.streaming = false;
        self.side_chat.pending_id = None;
        self.side_chat.ime_active = false;
    }

    /// Fold a `side_question*` RPC response into the side panel. Returns true when the
    /// record belongs to the side-question protocol (and must not be handled as a normal
    /// command response).
    pub fn handle_side_record(&mut self, record: &Value) -> bool {
        self.side_chat.handle_record(record)
    }

    /// Mark the in-flight side question as failed locally (RPC not connected / write error).
    fn fail_side_question(&mut self, err: &str) {
        if let Some(msg) = self.side_chat.messages.iter_mut().rev().find(|m| m.streaming) {
            msg.streaming = false;
            msg.error = Some(err.to_string());
        }
        self.side_chat.streaming = false;
        self.side_chat.pending_id = None;
    }

    /// Session switch / new chat: hide the side panel and drop its conversation.
    fn reset_side_chat(&mut self) {
        self.side_chat.reset_session();
    }

    /// Answer a pending Computer Use consent request (`consent_request` record).
    /// `decision` is `allow_once | allow_session | allow_always | deny`. The card
    /// is removed immediately; the server ignores late/duplicate request ids.
    pub fn respond_consent(&mut self, request_id: &str, decision: &str) {
        if request_id.is_empty() {
            return;
        }
        let Some(rpc) = self.rpc.as_mut() else {
            self.state.toast("error", t("no rpc session is running"));
            return;
        };
        let cmd = json!({"type": "consent_response", "request_id": request_id, "decision": decision});
        if let Err(e) = rpc.send_line(&cmd.to_string()) {
            self.state.toast("error", e);
            return;
        }
        self.state.answer_consent(request_id);
        self.pending_consent_restore.retain(|r| r.pointer("/data/request_id").and_then(|v| v.as_str()) != Some(request_id));
    }

    /// "Compact now": compacts immediately when the session is idle; while a turn is
    /// running the request is remembered and executed as soon as the turn ends.
    /// Returns true when the compaction is in flight or has been deferred.
    pub fn compact_context(&mut self) -> bool {
        if self.state.connection != Connection::Connected || self.rpc.is_none() {
            self.state.toast("error", "no rpc session is running");
            return false;
        }
        if self.state.is_busy() || self.connecting || self.awaiting_turn_start {
            self.pending_compact = true;
            self.state.toast("info", t("Context will be compacted as soon as the current turn ends."));
            return true;
        }
        self.rpc_request(json!({"type": "compact"}), Pending::Compact).is_some()
    }

    /// Persist the reasoning-effort level ("" = provider default) and, when a session is
    /// connected, switch it live for the next turn (`set_reasoning_effort`).
    pub fn set_reasoning_effort(&mut self, level: &str) {
        let level = tea_config::normalize_reasoning_effort(level).ok().flatten().unwrap_or_default();
        if self.settings.reasoning_effort == level {
            return;
        }
        self.settings.reasoning_effort = level.clone();
        let _ = self.settings.save(&self.cfg_dir);
        if self.state.connection == Connection::Connected && self.rpc.is_some() {
            let effort = if level.is_empty() { Value::Null } else { json!(level) };
            self.rpc_request(json!({"type": "set_reasoning_effort", "effort": effort}), Pending::SetReasoningEffort { effort: level });
        }
    }

    /// Persist the per-tool-step timeout in seconds (0 = no limit, clamped to
    /// 0..=3600) and, when a session is connected, switch it live for the next
    /// turn (`set_step_timeout`).
    pub fn set_step_timeout(&mut self, secs: u32) {
        let secs = clamp_step_timeout_secs(secs);
        if self.settings.step_timeout_secs == secs {
            return;
        }
        self.settings.step_timeout_secs = secs;
        let _ = self.settings.save(&self.cfg_dir);
        if self.state.connection == Connection::Connected && self.rpc.is_some() {
            self.rpc_request(json!({"type": "set_step_timeout", "secs": secs}), Pending::SetStepTimeout { secs });
        }
    }

    /// Persist PTC mode as the new-session default and, when a session is
    /// connected, switch it live for the next turn (`set_ptc_mode`).
    pub fn set_ptc_mode(&mut self, enabled: bool) {
        if self.settings.ptc == enabled {
            return;
        }
        self.settings.ptc = enabled;
        let _ = self.settings.save(&self.cfg_dir);
        if self.state.connection == Connection::Connected && self.rpc.is_some() {
            self.rpc_request(json!({"type": "set_ptc_mode", "enabled": enabled}), Pending::SetPtcMode { enabled });
        }
    }

    /// Persist the layout-convention mode (`""` = follow config, or `off` /
    /// `warn` / `enforce` / `fix`) and, when a session is connected, switch it
    /// live for the next turn (`set_layout_mode`).
    pub fn set_layout_mode(&mut self, mode: &str) {
        let mode = mode.trim().to_ascii_lowercase();
        let allowed = matches!(mode.as_str(), "" | "off" | "warn" | "enforce" | "fix");
        let mode = if allowed { mode } else { String::new() };
        if self.settings.layout_mode == mode {
            return;
        }
        self.settings.layout_mode = mode.clone();
        let _ = self.settings.save(&self.cfg_dir);
        if !mode.is_empty() && self.state.connection == Connection::Connected && self.rpc.is_some() {
            self.rpc_request(json!({"type": "set_layout_mode", "mode": mode}), Pending::SetLayoutMode { mode });
        }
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
            self.rpc_request(json!({"type": "set_policy_mode", "mode": mode}), Pending::SetPolicyMode { mode: mode.to_string() });
        }
    }

    fn load_persisted_approvals_local(&mut self) {
        let Some(root) = self.root_path.as_ref() else {
            self.persisted_approvals.clear();
            self.persisted_approvals_error = None;
            self.persisted_approvals_loading = false;
            return;
        };
        let workspace = tea_config::normalize_workspace(root);
        match tea_config::load_grants_checked(&self.cfg_dir) {
            Ok(grants) => {
                self.persisted_approvals = grants
                    .into_iter()
                    .filter(|grant| tea_config::normalize_workspace(Path::new(&grant.workspace)) == workspace)
                    .filter_map(|grant| serde_json::to_value(grant).ok())
                    .collect();
                self.persisted_approvals_error = None;
            }
            Err(error) => {
                self.persisted_approvals.clear();
                self.persisted_approvals_error = Some(error.to_string());
            }
        }
        self.persisted_approvals_loading = false;
    }

    /// List workspace-scoped always-allow grants. With a live sidecar this
    /// goes through RPC so the UI and the authority process observe the same
    /// revoke/refresh transaction.
    pub fn refresh_persisted_approvals(&mut self) {
        if self.state.connection == Connection::Connected && self.rpc.is_some() {
            self.persisted_approvals_loading = true;
            self.persisted_approvals_error = None;
            self.rpc_request(json!({"type": "approvals_list"}), Pending::ApprovalsList);
        } else {
            self.load_persisted_approvals_local();
        }
    }

    pub fn clear_taint(&mut self) {
        if !self.state.tainted {
            self.state.toast("info", t("No taint flag is set."));
            return;
        }
        if self.state.is_busy() || self.connecting {
            self.state.toast("warn", t("Stop the current turn before clearing taint."));
            return;
        }
        if self.state.connection == Connection::Connected && self.rpc.is_some() {
            self.rpc_request(json!({"type": "clear_taint"}), Pending::ClearTaint);
        } else {
            self.state.toast("warn", t("Start a session to clear its taint state."));
        }
    }

    /// Revoke one grant (1-based workspace index) or every grant for this
    /// workspace. Revocation is effective before the next tool call.
    pub fn revoke_persisted_approval(&mut self, index: Option<usize>) {
        if self.state.connection == Connection::Connected && self.rpc.is_some() {
            let command = match index {
                Some(index) => json!({"type": "approval_revoke", "index": index}),
                None => json!({"type": "approval_revoke"}),
            };
            self.rpc_request(command, Pending::ApprovalRevoke);
            return;
        }
        let Some(root) = self.root_path.clone() else { return };
        let result = match index {
            Some(index) => tea_config::revoke_grant_at(&self.cfg_dir, &root, index).map(|grant| usize::from(grant.is_some())),
            None => tea_config::revoke_grants_for_workspace(&self.cfg_dir, &root),
        };
        match result {
            Ok(removed) => {
                self.load_persisted_approvals_local();
                self.state.toast("success", tv("Revoked {n} persisted grant(s).", &[("n", &removed.to_string())]));
            }
            Err(error) => {
                self.state.toast("error", tv("Approval revoke failed: {error}", &[("error", &error.to_string())]));
            }
        }
    }

    /// Lowest event seq among the loaded history and live events (for paging
    /// older events with `get_events` + `before_seq`).
    fn oldest_loaded_seq(&self) -> Option<u64> {
        self.history_events.iter().chain(self.state.events.iter()).filter_map(|e| e.get("seq").and_then(|v| v.as_u64())).min()
    }

    /// Ask the sidecar for the page of events just older than the loaded window.
    pub fn request_older_events(&mut self) {
        if self.state.connection != Connection::Connected || !self.state.has_older {
            return;
        }
        let Some(first) = self.oldest_loaded_seq() else { return };
        self.rpc_request(json!({"type": "get_events", "limit": 4000, "before_seq": first}), Pending::GetEventsOlder);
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
            self.start_session_with_pending(None, StartPending::Dispatch, ctx);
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
        if verb == "diff" {
            self.rpc_request(json!({"type": "task_diff", "task_id": task_id}), Pending::TaskDiff { id: task_id.to_string() });
            return;
        }
        if verb == "apply" {
            self.rpc_request(json!({"type": "task_apply", "task_id": task_id}), Pending::TaskApply);
            return;
        }
        let mut cmd = json!({"type": format!("task_{verb}"), "task_id": task_id});
        if verb == "cleanup" {
            // Asking again after a refusal means that the work is not wanted.
            cmd["force"] = json!(self.task_cleanup_refused.as_deref() == Some(task_id));
        }
        self.rpc_request(cmd, Pending::TaskAction { verb: verb.to_string(), id: task_id.to_string() });
    }

    pub fn steer_task(&mut self, task_id: &str, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.rpc_request(json!({"type": "task_steer", "task_id": task_id, "text": text}), Pending::TaskSteer);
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
            UiMsg::RpcRecord { pid, record } => {
                if self.rpc.as_ref().map(|r| r.pid) == Some(pid) {
                    self.handle_record(record, ctx);
                } else {
                    // A record from a detached (background) sidecar must never reach
                    // the active chat.
                    self.handle_background_record(pid, record, ctx);
                }
            }
            UiMsg::Log { stream, line } => self.state.push_log(&stream, &line),
            UiMsg::RpcLog { pid, stream, line } => {
                // Only the active sidecar's stray output / stderr goes to its log.
                if self.rpc.as_ref().map(|r| r.pid) == Some(pid) {
                    self.state.push_log(&stream, &line);
                }
            }
            UiMsg::Exit { pid, code, success } => {
                let was_current = self.rpc.as_ref().map(|r| r.pid) == Some(pid);
                if was_current {
                    self.rpc = None;
                    self.pending.clear();
                    self.state.rpc_exit();
                    self.connecting = false;
                    if self.start_in_flight > 0 {
                        self.start_in_flight = 0;
                    }
                    if !self.expecting_exit && code.is_some() && code != Some(0) {
                        self.state.toast("warn", tv("Sidecar exited with code {code}", &[("code", &code.unwrap_or(0).to_string())]));
                    }
                    self.expecting_exit = false;
                    // A dead sidecar can never finish the turn that kept these latches
                    // set; release them so the queue / UI are usable again.
                    self.clear_awaiting_turn_start();
                    self.drain_retry_at = None;
                    // A prompt / task still waiting for the start handshake belonged to
                    // the dead sidecar; never arm it for the next session.
                    self.pending_prompt = None;
                    self.pending_dispatch = None;
                    // In-flight approval submissions will never be answered now.
                    self.approval_busy = false;
                    self.approval_feedback.clear();
                    self.pending_approval_restore.clear();
                    self.pending_consent_restore.clear();
                    // A dead sidecar can never finish an in-flight side question either:
                    // fail it locally so the side panel does not spin forever.
                    if self.side_chat.streaming {
                        self.fail_side_question(&t("not connected"));
                    }
                    if let Some(next) = self.pending_rpc_start.take() {
                        // Re-evaluate through `start_session` so a coalesced click on
                        // a session that already runs in the background promotes it
                        // instead of spawning a duplicate.
                        self.start_session(next.resume, ctx);
                    }
                } else if let Some(key) = self.background_key_for_pid(pid) {
                    // A background sidecar exited (idle session closed, crashed or was
                    // shut down): drop only its registry entry; the active chat and
                    // the other background conversations are unaffected.
                    self.background.remove(&key);
                }
                let _ = success;
            }
            UiMsg::Cli(c) => self.handle_cli(c, ctx),
            UiMsg::Agents(msg) => self.handle_agents_msg(msg),
            UiMsg::CliSubs(subs) => {
                self.cli_subs = Some(subs);
                ctx.request_repaint();
            }
            UiMsg::FolderPicked(path) => {
                // The picker thread finished (folder chosen or cancelled): release the
                // single-instance guard before acting on the result, and keep the workspace
                // popup closed in both cases (cancelling must not leave it dangling).
                self.folder_picker_open = false;
                self.ws_popup = false;
                let target = std::mem::replace(&mut self.folder_picker_target, FolderPickTarget::MainWorkspace);
                if let Some(p) = path {
                    match target {
                        FolderPickTarget::MainWorkspace => self.open_workspace(&p, ctx),
                        FolderPickTarget::NewAgentWorkspace => {
                            // Fill the New agent form's workspace field only; the app's
                            // current workspace is not switched.
                            self.agents.new_agent.cwd = display_path(Path::new(&p));
                        }
                    }
                }
                ctx.request_repaint();
            }
        }
    }

    fn handle_record(&mut self, record: Value, ctx: &egui::Context) {
        let rtype = record.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
        // Side-question records (`side_question`, `side_question_delta`, …) drive the side
        // panel only: they carry no `cN` correlation id and must never reach `apply_record`
        // (which would toast a failed side question in the main chat).
        if rtype == "response" && self.handle_side_record(&record) {
            return;
        }
        // Background task snapshots arrive via `task_update`: compare against the previous
        // snapshot BEFORE `apply_record` overwrites it, and alert only on a transition from
        // a non-terminal state into done/failed/cancelled (repeated snapshots stay silent).
        if rtype == "task_update" {
            if let Some(task) = record.get("task") {
                let id = task.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let prev = self
                    .state
                    .orch
                    .tasks
                    .iter()
                    .find(|t| t.get("id").and_then(|v| v.as_str()) == Some(id))
                    .and_then(|t| t.get("status"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let next = task.get("status").and_then(|v| v.as_str()).unwrap_or("");
                let was_terminal = matches!(prev, "done" | "failed" | "cancelled");
                if !was_terminal {
                    match next {
                        "done" => crate::sound::play(&self.settings.sound_done),
                        "failed" | "cancelled" => crate::sound::play(&self.settings.sound_exit),
                        _ => {}
                    }
                }
            }
        }
        self.state.apply_record(&record);
        if rtype == "event" {
            let etype = record.pointer("/event/type").and_then(|v| v.as_str()).unwrap_or("");
            if etype == "turn/started" {
                self.clear_awaiting_turn_start();
            }
            if etype == "turn/ended" {
                // Only `finished` is a normal completion; cancelled / error / max_steps /
                // blocked are early exits and use the separate alert tone.
                let outcome = record.pointer("/event/data/outcome").and_then(|v| v.as_str()).unwrap_or("");
                if outcome == "finished" {
                    crate::sound::play(&self.settings.sound_done);
                } else {
                    crate::sound::play(&self.settings.sound_exit);
                }
                self.refresh_sessions(ctx);
                self.on_turn_ended();
            }
            if etype == "session/created" || etype == "session/titled" {
                // A new session enters the list (numbering / title) and the agent's
                // summarised title arrives after the first turn.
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
                            .map(|arr| arr.iter().filter_map(|m| m.get("id").and_then(|x| x.as_str()).or_else(|| m.as_str()).map(str::to_string)).collect())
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
                let mut hydrated = false;
                if ok {
                    if let Some(events) = data.get("events").and_then(|v| v.as_array()) {
                        let has_older = data.get("has_more").and_then(|v| v.as_bool()).unwrap_or(false);
                        self.history_events = events.clone();
                        self.invalidate_ai_changes();
                        if !events.is_empty() {
                            // Only the newest window was fetched; `has_older` drives the
                            // "older events omitted" strip above the timeline.
                            self.state.hydrate_window(events, has_older);
                        } else {
                            self.state.has_older = false;
                        }
                        hydrated = true;
                    }
                }
                if hydrated {
                    // `get_state` may have been answered while a turn was running (a
                    // re-attached background chat). Sync the session snapshot's
                    // `active_turn` with the hydrated timeline; live events then keep it
                    // current (turn/started / turn/ended) so `is_busy()` cannot stay
                    // latched after the running turn finishes.
                    let busy = self.state.busy;
                    if let Some(s) = self.state.session.as_mut().and_then(|v| v.as_object_mut()) {
                        s.insert("active_turn".into(), Value::Bool(busy));
                    }
                }
                // Hydration rebuilds `state` from history and drops pending approval
                // cards; re-apply approvals that were still waiting in the sidecar
                // when this chat was re-attached from the background (only if the
                // turn that asked for them is still running).
                if !self.pending_approval_restore.is_empty() {
                    let restore = std::mem::take(&mut self.pending_approval_restore);
                    if hydrated && self.state.is_busy() {
                        for rec in &restore {
                            self.state.apply_record(rec);
                        }
                    }
                }
                // Same replay for Computer Use consent prompts that were waiting
                // while this chat was in the background.
                if !self.pending_consent_restore.is_empty() {
                    let restore = std::mem::take(&mut self.pending_consent_restore);
                    if hydrated && self.state.is_busy() {
                        for rec in &restore {
                            self.state.apply_record(rec);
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
                        all.append(&mut self.history_events);
                        self.history_events = all.clone();
                        self.invalidate_ai_changes();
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
            Pending::ClearTaint => {
                if ok {
                    self.state.tainted = false;
                    self.state.taint_reason = None;
                    self.state.toast("success", t("Taint cleared. Earlier untrusted content remains untrusted."));
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.state.toast("error", tv("Clear taint failed: {error}", &[("error", err)]));
                }
            }
            Pending::ApprovalsList => {
                self.persisted_approvals_loading = false;
                if ok {
                    self.persisted_approvals = data.get("grants").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                    self.persisted_approvals_error = None;
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error").to_string();
                    self.persisted_approvals_error = Some(err);
                }
            }
            Pending::ApprovalRevoke => {
                if ok {
                    let removed = data.get("removed").and_then(|v| v.as_u64()).unwrap_or(0);
                    self.state.toast("success", tv("Revoked {n} persisted grant(s).", &[("n", &removed.to_string())]));
                    self.refresh_persisted_approvals();
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.state.toast("error", tv("Approval revoke failed: {error}", &[("error", err)]));
                }
            }
            Pending::Prompt { text, images } => {
                if !ok {
                    // The prompt was rejected: release the soft busy latch so the next
                    // message is not queued forever.
                    self.clear_awaiting_turn_start();
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("");
                    if err.contains("turn already running") {
                        // The sidecar forwarded `turn/ended` before its own turn-end
                        // hooks/done bookkeeping released the active turn. Put the
                        // message back at the head of the queue and retry shortly
                        // instead of silently losing it.
                        if !text.trim().is_empty() || !images.is_empty() {
                            self.queued_prompts.insert(0, QueuedPrompt { text, images });
                            self.schedule_drain_retry(ctx);
                        }
                    } else if !err.is_empty() {
                        // A real synchronous rejection (e.g. missing image attachment):
                        // surface the reason instead of failing silently.
                        self.state.toast("error", err.to_string());
                    }
                }
            }
            Pending::SetReasoningEffort { effort } => {
                if ok {
                    let confirmed = data
                        .get("reasoning_effort")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .filter(|s| !s.is_empty())
                        .or_else(|| if effort.is_empty() { None } else { Some(effort.clone()) })
                        .unwrap_or_default();
                    self.settings.reasoning_effort = confirmed.clone();
                    let _ = self.settings.save(&self.cfg_dir);
                    let label = crate::reasoning::effort_label(&confirmed);
                    self.state.toast("success", format!("{}: {}", t("Reasoning effort"), label));
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.state.toast("error", tv("Reasoning effort change failed: {error}", &[("error", err)]));
                }
            }
            Pending::SetStepTimeout { secs } => {
                if ok {
                    let confirmed = data.get("step_timeout_secs").and_then(|v| v.as_u64()).map(|n| n.min(3600) as u32).unwrap_or(secs.min(3600));
                    self.settings.step_timeout_secs = confirmed;
                    let _ = self.settings.save(&self.cfg_dir);
                    self.state.toast("success", format!("{}: {}s", t("Step timeout"), confirmed));
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.state.toast("error", tv("Step timeout change failed: {error}", &[("error", err)]));
                }
            }
            Pending::SetPtcMode { enabled } => {
                if ok {
                    let confirmed = data.get("ptc_mode").and_then(|v| v.as_bool()).unwrap_or(enabled);
                    self.settings.ptc = confirmed;
                    let _ = self.settings.save(&self.cfg_dir);
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.state.toast("error", tv("PTC mode change failed: {error}", &[("error", err)]));
                }
            }
            Pending::SetLayoutMode { mode } => {
                if ok {
                    let confirmed = data.get("layout_mode").and_then(|v| v.as_str()).unwrap_or(mode.as_str()).to_string();
                    self.settings.layout_mode = confirmed;
                    let _ = self.settings.save(&self.cfg_dir);
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.state.toast("error", tv("Layout mode change failed: {error}", &[("error", err)]));
                }
            }
            Pending::Approval { id, decision, feedback } => {
                self.approval_busy = false;
                if ok {
                    self.state.answer_approval(&id, &decision, feedback.as_deref());
                    self.approval_feedback.clear();
                    self.pending_approval_restore.retain(|r| r.get("id").and_then(|v| v.as_str()) != Some(id.as_str()));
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
                    if err.contains("turn already running") {
                        // Same turn-end race as Pending::Prompt: retry shortly.
                        self.pending_compact = true;
                        self.schedule_drain_retry(ctx);
                    } else if err == "cancelled" {
                        self.state.toast("info", t("Cancelled"));
                    } else {
                        self.state.toast("error", tv("Compact failed: {error}", &[("error", err)]));
                    }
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
            Pending::TaskAction { verb, id } => {
                if verb == "cleanup" {
                    self.task_cleanup_refused = (!ok).then_some(id);
                }
                if ok {
                    if let Some(task) = data.get("task") {
                        self.upsert_orch_task(task);
                    }
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.state.toast("error", tv("Task action failed: {error}", &[("error", err)]));
                }
            }
            Pending::TaskDiff { id } => {
                if ok {
                    let diff = data.get("diff").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    self.task_diff = Some((id, diff));
                    crate::ui::overlays::raise_window(ctx, "task-diff");
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.state.toast("error", tv("Task diff failed: {error}", &[("error", err)]));
                }
            }
            Pending::TaskApply => {
                if ok {
                    if let Some(task) = data.get("task") {
                        self.upsert_orch_task(task);
                    }
                    self.state.toast("success", t("Task applied to the main workspace (changes are unstaged)."));
                    self.refresh_changes(ctx);
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.state.toast("error", tv("Task apply failed: {error}", &[("error", err)]));
                }
            }
            Pending::TaskSteer => {
                if ok {
                    if let Some(task) = data.get("task") {
                        self.upsert_orch_task(task);
                    }
                    self.task_steer = None;
                    self.state.toast("success", t("Steering instruction queued."));
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.state.toast("error", tv("Task steer failed: {error}", &[("error", err)]));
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
            Pending::ChangeAccept { path } => {
                if ok {
                    let p = data.get("path").and_then(|v| v.as_str()).map(normalize_change_path).unwrap_or_else(|| normalize_change_path(&path));
                    self.diff_decisions.insert(p, "accepted".to_string());
                    // Accepting may create/modify files that chat links point at.
                    crate::ui::markdown::invalidate_link_cache(ctx);
                    self.state.toast("success", t("Change accepted"));
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.state.toast("error", err.to_string());
                }
            }
            Pending::ChangeRevert { path, editor } => {
                if ok {
                    let p = data.get("path").and_then(|v| v.as_str()).map(normalize_change_path).unwrap_or_else(|| normalize_change_path(&path));
                    self.diff_decisions.insert(p.clone(), "reverted".to_string());
                    // Reload the "after" side (or empty when a new file was removed) and
                    // refresh any open editor buffer so the revert is reflected immediately.
                    self.read_diff_after(&p);
                    // Text typed after the request stays. The buffer still knows the
                    // old file, so that saving does not overwrite the restored one.
                    let typed_since = self.files.get(&p).is_some_and(|buffer| buffer.dirty && editor.as_ref() != Some(&buffer.content));
                    if !typed_since {
                        self.reload_open_file_from_disk(&p);
                    }
                    self.diff_after_error.remove(&p);
                    // Reverting may delete a file a chat link referenced.
                    crate::ui::markdown::invalidate_link_cache(ctx);
                    self.changes.pending = true;
                    self.changes.last_change = Some(Instant::now());
                    self.state.toast("success", crate::ui::revert_confirm::reverted_text(&data));
                    if typed_since {
                        self.state.toast("info", tv("{path} was reverted on disk. What you typed meanwhile is still in the editor.", &[("path", &p)]));
                    }
                } else {
                    self.change_revert_failed(&path, resp);
                }
            }
            Pending::ArtifactRead { path, handle } => {
                self.diff_loading.remove(&path);
                if ok {
                    let content = data.get("content").and_then(|v| v.as_str()).unwrap_or("");
                    self.diff_before.insert(path.clone(), content.to_string());
                    self.diff_before_error.remove(&path);
                } else {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
                    self.diff_before_error.insert(path.clone(), err.to_string());
                }
                let _ = handle;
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
            // Re-attaching a background sidecar is not a new session start: no toast.
            if !std::mem::take(&mut self.suppress_start_toast) {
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
            }
            if let Some(p) = self.pending_prompt.take() {
                let pending = Pending::Prompt { text: p.text.clone(), images: p.images.clone() };
                if self.rpc_request(p.command(), pending).is_some() {
                    self.begin_awaiting_turn_start();
                }
            }
            if let Some((prompt, item_id)) = self.pending_dispatch.take() {
                let mut cmd = json!({"type": "task_dispatch", "prompt": prompt});
                if let Some(id) = item_id {
                    cmd["item_id"] = json!(id);
                }
                self.rpc_request(cmd, Pending::Dispatch);
            }
            // Messages queued while the session was connecting go out as soon as it is ready.
            self.drain_queued();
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
            CliResult::SessionDeleted(res) => {
                match res {
                    Ok(_) => self.state.toast("success", t("Chat deleted")),
                    Err(e) => self.state.toast("error", e),
                }
                self.refresh_sessions(ctx);
            }
            CliResult::SkillsList { query, result } => {
                self.skills.loading = false;
                self.skills.loaded = true;
                match result {
                    Ok(v) => {
                        self.skills.installed = v.get("skills").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                        // Listing also refreshes the catalog results (bundled, installed,
                        // external Claude Code / Codex / DeepSeek skills and connected repos),
                        // unless the user has searched for something else meanwhile.
                        if self.skills.query == query {
                            self.skills.results = v.get("results").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                        }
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
            CliResult::PluginsList { query, result } => {
                self.plugins.loading = false;
                self.plugins.loaded = true;
                match result {
                    Ok(v) => {
                        self.plugins.installed = v.get("plugins").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                        if self.plugins.query == query {
                            self.plugins.results = v.get("results").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                        }
                        self.plugins.error = None;
                    }
                    Err(e) => self.plugins.error = Some(e),
                }
            }
            CliResult::SourcesList(res) => match res {
                Ok(v) => {
                    // Drop a stale response for a scope the dialog no longer shows (the user
                    // switched Skills ↔ Plugins repositories while the worker was running);
                    // the newer load for the active scope clears `loading`.
                    let scope = v.get("scope").and_then(|x| x.as_str()).unwrap_or("");
                    if scope == self.sources.scope_id() {
                        self.sources.loading = false;
                        self.sources.loaded = true;
                        self.sources.list = v.get("sources").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                        self.sources.presets = v.get("presets").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                        // Selection only keeps preset ids that still exist and are not connected.
                        // `sources.error` is cleared by `load_sources` up front, so the per-item
                        // failure lines restored by `SourcesBatchDone` survive this refresh.
                        let unconnected: HashSet<String> = self
                            .sources
                            .presets
                            .iter()
                            .filter(|p| !p.get("connected").and_then(|c| c.as_bool()).unwrap_or(false))
                            .filter_map(|p| p.get("id").and_then(|x| x.as_str()).map(str::to_string))
                            .collect();
                        self.sources.selected.retain(|id| unconnected.contains(id));
                    }
                }
                Err(e) => {
                    self.sources.loading = false;
                    self.sources.loaded = true;
                    self.sources.error = Some(e);
                }
            },
            CliResult::SourcesProgress { index, target, started, ok, error } => {
                // `index`/`ok` are part of the progress payload (kept for future per-row state).
                let _ = (index, ok);
                if started {
                    if !self.sources.in_flight.contains(&target) {
                        self.sources.in_flight.push(target);
                    }
                } else {
                    self.sources.in_flight.retain(|t| t != &target);
                    if let Some(e) = error {
                        let line = format!("{target}: {e}");
                        match self.sources.error.as_mut() {
                            Some(existing) if !existing.is_empty() => {
                                existing.push('\n');
                                existing.push_str(&line);
                            }
                            _ => self.sources.error = Some(line),
                        }
                    }
                }
                ctx.request_repaint();
            }
            CliResult::SourcesBatchDone(res) => {
                self.sources.loading = false;
                self.sources.in_flight.clear();
                match res {
                    Ok(v) => {
                        let ok = v.get("ok").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                        let failed = v.get("failed").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                        let total = v.get("total").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                        if failed == 0 && total > 1 {
                            self.state.toast("success", tv("Connected {n} repositories", &[("n", &total.to_string())]));
                        } else if failed == 0 {
                            self.state.toast("success", t("Repository connected"));
                        } else if ok > 0 {
                            let ok_s = ok.to_string();
                            let total_s = total.to_string();
                            self.state.toast("warn", tv("Connected {ok} of {total} repositories", &[("ok", &ok_s), ("total", &total_s)]));
                        } else {
                            self.state.toast("error", t("No repository could be connected"));
                        }
                        // Clear the input only when the dialog still shows the scope the batch
                        // was connected into (the user may have switched scopes meanwhile).
                        let same_scope = v.get("scope").and_then(|x| x.as_str()).map(|s| s == self.sources.scope_id()).unwrap_or(true);
                        if ok > 0 && same_scope {
                            self.sources.add_input.clear();
                        }
                        // Keep the per-item failure lines visible across the list refresh.
                        let err_lines = self.sources.error.take();
                        self.load_sources(ctx);
                        self.sources.error = err_lines;
                        // Connected repositories change the Skills/Plugins catalogs.
                        self.load_skills(ctx);
                        self.load_plugins(ctx);
                    }
                    Err(e) => {
                        self.state.toast("error", e.clone());
                        self.load_sources(ctx);
                        self.sources.error = Some(e);
                        self.load_skills(ctx);
                        self.load_plugins(ctx);
                    }
                }
            }
            CliResult::SourcesChanged { verb, result } => {
                self.sources.loading = false;
                match result {
                    Ok(_) => {
                        self.state.toast("success", verb);
                        self.load_sources(ctx);
                        // Connected repositories change the Skills/Plugins catalogs.
                        self.load_skills(ctx);
                        self.load_plugins(ctx);
                    }
                    Err(e) => {
                        self.sources.error = Some(e.clone());
                        self.state.toast("error", e);
                    }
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
            CliResult::IdeExtList(res) => {
                self.ide_ext.loading = false;
                match res {
                    Ok(v) => {
                        self.ide_ext.results = v.get("rows").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                        self.ide_ext_runtime = v.get("runtime").and_then(|x| x.as_str()).map(str::to_string);
                        self.ide_ext.error = None;
                        self.ide_ext.loaded = true;
                    }
                    Err(e) => {
                        self.ide_ext.error = Some(e);
                        self.ide_ext.loaded = true;
                    }
                }
            }
            CliResult::McpMarket { seq, ecosystem, refresh, result } => {
                // Stale response for an ecosystem the user already switched away from.
                if seq != self.mcp.market_seq {
                    return;
                }
                let _ = refresh;
                let st = self.mcp.market.entry(ecosystem).or_default();
                st.loading = false;
                st.loaded = true;
                match result {
                    Ok(entries) => {
                        st.entries = entries;
                        st.error = None;
                    }
                    // Keep previously loaded entries visible alongside the error banner.
                    Err(e) => st.error = Some(e),
                }
            }
            CliResult::McpTest { name, result } => {
                let outcome = match result {
                    Ok(v) => {
                        let transport = v.get("transport").and_then(|x| x.as_str()).unwrap_or("stdio").to_string();
                        let tools = v
                            .get("tools")
                            .and_then(|x| x.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .map(|t| McpTestTool {
                                        name: t.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                                        full_name: t.get("full_name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                                        exposed: t.get("exposed").and_then(|x| x.as_bool()).unwrap_or(true),
                                        description: t.get("description").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let server_info = v.get("server_info").cloned().filter(|x| !x.is_null());
                        McpTestResult::Connected { transport, tools, server_info }
                    }
                    Err(e) => McpTestResult::Failed(e),
                };
                self.mcp.test_results.insert(name, outcome);
                ctx.request_repaint();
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
            CliResult::TeamSnapshot(res) => {
                self.team.loading = false;
                match res {
                    Ok(state) => {
                        self.team.error = None;
                        self.set_team_snapshot(state);
                    }
                    Err(e) => self.team.error = Some(e),
                }
            }
            CliResult::TeamMutation { error, snapshot } => {
                self.team.loading = false;
                let snapshot_error = match snapshot {
                    Ok(state) => {
                        self.set_team_snapshot(state);
                        None
                    }
                    Err(e) => Some(e),
                };
                // A tool error (e.g. revision conflict) wins over the snapshot read, but the
                // board projection is still refreshed so the UI shows the current revision.
                if error.is_some() || snapshot_error.is_some() {
                    self.team.error = error.or(snapshot_error);
                } else {
                    self.team.error = None;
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
                let mut list: Vec<Value> = syms.iter().map(|s| json!({"name": s.name, "kind": s.kind, "path": s.path, "line": s.line, "col": s.col})).collect();
                rank_symbol_hits(&mut list, &q);
                CliResult::SymbolSearch { seq, query: q, result: Ok(json!({"symbols": list, "indexed": indexed})) }
            });
        }
        // 3) text content (case-insensitive literal search across workspace files)
        {
            let q = query.clone();
            let root_c = root.clone();
            rpc::spawn_work(&ctx, tx.clone(), move || {
                let res = tea_workspace::index::search_content(&root_c, &q, false, false, 120).map(|r| {
                    let matches: Vec<Value> = r.matches.iter().map(|m| json!({"path": m.path, "line": m.line, "col": m.col, "preview": m.preview})).collect();
                    json!({"matches": matches, "truncated": r.truncated, "files_scanned": r.files_scanned})
                });
                CliResult::ContentSearch { seq, query: q, result: res }
            });
        }
        // 4) past sessions (indexed search engine with a linear scan fallback)
        {
            let q = query.clone();
            rpc::spawn_work(&ctx, tx, move || {
                let sources: Vec<tea_search::SessionSource> = tea_workspace::sessions::list_session_dirs(&root)
                    .into_iter()
                    .map(|s| tea_search::SessionSource { session_id: s.id, events_path: s.events })
                    .collect();
                let mut req = tea_search::SearchRequest::new(&q);
                req.limit = 30; // keep the previous 30-session cap
                let index_dir = tea_search::default_index_dir(&tea_config::default_config_dir(), &root);
                let frames = match tea_search::SessionSearch::open(&index_dir) {
                    Ok(engine) => {
                        let _ = engine.sync(&sources);
                        engine.search_blocking(&req, &sources)
                    }
                    Err(_) => {
                        let mut frames = Vec::new();
                        tea_search::scan_search(&sources, &req, &mut |frame| frames.push(frame)).map(|_| frames)
                    }
                };
                let result = frames
                    .map(|frames| {
                        let hits: Vec<Value> = frames
                            .iter()
                            .flat_map(|frame| match frame {
                                tea_search::SearchFrame::SessionHits { hits, .. } => hits.iter().map(session_search_hit_json).collect::<Vec<_>>(),
                                _ => Vec::new(),
                            })
                            .collect();
                        json!({"hits": hits})
                    })
                    .map_err(|e| e.to_string());
                CliResult::SessionSearch { seq, query: q, result }
            });
        }
    }

    pub fn refresh_changes(&mut self, ctx: &egui::Context) {
        // A refresh may surface files that chat file links now resolve to: drop cached
        // markdown blocks / link resolutions once.
        crate::ui::markdown::invalidate_link_cache(ctx);
        // The "ai" scope lists pending AI changes derived from the event log, never git.
        if self.changes.scope == "ai" {
            self.changes.pending = false;
            self.changes.loading = false;
            self.changes.loading_since = None;
            return;
        }
        let Some(root) = self.root_path.clone() else { return };
        let scope = self.changes.scope.clone();
        self.changes.loading = true;
        self.changes.loading_since = Some(Instant::now());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || CliResult::GitDiff { scope: scope.clone(), result: Ok(crate::diff::git_diff_in(&root, Some(&scope))) });
    }

    /// Clear a Changes request that never reported back (worker panicked or hung).
    /// Polled every frame via `pump`, which `ui::draw` calls unconditionally.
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
        let cfg = tea_workspace::config_dir();
        let query = self.skills.query.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let _ = tea_workspace::skills::ensure_global_dir(&cfg);
            let home = tea_workspace::home_dir();
            if !cfg!(test) {
                if let Some(home) = home.as_deref() {
                    let _ = tea_workspace::skills::sync_external_skills(&root, &cfg, home);
                }
            }
            let list = tea_workspace::skills::list_installed(&root, &cfg);
            let results = tea_workspace::skills::search_all(&root, &cfg, &query, home.as_deref());
            CliResult::SkillsList { query, result: serde_json::to_value(json!({"skills": list, "results": results})).map_err(|e| e.to_string()) }
        });
    }

    pub fn search_skills(&mut self, ctx: &egui::Context) {
        let root = self.root_path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cfg = tea_workspace::config_dir();
        let q = self.skills.query.clone();
        self.skills.loading = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = tea_workspace::skills::search_all(&root, &cfg, &q, tea_workspace::home_dir().as_deref());
            CliResult::SkillsSearch { query: q, result: serde_json::to_value(json!({"results": res})).map_err(|e| e.to_string()) }
        });
    }

    pub fn skill_action(&mut self, name: Option<&str>, path: Option<&str>, url: Option<&str>, remove: bool, ctx: &egui::Context) {
        let root = self.root_path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cfg = tea_workspace::config_dir();
        let name = name.map(str::to_string);
        let path = path.map(str::to_string);
        let url = url.map(str::to_string);
        self.skills.loading = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = if remove {
                tea_workspace::skills::remove(&root, &cfg, name.as_deref().unwrap_or("")).map(|_| json!({}))
            } else {
                tea_workspace::skills::install(&root, &cfg, name.as_deref(), path.as_deref(), url.as_deref()).map(|_| json!({}))
            };
            CliResult::SkillsChanged(res.map_err(|e| e.to_string()))
        });
    }

    pub fn load_plugins(&mut self, ctx: &egui::Context) {
        self.plugins.loading = true;
        let root = self.root_path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cfg = tea_workspace::config_dir();
        let query = self.plugins.query.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let list = tea_workspace::plugins::list(&root, &cfg);
            let results = tea_workspace::plugins::search_all(&root, &cfg, &query, tea_workspace::home_dir().as_deref());
            CliResult::PluginsList { query, result: serde_json::to_value(json!({"plugins": list, "results": results})).map_err(|e| e.to_string()) }
        });
    }

    pub fn search_plugins(&mut self, ctx: &egui::Context) {
        let root = self.root_path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cfg = tea_workspace::config_dir();
        let q = self.plugins.query.clone();
        self.plugins.loading = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = tea_workspace::plugins::search_all(&root, &cfg, &q, tea_workspace::home_dir().as_deref());
            CliResult::PluginsSearch { query: q, result: serde_json::to_value(json!({"results": res})).map_err(|e| e.to_string()) }
        });
    }

    // ------------------------------------------------------------------ skill / plugin repositories

    /// Open the repository dialog scoped to `scope` (`skills` or `plugins`) and raise it.
    /// Skills and Plugins manage their repositories independently: switching scope clears
    /// the scope-specific dialog state (list, presets, selection and the in-progress input)
    /// and reloads; re-opening the same scope keeps any typed input. The settings window
    /// (embedded sheet or its own OS window) stays open behind the dialog; on desktop the
    /// raise is queued for the main viewport by `raise_window`.
    pub fn open_sources(&mut self, scope: &str, ctx: &egui::Context) {
        let scope = tea_workspace::sources::normalize_scope(scope).unwrap_or(tea_workspace::sources::SCOPE_SKILLS);
        let switched = self.sources.scope_id() != scope;
        self.sources.scope = scope.to_string();
        if switched {
            self.sources.loaded = false;
            self.sources.list.clear();
            self.sources.presets.clear();
            self.sources.add_input.clear();
        }
        self.sources.selected.clear();
        self.sources.error = None;
        // Close the composer popovers like `open_dialog` does; the single dialog slot is
        // replaced so opening the other scope switches the open dialog in place.
        self.model_popup = false;
        self.ws_popup = false;
        self.ctx_popup = false;
        self.dialog = Some(Dialog::Sources);
        self.load_sources(ctx);
        crate::ui::overlays::raise_window(ctx, crate::ui::overlays::dialog_window_id(Dialog::Sources));
    }

    /// Load the connected repositories and presets of the dialog's current scope.
    pub fn load_sources(&mut self, ctx: &egui::Context) {
        let cfg = tea_workspace::config_dir();
        let scope = self.sources.scope_id();
        self.sources.loading = true;
        self.sources.error = None;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let list = tea_workspace::sources::list_sources_scoped(&cfg, scope);
            let presets = tea_workspace::sources::presets_scoped(&cfg, scope);
            let v = serde_json::to_value(json!({"scope": scope, "sources": list, "presets": presets})).map_err(|e| e.to_string());
            CliResult::SourcesList(v)
        });
    }

    /// Connect one or more repositories (GitHub URL / owner/repo / preset id / local folder)
    /// as a batch into the dialog's current scope (`skills` or `plugins`). Remote URLs are
    /// stored immediately (no clone / whole-repo download); local folders are scanned in
    /// place. Per-item progress streams back as `CliResult::SourcesProgress` and the
    /// summary as `CliResult::SourcesBatchDone`.
    pub fn add_sources(&mut self, targets: Vec<String>, ctx: &egui::Context) {
        let mut clean: Vec<String> = Vec::new();
        for target in targets {
            let target = target.trim().to_string();
            if target.is_empty() || clean.contains(&target) {
                continue;
            }
            clean.push(target);
        }
        if clean.is_empty() {
            return;
        }
        let cfg = tea_workspace::config_dir();
        let scope = self.sources.scope_id();
        let total = clean.len();
        self.sources.loading = true;
        self.sources.error = None;
        self.sources.in_flight = clean.clone();
        let tx = self.tx.clone();
        let work_ctx = ctx.clone();
        let events_tx = self.tx.clone();
        let events_ctx = ctx.clone();
        rpc::spawn_work(&work_ctx, tx, move || {
            let on_event = move |ev: tea_workspace::sources::SourceBatchEvent| {
                use tea_workspace::sources::SourceBatchEvent;
                let msg = match ev {
                    SourceBatchEvent::Started { index, target } => {
                        UiMsg::Cli(CliResult::SourcesProgress { index, target, started: true, ok: None, error: None })
                    }
                    SourceBatchEvent::Finished { index, target, result } => match result {
                        Ok(_) => UiMsg::Cli(CliResult::SourcesProgress { index, target, started: false, ok: Some(true), error: None }),
                        Err(e) => UiMsg::Cli(CliResult::SourcesProgress { index, target, started: false, ok: Some(false), error: Some(e) }),
                    },
                };
                let _ = events_tx.send(msg);
                events_ctx.request_repaint();
            };
            let results = tea_workspace::sources::add_sources_scoped(&cfg, &clean, None, scope, &on_event);
            let mut ok = 0usize;
            let mut failed = 0usize;
            for r in &results {
                if r.is_ok() {
                    ok += 1;
                } else {
                    failed += 1;
                }
            }
            let payload = json!({"ok": ok, "failed": failed, "total": total, "scope": scope});
            CliResult::SourcesBatchDone(serde_json::to_value(payload).map_err(|e| e.to_string()))
        });
    }

    /// Connect a single repository (GitHub URL / owner/repo / preset id / local folder) into
    /// the dialog's current scope; thin wrapper around `add_sources` (kept for callers/tests
    /// that connect one target).
    #[allow(dead_code)]
    pub fn add_source(&mut self, target: &str, ctx: &egui::Context) {
        self.add_sources(vec![target.to_string()], ctx);
    }

    /// Disconnect a repository of the dialog's current scope. Only that scope's record is
    /// removed (the same URL connected in the other scope stays); local folders are untouched.
    pub fn remove_source(&mut self, id: &str, ctx: &egui::Context) {
        let cfg = tea_workspace::config_dir();
        let scope = self.sources.scope_id();
        let id = id.to_string();
        self.sources.loading = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = tea_workspace::sources::remove_source_scoped(&cfg, scope, &id).map(|_| json!({}));
            CliResult::SourcesChanged { verb: t("Repository removed").to_string(), result: res.map_err(|e| e.to_string()) }
        });
    }

    /// Refresh one repository of the dialog's current scope: remote repositories refetch
    /// only their small metadata catalog (no clone / download); local folders are rescanned.
    pub fn refresh_source(&mut self, id: &str, ctx: &egui::Context) {
        let cfg = tea_workspace::config_dir();
        let scope = self.sources.scope_id();
        let id = id.to_string();
        self.sources.loading = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = tea_workspace::sources::refresh_source_scoped(&cfg, scope, &id).map(|rec| json!({"source": rec}));
            CliResult::SourcesChanged { verb: t("Repository refreshed").to_string(), result: res.map_err(|e| e.to_string()) }
        });
    }

    pub fn plugin_action(&mut self, verb: &str, name: &str, ctx: &egui::Context) {
        let root = self.root_path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cfg = tea_workspace::config_dir();
        let verb = verb.to_string();
        let name = name.to_string();
        self.plugins.loading = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = match verb.as_str() {
                "remove" => tea_workspace::plugins::remove(&root, &cfg, &name).map(|_| json!({})),
                "enable" => tea_workspace::plugins::set_enabled(&cfg, &name, true).map(|_| json!({})),
                "disable" => tea_workspace::plugins::set_enabled(&cfg, &name, false).map(|_| json!({})),
                "build" => tea_workspace::plugins::build_audit_plugin_binary(&cfg).map(|p| json!({"built": p.display().to_string()})),
                _ => tea_workspace::plugins::install(&root, &cfg, Some(&name), None, None).map(|_| json!({})),
            };
            CliResult::PluginsChanged(res.map_err(|e| e.to_string()))
        });
    }

    // ------------------------------------------------------------------ IDE extensions (VS Code-compatible)

    /// Load installed IDE extensions plus importable ones found in local VS Code-family
    /// extension directories. Runs on a background worker: scanning every local VS Code
    /// extension directory and probing the JavaScript runtime (`bun` / `node --version`)
    /// is too slow to do on the UI thread when the IDE extensions tab is first opened.
    pub fn load_ide_extensions(&mut self, ctx: &egui::Context) {
        self.ide_ext.loading = true;
        self.ide_ext.error = None;
        let cfg_dir = self.cfg_dir.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || CliResult::IdeExtList(Ok(ide_extensions_snapshot(cfg_dir))));
    }

    /// Install a candidate IDE extension found in a local VS Code-family directory. New
    /// extensions stay disabled (and never execute) until explicitly enabled via the gear menu.
    pub fn ide_ext_install(&mut self, id: &str, ctx: &egui::Context) {
        let store = tea_ext::ExtensionsStore::new(self.cfg_dir.clone());
        let dir = self
            .ide_ext
            .results
            .iter()
            .find(|r| r.get("id").and_then(|v| v.as_str()) == Some(id))
            .and_then(|r| r.get("origin").and_then(|v| v.as_str()))
            .map(std::path::PathBuf::from);
        let res = match dir {
            Some(d) => store.install_dir(&d).map(|i| i.id),
            None => Err(format!("extension not found: {id}")),
        };
        match res {
            Ok(installed_id) => {
                self.state.toast("success", format!("{} {installed_id}", t("Installed")));
                self.load_ide_extensions(ctx);
            }
            Err(e) => self.state.toast("error", e),
        }
    }

    /// Enable / disable / uninstall an installed IDE extension from its gear menu.
    pub fn ide_ext_action(&mut self, verb: &str, id: &str, ctx: &egui::Context) {
        let store = tea_ext::ExtensionsStore::new(self.cfg_dir.clone());
        let res = match verb {
            "enable" => store.set_enabled(id, true).map(|_| ()),
            "disable" => store.set_enabled(id, false).map(|_| ()),
            "remove" => store.remove(id).map(|_| ()),
            _ => Err(format!("unknown extension action: {verb}")),
        };
        match res {
            Ok(()) => {
                if verb == "remove" {
                    let key = format!("catalog:{}:{}", CatalogKind::IdeExtension.key_prefix(), id.to_ascii_lowercase());
                    if self.tabs.iter().any(|t| t.id == key) {
                        self.close_tab(&key);
                    }
                }
                self.state.toast("success", t("Done"));
                self.load_ide_extensions(ctx);
            }
            Err(e) => self.state.toast("error", e),
        }
    }

    // ------------------------------------------------------------------ MCP services

    /// Rebuild the installed MCP list (user + trusted project + enabled plugin servers).
    /// Config reads are tiny, so this runs synchronously on the UI thread.
    pub fn reload_mcp_installed(&mut self) {
        let cfg_dir = self.cfg_dir.clone();
        self.mcp.config_path = tea_config::mcp_config::user_mcp_config_path(&cfg_dir).display().to_string();
        self.mcp.installed_workspace = self.root_path.clone();
        self.mcp.installed_error = None;
        if let Err(e) = tea_config::mcp_config::load_user_mcp_config(&cfg_dir) {
            self.mcp.installed_error = Some(e);
        }
        let mut rows: Vec<McpInstalledRow> = Vec::new();
        let mut reserved: Vec<String> = Vec::new();
        // User servers, plus trusted-project servers when a workspace is open.
        let configured: Vec<tea_config::McpServerInfo> = match &self.root_path {
            Some(root) => tea_config::mcp_config::configured_servers(root, &cfg_dir),
            None => tea_config::mcp_config::load_user_mcp_config(&cfg_dir)
                .map(|cfg| cfg.servers.into_iter().map(|server| tea_config::McpServerInfo { source: tea_config::McpServerSource::User, server }).collect())
                .unwrap_or_default(),
        };
        for info in configured {
            let error = tea_config::mcp_config::validate_server(&info.server).err();
            if error.is_none() {
                reserved.push(info.server.name.trim().to_string());
            }
            let source = match info.source {
                tea_config::McpServerSource::User => McpSource::User,
                tea_config::McpServerSource::Project => McpSource::Project,
            };
            rows.push(McpInstalledRow { source, entry: info.server, error });
        }
        // Plugin-contributed servers (read-only; follow plugin enable/disable).
        for (plugin, value) in tea_workspace::plugins::enabled_plugin_mcp_with_source(&cfg_dir) {
            let Some(mut entry) = plugin_mcp_entry(&value) else {
                rows.push(McpInstalledRow {
                    source: McpSource::Plugin(plugin),
                    entry: tea_config::McpServerEntry::default(),
                    error: Some("invalid plugin MCP entry".to_string()),
                });
                continue;
            };
            // Relative `cwd` resolves against the plugin's own directory.
            if let Some(cwd) = entry.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                let p = PathBuf::from(cwd);
                let resolved = if p.is_absolute() { p } else { cfg_dir.join("plugins").join(&plugin).join(p) };
                entry.cwd = Some(resolved.to_string_lossy().to_string());
            }
            let name = entry.name.trim().to_string();
            let mut error = tea_config::mcp_config::validate_server(&entry).err();
            if error.is_none() {
                if !name.is_empty() && reserved.iter().any(|n| n == &name) {
                    error = Some("name already in use by another MCP server".to_string());
                } else if !name.is_empty() {
                    reserved.push(name);
                }
            }
            rows.push(McpInstalledRow { source: McpSource::Plugin(plugin), entry, error });
        }
        self.mcp.installed = rows;
        self.mcp.installed_loaded = true;
    }

    /// Open Settings → MCP services (used by the nav and `TEA_UI_STATE=settings=mcp`).
    pub fn open_mcp_page(&mut self, ctx: &egui::Context) {
        self.settings_open = true;
        self.settings_page = SettingsPage::Mcp;
        self.reload_mcp_installed();
        if self.mcp.tab == McpTab::Market {
            self.ensure_mcp_market_loaded(ctx);
        }
    }

    /// Settings-header Refresh on the MCP page: reload installed synchronously and re-fetch
    /// the current marketplace ecosystem (`refresh = true` bypasses the 6 h cache).
    pub fn refresh_mcp(&mut self, ctx: &egui::Context) {
        self.reload_mcp_installed();
        let eco = self.mcp.market_ecosystem.clone();
        self.load_mcp_market(ctx, &eco, true);
    }

    pub fn select_mcp_tab(&mut self, tab: McpTab, ctx: &egui::Context) {
        self.mcp.tab = tab;
        if tab == McpTab::Market {
            self.ensure_mcp_market_loaded(ctx);
        }
    }

    fn ensure_mcp_market_loaded(&mut self, ctx: &egui::Context) {
        let eco = self.mcp.market_ecosystem.clone();
        let needs = self.mcp.market.get(&eco).map(|s| !s.loaded && !s.loading).unwrap_or(true);
        if needs {
            self.load_mcp_market(ctx, &eco, false);
        }
    }

    pub fn select_mcp_ecosystem(&mut self, eco: &str, ctx: &egui::Context) {
        let Some(eco) = tea_workspace::mcp_market::normalize_market_ecosystem(eco) else { return };
        if self.mcp.market_ecosystem != eco {
            self.mcp.market_ecosystem = eco.to_string();
            self.mcp.market_query.clear();
            self.mcp.market_replace_armed = None;
        }
        self.ensure_mcp_market_loaded(ctx);
    }

    /// Load the marketplace listing for `ecosystem` on a background worker. The response
    /// is tagged with `seq`; only the latest request's response is applied.
    pub fn load_mcp_market(&mut self, ctx: &egui::Context, ecosystem: &str, refresh: bool) {
        let Some(eco) = tea_workspace::mcp_market::normalize_market_ecosystem(ecosystem) else { return };
        self.mcp.market_seq = self.mcp.market_seq.wrapping_add(1);
        let seq = self.mcp.market_seq;
        self.mcp.market_ecosystem = eco.to_string();
        {
            let st = self.mcp.market.entry(eco.to_string()).or_default();
            st.loading = true;
        }
        let cfg = self.cfg_dir.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let result = tea_workspace::mcp_market::list_mcp_market(&cfg, eco, refresh);
            CliResult::McpMarket { seq, ecosystem: eco.to_string(), refresh, result }
        });
    }

    pub fn start_add_mcp(&mut self) {
        self.mcp.form = Some(McpDraft::blank());
        self.mcp.confirm_delete = None;
    }

    pub fn start_edit_mcp(&mut self, name: &str) {
        let name = name.trim();
        let raw = self.mcp.installed.iter().find(|r| r.is_user() && r.name() == name).map(|r| r.entry.clone());
        match raw {
            Some(entry) => {
                self.mcp.form = Some(McpDraft::from_entry(&entry));
                self.mcp.confirm_delete = None;
            }
            None => self.state.toast("error", tv("MCP server `{name}` not found", &[("name", name)])),
        }
    }

    /// Validate + save the add/edit form into `mcp_config.toml`. Returns true on success;
    /// on failure the form stays open with an inline error.
    pub fn save_mcp_draft(&mut self) -> bool {
        let Some(draft) = self.mcp.form.clone() else { return false };
        let existing = draft.editing.as_deref().and_then(|orig| self.mcp.installed.iter().find(|r| r.is_user() && r.name() == orig).map(|r| r.entry.clone()));
        let entry = match draft.to_entry(existing.as_ref()) {
            Ok(e) => e,
            Err(e) => {
                if let Some(f) = self.mcp.form.as_mut() {
                    f.error = Some(e);
                }
                return false;
            }
        };
        // Creating a new server must not silently overwrite an existing one.
        if draft.editing.is_none() && self.mcp.installed.iter().any(|r| r.is_user() && r.name() == entry.name) {
            if let Some(f) = self.mcp.form.as_mut() {
                f.error = Some(tv("An MCP server named `{name}` already exists", &[("name", &entry.name)]));
            }
            return false;
        }
        match tea_config::mcp_config::upsert_mcp_server(&self.cfg_dir, &entry) {
            Ok(_) => {
                self.mcp.form = None;
                self.reload_mcp_installed();
                self.state.toast("success", t("MCP server saved"));
                true
            }
            Err(e) => {
                if let Some(f) = self.mcp.form.as_mut() {
                    f.error = Some(e);
                }
                false
            }
        }
    }

    pub fn toggle_mcp_server(&mut self, name: &str, enabled: bool) {
        let name = name.trim();
        match tea_config::mcp_config::set_mcp_server_enabled(&self.cfg_dir, name, enabled) {
            Ok(_) => {
                self.reload_mcp_installed();
                self.state.toast("success", t(if enabled { "MCP server enabled" } else { "MCP server disabled" }));
            }
            Err(e) => self.state.toast("error", e),
        }
    }

    pub fn delete_mcp_server(&mut self, name: &str) {
        let name = name.trim().to_string();
        match tea_config::mcp_config::delete_mcp_server(&self.cfg_dir, &name) {
            Ok(_) => {
                if self.mcp.confirm_delete.as_deref() == Some(name.as_str()) {
                    self.mcp.confirm_delete = None;
                }
                if self.mcp.form.as_ref().and_then(|f| f.editing.as_deref()) == Some(name.as_str()) {
                    self.mcp.form = None;
                }
                self.mcp.test_results.remove(&name);
                self.reload_mcp_installed();
                self.state.toast("success", t("MCP server deleted"));
            }
            Err(e) => self.state.toast("error", e),
        }
    }

    /// Connect to one MCP server off the UI thread and list its tools.
    pub fn test_mcp_server(&mut self, name: &str, ctx: &egui::Context) {
        let name = name.trim().to_string();
        let Some(row) = self.mcp.installed.iter().find(|r| r.name() == name && r.error.is_none()) else {
            self.state.toast("error", tv("MCP server `{name}` not found", &[("name", &name)]));
            return;
        };
        let cfg = mcp_server_config(&row.entry);
        self.mcp.test_results.insert(name.clone(), McpTestResult::Running);
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let result = mcp_test_connect(&cfg);
            CliResult::McpTest { name, result }
        });
    }

    /// Install (or replace) a marketplace entry into `mcp_config.toml`, passing the
    /// required environment values typed for `entry.id`. Errors stay inline on the card.
    pub fn install_mcp_market_entry(&mut self, entry: &tea_workspace::mcp_market::McpMarketEntry, replace: bool) -> bool {
        let id = entry.id.clone();
        let mut provided: BTreeMap<String, String> = BTreeMap::new();
        if let Some(vals) = self.mcp.market_env.get(&id) {
            for var in &entry.required_env {
                if let Some(v) = vals.get(var).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    provided.insert(var.clone(), v.to_string());
                }
            }
        }
        match tea_workspace::mcp_market::install_market_entry_opts(&self.cfg_dir, entry, &provided, replace) {
            Ok(saved) => {
                self.mcp.market_install_error.remove(&id);
                self.mcp.market_replace_armed = None;
                self.mcp.market_env_open.remove(&id);
                self.reload_mcp_installed();
                self.state.toast("success", tv("Installed MCP server `{name}`", &[("name", &saved.name)]));
                true
            }
            Err(e) => {
                // Backend errors list missing variable names only, never values.
                self.mcp.market_install_error.insert(id, e);
                false
            }
        }
    }

    pub fn open_mcp_url(&mut self, url: &str) {
        if let Err(e) = crate::ui::menu::open_url(url) {
            self.state.toast("error", format!("{}: {e}", t("Could not open URL")));
        }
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
        let root = self.root_path.clone().or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("."));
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
            if c.is_empty() {
                None
            } else {
                Some(c)
            }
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

    // ------------------------------------------------------------------ per-frame pump

    /// Called once per frame from `ui::draw`: reaps a stuck Changes spinner, force-kills a
    /// sidecar that ignored the shutdown grace period, and releases an awaiting-turn-start
    /// latch whose prompt never produced `turn/started`.
    pub fn pump(&mut self) {
        self.check_changes_timeout();
        self.check_pending_rpc_shutdown();
        self.check_awaiting_turn_start_timeout();
    }

    // ------------------------------------------------------------------ external terminal / run menu

    /// `Run → Open external terminal`: open a new terminal window at the workspace folder
    /// (Windows: PowerShell `-NoExit`, fallback `cmd.exe /K`; macOS: Terminal.app; Unix:
    /// `$TERMINAL` / `x-terminal-emulator` / `gnome-terminal` / `konsole` / `xterm`).
    pub fn open_external_terminal(&mut self) {
        let Some(root) = self.root_path.clone() else {
            self.state.toast("warn", t("Open a workspace folder first"));
            return;
        };
        let ws = display_path(&root);
        if let Err(e) = open_terminal_with_command(&ws, None) {
            self.state.toast("error", tv("Terminal failed to start: {error}", &[("error", &e)]));
        }
    }

    /// `Run → Compile / Run / Test`: detect the workspace project type (see
    /// [`project_command`]) and run its command in a new external terminal window opened
    /// at the workspace folder.
    pub fn run_project_action(&mut self, action: ProjectAction) {
        let Some(root) = self.root_path.clone() else {
            self.state.toast("warn", t("Open a workspace folder first"));
            return;
        };
        match project_command(&root, action) {
            Ok(cmd) => {
                let ws = display_path(&root);
                if let Err(e) = open_terminal_with_command(&ws, Some(&cmd)) {
                    self.state.toast("error", tv("Terminal failed to start: {error}", &[("error", &e)]));
                }
            }
            Err(key) => self.state.toast("warn", t(key)),
        }
    }

    // ------------------------------------------------------------------ agent memory

    /// Path of the workspace agent memory file (`<workspace>/.tea/MEMORY.md`).
    pub fn memory_path(&self) -> Option<PathBuf> {
        if !self.state.workspace.is_empty() {
            return Some(PathBuf::from(&self.state.workspace).join(".tea").join("MEMORY.md"));
        }
        self.root_path.as_ref().map(|r| r.join(".tea").join("MEMORY.md"))
    }

    /// Read `<workspace>/.tea/MEMORY.md` into `memory_text` (a missing file is an
    /// empty memory, not an error).
    pub fn load_memory(&mut self) {
        self.memory_error = None;
        self.memory_saved.clear();
        let Some(path) = self.memory_path() else {
            self.memory_text.clear();
            self.memory_loaded = false;
            return;
        };
        match TextFile::read(&path, None) {
            Ok(file) => {
                self.memory_saved.clone_from(&file.text);
                self.memory_text = file.text;
                self.memory_loaded = true;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.memory_text.clear();
                self.memory_loaded = true;
            }
            Err(e) => {
                self.memory_loaded = false;
                self.memory_error = Some(format!("{e}"));
            }
        }
    }

    /// Write `memory_text` back to `<workspace>/.tea/MEMORY.md`, creating the
    /// `.tea` directory when needed. An existing file keeps its encoding.
    /// Toasts the outcome.
    pub fn save_memory(&mut self) {
        let Some(path) = self.memory_path() else {
            self.state.toast("warn", t("Open a workspace folder first"));
            return;
        };
        let res = (|| {
            let _lock = path.parent().and_then(Path::parent).map(|root| lock_for_saving(root, &path)).transpose().map_err(std::io::Error::other)?;
            let bytes = match TextFile::read(&path, None) {
                Ok(old) if old.text != self.memory_saved => {
                    return Err(std::io::Error::other("file changed on disk since it was opened; copy what you have written and reload the memory"));
                }
                Ok(old) => old.with_text(&self.memory_text)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.memory_text.clone().into_bytes(),
                // The editor does not show what this file holds.
                Err(e) => return Err(e),
            };
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, bytes)
        })()
        .map_err(|e| e.to_string());
        match res {
            Ok(()) => {
                self.memory_error = None;
                self.memory_saved.clone_from(&self.memory_text);
                self.memory_loaded = true;
                self.state.toast("success", t("Memory saved"));
            }
            Err(e) => {
                self.memory_error = Some(e.clone());
                self.state.toast("error", tv("Save failed: {error}", &[("error", &e)]));
            }
        }
    }

    // ------------------------------------------------------------------ shared Team board

    /// Where the Team board view lives: `"activity_bar"` (default) or `"agents_tab"`.
    pub fn team_view_placement(&self) -> &str {
        if self.settings.team_view_placement == settings::TEAM_PLACEMENT_AGENTS_TAB {
            settings::TEAM_PLACEMENT_AGENTS_TAB
        } else {
            settings::TEAM_PLACEMENT_ACTIVITY_BAR
        }
    }

    /// The Team board is its own activity-rail view (the default placement).
    pub fn team_in_activity_bar(&self) -> bool {
        self.team_view_placement() == settings::TEAM_PLACEMENT_ACTIVITY_BAR
    }

    /// The Team board is a tab inside the Agents view.
    pub fn team_in_agents_tab(&self) -> bool {
        self.team_view_placement() == settings::TEAM_PLACEMENT_AGENTS_TAB
    }

    /// Switch the Team view placement (`"activity_bar"` or `"agents_tab"`), applying it
    /// immediately and persisting the choice. Moving the view between placements keeps the
    /// active view coherent:
    /// - `activity_bar` → `agents_tab` while the Team rail view is active: the Agents view
    ///   opens with its Team tab selected;
    /// - `agents_tab` → `activity_bar`: the Agents view returns to its plain agent list
    ///   (the Team view is available from the activity rail again).
    pub fn set_team_placement(&mut self, placement: &str) {
        let next = settings::normalize_team_view_placement(placement);
        if self.settings.team_view_placement == next {
            return;
        }
        self.settings.team_view_placement = next.clone();
        if next == settings::TEAM_PLACEMENT_AGENTS_TAB {
            if self.left_view == LeftView::Team {
                self.left_view = LeftView::Agents;
                self.team_tab = true;
                self.sidebar_open = true;
            }
        } else {
            self.team_tab = false;
        }
        let _ = self.settings.save(&self.cfg_dir);
    }

    /// Switch between the Agents and Team tabs inside the Agents view (agents_tab
    /// placement). Selecting the Team tab loads the board.
    pub fn set_team_tab(&mut self, team: bool, ctx: &egui::Context) {
        if self.team_tab == team {
            return;
        }
        self.team_tab = team;
        if team {
            self.refresh_team(ctx);
        } else {
            ctx.request_repaint();
        }
    }

    /// Workspace folder the Team board is resolved for.
    pub fn team_workspace(&self) -> PathBuf {
        if !self.state.workspace.trim().is_empty() {
            return PathBuf::from(&self.state.workspace);
        }
        if let Some(root) = &self.root_path {
            return root.clone();
        }
        if !self.settings.last_workspace.trim().is_empty() {
            return PathBuf::from(&self.settings.last_workspace);
        }
        std::env::current_dir().unwrap_or_default()
    }

    /// Directory holding the Team board's `board.jsonl`: the hermetic test override when
    /// set, else `tea_team::Board::discover` for the current workspace and Tea home
    /// (honors `TEA_TEAM_DIR` and resolves linked worktrees to their main repository).
    pub fn team_board_dir(&self) -> PathBuf {
        if let Some(dir) = &self.team_dir_override {
            return dir.clone();
        }
        tea_team::Board::discover(&self.team_workspace(), &tea_config::default_config_dir()).dir().to_path_buf()
    }

    /// Apply a board snapshot and drop selections whose task / member vanished.
    pub fn set_team_snapshot(&mut self, state: tea_team::BoardState) {
        if let Some(sel) = &self.team.selected_task {
            if !state.tasks.contains_key(sel) {
                self.team.selected_task = None;
            }
        }
        if let Some(sel) = &self.team.selected_member {
            if !state.members.contains_key(sel) {
                self.team.selected_member = None;
            }
        }
        self.team.loaded = Some(state);
    }

    /// Reload the Team board snapshot on a worker thread.
    pub fn refresh_team(&mut self, ctx: &egui::Context) {
        let dir = self.team_board_dir();
        self.team.loading = true;
        self.team.error = None;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let res = (|| -> Result<tea_team::BoardState, String> {
                let board = tea_team::Board::open(dir).map_err(|e| e.to_string())?;
                board.snapshot().map_err(|e| e.to_string())
            })();
            CliResult::TeamSnapshot(res)
        });
    }

    /// Run one Team tool (`team_task_create`, `team_task_update`, `team_task_comment`,
    /// `team_message_send`, `team_read`, …) as the human user on a worker thread, then
    /// re-snapshot the board. Tool errors (revision conflicts, validation) land in
    /// `app.team.error`; the fresh snapshot is still applied so a stale revision can be
    /// retried with the current one.
    pub fn team_act(&mut self, ctx: &egui::Context, tool: &str, args: Value) {
        let dir = self.team_board_dir();
        let tool = tool.to_string();
        self.team.loading = true;
        self.team.error = None;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rpc::spawn_work(&ctx, tx, move || {
            let (error, snapshot) = (|| {
                let board = match tea_team::Board::open(&dir) {
                    Ok(b) => b,
                    Err(e) => return (None, Err(e.to_string())),
                };
                let error = if tool.is_empty() { None } else { tea_team::tools::call_tool(&board, tea_team::USER_MEMBER, &tool, &args).err() };
                let snapshot = board.snapshot().map_err(|e| e.to_string());
                (error, snapshot)
            })();
            CliResult::TeamMutation { error, snapshot }
        });
    }

    fn check_pending_rpc_shutdown(&mut self) {
        let Some(pending) = self.pending_rpc_start.as_ref() else { return };
        if pending.force_killed || pending.since.elapsed() < std::time::Duration::from_secs(8) {
            return;
        }
        let pid = self.rpc.as_ref().map(|r| r.pid);
        if let Some(pid) = pid {
            rpc::terminate_process_tree(pid);
        }
        if let Some(pending) = self.pending_rpc_start.as_mut() {
            pending.force_killed = true;
        }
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

/// Command run by `Run → Compile / Run / Test` for the project detected in `root`:
/// - `Cargo.toml` → `cargo build` / `cargo run` / `cargo test`
/// - `package.json` → `npm run build` / `npm start` / `npm test`
/// - `CMakeLists.txt` → `cmake --build build` for Build and Run, `ctest --test-dir build` for Test
/// - `main.py` / `pyproject.toml` → Build: no build command (toast); Run: `python main.py`
///   (only when `main.py` exists, otherwise toast); Test: `pytest`
///
/// Returns `Err(i18n_key)` when the project type is unknown or has no command for the
/// requested action (the caller shows it as a warning toast).
pub fn project_command(root: &Path, action: ProjectAction) -> Result<String, &'static str> {
    let has = |name: &str| root.join(name).is_file();
    if has("Cargo.toml") {
        return Ok(match action {
            ProjectAction::Build => "cargo build",
            ProjectAction::Run => "cargo run",
            ProjectAction::Test => "cargo test",
        }
        .to_string());
    }
    if has("package.json") {
        return Ok(match action {
            ProjectAction::Build => "npm run build",
            ProjectAction::Run => "npm start",
            ProjectAction::Test => "npm test",
        }
        .to_string());
    }
    if has("CMakeLists.txt") {
        return Ok(match action {
            ProjectAction::Build | ProjectAction::Run => "cmake --build build",
            ProjectAction::Test => "ctest --test-dir build",
        }
        .to_string());
    }
    if has("main.py") || has("pyproject.toml") {
        return match action {
            ProjectAction::Build => Err("No build command for this project"),
            ProjectAction::Run if has("main.py") => Ok("python main.py".to_string()),
            ProjectAction::Run => Err("No run command for this project"),
            ProjectAction::Test => Ok("pytest".to_string()),
        };
    }
    Err("No project type detected")
}

/// Open a new external terminal window at `ws`, optionally running `command` in it.
///
/// - Windows: `powershell.exe -NoExit -Command "Set-Location -LiteralPath '<ws>'; <cmd>"`
///   in a new console (`CREATE_NEW_CONSOLE`), falling back to `cmd.exe /K "cd /d <ws> && <cmd>"`.
/// - macOS: `open -a Terminal <ws>` (or `osascript` telling Terminal to `do script` the command).
/// - Unix: `$TERMINAL`, `x-terminal-emulator`, `gnome-terminal`, `konsole`, `xterm`.
pub fn open_terminal_with_command(ws: &str, command: Option<&str>) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        let script = match command {
            Some(cmd) => format!("Set-Location -LiteralPath '{}'; {cmd}", ws.replace('\'', "''")),
            None => format!("Set-Location -LiteralPath '{}'", ws.replace('\'', "''")),
        };
        let mut ps = std::process::Command::new("powershell.exe");
        ps.args(["-NoExit", "-Command", &script]).creation_flags(CREATE_NEW_CONSOLE);
        if ps.spawn().is_ok() {
            return Ok(());
        }
        let mut line = format!("cd /d \"{ws}\"");
        if let Some(cmd) = command {
            line.push_str(" && ");
            line.push_str(cmd);
        }
        let mut c = std::process::Command::new("cmd.exe");
        c.raw_arg(format!("/S /K \"{line}\"")).creation_flags(CREATE_NEW_CONSOLE);
        c.spawn().map(|_| ()).map_err(|e| format!("cmd.exe: {e}"))
    }
    #[cfg(target_os = "macos")]
    {
        match command {
            None => std::process::Command::new("open").args(["-a", "Terminal", ws]).spawn().map(|_| ()).map_err(|e| format!("open: {e}")),
            Some(cmd) => {
                let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
                let script = format!("cd \"{}\" && {}", esc(ws), esc(cmd));
                std::process::Command::new("osascript")
                    .args(["-e", &format!("tell application \"Terminal\" to do script \"{script}\"")])
                    .spawn()
                    .map(|_| ())
                    .map_err(|e| format!("osascript: {e}"))
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let q = |s: &str| s.replace('\'', "'\\''");
        let shell_cmd = match command {
            Some(cmd) => format!("cd '{}' && {cmd}; exec sh", q(ws)),
            None => format!("cd '{}' && exec sh", q(ws)),
        };
        let inner = match command {
            Some(cmd) => format!("{cmd}; exec sh"),
            None => "exec sh".to_string(),
        };
        let mut attempts: Vec<std::process::Command> = Vec::new();
        if let Ok(term) = std::env::var("TERMINAL") {
            let term = term.trim().to_string();
            if !term.is_empty() {
                let mut c = std::process::Command::new(term);
                c.args(["-e", "sh", "-c", &shell_cmd]);
                attempts.push(c);
            }
        }
        for (bin, args) in [
            ("x-terminal-emulator", vec!["-e".to_string(), "sh".to_string(), "-c".to_string(), shell_cmd.clone()]),
            ("gnome-terminal", vec!["--working-directory".to_string(), ws.to_string(), "--".to_string(), "sh".to_string(), "-c".to_string(), inner.clone()]),
            ("konsole", vec!["--workdir".to_string(), ws.to_string(), "-e".to_string(), "sh".to_string(), "-c".to_string(), inner.clone()]),
            ("xterm", vec!["-e".to_string(), "sh".to_string(), "-c".to_string(), shell_cmd.clone()]),
        ] {
            let mut c = std::process::Command::new(bin);
            c.args(&args);
            attempts.push(c);
        }
        let mut last = String::from("no terminal emulator found (set $TERMINAL)");
        for mut c in attempts {
            match c.spawn() {
                Ok(_) => return Ok(()),
                Err(e) => last = format!("{e}"),
            }
        }
        Err(last)
    }
}

pub fn display_path(p: &Path) -> String {
    let s = p.display().to_string();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

/// True when two workspace paths point at the same folder (canonicalized when
/// possible, otherwise a normalized, case-insensitive string comparison).
fn same_workspace_path(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => {
            let norm = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
            norm(a) == norm(b)
        }
    }
}

/// Rebuild the raw `approval_request` record for a pending approval so it can be
/// stashed with a detached session and replayed into the timeline on re-attach.
fn approval_request_record(a: &crate::state::ApprovalRequest) -> Value {
    let mut rec = json!({
        "type": "approval_request",
        "id": a.id,
        "call_id": a.call_id,
        "tool": a.tool,
        "action": a.action,
        "resource": a.resource,
        "reason": a.reason,
        "preview": a.preview,
        "rememberable": a.rememberable,
        "persistable": a.persistable,
        "risk": a.risk,
        "diff": a.diff,
    });
    if let Some(tid) = &a.task_id {
        rec["task_id"] = json!(tid);
    }
    rec
}

/// Rebuild the raw `consent_request` response record for a pending Computer Use
/// consent request so it can be stashed with a detached session and replayed on
/// re-attach (same shape the RPC server emits).
fn consent_request_record(c: &crate::state::PendingConsent) -> Value {
    json!({
        "type": "response",
        "command": "consent_request",
        "success": true,
        "data": {
            "request_id": c.request_id,
            "app_id": c.app_id,
            "app_name": c.app_name,
            "exe_path": c.exe_path,
            "reason": c.reason,
        }
    })
}

/// Load the Computer Use config (`cua_config.json`) from an explicit config dir.
/// Shared by the settings page and tests so tests never touch the real `~/.tea`.
pub fn load_cua_config_from(config_dir: &Path) -> tea_config::cua::CuaConfig {
    tea_config::cua::load_cua_config_in(config_dir)
}

/// Keeps agents from writing `target` until it is saved. Where no agent has
/// worked yet, there is no `.tea` folder, and none is created for this.
fn lock_for_saving(root: &Path, target: &Path) -> Result<Option<FileLockGuard>, String> {
    let owner = format!("{}:editor", std::process::id());
    root.join(".tea").is_dir().then(|| acquire_workspace_lock(root, target, &owner, "editor", default_lock_timeout())).transpose()
}

/// Save the Computer Use config (`cua_config.json`) into an explicit config dir.
#[cfg(test)]
pub fn save_cua_config_to(config_dir: &Path, cfg: &tea_config::cua::CuaConfig) -> Result<(), String> {
    tea_config::cua::save_cua_config_in(config_dir, cfg)
}

impl NativeApp {
    /// Directory holding `cua_config.json`: `tea_config::default_config_dir()`
    /// unless a test overrode it with `cua_dir_override`.
    pub fn cua_config_dir(&self) -> PathBuf {
        self.cua_dir_override.clone().unwrap_or_else(tea_config::default_config_dir)
    }

    /// Full path of `cua_config.json` for this app instance.
    pub fn cua_config_path(&self) -> PathBuf {
        tea_config::cua::cua_config_path_in(&self.cua_config_dir())
    }

    /// Load the Computer Use config (missing/corrupt files yield the disabled default).
    pub fn load_cua_config(&self) -> tea_config::cua::CuaConfig {
        load_cua_config_from(&self.cua_config_dir())
    }

    /// Change the saved Computer Use config; running sessions add grants to it.
    pub fn update_cua_config(&self, change: impl FnOnce(&mut tea_config::cua::CuaConfig)) -> Result<(), String> {
        tea_config::cua::update_cua_config_in(&self.cua_config_dir(), change)
    }
}

pub fn project_list(s: &str) -> Vec<String> {
    s.split('\n').map(|x| x.trim()).filter(|x| !x.is_empty()).map(str::to_string).collect()
}

/// Trust / effective-config view shown in Settings → Workspace trust (port of the host's `trust_view`).
pub fn trust_view(root: &Path) -> Value {
    let config_dir = tea_config::default_config_dir();
    let eff = tea_config::load_effective_in(root, &config_dir);
    let layout = tea_layout::resolve_for_in(root, &config_dir);
    json!({
        "root": display_path(root),
        "config_dir": config_dir.display().to_string(),
        "user_config_path": eff.user_config_path.display().to_string(),
        "project_config_path": eff.project_config_path.display().to_string(),
        "trusted": eff.trusted,
        "project_config_loaded": eff.project_config_loaded,
        "warnings": eff.warnings.iter().chain(&layout.problem).collect::<Vec<_>>(),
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

/// JSON shape of a native session-search hit: a superset of the legacy
/// `tea_workspace::sessions::SessionHit` keys (`session_id`, `seq`, `kind`,
/// `snippet`) so the UI keeps working unchanged.
fn session_search_hit_json(hit: &tea_search::SessionHit) -> Value {
    json!({
        "session_id": hit.session_id,
        "seq": hit.best_seq,
        "kind": hit.kind,
        "snippet": hit.snippet,
        "score": hit.score,
        "title": hit.title,
        "updated_at": hit.updated_at,
        "spans": hit.spans,
        "snippet_start": hit.snippet_start,
        "best_seq": hit.best_seq,
        "match_count": hit.match_count,
    })
}

/// Clamp a per-tool-step timeout to the supported `0..=3600` seconds window
/// (`0` = no limit).
pub fn clamp_step_timeout_secs(secs: u32) -> u32 {
    secs.min(3600)
}

/// Truncate `content` to at most `max_bytes` bytes without splitting a UTF-8 character.
fn truncate_utf8_bytes(content: String, max_bytes: usize) -> String {
    if content.len() <= max_bytes {
        return content;
    }
    let mut cut = max_bytes;
    while cut > 0 && !content.is_char_boundary(cut) {
        cut -= 1;
    }
    content[..cut].to_string()
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "props_app.rs"]
mod props;

#[cfg(test)]
#[path = "props_app_flow.rs"]
mod props_flow;
