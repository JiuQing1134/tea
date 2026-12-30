//! Property tests for hook event environment construction (BUG-034).
//!
//! Declared from `hooks.rs` as `#[cfg(test)] #[path = "hooks_props.rs"] mod props;`.
//! The baseline environment allowlist itself is exercised end to end in
//! `tests/properties_kernel_flow.rs::prop_bug_034_hook_env_is_restricted`.

use super::*;
use proptest::prelude::*;
use std::collections::HashMap;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

const DOCUMENTED_KEYS: &[&str] = &["TEA_HOOK_EVENT", "TEA_CALL_ID", "TEA_TOOL_NAME", "TEA_TOOL_ARGS", "TEA_TOOL_STATUS", "TEA_TOOL_PREVIEW", "TEA_OUTCOME"];

fn args_value() -> impl Strategy<Value = Value> {
    prop::collection::vec(("[a-z_]{1,8}", "[a-zA-Z0-9 _-]{0,10}"), 0..4).prop_map(|pairs| {
        let mut map = serde_json::Map::new();
        for (k, v) in pairs {
            map.insert(k, Value::String(v));
        }
        Value::Object(map)
    })
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-034: the environment added for a hook event contains only the
    /// documented TEA_* keys (one value each), never duplicates, with
    /// TEA_HOOK_EVENT naming the event kind; tool args round-trip as JSON and
    /// the preview is truncated to 500 characters (a prefix of the original).
    #[test]
    fn prop_bug_034_hook_event_env_is_minimal_and_well_formed(
        call_id in "[A-Za-z0-9_.-]{0,24}",
        tool in "[a-z_]{1,20}",
        args in args_value(),
        status in "[a-z_]{1,12}",
        preview in "[a-zA-Z0-9 \\n]{0,700}",
        outcome in "[a-z_]{1,12}",
    ) {
        let events = vec![
            HookEvent::PreTool { call_id: call_id.clone(), tool: tool.clone(), args: args.clone() },
            HookEvent::PostTool { call_id: call_id.clone(), tool: tool.clone(), args: args.clone(), status: status.clone(), preview: preview.clone() },
            HookEvent::TurnEnd { outcome: outcome.clone() },
        ];
        for event in &events {
            let vars = event.env_vars();
            let keys: Vec<&str> = vars.iter().map(|(k, _)| k.as_str()).collect();
            for k in &keys {
                prop_assert!(DOCUMENTED_KEYS.contains(k), "undocumented hook env key {} for event {}", k, event.kind());
            }
            let map: HashMap<&str, &str> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            prop_assert_eq!(map.len(), vars.len(), "duplicate env keys in {:?}", keys);
            prop_assert_eq!(map.get("TEA_HOOK_EVENT").copied(), Some(event.kind()));
        }
        let pre = HookEvent::PreTool { call_id: call_id.clone(), tool: tool.clone(), args: args.clone() };
        let pre_map: HashMap<String, String> = pre.env_vars().into_iter().collect();
        prop_assert_eq!(pre_map.len(), 4, "pre_tool adds exactly the four documented variables");
        let parsed: Value = serde_json::from_str(&pre_map["TEA_TOOL_ARGS"]).unwrap();
        prop_assert_eq!(&parsed, &args);
        prop_assert_eq!(pre_map["TEA_CALL_ID"].as_str(), call_id.as_str());
        prop_assert_eq!(pre_map["TEA_TOOL_NAME"].as_str(), tool.as_str());

        let post = HookEvent::PostTool { call_id, tool, args, status: status.clone(), preview: preview.clone() };
        let post_map: HashMap<String, String> = post.env_vars().into_iter().collect();
        prop_assert_eq!(post_map.len(), 6, "post_tool adds the six documented variables");
        prop_assert_eq!(post_map["TEA_TOOL_STATUS"].as_str(), status.as_str());
        let sent_preview = &post_map["TEA_TOOL_PREVIEW"];
        prop_assert!(sent_preview.chars().count() <= 500, "preview must be capped at 500 chars");
        prop_assert!(preview.starts_with(sent_preview.as_str()), "truncation must keep a prefix");
        if preview.chars().count() <= 500 {
            prop_assert_eq!(sent_preview, &preview);
        }

        let end = HookEvent::TurnEnd { outcome: outcome.clone() };
        let end_vars = end.env_vars();
        prop_assert_eq!(end_vars.len(), 2, "turn_end adds only TEA_HOOK_EVENT and TEA_OUTCOME");
        prop_assert!(end_vars.iter().any(|(k, v)| k == "TEA_OUTCOME" && v == &outcome));
    }
}
