//! Path checking: classify, validate name/location, and suggest the
//! convention-compliant path for a *new* file.

use crate::naming::{is_case, is_lower_words, normalize_case, Case};
use crate::rules::{normalize_rel, profile_info, LayoutRules, ProfileKind, TestStyle};
use std::path::Path;

/// What a file is, derived from its extension and name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Code,
    Test,
    Doc,
    Script,
    Config,
    Data,
    Asset,
    Scratch,
    Other,
}

impl FileKind {
    pub fn label(self) -> &'static str {
        match self {
            FileKind::Code => "source",
            FileKind::Test => "test",
            FileKind::Doc => "documentation",
            FileKind::Script => "script",
            FileKind::Config => "config",
            FileKind::Data => "data",
            FileKind::Asset => "asset",
            FileKind::Scratch => "scratch",
            FileKind::Other => "other",
        }
    }
}

/// A layout-convention violation for one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// Machine-readable rule id: `location`, `root-file`, `root-dir`, `naming`, `junk`, `scratch`.
    pub rule: String,
    pub path: String,
    pub message: String,
    /// Convention-compliant replacement path (relative, forward slashes), when one is derivable.
    pub suggestion: Option<String>,
}

impl Violation {
    /// One-line message the model sees in the blocked tool result.
    pub fn render(&self) -> String {
        match &self.suggestion {
            Some(s) => format!("[layout] {} Suggested path: `{}`.", self.message, s),
            None => format!("[layout] {}", self.message),
        }
    }
}

const TEMP_EXTS: &[&str] = &["tmp", "temp", "bak", "log", "orig", "swp", "swo", "old", "cache", "part", "crdownload"];
const DOC_EXTS: &[&str] = &["md", "markdown", "rst", "txt", "adoc", "tex", "typ", "docx", "pptx", "xlsx", "odt", "ods", "odp"];
const SCRIPT_EXTS: &[&str] = &["sh", "bash", "zsh", "ps1", "bat", "cmd", "fish"];
const CONFIG_EXTS: &[&str] = &["json", "jsonc", "toml", "yaml", "yml", "ini", "cfg", "conf", "xml", "properties", "env"];
const DATA_EXTS: &[&str] = &["csv", "tsv", "jsonl", "ndjson", "parquet", "sqlite", "sqlite3", "db", "dat"];
const ASSET_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "svg", "webp", "ico", "bmp", "tiff", "mp3", "wav", "ogg", "flac", "mp4", "mov", "webm", "ttf", "otf", "woff", "woff2", "pdf",
];
/// Widely used languages without a dedicated profile: treated as source code
/// (lower-case words, suggested into the src directory when configured).
const OTHER_CODE_EXTS: &[&str] = &[
    "java", "kt", "kts", "scala", "cs", "rb", "php", "swift", "m", "mm", "lua", "pl", "pm", "r", "jl", "dart", "ex", "exs", "erl", "hrl", "hs", "ml", "mli",
    "fs", "fsx", "clj", "cljs", "sql", "vue", "svelte", "astro", "zig", "nim", "v", "d", "elm", "rkt", "scm",
];

const JUNK_EXACT: &[&str] =
    &["untitled", "tmp", "temp", "tempfile", "new", "copy", "file", "misc", "stuff", "asdf", "foo", "bar", "baz", "test1", "test2", "file1", "file2"];
const JUNK_PREFIX: &[&str] = &["untitled", "tempfile", "tmp_", "temp_", "newfile", "new_file"];
const JUNK_SUFFIX: &[&str] = &["_copy", "-copy", "副本"];

fn is_temp_ext(ext: &str) -> bool {
    TEMP_EXTS.contains(&ext)
}

fn split_ext(fname: &str) -> (&str, &str) {
    match fname.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, ext),
        _ => (fname, ""),
    }
}

fn valid_name_chars(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-') && !name.starts_with('-') && !name.ends_with('-')
}

