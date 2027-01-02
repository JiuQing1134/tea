//! Shared host helpers used by both desktop shells (the legacy Tauri host and the
//! native Rust UI): workspace-contained file operations, `te rpc` sidecar
//! discovery/argv, saved provider profiles and structural office previews.

pub mod fsops;
pub mod office_view;
mod provider_store;
pub mod providers;
pub mod sidecar;
