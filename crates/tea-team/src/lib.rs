//! Shared, multi-process-safe Team board for Tea and external agents
//! (Claude Code, Codex, other MCP clients).
//!
//! One board exists per workspace at `<tea_home>/projects/<project_key>/team`
//! (or the directory named by `TEA_TEAM_DIR` when that variable is set and
//! non-empty). The storage is a single append-only JSONL log (`board.jsonl`):
//! every mutation takes an exclusive OS lock on `board.lock` (plus an
//! in-process guard for threads sharing one process), reloads the log,
//! validates the change, appends one or more event envelopes, and syncs the
//! file. Projection replays the log from scratch, so [`Board`] keeps no cached
//! state and any number of processes can share the same board safely.
//!
//! Event envelope line:
//! `{"seq":1,"ts":"<RFC3339>","actor":"<member id>","kind":"<event kind>","data":{...}}`
//!
//! Event kinds ([`kinds`]): `team/created`, `member/joined`, `member/updated`,
//! `member/left`, `task/created`, `task/updated`, `task/comment`,
//! `message/sent`, `message/read`. The first mutation on an empty log records
//! `team/created` as seq 1; task ids (`T-<n>`) and message ids (`M-<n>`) are
//! recovered from replay (max suffix seen), never from a separate manifest.
//! An incomplete last line (a torn write from a crashed process) is ignored
//! by readers and truncated under the lock by the next writer.
//!
//! Actor normalization: `actor` / `from` arguments are member ids. When the
//! actor is not [`USER_MEMBER`] and is not a known member on a task, comment
//! or message call, the board first auto-joins it as an `attached = false`
//! observed member (`vendor = "observed"`, `name = <actor>`) so external
//! agents can participate without an explicit join. A later explicit
//! [`Board::join_member`] upgrades that member to attached without resetting
//! its status.
//!
//! This crate is a pure library (no UI, no tools, no tokio): `tea-tools`,
//! the `tea-agents` Team MCP bridge, `tea-cli`, `tea-rpc` and `tea-native`
//! consume it.

mod board;
mod events;
mod project;
pub mod tools;
mod types;
mod validate;

pub use board::Board;
pub use events::kinds;
pub use project::project_key_for;
pub use types::*;

/// Reserved member id for the human user. Never auto-joined, never stored as
/// an observed member.
pub const USER_MEMBER: &str = "user";

/// Vendor recorded for members that were auto-joined as observed actors
/// (`attached = false`).
pub const OBSERVED_VENDOR: &str = "observed";
