//! Tool backends for Tea's environment-closed-loop tools:
//!
//! - [`market`] backs the `plugin_market` tool: list sources / search / show /
//!   installed / install / enable / disable / remove across Tea's Skills,
//!   Plugins and MCP markets (Claude Code / Codex / DeepSeek ecosystems).
//! - [`deps`] backs the `workspace_dependencies` tool: probe the workspace and
//!   the local toolchain (cargo/rustc/python/git/LSP/DAP/node...) plus the
//!   detected verify plan, without reading any environment variable values.
//!
//! The crate is a pure library; `tea-tools` wraps [`market::dispatch`] and
//! [`deps::workspace_dependencies`] into model-facing tools and adds the audit
//! gate / approvals on top.

pub mod deps;
pub mod market;

pub use deps::workspace_dependencies;
pub use market::{dispatch, MarketRequest};
