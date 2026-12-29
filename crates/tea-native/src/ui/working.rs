//! "Working" indicator shared by the Agents timeline and Tea's chat busy rows: a compact
//! three-dot pulse that travels left → right (Claude-style, far smaller than the old 28 px
//! `egui::Spinner` arc) followed by a playful status phrase that rotates while work runs on.
//!
//! The pulse shape and phrase pick are pure functions of a clock value; the only state is
//! the busy-start timestamp in egui temp data (see [`busy_elapsed`]), which keeps the first
//! phrase on screen for a full beat. Nothing survives an app restart.

use std::time::Duration;

use eframe::egui::{pos2, vec2, Color32, Sense, Ui, WidgetInfo, WidgetType};

use crate::i18n::t;

/// English source strings; also the i18n keys translated in `i18n/remediation.json`.
/// Keep them short (they share a timeline row with the dots) and trail off with `…`.
pub const PHRASES: [&str; 12] = [
    "Racking my brain…",
    "Brain cells at full throttle…",
    "Cooking up something big…",
    "Wrestling with bugs…",
    "Waiting for a lightbulb moment…",
    "Busy as a bee…",
    "Don't rush me — sprinting…",
    "Running on caffeine…",
    "Hunting high and low for answers…",
    "The CPU is getting toasty…",
    "Thinking cap is on…",
    "Brewing a good idea…",
];

/// Number of dots in the pulse row.
const DOTS: usize = 3;
/// Radius of one dot in points (the `egui::Spinner` arc was drawn at radius ≈ 12 with a
/// 3 px stroke, which is what made the busy row look so heavy).
const DOT_RADIUS: f32 = 2.5;
/// Horizontal distance between neighbouring dot centres in points.
const DOT_STEP: f32 = 6.8;
/// Height of the widget slot; the row centres it on the label's line.
const SLOT_H: f32 = 14.0;
/// Seconds for one dot to complete a full dim → bright → dim pulse.
pub const PULSE_SECS: f64 = 1.25;
/// How much later (as a fraction of [`PULSE_SECS`]) the next dot reaches its peak; this
/// stagger is what makes the bright spot travel left → right across the three dots.
pub const PULSE_STAGGER: f64 = 0.18;
/// Opacity of a dot at the dim end of its pulse. Kept high enough (0.38) that the two
/// resting dots stay visible on every palette — the dim end of the old curve made the
/// whole indicator vanish for ~0.3 s per cycle on the light themes.
const DIM_ALPHA: f32 = 0.38;
/// Exponent that sharpens the cosine into a distinct leading dot without letting the
/// brightest dot drop away between waves (its trough stays above ~0.5 opacity).
const PULSE_SHARPEN: f64 = 1.25;
/// Seconds each playful phrase stays before the next one replaces it.
pub const PHRASE_SECS: f64 = 5.0;
/// Target interval between animation frames (~30 fps). `Context::request_repaint_after`
/// subtracts egui's predicted frame time (≈16.7 ms) from the delay, so [`dots`] adds it
/// back to actually wait one 33 ms step — about half the frames of the old
/// `egui::Spinner`, which asked for a repaint on every frame.
const FRAME_SECS: f64 = 1.0 / 30.0;

/// Opacity in `[DIM_ALPHA, 1.0]` of dot `i` at `time`: a sharpened cosine pulse whose peak
/// arrives at [`dot_peak_time`]`(i)`.
pub fn dot_alpha(time: f64, i: usize) -> f32 {
    let phase = ((time - dot_peak_time(i)) / PULSE_SECS).rem_euclid(1.0);
    let wave = 0.5 * (1.0 + (phase * std::f64::consts::TAU).cos());
    // Sharpen the cosine so the dim stretch stays long and one dot clearly leads the wave.
    let pulse = wave.powf(PULSE_SHARPEN) as f32;
    DIM_ALPHA + (1.0 - DIM_ALPHA) * pulse
}

/// Time (seconds after a pulse starts, modulo [`PULSE_SECS`]) at which dot `i` is brightest.
pub fn dot_peak_time(i: usize) -> f64 {
    i as f64 * PULSE_STAGGER * PULSE_SECS
}

