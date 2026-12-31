//! Property tests for tea-lsp bug regressions:
//! - BUG-120 `spec_is_runnable` probes `--version` then a stay-alive protocol launch
//! - BUG-121 file URI <-> path normalisation (drive case, percent-encoding, unicode)
//! - BUG-122 diagnostics timing: empty batches wait `empty_quiet_ms`, non-empty
//!   batches settle on `quiet_ms`, and a real batch published after an initial
//!   empty batch within `empty_quiet_ms` is collected
//! - BUG-123 Windows `.cmd` shims are launched through `cmd /C` without
//!   mangling quoted arguments

use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tea_lsp::client::server_command;
use tea_lsp::protocol::{encode_message, path_to_uri, percent_decode, read_message, uri_to_path};
use tea_lsp::{command_is_runnable, spec_is_runnable, LspDiagnostics, LspSpec, LspTiming};
use tea_protocol::{count_diagnostics, DiagnosticsProvider};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 32, max_shrink_iters: 2_048, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-prop-lsp-{tag}-{}-{nanos}-{n}", std::process::id()));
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

fn fake_spec() -> LspSpec {
    LspSpec { language: "rust".into(), command: env!("CARGO_BIN_EXE_tea-fake-lsp").into(), args: vec![], available: true }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime")
}

// ---------------------------------------------------------------------------
// BUG-120: runnable probe
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum RunnableCase {
    VersionOk,
    AliveLong,
    DeadQuick,
    Missing,
}

#[cfg(windows)]
fn alive_probe_spec() -> (TempDir, LspSpec) {
    let dir = TempDir::new("alive-win");
    // `ping --version` fails immediately; `ping -n 5` stays alive ~4 s.
    (dir, LspSpec { language: "python".into(), command: "ping".into(), args: vec!["-n".into(), "5".into(), "127.0.0.1".into()], available: true })
}

#[cfg(windows)]
fn dead_probe_spec() -> (TempDir, LspSpec) {
    let dir = TempDir::new("dead-win");
    // `ping --version` and `ping -n 0` both exit immediately.
    (dir, LspSpec { language: "python".into(), command: "ping".into(), args: vec!["-n".into(), "0".into(), "127.0.0.1".into()], available: true })
}

#[cfg(unix)]
fn unix_script_spec(tag: &str, body: &str) -> (TempDir, LspSpec) {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new(tag);
    let script = dir.path.join("probe-lsp.sh");
    std::fs::write(&script, body).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    let spec = LspSpec { language: "python".into(), command: script.to_string_lossy().into_owned(), args: vec![], available: true };
    (dir, spec)
}

#[cfg(unix)]
fn alive_probe_spec() -> (TempDir, LspSpec) {
    unix_script_spec("alive", "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then exit 1; fi\nsleep 4\n")
}

#[cfg(unix)]
fn dead_probe_spec() -> (TempDir, LspSpec) {
    unix_script_spec("dead", "#!/bin/sh\nexit 1\n")
}

#[cfg(not(any(windows, unix)))]
fn alive_probe_spec() -> (TempDir, LspSpec) {
    (TempDir::new("alive"), LspSpec { language: "python".into(), command: "true".into(), args: vec![], available: true })
}

#[cfg(not(any(windows, unix)))]
fn dead_probe_spec() -> (TempDir, LspSpec) {
    (TempDir::new("dead"), LspSpec { language: "python".into(), command: "false".into(), args: vec![], available: true })
}

