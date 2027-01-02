//! Windows 11 implementation of [`CuaBackend`].
//!
//! * **Enumeration** — `EnumWindows` over visible, non-tool, non-cloaked top-level windows;
//!   process image paths come from `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` +
//!   `QueryFullProcessImageNameW`, so [`WindowInfo::app_id`] and [`AppInfo::id`] are the
//!   lowercase executable path.
//! * **Screenshots** — the client area, through `PrintWindow(PW_CLIENTONLY | PW_RENDERFULLCONTENT)` into a
//!   compatible bitmap, read back as a 32bpp top-down DIB, with a `BitBlt` fallback from the
//!   client DC; BGRA pixels are converted to opaque RGBA and encoded as PNG through the `image`
//!   crate.
//! * **Input** — background mode posts `WM_*` messages to the target window; system-input mode
//!   uses `SetCursorPos` / `SendInput` (real cursor, real key events).
//! * **Accessibility (UI Automation)** — a dedicated MTA worker thread owns the `IUIAutomation`
//!   objects and the element cache, so COM interface pointers never cross threads. The first
//!   accessibility call starts the thread lazily; calls are serialised through a channel and
//!   fail with [`CuaError::UiaUnavailable`] if COM or UI Automation cannot be initialised.
//!
//! [`WindowsBackend::new`] also asks Windows for per-monitor-v2 DPI awareness (best effort) so
//! that screenshots, UIA bounding rectangles and injected input coordinates all share the same
//! physical-pixel coordinate space on high-DPI displays. Hosts that already set a DPI awareness
//! (GUI applications) keep theirs.
//!
//! Only functions that need real input injection touch the live desktop; everything else
//! (enumeration, element cache, key mapping, PNG encoding) is testable without side effects.

use crate::keys::normalize_modifiers;
use crate::png::{bgra_to_rgba, encode_client_png};
use crate::{
    canonical_key, exe_stem, normalize_app_id, normalize_click_count, unknown_element_error, validate_scroll_delta, AppInfo, AxNode, AxTree, CuaBackend,
    CuaError, KeyModifier, KeyPress, MouseButton, Screenshot, TreeOpts, WindowInfo,
};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, STILL_ACTIVE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, ScreenToClient, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS, PW_CLIENTONLY};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    AttachThreadInput, CreateProcessW, GetCurrentThreadId, GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, CREATE_NEW_PROCESS_GROUP,
    DETACHED_PROCESS, PROCESS_INFORMATION, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern, IUIAutomationSelectionItemPattern,
    IUIAutomationTreeWalker, IUIAutomationValuePattern, UIA_InvokePatternId, UIA_LegacyIAccessiblePatternId, UIA_SelectionItemPatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetClassNameW, GetClientRect, GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PostMessageW, SetCursorPos, SetForegroundWindow, ShowWindow, GWL_EXSTYLE,
    PW_RENDERFULLCONTENT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE, WM_CHAR,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WS_EX_TOOLWINDOW,
};

/// Button-state flags carried in the `wParam` of synthetic mouse messages (`winuser.h`:
/// `MK_LBUTTON`, `MK_RBUTTON`, `MK_MBUTTON`).
const MK_LBUTTON: usize = 0x0001;
const MK_RBUTTON: usize = 0x0002;
const MK_MBUTTON: usize = 0x0010;

/// Upper bounds on [`TreeOpts`] accepted by [`WindowsBackend::read_tree`] (keeps a hostile or
/// confused caller from walking an unbounded tree or recursing too deep).
const MAX_TREE_ELEMENTS: usize = 10_000;
const MAX_TREE_DEPTH: usize = 64;

/// How long [`WindowsBackend::launch`] waits for the new process to show a window or exit.
const LAUNCH_POLL_TIMEOUT: Duration = Duration::from_secs(3);
const LAUNCH_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Largest window (in pixels) the screenshot path will allocate a DIB for (~400 MB at 4 B/px).
const MAX_CAPTURE_PIXELS: usize = 100_000_000;

/// Number of interpolation steps used by [`WindowsBackend::drag`].
const DRAG_STEPS: i32 = 8;
const DRAG_STEP_DELAY: Duration = Duration::from_millis(8);

/// Number of `INPUT` events sent per `SendInput` call.
const INPUT_CHUNK: usize = 64;

/// Windows 11 Computer Use backend.
///
/// Construct with [`WindowsBackend::new`] and share as `Arc<dyn CuaBackend>` (for example via
/// [`crate::default_backend`]). The backend itself never asks for consent: callers are expected
/// to authorise the target application (by [`AppInfo::id`] and [`AppInfo::stamp`]) before calling
/// mutating or capturing methods.
pub struct WindowsBackend {
    /// Lazily started UI Automation worker thread (see [`UiaWorker`]).
    uia: Mutex<Option<Arc<UiaWorker>>>,
}

impl WindowsBackend {
    /// Create the Windows backend.
    ///
    /// Two process/thread settings are applied on a best-effort basis:
    /// * The process is asked for per-monitor-v2 DPI awareness, so screenshots, UIA bounding
    ///   rectangles and injected input coordinates share one physical-pixel coordinate space on
    ///   high-DPI displays. If the host already set a DPI awareness (typically a GUI app) the
    ///   request is ignored and the host's setting is kept.
    /// * COM is initialised as multi-threaded on the calling thread; a failure is not fatal
    ///   because all UI Automation work happens on a dedicated worker thread that initialises
    ///   COM itself (on first use).
    ///
    /// The `Result` exists so construction can be extended or replaced without breaking callers.
    pub fn new() -> Result<WindowsBackend, CuaError> {
        // Ignored when the process already has a DPI awareness (ERROR_ACCESS_DENIED) or the API
        // is unavailable on an old Windows version.
        let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        // Best effort for callers that use COM on this thread directly; ignore RPC_E_CHANGED_MODE
        // (the thread is already an STA) and any other failure.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Ok(WindowsBackend { uia: Mutex::new(None) })
    }

    /// Run `job` on the UI Automation worker thread and wait for its result.
    ///
    /// Starts the worker on first use. If the worker died (its thread panicked), the dead worker
    /// is discarded so the next call starts a fresh one.
    fn uia_call<T, F>(&self, job: F) -> Result<T, CuaError>
    where
        T: Send + 'static,
        F: FnOnce(&mut UiaState) -> Result<T, CuaError> + Send + 'static,
    {
        let worker = {
            let mut guard = self.uia.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.is_none() {
                *guard = Some(Arc::new(UiaWorker::start()?));
            }
            match guard.as_ref() {
                Some(worker) => Arc::clone(worker),
                None => return Err(CuaError::UiaUnavailable("UI Automation worker is unavailable".to_string())),
            }
        };
        match worker.call(job) {
            Ok(result) => result,
            Err(err) => {
                let mut guard = self.uia.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if guard.as_ref().is_some_and(|current| Arc::ptr_eq(current, &worker)) {
                    *guard = None;
                }
                Err(err)
            }
        }
    }
}

impl CuaBackend for WindowsBackend {
    fn list_apps(&self) -> Result<Vec<AppInfo>, CuaError> {
        let mut apps: Vec<AppInfo> = Vec::new();
        for window in enumerate_windows()? {
            if apps.iter().any(|app| app.id == window.info.app_id) {
                continue;
            }
            apps.push(AppInfo {
                id: window.info.app_id.clone(),
                name: exe_stem(&window.exe_path),
                stamp: file_stamp(Path::new(&window.exe_path)),
                exe_path: window.exe_path,
                is_running: true,
                pid: window.info.pid,
            });
        }
        apps.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(apps)
    }

    fn list_windows(&self) -> Result<Vec<WindowInfo>, CuaError> {
        Ok(enumerate_windows()?.into_iter().map(|window| window.info).collect())
    }

    fn app_windows(&self, app_id: &str) -> Result<Vec<WindowInfo>, CuaError> {
        let wanted = normalize_app_id(app_id);
        let windows: Vec<WindowInfo> = enumerate_windows()?.into_iter().map(|window| window.info).filter(|window| window.app_id == wanted).collect();
        if windows.is_empty() {
            return Err(CuaError::AppNotFound(app_id.to_string()));
        }
        Ok(windows)
    }

    fn client_size(&self, window_id: &str) -> Result<[u32; 2], CuaError> {
        let hwnd = resolve_window(window_id)?;
        let mut client = RECT::default();
        unsafe { GetClientRect(hwnd, &mut client) }.map_err(|e| CuaError::OperationFailed(format!("GetClientRect failed: {e}")))?;
        Ok([client.right.max(0) as u32, client.bottom.max(0) as u32])
    }

    fn screenshot(&self, window_id: &str) -> Result<Screenshot, CuaError> {
        let hwnd = resolve_window(window_id)?;
        if unsafe { IsIconic(hwnd) }.as_bool() {
            return Err(CuaError::ScreenshotFailed(format!("window {window_id} is minimized; call show or activate before taking a screenshot")));
        }
        let mut client = RECT::default();
        unsafe { GetClientRect(hwnd, &mut client) }.map_err(|e| CuaError::ScreenshotFailed(format!("GetClientRect failed: {e}")))?;
        let (width, height) = (client.right, client.bottom);
        if width <= 0 || height <= 0 {
            return Err(CuaError::ScreenshotFailed(format!("window {window_id} has an empty client area ({width}x{height})")));
        }
        let (left, top) = client_to_screen(hwnd, 0, 0)?;
        let window_rect = [left, top, left + width, top + height];
        let rgba = capture_client_rgba(hwnd, width, height).map_err(CuaError::ScreenshotFailed)?;
        let (png, width, height) = encode_client_png(rgba, width as u32, height as u32)?;
        Ok(Screenshot { png, width, height, window_id: window_id.to_string(), window_rect })
    }

    fn read_tree(&self, window_id: &str, opts: &TreeOpts) -> Result<AxTree, CuaError> {
        let window_id = window_id.to_string();
        let opts = *opts;
        self.uia_call(move |state| state.read_tree(&window_id, &opts))
    }

