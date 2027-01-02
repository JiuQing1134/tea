//! `te agents ...` — CLI front-end for the multi-agent hub.
//!
//! The desktop app keeps a long-lived hub worker; the CLI is intentionally one-shot.
//! Claude background sessions survive the command (Claude's own daemon holds them).
//! Codex turns run in a child `codex app-server`, so `spawn` / `send` wait for the turn
//! to finish before returning; state and rollout files persist for the next command.

use anyhow::anyhow;
use clap::Subcommand;
use serde_json::json;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tea_agents::types::{AgentEventKind, AgentStatus, Directive, HubSnapshot, Provider, SpawnRequest};
use tea_agents::{AgentPaths, Hub};

mod merge_all;

#[derive(clap::Args)]
pub struct AgentsCli {
    #[command(subcommand)]
    pub cmd: AgentsCmd,
}

#[derive(Subcommand)]
pub enum AgentsCmd {
    /// List discovered agents (live + recent history) across Tea, Claude Code and Codex.
    List {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        all: bool,
    },
    /// Show one agent and its normalized conversation timeline.
    Show {
        id: String,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = 120)]
        limit: usize,
    },
    /// Send a follow-up prompt (or steer a running turn). `--now` interrupts a busy
    /// Claude background turn; Codex active turns are steered in place.
    Send {
        id: String,
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        /// Interrupt a busy Claude background turn and send immediately.
        #[arg(long)]
        now: bool,
        /// Wait for the turn to finish and print the final assistant message.
        #[arg(long)]
        wait: bool,
        #[arg(long, default_value_t = 300)]
        wait_secs: u64,
        /// During --wait, automatically accept pending approval requests (opt-in).
        #[arg(long)]
        auto_approve: bool,
        #[arg(long)]
        json: bool,
    },
    /// Interrupt the active turn / stop a Claude background session.
    Interrupt {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Stop a managed background session (the conversation is kept).
    Stop {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Start a new Claude Code background session or Codex thread.
    Spawn {
        #[arg(long)]
        provider: String,
        /// Catalog agent id for ACP providers (e.g. gemini, opencode, goose).
        #[arg(long)]
        agent: Option<String>,
        #[arg(long, default_value = "")]
        prompt: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        permission: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = 300)]
        wait_secs: u64,
        /// While waiting, automatically accept pending approval requests (opt-in).
        #[arg(long)]
        auto_approve: bool,
        /// Run the agent in its own git worktree (default: auto when the workspace is a git repo with a commit).
        #[arg(long, conflicts_with = "no_isolate")]
        isolate: bool,
        /// Do not create a git worktree; run directly in the shared workspace.
        #[arg(long)]
        no_isolate: bool,
    },
    /// Auto-guide a managed agent toward a goal until it ends its final message with [TEA_DONE].
    Guide {
        id: String,
        #[arg(long)]
        goal: String,
        #[arg(long, default_value_t = 8)]
        max_nudges: u32,
        /// Keep this process alive as the supervisor until the directive completes/stops.
        #[arg(long)]
        stay: bool,
        /// When supervising, automatically accept pending approval requests (opt-in).
        #[arg(long)]
        auto_approve: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove auto-guidance from an agent.
    Unguide {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Answer a pending Codex / ACP approval request (accept | acceptForSession | decline | cancel).
    Approve {
        id: String,
        #[arg(long)]
        request: String,
        #[arg(long, default_value = "accept")]
        decision: String,
        #[arg(long)]
        json: bool,
    },
    /// Show the unified diff of an isolated agent's worktree (not applied to the main workspace).
    Diff {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Apply an isolated agent worktree's full delta to the clean main workspace (unstaged).
    Apply {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// GitHub-style merge: three-way merge the agent branch in a temporary integration
    /// worktree, run checks (auto-detected build/test by default), and land it as a real
    /// merge commit on the main branch only if every check passes (--no-commit leaves it unstaged).
    ///
    /// With --all, merge every agent of this repository that is done, one after the other.
    /// An agent whose work conflicts is left out and asked to resolve it; the rest goes on.
    Merge {
        #[arg(required_unless_present = "all")]
        id: Option<String>,
        /// Merge all agents of the repository in the current folder.
        #[arg(long, conflicts_with_all = ["id", "no_commit"])]
        all: bool,
        /// With --all: only report conflicts. Leave the agents and their worktrees alone.
        #[arg(long, requires = "all")]
        no_hand_back: bool,
        /// CI command to run in the integration worktree (repeatable; overrides auto-detection).
        #[arg(long = "check")]
        checks: Vec<String>,
        /// Allow merging without CI checks when --check is omitted and no project build/test
        /// plan can be detected (explicit opt-in; conflicts are still checked by git).
        #[arg(long)]
        no_detect: bool,
        /// Deprecated: merging now creates a merge commit by default (kept for compatibility).
        #[arg(long, conflicts_with = "no_commit")]
        commit: bool,
        /// Leave the verified merge result as unstaged changes instead of creating a merge commit.
        #[arg(long)]
        no_commit: bool,
        /// Per-check timeout in seconds, and the longest wait for other merges into this repository.
        #[arg(long, default_value_t = 600)]
        timeout_secs: u64,
        #[arg(long)]
        json: bool,
    },
    /// GitHub-style "update branch": merge the current main into the agent's branch so
    /// conflicts surface in the worktree, resolve them, then run `merge` again.
    Sync {
        id: String,
        /// Abort an in-progress sync merge in the worktree and restore it.
        #[arg(long)]
        abort: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove an isolated agent's worktree and branch.
    Cleanup {
        id: String,
        /// Remove even if the agent is busy or the worktree has uncommitted changes.
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// Acknowledge a file-conflict pause and allow future prompts for this agent again.
    Resume {
        id: String,
        #[arg(long)]
        json: bool,
    },
}

pub fn run(cli: AgentsCli) -> anyhow::Result<i32> {
    match cli.cmd {
        AgentsCmd::List { json, all } => cmd_list(json, all),
        AgentsCmd::Show { id, json, limit } => cmd_show(&id, json, limit),
        AgentsCmd::Send { id, text, now, wait, wait_secs, auto_approve, json } => cmd_send(&id, &text.join(" "), now, wait, wait_secs, auto_approve, json),
        AgentsCmd::Interrupt { id, json } => cmd_stop(&id, false, json),
        AgentsCmd::Stop { id, json } => cmd_stop(&id, true, json),
        AgentsCmd::Spawn { provider, agent, prompt, cwd, model, permission, json, wait_secs, auto_approve, isolate, no_isolate } => {
            let isolate = if isolate {
                Some(true)
            } else if no_isolate {
                Some(false)
            } else {
                None
            };
            cmd_spawn(provider, agent, prompt, cwd, model, permission, json, wait_secs, auto_approve, isolate)
        }
        AgentsCmd::Guide { id, goal, max_nudges, stay, auto_approve, json } => cmd_guide(&id, &goal, max_nudges, stay, auto_approve, json),
        AgentsCmd::Unguide { id, json } => cmd_unguide(&id, json),
        AgentsCmd::Approve { id, request, decision, json } => cmd_approve(&id, &request, &decision, json),
        AgentsCmd::Diff { id, json } => cmd_diff(&id, json),
        AgentsCmd::Apply { id, json } => cmd_apply(&id, json),
        AgentsCmd::Merge { id, all: _, no_hand_back, checks, no_detect, commit: _, no_commit, timeout_secs, json } => match id {
            Some(id) => cmd_merge(&id, checks, no_detect, !no_commit, timeout_secs, json),
            None => merge_all::run(checks, no_detect, timeout_secs, !no_hand_back, json),
        },
        AgentsCmd::Sync { id, abort, json } => cmd_sync(&id, abort, json),
        AgentsCmd::Cleanup { id, force, json } => cmd_cleanup(&id, force, json),
        AgentsCmd::Resume { id, json } => cmd_resume(&id, json),
    }
}

fn hub() -> Hub {
    Hub::new(AgentPaths::detect())
}

fn print_warnings(snap: &HubSnapshot) {
    for w in &snap.warnings {
        eprintln!("warning: {w}");
    }
}

fn fmt_age(updated: Option<i64>) -> String {
    let Some(ts) = updated.filter(|t| *t > 0) else { return "-".into() };
    let now = tea_agents::util::now_secs();
    let d = (now - ts).max(0);
    if d < 60 {
        format!("{d}s ago")
    } else if d < 3600 {
        format!("{}m ago", d / 60)
    } else if d < 86_400 {
        format!("{}h ago", d / 3600)
    } else {
        format!("{}d ago", d / 86_400)
    }
}

fn cmd_list(json: bool, _all: bool) -> anyhow::Result<i32> {
    let mut hub = hub();
    let snap = hub.refresh();
    if json {
        println!("{}", serde_json::to_string_pretty(&snap.agents)?);
        return Ok(0);
    }
    print_warnings(&snap);
    if snap.agents.is_empty() {
        println!("No agents found (no live Claude/Codex sessions, transcripts or Tea sessions yet).");
        return Ok(0);
    }
    println!("{:<8} {:<7} {:<58} {:<34} {:<14} UPDATED", "STATUS", "AGENT", "KEY", "TITLE", "WORKSPACE");
    for a in &snap.agents {
        let title: String = a.display_title().chars().take(32).collect();
        println!("{:<8} {:<7} {:<58} {:<34} {:<14} {}", a.status.label(), a.provider.as_str(), a.key, title, a.workspace_label(), fmt_age(a.updated_at));
    }
    if let Some((k, d)) = snap.directives.iter().find(|(_, d)| d.active) {
        println!("\nGuiding {k}: {:?} ({}/{})", d.goal, d.nudges, d.max_nudges);
    }
    for a in &snap.agents {
        if a.paused {
            println!("\nPAUSED {}: {}", a.key, a.conflict_note.as_deref().unwrap_or("file conflict"));
        }
        if let Some(wt) = &a.worktree {
            println!("WORKTREE {}: {} (branch {})", a.key, wt.path, wt.branch);
        }
    }
    for c in &snap.conflicts {
        println!("\nCONFLICT [{}] {}", c.kind, c.message);
    }
    Ok(0)
}

fn print_event(ev: &tea_agents::types::AgentEvent) {
    let title = ev.title.as_deref().filter(|t| !t.is_empty()).map(|t| format!(" · {t}")).unwrap_or_default();
    let text = ev.text.trim();
    if ev.kind == AgentEventKind::ToolResult || ev.kind == AgentEventKind::ToolCall {
        let first: String = text.lines().next().unwrap_or("").chars().take(160).collect();
        println!("[{:?}{title}] {first}", ev.kind);
        if let Some(detail) = ev.detail.as_deref().filter(|d| !d.trim().is_empty()) {
            for line in detail.lines().take(6) {
                println!("    {}", line.chars().take(200).collect::<String>());
            }
        }
    } else {
        println!("[{:?}{title}] {}", ev.kind, text);
    }
}

fn cmd_show(id: &str, json: bool, limit: usize) -> anyhow::Result<i32> {
    let mut hub = hub();
    let snap = hub.refresh();
    let agent = snap.agents.iter().find(|a| a.key == id).cloned().ok_or_else(|| anyhow!("unknown agent `{id}` (try `te agents list`)"))?;
    let tl = hub.timeline(id).map_err(|e| anyhow!(e))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"agent": agent, "timeline": tl}))?);
        return Ok(0);
    }
    println!("{} · {} · {}", agent.display_title(), agent.provider.display_name(), agent.status.label());
    if let Some(ws) = &agent.workspace {
        println!("workspace: {ws}");
    }
    println!("key: {id}");
    if let Some(wt) = &agent.worktree {
        println!("worktree: {} (branch {}, base {}, repo {})", wt.path, wt.branch, wt.base_ref, wt.repo_root);
    }
    if agent.paused {
        println!("paused: {}", agent.conflict_note.as_deref().unwrap_or("file conflict"));
    }
    let caps = &agent.capabilities;
    println!(
        "control: follow_up={} steer={} interrupt={} stop={} fork={} fork_required={} same_session={}",
        caps.follow_up, caps.steer, caps.interrupt, caps.stop, caps.fork, caps.fork_required, caps.same_session
    );
    println!();
    let events = if limit > 0 && tl.events.len() > limit { &tl.events[tl.events.len() - limit..] } else { &tl.events[..] };
    for ev in events {
        print_event(ev);
    }
    if tl.truncated {
        println!("… older events omitted");
    }
    Ok(0)
}

