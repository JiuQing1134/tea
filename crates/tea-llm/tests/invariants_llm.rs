//! Property tests for tea-llm streaming and wire invariants (INV-R-02 producers,
//! INV-R-22, INV-R-23, INV-R-24, INV-B-46 base URL validation).

use proptest::prelude::*;
use tea_llm::anthropic::AnthropicStreamState;
use tea_llm::models::validate_base_url;
use tea_llm::openai_compat::OpenAiStreamState;
use tea_llm::provider::StreamEvent;
use tea_llm::sse::{strict_tool_arguments, SseReader, INVALID_TOOL_ARGUMENTS_KEY};
use tea_llm::utf8::Utf8Stream;
use tea_protocol::FinishReason;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

proptest! {
    #![proptest_config(prop_cfg())]

    // INV-R-23: any chunk split of any byte stream decodes like `from_utf8_lossy`
    // over the whole buffer, and valid text is never corrupted by a split.
    #[test]
    fn prop_inv_r_23_utf8_stream_any_split_matches_lossy(bytes in prop::collection::vec(any::<u8>(), 0..80), cuts in prop::collection::vec(0usize..8, 0..20)) {
        let whole = String::from_utf8_lossy(&bytes).into_owned();
        let mut stream = Utf8Stream::new();
        let mut out = String::new();
        let mut pos = 0usize;
        for cut in cuts {
            let end = (pos + cut).min(bytes.len());
            out.push_str(&stream.push(&bytes[pos..end]));
            pos = end;
        }
        out.push_str(&stream.push(&bytes[pos..]));
        out.push_str(&stream.finish());
        prop_assert_eq!(out, whole);
    }

    #[test]
    fn prop_inv_r_23_valid_unicode_any_split_is_intact(text in prop::collection::vec(any::<char>(), 0..60).prop_map(|v| v.into_iter().collect::<String>()), cuts in prop::collection::vec(0usize..7, 0..30)) {
        let bytes = text.as_bytes();
        let mut stream = Utf8Stream::new();
        let mut out = String::new();
        let mut pos = 0usize;
        for cut in cuts {
            // Split at arbitrary byte offsets, including mid code point.
            let end = (pos + cut).min(bytes.len());
            out.push_str(&stream.push(&bytes[pos..end]));
            pos = end;
        }
        out.push_str(&stream.push(&bytes[pos..]));
        out.push_str(&stream.finish());
        prop_assert_eq!(out, text);
    }

    // SSE framing: feeding the same stream in arbitrary chunks produces the
    // same frames as feeding it whole.
    #[test]
    fn prop_sse_reader_chunk_split_equivalence(stream_text in "[a-z:A-Z0-9_ \\r\\n]{0,120}", cuts in prop::collection::vec(0usize..9, 0..25)) {
        let mut whole = SseReader::new();
        let mut expected = whole.feed(&stream_text);
        if let Some(tail) = whole.flush() {
            expected.push(tail);
        }
        let bytes = stream_text.as_bytes();
        let mut split = SseReader::new();
        let mut got = Vec::new();
        let mut pos = 0usize;
        for cut in cuts {
            let end = (pos + cut).min(bytes.len());
            got.extend(split.feed(&stream_text[pos..end]));
            pos = end;
        }
        got.extend(split.feed(&stream_text[pos..]));
        if let Some(tail) = split.flush() {
            got.push(tail);
        }
        prop_assert_eq!(got, expected);
    }

    // INV-R-22: strict_tool_arguments never invents/repairs JSON; anything
    // without the protocol-error marker is exactly the parsed JSON object.
    #[test]
    fn prop_inv_r_22_strict_tool_arguments_never_repairs(raw in ".{0,60}") {
        let parsed = strict_tool_arguments(&raw);
        prop_assert!(parsed.is_object(), "result must always be an object: {parsed}");
        if raw.trim().is_empty() {
            prop_assert_eq!(parsed, serde_json::json!({}), "empty input is the valid empty object");
            return Ok(());
        }
        match parsed.get(INVALID_TOOL_ARGUMENTS_KEY) {
            Some(marker) => {
                prop_assert!(marker.as_str().map(|s| !s.is_empty()).unwrap_or(false), "marker must explain the error: {parsed}");
                prop_assert_eq!(parsed.as_object().map(|o| o.len()), Some(1), "rejected args must not expose partial fields: {}", parsed);
                if raw.trim().is_empty() {
                    prop_assert!(false, "empty input is valid {{}} and must not be rejected");
                }
            }
            None => {
                prop_assert_eq!(&parsed, &serde_json::from_str::<serde_json::Value>(raw.trim()).unwrap());
            }
        }
    }

    // INV-R-24: OpenAI-compatible usage fields are disjoint and sum to the
    // reported prompt total, for every combination of hit/miss fields.
    #[test]
    fn prop_inv_r_24_openai_usage_fields_disjoint_and_sum(
        prompt_total in 0u64..1_000_000,
        hit in prop::option::of(0u64..2_000_000),
        miss in prop::option::of(0u64..2_000_000),
        completion in 0u64..1_000_000,
    ) {
        let mut usage = serde_json::json!({"prompt_tokens": prompt_total, "completion_tokens": completion});
        if let Some(h) = hit {
            usage["prompt_cache_hit_tokens"] = serde_json::json!(h);
        }
        if let Some(m) = miss {
            usage["prompt_cache_miss_tokens"] = serde_json::json!(m);
        }
        let mut st = OpenAiStreamState::new();
        let chunk = serde_json::json!({"choices": [], "usage": usage}).to_string();
        let events = st.feed_chunk(&chunk);
        let u = events
            .iter()
            .find_map(|e| match e {
                StreamEvent::Usage { usage } => Some(usage.clone()),
                _ => None,
            })
            .expect("usage event emitted");
        let expected_cache_read = match (hit, miss) {
            (Some(h), _) => h.min(prompt_total),
            (None, Some(m)) => prompt_total.saturating_sub(m.min(prompt_total)),
            (None, None) => 0,
        };
        prop_assert_eq!(u.cache_read_tokens, expected_cache_read);
        prop_assert_eq!(u.cache_creation_tokens, 0);
        prop_assert_eq!(u.input_tokens, prompt_total - expected_cache_read);
        prop_assert_eq!(u.total_input(), prompt_total, "input fields must sum to prompt_tokens");
        prop_assert_eq!(u.output_tokens, completion);
    }

    // INV-B-46: base URL validation rejects control chars, whitespace, userinfo,
    // query/fragment and non-http(s) schemes; remote plaintext http is refused.
    #[test]
    fn prop_inv_r_46_base_url_rejects_dangerous_shapes(
        label in "[a-z0-9]{1,12}",
        suffix in prop::sample::select(vec!["com", "org", "net", "io", "dev", "example"]),
    ) {
        let host = format!("{}.{}", label, suffix);
        let https = format!("https://{}/v1", host);
        prop_assert_eq!(validate_base_url(&https), Ok(https.clone()), "plain https URL accepted");
        prop_assert_eq!(validate_base_url(&format!("  {}  ", https)), Ok(https.clone()), "whitespace is trimmed");
        prop_assert_eq!(validate_base_url(&format!("{}/", https)), Ok(https.clone()), "trailing slash trimmed");

        let bad = [
            format!("ftp://{}", host),
            format!("http://{}", host),
            format!("http://{}/v1?x=1", host),
            format!("{}?x=1", https),
            format!("{}#frag", https),
            format!("https://user:pass@{}", host),
            "https://exa mple.com".to_string(),
            "https://example.com/\u{1}".to_string(),
            "https://example.com:99999".to_string(),
            "https://example.com:0".to_string(),
        ];
        for url in &bad {
            let res = validate_base_url(url);
            prop_assert!(res.is_err(), "URL must be rejected: {url} -> {res:?}");
        }
        let newline = format!("https://{}\n", host);
        prop_assert_eq!(validate_base_url(&newline), Ok(format!("https://{}", host)), "outer whitespace is trimmed");
    }
}

