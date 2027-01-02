//! `te sessions export`: render a session event log as one self-contained,
//! offline HTML page (borrowed from microsoft/FreeHand's `/export`: a single file
//! with inline CSS, no scripts and no external requests).
//!
//! Safety: every piece of session content is HTML-escaped before rendering;
//! markdown links are turned into anchors only for `http(s)://` URLs — local or
//! other-scheme links keep their words only (no `file://`, `javascript:` or
//! relative hrefs are emitted).

use std::collections::{HashMap, HashSet};
use tea_protocol::{Block, Event, ToolResult};

/// Characters of tool output / arguments kept in the HTML (the rest is elided).
const MAX_TOOL_PREVIEW_CHARS: usize = 3000;
const MAX_ARGS_CHARS: usize = 2000;
const MAX_SUMMARY_CHARS: usize = 1500;

/// Escape text for HTML element content and double-quoted attributes.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Truncate by characters, appending a note with the original length.
fn clip(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}\n… (truncated, {n} chars total)")
}

fn one_line(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let mut t: String = flat.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

fn is_http_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://")) && !lower.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Inline markdown: `code`, **bold**, [text](http(s) url); everything is escaped.
fn inline(raw: &str) -> String {
    let mut out = String::new();
    let mut i = 0usize;
    while i < raw.len() {
        let rest = &raw[i..];
        let c = rest.chars().next().unwrap();
        if c == '`' {
            if let Some(end) = rest[1..].find('`') {
                out.push_str("<code>");
                out.push_str(&esc(&rest[1..1 + end]));
                out.push_str("</code>");
                i += 1 + end + 1;
                continue;
            }
        } else if let Some(stripped) = rest.strip_prefix("**") {
            if let Some(end) = stripped.find("**") {
                let inner = &stripped[..end];
                if !inner.is_empty() {
                    out.push_str("<strong>");
                    out.push_str(&inline(inner));
                    out.push_str("</strong>");
                    i += 2 + end + 2;
                    continue;
                }
            }
        } else if c == '[' {
            if let Some(close) = rest.find("](") {
                if let Some(paren) = rest[close + 2..].find(')') {
                    let text = &rest[1..close];
                    let url = rest[close + 2..close + 2 + paren].trim();
                    if is_http_url(url) {
                        out.push_str("<a href=\"");
                        out.push_str(&esc(url));
                        out.push_str("\" target=\"_blank\" rel=\"noopener noreferrer\">");
                        out.push_str(&inline(text));
                        out.push_str("</a>");
                    } else {
                        // Local paths and other schemes: keep the words only.
                        out.push_str(&inline(text));
                    }
                    i += close + 2 + paren + 1;
                    continue;
                }
            }
        }
        out.push_str(&esc(&c.to_string()));
        i += c.len_utf8();
    }
    out
}

fn is_heading(t: &str) -> bool {
    let hashes = t.chars().take_while(|c| *c == '#').count();
    (1..=6).contains(&hashes) && t[hashes..].starts_with(' ')
}

fn ordered_item(t: &str) -> Option<&str> {
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let rest = &t[digits..];
    rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") "))
}

/// Small, dependency-free markdown renderer for chat text: fenced code blocks,
/// headings, lists, blockquotes, inline code/bold/links, paragraphs.
/// All text is escaped; raw HTML in the input is shown literally.
pub fn render_markdown(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut html = String::new();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim().to_string();
            let mut code: Vec<&str> = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with("```") {
                code.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1; // closing fence
            }
            let cls = if lang.is_empty() { String::new() } else { format!(" class=\"lang-{}\"", esc(&lang)) };
            html.push_str(&format!("<pre class=\"code\"><code{cls}>{}</code></pre>\n", esc(&code.join("\n"))));
            continue;
        }
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if is_heading(trimmed) {
            let hashes = trimmed.chars().take_while(|c| *c == '#').count();
            let level = (hashes + 1).min(6);
            let content = trimmed[hashes..].trim();
            html.push_str(&format!("<h{level}>{}</h{level}>\n", inline(content)));
            i += 1;
            continue;
        }
        let bare = trimmed.trim_end();
        if bare == "---" || bare == "***" || bare == "___" {
            html.push_str("<hr>\n");
            i += 1;
            continue;
        }
        if let Some(first) = trimmed.strip_prefix("> ") {
            let mut quoted = vec![first.to_string()];
            i += 1;
            while i < lines.len() {
                if let Some(rest) = lines[i].trim_start().strip_prefix("> ") {
                    quoted.push(rest.to_string());
                    i += 1;
                } else {
                    break;
                }
            }
            html.push_str(&format!("<blockquote><p>{}</p></blockquote>\n", inline(&quoted.join(" "))));
            continue;
        }
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            html.push_str("<ul>\n");
            while i < lines.len() {
                let t = lines[i].trim_start();
                let item = t.strip_prefix("- ").or_else(|| t.strip_prefix("* "));
                match item {
                    Some(text) => {
                        html.push_str(&format!("<li>{}</li>\n", inline(text)));
                        i += 1;
                    }
                    None => break,
                }
            }
            html.push_str("</ul>\n");
            continue;
        }
        if ordered_item(trimmed).is_some() {
            html.push_str("<ol>\n");
            while i < lines.len() {
                let t = lines[i].trim_start();
                match ordered_item(t) {
                    Some(text) => {
                        html.push_str(&format!("<li>{}</li>\n", inline(text)));
                        i += 1;
                    }
                    None => break,
                }
            }
            html.push_str("</ol>\n");
            continue;
        }
        // Paragraph: consecutive plain lines, joined with spaces.
        let mut para: Vec<&str> = Vec::new();
        while i < lines.len() {
            let l = lines[i];
            let t = l.trim_start();
            if t.is_empty()
                || t.starts_with("```")
                || t.starts_with("> ")
                || t.starts_with("- ")
                || t.starts_with("* ")
                || is_heading(t)
                || ordered_item(t).is_some()
            {
                break;
            }
            para.push(l.trim());
            i += 1;
        }
        if para.is_empty() {
            // Safety valve: never loop forever on an unexpected line shape.
            para.push(trimmed);
            i += 1;
        }
        html.push_str(&format!("<p>{}</p>\n", inline(&para.join(" "))));
    }
    html
}