/// Every source extension the convention knows about (all built-in profiles
/// plus the common other languages), so a `.py` file in a Rust workspace is
/// still classified as source code.
const KNOWN_CODE_EXTS: &[&str] =
    &["rs", "py", "pyi", "ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts", "go", "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "hxx", "inl"];

fn is_code_ext(rules: &LayoutRules, ext: &str) -> bool {
    rules.profile_for_ext(ext).is_some() || KNOWN_CODE_EXTS.contains(&ext) || OTHER_CODE_EXTS.contains(&ext)
}

fn is_testish(stem: &str) -> bool {
    let lower = stem.to_ascii_lowercase();
    lower.starts_with("test_")
        || lower.ends_with("_test")
        || lower.ends_with("-test")
        || lower.ends_with("_spec")
        || lower.ends_with("-spec")
        || lower.ends_with(".test")
        || lower.ends_with(".spec")
        || lower == "test"
        || lower == "tests"
        || lower == "spec"
}

/// Classify a file name into a [`FileKind`] using the effective rules.
pub fn classify(rules: &LayoutRules, fname: &str) -> FileKind {
    let (stem, ext) = split_ext(fname);
    let lower = ext.to_ascii_lowercase();
    if lower.is_empty() && !fname.contains('.') {
        // No extension: treat `.gitignore`-style names as config, others as docs only when readable.
        if fname.starts_with('.') {
            return FileKind::Config;
        }
        return FileKind::Other;
    }
    if is_temp_ext(&lower) {
        return FileKind::Scratch;
    }
    if is_code_ext(rules, &lower) {
        return if is_testish(stem) { FileKind::Test } else { FileKind::Code };
    }
    if DOC_EXTS.contains(&lower.as_str()) {
        return FileKind::Doc;
    }
    if SCRIPT_EXTS.contains(&lower.as_str()) {
        return FileKind::Script;
    }
    if CONFIG_EXTS.contains(&lower.as_str()) {
        return FileKind::Config;
    }
    if DATA_EXTS.contains(&lower.as_str()) {
        return FileKind::Data;
    }
    if ASSET_EXTS.contains(&lower.as_str()) {
        return FileKind::Asset;
    }
    FileKind::Other
}

/// Detect placeholder / junk stems. `strict` adds very short and sloppy suffixes
/// (single language projects); the lenient check only catches obvious junk so
/// generic workspaces stay usable.
fn junk_reason(stem: &str, strict: bool) -> Option<&'static str> {
    let lower = stem.to_ascii_lowercase();
    if JUNK_EXACT.contains(&lower.as_str()) {
        return Some("placeholder name");
    }
    if JUNK_PREFIX.iter().any(|p| lower.starts_with(p)) {
        return Some("placeholder name");
    }
    if JUNK_SUFFIX.iter().any(|s| lower.ends_with(s)) {
        return Some("copy suffix");
    }
    if lower.contains('(') || lower.contains(')') {
        return Some("duplicate-number suffix");
    }
    if lower.starts_with("tmp") && lower.len() > 3 && (lower.as_bytes()[3] == b'_' || lower.as_bytes()[3] == b'-' || lower.as_bytes()[3].is_ascii_digit()) {
        return Some("temporary file name");
    }
    if strict {
        if lower.chars().count() <= 1 {
            return Some("name too short");
        }
        for suffix in ["_final", "-final", "_old", "-old", "_new", "-new", "_v2", "-v2", "_v3", "-v3", " 2"] {
            if lower.ends_with(suffix) && lower.len() > suffix.len() {
                return Some("sloppy version suffix");
            }
        }
        if lower.chars().all(|c| c.is_ascii_digit()) {
            return Some("numeric-only name");
        }
    }
    None
}

fn is_tempish_stem(stem: &str) -> bool {
    let lower = stem.to_ascii_lowercase();
    lower.starts_with("tmp")
        || lower.starts_with("temp")
        || lower.starts_with("untitled")
        || lower == "scratch"
        || lower == "junk"
        || lower == "trash"
        || lower == "garbage"
}

/// Preferred case for a profile's source files. `.tsx`/`.jsx` components are
/// PascalCase; other JS/TS modules prefer kebab-case; everything else snake_case.
fn preferred_code_case(profile: Option<ProfileKind>, ext: &str) -> Case {
    match profile {
        Some(ProfileKind::Js) => {
            if matches!(ext, "tsx" | "jsx") {
                Case::Pascal
            } else {
                Case::Kebab
            }
        }
        _ => Case::Snake,
    }
}

fn allowed_code_cases(profile: Option<ProfileKind>, ext: &str) -> &'static [Case] {
    match profile {
        Some(p) => {
            let info = profile_info(p);
            if p == ProfileKind::Js && matches!(ext, "tsx" | "jsx") {
                &[Case::Pascal]
            } else {
                info.src_case
            }
        }
        None => &[Case::Snake, Case::Kebab],
    }
}

fn clean_ascii(name: &str) -> String {
    let mut out = String::new();
    let mut last_sep = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_sep = false;
        } else if !last_sep {
            out.push('_');
            last_sep = true;
        }
    }
    out.trim_matches('_').to_string()
}

/// Replace non-ASCII / space characters with underscores but otherwise keep the
/// name (used for scratch files, where readability matters more than style).
fn scratch_safe_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "scratch.txt".to_string()
    } else {
        trimmed
    }
}

/// Compute the convention-compliant file name for `fname` placed in `dir` by
/// its kind / profile. Returns `None` when the name cannot be meaningfully
/// rewritten (e.g. placeholder names that need a human-chosen module name).
fn normalized_file_name(rules: &LayoutRules, kind: FileKind, fname: &str) -> Option<String> {
    let (stem, ext) = split_ext(fname);
    let ext_lower = ext.to_ascii_lowercase();
    let profile = if ext_lower.is_empty() { None } else { rules.profile_for_ext(&ext_lower) };
    match kind {
        FileKind::Scratch | FileKind::Other => Some(scratch_safe_name(fname)),
        FileKind::Test => {
            let style = profile.map(|p| profile_info(p).test_style).unwrap_or(TestStyle::Any);
            let base = test_base(stem);
            if base.is_empty() {
                return None;
            }
            let base = match style {
                TestStyle::Python => normalize_case(&base, Case::Snake),
                TestStyle::Rust | TestStyle::C | TestStyle::Go => normalize_case(&base, Case::Snake),
                TestStyle::Js => normalize_case(&base, Case::Kebab),
                TestStyle::Any => normalize_case(&base, Case::Snake),
            };
            if base.is_empty() {
                return None;
            }
            let e = if ext_lower.is_empty() { "txt".to_string() } else { ext_lower };
            Some(match style {
                TestStyle::Python => format!("test_{base}.{e}"),
                TestStyle::Js => format!("{base}.test.{e}"),
                _ => format!("{base}_test.{e}"),
            })
        }
        FileKind::Code => {
            let pref = preferred_code_case(profile, &ext_lower);
            let keep = profile.map(|p| profile_info(p).entry_names.contains(&stem)).unwrap_or(false);
            let base = if keep { stem.to_string() } else { normalize_case(stem, pref) };
            if base.is_empty() {
                return None;
            }
            Some(if ext_lower.is_empty() { base } else { format!("{base}.{ext_lower}") })
        }
        FileKind::Doc | FileKind::Script | FileKind::Config | FileKind::Data | FileKind::Asset => {
            let pref = if stem.contains('-') { Case::Kebab } else { Case::Snake };
            let base = normalize_case(stem, pref);
            if base.is_empty() {
                return None;
            }
            Some(if ext_lower.is_empty() { base } else { format!("{base}.{ext_lower}") })
        }
    }
}

