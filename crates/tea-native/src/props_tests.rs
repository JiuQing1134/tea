//! Crate-level property tests for pure/state modules: diff timeout (BUG-007), first-run
//! provider (BUG-059), selection/palette contrast (BUG-078/079), paste tracker (BUG-087),
//! DIB decoding (BUG-088), context-window parser (BUG-090), provider picker options
//! (BUG-091) and cross-viewport window raises (BUG-107).

use eframe::egui::{self, Color32, Pos2, RawInput, Rect};
use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::app::ProfileView;
use crate::images::{decode_dib_to_rgba, paste_signals, PasteSignals, PasteTracker, MAX_CLIPBOARD_DIM};
use crate::settings;
use crate::theme::{Palette, ThemeId};
use crate::ui::chat::{configured_provider_options, provider_picker_options};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn fs_cfg() -> ProptestConfig {
    ProptestConfig { cases: 20, max_shrink_iters: 1_024, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("tea_native_props_{tag}_{}_{}_{}", std::process::id(), nanos, n));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// =====================================================================
// BUG-007: Changes timeout guard clears a stuck loading spinner
// =====================================================================

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-007: the Changes view's 30 s timeout guard clears `loading` and surfaces an error
    /// only for a non-pending request whose elapsed time reached CHANGES_TIMEOUT; younger
    /// requests, pending re-requests, non-loading states and the no-start-time state are
    /// left untouched.
    #[test]
    fn prop_bug_007_changes_timeout_clears_only_stale_non_pending_loading(
        loading in any::<bool>(),
        pending in any::<bool>(),
        age_secs in prop::option::of(0u64..=45),
        error_before in any::<bool>(),
    ) {
        let tmp = TempDir::new("timeout");
        let cfg = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let ctx = egui::Context::default();
        let mut app = crate::app::NativeApp::with_ctx_test(&ctx, cfg);
        app.changes.loading = loading;
        app.changes.pending = pending;
        app.changes.loading_since = age_secs.map(|s| Instant::now() - Duration::from_secs(s) - Duration::from_millis(250));
        app.changes.error = error_before.then(|| "old error".to_string());
        // Ensure the lower bound on elapsed time is unambiguous at the 30 s boundary.
        let aged_out = age_secs.is_some_and(|s| (s as f64 + 0.25) >= crate::app::CHANGES_TIMEOUT.as_secs_f64());
        let had_error = app.changes.error.clone();
        app.check_changes_timeout();
        if loading && !pending && aged_out {
            assert!(!app.changes.loading, "stale loading flag must be cleared");
            assert!(app.changes.loading_since.is_none(), "start time is cleared with the spinner");
            let err = app.changes.error.clone().unwrap_or_default();
            assert!(!err.is_empty(), "timeout surfaces an error instead of an endless spinner");
            assert_ne!(Some(err), had_error);
        } else {
            assert_eq!(app.changes.loading, loading, "non-stale states keep their loading flag");
            assert_eq!(app.changes.loading_since.is_some(), age_secs.is_some(), "start time untouched");
            assert_eq!(app.changes.error, had_error, "error untouched");
        }
    }
}

// =====================================================================
// BUG-059: first-run provider precedence
// =====================================================================

proptest! {
    #![proptest_config(fs_cfg())]

    /// BUG-059: `first_run_provider` resolves the initial provider exclusively by the
    /// documented precedence: first saved profile WITH a non-blank key > the user config's
    /// provider when its env key is present > DEEPSEEK/TEA env → deepseek > ANTHROPIC env →
    /// anthropic > "" (unconfigured). Blank env/config values count as unset, profiles
    /// without a key never win, and the result is deterministic.
    #[test]
    fn prop_bug_059_first_run_provider_follows_documented_precedence(
        profile_keys in prop::collection::vec(prop_oneof![Just(String::new()), Just("   ".to_string()), "[a-z0-9]{1,8}".prop_map(|s| format!("sk-{s}"))], 0..=3),
        config_provider in prop::option::of(prop::sample::select(vec!["deepseek", "anthropic", "openai-compatible", "unknown-provider"])),
        env_codes in prop::array::uniform4(0u8..3),
    ) {
        let tmp = TempDir::new("first_run");
        let cfg = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let profiles: Vec<tea_host::providers::ProviderProfile> = profile_keys
            .iter()
            .enumerate()
            .map(|(i, key)| tea_host::providers::ProviderProfile {
                id: format!("prv_{i}"),
                name: format!("Relay {i}"),
                kind: "openai".into(),
                base_url: "https://relay.test/v1".into(),
                api_key: key.clone(),
                ..Default::default()
            })
            .collect();
        if !profiles.is_empty() {
            tea_host::providers::save_profiles(&cfg, &profiles).unwrap();
        }
        if let Some(p) = config_provider {
            std::fs::write(tea_config::user_config_path(&cfg), format!("provider = \"{p}\"\n")).unwrap();
        }
        // env_codes: [TEA, DEEPSEEK, ANTHROPIC, OPENAI]: 0 unset, 1 non-blank, 2 blank.
        let env = move |k: &str| -> Option<String> {
            let idx = match k {
                "TEA_API_KEY" => 0,
                "DEEPSEEK_API_KEY" => 1,
                "ANTHROPIC_API_KEY" => 2,
                "OPENAI_API_KEY" => 3,
                _ => return None,
            };
            match env_codes[idx] {
                1 => Some("sk-env".to_string()),
                2 => Some("   ".to_string()),
                _ => None,
            }
        };
        let has_env = |keys: &[&str]| keys.iter().any(|k| env(k).is_some_and(|v| !v.trim().is_empty()));

        // Independent oracle for the documented precedence.
        let expected = if let Some(p) = profiles.iter().find(|p| !p.api_key.trim().is_empty()) {
            format!("profile:{}", p.id)
        } else {
            let mut chosen: Option<String> = None;
            if let Some(p) = config_provider {
                let ready = match p {
                    "deepseek" => has_env(&["TEA_API_KEY", "DEEPSEEK_API_KEY"]),
                    "anthropic" => has_env(&["TEA_API_KEY", "ANTHROPIC_API_KEY"]),
                    "openai-compatible" => has_env(&["TEA_API_KEY", "OPENAI_API_KEY", "DEEPSEEK_API_KEY"]),
                    _ => false,
                };
                if ready {
                    chosen = Some(p.to_string());
                }
            }
            if chosen.is_none() {
                if has_env(&["TEA_API_KEY", "DEEPSEEK_API_KEY"]) {
                    chosen = Some("deepseek".into());
                } else if has_env(&["ANTHROPIC_API_KEY"]) {
                    chosen = Some("anthropic".into());
                }
            }
            chosen.unwrap_or_default()
        };

        let got = settings::first_run_provider(&cfg, env);
        assert_eq!(&got, &expected, "profiles={:?} config={config_provider:?} env={env_codes:?}", profile_keys);
        assert_eq!(settings::first_run_provider(&cfg, env), got.clone(), "deterministic");

        if let Some(id) = got.strip_prefix("profile:") {
            let p = profiles.iter().find(|p| p.id == id).expect("returned profile must exist");
            assert!(!p.api_key.trim().is_empty(), "a profile without a key must never be chosen");
        } else if got == "deepseek" {
            assert!(has_env(&["TEA_API_KEY", "DEEPSEEK_API_KEY"]));
        } else if got == "anthropic" {
            if config_provider == Some("anthropic") {
                assert!(has_env(&["TEA_API_KEY", "ANTHROPIC_API_KEY"]), "config provider anthropic requires its env key");
            } else {
                assert!(has_env(&["ANTHROPIC_API_KEY"]) && !has_env(&["TEA_API_KEY", "DEEPSEEK_API_KEY"]), "anthropic fallback needs ANTHROPIC_API_KEY and no DeepSeek/TEA key");
            }
        } else if got == "openai-compatible" {
            assert_eq!(config_provider, Some("openai-compatible"));
            assert!(has_env(&["TEA_API_KEY", "OPENAI_API_KEY", "DEEPSEEK_API_KEY"]));
        } else {
            assert_eq!(got, "", "only the empty string means unconfigured");
            assert!(profiles.iter().all(|p| p.api_key.trim().is_empty()), "unconfigured only with no keyed profile");
            assert!(!has_env(&["TEA_API_KEY", "DEEPSEEK_API_KEY"]), "unconfigured only when no DeepSeek/TEA env key is set");
            assert!(!has_env(&["ANTHROPIC_API_KEY"]), "unconfigured only when no Anthropic env key is set");
            if config_provider == Some("openai-compatible") {
                assert!(!has_env(&["OPENAI_API_KEY"]), "openai-compatible config without OPENAI_API_KEY cannot be ready");
            }
        }
        drop(tmp);
    }
}

