//! Input validation and normalization shared by bus mutations.
//!
//! All validation happens before anything is appended, so a rejected call
//! never leaves a partial event in `bus.jsonl`.

use crate::types::*;

/// Validate a peer id: trimmed, non-empty, at most [`MAX_PEER_ID_CHARS`]
/// characters, no control characters and not the reserved broadcast `*`.
fn peer_id_msg(raw: &str) -> Result<String, String> {
    let id = raw.trim();
    if id.is_empty() {
        return Err("peer id must not be empty".into());
    }
    let chars = id.chars().count();
    if chars > MAX_PEER_ID_CHARS {
        return Err(format!("peer id exceeds {MAX_PEER_ID_CHARS} characters ({chars})"));
    }
    if id.chars().any(|c| c.is_control()) {
        return Err("peer id must not contain control characters".into());
    }
    if id == BROADCAST {
        return Err(format!("peer id `{BROADCAST}` is reserved for broadcast"));
    }
    Ok(id.to_string())
}

/// Clean and validate a peer id, wrapping [`peer_id_msg`] in [`BusError::Invalid`].
pub(crate) fn clean_peer_id(raw: &str) -> Result<String, BusError> {
    peer_id_msg(raw).map_err(BusError::Invalid)
}

/// Validate a task id: trimmed, non-empty, at most [`MAX_TASK_ID_CHARS`]
/// characters, no control characters.
fn task_id_msg(raw: &str) -> Result<String, String> {
    let id = raw.trim();
    if id.is_empty() {
        return Err("task id must not be empty".into());
    }
    let chars = id.chars().count();
    if chars > MAX_TASK_ID_CHARS {
        return Err(format!("task id exceeds {MAX_TASK_ID_CHARS} characters ({chars})"));
    }
    if id.chars().any(|c| c.is_control()) {
        return Err("task id must not contain control characters".into());
    }
    Ok(id.to_string())
}

/// Truncate `s` to at most `max` Unicode scalar values.
pub(crate) fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

/// Truncate `s` to at most `max_bytes` bytes of UTF-8.
///
/// When `s` already fits it is returned unchanged. Otherwise the result is
/// the longest prefix that leaves room for the `…` (U+2026, 3 bytes) ellipsis,
/// cut on a UTF-8 char boundary, followed by `…`; the result is therefore at
/// most `max_bytes` bytes for any `max_bytes >= 3`.
pub(crate) fn truncate_ellipsis(s: &str, max_bytes: usize) -> String {
    const ELLIPSIS: &str = "…";
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let budget = max_bytes.saturating_sub(ELLIPSIS.len());
    let mut cut = budget.min(s.len());
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = String::with_capacity(cut + ELLIPSIS.len());
    out.push_str(&s[..cut]);
    out.push_str(ELLIPSIS);
    out
}

/// Normalize an optional display string: trimmed, blank becomes `None`,
/// otherwise truncated to `max_chars` characters.
pub(crate) fn normalize_optional_text(raw: Option<&str>, max_chars: usize) -> Option<String> {
    let text = raw?.trim();
    if text.is_empty() {
        None
    } else {
        Some(truncate_chars(text, max_chars))
    }
}

/// Normalize a display name: trimmed, falling back to `fallback` when blank
/// and truncated to [`MAX_PEER_NAME_CHARS`] characters.
pub(crate) fn normalize_name(raw: &str, fallback: &str) -> String {
    let name = raw.trim();
    truncate_chars(if name.is_empty() { fallback } else { name }, MAX_PEER_NAME_CHARS)
}

/// Normalize a provider string: trimmed, `"unknown"` when blank, truncated to
/// [`MAX_PROVIDER_CHARS`] characters.
pub(crate) fn normalize_provider(raw: &str) -> String {
    let provider = raw.trim();
    if provider.is_empty() {
        "unknown".to_string()
    } else {
        truncate_chars(provider, MAX_PROVIDER_CHARS)
    }
}

