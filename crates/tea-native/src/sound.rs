//! Built-in task notification sounds: a small, dependency-free catalog of synthesised
//! tones (no audio files, no network) plus best-effort background playback.
//!
//! - [`SOUND_IDS`] lists the stable ids stored in settings (`"none"` = silent).
//! - [`synth_wav`] renders a tone to an in-memory 16-bit PCM mono 44.1 kHz WAV image.
//! - [`play`] plays a tone without blocking the caller: on Windows through
//!   `winmm.dll` `PlaySoundW` (`SND_MEMORY | SND_ASYNC`), on macOS through `afplay`,
//!   and on Linux/other Unix-likes through `paplay` / `pw-play` / `aplay`.
//!
//! Every tone is synthesised deterministically from sine partials with a short
//! attack, exponential per-partial decay and a smooth cosine release, then normalised
//! to a modest peak well below full scale so notifications never clip or click.
#![allow(dead_code)] // complete built-in sound API; wired into settings + turn/task triggers by the app

/// Stable catalog ids offered in the settings dropdowns, in display order.
/// The first entry, `"none"`, disables the sound.
pub const SOUND_IDS: &[&str] = &["none", "chime", "bell", "ping", "success", "alert"];

/// Default tone when a chat turn or background task completes successfully.
pub const DEFAULT_DONE_SOUND: &str = "chime";

/// Default tone when a chat turn or background task is cancelled, fails or stops early.
pub const DEFAULT_EXIT_SOUND: &str = "alert";

const SAMPLE_RATE: u32 = 44_100;
const CHANNELS: u16 = 1;
const BITS_PER_SAMPLE: u16 = 16;

/// Resolve `id` to its canonical catalog entry (`trim` + ASCII lower-case). Returns
/// `None` for anything that is not one of [`SOUND_IDS`].
fn canonical(id: &str) -> Option<&'static str> {
    let want = id.trim().to_ascii_lowercase();
    SOUND_IDS.iter().copied().find(|known| *known == want)
}

/// True when `id` (after trimming and ASCII lower-casing) names a built-in sound,
/// including `"none"` (silent / off).
pub fn is_valid_sound(id: &str) -> bool {
    canonical(id).is_some()
}

/// Canonicalise a stored sound id. Valid ids are trimmed and lower-cased; anything
/// else falls back to `fallback` when that is itself valid, or to `"none"`.
pub fn normalize_sound(id: &str, fallback: &str) -> String {
    let pick = if is_valid_sound(id) {
        id
    } else if is_valid_sound(fallback) {
        fallback
    } else {
        "none"
    };
    // `pick` is a valid id, so `canonical` always succeeds here.
    canonical(pick).unwrap_or("none").to_string()
}

/// English display label (also the i18n key, pass it through `i18n::t`) for a sound id.
/// Unknown ids display like `"none"`.
pub fn sound_display_key(id: &str) -> &'static str {
    match canonical(id) {
        Some("chime") => "Chime",
        Some("bell") => "Bell",
        Some("ping") => "Ping",
        Some("success") => "Success",
        Some("alert") => "Alert",
        _ => "None",
    }
}

/// Render a built-in tone to an in-memory WAV file: 16-bit signed PCM, mono, 44.1 kHz,
/// little-endian, canonical 44-byte RIFF/WAVE header. Returns `None` for `"none"` and
/// for unknown ids. Deterministic: the same id always yields byte-identical output.
pub fn synth_wav(id: &str) -> Option<Vec<u8>> {
    let tone = match canonical(id)? {
        "chime" => &CHIME,
        "bell" => &BELL,
        "ping" => &PING,
        "success" => &SUCCESS,
        "alert" => &ALERT,
        _ => return None,
    };
    Some(render_wav(tone))
}

/// Play a built-in sound asynchronously, best-effort: `"none"` and unknown ids are a
/// no-op, and audio-device/player failures are silently ignored. Never blocks the
/// caller (the work runs on a short-lived worker thread) and never panics.
///
/// A newer [`play`] call may interrupt the previous tone (Windows `PlaySoundW`
/// semantics); volume follows the system mixer — the app does not change it.
pub fn play(id: &str) {
    let Some(canon) = canonical(id) else { return };
    if canon == "none" {
        return;
    }
    // Unit/headless tests exercise turn- and task-end paths; never make noise there.
    if cfg!(test) {
        return;
    }
    // Spawn a worker so callers on the UI thread never wait on synthesis, file I/O
    // or a media player process. If the thread cannot be spawned the sound is skipped.
    let _ = std::thread::Builder::new().name("tea-sound".into()).spawn(move || platform_play(canon));
}

