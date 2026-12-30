//! Property tests for tea-agents text/capability sanitizers (INV-B-41 helper
//! sanitize_session_key; ANSI/reminder stripping). No proptest persistence.

use proptest::prelude::*;
use tea_agents::capability::sanitize_session_key;
use tea_agents::util::{parse_iso_ts, strip_ansi, strip_system_reminders, title_from_text, truncate_chars};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_strip_ansi_leaves_no_escape_and_is_idempotent(s in any::<String>()) {
        let out = strip_ansi(&s);
        prop_assert!(!out.contains('\u{1b}'), "ESC survived stripping: {out:?}");
        prop_assert_eq!(strip_ansi(&out), out.clone(), "strip_ansi is idempotent");
        if !s.contains('\u{1b}') {
            prop_assert_eq!(&out, &s, "text without ESC is unchanged");
        }
    }

    #[test]
    fn prop_truncate_chars_respects_bound_and_keeps_prefix(s in any::<String>(), max in 0usize..80) {
        let out = truncate_chars(&s, max);
        let total = s.chars().count();
        if total <= max {
            prop_assert_eq!(&out, &s);
        } else {
            prop_assert!(out.ends_with('…'), "truncated output ends with ellipsis: {out:?}");
            prop_assert_eq!(out.chars().count(), max.max(1));
            let prefix: String = s.chars().take(max.saturating_sub(1)).collect();
            prop_assert!(out.starts_with(&prefix), "keeps the original prefix");
            prop_assert!(out.is_char_boundary(out.len()));
        }
    }

    #[test]
    fn prop_strip_system_reminders_removes_all_blocks_and_is_idempotent(s in "[a-z<>/ -]{0,80}") {
        let out = strip_system_reminders(&s);
        prop_assert!(!out.contains("<system-reminder>"), "opener survived: {out:?}");
        prop_assert_eq!(out.trim(), out.as_str(), "output is trimmed");
        prop_assert_eq!(strip_system_reminders(&out), out.clone(), "idempotent");
    }

    #[test]
    fn prop_title_from_text_is_single_line_and_bounded(s in "[a-zA-Z0-9 <>/_-]{0,80}", max in 0usize..40) {
        let title = title_from_text(&s, max);
        prop_assert!(!title.contains('\n'), "title is a single line: {title:?}");
        prop_assert!(title.chars().count() <= max.max(1));
        if !title.is_empty() {
            prop_assert!(!title.starts_with('<'));
            prop_assert_eq!(title.trim(), title.as_str());
        }
    }

    #[test]
    fn prop_sanitize_session_key_is_safe_single_component(key in any::<String>()) {
        let dir = sanitize_session_key(&key);
        prop_assert!(!dir.is_empty());
        prop_assert!(dir.chars().count() <= 64, "bounded length: {dir:?}");
        prop_assert!(dir.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-'), "safe charset: {dir:?}");
        prop_assert!(!dir.contains('/') && !dir.contains('\\') && !dir.contains('\0'), "single path component: {dir:?}");
        prop_assert!(!dir.starts_with('-') && !dir.starts_with('.'), "no hidden/option-like prefix: {dir:?}");
    }
}

#[test]
fn capability_sanitizers_handle_traversal_and_hostile_keys() {
    assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m ok"), "red ok");
    assert_eq!(parse_iso_ts("1970-01-01T00:00:00Z"), Some(0));
    assert!(parse_iso_ts("not-a-date").is_none());
    for hostile in ["../../etc/passwd", "claude:abc/../x", "..", "/", "\\server\\share", "\u{0}key"] {
        let dir = sanitize_session_key(hostile);
        assert!(!dir.is_empty() && !dir.contains('/') && !dir.contains('\\'), "{hostile:?} -> {dir:?}");
        assert!(!dir.starts_with('.'), "{hostile:?} -> {dir:?}");
        assert!(!dir.chars().any(|c| c.is_control()), "{hostile:?} -> {dir:?}");
    }
    assert_eq!(strip_system_reminders("<system-reminder>secret</system-reminder>\nFix it"), "Fix it");
    assert_eq!(strip_system_reminders("a<system-reminder>unclosed secret"), "a");
    assert_eq!(title_from_text("<system-reminder>x</system-reminder>\n\n  Fix  build \nmore", 40), "Fix build");
}
