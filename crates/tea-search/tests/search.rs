//! End-to-end tests for the public `tea-search` API: index build, incremental
//! sync, ranking, CJK bigram/trigram queries, snippets/spans, eviction,
//! manifest recovery, streaming frames and the scan fallback.

use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use tea_protocol::Event;
use tea_search::{
    default_index_dir, extract_docs, query_tokens, scan_search, text_terms, token_terms, Field, SearchFrame, SearchRequest, SessionHit, SessionSearch,
    SessionSource, Span, WithinHit, SNIPPET_MAX_CHARS,
};

// ---------------------------------------------------------------------------
// Fixture + helpers
// ---------------------------------------------------------------------------

struct Fx {
    root: PathBuf,
}

impl Fx {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let root = std::env::temp_dir().join(format!("tea_search_it_{name}_{}_{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Fx { root }
    }

    fn index_dir(&self) -> PathBuf {
        self.root.join("index")
    }

    fn events_path(&self, sid: &str) -> PathBuf {
        self.root.join("sessions").join(sid).join("events.jsonl")
    }

    fn write_session(&self, sid: &str, lines: &[String]) -> SessionSource {
        let mut body = lines.join("\n");
        body.push('\n');
        self.write_raw(sid, &body)
    }

    fn write_raw(&self, sid: &str, body: &str) -> SessionSource {
        let path = self.events_path(sid);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        SessionSource { session_id: sid.to_string(), events_path: path }
    }

    fn append_lines(&self, src: &SessionSource, lines: &[String]) {
        let mut body = lines.join("\n");
        body.push('\n');
        self.append_raw(src, &body);
    }

    fn append_raw(&self, src: &SessionSource, text: &str) {
        let mut f = OpenOptions::new().append(true).open(&src.events_path).unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    fn open(&self) -> SessionSearch {
        SessionSearch::open(self.index_dir()).unwrap()
    }

    fn manifest(&self) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(self.index_dir().join("manifest.json")).unwrap()).unwrap()
    }

    fn write_manifest(&self, value: &serde_json::Value) {
        fs::write(self.index_dir().join("manifest.json"), serde_json::to_vec_pretty(value).unwrap()).unwrap();
    }
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn ev(session: &str, seq: u64, kind: &str, data: serde_json::Value) -> String {
    serde_json::to_string(&Event {
        v: 1,
        id: format!("evt_{session}_{seq}"),
        seq,
        ts: "2026-06-01T00:00:00Z".to_string(),
        session_id: session.to_string(),
        parent_id: None,
        kind: kind.to_string(),
        data,
    })
    .unwrap()
}

fn user(session: &str, seq: u64, text: &str) -> String {
    ev(session, seq, "message/user", json!({"content": text}))
}

fn assistant_text(session: &str, seq: u64, text: &str) -> String {
    ev(session, seq, "message/assistant", json!({"blocks": [{"type": "text", "text": text}]}))
}

fn run(engine: &SessionSearch, req: &SearchRequest, sessions: &[SessionSource]) -> Vec<SearchFrame> {
    engine.search_blocking(req, sessions).unwrap()
}

fn run_scan(req: &SearchRequest, sessions: &[SessionSource]) -> Vec<SearchFrame> {
    let mut frames = Vec::new();
    scan_search(sessions, req, &mut |f| frames.push(f)).unwrap();
    frames
}

fn session_hits(frames: &[SearchFrame]) -> Vec<SessionHit> {
    let mut out = Vec::new();
    for f in frames {
        if let SearchFrame::SessionHits { hits, .. } = f {
            out.extend(hits.iter().cloned());
        }
    }
    out
}

fn within_for(frames: &[SearchFrame], sid: &str) -> Vec<WithinHit> {
    let mut out = Vec::new();
    for f in frames {
        if let SearchFrame::WithinSession { session_id, hits } = f {
            if session_id == sid {
                out.extend(hits.iter().cloned());
            }
        }
    }
    out
}

fn done(frames: &[SearchFrame]) -> (u64, bool) {
    match frames.last() {
        Some(SearchFrame::Done { elapsed_ms, truncated }) => (*elapsed_ms, *truncated),
        other => panic!("last frame must be Done, got {other:?}"),
    }
}

fn spans_text(snippet: &str, spans: &[Span]) -> Vec<String> {
    let chars: Vec<char> = snippet.chars().collect();
    spans.iter().map(|s| chars[s.start as usize..s.end as usize].iter().collect()).collect()
}

fn approx(a: f32, b: f32) {
    assert!((a - b).abs() < 1e-3, "expected {b}, got {a}");
}

// ---------------------------------------------------------------------------
// 1. Index build + search: English, CJK bigram, CJK trigram, multi-token AND
// ---------------------------------------------------------------------------

fn build_multilingual_fixture(fx: &Fx) -> (SessionSource, SessionSource) {
    let en = fx.write_session(
        "ses_en",
        &[
            ev("ses_en", 1, "session/created", json!({"cwd": "/w"})),
            user("ses_en", 2, "Please refactor the cache layer and add tests"),
            ev(
                "ses_en",
                3,
                "message/assistant",
                json!({"blocks": [
                    {"type": "reasoning", "text": "thinking about cache keys"},
                    {"type": "text", "text": "I will update the cache prefix logic and run cargo test."},
                    {"type": "tool_call", "id": "c1", "name": "shell", "arguments": {"command": "cargo test cache"}}
                ]}),
            ),
            // Covered by the assistant tool_call above -> must not be indexed twice.
            ev("ses_en", 4, "tool/call", json!({"call_id": "c1", "name": "shell", "args": {"command": "cargo test cache"}})),
            assistant_text("ses_en", 5, "Checking golang service"),
        ],
    );
    let zh = fx.write_session(
        "ses_zh",
        &[
            ev("ses_zh", 1, "session/created", json!({"cwd": "/w"})),
            user("ses_zh", 2, "请帮我重构全文搜索模块，提升搜索速度"),
            assistant_text("ses_zh", 3, "好的，我会优化搜索引擎的缓存层。"),
        ],
    );
    (en, zh)
}

#[test]
fn indexed_search_english_cjk_bigram_trigram_and_and_semantics() {
    let fx = Fx::new("basic");
    let (en, zh) = build_multilingual_fixture(&fx);
    let sessions = vec![en, zh];
    let engine = fx.open();
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!(stats.sessions_scanned, 2);
    assert_eq!(stats.sessions_rebuilt, 2);
    assert_eq!(stats.sessions_updated, 0);
    assert!(stats.docs_total >= 9, "{stats:?}");
    assert!(stats.bytes_written > 0);

    // English word.
    let mut req = SearchRequest::new("golang");
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].session_id, "ses_en");
    assert_eq!(hits[0].kind, "assistant");
    assert_eq!(hits[0].best_seq, 5);
    assert_eq!(hits[0].match_count, 1);
    assert_eq!(hits[0].title.as_deref(), Some("Please refactor the cache layer and add tests"));
    assert!(hits[0].updated_at.is_some());
    assert!(hits[0].snippet.contains("golang"));
    assert_eq!(spans_text(&hits[0].snippet, &hits[0].spans), vec!["golang"]);
    let within = within_for(&frames, "ses_en");
    assert_eq!(within.len(), 1);
    assert_eq!((within[0].seq, within[0].field, within[0].kind.as_str()), (5, Field::Assistant, "assistant"));

    // Case-insensitive; match_count spans title + user + thinking + assistant + tool args.
    let frames = run(&engine, &SearchRequest::new("CACHE"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, "ses_en");
    assert_eq!(hits[0].match_count, 5, "title, user, thinking, assistant, tool args: {:?}", hits[0]);
    assert_eq!(hits[0].kind, "title");
    assert_eq!(hits[0].best_seq, 2);
    // Title doc (weight 3.0) wins: 3.0*2 + whole-word 1.0 + recency 0.2 = 7.2.
    approx(hits[0].score, 7.2 + 0.2 * (4.2 + 3.2 + 2.0 + 2.2) + 0.1 * 5.0);
    assert_eq!(spans_text(&hits[0].snippet, &hits[0].spans), vec!["cache"]);

    // Multi-token AND: only the assistant message has both "cache" and "prefix".
    let mut req = SearchRequest::new("cache prefix");
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].session_id, "ses_en");
    assert_eq!(hits[0].match_count, 1);
    assert_eq!(hits[0].best_seq, 3);
    assert_eq!(hits[0].kind, "assistant");
    approx(hits[0].score, 6.2 + 0.1);
    assert!(hits[0].snippet.contains("cache prefix"));
    assert_eq!(spans_text(&hits[0].snippet, &hits[0].spans), vec!["cache", "prefix"]);
    let within = within_for(&frames, "ses_en");
    assert_eq!(within.len(), 1);
    assert_eq!(within[0].field, Field::Assistant);
    assert!(within[0].snippet.contains("cache prefix"));

    // AND semantics: a token present in no doc kills the match.
    let frames = run(&engine, &SearchRequest::new("cache zzznotfound"), &sessions);
    assert!(session_hits(&frames).is_empty());
    assert_eq!(done(&frames), (done(&frames).0, false));
    assert!(frames.iter().all(|f| matches!(f, SearchFrame::Done { .. })), "no-match emits Done only");

    // 2-char CJK query via char bigram (no whole-word term exists inside the sentence).
    let mut req = SearchRequest::new("搜索");
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].session_id, "ses_zh");
    assert_eq!(hits[0].match_count, 3, "title, user, assistant all contain 搜索");
    assert_eq!(hits[0].kind, "title");
    assert_eq!(hits[0].best_seq, 2);
    approx(hits[0].score, 6.2 + 0.2 * (3.2 + 2.2) + 0.3);
    assert_eq!(spans_text(&hits[0].snippet, &hits[0].spans), vec!["搜索", "搜索"]);
    let within = within_for(&frames, "ses_zh");
    assert_eq!(within.iter().map(|h| (h.seq, h.field)).collect::<Vec<_>>(), vec![(2, Field::Title), (2, Field::User), (3, Field::Assistant)]);
    // Title + user are the same sentence ("搜索" occurs twice); the assistant has one occurrence.
    assert_eq!(spans_text(&within[0].snippet, &within[0].spans), vec!["搜索", "搜索"]);
    assert_eq!(spans_text(&within[1].snippet, &within[1].spans), vec!["搜索", "搜索"]);
    assert_eq!(spans_text(&within[2].snippet, &within[2].spans), vec!["搜索"]);

    // 4-char CJK query via trigrams: only "搜索引擎" was written as one phrase.
    let mut req = SearchRequest::new("搜索引擎");
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].session_id, "ses_zh");
    assert_eq!(hits[0].match_count, 1);
    assert_eq!(hits[0].kind, "assistant");
    assert_eq!(hits[0].best_seq, 3);
    assert!(hits[0].snippet.contains("搜索引擎"));
    assert_eq!(spans_text(&hits[0].snippet, &hits[0].spans), vec!["搜索引擎"]);

    // 4-char CJK query "全文搜索" matches title + user only.
    let frames = run(&engine, &SearchRequest::new("全文搜索"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, "ses_zh");
    assert_eq!(hits[0].match_count, 2);
    assert_eq!(hits[0].kind, "title");

    // 3-char CJK substring crossing word boundary inside the sentence.
    let frames = run(&engine, &SearchRequest::new("文搜索"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, "ses_zh");
    assert_eq!(hits[0].match_count, 2);

    // ASCII substring of >= 3 chars matches inside identifiers / longer words.
    let frames = run(&engine, &SearchRequest::new("cargo"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].match_count, 2, "assistant text + tool args");
}

// ---------------------------------------------------------------------------
// 2. Ranking: phrase > scattered, title weight > user weight
// ---------------------------------------------------------------------------

#[test]
fn ranking_phrase_over_scattered_and_title_over_user() {
    let fx = Fx::new("ranking");
    let phrase = fx.write_session("ses_phrase", &[user("ses_phrase", 1, "cache prefix layer"), assistant_text("ses_phrase", 2, "the cache prefix is set")]);
    let scattered = fx.write_session(
        "ses_scattered",
        &[user("ses_scattered", 1, "cache scattered words prefix"), assistant_text("ses_scattered", 2, "cache scattered words prefix")],
    );
    let sessions = vec![phrase, scattered];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();

    let mut req = SearchRequest::new("cache prefix");
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].session_id, "ses_phrase");
    assert_eq!(hits[1].session_id, "ses_scattered");
    assert!(hits[0].score > hits[1].score);

    let wp = within_for(&frames, "ses_phrase");
    assert_eq!(wp.iter().map(|h| (h.seq, h.field)).collect::<Vec<_>>(), vec![(1, Field::Title), (1, Field::User), (2, Field::Assistant)]);
    let title = &wp[0];
    let user_hit = &wp[1];
    let asst = &wp[2];
    approx(title.score, 3.0 * 2.0 + 3.0 + 1.0 + 0.2);
    approx(user_hit.score, 1.5 * 2.0 + 3.0 + 1.0 + 0.2);
    approx(asst.score, 1.0 * 2.0 + 3.0 + 1.0 + 0.2);
    assert!(title.score > user_hit.score, "title weight beats user weight");
    assert!(user_hit.score > asst.score, "title > assistant for the same phrase");
    assert_eq!(spans_text(&title.snippet, &title.spans), vec!["cache", "prefix"]);
    assert_eq!(spans_text(&asst.snippet, &asst.spans), vec!["cache", "prefix"]);

    // Best doc of the session is the title doc; within hits are sorted by seq asc.
    assert_eq!(hits[0].kind, "title");
    assert_eq!(hits[0].best_seq, 1);
    assert_eq!(hits[0].match_count, 3);
    approx(hits[0].score, title.score + 0.2 * (user_hit.score + asst.score) + 0.1 * 3.0);

    // Isolate assistant docs: phrase assistant beats scattered assistant.
    let mut req = SearchRequest::new("cache prefix");
    req.fields = Some(vec![Field::Assistant]);
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits[0].session_id, "ses_phrase");
    assert_eq!(hits[1].session_id, "ses_scattered");
    let wp = within_for(&frames, "ses_phrase");
    let ws = within_for(&frames, "ses_scattered");
    approx(wp[0].score, 6.2);
    approx(ws[0].score, 3.2);
    assert!(wp[0].score > ws[0].score);
    assert_eq!(hits[1].best_seq, 2);
}

