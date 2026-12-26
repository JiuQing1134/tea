//! LSP diagnostics client (Phase 2 / plan §6.1).
//!
//! Scope: diagnostics only (Problems panel + verify feedback). Language servers
//! are external tools (`rust-analyzer`, `pyright/basedpyright`, `clangd`);
//! missing servers degrade gracefully to build/test diagnostics.
//!
//! Framing follows the LSP base protocol: `Content-Length: N\r\n\r\n<N bytes of JSON>`.

pub mod client;
pub mod diagnostics;
pub mod protocol;

pub use client::{detect_lsp_specs, LspClient, LspSpec};
pub use diagnostics::{
    command_is_runnable, find_runnable_spec, spec_is_runnable, LspDiagnostics, LspTiming,
};
pub use protocol::{
    diagnostic_from_raw, encode_message, parse_publish_diagnostics, path_to_uri, percent_decode,
    read_message, uri_to_path, Diagnostic,
};
