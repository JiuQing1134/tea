//! Property & regression tests for verified boundary-layer host invariants:
//! - INV-B-42: desktop `fsops` read path limits, truncation at UTF-8 boundary,
//!   `resolve_under` lexical rules
//! - INV-B-46: provider credentials never leave the host in public views or argv;
//!   base URL validation
//!
//! Failure persistence is disabled so no `proptest-regressions/` files are written.

use proptest::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_host::fsops::{list_dir, normalize_rel, read_text, resolve_under, write_text, MAX_LIST_ENTRIES, MAX_READ_BYTES, MAX_WRITE_BYTES};
use tea_host::providers::{validate_base_url, ProviderProfile};
use tea_host::sidecar::{build_rpc_args, RpcStartOptions};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-host-inv-{tag}-{}-{nanos}-{n}", std::process::id()));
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

// ---- INV-B-42: fsops ------------------------------------------------------

#[test]
fn inv_b42_resolve_under_rejects_escapes_and_accepts_nested_relative_paths() {
    let base = TempDir::new("b42-resolve");
    let root = base.path().join("root");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "x").unwrap();
    for bad in [
        "/etc/passwd",
        "\\Windows\\System32",
        "C:/Windows/win.ini",
        "C:\\Windows\\win.ini",
        "\\\\server\\share\\x",
        "../outside.txt",
        "a/../../outside.txt",
        "a/../b.txt",
        "./../x",
    ] {
        assert!(resolve_under(&root, bad).is_err(), "{bad:?} must be rejected");
    }
    let ok = resolve_under(&root, "src/lib.rs").unwrap();
    let root_canon = root.canonicalize().unwrap();
    assert!(ok.starts_with(&root_canon));
    // normalize_rel converts backslashes and drops `.`/empty segments.
    assert_eq!(normalize_rel(Some(".\\src\\lib.rs")), "src/lib.rs");
    assert_eq!(normalize_rel(Some("a//./b/")), "a/b");
    assert_eq!(normalize_rel(Some("a/../b")), "a/../b");
    // Existing directory itself resolves.
    assert!(resolve_under(&root, "src").is_ok());

    // A symlink component is refused (skipped when the host refuses symlinks).
    let link = root.join("link");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(base.path().join("outside"), link.as_path()).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_dir(base.path().join("outside"), link.as_path()).is_ok();
    #[cfg(not(any(unix, windows)))]
    let linked = false;
    if linked {
        let err = resolve_under(&root, "link/secret.txt").unwrap_err();
        assert!(err.contains("symlink") || err.contains("escapes"), "{err}");
    }
}

/// The editor shows the text and keeps the encoding when it saves.
#[test]
fn files_in_other_encodings_can_be_edited() {
    let base = TempDir::new("encodings");
    let root = base.path();
    for (old, new) in
        [(&b"// \xD6\xD0\xCE\xC4\r\n"[..], &b"// \xD6\xD0\xCE\xC4!\r\n"[..]), ("\u{feff}// 中文\r\n".as_bytes(), "\u{feff}// 中文!\r\n".as_bytes())]
    {
        fs::write(root.join("old.c"), old).unwrap();
        assert_eq!(read_text(root, "old.c").unwrap().content, "// 中文\r\n");
        assert_eq!(write_text(root, "old.c", "// 中文!\r\n").unwrap().bytes, new.len());
        assert_eq!(fs::read(root.join("old.c")).unwrap(), new);
    }
    // UTF-16 without a mark: with zeros in between, this is valid UTF-8 too.
    fs::write(root.join("old.h"), b"a\0 \x001\0\n\0").unwrap();
    assert_eq!(read_text(root, "old.h").unwrap().content, "a 1\n");
    write_text(root, "old.h", "a 2\n").unwrap();
    assert_eq!(fs::read(root.join("old.h")).unwrap(), b"a\0 \x002\0\n\0");

    let error = write_text(root, "old.c", "x")
        .and_then(|_| fs::write(root.join("old.c"), b"\xD6\xD0").map_err(|e| e.to_string()))
        .and_then(|()| write_text(root, "old.c", "😀"));
    assert!(error.unwrap_err().contains("`😀` does not exist in GBK"));
    assert_eq!(fs::read(root.join("old.c")).unwrap(), b"\xD6\xD0");
}

