//! Case-insensitive substring search across trace records.
//!
//! Searches, for every record: `user_input`, `request.system`, every serialized
//! entry of `request.messages` and `request.tools`, serialized `request.params`,
//! `response.text`, `response.reasoning`, every tool call's name + arguments,
//! and every tool result's output. Values that are not strings are serialized
//! to compact JSON text and searched as text.

use crate::model::TraceRecord;
use serde::{Deserialize, Serialize};

/// Characters of context kept on each side of a match in [`SearchHit::snippet`].
pub const SNIPPET_CONTEXT_CHARS: usize = 40;

/// One match: which record, which field, and the matched text with context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    /// 0-based index into the `records` slice passed to [`search`].
    pub record: usize,
    /// Field name: `user_input`, `system`, `message[<i>]`, `tools[<i>]`,
    /// `params`, `text`, `reasoning`, `tool_call:<name>` or `tool_result`.
    pub field: String,
    /// The match with up to [`SNIPPET_CONTEXT_CHARS`] characters of context on
    /// each side; `...` marks text cut off before/after the snippet.
    pub snippet: String,
}

/// A pre-normalized trace query that can be reused across records without
/// recomputing lowercase needles or allocating snippets per field.
pub struct TraceSearchQuery {
    needle: String,
}

impl TraceSearchQuery {
    pub fn new(query: &str) -> Self {
        Self { needle: query.chars().flat_map(|c| c.to_lowercase()).collect() }
    }

    pub fn is_empty(&self) -> bool {
        self.needle.trim().is_empty()
    }

    /// Short-circuit boolean match for UI filtering: stops at the first field
    /// hit and never constructs field labels or snippets for non-selected hits.
    pub fn matches_record(&self, record: &TraceRecord) -> bool {
        if self.is_empty() {
            return false;
        }
        if let Some(input) = &record.user_input {
            if text_matches(input, &self.needle) {
                return true;
            }
        }
        if let Some(request) = &record.request {
            if text_matches(&request.system, &self.needle) {
                return true;
            }
            for message in &request.messages {
                if text_matches(&message.to_string(), &self.needle) {
                    return true;
                }
            }
            for tool in &request.tools {
                if text_matches(&tool.to_string(), &self.needle) {
                    return true;
                }
            }
            if !request.params.is_null() && text_matches(&request.params.to_string(), &self.needle) {
                return true;
            }
        }
        if let Some(response) = &record.response {
            if text_matches(&response.text, &self.needle) {
                return true;
            }
            if let Some(reasoning) = &response.reasoning {
                if text_matches(reasoning, &self.needle) {
                    return true;
                }
            }
            for call in &response.tool_calls {
                if call.arguments.is_null() {
                    if text_matches(&call.name, &self.needle) {
                        return true;
                    }
                } else {
                    let arguments = call.arguments.to_string();
                    let combined = format!("{}\n{}", call.name, arguments);
                    if text_matches(&combined, &self.needle) {
                        return true;
                    }
                }
            }
        }
        for result in &record.tool_results {
            if text_matches(&result.output, &self.needle) {
                return true;
            }
        }
        false
    }

    /// Full snippet search preserving `search` field order and hit semantics.
    pub fn search(&self, records: &[TraceRecord]) -> Vec<SearchHit> {
        if self.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for (record_idx, record) in records.iter().enumerate() {
            let mut push = |field: String, text: &str| {
                if let Some(snippet) = snippet_for(text, &self.needle) {
                    hits.push(SearchHit { record: record_idx, field, snippet });
                }
            };
            if let Some(input) = &record.user_input {
                push("user_input".to_string(), input);
            }
            if let Some(request) = &record.request {
                push("system".to_string(), &request.system);
                for (i, message) in request.messages.iter().enumerate() {
                    push(format!("message[{i}]"), &message.to_string());
                }
                for (i, tool) in request.tools.iter().enumerate() {
                    push(format!("tools[{i}]"), &tool.to_string());
                }
                if !request.params.is_null() {
                    push("params".to_string(), &request.params.to_string());
                }
            }
            if let Some(response) = &record.response {
                push("text".to_string(), &response.text);
                if let Some(reasoning) = &response.reasoning {
                    push("reasoning".to_string(), reasoning);
                }
                for call in &response.tool_calls {
                    let arguments = call.arguments.to_string();
                    let text = if call.arguments.is_null() { call.name.clone() } else { format!("{}\n{}", call.name, arguments) };
                    push(format!("tool_call:{}", call.name), &text);
                }
            }
            for result in &record.tool_results {
                push("tool_result".to_string(), &result.output);
            }
        }
        hits
    }
}

