//! Inline property tests for the private `extract_tar_gz` (BUG-113).
//!
//! The fixed regression `extract_tar_gz_strips_top_dir_and_rejects_traversal` pins one
//! `../escape.txt` entry. These properties generalize: for any generated list of archive
//! entries (safe nested/root paths, `./` prefixes, `..` segments, absolute/UNC/drive-like
//! names, backslash names, directory entries) extraction writes exactly the entries whose
//! path normalizes to a plain relative path, always inside `dest`, and never touches any
//! file outside it; arbitrary bytes never panic.

use super::*;
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path as StdPath;
use std::sync::atomic::{AtomicU64, Ordering};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 24, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-ws-sources-props-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Minimal ustar header + data + padding for one archive entry.
fn tar_entry(name: &str, typeflag: u8, data: &[u8]) -> Vec<u8> {
    let mut h = [0u8; 512];
    let n = name.as_bytes();
    let len = n.len().min(100);
    h[..len].copy_from_slice(&n[..len]);
    h[100..108].copy_from_slice(b"0000644\0");
    h[108..116].copy_from_slice(b"0000000\0");
    h[116..124].copy_from_slice(b"0000000\0");
    let size = format!("{:011o}\0", data.len());
    h[124..136].copy_from_slice(size.as_bytes());
    h[136..148].copy_from_slice(b"00000000000\0");
    h[148..156].copy_from_slice(b"        ");
    h[156] = typeflag;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    let checksum = format!("{:06o}\0 ", sum);
    h[148..156].copy_from_slice(checksum.as_bytes());
    let mut out = Vec::with_capacity(512 + data.len().div_ceil(512) * 512);
    out.extend_from_slice(&h);
    out.extend_from_slice(data);
    let pad = (512 - data.len() % 512) % 512;
    out.extend(std::iter::repeat_n(0u8, pad));
    out
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut gz = Vec::new();
    {
        let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::fast());
        enc.write_all(bytes).unwrap();
        enc.finish().unwrap();
    }
    gz
}

#[derive(Debug, Clone)]
struct Entry {
    name: String,
    is_dir: bool,
    data: Vec<u8>,
}

/// The documented containment rule: strip the leading `<repo>-<branch>/` component, then
/// the remainder must be a non-empty relative path made only of normal components (after
/// trimming leading `./` and trailing `/`).
fn model_rel(full: &str) -> Option<String> {
    let (_, rel) = full.split_once('/')?;
    if rel.is_empty() {
        return None;
    }
    let clean = rel.trim_start_matches("./").trim_end_matches('/');
    if clean.is_empty() {
        return None;
    }
    let p = StdPath::new(clean);
    if p.is_absolute() || !p.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
        return None;
    }
    Some(clean.to_string())
}

fn entry_strategy() -> impl Strategy<Value = Entry> {
    (
        prop::sample::select(vec![
            "nested",
            "root",
            "dot-prefix",
            "dotdot-top",
            "dotdot-inside",
            "dotdot-escape",
            "absolute",
            "double-slash",
            "drive",
            "directory",
            "backslash",
        ]),
        "[a-z0-9]{1,8}",
        prop::collection::vec(any::<u8>(), 0..=24),
    )
        .prop_map(|(shape, word, data)| {
            let name = match shape {
                "nested" => format!("repo-main/src/{word}.txt"),
                "root" => format!("repo-main/{word}.txt"),
                "dot-prefix" => format!("repo-main/./{word}.txt"),
                "dotdot-top" => format!("../{word}.txt"),
                "dotdot-inside" => format!("repo-main/../{word}.txt"),
                "dotdot-escape" => format!("repo-main/../../{word}.txt"),
                "absolute" => format!("/{word}.txt"),
                "double-slash" => format!("repo-main//{word}.txt"),
                "drive" => format!("repo-main/C:/{word}.txt"),
                "directory" => format!("repo-main/dir-{word}/"),
                _ => format!("repo-main\\..\\{word}.txt"),
            };
            Entry { name, is_dir: shape == "directory", data }
        })
}

