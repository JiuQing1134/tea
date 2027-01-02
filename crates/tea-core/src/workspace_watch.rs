//! Which files a call changed. File tools report them. `shell`, `verify`, MCP
//! servers and background jobs do not, so the kernel looks at the workspace before and
//! after them.

use std::collections::HashMap;
use std::path::{Component, Path};
use tea_layout::FileKind;
use tea_protocol::{ToolCall, ToolResult, ToolStatus};
use tea_tools::snapshot::{ChangeKind, Snapshot};
use tea_tools::tool::{ToolCtx, ToolRegistry};

/// Tools that edit files themselves and report which ones.
pub(crate) fn edits_files(tool: &str) -> bool {
    matches!(tool, "write" | "edit" | "apply_patch" | "revert" | "office_create" | "office_edit")
}

/// The files that `tool` says it changed, as [`workspace_path`] names them.
pub(crate) fn reported_paths(tool: &str, args: &serde_json::Value, result: &ToolResult, root: &Path) -> Vec<String> {
    let edited = edits_files(tool) && result.status == ToolStatus::Ok;
    // A program or a subagent can fail after some of its calls changed files.
    if !edited && !matches!(tool, tea_ptc::RUN_CODE_NAME | "subagent") {
        return Vec::new();
    }
    match args["path"].as_str() {
        // Tools for a single file only name it in their arguments.
        Some(path) if edited && result.changed_paths.is_empty() => vec![workspace_path(root, path)],
        _ => result.changed_paths.iter().map(|path| workspace_path(root, path)).collect(),
    }
}

/// One name for a file, however a model spells it: relative to the workspace
/// and with forward slashes. A file outside keeps its full path.
pub(crate) fn workspace_path(root: &Path, path: &str) -> String {
    let path = path.replace('\\', "/");
    let plain = Path::new(&path).components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    if !plain {
        let full = tea_policy::normalize_path(&root.join(&path));
        if let Ok(inside) = full.strip_prefix(tea_policy::normalize_path(root)) {
            return inside.to_string_lossy().replace('\\', "/");
        }
    }
    let mut path = path.as_str();
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    path.to_string()
}

/// Files that decide how a project is built. Lock files are not among them,
/// because every build may rewrite those.
const MANIFESTS: &[&str] = &[
    "build.gradle",
    "cargo.toml",
    "cmakelists.txt",
    "go.mod",
    "makefile",
    "package.json",
    "pom.xml",
    "pyproject.toml",
    "requirements.txt",
    "setup.cfg",
    "tsconfig.json",
];

/// Reports, logs and data that a program writes are its output, not an edit.
fn is_project_file(name: &str) -> bool {
    let kind = tea_layout::classify(name);
    matches!(kind, FileKind::Code | FileKind::Test | FileKind::Script) || MANIFESTS.contains(&name.to_ascii_lowercase().as_str())
}

/// The files that one program changed.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProgramChanges {
    pub files: Vec<(String, ChangeKind)>,
    /// They came out of git, so nobody edited them just now.
    pub from_git: bool,
}

#[derive(Default)]
pub(crate) struct WorkspaceWatch {
    last: Option<Snapshot>,
    /// A background job was running when `last` was taken. What it writes
    /// afterwards only shows up in a comparison with that snapshot.
    job_running: bool,
    too_large: bool,
    changes: HashMap<String, ProgramChanges>,
}

impl WorkspaceWatch {
    /// Whether `call` can change files without reporting them.
    pub fn concerns(&self, call: &ToolCall, registry: &ToolRegistry, ctx: &ToolCtx) -> bool {
        match call.name.as_str() {
            "shell" => {
                let cwd = call.arguments["cwd"].as_str().map_or_else(|| ctx.cwd.to_path_buf(), |cwd| ctx.resolve(cwd));
                !tea_policy::is_builtin_safe_command(command(call), &ctx.cwd, &cwd)
            }
            "job" => self.job_running,
            // Checks may format or generate sources.
            "debug" | "verify" | tea_ptc::RUN_CODE_NAME => true,
            // A read-only child cannot change anything.
            "subagent" => !registry.is_parallel_safe("subagent"),
            name => name.starts_with("mcp__"),
        }
    }

