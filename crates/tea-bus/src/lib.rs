//! Unified interop bus for Tea harness sessions and external agent CLIs
//! (Claude Code, Codex, ACP agents, ...), so every agent can observe every
//! other agent's state: chat transcript, tasks, progress, current operation,
//! messages and handoffs.
//!
//! One bus exists per workspace at `<tea_home>/projects/<project_key>/bus`
//! (or the directory named by `TEA_BUS_DIR` when that variable is set and
//! non-empty). `<project_key>` comes from [`tea_team::project_key_for`], so
//! the bus shares its project folder with session logs and Team boards; linked
//! git worktrees resolve to their main repository root.
//!
//! Storage is a single append-only JSONL log (`bus.jsonl`): every mutation
//! takes an exclusive OS lock on `bus.lock` (plus an in-process guard for
//! threads sharing one process), reloads the log, validates the change,
//! appends one or more event envelopes, and syncs the file. Projection replays
//! the log from scratch, so [`Bus`] keeps no cached state and any number of
//! processes can share the same bus safely.
//!
//! Event envelope line:
//! `{"seq":1,"ts":"<RFC3339>","actor":"<peer id>","kind":"<event kind>","data":{...}}`
//!
//! Event kinds ([`kinds`]): `bus/created`, `peer/state`, `peer/transcript`,
//! `peer/message`, `peer/message_read`, `peer/handoff`. The first mutation on
//! an empty log records `bus/created` as seq 1; message ids (`M-<n>`), handoff
//! ids (`H-<n>`) and the global transcript sequence number are recovered from
//! replay (max suffix seen / encoded in the entries), never from a separate
//! manifest. An incomplete last line (a torn write from a crashed process) is
//! ignored by readers and truncated under the lock by the next writer.
//!
//! Timestamps are Unix epoch milliseconds (`*_ms` fields; `0` in input means
//! "the bus clock" unless documented otherwise) while the envelope `ts` is
//! RFC3339.
//!
//! This crate is a pure library (no UI, no tools, no tokio): it depends only
//! on `std`, `serde`, `serde_json`, `fs2`, `time`, `tea-config` and
//! `tea-team`.
//!
//! Example (illustrative; no_run is not enough here because linking doctests in
//! a multi-crate Windows GNU workspace is environment-sensitive, so it is ignored):
//!
//! ```ignore
//! use tea_bus::{Bus, BusMessage, PeerState, PeerStatus};
//!
//! let dir = std::env::temp_dir().join(format!("tea-bus-doc-{}", std::process::id()));
//! let bus = Bus::open(&dir).unwrap();
//! let state = PeerState { peer: "claude-1".into(), provider: "claude".into(), name: "Claude Code".into(), status: PeerStatus::Working, ..Default::default() };
//! bus.publish_state(&state).unwrap();
//! let msg = bus.send(BusMessage { from: "claude-1".into(), to: "*".into(), text: "hello".into(), ..Default::default() }).unwrap();
//! assert_eq!(msg.id, "M-1");
//! assert_eq!(bus.peers().len(), 1);
//! let _ = std::fs::remove_dir_all(&dir);
//! ```

#![deny(missing_docs)]

mod bus;
mod events;
mod project;
mod state;
pub mod tools;
mod types;
mod validate;

pub use bus::Bus;
pub use events::kinds;
pub use state::*;
pub use tea_team::project_key_for;
pub use types::*;
