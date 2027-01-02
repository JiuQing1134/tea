//! Rust developer/CI tasks for Tea. Everything the repository needs to build, test,
//! package and run auxiliary tooling lives in Rust — no shell, PowerShell or Python scripts.
//!
//! Usage (cargo alias in `.cargo/config.toml`):
//!   cargo xtask release-check [--online]     release gate (fmt, clippy, tests, doctests, eval, CLI smoke, native UI, plugin, docs-check, license-check)
//!   cargo xtask docs-check                   README/docs consistency + release manifest checks
//!   cargo xtask license-check                workspace member + crates.io dependency license audit
//!   cargo xtask perf-check [--report-only]   run ignored release perf_bench and enforce docs/perf/budgets.json
//!   cargo xtask release-verify               verify release/SHA256SUMS.txt + release/BUILD-INFO.json
//!   cargo xtask cli-smoke                    standalone CLI smoke (mock provider, isolated temp workspace/config)
//!   cargo xtask package-installer            build release binaries + Windows NSIS installer in `release/`
//!   cargo xtask weak-proxy [port]            OpenAI-compatible tool-call repair proxy for weak-model A/B
//!   cargo xtask make-icon                    regenerate the green script-"Tea" app icon (PNG + ICO)
//!   cargo xtask make-installer-art           regenerate the installer header / welcome bitmaps
//!
//! `release-check` runs cargo offline by default; pass `--online` (or set `TEA_XTASK_ONLINE=1`)
//! to let its cargo invocations access the network.
//!
//! Run `cargo xtask help` for this list.

mod installer_art;
// Only the Windows installer shows the agreement.
#[cfg(any(windows, test))]
mod installer_license;
mod make_icon;
mod packaging;
mod weak_proxy;

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Resolve the repository root for a given working directory (pure helper: no process cwd
/// mutation, so tests can exercise it without racing other tests in the same binary).
fn repo_root_for(cwd: Option<&Path>) -> PathBuf {
    if let Some(cwd) = cwd {
        if cwd.join("Cargo.toml").is_file() && cwd.join("crates").join("tea-xtask").is_dir() {
            return cwd.to_path_buf();
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).expect("crates/tea-xtask must live inside the repository").to_path_buf()
}

fn repo_root() -> PathBuf {
    // Prefer the checkout the command was run from: a cached xtask binary shared through
    // a common target dir may have `CARGO_MANIFEST_DIR` baked from another checkout.
    repo_root_for(std::env::current_dir().ok().as_deref())
}

fn cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string())
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// Target directory as cargo resolves it (honours `.cargo/config.toml` build.target-dir
/// and the CARGO_TARGET_DIR environment variable).
fn target_dir() -> Result<PathBuf, String> {
    if let Ok(dir) = std::env::var("CARGO_TARGET_DIR") {
        if !dir.trim().is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    let out = Command::new(cargo())
        .args(["metadata", "--format-version", "1", "--no-deps", "--offline"])
        .current_dir(repo_root())
        .output()
        .map_err(|e| format!("failed to run cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err(format!("cargo metadata failed: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("cargo metadata JSON: {e}"))?;
    v.get("target_directory").and_then(|x| x.as_str()).map(PathBuf::from).ok_or_else(|| "cargo metadata: missing target_directory".to_string())
}

fn step(title: &str) {
    println!();
    println!("=== {title} ===");
}

fn tail(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

/// On this Windows GNU setup rustc shells out to `dlltool` (inside the toolchain's
/// self-contained dir) to generate import libraries; prepend those tool dirs to PATH for
/// child cargo processes so plain `cargo xtask ...` works without any shell env script.
fn with_toolchain_path(cmd: &mut Command) {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for d in ["C:/rust-gnu/bin", "C:/rust-gnu/lib/rustlib/x86_64-pc-windows-gnu/bin", "C:/rust-dlltool", "C:/msys2-binutils/extract/mingw64/bin"] {
            let p = PathBuf::from(d);
            if p.is_dir() {
                dirs.push(p);
            }
        }
    }
    if dirs.is_empty() {
        return;
    }
    let sep = if cfg!(windows) { ";" } else { ":" };
    let mut new_path = String::new();
    for d in &dirs {
        new_path.push_str(&d.display().to_string());
        new_path.push_str(sep);
    }
    if let Some(old) = std::env::var_os("PATH") {
        new_path.push_str(&old.to_string_lossy());
    }
    cmd.env("PATH", new_path);
}

fn run_cargo(args: &[&str]) -> Result<String, String> {
    run_cargo_with_env(args, &[])
}

fn run_cargo_with_env(args: &[&str], envs: &[(&str, String)]) -> Result<String, String> {
    let mut cmd = Command::new(cargo());
    cmd.args(args).current_dir(repo_root());
    for (key, value) in envs {
        cmd.env(key, value);
    }
    with_toolchain_path(&mut cmd);
    let out = cmd.output().map_err(|e| format!("failed to run cargo {}: {e}", args.join(" ")))?;
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    if !out.status.success() {
        return Err(format!("cargo {} failed:\n{}", args.join(" "), tail(&text, 6000)));
    }
    Ok(text)
}

fn run_cargo_args(args: &[String]) -> Result<String, String> {
    run_cargo_args_with_env(args, &[])
}

fn run_cargo_args_with_env(args: &[String], envs: &[(&str, String)]) -> Result<String, String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_cargo_with_env(&refs, envs)
}

/// Run cargo without failing on a non-zero exit: `(success, stdout, stderr)` kept separate
/// (needed to parse `cargo metadata` JSON and to inspect failures before retrying).
fn run_cargo_capture(args: &[&str]) -> Result<(bool, String, String), String> {
    let mut cmd = Command::new(cargo());
    cmd.args(args).current_dir(repo_root());
    with_toolchain_path(&mut cmd);
    let out = cmd.output().map_err(|e| format!("failed to run cargo {}: {e}", args.join(" ")))?;
    Ok((out.status.success(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string()))
}

/// Run cargo with separate stdout/stderr; `Err` on non-zero exit (like `run_cargo`).
fn run_cargo_split(args: &[&str]) -> Result<(String, String), String> {
    let (ok, stdout, stderr) = run_cargo_capture(args)?;
    if !ok {
        let text = format!("{stdout}{stderr}");
        return Err(format!("cargo {} failed:\n{}", args.join(" "), tail(&text, 6000)));
    }
    Ok((stdout, stderr))
}

/// Counters accumulated from `test result: ok/FAILED. N passed; M failed; K ignored; ...` lines.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TestTotals {
    passed: usize,
    failed: usize,
    ignored: usize,
    targets: usize,
}

/// Parse every `test result: ok/FAILED. N passed; M failed; K ignored; ...` line and
/// accumulate the real pass/fail/ignored counters across all test binaries and doctests.
fn parse_test_results(text: &str) -> TestTotals {
    let mut totals = TestTotals::default();
    for line in text.lines() {
        let l = line.trim();
        let Some(rest) = l.strip_prefix("test result: ") else { continue };
        let Some((status, counts)) = rest.split_once(". ") else { continue };
        if status != "ok" && status != "FAILED" {
            continue;
        }
        let mut passed = None;
        let mut failed = None;
        let mut ignored = None;
        for part in counts.split(';') {
            let mut words = part.split_whitespace();
            let (Some(n), Some(kind)) = (words.next().and_then(|n| n.parse::<usize>().ok()), words.next()) else { continue };
            match kind {
                "passed" => passed = Some(n),
                "failed" => failed = Some(n),
                "ignored" => ignored = Some(n),
                _ => {}
            }
        }
        // Only count lines carrying the standard pass/fail counters.
        let (Some(passed), Some(failed)) = (passed, failed) else { continue };
        totals.passed += passed;
        totals.failed += failed;
        totals.ignored += ignored.unwrap_or(0);
        totals.targets += 1;
    }
    totals
}

fn print_test_results(text: &str) {
    for line in text.lines() {
        if line.trim_start().starts_with("test result:") {
            println!("{}", line.trim());
        }
    }
}

/// Run one test command, print its `test result:` lines and real totals, and fail when any
/// test failed or nothing at all ran.
fn run_test_step(label: &str, title: &str, args: &[String], envs: &[(&str, String)]) -> Result<TestTotals, String> {
    step(title);
    println!("$ cargo {}", args.join(" "));
    let text = run_cargo_args_with_env(args, envs)?;
    print_test_results(&text);
    let totals = parse_test_results(&text);
    println!("{label}: {} passed, {} failed, {} ignored ({} test targets)", totals.passed, totals.failed, totals.ignored, totals.targets);
    if totals.failed > 0 {
        return Err(format!("{label}: {} test(s) failed", totals.failed));
    }
    if totals.passed == 0 {
        return Err(format!("{label}: no tests ran (0 passed across {} test targets)", totals.targets));
    }
    Ok(totals)
}

/// Run workspace doctests one package at a time.
///
/// `cargo test --workspace --doc` merges every package's build-script `-L native=...`
/// search dirs into each rustdoc invocation. On a checkout below a non-ASCII user profile
/// with the Windows GNU toolchain, those non-ASCII `-L` paths make the MinGW linker fail
/// to find even its own `-lmsvcrt`, so this machine cannot run the one-shot workspace
/// doctest command although every package's doctests pass individually. Running per
/// package keeps the same coverage with package-local link flags and works identically
/// on CI.
fn run_doctests(offline: bool, cfg: &Path) -> Result<TestTotals, String> {
    step("workspace doctests (per package; TEA_CONFIG_DIR isolated)");
    let meta_args = with_offline(offline, &["metadata", "--format-version", "1", "--no-deps", "--locked"]);
    let meta_refs: Vec<&str> = meta_args.iter().map(String::as_str).collect();
    println!("$ cargo {}", meta_args.join(" "));
    let (meta, _stderr) = run_cargo_split(&meta_refs)?;
    let v: Value = serde_json::from_str(&meta).map_err(|e| format!("cargo metadata is not valid JSON: {e}"))?;
    let mut packages: Vec<String> = Vec::new();
    for pkg in v.get("packages").and_then(Value::as_array).into_iter().flatten() {
        let has_doctest =
            pkg.get("targets").and_then(Value::as_array).into_iter().flatten().any(|t| t.get("doctest").and_then(Value::as_bool).unwrap_or(false));
        if has_doctest {
            if let Some(name) = pkg.get("name").and_then(Value::as_str) {
                packages.push(name.to_string());
            }
        }
    }
    if packages.is_empty() {
        return Err("cargo metadata: no doctest-capable packages found".to_string());
    }
    packages.sort();
    let mut total = TestTotals::default();
    for name in &packages {
        let args = with_offline(offline, &["test", "--locked", "--doc", "-p", name]);
        let envs = [("TEA_CONFIG_DIR", cfg.display().to_string())];
        let text = run_cargo_args_with_env(&args, &envs).map_err(|e| format!("doctests for {name}: {e}"))?;
        let one = parse_test_results(&text);
        total.passed += one.passed;
        total.failed += one.failed;
        total.ignored += one.ignored;
        total.targets += one.targets;
        if one.passed > 0 || one.failed > 0 || one.ignored > 0 {
            print_test_results(&text);
        }
    }
    println!("workspace doctests: {} passed, {} failed, {} ignored ({} packages)", total.passed, total.failed, total.ignored, packages.len());
    if total.failed > 0 {
        return Err(format!("workspace doctests: {} test(s) failed", total.failed));
    }
    Ok(total)
}

/// Build a cargo argument list, inserting `--offline` before the first `--` separator
/// (so it stays a cargo flag, not a rustc arg) or appending it when there is none.
fn with_offline(offline: bool, base: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = base.iter().map(ToString::to_string).collect();
    if offline {
        let at = v.iter().position(|a| a == "--").unwrap_or(v.len());
        v.insert(at, "--offline".to_string());
    }
    v
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tea_xtask_{tag}_{}_{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Create a fresh, empty temp directory (used to isolate `TEA_CONFIG_DIR` during tests).
fn fresh_temp_dir(tag: &str) -> Result<PathBuf, String> {
    let dir = temp_dir(tag);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    Ok(dir)
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))
}

// ---------------------------------------------------------------------------
// release-check
// ---------------------------------------------------------------------------

fn online_requested(args: &[String]) -> bool {
    args.iter().any(|a| a == "--online") || std::env::var("TEA_XTASK_ONLINE").map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "on")).unwrap_or(false)
}

