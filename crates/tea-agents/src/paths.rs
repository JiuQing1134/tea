//! Filesystem locations for the agent runtimes. Tests construct an explicit root so
//! nothing here ever touches the real home directory during `cargo test`.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct AgentPaths {
    /// Claude Code config + transcript root (`~/.claude`).
    pub claude_home: PathBuf,
    /// Codex home (`~/.codex`).
    pub codex_home: PathBuf,
    /// Tea config/home (`~/.tea` by default).
    pub tea_home: PathBuf,
    /// Hub state (directives, managed agents): `<tea_home>/agents-state.json`.
    pub state_path: PathBuf,
    /// Optional explicit CLI paths (env `TEA_CLAUDE_BIN` / `TEA_CODEX_BIN`).
    pub claude_bin: Option<PathBuf>,
    pub codex_bin: Option<PathBuf>,
    /// Optional explicit `tea-mcp-bridge` path (env `TEA_BRIDGE_BIN`; otherwise
    /// resolved next to the running executable, then on `PATH`).
    pub bridge_bin: Option<PathBuf>,
}

pub fn home_dir() -> Option<PathBuf> {
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(v) = std::env::var(var) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(PathBuf::from(v));
            }
        }
    }
    let drive = std::env::var("HOMEDRIVE").ok()?;
    let path = std::env::var("HOMEPATH").ok()?;
    if drive.is_empty() && path.is_empty() {
        None
    } else {
        Some(PathBuf::from(format!("{drive}{path}")))
    }
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var(var).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).map(PathBuf::from)
}

impl AgentPaths {
    /// Detect the real user's agent homes. Explicit `TEA_*` overrides win.
    pub fn detect() -> Self {
        let home = home_dir().unwrap_or_else(|| PathBuf::from("."));
        let claude_home = env_path("TEA_CLAUDE_HOME").or_else(|| env_path("CLAUDE_CONFIG_DIR")).unwrap_or_else(|| home.join(".claude"));
        let codex_home = env_path("TEA_CODEX_HOME").or_else(|| env_path("CODEX_HOME")).unwrap_or_else(|| home.join(".codex"));
        let tea_home = tea_config::default_config_dir();
        Self {
            claude_home,
            codex_home,
            tea_home: tea_home.clone(),
            state_path: tea_home.join("agents-state.json"),
            claude_bin: env_path("TEA_CLAUDE_BIN"),
            codex_bin: env_path("TEA_CODEX_BIN"),
            bridge_bin: env_path("TEA_BRIDGE_BIN"),
        }
    }

    /// Hermetic paths rooted at `root` (used by tests and fake binaries).
    pub fn for_root(root: &Path) -> Self {
        let tea_home = root.join(".tea");
        Self {
            claude_home: root.join(".claude"),
            codex_home: root.join(".codex"),
            tea_home: tea_home.clone(),
            state_path: tea_home.join("agents-state.json"),
            claude_bin: None,
            codex_bin: None,
            bridge_bin: None,
        }
    }

    pub fn with_bins(mut self, claude_bin: Option<PathBuf>, codex_bin: Option<PathBuf>) -> Self {
        self.claude_bin = claude_bin;
        self.codex_bin = codex_bin;
        self
    }

    pub fn with_bridge_bin(mut self, bridge_bin: Option<PathBuf>) -> Self {
        self.bridge_bin = bridge_bin;
        self
    }

    /// Resolve the ephemeral harness MCP bridge executable:
    /// explicit `with_bridge_bin` / `TEA_BRIDGE_BIN` override, then a sibling of the
    /// running executable (`target/debug/` for cargo tests, install dir in packaged
    /// builds), then `PATH`.
    pub fn resolve_bridge_bin(&self) -> Option<PathBuf> {
        if let Some(p) = self.bridge_bin.as_ref().filter(|p| !p.as_os_str().is_empty()) {
            return Some(p.clone());
        }
        if let Some(p) = env_path("TEA_BRIDGE_BIN") {
            return Some(p);
        }
        let exe_name = if cfg!(windows) { "tea-mcp-bridge.exe" } else { "tea-mcp-bridge" };
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                for dir in [Some(dir), dir.parent()].into_iter().flatten() {
                    let candidate = dir.join(exe_name);
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
        crate::cli::find_on_path("tea-mcp-bridge")
    }

    pub fn claude_projects_dir(&self) -> PathBuf {
        self.claude_home.join("projects")
    }
    pub fn codex_sessions_dir(&self) -> PathBuf {
        self.codex_home.join("sessions")
    }
    pub fn codex_archived_dir(&self) -> PathBuf {
        self.codex_home.join("archived_sessions")
    }
    pub fn tea_projects_dir(&self) -> PathBuf {
        self.tea_home.join("projects")
    }
}
