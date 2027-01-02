//! Changed files in the event log, which is where an undo finds them.

use super::*;
use std::collections::HashSet;
use tea_tools::artifact::handle_of_file;

/// Changed files listed in one event.
const MAX_LISTED_PROGRAM_CHANGES: usize = 200;

/// Find the pre-image snapshot a tool result reported for `path`, which is a
/// [`workspace_path`].
fn pre_image_for_path<'a>(pre_images: &'a [PreImage], path: &str, root: &std::path::Path) -> Option<&'a PreImage> {
    pre_images.iter().find(|pre| workspace_path(root, &pre.path) == path)
}

impl Runner {
    /// A tool has changed `path` and reported that in `result`.
    pub(super) fn emit_file_changed(&self, result: &ToolResult, tool: &str, path: &str, scope_violation: bool, changes: &mut TurnChanges) {
        // Prefer the pinned PreImage report, fall back to the legacy single
        // `artifact` handle.
        let (handle, existed) = match pre_image_for_path(&result.pre_images, path, &self.ctx.cwd) {
            Some(pre) => (pre.handle.clone(), pre.existed),
            None => (result.artifact.clone(), true),
        };
        changes.paths.insert(path.to_owned());
        if !existed || handle.is_some() {
            changes.originals.entry(path.to_owned()).or_insert_with(|| handle.clone().filter(|_| existed));
        }
        let mut change = serde_json::json!({
            "call_id": result.call_id,
            "tool": tool,
            "path": path,
            "artifact": result.artifact,
            "handle": handle,
            "existed": existed,
            "scope_violation": scope_violation,
        });
        // Tells an undo whether somebody else has edited the file since;
        // `null` means that it is gone.
        if let Ok(after) = handle_of_file(&self.ctx.resolve(path)) {
            change["after"] = serde_json::json!(after);
        }
        // What an undo restores. A client that has not loaded the whole log
        // cannot find that out.
        change["original"] = self.undecided_original(path).unwrap_or_else(|| serde_json::json!({"handle": handle, "existed": existed}));
        self.emit("file/changed", change);
    }

    /// A program has changed files. Nothing was saved before, so they cannot be
    /// reverted like the ones in `file/changed` events.
    pub(super) fn emit_program_changes(&self, call_id: Option<&str>, tool: &str, found: &ProgramChanges) {
        // A formatter often follows an edit. Undoing the edit has to know what
        // the formatter made of the file.
        let edited = self.edited_files();
        let file = |(path, kind): &(String, ChangeKind)| {
            let mut file = serde_json::json!({"path": path, "change": kind.as_str()});
            if edited.contains(path) {
                if let Ok(after) = handle_of_file(&self.ctx.resolve(path)) {
                    file["after"] = serde_json::json!(after);
                }
            }
            file
        };
        self.emit(
            "workspace/changed",
            serde_json::json!({
                "call_id": call_id,
                "tool": tool,
                "files": found.files.iter().take(MAX_LISTED_PROGRAM_CHANGES).map(file).collect::<Vec<_>>(),
                "total": found.files.len(),
                "from_git": found.from_git,
            }),
        );
    }

    /// What `path` was before the first of its edits that the user has neither
    /// accepted nor reverted, if there are any.
    fn undecided_original(&self, path: &str) -> Option<serde_json::Value> {
        let log = self.events.lock().unwrap_or_else(|e| e.into_inner());
        let about_path = |event: &&Event| event.data["path"].as_str().is_some_and(|name| workspace_path(&self.ctx.cwd, name) == path);
        let changes = log.events().iter().rev().filter(|event| matches!(event.kind.as_str(), "file/changed" | "change/accepted" | "change/reverted"));
        let first = changes.filter(about_path).take_while(|event| event.kind == "file/changed").last()?;
        Some(serde_json::json!({"handle": first.data["handle"], "existed": first.data["existed"]}))
    }

    /// The files that tools have edited in this session.
    fn edited_files(&self) -> HashSet<String> {
        let log = self.events.lock().unwrap_or_else(|e| e.into_inner());
        let edits = log.events().iter().filter(|event| event.kind == "file/changed");
        edits.filter_map(|event| event.data["path"].as_str().map(str::to_string)).collect()
    }
}

/// What weakens the checks in the files of this turn and was not there before. A file
/// that only commands have changed is left out: nobody knows what it held.
pub(super) fn scan_suspicious_changes(ctx: &ToolCtx, changes: &TurnChanges) -> Vec<serde_json::Value> {
    let store = tea_tools::artifact::ArtifactStore::new(&ctx.artifact_dir);
    let mut out = Vec::new();
    for (rel, original) in &changes.originals {
        let full = ctx.resolve(rel);
        let named = ctx.named_encoding(&full);
        let Ok(current) = TextFile::read(&full, named) else { continue };
        let old_encoding = original.as_deref().and_then(|handle| ctx.ledger.lock().ok()?.snapshot_encoding(&full, handle));
        let old_text = match original.as_deref().map(|handle| store.load_bytes(handle)) {
            None => String::new(),
            Some(Ok(bytes)) => match tea_tools::text_file::decode(&bytes, old_encoding) {
                Ok((text, _)) => text.into_owned(),
                Err(_) => continue,
            },
            Some(Err(_)) => continue,
        };
        let (mut old, mut new) = (marked_lines(&old_text), marked_lines(&current.text));
        let mut take = |same: &dyn Fn(&Marked) -> bool| old.iter().position(same).map(|i| old.swap_remove(i)).is_some();
        // A line may have moved, or may have been edited around its marker.
        new.retain(|line| !take(&|old| old.text == line.text));
        new.retain(|line| !take(&|old| old.pattern == line.pattern));
        out.extend(new.iter().map(|line| {
            let text: String = line.text.chars().take(160).collect();
            serde_json::json!({"path": rel, "line": line.number, "pattern": line.pattern, "text": text})
        }));
    }
    out.sort_by_key(|hit| (hit["path"].to_string(), hit["line"].as_u64()));
    out
}

/// A line with one of [`SUSPICIOUS_CHANGE_MARKERS`].
struct Marked<'a> {
    number: usize,
    text: &'a str,
    pattern: &'static str,
}

fn marked_lines(text: &str) -> Vec<Marked<'_>> {
    let comment = |line: &str| line.starts_with("//") && !line.contains("eslint-disable") && !line.contains("nolint");
    let lines = text.lines().map(str::trim).enumerate().filter(|(_, line)| !comment(line));
    let pattern = |line: &str| SUSPICIOUS_CHANGE_MARKERS.iter().copied().find(|marker| line.contains(marker));
    lines.filter_map(|(i, text)| Some(Marked { number: i + 1, text, pattern: pattern(text)? })).collect()
}