/// Parse the `- passed: N` / `- failed: M` counters emitted by the tea-eval Markdown report.
fn parse_eval_counts(text: &str) -> (Option<usize>, Option<usize>) {
    let mut passed = None;
    let mut failed = None;
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("- passed:") {
            passed = rest.trim().parse().ok();
        } else if let Some(rest) = l.strip_prefix("- failed:") {
            failed = rest.trim().parse().ok();
        }
    }
    (passed, failed)
}

fn release_check(args: &[String]) -> Result<(), String> {
    let offline = !online_requested(args);
    println!("release-check cargo mode: {}", if offline { "offline (default)" } else { "online" });

    // 1) formatting
    step("cargo fmt --all -- --check");
    run_cargo(&["fmt", "--all", "--", "--check"])?;

    // 2) clippy
    step("cargo clippy --workspace --all-targets --locked -- -D warnings");
    let clippy_args = with_offline(offline, &["clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"]);
    println!("$ cargo {}", clippy_args.join(" "));
    run_cargo_args(&clippy_args)?;

    // 3) workspace tests (tea-native runs separately with its own isolated TEA_CONFIG_DIR)
    // Isolate tests from the real `~/.tea` home: headless app instances save settings and
    // workspace state via `tea_config::default_config_dir()`, which would otherwise clobber
    // the user's `native-ui.json` and pollute `~/.tea/projects/` with temp workspaces.
    let ws_cfg = fresh_temp_dir("rc-workspace-cfg")?;
    let ws_args = with_offline(offline, &["test", "--locked", "--all-targets", "--workspace", "--exclude", "tea-native"]);
    let ws_res = run_test_step(
        "workspace tests",
        "workspace tests (excluding tea-native; TEA_CONFIG_DIR isolated)",
        &ws_args,
        &[("TEA_CONFIG_DIR", ws_cfg.display().to_string())],
    );
    let _ = std::fs::remove_dir_all(&ws_cfg);
    let ws_totals = ws_res?;

    // 4) workspace doctests (per package; see run_doctests for why not --workspace --doc)
    let doc_cfg = fresh_temp_dir("rc-doctest-cfg")?;
    let doc_res = run_doctests(offline, &doc_cfg);
    let _ = std::fs::remove_dir_all(&doc_cfg);
    let doc_totals = doc_res?;

    // 5) tea-eval mock scenarios (binary must exit 0 and report `failed: 0` on stdout)
    step("tea-eval (mock scenarios)");
    let eval_args = with_offline(offline, &["run", "--locked", "-q", "-p", "tea-eval"]);
    println!("$ cargo {}", eval_args.join(" "));
    let eval_refs: Vec<&str> = eval_args.iter().map(String::as_str).collect();
    let (eval_stdout, eval_stderr) = run_cargo_split(&eval_refs)?;
    for line in eval_stdout.lines().take(6) {
        println!("{line}");
    }
    let (eval_passed, eval_failed) = parse_eval_counts(&eval_stdout);
    if !eval_stdout.contains("failed: 0") || eval_failed != Some(0) || eval_passed.unwrap_or(0) == 0 {
        let mut combined = eval_stdout;
        combined.push_str(&eval_stderr);
        return Err(format!("eval: failures present (passed={eval_passed:?}, failed={eval_failed:?})\n{}", tail(&combined, 3000)));
    }
    println!("eval: all scenarios passed ({} passed, {} failed)", eval_passed.unwrap_or(0), eval_failed.unwrap_or(0));

    // 6) build te CLI + smoke
    step("build te CLI");
    let build_args = with_offline(offline, &["build", "--locked", "-q", "-p", "tea-cli"]);
    println!("$ cargo {}", build_args.join(" "));
    run_cargo_args(&build_args)?;
    let bin = target_dir()?.join("debug").join(exe_name("te"));
    if !bin.is_file() {
        return Err(format!("CLI binary not found at {}", bin.display()));
    }
    let ver = Command::new(&bin).arg("--version").output().map_err(|e| e.to_string())?;
    println!("{}", String::from_utf8_lossy(&ver.stdout).trim());

    step("CLI smoke (mock provider, temp workspace/config)");
    cli_smoke(&bin)?;
    println!("cli smoke: ok");

    // 7) native desktop UI tests with an isolated TEA_CONFIG_DIR
    let native_cfg = fresh_temp_dir("rc-native-cfg")?;
    let native_args = with_offline(offline, &["test", "--locked", "--all-targets", "-p", "tea-native"]);
    let native_res = run_test_step(
        "native desktop tests",
        "native desktop UI (tea-native incl. headless egui UI flow; TEA_CONFIG_DIR isolated)",
        &native_args,
        &[("TEA_CONFIG_DIR", native_cfg.display().to_string())],
    );
    let _ = std::fs::remove_dir_all(&native_cfg);
    let native_totals = native_res?;

    // 8) standalone plugin workspace (plugins/tea-audit is not part of the root workspace)
    let plugin_test_args = with_offline(offline, &["test", "--manifest-path", "plugins/tea-audit/Cargo.toml", "--locked"]);
    let plugin_totals = run_test_step("tea-audit plugin tests", "tea-audit plugin workspace tests (standalone Cargo.toml)", &plugin_test_args, &[])?;
    step("cargo clippy --manifest-path plugins/tea-audit/Cargo.toml --all-targets --locked -- -D warnings");
    let plugin_clippy =
        with_offline(offline, &["clippy", "--manifest-path", "plugins/tea-audit/Cargo.toml", "--all-targets", "--locked", "--", "-D", "warnings"]);
    println!("$ cargo {}", plugin_clippy.join(" "));
    run_cargo_args(&plugin_clippy)?;
    step("cargo fmt --manifest-path plugins/tea-audit/Cargo.toml -- --check");
    run_cargo(&["fmt", "--manifest-path", "plugins/tea-audit/Cargo.toml", "--", "--check"])?;

    // 9) docs consistency + 10) licenses
    docs_check()?;
    license_check()?;

    let mut total = TestTotals::default();
    for t in [ws_totals, doc_totals, native_totals, plugin_totals] {
        total.passed += t.passed;
        total.failed += t.failed;
        total.ignored += t.ignored;
        total.targets += t.targets;
    }
    println!();
    println!("release-check test totals: {} passed, {} failed, {} ignored ({} test targets)", total.passed, total.failed, total.ignored, total.targets);
    println!("RELEASE CHECK PASSED");
    Ok(())
}

fn run_cli(bin: &Path, cwd: &Path, cfg: &Path, args: &[&str], stdin_data: Option<&str>, env_remove: &[&str]) -> Result<(Option<i32>, String, String), String> {
    let mut cmd = Command::new(bin);
    cmd.args(args).current_dir(cwd).env("TEA_CONFIG_DIR", cfg).stdout(Stdio::piped()).stderr(Stdio::piped());
    for k in env_remove {
        cmd.env_remove(k);
    }
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn {}: {e}", bin.display()))?;
    if let Some(data) = stdin_data {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(data.as_bytes());
            let _ = stdin.flush();
        }
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    Ok((out.status.code(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string()))
}

fn cli_smoke(bin: &Path) -> Result<(), String> {
    let tmp = temp_dir("smoke");
    let cfg = tmp.join("cfg");
    let ws = tmp.join("ws");
    std::fs::create_dir_all(&cfg).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&ws).map_err(|e| e.to_string())?;
    let result = (|| -> Result<(), String> {
        // 1) mock run
        let (code, out, err) = run_cli(bin, &ws, &cfg, &["run", "--provider", "mock", "--task", "hello", "--no-plan", "--no-verify"], None, &[])?;
        if code != Some(0) || !out.contains("mock done") {
            return Err(format!("run mock failed (code {code:?}): {out}\n{err}"));
        }
        println!("{}", out.trim());

        // 2) doctor
        let (code, out, err) = run_cli(bin, &ws, &cfg, &["doctor"], None, &[])?;
        if code != Some(0) || !out.contains("sandbox:") {
            return Err(format!("doctor failed (code {code:?}): {out}\n{err}"));
        }

        // 3) TUI (piped stdin)
        let (code, out, err) = run_cli(bin, &ws, &cfg, &["tui", "--provider", "mock", "--no-plan", "--no-verify"], Some("hello\n/status\n/quit\n"), &[])?;
        if code != Some(0) || !out.contains("[finished") {
            return Err(format!("tui smoke failed (code {code:?}): {}\n{err}", tail(&out, 1500)));
        }

        // 4) sessions list + export
        let (code, out, err) = run_cli(bin, &ws, &cfg, &["sessions", "list", "--json"], None, &[])?;
        if code != Some(0) {
            return Err(format!("sessions list failed: {err}"));
        }
        let rows: Value = serde_json::from_str(out.trim()).map_err(|e| format!("sessions list JSON: {e}: {}", tail(&out, 400)))?;
        let sid = rows
            .as_array()
            .and_then(|arr| {
                arr.iter()
                    .find(|r| r.get("first_prompt").and_then(|p| p.as_str()).map(|s| !s.is_empty()).unwrap_or(false))
                    .and_then(|r| r.get("session").and_then(|s| s.as_str()))
            })
            .map(str::to_string)
            .ok_or_else(|| format!("sessions list: no session with a prompt found: {}", tail(&out, 600)))?;
        let (code, out, err) = run_cli(bin, &ws, &cfg, &["sessions", "export", &sid, "--json"], None, &[])?;
        if code != Some(0) || !out.contains("\"out\"") {
            return Err(format!("sessions export failed: {out}\n{err}"));
        }
        let html_path = ws.join(".tea").join("exports").join(format!("{sid}.html"));
        let html = std::fs::read_to_string(&html_path).map_err(|e| format!("export file {}: {e}", html_path.display()))?;
        if !html.contains("<!doctype html>") || !html.contains("Tea session export") {
            return Err("export HTML missing expected markers".into());
        }
        if html.contains("<script") {
            return Err("export must not contain scripts".into());
        }
        println!("sessions export: ok ({sid})");

        // 5) ab mock JSON shape
        let (code, out, err) = run_cli(bin, &ws, &cfg, &["ab", "--provider", "mock", "--json"], None, &[])?;
        if code != Some(0) {
            return Err(format!("ab mock failed: {err}"));
        }
        let d: Value = serde_json::from_str(out.trim()).map_err(|e| format!("ab JSON: {e}: {}", tail(&out, 400)))?;
        let arms = d.get("arms").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
        let repeat = d.get("repeat").and_then(|v| v.as_u64()).unwrap_or(0);
        let pairs = d.pointer("/paired/pairs").and_then(|v| v.as_u64()).unwrap_or(0);
        let both_fail = d.pointer("/paired/both_fail").and_then(|v| v.as_u64()).unwrap_or(0);
        if arms != 28 || repeat != 1 || pairs != 14 || both_fail != 14 {
            return Err(format!("ab mock shape unexpected: arms={arms} repeat={repeat} pairs={pairs} both_fail={both_fail}"));
        }

        // 6) ab without API key → exit code 2
        let (code, _, _) = run_cli(bin, &ws, &cfg, &["ab", "--provider", "deepseek"], None, &["DEEPSEEK_API_KEY", "TEA_API_KEY", "OPENAI_API_KEY"])?;
        if code != Some(2) {
            return Err(format!("ab without API key should exit 2, got {code:?}"));
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

// ---------------------------------------------------------------------------
// cli-smoke
// ---------------------------------------------------------------------------

/// Standalone CLI smoke gate used by CI: uses the `te` binary built by the preceding
/// `cargo build -p tea-cli` step (builds it offline when missing) and drives it with the
/// mock provider in a temp workspace/config.
fn cli_smoke_cmd() -> Result<(), String> {
    let bin = target_dir()?.join("debug").join(exe_name("te"));
    if !bin.is_file() {
        step("build te CLI");
        run_cargo(&["build", "--offline", "-q", "-p", "tea-cli"])?;
    }
    let bin = target_dir()?.join("debug").join(exe_name("te"));
    if !bin.is_file() {
        return Err(format!("CLI binary not found at {}", bin.display()));
    }
    let ver = Command::new(&bin).arg("--version").output().map_err(|e| e.to_string())?;
    println!("{}", String::from_utf8_lossy(&ver.stdout).trim());
    step("cli-smoke (mock provider, temp workspace/config)");
    cli_smoke(&bin)?;
    println!("cli smoke: ok");
    Ok(())
}

// ---------------------------------------------------------------------------
// docs-check
// ---------------------------------------------------------------------------

/// Parse `pub const SCENARIO_COUNT: usize = N;` from tea-eval's lib.rs.
fn parse_scenario_count(src: &str) -> Option<usize> {
    for line in src.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("pub const SCENARIO_COUNT: usize =") {
            let digits: String = rest.trim_start().chars().take_while(|c| c.is_ascii_digit()).collect();
            return digits.parse().ok();
        }
    }
    None
}

/// Collect `tea-*` crate names from the first fenced code block after the `项目结构`
/// heading in README.md. Each line contributes its first whitespace-delimited token
/// (after stripping an optional `crates/` prefix).
fn readme_structure_crates(readme: &str) -> Result<BTreeSet<String>, String> {
    let mut lines = readme.lines();
    let heading = lines
        .by_ref()
        .find(|l| l.trim_start().starts_with('#') && l.contains("项目结构"))
        .ok_or_else(|| "README.md: heading `项目结构` not found".to_string())?;
    let _ = heading;
    let mut in_block = false;
    let mut crates = BTreeSet::new();
    for line in lines {
        let t = line.trim_start();
        if !in_block {
            if t.starts_with("```") {
                in_block = true;
            }
            continue;
        }
        if t.starts_with("```") {
            return Ok(crates);
        }
        let token = t.split_whitespace().next().unwrap_or("");
        let token = token.strip_prefix("crates/").unwrap_or(token);
        if token.starts_with("tea-") {
            crates.insert(token.to_string());
        }
    }
    Err("README.md: unterminated code block after `项目结构`".into())
}

fn crate_dir_names(root: &Path) -> Result<BTreeSet<String>, String> {
    let dir = root.join("crates");
    let mut names = BTreeSet::new();
    for entry in std::fs::read_dir(&dir).map_err(|e| format!("read {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| format!("read_dir {}: {e}", dir.display()))?;
        let ft = entry.file_type().map_err(|e| format!("file_type {}: {e}", entry.path().display()))?;
        if ft.is_dir() {
            if let Some(name) = entry.file_name().to_str() {
                names.insert(name.to_string());
            }
        }
    }
    Ok(names)
}

const MOCK_SCENARIO_SUFFIX: &str = "个 mock 场景";

/// Find every `<digits> 个 mock 场景` occurrence in `text` as `(1-based line, value)`.
fn mock_scenario_mentions(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (idx, _) in text.match_indices(MOCK_SCENARIO_SUFFIX) {
        let before = text[..idx].trim_end();
        let bytes = before.as_bytes();
        let mut start = bytes.len();
        while start > 0 && bytes[start - 1].is_ascii_digit() {
            start -= 1;
        }
        if start == bytes.len() {
            continue;
        }
        if let Ok(value) = before[start..].parse::<usize>() {
            let line = text[..idx].bytes().filter(|&b| b == b'\n').count() + 1;
            out.push((line, value));
        }
    }
    out
}

const REQUIRED_DOCS: &[&str] = &[
    "CONTRIBUTING.md",
    "SECURITY.md",
    "AGENTS.md",
    "GLOSSARY.md",
    "docs/plans/TEA-PLAN.md",
    "docs/plans/TEA-STATE-MACHINES.md",
    "docs/plans/TEA-REQUIREMENTS.md",
    "docs/plans/HARNESS-ANALYSIS.md",
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct ShaEntry {
    name: String,
    sha256: String,
}

/// Parse `sha256sum` output lines: `<64hex> *<name>` or `<64hex>  <name>`.
fn parse_sha256sums(text: &str) -> Result<Vec<ShaEntry>, String> {
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let Some(ws) = line.char_indices().find(|(_, c)| c.is_whitespace()).map(|(i, _)| i) else {
            return Err(format!("SHA256SUMS.txt line {}: expected `<sha256> <name>`, got `{line}`", i + 1));
        };
        let (hash, rest) = line.split_at(ws);
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("SHA256SUMS.txt line {}: `{hash}` is not a 64-hex-digit sha256", i + 1));
        }
        let rest = rest.trim_start();
        let name = rest.strip_prefix('*').unwrap_or(rest).trim();
        if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
            return Err(format!("SHA256SUMS.txt line {}: invalid artifact name `{name}`", i + 1));
        }
        if !seen.insert(name.to_string()) {
            return Err(format!("SHA256SUMS.txt line {}: duplicate entry for `{name}`", i + 1));
        }
        entries.push(ShaEntry { name: name.to_string(), sha256: hash.to_ascii_lowercase() });
    }
    if entries.is_empty() {
        return Err("SHA256SUMS.txt has no entries".into());
    }
    Ok(entries)
}

/// Verify each SHA256SUMS entry exists in `release_dir` and hashes to the recorded value.
/// Returns `(name, bytes, sha256)` for verified files plus mismatch problems.
fn verify_sha256_entries(release_dir: &Path, entries: &[ShaEntry]) -> (Vec<(String, u64, String)>, Vec<String>) {
    let mut verified = Vec::new();
    let mut problems = Vec::new();
    for e in entries {
        let path = release_dir.join(&e.name);
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => match sha256_hex(&path) {
                Ok(actual) => {
                    if actual != e.sha256 {
                        problems.push(format!("{}: sha256 mismatch (recorded {}, actual {})", e.name, &e.sha256[..12], &actual[..12]));
                    } else {
                        verified.push((e.name.clone(), meta.len(), actual));
                    }
                }
                Err(err) => problems.push(format!("{}: {err}", e.name)),
            },
            Ok(_) => problems.push(format!("{}: not a regular file", path.display())),
            Err(_) => problems.push(format!("release/{}: listed in SHA256SUMS.txt but missing", e.name)),
        }
    }
    (verified, problems)
}

