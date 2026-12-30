//! Exact verification, scoring, snippet selection and highlight spans.
//!
//! The index is only a candidate filter: every candidate doc is re-read from
//! its event log and verified here, so scoring and offsets always work on the
//! real text. The same code path is used by indexed search and by
//! [`scan_search`](crate::scan_search), which keeps both consistent.
//!
//! Doc score:
//!
//! ```text
//! field_weight * (1.0 + coverage)   // coverage is 1.0: docs missing any token are rejected
//! + 3.0  phrase bonus               // all tokens adjacent, separated only by non-alphanumerics
//! + 1.0  whole-word bonus           // every token has an occurrence at a word boundary
//! + 0.5  proximity bonus            // all tokens fit in a span of <= 8 chars
//! + 0.2  recency bonus              // updated_at within the last 7 days
//! ```

use crate::timeutil::parse_rfc3339_secs;
use crate::types::{Field, Span};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Maximum snippet length in chars, including any leading/trailing `…`.
pub const SNIPPET_MAX_CHARS: usize = 240;
/// How many chars of context to keep before the first match.
pub(crate) const SNIPPET_LEAD_CHARS: usize = 60;
/// Recency bonus window (7 days in seconds).
pub(crate) const RECENCY_WINDOW_SECS: i64 = 7 * 86_400;
pub(crate) const PHRASE_BONUS: f32 = 3.0;
pub(crate) const WHOLE_WORD_BONUS: f32 = 1.0;
pub(crate) const PROXIMITY_BONUS: f32 = 0.5;
/// Max span (chars) for the proximity bonus.
pub(crate) const PROXIMITY_MAX_SPAN: u32 = 8;
pub(crate) const RECENCY_BONUS: f32 = 0.2;

/// A verified, scored match of one doc.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DocMatchCore {
    pub score: f32,
    pub snippet: String,
    pub snippet_start: u32,
    pub spans: Vec<Span>,
}

/// Lowercased copy of the text plus, for every lowercase char, the char index
/// of the source char it came from. Needed because `to_lowercase()` can map
/// one char to several (`İ` -> `i` + combining dot), which would otherwise
/// shift offsets.
struct Lowered {
    chars: Vec<char>,
    orig_of: Vec<u32>,
}

fn lowercase_with_offsets(text: &str) -> Lowered {
    let mut chars: Vec<char> = Vec::with_capacity(text.len());
    let mut orig_of: Vec<u32> = Vec::with_capacity(text.len());
    for (i, c) in text.chars().enumerate() {
        for lc in c.to_lowercase() {
            chars.push(lc);
            orig_of.push(i as u32);
        }
    }
    Lowered { chars, orig_of }
}

/// One case-insensitive occurrence: lowercased char end and source char range.
#[derive(Debug, Clone, Copy)]
struct Occ {
    /// End offset in the lowercased char vector (exclusive).
    le: u32,
    /// Start/end offsets in the source char vector (exclusive end).
    os: u32,
    oe: u32,
}

fn find_occurrences(hay: &Lowered, needle: &[char]) -> Vec<Occ> {
    let mut out = Vec::new();
    let n = needle.len();
    let hay_len = hay.chars.len();
    if n == 0 || n > hay_len {
        return out;
    }
    for s in 0..=(hay_len - n) {
        if hay.chars[s..s + n] == *needle {
            let os = hay.orig_of[s];
            let oe = hay.orig_of[s + n - 1] + 1;
            out.push(Occ { le: (s + n) as u32, os, oe });
        }
    }
    out
}

/// All query tokens occur in order with only non-alphanumeric chars between
/// them (at least one, so `cache prefix` never matches `cacheprefix`).
fn has_phrase(hay: &Lowered, token_chars: &[Vec<char>], occs: &[Vec<Occ>]) -> bool {
    let chars = &hay.chars;
    for first in &occs[0] {
        let mut pos = first.le as usize;
        let mut ok = true;
        for tk in token_chars.iter().skip(1) {
            let gap_start = pos;
            while pos < chars.len() && !chars[pos].is_alphanumeric() {
                pos += 1;
            }
            if pos == gap_start || pos + tk.len() > chars.len() || chars[pos..pos + tk.len()] != tk[..] {
                ok = false;
                break;
            }
            pos += tk.len();
        }
        if ok {
            return true;
        }
    }
    false
}

