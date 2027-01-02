//! Headless frame benchmarks for the native UI (ignored by default).
//!
//! Run in release with the shared target dir:
//! `cargo test --release --offline -p tea-native perf_bench -- --ignored --nocapture`
//!
//! Every scenario drives the real `ui::draw` through a synthetic `egui::Context` (no OS
//! window, mouse or keyboard) and an isolated temp config dir (`with_ctx_test`). The
//! harness settles one-shot startup workers, warms up a few frames (egui font/texture
//! caches), then samples `Instant::now()` around `ctx.run` and prints min/median/p90/max.

use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, vec2, Pos2, RawInput, Rect};
use serde_json::json;

use crate::app::{FileBuf, NativeApp, SettingsPage, Tab, TabKind};
use crate::state::Item;
use crate::ui;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea_perf_{tag}_{}_{nanos}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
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

struct Bench {
    ctx: egui::Context,
    app: NativeApp,
    time: f64,
    screen: Rect,
}

impl Bench {
    fn new(cfg: &Path) -> Self {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let app = NativeApp::with_ctx_test(&ctx, cfg.to_path_buf());
        let mut b = Self { ctx, app, time: 0.0, screen: Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0)) };
        b.settle();
        b
    }

    fn step(&mut self) {
        self.step_events(Vec::new());
    }

    fn step_events(&mut self, events: Vec<egui::Event>) {
        self.time += 1.0 / 60.0;
        let input = RawInput { screen_rect: Some(self.screen), time: Some(self.time), events, ..Default::default() };
        let out = self.ctx.run(input, |ctx| ui::draw(&mut self.app, ctx));
        black_box(out.shapes.len());
    }

    /// Click at `(x, y)` with synthetic pointer events (used to focus the editor widget).
    fn click(&mut self, x: f32, y: f32) {
        let p = egui::pos2(x, y);
        self.step_events(vec![egui::Event::PointerMoved(p)]);
        self.step_events(vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }]);
        self.step_events(vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]);
        self.step_events(Vec::new());
    }

    /// Let the one-shot startup skill-list worker finish and deliver its message before
    /// measuring, so its CPU/IO never overlaps the timed frames.
    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            self.step();
            if !self.app.skills.loading || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Two more frames after the results are in (list layout/galley warm-up).
        self.step();
        self.step();
    }

    fn measure(&mut self, label: &str, warmup: usize, frames: usize) {
        for _ in 0..warmup {
            self.step();
        }
        let mut samples: Vec<Duration> = Vec::with_capacity(frames);
        for _ in 0..frames {
            let t = Instant::now();
            self.step();
            samples.push(t.elapsed());
        }
        print_perf(label, samples);
    }

    /// Like `measure`, but each frame (warm-up and timed) also receives one synthetic text
    /// event — per-keystroke frames on the focused editor.
    fn measure_typed(&mut self, label: &str, warmup: usize, frames: usize, text: &str) {
        let chars: Vec<char> = text.chars().collect();
        assert!(!chars.is_empty(), "measure_typed needs a non-empty text pattern");
        for i in 0..warmup {
            self.step_events(vec![egui::Event::Text(chars[i % chars.len()].to_string())]);
        }
        let mut samples: Vec<Duration> = Vec::with_capacity(frames);
        for i in 0..frames {
            let ch = chars[(warmup + i) % chars.len()].to_string();
            let t = Instant::now();
            self.step_events(vec![egui::Event::Text(ch)]);
            samples.push(t.elapsed());
        }
        print_perf(label, samples);
    }
}

/// Sort `samples` and print the `PERF <label>: frames=N min=..ms median=..ms p90=..ms max=..ms`
/// line parsed by `cargo xtask perf-check`.
fn print_perf(label: &str, mut samples: Vec<Duration>) {
    samples.sort_unstable();
    let frames = samples.len();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let min = ms(samples[0]);
    let med = ms(samples[frames / 2]);
    let p90 = ms(samples[(frames * 9) / 10 - 1]);
    let max = ms(samples[frames - 1]);
    println!("PERF {label}: frames={frames} min={min:.3}ms median={med:.3}ms p90={p90:.3}ms max={max:.3}ms");
}