    fn invoke(&self, window_id: &str, element_id: &str) -> Result<(), CuaError> {
        let window_id = window_id.to_string();
        let element_id = element_id.to_string();
        self.uia_call(move |state| state.invoke(&window_id, &element_id))
    }

    fn set_value(&self, window_id: &str, element_id: &str, value: &str) -> Result<(), CuaError> {
        let window_id = window_id.to_string();
        let element_id = element_id.to_string();
        let value = value.to_string();
        self.uia_call(move |state| state.set_value(&window_id, &element_id, &value))
    }

    fn select(&self, window_id: &str, element_id: &str) -> Result<(), CuaError> {
        let window_id = window_id.to_string();
        let element_id = element_id.to_string();
        self.uia_call(move |state| state.select(&window_id, &element_id))
    }

    fn click(
        &self,
        window_id: &str,
        x: Option<i32>,
        y: Option<i32>,
        element_id: Option<&str>,
        button: MouseButton,
        count: u8,
        use_system_input: bool,
    ) -> Result<(), CuaError> {
        let count = normalize_click_count(count)?;
        if x.is_some() != y.is_some() {
            return Err(CuaError::InvalidArgs("x and y must be provided together".to_string()));
        }
        let hwnd = resolve_window(window_id)?;
        let mut target = x.zip(y);

        if let Some(eid) = element_id {
            // A plain left single click prefers the element's invoke / default action.
            if button == MouseButton::Left && count == 1 {
                let wid = window_id.to_string();
                let eid_owned = eid.to_string();
                match self.uia_call(move |state| state.invoke(&wid, &eid_owned)) {
                    Ok(()) => return Ok(()),
                    Err(err) if err.code() == "WINDOW_NOT_FOUND" => return Err(err),
                    // Unknown element id, missing pattern, or UIA unavailable: fall through to a
                    // pointer click on the element centre (or on explicit coordinates).
                    Err(_) => {}
                }
            }
            if target.is_none() {
                let wid = window_id.to_string();
                let eid_owned = eid.to_string();
                match self.uia_call(move |state| state.element_client_center(&wid, &eid_owned))? {
                    Some(point) => target = Some(point),
                    None => return Err(CuaError::OperationFailed(format!("element {eid} has no usable bounds; pass explicit x and y coordinates instead"))),
                }
            }
        }

        let Some((cx, cy)) = target else {
            return Err(CuaError::InvalidArgs("click requires either element_id or both x and y".to_string()));
        };
        pointer_click(hwnd, cx, cy, button, count, use_system_input)
    }

