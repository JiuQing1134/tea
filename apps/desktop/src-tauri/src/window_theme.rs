//! Native Windows title-bar theming (round 20).
//!
//! Tauri/WebView2 draws the caption bar with the system theme, so a dark or bean-green
//! app window used to sit under a default light title bar. On Windows 11 the DWM exposes
//! per-window caption/text/border colors (`DWMWA_CAPTION_COLOR` = 35, `DWMWA_TEXT_COLOR`
//! = 36, `DWMWA_BORDER_COLOR` = 34) and `DWMWA_USE_IMMERSIVE_DARK_MODE` (20) — the same
//! mechanism VS Code's window frame ends up using. We call `DwmSetWindowAttribute`
//! directly through `dwmapi.dll` (no extra crate dependency); on Windows 10 the color
//! attributes are ignored and only the dark-mode flag applies (pure black still gets a
//! dark caption there).
//!
//! Palette mapping lives here (host side) and mirrors the CSS themes in `dist/styles.css`:
//!   light  → caption #eff3f8 · text #1f2a37 · border #d9e2ec
//!   cream  → caption #eee3cc · text #3b3324 · border #d3c3a3
//!   green  → caption #b6e0bb · text #142e1d · border #a1cfa7  (豆沙绿 sidebar tone)
//!   black  → caption #000000 · text #ededed · border #242424  (+ immersive dark mode)

/// Caption palette for one theme (`caption`/`text`/`border` are `#rrggbb`; `dark` selects
/// the immersive dark-mode flag and light glyphs for the min/max/close buttons).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptionTheme {
    pub caption: u32,
    pub text: u32,
    pub border: u32,
    pub dark: bool,
}

const CAPTION_LIGHT: &str = "#eff3f8";
const TEXT_LIGHT: &str = "#1f2a37";
const BORDER_LIGHT: &str = "#d9e2ec";
const CAPTION_CREAM: &str = "#eee3cc";
const TEXT_CREAM: &str = "#3b3324";
const BORDER_CREAM: &str = "#d3c3a3";
const CAPTION_GREEN: &str = "#b6e0bb";
const TEXT_GREEN: &str = "#142e1d";
const BORDER_GREEN: &str = "#a1cfa7";
const CAPTION_BLACK: &str = "#000000";
const TEXT_BLACK: &str = "#ededed";
const BORDER_BLACK: &str = "#242424";

/// Parse `#rrggbb` into a Win32 `COLORREF` (`0x00BBGGRR`). Returns `None` for bad input.
pub fn colorref(hex: &str) -> Option<u32> {
    let s = hex.trim().trim_start_matches('#');
    if s.len() != 6 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let r = u32::from_str_radix(&s[0..2], 16).ok()?;
    let g = u32::from_str_radix(&s[2..4], 16).ok()?;
    let b = u32::from_str_radix(&s[4..6], 16).ok()?;
    Some(r | (g << 8) | (b << 16))
}

/// Caption palette for a theme id; unknown ids fall back to the default (light) palette.
pub fn caption_theme(theme: &str) -> CaptionTheme {
    let pick = |c: &str, t: &str, b: &str, dark: bool| CaptionTheme {
        caption: colorref(c).unwrap_or(0),
        text: colorref(t).unwrap_or(0),
        border: colorref(b).unwrap_or(0),
        dark,
    };
    match theme.trim().to_ascii_lowercase().as_str() {
        "black" => pick(CAPTION_BLACK, TEXT_BLACK, BORDER_BLACK, true),
        "green" => pick(CAPTION_GREEN, TEXT_GREEN, BORDER_GREEN, false),
        "cream" => pick(CAPTION_CREAM, TEXT_CREAM, BORDER_CREAM, false),
        _ => pick(CAPTION_LIGHT, TEXT_LIGHT, BORDER_LIGHT, false),
    }
}

/// Apply the DWM attributes for `theme` to a raw window handle (`HWND` as isize).
/// Returns the number of attributes the system accepted (0 on non-Windows or if the
/// DWM call fails, e.g. very old Windows); never panics.
#[cfg(windows)]
pub fn apply(hwnd: isize, theme: &str) -> u32 {
    use std::ffi::c_void;
    // `raw-dylib`: link straight against dwmapi.dll's exports (works with the GNU toolchain
    // without needing a libdwmapi.a import library in the sysroot).
    #[link(name = "dwmapi", kind = "raw-dylib")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            attr: u32,
            pv: *const c_void,
            cb: u32,
        ) -> i32;
    }
    if hwnd == 0 {
        return 0;
    }
    let pal = caption_theme(theme);
    let h = hwnd as *mut c_void;
    let mut ok = 0u32;
    // DWMWA_USE_IMMERSIVE_DARK_MODE = 20 (BOOL). Older Windows 10 builds used 19.
    let dark: u32 = if pal.dark { 1 } else { 0 };
    let dark_ptr = &dark as *const u32 as *const c_void;
    let r = unsafe { DwmSetWindowAttribute(h, 20, dark_ptr, 4) };
    if r != 0 {
        let r19 = unsafe { DwmSetWindowAttribute(h, 19, dark_ptr, 4) };
        if r19 == 0 {
            ok += 1;
        }
    } else {
        ok += 1;
    }
    for (attr, color) in [(35u32, pal.caption), (36u32, pal.text), (34u32, pal.border)] {
        let v = color;
        let r = unsafe { DwmSetWindowAttribute(h, attr, &v as *const u32 as *const c_void, 4) };
        if r == 0 {
            ok += 1;
        }
    }
    ok
}

#[cfg(not(windows))]
pub fn apply(_hwnd: isize, _theme: &str) -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colorref_is_bgr_order() {
        // COLORREF = 0x00BBGGRR
        assert_eq!(colorref("#b6e0bb"), Some(0x00BBE0B6));
        assert_eq!(colorref("000000"), Some(0));
        assert_eq!(colorref("#ededed"), Some(0x00EDEDED));
        assert_eq!(colorref("#142e1d"), Some(0x001D2E14));
        assert_eq!(colorref("#zzzzzz"), None);
        assert_eq!(colorref("#12345"), None);
        assert_eq!(colorref(""), None);
    }

    #[test]
    fn caption_palettes_per_theme() {
        let g = caption_theme("green");
        assert_eq!(g.caption, colorref("#b6e0bb").unwrap());
        assert_eq!(g.text, colorref("#142e1d").unwrap());
        assert_eq!(g.border, colorref("#a1cfa7").unwrap());
        assert!(!g.dark);

        let b = caption_theme("black");
        assert_eq!(b.caption, 0);
        assert_eq!(b.text, colorref("#ededed").unwrap());
        assert_eq!(b.border, colorref("#242424").unwrap());
        assert!(b.dark, "pure black uses immersive dark mode for the caption glyphs");

        let c = caption_theme("cream");
        assert_eq!(c.caption, colorref("#eee3cc").unwrap());
        assert!(!c.dark);

        let l = caption_theme("light");
        assert_eq!(l.caption, colorref("#eff3f8").unwrap());
        assert!(!l.dark);
        // Unknown / legacy ids (e.g. removed oat/beans) fall back to the default palette.
        assert_eq!(caption_theme("oat"), l);
        assert_eq!(caption_theme("  GREEN "), g);
        assert_eq!(caption_theme(""), l);
    }

    #[test]
    fn apply_with_null_handle_is_a_noop() {
        assert_eq!(apply(0, "green"), 0);
    }
}
