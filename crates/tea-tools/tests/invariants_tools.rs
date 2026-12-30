//! Property & regression tests for verified boundary-layer tool invariants:
//! - INV-B-27 (tool half): ToolCtx path resolution / write containment
//! - INV-B-28: edit CRLF/LF preservation and EOL helpers
//! - INV-B-29: apply_patch hunk application laws
//! - INV-B-30: truncate_middle bounds and char-boundary safety
//! - INV-B-31: collapse_carriage_returns removes every CR, keeps line count
//! - INV-B-37: workspace lock key normalization, mutual exclusion, multi-lock
//! - INV-B-38: artifact handle sanitization and content addressing
//!
//! Failure persistence is disabled so no `proptest-regressions/` files are written.

use proptest::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tea_tools::artifact::ArtifactStore;
use tea_tools::edit::{apply_eol, detect_eol, normalize_newlines, Eol};
use tea_tools::lock::{acquire_workspace_lock, acquire_workspace_locks, lock_file_path, normalize_lock_target};
use tea_tools::patch::{apply_hunks, Hunk, PatchLine};
use tea_tools::tool::{ToolCtx, Tool};
use tea_tools::truncate::{collapse_carriage_returns, truncate_middle};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-tools-inv-{tag}-{}-{nanos}-{n}", std::process::id()));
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

// ---- INV-B-27 (tool half) -------------------------------------------------

#[test]
fn inv_b27_toolctx_resolve_and_write_containment() {
    let base = TempDir::new("b27");
    let ws = base.path().join("ws");
    fs::create_dir_all(ws.join("sub")).unwrap();
    let ctx = ToolCtx::new(&ws, ws.join("artifacts"));
    assert_eq!(ctx.resolve("sub/a.txt"), ws.join("sub/a.txt"));
    let abs = base.path().join("outside.txt");
    assert_eq!(ctx.resolve(abs.to_str().unwrap()), abs);
    // Absolute outside, relative traversal, and missing-prefix traversal are rejected.
    assert!(ctx.reject_unsafe_write_path(&abs).is_err());
    assert!(ctx.reject_unsafe_write_path(&ws.join("..").join("outside.txt")).is_err());
    assert!(ctx.reject_unsafe_write_path(&ws.join("missing").join("..").join("..").join("outside.txt")).is_err());
    // In-workspace existing and fresh nested paths are accepted.
    assert!(ctx.reject_unsafe_write_path(&ws.join("sub").join("a.txt")).is_ok());
    assert!(ctx.reject_unsafe_write_path(&ws.join("fresh").join("nested").join("f.txt")).is_ok());
}

// ---- INV-B-28: EOL helpers ------------------------------------------------

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_inv_b28_eol_helpers_roundtrip(
        s in prop::collection::vec(prop_oneof![Just('a'), Just('b'), Just(' '), Just('\n'), Just('\r'), Just('中')], 0..24)
            .prop_map(|v| v.into_iter().collect::<String>()),
    ) {
        // A bare `\r` directly before a CRLF ("\r\r\n") leaves a residual
        // "\r\n" after one normalization pass (documented mixed-EOL caveat).
        prop_assume!(!s.contains("\r\r"));
        let lf = normalize_newlines(&s);
        prop_assert!(!lf.contains("\r\n"));
        // Idempotent normalization.
        prop_assert_eq!(normalize_newlines(&lf), lf.clone());
        // apply_eol then normalize_newlines is the identity on LF text.
        for eol in [Eol::Lf, Eol::Crlf] {
            let encoded = apply_eol(&lf, eol);
            prop_assert_eq!(normalize_newlines(&encoded), lf.clone());
            if eol == Eol::Crlf && lf.contains('\n') && !lf.contains('\r') {
                prop_assert_eq!(detect_eol(&encoded), Eol::Crlf);
            }
        }
        if lf.contains('\n') && !lf.contains('\r') {
            prop_assert_eq!(detect_eol(&apply_eol(&lf, Eol::Lf)), Eol::Lf);
        }
    }
}

