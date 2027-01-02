//! Saving one provider profile must not change what else is in the file.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tea_host::providers;

struct Config(PathBuf);

impl Drop for Config {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Config {
    fn new(name: &str, file: Value) -> Self {
        let dir = std::env::temp_dir().join(format!("tea_provider_store_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(providers::providers_path(&dir), file.to_string()).unwrap();
        Self(dir)
    }

    fn file(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(providers::providers_path(&self.0)).unwrap()).unwrap()
    }

    fn entry(&self, name: &str) -> Value {
        self.file()["profiles"].as_array().unwrap().iter().find(|p| p["name"] == name).cloned().unwrap_or_default()
    }
}

fn add(dir: &Path, name: &str) -> String {
    let draft = json!({"name": name, "kind": "openai", "base_url": "https://api.example.org/v1", "api_key": "sk-fake-0000"});
    providers::upsert(dir, &draft).unwrap().1
}

/// Encrypted by another Windows account, or on another computer.
const FOREIGN_KEY: &str = "dpapi:v1:00112233445566778899aabbccddeeff";

#[test]
fn a_key_that_cannot_be_decrypted_stays_until_it_is_replaced() {
    let work = json!({"id": "prv_work", "name": "Work", "kind": "openai", "base_url": "https://api.example.com/v1", "api_key": FOREIGN_KEY});
    let config = Config::new("foreign_key", json!({"version": 1, "profiles": [work]}));
    let home = add(&config.0, "Home");
    assert_eq!(config.entry("Work"), work);
    // Edit the profile itself, without a new key.
    let mut draft = json!({"id": "prv_work", "name": "Office", "kind": "openai", "base_url": "https://api.example.com/v1"});
    providers::upsert(&config.0, &draft).unwrap();
    assert_eq!(config.entry("Office")["api_key"], FOREIGN_KEY);
    providers::delete(&config.0, &home).unwrap();
    assert_eq!(config.entry("Office")["api_key"], FOREIGN_KEY);

    draft["api_key"] = json!("sk-fake-1111");
    let (profiles, _) = providers::upsert(&config.0, &draft).unwrap();
    assert_eq!(profiles[0].api_key, "sk-fake-1111");
    assert_ne!(config.entry("Office")["api_key"], FOREIGN_KEY);
}

#[test]
fn what_a_newer_version_has_written_stays() {
    let newer = json!({"id": "prv_new", "name": "Newer", "models": {"default": "m"}, "api_key": ""});
    let known = json!({"id": "prv_a", "name": "Known", "kind": "openai", "base_url": "https://api.example.com/v1", "api_key": "", "region": "eu"});
    let config = Config::new("newer", json!({"version": 2, "profiles": [newer, known], "order": ["prv_a"]}));
    let id = add(&config.0, "Home");
    providers::upsert(&config.0, &json!({"id": "prv_a", "name": "Known", "base_url": "https://api.example.net/v1"})).unwrap();
    providers::delete(&config.0, &id).unwrap();
    assert_eq!(config.entry("Newer"), newer);
    let known = config.entry("Known");
    assert_eq!((&known["region"], &known["base_url"]), (&json!("eu"), &json!("https://api.example.net/v1")));
    assert_eq!((&config.file()["version"], &config.file()["order"]), (&json!(2), &json!(["prv_a"])));
}

#[test]
fn a_file_with_another_structure_is_not_replaced() {
    let file = json!({"version": 3, "profiles": {"prv_a": {"name": "Work"}}});
    let config = Config::new("structure", file.clone());
    let error = providers::upsert(&config.0, &json!({"name": "Home", "base_url": "https://api.example.org/v1"})).unwrap_err();
    assert!(error.contains("not a list"), "{error}");
    assert_eq!(config.file(), file);
}

#[test]
fn profiles_saved_at_the_same_time_are_all_kept() {
    let config = Config::new("parallel", json!({"profiles": []}));
    std::thread::scope(|scope| {
        for i in 0..8 {
            let dir = &config.0;
            scope.spawn(move || add(dir, &format!("Provider {i}")));
        }
    });
    assert_eq!(providers::load_profiles(&config.0).len(), 8);
}
