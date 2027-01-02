//! Model-managed context (borrowed from microsoft/FreeHand's editable transcript):
//! the `context` tool lets the model inspect its own conversation window and drop or
//! replace older message ranges. Edits never touch files: the tool validates the
//! request and queues a [`ContextOp`] for the kernel, which applies it to the
//! in-flight message history, emits `context/edit` and persists the curated history
//! as a `context/snapshot` event (so it survives resume/fork).
//!
//! Safety rules enforced here (and re-checked by the kernel):
//! - only 1-based message numbers reported by `action=view` are accepted;
//! - the last assistant message and anything after it (the current turn) are protected;
//! - a tool-call message and its tool-result message must be edited together;
//! - dropping must leave at least one user instruction in context (use `replace` with
//!   a summary instead).

use crate::tool::{arg_str, schema_object, Tool, ToolCtx};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tea_protocol::{Block, Message, Role, ToolCall, ToolResult, ToolSpec};

/// Maximum length (characters) of a model-written replacement summary.
pub const MAX_CONTEXT_EDIT_SUMMARY_CHARS: usize = 4000;
/// Bound for the rendered `action=view` listing (older entries are summarised at the end).
pub const MAX_CONTEXT_VIEW_CHARS: usize = 9000;
/// Per-entry preview length in `action=view`.
const PREVIEW_CHARS: usize = 110;

/// One model-visible message (the system prompt is never listed or editable).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContextEntry {
    /// 1-based message number used by `from` / `to` in `action=drop|replace`.
    pub index: usize,
    /// `user` | `assistant` | `system`
    pub role: String,
    /// `text` | `reasoning` | `tool_call` | `tool_result` | `mixed`
    pub kind: String,
    /// Rough token estimate for this message.
    pub tokens: u64,
    /// Approximate character count of the message content.
    pub chars: usize,
    /// One-line preview for the model.
    pub preview: String,
    /// Tool-call ids (assistant tool calls) or tool-result call ids (user tool results).
    pub call_ids: Vec<String>,
    /// Part of the current turn: cannot be edited.
    pub protected: bool,
}

/// Snapshot of the conversation window handed to the `context` tool for one step.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ContextView {
    pub entries: Vec<ContextEntry>,
    pub total_tokens: u64,
    pub context_window: Option<u64>,
    /// 1-based number of the first protected entry (the latest assistant message);
    /// `entries.len() + 1` when nothing is protected.
    pub protected_from: usize,
    /// Optional extra line (e.g. provider-reported prompt tokens).
    pub note: Option<String>,
}

/// A validated context edit queued by the `context` tool for the kernel to apply.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ContextOp {
    Drop { from: usize, to: usize, call_id: String },
    Replace { from: usize, to: usize, summary: String, call_id: String },
}

