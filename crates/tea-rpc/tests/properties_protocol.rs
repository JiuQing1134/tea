//! Property tests for the tea-rpc protocol and server (BUG-036, BUG-050, BUG-099).
//!
//! - BUG-050: `get_events` windows (`latest` / `before_seq` / legacy) are contiguous
//!   ascending slices of the log, and paging backward reconstructs the whole log once.
//! - BUG-099: `set_max_steps` accepts any step budget, scales the tool-call budget as
//!   `max(4*n)` (0 = unlimited) and is echoed live by `get_state`; command frames roundtrip.
//! - BUG-036: `clear_taint` / `approvals_list` / `approval_revoke` follow a model over
//!   arbitrary operation sequences and arbitrary persisted grants.

use proptest::prelude::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tea_core::RunConfig;
use tea_llm::mock::MockProvider;
use tea_llm::provider::Provider;
use tea_policy::PolicyMode;
use tea_protocol::EventLog;
use tea_rpc::protocol::CommandFrame;
use tea_rpc::{RpcConfig, RpcServer};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// Slow/IO-heavy properties (each case boots an RPC server over an in-memory duplex pipe).
fn prop_cfg_io() -> ProptestConfig {
    ProptestConfig { cases: 12, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// RAII temp dir (pid + nanos + atomic counter) for per-case workspaces.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea_rpc_props-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

type ClientWrite = tokio::io::WriteHalf<tokio::io::DuplexStream>;
type ClientLines = Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;

struct Server {
    cw: ClientWrite,
    lines: ClientLines,
    handle: tokio::task::JoinHandle<()>,
}

/// Boot an in-process RPC server over a duplex pipe with an explicit workspace/config dir.
fn start_server(workspace: &Path, config_dir: &Path, log: EventLog, policy_mode: PolicyMode) -> Server {
    let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(vec![]));
    let registry = Arc::new(tea_tools::default_registry(workspace.join(".tea/artifacts")));
    let log = Arc::new(Mutex::new(log));
    let cfg = RpcConfig {
        workspace: workspace.to_path_buf(),
        config_dir: config_dir.to_path_buf(),
        provider_name: "mock".into(),
        policy_mode,
        run_cfg: RunConfig::new("mock"),
        verify_commands: vec![],
        diagnostics: None,
        policy_rules: vec![],
        grant_sink: None,
        hooks: None,
        verifier_model: None,
        subagent: None,
        task_max_concurrent: 3,
    };
    let server = RpcServer::new(cfg, provider, registry, log);
    let (client, server_io) = tokio::io::duplex(256 * 1024);
    let (sr, sw) = tokio::io::split(server_io);
    let handle = tokio::spawn(async move {
        let _ = server.run(sr, sw).await;
    });
    let (cr, cw) = tokio::io::split(client);
    Server { cw, lines: BufReader::new(cr).lines(), handle }
}

async fn send(cw: &mut ClientWrite, value: &Value) {
    let mut line = value.to_string();
    line.push('\n');
    cw.write_all(line.as_bytes()).await.expect("write rpc command");
    cw.flush().await.expect("flush rpc command");
}

async fn read_json(lines: &mut ClientLines) -> Value {
    let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.expect("rpc read timeout").expect("rpc read").expect("rpc stream closed");
    serde_json::from_str(&line).expect("rpc line must be valid JSON")
}

/// Read records until the response carrying `id` arrives; return it.
async fn response_for(lines: &mut ClientLines, id: &str) -> Value {
    for _ in 0..100_000 {
        let v = read_json(lines).await;
        if v["type"] == "response" && v["id"] == id {
            return v;
        }
    }
    panic!("no response for id {id}");
}

async fn shutdown(mut server: Server) {
    send(&mut server.cw, &json!({"id": "shutdown", "type": "shutdown"})).await;
    let resp = response_for(&mut server.lines, "shutdown").await;
    assert_eq!(resp["success"], true, "{resp}");
    drop(server.cw);
    let _ = tokio::time::timeout(Duration::from_secs(5), server.handle).await;
}

fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("build current-thread runtime").block_on(fut)
}

