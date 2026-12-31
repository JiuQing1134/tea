mod ab;
mod agents_cli;
mod audit_cli;
mod audit_gate;
mod bus_cli;
mod config;
mod cua_cli;
mod debug_cli;
mod export;
mod ext_cli;
mod ide;
mod layout_cli;
mod orchestrate;
mod plugin_cli;
mod provider_cli;
mod run;
mod team_cli;
mod tui;

/// Serializes unit tests that mutate process-wide environment variables
/// (`TEA_CONFIG_DIR`, `HOME`, `USERPROFILE`) across test modules.
#[cfg(test)]
pub(crate) static CLI_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "te", version, about = "Tea — a reliable coding agent harness (M0)")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run one task (headless). Use --json for NDJSON events.
    Run(RunCli),
    /// Start the JSONL RPC server on stdin/stdout (for GUI/IDE integrations).
    Rpc(RpcCli),
    /// Interactive terminal session (streaming output, approval prompts, slash commands).
    Tui(TuiCli),
    /// Inspect sessions (list/show/fork/rewind/export/search/delete) stored under ~/.tea/projects/<project>/sessions.
    Sessions(SessionsCli),
    /// Manage workspace trust for project config/skills (status/allow/revoke).
    Trust(TrustCli),
    /// Query the provider account balance / remaining quota (DeepSeek).
    Balance(BalanceCli),
    /// List models exposed by an OpenAI-compatible or Anthropic Messages endpoint.
    Models(ModelsCli),
    /// Manage saved provider profiles (list/set/remove). API keys are hidden
    /// behind masked key hints and protected at rest (Windows DPAPI) by default.
    Provider(provider_cli::ProviderCli),
    /// Inspect or revoke persisted "always allow" approval grants.
    Approvals(ApprovalsCli),
    /// Inspect or clear the taint flag of a session (untrusted-content gate).
    Taint(TaintCli),
    /// Inspect configured MCP servers and the tools they expose.
    Mcp(McpCli),
    /// Run the real-model A/B benchmark (bare loop vs full harness).
    Ab(AbCli),
    /// VS Code-compatible IDE extensions (list/install/enable/run in an isolated Node/Bun host; separate from Agent plugins)
    Ext(ext_cli::ExtCli),
    /// Manage orchestration items (durable work themes: goal, brief, projects).
    Item(ItemCli),
    /// Manage orchestrated tasks (dispatch/list/show/cancel/pause/steer) and materials.
    Task(TaskCli),
    /// Fast workspace file/content search (in-memory index, Everything-style).
    Search(ide::SearchCli),
    /// Search/install/remove skills (bundled catalog, local path, or git URL).
    Skills(ide::SkillsCli),
    /// Search/install/enable/remove plugins (bundled catalog, local path, or git URL).
    Plugins(ide::PluginsCli),
    /// Codex-compatible plugin CLI (`add/list/remove`, `marketplace add/list/upgrade/remove`); same engine as `/plugin`.
    Plugin(plugin_cli::PluginCommand),
    /// Connect Claude Code / Codex / DeepSeek skill & plugin repositories
    /// (list, add, remove, refresh, catalog; `--scope skills|plugins` selects the
    /// scope; remote repositories are stored by URL only and browsed lazily).
    Sources(ide::SourcesCli),
    /// Debug a program with a DAP adapter (debugpy for Python; lldb-dap for Rust/C/C++).
    Debug(debug_cli::DebugCli),
    /// Multi-agent hub: list/adopt/monitor/steer Claude Code, Codex and Tea sessions.
    Agents(agents_cli::AgentsCli),
    /// Shared Agent Team board (tasks, members, messages) for Tea + external agents.
    Team(team_cli::TeamCli),
    /// Shared interop bus for Tea / Claude Code / Codex / ACP agents (peers, transcripts, tasks, messages, handoffs).
    Bus(bus_cli::BusCli),
    /// Workspace layout & naming convention (show the rules, audit the workspace, clean agent files).
    Layout(layout_cli::LayoutCli),
    /// Audit third-party skills/plugins/MCP servers (ledger status, list, trust, revoke, rescan, deterministic scan).
    Audit(audit_cli::AuditCli),
    /// Internal helper for the standalone audit plugin engine: one-shot model completion (JSON stdin/stdout)
    #[command(name = "__llm_complete", hide = true)]
    LlmComplete,
    /// Direct desktop control via the Computer Use backend (windows, screenshots, keyboard/mouse) for UI testing and automation.
    Cua(cua_cli::CuaCli),
    /// Print environment probe (config, keys, sandbox availability).
    Doctor,
}

#[derive(clap::Args)]
struct ItemCli {
    #[command(subcommand)]
    cmd: ItemCmd,
    /// Workspace directory (default: current directory)
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
}

