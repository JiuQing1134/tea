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

/// Options for `te sessions search`.
pub struct SessionSearchArgs {
    pub cwd: Option<PathBuf>,
    pub query: String,
    /// Restrict the search to one session id.
    pub session: Option<String>,
    /// Comma-separated field names (`title,user,assistant,thinking,tool_name,tool_args`).
    pub fields: Option<String>,
    /// Also return per-document hits for each matching session.
    pub within: bool,
    /// Print one JSON frame per line (`session_hits`, `within_session`, `done`).
    pub stream: bool,
    pub limit: usize,
    pub json: bool,
}

/// JSON shape of a session hit: a superset of the legacy
/// `tea_workspace::sessions::SessionHit` (`session_id`, `seq`, `kind`,
/// `snippet`) so existing consumers keep working.
fn session_hit_json(h: &tea_search::SessionHit) -> serde_json::Value {
    serde_json::json!({
        "session_id": h.session_id,
        "seq": h.best_seq,
        "kind": h.kind,
        "snippet": h.snippet,
        "score": h.score,
        "title": h.title,
        "updated_at": h.updated_at,
        "spans": h.spans,
        "snippet_start": h.snippet_start,
        "best_seq": h.best_seq,
        "match_count": h.match_count,
    })
}

/// One streaming frame as JSON (tagged with `"type": "session_hits" |
/// "within_session" | "done"`).
fn search_frame_json(frame: &tea_search::SearchFrame) -> serde_json::Value {
    match frame {
        tea_search::SearchFrame::SessionHits { hits, total_estimate } => serde_json::json!({
            "type": "session_hits",
            "hits": hits.iter().map(session_hit_json).collect::<Vec<_>>(),
            "total_estimate": total_estimate,
        }),
        tea_search::SearchFrame::WithinSession { session_id, hits } => serde_json::json!({
            "type": "within_session",
            "session_id": session_id,
            "hits": hits,
        }),
        tea_search::SearchFrame::Done { elapsed_ms, truncated } => serde_json::json!({
            "type": "done",
            "elapsed_ms": elapsed_ms,
            "truncated": truncated,
        }),
    }
}

fn parse_search_fields(raw: Option<&str>) -> anyhow::Result<Option<Vec<tea_search::Field>>> {
    let Some(raw) = raw else { return Ok(None) };
    let mut fields: Vec<tea_search::Field> = Vec::new();
    for name in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let field = tea_search::Field::from_str(name)
            .ok_or_else(|| anyhow::anyhow!("unknown search field `{name}` (expected title, user, assistant, thinking, tool_name, tool_args)"))?;
        if !fields.contains(&field) {
            fields.push(field);
        }
    }
    Ok((!fields.is_empty()).then_some(fields))
}

fn build_search_request(args: &SessionSearchArgs) -> anyhow::Result<tea_search::SearchRequest> {
    let mut req = tea_search::SearchRequest::new(args.query.clone());
    req.session_filter = args.session.clone().filter(|s| !s.is_empty());
    req.fields = parse_search_fields(args.fields.as_deref())?;
    req.limit = args.limit;
    req.include_within = args.within;
    Ok(req)
}

/// Run a search through the persistent index (falling back to a linear scan
/// when the index cannot be opened), forwarding every [`tea_search::SearchFrame`] to `out`.
fn run_session_search(
    cwd: &std::path::Path,
    req: &tea_search::SearchRequest,
    sources: &[tea_search::SessionSource],
    out: &mut dyn FnMut(tea_search::SearchFrame),
) -> Result<(), tea_search::SearchError> {
    let index_dir = tea_search::default_index_dir(&tea_config::default_config_dir(), cwd);
    match tea_search::SessionSearch::open(&index_dir) {
        Ok(engine) => {
            // Best-effort incremental sync before searching.
            let _ = engine.sync(sources);
            engine.search(req, sources, out)
        }
        Err(_) => tea_search::scan_search(sources, req, out),
    }
}

