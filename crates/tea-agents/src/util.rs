//! Small std-only helpers shared by the adapters: timestamps, JSONL tail reading and
//! text cleanup. Keeping them dependency-free makes the crate build anywhere.

use serde_json::Value;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

pub fn unix_from_secs(secs: u64) -> i64 {
    secs.min(i64::MAX as u64) as i64
}

/// Convert a civil date to days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Parse the ISO-8601 timestamps written by Claude Code / Codex (`2026-12-29T03:05:17.383Z`,
/// with optional fractional seconds and `+HH:MM` / `-HH:MM` offsets) into Unix seconds.
pub fn parse_iso_ts(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 19 || !s.is_ascii() {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || (bytes[10] != b'T' && bytes[10] != b' ') || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: i64 = s[5..7].parse().ok()?;
    let d: i64 = s[8..10].parse().ok()?;
    let hh: i64 = s[11..13].parse().ok()?;
    let mm: i64 = s[14..16].parse().ok()?;
    let ss: i64 = s[17..19].parse().ok()?;
    let mut rest = &s[19..];
    if let Some(stripped) = rest.strip_prefix('.') {
        let digits = stripped.bytes().take_while(|b| b.is_ascii_digit()).count();
        rest = &stripped[digits..];
    }
    let mut offset = 0i64;
    match rest.as_bytes().first().copied() {
        Some(b'Z') | Some(b'z') | None => {}
        Some(b'+') | Some(b'-') => {
            let sign = if rest.as_bytes()[0] == b'+' { 1 } else { -1 };
            let tz = &rest[1..];
            if tz.len() >= 5 && tz.as_bytes()[2] == b':' {
                let oh: i64 = tz[0..2].parse().ok()?;
                let om: i64 = tz[3..5].parse().ok()?;
                offset = sign * (oh * 3600 + om * 60);
            }
        }
        _ => {}
    }
    Some(days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss - offset)
}

/// Parse an epoch timestamp that may be seconds or milliseconds.
pub fn parse_epoch_value(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return Some(if n > 100_000_000_000 { n / 1000 } else { n });
    }
    if let Some(n) = v.as_f64() {
        let n = n as i64;
        return Some(if n > 100_000_000_000 { n / 1000 } else { n });
    }
    v.as_str().and_then(parse_iso_ts)
}

pub fn mtime_secs(path: &Path) -> i64 {
    std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Read the last `max_bytes` of a file as text. When the file is larger than the window,
/// the leading partial line is dropped so every returned line is complete JSON. Returns
/// `(text, truncated)`.
pub fn read_tail_text(path: &Path, max_bytes: u64) -> std::io::Result<(String, bool)> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let truncated = len > max_bytes;
    let start = if truncated { len - max_bytes } else { 0 };
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity(max_bytes.min(32 * 1024 * 1024) as usize);
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        if let Some(nl) = text.find('\n') {
            Ok((text[nl + 1..].to_string(), true))
        } else {
            Ok((String::new(), true))
        }
    } else {
        Ok((text, false))
    }
}

/// Parse JSONL lines from the tail window, skipping malformed / oversized lines.
pub fn parse_jsonl_tail(path: &Path, max_bytes: u64) -> std::io::Result<(Vec<Value>, bool)> {
    let (text, truncated) = read_tail_text(path, max_bytes)?;
    Ok((parse_jsonl_str(&text), truncated))
}

pub fn parse_jsonl_str(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.len() > 8 * 1024 * 1024 {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            out.push(v);
        }
    }
    out
}

/// Read the head of a file (first `max_bytes`) for cheap metadata extraction.
pub fn read_head_text(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; max_bytes as usize];
    let n = f.read(&mut buf)?;
    buf.truncate(n);
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Remove common ANSI escape sequences (CSI / OSC) from terminal output.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' {
                            break;
                        }
                        if n == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Shorten `s` to about `max` characters by leaving out the middle. What a check prints
/// ends with the reason why it failed.
pub fn head_and_tail(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    let byte_at = |index: usize| s.char_indices().nth(index).map_or(s.len(), |(byte, _)| byte);
    let (head, tail) = (max / 4, max - max / 4);
    format!("{}\n[… {} characters left out …]\n{}", &s[..byte_at(head)], count - max, &s[byte_at(count - tail)..])
}

pub fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Remove `<system-reminder>…</system-reminder>` blocks from user text.
pub fn strip_system_reminders(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("<system-reminder>") {
        out.push_str(&rest[..start]);
        let after = &rest[start + "<system-reminder>".len()..];
        match after.find("</system-reminder>") {
            Some(end) => rest = &after[end + "</system-reminder>".len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Return the first non-empty line, collapsed and truncated for titles.
pub fn title_from_text(s: &str, max: usize) -> String {
    for line in strip_system_reminders(s).lines() {
        let line = collapse_ws(line);
        if !line.is_empty() && !line.starts_with('<') {
            return truncate_chars(&line, max);
        }
    }
    String::new()
}

/// Read a JSON file, returning None when missing/corrupt.
pub fn read_json(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_timestamps_parse_with_fraction_and_offsets() {
        assert_eq!(parse_iso_ts("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso_ts("2026-12-29T03:05:17.383Z"), parse_iso_ts("2026-12-29T03:05:17Z"));
        assert_eq!(parse_iso_ts("2026-12-29T11:05:17+08:00"), parse_iso_ts("2026-12-29T03:05:17Z"));
        assert_eq!(parse_iso_ts("nope"), None);
    }

    #[test]
    fn long_output_loses_its_middle() {
        assert_eq!(head_and_tail("短文", 2), "短文");
        let text: String = ('a'..='z').collect();
        assert_eq!(head_and_tail(&text, 8), "ab\n[… 18 characters left out …]\nuvwxyz");
        assert_eq!(head_and_tail("一二三四五六七八九", 4), "一\n[… 5 characters left out …]\n七八九");
    }

    #[test]
    fn strip_ansi_removes_colour_and_osc() {
        assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m ok"), "red ok");
        assert_eq!(strip_ansi("a\u{1b}]0;title\u{7}b"), "ab");
    }

    #[test]
    fn system_reminders_are_removed_and_title_taken_from_first_real_line() {
        let raw = "<system-reminder>secret</system-reminder>\n\n  Fix the build  \nsecond line";
        assert_eq!(strip_system_reminders(raw), "Fix the build  \nsecond line");
        assert_eq!(title_from_text(raw, 40), "Fix the build");
    }

    #[test]
    fn epoch_values_accept_seconds_and_millis() {
        assert_eq!(parse_epoch_value(&serde_json::json!(1_700_000_000)), Some(1_700_000_000));
        assert_eq!(parse_epoch_value(&serde_json::json!(1_700_000_000_000u64)), Some(1_700_000_000));
    }
}
