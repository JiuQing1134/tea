//! Identifier case helpers for file and directory names (ASCII only).
//!
//! The convention accepts a small set of canonical cases per language:
//! `snake_case` (Rust / Python / C / C++ / Go), `kebab-case` or `camelCase`
//! (JS/TS modules), `PascalCase` (`.tsx` / `.jsx` components). Everything here
//! is deterministic and lossless over already-normalized names.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Case {
    Snake,
    Kebab,
    Camel,
    Pascal,
}

impl Case {
    /// The separator character used between words (none for camel / Pascal).
    pub fn separator(self) -> Option<char> {
        match self {
            Case::Snake => Some('_'),
            Case::Kebab => Some('-'),
            Case::Camel | Case::Pascal => None,
        }
    }
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

/// Split an identifier into lowercase words on separators, camel boundaries
/// and acronym boundaries (`HTTPServer` → `http`, `server`).
pub fn split_words(input: &str) -> Vec<String> {
    let chars: Vec<char> = input.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if !is_word_char(c) {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if c.is_ascii_uppercase() && !cur.is_empty() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).map(|n| n.is_ascii_lowercase()).unwrap_or(false);
            let boundary = prev.is_ascii_lowercase() || prev.is_ascii_digit() || (prev.is_ascii_uppercase() && next_lower);
            if boundary {
                words.push(std::mem::take(&mut cur));
            }
        }
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => {
            let mut out = String::with_capacity(word.len());
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
            out
        }
        None => String::new(),
    }
}

/// Convert an arbitrary identifier to `case`. Returns an empty string when
/// there are no alphanumeric characters at all.
///
/// Camel/Pascal output is re-normalized until stable: joining single-letter
/// words can form a new uppercase run (`a_B_c` -> `aBC`) that the acronym
/// splitter reads as one word (`aBc`), so a single pass is not always
/// canonical. Iterating guarantees `is_case(normalize_case(x, c), c)` (the
/// number of words only decreases, so this terminates in at most a few steps).
pub fn normalize_case(input: &str, case: Case) -> String {
    let mut out = normalize_case_once(input, case);
    if matches!(case, Case::Camel | Case::Pascal) {
        for _ in 0..8 {
            let next = normalize_case_once(&out, case);
            if next == out {
                break;
            }
            out = next;
        }
    }
    out
}

fn normalize_case_once(input: &str, case: Case) -> String {
    let words = split_words(input);
    if words.is_empty() {
        return String::new();
    }
    match case {
        Case::Snake => words.join("_"),
        Case::Kebab => words.join("-"),
        Case::Camel => {
            let mut out = String::new();
            for (i, w) in words.iter().enumerate() {
                if i == 0 {
                    out.push_str(w);
                } else {
                    out.push_str(&capitalize(w));
                }
            }
            out
        }
        Case::Pascal => words.iter().map(|w| capitalize(w)).collect(),
    }
}

/// True when `input` is already in exactly the canonical `case` (equivalent to
/// `normalize_case(input, case) == input`).
pub fn is_case(input: &str, case: Case) -> bool {
    !input.is_empty() && normalize_case(input, case) == input
}

/// True when `input` is lowercase ASCII words separated by a single `-` or `_`
/// (the relaxed style allowed for docs, scripts, config and data files).
pub fn is_lower_words(input: &str) -> bool {
    if input.is_empty() || input.starts_with('-') || input.starts_with('_') || input.ends_with('-') || input.ends_with('_') {
        return false;
    }
    let bytes = input.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        let ok = b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_';
        if !ok {
            return false;
        }
        if (b == b'-' || b == b'_') && i + 1 < bytes.len() && (bytes[i + 1] == b'-' || bytes[i + 1] == b'_') {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_separators_camel_and_acronyms() {
        assert_eq!(split_words("parser"), vec!["parser"]);
        assert_eq!(split_words("json_parser"), vec!["json", "parser"]);
        assert_eq!(split_words("json-parser.ts"), vec!["json", "parser", "ts"]);
        assert_eq!(split_words("HTTPClient"), vec!["http", "client"]);
        assert_eq!(split_words("parseUrl2"), vec!["parse", "url2"]);
        assert_eq!(split_words("  My  File  "), vec!["my", "file"]);
    }

    #[test]
    fn normalizes_each_case() {
        assert_eq!(normalize_case("JsonParser", Case::Snake), "json_parser");
        assert_eq!(normalize_case("JsonParser", Case::Kebab), "json-parser");
        assert_eq!(normalize_case("json-parser", Case::Camel), "jsonParser");
        assert_eq!(normalize_case("json_parser", Case::Pascal), "JsonParser");
        assert_eq!(normalize_case("---", Case::Snake), "");
    }

    #[test]
    fn is_case_is_strict() {
        assert!(is_case("json_parser", Case::Snake));
        assert!(!is_case("JsonParser", Case::Snake));
        assert!(!is_case("json__parser", Case::Snake));
        assert!(!is_case("json-parser", Case::Snake));
        assert!(is_case("json-parser", Case::Kebab));
        assert!(is_case("jsonParser", Case::Camel));
        assert!(!is_case("JsonParser", Case::Camel));
        assert!(is_case("JsonParser", Case::Pascal));
        assert!(!is_case("HTTPClient", Case::Pascal), "acronyms are normalized to title case");
    }

    #[test]
    fn lower_words_allow_single_dash_or_underscore() {
        assert!(is_lower_words("api-reference"));
        assert!(is_lower_words("setup_dev"));
        assert!(is_lower_words("v2"));
        assert!(!is_lower_words("Api-Reference"));
        assert!(!is_lower_words("a--b"));
        assert!(!is_lower_words("-a"));
        assert!(!is_lower_words("a b"));
    }
}
