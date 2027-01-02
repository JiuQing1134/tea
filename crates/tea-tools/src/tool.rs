use crate::artifact::ArtifactStore;
use crate::change_gate::ChangeGate;
use crate::jobs::JobRegistry;
use crate::lock::{acquire_workspace_locks, default_lock_timeout, FileLockGuard};
use crate::text_file::Encoding;
use async_trait::async_trait;
use serde_json::{json, Value};
use sha2::Digest;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use tea_protocol::{ToolCall, ToolResult, ToolSpec};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    pub content: String,
    pub status: String,
}

/// Host-provided emitter so tools can write events into the session log
/// (e.g. `subagent/started` / `subagent/ended`).
pub type EventSink = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Shared execution context for tools.
#[derive(Clone)]
pub struct ToolCtx {
    pub cwd: Arc<PathBuf>,
    /// When true (the default, and the only mode for ReadOnly/WorkspaceWrite),
    /// file-mutating tools and glob/grep refuse paths that escape `cwd`.
    /// Set to false by the kernel when the active policy mode is FullAccess:
    /// the policy engine has already allowed the call, so the tool layer must
    /// not enforce a second, independent workspace containment check.
    pub workspace_contained: bool,
    pub artifact_dir: PathBuf,
    pub cancel: CancellationToken,
    /// Whether the running call may still change files.
    pub changes: ChangeGate,
    pub ledger: Arc<Mutex<FileLedger>>,
    pub todos: Arc<Mutex<Vec<TodoItem>>>,
    /// Project-configured verify shell commands (from trusted .tea/config.toml).
    pub verify_commands: Vec<String>,
    /// Session event emitter (set by the kernel for each turn).
    pub events: Option<EventSink>,
    /// Background shell jobs (shared across turns of one session).
    pub jobs: Arc<JobRegistry>,
    /// Nesting depth of the current subagent run (0 = top-level agent).
    pub subagent_depth: u32,
    /// Live DAP debug sessions (shared across turns of one session).
    pub debug: Arc<crate::debug::DapRegistry>,
    /// Model-managed context: read-only view of the current conversation window,
    /// attached by the kernel for each model step (`None` outside the agent loop).
    pub context_state: Option<Arc<Mutex<crate::context::ContextView>>>,
    /// Model-managed context: edits queued by the `context` tool during a step;
    /// the kernel drains and applies them before the next model call.
    pub context_ops: Option<Arc<Mutex<Vec<crate::context::ContextOp>>>>,
    /// Per-tool-step timeout in milliseconds (0 = no limit), taken from the
    /// active `RunConfig`. Tools such as `shell` use it to bound how long a
    /// single foreground call may block before handing the still-running
    /// process to the background job registry.
    pub step_timeout_ms: u64,
    /// Interactive answerer for `ask_user_question` (set by the kernel from a
    /// host-installed `QuestionHandler`; `None` outside an interactive host).
    pub questioner: Option<Arc<dyn crate::question::QuestionHandler>>,
    /// Interactive consent answerer for the Computer Use tools (set by the
    /// kernel from a host-installed `ConsentHandler`; `None` outside an
    /// interactive host, where unapproved apps fail closed).
    pub consent: Option<Arc<dyn crate::consent::ConsentHandler>>,
    /// Optional Tea config directory override for Computer Use
    /// (`cua_config.json`); `None` resolves `tea_config::default_config_dir()`
    /// at call time.
    pub cua_config_dir: Option<PathBuf>,
    /// Member id of the calling Tea agent on the shared Team board
    /// (e.g. `tea:ses_...`). `None` falls back to `tea:local`.
    pub team_member: Option<String>,
    /// Optional Tea home directory override used to locate the Team board
    /// (`None` uses the user's Tea config dir at call time).
    pub team_home: Option<PathBuf>,
    /// Owning session's trace directory (`<session dir>`, where `trace.jsonl`
    /// lives). Filled by the kernel on the per-step `ToolCtx` from the
    /// runner's event log file; `None` when the session log is in-memory.
    pub trace_dir: Option<PathBuf>,
    /// Owning session's id, used with `trace_dir` so delegated subagents
    /// record their model calls into the parent session's trace.
    pub session_id: String,
}

