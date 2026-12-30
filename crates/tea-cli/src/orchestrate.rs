//! CLI subcommands for the orchestration layer (`te item ...`,
//! `te task ...`), adapted from MiniMax "Bunny" items/tasks/materials.
//!
//! Store-only commands (`item *`, `task list/show/cancel/pause`) read/write
//! `<workspace>/.tea/orchestrator.json` without needing a provider or a
//! running RPC server. `task dispatch --wait` / `task steer --wait` build the
//! full engine in this process and run the task to completion (streaming text
//! and line-mode approval prompts); without `--wait` a task is recorded as
//! `queued` and picked up by the next desktop/RPC process (`resume_queued`).

use crate::config::AppConfig;
use crate::run::{
    apply_effective_settings, attach_mcp, build_policy_rules, hook_specs, parse_approval_answer, parse_policy_mode, register_new_session, register_subagent,
    role_models, shutdown_mcp, subagent_config, verifier_model, FileGrantSink,
};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tea_core::{ApprovalDecision, ApprovalRequest, Budget, RunConfig};
use tea_llm::mock::MockProvider;
use tea_llm::provider::Provider;
use tea_orchestrator::{DenyAllApprover, Item, Orchestrator, OrchestratorConfig, OrchestratorEvent, Task, TaskApprovalHandler, TaskStatus};

#[derive(Debug, Clone, Default)]
pub struct ExecOpts {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub policy_mode: Option<String>,
    pub no_verify: bool,
    pub no_plan: bool,
    pub max_steps: Option<u32>,
    /// PTC mode: the model sees only `run_code` + a generated SDK.
    pub ptc: bool,
    /// `--layout-mode` override (off | warn | enforce | fix).
    pub layout_mode: Option<String>,
}

pub enum ItemAction {
    List { json: bool },
    Show { item_id: String, json: bool },
    Create { title: String, goal: String, brief: String, projects: Vec<String>, json: bool },
    Update { item_id: String, title: Option<String>, goal: Option<String>, brief: Option<String>, projects: Vec<String>, json: bool },
    Delete { item_id: String, json: bool },
}

pub struct ItemArgs {
    pub action: ItemAction,
    pub cwd: Option<PathBuf>,
}

pub enum TaskAction {
    List {
        item: Option<String>,
        json: bool,
    },
    Show {
        task_id: String,
        json: bool,
    },
    Dispatch {
        prompt: String,
        item: Option<String>,
        item_title: Option<String>,
        title: Option<String>,
        wait: bool,
        isolate: Option<bool>,
        exec: ExecOpts,
        json: bool,
    },
    Cancel {
        task_id: String,
        json: bool,
    },
    Pause {
        task_id: String,
        json: bool,
    },
    Steer {
        task_id: String,
        text: String,
        wait: bool,
        exec: ExecOpts,
        json: bool,
    },
    Cleanup {
        task_id: String,
        force: bool,
        delete_branch: bool,
        json: bool,
    },
    Diff {
        task_id: String,
        json: bool,
    },
    Apply {
        task_id: String,
        json: bool,
    },
}

pub struct TaskArgs {
    pub action: TaskAction,
    pub cwd: Option<PathBuf>,
}

fn resolve_cwd(cwd: &Option<PathBuf>) -> anyhow::Result<PathBuf> {
    match cwd {
        Some(c) => Ok(c.clone()),
        None => Ok(std::env::current_dir()?),
    }
}