// ------------------------------------------------------------------ scenario 1: Agents settings page

#[test]
#[ignore]
fn bench_agents_page() {
    let cfg = TempDir::new("agents_cfg");
    let mut b = Bench::new(cfg.path());
    b.app.sidebar_open = false;
    b.app.settings_open = true;
    b.app.settings_page = SettingsPage::Agents;
    let path_entries = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).count()).unwrap_or(0);
    println!("PERF agents_page input: PATH entries={path_entries} catalog_agents={}", tea_agents::catalog::AGENT_CATALOG.len());
    b.measure("agents_page", 3, 30);
}

// ------------------------------------------------------------------ scenario 2: Diff tab + long event list

fn synth_diff(n: usize, changed: &[(usize, &str)]) -> String {
    let mut out = String::with_capacity(n * 90);
    for i in 1..=n {
        let line: String = match changed.iter().find(|(at, _)| *at == i) {
            Some((_, text)) => (*text).to_string(),
            None if i.is_multiple_of(7) => format!("    // context comment {i:04}: keep the surrounding block untouched while editing line {i}"),
            None => format!("    let value_{i:04}: usize = compute_something({i}) + {}; // context line {i}", i % 97),
        };
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn diff_events() -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
    let mut hist = Vec::with_capacity(2000);
    let mut live = Vec::with_capacity(2000);
    for seq in 1..=4000u64 {
        let ev = match seq % 10 {
            0 => {
                let path = if seq == 1500 { "src/big.rs".to_string() } else { format!("src/file_{seq}.rs") };
                json!({"seq": seq, "type": "file/changed", "data": {"call_id": format!("c{seq}"), "tool": "edit", "path": path, "handle": format!("h{seq}"), "existed": true}})
            }
            5 if seq > 20 => json!({"seq": seq, "type": "change/accepted", "data": {"path": format!("src/file_{}.rs", seq - 5)}}),
            1 => json!({"seq": seq, "type": "turn/started", "data": {"input": format!("prompt {seq}")}}),
            2 => {
                json!({"seq": seq, "type": "tool/call", "data": {"call_id": format!("c{seq}"), "name": "read", "args": {"path": format!("src/file_{}.rs", seq)}}})
            }
            3 => json!({"seq": seq, "type": "tool/result", "data": {"call_id": format!("c{seq}"), "status": "ok", "preview": format!("result {seq}")}}),
            4 => json!({"seq": seq, "type": "message/delta", "data": {"text": format!("streamed token {seq}")}}),
            6 => json!({"seq": seq, "type": "turn/ended", "data": {"outcome": "finished"}}),
            7 => json!({"seq": seq, "type": "message/completed", "data": {"text": format!("answer {seq}")}}),
            8 => json!({"seq": seq, "type": "tool/call", "data": {"call_id": format!("c{seq}"), "name": "shell", "args": {"command": "cargo test"}}}),
            _ => json!({"seq": seq, "type": "tool/result", "data": {"call_id": format!("c{seq}"), "status": "ok", "preview": format!("output {seq}")}}),
        };
        if seq <= 2000 {
            hist.push(ev);
        } else {
            live.push(ev);
        }
    }
    (hist, live)
}

#[test]
#[ignore]
fn bench_diff_tab() {
    let cfg = TempDir::new("diff_cfg");
    let mut b = Bench::new(cfg.path());
    b.app.sidebar_open = false;
    let (hist, live) = diff_events();
    b.app.history_events = hist;
    b.app.state.events = live;
    let changed_before: Vec<(usize, &str)> = vec![
        (120, "    let changed_0120: usize = old_formula(120) + 1; // edited block one"),
        (121, "    let next_0121: usize = old_formula(121) + 2; // edited block one"),
        (122, "    let tail_0122: usize = old_formula(122) + 3; // edited block one"),
        (400, "    let changed_0400: usize = old_formula(400) + 4; // edited block two"),
        (401, "    let next_0401: usize = old_formula(401) + 5; // edited block two"),
        (700, "    let changed_0700: usize = old_formula(700) + 6; // edited block three"),
        (701, "    let next_0701: usize = old_formula(701) + 7; // edited block three"),
        (702, "    let tail_0702: usize = old_formula(702) + 8; // edited block three"),
        (1000, "    let changed_1000: usize = old_formula(1000) + 9; // edited block four"),
        (1001, "    let next_1001: usize = old_formula(1001) + 10; // edited block four"),
        (1190, "    let changed_1190: usize = old_formula(1190) + 11; // edited block five"),
    ];
    let changed_after: Vec<(usize, &str)> = vec![
        (120, "    let changed_0120: usize = new_formula(120) * 2; // edited block one"),
        (121, "    let next_0121: usize = new_formula(121) * 3; // edited block one"),
        (122, "    let tail_0122: usize = new_formula(122) * 4; // edited block one"),
        (400, "    let changed_0400: usize = new_formula(400) * 5; // edited block two"),
        (401, "    let next_0401: usize = new_formula(401) * 6; // edited block two"),
        (700, "    let changed_0700: usize = new_formula(700) * 7; // edited block three"),
        (701, "    let next_0701: usize = new_formula(701) * 8; // edited block three"),
        (702, "    let tail_0702: usize = new_formula(702) * 9; // edited block three"),
        (1000, "    let changed_1000: usize = new_formula(1000) * 10; // edited block four"),
        (1001, "    let next_1001: usize = new_formula(1001) * 11; // edited block four"),
        (1190, "    let changed_1190: usize = new_formula(1190) * 12; // edited block five"),
    ];
    let before = synth_diff(1200, &changed_before);
    let after = synth_diff(1200, &changed_after);
    println!(
        "PERF diff_tab input: before_lines={} after_lines={} before_bytes={} after_bytes={} events={}",
        before.lines().count(),
        after.lines().count(),
        before.len(),
        after.len(),
        b.app.history_events.len() + b.app.state.events.len()
    );
    b.app.diff_before.insert("src/big.rs".into(), before);
    b.app.diff_after.insert("src/big.rs".into(), after);
    b.app.tabs.push(Tab { id: "diff:src/big.rs".into(), kind: TabKind::Diff, title: "Diff · big.rs".into(), path: Some("src/big.rs".into()) });
    b.app.active_tab = "diff:src/big.rs".into();
    b.measure("diff_tab", 3, 30);
}

// ------------------------------------------------------------------ scenario 3: Chat with big tool cards

fn numbered_preview(lines: &[String]) -> String {
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        out.push_str(&format!("{:>5}| {}\n", i + 1, line));
    }
    out
}

