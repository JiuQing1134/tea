//! End-to-end: kernel `Runner` + real `LspDiagnostics` + the fake language
//! server binary. Proves the diagnostics feedback loop across two turns:
//! turn 1 leaves an error → feedback + one diagnostics intercept → verified=failed;
//! turn 2 fixes the file → clean diagnostics → verified=passed.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tessera_core::{RunConfig, RunOutcome, Runner};
use tessera_lsp::{LspDiagnostics, LspSpec, LspTiming};
use tessera_llm::mock::MockProvider;
use tessera_llm::provider::Provider;
use tessera_protocol::EventLog;
use tessera_tools::tool::ToolCtx;
use tokio_util::sync::CancellationToken;

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tessera_kernel_lsp_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn kernel_feedback_loop_with_fake_language_server() {
    let root = temp_root("loop");
    let spec = LspSpec {
        language: "rust".into(),
        command: env!("CARGO_BIN_EXE_tessera-fake-lsp").into(),
        args: vec![],
        available: true,
    };
    let diag = Arc::new(
        LspDiagnostics::from_spec(&root, spec)
            .with_timing(LspTiming { first_ms: 4000, quiet_ms: 60, total_ms: 6000, empty_quiet_ms: 60 }),
    );
    let mock = Arc::new(MockProvider::new(vec![
        // Turn 1: write a file with an LSP error, verify passes, claim done twice.
        MockProvider::tool_call(
            "w1",
            "write",
            serde_json::json!({"path": "src/a.rs", "content": "fn a() {\n    let x = LSP_ERROR;\n}\n"}),
        ),
        MockProvider::tool_call("v1", "verify", serde_json::json!({"commands": ["echo ok"]})),
        MockProvider::text("done"),
        MockProvider::text("still done"),
        // Turn 2: read, write the fixed file, verify, finish.
        MockProvider::tool_call("r2", "read", serde_json::json!({"path": "src/a.rs"})),
        MockProvider::tool_call(
            "w2",
            "write",
            serde_json::json!({"path": "src/a.rs", "content": "fn a() {\n    let x = 1;\n}\n"}),
        ),
        MockProvider::tool_call("v2", "verify", serde_json::json!({"commands": ["echo ok"]})),
        MockProvider::text("fixed and verified"),
    ]));
    let provider: Arc<dyn Provider> = mock.clone();
    let registry = Arc::new(tessera_tools::default_registry(root.join("artifacts")));
    let log = Arc::new(Mutex::new(EventLog::new("ses_kernel_lsp")));
    let ctx = ToolCtx::new(&root, root.join("artifacts"));
    let runner = Runner::new(provider, registry, log.clone(), ctx).with_diagnostics(diag.clone());

    let out1 = runner
        .run_turn("fix src/a.rs", &RunConfig::new("mock"), CancellationToken::new())
        .await;
    assert!(matches!(out1, RunOutcome::Finished { .. }), "{out1:?}");
    {
        let log = log.lock().unwrap();
        let first_end = log.events().iter().find(|e| e.kind == "turn/ended").unwrap();
        assert_eq!(first_end.data["verified"], "failed");
        assert_eq!(first_end.data["diagnostics_errors"], 1);
        let published: Vec<_> = log
            .events()
            .iter()
            .filter(|e| e.kind == "diagnostics/published")
            .collect();
        assert_eq!(published.len(), 2, "after write + finalize refresh");
        let d0 = &published[0].data["diagnostics"][0];
        assert_eq!(d0["file"], "src/a.rs");
        assert_eq!(d0["line"], 2, "LSP line 1 -> 1-based line 2");
        assert_eq!(d0["severity"], "error");
        assert_eq!(d0["code"], "E001");
        assert_eq!(
            log.events().iter().filter(|e| e.kind == "diagnostics/required").count(),
            1
        );
        assert!(!log.events().iter().any(|e| e.kind == "diagnostics/unavailable"));
    }
    // The model saw the [diagnostics] feedback and the [diagnostics gate] message.
    {
        let reqs = mock.requests();
        let all_feedback: String = reqs[1..4]
            .iter()
            .flat_map(|r| r.messages.iter().map(|m| m.text()))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all_feedback.contains("[diagnostics]"), "{all_feedback}");
        assert!(all_feedback.contains("src/a.rs:2:12: error: fake error"), "{all_feedback}");
        assert!(all_feedback.contains("[diagnostics gate]"), "{all_feedback}");
    }

    let out2 = runner
        .resume_turn(
            vec![tessera_protocol::Message::user("previous attempt failed")],
            "now fix it properly",
            &RunConfig::new("mock"),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(out2, RunOutcome::Finished { .. }), "{out2:?}");
    {
        let log = log.lock().unwrap();
        let ends: Vec<_> = log.events().iter().filter(|e| e.kind == "turn/ended").collect();
        assert_eq!(ends.len(), 2);
        assert_eq!(ends[1].data["verified"], "passed");
        assert_eq!(ends[1].data["diagnostics_errors"], 0);
        // The pass after the fixed write published zero errors.
        let last_pub = log
            .events()
            .iter()
            .rev()
            .find(|e| e.kind == "diagnostics/published")
            .unwrap();
        assert_eq!(last_pub.data["errors"], 0);
        assert_eq!(last_pub.data["warnings"], 0);
        assert!(
            last_pub.data["note"].is_null(),
            "the clean pass must be a real publishDiagnostics([]), not a timeout: {:?}",
            last_pub.data["note"]
        );
        assert_eq!(last_pub.data["diagnostics"].as_array().unwrap().len(), 0);
        assert_eq!(log.events().iter().filter(|e| e.kind == "diagnostics/required").count(), 1);
    }

    diag.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}
