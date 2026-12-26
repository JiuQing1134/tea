//! Small cross-platform helpers for window placement and shaping.
//!
//! The title bar itself is entirely self-drawn (egui) on every platform — this module
//! only covers two OS integration points that egui/winit do not expose: the monitor's
//! usable work area (excluding the taskbar/dock/panel) for the initial window placement,
//! and asking the compositor for rounded window corners where it supports that for
//! undecorated windows (Windows 11 DWM corner preference; macOS rounds decorated windows
//! natively). Both degrade to a sensible default when the platform has no such API.

/// Usable work area `(x, y, w, h)` in logical points (primary monitor).
#[cfg(windows)]
pub fn work_area() -> Option<(f32, f32, f32, f32)> {
    use std::ffi::c_void;
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[link(name = "user32", kind = "raw-dylib")]
    extern "system" {
        fn SystemParametersInfoW(action: u32, param: u32, pv: *mut c_void, win_ini: u32) -> i32;
        fn GetDpiForSystem() -> u32;
    }
    const SPI_GETWORKAREA: u32 = 0x0030;
    let mut r = Rect { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: plain Win32 query with a valid out pointer; returns 0 on failure.
    let ok = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut r as *mut Rect as *mut c_void, 0) };
    if ok == 0 || r.right <= r.left || r.bottom <= r.top {
        return None;
    }
    // SAFETY: no preconditions; 0 means "unknown" → assume 100% scaling.
    let dpi = unsafe { GetDpiForSystem() };
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    Some((
        r.left as f32 / scale,
        r.top as f32 / scale,
        (r.right - r.left) as f32 / scale,
        (r.bottom - r.top) as f32 / scale,
    ))
}

#[cfg(not(windows))]
pub fn work_area() -> Option<(f32, f32, f32, f32)> {
    None
}

/// The operating system's UI language as one of Tessera's language codes, when
/// it maps to one we ship. Used as the default UI language on first launch
/// (after the explicit setting and `TESSERA_LANG` / `LANG` env overrides).
#[cfg(windows)]
pub fn system_ui_lang() -> Option<&'static str> {
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // SAFETY: no preconditions, never fails (returns a LANGID).
    let langid = unsafe { GetUserDefaultUILanguage() };
    lang_name_for_langid(langid)
}

/// Map a Win32 LANGID to a supported language code.
fn lang_name_for_langid(langid: u16) -> Option<&'static str> {
    match langid & 0x03ff {
        0x04 => Some("zh"),
        0x11 => Some("ja"),
        0x12 => Some("ko"),
        0x19 => Some("ru"),
        0x0c => Some("fr"),
        0x07 => Some("de"),
        0x09 => Some("en"),
        _ => None,
    }
}

#[cfg(not(windows))]
pub fn system_ui_lang() -> Option<&'static str> {
    // macOS / Linux: `detect_lang` already reads LC_ALL / LC_MESSAGES / LANG,
    // which carries the system UI language on those platforms.
    None
}

/// Initial window geometry `(x, y, w, h)` in logical points, centred in the usable work
/// area so the window never slides under the Windows taskbar.
pub fn initial_geometry() -> Option<(f32, f32, f32, f32)> {
    let (wx, wy, ww, wh) = work_area()?;
    let w = (ww * 0.86).clamp(980.0, 1440.0).min(ww * 0.94);
    let h = (wh * 0.86).clamp(640.0, 940.0).min(wh * 0.94);
    let x = wx + ((ww - w) / 2.0).max(0.0);
    let y = wy + ((wh - h) / 2.0).max(0.0);
    Some((x.round(), y.round(), w.round(), h.round()))
}

/// Ask the OS for rounded window corners where it supports that for undecorated
/// windows (Windows 11 DWM `DWMWA_WINDOW_CORNER_PREFERENCE`). No-op elsewhere and on
/// older Windows (square corners, never an error).
pub fn round_corners(cc: &eframe::CreationContext<'_>) {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use std::ffi::c_void;
        #[link(name = "dwmapi", kind = "raw-dylib")]
        extern "system" {
            fn DwmSetWindowAttribute(hwnd: *mut c_void, attr: u32, pv: *const c_void, cb: u32) -> i32;
        }
        const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
        const DWMWCP_ROUND: u32 = 2;
        if let Ok(handle) = cc.window_handle() {
            if let RawWindowHandle::Win32(h) = handle.as_raw() {
                let hwnd = h.hwnd.get() as *mut c_void;
                let pref: u32 = DWMWCP_ROUND;
                // SAFETY: valid HWND for the lifetime of the window; ignored on Windows 10.
                unsafe {
                    DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const u32 as *const c_void, 4);
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = cc;
    }
}
