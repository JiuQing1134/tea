//! Term construction for the session full-text index.
//!
//! Every document text is split into *lexemes*: maximal runs of alphanumeric
//! graphemes (Unicode-aware) plus the identifier joiners `_ - / \ .`. Leading
//! and trailing joiners are trimmed. From each lexeme [`text_terms`] emits:
//!
//! - **whole-word terms** `w:<lower>`: the lowercased lexeme itself, each part
//!   obtained by splitting on joiners (`snake_case`, `kebab-case`, paths,
//!   dotted names) and each sub-word obtained by splitting camelCase and
//!   letter/digit boundaries. Terms longer than [`MAX_TERM_CHARS`] are skipped.
//! - **char bigrams** `b:<c1><c2>` over every adjacent pair of lowercase chars
//!   of the lexeme (2-char queries: CJK words without spaces as well as ASCII
//!   substrings).
//! - **char trigrams** `t:<c1><c2><c3>` over every adjacent 3-char window of
//!   the lowercased lexeme (arbitrary substring queries of 3+ chars).
//!
//! Queries are tokenized with [`query_tokens`] (split on anything that is not
//! alphanumeric or an identifier joiner, then lowercased), and each token is
//! turned into posting keys by [`token_terms`].

use std::collections::HashSet;
use unicode_segmentation::UnicodeSegmentation;

/// Whole-word terms longer than this many chars are not indexed.
pub const MAX_TERM_CHARS: usize = 64;

/// One indexed term occurrence inside a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermOccurrence {
    /// The posting key (`w:...`, `b:...` or `t:...`).
    pub term: String,
    /// 0-based index of the lexeme inside the document.
    pub pos: u32,
    /// Char offset of the occurrence start within the document text.
    pub off: u32,
}

/// True for the identifier joiner characters that stay inside a lexeme:
/// `_`, `-`, `/`, `\` and `.`.
pub(crate) fn is_ident_joiner(c: char) -> bool {
    matches!(c, '_' | '-' | '/' | '\\' | '.')
}

/// Lowercase a lexeme while remembering each lowercase char's source offset.
fn lower_with_offsets(chars: &[(char, u32)]) -> Vec<(char, u32)> {
    let mut out = Vec::with_capacity(chars.len());
    for &(c, off) in chars {
        for lc in c.to_lowercase() {
            out.push((lc, off));
        }
    }
    out
}

fn lowered(chars: &[(char, u32)]) -> String {
    chars.iter().flat_map(|&(c, _)| c.to_lowercase()).collect()
}

fn emit(out: &mut Vec<TermOccurrence>, seen: &mut HashSet<(String, u32)>, term: String, pos: u32, off: u32) {
    // Collapse identical (term, offset) pairs produced by overlapping rules
    // (e.g. the whole lexeme and its single part are the same word). A hash
    // set keeps this linear even for huge identifier-like lexemes (base64
    // blobs in tool arguments, long CJK runs).
    if !seen.insert((term.clone(), off)) {
        return;
    }
    out.push(TermOccurrence { term, pos, off });
}

/// True when a camelCase / letter-digit boundary starts at `cur`.
fn is_subword_boundary(prev: char, cur: char, next: Option<char>) -> bool {
    if prev.is_ascii_lowercase() && cur.is_ascii_uppercase() {
        return true;
    }
    if prev.is_ascii_uppercase() && cur.is_ascii_uppercase() && next.map(|n| n.is_ascii_lowercase()).unwrap_or(false) {
        return true;
    }
    if prev.is_ascii_alphabetic() && cur.is_ascii_digit() {
        return true;
    }
    if prev.is_ascii_digit() && cur.is_ascii_alphabetic() {
        return true;
    }
    false
}

/// Split a joiner-free identifier into camelCase / letter-digit sub-words.
/// Returns `(lowercased sub-word, char offset of its first char)`.
fn split_subwords(part: &[(char, u32)]) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    if part.is_empty() {
        return out;
    }
    let mut start = 0usize;
    for i in 1..part.len() {
        let prev = part[i - 1].0;
        let cur = part[i].0;
        let next = part.get(i + 1).map(|p| p.0);
        if is_subword_boundary(prev, cur, next) {
            out.push((lowered(&part[start..i]), part[start].1));
            start = i;
        }
    }
    out.push((lowered(&part[start..]), part[start].1));
    out.retain(|(s, _)| !s.is_empty() && s.chars().count() <= MAX_TERM_CHARS);
    out
}

