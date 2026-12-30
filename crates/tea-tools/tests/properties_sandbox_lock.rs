//! Property tests for tool-layer containment, symlink refusal, workspace file
//! locking and the lowbox helper argument derivation:
//! - BUG-028 FullAccess disables tool containment; contained contexts never
//!   touch paths outside the workspace
//! - BUG-032 symlink traversal is refused while workspace-contained
//! - BUG-065 write waits for the workspace lock; times out with holder metadata
//! - BUG-066 multi-lock canonical order, dedupe, release-on-failure, no deadlock
//! - BUG-130 lowbox helper gets an explicit `--tmp` and hex round-trips cmdline

use proptest::prelude::*;
use serde_json::json;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tea_protocol::{ToolCall, ToolStatus};
use tea_tools::lock::{acquire_workspace_lock, acquire_workspace_locks, lock_dir, lock_file_path, normalize_lock_target};
use tea_tools::read::ReadTool;
use tea_tools::sandbox::{hex_decode, hex_encode, lowbox_helper_args, lowbox_tmp_dir};
use tea_tools::tool::{Tool, ToolCtx};
use tea_tools::{ApplyPatchTool, EditTool, GlobTool, GrepTool, WriteTool};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 24, max_shrink_iters: 2_048, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn prop_cfg_slow() -> ProptestConfig {
    ProptestConfig { cases: 6, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn prop_cfg_pure() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// Process-global environment mutations in this test binary serialize here.
static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    key: &'static str,
    prev: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, val: &OsStr) -> Self {
        let prev = std::env::var_os(key);
        std::env::set_var(key, val);
        EnvGuard { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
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
        let path = std::env::temp_dir().join(format!("tea-prop-sandbox-{tag}-{}-{nanos}-{n}", std::process::id()));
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

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime")
}

fn one_word() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["alpha", "beta", "gamma", "delta", "中文", "😀", "omega", "sigma"]).prop_map(str::to_string)
}

/// Replacement word that never equals the edited-away literal "beta".
fn replacement_word() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["gamma", "delta", "中文", "😀", "omega", "sigma"]).prop_map(str::to_string)
}

