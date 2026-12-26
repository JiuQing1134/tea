//! Full-text search across headless/desktop/TUI session event logs
//! (`<workspace>/.tessera/sessions/*/events.jsonl`), inspired by Orca's
//! `orca search` session search: find earlier user prompts, assistant answers
//! and tool calls/results without an external index.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::SystemTime;

/// Max snippet length (characters).
pub const SNIPPET_MAX_CHARS: usize = 240;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionHit {
    pub session_id: String,
    pub seq: u64,
    /// user | assistant | tool | other
    pub kind: String,
    pub snippet: String,
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

/// Searchable text + kind for one event payload.
fn event_text(kind: &str, data: &serde_json::Value) -> Option<(String, &'static str)> {
    match kind {
        "message/user" | "turn/started" => {
            let text = data
                .get("content")
                .and_then(|v| v.as_str())
                .or_else(|| data.get("input").and_then(|v| v.as_str()))
                .unwrap_or("");
            if text.trim().is_empty() {
                None
            } else {
                Some((text.to_string(), "user"))
            }
        }
        "message/assistant" => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(blocks) = data.get("blocks").and_then(|b| b.as_array()) {
                for b in blocks {
                    if let Some(t) = b.get("text").and_then(|t| t.as_str()) {
                        if !t.trim().is_empty() {
                            parts.push(t.to_string());
                        }
                    }
                }
            }
            if let Some(t) = data.get("text").and_then(|t| t.as_str()) {
                if parts.is_empty() && !t.trim().is_empty() {
                    parts.push(t.to_string());
                }
            }
            if parts.is_empty() {
                None
            } else {
                Some((parts.join(" "), "assistant"))
            }
        }
        "turn/ended" => {
            let t = data.get("text").and_then(|t| t.as_str()).unwrap_or("");
            if let Some(c) = data
                .get("checkpoint")
                .and_then(|c| c.get("summary"))
                .and_then(|s| s.as_str())
            {
                let mut s = c.to_string();
                if !t.trim().is_empty() {
                    s.push(' ');
                    s.push_str(t);
                }
                if !s.trim().is_empty() {
                    return Some((s, "assistant"));
                }
            }
            if t.trim().is_empty() {
                None
            } else {
                Some((t.to_string(), "assistant"))
            }
        }
        "tool/call" => {
            let name = data.get("name").and_then(|n| n.as_str()).unwrap_or("tool");
            let args = data
                .get("args")
                .map(|a| a.to_string())
                .unwrap_or_default();
            Some((format!("{name} {args}"), "tool"))
        }
        "tool/result" => {
            let mut s = String::new();
            if let Some(p) = data.get("preview").and_then(|p| p.as_str()) {
                s.push_str(p);
            }
            if let Some(e) = data.get("stderr_head").and_then(|e| e.as_str()) {
                if !e.trim().is_empty() {
                    s.push(' ');
                    s.push_str(e);
                }
            }
            if s.trim().is_empty() {
                None
            } else {
                Some((s, "tool"))
            }
        }
        _ => None,
    }
}

fn make_snippet(text: &str, token: &str) -> Option<String> {
    let normalized = collapse_ws(text);
    if normalized.is_empty() {
        return None;
    }
    let lower = normalized.to_lowercase();
    let display = if lower.len() == normalized.len() { normalized.as_str() } else { lower.as_str() };
    let pos = lower.find(token)?;
    let char_pos = lower[..pos].chars().count();
    let chars: Vec<char> = display.chars().collect();
    let before = 80usize;
    let start = char_pos.saturating_sub(before);
    let end = (char_pos + token.chars().count() + 100).min(chars.len());
    let mut snip = String::new();
    if start > 0 {
        snip.push('…');
    }
    snip.extend(&chars[start..end]);
    if end < chars.len() {
        snip.push('…');
    }
    if snip.chars().count() > SNIPPET_MAX_CHARS {
        snip = snip.chars().take(SNIPPET_MAX_CHARS - 1).collect::<String>() + "…";
    }
    Some(snip)
}

