//! Process sandboxing for shell commands (Phase 5 / D24).
//!
//! Windows: every shell child is placed in a Job Object configured with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. The whole process tree (cmd → build
//! tools → grandchildren) therefore dies when the tool times out, is cancelled,
//! or the sandbox handle is dropped. If the OS refuses job assignment (e.g. an
//! outer job that forbids nesting), `active()` is `false` and the shell tool
//! falls back to `taskkill /T /F`.
//!
//! Unix: [`command`] starts a program under bubblewrap, Landlock or Seatbelt,
//! which limit where it may write (see [`writable`]). What it has started is
//! stopped by its process group.

#[cfg(unix)]
mod writable;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Which OS sandbox backend this build uses for shell children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxBackend {
    /// Windows Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    WindowsJobObject,
    /// Windows opt-in write jail (`TEA_SANDBOX=lowbox`): the command runs
    /// under a restricted Low-integrity token, so it can only write to the
    /// Low-labeled workspace (and a sandbox temp dir); reads and network are
    /// not restricted. The process tree is still bounded by a Job Object.
    WindowsLowbox,
    /// Linux: command is wrapped in `bwrap` (read-only `/`, rw bind of the
    /// writable folders, private pid namespace, die-with-parent).
    LinuxBwrap,
    /// Linux: filesystem confinement via Landlock (unprivileged LSM, no
    /// user namespaces needed): read+execute everywhere, write only inside
    /// the writable folders, the temp dirs and a few `/dev` nodes.
    LinuxLandlock,
    /// macOS: command is wrapped in `/usr/bin/sandbox-exec` with a Seatbelt
    /// profile (read-only outside the writable folders, temp dirs and
    /// `/dev/null`).
    MacOsSeatbelt,
    /// No OS-enforced sandbox on this platform (honest fallback).
    None,
}

impl SandboxBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            SandboxBackend::WindowsJobObject => "windows-job-object",
            SandboxBackend::WindowsLowbox => "windows-lowbox",
            SandboxBackend::LinuxBwrap => "linux-bwrap",
            SandboxBackend::LinuxLandlock => "linux-landlock",
            SandboxBackend::MacOsSeatbelt => "macos-seatbelt",
            SandboxBackend::None => "none",
        }
    }
    /// Human-readable scope + limits, used by `te doctor` and the docs.
    pub fn note(self) -> &'static str {
        match self {
            SandboxBackend::WindowsJobObject => {
                "kill-on-close Job Object bounds the whole process tree; env allowlist; not a filesystem/network sandbox (set TEA_SANDBOX=lowbox for the opt-in write jail)"
            }
            SandboxBackend::WindowsLowbox => {
                "low-integrity restricted token: writes only inside the Low-labeled workspace + sandbox temp dir (harness .tea kept Medium), reads and network unrestricted, Job Object process-tree kill; env allowlist; opt-in via TEA_SANDBOX=lowbox"
            }
            SandboxBackend::LinuxBwrap => {
                "bubblewrap: writes only inside the workspace, the data of its git repository, TMPDIR and CARGO_TARGET_DIR; private /tmp and pid namespace, die-with-parent; network shared; env allowlist"
            }
            SandboxBackend::LinuxLandlock => {
                "Landlock LSM: writes only inside the workspace, the data of its git repository, TMPDIR, CARGO_TARGET_DIR, /tmp, /var/tmp, /dev/shm and /dev/null-like nodes; no privilege needed; filesystem only (not a pid/network sandbox); env allowlist"
            }
            SandboxBackend::MacOsSeatbelt => {
                "Seatbelt (sandbox-exec): writes only inside the workspace, the data of its git repository, temp dirs, CARGO_TARGET_DIR and /dev/null; network/process allowed; env allowlist"
            }
            SandboxBackend::None => "commands can write everywhere that you can; env allowlist + process-group kill only",
        }
    }
}

/// Why commands run without a sandbox on a Linux host, and what can be done
/// about it. `None` if they are confined, or if the user has chosen this.
pub fn advice() -> Option<String> {
    if !cfg!(target_os = "linux") || sandbox_mode_from_env() != SandboxMode::Auto || backend() != SandboxBackend::None {
        return None;
    }
    let landlock = if landlock_supported() {
        "before Linux 5.19, Landlock also stops `cargo` and others from moving files between folders (TEA_SANDBOX=landlock uses it nevertheless)"
    } else {
        "this system has no Landlock"
    };
    let bwrap = if find_bwrap().is_some() { "`bwrap` is installed, but this system does not let it run" } else { "install `bubblewrap` to limit them" };
    Some(format!("commands can write everywhere that you can: {landlock}; {bwrap}"))
}

/// Preferred sandbox mode for shell commands. `TEA_SANDBOX` overrides the
/// automatic choice: `bwrap`, `landlock`, `seatbelt`, `lowbox` (Windows write
/// jail), `none`/`off`, or unset = `auto` (bwrap on Linux where it works, else
/// Landlock from Linux 5.19; Seatbelt on macOS; Job Object only on Windows).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxMode {
    Auto,
    Bwrap,
    Landlock,
    Seatbelt,
    Lowbox,
    None,
}

