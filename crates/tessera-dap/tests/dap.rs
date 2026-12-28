use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;
use tessera_dap::{adapter_command, debug_program, finish_launch, BreakpointSpec, DapClient, DEFAULT_EVENT_TIMEOUT};

fn fake_exe() -> String {
    env!("CARGO_BIN_EXE_tessera-fake-dap").to_string()
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tessera_dap_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn fake_adapter_full_session_via_client() {
    let client = DapClient::spawn(&fake_exe(), &[]).unwrap();
    let caps = client.initialize("tessera", "tessera-fake-dap", None).await.unwrap();
    assert_eq!(caps["supportsConfigurationDoneRequest"], Value::Bool(true));

    let cwd = temp_dir("fake_session");
    let program = cwd.join("prog.py");
    client.launch(&program, &[], &cwd, Some(false)).await.unwrap();
    let bps = client.set_breakpoints(&program, &[12]).await.unwrap();
    assert_eq!(bps.len(), 1);
    assert_eq!(bps[0]["verified"], Value::Bool(true));
    client.set_exception_breakpoints(vec![]).await.unwrap();
    client.configuration_done().await.unwrap();

    let stop = client.wait_stopped(Duration::from_secs(5)).await.unwrap();
    assert_eq!(stop.reason, "breakpoint");
    assert_eq!(stop.thread_id, Some(1));

    let threads = client.threads().await.unwrap();
    assert_eq!(threads[0]["id"], 1);
    assert_eq!(threads[0]["name"], "main");

    let frames = client.stack_trace(1).await.unwrap();
    assert_eq!(frames[0]["name"], "main");
    assert_eq!(frames[0]["line"], 12);
    let frame_id = frames[0]["id"].as_i64().unwrap();

    let scopes = client.scopes(frame_id).await.unwrap();
    assert_eq!(scopes[0]["name"], "Locals");
    let var_ref = scopes[0]["variablesReference"].as_i64().unwrap();
    let vars = client.variables(var_ref).await.unwrap();
    assert_eq!(vars[0]["name"], "x");
    assert_eq!(vars[0]["value"], "42");

    assert_eq!(client.evaluate("x+1", Some(frame_id), None).await.unwrap(), "43");
    assert_eq!(client.evaluate("abc", None, None).await.unwrap(), "fake:abc");

    client.next(1).await.unwrap();
    let stop = client.wait_stopped(Duration::from_secs(5)).await.unwrap();
    assert_eq!(stop.reason, "step");
    let frames = client.stack_trace(1).await.unwrap();
    assert_eq!(frames[0]["line"], 13);

    client.continue_(1).await.unwrap();
    client.wait_terminated(Duration::from_secs(5)).await.unwrap();
    assert_eq!(client.exit_code(), Some(0));
    client.disconnect(true).await;
    let _ = std::fs::remove_dir_all(&cwd);
}

#[tokio::test]
async fn fake_adapter_set_breakpoints_specs_sends_conditions() {
    let client = DapClient::spawn(&fake_exe(), &[]).unwrap();
    client.initialize("tessera", "tessera-fake-dap", None).await.unwrap();
    let cwd = temp_dir("fake_conditions");
    let source = cwd.join("prog.py");
    client.launch(&source, &[], &cwd, Some(false)).await.unwrap();

    let specs = vec![
        BreakpointSpec { line: 12, condition: Some(" x > 1 ".into()), ..Default::default() },
        BreakpointSpec::line(15),
        BreakpointSpec { line: 20, condition: Some("   ".into()), ..Default::default() },
    ];
    let res = client.set_breakpoints_specs(&source, &specs).await.unwrap();
    assert_eq!(res.len(), 3);
    let raw = client.evaluate("__tessera_last_set_breakpoints", None, None).await.unwrap();
    let sent: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        sent,
        serde_json::json!([
            {"line": 12, "condition": "x > 1"},
            {"line": 15},
            {"line": 20}
        ])
    );

    // The legacy line-only API still sends plain `{line}` entries.
    let old = client.set_breakpoints(&source, &[7]).await.unwrap();
    assert_eq!(old.len(), 1);
    let raw = client.evaluate("__tessera_last_set_breakpoints", None, None).await.unwrap();
    let sent: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(sent, serde_json::json!([{"line": 7}]));

    // Multi-line conditions collapse whitespace/newlines into one line.
    let specs = vec![BreakpointSpec { line: 3, condition: Some("a > 0\n  and b < 9".into()), ..Default::default() }];
    client.set_breakpoints_specs(&source, &specs).await.unwrap();
    let raw = client.evaluate("__tessera_last_set_breakpoints", None, None).await.unwrap();
    let sent: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(sent, serde_json::json!([{"line": 3, "condition": "a > 0 and b < 9"}]));

    client.disconnect(false).await;
    let _ = std::fs::remove_dir_all(&cwd);
}

