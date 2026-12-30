//! Property tests for private verify helpers:
//! - BUG-025 `parse_timeout_secs` / `default_timeout_ms` / `resolve_timeout_ms`
//! - BUG-030 `build_verify_command` uses the same sandbox wrapper as `shell`
//!
//! Declared from `verify.rs` as `#[cfg(test)] #[path = "verify_props.rs"] mod props;`.

use super::*;
use proptest::prelude::*;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

#[derive(Clone, Debug)]
enum ArgVal {
    Absent,
    U64(u64),
    Str(&'static str),
    Neg(i64),
    Float(f64),
}

fn arg_val() -> impl Strategy<Value = ArgVal> {
    prop_oneof![
        2 => Just(ArgVal::Absent),
        5 => prop_oneof![
            Just(0u64),
            Just(1),
            Just(2),
            Just(3599),
            Just(3600),
            Just(3601),
            Just(600_000),
            Just(600_001),
            Just(u64::MAX),
            0u64..10_000,
        ]
            .prop_map(ArgVal::U64),
        1 => prop::sample::select(vec!["abc", "", "  45 ", "45s", "1e3", "0x10"]).prop_map(ArgVal::Str),
        1 => (-10i64..0).prop_map(ArgVal::Neg),
        1 => prop::sample::select(vec![1.5f64, 0.0, 2.0]).prop_map(ArgVal::Float),
    ]
}

fn to_json(v: &ArgVal) -> Option<serde_json::Value> {
    match v {
        ArgVal::Absent => None,
        ArgVal::U64(n) => Some(serde_json::json!(n)),
        ArgVal::Str(s) => Some(serde_json::json!(s)),
        ArgVal::Neg(n) => Some(serde_json::json!(n)),
        ArgVal::Float(f) => Some(serde_json::json!(f)),
    }
}

fn args_json(secs: &ArgVal, ms: &ArgVal) -> serde_json::Value {
    let mut m = serde_json::Map::new();
    if let Some(v) = to_json(secs) {
        m.insert("timeout_secs".into(), v);
    }
    if let Some(v) = to_json(ms) {
        m.insert("timeout_ms".into(), v);
    }
    serde_json::Value::Object(m)
}

fn spec_for(program: &str) -> CmdSpec {
    CmdSpec { name: "cmd".into(), program: program.into(), args: vec![], shell: false }
}

fn ref_timeout(secs: &ArgVal, ms: &ArgVal, env_ms: Option<u64>, spec: &CmdSpec) -> u64 {
    if let ArgVal::U64(n) = secs {
        return (*n).clamp(1, MAX_TIMEOUT_SECS) * 1000;
    }
    if let ArgVal::U64(n) = ms {
        return (*n).clamp(1, MAX_TIMEOUT_MS);
    }
    if let Some(e) = env_ms {
        return e;
    }
    default_timeout_ms(spec)
}

fn program_strategy() -> impl Strategy<Value = String> {
    let prefix = prop::sample::select(vec!["", "./", "/usr/bin/", "C:\\rust\\bin\\", "C:/tools/"]);
    let name = prop::sample::select(vec!["cargo", "cargo.exe", "CARGO", "Cargo.Exe", "cargo.sh", "python", "cargo-x", "make", ""]);
    (prefix, name).prop_map(|(p, n)| format!("{p}{n}"))
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_025_resolve_timeout_precedence_and_clamps(
        secs in arg_val(),
        ms in arg_val(),
        env_ms in prop::option::of(prop_oneof![Just(1u64), Just(1000), Just(45_000), Just(600_000), Just(3_600_000), 1u64..=3_600_000]),
        program in program_strategy(),
        shell in any::<bool>(),
    ) {
        let spec = if shell {
            CmdSpec { name: "cmd".into(), program: String::new(), args: vec!["echo ok".into()], shell: true }
        } else {
            spec_for(&program)
        };
        let args = args_json(&secs, &ms);
        let got = resolve_timeout_ms(&args, &spec, env_ms);
        let expected = ref_timeout(&secs, &ms, env_ms, &spec);
        prop_assert_eq!(got, expected, "args={} shell={} program={} env={:?}", args, shell, program, env_ms);
        prop_assert!(got > 0, "resolved timeout must be positive: {}", got);
        prop_assert!(got <= MAX_TIMEOUT_SECS * 1000, "resolved timeout must respect the 1h cap: {}", got);

        // timeout_secs strictly dominates everything else.
        if let ArgVal::U64(n) = secs {
            prop_assert_eq!(got, n.clamp(1, MAX_TIMEOUT_SECS) * 1000);
        } else if let ArgVal::U64(n) = ms {
            // timeout_ms dominates env and defaults.
            prop_assert_eq!(got, n.clamp(1, MAX_TIMEOUT_MS));
        } else if let Some(e) = env_ms {
            // Env override applies only when no explicit argument is present.
            prop_assert_eq!(got, e);
        }
    }

    #[test]
    fn prop_bug_025_default_timeout_depends_on_cargo_basename(program in program_strategy(), shell in any::<bool>()) {
        let spec = if shell { CmdSpec { name: "cmd".into(), program: String::new(), args: vec!["echo ok".into()], shell: true } } else { spec_for(&program) };
        let got = default_timeout_ms(&spec);
        let base = program.replace('\\', "/").rsplit('/').next().unwrap_or("").to_ascii_lowercase();
        let expected = if !shell && (base == "cargo" || base == "cargo.exe") { 300_000 } else { 120_000 };
        prop_assert_eq!(got, expected, "program={} shell={}", program, shell);
    }

    #[test]
    fn prop_bug_025_parse_timeout_secs_clamps_and_rejects(raw in prop::collection::vec(prop::sample::select(vec!["0","1","2"," 45 ","45","3599","3600","3601","999999","-5","abc","","1.5","+7","18446744073709551615","18446744073709551616"]), 1..=2).prop_map(|v| v.concat())) {
        let got = parse_timeout_secs(&raw);
        let expected = raw.trim().parse::<u64>().ok().filter(|n| *n > 0).map(|n| n.min(MAX_TIMEOUT_SECS) * 1000);
        prop_assert_eq!(got, expected, "raw={:?}", raw);
    }

    #[test]
    fn prop_bug_025_parse_timeout_numeric_roundtrip(n in any::<u64>()) {
        let s = n.to_string();
        let expected = if n == 0 { None } else { Some(n.min(MAX_TIMEOUT_SECS) * 1000) };
        prop_assert_eq!(parse_timeout_secs(&s), expected, "n={}", n);
        prop_assert_eq!(parse_timeout_secs(&format!("  {s}  ")), expected);
    }
}

// ---------------------------------------------------------------------------
// BUG-030: verify commands go through the same sandbox wrapper as shell
// ---------------------------------------------------------------------------

fn arg_token() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["--all-targets", "--workspace", "-q", "src/lib.rs", "a b", "x;y", "中文", "run", "test"]).prop_map(str::to_string)
}