#[derive(Debug, Clone)]
struct BuildInfo {
    version: String,
    built_at_unix: u64,
    git_commit: String,
    git_dirty: bool,
    artifacts: Vec<ShaEntry>,
    artifact_bytes: BTreeMap<String, u64>,
}

fn parse_build_info(text: &str) -> Result<BuildInfo, String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("BUILD-INFO.json: invalid JSON: {e}"))?;
    let obj = value.as_object().ok_or_else(|| "BUILD-INFO.json: top-level must be an object".to_string())?;
    match obj.get("schema").and_then(|s| s.as_u64()) {
        Some(1) => {}
        other => return Err(format!("BUILD-INFO.json: schema must be 1, got {other:?}")),
    }
    let version = obj.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let built_at_unix = obj.get("built_at_unix").and_then(|v| v.as_u64()).ok_or_else(|| "BUILD-INFO.json: missing integer `built_at_unix`".to_string())?;
    let git_commit = obj.get("git_commit").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
    let git_dirty = obj.get("git_dirty").and_then(|v| v.as_bool()).ok_or_else(|| "BUILD-INFO.json: missing boolean `git_dirty`".to_string())?;
    let artifacts = obj.get("artifacts").and_then(|v| v.as_array()).ok_or_else(|| "BUILD-INFO.json: missing `artifacts` array".to_string())?;
    let mut entries = Vec::new();
    let mut artifact_bytes = BTreeMap::new();
    for (i, a) in artifacts.iter().enumerate() {
        let name = a.get("name").and_then(|v| v.as_str()).ok_or_else(|| format!("BUILD-INFO.json: artifacts[{i}].name missing"))?;
        let bytes = a.get("bytes").and_then(|v| v.as_u64()).ok_or_else(|| format!("BUILD-INFO.json: artifacts[{i}].bytes missing"))?;
        let sha256 = a.get("sha256").and_then(|v| v.as_str()).ok_or_else(|| format!("BUILD-INFO.json: artifacts[{i}].sha256 missing"))?;
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("BUILD-INFO.json: artifacts[{i}].sha256 is not 64 hex digits"));
        }
        if artifact_bytes.insert(name.to_string(), bytes).is_some() {
            return Err(format!("BUILD-INFO.json: duplicate artifact `{name}`"));
        }
        entries.push(ShaEntry { name: name.to_string(), sha256: sha256.to_ascii_lowercase() });
    }
    Ok(BuildInfo { version, built_at_unix, git_commit, git_dirty, artifacts: entries, artifact_bytes })
}

/// Compare BUILD-INFO.json artifacts with SHA256SUMS.txt entries and the on-disk file sizes.
fn compare_build_info(info: &BuildInfo, entries: &[ShaEntry], release_dir: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let expected: BTreeMap<&str, &str> = entries.iter().map(|e| (e.name.as_str(), e.sha256.as_str())).collect();
    let recorded: BTreeMap<&str, &str> = info.artifacts.iter().map(|e| (e.name.as_str(), e.sha256.as_str())).collect();
    for e in entries {
        match recorded.get(e.name.as_str()) {
            None => problems.push(format!("BUILD-INFO.json: missing artifact `{}` listed in SHA256SUMS.txt", e.name)),
            Some(sha) if *sha != e.sha256 => problems.push(format!("BUILD-INFO.json: `{}` sha256 differs from SHA256SUMS.txt", e.name)),
            Some(_) => {}
        }
        if let Some(&bytes) = info.artifact_bytes.get(&e.name) {
            if let Ok(meta) = std::fs::metadata(release_dir.join(&e.name)) {
                if meta.len() != bytes {
                    problems.push(format!("BUILD-INFO.json: `{}` bytes {} != file size {}", e.name, bytes, meta.len()));
                }
            }
        }
    }
    for a in &info.artifacts {
        if !expected.contains_key(a.name.as_str()) {
            problems.push(format!("BUILD-INFO.json: artifact `{}` is not listed in SHA256SUMS.txt", a.name));
        }
    }
    problems
}

fn check_readme_structure(root: &Path) -> Result<String, Vec<String>> {
    let readme = read_text(&root.join("README.md")).map_err(|e| vec![e])?;
    let listed = readme_structure_crates(&readme).map_err(|e| vec![e])?;
    let dirs = crate_dir_names(root).map_err(|e| vec![e])?;
    let missing: Vec<&str> = dirs.difference(&listed).map(String::as_str).collect();
    let extra: Vec<&str> = listed.difference(&dirs).map(String::as_str).collect();
    let mut problems = Vec::new();
    if !missing.is_empty() {
        problems.push(format!("README.md 项目结构 code block is missing crates: {}", missing.join(", ")));
    }
    if !extra.is_empty() {
        problems.push(format!("README.md 项目结构 code block lists names not present under crates/: {}", extra.join(", ")));
    }
    if problems.is_empty() {
        Ok(format!("{} crates listed", dirs.len()))
    } else {
        Err(problems)
    }
}

fn check_scenario_count(root: &Path) -> Result<String, Vec<String>> {
    let lib = read_text(&root.join("crates/tea-eval/src/lib.rs")).map_err(|e| vec![e])?;
    let Some(expected) = parse_scenario_count(&lib) else {
        return Err(vec!["crates/tea-eval/src/lib.rs: `pub const SCENARIO_COUNT: usize = N;` not found".into()]);
    };
    let readme = read_text(&root.join("README.md")).map_err(|e| vec![e])?;
    let mentions = mock_scenario_mentions(&readme);
    let mut problems = Vec::new();
    if mentions.is_empty() {
        problems.push(format!("README.md: no `<N> 个 mock 场景` mentions found (expected {expected})"));
    }
    for (line, value) in &mentions {
        if *value != expected {
            problems.push(format!("README.md:{line}: `{value} 个 mock 场景` != SCENARIO_COUNT {expected}"));
        }
    }
    if problems.is_empty() {
        Ok(format!("{} mention(s) match SCENARIO_COUNT={expected}", mentions.len()))
    } else {
        Err(problems)
    }
}

fn check_reports_indexed(root: &Path) -> Result<String, Vec<String>> {
    let dir = root.join("docs/reports");
    let readme = read_text(&root.join("README.md")).map_err(|e| vec![e])?;
    let index = read_text(&dir.join("README.md")).map_err(|e| vec![e])?;
    let mut reports = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(|e| vec![format!("read {}: {e}", dir.display())])? {
        let entry = entry.map_err(|e| vec![e.to_string()])?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("AB-REPORT") && name.ends_with(".md") {
            reports.push(name);
        }
    }
    reports.sort();
    let mut problems = Vec::new();
    for name in &reports {
        if !readme.contains(name.as_str()) {
            problems.push(format!("README.md does not mention docs/reports/{name}"));
        }
        if !index.contains(name.as_str()) {
            problems.push(format!("docs/reports/README.md does not mention {name}"));
        }
    }
    if problems.is_empty() {
        Ok(format!("{} AB-REPORT*.md files indexed in README.md and docs/reports/README.md", reports.len()))
    } else {
        Err(problems)
    }
}