/// Strip test markers (`test_x`, `x_test`, `x.test`, `x-spec`, ...) from a stem.
fn test_base(stem: &str) -> String {
    let lower = stem.to_ascii_lowercase();
    let mut base = stem.to_string();
    for prefix in ["test_", "test-", "tests_", "spec_", "spec-"] {
        if lower.starts_with(prefix) {
            base = stem[prefix.len()..].to_string();
            break;
        }
    }
    let lower2 = base.to_ascii_lowercase();
    for suffix in ["_test", "-test", "_spec", "-spec", ".test", ".spec"] {
        if lower2.ends_with(suffix) && base.len() > suffix.len() {
            base = base[..base.len() - suffix.len()].to_string();
            break;
        }
    }
    if matches!(base.to_ascii_lowercase().as_str(), "test" | "tests" | "spec" | "") {
        "main".to_string()
    } else {
        base
    }
}

fn normalize_dir_segment(seg: &str, case: Case) -> Option<String> {
    let n = normalize_case(seg, case);
    if n.is_empty() {
        None
    } else {
        Some(n)
    }
}

/// Build the convention-compliant destination for a misplaced file.
/// `dirs` are the current directory segments (empty = root).
fn suggest_destination(rules: &LayoutRules, dirs: &[&str], fname: &str, kind: FileKind) -> Option<String> {
    let new_name = normalized_file_name(rules, kind, fname)?;
    let (_, ext) = split_ext(fname);
    let ext_lower = ext.to_ascii_lowercase();
    let profile = if ext_lower.is_empty() { None } else { rules.profile_for_ext(&ext_lower) };
    let dest: String = match kind {
        FileKind::Code => {
            if profile == Some(ProfileKind::Go) && dirs.is_empty() {
                // Go packages live at the root; only the file name is normalized.
                return Some(new_name);
            }
            let base = rules.src_fallback.clone();
            if dirs.is_empty() {
                format!("{base}/{new_name}")
            } else {
                let case = profile.map(|p| profile_info(p).dir_case[0]).unwrap_or(Case::Snake);
                let mut parts: Vec<String> = vec![base];
                for d in dirs {
                    parts.push(normalize_dir_segment(d, case).unwrap_or_else(|| clean_ascii(d)));
                }
                parts.push(new_name);
                parts.join("/")
            }
        }
        FileKind::Test => {
            if profile == Some(ProfileKind::Go) && dirs.is_empty() {
                return Some(new_name);
            }
            format!("{}/{}", rules.dirs.tests, new_name)
        }
        FileKind::Doc => format!("{}/{}", rules.dirs.docs, new_name),
        FileKind::Script => format!("{}/{}", rules.dirs.scripts, new_name),
        FileKind::Config => format!("{}/{}", rules.dirs.config, new_name),
        FileKind::Data => format!("{}/{}", rules.dirs.data, new_name),
        FileKind::Asset => format!("{}/{}", rules.dirs.assets, new_name),
        FileKind::Scratch | FileKind::Other => format!("{}/{}", rules.scratch_dir, new_name),
    };
    Some(dest)
}

/// Check a new file path against the convention. Returns `None` when the path
/// is allowed (existing files, `.tea/**`, scratch, ignored paths and compliant
/// new paths all pass).
pub fn check_new_path(rules: &LayoutRules, root: &Path, rel_path: &str) -> Option<Violation> {
    let rel = normalize_rel(rel_path);
    if rel.is_empty() {
        return None;
    }
    // Traversal-looking or platform-aliased paths are rejected outright
    // instead of being treated as "no opinion": `.tea/../x` or `C:/x` must
    // never slip past the convention as an allowed path.
    if rel
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == ".." || seg.contains(':') || seg.contains('\0') || seg.ends_with(' ') || seg.ends_with('.'))
    {
        return Some(Violation {
            rule: "path".to_string(),
            path: rel.clone(),
            message: format!("path `{rel_path}` is not a normalized workspace-relative path (contains `.`/`..`, a drive prefix or an empty segment)"),
            suggestion: None,
        });
    }
    let first = rel.split('/').next().unwrap_or("");
    if first == ".tea" || rules.ignore_match(&rel) || rules.in_scratch(&rel) {
        return None;
    }
    if root.join(&rel).exists() {
        // Existing files are never flagged or renamed: the convention governs
        // only new paths.
        return None;
    }
    check_inner(rules, &rel, true)
}

/// Audit variant: check a path as if it were new, ignoring existence and
/// grandfathering (used by `te layout check` to report legacy issues).
pub(crate) fn audit_path(rules: &LayoutRules, rel_path: &str) -> Option<Violation> {
    let rel = normalize_rel(rel_path);
    if rel.is_empty() || rel == ".tea" || rel.starts_with(".tea/") || rules.ignore_match(&rel) || rules.in_scratch(&rel) {
        return None;
    }
    check_inner(rules, &rel, false)
}

