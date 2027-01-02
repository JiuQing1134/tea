//! Undoing what the AI did to a file.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tea_protocol::EventLog;
use tea_tools::artifact::{handle_of, ArtifactStore};

/// What a file holds, as the handle that its content has as an artifact.
/// `None` if there is no such file.
type Content = Option<String>;

/// One change of a file, as far as the event log knows it.
struct Change {
    before: Option<Content>,
    after: Option<Content>,
}

#[derive(Debug)]
pub(crate) struct Reverted {
    /// The file is back; otherwise the AI had created it, and it is gone.
    pub existed: bool,
    /// What it holds now, as an artifact.
    pub original: Option<String>,
    /// The copy of what the file held until now.
    pub copy: Option<String>,
    /// That was not only the AI's work.
    pub other_changes: bool,
    pub event_write_error: Option<String>,
}

#[derive(Debug)]
pub(crate) enum RevertError {
    /// The file also holds changes that the AI did not make. Whether those may
    /// go too is for the user to say.
    OtherChanges,
    Failed(String),
}

impl From<String> for RevertError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

impl From<&str> for RevertError {
    fn from(error: &str) -> Self {
        Self::Failed(error.to_string())
    }
}

/// Puts `path` back to what it was before the AI changed it. What the file
/// holds until then is kept as an artifact.
///
/// Without `force` this refuses if somebody else has changed the file too.
pub(crate) fn revert_change(workspace: &Path, log: &Arc<Mutex<EventLog>>, path: &str, force: bool) -> Result<Reverted, RevertError> {
    let changes = {
        let log = log.lock().map_err(|_| "event log lock poisoned")?;
        changes_to_undo(&log, path)
    };
    let first = changes.first().ok_or_else(|| format!("no AI file change to revert for `{path}`"))?;
    let original = first.before.clone().ok_or_else(|| format!("no pre-image snapshot is available for `{path}`"))?;
    let target = resolve_workspace_relative(workspace, path)?;
    let store = ArtifactStore::new(workspace.join(".tea/artifacts"));
    let restored = original.as_deref().map(|handle| store.load_bytes(handle)).transpose()?;

    let owner = format!("{}:change_revert:{}", std::process::id(), path);
    let _lock = tea_tools::lock::acquire_workspace_lock(workspace, &target, &owner, "change_revert", tea_tools::lock::default_lock_timeout())?;
    let current = match std::fs::read(&target) {
        Ok(content) => Some(content),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("failed to read {path}: {e}").into()),
    };
    let other_changes = has_other_changes(&changes, &current.as_deref().map(handle_of));
    if other_changes && !force {
        return Err(RevertError::OtherChanges);
    }
    let copy = match &current {
        Some(content) => Some(store.save_bytes(content).map_err(|e| format!("{path} was not reverted, because no copy of it could be kept: {e}"))?),
        None => None,
    };
    match &restored {
        Some(content) => {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("failed to create directory for {path}: {e}"))?;
            }
            std::fs::write(&target, content).map_err(|e| format!("failed to restore {path}: {e}"))?;
        }
        None if current.is_some() => std::fs::remove_file(&target).map_err(|e| format!("failed to remove {path}: {e}"))?,
        None => {}
    }

    let mut event = serde_json::json!({"path": path, "existed": restored.is_some(), "new_artifact": copy});
    if let Some(handle) = &original {
        event["artifact"] = handle.as_str().into();
    }
    let mut log = log.lock().map_err(|_| "event log lock poisoned")?;
    log.emit("change/reverted", event);
    Ok(Reverted { existed: restored.is_some(), original, copy, other_changes, event_write_error: log.write_error().map(str::to_string) })
}

/// What the AI did to `path` since its changes were last accepted or reverted;
/// if that is nothing, what was accepted last.
fn changes_to_undo(log: &EventLog, path: &str) -> Vec<Change> {
    let target = normalize_change_path(path);
    let same = |value: &Value| value.as_str().is_some_and(|path| normalize_change_path(path) == target);
    let mut changes = Vec::new();
    let mut accepted = false;
    for event in log.events() {
        let data = &event.data;
        match event.kind.as_str() {
            "change/accepted" if same(&data["path"]) => accepted = true,
            "change/reverted" if same(&data["path"]) => changes.clear(),
            "file/changed" if same(&data["path"]) => {
                if std::mem::take(&mut accepted) {
                    changes.clear();
                }
                changes.push(Change { before: content_before(data), after: content_after(data) });
            }
            // A program that the AI ran. It has to follow an edit, because the
            // log does not say what the file held before.
            // What git brought in is not the AI's work: if the file still holds
            // that, it has other changes.
            "workspace/changed" if !changes.is_empty() && !accepted && data["from_git"] != true => {
                let files = data["files"].as_array().into_iter().flatten();
                changes.extend(files.filter(|file| same(&file["path"])).map(|file| Change { before: None, after: content_after(file) }));
            }
            _ => {}
        }
    }
    changes
}

