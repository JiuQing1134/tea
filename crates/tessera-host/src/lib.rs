//! Shared host helpers used by both desktop shells (the legacy Tauri host and the
//! native Rust UI): workspace-contained file operations, `tessera rpc` sidecar
//! discovery/argv, saved provider profiles and structural office previews.

pub mod fsops;
pub mod office_view;
pub mod providers;
pub mod sidecar;
