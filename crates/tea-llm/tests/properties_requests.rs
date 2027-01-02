//! Property tests for request builders, capability tables and error/header
//! classification (BUG-043, BUG-044, BUG-045, BUG-046, BUG-047, BUG-049,
//! BUG-100, BUG-115).

use proptest::prelude::*;
use serde_json::{json, Value};
use tea_llm::anthropic::build_request as anth_build;
use tea_llm::anthropic::AnthropicProvider;
use tea_llm::caps::{anthropic_caps, context_window_for_model, deepseek_caps, generic_openai_caps, mock_caps, openai_compat_caps};
use tea_llm::claude::default_max_tokens;
use tea_llm::openai_compat::OpenAiCompatProvider;
use tea_llm::openai_compat::{build_request as oa_build, build_request_with_caps};
use tea_llm::provider::{
    classify_http_status, commandcode_session_id_for, is_commandcode_base_url, LlmError, ModelCaps, ModelRequest, Provider, COMMANDCODE_SESSION_HEADER,
};
use tea_protocol::{Block, Message, ToolSpec};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// A model of another provider on the Messages API. The rules for Claude are
/// tested in `claude.rs`.
const MODEL: &str = "glm-5.3";

fn call_id() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["c0", "c1", "c2"]).prop_map(String::from)
}

// ---------------------------------------------------------------------------
// BUG-043: reasoning_content replay is limited to the current turn and gated
// by capabilities
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum MsgSpec {
    System,
    UserText(String),
    UserToolResultsOnly(Vec<String>),
    UserToolResultsWithText(Vec<String>, String),
    Assistant { reasoning: Vec<String>, text: String, calls: Vec<(String, String)> },
}

fn msg_spec() -> impl Strategy<Value = MsgSpec> {
    prop_oneof![
        1 => Just(MsgSpec::System),
        3 => "[a-z]{2,8}".prop_map(MsgSpec::UserText),
        2 => prop::collection::vec(call_id(), 1..3).prop_map(MsgSpec::UserToolResultsOnly),
        1 => (prop::collection::vec(call_id(), 1..3), "[a-z]{2,8}").prop_map(|(ids, t)| MsgSpec::UserToolResultsWithText(ids, t)),
        4 => (prop::collection::vec("[a-z]{1,6}", 0..3), "[a-z]{0,8}", prop::collection::vec((call_id(), prop::sample::select(vec!["read", "shell"]).prop_map(String::from)), 0..3))
            .prop_map(|(reasoning, text, calls)| MsgSpec::Assistant { reasoning, text, calls }),
    ]
}

fn to_messages(specs: &[MsgSpec]) -> Vec<Message> {
    specs
        .iter()
        .map(|spec| match spec {
            MsgSpec::System => Message::system("sys"),
            MsgSpec::UserText(t) => Message::user(t),
            MsgSpec::UserToolResultsOnly(ids) => Message::user_blocks(
                ids.iter().map(|id| Block::ToolResult { call_id: id.clone(), content: vec![Block::text("ok")], is_error: false }).collect(),
            ),
            MsgSpec::UserToolResultsWithText(ids, t) => {
                let mut blocks: Vec<Block> =
                    ids.iter().map(|id| Block::ToolResult { call_id: id.clone(), content: vec![Block::text("ok")], is_error: false }).collect();
                blocks.push(Block::text(t));
                Message::user_blocks(blocks)
            }
            MsgSpec::Assistant { reasoning, text, calls } => {
                let mut blocks: Vec<Block> = reasoning.iter().map(|r| Block::Reasoning { text: r.clone(), signature: None }).collect();
                if !text.is_empty() {
                    blocks.push(Block::text(text));
                }
                for (id, name) in calls {
                    blocks.push(Block::ToolCall { id: id.clone(), name: name.clone(), arguments: json!({}) });
                }
                Message::assistant(blocks)
            }
        })
        .collect()
}

fn caps_strategy() -> impl Strategy<Value = ModelCaps> {
    prop_oneof![
        2 => Just(deepseek_caps()),
        2 => Just(generic_openai_caps()),
        1 => Just(anthropic_caps()),
        2 => any::<bool>().prop_map(|replay| ModelCaps {
            wire: "custom".into(),
            context_window: None,
            max_output: None,
            supports_tools: true,
            parallel_tool_calls: true,
            reasoning_replay: replay,
            cache_breakpoints: false,
            cache_min_tokens: None,
        }),
    ]
}

/// Mirrors the documented turn boundary: the wire user message that resets the
/// reasoning-replay window (`emits_wire_user`).
fn spec_emits_wire_user(spec: &MsgSpec) -> bool {
    match spec {
        MsgSpec::UserText(_) => true,
        MsgSpec::UserToolResultsOnly(_) => false,
        MsgSpec::UserToolResultsWithText(_, t) => !t.trim().is_empty(),
        _ => false,
    }
}

