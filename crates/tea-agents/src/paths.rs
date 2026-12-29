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
        }
    }

    pub fn with_bins(mut self, claude_bin: Option<PathBuf>, codex_bin: Option<PathBuf>) -> Self {
        self.claude_bin = claude_bin;
        self.codex_bin = codex_bin;
        self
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
