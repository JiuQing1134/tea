//! `providers_config.json` as it lies on disk.
//!
//! It can contain things that this process cannot read: a key encrypted by
//! another Windows account, or an entry from a newer version. Saving a profile
//! writes those back as they are and replaces only what has changed.

use crate::providers::{legacy_providers_path, normalize_auth, normalize_kind, providers_path, warn_plaintext_storage, ProviderProfile};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tea_config::secret::{is_protected, protect_secret, unprotect_secret};

pub(crate) struct Store {
    config_dir: PathBuf,
    /// Everything in the file except the profiles.
    rest: Map<String, Value>,
    entries: Vec<Value>,
    /// Read from the file with the old name.
    pub legacy: bool,
}

impl Store {
    /// Whoever wants to write has to hold the `ConfigLock` from here on.
    pub fn read(config_dir: &Path) -> Result<Self, String> {
        let mut store = Self { config_dir: config_dir.to_path_buf(), rest: Map::new(), entries: Vec::new(), legacy: false };
        let (new, old) = (providers_path(config_dir), legacy_providers_path(config_dir));
        store.legacy = !new.is_file() && old.is_file();
        let path = if store.legacy { old } else { new };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(store),
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };
        let invalid = |reason: &str| format!("invalid provider file {}: {reason}", path.display());
        match serde_json::from_str(&text).map_err(|e| invalid(&e.to_string()))? {
            Value::Array(entries) => store.entries = entries,
            Value::Object(mut rest) => {
                match rest.remove("profiles") {
                    Some(Value::Array(entries)) => store.entries = entries,
                    Some(_) => return Err(invalid("`profiles` is not a list")),
                    None => {}
                }
                store.rest = rest;
            }
            _ => return Err(invalid("it does not contain profiles")),
        }
        Ok(store)
    }

    /// The profiles with their keys, and a message for everything that cannot
    /// be read. A key that cannot be decrypted counts as missing.
    pub fn profiles(&self) -> (Vec<ProviderProfile>, Vec<String>) {
        let mut problems = Vec::new();
        let mut profiles = Vec::new();
        for entry in &self.entries {
            let mut profile = match ProviderProfile::deserialize(entry) {
                Ok(profile) if !profile.id.trim().is_empty() && !profile.name.trim().is_empty() => profile,
                Ok(_) => continue,
                Err(e) => {
                    problems.push(format!("provider profile {} cannot be read and is ignored: {e}", entry["name"]));
                    continue;
                }
            };
            match unprotect_secret(&profile.api_key) {
                Ok(key) => profile.api_key = key,
                Err(e) => {
                    problems.push(format!("provider profile `{}` has an unreadable protected api_key ({e}); treating the key as missing", profile.id));
                    profile.api_key.clear();
                }
            }
            profile.kind = normalize_kind(&profile.kind).unwrap_or_else(|_| "openai".to_string());
            profile.auth = normalize_auth(&profile.kind, &profile.auth);
            profiles.push(profile);
        }
        (profiles, problems)
    }

    /// Add the profile, or replace the one with its id. An existing profile
    /// keeps its stored key when the new one is empty.
    pub fn put(&mut self, profile: &ProviderProfile) -> Result<(), String> {
        let Value::Object(mut fields) = serde_json::to_value(profile).map_err(|e| e.to_string())? else {
            return Err("a provider profile has to be an object".to_string());
        };
        match self.entries.iter_mut().filter(|entry| entry["id"] == *profile.id).find_map(Value::as_object_mut) {
            Some(entry) => {
                if profile.api_key.is_empty() {
                    fields.remove("api_key");
                }
                entry.extend(fields);
            }
            None => self.entries.push(Value::Object(fields)),
        }
        Ok(())
    }

    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.entries.retain(|entry| entry["id"].as_str().is_none_or(&keep));
    }

    /// Encrypt the keys that are still plain text. Returns whether that has
    /// changed anything; only Windows has encryption.
    pub fn protect_keys(&mut self) -> Result<bool, String> {
        self.rewrite_keys(|key| if is_protected(key) { Ok(key.to_string()) } else { protect_secret(key) })
    }

    fn rewrite_keys(&mut self, rewrite: impl Fn(&str) -> Result<String, String>) -> Result<bool, String> {
        let mut changed = false;
        for entry in &mut self.entries {
            let Some(key) = entry["api_key"].as_str() else { continue };
            let wanted = rewrite(key).map_err(|e| format!("cannot protect api_key for provider profile {}: {e}", entry["id"]))?;
            if wanted != key {
                entry["api_key"] = json!(wanted);
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Write the file, with the keys encrypted unless the user has opted out.
    /// When encryption fails nothing is written.
    pub fn write(&mut self) -> Result<(), String> {
        if tea_config::secrets_encryption_enabled(&self.config_dir) {
            self.protect_keys()?;
        } else {
            warn_plaintext_storage();
            self.rewrite_keys(|key| Ok(unprotect_secret(key).unwrap_or_else(|_| key.to_string())))?;
        }
        let mut doc = self.rest.clone();
        doc.entry("version").or_insert(json!(1));
        doc.insert("profiles".to_string(), Value::Array(self.entries.clone()));
        let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
        let path = providers_path(&self.config_dir);
        tea_config::write_private_atomic(&path, text.as_bytes()).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// Profile id -> whether its key is encrypted on disk.
    pub fn key_protection(&self) -> BTreeMap<String, bool> {
        let id = |entry: &Value| entry["id"].as_str().map(str::trim).filter(|id| !id.is_empty()).map(str::to_string);
        self.entries.iter().filter_map(|entry| Some((id(entry)?, is_protected(entry["api_key"].as_str().unwrap_or(""))))).collect()
    }
}