/// `te sessions search <query>`: full-text search across session event logs
/// in the Tea home (`~/.tea/projects/<project-key>/sessions/*/events.jsonl`)
/// and legacy `<workspace>/.tea/sessions/*/events.jsonl`.
#[allow(dead_code)]
pub fn sessions_search(cwd: Option<PathBuf>, query: &str, limit: usize, json: bool) -> anyhow::Result<i32> {
    sessions_search_ex(SessionSearchArgs { cwd, query: query.to_string(), session: None, fields: None, within: false, stream: false, limit, json })
}

/// `te sessions search` with filters, within-session hits and streaming frames.
pub fn sessions_search_ex(args: SessionSearchArgs) -> anyhow::Result<i32> {
    let req = build_search_request(&args)?;
    let cwd = workspace_dir(args.cwd)?;
    // Consolidate legacy workspace sessions into the Tea home (best effort).
    let _ = tea_workspace::sessions::migrate_legacy_sessions(&cwd);
    let sources: Vec<tea_search::SessionSource> =
        tea_workspace::sessions::list_session_dirs(&cwd).into_iter().map(|s| tea_search::SessionSource { session_id: s.id, events_path: s.events }).collect();

    if args.stream {
        run_session_search(&cwd, &req, &sources, &mut |frame| {
            println!("{}", search_frame_json(&frame));
        })?;
        return Ok(0);
    }

    let mut hits: Vec<tea_search::SessionHit> = Vec::new();
    let mut within: Vec<(String, Vec<tea_search::WithinHit>)> = Vec::new();
    run_session_search(&cwd, &req, &sources, &mut |frame| match frame {
        tea_search::SearchFrame::SessionHits { hits: batch, .. } => hits.extend(batch),
        tea_search::SearchFrame::WithinSession { session_id, hits: docs } => within.push((session_id, docs)),
        tea_search::SearchFrame::Done { .. } => {}
    })?;

    if args.json {
        let hit_values: Vec<serde_json::Value> = hits.iter().map(session_hit_json).collect();
        let mut obj = serde_json::Map::new();
        obj.insert("hits".to_string(), serde_json::Value::Array(hit_values));
        if args.within {
            let within_map: serde_json::Map<String, serde_json::Value> =
                within.iter().map(|(sid, docs)| (sid.clone(), serde_json::to_value(docs).unwrap_or(serde_json::Value::Null))).collect();
            obj.insert("within".to_string(), serde_json::Value::Object(within_map));
        }
        println!("{}", serde_json::Value::Object(obj));
    } else if hits.is_empty() {
        println!("no session matches for `{}`", args.query);
    } else {
        for h in &hits {
            println!("{}  {}  {}  {}", h.session_id, h.best_seq, h.kind, h.snippet);
        }
        if args.within {
            for (_, docs) in &within {
                for d in docs {
                    println!("  {}  {}  {}", d.seq, d.field, d.snippet);
                }
            }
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
    /// Remove a skill (deletes a Tea-installed copy; hides project / external / repo skills without deleting their source files)
    Remove { name: String },
}

/// Short source label recorded on the audit artifact of an installed
/// skill/plugin (bundled name, local path, or url).
fn install_source_label(name: &Option<String>, path: &Option<String>, url: &Option<String>) -> Option<String> {
    if let Some(u) = url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(u.to_string())
    } else if let Some(p) = path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p.to_string())
    } else if name.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_some() {
        Some("bundled".to_string())
    } else {
        None
    }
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
                // Audit gate: check the installed skill content before reporting
                // success (skipped for the offline mock provider).
                let dir = cfg.join("skills").join(&info.name);
                let source = install_source_label(&name, &path, &url);
                let gate = crate::audit_gate::gate_install(tea_audit::AuditKind::Skill, &info.name, source.as_deref(), &dir);
                let gate_code = crate::audit_gate::report_install_gate(&gate, a.json);
                if gate_code != 0 {
                    if a.json {
                        println!("{}", serde_json::json!({"ok": false, "blocked": true, "installed": info}));
                    }
                    return Ok(gate_code);
                }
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
        SkillsCmd::Remove { name } => match skills::remove_with_home(&cwd, &cfg, &name, tea_workspace::home_dir().as_deref()) {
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
    /// Remove a plugin (deletes a Tea-installed copy; hides Claude Code / Codex / repository entries without deleting their source files)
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
                let dir = {
                    let p = PathBuf::from(&info.path);
                    if p.is_dir() {
                        p
                    } else {
                        cfg.join("plugins").join(&info.name)
                    }
                };
                let source = install_source_label(&name, &path, &url);
                let gate = crate::audit_gate::gate_install(tea_audit::AuditKind::Plugin, &info.name, source.as_deref(), &dir);
                let gate_code = crate::audit_gate::report_install_gate(&gate, a.json);
                if gate_code != 0 {
                    // Third-party plugins stay disabled until the user reviews the
                    // blocked audit and enables the plugin explicitly.
                    let _ = plugins::set_enabled(&cfg, &info.name, false);
                    if a.json {
                        println!("{}", serde_json::json!({"ok": false, "blocked": true, "installed": info}));
                    }
                    return Ok(gate_code);
                }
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
        PluginsCmd::Remove { name } => match plugins::remove_with_home(&cwd, &cfg, &name, tea_workspace::home_dir().as_deref()) {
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

/// Repository scope for `te sources` commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum ScopeArg {
    Skills,
    Plugins,
}

impl ScopeArg {
    fn as_str(self) -> &'static str {
        match self {
            ScopeArg::Skills => sources::SCOPE_SKILLS,
            ScopeArg::Plugins => sources::SCOPE_PLUGINS,
        }
    }
}

