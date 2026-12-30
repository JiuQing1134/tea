//! Locating the `te` CLI binary and building `te rpc` argv.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// Parameters from the UI for launching a `te rpc` session.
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
    /// Per-turn step budget passed as `--max-steps` (absent → CLI default; 0 = unlimited).
    #[serde(default)]
    pub max_steps: Option<u32>,
    /// Per-tool-step timeout in seconds passed as `--step-timeout`
    /// (absent → CLI default: 300 s; 0 = no limit; positive values clamp to 1..=3600).
    #[serde(default)]
    pub step_timeout_secs: Option<u32>,
    /// Reasoning effort passed as `--reasoning-effort` (`""`/`default`/`auto` → omitted;
    /// `none` → `off`; any safe level such as `xhigh`/`max`/`ultrahigh` forwarded).
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub no_verify: bool,
    #[serde(default)]
    pub no_plan: bool,
    /// PTC (Programmatic Tool Calling) mode passed as `--ptc`: the model sees
    /// only `run_code` plus a generated TypeScript SDK.
    #[serde(default)]
    pub ptc: bool,
    /// Layout-convention mode passed as `--layout-mode` (`off | warn | enforce | fix`);
    /// absent/empty → sidecar follows the project/user config (default `enforce`).
    #[serde(default)]
    pub layout_mode: Option<String>,
    #[serde(default)]
    pub resume: Option<String>,
    /// Saved provider profile id (Settings → 模型与 API). When set, the host resolves the
    /// profile's kind / base URL / model / API key itself and passes the key to the sidecar
    /// through its environment (`TEA_API_KEY`) — never through argv.
    #[serde(default)]
    pub profile_id: Option<String>,
}

fn clean_opt(v: &Option<String>) -> Option<String> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Build `te rpc ...` arguments. Arguments are passed as separate argv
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
    if let Some(n) = opts.max_steps {
        // 0 means unlimited; forward any explicit value without a ceiling.
        args.push("--max-steps".into());
        args.push(n.to_string());
    }
    if let Some(n) = opts.step_timeout_secs {
        // 0 means no limit; positive values clamp to 1..=3600 seconds.
        args.push("--step-timeout".into());
        let secs = if n == 0 { 0 } else { n.clamp(1, 3600) };
        args.push(secs.to_string());
    }
    if let Some(v) = clean_opt(&opts.reasoning_effort) {
        // Single canonical validator (tea-config): provider default is
        // omitted, every accepted level (standard or custom) is forwarded.
        match tea_config::normalize_reasoning_effort(&v) {
            Ok(None) => {}
            Ok(Some(level)) => {
                args.push("--reasoning-effort".into());
                args.push(level);
            }
            Err(e) => return Err(e),
        }
    }
    if opts.no_verify {
        args.push("--no-verify".into());
    }
    if opts.no_plan {
        args.push("--no-plan".into());
    }
    if opts.ptc {
        args.push("--ptc".into());
    }
    if let Some(v) = clean_opt(&opts.layout_mode) {
        let norm = v.to_ascii_lowercase();
        if !matches!(norm.as_str(), "off" | "warn" | "enforce" | "fix") {
            return Err(format!("unknown layout mode `{v}` (use off | warn | enforce | fix)"));
        }
        args.push("--layout-mode".into());
        args.push(norm);
    }
    if let Some(v) = clean_opt(&opts.resume) {
        args.push("--resume".into());
        args.push(v);
    }
    Ok(args)
}

fn is_tea_exe(p: &Path) -> bool {
    p.is_file()
}