fn ws_path() -> impl Strategy<Value = String> {
    if cfg!(windows) {
        Just(r"C:\tea prop ws".to_string())
    } else {
        Just("/tea prop ws".to_string())
    }
}

fn natural_command(program: &str, args: &[String]) -> String {
    let mut parts = vec![program.to_string()];
    parts.extend(args.iter().cloned());
    parts.join(" ")
}

fn cmd_parts(cmd: tokio::process::Command) -> (String, Vec<String>) {
    let std_cmd = cmd.as_std();
    let program = std_cmd.get_program().to_string_lossy().into_owned();
    let args = std_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    (program, args)
}

#[cfg(windows)]
fn expected_wrapper(spec: &CmdSpec, ws: &std::path::Path, mode: crate::sandbox::SandboxMode) -> (String, Vec<String>) {
    use crate::sandbox::{lowbox_helper_args, lowbox_helper_exe, SandboxMode};
    if matches!(mode, SandboxMode::Lowbox) {
        let raw = if spec.shell {
            format!("cmd.exe /C {}", spec.args.join(" "))
        } else {
            let mut raw = windows_quote(&spec.program);
            for a in &spec.args {
                raw.push(' ');
                raw.push_str(&windows_quote(a));
            }
            raw
        };
        (lowbox_helper_exe().to_string_lossy().into_owned(), lowbox_helper_args(ws, &raw))
    } else if spec.shell {
        ("cmd".to_string(), vec!["/C".to_string(), spec.args.join(" ")])
    } else {
        (spec.program.clone(), spec.args.clone())
    }
}

#[cfg(target_os = "linux")]
fn expected_wrapper(spec: &CmdSpec, ws: &std::path::Path, mode: crate::sandbox::SandboxMode) -> (String, Vec<String>) {
    use crate::sandbox::{bwrap_launch_argv, find_bwrap, LaunchPlan, SandboxMode};
    let (program, args) = if spec.shell { ("sh".to_string(), vec!["-c".to_string(), spec.args.join(" ")]) } else { (spec.program.clone(), spec.args.clone()) };
    if matches!(mode, SandboxMode::Auto | SandboxMode::Bwrap) && find_bwrap().is_some() {
        if let LaunchPlan::Wrapped { program, args } = bwrap_launch_argv(&program, &args, ws) {
            return (program, args);
        }
    }
    (program, args)
}