#[derive(Args)]
pub struct SourcesCli {
    #[command(subcommand)]
    cmd: SourcesCmd,
    /// Restrict to one repository scope: `skills` or `plugins` (default: all).
    /// For `add`: presets keep their own scope, local folders are classified by
    /// detected kind, other remote URLs default to `skills`.
    #[arg(long, global = true, value_enum)]
    scope: Option<ScopeArg>,
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum SourcesCmd {
    /// List connected repositories and the built-in Claude Code / Codex / DeepSeek presets
    List,
    /// Connect one or more repositories (GitHub https:// or git@ URL, owner/repo, preset id,
    /// or local folder). Remote repositories store the URL only (no clone/download);
    /// browsing and installing fetch small metadata / only the selected entry on demand.
    Add {
        #[arg(required = true)]
        targets: Vec<String>,
        #[arg(long)]
        ecosystem: Option<String>,
    },
    /// Disconnect a repository (metadata cache is removed; installed skills/plugins stay)
    Remove { id: String },
    /// Refresh one repository (remote metadata refetch or local rescan) or all of them
    Refresh { id: Option<String> },
    /// List skills and plugins offered by connected repositories
    Catalog {
        #[arg(default_value = "")]
        query: String,
    },
}

pub fn sources_cmd(a: SourcesCli) -> anyhow::Result<i32> {
    let cfg = tea_workspace::config_dir();
    let scope_str = a.scope.map(|s| s.as_str());
    match a.cmd {
        SourcesCmd::List => {
            let sources = match scope_str {
                Some(s) => sources::list_sources_scoped(&cfg, s),
                None => sources::list_sources(&cfg),
            };
            let presets = match scope_str {
                Some(s) => sources::presets_scoped(&cfg, s),
                None => sources::presets(&cfg),
            };
            if a.json {
                println!("{}", serde_json::json!({"sources": sources, "presets": presets}));
            } else {
                for p in &presets {
                    println!("{:<10} {:<26} {:<9} {:<7} {}", if p.connected { "connected" } else { "preset" }, p.id, p.scope, p.ecosystem, p.url);
                }
                for s in &sources {
                    let loc = if s.remote && s.path.is_empty() { s.url.clone() } else { s.path.clone() };
                    println!(
                        "{:<10} {:<26} {:<9} {:<7} skills={} plugins={}  {}",
                        if s.remote { "remote" } else { "local" },
                        s.id,
                        s.scope,
                        s.ecosystem,
                        s.skills,
                        s.plugins,
                        loc
                    );
                }
                if sources.is_empty() {
                    println!("no repositories connected (try `te sources add claude-skills --scope skills` or `te sources add claude-plugins-official --scope plugins`)");
                }
            }
            Ok(0)
        }
        SourcesCmd::Add { targets, ecosystem } => {
            let verbose = !a.json;
            let on_event = |ev: sources::SourceBatchEvent| {
                if verbose {
                    if let sources::SourceBatchEvent::Started { target, .. } = ev {
                        eprintln!("connecting `{target}` …");
                    }
                }
            };
            let results = match scope_str {
                Some(s) => sources::add_sources_scoped(&cfg, &targets, ecosystem.as_deref(), s, &on_event),
                None => sources::add_sources(&cfg, &targets, ecosystem.as_deref(), &on_event),
            };
            let mut failed = 0usize;
            let mut rows = Vec::new();
            for (target, result) in targets.iter().zip(results) {
                match result {
                    Ok(rec) => {
                        if verbose {
                            let loc = if rec.remote && rec.path.is_empty() { rec.url.clone() } else { rec.path.clone() };
                            eprintln!(
                                "connected `{}` ({}, {}, scope={}): {} skills, {} plugins → {}",
                                rec.name, rec.kind, rec.ecosystem, rec.scope, rec.skills, rec.plugins, loc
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
        SourcesCmd::Remove { id } => {
            let res = match scope_str {
                Some(s) => sources::remove_source_scoped(&cfg, s, &id),
                None => sources::remove_source(&cfg, &id),
            };
            match res {
                Ok(()) => {
                    println!("{}", serde_json::json!({"removed": id, "scope": scope_str}));
                    Ok(0)
                }
                Err(e) => {
                    eprintln!("sources remove error: {e}");
                    Ok(2)
                }
            }
        }
        SourcesCmd::Refresh { id } => {
            // (scope, id) jobs; an empty scope means an unresolved legacy id whose
            // error comes from `refresh_source`.
            let mut jobs: Vec<(String, String)> = Vec::new();
            match (scope_str, id) {
                (Some(s), Some(id)) => jobs.push((s.to_string(), id)),
                (Some(s), None) => jobs.extend(sources::list_sources_scoped(&cfg, s).into_iter().map(|r| (s.to_string(), r.id))),
                (None, Some(id)) => match sources::list_sources(&cfg).into_iter().find(|r| r.id == id) {
                    Some(rec) => jobs.push((rec.scope, rec.id)),
                    None => jobs.push((String::new(), id)),
                },
                (None, None) => jobs.extend(sources::list_sources(&cfg).into_iter().map(|r| (r.scope, r.id))),
            }
            let mut ok = 0usize;
            let mut failed = 0usize;
            let mut out = Vec::new();
            for (job_scope, id) in &jobs {
                let res = if job_scope.is_empty() { sources::refresh_source(&cfg, id) } else { sources::refresh_source_scoped(&cfg, job_scope, id) };
                match res {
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
            } else if jobs.is_empty() {
                println!("no repositories connected");
            }
            Ok(if failed > 0 { 2 } else { 0 })
        }
        SourcesCmd::Catalog { query } => {
            let cat = match scope_str {
                Some(s) if s == sources::SCOPE_SKILLS => sources::catalog_skills(&cfg),
                Some(_) => sources::catalog_plugins(&cfg),
                None => sources::catalog(&cfg),
            };
            let q = query.trim().to_lowercase();
            let match_q = |hay: &str| q.is_empty() || q.split_whitespace().all(|t| hay.to_lowercase().contains(t));
            let skills: Vec<&sources::SourceSkill> = cat.skills.iter().filter(|s| match_q(&format!("{} {} {}", s.name, s.description, s.ecosystem))).collect();
            let plugins: Vec<&sources::SourcePlugin> =
                cat.plugins.iter().filter(|p| match_q(&format!("{} {} {}", p.name, p.description, p.ecosystem))).collect();
            if a.json {
                println!("{}", serde_json::json!({"skills": skills, "plugins": plugins, "warnings": cat.warnings, "scope": scope_str}));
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
                    println!("nothing in the connected repositories (try `te sources add claude-skills --scope skills`)");
                }
                for w in &cat.warnings {
                    eprintln!("warning: {w}");
                }
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::Path;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tea_cli_ide_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Restores process-wide environment variables when dropped.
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

    #[test]
    fn cli_skills_remove_hides_external_and_deletes_tea_installed() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmp_dir("skills_remove");
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        let home = root.join("home");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let _env = EnvRestore::set(&[("TEA_CONFIG_DIR", cfg.as_path()), ("HOME", home.as_path()), ("USERPROFILE", home.as_path())]);

        // External Claude Code skill: `te skills remove` hides it and returns success (0).
        let ext_dir = home.join(".claude/skills/ext-cli");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(ext_dir.join("SKILL.md"), "---\nname: ext-cli\ndescription: from claude\n---\n").unwrap();
        assert!(tea_workspace::skills::search_all(&ws, &cfg, "", Some(&home)).iter().any(|e| e.name == "ext-cli"));
        let code = skills_cmd(SkillsCli { cmd: SkillsCmd::Remove { name: "ext-cli".into() }, cwd: Some(ws.clone()), json: true }).unwrap();
        assert_eq!(code, 0);
        assert!(ext_dir.join("SKILL.md").is_file(), "external source file must survive");
        assert!(cfg.join("hidden_config.json").is_file(), "hidden registry written into the isolated TEA_CONFIG_DIR");
        assert!(tea_workspace::skills::search_all(&ws, &cfg, "", Some(&home)).iter().all(|e| e.name != "ext-cli"));
        assert!(tea_workspace::skills::list_installed(&ws, &cfg).iter().all(|s| s.name != "ext-cli"));

        // Tea-installed bundled skill: directory is deleted on disk as before.
        tea_workspace::skills::install(&ws, &cfg, Some("commit-message"), None, None).unwrap();
        assert!(cfg.join("skills/commit-message/SKILL.md").is_file());
        let code = skills_cmd(SkillsCli { cmd: SkillsCmd::Remove { name: "commit-message".into() }, cwd: Some(ws.clone()), json: true }).unwrap();
        assert_eq!(code, 0);
        assert!(!cfg.join("skills/commit-message").exists(), "Tea-installed skill directory must be deleted");
        // Removing it again reports the existing error path (exit code 2).
        let code = skills_cmd(SkillsCli { cmd: SkillsCmd::Remove { name: "commit-message".into() }, cwd: Some(ws.clone()), json: true }).unwrap();
        assert_eq!(code, 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cli_plugins_remove_hides_external_and_deletes_tea_installed() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmp_dir("plugins_remove");
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        let home = root.join("home");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let _env = EnvRestore::set(&[("TEA_CONFIG_DIR", cfg.as_path()), ("HOME", home.as_path()), ("USERPROFILE", home.as_path())]);

        // External Claude Code plugin: `te plugins remove` hides it and returns success (0).
        let plug = home.join(".claude/plugins/cache/demo-market/demo-plug/1.0.0");
        std::fs::create_dir_all(plug.join(".claude-plugin")).unwrap();
        std::fs::write(plug.join(".claude-plugin/plugin.json"), r#"{"name":"demo-plug","description":"From Claude","version":"1.0.0"}"#).unwrap();
        std::fs::create_dir_all(home.join(".claude/plugins")).unwrap();
        std::fs::write(
            home.join(".claude/plugins/installed_plugins.json"),
            format!(r#"{{"version":2,"plugins":{{"demo-plug@demo-market":[{{"installPath":{:?}}}]}}}}"#, plug.to_string_lossy()),
        )
        .unwrap();
        assert!(tea_workspace::plugins::search_all(&ws, &cfg, "", Some(&home)).iter().any(|p| p.name == "demo-plug"));
        let code = plugins_cmd(PluginsCli { cmd: PluginsCmd::Remove { name: "demo-plug".into() }, cwd: Some(ws.clone()), json: true }).unwrap();
        assert_eq!(code, 0);
        assert!(plug.join(".claude-plugin/plugin.json").is_file(), "external plugin source must survive");
        assert!(cfg.join("hidden_config.json").is_file());
        assert!(tea_workspace::plugins::search_all(&ws, &cfg, "", Some(&home)).iter().all(|p| p.name != "demo-plug"));

        // Tea-installed bundled plugin: directory is deleted on disk as before.
        tea_workspace::plugins::install(&ws, &cfg, Some("review-kit"), None, None).unwrap();
        assert!(cfg.join("plugins/review-kit/plugin.json").is_file());
        let code = plugins_cmd(PluginsCli { cmd: PluginsCmd::Remove { name: "review-kit".into() }, cwd: Some(ws.clone()), json: true }).unwrap();
        assert_eq!(code, 0);
        assert!(!cfg.join("plugins/review-kit").exists(), "Tea-installed plugin directory must be deleted");
        let code = plugins_cmd(PluginsCli { cmd: PluginsCmd::Remove { name: "review-kit".into() }, cwd: Some(ws.clone()), json: true }).unwrap();
        assert_eq!(code, 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cli_sources_supports_scoped_add_list_catalog_remove_refresh() {
        let _guard = crate::CLI_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmp_dir("sources_scope");
        let cfg = root.join("cfg");
        let home = root.join("home");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let _env = EnvRestore::set(&[("TEA_CONFIG_DIR", cfg.as_path()), ("HOME", home.as_path()), ("USERPROFILE", home.as_path())]);
        // Local skills repo.
        let skills_repo = root.join("skill-repo");
        std::fs::create_dir_all(skills_repo.join("skills/cli-one")).unwrap();
        std::fs::write(skills_repo.join("skills/cli-one/SKILL.md"), "---\nname: cli-one\ndescription: cli skill\n---\n").unwrap();
        // Local plugin marketplace repo.
        let plugin_repo = root.join("plugin-repo");
        std::fs::create_dir_all(plugin_repo.join(".claude-plugin")).unwrap();
        std::fs::write(
            plugin_repo.join(".claude-plugin/marketplace.json"),
            r#"{"name":"cli-market","plugins":[{"name":"cli-plug","description":"cli plugin","source":"./plugins/cli-plug"}]}"#,
        )
        .unwrap();
        std::fs::create_dir_all(plugin_repo.join("plugins/cli-plug/.claude-plugin")).unwrap();
        std::fs::write(plugin_repo.join("plugins/cli-plug/.claude-plugin/plugin.json"), r#"{"name":"cli-plug","version":"0.2.0","description":"cli plugin"}"#)
            .unwrap();

        let cmd = |cmd: SourcesCmd, scope: Option<ScopeArg>| sources_cmd(SourcesCli { cmd, scope, json: true }).unwrap();

        // Add the skill repo into skills scope, and the same repo into plugins scope as an independent record.
        let code = cmd(SourcesCmd::Add { targets: vec![skills_repo.to_string_lossy().to_string()], ecosystem: None }, Some(ScopeArg::Skills));
        assert_eq!(code, 0);
        let code = cmd(SourcesCmd::Add { targets: vec![skills_repo.to_string_lossy().to_string()], ecosystem: None }, Some(ScopeArg::Plugins));
        assert_eq!(code, 0);
        let skills_list = tea_workspace::sources::list_sources_scoped(&cfg, "skills");
        let plugins_list = tea_workspace::sources::list_sources_scoped(&cfg, "plugins");
        assert_eq!(skills_list.len(), 1);
        assert_eq!(plugins_list.len(), 1);
        assert_eq!(skills_list[0].scope, "skills");
        assert_eq!(plugins_list[0].scope, "plugins");
        assert_ne!(skills_list[0].id, plugins_list[0].id, "same repo gets distinct ids per scope");

        // Add the plugin repo into plugins scope (explicit), plus another marketplace without --scope
        // to verify the default scope inference (local marketplace → plugins).
        let code = cmd(SourcesCmd::Add { targets: vec![plugin_repo.to_string_lossy().to_string()], ecosystem: None }, Some(ScopeArg::Plugins));
        assert_eq!(code, 0);
        assert_eq!(tea_workspace::sources::list_sources_scoped(&cfg, "plugins").len(), 2);
        let other_plugin_repo = root.join("plugin-repo-2");
        std::fs::create_dir_all(other_plugin_repo.join(".claude-plugin")).unwrap();
        std::fs::write(
            other_plugin_repo.join(".claude-plugin/marketplace.json"),
            r#"{"name":"cli-market-2","plugins":[{"name":"cli-plug-2","description":"second","source":"./plugins/cli-plug-2"}]}"#,
        )
        .unwrap();
        std::fs::create_dir_all(other_plugin_repo.join("plugins/cli-plug-2/.claude-plugin")).unwrap();
        std::fs::write(other_plugin_repo.join("plugins/cli-plug-2/.claude-plugin/plugin.json"), r#"{"name":"cli-plug-2","version":"0.1.0"}"#).unwrap();
        let code = cmd(SourcesCmd::Add { targets: vec![other_plugin_repo.to_string_lossy().to_string()], ecosystem: None }, None);
        assert_eq!(code, 0);
        assert_eq!(tea_workspace::sources::list_sources_scoped(&cfg, "plugins").len(), 3, "local marketplace defaults to the plugins scope");
        assert_eq!(tea_workspace::sources::list_sources_scoped(&cfg, "skills").len(), 1);

        // Scoped list commands return 0; state above reflects the scoped semantics.
        assert_eq!(cmd(SourcesCmd::List, Some(ScopeArg::Skills)), 0);
        assert_eq!(cmd(SourcesCmd::List, Some(ScopeArg::Plugins)), 0);
        assert_eq!(cmd(SourcesCmd::List, None), 0);

        // Catalog per scope: skills scope shows only skills; plugins scope shows only plugins.
        let scat = tea_workspace::sources::catalog_skills(&cfg);
        assert!(scat.skills.iter().any(|s| s.name == "cli-one"));
        assert!(scat.plugins.is_empty());
        let pcat = tea_workspace::sources::catalog_plugins(&cfg);
        assert!(pcat.plugins.iter().any(|p| p.name == "cli-plug"));
        assert!(pcat.plugins.iter().any(|p| p.name == "cli-plug-2"));
        assert!(pcat.skills.is_empty());
        assert_eq!(cmd(SourcesCmd::Catalog { query: String::new() }, Some(ScopeArg::Skills)), 0);
        assert_eq!(cmd(SourcesCmd::Catalog { query: String::new() }, Some(ScopeArg::Plugins)), 0);
        assert_eq!(cmd(SourcesCmd::Catalog { query: String::new() }, None), 0);

        // Refresh only the skills scope: add a second skill, refresh all records of that scope.
        std::fs::create_dir_all(skills_repo.join("skills/cli-two")).unwrap();
        std::fs::write(skills_repo.join("skills/cli-two/SKILL.md"), "---\nname: cli-two\ndescription: second skill\n---\n").unwrap();
        assert_eq!(cmd(SourcesCmd::Refresh { id: None }, Some(ScopeArg::Skills)), 0);
        let refreshed_skills = tea_workspace::sources::list_sources_scoped(&cfg, "skills");
        assert_eq!(refreshed_skills[0].skills, 2);
        let plugins_before = tea_workspace::sources::list_sources_scoped(&cfg, "plugins");
        let first_plugin_id = plugins_before.iter().find(|s| s.url.ends_with("plugin-repo")).unwrap().id.clone();
        assert_eq!(cmd(SourcesCmd::Refresh { id: Some(first_plugin_id) }, Some(ScopeArg::Plugins)), 0);
        assert_eq!(tea_workspace::sources::list_sources_scoped(&cfg, "skills")[0].skills, 2, "refreshing plugins does not refresh skills records");

        // Remove the skills-scope record of skills_repo only; the same-URL record in plugins scope survives.
        let skills_id = refreshed_skills[0].id.clone();
        assert_eq!(cmd(SourcesCmd::Remove { id: skills_id }, Some(ScopeArg::Skills)), 0);
        assert!(tea_workspace::sources::list_sources_scoped(&cfg, "skills").is_empty());
        assert!(
            tea_workspace::sources::list_sources_scoped(&cfg, "plugins").iter().any(|s| s.url.ends_with("skill-repo")),
            "same-URL record in the other scope must survive"
        );
        // Removing a nonexistent legacy id returns code 2.
        assert_eq!(cmd(SourcesCmd::Remove { id: "missing".into() }, None), 2);
        let _ = std::fs::remove_dir_all(&root);
    }
}