fn rust_source_lines(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            if i.is_multiple_of(9) {
                format!("pub fn handler_{i:04}(ctx: &mut Context, value: usize) -> Result<usize, Error> {{")
            } else if i % 9 == 8 {
                "}".to_string()
            } else {
                format!("    let step_{i:04}: usize = value.wrapping_mul({}) + ctx.offset({i}); // compute step {i}", i % 13 + 1)
            }
        })
        .collect()
}

fn json_source_lines(n: usize) -> Vec<String> {
    let mut lines = vec!["{".to_string()];
    for i in 0..n {
        let comma = if i + 1 == n { "" } else { "," };
        lines.push(format!("  \"field_{i:04}\": {{\"id\": {i}, \"label\": \"item number {i}\", \"enabled\": true, \"score\": {}.5}}{comma}", i % 100));
    }
    lines.push("}".to_string());
    lines
}

fn diff_preview_text(blocks: usize, lines_per_block: usize) -> String {
    let mut out = String::from("diff --git a/src/parser.rs b/src/parser.rs\n--- a/src/parser.rs\n+++ b/src/parser.rs\n");
    for b in 0..blocks {
        let base = b * lines_per_block;
        out.push_str(&format!("@@ -{},{} +{},{} @@ fn parse_{b}()\n", base + 1, lines_per_block, base + 1, lines_per_block));
        for i in 0..lines_per_block {
            let n = base + i;
            match i % 5 {
                0 => out.push_str(&format!("     let ctx_{n:04} = parser.borrow_context({n}); // context row\n")),
                1 => out.push_str(&format!("-    let old_{n:04} = legacy_parse(input, {n});\n")),
                2 => out.push_str(&format!("+    let new_{n:04} = modern_parse(input, {n})?;\n")),
                3 => out.push_str(&format!("     if ctx_{n:04}.is_empty() {{ return Ok(None); }}\n")),
                _ => out.push_str(&format!("+    ctx_{n:04}.record(modern_parse(input, {n})?);\n")),
            }
        }
    }
    out
}

