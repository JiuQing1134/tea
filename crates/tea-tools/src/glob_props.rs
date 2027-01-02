//! Property tests for `glob` (BUG-058): pattern matching against an
//! independent regex reference, `walk_files` truncation/cap invariants, and
//! GlobTool surface flags.
//!
//! Declared from `glob.rs` as `#[cfg(test)] #[path = "glob_props.rs"] mod props;`.

use super::*;
use proptest::prelude::*;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};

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
        let path = std::env::temp_dir().join(format!("tea-prop-glob-{tag}-{}-{nanos}-{n}", std::process::id()));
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

fn seg_token() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["a", "b", "src", "lib", "main.rs", "x.txt", "foo"]).prop_map(str::to_string)
}

fn pat_seg() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => seg_token(),
        2 => seg_token().prop_map(|s| format!("{s}*")),
        2 => seg_token().prop_map(|s| format!("*{s}")),
        1 => seg_token().prop_map(|s| format!("*{s}*")),
        1 => prop::sample::select(vec!["?b".to_string(), "a?".to_string(), "?".to_string(), "?.rs".to_string()]),
        1 => Just("*".to_string()),
    ]
}

/// Patterns restricted to: optional leading `**/`, 1..=3 wildcard segments,
/// optional trailing `/**`. The exact same shape is converted to a regex below.
fn pattern_strategy() -> impl Strategy<Value = String> {
    (any::<bool>(), prop::collection::vec(pat_seg(), 1..=3), any::<bool>()).prop_map(|(lead, segs, trail)| {
        let mut p = String::new();
        if lead {
            p.push_str("**/");
        }
        p.push_str(&segs.join("/"));
        if trail {
            p.push_str("/**");
        }
        p
    })
}

fn path_strategy() -> impl Strategy<Value = String> {
    let seg = prop::sample::select(vec!["a", "b", "src", "lib", "main.rs", "x.txt", "foo", "bar.rs", "other"]);
    prop::collection::vec(seg, 1..=4).prop_map(|v| v.join("/"))
}

/// Independent regex translation of the generated pattern grammar.
fn pattern_regex(pattern: &str) -> (regex::Regex, bool) {
    let mut rest = pattern;
    let mut pre = String::new();
    if let Some(r) = rest.strip_prefix("**/") {
        pre.push_str("(?:[^/]+/)*");
        rest = r;
    }
    let mut suf = String::new();
    if let Some(r) = rest.strip_suffix("/**") {
        suf.push_str("(?:/[^/]+)*");
        rest = r;
    }
    let mut core = String::new();
    for (i, seg) in rest.split('/').enumerate() {
        if i > 0 {
            core.push('/');
        }
        for ch in seg.chars() {
            match ch {
                '*' => core.push_str("[^/]*"),
                '?' => core.push_str("[^/]"),
                c => core.push_str(&regex::escape(&c.to_string())),
            }
        }
    }
    let re = regex::Regex::new(&format!("^{pre}{core}{suf}$")).expect("generated pattern regex");
    (re, !pattern.contains('/'))
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_058_glob_match_agrees_with_regex_reference(pattern in pattern_strategy(), path in path_strategy()) {
        let (re, basename_ok) = pattern_regex(&pattern);
        let full = re.is_match(&path);
        let basename = path.rsplit('/').next().unwrap_or(&path);
        let expected = full || (basename_ok && re.is_match(basename));
        prop_assert_eq!(glob_match(&pattern, &path), expected, "pattern={:?} path={:?} re={:?}", pattern, path, re.as_str());

        // Backslash separators behave identically (Windows-normalized).
        let win_pat = pattern.replace('/', "\\");
        let win_path = path.replace('/', "\\");
        prop_assert_eq!(glob_match(&win_pat, &win_path), expected, "pattern={:?} win_path={:?}", win_pat, win_path);
    }

    #[test]
    fn prop_bug_058_glob_match_literal_pattern_is_exact(lit in prop::sample::select(vec!["main.rs", "src", "foo", "x.txt"]), path in path_strategy()) {
        let full = path == lit;
        let basename = path.rsplit('/').next().unwrap_or(&path) == lit;
        prop_assert_eq!(glob_match(lit, &path), full || basename, "lit={:?} path={:?}", lit, path);
    }
}