    fn type_text(&self, window_id: Option<&str>, text: &str, use_system_input: bool) -> Result<(), CuaError> {
        let hwnd = match window_id {
            Some(id) => Some(resolve_window(id)?),
            None => None,
        };
        if text.is_empty() {
            return Ok(());
        }
        if use_system_input {
            let mut events = Vec::with_capacity(text.encode_utf16().count() * 2);
            for unit in text.encode_utf16() {
                // Surrogate pairs arrive as two UTF-16 code units and are injected as two
                // key down/up pairs.
                events.push(key_input(0, unit, KEYEVENTF_UNICODE));
                events.push(key_input(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            }
            send_input(&events)
        } else {
            let Some(hwnd) = hwnd else {
                return Err(CuaError::InvalidArgs("type_text without system input requires a window_id".to_string()));
            };
            for unit in text.encode_utf16() {
                post(hwnd, WM_CHAR, WPARAM(unit as usize), LPARAM(0))?;
            }
            Ok(())
        }
    }

    fn press_key(&self, window_id: Option<&str>, key: &KeyPress, use_system_input: bool) -> Result<(), CuaError> {
        let canonical = canonical_key(&key.key)?;
        let (vk, extended) = key_to_vk(&canonical)?;
        let hwnd = match window_id {
            Some(id) => Some(resolve_window(id)?),
            None => None,
        };
        let modifiers = normalize_modifiers(&key.modifiers);
        let modifier_vks: Vec<(u16, bool)> = modifiers.iter().map(|modifier| modifier_to_vk(*modifier)).collect();

        if use_system_input {
            let mut events = Vec::with_capacity(modifier_vks.len() * 2 + 2);
            for &(modifier_vk, modifier_ext) in &modifier_vks {
                let mut flags = KEYBD_EVENT_FLAGS::default();
                if modifier_ext {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                events.push(key_input(modifier_vk, scan_code(modifier_vk), flags));
            }
            let mut down_flags = KEYBD_EVENT_FLAGS::default();
            if extended {
                down_flags |= KEYEVENTF_EXTENDEDKEY;
            }
            let scan = scan_code(vk);
            events.push(key_input(vk, scan, down_flags));
            events.push(key_input(vk, scan, down_flags | KEYEVENTF_KEYUP));
            for &(modifier_vk, modifier_ext) in modifier_vks.iter().rev() {
                let mut flags = KEYEVENTF_KEYUP;
                if modifier_ext {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                events.push(key_input(modifier_vk, scan_code(modifier_vk), flags));
            }
            send_input(&events)
        } else {
            let Some(hwnd) = hwnd else {
                return Err(CuaError::InvalidArgs("press_key without system input requires a window_id".to_string()));
            };
            // Alt is a system key: its messages (and the main key's messages while Alt is held)
            // use the WM_SYSKEY* variants, as real keyboard input does.
            let alt = modifiers.contains(&KeyModifier::Alt);
            for &(modifier_vk, modifier_ext) in &modifier_vks {
                let msg = if modifier_vk == VK_MENU { WM_SYSKEYDOWN } else { WM_KEYDOWN };
                post(hwnd, msg, WPARAM(modifier_vk as usize), key_msg_lparam(modifier_vk, modifier_ext, false))?;
            }
            let down_msg = if alt { WM_SYSKEYDOWN } else { WM_KEYDOWN };
            let up_msg = if alt { WM_SYSKEYUP } else { WM_KEYUP };
            post(hwnd, down_msg, WPARAM(vk as usize), key_msg_lparam(vk, extended, false))?;
            post(hwnd, up_msg, WPARAM(vk as usize), key_msg_lparam(vk, extended, true))?;
            for &(modifier_vk, modifier_ext) in modifier_vks.iter().rev() {
                let msg = if modifier_vk == VK_MENU { WM_SYSKEYUP } else { WM_KEYUP };
                post(hwnd, msg, WPARAM(modifier_vk as usize), key_msg_lparam(modifier_vk, modifier_ext, true))?;
            }
            Ok(())
        }
    }

    fn scroll(&self, window_id: &str, x: i32, y: i32, delta_y: i32, use_system_input: bool) -> Result<(), CuaError> {
        let delta_y = validate_scroll_delta(delta_y)?;
        let hwnd = resolve_window(window_id)?;
        let wheel = wheel_delta(delta_y);
        let (screen_x, screen_y) = client_to_screen(hwnd, x, y)?;
        if use_system_input {
            unsafe { SetCursorPos(screen_x, screen_y) }.map_err(|e| CuaError::OperationFailed(format!("SetCursorPos failed: {e}")))?;
            thread::sleep(Duration::from_millis(10));
            let event = mouse_input(0, 0, wheel as u32, MOUSEEVENTF_WHEEL);
            send_input(&[event])
        } else {
            // WM_MOUSEWHEEL carries the signed wheel delta in the high word of wParam and screen
            // coordinates in lParam.
            let wparam = ((wheel as i16 as u16) as usize) << 16;
            post(hwnd, WM_MOUSEWHEEL, WPARAM(wparam), pack_xy(screen_x, screen_y))
        }
    }

    fn drag(&self, window_id: &str, from: (i32, i32), to: (i32, i32), button: MouseButton, use_system_input: bool) -> Result<(), CuaError> {
        let hwnd = resolve_window(window_id)?;
        if use_system_input {
            let (from_x, from_y) = client_to_screen(hwnd, from.0, from.1)?;
            let (to_x, to_y) = client_to_screen(hwnd, to.0, to.1)?;
            let (down, up) = mouse_button_flags(button);
            move_pointer_to_screen(from_x, from_y)?;
            thread::sleep(Duration::from_millis(10));
            send_input(&[mouse_input(0, 0, 0, down)])?;
            // Always release the button, even if an intermediate move fails.
            let mut move_result = Ok(());
            for step in 1..=DRAG_STEPS {
                let sx = lerp_i32(from_x, to_x, step, DRAG_STEPS);
                let sy = lerp_i32(from_y, to_y, step, DRAG_STEPS);
                if let Err(err) = move_pointer_to_screen(sx, sy) {
                    move_result = Err(err);
                    break;
                }
                thread::sleep(DRAG_STEP_DELAY);
            }
            let up_result = send_input(&[mouse_input(0, 0, 0, up)]);
            move_result.and(up_result)
        } else {
            let (down_msg, up_msg, _, mk) = message_button_flags(button);
            post(hwnd, WM_MOUSEMOVE, WPARAM(0), pack_xy(from.0, from.1))?;
            post(hwnd, down_msg, WPARAM(mk), pack_xy(from.0, from.1))?;
            // Always post the button-up, even if an intermediate move fails.
            let mut move_result = Ok(());
            for step in 1..=DRAG_STEPS {
                let cx = lerp_i32(from.0, to.0, step, DRAG_STEPS);
                let cy = lerp_i32(from.1, to.1, step, DRAG_STEPS);
                if let Err(err) = post(hwnd, WM_MOUSEMOVE, WPARAM(mk), pack_xy(cx, cy)) {
                    move_result = Err(err);
                    break;
                }
            }
            let up_result = post(hwnd, up_msg, WPARAM(mk), pack_xy(to.0, to.1));
            move_result.and(up_result)
        }
    }

    fn mouse_move(&self, window_id: &str, x: i32, y: i32, use_system_input: bool) -> Result<(), CuaError> {
        let hwnd = resolve_window(window_id)?;
        if use_system_input {
            let (screen_x, screen_y) = client_to_screen(hwnd, x, y)?;
            move_pointer_to_screen(screen_x, screen_y)
        } else {
            post(hwnd, WM_MOUSEMOVE, WPARAM(0), pack_xy(x, y))
        }
    }

    fn show(&self, window_id: &str) -> Result<(), CuaError> {
        let hwnd = resolve_window(window_id)?;
        let command = if unsafe { IsIconic(hwnd) }.as_bool() { SW_RESTORE } else { SW_SHOWNOACTIVATE };
        let _ = unsafe { ShowWindow(hwnd, command) };
        Ok(())
    }

    fn activate(&self, window_id: &str) -> Result<(), CuaError> {
        let hwnd = resolve_window(window_id)?;
        let minimized = unsafe { IsIconic(hwnd) }.as_bool();
        let _ = unsafe { ShowWindow(hwnd, if minimized { SW_RESTORE } else { SW_SHOW }) };
        if unsafe { GetForegroundWindow() } == hwnd {
            return Ok(());
        }
        let _ = unsafe { SetForegroundWindow(hwnd) };
        if unsafe { GetForegroundWindow() } == hwnd {
            return Ok(());
        }
        // Foreground-lock workaround: temporarily share the input queue with the current
        // foreground thread (and the target window's thread), raise the window, then request the
        // foreground again.
        let foreground = unsafe { GetForegroundWindow() };
        let current_thread = unsafe { GetCurrentThreadId() };
        let foreground_thread = if foreground.0.is_null() { 0 } else { unsafe { GetWindowThreadProcessId(foreground, None) } };
        let target_thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
        let mut attached: Vec<u32> = Vec::new();
        for tid in [foreground_thread, target_thread] {
            if tid != 0 && tid != current_thread && unsafe { AttachThreadInput(current_thread, tid, true) }.as_bool() {
                attached.push(tid);
            }
        }
        let _ = unsafe { BringWindowToTop(hwnd) };
        let _ = unsafe { SetForegroundWindow(hwnd) };
        for tid in attached {
            let _ = unsafe { AttachThreadInput(current_thread, tid, false) };
        }
        // Best effort: Windows may still refuse to hand over the foreground (foreground lock).
        // The window has been restored and raised, so report success.
        Ok(())
    }

    fn launch(&self, target: &str) -> Result<AppInfo, CuaError> {
        let target = target.trim();
        if target.is_empty() {
            return Err(CuaError::InvalidArgs("launch target must not be empty".to_string()));
        }
        // 1. An already-running application (canonical app id, i.e. lowercase exe path).
        let wanted = normalize_app_id(target);
        if let Some(app) = self.list_apps()?.into_iter().find(|app| app.id == wanted) {
            return Ok(app);
        }
        // 2. An executable path: must look like a path and exist on disk.
        let looks_like_path = target.contains(['\\', '/']) || target.to_ascii_lowercase().ends_with(".exe");
        if !looks_like_path {
            return Err(CuaError::Unsupported(format!(
                "launch target `{target}` is neither a running app id nor an executable path; pass an absolute .exe path"
            )));
        }
        if !Path::new(target).is_file() {
            return Err(CuaError::AppNotFound(format!("executable not found: {target}")));
        }
        let exe_path = absolute_exe_path(target);
        let app_id = normalize_app_id(&exe_path);
        let stamp = file_stamp(Path::new(&exe_path));
        let name = exe_stem(&exe_path);
        let created_pid = spawn_detached(&exe_path)?;

        // Poll briefly for a window owned by the new process, or for the process to exit.
        let deadline = Instant::now() + LAUNCH_POLL_TIMEOUT;
        let mut window_pid: Option<u32> = None;
        loop {
            if let Ok(windows) = enumerate_windows() {
                window_pid = windows.into_iter().find(|window| window.info.app_id == app_id).and_then(|window| window.info.pid);
            }
            if window_pid.is_some() || !process_alive(created_pid) || Instant::now() >= deadline {
                break;
            }
            thread::sleep(LAUNCH_POLL_INTERVAL);
        }
        let alive = process_alive(created_pid);
        let is_running = window_pid.is_some() || alive;
        let pid = window_pid.or_else(|| alive.then_some(created_pid));
        Ok(AppInfo { id: app_id, name, exe_path, is_running, pid, stamp })
    }
}

/// Windows virtual-key code for Alt (`VK_MENU`), used to choose `WM_SYSKEY*` messages.
const VK_MENU: u16 = 0x12;

// ---------------------------------------------------------------------------------------------
// Pure helpers (unit-tested below, no side effects)
// ---------------------------------------------------------------------------------------------

/// Parse a window id such as `"0x00010202"` (hex, optional `0x` prefix) into an `HWND`.
///
/// A zero handle and malformed / oversized strings are rejected with
/// [`CuaError::InvalidArgs`].
pub(crate) fn parse_hwnd(window_id: &str) -> Result<HWND, CuaError> {
    let text = window_id.trim();
    let hex = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    let invalid = || CuaError::InvalidArgs(format!("invalid window id `{window_id}`: expected hex like 0x00010202"));
    if hex.is_empty() || hex.len() > 16 {
        return Err(invalid());
    }
    let raw = u64::from_str_radix(hex, 16).map_err(|_| invalid())?;
    let raw = usize::try_from(raw).map_err(|_| invalid())?;
    if raw == 0 {
        return Err(CuaError::InvalidArgs(format!("invalid window id `{window_id}`: the null handle is not a window")));
    }
    Ok(HWND(raw as *mut c_void))
}

/// Format an `HWND` as an opaque window id (`"0x{:08x}"`, more digits only for handles that do
/// not fit in 32 bits).
pub(crate) fn format_hwnd(hwnd: HWND) -> String {
    format!("0x{:08x}", hwnd.0 as usize)
}

/// Pack two client coordinates into the `lParam` layout used by mouse messages (signed 16-bit
/// `x` in the low word, signed 16-bit `y` in the high word).
pub(crate) fn pack_xy(x: i32, y: i32) -> LPARAM {
    let low = (x as u16) as u32;
    let high = (y as u16) as u32;
    LPARAM(((high << 16) | low) as isize)
}

/// Map a point in screen pixels onto the `0..=65535` absolute coordinate space of a virtual
/// screen whose origin is `(vx, vy)` and size is `vw x vh`.
///
/// Returns `None` for degenerate metrics (a virtual screen with no extent), in which case
/// callers fall back to `SetCursorPos`. Results are clamped to `0..=65535`.
pub(crate) fn normalize_screen_point(screen_x: i32, screen_y: i32, vx: i32, vy: i32, vw: i32, vh: i32) -> Option<(i32, i32)> {
    if vw <= 1 || vh <= 1 {
        return None;
    }
    let span_x = (vw - 1) as f64;
    let span_y = (vh - 1) as f64;
    let nx = ((screen_x as f64 - vx as f64) * 65535.0 / span_x).round() as i64;
    let ny = ((screen_y as f64 - vy as f64) * 65535.0 / span_y).round() as i64;
    Some((nx.clamp(0, 65535) as i32, ny.clamp(0, 65535) as i32))
}

/// Map a canonical key name (see [`crate::canonical_key`]) to its Windows virtual-key code and
/// whether the key is an extended key (arrow cluster, Insert/Delete/Home/End/PageUp/PageDown;
/// these need `KEYEVENTF_EXTENDEDKEY` and scan-code bit 24).
pub(crate) fn key_to_vk(canonical: &str) -> Result<(u16, bool), CuaError> {
    let mapping = match canonical {
        "enter" => (0x0D, false),     // VK_RETURN
        "tab" => (0x09, false),       // VK_TAB
        "esc" => (0x1B, false),       // VK_ESCAPE
        "backspace" => (0x08, false), // VK_BACK
        "delete" => (0x2E, true),     // VK_DELETE
        "space" => (0x20, false),     // VK_SPACE
        "up" => (0x26, true),         // VK_UP
        "down" => (0x28, true),       // VK_DOWN
        "left" => (0x25, true),       // VK_LEFT
        "right" => (0x27, true),      // VK_RIGHT
        "home" => (0x24, true),       // VK_HOME
        "end" => (0x23, true),        // VK_END
        "pageup" => (0x21, true),     // VK_PRIOR
        "pagedown" => (0x22, true),   // VK_NEXT
        "f1" => (0x70, false),        // VK_F1
        "f2" => (0x71, false),
        "f3" => (0x72, false),
        "f4" => (0x73, false),
        "f5" => (0x74, false),
        "f6" => (0x75, false),
        "f7" => (0x76, false),
        "f8" => (0x77, false),
        "f9" => (0x78, false),
        "f10" => (0x79, false),
        "f11" => (0x7A, false),
        "f12" => (0x7B, false), // VK_F12
        // Punctuation keys (US layout OEM virtual keys).
        "comma" => (0xBC, false),        // VK_OEM_COMMA
        "period" => (0xBE, false),       // VK_OEM_PERIOD
        "minus" => (0xBD, false),        // VK_OEM_MINUS
        "equal" => (0xBB, false),        // VK_OEM_PLUS
        "slash" => (0xBF, false),        // VK_OEM_2
        "backslash" => (0xDC, false),    // VK_OEM_5
        "semicolon" => (0xBA, false),    // VK_OEM_1
        "quote" => (0xDE, false),        // VK_OEM_7
        "backtick" => (0xC0, false),     // VK_OEM_3
        "bracketleft" => (0xDB, false),  // VK_OEM_4
        "bracketright" => (0xDD, false), // VK_OEM_6
        _ => {
            let bytes = canonical.as_bytes();
            return match bytes {
                [ch @ b'a'..=b'z'] => Ok((ch.to_ascii_uppercase() as u16, false)), // VK_A..VK_Z == ASCII uppercase
                [digit @ b'0'..=b'9'] => Ok((*digit as u16, false)),               // VK_0..VK_9 == ASCII digits
                _ => Err(CuaError::InvalidArgs(format!("unknown key name `{canonical}`"))),
            };
        }
    };
    Ok(mapping)
}

/// Virtual-key code (and extended flag) for a [`KeyModifier`].
pub(crate) fn modifier_to_vk(modifier: KeyModifier) -> (u16, bool) {
    match modifier {
        KeyModifier::Ctrl => (0x11, false),  // VK_CONTROL
        KeyModifier::Shift => (0x10, false), // VK_SHIFT
        KeyModifier::Alt => (0x12, false),   // VK_MENU
        KeyModifier::Win => (0x5B, true),    // VK_LWIN (extended)
    }
}

/// Build the `lParam` of a `WM_KEYDOWN` / `WM_KEYUP` message from a scan code.
///
/// Layout: repeat count 1 in bits 0–15, scan code in bits 16–23, extended flag in bit 24, and
/// for key-up the previous-state (bit 30) and transition (bit 31) flags.
pub(crate) fn key_lparam(scan: u16, extended: bool, up: bool) -> LPARAM {
    let mut lparam: u32 = 1 | (((scan & 0xFF) as u32) << 16);
    if extended {
        lparam |= 1 << 24;
    }
    if up {
        lparam |= (1 << 30) | (1 << 31);
    }
    LPARAM(lparam as isize)
}

/// UIA control-type id to lowercase role name. Unknown ids map to `"custom"`.
const CONTROL_TYPES: &[(i32, &str)] = &[
    (50000, "button"),
    (50001, "calendar"),
    (50002, "checkbox"),
    (50003, "combobox"),
    (50004, "edit"),
    (50005, "hyperlink"),
    (50006, "image"),
    (50007, "listitem"),
    (50008, "list"),
    (50009, "menu"),
    (50010, "menubar"),
    (50011, "menuitem"),
    (50012, "progressbar"),
    (50013, "radiobutton"),
    (50014, "scrollbar"),
    (50015, "slider"),
    (50016, "spinner"),
    (50017, "statusbar"),
    (50018, "tab"),
    (50019, "tabitem"),
    (50020, "text"),
    (50021, "toolbar"),
    (50022, "tooltip"),
    (50023, "tree"),
    (50024, "treeitem"),
    (50025, "custom"),
    (50026, "group"),
    (50027, "thumb"),
    (50028, "datagrid"),
    (50029, "dataitem"),
    (50030, "document"),
    (50031, "splitbutton"),
    (50032, "window"),
    (50033, "pane"),
    (50034, "header"),
    (50035, "headeritem"),
    (50036, "table"),
    (50037, "titlebar"),
    (50038, "separator"),
    (50039, "semanticzoom"),
    (50040, "appbar"),
];

/// Lowercase role name for a UIA control-type id (see [`CONTROL_TYPES`]).
pub(crate) fn control_type_name(control_type: i32) -> &'static str {
    CONTROL_TYPES.iter().find(|(id, _)| *id == control_type).map_or("custom", |(_, name)| name)
}

/// Executable fingerprint `"<file size>:<mtime unix secs>:<sha256 hex>"`, or `""` when the
/// file, its metadata, or its contents cannot be read.
///
/// The content hash makes the fingerprint change when the binary bytes change, even for a
/// same-size replacement that preserves the modification time (INV-B-21), so a persisted
/// "Allow always" grant cannot be reused for swapped content. Files up to 1 MiB are hashed
/// in full; larger binaries hash eight evenly spaced 32 KiB windows (including the start and
/// end) so `list_apps` stays fast instead of reading hundreds of megabytes per call.
pub(crate) fn file_stamp(path: &Path) -> String {
    let Ok(metadata) = fs::metadata(path) else {
        return String::new();
    };
    let Ok(modified) = metadata.modified() else {
        return String::new();
    };
    let secs = modified.duration_since(UNIX_EPOCH).map(|duration| duration.as_secs()).unwrap_or(0);
    let Some(hash) = content_digest(path, metadata.len()) else {
        return String::new();
    };
    format!("{}:{}:{}", metadata.len(), secs, hash)
}

/// Bytes hashed from the start/middle/end region of files larger than
/// [`FULL_HASH_LIMIT`] (full content is hashed for smaller files).
const FULL_HASH_LIMIT: u64 = 1024 * 1024;
const SAMPLE_WINDOW: usize = 32 * 1024;
const SAMPLE_COUNT: u64 = 8;

fn content_digest(path: &Path, len: u64) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(len.to_le_bytes());
    if len <= FULL_HASH_LIMIT {
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
    } else {
        let window = SAMPLE_WINDOW as u64;
        let step = (len - window) / (SAMPLE_COUNT - 1);
        let mut buf = vec![0u8; SAMPLE_WINDOW];
        for i in 0..SAMPLE_COUNT {
            file.seek(SeekFrom::Start(step * i)).ok()?;
            let mut filled = 0;
            while filled < buf.len() {
                let n = file.read(&mut buf[filled..]).ok()?;
                if n == 0 {
                    return None;
                }
                filled += n;
            }
            hasher.update(&buf);
        }
    }
    let digest = hasher.finalize();
    let mut hash = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hash, "{byte:02x}");
    }
    Some(hash)
}