/// Normalize a message recipient: blank or `*` becomes [`BROADCAST`]; any
/// other value must be a valid peer id.
pub(crate) fn normalize_recipient(raw: &str) -> Result<String, BusError> {
    let to = raw.trim();
    if to.is_empty() || to == BROADCAST {
        return Ok(BROADCAST.to_string());
    }
    clean_peer_id(to)
}

/// Validate a message body: non-blank and at most [`MAX_MESSAGE_BYTES`] bytes.
pub(crate) fn validate_message_text(text: &str) -> Result<(), BusError> {
    if text.trim().is_empty() {
        return Err(BusError::Invalid("message text must not be empty".into()));
    }
    if text.len() > MAX_MESSAGE_BYTES {
        return Err(BusError::Invalid(format!("message text exceeds {MAX_MESSAGE_BYTES} bytes ({} bytes)", text.len())));
    }
    Ok(())
}

/// Normalize a message kind: blank becomes [`DEFAULT_MESSAGE_KIND`]; otherwise
/// trimmed, at most [`MAX_MESSAGE_KIND_CHARS`] characters and no control
/// characters.
pub(crate) fn normalize_message_kind(raw: &str) -> Result<String, BusError> {
    let kind = raw.trim();
    if kind.is_empty() {
        return Ok(DEFAULT_MESSAGE_KIND.to_string());
    }
    let chars = kind.chars().count();
    if chars > MAX_MESSAGE_KIND_CHARS {
        return Err(BusError::Invalid(format!("message kind exceeds {MAX_MESSAGE_KIND_CHARS} characters ({chars})")));
    }
    if kind.chars().any(|c| c.is_control()) {
        return Err(BusError::Invalid("message kind must not contain control characters".into()));
    }
    Ok(kind.to_string())
}

/// Normalize one transcript entry for append: `peer` and `seq` come from the
/// caller, zero `ts_ms` becomes `now_ms`, text is truncated to
/// [`MAX_TRANSCRIPT_TEXT_BYTES`] with `…`, and the tool name is trimmed and
/// capped at [`MAX_TOOL_NAME_CHARS`].
pub(crate) fn normalize_transcript_entry(peer: &str, raw: &TranscriptEntry, seq: u64, now_ms: u64) -> TranscriptEntry {
    TranscriptEntry {
        seq,
        peer: peer.to_string(),
        ts_ms: if raw.ts_ms == 0 { now_ms } else { raw.ts_ms },
        role: raw.role,
        text: truncate_ellipsis(&raw.text, MAX_TRANSCRIPT_TEXT_BYTES),
        tool: normalize_optional_text(raw.tool.as_deref(), MAX_TOOL_NAME_CHARS),
    }
}

