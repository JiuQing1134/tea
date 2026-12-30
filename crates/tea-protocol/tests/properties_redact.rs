//! Property tests for secret redaction (BUG-005, BUG-006).
//!
//! Public-surface laws over generated inputs. The fixed regression examples
//! stay in `src/redact.rs`; the private heuristics (`env_name_looks_secret`,
//! `env_value_looks_secret`, `value_looks_secret`) are covered by the sibling
//! `src/redact_props.rs` module. Never persist `proptest-regressions/`.

use proptest::prelude::*;
use tea_protocol::{redact_json, redact_secrets, REDACTED};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// `[a-z][a-z0-9]{0,7}` — a benign lowercase identifier (max 8 chars).
fn lower_ident() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9]{0,7}"
}

/// `[a-z]{3,12}` — a plain lowercase word (no digits, far below 20 chars).
fn lower_word() -> impl Strategy<Value = String> {
    "[a-z]{3,12}"
}

/// `snake_case` identifier with optional trailing digit, max 14 chars. With a
/// digit it stays under the 20-char threshold, so it is never token-shaped.
fn snake_ident() -> impl Strategy<Value = String> {
    "[a-z]{2,6}_[a-z]{2,6}[0-9]?"
}

/// Code expressions / identifiers / prose that `redact_secrets` must leave
/// byte-identical: the BUG-005 over-redaction class.
fn benign_line() -> impl Strategy<Value = String> {
    prop_oneof![
        (lower_ident(), lower_ident(), lower_ident()).prop_map(|(a, b, c)| format!("    token: self.{a}.{b}(), // {c}")),
        (lower_ident(), lower_ident()).prop_map(|(a, b)| format!("    password: cfg.{a}.{b}.clone(),")),
        (lower_ident(), lower_ident(), lower_ident()).prop_map(|(a, b, c)| format!("let token = self.{a}.{b}.clone(); // {c}")),
        lower_word().prop_map(|w| format!("token: {w}")),
        lower_word().prop_map(|w| format!("password: \"{w}\"")),
        lower_word().prop_map(|w| format!("secret_key: {w}")),
        snake_ident().prop_map(|s| format!("api_key: \"{s}\"")),
        snake_ident().prop_map(|s| format!("token: {s}")),
        lower_word().prop_map(|w| format!("token = /var/run/tea/{w}.sock")),
        lower_word().prop_map(|w| format!("api_key = ./{w}/token.txt")),
        (lower_ident(), lower_ident()).prop_map(|(a, b)| format!("secret: \"{a}::{b}\"")),
        lower_ident().prop_map(|a| format!("let api_key = config.{a};")),
    ]
}

/// A realistic secret literal together with the exact text it must become
/// when passed through `redact_secrets` on its own.
fn secret_literal() -> impl Strategy<Value = (String, String)> {
    prop_oneof![
        "[A-Za-z0-9]{16,32}".prop_map(|t| (format!("sk-{t}"), REDACTED.to_string())),
        "[A-Za-z0-9]{16,32}".prop_map(|t| (format!("ghp_{t}"), REDACTED.to_string())),
        "[A-Za-z0-9]{12,24}".prop_map(|t| (format!("xoxb-{t}"), REDACTED.to_string())),
        "[A-Z0-9]{16}".prop_map(|t| (format!("AKIA{t}"), REDACTED.to_string())),
        ("[A-Za-z0-9]{10,20}", "[A-Za-z0-9]{12,24}").prop_map(|(p, s)| {
            let jwt = format!("eyJhbGciOiJIUzI1NiJ9.eyJ{p}.{s}");
            (jwt, REDACTED.to_string())
        }),
        "[A-Za-z0-9]{17,29}".prop_map(|t| ("token=Zx9".to_string() + &t, "token=[REDACTED]".to_string())),
        "[A-Za-z0-9]{17,29}".prop_map(|t| ("secret: Zx9".to_string() + &t, "secret: [REDACTED]".to_string())),
        "[A-Za-z0-9]{17,29}".prop_map(|t| (format!("password: \"Zx9{t}\""), "password: \"[REDACTED]\"".to_string())),
        "[A-Za-z0-9]{17,29}".prop_map(|t| (format!("api_key = \"Zx9{t}\""), "api_key = \"[REDACTED]\"".to_string())),
    ]
}

