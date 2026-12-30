//! Public value types shared by the Tea session search engine: the request
//! shape, hits, streaming frames and the error type.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

/// Default number of session hits returned by [`SearchRequest`].
pub const DEFAULT_LIMIT: usize = 50;
/// Smallest accepted limit (a limit of `0` is clamped to this).
pub const MIN_LIMIT: usize = 1;
/// Largest accepted limit (larger values are clamped to this).
pub const MAX_LIMIT: usize = 500;

/// One session to index or search: its id plus the path of its JSONL event
/// log (`events.jsonl`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSource {
    pub session_id: String,
    pub events_path: PathBuf,
}

/// Which part of a session event a [`Doc`](crate::Doc) was extracted from.
///
/// The string forms (`Field::as_str` / `Field::from_str`) are stable and used
/// in the on-disk index, RPC payloads and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Title,
    User,
    Assistant,
    Thinking,
    ToolName,
    ToolArgs,
}

impl Field {
    /// Every field in declaration order.
    pub const ALL: [Field; 6] = [Field::Title, Field::User, Field::Assistant, Field::Thinking, Field::ToolName, Field::ToolArgs];

    /// Stable lowercase identifier ("title", "user", "assistant", "thinking",
    /// "tool_name", "tool_args").
    pub fn as_str(self) -> &'static str {
        match self {
            Field::Title => "title",
            Field::User => "user",
            Field::Assistant => "assistant",
            Field::Thinking => "thinking",
            Field::ToolName => "tool_name",
            Field::ToolArgs => "tool_args",
        }
    }

    /// Parse the identifier produced by [`Field::as_str`] (case-insensitive,
    /// surrounding whitespace ignored). Returns `None` for unknown names.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Field> {
        match s.trim().to_ascii_lowercase().as_str() {
            "title" => Some(Field::Title),
            "user" => Some(Field::User),
            "assistant" => Some(Field::Assistant),
            "thinking" => Some(Field::Thinking),
            "tool_name" => Some(Field::ToolName),
            "tool_args" => Some(Field::ToolArgs),
            _ => None,
        }
    }

    /// Ranking weight used when scoring a matching doc:
    /// title 3.0, user 1.5, assistant 1.0, thinking 0.4, tool_name 1.0,
    /// tool_args 0.5.
    pub fn weight(self) -> f32 {
        match self {
            Field::Title => 3.0,
            Field::User => 1.5,
            Field::Assistant => 1.0,
            Field::Thinking => 0.4,
            Field::ToolName => 1.0,
            Field::ToolArgs => 0.5,
        }
    }
}

impl fmt::Display for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Field {
    type Err = SearchError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Field::from_str(s).ok_or_else(|| SearchError::new(format!("unknown field `{s}`")))
    }
}

/// Half-open character range `[start, end)` used for highlight spans.
///
/// Offsets are **Unicode scalar value (char) offsets**, never byte offsets and
/// never UTF-16 code units. For [`SessionHit::spans`] and
/// [`WithinHit::spans`] the offsets are relative to the snippet string; for
/// `_start` fields they index into the full document text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

/// A session search request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchRequest {
    /// Free-form query text: whitespace/punctuation separated tokens, ANDed.
    pub query: String,
    /// Restrict the search to one session id.
    pub session_filter: Option<String>,
    /// Restrict matching docs to these fields (`None` = every field).
    pub fields: Option<Vec<Field>>,
    /// Maximum number of session hits (also caps within-session hits per
    /// session). Defaults to [`DEFAULT_LIMIT`] and is clamped to
    /// `1..=500`.
    pub limit: usize,
    /// Also stream per-doc hits for each returned session.
    pub include_within: bool,
}

impl Default for SearchRequest {
    fn default() -> Self {
        Self { query: String::new(), session_filter: None, fields: None, limit: DEFAULT_LIMIT, include_within: false }
    }
}

impl SearchRequest {
    /// A request for `query` with default options (`limit = 50`,
    /// `include_within = false`, no filters).
    pub fn new(query: impl Into<String>) -> Self {
        Self { query: query.into(), ..Self::default() }
    }

    /// The effective limit after clamping to `MIN_LIMIT..=MAX_LIMIT`.
    pub fn effective_limit(&self) -> usize {
        self.limit.clamp(MIN_LIMIT, MAX_LIMIT)
    }
}

/// A session-level search hit (best matching doc of the session).
///
/// `snippet_start` is the char offset in the **doc text** where the snippet
/// starts; `spans` are char offsets relative to `snippet` (not to the doc).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionHit {
    pub session_id: String,
    pub title: Option<String>,
    pub updated_at: Option<String>,
    /// Aggregated session score (best doc score plus contributions of the
    /// remaining matching docs and the match count).
    pub score: f32,
    /// Snippet from the best matching doc, at most 240 chars including any
    /// leading/trailing `…` ellipsis.
    pub snippet: String,
    /// Char index in the doc text where the snippet window begins.
    pub snippet_start: u32,
    /// Highlight spans relative to `snippet` (char offsets).
    pub spans: Vec<Span>,
    /// `seq` of the best matching event.
    pub best_seq: u64,
    /// Number of matching docs in this session.
    pub match_count: usize,
    /// Kind of the best matching doc: `title`, `user`, `assistant`,
    /// `thinking` or `tool`.
    pub kind: String,
}

