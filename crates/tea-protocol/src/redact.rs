//! Secret redaction for events, tool output and logs (Phase 5 / D7).
//!
//! Pattern-based and dependency-free: well-known token prefixes (`sk-…`,
//! `ghp_…`, `AKIA…`), `Bearer` tokens, JWTs, PEM private keys, `key=value`
//! style assignments (`api_key=…`, `password: …`, `token=…`, …), plus literal
//! values of secret-looking environment variables (e.g. `DEEPSEEK_API_KEY`).
//! Anything matched is replaced with `[REDACTED]`.

use serde_json::Value;
use std::borrow::Cow;

pub const REDACTED: &str = "[REDACTED]";

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
}

fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

// ------------------------------------------------------------------ env secrets

/// Credential-like values of environment variables, in `std::env::vars()` order.
///
/// Only names whose whole `_`-separated segments look credential-like AND whose
/// value passes the token/entropy heuristics are included, matching the
/// historical per-call `redact_env_values` filter.
#[cfg(not(windows))]
fn collect_env_secrets() -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in std::env::vars() {
        if env_name_looks_secret(&k) && env_value_looks_secret(&v) {
            out.push(v);
        }
    }
    out
}

/// Windows fast path: walk the process environment block directly (no per-var
/// `OsString`/`String` allocation for the ~150 non-secret variables) so a
/// redaction call pays microseconds instead of `std::env::vars()`'s hundreds
/// of microseconds. Order and entry contents are the same as `env::vars()`.
#[cfg(windows)]
fn collect_env_secrets() -> Vec<String> {
    let mut out = Vec::new();
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GetEnvironmentStringsW() -> *const u16;
        fn FreeEnvironmentStringsW(block: *const u16) -> i32;
    }
    // SAFETY: GetEnvironmentStringsW returns a pointer to a block of
    // NUL-terminated UTF-16 `NAME=VALUE` strings terminated by an empty entry
    // (or null on failure). We only read inside the block, stop at the empty
    // entry, and free it with FreeEnvironmentStringsW.
    unsafe {
        let block = GetEnvironmentStringsW();
        if block.is_null() {
            return collect_env_secrets_std();
        }
        let mut cur = block;
        loop {
            if *cur == 0 {
                break;
            }
            let start = cur;
            let end = find_nul_u16(start);
            let len = end.offset_from(start) as usize;
            cur = end.add(1);
            let entry = std::slice::from_raw_parts(start, len);
            let mut eq = 0usize;
            while eq < len && entry[eq] != b'=' as u16 {
                eq += 1;
            }
            if eq == 0 || eq >= len {
                continue;
            }
            if !env_name_looks_secret_utf16(&entry[..eq]) {
                continue;
            }
            if let Ok(val) = String::from_utf16(&entry[eq + 1..]) {
                if env_value_looks_secret(&val) {
                    out.push(val);
                }
            }
        }
        FreeEnvironmentStringsW(block);
    }
    out
}

#[cfg(windows)]
fn collect_env_secrets_std() -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in std::env::vars() {
        if env_name_looks_secret(&k) && env_value_looks_secret(&v) {
            out.push(v);
        }
    }
    out
}

/// First NUL code unit of a UTF-16 string, scanning eight code units at a time.
///
/// # Safety
/// `p` must point to a NUL-terminated UTF-16 buffer that stays valid for the
/// duration of the scan.
#[cfg(windows)]
unsafe fn find_nul_u16(mut p: *const u16) -> *const u16 {
    loop {
        #[cfg(target_arch = "x86_64")]
        {
            // A 16-byte load that stays inside the current 4 KiB page cannot
            // fault even if it reads past the block terminator within that
            // page, so vectorise while the load fits in the page.
            if (p as usize & 0xFFF) <= 0x1000 - 16 {
                use core::arch::x86_64::*;
                let v = _mm_loadu_si128(p as *const __m128i);
                let z = _mm_cmpeq_epi16(v, _mm_setzero_si128());
                let m = _mm_movemask_epi8(z) as u32;
                if m != 0 {
                    return p.add((m.trailing_zeros() / 2) as usize);
                }
                p = p.add(8);
                continue;
            }
        }
        if *p == 0 {
            return p;
        }
        p = p.add(1);
    }
}