fn rel_file_path() -> impl Strategy<Value = String> {
    let dir =
        prop::option::of(prop::sample::select(vec!["sub", "nested/deep", "nested", "a", ".git", "target", "node_modules", ".tea", "__pycache__", ".venv"]));
    let name = prop::sample::select(vec!["a.txt", "b.rs", "c.md", "d", "e.log"]);
    (dir, name).prop_map(|(d, n)| match d {
        Some(d) => format!("{d}/{n}"),
        None => n.to_string(),
    })
}

fn materialize_tree(dir: &std::path::Path, rels: &[String]) -> Vec<String> {
    let mut written: BTreeSet<String> = BTreeSet::new();
    for rel in rels {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                continue;
            }
        }
        if std::fs::write(&p, "x").is_ok() {
            written.insert(rel.replace('\\', "/"));
        }
    }
    written.into_iter().filter(|r| !r.split('/').any(|c| WALK_SKIP_DIRS.contains(&c))).collect()
}

proptest! {
    #![proptest_config(prop_cfg_fs())]

    #[test]
    fn prop_bug_058_walk_files_cap_truncation_equals_more_files_exist(
        rels in prop::collection::vec(rel_file_path(), 0..=10),
        cap in 0usize..=12,
    ) {
        let dir = TempDir::new("walk");
        let visible = materialize_tree(&dir.path, &rels);
        let dir_canon = std::fs::canonicalize(&dir.path).unwrap();
        let (files, truncated) = walk_files(&dir_canon, cap);
        prop_assert_eq!(files.len(), visible.len().min(cap), "files={:?} visible={:?} cap={}", files, visible, cap);
        prop_assert_eq!(truncated, visible.len() > cap, "truncated must be true iff more files exist than the cap (visible={}, cap={})", visible.len(), cap);
        prop_assert!(files.windows(2).all(|w| w[0] < w[1]), "walk_files output must be strictly sorted: {:?}", files);
        let got: Vec<String> = files.iter().map(|p| relative_display(&dir_canon, p)).collect();
        for g in &got {
            prop_assert!(visible.contains(g), "unexpected/hidden file in walk: {} (visible={:?})", g, visible);
        }
        if !truncated {
            let mut expected: Vec<std::path::PathBuf> = visible.iter().map(|r| dir_canon.join(r)).collect();
            expected.sort();
            let expected: Vec<String> = expected.iter().map(|p| relative_display(&dir_canon, p)).collect();
            prop_assert_eq!(got, expected);
        }
    }

    #[test]
    fn prop_bug_058_glob_tool_surfaces_walk_and_match_truncation(
        rels in prop::collection::vec(rel_file_path(), 0..=8),
        pattern in pattern_strategy(),
        max_results in 1usize..=5,
        cap in 1usize..=12,
    ) {
        let dir = TempDir::new("globtool");
        let visible = materialize_tree(&dir.path, &rels);
        let ctx = ToolCtx::new(&dir.path, dir.path.join("artifacts"));
        let call = ToolCall {
            id: "g".into(),
            name: "glob".into(),
            arguments: serde_json::json!({"pattern": pattern, "max_results": max_results}),
        };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let r = rt.block_on(GlobTool.run(&call, &ctx, cap));

        // New contract: nonmatching paths never consume the walk cap. For this
        // small tree (well below the 500k scan safety cap), the walker collects
        // all pattern matches, sorts them, then takes at most `cap` matches.
        let mut all_matches: Vec<String> = visible
            .iter()
            .filter(|rel| glob_match(&pattern, rel))
            .cloned()
            .collect();
        // Paths are compared folder by folder: `a/x` comes before `a.txt`.
        all_matches.sort_by(|a, b| Path::new(a).cmp(Path::new(b)));
        all_matches.dedup();
        let walk_truncated = all_matches.len() > cap;
        let mut matches: Vec<String> = all_matches.into_iter().take(cap).collect();
        matches.sort();
        let total = matches.len();
        let match_truncated = total > max_results;
        matches.truncate(max_results);
        let mut expected = if matches.is_empty() { format!("no files matched pattern `{pattern}` under .") } else { matches.join("\n") };
        if match_truncated {
            expected.push_str(&format!("\n[truncated: showing {max_results} of {total} matches; narrow the pattern or path]"));
        }
        if walk_truncated {
            expected.push_str(&format!("\n[walk truncated at {cap} files; results may be incomplete — narrow the path]"));
        }
        prop_assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
        prop_assert_eq!(&r.preview, &expected, "pattern={:?} max={} cap={} visible={:?}", pattern, max_results, cap, visible);
        prop_assert_eq!(r.truncated, match_truncated || walk_truncated, "pattern={:?} max={} cap={}", pattern, max_results, cap);
    }
}