/// Signed wheel delta for `delta_y` notches: positive `delta_y` scrolls down (content moves up),
/// which is a negative wheel delta (`MOUSEEVENTF_WHEEL` / `WM_MOUSEWHEEL` convention).
pub(crate) fn wheel_delta(delta_y: i32) -> i32 {
    -120 * delta_y
}

/// Linearly interpolate `from` toward `to` at `step` of `steps` (endpoints exact at `steps`).
pub(crate) fn lerp_i32(from: i32, to: i32, step: i32, steps: i32) -> i32 {
    let delta = to as i64 - from as i64;
    (from as i64 + delta * step as i64 / steps as i64) as i32
}

/// Resolve an executable path to an absolute path without the `\\?\` verbatim prefix, so it can
/// be compared with `QueryFullProcessImageNameW` output. Returns the input unchanged when it
/// cannot be canonicalised.
pub(crate) fn absolute_exe_path(path: &str) -> String {
    match fs::canonicalize(path) {
        Ok(canonical) => {
            let text = canonical.to_string_lossy().into_owned();
            if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
                format!(r"\\{rest}")
            } else if let Some(rest) = text.strip_prefix(r"\\?\") {
                rest.to_string()
            } else {
                text
            }
        }
        Err(_) => path.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Win32 wrappers
// ---------------------------------------------------------------------------------------------

/// Parse `window_id` and verify the window still exists.
fn resolve_window(window_id: &str) -> Result<HWND, CuaError> {
    let hwnd = parse_hwnd(window_id)?;
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Err(CuaError::WindowNotFound(window_id.to_string()));
    }
    Ok(hwnd)
}

/// Convert window-relative client coordinates into screen pixels.
fn client_to_screen(hwnd: HWND, x: i32, y: i32) -> Result<(i32, i32), CuaError> {
    let mut point = POINT { x, y };
    if !unsafe { ClientToScreen(hwnd, &mut point) }.as_bool() {
        return Err(CuaError::OperationFailed(format!("ClientToScreen failed: {}", windows::core::Error::from_win32())));
    }
    Ok((point.x, point.y))
}

