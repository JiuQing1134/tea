//! Property tests for private shell helpers:
//! - BUG-009 `decode_console_output` (UTF-8 pass-through, GBK decode, no PUA)
//! - BUG-057 `ENV_ALLOWLIST` / `env_is_allowed` / `filtered_env`
//! - BUG-127 `build_shell_command_with` verbatim command passing (no MSVC escaping)
//!
//! Declared from `shell.rs` as `#[cfg(test)] #[path = "shell_props.rs"] mod props;`.

use super::*;
use proptest::prelude::*;

const PUA_LO: char = '\u{E000}';
const PUA_HI: char = '\u{F8FF}';

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

// ---------------------------------------------------------------------------
// BUG-009: decode_console_output
// ---------------------------------------------------------------------------

/// Characters whose GBK (CP936) encoding is a well-known two-byte pair.
#[cfg(windows)]
const GBK_TABLE: &[(&str, [u8; 2])] = &[
    ("中", [0xD6, 0xD0]),
    ("文", [0xCE, 0xC4]),
    ("测", [0xB2, 0xE2]),
    ("试", [0xCA, 0xD4]),
    ("数", [0xCA, 0xFD]),
    ("据", [0xBE, 0xDD]),
    ("你", [0xC4, 0xE3]),
    ("好", [0xBA, 0xC3]),
    ("世", [0xCA, 0xC0]),
    ("界", [0xBD, 0xE7]),
    ("件", [0xBC, 0xFE]),
    ("目", [0xC4, 0xBF]),
    ("录", [0xC2, 0xBC]),
    ("错", [0xB4, 0xED]),
    ("误", [0xCE, 0xF3]),
    ("输", [0xCA, 0xE4]),
    ("出", [0xB3, 0xF6]),
    ("大", [0xB4, 0xF3]),
    ("小", [0xD0, 0xA1]),
    ("一", [0xD2, 0xBB]),
    ("二", [0xB6, 0xFE]),
    ("三", [0xC8, 0xFD]),
    ("读", [0xB6, 0xC1]),
    ("取", [0xC8, 0xA1]),
    ("写", [0xD0, 0xB4]),
    ("入", [0xC8, 0xEB]),
    ("成", [0xB3, 0xC9]),
    ("功", [0xB9, 0xA6]),
    ("失", [0xCA, 0xA7]),
    ("败", [0xB0, 0xDC]),
];

#[cfg(windows)]
#[derive(Debug, Clone)]
struct GbkCase {
    bytes: Vec<u8>,
    /// If the bytes happen to be valid UTF-8, `decode_console_output` prefers
    /// the UTF-8 reading; otherwise this is the code-page reading.
    utf8: Option<String>,
    gbk: String,
}