#[cfg(target_os = "macos")]
fn expected_wrapper(spec: &CmdSpec, ws: &std::path::Path, mode: crate::sandbox::SandboxMode) -> (String, Vec<String>) {
    use crate::sandbox::{seatbelt_launch, LaunchPlan, SandboxMode};
    let (program, args) = if spec.shell { ("sh".to_string(), vec!["-c".to_string(), spec.args.join(" ")]) } else { (spec.program.clone(), spec.args.clone()) };
    if matches!(mode, SandboxMode::Auto | SandboxMode::Seatbelt) && std::path::Path::new("/usr/bin/sandbox-exec").exists() {
        if let LaunchPlan::Wrapped { program, args } = seatbelt_launch(&program, &args, ws) {
            return (program, args);
        }
    }
    (program, args)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn expected_wrapper(spec: &CmdSpec, _ws: &std::path::Path, _mode: crate::sandbox::SandboxMode) -> (String, Vec<String>) {
    if spec.shell {
        ("sh".to_string(), vec!["-c".to_string(), spec.args.join(" ")])
    } else {
        (spec.program.clone(), spec.args.clone())
    }
}

#[cfg(not(windows))]
fn expected_shell_command(command: &str, ws: &std::path::Path, mode: crate::sandbox::SandboxMode) -> (String, Vec<String>) {
    use crate::sandbox::SandboxMode;
    #[cfg(target_os = "linux")]
    {
        use crate::sandbox::{bwrap_launch, find_bwrap, LaunchPlan};
        let _ = (ws, mode);
        if matches!(mode, SandboxMode::Auto | SandboxMode::Bwrap) && find_bwrap().is_some() {
            if let LaunchPlan::Wrapped { program, args } = bwrap_launch(command, ws) {
                return (program, args);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        use crate::sandbox::{seatbelt_launch, LaunchPlan};
        if matches!(mode, SandboxMode::Auto | SandboxMode::Seatbelt) && std::path::Path::new("/usr/bin/sandbox-exec").exists() {
            if let LaunchPlan::Wrapped { program, args } = seatbelt_launch("sh", &["-c".to_string(), command.to_string()], ws) {
                return (program, args);
            }
        }
    }
    let _ = (ws, mode);
    ("sh".to_string(), vec!["-c".to_string(), command.to_string()])
}

#[cfg(windows)]
fn expected_shell_command(command: &str, ws: &std::path::Path, mode: crate::sandbox::SandboxMode) -> (String, Vec<String>) {
    // On Windows the shell wrapper is `cmd /C <command>` (or the lowbox helper).
    let spec = CmdSpec { name: "sh".into(), program: String::new(), args: vec![command.to_string()], shell: true };
    expected_wrapper(&spec, ws, mode)
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_030_verify_uses_same_sandbox_wrapper_as_shell(
        shell in any::<bool>(),
        program in prop::sample::select(vec!["cargo", "pytest", "cmake", "echo"]).prop_map(str::to_string),
        args in prop::collection::vec(arg_token(), 0..=3),
        ws in ws_path(),
        mode_idx in 0usize..4,
    ) {
        use crate::sandbox::SandboxMode;
        let mode = match mode_idx {
            0 => SandboxMode::None,
            1 => SandboxMode::Auto,
            2 => if cfg!(windows) { SandboxMode::Lowbox } else if cfg!(target_os = "macos") { SandboxMode::Seatbelt } else { SandboxMode::Bwrap },
            _ => if cfg!(windows) { SandboxMode::Lowbox } else if cfg!(target_os = "linux") { SandboxMode::Landlock } else { SandboxMode::Seatbelt },
        };
        let ws_path = std::path::PathBuf::from(&ws);
        let spec = if shell {
            CmdSpec { name: "cmd1".into(), program: String::new(), args: vec![natural_command(&program, &args)], shell: true }
        } else {
            CmdSpec { name: "cmd1".into(), program: program.clone(), args: args.clone(), shell: false }
        };
        let (got_prog, got_args) = cmd_parts(build_verify_command(&spec, &ws_path, mode));
        let (exp_prog, exp_args) = expected_wrapper(&spec, &ws_path, mode);
        prop_assert_eq!(&got_prog, &exp_prog, "program mismatch for shell={} mode={:?}", shell, mode);
        prop_assert_eq!(&got_args, &exp_args, "args mismatch for shell={} mode={:?}", shell, mode);

        if spec.shell {
            // A shell verify command is wrapped exactly like the shell tool's
            // command string (same program and argv prefix).
            let command = &spec.args[0];
            let (shell_prog, shell_args) = expected_shell_command(command, &ws_path, mode);
            prop_assert_eq!(got_prog.to_ascii_lowercase(), shell_prog.to_ascii_lowercase(), "shell wrapper program differs");
            prop_assert_eq!(got_args, shell_args, "shell wrapper args differ for command={:?} mode={:?}", command, mode);
        }
    }
}