/// Find the `te` binary:
/// 1. `TEA_BIN` env var (explicit override; must exist)
/// 2. next to the running desktop executable (bundled sidecar / manual copy)
/// 3. build directory (`CARGO_TARGET_DIR` captured at build time, or
///    `<repo>/target/{debug,release}`) for development
/// 4. `PATH`
pub fn resolve_tea_bin() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("TEA_BIN") {
        let p = PathBuf::from(&p);
        if is_tea_exe(&p) {
            return Ok(p);
        }
        return Err(format!("TEA_BIN points to a missing file: {}", p.display()));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in [
                "te",
                "te-x86_64-pc-windows-gnu",
                "te-x86_64-pc-windows-msvc",
                "te-aarch64-pc-windows-msvc",
                "te-x86_64-apple-darwin",
                "te-aarch64-apple-darwin",
                "te-x86_64-unknown-linux-gnu",
            ] {
                let cand = dir.join(exe_name(name));
                if is_tea_exe(&cand) {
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
            let cand = root.join(profile).join(exe_name("te"));
            if is_tea_exe(&cand) {
                return Ok(cand);
            }
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join(exe_name("te"));
            if is_tea_exe(&cand) {
                return Ok(cand);
            }
        }
    }
    Err("te binary not found: set TEA_BIN, place te.exe next to the desktop app, or build `cargo build -p tea-cli`".into())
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
            max_steps: None,
            step_timeout_secs: None,
            reasoning_effort: None,
            no_verify: true,
            no_plan: true,
            ptc: true,
            layout_mode: Some("fix".into()),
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
                "--ptc",
                "--layout-mode",
                "fix",
                "--resume",
                "ses_abc"
            ]
        );
        // PTC is off by default (no `--ptc` flag); an absent layout_mode emits no flag.
        let minimal = build_rpc_args(&RpcStartOptions { cwd: "/w".into(), ..Default::default() }).unwrap();
        assert!(!minimal.contains(&"--ptc".to_string()));
        assert!(!minimal.contains(&"--layout-mode".to_string()));
        // Layout mode is normalized and validated.
        let layout = build_rpc_args(&RpcStartOptions { cwd: "/w".into(), layout_mode: Some(" FIX ".into()), ..Default::default() }).unwrap();
        assert_eq!(layout, vec!["rpc", "--cwd", "/w", "--layout-mode", "fix"]);
        let bad_layout = RpcStartOptions { cwd: "/w".into(), layout_mode: Some("yolo".into()), ..Default::default() };
        assert!(build_rpc_args(&bad_layout).unwrap_err().contains("unknown layout mode"));
        let bad = RpcStartOptions { cwd: "   ".into(), ..Default::default() };
        assert!(build_rpc_args(&bad).is_err());
        let bad_mode = RpcStartOptions { cwd: "/w".into(), policy_mode: Some("yolo".into()), ..Default::default() };
        assert!(build_rpc_args(&bad_mode).is_err());
        let inject = RpcStartOptions { cwd: "/w".into(), model: Some("m\n--no-verify".into()), ..Default::default() };
        assert!(build_rpc_args(&inject).is_err());
    }

    #[test]
    fn builds_rpc_args_with_budget_and_reasoning_effort() {
        let opts = RpcStartOptions {
            cwd: "/w".into(),
            context_window: Some(64000),
            max_steps: Some(256),
            reasoning_effort: Some(" HIGH ".into()),
            ..Default::default()
        };
        let args = build_rpc_args(&opts).unwrap();
        assert_eq!(args, vec!["rpc", "--cwd", "/w", "--context-window", "64000", "--max-steps", "256", "--reasoning-effort", "high"]);

        // Absent max_steps and default/auto reasoning effort are omitted;
        // explicit 0 is forwarded as unlimited.
        for (steps, effort) in [(None, None), (None, Some("default".to_string())), (None, Some(" auto ".to_string())), (None, Some("".to_string()))] {
            let opts = RpcStartOptions { cwd: "/w".into(), max_steps: steps, reasoning_effort: effort, ..Default::default() };
            assert_eq!(build_rpc_args(&opts).unwrap(), vec!["rpc", "--cwd", "/w"]);
        }
        let unlimited = RpcStartOptions { cwd: "/w".into(), max_steps: Some(0), ..Default::default() };
        assert_eq!(build_rpc_args(&unlimited).unwrap(), vec!["rpc", "--cwd", "/w", "--max-steps", "0"]);
        for level in ["off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "ultrahigh"] {
            let opts = RpcStartOptions { cwd: "/w".into(), reasoning_effort: Some(level.to_ascii_uppercase()), ..Default::default() };
            assert_eq!(build_rpc_args(&opts).unwrap(), vec!["rpc", "--cwd", "/w", "--reasoning-effort", level]);
        }
        // "none" is normalized to "off"; custom safe tokens are forwarded.
        let none = RpcStartOptions { cwd: "/w".into(), reasoning_effort: Some("none".into()), ..Default::default() };
        assert_eq!(build_rpc_args(&none).unwrap(), vec!["rpc", "--cwd", "/w", "--reasoning-effort", "off"]);
        let custom = RpcStartOptions { cwd: "/w".into(), reasoning_effort: Some(" Tier_2 ".into()), ..Default::default() };
        assert_eq!(build_rpc_args(&custom).unwrap(), vec!["rpc", "--cwd", "/w", "--reasoning-effort", "tier_2"]);
        // Malformed levels and injection-shaped strings are rejected.
        let too_long = "a".repeat(33);
        for bad in ["bad level", "high\n--no-verify", "--high", "4x", "high;rm", too_long.as_str()] {
            let opts = RpcStartOptions { cwd: "/w".into(), reasoning_effort: Some(bad.into()), ..Default::default() };
            let err = build_rpc_args(&opts).expect_err("must be rejected").to_string();
            assert!(err.contains("invalid reasoning effort"), "{bad:?}: {err}");
        }
        // Explicit budgets are forwarded without a ceiling.
        let huge = RpcStartOptions { cwd: "/w".into(), max_steps: Some(50_000), ..Default::default() };
        assert_eq!(build_rpc_args(&huge).unwrap(), vec!["rpc", "--cwd", "/w", "--max-steps", "50000"]);
    }

    #[test]
    fn builds_rpc_args_with_step_timeout() {
        // Positive step timeouts become `--step-timeout <secs>`.
        let opts = RpcStartOptions { cwd: "/w".into(), step_timeout_secs: Some(120), ..Default::default() };
        assert_eq!(build_rpc_args(&opts).unwrap(), vec!["rpc", "--cwd", "/w", "--step-timeout", "120"]);
        // Out-of-range values clamp to 1..=3600 seconds.
        let huge = RpcStartOptions { cwd: "/w".into(), step_timeout_secs: Some(99_999), ..Default::default() };
        assert_eq!(build_rpc_args(&huge).unwrap(), vec!["rpc", "--cwd", "/w", "--step-timeout", "3600"]);
        // Absent means CLI default; explicit zero is forwarded as "no limit".
        let absent = RpcStartOptions { cwd: "/w".into(), step_timeout_secs: None, ..Default::default() };
        assert_eq!(build_rpc_args(&absent).unwrap(), vec!["rpc", "--cwd", "/w"]);
        let no_limit = RpcStartOptions { cwd: "/w".into(), step_timeout_secs: Some(0), ..Default::default() };
        assert_eq!(build_rpc_args(&no_limit).unwrap(), vec!["rpc", "--cwd", "/w", "--step-timeout", "0"]);
        // Combined with other flags it stays in argv order after max-steps.
        let both = RpcStartOptions { cwd: "/w".into(), max_steps: Some(10), step_timeout_secs: Some(30), ..Default::default() };
        assert_eq!(build_rpc_args(&both).unwrap(), vec!["rpc", "--cwd", "/w", "--max-steps", "10", "--step-timeout", "30"]);
    }

    #[test]
    fn env_override_for_binary_resolution() {
        // Serialize with other env-reading tests by using a path that exists.
        let exe = std::env::current_exe().unwrap();
        std::env::set_var("TEA_BIN", &exe);
        assert_eq!(resolve_tea_bin().unwrap(), exe);
        std::env::set_var("TEA_BIN", "C:/definitely/missing/te.exe");
        assert!(resolve_tea_bin().unwrap_err().contains("TEA_BIN"));
        std::env::remove_var("TEA_BIN");
    }
}