#[test]
fn inv_b42_read_text_limits_truncation_and_errors() {
    let base = TempDir::new("b42-read");
    let root = base.path();
    fs::write(root.join("small.txt"), "hello 中文 😀\n").unwrap();
    let r = read_text(root, "small.txt").unwrap();
    assert_eq!(r.content, "hello 中文 😀\n");
    assert!(!r.truncated);
    assert_eq!(r.size, "hello 中文 😀\n".len() as u64);

    // A file that is no text errors; a truncated one drops only the split
    // sequence (never lossy-replaces).
    let bad: Vec<u8> = vec![b'a', 0xFF, 0, b'b'];
    fs::write(root.join("bad.bin"), &bad).unwrap();
    assert!(read_text(root, "bad.bin").is_err(), "binary files must error");
    let mut huge = vec![b'a'; MAX_READ_BYTES];
    huge.extend_from_slice(&[0xC3, 0xA9]); // é split by the limit: first byte at the end
    fs::write(root.join("huge.bin"), &huge).unwrap();
    let r = read_text(root, "huge.bin").unwrap();
    assert!(r.truncated);
    assert_eq!(r.content.len(), MAX_READ_BYTES);
    assert_eq!(r.size, (MAX_READ_BYTES + 2) as u64);
    assert!(r.content.bytes().all(|b| b == b'a'), "split UTF-8 continuation byte must be dropped, not replaced");

    // A large file in another encoding is cut between two characters, too.
    fs::write(root.join("old.txt"), b"\xD6\xD0\xCE\xC4,".repeat(MAX_READ_BYTES / 4)).unwrap();
    let r = read_text(root, "old.txt").unwrap();
    assert!(r.truncated && r.content.starts_with("中文,中文,") && r.content.len() > MAX_READ_BYTES - 3, "{}", r.content.len());

    // write_text round-trip and size cap.
    let w = write_text(root, "nested/dir/out.txt", "content 中").unwrap();
    assert_eq!(w.bytes, "content 中".len());
    assert_eq!(read_text(root, "nested/dir/out.txt").unwrap().content, "content 中");
    let too_big = "x".repeat(MAX_WRITE_BYTES + 1);
    let err = write_text(root, "toobig.txt", &too_big).unwrap_err();
    assert!(err.contains("too large"), "{err}");
    assert!(!root.join("toobig.txt").exists());
    assert!(write_text(root, "../escape.txt", "x").is_err());
}

#[test]
fn inv_b42_list_dir_skips_heavy_dirs_and_caps_entries() {
    let base = TempDir::new("b42-list");
    let root = base.path();
    for d in [".git", "target", "node_modules", ".tea", "__pycache__", ".venv"] {
        fs::create_dir_all(root.join(d)).unwrap();
        fs::write(root.join(d).join("hidden.txt"), "x").unwrap();
    }
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    let out = list_dir(root, None).unwrap();
    let names: Vec<&str> = out.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["src", "a.txt"], "heavy dirs are skipped and dirs sort first: {names:?}");
    // Cap at MAX_LIST_ENTRIES.
    let many = base.path().join("many");
    fs::create_dir_all(&many).unwrap();
    for i in 0..(MAX_LIST_ENTRIES + 7) {
        fs::write(many.join(format!("f{i:04}.txt")), "x").unwrap();
    }
    let listed = list_dir(root, Some("many")).unwrap();
    assert_eq!(listed.len(), MAX_LIST_ENTRIES);
}

fn utf8_text_around_limit(len: usize, seed: u64) -> String {
    // Deterministic mix of 1-byte, 3-byte and 4-byte chars.
    let alphabet = ['a', 'b', '中', '😀'];
    let mut s = String::with_capacity(len + 4);
    let mut x = seed;
    while s.len() < len {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let c = alphabet[(x >> 33) as usize % alphabet.len()];
        s.push(c);
    }
    s
}