/// Virtual screen bounds `(x, y, width, height)` covering all monitors.
fn virtual_screen_metrics() -> (i32, i32, i32, i32) {
    unsafe {
        (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
    }
}

/// Build a mouse `INPUT` event.
fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: mouse_data, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

/// Build a keyboard `INPUT` event.
fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

/// Inject `events` through `SendInput` in chunks; fails with [`CuaError::OperationFailed`] when
/// any event is rejected (for example because the foreground window is elevated and UIPI
/// blocks the injection, or the desktop is locked).
fn send_input(events: &[INPUT]) -> Result<(), CuaError> {
    if events.is_empty() {
        return Ok(());
    }
    let event_size = size_of::<INPUT>() as i32;
    for chunk in events.chunks(INPUT_CHUNK) {
        let sent = unsafe { SendInput(chunk, event_size) };
        if sent as usize != chunk.len() {
            return Err(CuaError::OperationFailed(format!(
                "SendInput injected {sent} of {} input events; the target window may be elevated (UIPI) or the desktop locked",
                chunk.len()
            )));
        }
    }
    Ok(())
}

/// Post a window message, mapping failure to [`CuaError::OperationFailed`].
fn post(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Result<(), CuaError> {
    unsafe { PostMessageW(Some(hwnd), msg, wparam, lparam) }.map_err(|e| CuaError::OperationFailed(format!("PostMessageW(0x{msg:04x}) failed: {e}")))
}

/// `(down, up)` mouse event flags for a button.
fn mouse_button_flags(button: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

/// `(down message, up message, double-click message, button-state flag)` for a button.
fn message_button_flags(button: MouseButton) -> (u32, u32, u32, usize) {
    match button {
        MouseButton::Left => (WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, MK_LBUTTON),
        MouseButton::Right => (WM_RBUTTONDOWN, WM_RBUTTONUP, WM_RBUTTONDBLCLK, MK_RBUTTON),
        MouseButton::Middle => (WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MBUTTONDBLCLK, MK_MBUTTON),
    }
}

/// Hardware scan code for a virtual key (low byte of `MapVirtualKeyW` output).
fn scan_code(vk: u16) -> u16 {
    (unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } & 0xFF) as u16
}

/// `lParam` for a key message, looking up the scan code with `MapVirtualKeyW`.
fn key_msg_lparam(vk: u16, extended: bool, up: bool) -> LPARAM {
    key_lparam(scan_code(vk), extended, up)
}

/// Move the real pointer to screen pixel `(screen_x, screen_y)` using `SendInput` absolute
/// coordinates across the virtual desktop, falling back to `SetCursorPos` when the virtual
/// screen metrics are degenerate.
fn move_pointer_to_screen(screen_x: i32, screen_y: i32) -> Result<(), CuaError> {
    let (vx, vy, vw, vh) = virtual_screen_metrics();
    match normalize_screen_point(screen_x, screen_y, vx, vy, vw, vh) {
        Some((normalized_x, normalized_y)) => {
            let flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
            send_input(&[mouse_input(normalized_x, normalized_y, 0, flags)])
        }
        None => unsafe { SetCursorPos(screen_x, screen_y) }.map_err(|e| CuaError::OperationFailed(format!("SetCursorPos failed: {e}"))),
    }
}

/// Click at window-relative client coordinates `(x, y)`.
///
/// * `use_system_input = true`: move the real cursor with `SetCursorPos`, then inject button
///   events through `SendInput` (a second down/up pair for `count == 2`).
/// * `use_system_input = false`: post `WM_*BUTTONDOWN` / `WM_*BUTTONUP` (and `*DBLCLK` for
///   `count == 2`) with client coordinates packed into `lParam` and the button flag in `wParam`.
fn pointer_click(hwnd: HWND, x: i32, y: i32, button: MouseButton, count: u8, use_system_input: bool) -> Result<(), CuaError> {
    if use_system_input {
        let (screen_x, screen_y) = client_to_screen(hwnd, x, y)?;
        unsafe { SetCursorPos(screen_x, screen_y) }.map_err(|e| CuaError::OperationFailed(format!("SetCursorPos failed: {e}")))?;
        // Give hover/focus tracking a moment to process the move before the buttons go down.
        thread::sleep(Duration::from_millis(10));
        let (down, up) = mouse_button_flags(button);
        send_input(&[mouse_input(0, 0, 0, down), mouse_input(0, 0, 0, up)])?;
        if count == 2 {
            // The second press lands well inside the system double-click time, so Windows
            // delivers a double-click message to the target window.
            thread::sleep(Duration::from_millis(10));
            send_input(&[mouse_input(0, 0, 0, down), mouse_input(0, 0, 0, up)])?;
        }
        Ok(())
    } else {
        let lparam = pack_xy(x, y);
        let (down_msg, up_msg, dbl_click_msg, mk) = message_button_flags(button);
        post(hwnd, down_msg, WPARAM(mk), lparam)?;
        post(hwnd, up_msg, WPARAM(mk), lparam)?;
        if count == 2 {
            post(hwnd, dbl_click_msg, WPARAM(mk), lparam)?;
            post(hwnd, up_msg, WPARAM(mk), lparam)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Window / process enumeration
// ---------------------------------------------------------------------------------------------

/// A top-level window plus the full executable path of its process.
struct EnumeratedWindow {
    info: WindowInfo,
    exe_path: String,
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is the `&mut Vec<HWND>` pointer passed by `enumerate_windows`, which
    // outlives the synchronous `EnumWindows` call. Pushing cannot unwind.
    let handles = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
    handles.push(hwnd);
    BOOL(1)
}

/// Enumerate visible top-level application windows in Z-order (front to back).
fn enumerate_windows() -> Result<Vec<EnumeratedWindow>, CuaError> {
    let mut handles: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(enum_windows_proc), LPARAM(&mut handles as *mut Vec<HWND> as isize)) }
        .map_err(|e| CuaError::OperationFailed(format!("EnumWindows failed: {e}")))?;
    let mut windows = Vec::with_capacity(handles.len());
    for hwnd in handles {
        if let Some(window) = describe_window(hwnd) {
            windows.push(window);
        }
    }
    Ok(windows)
}

/// Describe one top-level window, or return `None` when it should not be listed: invisible,
/// tool window, DWM-cloaked, empty rectangle, or owned by a process whose image path cannot be
/// queried (such windows could not be authorised by exe path anyway).
fn describe_window(hwnd: HWND) -> Option<EnumeratedWindow> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if ex_style & (WS_EX_TOOLWINDOW.0 as isize) != 0 {
            return None;
        }
        // Suspended UWP apps and hidden shell surfaces are visible but cloaked by DWM.
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, size_of::<u32>() as u32).is_ok() && cloaked != 0 {
            return None;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() || rect.right <= rect.left || rect.bottom <= rect.top {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid as *mut u32));
        if pid == 0 {
            return None;
        }
        let exe_path = process_image_path(pid)?;
        if exe_path.is_empty() {
            return None;
        }
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let client_size = [(client.right - client.left).max(0) as u32, (client.bottom - client.top).max(0) as u32];
        Some(EnumeratedWindow {
            info: WindowInfo {
                window_id: format_hwnd(hwnd),
                title: window_text(hwnd),
                class: window_class(hwnd),
                app_id: normalize_app_id(&exe_path),
                pid: Some(pid),
                rect: [rect.left, rect.top, rect.right, rect.bottom],
                client_size,
                minimized: IsIconic(hwnd).as_bool(),
                visible: true,
            },
            exe_path,
        })
    }
}

/// Window title (`GetWindowTextW`).
fn window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; (len as usize + 1).min(4096)];
        let copied = GetWindowTextW(hwnd, &mut buffer);
        if copied <= 0 {
            return String::new();
        }
        let copied = (copied as usize).min(buffer.len());
        String::from_utf16_lossy(&buffer[..copied])
    }
}

/// Window class name (`GetClassNameW`).
fn window_class(hwnd: HWND) -> String {
    unsafe {
        let mut buffer = [0u16; 256];
        let len = GetClassNameW(hwnd, &mut buffer);
        if len <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buffer[..(len as usize).min(buffer.len())])
    }
}

/// Full executable path for a process id (`OpenProcess` + `QueryFullProcessImageNameW`).
fn process_image_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = vec![0u16; 4096];
        let mut len = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut len);
        let _ = CloseHandle(handle);
        result.ok()?;
        let len = (len as usize).min(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..len]))
    }
}

// ---------------------------------------------------------------------------------------------
// Screenshots
// ---------------------------------------------------------------------------------------------

/// GDI objects for one capture; released in reverse creation order on drop (also on error
/// paths). The bitmap is deselected from the memory DC before it is deleted.
struct GdiGuard {
    hwnd: HWND,
    client_dc: HDC,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    bitmap_restored: bool,
}

impl GdiGuard {
    fn restore_bitmap(&mut self) {
        if !self.bitmap_restored {
            let _ = unsafe { SelectObject(self.mem_dc, self.old_bitmap) };
            self.bitmap_restored = true;
        }
    }
}

impl Drop for GdiGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.bitmap_restored {
                let _ = SelectObject(self.mem_dc, self.old_bitmap);
            }
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.mem_dc);
            let _ = ReleaseDC(Some(self.hwnd), self.client_dc);
        }
    }
}

/// Capture the client area as opaque RGBA pixels (top row first).
///
/// Uses `PrintWindow(PW_CLIENTONLY | PW_RENDERFULLCONTENT)` so DWM-composited and occluded windows render
/// correctly; when `PrintWindow` fails, falls back to `BitBlt` from the client DC.
fn capture_client_rgba(hwnd: HWND, width: i32, height: i32) -> Result<Vec<u8>, String> {
    let pixel_count = (width as usize).checked_mul(height as usize).ok_or_else(|| "window dimensions overflow".to_string())?;
    if pixel_count > MAX_CAPTURE_PIXELS {
        return Err(format!("window is too large to capture ({width}x{height})"));
    }
    unsafe {
        let client_dc = GetDC(Some(hwnd));
        if client_dc.0.is_null() {
            return Err(format!("GetDC failed: {}", windows::core::Error::from_win32()));
        }
        let mem_dc = CreateCompatibleDC(Some(client_dc));
        if mem_dc.0.is_null() {
            let error = windows::core::Error::from_win32();
            ReleaseDC(Some(hwnd), client_dc);
            return Err(format!("CreateCompatibleDC failed: {error}"));
        }
        let bitmap = CreateCompatibleBitmap(client_dc, width, height);
        if bitmap.0.is_null() {
            let error = windows::core::Error::from_win32();
            let _ = DeleteDC(mem_dc);
            ReleaseDC(Some(hwnd), client_dc);
            return Err(format!("CreateCompatibleBitmap failed: {error}"));
        }
        let old_bitmap = SelectObject(mem_dc, HGDIOBJ(bitmap.0));
        let mut guard = GdiGuard { hwnd, client_dc, mem_dc, bitmap, old_bitmap, bitmap_restored: false };

        let printed = PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(PW_CLIENTONLY.0 | PW_RENDERFULLCONTENT)).as_bool();
        if !printed {
            BitBlt(mem_dc, 0, 0, width, height, Some(client_dc), 0, 0, SRCCOPY).map_err(|e| format!("PrintWindow and BitBlt both failed: {e}"))?;
        }

        // GetDIBits requires the bitmap not to be selected into a device context.
        guard.restore_bitmap();

        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height; // negative height: top-down rows
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB.0;

        let mut bgra = vec![0u8; pixel_count * 4];
        let copied = GetDIBits(mem_dc, guard.bitmap, 0, height as u32, Some(bgra.as_mut_ptr() as *mut c_void), &mut info, DIB_RGB_COLORS);
        if copied == 0 {
            return Err(format!("GetDIBits failed: {}", windows::core::Error::from_win32()));
        }
        Ok(bgra_to_rgba(&bgra))
    }
}

// ---------------------------------------------------------------------------------------------
// Process launch
// ---------------------------------------------------------------------------------------------

