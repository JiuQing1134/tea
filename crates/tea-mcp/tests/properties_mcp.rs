//! Property tests for tea-mcp bug regressions:
//! - BUG-125 circuit breaker / auto-restart state machine over generated
//!   request sequences (ok, JSON-RPC error, tool isError, transport failure)
//! - BUG-132 stdio env scrubbing: child env == baseline ∪ pass_env ∩ parent ∪ explicit

use proptest::prelude::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tea_mcp::{baseline_env_vars, McpServerConfig, McpSession, BREAKER_THRESHOLD};

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    key: &'static str,
    prev: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, val: &std::ffi::OsStr) -> Self {
        let prev = std::env::var_os(key);
        std::env::set_var(key, val);
        EnvGuard { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}

fn fake_cfg(name: &str, timeout_ms: u64) -> McpServerConfig {
    McpServerConfig {
        name: name.into(),
        command: env!("CARGO_BIN_EXE_tea-fake-mcp").into(),
        args: vec![],
        url: None,
        headers: Default::default(),
        oauth: None,
        timeout_ms: Some(timeout_ms),
        allow_tools: None,
        env: Default::default(),
        inherit_env: false,
        pass_env: vec![],
        cwd: None,
    }
}

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 10, max_shrink_iters: 256, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn prop_cfg_env() -> ProptestConfig {
    ProptestConfig { cases: 8, max_shrink_iters: 256, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn prop_cfg_pure() -> ProptestConfig {
    ProptestConfig { cases: 48, max_shrink_iters: 2_048, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

// ---------------------------------------------------------------------------
// BUG-125: restart + circuit breaker state machine
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum ReqOp {
    /// Successful request: resets the consecutive transport-failure counter.
    Echo,
    /// JSON-RPC error from a live server: never counts toward the breaker and
    /// does not reset it.
    RpcErr,
    /// Tool `isError` result: request-level success, resets the counter.
    ToolErr,
    /// Server process exits mid-request: transport failure, triggers restart.
    Die,
}

fn req_op() -> impl Strategy<Value = ReqOp> {
    prop_oneof![
        4 => Just(ReqOp::Echo),
        2 => Just(ReqOp::RpcErr),
        1 => Just(ReqOp::ToolErr),
        2 => Just(ReqOp::Die),
    ]
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_125_breaker_state_machine_over_request_sequences(ops in prop::collection::vec(req_op(), 0..=6)) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let session = tokio::time::timeout(Duration::from_secs(20), McpSession::connect(&fake_cfg("breaker", 5000)))
                .await
                .expect("connect timed out")
                .expect("connect fake mcp");
            let mut consec: u32 = 0;
            let mut restarts: u32 = 0;
            let mut proc_alive = true;
            let mut breaker_open = false;

            for (i, op) in ops.iter().enumerate() {
                if breaker_open {
                    // Open breaker fails fast without touching/spawning the server.
                    let t0 = Instant::now();
                    let e = session.client.call_tool("echo", json!({"text": "fast"})).await.expect_err("open breaker must fail fast");
                    prop_assert!(e.contains("circuit open"), "expected circuit-open error, got {}", e);
                    prop_assert!(t0.elapsed() < Duration::from_secs(4), "circuit-open failure took {:?}", t0.elapsed());
                    prop_assert_eq!(session.client.restart_count(), restarts, "open breaker must not restart");
                    break;
                }
                // A dead process forces a restart before the next request. A `die`
                // op restarts immediately (without replaying the failed call) and
                // leaves a fresh live process behind.
                let restarted_before = !proc_alive;
                match op {
                    ReqOp::Echo => {
                        let r = session.client.call_tool("echo", json!({"text": format!("m{i}")})).await;
                        let expected = format!("echo: m{i}");
                        prop_assert_eq!(r.as_deref(), Ok(expected.as_str()), "op {} echo", i);
                        if restarted_before {
                            restarts += 1;
                        }
                        proc_alive = true;
                        consec = 0;
                    }
                    ReqOp::RpcErr => {
                        let e = session.client.call_tool("nope", json!({})).await.expect_err("unknown tool must be a JSON-RPC error");
                        prop_assert!(e.contains("-32602"), "op {} rpc error: {}", i, e);
                        if restarted_before {
                            restarts += 1;
                        }
                        proc_alive = true;
                        // JSON-RPC errors neither count nor reset.
                    }
                    ReqOp::ToolErr => {
                        let e = session.client.call_tool("fail", json!({})).await.expect_err("fail tool returns isError");
                        prop_assert!(e.contains("boom"), "op {} tool error: {}", i, e);
                        if restarted_before {
                            restarts += 1;
                        }
                        proc_alive = true;
                        // isError is a successful request at the transport level.
                        consec = 0;
                    }
                    ReqOp::Die => {
                        let e = session.client.call_tool("die", json!({})).await.expect_err("die must fail");
                        prop_assert!(
                            e.contains("exited") || e.contains("closed") || e.contains("not running"),
                            "op {} die error: {}",
                            i,
                            e
                        );
                        restarts += 1;
                        proc_alive = true;
                        consec += 1;
                        if consec >= BREAKER_THRESHOLD {
                            breaker_open = true;
                        }
                    }
                }
                prop_assert_eq!(session.client.restart_count(), restarts, "restart count after op {} ({:?})", i, op);
            }

            if breaker_open {
                // Open breaker fails fast without touching/spawning the server.
                let t0 = Instant::now();
                let e = session.client.call_tool("echo", json!({"text": "fast"})).await.expect_err("open breaker must fail fast");
                prop_assert!(e.contains("circuit open"), "expected circuit-open error, got {}", e);
                prop_assert!(t0.elapsed() < Duration::from_secs(4), "circuit-open failure took {:?}", t0.elapsed());
                prop_assert_eq!(session.client.restart_count(), restarts, "open breaker must not restart");
            } else {
                // Still healthy: one more request succeeds and only restarts if
                // the previous op left the process dead.
                let expect_extra = if proc_alive { 0 } else { 1 };
                let r = session.client.call_tool("echo", json!({"text": "final"})).await.expect("healthy session must answer");
                prop_assert_eq!(r, "echo: final");
                prop_assert_eq!(session.client.restart_count(), restarts + expect_extra);
            }

            session.shutdown().await;
            let e = session.client.call_tool("echo", json!({"text": "after"})).await.expect_err("shutdown is terminal");
            prop_assert!(e.contains("not running") || e.contains("shut down"), "{}", e);
            Ok(())
        })?;
    }
}

// ---------------------------------------------------------------------------
// BUG-132: stdio environment scrubbing
// ---------------------------------------------------------------------------

fn baseline_ref(name: &str) -> bool {
    baseline_env_vars().contains(&name)
}

fn env_tokens() -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(vec!["a", "b", "1", "_", "-", "值", " "]), 1..=4).prop_map(|v| v.concat())
}

