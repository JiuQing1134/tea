//! Property tests for grep's private matcher/walk plumbing (BUG-058):
//! literal vs regex matching, invalid-regex errors and walk truncation flags.
//!
//! Declared from `grep.rs` as `#[cfg(test)] #[path = "grep_props.rs"] mod props;`.

use super::*;
use crate::glob::{relative_display, walk_files};
use proptest::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};

/// Reference line predicate for the property tests: the pre-optimization
/// semantics of each matcher variant (the optimized scanner must agree).
impl Matcher {
    fn is_match(&self, line: &str) -> bool {
        match self {
            Matcher::Literal { needle, case_sensitive } => {
                if *case_sensitive {
                    line.contains(needle)
                } else {
                    line.to_lowercase().contains(needle.as_str())
                }
            }
            Matcher::Regex(re) => re.is_match(line),
        }
    }
}

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn prop_cfg_fs() -> ProptestConfig {
    ProptestConfig { cases: 32, max_shrink_iters: 2_048, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-prop-grep-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

type LineMatcher = Box<dyn Fn(&str) -> bool>;

fn build_matcher(query: &str, regex_mode: bool, case_sensitive: bool) -> Result<LineMatcher, regex::Error> {
    if regex_mode {
        regex::RegexBuilder::new(query).case_insensitive(!case_sensitive).build().map(|re| Box::new(move |line: &str| re.is_match(line)) as LineMatcher)
    } else if case_sensitive {
        let needle = query.to_string();
        Ok(Box::new(move |line: &str| line.contains(&needle)))
    } else {
        let needle = query.to_lowercase();
        Ok(Box::new(move |line: &str| line.to_lowercase().contains(&needle)))
    }
}

fn line_alphabet() -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(vec!["foo", "Foo", "bar", "a.c", "x1", "needle", "中", " ", "baz"]), 0..=5).prop_map(|v| v.join(" "))
}

fn query_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => prop::sample::select(vec!["foo", "Foo", "bar", "needle", "a.c", "中", "x1"]).prop_map(str::to_string),
        2 => Just("f[o0]+".to_string()), // regex-ish
        2 => Just("^foo\\s+bar".to_string()), // regex-ish anchored
        1 => Just("(foo|bar)$".to_string()), // alternation
        1 => "", // empty query -> rejected before analysis
    ]
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_058_literal_matcher_agrees_with_substring_definition(
        line in line_alphabet(),
        needle in prop::sample::select(vec!["foo", "Foo", "BAR", "a.c", "needle", "中", "x1", "zzz", "o o", " "]),
        case_sensitive in any::<bool>(),
    ) {
        let needle = needle.to_string();
        let m = if case_sensitive {
            Matcher::Literal { needle: needle.clone(), case_sensitive: true }
        } else {
            Matcher::Literal { needle: needle.to_lowercase(), case_sensitive: false }
        };
        let expected = if case_sensitive { line.contains(&needle) } else { line.to_lowercase().contains(&needle.to_lowercase()) };
        prop_assert_eq!(m.is_match(&line), expected, "line={:?} needle={:?} cs={}", line, needle, case_sensitive);
    }

    #[test]
    fn prop_bug_058_regex_matcher_agrees_with_regex_crate(
        line in line_alphabet(),
        pattern in prop::sample::select(vec!["f[o0]+", "^foo\\s+bar", "(foo|bar)$", "foo", "b.r", "中", "x\\d", ".*"]),
        case_sensitive in any::<bool>(),
    ) {
        let re = regex::RegexBuilder::new(pattern).case_insensitive(!case_sensitive).build().expect("valid pattern");
        let m = Matcher::Regex(re.clone());
        prop_assert_eq!(m.is_match(&line), re.is_match(&line), "line={:?} pattern={:?} cs={}", line, pattern, case_sensitive);
    }

    #[test]
    fn prop_bug_058_invalid_regex_is_an_error_not_a_panic(pattern in prop::sample::select(vec!["foo(", "[", "*", "(?P<", "a{2,1}", "\\", "(?x)(", "(?<=a)", "(?P<n", "[z-a]"])) {
        let dir = TempDir::new("badre");
        std::fs::write(dir.path.join("a.txt"), "foo bar\n").unwrap();
        let ctx = ToolCtx::new(&dir.path, dir.path.join("artifacts"));
        let call = ToolCall { id: "g".into(), name: "grep".into(), arguments: serde_json::json!({"query": pattern, "regex": true}) };
        let r = GrepTool.run(&call, &ctx, 10);
        prop_assert!(r.status.is_error(), "invalid regex {:?} must be an error: {}", pattern, r.preview);
        prop_assert!(r.preview.contains("invalid regex"), "{:?}: {}", pattern, r.preview);
        // The same pattern in literal mode is just a substring search (no error).
        let lit = ToolCall { id: "g2".into(), name: "grep".into(), arguments: serde_json::json!({"query": pattern}) };
        let r2 = GrepTool.run(&lit, &ctx, 10);
        prop_assert_eq!(r2.status, tea_protocol::ToolStatus::Ok, "literal mode must not reject {:?}: {}", pattern, r2.preview);
    }
}