/// True when every token has at least one occurrence whose neighbours on both
/// sides are absent or non-alphanumeric (ASCII word boundary / CJK boundary).
fn has_all_whole_word(occs: &[Vec<Occ>], orig: &[char]) -> bool {
    occs.iter().all(|list| {
        list.iter().any(|o| {
            let before = (o.os as usize).checked_sub(1).and_then(|i| orig.get(i));
            let after = orig.get(o.oe as usize);
            before.is_none_or(|c| !c.is_alphanumeric()) && after.is_none_or(|c| !c.is_alphanumeric())
        })
    })
}

/// Smallest char span covering at least one occurrence of every token
/// (classic smallest-range-over-k-lists; applicable when tokens appear in any
/// order).
fn min_cover_span(occs: &[Vec<Occ>]) -> u32 {
    let k = occs.len();
    let mut events: Vec<(u32, u32, usize)> = Vec::new();
    for (ti, list) in occs.iter().enumerate() {
        for o in list {
            events.push((o.os, o.oe, ti));
        }
    }
    events.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut counts = vec![0usize; k];
    let mut covered = 0usize;
    let mut heap: BinaryHeap<(u32, usize)> = BinaryHeap::new();
    let mut left = 0usize;
    let mut best = u32::MAX;
    for (right, &(_, end, ti)) in events.iter().enumerate() {
        counts[ti] += 1;
        if counts[ti] == 1 {
            covered += 1;
        }
        heap.push((end, right));
        while covered == k {
            while let Some(&(_, idx)) = heap.peek() {
                if idx < left {
                    heap.pop();
                } else {
                    break;
                }
            }
            let max_end = heap.peek().map(|&(e, _)| e).unwrap_or(end);
            // Span runs from the window's leftmost start to its rightmost end.
            best = best.min(max_end - events[left].0);
            let left_ti = events[left].2;
            counts[left_ti] -= 1;
            if counts[left_ti] == 0 {
                covered -= 1;
            }
            left += 1;
        }
    }
    best
}

/// Recency bonus: +0.2 when `updated_at` parses as RFC-3339 and is within the
/// last 7 days relative to `now_secs` (future timestamps also count as fresh).
pub(crate) fn recency_bonus(updated_at: Option<&str>, now_secs: i64) -> f32 {
    let Some(ts) = updated_at.and_then(parse_rfc3339_secs) else { return 0.0 };
    if now_secs.saturating_sub(ts) <= RECENCY_WINDOW_SECS {
        RECENCY_BONUS
    } else {
        0.0
    }
}

/// Build the snippet and highlight spans for a matched doc.
///
/// The window starts `SNIPPET_LEAD_CHARS` before the earliest match (clamped
/// to 0), is at most `SNIPPET_MAX_CHARS` chars including `…` ellipses, and
/// `spans` are relative to the returned snippet string.
fn build_snippet(orig: &[char], occs: &[Vec<Occ>]) -> (String, u32, Vec<Span>) {
    let total = orig.len();
    let mut first_start = u32::MAX;
    for list in occs {
        if let Some(o) = list.first() {
            first_start = first_start.min(o.os);
        }
    }
    let first = (first_start as usize).min(total.saturating_sub(1));
    let (start, end, prefix, suffix) = if total <= SNIPPET_MAX_CHARS {
        (0usize, total, false, false)
    } else {
        let start = first.saturating_sub(SNIPPET_LEAD_CHARS);
        let prefix = start > 0;
        // Try to reserve one char for a trailing ellipsis; if the window
        // reaches the end of the doc, reclaim it and use the full budget.
        let mut end = (start + SNIPPET_MAX_CHARS - usize::from(prefix) - 1).min(total);
        if end >= total {
            end = total;
            (start, end, prefix, false)
        } else {
            (start, end, prefix, true)
        }
    };
    let prefix_chars = usize::from(prefix);
    let mut snippet = String::with_capacity(end - start + 2);
    if prefix {
        snippet.push('…');
    }
    snippet.extend(&orig[start..end]);
    if suffix {
        snippet.push('…');
    }
    let mut spans: Vec<Span> = Vec::new();
    for list in occs {
        for o in list {
            let (os, oe) = (o.os as usize, o.oe as usize);
            if os >= start && oe <= end && oe > os {
                spans.push(Span { start: (os - start + prefix_chars) as u32, end: (oe - start + prefix_chars) as u32 });
            }
        }
    }
    spans.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    spans.dedup();
    (snippet, start as u32, spans)
}

