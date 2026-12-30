//! Property tests for BUG-123: `find_on_path` honors PATHEXT order (`.exe`,
//! then `.com`, `.cmd`, `.bat`, then the bare name on Windows; exact name on
//! Unix), searches PATH directories in order, and ignores non-files.
//!
//! PATH is a process-global; this test binary only contains these tests, and
//! every mutation is serialized behind a local mutex with RAII restoration.

use proptest::prelude::*;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tea_runner::find_on_path;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct PathGuard {
    prev: Option<OsString>,
}

impl PathGuard {
    fn set(dirs: &[PathBuf]) -> Self {
        let prev = std::env::var_os("PATH");
        let joined = std::env::join_paths(dirs).expect("join PATH entries");
        std::env::set_var("PATH", joined);
        PathGuard { prev }
    }
}

impl Drop for PathGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var("PATH", v),
            None => std::env::remove_var("PATH"),
        }
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-prop-runner-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

const CANDIDATES: &[&str] = &["tool.exe", "tool.com", "tool.cmd", "tool.bat", "tool"];

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 48, max_shrink_iters: 2_048, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// Per-directory layout: bitmask over CANDIDATES plus `dir_decoy` (a directory
/// named `tool.exe` must never be returned as an executable file).
fn dir_layouts() -> impl Strategy<Value = Vec<(u8, bool)>> {
    prop::collection::vec((0u8..32, any::<bool>()), 1..=4)
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_123_find_on_path_honors_pathext_priority_and_path_order(layouts in dir_layouts(), missing_first in any::<bool>(), bin in prop::sample::select(vec!["tool", "tool.exe", "definitely_absent_tool_xyz"])) {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = TempDir::new("pathext");
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut expected: Option<PathBuf> = None;

        let empty_dir = base.path.join("empty");
        std::fs::create_dir_all(&empty_dir).unwrap();
        if missing_first {
            dirs.push(empty_dir);
        }
        for (i, (mask, dir_decoy)) in layouts.iter().enumerate() {
            let dir = base.path.join(format!("d{i}"));
            std::fs::create_dir_all(&dir).unwrap();
            for (bit, name) in CANDIDATES.iter().enumerate() {
                if mask & (1 << bit) != 0 {
                    std::fs::write(dir.join(name), "").unwrap();
                }
            }
            if *dir_decoy {
                // Directory named like an executable: is_file() is false and it
                // must never be returned as a runnable binary.
                if mask & 1 == 0 {
                    std::fs::create_dir_all(dir.join("tool.exe")).unwrap();
                } else if mask & 4 == 0 {
                    std::fs::create_dir_all(dir.join("tool.cmd")).unwrap();
                }
            }
            dirs.push(dir);
        }

        // Reference resolution: first PATH directory containing the first
        // platform-preferred name (for explicit `.exe` lookups on Windows only
        // that name is considered).
        let lower = bin.to_ascii_lowercase();
        let has_ext = lower.ends_with(".exe") || lower.ends_with(".cmd") || lower.ends_with(".bat") || lower.ends_with(".com");
        let exts: Vec<String> = if cfg!(windows) {
            if has_ext {
                vec![bin.to_string()]
            } else {
                vec![
                    format!("{bin}.exe"),
                    format!("{bin}.com"),
                    format!("{bin}.cmd"),
                    format!("{bin}.bat"),
                    bin.to_string(),
                ]
            }
        } else {
            vec![bin.to_string()]
        };
        for dir in &dirs {
            for name in &exts {
                let p = dir.join(name);
                if p.is_file() {
                    expected = Some(p);
                    break;
                }
            }
            if expected.is_some() {
                break;
            }
        }

        let _guard = PathGuard::set(&dirs);
        let got = find_on_path(bin);
        prop_assert_eq!(&got, &expected, "bin={:?} layouts={:?} missing_first={}", bin, layouts, missing_first);
        // Missing binaries are simply None, never a directory or a panic.
        if expected.is_none() {
            prop_assert!(find_on_path("definitely_absent_tool_xyz").is_none());
        }
        // The returned path is always an existing file.
        if let Some(p) = find_on_path(bin) {
            prop_assert!(p.is_file(), "find_on_path returned a non-file: {:?}", p);
            prop_assert!(dirs.iter().any(|d| p.starts_with(d)));
        }
    }
}

#[test]
fn prop_bug_123_bare_name_prefers_cmd_shim_over_extensionless_only_when_no_exe() {
    // Direct regression of the Windows npm shim case: a `pyright-langserver.cmd`
    // shim is found even when no `.exe` exists; an `.exe` wins when both exist.
    if !cfg!(windows) {
        return;
    }
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let base = TempDir::new("shim");
    let shim_dir = base.path.join("npm");
    std::fs::create_dir_all(&shim_dir).unwrap();
    std::fs::write(shim_dir.join("pyright-langserver.cmd"), "@echo off\r\n").unwrap();
    std::fs::write(shim_dir.join("pyright-langserver"), "#!/bin/sh\n").unwrap(); // extensionless script: not executable by CreateProcess
    let _guard = PathGuard::set(std::slice::from_ref(&shim_dir));
    let got = find_on_path("pyright-langserver").expect("cmd shim must be found");
    assert_eq!(got, shim_dir.join("pyright-langserver.cmd"), ".cmd shim must beat the extensionless file");

    std::fs::write(shim_dir.join("pyright-langserver.exe"), "").unwrap();
    let got = find_on_path("pyright-langserver").expect("exe must be found");
    assert_eq!(got, shim_dir.join("pyright-langserver.exe"), ".exe must beat .cmd");

    std::fs::write(shim_dir.join("pyright-langserver.com"), "").unwrap();
    assert_eq!(find_on_path("pyright-langserver"), Some(shim_dir.join("pyright-langserver.exe")), ".exe must beat .com");
}