fn flush_lexeme(cur: &mut Vec<(char, u32)>, pos: &mut u32, out: &mut Vec<TermOccurrence>) {
    let mut start = 0usize;
    let mut end = cur.len();
    while start < end && is_ident_joiner(cur[start].0) {
        start += 1;
    }
    while end > start && is_ident_joiner(cur[end - 1].0) {
        end -= 1;
    }
    if start >= end || !cur[start..end].iter().any(|(c, _)| c.is_alphanumeric()) {
        cur.clear();
        return;
    }
    let lex = &cur[start..end];
    let lex_pos = *pos;
    *pos = pos.saturating_add(1);
    let lex_start = lex[0].1;
    let low = lower_with_offsets(lex);
    let low_whole: String = low.iter().map(|(c, _)| *c).collect();
    let mut seen: HashSet<(String, u32)> = HashSet::new();

    // Whole lexeme, kept as-is (lowercased) in addition to its parts.
    if (1..=MAX_TERM_CHARS).contains(&low_whole.chars().count()) {
        emit(out, &mut seen, format!("w:{low_whole}"), lex_pos, lex_start);
    }

    // Parts split on joiners, each also split on camelCase / digit boundaries.
    let mut i = 0usize;
    while i < lex.len() {
        if is_ident_joiner(lex[i].0) {
            i += 1;
            continue;
        }
        let pstart = i;
        while i < lex.len() && !is_ident_joiner(lex[i].0) {
            i += 1;
        }
        let part = &lex[pstart..i];
        let part_low = lowered(part);
        let part_off = part[0].1;
        if (1..=MAX_TERM_CHARS).contains(&part_low.chars().count()) {
            emit(out, &mut seen, format!("w:{part_low}"), lex_pos, part_off);
        }
        for (sub, sub_off) in split_subwords(part) {
            if sub != part_low || sub_off != part_off {
                emit(out, &mut seen, format!("w:{sub}"), lex_pos, sub_off);
            }
        }
    }

    // Char bigrams over adjacent lowercase chars (2-char queries). Each window
    // position is a distinct offset, so no dedupe is needed (and skipping the
    // hash lookup keeps long n-gram-heavy lexemes linear).
    for w in low.windows(2) {
        out.push(TermOccurrence { term: format!("b:{}{}", w[0].0, w[1].0), pos: lex_pos, off: w[0].1 });
    }
    // Trigrams over every adjacent lowercase char triple.
    for w in low.windows(3) {
        out.push(TermOccurrence { term: format!("t:{}{}{}", w[0].0, w[1].0, w[2].0), pos: lex_pos, off: w[0].1 });
    }
    cur.clear();
}

/// Extract all index terms (with positions and char offsets) from a document
/// text. Deterministic: lexemes in document order, then whole/parts, bigrams,
/// trigrams. This is the single term-construction function shared by indexing
/// and query token planning.
pub fn text_terms(text: &str) -> Vec<TermOccurrence> {
    let mut out: Vec<TermOccurrence> = Vec::new();
    let mut pos: u32 = 0;
    let mut cur: Vec<(char, u32)> = Vec::new();
    let mut char_off: u32 = 0;
    for g in text.graphemes(true) {
        let g_start = char_off;
        let g_chars = g.chars().count() as u32;
        char_off = char_off.saturating_add(g_chars);
        let first = g.chars().next().unwrap_or('\0');
        let alnum = first.is_alphanumeric();
        let joiner = g_chars == 1 && is_ident_joiner(first);
        if alnum || joiner {
            for (i, c) in g.chars().enumerate() {
                cur.push((c, g_start + i as u32));
            }
        } else {
            flush_lexeme(&mut cur, &mut pos, &mut out);
        }
    }
    flush_lexeme(&mut cur, &mut pos, &mut out);
    out
}

/// Char-by-char lowercase. Matches the offset-preserving lowering used by
/// `scoring`, so query tokens and doc text fold identically (including
/// multi-char lowercase mappings such as `İ`).
fn lower_charwise(s: &str) -> String {
    s.chars().flat_map(|c| c.to_lowercase()).collect()
}