impl ToolCtx {
    pub fn new(cwd: impl Into<PathBuf>, artifact_dir: impl Into<PathBuf>) -> Self {
        Self {
            cwd: Arc::new(cwd.into()),
            workspace_contained: true,
            artifact_dir: artifact_dir.into(),
            cancel: CancellationToken::new(),
            changes: ChangeGate::default(),
            ledger: Arc::new(Mutex::new(FileLedger::default())),
            todos: Arc::new(Mutex::new(Vec::new())),
            verify_commands: Vec::new(),
            events: None,
            jobs: Arc::new(JobRegistry::new()),
            subagent_depth: 0,
            debug: Arc::new(crate::debug::DapRegistry::new()),
            context_state: None,
            context_ops: None,
            step_timeout_ms: 0,
            questioner: None,
            consent: None,
            cua_config_dir: None,
            team_member: None,
            team_home: None,
            trace_dir: None,
            session_id: String::new(),
        }
    }

    /// Config directory used for Computer Use settings: the per-context
    /// override when set, otherwise `tea_config::default_config_dir()`.
    pub fn resolved_cua_config_dir(&self) -> PathBuf {
        self.cua_config_dir.clone().unwrap_or_else(tea_config::default_config_dir)
    }

    pub fn resolve(&self, path: &str) -> PathBuf {
        let p = PathBuf::from(path);
        if p.is_absolute() {
            p
        } else {
            self.cwd.as_ref().join(p)
        }
    }

    /// Lock `paths` against other sessions before a call reads and changes
    /// them. This blocks, and it fails if the call took too long meanwhile.
    pub fn lock_for_change(&self, paths: &[PathBuf], tool: &str, call_id: &str) -> Result<Vec<FileLockGuard>, String> {
        let owner = format!("{}:{call_id}", std::process::id());
        let locks = acquire_workspace_locks(&self.cwd, paths, &owner, tool, default_lock_timeout())?;
        if !self.changes.begin() {
            return Err(format!("{tool}: the call had already timed out, so nothing was changed"));
        }
        Ok(locks)
    }

    /// Keep what `path` holds for an undo, and how to read it. Returns the handle.
    pub fn save_pre_image(&self, content: &[u8], path: &Path) -> Result<String, String> {
        let handle = ArtifactStore::new(&self.artifact_dir).save_for_path(content, path)?;
        if let Ok(mut ledger) = self.ledger.lock() {
            ledger.note_snapshot(path, &handle);
        }
        Ok(handle)
    }

    /// See [`FileLedger::named_encoding`].
    pub fn named_encoding(&self, path: &Path) -> Option<Encoding> {
        self.ledger.lock().ok()?.named_encoding(path)
    }

    /// Validate a write target before any filesystem mutation. File-mutating
    /// tools may only write inside the workspace and may never traverse a
    /// symlink (including a dangling final link, which `exists()` misses).
    ///
    /// When `workspace_contained` is false (FullAccess), containment and
    /// symlink checks are skipped: the policy engine already allowed this
    /// exact path in FullAccess mode.
    pub fn reject_unsafe_write_path(&self, path: &std::path::Path) -> Result<(), String> {
        if !self.workspace_contained {
            return Ok(());
        }
        let rel = path.strip_prefix(self.cwd.as_path()).map_err(|_| format!("path escapes workspace: {}", path.display()))?;
        let mut cur = self.cwd.as_path().to_path_buf();
        for comp in rel.components() {
            match comp {
                std::path::Component::CurDir => {}
                std::path::Component::Normal(part) => {
                    cur.push(part);
                    match std::fs::symlink_metadata(&cur) {
                        Ok(meta) if meta.file_type().is_symlink() => {
                            return Err(format!("refusing to write through symlink: {}", cur.display()));
                        }
                        Ok(_) => {}
                        // A missing prefix must NOT stop the scan: a later
                        // `..` component (e.g. `x/../../outside.txt` with `x`
                        // absent) would otherwise be skipped and created by
                        // `create_dir_all`, turning an outside write into an
                        // "inside" one on Unix. Keep walking lexically so any
                        // traversal component is still rejected below.
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => {
                            return Err(format!("cannot verify write path {}: {e}", cur.display()));
                        }
                    }
                }
                std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                    return Err(format!("path contains a traversal component: {}", path.display()));
                }
            }
        }
        Ok(())
    }
}

