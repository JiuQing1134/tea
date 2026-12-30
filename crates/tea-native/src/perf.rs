//! Startup and per-frame performance metrics for the native app.
//!
//! Always collected (a few floating-point adds per frame) and exposed through
//! `NativeApp::ui_snapshot()` so headless tests and diagnostics can assert on them. Verbose
//! `PERF ...` log lines are printed only when the `TEA_PERF` environment variable is truthy
//! (`1` / `true` / `on`, case-insensitive) — quiet by default, useful for manually timing
//! real launches: `TEA_PERF=1 cargo run --release -p tea-native`.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Process start instant, set by [`mark_process_start`] as the first statement of `main()`.
static PROCESS_START: OnceLock<Instant> = OnceLock::new();

/// Record the process start instant. Call as the first statement of `main()`; calling it
/// again is a no-op (the first instant wins).
pub fn mark_process_start() {
    let _ = PROCESS_START.set(Instant::now());
}

/// Pure parser for the `TEA_PERF` switch: `1`, `true` or `on` (case-insensitive, surrounding
/// whitespace ignored) enable logging; everything else disables it.
pub fn parse_truthy(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on")
}

fn since_ms(start: Instant) -> f32 {
    start.elapsed().as_secs_f64() as f32 * 1000.0
}

/// Startup milestones and frame timings for one `NativeApp`.
#[derive(Debug, Clone)]
pub struct PerfMetrics {
    /// Snapshot of the process start instant (`None` when `mark_process_start` was never
    /// called, e.g. in unit tests that build the app directly).
    pub process_start: OnceLock<Instant>,
    /// When this app instance began construction (`with_ctx_in` entry).
    pub app_start: Instant,
    /// Time from `app_start` until fonts finished installing.
    pub fonts_ms: Option<f32>,
    /// Time from `app_start` until the app state finished building.
    pub app_built_ms: Option<f32>,
    /// Time from `app_start` until the first frame finished drawing.
    pub first_draw_ms: Option<f32>,
    /// Number of recorded frames (`ui::draw` calls).
    pub frames: u64,
    /// Duration of the most recent frame.
    pub last_frame_ms: f32,
    /// Duration of the slowest frame seen so far.
    pub max_frame_ms: f32,
    /// Sum of all frame durations.
    pub total_frame_ms: f64,
    /// Whether `TEA_PERF` enabled the `PERF app ...` log lines for this instance.
    pub log_enabled: bool,
}

impl PerfMetrics {
    pub fn new() -> Self {
        let log_enabled = std::env::var("TEA_PERF").map(|v| parse_truthy(&v)).unwrap_or(false);
        Self {
            process_start: PROCESS_START.clone(),
            app_start: Instant::now(),
            fonts_ms: None,
            app_built_ms: None,
            first_draw_ms: None,
            frames: 0,
            last_frame_ms: 0.0,
            max_frame_ms: 0.0,
            total_frame_ms: 0.0,
            log_enabled,
        }
    }

    /// Mark the end of font installation (`with_ctx_in`, right after `fonts::install`).
    pub fn mark_fonts_done(&mut self) {
        self.fonts_ms = Some(since_ms(self.app_start));
    }

    /// Mark the end of app construction (`with_ctx_in`, right before returning the app).
    pub fn mark_app_built(&mut self) {
        self.app_built_ms = Some(since_ms(self.app_start));
    }

    /// Record one drawn frame (`ui::draw`). Increments the frame counter, updates the
    /// last/max/total frame timings and captures `first_draw_ms` on the first frame.
    pub fn record_frame(&mut self, elapsed: Duration) {
        let ms = elapsed.as_secs_f64() * 1000.0;
        self.frames += 1;
        self.last_frame_ms = ms as f32;
        if self.last_frame_ms > self.max_frame_ms {
            self.max_frame_ms = self.last_frame_ms;
        }
        self.total_frame_ms += ms;
        let first = self.frames == 1;
        if first {
            self.first_draw_ms = Some(since_ms(self.app_start));
        }
        if self.log_enabled {
            if first {
                println!(
                    "PERF app startup: fonts={:.2}ms app_built={:.2}ms first_draw={:.2}ms first_frame={:.3}ms",
                    self.fonts_ms.unwrap_or(0.0),
                    self.app_built_ms.unwrap_or(0.0),
                    self.first_draw_ms.unwrap_or(0.0),
                    ms
                );
            }
            if self.frames.is_multiple_of(300) {
                println!("PERF app frames={} avg={:.3}ms max={:.3}ms", self.frames, self.avg_frame_ms(), self.max_frame_ms);
            }
        }
    }

