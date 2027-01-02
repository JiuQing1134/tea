//! Tea Agent Trace ("调用追踪"): per-session model-call trace store plus
//! read-only parsers for external agents' local logs and a search API.
//!
//! * **Data model** — [`model`]: [`TraceRecord`] captures every model call
//!   (role, user input, the actual request sent, thinking + answer, tool
//!   calls, tool results, usage) with no size cap or truncation.
//! * **Store** — [`store`]: one append-only `<session dir>/trace.jsonl` per
//!   Tea session. Deleting the session directory removes the trace with it;
//!   [`store::delete_trace`] removes just the trace file.
//! * **External agents** — [`claude`] parses Claude Code transcripts,
//!   [`codex`] parses Codex CLI rollouts, [`discover`] finds those logs, and
//!   [`tea_events`] gives a best-effort view of legacy Tea `events.jsonl`.
//! * **Search** — [`search`]: case-insensitive substring search across every
//!   field of a record with context snippets.

pub mod claude;
pub mod codex;
pub mod discover;
pub mod model;
pub mod search;
pub mod store;
pub mod tea_events;
pub mod time;

#[cfg(test)]
mod test_support;

pub use claude::{parse_claude_transcript, ClaudeTranscript, EXTRA_NOTE};
pub use codex::parse_codex_rollout;
pub use discover::{claude_config_dir, claude_sessions, claude_sessions_in, codex_home, codex_sessions, codex_sessions_in};
pub use model::{CallRole, ModelRequest, ModelResponse, SessionTrace, ToolCallView, ToolResultView, TraceFile, TraceRecord, TraceSource, TraceUsage};
pub use search::{search, SearchHit, TraceSearchQuery, SNIPPET_CONTEXT_CHARS};
pub use store::{
    append_record, append_record_in_place, delete_trace, load_tea_session_trace, read_records, session_has_trace, trace_path, TraceLog, TraceSink,
    TRACE_FILE_NAME,
};
pub use tea_events::{parse_tea_events, LEGACY_NOTE};
pub use time::{epoch_to_ms, now_ms, parse_rfc3339_ms, parse_timestamp_value};