/// Split a query into lowercase tokens. Tokens break on whitespace and on
/// punctuation other than the identifier joiners `_ - / \ .`; CJK runs stay
/// together as one token. Leading/trailing joiners and empty tokens are
/// dropped.
pub fn query_tokens(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut has_alnum = false;
    let flush = |cur: &mut String, has_alnum: &mut bool, out: &mut Vec<String>| {
        let trimmed = cur.trim_matches(is_ident_joiner);
        if *has_alnum && !trimmed.is_empty() {
            out.push(lower_charwise(trimmed));
        }
        cur.clear();
        *has_alnum = false;
    };
    for g in query.graphemes(true) {
        let first = g.chars().next().unwrap_or('\0');
        let alnum = first.is_alphanumeric();
        let joiner = g.chars().count() == 1 && is_ident_joiner(first);
        if alnum || joiner {
            cur.push_str(g);
            if alnum {
                has_alnum = true;
            }
        } else {
            flush(&mut cur, &mut has_alnum, &mut out);
        }
    }
    flush(&mut cur, &mut has_alnum, &mut out);
    out
}

/// Posting keys to look up for one query token (already lowercase, as
/// returned by [`query_tokens`]).
///
/// - 1 char: `[w:<token>]` — the exact one-char whole word only. Occurrences
///   inside longer lexemes are covered by the `b:` bigrams containing the
///   character; the session index plans single-char tokens as `w:` plus every
///   containing bigram itself (callers without that plan must scan).
/// - 2 chars: `[w:<token>, b:<token>]` — union (whole word or char bigram).
/// - 3+ chars: the deduplicated list of `t:<c1><c2><c3>` trigram keys, which
///   must all be present (intersection).
pub fn token_terms(token: &str) -> Vec<String> {
    let trimmed = lower_charwise(token.trim_matches(is_ident_joiner));
    let chars: Vec<char> = trimmed.chars().collect();
    match chars.len() {
        0 => Vec::new(),
        1 => vec![format!("w:{trimmed}")],
        2 => vec![format!("w:{trimmed}"), format!("b:{trimmed}")],
        _ => {
            let mut keys: Vec<String> = Vec::new();
            for i in 0..chars.len() - 2 {
                let key = format!("t:{}{}{}", chars[i], chars[i + 1], chars[i + 2]);
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            keys
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms_of(text: &str) -> Vec<String> {
        text_terms(text).into_iter().map(|t| t.term).collect()
    }

    #[test]
    fn snake_case_kebab_and_paths_keep_parts_and_whole() {
        let terms = terms_of("read_file tea-search lib.rs crates/tea-search/src/lib.rs");
        for expected in [
            "w:read_file",
            "w:read",
            "w:file",
            "w:tea-search",
            "w:tea",
            "w:search",
            "w:lib.rs",
            "w:lib",
            "w:rs",
            "w:crates/tea-search/src/lib.rs",
            "w:crates",
            "w:src",
        ] {
            assert!(terms.iter().any(|t| t == expected), "missing {expected} in {terms:?}");
        }
        // Dotted names keep sub-parts too.
        let dotted = terms_of("foo.bar");
        assert!(dotted.contains(&"w:foo.bar".to_string()));
        assert!(dotted.contains(&"w:foo".to_string()));
        assert!(dotted.contains(&"w:bar".to_string()));
    }

    #[test]
    fn camel_case_and_digit_boundaries_split_subwords() {
        let terms = terms_of("parseHTTPResponse readFile sha256sum v2");
        for expected in [
            "w:parsehttpresponse",
            "w:parse",
            "w:http",
            "w:response",
            "w:readfile",
            "w:read",
            "w:file",
            "w:sha256sum",
            "w:sha",
            "w:256",
            "w:sum",
            "w:v2",
            "w:v",
            "w:2",
        ] {
            assert!(terms.iter().any(|t| t == expected), "missing {expected} in {terms:?}");
        }
    }

    #[test]
    fn cjk_lexeme_emits_whole_bigrams_and_trigrams_with_offsets() {
        let occ = text_terms("请 全文搜索 吧");
        let terms: Vec<&str> = occ.iter().map(|o| o.term.as_str()).collect();
        for expected in ["w:全文搜索", "b:全文", "b:文搜", "b:搜索", "t:全文搜", "t:文搜索"] {
            assert!(terms.contains(&expected), "missing {expected} in {terms:?}");
        }
        assert!(!terms.contains(&"b:请 "), "spaces are never n-grammed: {terms:?}");
        // Offsets are char offsets: "请"(0) " "(1) "全"(2) "文"(3) "搜"(4) ...
        let b = occ.iter().find(|o| o.term == "b:搜索").unwrap();
        assert_eq!((b.pos, b.off), (1, 4));
        let t = occ.iter().find(|o| o.term == "t:全文搜").unwrap();
        assert_eq!((t.pos, t.off), (1, 2));
        let whole = occ.iter().find(|o| o.term == "w:全文搜索").unwrap();
        assert_eq!((whole.pos, whole.off), (1, 2));
    }

    #[test]
    fn ascii_has_bigrams_and_trigrams() {
        let terms = terms_of("search cache");
        for expected in
            ["w:search", "b:se", "b:ea", "b:ar", "b:rc", "b:ch", "t:sea", "t:ear", "t:arc", "t:rch", "w:cache", "b:ca", "b:ac", "b:he", "t:cac", "t:che"]
        {
            assert!(terms.iter().any(|t| t == expected), "missing {expected} in {terms:?}");
        }
        // Mixed script bigrams too.
        let mixed = terms_of("v搜索");
        assert!(mixed.contains(&"b:v搜".to_string()));
        assert!(mixed.contains(&"b:搜索".to_string()));
    }

    #[test]
    fn short_lexemes_and_long_terms() {
        assert_eq!(terms_of("a  bc  def"), vec!["w:a", "w:bc", "b:bc", "w:def", "b:de", "b:ef", "t:def"]);
        let long = "x".repeat(MAX_TERM_CHARS + 5);
        let terms = terms_of(&long);
        assert!(!terms.iter().any(|t| t.starts_with("w:x")), "overlong whole-word term must be skipped");
        assert!(terms.iter().any(|t| t.starts_with("t:xxx")));
        // Joiners alone are not lexemes.
        assert!(terms_of("___ --- / . \\").is_empty());
        assert!(terms_of("").is_empty());
    }

    #[test]
    fn query_tokens_split_punctuation_and_keep_cjk_runs() {
        assert_eq!(query_tokens("  Cache  prefix "), vec!["cache", "prefix"]);
        assert_eq!(query_tokens("CACHE"), vec!["cache"]);
        assert_eq!(query_tokens("tea-search"), vec!["tea-search"]);
        assert_eq!(query_tokens("全文搜索 引擎"), vec!["全文搜索", "引擎"]);
        assert_eq!(query_tokens("foo,bar; baz!"), vec!["foo", "bar", "baz"]);
        assert_eq!(query_tokens("--flag read_file"), vec!["flag", "read_file"]);
        assert_eq!(query_tokens("a-b"), vec!["a-b"]);
        assert_eq!(query_tokens("a"), vec!["a"]);
        assert!(query_tokens("…，。！ ? ---").is_empty());
        assert_eq!(query_tokens("搜索 2024 年"), vec!["搜索", "2024", "年"]);
    }

    #[test]
    fn token_terms_choose_keys_by_char_length() {
        assert_eq!(token_terms("搜"), vec!["w:搜"]);
        assert_eq!(token_terms("搜索"), vec!["w:搜索", "b:搜索"]);
        assert_eq!(token_terms("全文搜"), vec!["t:全文搜"]);
        assert_eq!(token_terms("aaaa"), vec!["t:aaa"]);
        assert_eq!(token_terms("search"), vec!["t:sea", "t:ear", "t:arc", "t:rch"]);
        assert_eq!(token_terms("read_file"), vec!["t:rea", "t:ead", "t:ad_", "t:d_f", "t:_fi", "t:fil", "t:ile"]);
        assert!(token_terms("").is_empty());
    }

    #[test]
    fn every_query_token_key_is_produced_by_matching_doc_text() {
        // Property check: if a token is a substring of a lexeme, its keys are
        // all present in the document terms (for tokens of >= 2 chars).
        let docs = ["Please refactor the cache_prefix layer and add tests", "全文搜索引擎 cache.prefix 工具", "parseHTTPResponse crates/tea-search/src/lib.rs"];
        for doc in docs {
            let terms = terms_of(doc);
            for tok in query_tokens(doc) {
                if tok.chars().count() < 2 {
                    continue;
                }
                let keys = token_terms(&tok);
                if tok.chars().count() == 2 {
                    // 2-char: at least one key (whole word or CJK bigram) must exist.
                    assert!(keys.iter().any(|k| terms.contains(k)), "token {tok:?} keys {keys:?} not in {terms:?}");
                } else {
                    for k in &keys {
                        assert!(terms.contains(k), "token {tok:?} key {k:?} missing from {terms:?}");
                    }
                }
            }
        }
    }
}