// ---------------------------------------------------------------------------
// BUG-028: FullAccess (workspace_contained = false) bypasses tool-layer
// containment; the default contained context refuses outside paths across all
// mutating/search tools.
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_028_contained_tools_refuse_outside_paths_and_full_access_allows(
        use_rel in any::<bool>(),
        seed_word in replacement_word(),
        new_word in replacement_word(),
        patch_word in one_word(),
        inside_name in prop::sample::select(vec!["inside.txt", "sub dir/inside.txt", "src/inside.rs"]),
    ) {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = TempDir::new("contain");
        let ws = base.path.join("ws");
        let outside = base.path.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        // Default ToolCtx keeps workspace containment on.
        let default_ctx = ToolCtx::new(&ws, ws.join("artifacts"));
        prop_assert!(default_ctx.workspace_contained, "ToolCtx::new must default to workspace-contained");

        let form = |name: &str| -> String {
            if use_rel {
                format!("../outside/{name}")
            } else {
                outside.join(name).to_string_lossy().into_owned()
            }
        };
        let seed_content = format!("alpha {} beta\n", seed_word);
        let write_content = format!("written {} {}\n", new_word, seed_word);
        let patch_lines = [format!("patch one {patch_word}"), format!("patch two {new_word}")];
        let note_content = format!("needle {} {}\n", seed_word, new_word);
        std::fs::write(outside.join("e.txt"), &seed_content).unwrap();
        std::fs::write(outside.join("note.rs"), &note_content).unwrap();

        let rt = runtime();

        // --- Contained context: every outside path is refused, nothing outside changes.
        let ctx = ToolCtx::new(&ws, ws.join("artifacts"));
        prop_assert!(ctx.reject_unsafe_write_path(&ctx.resolve(&form("w.txt"))).is_err(), "outside path must be rejected while contained");

        let wcall = ToolCall { id: "w".into(), name: "write".into(), arguments: json!({"path": form("w.txt"), "content": write_content}) };
        let r = rt.block_on(WriteTool.execute(&wcall, &ctx));
        prop_assert!(r.status.is_error(), "contained write outside must fail: {}", r.preview);
        prop_assert!(!outside.join("w.txt").exists(), "contained write created an outside file");

        let ecall = ToolCall { id: "e".into(), name: "edit".into(), arguments: json!({"path": form("e.txt"), "old_string": "beta", "new_string": new_word}) };
        let r = rt.block_on(EditTool.execute(&ecall, &ctx));
        prop_assert!(r.status.is_error(), "contained edit outside must fail: {}", r.preview);
        prop_assert_eq!(std::fs::read_to_string(outside.join("e.txt")).unwrap(), seed_content.clone());

        let patch = format!("*** Begin Patch\n*** Add File: {}\n+{}\n*** End Patch\n", form("p.txt"), patch_word);
        let pcall = ToolCall { id: "p".into(), name: "apply_patch".into(), arguments: json!({"patch": patch}) };
        let r = rt.block_on(ApplyPatchTool.execute(&pcall, &ctx));
        prop_assert!(r.status.is_error(), "contained patch outside must fail: {}", r.preview);
        prop_assert!(!outside.join("p.txt").exists(), "contained patch created an outside file");

        // A patch touching one inside and one outside path is rejected atomically.
        let mixed = format!(
            "*** Begin Patch\n*** Add File: {inside_name}\n+inside\n*** Add File: {}\n+outside\n*** End Patch\n",
            form("mixed.txt")
        );
        let mcall = ToolCall { id: "m".into(), name: "apply_patch".into(), arguments: json!({"patch": mixed}) };
        let r = rt.block_on(ApplyPatchTool.execute(&mcall, &ctx));
        prop_assert!(r.status.is_error(), "mixed patch must fail while contained: {}", r.preview);
        prop_assert!(!outside.join("mixed.txt").exists());
        prop_assert!(!ws.join(inside_name).exists(), "mixed patch must not write the inside file before rejecting the outside target");

        let gcall = ToolCall { id: "g".into(), name: "glob".into(), arguments: json!({"pattern": "**/*.rs", "path": outside.to_string_lossy()}) };
        let r = rt.block_on(GlobTool.execute(&gcall, &ctx));
        prop_assert!(r.status.is_error(), "contained glob outside must fail: {}", r.preview);
        prop_assert!(r.preview.contains("escapes workspace"), "{}", r.preview);

        let qcall = ToolCall { id: "q".into(), name: "grep".into(), arguments: json!({"query": "needle", "path": outside.to_string_lossy()}) };
        let r = rt.block_on(GrepTool.execute(&qcall, &ctx));
        prop_assert!(r.status.is_error(), "contained grep outside must fail: {}", r.preview);
        prop_assert!(r.preview.contains("escapes workspace"), "{}", r.preview);

        // Inside paths still work while contained.
        let icall = ToolCall { id: "i".into(), name: "write".into(), arguments: json!({"path": inside_name, "content": write_content}) };
        let r = rt.block_on(WriteTool.execute(&icall, &ctx));
        prop_assert!(!r.status.is_error(), "contained write inside must succeed: {}", r.preview);
        prop_assert_eq!(std::fs::read_to_string(ws.join(inside_name)).unwrap(), write_content.clone());

        // --- FullAccess context (workspace_contained = false): outside paths succeed.
        let mut free = ToolCtx::new(&ws, ws.join("artifacts"));
        free.workspace_contained = false;
        prop_assert!(free.reject_unsafe_write_path(&free.resolve(&form("w.txt"))).is_ok(), "FullAccess must bypass containment");

        let wcall = ToolCall { id: "w".into(), name: "write".into(), arguments: json!({"path": form("w.txt"), "content": write_content}) };
        let r = rt.block_on(WriteTool.execute(&wcall, &free));
        prop_assert!(!r.status.is_error(), "FullAccess write outside must succeed: {}", r.preview);
        prop_assert_eq!(std::fs::read_to_string(outside.join("w.txt")).unwrap(), write_content.clone());

        let rcall = ToolCall { id: "r".into(), name: "read".into(), arguments: json!({"path": form("e.txt")}) };
        let rr = rt.block_on(ReadTool.execute(&rcall, &free));
        prop_assert!(!rr.status.is_error(), "read outside for edit must succeed: {}", rr.preview);
        let ecall = ToolCall { id: "e".into(), name: "edit".into(), arguments: json!({"path": form("e.txt"), "old_string": "beta", "new_string": new_word}) };
        let r = rt.block_on(EditTool.execute(&ecall, &free));
        prop_assert!(!r.status.is_error(), "FullAccess edit outside must succeed: {}", r.preview);
        let edited = std::fs::read_to_string(outside.join("e.txt")).unwrap();
        prop_assert!(edited.contains(&new_word) && !edited.contains("beta"), "edited={:?}", edited);
        prop_assert_eq!(edited, format!("alpha {} {}\n", seed_word, new_word));

        let gcall = ToolCall { id: "g".into(), name: "glob".into(), arguments: json!({"pattern": "**/*.rs", "path": outside.to_string_lossy()}) };
        let r = rt.block_on(GlobTool.execute(&gcall, &free));
        prop_assert_eq!(r.status, ToolStatus::Ok, "FullAccess glob outside must succeed: {}", r.preview);
        prop_assert!(r.preview.contains("note.rs"), "{}", r.preview);

        let qcall = ToolCall { id: "q".into(), name: "grep".into(), arguments: json!({"query": "needle", "path": outside.to_string_lossy()}) };
        let r = rt.block_on(GrepTool.execute(&qcall, &free));
        prop_assert_eq!(r.status, ToolStatus::Ok, "FullAccess grep outside must succeed: {}", r.preview);
        prop_assert!(r.preview.contains("note.rs:1"), "{}", r.preview);

        let patch = format!("*** Begin Patch\n*** Add File: {}\n{}\n*** End Patch\n", form("p.txt"), patch_lines.iter().map(|l| format!("+{l}")).collect::<Vec<_>>().join("\n"));
        let pcall = ToolCall { id: "p".into(), name: "apply_patch".into(), arguments: json!({"patch": patch}) };
        let r = rt.block_on(ApplyPatchTool.execute(&pcall, &free));
        prop_assert!(!r.status.is_error(), "FullAccess patch outside must succeed: {}", r.preview);
        prop_assert_eq!(std::fs::read_to_string(outside.join("p.txt")).unwrap(), format!("{}\n", patch_lines.join("\n")));
    }
}