/// Index into [`PHRASES`] to show at `time`. `offset` shifts the rotation (see
/// [`offset_for`]) so two indicators on screen don't cycle in lockstep.
pub fn phrase_index(time: f64, offset: usize) -> usize {
    let step = (time.max(0.0) / PHRASE_SECS) as usize;
    step.wrapping_add(offset) % PHRASES.len()
}

/// Stable rotation offset for a key (agent key / session id): FNV-1a 64-bit folded to the
/// phrase count. Same key → same starting phrase, different agents → different phrases.
pub fn offset_for(key: &str) -> usize {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (hash % PHRASES.len() as u64) as usize
}

/// The translated playful phrase to show at `time` for rotation `offset`.
pub fn phrase(time: f64, offset: usize) -> String {
    t(PHRASES[phrase_index(time, offset)])
}

/// Per-indicator busy clock kept in egui temp data: when the current busy stretch was
/// first drawn, and when it was last drawn (a row that stopped rendering for a while —
/// tab switched, agent deselected — must not resume mid-rotation).
#[derive(Clone, Copy)]
struct BusyClock {
    since: f64,
    seen: f64,
}

/// A stored busy clock whose row has not been drawn for this long is treated as stale and
/// restarts from the first phrase.
const BUSY_STALE_SECS: f64 = 3.0;

/// Seconds the busy indicator identified by `key` has been running, anchored to the first
/// frame it was drawn so the first phrase always gets a full rotation beat (unlike the raw
/// app clock, which can flip the phrase a few milliseconds after the row appears). The
/// clock lives in egui temp data; call [`reset_busy`] once the row is no longer busy.
pub fn busy_elapsed(ctx: &eframe::egui::Context, key: impl std::hash::Hash, time: f64) -> f64 {
    let id = eframe::egui::Id::new(("tea-working-since", key));
    let clock = ctx.data_mut(|d| {
        let clock = d.get_temp_mut_or_insert_with(id, || BusyClock { since: time, seen: time });
        if time - clock.seen > BUSY_STALE_SECS || time < clock.seen {
            clock.since = time;
        }
        clock.seen = time;
        *clock
    });
    (time - clock.since).max(0.0)
}

/// Forget the busy clock recorded for `key` (its row left the busy state), so the next
/// busy stretch starts its phrase rotation from the beginning again. egui's temp map keys
/// entries by `(Id, TypeId)`, so this must remove the exact stored type — [`BusyClock`].
pub fn reset_busy(ctx: &eframe::egui::Context, key: impl std::hash::Hash) {
    let id = eframe::egui::Id::new(("tea-working-since", key));
    ctx.data_mut(|d| {
        d.remove::<BusyClock>(id);
    });
}

