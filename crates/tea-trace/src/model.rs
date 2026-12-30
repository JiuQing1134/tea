//! Data model shared by the per-session trace store, the external-agent log
//! parsers and the search API.
//!
//! Everything serializes to `snake_case` JSON. All fields added here are
//! additive: every struct has `#[serde(default)]` fields so older/newer trace
//! files still load.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Which agent / harness produced a trace record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TraceSource {
    /// Tea's own kernel (authoritative store, `<session dir>/trace.jsonl`).
    #[default]
    Tea,
    /// Claude Code local transcript (`~/.claude/projects/<project>/<session>.jsonl`).
    Claude,
    /// Codex local rollout (`~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`).
    Codex,
    /// ACP agents driven by Tea (protocol-level records).
    Acp,
}

impl TraceSource {
    /// Storage key (`tea`, `claude`, `codex`, `acp`).
    pub const fn key(self) -> &'static str {
        match self {
            Self::Tea => "tea",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Acp => "acp",
        }
    }

    /// Parse a key produced by [`TraceSource::key`].
    pub fn parse_key(key: &str) -> Option<Self> {
        match key {
            "tea" => Some(Self::Tea),
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "acp" => Some(Self::Acp),
            _ => None,
        }
    }
}

impl std::fmt::Display for TraceSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.key())
    }
}

/// What kind of model call a record represents.
///
/// `Other` is the extension point: put the custom label in
/// [`TraceRecord::role_label`] (for example `"side_question_alt"` or Claude's
/// `querySource` value) and [`TraceRecord::role_key`] surfaces it. Known roles
/// round-trip losslessly through serde (`side_query`, `summarizer`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CallRole {
    /// Main conversation loop.
    #[default]
    Main,
    /// Planner / plan generation call.
    Planner,
    /// Verifier / reviewer call.
    Verifier,
    /// Summarizer call.
    Summarizer,
    /// Sub-agent / delegated task call.
    Subagent,
    /// Side-question call (an auxiliary question beside the main loop).
    SideQuery,
    /// Context compaction / handoff summary call.
    Compaction,
    /// Any other auxiliary call; see [`TraceRecord::role_label`].
    Other,
}

impl CallRole {
    /// Every unit variant, in declaration order.
    pub const ALL: [Self; 8] = [Self::Main, Self::Planner, Self::Verifier, Self::Summarizer, Self::Subagent, Self::SideQuery, Self::Compaction, Self::Other];

    /// Stable lowercase key (`main`, `planner`, `verifier`, `summarizer`,
    /// `subagent`, `side_query`, `compaction`, `other`).
    pub const fn key(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Planner => "planner",
            Self::Verifier => "verifier",
            Self::Summarizer => "summarizer",
            Self::Subagent => "subagent",
            Self::SideQuery => "side_query",
            Self::Compaction => "compaction",
            Self::Other => "other",
        }
    }

    /// Parse a key produced by [`CallRole::key`]. Unknown labels return `None`
    /// — callers should then store [`CallRole::Other`] plus the raw label in
    /// [`TraceRecord::role_label`].
    pub fn parse_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.key() == key)
    }
}

/// Token usage for one model call.
///
/// Field semantics follow the source's own accounting:
/// - Tea: disjoint buckets (`input + cache_read + cache_write` = prompt total).
/// - Claude: `input_tokens` is uncached input; cache reads/writes are separate.
/// - Codex: `input_tokens` is the inclusive prompt total as logged
///   (`cached_input_tokens` is a subset of it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

/// One tool call requested by the model.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolCallView {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// Parsed arguments. JSON-object arguments when available; custom tools
    /// whose input is raw text (e.g. Codex `apply_patch`) keep a JSON string.
    #[serde(default)]
    pub arguments: Value,
}

/// One tool result fed back to the model.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolResultView {
    #[serde(default)]
    pub call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Full output text (for non-text content blocks the block JSON is kept).
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub is_error: bool,
}

