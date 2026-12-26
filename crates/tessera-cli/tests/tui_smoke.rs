//! Smoke test for `tessera tui` (line-oriented interactive session) driven
//! through piped stdin/stdout with the mock provider.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn tui_smoke_mock_provider_commands_and_status() {
    let bin = env!("CARGO_BIN_EXE_tessera");
    let dir = std::env::temp_dir().join(format!("tessera_tui_smoke_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut child = Command::new(bin)
        .args([
            "tui",
            "--provider",
            "mock",
            "--no-plan",
            "--no-verify",
            "--cwd",
            dir.to_str().unwrap(),
        ])
        .env("TESSERA_CONFIG_DIR", dir.join("cfg"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tessera tui");
    {
        let stdin = child.stdin.as_mut().unwrap();
        stdin.write_all(b"hello tui\n/status\n/help\n/quit\n").unwrap();
    }
    let start = Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if start.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            panic!("tui did not exit within 20s");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "tui exit status {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
    assert!(stdout.contains("Tessera TUI"), "banner: {stdout}");
    assert!(stdout.contains("tessera>"), "prompt shown: {stdout}");
    assert!(stdout.contains("mock done"), "model output streamed: {stdout}");
    assert!(stdout.contains("[finished · steps=1"), "status line: {stdout}");
    assert!(stdout.contains("session: ses_"), "/status output: {stdout}");
    assert!(stdout.contains("/status"), "/help output: {stdout}");
    assert!(stdout.contains("bye"), "clean exit: {stdout}");
    // The session event log was written under .tessera/sessions/<id>/events.jsonl.
    let sessions = dir.join(".tessera").join("sessions");
    let has_events = std::fs::read_dir(&sessions)
        .map(|rd| {
            rd.flatten()
                .any(|e| e.path().join("events.jsonl").is_file())
        })
        .unwrap_or(false);
    assert!(has_events, "session event log written under {}", sessions.display());
    let _ = std::fs::remove_dir_all(&dir);
}