fn wait_for_idle(hub: &mut Hub, key: &str, wait_secs: u64, auto_approve: bool) -> HubSnapshot {
    let deadline = Instant::now() + Duration::from_secs(wait_secs);
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let snap = hub.refresh();
        if auto_approve && !snap.approvals.is_empty() {
            for ap in snap.approvals.clone() {
                let _ = hub.answer_approval(&ap.key, &ap.request_id, "accept");
            }
            continue;
        }
        if let Some(a) = snap.agents.iter().find(|a| a.key == key) {
            if !matches!(a.status, AgentStatus::Working | AgentStatus::WaitingApproval | AgentStatus::WaitingInput) {
                return snap;
            }
        }
        if Instant::now() >= deadline {
            return snap;
        }
    }
}

fn last_assistant(hub: &mut Hub, key: &str) -> String {
    hub.timeline(key).ok().and_then(|tl| tl.events.iter().rev().find(|e| e.kind == AgentEventKind::Assistant).map(|e| e.text.clone())).unwrap_or_default()
}

fn cmd_send(id: &str, text: &str, now: bool, wait: bool, wait_secs: u64, auto_approve: bool, json: bool) -> anyhow::Result<i32> {
    let mut hub = hub();
    hub.refresh();
    let outcome = hub.send(id, text, now).map_err(|e| anyhow!(e))?;
    let provider = outcome.provider;
    let should_wait = wait || provider == Provider::Codex || provider == Provider::Acp;
    let mut snap = if should_wait {
        let s = wait_for_idle(&mut hub, &outcome.key, wait_secs.max(1), auto_approve);
        print_warnings(&s);
        s
    } else {
        print_warnings(&hub.refresh());
        hub.snapshot()
    };
    let final_agent = snap.agents.iter().find(|a| a.key == outcome.key).cloned();
    let answer = if should_wait { last_assistant(&mut hub, &outcome.key) } else { String::new() };
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"outcome": outcome, "agent": final_agent, "last_assistant": answer}))?);
        return Ok(0);
    }
    println!("{}", outcome.message);
    if outcome.forked {
        println!("new agent key: {}", outcome.key);
    }
    if let Some(a) = &final_agent {
        if should_wait {
            println!("status: {}", a.status.label());
        }
    }
    if !answer.trim().is_empty() {
        println!("\n{answer}");
    }
    snap.warnings.clear();
    Ok(0)
}