/// Start `exe_path` detached from Tea (`CreateProcessW`, no handle inheritance, no console
/// window, its own process group). Returns the new process id.
fn spawn_detached(exe_path: &str) -> Result<u32, CuaError> {
    let application: Vec<u16> = exe_path.encode_utf16().chain(std::iter::once(0)).collect();
    // CreateProcessW may rewrite the command-line buffer, so it must be mutable and owned.
    let mut command_line: Vec<u16> = format!("\"{exe_path}\"").encode_utf16().chain(std::iter::once(0)).collect();
    let startup = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..STARTUPINFOW::default() };
    let mut process_info = PROCESS_INFORMATION::default();
    let flags = CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS;
    unsafe {
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            None,
            PCWSTR::null(),
            &startup,
            &mut process_info,
        )
    }
    .map_err(|e| CuaError::OperationFailed(format!("failed to start `{exe_path}`: {e}")))?;
    let pid = process_info.dwProcessId;
    unsafe {
        let _ = CloseHandle(process_info.hThread);
        let _ = CloseHandle(process_info.hProcess);
    }
    Ok(pid)
}

/// Whether `pid` is still running (`GetExitCodeProcess == STILL_ACTIVE`).
fn process_alive(pid: u32) -> bool {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut exit_code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut exit_code).is_ok();
        let _ = CloseHandle(handle);
        ok && exit_code == STILL_ACTIVE.0 as u32
    }
}

// ---------------------------------------------------------------------------------------------
// UI Automation worker
// ---------------------------------------------------------------------------------------------

type UiaJob = Box<dyn FnOnce(&mut UiaState) + Send>;

/// Handle to the dedicated MTA thread that owns all UI Automation objects.
///
/// Only the `Send + Sync` channel sender is kept here; `IUIAutomation` and
/// `IUIAutomationElement` pointers never leave the worker thread, which sidesteps COM
/// apartment/`Send` issues entirely and keeps the element cache race-free.
struct UiaWorker {
    tx: Sender<UiaJob>,
}

impl UiaWorker {
    /// Spawn the worker thread. COM is initialised as MTA inside the thread before the first
    /// job runs; if that fails every job reports [`CuaError::UiaUnavailable`].
    fn start() -> Result<Self, CuaError> {
        let (tx, rx) = mpsc::channel::<UiaJob>();
        thread::Builder::new()
            .name("tea-cua-uia".to_string())
            .spawn(move || {
                let mut state = UiaState::new();
                while let Ok(job) = rx.recv() {
                    job(&mut state);
                }
            })
            .map_err(|e| CuaError::UiaUnavailable(format!("failed to start the UI Automation worker thread: {e}")))?;
        Ok(Self { tx })
    }

    /// Run `job` on the worker and block until it returns.
    ///
    /// The outer error reports transport failure (worker gone or panicked); the inner result is
    /// the job's own outcome.
    fn call<T, F>(&self, job: F) -> Result<Result<T, CuaError>, CuaError>
    where
        T: Send + 'static,
        F: FnOnce(&mut UiaState) -> Result<T, CuaError> + Send + 'static,
    {
        let (reply_tx, reply_rx) = mpsc::sync_channel::<Result<T, CuaError>>(1);
        let job: UiaJob = Box::new(move |state| {
            let result = job(state);
            // A send error only means the caller stopped waiting; nothing to do.
            let _ = reply_tx.send(result);
        });
        self.tx.send(job).map_err(|_| CuaError::OperationFailed("UI Automation worker is not running".to_string()))?;
        reply_rx.recv().map_err(|_| CuaError::OperationFailed("UI Automation worker stopped unexpectedly".to_string()))
    }
}

/// State owned exclusively by the UI Automation worker thread.
struct UiaState {
    /// COM initialisation error captured when the worker started, if any.
    init_error: Option<String>,
    /// Cached elements keyed by `(window_id, element_id)`, populated by `read_tree`.
    elements: HashMap<(String, String), ElementHandle>,
}

struct ElementHandle {
    element: IUIAutomationElement,
}

impl UiaState {
    /// Runs on the worker thread; initialises COM as multi-threaded.
    fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let init_error = if hr.is_ok() { None } else { Some(format!("COM multi-threaded initialisation failed: {hr:?}")) };
        Self { init_error, elements: HashMap::new() }
    }

    fn automation(&self) -> Result<IUIAutomation, CuaError> {
        if let Some(error) = &self.init_error {
            return Err(CuaError::UiaUnavailable(error.clone()));
        }
        let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| CuaError::UiaUnavailable(format!("failed to create the UI Automation client: {e}")))?;
        Ok(automation)
    }

    fn read_tree(&mut self, window_id: &str, opts: &TreeOpts) -> Result<AxTree, CuaError> {
        let hwnd = parse_hwnd(window_id)?;
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return Err(CuaError::WindowNotFound(window_id.to_string()));
        }
        let automation = self.automation()?;
        // Earlier element ids for this window are stale from here on.
        self.elements.retain(|(cached_window, _), _| cached_window != window_id);

        let limit = opts.max_elements.min(MAX_TREE_ELEMENTS);
        let max_depth = opts.max_depth.min(MAX_TREE_DEPTH);
        if limit == 0 {
            return Ok(AxTree { window_id: window_id.to_string(), roots: Vec::new(), node_count: 0, truncated: true, unreadable: false });
        }

        let root = match unsafe { automation.ElementFromHandle(hwnd) } {
            Ok(element) => element,
            Err(_) => {
                // The window exists but exposes no usable accessibility tree (protected or
                // not-yet-ready surface).
                return Ok(AxTree { window_id: window_id.to_string(), roots: Vec::new(), node_count: 0, truncated: false, unreadable: true });
            }
        };
        let walker = match unsafe { automation.ControlViewWalker() }.or_else(|_| unsafe { automation.RawViewWalker() }) {
            Ok(walker) => walker,
            Err(e) => return Err(CuaError::UiaUnavailable(format!("failed to obtain a UI Automation tree walker: {e}"))),
        };

        let mut walk = WalkState { walker: &walker, limit, max_depth, next_id: 1, nodes: 0, truncated: false, cached: Vec::new() };
        let roots: Vec<AxNode> = walk.visit(&root, 0).into_iter().collect();
        let node_count = walk.nodes;
        let truncated = walk.truncated;
        for (element_id, handle) in walk.cached {
            self.elements.insert((window_id.to_string(), element_id), handle);
        }
        Ok(AxTree { window_id: window_id.to_string(), roots, node_count, truncated, unreadable: false })
    }

    /// Look up a cached element for `window_id` (also verifies the window still exists).
    fn element(&self, window_id: &str, element_id: &str) -> Result<&ElementHandle, CuaError> {
        let hwnd = parse_hwnd(window_id)?;
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return Err(CuaError::WindowNotFound(window_id.to_string()));
        }
        self.elements.get(&(window_id.to_string(), element_id.to_string())).ok_or_else(|| unknown_element_error(element_id))
    }

    fn invoke(&self, window_id: &str, element_id: &str) -> Result<(), CuaError> {
        let handle = self.element(window_id, element_id)?;
        let element = &handle.element;
        if !element_enabled(element) {
            return Err(CuaError::OperationFailed(format!("element {element_id} is disabled")));
        }
        if let Ok(pattern) = unsafe { element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) } {
            return unsafe { pattern.Invoke() }.map_err(|e| CuaError::OperationFailed(format!("InvokePattern.Invoke failed: {e}")));
        }
        if let Ok(pattern) = unsafe { element.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) } {
            return unsafe { pattern.DoDefaultAction() }.map_err(|e| CuaError::OperationFailed(format!("default action failed: {e}")));
        }
        Err(CuaError::OperationFailed(format!("element {element_id} supports neither InvokePattern nor a default action; use a coordinate click instead")))
    }

    fn set_value(&self, window_id: &str, element_id: &str, value: &str) -> Result<(), CuaError> {
        let handle = self.element(window_id, element_id)?;
        let pattern: IUIAutomationValuePattern = unsafe { handle.element.GetCurrentPatternAs(UIA_ValuePatternId) }
            .map_err(|_| CuaError::OperationFailed(format!("element {element_id} does not support ValuePattern (not an editable control)")))?;
        unsafe { pattern.SetValue(&windows::core::BSTR::from(value)) }.map_err(|e| CuaError::OperationFailed(format!("ValuePattern.SetValue failed: {e}")))
    }

    fn select(&self, window_id: &str, element_id: &str) -> Result<(), CuaError> {
        let handle = self.element(window_id, element_id)?;
        let pattern: IUIAutomationSelectionItemPattern = unsafe { handle.element.GetCurrentPatternAs(UIA_SelectionItemPatternId) }
            .map_err(|_| CuaError::OperationFailed(format!("element {element_id} does not support SelectionItemPattern")))?;
        unsafe { pattern.Select() }.map_err(|e| CuaError::OperationFailed(format!("SelectionItemPattern.Select failed: {e}")))
    }

    /// Centre of the element's current bounding rectangle in window-relative client
    /// coordinates, or `None` when the element reports an empty rectangle.
    fn element_client_center(&self, window_id: &str, element_id: &str) -> Result<Option<(i32, i32)>, CuaError> {
        let hwnd = parse_hwnd(window_id)?;
        let handle = self.element(window_id, element_id)?;
        let Ok(rect) = (unsafe { handle.element.CurrentBoundingRectangle() }) else {
            return Ok(None);
        };
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return Ok(None);
        }
        let mut point = POINT { x: rect.left + (rect.right - rect.left) / 2, y: rect.top + (rect.bottom - rect.top) / 2 };
        if !unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() {
            return Err(CuaError::OperationFailed("ScreenToClient failed for the element bounds".to_string()));
        }
        Ok(Some((point.x, point.y)))
    }
}

/// Depth-first walk state for [`UiaState::read_tree`].
struct WalkState<'a> {
    walker: &'a IUIAutomationTreeWalker,
    limit: usize,
    max_depth: usize,
    next_id: usize,
    nodes: usize,
    truncated: bool,
    cached: Vec<(String, ElementHandle)>,
}