fn check_inner(rules: &LayoutRules, rel: &str, grandfather_existing_dirs: bool) -> Option<Violation> {
    let segs: Vec<&str> = rel.split('/').collect();
    if segs.iter().any(|s| s.is_empty() || *s == "." || *s == ".." || s.contains(':') || s.contains('\0')) {
        return Some(Violation {
            rule: "path".to_string(),
            path: rel.to_string(),
            message: format!("path `{rel}` is not a normalized workspace-relative path"),
            suggestion: None,
        });
    }
    if segs[0].starts_with('.') {
        // Dot directories (.github, .vscode, .cargo, ...) are tooling config and always allowed.
        return None;
    }
    let fname = *segs.last()?;
    let dirs = &segs[..segs.len() - 1];
    let strict = !rules.lenient();
    let kind = classify(rules, fname);
    let (stem, ext) = split_ext(fname);
    let ext_lower = ext.to_ascii_lowercase();
    let profile = if ext_lower.is_empty() { None } else { rules.profile_for_ext(&ext_lower) };

    // --- 0. Lenient generic (no manifest, no layout.toml): only naming
    //        hygiene and scratch/junk rules apply; the location is free. ---
    if rules.lenient() {
        if let Some(reason) = junk_reason(stem, false) {
            let suggestion =
                if is_tempish_stem(stem) || kind == FileKind::Scratch { Some(format!("{}/{}", rules.scratch_dir, scratch_safe_name(fname))) } else { None };
            return Some(Violation {
                rule: "junk".into(),
                path: rel.to_string(),
                message: format!(
                    "`{fname}` looks like a placeholder name ({reason}); use a descriptive lower-case ASCII name (words separated by `-` or `_`)."
                ),
                suggestion,
            });
        }
        if kind == FileKind::Scratch {
            return Some(Violation {
                rule: "scratch".into(),
                path: rel.to_string(),
                message: format!("temporary file `{fname}` belongs in the scratch directory `{}/`", rules.scratch_dir),
                suggestion: Some(format!("{}/{}", rules.scratch_dir, scratch_safe_name(fname))),
            });
        }
        if !valid_name_chars(fname) {
            let fixed = normalized_file_name(rules, kind, fname).unwrap_or_else(|| scratch_safe_name(fname));
            let prefix = if dirs.is_empty() { String::new() } else { format!("{}/", dirs.join("/")) };
            return Some(Violation {
                rule: "naming".into(),
                path: rel.to_string(),
                message: format!("`{fname}` contains characters outside ASCII letters, digits, `.`, `_` and `-` (no spaces or non-ASCII)."),
                suggestion: Some(format!("{prefix}{fixed}")),
            });
        }
        return None;
    }

    // --- 1. Root-level files: allow-list only. ---
    if dirs.is_empty() {
        if rules.root_file_allowed(fname) {
            return None;
        }
        // Go packages are directory-shaped: `*.go` files at the root (module
        // root package) are idiomatic — only the file name is checked.
        if profile == Some(ProfileKind::Go) && kind == FileKind::Code {
            let ok = is_case(stem, Case::Snake) || profile_info(ProfileKind::Go).entry_names.contains(&stem);
            if ok {
                return None;
            }
            return Some(Violation {
                rule: "naming".into(),
                path: rel.to_string(),
                message: format!("`{fname}` should be snake_case for Go files (e.g. `parser.go`)"),
                suggestion: normalized_file_name(rules, FileKind::Code, fname),
            });
        }
        if profile == Some(ProfileKind::Go) && kind == FileKind::Test {
            let ok = stem.ends_with("_test") && is_case(&stem[..stem.len() - 5], Case::Snake);
            if ok {
                return None;
            }
            return Some(Violation {
                rule: "naming".into(),
                path: rel.to_string(),
                message: "Go tests must be named `<module>_test.go` (e.g. `parser_test.go`)".to_string(),
                suggestion: normalized_file_name(rules, FileKind::Test, fname),
            });
        }
        // Junk / temp names at the root get a scratch suggestion, everything
        // else is relocated by kind.
        let suggestion = suggest_destination(rules, dirs, fname, kind);
        let what = if kind == FileKind::Scratch {
            "temporary files belong in the scratch directory".to_string()
        } else {
            format!("{} files do not belong at the workspace root", kind.label())
        };
        return Some(Violation {
            rule: "root-file".into(),
            path: rel.to_string(),
            message: format!(
                "new file `{fname}` at the workspace root is not allowed ({what}; allowed root files are README/LICENSE/manifests and project config)."
            ),
            suggestion,
        });
    }

    // --- 2. Top-level directory. ---
    let top = dirs[0];
    if !rules.root_dir_allowed(top) {
        let suggestion = suggest_destination(rules, dirs, fname, kind);
        return Some(Violation {
            rule: "root-dir".into(),
            path: rel.to_string(),
            message: format!(
                "new top-level directory `{top}/` is not part of the layout convention (allowed: {}). Put {} files under the matching directory.",
                rules.declared_root_dirs.iter().cloned().collect::<Vec<_>>().join(", "),
                kind.label()
            ),
            suggestion,
        });
    }
    if !grandfather_existing_dirs && !rules.declared_root_dirs.contains(top) {
        // Legacy directory: report it in audits (writes into it are grandfathered).
        return Some(Violation {
            rule: "root-dir".into(),
            path: rel.to_string(),
            message: format!("directory `{top}/` is not a canonical project directory (legacy directory; consider moving files under the standard layout)."),
            suggestion: None,
        });
    }

    // Fixtures are data; their contents are not naming-checked.
    let fixtures_prefix = rules.dirs.fixtures.trim_end_matches('/');
    if rel == fixtures_prefix || rel.starts_with(&format!("{fixtures_prefix}/")) {
        return None;
    }
    // Build output / dependency directories that may be legitimately created by tools.
    if matches!(top, "target" | "node_modules" | "dist" | "build" | ".venv" | "venv") {
        return None;
    }

    // --- 3. Strict profiles ---

    // Directory segment naming (new segments only; existing dirs are grandfathered).
    let mut dir_cases: &[Case] = &[Case::Snake, Case::Kebab];
    if let Some(p) = profile {
        dir_cases = profile_info(p).dir_case;
    } else if !rules.profiles.is_empty() {
        dir_cases = profile_info(rules.profiles[0]).dir_case;
    }
    let mut cur = rules.root.clone();
    for (idx, seg) in dirs.iter().enumerate() {
        let exists = cur.join(seg).is_dir();
        cur = cur.join(seg);
        if exists {
            continue;
        }
        if !valid_name_chars(seg) || junk_reason(seg, false).is_some() || !dir_cases.iter().any(|c| is_case(seg, *c)) {
            let fixed = normalize_dir_segment(seg, dir_cases[0]).unwrap_or_else(|| "dir".to_string());
            let mut parts: Vec<String> = Vec::new();
            for (j, s) in dirs.iter().enumerate() {
                if j < idx {
                    parts.push((*s).to_string());
                } else if j == idx {
                    parts.push(fixed.clone());
                } else {
                    parts.push((*s).to_string());
                }
            }
            return Some(Violation {
                rule: "naming".into(),
                path: rel.to_string(),
                message: format!("new directory `{seg}/` should be {} ({})", dir_case_label(dir_cases), case_examples(dir_cases)),
                suggestion: Some(format!("{}/{}", parts.join("/"), normalized_or_same(rules, kind, fname))),
            });
        }
    }

    // --- 5. Junk / temp checks before style checks ---
    if let Some(reason) = junk_reason(stem, strict) {
        let suggestion = if is_tempish_stem(stem) || kind == FileKind::Scratch || (ext_lower.is_empty() && is_temp_ext(&ext_lower)) {
            Some(format!("{}/{}", rules.scratch_dir, scratch_safe_name(fname)))
        } else {
            None
        };
        return Some(Violation {
            rule: "junk".into(),
            path: rel.to_string(),
            message: format!(
                "`{fname}` looks like a placeholder name ({reason}); name files after the module they contain (e.g. `parser.{}`).",
                if ext_lower.is_empty() { "txt" } else { &ext_lower }
            ),
            suggestion,
        });
    }
    if kind == FileKind::Scratch {
        return Some(Violation {
            rule: "scratch".into(),
            path: rel.to_string(),
            message: format!("temporary file `{fname}` belongs in the scratch directory `{}/`", rules.scratch_dir),
            suggestion: Some(format!("{}/{}", rules.scratch_dir, scratch_safe_name(fname))),
        });
    }
    if !valid_name_chars(fname) {
        return Some(Violation {
            rule: "naming".into(),
            path: rel.to_string(),
            message: format!("`{fname}` contains characters outside ASCII letters, digits, `.`, `_` and `-` (no spaces or non-ASCII)."),
            suggestion: normalized_file_name(rules, kind, fname).map(|n| format!("{}/{}", dirs.join("/"), n)),
        });
    }

    // --- 6. Per-kind naming in an allowed directory ---
    let in_tests_dir = top == rules.dirs.tests.split('/').next().unwrap_or(&rules.dirs.tests);
    let test_style = profile.map(|p| profile_info(p).test_style).unwrap_or(TestStyle::Any);

    if in_tests_dir || kind == FileKind::Test {
        let ok = if in_tests_dir && test_style == TestStyle::Rust {
            is_case(stem, Case::Snake)
        } else {
            match test_style {
                TestStyle::Python => stem.starts_with("test_") && is_case(&stem[5..], Case::Snake),
                TestStyle::Js => {
                    (stem.ends_with(".test") || stem.ends_with(".spec")) && is_case(stem.trim_end_matches(".test").trim_end_matches(".spec"), Case::Kebab)
                        || (stem.ends_with(".test") || stem.ends_with(".spec"))
                            && is_case(stem.trim_end_matches(".test").trim_end_matches(".spec"), Case::Camel)
                }
                TestStyle::Go | TestStyle::C => stem.ends_with("_test") && is_case(&stem[..stem.len() - 5], Case::Snake),
                TestStyle::Rust => {
                    stem.ends_with("_test") && is_case(&stem[..stem.len() - 5], Case::Snake) || stem.starts_with("test_") && is_case(&stem[5..], Case::Snake)
                }
                TestStyle::Any => is_lower_words(stem),
            }
        };
        if !ok {
            let suggestion = normalized_file_name(rules, FileKind::Test, fname).map(|n| format!("{}/{}", dirs.join("/"), n));
            return Some(Violation {
                rule: "naming".into(),
                path: rel.to_string(),
                message: format!(
                    "test file `{fname}` does not follow the {}-test naming convention ({})",
                    profile.map(|p| p.label()).unwrap_or("generic"),
                    test_pattern_hint(test_style)
                ),
                suggestion,
            });
        }
        return None;
    }

    if is_code_ext(rules, &ext_lower) {
        let cases = allowed_code_cases(profile, &ext_lower);
        let is_entry = profile.map(|p| profile_info(p).entry_names.contains(&stem)).unwrap_or(false);
        let stem_ok = is_entry || cases.iter().any(|c| is_case(stem, *c));
        if !stem_ok {
            let suggestion = normalized_file_name(rules, FileKind::Code, fname).map(|n| format!("{}/{}", dirs.join("/"), n));
            return Some(Violation {
                rule: "naming".into(),
                path: rel.to_string(),
                message: format!(
                    "`{fname}` should be {} for {} modules (module name = file name, e.g. `parser.{}`)",
                    case_label(cases),
                    profile.map(|p| p.label()).unwrap_or("source"),
                    if ext_lower.is_empty() { "rs" } else { &ext_lower }
                ),
                suggestion,
            });
        }
        // `.test.`/`.spec.` components inside an otherwise-non-test name are fine; other dots are not.
        if stem.contains('.') {
            let suggestion = normalized_file_name(rules, FileKind::Code, fname).map(|n| format!("{}/{}", dirs.join("/"), n));
            return Some(Violation {
                rule: "naming".into(),
                path: rel.to_string(),
                message: format!("`{fname}` has extra dots in its name; use `{}`", case_label(cases)),
                suggestion,
            });
        }
        return None;
    }

    // Non-code inside canonical dirs: lower words (`-` or `_`).
    if !is_lower_words(stem) {
        let suggestion = normalized_file_name(rules, kind, fname).map(|n| format!("{}/{}", dirs.join("/"), n));
        return Some(Violation {
            rule: "naming".into(),
            path: rel.to_string(),
            message: format!("`{fname}` should be lower-case ASCII words separated by `-` or `_`"),
            suggestion,
        });
    }
    None
}

