//! End-to-end tests of `LspDiagnostics` against the deterministic fake
//! language server binary (`tessera-fake-lsp`), so no real language server is
//! required on the test machine.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use tessera_lsp::{LspDiagnostics, LspSpec, LspTiming};
use tessera_protocol::{count_diagnostics, DiagnosticsProvider};

fn temp_root(tag: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tessera_lsp_it_{tag}_{}_{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn fake_spec() -> LspSpec {
    LspSpec {
        language: "rust".into(),
        command: env!("CARGO_BIN_EXE_tessera-fake-lsp").into(),
        args: vec![],
        available: true,
    }
}

fn fast() -> LspTiming {
    LspTiming { first_ms: 3000, quiet_ms: 60, total_ms: 5000, empty_quiet_ms: 60 }
}

#[tokio::test]
async fn fake_lsp_publishes_filters_and_refreshes_diagnostics() {
    let root = temp_root("fake");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src").join("a.rs"),
        "fn a() {}\n// LSP_ERROR here\n// LSP_WARN there\n",
    )
    .unwrap();
    fs::write(root.join("src").join("b.rs"), "fn b() {}\n").unwrap();
    fs::write(root.join("README.md"), "LSP_ERROR in markdown is ignored\n").unwrap();

    let provider = LspDiagnostics::from_spec(&root, fake_spec()).with_timing(fast());
    assert!(provider.handles("src/a.rs"));
    assert!(provider.handles("src\\a.rs"));
    assert!(!provider.handles("README.md"));
    assert!(!provider.handles("docs/report.docx"));

    let report = provider
        .diagnose(&[
            "src/a.rs".into(),
            "src/b.rs".into(),
            "README.md".into(),
            "../evil.rs".into(),
        ])
        .await;
    assert!(report.available, "note={:?}", report.note);
    assert_eq!(report.files, vec!["src/a.rs", "src/b.rs"]);
    let counts = count_diagnostics(&report.diagnostics);
    assert_eq!((counts.errors, counts.warnings, counts.total), (1, 1, 2), "{:?}", report.diagnostics);

    let err = &report.diagnostics[0];
    assert_eq!(err.file, "src/a.rs");
    assert_eq!(err.line, 2, "LSP 0-based line 1 must become 1-based line 2");
    assert_eq!(err.character, 3);
    assert_eq!(err.severity, "error");
    assert_eq!(err.message, "fake error: unexpected token `LSP_ERROR`");
    assert_eq!(err.code.as_deref(), Some("E001"));
    assert_eq!(err.source.as_deref(), Some("fake-lsp"));

    let warn = &report.diagnostics[1];
    assert_eq!(warn.file, "src/a.rs");
    assert_eq!(warn.line, 3);
    assert_eq!(warn.severity, "warning");
    assert_eq!(warn.code.as_deref(), Some("W002"));

    // Fix the file: exercises didChange on the already-open document; the
    // error disappears and only the warning remains.
    fs::write(root.join("src").join("a.rs"), "fn a() {}\n// LSP_WARN only\n").unwrap();
    let report2 = provider.diagnose(&["src/a.rs".into()]).await;
    assert!(report2.available, "note={:?}", report2.note);
    let c2 = count_diagnostics(&report2.diagnostics);
    assert_eq!((c2.errors, c2.warnings), (0, 1), "{:?}", report2.diagnostics);
    assert_eq!(report2.diagnostics[0].line, 2);

    // Clean file → empty diagnostic set (not stale data from earlier passes).
    fs::write(root.join("src").join("a.rs"), "fn a() {}\n").unwrap();
    let report3 = provider.diagnose(&["src/a.rs".into()]).await;
    assert!(report3.available);
    assert!(report3.diagnostics.is_empty(), "{:?}", report3.diagnostics);

    provider.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn unavailable_server_degrades_without_hanging_or_failing() {
    let root = temp_root("missing");
    fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
    let spec = LspSpec {
        language: "rust".into(),
        command: "__definitely_missing_lsp_server__".into(),
        args: vec![],
        available: false,
    };
    let provider = LspDiagnostics::from_spec(&root, spec).with_timing(fast());
    let t0 = std::time::Instant::now();
    let report = provider.diagnose(&["a.rs".into()]).await;
    assert!(!report.available);
    assert!(
        report.note.as_deref().unwrap_or("").contains("failed to start"),
        "note={:?}",
        report.note
    );
    assert!(t0.elapsed() < std::time::Duration::from_secs(2));
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn non_source_files_are_skipped_with_note() {
    let root = temp_root("skip");
    fs::write(root.join("report.docx"), "x").unwrap();
    let provider = LspDiagnostics::from_spec(&root, fake_spec()).with_timing(fast());
    let report = provider.diagnose(&["report.docx".into()]).await;
    assert!(report.available);
    assert!(report.diagnostics.is_empty());
    assert!(
        report.note.as_deref().unwrap_or("").contains("no rust source files"),
        "note={:?}",
        report.note
    );
    let _ = fs::remove_dir_all(&root);
}