fn content_before(change: &Value) -> Option<Content> {
    if change["existed"] == false {
        return Some(None);
    }
    // Old logs only have `artifact`.
    let handle = change.get("handle").unwrap_or(&change["artifact"]).as_str().filter(|handle| !handle.is_empty())?;
    Some(Some(handle.to_string()))
}

fn content_after(change: &Value) -> Option<Content> {
    change.get("after").map(|after| after.as_str().map(str::to_string))
}

/// Whether the file changed between the AI's changes, or after the last one.
fn has_other_changes(changes: &[Change], now: &Content) -> bool {
    let between = changes.windows(2).any(|pair| match (&pair[0].after, &pair[1].before) {
        // Edits of the same step are logged together when it is over, so that
        // all of them have the last content.
        (Some(after), Some(before)) => after != before && pair[0].after != pair[1].after,
        _ => false,
    });
    between || changes.last().and_then(|last| last.after.as_ref()).is_some_and(|after| after != now)
}

/// Normalize a path for change-event matching: forward slashes and no leading `./`.
fn normalize_change_path(path: &str) -> String {
    let slashed = path.replace('\\', "/");
    let mut s = slashed.as_str();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s.to_string()
}

/// Resolve a client-supplied path relative to the workspace. Rejects absolute
/// paths, drive/UNC prefixes, any `..` component and symlink escapes.
fn resolve_workspace_relative(workspace: &Path, path: &str) -> Result<PathBuf, String> {
    if path.trim().is_empty() {
        return Err("path must not be empty".to_string());
    }
    let normalized = path.replace('\\', "/");
    let rel = Path::new(&normalized);
    if rel.is_absolute() {
        return Err(format!("path must be relative to the workspace: {path}"));
    }
    for component in rel.components() {
        match component {
            std::path::Component::Normal(_) | std::path::Component::CurDir => {}
            _ => return Err(format!("path escapes the workspace: {path}")),
        }
    }
    let root = tea_policy::normalize_path(workspace);
    let target = tea_policy::normalize_path(&workspace.join(rel));
    if target == root || !target.starts_with(&root) {
        return Err(format!("path escapes the workspace: {path}"));
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Ws {
        dir: PathBuf,
        log: Arc<Mutex<EventLog>>,
    }

    impl Ws {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("tea_revert_{name}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self { dir, log: Arc::new(Mutex::new(EventLog::new("ses_revert"))) }
        }

        fn read(&self) -> Option<String> {
            std::fs::read_to_string(self.dir.join("a.txt")).ok()
        }

        fn write(&self, text: &str) {
            std::fs::write(self.dir.join("a.txt"), text).unwrap();
        }

        fn store(&self) -> ArtifactStore {
            ArtifactStore::new(self.dir.join(".tea/artifacts"))
        }

        fn emit(&self, kind: &str, data: Value) {
            self.log.lock().unwrap().emit(kind, data);
        }

        /// The AI replaces the file, and the log says so as the kernel does.
        fn ai_writes(&self, text: &str) {
            let handle = self.read().map(|before| self.store().save(&before).unwrap());
            self.write(text);
            self.emit("file/changed", json!({"path": "a.txt", "handle": handle, "existed": handle.is_some(), "after": handle_of(text.as_bytes())}));
        }

        fn revert(&self, force: bool) -> Result<Reverted, RevertError> {
            revert_change(&self.dir, &self.log, "a.txt", force)
        }
    }

    impl Drop for Ws {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn every_change_since_the_last_decision_is_undone() {
        let ws = Ws::new("all");
        ws.write("mine");
        ws.ai_writes("first");
        ws.ai_writes("second");
        let reverted = ws.revert(false).unwrap();
        assert_eq!(ws.read().as_deref(), Some("mine"));
        assert_eq!(ws.store().load(&reverted.copy.unwrap()).unwrap(), "second");
        assert!(matches!(ws.revert(false), Err(RevertError::Failed(_))), "there is nothing left to undo");

        // What was accepted stays when a later change is undone.
        ws.ai_writes("accepted");
        ws.emit("change/accepted", json!({"path": "a.txt"}));
        ws.ai_writes("third");
        ws.ai_writes("fourth");
        ws.revert(false).unwrap();
        assert_eq!(ws.read().as_deref(), Some("accepted"));
    }

    #[test]
    fn a_file_that_the_ai_created_goes_away_however_often_it_was_edited() {
        let ws = Ws::new("created");
        ws.ai_writes("v1");
        ws.ai_writes("v2");
        let reverted = ws.revert(false).unwrap();
        assert!(!reverted.existed && ws.read().is_none());
        assert_eq!(ws.store().load(&reverted.copy.unwrap()).unwrap(), "v2");
    }

    #[test]
    fn changes_by_others_need_a_second_word() {
        // After the AI's last change, and between two of them.
        for between in [false, true] {
            let ws = Ws::new("others");
            ws.write("mine");
            ws.ai_writes("by AI");
            ws.write("by AI\nTWO HOURS OF MANUAL WORK");
            if between {
                ws.ai_writes("by AI\nTWO HOURS OF MANUAL WORK\nby AI again");
            }
            let now = ws.read().unwrap();
            assert!(matches!(ws.revert(false), Err(RevertError::OtherChanges)), "between: {between}");
            assert_eq!(ws.read().as_ref(), Some(&now));

            let reverted = ws.revert(true).unwrap();
            assert_eq!(ws.read().as_deref(), Some("mine"));
            assert_eq!(ws.store().load(&reverted.copy.unwrap()).unwrap(), now, "the copy is not complete");
        }
    }

    #[test]
    fn what_the_ai_had_a_program_do_is_not_somebody_elses_change() {
        let ws = Ws::new("formatter");
        ws.write("mine");
        ws.ai_writes("by  AI");
        ws.write("by AI");
        let changed = |after: Value| json!({"files": [{"path": "other.txt", "change": "modified"}, {"path": "a.txt", "change": "modified", "after": after}]});
        ws.emit("workspace/changed", changed(json!(handle_of(b"by AI"))));
        ws.ai_writes("by AI again");
        ws.revert(false).unwrap();
        assert_eq!(ws.read().as_deref(), Some("mine"));
    }

    #[test]
    fn another_revision_from_git_is_not_overwritten() {
        let ws = Ws::new("switched");
        ws.write("mine");
        ws.ai_writes("by AI");
        ws.write("other revision");
        let switched = json!({"from_git": true, "files": [{"path": "a.txt", "change": "modified", "after": handle_of(b"other revision")}]});
        ws.emit("workspace/changed", switched);
        assert!(matches!(ws.revert(false), Err(RevertError::OtherChanges)));
        assert_eq!(ws.read().as_deref(), Some("other revision"));
        // Back on the AI's revision, its work can be undone as before.
        ws.write("by AI");
        ws.emit("workspace/changed", json!({"from_git": true, "files": [{"path": "a.txt", "change": "modified", "after": handle_of(b"by AI")}]}));
        ws.revert(false).unwrap();
        assert_eq!(ws.read().as_deref(), Some("mine"));
    }

    #[test]
    fn edits_of_one_step_do_not_look_like_somebody_elses() {
        let ws = Ws::new("step");
        ws.write("mine");
        let handles = ["mine", "first"].map(|text| ws.store().save(text).unwrap());
        ws.write("second");
        for handle in handles {
            ws.emit("file/changed", json!({"path": "a.txt", "handle": handle, "existed": true, "after": handle_of(b"second")}));
        }
        ws.revert(false).unwrap();
        assert_eq!(ws.read().as_deref(), Some("mine"));
    }

    #[test]
    fn a_log_of_an_older_version_can_still_be_undone() {
        let ws = Ws::new("old");
        ws.write("new");
        let handle = ws.store().save("old").unwrap();
        ws.emit("file/changed", json!({"path": "a.txt", "artifact": handle}));
        ws.revert(false).unwrap();
        assert_eq!(ws.read().as_deref(), Some("old"));
    }

    #[test]
    fn nothing_is_touched_when_no_copy_can_be_kept() {
        let ws = Ws::new("no_copy");
        ws.ai_writes("by AI");
        std::fs::create_dir_all(ws.dir.join(".tea")).unwrap();
        std::fs::write(ws.dir.join(".tea/artifacts"), "not a folder").unwrap();
        assert!(matches!(ws.revert(true), Err(RevertError::Failed(_))));
        assert_eq!(ws.read().as_deref(), Some("by AI"));
    }

    #[test]
    fn a_file_that_is_not_text_is_kept_too() {
        let ws = Ws::new("binary");
        ws.ai_writes("by AI");
        let bytes = [0xFF, 0xFE, 0x00, 0x42];
        std::fs::write(ws.dir.join("a.txt"), bytes).unwrap();
        let reverted = ws.revert(true).unwrap();
        assert_eq!(ws.store().load_bytes(&reverted.copy.unwrap()).unwrap(), bytes);
    }
}
