//! Cross-process workspace file locks for file-writing tools.
//!
//! Every mutating tool (`write`, `edit`, `apply_patch`, `office_create`,
//! `office_edit`, `revert`) acquires an advisory lock on each target path
//! *before* reading the current content/fingerprint and holds it until after
//! the write and ledger update, closing the read-modify-write race window
//! between concurrent Tea sessions/processes editing the same workspace.
//!
//! Design:
//! - Lock files live in `<workspace_root>/.tea/locks/<hash>.lock`, where
//!   `<hash>` is the first 24 hex chars of SHA-256 over the normalized absolute
//!   target path (lowercased on Windows). The lock directory is keyed by the
//!   workspace root even for FullAccess targets outside the workspace.
//! - Cross-process exclusion is an OS file lock via `fs2`
//!   (`try_lock_exclusive`). The OS releases it automatically when a process
//!   exits or crashes, so lock files may stay behind without becoming stale.
//! - Same-process exclusion uses a process-global table of claimed normalized
//!   paths (mutex + condvar) so two threads in one process never depend on
//!   platform-specific same-process file-lock semantics.
//! - Multi-path acquisitions (`acquire_workspace_locks`, used by
//!   `apply_patch`) sort and dedupe normalized paths before locking, so two
//!   callers with overlapping target sets always lock in the same order and
//!   cannot deadlock.
//! - While held, the lock file carries JSON metadata (`owner`, `pid`, `tool`,
//!   `path`, `acquired_ms`) used to produce a diagnostic timeout error. Lock
//!   files are never deleted on drop (avoids unlink races with waiters).

use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default lock wait timeout when `TEA_FILE_LOCK_TIMEOUT_MS` is unset.
pub const DEFAULT_LOCK_TIMEOUT_MS: u64 = 3000;
/// Upper bound for `TEA_FILE_LOCK_TIMEOUT_MS` (and the default timeout).
pub const MAX_LOCK_TIMEOUT_MS: u64 = 60_000;
/// How often the cross-process lock is retried while waiting.
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Metadata written into a held lock file for diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockMetadata {
    pub owner: String,
    pub pid: u32,
    pub tool: String,
    pub path: String,
    pub acquired_ms: u64,
}

impl Default for LockMetadata {
    fn default() -> Self {
        Self { owner: String::new(), pid: 0, tool: String::new(), path: String::new(), acquired_ms: 0 }
    }
}

/// RAII guard for a locked workspace target. Dropping it releases both the
/// in-process claim and the OS file lock (the lock file itself is kept).
pub struct FileLockGuard {
    file: File,
    key: PathBuf,
    target: PathBuf,
    lock_path: PathBuf,
}

impl FileLockGuard {
    /// Normalized absolute path this guard locks.
    pub fn key(&self) -> &Path {
        &self.key
    }

    /// Path of the lock file under `<workspace_root>/.tea/locks/`.
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    /// Target path as requested by the caller.
    pub fn target(&self) -> &Path {
        &self.target
    }
}

impl std::fmt::Debug for FileLockGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileLockGuard").field("target", &self.target).field("lock_path", &self.lock_path).finish()
    }
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        // Release the OS lock first, then the in-process claim, then wake
        // any same-process waiters.
        let _ = fs2::FileExt::unlock(&self.file);
        release_in_process(&self.key);
    }
}

struct ProcessLockTable {
    claimed: Mutex<HashSet<PathBuf>>,
    cv: Condvar,
}

static PROCESS_LOCKS: OnceLock<ProcessLockTable> = OnceLock::new();

fn process_lock_table() -> &'static ProcessLockTable {
    PROCESS_LOCKS.get_or_init(|| ProcessLockTable { claimed: Mutex::new(HashSet::new()), cv: Condvar::new() })
}

