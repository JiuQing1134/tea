//! Minimal UTC RFC-3339 formatting and parsing plus SystemTime helpers, so the
//! crate needs no date/time dependency.

use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds since the Unix epoch for `t` (negative before 1970).
pub(crate) fn system_time_secs(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs().min(i64::MAX as u64) as i64,
        Err(e) => -(e.duration().as_secs().min(i64::MAX as u64) as i64),
    }
}

/// Current time as Unix seconds.
pub(crate) fn now_unix_secs() -> i64 {
    system_time_secs(SystemTime::now())
}

/// Seconds since the Unix epoch from a file's modification time.
pub(crate) fn mtime_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified().map(system_time_secs).unwrap_or(0)
}

/// Nanoseconds-since-epoch stamp used to detect file changes in the manifest
/// (wrapping to `u64`, which covers dates up to year ~2554; 0 on error).
pub(crate) fn mtime_ns(meta: &std::fs::Metadata) -> u64 {
    meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos() as u64).unwrap_or(0)
}

/// Convert Unix epoch seconds to `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn format_rfc3339_secs(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let (hh, mm, ss) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

/// Parse an RFC-3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`) to
/// Unix seconds. Fractional seconds are truncated. Returns `None` when the
/// text is not a valid timestamp.
pub(crate) fn parse_rfc3339_secs(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 20 {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = s.get(range)?;
        if !part.bytes().all(|c| c.is_ascii_digit()) || part.is_empty() {
            return None;
        }
        part.parse::<i64>().ok()
    };
    let year = num(0..4)?;
    if b[4] != b'-' {
        return None;
    }
    let month = num(5..7)?;
    if b[7] != b'-' {
        return None;
    }
    let day = num(8..10)?;
    if !(b[10] == b'T' || b[10] == b't' || b[10] == b' ') {
        return None;
    }
    let hour = num(11..13)?;
    if b[13] != b':' {
        return None;
    }
    let minute = num(14..16)?;
    if b[16] != b':' {
        return None;
    }
    let second = num(17..19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    let mut i = 19usize;
    // Optional fractional seconds.
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    if i >= b.len() {
        return None;
    }
    let offset_secs: i64 = match b[i] {
        b'Z' | b'z' => {
            i += 1;
            0
        }
        b'+' | b'-' => {
            let sign = if b[i] == b'+' { 1 } else { -1 };
            let rest = s.get(i + 1..)?;
            let rb = rest.as_bytes();
            if rb.len() != 5 || rb[2] != b':' || !rb[0].is_ascii_digit() || !rb[1].is_ascii_digit() || !rb[3].is_ascii_digit() || !rb[4].is_ascii_digit() {
                return None;
            }
            let oh = (rb[0] - b'0') as i64 * 10 + (rb[1] - b'0') as i64;
            let om = (rb[3] - b'0') as i64 * 10 + (rb[4] - b'0') as i64;
            if oh > 23 || om > 59 {
                return None;
            }
            i += 6;
            sign * (oh * 3600 + om * 60)
        }
        _ => return None,
    };
    if i != b.len() {
        return None;
    }
    // Leap second is clamped to the last representable second of the minute.
    let second = second.min(59);
    let days = days_from_civil(year, month as u32, day as u32);
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Civil date `(year, month, day)` for days since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_parses_known_timestamps() {
        assert_eq!(format_rfc3339_secs(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339_secs(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(format_rfc3339_secs(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(parse_rfc3339_secs("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_secs("2023-11-14T22:13:20Z"), Some(1_700_000_000));
        assert_eq!(parse_rfc3339_secs("2023-11-14T22:13:20.123456789Z"), Some(1_700_000_000));
        assert_eq!(parse_rfc3339_secs("2023-11-15T00:13:20+02:00"), Some(1_700_000_000));
        assert_eq!(parse_rfc3339_secs("2023-11-14T21:13:20-01:00"), Some(1_700_000_000));
        assert_eq!(parse_rfc3339_secs("garbage"), None);
        assert_eq!(parse_rfc3339_secs("2023-13-14T22:13:20Z"), None);
        assert_eq!(parse_rfc3339_secs("2023-11-14T22:13:20"), None);
    }

    #[test]
    fn roundtrips_every_modern_day_and_handles_pre_epoch() {
        for day in (-20_000i64..25_000).step_by(37) {
            let secs = day * 86_400 + 12_345;
            let text = format_rfc3339_secs(secs);
            assert_eq!(parse_rfc3339_secs(&text), Some(secs), "{text}");
        }
        assert_eq!(format_rfc3339_secs(-1), "1969-12-31T23:59:59Z");
        assert_eq!(parse_rfc3339_secs("1969-12-31T23:59:59Z"), Some(-1));
    }

    #[test]
    fn system_time_helpers() {
        assert_eq!(system_time_secs(UNIX_EPOCH), 0);
        assert_eq!(format_rfc3339_secs(system_time_secs(UNIX_EPOCH + std::time::Duration::from_secs(60))), "1970-01-01T00:01:00Z");
        assert!(now_unix_secs() > 1_700_000_000);
    }
}
