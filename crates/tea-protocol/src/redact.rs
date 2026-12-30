//! Secret redaction for events, tool output and logs (Phase 5 / D7).
//!
//! Pattern-based and dependency-free: well-known token prefixes (`sk-…`,
//! `ghp_…`, `AKIA…`), `Bearer` tokens, JWTs, PEM private keys, `key=value`
//! style assignments (`api_key=…`, `password: …`, `token=…`, …), plus literal
//! values of secret-looking environment variables (e.g. `DEEPSEEK_API_KEY`).
//! Anything matched is replaced with `[REDACTED]`.

use serde_json::Value;

pub const REDACTED: &str = "[REDACTED]";

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
}

fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Replace `-----BEGIN ... PRIVATE KEY-----` bodies with `[REDACTED]`.
fn redact_pem(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(begin) = rest.find("-----BEGIN ") {
        let after_begin = &rest[begin..];
        let Some(line_end_rel) = after_begin.find('\n') else {
            // No newline anywhere after the BEGIN marker. A single-line
            // `-----BEGIN ... PRIVATE KEY----- <body>` blob still carries a
            // private key: redact everything after the header instead of
            // copying it verbatim.
            if let Some(close_rel) = after_begin[5..].find("-----").map(|i| i + 5) {
                let header = &after_begin[..close_rel + 5];
                if header.contains("PRIVATE KEY") {
                    out.push_str(&rest[..begin]);
                    out.push_str(header);
                    out.push_str(REDACTED);
                    return out;
                }
            }
            out.push_str(rest);
            return out;
        };
        let header = &after_begin[..line_end_rel];
        if !header.contains("PRIVATE KEY") {
            // Not a private-key block; copy up to and including this line and continue.
            out.push_str(&rest[..begin + line_end_rel + 1]);
            rest = &rest[begin + line_end_rel + 1..];
            continue;
        }
        out.push_str(&rest[..begin]);
        out.push_str(header);
        out.push('\n');
        let body_start = begin + line_end_rel + 1;
        let body_and_after = &rest[body_start..];
        if let Some(end) = body_and_after.find("-----END ") {
            // Only the first line of the END marker is needed; find its line end.
            let end_line = body_and_after[end..].find('\n').map(|n| end + n + 1).unwrap_or(body_and_after.len());
            out.push_str(REDACTED);
            out.push('\n');
            out.push_str(&body_and_after[end..end_line]);
            rest = &body_and_after[end_line..];
        } else {
            out.push_str(REDACTED);
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// Replace tokens with well-known secret prefixes (and JWT-shaped tokens).
fn redact_prefixed_tokens(input: &str) -> String {
    let prefixes: &[&str] =
        &["sk-", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "xoxb-", "xoxp-", "xoxa-", "xoxr-", "glpat-", "hf_", "npm_", "AKIA", "AIza"];
    let bytes = input.as_bytes();
    let mut out: String = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut last_copied = 0usize;
    while i < bytes.len() {
        // Word-boundary start: previous char must not be alphanumeric/underscore.
        let boundary = i == 0 || !is_word_char(bytes[i - 1]);
        if boundary {
            let mut matched = false;
            for p in prefixes {
                let pb = p.as_bytes();
                if bytes[i..].starts_with(pb) {
                    let min_after = 12;
                    let mut j = i + pb.len();
                    while j < bytes.len() && is_token_char(bytes[j]) {
                        j += 1;
                    }
                    if j - (i + pb.len()) >= min_after {
                        out.push_str(&input[last_copied..i]);
                        out.push_str(REDACTED);
                        last_copied = j;
                        i = j;
                        matched = true;
                        break;
                    }
                }
            }
            if matched {
                continue;
            }
            // JWT: three dot-separated base64url segments starting with `eyJ`.
            if bytes[i..].starts_with(b"eyJ") {
                let mut j = i;
                while j < bytes.len() && is_token_char(bytes[j]) {
                    j += 1;
                }
                let token = &input[i..j];
                let dots = token.matches('.').count();
                if dots == 2 && token.len() >= 40 && token.split('.').nth(1).unwrap_or("").starts_with("eyJ") {
                    out.push_str(&input[last_copied..i]);
                    out.push_str(REDACTED);
                    last_copied = j;
                    i = j;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.push_str(&input[last_copied..]);
    out
}

/// Replace the token after `Bearer ` (case-insensitive).
fn redact_bearer(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut last = 0usize;
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find("bearer ") {
        let kw = search + rel;
        let boundary = kw == 0 || !is_word_char(bytes[kw - 1]);
        let val_start = kw + "bearer ".len();
        let mut j = val_start;
        while j < bytes.len() && (is_token_char(bytes[j]) || bytes[j] == b'~') {
            j += 1;
        }
        let val_len = j - val_start;
        if boundary && val_len >= 8 && !input[val_start..j].starts_with(REDACTED) {
            out.push_str(&input[last..val_start]);
            out.push_str(REDACTED);
            last = j;
            search = j;
        } else {
            search = kw + "bearer ".len();
        }
    }
    out.push_str(&input[last..]);
    out
}

/// Well-known secret-token prefixes (matches [`redact_prefixed_tokens`], plus
/// `sk_` for Stripe-style keys).
const SECRET_PREFIXES: &[&str] =
    &["sk-", "sk_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "xoxb-", "xoxp-", "xoxa-", "xoxr-", "glpat-", "hf_", "npm_", "AKIA", "AIza"];

fn starts_with_secret_prefix(v: &str) -> bool {
    let bytes = v.as_bytes();
    SECRET_PREFIXES.iter().any(|p| {
        let pb = p.as_bytes();
        if !bytes.starts_with(pb) {
            return false;
        }
        let rest = &bytes[pb.len()..];
        if rest.len() < 12 || !rest.iter().all(|&b| is_token_char(b)) {
            return false;
        }
        // `sk_` also starts ordinary snake_case identifiers; real Stripe-style
        // keys carry digits after the prefix.
        *p != "sk_" || rest.iter().any(|b| b.is_ascii_digit())
    })
}

fn is_jwt_like(v: &str) -> bool {
    if v.len() < 40 || !v.starts_with("eyJ") || !v.bytes().all(is_token_char) {
        return false;
    }
    let mut parts = v.split('.');
    let (Some(header), Some(payload), Some(sig), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !header.is_empty() && payload.starts_with("eyJ") && !sig.is_empty()
}

fn looks_like_path_or_url(v: &str) -> bool {
    if v.contains("://") || v.contains('\\') || v.starts_with('/') || v.starts_with("./") || v.starts_with("../") || v.starts_with('~') {
        return true;
    }
    let b = v.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

/// Heuristic for values appearing after credential-like keys. Real secrets are
/// token-shaped (known prefix, JWT, or a high-entropy literal); source-code
/// expressions (`self.token.clone()`), dotted member chains, paths, plain
/// identifiers and ordinary words are not secrets and must be left intact.
fn value_looks_secret(v: &str) -> bool {
    let len = v.len();
    if len < 6 || v.starts_with(REDACTED) || v.contains(REDACTED) {
        return false;
    }
    if !v.bytes().all(|b| b.is_ascii_graphic()) {
        return false;
    }
    // Code expressions and non-string literals never qualify.
    if v.contains("::")
        || v.contains("self.")
        || v.contains("cfg.")
        || v.bytes().any(|b| matches!(b, b'(' | b')' | b'{' | b'}' | b'[' | b']' | b';' | b',' | b':' | b'"' | b'\'' | b'`' | b'<' | b'>'))
    {
        return false;
    }
    if starts_with_secret_prefix(v) || is_jwt_like(v) {
        return true;
    }
    if looks_like_path_or_url(v) {
        return false;
    }
    // Dotted member chains (`self.token.clone`, `config.api_key`) and version
    // strings are not secrets.
    if v.contains('.') {
        return false;
    }
    let has_lower = v.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = v.bytes().any(|b| b.is_ascii_uppercase());
    let has_digit = v.bytes().any(|b| b.is_ascii_digit());
    let has_symbol = v.bytes().any(|b| !b.is_ascii_alphanumeric() && !matches!(b, b'_' | b'-'));
    let has_separator = v.bytes().any(|b| matches!(b, b'_' | b'-'));
    if !has_digit {
        // Plain identifiers / English words are never secrets; only long
        // mixed-case random strings are.
        return len >= 20 && has_lower && has_upper;
    }
    if !has_lower && !has_upper {
        // Digits only (numeric passwords/PINs), when long enough.
        return len >= 8;
    }
    if !has_upper && !has_symbol && has_separator && len < 20 {
        // Lowercase snake_case/kebab-case identifiers such as `my_var2` are not
        // secrets; real tokens use a known prefix (handled above) or mixed
        // character classes.
        return false;
    }
    // Letters + digits: short values need some length or an extra symbol class
    // to stand out from identifiers such as `sha256` / `base64`.
    len >= 7 || has_symbol
}

/// Replace values in `key = value` / `key: value` / `"key": "value"` shapes
/// where the key looks like a credential name.
fn redact_key_values(input: &str) -> String {
    const KEYS: &[&str] = &[
        "api_key",
        "apikey",
        "api-key",
        "access_key",
        "secret_key",
        "client_secret",
        "private_key",
        "deepseek_api_key",
        "openai_api_key",
        "anthropic_api_key",
        "authorization",
        "password",
        "passwd",
        "token",
        "secret",
    ];
    let lower = input.to_ascii_lowercase();
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        // Never slice inside a multi-byte UTF-8 character (e.g. CJK text).
        if !input.is_char_boundary(i) {
            i += 1;
            continue;
        }
        let boundary = i == 0 || !is_word_char(bytes[i - 1]);
        if !boundary {
            i += 1;
            continue;
        }
        let mut found: Option<(&str, usize)> = None;
        for k in KEYS {
            if lower[i..].starts_with(k) {
                let end = i + k.len();
                // Key must end on a boundary (e.g. not `tokenizer`).
                if end < bytes.len() && is_word_char(bytes[end]) {
                    continue;
                }
                found = Some((k, end));
                break;
            }
        }
        let Some((_, p)) = found else {
            i += 1;
            continue;
        };
        // Optional closing quote after the key, then whitespace, then `:` or `=`.
        let mut q = p;
        while q < bytes.len() && matches!(bytes[q], b'"' | b'\'' | b' ' | b'\t') {
            q += 1;
        }
        if q >= bytes.len() || !matches!(bytes[q], b':' | b'=') {
            i = p;
            continue;
        }
        let mut v = q + 1;
        // Skip `:=` / `==` style leftovers and whitespace.
        while v < bytes.len() && matches!(bytes[v], b' ' | b'\t' | b'=') {
            v += 1;
        }
        let quote = if v < bytes.len() && matches!(bytes[v], b'"' | b'\'') {
            let qc = bytes[v];
            v += 1;
            Some(qc)
        } else {
            None
        };
        let val_start = v;
        let (e, quoted_ok) = match quote {
            Some(qc) => {
                // Quoted literal: scan to the matching closing quote on the same
                // line, so symbols like `!` inside the string stay part of the
                // value.
                let mut e = val_start;
                let mut escaped = false;
                while e < bytes.len() {
                    let b = bytes[e];
                    if b == b'\n' || b == b'\r' {
                        break;
                    }
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == qc {
                        break;
                    }
                    e += 1;
                }
                (e, e < bytes.len() && bytes[e] == qc)
            }
            None => {
                // Bare value: up to whitespace or a structural delimiter. Keeping
                // `self.token.clone(` in one piece lets the value check reject
                // the whole code expression instead of leaving `()` behind.
                let mut e = val_start;
                while e < bytes.len() {
                    let b = bytes[e];
                    if b.is_ascii_whitespace() || matches!(b, b',' | b';' | b')' | b']' | b'}' | b'[' | b'{' | b'"' | b'\'' | b'<' | b'>' | b'`') {
                        break;
                    }
                    e += 1;
                }
                // Keep trailing sentence punctuation outside the redacted span.
                while e > val_start && matches!(bytes[e - 1], b'.' | b':' | b'?' | b'!') {
                    e -= 1;
                }
                (e, true)
            }
        };
        let value = &input[val_start..e];
        if e > val_start && quoted_ok && value_looks_secret(value) && !value.starts_with(REDACTED) {
            out.push_str(&input[last..val_start]);
            out.push_str(REDACTED);
            last = e;
            i = e;
        } else {
            i = p;
        }
    }
    out.push_str(&input[last..]);
    out
}

/// Whether an environment variable name is credential-like. Only whole
/// `_`-separated segments count, so `OPENAI_API_KEY`, `AUTH_TOKEN` and
/// `SECRET_KEY` match while `MONKEY_*` and `TOKENIZERS_*` do not.
fn env_name_looks_secret(name: &str) -> bool {
    const WORDS: &[&str] = &["KEY", "APIKEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "CREDENTIALS"];
    name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|seg| !seg.is_empty()).any(|seg| WORDS.iter().any(|w| seg.eq_ignore_ascii_case(w)))
}

/// Whether the value of a credential-like environment variable actually looks
/// like a secret rather than a benign word (`development`), path or URL.
fn env_value_looks_secret(v: &str) -> bool {
    let len = v.len();
    if len < 12 || v.starts_with(REDACTED) {
        return false;
    }
    if !v.bytes().all(|b| b.is_ascii_graphic()) {
        return false;
    }
    if starts_with_secret_prefix(v) || is_jwt_like(v) {
        return true;
    }
    if looks_like_path_or_url(v) {
        return false;
    }
    let has_lower = v.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = v.bytes().any(|b| b.is_ascii_uppercase());
    let has_digit = v.bytes().any(|b| b.is_ascii_digit());
    let has_symbol = v.bytes().any(|b| !b.is_ascii_alphanumeric() && !matches!(b, b'_'));
    // 32+ hex characters (API keys, hashes) are secrets even if letter-only.
    if len >= 32 && v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    // Pure-lowercase words and identifiers (`development`, `my_dev_value`) are
    // not secrets regardless of length.
    if !has_upper && !has_digit {
        return false;
    }
    if !has_digit && !has_symbol {
        return len >= 20 && has_lower && has_upper;
    }
    if !has_lower && !has_upper {
        return len >= 16;
    }
    if len >= 20 {
        return true;
    }
    let classes = has_lower as u8 + has_upper as u8 + has_digit as u8 + has_symbol as u8;
    classes >= 3
}

/// Replace literal values of secret-looking environment variables.
fn redact_env_values(input: &str) -> String {
    let mut out = input.to_string();
    for (k, v) in std::env::vars() {
        if !env_name_looks_secret(&k) || !env_value_looks_secret(&v) {
            continue;
        }
        if out.contains(&v) {
            out = out.replace(&v, REDACTED);
        }
    }
    out
}

/// Redact secrets from free text (logs, tool output, model-visible content).
pub fn redact_secrets(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let s = redact_pem(text);
    let s = redact_prefixed_tokens(&s);
    let s = redact_bearer(&s);
    let s = redact_key_values(&s);
    redact_env_values(&s)
}

/// Redact all string values recursively inside a JSON value.
pub fn redact_json(value: &mut Value) {
    match value {
        Value::String(s) => {
            let r = redact_secrets(s);
            if r != *s {
                *s = r;
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_json(item);
            }
        }
        Value::Object(map) => {
            for (_k, v) in map.iter_mut() {
                redact_json(v);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_prefixed_tokens() {
        let text = "key openai sk-abcdef0123456789ABCDEF end; gh ghp_1234567890abcdefXYZ; aws AKIAIOSFODNN7EXAMPLE";
        let out = redact_secrets(text);
        assert!(!out.contains("sk-abcdef"), "{out}");
        assert!(!out.contains("ghp_1234"), "{out}");
        assert!(!out.contains("AKIAIOSF"), "{out}");
        assert_eq!(out.matches(REDACTED).count(), 3, "{out}");
        assert!(out.contains("key openai") && out.contains(" end;"), "{out}");
        // Short/non-secret words are untouched.
        assert_eq!(redact_secrets("task-management and disk-usage"), "task-management and disk-usage");
    }

    #[test]
    fn redacts_single_line_pem_blob_without_newline() {
        let blob = "-----BEGIN PRIVATE KEY----- MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7";
        let out = redact_secrets(&format!("leaked: {blob}"));
        assert!(out.contains("-----BEGIN PRIVATE KEY-----"), "{out}");
        assert!(out.contains(REDACTED), "{out}");
        assert!(!out.contains("MIIEvQIBADAN"), "single-line PEM body must not survive redaction: {out}");
        // A non-private certificate line without a newline is left as-is.
        let cert = "-----BEGIN CERTIFICATE----- MIIB";
        assert_eq!(redact_secrets(cert), cert);
    }

    #[test]
    fn redacts_bearer_jwt_and_pem() {
        let out = redact_secrets("Authorization: Bearer abcdef1234567890");
        assert!(out.contains("Bearer [REDACTED]"), "{out}");
        assert!(!out.contains("abcdef1234567890"));

        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let out2 = redact_secrets(&format!("token is {jwt} ok"));
        assert!(!out2.contains("eyJhbGci"), "{out2}");
        assert!(out2.contains(REDACTED));

        let pem = "before\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA1234567890\nabcdef\n-----END RSA PRIVATE KEY-----\nafter";
        let out3 = redact_secrets(pem);
        assert!(out3.contains("-----BEGIN RSA PRIVATE KEY-----"), "{out3}");
        assert!(out3.contains("-----END RSA PRIVATE KEY-----"), "{out3}");
        assert!(!out3.contains("MIIEowIBAAKCAQEA"), "{out3}");
        assert!(out3.contains(REDACTED));
    }

    #[test]
    fn redacts_key_value_shapes_and_keeps_prose() {
        let out = redact_secrets("DEEPSEEK_API_KEY=sk_test_1234567890abcdef\npassword: hunter2\napi_key=\"abc123def456\"\ntoken: configuration\n");
        assert!(out.contains("DEEPSEEK_API_KEY=[REDACTED]"), "{out}");
        assert!(!out.contains("sk_test_1234567890abcdef"), "{out}");
        assert!(out.contains("password: [REDACTED]"), "{out}");
        assert!(out.contains("api_key=\"[REDACTED]\""), "{out}");
        assert!(out.contains("token: configuration"), "plain prose must not be redacted: {out}");
        // Short values are left alone.
        assert_eq!(redact_secrets("token: abc"), "token: abc");
    }

    #[test]
    fn redacts_values_of_secret_environment_variables() {
        let var = "TEA_REDACT_TEST_SECRET_KEY";
        let val = "Zx9-unique-secret-value-4242";
        std::env::set_var(var, val);
        let out = redact_secrets(&format!("leaked value {val} in output"));
        assert!(!out.contains(val), "{out}");
        assert!(out.contains(REDACTED), "{out}");
        std::env::remove_var(var);
    }

    #[test]
    fn redacts_json_recursively() {
        let mut v = serde_json::json!({
            "a": "use sk-abcdef0123456789ABCDEF now",
            "b": [{"c": "password=supersecret123"}],
            "n": 42,
            "ok": "plain text"
        });
        redact_json(&mut v);
        let s = v.to_string();
        assert!(!s.contains("sk-abcdef"), "{s}");
        assert!(!s.contains("supersecret123"), "{s}");
        assert_eq!(v["n"], 42);
        assert_eq!(v["ok"], "plain text");
    }

    #[test]
    fn does_not_redact_code_expressions_or_benign_words() {
        for line in [
            "    token: self.token.clone(),",
            "    password: cfg.password.clone(),",
            "    let api_key = config.api_key;",
            "let token = self.state.lock().unwrap().token.clone();",
            "token: configuration",
            "token: abc",
            "secret_key: development",
            "api_key: \"development\"",
            "password: bcrypt",
            "password: sha256",
            "token: parse_token_v2",
            "token = /var/run/tea/token.sock",
        ] {
            assert_eq!(redact_secrets(line), line, "must not corrupt source/prose: {line}");
        }
    }

    #[test]
    fn redacts_secret_literals_and_long_random_tokens() {
        let out = redact_secrets("api_key = \"sk-abc123def456ghi789\"");
        assert_eq!(out, "api_key = \"[REDACTED]\"");

        let out = redact_secrets("ghp_1234567890abcdefXYZ");
        assert_eq!(out, REDACTED);

        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let out = redact_secrets(&format!("Authorization: Bearer {jwt}"));
        assert_eq!(out, "Authorization: Bearer [REDACTED]");

        let out = redact_secrets("password: \"hunter2!x9\"");
        assert_eq!(out, "password: \"[REDACTED]\"");

        // Long random tokens without a known prefix.
        let out = redact_secrets("token=Zx9Qw8Er7Ty6Ui5Op4As3Df2");
        assert_eq!(out, "token=[REDACTED]");
        let out = redact_secrets("secret: \"aB3dE5fG7hI9jK1m\"");
        assert_eq!(out, "secret: \"[REDACTED]\"");
        let out = redact_secrets("api_key = 0123456789abcdef0123456789abcdef");
        assert_eq!(out, "api_key = [REDACTED]");
        // Trailing sentence punctuation is preserved.
        let out = redact_secrets("api_key=Zx9Qw8Er7Ty6Ui5Op4As3Df2.");
        assert_eq!(out, "api_key=[REDACTED].");
    }

    #[test]
    fn secret_key_development_is_not_redacted_but_real_api_keys_are() {
        assert_eq!(redact_secrets("SECRET_KEY=development"), "SECRET_KEY=development");
        assert_eq!(redact_secrets("token: configuration"), "token: configuration");
        assert_eq!(redact_secrets("OPENAI_API_KEY=sk-proj-abc123def456ghi789"), "OPENAI_API_KEY=[REDACTED]");
        assert_eq!(redact_secrets("ANTHROPIC_API_KEY=sk-ant-api03-abcdef0123456789"), "ANTHROPIC_API_KEY=[REDACTED]");
    }

    #[test]
    fn credential_env_names_are_segment_based() {
        for name in [
            "API_KEY",
            "OPENAI_API_KEY",
            "DEEPSEEK_API_KEY",
            "ANTHROPIC_API_KEY",
            "AUTH_TOKEN",
            "GITHUB_TOKEN",
            "SECRET_KEY",
            "DB_PASSWORD",
            "TEA_REDACT_TEST_SECRET_KEY",
        ] {
            assert!(env_name_looks_secret(name), "{name} should be credential-like");
        }
        for name in ["PATH", "MONKEY", "MONKEY_VALUE", "TOKENIZERS_PARALLELISM", "KEYBOARD_LAYOUT", "KEYRING_DIR", "BYPASS_CACHE"] {
            assert!(!env_name_looks_secret(name), "{name} is not credential-like");
        }
    }

    #[test]
    fn env_values_require_token_like_values() {
        for v in [
            "development",
            "configuration",
            "production",
            "my-development-value",
            "tea_development_placeholder",
            "/home/user/.config/key.pem",
            "C:/Users/me/key.pem",
            "https://example.com/api",
        ] {
            assert!(!env_value_looks_secret(v), "{v} should not count as secret");
        }
        for v in [
            "Zx9-unique-secret-value-4242",
            "sk-proj-abc123def456ghi789",
            "sk-ant-api03-abcdef0123456789",
            "0123456789abcdef0123456789abcdef",
            "aB3dE5fG7hI9jK1m",
        ] {
            assert!(env_value_looks_secret(v), "{v} should count as secret");
        }
    }

    #[test]
    fn env_redaction_ignores_benign_values_and_non_credential_names() {
        // Credential-sounding name with a low-entropy value: must not blank that
        // word out of unrelated output.
        let low_name = "TEA_REDACT_LOWENTROPY_TEST_SECRET_KEY";
        let benign_val = "tea_development_placeholder";
        std::env::set_var(low_name, benign_val);
        let out = redact_secrets(&format!("status: {benign_val} ok"));
        std::env::remove_var(low_name);
        assert_eq!(out, format!("status: {benign_val} ok"));

        // Non-credential name (KEY/TOKEN only as substrings) with a random value
        // must be ignored.
        let monkey_name = "TEA_REDACT_TEST_MONKEY_TOKENIZERS";
        let random_val = "Zx9Qw8Er7Ty6Ui5Op4As3Df2";
        std::env::set_var(monkey_name, random_val);
        let out2 = redact_secrets(&format!("marker {random_val} end"));
        std::env::remove_var(monkey_name);
        assert_eq!(out2, format!("marker {random_val} end"));

        // Credential-like name with a real secret value is still redacted.
        let hex_name = "TEA_REDACT_TEST_HEX_API_KEY";
        let hex_val = "0123456789abcdef0123456789abcdef";
        std::env::set_var(hex_name, hex_val);
        let out3 = redact_secrets(&format!("leaked {hex_val} end"));
        std::env::remove_var(hex_name);
        assert_eq!(out3, format!("leaked {REDACTED} end"));
    }
}
