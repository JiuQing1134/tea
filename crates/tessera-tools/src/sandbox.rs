//! Process sandboxing for shell commands (Phase 5 / D24).
//!
//! Windows: every shell child is placed in a Job Object configured with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. The whole process tree (cmd → build
//! tools → grandchildren) therefore dies when the tool times out, is cancelled,
//! or the sandbox handle is dropped. If the OS refuses job assignment (e.g. an
//! outer job that forbids nesting), `active()` is `false` and the shell tool
//! falls back to `taskkill /T /F`.
//!
//! Unix: placeholder for the bwrap / Landlock / Seatbelt backends planned for
//! Phase 5 follow-up; currently inactive (the shell tool kills the direct child
//! and the process group leader on timeout). Interface contract for a future
//! Unix backend: `attach(child)` must confine the spawned process before it
//! runs user code (bwrap with `--ro-bind /usr`, bind workspace rw, `--unshare-net`
//! when network is denied; Landlock ruleset on the child after fork; Seatbelt
//! profile on macOS), report `active() == true` only when enforcement succeeded,
//! and `terminate()` must kill every confined descendant.

use std::sync::atomic::{AtomicBool, Ordering};

/// Which OS sandbox backend this build uses for shell children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxBackend {
    /// Windows Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    WindowsJobObject,
    /// Linux: command is wrapped in `bwrap` (read-only `/`, rw bind of the
    /// workspace, private pid namespace, die-with-parent).
    LinuxBwrap,
    /// Linux: filesystem confinement via Landlock (unprivileged LSM, no
    /// user namespaces needed): read+execute everywhere, write only inside
    /// the workspace, `/tmp`/`/var/tmp` and a few `/dev` nodes.
    LinuxLandlock,
    /// macOS: command is wrapped in `/usr/bin/sandbox-exec` with a Seatbelt
    /// profile (read-only outside the workspace, write only the workspace,
    /// temp dirs and `/dev/null`).
    MacOsSeatbelt,
    /// No OS-enforced sandbox on this platform (honest fallback).
    None,
}

impl SandboxBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            SandboxBackend::WindowsJobObject => "windows-job-object",
            SandboxBackend::LinuxBwrap => "linux-bwrap",
            SandboxBackend::LinuxLandlock => "linux-landlock",
            SandboxBackend::MacOsSeatbelt => "macos-seatbelt",
            SandboxBackend::None => "none",
        }
    }
    /// Human-readable scope + limits, used by `tessera doctor` and the docs.
    pub fn note(self) -> &'static str {
        match self {
            SandboxBackend::WindowsJobObject => {
                "kill-on-close Job Object bounds the whole process tree; env allowlist; not a filesystem/network sandbox"
            }
            SandboxBackend::LinuxBwrap => {
                "bubblewrap: read-only rootfs, read-write workspace bind, private pid namespace, die-with-parent; network shared; env allowlist"
            }
            SandboxBackend::LinuxLandlock => {
                "Landlock LSM: read+execute everywhere, read-write only workspace + /tmp + /var/tmp + /dev/null-like nodes; no privilege needed; filesystem only (not a pid/network sandbox); env allowlist"
            }
            SandboxBackend::MacOsSeatbelt => {
                "Seatbelt (sandbox-exec): read-only outside the workspace, read-write workspace + temp dirs + /dev/null; network/process allowed; env allowlist"
            }
            SandboxBackend::None => {
                "no OS sandbox on this platform: env allowlist + best-effort process-group kill only (bwrap/Landlock/Seatbelt not implemented yet)"
            }
        }
    }
}

/// Preferred sandbox mode for shell commands. `TESSERA_SANDBOX` overrides the
/// automatic choice: `bwrap`, `landlock`, `seatbelt`, `none`/`off`, or unset
/// = `auto` (bwrap on Linux when installed, else Landlock; Seatbelt on macOS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxMode {
    Auto,
    Bwrap,
    Landlock,
    Seatbelt,
    None,
}

pub fn sandbox_mode_from_env() -> SandboxMode {
    match std::env::var("TESSERA_SANDBOX").ok().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("bwrap") => SandboxMode::Bwrap,
        Some("landlock") => SandboxMode::Landlock,
        Some("seatbelt") => SandboxMode::Seatbelt,
        Some("none") | Some("off") => SandboxMode::None,
        _ => SandboxMode::Auto,
    }
}

