//! Locating the `tessera` CLI binary and building `tessera rpc` argv.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// Parameters from the UI for launching a `tessera rpc` session.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RpcStartOptions {
    pub cwd: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub policy_mode: Option<String>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub no_verify: bool,
    #[serde(default)]
    pub no_plan: bool,
    #[serde(default)]
    pub resume: Option<String>,
    /// Saved provider profile id (Settings → 模型与 API). When set, the host resolves the
    /// profile's kind / base URL / model / API key itself and passes the key to the sidecar
    /// through its environment (`TESSERA_API_KEY`) — never through argv.
    #[serde(default)]
    pub profile_id: Option<String>,
}

fn clean_opt(v: &Option<String>) -> Option<String> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Build `tessera rpc ...` arguments. Arguments are passed as separate argv
/// entries (never through a shell), so values cannot inject extra arguments.
pub fn build_rpc_args(opts: &RpcStartOptions) -> Result<Vec<String>, String> {
    if opts.cwd.trim().is_empty() {
        return Err("cwd is required".into());
    }
    for (name, val) in [
        ("cwd", Some(opts.cwd.clone())),
        ("provider", opts.provider.clone()),
        ("model", opts.model.clone()),
        ("base_url", opts.base_url.clone()),
        ("policy_mode", opts.policy_mode.clone()),
        ("resume", opts.resume.clone()),
    ] {
        if let Some(v) = val {
            if v.contains('\0') || v.contains('\n') || v.contains('\r') {
                return Err(format!("invalid control character in `{name}`"));
            }
        }
    }
    if let Some(mode) = clean_opt(&opts.policy_mode) {
        if !matches!(mode.as_str(), "read-only" | "workspace-write" | "full-access") {
            return Err(format!("unknown policy mode `{mode}` (use read-only | workspace-write | full-access)"));
        }
    }
    let mut args: Vec<String> = vec!["rpc".into(), "--cwd".into(), opts.cwd.clone()];
    if let Some(v) = clean_opt(&opts.provider) {
        args.push("--provider".into());
        args.push(v);
    }
    if let Some(v) = clean_opt(&opts.model) {
        args.push("--model".into());
        args.push(v);
    }
    if let Some(v) = clean_opt(&opts.base_url) {
        args.push("--base-url".into());
        args.push(v);
    }
    if let Some(v) = clean_opt(&opts.policy_mode) {
        args.push("--policy-mode".into());
        args.push(v);
    }
    if let Some(n) = opts.context_window {
        if n > 0 {
            args.push("--context-window".into());
            args.push(n.to_string());
        }
    }
    if opts.no_verify {
        args.push("--no-verify".into());
    }
    if opts.no_plan {
        args.push("--no-plan".into());
    }
    if let Some(v) = clean_opt(&opts.resume) {
        args.push("--resume".into());
        args.push(v);
    }
    Ok(args)
}

fn is_tessera_exe(p: &Path) -> bool {
    p.is_file()
}

/// Find the `tessera` binary:
/// 1. `TESSERA_BIN` env var (explicit override; must exist)
/// 2. next to the running desktop executable (bundled sidecar / manual copy)
/// 3. build directory (`CARGO_TARGET_DIR` captured at build time, or
///    `<repo>/target/{debug,release}`) for development
/// 4. `PATH`
pub fn resolve_tessera_bin() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("TESSERA_BIN") {
        let p = PathBuf::from(&p);
        if is_tessera_exe(&p) {
            return Ok(p);
        }
        return Err(format!("TESSERA_BIN points to a missing file: {}", p.display()));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in [
                "tessera",
                "tessera-x86_64-pc-windows-gnu",
                "tessera-x86_64-pc-windows-msvc",
                "tessera-aarch64-pc-windows-msvc",
                "tessera-x86_64-apple-darwin",
                "tessera-aarch64-apple-darwin",
                "tessera-x86_64-unknown-linux-gnu",
            ] {
                let cand = dir.join(exe_name(name));
                if is_tessera_exe(&cand) {
                    return Ok(cand);
                }
            }
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(t) = option_env!("CARGO_TARGET_DIR") {
        roots.push(PathBuf::from(t));
    }
    roots.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target"));
    for root in roots {
        for profile in ["debug", "release"] {
            let cand = root.join(profile).join(exe_name("tessera"));
            if is_tessera_exe(&cand) {
                return Ok(cand);
            }
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join(exe_name("tessera"));
            if is_tessera_exe(&cand) {
                return Ok(cand);
            }
        }
    }
    Err("tessera binary not found: set TESSERA_BIN, place tessera.exe next to the desktop app, or build `cargo build -p tessera-cli`".into())
}

/// Look up a program on PATH (used by `app_info` to report optional tools).
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let cand = dir.join(exe_name(name));
        if cand.is_file() {
            return Some(cand);
        }
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_minimal_rpc_args() {
        let opts = RpcStartOptions { cwd: "/w".into(), ..Default::default() };
        assert_eq!(build_rpc_args(&opts).unwrap(), vec!["rpc", "--cwd", "/w"]);
    }

    #[test]
    fn builds_full_rpc_args_and_validates() {
        let opts = RpcStartOptions {
            cwd: "/w".into(),
            provider: Some(" deepseek ".into()),
            model: Some("deepseek-reasoner".into()),
            base_url: None,
            policy_mode: Some("workspace-write".into()),
            context_window: Some(64000),
            no_verify: true,
            no_plan: true,
            resume: Some("ses_abc".into()),
            profile_id: Some("prv_test".into()),
        };
        let args = build_rpc_args(&opts).unwrap();
        assert_eq!(
            args,
            vec![
                "rpc",
                "--cwd",
                "/w",
                "--provider",
                "deepseek",
                "--model",
                "deepseek-reasoner",
                "--policy-mode",
                "workspace-write",
                "--context-window",
                "64000",
                "--no-verify",
                "--no-plan",
                "--resume",
                "ses_abc"
            ]
        );
        let bad = RpcStartOptions { cwd: "   ".into(), ..Default::default() };
        assert!(build_rpc_args(&bad).is_err());
        let bad_mode = RpcStartOptions { cwd: "/w".into(), policy_mode: Some("yolo".into()), ..Default::default() };
        assert!(build_rpc_args(&bad_mode).is_err());
        let inject = RpcStartOptions { cwd: "/w".into(), model: Some("m\n--no-verify".into()), ..Default::default() };
        assert!(build_rpc_args(&inject).is_err());
    }

    #[test]
    fn env_override_for_binary_resolution() {
        // Serialize with other env-reading tests by using a path that exists.
        let exe = std::env::current_exe().unwrap();
        std::env::set_var("TESSERA_BIN", &exe);
        assert_eq!(resolve_tessera_bin().unwrap(), exe);
        std::env::set_var("TESSERA_BIN", "C:/definitely/missing/tessera.exe");
        assert!(resolve_tessera_bin().unwrap_err().contains("TESSERA_BIN"));
        std::env::remove_var("TESSERA_BIN");
    }
}
