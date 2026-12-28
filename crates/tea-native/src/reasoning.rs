//! Reasoning-effort choices and labels for the native desktop app.
//!
//! Providers do not share one fixed set of effort tiers: some expose only
//! `low`/`high`/`max`, some `low`/`medium`/`high`/`xhigh`, and others custom levels such as
//! `ultrahigh`. The model picker and the settings hub therefore derive their ComboBox
//! entries from per-model metadata discovered in the local Codex model catalogs (read-only,
//! never the network) and fall back to a comprehensive built-in list when the selected
//! model is unknown.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::Value;

use crate::app::NativeApp;

/// Levels always offered (after `Default` and `Off`) when the selected model has no
/// catalog metadata.
pub const FALLBACK_LEVELS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max", "ultra", "ultrahigh"];

/// Normalize a model id for catalog matching: trim, lowercase and drop a trailing
/// `[...]` variant suffix (e.g. `deepseek/deepseek-v4.1-flash[1m]` becomes
/// `deepseek/deepseek-v4.1-flash`).
fn normalize_model_id(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    if s.ends_with(']') {
        if let Some(open) = s.rfind('[') {
            s.truncate(open);
        }
    }
    s.trim().to_string()
}

fn last_segment(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

/// Parse a model catalog JSON document into `(slug, levels)` pairs. Accepts a top-level
/// array, or an object carrying a `models` (Codex) or `data` array. Malformed entries and
/// duplicates are skipped; levels are lowercased, trimmed, deduped and kept in order.
pub fn parse_catalog_json(json: &str) -> Vec<(String, Vec<String>)> {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let entries = match &root {
        Value::Array(items) => items.as_slice(),
        Value::Object(obj) => match obj.get("models").or_else(|| obj.get("data")) {
            Some(Value::Array(items)) => items.as_slice(),
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for entry in entries {
        let Value::Object(obj) = entry else { continue };
        let slug = ["slug", "id", "name"].iter().filter_map(|key| obj.get(*key).and_then(Value::as_str)).map(normalize_model_id).find(|s| !s.is_empty());
        let Some(slug) = slug else { continue };
        if out.iter().any(|(existing, _)| existing == &slug) {
            continue;
        }
        let mut levels = Vec::new();
        for key in ["supported_reasoning_levels", "reasoning_levels", "supported_efforts"] {
            if let Some(value) = obj.get(key) {
                levels = parse_levels(value);
                if !levels.is_empty() {
                    break;
                }
            }
        }
        if levels.is_empty() {
            continue;
        }
        out.push((slug, levels));
    }
    out
}

fn parse_levels(value: &Value) -> Vec<String> {
    let Some(items) = value.as_array() else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let raw = match item {
            Value::String(s) => s.as_str(),
            Value::Object(obj) => match obj.get("effort").and_then(Value::as_str) {
                Some(s) => s,
                None => continue,
            },
            _ => continue,
        };
        let level = raw.trim().to_ascii_lowercase();
        if !level.is_empty() && !out.contains(&level) {
            out.push(level);
        }
    }
    out
}

/// Look up the catalog levels for `model`. First tries an exact slug match, then compares
/// the last `/`-separated path segment so `claude-fable-5-2` matches
/// `anthropic/claude-fable-5-2` and vice versa. Returns `None` for unknown models (or
/// entries without levels) so the caller can fall back to [`FALLBACK_LEVELS`].
pub fn model_levels_in(catalog: &[(String, Vec<String>)], model: &str) -> Option<Vec<String>> {
    let key = normalize_model_id(model);
    if key.is_empty() {
        return None;
    }
    for (slug, levels) in catalog {
        if !levels.is_empty() && normalize_model_id(slug) == key {
            return Some(levels.clone());
        }
    }
    let key_tail = last_segment(&key);
    if key_tail.is_empty() {
        return None;
    }
    for (slug, levels) in catalog {
        if !levels.is_empty() && last_segment(&normalize_model_id(slug)) == key_tail {
            return Some(levels.clone());
        }
    }
    None
}

fn default_codex_home() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("USERPROFILE");
    #[cfg(not(windows))]
    let base = std::env::var_os("HOME");
    base.filter(|v| !v.is_empty()).map(|v| PathBuf::from(v).join(".codex"))
}

fn codex_home() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("CODEX_HOME") {
        if !v.is_empty() {
            return Some(PathBuf::from(v));
        }
    }
    default_codex_home()
}