/// Validate and normalize a [`PeerState`] for publish. See
/// [`Bus::publish_state`](crate::Bus::publish_state) for the derived fields.
pub(crate) fn normalize_peer_state(raw: &PeerState, now_ms: u64) -> Result<PeerState, BusError> {
    let peer = clean_peer_id(&raw.peer)?;
    let name = normalize_name(&raw.name, &peer);
    let provider = normalize_provider(&raw.provider);
    let current_task = match raw.current_task.as_deref() {
        None => None,
        Some(task) => {
            let trimmed = task.trim();
            if trimmed.is_empty() {
                None
            } else {
                if task.len() > MAX_STATE_TEXT_BYTES {
                    return Err(BusError::Invalid(format!("current_task exceeds {MAX_STATE_TEXT_BYTES} bytes ({} bytes)", task.len())));
                }
                Some(trimmed.to_string())
            }
        }
    };
    let progress = match &raw.progress {
        None => None,
        Some(p) => {
            if p.total > 0 && p.done > p.total {
                return Err(BusError::Invalid(format!("progress.done ({}) exceeds progress.total ({})", p.done, p.total)));
            }
            Some(Progress { done: p.done, total: p.total, step: normalize_optional_text(p.step.as_deref(), MAX_PROGRESS_STEP_CHARS) })
        }
    };
    let operation = match &raw.operation {
        None => None,
        Some(op) => {
            let tool = op.tool.trim();
            if tool.is_empty() {
                return Err(BusError::Invalid("operation.tool must not be empty".into()));
            }
            Some(Operation {
                tool: truncate_chars(tool, MAX_OPERATION_TOOL_CHARS),
                summary: truncate_chars(op.summary.trim(), MAX_OPERATION_SUMMARY_CHARS),
                resource: normalize_optional_text(op.resource.as_deref(), MAX_OPERATION_RESOURCE_CHARS),
                since_ms: if op.since_ms == 0 { now_ms } else { op.since_ms },
            })
        }
    };
    if raw.tasks.len() > MAX_TASKS_PER_STATE {
        return Err(BusError::Invalid(format!("tasks exceed {MAX_TASKS_PER_STATE} items ({})", raw.tasks.len())));
    }
    let mut tasks = Vec::with_capacity(raw.tasks.len());
    for (i, task) in raw.tasks.iter().enumerate() {
        let id = task_id_msg(&task.id).map_err(|msg| BusError::Invalid(format!("tasks[{i}].id: {msg}")))?;
        let title = task.title.trim();
        if title.is_empty() {
            return Err(BusError::Invalid(format!("tasks[{i}].title must not be empty")));
        }
        let owner = match task.owner.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(owner) => Some(peer_id_msg(owner).map_err(|msg| BusError::Invalid(format!("tasks[{i}].owner: {msg}")))?),
        };
        let status = task.status.trim();
        tasks.push(BusTask {
            id,
            title: truncate_chars(title, MAX_TASK_TITLE_CHARS),
            status: if status.is_empty() { "todo".to_string() } else { truncate_chars(status, MAX_TASK_STATUS_CHARS) },
            owner,
            updated_ms: if task.updated_ms == 0 { now_ms } else { task.updated_ms },
        });
    }
    let usage = match &raw.usage {
        None => None,
        Some(u) => {
            if let Some(cost) = u.cost_cny {
                if !cost.is_finite() || cost < 0.0 {
                    return Err(BusError::Invalid(format!("usage.cost_cny must be a finite non-negative number, got {cost}")));
                }
            }
            Some(u.clone())
        }
    };
    Ok(PeerState {
        online: raw.status != PeerStatus::Offline,
        updated_ms: if raw.updated_ms == 0 { now_ms } else { raw.updated_ms },
        last_seen_ms: now_ms,
        peer,
        provider,
        name,
        status: raw.status,
        current_task,
        progress,
        operation,
        tasks,
        usage,
    })
}

