//! `tea-mcp-bridge` — ephemeral stdio MCP server exposing read-only Tea harness
//! capabilities (skills, rules/memory, enabled plugins, commands) to one
//! Tea-managed external agent session.
//!
//! Usage: `tea-mcp-bridge [--cwd <workspace>] [--config-dir <tea_home>] [--session <key>] [--home <dir>]`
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
            "tea-mcp-bridge — read-only Tea harness MCP bridge for one managed session\n\nUsage: tea-mcp-bridge [--cwd <workspace>] [--config-dir <tea_home>] [--session <key>] [--home <dir>]\n\nSpeaks newline-delimited JSON-RPC 2.0 (MCP) on stdin/stdout and exits on stdin EOF."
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