fn truncate_chars(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn result_text(blocks: &[Block], out: &mut String) {
    for b in blocks {
        match b {
            Block::Text { text } => out.push_str(text),
            Block::ToolResult { content, .. } => result_text(content, out),
            _ => {}
        }
    }
}

impl ContextView {
    /// Build a view from the model-visible messages (`messages[1..]`, system prompt
    /// excluded). `token_fn` returns an approximate token count for one message.
    pub fn build(visible: &[Message], context_window: Option<u64>, token_fn: &dyn Fn(&Message) -> u64, note: Option<String>) -> Self {
        let request = tea_context::compact::current_request_index(visible);
        let protected_from = visible.iter().rposition(|m| m.role == Role::Assistant).map(|i| i + 1).unwrap_or(visible.len() + 1);
        let mut entries = Vec::with_capacity(visible.len());
        let mut total_tokens: u64 = 0;
        for (i, m) in visible.iter().enumerate() {
            let index = i + 1;
            let role = match m.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::System => "system",
            };
            let mut text_chars = 0usize;
            let mut has_text = false;
            let mut has_reasoning = false;
            let mut has_calls = false;
            let mut has_results = false;
            let mut call_ids: Vec<String> = Vec::new();
            let mut preview_parts: Vec<String> = Vec::new();
            for b in &m.content {
                match b {
                    Block::Text { text } => {
                        text_chars += text.chars().count();
                        if !text.trim().is_empty() {
                            has_text = true;
                            preview_parts.push(text.clone());
                        }
                    }
                    Block::Reasoning { text, .. } => {
                        text_chars += text.chars().count();
                        has_reasoning = true;
                    }
                    Block::RedactedReasoning { .. } => has_reasoning = true,
                    Block::ToolCall { id, name, arguments } => {
                        has_calls = true;
                        call_ids.push(id.clone());
                        let args = arguments.to_string();
                        text_chars += name.chars().count() + args.chars().count();
                        preview_parts.push(format!("{name}({})", truncate_chars(&one_line(&args), 70)));
                    }
                    Block::ToolResult { call_id, content, is_error } => {
                        has_results = true;
                        call_ids.push(call_id.clone());
                        let mut inner = String::new();
                        result_text(content, &mut inner);
                        text_chars += inner.chars().count();
                        let label = if *is_error { "tool error" } else { "tool result" };
                        preview_parts.push(format!("[{label}] {}", truncate_chars(&one_line(&inner), 80)));
                    }
                    Block::Image { .. } => {
                        has_text = true;
                        preview_parts.push("[image]".into());
                    }
                }
            }
            let kind = match (has_text, has_reasoning, has_calls, has_results) {
                (_, _, true, true) => "mixed",
                (true, _, true, _) | (true, _, _, true) => "mixed",
                (_, _, true, _) => "tool_call",
                (_, _, _, true) => "tool_result",
                (true, _, _, _) => "text",
                _ if has_reasoning => "reasoning",
                _ => "text",
            };
            let raw_preview = if preview_parts.is_empty() {
                if has_reasoning {
                    "[reasoning]".to_string()
                } else {
                    String::new()
                }
            } else {
                preview_parts.join(" | ")
            };
            let tokens = token_fn(m);
            total_tokens = total_tokens.saturating_add(tokens);
            entries.push(ContextEntry {
                index,
                role: role.to_string(),
                kind: kind.to_string(),
                tokens,
                chars: text_chars,
                preview: truncate_chars(&one_line(&raw_preview), PREVIEW_CHARS),
                call_ids,
                protected: index >= protected_from || Some(i) == request,
            });
        }
        Self { entries, total_tokens, context_window, protected_from, note }
    }
}

/// Validate a `drop` (no replacement) or `replace` (summary) of messages `from..=to`.
/// Returns a model-readable error string when the edit is not allowed.
pub fn validate_context_edit(view: &ContextView, from: usize, to: usize, replacement: Option<&str>) -> Result<(), String> {
    let len = view.entries.len();
    if len == 0 {
        return Err("no editable messages in context".to_string());
    }
    if from < 1 {
        return Err("`from` must be >= 1 (call action=view to list message numbers)".to_string());
    }
    if to < from {
        return Err(format!("`to` ({to}) must be >= `from` ({from})"));
    }
    if to > len {
        return Err(format!("`to` ({to}) is past the last message (#{len}); call action=view for the current numbering"));
    }
    let pf = view.protected_from;
    if pf >= 1 && to >= pf {
        let last_editable = pf.saturating_sub(1);
        return Err(format!(
            "messages #{pf}–#{len} are protected (the current turn: the latest assistant message and anything after it) and cannot be edited; the last editable message is #{last_editable}"
        ));
    }
    if let Some(request) = view.entries[from - 1..to].iter().find(|entry| entry.protected) {
        return Err(format!("message #{} contains the current user request and is protected from removal and replacement", request.index));
    }
    if let Some(summary) = replacement {
        let trimmed = summary.trim();
        if trimmed.is_empty() {
            return Err("`summary` must not be empty for action=replace (use action=drop to remove without a summary)".to_string());
        }
        let n = trimmed.chars().count();
        if n > MAX_CONTEXT_EDIT_SUMMARY_CHARS {
            return Err(format!("`summary` is too long ({n} chars; maximum {MAX_CONTEXT_EDIT_SUMMARY_CHARS})"));
        }
    }
    let removed = |i: usize| i >= from && i <= to;
    for i in from..=to {
        let e = &view.entries[i - 1];
        let is_call_msg = e.role == "assistant" && !e.call_ids.is_empty();
        let is_result_msg = e.role == "user" && !e.call_ids.is_empty();
        if is_call_msg {
            // The tool-result message that answers this call must be the next
            // entry and must be edited in the same range.
            let next = view.entries.get(i); // entry #(i+1)
            let next_ok = matches!(next, Some(n)
                if n.role == "user"
                    && !n.call_ids.is_empty()
                    && e.call_ids.iter().all(|id| n.call_ids.contains(id)));
            if !next_ok || !removed(i + 1) {
                return Err(format!(
                    "message #{i} contains tool call(s) ({}); its tool result message #{} must be included in the same range",
                    e.call_ids.join(", "),
                    i + 1
                ));
            }
        }
        if is_result_msg {
            if i == 1 || !removed(i - 1) {
                return Err(format!(
                    "message #{i} holds tool results for the preceding tool call message #{}; include that message in the same range",
                    i.saturating_sub(1)
                ));
            }
            let prev = &view.entries[i - 2];
            let prev_ok = prev.role == "assistant" && !prev.call_ids.is_empty() && e.call_ids.iter().all(|id| prev.call_ids.contains(id));
            if !prev_ok {
                return Err(format!("message #{i} holds tool results that do not belong to message #{}; edit the matching call/result pair together", i - 1));
            }
        }
    }
    if replacement.is_none() {
        // Dropping must not remove the last user instruction from the context.
        let has_user_text = view.entries.iter().any(|e| !removed(e.index) && e.role == "user" && (e.kind == "text" || e.kind == "mixed"));
        if !has_user_text {
            return Err(format!(
                "dropping #{from}–#{to} would remove the last user instruction from the context; use action=replace with a short summary instead"
            ));
        }
    }
    Ok(())
}

fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 10_000 {
        format!("{:.0}k", n as f64 / 1_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Render the `action=view` text: numbered message list plus editing hints.
pub fn render_context_view(view: &ContextView) -> String {
    let len = view.entries.len();
    let mut header = format!("Context: {len} message(s), ~{} tokens estimated", fmt_tokens(view.total_tokens));
    if let Some(w) = view.context_window {
        if w > 0 {
            let free = w.saturating_sub(view.total_tokens);
            let pct = ((view.total_tokens as f64 / w as f64) * 100.0).round() as u64;
            header.push_str(&format!(" · window {} (~{} free, {pct}% used)", fmt_tokens(w), fmt_tokens(free)));
        }
    }
    if let Some(note) = &view.note {
        if !note.trim().is_empty() {
            header.push_str(&format!(" · {note}"));
        }
    }
    let mut lines: Vec<String> = vec![header];
    let mut used_chars = 0usize;
    for (shown, e) in view.entries.iter().enumerate() {
        let flag = if e.protected { " [protected]" } else { "" };
        let line = format!("#{:<3} {:<9} {:<11} ~{:<6} {}{}", e.index, e.role, e.kind, fmt_tokens(e.tokens), e.preview, flag);
        if used_chars + line.chars().count() + 1 > MAX_CONTEXT_VIEW_CHARS && shown > 0 {
            lines.push(format!("… {} more message(s) not shown (view limit reached); editing by number still works.", len - shown));
            break;
        }
        used_chars += line.chars().count() + 1;
        lines.push(line);
    }
    let pf = view.protected_from;
    if pf <= len {
        let editable = pf.saturating_sub(1);
        if editable >= 1 {
            let mut start = 1;
            let mut ranges = Vec::new();
            for end in view.entries.iter().take(editable).filter(|e| e.protected).map(|e| e.index).chain([pf]) {
                if end > start {
                    ranges.push(format!("#{start}–#{}", end - 1));
                }
                start = end + 1;
            }
            let allowed = if ranges.is_empty() { "none".to_string() } else { ranges.join(", ") };
            lines.push(format!("Editable: {allowed}. Protected (current turn): #{pf}–#{len}. The active request is also protected."));
        } else {
            lines.push(format!("Editable: none yet (the whole current turn, #{pf}–#{len}, is protected)."));
        }
    }
    lines.push(
        "Edit with {\"action\":\"drop\",\"from\":A,\"to\":B} or {\"action\":\"replace\",\"from\":A,\"to\":B,\"summary\":\"...\"} (inclusive, 1-based). Keep a tool-call message and its tool-result message in the same range; drop must leave a user instruction in context, replace inserts your summary as a user message. Edits apply from your next model call and persist in this session; optional and in-memory (no files change)."
            .to_string(),
    );
    lines.join("\n")
}

/// The `context` tool: inspect and curate the model's own conversation window.
pub struct ContextTool;

#[async_trait]
impl Tool for ContextTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "context".to_string(),
            description: "Inspect or curate your own conversation context (model-managed context). \
                action=view lists the messages sent to you with 1-based numbers, rough token counts and short previews. \
                action=drop removes messages #from..#to (inclusive) from what is sent on your next call; \
                action=replace removes them and inserts your short `summary` instead (keep the gist of old turns while freeing tokens). \
                Rules: the current user request, the latest assistant message and anything after it (the current turn) are protected; a tool-call message and its tool-result message must be edited in the same range; after a drop at least one user instruction must remain (otherwise use replace). \
                Edits only affect this session's context (no files change), take effect on your next model call and are recorded in the session log. \
                Use it when old tool output or stale discussion is bloating the context or distracting you."
                .to_string(),
            schema: schema_object(
                json!({
                    "action": {
                        "type": "string",
                        "enum": ["view", "drop", "replace"],
                        "description": "view (list messages), drop (remove a range) or replace (remove a range and insert summary)"
                    },
                    "from": {"type": "integer", "description": "First message number (1-based, inclusive; from action=view)"},
                    "to": {"type": "integer", "description": "Last message number (1-based, inclusive; from action=view)"},
                    "summary": {"type": "string", "description": "Replacement summary for action=replace (non-empty, <= 4000 chars)"}
                }),
                &["action"],
            ),
            read_only: true,
            parallel_safe: false,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(state) = &ctx.context_state else {
            return ToolResult::error(&call.id, "context: model-managed context is not available in this run (no context state was attached)");
        };
        let view = match state.lock() {
            Ok(g) => g.clone(),
            Err(_) => return ToolResult::error(&call.id, "context: context state is unavailable"),
        };
        let action = arg_str(&call.arguments, "action").unwrap_or_else(|| "view".to_string());
        match action.as_str() {
            "view" => ToolResult::ok(&call.id, render_context_view(&view)),
            "drop" | "replace" => {
                let from = call.arguments.get("from").and_then(|v| v.as_u64());
                let to = call.arguments.get("to").and_then(|v| v.as_u64());
                let (Some(from), Some(to)) = (from, to) else {
                    return ToolResult::error(&call.id, format!("context: `{action}` needs integer `from` and `to` (call action=view for message numbers)"));
                };
                let from = from as usize;
                let to = to as usize;
                let summary = if action == "replace" { Some(arg_str(&call.arguments, "summary").unwrap_or_default()) } else { None };
                if let Err(e) = validate_context_edit(&view, from, to, summary.as_deref()) {
                    return ToolResult::error(&call.id, format!("context: {e}"));
                }
                let Some(ops) = &ctx.context_ops else {
                    return ToolResult::error(&call.id, "context: context edits are not available in this run");
                };
                let mut guard = match ops.lock() {
                    Ok(g) => g,
                    Err(_) => return ToolResult::error(&call.id, "context: context edit queue is unavailable"),
                };
                if !guard.is_empty() {
                    return ToolResult::error(
                        &call.id,
                        "context: another context edit is already queued for this step; inspect with action=view in a later step before editing again",
                    );
                }
                let dropped = to - from + 1;
                let msg = match summary {
                    Some(s) => {
                        let trimmed = s.trim().to_string();
                        let chars = trimmed.chars().count();
                        guard.push(ContextOp::Replace { from, to, summary: trimmed, call_id: call.id.clone() });
                        format!(
                            "context: replaced messages #{from}–#{to} ({dropped} message(s)) with a {chars}-char summary written by you. It becomes a user message named `[context edit] ...` on your next model call; the replaced messages will not be sent."
                        )
                    }
                    None => {
                        guard.push(ContextOp::Drop { from, to, call_id: call.id.clone() });
                        format!(
                            "context: dropped messages #{from}–#{to} ({dropped} message(s)) from the context sent on your next model call. They remain in the session log; the edit persists for this session."
                        )
                    }
                };
                ToolResult::ok(&call.id, msg)
            }
            other => ToolResult::error(&call.id, format!("context: unknown action `{other}` (expected view, drop or replace)")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view_of(visible: Vec<Message>, window: Option<u64>) -> ContextView {
        ContextView::build(&visible, window, &|m| m.text().chars().count() as u64 / 4 + 1, None)
    }

    fn sample() -> ContextView {
        view_of(
            vec![
                Message::user("fix the failing test in lib.rs"), // #1
                Message::assistant(vec![Block::ToolCall { id: "c1".into(), name: "read".into(), arguments: json!({"path": "lib.rs"}) }]), // #2
                Message::user_blocks(vec![Block::ToolResult { call_id: "c1".into(), content: vec![Block::text("fn add() {}")], is_error: false }]), // #3
                Message::assistant(vec![Block::text("I found the bug")]), // #4
                Message::user("continue"),                       // #5
                Message::assistant(vec![
                    Block::Text { text: "working".into() },
                    Block::ToolCall { id: "c2".into(), name: "context".into(), arguments: json!({}) },
                ]), // #6 (protected)
            ],
            Some(128_000),
        )
    }

    #[test]
    fn view_numbers_messages_and_protects_current_turn() {
        let v = sample();
        assert_eq!(v.entries.len(), 6);
        assert_eq!(v.entries[0].index, 1);
        assert_eq!(v.entries[0].role, "user");
        assert_eq!(v.entries[0].kind, "text");
        assert_eq!(v.entries[1].kind, "tool_call");
        assert_eq!(v.entries[1].call_ids, vec!["c1".to_string()]);
        assert_eq!(v.entries[2].kind, "tool_result");
        assert_eq!(v.entries[2].call_ids, vec!["c1".to_string()]);
        assert_eq!(v.protected_from, 6, "latest assistant message is protected from #6 on");
        assert!(v.entries[4].protected);
        assert!(v.entries[5].protected);
        let text = render_context_view(&v);
        assert!(text.contains("#1 "), "{text}");
        assert!(text.contains("[protected]"), "{text}");
        assert!(text.contains("Protected (current turn): #6–#6"), "{text}");
        assert!(text.contains("window 128k"), "window rendering: {text}");
    }

    #[test]
    fn validation_accepts_old_pairs_and_rejects_bad_ranges() {
        let v = sample();
        assert!(validate_context_edit(&v, 2, 3, None).is_ok(), "assistant call + its tool result together");
        assert!(validate_context_edit(&v, 1, 4, None).is_ok(), "old task + work");
        assert!(validate_context_edit(&v, 2, 2, None).is_err(), "call without its result");
        assert!(validate_context_edit(&v, 3, 3, None).is_err(), "result without its call");
        assert!(validate_context_edit(&v, 2, 4, None).is_ok(), "pair plus a later assistant message");
        assert!(validate_context_edit(&v, 1, 6, None).is_err(), "protected tail");
        assert!(validate_context_edit(&v, 6, 6, None).is_err(), "current assistant message protected");
        assert!(validate_context_edit(&v, 0, 1, None).is_err());
        assert!(validate_context_edit(&v, 3, 2, None).is_err());
        assert!(validate_context_edit(&v, 1, 5, None).is_err(), "dropping #1–#5 would remove the last user instruction");
        assert!(validate_context_edit(&v, 1, 5, Some("   ")).is_err(), "empty summary");
        assert!(validate_context_edit(&v, 1, 5, Some("Task: fix lib.rs; read lib.rs; found the bug.")).is_err());
        let long = "x".repeat(MAX_CONTEXT_EDIT_SUMMARY_CHARS + 1);
        assert!(validate_context_edit(&v, 1, 5, Some(&long)).is_err());
    }

    #[test]
    fn active_request_cannot_be_replaced_even_after_injected_notes() {
        let view =
            view_of(vec![Message::user("earlier"), Message::user("current"), Message::user("[verify gate] run tests"), Message::assistant(vec![])], None);
        for summary in [None, Some("replacement")] {
            assert!(validate_context_edit(&view, 1, 1, summary).is_ok());
            assert!(validate_context_edit(&view, 2, 2, summary).is_err());
        }
    }

    #[test]
    fn drop_keeps_user_text_when_a_newer_instruction_remains() {
        // #1 old task, #2 call, #3 result, #4 assistant, #5 newer user instruction, #6 current assistant.
        let v = sample();
        // Dropping #1 (old task) is fine because #5 is still a user instruction.
        assert!(validate_context_edit(&v, 1, 1, None).is_ok());
        // Dropping #1 and #5 without a summary leaves no user instruction -> rejected.
        let v2 = view_of(
            vec![
                Message::user("old task"),
                Message::assistant(vec![Block::text("old answer")]),
                Message::assistant(vec![Block::ToolCall { id: "c".into(), name: "context".into(), arguments: json!({}) }]),
            ],
            None,
        );
        assert!(validate_context_edit(&v2, 1, 2, None).is_err());
        assert!(validate_context_edit(&v2, 1, 2, Some("short summary")).is_err());
    }
}