fn collect_files(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            out.push(rel);
        }
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-113: extraction writes exactly the safe entries inside `dest` (never a file
    /// outside it), skips traversal/absolute/backslash entries, and returns the number of
    /// regular files written.
    #[test]
    fn prop_bug_113_extract_tar_gz_never_escapes_destination(entries in prop::collection::vec(entry_strategy(), 0..=6)) {
        let mut tar = Vec::new();
        let mut expected_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut expected_dirs: BTreeSet<String> = BTreeSet::new();
        let mut expected_count = 0usize;
        for e in &entries {
            tar.extend(tar_entry(&e.name, if e.is_dir { b'5' } else { b'0' }, if e.is_dir { &[] } else { &e.data }));
            if let Some(clean) = model_rel(&e.name) {
                if e.is_dir {
                    expected_dirs.insert(clean);
                } else {
                    expected_count += 1;
                    expected_files.insert(clean, e.data.clone());
                }
            }
        }
        tar.extend(vec![0u8; 1024]);
        let gz = gzip(&tar);

        let d = TempDir::new("extract");
        let parent = d.path();
        let dest = parent.join("out");
        // Sentinels next to the destination that a traversal entry tries to reach.
        std::fs::write(parent.join("sentinel.txt"), "keep").unwrap();
        std::fs::write(parent.join("outside.txt"), "outside").unwrap();

        let written = extract_tar_gz(&gz, &dest).expect("a valid gzip tar archive must extract");
        prop_assert_eq!(written, expected_count, "entries {:?}", entries.iter().map(|e| (&e.name, e.is_dir)).collect::<Vec<_>>());

        for (rel, data) in &expected_files {
            let path = dest.join(rel);
            prop_assert_eq!(std::fs::read(&path).unwrap_or_else(|e| panic!("expected file {rel} ({path:?}): {e}")), data.clone(), "rel {}", rel);
        }
        for dir in &expected_dirs {
            prop_assert!(dest.join(dir).is_dir(), "directory entry {} missing", dir);
        }
        let mut actual_files = Vec::new();
        collect_files(&dest, &dest, &mut actual_files);
        actual_files.sort();
        let mut want_files: Vec<String> = expected_files.keys().cloned().collect();
        want_files.sort();
        prop_assert_eq!(actual_files, want_files, "no unexpected files inside dest for {:?}", entries.iter().map(|e| &e.name).collect::<Vec<_>>());

        // Nothing outside dest was created, modified or removed.
        let mut top: Vec<String> = std::fs::read_dir(parent).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
        top.sort();
        prop_assert_eq!(top, vec!["out".to_string(), "outside.txt".to_string(), "sentinel.txt".to_string()]);
        prop_assert_eq!(std::fs::read_to_string(parent.join("sentinel.txt")).unwrap(), "keep");
        prop_assert_eq!(std::fs::read_to_string(parent.join("outside.txt")).unwrap(), "outside");
        for rel in expected_files.keys() {
            prop_assert!(StdPath::new(rel).components().all(|c| matches!(c, std::path::Component::Normal(_))), "unsafe rel {}", rel);
        }
    }

    /// BUG-113: arbitrary byte input is either cleanly rejected (gzip/truncated) or
    /// extracted inside dest — never panics and never writes outside dest.
    #[test]
    fn prop_bug_113_extract_tar_gz_arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..=400)) {
        let d = TempDir::new("junk");
        let dest = d.path().join("out");
        let _ = extract_tar_gz(&bytes, &dest);
        // Only `out` (and its contents) may exist under the temp root.
        let names: Vec<String> = std::fs::read_dir(d.path()).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
        prop_assert!(names.iter().all(|n| n == "out"), "unexpected entries: {:?}", names);
    }

    /// BUG-113: a tar archive whose header declares more data than the buffer holds is
    /// rejected with a clean "truncated" error instead of writing a partial file.
    #[test]
    fn prop_bug_113_truncated_tar_archive_errors(word in "[a-z0-9]{1,8}", declared in 600usize..=5000) {
        let mut tar = tar_entry(&format!("repo-main/{word}.txt"), b'0', b"");
        // Patch the size field of the (0-byte) header to a larger declared length and fix checksum.
        let size = format!("{:011o}\0", declared);
        tar[124..136].copy_from_slice(size.as_bytes());
        tar[148..156].copy_from_slice(b"        ");
        let sum: u32 = tar[..512].iter().map(|&b| u32::from(b)).sum();
        let checksum = format!("{:06o}\0 ", sum);
        tar[148..156].copy_from_slice(checksum.as_bytes());
        let gz = gzip(&tar);
        let d = TempDir::new("trunc");
        let dest = d.path().join("out");
        let err = extract_tar_gz(&gz, &dest).expect_err("declared size beyond archive end must be rejected");
        prop_assert!(err.contains("truncated"), "{}", err);
        let partial = dest.join(format!("{word}.txt"));
        prop_assert!(!partial.exists(), "no partial file may be written for a truncated entry");
    }
}
