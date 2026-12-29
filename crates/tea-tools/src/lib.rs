pub mod artifact;
pub mod context;
pub mod debug;
pub mod edit;
pub mod glob;
pub mod grep;
pub mod jobs;
pub mod lock;
pub mod memory;
pub mod office;
pub mod patch;
pub mod read;
pub mod revert;
pub mod sandbox;
pub mod shell;
pub mod skill;
pub mod todo;
pub mod tool;
pub mod truncate;
pub mod verify;
pub mod web_fetch;
pub mod write;

pub use artifact::{ArtifactStore, ReadHandleTool};
pub use context::{ContextEntry, ContextOp, ContextTool, ContextView};
pub use debug::{DapRegistry, DebugTool};
pub use edit::EditTool;
pub use glob::GlobTool;
pub use grep::GrepTool;
pub use jobs::{JobHandle, JobRegistry, JobStatus, JobTool};
pub use lock::{acquire_workspace_lock, acquire_workspace_locks, default_lock_timeout, FileLockGuard, LockMetadata};
pub use memory::MemoryTool;
pub use office::{OfficeCheckTool, OfficeCreateTool, OfficeEditTool, OfficeReadTool};
pub use patch::ApplyPatchTool;
pub use read::ReadTool;
pub use revert::RevertTool;
pub use sandbox::ProcessSandbox;
pub use shell::ShellTool;
pub use skill::SkillTool;
pub use todo::TodoTool;
pub use tool::*;
pub use truncate::{collapse_carriage_returns, truncate_middle};
pub use verify::VerifyTool;
pub use web_fetch::WebFetchTool;
pub use write::WriteTool;

use std::sync::Arc;

/// Register the M0 built-in tool set.
pub fn default_registry(artifact_dir: impl Into<std::path::PathBuf>) -> ToolRegistry {
    let store = ArtifactStore::new(artifact_dir);
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(ReadTool));
    reg.register(Arc::new(WriteTool));
    reg.register(Arc::new(EditTool));
    reg.register(Arc::new(ShellTool::default()));
    reg.register(Arc::new(ReadHandleTool { store }));
    reg.register(Arc::new(GlobTool));
    reg.register(Arc::new(GrepTool));
    reg.register(Arc::new(SkillTool));
    reg.register(Arc::new(TodoTool));
    reg.register(Arc::new(VerifyTool));
    reg.register(Arc::new(RevertTool));
    reg.register(Arc::new(OfficeReadTool));
    reg.register(Arc::new(OfficeCreateTool));
    reg.register(Arc::new(OfficeEditTool));
    reg.register(Arc::new(OfficeCheckTool));
    reg.register(Arc::new(ApplyPatchTool));
    reg.register(Arc::new(MemoryTool));
    reg.register(Arc::new(JobTool));
    reg.register(Arc::new(WebFetchTool::default()));
    reg.register(Arc::new(DebugTool));
    reg.register(Arc::new(ContextTool));
    reg
}