#[tokio::test]
async fn fake_adapter_stop_on_entry_and_unknown_request_error() {
    let client = DapClient::spawn(&fake_exe(), &[]).unwrap();
    client.initialize("tessera", "tessera-fake-dap", None).await.unwrap();
    let cwd = temp_dir("fake_entry");
    let program = cwd.join("prog.py");
    client.launch(&program, &[], &cwd, Some(true)).await.unwrap();
    client.configuration_done().await.unwrap();
    let stop = client.wait_stopped(Duration::from_secs(5)).await.unwrap();
    assert_eq!(stop.reason, "entry");
    let err = client.request("notARealCommand", serde_json::json!({}), Duration::from_secs(5)).await.unwrap_err();
    assert!(err.contains("unsupported request"), "{err}");
    client.disconnect(false).await;
    let _ = std::fs::remove_dir_all(&cwd);
}

#[tokio::test]
async fn debug_program_helper_with_fake_adapter() {
    let cwd = temp_dir("helper_fake");
    let program = cwd.join("prog.py");
    std::fs::write(&program, "print('hi')\n").unwrap();
    let adapter = fake_exe();
    let summary =
        debug_program(&program, &[], &[(program.clone(), 12)], false, Some(&adapter), Some(&cwd), &["x+1".to_string()], Duration::from_secs(5)).await.unwrap();
    assert_eq!(summary["breakpoints_verified"], 1);
    assert_eq!(summary["breakpoints_total"], 1);
    assert_eq!(summary["stopped"]["reason"], "breakpoint");
    assert_eq!(summary["stopped"]["frame"]["name"], "main");
    assert_eq!(summary["stopped"]["frame"]["line"], 12);
    assert_eq!(summary["stopped"]["locals"][0]["name"], "x");
    assert_eq!(summary["stopped"]["locals"][0]["value"], "42");
    assert_eq!(summary["stopped"]["evals"][0]["expr"], "x+1");
    assert_eq!(summary["stopped"]["evals"][0]["result"], "43");
    let _ = std::fs::remove_dir_all(&cwd);
}

