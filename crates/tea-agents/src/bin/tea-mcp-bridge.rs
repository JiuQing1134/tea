//! `tea-mcp-bridge` — ephemeral stdio MCP server exposing read-only Tea harness
//! capabilities (skills, rules/memory, enabled plugins, commands) to one
//! Tea-managed external agent session. With `team` mode it also exposes the
//! shared Team board coordination tools and joins the acting member on it.
//!
//! Usage: `tea-mcp-bridge [team] [--cwd <workspace>] [--config-dir <tea_home>] [--session <key>] [--home <dir>]`
//! Team mode flags: `--mode <bridge|team>`, `--member <id>`, `--vendor <v>`, `--name <n>`
//! (env defaults: `TEA_TEAM_MODE=team`, `TEA_TEAM_MEMBER`, `TEA_TEAM_VENDOR`, `TEA_TEAM_NAME`).
//!
//! The bridge is spawned by the target agent as a normal stdio MCP server from the
//! session-scoped config Tea injects (`--mcp-config`, ACP `mcpServers`, Codex
//! `thread/*` config overrides). It exits when stdin reaches EOF, i.e. when the
//! owning session ends. stdout carries JSON-RPC only; diagnostics go to stderr.

use tea_agents::bridge::{serve, BridgeConfig};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        eprintln!(
            "tea-mcp-bridge — Tea harness MCP bridge for one managed session\n\nUsage: tea-mcp-bridge [team] [--cwd <workspace>] [--config-dir <tea_home>] [--session <key>] [--home <dir>] [--mode <bridge|team>] [--member <id>] [--vendor <vendor>] [--name <display name>]\n\nPass `team` (or `--mode team`) to add the shared Team board coordination tools (team_status, team_inbox, team_task_*, team_message_send, team_member_read) and join the acting member on the board.\n\nSpeaks newline-delimited JSON-RPC 2.0 (MCP) on stdin/stdout and exits on stdin EOF."
        );
        return;
    }
    let cfg = match BridgeConfig::parse_args(args) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    std::process::exit(serve(&cfg));
}