/// Claim `key` for this process, waiting on the condvar until `deadline`.
/// Returns false on timeout. Only one thread per process can hold `key`.
fn claim_in_process(key: &Path, deadline: Instant) -> bool {
    let table = process_lock_table();
    let mut claimed = table.claimed.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if claimed.insert(key.to_path_buf()) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let wait = deadline.saturating_duration_since(now);
        let (guard, _) = table.cv.wait_timeout(claimed, wait).unwrap_or_else(|e| e.into_inner());
        claimed = guard;
    }
}

fn release_in_process(key: &Path) {
    let table = process_lock_table();
    let mut claimed = table.claimed.lock().unwrap_or_else(|e| e.into_inner());
    claimed.remove(key);
    table.cv.notify_all();
}

/// Default lock timeout from `TEA_FILE_LOCK_TIMEOUT_MS` (milliseconds),
/// defaulting to 3000 ms and clamped to `0..=60000`.
pub fn default_lock_timeout() -> Duration {
    let ms = std::env::var("TEA_FILE_LOCK_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_LOCK_TIMEOUT_MS)
        .min(MAX_LOCK_TIMEOUT_MS);
    Duration::from_millis(ms)
}

/// Lock directory for a workspace: `<workspace_root>/.tea/locks`.
pub fn lock_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".tea").join("locks")
}

/// Normalize a lock target to a stable absolute key: relative paths are joined
/// onto `workspace_root`, `.`/`..` segments are resolved lexically, the
/// deepest existing ancestor is canonicalized (so symlinked roots and Windows
/// verbatim prefixes agree for existing and not-yet-created files), and the
/// result is lowercased on Windows.
pub fn normalize_lock_target(workspace_root: &Path, target: &Path) -> PathBuf {
    let absolute = if target.is_absolute() {
        target.to_path_buf()
    } else {
        let root = if workspace_root.is_absolute() {
            workspace_root.to_path_buf()
        } else {
            std::env::current_dir().map(|cwd| cwd.join(workspace_root)).unwrap_or_else(|_| workspace_root.to_path_buf())
        };
        root.join(target)
    };
    let lexical = lexical_normalize(&absolute);

    // Canonicalize the deepest existing ancestor, then re-append the missing
    // tail. This keeps existing and not-yet-existing targets on one key.
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = lexical.clone();
    let mut base: Option<PathBuf> = None;
    loop {
        if let Ok(canon) = std::fs::canonicalize(&cursor) {
            base = Some(strip_verbatim_prefix(canon));
            break;
        }
        match (cursor.file_name(), cursor.parent()) {
            (Some(name), Some(parent)) => {
                suffix.push(name.to_os_string());
                cursor = parent.to_path_buf();
            }
            _ => break,
        }
    }
    let mut normalized = base.unwrap_or(lexical);
    for name in suffix.into_iter().rev() {
        normalized.push(name);
    }
    lowercase_for_lock(normalized)
}

/// Lexical `.`/`..` normalization that never pops past a root/prefix.
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if out.has_root() {
                    if out.file_name().is_some() {
                        out.pop();
                    }
                } else if out.file_name().is_some_and(|name| name != OsStr::new("..")) {
                    out.pop();
                } else {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest.to_string());
    }
    path
}

#[cfg(not(windows))]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

#[cfg(windows)]
fn lowercase_for_lock(path: PathBuf) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

#[cfg(not(windows))]
fn lowercase_for_lock(path: PathBuf) -> PathBuf {
    path
}

/// Lock file name for a normalized key: `<sha256(key)[..24]>.lock`.
fn lock_file_name(normalized: &Path) -> String {
    let mut hasher = sha2::Sha256::new();
    sha2::Digest::update(&mut hasher, normalized.to_string_lossy().as_bytes());
    let digest = sha2::Digest::finalize(hasher);
    let hex: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("{hex}.lock")
}

/// Path of the lock file guarding `target` in `workspace_root`.
pub fn lock_file_path(workspace_root: &Path, target: &Path) -> PathBuf {
    lock_dir(workspace_root).join(lock_file_name(&normalize_lock_target(workspace_root, target)))
}