/// Segment-based credential-name check for a UTF-16 environment variable name.
/// Mirrors [`env_name_looks_secret`]: whole non-alphanumeric separated segments
/// count; non-ASCII code units are separators. Segments are packed into a u128
/// (up to 12 ASCII chars) and compared against the fixed credential words in a
/// single pass without allocating or slicing.
#[cfg(windows)]
fn env_name_looks_secret_utf16(name: &[u16]) -> bool {
    const fn pack(word: &[u8]) -> u128 {
        let mut v = 0u128;
        let mut i = 0;
        while i < word.len() {
            v = (v << 8) | word[i] as u128;
            i += 1;
        }
        v
    }
    const W_KEY: u128 = pack(b"KEY");
    const W_APIKEY: u128 = pack(b"APIKEY");
    const W_TOKEN: u128 = pack(b"TOKEN");
    const W_SECRET: u128 = pack(b"SECRET");
    const W_PASSWORD: u128 = pack(b"PASSWORD");
    const W_PASSWD: u128 = pack(b"PASSWD");
    const W_CREDENTIAL: u128 = pack(b"CREDENTIAL");
    const W_CREDENTIALS: u128 = pack(b"CREDENTIALS");
    let mut seg: u128 = 0;
    let mut len = 0u32;
    let mut overflow = false;
    for &u in name {
        let ch = (u & 0xFF) as u8;
        if u < 0x80 && ch.is_ascii_alphanumeric() {
            if len < 12 {
                seg = (seg << 8) | ch.to_ascii_uppercase() as u128;
                len += 1;
            } else {
                overflow = true;
            }
        } else {
            if !overflow && len != 0 {
                let hit = match len {
                    3 => seg == W_KEY,
                    5 => seg == W_TOKEN,
                    6 => seg == W_APIKEY || seg == W_SECRET || seg == W_PASSWD,
                    8 => seg == W_PASSWORD,
                    10 => seg == W_CREDENTIAL,
                    11 => seg == W_CREDENTIALS,
                    _ => false,
                };
                if hit {
                    return true;
                }
            }
            seg = 0;
            len = 0;
            overflow = false;
        }
    }
    if overflow || len == 0 {
        return false;
    }
    match len {
        3 => seg == W_KEY,
        5 => seg == W_TOKEN,
        6 => seg == W_APIKEY || seg == W_SECRET || seg == W_PASSWD,
        8 => seg == W_PASSWORD,
        10 => seg == W_CREDENTIAL,
        11 => seg == W_CREDENTIALS,
        _ => false,
    }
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

/// Well-known secret-token prefixes (matches the prefixed-token pass, plus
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

// ------------------------------------------------------------------ pass 1: PEM blocks

#[inline]
fn find_pem_start(s: &str) -> Option<usize> {
    // `str::find` uses the linear-time two-way search with a rare-byte skip
    // table (needle "-----BEGIN " has a byte set of {'-','B','E','G','I','N',' '}),
    // so benign text pays a single pass and skips dashes at the first
    // non-matching byte.
    s.find("-----BEGIN ")
}

/// Replace `-----BEGIN ... PRIVATE KEY-----` bodies with `[REDACTED]`.
/// Returns a borrow of `input` when no private-key block is present.
fn redact_pem_cow(input: &str) -> Cow<'_, str> {
    let mut out: Option<String> = None;
    let mut rest_start = 0usize;
    let mut scan = 0usize;
    while let Some(rel) = find_pem_start(&input[scan..]) {
        let begin = scan + rel;
        let after_begin = &input[begin..];
        let Some(line_end_rel) = after_begin.find('\n') else {
            // No newline anywhere after the BEGIN marker. A single-line
            // `-----BEGIN ... PRIVATE KEY----- <body>` blob still carries a
            // private key: redact everything after the header instead of
            // copying it verbatim.
            if let Some(close_rel) = after_begin[5..].find("-----").map(|i| i + 5) {
                let header = &after_begin[..close_rel + 5];
                if header.contains("PRIVATE KEY") {
                    let mut o = out.unwrap_or_else(|| String::with_capacity(input.len()));
                    o.push_str(&input[rest_start..begin]);
                    o.push_str(header);
                    o.push_str(REDACTED);
                    return Cow::Owned(o);
                }
            }
            break;
        };
        let header = &after_begin[..line_end_rel];
        if !header.contains("PRIVATE KEY") {
            // Not a private-key block: copied verbatim, continue after this line.
            scan = begin + line_end_rel + 1;
            continue;
        }
        let out = out.get_or_insert_with(|| String::with_capacity(input.len()));
        out.push_str(&input[rest_start..begin]);
        out.push_str(header);
        out.push('\n');
        let body_start = begin + line_end_rel + 1;
        let body_and_after = &input[body_start..];
        if let Some(end) = body_and_after.find("-----END ") {
            let end_line = body_and_after[end..].find('\n').map(|n| end + n + 1).unwrap_or(body_and_after.len());
            out.push_str(REDACTED);
            out.push('\n');
            out.push_str(&body_and_after[end..end_line]);
            rest_start = body_start + end_line;
            scan = rest_start;
        } else {
            out.push_str(REDACTED);
            // Old pass returns immediately with the rest dropped.
            return Cow::Owned(out.split_off(0));
        }
    }
    match out {
        None => Cow::Borrowed(input),
        Some(mut o) => {
            o.push_str(&input[rest_start..]);
            Cow::Owned(o)
        }
    }
}

// ------------------------------------------------------------------ passes 2-4: token / bearer / key=value

/// Word-character byte-set tables (`[A-Za-z0-9_]`) for boundary masks (SSSE3 scanner only).
#[cfg(target_arch = "x86_64")]
const WORD_TRIGGER: [u8; 256] = build_word_table();

#[cfg(target_arch = "x86_64")]
const fn is_word_byte(b: u8) -> bool {
    (b >= b'0' && b <= b'9') || (b >= b'A' && b <= b'Z') || (b >= b'a' && b <= b'z') || b == b'_'
}

#[cfg(target_arch = "x86_64")]
const fn build_word_table() -> [u8; 256] {
    let mut t = [0u8; 256];
    let mut b = 0usize;
    while b < 256 {
        if is_word_byte(b as u8) {
            t[b] = 1;
        }
        b += 1;
    }
    t
}

/// Nibble lookup tables for a `pshufb` byte-set classifier: a byte `b` is in
/// the set iff `lo[b & 0xF] & hi[b >> 4] != 0`.
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy)]
struct ByteSet {
    lo: [u8; 16],
    hi: [u8; 16],
}

#[cfg(target_arch = "x86_64")]
const fn make_byte_set(table: &[u8; 256]) -> ByteSet {
    let mut lo = [0u8; 16];
    let mut hi = [0u8; 16];
    let mut h2bit = [0u8; 16];
    let mut next_bit = 0u8;
    let mut b = 0usize;
    while b < 256 {
        if table[b] != 0 {
            let h = b >> 4;
            let l = b & 0x0f;
            let mut bit = h2bit[h];
            if bit == 0 && next_bit < 8 {
                next_bit += 1;
                bit = 1u8 << (next_bit - 1);
                h2bit[h] = bit;
                hi[h] = bit;
            }
            if bit != 0 {
                lo[l] |= bit;
            }
        }
        b += 1;
    }
    ByteSet { lo, hi }
}

#[cfg(target_arch = "x86_64")]
static SET_WORD: ByteSet = make_byte_set(&WORD_TRIGGER);

/// Three-byte prefix prefilter for one pass. Each match pattern has a
/// 3-character prefix (e.g. `sk-`, `ghp`/`git`, `eyJ`, `bearer` → `bea`,
/// `api`/`acc`/…, `tok`): the first byte maps to a class bit (exact, via
/// two-nibble tables) and the second/third bytes map to the set of classes
/// that allow them in that position (low-nibble tables). A candidate passes
/// iff `class(first) & allow2(second) & allow3(third) != 0`.
///
/// The second/third tables ignore the high nibble, so they can over-approximate
/// (e.g. another character sharing a low nibble passes), but every real prefix
/// always passes: candidate positions are then verified by the exact matcher.
/// This rejects almost every ordinary word before the full matcher runs.
#[derive(Clone, Copy)]
struct PrefixFilter {
    l1: [u8; 16],
    h1: [u8; 16],
    l2: [u8; 16],
    l3: [u8; 16],
}

impl PrefixFilter {
    #[inline]
    fn matches3(&self, b0: u8, b1: u8, b2: u8) -> bool {
        let c1 = self.l1[(b0 & 15) as usize] & self.h1[(b0 >> 4) as usize];
        (c1 & self.l2[(b1 & 15) as usize] & self.l3[(b2 & 15) as usize]) != 0
    }
}

const fn make_prefix_filter(first: &[(u8, u8)], second: &[(u8, u8)], third: &[(u8, u8)]) -> PrefixFilter {
    let mut f = PrefixFilter { l1: [0; 16], h1: [0; 16], l2: [0; 16], l3: [0; 16] };
    let mut i = 0;
    while i < first.len() {
        let (b, bit) = first[i];
        f.l1[(b & 15) as usize] |= bit;
        f.h1[(b >> 4) as usize] |= bit;
        i += 1;
    }
    let mut i = 0;
    while i < second.len() {
        let (b, bit) = second[i];
        f.l2[(b & 15) as usize] |= bit;
        i += 1;
    }
    let mut i = 0;
    while i < third.len() {
        let (b, bit) = third[i];
        f.l3[(b & 15) as usize] |= bit;
        i += 1;
    }
    f
}