impl WalkState<'_> {
    /// Visit `element` at `depth` (root = 0), returning its node or `None` when the element
    /// budget is exhausted.
    fn visit(&mut self, element: &IUIAutomationElement, depth: usize) -> Option<AxNode> {
        if self.nodes >= self.limit {
            self.truncated = true;
            return None;
        }
        let element_id = format!("e-{}", self.next_id);
        self.next_id += 1;
        self.nodes += 1;

        let (role, name, value, automation_id, bounds, enabled) = read_element(element);
        self.cached.push((element_id.clone(), ElementHandle { element: element.clone() }));

        let mut children = Vec::new();
        if let Ok(first_child) = unsafe { self.walker.GetFirstChildElement(element) } {
            if depth >= self.max_depth {
                // Children exist but lie beyond the depth limit.
                self.truncated = true;
            } else {
                let mut child = first_child;
                loop {
                    if self.nodes >= self.limit {
                        // `child` exists but no element budget remains for it.
                        self.truncated = true;
                        break;
                    }
                    match self.visit(&child, depth + 1) {
                        Some(node) => children.push(node),
                        None => break,
                    }
                    match unsafe { self.walker.GetNextSiblingElement(&child) } {
                        Ok(next) => child = next,
                        Err(_) => break,
                    }
                }
            }
        }

        Some(AxNode { element_id, role, name, value, automation_id, bounds, enabled, children })
    }
}

/// Read the properties of one UI Automation element.
///
/// Property failures fall back to neutral defaults (empty name, no bounds, enabled) because
/// elements can disappear mid-walk; the tree stays usable instead of failing wholesale.
fn read_element(element: &IUIAutomationElement) -> (String, String, Option<String>, Option<String>, Option<[f64; 4]>, bool) {
    let control_type = unsafe { element.CurrentControlType() }.map(|id| id.0).unwrap_or(0);
    let role = control_type_name(control_type).to_string();
    let name = unsafe { element.CurrentName() }.map(|name| name.to_string()).unwrap_or_default();
    let automation_id = unsafe { element.CurrentAutomationId() }.ok().map(|id| id.to_string()).filter(|id| !id.is_empty());
    let bounds = unsafe { element.CurrentBoundingRectangle() }.ok().map(|rect| [rect.left as f64, rect.top as f64, rect.right as f64, rect.bottom as f64]);
    let enabled = unsafe { element.CurrentIsEnabled() }.map(|value| value.as_bool()).unwrap_or(true);
    let value = if value_relevant(&role) { read_value(element) } else { None };
    (role, name, value, automation_id, bounds, enabled)
}

/// Whether a `ValuePattern` lookup is worth a cross-process call for this role.
fn value_relevant(role: &str) -> bool {
    !matches!(role, "text" | "image" | "button" | "pane" | "group" | "window" | "toolbar" | "statusbar" | "separator" | "titlebar" | "hyperlink")
}

/// Current value of an element through `ValuePattern` (`None` when the pattern is unsupported).
fn read_value(element: &IUIAutomationElement) -> Option<String> {
    let pattern: IUIAutomationValuePattern = unsafe { element.GetCurrentPatternAs(UIA_ValuePatternId) }.ok()?;
    let value = unsafe { pattern.CurrentValue() }.ok()?;
    Some(value.to_string())
}

