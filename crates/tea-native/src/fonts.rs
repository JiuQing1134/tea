//! Cross-platform system font loading for egui.
//!
//! egui's bundled fonts cover Latin + emoji only, so we probe the OS's standard
//! CJK font and monospace font locations at startup and register them (no font
//! files are bundled with Tea).
//!
//! A user-selectable monospace face (bundled or system) can be added later by letting the
//! caller pick different `MONO_CANDIDATES` before `install`; the monospace CJK fallback
//! alignment is derived from the loaded fonts' own metrics, so it adapts automatically.

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use std::borrow::Cow;
use std::sync::Arc;

#[cfg(target_os = "windows")]
const CJK_CANDIDATES: &[(&str, u32)] =
    &[("C:/Windows/Fonts/msyh.ttc", 0), ("C:/Windows/Fonts/simhei.ttf", 0), ("C:/Windows/Fonts/Deng.ttf", 0), ("C:/Windows/Fonts/simsun.ttc", 0)];
#[cfg(target_os = "macos")]
const CJK_CANDIDATES: &[(&str, u32)] = &[
    ("/System/Library/Fonts/PingFang.ttc", 0),
    ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
    ("/System/Library/Fonts/STHeiti Light.ttc", 0),
    ("/System/Library/Fonts/Supplemental/Arial Unicode.ttf", 0),
    ("/Library/Fonts/Arial Unicode.ttf", 0),
];
#[cfg(all(unix, not(target_os = "macos")))]
const CJK_CANDIDATES: &[(&str, u32)] = &[
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 2),
    ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 2),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 2),
    ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", 0),
    ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0),
    ("/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc", 2),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0),
];

#[cfg(target_os = "windows")]
const MONO_CANDIDATES: &[(&str, u32)] =
    &[("C:/Windows/Fonts/CascadiaCode.ttf", 0), ("C:/Windows/Fonts/CascadiaMono.ttf", 0), ("C:/Windows/Fonts/consola.ttf", 0)];
#[cfg(target_os = "macos")]
const MONO_CANDIDATES: &[(&str, u32)] = &[("/System/Library/Fonts/Menlo.ttc", 0), ("/System/Library/Fonts/SFNSMono.ttf", 0)];
#[cfg(all(unix, not(target_os = "macos")))]
const MONO_CANDIDATES: &[(&str, u32)] = &[
    ("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf", 0),
    ("/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf", 0),
    ("/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf", 0),
];

/// Vertical metrics of one face, read from its SFNT `head` / `hhea` tables.
#[derive(Clone, Copy)]
struct VerticalMetrics {
    units_per_em: f32,
    ascender: f32,
    descender: f32,
    line_gap: f32,
}

impl VerticalMetrics {
    /// Baseline position below the top of the line, as a fraction of the font size.
    fn ascent(self) -> f32 {
        self.ascender / self.units_per_em
    }

    /// Full row height (`ascent - descent + line_gap`) as a fraction of the font size.
    fn row_height(self) -> f32 {
        (self.ascender - self.descender + self.line_gap) / self.units_per_em
    }
}

fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    let b = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Read units-per-em and the `hhea` ascender/descender/line-gap from an SFNT font:
/// a plain TTF/OTF file or face `index` of a TTC collection. Returns `None` when the
/// header is malformed.
fn parse_vertical_metrics(bytes: &[u8], index: u32) -> Option<VerticalMetrics> {
    // In a TTC (`ttcf`) the table-directory offset of each face is stored in the header;
    // a plain TTF/OTF starts with its single table directory at byte 0.
    let dir = if bytes.starts_with(b"ttcf") {
        let at = 12usize.checked_add((index as usize).checked_mul(4)?)?;
        read_u32(bytes, at)? as usize
    } else {
        0
    };
    let num_tables = usize::from(read_u16(bytes, dir.checked_add(4)?)?);
    let mut head = None;
    let mut hhea = None;
    for i in 0..num_tables {
        let rec = dir.checked_add(12)?.checked_add(i.checked_mul(16)?)?;
        let tag = bytes.get(rec..rec.checked_add(4)?)?;
        let offset = read_u32(bytes, rec.checked_add(8)?)? as usize;
        match tag {
            [b'h', b'e', b'a', b'd'] => head = Some(offset),
            [b'h', b'h', b'e', b'a'] => hhea = Some(offset),
            _ => {}
        }
    }
    let head = head?;
    let hhea = hhea?;
    let units_per_em = read_u16(bytes, head.checked_add(18)?)?;
    if units_per_em == 0 {
        return None;
    }
    Some(VerticalMetrics {
        units_per_em: f32::from(units_per_em),
        ascender: f32::from(read_u16(bytes, hhea.checked_add(4)?)? as i16),
        descender: f32::from(read_u16(bytes, hhea.checked_add(6)?)? as i16),
        line_gap: f32::from(read_u16(bytes, hhea.checked_add(8)?)? as i16),
    })
}

