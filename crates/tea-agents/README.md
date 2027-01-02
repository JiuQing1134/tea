# tea-agents — multi-agent hub

Pure-Rust (std + serde) discovery, takeover and steering layer for Tea's multi-agent
fleet. It is used by the native desktop app (`crates/tea-native`, `Agents` view and
Settings → Agents / Provider library) and by the CLI (`te agents …`). No egui or tokio
dependency, so it also works in headless tests.

## What it controls

| Runtime | Discovery | New session | Follow-up / steer | Interrupt / stop | Approvals | Notes |
|---|---|---|---|---|---|---|
| **Claude Code** | `claude agents --json --all` + `~/.claude/projects/**/*.jsonl` | `claude --bg [flags] -- <prompt>` | `claude stop <short>` then `claude --bg --resume <session-id> -- <prompt>` (no flags) | `claude stop <short>` | via Claude permission mode | Live interactive sessions are **copied** by Claude itself (`--bg --resume`); the original is never written by Tea. Sending while busy queues by default; **Steer now** interrupts and sends. |
| **Codex** | `~/.codex/sessions/**/rollout-*.jsonl` (+ Tea isolated home) | `codex app-server` → `thread/start` → `turn/start` | `turn/steer` on an active turn, else `turn/start` | `turn/interrupt` | `item/commandExecution/requestApproval`, `item/fileChange/requestApproval` shown as Approve/Deny cards | External sessions are **forked** (`thread/fork`, passing the rollout `path`) before the first message, so another process's rollout is never written concurrently. |
| **ACP agents** (23 catalog entries) | catalog + `spawn` | one `AcpClient` process per session (`initialize` → `session/new` → `session/prompt`) | queued prompts on the session worker | not yet exposed | `session/request_permission` shown as Approve/Deny cards | Any ACP-speaking CLI in the catalog: Gemini CLI, OpenCode, Goose, Cline, Cursor, Copilot, Kimi, Droid, Qwen Code, CodeBuddy, Grok, Cline, Devin, etc. Sessions live while Tea is running. |
| **Tea** | `~/.tea/projects/*/sessions/*/events.jsonl` | Tea Chats | read-only mirror | — | — | Timeline + fleet visibility only; manage Tea chats in the Chats view. |

## Same-file concurrency: worktrees, file locks, merge coordinator (Orca-inspired)

Orca isolates parallel agents in git worktrees and lands changes through a PR/merge-queue
gate that runs CI before merging (see its `src/main/git/worktrees/**`,
`src/main/github/client/merge/pr-auto-merge.ts`, and `verified-merged-branch-guard.ts`).
Tea implements the local equivalent in three layers:

1. **Per-agent git worktrees (default when spawning in a git repo with a commit)**
   - `Hub::spawn` creates `<repo>/.tea/worktrees/agents/<id>` on branch `tea/agent-<id>`
     from current HEAD and launches Claude Code / Codex / ACP with that directory as cwd.
     The main workspace is never written by the agent. Non-git workspaces, `isolate: Some(false)`,
     CLI `--no-isolate`, or `TEA_AGENT_ISOLATE=0` fall back to the shared workspace.
   - `.tea/` is added once to the repo's local `.git/info/exclude` so Tea metadata does not
     pollute `git status`. For Claude Code, Tea records trust for the main checkout root in
     `~/.claude.json` (`projects.<path>.hasTrustDialogAccepted=true`, under Claude's
     `${config}.lock` convention) so a fresh worktree does not stall on the trust prompt
     (`TEA_CLAUDE_AUTO_TRUST=0` disables; Orca does the same via `grantClaudeFolderTrust`).
   - `te agents diff <key>` shows the worktree patch; `te agents apply <key>` applies it to
     a clean main workspace (unstaged, `git apply --check` first); `te agents merge <key>`
     runs the CI-verified merge below; `te agents cleanup <key> [--force]` removes the
     worktree. Branch deletion uses safe `git branch -d` so unmerged work is preserved
     (force-delete is reserved for rolling back a failed spawn), mirroring Orca.
2. **Workspace-level cross-process file locks (`tea-tools::lock`)**
   - `write`, `edit`, `apply_patch`, `office_create/edit`, `revert` acquire an exclusive
     lock before reading the current content/fingerprint and hold it through the write +
     FileLedger update. Lock files: `<workspace>/.tea/locks/<sha256(path)[..24]>.lock`,
     combining a process-global in-process claim with an `fs2` OS file lock (auto-released
     on crash; `TEA_FILE_LOCK_TIMEOUT_MS`, default 3000). Multi-file patches lock targets in
     sorted order (no deadlock). A timeout reports the holder (metadata mirror
     `.lock.meta` on Windows, where mandatory byte-range locks block reading the lock file).
   - This closes the check-then-write TOCTOU for Tea's own tools across Tea RPC sidecars,
     subagents and processes. Shell commands and external CLIs' own writes are **not**
     intercepted by locks; use worktree isolation for those.
