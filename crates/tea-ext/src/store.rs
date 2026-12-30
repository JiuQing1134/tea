//! Separate store for VS Code-compatible IDE extensions (`<config_dir>/extensions`).
//! Agent plugins (`<config_dir>/plugins`, `plugin.json`) are deliberately untouched.

use crate::manifest::{read_manifest, VscodeManifest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MAX_INSTALL_FILES: usize = 20_000;
const MAX_INSTALL_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtInfo {
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub display_name: String,
    pub version: String,
    pub description: String,
    pub main: Option<String>,
    pub activation_events: Vec<String>,
    pub contributes: Value,
    pub dir: String,
    pub enabled: bool,
    #[serde(default)]
    pub source: String,
}

impl ExtInfo {
    pub fn from_manifest(m: &VscodeManifest, dir: &Path, enabled: bool, source: &str) -> Self {
        Self {
            id: m.id(),
            name: m.name.clone(),
            publisher: m.publisher.clone(),
            display_name: m.display(),
            version: m.version.clone(),
            description: m.description.clone(),
            main: m.entry_main().map(str::to_string),
            activation_events: m.activation_events.clone(),
            contributes: m.contributes.clone(),
            dir: dir.display().to_string(),
            enabled,
            source: source.to_string(),
        }
    }
    pub fn detail_value(&self) -> Value {
        let m = read_manifest(Path::new(&self.dir)).unwrap_or_else(|_| VscodeManifest {
            name: self.name.clone(),
            publisher: self.publisher.clone(),
            version: self.version.clone(),
            display_name: self.display_name.clone(),
            description: self.description.clone(),
            main: self.main.clone(),
            browser: None,
            engines: Value::Null,
            activation_events: self.activation_events.clone(),
            contributes: self.contributes.clone(),
            extension_dependencies: vec![],
            categories: vec![],
            keywords: vec![],
            icon: None,
            homepage: None,
            repository: None,
            license: None,
        });
        let s = m.contributes_summary();
        let mut content = String::new();
        content.push_str(&format!("# {}\n\n{}\n\n", self.display_name, self.description));
        content.push_str(&format!(
            "- id: {}\n- version: {}\n- publisher: {}\n- source: {}\n",
            self.id,
            self.version,
            self.publisher,
            if self.source.is_empty() { "Tea extensions" } else { &self.source }
        ));
        if let Some(main) = &self.main {
            content.push_str(&format!("- main: {main}\n"));
        }
        let eng = m.engine_vscode();
        if !eng.is_empty() {
            content.push_str(&format!("- engines.vscode: {eng}\n"));
        }
        content.push_str("\n## Contributes\n");
        if !s.commands.is_empty() {
            content.push_str(&format!("- commands: {}\n", s.commands.join(", ")));
        }
        for (k, v) in [
            ("menus", s.menus),
            ("keybindings", s.keybindings),
            ("configuration", s.configuration),
            ("languages", s.languages),
            ("grammars", s.grammars),
            ("snippets", s.snippets),
            ("themes", s.themes),
            ("views", s.views),
        ] {
            if v > 0 {
                content.push_str(&format!("- {k}: {v}\n"));
            }
        }
        if !s.other.is_empty() {
            content.push_str(&format!("- other: {}\n", s.other.join(", ")));
        }
        let mut value = json!({
            "id": self.id,
            "name": self.display_name,
            "description": self.description,
            "content": content,
            "version": self.version,
            "author": self.publisher,
            "installed": true,
            "enabled": self.enabled,
            "source": if self.source.is_empty() { "VS Code" } else { &self.source },
            "origin": self.dir,
            "contributes": self.contributes,
            "contributes_summary": {
                "commands": s.commands.clone(),
                "menus": s.menus,
                "keybindings": s.keybindings,
                "configuration": s.configuration,
                "languages": s.languages,
                "grammars": s.grammars,
                "snippets": s.snippets,
                "themes": s.themes,
                "icon_themes": s.icon_themes,
                "task_definitions": s.task_definitions,
                "debuggers": s.debuggers,
                "views": s.views,
                "view_containers": s.view_containers,
                "mcp_servers": s.mcp_servers,
                "other": s.other,
            },
            "engine": m.engine_vscode(),
            "activation_events": self.activation_events,
            "categories": m.categories,
            "keywords": m.keywords,
            "license": m.license.clone().unwrap_or_default(),
            "vscode_extension": true,
        });
        if let Some(homepage) = m.homepage.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
            value["homepage"] = json!(homepage);
        }
        if let Some(repo) = repository_url(&m.repository) {
            value["source_url"] = json!(repo);
        }
        value
    }
}

