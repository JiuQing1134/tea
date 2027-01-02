//! `apply_patch` tool (Phase 6 / D15, D22): apply a multi-file patch in one
//! atomic call using the V4A-style text format:
//!
//! ```text
//! *** Begin Patch
//! *** Add File: src/new.rs
//! +pub fn hello() {}
//! *** Update File: src/lib.rs
//! @@ fn anchor
//!  unchanged context line
//! -removed line
//! +added line
//! *** Update File: old/name.rs
//! *** Move to: new/name.rs
//! @@
//! -a
//! +b
//! *** Delete File: obsolete.txt
//! *** End Patch
//! ```
//!
//! Rules:
//! - Everything is validated (parse, read-before-edit ledger, hunk matching,
//!   destination checks) before any file on disk is touched. If a write fails
//!   mid-way, restore prior contents and permissions and report any rollback errors.
//! - Updating, moving or deleting an existing file requires a prior full read
//!   of the unchanged file (same ledger rule as `write`); `Add File` refuses
//!   to overwrite an existing file.
//! - Every touched path is reported in `ToolResult.changed_paths`, so the
//!   kernel runs policy, scope audit, diagnostics and `file/changed` events
//!   for each file.
//! - Pre-images of modified/deleted files are saved as artifacts and listed
//!   in `ToolResult.pre_images` (one entry per affected path, matching
//!   `changed_paths`) so `revert(path, handle)` can undo one file at a time.
//! - Newline handling: patch lines are parsed with CRLF stripped, hunk
//!   matching compares against target-file lines with trailing `\r` stripped
//!   (the same LF view `read` shows), and updated files are written back
//!   preserving each line's original EOL; lines added by a hunk use the
//!   target file's dominant EOL (CRLF files stay CRLF). New files created by
//!   `Add File` are written with LF line endings.

use crate::artifact::ArtifactStore;
use crate::edit::{detect_eol, make_diff};
use crate::text_file::{Encoding, TextFile};
use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use tea_protocol::{PreImage, ToolCall, ToolResult, ToolSpec};

