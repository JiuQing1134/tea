//! Evidence-preserving deterministic compaction (M1, §13.5, upgraded in Phase 0).
//!
//! Instead of asking an LLM to summarize (lossy, extra call, cache-breaking),
//! the older part of the conversation is folded into a structured 9-section
//! checkpoint (openclaw layout, deterministic fallback):
//!   Goal / Pending asks / In progress / Next / Done / Decisions /
//!   Constraints / Exact identifiers / Unverified
//! The most recent turns stay verbatim and the message sequence remains valid
//! (no orphan tool results; cuts happen only at assistant turn boundaries).

use serde::{Deserialize, Serialize};
use tessera_protocol::{Block, Message, Role};

pub const DEFAULT_KEEP_RECENT: usize = 8;
const MAX_SUMMARY_LINE_CHARS: usize = 240;
const MAX_ITEMS_PER_SECTION: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRecord {
    pub tool: String,
    pub target: String,
    pub outcome: String,
    pub detail: String,
}

/// Structured compaction checkpoint (9 sections). Stored in events
/// (`context/checkpoint`) so a resumed session can reuse the ledger verbatim.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub goal: String,
    pub pending_asks: Vec<String>,
    pub in_progress: Vec<String>,
    pub next: Vec<String>,
    pub done: Vec<String>,
    pub decisions: Vec<String>,
    pub constraints: Vec<String>,
    pub exact_identifiers: Vec<String>,
    pub unverified: Vec<String>,
}

impl Checkpoint {
    pub fn render(&self) -> String {
        let section = |title: &str, items: &[String]| -> String {
            let mut out = format!("## {title}\n");
            if items.is_empty() {
                out.push_str("- (none)\n");
            } else {
                for it in items {
                    out.push_str(&format!("- {it}\n"));
                }
            }
            out
        };
        let mut out = String::new();
        out.push_str("## Goal\n");
        if self.goal.trim().is_empty() {
            out.push_str("(none)\n");
        } else {
            out.push_str(self.goal.trim());
            out.push('\n');
        }
        out.push_str(&section("Pending asks", &self.pending_asks));
        out.push_str(&section("In progress", &self.in_progress));
        out.push_str(&section("Next", &self.next));
        out.push_str(&section("Done", &self.done));
        out.push_str(&section("Decisions", &self.decisions));
        out.push_str(&section("Constraints", &self.constraints));
        out.push_str(&section("Exact identifiers", &self.exact_identifiers));
        out.push_str(&section("Unverified", &self.unverified));
        out.trim_end().to_string()
    }

    pub fn section_titles() -> [&'static str; 9] {
        [
            "Goal",
            "Pending asks",
            "In progress",
            "Next",
            "Done",
            "Decisions",
            "Constraints",
            "Exact identifiers",
            "Unverified",
        ]
    }
}

#[derive(Debug, Clone)]
pub struct CompactionResult {
    pub messages: Vec<Message>,
    pub dropped_messages: usize,
    pub evidence: Vec<EvidenceRecord>,
    pub checkpoint: Checkpoint,
    pub summary: String,
    pub changed: bool,
}

fn truncate_chars(s: &str, max: usize) -> String {
    let one_line: String = s.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect();
    let trimmed = one_line.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max).collect();
    out.push('…');
    out
}

fn arg_target(args: &serde_json::Value) -> Option<String> {
    for key in ["path", "file", "command", "pattern", "query", "handle", "id", "name"] {
        if let Some(v) = args.get(key) {
            let s = match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            return Some(truncate_chars(&s, MAX_SUMMARY_LINE_CHARS));
        }
    }
    None
}