/// Verify `text` against every query token (case-insensitive substring;
/// returns `None` if any token is missing) and compute its score, snippet and
/// spans. `tokens` must be lowercase and non-empty.
pub(crate) fn score_and_snippet(text: &str, tokens: &[String], field: Field, updated_at: Option<&str>, now_secs: i64) -> Option<DocMatchCore> {
    if tokens.is_empty() || text.is_empty() {
        return None;
    }
    let lowered = lowercase_with_offsets(text);
    let token_chars: Vec<Vec<char>> = tokens.iter().map(|t| t.chars().collect()).collect();
    let mut occs: Vec<Vec<Occ>> = Vec::with_capacity(tokens.len());
    for tc in &token_chars {
        let found = find_occurrences(&lowered, tc);
        if found.is_empty() {
            return None;
        }
        occs.push(found);
    }
    let orig: Vec<char> = text.chars().collect();
    // Every token must be present (checked above), so term coverage is 1.0.
    let coverage = 1.0f32;
    let mut score = field.weight() * (1.0 + coverage);
    if tokens.len() >= 2 {
        if has_phrase(&lowered, &token_chars, &occs) {
            score += PHRASE_BONUS;
        }
        if min_cover_span(&occs) <= PROXIMITY_MAX_SPAN {
            score += PROXIMITY_BONUS;
        }
    }
    if has_all_whole_word(&occs, &orig) {
        score += WHOLE_WORD_BONUS;
    }
    score += recency_bonus(updated_at, now_secs);
    let (snippet, snippet_start, spans) = build_snippet(&orig, &occs);
    Some(DocMatchCore { score, snippet, snippet_start, spans })
}