/// Version fingerprint for read-before-write checks (D2/D15/D22).
/// Uses size + nanosecond mtime + SHA-256 content digest (hermes pattern).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFingerprint {
    pub exists: bool,
    pub size: u64,
    pub mtime_ns: u128,
    pub sha256: String,
}

impl FileFingerprint {
    pub fn from_bytes(path: &std::path::Path, bytes: &[u8]) -> Self {
        match std::fs::metadata(path) {
            Ok(meta) => {
                let mtime_ns = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
                let mut hasher = sha2::Sha256::new();
                sha2::Digest::update(&mut hasher, bytes);
                let digest = sha2::Digest::finalize(hasher);
                let sha256 = digest.iter().map(|b| format!("{b:02x}")).collect::<String>();
                Self { exists: true, size: bytes.len() as u64, mtime_ns, sha256 }
            }
            Err(_) => Self { exists: false, size: 0, mtime_ns: 0, sha256: String::new() },
        }
    }

    pub fn read(path: &std::path::Path) -> Self {
        match std::fs::read(path) {
            Ok(bytes) => Self::from_bytes(path, &bytes),
            Err(_) => Self { exists: false, size: 0, mtime_ns: 0, sha256: String::new() },
        }
    }

    pub fn short_hash(&self) -> &str {
        let n = self.sha256.len().min(12);
        &self.sha256[..n]
    }
}

#[derive(Debug, Clone)]
struct ReadRecord {
    fp: FileFingerprint,
    /// Every line of this content is known: it was read in full or written by Tea.
    full: bool,
    /// `read` returned the whole text, and it is still part of the conversation.
    shown: bool,
    /// 1-based inclusive line ranges read so far (only meaningful when !full).
    ranges: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerDecision {
    Ok,
    Unseen,
    Partial,
    Changed,
    BlindPatch,
    SiblingWrote,
}

impl LedgerDecision {
    pub fn is_ok(self) -> bool {
        self == LedgerDecision::Ok
    }

    pub fn message(self, path: &str, action: &str) -> String {
        match self {
            LedgerDecision::Ok => String::new(),
            LedgerDecision::Unseen => format!("read-before-edit: read `{path}` before {action} (or create a new file with write if it does not exist)"),
            LedgerDecision::Partial => {
                format!("read-before-edit: `{path}` was only partially read; read the full file or the lines you are changing before {action}")
            }
            LedgerDecision::Changed => format!("read-before-edit: `{path}` changed since last read (content hash differs); read it again before {action}"),
            LedgerDecision::BlindPatch => {
                format!("read-before-edit: cannot verify the target region of `{path}`; read the lines around the change before {action}")
            }
            LedgerDecision::SiblingWrote => format!("file ledger: `{path}` is currently claimed by another writer; wait or choose a different file"),
        }
    }
}

fn encoding_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Read/write ledger: tracks full vs partial reads, content fingerprints and
/// writer claims so edits cannot be applied blindly or over stale/sibling state.
#[derive(Default)]
pub struct FileLedger {
    reads: HashMap<PathBuf, ReadRecord>,
    claims: HashMap<PathBuf, String>,
    encodings: HashMap<PathBuf, Encoding>,
    /// The named encodings of snapshots, by path and handle.
    snapshot_encodings: HashMap<(PathBuf, String), Encoding>,
}

impl FileLedger {
    /// The file at `path` is in `encoding`, whatever it looks like.
    pub fn name_encoding(&mut self, path: &Path, encoding: Encoding) {
        self.encodings.insert(encoding_key(path), encoding);
    }

