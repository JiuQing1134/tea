//! Provider profiles (Settings → 模型与 API / Models & API): named OpenAI-compatible or
//! Anthropic Messages endpoints with their API key, stored host-side in
//! `<config dir>/providers_config.json` (legacy `providers.json` is read and
//! copied to the new name on first load; new writes always target the new file).
//!
//! Security: the raw API key never crosses IPC back to the UI. `providers_list` /
//! `providers_save` return a public view with `has_key` and a masked `key_hint`
//! (first 3 + last 4 chars). When a session is started with `profile_id`, the host
//! resolves the profile on this side and passes the key to the `te rpc` sidecar
//! through its process environment (`TEA_API_KEY`), never through argv.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

/// One saved provider profile (persisted form, includes the API key).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProviderProfile {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub website: String,
    /// Wire format: `openai` (OpenAI-compatible `/chat/completions`) or `anthropic`
    /// (Anthropic Messages `/v1/messages`).
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    /// Auth header for Anthropic-style endpoints: `x-api-key` (default) or `bearer`.
    #[serde(default = "default_auth")]
    pub auth: String,
    /// Default model id for this provider (optional).
    #[serde(default)]
    pub model: String,
    /// Selectable model ids offered for this provider (optional).
    #[serde(default)]
    pub models: Vec<String>,
}

fn default_kind() -> String {
    "openai".to_string()
}

fn default_auth() -> String {
    "x-api-key".to_string()
}

impl ProviderProfile {
    /// Masked key hint shown in the UI (never the full key).
    pub fn key_hint(&self) -> String {
        let k = self.api_key.trim();
        if k.is_empty() {
            return String::new();
        }
        let chars: Vec<char> = k.chars().collect();
        if chars.len() <= 8 {
            "••••".to_string()
        } else {
            let head: String = chars.iter().take(3).collect();
            let tail: String = chars.iter().skip(chars.len().saturating_sub(4)).collect();
            format!("{head}…{tail}")
        }
    }

    /// Public (IPC-safe) view: every field except the raw API key.
    pub fn public_view(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "note": self.note,
            "website": self.website,
            "kind": self.kind,
            "base_url": self.base_url,
            "auth": self.auth,
            "model": self.model,
            "models": self.models,
            "has_key": !self.api_key.trim().is_empty(),
            "key_hint": self.key_hint(),
        })
    }
}

/// Resolved launch parameters for `te rpc --profile` (host-internal; carries the key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartProfile {
    /// CLI provider name: `anthropic` or `openai-compatible`.
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    /// `x-api-key` or `bearer`.
    pub auth: String,
}

/// Canonical providers config file name (`<config dir>/providers_config.json`).
pub const PROVIDERS_FILE: &str = "providers_config.json";
/// Legacy providers config file name (`<config dir>/providers.json`).
pub const LEGACY_PROVIDERS_FILE: &str = "providers.json";

pub fn providers_path(config_dir: &Path) -> PathBuf {
    config_dir.join(PROVIDERS_FILE)
}

fn legacy_providers_path(config_dir: &Path) -> PathBuf {
    config_dir.join(LEGACY_PROVIDERS_FILE)
}

/// Normalize a provider kind (`anthropic` | `openai`), accepting common aliases.
pub fn normalize_kind(kind: &str) -> Result<String, String> {
    match kind.trim().to_ascii_lowercase().as_str() {
        "anthropic" | "claude" | "anthropic-messages" => Ok("anthropic".to_string()),
        "openai" | "openai-compatible" | "openai_compatible" => Ok("openai".to_string()),
        "" => Ok("openai".to_string()),
        other => Err(format!("unknown provider kind `{other}` (use openai | anthropic)")),
    }
}

/// Normalize the auth style for a provider kind: Anthropic → `x-api-key` | `bearer`;
/// OpenAI-compatible always uses `Authorization: Bearer`.
pub fn normalize_auth(kind: &str, auth: &str) -> String {
    if kind == "anthropic" {
        let a = auth.trim().to_ascii_lowercase();
        if a == "bearer" || a == "authorization" || a == "auth_token" || a == "anthropic_auth_token" {
            "bearer".to_string()
        } else {
            "x-api-key".to_string()
        }
    } else {
        "bearer".to_string()
    }
}