pub fn sandbox_mode_from_env() -> SandboxMode {
    match std::env::var("TEA_SANDBOX").ok().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("bwrap") => SandboxMode::Bwrap,
        Some("landlock") => SandboxMode::Landlock,
        Some("seatbelt") => SandboxMode::Seatbelt,
        Some("lowbox") | Some("low") | Some("low-integrity") => SandboxMode::Lowbox,
        Some("none") | Some("off") => SandboxMode::None,
        _ => SandboxMode::Auto,
    }
}

/// Sandbox backend compiled into this build and selected by `mode`. Pure with
/// respect to `mode` (it only probes host availability), so `TEA_SANDBOX=none`
/// is reported as `None` instead of claiming bwrap would wrap commands.
pub fn backend_for_mode(mode: SandboxMode) -> SandboxBackend {
    if cfg!(windows) {
        if mode == SandboxMode::Lowbox {
            SandboxBackend::WindowsLowbox
        } else {
            SandboxBackend::WindowsJobObject
        }
    } else if cfg!(target_os = "linux") {
        match mode {
            SandboxMode::None => SandboxBackend::None,
            SandboxMode::Bwrap => {
                if find_bwrap().is_some() {
                    SandboxBackend::LinuxBwrap
                } else {
                    SandboxBackend::None
                }
            }
            SandboxMode::Landlock => {
                if landlock_supported() {
                    SandboxBackend::LinuxLandlock
                } else {
                    SandboxBackend::None
                }
            }
            SandboxMode::Seatbelt | SandboxMode::Lowbox => SandboxBackend::None,
            SandboxMode::Auto => {
                if bwrap_works() {
                    SandboxBackend::LinuxBwrap
                } else if landlock_allows_moves() {
                    SandboxBackend::LinuxLandlock
                } else {
                    SandboxBackend::None
                }
            }
        }
    } else if cfg!(target_os = "macos") {
        match mode {
            SandboxMode::None | SandboxMode::Bwrap | SandboxMode::Landlock | SandboxMode::Lowbox => SandboxBackend::None,
            SandboxMode::Auto | SandboxMode::Seatbelt => {
                if std::path::Path::new("/usr/bin/sandbox-exec").exists() {
                    SandboxBackend::MacOsSeatbelt
                } else {
                    SandboxBackend::None
                }
            }
        }
    } else {
        let _ = mode;
        SandboxBackend::None
    }
}

/// Sandbox backend compiled into this build for the current `TEA_SANDBOX`.
pub fn backend() -> SandboxBackend {
    backend_for_mode(sandbox_mode_from_env())
}

/// Whether an explicitly requested [`SandboxMode`] can actually be enforced on
/// this host. `Auto` and `None` are always honoured (best-effort/direct).
/// Shell execution fails closed when an explicit mode is unavailable rather
/// than degrading silently to "no sandbox".
pub fn mode_supported(mode: SandboxMode) -> bool {
    match mode {
        SandboxMode::Auto | SandboxMode::None => true,
        SandboxMode::Lowbox => cfg!(windows),
        SandboxMode::Bwrap => cfg!(target_os = "linux") && find_bwrap().is_some(),
        SandboxMode::Landlock => cfg!(target_os = "linux") && landlock_supported(),
        SandboxMode::Seatbelt => cfg!(target_os = "macos") && std::path::Path::new("/usr/bin/sandbox-exec").exists(),
    }
}

/// Locate `bwrap` on PATH (Linux bubblewrap backend).
pub fn find_bwrap() -> Option<PathBuf> {
    tea_runner::find_on_path("bwrap")
}

/// Whether the installed `bwrap` can confine a command. Many containers and
/// Ubuntu 24.04 do not let it create the namespaces that it needs, and then
/// every command would fail. Tried once for each `bwrap` that is found.
fn bwrap_works() -> bool {
    static TRIED: std::sync::Mutex<Option<(PathBuf, bool)>> = std::sync::Mutex::new(None);
    let Some(bwrap) = find_bwrap() else { return false };
    let mut tried = TRIED.lock().unwrap_or_else(|broken| broken.into_inner());
    if let Some((_, works)) = tried.as_ref().filter(|(known, _)| *known == bwrap) {
        return *works;
    }
    let LaunchPlan::Wrapped { args, .. } = bwrap_launch("true", &[], Path::new("/"), &[]) else { return false };
    let quiet = std::process::Stdio::null;
    let works = std::process::Command::new(&bwrap).args(args).stdin(quiet()).stdout(quiet()).stderr(quiet()).status().is_ok_and(|status| status.success());
    *tried = Some((bwrap, works));
    works
}

/// How to start a program: directly, or wrapped in the program of a sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchPlan {
    Direct,
    Wrapped { program: String, args: Vec<String> },
}

