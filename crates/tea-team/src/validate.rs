//! Input validation shared by board mutations.
//!
//! All validation happens before anything is appended, so a rejected call
//! never leaves a partial event in `board.jsonl`.

use crate::types::*;

/// Clean and validate a member id (used for `actor`, `from`, `to` and
/// `member_id`). Surrounding whitespace is trimmed.
pub(crate) fn clean_member_id(raw: &str) -> Result<String, TeamError> {
    let id = raw.trim();
    let chars = id.chars().count();
    if chars == 0 {
        return Err(TeamError::Invalid("member id must not be empty".into()));
    }
    if chars > MAX_MEMBER_ID_CHARS {
        return Err(TeamError::Invalid(format!("member id exceeds {MAX_MEMBER_ID_CHARS} characters ({chars})")));
    }
    if id.chars().any(|c| c.is_control()) {
        return Err(TeamError::Invalid("member id must not contain control characters".into()));
    }
    Ok(id.to_string())
}

/// Normalize a display name: trimmed, falling back to `fallback` when blank
/// and truncated to [`MAX_MEMBER_NAME_CHARS`] characters.
pub(crate) fn normalize_name(raw: &str, fallback: Option<&str>) -> Result<String, TeamError> {
    let name = raw.trim();
    if name.is_empty() {
        return match fallback {
            Some(f) => Ok(truncate_chars(f, MAX_MEMBER_NAME_CHARS)),
            None => Err(TeamError::Invalid("member name must not be empty".into())),
        };
    }
    Ok(truncate_chars(name, MAX_MEMBER_NAME_CHARS))
}