fn plain_output_text(n: usize) -> String {
    let mut out = String::new();
    for i in 0..n {
        out.push_str(&format!("[{i:04}] compiled module src/module_{:03}.rs in {} ms ({} warnings, {} notes)\n", i % 200, 10 + i % 40, i % 3, i % 2));
    }
    out
}

fn markdown_preview_text(n: usize) -> String {
    let mut out = String::from("# Module overview\n\nThis document describes the module layout.\n\n");
    for i in 0..n {
        out.push_str(&format!("- **Item {i:03}**: call `crate::module_{i:03}::run()` with `value = {i}` and verify the result.\n"));
    }
    out
}

fn tool_items() -> Vec<(&'static str, Item)> {
    let rust_lines = rust_source_lines(190); // ~21 KB numbered read preview
    let json_lines = json_source_lines(90); // ~9 KB numbered JSON preview
    let diff_text = diff_preview_text(14, 12); // ~14 KB diff preview
    let plain = plain_output_text(150); // ~12 KB plain output
    let md = markdown_preview_text(110); // ~10 KB markdown preview
    let rust_prev = numbered_preview(&rust_lines);
    let json_prev = numbered_preview(&json_lines);
    println!(
        "PERF tool_cards input: cards=5 rust={}B json={}B diff={}B text={}B markdown={}B total={}B",
        rust_prev.len(),
        json_prev.len(),
        diff_text.len(),
        plain.len(),
        md.len(),
        rust_prev.len() + json_prev.len() + diff_text.len() + plain.len() + md.len()
    );
    vec![
        (
            "tool_card_code_rust_16kb",
            Item::Tool {
                call_id: "call-1".into(),
                name: "read".into(),
                args: json!({"path": "src/parser.rs"}),
                status: "ok".into(),
                preview: rust_prev,
                exit_code: None,
                duration_ms: 12,
                seq: 1,
                result_seq: 2,
            },
        ),
        (
            "tool_card_code_json_8kb",
            Item::Tool {
                call_id: "call-2".into(),
                name: "read".into(),
                args: json!({"path": "config/manifest.json"}),
                status: "ok".into(),
                preview: json_prev,
                exit_code: None,
                duration_ms: 4,
                seq: 3,
                result_seq: 4,
            },
        ),
        (
            "tool_card_diff_9kb",
            Item::Tool {
                call_id: "call-3".into(),
                name: "apply_patch".into(),
                args: json!({"path": "src/parser.rs"}),
                status: "ok".into(),
                preview: diff_text,
                exit_code: None,
                duration_ms: 21,
                seq: 5,
                result_seq: 6,
            },
        ),
        (
            "tool_card_text_11kb",
            Item::Tool {
                call_id: "call-4".into(),
                name: "shell".into(),
                args: json!({"command": "cargo build --offline"}),
                status: "ok".into(),
                preview: plain,
                exit_code: Some(0),
                duration_ms: 1540,
                seq: 7,
                result_seq: 8,
            },
        ),
        (
            "tool_card_markdown_10kb",
            Item::Tool {
                call_id: "call-5".into(),
                name: "read".into(),
                args: json!({"path": "docs/modules.md"}),
                status: "ok".into(),
                preview: numbered_preview(&md.lines().map(str::to_string).collect::<Vec<_>>()),
                exit_code: None,
                duration_ms: 3,
                seq: 9,
                result_seq: 10,
            },
        ),
    ]
}