/// Acquire the workspace file lock for `target`.
///
/// Blocks (polling the OS lock and waiting on the in-process claim) up to
/// `timeout` for another writer to finish. Returns a clear error naming the
/// current holder when the timeout expires.
pub fn acquire_workspace_lock(workspace_root: &Path, target: &Path, owner: &str, tool: &str, timeout: Duration) -> Result<FileLockGuard, String> {
    let key = normalize_lock_target(workspace_root, target);
    acquire_normalized(workspace_root, &key, target, owner, tool, timeout)
}

/// Acquire workspace file locks for several targets at once (e.g. one
/// `apply_patch` touching multiple files).
///
/// Targets are normalized, sorted and deduped before locking, so two callers
/// locking overlapping sets in different orders never deadlock. If any lock
/// fails/times out, all guards already acquired are released before returning
/// the error.
pub fn acquire_workspace_locks(
    workspace_root: &Path,
    targets: &[PathBuf],
    owner: &str,
    tool: &str,
    timeout: Duration,
) -> Result<Vec<FileLockGuard>, String> {
    let mut keys: Vec<(PathBuf, PathBuf)> = targets.iter().map(|t| (normalize_lock_target(workspace_root, t), t.clone())).collect();
    keys.sort_by(|a, b| a.0.cmp(&b.0));
    keys.dedup_by(|a, b| a.0 == b.0);
    let mut guards = Vec::with_capacity(keys.len());
    for (key, target) in keys {
        // `guards` is dropped on error, releasing the earlier locks.
        guards.push(acquire_normalized(workspace_root, &key, &target, owner, tool, timeout)?);
    }
    Ok(guards)
}

fn deadline_from(timeout: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(timeout).unwrap_or_else(|| now + Duration::from_secs(86_400))
}

fn acquire_normalized(workspace_root: &Path, key: &Path, target: &Path, owner: &str, tool: &str, timeout: Duration) -> Result<FileLockGuard, String> {
    let lock_dir = lock_dir(workspace_root);
    let _ = std::fs::create_dir_all(&lock_dir);
    let lock_path = lock_dir.join(lock_file_name(key));
    let deadline = deadline_from(timeout);

    // 1. Same-process claim (covers threads that share one runtime/process).
    if !claim_in_process(key, deadline) {
        let meta = read_lock_metadata(&lock_path);
        return Err(locked_message(target, meta.as_ref()));
    }

    // 2. Cross-process OS file lock. Any failure below must release the
    //    in-process claim taken above.
    let mut file = match std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&lock_path) {
        Ok(f) => f,
        Err(e) => {
            release_in_process(key);
            return Err(format!("failed to open file lock `{}`: {e}", lock_path.display()));
        }
    };
    match try_lock_until(&file, deadline) {
        Ok(true) => {}
        Ok(false) => {
            release_in_process(key);
            let meta = read_lock_metadata(&lock_path);
            return Err(locked_message(target, meta.as_ref()));
        }
        Err(e) => {
            release_in_process(key);
            return Err(format!("failed to lock `{}`: {e}", lock_path.display()));
        }
    }

    // 3. Record holder metadata for diagnostics (best effort). It goes into
    //    the lock file itself and, because Windows' mandatory byte-range lock
    //    prevents other handles from reading a locked file, into an unlocked
    //    `<hash>.lock.meta` mirror that waiters can always read.
    let meta = LockMetadata {
        owner: owner.to_string(),
        pid: std::process::id(),
        tool: tool.to_string(),
        path: key.to_string_lossy().into_owned(),
        acquired_ms: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
    };
    let _ = write_lock_metadata(&mut file, &meta);
    write_meta_mirror(&lock_path, &meta);
    Ok(FileLockGuard { file, key: key.to_path_buf(), target: target.to_path_buf(), lock_path })
}

