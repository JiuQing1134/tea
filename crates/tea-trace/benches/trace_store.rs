//! Zero-dependency benchmark for the per-session trace store (`append_record`,
//! `read_records`, `search`).
//!
//! Run explicitly (release):  cargo bench --offline -p tea-trace --bench trace_store
//! `cargo test --all-targets` (CI) also builds and executes bench binaries in the
//! test profile, so `main()` returns immediately under `debug_assertions`.

use std::hint::black_box;
use std::time::Instant;
use tea_trace::model::{CallRole, ModelRequest, ModelResponse, ToolCallView, ToolResultView, TraceRecord, TraceSource, TraceUsage};
use tea_trace::{append_record, read_records, search};

fn medium_record(i: usize, messages: usize) -> TraceRecord {
    let msgs: Vec<serde_json::Value> = (0..messages)
        .map(|m| {
            serde_json::json!({
                "role": if m % 2 == 0 { "user" } else { "assistant" },
                "content": format!(
                    "step {m} of call {i}: {}",
                    "the quick brown fox jumps over the lazy dog; ".repeat(8)
                ),
            })
        })
        .collect();
    let tools: Vec<serde_json::Value> = (0..8)
        .map(|t| serde_json::json!({"name": format!("tool_{t}"), "description": "A fairly long tool description with parameters and notes. ".repeat(4), "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}}))
        .collect();
    TraceRecord {
        seq: 0,
        ts_ms: 1_700_000_000_000 + i as u64,
        session_id: "ses_trace_bench".into(),
        source: TraceSource::Tea,
        role: CallRole::Main,
        role_label: None,
        user_input: Some(format!("user request number {i}")),
        request: Some(ModelRequest {
            model: "deepseek-v4-pro".into(),
            system: "You are a coding agent. ".repeat(80),
            messages: msgs,
            tools,
            params: serde_json::json!({"max_output_tokens": 8192, "temperature": 0.2}),
        }),
        response: Some(ModelResponse {
            text: format!("answer {i}: {}", "done. ".repeat(80)),
            reasoning: Some("thinking about the next step ".repeat(40)),
            reasoning_signature: Some("sig_abc123".into()),
            tool_calls: vec![ToolCallView { id: format!("call_{i}"), name: "read".into(), arguments: serde_json::json!({"path": "src/lib.rs"}) }],
            finish_reason: Some("tool_calls".into()),
            usage: Some(TraceUsage { input_tokens: 1200, output_tokens: 180, cache_read_tokens: 900, cache_write_tokens: 50 }),
        }),
        tool_results: vec![ToolResultView {
            call_id: format!("call_{i}"),
            name: Some("read".into()),
            output: "file contents line\n".repeat(200),
            is_error: false,
        }],
        note: None,
    }
}

fn main() {
    if cfg!(debug_assertions) {
        return;
    }
    let root = std::env::temp_dir().join(format!("tea_trace_bench_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // Scenario A: 100 calls with a fixed ~27 KB request+response payload.
    let records: Vec<TraceRecord> = (0..100).map(|i| medium_record(i, 40)).collect();
    let avg_payload = serde_json::to_string(&records[0]).unwrap().len();
    println!("scenario A: trace record payload ~ {} bytes; 100 records", avg_payload);

    let dir = root.join("append");
    std::fs::create_dir_all(&dir).unwrap();
    let mut per_call = Vec::new();
    let t0 = Instant::now();
    for (i, record) in records.iter().enumerate() {
        let t = Instant::now();
        let stored = append_record(&dir, record).unwrap();
        black_box(stored.seq);
        per_call.push(t.elapsed().as_secs_f64() * 1e3);
        if i == 0 || i == 9 || i == 29 || i == 99 {
            println!("  append #{:3}: cumulative {:.2} ms", i + 1, t0.elapsed().as_secs_f64() * 1e3);
        }
    }
    let total_append = t0.elapsed().as_secs_f64() * 1e3;
    let median = {
        let mut v = per_call.clone();
        v.sort_by(|a, b| a.total_cmp(b));
        v[v.len() / 2]
    };
    println!("append 100 records: total={total_append:.2} ms median={median:.2} ms/call last={:.2} ms", per_call[per_call.len() - 1]);

    let t = Instant::now();
    let read: Vec<TraceRecord> = read_records(&dir).unwrap();
    println!("read_records(100): {:.2} ms ({} records)", t.elapsed().as_secs_f64() * 1e3, read.len());

    let t = Instant::now();
    let hits = search(&read, "brown fox");
    println!("search 100 records: {:.2} ms ({} hits)", t.elapsed().as_secs_f64() * 1e3, hits.len());

    // Scenario B: growing conversation history (call i carries ~4 + 4*i messages),
    // like a real multi-step session where each trace record embeds the full request.
    let growing: Vec<TraceRecord> = (0..40).map(|i| medium_record(i, 4 + 4 * i)).collect();
    let total_payload: usize = growing.iter().map(|r| serde_json::to_string(r).unwrap().len()).sum();
    println!("scenario B: 40 growing records, {} bytes total payload", total_payload);
    let grow_dir = root.join("growing");
    std::fs::create_dir_all(&grow_dir).unwrap();
    let t0 = Instant::now();
    let mut g_marks = Vec::new();
    for (i, record) in growing.iter().enumerate() {
        let t = Instant::now();
        let stored = append_record(&grow_dir, record).unwrap();
        black_box(stored.seq);
        g_marks.push(t.elapsed().as_secs_f64() * 1e3);
        if i == 0 || i == 9 || i == 19 || i == 39 {
            println!("  growing append #{:2}: cumulative {:.2} ms", i + 1, t0.elapsed().as_secs_f64() * 1e3);
        }
    }
    println!(
        "append 40 growing records: total={:.2} ms first={:.2} ms last={:.2} ms",
        t0.elapsed().as_secs_f64() * 1e3,
        g_marks[0],
        g_marks[g_marks.len() - 1]
    );

    let _ = std::fs::remove_dir_all(&root);
}
