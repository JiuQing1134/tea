//! Startup / frame performance metrics (`crate::perf`) and large-file behaviour seen through
//! the headless UI harness.

use super::*;

use crate::app::{Tab, TabKind};

/// After one or more headless frames the snapshot exposes the frame counters and all three
/// startup milestones (fonts, app built, first draw).
#[test]
fn snapshot_exposes_frame_and_startup_metrics() {
    let mut h = Headless::new(1280.0, 800.0);
    let s = h.app.ui_snapshot();
    let frames = s["frames"].as_u64().expect("snapshot has a numeric `frames` counter");
    assert!(frames >= 1, "Headless::new already drew frames: {s}");
    assert!(s["frame_ms_last"].as_f64().is_some_and(|v| v >= 0.0), "frame_ms_last is non-negative: {s}");
    assert!(s["frame_ms_max"].as_f64().is_some_and(|v| v >= 0.0), "frame_ms_max is non-negative: {s}");
    assert!(s["frame_ms_avg"].as_f64().is_some_and(|v| v >= 0.0), "frame_ms_avg is non-negative: {s}");
    assert!(s["startup_fonts_ms"].as_f64().is_some_and(|v| v >= 0.0), "startup_fonts_ms is measured: {s}");
    assert!(s["startup_app_built_ms"].as_f64().is_some_and(|v| v >= 0.0), "startup_app_built_ms is measured: {s}");
    let first_draw = s["startup_first_draw_ms"].as_f64().expect("startup_first_draw_ms is measured after a drawn frame");
    assert!(first_draw >= 0.0, "startup_first_draw_ms is non-negative: {s}");
    assert!(s["frame_ms_max"].as_f64().unwrap_or(0.0) >= s["frame_ms_last"].as_f64().unwrap_or(0.0), "max >= last: {s}");

    // Every further drawn frame increments the counter and leaves the one-shot first-draw
    // latency untouched.
    h.step(vec![]);
    h.step(vec![]);
    let s2 = h.app.ui_snapshot();
    assert_eq!(s2["frames"].as_u64(), Some(frames + 2), "two drawn frames add exactly two to `frames`: {s2}");
    assert!(s2["frame_ms_last"].as_f64().is_some_and(|v| v >= 0.0), "frame_ms_last stays non-negative: {s2}");
    assert_eq!(s2["startup_first_draw_ms"].as_f64(), Some(first_draw), "startup_first_draw_ms is only captured on the first frame");
}

/// Pure parser for the `TEA_PERF` environment switch: `1` / `true` / `on` are truthy,
/// case-insensitive; everything else stays quiet.
#[test]
fn tea_perf_env_parse_accepts_truthy_values_only() {
    for raw in ["1", "true", "TRUE", "True", "on", "ON", "On", " true ", "\t1\n"] {
        assert!(crate::perf::parse_truthy(raw), "TEA_PERF={raw:?} should enable perf logging");
    }
    for raw in ["", "0", "false", "FALSE", "off", "OFF", "yes", "no", "2", "enable"] {
        assert!(!crate::perf::parse_truthy(raw), "TEA_PERF={raw:?} should keep perf logging disabled");
    }
}

/// A workspace file above the 512 KiB host read cap opens truncated and read-only through the
/// real `open_file` path: the editor shows the capped prefix, refuses edits and saves, draws a
/// frame without panicking, and the frame counter advances.
#[test]
fn large_file_opens_truncated_read_only_and_draws() {
    let ws = temp_dir("perf_large_ws");
    let mut text = String::with_capacity(640 * 1024);
    let mut i = 0usize;
    while text.len() < 600 * 1024 {
        text.push_str(&format!(
            "pub fn generated_line_{i:05}(value: usize) -> usize {{ value.wrapping_mul({}) + {i} }} // padding padding padding\n",
            i % 97 + 1
        ));
        i += 1;
    }
    let full_bytes = text.len() as u64;
    assert!(full_bytes > 512 * 1024, "generated file ({full_bytes} bytes) exceeds the 512 KiB read cap");
    std::fs::write(ws.join("huge.rs"), &text).unwrap();

    let mut h = Headless::new(1280.0, 800.0);
    let ws_canon = ws.canonicalize().unwrap();
    // Isolate from whatever settings/workspace the shared config dir loaded (tests run in
    // parallel): reset tabs, files and workspace for this test's own temp directory.
    h.app.settings.file_open_mode = "tabs".into();
    h.app.root_path = Some(ws_canon.clone());
    h.app.state.workspace = ws_canon.to_string_lossy().to_string();
    h.app.tabs = vec![Tab { id: "agent".into(), kind: TabKind::Agent, title: "Chat".into(), path: None }];
    h.app.active_tab = "agent".into();
    h.app.split_file = None;
    h.app.files.clear();
    h.app.close_confirm = None;
    h.app.sidebar_open = false;
    h.app.state.toasts.clear();

    h.app.open_file("huge.rs");
    assert_eq!(h.app.active_tab, "file:huge.rs", "opening the large file activates its editor tab");
    let buf = h.app.files.get("huge.rs").expect("large file buffer loaded");
    assert!(buf.truncated, "a file above the 512 KiB read cap is flagged truncated");
    assert_eq!(buf.content.len(), 512 * 1024, "the editor buffer holds exactly the capped prefix");
    assert_eq!(buf.size, full_bytes, "the buffer records the full on-disk byte size");
    assert!(buf.content.starts_with("pub fn generated_line_00000"), "the prefix of the file is displayed");
    assert!(buf.error.is_none(), "no read error: {:?}", buf.error);
    assert!(!buf.dirty, "a freshly opened truncated buffer is clean");

    // Drawing the truncated editor works (truncation hint, disabled TextEdit) and counts frames.
    let before = h.app.ui_snapshot()["frames"].as_u64().expect("frames counter present");
    h.step(vec![]);
    let after = h.app.ui_snapshot()["frames"].as_u64().expect("frames counter present");
    assert_eq!(after, before + 1, "drawing one frame of the truncated editor increments `frames` by one");
    h.step(vec![]);

    // Read-only: clicking inside the text area and typing never modifies the buffer.
    h.click(400.0, 200.0);
    h.text("x");
    h.text("y");
    let buf = h.app.files.get("huge.rs").expect("buffer still loaded");
    assert_eq!(buf.content.len(), 512 * 1024, "typed text never reaches a truncated (read-only) buffer");
    assert!(!buf.dirty, "the truncated buffer stays clean after synthetic typing");

    // Saving is refused (truncated buffers are read-only), leaving the file on disk untouched.
    h.app.save_file_path("huge.rs");
    assert!(
        h.app.state.toasts.iter().any(|t| t.level == "error" && t.text.contains("read-only")),
        "saving a truncated buffer reports the read-only refusal: {:?}",
        h.app.state.toasts.iter().map(|t| (&t.level, &t.text)).collect::<Vec<_>>()
    );
    assert_eq!(std::fs::metadata(ws.join("huge.rs")).unwrap().len(), full_bytes, "the file on disk is unchanged");

    let _ = std::fs::remove_dir_all(&ws);
}