// ---------------------------------------------------------------------------------
// Playback backends
// ---------------------------------------------------------------------------------

/// Windows: `PlaySoundW` from `winmm.dll` with `SND_MEMORY | SND_ASYNC | SND_NODEFAULT`.
/// The WAV image is generated once per tone and leaked so it stays valid for the whole
/// asynchronous playback (and every later replay).
#[cfg(windows)]
fn platform_play(id: &'static str) {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::{Mutex, OnceLock};

    // `raw-dylib` resolves the import at compile time without needing an import
    // library at link time, matching the other Win32 calls in this crate.
    #[link(name = "winmm", kind = "raw-dylib")]
    extern "system" {
        fn PlaySoundW(psz_sound: *const u16, hmod: *mut c_void, fdw_sound: u32) -> i32;
    }
    const SND_ASYNC: u32 = 0x0001;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;

    // SND_MEMORY | SND_ASYNC requires the buffer to remain valid until playback ends,
    // so each tone's bytes are leaked once and reused for the rest of the process
    // (five small clips, roughly 210 KB in total).
    static CACHE: OnceLock<Mutex<HashMap<&'static str, &'static [u8]>>> = OnceLock::new();
    let wav = {
        let mut guard = CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let cached = guard.get(id).copied();
        if let Some(wav) = cached {
            wav
        } else {
            let Some(mut bytes) = synth_wav(id) else { return };
            // PlaySoundW's parameter is typed LPCWSTR; a trailing NUL WORD is harmless
            // to RIFF chunk parsing and guards against any string-style over-read.
            bytes.extend_from_slice(&[0, 0]);
            let leaked: &'static [u8] = Box::leak(bytes.into_boxed_slice());
            guard.insert(id, leaked);
            leaked
        }
    };
    // SAFETY: `wav` is a leaked, immutable `'static` WAV image; `SND_ASYNC` makes the
    // call return as soon as playback starts, and `SND_NODEFAULT` prevents Windows
    // from substituting a system sound if the image cannot be decoded.
    let _ = unsafe { PlaySoundW(wav.as_ptr() as *const u16, std::ptr::null_mut(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT) };
}

/// macOS / Linux / other: write the WAV to a unique temp file, let the system player
/// run (blocking this worker thread until playback finishes), then delete the file.
#[cfg(not(windows))]
fn platform_play(id: &'static str) {
    use std::sync::atomic::{AtomicU64, Ordering};

    let Some(wav) = synth_wav(id) else { return };
    // Unique per process and per call so overlapping previews never overwrite a file
    // another player is still reading.
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("tea-sound-{}-{id}-{seq}.wav", std::process::id()));
    if std::fs::write(&path, &wav).is_err() {
        return;
    }
    run_player(&path);
    let _ = std::fs::remove_file(&path);
}

