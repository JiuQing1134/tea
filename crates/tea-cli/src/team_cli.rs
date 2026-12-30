//! `te team ...` — CLI front-end for the shared Agent Team board.
//!
//! One board exists per workspace under `<tea_home>/projects/<project-key>/team`
//! (or `TEA_TEAM_DIR` when set). Every command goes through the same
//! `tea_team::tools::call_tool` implementation that Tea's model tools and the
//! MCP bridge use, so CLI, Tea and external agents (Claude Code, Codex, ...)
//! see one consistent board.
//!
//! The CLI acts as the human member `user` by default (`--as-member` selects
//! another id). The acting member is registered on the board on first use —
//! the tools layer never auto-joins the reserved `user` member, but an
//! interactive CLI user is a full participant.

use anyhow::anyhow;
use clap::Subcommand;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct TeamCli {
    #[command(subcommand)]
    pub cmd: TeamCmd,
    /// Workspace directory (default: current directory)
    #[arg(long, global = true)]
    pub cwd: Option<PathBuf>,
    /// Print the raw tool result as pretty JSON
    #[arg(long, global = true)]
    pub json: bool,
    /// Act as this team member id (default: user)
    #[arg(long, global = true)]
    pub as_member: Option<String>,
}

#[derive(Subcommand)]
pub enum TeamCmd {
    /// Show your identity and a team overview (members, task counts, unread messages)
    Status,
    /// Show the full board state (members, tasks, messages, read cursors)
    Board,
    /// List team members
    Members,
    /// List tasks (optionally filtered by status, owner, ownership by you, or tag)
    Tasks {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        mine: bool,
        #[arg(long)]
        tag: Option<String>,
    },
    /// Inspect or update one task
    Task {
        #[command(subcommand)]
        cmd: TeamTaskCmd,
    },
    /// Send a direct message (member id) or broadcast (`*`)
    Message {
        to: String,
        text: String,
        #[arg(long)]
        kind: Option<String>,
        /// Referenced task/message id or free-form reference (repeatable)
        #[arg(long = "ref")]
        refs: Vec<String>,
    },
    /// Read unread messages addressed to you (or to `--member`)
    Inbox {
        #[arg(long)]
        member: Option<String>,
    },
    /// Read a teammate: board record, owned tasks and recent comments
    MemberRead { member_id: String },
    /// Print MCP integration instructions for Claude Code / Codex / generic clients
    Setup {
        #[arg(long)]
        client: Option<String>,
    },
    /// Run the Team MCP bridge on stdio (for external agents)
    Mcp {
        #[arg(long)]
        member: Option<String>,
        #[arg(long)]
        vendor: Option<String>,
        #[arg(long)]
        name: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum TeamTaskCmd {
    /// Create a task
    Create {
        title: String,
        #[arg(long, default_value = "")]
        description: String,
        /// Dependency task id (repeatable)
        #[arg(long = "dep")]
        deps: Vec<String>,
        #[arg(long)]
        priority: Option<String>,
        /// Free-form tag (repeatable)
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Related workspace file path (repeatable)
        #[arg(long = "file")]
        files: Vec<String>,
    },
    /// Show one task with its current rev and comments
    Get { id: String },
    /// Update a task with optimistic revision checking
    Update {
        id: String,
        #[arg(long)]
        rev: u64,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        claim: bool,
        #[arg(long)]
        release: bool,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        result: Option<String>,
    },
    /// Append a progress comment to a task
    Comment { id: String, text: String },
    /// Claim a task as yours (convenience for `task update --claim`)
    Claim {
        id: String,
        #[arg(long)]
        rev: u64,
    },
    /// Mark a task done (convenience for `task update --status done --result`)
    Done {
        id: String,
        #[arg(long)]
        rev: u64,
        #[arg(long, default_value = "")]
        result: String,
    },
}

/// Run `te team <cmd>`. Board/tool errors are printed to stderr and reported as
/// exit code 1 (kept separate from CLI usage errors, which exit 2).
pub fn run(args: TeamCli) -> anyhow::Result<i32> {
    let cwd = match args.cwd.clone() {
        Some(p) => p,
        None => std::env::current_dir().map_err(|e| anyhow!("cannot resolve current directory: {e}"))?,
    };
    let cwd = std::path::absolute(&cwd).unwrap_or(cwd);

    // `setup` and `mcp` never touch the board.
    match args.cmd {
        TeamCmd::Setup { client } => print_setup(&cwd, client.as_deref()),
        TeamCmd::Mcp { member, vendor, name } => run_mcp(&cwd, member, vendor, name),
        cmd => {
            let actor = args.as_member.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(tea_team::USER_MEMBER).to_string();
            let home = tea_config::default_config_dir();
            let board = tea_team::Board::discover(&cwd, &home);
            ensure_actor_member(&board, &actor);
            match exec(&board, &actor, cmd, args.json) {
                Ok(()) => Ok(0),
                Err(e) => {
                    eprintln!("{e}");
                    Ok(1)
                }
            }
        }
    }
}

/// Register the acting CLI member on the board (best effort). The tools layer
/// never auto-joins the reserved `user` member, and the human CLI is a real
/// participant; other ids are joined the same way write tools would auto-join.
fn ensure_actor_member(board: &tea_team::Board, actor: &str) {
    if board.is_member(actor).unwrap_or(false) {
        return;
    }
    let (name, vendor) = if actor == tea_team::USER_MEMBER {
        ("User".to_string(), "human".to_string())
    } else {
        (actor.to_string(), tea_team::tools::vendor_from_prefix(actor))
    };
    let _ = board.join_member(&tea_team::MemberJoin {
        member_id: actor.to_string(),
        vendor,
        name,
        attached: true,
        session_key: None,
        session_id: None,
        cwd: None,
        branch: None,
        worktree: None,
    });
}

fn tool(board: &tea_team::Board, actor: &str, name: &str, args: Value) -> anyhow::Result<Value> {
    tea_team::tools::call_tool(board, actor, name, &args).map_err(|e| anyhow!("{e}"))
}

fn print_json(value: &Value) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn task_line(t: &tea_team::Task) -> String {
    format!("{} [{}] ({}) {}", t.id, t.status.as_str(), t.owner.as_deref().unwrap_or("-"), t.title)
}

fn task_value_line(t: &Value) -> String {
    let owner = t["owner"].as_str().filter(|s| !s.is_empty()).unwrap_or("-");
    format!("{} [{}] ({}) {}", t["id"].as_str().unwrap_or("?"), t["status"].as_str().unwrap_or("?"), owner, t["title"].as_str().unwrap_or(""))
}

fn print_member(m: &Value) {
    let id = m["member_id"].as_str().unwrap_or("?");
    let status = m["status"].as_str().unwrap_or("?");
    let vendor = m["vendor"].as_str().unwrap_or("?");
    let name = m["name"].as_str().unwrap_or("");
    match m["current_task"].as_str().filter(|s| !s.is_empty()) {
        Some(current) => println!("  - {id} [{status}] ({vendor}) {name} — {current}"),
        None => println!("  - {id} [{status}] ({vendor}) {name}"),
    }
}

fn print_status(v: &Value, actor: &str) {
    println!("you: {}", v["you"].as_str().unwrap_or(actor));
    let members = v["members"].as_array().cloned().unwrap_or_default();
    println!("members: {}", members.len());
    for m in &members {
        print_member(m);
    }
    let tasks = &v["tasks"];
    println!(
        "tasks: total {} · todo {} · in_progress {} · blocked {} · review {} · done {} · cancelled {}",
        tasks["total"], tasks["todo"], tasks["in_progress"], tasks["blocked"], tasks["review"], tasks["done"], tasks["cancelled"]
    );
    println!("unread: {}", v["unread"]);
}

fn print_member_read(v: &Value) {
    if let Some(m) = v.get("member") {
        print_member(m);
        for (label, key) in [("current task", "current_task"), ("context", "context_summary"), ("note", "note")] {
            if let Some(text) = m[key].as_str().filter(|s| !s.trim().is_empty()) {
                println!("{label}: {text}");
            }
        }
    }
    if let Some(tasks) = v["tasks"].as_array() {
        println!("tasks owned: {}", tasks.len());
        for t in tasks {
            println!("  {}", task_value_line(t));
        }
    }
    if let Some(comments) = v["comments"].as_array() {
        println!("recent comments: {}", comments.len());
        for c in comments {
            println!("  [{}] {}: {}", c["task_id"].as_str().unwrap_or("?"), c["ts"].as_str().unwrap_or(""), c["text"].as_str().unwrap_or(""));
        }
    }
}

fn exec(board: &tea_team::Board, actor: &str, cmd: TeamCmd, json_out: bool) -> anyhow::Result<()> {
    match cmd {
        TeamCmd::Status => {
            let v = tool(board, actor, "team_status", json!({}))?;
            if json_out {
                print_json(&v)?;
            } else {
                print_status(&v, actor);
            }
        }
        TeamCmd::Members => {
            let v = tool(board, actor, "team_status", json!({}))?;
            if json_out {
                print_json(&v)?;
            } else {
                for m in v["members"].as_array().into_iter().flatten() {
                    print_member(m);
                }
            }
        }
        TeamCmd::Board => {
            let state = board.snapshot().map_err(|e| anyhow!("{e}"))?;
            let v = serde_json::to_value(&state)?;
            if json_out {
                print_json(&v)?;
            } else {
                println!("members: {} · tasks: {} · messages: {} · last_seq: {}", state.members.len(), state.tasks.len(), state.messages.len(), state.last_seq);
                let mut tasks: Vec<&tea_team::Task> = state.tasks.values().collect();
                tasks.sort_by(|a, b| a.id.cmp(&b.id));
                for t in tasks {
                    println!("{}", task_line(t));
                }
            }
        }
        TeamCmd::Tasks { status, owner, mine, tag } => {
            let mut args = serde_json::Map::new();
            if let Some(s) = status {
                args.insert("status".into(), Value::String(s));
            }
            if let Some(o) = owner {
                args.insert("owner".into(), Value::String(o));
            }
            if mine {
                args.insert("mine".into(), Value::Bool(true));
            }
            if let Some(t) = tag {
                args.insert("tag".into(), Value::String(t));
            }
            let v = tool(board, actor, "team_task_list", Value::Object(args))?;
            if json_out {
                print_json(&v)?;
            } else {
                let tasks = v["tasks"].as_array().cloned().unwrap_or_default();
                if tasks.is_empty() {
                    println!("no tasks");
                }
                for t in &tasks {
                    println!("{}", task_value_line(t));
                }
            }
        }
        TeamCmd::Task { cmd } => match cmd {
            TeamTaskCmd::Create { title, description, deps, priority, tags, files } => {
                let mut args = serde_json::Map::new();
                args.insert("title".into(), Value::String(title));
                args.insert("description".into(), Value::String(description));
                if !deps.is_empty() {
                    args.insert("deps".into(), json!(deps));
                }
                if let Some(p) = priority {
                    args.insert("priority".into(), Value::String(p));
                }
                if !tags.is_empty() {
                    args.insert("tags".into(), json!(tags));
                }
                if !files.is_empty() {
                    args.insert("files".into(), json!(files));
                }
                let v = tool(board, actor, "team_task_create", Value::Object(args))?;
                if json_out {
                    print_json(&v)?;
                } else {
                    println!("created {}", task_value_line(&v["task"]));
                }
            }
            TeamTaskCmd::Get { id } => {
                let v = tool(board, actor, "team_task_get", json!({"id": id}))?;
                if json_out {
                    print_json(&v)?;
                } else if !v["task"].is_null() {
                    print_json(&v["task"])?;
                } else {
                    print_json(&v)?;
                }
            }
            TeamTaskCmd::Update { id, rev, status, claim, release, owner, note, result } => {
                let mut args = serde_json::Map::new();
                args.insert("id".into(), Value::String(id));
                args.insert("rev".into(), Value::from(rev));
                if let Some(s) = status {
                    args.insert("status".into(), Value::String(s));
                }
                if claim {
                    args.insert("claim".into(), Value::Bool(true));
                }
                if release {
                    args.insert("release".into(), Value::Bool(true));
                }
                if let Some(o) = owner {
                    args.insert("owner".into(), Value::String(o));
                }
                if let Some(n) = note {
                    args.insert("note".into(), Value::String(n));
                }
                if let Some(r) = result {
                    args.insert("result".into(), Value::String(r));
                }
                let v = tool(board, actor, "team_task_update", Value::Object(args))?;
                if json_out {
                    print_json(&v)?;
                } else {
                    println!("updated {}", task_value_line(&v["task"]));
                }
            }
            TeamTaskCmd::Comment { id, text } => {
                let v = tool(board, actor, "team_task_comment", json!({"id": id, "text": text}))?;
                if json_out {
                    print_json(&v)?;
                } else {
                    let t = &v["task"];
                    println!("commented on {} (rev {})", t["id"].as_str().unwrap_or("?"), t["rev"]);
                }
            }
            TeamTaskCmd::Claim { id, rev } => {
                let v = tool(board, actor, "team_task_update", json!({"id": id, "rev": rev, "claim": true}))?;
                if json_out {
                    print_json(&v)?;
                } else {
                    println!("claimed {}", task_value_line(&v["task"]));
                }
            }
            TeamTaskCmd::Done { id, rev, result } => {
                let mut args = serde_json::Map::new();
                args.insert("id".into(), Value::String(id));
                args.insert("rev".into(), Value::from(rev));
                args.insert("status".into(), Value::String("done".into()));
                if !result.is_empty() {
                    args.insert("result".into(), Value::String(result));
                }
                let v = tool(board, actor, "team_task_update", Value::Object(args))?;
                if json_out {
                    print_json(&v)?;
                } else {
                    println!("done {}", task_value_line(&v["task"]));
                }
            }
        },
        TeamCmd::Message { to, text, kind, refs } => {
            let mut args = serde_json::Map::new();
            args.insert("to".into(), Value::String(to));
            args.insert("text".into(), Value::String(text));
            if let Some(k) = kind {
                args.insert("kind".into(), Value::String(k));
            }
            if !refs.is_empty() {
                args.insert("refs".into(), json!(refs));
            }
            let v = tool(board, actor, "team_message_send", Value::Object(args))?;
            if json_out {
                print_json(&v)?;
            } else {
                let m = &v["message"];
                println!(
                    "sent {} from {} to {}",
                    m["id"].as_str().unwrap_or("?"),
                    m["from"].as_str().unwrap_or("?"),
                    m["to"].as_str().filter(|s| !s.is_empty()).unwrap_or("*")
                );
            }
        }
        TeamCmd::Inbox { member } => {
            let who = member.filter(|m| !m.trim().is_empty()).unwrap_or_else(|| actor.to_string());
            let v = tool(board, &who, "team_inbox", json!({}))?;
            if json_out {
                print_json(&v)?;
            } else {
                let messages = v["messages"].as_array().cloned().unwrap_or_default();
                if messages.is_empty() {
                    println!("no unread messages for {who}");
                }
                for m in &messages {
                    println!("[seq {}] from {}: {}", m["seq"], m["from"].as_str().unwrap_or("?"), m["text"].as_str().unwrap_or(""));
                }
                println!("last_seq: {}", v["last_seq"]);
            }
        }
        TeamCmd::MemberRead { member_id } => {
            let v = tool(board, actor, "team_member_read", json!({"member_id": member_id}))?;
            if json_out {
                print_json(&v)?;
            } else {
                print_member_read(&v);
            }
        }
        TeamCmd::Setup { .. } | TeamCmd::Mcp { .. } => {}
    }
    Ok(())
}

/// Print client integration snippets. Never modifies any user config file.
fn print_setup(cwd: &Path, client: Option<&str>) -> anyhow::Result<i32> {
    let kind = client.map(|c| c.trim().to_ascii_lowercase()).unwrap_or_default();
    let paths = tea_agents::AgentPaths::detect();
    let resolved = paths.resolve_bridge_bin();
    let bridge = resolved.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| {
        if cfg!(windows) {
            "tea-mcp-bridge.exe".to_string()
        } else {
            "tea-mcp-bridge".to_string()
        }
    });
    println!("Team board MCP setup");
    println!("  workspace: {}", cwd.display());
    println!("  bridge:    {bridge}");
    if resolved.is_none() {
        eprintln!("warning: tea-mcp-bridge was not found next to te or on PATH; set TEA_BRIDGE_BIN or install it and replace the command path above.");
    }
    println!();

    let claude_json = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "tea_team": {
                "type": "stdio",
                "command": bridge.as_str(),
                "args": ["team"]
            }
        }
    }))?;
    let toml_command = serde_json::to_string(&bridge)?;
    let codex_toml = format!("[mcp_servers.tea_team]\ncommand = {toml_command}\nargs = [\"team\"]\n");

    match kind.as_str() {
        "claude" | "claude-code" | "claude_code" => {
            println!("Claude Code — add to ~/.claude.json under `mcpServers` (or `claude mcp add`):");
            println!("{claude_json}");
        }
        "codex" | "codex-cli" => {
            println!("Codex — add to ~/.codex/config.toml:");
            println!("{codex_toml}");
        }
        _ => {
            println!("Generic MCP client / cc-switch unified MCP:");
            println!("  Add a stdio MCP server named \"tea_team\":");
            println!("    command: {bridge}");
            println!("    args:    [\"team\"]");
            println!("  (the bridge derives the workspace from the client's cwd; pass --cwd <dir> to pin it)");
            println!();
            println!("Claude Code — add to ~/.claude.json under `mcpServers` (or `claude mcp add`):");
            println!("{claude_json}");
            println!();
            println!("Codex — add to ~/.codex/config.toml:");
            println!("{codex_toml}");
        }
    }
    println!();
    println!("These snippets are printed only; Tea never edits your client config files.");
    println!("Start the bridge manually with: {bridge} team");
    Ok(0)
}