fn normalized_or_same(rules: &LayoutRules, kind: FileKind, fname: &str) -> String {
    normalized_file_name(rules, kind, fname).unwrap_or_else(|| scratch_safe_name(fname))
}

fn case_label(cases: &[Case]) -> &'static str {
    if cases.contains(&Case::Pascal) {
        "PascalCase"
    } else if cases.len() > 1 && cases.contains(&Case::Kebab) && cases.contains(&Case::Camel) {
        "kebab-case or camelCase"
    } else if cases.contains(&Case::Kebab) {
        "kebab-case"
    } else if cases.contains(&Case::Camel) {
        "camelCase"
    } else {
        "snake_case"
    }
}

fn case_examples(cases: &[Case]) -> &'static str {
    if cases.contains(&Case::Kebab) && cases.contains(&Case::Camel) {
        "e.g. `json-parser` or `jsonParser`"
    } else if cases.contains(&Case::Kebab) {
        "e.g. `json-parser`"
    } else {
        "e.g. `json_parser`"
    }
}

fn dir_case_label(cases: &[Case]) -> &'static str {
    case_label(cases)
}

fn test_pattern_hint(style: TestStyle) -> &'static str {
    match style {
        TestStyle::Rust => "`tests/<name>_test.rs`",
        TestStyle::Python => "`tests/test_<name>.py`",
        TestStyle::Js => "`tests/<name>.test.ts` (or `.spec.ts`)",
        TestStyle::Go => "`<name>_test.go`",
        TestStyle::C => "`tests/<name>_test.cpp`",
        TestStyle::Any => "`tests/<name>_test.<ext>`",
    }
}