/// The actual request sent to the model (or the best reconstruction the
/// source log allows — see the per-parser module docs).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelRequest {
    /// Model name; empty string when unknown.
    #[serde(default)]
    pub model: String,
    /// System prompt text. For Claude this is the `api-request-shape` system
    /// blocks joined with `"\n\n"`; for Codex it is
    /// `session_meta.base_instructions.text`; for Tea events it is the text of
    /// `system`-role projection messages (often empty).
    #[serde(default)]
    pub system: String,
    /// Message list sent on the wire, kept as raw wire-shape JSON where the
    /// log records it (Claude) or as normalized message objects otherwise
    /// (Codex / Tea events — see the parser docs).
    #[serde(default)]
    pub messages: Vec<Value>,
    /// Tool definitions / schemas, raw JSON. Empty when the source does not
    /// log them (Codex rollouts, Tea events).
    #[serde(default)]
    pub tools: Vec<Value>,
    /// Sampling parameters and request-level metadata. Raw JSON; `null` when
    /// unknown. Claude records keep the logged `params` object and add a
    /// `trace` object with request instrumentation (`request_id`, `base`,
    /// `keep`, `tail`, `query_source`, `thread`, `cache_control`,
    /// `request_digest`, ...).
    #[serde(default)]
    pub params: Value,
}

/// The model's output for one call.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelResponse {
    /// Answer text. Multiple text blocks are joined with `"\n\n"`.
    #[serde(default)]
    pub text: String,
    /// Reasoning / thinking text, when the source logs it. Multiple thinking
    /// blocks are joined with `"\n\n"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// Signature attached to the first thinking block (Claude), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_signature: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallView>,
    /// Stop / finish reason (`stop_reason` in Claude, `stop_reason` in Tea).
    /// Codex rollouts do not log it, so it stays `None` there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TraceUsage>,
}

/// One model call (or, for legacy external transcripts, one reconstructed
/// assistant turn): everything we know about it, with no size cap and no
/// truncation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TraceRecord {
    /// 1-based sequence number within the session trace file.
    #[serde(default)]
    pub seq: u64,
    /// Unix epoch milliseconds (UTC).
    #[serde(default)]
    pub ts_ms: u64,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub source: TraceSource,
    /// Call role. `Other` pairs with `role_label`.
    #[serde(default)]
    pub role: CallRole,
    /// Custom role label (used when `role == CallRole::Other`; also allowed as
    /// a free-form refinement of any role).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_label: Option<String>,
    /// The user's original input that led to this call (most recent human
    /// prompt before the call, as the source log exposes it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<ModelRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<ModelResponse>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_results: Vec<ToolResultView>,
    /// Diagnostic note: reconstruction caveats, missing blobs, synthetic
    /// records, etc. `None` when the record is complete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl TraceRecord {
    /// Stable role string for grouping and display: the non-empty
    /// [`TraceRecord::role_label`] when present, otherwise [`CallRole::key`].
    pub fn role_key(&self) -> &str {
        match self.role_label.as_deref() {
            Some(label) if !label.is_empty() => label,
            _ => self.role.key(),
        }
    }
}

/// A whole session's records as one view object (`trace.jsonl` stays
/// line-delimited on disk; this struct is for JSON views / transport).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionTrace {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub source: TraceSource,
    #[serde(default)]
    pub records: Vec<TraceRecord>,
}

/// Alias for [`SessionTrace`] when it is read from / written to a file.
pub type TraceFile = SessionTrace;

impl SessionTrace {
    /// Build a session view from an explicit id, source and records.
    pub fn new(session_id: impl Into<String>, source: TraceSource, records: Vec<TraceRecord>) -> Self {
        Self { session_id: session_id.into(), source, records }
    }

