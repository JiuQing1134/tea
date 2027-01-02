//! JSONL RPC control plane for Tea (Phase 1 / plan §4.4).
//!
//! Record families:
//! - stdin commands: `{ "id"?: "...", "type": "...", ... }`
//! - stdout responses: `{ "type": "response", "id"?: "...", "command": "...", "success": bool, "data"?, "error"? }`
//! - stdout events:    `{ "type": "event", "event": {Event} }`
//!
//! Framing: strict JSONL, one complete JSON object per line terminated by LF.
//! stdout carries only protocol records; callers should log diagnostics to stderr.

pub mod protocol;
mod revert;
pub mod server;
mod side_question;

pub use protocol::{CommandFrame, RpcCommand, RpcOut};
pub use server::{RpcConfig, RpcServer};