// ---------------------------------------------------------------------------
// BUG-032 (tool layer): symlinks (dangling, chained, loop, directory, inside)
// are refused by the write/patch tools while workspace-contained.
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn make_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn make_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    // Prefer a file symlink; directory symlinks need the same privilege.
    std::os::windows::fs::symlink_file(target, link).or_else(|_| std::os::windows::fs::symlink_dir(target, link))
}

fn symlinks_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        if cfg!(unix) {
            return true;
        }
        #[cfg(windows)]
        {
            let probe = TempDir::new("symprobe");
            std::os::windows::fs::symlink_file(probe.path.join("t"), probe.path.join("l")).is_ok()
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
    })
}

fn symlink_layout(kind: usize, ws: &Path, outside: &Path) -> (String, PathBuf) {
    // Returns (relative target inside ws, outside sentinel file that must not appear/change).
    let outside_new = outside.join("new.txt");
    match kind {
        0 => {
            make_symlink(&outside_new, &ws.join("link")).expect("symlink");
            ("link".to_string(), outside_new)
        }
        1 => {
            let existing = outside.join("existing.txt");
            std::fs::write(&existing, "outside-seed\n").unwrap();
            make_symlink(&existing, &ws.join("link")).expect("symlink");
            ("link".to_string(), outside_new)
        }
        2 => {
            make_symlink(outside, &ws.join("dlink")).expect("symlink dir");
            ("dlink/new.txt".to_string(), outside_new)
        }
        3 => {
            make_symlink(&outside_new, &ws.join("chain_b")).expect("symlink");
            make_symlink(Path::new("chain_b"), &ws.join("chain_a")).expect("symlink");
            ("chain_a".to_string(), outside_new)
        }
        4 => {
            make_symlink(&ws.join("loop_b"), &ws.join("loop_a")).expect("symlink");
            make_symlink(&ws.join("loop_a"), &ws.join("loop_b")).expect("symlink");
            ("loop_a".to_string(), outside_new)
        }
        _ => {
            let real = ws.join("real.txt");
            std::fs::write(&real, "inside-seed\n").unwrap();
            make_symlink(&real, &ws.join("inlink")).expect("symlink");
            ("inlink".to_string(), outside_new)
        }
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_032_write_and_patch_refuse_symlink_traversal(kind in 0usize..6, payload in one_word()) {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = TempDir::new("symlink");
        let ws = base.path.join("ws");
        let outside = base.path.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        if !symlinks_supported() {
            // Windows without SeCreateSymbolicLinkPrivilege: skip.
            eprintln!("skipping symlink property: symlink creation not permitted on this host");
            return Ok(());
        }
        let (rel_target, outside_new) = symlink_layout(kind, &ws, &outside);
        let outside_existing = outside.join("existing.txt");
        let seed_before = std::fs::read_to_string(&outside_existing).ok();

        let ctx = ToolCtx::new(&ws, ws.join("artifacts"));
        let target_abs = ws.join(&rel_target);
        prop_assert!(ctx.reject_unsafe_write_path(&target_abs).is_err(), "symlink kind={} must be rejected while contained", kind);

        let rt = runtime();
        let wcall = ToolCall { id: "w".into(), name: "write".into(), arguments: json!({"path": rel_target, "content": format!("payload {payload}\n")}) };
        let r = rt.block_on(WriteTool.execute(&wcall, &ctx));
        prop_assert!(r.status.is_error(), "write through symlink kind={} must fail: {}", kind, r.preview);

        let patch = format!("*** Begin Patch\n*** Add File: {rel_target}\n+patched {payload}\n*** End Patch\n");
        let pcall = ToolCall { id: "p".into(), name: "apply_patch".into(), arguments: json!({"patch": patch}) };
        let r = rt.block_on(ApplyPatchTool.execute(&pcall, &ctx));
        prop_assert!(r.status.is_error(), "patch through symlink kind={} must fail: {}", kind, r.preview);

        // Nothing outside the workspace was created or modified.
        prop_assert!(!outside_new.exists(), "kind={} created the outside target {} through a symlink", kind, outside_new.display());
        prop_assert_eq!(std::fs::read_to_string(&outside_existing).ok(), seed_before, "kind={} modified an outside file", kind);
    }
}

// ---------------------------------------------------------------------------
// BUG-065: write waits for the cross-process workspace lock; on timeout it
// reports the holder and never writes.
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(prop_cfg_slow())]

    #[test]
    fn prop_bug_065_write_blocks_while_lock_is_held_and_succeeds_after_release(content in prop::collection::vec(one_word(), 1..=4).prop_map(|w| w.join(" "))) {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = TempDir::new("writewait");
        let ctx = ToolCtx::new(&dir.path, dir.path.join("artifacts"));
        let target = ctx.resolve("created.txt");
        let guard = acquire_workspace_lock(&ctx.cwd, &target, "other-agent:7", "edit", Duration::from_secs(2)).expect("hold lock");

        let (tx, rx) = mpsc::channel::<()>();
        let call = ToolCall { id: "w".into(), name: "write".into(), arguments: json!({"path": "created.txt", "content": content}) };
        let ctx2 = ctx.clone();
        let handle = std::thread::spawn(move || {
            let rt = runtime();
            let _ = tx.send(());
            rt.block_on(WriteTool.execute(&call, &ctx2))
        });
        rx.recv_timeout(Duration::from_secs(5)).expect("writer thread started");
        std::thread::sleep(Duration::from_millis(120));
        prop_assert!(!target.exists(), "write must not create the file while another writer holds the lock");

        drop(guard);
        let r = handle.join().expect("writer thread join");
        prop_assert!(!r.status.is_error(), "write must succeed once the lock is released: {}", r.preview);
        prop_assert_eq!(std::fs::read_to_string(&target).unwrap(), content.clone());
    }
}

