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
//!
//! At rest, non-empty API keys are protected via [`tea_config::secret`]:
//! Windows DPAPI ciphertext (`dpapi:v1:<hex>`) is written to the JSON file;
//! Unix writes are owner-private (mode `0600`, see
//! [`tea_config::write_private_atomic`]). Legacy plaintext keys still load and
//! are migrated to protected form on load (or on the next save). Users can
//! explicitly opt out with `encrypt_secrets = false` in `tea_config.toml` or
//! `TEA_SECRETS=plaintext`; see [`tea_config::secrets_encryption_enabled`].
//! With the opt-out active, keys are written as plaintext and a one-time
//! stderr warning is emitted.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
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

/// Load saved provider profiles, decrypting protected API keys.
///
/// Legacy plaintext keys are returned in memory. When secret encryption is
/// enabled and the file contained at least one non-empty plaintext key, the
/// file is immediately atomically rewritten with all non-empty keys protected
/// (best effort: a rewrite failure warns on stderr and the profiles are still
/// returned). Malformed JSON is an error for mutating callers.
pub fn load_profiles_checked(config_dir: &Path) -> Result<Vec<ProviderProfile>, String> {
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
    let mut had_plaintext_key = false;
    for item in arr {
        let Ok(mut p) = serde_json::from_value::<ProviderProfile>(item) else {
            continue;
        };
        if p.id.trim().is_empty() || p.name.trim().is_empty() {
            continue;
        }
        if tea_config::secret::is_protected(&p.api_key) {
            match tea_config::secret::unprotect_secret(&p.api_key) {
                Ok(plain) => p.api_key = plain,
                Err(e) => {
                    // Keep the profile but treat the key as missing instead of
                    // handing an undecryptable blob to the provider as a key.
                    eprintln!(
                        "warning: provider profile `{}` in {} has an unreadable protected api_key ({e}); treating the key as missing",
                        p.id,
                        read_path.display()
                    );
                    p.api_key = String::new();
                }
            }
        } else if !p.api_key.is_empty() {
            had_plaintext_key = true;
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
    if had_plaintext_key && tea_config::secrets_encryption_enabled(config_dir) {
        migrate_plaintext_keys(config_dir, &out);
    }
    Ok(out)
}

/// Best-effort load-time migration: rewrite `providers_config.json` with every
/// non-empty plaintext key protected. Never fails the load; on error it warns
/// on stderr and the caller still gets the profiles. Platforms where
/// `protect_secret` is a passthrough produce no change and no write.
fn migrate_plaintext_keys(config_dir: &Path, profiles: &[ProviderProfile]) {
    let mut stored = profiles.to_vec();
    let mut any_changed = false;
    for p in &mut stored {
        if p.api_key.is_empty() {
            continue;
        }
        match tea_config::secret::protect_secret(&p.api_key) {
            Ok(protected) => {
                if protected != p.api_key {
                    any_changed = true;
                }
                p.api_key = protected;
            }
            Err(e) => {
                eprintln!(
                    "warning: cannot protect legacy plaintext api_key for provider profile `{}` in {}: {e}; {} was left unchanged",
                    p.id,
                    providers_path(config_dir).display(),
                    PROVIDERS_FILE
                );
                return;
            }
        }
    }
    if !any_changed {
        return;
    }
    if let Err(e) = write_profiles_file(config_dir, &stored) {
        eprintln!("warning: failed to rewrite {} with protected api_keys: {e}", providers_path(config_dir).display());
    }
}

/// Load saved profiles; malformed JSON still yields an empty list for read-only
/// UI paths. Mutating callers use the checked loader so corruption is never
/// silently replaced.
pub fn load_profiles(config_dir: &Path) -> Vec<ProviderProfile> {
    load_profiles_checked(config_dir).unwrap_or_default()
}

/// One-time-per-process latch for [`warn_plaintext_storage`].
static PLAINTEXT_WARNING_ONCE: std::sync::Once = std::sync::Once::new();

/// Warning printed the first time provider keys are saved with encryption
/// disabled.
pub const PLAINTEXT_WARNING: &str = "warning: API key encryption is disabled (encrypt_secrets = false or TEA_SECRETS=plaintext): provider API keys are stored in PLAINTEXT in providers_config.json - you accept the risk.";

/// Print [`PLAINTEXT_WARNING`] at most once per `once` latch; returns `true`
/// only for the call that actually printed it. Split out so tests can use a
/// fresh [`std::sync::Once`] without touching the process-wide latch.
fn warn_plaintext_once(once: &std::sync::Once) -> bool {
    let mut printed = false;
    once.call_once(|| {
        printed = true;
        eprintln!("{PLAINTEXT_WARNING}");
    });
    printed
}

/// Emit [`PLAINTEXT_WARNING`] once per process; returns whether this call
/// printed it.
pub fn warn_plaintext_storage() -> bool {
    warn_plaintext_once(&PLAINTEXT_WARNING_ONCE)
}

/// Serialize `stored` (keys already in their on-disk form) and atomically write
/// `providers_config.json`.
fn write_profiles_file(config_dir: &Path, stored: &[ProviderProfile]) -> Result<(), String> {
    let path = providers_path(config_dir);
    let body = json!({ "version": 1, "profiles": stored });
    let text = serde_json::to_string_pretty(&body).map_err(|e| e.to_string())?;
    tea_config::write_private_atomic(&path, text.as_bytes()).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(())
}

/// Persist profiles atomically; Unix creates the temporary file with mode 0600
/// and fsyncs it before replacement. Non-empty API keys are protected before
/// serialization (DPAPI on Windows; unchanged on other platforms) unless the
/// user opted out (`encrypt_secrets = false` or `TEA_SECRETS=plaintext`), in
/// which case keys are written as plaintext and a one-time warning is emitted.
pub fn save_profiles(config_dir: &Path, profiles: &[ProviderProfile]) -> Result<(), String> {
    let mut stored: Vec<ProviderProfile> = profiles.to_vec();
    if tea_config::secrets_encryption_enabled(config_dir) {
        // Protected mode: non-empty keys are protected before serialization;
        // if protection fails the save returns an error and writes nothing, so
        // a protected platform never silently falls back to plaintext on disk.
        for p in &mut stored {
            if !p.api_key.is_empty() {
                p.api_key =
                    tea_config::secret::protect_secret(&p.api_key).map_err(|e| format!("cannot protect api_key for provider profile `{}`: {e}", p.id))?;
            }
        }
    } else {
        // Explicit opt-out (`encrypt_secrets = false` / `TEA_SECRETS=plaintext`):
        // keys are written as plaintext and the user is warned once.
        warn_plaintext_storage();
    }
    write_profiles_file(config_dir, &stored)
}

/// On-disk protection status of each saved profile's `api_key`, read from the
/// raw JSON file without decrypting: profile id -> `true` when the stored key
/// carries [`tea_config::secret::PROTECTED_PREFIX`] (`dpapi:v1:`); empty keys
/// and legacy plaintext report `false`. Unreadable or malformed files yield an
/// empty map.
pub fn stored_key_protection(config_dir: &Path) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    let path = providers_path(config_dir);
    let legacy = legacy_providers_path(config_dir);
    let read_path = if path.is_file() {
        path
    } else if legacy.is_file() {
        legacy
    } else {
        return out;
    };
    let Ok(text) = std::fs::read_to_string(&read_path) else {
        return out;
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return out;
    };
    let arr = v.get("profiles").and_then(|p| p.as_array()).cloned().or_else(|| v.as_array().cloned()).unwrap_or_default();
    for item in arr {
        let Some(id) = item.get("id").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let key = item.get("api_key").and_then(|x| x.as_str()).unwrap_or("");
        out.insert(id.to_string(), tea_config::secret::is_protected(key));
    }
    out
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

    /// Serializes tests that read/write `TEA_SECRETS`; every test that saves or
    /// loads profiles also takes it so no test observes another's override.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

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
        let _lock = env_lock();
        let _env = SecretsEnv::clear();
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
        let _lock = env_lock();
        let _env = SecretsEnv::clear();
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
        let _lock = env_lock();
        let _env = SecretsEnv::clear();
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
        let _lock = env_lock();
        let _env = SecretsEnv::clear();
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
        let _lock = env_lock();
        let _env = SecretsEnv::clear();
        let dir = tmp("migration");
        std::fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join(LEGACY_PROVIDERS_FILE);
        let legacy_body = r#"{"version":1,"profiles":[{"id":"prv_old","name":"Legacy","kind":"openai","base_url":"https://legacy.example/v1","api_key":"sk-legacy-12345678"}]}"#;
        std::fs::write(&legacy, legacy_body).unwrap();

        // Legacy-only: profiles load and are copied to providers_config.json.
        let loaded = load_profiles(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "prv_old");
        assert_eq!(loaded[0].api_key, "sk-legacy-12345678", "legacy plaintext key loads in memory");
        let new_path = providers_path(&dir);
        assert_eq!(new_path.file_name().and_then(|s| s.to_str()), Some("providers_config.json"));
        assert!(new_path.is_file(), "legacy providers.json migrated to providers_config.json");
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), legacy_body, "legacy file kept untouched");
        let new_text = std::fs::read_to_string(&new_path).unwrap();
        #[cfg(windows)]
        {
            // Load-time migration re-protects the copied plaintext key.
            assert!(!new_text.contains("sk-legacy-12345678"), "migrated copy must not keep the plaintext key: {new_text}");
            assert!(new_text.contains(tea_config::secret::PROTECTED_PREFIX), "migrated copy protects the key: {new_text}");
        }
        #[cfg(not(windows))]
        assert_eq!(new_text, legacy_body, "non-Windows protect_secret is a passthrough");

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

    #[test]
    fn saved_file_hides_api_key_and_load_returns_plaintext() {
        let _lock = env_lock();
        let _env = SecretsEnv::clear();
        let dir = tmp("secret_at_rest");
        let secret = "sk-super-secret-plaintext-12345678";
        let (_, id) = upsert(
            &dir,
            &json!({
                "name": "Encrypted",
                "kind": "anthropic",
                "base_url": "https://api.example.com/v1",
                "api_key": secret,
                "auth": "bearer",
                "model": "m-1",
            }),
        )
        .unwrap();
        assert!(id.starts_with("prv_"));

        let raw = std::fs::read_to_string(providers_path(&dir)).unwrap();
        #[cfg(windows)]
        {
            assert!(!raw.contains(secret), "plaintext key must not be written to disk: {raw}");
            assert!(!raw.contains("super-secret"), "no key fragment in the file: {raw}");
            assert!(raw.contains(tea_config::secret::PROTECTED_PREFIX), "saved key must be DPAPI-protected on Windows: {raw}");
        }
        #[cfg(not(windows))]
        assert!(raw.contains(secret), "non-Windows saves the key as-is (file is owner-private 0600): {raw}");

        // Loading decrypts transparently and returns the original plaintext key.
        let loaded = load_profiles(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, id);
        assert_eq!(loaded[0].api_key, secret);

        // resolve_start (host-side sidecar launch) also sees the plaintext key.
        let sp = resolve_start(&dir, &id).unwrap();
        assert_eq!(sp.api_key, secret);

        // key_hint / public_view never expose the full key.
        assert_eq!(loaded[0].key_hint(), "sk-…5678");
        assert!(!loaded[0].key_hint().contains("super-secret"));
        let view = loaded[0].public_view();
        assert_eq!(view["has_key"], true);
        assert_eq!(view["key_hint"], "sk-…5678");
        assert!(view.get("api_key").is_none(), "raw key must not be exposed: {view}");
        let views_text = serde_json::to_string(&public_views(&loaded)).unwrap();
        assert!(!views_text.contains(secret) && !views_text.contains("super-secret"), "{views_text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_plaintext_providers_file_loads_and_resave_protects_on_windows() {
        let _lock = env_lock();
        let _env = SecretsEnv::clear();
        let dir = tmp("legacy_plaintext_key");
        std::fs::create_dir_all(&dir).unwrap();
        let secret = "sk-legacy-plaintext-00009999";
        let legacy_body = format!(
            r#"{{"version":1,"profiles":[{{"id":"prv_legacy","name":"Legacy","kind":"openai","base_url":"https://legacy.example/v1","api_key":"{secret}"}}]}}"#
        );
        std::fs::write(providers_path(&dir), &legacy_body).unwrap();

        // A hand-written legacy plaintext file still loads its key unchanged.
        let loaded = load_profiles(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].api_key, secret);
        assert_eq!(loaded[0].key_hint(), "sk-…9999");
        let view = loaded[0].public_view();
        assert_eq!(view["has_key"], true);
        assert!(!view.to_string().contains(secret));

        // The next save keeps legacy plaintext keys protected on Windows.
        #[cfg(windows)]
        {
            let migrated = std::fs::read_to_string(providers_path(&dir)).unwrap();
            assert!(!migrated.contains(secret), "load-time migration must remove the plaintext key: {migrated}");
            assert!(migrated.contains(tea_config::secret::PROTECTED_PREFIX), "migrated key must be DPAPI-protected: {migrated}");
        }
        save_profiles(&dir, &loaded).unwrap();
        let raw = std::fs::read_to_string(providers_path(&dir)).unwrap();
        #[cfg(windows)]
        {
            assert!(!raw.contains(secret), "re-saved file must not contain the plaintext key: {raw}");
            assert!(raw.contains(tea_config::secret::PROTECTED_PREFIX), "re-saved key must be DPAPI-protected: {raw}");
        }
        #[cfg(not(windows))]
        assert!(raw.contains(secret), "non-Windows keeps the key as-is (files are owner-private)");
        let reloaded = load_profiles(&dir);
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].api_key, secret, "the protected key round-trips after re-save");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_api_keys_are_not_protected_on_save() {
        let _lock = env_lock();
        let _env = SecretsEnv::clear();
        let dir = tmp("empty_key_save");
        upsert(&dir, &json!({"name": "NoKey", "base_url": "https://nokey.example/v1"})).unwrap();
        let raw = std::fs::read_to_string(providers_path(&dir)).unwrap();
        let doc: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(doc["profiles"][0]["api_key"], "");
        assert!(!raw.contains(tea_config::secret::PROTECTED_PREFIX), "empty keys stay empty: {raw}");
        let loaded = load_profiles(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].api_key, "");
        assert_eq!(loaded[0].public_view()["has_key"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undecryptable_protected_key_keeps_profile_with_missing_key() {
        let _lock = env_lock();
        let _env = SecretsEnv::clear();
        let dir = tmp("bad_protected_key");
        std::fs::create_dir_all(&dir).unwrap();
        let body =
            r#"{"version":1,"profiles":[{"id":"prv_bad","name":"Bad","kind":"openai","base_url":"https://bad.example/v1","api_key":"dpapi:v1:not-hex!"}]}"#;
        std::fs::write(providers_path(&dir), body).unwrap();
        let loaded = load_profiles(&dir);
        assert_eq!(loaded.len(), 1, "the profile stays even when its key cannot be decrypted");
        assert_eq!(loaded[0].id, "prv_bad");
        assert_eq!(loaded[0].api_key, "", "an undecryptable key is treated as missing");
        assert_eq!(loaded[0].public_view()["has_key"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plaintext_file_is_migrated_to_protected_on_load() {
        let _lock = env_lock();
        let _env = SecretsEnv::clear();
        let dir = tmp("load_migration");
        std::fs::create_dir_all(&dir).unwrap();
        let secret_a = "sk-plaintext-migrate-aaaaaaaa";
        let secret_b = "sk-plaintext-migrate-bbbbbbbb";
        let body = format!(
            r#"{{"version":1,"profiles":[
                {{"id":"prv_a","name":"A","kind":"openai","base_url":"https://a.example/v1","api_key":"{secret_a}"}},
                {{"id":"prv_b","name":"B","kind":"anthropic","base_url":"https://b.example/v1","api_key":"{secret_b}"}},
                {{"id":"prv_none","name":"NoKey","kind":"openai","base_url":"https://c.example/v1","api_key":""}}
            ]}}"#
        );
        std::fs::write(providers_path(&dir), &body).unwrap();

        let loaded = load_profiles_checked(&dir).unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].api_key, secret_a, "load still returns the plaintext key");
        assert_eq!(loaded[1].api_key, secret_b);
        assert_eq!(loaded[2].api_key, "");

        let raw = std::fs::read_to_string(providers_path(&dir)).unwrap();
        #[cfg(windows)]
        {
            assert!(!raw.contains(secret_a) && !raw.contains(secret_b), "plaintext keys must be gone after migration: {raw}");
            assert!(!raw.contains("plaintext-migrate"), "{raw}");
            assert!(raw.contains(tea_config::secret::PROTECTED_PREFIX), "migrated file must carry dpapi:v1: keys: {raw}");
            let doc: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(doc["version"], 1);
            assert!(doc["profiles"][0]["api_key"].as_str().unwrap().starts_with(tea_config::secret::PROTECTED_PREFIX));
            assert!(doc["profiles"][1]["api_key"].as_str().unwrap().starts_with(tea_config::secret::PROTECTED_PREFIX));
            assert_eq!(doc["profiles"][2]["api_key"], "", "empty keys stay empty");
            let prot = stored_key_protection(&dir);
            assert_eq!(prot.get("prv_a"), Some(&true));
            assert_eq!(prot.get("prv_b"), Some(&true));
            assert_eq!(prot.get("prv_none"), Some(&false));
        }
        #[cfg(not(windows))]
        {
            // protect_secret is a passthrough off Windows: the file is not rewritten on read.
            assert_eq!(raw, body);
            assert_eq!(stored_key_protection(&dir).get("prv_a"), Some(&false));
        }

        // Subsequent reads are stable and still return the plaintext keys.
        let again = load_profiles_checked(&dir).unwrap();
        assert_eq!(again, loaded);
        assert_eq!(std::fs::read_to_string(providers_path(&dir)).unwrap(), raw, "second load does not rewrite again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn env_tea_secrets_plaintext_disables_protection() {
        let _lock = env_lock();
        let env = SecretsEnv::clear();
        let dir = tmp("env_plaintext");
        let secret = "sk-env-plaintext-11112222";
        env.set(" Plaintext ");
        let (list, _) = upsert(&dir, &json!({"name": "Plain", "base_url": "https://plain.example/v1", "api_key": secret})).unwrap();
        let raw = std::fs::read_to_string(providers_path(&dir)).unwrap();
        assert!(raw.contains(secret), "TEA_SECRETS=plaintext stores the key as plaintext: {raw}");
        assert!(!raw.contains(tea_config::secret::PROTECTED_PREFIX), "no protection marker when disabled: {raw}");
        assert_eq!(stored_key_protection(&dir).get(&list[0].id), Some(&false));
        let loaded = load_profiles_checked(&dir).unwrap();
        assert_eq!(loaded[0].api_key, secret);

        // Invalid env value falls back to enabled default.
        env.set("banana");
        save_profiles(&dir, &loaded).unwrap();
        let raw = std::fs::read_to_string(providers_path(&dir)).unwrap();
        #[cfg(windows)]
        {
            assert!(!raw.contains(secret), "invalid TEA_SECRETS defaults to enabled: {raw}");
            assert!(raw.contains(tea_config::secret::PROTECTED_PREFIX), "{raw}");
        }
        #[cfg(not(windows))]
        let _ = raw;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_opt_out_skips_migration_and_writes_plaintext_until_env_overrides() {
        let _lock = env_lock();
        let env = SecretsEnv::clear();
        let dir = tmp("config_opt_out");
        std::fs::create_dir_all(&dir).unwrap();
        let secret = "sk-plaintext-opt-out-33334444";
        let body = format!(
            r#"{{"version":1,"profiles":[{{"id":"prv_opt","name":"OptOut","kind":"openai","base_url":"https://opt.example/v1","api_key":"{secret}"}}]}}"#
        );
        std::fs::write(providers_path(&dir), &body).unwrap();
        std::fs::write(tea_config::user_config_path(&dir), "encrypt_secrets = false\n").unwrap();

        // Migration is skipped when the policy is disabled in tea_config.toml.
        let loaded = load_profiles_checked(&dir).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].api_key, secret);
        assert_eq!(std::fs::read_to_string(providers_path(&dir)).unwrap(), body, "migration skipped when disabled by config");

        // Saving writes plaintext as-is (no protection, no prefix).
        save_profiles(&dir, &loaded).unwrap();
        let raw = std::fs::read_to_string(providers_path(&dir)).unwrap();
        assert!(raw.contains(secret), "key stored as plaintext when disabled: {raw}");
        assert!(!raw.contains(tea_config::secret::PROTECTED_PREFIX), "no protection marker when disabled: {raw}");

        // TEA_SECRETS=encrypt wins over the config opt-out.
        env.set("encrypt");
        save_profiles(&dir, &loaded).unwrap();
        let raw = std::fs::read_to_string(providers_path(&dir)).unwrap();
        #[cfg(windows)]
        {
            assert!(!raw.contains(secret), "env enable re-protects the key: {raw}");
            assert!(raw.contains(tea_config::secret::PROTECTED_PREFIX), "{raw}");
        }
        #[cfg(not(windows))]
        assert!(raw.contains(secret), "non-Windows protect_secret is a passthrough");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_policy_still_decrypts_protected_values_in_memory() {
        let _lock = env_lock();
        let env = SecretsEnv::clear();
        let dir = tmp("disabled_still_decrypts");
        let secret = "sk-already-protected-55556666";
        upsert(&dir, &json!({"name": "P", "base_url": "https://p.example/v1", "api_key": secret})).unwrap();
        #[cfg(windows)]
        {
            let before = std::fs::read_to_string(providers_path(&dir)).unwrap();
            assert!(before.contains(tea_config::secret::PROTECTED_PREFIX) && !before.contains(secret), "{before}");
        }

        env.set("plaintext");
        let loaded = load_profiles_checked(&dir).unwrap();
        assert_eq!(loaded[0].api_key, secret, "already-protected values still decrypt when disabled");
        save_profiles(&dir, &loaded).unwrap();
        let after = std::fs::read_to_string(providers_path(&dir)).unwrap();
        assert!(after.contains(secret), "saving while disabled writes plaintext as-is: {after}");
        assert!(!after.contains(tea_config::secret::PROTECTED_PREFIX), "{after}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plaintext_warning_helper_prints_once_per_latch() {
        let once = std::sync::Once::new();
        assert!(warn_plaintext_once(&once), "first call prints");
        assert!(!warn_plaintext_once(&once), "second call is suppressed");
        let another = std::sync::Once::new();
        assert!(warn_plaintext_once(&another), "a fresh latch prints again");
        assert!(PLAINTEXT_WARNING.contains("PLAINTEXT") && PLAINTEXT_WARNING.contains("encrypt_secrets = false"), "{PLAINTEXT_WARNING}");
    }

    #[test]
    fn stored_key_protection_reports_disk_state() {
        let _lock = env_lock();
        let _env = SecretsEnv::clear();
        let dir = tmp("stored_protection");
        assert!(stored_key_protection(&dir).is_empty(), "missing file yields an empty map");
        let (_, id) = upsert(&dir, &json!({"name": "P", "base_url": "https://p.example/v1", "api_key": "sk-protect-check-77778888"})).unwrap();
        let prot = stored_key_protection(&dir);
        #[cfg(windows)]
        assert_eq!(prot.get(&id), Some(&true), "saved key is DPAPI-protected on Windows");
        #[cfg(not(windows))]
        assert_eq!(prot.get(&id), Some(&false), "non-Windows keeps plaintext on disk");
        assert_eq!(prot.get("prv_missing"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
