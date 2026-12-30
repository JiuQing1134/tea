//! Minimal RFC 3339 timestamp parsing and epoch helpers — enough for Claude,
//! Codex and Tea timestamps without pulling in a date/time dependency. All
//! trace timestamps are stored as Unix epoch milliseconds (`u64`, UTC).

use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the Unix epoch for "now" (0 if the clock is before 1970).
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Convert a raw epoch number to milliseconds, treating values below
/// `100_000_000_000` as seconds and larger values as milliseconds. Codex logs
/// mix second-based `started_at` fields with millisecond `*_at_ms` fields.
pub fn epoch_to_ms(raw: u64) -> u64 {
    if raw >= 100_000_000_000 {
        raw
    } else {
        raw.saturating_mul(1000)
    }
}

/// Parse an RFC 3339 / ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`)
/// into Unix epoch milliseconds (UTC).
///
/// Fractional digits beyond milliseconds are truncated (never rounded), a
/// missing timezone designator is treated as UTC, and `T`/`t`/space are all
/// accepted as the date/time separator. Returns `None` for malformed input or
/// timestamps before 1970.
pub fn parse_rfc3339_ms(input: &str) -> Option<u64> {
    let s = input.trim().as_bytes();
    if s.len() < 19 {
        return None;
    }
    let year = parse_digits(s, 0, 4)? as i64;
    if s[4] != b'-' {
        return None;
    }
    let month = parse_digits(s, 5, 2)? as i64;
    if s[7] != b'-' {
        return None;
    }
    let day = parse_digits(s, 8, 2)? as i64;
    if !matches!(s[10], b'T' | b't' | b' ') {
        return None;
    }
    let hour = parse_digits(s, 11, 2)? as i64;
    if s[13] != b':' {
        return None;
    }
    let minute = parse_digits(s, 14, 2)? as i64;
    if s[16] != b':' {
        return None;
    }
    let second = parse_digits(s, 17, 2)? as i64;
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let mut i = 19usize;
    let mut frac_ms = 0u64;
    if i < s.len() && s[i] == b'.' {
        i += 1;
        let start = i;
        let mut scale = 100u64;
        while i < s.len() && s[i].is_ascii_digit() {
            if scale > 0 {
                frac_ms += u64::from(s[i] - b'0') * scale;
                scale /= 10;
            }
            i += 1;
        }
        if i == start {
            return None;
        }
    }

    let offset_secs: i64 = if i == s.len() {
        0
    } else {
        match s[i] {
            b'Z' | b'z' => {
                i += 1;
                0
            }
            sign @ (b'+' | b'-') => {
                let oh = parse_digits(s, i + 1, 2)? as i64;
                if s.get(i + 3) != Some(&b':') {
                    return None;
                }
                let om = parse_digits(s, i + 4, 2)? as i64;
                if oh > 23 || om > 59 {
                    return None;
                }
                i += 6;
                let total = oh * 3600 + om * 60;
                if sign == b'+' {
                    total
                } else {
                    -total
                }
            }
            _ => return None,
        }
    };
    if i != s.len() {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let secs = days.checked_mul(86_400)?.checked_add(hour * 3600 + minute * 60 + second)?.checked_sub(offset_secs)?;
    if secs < 0 {
        return None;
    }
    (secs as u64).checked_mul(1000)?.checked_add(frac_ms)
}

/// Parse a JSON timestamp value: RFC 3339 strings, integer seconds/millis
/// (auto-detected by magnitude) or non-negative fractional epoch seconds.
pub fn parse_timestamp_value(value: &Value) -> Option<u64> {
    match value {
        Value::String(s) => parse_rfc3339_ms(s),
        Value::Number(n) => {
            if let Some(raw) = n.as_u64() {
                Some(epoch_to_ms(raw))
            } else {
                let secs = n.as_f64().filter(|f| f.is_finite() && *f >= 0.0)?;
                if secs >= 100_000_000_000.0 {
                    Some(secs as u64)
                } else {
                    Some((secs * 1000.0) as u64)
                }
            }
        }
        _ => None,
    }
}

fn parse_digits(s: &[u8], start: usize, count: usize) -> Option<u32> {
    let end = start.checked_add(count)?;
    if end > s.len() {
        return None;
    }
    let mut value = 0u32;
    for &byte in &s[start..end] {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    Some(value)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Days since 1970-01-01 for a proleptic Gregorian civil date
/// (Howard Hinnant's `days_from_civil` algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_known_instants() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_ms("2026-12-30T05:14:15.664Z"), Some(1_798_607_655_664));
        assert_eq!(parse_rfc3339_ms("2026-12-30T05:14:15Z"), Some(1_798_607_655_000));
        assert_eq!(parse_rfc3339_ms("2024-02-29T12:00:00+08:00"), Some(1_709_179_200_000));
        assert_eq!(parse_rfc3339_ms("2026-12-28T00:29:35.1234567Z"), Some(1_798_417_775_123));
        assert_eq!(parse_rfc3339_ms("2000-01-01T00:00:00-05:00"), Some(946_702_800_000));
        assert_eq!(parse_rfc3339_ms("2026-03-01T00:00:00.5Z"), Some(1_772_323_200_500));
        // Space separator + missing zone treated as UTC.
        assert_eq!(parse_rfc3339_ms("2026-12-30 05:14:15.664"), Some(1_798_607_655_664));
        // Surrounding whitespace is ignored.
        assert_eq!(parse_rfc3339_ms("  1970-01-01T00:00:00Z \n"), Some(0));
    }

    #[test]
    fn rejects_malformed_timestamps() {
        for bad in [
            "",
            "2026-12-30",
            "2026-13-01T00:00:00Z",
            "2026-02-30T00:00:00Z",
            "2025-02-29T00:00:00Z",
            "2026-12-30T24:00:00Z",
            "2026-12-30T00:60:00Z",
            "2026-12-30T00:00:60Z",
            "2026-12-30T00:00:00.Z",
            "2026-12-30T00:00:00+0800",
            "2026-12-30T00:00:00+25:00",
            "2026-12-30T00:00:00X",
            "1969-12-31T23:59:59Z",
            "not-a-date",
        ] {
            assert_eq!(parse_rfc3339_ms(bad), None, "should reject {bad:?}");
        }
    }

    #[test]
    fn epoch_conversion_auto_detects_units() {
        assert_eq!(epoch_to_ms(1_798_607_655), 1_798_607_655_000);
        assert_eq!(epoch_to_ms(1_798_607_655_664), 1_798_607_655_664);
        assert_eq!(parse_timestamp_value(&json!("2026-12-30T05:14:15.664Z")), Some(1_798_607_655_664));
        assert_eq!(parse_timestamp_value(&json!(1_798_389_135)), Some(1_798_389_135_000));
        assert_eq!(parse_timestamp_value(&json!(1_798_389_135_578u64)), Some(1_798_389_135_578));
        assert_eq!(parse_timestamp_value(&json!(1_798_389_135.5)), Some(1_798_389_135_500));
        assert_eq!(parse_timestamp_value(&json!(null)), None);
        assert_eq!(parse_timestamp_value(&json!(true)), None);
    }

    #[test]
    fn now_ms_is_after_2020() {
        assert!(now_ms() > 1_577_836_800_000);
    }
}