/// `program` with `args`, running in `cwd` under the sandbox that `mode`
/// selects on this host, or without one.
#[cfg(unix)]
pub(crate) fn command(program: &str, args: &[String], cwd: &Path, workspace: &Path, mode: SandboxMode) -> tokio::process::Command {
    let backend = backend_for_mode(mode);
    let plan = match backend {
        SandboxBackend::LinuxBwrap => bwrap_launch(program, args, cwd, &writable::folders(workspace, cwd)),
        SandboxBackend::MacOsSeatbelt => seatbelt_launch(program, args, &writable::folders(workspace, cwd)),
        _ => LaunchPlan::Direct,
    };
    let (program, args) = match plan {
        LaunchPlan::Direct => (program.to_string(), args.to_vec()),
        LaunchPlan::Wrapped { program, args } => (program, args),
    };
    let mut command = tokio::process::Command::new(program);
    command.args(args);
    if backend == SandboxBackend::LinuxLandlock {
        let writable = writable::folders(workspace, cwd);
        // SAFETY: the closure runs in the forked child before exec and only
        // creates a Landlock ruleset that restricts this child.
        unsafe {
            command.pre_exec(move || landlock_restrict_fs(&writable));
        }
    }
    command
}

/// `program` under bubblewrap: everything is read-only except the `writable`
/// folders, with fresh `/dev`, `/proc` and `/tmp`, in a pid namespace of its
/// own, and it ends when Tea does.
pub fn bwrap_launch(program: &str, program_args: &[String], cwd: &Path, writable: &[PathBuf]) -> LaunchPlan {
    let mut args: Vec<String> = ["--die-with-parent", "--new-session", "--unshare-pid", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]
        .into_iter()
        .chain(["--tmpfs", "/tmp"])
        .map(str::to_string)
        .collect();
    for folder in writable {
        let folder = folder.to_string_lossy().into_owned();
        args.extend(["--bind".to_string(), folder.clone(), folder]);
    }
    args.extend(["--chdir".to_string(), cwd.to_string_lossy().into_owned(), "--".to_string(), program.to_string()]);
    args.extend(program_args.iter().cloned());
    LaunchPlan::Wrapped { program: "bwrap".to_string(), args }
}

/// Whether this kernel enforces a Landlock ruleset with these rights. Creating
/// the ruleset does not restrict this process.
#[cfg(target_os = "linux")]
fn landlock_handles(access: landlock::BitFlags<landlock::AccessFs>) -> bool {
    use landlock::{CompatLevel, Compatible, Ruleset, RulesetAttr};
    Ruleset::default().set_compatibility(CompatLevel::HardRequirement).handle_access(access).and_then(|r| r.create()).is_ok()
}

/// Whether the running Linux kernel enforces Landlock.
#[cfg(target_os = "linux")]
pub fn landlock_supported() -> bool {
    use landlock::{AccessFs, ABI};
    landlock_handles(AccessFs::from_read(ABI::V1))
}

#[cfg(not(target_os = "linux"))]
pub fn landlock_supported() -> bool {
    false
}

/// Whether confined programs can move and link files from one folder to
/// another, which `rustc` does for every crate. The first version of Landlock
/// (Linux 5.13 to 5.18) refuses that, whatever the rules say.
#[cfg(target_os = "linux")]
fn landlock_allows_moves() -> bool {
    landlock_handles(landlock::AccessFs::Refer.into())
}

#[cfg(not(target_os = "linux"))]
fn landlock_allows_moves() -> bool {
    false
}

/// Restrict the calling thread (and every child it spawns) with a Landlock
/// filesystem ruleset: read+execute everywhere, read-write only the `writable`
/// folders, the temp dirs and a few `/dev` character devices. Irreversible;
/// intended to be called in a child's `pre_exec` hook or in a dedicated helper
/// process. Uses only ABI v3 access rights (Landlock ABI 3 = Linux 6.2+; older
/// kernels get a best-effort subset of the requested rights).
#[cfg(target_os = "linux")]
pub fn landlock_restrict_fs(writable: &[PathBuf]) -> std::io::Result<()> {
    use landlock::{path_beneath_rules, Access, AccessFs, Ruleset, RulesetAttr, RulesetCreatedAttr, ABI};
    fn io_err(e: impl std::fmt::Display) -> std::io::Error {
        std::io::Error::other(e.to_string())
    }
    let abi = ABI::V3;
    let read = AccessFs::from_read(abi);
    let all = AccessFs::from_all(abi);
    let file_rw = AccessFs::ReadFile | AccessFs::WriteFile | AccessFs::Truncate;

    // `/dev/shm` holds the shared memory and semaphores of programs that
    // consist of several processes.
    let temporary = ["/tmp", "/var/tmp", "/dev/shm"].map(Path::new).into_iter().filter(|dir| dir.exists());
    let rw_paths: Vec<&Path> = writable.iter().map(PathBuf::as_path).chain(temporary).collect();
    let dev_paths: Vec<&str> = vec!["/dev/null", "/dev/zero", "/dev/full", "/dev/urandom", "/dev/random", "/dev/tty"];

    let ruleset = Ruleset::default()
        .handle_access(all)
        .map_err(io_err)?
        .create()
        .map_err(io_err)?
        // Read + execute everywhere (read-only root, like the bwrap bind).
        .add_rules(path_beneath_rules(std::iter::once("/"), read))
        .map_err(io_err)?
        // Full filesystem access inside the writable folders and temp dirs.
        .add_rules(path_beneath_rules(rw_paths.iter(), all))
        .map_err(io_err)?
        // Writing to the standard character devices (null/zero/urandom/...).
        // Note: symlinks like /dev/stdout are deliberately excluded: adding a
        // rule for a pipe-backed /proc/self/fd/N path fails with EBADFD.
        .add_rules(path_beneath_rules(dev_paths.iter(), file_rw))
        .map_err(io_err)?;
    ruleset.restrict_self().map_err(io_err)?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn landlock_restrict_fs(_writable: &[PathBuf]) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "Landlock is only available on Linux"))
}