// ---------------------------------------------------------------------------
// 3. Snippet + span char offsets with CJK and clipping
// ---------------------------------------------------------------------------

#[test]
fn snippet_and_spans_use_char_offsets_with_cjk() {
    let fx = Fx::new("snippet_cjk");
    let mut body = "前".repeat(300);
    body.push_str("这是全文搜索工具，搜索很快。");
    body.push_str(&"后".repeat(400));
    let src = fx.write_session("ses_cjk", &[user("ses_cjk", 1, &body)]);
    let sessions = vec![src];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();

    let mut req = SearchRequest::new("搜索");
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    // Only the User doc matches ("搜索" is at char 304 and 309); title is 80 '前'.
    assert_eq!(hit.match_count, 1);
    assert_eq!(hit.kind, "user");
    assert_eq!(hit.best_seq, 1);
    assert_eq!(hit.snippet_start, 304 - 60);
    let snip_chars: Vec<char> = hit.snippet.chars().collect();
    assert_eq!(snip_chars.len(), SNIPPET_MAX_CHARS);
    assert_eq!(snip_chars[0], '…');
    assert_eq!(*snip_chars.last().unwrap(), '…');
    assert_eq!(hit.spans.len(), 2, "{:?}", hit.spans);
    assert_eq!(spans_text(&hit.snippet, &hit.spans), vec!["搜索", "搜索"]);
    // Span offsets are relative to the snippet (including the leading ellipsis).
    assert_eq!(hit.spans[0], Span { start: 61, end: 63 });
    assert_eq!(hit.spans[1], Span { start: 66, end: 68 });
    // Mapping a span back to the doc via snippet_start gives the real match.
    let doc_chars: Vec<char> = body.chars().collect();
    let doc_start = hit.snippet_start as usize + (hit.spans[0].start as usize - 1);
    assert_eq!(doc_start, 304);
    let from_doc: String = doc_chars[doc_start..doc_start + 2].iter().collect();
    assert_eq!(from_doc, "搜索");
    // The snippet content equals the doc window [start, start + 238).
    let window: String = doc_chars[hit.snippet_start as usize..hit.snippet_start as usize + 238].iter().collect();
    let inner: String = snip_chars[1..snip_chars.len() - 1].iter().collect();
    assert_eq!(inner, window);

    // Within hit carries the same snippet/span offsets.
    let within = within_for(&frames, "ses_cjk");
    assert_eq!(within.len(), 1);
    assert_eq!(within[0].snippet_start, hit.snippet_start);
    assert_eq!(within[0].spans, hit.spans);
    assert_eq!(within[0].snippet, hit.snippet);
}