// Pass 2 (prefixed tokens / JWT). Classes: 1=s(sk-), 2=g(gh*_/github_pat_),
// 4=x(xox*-), 8=A(AKIA/AIza), 16=h(hf_), 32=n(npm_), 64=e(eyJ).
const P2_FIRST: &[(u8, u8)] = &[(b's', 1), (b'g', 2), (b'x', 4), (b'A', 8), (b'h', 16), (b'n', 32), (b'e', 64)];
const P2_SECOND: &[(u8, u8)] = &[(b'k', 1), (b'h', 2), (b'i', 2), (b'o', 4), (b'K', 8), (b'I', 8), (b'f', 16), (b'p', 32), (b'y', 64)];
const P2_THIRD: &[(u8, u8)] =
    &[(b'-', 1), (b'p', 2), (b'o', 2), (b'u', 2), (b's', 2), (b'r', 2), (b't', 2), (b'x', 4), (b'I', 8), (b'z', 8), (b'_', 16), (b'm', 32), (b'J', 64)];
// Pass 3 (Bearer): case-insensitive "bearer " → prefix "bea"/"BEA".
const P3_FIRST: &[(u8, u8)] = &[(b'b', 1), (b'B', 1)];
const P3_SECOND: &[(u8, u8)] = &[(b'e', 1), (b'E', 1)];
const P3_THIRD: &[(u8, u8)] = &[(b'a', 1), (b'A', 1)];
// Pass 4 (credential keys, case-insensitive). Classes: 1=a, 2=c, 4=d, 8=o,
// 16=p, 32=s, 64=t.
const P4_FIRST: &[(u8, u8)] = &[
    (b'a', 1),
    (b'A', 1),
    (b'c', 2),
    (b'C', 2),
    (b'd', 4),
    (b'D', 4),
    (b'o', 8),
    (b'O', 8),
    (b'p', 16),
    (b'P', 16),
    (b's', 32),
    (b'S', 32),
    (b't', 64),
    (b'T', 64),
];
const P4_SECOND: &[(u8, u8)] = &[
    (b'p', 1),
    (b'P', 1),
    (b'c', 1),
    (b'C', 1),
    (b'n', 1),
    (b'N', 1),
    (b'u', 1),
    (b'U', 1),
    (b'l', 2),
    (b'L', 2),
    (b'e', 4),
    (b'E', 4),
    (b'p', 8),
    (b'P', 8),
    (b'r', 16),
    (b'R', 16),
    (b'a', 16),
    (b'A', 16),
    (b'e', 32),
    (b'E', 32),
    (b'o', 64),
    (b'O', 64),
];
const P4_THIRD: &[(u8, u8)] = &[
    (b'i', 1),
    (b'I', 1),
    (b'c', 1),
    (b'C', 1),
    (b't', 1),
    (b'T', 1),
    (b'i', 2),
    (b'I', 2),
    (b'e', 4),
    (b'E', 4),
    (b'e', 8),
    (b'E', 8),
    (b'i', 16),
    (b'I', 16),
    (b's', 16),
    (b'S', 16),
    (b'c', 32),
    (b'C', 32),
    (b'k', 64),
    (b'K', 64),
];

static FILTER_PREFIX: PrefixFilter = make_prefix_filter(P2_FIRST, P2_SECOND, P2_THIRD);
static FILTER_BEARER: PrefixFilter = make_prefix_filter(P3_FIRST, P3_SECOND, P3_THIRD);
static FILTER_KEY: PrefixFilter = make_prefix_filter(P4_FIRST, P4_SECOND, P4_THIRD);

#[cfg(target_arch = "x86_64")]
fn simd_available() -> bool {
    std::is_x86_feature_detected!("ssse3")
}

#[cfg(not(target_arch = "x86_64"))]
fn simd_available() -> bool {
    false
}

/// What a pass does after examining a candidate position.
enum CandAction {
    /// Continue scanning after this position.
    Continue,
    /// A replacement or RetryAt moved the scan to this byte offset; restart
    /// the chunk scanner there.
    Restart(usize),
}

/// Scan `bytes` for positions where a word-boundary 3-byte prefix passes
/// `filter`, invoking `f` on each candidate until it returns `Restart(next)` or
/// the input ends. The chunk loop is compiled with SSSE3 available so the
/// nibble-lookup tables inline (a non-feature caller cannot inline them).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn run_pass_simd<F: FnMut(usize) -> CandAction>(bytes: &[u8], filter: &PrefixFilter, mut f: F) {
    use core::arch::x86_64::*;
    let n = bytes.len();
    let mask0f = _mm_set1_epi8(0x0F);
    let zero = _mm_setzero_si128();
    let l1 = _mm_loadu_si128(filter.l1.as_ptr() as *const __m128i);
    let h1 = _mm_loadu_si128(filter.h1.as_ptr() as *const __m128i);
    let l2 = _mm_loadu_si128(filter.l2.as_ptr() as *const __m128i);
    let l3 = _mm_loadu_si128(filter.l3.as_ptr() as *const __m128i);
    let wlo = _mm_loadu_si128(SET_WORD.lo.as_ptr() as *const __m128i);
    let whi = _mm_loadu_si128(SET_WORD.hi.as_ptr() as *const __m128i);
    let mut start = 0usize;
    'outer: loop {
        let mut base = start;
        while base < n {
            let prev_word = base > 0 && is_word_char(bytes[base - 1]);
            let remaining = n - base;
            let (mut mask, step) = if remaining >= 18 {
                let p = bytes.as_ptr().add(base);
                let v0 = _mm_loadu_si128(p as *const __m128i);
                let v1 = _mm_loadu_si128(p.add(1) as *const __m128i);
                let v2 = _mm_loadu_si128(p.add(2) as *const __m128i);
                let lo0 = _mm_and_si128(v0, mask0f);
                let hi0 = _mm_and_si128(_mm_srli_epi16(v0, 4), mask0f);
                let c1 = _mm_and_si128(_mm_shuffle_epi8(l1, lo0), _mm_shuffle_epi8(h1, hi0));
                let c2 = _mm_shuffle_epi8(l2, _mm_and_si128(v1, mask0f));
                let c3 = _mm_shuffle_epi8(l3, _mm_and_si128(v2, mask0f));
                let valid = _mm_and_si128(_mm_and_si128(c1, c2), c3);
                let pref_mask = (!_mm_movemask_epi8(_mm_cmpeq_epi8(valid, zero))) as u32 & 0xFFFF;
                let wh = _mm_and_si128(_mm_shuffle_epi8(wlo, lo0), _mm_shuffle_epi8(whi, hi0));
                let word_mask = (!_mm_movemask_epi8(_mm_cmpeq_epi8(wh, zero))) as u32 & 0xFFFF;
                let boundary = ((!word_mask << 1) & 0xFFFE) | ((!prev_word) as u32 & 1);
                (pref_mask & boundary, 16usize)
            } else {
                let mut m = 0u32;
                let mut prev = prev_word;
                let mut i = base;
                while i < n {
                    let b = bytes[i];
                    if !prev && i + 2 < n && filter.matches3(b, bytes[i + 1], bytes[i + 2]) {
                        m |= 1 << (i - base);
                    }
                    prev = is_word_char(b);
                    i += 1;
                }
                (m, remaining)
            };
            while mask != 0 {
                let k = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                if let CandAction::Restart(next) = f(base + k) {
                    start = next;
                    continue 'outer;
                }
            }
            base += step;
        }
        break;
    }
}