#[test]
#[ignore]
fn bench_tool_cards() {
    let cfg = TempDir::new("tools_cfg");
    let mut b = Bench::new(cfg.path());
    b.app.sidebar_open = false;
    let items: Vec<Item> = tool_items().into_iter().map(|(_, item)| item).collect();
    b.app.state.items = items;
    b.measure("tool_cards", 3, 30);
}

/// Per-card micro-scenarios (one card per fresh app) so the full-frame tool_cards number can
/// be attributed to a specific preview kind.
#[test]
#[ignore]
fn bench_tool_cards_breakdown() {
    for (label, item) in tool_items() {
        let cfg = TempDir::new("tools_one_cfg");
        let mut b = Bench::new(cfg.path());
        b.app.sidebar_open = false;
        b.app.state.items = vec![item];
        b.measure(label, 2, 20);
    }
}

/// Control: the same window with no chat items (welcome screen + chrome + composer).
#[test]
#[ignore]
fn bench_control_empty_chat() {
    let cfg = TempDir::new("ctrl_cfg");
    let mut b = Bench::new(cfg.path());
    b.app.sidebar_open = false;
    b.measure("control_empty_chat", 3, 30);
}

// ------------------------------------------------------------------ scenario 4: Markdown chat with file links

fn md_doc(k: usize) -> String {
    let mut md = String::new();
    md.push_str(&format!("## Changes in module {k}\n\n"));
    md.push_str("We updated the parser and **verified** the output. See ");
    for j in 0..10 {
        if j == 5 {
            md.push_str(&format!("[the source](src/lib.rs#L{})", 10 + k + j));
        } else {
            md.push_str(&format!("`docs/a{}{}.md`", k, j));
        }
        if j < 9 {
            md.push_str(", ");
        }
    }
    md.push_str(".\n\n");
    for row in 0..3 {
        md.push_str(&format!("- Step {row}: run `cargo test` and inspect `docs/a{k}0.md:{}` for details on `value_{row}`.\n", 12 + row));
    }
    md.push_str("\n| check | status | notes |\n| --- | --- | --- |\n| build | ok | `cargo build --offline` clean |\n| tests | ok | all suites green |\n\n");
    for block in 0..2 {
        md.push_str("```rust\n");
        for i in 0..26 {
            md.push_str(&format!("pub fn part_{k}_{block}_{i:02}(input: &str) -> Option<usize> {{ if input.len() > {i} {{ Some({i}) }} else {{ None }} }}\n"));
        }
        md.push_str("```\n\n");
    }
    md.push_str(&format!("Done with module {k}. Refs: "));
    for j in 10..20 {
        md.push_str(&format!("`docs/a{}{}.md` ", k, j));
    }
    md.push_str("and some `missing_file.md` plus `cargo fmt`.\n");
    md
}

#[test]
#[ignore]
fn bench_markdown_chat() {
    let cfg = TempDir::new("md_cfg");
    let ws = TempDir::new("md_ws");
    std::fs::create_dir_all(ws.path().join("docs")).unwrap();
    std::fs::create_dir_all(ws.path().join("src")).unwrap();
    std::fs::write(ws.path().join("src/lib.rs"), "pub fn lib() {}\n").unwrap();
    for k in 0..4 {
        for j in 0..20 {
            std::fs::write(ws.path().join(format!("docs/a{k}{j}.md")), "# doc\n").unwrap();
        }
    }
    let mut b = Bench::new(cfg.path());
    b.app.sidebar_open = false;
    b.app.root_path = Some(ws.path().to_path_buf());
    let mut items = Vec::new();
    let mut total = 0usize;
    for k in 0..4 {
        let text = md_doc(k);
        total += text.len();
        items.push(Item::Assistant { seq: k as u64 + 1, text, reasoning: String::new(), usage: None, stop_reason: None, elapsed_ms: 0 });
    }
    println!("PERF markdown_chat input: messages=4 total_bytes={total} refs=4x20+4");
    b.app.state.items = items;
    b.measure("markdown_chat", 3, 30);
}

