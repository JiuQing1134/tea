//! Property tests for tea-layout (BUG-117).
//!
//! The fixed regression (`docs_scripts_config_data_assets_route_by_kind` in
//! `src/check.rs`) pins `.docx/.pptx/.xlsx` examples; these properties
//! generalize over every document extension (including the Office formats and
//! arbitrary valid document names) and over `normalize_rel` path shapes.

use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tea_layout::{check_new_path, classify, normalize_rel, FileKind, LayoutMode, LayoutRules};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// RAII temp dir (pid + nanos + atomic counter) so parallel property cases never collide.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-layout-props-{tag}-{}-{nanos}-{n}", std::process::id()));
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

/// Every document extension the convention accepts: text formats plus the
/// Office deliverables that BUG-117 misclassified as non-documents.
const DOC_EXTS: &[&str] = &["md", "markdown", "rst", "txt", "adoc", "tex", "typ", "docx", "pptx", "xlsx", "odt", "ods", "odp"];

/// Strict Rust workspace rules over a fresh temp root (Cargo.toml selects the Rust profile).
fn rust_rules_fixture(tag: &str) -> (TempDir, LayoutRules) {
    let d = TempDir::new(tag);
    std::fs::write(d.path().join("Cargo.toml"), "").unwrap();
    let r = LayoutRules::build(d.path(), None, Some(LayoutMode::Enforce), None, false);
    (d, r)
}