/// Retry `try_lock_exclusive` until `deadline`. `Ok(false)` means timed out.
fn try_lock_until(file: &File, deadline: Instant) -> std::io::Result<bool> {
    let contended_code = fs2::lock_contended_error().raw_os_error();
    loop {
        match fs2::FileExt::try_lock_exclusive(file) {
            Ok(()) => return Ok(true),
            Err(e) if is_lock_contention(&e, contended_code) => {
                let now = Instant::now();
                if now >= deadline {
                    return Ok(false);
                }
                std::thread::sleep((deadline - now).min(LOCK_POLL_INTERVAL));
            }
            Err(e) => return Err(e),
        }
    }
}

fn is_lock_contention(e: &std::io::Error, contended_code: Option<i32>) -> bool {
    if e.kind() == std::io::ErrorKind::WouldBlock {
        return true;
    }
    match (e.raw_os_error(), contended_code) {
        (Some(code), Some(contended)) => code == contended,
        // ERROR_LOCK_VIOLATION (Windows), EAGAIN/EWOULDBLOCK (Unix).
        (Some(code), None) => code == 33 || code == 11 || code == 35,
        _ => false,
    }
}

fn write_lock_metadata(file: &mut File, meta: &LockMetadata) -> std::io::Result<()> {
    let body = serde_json::to_vec(meta).map_err(std::io::Error::other)?;
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&body)?;
    file.flush()
}

/// Unlocked metadata mirror next to a lock file (`<hash>.lock.meta`).
fn meta_mirror_path(lock_path: &Path) -> PathBuf {
    lock_path.with_extension("lock.meta")
}