    /// There is a new file at `path`, which has nothing to do with an earlier one.
    pub fn forget_encoding(&mut self, path: &Path) {
        self.encodings.remove(&encoding_key(path));
    }

    /// The artifact `handle` now holds what is at `path`.
    pub fn note_snapshot(&mut self, path: &Path, handle: &str) {
        let key = (encoding_key(path), handle.to_string());
        match self.encodings.get(&key.0) {
            Some(encoding) => self.snapshot_encodings.insert(key, *encoding),
            None => self.snapshot_encodings.remove(&key),
        };
    }

    /// The encoding that `path` was named to be in when `handle` was taken.
    pub fn snapshot_encoding(&self, path: &Path, handle: &str) -> Option<Encoding> {
        self.snapshot_encodings.get(&(encoding_key(path), handle.to_string())).copied()
    }

    /// `path` holds what is in the artifact `handle` again.
    pub fn snapshot_restored(&mut self, path: &Path, handle: &str) {
        match self.snapshot_encoding(path, handle) {
            Some(encoding) => self.name_encoding(path, encoding),
            None => self.forget_encoding(path),
        }
    }

    pub fn named_encoding(&self, path: &Path) -> Option<Encoding> {
        if self.encodings.is_empty() {
            return None;
        }
        self.encodings.get(&std::fs::canonicalize(path).ok()?).copied()
    }

    /// Every named encoding, by canonical path.
    pub fn named_encodings(&self) -> &HashMap<PathBuf, Encoding> {
        &self.encodings
    }

    pub fn record_read(&mut self, path: &PathBuf, fp: FileFingerprint, full: bool, range: Option<(usize, usize)>) {
        if let Some(rec) = self.reads.get_mut(path) {
            if rec.fp == fp {
                rec.full |= full;
                rec.shown |= full;
                if let Some(r) = range {
                    rec.ranges.push(r);
                }
                return;
            }
        }
        let ranges = range.into_iter().collect();
        self.reads.insert(path.clone(), ReadRecord { fp, full, shown: full, ranges });
    }

    /// Record content that we just wrote: we know its exact new state, so a
    /// subsequent edit does not need an extra read. The model has not seen the
    /// new file as a whole, so its next full read still returns the text.
    pub fn record_written(&mut self, path: &Path, fp: FileFingerprint) {
        self.reads.insert(path.to_path_buf(), ReadRecord { fp, full: true, shown: false, ranges: Vec::new() });
    }

    /// True while the conversation still holds the full text of this very content.
    pub fn is_full_read_unchanged(&self, path: &PathBuf, current: &FileFingerprint) -> bool {
        self.reads.get(path).map(|r| r.shown && r.fp == *current).unwrap_or(false)
    }

    /// Earlier `read` results may no longer be in the conversation (a new turn,
    /// a compaction, a context edit): the next full read returns the text again.
    pub fn forget_shown(&mut self) {
        for rec in self.reads.values_mut() {
            rec.shown = false;
        }
    }

    pub fn decide_write(&self, path: &PathBuf, current: &FileFingerprint, writer: &str) -> LedgerDecision {
        if let Some(owner) = self.claims.get(path) {
            if owner != writer {
                return LedgerDecision::SiblingWrote;
            }
        }
        match self.reads.get(path) {
            None => {
                if current.exists {
                    LedgerDecision::Unseen
                } else {
                    LedgerDecision::Ok
                }
            }
            Some(rec) => {
                if rec.fp != *current {
                    LedgerDecision::Changed
                } else if current.exists && !rec.full {
                    LedgerDecision::Partial
                } else {
                    LedgerDecision::Ok
                }
            }
        }
    }

