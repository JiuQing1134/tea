//! Native OS "choose folder" dialog.
//!
//! Windows uses the Vista+ `IFileOpenDialog` COM dialog in folder-pick mode
//! (`FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR`),
//! called through a small, dependency-free `raw-dylib` FFI binding (same style as
//! `platform.rs`). macOS uses AppleScript; Linux prefers `zenity`, then
//! `kdialog`. All external commands receive argv values without a shell.

use std::path::{Path, PathBuf};

/// Window caption of the Windows folder dialog. Shared by the dialog itself (`SetTitle`)
/// and [`focus_folder_dialog`], which locates the already-open dialog window by caption.
#[cfg(windows)]
pub(crate) const FOLDER_DIALOG_TITLE: &str = "Select workspace folder";

/// Open the OS folder picker dialog and return the chosen folder, or `None` if cancelled
/// (or unsupported on this platform). Blocking — call it from a background thread when
/// driving a GUI.
#[cfg(windows)]
#[allow(dead_code)] // opened from UI event handlers; keeps the FFI helpers reachable until then
pub fn pick_folder(initial: Option<&Path>) -> Option<PathBuf> {
    win32::pick_folder(initial)
}

/// Open the desktop folder picker and return the chosen folder, or `None` if
/// the user cancelled or no supported picker is installed.
#[cfg(target_os = "linux")]
pub fn pick_folder(initial: Option<&Path>) -> Option<PathBuf> {
    use std::process::Command;

    let mut zenity = Command::new("zenity");
    zenity.args(["--file-selection", "--directory"]);
    if let Some(path) = initial.filter(|path| path.is_dir()) {
        zenity.arg(format!("--filename={}/", path.display()));
    }
    if let Ok(output) = zenity.output() {
        if output.status.success() {
            return selected_path(output.stdout);
        }
        // Zenity uses exit status 1 for Cancel and 5 for timeout. Only try the
        // KDE fallback when the executable did not start at all.
        return None;
    }

    let mut kdialog = Command::new("kdialog");
    kdialog.arg("--getexistingdirectory");
    kdialog.arg(initial.filter(|path| path.is_dir()).unwrap_or_else(|| Path::new(".")));
    let output = kdialog.output().ok()?;
    output.status.success().then(|| selected_path(output.stdout)).flatten()
}

#[cfg(target_os = "macos")]
pub fn pick_folder(initial: Option<&Path>) -> Option<PathBuf> {
    use std::process::Command;

    let prompt = "Choose a Tea workspace";
    let script = match initial.filter(|path| path.is_dir()) {
        Some(path) => {
            let quoted = path.display().to_string().replace('\\', "\\\\").replace('"', "\\\"");
            format!("POSIX path of (choose folder with prompt \"{prompt}\" default location POSIX file \"{quoted}\")")
        }
        None => format!("POSIX path of (choose folder with prompt \"{prompt}\")"),
    };
    let output = Command::new("osascript").args(["-e", &script]).output().ok()?;
    output.status.success().then(|| selected_path(output.stdout)).flatten()
}

/// An explicitly unsupported Unix GUI still returns `None`; the path field in
/// the workspace picker remains available.
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn pick_folder(initial: Option<&Path>) -> Option<PathBuf> {
    let _ = initial;
    None
}

/// Bring an already-open native folder picker (opened by [`pick_folder`]) back to the front.
/// Returns `true` when an existing dialog window was found and activated.
///
/// This is the single-instance escape hatch for the UI: re-triggering workspace selection
/// while the picker is already open must focus the existing dialog instead of spawning a
/// second one. Windows locates the dialog's top-level window by its caption; the other
/// platforms have no generic, dependency-free way to activate the picker process, so they
/// return `false` (the UI-side guard still prevents duplicate pickers there).
#[cfg(windows)]
pub fn focus_folder_dialog() -> bool {
    win32::focus_dialog()
}