/// Validate + normalize a request base URL.
pub fn validate_base_url(base_url: &str) -> Result<String, String> {
    let base = base_url.trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        return Err("base URL is required".to_string());
    }
    if base.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("base URL must not contain whitespace or control characters".to_string());
    }
    let (scheme, rest) = base.split_once("://").ok_or_else(|| "base URL must start with https:// or http://".to_string())?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err("base URL must start with https:// or http://".to_string());
    }
    if rest.contains(['?', '#']) {
        return Err("base URL must not contain a query string or fragment".to_string());
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err("base URL is missing a host".to_string());
    }
    if authority.contains('@') {
        return Err("base URL must not embed credentials".to_string());
    }
    let host = if let Some(ipv6) = authority.strip_prefix('[') {
        let end = ipv6.find(']').ok_or_else(|| "base URL has an invalid IPv6 host".to_string())?;
        let tail = &ipv6[end + 1..];
        if !tail.is_empty() {
            validate_port(tail.strip_prefix(':').unwrap_or(""))?;
        }
        &ipv6[..end]
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        validate_port(port)?;
        host
    } else {
        authority
    };
    if host.is_empty() {
        return Err("base URL is missing a host".to_string());
    }
    if scheme == "http" && !is_local_http_host(host) {
        return Err("plaintext http:// is only allowed for loopback, RFC1918, or explicit local hosts; use https:// for remote providers".to_string());
    }
    Ok(base)
}

fn validate_port(port: &str) -> Result<(), String> {
    if port.parse::<u16>().ok().filter(|p| *p > 0).is_none() {
        return Err("base URL has an invalid port".to_string());
    }
    Ok(())
}

fn is_local_http_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
            IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
        };
    }
    host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") || host == "host.docker.internal" || host == "gateway.docker.internal"
}

fn normalize_website(website: &str) -> String {
    let w = website.trim().to_string();
    if w.is_empty() {
        return w;
    }
    let lower = w.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        w
    } else {
        format!("https://{w}")
    }
}

fn generate_id(existing: &[ProviderProfile]) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    loop {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        let c = COUNTER.fetch_add(1, Ordering::Relaxed);
        let id = format!("prv_{:x}{:x}", nanos & 0xffff_ffff_ffff, c & 0xffff);
        if !existing.iter().any(|p| p.id == id) {
            return id;
        }
    }
}

fn get_str(v: &Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").trim().to_string()
}

/// Normalize a draft `models` value: keep strings only, trim, drop empties, cap each id at
/// 200 chars, dedupe preserving order, and cap the list at 300 entries.
fn normalize_models(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Some(items) = v.as_array() else {
        return out;
    };
    for item in items {
        let Some(raw) = item.as_str() else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let capped: String = trimmed.chars().take(200).collect();
        let capped = capped.trim_end().to_string();
        if capped.is_empty() || out.iter().any(|m| m == &capped) {
            continue;
        }
        out.push(capped);
        if out.len() >= 300 {
            break;
        }
    }
    out
}

fn load_profiles_checked(config_dir: &Path) -> Result<Vec<ProviderProfile>, String> {
    let path = providers_path(config_dir);
    let legacy = legacy_providers_path(config_dir);
    let (read_path, from_legacy) = if path.is_file() {
        (path.clone(), false)
    } else if legacy.is_file() {
        (legacy.clone(), true)
    } else {
        return Ok(Vec::new());
    };
    let text = match std::fs::read_to_string(&read_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", read_path.display())),
    };
    let v = serde_json::from_str::<Value>(&text).map_err(|e| format!("invalid provider file {}: {e}", read_path.display()))?;
    let arr = v.get("profiles").and_then(|p| p.as_array()).cloned().or_else(|| v.as_array().cloned()).unwrap_or_default();
    let mut out: Vec<ProviderProfile> = Vec::new();
    for item in arr {
        let Ok(mut p) = serde_json::from_value::<ProviderProfile>(item) else {
            continue;
        };
        if p.id.trim().is_empty() || p.name.trim().is_empty() {
            continue;
        }
        p.kind = normalize_kind(&p.kind).unwrap_or_else(|_| "openai".to_string());
        p.auth = normalize_auth(&p.kind, &p.auth);
        out.push(p);
    }
    if from_legacy {
        // Best-effort copy of the valid legacy profiles to the new file name;
        // the legacy file is kept untouched.
        let _ = tea_config::migrate_config_file(config_dir, PROVIDERS_FILE, LEGACY_PROVIDERS_FILE);
    }
    Ok(out)
}