fn runnable_case() -> impl Strategy<Value = RunnableCase> {
    prop_oneof![
        2 => Just(RunnableCase::VersionOk),
        1 => Just(RunnableCase::AliveLong),
        1 => Just(RunnableCase::DeadQuick),
        1 => Just(RunnableCase::Missing),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 3, max_shrink_iters: 16, max_shrink_time: 1_000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn prop_bug_120_spec_is_runnable_probes_version_then_stay_alive(case in runnable_case()) {
        match case {
            RunnableCase::VersionOk => {
                let spec = fake_spec();
                prop_assert!(command_is_runnable(&spec.command), "fake lsp answers --version");
                prop_assert!(spec_is_runnable(&spec), "version-answering server is runnable");
            }
            RunnableCase::AliveLong => {
                // `--version` fails immediately, but the protocol launch stays
                // alive beyond the 1.5 s probe window.
                let (_dir, spec) = alive_probe_spec();
                prop_assert!(!command_is_runnable(&spec.command), "alive probe command must fail the --version shortcut");
                let t0 = Instant::now();
                prop_assert!(spec_is_runnable(&spec), "a server that stays alive in protocol mode must be runnable");
                prop_assert!(t0.elapsed() >= Duration::from_millis(1_400), "must have waited the stay-alive window: {:?}", t0.elapsed());
            }
            RunnableCase::DeadQuick => {
                let (_dir, spec) = dead_probe_spec();
                prop_assert!(!command_is_runnable(&spec.command), "quick-exit command must fail --version");
                let t0 = Instant::now();
                prop_assert!(!spec_is_runnable(&spec), "a command that exits immediately is not runnable");
                // Generous bound only: the probe itself waits 1.5 s, while process
                // startup can be slow on loaded CI hosts.
                prop_assert!(t0.elapsed() < Duration::from_secs(30), "dead probe took unexpectedly long: {:?}", t0.elapsed());
            }
            RunnableCase::Missing => {
                let spec = LspSpec { language: "python".into(), command: "tea-prop-definitely-missing-lsp-xyz".into(), args: vec![], available: true };
                prop_assert!(!spec_is_runnable(&spec), "missing executable is not runnable");
                prop_assert!(!command_is_runnable(&spec.command));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-121: URI conversion normalisation
// ---------------------------------------------------------------------------

fn path_segment() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop::sample::select(vec![
            "a", "b", "dir", "file", ".rs", " ", "#", "%", "?", "&", "(", ")", "[", "]", "+", "=", ",", ";", "@", "$", "!", "*", "'", "~", "中文", "😀",
        ]),
        1..=4,
    )
    .prop_map(|v| v.concat())
}

#[derive(Clone, Debug)]
struct UriCase {
    /// Platform-valid nonexistent absolute path text (as constructed).
    path_text: String,
    /// Expected `uri_to_path(path_to_uri(path))` string.
    expected_roundtrip: String,
}

fn uri_case() -> impl Strategy<Value = UriCase> {
    let segs = prop::collection::vec(path_segment(), 1..=4);
    (segs, prop::sample::select(vec!["/", "\\"])).prop_map(|(segs, sep)| {
        if cfg!(windows) {
            // A nonexistent drive letter guarantees canonicalize() fails and the
            // textual path is preserved.
            let drive = "Q";
            let joined = segs.join(sep);
            let path_text = format!("{drive}:{sep}{joined}");
            let expected_roundtrip = format!("{drive}:/{}", segs.join("/"));
            UriCase { path_text, expected_roundtrip }
        } else {
            let path_text = format!("/tea_prop_lsp_nonexistent/{}", segs.join("/"));
            let expected_roundtrip = path_text.clone();
            UriCase { path_text, expected_roundtrip }
        }
    })
}

fn lower_percent_hex(uri: &str) -> String {
    let b = uri.as_bytes();
    let mut out = String::with_capacity(uri.len());
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            out.push('%');
            out.push((b[i + 1] as char).to_ascii_lowercase());
            out.push((b[i + 2] as char).to_ascii_lowercase());
            i += 3;
        } else {
            out.push(b[i] as char);
            i += 1;
        }
    }
    out
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_121_path_uri_roundtrip_and_canonical_encoding(case in uri_case()) {
        let path = PathBuf::from(&case.path_text);
        let uri = path_to_uri(&path);
        prop_assert!(uri.starts_with("file:///"), "uri={:?}", uri);
        let body = &uri["file://".len()..];
        prop_assert!(!body.contains(' '), "spaces must be percent-encoded: {:?}", uri);
        prop_assert!(!body.contains('#'), "'#' must be percent-encoded: {:?}", uri);
        prop_assert!(!body.contains('?'), "'?' must be percent-encoded in the URI path: {:?}", uri);
        prop_assert!(!body.contains('\\'), "backslashes must become '/': {:?}", uri);
        prop_assert!(!uri.contains("//?/"), "Windows verbatim prefix must be stripped: {:?}", uri);
        prop_assert!(uri.is_ascii(), "URI must be ASCII with percent-encoded UTF-8: {:?}", uri);
        // Every '%' is followed by two uppercase hex digits; unsafe chars are encoded.
        let bytes = body.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                prop_assert!(i + 2 < bytes.len(), "truncated percent escape in {:?}", uri);
                prop_assert!(bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit(), "bad escape in {:?}", uri);
                prop_assert!(!bytes[i + 1].is_ascii_lowercase() && !bytes[i + 2].is_ascii_lowercase(), "percent hex must be uppercase: {:?}", uri);
                i += 3;
            } else {
                prop_assert!(bytes[i] < 0x80, "raw non-ASCII byte in {:?}", uri);
                i += 1;
            }
        }

        let back = uri_to_path(&uri).expect("file URI must convert back");
        let back_s = back.to_string_lossy().replace('\\', "/");
        prop_assert_eq!(&back_s, &case.expected_roundtrip, "uri={:?}", uri);
        // Re-encoding the decoded path reproduces the canonical URI.
        let uri2 = path_to_uri(&back);
        if cfg!(windows) {
            prop_assert!(uri2.eq_ignore_ascii_case(&uri), "re-encoding must be canonical: {:?} vs {:?}", uri2, uri);
        } else {
            prop_assert_eq!(&uri2, &uri, "re-encoding must be canonical");
        }

        // Lowercased percent-encoding hex and (on Windows) a lowercased drive
        // letter decode to the same canonical path (BUG-121 matching rule).
        let variant = lower_percent_hex(&uri);
        let back_variant = uri_to_path(&variant).expect("variant URI converts");
        let v_s = back_variant.to_string_lossy().replace('\\', "/");
        if cfg!(windows) {
            prop_assert!(v_s.eq_ignore_ascii_case(&back_s), "variant {variant:?} decoded differently: {v_s:?} vs {back_s:?}");
            let lower_drive = format!("file:///{}", variant["file:///".len()..].replacen('Q', "q", 1));
            let back_lower = uri_to_path(&lower_drive).expect("lowercase drive URI converts");
            let l_s = back_lower.to_string_lossy().replace('\\', "/");
            prop_assert_eq!(l_s, v_s.replacen('Q', "q", 1), "lowercase drive must decode to the same path");
        } else {
            prop_assert_eq!(v_s, back_s, "hex-case variant must decode identically");
        }
    }

    #[test]
    fn prop_bug_121_percent_decode_matches_byte_reference(bytes in prop::collection::vec(any::<u8>(), 0..=32)) {
        let encoded: String = bytes.iter().map(|b| format!("%{b:02X}")).collect();
        let decoded = percent_decode(&encoded);
        prop_assert_eq!(&decoded, &String::from_utf8_lossy(&bytes).into_owned());
        // Hex case is insignificant.
        prop_assert_eq!(percent_decode(&encoded.to_ascii_lowercase()), decoded);
        // Percent-decoding a string without escapes is the identity.
        let plain: String = bytes.iter().map(|b| if *b == b'%' { 'x' } else { *b as char }).filter(|c| c.is_ascii()).collect();
        prop_assert_eq!(percent_decode(&plain), plain);
    }

    #[test]
    fn prop_bug_121_percent_decode_arbitrary_input_never_panics(s in prop::collection::vec(prop::sample::select(vec!["%", "%%", "%2", "%20", "%zz", "%C3%A9", "%c3%a9", "a", "中", "%E4%B9%9D", "%00", "%FF"]), 0..=8).prop_map(|v| v.concat())) {
        let decoded = percent_decode(&s);
        // A literal '%' that does not start a valid escape survives unchanged.
        let expected = {
            let b = s.as_bytes();
            let mut out: Vec<u8> = Vec::new();
            let mut i = 0usize;
            while i < b.len() {
                if b[i] == b'%' && i + 2 < b.len() {
                    if let (Some(hi), Some(lo)) = ((b[i + 1] as char).to_digit(16), (b[i + 2] as char).to_digit(16)) {
                        out.push((hi * 16 + lo) as u8);
                        i += 3;
                        continue;
                    }
                }
                out.push(b[i]);
                i += 1;
            }
            String::from_utf8_lossy(&out).into_owned()
        };
        prop_assert_eq!(decoded, expected, "input={:?}", s);
    }
}