fn search_session_file(path: &Path, session_id: &str, tokens: &[String], lower_tokens: &[String], out: &mut Vec<SessionHit>, limit: usize) {
    let Ok(content) = std::fs::read_to_string(path) else { return };
    for (idx, line) in content.lines().enumerate() {
        if out.len() >= limit {
            return;
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let kind = v
            .get("type")
            .or_else(|| v.get("kind"))
            .and_then(|k| k.as_str())
            .unwrap_or("");
        let Some(data) = v.get("data") else { continue };
        let Some((text, display_kind)) = event_text(kind, data) else { continue };
        let lowered = text.to_lowercase();
        if !tokens.iter().all(|t| lowered.contains(t.as_str())) {
            continue;
        }
        let _ = lower_tokens;
        if let Some(snippet) = make_snippet(&text, &tokens[0]) {
            let seq = v
                .get("seq")
                .and_then(|s| s.as_u64())
                .unwrap_or((idx + 1) as u64);
            out.push(SessionHit {
                session_id: session_id.to_string(),
                seq,
                kind: display_kind.to_string(),
                snippet,
            });
        }
    }
}

/// Search all sessions under `<workspace>/.tessera/sessions/*/events.jsonl`.
/// Query tokens are whitespace-separated and ANDed, case-insensitive.
/// Sessions are ordered newest-first (by events.jsonl mtime); hits within a
/// session by ascending `seq`. An empty query returns no hits.
pub fn search_sessions(workspace: &Path, query: &str, limit: usize) -> Vec<SessionHit> {
    let limit = limit.clamp(1, 500);
    let tokens: Vec<String> = query.split_whitespace().map(|t| t.to_lowercase()).collect();
    if tokens.is_empty() {
        return Vec::new();
    }
    let dir = workspace.join(".tessera").join("sessions");
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
    // (mtime, session_id, events_path)
    let mut sessions: Vec<(SystemTime, String, std::path::PathBuf)> = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let events = p.join("events.jsonl");
        if !events.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else { continue };
        let mtime = std::fs::metadata(&events)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        sessions.push((mtime, name.to_string(), events));
    }
    sessions.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut out: Vec<SessionHit> = Vec::new();
    for (_, sid, events) in sessions {
        if out.len() >= limit {
            break;
        }
        let mut hits: Vec<SessionHit> = Vec::new();
        search_session_file(&events, &sid, &tokens, &tokens, &mut hits, limit - out.len());
        hits.sort_by_key(|h| h.seq);
        out.extend(hits);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tessera_session_search_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_session(root: &Path, sid: &str, lines: &[&str]) {
        let dir = root.join(".tessera/sessions").join(sid);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("events.jsonl"), lines.join("\n") + "\n").unwrap();
    }

    #[test]
    fn searches_user_assistant_and_tool_events_with_snippets() {
        let root = tmp("basic");
        write_session(
            &root,
            "ses_alpha",
            &[
                r#"{"seq":1,"session_id":"ses_alpha","type":"session/created","data":{"cwd":"/w"}}"#,
                r#"{"seq":2,"session_id":"ses_alpha","type":"message/user","data":{"content":"Please refactor the cache layer and add tests"}}"#,
                r#"{"seq":3,"session_id":"ses_alpha","type":"message/assistant","data":{"blocks":[{"type":"text","text":"I will update the cache prefix logic and run cargo test."}]}}"#,
                r#"{"seq":4,"session_id":"ses_alpha","type":"tool/call","data":{"call_id":"c1","name":"shell","args":{"command":"cargo test cache"}}}"#,
                r#"{"seq":5,"session_id":"ses_alpha","type":"tool/result","data":{"call_id":"c1","preview":"test cache::prefix ... ok","status":"ok"}}"#,
                r#"not json at all"#,
            ],
        );
        let hits = search_sessions(&root, "cache", 20);
        assert_eq!(hits.len(), 4, "{hits:?}");
        assert_eq!(hits[0].seq, 2);
        assert_eq!(hits[0].kind, "user");
        assert!(hits[0].snippet.contains("cache layer"), "{}", hits[0].snippet);
        assert_eq!(hits[1].seq, 3);
        assert_eq!(hits[1].kind, "assistant");
        assert_eq!(hits[2].kind, "tool");
        assert_eq!(hits[3].kind, "tool");
        // ANDed tokens.
        let hits = search_sessions(&root, "cache prefix", 20);
        // assistant text (seq 3) and the tool result preview (seq 5) both match.
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].seq, 3);
        assert_eq!(hits[1].seq, 5);
        // Case-insensitive.
        assert_eq!(search_sessions(&root, "CACHE", 20).len(), 4);
        // Empty query → no hits; limit respected.
        assert!(search_sessions(&root, "  ", 20).is_empty());
        assert_eq!(search_sessions(&root, "cache", 2).len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn orders_newest_session_first_and_ignores_missing_workspace() {
        let root = tmp("order");
        write_session(
            &root,
            "ses_old",
            &[r#"{"seq":1,"type":"message/user","data":{"content":"needle in old session"}}"#],
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
        write_session(
            &root,
            "ses_new",
            &[r#"{"seq":1,"type":"message/user","data":{"content":"needle in new session"}}"#],
        );
        let hits = search_sessions(&root, "needle", 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].session_id, "ses_new");
        assert_eq!(hits[1].session_id, "ses_old");
        // Missing workspace is empty, not an error.
        let missing = root.join("does-not-exist");
        assert!(search_sessions(&missing, "needle", 10).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn long_text_is_collapsed_and_capped() {
        let root = tmp("snippet");
        let long = format!("start\n\n  some   whitespace   needle-in-the-middle {} end", "x".repeat(600));
        let line = serde_json::json!({"seq":7,"type":"message/user","data":{"content": long}}).to_string();
        write_session(&root, "ses_long", &[&line]);
        let hits = search_sessions(&root, "needle-in-the-middle", 5);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.chars().count() <= SNIPPET_MAX_CHARS);
        assert!(hits[0].snippet.contains("needle-in-the-middle"));
        assert!(!hits[0].snippet.contains('\n'));
        assert!(hits[0].snippet.ends_with('…'));
        let _ = std::fs::remove_dir_all(&root);
    }
}