#[cfg(windows)]
fn gbk_case() -> impl Strategy<Value = GbkCase> {
    (
        prop::collection::vec(any::<usize>(), 1..=10),
        prop::sample::select(vec!["", "echo: ", "ls\r\n"]),
        prop::sample::select(vec!["", " ok", "\r\n", " 中文"]),
        prop::collection::vec(any::<u8>(), 0..=2),
    )
        .prop_map(|(idxs, prefix, suffix, junk)| {
            let mut bytes = prefix.as_bytes().to_vec();
            let mut gbk = prefix.to_string();
            for i in idxs {
                let (ch, pair) = GBK_TABLE[i % GBK_TABLE.len()];
                bytes.extend_from_slice(&pair);
                gbk.push_str(ch);
            }
            gbk.push_str(suffix);
            bytes.extend_from_slice(suffix.as_bytes());
            // Sometimes append invalid bytes so the lossy/PUA fallback is exercised.
            if !junk.is_empty() {
                bytes.extend_from_slice(&junk);
                // The reference for the invalid-junk shape is rebuilt in the test
                // via decode_with_codepage; keep `gbk` only for the clean shape.
            }
            let utf8 = std::str::from_utf8(&bytes).ok().map(str::to_string);
            GbkCase { bytes, utf8, gbk }
        })
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_009_decode_console_output_preserves_utf8_and_never_emits_pua(bytes in prop::collection::vec(any::<u8>(), 0..=64)) {
        let out = decode_console_output(&bytes);
        match std::str::from_utf8(&bytes) {
            Ok(s) => prop_assert_eq!(&out, s, "valid UTF-8 must pass through unchanged"),
            Err(_) => {
                let lossy = String::from_utf8_lossy(&bytes).into_owned();
                // A PUA codepoint can only survive if the input literally
                // encoded it in valid UTF-8 bytes (the lossy fallback path).
                // Any other PUA comes from a mis-decoded legacy code page.
                prop_assert!(!out.chars().any(|c| (PUA_LO..=PUA_HI).contains(&c)) || out == lossy, "PUA codepoint leaked from a failed legacy decode: {:?}", out);
                #[cfg(not(windows))]
                prop_assert_eq!(&out, &lossy);
                #[cfg(windows)]
                prop_assert!(!looks_misdecoded(&out) || out == lossy, "misdecoded output must be the lossy fallback: {:?}", out);
            }
        }
    }
}

#[cfg(windows)]
proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_009_decode_console_output_gbk_matches_reference(case in gbk_case()) {
        let out = decode_console_output(&case.bytes);
        // Preferred rule: valid UTF-8 bytes are returned verbatim.
        if let Some(utf8) = &case.utf8 {
            prop_assert_eq!(&out, utf8);
            return Ok(());
        }
        let cps = windows_console_codepages();
        let first_legacy = cps.iter().copied().find(|cp| *cp != 0 && *cp != 65001);
        if first_legacy == Some(936) {
            match decode_with_codepage(&case.bytes, 936) {
                Some(text) if !looks_misdecoded(&text) => prop_assert_eq!(&out, &text, "bytes={:02X?}", case.bytes),
                _ => prop_assert_eq!(&out, &String::from_utf8_lossy(&case.bytes).into_owned()),
            }
        } else {
            // Host console/OEM/ANSI code pages do not include CP936; the decoder
            // must still never panic or emit PUA for Chinese bytes.
            prop_assert!(!out.chars().any(|c| (PUA_LO..=PUA_HI).contains(&c)));
        }
    }

    #[test]
    fn prop_bug_009_decode_console_output_gbk_clean_text_roundtrips(case in gbk_case()) {
        // Restrict to clean shapes (valid GBK text with ASCII prefix/suffix and
        // no random junk) where the code page round trip is exact.
        if case.utf8.is_some() {
            return Ok(());
        }
        let cps = windows_console_codepages();
        if cps.iter().copied().find(|cp| *cp != 0 && *cp != 65001) != Some(936) {
            return Ok(());
        }
        if decode_with_codepage(&case.bytes, 936).as_deref() != Some(case.gbk.as_str()) {
            // Random junk was appended; not a clean GBK string.
            return Ok(());
        }
        prop_assert_eq!(decode_console_output(&case.bytes), case.gbk);
    }
}

// ---------------------------------------------------------------------------
// BUG-057: shell environment allowlist
// ---------------------------------------------------------------------------