fn check_required_docs(root: &Path) -> Result<String, Vec<String>> {
    let mut problems = Vec::new();
    for rel in REQUIRED_DOCS {
        let path = root.join(rel);
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => {
                if meta.len() == 0 {
                    problems.push(format!("{rel}: required document is empty"));
                } else {
                    match std::fs::read_to_string(&path) {
                        Ok(text) if text.trim().is_empty() => problems.push(format!("{rel}: required document is whitespace-only")),
                        Ok(_) => {}
                        Err(e) => problems.push(format!("{rel}: not readable UTF-8 text ({e})")),
                    }
                }
            }
            Ok(_) => problems.push(format!("{rel}: not a regular file")),
            Err(_) => problems.push(format!("{rel}: required document is missing")),
        }
    }
    if problems.is_empty() {
        Ok(format!("{} required docs present and non-empty", REQUIRED_DOCS.len()))
    } else {
        Err(problems)
    }
}

fn check_config_comments(root: &Path) -> Result<String, Vec<String>> {
    let rustfmt = read_text(&root.join("rustfmt.toml")).map_err(|e| vec![e])?;
    let clippy = read_text(&root.join("clippy.toml")).map_err(|e| vec![e])?;
    let mut problems = Vec::new();
    if rustfmt.contains("not enforced in CI") {
        problems.push("rustfmt.toml still says `not enforced in CI` (formatting is enforced in CI)".into());
    }
    if clippy.contains("advisory") {
        problems.push("clippy.toml still describes clippy as `advisory` (warnings are denied in CI)".into());
    }
    if problems.is_empty() {
        Ok("no stale advisory wording in rustfmt.toml / clippy.toml".into())
    } else {
        Err(problems)
    }
}

fn check_budgets_file(root: &Path) -> Result<String, Vec<String>> {
    let path = root.join("docs/perf/budgets.json");
    if !path.is_file() {
        return Ok("docs/perf/budgets.json absent (skipped)".into());
    }
    let text = read_text(&path).map_err(|e| vec![e])?;
    let value: Value = serde_json::from_str(&text).map_err(|e| vec![format!("docs/perf/budgets.json: invalid JSON: {e}")])?;
    match value.get("budgets").and_then(|b| b.as_object()) {
        Some(b) if !b.is_empty() => Ok(format!("docs/perf/budgets.json has {} budget entries", b.len())),
        Some(_) => Err(vec!["docs/perf/budgets.json: `budgets` object is empty".into()]),
        None => Err(vec!["docs/perf/budgets.json: missing object key `budgets`".into()]),
    }
}

fn check_release_manifest(root: &Path) -> Result<String, Vec<String>> {
    let release_dir = root.join("release");
    let sums_path = release_dir.join("SHA256SUMS.txt");
    if !sums_path.is_file() {
        return Ok("release/SHA256SUMS.txt absent (skipped)".into());
    }
    let entries = parse_sha256sums(&read_text(&sums_path).map_err(|e| vec![e])?).map_err(|e| vec![e])?;
    let (verified, mut problems) = verify_sha256_entries(&release_dir, &entries);
    let info_path = release_dir.join("BUILD-INFO.json");
    if info_path.is_file() {
        match read_text(&info_path).and_then(|t| parse_build_info(&t)) {
            Ok(info) => problems.extend(compare_build_info(&info, &entries, &release_dir)),
            Err(e) => problems.push(e),
        }
    }
    if problems.is_empty() {
        Ok(format!("{} release artifacts verified{}", verified.len(), if info_path.is_file() { " + BUILD-INFO.json" } else { "" }))
    } else {
        Err(problems)
    }
}

struct Checks {
    problems: Vec<String>,
    passed: usize,
    total: usize,
}

impl Checks {
    fn new() -> Self {
        Self { problems: Vec::new(), passed: 0, total: 0 }
    }

    fn section(&mut self, n: usize, title: &str, result: Result<String, Vec<String>>) {
        self.total += 1;
        match result {
            Ok(note) => {
                self.passed += 1;
                println!("[{n}/7] {title}: ok{}", if note.is_empty() { String::new() } else { format!(" — {note}") });
            }
            Err(msgs) => {
                println!("[{n}/7] {title}: FAIL");
                for m in &msgs {
                    println!("    - {m}");
                }
                self.problems.extend(msgs);
            }
        }
    }
}

fn docs_check() -> Result<(), String> {
    step("docs-check");
    let root = repo_root();
    let mut checks = Checks::new();
    checks.section(1, "README 项目结构 vs crates/", check_readme_structure(&root));
    checks.section(2, "README `<N> 个 mock 场景` vs SCENARIO_COUNT", check_scenario_count(&root));
    checks.section(3, "docs/reports/AB-REPORT*.md indexed in README.md + docs/reports/README.md", check_reports_indexed(&root));
    checks.section(4, "required non-empty docs", check_required_docs(&root));
    checks.section(5, "rustfmt.toml / clippy.toml wording", check_config_comments(&root));
    checks.section(6, "docs/perf/budgets.json (if present)", check_budgets_file(&root));
    checks.section(7, "release/SHA256SUMS.txt (+ BUILD-INFO.json if present)", check_release_manifest(&root));
    if checks.problems.is_empty() {
        println!("docs-check: PASS ({}/{} checks)", checks.passed, checks.total);
        Ok(())
    } else {
        Err(format!(
            "docs-check failed: {} problem(s):\n{}",
            checks.problems.len(),
            checks.problems.iter().map(|p| format!("  - {p}")).collect::<Vec<_>>().join("\n")
        ))
    }
}

// ---------------------------------------------------------------------------
// license-check
// ---------------------------------------------------------------------------

/// SPDX license identifiers (plus the permissive `LLVM-exception`) accepted for
/// third-party crates without extra review.
const ALLOWED_LICENSE_TOKENS: &[&str] = &[
    "MIT",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "Unicode-3.0",
    "Unicode-DFS-2016",
    "MPL-2.0",
    "CC0-1.0",
    "BSL-1.0",
    "CDLA-Permissive-2.0",
    "Unlicense",
    "0BSD",
    "MIT-0",
    // `Apache-2.0 WITH LLVM-exception` (rustix, linux-raw-sys, wasi): the LLVM
    // exception is permissive and OSI-approved; the license itself is Apache-2.0.
    "LLVM-exception",
];

/// Reviewed packages whose manifest license expression is not covered token-by-token by
/// [`ALLOWED_LICENSE_TOKENS`]: `(package name, exact license expression, reason)`.
/// Exceptions are matched on both name and the exact expression, so a license change
/// forces a fresh review. GPL/AGPL/LGPL/SSPL tokens remain denied for every package
/// that is not explicitly listed here.
const LICENSE_EXCEPTIONS: &[(&str, &str, &str)] = &[
    (
        "epaint_default_fonts",
        "(MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0",
        "egui default UI font assets only (no executable code); OFL-1.1 and Ubuntu-font-1.0 are permissive font licenses and the fonts are redistributed unmodified",
    ),
    (
        "self_cell",
        "Apache-2.0 OR GPL-2.0-only",
        "dual-licensed: we elect Apache-2.0; GPL-2.0-only appears only as the alternative",
    ),
    (
        "r-efi",
        "MIT OR Apache-2.0 OR LGPL-2.1-or-later",
        "triple-licensed: we elect MIT / Apache-2.0; LGPL-2.1-or-later appears only as the alternative",
    ),
];

/// Split an SPDX license expression (`(MIT OR Apache-2.0) AND Unicode-3.0`,
/// `MIT/Apache-2.0`, `Apache-2.0 WITH LLVM-exception`) into license tokens.
/// Operators (`OR`, `AND`, `WITH`), parentheses and slashes act as separators.
fn spdx_tokens(expr: &str) -> Vec<String> {
    fn flush(cur: &mut String, tokens: &mut Vec<String>) {
        if cur.is_empty() {
            return;
        }
        let tok = std::mem::take(cur);
        if !tok.eq_ignore_ascii_case("OR") && !tok.eq_ignore_ascii_case("AND") && !tok.eq_ignore_ascii_case("WITH") {
            tokens.push(tok);
        }
    }
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in expr.chars() {
        if ch.is_whitespace() || matches!(ch, '(' | ')' | '/') {
            flush(&mut cur, &mut tokens);
        } else {
            cur.push(ch);
        }
    }
    flush(&mut cur, &mut tokens);
    tokens
}

fn is_denied_license_token(tok: &str) -> bool {
    let upper = tok.to_ascii_uppercase();
    upper.contains("GPL") || upper.contains("SSPL")
}

fn license_exception_reason(name: &str, license: &str) -> Option<&'static str> {
    LICENSE_EXCEPTIONS.iter().find(|(n, l, _)| *n == name && *l == license).map(|(_, _, reason)| *reason)
}

/// True when the `[package]` table of a Cargo.toml text declares `license`,
/// `license-file` or a `license*.workspace = true` inheritance.
fn manifest_declares_license(toml_text: &str) -> bool {
    let mut in_package = false;
    for line in toml_text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_package = l == "[package]";
            continue;
        }
        if !in_package || l.starts_with('#') || !l.contains('=') {
            continue;
        }
        let key = l.split('=').next().unwrap_or("").trim();
        if key == "license" || key.starts_with("license-") || key.starts_with("license_") || key.starts_with("license.") {
            return true;
        }
    }
    false
}

fn load_cargo_metadata() -> Result<Value, String> {
    // `--locked` keeps the scan reproducible against the committed Cargo.lock. Offline is
    // tried first (local dev); on a fresh CI checkout `cargo metadata` also resolves
    // target-specific crates (e.g. accesskit_macos on Linux), so retry online with the
    // same lockfile when an offline lookup is missing a crate. A stale lockfile is still
    // tolerated as a last-resort unlocked read with a visible note.
    let attempts: [(&[&str], &str); 4] = [
        (&["metadata", "--format-version", "1", "--locked", "--offline"], ""),
        (
            &["metadata", "--format-version", "1", "--locked"],
            "note: offline cargo metadata failed (missing target-specific crates?); retrying online with --locked",
        ),
        (&["metadata", "--format-version", "1", "--offline"], "note: `cargo metadata --locked` failed; retrying without --locked"),
        (&["metadata", "--format-version", "1"], "note: `cargo metadata --locked` failed; retrying unlocked online"),
    ];
    let mut last_err = String::new();
    for (args, note) in attempts {
        let (ok, stdout, stderr) = run_cargo_capture(args)?;
        if ok {
            if !note.is_empty() {
                println!("{note}");
            }
            return serde_json::from_str(&stdout).map_err(|e| format!("cargo metadata JSON: {e}"));
        }
        if !note.is_empty() {
            println!("{note}");
            if let Some(line) = stderr.lines().find(|l| !l.trim().is_empty()) {
                println!("      {}", line.trim());
            }
        }
        last_err = stderr;
    }
    Err(format!("cargo metadata failed:\n{}", tail(&last_err, 4000)))
}