/// Number of wire messages a spec produces (system/user/assistant).
fn spec_wire_len(spec: &MsgSpec) -> usize {
    match spec {
        MsgSpec::Assistant { text, calls, .. } if text.is_empty() && calls.is_empty() => 0,
        MsgSpec::System | MsgSpec::UserText(_) | MsgSpec::Assistant { .. } => 1,
        MsgSpec::UserToolResultsOnly(ids) => ids.len(),
        MsgSpec::UserToolResultsWithText(ids, _) => ids.len() + 1,
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-043: `reasoning_content` is emitted on an assistant wire message iff
    /// `caps.reasoning_replay` is on, no wire user message occurs after it, and
    /// the assistant message carries reasoning blocks; it equals the
    /// concatenated reasoning text. Earlier-turn reasoning never leaks.
    #[test]
    fn prop_bug_043_reasoning_replay_only_within_current_turn(
        specs in prop::collection::vec(msg_spec(), 0..8),
        caps in caps_strategy(),
    ) {
        let messages = to_messages(&specs);
        let req = ModelRequest {
            model: "deepseek-chat".into(),
            messages: messages.clone(),
            tools: vec![],
            max_output_tokens: Some(128),
            temperature: None,
            reasoning_effort: None,
        };
        let body = build_request_with_caps(&req, &caps);
        let wire = body["messages"].as_array().expect("messages array");
        let total: usize = specs.iter().map(spec_wire_len).sum();
        prop_assert_eq!(wire.len(), total);
        let replay_from = specs.iter().enumerate().rev().find(|(_, s)| spec_emits_wire_user(s)).map(|(i, _)| i + 1).unwrap_or(0);
        let mut wire_idx = 0usize;
        for (idx, spec) in specs.iter().enumerate().filter(|(_, spec)| spec_wire_len(spec) > 0) {
            if let MsgSpec::Assistant { reasoning, text, calls } = spec {
                let msg = &wire[wire_idx];
                prop_assert_eq!(msg["role"].as_str(), Some("assistant"));
                let expected_reasoning = if caps.reasoning_replay && idx >= replay_from { reasoning.concat() } else { String::new() };
                if expected_reasoning.is_empty() {
                    prop_assert!(msg.get("reasoning_content").is_none(), "unexpected reasoning_content at #{idx}: {}", msg);
                } else {
                    prop_assert_eq!(msg["reasoning_content"].as_str(), Some(expected_reasoning.as_str()), "assistant #{}", idx);
                }
                // Non-reasoning payload is preserved independently of replay.
                if calls.is_empty() {
                    prop_assert_eq!(msg["content"].as_str(), Some(text.as_str()));
                } else {
                    let ids: Vec<&str> = msg["tool_calls"].as_array().expect("tool_calls").iter().filter_map(|c| c["id"].as_str()).collect();
                    let want: Vec<&str> = calls.iter().map(|(id, _)| id.as_str()).collect();
                    prop_assert_eq!(ids, want);
                }
            } else {
                prop_assert!(wire[wire_idx].get("reasoning_content").is_none(), "only assistant messages carry reasoning_content");
            }
            wire_idx += spec_wire_len(spec);
        }
        // Capability gate: replay off -> nothing is replayed anywhere.
        if !caps.reasoning_replay {
            prop_assert!(wire.iter().all(|m| m.get("reasoning_content").is_none()));
        }
    }

    /// BUG-043: the model id selects the reasoning-replay capability profile
    /// (`deepseek*` -> replay enabled; other OpenAI-compatible models -> off),
    /// and `build_request` matches `build_request_with_caps` with that profile.
    #[test]
    fn prop_bug_043_model_id_selects_reasoning_profile(
        prefix in prop::sample::select(vec!["", "deepseek", "DeepSeek", "gpt", "o1", "claude"]).prop_map(String::from),
        suffix in "[a-z0-9.-]{0,10}",
        reasoning in prop::collection::vec("[a-z]{1,6}", 0..3),
    ) {
        let model = format!("{prefix}{suffix}");
        let caps = openai_compat_caps(&model);
        prop_assert_eq!(caps.reasoning_replay, model.starts_with("deepseek"), "model={}", model);
        let mut blocks: Vec<Block> = reasoning.iter().map(|r| Block::Reasoning { text: r.clone(), signature: None }).collect();
        blocks.push(Block::text("answer"));
        let req = ModelRequest {
            model: model.clone(),
            messages: vec![Message::user("hi"), Message::assistant(blocks)],
            tools: vec![],
            max_output_tokens: None,
            temperature: None,
            reasoning_effort: None,
        };
        let via_builder = oa_build(&req);
        let via_caps = build_request_with_caps(&req, &caps);
        prop_assert_eq!(&via_builder, &via_caps);
        if model.starts_with("deepseek") && !reasoning.is_empty() {
            prop_assert!(via_builder["messages"][1].get("reasoning_content").is_some(), "deepseek replays within the turn: {}", via_builder);
        } else {
            prop_assert!(via_builder["messages"][1].get("reasoning_content").is_none());
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-044: thinking signature survives event-JSON -> Block -> request replay
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-044: for arbitrary thinking text + signature, persisted Reasoning
    /// block JSON deserializes back to the same block and the Anthropic request
    /// builder replays it with the exact signature (and omits the signature key
    /// when it is absent).
    #[test]
    fn prop_bug_044_thinking_signature_persists_and_replays(
        text in "[a-zA-Z0-9 ,._-]{1,30}",
        signature in "[A-Za-z0-9+/=_-]{1,24}",
    ) {
        // Persisted event JSON -> Block -> Message -> request JSON.
        let saved = Block::Reasoning { text: text.clone(), signature: Some(signature.clone()) };
        let persisted = serde_json::to_string(&saved).unwrap();
        prop_assert!(persisted.contains("\"signature\""));
        let restored: Block = serde_json::from_str(&persisted).unwrap();
        prop_assert_eq!(&restored, &saved);
        let req = ModelRequest {
            model: MODEL.into(),
            messages: vec![Message::user("hi"), Message::assistant(vec![restored, Block::text("answer")])],
            tools: vec![],
            max_output_tokens: Some(8192),
            temperature: Some(0.0),
            reasoning_effort: Some("high".into()),
        };
        let body = anth_build(&req);
        let blocks = body["messages"][1]["content"].as_array().expect("assistant blocks");
        prop_assert_eq!(blocks[0]["type"].as_str(), Some("thinking"));
        prop_assert_eq!(blocks[0]["thinking"].as_str(), Some(text.as_str()));
        prop_assert_eq!(blocks[0]["signature"].as_str(), Some(signature.as_str()));

        // Absent signature: never serialized as an empty string, replayed without
        // the key when thinking is disabled.
        let unsigned = Block::Reasoning { text: text.clone(), signature: None };
        let persisted_unsigned = serde_json::to_value(&unsigned).unwrap();
        prop_assert!(persisted_unsigned.get("signature").is_none(), "None signature must be omitted");
        let req_off = ModelRequest {
            model: MODEL.into(),
            messages: vec![Message::user("hi"), Message::assistant(vec![unsigned, Block::text("answer")])],
            tools: vec![],
            max_output_tokens: Some(8192),
            temperature: Some(0.0),
            reasoning_effort: Some("off".into()),
        };
        let body_off = anth_build(&req_off);
        let blocks_off = body_off["messages"][1]["content"].as_array().expect("assistant blocks");
        prop_assert_eq!(blocks_off[0]["type"].as_str(), Some("thinking"));
        prop_assert!(blocks_off[0].get("signature").is_none(), "absent signature must not become an empty string: {}", blocks_off[0]);
    }
}

// ---------------------------------------------------------------------------
// BUG-045: unsigned / empty-signature thinking blocks are dropped only when
// thinking is enabled; everything else is replayed untouched
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum BSpec {
    Thinking { text: String, signature: Option<String> },
    Text(String),
    ToolCall { id: String, name: String },
}

fn sig_strategy() -> impl Strategy<Value = Option<String>> {
    prop_oneof![Just(None), Just(Some(String::new())), "[A-Za-z0-9_-]{1,12}".prop_map(Some),]
}

fn bspec() -> impl Strategy<Value = BSpec> {
    prop_oneof![
        3 => ("[a-z ]{1,12}", sig_strategy()).prop_map(|(text, signature)| BSpec::Thinking { text, signature }),
        2 => "[a-z]{1,8}".prop_map(BSpec::Text),
        1 => (call_id(), prop::sample::select(vec!["read", "write"]).prop_map(String::from)).prop_map(|(id, name)| BSpec::ToolCall { id, name }),
    ]
}

fn effort_strategy() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        Just(None),
        Just(Some("off".to_string())),
        Just(Some("none".to_string())),
        Just(Some("default".to_string())),
        Just(Some("auto".to_string())),
        Just(Some("low".to_string())),
        Just(Some("medium".to_string())),
        Just(Some("high".to_string())),
        Just(Some("xhigh".to_string())),
        Just(Some("max".to_string())),
        Just(Some("ultra".to_string())),
        Just(Some("custom_tier".to_string())),
    ]
}

fn max_out_strategy() -> impl Strategy<Value = Option<u32>> {
    prop_oneof![
        Just(None),
        Just(Some(512)),
        Just(Some(1024)),
        Just(Some(1025)),
        Just(Some(2048)),
        Just(Some(4096)),
        Just(Some(8192)),
        Just(Some(12288)),
        Just(Some(20000)),
        (0u32..=60_000).prop_map(Some),
    ]
}

fn anth_req(messages: Vec<Message>, effort: Option<String>, max_out: Option<u32>) -> ModelRequest {
    ModelRequest { model: MODEL.into(), messages, tools: vec![], max_output_tokens: max_out, temperature: Some(0.0), reasoning_effort: effort }
}

fn tier_of(effort: Option<&str>) -> u8 {
    match effort.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("off") | Some("none") | Some("default") | Some("auto") => 0,
        Some("minimal") | Some("low") => 1,
        Some("medium") => 2,
        Some("high") => 3,
        Some("xhigh") => 4,
        Some("max") => 5,
        Some("ultra") | Some("ultrahigh") | Some("ultra-high") | Some("ultra_high") => 6,
        Some(_) => 3,
    }
}