const MAX_TOTAL_PREVIEW_CHARS: usize = 6000;
const MAX_DIFF_CHARS_PER_FILE: usize = 600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchLine {
    Context(String),
    Remove(String),
    Add(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// Optional anchor text from `@@ <text>`: matching starts at the first line
    /// whose trimmed content equals the anchor at or after the cursor.
    pub anchor: Option<String>,
    pub lines: Vec<PatchLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOp {
    Add { path: String, lines: Vec<String> },
    Delete { path: String },
    Update { path: String, move_to: Option<String>, hunks: Vec<Hunk> },
}

impl FileOp {
    pub fn path(&self) -> &str {
        match self {
            FileOp::Add { path, .. } | FileOp::Delete { path } | FileOp::Update { path, .. } => path,
        }
    }
}

/// Parse a V4A-style patch into file operations.
pub fn parse_patch(patch: &str) -> Result<Vec<FileOp>, String> {
    let raw: Vec<&str> = patch.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let lines: Vec<&str> = raw.into_iter().skip_while(|l| l.trim().is_empty()).collect();
    if lines.is_empty() {
        return Err("empty patch".into());
    }
    if lines[0].trim() != "*** Begin Patch" {
        return Err("patch must start with `*** Begin Patch`".into());
    }
    let last_non_empty = lines.iter().rposition(|l| !l.trim().is_empty()).unwrap_or(0);
    if last_non_empty == 0 || lines[last_non_empty].trim() != "*** End Patch" {
        return Err("patch must end with `*** End Patch`".into());
    }
    let body = &lines[1..last_non_empty];
    let mut ops: Vec<FileOp> = Vec::new();
    let mut i = 0usize;
    while i < body.len() {
        let line = body[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("*** Add File:") {
            let path = rest.trim().to_string();
            if path.is_empty() {
                return Err("Add File: missing path".into());
            }
            i += 1;
            let mut content_lines = Vec::new();
            while i < body.len() && !body[i].starts_with("*** ") {
                let l = body[i];
                if let Some(rest) = l.strip_prefix('+') {
                    content_lines.push(rest.to_string());
                } else if l.is_empty() {
                    content_lines.push(String::new());
                } else {
                    return Err(format!("Add File `{path}`: content lines must start with `+` (got `{l}`)"));
                }
                i += 1;
            }
            ops.push(FileOp::Add { path, lines: content_lines });
        } else if let Some(rest) = trimmed.strip_prefix("*** Delete File:") {
            let path = rest.trim().to_string();
            if path.is_empty() {
                return Err("Delete File: missing path".into());
            }
            i += 1;
            while i < body.len() && !body[i].starts_with("*** ") {
                if !body[i].trim().is_empty() {
                    return Err(format!("Delete File `{path}`: unexpected content line `{}`", body[i]));
                }
                i += 1;
            }
            ops.push(FileOp::Delete { path });
        } else if let Some(rest) = trimmed.strip_prefix("*** Update File:") {
            let path = rest.trim().to_string();
            if path.is_empty() {
                return Err("Update File: missing path".into());
            }
            i += 1;
            let mut move_to: Option<String> = None;
            if i < body.len() {
                if let Some(m) = body[i].trim().strip_prefix("*** Move to:") {
                    let dest = m.trim().to_string();
                    if dest.is_empty() {
                        return Err(format!("Update File `{path}`: Move to: missing destination"));
                    }
                    move_to = Some(dest);
                    i += 1;
                }
            }
            let mut hunks: Vec<Hunk> = Vec::new();
            let mut current: Option<Hunk> = None;
            while i < body.len() && !body[i].starts_with("*** ") {
                let l = body[i];
                if let Some(after) = l.strip_prefix("@@") {
                    if let Some(h) = current.take() {
                        if !h.lines.is_empty() {
                            hunks.push(h);
                        }
                    }
                    let anchor = after.trim();
                    current = Some(Hunk { anchor: if anchor.is_empty() { None } else { Some(anchor.to_string()) }, lines: Vec::new() });
                } else {
                    let hunk = current.get_or_insert_with(|| Hunk { anchor: None, lines: Vec::new() });
                    if let Some(r) = l.strip_prefix('+') {
                        hunk.lines.push(PatchLine::Add(r.to_string()));
                    } else if let Some(r) = l.strip_prefix('-') {
                        hunk.lines.push(PatchLine::Remove(r.to_string()));
                    } else if let Some(r) = l.strip_prefix(' ') {
                        hunk.lines.push(PatchLine::Context(r.to_string()));
                    } else if l.is_empty() {
                        hunk.lines.push(PatchLine::Context(String::new()));
                    } else {
                        // Forgiving: an unprefixed line inside Update is context.
                        hunk.lines.push(PatchLine::Context(l.to_string()));
                    }
                }
                i += 1;
            }
            if let Some(h) = current.take() {
                if !h.lines.is_empty() {
                    hunks.push(h);
                }
            }
            if hunks.is_empty() && move_to.is_none() {
                return Err(format!("Update File `{path}`: no changes (empty hunks)"));
            }
            ops.push(FileOp::Update { path, move_to, hunks });
        } else if trimmed.starts_with("*** Move to:") {
            return Err("`*** Move to:` must directly follow an Update File header".into());
        } else {
            return Err(format!("unknown patch directive: `{trimmed}`"));
        }
    }
    if ops.is_empty() {
        return Err("patch contains no file operations".into());
    }
    // Duplicate path guard across all operations (including move destinations).
    let mut seen: HashSet<String> = HashSet::new();
    for op in &ops {
        let mut paths = vec![op.path().to_string()];
        if let FileOp::Update { move_to: Some(m), .. } = op {
            paths.push(m.clone());
        }
        for p in paths {
            if !seen.insert(p.clone()) {
                return Err(format!("duplicate path in patch: `{p}`"));
            }
        }
    }
    Ok(ops)
}

/// Paths referenced by a patch (every op path plus move destinations). Used by
/// the kernel to run the policy check on each file before execution.
pub fn patch_paths(patch: &str) -> Result<Vec<String>, String> {
    let ops = parse_patch(patch)?;
    let mut out = Vec::new();
    for op in &ops {
        out.push(op.path().to_string());
        if let FileOp::Update { move_to: Some(m), .. } = op {
            out.push(m.clone());
        }
    }
    Ok(out)
}

fn strip_trailing_cr(s: &str) -> &str {
    s.strip_suffix('\r').unwrap_or(s)
}

/// One line of a file being patched: its text without the line ending, the
/// original line ending (`"\r\n"`, `"\n"`, or `""` for a final line with no
/// trailing newline), for byte-preserving splice on context lines.
struct FileLine {
    text: String,
    eol: String,
}

fn split_lines_with_eol(text: &str) -> Vec<FileLine> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        match rest.find('\n') {
            Some(i) => {
                let (line, eol) = if i > 0 && rest.as_bytes()[i - 1] == b'\r' { (&rest[..i - 1], "\r\n") } else { (&rest[..i], "\n") };
                out.push(FileLine { text: line.to_string(), eol: eol.to_string() });
                rest = &rest[i + 1..];
            }
            None => {
                out.push(FileLine { text: rest.to_string(), eol: String::new() });
                break;
            }
        }
    }
    out
}

/// Apply update hunks in order to `original`. Each hunk's old block (context +
/// removed lines) is searched starting at the cursor (optionally at an `@@`
/// anchor); the new block (context + added lines) replaces it.
///
/// Line matching normalizes line endings: target lines and patch lines are
/// compared with any trailing `\r` stripped (CRLF files match LF patch text).
/// Context lines keep their original bytes/EOL; added lines use the file's
/// dominant newline style (`detect_eol`), so a CRLF file stays CRLF and an LF
/// file stays LF. A missing trailing newline is preserved.
pub fn apply_hunks(original: &str, hunks: &[Hunk]) -> Result<String, String> {
    let file_eol = detect_eol(original).as_str();
    let ended = original.ends_with('\n');
    let mut lines = split_lines_with_eol(original);
    let mut cursor = 0usize;
    for (hi, h) in hunks.iter().enumerate() {
        let old_block: Vec<&str> = h
            .lines
            .iter()
            .filter_map(|l| match l {
                PatchLine::Context(s) | PatchLine::Remove(s) => Some(strip_trailing_cr(s)),
                PatchLine::Add(_) => None,
            })
            .collect();
        let new_block: Vec<String> = h
            .lines
            .iter()
            .filter_map(|l| match l {
                PatchLine::Context(s) | PatchLine::Add(s) => Some(strip_trailing_cr(s).to_string()),
                PatchLine::Remove(_) => None,
            })
            .collect();
        if old_block.is_empty() {
            return Err(format!("hunk {}: needs at least one context or `-` line to locate the change", hi + 1));
        }
        if old_block.len() == new_block.len() && old_block.iter().zip(&new_block).all(|(a, b)| *a == b.as_str()) {
            return Err(format!("hunk {}: makes no change", hi + 1));
        }
        let mut search_from = cursor.min(lines.len());
        if let Some(anchor) = &h.anchor {
            let a = anchor.trim();
            if !a.is_empty() {
                match (search_from..lines.len()).find(|&i| lines[i].text.trim() == a) {
                    Some(i) => search_from = i,
                    None => return Err(format!("hunk {}: anchor `{a}` not found at or after line {}", hi + 1, search_from + 1)),
                }
            }
        }
        let matches = |window: &[FileLine]| window.iter().zip(&old_block).all(|(a, b)| a.text.as_str() == *b);
        let found = lines[search_from..].windows(old_block.len()).position(matches);
        let Some(pos) = found.map(|i| search_from + i) else {
            return Err(format!(
                "hunk {}: context/removed lines not found at or after line {} (the file may have changed; read it again)",
                hi + 1,
                search_from + 1
            ));
        };
        let n = old_block.len();
        // Build the replacement lines: context lines keep the matched original
        // line's EOL (byte-preserving); added lines get the file's EOL.
        let mut replacement: Vec<FileLine> = Vec::with_capacity(new_block.len());
        let mut old_idx = 0usize;
        for line in &h.lines {
            match line {
                PatchLine::Context(_) => {
                    let src = &lines[pos + old_idx];
                    replacement.push(FileLine { text: src.text.clone(), eol: src.eol.clone() });
                    old_idx += 1;
                }
                PatchLine::Remove(_) => {
                    old_idx += 1;
                }
                PatchLine::Add(s) => {
                    replacement.push(FileLine { text: strip_trailing_cr(s).to_string(), eol: file_eol.to_string() });
                }
            }
        }
        lines.splice(pos..pos + n, replacement);
        cursor = pos + new_block.len();
    }
    let last = lines.len().saturating_sub(1);
    let mut out = String::with_capacity(original.len() + 64);
    for (i, line) in lines.iter().enumerate() {
        out.push_str(&line.text);
        if i == last && !ended {
            // Preserve "no trailing newline at EOF".
            continue;
        }
        if line.eol.is_empty() {
            out.push_str(file_eol);
        } else {
            out.push_str(&line.eol);
        }
    }
    Ok(out)
}

enum Action {
    Write {
        path: PathBuf,
        content: Vec<u8>,
        /// Previous content when the file already existed (for rollback).
        previous: Option<Vec<u8>>,
        /// The file that moves here. Its permissions come along.
        from: Option<PathBuf>,
    },
    Delete {
        path: PathBuf,
        old: Vec<u8>,
    },
}

enum Undo<'a> {
    Remove(&'a Path),
    Restore { path: &'a Path, old: &'a [u8], permissions: std::fs::Permissions },
}

fn rollback(applied: Vec<Undo<'_>>) -> Vec<String> {
    let mut failures = Vec::new();
    for undo in applied.into_iter().rev() {
        let (path, result) = match undo {
            Undo::Remove(path) => (path, std::fs::remove_file(path)),
            Undo::Restore { path, old, permissions } => {
                let restore = std::fs::write(path, old).and_then(|()| std::fs::set_permissions(path, permissions));
                (path, restore)
            }
        };
        if let Err(e) = result {
            failures.push(format!("{}: {e}", path.display()));
        }
    }
    failures
}

fn apply_one<'a>(action: &'a Action, applied: &mut Vec<Undo<'a>>) -> std::io::Result<()> {
    use std::io::Write;

    match action {
        Action::Write { path, content, previous, from } => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // Queue undo only once the file has actually been created or
            // truncated, and before writing bytes that may only partly land.
            let mut file = match previous {
                Some(old) => {
                    let permissions = std::fs::metadata(path)?.permissions();
                    let file = std::fs::OpenOptions::new().write(true).truncate(true).open(path)?;
                    applied.push(Undo::Restore { path, old, permissions });
                    file
                }
                None => {
                    let file = std::fs::File::create_new(path)?;
                    applied.push(Undo::Remove(path));
                    if let Some(from) = from {
                        file.set_permissions(std::fs::metadata(from)?.permissions())?;
                    }
                    file
                }
            };
            file.write_all(content)
        }
        Action::Delete { path, old } => {
            let permissions = std::fs::metadata(path)?.permissions();
            std::fs::remove_file(path)?;
            applied.push(Undo::Restore { path, old, permissions });
            Ok(())
        }
    }
}

