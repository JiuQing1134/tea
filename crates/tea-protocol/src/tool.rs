use crate::usage::Usage;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Ok,
    Error,
    Timeout,
    Denied,
    Truncated,
    Unknown,
}

impl ToolStatus {
    pub fn is_error(self) -> bool {
        matches!(self, ToolStatus::Error | ToolStatus::Timeout | ToolStatus::Denied | ToolStatus::Unknown)
    }
}

/// A pre-image snapshot created by a file-modifying tool call.
///
/// `handle` is the artifact handle of the file's content as it was before the
/// call (loadable via `ArtifactStore` / usable with `revert`). It is `None`
/// when no snapshot was created: a brand-new file (`existed == false`), or a
/// path whose previous content could not be snapshotted.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PreImage {
    /// Path as reported by the tool call (same form as `changed_paths`).
    pub path: String,
    /// Artifact handle of the content before the call, when one was saved.
    pub handle: Option<String>,
    /// Whether the path existed on disk before the call.
    pub existed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub call_id: String,
    pub status: ToolStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_head: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    /// Files created/modified/deleted by this call (forward-slash paths
    /// relative to the workspace, or as given). Multi-file tools such as
    /// `apply_patch` report every touched path here so the kernel can run
    /// scope audit, diagnostics and `file/changed` events per file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_paths: Vec<String>,
    /// Pre-image snapshots created by this call, one entry per affected path,
    /// so the desktop can show a side-by-side diff and accept or revert AI
    /// edits. New files are reported too, with `handle: None, existed: false`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pre_images: Vec<PreImage>,
}

impl ToolResult {
    pub fn ok(call_id: impl Into<String>, preview: impl Into<String>) -> Self {
        Self {
            call_id: call_id.into(),
            status: ToolStatus::Ok,
            exit_code: None,
            preview: preview.into(),
            stdout_handle: None,
            stderr_head: None,
            truncated: false,
            artifact: None,
            duration_ms: 0,
            changed_paths: Vec::new(),
            pre_images: Vec::new(),
        }
    }
    pub fn error(call_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            call_id: call_id.into(),
            status: ToolStatus::Error,
            exit_code: None,
            preview: message.into(),
            stdout_handle: None,
            stderr_head: None,
            truncated: false,
            artifact: None,
            duration_ms: 0,
            changed_paths: Vec::new(),
            pre_images: Vec::new(),
        }
    }

    /// Text sent back to the model for this tool result. Non-OK outcomes carry
    /// a compact status header so exit codes survive serialization, compaction
    /// and session replay.
    pub fn content_text(&self, tool_name: &str) -> String {
        let header = match (self.status, self.exit_code) {
            (ToolStatus::Ok, None) => String::new(),
            (st, Some(code)) => format!("[{tool_name}: {st:?}, exit_code={code}]"),
            (st, None) => format!("[{tool_name}: {st:?}]"),
        };
        if header.is_empty() {
            self.preview.clone()
        } else {
            format!("{header}\n{}", self.preview)
        }
    }
}

/// Tool metadata exposed to the model and the policy layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema: serde_json::Value,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub parallel_safe: bool,
    #[serde(default)]
    pub irreversible: bool,
}

/// A compact, externalized research note (see analysis doc §13).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceCard {
    pub id: String,
    pub claim: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default)]
    pub snippet: String,
    #[serde(default)]
    pub confidence: f32,
    #[serde(default)]
    pub fetched_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    ContentFilter,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelRequestMeta {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_images_are_omitted_when_empty_and_round_trip_when_present() {
        let empty = ToolResult::ok("c1", "ok");
        let json = serde_json::to_value(&empty).unwrap();
        assert!(json.get("pre_images").is_none(), "{json}");

        // Older session logs without pre_images still deserialize.
        let legacy: ToolResult = serde_json::from_value(serde_json::json!({"call_id": "c1", "status": "ok", "preview": "ok"})).unwrap();
        assert!(legacy.pre_images.is_empty());

        let mut r = ToolResult::ok("c2", "edited");
        r.pre_images.push(PreImage { path: "a.txt".into(), handle: Some("art_x".into()), existed: true });
        r.pre_images.push(PreImage { path: "b.txt".into(), handle: None, existed: false });
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["pre_images"][0], serde_json::json!({"path": "a.txt", "handle": "art_x", "existed": true}));
        assert_eq!(json["pre_images"][1], serde_json::json!({"path": "b.txt", "handle": null, "existed": false}));
        let back: ToolResult = serde_json::from_value(json).unwrap();
        assert_eq!(back.pre_images, r.pre_images);
    }
}
