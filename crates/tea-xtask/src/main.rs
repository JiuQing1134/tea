//! Rust developer/CI tasks for Tea. Everything the repository needs to build, test,
//! package and run auxiliary tooling lives in Rust — no shell, PowerShell or Python scripts.
//!
//! Usage (cargo alias in `.cargo/config.toml`):
//!   cargo xtask release-check        offline release gate (tests, eval, CLI smoke, native UI tests)
//!   cargo xtask package-installer    build release binaries + Windows NSIS installer in `release/`
//!   cargo xtask weak-proxy [port]    OpenAI-compatible tool-call repair proxy for weak-model A/B
//!   cargo xtask make-icon            regenerate the green script-"Tea" app icon (PNG + ICO)
//!   cargo xtask make-installer-art   regenerate the installer header / welcome bitmaps
//!
//! Run `cargo xtask help` for this list.

mod installer_art;
mod make_icon;
mod weak_proxy;

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn repo_root() -> PathBuf {
    // Prefer the checkout the command was run from: a cached xtask binary shared through
    // a common target dir may have `CARGO_MANIFEST_DIR` baked from another checkout.
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("Cargo.toml").is_file() && cwd.join("crates").join("tea-xtask").is_dir() {
            return cwd;
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).expect("crates/tea-xtask must live inside the repository").to_path_buf()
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

fn count_passed(text: &str) -> usize {
    let mut total = 0usize;
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("test result: ok. ") {
            if let Some(n) = rest.split_whitespace().next().and_then(|x| x.parse::<usize>().ok()) {
                total += n;
            }
        }
    }
    total
}

fn print_test_results(text: &str) {
    for line in text.lines() {
        if line.trim_start().starts_with("test result:") {
            println!("{}", line.trim());
        }
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tea_xtask_{tag}_{}_{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

// ---------------------------------------------------------------------------
// release-check
// ---------------------------------------------------------------------------

fn release_check() -> Result<(), String> {
    step("cargo test --offline --workspace");
    let text = run_cargo(&["test", "--offline", "--workspace"])?;
    print_test_results(&text);
    let passed = count_passed(&text);
    if text.lines().any(|l| l.contains("FAILED") || l.starts_with("error")) {
        return Err(format!("workspace tests failed:\n{}", tail(&text, 6000)));
    }
    println!("workspace tests: {passed} passed, 0 failed");

    step("tea-eval (mock scenarios)");
    let text = run_cargo(&["run", "--offline", "-q", "-p", "tea-eval"])?;
    for line in text.lines().take(5) {
        println!("{line}");
    }
    if !text.contains("failed: 0") {
        return Err(format!("eval: failures present\n{}", tail(&text, 3000)));
    }
    println!("eval: all scenarios passed");

    step("build te CLI");
    run_cargo(&["build", "--offline", "-q", "-p", "tea-cli"])?;
    let bin = target_dir()?.join("debug").join(exe_name("te"));
    if !bin.is_file() {
        return Err(format!("CLI binary not found at {}", bin.display()));
    }
    let ver = Command::new(&bin).arg("--version").output().map_err(|e| e.to_string())?;
    println!("{}", String::from_utf8_lossy(&ver.stdout).trim());

    step("CLI smoke (mock provider, temp workspace/config)");
    cli_smoke(&bin)?;
    println!("cli smoke: ok");

    step("native desktop UI (tea-native incl. headless egui UI flow)");
    // Isolate tests from the real `~/.tea` home: headless app instances save settings and
    // workspace state via `tea_config::default_config_dir()`, which would otherwise clobber
    // the user's `native-ui.json` and pollute `~/.tea/projects/` with temp workspaces.
    let native_cfg = std::env::temp_dir().join(format!("tea-xtask-native-cfg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&native_cfg);
    let _ = std::fs::create_dir_all(&native_cfg);
    let text = run_cargo_with_env(&["test", "--offline", "-p", "tea-native"], &[("TEA_CONFIG_DIR", native_cfg.display().to_string())])?;
    let _ = std::fs::remove_dir_all(&native_cfg);
    print_test_results(&text);
    let native_passed = count_passed(&text);
    if text.lines().any(|l| l.contains("FAILED")) {
        return Err(format!("tea-native tests failed:\n{}", tail(&text, 6000)));
    }
    println!("native desktop tests: {native_passed} passed, 0 failed");

    println!();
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
// package-installer
// ---------------------------------------------------------------------------

/// NSIS installer script template (per-user, no admin). `{VERSION}`, `{SRCDIR}`, `{ICON}`,
/// `{HEADER_BMP}`, `{WELCOME_BMP}`, `{OUTFILE}` are replaced with Windows paths.
///
/// The look is "Tea green": mint page/header band (`MUI_BGCOLOR`), deep-green text,
/// the green script-"Tea" tile in the header strip and on the Welcome/Finish side panel
/// (bitmaps generated by `installer_art.rs`), localized Welcome/Finish texts, a
/// "Launch Tea" checkbox and a project link on the Finish page, and a per-monitor
/// DPI-aware manifest so text stays crisp at 125%/150% scaling.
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

; ---- Pages ----
!define MUI_WELCOMEPAGE_TITLE "$(TeaWelcomeTitle)"
!define MUI_WELCOMEPAGE_TEXT "$(TeaWelcomeText)"
!insertmacro MUI_PAGE_WELCOME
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

fn package_installer() -> Result<(), String> {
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
    let hash = sha256_hex(&out)?;
    let cli_hash = sha256_hex(&cli_out)?;
    let native_hash = sha256_hex(&native_out)?;
    let bridge_hash = sha256_hex(&bridge_out)?;
    let sum = format!("{hash} *Tea_{VERSION}_x64-setup.exe\n{cli_hash} *te-x86_64-pc-windows-gnu.exe\n{native_hash} *tea-native-x86_64-pc-windows-gnu.exe\n{bridge_hash} *tea-mcp-bridge-x86_64-pc-windows-gnu.exe\n");
    std::fs::write(release_dir.join("SHA256SUMS.txt"), &sum).map_err(|e| e.to_string())?;
    print!("{sum}");
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    println!("installer: {} ({size} bytes)", out.display());
    Ok(())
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
    println!("  release-check              offline release gate (workspace tests, eval, CLI smoke, native UI tests)");
    println!("  package-installer           build release binaries + Windows NSIS installer into release/");
    println!("  weak-proxy [port]          OpenAI-compatible tool-call repair proxy (default port 11435)");
    println!("  make-icon                  regenerate the green \"Tea\" app icon (PNG sizes + icon.ico)");
    println!("  make-installer-art [dir]   regenerate the installer header / welcome BMP artwork (default release/stage)");
    println!("  help                       show this help");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    let result = match cmd {
        "release-check" => release_check(),
        "package-installer" => package_installer(),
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
    fn counts_test_result_lines() {
        let text = "test result: ok. 12 passed; 0 failed; finished\nnoise\ntest result: ok. 3 passed; 0 failed; 1 ignored\n";
        assert_eq!(count_passed(text), 15);
    }

    #[test]
    fn tail_keeps_char_boundaries() {
        let s = "你好世界abcdef";
        let t = tail(s, 5);
        assert!(t.len() <= 5);
        assert!(s.ends_with(&t));
    }
}

#[cfg(test)]
#[path = "props_xtask.rs"]
mod props_xtask;