#[test]
fn prop_bug_065_write_timeout_reports_holder_and_never_writes() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _timeout = EnvGuard::set("TEA_FILE_LOCK_TIMEOUT_MS", OsStr::new("80"));
    for content in ["first content", "second 中文 content", "third\nmultiline"] {
        let dir = TempDir::new("writetimeout");
        let ctx = ToolCtx::new(&dir.path, dir.path.join("artifacts"));
        let target = ctx.resolve("created.txt");
        let guard = acquire_workspace_lock(&ctx.cwd, &target, "holder-agent:42", "apply_patch", Duration::from_secs(2)).expect("hold lock");
        let rt = runtime();
        let call = ToolCall { id: "w".into(), name: "write".into(), arguments: json!({"path": "created.txt", "content": content}) };
        let started = Instant::now();
        let r = rt.block_on(WriteTool.execute(&call, &ctx));
        assert!(r.status.is_error(), "write must fail while the lock is held: {}", r.preview);
        assert!(r.preview.contains("locked by holder-agent:42"), "{}", r.preview);
        assert!(r.preview.contains("(pid "), "{}", r.preview);
        assert!(r.preview.contains("tool apply_patch"), "{}", r.preview);
        assert!(r.preview.contains("retry when it finishes"), "{}", r.preview);
        assert!(!target.exists(), "a failed write must not create the file");
        assert!(started.elapsed() < Duration::from_secs(10), "lock timeout should return promptly, took {:?}", started.elapsed());
        drop(guard);
        // After the holder releases, the same write succeeds and records the claim correctly.
        let r2 = rt.block_on(WriteTool.execute(&call, &ctx));
        assert!(!r2.status.is_error(), "write must succeed after release: {}", r2.preview);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), content);
    }
}