/// A generated file stem that is always a valid lower-case document name:
/// starts with an alphabetic word and joins `[a-z][a-z0-9]{1,9}` words with `-`.
fn doc_stem() -> impl Strategy<Value = String> {
    prop::collection::vec("[a-z][a-z0-9]{1,9}", 1..=3)
        .prop_map(|words| format!("report-{}", words.join("-")))
        // The convention deliberately rejects sloppy suffixes (`-final`, `-old`, `-new`,
        // `-v2`, `-v3`, `-copy`), so keep generated "valid document names" out of that set;
        // otherwise a random word such as "v2" makes this property flaky.
        .prop_filter("avoid sloppy/junk suffixes", |s| {
            let lower = s.to_ascii_lowercase();
            !["_copy", "-copy", "_final", "-final", "_old", "-old", "_new", "-new", "_v2", "-v2", "_v3", "-v3"].iter().any(|suf| lower.ends_with(suf))
        })
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-117: every document extension — text or Office (.docx/.pptx/.xlsx/.odt/.ods/.odp),
    /// lower or upper case — classifies as `FileKind::Doc`.
    #[test]
    fn prop_bug_117_office_and_text_doc_extensions_classify_as_doc(
        ext in prop::sample::select(DOC_EXTS.to_vec()),
        upper in any::<bool>(),
        stem in doc_stem(),
    ) {
        let (d, r) = rust_rules_fixture("classify");
        let ext = if upper { ext.to_ascii_uppercase() } else { ext.to_string() };
        let fname = format!("{stem}.{ext}");
        prop_assert_eq!(classify(&r, &fname), FileKind::Doc, "file {} must classify as a document", fname);
        // Classification is deterministic for the same input.
        prop_assert_eq!(classify(&r, &fname), classify(&r, &fname));
        let _ = d;
    }

    /// BUG-117: a document (text OR Office deliverable) created at the workspace root is
    /// relocated to `docs/<name>` (never junk/scratch), and the same name under `docs/` is
    /// accepted without a violation.
    #[test]
    fn prop_bug_117_office_deliverables_route_to_docs(
        ext in prop::sample::select(DOC_EXTS.to_vec()),
        stem in doc_stem(),
    ) {
        let (d, r) = rust_rules_fixture("route");
        let fname = format!("{stem}.{ext}");
        let root_violation = check_new_path(&r, d.path(), &fname).expect("a root-level document must be relocated");
        prop_assert_eq!(root_violation.rule.as_str(), "root-file", "message: {}", root_violation.message);
        let expected = format!("docs/{fname}");
        prop_assert_eq!(root_violation.suggestion.as_deref(), Some(expected.as_str()), "message: {}", root_violation.message);
        // The suggested location itself is compliant.
        prop_assert!(check_new_path(&r, d.path(), &expected).is_none(), "{} must be accepted under docs/", expected);
        let _ = d;
    }

    /// BUG-117: classification is case-insensitive on the extension and stable across calls
    /// for arbitrary generated extensions (including unknown ones).
    #[test]
    fn prop_bug_117_classification_is_case_insensitive_and_stable(ext in "[a-zA-Z0-9]{1,8}") {
        let (d, r) = rust_rules_fixture("case");
        let lower = classify(&r, &format!("report.{}", ext.to_ascii_lowercase()));
        let upper = classify(&r, &format!("report.{}", ext.to_ascii_uppercase()));
        let mixed = classify(&r, &format!("report.{ext}"));
        prop_assert_eq!(lower, upper);
        prop_assert_eq!(lower, mixed);
        prop_assert_eq!(lower, classify(&r, &format!("report.{ext}")));
        // An Office extension in any casing is always a document.
        if ext.eq_ignore_ascii_case("docx") || ext.eq_ignore_ascii_case("pptx") || ext.eq_ignore_ascii_case("xlsx") {
            prop_assert_eq!(mixed, FileKind::Doc);
        }
        let _ = d;
    }

    /// BUG-117 exported `normalize_rel`: removes backslashes and leading `./`, only keeps a
    /// trailing `/` for the root path itself, and never changes the alphanumeric content of
    /// the path. Normalization reaches its fixpoint after one pass plus trimming (a path
    /// like `"a \\"` trims *before* the trailing separator is popped, so the first pass can
    /// leave a trailing space; the second pass is the stable form).
    #[test]
    fn prop_bug_117_normalize_rel_is_idempotent(raw in "[./\\\\a-zA-Z0-9_ -]{0,40}") {
        let once = normalize_rel(&raw);
        let fixed = once.trim().to_string();
        prop_assert_eq!(normalize_rel(&fixed), fixed.clone(), "normalize_rel must be idempotent on its trimmed output: {:?} -> {:?}", raw, once);
        prop_assert_eq!(normalize_rel(&once), fixed.clone(), "a second pass reaches the trimmed fixpoint: {:?} -> {:?}", raw, once);
        prop_assert!(!fixed.contains('\\'), "backslashes are normalized away: {:?} -> {:?}", raw, once);
        prop_assert!(!fixed.starts_with("./"), "leading ./ is stripped: {:?} -> {:?}", raw, once);
        prop_assert!(fixed.len() <= 1 || !fixed.ends_with('/'), "trailing / is stripped: {:?} -> {:?}", raw, once);
        let alnum = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>();
        prop_assert_eq!(alnum(&raw), alnum(&once), "only separators/dot prefixes/outer whitespace may change: {:?} -> {:?}", raw, once);
    }

    /// BUG-117 exported `normalize_rel`: generated clean relative paths (forward or Windows
    /// separators, optional `./` prefixes) normalize to their canonical forward-slash form.
    #[test]
    fn prop_bug_117_normalize_rel_canonicalizes_clean_relative_paths(
        segs in prop::collection::vec("[a-z0-9]{1,6}", 1..=4),
        sep in prop::sample::select(vec!["/", "\\"]),
        prefix in prop::sample::select(vec!["", "./", "././"]),
    ) {
        let raw = format!("{prefix}{}", segs.join(sep));
        let expected = segs.join("/");
        prop_assert_eq!(normalize_rel(&raw), expected.clone(), "raw {:?}", raw);
        prop_assert_eq!(normalize_rel(&format!("{expected}/")), expected.clone());
        prop_assert_eq!(normalize_rel(&format!("./{expected}/")), expected);
    }
}