proptest! {
    // 512 KiB files per case: keep the case count small (IO-bound).
    #![proptest_config(ProptestConfig { cases: 10, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() })]

    /// INV-B-42: `read_text` returns the exact content when it fits in
    /// MAX_READ_BYTES; otherwise it returns the longest valid-UTF-8 prefix that
    /// fits (truncated=true), never cutting a character in half and never
    /// replacing a cut sequence with U+FFFD.
    #[test]
    fn prop_inv_b42_read_text_truncates_at_utf8_boundary(len in (MAX_READ_BYTES - 8)..(MAX_READ_BYTES + 8), seed in any::<u64>()) {
        let text = utf8_text_around_limit(len, seed);
        let base = TempDir::new("b42-prop");
        fs::write(base.path().join("f.txt"), &text).unwrap();
        let r = read_text(base.path(), "f.txt").unwrap();
        prop_assert_eq!(r.size, text.len() as u64);
        if text.len() <= MAX_READ_BYTES {
            prop_assert!(!r.truncated);
            prop_assert_eq!(&r.content, &text);
        } else {
            prop_assert!(r.truncated);
            prop_assert!(r.content.len() <= MAX_READ_BYTES);
            prop_assert!(text.starts_with(&r.content), "content must be a prefix of the file");
            prop_assert!(!r.content.contains('\u{FFFD}'), "prefix must not contain replacement chars");
            // Maximal: the next character cannot fit.
            let next = text[r.content.len()..].chars().next().expect("file longer than content");
            prop_assert!(r.content.len() + next.len_utf8() > MAX_READ_BYTES);
        }
    }
}

// ---- INV-B-46: providers / sidecar ----------------------------------------

#[test]
fn inv_b46_public_view_and_key_hint_never_expose_the_raw_key() {
    let long_key = "sk-super-secret-value-1234567890";
    let mut p = ProviderProfile {
        id: "prv_1".into(),
        name: "Demo".into(),
        note: String::new(),
        website: String::new(),
        kind: "openai".into(),
        base_url: "https://api.example.com/v1".into(),
        api_key: long_key.into(),
        auth: "bearer".into(),
        model: "m".into(),
        models: vec![],
    };
    let view = p.public_view();
    let json = serde_json::to_string(&view).unwrap();
    assert!(!json.contains(long_key), "{json}");
    assert_eq!(view["has_key"], true);
    assert_eq!(view["key_hint"], "sk-…7890");
    assert_eq!(p.key_hint(), "sk-…7890");

    p.api_key = "sk-1234".into();
    let view = p.public_view();
    assert_eq!(view["key_hint"], "••••");
    assert!(!serde_json::to_string(&view).unwrap().contains("sk-1234"));
    p.api_key = String::new();
    assert_eq!(p.key_hint(), "");
    assert_eq!(p.public_view()["has_key"], false);
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// INV-B-46: for any non-empty key made of ordinary characters,
    /// `public_view`'s key material (`key_hint`) never contains the full raw
    /// key; `key_hint` is either `••••` (short keys) or `head3…tail4` (long
    /// keys). (Check the serialized hint value, not the whole JSON: generated
    /// keys like "_" or "key" are substrings of JSON field names such as
    /// `key_hint` / `has_key` and would otherwise false-positive.)
    #[test]
    fn prop_inv_b46_public_view_never_leaks_key(key in "[A-Za-z0-9_-]{1,64}") {
        let p = ProviderProfile {
            id: "prv_x".into(),
            name: "n".into(),
            note: String::new(),
            website: String::new(),
            kind: "anthropic".into(),
            base_url: "https://api.example.com".into(),
            api_key: key.clone(),
            auth: "x-api-key".into(),
            model: String::new(),
            models: vec![],
        };
        let view = p.public_view();
        let hint = view["key_hint"].as_str().unwrap_or_default().to_string();
        prop_assert!(!hint.contains(&key), "raw key leaked into key_hint: {} for key {:?}", hint, key);
        prop_assert_eq!(view["has_key"].as_bool(), Some(true));
        // The public view is a strict allowlist schema: raw key fields are
        // never present, and only `key_hint` carries key-derived material.
        let obj = view.as_object().unwrap();
        prop_assert!(obj.get("api_key").is_none() && obj.get("key").is_none(), "raw key field in public view: {:?}", obj.keys().collect::<Vec<_>>());
        for field in obj.keys() {
            prop_assert!(
                matches!(field.as_str(), "id" | "name" | "note" | "website" | "kind" | "base_url" | "auth" | "model" | "models" | "has_key" | "key_hint"),
                "unexpected public-view field {}",
                field
            );
        }
        let chars: Vec<char> = key.chars().collect();
        if chars.len() <= 8 {
            prop_assert_eq!(p.key_hint(), "••••");
        } else {
            let expected = format!("{}…{}", chars[..3].iter().collect::<String>(), chars[chars.len() - 4..].iter().collect::<String>());
            prop_assert_eq!(p.key_hint(), expected);
        }
    }
}

