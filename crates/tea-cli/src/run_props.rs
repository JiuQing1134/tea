//! Inline property tests for headless resume repair and model presets (BUG-016, BUG-128).
//!
//! - BUG-016: `replay_resumed_log` repairs ANY set of orphaned tool calls in a replayed
//!   session log (assistant `tool_call` blocks and/or `tool/call` events without a
//!   `tool/result`): every call gets a synthetic `unknown` result, a `session/resumed`
//!   event records the recovered ids, the repaired log has no orphans, projects to
//!   protocol-valid messages, and a second resume is a no-op repair.
//! - BUG-128: the CLI's default DeepSeek model and every role preset model is a member of
//!   the provider's published model list (`deepseek-flash`, `deepseek-v4-pro`), and
//!   presets never override explicitly configured role models.

use super::*;
use crate::config::AppConfig;
use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 20, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// Pure config properties.
fn prop_cfg_cfg() -> ProptestConfig {
    ProptestConfig { cases: 32, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-cli-run-props-{tag}-{}-{nanos}-{n}", std::process::id()));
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

// ---------------------------------------------------------------------------
// BUG-016 — headless `run --resume` repairs orphaned tool calls
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PlannedCall {
    id: String,
    /// Also emit a standalone `tool/call` event (in addition to the assistant block).
    emit_tool_call_event: bool,
    has_result: bool,
}

fn planned_calls() -> impl Strategy<Value = Vec<PlannedCall>> {
    prop::collection::vec((any::<bool>(), any::<bool>()), 0..=5).prop_map(|v| {
        v.into_iter()
            .enumerate()
            .map(|(i, (emit_tool_call_event, has_result))| PlannedCall { id: format!("call_{i}"), emit_tool_call_event, has_result })
            .collect()
    })
}

/// Write a session event log (no fsync per event) with assistant tool_call blocks, optional
/// standalone `tool/call` events, and results only for the planned calls that have them.
fn seed_session(path: &Path, calls: &[PlannedCall]) -> EventLog {
    let mut log = EventLog::new("ses_props_resume");
    log.emit("session/created", serde_json::json!({"cwd": "/ws", "model": "mock", "provider": "mock"}));
    log.emit("message/user", serde_json::json!({"content": "run the planned tools"}));
    for call in calls {
        log.emit(
            "message/assistant",
            serde_json::json!({
                "blocks": [
                    {"type": "text", "text": format!("calling {}", call.id)},
                    {"type": "tool_call", "id": call.id, "name": "shell", "arguments": {"command": format!("echo {}", call.id)}},
                ]
            }),
        );
        if call.emit_tool_call_event {
            log.emit("tool/call", serde_json::json!({"call_id": call.id, "name": "shell", "arguments": {"command": format!("echo {}", call.id)}}));
        }
        if call.has_result {
            log.emit("tool/result", serde_json::json!({"call_id": call.id, "status": "ok", "preview": "done"}));
        }
    }
    log.emit("message/assistant", serde_json::json!({"blocks": [{"type": "text", "text": "all done"}]}));
    log.emit("turn/ended", serde_json::json!({"outcome": "finished", "text": "all done"}));
    let mut body = log.to_ndjson();
    body.push('\n');
    std::fs::write(path, body).expect("write seeded session log");
    log
}

/// Every tool-call id mentioned in projected messages has a matching ToolResult block.
fn projected_messages_have_no_dangling_calls(messages: &[tea_protocol::Message]) -> bool {
    let mut results: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut calls: Vec<String> = Vec::new();
    for msg in messages {
        for block in &msg.content {
            match block {
                tea_protocol::Block::ToolCall { id, .. } => calls.push(id.clone()),
                tea_protocol::Block::ToolResult { call_id, .. } => {
                    results.insert(call_id.clone());
                }
                _ => {}
            }
        }
    }
    calls.iter().all(|id| results.contains(id))
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-016: for any set of orphaned tool calls (assistant `tool_call` blocks and/or
    /// `tool/call` events without results), `replay_resumed_log` (used by headless
    /// `te run --resume`) appends `unknown` results for exactly those calls plus a
    /// `session/resumed` event listing them; the repaired log has no orphans, keeps the
    /// original prefix intact with strictly increasing seqs, and a second resume repairs
    /// nothing further.
    #[test]
    fn prop_bug_016_replay_resumed_log_repairs_every_orphan_pattern(calls in planned_calls()) {
        let d = TempDir::new("resume");
        let ws = d.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let path = d.path().join("events.jsonl");

        let original = seed_session(&path, &calls);
        let original_count = original.events().len();
        let model_orphans: Vec<String> = calls.iter().filter(|c| !c.has_result).map(|c| c.id.clone()).collect();
        let original_results = calls.iter().filter(|c| c.has_result).count();
        let pre_orphans = EventLog::replay(&path).expect("replay seeded log").orphan_calls();
        prop_assert_eq!(&pre_orphans, &model_orphans, "generator sanity: orphans must be the calls without results");

        let resumed = replay_resumed_log(&path, &ws, "mock", "mock", "headless").expect("resume must repair the log");

        // The repair appends results for every orphan, then one session/resumed event.
        prop_assert!(resumed.orphan_calls().is_empty(), "resume must leave no orphaned calls: {:?}", resumed.orphan_calls());
        let events = resumed.events();
        prop_assert_eq!(events.len(), original_count + model_orphans.len() + 1, "appended = orphans + session/resumed");
        // Original prefix preserved verbatim, seq numbers strictly 1..=N.
        for (i, (got, want)) in events[..original_count].iter().zip(original.events().iter()).enumerate() {
            prop_assert_eq!(got.seq, want.seq, "prefix event {} seq changed", i);
            prop_assert_eq!(got.kind.as_str(), want.kind.as_str(), "prefix event {} kind changed", i);
            prop_assert_eq!(&got.data, &want.data, "prefix event {} data changed", i);
        }
        let seqs: Vec<u64> = events.iter().map(|e| e.seq).collect();
        let expected_seqs: Vec<u64> = (1..=events.len() as u64).collect();
        prop_assert_eq!(seqs, expected_seqs, "seqs must stay contiguous and increasing");

        // Exactly one unknown result per orphan (in call order), and no extra results.
        let results: Vec<&tea_protocol::Event> = events.iter().filter(|e| e.kind == "tool/result").collect();
        prop_assert_eq!(results.len(), original_results + model_orphans.len());
        let appended_results = &results[original_results..];
        for (idx, orphan) in model_orphans.iter().enumerate() {
            let ev = appended_results[idx];
            prop_assert_eq!(ev.data["call_id"].as_str(), Some(orphan.as_str()), "unknown result {} for wrong call", idx);
            prop_assert_eq!(ev.data["status"].as_str(), Some("unknown"), "synthetic result must be marked unknown");
        }

        // session/resumed records the recovered ids and the transport.
        let resumed_events: Vec<&tea_protocol::Event> = events.iter().filter(|e| e.kind == "session/resumed").collect();
        prop_assert_eq!(resumed_events.len(), 1, "exactly one session/resumed event");
        let resumed_ev = resumed_events[0];
        prop_assert_eq!(resumed_ev.data["transport"].as_str(), Some("headless"));
        let ws_str = ws.display().to_string();
        prop_assert_eq!(resumed_ev.data["cwd"].as_str(), Some(ws_str.as_str()));
        prop_assert_eq!(&resumed_ev.data["recovered_orphan_calls"], &serde_json::json!(model_orphans));

        // The projected history is protocol-valid: every tool_call has a matching result.
        let messages = tea_session::resume_state(events).messages;
        prop_assert!(projected_messages_have_no_dangling_calls(&messages), "projected messages keep a dangling tool call: {:?}", messages);

        // The repair was persisted: repeating resume finds no orphans and appends only a
        // fresh (empty) session/resumed event. Release our writer handle first.
        let repaired_len = events.len();
        drop(resumed);
        let again = replay_resumed_log(&path, &ws, "mock", "mock", "headless").expect("second resume");
        prop_assert!(again.orphan_calls().is_empty());
        prop_assert_eq!(again.events().len(), repaired_len + 1, "second resume must not add more results");
        let again_resumed: Vec<&tea_protocol::Event> = again.events().iter().filter(|e| e.kind == "session/resumed").collect();
        prop_assert_eq!(again_resumed.len(), 2);
        prop_assert_eq!(&again_resumed[1].data["recovered_orphan_calls"], &serde_json::json!(Vec::<String>::new()));
    }
}

// ---------------------------------------------------------------------------
// BUG-128 — default DeepSeek model & presets use published model ids
// ---------------------------------------------------------------------------

/// DeepSeek model ids published by the provider's `GET /models` endpoint.
const PUBLISHED_DEEPSEEK_MODELS: &[&str] = &["deepseek-flash", "deepseek-v4-pro"];

proptest! {
    #![proptest_config(prop_cfg_cfg())]

    /// BUG-128: known presets map to tuples whose four role models are all published
    /// DeepSeek models; any other preset string maps to `None`.
    #[test]
    fn prop_bug_128_preset_models_are_published(preset in "[a-z_-]{0,12}") {
        match preset_models(&preset) {
            Some((planner, verifier, summarizer, subagent)) => {
                prop_assert!(matches!(preset.as_str(), "fast" | "balanced" | "ultimate"), "unexpected preset mapping for {:?}", preset);
                for model in [planner, verifier, summarizer, subagent] {
                    prop_assert!(PUBLISHED_DEEPSEEK_MODELS.contains(&model), "preset {:?} uses unpublished model {:?}", preset, model);
                }
            }
            None => prop_assert!(!matches!(preset.as_str(), "fast" | "balanced" | "ultimate"), "known preset {:?} must map", preset),
        }
    }

    /// BUG-128: for arbitrary generated config files (preset × provider × explicit role
    /// models × verifier_enabled), `role_models`/`verifier_model` fill unset roles from the
    /// preset only for DeepSeek, always choose published models for preset-filled roles,
    /// and NEVER override an explicit role model.
    #[test]
    fn prop_bug_128_explicit_role_models_win_and_preset_models_are_published(
        preset in prop::sample::select(vec!["fast", "balanced", "ultimate", "custom"]),
        provider in prop::sample::select(vec!["deepseek", "DeepSeek", "mock", "anthropic"]),
        planner in prop::option::of("custom-p-[a-z]{2,6}"),
        verifier in prop::option::of("custom-v-[a-z]{2,6}"),
        summarizer in prop::option::of("custom-s-[a-z]{2,6}"),
        subagent in prop::option::of("custom-a-[a-z]{2,6}"),
        verifier_enabled in prop::option::of(any::<bool>()),
        main_model in "[a-z][a-z0-9-]{2,12}",
    ) {
        let d = TempDir::new("preset");
        let ws = d.path().join("ws");
        let cfg = d.path().join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        let mut toml = format!("preset = \"{preset}\"\nprovider = \"{provider}\"\n");
        if let Some(m) = &planner { toml.push_str(&format!("planner_model = \"{m}\"\n")); }
        if let Some(m) = &verifier { toml.push_str(&format!("verifier_model = \"{m}\"\n")); }
        if let Some(m) = &summarizer { toml.push_str(&format!("summarizer_model = \"{m}\"\n")); }
        if let Some(m) = &subagent { toml.push_str(&format!("subagent_model = \"{m}\"\n")); }
        if let Some(e) = verifier_enabled { toml.push_str(&format!("verifier_enabled = {e}\n")); }
        std::fs::write(cfg.join("tea_config.toml"), toml).unwrap();

        let eff = tea_config::load_effective_in(&ws, &cfg);
        prop_assert_eq!(eff.config.preset.as_deref(), Some(preset), "preset must parse; warnings: {:?}", eff.warnings);
        let applies = eff.config.provider.as_deref().map(|p| p.eq_ignore_ascii_case("deepseek")).unwrap_or(true);
        let tuple = preset_models(preset); // `custom` has no preset model tuple.
        let roles = [
            ("planner", tuple.map(|t| t.0), &planner),
            ("verifier", tuple.map(|t| t.1), &verifier),
            ("summarizer", tuple.map(|t| t.2), &summarizer),
            ("subagent", tuple.map(|t| t.3), &subagent),
        ];

        let rm = role_models(&eff);
        let got = [("planner", &rm.planner), ("verifier", &rm.verifier), ("summarizer", &rm.summarizer), ("subagent", &rm.subagent)];
        for ((role, preset_model, explicit), (_, actual)) in roles.into_iter().zip(got.into_iter()) {
            let want: Option<String> = match explicit {
                Some(m) => Some(m.clone()),
                None if applies => preset_model.map(str::to_string),
                None => None,
            };
            prop_assert_eq!(actual.as_deref(), want.as_deref(), "role {} (preset {}, provider {:?})", role, preset, eff.config.provider);
            if let Some(model) = actual {
                prop_assert!(explicit.is_some() || PUBLISHED_DEEPSEEK_MODELS.contains(&model.as_str()), "preset-filled role {} used unpublished model {:?}", role, model);
            }
        }

        // Verifier model: explicit > preset (DeepSeek only) > main model when enabled;
        // `verifier_enabled = false` always disables it.
        let explicit_verifier = verifier.clone().or_else(|| if applies { tuple.map(|t| t.1.to_string()) } else { None });
        let enabled = verifier_enabled.unwrap_or(explicit_verifier.is_some());
        let want_verifier = if !enabled { None } else { Some(explicit_verifier.unwrap_or_else(|| main_model.clone())) };
        prop_assert_eq!(verifier_model(&eff, &main_model), want_verifier, "verifier model for preset {}, provider {:?}, verifier_enabled {:?}", preset, eff.config.provider, verifier_enabled);
        if let Some(model) = verifier_model(&eff, &main_model) {
            prop_assert!(verifier.is_some() || verifier_enabled == Some(true) || PUBLISHED_DEEPSEEK_MODELS.contains(&model.as_str()) || model == main_model, "verifier model {:?} unexpected", model);
        }
    }
}

proptest! {
    #![proptest_config(prop_cfg_cfg())]

    /// BUG-128: `AppConfig::resolve` never defaults to the removed `deepseek-chat` id: for
    /// every non-anthropic/non-mock provider the default model is the published
    /// `deepseek-flash` (unless `TEA_MODEL` overrides it), and an explicit model always wins.
    #[test]
    fn prop_bug_128_default_model_is_published_deepseek_flash(provider in "[a-z][a-z0-9-]{0,15}") {
        let env_before = std::env::var_os("TEA_MODEL");
        let defaulted = AppConfig::resolve(provider.clone(), None, None, None, None);
        let env_after = std::env::var_os("TEA_MODEL");
        prop_assert_eq!(defaulted.provider.as_str(), provider.as_str());
        if env_before.is_none() && env_after.is_none() {
            match provider.as_str() {
                "anthropic" | "claude" => prop_assert_eq!(defaulted.model.as_str(), "claude-sonnet-5-6"),
                "mock" => prop_assert_eq!(defaulted.model.as_str(), "mock"),
                _ => {
                    prop_assert_eq!(defaulted.model.as_str(), "deepseek-flash", "default model for provider {:?}", provider);
                    prop_assert!(PUBLISHED_DEEPSEEK_MODELS.contains(&defaulted.model.as_str()), "default model {:?} must be published", defaulted.model);
                    prop_assert_ne!(defaulted.model.as_str(), "deepseek-chat", "removed legacy model must not be the default");
                }
            }
        }
        let explicit = AppConfig::resolve(provider.clone(), Some("explicit-model-id".into()), None, None, None);
        prop_assert_eq!(explicit.model.as_str(), "explicit-model-id", "explicit model must always win");
    }
}