// ---------------------------------------------------------------- patch help

/// One operation parsed from a V4A patch, with enough structure for the layout
/// gate and the agent-files ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchOpInfo {
    /// `add` | `update` | `delete` | `move`
    pub kind: &'static str,
    /// Source path (for `move`: the path before the move).
    pub path: String,
    /// Move destination (`Some` only for `move`).
    pub to: Option<String>,
    /// True when the operation creates a new file (Add, or the destination of a Move).
    pub is_new: bool,
}

/// Scan a V4A patch for file operations (tolerant: malformed patches yield
/// whatever operations were recognised; the tool validates the patch again).
pub fn patch_ops(patch: &str) -> Vec<PatchOpInfo> {
    let mut out: Vec<PatchOpInfo> = Vec::new();
    for raw in patch.split('\n') {
        let line = raw.trim_end_matches('\r');
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("*** Add File:") {
            let p = rest.trim();
            if !p.is_empty() {
                out.push(PatchOpInfo { kind: "add", path: normalize_rel(p), to: None, is_new: true });
            }
        } else if let Some(rest) = t.strip_prefix("*** Update File:") {
            let p = rest.trim();
            if !p.is_empty() {
                out.push(PatchOpInfo { kind: "update", path: normalize_rel(p), to: None, is_new: false });
            }
        } else if let Some(rest) = t.strip_prefix("*** Move to:") {
            let p = rest.trim();
            if !p.is_empty() {
                if let Some(last) = out.last_mut() {
                    if last.kind == "update" {
                        last.kind = "move";
                        last.to = Some(normalize_rel(p));
                        last.is_new = true;
                    }
                }
            }
        } else if let Some(rest) = t.strip_prefix("*** Delete File:") {
            let p = rest.trim();
            if !p.is_empty() {
                out.push(PatchOpInfo { kind: "delete", path: normalize_rel(p), to: None, is_new: false });
            }
        }
    }
    out
}

