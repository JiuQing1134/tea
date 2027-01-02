//! Tea multi-agent hub.
//!
//! Pure discovery, protocol adaptation and orchestration for Tea's own sessions plus
//! external coding agents (Claude Code, Codex, and any ACP-speaking CLI in the catalog).
//! No egui / tokio dependencies, so both `te` (CLI) and `tea-native` can embed it.

pub mod acp;
pub mod acp_sessions;
pub mod bridge;
pub mod capability;
pub mod catalog;
pub mod claude;
pub mod cli;
pub mod codex;
pub mod hub;
pub mod merge_all;
pub mod paths;
pub mod provider_catalog;
pub mod subscription;
pub mod tea;
pub mod types;
pub mod util;
pub mod worktree;

pub use capability::{CapabilityBundle, CapabilityInfo};
pub use hub::Hub;
pub use paths::AgentPaths;
pub use types::*;