fn apply_actions(actions: &[Action]) -> Result<(), String> {
    let mut applied = Vec::with_capacity(actions.len());
    for action in actions {
        if let Err(e) = apply_one(action, &mut applied) {
            let (verb, path) = match action {
                Action::Write { path, .. } => ("write", path),
                Action::Delete { path, .. } => ("delete", path),
            };
            let errors = rollback(applied);
            let status = if errors.is_empty() { "file changes rolled back".to_string() } else { format!("rollback incomplete: {}", errors.join("; ")) };
            return Err(format!("apply_patch: {verb} failed for {}: {e} ({status})", path.display()));
        }
    }
    Ok(())
}

/// Lexically collapsed key for duplicate-target detection so `a.txt` and
/// `x/../a.txt` (or `./a.txt`) are recognised as the same file.
fn patch_path_key(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn plan_and_apply(call_id: &str, ops: &[FileOp], ctx: &ToolCtx) -> Result<(String, Vec<String>, Vec<PreImage>), String> {
    let store = ArtifactStore::new(&ctx.artifact_dir);
    let mut actions: Vec<Action> = Vec::new();
    let mut preview_lines: Vec<String> = Vec::new();
    let mut changed: Vec<String> = Vec::new();
    // One pre-image entry per path in `changed` (same order): existing files
    // carry the artifact handle of their content before the patch; created
    // paths (Add File, Move destination) carry `handle: None, existed: false`.
    let mut pre_images: Vec<PreImage> = Vec::new();

    // Resolve every path the patch touches up front (including move
    // destinations) and reject duplicate targets before any file is read, so
    // all workspace locks can be taken in one sorted batch below.
    let mut touched: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for op in ops {
        let (path, move_to) = match op {
            FileOp::Add { path, .. } | FileOp::Delete { path } => (path, None),
            FileOp::Update { path, move_to, .. } => (path, move_to.as_deref()),
        };
        let pb = ctx.resolve(path);
        if !seen.insert(patch_path_key(&pb)) {
            return Err(format!("apply_patch: `{path}` is touched more than once in the patch"));
        }
        touched.push(pb.clone());
        if let Some(m) = move_to {
            let dest = ctx.resolve(m);
            if patch_path_key(&dest) == patch_path_key(&pb) {
                return Err(format!("apply_patch: Move to `{m}` is the same as the source path"));
            }
            if !seen.insert(patch_path_key(&dest)) {
                return Err(format!("apply_patch: `{m}` is touched more than once in the patch"));
            }
            touched.push(dest);
        }
    }

    for key in &seen {
        if let Some(parent) = key.ancestors().skip(1).find(|p| seen.contains(*p)) {
            return Err(format!("apply_patch: file target `{}` is also a parent of `{}`", parent.display(), key.display()));
        }
    }

    // Refuse symlink traversal for every target before taking locks, claims or
    // writing anything. This includes dangling final links that `exists()`
    // reports as absent.
    for p in &touched {
        ctx.reject_unsafe_write_path(p)?;
    }

    // Cross-process workspace locks for ALL touched paths, acquired before any
    // file is read or hunk validated and held through the write phase,
    // rollback and ledger updates (sorted internally to prevent deadlocks).
    let _locks = ctx.lock_for_change(&touched, "apply_patch", call_id)?;

    {
        let mut ledger = ctx.ledger.lock().map_err(|_| "internal ledger error".to_string())?;
        for op in ops {
            match op {
                FileOp::Add { path, lines } => {
                    let pb = ctx.resolve(path);
                    if pb.exists() {
                        return Err(format!("apply_patch: Add File `{path}`: file already exists (use Update File, or Delete File + Add File)"));
                    }
                    let mut content = lines.join("\n");
                    if !lines.is_empty() {
                        content.push('\n');
                    }
                    actions.push(Action::Write { path: pb.clone(), content: content.into_bytes(), previous: None, from: None });
                    changed.push(path.clone());
                    pre_images.push(PreImage { path: path.clone(), handle: None, existed: false });
                    preview_lines.push(format!("A {path} (+{} lines)", lines.len()));
                }
                FileOp::Delete { path } => {
                    let pb = ctx.resolve(path);
                    let old = std::fs::read(&pb).map_err(|e| format!("apply_patch: Delete File `{path}`: cannot read file: {e}"))?;
                    let fp = FileFingerprint::from_bytes(&pb, &old);
                    let d = ledger.decide_write(&pb, &fp, call_id);
                    if !d.is_ok() {
                        return Err(d.message(path, "apply_patch"));
                    }
                    let handle = store.save_for_path(&old, &pb).map_err(|e| format!("apply_patch: save pre-image: {e}"))?;
                    ledger.note_snapshot(&pb, &handle);
                    actions.push(Action::Delete { path: pb.clone(), old });
                    changed.push(path.clone());
                    preview_lines.push(format!("D {path} (pre-image: {handle}; revert(path=\"{path}\", handle=\"{handle}\"))"));
                    pre_images.push(PreImage { path: path.clone(), handle: Some(handle), existed: true });
                }
                FileOp::Update { path, move_to, hunks } => {
                    let pb = ctx.resolve(path);
                    let old =
                        TextFile::read(&pb, ledger.named_encoding(&pb)).map_err(|e| format!("apply_patch: Update File `{path}`: cannot read file: {e}"))?;
                    let fp = FileFingerprint::from_bytes(&pb, &old.bytes);
                    let d = ledger.decide_write(&pb, &fp, call_id);
                    if !d.is_ok() {
                        return Err(d.message(path, "apply_patch"));
                    }
                    let (new_content, new_bytes) = if hunks.is_empty() {
                        (old.text.clone(), old.bytes.clone())
                    } else {
                        apply_hunks(&old.text, hunks)
                            .and_then(|text| old.with_text(&text).map(|bytes| (text, bytes)).map_err(|e| e.to_string()))
                            .map_err(|e| format!("apply_patch: Update File `{path}`: {e}"))?
                    };
                    let removed = hunks.iter().flat_map(|h| h.lines.iter()).filter(|l| matches!(l, PatchLine::Remove(_))).count();
                    let added = hunks.iter().flat_map(|h| h.lines.iter()).filter(|l| matches!(l, PatchLine::Add(_))).count();
                    let handle = store.save_for_path(&old.bytes, &pb).map_err(|e| format!("apply_patch: save pre-image: {e}"))?;
                    ledger.note_snapshot(&pb, &handle);
                    if let Some(m) = move_to {
                        let dest = ctx.resolve(m);
                        if dest.exists() {
                            return Err(format!("apply_patch: Move to `{m}`: destination already exists"));
                        }
                        actions.push(Action::Write { path: dest.clone(), content: new_bytes, previous: None, from: Some(pb.clone()) });
                        actions.push(Action::Delete { path: pb.clone(), old: old.bytes });
                        changed.push(path.clone());
                        changed.push(m.clone());
                        preview_lines.push(format!(
                            "M {path} -> {m} (-{removed} +{added}) (pre-image of {path}: {handle}; revert(path=\"{path}\", handle=\"{handle}\"))"
                        ));
                        // Source existed before the move and has a pre-image;
                        // the destination did not exist (Move refuses existing
                        // targets), mirroring the two `changed_paths` entries.
                        pre_images.push(PreImage { path: path.clone(), handle: Some(handle), existed: true });
                        pre_images.push(PreImage { path: m.clone(), handle: None, existed: false });
                    } else {
                        actions.push(Action::Write { path: pb.clone(), content: new_bytes, previous: Some(old.bytes), from: None });
                        changed.push(path.clone());
                        preview_lines.push(format!("M {path} (-{removed} +{added}) (pre-image: {handle}; revert(path=\"{path}\", handle=\"{handle}\"))"));
                        pre_images.push(PreImage { path: path.clone(), handle: Some(handle), existed: true });
                    }
                    if !hunks.is_empty() {
                        let mut diff = make_diff(&old.text, &new_content);
                        if diff.chars().count() > MAX_DIFF_CHARS_PER_FILE {
                            diff = diff.chars().take(MAX_DIFF_CHARS_PER_FILE).collect::<String>() + "\n...[diff truncated]";
                        }
                        preview_lines.push(diff);
                    }
                }
            }
        }
    }

    // Claim every touched path up front; roll back claims on conflict.
    {
        let mut ledger = ctx.ledger.lock().map_err(|_| "internal ledger error".to_string())?;
        let mut claimed: Vec<PathBuf> = Vec::new();
        for p in &touched {
            if let Err(d) = ledger.claim(p, call_id) {
                for c in &claimed {
                    ledger.release(c, call_id);
                }
                return Err(d.message(&p.to_string_lossy(), "apply_patch"));
            }
            claimed.push(p.clone());
        }
    }

    let created = actions.iter().filter_map(|action| match action {
        Action::Write { path, previous: None, from, .. } => Some((path, from.as_ref().and_then(|from| ctx.named_encoding(from)))),
        _ => None,
    });
    let new_files: Vec<(&PathBuf, Option<Encoding>)> = created.collect();
    let result = apply_actions(&actions);
    if let Ok(mut ledger) = ctx.ledger.lock() {
        for p in &touched {
            ledger.release(p, call_id);
            if result.is_ok() {
                ledger.record_written(p, FileFingerprint::read(p));
            }
        }
        for (path, encoding) in new_files.into_iter().filter(|_| result.is_ok()) {
            match encoding {
                Some(encoding) => ledger.name_encoding(path, encoding),
                None => ledger.forget_encoding(path),
            }
        }
    }
    result?;
    let mut preview = format!("apply_patch: {} file(s) changed\n", ops.len());
    preview.push_str(&preview_lines.join("\n"));
    if preview.chars().count() > MAX_TOTAL_PREVIEW_CHARS {
        preview = preview.chars().take(MAX_TOTAL_PREVIEW_CHARS).collect::<String>() + "\n...[preview truncated]";
    }
    Ok((preview, changed, pre_images))
}

pub struct ApplyPatchTool;

#[async_trait]
impl Tool for ApplyPatchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "apply_patch".into(),
            description: "Apply a multi-file patch atomically (all files are validated before anything is written; failures roll back). Format: `*** Begin Patch` … `*** End Patch` with sections `*** Add File: <path>` (lines prefixed `+`), `*** Update File: <path>` (optional `*** Move to: <path>`; hunks start with `@@ <anchor>`; lines prefixed ` ` context, `-` remove, `+` add), `*** Delete File: <path>`. Existing files you update/move/delete must be fully read first (read-before-edit). Returns per-file pre-image handles for `revert`.".into(),
            schema: schema_object(
                json!({
                    "patch": {"type": "string", "description": "V4A-style patch text"}
                }),
                &["patch"],
            ),
            read_only: false,
            parallel_safe: false,
            irreversible: true,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let started = std::time::Instant::now();
        let Some(patch) = arg_str(&call.arguments, "patch") else {
            return missing_arg_error(&call.id, "apply_patch", "patch");
        };
        let ops = match parse_patch(&patch) {
            Ok(o) => o,
            Err(e) => return ToolResult::error(&call.id, format!("apply_patch: {e}")),
        };
        let call_id = call.id.clone();
        let task_id = call_id.clone();
        let ctx_owned = ctx.clone();
        let applied = tokio::task::spawn_blocking(move || plan_and_apply(&call_id, &ops, &ctx_owned)).await;
        let mut r = match applied {
            Ok(Ok((preview, changed, pre_images))) => {
                let mut r = ToolResult::ok(&call.id, preview);
                r.changed_paths = changed;
                r.pre_images = pre_images;
                r
            }
            Ok(Err(e)) => ToolResult::error(&call.id, e),
            Err(e) => ToolResult::error(&task_id, format!("apply_patch task failed: {e}")),
        };
        r.duration_ms = started.elapsed().as_millis() as u64;
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read::ReadTool;

    fn ws(name: &str) -> (ToolCtx, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tea_patch_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (ToolCtx::new(&dir, dir.join("artifacts")), dir)
    }

    async fn read(ctx: &ToolCtx, id: &str, path: &str) {
        let call = ToolCall { id: id.into(), name: "read".into(), arguments: json!({"path": path}) };
        let r = ReadTool.execute(&call, ctx).await;
        assert_ne!(r.status, tea_protocol::ToolStatus::Error, "read failed: {}", r.preview);
    }

    fn patch_call(id: &str, patch: &str) -> ToolCall {
        ToolCall { id: id.into(), name: "apply_patch".into(), arguments: json!({ "patch": patch }) }
    }

    #[test]
    fn parses_add_update_move_delete_and_rejects_malformed() {
        let ops = parse_patch(
            "*** Begin Patch\n*** Add File: a.txt\n+one\n+\n+three\n*** Update File: b.txt\n@@ ctx\n ctx\n-old\n+new\n*** Update File: c.txt\n*** Move to: d.txt\n@@\n-x\n+y\n*** Delete File: e.txt\n*** End Patch",
        )
        .unwrap();
        assert_eq!(ops.len(), 4);
        assert_eq!(ops[0], FileOp::Add { path: "a.txt".into(), lines: vec!["one".into(), "".into(), "three".into()] });
        assert!(
            matches!(&ops[1], FileOp::Update { path, move_to: None, hunks } if path == "b.txt" && hunks[0].anchor.as_deref() == Some("ctx") && hunks[0].lines.len() == 3)
        );
        assert!(matches!(&ops[2], FileOp::Update { path, move_to: Some(m), .. } if path == "c.txt" && m == "d.txt"));
        assert_eq!(ops[3], FileOp::Delete { path: "e.txt".into() });
        assert_eq!(patch_paths("*** Begin Patch\n*** Update File: c.txt\n*** Move to: d.txt\n*** End Patch").unwrap(), vec!["c.txt", "d.txt"]);

        for (bad, needle) in [
            ("", "empty patch"),
            ("Update File: a\n*** End Patch", "Begin Patch"),
            ("*** Begin Patch\n*** Add File: a\n+x\n", "End Patch"),
            ("*** Begin Patch\n*** Add File: a\nnot plus\n*** End Patch", "must start with `+`"),
            ("*** Begin Patch\n*** Update File: a\n*** End Patch", "no changes"),
            ("*** Begin Patch\n*** Move to: b\n*** End Patch", "must directly follow"),
            ("*** Begin Patch\n*** Frobnitz: a\n*** End Patch", "unknown patch directive"),
            ("*** Begin Patch\n*** Add File: a\n+x\n*** Delete File: a\n*** End Patch", "duplicate path"),
            ("*** Begin Patch\n*** End Patch", "no file operations"),
        ] {
            let err = parse_patch(bad).expect_err(bad);
            assert!(err.contains(needle), "{bad:?} -> {err}");
        }
    }

    #[test]
    fn hunks_apply_in_order_with_anchor_context_inserts_and_trailing_newline() {
        let original = "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n";
        let hunks = vec![
            Hunk {
                anchor: Some("fn a() {}".into()),
                lines: vec![PatchLine::Context("fn a() {}".into()), PatchLine::Remove("fn b() {}".into()), PatchLine::Add("fn b() { 2 }".into())],
            },
            Hunk {
                anchor: Some("fn c() {}".into()),
                lines: vec![PatchLine::Context("fn c() {}".into()), PatchLine::Add("fn c2() {}".into()), PatchLine::Context("fn d() {}".into())],
            },
        ];
        let out = apply_hunks(original, &hunks).unwrap();
        assert_eq!(out, "fn a() {}\nfn b() { 2 }\nfn c() {}\nfn c2() {}\nfn d() {}\n");
        // No trailing newline is preserved.
        let out2 = apply_hunks("a\nb", &[Hunk { anchor: None, lines: vec![PatchLine::Remove("b".into()), PatchLine::Add("c".into())] }]).unwrap();
        assert_eq!(out2, "a\nc");
        // Mismatch / missing anchor / no-op errors.
        let e = apply_hunks("x\ny\n", &[Hunk { anchor: None, lines: vec![PatchLine::Remove("zzz".into()), PatchLine::Add("a".into())] }]).unwrap_err();
        assert!(e.contains("not found"), "{e}");
        let e =
            apply_hunks("x\ny\n", &[Hunk { anchor: Some("nope".into()), lines: vec![PatchLine::Remove("y".into()), PatchLine::Add("a".into())] }]).unwrap_err();
        assert!(e.contains("anchor"), "{e}");
        let e = apply_hunks("x\ny\n", &[Hunk { anchor: None, lines: vec![PatchLine::Context("x".into())] }]).unwrap_err();
        assert!(e.contains("makes no change"), "{e}");
        let e = apply_hunks("x\n", &[Hunk { anchor: None, lines: vec![PatchLine::Add("a".into())] }]).unwrap_err();
        assert!(e.contains("context"), "{e}");
    }

    #[tokio::test]
    async fn applies_multi_file_patch_and_reports_changed_paths() {
        let (ctx, root) = ws("ok");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n").unwrap();
        std::fs::write(root.join("old.txt"), "move me\n").unwrap();
        std::fs::write(root.join("obsolete.txt"), "bye\n").unwrap();
        read(&ctx, "r1", "src/lib.rs").await;
        read(&ctx, "r2", "old.txt").await;
        read(&ctx, "r3", "obsolete.txt").await;

        let patch = "*** Begin Patch\n\
*** Add File: src/new.rs\n\
+pub fn hello() {}\n\
+pub fn bye() {}\n\
+pub fn end() {}\n\
*** Update File: src/lib.rs\n\
@@ fn a() {}\n\
 fn a() {}\n\
-fn b() {}\n\
+fn b() { 2 }\n\
@@ fn c() {}\n\
 fn c() {}\n\
-fn d() {}\n\
+fn d() { 4 }\n\
*** Update File: old.txt\n\
*** Move to: moved/new.txt\n\
@@\n\
-move me\n\
+move me now\n\
*** Delete File: obsolete.txt\n\
*** End Patch";
        let r = ApplyPatchTool.execute(&patch_call("p1", patch), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(r.changed_paths, vec!["src/new.rs", "src/lib.rs", "old.txt", "moved/new.txt", "obsolete.txt"]);
        // One pre-image per path in changed_paths (same order): created paths
        // (Add File, Move destination) have no handle and existed=false;
        // existing files carry the handle of their content before the patch.
        let pre_paths: Vec<&str> = r.pre_images.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(pre_paths, vec!["src/new.rs", "src/lib.rs", "old.txt", "moved/new.txt", "obsolete.txt"]);
        assert_eq!(r.pre_images.iter().map(|p| p.existed).collect::<Vec<_>>(), vec![false, true, true, false, true]);
        assert!(r.pre_images[0].handle.is_none() && r.pre_images[3].handle.is_none());
        for i in [1usize, 2, 4] {
            assert!(r.pre_images[i].handle.as_deref().is_some_and(|h| h.starts_with("art_")), "missing pre-image handle at {i}");
        }
        let move_handle = r.pre_images[2].handle.as_deref().unwrap();
        assert_eq!(ArtifactStore::new(&ctx.artifact_dir).load(move_handle).unwrap(), "move me\n");
        assert!(r.preview.contains("A src/new.rs (+3 lines)"), "{}", r.preview);
        assert!(r.preview.contains("M src/lib.rs (-2 +2) (pre-image: art_"), "{}", r.preview);
        assert!(r.preview.contains("M old.txt -> moved/new.txt"), "{}", r.preview);
        assert!(r.preview.contains("D obsolete.txt (pre-image: art_"), "{}", r.preview);
        assert!(r.preview.contains("fn b() { 2 }"), "diff must show the change: {}", r.preview);

        assert_eq!(std::fs::read_to_string(root.join("src/new.rs")).unwrap(), "pub fn hello() {}\npub fn bye() {}\npub fn end() {}\n");
        let lib = std::fs::read_to_string(root.join("src/lib.rs")).unwrap();
        assert_eq!(lib, "fn a() {}\nfn b() { 2 }\nfn c() {}\nfn d() { 4 }\n");
        assert!(!root.join("old.txt").exists());
        assert_eq!(std::fs::read_to_string(root.join("moved/new.txt")).unwrap(), "move me now\n");
        assert!(!root.join("obsolete.txt").exists());

        // Pre-image handle from the preview restores the original file via revert.
        let handle = r.preview.split("M src/lib.rs (-2 +2) (pre-image: ").nth(1).and_then(|s| s.split(';').next()).expect("pre-image handle").to_string();
        let rev = crate::revert::RevertTool
            .execute(&ToolCall { id: "rv".into(), name: "revert".into(), arguments: json!({"path": "src/lib.rs", "handle": handle}) }, &ctx)
            .await;
        assert_eq!(rev.status, tea_protocol::ToolStatus::Ok, "{}", rev.preview);
        assert_eq!(std::fs::read_to_string(root.join("src/lib.rs")).unwrap(), "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n");
        // After the patch the written files are recorded as read, so a follow-up
        // Update works without re-reading.
        let r2 = ApplyPatchTool
            .execute(
                &patch_call("p2", "*** Begin Patch\n*** Update File: src/new.rs\n@@\n pub fn hello() {}\n pub fn bye() {}\n-pub fn end() {}\n+pub fn end2() {}\n*** End Patch"),
                &ctx,
            )
            .await;
        assert_eq!(r2.status, tea_protocol::ToolStatus::Ok, "{}", r2.preview);
        assert_eq!(std::fs::read_to_string(root.join("src/new.rs")).unwrap(), "pub fn hello() {}\npub fn bye() {}\npub fn end2() {}\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn reports_pre_images_for_add_and_update() {
        let (ctx, root) = ws("preimages");
        std::fs::write(root.join("lib.rs"), "one\ntwo\n").unwrap();
        read(&ctx, "r1", "lib.rs").await;

        let patch = "*** Begin Patch\n*** Add File: new.rs\n+pub fn new() {}\n*** Update File: lib.rs\n@@\n-one\n+ONE\n*** End Patch";
        let r = ApplyPatchTool.execute(&patch_call("p1", patch), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(r.pre_images.len(), 2, "{:?}", r.pre_images);
        let add = &r.pre_images[0];
        assert_eq!(add.path, "new.rs");
        assert!(add.handle.is_none());
        assert!(!add.existed);
        let update = &r.pre_images[1];
        assert_eq!(update.path, "lib.rs");
        assert!(update.existed);
        let handle = update.handle.clone().expect("update must report a pre-image handle");
        let saved = ArtifactStore::new(&ctx.artifact_dir).load(&handle).unwrap();
        assert_eq!(saved, "one\ntwo\n");
        assert_eq!(std::fs::read_to_string(root.join("lib.rs")).unwrap(), "ONE\ntwo\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn rejects_parent_child_file_targets_before_writing() {
        let (ctx, root) = ws("conflicting_paths");
        std::fs::write(root.join("build"), "original").unwrap();
        read(&ctx, "r1", "build").await;
        for (a, b) in [("result", "result/log"), ("result/log", "result")] {
            let patch = format!("*** Begin Patch\n*** Delete File: build\n*** Add File: {a}\n+summary\n*** Add File: {b}\n+log\n*** End Patch");
            let r = ApplyPatchTool.execute(&patch_call("p", &patch), &ctx).await;
            assert_eq!(r.status, tea_protocol::ToolStatus::Error);
            assert!(r.preview.contains("parent"), "{}", r.preview);
            assert_eq!(std::fs::read_to_string(root.join("build")).unwrap(), "original");
            assert!(!root.join("result").exists());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn failed_write_after_delete_restores_executable_bit_and_data() {
        use std::os::unix::fs::PermissionsExt;
        let (_, root) = ws("rollback_mode");
        let build = root.join("build");
        std::fs::write(&build, "original").unwrap();
        std::fs::set_permissions(&build, std::fs::Permissions::from_mode(0o751)).unwrap();
        let blocker = root.join("blocker");
        std::fs::write(&blocker, "existing file").unwrap();
        let result = apply_actions(&[
            Action::Delete { path: build.clone(), old: "original".into() },
            Action::Write { path: blocker.join("log"), content: "test".into(), previous: None, from: None },
        ]);
        assert!(result.unwrap_err().contains("rolled back"));
        assert_eq!(std::fs::read_to_string(&build).unwrap(), "original");
        assert_eq!(std::fs::metadata(build).unwrap().permissions().mode() & 0o777, 0o751);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incomplete_rollback_reports_path_and_continues_restoring() {
        let (_, root) = ws("rollback_errors");
        let created = root.join("created");
        let blocked = root.join("blocked");
        std::fs::write(&created, "created").unwrap();
        std::fs::create_dir(&blocked).unwrap();
        let permissions = std::fs::metadata(&created).unwrap().permissions();
        let failures = rollback(vec![Undo::Remove(&created), Undo::Restore { path: &blocked, old: b"original", permissions }]);
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("blocked"));
        assert!(!created.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn rejects_unread_mismatched_existing_and_duplicate_before_any_write() {
        let (ctx, root) = ws("errs");
        std::fs::write(root.join("unread.txt"), "a\n").unwrap();
        std::fs::write(root.join("exists.txt"), "keep\n").unwrap();
        std::fs::write(root.join("ok.txt"), "one\ntwo\n").unwrap();
        read(&ctx, "r1", "ok.txt").await;

        // Unread existing file in a patch that also adds a file: nothing is written.
        let patch = "*** Begin Patch\n*** Add File: should_not_exist.txt\n+fresh\n*** Update File: unread.txt\n@@\n-a\n+b\n*** End Patch";
        let r = ApplyPatchTool.execute(&patch_call("p1", patch), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.contains("read-before-edit"), "{}", r.preview);
        assert!(!root.join("should_not_exist.txt").exists(), "planning failure must not write earlier ops");
        assert_eq!(std::fs::read_to_string(root.join("unread.txt")).unwrap(), "a\n");

        // Add over an existing file is refused.
        let r = ApplyPatchTool.execute(&patch_call("p2", "*** Begin Patch\n*** Add File: exists.txt\n+clobber\n*** End Patch"), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.contains("already exists"), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(root.join("exists.txt")).unwrap(), "keep\n");

        // Hunk mismatch leaves the file untouched.
        let r = ApplyPatchTool.execute(&patch_call("p3", "*** Begin Patch\n*** Update File: ok.txt\n@@\n-nope\n+TWO\n*** End Patch"), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.contains("not found") || r.preview.contains("anchor"), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(root.join("ok.txt")).unwrap(), "one\ntwo\n");

        // Duplicate update of the same file in one patch is refused.
        let r = ApplyPatchTool
            .execute(&patch_call("p4", "*** Begin Patch\n*** Update File: ok.txt\n@@\n-one\n+1\n*** Update File: ok.txt\n@@\n-two\n+2\n*** End Patch"), &ctx)
            .await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Error);
        assert!(r.preview.contains("duplicate path"), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(root.join("ok.txt")).unwrap(), "one\ntwo\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn apply_patch_waits_for_workspace_locks_on_all_targets() {
        let (ctx, root) = ws("lockwait");
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        std::fs::write(root.join("b.txt"), "b\n").unwrap();
        read(&ctx, "r1", "a.txt").await;
        read(&ctx, "r2", "b.txt").await;

        // Another agent holds the lock on b.txt while the patch touches a.txt and b.txt.
        let guard = crate::lock::acquire_workspace_lock(&ctx.cwd, &root.join("b.txt"), "other-agent:7", "edit", std::time::Duration::from_secs(2)).unwrap();
        let ctx2 = ctx.clone();
        let call = patch_call("p1", "*** Begin Patch\n*** Update File: a.txt\n@@\n-a\n+A\n*** Update File: b.txt\n@@\n-b\n+B\n*** End Patch");
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
            rt.block_on(ApplyPatchTool.execute(&call, &ctx2))
        });
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "a\n", "no target may be written while any lock is still held");
        assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "b\n");
        drop(guard);
        let r = handle.join().unwrap();
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "A\n");
        assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "B\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn crlf_file_patch_multiline_hunk_succeeds_and_stays_crlf() {
        let (ctx, root) = ws("crlf");
        let original = "line one\r\nline two\r\nline three\r\nline four\r\n";
        std::fs::write(root.join("win.txt"), original).unwrap();
        read(&ctx, "r1", "win.txt").await;

        // LF patch text (what the model writes) against a CRLF file, with
        // multi-line context and an added line.
        let patch = "*** Begin Patch\n\
*** Update File: win.txt\n\
@@ line two\n\
 line two\n\
-line three\n\
+line 3\n\
+line 3b\n\
 line four\n\
*** Add File: fresh.txt\n\
+new line\n\
*** End Patch";
        let r = ApplyPatchTool.execute(&patch_call("p1", patch), &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        assert_eq!(std::fs::read_to_string(root.join("win.txt")).unwrap(), "line one\r\nline two\r\nline 3\r\nline 3b\r\nline four\r\n");
        // New files created by a patch use LF.
        assert_eq!(std::fs::read_to_string(root.join("fresh.txt")).unwrap(), "new line\n");
        // Pre-image keeps the original CRLF bytes and revert restores them.
        let handle = r.preview.split("(pre-image: ").nth(1).and_then(|s| s.split(';').next()).expect("pre-image handle").to_string();
        let saved = ArtifactStore::new(&ctx.artifact_dir).load(&handle).unwrap();
        assert_eq!(saved, original);
        let rev = crate::revert::RevertTool
            .execute(&ToolCall { id: "rv".into(), name: "revert".into(), arguments: json!({"path": "win.txt", "handle": handle}) }, &ctx)
            .await;
        assert_eq!(rev.status, tea_protocol::ToolStatus::Ok, "{}", rev.preview);
        assert_eq!(std::fs::read_to_string(root.join("win.txt")).unwrap(), original);

        // A patch that itself uses CRLF line endings (e.g. saved on Windows)
        // applies to the CRLF file as well; context stays CRLF, added lines CRLF.
        let crlf_patch = "*** Begin Patch\r\n\
*** Update File: win.txt\r\n\
@@ line three\r\n\
 line three\r\n\
-line four\r\n\
+line four v2\r\n\
*** End Patch\r\n";
        let r2 = ApplyPatchTool.execute(&patch_call("p2", crlf_patch), &ctx).await;
        assert_eq!(r2.status, tea_protocol::ToolStatus::Ok, "{}", r2.preview);
        assert_eq!(std::fs::read_to_string(root.join("win.txt")).unwrap(), "line one\r\nline two\r\nline three\r\nline four v2\r\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_hunks_preserves_crlf_no_trailing_newline_and_lf() {
        // CRLF stays CRLF; added lines get CRLF.
        let out = apply_hunks("a\r\nb\r\nc\r\n", &[Hunk { anchor: None, lines: vec![PatchLine::Context("b".into()), PatchLine::Add("b2".into())] }]).unwrap();
        assert_eq!(out, "a\r\nb\r\nb2\r\nc\r\n");
        // CRLF without trailing newline keeps that property.
        let out = apply_hunks("a\r\nb", &[Hunk { anchor: None, lines: vec![PatchLine::Remove("b".into()), PatchLine::Add("c".into())] }]).unwrap();
        assert_eq!(out, "a\r\nc");
        // LF behavior is unchanged (added lines LF).
        let out = apply_hunks("a\nb\n", &[Hunk { anchor: None, lines: vec![PatchLine::Context("a".into()), PatchLine::Add("a2".into())] }]).unwrap();
        assert_eq!(out, "a\na2\nb\n");
    }

    /// INV-B-01 (apply_patch alias): `a.txt` and `./a.txt` / `x/../a.txt` are
    /// the same file; the duplicate-target guard and the traversal guard must
    /// reject the patch before anything is written.
    #[tokio::test]
    async fn regression_inv_b01_patch_alias_duplicates_and_traversal_rejected() {
        let (ctx, dir) = ws("inv_b01_alias");
        // Same file via `./`: without lexical dedup both Add actions write the
        // same path twice and the second silently overwrites the first.
        let p = "*** Begin Patch\n*** Add File: generated.txt\n+one\n*** Add File: ./generated.txt\n+two\n*** End Patch";
        let r = ApplyPatchTool.execute(&patch_call("c1", p), &ctx).await;
        assert!(r.status.is_error(), "duplicate alias target must be rejected: {}", r.preview);
        assert!(!dir.join("generated.txt").exists(), "nothing may be written for a rejected patch");

        // Existing file + `..` alias of it: must be rejected and left untouched.
        std::fs::write(dir.join("a.txt"), "original\n").unwrap();
        let p = "*** Begin Patch\n*** Add File: a.txt\n+one\n*** Add File: x/../a.txt\n+two\n*** End Patch";
        let r = ApplyPatchTool.execute(&patch_call("c2", p), &ctx).await;
        assert!(r.status.is_error(), "{}", r.preview);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "original\n");
        assert!(!dir.join("x").exists(), "no directory may be created for a rejected patch");

        // Traversal behind a missing component: rejected, nothing written outside.
        // `dir` is `<temp>/tea_patch_test_inv_b01_alias_<pid>`, so
        // `missing/../../<name>` escapes to `<temp>/<name>` (outside the workspace).
        let outside = std::env::temp_dir().join(format!("tea_patch_inv_b01_outside_{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&outside);
        let p = "*** Begin Patch\n*** Add File: missing/../../tea_patch_inv_b01_outside.txt\n+boom\n*** End Patch";
        let r = ApplyPatchTool.execute(&patch_call("c3", p), &ctx).await;
        assert!(r.status.is_error(), "{}", r.preview);
        assert!(r.preview.contains("traversal") || r.preview.contains("escapes") || r.preview.contains("more than once"), "{}", r.preview);
        assert!(!outside.exists(), "traversal target outside the workspace was created: {}", outside.display());
        assert!(!dir.join("missing").exists(), "no intermediate directory may be created for a rejected patch");
        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