/// macOS: `afplay` ships with the OS and blocks until the clip has finished.
#[cfg(target_os = "macos")]
fn run_player(path: &std::path::Path) {
    use std::process::{Command, Stdio};
    let _ = Command::new("afplay").arg(path).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// Other Unix-likes: try the common freedesktop / PulseAudio / PipeWire / ALSA CLI
/// players in order; the first one that exits successfully wins, failures are ignored.
#[cfg(all(not(windows), not(target_os = "macos")))]
fn run_player(path: &std::path::Path) {
    use std::process::{Command, Stdio};
    const PLAYERS: &[(&str, &[&str])] = &[("paplay", &[]), ("pw-play", &[]), ("aplay", &["-q"])];
    for &(program, args) in PLAYERS {
        let played = Command::new(program).args(args).arg(path).stdout(Stdio::null()).stderr(Stdio::null()).status();
        if played.is_ok_and(|status| status.success()) {
            return;
        }
    }
}

// ---------------------------------------------------------------------------------
// Tone catalog
// ---------------------------------------------------------------------------------

/// One sine partial of a note: frequency multiplier, relative gain and exponential
/// decay time constant in seconds (higher partials ring for a shorter time).
struct Partial {
    mult: f32,
    gain: f32,
    decay: f32,
}

/// One note of a tone: start offset and length in seconds, fundamental frequency in
/// Hz, linear gain, linear attack time, cosine release fade and its partials.
struct Note {
    start: f32,
    dur: f32,
    freq: f32,
    gain: f32,
    attack: f32,
    release: f32,
    partials: &'static [Partial],
}

/// A complete built-in tone: normalised peak amplitude as a fraction of full scale
/// (kept in 0.35..=0.55 for headroom) and the notes mixed into the clip.
struct Tone {
    peak: f32,
    notes: &'static [Note],
}

// Equal-temperament note frequencies in Hz.
const A4: f32 = 440.00;
const C5: f32 = 523.25;
const E5: f32 = 659.26;
const G5: f32 = 783.99;
const C6: f32 = 1046.50;
const E6: f32 = 1318.51;

/// Soft, rounded timbre: strong fundamental with a faint octave and a whisper of the
/// twelfth (used by the two-note chime).
const CHIME_PARTIALS: &[Partial] =
    &[Partial { mult: 1.0, gain: 1.00, decay: 0.17 }, Partial { mult: 2.0, gain: 0.22, decay: 0.10 }, Partial { mult: 3.0, gain: 0.05, decay: 0.055 }];

/// Bright bell: fundamental plus octave and upper partials that decay progressively
/// faster, giving the metallic "ding" strike.
const BELL_PARTIALS: &[Partial] = &[
    Partial { mult: 1.0, gain: 1.00, decay: 0.36 },
    Partial { mult: 2.0, gain: 0.45, decay: 0.22 },
    Partial { mult: 3.0, gain: 0.18, decay: 0.13 },
    Partial { mult: 4.2, gain: 0.10, decay: 0.085 },
    Partial { mult: 6.3, gain: 0.05, decay: 0.05 },
];

/// Short clear ping: nearly pure fundamental with a touch of octave that dies quickly.
const PING_PARTIALS: &[Partial] = &[Partial { mult: 1.0, gain: 1.00, decay: 0.085 }, Partial { mult: 2.0, gain: 0.16, decay: 0.045 }];

/// Warm arpeggio note: soft fundamental with a light second harmonic.
const SUCCESS_PARTIALS: &[Partial] =
    &[Partial { mult: 1.0, gain: 1.00, decay: 0.15 }, Partial { mult: 2.0, gain: 0.26, decay: 0.085 }, Partial { mult: 3.0, gain: 0.06, decay: 0.05 }];

/// Lower, reedier alert pulse: a couple of added harmonics so the double pulse reads
/// as a warning rather than a melody.
const ALERT_PARTIALS: &[Partial] = &[
    Partial { mult: 1.0, gain: 1.00, decay: 0.13 },
    Partial { mult: 2.0, gain: 0.34, decay: 0.075 },
    Partial { mult: 3.0, gain: 0.12, decay: 0.045 },
    Partial { mult: 4.0, gain: 0.04, decay: 0.03 },
];

/// `"chime"` — gentle two-note chime, E5 then C5, 0.45 s.
static CHIME: Tone = Tone {
    peak: 0.42,
    notes: &[
        Note { start: 0.00, dur: 0.32, freq: E5, gain: 1.00, attack: 0.008, release: 0.07, partials: CHIME_PARTIALS },
        Note { start: 0.15, dur: 0.30, freq: C5, gain: 0.95, attack: 0.008, release: 0.09, partials: CHIME_PARTIALS },
    ],
};

/// `"bell"` — bright bell ding on C6, 0.55 s.
static BELL: Tone = Tone { peak: 0.50, notes: &[Note { start: 0.00, dur: 0.55, freq: C6, gain: 1.00, attack: 0.004, release: 0.10, partials: BELL_PARTIALS }] };

/// `"ping"` — short single ping on E6, 0.25 s.
static PING: Tone = Tone { peak: 0.45, notes: &[Note { start: 0.00, dur: 0.25, freq: E6, gain: 1.00, attack: 0.004, release: 0.06, partials: PING_PARTIALS }] };

/// `"success"` — rising C5–E5–G5 arpeggio, 0.50 s.
static SUCCESS: Tone = Tone {
    peak: 0.46,
    notes: &[
        Note { start: 0.00, dur: 0.24, freq: C5, gain: 1.00, attack: 0.006, release: 0.08, partials: SUCCESS_PARTIALS },
        Note { start: 0.11, dur: 0.24, freq: E5, gain: 1.00, attack: 0.006, release: 0.08, partials: SUCCESS_PARTIALS },
        Note { start: 0.22, dur: 0.28, freq: G5, gain: 1.00, attack: 0.006, release: 0.10, partials: SUCCESS_PARTIALS },
    ],
};

/// `"alert"` — lower double-pulse alert on A4 (0.20 s pulse, 0.08 s gap, 0.22 s pulse), 0.50 s.
static ALERT: Tone = Tone {
    peak: 0.50,
    notes: &[
        Note { start: 0.00, dur: 0.20, freq: A4, gain: 1.00, attack: 0.008, release: 0.05, partials: ALERT_PARTIALS },
        Note { start: 0.28, dur: 0.22, freq: A4, gain: 1.00, attack: 0.008, release: 0.06, partials: ALERT_PARTIALS },
    ],
};

// ---------------------------------------------------------------------------------
// Synthesis + WAV encoding
// ---------------------------------------------------------------------------------

/// Mix `tone` into mono f64 samples, normalise its peak to `tone.peak` of full scale
/// and wrap the quantised 16-bit PCM in a canonical 44-byte RIFF/WAVE header.
fn render_wav(tone: &Tone) -> Vec<u8> {
    let sr = f64::from(SAMPLE_RATE);
    let total_secs = tone.notes.iter().map(|n| f64::from(n.start) + f64::from(n.dur)).fold(0.0_f64, f64::max);
    let frames = ((total_secs * sr).round() as usize).max(1);
    let mut mix = vec![0.0_f64; frames];
    for note in tone.notes {
        let start = (f64::from(note.start) * sr).round() as usize;
        let len = ((f64::from(note.dur) * sr).round() as usize).max(1);
        let end = (start + len).min(frames);
        let attack = f64::from(note.attack).max(1.0 / sr);
        let release = f64::from(note.release).max(1.0 / sr);
        let gain = f64::from(note.gain);
        for (i, slot) in mix.iter_mut().enumerate().take(end).skip(start) {
            let t = (i - start) as f64 / sr;
            // Linear attack from silence (first sample is exactly 0).
            let attack_gain = (t / attack).min(1.0);
            // Raised-cosine release to exactly 0 at the note's last sample.
            let left = (end - i) as f64 / sr;
            let release_gain = 0.5 - 0.5 * (std::f64::consts::PI * (left / release).min(1.0)).cos();
            let mut acc = 0.0_f64;
            for p in note.partials {
                let hz = f64::from(note.freq) * f64::from(p.mult);
                if hz < sr * 0.45 {
                    acc += f64::from(p.gain) * (-t / f64::from(p.decay)).exp() * (std::f64::consts::TAU * hz * t).sin();
                }
            }
            *slot += gain * attack_gain * release_gain * acc;
        }
    }
    // Normalise to a fixed, modest peak so every tone has consistent loudness and
    // guaranteed headroom (mixed notes may otherwise add up past the target).
    let peak = mix.iter().fold(0.0_f64, |m, &v| m.max(v.abs()));
    let scale = if peak > 1e-9 { f64::from(tone.peak) / peak } else { 0.0 };
    let max = f64::from(i16::MAX);
    let min = f64::from(i16::MIN);
    let pcm: Vec<i16> = mix.iter().map(|&v| (v * scale * max).round().clamp(min, max) as i16).collect();
    encode_wav(&pcm)
}

/// Canonical 44-byte RIFF/WAVE header for 16-bit PCM mono + little-endian samples.
fn encode_wav(pcm: &[i16]) -> Vec<u8> {
    let data_len = (pcm.len() * 2) as u32;
    let byte_rate = SAMPLE_RATE * u32::from(CHANNELS) * u32::from(BITS_PER_SAMPLE) / 8;
    let block_align = CHANNELS * BITS_PER_SAMPLE / 8;
    let mut out = Vec::with_capacity(44 + pcm.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size for PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // format tag: PCM
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in pcm {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER_LEN: usize = 44;

    /// Validate the RIFF/WAVE header of `wav` and return `(format_tag, channels,
    /// sample_rate, bits_per_sample, pcm_samples)`.
    fn parse_wav(wav: &[u8]) -> (u16, u16, u32, u16, Vec<i16>) {
        assert!(wav.len() >= HEADER_LEN, "WAV is shorter than its header");
        assert_eq!(&wav[0..4], b"RIFF", "RIFF magic");
        assert_eq!(&wav[8..12], b"WAVE", "WAVE magic");
        assert_eq!(&wav[12..16], b"fmt ", "fmt chunk id");
        assert_eq!(&wav[36..40], b"data", "data chunk id");
        let riff_len = u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize;
        assert_eq!(riff_len, wav.len() - 8, "RIFF size covers everything after the size field");
        let fmt_len = u32::from_le_bytes(wav[16..20].try_into().unwrap());
        assert_eq!(fmt_len, 16, "PCM fmt chunk is 16 bytes");
        let format = u16::from_le_bytes(wav[20..22].try_into().unwrap());
        let channels = u16::from_le_bytes(wav[22..24].try_into().unwrap());
        let rate = u32::from_le_bytes(wav[24..28].try_into().unwrap());
        let byte_rate = u32::from_le_bytes(wav[28..32].try_into().unwrap());
        let block_align = u16::from_le_bytes(wav[32..34].try_into().unwrap());
        let bits = u16::from_le_bytes(wav[34..36].try_into().unwrap());
        assert_eq!(byte_rate, rate * u32::from(channels) * u32::from(bits) / 8, "byte rate");
        assert_eq!(block_align, channels * bits / 8, "block align");
        let data_len = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
        assert_eq!(data_len, wav.len() - HEADER_LEN, "data chunk length matches the payload");
        let data = &wav[HEADER_LEN..];
        let samples: Vec<i16> = data.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect();
        assert!(data.len().is_multiple_of(2), "16-bit PCM payload is a whole number of samples");
        (format, channels, rate, bits, samples)
    }

    fn tone(id: &str) -> Vec<u8> {
        synth_wav(id).unwrap_or_else(|| panic!("expected a tone for {id:?}"))
    }

    #[test]
    fn catalog_is_well_formed() {
        assert_eq!(SOUND_IDS.first(), Some(&"none"), "\"none\" leads the catalog");
        let mut seen = std::collections::BTreeSet::new();
        for id in SOUND_IDS {
            assert!(seen.insert(*id), "duplicate sound id {id:?}");
            assert!(!id.is_empty() && id.bytes().all(|b| b.is_ascii_lowercase()), "id {id:?} is lower-case ASCII");
            assert!(is_valid_sound(id), "{id:?} is valid");
            let key = sound_display_key(id);
            assert!(key.as_bytes().first().is_some_and(|b| b.is_ascii_uppercase()), "label key for {id:?} is non-empty and capitalised");
        }
        let labels: std::collections::BTreeSet<&str> = SOUND_IDS.iter().map(|id| sound_display_key(id)).collect();
        assert_eq!(labels.len(), SOUND_IDS.len(), "every sound has its own display key");
        assert_eq!(sound_display_key("none"), "None");
        assert_eq!(sound_display_key("unknown"), "None", "unknown ids display as None");
    }

    #[test]
    fn defaults_are_enabled_catalog_tone_ids() {
        for (id, what) in [(DEFAULT_DONE_SOUND, "done"), (DEFAULT_EXIT_SOUND, "exit")] {
            assert!(is_valid_sound(id), "default {what} sound {id:?} is in the catalog");
            assert_ne!(id, "none", "default {what} sound is audible");
            assert!(synth_wav(id).is_some(), "default {what} sound renders");
        }
        assert_ne!(DEFAULT_DONE_SOUND, DEFAULT_EXIT_SOUND, "success and early-exit sound distinct by default");
    }

    #[test]
    fn is_valid_and_normalize_contracts() {
        assert!(is_valid_sound("none"));
        assert!(is_valid_sound(" Bell "));
        assert!(is_valid_sound("SUCCESS"));
        assert!(!is_valid_sound(""));
        assert!(!is_valid_sound("beep"));
        assert!(!is_valid_sound("chime2"));

        assert_eq!(normalize_sound(" Bell ", "chime"), "bell");
        assert_eq!(normalize_sound("PING", "chime"), "ping");
        assert_eq!(normalize_sound("NONE", "chime"), "none", "an explicit \"none\" is kept, not replaced by the fallback");
        assert_eq!(normalize_sound("beep", "chime"), "chime", "unknown value uses the fallback");
        assert_eq!(normalize_sound("", " ALERT "), "alert", "empty value uses the fallback");
        assert_eq!(normalize_sound("beep", "also-bogus"), "none", "invalid fallback degrades to none");
        assert!(is_valid_sound(&normalize_sound("whatever", DEFAULT_DONE_SOUND)));
    }

    #[test]
    fn silent_and_unknown_ids_have_no_audio() {
        for id in ["none", " NONE ", "", "unknown", "beep"] {
            assert!(synth_wav(id).is_none(), "synth_wav({id:?}) must be None");
        }
        // Playback of silent/unknown ids is a no-op and must not panic or play anything.
        play("none");
        play("unknown");
        play("");
    }

    #[test]
    fn wav_header_is_canonical_pcm_16_mono_44k() {
        for id in SOUND_IDS.iter().filter(|id| **id != "none") {
            let wav = tone(id);
            let (format, channels, rate, bits, samples) = parse_wav(&wav);
            assert_eq!(format, 1, "{id}: PCM format tag");
            assert_eq!(channels, 1, "{id}: mono");
            assert_eq!(rate, 44_100, "{id}: 44.1 kHz");
            assert_eq!(bits, 16, "{id}: 16-bit samples");
            assert_eq!(samples.len(), (wav.len() - HEADER_LEN) / 2, "{id}: payload length");
        }
    }

    #[test]
    fn tone_durations_match_the_catalog() {
        // 44.1 kHz: 0.01 s = 441 frames, so every designed duration lands on a whole frame count.
        for (id, frames) in [("chime", 19_845), ("bell", 24_255), ("ping", 11_025), ("success", 22_050), ("alert", 22_050)] {
            let (_, _, _, _, samples) = parse_wav(&tone(id));
            assert_eq!(samples.len(), frames, "{id}: {} s", frames as f64 / 44_100.0);
        }
    }

    #[test]
    fn every_tone_is_audible_click_free_and_unclipped() {
        let full = f64::from(i16::MAX);
        let mut rendered = std::collections::BTreeMap::new();
        for id in SOUND_IDS.iter().filter(|id| **id != "none") {
            let wav = tone(id);
            let (_, _, _, _, samples) = parse_wav(&wav);
            assert!(!samples.is_empty(), "{id}: has samples");
            let nonzero = samples.iter().filter(|s| **s != 0).count();
            assert!(nonzero > samples.len() / 2, "{id}: mostly non-silent ({nonzero}/{} non-zero)", samples.len());
            let peak = samples.iter().map(|s| i32::from(*s).abs()).max().unwrap_or(0);
            let peak_ratio = f64::from(peak) / full;
            assert!((0.35..=0.55).contains(&peak_ratio), "{id}: peak {peak_ratio:.3} stays modest and leaves headroom");
            assert!(samples.iter().all(|s| *s > i16::MIN && *s < i16::MAX), "{id}: no sample touches the i16 rails");
            let first = i32::from(samples[0]).abs();
            let last = i32::from(*samples.last().unwrap()).abs();
            assert!(first <= 16, "{id}: starts at silence/zero-crossing (first sample {first})");
            assert!(last <= 16, "{id}: fades out to silence (last sample {last})");
            rendered.insert(*id, wav);
        }
        assert_eq!(rendered.len(), SOUND_IDS.len() - 1, "every non-none catalog id produced a tone");
        let distinct: std::collections::BTreeSet<&Vec<u8>> = rendered.values().collect();
        assert_eq!(distinct.len(), rendered.len(), "all tones are different clips");
    }

    #[test]
    fn synthesis_is_deterministic_and_canonicalises_ids() {
        for id in SOUND_IDS.iter().filter(|id| **id != "none") {
            let a = tone(id);
            let b = tone(&id.to_uppercase());
            let c = tone(&format!("  {id}  "));
            assert_eq!(a, b, "{id}: case-insensitive id maps to the same clip");
            assert_eq!(a, c, "{id}: surrounding whitespace is ignored");
            assert_eq!(a, tone(id), "{id}: synthesis is deterministic");
        }
    }
}