/// A system font that was registered in `FontDefinitions`.
struct LoadedFont {
    /// Metrics parsed from the font file; `None` if its header could not be parsed.
    metrics: Option<VerticalMetrics>,
}

/// Windows may be installed on another drive than `C:`.
fn on_system_drive(path: &str, system_root: Option<&str>) -> String {
    match (path.strip_prefix("C:/Windows/"), system_root) {
        (Some(font), Some(root)) => format!("{root}/{font}"),
        _ => path.to_owned(),
    }
}

fn load_font(fonts: &mut FontDefinitions, name: &str, candidates: &[(&str, u32)]) -> Option<LoadedFont> {
    let system_root = std::env::var("SystemRoot").ok();
    for (path, index) in candidates {
        if let Ok(bytes) = std::fs::read(on_system_drive(path, system_root.as_deref())) {
            let metrics = parse_vertical_metrics(&bytes, *index);
            // Leak the bytes once so a tweaked fallback copy can share them without
            // duplicating a large CJK font in memory (fonts live for the process anyway).
            let bytes: &'static [u8] = Box::leak(bytes.into_boxed_slice());
            let data = FontData { font: Cow::Borrowed(bytes), index: *index, tweak: Default::default() };
            fonts.font_data.insert(name.to_string(), Arc::new(data));
            return Some(LoadedFont { metrics });
        }
    }
    None
}

/// `FontTweak::y_offset_factor` that puts `fallback` glyphs onto the baseline of `primary`
/// glyphs in epaint's line layout.
///
/// epaint draws each glyph at
/// `pos.y = font_impl_ascent + 0.5 * (primary_row_height - fallback_row_height) + y_offset`
/// (it vertically centres the fallback's line box inside the primary's; with egui's default
/// centred text every glyph shares the section line height, so the valign term is zero),
/// followed by `y_offset` from the tweak. Equating the two baselines gives the factor
/// below, with all terms normalised by the font size (metrics are per em). Typical values:
/// Consolas + Microsoft YaHei ≈ -0.24, Consolas + Malgun Gothic ≈ -0.27,
/// Menlo + PingFang ≈ -0.01, DejaVu Sans Mono + Noto Sans CJK ≈ -0.09 — so the right
/// shift really depends on which system fonts were picked.
fn mono_fallback_y_offset_factor(primary: Option<VerticalMetrics>, fallback: Option<VerticalMetrics>) -> f32 {
    match (primary, fallback) {
        (Some(primary), Some(fallback)) => (primary.ascent() - fallback.ascent()) - 0.5 * (primary.row_height() - fallback.row_height()),
        _ => 0.0,
    }
}

/// Add a vertically-tweaked copy of an existing font as a **Monospace fallback**.
///
/// The Latin monospace face (Consolas, Menlo, DejaVu Sans Mono, …) and CJK faces such as
/// Microsoft YaHei / Malgun Gothic / Noto Sans CJK have different ascents and row heights,
/// so epaint places CJK glyphs in mixed monospace text (e.g. a Chinese hint containing an
/// API key or path) several px away from the Latin baseline. Shifting the fallback glyphs by
/// [`mono_fallback_y_offset_factor`] aligns the baselines while leaving pure-Latin
/// monospace text untouched.
fn add_mono_fallback(fonts: &mut FontDefinitions, src: &str, dst: &str, y_offset_factor: f32) {
    let Some(data) = fonts.font_data.get(src).cloned() else { return };
    let mut tweaked = (*data).clone();
    tweaked.tweak = egui::FontTweak { y_offset_factor, ..Default::default() };
    fonts.font_data.insert(dst.to_string(), Arc::new(tweaked));
    fonts.families.entry(FontFamily::Monospace).or_default().push(dst.to_string());
}