    pub async fn before(&mut self, ctx: &ToolCtx) {
        if !self.job_running || self.last.is_none() {
            self.last = self.look(ctx).await;
        }
    }

    pub async fn after(&mut self, call: &ToolCall, ctx: &ToolCtx) {
        let files = self.compare(ctx).await;
        if !files.is_empty() {
            let from_git = call.name == "shell" && tea_policy::shell::only_moves_git_state(command(call));
            self.changes.insert(call.id.clone(), ProgramChanges { files, from_git });
        }
    }

    /// Leave out the files that `call` reported itself.
    pub fn known(&mut self, call: &ToolCall, result: &ToolResult, ctx: &ToolCtx) {
        if let Some(last) = &mut self.last {
            reported_paths(&call.name, &call.arguments, result, &ctx.cwd).iter().for_each(|path| last.refresh(&ctx.resolve(path)));
        }
    }

    pub fn take(&mut self, call_id: &str) -> Option<ProgramChanges> {
        self.changes.remove(call_id)
    }

    /// The files that `call_id` has added, apart from those that came out of git.
    pub fn created(&self, call_id: &str) -> Vec<String> {
        let files = self.changes.get(call_id).filter(|found| !found.from_git).map(|found| found.files.as_slice()).unwrap_or_default();
        files.iter().filter(|(_, kind)| *kind == ChangeKind::Created).map(|(path, _)| path.clone()).collect()
    }

    /// What background jobs have changed in the meantime.
    pub async fn take_from_jobs(&mut self, ctx: &ToolCtx) -> Option<ProgramChanges> {
        let files = if self.job_running { self.compare(ctx).await } else { Vec::new() };
        (!files.is_empty()).then_some(ProgramChanges { files, from_git: false })
    }

    async fn compare(&mut self, ctx: &ToolCtx) -> Vec<(String, ChangeKind)> {
        self.job_running = ctx.jobs.list().iter().any(|job| job.state().status.is_running());
        let before = self.last.take();
        self.last = self.look(ctx).await;
        before.zip(self.last.as_ref()).map(|(before, now)| before.changes(now)).unwrap_or_default()
    }

    async fn look(&mut self, ctx: &ToolCtx) -> Option<Snapshot> {
        if self.too_large {
            return None;
        }
        let root = ctx.cwd.to_path_buf();
        let found = tokio::task::spawn_blocking(move || Snapshot::take(&root, is_project_file)).await.ok().flatten();
        self.too_large = found.is_none();
        found
    }
}

fn command(call: &ToolCall) -> &str {
    call.arguments["command"].as_str().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_has_one_name() {
        let root = std::env::temp_dir().join(format!("tea_workspace_path_{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "").unwrap();
        let full = root.join("src").join("a.rs").to_string_lossy().into_owned();
        for name in ["src/a.rs", "./src/a.rs", "src\\a.rs", "src/../src/a.rs", &full] {
            assert_eq!(workspace_path(&root, name), "src/a.rs", "{name}");
        }
        // It may be gone already, and it may be somewhere else.
        let gone = root.join("old").join("b.rs").to_string_lossy().into_owned();
        assert_eq!(workspace_path(&root, &gone), "old/b.rs");
        let outside = std::env::temp_dir().join("elsewhere.rs").to_string_lossy().replace('\\', "/");
        assert_eq!(workspace_path(&root, &outside), outside);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sources_and_manifests_are_watched_but_output_is_not() {
        for name in ["main.rs", "test_app.py", "index.tsx", "build.sh", "deploy.ps1", "Cargo.toml", "package.json", "CMakeLists.txt", "Makefile"] {
            assert!(is_project_file(name), "{name}");
        }
        for name in ["results.json", "coverage.xml", "app.log", "notes.md", "data.csv", "chart.png", "Cargo.lock", "package-lock.json", "a.out"] {
            assert!(!is_project_file(name), "{name}");
        }
    }
}