3. **Merge coordinator + CI-verified merge**
   - `Hub::refresh` compares per-agent changed paths (worktree delta vs
     `merge-base(branch HEAD, main HEAD)` plus git status, so commits synced from main are
     not attributed to the agent; write-like tool calls in recent transcripts for live
     shared-workspace sessions):
     - isolated worktrees touching the same repo-relative path → `merge_risk`: both agents
       keep working (files are separate); `te agents merge` later combines them with a real
       three-way git merge, so different edits to the same file (e.g. two features touching
       different regions) merge automatically and only true overlapping conflicts stop;
     - two live agents sharing one working directory and path → `shared_write` **warns by
       default** and does **not** pause or interrupt anyone: both may be implementing
       different features that both need to land. Their edits apply in order; review/merge
       afterwards, or use isolated worktrees (automatic for new agents in git repos) for
       automatic three-way merging. Set `TEA_AGENT_CONFLICT_POLICY=pause` to opt into the
       strict mode: the later writer is paused (interrupted via Claude `stop` /
       Codex `turn/interrupt` when busy; ACP cannot interrupt yet and is paused for future
       prompts), `te agents send` / auto-guidance / queued prompts are refused until
       `te agents resume <key>`, and the pause clears automatically if the overlap
       disappears. In warn mode the conflict entry stays visible in `te agents list`.
   - **GitHub-like branch workflow — finish one, merge one**: every isolated agent works
     on its own branch `tea/agent-<id>` (checked out in its worktree); the main workspace
     is untouched until the agent finishes and you merge it. `Hub::agent_merge(key, checks,
     commit, timeout)` / `te agents merge <key> [--check CMD]… [--no-commit]`:
     requires a clean main workspace (tracked files); commits any uncommitted worktree
     changes on the agent branch; creates a temporary detached integration worktree at
     current HEAD and performs a **three-way merge** (`git merge --no-ff --no-commit` +
     commit) of the agent branch there. This is the local equivalent of Orca's hosted
     PR merge: when main already contains earlier agents' merges, edits to different
     regions of the same file combine automatically; only real overlapping conflicts fail,
     report the conflicting files, and leave the main workspace untouched. Checks run in
     the clean merged integration tree (CLI auto-detects the project build/test plan with
     `tea-runner`, unless `--no-detect`; when no plan is detected and no `--check` is
     passed, the CLI refuses to merge unless `--no-detect` is given explicitly, because a
     merge with no checks only detects textual git conflicts). Only if every check passes **and** main is still
     clean, the merge lands on the main workspace as a **real merge commit by default**
     (the agent branch becomes an ancestor, so cleanup can safely `git branch -d` it);
     `--no-commit` instead leaves the verified merge result as unstaged changes
     (`--commit` is still accepted as a deprecated no-op). A failed check/conflict removes
     the integration worktree and leaves main untouched. If main HEAD moved since the
     worktree was created, the three-way merge still applies and `base_moved` reports it.
   - **Conflict resolution on the branch (`te agents sync <key> [--abort]`)**: the local
     equivalent of GitHub's "Update branch". Merges the current main HEAD into the agent's
     branch inside its worktree (first committing the agent's own work on the branch):
     - clean → creates a sync merge commit on the branch and reports `clean: true`; the
       agent's own delta (diff/apply/conflict detection) is computed against
       `merge-base(branch, main)` so changes pulled from main are not attributed to it;
     - conflict → leaves normal git conflict markers + `MERGE_HEAD` in the worktree and
       reports the conflicting files (`clean: false`); resolve them (the agent or user only
       touches the conflicted hunks), stage with `git add`, then `te agents merge` commits
       the resolved merge and lands it on main. `te agents sync <key> --abort` cancels an
       in-progress sync merge. This keeps token use low: no agent has to re-read or
       regenerate whole files from main; git does the three-way merge locally for free.
   - **All agents at once (`te agents merge --all`, `Hub::merge_plan` + `Hub::merge_all`)**:
     merges every agent of the repository that is done, in the order they were started,
     each checked on top of those before it. The plan names the files that more than one
     agent changed. A failed check or a conflict only stops its own agent. Conflicts are
     handed back last, when everything else has landed: main is synced into the worktree
     and the agent is asked to resolve it (`--no-hand-back` only reports them). Codex and
     ACP turns are waited for, because they end together with the command.
   - `HubSnapshot.conflicts` / `AgentSummary.paused` + `conflict_note` expose this state
     to the native UI (paused banner with Resume; sidebar `Paused` marker).

## Auto-guidance (directives)

`te agents guide <key> --goal "…"` or the **Guide to completion** panel in the Agents
detail view attaches a goal to a controllable agent. On each idle transition Tea checks
the latest assistant message for `[TEA_DONE]`; otherwise it sends a supervisor nudge
(initial kickoff + up to `max_nudges`, default 8, cooldown 2.5 s). Directives are
persisted in `~/.tea/agents-state.json` and resumed on the next launch. Managed state
(Claude background short ids, Codex owned thread ids) is persisted there too.

## Agent & provider catalogs with brand icons

- `catalog.rs` — **51 agents** (Claude Code, Codex, Gemini CLI, OpenCode, Cursor,
  Copilot, Cline, Goose, Aider, Amp, Kilo, Kiro, Crush, Continue, Droid, Kimi, Qwen Code,
  Rovo, Hermes, OpenClaw, Grok, Jcode, Devin, Auggie, CodeBuddy, Trae, Qoder,
  Antigravity, DeepSeek Harness, Command Code, Mistral Vibe, Pi, OMP, ZCode, Muse,
  Reasonix, MiniMax Code, MiMo Code, Codebuff, Autohand, OpenClaude, Freebuff, …), of
  which **23 are ACP-ready** with their launch argv. 49 embedded 96×96 PNG icons.
- `provider_catalog.rs` — **59 model providers / coding plans / relays / local servers**
  (PackyCode, DeepSeek, Kimi For Coding, xAI (Grok), Anthropic, OpenAI, Gemini,
  OpenRouter, SiliconFlow, Zhipu GLM, MiniMax, Qwen, Bailian, Volcengine, Tencent,
  Baidu, Huawei, Mistral, Groq, Together, Fireworks, Cerebras, Chutes, DeepInfra,
  Nebius, Novita, Perplexity, Command Code, iFlow, ModelScope, NVIDIA NIM, Ollama,
  LM Studio, vLLM, Azure, Bedrock, Vertex, …) with 56 embedded 64×64 PNG icons.
- Icons were converted from the MIT-licensed Magpie and cc-switch icon sets (see
  `assets/AGENT-ICON-SOURCES.md` and `assets/PROVIDER-ICON-SOURCES.md`; trademarks belong
  to their owners). The native app decodes them with the `image` crate and paints them
  in a rounded tile in **Settings → Agents** and **Settings → Models & API → Provider
  library** (click a provider to open the editor pre-filled).

## Environment overrides

| Variable | Effect |
|---|---|
| `TEA_CLAUDE_BIN` / `TEA_CODEX_BIN` | Explicit CLI binary path instead of PATH lookup. |
| `TEA_BRIDGE_BIN` | Explicit `tea-mcp-bridge` binary path (default: resolved next to the running executable, then on `PATH`). |
| `TEA_CLAUDE_HOME` / `TEA_CODEX_HOME` | Alternate transcript / config roots (tests, custom installs). |
| `TEA_ACP_BIN_<AGENT_ID>` | Executable override for one ACP catalog agent, e.g. `TEA_ACP_BIN_GEMINI=/path/to/gemini`. |
| `TEA_AGENTS_DISABLE=1` | Do not start the desktop hub worker (UI falls back to read-only/test mode). |
| `TEA_AGENT_ISOLATE=0` | Disable automatic git worktree isolation for hub spawns (use the shared workspace). |
| `TEA_CLAUDE_AUTO_TRUST=0` | Do not record Claude Code workspace trust for a worktree's main checkout root. |
| `TEA_FILE_LOCK_TIMEOUT_MS` | Per-file lock wait timeout for Tea's file tools (default 3000, clamp 0–60000). |
| `TEA_AGENT_CONFLICT_POLICY` | `warn` (default; never pause, both agents keep working) or `pause` (strict: pause/interrupt the later writer on shared-workspace same-file overlap; acknowledge with `te agents resume <key>`). |

### Codex isolated-home fallback

A real `~/.codex` home with stale ChatGPT credentials can make `codex app-server`
block on its cloud-config bundle (`timed out waiting for cloud config bundle`) and
reject `thread/start`. When Tea detects that error it retries with
`CODEX_HOME=~/.tea/codex-home`, which contains only a private copy of `config.toml`
(**no `auth.json`**). Rollouts from that home are scanned together with `~/.codex`,
and the fallback stays selected on later launches. Codex CLI outside Tea still uses the
normal home, so sessions started through Tea's fallback are visible in Tea (not in
`codex resume`).

