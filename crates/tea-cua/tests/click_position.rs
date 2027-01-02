//! A click has to land where the screenshot of the window shows the target.
#![cfg(windows)]

use tea_cua::{default_backend, MouseButton};
use windows::core::w;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetClientRect, GetWindowRect, PeekMessageW, HWND_MESSAGE, MSG, PM_REMOVE, WM_LBUTTONDOWN, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

#[test]
fn a_click_lands_where_the_screenshot_shows_it() {
    // A message-only window needs no display. Its frame is measured like that of any other window.
    let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
    // SAFETY: the strings are constants, and the window belongs to this thread.
    let window = unsafe { CreateWindowExW(Default::default(), w!("STATIC"), w!("probe"), style, 100, 100, 400, 300, Some(HWND_MESSAGE), None, None, None) };
    let window = window.expect("a window");
    let (mut outer, mut client, mut origin) = (RECT::default(), RECT::default(), POINT::default());
    // SAFETY: `window` is alive, and the buffers are local.
    unsafe {
        GetWindowRect(window, &mut outer).unwrap();
        GetClientRect(window, &mut client).unwrap();
        assert!(ClientToScreen(window, &mut origin).as_bool());
    }
    assert!(origin.y > outer.top, "the window has a title bar");

    let id = format!("0x{:08x}", window.0 as usize);
    let backend = default_backend();
    let shot = backend.screenshot(&id).expect("a screenshot");
    assert_eq!((shot.width, shot.height), (client.right as u32, client.bottom as u32), "the picture starts at the origin of click positions");

    backend.click(&id, Some(200), Some(150), None, MouseButton::Left, 1, false).expect("a click");
    let mut message = MSG::default();
    // SAFETY: as above.
    unsafe {
        assert!(PeekMessageW(&mut message, Some(window), WM_LBUTTONDOWN, WM_LBUTTONDOWN, PM_REMOVE).as_bool(), "the click arrives");
        DestroyWindow(window).unwrap();
    }
    assert_eq!((message.lParam.0 & 0xffff, message.lParam.0 >> 16), (200, 150));
}