fn has_debugpy() -> bool {
    Command::new("python")
        .args(["-c", "import debugpy"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

const PY_PROG: &str = "def add(a, b):\n    total = a + b\n    return total\n\n\ndef main():\n    x = add(2, 3)\n    print(x)\n\n\nmain()\n";

#[tokio::test]
async fn real_debugpy_reports_breakpoint_locals_eval_step_continue() {
    if !has_debugpy() {
        eprintln!("skipping real debugpy test: python -c 'import debugpy' failed");
        return;
    }
    let cwd = temp_dir("real_debugpy");
    let program = cwd.join("prog.py");
    std::fs::write(&program, PY_PROG).unwrap();
    let bp_line: u32 = 2; // `    total = a + b`

    let cmd = adapter_command(&program).expect("adapter_command(.py) should return debugpy");
    assert_eq!(cmd.0, "python");
    assert_eq!(cmd.1, vec!["-m".to_string(), "debugpy.adapter".to_string()]);

    let client = DapClient::spawn(&cmd.0, &cmd.1).unwrap();
    client.initialize("tessera", "debugpy", Some(&cwd)).await.unwrap();
    let launch_pending = client.launch_begin(&program, &[], &cwd, Some(false)).await.expect("launch send");
    let bps = client.set_breakpoints(&program, &[bp_line]).await.expect("setBreakpoints");
    assert_eq!(bps.len(), 1, "one breakpoint echoed: {bps:?}");
    assert_eq!(bps[0]["verified"], Value::Bool(true), "breakpoint verified: {:?}", bps[0]);
    client.set_exception_breakpoints(vec![]).await.unwrap();
    client.configuration_done().await.expect("configurationDone");
    finish_launch(launch_pending, Duration::from_millis(1500)).await.expect("launch response");

    let stop = client.wait_stopped(Duration::from_secs(30)).await.expect("stop at breakpoint");
    assert_eq!(stop.reason, "breakpoint", "stop={stop:?}");
    let thread_id = stop.thread_id.expect("threadId in stopped event");
    let frames = client.stack_trace(thread_id).await.expect("stackTrace");
    let top = &frames[0];
    assert_eq!(top["name"], "add", "top frame: {top}");
    assert_eq!(top["line"], bp_line, "top frame line: {top}");
    assert!(top["source"]["path"].as_str().unwrap_or("").replace('\\', "/").ends_with("prog.py"), "frame source: {top}");
    let frame_id = top["id"].as_i64().unwrap();

    let scopes = client.scopes(frame_id).await.expect("scopes");
    let locals_ref = scopes
        .iter()
        .find(|s| s["name"].as_str().map(|n| n.eq_ignore_ascii_case("locals")).unwrap_or(false))
        .and_then(|s| s["variablesReference"].as_i64())
        .expect("Locals scope");
    let vars = client.variables(locals_ref).await.expect("variables");
    let val = |name: &str| vars.iter().find(|v| v["name"].as_str() == Some(name)).and_then(|v| v["value"].as_str().map(str::to_string));
    assert_eq!(val("a").as_deref(), Some("2"), "vars: {vars:?}");
    assert_eq!(val("b").as_deref(), Some("3"), "vars: {vars:?}");

    let product = client.evaluate("a*b", Some(frame_id), Some("repl")).await.expect("evaluate");
    assert_eq!(product.trim(), "6");

    client.next(thread_id).await.expect("next");
    let stop = client.wait_stopped(Duration::from_secs(20)).await.expect("stop after next");
    assert_eq!(stop.reason, "step", "stop={stop:?}");
    let frames = client.stack_trace(thread_id).await.expect("stackTrace after next");
    assert_eq!(frames[0]["line"], bp_line + 1, "after next: {:?}", frames[0]);

    client.continue_(thread_id).await.expect("continue");
    client.wait_terminated(DEFAULT_EVENT_TIMEOUT).await.expect("program exits");
    client.disconnect(true).await;
    let _ = std::fs::remove_dir_all(&cwd);
}

#[tokio::test]
async fn real_debugpy_via_debug_program_helper() {
    if !has_debugpy() {
        eprintln!("skipping real debugpy helper test: debugpy not installed");
        return;
    }
    let cwd = temp_dir("real_helper");
    let program = cwd.join("prog.py");
    std::fs::write(&program, PY_PROG).unwrap();
    let summary = debug_program(&program, &[], &[(program.clone(), 2)], false, None, Some(&cwd), &["a*b".to_string()], Duration::from_secs(30)).await.unwrap();
    assert_eq!(summary["adapter"], "debugpy");
    assert_eq!(summary["breakpoints_verified"], 1);
    assert_eq!(summary["stopped"]["reason"], "breakpoint");
    assert_eq!(summary["stopped"]["frame"]["name"], "add");
    assert_eq!(summary["stopped"]["frame"]["line"], 2);
    let locals = summary["stopped"]["locals"].as_array().unwrap();
    assert!(locals.iter().any(|v| v["name"] == "a" && v["value"] == "2"), "{locals:?}");
    assert!(locals.iter().any(|v| v["name"] == "b" && v["value"] == "3"), "{locals:?}");
    assert_eq!(summary["stopped"]["evals"][0]["expr"], "a*b");
    assert_eq!(summary["stopped"]["evals"][0]["result"], "6");
    let _ = std::fs::remove_dir_all(&cwd);
}

fn find_cc() -> Option<&'static str> {
    ["gcc", "cc", "clang"].into_iter().find(|cc| {
        Command::new(cc).arg("--version").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
    })
}

const C_PROG: &str = "int add(int a, int b) {\n    int total = a + b;\n    return total;\n}\n\nint main(void) {\n    int x = add(2, 3);\n    return x;\n}\n";

fn compile_c(dir: &std::path::Path) -> Option<(PathBuf, &'static str)> {
    let cc = find_cc()?;
    let src = dir.join("prog.c");
    std::fs::write(&src, C_PROG).unwrap();
    let bin = dir.join(if cfg!(windows) { "prog.exe" } else { "prog" });
    let out = Command::new(cc).args(["-g", "-O0", src.to_str().unwrap(), "-o", bin.to_str().unwrap()]).output().ok()?;
    if !out.status.success() {
        eprintln!("skipping lldb-dap test: compile failed: {}", String::from_utf8_lossy(&out.stderr));
        return None;
    }
    Some((bin, cc))
}

/// Real LLDB DAP end-to-end on Linux (skips when no `lldb-dap`/`lldb-vscode`
/// or C compiler is available; verified in WSL Ubuntu 24.04 with lldb-18). On
/// non-Linux hosts (Windows/macOS runners) a discovered adapter that exits during
/// `initialize` — e.g. an lldb-dap missing its runtime DLLs or framework paths — is
/// treated as unavailable rather than a protocol failure.
#[tokio::test]
async fn real_lldb_dap_reports_breakpoint_locals_eval_and_step() {
    let probe = PathBuf::from("probe.c");
    let Some(cmd) = adapter_command(&probe) else {
        eprintln!("skipping real lldb-dap test: no lldb-dap/lldb-vscode adapter found");
        return;
    };
    let cwd = temp_dir("real_lldb");
    let Some((program, _cc)) = compile_c(&cwd) else {
        eprintln!("skipping real lldb-dap test: no C compiler");
        let _ = std::fs::remove_dir_all(&cwd);
        return;
    };
    let bp_line: u32 = 2; // `    int total = a + b;`
    let source = cwd.join("prog.c");

    let client = DapClient::spawn(&cmd.0, &cmd.1).unwrap();
    if let Err(e) = client.initialize("tessera", "lldb-dap", Some(&cwd)).await {
        if !cfg!(target_os = "linux") && e.contains("debug adapter exited") {
            eprintln!("skipping real lldb-dap test: adapter could not start on this host ({e})");
            let _ = std::fs::remove_dir_all(&cwd);
            return;
        }
        panic!("initialize: {e}");
    }
    let launch_pending = client.launch_begin(&program, &[], &cwd, Some(false)).await.expect("launch send");
    let bps = client.set_breakpoints(&source, &[bp_line]).await.expect("setBreakpoints");
    assert_eq!(bps.len(), 1, "one breakpoint echoed: {bps:?}");
    eprintln!("lldb-dap breakpoint response: {bps:?}");
    client.set_exception_breakpoints(vec![]).await.unwrap();
    client.configuration_done().await.expect("configurationDone");
    finish_launch(launch_pending, Duration::from_millis(2000)).await.expect("launch response");

    let stop = client.wait_stopped(Duration::from_secs(30)).await.expect("stop at breakpoint");
    assert_eq!(stop.reason, "breakpoint", "stop={stop:?}");
    let thread_id = stop.thread_id.expect("threadId in stopped event");
    let frames = client.stack_trace(thread_id).await.expect("stackTrace");
    eprintln!("lldb-dap frames: {}", serde_json::to_string(&frames[0]).unwrap_or_default());
    let top = &frames[0];
    assert_eq!(top["name"], "add", "top frame: {top}");
    assert_eq!(top["line"], bp_line, "top frame line: {top}");
    assert!(
        top["source"]["path"].as_str().unwrap_or("").replace('\\', "/").ends_with(if cfg!(windows) { "prog.exe" } else { "prog.c" })
            || top["source"]["path"].as_str().unwrap_or("").ends_with("prog.c"),
        "frame source: {top}"
    );
    let frame_id = top["id"].as_i64().unwrap();

    let scopes = client.scopes(frame_id).await.expect("scopes");
    let mut vars: Vec<Value> = Vec::new();
    for sc in &scopes {
        if let Some(r) = sc["variablesReference"].as_i64() {
            if r > 0 {
                if let Ok(vs) = client.variables(r).await {
                    vars.extend(vs);
                }
            }
        }
    }
    eprintln!("lldb-dap scopes={} vars={}", scopes.len(), vars.len());
    let val = |name: &str| vars.iter().find(|v| v["name"].as_str() == Some(name)).and_then(|v| v["value"].as_str().map(str::to_string));
    assert_eq!(val("a").as_deref(), Some("2"), "vars: {vars:?}");
    assert_eq!(val("b").as_deref(), Some("3"), "vars: {vars:?}");

    let sum = client.evaluate("a+b", Some(frame_id), None).await.expect("evaluate a+b");
    assert_eq!(sum.trim(), "5", "evaluate returned {sum:?}");

    client.next(thread_id).await.expect("next");
    let stop = client.wait_stopped(Duration::from_secs(20)).await.expect("stop after next");
    assert_eq!(stop.reason, "step", "stop={stop:?}");
    let frames = client.stack_trace(thread_id).await.expect("stackTrace after next");
    assert_eq!(frames[0]["line"], bp_line + 1, "after next: {:?}", frames[0]);

    // Step out returns to main (`int x = add(2, 3);` is line 7).
    client.step_out(thread_id).await.expect("stepOut");
    let stop = client.wait_stopped(Duration::from_secs(20)).await.expect("stop after stepOut");
    assert_eq!(stop.reason, "step", "stop={stop:?}");
    let frames = client.stack_trace(thread_id).await.expect("stackTrace after stepOut");
    assert_eq!(frames[0]["name"], "main", "after stepOut: {:?}", frames[0]);
    assert_eq!(frames[0]["line"], 7, "after stepOut: {:?}", frames[0]);

    client.continue_(thread_id).await.expect("continue");
    client.wait_terminated(DEFAULT_EVENT_TIMEOUT).await.expect("program exits");
    eprintln!("lldb-dap exit code: {:?}", client.exit_code());
    client.disconnect(true).await;
    let _ = std::fs::remove_dir_all(&cwd);

    // Also exercise the high-level `debug_program` helper with lldb-dap.
    let cwd2 = temp_dir("real_lldb_helper");
    let (program2, _) = compile_c(&cwd2).expect("compiler available");
    let summary = debug_program(&program2, &[], &[(cwd2.join("prog.c"), bp_line)], false, None, Some(&cwd2), &["a+b".to_string()], Duration::from_secs(30))
        .await
        .expect("debug_program with lldb-dap");
    assert_eq!(summary["adapter"], "lldb-dap");
    assert_eq!(summary["breakpoints_verified"], 1, "summary: {summary}");
    assert_eq!(summary["stopped"]["reason"], "breakpoint");
    assert_eq!(summary["stopped"]["frame"]["name"], "add");
    assert_eq!(summary["stopped"]["frame"]["line"], bp_line);
    let locals = summary["stopped"]["locals"].as_array().unwrap();
    assert!(locals.iter().any(|v| v["name"] == "a" && v["value"] == "2"), "{locals:?}");
    assert!(locals.iter().any(|v| v["name"] == "b" && v["value"] == "3"), "{locals:?}");
    assert_eq!(summary["stopped"]["evals"][0]["result"], "5");
    let _ = std::fs::remove_dir_all(&cwd2);
}