// ------------------------------------------------------------------ scenario 5: Editor idle on a 200 KB file

fn big_rust_source(target_bytes: usize) -> String {
    let mut out = String::with_capacity(target_bytes + 256);
    let mut i = 0usize;
    while out.len() < target_bytes {
        if i.is_multiple_of(11) {
            out.push_str(&format!("/// Documentation for the {i}-th generated handler in this module.\n"));
        }
        out.push_str(&format!("pub fn handler_{i:05}(ctx: &mut Context, value: usize) -> Result<usize, Error> {{\n"));
        out.push_str(&format!("    let normalized: usize = value.wrapping_mul({}) + ctx.offset(); // keep in sync with the caller\n", i % 17 + 3));
        out.push_str(&format!("    if normalized > {i} {{ return Err(Error::TooLarge(normalized)); }}\n"));
        out.push_str("    ctx.record(normalized);\n    Ok(normalized)\n}\n\n");
        i += 1;
    }
    out
}

#[test]
#[ignore]
fn bench_editor() {
    let cfg = TempDir::new("edit_cfg");
    let mut b = Bench::new(cfg.path());
    b.app.sidebar_open = false;
    let content = big_rust_source(200 * 1024);
    let bytes = content.len();
    let lines = content.lines().count();
    println!("PERF editor input: bytes={bytes} lines={lines}");
    open_editor_buffer(&mut b, &content);
    b.measure("editor_200kb_idle", 3, 30);
}

/// Seed the app with `content` as `src/big.rs` in tabs mode (the editor fills the main
/// column), mirroring `NativeApp::load_file`'s buffer shape for generated text.
fn open_editor_buffer(b: &mut Bench, content: &str) {
    let bytes = content.len();
    b.app.files.insert(
        "src/big.rs".into(),
        FileBuf {
            content: content.to_string(),
            original: content.to_string(),
            dirty: false,
            truncated: false,
            size: bytes as u64,
            error: None,
            office: None,
            jump: None,
        },
    );
    b.app.settings.file_open_mode = "tabs".into();
    b.app.tabs.push(Tab { id: "file:src/big.rs".into(), kind: TabKind::File, title: "big.rs".into(), path: Some("src/big.rs".into()) });
    b.app.active_tab = "file:src/big.rs".into();
}

// ------------------------------------------------------------------ scenario 5b: near-cap 500 KiB file (idle)

#[test]
#[ignore]
fn bench_editor_500kb_idle() {
    let cfg = TempDir::new("edit500_cfg");
    let mut b = Bench::new(cfg.path());
    b.app.sidebar_open = false;
    // Host read cap is 512 KiB; 500 KiB is the largest comfortable near-cap buffer.
    let content = big_rust_source(500 * 1024);
    let bytes = content.len();
    let lines = content.lines().count();
    println!("PERF editor_500kb_idle input: bytes={bytes} lines={lines} read_cap_bytes={}", 512 * 1024);
    open_editor_buffer(&mut b, &content);
    b.measure("editor_500kb_idle", 3, 30);
}

// ------------------------------------------------------------------ scenario 5c: per-keystroke frames on a 200 KB file

/// Synthetic keystrokes as realistic identifier characters (no newlines, which egui
/// delivers as `Key::Enter` rather than `Event::Text`).
const TYPING_PATTERN: &str = "abcdefghijklmnopqrstuvwxyz0123456789_";