/// Extract the `model_catalog_json` path from a Codex `config.toml` with a simple line
/// parse (no TOML dependency). Single-quoted TOML literal strings keep Windows
/// backslashes raw, so backslashes are intentionally not unescaped.
fn catalog_path_from_config(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("model_catalog_json") else { continue };
        let Some((key, value)) = rest.split_once('=') else { continue };
        if !key.trim().is_empty() {
            continue;
        }
        let value = value.trim();
        let quoted = value.len() >= 2 && ((value.starts_with('\'') && value.ends_with('\'')) || (value.starts_with('"') && value.ends_with('"')));
        let unquoted = if quoted { &value[1..value.len() - 1] } else { value }.trim();
        if !unquoted.is_empty() {
            return Some(unquoted.to_string());
        }
    }
    None
}

fn candidate_catalog_files(home: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut add = |path: PathBuf| {
        let key = if cfg!(windows) { path.to_string_lossy().to_ascii_lowercase() } else { path.to_string_lossy().into_owned() };
        if seen.insert(key) {
            files.push(path);
        }
    };
    if let Ok(text) = std::fs::read_to_string(home.join("config.toml")) {
        if let Some(raw) = catalog_path_from_config(&text) {
            let path = PathBuf::from(raw);
            add(if path.is_relative() { home.join(path) } else { path });
        }
    }
    for name in ["commandcode-models.json", "models_cache.json", "models.json"] {
        add(home.join(name));
    }
    files
}

fn load_catalog_files(files: &[PathBuf]) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(file) else { continue };
        for (slug, levels) in parse_catalog_json(&text) {
            if seen.insert(slug.clone()) {
                out.push((slug, levels));
            }
        }
    }
    out
}

/// Cheap file fingerprint for cache invalidation: (byte length, mtime nanoseconds).
fn catalog_file_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
    Some((meta.len(), mtime))
}

/// Cached model catalog that re-validates the candidate files' stamps on each query. A
/// catalog created or edited while Tea stays open (or a config that pointed at a
/// missing file at startup) is picked up without restarting the app.
#[derive(Default)]
struct CatalogStore {
    key: Vec<(String, Option<(u64, u128)>)>,
    entries: Arc<Vec<(String, Vec<String>)>>,
}

impl CatalogStore {
    fn refresh(&mut self, home: &Path) -> Arc<Vec<(String, Vec<String>)>> {
        let files = candidate_catalog_files(home);
        let key: Vec<(String, Option<(u64, u128)>)> = files.iter().map(|p| (p.to_string_lossy().into_owned(), catalog_file_stamp(p))).collect();
        if self.key == key {
            return Arc::clone(&self.entries);
        }
        let entries = Arc::new(load_catalog_files(&files));
        self.key = key;
        self.entries = Arc::clone(&entries);
        entries
    }
}

/// Process-wide cached catalog, refreshed whenever the candidate files change.
fn catalog() -> Arc<Vec<(String, Vec<String>)>> {
    let Some(home) = codex_home() else { return Arc::new(Vec::new()) };
    static STORE: OnceLock<Mutex<CatalogStore>> = OnceLock::new();
    let mut store = STORE.get_or_init(|| Mutex::new(CatalogStore::default())).lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    store.refresh(&home)
}

fn push_level(out: &mut Vec<String>, raw: &str) {
    if let Ok(Some(level)) = tea_config::normalize_reasoning_effort(raw) {
        if !out.contains(&level) {
            out.push(level);
        }
    }
}

