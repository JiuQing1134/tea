use super::*;
use tea_llm::mock::MockProvider;

fn cut() -> Vec<StreamEvent> {
    vec![StreamEvent::text("partial"), StreamEvent::finish(FinishReason::Length)]
}

#[tokio::test]
async fn only_consecutive_truncations_exhaust_continuations() {
    let dir = temp_dir("separate_truncations");
    std::fs::write(dir.join("input"), "hello").unwrap();
    let mut script = Vec::new();
    for id in ["one", "two", "three"] {
        script.push(cut());
        script.push(MockProvider::tool_call(id, "read", serde_json::json!({"path":"input"})));
    }
    script.push(MockProvider::text("complete"));
    let (r, log) = runner(script, &dir);
    let run = r.run_turn("check", &RunConfig::new("mock"), CancellationToken::new()).await;
    assert!(matches!(run, RunOutcome::Finished {ref text} if text == "complete"), "{run:?}");
    let attempts = |log: &Arc<Mutex<EventLog>>| {
        log.lock().unwrap().events().iter().filter(|e| e.kind == "model/continuation").map(|e| e.data["attempt"].as_u64().unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(attempts(&log), [1, 1, 1]);
    let (r, log) = runner(vec![cut(), cut(), cut()], &dir);
    let run = r.run_turn("check", &RunConfig::new("mock"), CancellationToken::new()).await;
    assert!(matches!(run, RunOutcome::Error { .. }));
    assert_eq!(attempts(&log), [1, 2]);
}

#[tokio::test]
async fn empty_reply_retries_once_then_requires_content() {
    let dir = temp_dir("empty_reply");
    for answer in ["done", " \t\n"] {
        let script = vec![vec![StreamEvent::finish(FinishReason::Stop)], MockProvider::text(answer)];
        let (r, log) = runner(script, &dir);
        let run = r.run_turn("answer", &RunConfig::new("mock"), CancellationToken::new()).await;
        let log = log.lock().unwrap();
        assert_eq!(log.events().iter().filter(|e| e.kind == "model/continuation" && e.data["reason"] == "empty_reply").count(), 1);
        if answer == "done" {
            assert!(matches!(run, RunOutcome::Finished { ref text } if text == "done"), "{run:?}");
        } else {
            assert!(matches!(run, RunOutcome::Error {ref message} if message.contains("empty")), "{run:?}");
            assert!(log.events().iter().any(|e| e.kind == "error" && e.data["code"] == "empty_reply"));
        }
    }
}

#[test]
fn host_ports_are_not_citations_but_source_files_are() {
    let refs = extract_citation_refs("127.0.0.1:8080 db.example.com:5432 main.rs:12");
    assert_eq!(refs, vec![("main.rs".to_owned(), Some(12))]);
    let dir = temp_dir("host_ports");
    assert_eq!(validate_citation_refs(&dir, &refs).len(), 1);

    std::fs::create_dir_all(dir.join("build")).unwrap();
    std::fs::write(dir.join("build/Makefile"), "all:\n").unwrap();
    let text = "library/postgres:16, localhost/app:8080, 10.0.0.0/8:443, src/gone.rs:3, build/Makefile:1 and build/Makefile:9";
    let invalid = validate_citation_refs(&dir, &extract_citation_refs(text));
    assert_eq!(invalid, [("src/gone.rs:3".to_owned(), "file_not_found"), ("build/Makefile:9".to_owned(), "line_out_of_range")]);
}

#[tokio::test]
async fn guard_counts_only_markers_added_during_the_turn() {
    let dir = temp_dir("old_noqa");
    for duplicate in [false, true] {
        std::fs::write(dir.join("app.py"), "import os  # noqa\nTIMEOUT = 10\n").unwrap();
        let second = if duplicate { "TIMEOUT = 20\nimport os  # noqa" } else { "TIMEOUT = 20" };
        let script = vec![
            MockProvider::tool_call("read", "read", serde_json::json!({"path": "app.py"})),
            MockProvider::tool_call("edit1", "edit", serde_json::json!({"path":"app.py","old_string":"import os","new_string":"# header\nimport os"})),
            MockProvider::tool_call("edit2", "edit", serde_json::json!({"path":"app.py","old_string":"TIMEOUT = 10","new_string":second})),
            MockProvider::text("done"),
            MockProvider::text("explained"),
        ];
        let (r, log) = runner(script, &dir);
        let mut cfg = RunConfig::new("mock");
        cfg.verify_gate = false;
        let run = r.run_turn("edit", &cfg, CancellationToken::new()).await;
        assert!(matches!(run, RunOutcome::Finished { .. }), "{run:?}");
        assert_eq!(std::fs::read_to_string(dir.join("app.py")).unwrap(), format!("# header\nimport os  # noqa\n{second}\n"));
        let log = log.lock().unwrap();
        let warning = log.events().iter().find(|e| e.kind == "guard/suspicious_change");
        if duplicate {
            let hits = warning.unwrap().data["hits"].as_array().unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0]["line"], 4);
        } else {
            assert!(warning.is_none());
        }
    }
}

#[tokio::test]
async fn guard_knows_edited_lines_and_edits_after_a_command() {
    let dir = temp_dir("noqa_after_command");
    for (new, lines) in [("import os, sys  # noqa", vec![]), ("import os  # noqa\nimport sys  # noqa", vec![2])] {
        std::fs::write(dir.join("app.py"), "import os  # noqa\n").unwrap();
        let script = vec![
            MockProvider::tool_call("append", "shell", serde_json::json!({"command": "echo done >> app.py"})),
            MockProvider::tool_call("read", "read", serde_json::json!({"path": "app.py"})),
            MockProvider::tool_call("edit", "edit", serde_json::json!({"path": "app.py", "old_string": "import os  # noqa", "new_string": new})),
            MockProvider::text("done"),
            MockProvider::text("explained"),
        ];
        let (r, log) = runner(script, &dir);
        let mut cfg = RunConfig::new("mock");
        cfg.verify_gate = false;
        let run = r.run_turn("edit", &cfg, CancellationToken::new()).await;
        assert!(matches!(run, RunOutcome::Finished { .. }), "{run:?}");
        let text = std::fs::read_to_string(dir.join("app.py")).unwrap();
        assert!(text.starts_with(new) && text.contains("done"), "{text}");
        let log = log.lock().unwrap();
        let hits = log.events().iter().filter(|e| e.kind == "guard/suspicious_change").flat_map(|e| e.data["hits"].as_array().unwrap());
        let found: Vec<u64> = hits.filter_map(|hit| hit["line"].as_u64()).collect();
        assert_eq!(found, lines, "{new}");
    }
}