fn repository_url(repo: &Option<Value>) -> Option<String> {
    let v = repo.as_ref()?;
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => o.get("url").and_then(Value::as_str).unwrap_or("").to_string(),
        _ => String::new(),
    };
    let s = s.trim().to_string();
    if s.is_empty() {
        None
    } else if let Some(rest) = s.strip_prefix("git+") {
        Some(rest.to_string())
    } else if let Some(rest) = s.strip_prefix("github:") {
        Some(format!("https://github.com/{rest}"))
    } else {
        Some(s)
    }
}

#[derive(Debug, Clone)]
pub struct ExtCandidate {
    pub manifest: VscodeManifest,
    pub dir: PathBuf,
    pub origin: String,
    pub installed: bool,
}

pub struct ExtensionsStore {
    config_dir: PathBuf,
}

impl ExtensionsStore {
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        Self { config_dir: config_dir.into() }
    }

    pub fn root(&self) -> PathBuf {
        self.config_dir.join("extensions")
    }

    fn state_path(&self) -> PathBuf {
        self.root().join("state.json")
    }

    fn load_state(&self) -> BTreeMap<String, bool> {
        std::fs::read_to_string(self.state_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    fn save_state(&self, state: &BTreeMap<String, bool>) -> Result<(), String> {
        std::fs::create_dir_all(self.root()).map_err(|e| format!("create {}: {e}", self.root().display()))?;
        let bytes = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
        std::fs::write(self.state_path(), bytes).map_err(|e| format!("write state: {e}"))
    }

    pub fn list(&self) -> Vec<ExtInfo> {
        let root = self.root();
        let state = self.load_state();
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(&root) else { return out };
        for entry in rd.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if let Ok(m) = read_manifest(&dir) {
                let id = m.id();
                let enabled = state.get(&id).copied().unwrap_or(false);
                out.push(ExtInfo::from_manifest(&m, &dir, enabled, "vscode"));
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn get(&self, id: &str) -> Option<ExtInfo> {
        let want = id.trim().to_ascii_lowercase();
        self.list().into_iter().find(|e| e.id.eq_ignore_ascii_case(&want))
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<ExtInfo, String> {
        let ext = self.get(id).ok_or_else(|| format!("extension not installed: {id}"))?;
        let mut state = self.load_state();
        state.insert(ext.id.clone(), enabled);
        self.save_state(&state)?;
        let mut ext = ext;
        ext.enabled = enabled;
        Ok(ext)
    }

    pub fn remove(&self, id: &str) -> Result<ExtInfo, String> {
        let ext = self.get(id).ok_or_else(|| format!("extension not installed: {id}"))?;
        let dir = PathBuf::from(&ext.dir);
        if !dir.starts_with(self.root()) {
            return Err(format!("refusing to remove outside extensions dir: {}", dir.display()));
        }
        std::fs::remove_dir_all(&dir).map_err(|e| format!("remove {}: {e}", dir.display()))?;
        let mut state = self.load_state();
        state.remove(&ext.id);
        let _ = self.save_state(&state);
        Ok(ext)
    }

    pub fn install_dir(&self, src: &Path) -> Result<ExtInfo, String> {
        let manifest = read_manifest(src)?;
        let id = manifest.id();
        if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
            return Err("invalid extension id".into());
        }
        let dest = self.root().join(&id);
        let staging = self.root().join(format!(".staging-{}-{}", std::process::id(), id));
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging).map_err(|e| format!("create staging: {e}"))?;
        let mut budget = (0usize, 0u64);
        copy_tree(src, &staging, &mut budget)?;
        let _ = std::fs::remove_dir_all(&dest);
        std::fs::rename(&staging, &dest).map_err(|e| format!("move extension into place: {e}"))?;
        let mut state = self.load_state();
        state.entry(id.clone()).or_insert(false);
        self.save_state(&state)?;
        let fresh = read_manifest(&dest)?;
        Ok(ExtInfo::from_manifest(&fresh, &dest, state[&id], "vscode"))
    }

    /// Install a `.vsix` archive (ZIP with `extension/package.json`). Extracts safely with
    /// path traversal and size/count limits, then installs the unpacked extension.
    pub fn install_vsix(&self, vsix: &Path) -> Result<ExtInfo, String> {
        let file = std::fs::File::open(vsix).map_err(|e| format!("open {}: {e}", vsix.display()))?;
        let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("not a valid .vsix zip: {e}"))?;
        let staging = self.root().join(format!(".vsix-{}-{}", std::process::id(), std::process::id()));
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging).map_err(|e| format!("create staging: {e}"))?;
        let mut files = 0usize;
        let mut total = 0u64;
        let mut manifest_found = false;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| format!("read zip entry: {e}"))?;
            let raw_name = entry.name().map_err(|e| format!("read zip entry name: {e}"))?;
            let name = raw_name.replace('\\', "/");
            let Some(rest) = name.strip_prefix("extension/") else { continue };
            if rest.is_empty() {
                continue;
            }
            if rest.split('/').any(|seg| seg == ".." || seg.is_empty() && false) || rest.starts_with('/') {
                return Err(format!("unsafe path in .vsix: {name}"));
            }
            files += 1;
            if files > MAX_INSTALL_FILES {
                return Err("extension archive has too many files".into());
            }
            let out_path = join_rel(&staging, rest)?;
            if entry.is_dir() {
                std::fs::create_dir_all(&out_path).map_err(|e| format!("create {}: {e}", out_path.display()))?;
                continue;
            }
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
            }
            total = total.saturating_add(entry.size());
            if total > MAX_INSTALL_BYTES {
                return Err("extension archive is too large".into());
            }
            let mut out = std::fs::File::create(&out_path).map_err(|e| format!("create {}: {e}", out_path.display()))?;
            std::io::copy(&mut entry, &mut out).map_err(|e| format!("extract {}: {e}", out_path.display()))?;
            if rest == "package.json" {
                manifest_found = true;
            }
        }
        if !manifest_found {
            let _ = std::fs::remove_dir_all(&staging);
            return Err("not a VS Code extension .vsix (missing extension/package.json)".into());
        }
        let result = self.install_dir(&staging);
        let _ = std::fs::remove_dir_all(&staging);
        result
    }

    /// Scan VS Code-family user extension directories for importable extensions.
    pub fn scan_vscode_installed(&self, home: Option<&Path>) -> Vec<ExtCandidate> {
        let installed: Vec<String> = self.list().into_iter().map(|e| e.id).collect();
        let Some(home) = home else { return Vec::new() };
        let mut dirs = vec![
            home.join(".vscode").join("extensions"),
            home.join(".vscode-insiders").join("extensions"),
            home.join(".cursor").join("extensions"),
            home.join(".windsurf").join("extensions"),
        ];
        if let Ok(app) = std::env::var("APPDATA") {
            dirs.push(PathBuf::from(&app).join("Code").join("User").join("extensions"));
        }
        let mut out: Vec<ExtCandidate> = Vec::new();
        for root in dirs {
            let Ok(rd) = std::fs::read_dir(&root) else { continue };
            for entry in rd.flatten() {
                let dir = entry.path();
                if !dir.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    continue;
                }
                let Ok(m) = read_manifest(&dir) else { continue };
                let id = m.id();
                if out.iter().any(|c| c.manifest.id() == id) {
                    continue;
                }
                out.push(ExtCandidate { installed: installed.iter().any(|i| i == &id), manifest: m, dir, origin: "vscode-installed".into() });
            }
        }
        out.sort_by_key(|c| c.manifest.id());
        out
    }

    /// Auto-detect and install either a `.vsix` file or an unpacked extension directory.
    pub fn install_path(&self, path: &Path) -> Result<ExtInfo, String> {
        if path.is_dir() {
            self.install_dir(path)
        } else if path.is_file() {
            let lower = path.to_string_lossy().to_ascii_lowercase();
            if lower.ends_with(".vsix") || lower.ends_with(".zip") {
                self.install_vsix(path)
            } else {
                Err(format!("unsupported extension source (expected a directory or .vsix): {}", path.display()))
            }
        } else {
            Err(format!("extension path not found: {}", path.display()))
        }
    }
}