#[test]
#[ignore]
fn bench_editor_200kb_typing() {
    let cfg = TempDir::new("edittype_cfg");
    let mut b = Bench::new(cfg.path());
    b.app.sidebar_open = false;
    let content = big_rust_source(200 * 1024);
    let bytes = content.len();
    let lines = content.lines().count();
    open_editor_buffer(&mut b, &content);
    b.step();
    b.step();
    // Focus the editor body: click inside the text area (right of the gutter, below the
    // title bar + top bar + editor header, left of the viewport edge).
    b.click(400.0, 200.0);
    let warmup = 3;
    let frames = 30;
    let typed = warmup + frames;
    println!("PERF editor_200kb_typing input: bytes={bytes} lines={lines} warmup={warmup} typed_frames={frames} chars={typed}");
    b.measure_typed("editor_200kb_typing", warmup, frames, TYPING_PATTERN);
    let after = b.app.files.get("src/big.rs").map(|f| f.content.len()).unwrap_or(0);
    let inserted = after.saturating_sub(bytes);
    assert_eq!(inserted, typed, "every synthetic text event must reach the focused editor (before={bytes}, after={after}, expected +{typed})");
    assert!(b.app.files.get("src/big.rs").is_some_and(|f| f.dirty), "typing marks the editor buffer dirty");
}

// ------------------------------------------------------------------ scenario 6: truncate_width microbench

/// Time `ui::truncate_width` on one label/font/width triple inside a single headless frame
/// (warm-up calls first so egui's galley cache is hot, like in a steady-state UI frame).
fn time_truncate(ctx: &egui::Context, name: &str, label: &str, font: egui::FontId, max_w: f32) {
    let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))), time: Some(1.0), ..Default::default() };
    let mut samples: Vec<f64> = Vec::new();
    let mut out_len = 0usize;
    let _ = ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let painter = ui.painter();
            for _ in 0..20 {
                out_len = ui::truncate_width(painter, black_box(label), font.clone(), max_w).chars().count();
            }
            let batch = 20usize;
            for _ in 0..25 {
                let t = Instant::now();
                for _ in 0..batch {
                    black_box(ui::truncate_width(painter, black_box(label), font.clone(), max_w));
                }
                samples.push(t.elapsed().as_secs_f64() * 1000.0 / batch as f64);
            }
        });
    });
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = samples.len();
    println!(
        "PERF truncate_width[{name}]: chars={} max_w={max_w} out_chars={out_len} calls={} min={:.4}ms median={:.4}ms p90={:.4}ms max={:.4}ms",
        label.chars().count(),
        n * 20,
        samples[0],
        samples[n / 2],
        samples[(n * 9) / 10 - 1],
        samples[n - 1]
    );
}

#[test]
#[ignore]
fn bench_truncate_width() {
    let ctx = egui::Context::default();
    ctx.set_pixels_per_point(1.0);
    let ascii: String = (0..1000usize).map(|i| if i.is_multiple_of(9) { ' ' } else { (b'a' + (i % 26) as u8) as char }).collect();
    let cjk: String = (0..1000).map(|i| char::from_u32(0x4e00 + (i % 500) as u32).unwrap_or('文')).collect();
    time_truncate(&ctx, "ascii_1000_w300", &ascii, egui::FontId::proportional(12.0), 300.0);
    time_truncate(&ctx, "ascii_1000_w1200", &ascii, egui::FontId::proportional(12.0), 1200.0);
    time_truncate(&ctx, "cjk_1000_w300", &cjk, egui::FontId::proportional(12.0), 300.0);
}

// ------------------------------------------------------------------ scenario 7: Agent Trace viewer