/// Search `records` for `query`, case-insensitively.
///
/// At most one hit is returned per `(record, field)` pair (the first match in
/// that field); hits are ordered by record index, then by field order:
/// `user_input`, `system`, `message[i]`, `tools[i]`, `params`, `text`,
/// `reasoning`, `tool_call:*`, `tool_result`.
///
/// An empty (or whitespace-only) query returns no hits.
pub fn search(records: &[TraceRecord], query: &str) -> Vec<SearchHit> {
    TraceSearchQuery::new(query).search(records)
}

fn byte_rarity(b: u8) -> u8 {
    match b.to_ascii_lowercase() {
        b' ' | b'e' | b't' | b'a' | b'o' | b'i' | b'n' | b's' | b'r' => 12,
        b if b.is_ascii_alphanumeric() => 5,
        _ => 0,
    }
}

/// Allocation-free ASCII case-insensitive substring search anchored on the
/// rarest needle byte via SIMD-backed `memchr2`.
fn find_ascii_ci(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let (anchor, &ab) = needle.iter().enumerate().min_by_key(|(_, b)| byte_rarity(**b))?;
    let lower = ab.to_ascii_lowercase();
    let upper = ab.to_ascii_uppercase();
    let last_anchor_pos = haystack.len() - needle.len() + anchor;
    let mut pos = anchor;
    while pos <= last_anchor_pos {
        let rel = memchr::memchr2(lower, upper, &haystack[pos..=last_anchor_pos])?;
        let found = pos + rel;
        let start = found - anchor;
        if haystack[start..start + needle.len()].eq_ignore_ascii_case(needle) {
            return Some(start);
        }
        pos = found + 1;
    }
    None
}

fn text_matches(text: &str, needle_lower: &str) -> bool {
    if text.is_empty() || needle_lower.is_empty() {
        return false;
    }
    if text.is_ascii() && needle_lower.is_ascii() {
        return find_ascii_ci(text.as_bytes(), needle_lower.as_bytes()).is_some();
    }
    let lowered: String = text.chars().flat_map(|c| c.to_lowercase()).collect();
    lowered.contains(needle_lower)
}

