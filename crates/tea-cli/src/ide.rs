//! CLI surface for workspace intelligence and extensions:
//! `te search files|content`, `te skills ...`, `te plugins ...`.
//! Thin wrappers over `tea_workspace::{index, skills, plugins}`.

use clap::{Args, Subcommand};
use std::path::PathBuf;
use tea_workspace::{index, plugins, skills, sources};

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
                let rows: Vec<serde_json::Value> = files.iter().map(|f| serde_json::json!({"path": f.path, "score": f.score})).collect();
                println!("{}", serde_json::json!({"files": rows, "indexed": idx.file_count(), "truncated": idx.is_truncated()}));
            } else {
                for f in &files {
                    println!("{}", f.path);
                }
                eprintln!("{} of {} indexed file(s){}", files.len(), idx.file_count(), if idx.is_truncated() { " (index truncated)" } else { "" });
            }
            Ok(0)
        }
        SearchCmd::Symbols { query, limit } => {
            let idx = tea_workspace::symbols::SymbolIndex::build(&cwd);
            let limit = limit.clamp(1, 500);
            let symbols = idx.search(&query, limit);
            if a.json {
                println!("{}", serde_json::json!({"symbols": symbols, "indexed": idx.len(), "files": idx.file_count()}));
            } else {
                for s in &symbols {
                    println!("{}:{}:{} {} {}", s.path, s.line, s.col, s.kind, s.name);
                }
                eprintln!("{} symbol(s) of {} indexed in {} file(s)", symbols.len(), idx.len(), idx.file_count());
            }
            Ok(0)
        }
        SearchCmd::Content { query, case_sensitive, regex, max } => match index::search_content(&cwd, &query, case_sensitive, regex, max.clamp(1, 1000)) {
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
                    eprintln!("{} match(es), {} file(s) scanned{}", res.matches.len(), res.files_scanned, if res.truncated { " (truncated)" } else { "" });
                }
                Ok(0)
            }
            Err(e) => {
                eprintln!("search error: {e}");
                Ok(2)
            }
        },
    }
}

/// `te sessions search <query>`: full-text search across session event logs
/// in the Tea home (`~/.tea/projects/<project-key>/sessions/*/events.jsonl`)
/// and legacy `<workspace>/.tea/sessions/*/events.jsonl`.
pub fn sessions_search(cwd: Option<PathBuf>, query: &str, limit: usize, json: bool) -> anyhow::Result<i32> {
    let cwd = workspace_dir(cwd)?;
    // Consolidate legacy workspace sessions into the Tea home (best effort).
    let _ = tea_workspace::sessions::migrate_legacy_sessions(&cwd);
    let hits = tea_workspace::sessions::search_sessions(&cwd, query, limit);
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
    let cfg = tea_workspace::config_dir();
    match a.cmd {
        SkillsCmd::List => {
            let rows = skills::list_installed(&cwd, &cfg);
            if a.json {
                println!("{}", serde_json::json!({"skills": rows}));
            } else if rows.is_empty() {
                println!("no skills installed (try `te skills search`)");
            } else {
                for s in &rows {
                    println!("{:<24} [{}] {}", s.name, s.source, s.description);
                }
            }
            Ok(0)
        }
        SkillsCmd::Search { query } => {
            let rows = skills::search_all(&cwd, &cfg, &query, tea_workspace::home_dir().as_deref());
            if a.json {
                println!("{}", serde_json::json!({"results": rows}));
            } else if rows.is_empty() {
                println!("no skills match `{query}`");
            } else {
                for s in &rows {
                    println!("{:<24} {:<8} {}", s.name, if s.installed { "installed" } else { "catalog" }, s.description);
                }
            }
            Ok(0)
        }
        SkillsCmd::Install { name, path, url } => match skills::install(&cwd, &cfg, name.as_deref(), path.as_deref(), url.as_deref()) {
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
        },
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
    let cfg = tea_workspace::config_dir();
    match a.cmd {
        PluginsCmd::List => {
            let rows = plugins::list(&cwd, &cfg);
            if a.json {
                println!("{}", serde_json::json!({"plugins": rows}));
            } else if rows.is_empty() {
                println!("no plugins installed (try `te plugins search`)");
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
            let rows = plugins::search_all(&cwd, &cfg, &query, tea_workspace::home_dir().as_deref());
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
                            if p.enabled {
                                "installed"
                            } else {
                                "disabled"
                            }
                        } else {
                            "catalog"
                        },
                        p.description
                    );
                }
            }
            Ok(0)
        }
        PluginsCmd::Install { name, path, url } => match plugins::install(&cwd, &cfg, name.as_deref(), path.as_deref(), url.as_deref()) {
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
        },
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

// ─────────────────────────── skill / plugin repositories (sources) ───────────────────────────