    /// Build a session view whose id and source come from the first record
    /// (empty string / [`TraceSource::Tea`] when there are no records).
    pub fn from_records(records: Vec<TraceRecord>) -> Self {
        let (session_id, source) = records.first().map(|r| (r.session_id.clone(), r.source)).unwrap_or_default();
        Self { session_id, source, records }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn role_keys_round_trip() {
        for role in CallRole::ALL {
            assert_eq!(CallRole::parse_key(role.key()), Some(role));
            let ser = serde_json::to_string(&role).unwrap();
            assert_eq!(ser, format!("\"{}\"", role.key()));
            let back: CallRole = serde_json::from_str(&ser).unwrap();
            assert_eq!(back, role);
        }
        assert_eq!(CallRole::parse_key("nope"), None);
        assert_eq!(CallRole::default(), CallRole::Main);
    }

    #[test]
    fn source_keys_and_serde() {
        for (source, key) in [(TraceSource::Tea, "tea"), (TraceSource::Claude, "claude"), (TraceSource::Codex, "codex"), (TraceSource::Acp, "acp")] {
            assert_eq!(source.key(), key);
            assert_eq!(source.to_string(), key);
            assert_eq!(TraceSource::parse_key(key), Some(source));
            assert_eq!(serde_json::to_string(&source).unwrap(), format!("\"{key}\""));
        }
        assert_eq!(TraceSource::parse_key("other"), None);
    }

    #[test]
    fn record_round_trips_and_defaults_fill_missing_fields() {
        let record = TraceRecord {
            seq: 7,
            ts_ms: 1_798_607_655_664,
            session_id: "ses_1".into(),
            source: TraceSource::Tea,
            role: CallRole::Other,
            role_label: Some("side_question_alt".into()),
            user_input: Some("hi".into()),
            request: Some(ModelRequest {
                model: "m".into(),
                system: "sys".into(),
                messages: vec![json!({"role": "user", "content": "hi"})],
                tools: vec![json!({"name": "Bash"})],
                params: json!({"temperature": 0.2, "trace": {"keep": 0}}),
            }),
            response: Some(ModelResponse {
                text: "done".into(),
                reasoning: Some("thinking".into()),
                reasoning_signature: Some("sig".into()),
                tool_calls: vec![ToolCallView { id: "c1".into(), name: "Bash".into(), arguments: json!({"command": "ls"}) }],
                finish_reason: Some("tool_use".into()),
                usage: Some(TraceUsage { input_tokens: 1, output_tokens: 2, cache_read_tokens: 3, cache_write_tokens: 4 }),
            }),
            tool_results: vec![ToolResultView { call_id: "c1".into(), name: Some("Bash".into()), output: "ok".into(), is_error: false }],
            note: Some("note".into()),
        };
        assert_eq!(record.role_key(), "side_question_alt");
        let text = serde_json::to_string(&record).unwrap();
        let back: TraceRecord = serde_json::from_str(&text).unwrap();
        assert_eq!(back, record);

        // Additive defaults: a minimal legacy line still parses.
        let minimal: TraceRecord = serde_json::from_str(r#"{"seq":1,"ts_ms":5,"session_id":"s","source":"claude","role":"main"}"#).unwrap();
        assert_eq!(minimal.source, TraceSource::Claude);
        assert_eq!(minimal.role, CallRole::Main);
        assert!(minimal.role_label.is_none());
        assert!(minimal.user_input.is_none());
        assert!(minimal.request.is_none());
        assert!(minimal.response.is_none());
        assert!(minimal.tool_results.is_empty());
        assert!(minimal.note.is_none());
        assert_eq!(minimal.role_key(), "main");

        // Unknown role labels fall back to `other` + role_key.
        let other = TraceRecord { role: CallRole::Other, role_label: None, ..TraceRecord::default() };
        assert_eq!(other.role_key(), "other");
        // Default TraceRecord deserializes from `{}`.
        let empty: TraceRecord = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, TraceRecord::default());
    }

    #[test]
    fn session_trace_view_helpers() {
        let r1 = TraceRecord { seq: 1, session_id: "ses_a".into(), source: TraceSource::Claude, ..TraceRecord::default() };
        let view = SessionTrace::from_records(vec![r1.clone()]);
        assert_eq!(view.session_id, "ses_a");
        assert_eq!(view.source, TraceSource::Claude);
        assert_eq!(view.records, vec![r1]);
        let empty = SessionTrace::from_records(Vec::new());
        assert!(empty.session_id.is_empty());
        assert_eq!(empty.source, TraceSource::Tea);
        let alias: TraceFile = SessionTrace::new("ses_b", TraceSource::Codex, Vec::new());
        assert_eq!(alias.session_id, "ses_b");
        let json = serde_json::to_string(&alias).unwrap();
        let back: SessionTrace = serde_json::from_str(&json).unwrap();
        assert_eq!(back, alias);
    }
}
