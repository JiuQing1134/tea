//! Workspace symbol index (tree-sitter first, regex fallback, no LSP required).
//!
//! A fast, always-available complement to LSP `workspace/symbol`: it extracts
//! declarations from common languages while walking the workspace with the
//! same ignore rules as [`crate::index::FileIndex`], then answers fuzzy "go to
//! symbol" queries in memory (like Orca's workspace-symbol quick open).
//!
//! For Rust, Python, JavaScript/JSX, TypeScript/TSX, C, C++ and Go the
//! extractor parses the file with tree-sitter ([`crate::symbols_ts`]): results
//! are exact declarations, comments/strings are never misread, and each
//! symbol carries its enclosing `container`. Languages without a bundled
//! grammar (Java, C#, Ruby, PHP, ...) use the line-oriented regex fallback in
//! this module, which is heuristic and favours speed and breadth over perfect
//! coverage of exotic syntax.

use crate::index::{walk_files_capped, MAX_INDEXED_FILES};
use notify::Watcher;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

/// Files larger than this are not scanned for symbols.
pub const MAX_SYMBOL_FILE_BYTES: u64 = 1024 * 1024;
/// Upper bound on symbols extracted per file.
pub const MAX_SYMBOLS_PER_FILE: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SymbolInfo {
    pub name: String,
    /// function | method | class | struct | enum | trait | interface | type |
    /// const | static | macro | module | namespace | union
    pub kind: String,
    /// Workspace-relative path with forward slashes.
    pub path: String,
    /// 1-based line number.
    pub line: usize,
    /// 1-based character column of the symbol name.
    pub col: usize,
    /// Enclosing scope for nested symbols (impl/class/trait/interface/namespace/
    /// module/function name), or `None` for top-level declarations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    Rust,
    Python,
    JsTs,
    Go,
    Cpp,
    JavaCSharp,
    Ruby,
    Php,
}

pub fn language_for_path(path: &Path) -> Option<Language> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => Language::Rust,
        "py" | "pyi" => Language::Python,
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts" => Language::JsTs,
        "go" => Language::Go,
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Language::Cpp,
        "java" | "cs" | "kt" | "kts" | "swift" => Language::JavaCSharp,
        "rb" => Language::Ruby,
        "php" => Language::Php,
        _ => return None,
    })
}

struct Rule {
    re: regex::Regex,
    /// Static kind, or `""` to use the kind function.
    kind: &'static str,
    /// When true and the line is indented, Python `def` is reported as method.
    py_def: bool,
}

type RuleSet = Vec<Rule>;

