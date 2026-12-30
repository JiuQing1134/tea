//! Property tests for tea-layout naming laws and path-containment fixes
//! (INV-R-09 / INV-B-117 naming; no proptest-regressions files persisted).

use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_layout::{
    agent_created_files, check_new_path, clean_agent_files, clean_scratch, is_case, normalize_case, normalize_rel, sha256_file, Case, LayoutFile, LayoutRules,
};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-layout-inv-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

const CASES: [Case; 4] = [Case::Snake, Case::Kebab, Case::Camel, Case::Pascal];

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_naming_normalize_case_is_conforming_and_idempotent(input in prop::collection::vec(any::<char>(), 0..24).prop_map(|v| v.into_iter().collect::<String>())) {
        let has_word_char = input.chars().any(|c| c.is_ascii_alphanumeric());
        for case in CASES {
            let out = normalize_case(&input, case);
            if !has_word_char {
                prop_assert!(out.is_empty(), "no alphanumeric => empty, got {out:?} for case {case:?}");
                continue;
            }
            prop_assert!(!out.is_empty(), "non-empty words => non-empty output");
            prop_assert!(out.is_ascii(), "output is ASCII: {out:?}");
            prop_assert_eq!(normalize_case(&out, case), out.clone(), "normalize_case must be idempotent for {:?}", case);
            prop_assert!(is_case(&out, case), "output must satisfy is_case({out:?}, {case:?})");
            // Every output is built only from the lowercase words of the input.
            for c in out.chars() {
                prop_assert!(c.is_ascii_alphanumeric() || c == '_' || c == '-', "unexpected char {c:?} in {out:?}");
            }
        }
    }

    #[test]
    fn prop_normalize_rel_idempotent_and_slash_normalized(raw in "[A-Za-z0-9_./\\\\ -]{0,32}") {
        let once = normalize_rel(&raw);
        prop_assert!(!once.contains('\\'), "backslashes normalized: {raw:?} -> {once:?}");
        prop_assert!(!once.starts_with("./"), "leading ./ stripped: {raw:?} -> {once:?}");
        prop_assert!(once.len() <= 1 || !once.ends_with('/'), "trailing / stripped: {raw:?} -> {once:?}");
        prop_assert_eq!(normalize_rel(&once), once, "idempotent");
    }
}

#[test]
fn inv_r_09_layout_rules_reject_drive_prefixes_traversal_and_aliases() {
    let dir = TempDir::new("rules");
    let root = dir.path();
    std::fs::write(root.join("Cargo.toml"), "").unwrap();
    let file: LayoutFile = toml::from_str(
        r#"
language = "rust"
scratch_dir = "C:/Windows/Temp"
[dirs]
src = "D:relative"
tests = "tests/../../escape"
docs = "docs:stream"
data = "custom/data"
"#,
    )
    .unwrap();
    let rules = LayoutRules::build(root, Some(file), None, None, false);
    assert_eq!(rules.scratch_dir, ".tea/scratch", "absolute drive paths must be rejected");
    assert_eq!(rules.dirs.src, "src", "drive-relative path must be rejected");
    assert_eq!(rules.dirs.tests, "tests", "traversal path must be rejected");
    assert_eq!(rules.dirs.docs, "docs", "ADS/colon path must be rejected");
    assert_eq!(rules.dirs.data, "custom/data", "valid relative dir is kept");
    // Defense in depth: any resolved scratch dir joined onto the root stays inside it.
    assert!(root.join(&rules.scratch_dir).starts_with(root));

    let file2: LayoutFile = toml::from_str(
        r#"
language = "rust"
scratch_dir = ".tea/tmp"
[dirs]
src = "source"
"#,
    )
    .unwrap();
    let rules2 = LayoutRules::build(root, Some(file2), None, None, false);
    assert_eq!(rules2.scratch_dir, ".tea/tmp");
    assert_eq!(rules2.dirs.src, "source");
}