// =====================================================================
// BUG-078 / BUG-079: selection highlight and palette WCAG AA contrast
// =====================================================================

fn luminance(color: Color32) -> f64 {
    fn linear(channel: u8) -> f64 {
        let channel = channel as f64 / 255.0;
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(color.r()) + 0.7152 * linear(color.g()) + 0.0722 * linear(color.b())
}

fn contrast(a: Color32, b: Color32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Normal-text foreground/background pair `id` for one palette. The first 13 pairs are
/// the ones the app's body text/semantic chips use; the extra pairs cover surfaces text is
/// drawn on across the Markdown/chat/editor chrome.
fn text_surface_pair(pal: &Palette, id: usize) -> (&'static str, Color32, Color32) {
    let white = Color32::WHITE;
    match id % 25 {
        0 => ("text/surface", pal.text, pal.surface),
        1 => ("secondary/surface", pal.text_2, pal.surface),
        2 => ("muted/surface_2", pal.muted, pal.surface_2),
        3 => ("placeholder/surface_2", pal.placeholder, pal.surface_2),
        4 => ("primary ink/soft", pal.primary_ink, pal.primary_soft),
        5 => ("primary ink/selected", pal.primary_ink, pal.selected),
        6 => ("success/soft", pal.success, pal.success_soft),
        7 => ("warning/soft", pal.warning, pal.warning_soft),
        8 => ("danger/soft", pal.danger, pal.danger_soft),
        9 => ("violet/soft", pal.violet, pal.violet_soft),
        10 => ("titlebar secondary", pal.titlebar_muted, pal.titlebar),
        11 => ("user bubble", white, pal.user_bubble),
        12 => ("primary button", white, pal.primary),
        13 => ("text/canvas", pal.text, pal.canvas),
        14 => ("text/assistant bubble", pal.text, pal.assistant_bubble),
        15 => ("text/code bg", pal.text, pal.code_bg),
        16 => ("text/surface_2", pal.text, pal.surface_2),
        17 => ("secondary/canvas", pal.text_2, pal.canvas),
        18 => ("secondary/assistant bubble", pal.text_2, pal.assistant_bubble),
        19 => ("muted/surface", pal.muted, pal.surface),
        20 => ("muted/canvas", pal.muted, pal.canvas),
        21 => ("muted/assistant bubble", pal.muted, pal.assistant_bubble),
        22 => ("primary ink/surface", pal.primary_ink, pal.surface),
        23 => ("primary ink/code bg", pal.primary_ink, pal.code_bg),
        _ => ("brand ink/titlebar", pal.brand_ink, pal.titlebar),
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-078: every bundled theme's text-selection highlight is an opaque deep block with
    /// opaque white glyphs at WCAG AA contrast (>= 4.5:1), distinct from the pale normal
    /// surfaces (or pure black in the OLED theme) and never the old pale tint.
    #[test]
    fn prop_bug_078_selection_highlight_is_opaque_deep_and_high_contrast(theme_idx in 0usize..ThemeId::ALL.len()) {
        let theme = ThemeId::ALL[theme_idx % ThemeId::ALL.len()];
        let pal = theme.palette();
        let v = pal.visuals();
        let bg = v.selection.bg_fill;
        let fg = v.selection.stroke.color;
        assert_eq!(bg.a(), 255, "{theme:?}: selection block is opaque");
        assert_eq!(fg.a(), 255, "{theme:?}: selection glyph colour is opaque");
        assert_eq!(fg, Color32::WHITE, "{theme:?}: selected text draws white");
        assert_ne!(fg, bg, "{theme:?}: selection foreground and background differ");
        let ratio = contrast(fg, bg);
        assert!(ratio >= 4.5, "{theme:?}: selection contrast {ratio:.2}:1 below WCAG AA 4.5:1");
        if pal.dark {
            assert_eq!(bg, Color32::BLACK, "{theme:?}: dark theme uses the pure-black block");
            assert!(ratio >= 7.0, "{theme:?}: white on black has AAA contrast");
        } else {
            assert!(contrast(bg, pal.surface) >= 3.0, "{theme:?}: the deep block stands out from the normal surface");
            assert_ne!(bg, pal.primary_soft, "{theme:?}: selection is not the old pale tint");
            assert_ne!(bg, pal.selected, "{theme:?}: selection differs from row selection");
            assert_ne!(bg, pal.surface_2, "{theme:?}: selection differs from the input background");
        }
    }

    /// BUG-079: every bundled palette meets WCAG AA (>= 4.5:1) for every normal-text pair
    /// used by the chat body, Markdown rendering, bubbles, buttons and semantic chips.
    #[test]
    fn prop_bug_079_palette_text_pairs_meet_wcag_aa(theme_idx in 0usize..ThemeId::ALL.len(), pair_id in 0usize..25) {
        let theme = ThemeId::ALL[theme_idx % ThemeId::ALL.len()];
        let pal = theme.palette();
        let (label, fg, bg) = text_surface_pair(pal, pair_id);
        let ratio = contrast(fg, bg);
        assert!(ratio >= 4.5, "{} {label}: {ratio:.2}:1 is below WCAG AA 4.5:1 (fg {fg:?} on {bg:?})", theme.id());
        // The danger button's contrasting foreground also meets AA on every theme.
        let danger_fg = if pal.dark { pal.canvas } else { Color32::WHITE };
        let danger_ratio = contrast(danger_fg, pal.danger);
        assert!(danger_ratio >= 4.5, "{} danger button: {danger_ratio:.2}:1", theme.id());
    }
}

// =====================================================================
// BUG-087: paste signals + PasteTracker state machine
// =====================================================================

fn key_ev(key: egui::Key, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-087: `paste_signals` classifies arbitrary event batches exactly: Paste events,
    /// Ctrl/Cmd+V presses (non-Alt), plain `v` presses, V releases with/without modifiers,
    /// and (on Windows only) Shift+Insert releases. Alt-modified V never counts; unrelated
    /// keys and text events are ignored.
    #[test]
    fn prop_bug_087_paste_signals_scan_matches_event_semantics(ops in prop::collection::vec(0u8..14, 0..=10)) {
        let ctrl = egui::Modifiers::CTRL;
        let cmd = egui::Modifiers::COMMAND;
        let none = egui::Modifiers::NONE;
        let alt_ctrl = egui::Modifiers { alt: true, ..egui::Modifiers::CTRL };
        let mut events = Vec::new();
        for op in &ops {
            match op {
                0 => events.push(egui::Event::Paste("text".into())),
                1 => events.push(key_ev(egui::Key::V, true, ctrl)),
                2 => events.push(key_ev(egui::Key::V, true, cmd)),
                3 => events.push(key_ev(egui::Key::V, true, egui::Modifiers { ctrl: true, command: true, ..Default::default() })),
                4 => events.push(key_ev(egui::Key::V, true, none)),
                5 => events.push(key_ev(egui::Key::V, true, alt_ctrl)),
                6 => events.push(key_ev(egui::Key::V, false, ctrl)),
                7 => events.push(key_ev(egui::Key::V, false, none)),
                8 => events.push(key_ev(egui::Key::V, false, cmd)),
                9 => events.push(key_ev(egui::Key::V, false, alt_ctrl)),
                10 => events.push(key_ev(egui::Key::Insert, false, egui::Modifiers::SHIFT)),
                11 => events.push(key_ev(egui::Key::Insert, true, egui::Modifiers::SHIFT)),
                12 => events.push(egui::Event::Text("v".into())),
                _ => events.push(key_ev(egui::Key::C, true, ctrl)),
            }
        }
        let mut want = PasteSignals::default();
        for ev in &events {
            match ev {
                egui::Event::Paste(_) => want.paste_event = true,
                egui::Event::Key { key: egui::Key::V, pressed: true, modifiers, .. } if !modifiers.alt => {
                    if modifiers.ctrl || modifiers.command {
                        want.key_down = true;
                    } else {
                        want.plain_v_down = true;
                    }
                }
                egui::Event::Key { key: egui::Key::V, pressed: false, modifiers, .. } if !modifiers.alt => {
                    want.v_up_any = true;
                    if modifiers.ctrl || modifiers.command {
                        want.key_up = true;
                    } else {
                        want.v_up_unmodified = true;
                    }
                }
                egui::Event::Key { key: egui::Key::Insert, pressed: false, modifiers, .. } if cfg!(target_os = "windows") && modifiers.shift && !modifiers.alt => {
                    want.key_up = true;
                }
                _ => {}
            }
        }
        assert_eq!(paste_signals(&events), want, "ops={ops:?}");
    }
}

/// A gesture in the paste-tracker model: each expands into a short frame sequence with
/// known expected image-attach attempts (count, and whether each is press- or release-frame).
#[derive(Clone, Copy, Debug)]
struct Expect {
    attempts: usize,
    press_frames: usize,
    release_frames: usize,
}

fn run_gesture(tracker: &mut PasteTracker, gesture: u8, now: &mut f64) -> Expect {
    let ctrl = egui::Modifiers::CTRL;
    let none = egui::Modifiers::NONE;
    let mut attempts: Vec<bool> = Vec::new();
    let mut step =
        |tracker: &mut PasteTracker, focused: bool, mods: &egui::Modifiers, events: Vec<egui::Event>, now: &mut f64| -> Option<crate::images::PasteStep> {
            *now += 0.05;
            let sig = paste_signals(&events);
            let st = tracker.step(focused, mods, sig, *now);
            if let Some(s) = st {
                attempts.push(s.press_frame);
                let attached = gesture != 7; // gesture 7 simulates a text-only clipboard where attach fails
                tracker.note_result(s, attached, sig);
            }
            st
        };
    match gesture {
        0 => {
            // Order A: Ctrl held; V press swallowed; V release with Ctrl still held; Ctrl up.
            step(tracker, true, &ctrl, vec![], now);
            step(tracker, true, &ctrl, vec![key_ev(egui::Key::V, false, ctrl)], now);
            step(tracker, true, &none, vec![], now);
        }
        1 => {
            // Order B: Ctrl down, Ctrl released before V, then bare V release within TTL.
            step(tracker, true, &ctrl, vec![], now);
            step(tracker, true, &none, vec![], now);
            step(tracker, true, &none, vec![key_ev(egui::Key::V, false, none)], now);
        }
        2 => {
            // Stale Ctrl: release arrives after the 1 s chord window → no paste.
            step(tracker, true, &ctrl, vec![], now);
            step(tracker, true, &none, vec![], now);
            *now += 1.5;
            step(tracker, true, &none, vec![key_ev(egui::Key::V, false, none)], now);
        }
        3 => {
            // Plain typing 'v' (down then up) never pastes, even right after a Ctrl chord.
            step(tracker, true, &ctrl, vec![], now);
            step(tracker, true, &none, vec![], now);
            step(tracker, true, &none, vec![key_ev(egui::Key::V, true, none)], now);
            step(tracker, true, &none, vec![key_ev(egui::Key::V, false, none)], now);
        }
        4 => {
            // Text+image clipboard: Event::Paste press plus auto-repeat frames and the
            // matching release; two chords → exactly two press-frame attach attempts.
            step(tracker, true, &ctrl, vec![egui::Event::Paste("hello".into())], now);
            step(tracker, true, &ctrl, vec![egui::Event::Paste("hello".into()), key_ev(egui::Key::V, true, ctrl)], now);
            step(tracker, true, &ctrl, vec![key_ev(egui::Key::V, true, ctrl)], now);
            step(tracker, true, &ctrl, vec![key_ev(egui::Key::V, false, ctrl)], now);
            step(tracker, true, &ctrl, vec![egui::Event::Paste("world".into())], now);
            step(tracker, true, &ctrl, vec![key_ev(egui::Key::V, false, ctrl)], now);
        }
        5 => {
            // Not focused: no attach for either a Ctrl+V release or a Paste event.
            step(tracker, false, &ctrl, vec![egui::Event::Paste("x".into())], now);
            step(tracker, false, &ctrl, vec![key_ev(egui::Key::V, false, ctrl)], now);
        }
        6 => {
            // Press and release batched in one frame: one press-frame attempt, nothing left
            // to suppress; a subsequent tap (Ctrl still held) still pastes.
            step(tracker, true, &ctrl, vec![egui::Event::Paste("x".into()), key_ev(egui::Key::V, false, ctrl)], now);
            step(tracker, true, &ctrl, vec![key_ev(egui::Key::V, false, ctrl)], now);
        }
        _ => {
            // Text-only clipboard (attach fails): the press attempt is harmless and the
            // release may retry once; the next chord still works.
            step(tracker, true, &ctrl, vec![egui::Event::Paste("only text".into())], now);
            step(tracker, true, &ctrl, vec![key_ev(egui::Key::V, false, ctrl)], now);
        }
    }
    // A quiet frame right after the gesture must produce no extra attempt.
    *now += 0.05;
    let quiet = tracker.step(true, &none, PasteSignals::default(), *now);
    if let Some(s) = quiet {
        attempts.push(s.press_frame);
    }
    Expect { attempts: attempts.len(), press_frames: attempts.iter().filter(|p| **p).count(), release_frames: attempts.iter().filter(|p| !**p).count() }
}

fn expected_gesture(gesture: u8) -> Expect {
    let (p, r) = match gesture {
        0 => (0, 1),
        1 => (0, 1),
        2 => (0, 0),
        3 => (0, 0),
        4 => (2, 0),
        5 => (0, 0),
        6 => (1, 1),
        _ => (1, 1),
    };
    Expect { attempts: p + r, press_frames: p, release_frames: r }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-087: over arbitrary sequences of paste gestures (both Ctrl release orders,
    /// auto-repeat Paste frames, batched press+release, plain `v`, stale Ctrl, unfocused,
    /// text-only), the PasteTracker produces exactly one image-attach attempt per
    /// intentional Ctrl+V chord: never zero for image-only either release order, never
    /// twice for auto-repeat, never for plain typing or unfocused/stale chords, and the
    /// next chord always works. Sufficient idle time between gestures resets the chord latch.
    #[test]
    fn prop_bug_087_paste_tracker_one_attempt_per_chord(gestures in prop::collection::vec(0u8..8, 1..=8)) {
        let mut tracker = PasteTracker::default();
        let mut now = 0.0f64;
        for (i, &g) in gestures.iter().enumerate() {
            // Idle gap longer than the 1 s chord TTL so gestures cannot bleed into each other.
            now += 1.5;
            let got = run_gesture(&mut tracker, g, &mut now);
            let want = expected_gesture(g);
            assert_eq!(
                (got.attempts, got.press_frames, got.release_frames),
                (want.attempts, want.press_frames, want.release_frames),
                "gesture {i} (code {g}) in sequence {gestures:?}"
            );
        }
    }
}

// =====================================================================
// BUG-088: Windows DIB decoding
// =====================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RgbOrder {
    Standard,
    Swapped,
}

struct DibSpec {
    w: u32,
    h: u32,
    top_down: bool,
    bpp: u16,
    header: u32,
    bi_bitfields: bool,
    rgb_order: RgbOrder,
    /// 0 = no alpha mask; 1 = alpha mask present (masked_channel semantics).
    alpha_mask: bool,
    /// Force every pixel's alpha bits to zero (Chromium V5 BI_RGB "unused padding" case).
    zero_alpha: bool,
    pixels: Vec<u32>,
}

fn build_dib(spec: &DibSpec) -> Vec<u8> {
    let height = if spec.top_down { -(spec.h as i32) } else { spec.h as i32 };
    let mut out = vec![0u8; spec.header as usize];
    out[0..4].copy_from_slice(&spec.header.to_le_bytes());
    out[4..8].copy_from_slice(&(spec.w as i32).to_le_bytes());
    out[8..12].copy_from_slice(&height.to_le_bytes());
    out[12..14].copy_from_slice(&1u16.to_le_bytes());
    out[14..16].copy_from_slice(&spec.bpp.to_le_bytes());
    out[16..20].copy_from_slice(&(if spec.bi_bitfields { 3u32 } else { 0u32 }).to_le_bytes());
    let (r, g, b) = match spec.rgb_order {
        RgbOrder::Standard => (0x00FF_0000u32, 0x0000_FF00u32, 0x0000_00FFu32),
        RgbOrder::Swapped => (0x0000_00FFu32, 0x0000_FF00u32, 0x00FF_0000u32),
    };
    if spec.bi_bitfields && spec.header >= 108 {
        out[40..44].copy_from_slice(&r.to_le_bytes());
        out[44..48].copy_from_slice(&g.to_le_bytes());
        out[48..52].copy_from_slice(&b.to_le_bytes());
        out[52..56].copy_from_slice(&(if spec.alpha_mask { 0xFF00_0000u32 } else { 0 }).to_le_bytes());
    } else if spec.bi_bitfields && spec.header == 40 {
        out.extend_from_slice(&r.to_le_bytes());
        out.extend_from_slice(&g.to_le_bytes());
        out.extend_from_slice(&b.to_le_bytes());
    } else if spec.bpp == 32 && spec.header >= 108 && spec.alpha_mask {
        // Chromium-style V5 BI_RGB: colour masks left zero (defaults), alpha mask set.
        out[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
    }
    let stride = if spec.bpp == 24 { (spec.w as usize * 3).div_ceil(4) * 4 } else { spec.w as usize * 4 };
    let mut body = vec![0u8; stride * spec.h as usize];
    for sy in 0..spec.h as usize {
        // bottom-up stored rows start with the image's bottom row.
        let y = if spec.top_down { sy } else { spec.h as usize - 1 - sy };
        for x in 0..spec.w as usize {
            let mut px = spec.pixels[y * spec.w as usize + x];
            if spec.bpp == 32 && spec.zero_alpha {
                px &= 0x00FF_FFFF;
            }
            let off = sy * stride + x * (spec.bpp as usize / 8);
            if spec.bpp == 24 {
                body[off] = px as u8;
                body[off + 1] = (px >> 8) as u8;
                body[off + 2] = (px >> 16) as u8;
            } else {
                body[off..off + 4].copy_from_slice(&px.to_le_bytes());
            }
        }
    }
    out.extend_from_slice(&body);
    out
}

fn masked(px: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let v = (px & mask) >> shift;
    if bits >= 8 {
        (v >> (bits - 8)) as u8
    } else {
        let max = (1u32 << bits) - 1;
        ((v * 255 + max / 2) / max) as u8
    }
}

/// Independent reference for `decode_dib_to_rgba` over the generated valid layouts.
fn oracle_dib(spec: &DibSpec) -> Vec<u8> {
    let (r, g, b) = match spec.rgb_order {
        RgbOrder::Standard => (0x00FF_0000u32, 0x0000_FF00u32, 0x0000_00FFu32),
        RgbOrder::Swapped => (0x0000_00FFu32, 0x0000_FF00u32, 0x00FF_0000u32),
    };
    let mut masks: Option<[u32; 4]> = None;
    if spec.bi_bitfields {
        masks = Some(match (spec.header >= 108, spec.alpha_mask) {
            (true, true) => [r, g, b, 0xFF00_0000],
            (true, false) => [r, g, b, 0],
            (false, _) => [r, g, b, 0],
        });
    } else if spec.bpp == 32 && spec.header >= 108 && spec.alpha_mask {
        masks = Some([0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000]);
    }
    if let Some(m) = &mut masks {
        if m[3] != 0 && spec.bpp == 32 {
            // The decoder inspects the stored pixel bytes (after any zero-alpha encoding).
            let any_alpha = spec.pixels.iter().any(|p| {
                let stored = if spec.zero_alpha { p & 0x00FF_FFFF } else { *p };
                (stored & m[3]) != 0
            });
            if !any_alpha {
                m[3] = 0;
            }
        }
    }
    let mut out = Vec::with_capacity((spec.w * spec.h * 4) as usize);
    for y in 0..spec.h as usize {
        for x in 0..spec.w as usize {
            let mut px = spec.pixels[y * spec.w as usize + x];
            if spec.bpp == 32 && spec.zero_alpha {
                px &= 0x00FF_FFFF;
            }
            let (rr, gg, bb, aa) = match masks {
                Some(m) => {
                    let a = if m[3] == 0 { 255 } else { masked(px, m[3]) };
                    (masked(px, m[0]), masked(px, m[1]), masked(px, m[2]), a)
                }
                None => {
                    // BGR (24 bpp, 3 bytes padded to 4) and BGRX (32 bpp) both store the
                    // colour in the low three little-endian bytes.
                    let bytes = px.to_le_bytes();
                    (bytes[2], bytes[1], bytes[0], 255)
                }
            };
            out.extend_from_slice(&[rr, gg, bb, aa]);
        }
    }
    out
}

fn seed_u32s(mut state: u64, n: usize) -> Vec<u32> {
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        out.push(z as u32);
    }
    out
}

fn make_spec(w: u32, h: u32, top_down: bool, bpp: u16, header_pick: u8, comp_pick: u8, order_pick: u8, alpha: bool, zero_alpha: bool, seed: u64) -> DibSpec {
    let header = match header_pick % 3 {
        0 => 40,
        1 => 108,
        _ => 124,
    };
    let (bpp, bi_bitfields, rgb_order, alpha_mask) = if bpp == 24 {
        (24, false, RgbOrder::Standard, false)
    } else {
        match comp_pick % 3 {
            0 => {
                // BI_RGB; V5/V4 headers may advertise an alpha mask.
                let a = header >= 108 && alpha;
                (32, false, RgbOrder::Standard, a)
            }
            1 => {
                // BI_BITFIELDS with 40-byte header (masks after the header, no alpha) or V4/V5 masks.
                let a = header >= 108 && alpha;
                (32, true, if order_pick.is_multiple_of(2) { RgbOrder::Standard } else { RgbOrder::Swapped }, a)
            }
            _ => {
                let a = header >= 108 && alpha;
                (32, true, if order_pick.is_multiple_of(2) { RgbOrder::Standard } else { RgbOrder::Swapped }, a)
            }
        }
    };
    let pixels = seed_u32s(seed, (w * h) as usize);
    DibSpec { w, h, top_down, bpp, header, bi_bitfields, rgb_order, alpha_mask, zero_alpha: zero_alpha || !alpha_mask || !(alpha), pixels }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-088: for generated valid DIB layouts (24/32 bpp, BI_RGB / BI_BITFIELDS with 40 /
    /// 108 / 124 byte headers, standard or swapped channel masks, top-down and bottom-up
    /// rows, 4-byte row padding, optional alpha masks and the all-zero-alpha V5 rule) the
    /// decoder returns exactly the reference RGBA pixels and dimensions.
    #[test]
    fn prop_bug_088_decode_dib_valid_layouts_match_reference(
        w in 1u32..=6,
        h in 1u32..=6,
        top_down in any::<bool>(),
        bpp in prop::sample::select(vec![24u16, 32]),
        header_pick in any::<u8>(),
        comp_pick in any::<u8>(),
        order_pick in any::<u8>(),
        alpha in any::<bool>(),
        zero_alpha in any::<bool>(),
        seed in any::<u64>(),
    ) {
        let spec = make_spec(w, h, top_down, bpp, header_pick, comp_pick, order_pick, alpha, zero_alpha, seed);
        let bytes = build_dib(&spec);
        let (rgba, dw, dh) = decode_dib_to_rgba(&bytes).map_err(|e| TestCaseError::fail(format!("valid DIB rejected: {e} (spec bpp={} header={} bitfields={} order={:?} top_down={top_down} alpha={} )", spec.bpp, spec.header, spec.bi_bitfields, spec.rgb_order, spec.alpha_mask)))?;
        assert_eq!((dw, dh), (w, h), "decoded dimensions");
        assert_eq!(rgba.len(), (w * h * 4) as usize, "decoded RGBA length");
        let expected = oracle_dib(&spec);
        assert!(rgba == expected, "decoded pixels differ from reference (bpp={} header={} bitfields={} order={:?} top_down={top_down} alpha_mask={} zero_alpha={})", spec.bpp, spec.header, spec.bi_bitfields, spec.rgb_order, spec.alpha_mask, spec.zero_alpha);
    }

    /// BUG-088: arbitrary, malformed or truncated byte buffers never panic; any successful
    /// decode reports positive dimensions bounded by the clipboard limit and an RGBA buffer
    /// whose length is exactly w*h*4.
    #[test]
    fn prop_bug_088_decode_dib_arbitrary_or_truncated_bytes_never_panics(
        raw in prop::collection::vec(any::<u8>(), 0..=300),
        force_header in any::<bool>(),
        w_seed in 0i32..=30,
        h_seed in -30i32..=30,
        bpp_seed in 0u16..=40,
        comp_seed in 0u32..=5,
        header_seed in prop::sample::select(vec![0u32, 12, 40, 52, 108, 124, 200]),
        cut in 0usize..=400,
    ) {
        let mut data = raw;
        if force_header && data.len() >= 40 {
            data[0..4].copy_from_slice(&header_seed.to_le_bytes());
            data[4..8].copy_from_slice(&w_seed.to_le_bytes());
            data[8..12].copy_from_slice(&h_seed.to_le_bytes());
            data[12..14].copy_from_slice(&1u16.to_le_bytes());
            data[14..16].copy_from_slice(&bpp_seed.to_le_bytes());
            data[16..20].copy_from_slice(&comp_seed.to_le_bytes());
        }
        if data.len() > cut {
            data.truncate(cut);
        }
        match decode_dib_to_rgba(&data) {
            Ok((rgba, w, h)) => {
                assert!(w > 0 && h > 0, "decoded dimensions must be positive");
                assert!(w <= MAX_CLIPBOARD_DIM && h <= MAX_CLIPBOARD_DIM, "decoded dimensions must respect the clipboard cap");
                assert_eq!(rgba.len(), (w as usize) * (h as usize) * 4, "RGBA buffer length equals w*h*4");
            }
            Err(e) => {
                assert!(!e.is_empty(), "errors carry a message");
            }
        }
    }
}

// =====================================================================
// BUG-090: context-window parsing grammar
// =====================================================================

fn oracle_parse_context_window(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let last = *s.as_bytes().last().unwrap();
    let (num, mult): (&str, u128) = match last {
        b'k' | b'K' => (&s[..s.len() - 1], 1_000),
        b'm' | b'M' => (&s[..s.len() - 1], 1_000_000),
        b'g' | b'G' => (&s[..s.len() - 1], 1_000_000_000),
        _ => (s, 1),
    };
    let mut parts = num.split('.');
    let int_part = parts.next().unwrap_or("");
    let frac_part = parts.next();
    if parts.next().is_some() {
        return None;
    }
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let has_dot = frac_part.is_some();
    let frac = frac_part.unwrap_or("");
    if has_dot && (mult == 1 || frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let mut int_val: u128 = 0;
    for b in int_part.bytes() {
        int_val = int_val.checked_mul(10)?.checked_add(u128::from(b - b'0'))?;
    }
    let mut total = int_val.checked_mul(mult)?;
    if has_dot {
        let scale = 10u128.pow(frac.len().min(18) as u32);
        let mut f: u128 = 0;
        for b in frac.bytes().take(18) {
            f = f * 10 + u128::from(b - b'0');
        }
        let add = f.checked_mul(mult)?.checked_add(scale / 2)? / scale;
        total = total.checked_add(add)?;
    }
    if total > u128::from(u64::MAX) {
        return None;
    }
    let v = total as u64;
    (v > 0).then_some(v)
}

fn gen_context_window_input() -> impl Strategy<Value = String> {
    let arbitrary = "[0-9.kKmMgG+\\- e_]{0,10}";
    let composed = (
        "[0-9]{1,22}",
        prop::option::of("[0-9]{1,20}"),
        prop::option::of(prop::sample::select(vec!["k", "K", "m", "M", "g", "G"])),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(|(int, frac, suffix, lead_space, trail_space)| {
            let mut s = String::new();
            if lead_space {
                s.push(' ');
            }
            s.push_str(&int);
            if let Some(f) = frac {
                s.push('.');
                s.push_str(&f);
            }
            if let Some(suf) = suffix {
                s.push_str(suf);
            }
            if trail_space {
                s.push(' ');
            }
            s
        });
    prop_oneof![
        arbitrary.prop_map(|s| s.to_string()),
        composed,
        Just("18446744073709551615".to_string()),
        Just("18446744073709551616".to_string()),
        Just("999999999999999999999999".to_string()),
        Just("18446744073709.551615k".to_string()),
        Just("18446744073.709551615g".to_string()),
    ]
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-090: `parse_context_window` agrees with the documented grammar over arbitrary
    /// numeric-ish strings: plain digits (no suffix) or digits[.digits] followed by
    /// k/K/m/M/g/G (×1e3/1e6/1e9), decimal fractions rounded half-up, trimming surrounding
    /// whitespace, rejecting empty/zero/negative/`+`/internal whitespace/malformed/suffixless
    /// decimals/overflows. Monotone in the numeric value for equal suffixes.
    #[test]
    fn prop_bug_090_parse_context_window_matches_grammar(raw in gen_context_window_input()) {
        let got = settings::parse_context_window(&raw);
        let want = oracle_parse_context_window(&raw);
        assert_eq!(got, want, "raw={raw:?}");
        if let Some(v) = got {
            assert!(v > 0, "parsed window must be positive for {raw:?}");
        }
        // Leading/trailing whitespace never changes the result.
        let padded = format!("  {raw}\t ");
        assert_eq!(settings::parse_context_window(&padded), got, "surrounding whitespace is ignored ({raw:?})");
    }

    /// BUG-090: suffix multipliers are exact and the parser is monotone in the integer
    /// mantissa for each suffix; format/parse of boundary values round-trips.
    #[test]
    fn prop_bug_090_suffix_multipliers_exact_and_monotone(a in 1u64..=1_000_000, b in 1u64..=1_000_000, frac_digits in 0usize..=6) {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        for (suffix, mult) in [("", 1u64), ("k", 1_000), ("K", 1_000), ("m", 1_000_000), ("M", 1_000_000), ("g", 1_000_000_000), ("G", 1_000_000_000)] {
            let lo_s = format!("{lo}{suffix}");
            let hi_s = format!("{hi}{suffix}");
            let plo = settings::parse_context_window(&lo_s).unwrap_or_else(|| panic!("expected {lo_s:?} to parse"));
            let phi = settings::parse_context_window(&hi_s).unwrap_or_else(|| panic!("expected {hi_s:?} to parse"));
            assert_eq!(plo, lo * mult, "exact multiplier for {lo_s:?}");
            assert_eq!(phi, hi * mult, "exact multiplier for {hi_s:?}");
            assert!(plo <= phi, "monotone: {lo_s:?} <= {hi_s:?}");
        }
        // Decimal fractions with a suffix: `<a>.<frac>k` is exactly `a*1000` plus the rounded
        // fractional part (here a fraction of all zeros so the value stays a*1000).
        let raw = if frac_digits == 0 { format!("{a}k") } else { format!("{a}.{}k", "0".repeat(frac_digits)) };
        assert_eq!(settings::parse_context_window(&raw), Some(a * 1000), "raw={raw:?}");
        // Half-up rounding: 0.0005k = 0.5 tokens rounds up to 1; 0.0004k rounds down to 0.
        if a == 1 {
            assert_eq!(settings::parse_context_window("1.0005k"), Some(1001), "half-up rounding");
            assert_eq!(settings::parse_context_window("1.0004k"), Some(1000), "below half rounds down");
        }
    }
}

// =====================================================================
// BUG-091: provider picker options
// =====================================================================

fn prof(id: &str, name: &str, kind: &str, has_key: bool) -> ProfileView {
    ProfileView {
        id: id.into(),
        name: name.into(),
        note: String::new(),
        website: String::new(),
        kind: kind.into(),
        base_url: "https://relay.test/v1".into(),
        auth: String::new(),
        model: String::new(),
        models: Vec::new(),
        has_key,
        key_hint: String::new(),
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-091: provider picker options over arbitrary saved profiles / env keys / base
    /// URL / active provider: only profiles with a saved key and built-in env-keyed
    /// providers are listed (mock is never offered; openai-compatible needs a base URL);
    /// the active provider is always appended if missing (and only if it is neither blank
    /// nor mock); every id is unique; order is deterministic (profiles, deepseek,
    /// openai-compatible, anthropic, active); `any_configured` reflects the configured list.
    #[test]
    fn prop_bug_091_provider_picker_only_lists_configured_and_active(
        profile_raw in prop::collection::vec(("[a-z]{1,4}", "[A-Za-z ]{0,8}", prop::sample::select(vec!["openai", "anthropic"]), any::<bool>()), 0..=3),
        env_codes in prop::array::uniform4(0u8..3),
        base_kind in 0u8..3,
        current_kind in 0u8..8,
        current_salt in "[a-z]{1,4}",
    ) {
        let profiles: Vec<ProfileView> = profile_raw
            .iter()
            .enumerate()
            .map(|(i, (id, name, kind, has_key))| prof(&format!("prv_{i}_{id}"), name, kind, *has_key))
            .collect();
        let env_for = move |k: &str| -> Option<String> {
            let idx = match k {
                "TEA_API_KEY" => 0,
                "DEEPSEEK_API_KEY" => 1,
                "ANTHROPIC_API_KEY" => 2,
                "OPENAI_API_KEY" => 3,
                _ => return None,
            };
            match env_codes[idx] {
                1 => Some("sk-env".to_string()),
                2 => Some("   ".to_string()),
                _ => None,
            }
        };
        let has_env = |keys: &[&str]| keys.iter().any(|k| env_for(k).is_some_and(|v| !v.trim().is_empty()));
        let base_url = match base_kind {
            0 => String::new(),
            1 => "   ".to_string(),
            _ => "https://relay.example/v1".to_string(),
        };
        let current = match current_kind {
            0 => String::new(),
            1 => "   ".to_string(),
            2 => "mock".to_string(),
            3 => "deepseek".to_string(),
            4 => "openai-compatible".to_string(),
            5 => "anthropic".to_string(),
            6 => "bogus-provider".to_string(),
            _ => format!("profile:prv_0_{current_salt}"),
        };

        // Oracle: configured options in documented order.
        let label_of = |p: &ProfileView| format!("{} · {}", p.name, if p.kind == "anthropic" { "Anthropic" } else { "OpenAI" });
        let mut configured: Vec<(String, String)> = Vec::new();
        for p in profiles.iter().filter(|p| p.has_key) {
            configured.push((format!("profile:{}", p.id), label_of(p)));
        }
        if has_env(&["TEA_API_KEY", "DEEPSEEK_API_KEY"]) {
            configured.push(("deepseek".into(), "DeepSeek".into()));
        }
        if has_env(&["TEA_API_KEY", "OPENAI_API_KEY", "DEEPSEEK_API_KEY"]) && !base_url.trim().is_empty() {
            configured.push(("openai-compatible".into(), "OpenAI-compatible".into()));
        }
        if has_env(&["TEA_API_KEY", "ANTHROPIC_API_KEY"]) {
            configured.push(("anthropic".into(), "Anthropic".into()));
        }
        let mut picker = configured.clone();
        let any_configured = !configured.is_empty();
        let cur = current.trim();
        if !cur.is_empty() && cur != "mock" && !picker.iter().any(|(v, _)| v == &current) {
            let label = if let Some(id) = current.strip_prefix("profile:") {
                profiles.iter().find(|p| p.id == id).map(label_of).unwrap_or_else(|| crate::ui::chat::provider_display(&current))
            } else {
                crate::ui::chat::provider_display(&current)
            };
            picker.push((current.clone(), label));
        }

        let got_conf = configured_provider_options(&profiles, &base_url, env_for);
        assert_eq!(&got_conf, &configured, "configured_provider_options");
        let (got_opts, got_any) = provider_picker_options(&profiles, &base_url, &current, env_for);
        assert_eq!(&got_opts, &picker, "provider_picker_options (current={current:?})");
        assert_eq!(got_any, any_configured, "any_configured");

        // Structural invariants independent of the oracle.
        assert!(got_opts.iter().all(|(v, _)| v != "mock"), "mock is never offered");
        let mut ids: Vec<&String> = got_opts.iter().map(|(v, _)| v).collect();
        ids.sort();
        let n = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), n, "option ids are unique: {got_opts:?}");
        if !cur.is_empty() && cur != "mock" {
            assert!(got_opts.iter().any(|(v, _)| v == &current), "the active provider is always listed: {current:?} not in {got_opts:?}");
        }
        if cur.is_empty() || cur == "mock" {
            assert_eq!(got_opts, got_conf.clone(), "blank/mock active provider adds nothing");
        }
        for p in &profiles {
            let id = format!("profile:{}", p.id);
            if p.has_key {
                assert!(got_opts.iter().any(|(v, _)| v == &id), "keyed profile {} must be listed", p.id);
            } else if id != current {
                assert!(!got_opts.iter().any(|(v, _)| v == &id), "unkeyed profile {} must be hidden", p.id);
            }
        }
        assert_eq!(provider_picker_options(&profiles, &base_url, &current, env_for), (got_opts, got_any), "deterministic");
    }
}

// =====================================================================
// BUG-107: raises requested from the settings viewport are queued for the main viewport
// =====================================================================

const RAISE_IDS: &[&str] = &["prompt", "catalog-detail", "item", "dialog-sources", "branch"];

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-107: an action inside the settings OS viewport (its own egui viewport) queues a
    /// raise for the ROOT viewport: the settings pass focuses the main window and records
    /// each distinct window id once (first-occurrence order, duplicates coalesced); the root
    /// pass consumes the queue exactly once and brings those windows above the others;
    /// a direct root raise brings its target to the front as well.
    #[test]
    fn prop_bug_107_raises_from_child_viewport_focus_main_and_apply_once(
        raised in prop::collection::vec(0usize..RAISE_IDS.len(), 1..=6),
        top_choice in 0usize..RAISE_IDS.len(),
    ) {
        use crate::ui::overlays::{raise_window, take_pending_raises, window_layer_id};
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let settings_vp = crate::ui::settings::viewport_id();
        let mut expected_pending: Vec<String> = Vec::new();
        for &idx in &raised {
            let id = RAISE_IDS[idx % RAISE_IDS.len()].to_string();
            if !expected_pending.contains(&id) {
                expected_pending.push(id);
            }
        }

        // Settings (child) viewport pass.
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(settings_vp, egui::ViewportInfo { parent: Some(egui::ViewportId::ROOT), ..Default::default() });
        viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo::default());
        let input = RawInput {
            viewport_id: settings_vp,
            viewports: viewports.clone(),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(940.0, 660.0))),
            time: Some(0.0),
            ..Default::default()
        };
        let out = ctx.run(input, |ctx| {
            assert_eq!(ctx.viewport_id(), settings_vp, "inside the settings viewport pass");
            for &idx in &raised {
                raise_window(ctx, RAISE_IDS[idx % RAISE_IDS.len()]);
            }
        });
        let root_cmds = &out.viewport_output.get(&egui::ViewportId::ROOT).expect("root viewport output").commands;
        assert!(root_cmds.contains(&egui::ViewportCommand::Focus), "a dialog opened from settings focuses the main window: {root_cmds:?}");
        let pending = take_pending_raises(&ctx);
        assert_eq!(&pending, &expected_pending, "distinct raises are queued once in first-occurrence order");
        assert!(take_pending_raises(&ctx).is_empty(), "pending raises are consumed once");

        // Root viewport passes: draw every candidate window at the same position so they all
        // overlap, then (re)queue the raises from a child pass and apply them in the root pass
        // exactly as `ui::draw` does (`move_to_top` in queue order).
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 640.0));
        let draw_areas = |ctx: &egui::Context| {
            for id in RAISE_IDS {
                let layer = window_layer_id(id);
                egui::Area::new(layer.id).order(layer.order).fixed_pos(egui::pos2(20.0, 20.0)).show(ctx, |ui| {
                    ui.set_min_size(egui::vec2(200.0, 160.0));
                });
            }
        };
        // Root viewport frames always draw the same set of overlapping Areas (so they stay
        // in egui's visible_last_frame set and only explicit raises reorder them).
        let root_frame = |time: f64, apply: bool| {
            let _ = ctx.run(RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() }, |ctx| {
                draw_areas(ctx);
                if apply {
                    for id in take_pending_raises(ctx) {
                        ctx.move_to_top(window_layer_id(&id));
                    }
                }
            });
        };
        root_frame(0.1, false); // initial visibility
        root_frame(0.2, false); // visible_last_frame established: no implicit reordering
        // Re-run the child pass to repopulate the pending queue for the root pass.
        let _ = ctx.run(RawInput { viewport_id: settings_vp, viewports, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(940.0, 660.0))), time: Some(0.3), ..Default::default() }, |ctx| {
            for &idx in &raised {
                raise_window(ctx, RAISE_IDS[idx % RAISE_IDS.len()]);
            }
        });
        root_frame(0.4, true);
        let top_after_pending = ctx.layer_id_at(egui::pos2(80.0, 80.0));
        let pending_layers: Vec<_> = expected_pending.iter().map(|id| window_layer_id(id)).collect();
        assert!(top_after_pending.as_ref().is_some_and(|l| pending_layers.contains(l)), "the raised windows end up above the un-raised ones, got {top_after_pending:?} pending {expected_pending:?}");
        if expected_pending.len() == 1 {
            assert_eq!(top_after_pending, Some(window_layer_id(&expected_pending[0])), "the single queued raise is on top");
        }

        // A direct raise in the root viewport brings its target to the front.
        let top_id = RAISE_IDS[top_choice % RAISE_IDS.len()];
        let _ = ctx.run(RawInput { screen_rect: Some(screen), time: Some(0.5), ..Default::default() }, |ctx| {
            draw_areas(ctx);
            raise_window(ctx, top_id);
        });
        let top_after_direct = ctx.layer_id_at(egui::pos2(80.0, 80.0));
        assert_eq!(top_after_direct, Some(window_layer_id(top_id)), "raise_window in the root viewport raises its target to the front");
        assert_eq!(take_pending_raises(&ctx).len(), 0, "root raises do not enqueue pending child raises");
    }
}