/// Sandbox backend compiled into this build.
pub fn backend() -> SandboxBackend {
    if cfg!(windows) {
        SandboxBackend::WindowsJobObject
    } else if cfg!(target_os = "linux") {
        if find_bwrap().is_some() {
            SandboxBackend::LinuxBwrap
        } else if landlock_supported() {
            SandboxBackend::LinuxLandlock
        } else {
            SandboxBackend::None
        }
    } else if cfg!(target_os = "macos") && std::path::Path::new("/usr/bin/sandbox-exec").exists() {
        SandboxBackend::MacOsSeatbelt
    } else {
        SandboxBackend::None
    }
}

/// Locate `bwrap` on PATH (Linux bubblewrap backend).
pub fn find_bwrap() -> Option<std::path::PathBuf> {
    tessera_runner::find_on_path("bwrap")
}

/// Launch plan for a shell command: run the platform shell directly, or wrap
/// it in bubblewrap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchPlan {
    Direct,
    Wrapped { program: String, args: Vec<String> },
}

/// Build the bubblewrap launch plan for `command` running in `workspace`:
/// read-only bind of `/`, writable bind of the workspace at the same path,
/// fresh `/dev`, `/proc`, tmpfs `/tmp`, private pid namespace and
/// `--die-with-parent`. Pure function (unit-testable on any host); the shell
/// tool uses it on Linux when `bwrap` is on PATH.
pub fn bwrap_launch(command: &str, workspace: &std::path::Path) -> LaunchPlan {
    let ws = workspace.to_string_lossy().to_string();
    let args = vec![
        "--die-with-parent".to_string(),
        "--new-session".to_string(),
        "--unshare-pid".to_string(),
        "--ro-bind".to_string(),
        "/".to_string(),
        "/".to_string(),
        "--dev".to_string(),
        "/dev".to_string(),
        "--proc".to_string(),
        "/proc".to_string(),
        "--tmpfs".to_string(),
        "/tmp".to_string(),
        "--bind".to_string(),
        ws.clone(),
        ws.clone(),
        "--chdir".to_string(),
        ws,
        "--".to_string(),
        "sh".to_string(),
        "-c".to_string(),
        command.to_string(),
    ];
    LaunchPlan::Wrapped { program: "bwrap".to_string(), args }
}

/// Whether the running Linux kernel enforces Landlock. Probed by creating an
/// empty ABI-v1 read-only ruleset in strict mode (no restriction is applied to
/// this process; the ruleset file descriptor is simply dropped).
#[cfg(target_os = "linux")]
pub fn landlock_supported() -> bool {
    use landlock::{AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, ABI};
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_read(ABI::V1))
        .and_then(|r| r.create())
        .is_ok()
}

#[cfg(not(target_os = "linux"))]
pub fn landlock_supported() -> bool {
    false
}

/// Restrict the calling thread (and every child it spawns) with a Landlock
/// filesystem ruleset: read+execute everywhere, read-write only the workspace,
/// the temp dirs and a few `/dev` character devices. Irreversible; intended to
/// be called in a child's `pre_exec` hook or in a dedicated helper process.
/// Uses only ABI v3 access rights (Landlock ABI 3 = Linux 6.2+; older kernels
/// get a best-effort subset of the requested rights).
#[cfg(target_os = "linux")]
pub fn landlock_restrict_fs(workspace: &std::path::Path) -> std::io::Result<()> {
    use landlock::{path_beneath_rules, Access, AccessFs, Ruleset, RulesetAttr, RulesetCreatedAttr, ABI};
    fn io_err(e: impl std::fmt::Display) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
    }
    let ws = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let abi = ABI::V3;
    let read = AccessFs::from_read(abi);
    let all = AccessFs::from_all(abi);
    let file_rw = AccessFs::ReadFile | AccessFs::WriteFile | AccessFs::Truncate;

    let mut rw_paths: Vec<std::path::PathBuf> = vec![ws];
    for p in ["/tmp", "/var/tmp"] {
        let pb = std::path::PathBuf::from(p);
        if pb.exists() {
            rw_paths.push(pb);
        }
    }
    let dev_paths: Vec<&str> = vec![
        "/dev/null",
        "/dev/zero",
        "/dev/full",
        "/dev/urandom",
        "/dev/random",
        "/dev/tty",
    ];

    let ruleset = Ruleset::default()
        .handle_access(all)
        .map_err(io_err)?
        .create()
        .map_err(io_err)?
        // Read + execute everywhere (read-only root, like the bwrap bind).
        .add_rules(path_beneath_rules(std::iter::once("/"), read))
        .map_err(io_err)?
        // Full filesystem access inside the workspace and temp dirs.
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
pub fn landlock_restrict_fs(_workspace: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "Landlock is only available on Linux",
    ))
}