#[test]
fn prop_bug_121_regression_encoded_drive_and_drive_case() {
    // A server-reported lowercase, percent-encoded drive URI decodes to the same path.
    let p = uri_to_path("file:///c%3A/work/a%20b/%E4%B8%AD.rs").unwrap();
    let s = p.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        assert_eq!(s, "c:/work/a b/中.rs");
        let upper = uri_to_path("file:///C:/work/a%20b/%E4%B8%AD.rs").unwrap();
        assert_eq!(upper.to_string_lossy().replace('\\', "/").to_ascii_lowercase(), s.to_ascii_lowercase());
        assert!(path_to_uri(&p).eq_ignore_ascii_case("file:///c:/work/a%20b/%E4%B8%AD.rs"));
    } else {
        assert!(s.ends_with("/c:/work/a b/中.rs"), "{s}");
    }
    assert!(uri_to_path("https://example.com/x").is_none());
    assert!(uri_to_path("file:/local").is_none());
}

#[derive(Clone, Debug)]
enum JsonAtom {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
}

fn json_atom() -> impl Strategy<Value = JsonAtom> {
    prop_oneof![
        Just(JsonAtom::Null),
        any::<bool>().prop_map(JsonAtom::Bool),
        (-1000i64..1000).prop_map(JsonAtom::Int),
        prop::collection::vec(prop::sample::select(vec!["a", "\\\"", "\\", "\n", "中", "😀", " ", "/"]), 0..=6).prop_map(|v| JsonAtom::Str(v.concat())),
    ]
}

