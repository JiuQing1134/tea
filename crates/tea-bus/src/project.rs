//! Bus directory resolution: the `TEA_BUS_DIR` override and the per-workspace
//! layout under `<tea_home>/projects/<project_key>/bus`.
//!
//! The project key is [`tea_team::project_key_for`] (git-worktree aware,
//! identical to the session-log and Team board folders), so the bus always
//! lands next to the other per-workspace state for the same checkout.

use std::path::{Path, PathBuf};

/// `TEA_BUS_DIR` override when set and non-empty.
pub(crate) fn bus_dir_env() -> Option<PathBuf> {
    std::env::var_os("TEA_BUS_DIR").map(PathBuf::from).filter(|p| !p.as_os_str().is_empty())
}

/// Bus directory for `cwd`: `TEA_BUS_DIR` when set and non-empty, otherwise
/// `<tea_home>/projects/<project_key(cwd)>/bus`.
pub(crate) fn bus_dir(cwd: &Path, tea_home: &Path) -> PathBuf {
    if let Some(dir) = bus_dir_env() {
        return dir;
    }
    tea_home.join("projects").join(tea_team::project_key_for(cwd)).join("bus")
}