fn rules_for(lang: Language) -> &'static RuleSet {
    macro_rules! rx {
        ($s:expr) => {
            regex::Regex::new($s).expect("valid symbol regex")
        };
    }
    match lang {
        Language::Rust => {
            static R: OnceLock<RuleSet> = OnceLock::new();
            R.get_or_init(|| {
                vec![
                    Rule { re: rx!(r"^[ \t]*macro_rules!\s*([A-Za-z_][A-Za-z0-9_]*)"), kind: "macro", py_def: false },
                    Rule {
                        re: rx!(r#"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern(?:\s+"[^"]*")?\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)"#),
                        kind: "function",
                        py_def: false,
                    },
                    Rule { re: rx!(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?struct\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "struct", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?union\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "union", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?enum\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "enum", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?trait\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "trait", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?type\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "type", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "module", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?static\s+(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)"), kind: "static", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?const\s+([A-Za-z_][A-Za-z0-9_]*)\s*:"), kind: "const", py_def: false },
                ]
            })
        }
        Language::Python => {
            static R: OnceLock<RuleSet> = OnceLock::new();
            R.get_or_init(|| {
                vec![
                    Rule { re: rx!(r"^([ \t]*)(?:async\s+)?def\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "function", py_def: true },
                    Rule { re: rx!(r"^[ \t]*class\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "class", py_def: false },
                ]
            })
        }
        Language::JsTs => {
            static R: OnceLock<RuleSet> = OnceLock::new();
            R.get_or_init(|| {
                vec![
                    Rule {
                        re: rx!(r"^[ \t]*(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][A-Za-z0-9_$]*)"),
                        kind: "function",
                        py_def: false,
                    },
                    Rule { re: rx!(r"^[ \t]*(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?class\s+([A-Za-z_$][A-Za-z0-9_$]*)"), kind: "class", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:export\s+)?(?:declare\s+)?interface\s+([A-Za-z_$][A-Za-z0-9_$]*)"), kind: "interface", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:export\s+)?(?:declare\s+)?type\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*[=<]"), kind: "type", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:export\s+)?(?:declare\s+)?(?:const\s+)?enum\s+([A-Za-z_$][A-Za-z0-9_$]*)"), kind: "enum", py_def: false },
                    Rule {
                        re: rx!(r"^[ \t]*(?:export\s+)?const\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::[^=]+)?=\s*(?:async\s*)?(?:function\b|\([^)]*\)\s*(?::[^=]+)?=>|[A-Za-z_$][A-Za-z0-9_$]*\s*=>)"),
                        kind: "function",
                        py_def: false,
                    },
                    Rule {
                        re: rx!(r"^[ \t]*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::[^=]+)?="),
                        kind: "const",
                        py_def: false,
                    },
                ]
            })
        }
        Language::Go => {
            static R: OnceLock<RuleSet> = OnceLock::new();
            R.get_or_init(|| {
                vec![
                    Rule { re: rx!(r"^func\s*\([^)]*\)\s*([A-Za-z_][A-Za-z0-9_]*)"), kind: "method", py_def: false },
                    Rule { re: rx!(r"^func\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "function", py_def: false },
                    Rule { re: rx!(r"^type\s+([A-Za-z_][A-Za-z0-9_]*)\s+struct\b"), kind: "struct", py_def: false },
                    Rule { re: rx!(r"^type\s+([A-Za-z_][A-Za-z0-9_]*)\s+interface\b"), kind: "interface", py_def: false },
                    Rule { re: rx!(r"^type\s+([A-Za-z_][A-Za-z0-9_]*)\s+"), kind: "type", py_def: false },
                ]
            })
        }
        Language::Cpp => {
            static R: OnceLock<RuleSet> = OnceLock::new();
            R.get_or_init(|| {
                vec![
                    Rule { re: rx!(r"^[ \t]*#define\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "macro", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:typedef\s+)?struct\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "struct", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:typedef\s+)?(?:class|union)\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "class", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:typedef\s+)?enum(?:\s+class)?\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "enum", py_def: false },
                    Rule { re: rx!(r"^[ \t]*namespace\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "namespace", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:using)\s+([A-Za-z_][A-Za-z0-9_]*)\s*="), kind: "type", py_def: false },
                ]
            })
        }
        Language::JavaCSharp => {
            static R: OnceLock<RuleSet> = OnceLock::new();
            R.get_or_init(|| {
                vec![
                    Rule { re: rx!(r"^[ \t]*(?:public\s+|private\s+|protected\s+|internal\s+|abstract\s+|final\s+|sealed\s+|static\s+|partial\s+)*(?:class|record)\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "class", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:public\s+|private\s+|protected\s+|internal\s+|abstract\s+|sealed\s+|partial\s+)*interface\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "interface", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:public\s+|private\s+|protected\s+|internal\s+|static\s+)*enum\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "enum", py_def: false },
                    Rule { re: rx!(r"^[ \t]*(?:public\s+|private\s+|protected\s+|internal\s+|static\s+|partial\s+)*struct\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "struct", py_def: false },
                    Rule { re: rx!(r"^[ \t]*namespace\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "namespace", py_def: false },
                ]
            })
        }
        Language::Ruby => {
            static R: OnceLock<RuleSet> = OnceLock::new();
            R.get_or_init(|| {
                vec![
                    Rule { re: rx!(r"^[ \t]*def\s+(?:self\.)?([A-Za-z_][A-Za-z0-9_!?=]*)"), kind: "method", py_def: false },
                    Rule { re: rx!(r"^[ \t]*class\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "class", py_def: false },
                    Rule { re: rx!(r"^[ \t]*module\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "module", py_def: false },
                ]
            })
        }
        Language::Php => {
            static R: OnceLock<RuleSet> = OnceLock::new();
            R.get_or_init(|| {
                vec![
                    Rule {
                        re: rx!(r"^[ \t]*(?:(?:public|private|protected|static|final|abstract)\s+)*function\s+&?\s*([A-Za-z_][A-Za-z0-9_]*)"),
                        kind: "function",
                        py_def: false,
                    },
                    Rule { re: rx!(r"^[ \t]*(?:(?:abstract|final)\s+)*class\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "class", py_def: false },
                    Rule { re: rx!(r"^[ \t]*interface\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "interface", py_def: false },
                    Rule { re: rx!(r"^[ \t]*trait\s+([A-Za-z_][A-Za-z0-9_]*)"), kind: "trait", py_def: false },
                ]
            })
        }
    }
}

fn regex_fn_def() -> &'static regex::Regex {
    static R: OnceLock<regex::Regex> = OnceLock::new();
    R.get_or_init(|| {
        regex::Regex::new(
            r"^[ \t]*(?:[A-Za-z_~][A-Za-z0-9_:<>,*&\s]*?)[\s*&]*([A-Za-z_][A-Za-z0-9_]*)\s*\([^;{}]*\)\s*(?:const\s*)?(?:override\s*)?(?:noexcept\s*)?(?:->\s*[A-Za-z0-9_:<>,*&\s]+)?\{",
        )
        .expect("valid fn regex")
    })
}

fn regex_java_method() -> &'static regex::Regex {
    static R: OnceLock<regex::Regex> = OnceLock::new();
    R.get_or_init(|| {
        regex::Regex::new(
            r"^[ \t]*(?:(?:public|private|protected|internal|static|final|abstract|virtual|override|async|sealed|synchronized)\s+)+(?:[A-Za-z_][A-Za-z0-9_<>,.\[\]]*\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\([^;]*\)\s*(?:throws\s+[\w, ]+)?\{",
        )
        .expect("valid method regex")
    })
}

fn regex_js_method() -> &'static regex::Regex {
    static R: OnceLock<regex::Regex> = OnceLock::new();
    R.get_or_init(|| {
        regex::Regex::new(r"^[ \t]+(?:(?:public|private|protected|static|async|readonly|get|set|override)\s+)*([A-Za-z_$][A-Za-z0-9_$]*)\s*\(")
            .expect("JS/TS method regex")
    })
}

fn is_comment_line(trim: &str, lang: Language) -> bool {
    if trim.starts_with("//") || trim.starts_with("/*") || trim.starts_with('*') {
        return true;
    }
    if matches!(lang, Language::Python | Language::Ruby) && trim.starts_with('#') {
        return true;
    }
    false
}

fn is_control_keyword(name: &str) -> bool {
    matches!(
        name,
        "if" | "for" | "while" | "switch" | "catch" | "return" | "else" | "do" | "try" | "sizeof" | "foreach" | "using" | "lock" | "match" | "loop" | "fn"
    )
}

fn push_symbol(out: &mut Vec<(String, String, usize, usize)>, name: &str, kind: &str, line: usize, line_text: &str, byte_col: usize) {
    if out.len() >= MAX_SYMBOLS_PER_FILE || name.is_empty() || is_control_keyword(name) {
        return;
    }
    // 1-based character column from the byte offset within the line.
    let col = line_text[..byte_col.min(line_text.len())].chars().count() + 1;
    out.push((name.to_string(), kind.to_string(), line, col));
}

/// Regex fallback extractor, used for languages without a bundled tree-sitter
/// grammar (Java/C#/Ruby/PHP/...) or if tree-sitter parsing is unavailable.
/// Returns `(name, kind, line, col)` tuples in source order; containers are
/// not tracked (`SymbolInfo::container = None`).
pub fn extract_symbols_regex(path: &Path, content: &str) -> Vec<(String, String, usize, usize)> {
    let Some(lang) = language_for_path(path) else { return Vec::new() };
    let rules = rules_for(lang);
    let mut out: Vec<(String, String, usize, usize)> = Vec::new();
    let mut in_block_comment = false;
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let trim = raw_line.trim_start();
        if in_block_comment {
            if trim.contains("*/") {
                in_block_comment = false;
            }
            continue;
        }
        if trim.starts_with("/*") && !trim.contains("*/") {
            in_block_comment = true;
            continue;
        }
        if is_comment_line(trim, lang) {
            continue;
        }
        if lang == Language::Cpp && trim.starts_with("#define") {
            // preprocessor macro (rule below)
        }
        let mut matched = false;
        for rule in rules {
            if let Some(caps) = rule.re.captures(raw_line) {
                // Python def: groups are (indent, name) and kind depends on indent.
                if rule.py_def {
                    let indent = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                    let Some(m) = caps.get(2) else { continue };
                    let kind = if indent.is_empty() { "function" } else { "method" };
                    push_symbol(&mut out, m.as_str(), kind, line_no, raw_line, m.start());
                } else {
                    let Some(m) = caps.get(1) else { continue };
                    push_symbol(&mut out, m.as_str(), rule.kind, line_no, raw_line, m.start());
                }
                matched = true;
                break;
            }
        }
        if matched || out.len() >= MAX_SYMBOLS_PER_FILE {
            continue;
        }
        // Language-specific fallback heuristics.
        match lang {
            Language::Cpp => {
                if trim.ends_with('{')
                    && trim.contains('(')
                    && !trim.starts_with("if")
                    && !trim.starts_with("for")
                    && !trim.starts_with("while")
                    && !trim.starts_with("switch")
                    && !trim.starts_with("return")
                {
                    if let Some(caps) = regex_fn_def().captures(raw_line) {
                        if let Some(m) = caps.get(1) {
                            let name = m.as_str();
                            // Skip constructor-like / macro / keyword false positives.
                            if !name.starts_with('_') && !matches!(name, "main" if !raw_line.contains("main(")) {
                                push_symbol(&mut out, name, "function", line_no, raw_line, m.start());
                            }
                        }
                    }
                }
            }
            Language::JavaCSharp => {
                if trim.ends_with('{')
                    && trim.contains('(')
                    && !trim.starts_with("if")
                    && !trim.starts_with("for")
                    && !trim.starts_with("while")
                    && !trim.starts_with("switch")
                    && !trim.starts_with("catch")
                    && !trim.starts_with("else")
                    && !trim.starts_with("return")
                {
                    if let Some(caps) = regex_java_method().captures(raw_line) {
                        if let Some(m) = caps.get(1) {
                            push_symbol(&mut out, m.as_str(), "method", line_no, raw_line, m.start());
                        }
                    }
                }
            }
            Language::JsTs if trim.len() >= 2 && trim.ends_with('{') && trim.contains('(') && raw_line.starts_with([' ', '\t']) => {
                // Class methods: indented `name(args) {`.
                if let Some(caps) = regex_js_method().captures(raw_line) {
                    if let Some(m) = caps.get(1) {
                        if !matches!(m.as_str(), "if" | "for" | "while" | "switch" | "catch" | "function" | "return" | "constructor" | "super") {
                            push_symbol(&mut out, m.as_str(), "method", line_no, raw_line, m.start());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Extract full symbol info from `content` using the language implied by
/// `path`: tree-sitter for Rust/Python/JS/TS/TSX/C/C++/Go, regex fallback
/// otherwise (Java/C#/Ruby/PHP, or if parsing is unavailable). `path` is
/// recorded (with forward slashes) in `SymbolInfo::path`; workspace indexing
/// overwrites it with the workspace-relative path. Results are sorted by
/// `(line, col, name)` for deterministic output across both extractors.
pub fn extract_symbols_detailed(path: &Path, content: &str) -> Vec<SymbolInfo> {
    let mut syms: Vec<SymbolInfo> = match crate::symbols_ts::extract_symbols_ts(path, content) {
        Some(s) => s,
        None => {
            let p = path.to_string_lossy().replace('\\', "/");
            extract_symbols_regex(path, content)
                .into_iter()
                .map(|(name, kind, line, col)| SymbolInfo { name, kind, path: p.clone(), line, col, container: None })
                .collect()
        }
    };
    syms.sort_by(|a, b| a.line.cmp(&b.line).then(a.col.cmp(&b.col)).then_with(|| a.name.cmp(&b.name)).then_with(|| a.kind.cmp(&b.kind)));
    syms.truncate(MAX_SYMBOLS_PER_FILE);
    syms
}

/// Extract symbols from `content` using the language implied by `path`.
/// Returns `(name, kind, line, col)` tuples sorted by `(line, col)`; use
/// [`extract_symbols_detailed`] for containers and paths.
pub fn extract_symbols(path: &Path, content: &str) -> Vec<(String, String, usize, usize)> {
    extract_symbols_detailed(path, content).into_iter().map(|s| (s.name, s.kind, s.line, s.col)).collect()
}

fn read_symbol_source(root: &Path, rel: &str) -> Option<(std::path::PathBuf, String)> {
    let p = root.join(rel);
    let meta = std::fs::metadata(&p).ok()?;
    if !meta.is_file() || meta.len() > MAX_SYMBOL_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(&p).ok()?;
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return None;
    }
    let content = String::from_utf8(bytes).ok()?;
    Some((p, content))
}

/// Extract full symbol info from a file on disk (empty on unreadable / binary /
/// oversize). `SymbolInfo::path` is set to `rel` for every symbol.
pub fn extract_file_symbols_detailed(root: &Path, rel: &str) -> Vec<SymbolInfo> {
    let Some((p, content)) = read_symbol_source(root, rel) else { return Vec::new() };
    let mut syms = extract_symbols_detailed(&p, &content);
    for s in &mut syms {
        s.path = rel.to_string();
    }
    syms
}

/// Extract symbols from a file on disk (returns empty on unreadable/binary/oversize).
pub fn extract_file_symbols(root: &Path, rel: &str) -> Vec<(String, String, usize, usize)> {
    extract_file_symbols_detailed(root, rel).into_iter().map(|s| (s.name, s.kind, s.line, s.col)).collect()
}

/// In-memory symbol index for one workspace root.
pub struct SymbolIndex {
    root: std::path::PathBuf,
    symbols: Vec<SymbolInfo>,
    by_file: HashMap<String, Vec<usize>>,
    built_at: Instant,
    files_truncated: bool,
}

impl SymbolIndex {
    /// Walk the workspace and extract symbols from all supported source files.
    pub fn build(root: &Path) -> SymbolIndex {
        let (files, truncated) = walk_files_capped(root, MAX_INDEXED_FILES);
        let mut symbols: Vec<SymbolInfo> = Vec::new();
        let mut by_file: HashMap<String, Vec<usize>> = HashMap::new();
        for rel in &files {
            if language_for_path(Path::new(rel)).is_none() {
                continue;
            }
            let extracted = extract_file_symbols_detailed(root, rel);
            if extracted.is_empty() {
                continue;
            }
            let mut ids = Vec::with_capacity(extracted.len());
            for sym in extracted {
                ids.push(symbols.len());
                symbols.push(sym);
            }
            by_file.insert(rel.clone(), ids);
        }
        SymbolIndex { root: root.to_path_buf(), symbols, by_file, built_at: Instant::now(), files_truncated: truncated }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn len(&self) -> usize {
        self.symbols.len()
    }

    pub fn is_empty(&self) -> bool {
        self.symbols.is_empty()
    }

    /// Number of source files that contributed at least one symbol.
    pub fn file_count(&self) -> usize {
        self.by_file.len()
    }

    pub fn is_truncated(&self) -> bool {
        self.files_truncated
    }

    pub fn built_at(&self) -> Instant {
        self.built_at
    }

    pub fn symbols(&self) -> &[SymbolInfo] {
        &self.symbols
    }

    /// Fuzzy-find symbols by name. Empty query → first `limit` symbols by
    /// path/line. Ranking: exact match > case-insensitive exact > prefix >
    /// subsequence (shorter names, earlier/contiguous matches score higher);
    /// deterministic tie-break by path then line.
    pub fn search(&self, query: &str, limit: usize) -> Vec<SymbolInfo> {
        let limit = limit.max(1);
        let q = query.trim();
        if q.is_empty() {
            let mut all: Vec<&SymbolInfo> = self.symbols.iter().collect();
            all.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
            return all.into_iter().take(limit).cloned().collect();
        }
        let q_lower = q.to_lowercase();
        let q_chars: Vec<char> = q_lower.chars().collect();
        let mut scored: Vec<(i64, usize)> = Vec::new();
        for (i, sym) in self.symbols.iter().enumerate() {
            let name_lower = sym.name.to_lowercase();
            let score = if sym.name == q {
                10_000
            } else if name_lower == q_lower {
                9_000
            } else if name_lower.starts_with(&q_lower) {
                6_000 + (q_lower.chars().count() as i64) * 20 - name_lower.chars().count() as i64
            } else {
                match subsequence_score(&sym.name, &q_chars, &q_lower) {
                    Some(s) => s,
                    None => continue,
                }
            };
            scored.push((score, i));
        }
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0).then_with(|| self.symbols[a.1].path.cmp(&self.symbols[b.1].path)).then_with(|| self.symbols[a.1].line.cmp(&self.symbols[b.1].line))
        });
        scored.truncate(limit);
        scored.into_iter().map(|(_, i)| self.symbols[i].clone()).collect()
    }

    fn rebuild_ids(&mut self) {
        self.by_file.clear();
        for (i, sym) in self.symbols.iter().enumerate() {
            self.by_file.entry(sym.path.clone()).or_default().push(i);
        }
    }

    /// Incrementally re-extract symbols for one file (from in-memory content,
    /// e.g. on save). `rel_path` is workspace-relative with forward slashes.
    pub fn update_file(&mut self, rel_path: &str, content: &str) {
        let had = self.by_file.contains_key(rel_path);
        if !had && content.is_empty() {
            return;
        }
        // Drop old symbols for this file.
        self.symbols.retain(|s| s.path != rel_path);
        for mut sym in extract_symbols_detailed(Path::new(rel_path), content) {
            sym.path = rel_path.to_string();
            self.symbols.push(sym);
        }
        self.rebuild_ids();
        self.built_at = Instant::now();
    }

    /// Drop all symbols for a file (deleted or unreadable).
    pub fn remove_file(&mut self, rel_path: &str) {
        if !self.by_file.contains_key(rel_path) {
            return;
        }
        self.symbols.retain(|s| s.path != rel_path);
        self.rebuild_ids();
        self.built_at = Instant::now();
    }

    /// Re-extract one file from disk (used after watcher change events).
    pub fn refresh_file(&mut self, rel_path: &str) {
        let full = self.root.join(rel_path);
        if !full.is_file() {
            self.remove_file(rel_path);
            return;
        }
        let extracted = extract_file_symbols_detailed(&self.root, rel_path);
        self.symbols.retain(|s| s.path != rel_path);
        for sym in extracted {
            self.symbols.push(sym);
        }
        self.rebuild_ids();
        self.built_at = Instant::now();
    }

    pub fn apply_changes(&mut self, changed: &[std::path::PathBuf]) {
        let mut any = false;
        for p in changed {
            let Ok(stripped) = p.strip_prefix(&self.root) else { continue };
            let rel = crate::normalize_rel_path(stripped);
            if rel.is_empty() {
                continue;
            }
            if p.is_file() {
                if language_for_path(p).is_none() {
                    continue;
                }
                self.refresh_file(&rel);
                any = true;
            } else {
                // deleted file or directory
                let prefixes: Vec<String> = self.by_file.keys().filter(|k| *k == &rel || k.starts_with(&format!("{rel}/"))).cloned().collect();
                for k in prefixes {
                    self.remove_file(&k);
                    any = true;
                }
            }
        }
        if any {
            self.built_at = Instant::now();
        }
    }
}

fn subsequence_score(original: &str, q_lower_chars: &[char], _q_lower: &str) -> Option<i64> {
    let name_chars: Vec<char> = original.chars().collect();
    let lower: Vec<char> = name_chars.iter().flat_map(|c| c.to_lowercase()).collect();
    // Only handle 1:1 lowercase expansions for scoring simplicity; fall back to
    // per-char lowercase when lengths differ.
    let hay: Vec<char> = if lower.len() == name_chars.len() { lower } else { name_chars.iter().map(|c| c.to_ascii_lowercase()).collect() };
    let mut hi = 0usize;
    let mut prev_match: Option<usize> = None;
    let mut score: i64 = 0;
    let mut matched_any = false;
    for &qc in q_lower_chars {
        let mut found = None;
        while hi < hay.len() {
            if hay[hi] == qc {
                found = Some(hi);
                break;
            }
            hi += 1;
        }
        let pos = found?;
        matched_any = true;
        score += 100;
        if pos == 0 || name_chars[pos - 1] == '_' || name_chars[pos].is_uppercase() {
            score += 30; // word boundary / camelCase start
        }
        if let Some(prev) = prev_match {
            if pos == prev + 1 {
                score += 40; // contiguous
            }
        }
        if name_chars[pos] == qc {
            score += 10; // exact case
        }
        prev_match = Some(pos);
        hi = pos + 1;
    }
    if !matched_any {
        return None;
    }
    let name_len = name_chars.len() as i64;
    let q_len = q_lower_chars.len() as i64;
    score -= (name_len - q_len).max(0) * 3;
    // Prefer matches near the start of the name.
    score -= prev_match.map(|p| p as i64).unwrap_or(0) * 4;
    Some(score)
}

/// Convenience: build an index for `root` and return the top fuzzy matches.
pub fn search_symbols(root: &Path, query: &str, limit: usize) -> Vec<SymbolInfo> {
    SymbolIndex::build(root).search(query, limit)
}

/// Thread-safe symbol index with TTL auto-refresh and optional watcher updates.
pub struct SharedSymbolIndex {
    root: std::path::PathBuf,
    inner: Arc<RwLock<SymbolIndex>>,
    ttl: std::time::Duration,
    watch: Mutex<Option<crate::index::WatchHandle>>,
}

use std::sync::{Arc, Mutex, RwLock};

impl SharedSymbolIndex {
    pub fn new(root: impl Into<std::path::PathBuf>) -> Self {
        let root = root.into();
        let idx = SymbolIndex::build(&root);
        Self { root, inner: Arc::new(RwLock::new(idx)), ttl: crate::index::REFRESH_INTERVAL, watch: Mutex::new(None) }
    }

    pub fn with_ttl(root: impl Into<std::path::PathBuf>, ttl: std::time::Duration) -> Self {
        let mut s = Self::new(root);
        s.ttl = ttl;
        s
    }

    pub fn with_watch(root: impl Into<std::path::PathBuf>) -> Self {
        let s = Self::new(root);
        let _ = s.start_watch();
        s
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn ensure_fresh(&self) {
        let stale = {
            let g = self.inner.read().unwrap();
            g.built_at.elapsed() >= self.ttl
        };
        if stale {
            let fresh = SymbolIndex::build(&self.root);
            *self.inner.write().unwrap() = fresh;
        }
    }

    /// Start a recursive watcher that incrementally refreshes changed files.
    pub fn start_watch(&self) -> Result<(), String> {
        let mut g = self.watch.lock().unwrap();
        if g.is_some() {
            return Ok(());
        }
        let (tx, rx) = std::sync::mpsc::channel::<notify::Result<notify::Event>>();
        let mut watcher: notify::RecommendedWatcher = notify::recommended_watcher(move |res| {
            let _ = tx.send(res);
        })
        .map_err(|e| format!("symbol watcher: {e}"))?;
        watcher.watch(&self.root, notify::RecursiveMode::Recursive).map_err(|e| format!("watch symbols {}: {e}", self.root.display()))?;
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_thread = stop.clone();
        let root = self.root.clone();
        let inner = self.inner.clone();
        std::thread::Builder::new()
            .name("tessera-symbol-watch".into())
            .spawn(move || {
                let _watcher = watcher;
                let mut pending: Vec<std::path::PathBuf> = Vec::new();
                loop {
                    if stop_thread.load(std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                    match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                        Ok(Ok(ev)) => {
                            pending.extend(ev.paths);
                            while let Ok(Ok(more)) = rx.recv_timeout(crate::index::WATCH_DEBOUNCE) {
                                pending.extend(more.paths);
                                if stop_thread.load(std::sync::atomic::Ordering::SeqCst) {
                                    break;
                                }
                            }
                        }
                        Ok(Err(_)) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                            if pending.is_empty() {
                                continue;
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    if !pending.is_empty() && !stop_thread.load(std::sync::atomic::Ordering::SeqCst) {
                        let batch: Vec<std::path::PathBuf> =
                            std::mem::take(&mut pending).into_iter().filter(|p| p.strip_prefix(&root).map(|_| true).unwrap_or(false)).collect();
                        if let Ok(mut g) = inner.write() {
                            g.apply_changes(&batch);
                        }
                    }
                }
            })
            .map_err(|e| format!("symbol watcher thread: {e}"))?;
        let handle = crate::index::WatchHandle::from_stop_flag(stop);
        *g = Some(handle);
        Ok(())
    }

    pub fn is_watching(&self) -> bool {
        self.watch.lock().unwrap().is_some()
    }

    pub fn stop_watch(&self) {
        *self.watch.lock().unwrap() = None;
    }

    pub fn search(&self, query: &str, limit: usize) -> (Vec<SymbolInfo>, usize) {
        self.ensure_fresh();
        let g = self.inner.read().unwrap();
        (g.search(query, limit), g.len())
    }

    pub fn refresh(&self) -> usize {
        let fresh = SymbolIndex::build(&self.root);
        let n = fresh.len();
        *self.inner.write().unwrap() = fresh;
        n
    }

    pub fn len(&self) -> usize {
        self.ensure_fresh();
        self.inner.read().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tessera_symbols_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    #[test]
    fn rust_extracts_functions_types_and_macros_with_columns() {
        let src = r#"
// fn commented_out() {}
pub struct Engine { x: i32 }
pub enum Mode { Fast, Slow }
pub trait Run { fn go(&self); }
pub type Alias = usize;
const MAX_ITEMS: usize = 4;
static mut COUNTER: u32 = 0;
macro_rules! my_macro { () => {} }
impl Engine {
    pub async fn start(&self) -> bool { true }
    fn helper(&self) {}
}
mod inner;
"#;
        let syms = extract_symbols(Path::new("src/engine.rs"), src);
        let names: Vec<(String, String, usize)> = syms.iter().map(|(n, k, l, _)| (n.clone(), k.clone(), *l)).collect();
        assert!(names.contains(&("Engine".into(), "struct".into(), 3)));
        assert!(names.contains(&("Mode".into(), "enum".into(), 4)));
        assert!(names.contains(&("Run".into(), "trait".into(), 5)));
        assert!(names.contains(&("Alias".into(), "type".into(), 6)));
        assert!(names.contains(&("MAX_ITEMS".into(), "const".into(), 7)));
        assert!(names.contains(&("COUNTER".into(), "static".into(), 8)));
        assert!(names.contains(&("my_macro".into(), "macro".into(), 9)));
        assert!(names.contains(&("start".into(), "method".into(), 11)));
        assert!(names.contains(&("helper".into(), "method".into(), 12)));
        assert!(names.contains(&("inner".into(), "module".into(), 14)));
        assert!(!names.iter().any(|(n, _, _)| n == "commented_out"));
        // Column of `start` points at the name in `    pub async fn start(...)`.
        let start = syms.iter().find(|(n, _, _, _)| n == "start").unwrap();
        assert_eq!(start.3, 18);
        // Tree-sitter records the enclosing impl/trait as `container`.
        let detailed = extract_symbols_detailed(Path::new("src/engine.rs"), src);
        let start = detailed.iter().find(|s| s.name == "start").unwrap();
        assert_eq!(start.kind, "method");
        assert_eq!(start.container.as_deref(), Some("Engine"));
        let engine = detailed.iter().find(|s| s.name == "Engine").unwrap();
        assert_eq!(engine.container, None);
        let go = detailed.iter().find(|s| s.name == "go").unwrap();
        assert_eq!(go.kind, "method");
        assert_eq!(go.container.as_deref(), Some("Run"));
    }

    #[test]
    fn python_js_go_c_and_java_extract_symbols() {
        let py =
            "class Worker:\n    def __init__(self):\n        pass\n    async def run(self):\n        pass\n\ndef top_level():\n    pass\n# def commented():\n";
        let syms = extract_symbols(Path::new("w.py"), py);
        let kinds: Vec<(&str, &str, usize)> = syms.iter().map(|(n, k, l, _)| (n.as_str(), k.as_str(), *l)).collect();
        assert_eq!(kinds, vec![("Worker", "class", 1), ("__init__", "method", 2), ("run", "method", 4), ("top_level", "function", 7),]);

        let js = "export class Store {\n  constructor() {}\n  async load(key) {\n  }\n}\nexport function makeStore() {}\nexport const selectItem = (id) => id;\nexport interface Options {}\nexport type Id = string;\nconst value = 42;\n";
        let syms = extract_symbols(Path::new("store.ts"), js);
        let names: Vec<(&str, &str)> = syms.iter().map(|(n, k, _, _)| (n.as_str(), k.as_str())).collect();
        assert!(names.contains(&("Store", "class")));
        assert!(names.contains(&("load", "method")));
        assert!(names.contains(&("makeStore", "function")));
        assert!(names.contains(&("selectItem", "function")));
        assert!(names.contains(&("Options", "interface")));
        assert!(names.contains(&("Id", "type")));
        assert!(names.contains(&("value", "const")));

        let go = "package main\nfunc main() {}\nfunc (s *Server) Handle() {}\ntype Config struct {\n}\ntype Runner interface{}\n";
        let syms = extract_symbols(Path::new("main.go"), go);
        let names: Vec<(&str, &str)> = syms.iter().map(|(n, k, _, _)| (n.as_str(), k.as_str())).collect();
        assert!(names.contains(&("main", "function")));
        assert!(names.contains(&("Handle", "method")));
        assert!(names.contains(&("Config", "struct")));
        assert!(names.contains(&("Runner", "interface")));

        let cpp = "#define MAX_LEN 10\nstruct Point {\n  int x;\n};\nclass Shape {\n};\nint compute_total(int a, int b) {\n  return a + b;\n}\n";
        let syms = extract_symbols(Path::new("shape.cpp"), cpp);
        let names: Vec<(&str, &str)> = syms.iter().map(|(n, k, _, _)| (n.as_str(), k.as_str())).collect();
        assert!(names.contains(&("MAX_LEN", "macro")));
        assert!(names.contains(&("Point", "struct")));
        assert!(names.contains(&("Shape", "class")));
        assert!(names.contains(&("compute_total", "function")));

        let java =
            "public class Service {\n    public static void main(String[] args) {\n    }\n    private int compute(int x) {\n        return x;\n    }\n}\n";
        let syms = extract_symbols(Path::new("Service.java"), java);
        let names: Vec<(&str, &str)> = syms.iter().map(|(n, k, _, _)| (n.as_str(), k.as_str())).collect();
        assert!(names.contains(&("Service", "class")));
        assert!(names.contains(&("main", "method")));
        assert!(names.contains(&("compute", "method")));
    }

    #[test]
    fn index_build_search_update_and_skip_dirs() {
        let root = tmp("index");
        write(&root, "src/lib.rs", "pub fn orchestrate() {}\npub struct Plan;\n");
        write(&root, "src/util.rs", "pub fn helper() {}\n");
        write(&root, "node_modules/pkg/index.js", "export function ignoredThing() {}\n");
        write(&root, ".hidden/secret.py", "def hidden(): pass\n");
        let mut idx = SymbolIndex::build(&root);
        assert_eq!(idx.file_count(), 2);
        assert_eq!(idx.len(), 3);
        let hits = idx.search("orch", 10);
        assert_eq!(hits[0].name, "orchestrate");
        assert_eq!(hits[0].path, "src/lib.rs");
        let hits = idx.search("Plan", 10);
        assert_eq!(hits[0].name, "Plan");
        assert_eq!(hits[0].kind, "struct");
        assert!(idx.search("ignored", 10).is_empty());
        // Empty query returns all symbols ordered by path/line.
        let all = idx.search("", 10);
        assert_eq!(all.len(), 3);
        // Incremental update: adds new symbol, drops removed one.
        idx.update_file("src/util.rs", "pub fn renamed() {}\npub fn extra() {}\n");
        assert_eq!(idx.file_count(), 2);
        assert_eq!(idx.len(), 4);
        assert!(idx.search("helper", 5).is_empty());
        assert_eq!(idx.search("renamed", 5)[0].path, "src/util.rs");
        idx.remove_file("src/util.rs");
        assert_eq!(idx.len(), 2);
        assert!(idx.search("renamed", 5).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shared_index_watcher_picks_up_new_symbols() {
        if cfg!(target_os = "macos") {
            // Hosted macOS runners do not deliver FSEvents notifications to `notify`; the
            // watcher path is covered on Windows/Linux and macOS reads use the 5 s TTL.
            eprintln!("skipping symbol watcher test on macOS (FSEvents unavailable on hosted runners)");
            return;
        }
        let root = tmp("watch");
        write(&root, "src/a.rs", "pub fn alpha() {}\n");
        let idx = SharedSymbolIndex::with_ttl(&root, std::time::Duration::from_secs(3600));
        if let Err(e) = idx.start_watch() {
            eprintln!("symbol watcher unavailable, skipping: {e}");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        // macOS FSEvents can take a few seconds to start streaming / coalesce events on a
        // loaded host, so re-write the file periodically until the watcher sees it.
        let settle = if cfg!(target_os = "macos") { std::time::Duration::from_secs(15) } else { std::time::Duration::from_secs(4) };
        write(&root, "src/fresh_thing.rs", "pub fn fresh_symbol() {}\n");
        let deadline = std::time::Instant::now() + settle;
        let mut last_touch = std::time::Instant::now();
        let mut attempt = 0u32;
        loop {
            let (hits, _) = idx.search("fresh_symbol", 5);
            if !hits.is_empty() {
                assert_eq!(hits[0].path, "src/fresh_thing.rs");
                break;
            }
            if std::time::Instant::now() >= deadline {
                idx.stop_watch();
                let _ = std::fs::remove_dir_all(&root);
                panic!("symbol watcher did not pick up fresh_thing.rs in time");
            }
            if last_touch.elapsed() >= std::time::Duration::from_millis(400) {
                attempt += 1;
                write(&root, "src/fresh_thing.rs", &format!("pub fn fresh_symbol() {{}} // {attempt}\n"));
                last_touch = std::time::Instant::now();
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        idx.stop_watch();
        let _ = std::fs::remove_dir_all(&root);
    }
}