#[test]
fn snippet_clips_long_ascii_docs_with_ellipses() {
    let fx = Fx::new("snippet_ascii");
    let long_start = format!("{} needle-in-the-middle {}", "x".repeat(500), "y".repeat(600));
    let src = fx.write_session("ses_long", &[user("ses_long", 1, &long_start)]);
    let sessions = vec![src];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();
    let frames = run(&engine, &SearchRequest::new("needle-in-the-middle"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    assert_eq!(hit.snippet_start, 501 - 60, "first match starts after 500 x's and a space");
    assert!(hit.snippet.starts_with('…') && hit.snippet.ends_with('…'));
    assert!(hit.snippet.chars().count() <= SNIPPET_MAX_CHARS);
    assert_eq!(hit.snippet.chars().count(), SNIPPET_MAX_CHARS);
    assert_eq!(spans_text(&hit.snippet, &hit.spans), vec!["needle-in-the-middle"]);
    assert_eq!(hit.spans[0].start, 61);
    assert_eq!(hit.spans[0].end, 61 + "needle-in-the-middle".chars().count() as u32);
}

// ---------------------------------------------------------------------------
// 4. Incremental append, skip, auto-sync on search
// ---------------------------------------------------------------------------

#[test]
fn incremental_sync_append_skip_and_search_autosync() {
    let fx = Fx::new("incremental");
    let src = fx.write_session("ses_inc", &[user("ses_inc", 1, "alpha first message"), assistant_text("ses_inc", 2, "beta second message")]);
    let sessions = vec![src.clone()];
    let engine = fx.open();

    let stats = engine.sync(&sessions).unwrap();
    assert_eq!((stats.sessions_scanned, stats.sessions_updated, stats.sessions_rebuilt, stats.sessions_removed), (1, 0, 1, 0));
    let size1 = fs::metadata(&src.events_path).unwrap().len();
    let m = fx.manifest();
    let entry = &m["sessions"]["ses_inc"];
    assert_eq!(entry["cursor"].as_u64(), Some(size1));
    assert_eq!(entry["size"].as_u64(), Some(size1));
    assert_eq!(entry["docs"].as_u64(), Some(3), "title + user + assistant");
    assert_eq!(entry["title"].as_str(), Some("alpha first message"));
    assert_eq!(entry["path"].as_str(), Some(src.events_path.to_string_lossy().as_ref()));
    let docs1 = entry["docs"].as_u64().unwrap();

    // Unchanged -> skip, nothing written.
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!((stats.sessions_scanned, stats.sessions_updated, stats.sessions_rebuilt, stats.sessions_removed), (1, 0, 0, 0));
    assert_eq!(stats.bytes_written, 0);

    // Append one event. Searching before an explicit sync auto-syncs stale sessions.
    fx.append_lines(&src, &[user("ses_inc", 3, "gamma third needle")]);
    let frames = run(&engine, &SearchRequest::new("gamma"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1, "search must auto-sync stale sessions: {frames:?}");
    assert_eq!(hits[0].best_seq, 3);
    assert_eq!(hits[0].kind, "user");
    let size2 = fs::metadata(&src.events_path).unwrap().len();
    let m = fx.manifest();
    let entry = &m["sessions"]["ses_inc"];
    assert_eq!(entry["cursor"].as_u64(), Some(size2), "cursor continued after the old offset");
    assert_eq!(entry["docs"].as_u64(), Some(docs1 + 1));
    assert_eq!(entry["title"].as_str(), Some("alpha first message"), "title unchanged by later batches");

    // Old docs remain searchable; the synthetic title doc was not duplicated.
    let frames = run(&engine, &SearchRequest::new("alpha"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].match_count, 2, "title + user only, got {:?}", hits[0]);

    // Explicit incremental sync after another append reports updated=1, rebuilt=0.
    fx.append_lines(&src, &[assistant_text("ses_inc", 4, "delta fourth needle")]);
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!((stats.sessions_scanned, stats.sessions_updated, stats.sessions_rebuilt), (1, 1, 0));
    assert!(stats.bytes_written > 0);
    assert_eq!(stats.docs_total, (docs1 + 2) as usize);
    let m = fx.manifest();
    assert_eq!(m["sessions"]["ses_inc"]["docs"].as_u64(), Some(docs1 + 2));
    assert_eq!(m["sessions"]["ses_inc"]["last_seq"].as_u64(), Some(4));

    // Search sees both appended docs.
    let frames = run(&engine, &SearchRequest::new("needle"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].match_count, 2, "gamma + delta docs");
    let mut req = SearchRequest::new("needle");
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let within = within_for(&frames, "ses_inc");
    assert_eq!(within.iter().map(|h| (h.seq, h.field)).collect::<Vec<_>>(), vec![(3, Field::User), (4, Field::Assistant)]);
}

#[test]
fn incremental_tool_calls_match_rebuild_across_sync_boundaries_and_reopen() {
    let fx = Fx::new("split_call");
    let sid = "ses_call";
    let assistant = ev(
        sid,
        1,
        "message/assistant",
        json!({"blocks": [
            {"type":"tool_call","id":"a","name":"read","arguments":{"path":"first"}},
            {"type":"tool_call","id":"b","name":"read","arguments":{"path":"second"}}
        ]}),
    );
    let src = fx.write_session(sid, &[assistant]);
    let sessions = std::slice::from_ref(&src);
    assert_eq!(fx.open().sync(sessions).unwrap().docs_total, 2);
    for (seq, id, path) in [(2, "a", "first"), (3, "b", "second")] {
        fx.append_lines(&src, &[ev(sid, seq, "tool/call", json!({"call_id":id,"name":"read","args":{"path":path}}))]);
        let stats = fx.open().sync(sessions).unwrap();
        assert_eq!((stats.sessions_updated, stats.sessions_rebuilt, stats.docs_total), (1, 0, 2));
    }
    // A later standalone legacy call can reuse an id without being suppressed.
    fx.append_lines(&src, &[ev(sid, 4, "turn/ended", json!({})), ev(sid, 5, "tool/call", json!({"call_id":"a","name":"read","args":{"path":"third"}}))]);
    let engine = fx.open();
    let clean = SessionSearch::open(fx.root.join("clean")).unwrap();
    assert_eq!(engine.sync(sessions).unwrap().docs_total, clean.sync(sessions).unwrap().docs_total);
    for query in ["first", "second", "third"] {
        assert_eq!(session_hits(&run(&engine, &SearchRequest::new(query), sessions))[0].match_count, 1);
    }
}

#[test]
fn valid_unterminated_event_is_searchable_before_and_after_newline() {
    let fx = Fx::new("unterminated");
    let src = fx.write_raw("ses_tail", &user("ses_tail", 1, "茶叶"));
    let sessions = std::slice::from_ref(&src);
    let engine = fx.open();
    engine.sync(sessions).unwrap();
    assert_eq!(fx.manifest()["sessions"]["ses_tail"]["cursor"], 0);
    for query in ["茶", "茶叶"] {
        let req = SearchRequest::new(query);
        let scan = session_hits(&run_scan(&req, sessions));
        assert_eq!(scan.len(), 1);
        assert_eq!(session_hits(&run(&engine, &req, sessions)), scan);
    }
    fx.append_raw(&src, "\n");
    assert_eq!(engine.sync(sessions).unwrap().docs_total, 2);
    assert_eq!(session_hits(&run(&engine, &SearchRequest::new("茶"), sessions))[0].match_count, 2);
}

#[test]
fn same_size_log_replacement_with_new_mtime_rebuilds_index() {
    let fx = Fx::new("same_size");
    let src = fx.write_session("ses_restore", &[user("ses_restore", 1, "apple")]);
    let sessions = std::slice::from_ref(&src);
    let before = fs::metadata(&src.events_path).unwrap();
    let engine = fx.open();
    engine.sync(sessions).unwrap();
    fx.write_session("ses_restore", &[user("ses_restore", 1, "lemon")]);
    let file = OpenOptions::new().write(true).open(&src.events_path).unwrap();
    file.set_modified(before.modified().unwrap() + std::time::Duration::from_secs(5)).unwrap();
    assert_eq!(file.metadata().unwrap().len(), before.len());
    drop(file);
    assert_eq!(engine.sync(sessions).unwrap().sessions_rebuilt, 1);
    let reopened = fx.open();
    assert_eq!(session_hits(&run(&reopened, &SearchRequest::new("lemon"), sessions)).len(), 1);
    assert!(session_hits(&run(&reopened, &SearchRequest::new("apple"), sessions)).is_empty());
}

// ---------------------------------------------------------------------------
// 5. File truncated / replaced -> rebuild
// ---------------------------------------------------------------------------

#[test]
fn shrunk_or_moved_event_log_triggers_rebuild() {
    let fx = Fx::new("rebuild");
    let src = fx.write_session(
        "ses_rebuild",
        &[user("ses_rebuild", 1, "old content alpha alpha alpha"), assistant_text("ses_rebuild", 2, "old content beta beta beta")],
    );
    let sessions = vec![src.clone()];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();
    assert_eq!(session_hits(&run(&engine, &SearchRequest::new("alpha"), &sessions)).len(), 1);

    // Shrink the event log below the old cursor.
    let old_cursor = fs::metadata(&src.events_path).unwrap().len();
    let short = fx.write_session("ses_rebuild", &[user("ses_rebuild", 1, "fresh omega")]);
    assert!(fs::metadata(&short.events_path).unwrap().len() < old_cursor);
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!((stats.sessions_rebuilt, stats.sessions_updated, stats.sessions_removed), (1, 0, 0));
    assert!(session_hits(&run(&engine, &SearchRequest::new("omega"), &sessions)).len() == 1);
    assert!(session_hits(&run(&engine, &SearchRequest::new("alpha"), &sessions)).is_empty(), "old docs must be gone after rebuild");
    assert_eq!(fx.manifest()["sessions"]["ses_rebuild"]["docs"].as_u64(), Some(2), "title + user");
    let frames = run(&engine, &SearchRequest::new("omega"), &sessions);
    assert!(!frames.iter().any(|f| matches!(f, SearchFrame::WithinSession { .. })));

    // Same session id but a different event path -> rebuild from the new path.
    let moved_path = fx.root.join("moved").join("ses_rebuild").join("events.jsonl");
    fs::create_dir_all(moved_path.parent().unwrap()).unwrap();
    let moved_src = SessionSource { session_id: "ses_rebuild".into(), events_path: moved_path.clone() };
    fs::write(&moved_path, format!("{}\n", user("ses_rebuild", 1, "moved zeta"))).unwrap();
    let stats = engine.sync(std::slice::from_ref(&moved_src)).unwrap();
    assert_eq!((stats.sessions_rebuilt, stats.sessions_updated), (1, 0));
    assert_eq!(fx.manifest()["sessions"]["ses_rebuild"]["path"].as_str(), Some(moved_path.to_string_lossy().as_ref()));
    assert!(session_hits(&run(&engine, &SearchRequest::new("zeta"), std::slice::from_ref(&moved_src))).len() == 1);
    assert!(session_hits(&run(&engine, &SearchRequest::new("omega"), std::slice::from_ref(&moved_src))).is_empty());
}

// ---------------------------------------------------------------------------
// 6. Missing files, eviction, vanished cleanup
// ---------------------------------------------------------------------------

#[test]
fn missing_file_evicts_and_explicit_evict_removes_session() {
    let fx = Fx::new("evict");
    let a = fx.write_session("ses_a", &[user("ses_a", 1, "needle alpha")]);
    let b = fx.write_session("ses_b", &[user("ses_b", 1, "needle beta")]);
    let c = fx.write_session("ses_c", &[user("ses_c", 1, "needle gamma")]);
    let sessions = vec![a.clone(), b.clone(), c.clone()];
    let engine = fx.open();
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!(stats.docs_total, 6);

    // Delete ses_a's event log: sync evicts it.
    fs::remove_file(&a.events_path).unwrap();
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!(stats.sessions_scanned, 3);
    assert_eq!(stats.sessions_removed, 1);
    assert_eq!(stats.docs_total, 4);
    let m = fx.manifest();
    assert!(m["sessions"].get("ses_a").is_none());
    assert!(m["sessions"].get("ses_b").is_some());
    let seg_files: Vec<String> = fs::read_dir(fx.index_dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(seg_files.iter().filter(|n| n.starts_with("seg-")).count(), 2, "{seg_files:?}");
    let frames = run(&engine, &SearchRequest::new("needle"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.iter().map(|h| h.session_id.as_str()).collect::<Vec<_>>().len(), 2);
    assert!(hits.iter().all(|h| h.session_id != "ses_a"));

    // Explicit evict removes ses_b (segment file + manifest entry).
    engine.evict("ses_b").unwrap();
    let m = fx.manifest();
    assert!(m["sessions"].get("ses_b").is_none());
    let seg_files: Vec<String> = fs::read_dir(fx.index_dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(seg_files.iter().filter(|n| n.starts_with("seg-")).count(), 1, "{seg_files:?}");
    // Searching the remaining session list (without the still-existing ses_b
    // source) returns only ses_c; passing ses_b again would re-index it.
    let hits = session_hits(&run(&engine, &SearchRequest::new("needle"), std::slice::from_ref(&c)));
    assert_eq!(hits.iter().map(|h| h.session_id.as_str()).collect::<Vec<_>>(), vec!["ses_c"]);

    // Evicting an unknown id is a no-op.
    engine.evict("ses_does_not_exist").unwrap();

    // evict() also cleans manifest entries whose event log vanished.
    fs::remove_file(&c.events_path).unwrap();
    engine.evict("ses_does_not_exist").unwrap();
    let m = fx.manifest();
    assert!(m["sessions"].as_object().unwrap().is_empty(), "vanished session cleaned: {m}");
    let seg_files: Vec<String> = fs::read_dir(fx.index_dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(seg_files.iter().filter(|n| n.starts_with("seg-")).count(), 0, "{seg_files:?}");
}

// ---------------------------------------------------------------------------
// 7. Malformed lines + torn trailing line
// ---------------------------------------------------------------------------

#[test]
fn malformed_lines_skipped_and_torn_trailing_line_left_at_cursor() {
    let fx = Fx::new("malformed");
    let good1 = user("ses_m", 1, "complete message one");
    let good2 = user("ses_m", 2, "complete message two");
    let torn_head =
        r#"{"v":1,"id":"evt_torn","seq":9,"ts":"2026-06-01T00:00:00Z","session_id":"ses_m","parent_id":null,"type":"message/user","data":{"content":"torn ta"#;
    let body = format!("{good1}\nnot json at all\n{good2}\n{torn_head}");
    let src = fx.write_raw("ses_m", &body);
    let sessions = vec![src.clone()];
    let engine = fx.open();

    let stats = engine.sync(&sessions).unwrap();
    assert_eq!(stats.sessions_rebuilt, 1);
    let expected_cursor = (good1.len() + 1 + "not json at all".len() + 1 + good2.len() + 1) as u64;
    let entry = &fx.manifest()["sessions"]["ses_m"];
    assert_eq!(entry["cursor"].as_u64(), Some(expected_cursor), "cursor stops before the torn trailing line");
    assert_eq!(entry["size"].as_u64(), Some(body.len() as u64));
    assert_eq!(entry["last_seq"].as_u64(), Some(2), "malformed line and torn line are not events");

    for q in ["one", "two"] {
        let hits = session_hits(&run(&engine, &SearchRequest::new(q), &sessions));
        assert_eq!(hits.len(), 1, "query {q}");
    }
    assert!(session_hits(&run(&engine, &SearchRequest::new("torn"), &sessions)).is_empty());
    // Repeated sync/search with the same torn tail is stable (no error, no duplicates).
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!((stats.sessions_updated, stats.sessions_rebuilt, stats.bytes_written), (0, 0, 0));
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!(stats.sessions_updated, 0);

    // Completing the torn line lets the next sync consume it from the old cursor.
    let tail = r#"il message healed needle"}}"#;
    fx.append_raw(&src, &format!("{tail}\n"));
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!((stats.sessions_updated, stats.sessions_rebuilt), (1, 0));
    assert_eq!(fx.manifest()["sessions"]["ses_m"]["cursor"].as_u64(), Some(fs::metadata(&src.events_path).unwrap().len()));
    let frames = run(&engine, &SearchRequest::new("healed"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].best_seq, 9);
    assert_eq!(hits[0].kind, "user");
    // Earlier docs still searchable.
    assert_eq!(session_hits(&run(&engine, &SearchRequest::new("one"), &sessions)).len(), 1);
    // The healed line is now a normal event and matches its full content.
    let edited = session_hits(&run(&engine, &SearchRequest::new("torn tail"), &sessions));
    assert_eq!(edited.len(), 1);
    assert_eq!(edited[0].best_seq, 9);
}

#[test]
fn incomplete_first_line_keeps_cursor_at_zero_until_newline_arrives() {
    let fx = Fx::new("firstline");
    let line = user("ses_partial", 1, "eventually visible");
    let head = &line[..line.len() - 2];
    let src = fx.write_raw("ses_partial", head);
    let sessions = vec![src.clone()];
    let engine = fx.open();

    let stats = engine.sync(&sessions).unwrap();
    assert_eq!(stats.sessions_rebuilt, 1);
    let entry = &fx.manifest()["sessions"]["ses_partial"];
    assert_eq!(entry["cursor"].as_u64(), Some(0));
    assert_eq!(entry["docs"].as_u64(), Some(0));
    assert!(session_hits(&run(&engine, &SearchRequest::new("visible"), &sessions)).is_empty());

    // Complete the line: incremental append from cursor 0 picks it up.
    let rest = format!("{}\n", &line[line.len() - 2..]);
    fx.append_raw(&src, &rest);
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!((stats.sessions_updated, stats.sessions_rebuilt), (1, 0));
    let hits = session_hits(&run(&engine, &SearchRequest::new("visible"), &sessions));
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].best_seq, 1);
    assert_eq!(fx.manifest()["sessions"]["ses_partial"]["docs"].as_u64(), Some(2), "title + user");
}

// ---------------------------------------------------------------------------
// 8. Manifest corruption recovery
// ---------------------------------------------------------------------------

#[test]
fn corrupt_manifest_is_rebuilt_on_sync_or_search() {
    let fx = Fx::new("corrupt");
    let src = fx.write_session("ses_c", &[user("ses_c", 1, "recoverable needle content")]);
    let sessions = vec![src];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();
    assert_eq!(session_hits(&run(&engine, &SearchRequest::new("needle"), &sessions)).len(), 1);
    let expected_version = fx.manifest()["version"].as_u64();

    // Corrupt manifest: open treats it as empty, search auto-syncs & rebuilds.
    fs::write(fx.index_dir().join("manifest.json"), b"{ this is not json").unwrap();
    let engine = fx.open();
    let frames = run(&engine, &SearchRequest::new("recoverable"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1, "search recovered from corrupt manifest: {frames:?}");
    assert!(fx.manifest()["sessions"]["ses_c"].is_object());

    // Wrong schema version is also treated as empty and rebuilt on explicit sync.
    fx.write_manifest(&json!({"version": 999, "sessions": {}}));
    let engine = fx.open();
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!(stats.sessions_rebuilt, 1);
    assert_eq!(fx.manifest()["version"].as_u64(), expected_version);
    assert_eq!(session_hits(&run(&engine, &SearchRequest::new("needle"), &sessions)).len(), 1);

    // Missing manifest entirely behaves the same.
    fs::remove_file(fx.index_dir().join("manifest.json")).unwrap();
    let engine = fx.open();
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!(stats.sessions_rebuilt, 1);
}

// ---------------------------------------------------------------------------
// 9. Empty query -> Done only
// ---------------------------------------------------------------------------

#[test]
fn empty_or_punctuation_only_query_emits_done_only() {
    let fx = Fx::new("empty");
    let src = fx.write_session("ses_e", &[user("ses_e", 1, "some content")]);
    let sessions = vec![src];
    let engine = fx.open();
    for q in ["", "   ", "…，。！ ? ---", "!!\t\n"] {
        let frames = run(&engine, &SearchRequest::new(q), &sessions);
        assert_eq!(frames.len(), 1, "query {q:?}: {frames:?}");
        match &frames[0] {
            SearchFrame::Done { truncated, .. } => assert!(!*truncated),
            other => panic!("expected Done, got {other:?}"),
        }
        // Scan path must behave identically.
        let frames = run_scan(&SearchRequest::new(q), &sessions);
        assert_eq!(frames.len(), 1, "scan query {q:?}: {frames:?}");
        assert!(matches!(&frames[0], SearchFrame::Done { truncated: false, .. }));
    }
}

// ---------------------------------------------------------------------------
// 10. scan_search parity with indexed search
// ---------------------------------------------------------------------------

/// (session_id, within (seq, field), score, snippet, snippet_start, spans)
type CompactHit = (String, Vec<(u64, String)>, f32, String, u32, Vec<Span>);

fn compact_frames(frames: &[SearchFrame]) -> Vec<CompactHit> {
    let mut hits = session_hits(frames);
    let mut out = Vec::new();
    for h in hits.drain(..) {
        let within: Vec<(u64, String)> = within_for(frames, &h.session_id).iter().map(|w| (w.seq, w.field.as_str().to_string())).collect();
        out.push((h.session_id, within, h.score, h.snippet, h.snippet_start, h.spans));
    }
    out
}

#[test]
fn scan_search_equals_indexed_search_for_simple_queries() {
    let fx = Fx::new("parity");
    let (en, zh) = build_multilingual_fixture(&fx);
    let extra = fx.write_session(
        "ses_misc",
        &[
            user("ses_misc", 1, "Refactor the parser and fix camelCase handling in read_file_utils"),
            assistant_text("ses_misc", 2, "Updated readFileUtils and the 缓存 layer; see tea-search/README."),
            ev(
                "ses_misc",
                3,
                "message/assistant",
                json!({"blocks": [{"type": "tool_call", "id": "t1", "name": "shell", "arguments": {"command": "cargo test --offline"}}]}),
            ),
        ],
    );
    let sessions = vec![en, zh, extra];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();

    let queries = [
        "cache",
        "cache prefix",
        "golang",
        "go",
        "搜索",
        "搜索引擎",
        "全文搜索",
        "cargo",
        "read_file_utils",
        "camelCase",
        "tool",
        "缓存",
        "refactor cache",
        "cargo test reading",
    ];
    for q in queries {
        let mut req = SearchRequest::new(q);
        req.include_within = true;
        let indexed = run(&engine, &req, &sessions);
        let scanned = run_scan(&req, &sessions);
        assert_eq!(compact_frames(&indexed).len(), compact_frames(&scanned).len(), "session count differs for {q:?}");
        let a = compact_frames(&indexed);
        let b = compact_frames(&scanned);
        assert_eq!(a.len(), b.len(), "query {q:?}");
        for (x, y) in a.iter().zip(b.iter()) {
            assert_eq!(x.0, y.0, "session order differs for {q:?}");
            assert_eq!(x.1, y.1, "within hits differ for {q:?}");
            approx(x.2, y.2);
            assert_eq!(x.3, y.3, "snippet differs for {q:?}");
            assert_eq!((x.4, &x.5), (y.4, &y.5), "snippet_start/spans differ for {q:?}");
        }
        assert_eq!(done(&indexed).1, done(&scanned).1, "truncated differs for {q:?}");
        assert!(indexed.iter().all(|f| !matches!(f, SearchFrame::Done { .. }) || f == indexed.last().unwrap()));
    }

    // Filters apply identically in both engines.
    let mut req = SearchRequest::new("cache");
    req.fields = Some(vec![Field::Title, Field::User]);
    req.session_filter = Some("ses_en".into());
    let indexed = compact_frames(&run(&engine, &req, &sessions));
    let scanned = compact_frames(&run_scan(&req, &sessions));
    assert_eq!(indexed.len(), 1);
    assert_eq!(indexed.len(), scanned.len());
    assert_eq!(indexed[0].0, scanned[0].0);
    assert_eq!(indexed[0].1, scanned[0].1);
    assert_eq!(indexed[0].3, scanned[0].3);

    // Scan works on sessions that were never indexed at all.
    let fresh = fx.write_session("ses_never_indexed", &[user("ses_never_indexed", 1, "cache not yet indexed")]);
    let st = vec![fresh];
    let frames = run_scan(&SearchRequest::new("cache"), &st);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, "ses_never_indexed");
}

// ---------------------------------------------------------------------------
// 11. Single-char tokens -> scan fallback (unigram)
// ---------------------------------------------------------------------------

#[test]
fn single_char_tokens_fall_back_to_scan() {
    let fx = Fx::new("unigram");
    let a = fx.write_session("ses_u1", &[user("ses_u1", 1, "alpha beta gamma")]);
    let b = fx.write_session("ses_u2", &[user("ses_u2", 1, "delta epsilon")]);
    let sessions = vec![a, b];
    let engine = fx.open(); // deliberately never synced: single-char search must still work

    let frames = run(&engine, &SearchRequest::new("a"), &sessions);
    let hits = session_hits(&frames);
    // "a" occurs in both sessions (alpha, gamma, delta).
    assert_eq!(hits.len(), 2, "{hits:?}");
    for h in &hits {
        assert!(!h.spans.is_empty());
        let chars: Vec<char> = h.snippet.chars().collect();
        for sp in &h.spans {
            assert_eq!(chars[sp.start as usize..sp.end as usize].iter().collect::<String>(), "a");
        }
    }

    // Mixed query with a 1-char token: whole request goes through scan (AND).
    let frames = run(&engine, &SearchRequest::new("a delta"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.iter().map(|h| h.session_id.as_str()).collect::<Vec<_>>(), vec!["ses_u2"]);

    // Single CJK char.
    let zh = fx.write_session("ses_z", &[user("ses_z", 1, "全文搜索工具")]);
    let zh_sessions = vec![zh];
    let frames = run(&engine, &SearchRequest::new("搜"), &zh_sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(spans_text(&hits[0].snippet, &hits[0].spans), vec!["搜"]);
    // The auto-fallback didn't leave an index entry behind (nothing was synced).
    assert!(!fx.index_dir().join("manifest.json").exists());
}

// ---------------------------------------------------------------------------
// 12. Batching, limit, within ordering, total_estimate, ordering tie-breaks
// ---------------------------------------------------------------------------

#[test]
fn batches_of_ten_limit_total_estimate_and_within_truncation() {
    let fx = Fx::new("batches");
    let mut sessions = Vec::new();
    for i in 0..25 {
        let sid = format!("ses_b{i:02}");
        sessions.push(fx.write_session(&sid, &[user(&sid, 1, &format!("common needle session number {i}"))]));
    }
    let engine = fx.open();
    engine.sync(&sessions).unwrap();

    let mut req = SearchRequest::new("needle");
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let batch_sizes: Vec<usize> = frames
        .iter()
        .filter_map(|f| match f {
            SearchFrame::SessionHits { hits, total_estimate } => {
                assert_eq!(*total_estimate, Some(25));
                Some(hits.len())
            }
            _ => None,
        })
        .collect();
    assert_eq!(batch_sizes, vec![10, 10, 5]);
    let within_count = frames.iter().filter(|f| matches!(f, SearchFrame::WithinSession { .. })).count();
    assert_eq!(within_count, 25);
    assert!(!done(&frames).1);
    // Done is last.
    assert!(matches!(frames.last().unwrap(), SearchFrame::Done { .. }));

    // limit 12: 12 hits in batches 10 + 2, total_estimate still 25, truncated.
    let mut req = SearchRequest::new("needle");
    req.limit = 12;
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let batch_sizes: Vec<usize> = frames
        .iter()
        .filter_map(|f| match f {
            SearchFrame::SessionHits { hits, total_estimate } => {
                assert_eq!(*total_estimate, Some(25));
                Some(hits.len())
            }
            _ => None,
        })
        .collect();
    assert_eq!(batch_sizes, vec![10, 2]);
    assert_eq!(frames.iter().filter(|f| matches!(f, SearchFrame::WithinSession { .. })).count(), 12);
    assert!(done(&frames).1);

    // limit 0 clamps to 1; huge limit clamps to 500 (25 sessions still fit).
    let req = SearchRequest { limit: 0, ..SearchRequest::new("needle") };
    let frames = run(&engine, &req, &sessions);
    assert_eq!(session_hits(&frames).len(), 1);
    assert!(done(&frames).1);
    let req = SearchRequest { limit: 9999, ..SearchRequest::new("needle") };
    let frames = run(&engine, &req, &sessions);
    assert_eq!(session_hits(&frames).len(), 25);
    assert!(!done(&frames).1);

    // One session with five matching docs, limit 2: session fits, within is cut to 2.
    let fx2 = Fx::new("within_limit");
    let big = fx2.write_session(
        "ses_many",
        &[
            user("ses_many", 1, "needle one"),
            assistant_text("ses_many", 2, "needle two"),
            user("ses_many", 3, "needle three"),
            assistant_text("ses_many", 4, "needle four"),
            user("ses_many", 5, "needle five"),
        ],
    );
    let sv = vec![big];
    let engine = fx2.open();
    engine.sync(&sv).unwrap();
    let mut req = SearchRequest::new("needle");
    req.limit = 2;
    req.include_within = true;
    let frames = run(&engine, &req, &sv);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].match_count, 6, "title + 5 messages");
    let within = within_for(&frames, "ses_many");
    assert_eq!(within.len(), 2);
    assert_eq!(within.iter().map(|h| h.seq).collect::<Vec<_>>(), vec![1, 1]);
    assert!(done(&frames).1, "within truncation sets truncated");
    // Without truncation, within hits are ordered by seq asc.
    let mut req = SearchRequest::new("needle");
    req.include_within = true;
    let frames = run(&engine, &req, &sv);
    let within = within_for(&frames, "ses_many");
    let seqs: Vec<u64> = within.iter().map(|h| h.seq).collect();
    assert_eq!(seqs, vec![1, 1, 2, 3, 4, 5]);
    assert_eq!(within[0].field, Field::Title);
    assert_eq!(within[1].field, Field::User);
}

#[test]
fn session_tiebreaks_use_updated_at_then_session_id_and_recency_bonus() {
    let fx = Fx::new("tiebreak");
    let mk = |sid: &str| fx.write_session(sid, &[user(sid, 1, "identical common needle")]);
    let a = mk("ses_a");
    let b = mk("ses_b");
    let c = mk("ses_c");
    let sessions = vec![a, b, c];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();

    // Rewrite updated_at in the manifest (file stat unchanged -> no resync).
    // Future timestamps all get the recency bonus; newest updated_at first.
    let mut m = fx.manifest();
    m["sessions"]["ses_a"]["updated_at"] = json!("2999-01-01T00:00:00Z");
    m["sessions"]["ses_b"]["updated_at"] = json!("2999-01-03T00:00:00Z");
    m["sessions"]["ses_c"]["updated_at"] = json!("2999-01-02T00:00:00Z");
    fx.write_manifest(&m);
    let engine = fx.open();
    let frames = run(&engine, &SearchRequest::new("needle"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.iter().map(|h| h.session_id.as_str()).collect::<Vec<_>>(), vec!["ses_b", "ses_c", "ses_a"], "updated_at desc tie-break");
    approx(hits[0].score, hits[1].score);
    approx(hits[1].score, hits[2].score);
    assert_eq!(hits[0].updated_at.as_deref(), Some("2999-01-03T00:00:00Z"));

    // Equal updated_at -> session_id ascending.
    let mut m = fx.manifest();
    for sid in ["ses_a", "ses_b", "ses_c"] {
        m["sessions"][sid]["updated_at"] = json!("2999-01-01T00:00:00Z");
    }
    fx.write_manifest(&m);
    let engine = fx.open();
    let hits = session_hits(&run(&engine, &SearchRequest::new("needle"), &sessions));
    assert_eq!(hits.iter().map(|h| h.session_id.as_str()).collect::<Vec<_>>(), vec!["ses_a", "ses_b", "ses_c"], "equal updated_at -> session_id asc");

    // Reset to uniform timestamps to check the id tie-break.
    let mut m = fx.manifest();
    for sid in ["ses_a", "ses_b", "ses_c"] {
        m["sessions"][sid]["updated_at"] = json!("2999-01-01T00:00:00Z");
    }
    fx.write_manifest(&m);
    let engine = fx.open();
    let hits = session_hits(&run(&engine, &SearchRequest::new("needle"), &sessions));
    assert_eq!(hits.iter().map(|h| h.session_id.as_str()).collect::<Vec<_>>(), vec!["ses_a", "ses_b", "ses_c"], "fully equal -> session_id asc");

    // Recency: an old updated_at loses the +0.2 bonus on every doc of the
    // session (title + user = best 0.2, other 0.2 * 0.2) and ranks behind fresh ones.
    let mut m = fx.manifest();
    m["sessions"]["ses_a"]["updated_at"] = json!("2000-01-01T00:00:00Z");
    fx.write_manifest(&m);
    let engine = fx.open();
    let hits = session_hits(&run(&engine, &SearchRequest::new("needle"), &sessions));
    assert_eq!(hits.iter().map(|h| h.session_id.as_str()).collect::<Vec<_>>(), vec!["ses_b", "ses_c", "ses_a"]);
    // Fresh session: title 3.0*2+1.0+0.2 = 7.2 (best), user 1.5*2+1.0+0.2 = 4.2 -> 7.2 + 0.2*4.2 + 0.1*2 = 8.24.
    approx(hits[0].score, 8.24);
    // Old session: title 7.0, user 4.0 -> 7.0 + 0.8 + 0.2 = 8.0.
    approx(hits[2].score, 8.0);
    approx(hits[0].score - hits[2].score, 0.24);
}

// ---------------------------------------------------------------------------
// 13. Field and session filters
// ---------------------------------------------------------------------------

#[test]
fn fields_and_session_filter_restrict_docs_and_sessions() {
    let fx = Fx::new("filters");
    let a = fx.write_session(
        "ses_a",
        &[
            user("ses_a", 1, "needle in user text"),
            ev(
                "ses_a",
                2,
                "message/assistant",
                json!({"blocks": [
                    {"type": "reasoning", "text": "needle in thinking"},
                    {"type": "text", "text": "needle in assistant"},
                    {"type": "tool_call", "id": "c1", "name": "needle_tool", "arguments": {"q": "needle in args"}}
                ]}),
            ),
        ],
    );
    let b = fx.write_session("ses_b", &[user("ses_b", 1, "needle in other session")]);
    let sessions = vec![a, b];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();

    // All fields: title(seq1), user(seq1), assistant(seq2), thinking(seq2), tool_name(seq2), tool_args(seq2).
    let mut req = SearchRequest::new("needle");
    req.session_filter = Some("ses_a".into());
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].match_count, 6, "{:?}", hits[0]);
    let within = within_for(&frames, "ses_a");
    assert_eq!(
        within.iter().map(|h| (h.seq, h.field)).collect::<Vec<_>>(),
        vec![(1, Field::Title), (1, Field::User), (2, Field::Assistant), (2, Field::Thinking), (2, Field::ToolName), (2, Field::ToolArgs)]
    );

    // Single field: Thinking only.
    let mut req = SearchRequest::new("needle");
    req.fields = Some(vec![Field::Thinking]);
    let frames = run(&engine, &req, &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, "ses_a");
    assert_eq!(hits[0].kind, "thinking");
    assert_eq!(hits[0].match_count, 1);
    assert_eq!(hits[0].best_seq, 2);

    // Two fields: ToolName + ToolArgs only.
    let mut req = SearchRequest::new("needle");
    req.fields = Some(vec![Field::ToolName, Field::ToolArgs]);
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let within = within_for(&frames, "ses_a");
    assert_eq!(within.iter().map(|h| h.field).collect::<Vec<_>>(), vec![Field::ToolName, Field::ToolArgs]);

    // session_filter picks only ses_b.
    let mut req = SearchRequest::new("needle");
    req.session_filter = Some("ses_b".into());
    let frames = run(&engine, &req, &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.iter().map(|h| h.session_id.as_str()).collect::<Vec<_>>(), vec!["ses_b"]);
    assert_eq!(hits[0].match_count, 2, "title + user");

    // Empty fields list matches nothing but still terminates with Done.
    let mut req = SearchRequest::new("needle");
    req.fields = Some(vec![]);
    let frames = run(&engine, &req, &sessions);
    assert!(session_hits(&frames).is_empty());
    assert_eq!(frames.len(), 1);
    assert!(matches!(frames[0], SearchFrame::Done { truncated: false, .. }));

    // Unknown session_filter -> no hits.
    let mut req = SearchRequest::new("needle");
    req.session_filter = Some("ses_missing".into());
    let frames = run(&engine, &req, &sessions);
    assert!(session_hits(&frames).is_empty());
    assert!(matches!(frames.last().unwrap(), SearchFrame::Done { .. }));

    // Scan path honours the same filters.
    let mut req = SearchRequest::new("needle");
    req.fields = Some(vec![Field::Thinking]);
    let scanned = session_hits(&run_scan(&req, &sessions));
    assert_eq!(scanned.iter().map(|h| h.session_id.as_str()).collect::<Vec<_>>(), vec!["ses_a"]);
    assert_eq!(scanned[0].kind, "thinking");
}

// ---------------------------------------------------------------------------
// 14. Titles: explicit events win, incremental title updates, 80 char cap
// ---------------------------------------------------------------------------

#[test]
fn explicit_title_events_win_and_incremental_title_changes_rebuild() {
    let fx = Fx::new("titles");
    let long = format!("  first   message\n\nabout   caching {}", "z".repeat(120));
    let src = fx.write_session("ses_t", &[ev("ses_t", 1, "session/created", json!({"cwd": "/w"})), user("ses_t", 2, &long)]);
    let sessions = vec![src.clone()];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();
    let m = fx.manifest();
    let expected_title: String = format!("first message about caching {}", "z".repeat(120)).chars().take(80).collect();
    assert_eq!(m["sessions"]["ses_t"]["title"].as_str(), Some(expected_title.as_str()));
    let hits = session_hits(&run(&engine, &SearchRequest::new("caching"), &sessions));
    assert_eq!(hits[0].title.as_deref(), Some(expected_title.as_str()));
    assert_eq!(hits[0].kind, "title");
    assert_eq!(hits[0].match_count, 2, "title + user");

    // A later assistant message must not add another synthetic title doc.
    fx.append_lines(&src, &[assistant_text("ses_t", 3, "caching reply")]);
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!((stats.sessions_updated, stats.sessions_rebuilt), (1, 0));
    let frames = run(&engine, &SearchRequest::new("caching"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits[0].match_count, 3, "title + user + assistant (4 would mean the title was duplicated): {hits:?}");

    // An explicit session/titled event replaces the title; session rebuilds so
    // exactly one Title doc exists.
    fx.append_lines(&src, &[ev("ses_t", 4, "session/titled", json!({"title": "  Cache\n Tuning  "}))]);
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!(stats.sessions_rebuilt, 1);
    assert_eq!(fx.manifest()["sessions"]["ses_t"]["title"].as_str(), Some("Cache Tuning"));
    let frames = run(&engine, &SearchRequest::new("tuning"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].kind, "title");
    assert_eq!(hits[0].best_seq, 4);
    assert_eq!(hits[0].match_count, 1);
    assert_eq!(hits[0].title.as_deref(), Some("Cache Tuning"));
    // The synthetic old title is gone; "caching" now matches user + assistant only.
    let frames = run(&engine, &SearchRequest::new("caching"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits[0].match_count, 2, "user + assistant only: {:?}", hits[0]);
    // "first" (only in the old synthetic title and the user message) matches the user doc only.
    let frames = run(&engine, &SearchRequest::new("first"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits[0].match_count, 1);
    assert_eq!(hits[0].kind, "user");
}

#[test]
fn session_created_title_is_preferred_over_first_user_message() {
    let fx = Fx::new("created_title");
    let src = fx.write_session(
        "ses_ct",
        &[ev("ses_ct", 1, "session/created", json!({"cwd": "/w", "title": "Created  Title"})), user("ses_ct", 2, "user message body")],
    );
    let sessions = vec![src];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();
    assert_eq!(fx.manifest()["sessions"]["ses_ct"]["title"].as_str(), Some("Created Title"));
    let hits = session_hits(&run(&engine, &SearchRequest::new("created"), &sessions));
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].kind, "title");
    assert_eq!(hits[0].best_seq, 1);
    let hits = session_hits(&run(&engine, &SearchRequest::new("created"), &sessions));
    assert_eq!(hits[0].title.as_deref(), Some("Created Title"));
    // Scan path derives the same title.
    let scanned = session_hits(&run_scan(&SearchRequest::new("created"), &sessions));
    assert_eq!(scanned[0].title.as_deref(), Some("Created Title"));
}

// ---------------------------------------------------------------------------
// 15. Tool call dedupe / tool fields
// ---------------------------------------------------------------------------

#[test]
fn assistant_tool_calls_are_indexed_once_and_uncovered_tool_calls_are_indexed() {
    let fx = Fx::new("tools");
    let src = fx.write_session(
        "ses_tools",
        &[
            ev(
                "ses_tools",
                1,
                "message/assistant",
                json!({"blocks": [{"type": "tool_call", "id": "c1", "name": "shell", "arguments": {"command": "cargo test cache"}}]}),
            ),
            ev("ses_tools", 2, "tool/call", json!({"call_id": "c1", "name": "shell", "args": {"command": "cargo test cache"}})),
            ev("ses_tools", 3, "tool/call", json!({"call_id": "c2", "name": "read", "args": {"path": "src/cache.rs"}})),
        ],
    );
    let sessions = vec![src];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();

    // "shell" is the ToolName of seq1 only (seq2 covered by assistant block).
    let frames = run(&engine, &SearchRequest::new("shell"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].match_count, 1, "covered tool/call must not duplicate the tool name: {:?}", hits[0]);

    // "command" appears only in seq1's arguments.
    let frames = run(&engine, &SearchRequest::new("command"), &sessions);
    assert_eq!(session_hits(&frames)[0].match_count, 1);

    // Uncovered tool/call c2 is indexed: name + args.
    let frames = run(&engine, &SearchRequest::new("read"), &sessions);
    assert_eq!(session_hits(&frames)[0].match_count, 1);
    let frames = run(&engine, &SearchRequest::new("cache.rs"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].match_count, 1);
    assert_eq!(hits[0].kind, "tool");

    let mut req = SearchRequest::new("cargo");
    req.fields = Some(vec![Field::ToolArgs]);
    req.include_within = true;
    let frames = run(&engine, &req, &sessions);
    let within = within_for(&frames, "ses_tools");
    assert_eq!(within.len(), 1);
    assert_eq!((within[0].seq, within[0].field), (1, Field::ToolArgs));
}

// ---------------------------------------------------------------------------
// 16. Persistence across reopen + default_index_dir
// ---------------------------------------------------------------------------

#[test]
fn index_persists_across_reopen_and_default_index_dir_layout() {
    let fx = Fx::new("persist");
    let home = fx.root.join("tea-home");
    let ws = fx.root.join("My Project");
    fs::create_dir_all(&ws).unwrap();
    let index_dir = default_index_dir(&home, &ws);
    assert_eq!(index_dir, home.join("projects").join(index_dir.parent().unwrap().file_name().unwrap()).join("search-index"));
    let key = index_dir.parent().unwrap().file_name().unwrap().to_string_lossy().into_owned();
    assert!(key.starts_with("my-project-"), "{key}");
    let suffix = key.strip_prefix("my-project-").unwrap();
    assert_eq!(suffix.len(), 8);
    assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(index_dir, default_index_dir(&home, &ws), "deterministic");
    // Same folder name at a different path -> different key.
    let ws2 = fx.root.join("elsewhere").join("My Project");
    fs::create_dir_all(&ws2).unwrap();
    assert_ne!(default_index_dir(&home, &ws), default_index_dir(&home, &ws2));

    let src = fx.write_session("ses_p", &[user("ses_p", 1, "persisted needle content")]);
    let sessions = vec![src];
    {
        let engine = SessionSearch::open(&index_dir).unwrap();
        assert_eq!(engine.index_dir(), index_dir.as_path());
        let stats = engine.sync(&sessions).unwrap();
        assert_eq!(stats.sessions_rebuilt, 1);
    }
    // Reopen without syncing: the manifest + segment are enough to search.
    let engine = SessionSearch::open(&index_dir).unwrap();
    let frames = run(&engine, &SearchRequest::new("persisted"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].best_seq, 1);
    // Syncing again is a no-op.
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!((stats.sessions_updated, stats.sessions_rebuilt, stats.bytes_written), (0, 0, 0));
    assert_eq!(stats.docs_total, 2);
}

// ---------------------------------------------------------------------------
// 17. Public tokenizer/extractor helpers via the crate root
// ---------------------------------------------------------------------------

#[test]
fn public_helpers_expose_tokens_docs_and_fields() {
    // Field conversions & weights.
    assert_eq!(Field::from_str("tool_args"), Some(Field::ToolArgs));
    assert_eq!(Field::ToolName.as_str(), "tool_name");
    assert_eq!(Field::Title.weight(), 3.0);
    assert_eq!(Field::User.weight(), 1.5);
    assert_eq!(Field::Assistant.weight(), 1.0);
    assert_eq!(Field::Thinking.weight(), 0.4);
    assert_eq!(Field::ToolName.weight(), 1.0);
    assert_eq!(Field::ToolArgs.weight(), 0.5);

    // Tokenizer helpers.
    assert_eq!(query_tokens("全文搜索 cache_prefix"), vec!["全文搜索", "cache_prefix"]);
    let terms: Vec<String> = text_terms("readFile 全文搜索").into_iter().map(|t| t.term).collect();
    for expected in ["w:readfile", "w:read", "w:file", "w:全文搜索", "b:全文", "b:搜索", "t:全文搜"] {
        assert!(terms.iter().any(|t| t == expected), "missing {expected} in {terms:?}");
    }
    assert_eq!(token_terms("搜索"), vec!["w:搜索", "b:搜索"]);
    assert_eq!(token_terms("搜索引擎"), vec!["t:搜索引", "t:索引擎"]);

    // Doc extraction from events.
    let events: Vec<Event> = [
        ev("s", 1, "session/created", json!({"title": "My Title"})),
        user("s", 2, "hello world"),
        ev("s", 3, "message/assistant", json!({"blocks": [{"type": "reasoning", "text": "hmm"}, {"type": "text", "text": "answer"}, {"type": "tool_call", "id": "x", "name": "shell", "arguments": {"command": "ls"}}]})),
        ev("s", 4, "tool/call", json!({"call_id": "x", "name": "shell", "args": {"command": "ls"}})),
        ev("s", 5, "tool/call", json!({"call_id": "y", "name": "read", "args": {"path": "a.rs"}})),
    ]
    .iter()
    .map(|line| serde_json::from_str::<Event>(line).unwrap())
    .collect();
    let docs = extract_docs(&events);
    let summary: Vec<(u64, Field, &str)> = docs.iter().map(|d| (d.seq, d.field, d.kind.as_str())).collect();
    assert_eq!(
        summary,
        vec![
            (1, Field::Title, "title"),
            (2, Field::User, "user"),
            (3, Field::Assistant, "assistant"),
            (3, Field::Thinking, "thinking"),
            (3, Field::ToolName, "tool"),
            (3, Field::ToolArgs, "tool"),
            (5, Field::ToolName, "tool"),
            (5, Field::ToolArgs, "tool"),
        ]
    );
    assert_eq!(docs[0].text, "My Title");
}

// ---------------------------------------------------------------------------
// 18. Missing/corrupt segment -> scan fallback and sync self-heal
// ---------------------------------------------------------------------------

#[test]
fn missing_or_corrupt_segment_falls_back_to_scan_and_heals_on_sync() {
    let fx = Fx::new("seg_fallback");
    let src = fx.write_session("ses_seg", &[user("ses_seg", 1, "segment resilience needle")]);
    let sessions = vec![src];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();
    let seg_path =
        fs::read_dir(fx.index_dir()).unwrap().map(|e| e.unwrap().path()).find(|p| p.file_name().unwrap().to_string_lossy().starts_with("seg-")).unwrap();

    // Delete the segment file: search still answers (via scan fallback).
    fs::remove_file(&seg_path).unwrap();
    let frames = run(&engine, &SearchRequest::new("resilience"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].best_seq, 1);

    // An explicit sync notices the missing segment and rebuilds it.
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!(stats.sessions_rebuilt, 1);
    assert!(seg_path.is_file());

    // Overwrite the segment with garbage: search falls back to scan. The next
    // sync that sees changed events detects the unusable segment and rebuilds.
    fs::write(&seg_path, b"garbage bytes that are not a frame").unwrap();
    let frames = run(&engine, &SearchRequest::new("segment"), &sessions);
    assert_eq!(session_hits(&frames).len(), 1);
    fx.append_lines(&sessions[0], &[user("ses_seg", 2, "another resilience check")]);
    let stats = engine.sync(&sessions).unwrap();
    assert_eq!(stats.sessions_rebuilt, 1);
    let seg_bytes = fs::read(&seg_path).unwrap();
    assert!(seg_bytes.len() > 20 && &seg_bytes[..4] != b"garb", "segment was rewritten");
    let frames = run(&engine, &SearchRequest::new("segment"), &sessions);
    assert_eq!(session_hits(&frames).len(), 1);
    let frames = run(&engine, &SearchRequest::new("another"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].best_seq, 2);
    assert_eq!(hits[0].match_count, 1);
}

// ---------------------------------------------------------------------------
// 19. Candidate doc cap (4000) sets truncated
// ---------------------------------------------------------------------------

#[test]
fn splitting_a_tool_call_across_syncs_cannot_evict_the_only_exact_match() {
    let fx = Fx::new("split_cap");
    let sid = "ses_call";
    let first = ev(sid, 1, "message/assistant", json!({"blocks":[{"type":"tool_call","id":"a","name":"read","arguments":{"path":"cache"}}]}));
    let src = fx.write_session(sid, &[first]);
    let sessions = std::slice::from_ref(&src);
    let engine = fx.open();
    engine.sync(sessions).unwrap();
    // The remaining arguments contain all trigrams of "cache" but no exact
    // match. Counting the first call twice would exceed the candidate cap.
    let mut lines = vec![ev(sid, 2, "tool/call", json!({"call_id":"a","name":"read","args":{"path":"cache"}}))];
    for i in 1..tea_search::MAX_CANDIDATE_DOCS {
        lines.push(ev(sid, 2 + i as u64, "tool/call", json!({"args":{"path":"cac-ach-che"}})));
    }
    fx.append_lines(&src, &lines);
    let req = SearchRequest { fields: Some(vec![Field::ToolArgs]), ..SearchRequest::new("cache") };
    let frames = run(&engine, &req, sessions);
    assert!(!done(&frames).1);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].best_seq, 1);
}

#[test]
fn candidate_doc_cap_keeps_most_recent_docs_and_sets_truncated() {
    let fx = Fx::new("cap");
    let lines: Vec<String> = (1..=4002).map(|seq| user("ses_cap", seq, "needle")).collect();
    let src = fx.write_session("ses_cap", &lines);
    let sessions = vec![src];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();
    // 4003 docs contain "needle": title(seq 1) + 4002 user messages.
    let frames = run(&engine, &SearchRequest::new("needle"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].match_count, 4000, "candidates are capped at 4000 docs");
    // The 4000 most recent docs are verified: doc ids 3..=4002 -> seqs 3..=4002.
    assert_eq!(hits[0].best_seq, 3);
    assert!(done(&frames).1, "candidate cap sets truncated");
    // A narrower query with fewer candidates is not truncated and sees the title doc.
    let frames = run(&engine, &SearchRequest::new("needle title"), &sessions);
    assert!(session_hits(&frames).is_empty(), "no doc has both terms");
    // Limit truncation alone also sets truncated.
    let req = SearchRequest { limit: 1, ..SearchRequest::new("needle") };
    let frames = run(&engine, &req, &sessions);
    assert_eq!(session_hits(&frames).len(), 1);
    assert!(done(&frames).1);
}

// ---------------------------------------------------------------------------
// 17. Single-char tokens through the index when every selected source is fresh
// ---------------------------------------------------------------------------

#[test]
fn single_char_queries_use_fresh_index_and_match_scan() {
    let fx = Fx::new("single_fresh");
    let (en, zh) = build_multilingual_fixture(&fx);
    let uni = fx.write_session("ses_uni", &[user("ses_uni", 1, "x a y qab a"), assistant_text("ses_uni", 2, "ALPHA xylophone live")]);
    let sessions = vec![en, zh, uni];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();
    let before = fs::read(fx.index_dir().join("manifest.json")).unwrap();

    for q in ["a", "e", "s", "x", "q", "搜", "文", "请", "a cache", "a live", "e 搜"] {
        let mut req = SearchRequest::new(q);
        req.include_within = true;
        let indexed = run(&engine, &req, &sessions);
        let scanned = run_scan(&req, &sessions);
        let a = compact_frames(&indexed);
        let b = compact_frames(&scanned);
        assert_eq!(a.len(), b.len(), "hit count differs for {q:?}: indexed {a:?} vs scan {b:?}");
        for (x, y) in a.iter().zip(b.iter()) {
            assert_eq!(x.0, y.0, "session order differs for {q:?}");
            assert_eq!(x.1, y.1, "within hits differ for {q:?}");
            approx(x.2, y.2);
            assert_eq!(x.3, y.3, "snippet differs for {q:?}");
            assert_eq!((x.4, &x.5), (y.4, &y.5), "snippet_start/spans differ for {q:?}");
        }
        assert_eq!(done(&indexed).1, done(&scanned).1, "truncated differs for {q:?}");
        assert!(indexed.iter().all(|f| !matches!(f, SearchFrame::Done { .. }) || f == indexed.last().unwrap()));
    }
    // Sanity: single-char queries really hit multiple sessions after sync.
    let hits = session_hits(&run(&engine, &SearchRequest::new("a"), &sessions));
    assert!(hits.len() >= 2, "single-char 'a' must hit multiple sessions: {hits:?}");
    let hits = session_hits(&run(&engine, &SearchRequest::new("搜"), &sessions));
    assert_eq!(hits.iter().map(|h| h.session_id.as_str()).collect::<Vec<_>>(), vec!["ses_zh"]);

    // Fields + session_filter behave identically on the fresh indexed path.
    let mut req = SearchRequest::new("a");
    req.fields = Some(vec![Field::User]);
    req.session_filter = Some("ses_uni".into());
    let indexed = compact_frames(&run(&engine, &req, &sessions));
    let scanned = compact_frames(&run_scan(&req, &sessions));
    assert_eq!(indexed.len(), 1, "{indexed:?}");
    assert_eq!(indexed.len(), scanned.len());
    assert_eq!(indexed[0].0, scanned[0].0);
    assert_eq!(indexed[0].1, scanned[0].1);

    // Fresh single-char queries must not rewrite the manifest (no sync ran).
    let after = fs::read(fx.index_dir().join("manifest.json")).unwrap();
    assert_eq!(before, after, "single-char queries on a fresh index must not trigger a sync");
}

#[test]
fn single_char_query_falls_back_to_scan_when_source_is_stale_or_unindexed() {
    let fx = Fx::new("single_stale");
    let src = fx.write_session("ses_s", &[user("ses_s", 1, "alpha beta")]);
    let sessions = vec![src.clone()];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();
    let manifest_before = fx.manifest();

    // Fresh index path: no 'z' anywhere yet.
    let fresh = compact_frames(&run(&engine, &SearchRequest::new("z"), &sessions));
    assert!(fresh.is_empty(), "no 'z' in the synced source: {fresh:?}");

    // Append a doc containing 'z' WITHOUT syncing: the source is stale, so a
    // single-char query must fall back to the raw scan and still find it.
    fx.append_lines(&src, &[user("ses_s", 2, "zebra crossing")]);
    let stale_frames = run(&engine, &SearchRequest::new("z"), &sessions);
    let hits = session_hits(&stale_frames);
    assert_eq!(hits.len(), 1, "stale source must fall back to scan_search: {hits:?}");
    assert_eq!(hits[0].match_count, 1);
    assert_eq!(hits[0].best_seq, 2);
    // The fallback search must not have synced or rewritten the manifest.
    assert_eq!(manifest_before, fx.manifest(), "single-char fallback must not sync the stale source");
    assert_eq!(fx.manifest()["sessions"]["ses_s"]["cursor"], manifest_before["sessions"]["ses_s"]["cursor"]);

    // After an explicit sync the indexed path serves the new doc as well.
    engine.sync(&sessions).unwrap();
    let synced = session_hits(&run(&engine, &SearchRequest::new("z"), &sessions));
    assert_eq!(synced.len(), 1);
    assert_eq!(synced[0].match_count, 1);

    // A never-indexed source in the same selection also forces the scan
    // fallback for the whole request (both sources found).
    let other = fx.write_session("ses_other", &[user("ses_other", 1, "zoo")]);
    let mixed_sessions = vec![src.clone(), other];
    let hits = session_hits(&run(&engine, &SearchRequest::new("z"), &mixed_sessions));
    assert!(hits.iter().any(|h| h.session_id == "ses_s"), "synced source still matched: {hits:?}");
    assert!(hits.iter().any(|h| h.session_id == "ses_other"), "unindexed source matched via scan: {hits:?}");
    assert_eq!(fx.manifest()["sessions"].get("ses_other"), None, "fallback scan must not index the unseen source");
}

/// Proof that a fresh single-char query takes the INDEXED path (and not the
/// scan fallback): the index caps candidates at MAX_CANDIDATE_DOCS and sets
/// `truncated`, while scan_search has no candidate cap. Once the source goes
/// stale it falls back to scan, which sees the newly appended doc uncapped.
#[test]
fn single_char_fresh_query_takes_indexed_path_with_candidate_cap() {
    let fx = Fx::new("single_cap");
    let lines: Vec<String> = (1..=4002).map(|seq| user("ses_cap", seq, "a")).collect();
    let sessions = vec![fx.write_session("ses_cap", &lines)];
    let engine = fx.open();
    engine.sync(&sessions).unwrap();

    let frames = run(&engine, &SearchRequest::new("a"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].match_count, 4000, "fresh single-char query must use the indexed candidate cap");
    assert!(done(&frames).1, "candidate cap sets truncated on the indexed path");

    // Stale source -> scan fallback (no cap; sees the appended doc too).
    fx.append_lines(&sessions[0], &[user("ses_cap", 4003, "a")]);
    let frames = run(&engine, &SearchRequest::new("a"), &sessions);
    let hits = session_hits(&frames);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].match_count, 4004, "stale single-char query falls back to uncapped scan_search");
    assert!(!done(&frames).1, "scan fallback does not report the index candidate cap");
}