/// INV-B-28 at tool level: CRLF file stays CRLF across read -> edit -> edit back,
/// restoring the exact original bytes; LF file stays LF.
#[test]
fn inv_b28_edit_preserves_crlf_and_roundtrips() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let dir = TempDir::new("b28-crlf");
        let path = dir.path().join("file.txt");
        let original = "line1\r\nline2\r\nline3\r\n";
        fs::write(&path, original).unwrap();
        let ctx = ToolCtx::new(dir.path(), dir.path().join("artifacts"));
        let read = tea_protocol::ToolCall { id: "r".into(), name: "read".into(), arguments: serde_json::json!({"path": "file.txt"}) };
        assert!(!tea_tools::read::ReadTool.execute(&read, &ctx).await.status.is_error());
        let e1 = tea_protocol::ToolCall {
            id: "e1".into(),
            name: "edit".into(),
            arguments: serde_json::json!({"path": "file.txt", "old_string": "line2", "new_string": "LINE-TWO\nline2b"}),
        };
        let r1 = tea_tools::edit::EditTool.execute(&e1, &ctx).await;
        assert!(!r1.status.is_error(), "{}", r1.preview);
        assert_eq!(fs::read_to_string(&path).unwrap(), "line1\r\nLINE-TWO\r\nline2b\r\nline3\r\n");
        let e2 = tea_protocol::ToolCall {
            id: "e2".into(),
            name: "edit".into(),
            arguments: serde_json::json!({"path": "file.txt", "old_string": "LINE-TWO\nline2b", "new_string": "line2"}),
        };
        let r2 = tea_tools::edit::EditTool.execute(&e2, &ctx).await;
        assert!(!r2.status.is_error(), "{}", r2.preview);
        assert_eq!(fs::read_to_string(&path).unwrap(), original, "edit(old->new) then edit(new->old) restores exact bytes");
    });
}

// ---- INV-B-29: apply_patch hunk laws --------------------------------------

