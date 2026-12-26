//! Real-language-server integration tests (rust-analyzer / pyright-langserver)
//! plus a runnable-probe test. Each real-server test auto-skips (prints a note)
//! when the server is not installed/runnable on this machine.

use std::fs;
use std::path::{Path, PathBuf};
use tessera_lsp::{detect_lsp_specs, spec_is_runnable, LspDiagnostics, LspSpec, LspTiming};
use tessera_protocol::{count_diagnostics, DiagnosticsProvider};

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tessera_lsp_real_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn find_server(root: &Path, lang: &str) -> Option<LspSpec> {
    detect_lsp_specs(root)
        .into_iter()
        .find(|s| s.language == lang && s.available && spec_is_runnable(s))
}

#[test]
fn spec_is_runnable_probes_version_and_long_running_servers() {
    let fake = LspSpec {
        language: "rust".into(),
        command: env!("CARGO_BIN_EXE_tessera-fake-lsp").into(),
        args: vec![],
        available: true,
    };
    assert!(spec_is_runnable(&fake), "fake lsp answers --version");
    let (alive_cmd, alive_args, dead_cmd, dead_args): (&str, Vec<&str>, &str, Vec<&str>) = if cfg!(windows) {
        // `ping --version` fails (so the version probe falls through), a long
        // ping stays alive, and `-n 0` exits immediately with an error.
        ("ping", vec!["-n", "8", "127.0.0.1"], "ping", vec!["-n", "0", "127.0.0.1"])
    } else {
        ("sleep", vec!["5"], "false", vec![])
    };
    let alive = LspSpec {
        language: "python".into(),
        command: alive_cmd.into(),
        args: alive_args.iter().map(|s| s.to_string()).collect(),
        available: true,
    };
    assert!(spec_is_runnable(&alive), "a stdio-only server that stays alive must be runnable");
    let dead = LspSpec {
        language: "python".into(),
        command: dead_cmd.into(),
        args: dead_args.iter().map(|s| s.to_string()).collect(),
        available: true,
    };
    assert!(!spec_is_runnable(&dead), "a command that exits immediately is not runnable");
    let missing = LspSpec {
        language: "python".into(),
        command: "definitely-not-a-real-lsp-binary-xyz".into(),
        args: vec![],
        available: true,
    };
    assert!(!spec_is_runnable(&missing));
}

#[tokio::test]
async fn real_rust_analyzer_reports_type_mismatch_in_cargo_project() {
    let root = temp_root("ra");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"ra_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n",
    )
    .unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    let x: i32 = \"not a number\";\n    println!(\"{x}\");\n}\n",
    )
    .unwrap();
    let Some(spec) = find_server(&root, "rust") else {
        eprintln!("skipping real_rust_analyzer test: no runnable rust-analyzer on PATH");
        return;
    };
    // First run of rust-analyzer loads the cargo workspace; allow generous time.
    let provider = LspDiagnostics::from_spec(&root, spec).with_timing(LspTiming {
        first_ms: 45_000,
        quiet_ms: 1_500,
        total_ms: 60_000,
        empty_quiet_ms: 8_000,
    });
    let t0 = std::time::Instant::now();
    let report = provider.diagnose(&["src/main.rs".into()]).await;
    eprintln!("rust-analyzer diagnose took {:?}, available={}, diagnostics={:?}", t0.elapsed(), report.available, report.diagnostics);
    provider.shutdown().await;
    if !report.available {
        // A detected server that cannot start/initialize in this environment
        // (e.g. a rustup proxy pinned to another target by rust-toolchain.toml)
        // is skipped rather than failed; real coverage runs where it can start.
        eprintln!("skipping real_rust_analyzer test: server failed to initialize: {:?}", report.note);
        let _ = fs::remove_dir_all(&root);
        return;
    }
    let counts = count_diagnostics(&report.diagnostics);
    assert!(
        counts.errors >= 1,
        "expected rust-analyzer to report the i32/&str mismatch, got: {:?}",
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code.as_deref() == Some("E0308") || d.message.to_lowercase().contains("mismatch")),
        "expected E0308 / type mismatch, got: {:?}",
        report.diagnostics
    );
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn real_pyright_reports_type_error_in_python_project() {
    let root = temp_root("py");
    fs::write(
        root.join("pyproject.toml"),
        "[project]\nname = \"py_fixture\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        root.join("app.py"),
        "def add(a: int, b: int) -> int:\n    return a + b\n\nresult: int = add(\"one\", 2)\n",
    )
    .unwrap();
    let Some(spec) = find_server(&root, "python") else {
        eprintln!("skipping real_pyright test: no runnable pyright-langserver/basedpyright-langserver on PATH");
        return;
    };
    let provider = LspDiagnostics::from_spec(&root, spec).with_timing(LspTiming {
        first_ms: 30_000,
        quiet_ms: 1_500,
        total_ms: 45_000,
        empty_quiet_ms: 6_000,
    });
    let report = provider.diagnose(&["app.py".into()]).await;
    provider.shutdown().await;
    if !report.available {
        eprintln!("skipping real_pyright test: server failed to initialize: {:?}", report.note);
        let _ = fs::remove_dir_all(&root);
        return;
    }
    let counts = count_diagnostics(&report.diagnostics);
    assert!(
        counts.errors >= 1,
        "expected pyright to report the argument type error, got: {:?}",
        report.diagnostics
    );
    assert!(
        report.diagnostics.iter().any(|d| d.message.contains("Argument of type") || d.message.contains("str") || d.message.contains("int")),
        "expected an argument type message, got: {:?}",
        report.diagnostics
    );
    let _ = fs::remove_dir_all(&root);
}
