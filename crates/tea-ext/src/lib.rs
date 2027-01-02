//! VS Code-compatible IDE extensions for Tea.
//!
//! This crate is deliberately separate from Agent plugins (`plugin.json` with skills/hooks/MCP):
//! * IDE extensions are VS Code packages (`package.json` with `contributes`, `.vsix` archives)
//!   stored under `<config_dir>/extensions` with their own `state.json`.
//! * Extensions are disabled by default until explicitly enabled.
//! * JavaScript/TypeScript runs in a lazily spawned, isolated Node/Bun child process with a
//!   filtered environment; the Rust process never embeds a JS engine.

pub mod host;
pub mod manifest;
pub mod store;

mod host_js;

pub use host::{detect_runtime, ExtensionHost, Runtime, RuntimeKind};
pub use manifest::{detect_extension_kind, parse_manifest_text, read_manifest, ContributesSummary, VscodeManifest, MAX_MANIFEST_BYTES};
pub use store::{ExtCandidate, ExtInfo, ExtensionsStore};

use serde_json::Value;
use std::path::{Path, PathBuf};

/// Human-readable runtime description such as `node v24.15.0`, if any runtime is installed.
/// Detected once per process: probing probes the `TEA_EXT_RUNTIME` / `bun` / `node` programs
/// by spawning them, which is too slow to repeat on the UI thread.
pub fn runtime_info() -> Option<String> {
    static INFO: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    INFO.get_or_init(|| {
        detect_runtime().map(|r| {
            format!(
                "{} {}",
                match r.kind {
                    RuntimeKind::Bun => "bun",
                    RuntimeKind::Node => "node",
                },
                r.version
            )
        })
    })
    .clone()
}

/// Execute a contributed command in an enabled IDE extension using a fresh host process.
pub fn run_command(config_dir: impl Into<PathBuf>, workspace: Option<PathBuf>, command: &str, args: &[Value]) -> Result<Value, String> {
    let mut host = ExtensionHost::new(config_dir, workspace);
    let result = host.execute_command(command, args);
    host.shutdown();
    result
}

/// Enable and activate an extension in a fresh host, returning its exported API summary.
pub fn activate_extension(config_dir: impl Into<PathBuf>, workspace: Option<PathBuf>, id: &str) -> Result<Value, String> {
    let mut host = ExtensionHost::new(config_dir, workspace);
    let result = host.activate(id);
    host.shutdown();
    result
}

/// Default VS Code-family extension directories for a home directory, used for import suggestions.
pub fn vscode_extension_roots(home: &Path) -> Vec<PathBuf> {
    let mut roots = vec![
        home.join(".vscode").join("extensions"),
        home.join(".vscode-insiders").join("extensions"),
        home.join(".cursor").join("extensions"),
        home.join(".windsurf").join("extensions"),
    ];
    if let Ok(app) = std::env::var("APPDATA") {
        roots.push(PathBuf::from(app).join("Code").join("User").join("extensions"));
    }
    roots
}