fn line_vec() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(prop_oneof![Just("a"), Just("b"), Just("c"), Just("d"), Just("")], 1..6).prop_map(|v| {
        // Deduplicate by index so context matching is unambiguous: use distinct labels.
        v.into_iter().enumerate().map(|(i, s)| format!("{s}{i}")).collect()
    })
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// INV-B-29: a hunk replacing lines [start..end) with `added` lines keeps
    /// every untouched line's bytes/EOL, uses the dominant EOL for added lines,
    /// preserves the missing-trailing-newline flag, and round-trips LF vs CRLF.
    #[test]
    fn prop_inv_b29_hunk_replace_law(
        lines in line_vec(),
        start in 0usize..6,
        span in 1usize..3,
        added in prop::collection::vec(prop_oneof![Just("X"), Just("Y"), Just("")], 0..4),
        crlf in any::<bool>(),
        trailing_newline in any::<bool>(),
    ) {
        let start = start % lines.len();
        let end = (start + span).min(lines.len());
        let old_block = &lines[start..end];
        let raw_eol = if crlf { "\r\n" } else { "\n" };
        let mut raw = lines.join(raw_eol);
        if trailing_newline {
            raw.push_str(raw_eol);
        }
        // Added lines use the file's *dominant* EOL (detect_eol): a single
        // line with no trailing newline has no EOL evidence and ties to LF.
        let eol = detect_eol(&raw).as_str();
        let mut hunk_lines: Vec<PatchLine> = Vec::new();
        for l in &lines[..start] {
            hunk_lines.push(PatchLine::Context(l.clone()));
        }
        for l in old_block {
            hunk_lines.push(PatchLine::Remove(l.clone()));
        }
        for a in &added {
            hunk_lines.push(PatchLine::Add((*a).to_string()));
        }
        for l in &lines[end..] {
            hunk_lines.push(PatchLine::Context(l.clone()));
        }
        // Skip the no-op case (apply_hunks rejects hunks that make no change).
        prop_assume!(!(added.len() == old_block.len() && added.iter().zip(old_block).all(|(a, b)| a == b)));
        let out = apply_hunks(&raw, &[Hunk { anchor: None, lines: hunk_lines }]).expect("generated hunk must apply");
        let mut expected_lines: Vec<String> = lines[..start].to_vec();
        expected_lines.extend(added.iter().map(|s| s.to_string()));
        expected_lines.extend_from_slice(&lines[end..]);
        let expected = if expected_lines.is_empty() {
            String::new()
        } else if trailing_newline {
            format!("{}{eol}", expected_lines.join(eol))
        } else {
            expected_lines.join(eol)
        };
        prop_assert_eq!(&out, &expected);

        // Missing trailing newline stays missing / present stays present
        // (unless the final content line is itself empty).
        if expected_lines.last().map(|l| !l.is_empty()).unwrap_or(false) {
            prop_assert_eq!(out.ends_with('\n'), trailing_newline);
        } else {
            prop_assert_eq!(out.ends_with('\n'), expected.ends_with('\n'));
        }
        if eol == "\r\n" && !out.is_empty() {
            // No bare LF may appear in a CRLF file.
            let bytes = out.as_bytes();
            for i in 0..bytes.len() {
                if bytes[i] == b'\n' {
                    prop_assert!(i > 0 && bytes[i - 1] == b'\r');
                }
            }
        }
    }

    /// INV-B-29: a context-only hunk identical to existing lines is rejected as
    /// a no-change hunk; a context hunk over lines that are not there is
    /// rejected as not-found.
    #[test]
    fn prop_inv_b29_noop_and_mismatch_hunks_are_rejected(
        lines in line_vec(),
        missing in "[x-z]{2,6}",
    ) {
        let raw = lines.join("\n") + "\n";
        let noop: Vec<PatchLine> = lines.iter().map(|l| PatchLine::Context(l.clone())).collect();
        prop_assert!(apply_hunks(&raw, &[Hunk { anchor: None, lines: noop }]).is_err(), "no-change hunk must error");
        let mismatch = vec![PatchLine::Context(format!("zz-{missing}")), PatchLine::Add("new".into())];
        prop_assert!(apply_hunks(&raw, &[Hunk { anchor: None, lines: mismatch }]).is_err(), "missing context must error");
    }
}

// ---- INV-B-30 / B-31: truncate_middle & collapse_carriage_returns ---------