fn tier_budget(tier: u8) -> Option<u32> {
    match tier {
        1 => Some(1024),
        2 => Some(4096),
        3 => Some(8192),
        4 => Some(16384),
        5 => Some(32768),
        6 => Some(49152),
        _ => None,
    }
}

fn default_max_for_tier(tier: u8) -> u32 {
    match tier {
        3 => 12288,
        4 => 20480,
        5 => 36864,
        6 => 53248,
        _ => 8192,
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-045: with thinking enabled, every replayed thinking block carries a
    /// non-empty signature (unsigned/empty-signature blocks are dropped); with
    /// thinking disabled the history is replayed as-is; text/tool_use blocks
    /// are never affected.
    #[test]
    fn prop_bug_045_unsigned_thinking_dropped_only_when_thinking_enabled(
        history in prop::collection::vec(
            prop_oneof![
                2 => "[a-z]{2,8}".prop_map(|t| vec![BSpec::Text(t)]),
                4 => prop::collection::vec(bspec(), 1..5),
            ],
            1..6,
        ),
        effort in effort_strategy(),
        max_out in max_out_strategy(),
        lead_user in "[a-z]{1,8}",
    ) {
        // Turn every generated block list into an assistant message with a
        // guaranteed trailing text block so the wire message is never empty.
        let mut messages = vec![Message::user(lead_user.clone())];
        let specs: Vec<Vec<BSpec>> = history
            .into_iter()
            .map(|mut blocks| {
                blocks.push(BSpec::Text("final".into()));
                blocks
            })
            .collect();
        for blocks in &specs {
            let content: Vec<Block> = blocks
                .iter()
                .map(|b| match b {
                    BSpec::Thinking { text, signature } => Block::Reasoning { text: text.clone(), signature: signature.clone() },
                    BSpec::Text(t) => Block::text(t.clone()),
                    BSpec::ToolCall { id, name } => Block::ToolCall { id: id.clone(), name: name.clone(), arguments: json!({}) },
                })
                .collect();
            messages.push(Message::assistant(content));
        }
        let body = anth_build(&anth_req(messages, effort.clone(), max_out));
        let thinking_enabled = body["thinking"]["type"].as_str() == Some("enabled");
        let wire = body["messages"].as_array().expect("wire messages");
        prop_assert_eq!(wire.len(), 1 + specs.len());
        // Temperature: omitted exactly when thinking is enabled.
        if thinking_enabled {
            prop_assert!(body.get("temperature").is_none(), "temperature must be omitted while thinking is enabled: {}", body);
        } else {
            prop_assert_eq!(body["temperature"].as_f64(), Some(0.0));
        }
        for (i, blocks) in specs.iter().enumerate() {
            let content = &wire[i + 1]["content"];
            prop_assert_eq!(wire[i + 1]["role"].as_str(), Some("assistant"));
            let arr = content.as_array().expect("assistant content blocks");
            // Expected sequence of (wire_type, text_or_id, signature).
            let mut expected: Vec<(String, String, Option<String>)> = Vec::new();
            for b in blocks {
                match b {
                    BSpec::Thinking { text, signature } => {
                        let signed = signature.as_deref().is_some_and(|s| !s.is_empty());
                        if thinking_enabled && !signed {
                            continue;
                        }
                        expected.push(("thinking".into(), text.clone(), signature.clone()));
                    }
                    BSpec::Text(t) => expected.push(("text".into(), t.clone(), None)),
                    BSpec::ToolCall { id, name } => expected.push(("tool_use".into(), format!("{id}:{name}"), None)),
                }
            }
            prop_assert_eq!(arr.len(), expected.len(), "assistant #{} block count: {}", i, content);
            for (got, (kind, payload, sig)) in arr.iter().zip(expected.iter()) {
                prop_assert_eq!(got["type"].as_str(), Some(kind.as_str()), "assistant #{}", i);
                match kind.as_str() {
                    "thinking" => {
                        prop_assert_eq!(got["thinking"].as_str(), Some(payload.as_str()));
                        let got_sig = got.get("signature").and_then(Value::as_str);
                        prop_assert_eq!(got_sig, sig.as_deref(), "signature mismatch for {}", payload);
                        if thinking_enabled {
                            prop_assert!(got_sig.is_some_and(|s| !s.is_empty()), "enabled thinking requires a non-empty signature: {}", got);
                        }
                    }
                    "text" => prop_assert_eq!(got["text"].as_str(), Some(payload.as_str())),
                    _ => {
                        let (id, name) = payload.split_once(':').unwrap();
                        prop_assert_eq!(got["id"].as_str(), Some(id));
                        prop_assert_eq!(got["name"].as_str(), Some(name));
                    }
                }
            }
        }
    }

    /// BUG-047: Anthropic thinking budgets follow the tier table; whenever
    /// thinking is enabled `budget_tokens <= max_tokens - 1` (and `> 1024`);
    /// default max_tokens leaves >= 4096 tokens of answer headroom for high
    /// tiers; custom levels behave like `high`; temperature is omitted exactly
    /// while thinking is enabled.
    #[test]
    fn prop_bug_047_anthropic_thinking_budget_invariants(
        effort in effort_strategy(),
        max_out in max_out_strategy(),
    ) {
        let body = anth_build(&anth_req(vec![Message::user("hi")], effort.clone(), max_out));
        let e = effort.as_deref().map(|s| s.trim().to_ascii_lowercase());
        let off = matches!(e.as_deref(), Some("off") | Some("none"));
        let tier = tier_of(effort.as_deref());
        let expected_default = default_max_for_tier(tier);
        prop_assert_eq!(default_max_tokens(MODEL, effort.as_deref()), expected_default, "effort={:?}", effort);
        let max_tokens = max_out.unwrap_or(expected_default);
        prop_assert_eq!(body["max_tokens"].as_u64(), Some(max_tokens as u64));
        // Tiers 1-2 have fixed budgets (1024 / 4096); tiers 3+ cap the budget at
        // max_tokens - 1 (`anthropic.rs` `thinking_budget`).
        let budget = match tier {
            1 => Some(1024),
            2 => Some(4096),
            3 => Some(8192.min(max_tokens.saturating_sub(1))),
            4 => Some(16384.min(max_tokens.saturating_sub(1))),
            5 => Some(32768.min(max_tokens.saturating_sub(1))),
            6 => Some(49152.min(max_tokens.saturating_sub(1))),
            _ => None,
        };
        let enabled = budget.is_some_and(|b| max_tokens > 1024 && max_tokens > b);
        if enabled {
            let b = budget.unwrap();
            prop_assert_eq!(body["thinking"]["type"].as_str(), Some("enabled"), "body={}", body);
            prop_assert_eq!(body["thinking"]["budget_tokens"].as_u64(), Some(b as u64));
            prop_assert!(b < max_tokens, "budget {} must stay below max_tokens {}", b, max_tokens);
            prop_assert!(b >= 1024, "budget {} must be at least 1024", b);
            prop_assert!(body.get("temperature").is_none(), "temperature must be omitted while thinking is enabled");
            if max_out.is_none() && tier >= 3 {
                prop_assert!(max_tokens - b >= 4096, "high-tier default must keep >= 4096 answer tokens: max={} budget={}", max_tokens, b);
            }
            if max_out.is_none() && tier <= 2 {
                prop_assert_eq!(max_tokens, 8192, "classic tiers keep the 8192 default");
            }
        } else {
            prop_assert!(body.get("temperature").is_some(), "temperature kept when thinking disabled: {}", body);
            if off {
                prop_assert_eq!(&body["thinking"], &json!({"type": "disabled"}), "body={}", body);
            } else {
                prop_assert!(body.get("thinking").is_none(), "unexpected thinking when tier {} max_tokens {}: {}", tier, max_tokens, body);
            }
        }
        // Provider-specific custom levels map to the high tier, never ignored.
        if tier == 3 {
            let high_body = anth_build(&anth_req(vec![Message::user("hi")], Some("high".into()), max_out));
            prop_assert_eq!(&body["max_tokens"], &high_body["max_tokens"], "custom level must use the high tier");
            prop_assert_eq!(body.get("thinking"), high_body.get("thinking"), "custom level must use the high tier");
        }
    }

    /// BUG-047: tier budgets and default max_tokens are monotonic non-decreasing
    /// across the ordered effort levels (with the default max_tokens).
    #[test]
    fn prop_bug_047_anthropic_tier_budgets_are_monotonic(i in 0usize..8, j in 0usize..8) {
        let levels = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra", "ultrahigh"];
        let bodies: Vec<Value> = levels.iter().map(|l| anth_build(&anth_req(vec![Message::user("hi")], Some((*l).into()), None))).collect();
        let tiers: Vec<u8> = levels.iter().map(|l| tier_of(Some(l))).collect();
        let budgets: Vec<u64> = bodies.iter().map(|b| b["thinking"]["budget_tokens"].as_u64().unwrap()).collect();
        let maxes: Vec<u64> = bodies.iter().map(|b| b["max_tokens"].as_u64().unwrap()).collect();
        for k in 0..levels.len() {
            prop_assert_eq!(budgets[k], tier_budget(tiers[k]).unwrap() as u64, "level {}", levels[k]);
            prop_assert_eq!(maxes[k], default_max_for_tier(tiers[k]) as u64, "level {}", levels[k]);
            prop_assert_eq!(&bodies[k]["thinking"]["type"].as_str(), &Some("enabled"));
            if k + 1 < levels.len() {
                prop_assert!(tiers[k] <= tiers[k + 1], "tier order");
                prop_assert!(budgets[k] <= budgets[k + 1], "budget monotonic at {}", levels[k]);
                prop_assert!(maxes[k] <= maxes[k + 1], "max_tokens monotonic at {}", levels[k]);
            }
        }
        let (lo, hi) = if tiers[i] <= tiers[j] { (i, j) } else { (j, i) };
        prop_assert!(budgets[lo] <= budgets[hi], "budgets by tier {} vs {}", levels[i], levels[j]);
        prop_assert!(maxes[lo] <= maxes[hi], "max_tokens by tier {} vs {}", levels[i], levels[j]);
    }

    /// BUG-045/047: determined thinking-enabled states depend only on the tier
    /// and max_tokens (not on the history), and enabled implies budget < max.
    #[test]
    fn prop_bug_047_thinking_enabled_truth_table(
        effort in effort_strategy(),
        max_out in max_out_strategy(),
    ) {
        let with_history = anth_build(&anth_req(
            vec![
                Message::user("hi"),
                Message::assistant(vec![Block::Reasoning { text: "t".into(), signature: Some("sig123".into()) }, Block::text("a")]),
            ],
            effort.clone(),
            max_out,
        ));
        let minimal = anth_build(&anth_req(vec![Message::user("hi")], effort.clone(), max_out));
        prop_assert_eq!(&with_history["thinking"], &minimal["thinking"]);
        prop_assert_eq!(&with_history["max_tokens"], &minimal["max_tokens"]);
    }
}

// ---------------------------------------------------------------------------
// BUG-046: OpenAI-compatible temperature is omitted whenever reasoning effort
// is active; off/none map to the wire name "none"
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_046_temperature_omitted_iff_reasoning_effort_active(
        model in prop::sample::select(vec!["deepseek-chat", "deepseek-reasoner", "gpt-4o", "gpt-5"]).prop_map(String::from),
        temp in prop_oneof![
            Just(None),
            Just(Some(0.0f32)),
            Just(Some(1.0f32)),
            (-200i32..200).prop_map(|v| Some(v as f32 / 10.0)),
        ],
        effort in prop_oneof![
            Just(None),
            Just(Some("off".to_string())),
            Just(Some("none".to_string())),
            Just(Some("minimal".to_string())),
            Just(Some("low".to_string())),
            Just(Some("medium".to_string())),
            Just(Some("high".to_string())),
            Just(Some("xhigh".to_string())),
            Just(Some("max".to_string())),
            Just(Some("ultra".to_string())),
            Just(Some("ultrahigh".to_string())),
            "[a-z][a-z0-9_-]{0,12}".prop_map(Some),
        ],
        max_out in prop::option::of(1u32..4000),
    ) {
        let req = ModelRequest {
            model: model.clone(),
            messages: vec![Message::user("hi")],
            tools: vec![ToolSpec { name: "read".into(), description: "d".into(), schema: json!({"type":"object"}), read_only: true, parallel_safe: true, irreversible: false }],
            max_output_tokens: max_out,
            temperature: temp,
            reasoning_effort: effort.clone(),
        };
        let body = oa_build(&req);
        let active = matches!(effort.as_deref(), Some(e) if !matches!(e, "off" | "none"));
        match effort.as_deref() {
            None => prop_assert!(body.get("reasoning_effort").is_none()),
            Some(e @ ("off" | "none")) => prop_assert_eq!(body["reasoning_effort"].as_str(), Some("none"), "effort={}", e),
            Some(e) => prop_assert_eq!(body["reasoning_effort"].as_str(), Some(e), "effective level must be forwarded verbatim"),
        }
        if active {
            prop_assert!(body.get("temperature").is_none(), "reasoning models reject temperature (effort={:?}): {}", effort, body);
        } else {
            match temp {
                Some(t) => {
                    let got = body["temperature"].as_f64().unwrap_or_else(|| panic!("temperature missing: {body}"));
                    prop_assert!((got - t as f64).abs() < 1e-4, "temperature mismatch: {} vs {}", got, t);
                }
                None => prop_assert!(body.get("temperature").is_none(), "no temperature configured"),
            }
        }
        prop_assert_eq!(body["model"].as_str(), Some(model.as_str()));
        prop_assert_eq!(body["stream"].as_bool(), Some(true));
        match max_out {
            Some(m) => prop_assert_eq!(body["max_tokens"].as_u64(), Some(m as u64)),
            None => prop_assert!(body.get("max_tokens").is_none()),
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-049 (caps half): model-id default context windows and capability profiles
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_049_model_default_context_windows(
        prefix in "[A-Za-z0-9 ._-]{0,4}",
        base in prop::sample::select(vec!["", "deepseek", "DeepSeek", "mock", "MOCK", "mock-", "mockx", "gpt-", "claude-", "deepseek-v4.1-flash", "mock-agent"]),
    ) {
        let model = format!("{prefix}{base}");
        let m = model.trim().to_ascii_lowercase();
        let expected = if m.is_empty() {
            None
        } else if m == "mock" || m.starts_with("mock-") {
            Some(32_000)
        } else if m.starts_with("deepseek") {
            Some(128_000)
        } else {
            None
        };
        prop_assert_eq!(context_window_for_model(&model), expected, "model={:?}", model);
        if let Some(w) = expected {
            prop_assert!(w > 0);
        }
        let caps = openai_compat_caps(&model);
        let is_deepseek = model.starts_with("deepseek");
        prop_assert_eq!(caps.reasoning_replay, is_deepseek, "model={:?}", model);
        prop_assert_eq!(caps.context_window, if is_deepseek { Some(128_000) } else { None });
        prop_assert_eq!(caps.wire.as_str(), "openai-compatible");
        prop_assert!(anthropic_caps().context_window == Some(200_000));
        prop_assert!(mock_caps().context_window.is_none());
        prop_assert!(!mock_caps().reasoning_replay);
        prop_assert!(generic_openai_caps().context_window.is_none());
        prop_assert!(deepseek_caps().context_window == Some(128_000));
    }
}

// ---------------------------------------------------------------------------
// BUG-100: HTTP status classification and retryability
// ---------------------------------------------------------------------------

fn status_body() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::collection::vec(
            prop::sample::select(vec![
                "context",
                "length",
                "overflow",
                "maximum",
                "token",
                "limit",
                "other",
                "error",
                "bad",
                "CONTEXT",
                "Length",
                "window",
                "size",
                "prompt is too long",
            ]),
            0..6,
        )
        .prop_map(|toks| toks.join(" ")),
        "[ -~]{0,40}",
    ]
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-100: status + body classification is total and deterministic;
    /// retryability matches the transient classes; error text keeps the body.
    #[test]
    fn prop_bug_100_http_status_classification(status in any::<u16>(), body in status_body()) {
        let err = classify_http_status(status, &body);
        let lower = body.to_lowercase();
        let expects_overflow = lower.contains("prompt is too long")
            || lower.contains("context") && ["length", "overflow", "maximum", "token", "limit", "window", "size"].iter().any(|w| lower.contains(w));
        let (want_class, want_retry) = match status {
            429 => ("rate_limit", true),
            401 | 403 => ("auth", false),
            400 => (if expects_overflow { "context_overflow" } else { "bad_request" }, false),
            408 => ("timeout", true),
            413 => ("context_overflow", false),
            500..=599 => ("server", true),
            _ => ("unknown", false),
        };
        prop_assert_eq!(err.class_name(), want_class, "status={} body={:?}", status, body);
        prop_assert_eq!(err.retryable(), want_retry, "status={} body={:?} err={:?}", status, body, err);
        prop_assert!(err.to_string().contains(&body), "error text must keep the provider body: {}", err);
        match err {
            LlmError::RateLimit(_) => prop_assert_eq!(status, 429),
            LlmError::Auth(_) => prop_assert!(status == 401 || status == 403),
            LlmError::ContextOverflow(_) => prop_assert!(status == 413 || status == 400 && expects_overflow),
            LlmError::BadRequest(_) => prop_assert!(status == 400 && !expects_overflow),
            LlmError::Timeout(_) => prop_assert_eq!(status, 408),
            LlmError::Server(_) => prop_assert!((500..=599).contains(&status)),
            LlmError::Unknown(_) => prop_assert!(!matches!(status, 400 | 401 | 403 | 408 | 413 | 429) && !(500..=599).contains(&status)),
            LlmError::Transport(_) | LlmError::Refusal(_) => prop_assert!(false, "not produced by status classification"),
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-115: CommandCode gateway host detection and session header
// ---------------------------------------------------------------------------

fn commandcode_url() -> impl Strategy<Value = (String, bool)> {
    (
        prop::sample::select(vec!["", "http://", "https://", "HTTPS://"]).prop_map(String::from),
        prop::sample::select(vec![
            ("commandcode.ai", true),
            ("api.commandcode.ai", true),
            ("a.b.commandcode.ai", true),
            ("commandcode.ai.", true),
            ("api.commandcode.ai.", true),
            ("CommandCode.AI", true),
            ("API.CommandCode.ai", true),
            ("evilcommandcode.ai", false),
            ("notcommandcode.ai", false),
            ("commandcode.ai.evil.com", false),
            ("x.commandcode.ai.evil.com", false),
            ("commandcode.ai-attacker.com", false),
            ("evil.com", false),
            ("api.anthropic.com", false),
            ("127.0.0.1", false),
            ("commandcode.ai@evil.com", false),
            ("evil.com@commandcode.ai", false),
        ]),
        prop_oneof![Just(""), Just(":443"), Just(":8080")],
        prop_oneof![Just(""), Just("/provider"), Just("/v1/messages?x=1"), Just("/a/commandcode.ai")],
    )
        .prop_map(|(scheme, (host, positive), port, path)| (format!("{scheme}{host}{port}{path}"), positive))
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-115: a base URL is a Command Code host iff its host is
    /// `commandcode.ai` or a subdomain, case-insensitively and ignoring a
    /// trailing root dot; lookalike domains, path/query mentions and userinfo
    /// tricks are rejected. A session id is produced exactly for those hosts
    /// and is stable across calls.
    #[test]
    fn prop_bug_115_commandcode_host_and_session_id((url, positive) in commandcode_url()) {
        prop_assert_eq!(is_commandcode_base_url(&url), positive, "url={}", url);
        let id = commandcode_session_id_for(&url);
        prop_assert_eq!(id.is_some(), positive, "url={}", url);
        if let Some(id) = id {
            prop_assert!(!id.trim().is_empty(), "session id must not be empty");
            prop_assert_eq!(commandcode_session_id_for(&url), Some(id), "session id must be stable");
        }
        prop_assert_eq!(COMMANDCODE_SESSION_HEADER, "CommandCode-Session-Id");
    }

    /// BUG-115: the provider sends the configured session token verbatim in
    /// `CommandCode-Session-Id`, and sends no such header when not configured.
    #[test]
    fn prop_bug_115_header_value_is_exact_configured_session(token in "[A-Za-z0-9._-]{1,24}") {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let outcome: Result<(), TestCaseError> = rt.block_on(async move {
            async fn capture() -> (String, tokio::sync::oneshot::Receiver<String>) {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let (tx, rx) = tokio::sync::oneshot::channel();
                tokio::spawn(async move {
                    let Ok((mut sock, _)) = listener.accept().await else { return };
                    let mut buf = vec![0u8; 8192];
                    let mut head = String::new();
                    loop {
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        head.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if head.contains("\r\n\r\n") {
                            break;
                        }
                    }
                    let _ = sock.write_all(b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 2\r\nconnection: close\r\n\r\nno").await;
                    let _ = tx.send(head);
                });
                (format!("http://{addr}"), rx)
            }
            let req = || ModelRequest {
                model: "deepseek-chat".into(),
                messages: vec![Message::user("hi")],
                tools: vec![],
                max_output_tokens: Some(16),
                temperature: None,
                reasoning_effort: None,
            };
            let (base, rx) = capture().await;
            let p = OpenAiCompatProvider::new(&base, "tok").with_commandcode_session(Some(token.clone()));
            prop_assert!(p.stream(req(), CancellationToken::new()).await.is_err());
            let head = rx.await.unwrap().to_ascii_lowercase();
            prop_assert!(head.contains(&format!("commandcode-session-id: {}\r\n", token.to_ascii_lowercase())), "header missing or altered: {}", head);

            let (base, rx) = capture().await;
            let p = OpenAiCompatProvider::new(&base, "tok");
            prop_assert!(p.stream(req(), CancellationToken::new()).await.is_err());
            let head = rx.await.unwrap().to_ascii_lowercase();
            prop_assert!(!head.contains("commandcode-session-id"), "non-gateway host must not receive the header: {}", head);

            // Anthropic wire: the same configured session header is emitted.
            let (base, rx) = capture().await;
            let p = AnthropicProvider::new(&base, "tok").with_commandcode_session(Some(token.clone()));
            prop_assert!(p.stream(req(), CancellationToken::new()).await.is_err());
            let head = rx.await.unwrap().to_ascii_lowercase();
            prop_assert!(head.contains(&format!("commandcode-session-id: {}\r\n", token.to_ascii_lowercase())), "anthropic header missing: {}", head);
            Ok(())
        });
        outcome?;
    }
}

#[test]
fn regression_bug_115_commandcode_host_lookalikes_rejected() {
    assert!(is_commandcode_base_url("https://api.commandcode.ai/provider"));
    assert!(!is_commandcode_base_url("https://evilcommandcode.ai"));
    assert!(!is_commandcode_base_url("https://commandcode.ai.evil.com/api"));
    assert!(!is_commandcode_base_url("https://commandcode.ai@evil.com"));
}

#[test]
fn regression_bug_046_reasoning_model_never_gets_temperature() {
    let req = ModelRequest {
        model: "gpt-5".into(),
        messages: vec![Message::user("hi")],
        tools: vec![],
        max_output_tokens: None,
        temperature: Some(0.0),
        reasoning_effort: Some("high".into()),
    };
    let body = oa_build(&req);
    assert!(body.get("temperature").is_none());
    assert_eq!(body["reasoning_effort"], "high");
}

#[test]
fn regression_bug_043_reasoning_does_not_cross_turn_boundary() {
    let req = ModelRequest {
        model: "deepseek-reasoner".into(),
        messages: vec![
            Message::user("turn one"),
            Message::assistant(vec![Block::Reasoning { text: "old".into(), signature: None }, Block::text("a")]),
            Message::user("turn two"),
            Message::assistant(vec![Block::Reasoning { text: "new".into(), signature: None }, Block::text("b")]),
        ],
        tools: vec![],
        max_output_tokens: None,
        temperature: None,
        reasoning_effort: None,
    };
    let body = oa_build(&req);
    assert!(body["messages"][1].get("reasoning_content").is_none());
    assert_eq!(body["messages"][3]["reasoning_content"], "new");
}
