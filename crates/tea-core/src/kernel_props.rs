//! Property tests for crate-private kernel helpers (BUG-014, BUG-020, BUG-022,
//! BUG-023, BUG-024, BUG-027, BUG-049).
//!
//! Declared from `kernel.rs` as `#[cfg(test)] #[path = "kernel_props.rs"] mod props;`
//! so `use super::*` reaches the private policy/taint/repair helpers without
//! touching production code. Runner-level flows live in
//! `tests/properties_kernel_flow.rs`.

use super::*;
use crate::tool_policy::*;
use proptest::prelude::*;
use tea_llm::provider::{EventStream, ModelCaps};
use tea_policy::{Rule, Scope};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-core-kprops-{tag}-{}-{nanos}-{n}", std::process::id()));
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

fn call_id() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["c0", "c1", "c2"]).prop_map(String::from)
}

fn tool_name() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["read", "shell"]).prop_map(String::from)
}

fn tc(name: &str, args: serde_json::Value) -> ToolCall {
    ToolCall { id: "c1".into(), name: name.into(), arguments: args }
}

// ---------------------------------------------------------------------------
// BUG-014: repair_dangling_tool_calls (shared shape with tea-session normalize)
// ---------------------------------------------------------------------------

fn message_strategy() -> impl Strategy<Value = Message> {
    prop_oneof![
        3 => prop::collection::vec((call_id(), tool_name()), 0..3).prop_map(|calls| {
            Message::assistant(calls.into_iter().map(|(id, name)| Block::ToolCall { id, name, arguments: serde_json::json!({}) }).collect::<Vec<_>>())
        }),
        3 => prop::collection::vec(call_id(), 0..3).prop_map(|ids| {
            Message::user_blocks(ids.into_iter().map(|call_id| Block::ToolResult { call_id, content: vec![Block::text("real")], is_error: false }).collect::<Vec<_>>())
        }),
        2 => "[a-z]{1,8}".prop_map(Message::user),
        1 => "[a-z]{1,8}".prop_map(|s| Message::assistant(vec![Block::text(s)])),
    ]
}