/// Scalar fallback of [`run_pass_simd`] using the same prefix tables.
fn run_pass_scalar<F: FnMut(usize) -> CandAction>(bytes: &[u8], filter: &PrefixFilter, mut f: F) {
    let n = bytes.len();
    let mut start = 0usize;
    'outer: loop {
        let mut base = start;
        while base < n {
            let prev_word = base > 0 && is_word_char(bytes[base - 1]);
            let end = (base + 64).min(n);
            let mut mask = 0u64;
            let mut prev = prev_word;
            for i in base..end {
                let b = bytes[i];
                if !prev && i + 2 < n && filter.matches3(b, bytes[i + 1], bytes[i + 2]) {
                    mask |= 1u64 << (i - base);
                }
                prev = is_word_char(b);
            }
            while mask != 0 {
                let k = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                if let CandAction::Restart(next) = f(base + k) {
                    start = next;
                    continue 'outer;
                }
            }
            base = end;
        }
        break;
    }
}

/// Run one prefix-filter pass with SIMD when available (x86_64 + SSSE3).
fn run_trigger_pass<F: FnMut(usize) -> CandAction>(bytes: &[u8], filter: &PrefixFilter, simd: bool, f: F) {
    #[cfg(target_arch = "x86_64")]
    {
        if simd {
            // SAFETY: `simd` is true only after `is_x86_feature_detected!("ssse3")`.
            unsafe { run_pass_simd(bytes, filter, f) };
            return;
        }
        let _ = filter;
        run_pass_scalar(bytes, filter, f);
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (simd, filter);
        run_pass_scalar(bytes, filter, f);
    }
}

fn scan_token_end(bytes: &[u8], mut j: usize) -> usize {
    while j < bytes.len() && is_token_char(bytes[j]) {
        j += 1;
    }
    j
}

