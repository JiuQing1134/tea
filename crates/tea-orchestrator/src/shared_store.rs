//! The task store lies in the workspace and is not only ours: other processes
//! change it while a task runs, and a cloned repository may bring one along.

use super::*;
use std::convert::Infallible;
use std::time::Duration;

/// How often a worker looks for a pause or cancel from another process.
const POLL_INTERVAL: Duration = Duration::from_secs(1);

impl Inner {
    /// Whether a worker has the task, here or in another process.
    pub(crate) fn has_worker(&self, task: &Task) -> bool {
        self.handles.lock().unwrap().contains_key(&task.id) || self.runs_elsewhere(task)
    }

    pub(crate) fn runs_elsewhere(&self, task: &Task) -> bool {
        task.owner.as_deref().is_some_and(|owner| self.owner.is_someone_else(owner))
    }

    /// Only run what was dispatched on this computer. The session log says so:
    /// it is created with the task, and it is not in the workspace but in the
    /// user's home, where no repository gets to.
    pub(crate) fn check_origin(&self, task: &Task) -> Result<(), String> {
        let matches = tea_workspace::sessions::validate_session_id(&task.session_id).is_ok()
            && match EventLog::read_snapshot(self.session_events_path(&task.session_id)) {
                Ok(log) => log.events().iter().find(|e| e.kind == "session/created").is_some_and(|created| {
                    let told = &created.data["prompt"];
                    created.data["task_id"] == task.id
                        // Older logs do not contain the prompt.
                        && (told.is_null() || *told == task.prompt)
                        // Without a worktree the task works in the workspace.
                        && task.worktree.as_ref().is_none_or(|wt| created.data["cwd"] == *wt.workdir().to_string_lossy())
                }),
                // The worker will find out what is wrong with the log.
                Err(error) => error.kind() != std::io::ErrorKind::NotFound,
            };
        if matches {
            Ok(())
        } else {
            Err("not started: this task was not dispatched on this computer, it may have come with the repository; dispatch it again if you want it".into())
        }
    }

    /// Stop the turn when another process has paused or cancelled the task. All
    /// that it can do is to write that into the store.
    pub(crate) fn obey_store(&self, task_id: &str, handle: &TaskHandle) {
        let _control = self.control.lock().unwrap();
        match self.task_snapshot(task_id).map(|t| t.status) {
            Some(TaskStatus::Paused) => handle.paused.store(true, Ordering::SeqCst),
            Some(TaskStatus::Cancelled) => {}
            _ => return,
        }
        handle.cancel.cancel();
    }

    /// Keep an eye on the store. Never returns; meant for `select!`.
    pub(crate) async fn watch_store(&self, task_id: &str, handle: &TaskHandle) -> Infallible {
        let path = self.workspace.join(".tea").join("orchestrator.json");
        let mut seen = None;
        loop {
            tokio::time::sleep(POLL_INTERVAL).await;
            let now = std::fs::metadata(&path).ok().map(|meta| (meta.modified().ok(), meta.len()));
            if now != seen {
                seen = now;
                self.obey_store(task_id, handle);
            }
        }
    }
}