fn license_check() -> Result<(), String> {
    step("license-check");
    let root = repo_root();
    let metadata = load_cargo_metadata()?;
    let packages = metadata.get("packages").and_then(|v| v.as_array()).ok_or_else(|| "cargo metadata: missing `packages` array".to_string())?;

    let mut problems: Vec<String> = Vec::new();
    let mut member_count = 0usize;
    let mut registry_count = 0usize;
    let mut other_external = 0usize;
    let mut allowed_expr_count = 0usize;
    let mut used_exceptions: BTreeMap<String, (String, &'static str, usize)> = BTreeMap::new();
    let mut token_counts: BTreeMap<String, usize> = BTreeMap::new();

    for pkg in packages {
        let Some(obj) = pkg.as_object() else { continue };
        let name = obj.get("name").and_then(|v| v.as_str()).unwrap_or("<unknown>");
        let version = obj.get("version").and_then(|v| v.as_str()).unwrap_or("?");
        let source = obj.get("source").and_then(|v| v.as_str());
        let license = obj.get("license").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let license_file = obj.get("license_file").and_then(|v| v.as_str()).map(str::to_string);
        let manifest_dir = obj.get("manifest_path").and_then(|v| v.as_str()).map(Path::new).and_then(Path::parent).map(Path::to_path_buf);

        match source {
            None => {
                member_count += 1;
                let has_license = !license.is_empty();
                let has_license_file = license_file.as_deref().map(|f| !f.trim().is_empty()).unwrap_or(false);
                if !has_license && !has_license_file {
                    problems.push(format!("workspace member {name} {version}: declares neither `license` nor `license_file`"));
                }
                if let Some(file) = license_file.as_deref().filter(|f| !f.trim().is_empty()) {
                    let exists = manifest_dir.as_ref().map(|dir| dir.join(file).is_file()).unwrap_or(false);
                    if !exists {
                        problems.push(format!(
                            "workspace member {name} {version}: license_file `{file}` does not exist relative to {}",
                            manifest_dir.as_ref().map(|d| d.display().to_string()).unwrap_or_else(|| "?".into())
                        ));
                    }
                }
            }
            Some(src) if src.contains("crates.io") => {
                registry_count += 1;
                if license.is_empty() {
                    problems.push(format!("crates.io package {name} {version}: empty/missing `license` field"));
                    continue;
                }
                if let Some(reason) = license_exception_reason(name, &license) {
                    let entry = used_exceptions.entry(name.to_string()).or_insert_with(|| (license.clone(), reason, 0));
                    entry.2 += 1;
                    continue;
                }
                let tokens = spdx_tokens(&license);
                if tokens.is_empty() {
                    problems.push(format!("crates.io package {name} {version}: license `{license}` has no SPDX tokens"));
                    continue;
                }
                let mut pkg_ok = true;
                for tok in &tokens {
                    if is_denied_license_token(tok) {
                        problems.push(format!("crates.io package {name} {version}: denied license token `{tok}` in `{license}`"));
                        pkg_ok = false;
                    } else if !ALLOWED_LICENSE_TOKENS.contains(&tok.as_str()) {
                        problems.push(format!("crates.io package {name} {version}: license token `{tok}` (from `{license}`) is not in the allowlist"));
                        pkg_ok = false;
                    }
                }
                if pkg_ok {
                    allowed_expr_count += 1;
                    for tok in &tokens {
                        *token_counts.entry(tok.clone()).or_insert(0) += 1;
                    }
                }
            }
            Some(_) => {
                // Non-registry external package (git/path outside the workspace): still
                // require a declared license.
                other_external += 1;
                if license.is_empty() {
                    problems.push(format!("external package {name} {version}: empty/missing `license` field"));
                }
            }
        }
    }

    // plugins/tea-audit is a standalone workspace (absent from the root cargo metadata),
    // so its manifest license declaration is checked directly.
    let plugin_manifest = root.join("plugins").join("tea-audit").join("Cargo.toml");
    match read_text(&plugin_manifest) {
        Ok(text) => {
            if !manifest_declares_license(&text) {
                problems.push(
                    "plugins/tea-audit/Cargo.toml: `[package]` must declare `license` or `license-file` (e.g. `license = \"LicenseRef-MITNC-1.0-NC\"`)".into(),
                );
            }
        }
        Err(e) => problems.push(format!("plugins/tea-audit/Cargo.toml: {e}")),
    }

    println!(
        "scanned {} packages from cargo metadata: {} workspace members, {} crates.io, {} other external",
        packages.len(),
        member_count,
        registry_count,
        other_external
    );
    println!("crates.io license expressions allowed by allowlist: {allowed_expr_count}");
    println!("license exceptions used: {}", used_exceptions.len());
    for (name, (license, reason, count)) in &used_exceptions {
        println!("  - {name} x{count}: `{license}` — {reason}");
    }
    if !token_counts.is_empty() {
        let breakdown: Vec<String> = token_counts.iter().map(|(t, c)| format!("{t}={c}")).collect();
        println!("allowed tokens: {}", breakdown.join(", "));
    }

    if !problems.is_empty() {
        println!("license-check: FAIL ({} problem(s))", problems.len());
        return Err(format!(
            "license-check failed: {} problem(s):\n{}",
            problems.len(),
            problems.iter().map(|p| format!("  - {p}")).collect::<Vec<_>>().join("\n")
        ));
    }
    println!("license-check: PASS");
    Ok(())
}

// ---------------------------------------------------------------------------
// perf-check
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct PerfSample {
    label: String,
    frames: usize,
    min_ms: f64,
    median_ms: f64,
    p90_ms: f64,
    max_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PerfBudget {
    max_median_ms: Option<f64>,
    max_p90_ms: Option<f64>,
}

fn parse_ms(value: &str) -> Option<f64> {
    let n = value.strip_suffix("ms")?;
    let x = n.parse::<f64>().ok()?;
    (x.is_finite() && x >= 0.0).then_some(x)
}

/// Parse `PERF <label>: frames=N min=Xms median=Yms p90=Zms max=Wms`.
/// Labels may contain spaces; the other `PERF <label> input: ...` diagnostic lines
/// (and `PERF truncate_width[...]` lines without `frames=`) return `None`.
fn parse_perf_line(line: &str) -> Option<PerfSample> {
    let rest = line.trim().strip_prefix("PERF ")?;
    let (label, stats) = rest.split_once(':')?;
    let label = label.trim();
    if label.is_empty() {
        return None;
    }
    let mut frames: Option<usize> = None;
    let mut min_ms: Option<f64> = None;
    let mut median_ms: Option<f64> = None;
    let mut p90_ms: Option<f64> = None;
    let mut max_ms: Option<f64> = None;
    for tok in stats.split_whitespace() {
        let (key, value) = tok.split_once('=')?;
        match key {
            "frames" => frames = Some(value.parse::<usize>().ok()?),
            "min" => min_ms = Some(parse_ms(value)?),
            "median" => median_ms = Some(parse_ms(value)?),
            "p90" => p90_ms = Some(parse_ms(value)?),
            "max" => max_ms = Some(parse_ms(value)?),
            _ => {}
        }
    }
    Some(PerfSample { label: label.to_string(), frames: frames?, min_ms: min_ms?, median_ms: median_ms?, p90_ms: p90_ms?, max_ms: max_ms? })
}

/// Parse docs/perf/budgets.json: `{"schema":1,"budgets":{"<label>":{"max_median_ms":N,"max_p90_ms":N}}}`.
fn parse_budgets(text: &str) -> Result<BTreeMap<String, PerfBudget>, String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("budgets.json: invalid JSON: {e}"))?;
    let obj = value.as_object().ok_or_else(|| "budgets.json: top-level must be a JSON object".to_string())?;
    match obj.get("schema") {
        Some(Value::Number(n)) if n.as_u64() == Some(1) => {}
        Some(other) => return Err(format!("budgets.json: `schema` must be 1, got {other}")),
        None => return Err("budgets.json: missing `schema` (expected 1)".into()),
    }
    let budgets = obj.get("budgets").and_then(|b| b.as_object()).ok_or_else(|| "budgets.json: missing object key `budgets`".to_string())?;
    if budgets.is_empty() {
        return Err("budgets.json: `budgets` object is empty".into());
    }
    let mut out = BTreeMap::new();
    for (label, spec) in budgets {
        let spec = spec.as_object().ok_or_else(|| format!("budgets.json: budget `{label}` must be an object"))?;
        let mut budget = PerfBudget { max_median_ms: None, max_p90_ms: None };
        for (key, raw) in spec {
            let n = raw.as_f64().ok_or_else(|| format!("budgets.json: `{label}.{key}` must be a number"))?;
            if !n.is_finite() || n < 0.0 {
                return Err(format!("budgets.json: `{label}.{key}` must be a non-negative finite number"));
            }
            match key.as_str() {
                "max_median_ms" => budget.max_median_ms = Some(n),
                "max_p90_ms" => budget.max_p90_ms = Some(n),
                other => return Err(format!("budgets.json: budget `{label}` has unknown field `{other}`")),
            }
        }
        if budget.max_median_ms.is_none() && budget.max_p90_ms.is_none() {
            return Err(format!("budgets.json: budget `{label}` needs `max_median_ms` and/or `max_p90_ms`"));
        }
        out.insert(label.clone(), budget);
    }
    Ok(out)
}

/// Enforce budgets: every emitted sample needs a budget entry, every budget entry needs an
/// emitted sample, and median/p90 must not exceed their maxima. Returns violations.
fn evaluate_perf(samples: &[PerfSample], budgets: &BTreeMap<String, PerfBudget>) -> Vec<String> {
    let mut violations = Vec::new();
    if samples.is_empty() {
        violations.push("no `PERF <label>: frames=... median=... p90=...` lines were emitted by perf_bench".to_string());
    }
    let mut emitted: BTreeSet<&str> = BTreeSet::new();
    for s in samples {
        emitted.insert(s.label.as_str());
        let Some(budget) = budgets.get(&s.label) else {
            violations.push(format!("{}: emitted by perf_bench but has no entry in docs/perf/budgets.json", s.label));
            continue;
        };
        if let Some(max) = budget.max_median_ms {
            if s.median_ms > max {
                violations.push(format!("{}: median {:.3}ms > max_median_ms {:.3}ms", s.label, s.median_ms, max));
            }
        }
        if let Some(max) = budget.max_p90_ms {
            if s.p90_ms > max {
                violations.push(format!("{}: p90 {:.3}ms > max_p90_ms {:.3}ms", s.label, s.p90_ms, max));
            }
        }
    }
    for label in budgets.keys() {
        if !emitted.contains(label.as_str()) {
            violations.push(format!("{label}: budget entry in docs/perf/budgets.json but the label was not emitted by perf_bench"));
        }
    }
    violations
}

fn budget_note(b: &PerfBudget) -> String {
    let mut parts = Vec::new();
    if let Some(m) = b.max_median_ms {
        parts.push(format!("median<={m:.2}ms"));
    }
    if let Some(p) = b.max_p90_ms {
        parts.push(format!("p90<={p:.2}ms"));
    }
    parts.join(" ")
}

fn perf_check(args: &[String]) -> Result<(), String> {
    let report_only = args.iter().any(|a| a == "--report-only");
    if let Some(bad) = args.iter().find(|a| a.as_str() != "--report-only") {
        return Err(format!("unknown perf-check argument `{bad}` (supported: --report-only)"));
    }

    // Load and validate budgets before the (slow) release build/bench run so a missing or
    // malformed budgets file fails fast in enforcing mode.
    let budgets_path = repo_root().join("docs").join("perf").join("budgets.json");
    let budgets = if budgets_path.is_file() { Some(parse_budgets(&read_text(&budgets_path)?)?) } else { None };
    if !report_only && budgets.is_none() {
        return Err(format!("docs/perf/budgets.json is missing (expected at {}); use `perf-check --report-only` to skip enforcement", budgets_path.display()));
    }

    step(if report_only {
        "perf-check --report-only (release perf_bench, enforcement skipped)"
    } else {
        "perf-check (release perf_bench vs docs/perf/budgets.json)"
    });
    let text = run_cargo(&["test", "--release", "--offline", "--locked", "-p", "tea-native", "perf_bench", "--", "--ignored", "--nocapture"])?;
    let samples: Vec<PerfSample> = text.lines().filter_map(parse_perf_line).collect();

    println!();
    println!("{:<24} {:>6} {:>9} {:>10} {:>9} {:>9}  budget", "label", "frames", "min(ms)", "median(ms)", "p90(ms)", "max(ms)");
    for s in &samples {
        let note = match budgets.as_ref().and_then(|b| b.get(&s.label)) {
            Some(b) => budget_note(b),
            None if budgets.is_some() => "MISSING".to_string(),
            None => "-".to_string(),
        };
        println!("{:<24} {:>6} {:>9.3} {:>10.3} {:>9.3} {:>9.3}  {}", s.label, s.frames, s.min_ms, s.median_ms, s.p90_ms, s.max_ms, note);
    }
    println!();

    if report_only {
        if let Some(budgets) = &budgets {
            let violations = evaluate_perf(&samples, budgets);
            if violations.is_empty() {
                println!("perf-check (report-only): samples satisfy docs/perf/budgets.json");
            } else {
                println!("perf-check (report-only): {} budget violation(s) (not enforced):", violations.len());
                for v in &violations {
                    println!("  - {v}");
                }
            }
        } else {
            println!("perf-check (report-only): docs/perf/budgets.json is absent; no budgets to compare");
        }
        println!("perf-check: report-only PASS ({} sample(s) collected)", samples.len());
        return Ok(());
    }

    let Some(budgets) = budgets else {
        return Err(format!("docs/perf/budgets.json is missing (expected at {}); use `perf-check --report-only` to skip enforcement", budgets_path.display()));
    };
    let violations = evaluate_perf(&samples, &budgets);
    if !violations.is_empty() {
        println!("perf-check: FAIL with {} violation(s):", violations.len());
        for v in &violations {
            println!("  - {v}");
        }
        return Err(format!(
            "perf-check failed with {} violation(s):\n{}",
            violations.len(),
            violations.iter().map(|v| format!("  - {v}")).collect::<Vec<_>>().join("\n")
        ));
    }
    println!("perf-check: PASS ({} samples within budgets)", samples.len());
    Ok(())
}