/// Validate and normalize a [`Handoff`] for storage. The returned handoff has
/// an empty `id`; [`Bus::handoff`](crate::Bus::handoff) assigns `H-<n>`.
pub(crate) fn normalize_handoff(raw: &Handoff, now_ms: u64) -> Result<Handoff, BusError> {
    let from = clean_peer_id(&raw.from)?;
    let to_raw = raw.to.trim();
    if to_raw.is_empty() {
        return Err(BusError::Invalid("handoff target must not be empty".into()));
    }
    if to_raw == BROADCAST {
        return Err(BusError::Invalid("handoff target must be a specific peer, not `*`".into()));
    }
    let to = clean_peer_id(to_raw)?;
    let task = raw.task.trim();
    if task.is_empty() {
        return Err(BusError::Invalid("handoff task must not be empty".into()));
    }
    let task_chars = task.chars().count();
    if task_chars > MAX_HANDOFF_TASK_CHARS {
        return Err(BusError::Invalid(format!("handoff task exceeds {MAX_HANDOFF_TASK_CHARS} characters ({task_chars})")));
    }
    let summary = raw.summary.trim();
    if summary.is_empty() {
        return Err(BusError::Invalid("handoff summary must not be empty".into()));
    }
    if summary.len() > MAX_HANDOFF_SUMMARY_BYTES {
        return Err(BusError::Invalid(format!("handoff summary exceeds {MAX_HANDOFF_SUMMARY_BYTES} bytes ({} bytes)", summary.len())));
    }
    if raw.files.len() > MAX_HANDOFF_FILES {
        return Err(BusError::Invalid(format!("handoff files exceed {MAX_HANDOFF_FILES} items ({})", raw.files.len())));
    }
    let mut files = Vec::with_capacity(raw.files.len());
    for (i, file) in raw.files.iter().enumerate() {
        let path = file.trim();
        if path.is_empty() {
            return Err(BusError::Invalid(format!("files[{i}] must not be empty")));
        }
        let chars = path.chars().count();
        if chars > MAX_HANDOFF_FILE_CHARS {
            return Err(BusError::Invalid(format!("files[{i}] exceeds {MAX_HANDOFF_FILE_CHARS} characters ({chars})")));
        }
        files.push(path.to_string());
    }
    let policy = match raw.policy.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(p) => {
            let chars = p.chars().count();
            if chars > MAX_POLICY_CHARS {
                return Err(BusError::Invalid(format!("handoff policy exceeds {MAX_POLICY_CHARS} characters ({chars})")));
            }
            Some(p.to_string())
        }
    };
    let start = raw.recent.len().saturating_sub(MAX_HANDOFF_RECENT);
    let mut recent = Vec::with_capacity(raw.recent.len().min(MAX_HANDOFF_RECENT));
    for (i, entry) in raw.recent.iter().enumerate().skip(start) {
        let peer = match entry.peer.trim() {
            "" => from.clone(),
            p => peer_id_msg(p).map_err(|msg| BusError::Invalid(format!("recent[{i}].peer: {msg}")))?,
        };
        recent.push(TranscriptEntry {
            seq: entry.seq,
            peer,
            ts_ms: if entry.ts_ms == 0 { now_ms } else { entry.ts_ms },
            role: entry.role,
            text: truncate_ellipsis(&entry.text, MAX_TRANSCRIPT_TEXT_BYTES),
            tool: normalize_optional_text(entry.tool.as_deref(), MAX_TOOL_NAME_CHARS),
        });
    }
    Ok(Handoff {
        id: String::new(),
        from,
        to,
        task: task.to_string(),
        summary: summary.to_string(),
        recent,
        files,
        budget_tokens: raw.budget_tokens,
        policy,
        ts_ms: if raw.ts_ms == 0 { now_ms } else { raw.ts_ms },
    })
}

