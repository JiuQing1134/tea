//! Computer Use (CUA) user configuration (`<config dir>/cua_config.json`).
//!
//! The file is a small JSON document:
//!
//! ```json
//! {
//!   "schema": 1,
//!   "enabled": false,
//!   "allow_system_input": false,
//!   "app_grants": {
//!     "c:\\windows\\notepad.exe": {
//!       "stamp": "123456:1700000000",
//!       "decision": "allow",
//!       "app_name": "notepad",
//!       "granted_at": "unix:1700000000"
//!     }
//!   }
//! }
//! ```
//!
//! * `enabled` gates the `computer` / `computer_act` tools entirely (default
//!   `false`; a missing or corrupt file behaves like the default).
//! * `allow_system_input` additionally allows real mouse/keyboard injection
//!   (`use_system_input: true`); synthetic window messages never need it.
//! * `app_grants` records per-executable-path consent decisions keyed by the
//!   lowercase executable path (the CUA [`AppInfo::id`] form). `stamp` is the
//!   executable fingerprint (`"<size>:<mtime unix secs>"`); when the file on
//!   disk changes its stamp no longer matches and the user is asked again.
//!
//! [`AppInfo::id`]: https://docs.rs/tea-cua

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// File name of the Computer Use configuration inside the Tea config dir.
pub const CUA_CONFIG_FILE: &str = "cua_config.json";
/// Schema version written to new configuration files.
pub const CUA_CONFIG_SCHEMA: u32 = 1;

/// Computer Use settings + persisted per-application consent grants.
///
/// Missing fields in the JSON file fall back to `false` / an empty map, so an
/// older or minimal file still loads. Serialization always writes the
/// `"schema": 1` version field (unknown fields such as `schema` are ignored
/// when reading, so wire-compatible either way).
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct CuaConfig {
    /// Master switch for the `computer` / `computer_act` tools. Default `false`.
    pub enabled: bool,
    /// Allow actions with `use_system_input: true` (real `SendInput` mouse /
    /// keyboard injection). Default `false`.
    pub allow_system_input: bool,
    /// Persisted consent decisions keyed by lowercase executable path.
    pub app_grants: BTreeMap<String, AppGrant>,
}

impl Serialize for CuaConfig {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct CuaConfigFileRef<'a> {
            schema: u32,
            enabled: bool,
            allow_system_input: bool,
            app_grants: &'a BTreeMap<String, AppGrant>,
        }
        CuaConfigFileRef { schema: CUA_CONFIG_SCHEMA, enabled: self.enabled, allow_system_input: self.allow_system_input, app_grants: &self.app_grants }
            .serialize(serializer)
    }
}

/// One persisted consent decision for an application executable.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppGrant {
    /// Executable fingerprint `"<size>:<mtime unix secs>"` at consent time
    /// (`""` when the backend could not fingerprint the executable).
    pub stamp: String,
    /// `"allow"` or `"deny"` (lowercase).
    pub decision: String,
    /// Display name of the application (executable file stem).
    pub app_name: String,
    /// When the grant was recorded (`"unix:<secs>"`).
    pub granted_at: String,
}

/// Path of the Computer Use config file inside `config_dir`.
pub fn cua_config_path_in(config_dir: &Path) -> PathBuf {
    config_dir.join(CUA_CONFIG_FILE)
}

fn normalize_app_id(app_id: &str) -> String {
    app_id.trim().to_lowercase()
}

/// Load `<config_dir>/cua_config.json`.
///
/// A missing, empty or corrupt file yields [`CuaConfig::default()`] (disabled,
/// no grants, system input off). Loading never panics and never writes.
pub fn load_cua_config_in(config_dir: &Path) -> CuaConfig {
    let path = cua_config_path_in(config_dir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return CuaConfig::default();
    };
    if text.trim().is_empty() {
        return CuaConfig::default();
    }
    serde_json::from_str::<CuaConfig>(&text).unwrap_or_default()
}

/// Atomically write `<config_dir>/cua_config.json` (create dirs, write a
/// temporary file and rename it over the destination).
pub fn save_cua_config_in(config_dir: &Path, cfg: &CuaConfig) -> Result<(), String> {
    std::fs::create_dir_all(config_dir).map_err(|e| format!("create {}: {e}", config_dir.display()))?;
    let mut body = serde_json::to_vec_pretty(cfg).map_err(|e| format!("serialize cua config: {e}"))?;
    body.push(b'\n');
    let path = cua_config_path_in(config_dir);
    crate::write_private_atomic(&path, &body).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Change `<config_dir>/cua_config.json` on top of whatever it holds now, so a
/// setting or grant changed by another process in the meantime survives.
pub fn update_cua_config_in(config_dir: &Path, change: impl FnOnce(&mut CuaConfig)) -> Result<(), String> {
    let _lock = crate::ConfigLock::acquire(config_dir).map_err(|e| e.to_string())?;
    let mut cfg = load_cua_config_in(config_dir);
    change(&mut cfg);
    save_cua_config_in(config_dir, &cfg)
}

fn find_grant<'a>(cfg: &'a CuaConfig, app_id: &str) -> Option<&'a AppGrant> {
    let key = normalize_app_id(app_id);
    if let Some(grant) = cfg.app_grants.get(&key) {
        return Some(grant);
    }
    // Tolerate hand-edited files whose key case differs from the lookup.
    cfg.app_grants.iter().find(|(k, _)| normalize_app_id(k) == key).map(|(_, grant)| grant)
}

