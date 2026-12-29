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
| `TEA_CLAUDE_HOME` / `TEA_CODEX_HOME` | Alternate transcript / config roots (tests, custom installs). |
| `TEA_ACP_BIN_<AGENT_ID>` | Executable override for one ACP catalog agent, e.g. `TEA_ACP_BIN_GEMINI=/path/to/gemini`. |
| `TEA_AGENTS_DISABLE=1` | Do not start the desktop hub worker (UI falls back to read-only/test mode). |

### Codex isolated-home fallback

A real `~/.codex` home with stale ChatGPT credentials can make `codex app-server`
block on its cloud-config bundle (`timed out waiting for cloud config bundle`) and
reject `thread/start`. When Tea detects that error it retries with
`CODEX_HOME=~/.tea/codex-home`, which contains only a private copy of `config.toml`
(**no `auth.json`**). Rollouts from that home are scanned together with `~/.codex`,
and the fallback stays selected on later launches. Codex CLI outside Tea still uses the
normal home, so sessions started through Tea's fallback are visible in Tea (not in
`codex resume`).

## CLI

```text
te agents list [--json]
te agents show <key> [--json] [--limit N]
te agents send <key> <text> [--now] [--wait] [--auto-approve] [--json]
te agents spawn --provider claude|codex|acp [--agent gemini] --prompt "…" [--cwd DIR]
                 [--model M] [--permission MODE] [--auto-approve] [--json]
te agents interrupt <key> | te agents stop <key>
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
- ACP client integration tests against `tea-fake-acp` (14 cases);
- hub end-to-end tests against `tea-fake-claude` / `tea-fake-app-server` / `tea-fake-acp`
  (Claude copy-on-takeover, queueing, auto-guidance marker; Codex spawn/steer/approval and
  external fork; ACP permission + follow-up turn).

The fake binaries are test fixtures only and are never used at runtime.