/// Text of the inbox message delivered alongside a handoff (kind
/// [`HANDOFF_MESSAGE_KIND`]); truncated to [`MAX_MESSAGE_BYTES`] with `…`.
pub(crate) fn handoff_message_text(handoff_id: &str, task: &str, summary: &str) -> String {
    let mut text = format!("handoff {handoff_id}: {task}");
    let trimmed = summary.trim();
    if !trimmed.is_empty() {
        text.push('\n');
        text.push_str(trimmed);
    }
    truncate_ellipsis(&text, MAX_MESSAGE_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_ids_trim_validate_and_reserve_broadcast() {
        assert_eq!(clean_peer_id("  claude-1  ").unwrap(), "claude-1");
        assert!(clean_peer_id("").is_err());
        assert!(clean_peer_id("   ").is_err());
        assert!(clean_peer_id("*").is_err());
        assert!(clean_peer_id("a\nb").is_err());
        let ok = "p".repeat(MAX_PEER_ID_CHARS);
        assert_eq!(clean_peer_id(&ok).unwrap(), ok);
        assert!(clean_peer_id(&"p".repeat(MAX_PEER_ID_CHARS + 1)).is_err());
        // Multi-byte characters count as characters, not bytes.
        let zh = "汉".repeat(MAX_PEER_ID_CHARS);
        assert!(clean_peer_id(&zh).is_ok());
        assert!(clean_peer_id(&"汉".repeat(MAX_PEER_ID_CHARS + 1)).is_err());
    }

    #[test]
    fn ellipsis_truncation_respects_byte_limit_and_char_boundaries() {
        let plain = "a".repeat(64);
        assert_eq!(truncate_ellipsis(&plain, 64), plain, "fitting text is untouched");
        assert_eq!(truncate_ellipsis("hello", 5), "hello");
        assert_eq!(truncate_ellipsis("hello", 4), "h…");
        assert_eq!(truncate_ellipsis("hello", 3), "…");
        let long = "a".repeat(100);
        let cut = truncate_ellipsis(&long, 16);
        assert_eq!(cut, format!("{}…", "a".repeat(13)));
        assert_eq!(cut.len(), 16);

        // A multi-byte character straddling the cut moves the boundary back.
        let mixed = format!("{}汉尾", "a".repeat(10));
        let cut = truncate_ellipsis(&mixed, 14);
        assert!(cut.ends_with('…'));
        assert!(cut.len() <= 14);
        assert_eq!(cut, format!("{}…", "a".repeat(10)), "the 3-byte char only fits if <= budget (11)");
        let wider = format!("{}汉", "a".repeat(13));
        let cut = truncate_ellipsis(&wider, 15);
        assert_eq!(cut, format!("{}…", "a".repeat(12)));
        assert_eq!(cut.len(), 15);

        let all_wide = "汉".repeat(10);
        let cut = truncate_ellipsis(&all_wide, 8);
        assert_eq!(cut, "汉…", "budget is 5 bytes, so only one 3-byte char fits");
        assert_eq!(cut.len(), 6);
        let cut = truncate_ellipsis(&all_wide, 9);
        assert_eq!(cut, "汉汉…");
        assert_eq!(cut.len(), 9);

        // Exactly at the 16 KiB transcript limit: untouched; one byte over: cut.
        let exact = "x".repeat(MAX_TRANSCRIPT_TEXT_BYTES);
        assert_eq!(truncate_ellipsis(&exact, MAX_TRANSCRIPT_TEXT_BYTES), exact);
        let over = format!("{exact}y");
        let cut = truncate_ellipsis(&over, MAX_TRANSCRIPT_TEXT_BYTES);
        assert_eq!(cut.len(), MAX_TRANSCRIPT_TEXT_BYTES);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn message_text_kind_and_recipient_rules() {
        assert!(validate_message_text("hi").is_ok());
        assert!(validate_message_text(&"m".repeat(MAX_MESSAGE_BYTES)).is_ok());
        assert!(validate_message_text(&"m".repeat(MAX_MESSAGE_BYTES + 1)).is_err());
        assert!(validate_message_text("  \n\t ").is_err());

        assert_eq!(normalize_message_kind("").unwrap(), DEFAULT_MESSAGE_KIND);
        assert_eq!(normalize_message_kind("  ").unwrap(), "note");
        assert_eq!(normalize_message_kind(" question ").unwrap(), "question");
        assert!(normalize_message_kind("a\nb").is_err());
        assert!(normalize_message_kind(&"k".repeat(MAX_MESSAGE_KIND_CHARS + 1)).is_err());

        assert_eq!(normalize_recipient("").unwrap(), BROADCAST);
        assert_eq!(normalize_recipient("  ").unwrap(), BROADCAST);
        assert_eq!(normalize_recipient(" * ").unwrap(), BROADCAST);
        assert_eq!(normalize_recipient(" bob ").unwrap(), "bob");
        assert!(normalize_recipient("bad\tid").is_err());
    }

    #[test]
    fn names_and_providers_normalize() {
        assert_eq!(normalize_name("  ", "peer-1"), "peer-1");
        assert_eq!(normalize_name("  Claude  ", "peer-1"), "Claude");
        assert_eq!(normalize_name(&"n".repeat(MAX_PEER_NAME_CHARS + 5), "x").chars().count(), MAX_PEER_NAME_CHARS);
        assert_eq!(normalize_provider("  "), "unknown");
        assert_eq!(normalize_provider(" claude "), "claude");
        assert_eq!(normalize_optional_text(Some("  "), 10), None);
        assert_eq!(normalize_optional_text(Some(" abc "), 2), Some("ab".to_string()));
        assert_eq!(normalize_optional_text(None, 10), None);
        assert_eq!(task_id_msg("  ").unwrap_err(), "task id must not be empty");
    }
}