/// Allocate and paint the compact three-dot pulse in `color`, brightness driven by egui's
/// clock. While visible it schedules its own ~30 fps follow-up frames, so the pulse and
/// the rotating phrase in [`phrase`] keep moving without extra repaint plumbing.
pub fn dots(ui: &mut Ui, color: Color32) {
    let size = vec2(DOT_STEP * (DOTS - 1) as f32 + DOT_RADIUS * 2.0, SLOT_H);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    // Stable accessible name: screen readers hear "Working…" while sighted users get the
    // rotating playful phrase beside the dots.
    response.widget_info(|| WidgetInfo::labeled(WidgetType::ProgressIndicator, true, t("Working…")));
    if !ui.is_rect_visible(rect) {
        return;
    }
    let time = ui.input(|i| i.time);
    let predicted_dt = f64::from(ui.input(|i| i.predicted_dt));
    for i in 0..DOTS {
        let center = pos2(rect.left() + DOT_RADIUS + i as f32 * DOT_STEP, rect.center().y);
        let opacity = (dot_alpha(time, i) * 255.0).round().clamp(0.0, 255.0) as u8;
        ui.painter().circle_filled(center, DOT_RADIUS, super::alpha(color, opacity));
    }
    ui.ctx().request_repaint_after(Duration::from_secs_f64(FRAME_SECS + predicted_dt));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_are_unique_short_and_trail_off() {
        let mut seen = std::collections::BTreeSet::new();
        for phrase in PHRASES {
            assert!(seen.insert(phrase), "duplicate phrase {phrase:?}");
            assert!(phrase.ends_with('…'), "phrase {phrase:?} should trail off with an ellipsis");
            assert!(phrase.chars().count() <= 40, "phrase {phrase:?} is too long for a timeline row");
        }
    }

    #[test]
    fn dot_pulse_stays_in_band_and_travels_left_to_right() {
        for step in 0..400 {
            let time = step as f64 * 0.017;
            for i in 0..DOTS {
                let a = dot_alpha(time, i);
                assert!((DIM_ALPHA..=1.0).contains(&a), "dot {i} at {time:.3}s: {a}");
            }
        }
        // Peaks arrive in order — left, middle, right — and beat both neighbours there.
        for i in 0..DOTS {
            let peak = dot_peak_time(i);
            assert!((dot_alpha(peak, i) - 1.0).abs() < 1e-6, "dot {i} peaks at {peak:.3}s");
            for j in 0..DOTS {
                if j != i {
                    assert!(dot_alpha(peak, i) > dot_alpha(peak, j), "dot {i} leads at its peak ({peak:.3}s)");
                }
            }
        }
        // At t = 0 the left dot leads the wave.
        assert!(dot_alpha(0.0, 0) > dot_alpha(0.0, 1) && dot_alpha(0.0, 1) > dot_alpha(0.0, 2));
    }

    #[test]
    fn phrase_rotation_wraps_and_varies_by_offset() {
        let n = PHRASES.len();
        assert_eq!(phrase_index(0.0, 0), 0);
        assert_eq!(phrase_index(PHRASE_SECS - 1e-6, 0), 0);
        assert_eq!(phrase_index(PHRASE_SECS + 1e-6, 0), 1);
        assert_eq!(phrase_index(PHRASE_SECS * n as f64 + 0.1, 0), 0, "rotation wraps after a full cycle");
        // Every step advances to the next phrase — consecutive steps never repeat one.
        for k in 0..(2 * n) {
            let time = PHRASE_SECS * (k as f64 + 0.5);
            assert_eq!((phrase_index(time, 3) + 1) % n, phrase_index(time + PHRASE_SECS, 3));
        }
        assert_eq!(offset_for("claude:cc1"), offset_for("claude:cc1"), "offset is stable for a key");
        let offsets: std::collections::BTreeSet<usize> = ["claude:cc1", "tea", "session-2", "agent-b"].iter().map(|k| offset_for(k)).collect();
        assert_eq!(offsets.len(), 4, "different keys spread across the phrase list: {offsets:?}");
        assert!(offsets.iter().all(|o| *o < n), "offsets stay inside the phrase list");
    }

    #[test]
    fn busy_elapsed_anchors_to_first_frame_and_resets() {
        let ctx = eframe::egui::Context::default();
        let key = ("agent", "claude:cc1");
        assert_eq!(busy_elapsed(&ctx, key, 100.0), 0.0, "the first busy frame starts the beat");
        assert!((busy_elapsed(&ctx, key, 102.5) - 2.5).abs() < 1e-9);
        assert_eq!(busy_elapsed(&ctx, ("agent", "codex:cx1"), 100.0), 0.0, "each key has its own start");
        // A row that was hidden for a while (tab switch / agent deselected) restarts the beat
        // instead of resuming mid-rotation.
        assert_eq!(busy_elapsed(&ctx, key, 110.0), 0.0, "a long gap since the last drawn frame restarts the beat");
        assert!((busy_elapsed(&ctx, key, 111.0) - 1.0).abs() < 1e-9);
        reset_busy(&ctx, key);
        // Immediately after the reset (no stale gap to lean on) the clock must be gone: egui
        // temp data is keyed by (Id, TypeId), so removing the wrong type would leave it here.
        assert_eq!(busy_elapsed(&ctx, key, 111.5), 0.0, "reset_busy clears the stored clock immediately");
        assert!((busy_elapsed(&ctx, key, 113.0) - 1.5).abs() < 1e-9);
    }
}