/// Escape a path for embedding inside an SBPL double-quoted string literal.
fn sbpl_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Build a macOS Seatbelt (SBPL) profile: deny by default, allow process
/// execution, reads everywhere, writes only inside the `writable` folders, the
/// per-user / system temp dirs and `/dev/null`-like devices; network is shared
/// (same policy as the Linux bwrap wrapper).
pub fn seatbelt_profile(writable: &[PathBuf]) -> String {
    let writable: String = writable.iter().map(|folder| format!(" (subpath \"{}\")", sbpl_escape(&folder.to_string_lossy()))).collect();
    format!(
        "(version 1)\n\
(deny default)\n\
(allow process*)\n\
(allow sysctl-read)\n\
(allow mach-lookup)\n\
(allow file-read*)\n\
(allow network*)\n\
(allow file-write* (subpath \"/private/tmp\") (subpath \"/private/var/folders\") (subpath \"/private/dev\") (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\"){writable})\n"
    )
}

/// Launch plan for running `program args...` under Seatbelt on macOS:
/// `/usr/bin/sandbox-exec -p <profile> <program> <args...>`.
pub fn seatbelt_launch(program: &str, args: &[String], writable: &[PathBuf]) -> LaunchPlan {
    let profile = seatbelt_profile(writable);
    let mut full = vec!["-p".to_string(), profile, program.to_string()];
    full.extend(args.iter().cloned());
    LaunchPlan::Wrapped { program: "/usr/bin/sandbox-exec".to_string(), args: full }
}

// ---------------------------------------------------------------------------
// Windows low-integrity write jail (opt-in: `TEA_SANDBOX=lowbox`)
// ---------------------------------------------------------------------------
//
// How it works (all unprivileged — no admin rights needed):
// 1. The workspace directory gets an explicit `(WD,WO)` ACE for the current
//    user (the owner has implicit WRITE_DAC) and a Low mandatory label
//    `(OI)(CI)Low` applied recursively, so Low-integrity processes may write
//    there; the harness `.tea` directory is then re-labeled Medium so the
//    sandboxed shell cannot tamper with session logs/artifacts.
// 2. A per-workspace temp dir under `%TEMP%` is created and Low-labeled; it is
//    handed to the child as `TEMP`/`TMP` (toolchains need a writable temp).
// 3. A child is launched with `CreateRestrictedToken(DISABLE_MAX_PRIVILEGE)`
//    + Low integrity level via `CreateProcessAsUserW`, inheriting the helper's
//    std handles (pipes) and environment.
// The lowbox is a *write jail*: writes outside the workspace are denied by the
// Windows mandatory-integrity policy; reads and network are NOT restricted.

/// Hex-encode bytes (lowercase) for the lowbox helper's `--cmdline-hex` arg.
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decode hex produced by [`hex_encode`] (either case).
pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let nib = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        out.push((nib(pair[0])? << 4) | nib(pair[1])?);
    }
    Some(out)
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Per-workspace writable temp directory handed to lowbox children as
/// `TEMP`/`TMP` (the helper creates and Low-labels it before spawning).
pub fn lowbox_tmp_dir(workspace: &std::path::Path) -> std::path::PathBuf {
    let hash = fnv1a64(workspace.to_string_lossy().as_bytes());
    std::env::temp_dir().join(format!("tea-sandbox-{hash:016x}"))
}

/// Arguments passed to the helper executable (the `te` binary itself or
/// `TEA_SANDBOX_HELPER`) to run `raw_cmdline` inside the lowbox.
pub fn lowbox_helper_args(workspace: &std::path::Path, raw_cmdline: &str) -> Vec<String> {
    vec![
        "__sandbox-exec".to_string(),
        "--workspace".to_string(),
        workspace.to_string_lossy().to_string(),
        // Passed explicitly: the helper's own TEMP/TMP already point at this
        // sandbox dir (set by the parent), so it must not recompute the path
        // from its environment.
        "--tmp".to_string(),
        lowbox_tmp_dir(workspace).to_string_lossy().to_string(),
        "--cmdline-hex".to_string(),
        hex_encode(raw_cmdline.as_bytes()),
    ]
}

/// Executable that implements the hidden `__sandbox-exec` helper mode.
/// `TEA_SANDBOX_HELPER` overrides it (tests use the standalone helper
/// binary); production uses the current executable (`te.exe`).
pub fn lowbox_helper_exe() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("TEA_SANDBOX_HELPER") {
        if !p.is_empty() {
            return std::path::PathBuf::from(p);
        }
    }
    std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("te"))
}

/// Entry point for the hidden `__sandbox-exec` helper mode. Returns `Some(exit
/// code)` when the arguments start with `__sandbox-exec`, `None` otherwise
/// (callers continue with their normal CLI handling).
pub fn run_lowbox_helper_from_args<I>(args: I) -> Option<i32>
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    let args: Vec<std::ffi::OsString> = args.into_iter().collect();
    if !args.first().is_some_and(|a| a == "__sandbox-exec") {
        return None;
    }
    #[cfg(windows)]
    {
        Some(win_lowbox::run_helper(&args[1..]))
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        eprintln!("__sandbox-exec (lowbox) is only supported on Windows");
        Some(2)
    }
}