#[derive(Subcommand)]
enum ItemCmd {
    /// List items
    List {
        #[arg(long)]
        json: bool,
    },
    /// Show one item
    Show {
        item_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Create an item
    Create {
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        goal: String,
        #[arg(long, default_value = "")]
        brief: String,
        /// Project path to associate (repeatable)
        #[arg(long = "project")]
        projects: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Update an item (only the given fields change)
    Update {
        item_id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long)]
        brief: Option<String>,
        /// Project path to associate (repeatable; pass to replace the list)
        #[arg(long = "project")]
        projects: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Delete an item and its tasks (refused while tasks are active)
    Delete {
        item_id: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args, Clone, Default)]
struct ExecCli {
    /// mock | deepseek | openai-compatible | anthropic (overrides config)
    #[arg(long)]
    provider: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    base_url: Option<String>,
    /// Policy mode: workspace-write (default) | full-access | read-only
    #[arg(long)]
    policy_mode: Option<String>,
    #[arg(long)]
    no_verify: bool,
    #[arg(long)]
    no_plan: bool,
    #[arg(long)]
    max_steps: Option<u32>,
    /// PTC mode: the model calls tools only through run_code programs
    #[arg(long)]
    ptc: bool,
    /// Layout convention mode: off | warn | enforce | fix (default: follow config → enforce)
    #[arg(long)]
    layout_mode: Option<String>,
}

impl From<ExecCli> for orchestrate::ExecOpts {
    fn from(e: ExecCli) -> Self {
        orchestrate::ExecOpts {
            provider: e.provider,
            model: e.model,
            base_url: e.base_url,
            policy_mode: e.policy_mode,
            ptc: e.ptc,
            layout_mode: e.layout_mode,
            no_verify: e.no_verify,
            no_plan: e.no_plan,
            max_steps: e.max_steps,
        }
    }
}

#[derive(clap::Args)]
struct TaskCli {
    #[command(subcommand)]
    cmd: TaskCmd,
    /// Workspace directory (default: current directory)
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
}

#[derive(Subcommand)]
enum TaskCmd {
    /// List tasks (optionally for one item)
    List {
        #[arg(long)]
        item: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Show one task including its report / materials
    Show {
        task_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Dispatch a task into an item. With --wait it runs now in this process;
    /// without --wait it stays queued for the next desktop/RPC session.
    Dispatch {
        prompt: String,
        /// Target item id
        #[arg(long)]
        item: Option<String>,
        /// Target item title (created on demand); default Inbox
        #[arg(long)]
        item_title: Option<String>,
        /// Task title (default: derived from the prompt)
        #[arg(long)]
        title: Option<String>,
        /// Run the task to completion in this process (streams text + line-mode approvals)
        #[arg(long)]
        wait: bool,
        /// Force git-worktree isolation (default: auto when the workspace is a git repo with a commit)
        #[arg(long, conflicts_with = "no_isolate")]
        isolate: bool,
        /// Disable git-worktree isolation even in a git repository
        #[arg(long)]
        no_isolate: bool,
        #[command(flatten)]
        exec: ExecCli,
        #[arg(long)]
        json: bool,
    },
    /// Cancel a queued/paused task (tasks running in another process must be cancelled from desktop/RPC)
    Cancel {
        task_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Pause a queued task (tasks running in another process must be paused from desktop/RPC)
    Pause {
        task_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Send follow-up text to a paused/done/failed task (--wait runs a new turn on the same session)
    Steer {
        task_id: String,
        text: String,
        #[arg(long)]
        wait: bool,
        #[command(flatten)]
        exec: ExecCli,
        #[arg(long)]
        json: bool,
    },
    /// Remove the git worktree created for an isolated task
    Cleanup {
        task_id: String,
        /// Remove even with uncommitted changes / cancel a running task first
        #[arg(long)]
        force: bool,
        /// Also delete the task branch (tea/<task_id>)
        #[arg(long)]
        delete_branch: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show the unified diff of a task's worktree (or the main workspace)
    Diff {
        task_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Apply an isolated task's worktree changes to the clean main workspace
    Apply {
        task_id: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct BalanceCli {
    /// mock | deepseek | openai-compatible | anthropic (overrides config)
    #[arg(long)]
    provider: Option<String>,
    /// Override the provider base URL
    #[arg(long)]
    base_url: Option<String>,
    /// Print a JSON object
    #[arg(long)]
    json: bool,
    #[arg(long)]
    cwd: Option<PathBuf>,
}

#[derive(clap::Args)]
struct ModelsCli {
    /// Wire format: openai (OpenAI-compatible /models) or anthropic (Messages /v1/models)
    #[arg(long, default_value = "openai")]
    kind: String,
    /// Provider base URL (e.g. https://api.openai.com/v1 or https://api.anthropic.com)
    #[arg(long)]
    base_url: String,
    /// Use `Authorization: Bearer` instead of `x-api-key` for Anthropic-style endpoints
    #[arg(long)]
    bearer: bool,
    /// Print a JSON object
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct AbCli {
    /// mock | weak-mock | deepseek | openai-compatible | anthropic (default deepseek);
    /// weak-mock = deterministic scripted weak-model simulation (not a real model)
    #[arg(long)]
    provider: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    base_url: Option<String>,
    /// Print the report as JSON
    #[arg(long)]
    json: bool,
    /// Write the report to a file (Markdown, or JSON with --json)
    #[arg(long)]
    out: Option<PathBuf>,
    /// Max model steps per task and arm (0 = unlimited)
    #[arg(long, default_value_t = 0)]
    max_steps: u32,
    /// Run every task N times per arm (for success-rate variance)
    #[arg(long, default_value_t = 1)]
    repeat: u32,
    /// Run the tea arm with the full guard stack (WorkspaceWrite policy +
    /// test-file protection + headless approver). Planner and verify gate
    /// follow the product defaults (on) unless --no-plan / --no-verify.
    /// `--provider weak-mock` runs deterministic scripted weak-model behaviours
    /// (not a real model) for offline mechanism regression.
    #[arg(long)]
    full_guard: bool,
    /// Disable the planner pre-pass on the tea arm (product default: on)
    #[arg(long)]
    no_plan: bool,
    /// Disable the verify-on-stop gate on the tea arm (product default: on)
    #[arg(long)]
    no_verify: bool,
    /// Use the legacy bare 2-sentence baseline prompt instead of tea's
    /// SYSTEM_PROMPT (default: prompt-matched baseline)
    #[arg(long)]
    plain_baseline_prompt: bool,
}

#[derive(clap::Args)]
struct McpCli {
    #[command(subcommand)]
    cmd: McpCmd,
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
}

/// Fields shared by `te mcp add` and `te mcp update`.
#[derive(clap::Args, Default)]
struct McpServerFlags {
    /// Complete server definition as JSON (or @path to a JSON file with one server object)
    #[arg(long = "json-config", value_name = "JSON|@FILE", allow_hyphen_values = true)]
    json_config: Option<String>,
    /// Stdio transport: executable to spawn
    #[arg(long, allow_hyphen_values = true)]
    command: Option<String>,
    /// Stdio argument (repeatable; replaces args on update)
    #[arg(long = "arg", allow_hyphen_values = true)]
    args: Vec<String>,
    /// Streamable HTTP transport endpoint URL
    #[arg(long, allow_hyphen_values = true)]
    url: Option<String>,
    /// Extra env variable KEY=VALUE for stdio (repeatable; replaces all env on update)
    #[arg(long = "env", allow_hyphen_values = true)]
    env: Vec<String>,
    /// Parent env variable name to forward (repeatable; replaces pass_env on update)
    #[arg(long = "pass-env", allow_hyphen_values = true)]
    pass_env: Vec<String>,
    /// Inherit the full parent environment (stdio)
    #[arg(long, conflicts_with = "no_inherit_env")]
    inherit_env: bool,
    /// Do not inherit the full parent environment (stdio)
    #[arg(long = "no-inherit-env", conflicts_with = "inherit_env")]
    no_inherit_env: bool,
    /// Working directory for the stdio server (config field `cwd`; `--cwd` is the global workspace flag)
    #[arg(long = "server-cwd", allow_hyphen_values = true)]
    cwd: Option<String>,
    /// Per-request timeout in milliseconds
    #[arg(long)]
    timeout_ms: Option<u64>,
    /// Tool name allowlist entry, may use `*` suffix globs (repeatable; replaces allow_tools on update)
    #[arg(long = "allow-tool", allow_hyphen_values = true)]
    allow_tools: Vec<String>,
}

#[derive(clap::Subcommand)]
enum McpCmd {
    /// Connect to configured enabled MCP servers and list their tools.
    List {
        /// Print a JSON array
        #[arg(long)]
        json: bool,
    },
    /// List configured MCP servers (user, trusted project, enabled plugins) without secrets.
    Servers {
        /// Print a JSON object
        #[arg(long)]
        json: bool,
    },
    /// Add a user MCP server to ~/.tea/mcp_config.toml.
    Add {
        /// Server name (optional when --json-config carries it)
        name: Option<String>,
        #[command(flatten)]
        flags: McpServerFlags,
        /// Save the server disabled (`enabled = false`)
        #[arg(long)]
        disabled: bool,
        /// Print a JSON result
        #[arg(long)]
        json: bool,
    },
    /// Update an existing user MCP server in ~/.tea/mcp_config.toml.
    Update {
        /// Server name
        name: String,
        #[command(flatten)]
        flags: McpServerFlags,
        /// Print a JSON result
        #[arg(long)]
        json: bool,
    },
    /// Remove a user MCP server from ~/.tea/mcp_config.toml.
    Remove {
        /// Server name
        name: String,
        /// Print a JSON result
        #[arg(long)]
        json: bool,
    },
    /// Enable a user MCP server (it is connected again on the next start/list).
    Enable {
        /// Server name
        name: String,
        /// Print a JSON result
        #[arg(long)]
        json: bool,
    },
    /// Disable a user MCP server (kept in the config, never connected while disabled).
    Disable {
        /// Server name
        name: String,
        /// Print a JSON result
        #[arg(long)]
        json: bool,
    },
    /// Connect to one configured MCP server and list its tools.
    Test {
        /// Server name
        name: String,
        /// Print a JSON object
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct ApprovalsCli {
    #[command(subcommand)]
    cmd: ApprovalsCmd,
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
}

#[derive(clap::Subcommand)]
enum ApprovalsCmd {
    /// List persisted grants for this workspace.
    List {
        /// Print a JSON array
        #[arg(long)]
        json: bool,
        /// Show grants for every workspace
        #[arg(long)]
        all: bool,
    },
    /// Revoke one persisted grant for this workspace by its list number.
    Revoke {
        /// 1-based number shown by `te approvals list`
        index: usize,
    },
    /// Revoke all persisted grants for this workspace.
    Clear,
}

#[derive(clap::Args)]
struct TaintCli {
    #[command(subcommand)]
    cmd: TaintCmd,
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
}

#[derive(clap::Subcommand)]
enum TaintCmd {
    /// Show whether a session is currently tainted (last taint/raised vs taint/cleared event).
    Status {
        /// Session id or path to events.jsonl (default: most recently updated session in this workspace)
        #[arg(long)]
        session: Option<String>,
        /// Print a JSON object
        #[arg(long)]
        json: bool,
    },
    /// Clear the session's taint (appends a `taint/cleared` event; takes effect on the next run/resume of that session).
    Clear {
        /// Session id or path to events.jsonl (default: most recently updated session in this workspace)
        #[arg(long)]
        session: Option<String>,
        /// Reason recorded in the taint/cleared event
        #[arg(long)]
        reason: Option<String>,
        /// Print a JSON object
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct TrustCli {
    #[command(subcommand)]
    cmd: TrustCmd,
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
}

#[derive(clap::Subcommand)]
enum TrustCmd {
    /// Show trust status and config paths for the current workspace.
    Status,
    /// Trust the current workspace (or a given path).
    Allow { path: Option<PathBuf> },
    /// Remove trust for the current workspace (or a given path).
    Revoke { path: Option<PathBuf> },
}

#[derive(clap::Args)]
struct SessionsCli {
    #[command(subcommand)]
    cmd: SessionsCmd,
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
}

#[derive(clap::Subcommand)]
enum SessionsCmd {
    /// List sessions for this workspace (under ~/.tea/projects/<project>/sessions; legacy workspace sessions are migrated/merged).
    List {
        /// Print a JSON array
        #[arg(long)]
        json: bool,
    },
    /// Show session metadata and event summary.
    Show {
        /// Session id or path to events.jsonl
        session: String,
        /// Print events as NDJSON
        #[arg(long)]
        json: bool,
    },
    /// Fork a session into a new branch up to and including --upto seq.
    Fork {
        session: String,
        #[arg(long)]
        upto: u64,
        /// Print the result as a JSON object
        #[arg(long)]
        json: bool,
    },
    /// Rewind: create a new branch keeping events up to and including --to seq.
    Rewind {
        session: String,
        #[arg(long)]
        to: u64,
        /// Print the result as a JSON object
        #[arg(long)]
        json: bool,
    },
    /// Export a session as one self-contained, offline HTML page.
    Export {
        /// Session id or path to events.jsonl
        session: String,
        /// Output HTML file (default: .tea/exports/<session>.html in the workspace)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Print the result as a JSON object
        #[arg(long)]
        json: bool,
    },
    /// Full-text search across all session event logs (user/assistant/tool text)
    Search {
        query: String,
        /// Restrict the search to one session id
        #[arg(long)]
        session: Option<String>,
        /// Comma-separated fields to search: title,user,assistant,thinking,tool_name,tool_args
        #[arg(long)]
        fields: Option<String>,
        /// Include within-session hits for each matching session
        #[arg(long)]
        within: bool,
        /// Stream results as NDJSON search frames (session_hits / within_session / done)
        #[arg(long)]
        stream: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Delete a session directory (and all its events) under ~/.tea/projects/<project>/sessions (or legacy <workspace>/.tea/sessions).
    Delete {
        /// Session id (a single directory name under the sessions root)
        session: String,
        /// Milliseconds to wait for a live writer to release the session
        #[arg(long, default_value_t = 5000)]
        timeout: u64,
        /// Skip orchestrator/team cascade cleanup
        #[arg(long)]
        no_cascade: bool,
        /// Print the result as a JSON object
        #[arg(long)]
        json: bool,
    },
    /// Retry pending session deletions left tombstoned by an interrupted or busy delete.
    Gc {
        /// Print the result as a JSON object
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct RpcCli {
    /// mock | deepseek | openai-compatible | anthropic (overrides config)
    #[arg(long)]
    provider: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    base_url: Option<String>,
    /// Permission policy mode: workspace-write (default) | full-access | read-only
    #[arg(long)]
    policy_mode: Option<String>,
    #[arg(long)]
    context_window: Option<u64>,
    /// Per-turn step budget (0 = unlimited, default)
    #[arg(long)]
    max_steps: Option<u32>,
    /// Per-tool-step timeout in seconds (default 300; 0 = no limit)
    #[arg(long)]
    step_timeout: Option<u32>,
    /// Reasoning effort: default | auto | off | none | minimal | low | medium | high | xhigh | max | ultra | ultrahigh (or a custom level)
    #[arg(long)]
    reasoning_effort: Option<String>,
    #[arg(long)]
    no_verify: bool,
    #[arg(long)]
    no_plan: bool,
    /// PTC mode: the model calls tools only through run_code programs
    #[arg(long)]
    ptc: bool,
    /// Layout convention mode: off | warn | enforce | fix (default: follow config → enforce)
    #[arg(long)]
    layout_mode: Option<String>,
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Resume an existing session (id or events.jsonl path); events append to it
    #[arg(long)]
    resume: Option<String>,
}

#[derive(clap::Args)]
struct TuiCli {
    /// mock | deepseek | openai-compatible | anthropic (overrides config)
    #[arg(long)]
    provider: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    base_url: Option<String>,
    /// Permission policy mode: workspace-write (default) | full-access | read-only
    #[arg(long)]
    policy_mode: Option<String>,
    #[arg(long)]
    context_window: Option<u64>,
    #[arg(long)]
    no_verify: bool,
    #[arg(long)]
    no_plan: bool,
    #[arg(long)]
    compact_llm: bool,
    /// PTC mode: the model calls tools only through run_code programs
    #[arg(long)]
    ptc: bool,
    /// Layout convention mode: off | warn | enforce | fix (default: follow config → enforce)
    #[arg(long)]
    layout_mode: Option<String>,
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Resume an existing session (id or events.jsonl path); new events append to it
    #[arg(long)]
    resume: Option<String>,
}

#[derive(clap::Args)]
struct RunCli {
    /// mock | deepseek | openai-compatible | anthropic (overrides config)
    #[arg(long)]
    provider: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    task: String,
    /// Print NDJSON events to stdout
    #[arg(long)]
    json: bool,
    /// Path for the event log (default: ~/.tea/projects/<project>/sessions/<id>/events.jsonl)
    #[arg(long)]
    events: Option<PathBuf>,
    /// Override provider base URL
    #[arg(long)]
    base_url: Option<String>,
    #[arg(long)]
    temperature: Option<f32>,
    #[arg(long)]
    max_output_tokens: Option<u32>,
    /// Per-turn step budget (0 = unlimited, default)
    #[arg(long, default_value_t = 0)]
    max_steps: u32,
    /// Per-tool-step timeout in seconds (default 300; 0 = no limit)
    #[arg(long)]
    step_timeout: Option<u32>,
    /// Model context window in tokens (enables evidence-preserving compaction)
    #[arg(long)]
    context_window: Option<u64>,
    /// Resume a previous session from its events.jsonl (appends new events to it)
    #[arg(long)]
    resume: Option<PathBuf>,
    /// Permission policy mode: workspace-write (default) | full-access | read-only
    #[arg(long)]
    policy_mode: Option<String>,
    /// Disable the verify-on-stop completion gate (explicitly marked in events)
    #[arg(long)]
    no_verify: bool,
    /// Disable the planner pre-pass (skips Done checklist generation)
    #[arg(long)]
    no_plan: bool,
    /// Use the summarizer role for an LLM narrative summary during compaction
    #[arg(long)]
    compact_llm: bool,
    /// Reasoning effort: default | auto | off | none | minimal | low | medium | high | xhigh | max | ultra | ultrahigh (or a custom level)
    #[arg(long)]
    reasoning_effort: Option<String>,
    /// PTC mode: the model calls tools only through run_code programs
    #[arg(long)]
    ptc: bool,
    /// Layout convention mode: off | warn | enforce | fix (default: follow config → enforce)
    #[arg(long)]
    layout_mode: Option<String>,
    #[arg(long)]
    cwd: Option<PathBuf>,
}

#[tokio::main]
async fn main() {
    // Hidden mode used by the Windows lowbox sandbox (`TEA_SANDBOX=lowbox`):
    // `te __sandbox-exec --workspace <dir> --cmdline-hex <hex>` launches
    // the decoded command line under a Low-integrity restricted token.
    if let Some(code) = tea_tools::sandbox::run_lowbox_helper_from_args(std::env::args_os().skip(1)) {
        std::process::exit(code);
    }
    let cli = Cli::parse();
    let code = match cli.cmd {
        Cmd::Run(a) => {
            run::run(run::RunArgs {
                provider: a.provider,
                model: a.model,
                task: a.task,
                json: a.json,
                events: a.events,
                base_url: a.base_url,
                temperature: a.temperature,
                max_output_tokens: a.max_output_tokens,
                max_steps: a.max_steps,
                step_timeout: a.step_timeout,
                context_window: a.context_window,
                resume: a.resume,
                policy_mode: a.policy_mode,
                no_verify: a.no_verify,
                no_plan: a.no_plan,
                compact_llm: a.compact_llm,
                reasoning_effort: a.reasoning_effort,
                ptc: a.ptc,
                layout_mode: a.layout_mode,
                cwd: a.cwd,
            })
            .await
        }
        Cmd::Rpc(a) => {
            run::rpc(run::RpcArgs {
                provider: a.provider,
                model: a.model,
                base_url: a.base_url,
                policy_mode: a.policy_mode,
                context_window: a.context_window,
                no_verify: a.no_verify,
                no_plan: a.no_plan,
                ptc: a.ptc,
                layout_mode: a.layout_mode,
                cwd: a.cwd,
                resume: a.resume,
                max_steps: a.max_steps,
                step_timeout: a.step_timeout,
                reasoning_effort: a.reasoning_effort,
            })
            .await
        }
        Cmd::Tui(a) => {
            run::tui(run::TuiArgs {
                provider: a.provider,
                model: a.model,
                base_url: a.base_url,
                policy_mode: a.policy_mode,
                context_window: a.context_window,
                no_verify: a.no_verify,
                no_plan: a.no_plan,
                compact_llm: a.compact_llm,
                ptc: a.ptc,
                layout_mode: a.layout_mode,
                cwd: a.cwd,
                resume: a.resume,
            })
            .await
        }
        Cmd::Sessions(a) => {
            if let SessionsCmd::Search { query, session, fields, within, stream, limit, json } = a.cmd {
                ide::sessions_search_ex(ide::SessionSearchArgs { cwd: a.cwd, query, session, fields, within, stream, limit, json })
            } else {
                let cmd = match a.cmd {
                    SessionsCmd::List { json } => run::SessionsAction::List { json },
                    SessionsCmd::Show { session, json } => run::SessionsAction::Show { session, json },
                    SessionsCmd::Fork { session, upto, json } => run::SessionsAction::Fork { session, upto, json },
                    SessionsCmd::Rewind { session, to, json } => run::SessionsAction::Rewind { session, to, json },
                    SessionsCmd::Export { session, out, json } => run::SessionsAction::Export { session, out, json },
                    SessionsCmd::Delete { session, timeout, no_cascade, json } => run::SessionsAction::Delete { session, timeout, no_cascade, json },
                    SessionsCmd::Gc { json } => run::SessionsAction::Gc { json },
                    SessionsCmd::Search { .. } => unreachable!(),
                };
                run::sessions(run::SessionsArgs { cmd, cwd: a.cwd })
            }
        }
        Cmd::Trust(a) => {
            let cmd = match a.cmd {
                TrustCmd::Status => run::TrustAction::Status,
                TrustCmd::Allow { path } => run::TrustAction::Allow { path },
                TrustCmd::Revoke { path } => run::TrustAction::Revoke { path },
            };
            run::trust(run::TrustArgs { cmd, cwd: a.cwd })
        }
        Cmd::Balance(a) => run::balance(run::BalanceArgs { provider: a.provider, base_url: a.base_url, json: a.json, cwd: a.cwd }).await,
        Cmd::Models(a) => run::models(a.kind, a.base_url, a.bearer).await,
        Cmd::Provider(a) => provider_cli::run(a),
        Cmd::Approvals(a) => {
            let cmd = match a.cmd {
                ApprovalsCmd::List { json, all } => run::ApprovalsAction::List { json, all },
                ApprovalsCmd::Revoke { index } => run::ApprovalsAction::Revoke { index },
                ApprovalsCmd::Clear => run::ApprovalsAction::Clear,
            };
            run::approvals(run::ApprovalsArgs { cmd, cwd: a.cwd })
        }
        Cmd::Taint(a) => {
            let cmd = match a.cmd {
                TaintCmd::Status { session, json } => run::TaintAction::Status { session, json },
                TaintCmd::Clear { session, reason, json } => run::TaintAction::Clear { session, reason, json },
            };
            run::taint(run::TaintArgs { cmd, cwd: a.cwd })
        }
        Cmd::Mcp(a) => {
            let fields = |f: McpServerFlags| run::McpServerFields {
                json_config: f.json_config,
                command: f.command,
                args: f.args,
                url: f.url,
                env: f.env,
                pass_env: f.pass_env,
                inherit_env: f.inherit_env,
                no_inherit_env: f.no_inherit_env,
                cwd: f.cwd,
                timeout_ms: f.timeout_ms,
                allow_tools: f.allow_tools,
            };
            let cmd = match a.cmd {
                McpCmd::List { json } => run::McpAction::List { json },
                McpCmd::Servers { json } => run::McpAction::Servers { json },
                McpCmd::Add { name, flags, disabled, json } => run::McpAction::Add { name, fields: fields(flags), disabled, json },
                McpCmd::Update { name, flags, json } => run::McpAction::Update { name, fields: fields(flags), json },
                McpCmd::Remove { name, json } => run::McpAction::Remove { name, json },
                McpCmd::Enable { name, json } => run::McpAction::Enable { name, json },
                McpCmd::Disable { name, json } => run::McpAction::Disable { name, json },
                McpCmd::Test { name, json } => run::McpAction::Test { name, json },
            };
            run::mcp(run::McpArgs { cmd, cwd: a.cwd }).await
        }
        Cmd::Ab(a) => {
            ab::ab(ab::AbArgs {
                provider: a.provider,
                model: a.model,
                base_url: a.base_url,
                json: a.json,
                out: a.out,
                max_steps: a.max_steps,
                repeat: a.repeat,
                full_guard: a.full_guard,
                no_plan: a.no_plan,
                no_verify: a.no_verify,
                plain_baseline_prompt: a.plain_baseline_prompt,
            })
            .await
        }
        Cmd::Item(a) => {
            let action = match a.cmd {
                ItemCmd::List { json } => orchestrate::ItemAction::List { json },
                ItemCmd::Show { item_id, json } => orchestrate::ItemAction::Show { item_id, json },
                ItemCmd::Create { title, goal, brief, projects, json } => orchestrate::ItemAction::Create { title, goal, brief, projects, json },
                ItemCmd::Update { item_id, title, goal, brief, projects, json } => {
                    orchestrate::ItemAction::Update { item_id, title, goal, brief, projects, json }
                }
                ItemCmd::Delete { item_id, json } => orchestrate::ItemAction::Delete { item_id, json },
            };
            orchestrate::item(orchestrate::ItemArgs { action, cwd: a.cwd }).await
        }
        Cmd::Task(a) => {
            let action = match a.cmd {
                TaskCmd::List { item, json } => orchestrate::TaskAction::List { item, json },
                TaskCmd::Show { task_id, json } => orchestrate::TaskAction::Show { task_id, json },
                TaskCmd::Dispatch { prompt, item, item_title, title, wait, isolate, no_isolate, exec, json } => {
                    let isolate = if isolate {
                        Some(true)
                    } else if no_isolate {
                        Some(false)
                    } else {
                        None
                    };
                    orchestrate::TaskAction::Dispatch { prompt, item, item_title, title, wait, isolate, exec: exec.into(), json }
                }
                TaskCmd::Cancel { task_id, json } => orchestrate::TaskAction::Cancel { task_id, json },
                TaskCmd::Pause { task_id, json } => orchestrate::TaskAction::Pause { task_id, json },
                TaskCmd::Steer { task_id, text, wait, exec, json } => orchestrate::TaskAction::Steer { task_id, text, wait, exec: exec.into(), json },
                TaskCmd::Cleanup { task_id, force, delete_branch, json } => orchestrate::TaskAction::Cleanup { task_id, force, delete_branch, json },
                TaskCmd::Diff { task_id, json } => orchestrate::TaskAction::Diff { task_id, json },
                TaskCmd::Apply { task_id, json } => orchestrate::TaskAction::Apply { task_id, json },
            };
            orchestrate::task(orchestrate::TaskArgs { action, cwd: a.cwd }).await
        }
        Cmd::Search(a) => ide::search(a),
        Cmd::Skills(a) => ide::skills_cmd(a),
        Cmd::Plugins(a) => ide::plugins_cmd(a),
        Cmd::Plugin(a) => plugin_cli::run_cli(a),
        Cmd::Ext(a) => ext_cli::run(a),
        Cmd::Sources(a) => ide::sources_cmd(a),
        Cmd::Debug(a) => debug_cli::run(a).await,
        Cmd::Agents(a) => agents_cli::run(a),
        Cmd::Team(a) => team_cli::run(a),
        Cmd::Bus(a) => bus_cli::run(a),
        Cmd::Layout(a) => layout_cli::run(a),
        Cmd::Cua(a) => cua_cli::run(a),
        Cmd::Audit(a) => audit_cli::run(a),
        Cmd::LlmComplete => crate::audit_gate::run_llm_complete(),
        Cmd::Doctor => run::doctor(),
    };
    match code {
        Ok(c) => std::process::exit(c),
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn step_timeout_flag_parses_for_run_and_rpc() {
        let cli = Cli::try_parse_from(["te", "run", "--task", "hi", "--step-timeout", "120"]).expect("parse te run");
        match cli.cmd {
            Cmd::Run(a) => assert_eq!(a.step_timeout, Some(120)),
            _ => panic!("expected run command"),
        }
        let cli = Cli::try_parse_from(["te", "rpc", "--step-timeout", "30"]).expect("parse te rpc");
        match cli.cmd {
            Cmd::Rpc(a) => assert_eq!(a.step_timeout, Some(30)),
            _ => panic!("expected rpc command"),
        }
        let cli = Cli::try_parse_from(["te", "run", "--task", "hi"]).expect("parse te run without flag");
        match cli.cmd {
            Cmd::Run(a) => assert_eq!(a.step_timeout, None),
            _ => panic!("expected run command"),
        }
    }

    #[test]
    fn max_steps_defaults_to_unlimited_for_run_and_ab() {
        let cli = Cli::try_parse_from(["te", "run", "--task", "hi"]).expect("parse te run");
        match cli.cmd {
            Cmd::Run(a) => assert_eq!(a.max_steps, 0, "run default max_steps is 0 = unlimited"),
            _ => panic!("expected run command"),
        }
        let cli = Cli::try_parse_from(["te", "ab"]).expect("parse te ab");
        match cli.cmd {
            Cmd::Ab(a) => assert_eq!(a.max_steps, 0, "ab default max_steps is 0 = unlimited"),
            _ => panic!("expected ab command"),
        }
        let cli = Cli::try_parse_from(["te", "run", "--task", "hi", "--max-steps", "7"]).expect("parse te run with max-steps");
        match cli.cmd {
            Cmd::Run(a) => assert_eq!(a.max_steps, 7),
            _ => panic!("expected run command"),
        }
    }

    #[test]
    fn ptc_flag_parses_for_run_rpc_tui_and_task_exec() {
        let cli = Cli::try_parse_from(["te", "run", "--task", "hi", "--ptc"]).expect("parse run --ptc");
        match cli.cmd {
            Cmd::Run(a) => assert!(a.ptc, "--ptc sets RunCli.ptc"),
            _ => panic!("expected run command"),
        }
        let cli = Cli::try_parse_from(["te", "run", "--task", "hi"]).expect("parse run without --ptc");
        match cli.cmd {
            Cmd::Run(a) => assert!(!a.ptc, "--ptc defaults to off"),
            _ => panic!("expected run command"),
        }
        let cli = Cli::try_parse_from(["te", "rpc", "--ptc"]).expect("parse rpc --ptc");
        match cli.cmd {
            Cmd::Rpc(a) => assert!(a.ptc),
            _ => panic!("expected rpc command"),
        }
        let cli = Cli::try_parse_from(["te", "tui", "--ptc"]).expect("parse tui --ptc");
        match cli.cmd {
            Cmd::Tui(a) => assert!(a.ptc),
            _ => panic!("expected tui command"),
        }
        let cli = Cli::try_parse_from(["te", "task", "dispatch", "x", "--ptc"]).expect("parse task dispatch --ptc");
        match cli.cmd {
            Cmd::Task(a) => match a.cmd {
                TaskCmd::Dispatch { exec, .. } => assert!(exec.ptc, "--ptc forwards to ExecCli"),
                _ => panic!("expected task dispatch"),
            },
            _ => panic!("expected task command"),
        }
        use clap::CommandFactory;
        let help = Cli::command().find_subcommand_mut("run").expect("run subcommand").render_help().to_string();
        assert!(help.contains("--ptc"), "te run --help lists --ptc: {help}");
    }

    #[test]
    fn layout_subcommands_and_flag_parse() {
        let cli = Cli::try_parse_from(["te", "layout", "check", "--json", "--cwd", "/tmp/ws"]).expect("parse layout check");
        match cli.cmd {
            Cmd::Layout(a) => {
                assert_eq!(a.cwd.as_deref(), Some(std::path::Path::new("/tmp/ws")));
                assert!(matches!(a.cmd, layout_cli::LayoutCmd::Check { json: true }));
            }
            _ => panic!("expected layout command"),
        }
        let cli = Cli::try_parse_from(["te", "layout", "clean", "--scratch", "--yes"]).expect("parse layout clean");
        match cli.cmd {
            Cmd::Layout(a) => assert!(matches!(a.cmd, layout_cli::LayoutCmd::Clean { scratch: true, agent_files: false, yes: true, .. })),
            _ => panic!("expected layout command"),
        }
        let cli = Cli::try_parse_from(["te", "run", "--task", "x", "--layout-mode", "fix"]).expect("parse run --layout-mode");
        match cli.cmd {
            Cmd::Run(a) => assert_eq!(a.layout_mode.as_deref(), Some("fix")),
            _ => panic!("expected run command"),
        }
        let cli = Cli::try_parse_from(["te", "task", "dispatch", "x", "--layout-mode", "warn"]).expect("parse task dispatch --layout-mode");
        match cli.cmd {
            Cmd::Task(a) => match a.cmd {
                TaskCmd::Dispatch { exec, .. } => assert_eq!(exec.layout_mode.as_deref(), Some("warn")),
                _ => panic!("expected task dispatch"),
            },
            _ => panic!("expected task command"),
        }
    }

    #[test]
    fn sessions_delete_parses_session_json_and_global_cwd() {
        let cli = Cli::try_parse_from(["te", "sessions", "delete", "ses_abc", "--json"]).expect("parse sessions delete");
        match cli.cmd {
            Cmd::Sessions(a) => match a.cmd {
                SessionsCmd::Delete { session, timeout, no_cascade, json } => {
                    assert_eq!(session, "ses_abc");
                    assert_eq!(timeout, 5000, "default delete timeout is 5000 ms");
                    assert!(!no_cascade, "cascade is on by default");
                    assert!(json);
                }
                _ => panic!("expected sessions delete"),
            },
            _ => panic!("expected sessions command"),
        }
        let cli = Cli::try_parse_from(["te", "sessions", "delete", "ses_abc", "--json", "--cwd", "/tmp/ws"]).expect("parse sessions delete with --cwd");
        match cli.cmd {
            Cmd::Sessions(a) => {
                assert_eq!(a.cwd.as_deref(), Some(std::path::Path::new("/tmp/ws")));
                assert!(matches!(a.cmd, SessionsCmd::Delete { json: true, .. }));
            }
            _ => panic!("expected sessions command"),
        }
        let cli = Cli::try_parse_from(["te", "sessions", "delete", "ses_abc", "--timeout", "250", "--no-cascade"]).expect("parse delete timeout/no-cascade");
        match cli.cmd {
            Cmd::Sessions(a) => match a.cmd {
                SessionsCmd::Delete { session, timeout, no_cascade, json } => {
                    assert_eq!(session, "ses_abc");
                    assert_eq!(timeout, 250);
                    assert!(no_cascade);
                    assert!(!json);
                }
                _ => panic!("expected sessions delete"),
            },
            _ => panic!("expected sessions command"),
        }
        // `te sessions --help` lists the delete subcommand.
        use clap::CommandFactory;
        let help = Cli::command().find_subcommand_mut("sessions").expect("sessions subcommand").render_help().to_string();
        assert!(help.contains("delete"), "{help}");
    }

    #[test]
    fn sessions_search_and_gc_parse_new_flags() {
        let cli = Cli::try_parse_from([
            "te",
            "sessions",
            "search",
            "cache prefix",
            "--session",
            "ses_abc",
            "--fields",
            "user,assistant",
            "--within",
            "--stream",
            "--limit",
            "7",
            "--json",
        ])
        .expect("parse sessions search");
        match cli.cmd {
            Cmd::Sessions(a) => match a.cmd {
                SessionsCmd::Search { query, session, fields, within, stream, limit, json } => {
                    assert_eq!(query, "cache prefix");
                    assert_eq!(session.as_deref(), Some("ses_abc"));
                    assert_eq!(fields.as_deref(), Some("user,assistant"));
                    assert!(within);
                    assert!(stream);
                    assert_eq!(limit, 7);
                    assert!(json);
                }
                _ => panic!("expected sessions search"),
            },
            _ => panic!("expected sessions command"),
        }
        // Defaults: limit 50, no filters, no within/stream.
        let cli = Cli::try_parse_from(["te", "sessions", "search", "alpha"]).expect("parse sessions search defaults");
        match cli.cmd {
            Cmd::Sessions(a) => match a.cmd {
                SessionsCmd::Search { query, session, fields, within, stream, limit, json } => {
                    assert_eq!(query, "alpha");
                    assert!(session.is_none());
                    assert!(fields.is_none());
                    assert!(!within);
                    assert!(!stream);
                    assert_eq!(limit, 50);
                    assert!(!json);
                }
                _ => panic!("expected sessions search"),
            },
            _ => panic!("expected sessions command"),
        }
        let cli = Cli::try_parse_from(["te", "sessions", "gc", "--json"]).expect("parse sessions gc");
        match cli.cmd {
            Cmd::Sessions(a) => assert!(matches!(a.cmd, SessionsCmd::Gc { json: true })),
            _ => panic!("expected sessions command"),
        }
    }
}
