//! Cross-platform system font loading for egui.
//!
//! egui's bundled fonts cover Latin + emoji only, so we probe the OS's standard
//! CJK font and monospace font locations at startup and register them (no font
//! files are bundled with Tessera).

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use std::borrow::Cow;
use std::sync::Arc;

#[cfg(target_os = "windows")]
const CJK_CANDIDATES: &[(&str, u32)] = &[
    ("C:/Windows/Fonts/msyh.ttc", 0),
    ("C:/Windows/Fonts/simhei.ttf", 0),
    ("C:/Windows/Fonts/Deng.ttf", 0),
    ("C:/Windows/Fonts/simsun.ttc", 0),
];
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
const MONO_CANDIDATES: &[(&str, u32)] = &[
    ("C:/Windows/Fonts/CascadiaCode.ttf", 0),
    ("C:/Windows/Fonts/CascadiaMono.ttf", 0),
    ("C:/Windows/Fonts/consola.ttf", 0),
];
#[cfg(target_os = "macos")]
const MONO_CANDIDATES: &[(&str, u32)] = &[("/System/Library/Fonts/Menlo.ttc", 0), ("/System/Library/Fonts/SFNSMono.ttf", 0)];
#[cfg(all(unix, not(target_os = "macos")))]
const MONO_CANDIDATES: &[(&str, u32)] = &[
    ("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf", 0),
    ("/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf", 0),
    ("/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf", 0),
];

fn load_font(fonts: &mut FontDefinitions, name: &str, candidates: &[(&str, u32)]) -> bool {
    for (path, index) in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let data = FontData { font: Cow::Owned(bytes), index: *index, tweak: Default::default() };
            fonts.font_data.insert(name.to_string(), Arc::new(data));
            return true;
        }
    }
    false
}

#[cfg(target_os = "windows")]
const HANGUL_CANDIDATES: &[(&str, u32)] = &[("C:/Windows/Fonts/malgun.ttf", 0), ("C:/Windows/Fonts/gulim.ttc", 0)];
#[cfg(target_os = "macos")]
const HANGUL_CANDIDATES: &[(&str, u32)] = &[("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0)];
#[cfg(all(unix, not(target_os = "macos")))]
const HANGUL_CANDIDATES: &[(&str, u32)] = &[
    ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 2),
    ("/usr/share/fonts/truetype/unfonts-core/UnDotum.ttf", 0),
];


/// Script / calligraphic fonts for the "Tea" wordmark (artistic English lettering).
#[cfg(target_os = "windows")]
const BRAND_CANDIDATES: &[(&str, u32)] = &[
    ("C:/Windows/Fonts/segoescb.ttf", 0),
    ("C:/Windows/Fonts/segoesc.ttf", 0),
    ("C:/Windows/Fonts/Inkfree.ttf", 0),
    ("C:/Windows/Fonts/georgiai.ttf", 0),
];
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
    let mut fonts = FontDefinitions::default();
    if load_font(&mut fonts, "tessera-ui", CJK_CANDIDATES) {
        // Primary proportional font: native OS UI face (renders CJK + Latin consistently).
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "tessera-ui".into());
        // Fallback for monospace (code, logs) so CJK text in code isn't tofu.
        fonts.families.entry(FontFamily::Monospace).or_default().push("tessera-ui".into());
    }
    // Korean (Hangul) fallback: Microsoft YaHei / PingFang (SC) do not cover Hangul.
    if load_font(&mut fonts, "tessera-hangul", HANGUL_CANDIDATES) {
        fonts.families.entry(FontFamily::Proportional).or_default().push("tessera-hangul".into());
        fonts.families.entry(FontFamily::Monospace).or_default().push("tessera-hangul".into());
    }
    if load_font(&mut fonts, "tessera-mono", MONO_CANDIDATES) {
        fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "tessera-mono".into());
    }
    // Script-style wordmark family ("Tea"); falls back to the UI font when missing.
    let mut brand_chain: Vec<String> = Vec::new();
    if load_font(&mut fonts, "tessera-brand", BRAND_CANDIDATES) {
        brand_chain.push("tessera-brand".into());
    }
    if fonts.font_data.contains_key("tessera-ui") {
        brand_chain.push("tessera-ui".into());
    }
    if !brand_chain.is_empty() {
        fonts.families.insert(brand_family(), brand_chain);
    }
    ctx.set_fonts(fonts);
}