/// Variables the corporate/cache fix must pass through.
const PROXY_CA_INDEX_GIT: &[&str] = &[
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "PIP_INDEX_URL",
    "PIP_EXTRA_INDEX_URL",
    "PIP_TRUSTED_HOST",
    "PIP_CERT",
    "UV_INDEX_URL",
    "GIT_SSL_CAINFO",
    "GIT_PROXY_COMMAND",
    "GIT_SSH_COMMAND",
    "GIT_ASKPASS",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

fn ref_env_allowed(key: &str) -> bool {
    ENV_ALLOWLIST.iter().any(|a| if cfg!(windows) { a.eq_ignore_ascii_case(key) } else { *a == key })
}

fn env_key() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => prop::sample::select(ENV_ALLOWLIST.to_vec()).prop_map(str::to_string),
        2 => (prop::sample::select(PROXY_CA_INDEX_GIT.to_vec()), any::<bool>()).prop_map(|(k, upper)| if upper { k.to_ascii_uppercase() } else { k.to_string() }),
        3 => (
            prop::sample::select(vec!["TEA", "DEEPSEEK", "OPENAI", "ANTHROPIC", "AWS", "GITHUB", "NPM", "HF", "MY_APP"]),
            prop::sample::select(vec!["_API_KEY", "_AUTH_TOKEN", "_SECRET", "_PASSWORD", "_SECRET_ACCESS_KEY", "_TOKEN", "_APIKEY"]),
            prop::sample::select(vec!["", "_V2", "_PROD"]),
        )
            .prop_map(|(a, b, c)| format!("{a}{b}{c}")),
        2 => prop::collection::vec(prop::sample::select(vec!["FOO", "bar", "PROXY", "git", "ssl", "Cert", "X1", "home"]), 1..=3).prop_map(|parts| parts.join("_")),
    ]
}

fn env_value() -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(vec!["http://p:8080", "x", "1", "", "/etc/ca.pem", "a b", "中文", "-"]), 1..=4).prop_map(|v| v.concat())
}