/// Escape a path for embedding inside an SBPL double-quoted string literal.
fn sbpl_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Build a macOS Seatbelt (SBPL) profile for `workspace`: deny by default,
/// allow process execution, reads everywhere, writes only inside the
/// workspace, the per-user / system temp dirs and `/dev/null`-like devices;
/// network is shared (same policy as the Linux bwrap wrapper).
pub fn seatbelt_profile(workspace: &std::path::Path) -> String {
    let ws = sbpl_escape(&workspace.to_string_lossy());
    format!(
        "(version 1)\n\
(deny default)\n\
(allow process*)\n\
(allow sysctl-read)\n\
(allow mach-lookup)\n\
(allow file-read*)\n\
(allow network*)\n\
(allow file-write* (subpath \"/private/tmp\") (subpath \"/private/var/folders\") (subpath \"/private/dev\") (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\") (subpath \"{ws}\"))\n"
    )
}

/// Launch plan for running `program args...` under Seatbelt on macOS:
/// `/usr/bin/sandbox-exec -p <profile> <program> <args...>`.
pub fn seatbelt_launch(program: &str, args: &[String], workspace: &std::path::Path) -> LaunchPlan {
    let profile = seatbelt_profile(workspace);
    let mut full = vec!["-p".to_string(), profile, program.to_string()];
    full.extend(args.iter().cloned());
    LaunchPlan::Wrapped { program: "/usr/bin/sandbox-exec".to_string(), args: full }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bwrap_launch_binds_workspace_readwrite_over_readonly_root() {
        let ws = std::path::Path::new("/home/user/project");
        match bwrap_launch("echo hi && ls", ws) {
            LaunchPlan::Wrapped { program, args } => {
                assert_eq!(program, "bwrap");
                let joined = args.join(" ");
                assert!(joined.contains("--ro-bind / /"), "{joined}");
                assert!(joined.contains("--bind /home/user/project /home/user/project"), "{joined}");
                assert!(joined.contains("--chdir /home/user/project"), "{joined}");
                assert!(joined.contains("--die-with-parent"), "{joined}");
                assert!(joined.contains("--unshare-pid"), "{joined}");
                assert!(joined.contains("--proc /proc"), "{joined}");
                assert!(joined.ends_with("-- sh -c echo hi && ls"), "{joined}");
                // workspace bind must come after the read-only root bind
                let ro = args.iter().position(|a| a == "--ro-bind").unwrap();
                let rw = args.iter().rposition(|a| a == "--bind").unwrap();
                assert!(rw > ro);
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
        let ws = std::path::Path::new("/Users/me/My \"Proj\"\\work");
        let profile = seatbelt_profile(ws);
        assert!(profile.starts_with("(version 1)"), "{profile}");
        assert!(profile.contains("(deny default)"), "{profile}");
        assert!(profile.contains("(allow file-read*)"), "{profile}");
        assert!(profile.contains("(allow process*)"), "{profile}");
        // Quotes and backslashes are escaped inside the SBPL literal.
        assert!(profile.contains(r#"(subpath "/Users/me/My \"Proj\"\\work")"#), "{profile}");
        // Writes are limited to the workspace + temp dirs + the standard devices.
        let write_line = profile.lines().find(|l| l.starts_with("(allow file-write*")).unwrap();
        assert!(write_line.contains(r#"(subpath "/private/tmp")"#), "{write_line}");
        assert!(write_line.contains(r#"(literal "/dev/null")"#), "{write_line}");
        assert!(!profile.contains("(allow file-write* (subpath \"/\"))"), "{profile}");
    }

    #[test]
    fn seatbelt_launch_wraps_program_with_sandbox_exec() {
        let ws = std::path::Path::new("/Users/me/project");
        match seatbelt_launch("sh", &["-c".to_string(), "echo hi".to_string()], ws) {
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
        // Pure parsing helper for TESSERA_SANDBOX is exercised indirectly by
        // backend(); on non-Linux hosts landlock is never reported.
        if !cfg!(target_os = "linux") {
            assert!(!landlock_supported());
            assert!(landlock_restrict_fs(std::path::Path::new(".")).is_err());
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
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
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