fn cmd_stop(id: &str, stop: bool, json: bool) -> anyhow::Result<i32> {
    let mut hub = hub();
    hub.refresh();
    let msg = if stop { hub.stop(id) } else { hub.interrupt(id) }.map_err(|e| anyhow!(e))?;
    hub.refresh();
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "message": msg}))?);
    } else {
        println!("{msg}");
    }
    Ok(0)
}

fn cmd_spawn(
    provider: String,
    agent: Option<String>,
    prompt: String,
    cwd: Option<PathBuf>,
    model: Option<String>,
    permission: Option<String>,
    json: bool,
    wait_secs: u64,
    auto_approve: bool,
    isolate: Option<bool>,
) -> anyhow::Result<i32> {
    let provider = Provider::parse(&provider).map_err(|e| anyhow!(e))?;
    let cwd = cwd.unwrap_or(std::env::current_dir()?);
    let cwd = cwd.canonicalize().map_err(|e| anyhow!("workspace {}: {e}", cwd.display()))?;
    let mut hub = hub();
    hub.refresh();
    let outcome = hub
        .spawn(SpawnRequest { provider, agent_id: agent, cwd: cwd.to_string_lossy().to_string(), prompt, model, permission, isolate })
        .map_err(|e| anyhow!(e))?;
    let should_wait = provider == Provider::Codex || provider == Provider::Acp;
    let snap = if should_wait { wait_for_idle(&mut hub, &outcome.key, wait_secs.max(1), auto_approve) } else { hub.refresh() };
    print_warnings(&snap);
    let final_agent = snap.agents.iter().find(|a| a.key == outcome.key).cloned();
    let answer = if should_wait { last_assistant(&mut hub, &outcome.key) } else { String::new() };
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"outcome": outcome, "agent": final_agent, "last_assistant": answer}))?);
        return Ok(0);
    }
    println!("{}", outcome.message);
    println!("agent: {}", outcome.key);
    if let Some(a) = &final_agent {
        println!("status: {}", a.status.label());
    }
    if !answer.trim().is_empty() {
        println!("\n{answer}");
    }
    Ok(0)
}