proptest! {
    #![proptest_config(prop_cfg_pure())]

    #[test]
    fn prop_bug_132_baseline_env_is_safe_and_complete(_dummy in Just(())) {
        let baseline = baseline_env_vars();
        for required in ["PATH", "HOME", "TEMP", "TMP"] {
            prop_assert!(baseline.contains(&required), "baseline env must include {required}");
        }
        for name in baseline {
            prop_assert!(!name.is_empty(), "baseline env names must be non-empty");
            let up = name.to_ascii_uppercase();
            for banned in ["KEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL", "PASSWD"] {
                prop_assert!(!up.contains(banned), "baseline env var {name} looks credential-like ({banned})");
            }
            prop_assert!(!name.contains('='), "invalid baseline env name {name}");
            prop_assert!(!name.contains('\0'), "invalid baseline env name {name}");
        }
        if cfg!(windows) {
            for required in ["PATHEXT", "SYSTEMROOT", "COMSPEC", "WINDIR"] {
                prop_assert!(baseline.contains(&required), "Windows baseline must include {required}");
            }
        }
    }

    #[test]
    fn prop_bug_132_invalid_env_and_pass_env_names_rejected_before_spawn(
        bad_name in prop_oneof![
            Just(String::new()),
            Just("A=B".to_string()),
            Just("A\0B".to_string()),
            Just("=".to_string()),
            Just("a=b=c".to_string()),
            Just("A\u{0}".to_string()),
        ],
        kind in 0usize..4,
    ) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let opener: tea_mcp::Opener = std::sync::Arc::new(|_url: &str| {});
            let mut cfg = fake_cfg("bad", 5000);
            match kind {
                0 => {
                    cfg.env.insert(bad_name.clone(), "v".into());
                }
                1 => {
                    cfg.env.insert("OK_KEY".into(), "v\0with-nul".into());
                }
                2 => {
                    cfg.pass_env.push(bad_name.clone());
                }
                _ => {
                    cfg.headers.insert(bad_name.clone(), "v".into());
                }
            }
            let err = McpSession::connect_with_opener(&cfg, opener).await.err().expect("invalid config must be rejected");
            prop_assert!(
                err.contains("invalid env key") || err.contains("NUL") || err.contains("invalid pass_env name") || err.contains("invalid HTTP header name"),
                "kind={} name={:?} err={}",
                kind,
                bad_name,
                err
            );
            Ok(())
        })?;
    }
}