/// Prefixed token (`sk-…`, `ghp_…`, `AKIA…`, …) or JWT (`eyJ….eyJ….…`) starting
/// at word boundary `i`. Returns the exclusive end of the token to redact.
fn match_prefixed_token(bytes: &[u8], i: usize) -> Option<usize> {
    let rest = &bytes[i..];
    let n = rest.len();
    match bytes[i] {
        b's' => {
            if n >= 3 + 12 && &rest[..3] == b"sk-" {
                let j = scan_token_end(bytes, i + 3);
                if j - (i + 3) >= 12 {
                    return Some(j);
                }
            }
            None
        }
        b'g' => {
            for p in [b"ghp_".as_slice(), b"gho_", b"ghu_", b"ghs_", b"ghr_", b"github_pat_"] {
                if n >= p.len() + 12 && &rest[..p.len()] == p {
                    let j = scan_token_end(bytes, i + p.len());
                    if j - (i + p.len()) >= 12 {
                        return Some(j);
                    }
                }
            }
            None
        }
        b'x' => {
            for p in [b"xoxb-".as_slice(), b"xoxp-", b"xoxa-", b"xoxr-"] {
                if n >= p.len() + 12 && &rest[..p.len()] == p {
                    let j = scan_token_end(bytes, i + p.len());
                    if j - (i + p.len()) >= 12 {
                        return Some(j);
                    }
                }
            }
            None
        }
        b'A' => {
            for p in [b"AKIA".as_slice(), b"AIza"] {
                if n >= p.len() + 12 && &rest[..p.len()] == p {
                    let j = scan_token_end(bytes, i + p.len());
                    if j - (i + p.len()) >= 12 {
                        return Some(j);
                    }
                }
            }
            None
        }
        b'h' => {
            if n >= 3 + 12 && &rest[..3] == b"hf_" {
                let j = scan_token_end(bytes, i + 3);
                if j - (i + 3) >= 12 {
                    return Some(j);
                }
            }
            None
        }
        b'n' => {
            if n >= 4 + 12 && &rest[..4] == b"npm_" {
                let j = scan_token_end(bytes, i + 4);
                if j - (i + 4) >= 12 {
                    return Some(j);
                }
            }
            None
        }
        b'e' => {
            // JWT: three dot-separated base64url segments starting with `eyJ`.
            if n >= 40 && &rest[..3] == b"eyJ" {
                let j = scan_token_end(bytes, i);
                let token = &bytes[i..j];
                if token.len() >= 40 {
                    let mut dots = 0usize;
                    let mut second_start = 0usize;
                    for (idx, &c) in token.iter().enumerate() {
                        if c == b'.' {
                            dots += 1;
                            if dots == 1 {
                                second_start = idx + 1;
                            }
                        }
                    }
                    if dots == 2 && token[second_start..].starts_with(b"eyJ") {
                        return Some(j);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// `Bearer <token>` (keyword matched case-insensitively). Returns
/// `(value_start, end)` where `[value_start, end)` is the span replaced by
/// `[REDACTED]` (the keyword and its trailing space are kept).
fn match_bearer(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let n = bytes.len();
    if n - i < 7 + 8 || !bytes[i..i + 7].eq_ignore_ascii_case(b"bearer ") {
        return None;
    }
    let val_start = i + 7;
    let mut j = val_start;
    while j < n && (is_token_char(bytes[j]) || bytes[j] == b'~') {
        j += 1;
    }
    if j - val_start >= 8 && !bytes[val_start..j].starts_with(REDACTED.as_bytes()) {
        Some((val_start, j))
    } else {
        None
    }
}

enum KeyMatch {
    /// No credential key starts here.
    None,
    /// A credential key matched but the shape was not redactable; scanning
    /// resumes at this byte (old pass set `i = end_of_key`).
    RetryAt(usize),
    /// Replace `[value_start, value_end)` with `[REDACTED]` and resume at
    /// `value_end`.
    Replace(usize, usize),
}

/// `key = value` / `key: value` / `"key": "value"` shapes at word boundary `i`
/// where the key looks like a credential name and the value looks like a secret.
fn match_key_value(input: &str, bytes: &[u8], i: usize) -> KeyMatch {
    let rest = &bytes[i..];
    let n = bytes.len();
    let first = bytes[i] | 0x20;
    let keys: &[&str] = match first {
        b'a' => &["api_key", "apikey", "api-key", "access_key", "anthropic_api_key", "authorization"],
        b's' => &["secret_key", "secret"],
        b'c' => &["client_secret"],
        b'p' => &["private_key", "password", "passwd"],
        b'd' => &["deepseek_api_key"],
        b'o' => &["openai_api_key"],
        b't' => &["token"],
        _ => return KeyMatch::None,
    };
    for k in keys {
        let kb = k.as_bytes();
        if rest.len() < kb.len() || !rest[..kb.len()].eq_ignore_ascii_case(kb) {
            continue;
        }
        let end = i + kb.len();
        // Key must end on a boundary (e.g. not `tokenizer`).
        if end < n && is_word_char(bytes[end]) {
            continue;
        }
        // Optional closing quote after the key, then whitespace, then `:` or `=`.
        let mut q = end;
        while q < n && matches!(bytes[q], b'"' | b'\'' | b' ' | b'\t') {
            q += 1;
        }
        if q >= n || !matches!(bytes[q], b':' | b'=') {
            return KeyMatch::RetryAt(end);
        }
        let mut v = q + 1;
        // Skip `:=` / `==` style leftovers and whitespace.
        while v < n && matches!(bytes[v], b' ' | b'\t' | b'=') {
            v += 1;
        }
        let quote = if v < n && matches!(bytes[v], b'"' | b'\'') {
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
                // line, so symbols like `!` inside the string stay part of the value.
                let mut e = val_start;
                let mut escaped = false;
                while e < n {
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
                (e, e < n && bytes[e] == qc)
            }
            None => {
                // Bare value: up to whitespace or a structural delimiter.
                let mut e = val_start;
                while e < n {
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
            return KeyMatch::Replace(val_start, e);
        }
        return KeyMatch::RetryAt(end);
    }
    KeyMatch::None
}

fn finish_cow<'a>(input: &'a str, out: Option<String>, last: usize) -> Cow<'a, str> {
    match out {
        None => Cow::Borrowed(input),
        Some(mut o) => {
            o.push_str(&input[last..]);
            Cow::Owned(o)
        }
    }
}

/// Pass 2: replace tokens with well-known secret prefixes and JWT-shaped
/// tokens (`sk-…`, `ghp_…`, `xox…`, `AKIA…`, `AIza…`, `hf_…`, `npm_…`,
/// `eyJ….eyJ….…`). Single trigger-table scan at word boundaries; borrows when
/// nothing matches.
fn redact_prefixed_cow(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let mut out: Option<String> = None;
    let mut last = 0usize;
    let simd = simd_available();
    run_trigger_pass(bytes, &FILTER_PREFIX, simd, |i| {
        if let Some(j) = match_prefixed_token(bytes, i) {
            let o = out.get_or_insert_with(|| String::with_capacity(bytes.len()));
            o.push_str(&input[last..i]);
            o.push_str(REDACTED);
            last = j;
            CandAction::Restart(j)
        } else {
            CandAction::Continue
        }
    });
    finish_cow(input, out, last)
}

/// Pass 3: replace the token after `Bearer ` (keyword case-insensitive).
/// Single scan over `B`/`b` candidates at word boundaries; borrows when
/// nothing matches.
fn redact_bearer_cow(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let mut out: Option<String> = None;
    let mut last = 0usize;
    let simd = simd_available();
    run_trigger_pass(bytes, &FILTER_BEARER, simd, |i| {
        if let Some((val_start, j)) = match_bearer(bytes, i) {
            let o = out.get_or_insert_with(|| String::with_capacity(bytes.len()));
            o.push_str(&input[last..val_start]);
            o.push_str(REDACTED);
            last = j;
            CandAction::Restart(j)
        } else {
            CandAction::Continue
        }
    });
    finish_cow(input, out, last)
}

/// Pass 4: replace values in `key = value` / `key: value` / `"key": "value"`
/// shapes where the key looks like a credential name and the value looks like
/// a secret. Single scan over credential-key first bytes at word boundaries
/// (no whole-input lowercase copy); borrows when nothing matches.
fn redact_key_values_cow(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let mut out: Option<String> = None;
    let mut last = 0usize;
    let simd = simd_available();
    run_trigger_pass(bytes, &FILTER_KEY, simd, |i| match match_key_value(input, bytes, i) {
        KeyMatch::Replace(val_start, end) => {
            let o = out.get_or_insert_with(|| String::with_capacity(bytes.len()));
            o.push_str(&input[last..val_start]);
            o.push_str(REDACTED);
            last = end;
            CandAction::Restart(end)
        }
        KeyMatch::RetryAt(p) => CandAction::Restart(p),
        KeyMatch::None => CandAction::Continue,
    });
    finish_cow(input, out, last)
}

// ------------------------------------------------------------------ pass 5: literal env values

fn verify_secrets_at(haystack: &[u8], pos: usize, secrets: &[String]) -> bool {
    let rest = &haystack[pos..];
    let b0 = haystack[pos];
    for s in secrets {
        let sb = s.as_bytes();
        if sb[0] == b0 && rest.len() >= sb.len() && rest.starts_with(sb) {
            return true;
        }
    }
    false
}

/// True iff any secret value occurs anywhere in `haystack`.
fn contains_any_secret(haystack: &[u8], secrets: &[String]) -> bool {
    if secrets.is_empty() {
        return false;
    }
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 is part of the x86_64 baseline target.
        unsafe { contains_any_secret_sse2(haystack, secrets) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        contains_any_secret_generic(haystack, secrets)
    }
}

/// SSE2 multi-pattern prefilter: checks the first two bytes of up to four
/// secrets at once across 16 positions per iteration and verifies candidates
/// exactly. Every secret produced by `env_value_looks_secret` is at least 12
/// bytes long.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn contains_any_secret_sse2(haystack: &[u8], secrets: &[String]) -> bool {
    use core::arch::x86_64::*;
    let n = haystack.len();
    for group in secrets.chunks(4) {
        if group.iter().any(|s| s.len() < 2) {
            if contains_any_secret_generic(haystack, group) {
                return true;
            }
            continue;
        }
        let mut b0 = [_mm_setzero_si128(); 4];
        let mut b1 = [_mm_setzero_si128(); 4];
        for (k, s) in group.iter().enumerate() {
            let sb = s.as_bytes();
            b0[k] = _mm_set1_epi8(sb[0] as i8);
            b1[k] = _mm_set1_epi8(sb[1] as i8);
        }
        let mut i = 0usize;
        while i + 17 <= n {
            let v0 = _mm_loadu_si128(haystack.as_ptr().add(i) as *const __m128i);
            let v1 = _mm_loadu_si128(haystack.as_ptr().add(i + 1) as *const __m128i);
            let mut m = _mm_setzero_si128();
            let mut k = 0usize;
            while k < group.len() {
                m = _mm_or_si128(m, _mm_and_si128(_mm_cmpeq_epi8(v0, b0[k]), _mm_cmpeq_epi8(v1, b1[k])));
                k += 1;
            }
            let mut bits = _mm_movemask_epi8(m) as u32;
            while bits != 0 {
                let pos = i + bits.trailing_zeros() as usize;
                if verify_secrets_at(haystack, pos, group) {
                    return true;
                }
                bits &= bits - 1;
            }
            i += 16;
        }
        while i < n {
            if verify_secrets_at(haystack, i, group) {
                return true;
            }
            i += 1;
        }
    }
    false
}

/// Portable fallback: scans for first bytes eight bytes at a time (SWAR) when
/// there are at most four distinct first bytes, verifying candidates exactly.
fn contains_any_secret_generic(haystack: &[u8], secrets: &[String]) -> bool {
    let mut first = [false; 256];
    let mut firsts: Vec<u8> = Vec::new();
    for s in secrets {
        let b0 = s.as_bytes()[0];
        if !first[b0 as usize] {
            first[b0 as usize] = true;
            firsts.push(b0);
        }
    }
    if firsts.is_empty() {
        return false;
    }
    let n = haystack.len();
    let mut i = 0usize;
    if firsts.len() <= 4 {
        let mut splat = [0u64; 4];
        for (k, &b) in firsts.iter().enumerate() {
            splat[k] = u64::from_le_bytes([b; 8]);
        }
        let k = firsts.len();
        while i + 8 <= n {
            let w = u64::from_le_bytes(haystack[i..i + 8].try_into().unwrap());
            let mut m = 0u64;
            let mut c = 0usize;
            while c < k {
                let x = w ^ splat[c];
                m |= x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
                c += 1;
            }
            if m != 0 {
                let pos = i + (m.trailing_zeros() / 8) as usize;
                if verify_secrets_at(haystack, pos, secrets) {
                    return true;
                }
                i = pos + 1;
                continue;
            }
            i += 8;
        }
    }
    while i < n {
        let b = haystack[i];
        if first[b as usize] && verify_secrets_at(haystack, i, secrets) {
            return true;
        }
        i += 1;
    }
    false
}

/// Replace literal values of secret environment variables (in env order).
/// Takes ownership of the borrow/string so unchanged text passes through
/// without copying.
fn apply_env_secrets<'a>(input: Cow<'a, str>, secrets: &[String]) -> Cow<'a, str> {
    if secrets.is_empty() || !contains_any_secret(input.as_bytes(), secrets) {
        return input;
    }
    let mut cur = input.into_owned();
    for v in secrets {
        if cur.contains(v.as_str()) {
            cur = cur.replace(v.as_str(), REDACTED);
        }
    }
    Cow::Owned(cur)
}

// ------------------------------------------------------------------ public API

/// Core redaction pipeline against an already-collected snapshot of secret env
/// values: PEM blocks → prefixed tokens/JWT → `Bearer` → key/value shapes →
/// literal env values. Byte-identical to the historical five-pass pipeline.
fn map_cow<'a>(c: Cow<'a, str>, f: impl FnOnce(&str) -> Cow<'_, str>) -> Cow<'a, str> {
    match c {
        Cow::Borrowed(b) => match f(b) {
            Cow::Borrowed(_) => Cow::Borrowed(b),
            Cow::Owned(o) => Cow::Owned(o),
        },
        Cow::Owned(o) => match f(&o) {
            Cow::Borrowed(_) => Cow::Owned(o),
            Cow::Owned(o2) => Cow::Owned(o2),
        },
    }
}

fn redact_with_env<'a>(text: &'a str, env: &[String]) -> Cow<'a, str> {
    // The passes run in their historical order (PEM → prefixed/JWT → Bearer →
    // key/value → env literals), each as a single scan that borrows the input
    // when it finds nothing, so ordering semantics stay byte-identical.
    let s1 = redact_pem_cow(text);
    let s2 = map_cow(s1, redact_prefixed_cow);
    let s3 = map_cow(s2, redact_bearer_cow);
    let s4 = map_cow(s3, redact_key_values_cow);
    apply_env_secrets(s4, env)
}

/// Redact secrets from free text (logs, tool output, model-visible content).
pub fn redact_secrets(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let env = collect_env_secrets();
    redact_with_env(text, &env).into_owned()
}

/// Like [`redact_secrets`], but borrows `text` when nothing needed redacting
/// (the common case for large benign output), avoiding a full copy.
pub fn redact_secrets_cow(text: &str) -> Cow<'_, str> {
    if text.is_empty() {
        return Cow::Borrowed("");
    }
    let env = collect_env_secrets();
    redact_with_env(text, &env)
}

