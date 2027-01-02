//! Detection of the user's installed and logged-in agent CLIs.
//!
//! Tea can reuse a user's existing Claude Code / Codex CLI login instead of asking for
//! a separate API key. This module is read-only and secret-free by construction: it
//! reports only whether a binary is installed, the `--version` line, and a coarse auth
//! kind. Credential material is never copied, logged, serialized or returned.
//!
//! Auth probes (presence / non-emptiness only):
//! - Claude Code: `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN` in the environment, a
//!   non-null `oauthAccount` key in `~/.claude.json`, `<config dir>/.credentials.json`
//!   existing (never opened), or a non-empty `env.ANTHROPIC_AUTH_TOKEN` /
//!   `env.ANTHROPIC_API_KEY` in `<config dir>/settings.json`.
//! - Codex: a non-empty `tokens` object, `OPENAI_API_KEY` or `auth_mode` in
//!   `<codex home>/auth.json`, or `OPENAI_API_KEY` in the environment.
//!
//! Every environment lookup goes through the injected probe accepted by
//! [`detect_claude_with`] and [`detect_codex_with`], so tests use temp directories and
//! never read or mutate the real process environment.
//!
//! [`detect_all`] runs up to two short-lived `--version` subprocesses (5 s timeout
//! each); call it from a background task and cache the result rather than probing on
//! every UI frame.

use crate::paths::home_dir;
use crate::util::{read_json, strip_ansi, truncate_chars};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Stable provider id for Claude Code.
const PROVIDER_CLAUDE: &str = "claude";
/// Stable provider id for Codex.
const PROVIDER_CODEX: &str = "codex";

/// Auth kinds reported in [`CliSubscription::auth_kind`].
const AUTH_OAUTH: &str = "oauth";
const AUTH_API_KEY: &str = "api_key";
const AUTH_ENV: &str = "env";
const AUTH_SETTINGS_ENV: &str = "settings_env";
const AUTH_NONE: &str = "none";
const AUTH_UNKNOWN: &str = "unknown";

/// Maximum wall-clock time allowed for `<binary> --version`.
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest version string kept from `--version` output.
const VERSION_MAX_CHARS: usize = 120;

/// Read-only snapshot of one external CLI's install and login state.
///
/// No credential material is ever stored here: only booleans, paths, the public
/// `--version` line and the coarse [`auth_kind`](Self::auth_kind) ever leave detection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CliSubscription {
    /// Stable provider id: `"claude"` or `"codex"`.
    pub provider: String,
    /// Human-facing product name (`"Claude Code"`, `"Codex"`).
    pub display_name: String,
    /// Whether a CLI binary was found on `PATH` (plus `%APPDATA%\npm` on Windows).
    pub installed: bool,
    /// Path of the binary that was found, if any.
    pub binary: Option<PathBuf>,
    /// First non-empty line of `<binary> --version` when it ran successfully.
    pub version: Option<String>,
    /// Whether the CLI appears to already be authenticated.
    pub logged_in: bool,
    /// Coarse auth source: `"oauth"`, `"api_key"`, `"env"`, `"settings_env"`,
    /// `"none"`, or `"unknown"` (unsupported provider).
    pub auth_kind: String,
    /// Short human phrase for UI display, e.g. `"version 2.1.358 · OAuth login"`,
    /// `"not installed"` or `"installed, not logged in"`.
    pub note: String,
}

/// Detect every supported CLI subscription provider: Claude Code first, then Codex.
pub fn detect_all() -> Vec<CliSubscription> {
    vec![detect(PROVIDER_CLAUDE), detect(PROVIDER_CODEX)]
}

/// Detect one provider by id (`"claude"` or `"codex"`, case-insensitive).
///
/// Unknown ids yield an entry with `installed = false`, `logged_in = false` and
/// `auth_kind = "unknown"` without touching the environment or the filesystem.
pub fn detect(provider: &str) -> CliSubscription {
    let key = provider.trim().to_ascii_lowercase();
    if key != PROVIDER_CLAUDE && key != PROVIDER_CODEX {
        return unknown_provider(&key);
    }
    let home = default_home();
    let env_probe = |name: &str| std::env::var(name).ok();
    if key == PROVIDER_CLAUDE {
        detect_claude_with(&home, env_probe)
    } else {
        detect_codex_with(&home, env_probe)
    }
}