/// Find `needle` (already lowercased) in `text` case-insensitively and return
/// the snippet with context on both sides.
fn snippet_for(text: &str, needle_lower: &str) -> Option<String> {
    if text.is_empty() || needle_lower.is_empty() {
        return None;
    }
    if text.is_ascii() && needle_lower.is_ascii() {
        let byte_pos = find_ascii_ci(text.as_bytes(), needle_lower.as_bytes())?;
        let from = byte_pos.saturating_sub(SNIPPET_CONTEXT_CHARS);
        let to = (byte_pos + needle_lower.len() + SNIPPET_CONTEXT_CHARS).min(text.len());
        let mut snippet = String::with_capacity((to - from) + 6);
        if from > 0 {
            snippet.push_str("...");
        }
        snippet.push_str(&text[from..to]);
        if to < text.len() {
            snippet.push_str("...");
        }
        return Some(snippet);
    }
    // Lowercase char-by-char so the lowercased position can be mapped back to
    // original character indices (case folding can expand one char into many).
    let lowered: String = text.chars().flat_map(|c| c.to_lowercase()).collect();
    let byte_pos = lowered.find(needle_lower)?;
    let lower_start = lowered[..byte_pos].chars().count();
    let lower_end = lower_start + needle_lower.chars().count();

    let mut orig_start = None;
    let mut orig_end = 0usize;
    let mut covered = 0usize;
    for (i, ch) in text.chars().enumerate() {
        let len = ch.to_lowercase().count();
        if orig_start.is_none() && covered + len > lower_start {
            orig_start = Some(i);
        }
        if covered + len >= lower_end {
            orig_end = i + 1;
            break;
        }
        covered += len;
    }
    let start = orig_start?;
    let end = orig_end.max(start + 1);

    let chars: Vec<char> = text.chars().collect();
    let from = start.saturating_sub(SNIPPET_CONTEXT_CHARS);
    let to = (end + SNIPPET_CONTEXT_CHARS).min(chars.len());
    let mut snippet = String::new();
    if from > 0 {
        snippet.push_str("...");
    }
    snippet.extend(&chars[from..to]);
    if to < chars.len() {
        snippet.push_str("...");
    }
    Some(snippet)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CallRole, ModelRequest, ModelResponse, ToolCallView, ToolResultView, TraceSource};
    use serde_json::json;

    fn record(idx: usize, patch: impl FnOnce(&mut TraceRecord)) -> TraceRecord {
        let mut r = TraceRecord { seq: idx as u64 + 1, session_id: "ses".into(), source: TraceSource::Tea, role: CallRole::Main, ..TraceRecord::default() };
        patch(&mut r);
        r
    }

    #[test]
    fn finds_hits_across_every_searchable_field() {
        let records = vec![
            record(0, |r| {
                r.user_input = Some("please fix the Widget parser".into());
                r.request = Some(ModelRequest {
                    model: "m".into(),
                    system: "You are WIDGET-aware.".into(),
                    messages: vec![json!({"role": "user", "content": [{"type": "text", "text": "widget message body"}]})],
                    tools: vec![json!({"name": "Bash", "description": "run widget shell"})],
                    params: json!({"temperature": 0.1, "seed": "widget-seed"}),
                });
                r.response = Some(ModelResponse {
                    text: "Widget answer text".into(),
                    reasoning: Some("widget reasoning".into()),
                    reasoning_signature: None,
                    tool_calls: vec![ToolCallView { id: "c1".into(), name: "WidgetTool".into(), arguments: json!({"path": "widget.rs"}) }],
                    finish_reason: Some("tool_use".into()),
                    usage: None,
                });
                r.tool_results =
                    vec![ToolResultView { call_id: "c1".into(), name: Some("WidgetTool".into()), output: "widget result output".into(), is_error: false }];
            }),
            record(1, |r| {
                r.user_input = Some("nothing relevant".into());
            }),
        ];
        let hits = search(&records, "widget");
        let fields: Vec<(usize, &str)> = hits.iter().map(|h| (h.record, h.field.as_str())).collect();
        assert_eq!(
            fields,
            vec![
                (0, "user_input"),
                (0, "system"),
                (0, "message[0]"),
                (0, "tools[0]"),
                (0, "params"),
                (0, "text"),
                (0, "reasoning"),
                (0, "tool_call:WidgetTool"),
                (0, "tool_result"),
            ]
        );
        for hit in &hits {
            assert!(hit.snippet.to_lowercase().contains("widget"), "snippet must contain the match: {}", hit.snippet);
        }
        // The message hit is in the message text, the tool hit carries the args.
        assert!(hits[2].snippet.contains("widget message body"));
        assert!(hits[7].snippet.contains("widget.rs"));
        assert!(hits[8].snippet.contains("widget result output"));
    }

    #[test]
    fn match_is_case_insensitive_and_keeps_original_case_in_snippet() {
        let records = vec![record(0, |r| {
            r.response = Some(ModelResponse { text: "The Quick Brown Fox".into(), ..ModelResponse::default() });
            r.user_input = Some("QUICK".into());
        })];
        let hits = search(&records, "quick");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].field, "user_input");
        assert_eq!(hits[1].field, "text");
        assert!(hits[1].snippet.contains("Quick Brown Fox"), "original case preserved: {}", hits[1].snippet);
        // Query in upper case matches lower-case text too.
        assert_eq!(search(&records, "BROWN").len(), 1);
        // Tool call name search is case-insensitive as well.
        let records = vec![record(0, |r| {
            r.response = Some(ModelResponse {
                tool_calls: vec![ToolCallView { id: "c".into(), name: "Bash".into(), arguments: json!({"command": "echo hi"}) }],
                ..ModelResponse::default()
            });
        })];
        let hits = search(&records, "bash");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].field, "tool_call:Bash");
    }

    #[test]
    fn empty_or_whitespace_query_has_no_hits() {
        let records = vec![record(0, |r| {
            r.user_input = Some("anything".into());
            r.response = Some(ModelResponse { text: "anything".into(), ..ModelResponse::default() });
        })];
        assert!(search(&records, "").is_empty());
        assert!(search(&records, "   ").is_empty());
        assert!(search(&[], "anything").is_empty());
        assert!(search(&records, "absent-token").is_empty());
    }

    #[test]
    fn snippet_has_about_forty_chars_of_context_each_side() {
        let text = format!("{}TARGET{}", "a".repeat(100), "b".repeat(100));
        let records = vec![record(0, |r| r.response = Some(ModelResponse { text, ..ModelResponse::default() }))];
        let hits = search(&records, "target");
        assert_eq!(hits.len(), 1);
        let snippet = &hits[0].snippet;
        assert_eq!(snippet.as_str(), format!("...{}TARGET{}...", "a".repeat(SNIPPET_CONTEXT_CHARS), "b".repeat(SNIPPET_CONTEXT_CHARS)).as_str());

        // Near the start/end no ellipsis is added on that side.
        let records = vec![record(0, |r| r.response = Some(ModelResponse { text: "target at start".into(), ..ModelResponse::default() }))];
        let hits = search(&records, "target");
        assert_eq!(hits[0].snippet, "target at start");
        let records = vec![record(0, |r| r.response = Some(ModelResponse { text: format!("{}target", "x".repeat(10)), ..ModelResponse::default() }))];
        let hits = search(&records, "target");
        assert_eq!(hits[0].snippet, format!("{}target", "x".repeat(10)));
    }

    #[test]
    fn unicode_text_is_sliced_on_char_boundaries() {
        let records = vec![record(0, |r| {
            r.user_input = Some("这是一段很长的中文输入，用来测试调用追踪的搜索功能，关键字是量子比特，后面还有一些文字。".into());
        })];
        let hits = search(&records, "量子比特");
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("量子比特"));
        assert_eq!(hits[0].field, "user_input");
        // Multi-byte lowercase expansion still maps back to the right chars.
        let records = vec![record(0, |r| r.response = Some(ModelResponse { text: "İstanbul city".into(), ..ModelResponse::default() }))];
        let hits = search(&records, "stanbul");
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("İstanbul"), "{}", hits[0].snippet);
    }

    #[test]
    fn prepared_matcher_and_short_circuit_agree_with_full_search() {
        let records = vec![
            record(0, |r| {
                r.user_input = Some("prefix needle here".into());
                r.response = Some(ModelResponse {
                    text: "İstanbul city".into(),
                    reasoning: Some("thinking needle".into()),
                    tool_calls: vec![ToolCallView { id: "c1".into(), name: "Bash".into(), arguments: json!({"command": "cargo test"}) }],
                    ..Default::default()
                });
            }),
            record(1, |r| {
                r.response = Some(ModelResponse { text: "unrelated body".into(), ..Default::default() });
            }),
        ];
        for q in ["", "   ", "NEEDLE", "cargo test", "cargo", "bash", "istanbul", "量子", "unrelated", "missing-needle"] {
            let matcher = TraceSearchQuery::new(q);
            let full = search(&records, q);
            assert_eq!(matcher.is_empty(), q.trim().is_empty(), "query {q:?}");
            for r in &records {
                let full_record = search(std::slice::from_ref(r), q);
                assert_eq!(matcher.matches_record(r), !full_record.is_empty(), "matcher mismatch for query {q:?}");
            }
            assert_eq!(full, matcher.search(&records));
        }
        // Short-circuit matcher must not report later fields when first field matched.
        let only_first = TraceSearchQuery::new("prefix");
        assert_eq!(only_first.search(&records).len(), 1);
        assert!(only_first.matches_record(&records[0]));
        let repeated_anchor = TraceSearchQuery::new("aaaaab");
        let repeated_haystack = "a".repeat(5000) + "aaaaab";
        assert!(text_matches(&repeated_haystack, &repeated_anchor.needle));
    }
}
