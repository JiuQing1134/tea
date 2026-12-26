use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use tessera_protocol::{ToolCall, ToolResult, ToolSpec};

#[derive(Debug, Clone)]
pub struct ArtifactStore {
    pub dir: PathBuf,
}

impl ArtifactStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path_for(&self, handle: &str) -> Result<PathBuf, String> {
        if handle.is_empty()
            || !handle
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(format!("invalid handle: {handle}"));
        }
        Ok(self.dir.join(handle))
    }

    pub fn save(&self, content: &str) -> Result<String, String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("create artifact dir: {e}"))?;
        let mut hasher = Sha256::new();
        hasher.update(content.as_bytes());
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(16);
        for b in &digest[..8] {
            hex.push_str(&format!("{b:02x}"));
        }
        let handle = format!("art_{hex}");
        let path = self.dir.join(&handle);
        std::fs::write(&path, content).map_err(|e| format!("write artifact: {e}"))?;
        Ok(handle)
    }

    pub fn load(&self, handle: &str) -> Result<String, String> {
        let path = self.path_for(handle)?;
        std::fs::read_to_string(&path).map_err(|e| format!("load artifact {handle}: {e}"))
    }
}

/// `read_handle`: read spilled artifact content by handle (bounded range, §13).
pub struct ReadHandleTool {
    pub store: ArtifactStore,
}

#[async_trait]
impl Tool for ReadHandleTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_handle".into(),
            description:
                "Read a spilled artifact (full tool output) by handle. Use offset/limit for lines."
                    .into(),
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
        let start = (offset - 1).min(lines.len());
        let end = (start + limit).min(lines.len());
        let mut out = String::new();
        for (i, line) in lines[start..end].iter().enumerate() {
            out.push_str(&format!("{:>5}| {}\n", start + i + 1, line));
        }
        let mut r = ToolResult::ok(&call.id, out.trim_end().to_string());
        if end < lines.len() {
            r.truncated = true;
            r.preview.push_str(&format!("\n[artifact continues: next offset={}]", end + 1));
        }
        r
    }
}