#[cfg(target_os = "windows")]
const HANGUL_CANDIDATES: &[(&str, u32)] = &[("C:/Windows/Fonts/malgun.ttf", 0), ("C:/Windows/Fonts/gulim.ttc", 0)];
#[cfg(target_os = "macos")]
const HANGUL_CANDIDATES: &[(&str, u32)] = &[("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0)];
#[cfg(all(unix, not(target_os = "macos")))]
const HANGUL_CANDIDATES: &[(&str, u32)] =
    &[("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 2), ("/usr/share/fonts/truetype/unfonts-core/UnDotum.ttf", 0)];

/// Script / calligraphic fonts for the "Tea" wordmark (artistic English lettering).
#[cfg(target_os = "windows")]
const BRAND_CANDIDATES: &[(&str, u32)] =
    &[("C:/Windows/Fonts/segoescb.ttf", 0), ("C:/Windows/Fonts/segoesc.ttf", 0), ("C:/Windows/Fonts/Inkfree.ttf", 0), ("C:/Windows/Fonts/georgiai.ttf", 0)];
#[cfg(target_os = "macos")]
const BRAND_CANDIDATES: &[(&str, u32)] = &[
    ("/System/Library/Fonts/Supplemental/Brush Script.ttf", 0),
    ("/System/Library/Fonts/Supplemental/Savoye LET.ttc", 0),
    ("/System/Library/Fonts/Supplemental/Apple Chancery.ttf", 0),
    ("/System/Library/Fonts/Supplemental/Georgia Italic.ttf", 0),
];
#[cfg(all(unix, not(target_os = "macos")))]
const BRAND_CANDIDATES: &[(&str, u32)] = &[
    ("/usr/share/fonts/opentype/urw-base35/Z003-MediumItalic.otf", 0),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSerif-BoldItalic.ttf", 0),
    ("/usr/share/fonts/truetype/liberation/LiberationSerif-BoldItalic.ttf", 0),
];

/// Font family name of the "Tea" wordmark (falls back to the proportional font).
pub fn brand_family() -> FontFamily {
    FontFamily::Name("brand".into())
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(definitions([MONO_CANDIDATES, CJK_CANDIDATES, HANGUL_CANDIDATES, BRAND_CANDIDATES]));
}

fn definitions([mono, ui, hangul, brand]: [&[(&str, u32)]; 4]) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    // Primary mono first: the monospace CJK fallbacks below are aligned against its metrics.
    let mono = load_font(&mut fonts, "tea-mono", mono);
    let ui = load_font(&mut fonts, "tea-ui", ui);
    // Korean (Hangul) fallback: Microsoft YaHei / PingFang (SC) do not cover Hangul.
    let hangul = load_font(&mut fonts, "tea-hangul", hangul);

    if mono.is_some() {
        fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "tea-mono".into());
    }
    if ui.is_some() {
        // Primary proportional font: native OS UI face (renders CJK + Latin consistently).
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "tea-ui".into());
    }
    if hangul.is_some() {
        fonts.families.entry(FontFamily::Proportional).or_default().push("tea-hangul".into());
    }

    let mono_metrics = mono.as_ref().and_then(|font| font.metrics);
    if let Some(ui_font) = &ui {
        // Fallback for monospace (code, logs) so CJK text in code isn't tofu; a tweaked
        // copy lifts its glyphs onto the Latin monospace baseline in mixed text.
        let factor = mono_fallback_y_offset_factor(mono_metrics, ui_font.metrics);
        add_mono_fallback(&mut fonts, "tea-ui", "tea-ui-mono", factor);
    }
    if let Some(hangul_font) = &hangul {
        let factor = mono_fallback_y_offset_factor(mono_metrics, hangul_font.metrics);
        add_mono_fallback(&mut fonts, "tea-hangul", "tea-hangul-mono", factor);
    }

    // Script-style wordmark family ("Tea"); falls back to the UI font when missing.
    // It always exists, because egui panics on text in a family that it does not know.
    let mut brand_chain = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    if load_font(&mut fonts, "tea-brand", brand).is_some() {
        brand_chain.insert(0, "tea-brand".into());
    }
    fonts.families.insert(brand_family(), brand_chain);
    fonts
}

#[cfg(test)]
#[path = "props_fonts.rs"]
mod props;