fn redact_json_with(value: &mut Value, env: &mut Option<Vec<String>>) {
    match value {
        Value::String(s) => {
            if s.is_empty() {
                return;
            }
            let env = env.get_or_insert_with(collect_env_secrets);
            let r = redact_with_env(s, env);
            if let Cow::Owned(r) = r {
                if r != *s {
                    *s = r;
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_json_with(item, env);
            }
        }
        Value::Object(map) => {
            for (_k, v) in map.iter_mut() {
                redact_json_with(v, env);
            }
        }
        _ => {}
    }
}

/// Redact all string values recursively inside a JSON value. Environment
/// variables are read once per call and shared by every string leaf.
pub fn redact_json(value: &mut Value) {
    let mut env: Option<Vec<String>> = None;
    redact_json_with(value, &mut env);
}

/// Pre-change redaction implementation, kept verbatim (renamed) as the
/// differential-test oracle: the fused single-pass pipeline must be
/// byte-identical to this five-pass algorithm.
#[cfg(test)]
mod reference {
    use super::{is_token_char, is_word_char, value_looks_secret, REDACTED};

    /// Replace `-----BEGIN ... PRIVATE KEY-----` bodies with `[REDACTED]`.
    fn ref_redact_pem(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(begin) = rest.find("-----BEGIN ") {
            let after_begin = &rest[begin..];
            let Some(line_end_rel) = after_begin.find('\n') else {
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
    fn ref_redact_prefixed_tokens(input: &str) -> String {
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
    fn ref_redact_bearer(input: &str) -> String {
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

    /// Replace values in `key = value` / `key: value` / `"key": "value"` shapes
    /// where the key looks like a credential name.
    fn ref_redact_key_values(input: &str) -> String {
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

    /// Pre-change reference pipeline with an explicit secret-env snapshot.
    fn ref_redact_env_values(input: &str, secrets: &[String]) -> String {
        let mut out = input.to_string();
        for v in secrets {
            if out.contains(v) {
                out = out.replace(v, REDACTED);
            }
        }
        out
    }

    /// The five-pass implementation that shipped before the fused rewrite, run
    /// against an explicit secret-env snapshot (used only for differential tests).
    pub fn ref_redact_secrets_with_env(text: &str, secrets: &[String]) -> String {
        if text.is_empty() {
            return String::new();
        }
        let s = ref_redact_pem(text);
        let s = ref_redact_prefixed_tokens(&s);
        let s = ref_redact_bearer(&s);
        let s = ref_redact_key_values(&s);
        ref_redact_env_values(&s, secrets)
    }

    pub fn ref_redact_json_with_env(value: &mut serde_json::Value, secrets: &[String]) {
        match value {
            serde_json::Value::String(s) => {
                let r = ref_redact_secrets_with_env(s, secrets);
                if r != *s {
                    *s = r;
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    ref_redact_json_with_env(item, secrets);
                }
            }
            serde_json::Value::Object(map) => {
                for (_k, v) in map.iter_mut() {
                    ref_redact_json_with_env(v, secrets);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes tests that read or mutate the process environment (the test
    /// harness runs tests in parallel threads).
    static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn env_test_lock() -> std::sync::MutexGuard<'static, ()> {
        ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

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
        let _env = env_test_lock();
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
        let _env = env_test_lock();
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

    // ---------------------------------------------------------------- differential / property tests

    /// Deterministic SplitMix64 for reproducible generated corpora.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn planted_fragments() -> Vec<&'static str> {
        vec![
            // known prefixes
            "sk-abcdef0123456789ABCDEF",
            "sk-proj-abc123def456ghi789",
            "sk-ant-api03-abcdef0123456789",
            "ghp_1234567890abcdefXYZ",
            "github_pat_1234567890abcdefXYZ",
            "xoxb-1234567890-abcdefghij",
            "AKIAIOSFODNN7EXAMPLE",
            "AIzaSyD-1234567890abcdefghijklmnop",
            "hf_abcdef0123456789ABCDEF",
            "npm_abcdef0123456789ABCDEF",
            "sk_abcdef0123456789ABCDEF",
            // JWTs
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
            "eyJhbGciOiJIUzI1NiJ9.noteyJpayload.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.a.b",
            // bearer values
            "abcdef1234567890",
            "Bearer abcdef1234567890",
            "bearer sk-abcdef0123456789ABCDEF",
            "BEARER shorten",
            "Bearer Bearer abcdefgh1234",
            // key/value shapes
            "api_key=Zx9Qw8Er7Ty6Ui5Op4As3Df2",
            "password: hunter2",
            "password: \"hunter2!x9\"",
            "password: \"unterminated",
            "password: 'single\\'quote'",
            "token: configuration",
            "token: self.token.clone(),",
            "secret_key: development",
            "token = /var/run/tea/token.sock",
            "api_key=\"sk-abc123def456ghi789\"",
            "secret: \"aB3dE5fG7hI9jK1m\"",
            "api_key = 0123456789abcdef0123456789abcdef",
            "api_key=Zx9Qw8Er7Ty6Ui5Op4As3Df2.",
            "api-key: \"aB3dE5fG7hI9jK1m\"",
            "Authorization: Bearer abcdef1234567890",
            "authorization: \"Bearer abcdefgh1234\"",
            "{\"token\": \"abc123def456\"}",
            "DEEPSEEK_API_KEY=sk_test_1234567890abcdef",
            "OPENAI_API_KEY=sk-proj-abc123def456ghi789",
            "ANTHROPIC_API_KEY=sk-ant-api03-abcdef0123456789",
            "client_secret=Abc123def456ghi789",
            "passwd = x9Y8z7W6v5U4t3S2",
            "tokenizer: abcdefgh12345678",
            "tokens: abcdefgh12345678",
            "secretary: abcdefgh12345678",
            // PEM blocks
            "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA1234567890\nabcdef\n-----END RSA PRIVATE KEY-----\n",
            "-----BEGIN PRIVATE KEY-----\nMIIEowIBAAKCAQEA1234567890\n",
            "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\nafter",
            "-----BEGIN PRIVATE KEY----------END PRIVATE KEY-----",
            "-----BEGIN sk-abcdefghijkl1234 PRIVATE KEY-----\nbody\n-----END sk-abcdefghijkl1234-----",
            "-----BEGIN FOO-----\nbar\n",
            "-----BEGIN -----BEGIN PRIVATE KEY-----\nbody\n-----END PRIVATE KEY-----\n",
            "sk-abcdefghijkl1234-----BEGIN RSA PRIVATE KEY-----\nbody\n-----END RSA PRIVATE KEY-----\n",
            "-----BEGIN PRIVATE KEY----- no newline",
            // benign code/prose
            "let token = self.state.lock().unwrap().token.clone();",
            "password: bcrypt",
            "password: sha256",
            "secret_key: development",
            "token: parse_token_v2",
            "task-management and disk-usage",
            "The quick brown fox jumps over the lazy dog.",
            "fn main() { let api_key = config.api_key; }",
            "url: https://example.com/api?token=abc",
            "C:/Users/me/key.pem",
            // punctuation and fragments
            " ",
            "\n",
            "\r\n",
            "\r",
            "\"",
            "'",
            "\\",
            "\"\"",
            "''",
            "=",
            ":",
            ";",
            ",",
            "`",
            "(",
            ")",
            "[",
            "]",
            "~",
            "token",
            "secret",
            "api_key",
            "Bearer ",
            "bearer",
            "-----BEGIN ",
            "-----END ",
            "sk-",
            "eyJ",
            "é",
            "中文",
        ]
    }

    fn gen_doc(rng: &mut Rng, frags: &[&str], env_val: &str) -> String {
        let n = 1 + rng.below(14);
        let mut s = String::new();
        for _ in 0..n {
            let pick = rng.below(frags.len() + 1);
            if pick == frags.len() {
                s.push_str(env_val);
            } else {
                s.push_str(frags[pick]);
            }
            // Random separator; sometimes glue fragments directly (boundary stress).
            match rng.below(8) {
                0 | 1 => s.push(' '),
                2 => s.push('\n'),
                3 => s.push('='),
                4 => s.push('"'),
                5 => {}
                6 => s.push('.'),
                _ => s.push(','),
            }
        }
        if rng.below(3) == 0 {
            let extra = 1 + rng.below(6);
            let alphabet = b"abcXYZ_-.:=/\"'\\ \n\t~()[]{},;<>`!?@#%^&*+";
            for _ in 0..extra {
                s.push(alphabet[rng.below(alphabet.len())] as char);
            }
        }
        s
    }

    #[test]
    fn differential_matches_reference_on_corpus_and_generated_inputs() {
        let env_val = "Zx9-unique-secret-value-4242".to_string();
        let env_secrets = vec![env_val.clone(), "0123456789abcdef0123456789abcdef".to_string(), "aB3dE5fG7hI9jK1m".to_string()];
        let frags = planted_fragments();
        let seps = ["", " ", "\n", "=", "\"", ":", ",", ".", "/", "-", "~", "\\"];
        for a in &frags {
            for sep in seps {
                let doc = format!("{a}{sep}{a}");
                let got = super::redact_with_env(&doc, &env_secrets);
                let want = super::reference::ref_redact_secrets_with_env(&doc, &env_secrets);
                assert_eq!(got.as_ref(), want.as_str(), "single fragment mismatch for {doc:?}");
            }
        }
        for a in &frags {
            for b in &frags {
                let doc = format!("{a} {b}");
                let got = super::redact_with_env(&doc, &env_secrets);
                let want = super::reference::ref_redact_secrets_with_env(&doc, &env_secrets);
                assert_eq!(got.as_ref(), want.as_str(), "pair mismatch for {doc:?}");
                let doc2 = format!("{a}{b}");
                let got2 = super::redact_with_env(&doc2, &env_secrets);
                let want2 = super::reference::ref_redact_secrets_with_env(&doc2, &env_secrets);
                assert_eq!(got2.as_ref(), want2.as_str(), "glued pair mismatch for {doc2:?}");
            }
        }
        let mut rng = Rng(0x5EED_1234_ABCD_9876);
        for case in 0..4000 {
            let doc = gen_doc(&mut rng, &frags, &env_val);
            let got = super::redact_with_env(&doc, &env_secrets);
            let want = super::reference::ref_redact_secrets_with_env(&doc, &env_secrets);
            assert_eq!(got.as_ref(), want.as_str(), "generated mismatch case {case}: input={doc:?}");
        }
    }

    #[test]
    fn differential_redact_json_matches_reference() {
        let env_val = "Zx9-unique-secret-value-4242".to_string();
        let env_secrets = vec![env_val.clone()];
        let frags = planted_fragments();
        let mut rng = Rng(0xC0FF_EE00_1234_5678);
        for case in 0..300 {
            let mut obj = serde_json::Map::new();
            let leaves = 1 + rng.below(6);
            for i in 0..leaves {
                let doc = gen_doc(&mut rng, &frags, &env_val);
                let v = match rng.below(4) {
                    0 => serde_json::Value::String(doc),
                    1 => serde_json::json!([doc, 42, null]),
                    2 => serde_json::json!({"nested": doc, "n": 7}),
                    _ => serde_json::json!({"leaf": doc}),
                };
                obj.insert(format!("k{i}"), v);
            }
            let mut a = serde_json::Value::Object(obj);
            let original = a.clone();
            let mut b = a.clone();
            let mut env_snapshot = Some(env_secrets.clone());
            super::redact_json_with(&mut a, &mut env_snapshot);
            super::reference::ref_redact_json_with_env(&mut b, &env_secrets);
            assert_eq!(a, b, "json mismatch case {case} input={original:?}");
        }
    }

    #[test]
    fn public_redact_secrets_matches_reference_with_live_env() {
        let _env = env_test_lock();
        let live: Vec<String> = std::env::vars().filter(|(k, v)| env_name_looks_secret(k) && env_value_looks_secret(v)).map(|(_, v)| v).collect();
        let mut docs: Vec<String> = planted_fragments().iter().map(|s| s.to_string()).collect();
        for v in &live {
            docs.push(format!("prefix {v} suffix"));
            docs.push(format!("token={v}"));
            docs.push(format!("Bearer {v}"));
            docs.push(format!("{v}{v}"));
        }
        docs.push(String::new());
        docs.push("plain text with no secrets at all".to_string());
        for doc in &docs {
            let got = super::redact_secrets(doc);
            let want = super::reference::ref_redact_secrets_with_env(doc, &live);
            assert_eq!(got, want, "public API mismatch for {}", doc.chars().take(120).collect::<String>());
            let cow = super::redact_secrets_cow(doc);
            assert_eq!(cow.as_ref(), want.as_str(), "cow API mismatch");
            if got == *doc {
                assert!(matches!(cow, std::borrow::Cow::Borrowed(_)), "unchanged text must borrow");
            }
        }
        let mut a = serde_json::json!({"a": "plain", "b": docs.iter().filter(|d| !d.is_empty()).take(8).collect::<Vec<_>>(), "n": 1});
        let mut b = a.clone();
        super::redact_json(&mut a);
        let live_for_json: Vec<String> = std::env::vars().filter(|(k, v)| env_name_looks_secret(k) && env_value_looks_secret(v)).map(|(_, v)| v).collect();
        super::reference::ref_redact_json_with_env(&mut b, &live_for_json);
        assert_eq!(a, b);
    }

    #[test]
    fn environment_changes_between_calls_are_observed() {
        let _env = env_test_lock();
        let var = "TEA_REDACT_DIFF_ENV_API_KEY";
        let val1 = "Zx9-first-secret-value-1111";
        let val2 = "Zx9-second-secret-value-2222";
        std::env::set_var(var, val1);
        let out1 = redact_secrets(&format!("a {val1} b {val2} c"));
        assert!(out1.contains(REDACTED) && !out1.contains(val1) && out1.contains(val2), "{out1}");
        std::env::set_var(var, val2);
        let out2 = redact_secrets(&format!("a {val1} b {val2} c"));
        assert!(out2.contains(val1) && !out2.contains(val2), "{out2}");
        std::env::remove_var(var);
        let out3 = redact_secrets(&format!("a {val1} b {val2} c"));
        assert_eq!(out3, format!("a {val1} b {val2} c"));
    }

    #[test]
    fn planted_secrets_never_survive_and_benign_code_is_preserved() {
        use super::reference::ref_redact_secrets_with_env;
        let mut rng = Rng(0xBEEF_0BAD_F00D_1234);
        let token_secrets = [
            "sk-abcdef0123456789ABCDEF",
            "ghp_1234567890abcdefXYZ",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
        ];
        let contexts = ["here: {} done", "({})\n{}\n", "let x = {};", "Authorization: Bearer {}"];
        for _ in 0..300 {
            let s = token_secrets[rng.below(token_secrets.len())];
            let ctx = contexts[rng.below(contexts.len())];
            let doc = match ctx.matches("{}").count() {
                2 => ctx.replacen("{}", s, 1).replacen("{}", s, 1),
                _ => ctx.replacen("{}", s, 1),
            };
            let out = redact_secrets(&doc);
            assert!(!out.contains(s), "secret {s:?} survived in output {out:?}");
            assert_eq!(out, ref_redact_secrets_with_env(&doc, &[]), "reference mismatch for {doc:?}");
        }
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
            "task-management and disk-usage",
        ] {
            assert_eq!(redact_secrets(line), line, "must not corrupt source/prose: {line}");
        }
    }
}

#[cfg(test)]
#[path = "redact_props.rs"]
mod props;