## Session-scoped harness capability injection

Tea-managed Claude Code / Codex / ACP sessions can use the Tea harness capabilities
(MCP servers, skills, rules/memory, enabled plugins, commands, hooks) for the lifetime of
that session only — nothing is written to `~/.claude`, `~/.codex`, or workspace
`.claude/` / `.agents/` / `.dsh/` directories, and external agents launched outside Tea
are untouched.

- **`tea-mcp-bridge`** (binary in this crate, `src/bridge.rs`): ephemeral stdio MCP
  server exposing read-only tools `tea_harness_info`, `tea_skills_list`,
  `tea_skills_search`, `tea_skill_load`, `tea_rules_list`, `tea_rules_load`,
  `tea_plugins_list`, `tea_commands_list`, `tea_command_load`. It is registered as the
  `tea_harness` MCP server in the injected session config and exits when its stdin
  reaches EOF (session ended). Args: `--cwd <ws> --config-dir <tea_home> --session <key>
  [--home <dir>]`.
- **`CapabilityBundle`** (`src/capability.rs`): per-session temp dir
  `<tea_home>/agent-sessions/<sanitized-key>-<pid>-<n>/` holding only session-scoped
  files (`meta.json`, `capabilities.json`, Claude `claude-mcp.json` /
  `claude-settings.json` / `claude-plugin/`). Bundles are owned by the hub, removed on
  stop/exit/failure/hub drop, and leftovers from crashed runs are swept at `Hub::new`.
