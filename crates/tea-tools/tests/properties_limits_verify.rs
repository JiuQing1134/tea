//! Property tests for output limits and tool state robustness:
//! - BUG-008 `read_handle` total byte cap (50 KB, char-boundary safe)
//! - BUG-131 `todo` survives a poisoned shared mutex without losing state
//! - BUG-025 verify schema advertises the timeout overrides

use proptest::prelude::*;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use tea_protocol::{ToolCall, ToolStatus};
use tea_tools::artifact::{ArtifactStore, ReadHandleTool};
use tea_tools::todo::TodoTool;
use tea_tools::tool::{TodoItem, Tool, ToolCtx};
use tea_tools::VerifyTool;

const MAX_READ_BYTES: usize = 50_000;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 24, max_shrink_iters: 2_048, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn prop_cfg_pure() -> ProptestConfig {
    ProptestConfig { cases: 32, max_shrink_iters: 2_048, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-prop-limits-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime")
}

// ---------------------------------------------------------------------------
// BUG-008: read_handle byte cap
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum DocShape {
    /// Up to 40 short lines of mixed ASCII/CJK/emoji.
    Short(Vec<String>),
    /// Many lines with CJK content (can exceed 50 KB).
    Many(usize, String),
    /// A single oversized multibyte line.
    Huge(String, usize),
}

fn doc_shape() -> impl Strategy<Value = DocShape> {
    prop_oneof![
        4 => prop::collection::vec((prop::sample::select(vec!["a", "中", "😀", "hello ", "x1234567890"]), 1usize..=25), 1..=40)
            .prop_map(|specs| DocShape::Short(specs.into_iter().map(|(w, n)| w.repeat(n)).collect())),
        2 => (120usize..=400, prop::sample::select(vec!["汉", "中文数据", "😀😀", "中a文b"]))
            .prop_map(|(n, unit)| DocShape::Many(n, unit.to_string())),
        2 => (prop::sample::select(vec!["汉", "😀", "中文", "a中"]), 12_000usize..=18_000).prop_map(|(u, n)| DocShape::Huge(u.to_string(), n)),
    ]
}

fn build_content(shape: &DocShape) -> Vec<String> {
    match shape {
        DocShape::Short(lines) => lines.clone(),
        DocShape::Many(n, unit) => vec![unit.repeat(3); *n],
        DocShape::Huge(unit, n) => vec![unit.repeat(*n)],
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_008_read_handle_enforces_byte_cap_at_char_boundaries(
        shape in doc_shape(),
        offset in 1usize..=6,
        limit in 1usize..=2000,
    ) {
        let lines = build_content(&shape);
        let content = format!("{}\n", lines.join("\n"));
        let dir = TempDir::new("readhandle");
        let store = ArtifactStore::new(dir.path.join("artifacts"));
        let handle = store.save(&content).unwrap();
        let tool = ReadHandleTool { store };
        let ctx = ToolCtx::new(&dir.path, dir.path.join("artifacts"));
        let call = ToolCall { id: "a".into(), name: "read_handle".into(), arguments: json!({"handle": handle, "offset": offset, "limit": limit}) };
        let rt = runtime();
        let r = rt.block_on(tool.execute(&call, &ctx));
        prop_assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);

        let all_lines: Vec<&str> = content.lines().collect();
        let total = all_lines.len();
        let start = (offset - 1).min(total);
        let end = (start + limit.min(2000)).min(total);

        // Split the payload from the trailing notice.
        let (payload, notice) = match r.preview.rfind("\n[artifact ") {
            Some(i) => (&r.preview[..i], Some(&r.preview[i + 1..])),
            None => (r.preview.as_str(), None),
        };

        // Recompute the expected rows exactly as documented.
        let mut expected_rows: Vec<String> = Vec::new();
        let mut expected_shown_end = start;
        let mut expected_byte_limited = false;
        let mut acc = 0usize;
        for (i, line) in all_lines[start..end].iter().enumerate() {
            let n = start + i + 1;
            let row = format!("{n:>5}| {line}\n");
            if acc + row.len() > MAX_READ_BYTES {
                expected_byte_limited = true;
                if acc == 0 {
                    let prefix = format!("{n:>5}| ");
                    let marker = " ...[line truncated]";
                    let budget = MAX_READ_BYTES.saturating_sub(prefix.len() + marker.len() + 1);
                    let mut cut = line.len().min(budget);
                    while cut > 0 && !line.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    expected_rows.push(format!("{prefix}{}{marker}\n", &line[..cut]));
                    expected_shown_end = start + i + 1;
                }
                break;
            }
            acc += row.len();
            expected_rows.push(row);
            expected_shown_end = start + i + 1;
        }
        let expected_truncated = expected_shown_end < total || expected_byte_limited;
        prop_assert_eq!(r.truncated, expected_truncated, "shape={:?} offset={} limit={}", shape, offset, limit);
        let expected_payload = expected_rows.concat();
        prop_assert_eq!(payload, expected_payload.trim_end(), "payload mismatch for shape={:?} offset={} limit={}", shape, offset, limit);

        // Core invariants independent of the row model:
        prop_assert!(payload.len() <= MAX_READ_BYTES, "payload {} bytes exceeds the {} byte cap", payload.len(), MAX_READ_BYTES);
        let shown_rows: Vec<&str> = if payload.is_empty() { Vec::new() } else { payload.lines().collect() };
        prop_assert!(shown_rows.len() <= end.saturating_sub(start), "more rows than requested: {}", shown_rows.len());
        for (k, row) in shown_rows.iter().enumerate() {
            let n = start + k + 1;
            let expected_prefix = format!("{n:>5}| ");
            prop_assert!(row.starts_with(&expected_prefix), "row {:?} must start with {:?}", row, expected_prefix);
            let shown = &row[expected_prefix.len()..];
            let source = all_lines[n - 1];
            if let Some(prefix) = shown.strip_suffix(" ...[line truncated]") {
                prop_assert!(source.starts_with(prefix), "truncated row is not a prefix of source line");
                prop_assert!(prefix.len() < source.len(), "truncated row should drop part of an oversized line");
                let budget = MAX_READ_BYTES - expected_prefix.len() - " ...[line truncated]".len() - 1;
                prop_assert!(prefix.len() <= budget, "truncated prefix {} exceeds budget {}", prefix.len(), budget);
                prop_assert!(prefix.len() + 4 > budget, "truncated prefix {} leaves more than one char of budget unused", prefix.len());
            } else if k + 1 == shown_rows.len() {
                // `trim_end()` on the whole preview may strip trailing spaces of the last row.
                prop_assert_eq!(shown.trim_end(), source.trim_end(), "last row {} content mismatch", n);
            } else {
                prop_assert_eq!(shown, source, "row {} content mismatch", n);
            }
        }
        // Notice semantics.
        match (expected_truncated, notice) {
            (false, None) => {}
            (true, Some(n)) => {
                let (kind, rest) = if let Some(rest) = n.strip_prefix("[artifact truncated at 50000 bytes: showing lines ") {
                    ("trunc", rest)
                } else if let Some(rest) = n.strip_prefix("[artifact continues: ") {
                    ("cont", rest)
                } else {
                    return Err(TestCaseError::fail(format!("unexpected notice: {n:?}")));
                };
                let next: usize = rest.rsplit_once("next offset=").and_then(|(_, v)| v.trim_end_matches(']').parse().ok()).ok_or_else(|| TestCaseError::fail(format!("no next offset in {n:?}")))?;
                prop_assert!(next > start, "next offset {} must advance past start {}", next, start);
                prop_assert!(next <= total + 1, "next offset {} beyond total {}", next, total);
                if kind == "trunc" {
                    prop_assert!(expected_byte_limited, "byte notice without byte cap hit: {}", n);
                    prop_assert_eq!(next, expected_shown_end + 1, "byte notice next offset mismatch: {}", n);
                } else {
                    prop_assert!(!expected_byte_limited, "continuation notice after byte cap: {}", n);
                    prop_assert_eq!(next, end + 1, "continuation next offset mismatch: {}", n);
                }
            }
            (true, None) => return Err(TestCaseError::fail("expected truncation but payload has no notice")),
            (false, Some(n)) => return Err(TestCaseError::fail(format!("unexpected notice on complete payload: {n:?}"))),
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-131: TodoTool must keep working (and keep state) after the shared mutex
// was poisoned by a panicking holder.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct ItemSpec {
    content: String,
    status: u8, // 0 pending, 1 in_progress, 2 completed
}

fn item_specs(max: usize) -> impl Strategy<Value = Vec<ItemSpec>> {
    prop::collection::vec(
        (prop::collection::vec(prop::sample::select(vec!["read code", "fix bug", "write test", "中文任务", "a b c"]), 1..=3).prop_map(|v| v.join(" ")), 0u8..3),
        0..=max,
    )
    .prop_map(|items| {
        let mut seen_in_progress = false;
        items
            .into_iter()
            .map(|(content, mut status)| {
                if status == 1 {
                    if seen_in_progress {
                        status = 0;
                    } else {
                        seen_in_progress = true;
                    }
                }
                ItemSpec { content, status }
            })
            .collect()
    })
}

fn status_str(status: u8) -> &'static str {
    match status {
        0 => "pending",
        1 => "in_progress",
        _ => "completed",
    }
}

fn render_ref(items: &[TodoItem]) -> String {
    if items.is_empty() {
        return "(todo list is empty)".to_string();
    }
    let mut out = String::new();
    let mut done = 0usize;
    for it in items {
        let mark = match it.status.as_str() {
            "completed" => {
                done += 1;
                "[x]"
            }
            "in_progress" => "[~]",
            _ => "[ ]",
        };
        out.push_str(&format!("{mark} {}\n", it.content));
    }
    out.push_str(&format!("({done}/{} completed)", items.len()));
    out
}

fn to_json(specs: &[ItemSpec]) -> serde_json::Value {
    json!(specs.iter().map(|s| json!({"content": s.content, "status": status_str(s.status)})).collect::<Vec<_>>())
}

#[derive(Clone, Debug)]
enum TodoOp {
    Read,
    Replace(Vec<ItemSpec>),
    BadStatus(String),
    BadEmptyContent,
    TwoInProgress,
    NotAnArray,
}

fn todo_op() -> impl Strategy<Value = TodoOp> {
    prop_oneof![
        2 => Just(TodoOp::Read),
        4 => item_specs(4).prop_map(TodoOp::Replace),
        1 => prop::sample::select(vec!["doing", "", "PENDING", "done"]).prop_map(|s| TodoOp::BadStatus(s.to_string())),
        1 => Just(TodoOp::BadEmptyContent),
        1 => item_specs(2).prop_map(|_| TodoOp::TwoInProgress),
        1 => Just(TodoOp::NotAnArray),
    ]
}

proptest! {
    #![proptest_config(prop_cfg_pure())]

    #[test]
    fn prop_bug_131_todo_survives_poisoned_mutex_and_preserves_state(
        initial in item_specs(4),
        ops in prop::collection::vec(todo_op(), 0..=10),
    ) {
        let dir = TempDir::new("todo");
        let ctx = ToolCtx::new(&dir.path, dir.path.join("artifacts"));
        let rt = runtime();
        let call = |v: serde_json::Value, id: &str| ToolCall { id: id.into(), name: "todo".into(), arguments: v };

        // Seed the list (before poisoning).
        let seed = call(json!({"todos": to_json(&initial)}), "seed");
        let r = rt.block_on(TodoTool.execute(&seed, &ctx));
        prop_assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
        let mut model: Vec<TodoItem> = initial.iter().map(|s| TodoItem { content: s.content.clone(), status: status_str(s.status).to_string() }).collect();
        prop_assert_eq!(&r.preview, &render_ref(&model));

        // Poison the shared mutex: a thread panics while holding the lock.
        let todos = ctx.todos.clone();
        let _ = std::thread::spawn(move || {
            let _guard = todos.lock().unwrap();
            panic!("intentional poison for BUG-131 property");
        })
        .join();
        prop_assert!(ctx.todos.is_poisoned(), "mutex must be poisoned for this property");

        for (i, op) in ops.iter().enumerate() {
            let id = format!("op{i}");
            match op {
                TodoOp::Read => {
                    let r = rt.block_on(TodoTool.execute(&call(json!({}), &id), &ctx));
                    prop_assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
                    prop_assert_eq!(&r.preview, &render_ref(&model), "read after poison must reflect model state");
                }
                TodoOp::Replace(specs) => {
                    let r = rt.block_on(TodoTool.execute(&call(json!({"todos": to_json(specs)}), &id), &ctx));
                    prop_assert_eq!(r.status, ToolStatus::Ok, "valid replace failed after poison: {}", r.preview);
                    model = specs.iter().map(|s| TodoItem { content: s.content.clone(), status: status_str(s.status).to_string() }).collect();
                    prop_assert_eq!(&r.preview, &render_ref(&model));
                }
                TodoOp::BadStatus(bad) => {
                    let bad_list = json!([{"content": "x", "status": bad}]);
                    let r = rt.block_on(TodoTool.execute(&call(json!({"todos": bad_list}), &id), &ctx));
                    prop_assert_eq!(r.status, ToolStatus::Error, "bad status {:?} must be rejected", bad);
                    let after = rt.block_on(TodoTool.execute(&call(json!({}), &id), &ctx));
                    prop_assert_eq!(&after.preview, &render_ref(&model), "invalid update must leave the list untouched");
                }
                TodoOp::BadEmptyContent => {
                    let bad_list = json!([{"content": "   ", "status": "pending"}]);
                    let r = rt.block_on(TodoTool.execute(&call(json!({"todos": bad_list}), &id), &ctx));
                    prop_assert_eq!(r.status, ToolStatus::Error, "empty content must be rejected");
                    let after = rt.block_on(TodoTool.execute(&call(json!({}), &id), &ctx));
                    prop_assert_eq!(&after.preview, &render_ref(&model));
                }
                TodoOp::TwoInProgress => {
                    let bad_list = json!([{"content": "a", "status": "in_progress"}, {"content": "b", "status": "in_progress"}]);
                    let r = rt.block_on(TodoTool.execute(&call(json!({"todos": bad_list}), &id), &ctx));
                    prop_assert_eq!(r.status, ToolStatus::Error, "two in_progress items must be rejected");
                    let after = rt.block_on(TodoTool.execute(&call(json!({}), &id), &ctx));
                    prop_assert_eq!(&after.preview, &render_ref(&model));
                }
                TodoOp::NotAnArray => {
                    let r = rt.block_on(TodoTool.execute(&call(json!({"todos": "not-an-array"}), &id), &ctx));
                    prop_assert_eq!(r.status, ToolStatus::Error);
                    let after = rt.block_on(TodoTool.execute(&call(json!({}), &id), &ctx));
                    prop_assert_eq!(&after.preview, &render_ref(&model));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-025: the verify tool schema advertises the timeout overrides
// ---------------------------------------------------------------------------

#[test]
fn prop_bug_025_verify_schema_advertises_timeout_overrides_with_bounds() {
    let spec = VerifyTool.spec();
    let props = spec.schema["properties"].as_object().expect("schema properties");
    assert!(props.contains_key("timeout_secs"), "timeout_secs missing: {}", spec.schema);
    assert!(props.contains_key("timeout_ms"), "timeout_ms missing: {}", spec.schema);
    let secs_desc = props["timeout_secs"]["description"].as_str().unwrap_or("");
    assert!(secs_desc.contains("TEA_VERIFY_TIMEOUT_SECS"), "{secs_desc}");
    assert!(secs_desc.contains("3600"), "max seconds must be advertised: {secs_desc}");
    assert!(secs_desc.contains("timeout_ms"), "precedence vs timeout_ms must be advertised: {secs_desc}");
    let ms_desc = props["timeout_ms"]["description"].as_str().unwrap_or("");
    assert!(ms_desc.contains("600000"), "max ms must be advertised: {ms_desc}");
    assert!(ms_desc.contains("300000") || ms_desc.contains("300"), "cargo default must be advertised: {ms_desc}");
}
