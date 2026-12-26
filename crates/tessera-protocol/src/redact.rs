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
    let prefixes: &[&str] = &[
        "sk-", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "xoxb-", "xoxp-", "xoxa-",
        "xoxr-", "glpat-", "hf_", "npm_", "AKIA", "AIza",
    ];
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
                    let min_after = if *p == "sk-" { 12 } else { 12 };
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

fn value_looks_secret(v: &str) -> bool {
    if v.len() < 6 {
        return false;
    }
    let has_digit_or_symbol = v.bytes().any(|b| b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=' | b'!' | b'@' | b'#' | b'$' | b'%'));
    has_digit_or_symbol || v.len() >= 20
}

/// Replace values in `key = value` / `key: value` / `"key": "value"` shapes
/// where the key looks like a credential name.
fn redact_key_values(input: &str) -> String {
    const KEYS: &[&str] = &[
        "api_key", "apikey", "api-key", "access_key", "secret_key", "client_secret",
        "private_key", "deepseek_api_key", "openai_api_key", "anthropic_api_key",
        "authorization", "password", "passwd", "token", "secret",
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
        let mut e = val_start;
        while e < bytes.len() {
            let b = bytes[e];
            if is_token_char(b) {
                e += 1;
            } else {
                break;
            }
        }
        let value = &input[val_start..e];
        let quoted_ok = quote.is_none() || (e < bytes.len() && Some(bytes[e]) == quote);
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

/// Replace literal values of secret-looking environment variables.
fn redact_env_values(input: &str) -> String {
    let mut out = input.to_string();
    for (k, v) in std::env::vars() {
        if v.len() < 8 {
            continue;
        }
        let ku = k.to_ascii_uppercase();
        let secret_name = ku.contains("KEY")
            || ku.contains("TOKEN")
            || ku.contains("SECRET")
            || ku.contains("PASSWORD")
            || ku.contains("PASSWD")
            || ku.contains("CREDENTIAL");
        if secret_name && out.contains(&v) {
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
        let var = "TESSERA_REDACT_TEST_SECRET_KEY";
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
}