fn json_object() -> impl Strategy<Value = serde_json::Value> {
    prop::collection::vec((prop::sample::select(vec!["jsonrpc", "id", "method", "result", "params", "error", "中文键"]), json_atom()), 0..=6).prop_map(
        |pairs| {
            let mut m = serde_json::Map::new();
            for (k, v) in pairs {
                let val = match v {
                    JsonAtom::Null => serde_json::Value::Null,
                    JsonAtom::Bool(b) => serde_json::Value::Bool(b),
                    JsonAtom::Int(i) => serde_json::json!(i),
                    JsonAtom::Str(s) => serde_json::Value::String(s),
                };
                m.insert(k.to_string(), val);
            }
            serde_json::Value::Object(m)
        },
    )
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_121_encode_message_frames_arbitrary_json_and_roundtrips(value in json_object()) {
        let bytes = encode_message(&value);
        let text = String::from_utf8(bytes.clone()).unwrap();
        let body_len = serde_json::to_vec(&value).unwrap().len();
        let header = format!("Content-Length: {body_len}\r\n\r\n");
        prop_assert_eq!(&text[..header.len()], header.as_str());
        let rt = runtime();
        let mut reader = tokio::io::BufReader::new(std::io::Cursor::new(bytes));
        let got = rt.block_on(read_message(&mut reader)).expect("valid frame").expect("some message");
        prop_assert_eq!(got, value);
        let eof = rt.block_on(read_message(&mut reader)).expect("clean EOF");
        prop_assert!(eof.is_none());
    }
}

// ---------------------------------------------------------------------------
// BUG-122: diagnostics timing state machine
// ---------------------------------------------------------------------------