fn env_map() -> impl Strategy<Value = Vec<(String, String)>> {
    // Deduplicate keys (an env map cannot contain the same key twice).
    prop::collection::vec((env_key(), env_value()), 0..=10).prop_map(|pairs| {
        let mut out: Vec<(String, String)> = Vec::new();
        for (k, v) in pairs {
            if !out.iter().any(|(existing, _)| existing == &k) {
                out.push((k, v));
            }
        }
        out
    })
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_057_filtered_env_keeps_exactly_allowlisted_vars(vars in env_map()) {
        for (k, _) in &vars {
            prop_assert_eq!(env_is_allowed(k), ref_env_allowed(k), "key={:?}", k);
        }
        let kept = filtered_env(vars.iter().cloned());
        let expected: Vec<(String, String)> = vars.iter().filter(|(k, _)| ref_env_allowed(k)).cloned().collect();
        prop_assert_eq!(kept, expected, "vars={:?}", vars);
    }

    #[test]
    fn prop_bug_057_proxy_ca_index_git_vars_always_pass(key in prop::sample::select(PROXY_CA_INDEX_GIT.to_vec())) {
        prop_assert!(ref_env_allowed(key), "{key} must be on the allowlist");
        prop_assert!(env_is_allowed(key), "{key} must pass the shell env filter");
    }

    #[test]
    fn prop_bug_057_secret_like_vars_never_pass(
        prefix in prop::sample::select(vec!["TEA", "DEEPSEEK", "OPENAI", "ANTHROPIC", "AWS", "GITHUB", "NPM", "HF", "MY_APP", "RANDOM"]),
        suffix in prop::sample::select(vec!["_API_KEY", "_AUTH_TOKEN", "_SECRET", "_PASSWORD", "_SECRET_ACCESS_KEY", "_TOKEN", "_APIKEY"]),
        extra in prop::sample::select(vec!["", "_V2", "_PROD"]),
    ) {
        let key = format!("{prefix}{suffix}{extra}");
        prop_assert!(!env_is_allowed(&key), "secret-like env var {key} must be dropped");
        let kept = filtered_env(vec![(key.clone(), "super-secret".to_string()), ("HTTPS_PROXY".to_string(), "http://p:8080".to_string())]);
        prop_assert!(!kept.iter().any(|(k, _)| k == &key), "secret-like {key} leaked into the filtered env");
        prop_assert!(kept.iter().any(|(k, _)| k == "HTTPS_PROXY"));
    }

    #[test]
    fn prop_bug_057_allowlist_contains_no_credential_like_names(name in prop::sample::select(ENV_ALLOWLIST.to_vec())) {
        let up = name.to_ascii_uppercase();
        for banned in ["KEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL", "PASSWD"] {
            prop_assert!(!up.contains(banned), "allowlist entry {name} looks credential-like ({banned})");
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-127: the command string reaches cmd /C (or sh -c) verbatim — no
// MSVC-style escaping of quotes or backslashes.
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_127_shell_command_line_is_passed_verbatim(
        command in prop::collection::vec(prop::sample::select(vec![
            "echo", " ", "\"hi there\"", "\\", "&", "|", "^", "%PATH%", "$(x)", "中文", "😀", "a;b", "'q'", ">out", "\n", "\t", "C:\\tmp\\x",
        ]), 0..=10)
            .prop_map(|parts| parts.concat()),
    ) {
        let ws = std::path::Path::new(if cfg!(windows) { r"C:\tea_prop_shell_ws" } else { "/tea_prop_shell_ws" });
        let cmd = build_shell_command_with(&command, ws, ws, crate::sandbox::SandboxMode::None);
        let std_cmd = cmd.as_std();
        let program = std_cmd.get_program().to_string_lossy().to_ascii_lowercase();
        let args: Vec<String> = std_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        if cfg!(windows) {
            prop_assert!(program == "cmd" || program == "cmd.exe", "program={program:?}");
            // raw_arg("/C") + raw_arg(command): the args vector exposes the raw
            // values verbatim, with no escaping added to the command.
            prop_assert_eq!(args.len(), 2, "args={:?}", args);
            prop_assert_eq!(&args[0], "/C");
            prop_assert_eq!(&args[1], &command, "command must be passed verbatim as one raw arg");
        } else {
            prop_assert_eq!(program, "sh");
            prop_assert_eq!(args, vec!["-c".to_string(), command.clone()]);
        }
    }
}

#[cfg(windows)]
mod windows_exec {
    use super::*;
    use std::process::Stdio;

    fn word() -> impl Strategy<Value = &'static str> {
        prop::sample::select(vec!["alpha", "beta", "x-1", "a.b", "Z9", "hello", "one two"])
    }

    /// (command, expected stdout lines)
    fn quoted_echo() -> impl Strategy<Value = (String, Vec<String>)> {
        (word(), word(), 0usize..5).prop_map(|(w1, w2, kind)| match kind {
            0 => (format!("echo \"{w1} {w2}\""), vec![format!("\"{w1} {w2}\"")]),
            1 => (format!("echo \"{w1}\" & echo \"{w2} {w1}\""), vec![format!("\"{w1}\""), format!("\"{w2} {w1}\"")]),
            2 => (format!("echo {w1} \"{w2}\""), vec![format!("{w1} \"{w2}\"")]),
            3 => (format!("echo \"{w1}\\\""), vec![format!("\"{w1}\\\"")]),
            _ => (format!("echo \"{w1}\\{w2}\""), vec![format!("\"{w1}\\{w2}\"")]),
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 16, max_shrink_iters: 1_024, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() })]

        #[test]
        fn prop_bug_127_quoted_windows_command_reaches_cmd_unescaped((command, expected) in quoted_echo()) {
            let dir = std::env::temp_dir().join(format!("tea_prop_shell127_{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let mut cmd = build_shell_command_with(&command, &dir, &dir, crate::sandbox::SandboxMode::None);
            cmd.current_dir(&dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
            let out = rt.block_on(cmd.output()).expect("spawn cmd");
            prop_assert!(out.status.success(), "cmd failed: {:?}", out);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let got: Vec<String> = stdout.lines().map(|l| l.trim_end_matches(' ').to_string()).collect();
            prop_assert_eq!(&got, &expected, "command {:?} produced {:?}", command, stdout);
        }
    }
}
