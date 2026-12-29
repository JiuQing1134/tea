//! Lightweight syntax highlighting for the native editor (no external grammar files).
//! Tokenises each line for Rust / Python / JavaScript-TypeScript / C-C++ / JSON / Markdown
//! and produces an egui `LayoutJob` whose appended slices always reproduce the input text
//! exactly (the TextEdit cursor mapping depends on that).

use crate::theme::Palette;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{Color32, FontId};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Rust,
    Python,
    JsTs,
    Cpp,
    Json,
    Markdown,
    /// TOML / YAML / INI-style configuration (`#` / `;` comments, quoted strings,
    /// numbers and JSON-like booleans).
    Config,
    /// Shell scripts (sh / bash / zsh / PowerShell).
    Shell,
    /// Go source files.
    Go,
    Plain,
}

pub fn lang_for(path: &str) -> Lang {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Lang::Rust,
        "py" | "pyi" => Lang::Python,
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" => Lang::JsTs,
        "c" | "h" | "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => Lang::Cpp,
        "json" | "jsonc" => Lang::Json,
        "md" | "markdown" | "mdx" => Lang::Markdown,
        "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "properties" => Lang::Config,
        "sh" | "bash" | "zsh" | "ps1" | "psm1" => Lang::Shell,
        "go" => Lang::Go,
        _ => Lang::Plain,
    }
}

const RUST_KW: &[&str] = &[
    "as",
    "async",
    "await",
    "break",
    "const",
    "continue",
    "crate",
    "dyn",
    "else",
    "enum",
    "extern",
    "false",
    "fn",
    "for",
    "if",
    "impl",
    "in",
    "let",
    "loop",
    "match",
    "mod",
    "move",
    "mut",
    "pub",
    "ref",
    "return",
    "self",
    "Self",
    "static",
    "struct",
    "super",
    "trait",
    "true",
    "type",
    "unsafe",
    "use",
    "where",
    "while",
    "macro_rules",
];
const PY_KW: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "False", "finally", "for", "from", "global",
    "if", "import", "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True", "try", "while", "with", "yield",
];
const JS_KW: &[&str] = &[
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "default",
    "delete",
    "do",
    "else",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "null",
    "of",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "yield",
];
const CPP_KW: &[&str] = &[
    "auto",
    "bool",
    "break",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "constexpr",
    "continue",
    "default",
    "delete",
    "do",
    "double",
    "else",
    "enum",
    "explicit",
    "extern",
    "false",
    "float",
    "for",
    "friend",
    "if",
    "inline",
    "int",
    "long",
    "namespace",
    "new",
    "noexcept",
    "nullptr",
    "operator",
    "override",
    "private",
    "protected",
    "public",
    "return",
    "short",
    "sizeof",
    "static",
    "struct",
    "switch",
    "template",
    "this",
    "throw",
    "true",
    "try",
    "typedef",
    "typename",
    "union",
    "unsigned",
    "using",
    "virtual",
    "void",
    "volatile",
    "while",
];
const JSON_KW: &[&str] = &["true", "false", "null"];
const CONFIG_KW: &[&str] = &["true", "false", "null"];
const SHELL_KW: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "foreach", "while", "until", "do", "done", "case", "esac", "in", "function", "filter", "param", "return",
    "exit", "local", "export", "readonly", "declare", "set", "unset", "source", "alias", "echo", "cd", "test", "true", "false", "select", "time", "try",
    "catch", "finally", "throw", "switch", "default", "break", "continue", "begin", "process", "end", "null",
];
const GO_KW: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "false",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "map",
    "nil",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "true",
    "type",
    "var",
];

fn is_keyword(lang: Lang, w: &str) -> bool {
    match lang {
        Lang::Rust => RUST_KW.contains(&w),
        Lang::Python => PY_KW.contains(&w),
        Lang::JsTs => JS_KW.contains(&w),
        Lang::Cpp => CPP_KW.contains(&w),
        Lang::Json => JSON_KW.contains(&w),
        Lang::Config => CONFIG_KW.contains(&w),
        Lang::Shell => SHELL_KW.contains(&w),
        Lang::Go => GO_KW.contains(&w),
        _ => false,
    }
}

fn fmt(font: &FontId, color: Color32, bold: bool, italic: bool) -> TextFormat {
    let mut f = TextFormat { font_id: font.clone(), color, ..Default::default() };
    f.italics = italic;
    // Bold isn't available for the mono font; emphasise keywords with the same font.
    let _ = bold;
    f
}

struct LineOut<'a> {
    job: &'a mut LayoutJob,
    font: &'a FontId,
}

impl<'a> LineOut<'a> {
    fn push(&mut self, text: &str, color: Color32, italic: bool) {
        if text.is_empty() {
            return;
        }
        self.job.append(text, 0.0, fmt(self.font, color, false, italic));
    }
}

