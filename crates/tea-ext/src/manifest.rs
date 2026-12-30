//! VS Code extension manifest (`package.json`) parsing and contributes summary.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

pub const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VscodeManifest {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub version: String,
    #[serde(default, rename = "displayName")]
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub main: Option<String>,
    #[serde(default)]
    pub browser: Option<String>,
    #[serde(default)]
    pub engines: Value,
    #[serde(default, rename = "activationEvents")]
    pub activation_events: Vec<String>,
    #[serde(default)]
    pub contributes: Value,
    #[serde(default, rename = "extensionDependencies")]
    pub extension_dependencies: Vec<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub repository: Option<Value>,
    #[serde(default)]
    pub license: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContributesSummary {
    pub commands: Vec<String>,
    pub menus: usize,
    pub keybindings: usize,
    pub configuration: usize,
    pub languages: usize,
    pub grammars: usize,
    pub snippets: usize,
    pub themes: usize,
    pub icon_themes: usize,
    pub task_definitions: usize,
    pub debuggers: usize,
    pub views: usize,
    pub view_containers: usize,
    pub mcp_servers: usize,
    pub other: Vec<String>,
}

impl VscodeManifest {
    pub fn id(&self) -> String {
        let p = self.publisher.trim().to_ascii_lowercase();
        let n = self.name.trim().to_ascii_lowercase();
        if p.is_empty() {
            n
        } else {
            format!("{p}.{n}")
        }
    }

    pub fn display(&self) -> String {
        if self.display_name.trim().is_empty() {
            self.name.clone()
        } else {
            self.display_name.clone()
        }
    }

    pub fn engine_vscode(&self) -> String {
        self.engines.get("vscode").and_then(|v| v.as_str()).unwrap_or("").to_string()
    }

    pub fn entry_main(&self) -> Option<&str> {
        self.main.as_deref().filter(|m| !m.trim().is_empty()).or_else(|| self.browser.as_deref().filter(|m| !m.trim().is_empty()))
    }

    pub fn is_vscode_extension(&self) -> bool {
        !self.name.trim().is_empty() && (!self.engine_vscode().is_empty() || self.main.is_some() || self.contributes.is_object())
    }

    pub fn contributes_summary(&self) -> ContributesSummary {
        let mut s = ContributesSummary::default();
        let Some(obj) = self.contributes.as_object() else { return s };
        let arr_len = |k: &str| obj.get(k).and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
        let obj_len = |k: &str| obj.get(k).and_then(|v| v.as_object()).map(|o| o.len()).unwrap_or(0);
        if let Some(cmds) = obj.get("commands").and_then(|v| v.as_array()) {
            for c in cmds {
                if let Some(id) = c.get("command").and_then(|v| v.as_str()) {
                    s.commands.push(id.to_string());
                }
            }
        }
        s.menus = obj.get("menus").and_then(|v| v.as_object()).map(|m| m.len()).unwrap_or(0);
        s.keybindings = arr_len("keybindings");
        s.configuration = match obj.get("configuration") {
            Some(Value::Array(a)) => a.len(),
            Some(Value::Object(_)) => 1,
            _ => 0,
        };
        s.languages = arr_len("languages");
        s.grammars = arr_len("grammars");
        s.snippets = arr_len("snippets");
        s.themes = arr_len("themes");
        s.icon_themes = arr_len("iconThemes");
        s.task_definitions = arr_len("taskDefinitions");
        s.debuggers = arr_len("debuggers");
        s.views = obj.get("views").and_then(|v| v.as_object()).map(|m| m.values().filter_map(|v| v.as_array().map(|a| a.len())).sum()).unwrap_or(0);
        s.view_containers = arr_len("viewsContainers");
        s.mcp_servers = obj.get("mcpServerDefinitionProviders").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
        for k in obj.keys() {
            if !matches!(
                k.as_str(),
                "commands"
                    | "menus"
                    | "keybindings"
                    | "configuration"
                    | "languages"
                    | "grammars"
                    | "snippets"
                    | "themes"
                    | "iconThemes"
                    | "taskDefinitions"
                    | "debuggers"
                    | "views"
                    | "viewsContainers"
                    | "mcpServerDefinitionProviders"
            ) {
                s.other.push(k.clone());
            }
        }
        // Configuration contributions count individual properties too when useful, but the
        // entry count is what the detail tab reports.
        let _ = obj_len;
        s
    }
}

pub fn parse_manifest_text(text: &str) -> Result<VscodeManifest, String> {
    serde_json::from_str::<VscodeManifest>(text).map_err(|e| format!("invalid package.json: {e}"))
}

pub fn read_manifest(dir: &Path) -> Result<VscodeManifest, String> {
    let path = dir.join("package.json");
    let meta = std::fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > MAX_MANIFEST_BYTES {
        return Err(format!("{}: package.json too large", path.display()));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let m = parse_manifest_text(&text)?;
    if !m.is_vscode_extension() {
        return Err(format!("{}: not a VS Code extension package.json", path.display()));
    }
    if m.id().is_empty() {
        return Err(format!("{}: extension has no publisher/name", path.display()));
    }
    Ok(m)
}

/// Auto-detect whether a directory is a VS Code extension (vs a Tea Agent plugin with
/// `plugin.json`). The two catalogs stay separate; this only labels a source path.
pub fn detect_extension_kind(dir: &Path) -> &'static str {
    if dir.join("plugin.json").is_file() && !dir.join("package.json").is_file() {
        return "agent-plugin";
    }
    if dir.join("package.json").is_file() {
        if let Ok(m) = read_manifest(dir) {
            if m.is_vscode_extension() {
                return "vscode-extension";
            }
        }
    }
    "unknown"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manifest_and_contributes_summary() {
        let text = r#"{
            "name": "demo-ext", "publisher": "Acme", "version": "1.2.3", "displayName": "Demo Ext",
            "description": "A demo VS Code extension", "main": "./out/extension.js",
            "engines": {"vscode": "^1.90.0"},
            "activationEvents": ["onCommand:demo.hello"],
            "contributes": {
                "commands": [{"command": "demo.hello", "title": "Hello"}],
                "menus": {"commandPalette": [{"command": "demo.hello"}]},
                "keybindings": [{"command": "demo.hello", "key": "ctrl+alt+h"}],
                "configuration": {"title": "Demo", "properties": {"demo.enabled": {"type": "boolean"}}},
                "languages": [{"id": "demo"}],
                "grammars": [{"language": "demo", "scopeName": "source.demo", "path": "./syntaxes/demo.json"}],
                "snippets": [{"language": "demo", "path": "./snippets/demo.json"}],
                "themes": [{"label": "Demo Dark", "uiTheme": "vs-dark", "path": "./themes/demo.json"}]
            }
        }"#;
        let m = parse_manifest_text(text).unwrap();
        assert!(m.is_vscode_extension());
        assert_eq!(m.id(), "acme.demo-ext");
        assert_eq!(m.display(), "Demo Ext");
        assert_eq!(m.entry_main(), Some("./out/extension.js"));
        assert_eq!(m.engine_vscode(), "^1.90.0");
        let s = m.contributes_summary();
        assert_eq!(s.commands, vec!["demo.hello"]);
        assert_eq!(s.menus, 1);
        assert_eq!(s.keybindings, 1);
        assert_eq!(s.configuration, 1);
        assert_eq!(s.languages, 1);
        assert_eq!(s.grammars, 1);
        assert_eq!(s.snippets, 1);
        assert_eq!(s.themes, 1);
    }

    #[test]
    fn rejects_non_vscode_package_json() {
        let m = parse_manifest_text(r#"{"name":"tea-thing","version":"0.1.0"}"#).unwrap();
        assert!(!m.is_vscode_extension());
    }
}