/// Deterministic descending score comparison (no NaNs are produced).
pub(crate) fn cmp_score_desc(a: f32, b: f32) -> Ordering {
    b.total_cmp(&a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(q: &str) -> Vec<String> {
        q.split_whitespace().map(|s| s.to_lowercase()).collect()
    }

    const OLD: &str = "2000-01-01T00:00:00Z";
    const NOW: i64 = 1_800_000_000;

    #[test]
    fn rejects_docs_missing_any_token() {
        assert!(score_and_snippet("cache only", &toks("cache prefix"), Field::User, None, NOW).is_none());
        assert!(score_and_snippet("CACHE PREFIX", &toks("cache prefix"), Field::User, None, NOW).is_some());
        assert!(score_and_snippet("", &toks("cache"), Field::User, None, NOW).is_none());
        assert!(score_and_snippet("cache", &[], Field::User, None, NOW).is_none());
    }

    #[test]
    fn phrase_scores_higher_than_scattered() {
        let phrase = score_and_snippet("cache prefix logic", &toks("cache prefix"), Field::Assistant, Some(OLD), NOW).unwrap();
        let scattered = score_and_snippet("cache is the prefix", &toks("cache prefix"), Field::Assistant, Some(OLD), NOW).unwrap();
        // 1.0 * 2 + whole-word 1.0 + phrase 3.0 vs + whole-word 1.0 (and proximity 0.5? span "cache ... prefix" is 18 chars)
        assert!((phrase.score - (2.0 + 1.0 + 3.0)).abs() < 1e-5, "{}", phrase.score);
        assert!((scattered.score - (2.0 + 1.0)).abs() < 1e-5, "{}", scattered.score);
        assert!(phrase.score > scattered.score);
    }

    #[test]
    fn whole_word_and_proximity_bonuses() {
        let gap = score_and_snippet("abcde", &toks("abc"), Field::Assistant, Some(OLD), NOW).unwrap();
        let bounded = score_and_snippet("abc def", &toks("abc"), Field::Assistant, Some(OLD), NOW).unwrap();
        assert_eq!(gap.score, 2.0, "substring inside a word gets no whole-word bonus");
        assert_eq!(bounded.score, 3.0);
        // Reversed order: no phrase bonus, but both tokens fit in a <= 8 char span.
        let near_reversed = score_and_snippet("xyz abc", &toks("abc xyz"), Field::Assistant, Some(OLD), NOW).unwrap();
        assert_eq!(near_reversed.score, 2.0 + 1.0 + 0.5);
        // Far apart: whole-word only.
        let far_reversed = score_and_snippet("xyz something abc", &toks("abc xyz"), Field::Assistant, Some(OLD), NOW).unwrap();
        assert_eq!(far_reversed.score, 2.0 + 1.0);
        // Adjacent in order: phrase + whole-word + proximity.
        let phrase_near = score_and_snippet("abc xyz", &toks("abc xyz"), Field::Assistant, Some(OLD), NOW).unwrap();
        assert_eq!(phrase_near.score, 2.0 + 1.0 + 3.0 + 0.5);
        // Phrase words must be separated by non-alphanumerics, not fused.
        let fused = score_and_snippet("abcxyz", &toks("abc xyz"), Field::Assistant, Some(OLD), NOW).unwrap();
        assert_eq!(fused.score, 2.0 + 0.5);
    }

    #[test]
    fn cjk_whole_word_requires_alnum_neighbours() {
        // "搜索" inside "全文搜索" has CJK neighbours -> no whole-word bonus.
        let inside = score_and_snippet("全文搜索工具", &toks("搜索"), Field::Assistant, Some(OLD), NOW).unwrap();
        assert_eq!(inside.score, 2.0);
        let spaced = score_and_snippet("全文 搜索 工具", &toks("搜索"), Field::Assistant, Some(OLD), NOW).unwrap();
        assert_eq!(spaced.score, 3.0);
    }

    #[test]
    fn recency_bonus_uses_updated_at() {
        assert_eq!(recency_bonus(Some("2026-12-29T00:00:00Z"), 1_798_502_400), 0.2);
        assert_eq!(recency_bonus(Some("2026-12-01T00:00:00Z"), 1_798_502_400), 0.0);
        assert_eq!(recency_bonus(None, NOW), 0.0);
        assert_eq!(recency_bonus(Some("not a date"), NOW), 0.0);
        let recent = score_and_snippet("cache", &toks("cache"), Field::User, Some("2026-12-29T00:00:00Z"), 1_798_502_400).unwrap();
        let old = score_and_snippet("cache", &toks("cache"), Field::User, Some(OLD), NOW).unwrap();
        assert!((recent.score - old.score - 0.2).abs() < 1e-5);
    }

    #[test]
    fn field_weights_drive_score() {
        let s = |f| score_and_snippet("cache rules", &toks("cache"), f, Some(OLD), NOW).unwrap().score;
        assert_eq!(s(Field::Title), 3.0 * 2.0 + 1.0);
        assert_eq!(s(Field::User), 1.5 * 2.0 + 1.0);
        assert_eq!(s(Field::Assistant), 1.0 * 2.0 + 1.0);
        assert_eq!(s(Field::ToolName), 1.0 * 2.0 + 1.0);
        assert_eq!(s(Field::ToolArgs), 0.5 * 2.0 + 1.0);
        assert!((s(Field::Thinking) - (0.4 * 2.0 + 1.0)).abs() < 1e-5);
    }

    #[test]
    fn snippet_and_spans_use_char_offsets_with_cjk() {
        let mut text = "前".repeat(300);
        text.push_str("这是全文搜索工具，搜索很快。");
        text.push_str(&"后".repeat(400));
        let core = score_and_snippet(&text, &toks("搜索"), Field::Assistant, Some(OLD), NOW).unwrap();
        // First match is at original char 300 + 4 ("这是全文" is 4 chars).
        let first = 304usize;
        assert_eq!(core.snippet_start as usize, first - SNIPPET_LEAD_CHARS);
        let chars: Vec<char> = text.chars().collect();
        assert_eq!(core.snippet_start, first as u32 - 60);
        assert!(core.snippet.starts_with('…'));
        assert!(core.snippet.ends_with('…'));
        assert!(core.snippet.chars().count() <= SNIPPET_MAX_CHARS);
        let snip_chars: Vec<char> = core.snippet.chars().collect();
        // Reconstruct the window from snippet chars (skip leading ellipsis).
        for span in &core.spans {
            let got: String = snip_chars[span.start as usize..span.end as usize].iter().collect();
            assert_eq!(got, "搜索", "span {span:?} must cover a token in the snippet");
        }
        // Every "搜索" occurrence inside the window is covered: twice here.
        assert_eq!(core.spans.len(), 2, "{:?}", core.spans);
        // Verify first span aligns with the window mapping in the doc.
        let s0 = &core.spans[0];
        let doc_start = core.snippet_start as usize + (s0.start as usize - 1);
        let doc_end = core.snippet_start as usize + (s0.end as usize - 1);
        let from_doc: String = chars[doc_start..doc_end].iter().collect();
        assert_eq!(from_doc, "搜索");
        assert_eq!(doc_start, first);
    }

    #[test]
    fn short_docs_are_not_clipped() {
        let core = score_and_snippet("缓存 cache", &toks("cache"), Field::User, Some(OLD), NOW).unwrap();
        assert_eq!(core.snippet, "缓存 cache");
        assert_eq!(core.snippet_start, 0);
        assert_eq!(core.spans, vec![Span { start: 3, end: 8 }]);
        // Unicode case folding with offset mapping: "İSTANBUL" finds "stan".
        let folded = score_and_snippet("İSTANBUL", &toks("stan"), Field::User, Some(OLD), NOW).unwrap();
        assert_eq!(folded.spans.len(), 1);
        let chars: Vec<char> = folded.snippet.chars().collect();
        let got: String = chars[folded.spans[0].start as usize..folded.spans[0].end as usize].iter().collect();
        assert_eq!(got, "STAN");
    }

    #[test]
    fn overlapping_and_repeated_tokens_span_correctly() {
        let core = score_and_snippet("aaa bbb aaa", &toks("aaa bbb"), Field::User, Some(OLD), NOW).unwrap();
        // occurrences: aaa@0, aaa@8, bbb@4 -> spans sorted by start
        assert_eq!(core.spans, vec![Span { start: 0, end: 3 }, Span { start: 4, end: 7 }, Span { start: 8, end: 11 }]);
        let dup = score_and_snippet("x cache cache", &toks("cache cache"), Field::User, Some(OLD), NOW).unwrap();
        assert_eq!(dup.spans, vec![Span { start: 2, end: 7 }, Span { start: 8, end: 13 }]);
    }

    #[test]
    fn min_cover_span_picks_closest_occurrences() {
        let hay = lowercase_with_offsets("alpha beta gamma beta alpha");
        let o1 = find_occurrences(&hay, &"alpha".chars().collect::<Vec<_>>());
        let o2 = find_occurrences(&hay, &"beta".chars().collect::<Vec<_>>());
        // closest "beta alpha" = 16..27? "beta"@16..20, "alpha"@22..27 -> span 11; "alpha beta"@0..10 -> span 10
        assert_eq!(min_cover_span(&[o1, o2]), 10);
        // Single token: span is its own length.
        let o3 = find_occurrences(&hay, &"gamma".chars().collect::<Vec<_>>());
        assert_eq!(min_cover_span(&[o3]), 5);
    }

    /// INV-B-35: snippets and spans use char offsets into the document text
    /// (never byte or UTF-16 offsets), stay within the snippet bounds, and
    /// survive Unicode lowercase expansions (`İ`) without mis-aligned spans.
    mod inv_b35_props {
        use super::*;
        use proptest::prelude::*;

        fn prop_cfg() -> ProptestConfig {
            ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
        }

        fn doc_text() -> impl Strategy<Value = String> {
            prop::collection::vec(
                prop_oneof![
                    Just('a'), Just('b'), Just('A'), Just('B'), Just(' '), Just('\n'),
                    Just('.'), Just('İ'), Just('中'), Just('😀'),
                ],
                0..160,
            )
            .prop_map(|v| v.into_iter().collect())
        }

        proptest! {
            #![proptest_config(prop_cfg())]

            #[test]
            fn prop_inv_b35_snippet_and_spans_are_char_bounded(text in doc_text(), token in prop_oneof![Just("a"), Just("ab"), Just("b"), Just("i"), Just("中"), Just("😀"), Just("a b"), Just("A")]) {
                let tokens: Vec<String> = token.split_whitespace().map(|s| s.to_lowercase()).collect();
                let res = score_and_snippet(&text, &tokens, Field::User, None, 0);
                let lowered = text.to_lowercase();
                let all_present = tokens.iter().all(|t| lowered.contains(t.as_str()));
                prop_assert_eq!(res.is_some(), all_present, "text={:?} token={:?}", text, token);
                if let Some(m) = res {
                    let snippet_chars: Vec<char> = m.snippet.chars().collect();
                    prop_assert!(snippet_chars.len() <= SNIPPET_MAX_CHARS, "snippet too long: {}", snippet_chars.len());
                    // Reconstruct the snippet body from the document using char offsets.
                    let prefix = usize::from(snippet_chars.first() == Some(&'…'));
                    let suffix = usize::from(snippet_chars.len() > prefix && snippet_chars.last() == Some(&'…'));
                    let body: String = snippet_chars[prefix..snippet_chars.len() - suffix].iter().collect();
                    let orig: Vec<char> = text.chars().collect();
                    let start = m.snippet_start as usize;
                    let end = start + body.chars().count();
                    prop_assert!(end <= orig.len());
                    let slice: String = orig[start..end].iter().collect();
                    prop_assert_eq!(&body, &slice, "snippet must be the document slice at snippet_start");
                    // Spans are sorted, deduped, non-empty and inside the snippet body.
                    let mut prev_start = 0u32;
                    for (i, sp) in m.spans.iter().enumerate() {
                        prop_assert!(sp.start < sp.end, "empty span {:?}", sp);
                        prop_assert!(sp.end as usize <= snippet_chars.len() - suffix, "span past snippet body: {:?}", sp);
                        prop_assert!(sp.start as usize >= prefix, "span before snippet body: {:?}", sp);
                        if i > 0 {
                            prop_assert!(m.spans[i - 1].start <= sp.start, "spans must be sorted");
                        }
                        prev_start = sp.start;
                        // The spanned text lowercases to a prefix of some token
                        // (or equals it; `İ` lowercases to `i` + combining dot).
                        let seg: String = snippet_chars[sp.start as usize..sp.end as usize].iter().collect();
                        let seg_lower = seg.to_lowercase();
                        prop_assert!(
                            tokens.iter().any(|t| seg_lower == *t || seg_lower.starts_with(t.as_str()) || t.starts_with(&seg_lower)),
                            "span {:?} text {:?} does not match tokens {:?}", sp, seg, tokens
                        );
                    }
                    let _ = prev_start;
                    prop_assert!(m.score.is_finite());
                }
            }
        }
    }
}