    pub fn decide_edit(&self, path: &PathBuf, current: &FileFingerprint, start_line: usize, end_line: usize, writer: &str) -> LedgerDecision {
        self.decide_edit_ranges(path, current, &[(start_line, end_line)], writer)
    }

    /// Like [`decide_edit`](Self::decide_edit) but requires EVERY modified
    /// line range (e.g. all `replace_all` occurrences) to lie inside a
    /// recorded read range.
    pub fn decide_edit_ranges(&self, path: &PathBuf, current: &FileFingerprint, ranges: &[(usize, usize)], writer: &str) -> LedgerDecision {
        if let Some(owner) = self.claims.get(path) {
            if owner != writer {
                return LedgerDecision::SiblingWrote;
            }
        }
        let Some(rec) = self.reads.get(path) else {
            return LedgerDecision::Unseen;
        };
        if rec.fp != *current {
            return LedgerDecision::Changed;
        }
        if rec.full {
            return LedgerDecision::Ok;
        }
        if ranges.iter().all(|(start_line, end_line)| rec.ranges.iter().any(|(a, b)| a <= start_line && end_line <= b)) {
            LedgerDecision::Ok
        } else {
            LedgerDecision::Partial
        }
    }

    pub fn claim(&mut self, path: &PathBuf, writer: &str) -> Result<(), LedgerDecision> {
        if let Some(owner) = self.claims.get(path) {
            if owner != writer {
                return Err(LedgerDecision::SiblingWrote);
            }
        }
        self.claims.insert(path.clone(), writer.to_string());
        Ok(())
    }