/// Choices for the reasoning-effort ComboBox using an explicit catalog: always `""`
/// (Default) then `"off"`, then the catalog levels for `model` or [`FALLBACK_LEVELS`].
/// A persisted `current` level that is missing from the list is appended so it stays
/// visible and selectable.
pub fn effort_choices_with_catalog(current: &str, model: &str, catalog: &[(String, Vec<String>)]) -> Vec<String> {
    let mut out: Vec<String> = vec![String::new()];
    push_level(&mut out, "off");
    match model_levels_in(catalog, model) {
        Some(levels) => {
            for level in &levels {
                push_level(&mut out, level);
            }
        }
        None => {
            for level in FALLBACK_LEVELS {
                push_level(&mut out, level);
            }
        }
    }
    if let Ok(Some(current)) = tea_config::normalize_reasoning_effort(current) {
        if !out.contains(&current) {
            out.push(current);
        }
    }
    out
}

/// Runtime wrapper over [`effort_choices_with_catalog`] using the cached local catalog.
pub fn effort_choices(current: &str, model: &str) -> Vec<String> {
    let catalog = catalog();
    effort_choices_with_catalog(current, model, &catalog)
}

/// Display label for an effort level. Always English lowercase tokens (`low`, `high`,
/// `max`, ...) regardless of UI language, so the reasoning tiers stay recognizable and
/// match the values sent to providers. The empty "use provider default" entry shows as
/// `default`.
pub fn effort_label(level: &str) -> String {
    let normalized = level.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        "default".to_string()
    } else {
        normalized
    }
}