/// Whether an element is enabled; property failures assume enabled.
fn element_enabled(element: &IUIAutomationElement) -> bool {
    unsafe { element.CurrentIsEnabled() }.map(|value| value.as_bool()).unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn hwnd_roundtrip_and_validation() {
        let hwnd = parse_hwnd("0x00010202").expect("valid hwnd");
        assert_eq!(hwnd.0 as usize, 0x0001_0202);
        assert_eq!(format_hwnd(hwnd), "0x00010202");

        // Prefix is optional and case-insensitive; whitespace is trimmed.
        assert_eq!(parse_hwnd("0X1a").expect("valid").0 as usize, 0x1a);
        assert_eq!(parse_hwnd("1a").expect("valid").0 as usize, 0x1a);
        assert_eq!(format_hwnd(parse_hwnd("1a").expect("valid")), "0x0000001a");
        assert_eq!(parse_hwnd("  0x42  ").expect("valid").0 as usize, 0x42);

        let too_long = format!("0x{}1", "0".repeat(16));
        for bad in ["", "   ", "0x", "zz", "0x00000000", "0000", "0xGPS", "-1", "0x10000000000000000", too_long.as_str()] {
            let err = parse_hwnd(bad).expect_err(bad);
            assert_eq!(err.code(), "INVALID_ARGS", "input {bad:?}");
        }
    }

    #[test]
    fn pack_xy_uses_signed_16_bit_words() {
        let lparam = pack_xy(0x1234, 0x5678).0 as u32;
        assert_eq!(lparam & 0xFFFF, 0x1234);
        assert_eq!(lparam >> 16, 0x5678);

        let lparam = pack_xy(-5, -10).0 as u32;
        assert_eq!((lparam & 0xFFFF) as u16 as i16, -5);
        assert_eq!((lparam >> 16) as u16 as i16, -10);

        let lparam = pack_xy(0, 0).0;
        assert_eq!(lparam, 0);
    }

    #[test]
    fn normalize_screen_point_maps_the_virtual_desktop() {
        assert_eq!(normalize_screen_point(0, 0, 0, 0, 1920, 1080), Some((0, 0)));
        assert_eq!(normalize_screen_point(1919, 1079, 0, 0, 1920, 1080), Some((65535, 65535)));
        // A second monitor to the left gives the virtual desktop a negative origin.
        assert_eq!(normalize_screen_point(-1920, 0, -1920, 0, 3840, 1080), Some((0, 0)));
        // 1920 px into a 3840 px wide virtual desktop: 1920 * 65535 / 3839 = 32776.03 -> 32776.
        let middle = normalize_screen_point(0, 0, -1920, 0, 3840, 1080).expect("middle");
        assert_eq!(middle, (32776, 0));
        // Points outside the virtual desktop clamp to its edges.
        assert_eq!(normalize_screen_point(-500, 5000, 0, 0, 1920, 1080), Some((0, 65535)));
        // Degenerate metrics cannot be normalised.
        assert_eq!(normalize_screen_point(0, 0, 0, 0, 0, 0), None);
        assert_eq!(normalize_screen_point(0, 0, 0, 0, 1, 1080), None);
        assert_eq!(normalize_screen_point(0, 0, 0, 0, 1920, 1), None);
    }

    #[test]
    fn key_to_vk_named_keys() {
        let expected: &[(&str, u16, bool)] = &[
            ("enter", 0x0D, false),
            ("tab", 0x09, false),
            ("esc", 0x1B, false),
            ("backspace", 0x08, false),
            ("delete", 0x2E, true),
            ("space", 0x20, false),
            ("up", 0x26, true),
            ("down", 0x28, true),
            ("left", 0x25, true),
            ("right", 0x27, true),
            ("home", 0x24, true),
            ("end", 0x23, true),
            ("pageup", 0x21, true),
            ("pagedown", 0x22, true),
            ("f1", 0x70, false),
            ("f2", 0x71, false),
            ("f3", 0x72, false),
            ("f4", 0x73, false),
            ("f5", 0x74, false),
            ("f6", 0x75, false),
            ("f7", 0x76, false),
            ("f8", 0x77, false),
            ("f9", 0x78, false),
            ("f10", 0x79, false),
            ("f11", 0x7A, false),
            ("f12", 0x7B, false),
        ];
        for &(key, vk, extended) in expected {
            assert_eq!(key_to_vk(key), Ok((vk, extended)), "key {key}");
        }
    }

    #[test]
    fn key_to_vk_letters_digits_and_rejections() {
        assert_eq!(key_to_vk("a"), Ok((0x41, false)));
        assert_eq!(key_to_vk("m"), Ok((0x4D, false)));
        assert_eq!(key_to_vk("z"), Ok((0x5A, false)));
        assert_eq!(key_to_vk("0"), Ok((0x30, false)));
        assert_eq!(key_to_vk("5"), Ok((0x35, false)));
        assert_eq!(key_to_vk("9"), Ok((0x39, false)));

        for bad in ["", "A", "ctrl", "f13", "f0", "enter ", "aa", "a1", "é"] {
            let err = key_to_vk(bad).expect_err(bad);
            assert_eq!(err.code(), "INVALID_ARGS", "input {bad:?}");
        }
    }

    #[test]
    fn every_named_key_has_a_distinct_virtual_key() {
        let mut seen = HashSet::new();
        for key in crate::NAMED_KEYS {
            // `key_to_vk` consumes canonical (lowercase) names.
            let canonical = crate::canonical_key(key).expect("canonical key");
            let (vk, _) = key_to_vk(&canonical).unwrap_or_else(|e| panic!("{key}: {e}"));
            assert!(seen.insert(vk), "duplicate virtual key for {key}");
        }
        assert_eq!(seen.len(), crate::NAMED_KEYS.len());
        assert_eq!(crate::NAMED_KEYS.len(), 37);
    }

    #[test]
    fn modifier_virtual_keys() {
        assert_eq!(modifier_to_vk(KeyModifier::Ctrl), (0x11, false));
        assert_eq!(modifier_to_vk(KeyModifier::Shift), (0x10, false));
        assert_eq!(modifier_to_vk(KeyModifier::Alt), (0x12, false));
        assert_eq!(modifier_to_vk(KeyModifier::Win), (0x5B, true));
        assert_eq!(modifier_to_vk(KeyModifier::Alt).0, VK_MENU);
    }

    #[test]
    fn key_lparam_sets_repeat_scan_extended_and_transition_bits() {
        let down = key_lparam(0x1C, false, false).0 as u32;
        assert_eq!(down, 0x001C_0001);
        let extended_down = key_lparam(0x4B, true, false).0 as u32;
        assert_eq!(extended_down, 0x014B_0001);
        let up = key_lparam(0x1C, false, true).0 as u32;
        assert_eq!(up, 0xC01C_0001);
        let extended_up = key_lparam(0x4B, true, true).0 as u32;
        assert_eq!(extended_up, 0xC14B_0001);
        // Only the low byte of the scan code is encoded.
        assert_eq!(key_lparam(0xE01C, false, false).0 as u32, 0x001C_0001);
    }

    #[test]
    fn control_type_names_are_lowercase_and_unique() {
        assert_eq!(control_type_name(50000), "button");
        assert_eq!(control_type_name(50002), "checkbox");
        assert_eq!(control_type_name(50003), "combobox");
        assert_eq!(control_type_name(50004), "edit");
        assert_eq!(control_type_name(50007), "listitem");
        assert_eq!(control_type_name(50008), "list");
        assert_eq!(control_type_name(50020), "text");
        assert_eq!(control_type_name(50030), "document");
        assert_eq!(control_type_name(50032), "window");
        assert_eq!(control_type_name(50033), "pane");
        assert_eq!(control_type_name(50025), "custom");
        // Unknown ids fall back to "custom".
        assert_eq!(control_type_name(0), "custom");
        assert_eq!(control_type_name(50099), "custom");

        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for &(id, name) in CONTROL_TYPES {
            assert!(ids.insert(id), "duplicate control type id {id}");
            assert!(names.insert(name), "duplicate control type name {name}");
            assert_eq!(name, name.to_ascii_lowercase(), "role names are lowercase");
            assert!(!name.is_empty());
        }
        assert_eq!(control_type_name(50001), "calendar");
        assert_eq!(control_type_name(50040), "appbar");
    }

    #[test]
    fn file_stamp_formats_size_and_mtime_and_content_hash() {
        let exe = std::env::current_exe().expect("current exe path");
        let stamp = file_stamp(&exe);
        let mut parts = stamp.split(':');
        let size = parts.next().expect("size");
        let secs = parts.next().expect("mtime secs");
        let hash = parts.next().expect("sha256 hex");
        assert!(parts.next().is_none(), "stamp is size:secs:sha256");
        let metadata = fs::metadata(&exe).expect("metadata");
        assert_eq!(size.parse::<u64>().expect("size number"), metadata.len());
        assert!(secs.parse::<u64>().expect("mtime number") > 0);
        assert_eq!(hash.len(), 64, "sha256 hex digest");
        assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        // Missing files produce an empty stamp rather than an error.
        assert_eq!(file_stamp(Path::new("Z:\\tea-cua-definitely-missing\\app.exe")), "");
    }

    #[test]
    fn file_stamp_changes_when_same_size_content_changes() {
        let dir = std::env::temp_dir().join(format!("tea_cua_stamp_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("app.exe");
        std::fs::write(&exe, b"GOOD-BINARY-0000").unwrap();
        let mtime = fs::metadata(&exe).unwrap().modified().unwrap();
        let before = file_stamp(&exe);
        std::fs::write(&exe, b"EVIL-BINARY-0000").unwrap();
        std::fs::OpenOptions::new().write(true).open(&exe).unwrap().set_modified(mtime).unwrap();
        let after = file_stamp(&exe);
        assert_ne!(before, after, "content change must alter the fingerprint even with identical size and mtime");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wheel_delta_is_negative_for_downward_scroll() {
        assert_eq!(wheel_delta(1), -120);
        assert_eq!(wheel_delta(-1), 120);
        assert_eq!(wheel_delta(3), -360);
        assert_eq!(wheel_delta(100), -12_000);
        // Fits the signed 16-bit wheel field of WM_MOUSEWHEEL for every accepted delta.
        for delta in [-100, -1, 1, 100] {
            let wheel = wheel_delta(delta);
            assert_eq!(wheel as i16 as i32, wheel);
        }
    }

    #[test]
    fn lerp_hits_both_endpoints() {
        assert_eq!(lerp_i32(0, 80, 0, 8), 0);
        assert_eq!(lerp_i32(0, 80, 4, 8), 40);
        assert_eq!(lerp_i32(0, 80, 8, 8), 80);
        assert_eq!(lerp_i32(10, 0, 0, 8), 10);
        assert_eq!(lerp_i32(10, 0, 8, 8), 0);
        assert_eq!(lerp_i32(10, 0, 4, 8), 5);
        assert_eq!(lerp_i32(-100, 100, 1, 2), 0);
        assert_eq!(lerp_i32(0, 80, 8, 8), 80);
        // Large coordinates do not overflow the interpolation.
        assert_eq!(lerp_i32(i32::MIN, i32::MAX, 1, 1), i32::MAX);
    }

    #[test]
    fn mouse_button_tables() {
        assert_eq!(mouse_button_flags(MouseButton::Left), (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP));
        assert_eq!(mouse_button_flags(MouseButton::Right), (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP));
        assert_eq!(mouse_button_flags(MouseButton::Middle), (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP));

        let (ld, lu, ldbl, lmk) = message_button_flags(MouseButton::Left);
        let (rd, ru, rdbl, rmk) = message_button_flags(MouseButton::Right);
        let (md, mu, mdbl, mmk) = message_button_flags(MouseButton::Middle);
        assert_eq!((ld, lu, ldbl), (WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK));
        assert_eq!((rd, ru, rdbl), (WM_RBUTTONDOWN, WM_RBUTTONUP, WM_RBUTTONDBLCLK));
        assert_eq!((md, mu, mdbl), (WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MBUTTONDBLCLK));
        assert_eq!((lmk, rmk, mmk), (MK_LBUTTON, MK_RBUTTON, MK_MBUTTON));
        let mut all = HashSet::new();
        for value in [ld, lu, ldbl, rd, ru, rdbl, md, mu, mdbl] {
            assert!(all.insert(value), "message ids must be distinct");
        }
    }

    #[test]
    fn absolute_exe_path_strips_verbatim_prefix() {
        let exe = std::env::current_exe().expect("current exe path");
        let text = exe.to_string_lossy().into_owned();
        let absolute = absolute_exe_path(&text);
        assert!(!absolute.starts_with(r"\\?\"), "verbatim prefix stripped: {absolute}");
        assert!(Path::new(&absolute).is_absolute());
        assert_eq!(absolute.to_ascii_lowercase(), text.to_ascii_lowercase());
        // Unresolvable paths are returned unchanged.
        assert_eq!(absolute_exe_path(r"Z:\nope\missing.exe"), r"Z:\nope\missing.exe");
    }

    #[test]
    fn backend_constructs_and_enumerates_without_side_effects() {
        let backend = WindowsBackend::new().expect("WindowsBackend::new");
        // Enumeration may legitimately come back empty in a service/headless session; it must
        // succeed and every entry must be well-formed. This test never injects input.
        let windows = backend.list_windows().expect("list_windows");
        for window in &windows {
            assert!(window.window_id.starts_with("0x"), "window id {}", window.window_id);
            let parsed = parse_hwnd(&window.window_id).expect("window id parses");
            assert_eq!(format_hwnd(parsed), window.window_id);
            assert_eq!(window.app_id, normalize_app_id(&window.app_id), "app_id is canonical");
            assert!(window.rect[2] > window.rect[0] && window.rect[3] > window.rect[1], "non-empty rect");
            assert!(window.visible);
            assert!(window.pid.is_some());
        }

        let apps = backend.list_apps().expect("list_apps");
        assert!(apps.windows(2).all(|pair| pair[0].id <= pair[1].id), "apps sorted by id");
        for app in &apps {
            assert_eq!(app.id, normalize_app_id(&app.exe_path));
            assert!(app.is_running);
            assert!(!app.name.is_empty());
            // Stamps are either empty or "size:secs:sha256hex".
            if !app.stamp.is_empty() {
                let mut parts = app.stamp.split(':');
                let size = parts.next().expect("size");
                let secs = parts.next().expect("mtime secs");
                let hash = parts.next().expect("sha256 hex");
                assert!(parts.next().is_none(), "stamp format: {}", app.stamp);
                assert!(size.parse::<u64>().is_ok());
                assert!(secs.parse::<u64>().is_ok());
                assert_eq!(hash.len(), 64, "sha256 hex: {}", app.stamp);
                assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()), "hex: {}", app.stamp);
            }
        }
    }

    #[test]
    fn unknown_windows_report_window_not_found_without_touching_input() {
        let backend = WindowsBackend::new().expect("WindowsBackend::new");
        let ghost = "0x7fff0001";
        assert_eq!(backend.screenshot(ghost).unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(backend.read_tree(ghost, &TreeOpts::default()).unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(backend.invoke(ghost, "e-1").unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(backend.set_value(ghost, "e-1", "x").unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(backend.select(ghost, "e-1").unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(backend.show(ghost).unwrap_err().code(), "WINDOW_NOT_FOUND");
        assert_eq!(backend.activate(ghost).unwrap_err().code(), "WINDOW_NOT_FOUND");
        // Malformed window ids are argument errors, not lookups.
        assert_eq!(backend.screenshot("nope").unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(backend.mouse_move("nope", 0, 0, false).unwrap_err().code(), "INVALID_ARGS");
        // Argument validation that happens before any OS call.
        assert_eq!(backend.click(ghost, Some(1), None, None, MouseButton::Left, 1, false).unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(backend.click(ghost, Some(1), Some(1), None, MouseButton::Left, 5, false).unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(backend.type_text(None, "hi", false).unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(backend.press_key(None, &KeyPress::new("enter"), false).unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(backend.press_key(Some(ghost), &KeyPress::new("nope"), false).unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(backend.scroll(ghost, 0, 0, 0, false).unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(backend.launch("   ").unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(backend.launch("notepad").unwrap_err().code(), "UNSUPPORTED");
        assert_eq!(backend.launch(r"Z:\tea-cua-definitely-missing\app.exe").unwrap_err().code(), "APP_NOT_FOUND");
        assert_eq!(backend.app_windows(r"z:\tea-cua-definitely-missing\app.exe").unwrap_err().code(), "APP_NOT_FOUND");
    }
}