    pub fn release(&mut self, path: &PathBuf, writer: &str) {
        if self.claims.get(path).map(|o| o == writer).unwrap_or(false) {
            self.claims.remove(path);
        }
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    /// When true the tool enforces `ctx.step_timeout_ms` itself and `dispatch`
    /// must not wrap its future in an outer timeout (which would drop it and
    /// lose in-flight state). `shell` uses this to hand a still-running
    /// foreground command to the background job registry instead of being
    /// cancelled at the deadline.
    fn handles_step_timeout(&self) -> bool {
        false
    }
    /// Some tools have an explicit per-call timeout overriding the step default.
    fn handles_step_timeout_for(&self, _call: &ToolCall) -> bool {
        self.handles_step_timeout()
    }
    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult;
}

struct RegisteredTool {
    tool: Arc<dyn Tool>,
    spec: ToolSpec,
}

struct ToolSpecSnapshot {
    specs: Arc<Vec<ToolSpec>>,
    all_tokens: u64,
    mcp_tokens: u64,
    builtin_tokens: u64,
}

#[derive(Default)]
struct ToolRegistryInner {
    tools: HashMap<String, RegisteredTool>,
    snapshot: Option<Arc<ToolSpecSnapshot>>,
}

/// Registry of available tools. Cheaply cloneable and interior-mutable
/// (`Arc<RwLock<..>>`) so long-lived handles (e.g. the kernel's `Arc<ToolRegistry>`
/// and MCP `tools/list_changed` watchers) observe dynamic registrations/removals.
/// `ToolSpec` and token estimates are cached per registration revision rather
/// than rebuilt from every tool's `spec()` callback on every model step.
#[derive(Clone)]
pub struct ToolRegistry {
    inner: Arc<RwLock<ToolRegistryInner>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self { inner: Arc::new(RwLock::new(ToolRegistryInner::default())) }
    }
    /// Register (or replace) a tool by `spec().name`.
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.register_shared(tool);
    }
    /// Register (or replace) a tool through a shared handle (`&self`), used
    /// for dynamic updates such as MCP `tools/list_changed`.
    pub fn register_shared(&self, tool: Arc<dyn Tool>) {
        let spec = tool.spec();
        let name = spec.name.clone();
        if let Ok(mut inner) = self.inner.write() {
            inner.tools.insert(name, RegisteredTool { tool, spec });
            inner.snapshot = None;
        }
    }
    /// Remove a tool by name. Returns true when a tool was actually removed.
    pub fn unregister(&self, name: &str) -> bool {
        self.inner
            .write()
            .map(|mut inner| {
                let removed = inner.tools.remove(name).is_some();
                if removed {
                    inner.snapshot = None;
                }
                removed
            })
            .unwrap_or(false)
    }
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.inner.read().ok().and_then(|inner| inner.tools.get(name).map(|entry| entry.tool.clone()))
    }

    fn snapshot(&self) -> Arc<ToolSpecSnapshot> {
        if let Ok(inner) = self.inner.read() {
            if let Some(snapshot) = &inner.snapshot {
                return snapshot.clone();
            }
        }
        let Ok(mut inner) = self.inner.write() else {
            return Arc::new(ToolSpecSnapshot { specs: Arc::new(Vec::new()), all_tokens: 0, mcp_tokens: 0, builtin_tokens: 0 });
        };
        if inner.snapshot.is_none() {
            let mut specs: Vec<ToolSpec> = inner.tools.values().map(|entry| entry.spec.clone()).collect();
            specs.sort_by(|a, b| a.name.cmp(&b.name));
            let mcp_tokens: u64 =
                specs.iter().filter(|s| s.name.starts_with("mcp__")).map(|s| tea_context::estimate_tool_specs_tokens(std::slice::from_ref(s))).sum();
            let all_tokens = tea_context::estimate_tool_specs_tokens(&specs);
            let builtin_tokens = all_tokens.saturating_sub(mcp_tokens);
            inner.snapshot = Some(Arc::new(ToolSpecSnapshot { specs: Arc::new(specs), all_tokens, mcp_tokens, builtin_tokens }));
        }
        inner.snapshot.clone().expect("snapshot initialized")
    }

    /// Cached sorted spec snapshot + cached `(all, mcp, builtin)` token estimates.
    pub fn spec_bundle(&self) -> (Arc<Vec<ToolSpec>>, u64, u64, u64) {
        let snapshot = self.snapshot();
        (snapshot.specs.clone(), snapshot.all_tokens, snapshot.mcp_tokens, snapshot.builtin_tokens)
    }

    /// Cached parallel scheduling flags without invoking `Tool::spec()`.
    pub fn is_parallel_safe(&self, name: &str) -> bool {
        self.inner.read().ok().and_then(|inner| inner.tools.get(name).map(|entry| entry.spec.read_only && entry.spec.parallel_safe)).unwrap_or(false)
    }

    /// Deterministic tool list (sorted by name) for cache-stable prompts.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.snapshot().specs.as_ref().clone()
    }
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.inner.read().map(|inner| inner.tools.keys().cloned().collect()).unwrap_or_default();
        v.sort();
        v
    }
    /// All registered tools (sorted by name) for building filtered child
    /// registries (e.g. subagents without the `subagent` tool itself).
    pub fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut v: Vec<(String, Arc<dyn Tool>)> =
            self.inner.read().map(|inner| inner.tools.iter().map(|(k, entry)| (k.clone(), entry.tool.clone())).collect()).unwrap_or_default();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v.into_iter().map(|(_, t)| t).collect()
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

pub fn schema_object(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required})
}

pub fn arg_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
}

pub fn missing_arg_error(call_id: &str, tool: &str, param: &str) -> ToolResult {
    ToolResult::error(call_id, format!("missing required parameter `{param}` for tool `{tool}`"))
}