/// The model id the reasoning-effort choices target (mirrors the chat model picker).
pub fn current_model(app: &NativeApp) -> String {
    crate::ui::chat::selected_model_name(app)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMANDCODE_FIXTURE: &str = r#"{
      "models": [
        {
          "slug": "deepseek/deepseek-v4.1-flash",
          "display_name": "DeepSeek V4.1 Flash",
          "supported_reasoning_levels": [
            {"effort": "low", "description": "Fast responses with lighter reasoning"},
            {"effort": "high", "description": "Greater reasoning depth for complex problems"},
            {"effort": "max", "description": "Maximum reasoning effort"}
          ]
        },
        {
          "slug": "gpt-6.3-astra",
          "supported_reasoning_levels": [
            {"effort": "low"}, {"effort": "medium"}, {"effort": "high"}, {"effort": "xhigh"}, {"effort": "max"}
          ]
        },
        {
          "slug": "anthropic/claude-fable-5-2",
          "reasoning_levels": [" Low ", "high", "high", "none"]
        },
        {"slug": "broken"},
        "not an object",
        {"slug": "   "}
      ]
    }"#;

    #[test]
    fn parses_commandcode_catalog_and_tolerates_variants() {
        let catalog = parse_catalog_json(COMMANDCODE_FIXTURE);
        assert_eq!(
            catalog,
            vec![
                ("deepseek/deepseek-v4.1-flash".to_string(), vec!["low".to_string(), "high".to_string(), "max".to_string()]),
                ("gpt-6.3-astra".to_string(), vec!["low".to_string(), "medium".to_string(), "high".to_string(), "xhigh".to_string(), "max".to_string()]),
                ("anthropic/claude-fable-5-2".to_string(), vec!["low".to_string(), "high".to_string(), "none".to_string()]),
            ],
            "malformed entries are skipped and duplicate levels collapse"
        );

        // Top-level array with bare-string levels and an `id` slug.
        let arr = parse_catalog_json(r#"[{"id":"vendor/Model-X[1m]","supported_efforts":["Low","HIGH","low"]}]"#);
        assert_eq!(arr, vec![("vendor/model-x".to_string(), vec!["low".to_string(), "high".to_string()])]);

        // `data` wrapper.
        let data = parse_catalog_json(r#"{"data":[{"name":"n1","reasoning_levels":["medium"]}]}"#);
        assert_eq!(data, vec![("n1".to_string(), vec!["medium".to_string()])]);

        // Invalid or structurally unexpected JSON yields an empty catalog.
        assert!(parse_catalog_json("{broken").is_empty());
        assert!(parse_catalog_json("42").is_empty());
        assert!(parse_catalog_json(r#"{"other":[]}"#).is_empty());
    }

    #[test]
    fn matches_exact_suffix_and_vendor_segments() {
        let catalog = parse_catalog_json(COMMANDCODE_FIXTURE);
        let deepseek = Some(vec!["low".to_string(), "high".to_string(), "max".to_string()]);
        assert_eq!(model_levels_in(&catalog, "deepseek/deepseek-v4.1-flash"), deepseek);
        assert_eq!(model_levels_in(&catalog, "DeepSeek/DeepSeek-V4.1-Flash [1m]"), deepseek);
        assert_eq!(model_levels_in(&catalog, "deepseek-v4.1-flash"), deepseek, "bare model id matches a vendor slug");
        assert_eq!(model_levels_in(&catalog, "deepseek/deepseek-v4.1-flash[1m]"), deepseek);
        assert_eq!(model_levels_in(&catalog, "claude-fable-5-2"), Some(vec!["low".to_string(), "high".to_string(), "none".to_string()]));
        assert_eq!(model_levels_in(&catalog, "anthropic/claude-fable-5-2"), Some(vec!["low".to_string(), "high".to_string(), "none".to_string()]));
        assert_eq!(
            model_levels_in(&catalog, "gpt-6.3-astra"),
            Some(vec!["low".to_string(), "medium".to_string(), "high".to_string(), "xhigh".to_string(), "max".to_string()])
        );
        assert_eq!(model_levels_in(&catalog, "unit-test-model-x"), None);
        assert_eq!(model_levels_in(&catalog, "broken"), None);
        assert_eq!(model_levels_in(&catalog, ""), None);
    }

    #[test]
    fn effort_choices_follow_catalog_with_fallback_and_custom_current() {
        let catalog = parse_catalog_json(COMMANDCODE_FIXTURE);

        // Catalog match: exactly Default, Off + the model's live levels (no medium/xhigh).
        let live = effort_choices_with_catalog("", "deepseek/deepseek-v4.1-flash[1m]", &catalog);
        assert_eq!(live, vec!["", "off", "low", "high", "max"]);

        // A catalog entry listing `none` collapses into the existing `off` entry.
        let claude = effort_choices_with_catalog("", "claude-fable-5-2", &catalog);
        assert_eq!(claude, vec!["", "off", "low", "high"]);

        // Unknown model: Default, Off + the full fallback list.
        let fallback = effort_choices_with_catalog("", "unit-test-model-x", &catalog);
        assert_eq!(fallback, vec!["", "off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "ultrahigh"]);
        for level in FALLBACK_LEVELS {
            assert!(fallback.iter().any(|c| c == level), "fallback list contains {level}");
        }

        // A persisted level the catalog does not list stays visible at the end.
        let custom = effort_choices_with_catalog("xhigh", "deepseek/deepseek-v4.1-flash", &catalog);
        assert_eq!(custom, vec!["", "off", "low", "high", "max", "xhigh"]);
        let fully_custom = effort_choices_with_catalog("Tier2", "deepseek/deepseek-v4.1-flash", &catalog);
        assert_eq!(fully_custom, vec!["", "off", "low", "high", "max", "tier2"]);

        // Known or aliased current values are not duplicated.
        let known = effort_choices_with_catalog("high", "deepseek/deepseek-v4.1-flash", &catalog);
        assert_eq!(known, live);
        let none_alias = effort_choices_with_catalog("none", "deepseek/deepseek-v4.1-flash", &catalog);
        assert_eq!(none_alias, live);
    }

    #[test]
    fn labels_cover_standard_and_custom_levels() {
        // Standard tiers always show their English lowercase token, independent of UI language.
        for level in ["off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "ultrahigh"] {
            assert_eq!(effort_label(level), level, "label for {level}");
        }
        // Default entry and whitespace/case variants normalize to lowercase tokens.
        assert_eq!(effort_label(""), "default");
        assert_eq!(effort_label("  MAX "), "max");
        // Custom tokens keep their lowercase spelling, trimmed.
        assert_eq!(effort_label("tier2"), "tier2");
        assert_eq!(effort_label(" Very-High "), "very-high");
    }

    #[test]
    fn catalog_path_from_config_reads_quoted_values() {
        let toml = "# comment\nmodel = \"gpt\"\nmodel_catalog_json = 'C:\\Users\\me\\.codex\\commandcode-models.json'\n";
        assert_eq!(catalog_path_from_config(toml).as_deref(), Some("C:\\Users\\me\\.codex\\commandcode-models.json"));
        let double = "  model_catalog_json = \"/tmp/models.json\"\n";
        assert_eq!(catalog_path_from_config(double).as_deref(), Some("/tmp/models.json"));
        // Unrelated keys and empty values are ignored.
        let unrelated = "model_catalog_json_extra = 'nope.json'\nmodel_catalog_json = ''\n";
        assert_eq!(catalog_path_from_config(unrelated), None);
        assert_eq!(catalog_path_from_config("model = \"gpt\"\n"), None);
    }

    #[test]
    fn candidate_files_follow_config_then_known_names() {
        let dir = std::env::temp_dir().join(format!("tea_reasoning_catalog_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let custom = dir.join("custom-models.json");
        std::fs::write(dir.join("config.toml"), format!("model_catalog_json = '{}'\n", custom.display())).unwrap();
        let files = candidate_catalog_files(&dir);
        let expected: Vec<PathBuf> = vec![custom, dir.join("commandcode-models.json"), dir.join("models_cache.json"), dir.join("models.json")];
        let same = |a: &Path, b: &Path| {
            if cfg!(windows) {
                a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
            } else {
                a == b
            }
        };
        assert_eq!(files.len(), expected.len());
        for (got, want) in files.iter().zip(expected.iter()) {
            assert!(same(got, want), "expected {want:?}, got {got:?}");
        }
        // A config pointing at one of the default names does not duplicate it.
        std::fs::write(dir.join("config.toml"), format!("model_catalog_json = '{}'\n", dir.join("models.json").display())).unwrap();
        let deduped = candidate_catalog_files(&dir);
        assert_eq!(deduped.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn catalog_store_refreshes_when_files_appear_change_or_disappear() {
        let dir = std::env::temp_dir().join(format!("tea_reasoning_refresh_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = CatalogStore::default();
        // Empty dir: cached empty result, still re-validated on each query.
        assert!(store.refresh(&dir).is_empty());

        // A catalog appears while the app is running -> picked up without a restart.
        let file = dir.join("commandcode-models.json");
        std::fs::write(&file, r#"{"models":[{"slug":"m1","supported_reasoning_levels":[{"effort":"low"},{"effort":"high"}]}]}"#).unwrap();
        let first = store.refresh(&dir);
        assert_eq!(model_levels_in(&first, "m1"), Some(vec!["low".to_string(), "high".to_string()]));

        // Editing the file invalidates the cache (size/mtime stamp changes).
        std::fs::write(&file, r#"{"models":[{"slug":"m1","supported_reasoning_levels":[{"effort":"low"},{"effort":"max"},{"effort":"ultrahigh"}]}]}"#).unwrap();
        let second = store.refresh(&dir);
        assert_eq!(model_levels_in(&second, "m1"), Some(vec!["low".to_string(), "max".to_string(), "ultrahigh".to_string()]));

        // Deleting it falls back to an empty catalog.
        std::fs::remove_file(&file).unwrap();
        assert!(store.refresh(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