/// Sanitize the base file name used when `--out` is omitted.
pub fn safe_export_name(session_id: &str, session_arg: &str) -> String {
    let clean = |raw: &str| -> String {
        let cleaned: String = raw.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' }).collect();
        cleaned.trim_matches('.').chars().take(80).collect()
    };
    let from_id = clean(session_id);
    if !from_id.is_empty() {
        return from_id;
    }
    let from_arg = clean(session_arg);
    if from_arg.is_empty() {
        "session".to_string()
    } else {
        from_arg
    }
}

fn s<'a>(v: &'a serde_json::Value, key: &str) -> &'a str {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}

fn n(v: &serde_json::Value, key: &str) -> u64 {
    v.get(key).and_then(|x| x.as_u64()).unwrap_or(0)
}

/// Render the whole session as one self-contained HTML document.
pub fn render_session_html(session_id: &str, events: &[Event]) -> String {
    let mut model = String::new();
    let mut provider = String::new();
    let mut cwd = String::new();
    let mut title = String::new();
    let (mut in_tokens, mut out_tokens, mut cache_read, mut cache_write) = (0u64, 0u64, 0u64, 0u64);
    let mut turns = 0usize;
    let mut tool_calls = 0usize;
    for e in events {
        match e.kind.as_str() {
            "session/created" | "session/resumed" => {
                if !s(&e.data, "model").is_empty() {
                    model = s(&e.data, "model").to_string();
                }
                if !s(&e.data, "provider").is_empty() {
                    provider = s(&e.data, "provider").to_string();
                }
                if !s(&e.data, "cwd").is_empty() {
                    cwd = s(&e.data, "cwd").to_string();
                }
            }
            "message/user" if title.is_empty() => {
                let content = s(&e.data, "content");
                if !content.trim().is_empty() {
                    title = one_line(content, 84);
                }
            }
            "usage/reported" => {
                in_tokens += n(&e.data, "input_tokens");
                out_tokens += n(&e.data, "output_tokens");
                cache_read += n(&e.data, "cache_read_tokens");
                cache_write += n(&e.data, "cache_creation_tokens");
            }
            "turn/started" => turns += 1,
            "tool/call" => tool_calls += 1,
            _ => {}
        }
    }
    if title.is_empty() {
        title = format!("Session {session_id}");
    }
    let created = events.first().map(|e| e.ts.as_str()).unwrap_or("");
    let last_ts = events.last().map(|e| e.ts.as_str()).unwrap_or("");
    let total_in = in_tokens + cache_read + cache_write;

    let mut meta: Vec<(String, String)> = Vec::new();
    meta.push(("Session".into(), format!("<code>{}</code>", esc(session_id))));
    let model_line = match (model.is_empty(), provider.is_empty()) {
        (false, false) => format!("{} · {}", esc(&model), esc(&provider)),
        (false, true) => esc(&model),
        (true, false) => esc(&provider),
        (true, true) => "—".to_string(),
    };
    meta.push(("Model".into(), model_line));
    if !cwd.is_empty() {
        meta.push(("Workspace".into(), format!("<code>{}</code>", esc(&cwd))));
    }
    if !created.is_empty() {
        meta.push(("Started".into(), esc(created)));
    }
    if !last_ts.is_empty() && last_ts != created {
        meta.push(("Last activity".into(), esc(last_ts)));
    }
    meta.push(("Events".into(), events.len().to_string()));
    meta.push(("Turns".into(), turns.to_string()));
    meta.push(("Tool calls".into(), tool_calls.to_string()));
    if total_in + out_tokens > 0 {
        let mut tok = format!("in {} · out {}", total_in, out_tokens);
        if cache_read + cache_write > 0 {
            tok.push_str(&format!(" (cache read {} · cache write {})", cache_read, cache_write));
        }
        meta.push(("Tokens".into(), tok));
    }

    let mut body = String::new();
    let mut call_info: HashMap<String, (String, serde_json::Value)> = HashMap::new();
    let mut call_order: Vec<String> = Vec::new();
    let mut answered: HashSet<String> = HashSet::new();

    for e in events {
        let seq = e.seq;
        let ts = esc(&e.ts);
        match e.kind.as_str() {
            "message/user" => {
                let content = s(&e.data, "content");
                body.push_str(&format!(
                    "<article class=\"ev ev-user\" id=\"e{seq}\"><div class=\"ev-head\"><span class=\"who\">User</span><span class=\"ts\">{ts}</span></div><div class=\"md\">{}</div></article>\n",
                    render_markdown(content)
                ));
            }
            "message/assistant" => {
                let blocks: Vec<Block> = e.data.get("blocks").cloned().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
                let stop = s(&e.data, "stop_reason");
                let mut parts = String::new();
                for b in &blocks {
                    match b {
                        Block::Reasoning { text, .. } => {
                            if !text.trim().is_empty() {
                                parts.push_str(&format!(
                                    "<details class=\"reasoning\"><summary>Reasoning</summary><div class=\"md\">{}</div></details>\n",
                                    render_markdown(text)
                                ));
                            }
                        }
                        Block::Text { text } => {
                            if !text.trim().is_empty() {
                                parts.push_str(&format!("<div class=\"md\">{}</div>\n", render_markdown(text)));
                            }
                        }
                        Block::ToolCall { id, name, arguments } => {
                            if !call_info.contains_key(id) {
                                call_order.push(id.clone());
                            }
                            call_info.insert(id.clone(), (name.clone(), arguments.clone()));
                        }
                        Block::RedactedReasoning { .. } | Block::ToolResult { .. } | Block::Image { .. } => {}
                    }
                }
                if !parts.trim().is_empty() {
                    let stop_note = if stop.is_empty() { String::new() } else { format!("<span class=\"tag\">{}</span>", esc(stop)) };
                    body.push_str(&format!(
                        "<article class=\"ev ev-assistant\" id=\"e{seq}\"><div class=\"ev-head\"><span class=\"who\">Assistant</span>{stop_note}<span class=\"ts\">{ts}</span></div>{parts}</article>\n"
                    ));
                }
            }
            "tool/call" => {
                let id = s(&e.data, "call_id").to_string();
                let name = s(&e.data, "name").to_string();
                let args = e.data.get("args").cloned().unwrap_or(serde_json::Value::Null);
                if !id.is_empty() {
                    if !call_info.contains_key(&id) {
                        call_order.push(id.clone());
                    }
                    call_info.insert(id, (name, args));
                }
            }
            "tool/result" => {
                if let Ok(tr) = serde_json::from_value::<ToolResult>(e.data.clone()) {
                    answered.insert(tr.call_id.clone());
                    body.push_str(&render_tool_card(seq, &ts, &tr, call_info.get(&tr.call_id)));
                }
            }
            "ptc/dispatch" => {
                // Nested tool call made by a `run_code` program (PTC mode):
                // rendered as a compact note card so exported sessions show
                // every sub-call that ran, even though only the outer
                // `run_code` call appears in the model transcript.
                let tool = s(&e.data, "tool");
                let call_id = s(&e.data, "call_id");
                let status = e.data.get("result").and_then(|r| r.get("status")).and_then(|v| v.as_str()).unwrap_or("unknown");
                let ok = status == "ok";
                let mut detail = format!("<p><code>tools.{}</code> · {} · {}</p>", esc(tool), esc(call_id), esc(status));
                if let Some(preview) = e.data.get("result").and_then(|r| r.get("preview")).and_then(|v| v.as_str()) {
                    if !preview.trim().is_empty() {
                        detail.push_str(&format!("<pre class=\"code small\">{}</pre>", esc(&clip(preview, 1500))));
                    }
                }
                body.push_str(&note_card(seq, &ts, if ok { "ok" } else { "err" }, &format!("PTC dispatch · {}", esc(tool)), &detail));
            }
            "plan/updated" => {
                let goal = s(&e.data, "goal");
                let steps: Vec<String> = e
                    .data
                    .get("steps")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let crit: Vec<String> = e
                    .data
                    .get("done_criteria")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let mut inner = String::new();
                if !goal.is_empty() {
                    inner.push_str(&format!("<p><strong>Goal:</strong> {}</p>\n", inline(goal)));
                }
                if !steps.is_empty() {
                    inner.push_str("<ol>\n");
                    for st in steps {
                        inner.push_str(&format!("<li>{}</li>\n", inline(&st)));
                    }
                    inner.push_str("</ol>\n");
                }
                if !crit.is_empty() {
                    inner.push_str("<p><strong>Done criteria:</strong></p>\n<ul>\n");
                    for c in crit {
                        inner.push_str(&format!("<li>{}</li>\n", inline(&c)));
                    }
                    inner.push_str("</ul>\n");
                }
                body.push_str(&format!(
                    "<article class=\"ev ev-note\" id=\"e{seq}\"><div class=\"ev-head\"><span class=\"who\">Plan</span><span class=\"ts\">{ts}</span></div><div class=\"md\">{inner}</div></article>\n"
                ));
            }
            "plan/fallback" => {
                body.push_str(&note_card(seq, &ts, "note", "Plan fallback", &esc(s(&e.data, "error"))));
            }
            "verify/result" => {
                let passed = e.data.get("passed").and_then(|v| v.as_bool()).unwrap_or(false);
                let mut detail = String::new();
                if let Some(code) = e.data.get("exit_code").and_then(|v| v.as_i64()) {
                    detail.push_str(&format!("exit code {code}"));
                }
                let summary = s(&e.data, "summary");
                let detail_html = if summary.is_empty() {
                    esc(&detail)
                } else {
                    format!(
                        "{}<pre class=\"code small\">{}</pre>",
                        if detail.is_empty() { String::new() } else { format!("<p>{}</p>", esc(&detail)) },
                        esc(&clip(summary, MAX_SUMMARY_CHARS))
                    )
                };
                body.push_str(&note_card(seq, &ts, if passed { "ok" } else { "err" }, if passed { "Verify passed" } else { "Verify failed" }, &detail_html));
            }
            "turn/ended" => {
                let outcome = s(&e.data, "outcome");
                let verified = s(&e.data, "verified");
                let reason = s(&e.data, "reason");
                let mut line = format!("Turn ended · {}", esc(if outcome.is_empty() { "?" } else { outcome }));
                if !reason.is_empty() {
                    line.push_str(&format!(" · {}", esc(reason)));
                }
                if !verified.is_empty() {
                    line.push_str(&format!(" · verified: {}", esc(verified)));
                }
                body.push_str(&format!("<div class=\"turn-end\" id=\"e{seq}\"><span>{line}</span><span class=\"ts\">{ts}</span></div>\n"));
            }
            "context/compacted" => {
                let before = n(&e.data, "before_messages");
                let dropped = n(&e.data, "dropped_messages");
                let evidence = n(&e.data, "evidence_records");
                let mut d = format!("{before} → {} messages · {dropped} folded", before.saturating_sub(dropped));
                if e.data.get("llm_summary").and_then(|v| v.as_bool()).unwrap_or(false) {
                    d.push_str(" · LLM summary");
                }
                if let Some(r) = e.data.get("reason").and_then(|v| v.as_str()) {
                    d.push_str(&format!(" · reason: {}", esc(r)));
                }
                d.push_str(&format!(" · evidence records: {evidence}"));
                body.push_str(&note_card(seq, &ts, "note", "Context compacted", &d));
            }
            "context/edit" => {
                let action = s(&e.data, "action");
                let from = n(&e.data, "from");
                let to = n(&e.data, "to");
                let msgs = n(&e.data, "messages");
                let saved = n(&e.data, "tokens_saved_est");
                let d = if action == "replace" {
                    format!("replaced #{}–#{} ({} message(s)) with a {}-char summary · ~{} tokens saved", from, to, msgs, n(&e.data, "summary_chars"), saved)
                } else {
                    format!("dropped #{}–#{} ({} message(s)) · ~{} tokens saved", from, to, msgs, saved)
                };
                body.push_str(&note_card(seq, &ts, "note", "Context edited by model", &esc(&d)));
            }
            "subagent/started" => {
                let task = s(&e.data, "task");
                let d = format!("{} · max_steps {}", esc(&one_line(task, 200)), n(&e.data, "max_steps"));
                body.push_str(&note_card(seq, &ts, "note", "Subagent started", &d));
            }
            "subagent/ended" => {
                let mut d = format!("{} · {} step(s) · {} ms", esc(s(&e.data, "outcome")), n(&e.data, "steps"), n(&e.data, "duration_ms"));
                let tin = n(&e.data, "input_tokens") + n(&e.data, "cache_read_tokens") + n(&e.data, "cache_creation_tokens");
                let tout = n(&e.data, "output_tokens");
                if tin + tout > 0 {
                    d.push_str(&format!(" · in {tin} / out {tout} tokens"));
                }
                body.push_str(&note_card(seq, &ts, "note", "Subagent ended", &d));
            }
            "error" => {
                let scope = s(&e.data, "scope");
                let code = s(&e.data, "code");
                let msg = s(&e.data, "message");
                let title = match (scope.is_empty(), code.is_empty()) {
                    (false, false) => format!("Error · {scope}/{code}"),
                    (false, true) => format!("Error · {scope}"),
                    (true, false) => format!("Error · {code}"),
                    (true, true) => "Error".to_string(),
                };
                body.push_str(&note_card(seq, &ts, "err", &esc(&title), &esc(msg)));
            }
            _ => {}
        }
    }
    // Calls that never produced a result (crash / cancelled run) still get a card.
    for id in &call_order {
        if answered.contains(id) {
            continue;
        }
        if let Some((name, args)) = call_info.get(id) {
            body.push_str(&format!(
                "<article class=\"ev ev-tool pending\"><div class=\"ev-head\"><span class=\"tool-name\">{}</span><span class=\"badge\">no result</span></div><details class=\"args\"><summary>Arguments</summary><pre class=\"code small\">{}</pre></details></article>\n",
                esc(name),
                esc(&clip(&pretty_json(args), MAX_ARGS_CHARS))
            ));
        }
    }

    let meta_html: String = meta.iter().map(|(k, v)| format!("<div><dt>{}</dt><dd>{}</dd></div>", esc(k), v)).collect::<Vec<_>>().join("");

    let mut deliverables_html = String::new();
    let presented: Vec<&Event> = events.iter().filter(|e| e.kind == "deliverable/presented").collect();
    if !presented.is_empty() {
        let mut inner = String::new();
        for e in presented {
            let kind = s(&e.data, "kind");
            let summary = s(&e.data, "summary");
            inner.push_str("<div class=\"deliverable\">\n<ul>\n");
            if let Some(paths) = e.data.get("paths").and_then(|v| v.as_array()) {
                for p in paths {
                    let path = p.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    let title = p.get("title").and_then(|v| v.as_str()).unwrap_or("");
                    let bytes = p.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0);
                    inner.push_str(&format!("<li><code>{}</code> — {} ({} bytes)</li>\n", esc(path), esc(title), bytes));
                }
            }
            inner.push_str("</ul>\n");
            if !summary.is_empty() {
                inner.push_str(&format!("<p class=\"md\">{}</p>\n", render_markdown(summary)));
            }
            if !kind.is_empty() {
                inner.push_str(&format!("<p class=\"tag\">{}</p>\n", esc(kind)));
            }
            inner.push_str("</div>\n");
        }
        deliverables_html = format!("<section class=\"deliverables\">\n<h2>Deliverables</h2>\n{inner}</section>\n");
    }

    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"generator\" content=\"Tea session export\">\n<title>{title} · Tea session</title>\n<style>{CSS}</style>\n</head>\n<body>\n<main class=\"page\">\n<header class=\"head\">\n<div class=\"brand\"><span class=\"dot\"></span>Tea session export</div>\n<h1>{title}</h1>\n<dl class=\"meta\">{meta_html}</dl>\n</header>\n<section class=\"timeline\">\n{body}</section>\n{deliverables_html}<footer class=\"foot\">Static, self-contained export · {} event(s) · no scripts, no external requests.</footer>\n</main>\n</body>\n</html>\n",
        events.len(),
        title = esc(&title),
    )
}

