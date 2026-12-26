//! CLI surface for workspace intelligence and extensions:
//! `tessera search files|content`, `tessera skills ...`, `tessera plugins ...`.
//! Thin wrappers over `tessera_workspace::{index, skills, plugins}`.

use clap::{Args, Subcommand};
use std::path::PathBuf;
use tessera_workspace::{index, plugins, skills};

// ─────────────────────────── search ───────────────────────────

#[derive(Args)]
pub struct SearchCli {
    #[command(subcommand)]
    cmd: SearchCmd,
    /// Workspace directory (default: current directory)
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
    /// Print JSON
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum SearchCmd {
    /// Fuzzy-search file paths in the workspace (Everything-style instant index)
    Files {
        query: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Search file contents (literal or regex), returning path:line:col + preview
    Content {
        query: String,
        #[arg(long)]
        case_sensitive: bool,
        #[arg(long)]
        regex: bool,
        #[arg(long, default_value_t = 200)]
        max: usize,
    },
    /// Fuzzy-search workspace symbols (functions, types, classes, ...)
    Symbols {
        query: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

fn workspace_dir(cwd: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    match cwd {
        Some(c) => Ok(c),
        None => Ok(std::env::current_dir()?),
    }
}

pub fn search(a: SearchCli) -> anyhow::Result<i32> {
    let cwd = workspace_dir(a.cwd)?;
    match a.cmd {
        SearchCmd::Files { query, limit } => {
            let idx = index::FileIndex::build(&cwd);
            let limit = limit.clamp(1, 500);
            let files = idx.search(&query, limit);
            if a.json {
                let rows: Vec<serde_json::Value> = files
                    .iter()
                    .map(|f| serde_json::json!({"path": f.path, "score": f.score}))
                    .collect();
                println!(
                    "{}",
                    serde_json::json!({"files": rows, "indexed": idx.file_count(), "truncated": idx.is_truncated()})
                );
            } else {
                for f in &files {
                    println!("{}", f.path);
                }
                eprintln!(
                    "{} of {} indexed file(s){}",
                    files.len(),
                    idx.file_count(),
                    if idx.is_truncated() { " (index truncated)" } else { "" }
                );
            }
            Ok(0)
        }
        SearchCmd::Symbols { query, limit } => {
            let idx = tessera_workspace::symbols::SymbolIndex::build(&cwd);
            let limit = limit.clamp(1, 500);
            let symbols = idx.search(&query, limit);
            if a.json {
                println!(
                    "{}",
                    serde_json::json!({"symbols": symbols, "indexed": idx.len(), "files": idx.file_count()})
                );
            } else {
                for s in &symbols {
                    println!("{}:{}:{} {} {}", s.path, s.line, s.col, s.kind, s.name);
                }
                eprintln!("{} symbol(s) of {} indexed in {} file(s)", symbols.len(), idx.len(), idx.file_count());
            }
            Ok(0)
        }
        SearchCmd::Content { query, case_sensitive, regex, max } => {
            match index::search_content(&cwd, &query, case_sensitive, regex, max.clamp(1, 1000)) {
                Ok(res) => {
                    if a.json {
                        let rows: Vec<serde_json::Value> = res
                            .matches
                            .iter()
                            .map(|m| {
                                serde_json::json!({
                                    "path": m.path, "line": m.line, "col": m.col, "preview": m.preview
                                })
                            })
                            .collect();
                        println!(
                            "{}",
                            serde_json::json!({
                                "matches": rows,
                                "truncated": res.truncated,
                                "files_scanned": res.files_scanned,
                            })
                        );
                    } else {
                        for m in &res.matches {
                            println!("{}:{}:{}: {}", m.path, m.line, m.col, m.preview);
                        }
                        eprintln!(
                            "{} match(es), {} file(s) scanned{}",
                            res.matches.len(),
                            res.files_scanned,
                            if res.truncated { " (truncated)" } else { "" }
                        );
                    }
                    Ok(0)
                }
                Err(e) => {
                    eprintln!("search error: {e}");
                    Ok(2)
                }
            }
        }
    }
}

/// `tessera sessions search <query>`: full-text search across all session event
/// logs under `<workspace>/.tessera/sessions/*/events.jsonl`.
pub fn sessions_search(cwd: Option<PathBuf>, query: &str, limit: usize, json: bool) -> anyhow::Result<i32> {
    let cwd = workspace_dir(cwd)?;
    let hits = tessera_workspace::sessions::search_sessions(&cwd, query, limit);
    if json {
        println!("{}", serde_json::json!({"hits": hits}));
    } else if hits.is_empty() {
        println!("no session matches for `{query}`");
    } else {
        for h in &hits {
            println!("{}  {}  {}  {}", h.session_id, h.seq, h.kind, h.snippet);
        }
    }
    Ok(0)
}

// ─────────────────────────── skills ───────────────────────────

#[derive(Args)]
pub struct SkillsCli {
    #[command(subcommand)]
    cmd: SkillsCmd,
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum SkillsCmd {
    /// List installed skills (project, global and enabled-plugin skills)
    List,
    /// Search installed + catalog skills
    Search {
        #[arg(default_value = "")]
        query: String,
    },
    /// Install a skill from the bundled catalog (--name), a local path, or a git URL
    Install {
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        path: Option<String>,
        #[arg(long)]
        url: Option<String>,
    },
    /// Remove a globally installed skill
    Remove { name: String },
}

pub fn skills_cmd(a: SkillsCli) -> anyhow::Result<i32> {
    let cwd = workspace_dir(a.cwd)?;
    let cfg = tessera_workspace::config_dir();
    match a.cmd {
        SkillsCmd::List => {
            let rows = skills::list_installed(&cwd, &cfg);
            if a.json {
                println!("{}", serde_json::json!({"skills": rows}));
            } else if rows.is_empty() {
                println!("no skills installed (try `tessera skills search`)");
            } else {
                for s in &rows {
                    println!("{:<24} [{}] {}", s.name, s.source, s.description);
                }
            }
            Ok(0)
        }
        SkillsCmd::Search { query } => {
            let rows = skills::search(&cwd, &cfg, &query);
            if a.json {
                println!("{}", serde_json::json!({"results": rows}));
            } else if rows.is_empty() {
                println!("no skills match `{query}`");
            } else {
                for s in &rows {
                    println!(
                        "{:<24} {:<8} {}",
                        s.name,
                        if s.installed { "installed" } else { "catalog" },
                        s.description
                    );
                }
            }
            Ok(0)
        }
        SkillsCmd::Install { name, path, url } => {
            match skills::install(&cwd, &cfg, name.as_deref(), path.as_deref(), url.as_deref()) {
                Ok(info) => {
                    if a.json {
                        println!("{}", serde_json::json!({"installed": info}));
                    } else {
                        eprintln!("installed skill `{}` → {}", info.name, info.path.clone().unwrap_or_default());
                    }
                    Ok(0)
                }
                Err(e) => {
                    eprintln!("skills install error: {e}");
                    Ok(2)
                }
            }
        }
        SkillsCmd::Remove { name } => match skills::remove(&cwd, &cfg, &name) {
            Ok(removed) => {
                println!("{}", serde_json::json!({"removed": removed}));
                Ok(0)
            }
            Err(e) => {
                eprintln!("skills remove error: {e}");
                Ok(2)
            }
        },
    }
}

// ─────────────────────────── plugins ───────────────────────────

#[derive(Args)]
pub struct PluginsCli {
    #[command(subcommand)]
    cmd: PluginsCmd,
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum PluginsCmd {
    /// List installed plugins
    List,
    /// Search installed + catalog plugins
    Search {
        #[arg(default_value = "")]
        query: String,
    },
    /// Install a plugin from the bundled catalog (--name), a local directory, or a git URL
    Install {
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        path: Option<String>,
        #[arg(long)]
        url: Option<String>,
    },
    /// Remove an installed plugin
    Remove { name: String },
    /// Enable an installed plugin (its skills become discoverable)
    Enable { name: String },
    /// Disable an installed plugin
    Disable { name: String },
}

pub fn plugins_cmd(a: PluginsCli) -> anyhow::Result<i32> {
    let cwd = workspace_dir(a.cwd)?;
    let cfg = tessera_workspace::config_dir();
    match a.cmd {
        PluginsCmd::List => {
            let rows = plugins::list(&cwd, &cfg);
            if a.json {
                println!("{}", serde_json::json!({"plugins": rows}));
            } else if rows.is_empty() {
                println!("no plugins installed (try `tessera plugins search`)");
            } else {
                for p in &rows {
                    println!(
                        "{:<18} v{:<8} {:<9} skills={} hooks={} mcp={}  {}",
                        p.name,
                        p.version,
                        if p.enabled { "enabled" } else { "disabled" },
                        p.skills,
                        p.hooks,
                        p.mcp,
                        p.description
                    );
                }
            }
            Ok(0)
        }
        PluginsCmd::Search { query } => {
            let rows = plugins::search(&cwd, &cfg, &query);
            if a.json {
                println!("{}", serde_json::json!({"results": rows}));
            } else if rows.is_empty() {
                println!("no plugins match `{query}`");
            } else {
                for p in &rows {
                    println!(
                        "{:<18} v{:<8} {:<9} {}",
                        p.name,
                        p.version,
                        if p.installed {
                            if p.enabled { "installed" } else { "disabled" }
                        } else {
                            "catalog"
                        },
                        p.description
                    );
                }
            }
            Ok(0)
        }
        PluginsCmd::Install { name, path, url } => {
            match plugins::install(&cwd, &cfg, name.as_deref(), path.as_deref(), url.as_deref()) {
                Ok(info) => {
                    if a.json {
                        println!("{}", serde_json::json!({"installed": info}));
                    } else {
                        eprintln!(
                            "installed plugin `{}` v{} (skills={}, hooks={}, mcp={}) → {}",
                            info.name, info.version, info.skills, info.hooks, info.mcp, info.path
                        );
                    }
                    Ok(0)
                }
                Err(e) => {
                    eprintln!("plugins install error: {e}");
                    Ok(2)
                }
            }
        }
        PluginsCmd::Remove { name } => match plugins::remove(&cwd, &cfg, &name) {
            Ok(removed) => {
                println!("{}", serde_json::json!({"removed": removed}));
                Ok(0)
            }
            Err(e) => {
                eprintln!("plugins remove error: {e}");
                Ok(2)
            }
        },
        PluginsCmd::Enable { name } => match plugins::set_enabled(&cfg, &name, true) {
            Ok(p) => {
                println!("{}", serde_json::json!({"plugin": p}));
                Ok(0)
            }
            Err(e) => {
                eprintln!("plugins enable error: {e}");
                Ok(2)
            }
        },
        PluginsCmd::Disable { name } => match plugins::set_enabled(&cfg, &name, false) {
            Ok(p) => {
                println!("{}", serde_json::json!({"plugin": p}));
                Ok(0)
            }
            Err(e) => {
                eprintln!("plugins disable error: {e}");
                Ok(2)
            }
        },
    }
}
