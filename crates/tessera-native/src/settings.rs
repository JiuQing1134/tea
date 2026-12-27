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

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct PromptItem {
    pub id: String,
    pub title: String,
    pub text: String,
}

impl Default for PromptItem {
    fn default() -> Self {
        Self { id: String::new(), title: String::new(), text: String::new() }
    }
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
    pub right_open: bool,
    pub side_w: Option<f32>,
    pub right_w: Option<f32>,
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
    pub active_profile_id: Option<String>,
    pub prompts: Vec<PromptItem>,
    /// Selected left-sidebar view (`skills` / `plugins` / `files` / `changes`), chosen from the activity rail.
    pub left_view: String,
    /// Persisted layout generation; < 2 triggers the round-26 migration (right sidebar
    /// = Debug, open by default).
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
            right_open: true,
            side_w: None,
            right_w: Some(300.0),
            recent_workspaces: Vec::new(),
            last_workspace: String::new(),
            provider: "mock".into(),
            model: String::new(),
            base_url: String::new(),
            policy_mode: "workspace-write".into(),
            plan_first: true,
            verify_gate: true,
            context_window: String::new(),
            active_profile_id: None,
            prompts: Vec::new(),
            left_view: "skills".into(),
            layout_version: 2,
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
            Ok(raw) => serde_json::from_str::<UiSettings>(&raw)
                .map(UiSettings::sanitized)
                .unwrap_or_default(),
            Err(_) => {
                let mut settings = UiSettings::default();
                settings.provider = first_run_provider(config_dir, |k| std::env::var(k).ok());
                settings
            }
        }
    }

    fn sanitized(mut self) -> Self {
        if !matches!(self.policy_mode.as_str(), "read-only" | "workspace-write" | "full-access") {
            self.policy_mode = "workspace-write".into();
        }
        if self.theme.is_empty() {
            self.theme = "light".into();
        }
        self.recent_workspaces.truncate(6);
        self
    }

    pub fn save(&self, config_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(config_dir).map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
        let path = settings_path(config_dir);
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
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
    let has_env = |keys: &[&str]| {
        keys.iter()
            .any(|k| env(k).map(|v| !v.trim().is_empty()).unwrap_or(false))
    };
    // 1. Saved provider profile with a key.
    if let Some(p) = tessera_host::providers::load_profiles(config_dir)
        .into_iter()
        .find(|p| !p.api_key.trim().is_empty())
    {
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
    if provider.starts_with("profile:") {
        settings.active_profile_id = Some(provider["profile:".len()..].to_string());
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
        assert_eq!(
            first_run_provider(&d, |k| (k == "DEEPSEEK_API_KEY").then(|| "sk-test".to_string())),
            "deepseek"
        );
        assert_eq!(
            first_run_provider(&d, |k| (k == "TESSERA_API_KEY").then(|| "sk-test".to_string())),
            "deepseek"
        );
        // Blank env values are ignored.
        assert_eq!(
            first_run_provider(&d, |k| (k == "DEEPSEEK_API_KEY").then(|| "  ".to_string())),
            "mock"
        );
        // Anthropic-only key → anthropic.
        assert_eq!(
            first_run_provider(&d, |k| (k == "ANTHROPIC_API_KEY").then(|| "sk-ant".to_string())),
            "anthropic"
        );
        // config.toml provider is followed only when its key env is present.
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(tessera_config::user_config_path(&d), "provider = \"anthropic\"\n").unwrap();
        assert_eq!(first_run_provider(&d, no_env), "mock", "no key for config provider → mock");
        assert_eq!(
            first_run_provider(&d, |k| (k == "ANTHROPIC_API_KEY").then(|| "sk-ant".to_string())),
            "anthropic"
        );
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
        assert_eq!(
            first_run_provider(&d, |k| (k == "DEEPSEEK_API_KEY").then(|| "sk-test".to_string())),
            "profile:prv_x"
        );
        // Fresh load() with an existing settings file keeps the saved provider.
        let mut s = UiSettings::default();
        s.provider = "mock".into();
        s.save(&d).unwrap();
        assert_eq!(UiSettings::load(&d).provider, "mock");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn provider_switch_resets_model_and_profile() {
        let mut s = UiSettings::default();
        s.provider = "profile:prv_1".into();
        s.active_profile_id = Some("prv_1".into());
        s.model = "m1".into();
        set_provider(&mut s, "deepseek");
        assert_eq!(s.provider, "deepseek");
        assert_eq!(s.model, "");
        assert_eq!(s.active_profile_id, None);
        set_provider(&mut s, "profile:prv_2");
        assert_eq!(s.active_profile_id.as_deref(), Some("prv_2"));
    }
}
