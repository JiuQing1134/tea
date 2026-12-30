//! Shared result aggregation and frame emission for indexed search and
//! [`scan_search`](crate::scan_search).
//!
//! Both engines produce one [`SessionAccum`] per matching session (its
//! matching docs with scores/snippets) and call [`emit_results`], so session
//! aggregation, ordering, batching and `WithinSession` output are identical.

use crate::scoring::cmp_score_desc;
use crate::types::{Field, SearchFrame, SessionHit, Span, WithinHit};
use std::time::Instant;

/// Number of session hits per `SessionHits` frame.
pub(crate) const SESSION_HIT_BATCH: usize = 10;

/// One verified, scored matching doc.
#[derive(Debug, Clone)]
pub(crate) struct DocMatch {
    /// Doc id within the session (`u32` doc index); deterministic tie-breaker.
    pub doc_order: u32,
    pub seq: u64,
    pub field: Field,
    pub kind: String,
    pub score: f32,
    pub snippet: String,
    pub snippet_start: u32,
    pub spans: Vec<Span>,
}

/// All matching docs of one session.
#[derive(Debug, Clone)]
pub(crate) struct SessionAccum {
    pub session_id: String,
    pub title: Option<String>,
    pub updated_at: Option<String>,
    pub docs: Vec<DocMatch>,
}

