//! Starting programs and opening links the same way in every crate.
//!
//! Windows needs three things the standard library does not do on its own:
//! find `npx.cmd` when asked for `npx`, hand a command line to `cmd.exe`
//! without losing quotes, and open a link without a shell in between.

use std::path::PathBuf;

/// The file to start for `name`. On Windows a bare name is looked up on PATH as
/// `.exe`, `.com`, `.cmd` and `.bat`; `Command::new("npx")` only finds `.exe`.
/// Pass arguments with `args()` as usual: for batch files the standard library
/// quotes them for `cmd.exe` and refuses what cannot be quoted safely.
pub fn program(name: &str) -> PathBuf {
    let bare = !name.contains(['/', '\\']);
    let found = if cfg!(windows) && bare { crate::find_on_path(name) } else { None };
    found.unwrap_or_else(|| PathBuf::from(name))
}

/// The `cmd.exe` arguments (for `raw_arg`) that run `command` exactly as typed.
/// With `/S`, `cmd.exe` removes the outer quotes added here and nothing else;
/// a plain `/C "a" "b"` would lose the first and the last quote of `command`.
pub fn cmd_line(command: &str) -> String {
    format!("/S /C \"{command}\"")
}

/// For programs that Tea starts by itself in the opened folder. Batch files
/// from npm start `node` by name, and `cmd.exe` looks in the working directory
/// before PATH: a `node.cmd` in a downloaded repository would run instead.
/// `cmd.exe` leaves that folder out when this variable is set.
pub fn search_path_only(cmd: &mut std::process::Command) {
    if cfg!(windows) {
        cmd.env("NoDefaultCurrentDirectoryInExePath", "1");
    }
}

/// For commands the user wrote, which run in whatever folder is open: programs
/// come from PATH first and from that folder last.
pub fn path_before_cwd(cmd: &mut std::process::Command) {
    search_path_only(cmd);
    if cfg!(windows) {
        let mut path = std::env::var_os("PATH").unwrap_or_default();
        path.push(";.");
        cmd.env("PATH", path);
    }
}

/// Kill a process that was started as the leader of its own group
/// (`process_group(0)`) and everything it has started. Call this before the
/// process is waited for; afterwards its id can belong to another one.
#[cfg(unix)]
pub fn kill_group(leader: u32) {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    const SIGKILL: i32 = 9;
    // -1 would mean every process of the user, and 0 the group of Tea itself.
    if let Some(group) = i32::try_from(leader).ok().filter(|id| *id > 1) {
        // SAFETY: a plain system call; a group that is gone is a harmless error.
        unsafe { kill(-group, SIGKILL) };
    }
}

/// Open a web page in the default browser. The address often comes from a
/// remote server, so anything but a plain http(s) address is refused, and no
/// shell sees it (`cmd /C start` treats every `&` as a new command).
pub fn open_url(url: &str) -> Result<(), String> {
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("https://") && !lower.starts_with("http://") {
        return Err(format!("not a web address: {url}"));
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '"') {
        return Err("the address contains characters that do not belong in a URL".into());
    }
    open(url).map_err(|e| format!("cannot start the browser: {e}"))
}

#[cfg(windows)]
fn open(url: &str) -> std::io::Result<()> {
    use std::ffi::c_void;
    use std::ptr;

    const SW_SHOWNORMAL: i32 = 1;

    #[link(name = "shell32", kind = "raw-dylib")]
    extern "system" {
        fn ShellExecuteW(hwnd: *mut c_void, operation: *const u16, file: *const u16, parameters: *const u16, directory: *const u16, show: i32) -> *mut c_void;
    }

    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (operation, file) = (wide("open"), wide(url));
    // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive this
    // synchronous call; the window handle and the optional strings may be null.
    let code = unsafe { ShellExecuteW(ptr::null_mut(), operation.as_ptr(), file.as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL) } as isize;
    // Documented contract: a value above 32 means success.
    if code > 32 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(windows))]
fn open(url: &str) -> std::io::Result<()> {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(opener).arg(url).spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_web_addresses_are_opened() {
        for bad in ["file:///etc/passwd", "calc.exe", "-h", "javascript:alert(1)", "https://a b", "https://a\"b", "https://a\nb", ""] {
            assert!(open_url(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn cmd_line_keeps_the_command_untouched() {
        assert_eq!(cmd_line(r#""a b" "c""#), r#"/S /C ""a b" "c"""#);
    }
}