#[cfg(windows)]
mod win_lowbox {
    use super::{hex_decode, lowbox_tmp_dir};
    use std::ffi::{c_void, OsString};
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{
        AllocateAndInitializeSid, CreateRestrictedToken, DuplicateTokenEx, FreeSid, GetLengthSid, GetTokenInformation, SecurityImpersonation,
        SetTokenInformation, TokenIntegrityLevel, TokenPrimary, TokenUser, DISABLE_MAX_PRIVILEGE, SECURITY_MANDATORY_LABEL_AUTHORITY, SID_AND_ATTRIBUTES,
        TOKEN_ALL_ACCESS, TOKEN_MANDATORY_LABEL, TOKEN_USER,
    };
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    use windows_sys::Win32::System::SystemServices::{SECURITY_MANDATORY_LOW_RID, SE_GROUP_INTEGRITY};
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, CreateProcessWithTokenW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject, CREATE_NO_WINDOW,
        INFINITE, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn last_err(what: &str) -> String {
        unsafe { format!("{what} failed (Win32 error {})", GetLastError()) }
    }

    fn os(s: impl AsRef<std::ffi::OsStr>) -> OsString {
        s.as_ref().to_os_string()
    }

    fn current_user_sid() -> Result<String, String> {
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut token) == 0 {
                return Err(last_err("OpenProcessToken"));
            }
            let mut needed: u32 = 0;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
            let mut buf = vec![0u8; needed.max(1) as usize];
            if GetTokenInformation(token, TokenUser, buf.as_mut_ptr() as *mut c_void, needed, &mut needed) == 0 {
                CloseHandle(token);
                return Err(last_err("GetTokenInformation(TokenUser)"));
            }
            let tu = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut sid_str: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(tu.User.Sid, &mut sid_str) == 0 {
                CloseHandle(token);
                return Err(last_err("ConvertSidToStringSidW"));
            }
            let len = (0..).take_while(|&i| *sid_str.add(i) != 0).count();
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(sid_str, len));
            LocalFree(sid_str as _);
            CloseHandle(token);
            Ok(s)
        }
    }

    fn icacls(args: &[OsString]) -> Result<(), String> {
        let exe = std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32").join("icacls.exe"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("icacls.exe"));
        let out = std::process::Command::new(&exe).args(args).output().map_err(|e| format!("failed to run icacls: {e}"))?;
        if !out.status.success() {
            return Err(format!("icacls {:?} failed ({}): {}", args, out.status, String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(())
    }

    fn ensure_workspace_labeled(ws: &Path, sid: &str) -> Result<(), String> {
        let tea_dir = ws.join(".tea");
        let sandbox_dir = tea_dir.join("sandbox");
        let marker = sandbox_dir.join("lowbox.ok");
        if marker.is_file() {
            return Ok(());
        }
        std::fs::create_dir_all(&sandbox_dir).map_err(|e| format!("create {}: {e}", sandbox_dir.display()))?;
        // The owner has implicit WRITE_DAC, so granting WRITE_OWNER to self is
        // allowed and is required before changing the mandatory label.
        icacls(&[os(ws), os("/grant"), os(format!("*{sid}:(OI)(CI)(WD,WO)"))])?;
        icacls(&[os(ws), os("/setintegritylevel"), os("(OI)(CI)Low"), os("/T")])?;
        // Keep harness state (.tea: session logs, artifacts) out of reach of
        // the Low-integrity child.
        icacls(&[os(&tea_dir), os("/setintegritylevel"), os("(OI)(CI)Medium"), os("/T")])?;
        std::fs::write(&marker, "lowbox workspace labeled\r\n").map_err(|e| format!("write marker {}: {e}", marker.display()))?;
        Ok(())
    }

    fn ensure_sandbox_tmp(tmp: &Path, sid: &str) -> Result<(), String> {
        std::fs::create_dir_all(tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
        icacls(&[os(tmp), os("/grant"), os(format!("*{sid}:(OI)(CI)(WD,WO)"))])?;
        icacls(&[os(tmp), os("/setintegritylevel"), os("(OI)(CI)Low"), os("/T")])?;
        Ok(())
    }

    /// Create a restricted token and lower its integrity level to Low.
    fn low_token() -> Result<HANDLE, String> {
        unsafe {
            let mut base: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut base) == 0 {
                return Err(last_err("OpenProcessToken"));
            }
            let mut restricted: HANDLE = std::ptr::null_mut();
            if CreateRestrictedToken(base, DISABLE_MAX_PRIVILEGE, 0, std::ptr::null(), 0, std::ptr::null(), 0, std::ptr::null(), &mut restricted) == 0 {
                CloseHandle(base);
                return Err(last_err("CreateRestrictedToken"));
            }
            let mut low: HANDLE = std::ptr::null_mut();
            if DuplicateTokenEx(restricted, TOKEN_ALL_ACCESS, std::ptr::null(), SecurityImpersonation, TokenPrimary, &mut low) == 0 {
                CloseHandle(restricted);
                CloseHandle(base);
                return Err(last_err("DuplicateTokenEx"));
            }
            CloseHandle(restricted);
            CloseHandle(base);
            let mut sid: *mut c_void = std::ptr::null_mut();
            if AllocateAndInitializeSid(&SECURITY_MANDATORY_LABEL_AUTHORITY, 1, SECURITY_MANDATORY_LOW_RID as u32, 0, 0, 0, 0, 0, 0, 0, &mut sid) == 0 {
                CloseHandle(low);
                return Err(last_err("AllocateAndInitializeSid"));
            }
            let mut tml = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid, Attributes: SE_GROUP_INTEGRITY as u32 } };
            let size = std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(sid);
            let ok = SetTokenInformation(low, TokenIntegrityLevel, &tml as *const _ as *const c_void, size);
            let _ = &mut tml;
            FreeSid(sid);
            if ok == 0 {
                CloseHandle(low);
                return Err(last_err("SetTokenInformation(TokenIntegrityLevel)"));
            }
            Ok(low)
        }
    }

    fn spawn_in_lowbox(token: HANDLE, cmdline: &str) -> Result<i32, String> {
        unsafe {
            let mut wide_cmd = wide(cmdline);
            let mut si: STARTUPINFOW = std::mem::zeroed();
            si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
            let hin = GetStdHandle(STD_INPUT_HANDLE);
            let hout = GetStdHandle(STD_OUTPUT_HANDLE);
            let herr = GetStdHandle(STD_ERROR_HANDLE);
            let valid = |h: HANDLE| !h.is_null() && h != INVALID_HANDLE_VALUE;
            for h in [hin, hout, herr] {
                if valid(h) {
                    SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
                }
            }
            si.dwFlags = STARTF_USESTDHANDLES;
            si.hStdInput = if valid(hin) { hin } else { std::ptr::null_mut() };
            si.hStdOutput = if valid(hout) { hout } else { std::ptr::null_mut() };
            si.hStdError = if valid(herr) { herr } else { std::ptr::null_mut() };
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
            let mut ok = CreateProcessAsUserW(
                token,
                std::ptr::null(),
                wide_cmd.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                CREATE_NO_WINDOW,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            );
            if ok == 0 {
                ok = CreateProcessWithTokenW(
                    token,
                    0,
                    std::ptr::null(),
                    wide_cmd.as_mut_ptr(),
                    CREATE_NO_WINDOW,
                    std::ptr::null(),
                    std::ptr::null(),
                    &si,
                    &mut pi,
                );
            }
            if ok == 0 {
                return Err(last_err("CreateProcessAsUserW"));
            }
            let wait = WaitForSingleObject(pi.hProcess, INFINITE);
            let mut code: u32 = 1;
            if wait == u32::MAX || GetExitCodeProcess(pi.hProcess, &mut code) == 0 {
                let e = last_err("WaitForSingleObject/GetExitCodeProcess");
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
                return Err(e);
            }
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            Ok(code as i32)
        }
    }

    /// Helper entry: `__sandbox-exec --workspace <dir> --cmdline-hex <hex>`.
    /// Labels the workspace (once), creates the sandbox temp dir, spawns the
    /// decoded command line in a Low-integrity restricted token, and returns
    /// the child's exit code (125 on setup/launch failure — fail closed).
    pub fn run_helper(args: &[OsString]) -> i32 {
        match run_helper_inner(args) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("[lowbox] {e}");
                125
            }
        }
    }

    fn run_helper_inner(args: &[OsString]) -> Result<i32, String> {
        let mut workspace: Option<PathBuf> = None;
        let mut tmp_arg: Option<PathBuf> = None;
        let mut cmdline_hex: Option<String> = None;
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.to_string_lossy().as_ref() {
                "--workspace" => workspace = it.next().map(PathBuf::from),
                "--tmp" => tmp_arg = it.next().map(PathBuf::from),
                "--cmdline-hex" => cmdline_hex = it.next().map(|s| s.to_string_lossy().to_string()),
                other => return Err(format!("unexpected argument `{other}`")),
            }
        }
        let ws = workspace.ok_or("missing --workspace")?;
        let tmp = tmp_arg.unwrap_or_else(|| lowbox_tmp_dir(&ws));
        let hex = cmdline_hex.ok_or("missing --cmdline-hex")?;
        let bytes = hex_decode(&hex).ok_or("invalid --cmdline-hex")?;
        let cmdline = String::from_utf8(bytes).map_err(|_| "command line is not UTF-8".to_string())?;
        let sid = current_user_sid()?;
        ensure_workspace_labeled(&ws, &sid)?;
        ensure_sandbox_tmp(&tmp, &sid)?;
        let token = low_token()?;
        let result = spawn_in_lowbox(token, &cmdline);
        unsafe { CloseHandle(token) };
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bwrap_launch_binds_workspace_readwrite_over_readonly_root() {
        let writable = ["/home/user/.git", "/home/user/project"].map(PathBuf::from);
        match bwrap_launch("sh", &["-c".to_string(), "echo hi && ls".to_string()], Path::new("/home/user/project/src"), &writable) {
            LaunchPlan::Wrapped { program, args } => {
                assert_eq!(program, "bwrap");
                let joined = args.join(" ");
                assert!(joined.contains("--ro-bind / /"), "{joined}");
                assert!(joined.contains("--bind /home/user/.git /home/user/.git --bind /home/user/project /home/user/project"), "{joined}");
                assert!(joined.contains("--chdir /home/user/project/src"), "{joined}");
                assert!(joined.contains("--die-with-parent"), "{joined}");
                assert!(joined.contains("--unshare-pid"), "{joined}");
                assert!(joined.contains("--proc /proc"), "{joined}");
                assert!(joined.ends_with("-- sh -c echo hi && ls"), "{joined}");
                // The writable folders come after what would hide them.
                let first = args.iter().position(|a| a == "--bind").unwrap();
                assert!(["--ro-bind", "--tmpfs"].iter().all(|other| args.iter().rposition(|a| a == other).unwrap() < first), "{joined}");
            }
            other => panic!("expected wrapped plan, got {other:?}"),
        }
    }

    #[test]
    fn backend_strings_are_stable() {
        assert_eq!(SandboxBackend::WindowsJobObject.as_str(), "windows-job-object");
        assert_eq!(SandboxBackend::LinuxBwrap.as_str(), "linux-bwrap");
        assert_eq!(SandboxBackend::None.as_str(), "none");
        assert!(SandboxBackend::LinuxBwrap.note().contains("bubblewrap"));
        // On this (Windows) host the compiled backend is the Job Object.
        if cfg!(windows) {
            assert_eq!(backend(), SandboxBackend::WindowsJobObject);
        }
    }

    #[test]
    fn seatbelt_profile_confines_writes_and_escapes_the_workspace() {
        let profile = seatbelt_profile(&["/Users/me/My \"Proj\"\\work", "/Users/me/.git"].map(PathBuf::from));
        assert!(profile.starts_with("(version 1)"), "{profile}");
        assert!(profile.contains("(deny default)"), "{profile}");
        assert!(profile.contains("(allow file-read*)"), "{profile}");
        assert!(profile.contains("(allow process*)"), "{profile}");
        // Quotes and backslashes are escaped inside the SBPL literal.
        assert!(profile.contains(r#"(subpath "/Users/me/My \"Proj\"\\work") (subpath "/Users/me/.git"))"#), "{profile}");
        // Writes are limited to the workspace + temp dirs + the standard devices.
        let write_line = profile.lines().find(|l| l.starts_with("(allow file-write*")).unwrap();
        assert!(write_line.contains(r#"(subpath "/private/tmp")"#), "{write_line}");
        assert!(write_line.contains(r#"(literal "/dev/null")"#), "{write_line}");
        assert!(!profile.contains("(allow file-write* (subpath \"/\"))"), "{profile}");
    }

    #[test]
    fn seatbelt_launch_wraps_program_with_sandbox_exec() {
        match seatbelt_launch("sh", &["-c".to_string(), "echo hi".to_string()], &["/Users/me/project".into()]) {
            LaunchPlan::Wrapped { program, args } => {
                assert_eq!(program, "/usr/bin/sandbox-exec");
                assert_eq!(args[0], "-p");
                assert!(args[1].contains(r#"(subpath "/Users/me/project")"#), "{:?}", args[1]);
                assert_eq!(&args[2..], &["sh".to_string(), "-c".to_string(), "echo hi".to_string()]);
            }
            other => panic!("expected wrapped plan, got {other:?}"),
        }
    }

    #[test]
    fn sandbox_mode_strings_and_backend_stay_in_sync() {
        assert_eq!(SandboxBackend::LinuxLandlock.as_str(), "linux-landlock");
        assert_eq!(SandboxBackend::MacOsSeatbelt.as_str(), "macos-seatbelt");
        assert!(SandboxBackend::LinuxLandlock.note().contains("Landlock"));
        assert!(SandboxBackend::MacOsSeatbelt.note().contains("Seatbelt"));
        // Pure parsing helper for TEA_SANDBOX is exercised indirectly by
        // backend(); on non-Linux hosts landlock is never reported.
        if !cfg!(target_os = "linux") {
            assert!(!landlock_supported());
            assert!(landlock_restrict_fs(&[".".into()]).is_err());
        }
    }
}

/// Handle to the sandbox a child process was attached to.
pub struct ProcessSandbox {
    active: AtomicBool,
    #[cfg(windows)]
    job: Option<win::JobHandle>,
}

impl ProcessSandbox {
    /// Attach `child` (and anything it spawns afterwards) to a fresh sandbox.
    /// Best-effort: returns an inactive sandbox when the OS refuses.
    pub fn attach(child: &tokio::process::Child) -> Self {
        #[cfg(windows)]
        {
            let job = match child.raw_handle() {
                Some(handle) => win::create_and_assign(handle),
                None => None,
            };
            let active = job.is_some();
            Self { active: AtomicBool::new(active), job }
        }
        #[cfg(not(windows))]
        {
            let _ = child;
            Self { active: AtomicBool::new(false) }
        }
    }

    /// Whether a real OS sandbox is enforcing the child's lifetime.
    pub fn active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    /// Kill every process attached to the sandbox (the whole tree).
    pub fn terminate(&self) {
        #[cfg(windows)]
        {
            if let Some(job) = &self.job {
                win::terminate(job);
            }
        }
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    pub struct JobHandle(pub HANDLE);
    // The job handle is just a kernel handle; it is safe to move/share.
    unsafe impl Send for JobHandle {}
    unsafe impl Sync for JobHandle {}

    impl Drop for JobHandle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Create a job with kill-on-close and assign `process` to it.
    pub fn create_and_assign(process: HANDLE) -> Option<JobHandle> {
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() || job == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                CloseHandle(job);
                return None;
            }
            let ok = AssignProcessToJobObject(job, process);
            if ok == 0 {
                CloseHandle(job);
                return None;
            }
            Some(JobHandle(job))
        }
    }

    pub fn terminate(job: &JobHandle) {
        unsafe {
            TerminateJobObject(job.0, 1);
        }
    }
}

#[cfg(test)]
mod lowbox_tests {
    use super::*;

    #[test]
    fn hex_roundtrip_and_rejects_garbage() {
        for s in ["", "cmd.exe /C echo hi & dir", "line1\r\nline2"] {
            let enc = hex_encode(s.as_bytes());
            assert!(enc.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
            assert_eq!(hex_decode(&enc).unwrap(), s.as_bytes());
        }
        assert_eq!(hex_decode("0G"), None);
        assert_eq!(hex_decode("abc"), None);
        assert_eq!(hex_decode(&hex_encode(b"ok").to_uppercase()).unwrap(), b"ok");
    }

    #[test]
    fn helper_args_and_tmp_dir_are_deterministic() {
        let ws = std::path::Path::new(r"C:\work\proj");
        let args = lowbox_helper_args(ws, "cmd.exe /C echo hi");
        assert_eq!(args[0], "__sandbox-exec");
        assert_eq!(args[1], "--workspace");
        assert_eq!(args[2], r"C:\work\proj");
        assert_eq!(args[3], "--tmp");
        assert_eq!(args[4], lowbox_tmp_dir(ws).to_string_lossy());
        assert_eq!(args[5], "--cmdline-hex");
        assert_eq!(String::from_utf8(hex_decode(&args[6]).unwrap()).unwrap(), "cmd.exe /C echo hi");
        let a = lowbox_tmp_dir(ws);
        let b = lowbox_tmp_dir(ws);
        assert_eq!(a, b);
        assert!(a.file_name().unwrap().to_string_lossy().starts_with("tea-sandbox-"));
        assert_ne!(lowbox_tmp_dir(ws), lowbox_tmp_dir(std::path::Path::new(r"C:\work\other")));
        let none: Vec<std::ffi::OsString> = vec!["run".into(), "task".into()];
        assert!(run_lowbox_helper_from_args(none).is_none());
    }

    #[test]
    fn lowbox_backend_notes_and_strings() {
        assert_eq!(SandboxBackend::WindowsLowbox.as_str(), "windows-lowbox");
        assert!(SandboxBackend::WindowsLowbox.note().contains("low-integrity"));
        assert_eq!(SandboxBackend::WindowsJobObject.as_str(), "windows-job-object");
    }

    /// INV-B-19: an explicitly requested sandbox mode must be reported
    /// honestly and must be known to be supported or unavailable.
    #[test]
    fn regression_inv_b19_backend_for_mode_and_mode_supported() {
        // Auto and None are always honoured (best-effort / direct execution).
        assert!(mode_supported(SandboxMode::Auto));
        assert!(mode_supported(SandboxMode::None));
        if cfg!(windows) {
            assert_eq!(backend_for_mode(SandboxMode::None), SandboxBackend::WindowsJobObject);
            assert_eq!(backend_for_mode(SandboxMode::Lowbox), SandboxBackend::WindowsLowbox);
            assert!(mode_supported(SandboxMode::Lowbox));
            // POSIX-only backends are explicitly unsupported on Windows
            // (shell execution fails closed instead of silently ignoring them).
            assert!(!mode_supported(SandboxMode::Bwrap));
            assert!(!mode_supported(SandboxMode::Landlock));
            assert!(!mode_supported(SandboxMode::Seatbelt));
        }
        if cfg!(target_os = "linux") {
            assert_eq!(backend_for_mode(SandboxMode::None), SandboxBackend::None);
            assert!(!mode_supported(SandboxMode::Seatbelt));
            assert!(!mode_supported(SandboxMode::Lowbox));
            assert_eq!(mode_supported(SandboxMode::Bwrap), find_bwrap().is_some());
            assert_eq!(mode_supported(SandboxMode::Landlock), landlock_supported());
            assert_eq!(backend_for_mode(SandboxMode::Bwrap) == SandboxBackend::LinuxBwrap, find_bwrap().is_some());
            assert_eq!(backend_for_mode(SandboxMode::Landlock) == SandboxBackend::LinuxLandlock, landlock_supported());
        }
        if cfg!(target_os = "macos") {
            assert_eq!(backend_for_mode(SandboxMode::None), SandboxBackend::None);
            assert!(!mode_supported(SandboxMode::Bwrap));
            assert!(!mode_supported(SandboxMode::Lowbox));
        }
    }
}