/// Independent count of results `repair_dangling_tool_calls` must synthesize:
/// for each assistant with calls, ids missing from the result-bearing user
/// message immediately following it (INV-R-42: a result in a later user
/// message does not answer the call).
fn missing_results(messages: &[Message]) -> usize {
    let mut total = 0usize;
    let mut i = 0usize;
    while i < messages.len() {
        if messages[i].role != Role::Assistant {
            i += 1;
            continue;
        }
        let calls: Vec<&str> = messages[i]
            .content
            .iter()
            .filter_map(|b| match b {
                Block::ToolCall { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        if calls.is_empty() {
            i += 1;
            continue;
        }
        let mut present: HashSet<&str> = HashSet::new();
        if let Some(next) = messages.get(i + 1) {
            if next.role == Role::User && next.content.iter().any(|b| matches!(b, Block::ToolResult { .. })) {
                for b in &next.content {
                    if let Block::ToolResult { call_id, .. } = b {
                        present.insert(call_id.as_str());
                    }
                }
            }
        }
        total += calls.iter().filter(|id| !present.contains(*id)).count();
        i += 1;
    }
    total
}

/// Every assistant ToolCall is answered by a ToolResult inside the single
/// user message immediately after the assistant message (INV-R-42).
fn first_unanswered(messages: &[Message]) -> Option<String> {
    let is_result_user = |m: &Message| m.role == Role::User && m.content.iter().any(|b| matches!(b, Block::ToolResult { .. }));
    for (i, m) in messages.iter().enumerate() {
        let calls: Vec<&str> = m
            .content
            .iter()
            .filter_map(|b| match b {
                Block::ToolCall { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        if calls.is_empty() {
            continue;
        }
        let mut results: HashSet<&str> = HashSet::new();
        if let Some(next) = messages.get(i + 1) {
            if is_result_user(next) {
                for b in &next.content {
                    if let Block::ToolResult { call_id, .. } = b {
                        results.insert(call_id.as_str());
                    }
                }
            }
        }
        for id in calls {
            if !results.contains(id) {
                return Some(format!("assistant #{i} call {id} unanswered (results {results:?})"));
            }
        }
    }
    None
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-014: `repair_dangling_tool_calls` synthesizes exactly the missing
    /// results, leaves existing results intact, makes every assistant tool call
    /// answerable, and is idempotent.
    #[test]
    fn prop_bug_014_repair_dangling_tool_calls_exact_and_idempotent(messages in prop::collection::vec(message_strategy(), 0..8)) {
        let expected = missing_results(&messages);
        let mut repaired = messages.clone();
        let synthesized = repair_dangling_tool_calls(&mut repaired);
        prop_assert_eq!(synthesized, expected);
        if let Some(bad) = first_unanswered(&repaired) {
            prop_assert!(false, "unanswered call after repair: {} :: {:#?}", bad, repaired);
        }
        let mut again = repaired.clone();
        prop_assert_eq!(repair_dangling_tool_calls(&mut again), 0, "repair must be idempotent");
        prop_assert_eq!(&again, &repaired);
        // Existing ToolResult blocks survive unchanged and in order.
        let flatten = |msgs: &[Message]| -> Vec<String> {
            msgs.iter()
                .flat_map(|m| m.content.iter())
                .filter_map(|b| match b {
                    Block::ToolResult { call_id, content, is_error } => Some(format!(
                        "{call_id}|{}|{is_error}",
                        content.iter().filter_map(Block::as_text).collect::<Vec<_>>().join("")
                    )),
                    _ => None,
                })
                .collect()
        };
        let before = flatten(&messages);
        let after = flatten(&repaired);
        prop_assert_eq!(after.len(), before.len() + expected);
        let mut it = after.iter();
        for orig in &before {
            prop_assert!(it.any(|x| x == orig), "existing result {} changed or reordered", orig);
        }
        // Every synthesized block is an error with the shared unknown-result text.
        let synthetic = after.iter().filter(|s| s.ends_with("|true") && s.contains("outcome unknown")).count();
        prop_assert_eq!(synthetic, expected);
    }
}

// ---------------------------------------------------------------------------
// BUG-020: debug launch cwd/program containment
// ---------------------------------------------------------------------------

fn path_piece() -> impl Strategy<Value = Option<String>> {
    prop::option::of(
        prop::sample::select(vec!["", "  ", "python", "sub/tool", "../outside", "sub/../../outside", "sub/../tool", "./tool"]).prop_map(String::from),
    )
}

fn mode_strategy() -> impl Strategy<Value = PolicyMode> {
    prop::sample::select(vec![PolicyMode::ReadOnly, PolicyMode::WorkspaceWrite, PolicyMode::FullAccess])
}

fn effect_rank(e: Effect) -> u8 {
    match e {
        Effect::Allow => 0,
        Effect::Ask => 1,
        Effect::Deny => 2,
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-020: in WorkspaceWrite/ReadOnly a debug `launch` whose `program` or
    /// `cwd` escapes the workspace is never allowed (Ask outside read-only,
    /// Deny in read-only); inside paths keep the mode default; FullAccess skips
    /// the containment check but an explicit Deny rule still wins.
    #[test]
    fn prop_bug_020_debug_launch_containment(
        mode in mode_strategy(),
        action in prop::sample::select(vec!["launch", "stack", "attach"]).prop_map(String::from),
        program in path_piece(),
        cwd in path_piece(),
    ) {
        let dir = TempDir::new("debug");
        let policy = PolicyEngine::new(dir.path(), mode, vec![]);
        let args = serde_json::json!({"action": action, "program": program, "cwd": cwd});
        let call = tc("debug", args);
        let decision = evaluate_call_base(&policy, &call);
        let escapes = |v: &Option<String>| v.as_deref().filter(|s| !s.trim().is_empty()).is_some_and(|p| !policy.is_inside_workspace(p));
        let base_default = match mode {
            PolicyMode::FullAccess => Effect::Allow,
            PolicyMode::ReadOnly => Effect::Deny,
            PolicyMode::WorkspaceWrite => Effect::Ask,
        };
        let outside = escapes(&program) || escapes(&cwd);
        if action == "launch" {
            prop_assert!(!decision.rememberable, "launch approvals are never rememberable: {:?}", decision);
            if mode != PolicyMode::FullAccess && outside {
                prop_assert!(decision.effect != Effect::Allow, "escape must never be allowed in {:?}: {:?}", mode, decision);
                if mode == PolicyMode::ReadOnly {
                    // Read-only denies all debug actions; the mode-default Deny
                    // (priority 10) outranks neither the escape Deny nor needs a
                    // separate reason — only the effect matters.
                    prop_assert_eq!(decision.effect, Effect::Deny, "decision {:?}", decision);
                } else {
                    prop_assert_eq!(decision.effect, Effect::Ask, "decision {:?}", decision);
                }
            } else if mode == PolicyMode::FullAccess {
                prop_assert_eq!(decision.effect, Effect::Allow, "full access skips containment: {:?}", decision);
                prop_assert!(!decision.reason.contains("escapes workspace"), "{}", decision.reason);
            } else {
                prop_assert_eq!(decision.effect, base_default, "in-workspace launch keeps the mode default: {:?}", decision);
            }
        } else {
            prop_assert_eq!(decision.effect, base_default, "non-launch debug actions keep the mode default");
        }
        // An explicit Deny rule is honored in every mode (including FullAccess).
        let deny = Rule { action: "tool.debug".into(), resource: "*".into(), effect: Effect::Deny, scope: Scope::Project, reason: None, exact: false };
        let strict = PolicyEngine::new(dir.path(), mode, vec![deny]);
        let d2 = evaluate_call_base(&strict, &call);
        prop_assert_eq!(d2.effect, Effect::Deny, "explicit deny must win: {:?}", d2);
    }
}

// ---------------------------------------------------------------------------
// BUG-022: approval_request_for maps every tool to the action/resource the
// policy actually evaluates (an exact "always allow" grant matches later)
// ---------------------------------------------------------------------------

fn path_arg() -> impl Strategy<Value = Option<String>> {
    prop::option::of(prop::sample::select(vec!["a.txt", "src/lib.rs", "tests/x_test.rs", ".env", "sub/../a.txt", "../outside.txt"]).prop_map(String::from))
}

fn shell_command() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["echo hi", "cargo test", "rm -rf build", "echo $(whoami)", "echo hi > ../outside.txt"]).prop_map(String::from)
}

fn call_strategy() -> impl Strategy<Value = ToolCall> {
    prop_oneof![
        (
            prop::sample::select(vec![
                "read",
                "read_handle",
                "skill",
                "todo",
                "office_read",
                "office_check",
                "write",
                "edit",
                "revert",
                "office_create",
                "office_edit",
                "glob",
                "grep"
            ])
            .prop_map(String::from),
            path_arg()
        )
            .prop_map(|(name, path)| {
                let args = match path {
                    Some(p) => serde_json::json!({"path": p}),
                    None => serde_json::json!({}),
                };
                tc(&name, args)
            }),
        (shell_command(), prop::option::of(prop::sample::select(vec!["sub", "..", ""]).prop_map(String::from)))
            .prop_map(|(command, cwd)| tc("shell", serde_json::json!({"command": command, "cwd": cwd}))),
        (prop::option::of(prop::collection::vec("[a-z ]{1,8}", 0..2)), prop::sample::select(vec![false, true])).prop_map(|(cmds, explicit)| {
            let args = match (cmds, explicit) {
                (Some(c), _) => serde_json::json!({"commands": c}),
                (None, true) => serde_json::json!({"commands": []}),
                (None, false) => serde_json::json!({}),
            };
            tc("verify", args)
        }),
        (
            prop::sample::select(vec!["launch", "stack"]).prop_map(String::from),
            prop::option::of(prop::sample::select(vec!["python", "sub/tool", "../evil"]).prop_map(String::from)),
            prop::option::of(prop::sample::select(vec!["", "sub", "../out"]).prop_map(String::from)),
        )
            .prop_map(|(action, program, cwd)| tc("debug", serde_json::json!({"action": action, "program": program, "cwd": cwd, "args": ["-c", "x"]}))),
        prop::sample::select(vec!["view", "add", "clear"]).prop_map(String::from).prop_map(|action| tc("memory", serde_json::json!({"action": action}))),
        (
            prop::sample::select(vec!["apply_patch", "job", "web_fetch", "mcp__srv__read", "subagent", "context", "run_code", "custom_tool"])
                .prop_map(String::from),
            prop::sample::select(vec!["", "*** Begin Patch\n*** Add File: a.txt\n+hi\n*** End Patch", "garbage patch"]).prop_map(String::from),
        )
            .prop_map(|(name, patch)| tc(&name, serde_json::json!({"patch": patch, "action": "list"}))),
    ]
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-022: for every tool family and policy mode, the `(action, resource)`
    /// surfaced by `approval_request_for` is the pair the policy evaluates: an
    /// exact "always allow" rule built from it flips rememberable asks to
    /// Allow, leaves Allow as Allow, and never overrides a Deny.
    #[test]
    fn prop_bug_022_approval_request_matches_policy_grant_roundtrip(call in call_strategy(), mode in mode_strategy()) {
        let dir = TempDir::new("approval");
        let policy = PolicyEngine::new(dir.path(), mode, vec![]);
        let req = approval_request_for(&call, &policy, &ToolCtx::new(dir.path(), dir.path().join("artifacts")));
        let base = evaluate_call_base(&policy, &call);
        let (action, resource) = policy_action_resource(&call, &policy);
        prop_assert_eq!(&req.action, &action);
        prop_assert_eq!(&req.resource, &resource);
        prop_assert_eq!(&req.tool, &call.name);
        prop_assert_eq!(&req.call_id, &call.id);
        prop_assert!(req.risk.is_some());
        prop_assert!(req.preview.starts_with(&format!("{}(", call.name)), "preview={}", req.preview);

        let grant = Rule { action: req.action.clone(), resource: req.resource.clone(), effect: Effect::Allow, scope: Scope::User, reason: None, exact: true };
        let granted_policy = PolicyEngine::new(dir.path(), mode, vec![grant]);
        let granted = evaluate_call_base(&granted_policy, &call);
        match base.effect {
            Effect::Allow => prop_assert_eq!(granted.effect, Effect::Allow, "grant must not revoke an existing allow: call={:?} base={:?}", call, base),
            Effect::Deny => {
                // Hard denies (workspace escape, read-only write denial, privileged
                // / catastrophic shell findings, configured deny rules) are never
                // overridden by an exact allow (priority 72 < 75/80). The only
                // soft deny is the ReadOnly mode default (priority 10), which an
                // explicit user grant may outrank.
                let soft_readonly_default = mode == PolicyMode::ReadOnly && base.reason.starts_with("mode default");
                if !soft_readonly_default {
                    prop_assert_eq!(granted.effect, Effect::Deny, "grant must never override a hard deny: call={:?} base={:?}", call, base);
                }
            }
            Effect::Ask if base.rememberable => {
                prop_assert_eq!(granted.effect, Effect::Allow, "rememberable ask must be satisfied by its own always-allow grant: call={:?} req=({}, {}) base={:?}", call, req.action, req.resource, base);
            }
            Effect::Ask => prop_assert!(granted.effect != Effect::Deny, "non-rememberable grant cannot escalate to Deny: {:?}", granted),
        }
        // Non-launch debug / memory / verify mappings match their documented pairs.
        if call.name == "memory" {
            let action = call.arguments.get("action").and_then(|v| v.as_str()).unwrap_or("view");
            let want = if action == "view" { "memory.view" } else { "memory.write" };
            prop_assert_eq!(req.action.as_str(), want);
            prop_assert_eq!(req.resource.as_str(), "project");
        }
        if call.name == "shell" {
            let command = call.arguments.get("command").and_then(|v| v.as_str()).unwrap_or("");
            let cwd = call.arguments.get("cwd").and_then(|v| v.as_str());
            let shell_res = policy.shell_resource(command, cwd);
            prop_assert_eq!(req.action.as_str(), "shell.exec");
            prop_assert_eq!(req.resource.as_str(), shell_res.as_str());
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-023 + BUG-027: taint side-effect classification and evaluate_call
// ---------------------------------------------------------------------------

fn side_effect_name() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(vec![
            "shell",
            "write",
            "edit",
            "apply_patch",
            "revert",
            "office_create",
            "office_edit",
            "memory",
            "debug",
            "job",
            "verify",
            "subagent",
            "plugin_market",
            "computer_act"
        ])
        .prop_map(String::from),
        prop::sample::select(vec!["mcp__srv__read", "mcp__", "mcp.srv.write", "mcp.a"]).prop_map(String::from),
    ]
}

fn taint_tool_name() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => side_effect_name(),
        3 => prop::sample::select(vec!["read", "read_handle", "glob", "grep", "todo", "skill", "context", "office_read", "office_check", "web_fetch", "web_search"])
            .prop_map(String::from),
        2 => prop::sample::select(vec!["mcp", "mcp_", "mcp__", "mcp.", "MCP__x", "mcpX", "ncp.x", "tool_x", ""]).prop_map(String::from),
        1 => "[a-zA-Z0-9_.]{0,12}",
    ]
}

fn args_for() -> impl Strategy<Value = serde_json::Value> {
    prop_oneof![
        Just(serde_json::json!({"path": "a.txt"})),
        Just(serde_json::json!({"path": ".env"})),
        Just(serde_json::json!({"path": "../outside.txt"})),
        Just(serde_json::json!({"command": "echo hi"})),
        Just(serde_json::json!({"command": "rm -rf build"})),
        Just(serde_json::json!({"action": "add"})),
        Just(serde_json::json!({"action": "view"})),
        Just(serde_json::json!({})),
    ]
}

fn ref_taint_side_effect(name: &str) -> bool {
    let files = ["write", "edit", "apply_patch", "revert", "office_create", "office_edit", "memory"];
    let programs = ["shell", "debug", "job", "verify", "subagent", "plugin_market", "computer_act"];
    files.contains(&name) || programs.contains(&name) || name.starts_with("mcp__") || name.starts_with("mcp.")
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-023: the taint side-effect classification is exactly the documented
    /// set over arbitrary tool names (prefix matches only for `mcp__` / `mcp.`).
    #[test]
    fn prop_bug_023_taint_side_effect_classification_exact(name in taint_tool_name()) {
        prop_assert_eq!(is_taint_side_effect_tool(&name), ref_taint_side_effect(&name), "name={:?}", name);
    }

    /// BUG-023: in non-FullAccess modes a tainted turn escalates exactly the
    /// side-effect tools (Allow/Ask become a non-rememberable `[taint]` Ask,
    /// Deny stays Deny) and leaves pure read tools untouched.
    #[test]
    fn prop_bug_023_tainted_evaluation_escalates_only_side_effects(name in taint_tool_name(), args in args_for(), mode in mode_strategy()) {
        let dir = TempDir::new("taint_eval");
        let policy = PolicyEngine::new(dir.path(), mode, vec![]);
        let call = tc(&name, args);
        let base = evaluate_call_base(&policy, &call);
        let untainted = evaluate_call(&policy, &call, false);
        prop_assert_eq!(&untainted, &base, "untainted evaluation must equal the base policy decision");
        let tainted = evaluate_call(&policy, &call, true);
        let side_effect = is_taint_side_effect_tool(&name);
        if mode == PolicyMode::FullAccess || !side_effect {
            prop_assert_eq!(&tainted, &base, "no escalation expected for mode={:?} name={:?}", mode, name);
        } else {
            prop_assert!(effect_rank(tainted.effect) >= effect_rank(base.effect), "taint must never weaken a decision");
            match base.effect {
                Effect::Allow => {
                    prop_assert_eq!(tainted.effect, Effect::Ask, "tainted allow must escalate to Ask: {:?}", tainted);
                    prop_assert!(!tainted.rememberable);
                    prop_assert!(tainted.reason.starts_with("[taint]"), "{}", tainted.reason);
                    prop_assert!(tainted.reason.contains(base.reason.as_str()));
                    prop_assert!(tainted.matched_rule.is_none());
                }
                Effect::Ask => {
                    prop_assert_eq!(tainted.effect, Effect::Ask);
                    prop_assert!(!tainted.rememberable, "tainted asks are never rememberable: {:?}", tainted);
                    prop_assert!(tainted.reason.starts_with("[taint]"), "{}", tainted.reason);
                    prop_assert!(tainted.reason.contains(base.reason.as_str()));
                }
                Effect::Deny => {
                    prop_assert_eq!(tainted.effect, Effect::Deny);
                    let expected_reason = format!("[taint] {}", base.reason);
                    prop_assert_eq!(tainted.reason.as_str(), expected_reason.as_str());
                }
            }
        }
    }

    /// BUG-027: FullAccess is the explicit "no authorization prompts" mode:
    /// tainting never changes the evaluated decision there, while the
    /// documented side-effect classification still applies for event tracking.
    #[test]
    fn prop_bug_027_full_access_taint_never_changes_decision(name in taint_tool_name(), args in args_for()) {
        let dir = TempDir::new("full_taint");
        let policy = PolicyEngine::new(dir.path(), PolicyMode::FullAccess, vec![]);
        let call = tc(&name, args);
        let base = evaluate_call_base(&policy, &call);
        let tainted = evaluate_call(&policy, &call, true);
        prop_assert_eq!(&tainted, &base, "FullAccess must ignore taint for authorization (name={:?})", name);
        prop_assert_eq!(tainted.effect, Effect::Allow, "FullAccess default has no built-in asks");
    }
}

// ---------------------------------------------------------------------------
// BUG-024: the "no verify plan" marker
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-024: `is_no_verify_plan` recognizes exactly the verify tool's
    /// "no verify plan" marker (case-sensitive prefix).
    #[test]
    fn prop_bug_024_is_no_verify_plan_matches_marker(text in any::<String>()) {
        prop_assert_eq!(is_no_verify_plan(&text), text.starts_with("no verify plan"));
        let missing = format!("no verify plan: no supported project detected {text}");
        let failed = format!("verify FAILED: test output says no verify plan {text}");
        prop_assert!(is_no_verify_plan(&missing));
        prop_assert!(!is_no_verify_plan(&failed));
    }
}

// ---------------------------------------------------------------------------
// BUG-049: resolve_context_window precedence
// ---------------------------------------------------------------------------

struct CapsProvider(Option<u64>);

#[async_trait::async_trait]
impl Provider for CapsProvider {
    async fn stream(&self, _req: ModelRequest, _cancel: CancellationToken) -> Result<EventStream, LlmError> {
        Err(LlmError::Unknown("caps-only test provider".into()))
    }
    fn capabilities(&self, _model: &str) -> ModelCaps {
        ModelCaps { context_window: self.0, ..ModelCaps::default() }
    }
}

fn ref_model_window(model: &str) -> Option<u64> {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() {
        None
    } else if m == "mock" || m.starts_with("mock-") {
        Some(32_000)
    } else if m.starts_with("deepseek") {
        Some(128_000)
    } else if m.starts_with("claude-haiku-4-5") {
        Some(200_000)
    } else if m.starts_with("claude-") {
        Some(1_000_000)
    } else {
        None
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-049: context window resolution follows explicit config (>0) > model
    /// default (deepseek 128k, claude 1M or 200k, mock 32k) > provider capabilities (>0) > None,
    /// and never resolves to zero.
    #[test]
    fn prop_bug_049_resolve_context_window_precedence(
        explicit in prop_oneof![Just(None), Just(Some(0u64)), (1u64..=300_000).prop_map(Some)],
        model in prop_oneof![
            Just("deepseek-chat".to_string()),
            Just("DeepSeek-V4.1-Flash".to_string()),
            Just("mock".to_string()),
            Just("mock-agent".to_string()),
            Just("MOCK-x".to_string()),
            Just("gpt-4o".to_string()),
            Just("claude-sonnet-5-6".to_string()),
            Just("claude-haiku-4-5".to_string()),
            Just("  ".to_string()),
            Just(String::new()),
            "[A-Za-z0-9.-]{0,10}".prop_map(|s| format!("other-{s}")),
        ],
        provider_window in prop_oneof![Just(None), Just(Some(0u64)), (1u64..=500_000).prop_map(Some)],
    ) {
        let mut cfg = RunConfig::new(model.clone());
        cfg.context_window = explicit;
        let provider = CapsProvider(provider_window);
        let got = resolve_context_window(&cfg, &provider);
        let expected = match explicit.filter(|w| *w > 0) {
            Some(w) => Some(w),
            None => match ref_model_window(&model) {
                Some(w) => Some(w),
                None => provider_window.filter(|w| *w > 0),
            },
        };
        prop_assert_eq!(got, expected, "explicit={:?} model={:?} provider={:?}", explicit, model, provider_window);
        prop_assert_ne!(got, Some(0), "resolved window must never be zero");
        prop_assert_eq!(tea_llm::caps::context_window_for_model(&model), ref_model_window(&model), "model={:?}", model);
    }
}