fn describe_directive(d: &Directive) -> String {
    if d.completed {
        format!("completed after {} nudge(s)", d.nudges)
    } else if d.active {
        format!("active · {}/{} nudges · goal: {}", d.nudges, d.max_nudges, d.goal)
    } else {
        format!("inactive · {}/{} nudges · goal: {}", d.nudges, d.max_nudges, d.goal)
    }
}

fn cmd_guide(id: &str, goal: &str, max_nudges: u32, stay: bool, auto_approve: bool, json: bool) -> anyhow::Result<i32> {
    let mut hub = hub();
    hub.refresh();
    let d = hub.set_directive(id, goal, true, max_nudges).map_err(|e| anyhow!(e))?;
    if !stay {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &json!({"ok": true, "directive": d, "note": "Auto-guidance runs while the Tea desktop app or `te agents guide --stay` is running."})
                )?
            );
        } else {
            println!("Directive saved for {id}: {}", describe_directive(&d));
            println!("It will be driven by the Tea desktop app, or run `te agents guide {} --goal ... --stay` to supervise from this terminal.", id);
        }
        return Ok(0);
    }
    // Long-lived supervisor loop.
    println!("Supervising {id}: {}", describe_directive(&d));
    let started = Instant::now();
    loop {
        let snap = hub.refresh();
        if auto_approve && !snap.approvals.is_empty() {
            for ap in snap.approvals.clone() {
                let _ = hub.answer_approval(&ap.key, &ap.request_id, "accept");
            }
        }
        for ev in hub.take_events() {
            match ev {
                tea_agents::types::HubEvent::Toast { text, .. } => println!("  · {text}"),
                tea_agents::types::HubEvent::Error(e) => eprintln!("  ! {e}"),
                _ => {}
            }
        }
        if let Some((_, d)) = snap.directives.iter().find(|(k, _)| k == id) {
            if !d.active || d.completed {
                if json {
                    println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "directive": d, "snapshot": snap}))?);
                } else {
                    println!("Done: {}", describe_directive(d));
                }
                return Ok(0);
            }
        }
        if started.elapsed() > Duration::from_secs(6 * 3600) {
            eprintln!("supervisor timeout after 6h; directive kept for the desktop app");
            return Ok(1);
        }
        std::thread::sleep(Duration::from_millis(1500));
    }
}

