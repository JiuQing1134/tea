//! Persisted UI settings for the native desktop app (`<config dir>/ui_config.json`).
//! Replaces the browser `localStorage` keys the web UI used (theme, language, panel
//! chrome, composer defaults, recent workspaces, saved prompts). The legacy
//! `native-ui.json` is still read and copied to the new name on first load; new
//! writes always target `ui_config.json`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Canonical UI settings file name (`<config dir>/ui_config.json`).
pub const UI_CONFIG_FILE: &str = "ui_config.json";
/// Legacy UI settings file name (`<config dir>/native-ui.json`).
pub const LEGACY_UI_CONFIG_FILE: &str = "native-ui.json";
/// Team view placement: the Team board is its own activity-rail icon + sidebar view.
pub const TEAM_PLACEMENT_ACTIVITY_BAR: &str = "activity_bar";
/// Team view placement: the Team board is a "Team" tab inside the Agents view.
pub const TEAM_PLACEMENT_AGENTS_TAB: &str = "agents_tab";
/// Chat dock placement: the chat fills the main column / split pane (default).
pub const CHAT_DOCK_MAIN: &str = "main";
/// Chat dock placement: the chat is docked at the bottom of the left sidebar.
pub const CHAT_DOCK_SIDEBAR: &str = "sidebar";
/// Chat dock placement: the chat is a movable, resizable floating panel.
pub const CHAT_DOCK_FLOAT: &str = "float";
/// Default share of the sidebar height given to the chat while docked in the sidebar.
pub const CHAT_SIDEBAR_RATIO_DEFAULT: f32 = 0.5;
/// Minimum share of the sidebar height given to the chat while docked in the sidebar.
pub const CHAT_SIDEBAR_RATIO_MIN: f32 = 0.25;
/// Maximum share of the sidebar height given to the chat while docked in the sidebar.
pub const CHAT_SIDEBAR_RATIO_MAX: f32 = 0.75;

pub fn config_dir() -> PathBuf {
    tea_config::default_config_dir()
}

pub fn settings_path(config_dir: &Path) -> PathBuf {
    config_dir.join(UI_CONFIG_FILE)
}

fn legacy_settings_path(config_dir: &Path) -> PathBuf {
    config_dir.join(LEGACY_UI_CONFIG_FILE)
}

/// Recoverable dirty editor buffer stored outside the workspace so a process
/// crash or forced shutdown never silently loses manual edits.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct EditorDraft {
    pub workspace: String,
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub original: String,
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn normalized_draft_root(workspace: &Path) -> String {
    let s = workspace.canonicalize().unwrap_or_else(|_| workspace.to_path_buf()).to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

fn drafts_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("native-drafts")
}

fn draft_path(config_dir: &Path, workspace: &Path, rel_path: &str) -> PathBuf {
    let key = format!("{}\n{}", normalized_draft_root(workspace), rel_path.replace('\\', "/"));
    drafts_dir(config_dir).join(format!("draft-{:016x}.json", fnv1a64(key.as_bytes())))
}

pub fn save_editor_draft(config_dir: &Path, workspace: &Path, rel_path: &str, content: &str, original: &str) -> Result<(), String> {
    let draft = EditorDraft {
        workspace: normalized_draft_root(workspace),
        path: rel_path.replace('\\', "/"),
        content: content.to_string(),
        original: original.to_string(),
    };
    let body = serde_json::to_vec(&draft).map_err(|e| e.to_string())?;
    tea_config::write_private_atomic(&draft_path(config_dir, workspace, rel_path), &body).map_err(|e| format!("save editor draft: {e}"))
}

pub fn clear_editor_draft(config_dir: &Path, workspace: &Path, rel_path: &str) {
    let _ = std::fs::remove_file(draft_path(config_dir, workspace, rel_path));
}