// ---------------------------------------------------------------------------
// release-verify
// ---------------------------------------------------------------------------

fn release_verify() -> Result<(), String> {
    step("release-verify");
    let root = repo_root();
    let release_dir = root.join("release");
    let sums_path = release_dir.join("SHA256SUMS.txt");
    if !sums_path.is_file() {
        return Err(format!("missing {} (run `cargo xtask package-installer` first)", sums_path.display()));
    }
    let entries = parse_sha256sums(&read_text(&sums_path)?)?;
    let (verified, mut problems) = verify_sha256_entries(&release_dir, &entries);

    println!("{:<48} {:>12}  sha256", "artifact", "bytes");
    for (name, bytes, sha) in &verified {
        println!("{:<48} {:>12}  {}…", name, bytes, &sha[..16.min(sha.len())]);
    }
    for p in &problems {
        println!("  ERROR: {p}");
    }

    let info_path = release_dir.join("BUILD-INFO.json");
    if info_path.is_file() {
        match read_text(&info_path).and_then(|t| parse_build_info(&t)) {
            Ok(info) => {
                problems.extend(compare_build_info(&info, &entries, &release_dir));
                println!(
                    "BUILD-INFO.json: version={} built_at_unix={} git_commit={} git_dirty={}",
                    info.version, info.built_at_unix, info.git_commit, info.git_dirty
                );
            }
            Err(e) => problems.push(e),
        }
    } else {
        println!("BUILD-INFO.json: absent (optional)");
    }

    if !problems.is_empty() {
        return Err(format!(
            "release-verify failed with {} problem(s):\n{}",
            problems.len(),
            problems.iter().map(|p| format!("  - {p}")).collect::<Vec<_>>().join("\n")
        ));
    }
    println!("release-verify: PASS ({} artifacts verified{})", verified.len(), if info_path.is_file() { " + BUILD-INFO.json" } else { "" });
    Ok(())
}

// ---------------------------------------------------------------------------
// package-installer
// ---------------------------------------------------------------------------

/// NSIS installer script template (per-user, no admin). `{VERSION}`, `{SRCDIR}`, `{ICON}`,
/// `{HEADER_BMP}`, `{WELCOME_BMP}`, `{LICENSE_PAGE}`, `{OUTFILE}` are replaced with Windows paths.
///
/// The look is "Tea green": mint page/header band (`MUI_BGCOLOR`), deep-green text,
/// the green script-"Tea" tile in the header strip and on the Welcome/Finish side panel
/// (bitmaps generated by `installer_art.rs`), localized Welcome/Finish texts, a
/// "Launch Tea" checkbox and a project link on the Finish page, and a per-monitor
/// DPI-aware manifest so text stays crisp at 125%/150% scaling.
///
/// Right after Welcome, the license page shows the six-language agreement (Simplified
/// Chinese first, then English, German, French, Korean and Japanese; see
/// `installer_license`) with a mandatory "I agree" checkbox (`MUI_LICENSEPAGE_CHECKBOX`):
/// the Next button stays disabled until the box is ticked, so the user cannot continue
/// installing without accepting the agreement.
#[cfg_attr(not(windows), allow(dead_code))]
const NSIS_TEMPLATE: &str = r#"; Tea - pure-Rust native desktop installer (NSIS, per-user, no admin rights).
; Generated by `cargo xtask package-installer`.
; Registry layout matches the previous installer (HKCU\Software\Tea\Tea default value
; = install dir, uninstall entry HKCU\...\Uninstall\Tea) so upgrades replace cleanly.

Unicode true
ManifestDPIAware true
ManifestDPIAwareness PerMonitorV2
!include "MUI2.nsh"

Name "Tea"
OutFile "{OUTFILE}"
InstallDir "$LOCALAPPDATA\Tea"
InstallDirRegKey HKCU "Software\Tea\Tea" ""
RequestExecutionLevel user
SetCompressor /SOLID lzma
BrandingText "Tea - Coding agent harness"

; File properties (right-click -> Details)
VIProductVersion "{VERSION}.0"
VIAddVersionKey /LANG=2052 "ProductName" "Tea"
VIAddVersionKey /LANG=2052 "FileDescription" "Tea 安装程序"
VIAddVersionKey /LANG=2052 "FileVersion" "{VERSION}"
VIAddVersionKey /LANG=2052 "LegalCopyright" "Muguet"
VIAddVersionKey /LANG=1033 "ProductName" "Tea"
VIAddVersionKey /LANG=1033 "FileDescription" "Tea Setup"
VIAddVersionKey /LANG=1033 "FileVersion" "{VERSION}"
VIAddVersionKey /LANG=1033 "LegalCopyright" "Muguet"

; ---- Brand look ----
!define MUI_ICON "{ICON}"
!define MUI_UNICON "{ICON}"
!define MUI_BGCOLOR "EAF8ED"
!define MUI_TEXTCOLOR "14532D"
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_BITMAP "{HEADER_BMP}"
!define MUI_WELCOMEFINISHPAGE_BITMAP "{WELCOME_BMP}"
!define MUI_ABORTWARNING

; ---- Localized texts (LangString language ids: 2052 = Simplified Chinese, 1033 = English) ----
LangString TeaWelcomeTitle 2052 "欢迎安装 Tea"
LangString TeaWelcomeTitle 1033 "Welcome to Tea Setup"
LangString TeaWelcomeText 2052 "Tea 是一款用 Rust 编写的编码与办公 Agent harness，也是纯 Rust 原生桌面 IDE。$\r$\n$\r$\n无需管理员权限：程序安装到你的用户目录，并创建桌面与开始菜单快捷方式。$\r$\n$\r$\n点击「下一步」继续。"
LangString TeaWelcomeText 1033 "Tea is a coding and office agent harness written in Rust, and a pure-Rust native desktop IDE.$\r$\n$\r$\nNo administrator rights needed: it installs into your user profile and creates desktop and Start Menu shortcuts.$\r$\n$\r$\nClick Next to continue."
LangString TeaFinishTitle 2052 "Tea 已准备就绪"
LangString TeaFinishTitle 1033 "Tea is ready"
LangString TeaFinishText 2052 "Tea {VERSION} 已安装到你的电脑。$\r$\n$\r$\n之后可以从桌面或开始菜单的 Tea 快捷方式启动；保持下方选项勾选即可在完成时立即运行。"
LangString TeaFinishText 1033 "Tea {VERSION} has been installed.$\r$\n$\r$\nLaunch it later from the desktop or Start Menu shortcut, or keep the option below checked to run it now."
LangString TeaRunText 2052 "立即运行 Tea"
LangString TeaRunText 1033 "Launch Tea now"
LangString TeaLicenseCheckbox 2052 "我已阅读并同意以上许可协议的全部条款"
LangString TeaLicenseCheckbox 1033 "I have read and agree to all the terms of the license agreement above"

; ---- Pages ----
!define MUI_WELCOMEPAGE_TITLE "$(TeaWelcomeTitle)"
!define MUI_WELCOMEPAGE_TEXT "$(TeaWelcomeText)"
!insertmacro MUI_PAGE_WELCOME
; License agreement page (six languages, Simplified Chinese first): the mandatory
; checkbox keeps the Next button disabled until the user agrees, so installing is
; impossible without accepting the license.
!define MUI_LICENSEPAGE_CHECKBOX
!define MUI_LICENSEPAGE_CHECKBOX_TEXT "$(TeaLicenseCheckbox)"
!insertmacro MUI_PAGE_LICENSE "{LICENSE_PAGE}"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_NOAUTOCLOSE
!define MUI_FINISHPAGE_TITLE "$(TeaFinishTitle)"
!define MUI_FINISHPAGE_TEXT "$(TeaFinishText)"
!define MUI_FINISHPAGE_RUN "$INSTDIR\tea-native.exe"
!define MUI_FINISHPAGE_RUN_TEXT "$(TeaRunText)"
!define MUI_FINISHPAGE_LINK "github.com/JiuQing1134/tea"
!define MUI_FINISHPAGE_LINK_LOCATION "https://github.com/JiuQing1134/tea"
!define MUI_FINISHPAGE_LINK_COLOR "1D6B41"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Tea"

Section "Tea" SecMain
  SectionIn RO
  SetOutPath "$INSTDIR"
  File "{SRCDIR}\tea-native.exe"
  File "{SRCDIR}\te.exe"
  File "{SRCDIR}\tea-mcp-bridge.exe"
  File "/oname=tea.ico" "{ICON}"
  File "{SRCDIR}\LICENSE.txt"
  ; Remove files left by the old (Tauri/WebView2, blue-icon) build so an upgrade never
  ; keeps the legacy executable next to the native one. Deleted after the new files are
  ; in place so an aborted (e.g. app-still-running) upgrade never removes them first.
  Delete "$INSTDIR\tea-desktop.exe"
  Delete "$INSTDIR\WebView2Loader.dll"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "Software\Tea\Tea" "" "$INSTDIR"
  CreateDirectory "$SMPROGRAMS\Tea"
  ; The old installer left a Tea.lnk directly under Programs (pointing at the legacy
  ; exe); remove it so the new Start Menu folder shortcut is the only one.
  Delete "$SMPROGRAMS\Tea.lnk"
  CreateShortcut "$SMPROGRAMS\Tea\Tea.lnk" "$INSTDIR\tea-native.exe" "" "$INSTDIR\tea.ico" 0
  CreateShortcut "$SMPROGRAMS\Tea\Uninstall.lnk" "$INSTDIR\uninstall.exe" "" "$INSTDIR\tea.ico" 0
  ; (Re)create the desktop shortcut so it always targets the native exe with the green
  ; Tea icon - also when an old shortcut to tea-desktop.exe is still present.
  CreateShortcut "$DESKTOP\Tea.lnk" "$INSTDIR\tea-native.exe" "" "$INSTDIR\tea.ico" 0
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "Tea"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "{VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\tea-native.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "MainBinaryName" "tea-native.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "Tea"
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" 62000
  ; Tell the shell that file associations/icons changed so cached icons in Explorer and the
  ; Start menu reload the new tea.ico (a pinned taskbar button can keep its cached
  ; bitmap until Explorer restarts or the app is re-pinned).
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\tea-native.exe"
  Delete "$INSTDIR\te.exe"
  Delete "$INSTDIR\tea-mcp-bridge.exe"
  Delete "$INSTDIR\tea.ico"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\uninstall.exe"
  ; files left over from the previous (Tauri/WebView2) build, if upgrading over it
  Delete "$INSTDIR\WebView2Loader.dll"
  Delete "$INSTDIR\tea-desktop.exe"
  RMDir "$INSTDIR"
  Delete "$DESKTOP\Tea.lnk"
  Delete "$SMPROGRAMS\Tea.lnk"
  Delete "$SMPROGRAMS\Tea\Tea.lnk"
  Delete "$SMPROGRAMS\Tea\Uninstall.lnk"
  RMDir "$SMPROGRAMS\Tea"
  DeleteRegKey HKCU "${UNINST_KEY}"
  DeleteRegKey HKCU "Software\Tea"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd
"#;

