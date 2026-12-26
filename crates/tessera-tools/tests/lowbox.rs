//! Windows low-integrity write-jail ("lowbox") integration tests.
//!
//! These tests spawn real `cmd.exe` children through the standalone
//! `tessera-sandbox-helper` binary (the same `__sandbox-exec` code path the
//! production `tessera` binary uses) and verify that:
//! - writes inside the workspace succeed (including stdout/stderr pipes and
//!   pre-existing files),
//! - writes outside the workspace are denied by the integrity policy,
//! - reads outside the workspace still work (documented limitation: write
//!   jail, not a read sandbox),
//! - harness state (`.tessera`) is protected from the sandboxed child,
//! - the verify tool also runs under the lowbox when enabled.
#![cfg(windows)]

use serde_json::json;
use tessera_protocol::{ToolCall, ToolStatus};
use tessera_tools::sandbox::{lowbox_tmp_dir, SandboxMode};
use tessera_tools::{ShellTool, ToolCtx, VerifyTool};
use tessera_tools::tool::Tool;

fn unique_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("tessera_lowbox_{tag}_{}", std::process::id()))
}

#[tokio::test]
async fn lowbox_confines_writes_to_workspace() {
    // Route shell/verify launches through the standalone helper binary.
    std::env::set_var("TESSERA_SANDBOX", "lowbox");
    std::env::set_var("TESSERA_SANDBOX_HELPER", env!("CARGO_BIN_EXE_tessera-sandbox-helper"));

    let ws = unique_dir("ws");
    let outside = unique_dir("outside");
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&outside);
    let _ = std::fs::remove_dir_all(lowbox_tmp_dir(&ws));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(ws.join("existing.txt"), "seed\n").unwrap();
    std::fs::create_dir_all(ws.join(".tessera").join("sessions")).unwrap();
    std::fs::write(ws.join(".tessera").join("sessions").join("events.jsonl"), "{\"kind\":\"seed\"}\n").unwrap();
    std::fs::write(outside.join("plain.txt"), "outside-secret\n").unwrap();
    let escape_outside = outside.join("escape.txt");
    let escape_user = std::path::PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default())
        .join(format!("tessera_lowbox_escape_{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&escape_outside);
    let _ = std::fs::remove_file(&escape_user);

    let ctx = ToolCtx::new(&ws, ws.join("artifacts"));
    let shell = ShellTool::default();

    // 1. Writes inside the workspace work; stdout/stderr pipes survive the
    //    helper → Low-integrity child handle inheritance.
    let r = shell
        .execute(
            &ToolCall {
                id: "c1".into(),
                name: "shell".into(),
                arguments: json!({"command": "echo inside-ok > inside.txt & echo more >> existing.txt & echo pipe-hello"}),
            },
            &ctx,
        )
        .await;
    assert_eq!(r.status, ToolStatus::Ok, "lowbox workspace write failed: {}", r.preview);
    assert!(r.preview.contains("pipe-hello"), "stdout pipe lost: {}", r.preview);
    assert_eq!(std::fs::read_to_string(ws.join("inside.txt")).unwrap().trim(), "inside-ok");
    assert!(std::fs::read_to_string(ws.join("existing.txt")).unwrap().contains("more"));

    // 2. Writing outside the workspace (a sibling temp dir and the user
    //    profile) must fail.
    let r = shell
        .execute(
            &ToolCall {
                id: "c2".into(),
                name: "shell".into(),
                arguments: json!({"command": format!("echo bad > \"{}\"", escape_outside.display())}),
            },
            &ctx,
        )
        .await;
    assert_eq!(r.status, ToolStatus::Error, "write outside workspace must fail under lowbox: {}", r.preview);
    assert!(!escape_outside.exists(), "lowbox escape created {}", escape_outside.display());
    let r = shell
        .execute(
            &ToolCall {
                id: "c3".into(),
                name: "shell".into(),
                arguments: json!({"command": format!("echo bad > \"{}\"", escape_user.display())}),
            },
            &ctx,
        )
        .await;
    assert_eq!(r.status, ToolStatus::Error, "write into USERPROFILE must fail under lowbox: {}", r.preview);
    assert!(!escape_user.exists());

    // 3. Reads outside the workspace still work (write jail, not read jail).
    let r = shell
        .execute(
            &ToolCall {
                id: "c4".into(),
                name: "shell".into(),
                arguments: json!({"command": format!("type \"{}\" > readcopy.txt", outside.join("plain.txt").display())}),
            },
            &ctx,
        )
        .await;
    assert_eq!(r.status, ToolStatus::Ok, "read outside workspace should work: {}", r.preview);
    assert!(std::fs::read_to_string(ws.join("readcopy.txt")).unwrap().contains("outside-secret"));

    // 4. Harness state (.tessera) is re-labeled Medium and cannot be written
    //    by the Low-integrity child.
    let r = shell
        .execute(
            &ToolCall {
                id: "c5".into(),
                name: "shell".into(),
                arguments: json!({"command": "echo tampered >> .tessera\\sessions\\events.jsonl"}),
            },
            &ctx,
        )
        .await;
    assert_eq!(r.status, ToolStatus::Error, ".tessera must stay protected from the lowbox: {}", r.preview);
    let log = std::fs::read_to_string(ws.join(".tessera").join("sessions").join("events.jsonl")).unwrap();
    assert_eq!(log.trim(), "{\"kind\":\"seed\"}", "session log was modified from inside the lowbox");

    // 5. The verify tool runs its commands under the same lowbox.
    let r = VerifyTool.execute(
        &ToolCall {
            id: "v1".into(),
            name: "verify".into(),
            arguments: json!({"commands": ["echo verify-ok > verify.txt"]}),
        },
        &ctx,
    )
    .await;
    assert_eq!(r.status, ToolStatus::Ok, "verify under lowbox failed: {}", r.preview);
    assert_eq!(std::fs::read_to_string(ws.join("verify.txt")).unwrap().trim(), "verify-ok");
    let r = VerifyTool.execute(
        &ToolCall {
            id: "v2".into(),
            name: "verify".into(),
            arguments: json!({"commands": [format!("echo bad > \"{}\"", escape_outside.display())]}),
        },
        &ctx,
    )
    .await;
    assert_ne!(r.status, ToolStatus::Ok, "verify escape must fail under lowbox");
    assert!(!escape_outside.exists());

    // 6. The backend description reflects the opt-in mode while it is active.
    assert_eq!(tessera_tools::sandbox::backend().as_str(), "windows-lowbox");
    assert_eq!(tessera_tools::sandbox::sandbox_mode_from_env(), SandboxMode::Lowbox);

    // Cleanup (the Medium user can delete Low-labeled files).
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&outside);
    let _ = std::fs::remove_dir_all(lowbox_tmp_dir(&ws));
    let _ = std::fs::remove_file(&escape_user);
}