#[test]
fn inv_r_09_ledger_and_scratch_never_touch_files_outside_the_workspace() {
    let dir = TempDir::new("ledger");
    let root = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "outside content\n").unwrap();
    let outside_hash = sha256_file(&outside).unwrap();

    // A malicious/committed ledger entry pointing outside the workspace.
    std::fs::create_dir_all(root.join(".tea")).unwrap();
    let malicious = serde_json::json!({"path": "../outside.txt", "action": "created", "sha256": outside_hash});
    let forward = serde_json::json!({"path": "sub/../../outside.txt", "action": "created", "sha256": outside_hash});
    std::fs::write(root.join(".tea/agent-files.jsonl"), format!("{malicious}\n{forward}\n")).unwrap();

    assert!(agent_created_files(&root).is_empty(), "escaping ledger entries must not be listed as workspace files");
    let outcome = clean_agent_files(&root, true);
    assert!(outcome.removed.is_empty(), "no outside file may be removed: {outcome:?}");
    assert!(outcome.skipped.iter().any(|s| s.contains("escapes the workspace")), "{outcome:?}");
    assert!(outside.is_file(), "outside file must still exist");

    // clean_scratch with an absolute / traversal path refuses instead of deleting.
    let outside_dir = dir.path().join("outside_dir");
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::write(outside_dir.join("keep.txt"), "keep").unwrap();
    let bad = clean_scratch(&root, "../outside_dir", true);
    assert!(bad.removed.is_empty());
    assert!(bad.skipped.iter().any(|s| s.contains("not a safe workspace-relative directory")), "{bad:?}");
    assert!(outside_dir.join("keep.txt").is_file(), "outside dir must survive");
    let bad_drive = clean_scratch(&root, "C:/Windows/Temp", true);
    assert!(bad_drive.removed.is_empty());
    assert!(bad_drive.skipped.iter().any(|s| s.contains("not a safe workspace-relative directory")), "{bad_drive:?}");

    // A legitimate in-workspace entry still works end-to-end.
    let inner = root.join("src/created.rs");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(&inner, "fn x() {}\n").unwrap();
    let inner_hash = sha256_file(&inner).unwrap();
    let entry = serde_json::json!({"path": "src/created.rs", "action": "created", "sha256": inner_hash});
    let mut ledger = std::fs::read_to_string(root.join(".tea/agent-files.jsonl")).unwrap();
    ledger.push_str(&format!("{entry}\n"));
    std::fs::write(root.join(".tea/agent-files.jsonl"), ledger).unwrap();
    let listed = agent_created_files(&root);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, "src/created.rs");
    let cleaned = clean_agent_files(&root, true);
    assert_eq!(cleaned.removed, vec!["src/created.rs".to_string()]);
    assert!(!inner.exists());
    assert!(outside.is_file());
}

#[test]
fn inv_r_09_check_new_path_rejects_traversal_instead_of_allowing_it() {
    let dir = TempDir::new("paths");
    let root = dir.path();
    std::fs::write(root.join("Cargo.toml"), "").unwrap();
    let file: LayoutFile = toml::from_str("language = \"rust\"\n").unwrap();
    let rules = LayoutRules::build(root, Some(file), None, None, false);
    for bad in ["src/../src/lib.rs", "src/./lib.rs", "C:/tmp/x.rs", "../../x.rs", ".tea/../evil.rs", "src//lib.rs"] {
        let v = check_new_path(&rules, root, bad).unwrap_or_else(|| panic!("{bad} must be rejected"));
        assert_eq!(v.rule, "path", "{bad}: {v:?}");
        assert!(v.suggestion.is_none(), "no rewrite suggestion for unsafe paths: {v:?}");
    }
    assert!(check_new_path(&rules, root, "src/good_name.rs").is_none());
    assert!(check_new_path(&rules, root, "./src/good_name.rs").is_none(), "leading ./ is normalized");
}

#[test]
fn inv_r_44_normalize_case_is_idempotent_for_single_letter_words_in_camel_and_pascal() {
    // A single pass joined single-letter words into a new uppercase run
    // ("AA" / "aBC"), which the acronym splitter re-read differently, so the
    // output violated is_case and changed on a second normalize.
    for case in [Case::Camel, Case::Pascal] {
        for input in ["a_b", "a_B_c", "x_y_z", "aA", "A_b", "a-b-c", "v2_api"] {
            let once = normalize_case(input, case);
            assert!(is_case(&once, case), "normalize_case({input:?}, {case:?}) = {once:?} must satisfy is_case");
            assert_eq!(normalize_case(&once, case), once, "idempotent for {input:?} / {case:?}");
        }
    }
    assert_eq!(normalize_case("JsonParser", Case::Pascal), "JsonParser");
    assert_eq!(normalize_case("json_parser", Case::Pascal), "JsonParser");
    assert_eq!(normalize_case("json-parser", Case::Camel), "jsonParser");
}

#[test]
fn inv_r_45_normalize_rel_is_idempotent_when_slash_follows_whitespace() {
    // "a /" -> popped trailing slash exposed trailing whitespace ("a ").
    assert_eq!(normalize_rel("a /"), "a");
    assert_eq!(normalize_rel("a / "), "a");
    assert_eq!(normalize_rel("a//"), "a");
    for raw in ["a /", "a / ", " ./x ", "a\\b/", "/", ".", "a//b"] {
        let once = normalize_rel(raw);
        assert_eq!(normalize_rel(&once), once, "normalize_rel({raw:?}) = {once:?} must be idempotent");
    }
}