/// Serve the Team MCP bridge on stdio (`te team mcp` is `tea-mcp-bridge team`).
fn run_mcp(cwd: &Path, member: Option<String>, vendor: Option<String>, name: Option<String>) -> anyhow::Result<i32> {
    let mut argv: Vec<String> = vec![
        "team".to_string(),
        "--cwd".to_string(),
        cwd.display().to_string(),
        "--config-dir".to_string(),
        tea_config::default_config_dir().display().to_string(),
    ];
    if let Some(m) = member.filter(|s| !s.trim().is_empty()) {
        argv.push("--member".to_string());
        argv.push(m);
    }
    if let Some(v) = vendor.filter(|s| !s.trim().is_empty()) {
        argv.push("--vendor".to_string());
        argv.push(v);
    }
    if let Some(n) = name.filter(|s| !s.trim().is_empty()) {
        argv.push("--name".to_string());
        argv.push(n);
    }
    let cfg = tea_agents::bridge::BridgeConfig::parse_args(argv).map_err(|e| anyhow!("{e}"))?;
    Ok(tea_agents::bridge::serve(&cfg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Top {
        #[command(subcommand)]
        cmd: TopCmd,
    }

    #[derive(Subcommand)]
    enum TopCmd {
        Team(TeamCli),
    }

    fn parse(args: &[&str]) -> TeamCli {
        let mut full = vec!["te", "team"];
        full.extend_from_slice(args);
        match Top::try_parse_from(full).unwrap_or_else(|e| panic!("parse failed for {args:?}: {e}")).cmd {
            TopCmd::Team(t) => t,
        }
    }

    #[test]
    fn parses_task_create_with_global_flags() {
        let cli = parse(&[
            "task",
            "create",
            "Wire seam",
            "--description",
            "d",
            "--dep",
            "T-1",
            "--dep",
            "T-2",
            "--priority",
            "high",
            "--tag",
            "bug",
            "--file",
            "src/lib.rs",
            "--json",
            "--as-member",
            "claude:me",
            "--cwd",
            "/tmp/ws",
        ]);
        assert!(cli.json);
        assert_eq!(cli.as_member.as_deref(), Some("claude:me"));
        assert_eq!(cli.cwd.as_deref(), Some(Path::new("/tmp/ws")));
        match cli.cmd {
            TeamCmd::Task { cmd: TeamTaskCmd::Create { title, description, deps, priority, tags, files } } => {
                assert_eq!(title, "Wire seam");
                assert_eq!(description, "d");
                assert_eq!(deps, vec!["T-1", "T-2"]);
                assert_eq!(priority.as_deref(), Some("high"));
                assert_eq!(tags, vec!["bug"]);
                assert_eq!(files, vec!["src/lib.rs"]);
            }
            _ => panic!("expected task create"),
        }
    }

    #[test]
    fn parses_defaults_and_every_subcommand() {
        let cli = parse(&["task", "create", "T"]);
        assert!(!cli.json && cli.as_member.is_none() && cli.cwd.is_none());
        match cli.cmd {
            TeamCmd::Task { cmd: TeamTaskCmd::Create { description, deps, priority, tags, files, .. } } => {
                assert!(description.is_empty() && deps.is_empty() && priority.is_none() && tags.is_empty() && files.is_empty());
            }
            _ => panic!("expected task create"),
        }

        match parse(&["tasks", "--status", "todo", "--owner", "user", "--mine", "--tag", "x"]).cmd {
            TeamCmd::Tasks { status, owner, mine, tag } => {
                assert_eq!(status.as_deref(), Some("todo"));
                assert_eq!(owner.as_deref(), Some("user"));
                assert!(mine);
                assert_eq!(tag.as_deref(), Some("x"));
            }
            _ => panic!("expected tasks"),
        }
        match parse(&["task", "get", "T-1"]).cmd {
            TeamCmd::Task { cmd: TeamTaskCmd::Get { id } } => assert_eq!(id, "T-1"),
            _ => panic!("expected task get"),
        }
        match parse(&["task", "update", "T-1", "--rev", "2", "--status", "in_progress", "--claim", "--owner", "me", "--note", "n", "--result", "r"]).cmd {
            TeamCmd::Task { cmd: TeamTaskCmd::Update { id, rev, status, claim, release, owner, note, result } } => {
                assert_eq!(id, "T-1");
                assert_eq!(rev, 2);
                assert_eq!(status.as_deref(), Some("in_progress"));
                assert!(claim && !release);
                assert_eq!(owner.as_deref(), Some("me"));
                assert_eq!(note.as_deref(), Some("n"));
                assert_eq!(result.as_deref(), Some("r"));
            }
            _ => panic!("expected task update"),
        }
        match parse(&["task", "comment", "T-1", "hello"]).cmd {
            TeamCmd::Task { cmd: TeamTaskCmd::Comment { id, text } } => {
                assert_eq!(id, "T-1");
                assert_eq!(text, "hello");
            }
            _ => panic!("expected task comment"),
        }
        match parse(&["task", "claim", "T-1", "--rev", "3"]).cmd {
            TeamCmd::Task { cmd: TeamTaskCmd::Claim { id, rev } } => {
                assert_eq!(id, "T-1");
                assert_eq!(rev, 3);
            }
            _ => panic!("expected task claim"),
        }
        match parse(&["task", "done", "T-1", "--rev", "4", "--result", "ok"]).cmd {
            TeamCmd::Task { cmd: TeamTaskCmd::Done { id, rev, result } } => {
                assert_eq!(id, "T-1");
                assert_eq!(rev, 4);
                assert_eq!(result, "ok");
            }
            _ => panic!("expected task done"),
        }
        match parse(&["task", "done", "T-1", "--rev", "1"]).cmd {
            TeamCmd::Task { cmd: TeamTaskCmd::Done { result, .. } } => assert!(result.is_empty()),
            _ => panic!("expected task done"),
        }
        match parse(&["message", "user", "hi there", "--kind", "question", "--ref", "T-1"]).cmd {
            TeamCmd::Message { to, text, kind, refs } => {
                assert_eq!(to, "user");
                assert_eq!(text, "hi there");
                assert_eq!(kind.as_deref(), Some("question"));
                assert_eq!(refs, vec!["T-1"]);
            }
            _ => panic!("expected message"),
        }
        match parse(&["inbox", "--member", "ext:x"]).cmd {
            TeamCmd::Inbox { member } => assert_eq!(member.as_deref(), Some("ext:x")),
            _ => panic!("expected inbox"),
        }
        match parse(&["member-read", "user"]).cmd {
            TeamCmd::MemberRead { member_id } => assert_eq!(member_id, "user"),
            _ => panic!("expected member-read"),
        }
        match parse(&["setup", "--client", "claude"]).cmd {
            TeamCmd::Setup { client } => assert_eq!(client.as_deref(), Some("claude")),
            _ => panic!("expected setup"),
        }
        match parse(&["mcp", "--member", "m", "--vendor", "claude", "--name", "Claude"]).cmd {
            TeamCmd::Mcp { member, vendor, name } => {
                assert_eq!(member.as_deref(), Some("m"));
                assert_eq!(vendor.as_deref(), Some("claude"));
                assert_eq!(name.as_deref(), Some("Claude"));
            }
            _ => panic!("expected mcp"),
        }
        assert!(matches!(parse(&["status"]).cmd, TeamCmd::Status));
        assert!(matches!(parse(&["board"]).cmd, TeamCmd::Board));
        assert!(matches!(parse(&["members"]).cmd, TeamCmd::Members));
    }
}