/// Load saved profiles; malformed JSON still yields an empty list for read-only
/// UI paths. Mutating callers use the checked loader so corruption is never
/// silently replaced.
pub fn load_profiles(config_dir: &Path) -> Vec<ProviderProfile> {
    load_profiles_checked(config_dir).unwrap_or_default()
}

/// Persist profiles atomically; Unix creates the temporary file with mode 0600
/// and fsyncs it before replacement.
pub fn save_profiles(config_dir: &Path, profiles: &[ProviderProfile]) -> Result<(), String> {
    let path = providers_path(config_dir);
    let body = json!({ "version": 1, "profiles": profiles });
    let text = serde_json::to_string_pretty(&body).map_err(|e| e.to_string())?;
    tea_config::write_private_atomic(&path, text.as_bytes()).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(())
}

/// Public view of a profile list.
pub fn public_views(profiles: &[ProviderProfile]) -> Vec<Value> {
    profiles.iter().map(|p| p.public_view()).collect()
}

/// Create or update a profile from a UI draft (`{id?, name, note?, website?, kind?,
/// base_url, api_key?, auth?, model?, models?}`). An empty `api_key` on an existing
/// profile keeps the stored key; an absent `models` key on an existing profile keeps the
/// stored list (present-but-empty `[]` clears it). Returns the full list plus the saved
/// profile id.
pub fn upsert(config_dir: &Path, draft: &Value) -> Result<(Vec<ProviderProfile>, String), String> {
    let name = get_str(draft, "name");
    if name.is_empty() {
        return Err("name is required".to_string());
    }
    if name.chars().count() > 80 {
        return Err("name is too long (max 80 characters)".to_string());
    }
    let kind = normalize_kind(&get_str(draft, "kind"))?;
    let base_url = validate_base_url(&get_str(draft, "base_url"))?;
    let auth = normalize_auth(&kind, &get_str(draft, "auth"));
    let api_key = get_str(draft, "api_key");
    let model = get_str(draft, "model");
    let id_in = get_str(draft, "id");

    let mut profiles = load_profiles_checked(config_dir)?;
    let id = if !id_in.is_empty() && profiles.iter().any(|p| p.id == id_in) { id_in } else { generate_id(&profiles) };
    let existing_key = profiles.iter().find(|p| p.id == id).map(|p| p.api_key.clone()).unwrap_or_default();
    let effective_key = if api_key.is_empty() { existing_key } else { api_key };
    let models = match draft.get("models") {
        Some(v) => normalize_models(v),
        None => profiles.iter().find(|p| p.id == id).map(|p| p.models.clone()).unwrap_or_default(),
    };
    let updated = ProviderProfile {
        id: id.clone(),
        name,
        note: get_str(draft, "note").chars().take(200).collect(),
        website: normalize_website(&get_str(draft, "website")),
        kind,
        base_url,
        api_key: effective_key,
        auth,
        model,
        models,
    };
    match profiles.iter_mut().find(|p| p.id == id) {
        Some(slot) => *slot = updated,
        None => profiles.push(updated),
    }
    save_profiles(config_dir, &profiles)?;
    Ok((profiles, id))
}

/// Remove a profile by id; returns the remaining list.
pub fn delete(config_dir: &Path, id: &str) -> Result<Vec<ProviderProfile>, String> {
    let mut profiles = load_profiles_checked(config_dir)?;
    let before = profiles.len();
    profiles.retain(|p| p.id != id.trim());
    if profiles.len() == before {
        return Err(format!("provider profile `{id}` not found"));
    }
    save_profiles(config_dir, &profiles)?;
    Ok(profiles)
}