/// Colour keywords / comments / strings / numbers on a single line (no trailing newline).
/// `block_comment` carries `/* … */` state across lines for C-like languages.
fn highlight_code(lang: Lang, line: &str, pal: &Palette, out: &mut LineOut, block_comment: &mut bool) {
    let base = pal.syn_def;
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut prev_kw: Option<String> = None;
    let line_comment: &str = match lang {
        Lang::Python | Lang::Config | Lang::Shell => "#",
        Lang::Rust | Lang::JsTs | Lang::Cpp | Lang::Go => "//",
        _ => "\u{0}", // never matches
    };
    let quotes: &[u8] = match lang {
        Lang::Rust | Lang::Json | Lang::Go => b"\"",
        Lang::Python | Lang::JsTs | Lang::Shell => b"\"'`",
        Lang::Cpp | Lang::Config => b"\"'",
        _ => b"",
    };
    while i < len {
        if *block_comment {
            if let Some(rel) = line[i..].find("*/") {
                let end = i + rel + 2;
                out.push(&line[i..end], pal.syn_comment, true);
                i = end;
                *block_comment = false;
            } else {
                out.push(&line[i..], pal.syn_comment, true);
                return;
            }
            continue;
        }
        let rest = &line[i..];
        if line_comment != "\u{0}" && rest.starts_with(line_comment) {
            out.push(rest, pal.syn_comment, true);
            return;
        }
        // INI-style `;` comments (never meaningful at the start of a TOML/YAML token either).
        if lang == Lang::Config && rest.starts_with(';') {
            out.push(rest, pal.syn_comment, true);
            return;
        }
        if matches!(lang, Lang::Rust | Lang::JsTs | Lang::Cpp | Lang::Go) && rest.starts_with("/*") {
            *block_comment = true;
            continue;
        }
        let b = bytes[i];
        if b == b' ' || b == b'\t' {
            let mut j = i;
            while j < len && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            out.push(&line[i..j], base, false);
            i = j;
            continue;
        }
        if quotes.contains(&b) {
            // string literal (same line; backslash escapes honoured)
            let q = b;
            let mut j = i + 1;
            while j < len {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == q {
                    j += 1;
                    break;
                }
                j += 1;
            }
            let j = j.min(len);
            out.push(&line[i..j], pal.syn_string, false);
            i = j;
            prev_kw = None;
            continue;
        }
        if b.is_ascii_digit() {
            let mut j = i + 1;
            while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'.' || bytes[j] == b'_') {
                j += 1;
            }
            out.push(&line[i..j], pal.syn_number, false);
            i = j;
            prev_kw = None;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 {
            // identifier (UTF-8 char boundary safe: advance by whole chars)
            let mut j = i;
            for (off, ch) in line[i..].char_indices() {
                if ch.is_alphanumeric() || ch == '_' {
                    j = i + off + ch.len_utf8();
                } else {
                    if off == 0 {
                        j = i + ch.len_utf8();
                    }
                    break;
                }
            }
            if j == i {
                j = i + line[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            }
            let word = &line[i..j];
            let next_ch = line[j..].chars().next();
            let color = if is_keyword(lang, word) {
                pal.syn_keyword
            } else if matches!(lang, Lang::Rust | Lang::JsTs) && next_ch == Some('!') && lang != Lang::JsTs {
                pal.syn_function
            } else if let Some(pk) = prev_kw.as_deref() {
                match (lang, pk) {
                    (_, "fn") | (_, "def") | (_, "function") => pal.syn_function,
                    (_, "struct") | (_, "enum") | (_, "trait") | (_, "class") | (_, "interface") | (_, "type") | (_, "union") => pal.syn_type,
                    _ => plain_ident_color(lang, word, pal),
                }
            } else {
                plain_ident_color(lang, word, pal)
            };
            out.push(word, color, false);
            prev_kw = if is_keyword(lang, word) { Some(word.to_string()) } else { None };
            i = j;
            continue;
        }
        // operators / punctuation / other: one char at a time
        let ch_len = line[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        let ch = &line[i..i + ch_len];
        out.push(ch, pal.syn_operator, false);
        i += ch_len;
    }
}

fn plain_ident_color(lang: Lang, word: &str, pal: &Palette) -> Color32 {
    let upper = word.chars().next().map(|c| c.is_uppercase()).unwrap_or(false);
    match lang {
        Lang::Rust | Lang::Cpp => {
            if upper {
                pal.syn_type
            } else {
                pal.syn_def
            }
        }
        Lang::Python | Lang::JsTs => {
            if upper {
                pal.syn_type
            } else {
                pal.syn_def
            }
        }
        _ => pal.syn_def,
    }
}

fn highlight_markdown(line: &str, pal: &Palette, out: &mut LineOut) {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        out.push(line, pal.syn_keyword, false);
        return;
    }
    // inline `code` spans
    let mut rest = line;
    while let Some(a) = rest.find('`') {
        let (before, tail) = rest.split_at(a);
        out.push(before, pal.syn_def, false);
        let after_first = &tail[1..];
        if let Some(b) = after_first.find('`') {
            out.push(&tail[..b + 2], pal.syn_string, false);
            rest = &after_first[b + 1..];
        } else {
            out.push(tail, pal.syn_def, false);
            return;
        }
    }
    out.push(rest, pal.syn_def, false);
}

/// Build the highlighting layout job for the whole document text. Appended slices always
/// cover the entire input, in order.
pub fn highlight(path: &str, text: &str, font: &FontId, pal: &Palette) -> LayoutJob {
    let lang = lang_for(path);
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    let mut block_comment = false;
    for (idx, line) in text.split('\n').enumerate() {
        if idx > 0 {
            job.append("\n", 0.0, fmt(font, pal.syn_def, false, false));
        }
        let mut out = LineOut { job: &mut job, font };
        match lang {
            Lang::Plain => out.push(line, pal.syn_def, false),
            Lang::Markdown => highlight_markdown(line, pal, &mut out),
            _ => highlight_code(lang, line, pal, &mut out, &mut block_comment),
        }
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeId;

    fn text_of(job: &LayoutJob) -> String {
        job.sections.iter().map(|s| job.text[s.byte_range.clone()].to_string()).collect()
    }

    #[test]
    fn every_character_is_covered_exactly_once() {
        let pal = ThemeId::Light.palette();
        let font = FontId::monospace(12.5);
        let samples = [
            ("a.rs", "fn main() {\n    let x = \"hi\\\"there\"; // comment\n    /* block\n       still */ println!(\"{x}\");\n}\n"),
            ("a.py", "def add(a, b):\n    # sum\n    return a + b + 1.5  # `x`\n"),
            ("a.ts", "const s: string = `tpl ${x}`; /* c */\nexport function f() {}\n"),
            ("a.cpp", "#include <iostream>\nint main() { std::cout << \"ok\"; return 0; }\n"),
            ("a.json", "{\"key\": \"value\", \"n\": 12, \"b\": true}\n"),
            ("a.md", "# Title\nSome `code` text and ünïcode\n"),
            ("a.txt", "plain 文本\n"),
        ];
        for (path, src) in samples {
            let job = highlight(path, src, &font, pal);
            assert_eq!(text_of(&job), src, "coverage mismatch for {path}");
        }
    }

    #[test]
    fn keywords_comments_strings_get_colors() {
        let pal = ThemeId::Light.palette();
        let font = FontId::monospace(12.5);
        let job = highlight("a.rs", "fn x() { // note\n}", &font, pal);
        let has = |color: Color32| job.sections.iter().any(|s| s.format.color == color);
        assert!(has(pal.syn_keyword), "keyword color used");
        assert!(has(pal.syn_comment), "comment color used");
        assert_eq!(lang_for("a.RS"), Lang::Rust);
        assert_eq!(lang_for("x.py"), Lang::Python);
        assert_eq!(lang_for("x.unknown"), Lang::Plain);
    }

    #[test]
    fn config_shell_and_go_languages_cover_common_preview_extensions() {
        let pal = ThemeId::Light.palette();
        let font = FontId::monospace(12.5);
        assert_eq!(lang_for("config.toml"), Lang::Config);
        assert_eq!(lang_for("workflow.yml"), Lang::Config);
        assert_eq!(lang_for("settings.ini"), Lang::Config);
        assert_eq!(lang_for("deploy.sh"), Lang::Shell);
        assert_eq!(lang_for("run.ps1"), Lang::Shell);
        assert_eq!(lang_for("main.go"), Lang::Go);
        assert_eq!(lang_for("README.mdx"), Lang::Markdown);
        let samples = [
            ("a.toml", "# note\nname = \"tea\"\ncount = 3\nenabled = true\n"),
            ("a.yaml", "key: 'value'  # trailing\nlist:\n  - 1\n  - null\n"),
            ("a.ini", "; comment\n[section]\nvalue=42\n"),
            ("a.sh", "if [ -f \"$f\" ]; then\n  echo 'ok' # done\nfi\n"),
            ("a.go", "package main\n// entry\nfunc main() { println(\"hi\") /* x */ }\n"),
        ];
        for (path, src) in samples {
            let job = highlight(path, src, &font, pal);
            assert_eq!(text_of(&job), src, "coverage mismatch for {path}");
            assert!(job.sections.iter().any(|s| s.format.color == pal.syn_comment), "{path} comments colored");
        }
    }
}