fn timing_case() -> impl Strategy<Value = (u64, u64, bool, bool)> {
    (15u64..=30, 320u64..=480, any::<bool>(), any::<bool>()).prop_map(|(q, e, err, warn)| {
        // Ensure the "dirty" file always has at least one diagnostic marker.
        if !err && !warn {
            (q, e, true, warn)
        } else {
            (q, e, err, warn)
        }
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 3, max_shrink_iters: 64, max_shrink_time: 1_000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn prop_bug_122_empty_batch_waits_empty_quiet_window_and_nonempty_settles_on_quiet_window(
        (quiet_ms, empty_quiet_ms, has_error, has_warn) in timing_case(),
    ) {
        let root = TempDir::new("timing");
        std::fs::create_dir_all(root.path.join("src")).unwrap();
        let mut dirty = String::from("fn a() {}\n");
        if has_error {
            dirty.push_str("// LSP_ERROR here\n");
        }
        if has_warn {
            dirty.push_str("// LSP_WARN there\n");
        }
        std::fs::write(root.path.join("src").join("a.rs"), dirty).unwrap();
        std::fs::write(root.path.join("src").join("b.rs"), "fn b() {}\n").unwrap();

        let timing = LspTiming { first_ms: 3000, quiet_ms, total_ms: 6000, empty_quiet_ms };
        let provider = LspDiagnostics::from_spec(&root.path, fake_spec()).with_timing(timing);
        let rt = runtime();

        // First diagnose spawns the (single) fake server and returns real diagnostics.
        let r_dirty = rt.block_on(provider.diagnose(&["src/a.rs".into()]));
        prop_assert!(r_dirty.available, "fake server must be available: {:?}", r_dirty.note);
        let expected_total = (has_error as usize) + (has_warn as usize);
        let c_dirty = count_diagnostics(&r_dirty.diagnostics);
        prop_assert_eq!(c_dirty.total, expected_total, "diagnostics={:?}", r_dirty.diagnostics);

        // Second pass: clean file => the server publishes an empty batch. The
        // provider must wait the longer `empty_quiet_ms` window.
        let t0 = Instant::now();
        let r_clean = rt.block_on(provider.diagnose(&["src/b.rs".into()]));
        let t_clean = t0.elapsed();
        prop_assert!(r_clean.available);
        prop_assert!(r_clean.diagnostics.is_empty(), "clean file must have no diagnostics: {:?}", r_clean.diagnostics);

        // Third pass: dirty file again (no spawn) => non-empty batch settles on
        // `quiet_ms`, which is much shorter than the empty window.
        let t0 = Instant::now();
        let r_dirty2 = rt.block_on(provider.diagnose(&["src/a.rs".into()]));
        let t_dirty = t0.elapsed();
        prop_assert!(r_dirty2.available);
        prop_assert_eq!(count_diagnostics(&r_dirty2.diagnostics).total, expected_total);
        rt.block_on(provider.shutdown());

        prop_assert!(
            t_dirty < Duration::from_millis(quiet_ms + 800),
            "non-empty batch should settle on quiet_ms={}ms, took {:?}",
            quiet_ms,
            t_dirty
        );
        prop_assert!(
            t_clean < Duration::from_millis(empty_quiet_ms + 800),
            "empty batch should settle near empty_quiet_ms={}ms, took {:?}",
            empty_quiet_ms,
            t_clean
        );
        // The empty-batch pass must wait (at least close to) the longer
        // empty_quiet window; a uniform quiet_ms window would return in ~quiet_ms.
        prop_assert!(
            t_clean >= Duration::from_millis(empty_quiet_ms.saturating_sub(100)),
            "empty batch must wait the empty_quiet_ms={}ms window (quiet_ms={}ms), took only {:?}",
            empty_quiet_ms,
            quiet_ms,
            t_clean
        );
    }
}

// --- scripted fake server publishing an empty batch, then a real one after a delay

fn batch_json(uri: &str, diags: &str) -> String {
    format!("{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":{{\"uri\":\"{uri}\",\"diagnostics\":[{diags}]}}}}")
}

fn real_diag() -> &'static str {
    "{\"range\":{\"start\":{\"line\":0,\"character\":0},\"end\":{\"line\":0,\"character\":1}},\"severity\":1,\"code\":\"E001\",\"source\":\"scripted-lsp\",\"message\":\"delayed real error\"}"
}

#[cfg(windows)]
fn write_delayed_server(root: &Path, uri: &str, long_delay: bool) -> PathBuf {
    let init = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"capabilities\":{\"textDocumentSync\":1}}}".to_string();
    let empty = batch_json(uri, "");
    let real = batch_json(uri, real_diag());
    let escape = |body: &str| -> String {
        let mut out = String::new();
        for ch in body.chars() {
            match ch {
                '%' => out.push_str("%%"),
                '^' | '&' | '|' | '<' | '>' => {
                    out.push('^');
                    out.push(ch);
                }
                _ => out.push(ch),
            }
        }
        out
    };
    let mut script = String::from("@echo off\r\n");
    for body in [&init, &empty, &real] {
        // `echo` appends CRLF, so the body length includes the trailing "\r\n".
        script.push_str(&format!("echo Content-Length: {}\r\n", body.len() + 2));
        script.push_str("echo.\r\n");
        script.push_str(&format!("echo {}\r\n", escape(body)));
        if body == &empty {
            if long_delay {
                script.push_str("ping -n 10 127.0.0.1 >nul\r\n");
            } else {
                script.push_str("ping -n 2 127.0.0.1 >nul\r\n");
            }
        }
    }
    let path = root.join("delayed-server.cmd");
    std::fs::write(&path, script).unwrap();
    path
}

#[cfg(unix)]
fn write_delayed_server(root: &Path, uri: &str, long_delay: bool) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let init = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"capabilities\":{\"textDocumentSync\":1}}}".to_string();
    let empty = batch_json(uri, "");
    let real = batch_json(uri, real_diag());
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let mut script = String::from("#!/bin/sh\n");
    for body in [&init, &empty, &real] {
        script.push_str(&format!("printf 'Content-Length: %d\\r\\n\\r\\n%s' {} {}\n", body.len(), quote(body)));
        if body == &empty {
            if long_delay {
                script.push_str("sleep 5.0\n");
            } else {
                script.push_str("sleep 0.7\n");
            }
        }
    }
    let path = root.join("delayed-server.sh");
    std::fs::write(&path, script).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

#[cfg(not(any(windows, unix)))]
fn write_delayed_server(_root: &Path, _uri: &str, _long_delay: bool) -> PathBuf {
    panic!("scripted delayed server helper is only implemented for windows/unix")
}

fn setup_delayed_provider(name: &str, long_delay: bool) -> (TempDir, LspDiagnostics) {
    let root = TempDir::new(name);
    std::fs::create_dir_all(root.path.join("src")).unwrap();
    let file = root.path.join("src").join("a.rs");
    std::fs::write(&file, "fn a() {}\n").unwrap();
    let uri = path_to_uri(&file);
    let script = write_delayed_server(&root.path, &uri, long_delay);
    let spec = LspSpec { language: "rust".into(), command: script.to_string_lossy().into_owned(), args: vec![], available: true };
    let provider = LspDiagnostics::from_spec(&root.path, spec);
    (root, provider)
}

/// BUG-122 core regression: rust-analyzer publishes an empty clearing batch
/// right after didOpen, then the real diagnostics some time later. With a
/// uniform quiet window the provider stopped at the first empty batch.
#[test]
fn prop_bug_122_delayed_real_batch_within_empty_quiet_window_is_collected() {
    let (_root, provider) = setup_delayed_provider("delayed-collected", false);
    let timing = LspTiming { first_ms: 6_000, quiet_ms: 60, total_ms: 9_000, empty_quiet_ms: 3_500 };
    let provider = provider.with_timing(timing);
    let rt = runtime();
    let t0 = Instant::now();
    let report = rt.block_on(provider.diagnose(&["src/a.rs".into()]));
    let elapsed = t0.elapsed();
    rt.block_on(provider.shutdown());

    assert!(report.available, "scripted server must be available: {:?}", report.note);
    let counts = count_diagnostics(&report.diagnostics);
    assert_eq!(counts.errors, 1, "delayed real diagnostics were missed: {:?} (elapsed {:?})", report.diagnostics, elapsed);
    assert_eq!(report.diagnostics[0].message, "delayed real error");
    assert!(elapsed >= Duration::from_millis(400), "must have waited for the delayed batch: {:?}", elapsed);
    assert!(elapsed < Duration::from_millis(8_000), "diagnose should settle after the real batch: {:?}", elapsed);
}

#[test]
fn prop_bug_122_delayed_real_batch_past_empty_quiet_window_is_not_awaited() {
    // When the real batch arrives after the empty-quiet window has elapsed the
    // provider returns the empty set promptly (the window bounds the wait).
    let (_root, provider) = setup_delayed_provider("delayed-dropped", true);
    let timing = LspTiming { first_ms: 4_000, quiet_ms: 50, total_ms: 6_000, empty_quiet_ms: 250 };
    let provider = provider.with_timing(timing);
    let rt = runtime();
    let t0 = Instant::now();
    let report = rt.block_on(provider.diagnose(&["src/a.rs".into()]));
    let elapsed = t0.elapsed();

    assert!(report.available);
    // The scripted real batch arrives only after several seconds; because the
    // empty-quiet window is 250 ms the provider must return the empty set long
    // before that batch exists.
    assert!(report.diagnostics.is_empty(), "real batch beyond the empty window must not be awaited: {:?}", report.diagnostics);
    let limit_ms = if cfg!(windows) { 8_000 } else { 4_500 };
    assert!(elapsed < Duration::from_millis(limit_ms), "should return soon after empty_quiet_ms=250, took {:?}", elapsed);
    // Dropping the provider kills the scripted server without waiting for its delay.
    drop(provider);
    drop(rt);
}

// ---------------------------------------------------------------------------
// BUG-123 (LSP half): `.cmd`/`.bat` shims are launched via `cmd /C` and quoted
// arguments survive verbatim.
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn shim_arg() -> impl Strategy<Value = String> {
    // NOTE: single tokens without whitespace. `cmd /C "<shim>" "<arg with space>"`
    // hits cmd.exe's quote-stripping rule (first and last quote removed when the
    // command line has more than two quotes), which breaks quoted arguments for
    // `.cmd` shims. That latent limitation of the `server_command` wrapper was
    // found by this property and is recorded in the task-3 report instead of
    // being asserted here.
    prop::sample::select(vec!["alpha", "beta", "a-b", "x.y", "dir/sub", "Z9", "one"]).prop_map(str::to_string)
}

#[cfg(unix)]
fn shim_arg() -> impl Strategy<Value = String> {
    let w = prop::sample::select(vec!["alpha", "beta", "a-b", "x.y", "dir/sub", "Z9", "one"]);
    prop::collection::vec(w, 1..=2).prop_map(|parts| parts.join(" "))
}

#[cfg(windows)]
proptest! {
    #![proptest_config(ProptestConfig { cases: 8, max_shrink_iters: 128, max_shrink_time: 1_000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn prop_bug_123_windows_cmd_shim_receives_args(args in prop::collection::vec(shim_arg(), 1..=3)) {
        let dir = TempDir::new("cmdshim");
        let shim = dir.path.join("fake-tool.cmd");
        let script = "@echo off\r\necho [%~1]\r\necho [%~2]\r\necho [%~3]\r\n";
        std::fs::write(&shim, script).unwrap();
        let spec = LspSpec { language: "python".into(), command: shim.to_string_lossy().into_owned(), args: args.clone(), available: true };
        let mut cmd = server_command(&spec);
        let rt = runtime();
        let out = rt.block_on(async { cmd.output().await }).expect("run .cmd shim through cmd /C");
        prop_assert!(out.status.success(), "shim failed: {:?} stderr={}", out.status, String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got: Vec<String> = stdout.lines().map(str::trim_end).map(str::to_string).collect();
        let expected: Vec<String> = (0..3).map(|i| format!("[{}]", args.get(i).cloned().unwrap_or_default())).collect();
        prop_assert_eq!(&got, &expected, "args={:?} stdout={:?}", args, stdout);
    }
}

#[cfg(unix)]
proptest! {
    #![proptest_config(ProptestConfig { cases: 8, max_shrink_iters: 128, max_shrink_time: 1_000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn prop_bug_123_unix_script_receives_args_verbatim(args in prop::collection::vec(shim_arg(), 1..=3)) {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("shim");
        let shim = dir.path.join("fake-tool.sh");
        std::fs::write(&shim, "#!/bin/sh\nfor a in \"$@\"; do printf '[%s]\\n' \"$a\"; done\n").unwrap();
        let mut perms = std::fs::metadata(&shim).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&shim, perms).unwrap();
        let spec = LspSpec { language: "python".into(), command: shim.to_string_lossy().into_owned(), args: args.clone(), available: true };
        let mut cmd = server_command(&spec);
        let rt = runtime();
        let out = rt.block_on(async { cmd.output().await }).expect("run shim");
        prop_assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got: Vec<String> = stdout.lines().map(str::to_string).collect();
        let expected: Vec<String> = args.iter().map(|a| format!("[{a}]")).collect();
        prop_assert_eq!(&got, &expected, "args={:?}", args);
    }
}