/// Elapsed milliseconds since `start`.
pub(crate) fn elapsed_ms(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

struct SessionOut {
    hit: SessionHit,
    within: Vec<WithinHit>,
}

/// Session aggregate score: best doc + 0.2 * sum(other doc scores)
/// + 0.1 * min(match_count, 10).
pub(crate) fn session_score(best: f32, other_sum: f32, match_count: usize) -> f32 {
    best + 0.2 * other_sum + 0.1 * (match_count.min(10) as f32)
}

/// Aggregate, sort, truncate and emit all frames:
/// `SessionHits` batches of 10, optional `WithinSession` frames (top sessions
/// by ascending `seq`), and the terminal `Done`.
pub(crate) fn emit_results(
    accums: Vec<SessionAccum>,
    limit: usize,
    include_within: bool,
    truncated_in: bool,
    start: Instant,
    out: &mut dyn FnMut(SearchFrame),
) {
    let mut truncated = truncated_in;
    let mut outs: Vec<SessionOut> = Vec::with_capacity(accums.len());
    for acc in accums {
        if acc.docs.is_empty() {
            continue;
        }
        let mut docs = acc.docs;
        // Best doc: score desc, then seq asc, then doc id asc.
        docs.sort_by(|a, b| cmp_score_desc(a.score, b.score).then(a.seq.cmp(&b.seq)).then(a.doc_order.cmp(&b.doc_order)));
        let (best, rest) = docs.split_first().expect("docs checked non-empty");
        let other_sum: f32 = rest.iter().map(|d| d.score).sum();
        let score = session_score(best.score, other_sum, docs.len());
        let hit = SessionHit {
            session_id: acc.session_id,
            title: acc.title,
            updated_at: acc.updated_at,
            score,
            snippet: best.snippet.clone(),
            snippet_start: best.snippet_start,
            spans: best.spans.clone(),
            best_seq: best.seq,
            match_count: docs.len(),
            kind: best.kind.clone(),
        };
        // Within-session hits are ordered by seq ascending (doc id breaks ties).
        docs.sort_by(|a, b| a.seq.cmp(&b.seq).then(a.doc_order.cmp(&b.doc_order)));
        let within: Vec<WithinHit> = docs
            .iter()
            .map(|d| WithinHit {
                seq: d.seq,
                field: d.field,
                kind: d.kind.clone(),
                snippet: d.snippet.clone(),
                snippet_start: d.snippet_start,
                spans: d.spans.clone(),
                score: d.score,
            })
            .collect();
        outs.push(SessionOut { hit, within });
    }
    // Session order: score desc, updated_at desc (Some > None, newer first),
    // session_id asc.
    outs.sort_by(|a, b| {
        cmp_score_desc(a.hit.score, b.hit.score).then_with(|| b.hit.updated_at.cmp(&a.hit.updated_at)).then_with(|| a.hit.session_id.cmp(&b.hit.session_id))
    });
    let total = outs.len();
    if outs.len() > limit {
        truncated = true;
        outs.truncate(limit);
    }
    for batch in outs.chunks(SESSION_HIT_BATCH) {
        let hits: Vec<SessionHit> = batch.iter().map(|o| o.hit.clone()).collect();
        out(SearchFrame::SessionHits { hits, total_estimate: Some(total) });
    }
    if include_within {
        for o in &outs {
            let mut hits = o.within.clone();
            if hits.len() > limit {
                truncated = true;
                hits.truncate(limit);
            }
            out(SearchFrame::WithinSession { session_id: o.hit.session_id.clone(), hits });
        }
    }
    out(SearchFrame::Done { elapsed_ms: elapsed_ms(start), truncated });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dm(doc_order: u32, seq: u64, score: f32) -> DocMatch {
        DocMatch { doc_order, seq, field: Field::User, kind: "user".into(), score, snippet: format!("s{seq}"), snippet_start: 0, spans: vec![] }
    }

    fn acc(id: &str, updated_at: Option<&str>, docs: Vec<DocMatch>) -> SessionAccum {
        SessionAccum { session_id: id.into(), title: None, updated_at: updated_at.map(str::to_string), docs }
    }

    fn collect(accums: Vec<SessionAccum>, limit: usize, within: bool, truncated: bool) -> Vec<SearchFrame> {
        let mut frames = Vec::new();
        emit_results(accums, limit, within, truncated, Instant::now(), &mut |f| frames.push(f));
        frames
    }

    #[test]
    fn session_score_formula() {
        assert!((session_score(5.0, 0.0, 1) - 5.1).abs() < 1e-5);
        assert!((session_score(5.0, 10.0, 3) - (5.0 + 2.0 + 0.3)).abs() < 1e-5);
        assert!((session_score(5.0, 0.0, 50) - 6.0).abs() < 1e-5, "match count contribution is capped at 10");
    }

    fn hit_ids(frames: &[SearchFrame]) -> Vec<(String, Option<usize>)> {
        let mut out = Vec::new();
        for f in frames {
            if let SearchFrame::SessionHits { hits, total_estimate } = f {
                for h in hits {
                    out.push((h.session_id.clone(), *total_estimate));
                }
            }
        }
        out
    }

    #[test]
    fn batches_sorted_and_within_ordering() {
        // a: docs seq 5/2/9 with scores 4/4/1 -> best doc is seq 2 (tie broken by seq asc).
        let a = acc("ses_a", Some("2026-01-02T00:00:00Z"), vec![dm(0, 5, 4.0), dm(1, 2, 4.0), dm(2, 9, 1.0)]);
        let b = acc("ses_b", Some("2026-01-02T00:00:00Z"), vec![dm(0, 1, 4.0)]);
        let c = acc("ses_c", Some("2026-01-01T00:00:00Z"), vec![dm(0, 1, 4.0)]);
        let mut accums = vec![a, b, c];
        for i in 0..9 {
            accums.push(acc(&format!("ses_z{i}"), None, vec![dm(0, 1, 0.5)]));
        }
        // 12 sessions -> batches of 10 + 2; 12 within frames; 1 done.
        let frames = collect(accums, 50, true, false);
        assert_eq!(frames.len(), 2 + 12 + 1);
        let ids = hit_ids(&frames);
        assert_eq!(ids.len(), 12);
        assert!(ids.iter().all(|(_, total)| *total == Some(12)), "total_estimate on every batch");
        let order: Vec<&str> = ids.iter().map(|(id, _)| id.as_str()).collect();
        // a (5.3) first; b/c (4.1) tie on score, newer updated_at wins; z* last by id.
        assert_eq!(&order[..3], &["ses_a", "ses_b", "ses_c"]);
        assert_eq!(order[3], "ses_z0");
        assert_eq!(order[11], "ses_z8");
        assert!(matches!(&frames[0], SearchFrame::SessionHits { hits, .. } if hits.len() == 10));
        assert!(matches!(&frames[1], SearchFrame::SessionHits { hits, .. } if hits.len() == 2));
        assert!(matches!(&frames[2], SearchFrame::WithinSession { session_id, .. } if session_id == "ses_a"));
        match &frames[0] {
            SearchFrame::SessionHits { hits, .. } => {
                let ha = &hits[0];
                assert_eq!(ha.session_id, "ses_a");
                assert_eq!(ha.best_seq, 2, "tie on score resolves to lower seq");
                assert_eq!(ha.match_count, 3);
                assert_eq!(ha.kind, "user");
                assert_eq!(ha.snippet, "s2");
                assert!((ha.score - 5.3).abs() < 1e-5, "{}", ha.score);
            }
            other => panic!("{other:?}"),
        }
        match &frames[2] {
            SearchFrame::WithinSession { session_id, hits } => {
                assert_eq!(session_id, "ses_a");
                let seqs: Vec<u64> = hits.iter().map(|h| h.seq).collect();
                assert_eq!(seqs, vec![2, 5, 9], "within hits sorted by seq asc");
                assert_eq!(hits[0].score, 4.0);
                assert_eq!(hits[2].score, 1.0);
            }
            other => panic!("{other:?}"),
        }
        match frames.last().unwrap() {
            SearchFrame::Done { truncated, .. } => assert!(!*truncated),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn limit_and_within_truncation_set_flags() {
        let a = acc("ses_a", None, vec![dm(0, 1, 4.0), dm(1, 2, 3.0), dm(2, 3, 2.0)]);
        let b = acc("ses_b", None, vec![dm(0, 1, 1.0)]);
        let c = acc("ses_c", None, vec![dm(0, 1, 1.0)]);
        // limit 2: sessions truncated to a, b; a's within hits also truncated to 2.
        let frames = collect(vec![a.clone(), b, c], 2, true, false);
        let ids = hit_ids(&frames);
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0].0, "ses_a");
        assert_eq!(ids[0].1, Some(3), "total_estimate reports all matching sessions");
        let within: Vec<&SearchFrame> = frames.iter().filter(|f| matches!(f, SearchFrame::WithinSession { .. })).collect();
        assert_eq!(within.len(), 2, "only top sessions get WithinSession");
        assert!(matches!(within[0], SearchFrame::WithinSession { hits, .. } if hits.len() == 2));
        assert!(matches!(frames.last().unwrap(), SearchFrame::Done { truncated: true, .. }));

        // No truncation: within hits for a fit under limit 10.
        let frames = collect(vec![a], 10, true, false);
        let within = frames.iter().find_map(|f| if let SearchFrame::WithinSession { hits, .. } = f { Some(hits.len()) } else { None });
        assert_eq!(within, Some(3));
        assert!(matches!(frames.last().unwrap(), SearchFrame::Done { truncated: false, .. }));
    }

    #[test]
    fn empty_results_emit_only_done() {
        let frames = collect(vec![], 50, true, false);
        assert_eq!(frames.len(), 1);
        assert!(matches!(frames[0], SearchFrame::Done { truncated: false, .. }));
        // Already-truncated input is propagated.
        let frames = collect(vec![], 50, false, true);
        assert!(matches!(frames[0], SearchFrame::Done { truncated: true, .. }));
    }
}