fn block_text(content: &[Block]) -> String {
    content
        .iter()
        .filter_map(|c| match c {
            Block::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !item.is_empty() && !list.iter().any(|x| x == &item) && list.len() < MAX_ITEMS_PER_SECTION {
        list.push(item);
    }
}

fn extract_exit_code(detail: &str) -> Option<String> {
    let idx = detail.find("exit_code=")?;
    let rest = &detail[idx + "exit_code=".len()..];
    let code: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect();
    if code.is_empty() || code == "-" {
        None
    } else {
        Some(code)
    }
}

/// Fold everything except the system prompt, the original task message and the
/// last `keep_recent` messages into a deterministic 9-section checkpoint.
pub fn compact(messages: &[Message], keep_recent: usize) -> CompactionResult {
    let unchanged = || CompactionResult {
        messages: messages.to_vec(),
        dropped_messages: 0,
        evidence: Vec::new(),
        checkpoint: Checkpoint::default(),
        summary: String::new(),
        changed: false,
    };

    // Task message = first plain user message (no tool results).
    let task_idx = messages.iter().position(|m| {
        m.role == Role::User && !m.content.iter().any(|b| matches!(b, Block::ToolResult { .. }))
    });
    let Some(task_idx) = task_idx else {
        return unchanged();
    };

    let head = &messages[..=task_idx];
    let rest = &messages[task_idx + 1..];
    if rest.len() <= keep_recent {
        return unchanged();
    }

    // Cut only at an assistant message boundary so tool_call/tool_result pairs
    // are never split.
    let mut cut = rest.len() - keep_recent;
    while cut > 0 && rest[cut].role != Role::Assistant {
        cut -= 1;
    }
    if cut == 0 {
        return unchanged();
    }
    let dropped = &rest[..cut];
    let kept = &rest[cut..];

    // Collect tool call metadata first, then pair results in order.
    let mut calls: std::collections::HashMap<String, (String, serde_json::Value)> =
        std::collections::HashMap::new();
    let mut evidence: Vec<EvidenceRecord> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut pending_asks: Vec<String> = Vec::new();
    let mut constraints: Vec<String> = Vec::new();

    for m in &messages[..task_idx] {
        if m.role == Role::System {
            for line in m.text().lines() {
                let t = line.trim();
                if t.starts_with("- ") || t.to_lowercase().contains("never") || t.to_lowercase().contains("must") {
                    push_unique(&mut constraints, truncate_chars(t, MAX_SUMMARY_LINE_CHARS));
                }
            }
        }
    }

    for m in dropped {
        for b in &m.content {
            match b {
                Block::ToolCall { id, name, arguments } => {
                    calls.insert(id.clone(), (name.clone(), arguments.clone()));
                }
                Block::Text { text } if m.role == Role::Assistant => {
                    let line = truncate_chars(text, MAX_SUMMARY_LINE_CHARS);
                    if !line.is_empty() && !notes.iter().any(|n| n == &line) {
                        notes.push(line);
                    }
                }
                Block::Text { text } if m.role == Role::User => {
                    // A dropped standalone user message (not task/tool results)
                    // is treated as an open ask until proven otherwise.
                    let line = truncate_chars(text, MAX_SUMMARY_LINE_CHARS);
                    if !line.is_empty() {
                        push_unique(&mut pending_asks, line);
                    }
                }
                Block::ToolResult { call_id, content, is_error } => {
                    let (tool, args) = calls
                        .get(call_id)
                        .cloned()
                        .unwrap_or_else(|| ("unknown".to_string(), serde_json::Value::Null));
                    let target = arg_target(&args).unwrap_or_else(|| "∅".to_string());
                    let detail = truncate_chars(&block_text(content), 160);
                    evidence.push(EvidenceRecord {
                        tool,
                        target,
                        outcome: if *is_error { "error".to_string() } else { "ok".to_string() },
                        detail,
                    });
                }
                _ => {}
            }
        }
    }

    let goal = truncate_chars(&messages[task_idx].text(), 400);

    // Build the 9-section checkpoint deterministically.
    let mut checkpoint = Checkpoint { goal, ..Checkpoint::default() };
    checkpoint.pending_asks = pending_asks;
    checkpoint.constraints = constraints;
    for e in &evidence {
        let done_line = truncate_chars(
            &format!("{}({}) -> {}: {}", e.tool, e.target, e.outcome, e.detail),
            MAX_SUMMARY_LINE_CHARS,
        );
        if e.outcome == "ok" {
            push_unique(&mut checkpoint.done, done_line);
        } else {
            push_unique(&mut checkpoint.unverified, done_line);
        }
        let mut ident = format!("{}: {}", e.tool, e.target);
        if let Some(code) = extract_exit_code(&e.detail) {
            ident.push_str(&format!(" (exit_code={code})"));
        }
        push_unique(&mut checkpoint.exact_identifiers, truncate_chars(&ident, MAX_SUMMARY_LINE_CHARS));
    }
    for n in &notes {
        push_unique(&mut checkpoint.decisions, n.clone());
    }
    if let Some(last) = notes.last() {
        checkpoint.in_progress.push(last.clone());
    }
    if !checkpoint.unverified.is_empty() {
        checkpoint.next.push("resolve the failures listed under Unverified".to_string());
    }

    let mut summary = format!(
        "[compacted] {} earlier messages folded into a structured checkpoint (deterministic fallback; not an LLM summary).\n{}",
        dropped.len(),
        checkpoint.render()
    );
    // Keep the old evidence/notes markers easy to grep in logs/tests.
    if !evidence.is_empty() {
        summary.push_str("\n\n### Evidence ledger\n");
        for e in &evidence {
            summary.push_str(&format!(
                "- {}({}) -> {}: {}\n",
                e.tool, e.target, e.outcome, e.detail
            ));
        }
    }
    if !notes.is_empty() {
        summary.push_str("\n### Notes\n");
        for n in &notes {
            summary.push_str(&format!("- {n}\n"));
        }
    }
    let summary = summary.trim_end().to_string();

    let mut out: Vec<Message> = Vec::with_capacity(head.len() + kept.len());
    out.extend_from_slice(&head[..task_idx]);
    let mut task_msg = messages[task_idx].clone();
    task_msg.content.push(Block::text(summary.clone()));
    out.push(task_msg);
    out.extend_from_slice(kept);

    CompactionResult {
        messages: out,
        dropped_messages: dropped.len(),
        evidence,
        checkpoint,
        summary,
        changed: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tessera_protocol::Message;

    fn shell_pair(i: usize, cmd: &str, code: i32) -> Vec<Message> {
        let id = format!("c{i}");
        vec![
            Message::assistant(vec![
                Block::Reasoning { text: "secret reasoning".into(), signature: None },
                Block::text(format!("running step {i}")),
                Block::ToolCall {
                    id: id.clone(),
                    name: "shell".into(),
                    arguments: serde_json::json!({"command": cmd}),
                },
            ]),
            Message::user_blocks(vec![Block::ToolResult {
                call_id: id,
                content: vec![Block::text(format!(
                    "[shell: Error, exit_code={code}]\nfailed at line {i}"
                ))],
                is_error: code != 0,
            }]),
        ]
    }

    #[test]
    fn noop_when_short() {
        let msgs = vec![Message::system("sys"), Message::user("task")];
        let r = compact(&msgs, DEFAULT_KEEP_RECENT);
        assert!(!r.changed);
        assert_eq!(r.messages.len(), 2);
    }

    #[test]
    fn preserves_evidence_and_pairing() {
        let mut msgs = vec![Message::system("sys"), Message::user("fix the build")];
        for i in 0..8 {
            msgs.extend(shell_pair(i, &format!("cargo test --test t{i}"), if i == 3 { 101 } else { 0 }));
        }
        msgs.insert(
            2,
            Message::assistant(vec![
                Block::ToolCall {
                    id: "r1".into(),
                    name: "read".into(),
                    arguments: serde_json::json!({"path": "src/main.rs"}),
                },
                Block::ToolCall {
                    id: "e1".into(),
                    name: "edit".into(),
                    arguments: serde_json::json!({"path": "src/lib.rs"}),
                },
            ]),
        );
        msgs.insert(
            3,
            Message::user_blocks(vec![
                Block::ToolResult {
                    call_id: "r1".into(),
                    content: vec![Block::text("1 fn main() {}")],
                    is_error: false,
                },
                Block::ToolResult {
                    call_id: "e1".into(),
                    content: vec![Block::text("edited")],
                    is_error: false,
                },
            ]),
        );

        let before_len = msgs.len();
        let r = compact(&msgs, 4);
        assert!(r.changed);
        assert!(r.dropped_messages > 0);
        assert!(r.messages.len() < before_len);
        assert_eq!(r.messages[0].role, Role::System);
        assert_eq!(r.messages[1].role, Role::User);
        let task_text = r.messages[1].text();
        assert!(task_text.contains("fix the build"));
        assert!(task_text.contains("[compacted]"));
        assert!(task_text.contains("read(src/main.rs)"));
        assert!(task_text.contains("edit(src/lib.rs)"));
        assert!(task_text.contains("cargo test --test t0"));
        assert!(task_text.contains("exit_code=101"));
        assert!(task_text.contains("running step 0"));
        assert!(!task_text.contains("secret reasoning"));

        // 9-section structured checkpoint (openclaw layout).
        for title in Checkpoint::section_titles() {
            assert!(task_text.contains(&format!("## {title}")), "missing section {title}");
        }
        assert_eq!(r.checkpoint.goal, "fix the build");
        assert!(r.checkpoint.exact_identifiers.iter().any(|x| x == "read: src/main.rs"));
        assert!(r
            .checkpoint
            .exact_identifiers
            .iter()
            .any(|x| x.contains("cargo test --test t3") && x.contains("exit_code=101")));
        assert!(r.checkpoint.unverified.iter().any(|x| x.contains("failed at line 3")));
        assert!(r.checkpoint.done.iter().any(|x| x.contains("src/main.rs")));

        // Validity: every tool result has a matching earlier tool call.
        let mut seen_calls = std::collections::HashSet::new();
        for m in &r.messages {
            for b in &m.content {
                match b {
                    Block::ToolCall { id, .. } => {
                        seen_calls.insert(id.clone());
                    }
                    Block::ToolResult { call_id, .. } => {
                        assert!(seen_calls.contains(call_id), "orphan tool result {call_id}");
                    }
                    _ => {}
                }
            }
        }
        let last = r.messages.last().unwrap();
        assert!(last.text().contains("exit_code=0") || last.content.iter().any(|b| matches!(b, Block::ToolResult { .. })));
    }

    #[test]
    fn deterministic_output() {
        let mut msgs = vec![Message::system("sys"), Message::user("task")];
        for i in 0..10 {
            msgs.extend(shell_pair(i, "cargo check", 0));
        }
        let a = compact(&msgs, 4);
        let b = compact(&msgs, 4);
        assert_eq!(a.summary, b.summary);
        assert_eq!(a.evidence, b.evidence);
        assert_eq!(a.checkpoint, b.checkpoint);
    }
}