fn cmd_unguide(id: &str, json: bool) -> anyhow::Result<i32> {
    let mut hub = hub();
    hub.clear_directive(id).map_err(|e| anyhow!(e))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "agent": id}))?);
    } else {
        println!("Auto-guidance stopped for {id}.");
    }
    Ok(0)
}

fn cmd_approve(id: &str, request: &str, decision: &str, json: bool) -> anyhow::Result<i32> {
    let mut hub = hub();
    hub.refresh();
    hub.answer_approval(id, request, decision).map_err(|e| anyhow!(e))?;
    let snap = hub.refresh();
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "approvals": snap.approvals}))?);
    } else {
        println!("Answered approval {request} ({decision}) for {id}.");
    }
    Ok(0)
}

fn cmd_diff(id: &str, json: bool) -> anyhow::Result<i32> {
    let mut hub = hub();
    hub.refresh();
    let diff = hub.agent_diff(id).map_err(|e| anyhow!(e))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "agent": id, "diff": diff, "bytes": diff.len()}))?);
    } else if diff.trim().is_empty() {
        println!("No changes in the worktree of {id}.");
    } else {
        print!("{diff}");
        if !diff.ends_with('\n') {
            println!();
        }
    }
    Ok(0)
}

fn cmd_apply(id: &str, json: bool) -> anyhow::Result<i32> {
    let mut hub = hub();
    hub.refresh();
    let msg = hub.agent_apply(id).map_err(|e| anyhow!(e))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "agent": id, "message": msg}))?);
    } else {
        println!("{msg}");
    }
    Ok(0)
}

