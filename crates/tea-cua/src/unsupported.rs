//! Fallback backend for platforms without Computer Use support.

use crate::{AppInfo, AxTree, CuaBackend, CuaError, KeyPress, MouseButton, Screenshot, TreeOpts, WindowInfo};

/// A [`CuaBackend`] whose every method returns [`CuaError::Unsupported`].
///
/// Returned by [`crate::default_backend`] on non-Windows platforms, and useful in tests that
/// only need a backend which refuses everything.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedBackend;

impl UnsupportedBackend {
    fn unsupported<T>(&self, method: &str) -> Result<T, CuaError> {
        Err(CuaError::Unsupported(format!("{method} is not supported on this platform")))
    }
}

impl CuaBackend for UnsupportedBackend {
    fn list_apps(&self) -> Result<Vec<AppInfo>, CuaError> {
        self.unsupported("list_apps")
    }

    fn list_windows(&self) -> Result<Vec<WindowInfo>, CuaError> {
        self.unsupported("list_windows")
    }

    fn app_windows(&self, _app_id: &str) -> Result<Vec<WindowInfo>, CuaError> {
        self.unsupported("app_windows")
    }

    fn client_size(&self, _window_id: &str) -> Result<[u32; 2], CuaError> {
        self.unsupported("client_size")
    }

    fn screenshot(&self, _window_id: &str) -> Result<Screenshot, CuaError> {
        self.unsupported("screenshot")
    }

    fn read_tree(&self, _window_id: &str, _opts: &TreeOpts) -> Result<AxTree, CuaError> {
        self.unsupported("read_tree")
    }

    fn invoke(&self, _window_id: &str, _element_id: &str) -> Result<(), CuaError> {
        self.unsupported("invoke")
    }

    fn set_value(&self, _window_id: &str, _element_id: &str, _value: &str) -> Result<(), CuaError> {
        self.unsupported("set_value")
    }

    fn select(&self, _window_id: &str, _element_id: &str) -> Result<(), CuaError> {
        self.unsupported("select")
    }

    fn click(
        &self,
        _window_id: &str,
        _x: Option<i32>,
        _y: Option<i32>,
        _element_id: Option<&str>,
        _button: MouseButton,
        _count: u8,
        _use_system_input: bool,
    ) -> Result<(), CuaError> {
        self.unsupported("click")
    }

    fn type_text(&self, _window_id: Option<&str>, _text: &str, _use_system_input: bool) -> Result<(), CuaError> {
        self.unsupported("type_text")
    }

    fn press_key(&self, _window_id: Option<&str>, _key: &KeyPress, _use_system_input: bool) -> Result<(), CuaError> {
        self.unsupported("press_key")
    }

    fn scroll(&self, _window_id: &str, _x: i32, _y: i32, _delta_y: i32, _use_system_input: bool) -> Result<(), CuaError> {
        self.unsupported("scroll")
    }

    fn drag(&self, _window_id: &str, _from: (i32, i32), _to: (i32, i32), _button: MouseButton, _use_system_input: bool) -> Result<(), CuaError> {
        self.unsupported("drag")
    }

    fn mouse_move(&self, _window_id: &str, _x: i32, _y: i32, _use_system_input: bool) -> Result<(), CuaError> {
        self.unsupported("mouse_move")
    }

    fn show(&self, _window_id: &str) -> Result<(), CuaError> {
        self.unsupported("show")
    }

    fn activate(&self, _window_id: &str) -> Result<(), CuaError> {
        self.unsupported("activate")
    }

    fn launch(&self, _target: &str) -> Result<AppInfo, CuaError> {
        self.unsupported("launch")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_unsupported<T: std::fmt::Debug>(result: Result<T, CuaError>, method: &str) {
        let err = result.expect_err("unsupported backend must fail");
        assert_eq!(err.code(), "UNSUPPORTED", "{method}");
        assert!(err.to_string().contains(method), "{err} should name {method}");
    }

    #[test]
    fn every_method_reports_unsupported() {
        let b = UnsupportedBackend;
        assert_unsupported(b.list_apps(), "list_apps");
        assert_unsupported(b.list_windows(), "list_windows");
        assert_unsupported(b.app_windows("c:\\x.exe"), "app_windows");
        assert_unsupported(b.screenshot("0x1"), "screenshot");
        assert_unsupported(b.read_tree("0x1", &TreeOpts::default()), "read_tree");
        assert_unsupported(b.invoke("0x1", "e-1"), "invoke");
        assert_unsupported(b.set_value("0x1", "e-1", "v"), "set_value");
        assert_unsupported(b.select("0x1", "e-1"), "select");
        assert_unsupported(b.click("0x1", Some(1), Some(2), None, MouseButton::Left, 1, true), "click");
        assert_unsupported(b.type_text(None, "hi", true), "type_text");
        assert_unsupported(b.press_key(None, &KeyPress::new("enter"), true), "press_key");
        assert_unsupported(b.scroll("0x1", 0, 0, 1, true), "scroll");
        assert_unsupported(b.drag("0x1", (0, 0), (1, 1), MouseButton::Left, true), "drag");
        assert_unsupported(b.mouse_move("0x1", 0, 0, true), "mouse_move");
        assert_unsupported(b.show("0x1"), "show");
        assert_unsupported(b.activate("0x1"), "activate");
        assert_unsupported(b.launch("c:\\x.exe"), "launch");
    }
}
