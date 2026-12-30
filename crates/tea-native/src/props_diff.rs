//! Property tests for diff truncation (BUG-007): `truncate_diff_text` must never slice
//! inside a multi-byte UTF-8 character, must respect the byte budget, and must prefer the
//! last complete line while remaining a valid prefix of the input.

use proptest::prelude::*;

use super::*;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// Arbitrary Unicode text with frequent newlines and multi-byte characters (CJK, emoji,
/// combining marks, CRLF) so the byte budget regularly lands inside a character.
fn gen_text() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        Just("a".to_string()),
        Just("bc".to_string()),
        Just(" ".to_string()),
        Just("\n".to_string()),
        Just("\r\n".to_string()),
        Just("中".to_string()),
        Just("文字".to_string()),
        Just("😀".to_string()),
        Just("é".to_string()),
        Just("e\u{0301}".to_string()),
        Just("\u{200b}".to_string()),
        "[a-z0-9 ]{1,8}".prop_map(|s| s.to_string()),
        "[中文测试]{1,6}".prop_map(|s| s.to_string()),
    ];
    prop::collection::vec(piece, 0..=60).prop_map(|parts| {
        let mut s = String::new();
        for p in parts {
            s.push_str(&p);
        }
        s
    })
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-007: truncating arbitrary Unicode text to any byte budget never panics, lands on
    /// a char boundary, keeps the result within the budget, and cuts at the last newline at
    /// or before the char-safe boundary (so the last kept line is whole). Small inputs are
    /// untouched.
    #[test]
    fn prop_bug_007_truncate_diff_text_is_a_char_safe_prefix_within_budget(
        text in gen_text(),
        max_bytes in 0usize..=600,
    ) {
        let mut out = text.clone();
        let changed = truncate_diff_text(&mut out, max_bytes);

        // Reference cut: char-safe boundary, then the last newline at or before it.
        let mut cut = max_bytes.min(text.len());
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        let expected_end = text[..cut].rfind('\n').unwrap_or(cut);
        let expected = &text[..expected_end]; // panics if expected_end were not a char boundary

        if text.len() <= max_bytes {
            assert!(!changed, "input within budget must not be modified");
            assert_eq!(&out, &text);
        } else {
            assert!(changed, "input over budget must report truncation");
            assert_eq!(&out, expected);
            assert!(out.len() <= max_bytes, "result {} exceeds budget {max_bytes}", out.len());
            assert!(text.starts_with(&out), "result must be a prefix of the input");
            assert!(std::str::from_utf8(out.as_bytes()).is_ok(), "result stays valid UTF-8");
            // Idempotent: the truncated text already fits and is not cut again.
            let mut again = out.clone();
            assert!(!truncate_diff_text(&mut again, max_bytes));
            assert_eq!(again, out);
        }
    }

    /// BUG-007 follow-on: the truncated text is always safe to parse into the structured
    /// diff JSON the Changes view consumes (the worker must never unwind).
    #[test]
    fn prop_bug_007_truncated_diff_still_parses(
        prefix in "diff --git a/[a-z]{1,8} b/[a-z]{1,8}\\n--- a/[a-z]{1,8}\\n\\+\\+\\+ b/[a-z]{1,8}\\n@@ -1,2 \\+1,2 @@\\n",
        body in gen_text(),
        max_bytes in 0usize..=800,
    ) {
        let mut text = format!("{prefix}{body}");
        let _ = truncate_diff_text(&mut text, max_bytes);
        let files = parse_unified_diff(&text);
        for f in &files {
            assert!(f.get("path").and_then(|v| v.as_str()).is_some(), "parsed file has a path: {f}");
            assert!(f.get("hunks").and_then(|v| v.as_array()).is_some(), "parsed file has hunks: {f}");
            assert!(f.get("additions").and_then(|v| v.as_u64()).is_some());
            assert!(f.get("deletions").and_then(|v| v.as_u64()).is_some());
        }
    }
}
