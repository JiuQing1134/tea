//! Persisted UI settings for the native desktop app (`<config dir>/native-ui.json`).
//! Replaces the browser `localStorage` keys the web UI used (theme, language, panel
//! chrome, composer defaults, recent workspaces, saved prompts).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub fn config_dir() -> PathBuf {
    tessera_config::default_config_dir()
}

pub fn settings_path(config_dir: &Path) -> PathBuf {
    config_dir.join("native-ui.json")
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
    tessera_config::write_private_atomic(&draft_path(config_dir, workspace, rel_path), &body).map_err(|e| format!("save editor draft: {e}"))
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
    pub context_window: String,
    /// Reasoning effort for the main model: "" (provider default) | "off" | "low" | "medium" | "high".
    pub reasoning_effort: String,
    /// Step budget per turn for RPC sessions (passed as `--max-steps`).
    pub max_steps: u32,
    /// Automatically continue a chat turn that ended at the step limit (bounded).
    pub auto_continue: bool,
    /// User-dragged composer height in pixels (None = default 134).
    pub composer_h: Option<f32>,
    /// User-dragged chat-history pane height in the sidebar (None = default 30% clamp 96–170).
    pub sessions_h: Option<f32>,
    pub active_profile_id: Option<String>,
    pub prompts: Vec<PromptItem>,
    /// Selected left-sidebar view (`skills` / `plugins` / `files` / `source_control` /
    /// `items` / `memory`), chosen from the activity rail. Old configs may still carry
    /// `changes`, which `LeftView::from_key` maps to Source Control.
    pub left_view: String,
    /// Persisted layout generation. < 3 triggers the round-31 migration (the right
    /// sidebar was removed; its old `right_open` / `right_w` keys are ignored by serde).
    pub layout_version: u32,
    /// Titles of settings cards collapsed by the user (remembered on this device).
    pub collapsed_sections: Vec<String>,
    /// Whether the sessions list in the left sidebar is collapsed to its header.
    pub sessions_collapsed: bool,
    // Debug panel (DAP): last launch form, breakpoints and watch expressions.
    pub debug_program: String,
    pub debug_args: String,
    pub debug_adapter: String,
    pub debug_stop_on_entry: bool,
    pub debug_bps: Vec<DebugBp>,
    pub debug_watch: Vec<String>,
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
            provider: "mock".into(),
            model: String::new(),
            base_url: String::new(),
            policy_mode: "workspace-write".into(),
            plan_first: true,
            verify_gate: true,
            context_window: String::new(),
            reasoning_effort: String::new(),
            max_steps: 128,
            auto_continue: true,
            composer_h: None,
            sessions_h: None,
            active_profile_id: None,
            prompts: Vec::new(),
            left_view: "skills".into(),
            layout_version: 3,
            collapsed_sections: Vec::new(),
            sessions_collapsed: false,
            debug_program: String::new(),
            debug_args: String::new(),
            debug_adapter: String::new(),
            debug_stop_on_entry: false,
            debug_bps: Vec::new(),
            debug_watch: Vec::new(),
        }
    }
}

impl UiSettings {
    /// Load settings; a missing file on first run picks a usable default
    /// provider (see [`first_run_provider`]); a corrupt file yields defaults.
    pub fn load(config_dir: &Path) -> UiSettings {
        match std::fs::read_to_string(settings_path(config_dir)) {
            Ok(raw) => serde_json::from_str::<UiSettings>(&raw).map(UiSettings::sanitized).unwrap_or_default(),
            Err(_) => UiSettings { provider: first_run_provider(config_dir, |k| std::env::var(k).ok()), ..UiSettings::default() },
        }
    }

    fn sanitized(mut self) -> Self {
        if !matches!(self.policy_mode.as_str(), "read-only" | "workspace-write" | "full-access") {
            self.policy_mode = "workspace-write".into();
        }
        if self.theme.is_empty() {
            self.theme = "light".into();
        }
        let effort = self.reasoning_effort.trim().to_ascii_lowercase();
        self.reasoning_effort = match effort.as_str() {
            "off" | "low" | "medium" | "high" => effort,
            _ => String::new(),
        };
        if self.max_steps == 0 {
            self.max_steps = 128;
        }
        self.max_steps = self.max_steps.clamp(1, 2000);
        self.composer_h = self.composer_h.map(|h| h.clamp(90.0, 600.0));
        self.sessions_h = self.sessions_h.map(|h| h.clamp(60.0, 900.0));
        self.recent_workspaces.truncate(6);
        self
    }

    pub fn save(&self, config_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(config_dir).map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
        let path = settings_path(config_dir);
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        tessera_config::write_private_atomic(&path, text.as_bytes()).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }
}

