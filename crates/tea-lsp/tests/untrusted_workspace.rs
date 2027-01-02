//! rust-analyzer starts programs that the project names (`rust-toolchain.toml`,
//! `.cargo/config.toml`), so a downloaded project must not start it.

use std::fs;
use tea_lsp::LspDiagnostics;
use tea_protocol::DiagnosticsProvider;

#[tokio::test]
async fn an_untrusted_rust_project_starts_no_server() {
    let root = std::env::temp_dir().join(format!("tea_lsp_untrusted_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"x\"\nversion = \"0.1.0\"\n").unwrap();
    fs::write(root.join("a.rs"), "// LSP_ERROR\n").unwrap();
    std::env::set_var("TEA_LSP_CMD", env!("CARGO_BIN_EXE_tea-fake-lsp"));
    std::env::set_var("TEA_LSP_ARGS", "--record started.json");

    let provider = LspDiagnostics::detect(&root, false).expect("says why there are no diagnostics");
    let report = provider.diagnose(&["a.rs".into()]).await;
    assert!(!report.available && report.note.as_deref().unwrap_or("").contains("trusted workspace"), "{report:?}");
    assert!(!root.join("started.json").exists(), "the server was started");

    let provider = LspDiagnostics::detect(&root, true).expect("a runnable server");
    let report = provider.diagnose(&["a.rs".into()]).await;
    assert!(report.available && report.diagnostics.len() == 1, "{report:?}");
    assert!(root.join("started.json").exists());
    provider.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}