/// Whether a stored executable stamp still matches the current one.
///
/// A non-empty current stamp must equal the granted stamp; when the current
/// stamp is unknown (`""`) matching is skipped (the executable cannot be
/// fingerprinted, so there is nothing to compare).
fn stamp_matches(granted: &str, current: &str) -> bool {
    current.trim().is_empty() || granted == current
}

/// Effective persisted decision for `app_id` at executable fingerprint `stamp`.
///
/// * `Some(true)` — an `allow` grant exists and its stamp matches.
/// * `Some(false)` — a `deny` grant exists and its stamp matches.
/// * `None` — no grant, an unknown decision, or the executable changed
///   (stamp mismatch): the caller must ask the user again.
pub fn effective_grant(cfg: &CuaConfig, app_id: &str, stamp: &str) -> Option<bool> {
    let grant = find_grant(cfg, app_id)?;
    if !stamp_matches(&grant.stamp, stamp) {
        return None;
    }
    match grant.decision.trim().to_ascii_lowercase().as_str() {
        "allow" => Some(true),
        "deny" => Some(false),
        _ => None,
    }
}

fn now_string() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("unix:{secs}")
}

/// Record a consent decision (`"allow"` or `"deny"`) for `app_id`.
///
/// The key is normalised to lowercase; `granted_at` is stamped with the
/// current time (`"unix:<secs>"`). Callers persist the config with
/// [`update_cua_config_in`].
pub fn grant_app(cfg: &mut CuaConfig, app_id: &str, app_name: &str, stamp: &str, decision: &str) {
    let key = normalize_app_id(app_id);
    if key.is_empty() {
        return;
    }
    cfg.app_grants.insert(
        key,
        AppGrant { stamp: stamp.to_string(), decision: decision.trim().to_ascii_lowercase(), app_name: app_name.to_string(), granted_at: now_string() },
    );
}