/// Event log with `n` sequential `history/note` events (seq 1..=n).
fn history_log(n: usize) -> EventLog {
    let mut log = EventLog::new("ses_props_events");
    for i in 1..=n {
        log.emit("history/note", json!({"n": i}));
    }
    log
}

fn seqs_of(response: &Value) -> Vec<u64> {
    response["data"]["events"].as_array().expect("events array").iter().map(|e| e["seq"].as_u64().expect("event seq")).collect()
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-099: `set_max_steps` roundtrips through JSON for any u32 (including 0 = unlimited
    /// and values far above the old fixed 32-step budget), preserving the correlation id.
    #[test]
    fn prop_bug_099_set_max_steps_command_roundtrips(max_steps in any::<u32>(), id in prop::option::of("[a-z0-9_-]{1,10}")) {
        let frame = CommandFrame { id: id.clone(), command: tea_rpc::RpcCommand::SetMaxSteps { max_steps } };
        let value = serde_json::to_value(&frame).expect("serialize command frame");
        prop_assert_eq!(value["type"].as_str(), Some("set_max_steps"));
        prop_assert_eq!(value["max_steps"].as_u64(), Some(u64::from(max_steps)));
        prop_assert_eq!(value.get("id").and_then(|v| v.as_str()), id.as_deref());
        let parsed: CommandFrame = serde_json::from_value(value).expect("parse command frame");
        prop_assert_eq!(parsed.id.as_deref(), id.as_deref());
        prop_assert_eq!(parsed.command, tea_rpc::RpcCommand::SetMaxSteps { max_steps });
    }

    /// BUG-099 / BUG-050: arbitrary command-shaped JSON (generated ids, step budgets, event
    /// windows, modes, texts) parses, re-serializes and reparses to the same command.
    #[test]
    fn prop_bug_099_command_frames_are_lossless(
        kind in 0u8..8,
        id in prop::option::of("[a-zA-Z0-9_-]{1,12}"),
        n in any::<u32>(),
        a in any::<u64>(),
        b in prop::option::of(1usize..5000),
        text in "[ -~]{0,24}",
    ) {
        let (cmd, expected_type) = match kind {
            0 => (json!({"type": "set_max_steps", "max_steps": n}), "set_max_steps"),
            1 => (json!({"type": "get_events", "after_seq": a, "limit": b}), "get_events"),
            2 => (json!({"type": "get_state"}), "get_state"),
            3 => (json!({"type": "set_policy_mode", "mode": text}), "set_policy_mode"),
            4 => (json!({"type": "prompt", "text": text}), "prompt"),
            5 => (json!({"type": "clear_taint"}), "clear_taint"),
            6 => (json!({"type": "approval_revoke", "index": b}), "approval_revoke"),
            _ => (json!({"type": "set_step_timeout", "secs": n}), "set_step_timeout"),
        };
        prop_assert_eq!(cmd["type"].as_str(), Some(expected_type));
        let mut full = cmd.clone();
        if let Some(id) = &id {
            full["id"] = json!(id);
        }
        let frame: CommandFrame = serde_json::from_value(full).expect("command-shaped JSON must parse");
        prop_assert_eq!(frame.id.as_deref(), id.as_deref());
        let round = serde_json::to_value(&frame).expect("serialize");
        let frame2: CommandFrame = serde_json::from_value(round).expect("reparse");
        prop_assert_eq!(frame2.id.as_deref(), frame.id.as_deref());
        prop_assert_eq!(frame2.command, frame.command);
    }

    /// BUG-050: command deserialization never panics on arbitrary text or arbitrary JSON.
    #[test]
    fn prop_bug_050_command_parse_never_panics(
        raw in prop::collection::vec(any::<char>(), 0..64).prop_map(|v| v.into_iter().collect::<String>()),
        json_text in "[{}\\[\\]\",:a-z0-9_ ]{0,60}",
    ) {
        let _ = serde_json::from_str::<CommandFrame>(&raw);
        if let Ok(value) = serde_json::from_str::<Value>(&json_text) {
            let _ = serde_json::from_value::<CommandFrame>(value);
        }
    }
}

proptest! {
    #![proptest_config(prop_cfg_io())]

    /// BUG-050: for any log length and (after_seq, limit, before_seq, latest/tail) window,
    /// `get_events` returns exactly the matching contiguous slice: legacy = first `limit`
    /// matching events (`has_more` = newer remain, `omitted` = 0), latest/before_seq = last
    /// `limit` matching events (`has_more` = `omitted > 0`), always ascending.
    #[test]
    fn prop_bug_050_get_events_windows_are_exact_slices(
        n in 0usize..=25,
        limit in 1usize..=8,
        after_seq in 0u64..=27,
        before_seq in prop::option::of(0u64..=27),
        tail_alias in prop::option::of(any::<bool>()),
    ) {
        let dir = TempDir::new("events");
        let ws = dir.path().join("ws");
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        let log = history_log(n);
        let want_latest = tail_alias == Some(true);

        let expected_seq = |seqs: &[u64]| -> Vec<u64> {
            let matching: Vec<u64> = seqs.iter().copied().filter(|s| *s > after_seq && before_seq.is_none_or(|b| *s < b)).collect();
            if want_latest || before_seq.is_some() {
                let skip = matching.len().saturating_sub(limit);
                matching[skip..].to_vec()
            } else {
                let take = matching.len().min(limit);
                matching[..take].to_vec()
            }
        };
        let all: Vec<u64> = (1..=n as u64).collect();
        let matching_len = all.iter().filter(|s| **s > after_seq && before_seq.is_none_or(|b| **s < b)).count();
        let expected = expected_seq(&all);
        let (want_has_more, want_omitted) = if want_latest || before_seq.is_some() {
            (expected.len() < matching_len, matching_len - expected.len())
        } else {
            (expected.len() < matching_len, 0)
        };

        let answer = block_on(async {
            let mut server = start_server(&ws, &cfg, log, PolicyMode::FullAccess);
            let mut cmd = json!({"id": "w1", "type": "get_events", "after_seq": after_seq, "limit": limit});
            if let Some(latest) = tail_alias {
                cmd["latest"] = json!(latest);
            }
            if let Some(b) = before_seq {
                cmd["before_seq"] = json!(b);
            }
            send(&mut server.cw, &cmd).await;
            let resp = response_for(&mut server.lines, "w1").await;
            shutdown(server).await;
            resp
        });

        prop_assert_eq!(&answer["success"], &json!(true), "{}", answer);
        prop_assert_eq!(seqs_of(&answer), expected.clone());
        prop_assert_eq!(answer["data"]["count"].as_u64(), Some(expected.len() as u64));
        prop_assert_eq!(answer["data"]["first_seq"].as_u64(), expected.first().copied());
        prop_assert_eq!(answer["data"]["last_seq"].as_u64(), Some(n as u64));
        prop_assert_eq!(answer["data"]["has_more"].as_bool(), Some(want_has_more), "{}", answer);
        prop_assert_eq!(answer["data"]["omitted"].as_u64(), Some(want_omitted as u64), "{}", answer);
    }

    /// BUG-050: starting from the newest window (`latest: true`, `after_seq: 0`) and paging
    /// backward via `before_seq = first_seq` until `has_more == false` reconstructs the
    /// entire log exactly once, with strictly decreasing pages and no gaps/duplicates.
    #[test]
    fn prop_bug_050_backward_paging_reconstructs_the_whole_log(n in 0usize..=20, limit in 1usize..=6) {
        let dir = TempDir::new("paging");
        let ws = dir.path().join("ws");
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        let log = history_log(n);

        let (pages, final_has_more) = block_on(async {
            let mut server = start_server(&ws, &cfg, log, PolicyMode::FullAccess);
            let mut pages: Vec<Vec<u64>> = Vec::new();
            let mut before: Option<u64> = None;
            let mut last_has_more = true;
            let mut id = 0usize;
            // Bound the loop independently of the server so a no-progress bug fails instead of hanging.
            while last_has_more && id <= n + 2 {
                let req_id = format!("p{id}");
                let mut cmd = json!({"id": req_id, "type": "get_events", "after_seq": 0, "limit": limit, "latest": true});
                if let Some(b) = before {
                    cmd["before_seq"] = json!(b);
                }
                send(&mut server.cw, &cmd).await;
                let resp = response_for(&mut server.lines, &req_id).await;
                assert_eq!(resp["success"], true, "{}", resp);
                let seqs = seqs_of(&resp);
                last_has_more = resp["data"]["has_more"].as_bool().unwrap_or(false);
                if last_has_more {
                    assert_eq!(seqs.len(), limit, "a page with has_more must be full: {}", resp);
                    assert!(seqs.iter().all(|s| before.is_none_or(|b| *s < b)), "older page must precede before_seq: {}", resp);
                }
                if let Some(first) = seqs.first() {
                    if let Some(prev) = before {
                        assert!(*first < prev, "paging must make progress: first {} >= before {}", first, prev);
                    }
                    before = Some(*first);
                } else {
                    assert!(!last_has_more, "empty page must not claim has_more: {}", resp);
                }
                pages.push(seqs);
                id += 1;
            }
            shutdown(server).await;
            (pages, last_has_more)
        });

        prop_assert!(!final_has_more, "paging stopped before reaching the start of the log: {:?}", pages);
        let mut rebuilt: Vec<u64> = Vec::new();
        for page in pages.iter().rev() {
            rebuilt.extend(page.iter().copied());
        }
        let expected: Vec<u64> = (1..=n as u64).collect();
        prop_assert_eq!(rebuilt, expected);
    }

    /// BUG-099: for any sequence of live `set_max_steps` changes, each response echoes the
    /// requested budget, `max_tool_calls` scales as `4*n` (saturating; 0 stays unlimited),
    /// and every following `get_state` reports the latest effective budget.
    #[test]
    fn prop_bug_099_set_max_steps_live_visible_and_scales_tool_budget(steps in prop::collection::vec(any::<u32>(), 1..=5)) {
        let dir = TempDir::new("steps");
        let ws = dir.path().join("ws");
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        let log = EventLog::new("ses_props_steps");

        let results = block_on(async {
            let mut server = start_server(&ws, &cfg, log, PolicyMode::FullAccess);
            let mut out: Vec<(u32, Value, Value)> = Vec::new();
            // Default before any change: unlimited.
            send(&mut server.cw, &json!({"id": "s0", "type": "get_state"})).await;
            let initial = response_for(&mut server.lines, "s0").await;
            out.push((0, initial, Value::Null));
            for (i, n) in steps.iter().enumerate() {
                let set_id = format!("set{i}");
                send(&mut server.cw, &json!({"id": set_id, "type": "set_max_steps", "max_steps": n})).await;
                let resp = response_for(&mut server.lines, &set_id).await;
                let state_id = format!("state{i}");
                send(&mut server.cw, &json!({"id": state_id, "type": "get_state"})).await;
                let state = response_for(&mut server.lines, &state_id).await;
                out.push((*n, resp, state));
            }
            shutdown(server).await;
            out
        });

        prop_assert_eq!(&results[0].1["success"], &json!(true));
        prop_assert_eq!(results[0].1["data"]["max_steps"].as_u64(), Some(0), "default step budget is unlimited: {}", results[0].1);
        for (i, (n, resp, state)) in results.iter().enumerate().skip(1) {
            prop_assert_eq!(resp["success"].as_bool(), Some(true), "set_max_steps #{}: {}", i, resp);
            prop_assert_eq!(resp["data"]["max_steps"].as_u64(), Some(u64::from(*n)), "{}", resp);
            let want_tools = if *n == 0 { 0 } else { n.saturating_mul(4) };
            prop_assert_eq!(resp["data"]["max_tool_calls"].as_u64(), Some(u64::from(want_tools)), "{}", resp);
            prop_assert_eq!(state["success"].as_bool(), Some(true), "{}", state);
            prop_assert_eq!(state["data"]["max_steps"].as_u64(), Some(u64::from(*n)), "get_state must reflect the live budget: {}", state);
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-036: taint clearing / persisted grant listing & revocation state machine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Op {
    List,
    RevokeIndex(usize),
    RevokeAll,
    ClearTaint,
    GetState,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![Just(Op::List), (0usize..=7).prop_map(Op::RevokeIndex), Just(Op::RevokeAll), Just(Op::ClearTaint), Just(Op::GetState),]
}

fn grant(workspace: &str, resource: &str) -> tea_config::GrantRecord {
    tea_config::GrantRecord {
        workspace: workspace.to_string(),
        action: "fs.write".into(),
        resource: resource.to_string(),
        tool: "write".into(),
        created_at: "unix:1".into(),
        expires_at: None,
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 8, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() })]

    /// BUG-036: for any initial taint state, any set of persisted grants (for this workspace
    /// and another one) and any sequence of list / revoke(index or all) / clear_taint /
    /// get_state operations, the RPC server's answers and the grant file agree with the
    /// model: grants of other workspaces are never returned or removed, revoking removes
    /// exactly the indexed grant (or all of this workspace's grants), and clearing taint
    /// is idempotent, emits one `taint/cleared` event per actual clear, and is visible in
    /// `get_state`.
    #[test]
    fn prop_bug_036_taint_and_grant_operations_follow_the_model(
        ws_resources in prop::collection::vec("[a-z][a-z0-9-]{1,8}", 0..=4),
        other_resources in prop::collection::vec("[a-z][a-z0-9-]{1,8}", 0..=2),
        initial_taint in any::<bool>(),
        ops in prop::collection::vec(op_strategy(), 1..=6),
    ) {
        // Dedupe resources (add_grant dedupes identical workspace+action+resource).
        let mut ws_grants: Vec<String> = Vec::new();
        for r in &ws_resources {
            let res = format!("{r}.txt");
            if !ws_grants.contains(&res) {
                ws_grants.push(res);
            }
        }
        let mut other_grants: Vec<String> = Vec::new();
        for r in &other_resources {
            let res = format!("other-{r}.txt");
            if !other_grants.contains(&res) {
                other_grants.push(res);
            }
        }

        let dir = TempDir::new("grants");
        let ws = dir.path().join("ws");
        let other_ws = dir.path().join("other-ws");
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&other_ws).unwrap();
        let norm_ws = tea_config::normalize_workspace(&ws);
        let norm_other = tea_config::normalize_workspace(&other_ws);
        for r in &ws_grants {
            tea_config::add_grant(&cfg, &grant(&norm_ws, &tea_config::normalize_workspace(&ws.join(r)))).unwrap();
        }
        for r in &other_grants {
            tea_config::add_grant(&cfg, &grant(&norm_other, &tea_config::normalize_workspace(&other_ws.join(r)))).unwrap();
        }

        let mut log = EventLog::new("ses_props_taint");
        if initial_taint {
            log.emit("taint/raised", json!({"source": "external_tool_result", "reason": "web_fetch"}));
        }
        let mut model_grants = ws_grants.clone();
        let mut model_tainted = initial_taint;
        let mut expected_clears = 0usize;

        let outcome = block_on(async {
            let mut server = start_server(&ws, &cfg, log, PolicyMode::WorkspaceWrite);
            let mut failures: Vec<String> = Vec::new();
            for (i, op) in ops.iter().enumerate() {
                let id = format!("op{i}");
                let cmd = match op {
                    Op::List => json!({"id": id, "type": "approvals_list"}),
                    Op::RevokeIndex(k) => json!({"id": id, "type": "approval_revoke", "index": k}),
                    Op::RevokeAll => json!({"id": id, "type": "approval_revoke"}),
                    Op::ClearTaint => json!({"id": id, "type": "clear_taint"}),
                    Op::GetState => json!({"id": id, "type": "get_state"}),
                };
                send(&mut server.cw, &cmd).await;
                let resp = response_for(&mut server.lines, &id).await;
                if resp["success"] != json!(true) {
                    failures.push(format!("op {i} {op:?}: unsuccessful response {resp}"));
                    break;
                }
                match op {
                    Op::List => {
                        let listed: Vec<String> = resp["data"]["grants"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|g| g["resource"].as_str().map(str::to_string)).collect())
                            .unwrap_or_default();
                        let want: Vec<String> = model_grants.iter().map(|r| tea_config::normalize_workspace(&ws.join(r))).collect();
                        if listed != want {
                            failures.push(format!("op {i} list: got {listed:?}, want {want:?}"));
                            break;
                        }
                    }
                    Op::RevokeIndex(k) => {
                        let removed = resp["data"]["removed"].as_u64().unwrap_or(u64::MAX);
                        let should_remove = *k >= 1 && *k <= model_grants.len();
                        if should_remove {
                            if removed != 1 {
                                failures.push(format!("op {i} revoke({k}): removed {removed}, want 1 ({resp})"));
                                break;
                            }
                            model_grants.remove(*k - 1);
                        } else if removed != 0 {
                            failures.push(format!("op {i} revoke({k}): removed {removed}, want 0 ({resp})"));
                            break;
                        }
                    }
                    Op::RevokeAll => {
                        let removed = resp["data"]["removed"].as_u64().unwrap_or(u64::MAX) as usize;
                        if removed != model_grants.len() {
                            failures.push(format!("op {i} revoke-all: removed {removed}, want {}", model_grants.len()));
                            break;
                        }
                        model_grants.clear();
                    }
                    Op::ClearTaint => {
                        let cleared = resp["data"]["cleared"].as_bool().unwrap_or(false);
                        if cleared != model_tainted {
                            failures.push(format!("op {i} clear_taint: cleared {cleared}, want {}", model_tainted));
                            break;
                        }
                        if resp["data"]["tainted"] != json!(false) {
                            failures.push(format!("op {i} clear_taint: tainted must be false after clearing: {resp}"));
                            break;
                        }
                        if model_tainted {
                            expected_clears += 1;
                        }
                        model_tainted = false;
                    }
                    Op::GetState => {
                        if resp["data"]["tainted"] != json!(model_tainted) {
                            failures.push(format!("op {i} get_state: tainted {}, want {}", resp["data"]["tainted"], model_tainted));
                            break;
                        }
                        if resp["data"]["taint_reason"].is_string() != model_tainted {
                            failures.push(format!("op {i} get_state: taint_reason {:?}, tainted {}", resp["data"]["taint_reason"], model_tainted));
                            break;
                        }
                    }
                }
                // The grants file on disk always matches the model for this workspace, and
                // never loses grants belonging to other workspaces.
                let on_disk = tea_config::load_grants_checked(&cfg).expect("grants file must stay readable");
                let disk_ws: Vec<String> = on_disk
                    .iter()
                    .filter(|g| tea_config::normalize_workspace(Path::new(&g.workspace)) == norm_ws)
                    .map(|g| g.resource.clone())
                    .collect();
                let want_disk: Vec<String> = model_grants.iter().map(|r| tea_config::normalize_workspace(&ws.join(r))).collect();
                if disk_ws != want_disk {
                    failures.push(format!("op {i} disk grants {disk_ws:?}, want {want_disk:?}"));
                    break;
                }
                let disk_other = on_disk.iter().filter(|g| tea_config::normalize_workspace(Path::new(&g.workspace)) == norm_other).count();
                if disk_other != other_grants.len() {
                    failures.push(format!("op {i}: grants of other workspaces changed: {disk_other}, want {}", other_grants.len()));
                    break;
                }
            }
            // Read the event log back through get_events to check the taint/cleared count.
            send(&mut server.cw, &json!({"id": "events", "type": "get_events", "after_seq": 0, "limit": 100})).await;
            let events = response_for(&mut server.lines, "events").await;
            shutdown(server).await;
            (failures, events)
        });

        let (failures, events) = outcome;
        prop_assert!(failures.is_empty(), "{}", failures.join("; "));
        let clear_events = events["data"]["events"]
            .as_array()
            .map(|a| a.iter().filter(|e| e["type"] == "taint/cleared").count())
            .unwrap_or(0);
        prop_assert_eq!(clear_events, expected_clears, "exactly one taint/cleared event per real clear");
    }
}