#[test]
fn inv_r_23_utf8_stream_exhaustive_split_of_multibyte_sample() {
    let text = "a中🚀é\0z"; // 1 + 3 + 4 + 2 + 1 + 1 bytes
    let bytes = text.as_bytes();
    for split in 0..=bytes.len() {
        let mut s = Utf8Stream::new();
        let mut out = s.push(&bytes[..split]);
        out.push_str(&s.push(&bytes[split..]));
        out.push_str(&s.finish());
        assert_eq!(out, text, "split at byte {split}");
    }
}

#[test]
fn inv_r_02_anthropic_split_usage_events_and_stop_reason_mapping() {
    let mut st = AnthropicStreamState::new();
    let mut evs = st.feed_event(
        "message_start",
        r#"{"type":"message_start","message":{"usage":{"input_tokens":12,"cache_read_input_tokens":8,"cache_creation_input_tokens":2}}}"#,
    );
    evs.extend(st.feed_event(
        "content_block_start",
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_1","name":"write","input":{}}}"#,
    ));
    evs.extend(st.feed_event(
        "content_block_delta",
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a\"}"}}"#,
    ));
    evs.extend(st.feed_event("content_block_stop", r#"{"type":"content_block_stop","index":0}"#));
    evs.extend(st.feed_event("message_delta", r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":7}}"#));
    let usages: Vec<_> = evs
        .iter()
        .filter_map(|e| match e {
            StreamEvent::Usage { usage } => Some(usage.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(usages.len(), 2, "message_start then message_delta each carry a partial usage event");
    assert_eq!((usages[0].input_tokens, usages[0].cache_read_tokens, usages[0].cache_creation_tokens), (12, 8, 2));
    assert_eq!((usages[1].input_tokens, usages[1].output_tokens, usages[1].cache_read_tokens), (0, 7, 0));
    let mut merged = usages[0].clone();
    merged.merge_max(&usages[1]);
    assert_eq!(merged, tea_protocol::Usage { input_tokens: 12, output_tokens: 7, cache_read_tokens: 8, cache_creation_tokens: 2 });
    assert_eq!(merged.total_input(), 22);
    // Anthropic emits the tool_use completion BEFORE message_delta reveals
    // max_tokens: this is the producer side of INV-R-01. The kernel must drop
    // it (covered by kernel `inv_r_01_...`).
    assert!(evs.iter().any(|e| matches!(e, StreamEvent::ToolCallDone { name, .. } if name == "write")));
    assert!(evs.iter().any(|e| matches!(e, StreamEvent::Finish { reason: FinishReason::Length, .. })));

    // Unknown stop reasons fail OPEN to Stop (documented INV-R-22 caveat): a
    // provider signaling failure via a non-standard stop_reason would be
    // treated as a completed answer.
    let mut unknown = AnthropicStreamState::new();
    let out = unknown.feed_event("message_delta", r#"{"type":"message_delta","delta":{"stop_reason":"error"},"usage":{"output_tokens":1}}"#);
    assert!(out.iter().any(|e| matches!(e, StreamEvent::Finish { reason: FinishReason::Stop, .. })), "{out:?}");
    let mut oa = OpenAiStreamState::new();
    let out = oa.feed_chunk(r#"{"choices":[{"delta":{},"finish_reason":"insufficient_system_resource"}]}"#);
    assert!(out.iter().any(|e| matches!(e, StreamEvent::Finish { reason: FinishReason::Stop, .. })), "{out:?}");
}

#[test]
fn inv_r_01_openai_length_call_is_dropped_by_adapter() {
    // OpenAiStreamState drops pending tool calls when finish_reason is length.
    let mut st = OpenAiStreamState::new();
    let mut evs = st.feed_chunk(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"write","arguments":"{\"path\":\"a\""}}]}}]}"#);
    evs.extend(st.feed_chunk(r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#));
    assert!(!evs.iter().any(|e| matches!(e, StreamEvent::ToolCallDone { .. })), "{evs:?}");
    assert!(evs.iter().any(|e| matches!(e, StreamEvent::Finish { reason: FinishReason::Length, .. })));

    // Anthropic cannot know the stop reason at content_block_stop; it emits
    // the tool call first (see inv_r_02 test above), so the kernel must drop it.
    let mut an = AnthropicStreamState::new();
    let mut aevs = an.feed_event(
        "content_block_start",
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_1","name":"write","input":{}}}"#,
    );
    aevs.extend(an.feed_event("content_block_stop", r#"{"type":"content_block_stop","index":0}"#));
    aevs.extend(an.feed_event("message_delta", r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":1}}"#));
    assert!(aevs.iter().any(|e| matches!(e, StreamEvent::ToolCallDone { .. })));
    assert!(aevs.iter().any(|e| matches!(e, StreamEvent::Finish { reason: FinishReason::Length, .. })));
}
