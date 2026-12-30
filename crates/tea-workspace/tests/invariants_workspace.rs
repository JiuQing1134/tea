//! Property & regression tests for verified workspace-layer invariants:
//! - INV-B-41: session-id validation and safe deletion; plugin/skill identifier validation
//!
//! Failure persistence is disabled so no `proptest-regressions/` files are written.

use proptest::prelude::*;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_workspace::is_valid_name;
use tea_workspace::sessions::{delete_session_in, validate_session_id};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-workspace-inv-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn session_id_contract(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && !s.starts_with('.')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// INV-B-41: `validate_session_id` accepts exactly the single-safe-component
    /// contract; accepted ids are never `.`/`..`, never contain path separators
    /// or NUL, and always parse to one `Normal` path component.
    #[test]
    fn prop_inv_b41_validate_session_id_contract(s in ".*") {
        let ok = validate_session_id(&s).is_ok();
        prop_assert_eq!(ok, session_id_contract(&s), "id={:?}", s);
        if ok {
            let p = Path::new(&s);
            prop_assert_eq!(p.components().count(), 1, "id={:?}", s);
            prop_assert!(matches!(p.components().next(), Some(Component::Normal(_))));
            prop_assert!(!s.contains('/') && !s.contains('\\') && !s.contains('\0'));
            prop_assert_ne!(s.as_str(), ".");
            prop_assert_ne!(s.as_str(), "..");
        }
    }

    /// INV-B-41: `is_valid_name` accepts exactly `[a-z0-9][a-z0-9_-]*` up to 64
    /// bytes; accepted names are safe single path components.
    #[test]
    fn prop_inv_b41_is_valid_name_contract(s in ".*") {
        let ok = is_valid_name(&s);
        let bytes = s.as_bytes();
        let expected = !bytes.is_empty()
            && bytes.len() <= 64
            && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
            && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-');
        prop_assert_eq!(ok, expected, "name={:?}", s);
        if ok {
            prop_assert_eq!(Path::new(&s).components().count(), 1);
            prop_assert!(matches!(Path::new(&s).components().next(), Some(Component::Normal(_))));
            prop_assert!(!s.contains('.') && !s.contains('/') && !s.contains('\\'));
        }
    }
}

#[test]
fn inv_b41_known_bad_and_good_session_ids() {
    for good in ["ses_abc", "ses-1.2", "A", "0", "a.b_c-d", &"x".repeat(255)] {
        assert!(validate_session_id(good).is_ok(), "{good:?}");
    }
    for bad in ["", ".", "..", ".hidden", "../x", "a/b", "a\\b", "a b", "a:b", "é", "a\0b", &"x".repeat(256)] {
        assert!(validate_session_id(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn inv_b41_delete_session_refuses_traversal_and_symlink_and_deletes_real_dir() {
    let base = TempDir::new("b41-del");
    let new_root = base.path().join("sessions");
    let legacy_root = base.path().join("legacy");
    fs::create_dir_all(&new_root).unwrap();
    fs::create_dir_all(&legacy_root).unwrap();
    // A sentinel directory next to the sessions root that traversal must not reach.
    let outside = base.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("precious.txt"), "precious").unwrap();
    // A real session directory.
    let real = new_root.join("ses_ok");
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join("events.jsonl"), "{}\n").unwrap();

    for bad in ["../outside", "a/b", "..", ".hidden", "", "ses_ok/../outside"] {
        let err = delete_session_in(&new_root, &legacy_root, bad).unwrap_err();
        assert!(err.contains("invalid session id"), "{bad:?}: {err}");
    }
    assert!(outside.join("precious.txt").is_file(), "traversal must not delete outside the root");
    assert!(real.join("events.jsonl").is_file());

    // Symlinked entry is refused and the target survives (when the host allows
    // creating symlinks).
    let link = new_root.join("ses_link");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(outside.as_path(), link.as_path()).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_dir(outside.as_path(), link.as_path()).is_ok();
    #[cfg(not(any(unix, windows)))]
    let linked = false;
    if linked {
        let err = delete_session_in(&new_root, &legacy_root, "ses_link").unwrap_err();
        assert!(err.contains("symlink"), "{err}");
        assert!(outside.join("precious.txt").is_file(), "symlink target must survive deletion");
    }

    // A real session directory is removed.
    let deleted = delete_session_in(&new_root, &legacy_root, "ses_ok").unwrap();
    assert_eq!(deleted, real);
    assert!(!real.exists());
    // Deleting again reports not found.
    assert!(delete_session_in(&new_root, &legacy_root, "ses_ok").is_err());
}