/// Normalize a vendor string: trimmed, `"unknown"` when blank, capped at
/// [`MAX_MEMBER_NAME_CHARS`] characters.
pub(crate) fn normalize_vendor(raw: &str) -> String {
    let vendor = raw.trim();
    if vendor.is_empty() {
        "unknown".to_string()
    } else {
        truncate_chars(vendor, MAX_MEMBER_NAME_CHARS)
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

/// Validate a free-form member text field against [`MAX_MEMBER_FIELD_BYTES`].
pub(crate) fn validate_member_text(field: &str, value: &str) -> Result<(), TeamError> {
    if value.len() > MAX_MEMBER_FIELD_BYTES {
        return Err(TeamError::Invalid(format!("{field} exceeds {MAX_MEMBER_FIELD_BYTES} bytes ({} bytes)", value.len())));
    }
    Ok(())
}

/// Validate and trim a task title (non-empty, <= [`MAX_TITLE_CHARS`] chars).
pub(crate) fn validate_title(raw: &str) -> Result<String, TeamError> {
    let title = raw.trim();
    let chars = title.chars().count();
    if chars == 0 {
        return Err(TeamError::Invalid("title must not be empty".into()));
    }
    if chars > MAX_TITLE_CHARS {
        return Err(TeamError::Invalid(format!("title exceeds {MAX_TITLE_CHARS} characters ({chars})")));
    }
    Ok(title.to_string())
}

/// Validate a task description (<= [`MAX_DESCRIPTION_BYTES`] bytes).
pub(crate) fn validate_description(desc: &str) -> Result<(), TeamError> {
    if desc.len() > MAX_DESCRIPTION_BYTES {
        return Err(TeamError::Invalid(format!("description exceeds {MAX_DESCRIPTION_BYTES} bytes ({} bytes)", desc.len())));
    }
    Ok(())
}

/// Validate a comment or message body: non-blank and <= [`MAX_TEXT_BYTES`] bytes.
pub(crate) fn validate_text(label: &str, text: &str) -> Result<(), TeamError> {
    if text.trim().is_empty() {
        return Err(TeamError::Invalid(format!("{label} must not be empty")));
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(TeamError::Invalid(format!("{label} exceeds {MAX_TEXT_BYTES} bytes ({} bytes)", text.len())));
    }
    Ok(())
}

/// Validate `deps` / `tags` / `files`: at most [`MAX_LIST_ITEMS`] non-blank
/// entries, each at most [`MAX_LIST_ITEM_CHARS`] characters.
pub(crate) fn validate_list(label: &str, items: &[String]) -> Result<(), TeamError> {
    if items.len() > MAX_LIST_ITEMS {
        return Err(TeamError::Invalid(format!("{label} exceeds {MAX_LIST_ITEMS} items ({})", items.len())));
    }
    for (i, item) in items.iter().enumerate() {
        if item.trim().is_empty() {
            return Err(TeamError::Invalid(format!("{label}[{i}] must not be empty")));
        }
        let chars = item.chars().count();
        if chars > MAX_LIST_ITEM_CHARS {
            return Err(TeamError::Invalid(format!("{label}[{i}] exceeds {MAX_LIST_ITEM_CHARS} characters ({chars})")));
        }
    }
    Ok(())
}

/// Normalize a task priority: `None` / empty / `"normal"` -> `"normal"`;
/// `"high"` / `"low"` accepted as-is; anything else rejected.
pub(crate) fn normalize_priority(raw: Option<&str>) -> Result<String, TeamError> {
    match raw.map(str::trim) {
        None | Some("") | Some("normal") => Ok("normal".to_string()),
        Some("high") => Ok("high".to_string()),
        Some("low") => Ok("low".to_string()),
        Some(other) => Err(TeamError::Invalid(format!("priority must be one of normal|high|low, got `{other}`"))),
    }
}

/// Normalize a message kind: empty -> `"note"`, otherwise one of [`MESSAGE_KINDS`].
pub(crate) fn normalize_message_kind(raw: &str) -> Result<String, TeamError> {
    let kind = raw.trim();
    if kind.is_empty() {
        return Ok("note".to_string());
    }
    if MESSAGE_KINDS.contains(&kind) {
        Ok(kind.to_string())
    } else {
        Err(TeamError::Invalid(format!("message kind must be one of {}, got `{kind}`", MESSAGE_KINDS.join("|"))))
    }
}

/// Validate an `Option<Option<String>>` patch field; `Some(Some(v))` is capped
/// at `limit` bytes. Returns an owned copy ready for the mutation closure.
pub(crate) fn validate_double_text(label: &str, value: &Option<Option<String>>, limit: usize) -> Result<Option<Option<String>>, TeamError> {
    match value {
        None => Ok(None),
        Some(None) => Ok(Some(None)),
        Some(Some(v)) => {
            if v.len() > limit {
                return Err(TeamError::Invalid(format!("{label} exceeds {limit} bytes ({} bytes)", v.len())));
            }
            Ok(Some(Some(v.clone())))
        }
    }
}

/// Validated [`NewTask`] fields.
pub(crate) struct ValidNewTask {
    pub title: String,
    pub description: String,
    pub deps: Vec<String>,
    pub priority: String,
    pub tags: Vec<String>,
    pub files: Vec<String>,
}

pub(crate) fn validate_new_task(new: &NewTask) -> Result<ValidNewTask, TeamError> {
    let title = validate_title(&new.title)?;
    validate_description(&new.description)?;
    validate_list("deps", &new.deps)?;
    validate_list("tags", &new.tags)?;
    validate_list("files", &new.files)?;
    let priority = normalize_priority(new.priority.as_deref())?;
    Ok(ValidNewTask { title, description: new.description.clone(), deps: new.deps.clone(), priority, tags: new.tags.clone(), files: new.files.clone() })
}

/// Validated [`TaskPatch`] fields (status stays in the original patch).
pub(crate) struct ValidTaskPatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub owner: Option<Option<String>>,
    pub deps: Option<Vec<String>>,
    pub priority: Option<String>,
    pub tags: Option<Vec<String>>,
    pub files: Option<Vec<String>>,
    pub result: Option<Option<String>>,
    /// Non-blank note to append as a comment, if any.
    pub note: Option<String>,
}

pub(crate) fn validate_task_patch(patch: &TaskPatch) -> Result<ValidTaskPatch, TeamError> {
    let title = patch.title.as_deref().map(validate_title).transpose()?;
    let description = match &patch.description {
        Some(desc) => {
            validate_description(desc)?;
            Some(desc.clone())
        }
        None => None,
    };
    let owner = match &patch.owner {
        None => None,
        Some(None) => Some(None),
        Some(Some(owner)) => Some(Some(clean_member_id(owner)?)),
    };
    let deps = match &patch.deps {
        Some(v) => {
            validate_list("deps", v)?;
            Some(v.clone())
        }
        None => None,
    };
    let priority = patch.priority.as_deref().map(|p| normalize_priority(Some(p))).transpose()?;
    let tags = match &patch.tags {
        Some(v) => {
            validate_list("tags", v)?;
            Some(v.clone())
        }
        None => None,
    };
    let files = match &patch.files {
        Some(v) => {
            validate_list("files", v)?;
            Some(v.clone())
        }
        None => None,
    };
    let result = validate_double_text("result", &patch.result, MAX_RESULT_BYTES)?;
    let note = match &patch.note {
        None => None,
        Some(note) => {
            if note.trim().is_empty() {
                None
            } else {
                if note.len() > MAX_TEXT_BYTES {
                    return Err(TeamError::Invalid(format!("note exceeds {MAX_TEXT_BYTES} bytes ({} bytes)", note.len())));
                }
                Some(note.clone())
            }
        }
    };
    Ok(ValidTaskPatch { title, description, owner, deps, priority, tags, files, result, note })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_and_text_boundaries() {
        assert_eq!(validate_title("  hello  ").unwrap(), "hello");
        assert!(matches!(validate_title("   "), Err(TeamError::Invalid(_))));
        assert!(validate_title(&"x".repeat(MAX_TITLE_CHARS)).is_ok());
        assert!(validate_title(&"x".repeat(MAX_TITLE_CHARS + 1)).is_err());
        // Multi-byte characters count as characters, not bytes.
        assert!(validate_title(&"汉".repeat(MAX_TITLE_CHARS)).is_ok());
        assert!(validate_title(&"汉".repeat(MAX_TITLE_CHARS + 1)).is_err());

        assert!(validate_description(&"d".repeat(MAX_DESCRIPTION_BYTES)).is_ok());
        assert!(validate_description(&"d".repeat(MAX_DESCRIPTION_BYTES + 1)).is_err());
        assert!(validate_description("").is_ok());

        assert!(validate_text("message", &"m".repeat(MAX_TEXT_BYTES)).is_ok());
        assert!(validate_text("message", &"m".repeat(MAX_TEXT_BYTES + 1)).is_err());
        assert!(validate_text("message", "  \n\t ").is_err());
        assert!(validate_text("comment", "hi").is_ok());
    }

    #[test]
    fn list_and_priority_and_kind_rules() {
        let ok = vec!["a".to_string(); MAX_LIST_ITEMS];
        assert!(validate_list("tags", &ok).is_ok());
        let too_many = vec!["a".to_string(); MAX_LIST_ITEMS + 1];
        assert!(validate_list("tags", &too_many).is_err());
        let long_item = vec!["x".repeat(MAX_LIST_ITEM_CHARS + 1)];
        assert!(validate_list("files", &long_item).is_err());
        assert!(validate_list("deps", &[" ".to_string()]).is_err());

        assert_eq!(normalize_priority(None).unwrap(), "normal");
        assert_eq!(normalize_priority(Some("")).unwrap(), "normal");
        assert_eq!(normalize_priority(Some(" high ")).unwrap(), "high");
        assert_eq!(normalize_priority(Some("low")).unwrap(), "low");
        assert!(normalize_priority(Some("urgent")).is_err());

        assert_eq!(normalize_message_kind("").unwrap(), "note");
        assert_eq!(normalize_message_kind("question").unwrap(), "question");
        assert!(normalize_message_kind("chat").is_err());

        assert_eq!(clean_member_id(" alice ").unwrap(), "alice");
        assert!(clean_member_id("  ").is_err());
        assert!(clean_member_id("a\nb").is_err());
        assert_eq!(normalize_name("  ", Some("fallback")).unwrap(), "fallback");
        assert!(normalize_name("  ", None).is_err());
    }
}