/// Non-Windows fallback: nothing to raise.
#[cfg(not(windows))]
pub fn focus_folder_dialog() -> bool {
    false
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn selected_path(stdout: Vec<u8>) -> Option<PathBuf> {
    let value = String::from_utf8_lossy(&stdout).trim().to_string();
    (!value.is_empty()).then(|| PathBuf::from(value))
}

#[cfg(windows)]
mod win32 {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    use super::FOLDER_DIALOG_TITLE;

    type Hresult = i32;
    type Hwnd = *mut c_void;

    // COM / shell constants (combaseapi.h, shobjidl_core.h).
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const RPC_E_CHANGED_MODE: Hresult = 0x8001_0106_u32 as Hresult;
    const CLSCTX_INPROC_SERVER: u32 = 0x1;

    // FILEOPENDIALOGOPTIONS flags.
    const FOS_NOCHANGEDIR: u32 = 0x8;
    const FOS_PICKFOLDERS: u32 = 0x20;
    const FOS_FORCEFILESYSTEM: u32 = 0x40;
    const FOS_PATHMUSTEXIST: u32 = 0x800;

    /// `SIGDN_FILESYSPATH` — ask the shell item for its Win32 filesystem path.
    const SIGDN_FILESYSPATH: i32 = 0x8005_8000_u32 as i32;

    /// `ShowWindow` command: activate and display the window, restoring it when minimised.
    const SW_RESTORE: i32 = 9;

    /// A Win32 `GUID` (matches the 16-byte C layout).
    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    /// `CLSID_FileOpenDialog` = {DC1C5A9C-E88A-4DDE-A5A1-60F82A20AEF7}.
    const CLSID_FILE_OPEN_DIALOG: Guid = Guid { data1: 0xDC1C_5A9C, data2: 0xE88A, data3: 0x4DDE, data4: [0xA5, 0xA1, 0x60, 0xF8, 0x2A, 0x20, 0xAE, 0xF7] };

    /// `IID_IFileOpenDialog` = {D57C7288-D4AD-4768-BE02-9D969532D960}.
    const IID_IFILE_OPEN_DIALOG: Guid = Guid { data1: 0xD57C_7288, data2: 0xD4AD, data3: 0x4768, data4: [0xBE, 0x02, 0x9D, 0x96, 0x95, 0x32, 0xD9, 0x60] };

    /// `IID_IShellItem` = {43826D1E-E718-42EE-BC55-A1E261C37BFE}.
    const IID_ISHELL_ITEM: Guid = Guid { data1: 0x4382_6D1E, data2: 0xE718, data3: 0x42EE, data4: [0xBC, 0x55, 0xA1, 0xE2, 0x61, 0xC3, 0x7B, 0xFE] };

    #[link(name = "ole32", kind = "raw-dylib")]
    extern "system" {
        fn CoInitializeEx(reserved: *const c_void, co_init: u32) -> Hresult;
        fn CoUninitialize();
        fn CoCreateInstance(clsid: *const Guid, outer: *mut c_void, cls_context: u32, riid: *const Guid, out: *mut *mut c_void) -> Hresult;
        fn CoTaskMemFree(pv: *const c_void);
    }

    #[link(name = "shell32", kind = "raw-dylib")]
    extern "system" {
        fn SHCreateItemFromParsingName(path: *const u16, bind_ctx: *mut c_void, riid: *const Guid, out: *mut *mut c_void) -> Hresult;
    }

    #[link(name = "user32", kind = "raw-dylib")]
    extern "system" {
        fn FindWindowW(class_name: *const u16, window_name: *const u16) -> Hwnd;
        fn IsWindowVisible(hwnd: Hwnd) -> i32;
        fn ShowWindow(hwnd: Hwnd, cmd_show: i32) -> i32;
        fn BringWindowToTop(hwnd: Hwnd) -> i32;
        fn SetForegroundWindow(hwnd: Hwnd) -> i32;
        fn GetWindowThreadProcessId(hwnd: Hwnd, process_id: *mut u32) -> u32;
    }

    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    // COM vtable layouts. Unused slots are opaque placeholders so the offsets of the
    // slots this module calls stay exact.
    #[repr(C)]
    #[allow(dead_code)]
    struct IUnknownVtbl {
        query_interface: *const c_void,
        add_ref: *const c_void,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    /// `IFileOpenDialog` : `IFileDialog` : `IModalWindow` : `IUnknown`.
    #[repr(C)]
    #[allow(dead_code)]
    struct IFileOpenDialogVtbl {
        base: IUnknownVtbl,
        // IModalWindow
        show: unsafe extern "system" fn(*mut c_void, Hwnd) -> Hresult,
        // IFileDialog
        set_file_types: *const c_void,
        set_file_type_index: *const c_void,
        get_file_type_index: *const c_void,
        advise: *const c_void,
        unadvise: *const c_void,
        set_options: unsafe extern "system" fn(*mut c_void, u32) -> Hresult,
        get_options: unsafe extern "system" fn(*mut c_void, *mut u32) -> Hresult,
        set_default_folder: unsafe extern "system" fn(*mut c_void, *mut c_void) -> Hresult,
        set_folder: unsafe extern "system" fn(*mut c_void, *mut c_void) -> Hresult,
        get_folder: *const c_void,
        get_current_selection: *const c_void,
        set_file_name: *const c_void,
        get_file_name: *const c_void,
        set_title: unsafe extern "system" fn(*mut c_void, *const u16) -> Hresult,
        set_ok_button_label: *const c_void,
        set_file_name_label: *const c_void,
        get_result: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hresult,
        add_place: *const c_void,
        set_default_extension: *const c_void,
        close: *const c_void,
        set_client_guid: *const c_void,
        clear_client_data: *const c_void,
        set_filter: *const c_void,
        // IFileOpenDialog
        get_results: *const c_void,
        get_selected_items: *const c_void,
    }

    /// `IShellItem` : `IUnknown`.
    #[repr(C)]
    #[allow(dead_code)]
    struct IShellItemVtbl {
        base: IUnknownVtbl,
        bind_to_handler: *const c_void,
        get_parent: *const c_void,
        get_display_name: unsafe extern "system" fn(*mut c_void, i32, *mut *mut u16) -> Hresult,
        get_attributes: *const c_void,
        compare: *const c_void,
    }

    /// Read the vtable pointer of a COM interface pointer.
    ///
    /// # Safety
    /// `this` must be a live COM interface pointer.
    unsafe fn vtable<T>(this: *mut c_void) -> *const T {
        *(this as *const *const T)
    }

    /// Owns a COM interface pointer and calls `Release` on drop.
    struct Com(*mut c_void);

    impl Drop for Com {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a live interface pointer handed to us by COM.
                unsafe {
                    let vt = vtable::<IUnknownVtbl>(self.0);
                    ((*vt).release)(self.0);
                }
            }
        }
    }

    /// NUL-terminated UTF-16 for a string literal (title).
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// NUL-terminated UTF-16 for a filesystem path (lossless for non-UTF-8 names).
    fn wide_path(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Copy a NUL-terminated UTF-16 buffer returned by the shell into a `PathBuf`.
    ///
    /// # Safety
    /// `ptr` must point to a NUL-terminated UTF-16 string valid for the duration of the call.
    unsafe fn from_wide_null(ptr: *const u16) -> PathBuf {
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(ptr, len)))
    }

    /// Absolute path to `initial` when it is an existing directory, without the `\\?\`
    /// verbatim prefix that `std::fs::canonicalize` adds (the shell's parsing-name API
    /// wants a normal Win32 path). Returns `None` when `initial` is not an existing
    /// directory.
    fn normalize_initial(initial: &Path) -> Option<PathBuf> {
        if !initial.is_dir() {
            return None;
        }
        let absolute = std::fs::canonicalize(initial).unwrap_or_else(|_| initial.to_path_buf());
        Some(strip_verbatim_prefix(&absolute))
    }

    /// Remove a `\\?\` / `\\?\UNC\` verbatim prefix so the path can be handed to shell APIs.
    fn strip_verbatim_prefix(path: &Path) -> PathBuf {
        let Some(s) = path.to_str() else {
            return path.to_path_buf();
        };
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
        path.to_path_buf()
    }

    pub(super) fn pick_folder(initial: Option<&Path>) -> Option<PathBuf> {
        let initial = initial.and_then(normalize_initial);

        // SAFETY: `CoInitializeEx` / `CoUninitialize` are balanced on this thread (except
        // for RPC_E_CHANGED_MODE, where COM was already initialised by someone else);
        // `null` is the documented reserved pointer. Everything created inside
        // `show_dialog` is released before it returns.
        unsafe {
            let hr_init = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED);
            if hr_init == RPC_E_CHANGED_MODE {
                // COM is already initialised on this thread with another apartment model.
                // The dialog still works, but it is not ours to uninitialise.
                return show_dialog(initial.as_deref());
            }
            if hr_init < 0 {
                return None;
            }
            // S_OK / S_FALSE: this call initialised COM on the thread, so balance it.
            let picked = show_dialog(initial.as_deref());
            CoUninitialize();
            picked
        }
    }

    /// Run the folder dialog and read the selected folder's filesystem path.
    /// The caller must have COM initialised on the current thread.
    fn show_dialog(initial: Option<&Path>) -> Option<PathBuf> {
        // SAFETY: all COM calls go through the vtable layouts above; every interface
        // pointer is owned by a `Com` guard; every buffer returned by the shell is copied
        // into a `PathBuf` and then freed with `CoTaskMemFree`.
        unsafe {
            let mut dialog: *mut c_void = std::ptr::null_mut();
            let hr = CoCreateInstance(&CLSID_FILE_OPEN_DIALOG, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_IFILE_OPEN_DIALOG, &mut dialog);
            if hr < 0 || dialog.is_null() {
                return None;
            }
            let dialog = Com(dialog);
            let vt = vtable::<IFileOpenDialogVtbl>(dialog.0);

            // Folder-pick mode only (plus: require real filesystem items, require the
            // folder to exist, and leave the host process's current directory untouched).
            let mut options: u32 = 0;
            if ((*vt).get_options)(dialog.0, &mut options) >= 0 {
                let pick_folders = FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR;
                ((*vt).set_options)(dialog.0, options | pick_folders);
            }

            let title = wide(FOLDER_DIALOG_TITLE);
            ((*vt).set_title)(dialog.0, title.as_ptr());

            // Open at the caller's folder when it exists on disk; on failure the dialog
            // simply falls back to its default location.
            if let Some(dir) = initial {
                let dir = wide_path(dir);
                let mut folder: *mut c_void = std::ptr::null_mut();
                let hr = SHCreateItemFromParsingName(dir.as_ptr(), std::ptr::null_mut(), &IID_ISHELL_ITEM, &mut folder);
                if hr >= 0 && !folder.is_null() {
                    let folder = Com(folder);
                    ((*vt).set_folder)(dialog.0, folder.0);
                    ((*vt).set_default_folder)(dialog.0, folder.0);
                }
            }

            // Modal dialog, no owner window.
            let hr = ((*vt).show)(dialog.0, std::ptr::null_mut());
            // Cancelling yields HRESULT_FROM_WIN32(ERROR_CANCELLED) (0x800704C7); any other
            // failure is reported the same way as a cancellation.
            if hr < 0 {
                return None;
            }

            let mut item: *mut c_void = std::ptr::null_mut();
            if ((*vt).get_result)(dialog.0, &mut item) < 0 || item.is_null() {
                return None;
            }
            let item = Com(item);
            let item_vt = vtable::<IShellItemVtbl>(item.0);
            let mut name: *mut u16 = std::ptr::null_mut();
            if ((*item_vt).get_display_name)(item.0, SIGDN_FILESYSPATH, &mut name) < 0 || name.is_null() {
                return None;
            }
            let picked = from_wide_null(name);
            CoTaskMemFree(name as *const c_void);
            Some(picked)
        }
    }

    /// Bring the folder dialog opened by [`pick_folder`] (on its worker thread) back to the
    /// front. Looks the top-level dialog window up by the caption set in [`show_dialog`] and
    /// verifies it belongs to this process (visible + same PID), so an unrelated window that
    /// happens to use the same caption is never touched. Returns `false` when no such window
    /// exists yet (e.g. the worker thread has not created it) or it is not visible.
    pub(super) fn focus_dialog() -> bool {
        // SAFETY: plain Win32 window queries. `title` is a NUL-terminated UTF-16 buffer
        // alive for the whole block; the HWND comes from `FindWindowW` and is only passed
        // back to user32. `pid` is a valid stack out-pointer.
        unsafe {
            let title = wide(FOLDER_DIALOG_TITLE);
            let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
            if hwnd.is_null() {
                return false;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != GetCurrentProcessId() || IsWindowVisible(hwnd) == 0 {
                return false;
            }
            // `SW_RESTORE` activates the dialog and un-minimises it when needed; the user's
            // click on our foreground main window lets this process take the foreground.
            ShowWindow(hwnd, SW_RESTORE);
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
            true
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn guid_has_c_layout_size() {
            assert_eq!(std::mem::size_of::<Guid>(), 16);
            assert_eq!(std::mem::align_of::<Guid>(), 4);
        }

        #[test]
        fn vtable_slots_match_com_layout() {
            use std::mem::offset_of;
            let p = std::mem::size_of::<*const c_void>();
            // IUnknown: 0..3, IModalWindow::Show: 3, IFileDialog: 4..27, IFileOpenDialog: 27..
            assert_eq!(offset_of!(IFileOpenDialogVtbl, base), 0);
            assert_eq!(offset_of!(IFileOpenDialogVtbl, show), 3 * p);
            assert_eq!(offset_of!(IFileOpenDialogVtbl, set_options), 9 * p);
            assert_eq!(offset_of!(IFileOpenDialogVtbl, get_options), 10 * p);
            assert_eq!(offset_of!(IFileOpenDialogVtbl, set_default_folder), 11 * p);
            assert_eq!(offset_of!(IFileOpenDialogVtbl, set_folder), 12 * p);
            assert_eq!(offset_of!(IFileOpenDialogVtbl, set_title), 17 * p);
            assert_eq!(offset_of!(IFileOpenDialogVtbl, get_result), 20 * p);
            assert_eq!(offset_of!(IFileOpenDialogVtbl, get_results), 27 * p);
            // IShellItem::GetDisplayName is slot 5 (after the 3 IUnknown slots + 2).
            assert_eq!(offset_of!(IShellItemVtbl, get_display_name), 5 * p);
        }

        #[test]
        fn normalizes_existing_directories_only() {
            let tmp = std::env::temp_dir();
            let dir = normalize_initial(&tmp).expect("temp dir is an existing directory");
            assert!(dir.is_absolute());
            assert!(dir.is_dir());
            assert!(!dir.to_string_lossy().starts_with(r"\\?\"));
            assert_eq!(dir, strip_verbatim_prefix(&std::fs::canonicalize(&tmp).unwrap()));

            // Relative paths resolve to an absolute directory.
            let dot = normalize_initial(Path::new(".")).expect("cwd exists");
            assert!(dot.is_absolute() && dot.is_dir());

            // Files and non-existent paths are rejected.
            let exe = std::env::current_exe().expect("test executable path");
            assert_eq!(normalize_initial(&exe), None);
            let missing = tmp.join(format!("tea_no_such_dir_{}", std::process::id()));
            assert_eq!(normalize_initial(&missing), None);
        }

        #[test]
        fn strips_verbatim_prefixes() {
            assert_eq!(strip_verbatim_prefix(Path::new(r"\\?\C:\work\app")), PathBuf::from(r"C:\work\app"));
            assert_eq!(strip_verbatim_prefix(Path::new(r"\\?\UNC\srv\share\dir")), PathBuf::from(r"\\srv\share\dir"));
            assert_eq!(strip_verbatim_prefix(Path::new(r"C:\already\plain")), PathBuf::from(r"C:\already\plain"));
        }

        #[test]
        fn public_picker_has_the_expected_signature() {
            // Compile-time signature check only; never opens a dialog.
            let _: fn(Option<&Path>) -> Option<PathBuf> = super::super::pick_folder;
        }

        #[test]
        fn dialog_title_is_shared_with_the_focus_helper() {
            let title = wide(FOLDER_DIALOG_TITLE);
            assert_eq!(title.last().copied(), Some(0), "caption is NUL-terminated");
            let decoded = String::from_utf16(&title[..title.len() - 1]).expect("valid UTF-16");
            assert_eq!(decoded, "Select workspace folder");
            // The focus helper searches for exactly this caption (same constant as SetTitle).
            assert_eq!(super::super::FOLDER_DIALOG_TITLE, decoded);
        }

        #[test]
        fn focus_returns_false_without_an_open_dialog() {
            // Unit tests never open a native picker, so the lookup must fail cleanly rather
            // than activating some other window.
            assert!(!super::super::focus_folder_dialog());
        }
    }
}