fn print_json(v: &serde_json::Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

/// Orchestrator over the store with no real provider/worker: enough for
/// item CRUD and task list/show/cancel/pause, and for enqueueing deferred
/// tasks (which deliberately do NOT start in this process).
fn store_only(cwd: &Path) -> Orchestrator {
    let artifacts = cwd.join(".tea/artifacts");
    let registry = Arc::new(tea_tools::default_registry(&artifacts));
    let policy = Arc::new(tea_policy::PolicyEngine::new(cwd, tea_policy::PolicyMode::FullAccess, vec![]));
    Orchestrator::new(OrchestratorConfig {
        workspace: cwd.to_path_buf(),
        provider: Arc::new(MockProvider::new(vec![])) as Arc<dyn Provider>,
        registry,
        policy,
        policy_mode: tea_policy::PolicyMode::FullAccess,
        policy_rules: vec![],
        grant_sink: None,
        hooks: None,
        verifier_model: None,
        verify_commands: vec![],
        run_cfg: RunConfig::new("mock"),
        max_concurrent: 1,
        approver: Arc::new(DenyAllApprover),
    })
}

/// Cancel orchestration tasks bound to `session` in the persisted store
/// (`<workspace>/.tea/orchestrator.json`). Store-only and best-effort: returns
/// the number of tasks cancelled. Workers running in another process are not
/// interrupted, but their persisted task state becomes terminal (`cancelled`)
/// so queued/paused tasks are not picked up again.
pub(crate) fn cancel_tasks_for_session(cwd: &Path, session: &str) -> usize {
    // Don't create `.tea/` (and the store lock file) for workspaces that never
    // used the orchestrator.
    if !cwd.join(".tea").join("orchestrator.json").is_file() {
        return 0;
    }
    let orch = store_only(cwd);
    let Ok(tasks) = orch.list_tasks(None) else { return 0 };
    let mut cancelled = 0;
    for t in tasks {
        if t.session_id == session && !t.status.is_terminal() && orch.cancel(&t.id).is_ok() {
            cancelled += 1;
        }
    }
    cancelled
}

/// Register a new orchestration task's session in the session registry
/// (best-effort; the events path matches the log the orchestrator writes when
/// the task runs).
fn register_task_session(cwd: &Path, task: &Task) {
    let events_path = tea_workspace::sessions::session_events_path(cwd, &task.session_id);
    register_new_session(cwd, &task.session_id, &events_path, Some(&task.title));
}

/// Line-mode approval prompt for `--wait` runs (same keys as the line TUI:
/// `o`/`s`/`a`/`d [feedback]`; stdin closed → fail-closed deny).
struct CliApprover;

#[async_trait::async_trait]
impl TaskApprovalHandler for CliApprover {
    async fn approve_task(&self, task_id: &str, req: ApprovalRequest) -> ApprovalDecision {
        use tokio::io::AsyncBufReadExt;
        println!();
        println!("── task {task_id}: approval required ──");
        println!("tool: {}  action: {}  resource: {}", req.tool, req.action, req.resource);
        if !req.reason.is_empty() {
            println!("reason: {}", req.reason);
        }
        println!("preview: {}", req.preview.chars().take(400).collect::<String>());
        if !req.rememberable {
            println!("(non-rememberable request: session/always answers are treated as allow once)");
        }
        let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        loop {
            eprint!("[o] allow once  [s] allow for session  [a] always allow  [d] deny  (d <feedback>) > ");
            let _ = std::io::stderr().flush();
            match lines.next_line().await {
                Ok(Some(line)) => {
                    if let Some(dec) = parse_approval_answer(&line, req.rememberable) {
                        return dec;
                    }
                    eprintln!("invalid answer; type o, s, a or d [feedback]");
                }
                _ => return ApprovalDecision::Deny { feedback: Some("input closed (fail-closed)".into()) },
            }
        }
    }
}

/// Build the full engine (provider, policy, registry + MCP + subagent, hooks,
/// verifier, grant sink) for a `--wait` task run in this process.
async fn build_exec(cwd: &Path, opts: &ExecOpts) -> anyhow::Result<(Orchestrator, Vec<tea_mcp::McpSession>)> {
    let eff = tea_config::load_effective(cwd);
    for w in &eff.warnings {
        eprintln!("config warning: {w}");
    }
    let provider_arg = opts.provider.clone().or_else(|| eff.config.provider.clone()).unwrap_or_else(|| "mock".to_string());
    let model_arg = opts.model.clone().or_else(|| eff.config.model.clone());
    let cfg = AppConfig::resolve(provider_arg, model_arg, opts.base_url.clone(), None, None);
    let provider = cfg.build_provider()?;
    let policy_mode = parse_policy_mode(opts.policy_mode.clone().or_else(|| eff.config.policy_mode.clone()).as_deref())?;
    let config_dir = tea_config::default_config_dir();
    let rules = build_policy_rules(cwd, &config_dir, &eff);
    let policy = Arc::new(tea_policy::PolicyEngine::new(cwd, policy_mode, rules.clone()));
    let artifacts = cwd.join(".tea/artifacts");
    let mut registry = tea_tools::default_registry(&artifacts);
    let mcp_sessions = attach_mcp(&mut registry, &eff).await;
    let sub_model = eff.config.subagent_model.clone().unwrap_or_else(|| cfg.model.clone());
    if let Some(sa) = subagent_config(&eff) {
        register_subagent(&mut registry, provider.clone(), &policy, &sub_model, sa);
    }
    let registry = Arc::new(registry);
    let mut run_cfg = RunConfig {
        model: cfg.model.clone(),
        max_output_tokens: cfg.max_output_tokens,
        temperature: cfg.temperature,
        budget: Budget { max_steps: opts.max_steps.unwrap_or(0), max_tool_calls: 0 },
        context_window: eff.config.context_window,
        verify_gate: !(opts.no_verify || eff.config.no_verify.unwrap_or(false)),
        no_progress_limit: 40,
        plan_first: !opts.no_plan && eff.config.plan_first.unwrap_or(true),
        scope_allow: eff.config.scope_allow.clone(),
        role_models: role_models(&eff),
        compaction_llm: eff.config.compaction_llm.unwrap_or(false),
        reasoning_effort: None,
        step_timeout_ms: 300_000,
        compaction_threshold_ratio: 0.9,
        compaction_headroom_tokens: 32_768,
        compaction_summary_max_tokens: 2048,
        team_enabled: true,
        team_home: None,
        ptc: opts.ptc,
        ptc_limits: Default::default(),
        layout_mode: crate::run::parse_layout_mode_arg(opts.layout_mode.as_deref())?,
        trace_role: tea_core::trace::CallRole::Main,
        trace_target: None,
    };
    apply_effective_settings(&mut run_cfg, &eff);
    let hooks = hook_specs(&eff);
    let hook_runner: Option<Arc<dyn tea_core::HookRunner>> =
        if hooks.is_empty() { None } else { Some(Arc::new(tea_core::CommandHookRunner { hooks, workspace: cwd.to_path_buf() })) };
    let grant_sink: Arc<dyn tea_core::GrantSink> =
        Arc::new(FileGrantSink { config_dir, workspace: cwd.to_path_buf(), ttl_days: eff.config.approval_grant_ttl_days });
    let orch = Orchestrator::new(OrchestratorConfig {
        workspace: cwd.to_path_buf(),
        provider,
        registry,
        policy,
        policy_mode,
        policy_rules: rules,
        grant_sink: Some(grant_sink),
        hooks: hook_runner,
        verifier_model: verifier_model(&eff, &cfg.model),
        verify_commands: eff.verify_commands(),
        run_cfg,
        max_concurrent: 3,
        approver: Arc::new(CliApprover),
    });
    Ok((orch, mcp_sessions))
}

fn print_item_human(item: &Item) {
    println!("id:       {}", item.id);
    println!("title:    {}", item.title);
    println!("goal:     {}", item.goal);
    println!("brief:    {}", item.brief);
    if !item.projects.is_empty() {
        println!("projects: {}", item.projects.join(", "));
    }
    println!("created:  {}  updated: {}", item.created_at, item.updated_at);
}

fn print_task_human(t: &Task) {
    println!("id:               {}", t.id);
    println!("title:            {}", t.title);
    println!("status:           {}", t.status.as_str());
    println!("item:             {}", t.item_id);
    println!("session:          {}", t.session_id);
    println!("model:            {}", t.model);
    println!("steps: {}  tools: {}  tokens: in={} out={} cache_read={}", t.steps, t.tool_calls, t.input_tokens, t.output_tokens, t.cache_read_tokens);
    if let Some(d) = t.duration_ms {
        println!("duration_ms:      {d}");
    }
    if t.isolate {
        match &t.worktree {
            Some(w) => println!("worktree:         {} (branch {})", w.path, w.branch),
            None => println!("worktree:         (none — cleaned up)"),
        }
    }
    println!("prompt:           {}", t.prompt.lines().next().unwrap_or(""));
    if let Some(s) = &t.summary {
        println!("summary:          {s}");
    }
    if let Some(e) = &t.error {
        println!("error:            {e}");
    }
    if let Some(r) = &t.report {
        if !r.files.is_empty() {
            println!("files:            {}", r.files.join(", "));
        }
        for v in &r.verification {
            println!("verification:     {v}");
        }
        for risk in &r.risks {
            println!("risk:             {risk}");
        }
    }
}

pub async fn item(args: ItemArgs) -> anyhow::Result<i32> {
    let cwd = resolve_cwd(&args.cwd)?;
    let orch = store_only(&cwd);
    match args.action {
        ItemAction::List { json } => {
            let items = orch.list_items().map_err(anyhow::Error::msg)?;
            if json {
                print_json(&json!({"items": items}));
            } else if items.is_empty() {
                println!("(no items)");
            } else {
                for i in &items {
                    println!("{}  {}", i.id, i.title);
                    if !i.goal.is_empty() {
                        println!("    goal: {}", i.goal);
                    }
                }
            }
        }
        ItemAction::Show { item_id, json } => {
            let item = orch.get_item(&item_id).map_err(anyhow::Error::msg)?;
            if json {
                print_json(&json!({"item": item}));
            } else {
                print_item_human(&item);
            }
        }
        ItemAction::Create { title, goal, brief, projects, json } => {
            let item = orch.create_item(&title, &goal, &brief, projects).map_err(anyhow::Error::msg)?;
            if json {
                print_json(&json!({"item": item}));
            } else {
                println!("created {}  {}", item.id, item.title);
            }
        }
        ItemAction::Update { item_id, title, goal, brief, projects, json } => {
            let projects = if projects.is_empty() { None } else { Some(projects) };
            let item = orch.update_item(&item_id, title, goal, brief, projects).map_err(anyhow::Error::msg)?;
            if json {
                print_json(&json!({"item": item}));
            } else {
                println!("updated {}  {}", item.id, item.title);
            }
        }
        ItemAction::Delete { item_id, json } => {
            orch.delete_item(&item_id).map_err(anyhow::Error::msg)?;
            if json {
                print_json(&json!({"deleted": true, "item_id": item_id}));
            } else {
                println!("deleted {item_id}");
            }
        }
    }
    Ok(0)
}

async fn wait_and_report(
    orch: &Orchestrator,
    mut rx: tokio::sync::broadcast::Receiver<OrchestratorEvent>,
    task_id: &str,
    json_out: bool,
) -> anyhow::Result<i32> {
    let mut printed = false;
    let mut last_status = String::new();
    let final_task = loop {
        match rx.recv().await {
            Ok(OrchestratorEvent::TaskDelta { task_id: tid, kind, delta }) if tid == task_id => {
                if kind == "text" && !json_out {
                    print!("{delta}");
                    let _ = std::io::stdout().flush();
                    printed = true;
                }
            }
            Ok(OrchestratorEvent::TaskUpdate { task }) if task.id == task_id => {
                let st = task.status.as_str().to_string();
                if st != last_status {
                    if !json_out {
                        if printed {
                            println!();
                            printed = false;
                        }
                        eprintln!("[task] {st}");
                    }
                    last_status = st;
                }
                if task.status.is_terminal() {
                    break *task;
                }
            }
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => break orch.get_task(task_id).map_err(anyhow::Error::msg)?,
        }
    };
    if json_out {
        print_json(&json!({"task": final_task}));
    } else {
        if printed {
            println!();
        }
        println!(
            "[{} · steps={} · tools={} · tokens in={} out={} cache_read={}]",
            final_task.status.as_str(),
            final_task.steps,
            final_task.tool_calls,
            final_task.input_tokens,
            final_task.output_tokens,
            final_task.cache_read_tokens
        );
        if let Some(s) = &final_task.summary {
            println!("summary: {s}");
        }
        if let Some(e) = &final_task.error {
            println!("error: {e}");
        }
        if let Some(r) = &final_task.report {
            if !r.files.is_empty() {
                println!("files: {}", r.files.join(", "));
            }
            for v in &r.verification {
                println!("verification: {v}");
            }
            for risk in &r.risks {
                println!("risk: {risk}");
            }
        }
    }
    Ok(if final_task.status == TaskStatus::Done { 0 } else { 1 })
}

pub async fn task(args: TaskArgs) -> anyhow::Result<i32> {
    let cwd = resolve_cwd(&args.cwd)?;
    match args.action {
        TaskAction::List { item, json } => {
            let orch = store_only(&cwd);
            let tasks = orch.list_tasks(item.as_deref()).map_err(anyhow::Error::msg)?;
            if json {
                print_json(&json!({"tasks": tasks}));
            } else if tasks.is_empty() {
                println!("(no tasks)");
            } else {
                for t in &tasks {
                    println!(
                        "{}  [{}]  {}  (item={}, steps={}, tokens in={} out={})",
                        t.id,
                        t.status.as_str(),
                        t.title,
                        t.item_id,
                        t.steps,
                        t.input_tokens,
                        t.output_tokens
                    );
                }
            }
            Ok(0)
        }
        TaskAction::Show { task_id, json } => {
            let orch = store_only(&cwd);
            let t = orch.get_task(&task_id).map_err(anyhow::Error::msg)?;
            if json {
                print_json(&json!({"task": t}));
            } else {
                print_task_human(&t);
            }
            Ok(0)
        }
        TaskAction::Dispatch { prompt, item, item_title, title, wait, isolate, exec, json: json_out } => {
            if !wait {
                let orch = store_only(&cwd);
                let t = orch
                    .enqueue_deferred_with_isolation(item.as_deref(), item_title.as_deref(), &prompt, title.as_deref(), isolate)
                    .map_err(anyhow::Error::msg)?;
                register_task_session(&cwd, &t);
                if json_out {
                    print_json(&json!({"task": t}));
                } else {
                    println!("{}", t.id);
                    eprintln!(
                        "queued in {} — it will run when a desktop/RPC session picks it up (resume_queued), or re-run with --wait to execute here now",
                        cwd.join(".tea/orchestrator.json").display()
                    );
                }
                return Ok(0);
            }
            let (orch, mcp_sessions) = build_exec(&cwd, &exec).await?;
            let rx = orch.subscribe();
            let t = match orch.dispatch_with_isolation(item.as_deref(), item_title.as_deref(), &prompt, title.as_deref(), isolate) {
                Ok(t) => t,
                Err(e) => {
                    shutdown_mcp(&mcp_sessions).await;
                    return Err(anyhow::anyhow!(e));
                }
            };
            if let Some(w) = &t.worktree {
                eprintln!("worktree: {} (branch {})", w.path, w.branch);
            }
            register_task_session(&cwd, &t);
            let code = wait_and_report(&orch, rx, &t.id, json_out).await;
            shutdown_mcp(&mcp_sessions).await;
            code
        }
        TaskAction::Cancel { task_id, json: json_out } => {
            let orch = store_only(&cwd);
            let t = orch.get_task(&task_id).map_err(anyhow::Error::msg)?;
            match t.status {
                TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled => {
                    eprintln!("task {task_id} is already {}", t.status.as_str());
                    Ok(0)
                }
                TaskStatus::Running | TaskStatus::WaitingApproval => {
                    eprintln!("task {task_id} is {} in another process (use desktop/RPC to cancel it)", t.status.as_str());
                    Ok(1)
                }
                TaskStatus::Queued | TaskStatus::Paused => {
                    let updated = orch.cancel(&task_id).map_err(anyhow::Error::msg)?;
                    if json_out {
                        print_json(&json!({"task": updated}));
                    } else {
                        println!("{}  [{}]", updated.id, updated.status.as_str());
                    }
                    Ok(0)
                }
            }
        }
        TaskAction::Pause { task_id, json: json_out } => {
            let orch = store_only(&cwd);
            let t = orch.get_task(&task_id).map_err(anyhow::Error::msg)?;
            match t.status {
                TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled => {
                    eprintln!("task {task_id} is {} and cannot be paused", t.status.as_str());
                    Ok(1)
                }
                TaskStatus::Running | TaskStatus::WaitingApproval => {
                    eprintln!("task {task_id} is {} in another process (use desktop/RPC to pause it)", t.status.as_str());
                    Ok(1)
                }
                TaskStatus::Queued | TaskStatus::Paused => {
                    let updated = orch.pause(&task_id).map_err(anyhow::Error::msg)?;
                    if json_out {
                        print_json(&json!({"task": updated}));
                    } else {
                        println!("{}  [{}]", updated.id, updated.status.as_str());
                    }
                    Ok(0)
                }
            }
        }
        TaskAction::Steer { task_id, text, wait, exec, json: json_out } => {
            let orch_store = store_only(&cwd);
            let t = orch_store.get_task(&task_id).map_err(anyhow::Error::msg)?;
            if matches!(t.status, TaskStatus::Running | TaskStatus::WaitingApproval) {
                eprintln!("task {task_id} is {} in another process (steer it from desktop/RPC, or wait until it is paused/done)", t.status.as_str());
                return Ok(1);
            }
            if t.status == TaskStatus::Cancelled {
                eprintln!("cancelled task cannot be resumed");
                return Ok(1);
            }
            if !wait {
                eprintln!("task steer runs the follow-up turn in this process; re-run with --wait");
                return Ok(1);
            }
            let (orch, mcp_sessions) = build_exec(&cwd, &exec).await?;
            let rx = orch.subscribe();
            // `task steer` on a stopped (paused/done/failed) task starts a
            // follow-up turn on the same session; while a live worker runs it
            // behaves as a live steer (Orchestrator::follow_up).
            let steered = match orch.follow_up(&task_id, &text) {
                Ok(t) => t,
                Err(e) => {
                    shutdown_mcp(&mcp_sessions).await;
                    eprintln!("{e}");
                    return Ok(1);
                }
            };
            let code = if steered.status.is_terminal() {
                // A synthetic orchestrator cannot execute here, but steer on a
                // non-running task always spawns a worker → status queued.
                if json_out {
                    print_json(&serde_json::to_value(&steered)?);
                }
                Ok(1)
            } else {
                wait_and_report(&orch, rx, &steered.id, json_out).await
            };
            shutdown_mcp(&mcp_sessions).await;
            code
        }
        TaskAction::Cleanup { task_id, force, delete_branch, json: json_out } => {
            let orch = store_only(&cwd);
            match orch.cleanup(&task_id, force, delete_branch) {
                Ok(t) => {
                    if json_out {
                        print_json(&json!({"task": t}));
                    } else {
                        println!("cleaned up worktree for {}  [{}]", t.id, t.status.as_str());
                    }
                    Ok(0)
                }
                Err(e) => {
                    eprintln!("task cleanup error: {e}");
                    Ok(1)
                }
            }
        }
        TaskAction::Diff { task_id, json: json_out } => {
            let orch = store_only(&cwd);
            match orch.task_diff(&task_id) {
                Ok(diff) => {
                    if json_out {
                        print_json(&json!({"task_id": task_id, "diff": diff}));
                    } else {
                        print!("{diff}");
                    }
                    Ok(0)
                }
                Err(e) => {
                    eprintln!("task diff error: {e}");
                    Ok(1)
                }
            }
        }
        TaskAction::Apply { task_id, json: json_out } => {
            let orch = store_only(&cwd);
            match orch.apply(&task_id) {
                Ok(task) => {
                    if json_out {
                        print_json(&json!({"applied": true, "task": task}));
                    } else {
                        println!("applied task {} to main workspace (changes are unstaged)", task.id);
                    }
                    Ok(0)
                }
                Err(e) => {
                    eprintln!("task apply error: {e}");
                    Ok(1)
                }
            }
        }
    }
}
