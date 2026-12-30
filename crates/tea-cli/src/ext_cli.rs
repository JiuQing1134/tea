//! CLI surface for VS Code-compatible IDE extensions (`te ext ...`).
//! These are stored under `<config_dir>/extensions` and are completely separate from
//! Agent plugins (`te plugins ...`, `<config_dir>/plugins`).

use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::path::PathBuf;
use tea_ext::{ExtensionHost, ExtensionsStore};

#[derive(Args)]
pub struct ExtCli {
    #[command(subcommand)]
    cmd: ExtCmd,
    /// Workspace directory for `run` (default: current directory; `--workspace` is an alias)
    #[arg(long, global = true, alias = "workspace")]
    cwd: Option<PathBuf>,
    /// Print JSON
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum ExtCmd {
    /// List installed IDE extensions (enabled/disabled)
    List,
    /// Search installed extensions and importable extensions from local VS Code-family installs
    Search {
        #[arg(default_value = "")]
        query: String,
    },
    /// List extensions found in local VS Code / VS Code Insiders / Cursor / Windsurf dirs (not yet installed)
    Candidates {
        #[arg(default_value = "")]
        query: String,
    },
    /// Install an IDE extension from an unpacked directory or a .vsix file (disabled by default)
    Install {
        /// Extension directory or .vsix archive
        source: PathBuf,
        /// Enable immediately after install (otherwise stays disabled until enabled)
        #[arg(long)]
        enable: bool,
    },
    /// Import an extension already installed in local VS Code-family dirs by id
    Import {
        id: String,
        /// Enable immediately after install
        #[arg(long)]
        enable: bool,
    },
    /// Remove an installed IDE extension
    Remove { id: String },
    /// Enable an installed IDE extension (allows it to activate in the JS host)
    Enable { id: String },
    /// Disable an installed IDE extension
    Disable { id: String },
    /// Show extension details (contributes summary, source, enabled state)
    Info { id: String },
    /// Activate an extension in a fresh Node/Bun host and print its exports
    Activate { id: String },
    /// Execute a contributed command in the JS extension host
    Run {
        /// Command id (e.g. `my.ext.hello`)
        command: String,
        /// Arguments passed to the command as strings
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Show detected JavaScript runtime (Bun preferred, then Node) and storage dirs
    Runtime,
}

fn print_json(v: &Value) {
    match serde_json::to_string_pretty(v) {
        Ok(s) => println!("{s}"),
        Err(_) => println!("{v}"),
    }
}

fn candidate_value(c: &tea_ext::ExtCandidate) -> Value {
    json!({
        "id": c.manifest.id(),
        "name": c.manifest.display(),
        "version": c.manifest.version,
        "publisher": c.manifest.publisher,
        "description": c.manifest.description,
        "dir": c.dir.display().to_string(),
        "origin": c.origin,
        "installed": c.installed,
    })
}

fn ext_value(e: &tea_ext::ExtInfo) -> Value {
    let manifest = tea_ext::read_manifest(std::path::Path::new(&e.dir)).ok();
    let summary = manifest.as_ref().map(|m| m.contributes_summary());
    json!({
        "id": e.id,
        "name": e.display_name,
        "publisher": e.publisher,
        "version": e.version,
        "description": e.description,
        "dir": e.dir,
        "enabled": e.enabled,
        "source": e.source,
        "main": e.main,
        "activation_events": e.activation_events,
        "contributes": e.contributes,
        "summary": summary.map(|s| json!({
            "commands": s.commands.len(),
            "menus": s.menus,
            "keybindings": s.keybindings,
            "configuration": s.configuration,
            "languages": s.languages,
            "grammars": s.grammars,
            "snippets": s.snippets,
            "themes": s.themes,
            "views": s.views,
            "other": s.other,
        })),
    })
}

fn matches(query: &str, fields: &[&str]) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let q = query.to_ascii_lowercase();
    fields.iter().any(|f| f.to_ascii_lowercase().contains(&q))
}

pub fn run(a: ExtCli) -> anyhow::Result<i32> {
    let cfg_dir = tea_config::default_config_dir();
    let store = ExtensionsStore::new(cfg_dir.clone());
    match a.cmd {
        ExtCmd::List => {
            let list = store.list();
            if a.json {
                let rows: Vec<Value> = list.iter().map(ext_value).collect();
                print_json(&json!({ "extensions": rows, "count": rows.len(), "extensions_dir": store.root().display().to_string() }));
            } else if list.is_empty() {
                println!("no IDE extensions installed (try `te ext search`, `te ext candidates`, or `te ext install <dir|.vsix>`)");
            } else {
                for e in &list {
                    println!("{:<9} {:<32} v{:<10} {:<10} {}", if e.enabled { "enabled" } else { "disabled" }, e.id, e.version, e.source, e.display_name);
                }
            }
            Ok(0)
        }
        ExtCmd::Candidates { query } => {
            let home = tea_workspace::home_dir();
            let cands: Vec<tea_ext::ExtCandidate> = store
                .scan_vscode_installed(home.as_deref())
                .into_iter()
                .filter(|c| matches(&query, &[&c.manifest.id(), &c.manifest.display(), &c.manifest.description]))
                .collect();
            if a.json {
                let rows: Vec<Value> = cands.iter().map(candidate_value).collect();
                print_json(&json!({ "candidates": rows, "count": rows.len() }));
            } else if cands.is_empty() {
                println!("no matching extensions found in local VS Code-family extension directories");
            } else {
                for c in &cands {
                    println!(
                        "{:<10} {:<32} v{:<10} {}  {}",
                        if c.installed { "installed" } else { "importable" },
                        c.manifest.id(),
                        c.manifest.version,
                        c.manifest.display(),
                        c.dir.display()
                    );
                }
            }
            Ok(0)
        }
        ExtCmd::Search { query } => {
            let installed = store.list();
            let installed_ids: Vec<String> = installed.iter().map(|e| e.id.clone()).collect();
            let home = tea_workspace::home_dir();
            let mut rows: Vec<Value> = installed
                .iter()
                .filter(|e| matches(&query, &[&e.id, &e.display_name, &e.description]))
                .map(|e| {
                    let mut v = ext_value(e);
                    v["installed"] = json!(true);
                    v["importable"] = json!(true);
                    v
                })
                .collect();
            for c in store.scan_vscode_installed(home.as_deref()) {
                let id = c.manifest.id();
                if installed_ids.iter().any(|i| i == &id) || !matches(&query, &[&id, &c.manifest.display(), &c.manifest.description]) {
                    continue;
                }
                let mut v = candidate_value(&c);
                v["importable"] = json!(true);
                rows.push(v);
            }
            if a.json {
                print_json(&json!({ "extensions": rows, "count": rows.len() }));
            } else if rows.is_empty() {
                println!("no matching IDE extensions (installed or local VS Code)");
            } else {
                for v in &rows {
                    let status = if v["installed"].as_bool() == Some(true) {
                        if v["enabled"].as_bool() == Some(true) {
                            "enabled"
                        } else {
                            "disabled"
                        }
                    } else {
                        "importable"
                    };
                    println!(
                        "{:<10} {:<32} v{:<10} {}",
                        status,
                        v["id"].as_str().unwrap_or(""),
                        v["version"].as_str().unwrap_or(""),
                        v["name"].as_str().unwrap_or("")
                    );
                }
            }
            Ok(0)
        }
        ExtCmd::Install { source, enable } => match store.install_path(&source) {
            Ok(info) => {
                let info = if enable { store.set_enabled(&info.id, true).unwrap_or(info) } else { info };
                if a.json {
                    print_json(&ext_value(&info));
                } else if info.enabled {
                    println!("installed {} v{} (enabled)", info.id, info.version);
                } else {
                    println!("installed {} v{} (disabled; run `te ext enable {}` to enable)", info.id, info.version, info.id);
                }
                Ok(0)
            }
            Err(e) => {
                eprintln!("ext install error: {e}");
                Ok(2)
            }
        },
        ExtCmd::Import { id, enable } => {
            let home = tea_workspace::home_dir();
            let cands = store.scan_vscode_installed(home.as_deref());
            let found = cands.into_iter().find(|c| c.manifest.id().eq_ignore_ascii_case(id.trim()));
            match found {
                None => {
                    eprintln!("ext import error: `{id}` was not found in local VS Code-family extension directories (try `te ext candidates`)");
                    Ok(2)
                }
                Some(c) => match store.install_dir(&c.dir) {
                    Ok(info) => {
                        let info = if enable { store.set_enabled(&info.id, true).unwrap_or(info) } else { info };
                        if a.json {
                            print_json(&ext_value(&info));
                        } else {
                            println!("imported {} v{} from {}", info.id, info.version, c.dir.display());
                        }
                        Ok(0)
                    }
                    Err(e) => {
                        eprintln!("ext import error: {e}");
                        Ok(2)
                    }
                },
            }
        }
        ExtCmd::Remove { id } => match store.remove(&id) {
            Ok(info) => {
                if a.json {
                    print_json(&json!({ "removed": info.id }));
                } else {
                    println!("removed {}", info.id);
                }
                Ok(0)
            }
            Err(e) => {
                eprintln!("ext remove error: {e}");
                Ok(2)
            }
        },
        ExtCmd::Enable { id } => match store.set_enabled(&id, true) {
            Ok(info) => {
                if a.json {
                    print_json(&ext_value(&info));
                } else {
                    println!("enabled {}", info.id);
                }
                Ok(0)
            }
            Err(e) => {
                eprintln!("ext enable error: {e}");
                Ok(2)
            }
        },
        ExtCmd::Disable { id } => match store.set_enabled(&id, false) {
            Ok(info) => {
                if a.json {
                    print_json(&ext_value(&info));
                } else {
                    println!("disabled {}", info.id);
                }
                Ok(0)
            }
            Err(e) => {
                eprintln!("ext disable error: {e}");
                Ok(2)
            }
        },
        ExtCmd::Info { id } => match store.get(&id) {
            Some(info) => {
                if a.json {
                    print_json(&ext_value(&info));
                } else {
                    println!("id:          {}", info.id);
                    println!("name:        {}", info.display_name);
                    println!("publisher:   {}", info.publisher);
                    println!("version:     {}", info.version);
                    println!("enabled:     {}", info.enabled);
                    println!("source:      {}", info.source);
                    println!("directory:   {}", info.dir);
                    if let Ok(m) = tea_ext::read_manifest(std::path::Path::new(&info.dir)) {
                        let s = m.contributes_summary();
                        println!("commands:    {}", if s.commands.is_empty() { "-".to_string() } else { s.commands.join(", ") });
                        println!("activation:  {}", if info.activation_events.is_empty() { "-".to_string() } else { info.activation_events.join(", ") });
                        println!(
                            "contributes: menus={} keybindings={} configuration={} languages={} grammars={} snippets={} themes={} views={}",
                            s.menus, s.keybindings, s.configuration, s.languages, s.grammars, s.snippets, s.themes, s.views
                        );
                        if let Some(desc) = info.detail_value()["content"].as_str() {
                            println!("\n{desc}");
                        }
                    }
                }
                Ok(0)
            }
            None => {
                eprintln!("ext info error: extension not installed: {id}");
                Ok(2)
            }
        },
        ExtCmd::Activate { id } => {
            let info = store.get(&id).ok_or_else(|| anyhow::anyhow!("extension not installed: {id}"))?;
            if !info.enabled {
                eprintln!("ext activate error: extension `{}` is disabled; run `te ext enable {}` first", info.id, info.id);
                return Ok(2);
            }
            let ws = resolve_ws(a.cwd);
            let mut host = ExtensionHost::new(cfg_dir.clone(), ws);
            let result = host.activate(&info.id);
            let logs = host.logs();
            host.shutdown();
            match result {
                Ok(v) => {
                    if a.json {
                        print_json(&v);
                    } else {
                        println!("activated {}: {}", info.id, v);
                    }
                    Ok(0)
                }
                Err(e) => {
                    for l in logs.iter().rev().take(20).collect::<Vec<_>>().into_iter().rev() {
                        eprintln!("{l}");
                    }
                    eprintln!("ext activate error: {e}");
                    Ok(2)
                }
            }
        }
        ExtCmd::Run { command, args } => {
            let ws = resolve_ws(a.cwd);
            let json_args: Vec<Value> = args.iter().map(|s| Value::String(s.clone())).collect();
            let mut host = ExtensionHost::new(cfg_dir.clone(), ws);
            let result = host.execute_command(&command, &json_args);
            let logs = host.logs();
            host.shutdown();
            match result {
                Ok(v) => {
                    if a.json {
                        print_json(&v);
                    } else if let Some(s) = v.as_str() {
                        println!("{s}");
                    } else {
                        print_json(&v);
                    }
                    for l in logs.iter().filter(|l| l.starts_with("[warn]") || l.starts_with("[error]")) {
                        eprintln!("{l}");
                    }
                    Ok(0)
                }
                Err(e) => {
                    for l in logs.iter().rev().take(20).collect::<Vec<_>>().into_iter().rev() {
                        eprintln!("{l}");
                    }
                    eprintln!("ext run error: {e}");
                    Ok(2)
                }
            }
        }
        ExtCmd::Runtime => {
            let rt = tea_ext::detect_runtime();
            if a.json {
                print_json(&json!({
                    "runtime": rt.as_ref().map(|_| tea_ext::runtime_info().unwrap_or_default()),
                    "kind": rt.as_ref().map(|r| match r.kind { tea_ext::RuntimeKind::Bun => "bun", tea_ext::RuntimeKind::Node => "node" }),
                    "program": rt.as_ref().map(|r| r.program.clone()),
                    "version": rt.as_ref().map(|r| r.version.clone()),
                    "extensions_dir": store.root().display().to_string(),
                    "extensions": store.list().len(),
                }));
            } else {
                match (&rt, tea_ext::runtime_info()) {
                    (Some(r), Some(info)) => println!("runtime: {info} (program: {})", r.program),
                    _ => println!("runtime: none found (install Bun or Node.js, or set TEA_EXT_RUNTIME)"),
                }
                println!("extensions dir: {}", store.root().display());
                println!("installed: {}", store.list().len());
            }
            Ok(0)
        }
    }
}

fn resolve_ws(cwd: Option<PathBuf>) -> Option<PathBuf> {
    cwd.or_else(|| std::env::current_dir().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::Path;

    struct EnvRestore(Vec<(&'static str, Option<OsString>)>);
    impl EnvRestore {
        fn set(pairs: &[(&'static str, &Path)]) -> Self {
            let mut old = Vec::new();
            for (key, value) in pairs {
                old.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            Self(old)
        }
    }
    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn tmp_root(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "tea_cli_ext_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_ext(dir: &Path, publisher: &str, name: &str) {
        std::fs::create_dir_all(dir.join("out")).unwrap();
        std::fs::write(
            dir.join("package.json"),
            json!({
                "publisher": publisher, "name": name, "version": "0.2.0",
                "displayName": "Demo CLI Ext", "description": "demo", "main": "./out/extension.js",
                "engines": { "vscode": "^1.90.0" },
                "contributes": { "commands": [{"command": format!("{name}.hello"), "title": "Hello"}] }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("out/extension.js"), "exports.activate = function() {};").unwrap();
    }

    #[test]
    fn ext_cli_parses_run_trailing_and_global_flags() {
        use clap::Parser;
        #[derive(Parser)]
        struct T {
            #[command(flatten)]
            ext: ExtCli,
        }
        let t = T::try_parse_from(["te", "run", "--json", "acme.hello", "a", "-b", "--flag"]).unwrap();
        assert!(t.ext.json);
        match t.ext.cmd {
            ExtCmd::Run { command, args } => {
                assert_eq!(command, "acme.hello");
                assert_eq!(args, vec!["a", "-b", "--flag"]);
            }
            _ => panic!("expected run"),
        }
    }

    #[test]
    fn ext_cli_install_enable_disable_remove_roundtrip() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmp_root("roundtrip");
        let cfg = root.join("cfg");
        let home = root.join("home");
        let ws = root.join("ws");
        let src = root.join("src/demo-ext");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        write_ext(&src, "acme", "demo-ext");
        let _env = EnvRestore::set(&[("TEA_CONFIG_DIR", cfg.as_path()), ("HOME", home.as_path()), ("USERPROFILE", home.as_path())]);

        let mk = |cmd| ExtCli { cmd, cwd: Some(ws.clone()), json: true };
        assert_eq!(run(mk(ExtCmd::Install { source: src.clone(), enable: false })).unwrap(), 0);
        let store = ExtensionsStore::new(cfg.clone());
        let info = store.get("acme.demo-ext").expect("installed");
        assert!(!info.enabled, "default disabled");
        // Agent plugin dir is untouched and separate.
        assert!(!cfg.join("plugins/acme.demo-ext").exists());
        assert_eq!(run(mk(ExtCmd::Enable { id: "acme.demo-ext".into() })).unwrap(), 0);
        assert!(store.get("acme.demo-ext").unwrap().enabled);
        assert_eq!(run(mk(ExtCmd::Disable { id: "acme.demo-ext".into() })).unwrap(), 0);
        assert!(!store.get("acme.demo-ext").unwrap().enabled);
        assert_eq!(run(mk(ExtCmd::Info { id: "acme.demo-ext".into() })).unwrap(), 0);
        assert_eq!(run(mk(ExtCmd::List)).unwrap(), 0);
        assert_eq!(run(mk(ExtCmd::Search { query: "demo".into() })).unwrap(), 0);
        assert_eq!(run(mk(ExtCmd::Remove { id: "acme.demo-ext".into() })).unwrap(), 0);
        assert!(store.get("acme.demo-ext").is_none());
        // Removing again reports code 2, not a panic.
        assert_eq!(run(mk(ExtCmd::Remove { id: "acme.demo-ext".into() })).unwrap(), 2);
        assert_eq!(run(mk(ExtCmd::Runtime)).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ext_cli_imports_from_local_vscode_dir() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmp_root("import");
        let cfg = root.join("cfg");
        let home = root.join("home");
        let ws = root.join("ws");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        write_ext(&home.join(".vscode/extensions/acme.vsc-1.0.0"), "acme", "vsc");
        let _env = EnvRestore::set(&[("TEA_CONFIG_DIR", cfg.as_path()), ("HOME", home.as_path()), ("USERPROFILE", home.as_path())]);
        let mk = |cmd| ExtCli { cmd, cwd: Some(ws.clone()), json: true };
        assert_eq!(run(mk(ExtCmd::Candidates { query: "vsc".into() })).unwrap(), 0);
        assert_eq!(run(mk(ExtCmd::Import { id: "acme.vsc".into(), enable: true })).unwrap(), 0);
        let store = ExtensionsStore::new(cfg.clone());
        let info = store.get("acme.vsc").expect("imported");
        assert!(info.enabled);
        // Importing a missing id reports code 2.
        assert_eq!(run(mk(ExtCmd::Import { id: "acme.missing".into(), enable: false })).unwrap(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }
}
