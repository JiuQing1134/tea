use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

#[derive(Debug, Clone)]
pub struct ArtifactStore {
    pub dir: PathBuf,
}

/// The handle that `content` gets as an artifact. Equal content, equal handle.
pub fn handle_of(content: &[u8]) -> String {
    let digest = Sha256::digest(content);
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("art_{hex}")
}

/// The handle that the content of a file would get, to tell later whether the
/// file is still the same. `None` if there is no such file.
pub fn handle_of_file(path: &std::path::Path) -> std::io::Result<Option<String>> {
    match std::fs::read(path) {
        Ok(content) => Ok(Some(handle_of(&content))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl ArtifactStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path_for(&self, handle: &str) -> Result<PathBuf, String> {
        if handle.is_empty() || !handle.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err(format!("invalid handle: {handle}"));
        }
        Ok(self.dir.join(handle))
    }

    pub fn save(&self, content: &str) -> Result<String, String> {
        self.save_bytes(content.as_bytes())
    }

    /// Save content that may not be text.
    pub fn save_bytes(&self, content: &[u8]) -> Result<String, String> {
        self.save_as(&handle_of(content), content)
    }

    /// Save under a handle of the caller's choice, replacing what it holds.
    pub fn save_as(&self, handle: &str, content: impl AsRef<[u8]>) -> Result<String, String> {
        let path = self.path_for(handle)?;
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("create artifact dir: {e}"))?;
        std::fs::write(&path, content).map_err(|e| format!("write artifact: {e}"))?;
        Ok(handle.to_string())
    }

    pub fn load(&self, handle: &str) -> Result<String, String> {
        Self::decode_artifact(self.load_bytes(handle)?, handle)
    }

    /// What was saved as text comes back unchanged. The rest are originals of
    /// files, which may be in another encoding.
    fn decode_artifact(bytes: Vec<u8>, handle: &str) -> Result<String, String> {
        String::from_utf8(bytes)
            .or_else(|e| crate::text_file::decode(e.as_bytes(), None).map(|(text, _)| text.into_owned()))
            .map_err(|e| format!("load artifact {handle}: {e}"))
    }

    pub fn load_bytes(&self, handle: &str) -> Result<Vec<u8>, String> {
        let path = self.path_for(handle)?;
        std::fs::read(&path).map_err(|e| format!("load artifact {handle}: {e}"))
    }

    fn sidecar_for(&self, handle: &str) -> Result<PathBuf, String> {
        self.path_for(handle)?;
        Ok(self.dir.join(format!("{handle}.paths")))
    }

    fn read_bound(sidecar: &std::path::Path) -> Vec<String> {
        std::fs::read(sidecar).ok().and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok()).unwrap_or_default()
    }

    fn canonical_path_string(path: &std::path::Path) -> String {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()).to_string_lossy().into_owned()
    }

    /// Save a pre-image snapshot and bind its handle to `path`, so `revert`
    /// can only restore the snapshot onto the file it was taken from (INV-B-23).
    pub fn save_for_path(&self, content: impl AsRef<[u8]>, path: &std::path::Path) -> Result<String, String> {
        let handle = self.save_bytes(content.as_ref())?;
        self.bind_path(&handle, path)?;
        Ok(handle)
    }

    /// Record that `handle` is a valid pre-image for `path`. Content-addressed
    /// handles can legitimately be bound to several paths holding equal content.
    pub fn bind_path(&self, handle: &str, path: &std::path::Path) -> Result<(), String> {
        static BIND_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let sidecar = self.sidecar_for(handle)?;
        let normalized = Self::canonical_path_string(path);
        let _guard = BIND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut bound = Self::read_bound(&sidecar);
        if !bound.contains(&normalized) {
            bound.push(normalized);
            let bytes = serde_json::to_vec(&bound).map_err(|e| format!("encode artifact binding: {e}"))?;
            std::fs::write(&sidecar, bytes).map_err(|e| format!("write artifact binding: {e}"))?;
        }
        Ok(())
    }

    /// Paths a pre-image handle is bound to (empty when the handle has no
    /// `.paths` sidecar, e.g. a spill artifact or a legacy snapshot).
    pub fn bound_paths(&self, handle: &str) -> Result<Vec<PathBuf>, String> {
        let sidecar = self.sidecar_for(handle)?;
        Ok(Self::read_bound(&sidecar).into_iter().map(PathBuf::from).collect())
    }

    /// Load a pre-image handle only if it is bound to `path` (INV-B-23).
    pub fn load_for_path(&self, handle: &str, path: &std::path::Path) -> Result<String, String> {
        Self::decode_artifact(self.load_bytes_for_path(handle, path)?, handle)
    }

    pub fn load_bytes_for_path(&self, handle: &str, path: &std::path::Path) -> Result<Vec<u8>, String> {
        let content = self.load_bytes(handle)?;
        // A file that is gone has no canonical path any more, but its folder has.
        let key = |path: &std::path::Path| crate::lock::normalize_lock_target("".as_ref(), path);
        let wanted = key(path);
        if !self.bound_paths(handle)?.iter().any(|bound| key(bound) == wanted) {
            return Err(format!("artifact {handle} is not bound to {}", path.display()));
        }
        Ok(content)
    }
}