/// Default provider for a fresh install (no `native-ui.json` yet), instead of
/// always starting on `mock`. Precedence:
///   1. the first saved provider profile that has an API key (`profile:<id>`);
///   2. the `provider` from the user's tessera `config.toml`, when the matching
///      API-key environment variable is present;
///   3. `DEEPSEEK_API_KEY` / `TESSERA_API_KEY` in the environment → `deepseek`;
///   4. `ANTHROPIC_API_KEY` in the environment → `anthropic`;
///   5. otherwise `mock` (the welcome screen then shows a "Mock replies —
///      configure a provider in Settings → Models & API" hint with a button).
///
/// `env` is injected so the logic is testable without touching process env.
pub fn first_run_provider(config_dir: &Path, env: impl Fn(&str) -> Option<String>) -> String {
    let has_env = |keys: &[&str]| keys.iter().any(|k| env(k).map(|v| !v.trim().is_empty()).unwrap_or(false));
    // 1. Saved provider profile with a key.
    if let Some(p) = tessera_host::providers::load_profiles(config_dir).into_iter().find(|p| !p.api_key.trim().is_empty()) {
        return format!("profile:{}", p.id);
    }
    // 2. `provider` in the user config, when its key is available.
    let (cfg, _) = tessera_config::load_user_config(config_dir);
    if let Some(provider) = cfg.provider.as_deref() {
        let ready = match provider {
            "deepseek" | "mock" => has_env(&["TESSERA_API_KEY", "DEEPSEEK_API_KEY"]) || provider == "mock",
            "anthropic" => has_env(&["TESSERA_API_KEY", "ANTHROPIC_API_KEY"]),
            "openai-compatible" => has_env(&["TESSERA_API_KEY", "OPENAI_API_KEY", "DEEPSEEK_API_KEY"]),
            _ => false,
        };
        if ready {
            return provider.to_string();
        }
    }
    // 3. Built-in providers keyed from the environment.
    if has_env(&["TESSERA_API_KEY", "DEEPSEEK_API_KEY"]) {
        return "deepseek".to_string();
    }
    if has_env(&["ANTHROPIC_API_KEY"]) {
        return "anthropic".to_string();
    }
    "mock".to_string()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tessera_native_settings_{tag}_{}", std::process::id()));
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
        assert_eq!(s.provider, "mock", "the struct default stays mock; first-run selection happens in load()");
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
    fn first_run_provider_follows_profiles_config_and_env() {
        let d = tmp("first_run");
        let no_env = |_: &str| None::<String>;
        // Fresh config dir, no keys anywhere → mock (UI shows the configure hint).
        assert_eq!(first_run_provider(&d, no_env), "mock");
        // DeepSeek / generic key in the environment → deepseek.
        assert_eq!(first_run_provider(&d, |k| (k == "DEEPSEEK_API_KEY").then(|| "sk-test".to_string())), "deepseek");
        assert_eq!(first_run_provider(&d, |k| (k == "TESSERA_API_KEY").then(|| "sk-test".to_string())), "deepseek");
        // Blank env values are ignored.
        assert_eq!(first_run_provider(&d, |k| (k == "DEEPSEEK_API_KEY").then(|| "  ".to_string())), "mock");
        // Anthropic-only key → anthropic.
        assert_eq!(first_run_provider(&d, |k| (k == "ANTHROPIC_API_KEY").then(|| "sk-ant".to_string())), "anthropic");
        // config.toml provider is followed only when its key env is present.
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(tessera_config::user_config_path(&d), "provider = \"anthropic\"\n").unwrap();
        assert_eq!(first_run_provider(&d, no_env), "mock", "no key for config provider → mock");
        assert_eq!(first_run_provider(&d, |k| (k == "ANTHROPIC_API_KEY").then(|| "sk-ant".to_string())), "anthropic");
        assert_eq!(
            first_run_provider(&d, |k| (k == "DEEPSEEK_API_KEY").then(|| "sk-test".to_string())),
            "deepseek",
            "a configured provider without its key falls through to the env-keyed default"
        );
        // A saved provider profile with a key wins over env defaults.
        let profile = tessera_host::providers::ProviderProfile {
            id: "prv_x".into(),
            name: "Relay".into(),
            kind: "openai".into(),
            base_url: "https://relay.example/v1".into(),
            api_key: "sk-relay".into(),
            ..Default::default()
        };
        tessera_host::providers::save_profiles(&d, &[profile]).unwrap();
        assert_eq!(first_run_provider(&d, |k| (k == "DEEPSEEK_API_KEY").then(|| "sk-test".to_string())), "profile:prv_x");
        // Fresh load() with an existing settings file keeps the saved provider.
        let s = UiSettings { provider: "mock".into(), ..UiSettings::default() };
        s.save(&d).unwrap();
        assert_eq!(UiSettings::load(&d).provider, "mock");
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
        assert_eq!(d.max_steps, 128);
        assert!(d.auto_continue);
        assert_eq!(d.composer_h, None);
        assert_eq!(d.sessions_h, None);
        let dir = tmp("r32");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(settings_path(&dir), r#"{"reasoning_effort":"HIGH","max_steps":0,"composer_h":10.0,"sessions_h":5000.0}"#).unwrap();
        let s = UiSettings::load(&dir);
        assert_eq!(s.reasoning_effort, "high");
        assert_eq!(s.max_steps, 128, "zero falls back to the default budget");
        assert_eq!(s.composer_h, Some(90.0));
        assert_eq!(s.sessions_h, Some(900.0));
        std::fs::write(settings_path(&dir), r#"{"reasoning_effort":"ultra","max_steps":99999}"#).unwrap();
        let s = UiSettings::load(&dir);
        assert_eq!(s.reasoning_effort, "", "unknown levels fall back to provider default");
        assert_eq!(s.max_steps, 2000);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