    /// Average frame duration in milliseconds (`0.0` before any frame was recorded).
    fn avg_frame_ms(&self) -> f64 {
        if self.frames == 0 {
            0.0
        } else {
            self.total_frame_ms / self.frames as f64
        }
    }

    /// Milliseconds since `mark_process_start()` recorded the process start (`None` when it
    /// was never called).
    fn process_uptime_ms(&self) -> Option<f32> {
        self.process_start.get().map(|t| since_ms(*t))
    }

    /// Print a final summary on exit when `TEA_PERF` logging is enabled.
    pub fn log_summary(&self) {
        if !self.log_enabled {
            return;
        }
        println!(
            "PERF app summary: frames={} total={:.3}ms avg={:.3}ms max={:.3}ms fonts={}ms app_built={}ms first_draw={}ms uptime={}ms",
            self.frames,
            self.total_frame_ms,
            self.avg_frame_ms(),
            self.max_frame_ms,
            self.fonts_ms.map(|v| format!("{v:.2}")).unwrap_or_else(|| "n/a".into()),
            self.app_built_ms.map(|v| format!("{v:.2}")).unwrap_or_else(|| "n/a".into()),
            self.first_draw_ms.map(|v| format!("{v:.2}")).unwrap_or_else(|| "n/a".into()),
            self.process_uptime_ms().map(|v| format!("{v:.2}")).unwrap_or_else(|| "n/a".into()),
        );
    }

    /// JSON snapshot merged into `NativeApp::ui_snapshot()`: frame counters/timings plus the
    /// startup milestones (`null` until measured).
    pub fn snapshot(&self) -> Value {
        json!({
            "frames": self.frames,
            "frame_ms_last": self.last_frame_ms,
            "frame_ms_max": self.max_frame_ms,
            "frame_ms_avg": self.avg_frame_ms(),
            "startup_fonts_ms": self.fonts_ms.map(f64::from),
            "startup_app_built_ms": self.app_built_ms.map(f64::from),
            "startup_first_draw_ms": self.first_draw_ms.map(f64::from),
        })
    }
}

impl Default for PerfMetrics {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_truthy_accepts_documented_switches() {
        for raw in ["1", "true", "TRUE", "True", "on", "ON", "On", " true ", "\t1\n"] {
            assert!(parse_truthy(raw), "TEA_PERF value {raw:?} should enable logging");
        }
        for raw in ["", "0", "false", "FALSE", "off", "OFF", "yes", "no", "2", "on1", "enable"] {
            assert!(!parse_truthy(raw), "TEA_PERF value {raw:?} should leave logging disabled");
        }
    }

    #[test]
    fn record_frame_tracks_frames_and_startup_milestones() {
        let mut m = PerfMetrics::new();
        let fresh = m.snapshot();
        assert_eq!(fresh["frames"], 0);
        assert!(fresh["startup_fonts_ms"].is_null());
        assert!(fresh["startup_app_built_ms"].is_null());
        assert!(fresh["startup_first_draw_ms"].is_null());

        m.mark_fonts_done();
        m.mark_app_built();
        assert!(m.snapshot()["startup_fonts_ms"].as_f64().is_some_and(|v| v >= 0.0));
        assert!(m.snapshot()["startup_app_built_ms"].as_f64().is_some_and(|v| v >= 0.0));
        assert!(m.snapshot()["startup_first_draw_ms"].is_null(), "first_draw is only set once a frame is recorded");

        m.record_frame(Duration::from_millis(4));
        m.record_frame(Duration::from_millis(10));
        m.record_frame(Duration::from_millis(1));
        let s = m.snapshot();
        assert_eq!(s["frames"], 3);
        assert!((s["frame_ms_last"].as_f64().unwrap_or(0.0) - 1.0).abs() < 1e-6);
        assert!((s["frame_ms_max"].as_f64().unwrap_or(0.0) - 10.0).abs() < 1e-6);
        assert!((s["frame_ms_avg"].as_f64().unwrap_or(0.0) - 5.0).abs() < 1e-6);
        assert!(s["startup_first_draw_ms"].as_f64().is_some_and(|v| v >= 0.0));
    }
}