fn pretty_json(v: &serde_json::Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

fn note_card(seq: u64, ts: &str, class: &str, title: &str, detail_html: &str) -> String {
    format!(
        "<article class=\"ev ev-note ev-{class}\" id=\"e{seq}\"><div class=\"ev-head\"><span class=\"who\">{title}</span><span class=\"ts\">{ts}</span></div><div class=\"note-body\">{detail_html}</div></article>\n"
    )
}

fn render_tool_card(seq: u64, ts: &str, tr: &ToolResult, call: Option<&(String, serde_json::Value)>) -> String {
    let name = call.map(|(n, _)| n.as_str()).unwrap_or("tool");
    let status = serde_json::to_value(tr.status).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| format!("{:?}", tr.status).to_lowercase());
    let cls = if tr.status.is_error() { "err" } else { "ok" };
    let mut head = format!("<span class=\"tool-name\">{}</span><span class=\"badge {cls}\">{}</span>", esc(name), esc(&status));
    if let Some(code) = tr.exit_code {
        head.push_str(&format!("<span class=\"tag\">exit {code}</span>"));
    }
    if tr.duration_ms > 0 {
        head.push_str(&format!("<span class=\"tag\">{} ms</span>", tr.duration_ms));
    }
    if tr.truncated {
        head.push_str("<span class=\"tag\">truncated</span>");
    }
    head.push_str(&format!("<span class=\"ts\">{ts}</span>"));
    let mut inner = String::new();
    let args = call.map(|(_, a)| a.clone()).unwrap_or(serde_json::Value::Null);
    inner.push_str(&format!(
        "<details class=\"args\"><summary>Arguments</summary><pre class=\"code small\">{}</pre></details>\n",
        esc(&clip(&pretty_json(&args), MAX_ARGS_CHARS))
    ));
    let preview = clip(&tr.preview, MAX_TOOL_PREVIEW_CHARS);
    inner.push_str(&format!("<pre class=\"code small result\">{}</pre>\n", esc(&preview)));
    if !tr.changed_paths.is_empty() {
        let paths: Vec<String> = tr.changed_paths.iter().map(|p| format!("<code>{}</code>", esc(p))).collect();
        inner.push_str(&format!("<div class=\"changed\">Changed: {}</div>\n", paths.join(" ")));
    }
    format!("<article class=\"ev ev-tool ev-{cls}\" id=\"e{seq}\"><div class=\"ev-head\">{head}</div>{inner}</article>\n")
}

