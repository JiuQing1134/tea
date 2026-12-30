//! Property tests for the private redaction heuristics (BUG-005, BUG-006).
//!
//! Declared from `redact.rs` as `#[cfg(test)] #[path = "redact_props.rs"] mod props;`
//! so the module can exercise `env_name_looks_secret`, `env_value_looks_secret`
//! and `value_looks_secret` directly. Public-surface properties live in
//! `tests/properties_redact.rs`.

use super::*;
use proptest::prelude::*;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

const CRED_SEGMENTS: &[&str] = &["KEY", "APIKEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "CREDENTIALS"];

const NEAR_MISS_SEGMENTS: &[&str] =
    &["MONKEY", "TOKENIZERS", "KEYBOARD", "KEYRING", "BYPASS", "PASSWORDS", "SECRETS", "TOKENS", "KEYS", "APIKEYS", "CREDENTIALX", "TOKENIZED", "KEYS2"];

fn cred_word() -> impl Strategy<Value = String> {
    prop::sample::select(CRED_SEGMENTS).prop_map(|w| w.to_string())
}

fn segment() -> impl Strategy<Value = String> {
    prop_oneof![
        cred_word(),
        cred_word().prop_map(|w| w.to_ascii_lowercase()),
        prop::sample::select(NEAR_MISS_SEGMENTS).prop_map(|w| w.to_string()),
        "[A-Za-z0-9]{1,8}",
    ]
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-006: an env name is credential-like iff one of its whole
    /// `_`/`-`/`.`-separated segments equals a credential word (any case);
    /// prefix/suffix containment (MONKEY, TOKENIZERS, PASSWORDS) never matches.
    #[test]
    fn prop_bug_006_env_name_is_whole_segment_match(
        segments in prop::collection::vec(segment(), 1..5),
        sep in prop_oneof![Just("_"), Just("-"), Just("."), Just(":")],
    ) {
        let name = segments.join(sep);
        let expected = segments.iter().any(|s| CRED_SEGMENTS.iter().any(|w| s.eq_ignore_ascii_case(w)));
        prop_assert_eq!(env_name_looks_secret(&name), expected, "name={:?}", name);
        prop_assert_eq!(env_name_looks_secret(&name.to_ascii_uppercase()), expected, "name={:?}", name);
        prop_assert_eq!(env_name_looks_secret(&name.to_ascii_lowercase()), expected, "name={:?}", name);
    }

    /// BUG-006: concatenating letters onto a credential word never turns the
    /// combined token into a credential segment unless it is itself listed.
    #[test]
    fn prop_bug_006_env_name_substring_containment_never_matches(
        word in cred_word(),
        glue in prop_oneof![Just(""), Just("_"), Just("-")],
        tail in prop_oneof![Just("S"), Just("IZERS"), Just("ED"), Just("X"), Just("2"), Just("_VALUE")],
        prefix in prop_oneof![Just(""), Just("MY"), Just("MON"), Just("X_")],
    ) {
        let name = format!("{prefix}{word}{glue}{tail}");
        let expected = CRED_SEGMENTS.iter().any(|w| name.split(|c: char| !c.is_ascii_alphanumeric()).any(|seg| seg.eq_ignore_ascii_case(w)));
        prop_assert_eq!(env_name_looks_secret(&name), expected, "name={:?}", name);
    }

    /// BUG-006: only token-shaped values (known prefix, JWT, 32+ hex, or a
    /// high-entropy mix of character classes) count as secrets for a
    /// credential-named env var; words, paths and URLs never do.
    #[test]
    fn prop_bug_006_env_value_classification(
        case in prop_oneof![
            // Benign classes (expected: not a secret).
            "[a-z]{1,24}".prop_map(|v| (v, false)),
            "[a-z][a-z0-9]{0,9}".prop_map(|v| (v, false)),
            "[a-z]{2,6}_[a-z0-9]{2,6}".prop_map(|v| (v, false)),
            "[a-z]{2,8}".prop_map(|v| (format!("/home/user/{v}/key.pem"), false)),
            "[a-z]{2,8}".prop_map(|v| (format!("C:/Users/me/{v}.pem"), false)),
            "[a-z]{2,10}".prop_map(|v| (format!("https://example.com/{v}"), false)),
            "[a-z]{2,8}".prop_map(|v| (format!("./{v}/token"), false)),
            "[a-z]{2,8}".prop_map(|v| (format!("~/.ssh/{v}"), false)),
            // Secret classes (expected: secret).
            ("(sk-|ghp_|xoxb-|AKIA|AIza|github_pat_|glpat-|hf_|npm_)", "[A-Za-z0-9]{12,30}").prop_map(|(p, t)| (format!("{p}{t}"), true)),
            ("[A-Za-z0-9]{10,20}", "[A-Za-z0-9]{12,24}")
                .prop_map(|(p, s)| (format!("eyJhbGciOiJIUzI1NiJ9.eyJ{p}.{s}"), true)),
            "[0-9a-f]{32,64}".prop_map(|v| (v, true)),
            "[A-Za-z0-9]{17,37}".prop_map(|v| (format!("Zx9{v}"), true)),
            "[A-Z0-9]{16,24}".prop_map(|v| (format!("AB12{v}"), true)),
            "[0-9]{16,24}".prop_map(|v| (v, true)),
            "[!@#%^&*]{2,8}".prop_map(|v| (format!("abcDEFghij{v}"), true)),
        ],
    ) {
        let (value, expected) = case;
        prop_assert_eq!(env_value_looks_secret(&value), expected, "value={:?}", value);
    }

    /// BUG-005: ordinary values after a credential key (identifiers, dotted
    /// member chains, paths, quoted strings, already-redacted markers) are
    /// never classified as secret.
    #[test]
    fn prop_bug_005_value_looks_secret_rejects_benign_values(
        case in prop_oneof![
            "[a-z]{1,8}".prop_map(|v| v),
            "[a-z]{1,6}_[a-z0-9]{1,6}".prop_map(|v| v),
            "[a-z]{3,12}".prop_map(|v| v),
            "[a-z]{2,6}_[a-z]{2,6}[0-9]?".prop_map(|v| v),
            "[a-z]{2,8}".prop_map(|v| format!("/var/run/tea/{v}.sock")),
            "[a-z]{2,8}".prop_map(|v| format!("./{v}/token.txt")),
            "[a-z]{1,6}".prop_map(|v| format!("../{v}/key.pem")),
            ("[a-z]{1,6}", "[a-z]{1,6}").prop_map(|(a, b)| format!("self.{a}.{b}.clone()")),
            ("[a-z]{1,6}", "[a-z]{1,6}").prop_map(|(a, b)| format!("cfg.{a}.{b}")),
            "[a-z]{3,10}".prop_map(|v| format!("\"{v}\"")),
            "[a-z]{1,8}".prop_map(|v| format!("{REDACTED}{v}")),
        ],
    ) {
        prop_assert!(!value_looks_secret(&case), "value={:?} must not look secret", case);
    }

    /// BUG-005: known-prefix tokens, JWTs, digit runs and high-entropy
    /// literals after a credential key always count as secrets.
    #[test]
    fn prop_bug_005_value_looks_secret_accepts_token_shapes(
        case in prop_oneof![
            "[A-Za-z0-9]{12,30}".prop_map(|t| format!("sk-{t}")),
            "[A-Za-z0-9]{12,30}".prop_map(|t| format!("ghp_{t}")),
            ("[A-Za-z0-9]{10,20}", "[A-Za-z0-9]{12,24}").prop_map(|(p, s)| format!("eyJhbGciOiJIUzI1NiJ9.eyJ{p}.{s}")),
            "[0-9]{8,16}".prop_map(|t| t),
            "[A-Za-z0-9]{17,29}".prop_map(|t| format!("Zx9{t}")),
            "[A-Za-z]{18,30}".prop_map(|t| format!("Ab{t}")),
        ],
    ) {
        prop_assert!(value_looks_secret(&case), "value={:?} must look secret", case);
    }
}