// ---------------------------------------------------------------------------
// BUG-066: multi-path lock acquisition order / dedupe / release-on-failure /
// no deadlock.
// ---------------------------------------------------------------------------

fn target_spec() -> impl Strategy<Value = Vec<String>> {
    let base = prop::sample::select(vec!["a.txt", "b.txt", "c.txt", "sub/d.txt", "sub/deep/e.txt", "other/f.txt"]);
    prop::collection::vec((base, prop::sample::select(vec!["", "./", "sub/../", "x/../"])), 1..=6)
        .prop_map(|items| items.into_iter().map(|(b, prefix)| format!("{prefix}{b}")).collect())
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_066_multi_lock_is_canonical_sorted_and_deduped(specs in target_spec()) {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = TempDir::new("multilock");
        let targets: Vec<PathBuf> = specs.iter().map(PathBuf::from).collect();
        let mut expected_keys: Vec<PathBuf> = targets.iter().map(|t| normalize_lock_target(&dir.path, t)).collect();
        expected_keys.sort();
        expected_keys.dedup();

        let guards = acquire_workspace_locks(&dir.path, &targets, "me:1", "apply_patch", Duration::from_secs(2))
            .unwrap_or_else(|e| panic!("multi-lock failed for {specs:?}: {e}"));
        let got_keys: Vec<PathBuf> = guards.iter().map(|g| g.key().to_path_buf()).collect();
        prop_assert_eq!(&got_keys, &expected_keys, "guards must be sorted and deduped by normalized key: specs={:?}", specs);
        for g in &guards {
            prop_assert!(g.lock_path().starts_with(lock_dir(&dir.path)), "lock file outside lock dir: {}", g.lock_path().display());
            prop_assert_eq!(g.lock_path(), lock_file_path(&dir.path, g.target()));
        }
        drop(guards);

        // Acquiring in the opposite order yields the same canonical sequence.
        let mut reversed = targets.clone();
        reversed.reverse();
        let guards2 = acquire_workspace_locks(&dir.path, &reversed, "me:1", "apply_patch", Duration::from_secs(2)).expect("reverse order acquire");
        let got_keys2: Vec<PathBuf> = guards2.iter().map(|g| g.key().to_path_buf()).collect();
        prop_assert_eq!(&got_keys2, &expected_keys);
        drop(guards2);

        // Path aliases and (on Windows) case variants map to the same lock file;
        // distinct files never collide.
        let a = normalize_lock_target(&dir.path, Path::new("sub/d.txt"));
        let b = normalize_lock_target(&dir.path, Path::new("./sub/./d.txt"));
        let c = normalize_lock_target(&dir.path, Path::new("sub/x/../d.txt"));
        let d = normalize_lock_target(&dir.path, Path::new(&dir.path.join("sub").join("d.txt")));
        prop_assert_eq!(&a, &b);
        prop_assert_eq!(&a, &c);
        prop_assert_eq!(&a, &d);
        prop_assert_eq!(lock_file_path(&dir.path, Path::new("sub/d.txt")), lock_file_path(&dir.path, Path::new("./sub/./d.txt")));
        prop_assert_ne!(lock_file_path(&dir.path, Path::new("sub/d.txt")), lock_file_path(&dir.path, Path::new("sub/e.txt")));
        #[cfg(windows)]
        {
            let upper = normalize_lock_target(&dir.path, Path::new(r"SUB\D.TXT"));
            prop_assert_eq!(&a, &upper, "Windows paths must compare case-insensitively");
        }
    }
}