/// Detect Claude Code against an explicit home directory and environment probe.
///
/// `home` is the user home directory (`~`). `env_probe(name)` is the only source of
/// environment variables (`PATH`, `APPDATA`, `CLAUDE_CONFIG_DIR`, `ANTHROPIC_API_KEY`,
/// `ANTHROPIC_AUTH_TOKEN`); secret values are only tested for non-emptiness.
pub fn detect_claude_with(home: &Path, env_probe: impl Fn(&str) -> Option<String>) -> CliSubscription {
    let binary = find_binary(PROVIDER_CLAUDE, &env_probe);
    let version = binary.as_deref().and_then(probe_version);
    let (logged_in, auth_kind) = claude_login(home, &env_probe);
    build_subscription(PROVIDER_CLAUDE, "Claude Code", binary, version, logged_in, auth_kind)
}

/// Detect Codex against an explicit home directory and environment probe.
///
/// `home` is the user home directory (`~`); Codex's config root is `CODEX_HOME` when
/// set, else `<home>/.codex`. `env_probe(name)` is the only source of environment
/// variables (`PATH`, `APPDATA`, `CODEX_HOME`, `OPENAI_API_KEY`); secret values are
/// only tested for non-emptiness.
pub fn detect_codex_with(home: &Path, env_probe: impl Fn(&str) -> Option<String>) -> CliSubscription {
    let binary = find_binary(PROVIDER_CODEX, &env_probe);
    let version = binary.as_deref().and_then(probe_version);
    let (logged_in, auth_kind) = codex_login(home, &env_probe);
    build_subscription(PROVIDER_CODEX, "Codex", binary, version, logged_in, auth_kind)
}