const CSS: &str = r#"
:root{--bg:#f7f9fc;--panel:#ffffff;--ink:#1b2430;--muted:#677285;--line:#dfe5ee;--accent:#2f6fed;--panel-2:#f1f4f9;--code:#f3f5f9;--ok:#1a7f4b;--ok-bg:#e7f6ee;--err:#b42318;--err-bg:#fdecea;--note:#5b5fc7;--note-bg:#eef0fb;--radius:12px}
@media (prefers-color-scheme: dark){:root{--bg:#0f141b;--panel:#151c26;--ink:#e6ebf3;--muted:#93a0b4;--line:#26303d;--accent:#6ea0ff;--panel-2:#1b2431;--code:#0c1118;--ok:#4cc38a;--ok-bg:#12291f;--err:#ff7b72;--err-bg:#2d1615;--note:#a5a8ff;--note-bg:#1c1e33}}
*{box-sizing:border-box}
html,body{margin:0;background:var(--bg);color:var(--ink)}
body{font:14px/1.65 -apple-system,BlinkMacSystemFont,"Segoe UI","Microsoft YaHei","PingFang SC","Noto Sans CJK SC",sans-serif;-webkit-font-smoothing:antialiased}
.page{max-width:920px;margin:0 auto;padding:28px 20px 56px}
.head{margin-bottom:22px}
.brand{display:inline-flex;align-items:center;gap:8px;font-size:12px;font-weight:600;letter-spacing:.06em;text-transform:uppercase;color:var(--muted)}
.brand .dot{width:10px;height:10px;border-radius:3px;background:linear-gradient(135deg,#3b82f6,#8b5cf6)}
.head h1{margin:10px 0 14px;font-size:24px;line-height:1.3;letter-spacing:-.01em;overflow-wrap:anywhere}
.meta{display:flex;flex-wrap:wrap;gap:8px 22px;margin:0;padding:14px 16px;background:var(--panel);border:1px solid var(--line);border-radius:var(--radius)}
.meta div{min-width:0}
.meta dt{font-size:11px;text-transform:uppercase;letter-spacing:.05em;color:var(--muted)}
.meta dd{margin:0;font-size:13px;overflow-wrap:anywhere}
.timeline{display:flex;flex-direction:column;gap:12px}
.ev{background:var(--panel);border:1px solid var(--line);border-radius:var(--radius);padding:12px 14px;min-width:0}
.ev-head{display:flex;align-items:center;flex-wrap:wrap;gap:8px;margin-bottom:6px}
.who{font-weight:650;font-size:13px}
.ts{margin-left:auto;font-size:11px;color:var(--muted);font-variant-numeric:tabular-nums}
.tag{font-size:11px;color:var(--muted);background:var(--panel-2);border:1px solid var(--line);border-radius:999px;padding:0 7px;line-height:1.7}
.badge{font-size:11px;font-weight:600;border-radius:999px;padding:0 8px;line-height:1.75}
.badge.ok{color:var(--ok);background:var(--ok-bg)}
.badge.err{color:var(--err);background:var(--err-bg)}
.ev-user{border-left:3px solid var(--accent)}
.ev-assistant{border-left:3px solid transparent}
.ev-tool{border-left:3px solid var(--line);background:var(--panel)}
.ev-tool.ev-err{border-left-color:var(--err)}
.ev-tool.ev-ok{border-left-color:var(--ok)}
.ev-note{border-left:3px solid var(--note);background:var(--note-bg);border-color:transparent}
.ev-note.ev-ok{border-left-color:var(--ok);background:var(--ok-bg)}
.ev-note.ev-err{border-left-color:var(--err);background:var(--err-bg)}
.ev-note .who{color:var(--note)}
.ev-note.ev-ok .who{color:var(--ok)}
.ev-note.ev-err .who{color:var(--err)}
.note-body p{margin:2px 0}
.tool-name{font-family:ui-monospace,SFMono-Regular,Consolas,"Liberation Mono",monospace;font-weight:650;font-size:13px}
.md{overflow-wrap:anywhere}
.md p{margin:.35em 0}
.md h2,.md h3,.md h4,.md h5,.md h6{margin:.8em 0 .3em;line-height:1.35}
.md h2{font-size:18px}.md h3{font-size:16px}.md h4{font-size:14.5px}.md h5,.md h6{font-size:13.5px}
.md ul,.md ol{margin:.3em 0;padding-left:1.5em}
.md blockquote{margin:.4em 0;padding:.1em .9em;border-left:3px solid var(--line);color:var(--muted)}
.md hr{border:0;border-top:1px solid var(--line);margin:.8em 0}
.md a{color:var(--accent);text-decoration:none}
.md a:hover{text-decoration:underline}
code{font-family:ui-monospace,SFMono-Regular,Consolas,"Liberation Mono",monospace;font-size:12.5px;background:var(--code);border:1px solid var(--line);border-radius:5px;padding:1px 5px}
pre.code{margin:6px 0 2px;padding:10px 12px;background:var(--code);border:1px solid var(--line);border-radius:9px;overflow-x:auto;font:12.5px/1.55 ui-monospace,SFMono-Regular,Consolas,"Liberation Mono",monospace;white-space:pre;tab-size:4}
pre.code code{background:none;border:0;padding:0;font-size:inherit}
pre.code.small{font-size:12px;max-height:420px;overflow:auto;white-space:pre-wrap;overflow-wrap:anywhere}
pre.result{margin-top:4px}
details.reasoning,details.args{margin:4px 0}
details.reasoning>summary,details.args>summary{cursor:pointer;font-size:12px;color:var(--muted);user-select:none}
details.reasoning[open]>summary,details.args[open]>summary{margin-bottom:4px}
details.reasoning{border-left:2px solid var(--line);padding-left:10px}
.changed{margin-top:6px;font-size:12px;color:var(--muted)}
.turn-end{display:flex;align-items:center;gap:8px;font-size:12px;color:var(--muted);padding:4px 6px}
.turn-end::before,.turn-end::after{content:"";flex:1;height:1px;background:var(--line)}
.turn-end .ts{margin-left:0}
.foot{margin-top:26px;font-size:12px;color:var(--muted);text-align:center}
@media print{body{background:#fff}.ev,.meta{break-inside:avoid;box-shadow:none}details{display:block}details>summary{display:none}details>*{display:block}}
.deliverables{margin-top:24px;padding:16px 20px;background:var(--panel);border:1px solid var(--line);border-radius:var(--radius)}
.deliverables h2{margin:0 0 8px;font-size:15px}
.deliverables ul{margin:0;padding-left:20px}
.deliverables .tag{display:inline-block;margin:6px 0 0;font-size:11px;color:var(--muted);text-transform:uppercase;letter-spacing:.05em}
@media (max-width:640px){.page{padding:16px 12px 40px}.head h1{font-size:19px}.meta{gap:8px 14px}}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tea_protocol::{Event, ToolStatus};

    fn ev(seq: u64, kind: &str, data: serde_json::Value) -> Event {
        Event {
            v: 1,
            id: format!("e{seq}"),
            seq,
            ts: format!("2026-12-26T00:00:{:02}Z", seq % 60),
            session_id: "ses_export".into(),
            parent_id: None,
            kind: kind.into(),
            data,
        }
    }

    #[test]
    fn escapes_html_and_blocks_unsafe_links() {
        let md = render_markdown("<script>alert('x')</script> and `<b>code</b>` **bold** [ok](https://example.com/a?b=1&c=2) [local](file:///C:/x) [js](javascript:alert(1)) [rel](./secret.txt)");
        assert!(!md.contains("<script>"), "{md}");
        assert!(md.contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;"), "{md}");
        assert!(md.contains("<code>&lt;b&gt;code&lt;/b&gt;</code>"), "{md}");
        assert!(md.contains("<strong>bold</strong>"), "{md}");
        assert!(md.contains("<a href=\"https://example.com/a?b=1&amp;c=2\" target=\"_blank\" rel=\"noopener noreferrer\">ok</a>"), "{md}");
        assert!(!md.contains("file://"), "local links must not be emitted as hrefs: {md}");
        assert!(!md.contains("javascript:"), "script URLs must never become anchors: {md}");
        assert!(md.contains("local"), "link words kept: {md}");
        assert!(md.contains("js") && md.contains("rel"), "link words kept: {md}");
        assert!(!md.contains("href=\"file"), "{md}");
        assert!(!md.contains("href=\"./"), "{md}");
        let quoted = render_markdown("[x](https://example.com/\"onmouseover=\"y)");
        assert!(quoted.contains("&quot;onmouseover=&quot;"), "quotes in URLs are escaped: {quoted}");
    }

    #[test]
    fn markdown_blocks_render() {
        let md = render_markdown("# Title\n\n- one\n- two\n\n1. first\n2. second\n\n> quoted\n\n```rust\nfn main() { <T> }\n```\n\nplain **x**");
        assert!(md.contains("<h2>Title</h2>"), "{md}");
        assert!(md.contains("<ul>\n<li>one</li>\n<li>two</li>\n</ul>"), "{md}");
        assert!(md.contains("<ol>\n<li>first</li>\n<li>second</li>\n</ol>"), "{md}");
        assert!(md.contains("<blockquote><p>quoted</p></blockquote>"), "{md}");
        assert!(md.contains("<pre class=\"code\"><code class=\"lang-rust\">fn main() { &lt;T&gt; }</code></pre>"), "{md}");
        assert!(md.contains("<p>plain <strong>x</strong></p>"), "{md}");
    }

    #[test]
    fn export_contains_messages_tools_and_notices() {
        let events = vec![
            ev(1, "session/created", json!({"cwd": "C:/work/demo", "model": "deepseek-flash", "provider": "deepseek"})),
            ev(2, "turn/started", json!({})),
            ev(3, "message/user", json!({"content": "Fix the <bug> in `lib.rs` & explain"})),
            ev(
                4,
                "message/assistant",
                json!({"blocks": [
                {"type": "reasoning", "text": "thinking about <the> bug"},
                {"type": "text", "text": "I will read `lib.rs` first.\n\n```rust\nfn add(a: i32) -> i32 { a }\n```"},
                {"type": "tool_call", "id": "c1", "name": "read", "arguments": {"path": "lib.rs"}},
            ], "usage": {"input_tokens": 10, "output_tokens": 5}, "stop_reason": "tool_calls"}),
            ),
            ev(5, "tool/call", json!({"call_id": "c1", "name": "read", "args": {"path": "lib.rs"}})),
            ev(6, "tool/result", json!({"call_id": "c1", "status": "ok", "preview": "fn add(a: i32) -> i32 { a }", "duration_ms": 12, "changed_paths": []})),
            ev(7, "context/edit", json!({"action": "drop", "from": 2, "to": 3, "messages": 2, "tokens_saved_est": 900, "source": "model", "call_id": "cx"})),
            ev(8, "context/compacted", json!({"before_messages": 9, "dropped_messages": 4, "evidence_records": 1, "llm_summary": false})),
            ev(9, "verify/result", json!({"passed": false, "exit_code": 101, "summary": "test failed: <expected 2>"})),
            ev(10, "error", json!({"scope": "context", "code": "edit_rejected", "message": "bad range <x>"})),
            ev(11, "usage/reported", json!({"input_tokens": 100, "output_tokens": 20, "cache_read_tokens": 50, "cache_creation_tokens": 0})),
            ev(12, "message/assistant", json!({"blocks": [{"type": "text", "text": "Done. [docs](https://example.com/docs)"}], "stop_reason": "stop"})),
            ev(13, "turn/ended", json!({"outcome": "finished", "verified": "passed"})),
        ];
        let html = render_session_html("ses_export", &events);
        assert!(html.starts_with("<!doctype html>"), "document");
        assert!(html.contains("<title>Fix the &lt;bug&gt; in `lib.rs` &amp; explain · Tea session</title>"), "escaped title");
        assert!(html.contains("deepseek-flash · deepseek"), "model line");
        assert!(html.contains("C:/work/demo"), "workspace");
        assert!(!html.contains("<script"), "no scripts in export: {}", &html[..200.min(html.len())]);
        assert!(!html.contains("<bug>"), "user content escaped");
        assert!(html.contains("&lt;bug&gt;"), "escaped bug");
        assert!(html.contains("<code>lib.rs</code>"), "inline code rendered");
        assert!(html.contains("class=\"lang-rust\""), "fenced code rendered");
        assert!(html.contains("Reasoning"), "reasoning details");
        assert!(html.contains("thinking about &lt;the&gt; bug"), "reasoning escaped");
        assert!(html.contains("<span class=\"tool-name\">read</span>"), "tool card");
        assert!(html.contains("fn add(a: i32) -&gt; i32 { a }"), "tool preview escaped");
        assert!(html.contains("12 ms"), "duration");
        assert!(html.contains("Context edited by model"), "context/edit notice");
        assert!(html.contains("dropped #2–#3 (2 message(s)) · ~900 tokens saved"), "context/edit detail");
        assert!(html.contains("Context compacted"), "compaction notice");
        assert!(html.contains("Verify failed"), "verify card");
        assert!(html.contains("exit code 101"), "exit code");
        assert!(html.contains("test failed: &lt;expected 2&gt;"), "verify summary escaped");
        assert!(html.contains("Error · context/edit_rejected"), "error card");
        assert!(html.contains("in 150 · out 20 (cache read 50 · cache write 0)"), "token totals");
        assert!(html.contains("<a href=\"https://example.com/docs\" target=\"_blank\" rel=\"noopener noreferrer\">docs</a>"), "markdown link");
        assert!(html.contains("Turn ended · finished · verified: passed"), "turn footer");
        assert!(html.contains("Static, self-contained export"), "footer");
    }

    #[test]
    fn pending_tool_calls_and_local_link_words_only() {
        let events = vec![
            ev(1, "session/created", json!({"model": "mock", "provider": "mock"})),
            ev(2, "tool/call", json!({"call_id": "c9", "name": "shell", "args": {"command": "echo hi"}})),
            ev(3, "message/assistant", json!({"blocks": [{"type": "text", "text": "see [notes](notes.md) and [site](http://good.example)"}]})),
        ];
        let html = render_session_html("ses_p", &events);
        assert!(html.contains("no result"), "unanswered call card expected");
        assert!(html.contains("echo hi"), "pending args shown");
        assert!(!html.contains("notes.md"), "local link href/text not emitted as link");
        assert!(html.contains("notes"), "local link words kept");
        assert!(html.contains("href=\"http://good.example\""), "http link kept");
    }

    #[test]
    fn export_name_is_sanitized() {
        assert_eq!(safe_export_name("ses_abc-123", ""), "ses_abc-123");
        assert_eq!(safe_export_name("a/b\\c", ""), "a_b_c");
        assert_eq!(safe_export_name("..", "x"), "x");
        assert_eq!(safe_export_name("", ""), "session");
        assert_eq!(safe_export_name("", "some/path.events.jsonl"), "some_path.events.jsonl");
    }

    #[test]
    fn export_renders_presented_deliverables_section() {
        let events = vec![
            ev(1, "session/created", json!({"model": "mock"})),
            ev(
                2,
                "deliverable/presented",
                json!({
                    "id": "dlv_c1",
                    "paths": [{"path": "report.md", "title": "report.md", "bytes": 1234}, {"path": "out/chart.png", "title": "chart.png", "bytes": 5678}],
                    "summary": "final <report>",
                    "kind": "report"
                }),
            ),
            ev(3, "turn/ended", json!({"outcome": "finished"})),
        ];
        let html = render_session_html("ses_dlv", &events);
        assert!(html.contains("class=\"deliverables\""), "deliverables section expected");
        assert!(html.contains("<h2>Deliverables</h2>"));
        assert!(html.contains("<code>report.md</code> — report.md (1234 bytes)"), "{html}");
        assert!(html.contains("<code>out/chart.png</code> — chart.png (5678 bytes)"));
        assert!(html.contains("final &lt;report&gt;"), "summary escaped");
        // No deliverables → no section.
        let plain = render_session_html("ses_plain", &[ev(1, "turn/ended", json!({"outcome": "finished"}))]);
        assert!(!plain.contains("class=\"deliverables\""));
    }

    #[test]
    fn tool_status_strings() {
        let html = render_tool_card(
            1,
            "t",
            &ToolResult {
                call_id: "c".into(),
                status: ToolStatus::Denied,
                exit_code: None,
                preview: "no".into(),
                stdout_handle: None,
                stderr_head: None,
                truncated: false,
                artifact: None,
                duration_ms: 0,
                changed_paths: vec!["a.txt".into()],
                pre_images: Vec::new(),
            },
            Some(&("shell".to_string(), json!({"command": "rm -rf"}))),
        );
        assert!(html.contains("class=\"badge err\">denied</span>"), "{html}");
        assert!(html.contains("Changed: <code>a.txt</code>"), "{html}");
        assert!(html.contains("rm -rf"), "{html}");
    }
}