#[test]
fn inv_b46_build_rpc_args_rejects_injection_and_keeps_values_separate() {
    let base = RpcStartOptions { cwd: "/work/space".into(), ..Default::default() };
    let args = build_rpc_args(&base).unwrap();
    assert_eq!(args[0], "rpc");
    for (field, opts) in [
        ("cwd", RpcStartOptions { cwd: "/work\nspace".into(), ..Default::default() }),
        ("provider", RpcStartOptions { provider: Some("openai\0evil".into()), ..base.clone() }),
        ("model", RpcStartOptions { model: Some("m\r".into()), ..base.clone() }),
        ("base_url", RpcStartOptions { base_url: Some("https://x\n".into()), ..base.clone() }),
        ("policy_mode", RpcStartOptions { policy_mode: Some("auto\n".into()), ..base.clone() }),
        ("resume", RpcStartOptions { resume: Some("ses\r\n".into()), ..base.clone() }),
    ] {
        assert!(build_rpc_args(&opts).is_err(), "{field} with control chars must be rejected");
    }
    let opts = RpcStartOptions {
        cwd: "/work/space with spaces".into(),
        provider: Some("anthropic".into()),
        model: Some("claude test".into()),
        base_url: Some("https://api.example.com".into()),
        policy_mode: Some("workspace-write".into()),
        profile_id: Some("prv_abc".into()),
        ..Default::default()
    };
    let args = build_rpc_args(&opts).unwrap();
    // Values are separate argv entries; no shell quoting/splitting happens.
    assert!(args.windows(2).any(|w| w[0] == "--cwd" && w[1] == "/work/space with spaces"), "{args:?}");
    assert!(args.windows(2).any(|w| w[0] == "--policy-mode" && w[1] == "workspace-write"), "{args:?}");
    // `RpcStartOptions` has no api_key field at all: credentials never travel in argv.
    let joined = args.join(" ");
    assert!(!joined.contains("sk-"), "no credential material in argv: {args:?}");
    assert!(build_rpc_args(&RpcStartOptions::default()).is_err(), "cwd is required");
}

#[test]
fn inv_b46_validate_base_url_policy() {
    for good in [
        "https://api.example.com",
        "https://api.example.com/v1/",
        "https://api.example.com:8443/v1",
        "https://[2001:db8::1]:443/v1",
        "http://localhost:11434/v1",
        "http://127.0.0.1:8080",
        "http://[::1]:8080/v1",
        "http://10.0.0.5/v1",
        "http://192.168.1.20:1234",
        "http://172.16.0.1",
        "http://169.254.1.1",
        "http://myhost.local:8080",
        "http://host.docker.internal:11434",
    ] {
        assert!(validate_base_url(good).is_ok(), "{good} should be accepted: {:?}", validate_base_url(good));
    }
    assert_eq!(validate_base_url("  https://api.example.com/v1/  ").unwrap(), "https://api.example.com/v1");
    for bad in [
        "",
        "api.example.com",
        "ftp://api.example.com",
        "http://api.example.com",
        "http://8.8.8.8/v1",
        "https://user:pass@api.example.com",
        "https://api.example.com?x=1",
        "https://api.example.com#frag",
        "https://api.example.com:0",
        "https://api.example.com:99999",
        "https://api.example.com:abc",
        "https://api example.com",
        "https://api.example.com/a\nb",
        "https://",
        "https://[2001:db8::1",
    ] {
        assert!(validate_base_url(bad).is_err(), "{bad:?} must be rejected");
    }
    // Surrounding whitespace is trimmed, not rejected.
    assert_eq!(validate_base_url("https://api.example.com/\n").unwrap(), "https://api.example.com");
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// INV-B-46: `validate_base_url` never panics on arbitrary input; any
    /// accepted URL is a scheme-restricted http(s) URL without whitespace,
    /// credentials, query or fragment.
    #[test]
    fn prop_inv_b46_validate_base_url_never_panics(s in ".*") {
        if let Ok(norm) = validate_base_url(&s) {
            let lower = norm.to_ascii_lowercase();
            prop_assert!(lower.starts_with("https://") || lower.starts_with("http://"), "{norm}");
            prop_assert!(!norm.chars().any(|c| c.is_whitespace() || c.is_control()));
            prop_assert!(!norm.contains('@') && !norm.contains('?') && !norm.contains('#'));
        }
    }
}