/// `read_handle`: read spilled artifact content by handle (bounded range, §13).
pub struct ReadHandleTool {
    pub store: ArtifactStore,
}

/// Total byte budget per `read_handle` response, matching `read.rs`'s `MAX_READ_BYTES`,
/// so a handle read can't return an unbounded blob to the model.
const MAX_READ_BYTES: usize = 50_000;

#[async_trait]
impl Tool for ReadHandleTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_handle".into(),
            description: "Read a spilled artifact (full tool output) by handle. Use offset/limit for lines.".into(),
            schema: schema_object(
                json!({
                    "handle": {"type": "string"},
                    "offset": {"type": "integer", "description": "1-based start line"},
                    "limit": {"type": "integer", "description": "max lines (default 200)"}
                }),
                &["handle"],
            ),
            read_only: true,
            parallel_safe: true,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, _ctx: &ToolCtx) -> ToolResult {
        let Some(handle) = arg_str(&call.arguments, "handle") else {
            return missing_arg_error(&call.id, "read_handle", "handle");
        };
        let content = match self.store.load(&handle) {
            Ok(c) => c,
            Err(e) => return ToolResult::error(&call.id, e),
        };
        let offset = call.arguments.get("offset").and_then(|v| v.as_u64()).unwrap_or(1).max(1) as usize;
        let limit = call.arguments.get("limit").and_then(|v| v.as_u64()).unwrap_or(200).clamp(1, 2000) as usize;
        let lines: Vec<&str> = content.lines().collect();
        let total = lines.len();
        let start = (offset - 1).min(total);
        let end = (start + limit).min(total);
        let mut out = String::new();
        let mut byte_limited = false;
        // 0-based exclusive end of the lines included in `out`.
        let mut shown_end = start;
        for (i, line) in lines[start..end].iter().enumerate() {
            let n = start + i + 1;
            let row = format!("{n:>5}| {line}\n");
            if out.len() + row.len() > MAX_READ_BYTES {
                byte_limited = true;
                // A single line bigger than the whole budget: emit a char-boundary
                // prefix with a marker so the result is never empty and still advances.
                if out.is_empty() {
                    let prefix = format!("{n:>5}| ");
                    let marker = " ...[line truncated]";
                    let budget = MAX_READ_BYTES.saturating_sub(prefix.len() + marker.len() + 1);
                    let mut cut = line.len().min(budget);
                    while cut > 0 && !line.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    out.push_str(&prefix);
                    out.push_str(&line[..cut]);
                    out.push_str(marker);
                    out.push('\n');
                    shown_end = start + i + 1;
                }
                break;
            }
            out.push_str(&row);
            shown_end = start + i + 1;
        }
        let mut r = ToolResult::ok(&call.id, out.trim_end().to_string());
        if shown_end < total || byte_limited {
            r.truncated = true;
            if byte_limited {
                r.preview.push_str(&format!(
                    "\n[artifact truncated at {MAX_READ_BYTES} bytes: showing lines {}..{} of {total}; next offset={}]",
                    start + 1,
                    shown_end,
                    shown_end + 1
                ));
            } else {
                r.preview.push_str(&format!("\n[artifact continues: next offset={}]", end + 1));
            }
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool() -> (ReadHandleTool, ToolCtx, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tea_artifact_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let store = ArtifactStore::new(dir.join("artifacts"));
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        (ReadHandleTool { store }, ctx, dir)
    }

    #[tokio::test]
    async fn small_artifact_line_range_and_continuation_notice() {
        let (tool, ctx, _dir) = tool();
        let handle = tool.store.save("l1\nl2\nl3\nl4\n").unwrap();
        let call = ToolCall { id: "a1".into(), name: "read_handle".into(), arguments: json!({"handle": handle, "offset": 2, "limit": 2}) };
        let r = tool.execute(&call, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok);
        assert!(r.preview.contains("    2| l2"));
        assert!(r.preview.contains("    3| l3"));
        assert!(!r.preview.contains("l4"));
        assert!(r.truncated);
        assert!(r.preview.contains("[artifact continues: next offset=4]"));
    }

    #[tokio::test]
    async fn byte_cap_truncates_many_multibyte_lines_at_char_boundary() {
        let (tool, ctx, _dir) = tool();
        // 2000 lines (the tool's max) of ~100-byte Chinese lines: ~200 KB total, well over 50 KB.
        let body: String = (0..2000).map(|i| format!("{i:04} 中文内容测试数据填充行\n")).collect();
        let handle = tool.store.save(&body).unwrap();
        let call = ToolCall { id: "a2".into(), name: "read_handle".into(), arguments: json!({"handle": handle, "limit": 2000}) };
        let r = tool.execute(&call, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok);
        assert!(r.truncated);
        assert!(r.preview.contains("[artifact truncated at 50000 bytes"));
        let notice_at = r.preview.find("\n[artifact truncated at 50000 bytes").unwrap();
        let shown = &r.preview[..notice_at];
        assert!(shown.len() <= MAX_READ_BYTES, "payload {} bytes exceeds cap", shown.len());
        assert!(shown.len() > MAX_READ_BYTES - 200, "payload should fill most of the budget");
        // No sliced-in-half characters: the payload is valid UTF-8 (guaranteed by &str)
        // and every shown line still contains the full Chinese text.
        for line in shown.lines() {
            assert!(line.ends_with("中文内容测试数据填充行"), "cut line: {line:?}");
        }
        // The notice must point at a line that exists and is within the requested range.
        let next: usize = r.preview.rsplit_once("next offset=").and_then(|(_, rest)| rest.trim_end_matches(']').parse().ok()).unwrap();
        assert!(next > 1 && next <= 2000);
    }

    #[tokio::test]
    async fn byte_cap_handles_single_oversized_multibyte_line() {
        let (tool, ctx, _dir) = tool();
        let handle = tool.store.save(&"汉".repeat(20_000)).unwrap(); // 60 KB, no newline
        let call = ToolCall { id: "a3".into(), name: "read_handle".into(), arguments: json!({"handle": handle, "limit": 1}) };
        let r = tool.execute(&call, &ctx).await;
        assert_eq!(r.status, tea_protocol::ToolStatus::Ok);
        assert!(r.truncated);
        assert!(r.preview.contains("[line truncated]"));
        assert!(r.preview.contains("[artifact truncated at 50000 bytes"));
        let notice_at = r.preview.find("\n[artifact truncated at 50000 bytes").unwrap();
        let shown = &r.preview[..notice_at];
        assert!(shown.len() <= MAX_READ_BYTES);
        assert!(shown.chars().all(|c| c == '汉' || c.is_ascii() || c == '…'));
    }
}