fn join_rel(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let mut p = root.to_path_buf();
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!("unsafe path in archive: {rel}"));
        }
        if seg.contains(':') && cfg!(windows) {
            return Err(format!("unsafe path in archive: {rel}"));
        }
        p.push(seg);
    }
    if !p.starts_with(root) {
        return Err(format!("unsafe path in archive: {rel}"));
    }
    Ok(p)
}

fn copy_tree(src: &Path, dst: &Path, budget: &mut (usize, u64)) -> Result<(), String> {
    for entry in std::fs::read_dir(src).map_err(|e| format!("read {}: {e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if matches!(name_s.as_ref(), ".git" | "node_modules" | "target") {
            continue;
        }
        let ty = entry.file_type().map_err(|e| e.to_string())?;
        if ty.is_symlink() {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if ty.is_dir() {
            std::fs::create_dir_all(&to).map_err(|e| format!("create {}: {e}", to.display()))?;
            copy_tree(&from, &to, budget)?;
        } else if ty.is_file() {
            budget.0 += 1;
            if budget.0 > MAX_INSTALL_FILES {
                return Err("extension has too many files".into());
            }
            let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
            budget.1 = budget.1.saturating_add(len);
            if budget.1 > MAX_INSTALL_BYTES {
                return Err("extension is too large".into());
            }
            std::fs::copy(&from, &to).map_err(|e| format!("copy {}: {e}", from.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "tea_ext_store_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_ext(dir: &Path, publisher: &str, name: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            serde_json::json!({
                "publisher": publisher, "name": name, "version": "1.0.0",
                "displayName": "Demo", "description": "Demo extension", "main": "./out/extension.js",
                "engines": {"vscode": "^1.90.0"},
                "contributes": {"commands": [{"command": format!("{name}.hi"), "title": "Hi"}]}
            })
            .to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("out")).unwrap();
        std::fs::write(dir.join("out/extension.js"), "exports.activate=()=>{};").unwrap();
    }

    #[test]
    fn store_install_enable_remove_is_separate_from_agent_plugins() {
        let root = temp("store");
        let cfg = root.join("cfg");
        let src = root.join("src-ext");
        write_ext(&src, "acme", "demo-ext");
        // An Agent plugin in plugins/ is never listed as a VS Code extension.
        let agent = cfg.join("plugins").join("agent-x");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::write(agent.join("plugin.json"), r#"{"name":"agent-x"}"#).unwrap();
        let store = ExtensionsStore::new(&cfg);
        let info = store.install_dir(&src).unwrap();
        assert_eq!(info.id, "acme.demo-ext");
        assert!(!info.enabled, "newly installed extensions are disabled until reviewed/enabled");
        assert!(cfg.join("extensions/acme.demo-ext/package.json").is_file());
        assert_eq!(store.list().len(), 1);
        let info = store.set_enabled("acme.demo-ext", true).unwrap();
        assert!(info.enabled);
        assert!(store.get("ACME.DEMO-EXT").unwrap().enabled);
        let detail = info.detail_value();
        assert_eq!(detail["vscode_extension"], true);
        assert!(detail["content"].as_str().unwrap().contains("demo-ext.hi"));
        store.remove("acme.demo-ext").unwrap();
        assert!(store.list().is_empty());
        assert!(agent.join("plugin.json").is_file(), "agent plugin store untouched");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn installs_vsix_and_rejects_traversal() {
        let root = temp("vsix");
        let cfg = root.join("cfg");
        let vsix = root.join("demo.vsix");
        {
            let file = std::fs::File::create(&vsix).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zip.start_file("extension/package.json", opts).unwrap();
            zip.write_all(br#"{"publisher":"acme","name":"zip-ext","version":"1.0.0","main":"extension.js","engines":{"vscode":"^1.90.0"}}"#).unwrap();
            zip.start_file("extension/extension.js", opts).unwrap();
            zip.write_all(b"exports.activate=()=>{};").unwrap();
            zip.start_file("extension/readme.md", opts).unwrap();
            zip.write_all(b"# Zip Ext").unwrap();
            zip.finish().unwrap();
        }
        let store = ExtensionsStore::new(&cfg);
        let info = store.install_vsix(&vsix).unwrap();
        assert_eq!(info.id, "acme.zip-ext");
        assert!(cfg.join("extensions/acme.zip-ext/extension.js").is_file());
        // Unsafe entry inside extension/ is rejected.
        let bad = root.join("bad.vsix");
        {
            let file = std::fs::File::create(&bad).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zip.start_file("extension/package.json", opts).unwrap();
            zip.write_all(br#"{"publisher":"acme","name":"bad","version":"1.0.0","main":"x.js"}"#).unwrap();
            zip.start_file("extension/../evil.txt", opts).unwrap();
            zip.write_all(b"evil").unwrap();
            zip.finish().unwrap();
        }
        assert!(store.install_vsix(&bad).is_err());
        assert!(!cfg.join("extensions/evil.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scans_vscode_extensions_as_import_candidates() {
        let root = temp("scan");
        let home = root.join("home");
        let ext = home.join(".vscode/extensions/acme.scanned-1.0.0");
        write_ext(&ext, "acme", "scanned");
        let store = ExtensionsStore::new(root.join("cfg"));
        let c = store.scan_vscode_installed(Some(&home));
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].manifest.id(), "acme.scanned");
        assert!(!c[0].installed);
        let info = store.install_dir(&c[0].dir).unwrap();
        assert_eq!(info.id, "acme.scanned");
        let c2 = store.scan_vscode_installed(Some(&home));
        assert!(c2[0].installed);
        let _ = std::fs::remove_dir_all(&root);
    }
}