fn rel_path_strategy() -> impl Strategy<Value = String> {
    let seg = prop::sample::select(vec!["a.txt", "b.txt", "src", "sub", "c.rs", "d.log", "note.md"]);
    prop::collection::vec(seg, 1..=3).prop_map(|v| v.join("/"))
}

proptest! {
    #![proptest_config(prop_cfg_fs())]

    #[test]
    fn prop_bug_058_grep_matches_reference_and_surfaces_walk_truncation(
        files in prop::collection::vec((rel_path_strategy(), prop::collection::vec(line_alphabet(), 0..=4)), 0..=6),
        query in query_strategy(),
        regex_mode in any::<bool>(),
        case_sensitive in any::<bool>(),
        max_matches in 1usize..=5,
        walk_cap in 1usize..=8,
    ) {
        let dir = TempDir::new("grep");
        // Materialize the generated files (dedupe paths; skip paths that conflict dir/file).
        let mut written: Vec<(String, String)> = Vec::new();
        for (rel, lines) in &files {
            if written.iter().any(|(r, _)| r == rel) {
                continue;
            }
            let p = dir.path.join(rel);
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let content = if lines.is_empty() { String::new() } else { format!("{}\n", lines.join("\n")) };
            if std::fs::write(&p, &content).is_ok() {
                written.push((rel.clone(), content));
            }
        }
        // Also add a long line to exercise the 500-char snippet cap.
        let long_rel = "zz_long.txt";
        let long_line = format!("{} needle {}", "x".repeat(520), "y".repeat(20));
        if std::fs::write(dir.path.join(long_rel), format!("{long_line}\n")).is_ok() {
            written.push((long_rel.to_string(), format!("{long_line}\n")));
        }

        let ctx = ToolCtx::new(&dir.path, dir.path.join("artifacts"));
        let call = ToolCall {
            id: "g".into(),
            name: "grep".into(),
            arguments: serde_json::json!({
                "query": query,
                "regex": regex_mode,
                "case_sensitive": case_sensitive,
                "max_matches": max_matches,
            }),
        };
        let tool = GrepTool;
        let r = tool.run(&call, &ctx, walk_cap);

        if query.is_empty() {
            prop_assert!(r.status.is_error(), "empty query must be rejected: {}", r.preview);
            return Ok(());
        }
        // Reference: compile the matcher.
        let is_match = match build_matcher(&query, regex_mode, case_sensitive) {
            Ok(m) => m,
            Err(_) => {
                prop_assert!(r.status.is_error(), "invalid regex must be an error: {}", r.preview);
                prop_assert!(r.preview.contains("invalid regex"), "{}", r.preview);
                return Ok(());
            }
        };
        prop_assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);

        let dir_canon = std::fs::canonicalize(&dir.path).unwrap();
        let (walked, walk_truncated) = walk_files(&dir_canon, walk_cap);
        let mut expected_matches: Vec<String> = Vec::new();
        let mut hit_cap = false;
        'files: for f in &walked {
            let Ok(content) = std::fs::read_to_string(f) else { continue };
            let rel = relative_display(&dir_canon, f);
            for (i, line) in content.lines().enumerate() {
                if is_match(line) {
                    if expected_matches.len() >= max_matches {
                        hit_cap = true;
                        break 'files;
                    }
                    let snippet: String = line.chars().take(MAX_LINE_CHARS).collect();
                    expected_matches.push(format!("{rel}:{}: {snippet}", i + 1));
                }
            }
        }
        let mut expected = if expected_matches.is_empty() { format!("no matches for `{query}` under .") } else { expected_matches.join("\n") };
        if hit_cap {
            expected.push_str(&format!("\n[truncated: stopped at {max_matches} matches; narrow path or query]"));
        }
        if walk_truncated {
            expected.push_str(&format!("\n[walk truncated at {walk_cap} files; results may be incomplete — narrow path]"));
        }
        prop_assert_eq!(&r.preview, &expected, "query={:?} regex={} cs={} max={} cap={}", query, regex_mode, case_sensitive, max_matches, walk_cap);
        prop_assert_eq!(r.truncated, hit_cap || walk_truncated, "truncated flag must reflect match cap or walk cap: {}", r.preview);
    }
}