/// Prefix ending in whitespace so a secret at the start is always on a word
/// boundary (the first letter is never `b`, so a prefix can never end in the
/// keyword `bearer ` and consume the first word of the secret literal).
/// Suffix is empty or starts with whitespace.
fn wrap_prose() -> impl Strategy<Value = (String, String)> {
    (
        prop_oneof![Just(String::new()), "[a-df-z][a-z]{0,7} ".prop_map(|s| s.to_string())],
        prop_oneof![Just(String::new()), "[a-z0-9]{1,10}".prop_map(|s| format!(" {s}"))],
    )
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-005: benign identifiers, dotted member chains and code expressions
    /// are never corrupted by redaction.
    #[test]
    fn prop_bug_005_benign_code_and_identifiers_unchanged(line in benign_line()) {
        prop_assert_eq!(redact_secrets(&line), line.clone());
    }

    /// BUG-005: a redacted input is a fixed point of `redact_secrets`, and
    /// bounded by idempotence on arbitrary mixes of prose and secret shapes.
    #[test]
    fn prop_bug_005_redact_secrets_is_idempotent(
        fragments in prop::collection::vec(
            prop_oneof![
                benign_line(),
                secret_literal().prop_map(|(raw, _)| raw),
                "[A-Za-z0-9_.,;:!?\"'()\\[\\]{}=/ -]{1,24}",
                "[A-Za-z0-9]{8,24}".prop_map(|t| format!("Bearer {t}")),
            ],
            0..5,
        ),
        joiner in prop_oneof![Just("\n"), Just(" "), Just("; ")],
    ) {
        let doc = fragments.join(joiner);
        let once = redact_secrets(&doc);
        let twice = redact_secrets(&once);
        prop_assert_eq!(twice, once);
    }

    /// BUG-005: generated known-secret literals are always removed while the
    /// surrounding prose survives untouched.
    #[test]
    fn prop_bug_005_secret_literals_redacted_and_prose_preserved(
        (secret, expected) in secret_literal(),
        (prefix, suffix) in wrap_prose(),
    ) {
        let input = format!("{prefix}{secret}{suffix}");
        let out = redact_secrets(&input);
        let want = format!("{prefix}{expected}{suffix}");
        prop_assert_eq!(&out, &want);
        prop_assert!(out.contains(REDACTED));
    }

    /// BUG-005: `redact_json` scrubs every secret string leaf, keeps benign
    /// string leaves and non-string leaves identical, and is idempotent.
    #[test]
    fn prop_bug_005_redact_json_scrubs_leaves_only(
        fields in prop::collection::vec(
            (lower_ident(), prop_oneof![
                benign_line().prop_map(|s| (s, None)),
                secret_literal().prop_map(|(raw, want)| (raw, Some(want))),
            ]),
            1..6,
        ),
        number in any::<i64>(),
    ) {
        let mut obj = serde_json::Map::new();
        let mut expected: Vec<(String, String)> = Vec::new();
        for (i, (key, (raw, want))) in fields.into_iter().enumerate() {
            let key = format!("{key}_{i}");
            let after = want.clone().unwrap_or_else(|| raw.clone());
            expected.push((key.clone(), after));
            obj.insert(key, serde_json::Value::String(raw));
        }
        obj.insert("n".into(), serde_json::json!(number));
        obj.insert("arr".into(), serde_json::json!([true, "plain text", number]));
        let mut value = serde_json::Value::Object(obj);
        redact_json(&mut value);
        let map = value.as_object().expect("object");
        for (key, want) in &expected {
            prop_assert_eq!(map[key].as_str(), Some(want.as_str()));
        }
        prop_assert_eq!(&map["n"], &serde_json::json!(number));
        prop_assert_eq!(&map["arr"], &serde_json::json!([true, "plain text", number]));
        let snapshot = value.clone();
        redact_json(&mut value);
        prop_assert_eq!(value, snapshot);
    }

    /// BUG-006: an environment-style assignment whose name only *contains*
    /// credential words (MONKEY, TOKENIZERS, PASSWORDS, ...) and/or whose
    /// value is a benign word/path/URL/short token is never redacted.
    #[test]
    fn prop_bug_006_benign_env_assignments_unchanged(
        segments in prop::collection::vec(
            prop_oneof![
                Just("MONKEY".to_string()),
                Just("TOKENIZERS".to_string()),
                Just("KEYBOARD".to_string()),
                Just("KEYRING".to_string()),
                Just("BYPASS".to_string()),
                Just("PASSWORDS".to_string()),
                Just("SECRETS".to_string()),
                Just("TOKENS".to_string()),
                Just("KEYS".to_string()),
                Just("APIKEYS".to_string()),
                Just("TOKENIZED".to_string()),
                Just("CREDENTIALX".to_string()),
                Just("PATH".to_string()),
                Just("VALUE".to_string()),
                Just("DIR".to_string()),
                Just("HOME".to_string()),
                lower_ident(),
            ],
            1..4,
        ),
        value in prop_oneof![
            Just("development".to_string()),
            Just("configuration".to_string()),
            Just("/home/user/.config/key.pem".to_string()),
            Just("C:/Users/me/key.pem".to_string()),
            Just("https://example.com/api".to_string()),
            lower_word(),
            snake_ident(),
        ],
        sep in prop_oneof![Just("_"), Just("-"), Just(".")],
    ) {
        let name = segments.into_iter().collect::<Vec<_>>().join(sep);
        let line = format!("{name}={value}");
        prop_assert_eq!(redact_secrets(&line), line.clone());
    }

    /// BUG-006: credential-labelled key/value shapes with a token-shaped value
    /// are still redacted (the fix must not weaken real redaction).
    #[test]
    fn prop_bug_006_credential_key_with_token_value_is_redacted(
        key in prop_oneof![
            Just("API_KEY".to_string()),
            Just("token".to_string()),
            Just("password".to_string()),
            Just("secret".to_string()),
            Just("access_key".to_string()),
            Just("SECRET_KEY".to_string()),
            Just("OPENAI_API_KEY".to_string()),
            Just("DEEPSEEK_API_KEY".to_string()),
            Just("ANTHROPIC_API_KEY".to_string()),
        ],
        value in prop_oneof![
            "[A-Za-z0-9]{20,32}".prop_map(|t| format!("Zx9{q}", q = &t[3..])),
            "[A-Za-z0-9]{16,24}".prop_map(|t| format!("sk-{t}")),
            "[0-9a-f]{28,36}".prop_map(|t| format!("0123456789abcdef{t}")),
        ],
    ) {
        let line = format!("{key}={value}");
        let out = redact_secrets(&line);
        let want = format!("{key}={REDACTED}");
        prop_assert_eq!(&out, &want);
        prop_assert!(!out.contains(&value));
    }
}

#[test]
fn regression_bug_005_benign_rust_expression_stays_intact() {
    let line = "    token: self.token.clone(),";
    assert_eq!(redact_secrets(line), line);
}

#[test]
fn regression_bug_006_lookalike_env_names_stay_intact() {
    assert_eq!(redact_secrets("TOKENIZERS_PARALLELISM=false"), "TOKENIZERS_PARALLELISM=false");
    assert_eq!(redact_secrets("MONKEY_VALUE=banana_split"), "MONKEY_VALUE=banana_split");
    assert_eq!(redact_secrets("SECRET_KEY=development"), "SECRET_KEY=development");
}
