//! `te bus ...` — CLI front-end for the interop bus shared by Tea harness
//! sessions, Claude Code, Codex and ACP agents.
//!
//! One bus exists per workspace under `<tea_home>/projects/<project-key>/bus`
//! (or `TEA_BUS_DIR` when set). Every command goes through the same
//! `tea_bus::tools::call_tool` implementation that Tea's model tools and the
//! MCP bridge use, so the CLI, Tea and external agents see one consistent bus.
//!
//! The CLI acts as the peer id `user` by default (`--from` selects another
//! id). Human-readable text is printed by default; `--json` prints the raw
//! tool result as pretty JSON.

use anyhow::anyhow;
use clap::Subcommand;
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct BusCli {
    #[command(subcommand)]
    pub cmd: BusCmd,
    /// Workspace directory (default: current directory)
    #[arg(long, global = true)]
    pub cwd: Option<PathBuf>,
    /// Print the raw tool result as pretty JSON
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum BusCmd {
    /// List every agent peer on the interop bus
    List,
    /// Show one peer's full state (status, task, operation, progress, tasks, usage)
    Status { peer: String },
    /// Read a peer's chat transcript ("*" merges every peer in sequence order)
    Transcript {
        peer: String,
        /// Only return entries with seq greater than this value
        #[arg(long, default_value_t = 0)]
        since: u64,
        /// Maximum entries to return (default 100, max 500)
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// List peers' tasks and progress
    Tasks {
        /// Only inspect this peer id
        #[arg(long)]
        peer: Option<String>,
    },
    /// Send a message to one peer (or "*" to broadcast)
    Send {
        to: String,
        text: String,
        /// Message kind (default note)
        #[arg(long)]
        kind: Option<String>,
        /// Sender peer id (default user)
        #[arg(long, default_value = "user")]
        from: String,
    },
    /// Read unread messages for a peer (default: you)
    Inbox {
        /// Peer whose inbox to read (default: the sender id)
        #[arg(long)]
        peer: Option<String>,
        /// Mark the returned messages as read
        #[arg(long)]
        ack: bool,
        /// Acting peer id (default user)
        #[arg(long, default_value = "user")]
        from: String,
    },
    /// Hand off a task with recent transcript context to another peer
    Handoff {
        to: String,
        #[arg(long)]
        task: String,
        #[arg(long)]
        summary: String,
        /// Optional token budget granted to the receiving agent
        #[arg(long)]
        budget: Option<u64>,
        /// Comma-separated related workspace file paths
        #[arg(long)]
        files: Option<String>,
        /// Sender peer id (default user)
        #[arg(long, default_value = "user")]
        from: String,
    },
}

/// Run `te bus <cmd>`. Tool/bus errors are printed to stderr and reported as
/// exit code 1 (kept separate from CLI usage errors, which exit 2).
pub fn run(args: BusCli) -> anyhow::Result<i32> {
    let cwd = match args.cwd.clone() {
        Some(p) => p,
        None => std::env::current_dir().map_err(|e| anyhow!("cannot resolve current directory: {e}"))?,
    };
    let cwd = std::path::absolute(&cwd).unwrap_or(cwd);
    let home = tea_config::default_config_dir();
    let bus = tea_bus::Bus::discover(&cwd, &home);
    match exec(&bus, args.cmd, args.json) {
        Ok(()) => Ok(0),
        Err(e) => {
            eprintln!("{e}");
            Ok(1)
        }
    }
}

fn tool(bus: &tea_bus::Bus, actor: &str, name: &str, args: Value) -> anyhow::Result<Value> {
    tea_bus::tools::call_tool(bus, actor, name, &args).map_err(|e| anyhow!("{e}"))
}

fn print_json(value: &Value) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn print_peers(peers: &Value) {
    let Some(list) = peers.as_array() else {
        return;
    };
    if list.is_empty() {
        println!("no agents on the bus");
        return;
    }
    for p in list {
        let mut line = format!(
            "- {} [{}] ({}) {}",
            p["peer"].as_str().unwrap_or("?"),
            p["status"].as_str().unwrap_or("?"),
            p["provider"].as_str().unwrap_or("?"),
            p["name"].as_str().unwrap_or("")
        );
        if let Some(task) = p["current_task"].as_str().filter(|s| !s.trim().is_empty()) {
            line.push_str(&format!(" — {task}"));
        }
        println!("{line}");
        if let Some(op) = p.get("operation").filter(|o| !o.is_null()) {
            println!("    operation: {} {}", op["tool"].as_str().unwrap_or("?"), op["summary"].as_str().unwrap_or(""));
        }
        if let Some(prog) = p.get("progress").filter(|x| !x.is_null()) {
            println!("    progress: {}/{} {}", prog["done"], prog["total"], prog["step"].as_str().unwrap_or(""));
        }
    }
}

fn print_status(s: &Value) {
    println!("peer: {}", s["peer"].as_str().unwrap_or("?"));
    println!("name: {}", s["name"].as_str().unwrap_or(""));
    println!("provider: {}", s["provider"].as_str().unwrap_or(""));
    println!("status: {} ({})", s["status"].as_str().unwrap_or("?"), if s["online"].as_bool().unwrap_or(false) { "online" } else { "offline" });
    if let Some(task) = s["current_task"].as_str().filter(|t| !t.is_empty()) {
        println!("current_task: {task}");
    }
    if let Some(op) = s.get("operation").filter(|o| !o.is_null()) {
        println!("operation: {} — {} @ {}", op["tool"].as_str().unwrap_or("?"), op["summary"].as_str().unwrap_or(""), op["resource"].as_str().unwrap_or("-"));
    }
    if let Some(prog) = s.get("progress").filter(|x| !x.is_null()) {
        println!("progress: {}/{} {}", prog["done"], prog["total"], prog["step"].as_str().unwrap_or(""));
    }
    if let Some(usage) = s.get("usage").filter(|x| !x.is_null()) {
        println!("usage: in {} · out {}", usage["tokens_in"], usage["tokens_out"]);
    }
    if let Some(tasks) = s["tasks"].as_array() {
        println!("tasks: {}", tasks.len());
        for t in tasks {
            println!("  - {} [{}] {}", t["id"].as_str().unwrap_or("?"), t["status"].as_str().unwrap_or("?"), t["title"].as_str().unwrap_or(""));
        }
    }
    println!("updated_ms: {}", s["updated_ms"]);
}

fn print_transcript(entries: &Value) {
    let Some(list) = entries.as_array() else {
        return;
    };
    if list.is_empty() {
        println!("(empty transcript)");
        return;
    }
    for e in list {
        let role = e["role"].as_str().unwrap_or("?");
        let tool = e["tool"].as_str().filter(|t| !t.is_empty()).map(|t| format!(" {t}")).unwrap_or_default();
        println!("[{}] {} {}{}: {}", e["seq"], e["peer"].as_str().unwrap_or("?"), role, tool, e["text"].as_str().unwrap_or(""));
    }
}

fn print_tasks(peers: &Value) {
    let Some(list) = peers.as_array() else {
        return;
    };
    if list.is_empty() {
        println!("no tasks on the bus");
        return;
    }
    for p in list {
        println!("{} [{}] {}", p["peer"].as_str().unwrap_or("?"), p["status"].as_str().unwrap_or("?"), p["name"].as_str().unwrap_or(""));
        if let Some(task) = p["current_task"].as_str().filter(|t| !t.is_empty()) {
            println!("  current_task: {task}");
        }
        if let Some(prog) = p.get("progress").filter(|x| !x.is_null()) {
            println!("  progress: {}/{} {}", prog["done"], prog["total"], prog["step"].as_str().unwrap_or(""));
        }
        for t in p["tasks"].as_array().into_iter().flatten() {
            println!("  - {} [{}] {}", t["id"].as_str().unwrap_or("?"), t["status"].as_str().unwrap_or("?"), t["title"].as_str().unwrap_or(""));
        }
    }
}

fn print_inbox(v: &Value) {
    let peer = v["peer"].as_str().unwrap_or("?");
    let messages = v["messages"].as_array().cloned().unwrap_or_default();
    if messages.is_empty() {
        println!("no unread messages for {peer}");
        return;
    }
    for m in &messages {
        println!(
            "[{}] from {} ({}): {}",
            m["id"].as_str().unwrap_or("?"),
            m["from"].as_str().unwrap_or("?"),
            m["kind"].as_str().unwrap_or("note"),
            m["text"].as_str().unwrap_or("")
        );
    }
}

fn exec(bus: &tea_bus::Bus, cmd: BusCmd, json_out: bool) -> anyhow::Result<()> {
    let actor = "user";
    match cmd {
        BusCmd::List => {
            let v = tool(bus, actor, "agent_list", json!({}))?;
            if json_out {
                print_json(&v)?;
            } else {
                print_peers(&v);
            }
        }
        BusCmd::Status { peer } => {
            let v = tool(bus, actor, "agent_status", json!({"peer": peer}))?;
            if json_out {
                print_json(&v)?;
            } else {
                print_status(&v);
            }
        }
        BusCmd::Transcript { peer, since, limit } => {
            let v = tool(bus, actor, "agent_transcript", json!({"peer": peer, "since_seq": since, "limit": limit}))?;
            if json_out {
                print_json(&v)?;
            } else {
                print_transcript(&v);
            }
        }
        BusCmd::Tasks { peer } => {
            let mut args = serde_json::Map::new();
            if let Some(p) = peer {
                args.insert("peer".into(), Value::String(p));
            }
            let v = tool(bus, actor, "agent_tasks", Value::Object(args))?;
            if json_out {
                print_json(&v)?;
            } else {
                print_tasks(&v);
            }
        }
        BusCmd::Send { to, text, kind, from } => {
            let mut args = serde_json::Map::new();
            args.insert("to".into(), Value::String(to));
            args.insert("text".into(), Value::String(text));
            if let Some(k) = kind {
                args.insert("kind".into(), Value::String(k));
            }
            let v = tool(bus, &from, "agent_send", Value::Object(args))?;
            if json_out {
                print_json(&v)?;
            } else {
                println!(
                    "sent {} from {} to {} ({})",
                    v["id"].as_str().unwrap_or("?"),
                    v["from"].as_str().unwrap_or("?"),
                    v["to"].as_str().unwrap_or("?"),
                    v["kind"].as_str().unwrap_or("note")
                );
            }
        }
        BusCmd::Inbox { peer, ack, from } => {
            let mut args = serde_json::Map::new();
            if let Some(p) = peer {
                args.insert("peer".into(), Value::String(p));
            }
            if ack {
                args.insert("ack".into(), Value::Bool(true));
            }
            let v = tool(bus, &from, "agent_inbox", Value::Object(args))?;
            if json_out {
                print_json(&v)?;
            } else {
                print_inbox(&v);
            }
        }
        BusCmd::Handoff { to, task, summary, budget, files, from } => {
            let mut args = serde_json::Map::new();
            args.insert("to".into(), Value::String(to));
            args.insert("task".into(), Value::String(task));
            args.insert("summary".into(), Value::String(summary));
            if let Some(b) = budget {
                args.insert("budget_tokens".into(), Value::from(b));
            }
            if let Some(f) = files {
                let list: Vec<String> = f.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                if !list.is_empty() {
                    args.insert("files".into(), json!(list));
                }
            }
            let v = tool(bus, &from, "agent_handoff", Value::Object(args))?;
            if json_out {
                print_json(&v)?;
            } else {
                println!("handoff {} to {}: {}", v["id"].as_str().unwrap_or("?"), v["to"].as_str().unwrap_or("?"), v["task"].as_str().unwrap_or(""));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Parser)]
    struct Top {
        #[command(subcommand)]
        cmd: TopCmd,
    }

    #[derive(Subcommand)]
    enum TopCmd {
        Bus(BusCli),
    }

    fn parse(args: &[&str]) -> BusCli {
        let mut full = vec!["te", "bus"];
        full.extend_from_slice(args);
        match Top::try_parse_from(full).unwrap_or_else(|e| panic!("parse failed for {args:?}: {e}")).cmd {
            TopCmd::Bus(b) => b,
        }
    }

    #[test]
    fn parses_every_subcommand_and_defaults() {
        let cli = parse(&["list"]);
        assert!(!cli.json && cli.cwd.is_none());
        assert!(matches!(cli.cmd, BusCmd::List));

        let cli = parse(&["list", "--json", "--cwd", "/tmp/ws"]);
        assert!(cli.json);
        assert_eq!(cli.cwd.as_deref(), Some(std::path::Path::new("/tmp/ws")));

        match parse(&["status", "claude:abc", "--json"]).cmd {
            BusCmd::Status { peer } => assert_eq!(peer, "claude:abc"),
            _ => panic!("expected status"),
        }

        match parse(&["transcript", "tea:ses_1"]).cmd {
            BusCmd::Transcript { peer, since, limit } => {
                assert_eq!(peer, "tea:ses_1");
                assert_eq!(since, 0);
                assert_eq!(limit, 100);
            }
            _ => panic!("expected transcript"),
        }
        match parse(&["transcript", "*", "--since", "12", "--limit", "250", "--json"]).cmd {
            BusCmd::Transcript { peer, since, limit } => {
                assert_eq!(peer, "*");
                assert_eq!(since, 12);
                assert_eq!(limit, 250);
            }
            _ => panic!("expected transcript"),
        }

        match parse(&["tasks"]).cmd {
            BusCmd::Tasks { peer } => assert!(peer.is_none()),
            _ => panic!("expected tasks"),
        }
        match parse(&["tasks", "--peer", "codex:xyz", "--json"]).cmd {
            BusCmd::Tasks { peer } => assert_eq!(peer.as_deref(), Some("codex:xyz")),
            _ => panic!("expected tasks"),
        }

        match parse(&["send", "claude:abc", "hello there"]).cmd {
            BusCmd::Send { to, text, kind, from } => {
                assert_eq!(to, "claude:abc");
                assert_eq!(text, "hello there");
                assert!(kind.is_none());
                assert_eq!(from, "user");
            }
            _ => panic!("expected send"),
        }
        match parse(&["send", "*", "broadcast", "--kind", "question", "--from", "tea:ses_1"]).cmd {
            BusCmd::Send { to, text, kind, from } => {
                assert_eq!(to, "*");
                assert_eq!(text, "broadcast");
                assert_eq!(kind.as_deref(), Some("question"));
                assert_eq!(from, "tea:ses_1");
            }
            _ => panic!("expected send"),
        }

        match parse(&["inbox"]).cmd {
            BusCmd::Inbox { peer, ack, from } => {
                assert!(peer.is_none());
                assert!(!ack);
                assert_eq!(from, "user");
            }
            _ => panic!("expected inbox"),
        }
        match parse(&["inbox", "--peer", "claude:abc", "--ack", "--json", "--from", "user"]).cmd {
            BusCmd::Inbox { peer, ack, from } => {
                assert_eq!(peer.as_deref(), Some("claude:abc"));
                assert!(ack);
                assert_eq!(from, "user");
            }
            _ => panic!("expected inbox"),
        }

        match parse(&["handoff", "claude:abc", "--task", "fix parser", "--summary", "half done"]).cmd {
            BusCmd::Handoff { to, task, summary, budget, files, from } => {
                assert_eq!(to, "claude:abc");
                assert_eq!(task, "fix parser");
                assert_eq!(summary, "half done");
                assert!(budget.is_none() && files.is_none());
                assert_eq!(from, "user");
            }
            _ => panic!("expected handoff"),
        }
        match parse(&["handoff", "claude:abc", "--task", "t", "--summary", "s", "--budget", "4000", "--files", "a.rs,b.rs", "--from", "tea:ses_1", "--json"])
            .cmd
        {
            BusCmd::Handoff { budget, files, from, .. } => {
                assert_eq!(budget, Some(4000));
                assert_eq!(files.as_deref(), Some("a.rs,b.rs"));
                assert_eq!(from, "tea:ses_1");
            }
            _ => panic!("expected handoff"),
        }
    }

    fn temp_bus(tag: &str) -> (PathBuf, tea_bus::Bus) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tea-cli-bus-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bus = tea_bus::Bus::open(dir.join("bus")).expect("open bus");
        (dir, bus)
    }

    #[test]
    fn commands_execute_against_the_bus() {
        let (dir, bus) = temp_bus("exec");
        // Publish a peer with tasks + transcript via the shared tools.
        let peer = tea_bus::PeerState {
            peer: "tea:ses_1".into(),
            provider: "tea".into(),
            name: "Fix parser".into(),
            status: tea_bus::PeerStatus::Working,
            current_task: Some("fix parser".into()),
            tasks: vec![tea_bus::BusTask {
                id: "todo-1".into(),
                title: "fix parser".into(),
                status: "in_progress".into(),
                owner: Some("tea:ses_1".into()),
                updated_ms: 0,
            }],
            ..Default::default()
        };
        bus.publish_state(&peer).unwrap();
        bus.append_transcript(
            "tea:ses_1",
            &[
                tea_bus::TranscriptEntry { role: tea_bus::TranscriptRole::User, text: "fix it".into(), ..Default::default() },
                tea_bus::TranscriptEntry {
                    role: tea_bus::TranscriptRole::ToolCall,
                    tool: Some("read".into()),
                    text: "{\"path\":\"a.rs\"}".into(),
                    ..Default::default()
                },
            ],
        )
        .unwrap();

        // Read-only commands succeed (JSON output goes to stdout, not asserted here).
        exec(&bus, BusCmd::List, true).unwrap();
        exec(&bus, BusCmd::Status { peer: "tea:ses_1".into() }, true).unwrap();
        exec(&bus, BusCmd::Transcript { peer: "*".into(), since: 0, limit: 100 }, true).unwrap();
        exec(&bus, BusCmd::Tasks { peer: Some("tea:ses_1".into()) }, true).unwrap();
        exec(&bus, BusCmd::List, false).unwrap();
        exec(&bus, BusCmd::Status { peer: "tea:ses_1".into() }, false).unwrap();
        exec(&bus, BusCmd::Transcript { peer: "tea:ses_1".into(), since: 0, limit: 100 }, false).unwrap();
        exec(&bus, BusCmd::Tasks { peer: None }, false).unwrap();

        // send -> inbox (as the CLI user) -> ack drains it.
        exec(&bus, BusCmd::Send { to: "*".into(), text: "hello agents".into(), kind: Some("question".into()), from: "user".into() }, true).unwrap();
        let state = bus.snapshot().unwrap();
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].from, "user");
        assert_eq!(state.messages[0].text, "hello agents");
        assert_eq!(state.messages[0].kind, "question");

        // Another actor sends to the CLI peer; inbox + ack through the CLI.
        exec(&bus, BusCmd::Send { to: "user".into(), text: "ping".into(), kind: None, from: "claude:abc".into() }, true).unwrap();
        exec(&bus, BusCmd::Inbox { peer: None, ack: false, from: "user".into() }, true).unwrap();
        assert_eq!(bus.inbox("user").len(), 1);
        exec(&bus, BusCmd::Inbox { peer: None, ack: true, from: "user".into() }, true).unwrap();
        assert!(bus.inbox("user").is_empty());

        // handoff creates H-1 and delivers it to the target's inbox.
        exec(
            &bus,
            BusCmd::Handoff {
                to: "claude:abc".into(),
                task: "finish parser".into(),
                summary: "half done".into(),
                budget: Some(2048),
                files: Some("src/parser.rs, tests/parser.rs".into()),
                from: "tea:ses_1".into(),
            },
            true,
        )
        .unwrap();
        let handoffs = bus.handoffs_to("claude:abc");
        assert_eq!(handoffs.len(), 1);
        assert_eq!(handoffs[0].id, "H-1");
        assert_eq!(handoffs[0].from, "tea:ses_1");
        assert_eq!(handoffs[0].budget_tokens, Some(2048));
        assert_eq!(handoffs[0].files, vec!["src/parser.rs".to_string(), "tests/parser.rs".to_string()]);
        assert!(!handoffs[0].recent.is_empty(), "handoff carries recent transcript entries");
        assert!(bus.inbox("claude:abc").iter().any(|m| m.kind == "handoff"));

        // Errors propagate from the tools.
        let err = exec(&bus, BusCmd::Status { peer: "ghost:none".into() }, true).unwrap_err();
        assert!(err.to_string().contains("not found"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