/// Resolve a profile into sidecar launch parameters (host-internal, carries the key).
pub fn resolve_start(config_dir: &Path, profile_id: &str) -> Result<StartProfile, String> {
    let id = profile_id.trim();
    let profiles = load_profiles_checked(config_dir)?;
    let p = profiles.iter().find(|p| p.id == id).ok_or_else(|| format!("provider profile `{id}` not found (it may have been deleted)"))?;
    let provider = if p.kind == "anthropic" { "anthropic" } else { "openai-compatible" };
    Ok(StartProfile {
        provider: provider.to_string(),
        base_url: p.base_url.clone(),
        model: p.model.clone(),
        api_key: p.api_key.clone(),
        auth: normalize_auth(&p.kind, &p.auth),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_host_providers_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn key_hint_masks_the_secret() {
        let mut p = ProviderProfile { api_key: "sk-1234567890abcdef".into(), ..Default::default() };
        assert_eq!(p.key_hint(), "sk-…cdef");
        assert!(!p.key_hint().contains("1234567890"));
        p.api_key = "short".into();
        assert_eq!(p.key_hint(), "••••");
        p.api_key = "   ".into();
        assert_eq!(p.key_hint(), "");
        let view = ProviderProfile {
            id: "prv_1".into(),
            name: "Command Code".into(),
            kind: "anthropic".into(),
            base_url: "https://api.commandcode.ai/provider".into(),
            api_key: "sk-secret-value-9876".into(),
            auth: "bearer".into(),
            model: "deepseek/deepseek-v4.1-flash".into(),
            ..Default::default()
        }
        .public_view();
        assert_eq!(view["has_key"], true);
        assert_eq!(view["key_hint"], "sk-…9876");
        assert!(view.get("api_key").is_none(), "raw key must not be exposed: {view}");
        assert!(!view.to_string().contains("secret-value"));
    }

    #[test]
    fn create_update_keep_key_and_delete_roundtrip() {
        let dir = tmp("crud");
        let (list, id) = upsert(
            &dir,
            &json!({
                "name": "Command Code",
                "note": "公司专用账号",
                "website": "commandcode.ai",
                "kind": "anthropic",
                "base_url": "https://api.commandcode.ai/provider/",
                "api_key": "sk-abcdefgh12345678",
                "auth": "bearer",
                "model": "deepseek/deepseek-v4.1-flash"
            }),
        )
        .unwrap();
        assert_eq!(list.len(), 1);
        assert!(id.starts_with("prv_"));
        let p = &list[0];
        assert_eq!(p.base_url, "https://api.commandcode.ai/provider", "trailing slash trimmed");
        assert_eq!(p.website, "https://commandcode.ai", "website gets https:// when missing");
        assert_eq!(p.kind, "anthropic");
        assert_eq!(p.auth, "bearer");
        assert_eq!(p.note, "公司专用账号");

        // Reload from disk.
        let loaded = load_profiles(&dir);
        assert_eq!(loaded, list);

        // Update without api_key: the stored key is kept.
        let (list2, id2) = upsert(
            &dir,
            &json!({"id": id, "name": "Command Code 2", "kind": "anthropic", "base_url": "https://api.commandcode.ai/provider", "api_key": "", "auth": "x-api-key"}),
        )
        .unwrap();
        assert_eq!(id2, id);
        assert_eq!(list2.len(), 1);
        assert_eq!(list2[0].name, "Command Code 2");
        assert_eq!(list2[0].api_key, "sk-abcdefgh12345678");
        assert_eq!(list2[0].auth, "x-api-key");

        // Update with a new key replaces it.
        let (list3, _) = upsert(
            &dir,
            &json!({"id": id, "name": "Command Code 2", "kind": "anthropic", "base_url": "https://api.commandcode.ai/provider", "api_key": "sk-new-key-0000"}),
        )
        .unwrap();
        assert_eq!(list3[0].api_key, "sk-new-key-0000");

        // Add a second (OpenAI-compatible) profile: auth is always bearer for openai.
        let (list4, _) =
            upsert(&dir, &json!({"name": "OpenAI", "kind": "openai-compatible", "base_url": "https://api.openai.com/v1", "api_key": "sk-openai-123456"}))
                .unwrap();
        assert_eq!(list4.len(), 2);
        assert_eq!(list4[1].kind, "openai");
        assert_eq!(list4[1].auth, "bearer");

        // Delete.
        let rest = delete(&dir, &id).unwrap();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].name, "OpenAI");
        assert!(delete(&dir, &id).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validation_rejects_bad_drafts() {
        let dir = tmp("invalid");
        assert!(upsert(&dir, &json!({"name": "", "base_url": "https://x"})).unwrap_err().contains("name"));
        assert!(upsert(&dir, &json!({"name": "x", "base_url": "ftp://x"})).unwrap_err().contains("http"));
        assert!(upsert(&dir, &json!({"name": "x", "base_url": "https://x/ y"})).unwrap_err().contains("whitespace"));
        assert!(upsert(&dir, &json!({"name": "x", "base_url": "http://api.example.com/v1", "api_key": "sk-secret"}))
            .unwrap_err()
            .contains("plaintext http://"));
        assert!(upsert(&dir, &json!({"name": "x", "base_url": "https://user:key@api.example.com", "api_key": "sk-secret"}))
            .unwrap_err()
            .contains("credentials"));
        assert!(upsert(&dir, &json!({"name": "x", "base_url": "https://x", "kind": "gemini"})).unwrap_err().contains("kind"));
        assert!(load_profiles(&dir).is_empty(), "nothing was saved");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(providers_path(&dir), "{not json").unwrap();
        assert!(load_profiles(&dir).is_empty(), "corrupt file yields empty list");
        let before = std::fs::read_to_string(providers_path(&dir)).unwrap();
        assert!(upsert(&dir, &json!({"name": "Replacement", "base_url": "http://127.0.0.1:11434"})).is_err());
        assert_eq!(std::fs::read_to_string(providers_path(&dir)).unwrap(), before, "a mutating command must not overwrite an unreadable provider file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plaintext_http_is_limited_to_local_provider_endpoints() {
        assert!(validate_base_url("http://127.0.0.1:11434/v1").is_ok());
        assert!(validate_base_url("http://10.0.0.3").is_ok());
        assert!(validate_base_url("http://192.168.1.5:8080").is_ok());
        assert!(validate_base_url("http://[::1]:8000").is_ok());
        assert!(validate_base_url("http://ollama.local:11434").is_ok());
        assert!(validate_base_url("http://api.example.com").is_err());
        assert!(validate_base_url("https://api.example.com").is_ok());
    }

    #[test]
    fn resolve_start_maps_kind_to_cli_provider() {
        let dir = tmp("resolve");
        let (_, id) = upsert(
            &dir,
            &json!({"name": "Relay", "kind": "anthropic", "base_url": "https://relay.example/provider", "api_key": "tok-1", "auth": "bearer", "model": "m-1"}),
        )
        .unwrap();
        let sp = resolve_start(&dir, &id).unwrap();
        assert_eq!(sp.provider, "anthropic");
        assert_eq!(sp.base_url, "https://relay.example/provider");
        assert_eq!(sp.model, "m-1");
        assert_eq!(sp.api_key, "tok-1");
        assert_eq!(sp.auth, "bearer");

        let (_, id2) = upsert(&dir, &json!({"name": "OAI", "kind": "openai", "base_url": "https://api.openai.com/v1", "api_key": "sk-2"})).unwrap();
        let sp2 = resolve_start(&dir, &id2).unwrap();
        assert_eq!(sp2.provider, "openai-compatible");
        assert_eq!(sp2.auth, "bearer");

        assert!(resolve_start(&dir, "prv_missing").unwrap_err().contains("not found"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn models_round_trip_and_absent_key_preserves() {
        let dir = tmp("models");

        // Legacy persisted profile without a `models` field still deserializes.
        let legacy: ProviderProfile = serde_json::from_value(json!({"id": "prv_old", "name": "Old"})).unwrap();
        assert!(legacy.models.is_empty());

        // Create with models: trims, drops empties, ignores non-strings, dedupes in order.
        let (list, id) = upsert(
            &dir,
            &json!({
                "name": "Models",
                "base_url": "https://api.example.com/v1",
                "api_key": "sk-test-12345678",
                "model": "m-default",
                "models": [" m-1 ", "m-2", "", "   ", "m-1", 42, "m-2", " m-3 "]
            }),
        )
        .unwrap();
        assert_eq!(list[0].models, vec!["m-1", "m-2", "m-3"]);
        assert_eq!(list[0].model, "m-default");

        // public_view exposes the list alongside the default model.
        let view = list[0].public_view();
        assert_eq!(view["models"], json!(["m-1", "m-2", "m-3"]));
        assert_eq!(view["model"], "m-default");

        // Reload from disk keeps the list.
        assert_eq!(load_profiles(&dir), list);

        // Update without a `models` key keeps the stored list.
        let (list2, id2) = upsert(&dir, &json!({"id": id, "name": "Models 2", "base_url": "https://api.example.com/v1", "model": "m-default"})).unwrap();
        assert_eq!(id2, id);
        assert_eq!(list2[0].name, "Models 2");
        assert_eq!(list2[0].models, vec!["m-1", "m-2", "m-3"]);

        // Update with a present-but-empty list clears it.
        let (list3, _) = upsert(&dir, &json!({"id": id, "name": "Models 2", "base_url": "https://api.example.com/v1", "models": []})).unwrap();
        assert!(list3[0].models.is_empty());

        // Create with an absent `models` key yields an empty list.
        let (list4, _) = upsert(&dir, &json!({"name": "Fresh", "base_url": "https://fresh.example/v1"})).unwrap();
        assert_eq!(list4.len(), 2);
        assert!(list4[1].models.is_empty());

        // Caps: each id at 200 chars, list at 300 entries.
        let long = "x".repeat(250);
        let many: Vec<String> = (0..305).map(|i| format!("m-{i}")).collect();
        let mut with_long = many.clone();
        with_long.push(long.clone());
        let (list5, fresh_id) = upsert(&dir, &json!({"name": "Fresh", "base_url": "https://fresh.example/v1", "models": with_long})).unwrap();
        let fresh = list5.iter().find(|p| p.id == fresh_id).unwrap();
        assert_eq!(fresh.models.len(), 300);
        assert_eq!(fresh.models[0], "m-0");
        assert_eq!(fresh.models[299], "m-299");

        let (list6, _) = upsert(&dir, &json!({"id": fresh_id, "name": "Fresh", "base_url": "https://fresh.example/v1", "models": [long]})).unwrap();
        let fresh = list6.iter().find(|p| p.id == fresh_id).unwrap();
        assert_eq!(fresh.models, vec!["x".repeat(200)]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_providers_json_is_read_migrated_and_new_file_wins() {
        let dir = tmp("migration");
        std::fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join(LEGACY_PROVIDERS_FILE);
        let legacy_body = r#"{"version":1,"profiles":[{"id":"prv_old","name":"Legacy","kind":"openai","base_url":"https://legacy.example/v1","api_key":"sk-legacy-12345678"}]}"#;
        std::fs::write(&legacy, legacy_body).unwrap();

        // Legacy-only: profiles load and are copied to providers_config.json.
        let loaded = load_profiles(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "prv_old");
        let new_path = providers_path(&dir);
        assert_eq!(new_path.file_name().and_then(|s| s.to_str()), Some("providers_config.json"));
        assert!(new_path.is_file(), "legacy providers.json migrated to providers_config.json");
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), legacy_body, "legacy file kept untouched");
        assert_eq!(std::fs::read_to_string(&new_path).unwrap(), legacy_body);

        // New writes target the new file only.
        let (_, id) = upsert(&dir, &json!({"name": "Fresh", "base_url": "https://fresh.example/v1", "api_key": "sk-fresh-12345678"})).unwrap();
        assert!(id.starts_with("prv_"));
        let new_after = std::fs::read_to_string(&new_path).unwrap();
        assert!(new_after.contains("Fresh"));
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), legacy_body, "legacy file is never rewritten");

        // Both exist: the new file wins.
        std::fs::write(
            &legacy,
            r#"{"profiles":[{"id":"prv_legacy2","name":"Legacy2","kind":"openai","base_url":"https://legacy.example/v1","api_key":"sk-x"}]}"#,
        )
        .unwrap();
        let loaded = load_profiles(&dir);
        assert!(loaded.iter().any(|p| p.name == "Fresh"), "{loaded:?}");
        assert!(loaded.iter().all(|p| p.id != "prv_legacy2"), "new file wins over legacy providers.json");

        // Corrupt new file: error for mutating callers, not overwritten, no legacy fallback.
        std::fs::write(&new_path, "{broken").unwrap();
        assert!(load_profiles(&dir).is_empty());
        assert!(upsert(&dir, &json!({"name": "Replacement", "base_url": "http://127.0.0.1:11434"})).is_err());
        assert_eq!(std::fs::read_to_string(&new_path).unwrap(), "{broken");

        // Corrupt legacy with no new file: load errors and the corrupt file is not copied.
        let dir2 = tmp("corrupt_legacy");
        std::fs::create_dir_all(&dir2).unwrap();
        std::fs::write(dir2.join(LEGACY_PROVIDERS_FILE), "{broken").unwrap();
        assert!(load_profiles(&dir2).is_empty());
        assert!(upsert(&dir2, &json!({"name": "X", "base_url": "https://x.example/v1"})).is_err());
        assert!(!providers_path(&dir2).exists(), "corrupt legacy providers.json is not copied");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }
}
