//! Integration tests for the per-session trace store: `trace.jsonl` lives
//! inside the session directory next to `events.jsonl`, grows without a size
//! cap or truncation, disappears with `delete_trace` / `fs::remove_dir_all`,
//! and is preferred over the legacy events view by
//! `load_tea_session_trace`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tea_trace::{
    append_record, delete_trace, load_tea_session_trace, read_records, session_has_trace, trace_path, CallRole, ModelRequest, ModelResponse, TraceRecord,
    TraceSource, TRACE_FILE_NAME,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join("tea-trace-tests").join(format!("it-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn record(session_id: &str, role: CallRole, text: &str) -> TraceRecord {
    TraceRecord {
        session_id: session_id.into(),
        source: TraceSource::Tea,
        role,
        user_input: Some("hello".into()),
        request: Some(ModelRequest { model: "m".into(), system: "sys".into(), ..ModelRequest::default() }),
        response: Some(ModelResponse { text: text.into(), ..ModelResponse::default() }),
        ..TraceRecord::default()
    }
}

#[test]
fn append_record_writes_trace_jsonl_inside_the_session_dir_with_no_size_cap() {
    let tmp = TempDir::new("no_cap");
    let session = tmp.path().join("sessions").join("ses_big");
    fs::create_dir_all(&session).unwrap();
    assert!(!session_has_trace(&session));

    let file = trace_path(&session);
    assert_eq!(TRACE_FILE_NAME, "trace.jsonl");
    assert_eq!(file, session.join(TRACE_FILE_NAME));
    assert_eq!(file.parent(), Some(session.as_path()));

    // One record far larger than any typical cap/roll threshold: a 1 MiB answer.
    let big = "abcdefghij".repeat(100 * 1024);
    let first_stored = append_record(&session, &record("ses_big", CallRole::Main, &big)).unwrap();
    assert_eq!(first_stored.seq, 1);
    assert!(session_has_trace(&session));
    assert!(file.is_file());
    assert!(fs::metadata(&file).unwrap().len() > big.len() as u64, "the record is written whole");

    // More appends accumulate; nothing is truncated, dropped or rolled over.
    for i in 0..5 {
        let text = format!("medium-{i}-{}", "y".repeat(64 * 1024));
        let stored = append_record(&session, &record("ses_big", CallRole::Subagent, &text)).unwrap();
        assert_eq!(stored.seq, i + 2);
    }
    let raw = fs::read_to_string(&file).unwrap();
    assert_eq!(raw.lines().count(), 6, "one JSON line per record");
    assert!(fs::metadata(&file).unwrap().len() > 1_000_000 + 5 * 64 * 1024);

    let back = read_records(&session).unwrap();
    assert_eq!(back.len(), 6);
    for (i, item) in back.iter().enumerate() {
        assert_eq!(item.seq, i as u64 + 1);
    }
    assert_eq!(back[0], first_stored);
    assert_eq!(back[0].response.as_ref().unwrap().text, big, "the first large record is kept verbatim");
    assert_eq!(back[5].response.as_ref().unwrap().text, format!("medium-4-{}", "y".repeat(64 * 1024)));
}

#[test]
fn delete_trace_and_remove_dir_all_remove_trace_and_tea_trace_file_is_preferred() {
    let tmp = TempDir::new("removal");
    let session = tmp.path().join("ses_pref");
    fs::create_dir_all(&session).unwrap();

    // Legacy-only session: the events view is the fallback.
    let legacy = [
        r#"{"v":1,"id":"e1","seq":1,"ts":"2026-12-30T05:14:15.000Z","session_id":"ses_pref","parent_id":null,"type":"message/user","data":{"content":"hi"}}"#,
        r#"{"v":1,"id":"e2","seq":2,"ts":"2026-12-30T05:14:16.000Z","session_id":"ses_pref","parent_id":null,"type":"message/assistant","data":{"blocks":[{"type":"text","text":"legacy answer"}]}}"#,
    ]
    .join("\n")
        + "\n";
    fs::write(session.join("events.jsonl"), &legacy).unwrap();
    let fallback = load_tea_session_trace(&session).unwrap();
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].response.as_ref().unwrap().text, "legacy answer");
    assert!(fallback[0].request.is_none());

    // Once trace.jsonl exists, load_tea_session_trace prefers it over events.jsonl.
    let stored = append_record(&session, &record("ses_pref", CallRole::Main, "trace answer")).unwrap();
    assert_eq!(stored.seq, 1);
    assert!(session.join("trace.jsonl").is_file());
    assert!(session.join("events.jsonl").is_file());
    let preferred = load_tea_session_trace(&session).unwrap();
    assert_eq!(preferred.len(), 1);
    assert_eq!(preferred[0].response.as_ref().unwrap().text, "trace answer");
    assert!(preferred[0].request.is_some());
    assert_eq!(preferred, read_records(&session).unwrap());

    // delete_trace removes only trace.jsonl; the session dir and event log stay.
    assert!(delete_trace(&session).unwrap());
    assert!(!session_has_trace(&session));
    assert!(!session.join("trace.jsonl").exists());
    assert!(session.join("events.jsonl").is_file());
    assert!(session.is_dir());
    assert!(!delete_trace(&session).unwrap(), "second delete is a no-op");
    // With trace.jsonl gone the legacy view is served again.
    let fallback_again = load_tea_session_trace(&session).unwrap();
    assert_eq!(fallback_again[0].response.as_ref().unwrap().text, "legacy answer");

    // A trace written into another session dir is removed by remove_dir_all.
    let doomed = tmp.path().join("ses_doomed");
    fs::create_dir_all(&doomed).unwrap();
    fs::write(doomed.join("events.jsonl"), legacy.replace("ses_pref", "ses_doomed")).unwrap();
    append_record(&doomed, &record("ses_doomed", CallRole::Main, "bye")).unwrap();
    assert!(session_has_trace(&doomed));
    fs::remove_dir_all(&doomed).unwrap();
    assert!(!doomed.exists());
    assert!(!trace_path(&doomed).exists());
    assert!(!session_has_trace(&doomed));
    // Nothing left to load -> empty, no error.
    assert!(load_tea_session_trace(&doomed).unwrap().is_empty());
    assert!(read_records(&doomed).unwrap().is_empty());
}
