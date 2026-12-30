//! `te provider ...` — manage saved provider profiles (OpenAI-compatible or
//! Anthropic Messages endpoints and their API keys).
//!
//! Keys are never printed: `list`/`set` only expose `has_key` and the masked
//! `key_hint` from [`tea_host::providers::ProviderProfile::public_view`].
//! Saves go through [`tea_host::providers::upsert`], so non-empty keys are
//! DPAPI-protected on Windows (`dpapi:v1:`) unless the user explicitly opted
//! out (`encrypt_secrets = false` in `tea_config.toml` or
//! `TEA_SECRETS=plaintext`).

use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use tea_host::providers::{self, ProviderProfile};

#[derive(Args)]
pub struct ProviderCli {
    #[command(subcommand)]
    pub cmd: ProviderCmd,
}

#[derive(Subcommand)]
pub enum ProviderCmd {
    /// List saved provider profiles (masked key hints only; never the raw key)
    List {
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Create or update a provider profile (keys are protected at rest by default)
    Set {
        /// Profile name (required)
        #[arg(long)]
        name: String,
        /// API key value; pass "-" to read the first line from stdin
        #[arg(long)]
        api_key: Option<String>,
        /// Read the API key from the first line of stdin
        #[arg(long)]
        api_key_stdin: bool,
        /// Update an existing profile by id (default: match by exact name, else create)
        #[arg(long)]
        id: Option<String>,
        /// Wire format: openai | anthropic (default: openai for new profiles)
        #[arg(long)]
        kind: Option<String>,
        /// Endpoint base URL (e.g. https://api.openai.com/v1)
        #[arg(long)]
        base_url: Option<String>,
        /// Auth header style for anthropic: x-api-key | bearer
        #[arg(long)]
        auth: Option<String>,
        /// Default model id for this provider
        #[arg(long)]
        model: Option<String>,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Remove a provider profile by id or exact name
    Remove {
        /// Profile id or exact name
        id_or_name: String,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone)]
struct SetOptions {
    name: String,
    api_key: Option<String>,
    api_key_stdin: bool,
    id: Option<String>,
    kind: Option<String>,
    base_url: Option<String>,
    auth: Option<String>,
    model: Option<String>,
    json: bool,
}

/// Run `te provider ...`. Returns the process exit code: 0 on success, 1 on
/// any validation/storage error (diagnostics go to stderr, never the key).
pub fn run(a: ProviderCli) -> anyhow::Result<i32> {
    let config_dir = tea_config::default_config_dir();
    let mut out = std::io::stdout().lock();
    let res = match a.cmd {
        ProviderCmd::List { json } => list_profiles(&config_dir, json, &mut out),
        ProviderCmd::Set { name, api_key, api_key_stdin, id, kind, base_url, auth, model, json } => {
            let opts = SetOptions { name, api_key, api_key_stdin, id, kind, base_url, auth, model, json };
            let stdin = std::io::stdin();
            let stdin_is_terminal = stdin.is_terminal();
            let mut reader = stdin.lock();
            let env_key = std::env::var("TEA_API_KEY").ok();
            set_profile(&config_dir, &opts, &mut reader, stdin_is_terminal, env_key.as_deref(), &mut out)
        }
        ProviderCmd::Remove { id_or_name, json } => remove_profile(&config_dir, &id_or_name, json, &mut out),
    };
    drop(out);
    match res {
        Ok(()) => Ok(0),
        Err(e) => {
            eprintln!("error: {e}");
            Ok(1)
        }
    }
}

fn write_err(e: std::io::Error) -> String {
    format!("write stdout: {e}")
}

fn profile_view(p: &ProviderProfile, protection: &std::collections::BTreeMap<String, bool>) -> Value {
    let mut v = p.public_view();
    // Whether the on-disk key is stored in protected form (`dpapi:v1:`).
    v["key_protected"] = json!(protection.get(&p.id).copied().unwrap_or(false));
    v
}

fn list_profiles(config_dir: &Path, json: bool, out: &mut dyn Write) -> Result<(), String> {
    let profiles = providers::load_profiles_checked(config_dir)?;
    let protection = providers::stored_key_protection(config_dir);
    let rows: Vec<Value> = profiles.iter().map(|p| profile_view(p, &protection)).collect();
    if json {
        let doc = json!({
            "config_dir": config_dir.display().to_string(),
            "providers_path": providers::providers_path(config_dir).display().to_string(),
            "encryption_enabled": tea_config::secrets_encryption_enabled(config_dir),
            "profiles": rows,
        });
        writeln!(out, "{doc}").map_err(write_err)?;
    } else {
        writeln!(out, "config dir: {}", config_dir.display()).map_err(write_err)?;
        if rows.is_empty() {
            writeln!(out, "no provider profiles configured").map_err(write_err)?;
        }
        for r in &rows {
            let id = r["id"].as_str().unwrap_or("");
            let name = r["name"].as_str().unwrap_or("");
            let kind = r["kind"].as_str().unwrap_or("");
            let base_url = r["base_url"].as_str().unwrap_or("");
            let model = r["model"].as_str().filter(|m| !m.is_empty()).unwrap_or("-");
            let auth = r["auth"].as_str().unwrap_or("");
            let key_state = if r["has_key"].as_bool().unwrap_or(false) {
                let hint = r["key_hint"].as_str().unwrap_or("");
                let prot = if r["key_protected"].as_bool().unwrap_or(false) { "protected" } else { "plaintext" };
                format!("key {hint} ({prot})")
            } else {
                "no key".to_string()
            };
            writeln!(out, "{id}  {name}  {kind}  {base_url}  model={model}  auth={auth}  {key_state}").map_err(write_err)?;
        }
    }
    Ok(())
}

/// Read the first line from `stdin`, stripping the trailing CR/LF.
fn read_first_line(stdin: &mut dyn BufRead) -> String {
    let mut line = String::new();
    if stdin.read_line(&mut line).is_err() {
        return String::new();
    }
    line.trim_end_matches(['\r', '\n']).to_string()
}

/// Resolve the API key for `te provider set`.
///
/// Order: `--api-key <value>` (`-` reads the first line from stdin), then
/// `--api-key-stdin`, then env `TEA_API_KEY`, then the first line from stdin
/// when stdin is not a terminal. An explicit empty `--api-key` stays empty
/// (so an update keeps the stored key).
fn resolve_api_key(api_key: Option<&str>, api_key_stdin: bool, env_key: Option<&str>, stdin_is_terminal: bool, stdin: &mut dyn BufRead) -> String {
    if let Some(flag) = api_key {
        let trimmed = flag.trim();
        if trimmed == "-" {
            return read_first_line(stdin);
        }
        return trimmed.to_string();
    }
    if api_key_stdin {
        return read_first_line(stdin);
    }
    if let Some(env) = env_key.map(str::trim).filter(|v| !v.is_empty()) {
        return env.to_string();
    }
    if !stdin_is_terminal {
        return read_first_line(stdin);
    }
    String::new()
}

fn set_profile(
    config_dir: &Path,
    opts: &SetOptions,
    stdin: &mut dyn BufRead,
    stdin_is_terminal: bool,
    env_key: Option<&str>,
    out: &mut dyn Write,
) -> Result<(), String> {
    let name = opts.name.trim();
    if name.is_empty() {
        return Err("provider name is required".to_string());
    }
    let profiles = providers::load_profiles_checked(config_dir)?;
    let explicit_id = opts.id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let existing: Option<&ProviderProfile> = match explicit_id {
        Some(id) => profiles.iter().find(|p| p.id == id),
        None => profiles.iter().find(|p| p.name == name),
    };
    if let Some(id) = explicit_id {
        if existing.is_none() {
            return Err(format!("provider profile `{id}` not found (omit --id to create a new profile)"));
        }
    }

    let key = resolve_api_key(opts.api_key.as_deref(), opts.api_key_stdin, env_key, stdin_is_terminal, stdin);
    if existing.is_none() && key.trim().is_empty() {
        return Err("API key is required for a new provider profile (pass --api-key, --api-key-stdin, set TEA_API_KEY, or pipe the key on stdin)".to_string());
    }

    // Omitted fields keep the existing profile's values; a new profile uses
    // the documented defaults (kind openai, auth normalized by kind).
    let kind = opts.kind.clone().or_else(|| existing.map(|p| p.kind.clone())).unwrap_or_else(|| "openai".to_string());
    let base_url = opts.base_url.clone().or_else(|| existing.map(|p| p.base_url.clone())).unwrap_or_default();
    let auth = opts.auth.clone().or_else(|| existing.map(|p| p.auth.clone()));
    let model = opts.model.clone().or_else(|| existing.map(|p| p.model.clone())).unwrap_or_default();

    let mut draft = json!({
        "name": name,
        "kind": kind,
        "base_url": base_url,
        "model": model,
        "api_key": key,
    });
    if let Some(existing) = existing {
        draft["id"] = json!(existing.id);
        draft["note"] = json!(existing.note);
        draft["website"] = json!(existing.website);
    }
    if let Some(auth) = auth {
        draft["auth"] = json!(auth);
    }
    let action = if existing.is_some() { "updated" } else { "created" };

    let (_, id) = providers::upsert(config_dir, &draft)?;
    let saved = providers::load_profiles_checked(config_dir)?;
    let protection = providers::stored_key_protection(config_dir);
    let profile = saved.iter().find(|p| p.id == id).ok_or_else(|| format!("saved provider profile `{id}` could not be reloaded"))?;
    let view = profile_view(profile, &protection);
    let path = providers::providers_path(config_dir);
    if opts.json {
        let doc = json!({
            "ok": true,
            "action": action,
            "id": id,
            "path": path.display().to_string(),
            "profile": view,
            "count": saved.len(),
            "encryption_enabled": tea_config::secrets_encryption_enabled(config_dir),
        });
        writeln!(out, "{doc}").map_err(write_err)?;
    } else {
        let key_desc = if view["has_key"].as_bool().unwrap_or(false) {
            let hint = view["key_hint"].as_str().unwrap_or("");
            let prot = if view["key_protected"].as_bool().unwrap_or(false) { "protected" } else { "plaintext" };
            format!("key {hint} ({prot})")
        } else {
            "no key".to_string()
        };
        writeln!(out, "{action} provider profile {id} `{}` in {} ({key_desc})", profile.name, path.display()).map_err(write_err)?;
    }
    Ok(())
}

fn remove_profile(config_dir: &Path, id_or_name: &str, json: bool, out: &mut dyn Write) -> Result<(), String> {
    let target = id_or_name.trim();
    if target.is_empty() {
        return Err("provider id or name is required".to_string());
    }
    let profiles = providers::load_profiles_checked(config_dir)?;
    let mut targets: Vec<String> = profiles.iter().filter(|p| p.id == target).map(|p| p.id.clone()).collect();
    if targets.is_empty() {
        targets = profiles.iter().filter(|p| p.name == target).map(|p| p.id.clone()).collect();
    }
    if targets.is_empty() {
        return Err(format!("provider profile `{target}` not found"));
    }
    let removed: Vec<ProviderProfile> = profiles.iter().filter(|p| targets.contains(&p.id)).cloned().collect();
    let remaining: Vec<ProviderProfile> = profiles.iter().filter(|p| !targets.contains(&p.id)).cloned().collect();
    providers::save_profiles(config_dir, &remaining)?;
    let path = providers::providers_path(config_dir);
    if json {
        let protection = providers::stored_key_protection(config_dir);
        let rows: Vec<Value> = remaining.iter().map(|p| profile_view(p, &protection)).collect();
        let removed_views: Vec<Value> = removed.iter().map(|p| json!({"id": p.id, "name": p.name})).collect();
        let doc = json!({
            "ok": true,
            "action": "removed",
            "path": path.display().to_string(),
            "removed": removed_views,
            "removed_ids": targets,
            "count": remaining.len(),
            "profiles": rows,
        });
        writeln!(out, "{doc}").map_err(write_err)?;
    } else {
        for p in &removed {
            writeln!(out, "removed provider profile {} `{}` from {} ({} configured)", p.id, p.name, path.display(), remaining.len()).map_err(write_err)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, Parser};
    use std::path::PathBuf;

    /// Clears `TEA_SECRETS` for the test and restores the previous value on drop.
    struct SecretsEnv {
        prev: Option<std::ffi::OsString>,
    }

    impl SecretsEnv {
        fn clear() -> Self {
            let prev = std::env::var_os(tea_config::SECRETS_ENV);
            std::env::remove_var(tea_config::SECRETS_ENV);
            Self { prev }
        }

        fn set(&self, value: &str) {
            std::env::set_var(tea_config::SECRETS_ENV, value);
        }
    }

    impl Drop for SecretsEnv {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(tea_config::SECRETS_ENV, v),
                None => std::env::remove_var(tea_config::SECRETS_ENV),
            }
        }
    }

    fn tmp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("tea_cli_provider_{name}_{}_{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn opts(name: &str) -> SetOptions {
        SetOptions {
            name: name.to_string(),
            api_key: None,
            api_key_stdin: false,
            id: None,
            kind: None,
            base_url: Some(format!("https://{}.example/v1", name.to_ascii_lowercase())),
            auth: None,
            model: None,
            json: true,
        }
    }

    #[test]
    fn main_cli_parses_provider_subcommands_and_help() {
        let cli = crate::Cli::try_parse_from(["te", "provider", "list", "--json"]).expect("parse provider list");
        match cli.cmd {
            crate::Cmd::Provider(a) => assert!(matches!(a.cmd, ProviderCmd::List { json: true })),
            _ => panic!("expected provider command"),
        }
        let cli = crate::Cli::try_parse_from([
            "te",
            "provider",
            "set",
            "--name",
            "Relay",
            "--id",
            "prv_1",
            "--kind",
            "anthropic",
            "--base-url",
            "https://relay.example/v1",
            "--auth",
            "bearer",
            "--model",
            "m-1",
            "--api-key-stdin",
            "--json",
        ])
        .expect("parse provider set");
        match cli.cmd {
            crate::Cmd::Provider(a) => match a.cmd {
                ProviderCmd::Set { name, api_key, api_key_stdin, id, kind, base_url, auth, model, json } => {
                    assert_eq!(name, "Relay");
                    assert!(api_key.is_none());
                    assert!(api_key_stdin);
                    assert_eq!(id.as_deref(), Some("prv_1"));
                    assert_eq!(kind.as_deref(), Some("anthropic"));
                    assert_eq!(base_url.as_deref(), Some("https://relay.example/v1"));
                    assert_eq!(auth.as_deref(), Some("bearer"));
                    assert_eq!(model.as_deref(), Some("m-1"));
                    assert!(json);
                }
                _ => panic!("expected provider set"),
            },
            _ => panic!("expected provider command"),
        }
        let cli = crate::Cli::try_parse_from(["te", "provider", "remove", "Relay", "--json"]).expect("parse provider remove");
        match cli.cmd {
            crate::Cmd::Provider(a) => match a.cmd {
                ProviderCmd::Remove { id_or_name, json } => {
                    assert_eq!(id_or_name, "Relay");
                    assert!(json);
                }
                _ => panic!("expected provider remove"),
            },
            _ => panic!("expected provider command"),
        }
        assert!(crate::Cli::try_parse_from(["te", "provider", "set", "--base-url", "https://x.example/v1"]).is_err(), "--name is required");

        let help = crate::Cli::command().find_subcommand_mut("provider").expect("provider subcommand").render_help().to_string();
        assert!(help.contains("list") && help.contains("set") && help.contains("remove"), "{help}");
        let set_help = crate::Cli::command().find_subcommand_mut("provider").unwrap().find_subcommand_mut("set").unwrap().render_help().to_string();
        for flag in ["--name", "--api-key", "--api-key-stdin", "--id", "--kind", "--base-url", "--auth", "--model", "--json"] {
            assert!(set_help.contains(flag), "set help missing {flag}: {set_help}");
        }
    }

    #[test]
    fn api_key_resolution_precedence_and_stdin() {
        let mut empty: &[u8] = b"";
        // `--api-key` value wins over env/stdin.
        let mut stdin: &[u8] = b"sk-from-stdin-line\r\nsecond\n";
        assert_eq!(resolve_api_key(Some("  sk-flag-value  "), false, Some("sk-env"), false, &mut stdin), "sk-flag-value");
        // `--api-key -` reads the first stdin line (CRLF stripped).
        let mut stdin: &[u8] = b"sk-from-stdin-line\r\nsecond\n";
        assert_eq!(resolve_api_key(Some("-"), false, Some("sk-env"), false, &mut stdin), "sk-from-stdin-line");
        // `--api-key-stdin` wins over env and implicit stdin.
        let mut stdin: &[u8] = b"sk-stdin-flag\n";
        assert_eq!(resolve_api_key(None, true, Some("sk-env"), true, &mut stdin), "sk-stdin-flag");
        // Env `TEA_API_KEY` when no flag is given.
        assert_eq!(resolve_api_key(None, false, Some(" sk-env-key "), false, &mut empty), "sk-env-key");
        // Blank env falls through to piped stdin.
        let mut stdin: &[u8] = b"sk-piped\n";
        assert_eq!(resolve_api_key(None, false, Some("   "), false, &mut stdin), "sk-piped");
        // Interactive terminal with no flag/env -> empty (keeps existing / errors for new).
        assert_eq!(resolve_api_key(None, false, None, true, &mut empty), "");
        // Explicit empty `--api-key` stays empty instead of falling through.
        let mut stdin: &[u8] = b"ignored\n";
        assert_eq!(resolve_api_key(Some(""), false, Some("sk-env"), false, &mut stdin), "");
        // Piped stdin is read automatically when not a terminal.
        let mut stdin: &[u8] = b"sk-auto-pipe\n";
        assert_eq!(resolve_api_key(None, false, None, false, &mut stdin), "sk-auto-pipe");
        // EOF yields empty.
        let mut eof: &[u8] = b"";
        assert_eq!(resolve_api_key(None, false, None, false, &mut eof), "");
    }

    #[test]
    fn set_list_remove_roundtrip_protects_key_on_disk() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = SecretsEnv::clear();
        let dir = tmp_dir("roundtrip");
        let secret = "sk-provider-cli-secret-12345678";
        let mut out = Vec::new();
        let mut stdin: &[u8] = b"";
        let mut set = opts("Command Code");
        set.api_key = Some(secret.to_string());
        set.kind = Some("anthropic".to_string());
        set.base_url = Some("https://api.commandcode.ai/provider".to_string());
        set.auth = Some("bearer".to_string());
        set.model = Some("deepseek/deepseek-v4.1-flash".to_string());
        set_profile(&dir, &set, &mut stdin, true, None, &mut out).unwrap();
        let text = String::from_utf8(out.clone()).unwrap();
        assert!(!text.contains(secret), "stdout must not leak the raw key: {text}");
        let doc: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(doc["ok"], true);
        assert_eq!(doc["action"], "created");
        let id = doc["id"].as_str().unwrap().to_string();
        assert!(id.starts_with("prv_"));
        assert_eq!(doc["profile"]["name"], "Command Code");
        assert_eq!(doc["profile"]["kind"], "anthropic");
        assert_eq!(doc["profile"]["auth"], "bearer");
        assert_eq!(doc["profile"]["has_key"], true);
        assert_eq!(doc["profile"]["key_hint"], "sk-…5678");
        assert!(doc["profile"].get("api_key").is_none());

        // The saved file is encrypted by default (plaintext key gone on Windows).
        let raw = std::fs::read_to_string(providers::providers_path(&dir)).unwrap();
        #[cfg(windows)]
        {
            assert!(!raw.contains(secret), "saved file must not contain the plaintext key: {raw}");
            assert!(!raw.contains("cli-secret"), "{raw}");
            assert!(raw.contains(tea_config::secret::PROTECTED_PREFIX), "saved key must be DPAPI-protected: {raw}");
            assert_eq!(doc["profile"]["key_protected"], true);
        }
        #[cfg(not(windows))]
        {
            // protect_secret is a passthrough off Windows (files stay mode 0600).
            assert!(raw.contains(secret), "non-Windows keeps the JSON key: {raw}");
            assert_eq!(doc["profile"]["key_protected"], false);
        }

        // `list --json` exposes the masked view and on-disk protection state only.
        let mut out = Vec::new();
        list_profiles(&dir, true, &mut out).unwrap();
        let text = String::from_utf8(out.clone()).unwrap();
        assert!(!text.contains(secret), "list must not leak the raw key: {text}");
        let doc: Value = serde_json::from_slice(&out).unwrap();
        let profiles = doc["profiles"].as_array().unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0]["id"], id.as_str());
        assert_eq!(profiles[0]["kind"], "anthropic");
        assert_eq!(profiles[0]["base_url"], "https://api.commandcode.ai/provider");
        assert_eq!(profiles[0]["model"], "deepseek/deepseek-v4.1-flash");
        assert_eq!(profiles[0]["auth"], "bearer");
        assert_eq!(profiles[0]["has_key"], true);
        assert_eq!(profiles[0]["key_hint"], "sk-…5678");
        assert!(profiles[0].get("api_key").is_none());
        #[cfg(windows)]
        assert_eq!(profiles[0]["key_protected"], true);
        #[cfg(not(windows))]
        assert_eq!(profiles[0]["key_protected"], false);

        // Human output hides the raw key too.
        let mut out = Vec::new();
        list_profiles(&dir, false, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Command Code") && text.contains("sk-…5678"), "{text}");
        assert!(!text.contains(secret), "{text}");

        // Update by exact name with no key keeps the stored key and omitted fields.
        let mut out = Vec::new();
        let mut update = opts("Command Code");
        update.base_url = None;
        update.model = Some("m-2".to_string());
        set_profile(&dir, &update, &mut stdin, true, None, &mut out).unwrap();
        let doc: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(doc["action"], "updated");
        assert_eq!(doc["id"], id.as_str());
        assert_eq!(doc["profile"]["model"], "m-2");
        assert_eq!(doc["profile"]["kind"], "anthropic", "omitted flags keep existing values");
        assert_eq!(doc["profile"]["base_url"], "https://api.commandcode.ai/provider");
        assert_eq!(doc["profile"]["has_key"], true, "empty key keeps the stored key");
        assert_eq!(providers::load_profiles(&dir)[0].api_key, secret, "stored key preserved");

        // Update by id with a new key replaces it (and stays protected on disk).
        let secret2 = "sk-provider-cli-rotated-87654321";
        let mut out = Vec::new();
        let mut rotate = opts("Command Code");
        rotate.base_url = None;
        rotate.id = Some(id.clone());
        rotate.json = false;
        let line = format!("{secret2}\n");
        let mut key_stdin: &[u8] = line.as_bytes();
        set_profile(&dir, &rotate, &mut key_stdin, false, None, &mut out).unwrap();
        let human = String::from_utf8(out).unwrap();
        assert!(human.contains("updated provider profile"), "{human}");
        assert!(!human.contains(secret2), "{human}");
        let raw = std::fs::read_to_string(providers::providers_path(&dir)).unwrap();
        #[cfg(windows)]
        {
            assert!(!raw.contains(secret2), "{raw}");
            assert!(raw.contains(tea_config::secret::PROTECTED_PREFIX), "{raw}");
        }
        #[cfg(not(windows))]
        assert!(raw.contains(secret2), "{raw}");
        assert_eq!(providers::load_profiles(&dir)[0].api_key, secret2, "piped stdin key replaces the stored key");

        // Remove by exact name.
        let mut out = Vec::new();
        remove_profile(&dir, "Command Code", true, &mut out).unwrap();
        let doc: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(doc["ok"], true);
        assert_eq!(doc["count"], 0);
        assert_eq!(doc["profiles"], json!([]));
        assert_eq!(doc["removed"][0]["id"], id.as_str());
        assert!(providers::load_profiles(&dir).is_empty());
        // Removing again is an error.
        let mut out = Vec::new();
        let err = remove_profile(&dir, &id, false, &mut out).unwrap_err();
        assert!(err.contains("not found"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_profile_requires_a_key_and_unknown_id_fails() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = SecretsEnv::clear();
        let dir = tmp_dir("no_key");
        let mut out = Vec::new();
        let mut stdin: &[u8] = b"";
        let err = set_profile(&dir, &opts("NoKey"), &mut stdin, true, None, &mut out).unwrap_err();
        assert!(err.contains("API key is required"), "{err}");
        assert!(out.is_empty(), "nothing printed on error");
        assert!(!providers::providers_path(&dir).exists(), "no file written on error");

        // New profile with env TEA_API_KEY succeeds; kind/auth default by kind.
        let mut out = Vec::new();
        set_profile(&dir, &opts("EnvKey"), &mut stdin, true, Some("sk-env-supplied-11112222"), &mut out).unwrap();
        let doc: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(doc["profile"]["kind"], "openai");
        assert_eq!(doc["profile"]["auth"], "bearer");
        assert_eq!(doc["profile"]["has_key"], true);
        assert_eq!(providers::load_profiles(&dir)[0].api_key, "sk-env-supplied-11112222");

        // Explicit --id that does not exist errors instead of creating a new profile.
        let mut out = Vec::new();
        let mut ghost = opts("Ghost");
        ghost.id = Some("prv_missing".to_string());
        ghost.api_key = Some("sk-ghost-12345678".to_string());
        let err = set_profile(&dir, &ghost, &mut stdin, true, None, &mut out).unwrap_err();
        assert!(err.contains("not found"), "{err}");
        assert_eq!(providers::load_profiles(&dir).len(), 1, "no profile created");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_reads_dash_stdin_flag_and_piped_key() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = SecretsEnv::clear();
        let dir = tmp_dir("stdin_forms");
        let mut out = Vec::new();

        let line = "sk-dash-stdin-aaaabbbb\n";
        let mut reader: &[u8] = line.as_bytes();
        let mut dash = opts("Dash");
        dash.api_key = Some("-".to_string());
        set_profile(&dir, &dash, &mut reader, true, Some("sk-env-ignored-9999"), &mut out).unwrap();

        let line = "sk-stdin-flag-ccccdddd\n";
        let mut reader: &[u8] = line.as_bytes();
        let mut flag = opts("Flag");
        flag.api_key_stdin = true;
        set_profile(&dir, &flag, &mut reader, true, None, &mut out).unwrap();

        let line = "sk-piped-eeeeffff\n";
        let mut reader: &[u8] = line.as_bytes();
        set_profile(&dir, &opts("Piped"), &mut reader, false, None, &mut out).unwrap();

        let keys: Vec<String> = providers::load_profiles(&dir).into_iter().map(|p| p.api_key).collect();
        for want in ["sk-dash-stdin-aaaabbbb", "sk-stdin-flag-ccccdddd", "sk-piped-eeeeffff"] {
            assert!(keys.iter().any(|k| k == want), "missing {want}: {keys:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_honors_plaintext_opt_out() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let env = SecretsEnv::clear();
        env.set("plaintext");
        let dir = tmp_dir("opt_out");
        let secret = "sk-opt-out-plaintext-5555";
        let mut out = Vec::new();
        let mut stdin: &[u8] = b"";
        let mut set = opts("Plain");
        set.api_key = Some(secret.to_string());
        set_profile(&dir, &set, &mut stdin, true, None, &mut out).unwrap();
        let doc: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(doc["encryption_enabled"], false);
        assert_eq!(doc["profile"]["key_protected"], false);
        let raw = std::fs::read_to_string(providers::providers_path(&dir)).unwrap();
        assert!(raw.contains(secret), "opt-out stores plaintext: {raw}");
        assert!(!raw.contains(tea_config::secret::PROTECTED_PREFIX), "{raw}");

        let mut out = Vec::new();
        list_profiles(&dir, true, &mut out).unwrap();
        let doc: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(doc["encryption_enabled"], false);
        assert_eq!(doc["profiles"][0]["key_protected"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_provider_file_is_reported_not_overwritten() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = SecretsEnv::clear();
        let dir = tmp_dir("corrupt");
        std::fs::write(providers::providers_path(&dir), "{broken").unwrap();
        let mut out = Vec::new();
        assert!(list_profiles(&dir, true, &mut out).unwrap_err().contains("invalid provider file"));
        let mut stdin: &[u8] = b"";
        let mut set = opts("X");
        set.api_key = Some("sk-corrupt-12345678".to_string());
        assert!(set_profile(&dir, &set, &mut stdin, true, None, &mut out).unwrap_err().contains("invalid provider file"));
        assert!(remove_profile(&dir, "X", false, &mut out).unwrap_err().contains("invalid provider file"));
        assert_eq!(std::fs::read_to_string(providers::providers_path(&dir)).unwrap(), "{broken");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