/// The checks to run on a merge: those given, or else those found in the project.
fn checks_for(repo: &str, mut checks: Vec<String>, no_detect: bool, json: bool) -> anyhow::Result<Vec<String>> {
    if checks.is_empty() && !no_detect {
        let plan = tea_runner::detect_verify_plan(std::path::Path::new(repo));
        checks = plan.commands.iter().map(|c| c.display()).collect();
        if !json && !checks.is_empty() {
            println!("CI plan ({}) detected for {}:", plan.language, repo);
            for c in &checks {
                println!("  · {c}");
            }
        }
        // A merge with no checks only detects textual git conflicts; semantic conflicts
        // (e.g. an agent rewrote a type or variable another agent relies on) would land
        // unverified. Require an explicit --no-detect opt-out instead of silently merging.
        if checks.is_empty() {
            return Err(anyhow!(
                "No CI check available for {}: merging without checks would only detect textual git conflicts. Pass --check \"CMD\" (repeatable) to verify the merged result, or --no-detect to explicitly merge without checks.",
                repo
            ));
        }
    }
    Ok(checks)
}

fn cmd_merge(id: &str, checks: Vec<String>, no_detect: bool, commit: bool, timeout_secs: u64, json: bool) -> anyhow::Result<i32> {
    let mut hub = hub();
    let snap = hub.refresh();
    let agent = snap.agents.iter().find(|a| a.key == id).cloned().ok_or_else(|| anyhow!("unknown agent `{id}` (try `te agents list`)"))?;
    let wt = agent.worktree.clone().ok_or_else(|| anyhow!("Agent {id} has no isolated worktree to merge."))?;
    let checks = checks_for(&wt.repo_root, checks, no_detect, json)?;
    let outcome = hub.agent_merge(id, &checks, commit, timeout_secs).map_err(|e| anyhow!(e))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "agent": id, "merge": outcome}))?);
        return Ok(0);
    }
    for c in &outcome.checks {
        println!("✓ {}", c.command);
    }
    if outcome.base_moved {
        println!("Note: main HEAD moved since the worktree was created; three-way merged onto the newer HEAD.");
    }
    if outcome.committed {
        println!("Merged {id} into the main branch {} with a merge commit.", wt.repo_root);
        println!("Worktree kept for inspection; remove it with `te agents cleanup {id}` (the merged branch is deleted safely).");
    } else {
        println!("Merged {id} into the main workspace as unstaged changes (--no-commit); commit or stash them before the next merge.");
        println!("Worktree kept; remove it with `te agents cleanup {id}` once satisfied (the unmerged branch is preserved).");
    }
    Ok(0)
}

fn cmd_sync(id: &str, abort: bool, json: bool) -> anyhow::Result<i32> {
    let mut hub = hub();
    hub.refresh();
    let outcome = hub.agent_sync(id, abort).map_err(|e| anyhow!(e))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "agent": id, "sync": outcome}))?);
        return Ok(0);
    }
    println!("{}", outcome.message);
    if !outcome.clean {
        println!("Conflicting files: {}", outcome.conflicts.join(", "));
        println!("Resolve them in the agent worktree (or let the agent do it), stage with `git add <files>`, then run `te agents merge {id}`.");
        println!("To cancel instead: `te agents sync {id} --abort`.");
    }
    Ok(0)
}

fn cmd_cleanup(id: &str, force: bool, json: bool) -> anyhow::Result<i32> {
    let mut hub = hub();
    hub.refresh();
    let msg = hub.agent_cleanup(id, force).map_err(|e| anyhow!(e))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "agent": id, "message": msg}))?);
    } else {
        println!("{msg}");
    }
    Ok(0)
}

fn cmd_resume(id: &str, json: bool) -> anyhow::Result<i32> {
    let mut hub = hub();
    hub.refresh();
    let msg = hub.resume_agent(id).map_err(|e| anyhow!(e))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "agent": id, "message": msg}))?);
    } else {
        println!("{msg}");
    }
    Ok(0)
}