pub fn load_editor_drafts(config_dir: &Path, workspace: &Path) -> Vec<EditorDraft> {
    let want = normalized_draft_root(workspace);
    let Ok(entries) = std::fs::read_dir(drafts_dir(config_dir)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        if entry.path().extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(draft) = serde_json::from_str::<EditorDraft>(&raw) else {
            continue;
        };
        if draft.workspace.eq_ignore_ascii_case(&want) && !draft.path.is_empty() {
            out.push(draft);
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct PromptItem {
    pub id: String,
    pub title: String,
    pub text: String,
}

/// A breakpoint remembered by the Debug panel (path relative to the workspace
/// or absolute, 1-based line, optional condition expression).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct DebugBp {
    pub path: String,
    pub line: u32,
    #[serde(default)]
    pub condition: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct UiSettings {
    pub theme: String,
    /// "", "zh", "en", "ja", "ko", "ru", "fr", "de" ("" = detect from the OS).
    pub lang: String,
    pub sidebar_open: bool,
    pub side_w: Option<f32>,
    pub recent_workspaces: Vec<String>,
    pub last_workspace: String,
    // Composer defaults ("New session defaults" in Settings)
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub policy_mode: String,
    pub plan_first: bool,
    pub verify_gate: bool,
    /// PTC (Programmatic Tool Calling) mode: the model sees only `run_code`
    /// plus a generated TypeScript SDK; its programs call the other tools.
    pub ptc: bool,
    /// Layout convention mode: "" (follow config → enforce) or `off` / `warn` / `enforce` / `fix`.
    pub layout_mode: String,
    pub context_window: String,
    /// Reasoning effort for the main model: "" (provider default), "off", "minimal", "low",
    /// "medium", "high", "xhigh", "max", "ultra", "ultrahigh", or a custom safe token.
    pub reasoning_effort: String,
    /// Per-tool-step timeout in seconds (default 300; 0 = no limit). Each tool
    /// call gets this long before it is interrupted and a timeout observation
    /// (with partial output where available) is returned so the model can
    /// decide whether to keep waiting, read more output, skip, or finish.
    pub step_timeout_secs: u32,
    /// Built-in tone played when a chat turn or background task finishes successfully
    /// ("none" disables it). One of `sound::SOUND_IDS`.
    pub sound_done: String,
    /// Built-in tone played when a turn or task is cancelled, fails or exits early.
    pub sound_exit: String,
    /// User-dragged composer height in pixels (None = default 134).
    pub composer_h: Option<f32>,
    /// Legacy persisted height of the removed bottom chat-history mini pane (ignored; the
    /// history now lives in the full-height `LeftView::Chats` view). Kept so old settings
    /// files still deserialize cleanly.
    pub sessions_h: Option<f32>,
    pub active_profile_id: Option<String>,
    pub prompts: Vec<PromptItem>,
    /// Selected left-sidebar view (`skills` / `plugins` / `files` / `source_control` /
    /// `items` / `memory` / `chats`), chosen from the activity rail. Old configs may still
    /// carry `changes`, which `LeftView::from_key` maps to Source Control.
    pub left_view: String,
    /// Persisted layout generation. < 3 triggers the round-31 migration (the right
    /// sidebar was removed; its old `right_open` / `right_w` keys are ignored by serde).
    pub layout_version: u32,
    /// How files open when clicked (chat file links, file tree, search, diagnostics):
    /// `"split"` (default) shows the file in a right-hand pane beside the chat; `"tabs"`
    /// opens it as a tab in the main column, replacing the chat like browser tabs.
    pub file_open_mode: String,
    /// Where the shared Team board view lives: `"activity_bar"` (default; its own icon on
    /// the activity rail and its own sidebar view) or `"agents_tab"` (a "Team" tab inside
    /// the Agents view). Unknown values normalize to `"activity_bar"`.
    pub team_view_placement: String,
    /// Left activity-rail icon order as view keys (default: empty = built-in order). The
    /// list is canonicalized on load: unknown / duplicate keys are dropped and missing
    /// views are appended in the built-in order, so it always names all nine views once.
    pub rail_order: Vec<String>,
    /// Left activity-rail view keys hidden from the rail (at least one view always stays
    /// visible). Empty by default.
    pub rail_hidden: Vec<String>,
    /// Titles of settings cards collapsed by the user (remembered on this device).
    pub collapsed_sections: Vec<String>,
    /// Legacy flag for the removed collapsible bottom chat-history mini pane (ignored).
    pub sessions_collapsed: bool,
    /// Where the chat panel is docked: `"main"` (default; main column), `"sidebar"` (bottom
    /// of the left sidebar) or `"float"` (movable/resizable floating panel).
    pub chat_dock: String,
    /// Floating chat panel rect `[x, y, w, h]` in screen points (`None` = centred default).
    pub chat_float: Option<[f32; 4]>,
    /// Share of the sidebar height given to the chat while docked in the sidebar (0.25..=0.75).
    pub chat_sidebar_ratio: f32,
    // Debug panel (DAP): last launch form, breakpoints and watch expressions.
    pub debug_program: String,
    pub debug_args: String,
    pub debug_adapter: String,
    pub debug_stop_on_entry: bool,
    pub debug_bps: Vec<DebugBp>,
    pub debug_watch: Vec<String>,
    /// Capture Claude Code / Codex model traffic through Tea's loopback proxy for
    /// Agent Trace (default on; old settings files without the key load as `true`).
    /// Toggled through `NativeApp::set_agent_trace_capture`.
    #[serde(default = "default_agent_trace_capture")]
    pub agent_trace_capture: bool,
}

fn default_agent_trace_capture() -> bool {
    true
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            theme: "light".into(),
            lang: String::new(),
            sidebar_open: true,
            side_w: None,
            recent_workspaces: Vec::new(),
            last_workspace: String::new(),
            provider: String::new(),
            model: String::new(),
            base_url: String::new(),
            policy_mode: "workspace-write".into(),
            plan_first: false,
            verify_gate: true,
            ptc: false,
            layout_mode: String::new(),
            context_window: String::new(),
            reasoning_effort: String::new(),
            step_timeout_secs: 300,
            sound_done: crate::sound::DEFAULT_DONE_SOUND.into(),
            sound_exit: crate::sound::DEFAULT_EXIT_SOUND.into(),
            composer_h: None,
            sessions_h: None,
            active_profile_id: None,
            prompts: Vec::new(),
            left_view: "skills".into(),
            layout_version: 3,
            file_open_mode: "split".into(),
            team_view_placement: TEAM_PLACEMENT_ACTIVITY_BAR.into(),
            rail_order: Vec::new(),
            rail_hidden: Vec::new(),
            collapsed_sections: Vec::new(),
            sessions_collapsed: false,
            chat_dock: CHAT_DOCK_MAIN.into(),
            chat_float: None,
            chat_sidebar_ratio: CHAT_SIDEBAR_RATIO_DEFAULT,
            debug_program: String::new(),
            debug_args: String::new(),
            debug_adapter: String::new(),
            debug_stop_on_entry: false,
            debug_bps: Vec::new(),
            debug_watch: Vec::new(),
            agent_trace_capture: true,
        }
    }
}

impl UiSettings {
    /// Load settings; a missing file on first run picks a usable default
    /// provider (see [`first_run_provider`]); a corrupt file yields defaults.
    /// When `ui_config.json` is missing but the legacy `native-ui.json` exists,
    /// the legacy file is read and copied to the new name (best effort; the
    /// legacy file is kept). If both exist, the new file wins.
    pub fn load(config_dir: &Path) -> UiSettings {
        let path = settings_path(config_dir);
        let legacy = legacy_settings_path(config_dir);
        let (raw, from_legacy) = match std::fs::read_to_string(&path) {
            Ok(raw) => (Some(raw), false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match std::fs::read_to_string(&legacy) {
                Ok(raw) => (Some(raw), true),
                Err(_) => (None, false),
            },
            Err(_) => (None, false),
        };
        let parsed = raw.as_deref().and_then(|r| serde_json::from_str::<UiSettings>(r).ok());
        if from_legacy && parsed.is_some() {
            let _ = tea_config::migrate_config_file(config_dir, UI_CONFIG_FILE, LEGACY_UI_CONFIG_FILE);
        }
        match parsed {
            Some(settings) => settings.sanitized(),
            // File present but unreadable/corrupt: plain defaults (existing behavior).
            None if raw.is_some() => UiSettings::default(),
            // No settings file at all (first run): pick a usable default provider.
            None => UiSettings { provider: first_run_provider(config_dir, |k| std::env::var(k).ok()), ..UiSettings::default() },
        }
    }

    fn sanitized(mut self) -> Self {
        if !matches!(self.policy_mode.as_str(), "read-only" | "workspace-write" | "full-access") {
            self.policy_mode = "workspace-write".into();
        }
        if self.theme.is_empty() {
            self.theme = "light".into();
        }
        self.file_open_mode = normalize_file_open_mode(&self.file_open_mode);
        self.team_view_placement = normalize_team_view_placement(&self.team_view_placement);
        self.chat_dock = normalize_chat_dock(&self.chat_dock);
        self.chat_float = normalize_chat_float(self.chat_float);
        self.chat_sidebar_ratio = normalize_chat_sidebar_ratio(self.chat_sidebar_ratio);
        // An empty `rail_order` means "built-in order" and stays empty; a customized order is
        // canonicalized so it always names all nine views exactly once.
        if !self.rail_order.is_empty() {
            self.rail_order = crate::app::normalize_rail_order(&self.rail_order).into_iter().map(|v| v.key().to_string()).collect();
        }
        self.rail_hidden = crate::app::normalize_rail_hidden(&self.rail_hidden).into_iter().map(|v| v.key().to_string()).collect();
        self.reasoning_effort = tea_config::normalize_reasoning_effort(&self.reasoning_effort).ok().flatten().unwrap_or_default();
        // The desktop app no longer ships the local mock provider: old configs that
        // still point at `mock` become "unconfigured" and show the configure hint.
        if self.provider == "mock" {
            self.provider.clear();
            if self.model == "mock" || self.model == "mock-agent" {
                self.model.clear();
            }
        }
        self.step_timeout_secs = self.step_timeout_secs.min(3600);
        self.sound_done = crate::sound::normalize_sound(&self.sound_done, crate::sound::DEFAULT_DONE_SOUND);
        self.sound_exit = crate::sound::normalize_sound(&self.sound_exit, crate::sound::DEFAULT_EXIT_SOUND);
        self.composer_h = self.composer_h.map(|h| h.clamp(90.0, 600.0));
        self.sessions_h = self.sessions_h.map(|h| h.clamp(60.0, 900.0));
        self.recent_workspaces.truncate(6);
        self
    }

    pub fn save(&self, config_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(config_dir).map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
        let path = settings_path(config_dir);
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        tea_config::write_private_atomic(&path, text.as_bytes()).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }
}

/// Default provider for a fresh install (no `ui_config.json` yet). Precedence:
///   1. the first saved provider profile that has an API key (`profile:<id>`);
///   2. the `provider` from the user's tea `tea_config.toml` (or legacy
///      `config.toml`), when the matching API-key environment variable is present;
///   3. `DEEPSEEK_API_KEY` / `TEA_API_KEY` in the environment → `deepseek`;
///   4. `ANTHROPIC_API_KEY` in the environment → `anthropic`;
///   5. otherwise the empty string ("no provider configured") — the welcome screen
///      then shows a configure-provider hint with a button to Models & API.
///
/// `env` is injected so the logic is testable without touching process env.
pub fn first_run_provider(config_dir: &Path, env: impl Fn(&str) -> Option<String>) -> String {
    let has_env = |keys: &[&str]| keys.iter().any(|k| env(k).map(|v| !v.trim().is_empty()).unwrap_or(false));
    // 1. Saved provider profile with a key.
    if let Some(p) = tea_host::providers::load_profiles(config_dir).into_iter().find(|p| !p.api_key.trim().is_empty()) {
        return format!("profile:{}", p.id);
    }
    // 2. `provider` in the user config, when its key is available.
    let (cfg, _) = tea_config::load_user_config(config_dir);
    if let Some(provider) = cfg.provider.as_deref() {
        let ready = match provider {
            "deepseek" => has_env(&["TEA_API_KEY", "DEEPSEEK_API_KEY"]),
            "anthropic" => has_env(&["TEA_API_KEY", "ANTHROPIC_API_KEY"]),
            "openai-compatible" => has_env(&["TEA_API_KEY", "OPENAI_API_KEY", "DEEPSEEK_API_KEY"]),
            _ => false,
        };
        if ready {
            return provider.to_string();
        }
    }
    // 3. Built-in providers keyed from the environment.
    if has_env(&["TEA_API_KEY", "DEEPSEEK_API_KEY"]) {
        return "deepseek".to_string();
    }
    if has_env(&["ANTHROPIC_API_KEY"]) {
        return "anthropic".to_string();
    }
    String::new()
}

/// Canonical file opening mode: `"split"` (right-hand pane beside the chat, the default)
/// or `"tabs"` (file tabs in the main column). Anything else falls back to `"split"`.
pub fn normalize_file_open_mode(raw: &str) -> String {
    if raw.trim().eq_ignore_ascii_case("tabs") {
        "tabs".into()
    } else {
        "split".into()
    }
}

/// Canonical Team view placement: `"activity_bar"` (default; own rail icon + view) or
/// `"agents_tab"` (a Team tab inside the Agents view). Anything else falls back to
/// `"activity_bar"`.
pub fn normalize_team_view_placement(raw: &str) -> String {
    if raw.trim().eq_ignore_ascii_case(TEAM_PLACEMENT_AGENTS_TAB) {
        TEAM_PLACEMENT_AGENTS_TAB.into()
    } else {
        TEAM_PLACEMENT_ACTIVITY_BAR.into()
    }
}

/// Canonical chat dock placement (`"main"`, `"sidebar"` or `"float"`). Anything else falls
/// back to `"main"`.
pub fn normalize_chat_dock(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        CHAT_DOCK_SIDEBAR => CHAT_DOCK_SIDEBAR.into(),
        CHAT_DOCK_FLOAT => CHAT_DOCK_FLOAT.into(),
        _ => CHAT_DOCK_MAIN.into(),
    }
}

/// Clamp the sidebar/chat split share into `0.25..=0.75`; non-finite values fall back to the
/// default 50/50 share.
pub fn normalize_chat_sidebar_ratio(ratio: f32) -> f32 {
    if ratio.is_finite() {
        ratio.clamp(CHAT_SIDEBAR_RATIO_MIN, CHAT_SIDEBAR_RATIO_MAX)
    } else {
        CHAT_SIDEBAR_RATIO_DEFAULT
    }
}

/// Sanitize a persisted floating chat rect `[x, y, w, h]`: every value must be finite and
/// the size positive; anything else falls back to `None` (the centred default rect).
pub fn normalize_chat_float(raw: Option<[f32; 4]>) -> Option<[f32; 4]> {
    raw.filter(|f| f.iter().all(|v| v.is_finite()) && f[2] > 0.0 && f[3] > 0.0)
}

/// Choosing a provider resets the model so the provider's own default applies.
pub fn set_provider(settings: &mut UiSettings, provider: &str) {
    settings.provider = provider.to_string();
    settings.model.clear();
    if let Some(profile_id) = provider.strip_prefix("profile:") {
        settings.active_profile_id = Some(profile_id.to_string());
    } else {
        settings.active_profile_id = None;
        if provider != "openai-compatible" && provider != "anthropic" {
            settings.base_url.clear();
        }
    }
}

/// Parse a user-typed context window size: a plain token count (`4096`) or a
/// number with a `k`/`m`/`g` suffix (case-insensitive: ×1_000, ×1_000_000,
/// ×1_000_000_000). Decimals are accepted with a suffix (`1.5m` → 1_500_000)
/// and rounded to the nearest whole token. Returns `None` for empty, zero,
/// negative, malformed, or overflowing input.
pub fn parse_context_window(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let (num, mult) = match s.as_bytes().last()? {
        b'k' | b'K' => (&s[..s.len() - 1], 1_000u128),
        b'm' | b'M' => (&s[..s.len() - 1], 1_000_000u128),
        b'g' | b'G' => (&s[..s.len() - 1], 1_000_000_000u128),
        _ => (s, 1u128),
    };
    let has_dot = num.contains('.');
    let (int_part, frac_part) = num.split_once('.').unwrap_or((num, ""));
    let all_digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(int_part) {
        return None;
    }
    // Plain (suffix-less) input must be an integer; decimals require a suffix.
    if has_dot && (mult == 1 || !all_digits(frac_part)) {
        return None;
    }
    let mut total = int_part.parse::<u128>().ok()?.checked_mul(mult)?;
    if has_dot {
        let scale = 10u128.pow(frac_part.len().min(18) as u32);
        let frac = frac_part.bytes().take(18).fold(0u128, |acc, b| acc * 10 + u128::from(b - b'0'));
        total = total.checked_add((frac * mult + scale / 2) / scale)?;
    }
    u64::try_from(total).ok().filter(|n| *n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tea_native_settings_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn old_layout_keys_are_ignored_and_layout_version_defaults_to_3() {
        assert_eq!(UiSettings::default().layout_version, 3);
        let d = tmp("old_layout");
        std::fs::create_dir_all(&d).unwrap();
        // Round-30 settings: right sidebar keys + layout_version 2 + old "changes" view.
        let raw = r#"{"theme":"green","sidebar_open":true,"right_open":true,"side_w":240.0,"right_w":300.0,"left_view":"changes","layout_version":2}"#;
        std::fs::write(settings_path(&d), raw).unwrap();
        let s = UiSettings::load(&d);
        assert_eq!(s.theme, "green");
        assert_eq!(s.side_w, Some(240.0));
        assert_eq!(s.left_view, "changes");
        assert_eq!(s.layout_version, 2, "stored value is kept until the app migrates it");
        // Saving drops the removed keys entirely.
        s.save(&d).unwrap();
        let saved = std::fs::read_to_string(settings_path(&d)).unwrap();
        assert!(!saved.contains("right_open") && !saved.contains("right_w"), "removed keys are no longer persisted");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn round_trips_and_tolerates_corruption() {
        let d = tmp("rt");
        let mut s = UiSettings::default();
        assert_eq!(s.provider, "", "the struct default is unconfigured; first-run selection happens in load()");
        s.theme = "green".into();
        s.side_w = Some(240.0);
        s.recent_workspaces = vec!["C:/a".into()];
        s.save(&d).unwrap();
        assert_eq!(UiSettings::load(&d), s);
        std::fs::write(settings_path(&d), "{broken").unwrap();
        assert_eq!(UiSettings::load(&d), UiSettings::default());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn agent_trace_capture_defaults_to_true_and_round_trips_false() {
        assert!(UiSettings::default().agent_trace_capture, "capture is on by default");
        let d = tmp("agent_trace_capture");
        std::fs::create_dir_all(&d).unwrap();
        // Old settings files without the key load as enabled.
        std::fs::write(settings_path(&d), r#"{"theme":"light"}"#).unwrap();
        let s = UiSettings::load(&d);
        assert!(s.agent_trace_capture);
        // The user can disable it; the choice round-trips through ui_config.json.
        let mut s = s;
        s.agent_trace_capture = false;
        s.save(&d).unwrap();
        assert!(std::fs::read_to_string(settings_path(&d)).unwrap().contains("\"agent_trace_capture\": false"));
        assert!(!UiSettings::load(&d).agent_trace_capture);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn first_run_provider_follows_profiles_config_and_env() {
        let d = tmp("first_run");
        let no_env = |_: &str| None::<String>;
        // Fresh config dir, no keys anywhere → unconfigured (UI shows the configure hint).
        assert_eq!(first_run_provider(&d, no_env), "");
        // DeepSeek / generic key in the environment → deepseek.
        assert_eq!(first_run_provider(&d, |k| (k == "DEEPSEEK_API_KEY").then(|| "sk-test".to_string())), "deepseek");
        assert_eq!(first_run_provider(&d, |k| (k == "TEA_API_KEY").then(|| "sk-test".to_string())), "deepseek");
        // Blank env values are ignored.
        assert_eq!(first_run_provider(&d, |k| (k == "DEEPSEEK_API_KEY").then(|| "  ".to_string())), "");
        // Anthropic-only key → anthropic.
        assert_eq!(first_run_provider(&d, |k| (k == "ANTHROPIC_API_KEY").then(|| "sk-ant".to_string())), "anthropic");
        // User config (tea_config.toml) provider is followed only when its key env is present.
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(tea_config::user_config_path(&d), "provider = \"anthropic\"\n").unwrap();
        assert_eq!(first_run_provider(&d, no_env), "", "no key for config provider → unconfigured");
        assert_eq!(first_run_provider(&d, |k| (k == "ANTHROPIC_API_KEY").then(|| "sk-ant".to_string())), "anthropic");
        assert_eq!(
            first_run_provider(&d, |k| (k == "DEEPSEEK_API_KEY").then(|| "sk-test".to_string())),
            "deepseek",
            "a configured provider without its key falls through to the env-keyed default"
        );
        // A saved provider profile with a key wins over env defaults.
        let profile = tea_host::providers::ProviderProfile {
            id: "prv_x".into(),
            name: "Relay".into(),
            kind: "openai".into(),
            base_url: "https://relay.example/v1".into(),
            api_key: "sk-relay".into(),
            ..Default::default()
        };
        tea_host::providers::save_profiles(&d, &[profile]).unwrap();
        assert_eq!(first_run_provider(&d, |k| (k == "DEEPSEEK_API_KEY").then(|| "sk-test".to_string())), "profile:prv_x");
        // Fresh load() with an existing settings file keeps a saved real provider, while
        // a legacy `mock` provider is migrated to "unconfigured".
        let s = UiSettings { provider: "mock".into(), model: "mock-agent".into(), ..UiSettings::default() };
        s.save(&d).unwrap();
        let loaded = UiSettings::load(&d);
        assert_eq!(loaded.provider, "", "legacy mock provider is cleared");
        assert_eq!(loaded.model, "", "legacy mock model is cleared");
        let s = UiSettings { provider: "deepseek".into(), ..UiSettings::default() };
        s.save(&d).unwrap();
        assert_eq!(UiSettings::load(&d).provider, "deepseek");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn provider_switch_resets_model_and_profile() {
        let mut s = UiSettings { provider: "profile:prv_1".into(), active_profile_id: Some("prv_1".into()), model: "m1".into(), ..UiSettings::default() };
        set_provider(&mut s, "deepseek");
        assert_eq!(s.provider, "deepseek");
        assert_eq!(s.model, "");
        assert_eq!(s.active_profile_id, None);
        set_provider(&mut s, "profile:prv_2");
        assert_eq!(s.active_profile_id.as_deref(), Some("prv_2"));
    }

    #[test]
    fn round32_defaults_and_sanitization() {
        let d = UiSettings::default();
        assert_eq!(d.reasoning_effort, "");
        assert_eq!(d.step_timeout_secs, 300, "per-step timeout defaults to 300 s");
        assert_eq!(d.composer_h, None);
        assert_eq!(d.sessions_h, None);
        let dir = tmp("r32");
        std::fs::create_dir_all(&dir).unwrap();
        // Legacy step-budget and old total-turn time-limit keys are ignored;
        // the per-step timeout clamps to 1 h.
        std::fs::write(
            settings_path(&dir),
            r#"{"reasoning_effort":"HIGH","max_steps":0,"auto_continue":false,"turn_timeout_min":99999,"step_timeout_secs":99999,"composer_h":10.0,"sessions_h":5000.0}"#,
        )
        .unwrap();
        let s = UiSettings::load(&dir);
        assert_eq!(s.reasoning_effort, "high");
        assert_eq!(s.step_timeout_secs, 3600, "step timeout clamps to 1 h");
        assert_eq!(s.composer_h, Some(90.0));
        assert_eq!(s.sessions_h, Some(900.0));
        // An old config with only `turn_timeout_min` gets the default step
        // timeout and the removed key is dropped on save.
        std::fs::write(settings_path(&dir), r#"{"reasoning_effort":"ultra","turn_timeout_min":5}"#).unwrap();
        let s = UiSettings::load(&dir);
        assert_eq!(s.reasoning_effort, "ultra", "non-basic provider tiers are preserved");
        assert_eq!(s.step_timeout_secs, 300, "old turn_timeout_min is ignored; step timeout uses its default");
        s.save(&dir).unwrap();
        let saved = std::fs::read_to_string(settings_path(&dir)).unwrap();
        assert!(!saved.contains("turn_timeout_min"), "removed turn_timeout_min key is not persisted: {saved}");
        assert!(saved.contains("\"step_timeout_secs\": 300"), "{saved}");
        // 0 means no per-step limit and is preserved.
        std::fs::write(settings_path(&dir), r#"{"step_timeout_secs":0}"#).unwrap();
        assert_eq!(UiSettings::load(&dir).step_timeout_secs, 0, "0 keeps meaning no limit");
        // Values within range round-trip unchanged.
        std::fs::write(settings_path(&dir), r#"{"step_timeout_secs":45}"#).unwrap();
        assert_eq!(UiSettings::load(&dir).step_timeout_secs, 45);
        for (raw, want) in [
            ("xhigh", "xhigh"),
            ("max", "max"),
            ("ultrahigh", "ultrahigh"),
            ("Minimal", "minimal"),
            ("none", "off"),
            ("default", ""),
            ("bad level", ""),
            ("high\n--flag", ""),
        ] {
            std::fs::write(settings_path(&dir), format!(r#"{{"reasoning_effort":"{}"}}"#, raw.replace('\n', "\\n"))).unwrap();
            let s = UiSettings::load(&dir);
            assert_eq!(s.reasoning_effort, want, "raw value {raw:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_open_mode_defaults_to_split_sanitizes_and_round_trips() {
        assert_eq!(UiSettings::default().file_open_mode, "split", "existing installs default to the split pane");
        let d = tmp("file_mode");
        std::fs::create_dir_all(&d).unwrap();
        // A settings file from before the feature (no `file_open_mode` key) defaults to split.
        std::fs::write(settings_path(&d), r#"{"theme":"light"}"#).unwrap();
        assert_eq!(UiSettings::load(&d).file_open_mode, "split");
        // Unknown values sanitize to split; tabs is accepted case-insensitively and persisted.
        std::fs::write(settings_path(&d), r#"{"file_open_mode":"sideways"}"#).unwrap();
        assert_eq!(UiSettings::load(&d).file_open_mode, "split");
        std::fs::write(settings_path(&d), r#"{"file_open_mode":" TABS "}"#).unwrap();
        let s = UiSettings::load(&d);
        assert_eq!(s.file_open_mode, "tabs");
        s.save(&d).unwrap();
        assert_eq!(UiSettings::load(&d).file_open_mode, "tabs", "tabs survives a save/load round trip");
        std::fs::write(settings_path(&d), r#"{"file_open_mode":"split"}"#).unwrap();
        assert_eq!(UiSettings::load(&d).file_open_mode, "split");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn team_view_placement_defaults_sanitizes_and_round_trips() {
        assert_eq!(UiSettings::default().team_view_placement, "activity_bar", "existing installs keep the activity-bar placement");
        let d = tmp("team_placement");
        std::fs::create_dir_all(&d).unwrap();
        // A settings file from before the feature (no `team_view_placement` key) defaults to activity_bar.
        std::fs::write(settings_path(&d), r#"{"theme":"light"}"#).unwrap();
        assert_eq!(UiSettings::load(&d).team_view_placement, "activity_bar");
        // Unknown values normalize to activity_bar.
        for raw in ["sidebar", "agents-tab", "", "  "] {
            std::fs::write(settings_path(&d), format!(r#"{{"team_view_placement":"{raw}"}}"#)).unwrap();
            assert_eq!(UiSettings::load(&d).team_view_placement, "activity_bar", "raw value {raw:?}");
        }
        // agents_tab is accepted case-insensitively, trimmed and persisted through a round trip.
        std::fs::write(settings_path(&d), r#"{"team_view_placement":" AGENTS_TAB "}"#).unwrap();
        let s = UiSettings::load(&d);
        assert_eq!(s.team_view_placement, "agents_tab");
        s.save(&d).unwrap();
        assert_eq!(UiSettings::load(&d).team_view_placement, "agents_tab", "agents_tab survives a save/load round trip");
        // activity_bar is preserved as an explicit value too.
        std::fs::write(settings_path(&d), r#"{"team_view_placement":"activity_bar"}"#).unwrap();
        assert_eq!(UiSettings::load(&d).team_view_placement, "activity_bar");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn context_window_accepts_suffixes_decimals_and_plain_integers() {
        for (raw, want) in [
            ("1m", Some(1_000_000)),
            ("1M", Some(1_000_000)),
            ("128k", Some(128_000)),
            ("128K", Some(128_000)),
            ("1.5m", Some(1_500_000)),
            ("1.5k", Some(1_500)),
            (" 2M ", Some(2_000_000)),
            ("4096", Some(4096)),
            ("2g", Some(2_000_000_000)),
            ("18446744073709551615", Some(u64::MAX)),
        ] {
            assert_eq!(parse_context_window(raw), want, "raw value {raw:?}");
        }
    }

    #[test]
    fn context_window_rejects_invalid_zero_and_overflowing_input() {
        for raw in [
            "",
            "   ",
            "abc",
            "0",
            "-5",
            "+5",
            "1mb",
            "m",
            "1 000",
            "1.",
            ".5m",
            "1.2.3m",
            "1.5",
            "18446744073709551616",
            "99999999999999999999999999",
            "99999999999999g",
        ] {
            assert_eq!(parse_context_window(raw), None, "raw value {raw:?}");
        }
    }

    #[test]
    fn legacy_native_ui_json_is_read_migrated_and_new_file_wins() {
        let d = tmp("ui_migration");
        std::fs::create_dir_all(&d).unwrap();
        let legacy = d.join(LEGACY_UI_CONFIG_FILE);
        let legacy_body = r#"{"theme":"green","provider":"deepseek","model":"deepseek-chat","sidebar_open":false}"#;
        std::fs::write(&legacy, legacy_body).unwrap();

        // Legacy-only: settings load from native-ui.json and are copied to ui_config.json.
        let s = UiSettings::load(&d);
        assert_eq!(s.theme, "green");
        assert_eq!(s.provider, "deepseek");
        assert_eq!(s.model, "deepseek-chat");
        assert!(!s.sidebar_open);
        let new_path = settings_path(&d);
        assert_eq!(new_path.file_name().and_then(|f| f.to_str()), Some("ui_config.json"));
        assert!(new_path.is_file(), "legacy native-ui.json migrated to ui_config.json");
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), legacy_body, "legacy file kept untouched");
        assert_eq!(std::fs::read_to_string(&new_path).unwrap(), legacy_body);

        // Saving writes only the new file; the legacy file is not touched.
        let mut s2 = s.clone();
        s2.theme = "light".into();
        s2.save(&d).unwrap();
        assert!(std::fs::read_to_string(&new_path).unwrap().contains("\"theme\": \"light\""));
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), legacy_body);
        assert_eq!(UiSettings::load(&d).theme, "light");

        // Both exist: the new file wins.
        std::fs::write(&legacy, r#"{"theme":"purple"}"#).unwrap();
        assert_eq!(UiSettings::load(&d).theme, "light", "ui_config.json wins over legacy native-ui.json");
        std::fs::write(&new_path, r#"{"theme":"blue"}"#).unwrap();
        assert_eq!(UiSettings::load(&d).theme, "blue");

        // Corrupt legacy with no new file yields defaults (and is not copied).
        let d2 = tmp("ui_corrupt_legacy");
        std::fs::create_dir_all(&d2).unwrap();
        std::fs::write(d2.join(LEGACY_UI_CONFIG_FILE), "{broken").unwrap();
        let s = UiSettings::load(&d2);
        assert_eq!(s, UiSettings::default(), "corrupt legacy settings yield defaults");
        assert!(!settings_path(&d2).exists(), "corrupt legacy settings are not copied to ui_config.json");
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&d2);
    }

    #[test]
    fn chat_dock_defaults_sanitize_and_round_trip() {
        let d = UiSettings::default();
        assert_eq!(d.chat_dock, "main", "existing installs keep the chat in the main column");
        assert_eq!(d.chat_float, None, "the floating chat starts centred");
        assert_eq!(d.chat_sidebar_ratio, 0.5, "the sidebar/chat split starts 50/50");
        let dir = tmp("chat_dock");
        std::fs::create_dir_all(&dir).unwrap();
        // Settings from before the draggable chat dock load with the defaults.
        std::fs::write(settings_path(&dir), r#"{"theme":"light"}"#).unwrap();
        let s = UiSettings::load(&dir);
        assert_eq!((s.chat_dock.as_str(), s.chat_float, s.chat_sidebar_ratio), ("main", None, 0.5));
        // Unknown dock values fall back to main, the ratio clamps into 0.25..=0.75 and a
        // nonsensical float rect drops to the centred default.
        std::fs::write(settings_path(&dir), r#"{"chat_dock":"ceiling","chat_sidebar_ratio":0.9,"chat_float":[1.0,2.0,0.0,5.0]}"#).unwrap();
        let s = UiSettings::load(&dir);
        assert_eq!(s.chat_dock, "main");
        assert_eq!(s.chat_sidebar_ratio, 0.75);
        assert_eq!(s.chat_float, None);
        std::fs::write(settings_path(&dir), r#"{"chat_dock":" SIDEBAR ","chat_sidebar_ratio":0.0}"#).unwrap();
        let s = UiSettings::load(&dir);
        assert_eq!(s.chat_dock, "sidebar");
        assert_eq!(s.chat_sidebar_ratio, 0.25);
        // float is accepted case-insensitively and its rect + ratio round-trip through save.
        std::fs::write(settings_path(&dir), r#"{"chat_dock":" FLOAT ","chat_sidebar_ratio":0.6,"chat_float":[10.0,20.0,560.0,620.0]}"#).unwrap();
        let s = UiSettings::load(&dir);
        assert_eq!(s.chat_dock, "float");
        assert_eq!(s.chat_sidebar_ratio, 0.6);
        assert_eq!(s.chat_float, Some([10.0, 20.0, 560.0, 620.0]));
        s.save(&dir).unwrap();
        assert_eq!(UiSettings::load(&dir), s, "chat dock settings survive a ui_config.json round trip");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