#[derive(Args)]
pub struct SourcesCli {
    #[command(subcommand)]
    cmd: SourcesCmd,
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum SourcesCmd {
    /// List connected repositories and the built-in Claude Code / Codex / DeepSeek presets
    List,
    /// Connect one or more repositories (https:// or git@ URL, owner/repo, preset id, or
    /// local folder); multiple targets are fetched in parallel (batch connect)
    Add {
        #[arg(required = true)]
        targets: Vec<String>,
        #[arg(long)]
        ecosystem: Option<String>,
    },
    /// Disconnect a repository (remote clones are removed; installed skills/plugins stay)
    Remove { id: String },
    /// Refresh one repository (git pull) or all of them
    Refresh { id: Option<String> },
    /// List skills and plugins offered by connected repositories
    Catalog {
        #[arg(default_value = "")]
        query: String,
    },
}

pub fn sources_cmd(a: SourcesCli) -> anyhow::Result<i32> {
    let cfg = tea_workspace::config_dir();
    match a.cmd {
        SourcesCmd::List => {
            let sources = sources::list_sources(&cfg);
            let presets = sources::presets(&cfg);
            if a.json {
                println!("{}", serde_json::json!({"sources": sources, "presets": presets}));
            } else {
                for p in &presets {
                    println!("{:<10} {:<26} {:<9} {}", if p.connected { "connected" } else { "preset" }, p.id, p.ecosystem, p.url);
                }
                for s in &sources {
                    println!(
                        "{:<10} {:<26} {:<9} skills={} plugins={}  {}",
                        if s.remote { "remote" } else { "local" },
                        s.id,
                        s.ecosystem,
                        s.skills,
                        s.plugins,
                        s.path
                    );
                }
                if sources.is_empty() {
                    println!("no repositories connected (try `te sources add claude-plugins-official`)");
                }
            }
            Ok(0)
        }
        SourcesCmd::Add { targets, ecosystem } => {
            let verbose = !a.json;
            let results = sources::add_sources(&cfg, &targets, ecosystem.as_deref(), &|ev| {
                if verbose {
                    if let sources::SourceBatchEvent::Started { target, .. } = ev {
                        eprintln!("connecting `{target}` …");
                    }
                }
            });
            let mut failed = 0usize;
            let mut rows = Vec::new();
            for (target, result) in targets.iter().zip(results) {
                match result {
                    Ok(rec) => {
                        if verbose {
                            eprintln!(
                                "connected `{}` ({}, {}): {} skills, {} plugins → {}",
                                rec.name, rec.kind, rec.ecosystem, rec.skills, rec.plugins, rec.path
                            );
                        }
                        rows.push(serde_json::json!({"target": target, "ok": true, "source": rec}));
                    }
                    Err(e) => {
                        failed += 1;
                        eprintln!("sources add `{target}` error: {e}");
                        rows.push(serde_json::json!({"target": target, "ok": false, "error": e}));
                    }
                }
            }
            if a.json {
                println!("{}", serde_json::json!({"results": rows}));
            }
            Ok(if failed > 0 { 2 } else { 0 })
        }
        SourcesCmd::Remove { id } => match sources::remove_source(&cfg, &id) {
            Ok(()) => {
                println!("{}", serde_json::json!({"removed": id}));
                Ok(0)
            }
            Err(e) => {
                eprintln!("sources remove error: {e}");
                Ok(2)
            }
        },
        SourcesCmd::Refresh { id } => {
            let ids: Vec<String> = match id {
                Some(id) => vec![id],
                None => sources::list_sources(&cfg).into_iter().map(|s| s.id).collect(),
            };
            let mut ok = 0;
            let mut failed = 0;
            let mut out = Vec::new();
            for id in &ids {
                match sources::refresh_source(&cfg, id) {
                    Ok(rec) => {
                        ok += 1;
                        out.push(serde_json::json!({"source": rec}));
                    }
                    Err(e) => {
                        failed += 1;
                        eprintln!("sources refresh `{id}` error: {e}");
                    }
                }
            }
            if a.json {
                println!("{}", serde_json::json!({"refreshed": out, "ok": ok, "failed": failed}));
            } else if ids.is_empty() {
                println!("no repositories connected");
            }
            Ok(if failed > 0 { 2 } else { 0 })
        }
        SourcesCmd::Catalog { query } => {
            let cat = sources::catalog(&cfg);
            let q = query.trim().to_lowercase();
            let match_q = |hay: &str| q.is_empty() || q.split_whitespace().all(|t| hay.to_lowercase().contains(t));
            let skills: Vec<&sources::SourceSkill> = cat.skills.iter().filter(|s| match_q(&format!("{} {} {}", s.name, s.description, s.ecosystem))).collect();
            let plugins: Vec<&sources::SourcePlugin> =
                cat.plugins.iter().filter(|p| match_q(&format!("{} {} {}", p.name, p.description, p.ecosystem))).collect();
            if a.json {
                println!("{}", serde_json::json!({"skills": skills, "plugins": plugins, "warnings": cat.warnings}));
            } else {
                for s in &skills {
                    println!("skill  {:<28} {:<9} {}  [{}]", s.name, s.ecosystem, s.description, s.source_name);
                }
                for p in &plugins {
                    println!(
                        "plugin {:<28} {:<9} skills={} hooks={} mcp={}  [{}] {}",
                        p.name, p.ecosystem, p.skills, p.hooks, p.mcp, p.source_name, p.description
                    );
                }
                if skills.is_empty() && plugins.is_empty() {
                    println!("nothing in the connected repositories (try `te sources add claude-skills`)");
                }
                for w in &cat.warnings {
                    eprintln!("warning: {w}");
                }
            }
            Ok(0)
        }
    }
}