fn any_text() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![Just('a'), Just('b'), Just('\n'), Just('\r'), Just(' '), Just('中'), Just('😀'), Just('\t')],
        0..300,
    )
    .prop_map(|v| v.into_iter().collect())
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// INV-B-30: truncate_middle bounds, omitted count, char-boundary safety,
    /// and head/tail never overlap.
    #[test]
    fn prop_inv_b30_truncate_middle_bounds(s in any_text(), max_chars in 0usize..400) {
        let total = s.chars().count();
        let out = truncate_middle(&s, max_chars);
        let expect_trunc = total > max_chars && max_chars >= 32;
        prop_assert_eq!(out.truncated, expect_trunc);
        if !expect_trunc {
            prop_assert_eq!(&out.text, &s);
            prop_assert_eq!(out.omitted_chars, 0);
            prop_assert_eq!(out.omitted_lines, 0);
        } else {
            // Split at the marker.
            let marker_start = out.text.find("\n[... ").expect("marker start");
            let marker_end = out.text[marker_start..].find(" ...]\n").expect("marker end") + marker_start + " ...]\n".len();
            let head = &out.text[..marker_start];
            let tail = &out.text[marker_end..];
            prop_assert!(s.starts_with(head), "head must be a prefix of the input");
            prop_assert!(s.ends_with(tail), "tail must be a suffix of the input");
            let head_chars = head.chars().count();
            let tail_chars = tail.chars().count();
            prop_assert!(head_chars <= max_chars / 3, "head budget");
            prop_assert!(tail_chars <= max_chars - max_chars / 3, "tail budget");
            prop_assert!(head_chars + tail_chars <= total, "head and tail must not overlap");
            prop_assert_eq!(out.omitted_chars, total - head_chars - tail_chars);
            prop_assert_eq!(head_chars + tail_chars + out.omitted_chars, total);
            // Text is valid UTF-8 by construction (String) and the marker is present.
            let needle = format!("{} chars", out.omitted_chars);
            prop_assert!(out.text.contains(&needle));
            // Determinism.
            prop_assert_eq!(truncate_middle(&s, max_chars).text, out.text);
        }
    }

    /// INV-B-31: collapse_carriage_returns removes every '\r', preserves the
    /// newline count and the content after the last CR of each line.
    #[test]
    fn prop_inv_b31_collapse_cr(s in any_text()) {
        let out = collapse_carriage_returns(&s);
        prop_assert!(!out.contains('\r'));
        prop_assert_eq!(out.matches('\n').count(), s.matches('\n').count());
        // Idempotent.
        prop_assert_eq!(collapse_carriage_returns(&out), out.clone());
        // Content after the last CR of each line survives.
        for (orig, got) in s.split('\n').zip(out.split('\n')) {
            let core = orig.strip_suffix('\r').unwrap_or(orig);
            let after_last_cr = core.rsplit('\r').next().unwrap_or("");
            prop_assert_eq!(got, after_last_cr);
        }
    }
}

// ---- INV-B-37: workspace file lock ----------------------------------------

#[test]
fn inv_b37_lock_key_normalization_and_alias_dedup() {
    let base = TempDir::new("b37");
    let ws = base.path().join("ws");
    fs::create_dir_all(ws.join("a")).unwrap();
    let k1 = normalize_lock_target(&ws, &ws.join("a/./b.txt"));
    let k2 = normalize_lock_target(&ws, &ws.join("a/b.txt"));
    let k3 = normalize_lock_target(&ws, &ws.join("a").join("..").join("a").join("b.txt"));
    let k4 = normalize_lock_target(&ws, &PathBuf::from("a/b.txt"));
    assert_eq!(k1, k2, "./ must not change the lock key");
    assert_eq!(k1, k3, ".. must not change the lock key");
    assert_eq!(k1, k4, "relative and absolute spellings must share a key");
    assert_eq!(lock_file_path(&ws, &ws.join("a/b.txt")), lock_file_path(&ws, &ws.join("a/./b.txt")));
    assert_ne!(k1, normalize_lock_target(&ws, &ws.join("a/c.txt")));

    // Multi-lock over aliases deduplicates to one guard.
    let guards = acquire_workspace_locks(&ws, &[ws.join("a/b.txt"), ws.join("a/./b.txt"), ws.join("a/c.txt")], "owner1", "test", Duration::from_secs(2)).unwrap();
    assert_eq!(guards.len(), 2, "alias targets must be deduplicated and locks sorted");
    drop(guards);
}