/// Best-effort publish of the metadata mirror (atomic replace; ignored on
/// failure since it is diagnostic only).
fn write_meta_mirror(lock_path: &Path, meta: &LockMetadata) {
    let Ok(body) = serde_json::to_vec(meta) else {
        return;
    };
    let path = meta_mirror_path(lock_path);
    let tmp = path.with_extension(format!("meta.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, &body).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Best-effort read of the current holder metadata. Tries the lock file first
/// and falls back to the metadata mirror (on Windows another handle cannot
/// read the lock file while it is locked).
fn read_lock_metadata(lock_path: &Path) -> Option<LockMetadata> {
    read_meta_file(lock_path).or_else(|| read_meta_file(&meta_mirror_path(lock_path)))
}

fn read_meta_file(path: &Path) -> Option<LockMetadata> {
    let mut body = String::new();
    File::open(path).ok()?.read_to_string(&mut body).ok()?;
    if body.trim().is_empty() {
        return None;
    }
    serde_json::from_str(&body).ok()
}

fn locked_message(target: &Path, meta: Option<&LockMetadata>) -> String {
    match meta {
        Some(m) if !m.owner.is_empty() => format!(
            "file `{}` is locked by {} (pid {}, tool {}); another writer is editing it — retry when it finishes",
            target.display(),
            m.owner,
            m.pid,
            m.tool
        ),
        _ => format!(
            "file `{}` is locked by another writer (pid unknown, tool unknown); another writer is editing it — retry when it finishes",
            target.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_lock_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn second_acquire_times_out_naming_owner_and_succeeds_after_drop() {
        let root = tmp("contend");
        let target = root.join("file.txt");
        let guard = acquire_workspace_lock(&root, &target, "owner-A", "write", Duration::from_secs(2)).unwrap();

        let (root2, target2) = (root.clone(), target.clone());
        let err = std::thread::spawn(move || {
            acquire_workspace_lock(&root2, &target2, "owner-B", "edit", Duration::from_millis(80)).map(|_| ()).expect_err("second acquire must time out")
        })
        .join()
        .unwrap();
        assert!(err.contains("locked by owner-A"), "{err}");
        assert!(err.contains("pid"), "{err}");
        assert!(err.contains("tool write"), "{err}");
        assert!(err.contains("retry when it finishes"), "{err}");
        drop(guard);

        // After the first guard is dropped the lock can be acquired again.
        let guard2 = acquire_workspace_lock(&root, &target, "owner-B", "edit", Duration::from_millis(500)).unwrap();
        drop(guard2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn waiter_succeeds_once_first_guard_is_dropped() {
        let root = tmp("handoff");
        let target = root.join("file.txt");
        let guard = acquire_workspace_lock(&root, &target, "owner-A", "write", Duration::from_secs(2)).unwrap();
        let (root2, target2) = (root.clone(), target.clone());
        let waiter = std::thread::spawn(move || {
            let started = Instant::now();
            let g = acquire_workspace_lock(&root2, &target2, "owner-B", "edit", Duration::from_secs(5)).expect("waiter should acquire after drop");
            (g, started.elapsed())
        });
        std::thread::sleep(Duration::from_millis(80));
        drop(guard);
        let (g, elapsed) = waiter.join().unwrap();
        assert!(elapsed >= Duration::from_millis(50), "waiter should have blocked while the first guard was held: {elapsed:?}");
        drop(g);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn lock_file_created_under_workspace_locks_dir_with_metadata() {
        let root = tmp("files");
        let target = root.join("sub").join("doc.txt");
        let guard = acquire_workspace_lock(&root, &target, "owner-meta", "apply_patch", Duration::from_secs(1)).unwrap();
        let expected_dir = root.join(".tea").join("locks");
        assert!(expected_dir.is_dir(), "lock dir must exist: {}", expected_dir.display());
        assert!(guard.lock_path().starts_with(&expected_dir), "{}", guard.lock_path().display());
        assert_eq!(guard.lock_path().extension().and_then(|e| e.to_str()), Some("lock"));
        let stem = guard.lock_path().file_stem().and_then(|s| s.to_str()).unwrap();
        assert_eq!(stem.len(), 24, "lock name should use 24 hex chars of sha256: {stem}");
        assert!(guard.lock_path().exists(), "lock file must exist");
        let meta = read_lock_metadata(guard.lock_path()).expect("holder metadata must be readable while locked");
        assert_eq!(meta.owner, "owner-meta");
        assert_eq!(meta.pid, std::process::id());
        assert_eq!(meta.tool, "apply_patch");
        assert!(meta.acquired_ms > 0);
        let lock_path = guard.lock_path().to_path_buf();
        assert_eq!(lock_file_path(&root, &target), lock_path);
        drop(guard);
        // Lock files are intentionally left behind after unlock and carry the
        // last holder's metadata JSON.
        assert!(lock_path.exists(), "lock files must not be deleted on drop");
        let body = std::fs::read_to_string(&lock_path).unwrap();
        let meta: LockMetadata = serde_json::from_str(&body).expect("lock file holds metadata JSON");
        assert_eq!(meta.owner, "owner-meta");
        assert_eq!(meta.pid, std::process::id());
        assert_eq!(meta.tool, "apply_patch");
        assert!(meta.acquired_ms > 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn normalized_paths_map_to_the_same_lock() {
        let root = tmp("norm");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("file.txt"), "x").unwrap();

        let a = normalize_lock_target(&root, Path::new("sub/file.txt"));
        let b = normalize_lock_target(&root, Path::new("./sub/./file.txt"));
        let c = normalize_lock_target(&root, &root.join("sub").join("..").join("sub").join("file.txt"));
        let d = normalize_lock_target(&root, &root.join("sub").join("file.txt"));
        assert_eq!(a, b);
        assert_eq!(a, c);
        assert_eq!(a, d);
        assert_eq!(lock_file_path(&root, Path::new("sub/file.txt")), lock_file_path(&root, Path::new("./sub/./file.txt")));

        #[cfg(windows)]
        {
            let e = normalize_lock_target(&root, Path::new(r"SUB\FILE.TXT"));
            assert_eq!(a, e, "Windows paths compare case-insensitively with either separator");
            assert_eq!(lock_file_path(&root, Path::new(r"sub\file.txt")), lock_file_path(&root, Path::new("sub/file.txt")));
        }

        // A sibling path must not collide with the target's lock.
        let other = lock_file_path(&root, Path::new("sub/other.txt"));
        assert_ne!(other, lock_file_path(&root, Path::new("sub/file.txt")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn multi_lock_opposite_orders_do_not_deadlock() {
        let root = tmp("multi");
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        let timeout = Duration::from_secs(3);
        for _ in 0..5 {
            let mut threads = Vec::new();
            for (name, first, second) in [("t1", a.clone(), b.clone()), ("t2", b.clone(), a.clone())] {
                let root = root.clone();
                threads.push(std::thread::spawn(move || {
                    for _ in 0..8 {
                        let guards = acquire_workspace_locks(&root, &[first.clone(), second.clone()], name, "apply_patch", timeout)
                            .unwrap_or_else(|e| panic!("{name} failed: {e}"));
                        assert_eq!(guards.len(), 2);
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }));
            }
            for t in threads {
                t.join().unwrap();
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn multi_lock_dedupes_and_releases_earlier_guards_on_failure() {
        let root = tmp("multifail");
        let a = root.join("a.txt");
        let b = root.join("b.txt");

        let guards = acquire_workspace_locks(&root, &[a.clone(), a.clone(), a.join(".")], "owner", "apply_patch", Duration::from_secs(1)).unwrap();
        assert_eq!(guards.len(), 1, "duplicate normalized targets must be deduped");
        drop(guards);

        // Hold `b`, then try to lock [a, b]: the acquire must fail and release `a`.
        let held = acquire_workspace_lock(&root, &b, "holder", "edit", Duration::from_secs(1)).unwrap();
        let err = acquire_workspace_locks(&root, &[a.clone(), b.clone()], "owner", "apply_patch", Duration::from_millis(60))
            .map(|_| ())
            .expect_err("b is held by another writer");
        assert!(err.contains("locked by holder"), "{err}");
        let a_guard = acquire_workspace_lock(&root, &a, "owner", "write", Duration::from_millis(200)).expect("a must have been released after the failed multi-lock");
        drop(a_guard);
        drop(held);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn os_lock_contention_times_out_with_holder_metadata() {
        let root = tmp("oslock");
        let target = root.join("doc.txt");
        // Simulate another process holding the OS lock directly (bypassing the
        // in-process table) and having written its metadata.
        let lock_path = lock_file_path(&root, &target);
        std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
        let mut holder = std::fs::OpenOptions::new().create(true).read(true).write(true).open(&lock_path).unwrap();
        fs2::FileExt::lock_exclusive(&holder).unwrap();
        let meta = LockMetadata {
            owner: "other-proc:abc".into(),
            pid: 424242,
            tool: "edit".into(),
            path: target.to_string_lossy().into_owned(),
            acquired_ms: 1,
        };
        holder.write_all(&serde_json::to_vec(&meta).unwrap()).unwrap();
        holder.flush().unwrap();
        write_meta_mirror(&lock_path, &meta);

        let err = acquire_workspace_lock(&root, &target, "me:1", "write", Duration::from_millis(80)).map(|_| ()).expect_err("must time out");
        assert!(err.contains("locked by other-proc:abc"), "expected holder metadata in error: {err}");
        assert!(err.contains("(pid 424242, tool edit)"), "{err}");
        assert!(err.contains("retry when it finishes"), "{err}");

        fs2::FileExt::unlock(&holder).unwrap();
        drop(holder);
        // The failed attempt must have released the in-process claim.
        let guard = acquire_workspace_lock(&root, &target, "me:1", "write", Duration::from_millis(500)).expect("succeeds after the OS lock is released");
        drop(guard);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn default_lock_timeout_is_clamped() {
        assert!(default_lock_timeout() <= Duration::from_millis(MAX_LOCK_TIMEOUT_MS));
        assert!(default_lock_timeout() >= Duration::ZERO);
    }
}