/// Rewrite `*** Add File:` and `*** Move to:` path lines via `map`. Returns the
/// new patch and the applied `(from, to)` pairs.
pub fn rewrite_patch(patch: &str, map: &dyn Fn(&str) -> Option<String>) -> (String, Vec<(String, String)>) {
    let mut out = String::with_capacity(patch.len() + 64);
    let mut applied: Vec<(String, String)> = Vec::new();
    let mut first = true;
    for raw in patch.split('\n') {
        let (line, cr) = match raw.strip_suffix('\r') {
            Some(l) => (l, "\r"),
            None => (raw, ""),
        };
        if !first {
            out.push('\n');
        }
        first = false;
        let trimmed = line.trim_start();
        let indent_len = line.len() - trimmed.len();
        let (prefix, rest) = if let Some(r) = trimmed.strip_prefix("*** Add File:") {
            (Some("*** Add File:"), r)
        } else if let Some(r) = trimmed.strip_prefix("*** Move to:") {
            (Some("*** Move to:"), r)
        } else {
            (None, "")
        };
        if let (Some(pref), rest) = (prefix, rest) {
            let orig = rest.trim();
            if let Some(newp) = map(&normalize_rel(orig)) {
                if normalize_rel(&newp) != normalize_rel(orig) {
                    applied.push((normalize_rel(orig), normalize_rel(&newp)));
                    out.push_str(&line[..indent_len]);
                    out.push_str(pref);
                    out.push(' ');
                    out.push_str(&newp);
                    out.push_str(cr);
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push_str(cr);
    }
    (out, applied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{LayoutFile, LayoutMode, LayoutRules};
    use std::path::PathBuf;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_layout_check_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rust_rules(d: &Path) -> LayoutRules {
        std::fs::write(d.join("Cargo.toml"), "").unwrap();
        LayoutRules::build(d, None, Some(LayoutMode::Enforce), None, false)
    }

    fn py_rules(d: &Path) -> LayoutRules {
        std::fs::write(d.join("pyproject.toml"), "").unwrap();
        LayoutRules::build(d, None, Some(LayoutMode::Enforce), None, false)
    }

    fn js_rules(d: &Path) -> LayoutRules {
        std::fs::write(d.join("package.json"), "{}").unwrap();
        LayoutRules::build(d, None, Some(LayoutMode::Enforce), None, false)
    }

    #[test]
    fn root_source_file_is_relocated_to_src() {
        let d = tmp("root_src");
        let r = rust_rules(&d);
        let v = check_new_path(&r, &d, "parser.rs").expect("violation");
        assert_eq!(v.rule, "root-file");
        assert_eq!(v.suggestion.as_deref(), Some("src/parser.rs"), "{}", v.message);
        assert!(check_new_path(&r, &d, "src/parser.rs").is_none());
        assert!(check_new_path(&r, &d, "Cargo.toml").is_none());
        assert!(check_new_path(&r, &d, "README.md").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn main_entry_and_module_names() {
        let d = tmp("main_entry");
        let r = py_rules(&d);
        let v = check_new_path(&r, &d, "main.py").expect("violation");
        assert_eq!(v.suggestion.as_deref(), Some("src/main.py"));
        let v = check_new_path(&r, &d, "utils.py").expect("violation");
        assert_eq!(v.suggestion.as_deref(), Some("src/utils.py"));
        // Root `src` dir exists after creation → still fine.
        std::fs::create_dir_all(d.join("src")).unwrap();
        assert!(check_new_path(&r, &d, "src/parser.py").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn misnamed_module_gets_normalized() {
        let d = tmp("misnamed");
        let r = py_rules(&d);
        let v = check_new_path(&r, &d, "src/JsonParser.py").expect("violation");
        assert_eq!(v.rule, "naming");
        assert_eq!(v.suggestion.as_deref(), Some("src/json_parser.py"), "{}", v.message);
        assert!(check_new_path(&r, &d, "src/json_parser.py").is_none());
        let v = check_new_path(&r, &d, "src/my parser.py").expect("violation");
        assert_eq!(v.suggestion.as_deref(), Some("src/my_parser.py"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn placeholder_names_are_rejected() {
        let d = tmp("junk");
        let r = py_rules(&d);
        let v = check_new_path(&r, &d, "src/untitled.py").expect("violation");
        assert_eq!(v.rule, "junk");
        assert_eq!(v.suggestion.as_deref(), Some(".tea/scratch/untitled.py"));
        let v = check_new_path(&r, &d, "src/parser_final.py").expect("violation");
        assert_eq!(v.rule, "junk");
        assert_eq!(v.suggestion, None, "needs a human-chosen module name");
        let v = check_new_path(&r, &d, "src/Test1(1).py").expect("violation");
        assert_eq!(v.rule, "junk");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn misplaced_test_files_get_language_patterns() {
        let d = tmp("tests_py");
        let r = py_rules(&d);
        let v = check_new_path(&r, &d, "parser_test.py").expect("violation");
        assert_eq!(v.rule, "root-file");
        assert_eq!(v.suggestion.as_deref(), Some("tests/test_parser.py"), "{}", v.message);
        assert!(check_new_path(&r, &d, "tests/test_parser.py").is_none());
        let v = check_new_path(&r, &d, "tests/parser_test.py").expect("violation");
        assert_eq!(v.suggestion.as_deref(), Some("tests/test_parser.py"));
        let _ = std::fs::remove_dir_all(&d);

        let d = tmp("tests_rust");
        let r = rust_rules(&d);
        let v = check_new_path(&r, &d, "parser_test.rs").expect("violation");
        assert_eq!(v.suggestion.as_deref(), Some("tests/parser_test.rs"), "{}", v.message);
        assert!(check_new_path(&r, &d, "tests/parser_test.rs").is_none());
        assert!(check_new_path(&r, &d, "tests/parser.rs").is_none(), "any snake_case .rs is a valid integration test in tests/");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rust_test_and_js_test_conventions() {
        let d = tmp("tests_rust2");
        let r = rust_rules(&d);
        let v = check_new_path(&r, &d, "ParserTest.rs").expect("violation");
        assert_eq!(v.suggestion.as_deref(), Some("src/parser_test.rs"), "PascalCase Rust file is relocated + normalized: {}", v.message);
        let _ = std::fs::remove_dir_all(&d);

        let d = tmp("tests_js");
        let r = js_rules(&d);
        let v = check_new_path(&r, &d, "parser_test.ts").expect("violation");
        assert_eq!(v.rule, "root-file");
        assert_eq!(v.suggestion.as_deref(), Some("tests/parser.test.ts"), "{}", v.message);
        assert!(check_new_path(&r, &d, "tests/parser.test.ts").is_none());
        let v = check_new_path(&r, &d, "tests/parser-spec.ts").expect("violation");
        assert!(v.suggestion.is_some());
        let v = check_new_path(&r, &d, "src/JsonParser.ts").expect("violation");
        assert_eq!(v.suggestion.as_deref(), Some("src/json-parser.ts"), "{}", v.message);
        assert!(check_new_path(&r, &d, "src/json-parser.ts").is_none());
        assert!(check_new_path(&r, &d, "src/jsonParser.ts").is_none());
        assert!(check_new_path(&r, &d, "src/App.tsx").is_none());
        assert!(check_new_path(&r, &d, "src/button.tsx").is_some(), "non-component tsx should be PascalCase");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unknown_top_level_dir_is_rejected_and_relocated() {
        let d = tmp("newdir");
        let r = rust_rules(&d);
        let v = check_new_path(&r, &d, "helpers/parser.rs").expect("violation");
        assert_eq!(v.rule, "root-dir");
        assert_eq!(v.suggestion.as_deref(), Some("src/helpers/parser.rs"), "{}", v.message);
        // Existing legacy dirs are grandfathered.
        std::fs::create_dir_all(d.join("legacy")).unwrap();
        let r = LayoutRules::build(&d, None, None, None, false);
        assert!(check_new_path(&r, &d, "legacy/parser.rs").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn docs_scripts_config_data_assets_route_by_kind() {
        let d = tmp("kinds");
        let r = rust_rules(&d);
        assert_eq!(check_new_path(&r, &d, "notes.md").unwrap().suggestion.as_deref(), Some("docs/notes.md"));
        assert_eq!(check_new_path(&r, &d, "setup.sh").unwrap().suggestion.as_deref(), Some("scripts/setup.sh"));
        assert_eq!(check_new_path(&r, &d, "settings.toml").unwrap().suggestion.as_deref(), Some("config/settings.toml"));
        assert_eq!(check_new_path(&r, &d, "samples.csv").unwrap().suggestion.as_deref(), Some("data/samples.csv"));
        assert_eq!(check_new_path(&r, &d, "logo.png").unwrap().suggestion.as_deref(), Some("assets/logo.png"));
        assert_eq!(check_new_path(&r, &d, "scratch.tmp").unwrap().suggestion.as_deref(), Some(".tea/scratch/scratch.tmp"));
        assert!(check_new_path(&r, &d, "docs/api-reference.md").is_none());
        assert!(check_new_path(&r, &d, "docs/ApiReference.md").is_some());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn scratch_and_tea_and_ignored_paths_are_allowed() {
        let d = tmp("scratch");
        let r = rust_rules(&d);
        assert!(check_new_path(&r, &d, ".tea/scratch/anything goes.txt").is_none());
        assert!(check_new_path(&r, &d, ".tea/artifacts/out.txt").is_none());
        assert!(check_new_path(&r, &d, ".github/workflows/ci.yml").is_none());
        let file = LayoutFile { ignore: crate::rules::LayoutIgnoreFile { paths: vec!["vendor/**".into()] }, ..Default::default() };
        let r = LayoutRules::build(&d, Some(file), None, None, false);
        assert!(check_new_path(&r, &d, "vendor/Random Name.c").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn existing_files_are_never_flagged() {
        let d = tmp("existing");
        let r = rust_rules(&d);
        std::fs::write(d.join("Legacy File.py"), "").unwrap();
        assert!(check_new_path(&r, &d, "Legacy File.py").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn generic_lenient_only_checks_hygiene() {
        let d = tmp("lenient");
        let r = LayoutRules::build(&d, None, None, None, false);
        assert!(r.lenient());
        assert!(check_new_path(&r, &d, "notes.txt").is_none(), "location is not enforced in a generic workspace");
        let v = check_new_path(&r, &d, "untitled.txt").expect("junk");
        assert_eq!(v.suggestion.as_deref(), Some(".tea/scratch/untitled.txt"));
        assert!(check_new_path(&r, &d, "my file.txt").is_some());
        // A layout.toml opts the workspace into strict generic rules.
        let r2 = LayoutRules::build(&d, Some(LayoutFile::default()), None, None, false);
        assert!(!r2.lenient());
        let v = check_new_path(&r2, &d, "notes.txt").expect("root-file in configured generic");
        assert_eq!(v.suggestion.as_deref(), Some("docs/notes.txt"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn patch_ops_and_rewrite() {
        let patch = "*** Begin Patch\n*** Add File: helper.rs\n+a\n*** Update File: src/a.rs\n@@\n-a\n+b\n*** Move to: src/b.rs\n*** End Patch";
        let ops = patch_ops(patch);
        assert_eq!(ops.len(), 2, "{ops:?}");
        assert_eq!(ops[0].kind, "add");
        assert!(ops[0].is_new);
        assert_eq!(ops[1].kind, "move");
        assert_eq!(ops[1].path, "src/a.rs");
        assert_eq!(ops[1].to.as_deref(), Some("src/b.rs"));
        assert!(ops[1].is_new);
        let (new_patch, applied) = rewrite_patch(patch, &|p: &str| {
            if p == "helper.rs" {
                Some("src/helper.rs".into())
            } else if p == "src/b.rs" {
                Some("src/c.rs".into())
            } else {
                None
            }
        });
        assert!(new_patch.contains("*** Add File: src/helper.rs"));
        assert!(new_patch.contains("*** Move to: src/c.rs"));
        assert_eq!(applied.len(), 2);
        let _ = (applied, ops);
    }
}