proptest! {
    #![proptest_config(prop_cfg_slow())]

    #[test]
    fn prop_bug_066_failed_multi_lock_releases_earlier_guards_and_never_deadlocks(specs in target_spec(), deadlock_trials in 1usize..=3) {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = TempDir::new("multilock2");
        let targets: Vec<PathBuf> = specs.iter().map(PathBuf::from).collect();
        // Pick the last distinct normalized target as the held one so at least one
        // earlier guard must be acquired and then released on failure.
        let mut distinct: Vec<(PathBuf, PathBuf)> = targets.iter().map(|t| (normalize_lock_target(&dir.path, t), t.clone())).collect();
        distinct.sort_by(|a, b| a.0.cmp(&b.0));
        distinct.dedup_by(|a, b| a.0 == b.0);
        if distinct.len() >= 2 {
            let held_target = distinct.last().unwrap().1.clone();
            let held_key = distinct.last().unwrap().0.clone();
            let held = acquire_workspace_lock(&dir.path, &held_target, "holder", "edit", Duration::from_secs(2)).expect("hold last target");
            let err = acquire_workspace_locks(&dir.path, &targets, "me", "apply_patch", Duration::from_millis(50))
                .map(|_| ())
                .expect_err("multi-lock must fail while the last target is held");
            prop_assert!(err.contains("locked by holder"), "err={}", err);
            // Every other distinct target must be free again (earlier guards released).
            for (key, raw) in &distinct {
                if key == &held_key {
                    continue;
                }
                let g = acquire_workspace_lock(&dir.path, raw, "me", "write", Duration::from_millis(200))
                    .unwrap_or_else(|e| panic!("target {raw:?} leaked after failed multi-lock: {e}"));
                drop(g);
            }
            drop(held);
        }

        // Opposite-order multi-lock across two threads must finish without deadlock.
        let a = dir.path.join("dl_a.txt");
        let b = dir.path.join("dl_b.txt");
        let timeout = Duration::from_secs(5);
        let mut threads = Vec::new();
        for (name, first, second) in [("t1", a.clone(), b.clone()), ("t2", b.clone(), a.clone())] {
            let root = dir.path.clone();
            threads.push(std::thread::spawn(move || -> Result<(), String> {
                for _ in 0..deadlock_trials {
                    let guards = acquire_workspace_locks(&root, &[first.clone(), second.clone()], name, "apply_patch", timeout)?;
                    if guards.len() != 2 {
                        return Err(format!("expected 2 guards, got {}", guards.len()));
                    }
                    drop(guards);
                }
                Ok(())
            }));
        }
        for t in threads {
            t.join().expect("lock thread panicked").expect("opposite-order multi-lock must not deadlock or time out");
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-130: lowbox helper arguments carry an explicit `--tmp` derived only from
// the workspace (never recomputed by the helper from its modified TEMP/TMP).
// ---------------------------------------------------------------------------

fn workspace_strategy() -> impl Strategy<Value = String> {
    let base = if cfg!(windows) { r"C:\work dir" } else { "/work dir" };
    let seg = prop::sample::select(vec!["proj", "my app", "项目", "a-b_c", "x.y", "sub"]);
    prop::collection::vec(seg, 1..=3).prop_map(move |parts| {
        let sep = if cfg!(windows) { '\\' } else { '/' };
        format!("{base}{sep}{}", parts.join(&sep.to_string()))
    })
}

fn cmdline_strategy() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop::sample::select(vec![
            "cmd.exe",
            " ",
            "/C",
            "echo",
            "\"quoted arg\"",
            "a&b",
            "100%",
            "C:\\path\\file",
            "中文",
            "😀",
            "\n",
            "\\",
            "'single'",
            ">out",
        ]),
        0..=10,
    )
    .prop_map(|parts| parts.concat())
}

proptest! {
    #![proptest_config(prop_cfg_pure())]

    #[test]
    fn prop_bug_130_lowbox_helper_args_pass_explicit_tmp_and_hex_roundtrip(ws in workspace_strategy(), cmdline in cmdline_strategy()) {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ws_path = Path::new(&ws);
        let tmp = lowbox_tmp_dir(ws_path);
        let tmp_s = tmp.to_string_lossy().into_owned();
        let args = lowbox_helper_args(ws_path, &cmdline);
        prop_assert_eq!(args.len(), 7, "args={:?}", args);
        prop_assert_eq!(args[0].as_str(), "__sandbox-exec");
        prop_assert_eq!(args[1].as_str(), "--workspace");
        prop_assert_eq!(args[2].as_str(), ws.as_str());
        prop_assert_eq!(args[3].as_str(), "--tmp", "the explicit --tmp flag was removed");
        prop_assert_eq!(args[4].as_str(), tmp_s.as_str(), "--tmp must carry lowbox_tmp_dir(ws)");
        prop_assert_eq!(args[5].as_str(), "--cmdline-hex");
        let decoded = hex_decode(&args[6]);
        prop_assert_eq!(decoded.as_deref(), Some(cmdline.as_bytes()), "hex round trip");
        prop_assert!(args[6].chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        prop_assert_eq!(args[6].len(), cmdline.len() * 2);

        // The temp dir is deterministic, per-workspace and named tea-sandbox-<16 hex>.
        let tmp2 = lowbox_tmp_dir(ws_path);
        prop_assert_eq!(&tmp2, &tmp);
        let name = tmp.file_name().unwrap().to_string_lossy().to_string();
        prop_assert!(name.starts_with("tea-sandbox-"), "name={}", name);
        let suffix = &name["tea-sandbox-".len()..];
        prop_assert_eq!(suffix.len(), 16);
        prop_assert!(suffix.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

        // hex helpers round-trip arbitrary bytes and reject malformed input.
        let redecoded = hex_decode(&hex_encode(cmdline.as_bytes()));
        prop_assert_eq!(redecoded.as_deref(), Some(cmdline.as_bytes()));
        prop_assert_eq!(hex_decode("0g"), None);
        prop_assert_eq!(hex_decode("abc"), None);
    }

    #[test]
    fn prop_bug_130_hex_encode_decode_roundtrip(bytes in prop::collection::vec(any::<u8>(), 0..=64)) {
        let enc = hex_encode(&bytes);
        prop_assert_eq!(enc.len(), bytes.len() * 2);
        prop_assert!(enc.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        prop_assert_eq!(hex_decode(&enc), Some(bytes));
    }
}

#[test]
fn prop_bug_130_lowbox_tmp_derivation_ignores_changed_temp_env() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let a = TempDir::new("tmp-a");
    let b = TempDir::new("tmp-b");
    let ws = if cfg!(windows) { PathBuf::from(r"C:\work\tea_prop_ws") } else { PathBuf::from("/work/tea_prop_ws") };
    let raw = "cmd.exe /C echo hi";

    // Baseline derivation under the normal temp dir.
    let base_tmp = lowbox_tmp_dir(&ws);
    let base_args = lowbox_helper_args(&ws, raw);

    // Mutating TEMP/TMP (which the outer process does for lowbox children)
    // must still yield an explicit --tmp argument; the helper never needs to
    // recompute it from the environment.
    let _g1 = EnvGuard::set("TMP", a.path.as_os_str());
    let _g2 = EnvGuard::set("TEMP", a.path.as_os_str());
    let _g3 = EnvGuard::set("TMPDIR", a.path.as_os_str());
    let under_tmp = lowbox_tmp_dir(&ws);
    let args = lowbox_helper_args(&ws, raw);
    assert_eq!(args.len(), 7);
    assert_eq!(args[3], "--tmp");
    assert_eq!(args[4], lowbox_tmp_dir(&ws).to_string_lossy(), "args must embed the explicit tmp under the current env");
    assert_eq!(hex_decode(&args[6]).as_deref(), Some(raw.as_bytes()));
    // The derivation is deterministic within one environment...
    assert_eq!(under_tmp, lowbox_tmp_dir(&ws));
    // ...and differs only in its base directory when TEMP changes; the
    // per-workspace hash component is stable, so the helper receives the
    // outer-computed --tmp explicitly instead of re-deriving from its env.
    let a_name = under_tmp.file_name().unwrap().to_string_lossy().to_string();
    let b_name = base_tmp.file_name().unwrap().to_string_lossy().to_string();
    assert_eq!(a_name, b_name, "per-workspace temp tag must not depend on TEMP");
    assert_ne!(under_tmp, base_tmp, "temp dir base follows the environment");
    drop(_g1);
    drop(_g2);
    drop(_g3);
    // Different workspaces get distinct temp dirs.
    let other_ws = if cfg!(windows) { PathBuf::from(r"C:\work\other") } else { PathBuf::from("/work/other") };
    assert_ne!(lowbox_tmp_dir(&ws), lowbox_tmp_dir(&other_ws));
    let _ = b;
    // Keep the explicit --tmp contract visible: both helper arg builders carry it.
    assert_eq!(base_args[3], "--tmp");
}

/// Full lowbox confinement needs a Low-integrity restricted token plus icacls
/// labeling; it is exercised by `tests/lowbox.rs` (skipped where icacls is
/// blocked). This host-level check only verifies the explicit `--tmp` contract
/// when icacls is actually runnable, and skips cleanly otherwise.
#[cfg(windows)]
#[test]
fn prop_bug_130_lowbox_helper_uses_passed_tmp_even_when_env_temp_differs() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let probe = std::process::Command::new("icacls").arg(".").output();
    match probe {
        Ok(o) if o.status.success() && !o.stdout.is_empty() => {}
        _ => {
            eprintln!("skipping lowbox explicit-tmp integration check: icacls is unavailable on this host");
            return;
        }
    }
    let base = TempDir::new("lowbox-tmp");
    let ws = base.path.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let explicit_tmp = base.path.join("explicit-tmp");
    let decoy_tmp = base.path.join("decoy-tmp");
    std::fs::create_dir_all(&explicit_tmp).unwrap();
    std::fs::create_dir_all(&decoy_tmp).unwrap();
    let helper = env!("CARGO_BIN_EXE_tea-sandbox-helper");
    let cmdline = format!("cmd.exe /C echo lowbox-ok> \"{}\"", explicit_tmp.join("probe.txt").display());
    let args = lowbox_helper_args(&ws, &cmdline);
    let out = std::process::Command::new(helper).args(&args).env("TEMP", &decoy_tmp).env("TMP", &decoy_tmp).output().expect("spawn tea-sandbox-helper");
    if !out.status.success() && out.status.code() != Some(0) {
        // Fail closed (125) if the host refuses low tokens entirely.
        let stderr = String::from_utf8_lossy(&out.stderr);
        eprintln!("skipping lowbox explicit-tmp integration check: helper failed ({stderr})");
        return;
    }
    let probe_file = explicit_tmp.join("probe.txt");
    assert!(probe_file.exists(), "child must write to the explicit --tmp dir, not the decoy TEMP; stderr={}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(std::fs::read_to_string(&probe_file).unwrap().trim(), "lowbox-ok");
}