pub fn floored_char_boundary(s: &str, max_bytes: usize) -> usize {
    if s.len() <= max_bytes {
        return s.len();
    }
    let mut i = max_bytes;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_contained_defaults_true_and_full_access_bypasses_containment() {
        let base = std::env::temp_dir().join(format!("tea_toolctx_contain_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let ws = base.join("ws");
        let outside = base.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let ctx = ToolCtx::new(&ws, ws.join("artifacts"));
        assert!(ctx.workspace_contained, "default ToolCtx must keep workspace containment");
        let outside_file = outside.join("notes.md");
        let err = ctx.reject_unsafe_write_path(&outside_file).unwrap_err();
        assert!(err.contains("path escapes workspace"), "{err}");
        let traversal = ws.join("..").join("outside").join("notes.md");
        assert!(ctx.reject_unsafe_write_path(&traversal).is_err(), "traversal must be rejected while contained");

        let mut free = ToolCtx::new(&ws, ws.join("artifacts"));
        free.workspace_contained = false;
        assert!(free.reject_unsafe_write_path(&outside_file).is_ok());
        assert!(free.reject_unsafe_write_path(&traversal).is_ok());

        let _ = std::fs::remove_dir_all(&base);
    }

    /// INV-B-01 (tool half): the traversal scan must not stop at the first
    /// non-existent component, otherwise `missing/../../outside.txt` slips past
    /// and `create_dir_all` later materialises the prefix.
    #[test]
    fn regression_inv_b01_reject_unsafe_write_path_checks_traversal_after_missing_component() {
        let base = std::env::temp_dir().join(format!(
            "tea_toolctx_inv_b01_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let ws = base.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ctx = ToolCtx::new(&ws, ws.join("artifacts"));
        let escaping = ws.join("missing").join("..").join("..").join("outside.txt");
        let err = ctx.reject_unsafe_write_path(&escaping).unwrap_err();
        assert!(err.contains("traversal"), "{err}");
        let lexically_inside = ws.join("missing").join("..").join("inside.txt");
        assert!(ctx.reject_unsafe_write_path(&lexically_inside).is_err(), "any `..` component is refused, even behind a missing directory");
        // Plain non-existent paths are still allowed (they are created on write).
        let fresh = ws.join("newdir").join("sub").join("file.txt");
        assert!(ctx.reject_unsafe_write_path(&fresh).is_ok());
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod registry_cache_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingSpecTool {
        spec_calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Tool for CountingSpecTool {
        fn spec(&self) -> ToolSpec {
            self.spec_calls.fetch_add(1, Ordering::SeqCst);
            ToolSpec {
                name: "cached_count_test".into(),
                description: "counted".into(),
                schema: json!({"type":"object","properties":{"x":{"type":"string"}}}),
                read_only: true,
                parallel_safe: true,
                irreversible: false,
            }
        }
        async fn execute(&self, call: &ToolCall, _ctx: &ToolCtx) -> ToolResult {
            ToolResult::ok(&call.id, "ok")
        }
    }

    #[test]
    fn registry_reuses_cached_spec_and_flags_across_reads_and_invalidates_on_register() {
        let calls = Arc::new(AtomicUsize::new(0));
        let registry = ToolRegistry::new();
        registry.register_shared(Arc::new(CountingSpecTool { spec_calls: calls.clone() }));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "registration computes spec once");
        for _ in 0..20 {
            assert!(registry.is_parallel_safe("cached_count_test"));
            let (specs, all, mcp, builtin) = registry.spec_bundle();
            assert_eq!(specs.len(), 1);
            assert!(all > 0 && mcp == 0 && builtin == all);
            assert_eq!(registry.specs().len(), 1);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "cached reads never invoke Tool::spec() again");
        registry.unregister("cached_count_test");
        assert!(!registry.is_parallel_safe("cached_count_test"));
        registry.register_shared(Arc::new(CountingSpecTool { spec_calls: calls.clone() }));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
