//! Linear scan fallback: search event logs directly without an index.
//!
//! Mirrors the original `tea-workspace` session search semantics (query tokens
//! are ANDed, case-insensitive substring matches) but reuses the indexed
//! engine's doc extraction, scoring, snippets and frame shapes so both paths
//! rank and render the same matches. Used when the index is unavailable, for
//! single-char tokens (which the index cannot resolve), or when an indexed
//! session's events are not covered by the manifest.

use crate::events::parse_events;
use crate::extract::extract_docs;
use crate::output::{elapsed_ms, emit_results, DocMatch, SessionAccum};
use crate::scoring::score_and_snippet;
use crate::timeutil::{format_rfc3339_secs, mtime_secs, now_unix_secs};
use crate::tokenize::query_tokens;
use crate::types::{Field, SearchError, SearchFrame, SearchRequest, SessionSource};
use std::collections::HashSet;
use std::time::Instant;

/// Search `sessions` by reading and scanning every event log (no index).
///
/// Emits the same frames as [`SessionSearch::search`](crate::SessionSearch::search):
/// `SessionHits` in batches of 10, optional `WithinSession` frames, then
/// `Done`. An empty query emits only `Done`. Unreadable/missing event logs and
/// malformed JSONL lines are skipped.
pub fn scan_search(sessions: &[SessionSource], req: &SearchRequest, out: &mut dyn FnMut(SearchFrame)) -> Result<(), SearchError> {
    let start = Instant::now();
    let tokens = query_tokens(&req.query);
    if tokens.is_empty() {
        out(SearchFrame::Done { elapsed_ms: elapsed_ms(start), truncated: false });
        return Ok(());
    }
    let limit = req.effective_limit();
    let fields: Option<HashSet<Field>> = req.fields.as_ref().map(|v| v.iter().copied().collect());
    let now_secs = now_unix_secs();
    let mut accums: Vec<SessionAccum> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for src in sessions {
        if let Some(filter) = req.session_filter.as_deref() {
            if filter != src.session_id {
                continue;
            }
        }
        if !seen.insert(src.session_id.as_str()) {
            continue; // duplicate session id: first wins
        }
        let Ok(bytes) = std::fs::read(&src.events_path) else { continue };
        let updated_at = std::fs::metadata(&src.events_path).ok().map(|meta| format_rfc3339_secs(mtime_secs(&meta)));
        let events = parse_events(&String::from_utf8_lossy(&bytes));
        let docs = extract_docs(&events);
        // Same title source as the indexed path: the Title doc text.
        let title = docs.iter().find(|d| d.field == Field::Title).map(|d| d.text.clone());
        let mut matches: Vec<DocMatch> = Vec::new();
        for (order, doc) in docs.iter().enumerate() {
            if let Some(f) = &fields {
                if !f.contains(&doc.field) {
                    continue;
                }
            }
            let Some(core) = score_and_snippet(&doc.text, &tokens, doc.field, updated_at.as_deref(), now_secs) else { continue };
            matches.push(DocMatch {
                doc_order: order as u32,
                seq: doc.seq,
                field: doc.field,
                kind: doc.kind.clone(),
                score: core.score,
                snippet: core.snippet,
                snippet_start: core.snippet_start,
                spans: core.spans,
            });
        }
        if !matches.is_empty() {
            accums.push(SessionAccum { session_id: src.session_id.clone(), title, updated_at: updated_at.clone(), docs: matches });
        }
    }
    emit_results(accums, limit, req.include_within, false, start, out);
    Ok(())
}