/// Remove every grant for `app_id` (case-insensitive). Returns `true` when a
/// grant was removed.
pub fn revoke_app(cfg: &mut CuaConfig, app_id: &str) -> bool {
    let key = normalize_app_id(app_id);
    let before = cfg.app_grants.len();
    cfg.app_grants.remove(&key);
    if cfg.app_grants.len() == before && !key.is_empty() {
        let stale: Vec<String> = cfg.app_grants.keys().filter(|k| normalize_app_id(k) == key).cloned().collect();
        for k in stale {
            cfg.app_grants.remove(&k);
        }
    }
    cfg.app_grants.len() < before
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_config_cua_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn missing_file_loads_default_disabled_config() {
        let dir = tmp("missing");
        assert!(!dir.exists(), "config dir may not exist yet");
        let cfg = load_cua_config_in(&dir);
        assert_eq!(cfg, CuaConfig::default());
        assert!(!cfg.enabled);
        assert!(!cfg.allow_system_input);
        assert!(cfg.app_grants.is_empty());
        assert_eq!(cua_config_path_in(&dir), dir.join("cua_config.json"));
    }

    #[test]
    fn corrupt_json_and_empty_file_load_default() {
        let dir = tmp("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(cua_config_path_in(&dir), "{ this is not json").unwrap();
        let cfg = load_cua_config_in(&dir);
        assert_eq!(cfg, CuaConfig::default());
        assert!(!cfg.enabled);
        std::fs::write(cua_config_path_in(&dir), "").unwrap();
        assert_eq!(load_cua_config_in(&dir), CuaConfig::default());
        // Wrong JSON type for a known field is also "corrupt".
        std::fs::write(cua_config_path_in(&dir), r#"{"enabled": "yes"}"#).unwrap();
        assert_eq!(load_cua_config_in(&dir), CuaConfig::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_json_uses_serde_defaults() {
        let dir = tmp("partial");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(cua_config_path_in(&dir), r#"{"enabled": true}"#).unwrap();
        let cfg = load_cua_config_in(&dir);
        assert!(cfg.enabled);
        assert!(!cfg.allow_system_input);
        assert!(cfg.app_grants.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_load_roundtrip_writes_schema_and_normalises_keys() {
        let dir = tmp("roundtrip").join("nested").join("cfg");
        let mut cfg = CuaConfig { enabled: true, allow_system_input: true, app_grants: BTreeMap::new() };
        grant_app(&mut cfg, "C:\\Windows\\Notepad.EXE", "notepad", "123:1700000000", "allow");
        save_cua_config_in(&dir, &cfg).unwrap();
        assert!(cua_config_path_in(&dir).is_file());

        let raw = std::fs::read_to_string(cua_config_path_in(&dir)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["schema"], 1);
        assert_eq!(value["enabled"], true);
        assert_eq!(value["allow_system_input"], true);
        let key = "c:\\windows\\notepad.exe";
        assert_eq!(value["app_grants"][key]["stamp"], "123:1700000000");
        assert_eq!(value["app_grants"][key]["decision"], "allow");
        assert_eq!(value["app_grants"][key]["app_name"], "notepad");
        assert!(value["app_grants"][key]["granted_at"].as_str().unwrap().starts_with("unix:"));

        let loaded = load_cua_config_in(&dir);
        assert_eq!(loaded, cfg);
        assert_eq!(loaded.app_grants.len(), 1);
        assert_eq!(loaded.app_grants[key].decision, "allow");

        // Direct serde serialization also carries the schema version and
        // round-trips through `CuaConfig` (unknown `schema` is ignored on read).
        let wire = serde_json::to_value(&cfg).unwrap();
        assert_eq!(wire["schema"], 1);
        assert_eq!(wire["enabled"], true);
        assert_eq!(serde_json::from_value::<CuaConfig>(wire).unwrap(), cfg);

        // Saving again with a changed flag overwrites atomically.
        let mut cfg2 = loaded.clone();
        cfg2.enabled = false;
        save_cua_config_in(&dir, &cfg2).unwrap();
        assert_eq!(load_cua_config_in(&dir), cfg2);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn effective_grant_matches_stamp_and_handles_deny_and_changes() {
        let mut cfg = CuaConfig::default();
        assert_eq!(effective_grant(&cfg, "c:\\apps\\demo.exe", "10:20"), None);

        grant_app(&mut cfg, "C:\\Apps\\Demo.EXE", "demo", "10:20", "allow");
        // Case-insensitive lookup, matching stamp.
        assert_eq!(effective_grant(&cfg, "c:\\apps\\demo.exe", "10:20"), Some(true));
        assert_eq!(effective_grant(&cfg, "C:\\APPS\\DEMO.EXE", "10:20"), Some(true));
        // Executable changed -> re-consent.
        assert_eq!(effective_grant(&cfg, "c:\\apps\\demo.exe", "10:21"), None);
        assert_eq!(effective_grant(&cfg, "c:\\apps\\demo.exe", "999:20"), None);
        // Unknown current stamp (cannot fingerprint): grant still applies.
        assert_eq!(effective_grant(&cfg, "c:\\apps\\demo.exe", ""), Some(true));
        // A grant without a stamp does not cover a now-known executable stamp.
        grant_app(&mut cfg, "c:\\apps\\unknown.exe", "unknown", "", "allow");
        assert_eq!(effective_grant(&cfg, "c:\\apps\\unknown.exe", ""), Some(true));
        assert_eq!(effective_grant(&cfg, "c:\\apps\\unknown.exe", "1:2"), None);

        // Deny grants.
        grant_app(&mut cfg, "c:\\apps\\bad.exe", "bad", "5:6", "deny");
        assert_eq!(effective_grant(&cfg, "c:\\apps\\bad.exe", "5:6"), Some(false));
        assert_eq!(effective_grant(&cfg, "c:\\apps\\bad.exe", "5:7"), None);
        // Unknown decisions are ignored.
        grant_app(&mut cfg, "c:\\apps\\weird.exe", "weird", "1:1", "maybe");
        assert_eq!(effective_grant(&cfg, "c:\\apps\\weird.exe", "1:1"), None);
    }

    #[test]
    fn grant_and_revoke() {
        let mut cfg = CuaConfig::default();
        grant_app(&mut cfg, "  C:\\Apps\\Demo.exe ", "demo", "1:2", "ALLOW");
        assert_eq!(cfg.app_grants.len(), 1);
        let key = "c:\\apps\\demo.exe";
        let grant = &cfg.app_grants[key];
        assert_eq!(grant.decision, "allow");
        assert_eq!(grant.app_name, "demo");
        assert_eq!(grant.stamp, "1:2");
        assert!(!grant.granted_at.is_empty());

        // Revoking is case-insensitive and reports whether something was removed.
        assert!(revoke_app(&mut cfg, "C:\\APPS\\DEMO.EXE"));
        assert!(cfg.app_grants.is_empty());
        assert!(!revoke_app(&mut cfg, "c:\\apps\\demo.exe"));

        // Empty app ids are never stored.
        grant_app(&mut cfg, "   ", "nobody", "0:0", "allow");
        assert!(cfg.app_grants.is_empty());

        // Hand-edited uppercase key is still revoked by the lowercase lookup.
        cfg.app_grants.insert(
            "C:\\Legacy\\Old.EXE".to_string(),
            AppGrant { stamp: "9:9".into(), decision: "allow".into(), app_name: "old".into(), granted_at: "unix:1".into() },
        );
        assert_eq!(effective_grant(&cfg, "c:\\legacy\\old.exe", "9:9"), Some(true));
        assert!(revoke_app(&mut cfg, "c:\\legacy\\old.exe"));
        assert!(cfg.app_grants.is_empty());
    }
}