fn synth_trace_records(n: usize) -> Vec<tea_trace::TraceRecord> {
    use tea_trace::{CallRole, ModelRequest, ModelResponse, ToolCallView, ToolResultView, TraceRecord, TraceSource, TraceUsage};
    (0..n)
        .map(|i| {
            // Record 0 carries a large detail payload; the rest are medium rows.
            let msgs = if i == 0 { 80 } else { 16 };
            let messages: Vec<serde_json::Value> = (0..msgs)
                .map(|m| serde_json::json!({"role": if m % 2 == 0 { "user" } else { "assistant" }, "content": format!("trace message {m} in record {i}: {}", "context payload ".repeat(6))}))
                .collect();
            let tools: Vec<serde_json::Value> = (0..6).map(|t| serde_json::json!({"name": format!("tool_{t}"), "description": "tool schema description ".repeat(5), "input_schema": {"type": "object"}})).collect();
            TraceRecord {
                seq: i as u64 + 1,
                ts_ms: 1_700_000_000_000 + i as u64 * 1000,
                session_id: "ses_trace_bench".into(),
                source: TraceSource::Tea,
                role: if i % 5 == 0 { CallRole::Planner } else { CallRole::Main },
                role_label: None,
                user_input: Some(format!("user request {i} {}", "with some words ".repeat(4))),
                request: Some(ModelRequest { model: "deepseek-v4-pro".into(), system: "system prompt ".repeat(60), messages, tools, params: json!({"max_output_tokens": 8192}) }),
                response: Some(ModelResponse {
                    text: format!("answer {i}: {}", "needle ".repeat(8) + &"detail ".repeat(60)),
                    reasoning: Some("thinking step ".repeat(30)),
                    reasoning_signature: Some("sig".into()),
                    tool_calls: vec![ToolCallView { id: format!("call_{i}"), name: "read".into(), arguments: json!({"path": "src/lib.rs"}) }],
                    finish_reason: Some("tool_calls".into()),
                    usage: Some(TraceUsage { input_tokens: 1000, output_tokens: 100, cache_read_tokens: 500, cache_write_tokens: 10 }),
                }),
                tool_results: vec![ToolResultView { call_id: format!("call_{i}"), name: Some("read".into()), output: "tool output line\n".repeat(60), is_error: false }],
                note: None,
            }
        })
        .collect()
}

fn trace_bench_app(records: usize) -> (TempDir, Bench) {
    let cfg = TempDir::new("trace_cfg");
    let ws = TempDir::new("trace_ws");
    let session_dir = ws.path().join("ses_trace_bench");
    std::fs::create_dir_all(&session_dir).unwrap();
    let recs = synth_trace_records(records);
    let mut text = String::new();
    for r in &recs {
        text.push_str(&serde_json::to_string(r).unwrap());
        text.push('\n');
    }
    std::fs::write(session_dir.join("trace.jsonl"), text).unwrap();
    let mut b = Bench::new(cfg.path());
    b.app.sidebar_open = false;
    b.app.trace_window_open = true;
    b.app.trace_homes_override = Some((cfg.path().join("claude_home"), cfg.path().join("codex_home")));
    b.app.trace_sessions = vec![crate::trace_service::TraceSessionSummary {
        id: "ses_trace_bench".into(),
        source: tea_trace::TraceSource::Tea,
        label: "bench trace".into(),
        path: session_dir.to_string_lossy().into_owned(),
        record_count: recs.len(),
        updated_ms: 1,
    }];
    b.app.load_trace_session("ses_trace_bench");
    b.app.select_trace_record(0);
    (cfg, b)
}

#[test]
#[ignore]
fn bench_trace_view() {
    let (_cfg, mut b) = trace_bench_app(200);
    println!("PERF trace_view input: records={} query=<empty>", b.app.trace_records.len());
    b.measure("trace_view", 2, 20);
}

#[test]
#[ignore]
fn bench_trace_search() {
    let (_cfg, mut b) = trace_bench_app(200);
    b.app.trace_query = "needle".into();
    // Intentionally pre-populate `filter_cache`: this label budgets cached-filter
    // frame drawing, NOT cold trace search. Cold matcher semantics and short-
    // circuit parity are covered by `tea_trace::search` unit tests.
    let filtered = b.app.filtered_trace_records();
    println!("PERF trace_search input: records={} query=needle matches={}", b.app.trace_records.len(), filtered.len());
    b.measure("trace_search", 2, 20);
}