#[test]
fn inv_b37_mutual_exclusion_across_threads_and_sorted_multilock() {
    let base = TempDir::new("b37-threads");
    let ws = base.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let target = ws.join("shared.txt");
    fs::write(&target, "0").unwrap();
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..4)
            .map(|t| {
                let ws = ws.clone();
                let target = target.clone();
                s.spawn(move || {
                    for i in 0..3 {
                        let _g = acquire_workspace_lock(&ws, &target, &format!("t{t}-{i}"), "test", Duration::from_secs(10)).expect("lock must be acquired");
                        // Read-modify-write under the lock: a lost update would
                        // show up as a final count below 12.
                        let cur: usize = fs::read_to_string(&target).unwrap().trim().parse().unwrap();
                        std::thread::sleep(Duration::from_millis(2));
                        fs::write(&target, (cur + 1).to_string()).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    });
    let final_count: usize = fs::read_to_string(&target).unwrap().trim().parse().unwrap();
    assert_eq!(final_count, 12, "mutual exclusion must prevent lost updates");

    // Two threads lock {a, b} in opposite order: sorted multi-lock must not deadlock.
    let a = ws.join("a.txt");
    let b = ws.join("b.txt");
    let barrier = Arc::new(Barrier::new(2));
    let ok = Arc::new(AtomicUsize::new(0));
    std::thread::scope(|s| {
        for (first, second, tag) in [(&a, &b, "one"), (&b, &a, "two")] {
            let ws = ws.clone();
            let barrier = barrier.clone();
            let ok = ok.clone();
            let first = first.clone();
            let second = second.clone();
            s.spawn(move || {
                barrier.wait();
                if let Ok(guards) = acquire_workspace_locks(&ws, &[first, second], tag, "test", Duration::from_secs(5)) {
                    ok.fetch_add(1, AtomicOrdering::SeqCst);
                    drop(guards);
                }
            });
        }
    });
    assert_eq!(ok.load(AtomicOrdering::SeqCst), 2, "opposite-order multi-lock must not deadlock or time out");
}

// ---- INV-B-38: artifact store ---------------------------------------------

#[test]
fn inv_b38_artifact_handles_sanitized_and_content_addressed() {
    let base = TempDir::new("b38");
    // A file outside the artifact dir that must never be reachable by handle.
    fs::write(base.path().join("secret"), "TOPSECRET").unwrap();
    let store = ArtifactStore::new(base.path().join("artifacts"));
    let h1 = store.save("hello\nworld\n").unwrap();
    let h2 = store.save("hello\nworld\n").unwrap();
    let h3 = store.save("different").unwrap();
    assert_eq!(h1, h2, "identical content is content-addressed to the same handle");
    assert_ne!(h1, h3);
    assert!(h1.starts_with("art_"));
    assert!(h1.chars().skip(4).all(|c| c.is_ascii_hexdigit()));
    assert_eq!(store.load(&h1).unwrap(), "hello\nworld\n");
    assert_eq!(store.load(&h3).unwrap(), "different");
    for bad in ["", "..", "../secret", "a/b", "a\\b", "art_1.2", "art 1", "art_ü", "/etc/passwd", "..\\secret"] {
        assert!(store.load(bad).is_err(), "handle {bad:?} must be rejected");
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() })]

    /// INV-B-38: for arbitrary strings, `save` returns a handle accepted by
    /// `load` that returns exactly the saved content; different content never
    /// aliases (modulo the 64-bit hash truncation).
    #[test]
    fn prop_inv_b38_save_load_roundtrip(content in prop::collection::vec(any::<char>(), 0..128).prop_map(|v| v.into_iter().collect::<String>())) {
        let base = TempDir::new("b38-prop");
        let store = ArtifactStore::new(base.path().join("artifacts"));
        let h = store.save(&content).unwrap();
        prop_assert!(h.chars().skip(4).all(|c| c.is_ascii_hexdigit()));
        prop_assert_eq!(h.len(), 4 + 16);
        prop_assert_eq!(store.load(&h).unwrap(), content);
    }

    /// INV-B-38: arbitrary strings are rejected as handles when they contain
    /// anything outside `[A-Za-z0-9_-]` or are empty.
    #[test]
    fn prop_inv_b38_invalid_handles_never_load(handle in ".*") {
        let base = TempDir::new("b38-handle");
        let store = ArtifactStore::new(base.path().join("artifacts"));
        let valid_chars = !handle.is_empty() && handle.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        let res = store.load(&handle);
        if !valid_chars {
            prop_assert!(res.is_err(), "invalid handle {handle:?} must be rejected");
        }
    }
}