const SENTINEL: &str = "TEA_PROP_MCP_SENTINEL";
const SECOND: &str = "TEA_PROP_MCP_SECOND";
const UNSET: &str = "TEA_PROP_MCP_9f3c_DEFINITELY_UNSET";
const MISSING: &str = "TEA_PROP_MCP_9f3c_PASS_MISSING";

#[derive(Clone, Debug)]
struct EnvCase {
    inherit_env: bool,
    pass_env: Vec<String>,
    explicit: BTreeMap<String, String>,
}

fn env_case() -> impl Strategy<Value = EnvCase> {
    let keys = ["EXPL_A", "EXPL_B", "PATH", SENTINEL, "TEMP"];
    let pass_keys = [SENTINEL, SECOND, "PATH", UNSET, MISSING, "TEMP"];
    (
        prop_oneof![4 => Just(false), 1 => Just(true)],
        prop::collection::vec(prop::sample::select(pass_keys.to_vec()), 0..=4),
        prop::collection::vec((prop::sample::select(keys.to_vec()), env_tokens()), 0..=3),
    )
        .prop_map(|(inherit_env, pass_env, explicit)| {
            let mut pass_env: Vec<String> = pass_env.into_iter().map(str::to_string).collect();
            pass_env.sort();
            pass_env.dedup();
            let mut map = BTreeMap::new();
            for (k, v) in explicit {
                map.entry(k.to_string()).or_insert(v);
            }
            EnvCase { inherit_env, pass_env, explicit: map }
        })
}

fn parent_value(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn expected_child_env(case: &EnvCase, probe: &str) -> String {
    if let Some(v) = case.explicit.get(probe) {
        return v.clone();
    }
    if case.inherit_env {
        return parent_value(probe).unwrap_or_else(|| "(unset)".to_string());
    }
    if baseline_ref(probe) || case.pass_env.contains(&probe.to_string()) {
        return parent_value(probe).unwrap_or_else(|| "(unset)".to_string());
    }
    "(unset)".to_string()
}

proptest! {
    #![proptest_config(prop_cfg_env())]

    #[test]
    fn prop_bug_132_child_env_equals_baseline_pass_and_explicit(case in env_case(), second_value in env_tokens(), sentinel_value in env_tokens()) {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Make sure the unset probes really are unset in the parent.
        let _u1 = EnvGuard::set(UNSET, std::ffi::OsStr::new(""));
        std::env::remove_var(UNSET);
        let _u2 = EnvGuard::set(MISSING, std::ffi::OsStr::new(""));
        std::env::remove_var(MISSING);
        let _g1 = EnvGuard::set(SENTINEL, std::ffi::OsStr::new(&sentinel_value));
        let _g2 = EnvGuard::set(SECOND, std::ffi::OsStr::new(&second_value));

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut cfg = fake_cfg("envprop", 5000);
            cfg.args = vec!["--env-tool".into()];
            cfg.inherit_env = case.inherit_env;
            cfg.pass_env = case.pass_env.clone();
            cfg.env = case.explicit.clone();
            let session = tokio::time::timeout(Duration::from_secs(20), McpSession::connect(&cfg))
                .await
                .expect("connect timed out")
                .expect("connect");
            let probes = [SENTINEL, SECOND, "PATH", "TEMP", "EXPL_A", "EXPL_B", UNSET, MISSING];
            for probe in probes {
                let got = session.client.call_tool("get_env", json!({"name": probe})).await.expect("get_env call");
                let expected = expected_child_env(&case, probe);
                prop_assert_eq!(&got, &expected, "probe={} case={:?}", probe, case);
            }
            session.shutdown().await;
            Ok(())
        })?;
    }
}
