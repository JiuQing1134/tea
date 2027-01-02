pub mod artifact;
pub mod ask_user;
pub mod bus_tools;
pub mod change_gate;
pub mod child;
pub mod computer;
pub mod consent;
pub mod context;
pub mod debug;
pub mod edit;
pub mod glob;
pub mod grep;
pub mod jobs;
pub mod market_tool;
pub mod memory;
pub mod office;
pub mod output;
pub mod patch;
pub mod present;
pub mod question;
pub mod read;
pub mod revert;
pub mod sandbox;
pub mod shell;
pub mod skill;
pub mod snapshot;
pub mod team_tools;

pub mod todo;
pub mod tool;
pub mod truncate;
pub mod verify;
pub mod web_fetch;
pub mod write;

pub use artifact::{ArtifactStore, ReadHandleTool};
pub use ask_user::AskUserQuestionTool;
pub use computer::{computer_tools_for, ComputerActTool, ComputerTool};
pub use consent::{ConsentDecision, ConsentHandler, ConsentRequest};
pub use context::{ContextEntry, ContextOp, ContextTool, ContextView};
pub use debug::{DapRegistry, DebugTool};
pub use edit::EditTool;
pub use glob::GlobTool;
pub use grep::GrepTool;
pub use jobs::{JobHandle, JobRegistry, JobStatus, JobTool};
pub use lock::{acquire_workspace_lock, acquire_workspace_locks, default_lock_timeout, FileLockGuard, LockMetadata};
pub use market_tool::{PluginMarketTool, WorkspaceDependenciesTool};
pub use memory::MemoryTool;
pub use office::{OfficeCheckTool, OfficeCreateTool, OfficeEditTool, OfficeReadTool};
pub use patch::ApplyPatchTool;
pub use present::PresentTool;
pub use question::{format_answer, QuestionAnswer, QuestionHandler, QuestionMode, QuestionOption, QuestionRequest};
pub use read::ReadTool;
pub use revert::RevertTool;
pub use sandbox::ProcessSandbox;
pub use shell::ShellTool;
pub use skill::SkillTool;
pub use tea_workspace::lock;
pub use tea_workspace::text_file;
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
    reg.register(Arc::new(PresentTool));
    reg.register(Arc::new(AskUserQuestionTool));
    // Computer Use tools are opt-in: only registered when `cua_config.json`
    // has `enabled: true`. The two tools share one consent session store.
    if tea_config::cua::load_cua_config_in(&tea_config::default_config_dir()).enabled {
        let (computer, computer_act) = computer::computer_tools_for(tea_cua::default_backend(), None);
        reg.register_shared(computer);
        reg.register_shared(computer_act);
    }
    for tool in team_tools::team_tools() {
        reg.register_shared(tool);
    }
    bus_tools::register(&mut reg);
    reg.register(Arc::new(PluginMarketTool));
    reg.register(Arc::new(WorkspaceDependenciesTool));
    reg
}

/// Writes a script that can be run at once. A shell does it, because a process
/// that another test starts meanwhile would inherit our descriptor, and Linux
/// does not run a file that anyone has open for writing.
#[cfg(all(test, unix))]
pub(crate) fn write_script(path: &std::path::Path, text: &str) {
    let write = "printf %s \"$1\" > \"$0\" && chmod 755 \"$0\"";
    assert!(std::process::Command::new("sh").args(["-c", write]).arg(path).arg(text).status().unwrap().success());
}