- **MCP servers**: effective Tea MCP servers (`tea_config::load_effective_in(..).mcp_servers()`
  — user + trusted project `mcp_config.toml` / legacy config) + validated enabled-plugin
  MCP entries + the `tea_harness` bridge.
- **Claude Code**: `--mcp-config=<temp>/claude-mcp.json`, `--settings=<temp>/claude-settings.json`
  (effective Tea/plugin hooks translated to `PreToolUse` / `PostToolUse` / `Stop`), and
  `--plugin-dir=<temp>/claude-plugin` (ephemeral copy of Tea-owned skills + plugin
  commands, no external `~/.claude` skills). A running interactive session is copied by
  Claude; the copy is Tea-managed, the original is untouched. Bundles stay alive across
  wakes so Claude reuses its saved flags; an explicit `stop` releases the bundle.
- **Codex**: per-thread `config` overrides on `thread/start`, `thread/fork` and cold
  `thread/resume` (`mcp_servers.<name>.command|args|env|cwd|url|tool_timeout_sec|enabled_tools`)
  — no `~/.codex` writes. External threads are forked with the overrides (original
  untouched); running loaded threads ignore `config` (Codex semantics). Hooks are not
  injected natively into Codex (its hook trust gate); skills/commands stay available via
  the bridge.
- **ACP**: `session/new` / `session/load` `mcpServers` array (stdio
  `{name, command, args, env: [{name,value}]}`, HTTP `{type:"http", name, url, headers}`).
  The ACP agent owns those MCP children for the session.
- **Tea sessions**: no injection (Tea already uses the harness directly).

## CLI

```text
te agents list [--json]
te agents show <key> [--json] [--limit N]
te agents send <key> <text> [--now] [--wait] [--auto-approve] [--json]
te agents spawn --provider claude|codex|acp [--agent gemini] --prompt "…" [--cwd DIR]
                 [--model M] [--permission MODE] [--auto-approve] [--isolate|--no-isolate] [--json]
te agents interrupt <key> | te agents stop <key>
te agents diff <key> [--json]
te agents apply <key> [--json]
te agents merge <key> [--check CMD]… [--no-detect] [--no-commit] [--timeout-secs N] [--json]
te agents merge --all [--no-hand-back] [--check CMD]… [--no-detect] [--timeout-secs N] [--json]
te agents sync <key> [--abort] [--json]
te agents cleanup <key> [--force] [--json]
te agents resume <key> [--json]
te agents guide <key> --goal "…" [--max-nudges N] [--stay] [--auto-approve]
te agents unguide <key>
te agents approve <key> --request <id> --decision accept|decline|cancel
```

Keys are `claude:<session-id>`, `codex:<thread-id>`, `acp:<agent-id>:<session-id>` and
`tea:<session-id>`. CLI processes are one-shot: Claude background sessions persist via
Claude's daemon; Codex/ACP turns are driven to completion by the CLI before it exits.

## Tests

`cargo test --offline -p tea-agents` runs:

- unit tests for transcript/rollout/timeline parsers, catalogs and path helpers;
- unit tests for the `tea-mcp-bridge` request handler (skills/search/load, hidden
  filtering, rules/memory, plugins/commands) and `CapabilityBundle` payloads/cleanup;
- ACP client integration tests against `tea-fake-acp` (including `mcpServers` injection);
- bridge binary integration tests (`tests/bridge.rs`: stdio MCP, EOF exit);
- hub end-to-end tests against `tea-fake-claude` / `tea-fake-app-server` / `tea-fake-acp`
  (Claude copy-on-takeover, queueing, auto-guidance marker; Codex spawn/steer/approval and
  external fork; ACP permission + follow-up turn; session-scoped capability injection and
  cleanup with zero writes to native agent config roots).

The fake binaries are test fixtures only and are never used at runtime.