#[cfg(windows)]
fn find_makensis() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("MAKENSIS") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        cands.push(PathBuf::from(&local).join("tauri").join("NSIS-3.13").join("Bin").join("makensis.exe"));
        cands.push(PathBuf::from(&local).join("tauri").join("NSIS").join("Bin").join("makensis.exe"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles(x86)") {
        cands.push(PathBuf::from(&pf).join("NSIS").join("makensis.exe"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        cands.push(PathBuf::from(&pf).join("NSIS").join("makensis.exe"));
    }
    cands.into_iter().find(|p| p.is_file())
}

fn sha256_hex(path: &Path) -> Result<String, String> {
    let data = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let digest = Sha256::digest(&data);
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// Run a git command in the repository root; `None` when git is missing or the command fails.
fn git_output(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).current_dir(repo_root()).stdout(Stdio::piped()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `(git rev-parse HEAD or "unknown", git status --porcelain non-empty)` for BUILD-INFO.json.
fn git_build_info() -> (String, bool) {
    let commit = git_output(&["rev-parse", "HEAD"]).filter(|s| !s.is_empty()).unwrap_or_else(|| "unknown".to_string());
    let dirty = git_output(&["status", "--porcelain"]).map(|s| !s.trim().is_empty()).unwrap_or(false);
    (commit, dirty)
}

#[cfg(windows)]
fn package_windows_installer() -> Result<(), String> {
    let root = repo_root();
    step("building release tea-cli + tea-native + tea-mcp-bridge");
    run_cargo(&["build", "--release", "-p", "tea-cli", "-p", "tea-native"])?;
    run_cargo(&["build", "--release", "-p", "tea-agents", "--bin", "tea-mcp-bridge"])?;

    let rel = target_dir()?.join("release");
    let release_dir = root.join("release");
    let stage = release_dir.join("stage");
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).map_err(|e| format!("create {}: {e}", stage.display()))?;
    for (src, dst) in [
        (rel.join(exe_name("tea-native")), stage.join("tea-native.exe")),
        (rel.join(exe_name("te")), stage.join("te.exe")),
        (rel.join(exe_name("tea-mcp-bridge")), stage.join("tea-mcp-bridge.exe")),
        (root.join("crates").join("tea-native").join("icons").join("icon.ico"), stage.join("tea.ico")),
        (root.join("LICENSE"), stage.join("LICENSE.txt")),
    ] {
        std::fs::copy(&src, &dst).map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))?;
    }

    // Six-language license agreement shown on the license page (UTF-8 with BOM so NSIS
    // `LicenseData` reads it as Unicode); the user must accept it before installing.
    let license_page = installer_license::write_license_page(&stage)?;

    step("installer artwork");
    installer_art::generate(&stage, VERSION)?;

    let out = release_dir.join(format!("Tea_{VERSION}_x64-setup.exe"));
    let _ = std::fs::remove_file(&out);
    let nsi_path = stage.join("installer.nsi");
    let nsi = NSIS_TEMPLATE
        .replace("{VERSION}", VERSION)
        .replace("{SRCDIR}", &stage.display().to_string())
        .replace("{ICON}", &stage.join("tea.ico").display().to_string())
        .replace("{HEADER_BMP}", &stage.join("installer-header.bmp").display().to_string())
        .replace("{WELCOME_BMP}", &stage.join("installer-welcome.bmp").display().to_string())
        .replace("{LICENSE_PAGE}", &license_page.display().to_string())
        .replace("{OUTFILE}", &out.display().to_string());
    let mut bytes = vec![0xEFu8, 0xBB, 0xBF]; // NSIS Unicode scripts want UTF-8 with BOM
    bytes.extend_from_slice(nsi.as_bytes());
    std::fs::write(&nsi_path, bytes).map_err(|e| format!("write {}: {e}", nsi_path.display()))?;

    step(&format!("makensis {VERSION}"));
    let makensis = find_makensis().ok_or_else(|| "makensis not found — install NSIS (or set MAKENSIS)".to_string())?;
    let status = Command::new(&makensis)
        .arg("/V2")
        .arg(&nsi_path)
        .current_dir(&release_dir)
        .status()
        .map_err(|e| format!("failed to run {}: {e}", makensis.display()))?;
    if !status.success() {
        return Err(format!("makensis failed (exit {status})"));
    }
    if !out.is_file() {
        return Err(format!("installer was not produced at {}", out.display()));
    }

    step("checksum");
    // Publish the two binaries next to the installer under the same asset names used by
    // the GitHub release, so `sha256sum -c SHA256SUMS.txt` in release/ verifies all entries.
    let cli_out = release_dir.join("te-x86_64-pc-windows-gnu.exe");
    let native_out = release_dir.join("tea-native-x86_64-pc-windows-gnu.exe");
    let bridge_out = release_dir.join("tea-mcp-bridge-x86_64-pc-windows-gnu.exe");
    std::fs::copy(stage.join("te.exe"), &cli_out).map_err(|e| format!("copy CLI: {e}"))?;
    std::fs::copy(stage.join("tea-native.exe"), &native_out).map_err(|e| format!("copy native: {e}"))?;
    std::fs::copy(stage.join("tea-mcp-bridge.exe"), &bridge_out).map_err(|e| format!("copy bridge: {e}"))?;
    let setup_name = format!("Tea_{VERSION}_x64-setup.exe");
    let artifact_sources: [(&Path, &str); 4] = [
        (&out, setup_name.as_str()),
        (&cli_out, "te-x86_64-pc-windows-gnu.exe"),
        (&native_out, "tea-native-x86_64-pc-windows-gnu.exe"),
        (&bridge_out, "tea-mcp-bridge-x86_64-pc-windows-gnu.exe"),
    ];
    let mut sum = String::new();
    let mut artifacts = Vec::with_capacity(artifact_sources.len());
    for (path, name) in artifact_sources {
        let sha = sha256_hex(path)?;
        let bytes = std::fs::metadata(path).map(|m| m.len()).map_err(|e| format!("stat {}: {e}", path.display()))?;
        sum.push_str(&format!("{sha} *{name}\n"));
        artifacts.push(serde_json::json!({"name": name, "bytes": bytes, "sha256": sha}));
    }
    let artifact_count = artifacts.len();
    std::fs::write(release_dir.join("SHA256SUMS.txt"), &sum).map_err(|e| e.to_string())?;
    print!("{sum}");

    // Machine-readable release manifest consumed by `cargo xtask release-verify` and the
    // release job: same four artifacts in SHA256SUMS.txt order plus their build provenance.
    let (git_commit, git_dirty) = git_build_info();
    let build_info = serde_json::json!({
        "schema": 1,
        "version": VERSION,
        "built_at_unix": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "git_commit": git_commit,
        "git_dirty": git_dirty,
        "artifacts": artifacts,
    });
    let build_info_text = serde_json::to_string_pretty(&build_info).map_err(|e| e.to_string())?;
    std::fs::write(release_dir.join("BUILD-INFO.json"), format!("{build_info_text}\n")).map_err(|e| e.to_string())?;
    println!("BUILD-INFO.json: version={VERSION} git_commit={git_commit} git_dirty={git_dirty} ({artifact_count} artifacts)");

    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    println!("installer: {} ({size} bytes)", out.display());
    Ok(())
}

/// Build the host platform's release package(s) into `release/`.
/// Windows: NSIS installer + CLI/native/bridge binaries + `SHA256SUMS.txt`/`BUILD-INFO.json`.
/// Linux: `Tea_<ver>_linux_<arch>.tar.gz` (+ `.deb` when dpkg-deb is available).
/// macOS: `Tea_<ver>_macos_<arch>.dmg` + `.tar.gz` (`.app` bundle, ad-hoc signed).
#[cfg(windows)]
fn package_installer() -> Result<(), String> {
    package_windows_installer()
}

#[cfg(not(windows))]
fn package_installer() -> Result<(), String> {
    packaging::package_unix()
}

// ---------------------------------------------------------------------------
// CLI entry
// ---------------------------------------------------------------------------

fn usage() {
    println!("Tea xtask {VERSION} — Rust developer/CI tasks");
    println!();
    println!("USAGE: cargo xtask <command>");
    println!();
    println!("COMMANDS:");
    println!(
        "  release-check [--online]   release gate: fmt, clippy, workspace tests, doctests, eval, CLI smoke, native UI, plugin, docs-check, license-check"
    );
    println!("                             (offline by default; `--online` or TEA_XTASK_ONLINE=1 lets cargo use the network)");
    println!("  docs-check                 README 项目结构 / mock scenario count / reports index / required docs / release manifest checks");
    println!("  license-check              workspace member + crates.io dependency license audit (allowlist + reviewed exceptions)");
    println!("  perf-check [--report-only] run ignored release perf_bench and enforce docs/perf/budgets.json");
    println!("  release-verify             verify release/SHA256SUMS.txt + release/BUILD-INFO.json (hashes, sizes, git provenance)");
    println!("  cli-smoke                  standalone CLI smoke (mock provider, isolated temp workspace/config)");
    println!("  package-installer          build release binaries + host-platform installer into release/");
    println!("                             (Windows: NSIS + SHA256SUMS.txt/BUILD-INFO.json; Linux: .tar.gz/.deb; macOS: .dmg/.tar.gz)");
    println!("  release-upload <tag>       attach release/ packages + checksums + manifests to an existing GitHub Release (needs gh + GH_TOKEN)");
    println!("  weak-proxy [port]          OpenAI-compatible tool-call repair proxy (default port 11435)");
    println!("  make-icon                  regenerate the green \"Tea\" app icon (PNG sizes + icon.ico)");
    println!("  make-installer-art [dir]   regenerate the installer header / welcome BMP artwork (default release/stage)");
    println!("  help                       show this help");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    let result = match cmd {
        "release-check" => match args[1..].iter().find(|a| a.as_str() != "--online") {
            Some(bad) => Err(format!("unknown release-check argument `{bad}` (supported: --online)")),
            None => release_check(&args[1..]),
        },
        "docs-check" => docs_check(),
        "license-check" => license_check(),
        "perf-check" => perf_check(&args[1..]),
        "release-verify" => release_verify(),
        "cli-smoke" => cli_smoke_cmd(),
        "package-installer" => package_installer(),
        "release-upload" => match args.get(1) {
            Some(tag) => packaging::release_upload(tag),
            None => Err("usage: cargo xtask release-upload <release-tag>".to_string()),
        },
        "make-icon" => make_icon::run(),
        "make-installer-art" => {
            let dir = args.get(1).map(PathBuf::from).unwrap_or_else(|| repo_root().join("release").join("stage"));
            installer_art::generate(&dir, VERSION).map(|_| {
                println!("installer artwork written to {} (installer-header.bmp, installer-welcome.bmp)", dir.display());
            })
        }
        "weak-proxy" => {
            let port = args.get(1).and_then(|p| p.parse::<u16>().ok()).unwrap_or(11435);
            weak_proxy::run(port);
            Ok(())
        }
        "help" | "-h" | "--help" => {
            usage();
            Ok(())
        }
        other => Err(format!("unknown command `{other}` (try `cargo xtask help`)")),
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_test_result_lines() {
        let text = "\
noise
test result: ok. 12 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.10s
running 3 tests
test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s
test result: ok. 3 passed; 0 failed; 2 ignored; 0 measured; 4 filtered out; finished in 0.00s
test result: something else
test result: ok. garbage
";
        let totals = parse_test_results(text);
        assert_eq!(totals, TestTotals { passed: 17, failed: 1, ignored: 3, targets: 3 });
        assert_eq!(parse_test_results("no test output here"), TestTotals::default());
    }

    #[test]
    fn parses_eval_report_counts() {
        let report = "# Tea Eval Report\n\n- scenarios: 24\n- passed: 24\n- failed: 0\n\n| scenario | result | detail |\n";
        assert_eq!(parse_eval_counts(report), (Some(24), Some(0)));
        assert_eq!(parse_eval_counts("- passed: 22\n- failed: 2\n"), (Some(22), Some(2)));
        assert_eq!(parse_eval_counts("no counters"), (None, None));
    }

    #[test]
    fn tail_keeps_char_boundaries() {
        let s = "你好世界abcdef";
        let t = tail(s, 5);
        assert!(t.len() <= 5);
        assert!(s.ends_with(&t));
    }

    #[test]
    fn scenario_count_parses_from_source() {
        assert_eq!(parse_scenario_count("/// doc\npub const SCENARIO_COUNT: usize = 24;\n"), Some(24));
        assert_eq!(parse_scenario_count("pub const SCENARIO_COUNT: usize = 7; // seven"), Some(7));
        assert_eq!(parse_scenario_count("const OTHER: usize = 1;"), None);
        let real = read_text(&repo_root().join("crates/tea-eval/src/lib.rs")).unwrap();
        assert_eq!(parse_scenario_count(&real), Some(24));
    }

    #[test]
    fn readme_structure_extracts_tea_crates() {
        let md = "\
# Title
- [项目结构](#项目结构)
```
not a crate block
```
## 项目结构

Intro text.

```
crates/
  tea-alpha   first crate
  tea-beta    第二 crate
crates/tea-gamma   third
fixtures/rust-app  ignored
docs/reports/       ignored
RELEASE.md          ignored
```

```
tea-not-in-first-block
```
";
        let set = readme_structure_crates(md).unwrap();
        let expected: BTreeSet<String> = ["tea-alpha", "tea-beta", "tea-gamma"].iter().map(|s| s.to_string()).collect();
        assert_eq!(set, expected);
        assert!(readme_structure_crates("no heading").is_err());
    }

    #[test]
    fn mock_scenario_mentions_scans_readme_style_text() {
        let text =
            "intro\nteam: `tea-eval` 24 个 mock 场景；more\nline with 22 个 mock 场景 and 3 个 mock 场景\nno digits here 个 mock 场景\n`120 个 mock 场景`\n";
        assert_eq!(mock_scenario_mentions(text), vec![(2, 24), (3, 22), (3, 3), (5, 120)]);
        assert!(mock_scenario_mentions("nothing relevant").is_empty());
    }

    #[test]
    fn sha256sums_parses_both_formats() {
        let h1 = "a".repeat(64);
        let h2 = "B".repeat(64);
        let text = format!("{h1} *setup.exe\n{h2}  cli.exe\n\n");
        let entries = parse_sha256sums(&text).unwrap();
        assert_eq!(
            entries,
            vec![ShaEntry { name: "setup.exe".into(), sha256: h1.clone() }, ShaEntry { name: "cli.exe".into(), sha256: h2.to_ascii_lowercase() },]
        );
        assert!(parse_sha256sums("deadbeef *x.exe").is_err());
        assert!(parse_sha256sums(&format!("{h1} *../escape.exe")).is_err());
        assert!(parse_sha256sums("").is_err());
        assert!(parse_sha256sums(&format!("{h1} *a.exe\n{h1} *a.exe")).is_err());
    }

    #[test]
    fn verifies_sha256_entries_ok_and_mismatch() {
        let dir = temp_dir("verify-entries-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.bin");
        std::fs::write(&path, b"hello").unwrap();
        let good = sha256_hex(&path).unwrap();

        let entries = vec![ShaEntry { name: "a.bin".into(), sha256: good.clone() }];
        let (verified, problems) = verify_sha256_entries(&dir, &entries);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(verified, vec![("a.bin".to_string(), 5, good.clone())]);

        let bad = vec![ShaEntry { name: "a.bin".into(), sha256: "0".repeat(64) }];
        let (verified, problems) = verify_sha256_entries(&dir, &bad);
        assert!(verified.is_empty());
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("sha256 mismatch"), "{problems:?}");

        let missing = vec![ShaEntry { name: "missing.bin".into(), sha256: good }];
        let (verified, problems) = verify_sha256_entries(&dir, &missing);
        assert!(verified.is_empty());
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("missing"), "{problems:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spdx_tokens_split_operators_and_delimiters() {
        assert_eq!(spdx_tokens("(MIT OR Apache-2.0) AND Unicode-3.0"), vec!["MIT", "Apache-2.0", "Unicode-3.0"]);
        assert_eq!(spdx_tokens("MIT/Apache-2.0"), vec!["MIT", "Apache-2.0"]);
        assert_eq!(spdx_tokens("MIT / Apache-2.0"), vec!["MIT", "Apache-2.0"]);
        assert_eq!(spdx_tokens("Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT"), vec!["Apache-2.0", "LLVM-exception", "Apache-2.0", "MIT"]);
        assert_eq!(spdx_tokens("MIT AND Apache-2.0"), vec!["MIT", "Apache-2.0"]);
        for tok in [
            "MIT",
            "Apache-2.0",
            "BSD-2-Clause",
            "BSD-3-Clause",
            "ISC",
            "Zlib",
            "Unicode-3.0",
            "Unicode-DFS-2016",
            "MPL-2.0",
            "CC0-1.0",
            "BSL-1.0",
            "CDLA-Permissive-2.0",
            "Unlicense",
            "0BSD",
            "MIT-0",
        ] {
            assert!(ALLOWED_LICENSE_TOKENS.contains(&tok), "{tok} must be allowlisted");
        }
        assert!(is_denied_license_token("GPL-3.0-only"));
        assert!(is_denied_license_token("AGPL-3.0-or-later"));
        assert!(is_denied_license_token("LGPL-2.1-or-later"));
        assert!(is_denied_license_token("SSPL-1.0"));
        assert!(!is_denied_license_token("MIT"));
        assert!(license_exception_reason("self_cell", "Apache-2.0 OR GPL-2.0-only").is_some());
        assert!(license_exception_reason("self_cell", "GPL-3.0-only").is_none());
    }

    #[test]
    fn manifest_declares_license_checks_package_table() {
        assert!(manifest_declares_license("[package]\nname = \"x\"\nlicense = \"LicenseRef-MITNC-1.0-NC\"\n"));
        assert!(manifest_declares_license("[package]\nlicense-file = \"LICENSE\"\n"));
        assert!(manifest_declares_license("[package]\nlicense.workspace = true\n"));
        assert!(!manifest_declares_license("[package]\nname = \"x\"\n[dependencies]\nlicense = \"MIT\"\n"));
        assert!(!manifest_declares_license("[package]\nname = \"x\"\n# license = \"MIT\"\n"));
    }

    #[test]
    fn parses_perf_stat_lines() {
        let s = parse_perf_line("PERF agents_page: frames=30 min=0.512ms median=0.734ms p90=1.250ms max=2.001ms").unwrap();
        assert_eq!(s.label, "agents_page");
        assert_eq!(s.frames, 30);
        assert!((s.min_ms - 0.512).abs() < 1e-9);
        assert!((s.median_ms - 0.734).abs() < 1e-9);
        assert!((s.p90_ms - 1.250).abs() < 1e-9);
        assert!((s.max_ms - 2.001).abs() < 1e-9);

        // Labels may contain spaces; surrounding whitespace is tolerated.
        let s = parse_perf_line("  PERF diff tab with spaces: frames=5 min=1.0ms median=2.0ms p90=3.0ms max=4.0ms").unwrap();
        assert_eq!(s.label, "diff tab with spaces");
        assert_eq!(s.frames, 5);
    }

    #[test]
    fn ignores_non_stat_perf_lines() {
        assert!(parse_perf_line("PERF agents_page input: PATH entries=10 catalog_agents=53").is_none());
        assert!(parse_perf_line(
            "PERF truncate_width[small]: chars=100 max_w=80.0 out_chars=77 calls=100 min=0.0100ms median=0.0200ms p90=0.0300ms max=0.0400ms"
        )
        .is_none());
        assert!(parse_perf_line("noise").is_none());
        assert!(parse_perf_line("PERF missing_stats: frames=30").is_none());
        assert!(parse_perf_line("PERF bad_number: frames=x min=1ms median=2ms p90=3ms max=4ms").is_none());
        assert!(parse_perf_line("PERF bad_ms: frames=1 min=1 median=2ms p90=3ms max=4ms").is_none());
        assert!(parse_perf_line("PERF unknown_token: frames=1 min=1ms median=2ms p90=3ms max=4ms oops").is_none());
    }

    #[test]
    fn parses_budgets_json() {
        let text = r#"{"schema":1,"budgets":{"agents_page":{"max_median_ms":8.0,"max_p90_ms":12.0},"diff_tab":{"max_median_ms":16}}}"#;
        let b = parse_budgets(text).unwrap();
        assert_eq!(b.len(), 2);
        assert_eq!(b["agents_page"], PerfBudget { max_median_ms: Some(8.0), max_p90_ms: Some(12.0) });
        assert_eq!(b["diff_tab"], PerfBudget { max_median_ms: Some(16.0), max_p90_ms: None });

        assert!(parse_budgets("not json").is_err());
        assert!(parse_budgets(r#"{"schema":2,"budgets":{"a":{"max_median_ms":1}}}"#).is_err());
        assert!(parse_budgets(r#"{"schema":1,"budgets":{}}"#).is_err());
        assert!(parse_budgets(r#"{"schema":1}"#).is_err());
        assert!(parse_budgets(r#"{"schema":1,"budgets":{"a":{}}}"#).is_err());
        assert!(parse_budgets(r#"{"schema":1,"budgets":{"a":{"max_median_ms":"fast"}}}"#).is_err());
        assert!(parse_budgets(r#"{"schema":1,"budgets":{"a":{"max_median_us":100}}}"#).is_err());
        assert!(parse_budgets(r#"{"schema":1,"budgets":{"a":{"max_median_ms":-1}}}"#).is_err());
    }

    #[test]
    fn evaluates_perf_budgets() {
        let sample =
            |label: &str, median: f64, p90: f64| PerfSample { label: label.into(), frames: 30, min_ms: 0.1, median_ms: median, p90_ms: p90, max_ms: p90 + 1.0 };
        let budgets = parse_budgets(r#"{"schema":1,"budgets":{"a":{"max_median_ms":8.0,"max_p90_ms":12.0},"b":{"max_median_ms":8.0}}}"#).unwrap();
        // Within budget (b only constrains median, so its huge p90 is ignored).
        assert!(evaluate_perf(&[sample("a", 7.9, 11.9), sample("b", 7.9, 999.0)], &budgets).is_empty());

        // Median breach.
        let v = evaluate_perf(&[sample("a", 8.1, 11.0), sample("b", 1.0, 1.0)], &budgets);
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].contains('a') && v[0].contains("median"), "{v:?}");

        // p90 breach.
        let v = evaluate_perf(&[sample("a", 1.0, 12.1), sample("b", 1.0, 1.0)], &budgets);
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].contains("p90"), "{v:?}");

        // Missing budget entry for an emitted label + unused budget entry.
        let v = evaluate_perf(&[sample("a", 1.0, 1.0), sample("c", 1.0, 1.0)], &budgets);
        assert_eq!(v.len(), 2, "{v:?}");
        assert!(v.iter().any(|m| m.contains('c') && m.contains("no entry")), "{v:?}");
        assert!(v.iter().any(|m| m.contains('b') && m.contains("not emitted")), "{v:?}");

        // No samples at all.
        assert!(!evaluate_perf(&[], &budgets).is_empty());
    }

    #[test]
    fn with_offline_inserts_cargo_flag() {
        let a = with_offline(true, &["clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"]);
        assert_eq!(a, vec!["clippy", "--workspace", "--all-targets", "--locked", "--offline", "--", "-D", "warnings"]);
        let b = with_offline(false, &["clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"]);
        assert_eq!(b, vec!["clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"]);
        let c = with_offline(true, &["test", "--locked"]);
        assert_eq!(c, vec!["test", "--locked", "--offline"]);
    }

    #[test]
    fn build_info_parses_and_compares() {
        let h = "a".repeat(64);
        let text = serde_json::json!({
            "schema": 1,
            "version": "0.1.0",
            "built_at_unix": 123u64,
            "git_commit": "abc",
            "git_dirty": false,
            "artifacts": [{"name": "a.exe", "bytes": 3u64, "sha256": h}],
        })
        .to_string();
        let info = parse_build_info(&text).unwrap();
        assert_eq!(info.version, "0.1.0");
        assert_eq!(info.built_at_unix, 123);
        assert_eq!(info.git_commit, "abc");
        assert!(!info.git_dirty);

        let empty_dir = std::env::temp_dir().join("tea_xtask_build_info_no_such_dir");
        let entries = vec![ShaEntry { name: "a.exe".into(), sha256: h.clone() }];
        assert!(compare_build_info(&info, &entries, &empty_dir).is_empty());
        let other = vec![ShaEntry { name: "b.exe".into(), sha256: h.clone() }];
        let probs = compare_build_info(&info, &other, &empty_dir);
        assert_eq!(probs.len(), 2, "{probs:?}");
        assert!(parse_build_info(&text.replace("\"schema\":1", "\"schema\":2")).is_err());
    }
}

#[cfg(test)]
#[path = "props_xtask.rs"]
mod props_xtask;