/// One matching doc inside a session (emitted for `include_within`).
///
/// `snippet_start` is the char offset in the doc text; `spans` are char
/// offsets relative to `snippet`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WithinHit {
    pub seq: u64,
    pub field: Field,
    /// `title`, `user`, `assistant`, `thinking` or `tool`.
    pub kind: String,
    pub snippet: String,
    pub snippet_start: u32,
    pub spans: Vec<Span>,
    pub score: f32,
}

/// Streaming search output. Frames arrive in this order:
/// 1. `SessionHits` in batches of 10 (best sessions first);
/// 2. if `include_within`, one `WithinSession` per returned session with its
///    doc hits sorted by ascending `seq`;
/// 3. exactly one terminal `Done`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SearchFrame {
    /// A batch of at most 10 session hits. `total_estimate` is the number of
    /// matching sessions found before `limit` truncation (present on every
    /// batch; `None` when not known).
    SessionHits { hits: Vec<SessionHit>, total_estimate: Option<usize> },
    /// Per-doc hits for one of the returned sessions, sorted by `seq` asc.
    WithinSession { session_id: String, hits: Vec<WithinHit> },
    /// Terminal frame; always emitted last. `truncated` is true when results
    /// were cut by `limit` or by the candidate-doc cap.
    Done { elapsed_ms: u64, truncated: bool },
}

/// Search error (I/O, corrupt-on-disk state that cannot be recovered).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchError(String);

impl SearchError {
    /// Build an error from a human-readable message.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// The error message.
    pub fn message(&self) -> &str {
        &self.0
    }

    /// The error message.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SearchError {}

impl From<std::io::Error> for SearchError {
    fn from(e: std::io::Error) -> Self {
        Self(e.to_string())
    }
}

impl From<serde_json::Error> for SearchError {
    fn from(e: serde_json::Error) -> Self {
        Self(format!("json error: {e}"))
    }
}

/// Counters returned by [`SessionSearch::sync`](crate::SessionSearch::sync).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStats {
    /// Number of [`SessionSource`] entries inspected.
    pub sessions_scanned: usize,
    /// Sessions that received an incremental append (cursor advanced).
    pub sessions_updated: usize,
    /// Sessions whose index was rebuilt from scratch.
    pub sessions_rebuilt: usize,
    /// Sessions evicted because their event log vanished.
    pub sessions_removed: usize,
    /// Total indexed docs across all sessions in the manifest after the sync.
    pub docs_total: usize,
    /// Bytes written to segment files and the manifest during this sync.
    pub bytes_written: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_roundtrip_and_weights() {
        for f in Field::ALL {
            assert_eq!(Field::from_str(f.as_str()), Some(f));
            assert_eq!(Field::from_str(&f.as_str().to_uppercase()), Some(f));
            assert_eq!(f.to_string(), f.as_str());
            assert_eq!(f.as_str().parse::<Field>().unwrap(), f);
        }
        assert_eq!(Field::from_str("nope"), None);
        assert_eq!(Field::Title.weight(), 3.0);
        assert_eq!(Field::User.weight(), 1.5);
        assert_eq!(Field::Assistant.weight(), 1.0);
        assert_eq!(Field::Thinking.weight(), 0.4);
        assert_eq!(Field::ToolName.weight(), 1.0);
        assert_eq!(Field::ToolArgs.weight(), 0.5);
    }

    #[test]
    fn request_defaults_and_clamping() {
        let r = SearchRequest::new("hello");
        assert_eq!(r.query, "hello");
        assert_eq!(r.limit, 50);
        assert!(!r.include_within);
        assert!(r.session_filter.is_none());
        assert!(r.fields.is_none());
        assert_eq!(SearchRequest { limit: 0, ..SearchRequest::default() }.effective_limit(), 1);
        assert_eq!(SearchRequest { limit: 9999, ..SearchRequest::default() }.effective_limit(), 500);
        let back: SearchRequest = serde_json::from_str(r#"{"query":"x"}"#).unwrap();
        assert_eq!(back.limit, 50);
        assert_eq!(back.query, "x");
    }

    #[test]
    fn error_conversions_display() {
        let e = SearchError::new("boom");
        assert_eq!(e.to_string(), "boom");
        assert_eq!(e.message(), "boom");
        let io = SearchError::from(std::io::Error::new(std::io::ErrorKind::NotFound, "missing"));
        assert!(io.to_string().contains("missing"));
    }
}