fn default_home() -> PathBuf {
    home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn unknown_provider(key: &str) -> CliSubscription {
    let name = if key.is_empty() { "unknown" } else { key };
    CliSubscription {
        provider: name.to_string(),
        display_name: name.to_string(),
        installed: false,
        binary: None,
        version: None,
        logged_in: false,
        auth_kind: AUTH_UNKNOWN.to_string(),
        note: format!("unsupported provider: {name}"),
    }
}

/// Locate a provider CLI without executing it.
///
/// On Windows the npm shims live in `%APPDATA%\npm`, so `PATH` is scanned first and
/// `%APPDATA%\npm` second for `<provider>.cmd`, `<provider>.exe` then
/// `<provider>.bat` (the extensionless POSIX shim cannot be launched by
/// `CreateProcess` and is deliberately skipped). On other platforms `PATH` is scanned
/// for the bare `<provider>` name.
fn find_binary(provider: &str, env_probe: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let mut dirs: Vec<PathBuf> = env_probe("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
        if let Some(appdata) = env_non_empty(&env_probe, "APPDATA") {
            dirs.push(Path::new(&appdata).join("npm"));
        }
        for dir in dirs.iter().filter(|dir| !dir.as_os_str().is_empty()) {
            for suffix in [".cmd", ".exe", ".bat"] {
                let candidate = dir.join(format!("{provider}{suffix}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        let path_var = env_probe("PATH")?;
        for dir in std::env::split_paths(&path_var) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join(provider);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }
}

/// Resolve Claude Code's login state. Only presence / non-emptiness is inspected.
fn claude_login(home: &Path, env_probe: &impl Fn(&str) -> Option<String>) -> (bool, &'static str) {
    // (a) Explicit API key / auth token in the environment.
    if env_has_value(env_probe, "ANTHROPIC_API_KEY") || env_has_value(env_probe, "ANTHROPIC_AUTH_TOKEN") {
        return (true, AUTH_ENV);
    }
    let override_dir = env_non_empty(env_probe, "CLAUDE_CONFIG_DIR").map(PathBuf::from);
    let config_dirs: Vec<PathBuf> = match override_dir.as_ref() {
        Some(dir) => vec![dir.clone()],
        // Real Claude layout is `~/.claude`; files directly under `~` are accepted too.
        None => vec![home.join(".claude"), home.to_path_buf()],
    };
    let claude_json_candidates: Vec<PathBuf> = match override_dir.as_ref() {
        // `~/.claude.json` stays in the home directory; a custom config dir may also
        // keep its own `.claude.json` next to the other config files.
        Some(dir) if dir.as_path() != home => vec![dir.join(".claude.json"), home.join(".claude.json")],
        _ => vec![home.join(".claude.json")],
    };
    // (b) A non-null `oauthAccount` key marks an OAuth login.
    if claude_json_candidates.iter().any(|path| claude_json_has_oauth_account(path)) {
        return (true, AUTH_OAUTH);
    }
    // (c) OAuth credentials file exists (presence only; the file is never opened).
    if config_dirs.iter().any(|dir| dir.join(".credentials.json").is_file()) {
        return (true, AUTH_OAUTH);
    }
    // (d) API key stored in the `env` block of settings.json.
    if config_dirs.iter().any(|dir| claude_settings_has_api_key(&dir.join("settings.json"))) {
        return (true, AUTH_SETTINGS_ENV);
    }
    (false, AUTH_NONE)
}

/// True when the JSON document is an object with a non-null `oauthAccount` key.
/// Only the key's presence is checked; the account payload is never used.
fn claude_json_has_oauth_account(path: &Path) -> bool {
    read_json(path).is_some_and(|value| value.get("oauthAccount").is_some_and(|account| !account.is_null()))
}

/// True when `settings.json` has a non-empty `env.ANTHROPIC_AUTH_TOKEN` or
/// `env.ANTHROPIC_API_KEY`. Values are only tested for emptiness.
fn claude_settings_has_api_key(path: &Path) -> bool {
    const KEYS: [&str; 2] = ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"];
    read_json(path).is_some_and(|value| value.get("env").is_some_and(|env| KEYS.iter().any(|key| json_non_empty_str(env.get(*key)))))
}

/// Resolve Codex's login state. Only presence / non-emptiness is inspected.
fn codex_login(home: &Path, env_probe: &impl Fn(&str) -> Option<String>) -> (bool, &'static str) {
    let codex_home = env_non_empty(env_probe, "CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);
    if let Some(kind) = codex_auth_kind(&codex_home.join("auth.json")) {
        return (true, kind);
    }
    if env_has_value(env_probe, "OPENAI_API_KEY") {
        return (true, AUTH_ENV);
    }
    (false, AUTH_NONE)
}

/// Inspect `<codex_home>/auth.json` and return the auth kind it proves, if any.
///
/// A non-empty `tokens` object means an OAuth (ChatGPT) login; otherwise a non-empty
/// `OPENAI_API_KEY` or a non-null `auth_mode` is reported as `api_key`. Token
/// contents are never read beyond those emptiness checks.
fn codex_auth_kind(path: &Path) -> Option<&'static str> {
    let value = read_json(path)?;
    let obj = value.as_object()?;
    let has_tokens = obj.get("tokens").and_then(Value::as_object).is_some_and(|tokens| !tokens.is_empty());
    let has_api_key = json_non_empty_str(obj.get("OPENAI_API_KEY"));
    let has_auth_mode = obj.get("auth_mode").is_some_and(|mode| match mode {
        Value::Null => false,
        Value::String(text) => !text.trim().is_empty(),
        _ => true,
    });
    if has_tokens {
        Some(AUTH_OAUTH)
    } else if has_api_key || has_auth_mode {
        Some(AUTH_API_KEY)
    } else {
        None
    }
}

/// True when the JSON value is a string with non-whitespace content.
fn json_non_empty_str(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| !text.trim().is_empty())
}

/// Run `<binary> --version` with no shell and return the first non-empty stdout line.
///
/// Returns `None` when the binary cannot be spawned, exits non-zero, or does not
/// finish within [`VERSION_TIMEOUT`].
fn probe_version(binary: &Path) -> Option<String> {
    let mut cmd = Command::new(binary);
    cmd.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + VERSION_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    parse_version_text(&String::from_utf8_lossy(&output.stdout))
}

/// First non-empty line of `--version` output, ANSI-stripped and trimmed.
fn parse_version_text(text: &str) -> Option<String> {
    text.lines().map(|line| strip_ansi(line).trim().to_string()).find(|line| !line.is_empty()).map(|line| truncate_chars(&line, VERSION_MAX_CHARS))
}

/// Assemble the snapshot and its human note; `installed` is derived from `binary`.
fn build_subscription(
    provider: &str,
    display_name: &str,
    binary: Option<PathBuf>,
    version: Option<String>,
    logged_in: bool,
    auth_kind: &'static str,
) -> CliSubscription {
    let installed = binary.is_some();
    let note = subscription_note(installed, version.as_deref(), logged_in, auth_kind);
    CliSubscription {
        provider: provider.to_string(),
        display_name: display_name.to_string(),
        installed,
        binary,
        version,
        logged_in,
        auth_kind: auth_kind.to_string(),
        note,
    }
}

/// Human label for an auth kind, or `None` when the kind carries no login.
fn auth_label(auth_kind: &str) -> Option<&'static str> {
    match auth_kind {
        AUTH_OAUTH => Some("OAuth login"),
        AUTH_API_KEY => Some("API key login"),
        AUTH_ENV => Some("API key from environment"),
        AUTH_SETTINGS_ENV => Some("API key from settings.json"),
        _ => None,
    }
}

/// Build the short UI phrase, e.g. `"version 2.1.358 · OAuth login"`, `"not installed"`
/// or `"installed, not logged in"`.
fn subscription_note(installed: bool, version: Option<&str>, logged_in: bool, auth_kind: &str) -> String {
    if !installed && !logged_in {
        return "not installed".to_string();
    }
    let state = if installed {
        version.filter(|v| !v.is_empty()).map_or_else(|| "installed".to_string(), |v| format!("version {v}"))
    } else {
        "not installed".to_string()
    };
    if logged_in {
        match auth_label(auth_kind) {
            Some(label) => format!("{state} · {label}"),
            None => format!("{state} · logged in"),
        }
    } else {
        format!("{state}, not logged in")
    }
}

/// True when the probe yields a non-whitespace value. The value is dropped right
/// after the emptiness check and never stored or logged.
fn env_has_value(env_probe: &impl Fn(&str) -> Option<String>, key: &str) -> bool {
    env_probe(key).is_some_and(|value| !value.trim().is_empty())
}

/// Trimmed non-empty environment value; used only for directory paths.
fn env_non_empty(env_probe: &impl Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    env_probe(key).map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Self-cleaning temp directory; never touches the real home or process env.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("tea-agents-subscription-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn missing_claude_reports_not_installed_and_logged_out() {
        let tmp = TempDir::new("claude-missing");
        let sub = detect_claude_with(tmp.path(), no_env);
        assert_eq!(sub.provider, "claude");
        assert_eq!(sub.display_name, "Claude Code");
        assert!(!sub.installed);
        assert!(sub.binary.is_none());
        assert!(sub.version.is_none());
        assert!(!sub.logged_in);
        assert_eq!(sub.auth_kind, "none");
        assert_eq!(sub.note, "not installed");
    }

    #[test]
    fn claude_oauth_account_in_home_json_is_logged_in() {
        let tmp = TempDir::new("claude-oauth-json");
        std::fs::write(tmp.path().join(".claude.json"), r#"{"oauthAccount":{},"other":1}"#).unwrap();
        let sub = detect_claude_with(tmp.path(), no_env);
        assert!(sub.logged_in);
        assert_eq!(sub.auth_kind, "oauth");
        assert!(!sub.installed, "the injected probe has no PATH, so no binary may be found");
        assert_eq!(sub.note, "not installed · OAuth login");
    }

    #[test]
    fn claude_null_oauth_account_is_not_logged_in() {
        let tmp = TempDir::new("claude-oauth-null");
        std::fs::write(tmp.path().join(".claude.json"), r#"{"oauthAccount":null}"#).unwrap();
        let sub = detect_claude_with(tmp.path(), no_env);
        assert!(!sub.logged_in);
        assert_eq!(sub.auth_kind, "none");
    }

    #[test]
    fn claude_credentials_file_marks_oauth_login() {
        let tmp = TempDir::new("claude-creds");
        let config = tmp.path().join(".claude");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join(".credentials.json"), "{}").unwrap();
        let sub = detect_claude_with(tmp.path(), no_env);
        assert!(sub.logged_in);
        assert_eq!(sub.auth_kind, "oauth");
        assert_eq!(sub.note, "not installed · OAuth login");
    }

    #[test]
    fn claude_credentials_in_home_root_are_accepted_without_override() {
        let tmp = TempDir::new("claude-creds-root");
        std::fs::write(tmp.path().join(".credentials.json"), "{}").unwrap();
        let sub = detect_claude_with(tmp.path(), no_env);
        assert!(sub.logged_in);
        assert_eq!(sub.auth_kind, "oauth");
    }

    #[test]
    fn claude_config_dir_override_controls_credentials_location() {
        let tmp = TempDir::new("claude-config-dir");
        let home = tmp.path().join("home");
        let custom = tmp.path().join("custom-claude");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(&custom).unwrap();
        std::fs::write(home.join(".claude").join(".credentials.json"), "{}").unwrap();
        let custom_str = custom.to_string_lossy().into_owned();
        let probe = |key: &str| (key == "CLAUDE_CONFIG_DIR").then(|| custom_str.clone());
        let before = detect_claude_with(&home, probe);
        assert!(!before.logged_in, "the default ~/.claude credentials must be ignored when CLAUDE_CONFIG_DIR is set");
        std::fs::write(custom.join(".credentials.json"), "{}").unwrap();
        let after = detect_claude_with(&home, probe);
        assert!(after.logged_in);
        assert_eq!(after.auth_kind, "oauth");
    }

    #[test]
    fn claude_env_key_marks_env_login() {
        let tmp = TempDir::new("claude-env");
        let api_key = |key: &str| (key == "ANTHROPIC_API_KEY").then(|| "test-value".to_string());
        let sub = detect_claude_with(tmp.path(), api_key);
        assert!(sub.logged_in);
        assert_eq!(sub.auth_kind, "env");
        assert_eq!(sub.note, "not installed · API key from environment");

        let auth_token = |key: &str| (key == "ANTHROPIC_AUTH_TOKEN").then(|| "test-value".to_string());
        let sub = detect_claude_with(tmp.path(), auth_token);
        assert!(sub.logged_in);
        assert_eq!(sub.auth_kind, "env");

        // Blank values do not count as configured.
        let blank = |key: &str| (key == "ANTHROPIC_API_KEY").then(|| "   ".to_string());
        let sub = detect_claude_with(tmp.path(), blank);
        assert!(!sub.logged_in);
        assert_eq!(sub.auth_kind, "none");
    }

    #[test]
    fn claude_env_login_takes_precedence_over_oauth_files() {
        let tmp = TempDir::new("claude-env-precedence");
        std::fs::write(tmp.path().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
        let probe = |key: &str| (key == "ANTHROPIC_API_KEY").then(|| "test-value".to_string());
        let sub = detect_claude_with(tmp.path(), probe);
        assert!(sub.logged_in);
        assert_eq!(sub.auth_kind, "env");
    }

    #[test]
    fn claude_settings_env_key_marks_settings_env_login() {
        let tmp = TempDir::new("claude-settings");
        let config = tmp.path().join(".claude");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("settings.json"), r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"test-value"}}"#).unwrap();
        let sub = detect_claude_with(tmp.path(), no_env);
        assert!(sub.logged_in);
        assert_eq!(sub.auth_kind, "settings_env");

        let blank = TempDir::new("claude-settings-blank");
        std::fs::create_dir_all(blank.path().join(".claude")).unwrap();
        std::fs::write(blank.path().join(".claude").join("settings.json"), r#"{"env":{"ANTHROPIC_API_KEY":"  "}}"#).unwrap();
        let sub = detect_claude_with(blank.path(), no_env);
        assert!(!sub.logged_in);
        assert_eq!(sub.auth_kind, "none");
    }

    #[test]
    fn codex_tokens_auth_json_is_oauth_login() {
        let tmp = TempDir::new("codex-tokens");
        let codex = tmp.path().join(".codex");
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::write(codex.join("auth.json"), r#"{"tokens":{"x":"y"}}"#).unwrap();
        let sub = detect_codex_with(tmp.path(), no_env);
        assert_eq!(sub.provider, "codex");
        assert_eq!(sub.display_name, "Codex");
        assert!(sub.logged_in);
        assert_eq!(sub.auth_kind, "oauth");
        assert!(!sub.installed);
        assert_eq!(sub.note, "not installed · OAuth login");
    }

    #[test]
    fn codex_empty_auth_json_is_not_logged_in() {
        let tmp = TempDir::new("codex-empty");
        let codex = tmp.path().join(".codex");
        std::fs::create_dir_all(&codex).unwrap();

        std::fs::write(codex.join("auth.json"), "{}").unwrap();
        let sub = detect_codex_with(tmp.path(), no_env);
        assert!(!sub.logged_in);
        assert_eq!(sub.auth_kind, "none");

        std::fs::write(codex.join("auth.json"), "").unwrap();
        let sub = detect_codex_with(tmp.path(), no_env);
        assert!(!sub.logged_in);
        assert_eq!(sub.auth_kind, "none");

        std::fs::write(codex.join("auth.json"), r#"{"tokens":{},"OPENAI_API_KEY":null,"auth_mode":null}"#).unwrap();
        let sub = detect_codex_with(tmp.path(), no_env);
        assert!(!sub.logged_in);
        assert_eq!(sub.auth_kind, "none");
    }

    #[test]
    fn codex_api_key_auth_json_is_api_key_login() {
        let tmp = TempDir::new("codex-api-key");
        let codex = tmp.path().join(".codex");
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::write(codex.join("auth.json"), r#"{"OPENAI_API_KEY":"test-value"}"#).unwrap();
        let sub = detect_codex_with(tmp.path(), no_env);
        assert!(sub.logged_in);
        assert_eq!(sub.auth_kind, "api_key");

        std::fs::write(codex.join("auth.json"), r#"{"auth_mode":"configured"}"#).unwrap();
        let sub = detect_codex_with(tmp.path(), no_env);
        assert!(sub.logged_in);
        assert_eq!(sub.auth_kind, "api_key", "auth_mode without tokens maps to api_key");
    }

    #[test]
    fn codex_env_key_marks_env_login_and_codex_home_overrides_default() {
        let tmp = TempDir::new("codex-env");
        let env_key = |key: &str| (key == "OPENAI_API_KEY").then(|| "test-value".to_string());
        let sub = detect_codex_with(tmp.path(), env_key);
        assert!(sub.logged_in);
        assert_eq!(sub.auth_kind, "env");

        let home = tmp.path().join("home");
        let custom = tmp.path().join("custom-codex");
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::create_dir_all(&custom).unwrap();
        std::fs::write(home.join(".codex").join("auth.json"), r#"{"tokens":{"x":"y"}}"#).unwrap();
        let custom_str = custom.to_string_lossy().into_owned();
        let probe = |key: &str| (key == "CODEX_HOME").then(|| custom_str.clone());
        let before = detect_codex_with(&home, probe);
        assert!(!before.logged_in, "~/.codex/auth.json must be ignored when CODEX_HOME is set");
        std::fs::write(custom.join("auth.json"), r#"{"tokens":{"x":"y"}}"#).unwrap();
        let after = detect_codex_with(&home, probe);
        assert!(after.logged_in);
        assert_eq!(after.auth_kind, "oauth");
    }

    #[test]
    fn detect_unknown_provider_is_unknown_without_probing() {
        let sub = detect("  Gemini ");
        assert_eq!(sub.provider, "gemini");
        assert!(!sub.installed);
        assert!(!sub.logged_in);
        assert_eq!(sub.auth_kind, "unknown");
        assert!(sub.binary.is_none());
        assert_eq!(sub.note, "unsupported provider: gemini");
    }

    #[test]
    fn subscription_serializes_round_trip_without_secrets() {
        let tmp = TempDir::new("serde");
        std::fs::write(tmp.path().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
        let sub = detect_claude_with(tmp.path(), no_env);
        let json = serde_json::to_string(&sub).unwrap();
        assert!(json.contains("\"provider\":\"claude\""));
        assert!(json.contains("\"auth_kind\":\"oauth\""));
        let back: CliSubscription = serde_json::from_str(&json).unwrap();
        assert_eq!(back, sub);
    }

    #[test]
    fn find_binary_scans_the_injected_path() {
        let tmp = TempDir::new("find-path");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let name = if cfg!(windows) { "claude.cmd" } else { "claude" };
        let found = bin.join(name);
        std::fs::write(&found, "stub").unwrap();
        let path = bin.to_string_lossy().into_owned();
        let probe = |key: &str| (key == "PATH").then(|| path.clone());
        assert_eq!(find_binary("claude", probe), Some(found));
        assert_eq!(find_binary("codex", probe), None);
        assert_eq!(find_binary("claude", no_env), None);
    }

    #[cfg(windows)]
    #[test]
    fn find_binary_accepts_windows_shim_suffixes() {
        for suffix in [".cmd", ".exe", ".bat"] {
            let tmp = TempDir::new(&format!("suffix-{}", &suffix[1..]));
            let bin = tmp.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let found = bin.join(format!("claude{suffix}"));
            std::fs::write(&found, "stub").unwrap();
            let path = bin.to_string_lossy().into_owned();
            let probe = |key: &str| (key == "PATH").then(|| path.clone());
            assert_eq!(find_binary("claude", probe), Some(found), "suffix {suffix}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn find_binary_falls_back_to_appdata_npm_on_windows() {
        let tmp = TempDir::new("find-appdata");
        let path_dir = tmp.path().join("bin");
        let npm = tmp.path().join("appdata").join("npm");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&npm).unwrap();
        let codex = npm.join("codex.cmd");
        std::fs::write(&codex, "stub").unwrap();
        let path = path_dir.to_string_lossy().into_owned();
        let appdata = tmp.path().join("appdata").to_string_lossy().into_owned();
        let probe = |key: &str| match key {
            "PATH" => Some(path.clone()),
            "APPDATA" => Some(appdata.clone()),
            _ => None,
        };
        assert_eq!(find_binary("codex", probe), Some(codex));
        // The extensionless POSIX shim next to the .cmd cannot be launched by
        // CreateProcess and must never be returned on Windows.
        std::fs::write(npm.join("claude"), "stub").unwrap();
        assert_eq!(find_binary("claude", probe), None);
    }

    #[test]
    fn version_parser_takes_first_non_empty_trimmed_line() {
        assert_eq!(parse_version_text("2.1.358 (Claude Code)\n"), Some("2.1.358 (Claude Code)".to_string()));
        assert_eq!(parse_version_text("\n  \n  codex-cli 0.44.0  \r\nsecond line\n"), Some("codex-cli 0.44.0".to_string()));
        assert_eq!(parse_version_text("\x1b[32m1.2.3\x1b[0m\n"), Some("1.2.3".to_string()));
        assert_eq!(parse_version_text("   \n\t\n"), None);
        assert_eq!(parse_version_text(""), None);
    }

    #[test]
    fn version_probe_returns_none_for_missing_or_failing_binary() {
        let tmp = TempDir::new("version-missing");
        assert_eq!(probe_version(&tmp.path().join("does-not-exist")), None);
        let failing = write_failing_cli(tmp.path());
        assert_eq!(probe_version(&failing), None);
    }

    #[test]
    fn detect_runs_the_found_binary_for_its_version() {
        let tmp = TempDir::new("version-run");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = write_fake_cli(&bin, "claude", "2.1.358 (Claude Code)");
        let path = bin.to_string_lossy().into_owned();
        let home = tmp.path().join("home");
        let sub = detect_claude_with(&home, |key| (key == "PATH").then(|| path.clone()));
        assert!(sub.installed);
        assert_eq!(sub.binary.as_deref(), Some(exe.as_path()));
        assert_eq!(sub.version.as_deref(), Some("2.1.358 (Claude Code)"));
        assert!(!sub.logged_in);
        assert_eq!(sub.note, "version 2.1.358 (Claude Code), not logged in");
    }

    #[cfg(windows)]
    fn write_fake_cli(dir: &Path, name: &str, version_line: &str) -> PathBuf {
        let path = dir.join(format!("{name}.cmd"));
        std::fs::write(&path, format!("@echo off\r\necho {version_line}\r\n")).unwrap();
        path
    }

    /// Writes a script that can be run at once. A shell does it, because a process
    /// that another test starts meanwhile would inherit our descriptor, and Linux
    /// does not run a file that anyone has open for writing.
    #[cfg(unix)]
    fn write_script(path: &Path, text: &str) {
        let write = "printf %s \"$1\" > \"$0\" && chmod 755 \"$0\"";
        assert!(Command::new("sh").args(["-c", write]).arg(path).arg(text).status().unwrap().success());
    }

    #[cfg(unix)]
    fn write_fake_cli(dir: &Path, name: &str, version_line: &str) -> PathBuf {
        let path = dir.join(name);
        write_script(&path, &format!("#!/bin/sh\necho '{version_line}'\n"));
        path
    }

    #[cfg(windows)]
    fn write_failing_cli(dir: &Path) -> PathBuf {
        let path = dir.join("broken.cmd");
        std::fs::write(&path, "@echo off\r\necho should-not-be-used\r\nexit /b 1\r\n").unwrap();
        path
    }

    #[cfg(unix)]
    fn write_failing_cli(dir: &Path) -> PathBuf {
        let path = dir.join("broken");
        write_script(&path, "#!/bin/sh\necho should-not-be-used\nexit 1\n");
        path
    }
}
