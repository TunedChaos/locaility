// crates/locaility-core/src/clock.rs
//! Minimal UTC time helpers. The gateway stores timestamps as UTC ISO 8601 with
//! second precision ("YYYY-MM-DDTHH:MM:SS+00:00") so they sort lexicographically
//! and the usage report can filter with a plain string comparison. No external
//! date crate is used; the civil-date algorithms are Howard Hinnant's.

use std::time::{SystemTime, UNIX_EPOCH};

/// Current UTC time as "YYYY-MM-DDTHH:MM:SS+00:00".
pub fn utc_now_iso() -> String {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    epoch_to_utc_iso(epoch)
}

/// A unique id for a request that arrived without an X-LOCAILITY-Task header.
/// Each headerless request becomes its own one-round task (nanos plus a
/// counter, no external crate).
pub fn new_request_task_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "req_{nanos:x}{:04x}",
        COUNTER.fetch_add(1, Ordering::Relaxed) & 0xffff
    )
}

/// Current UTC date as "YYYY-MM-DD".
pub fn utc_today_iso() -> String {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = epoch.div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Compact UTC timestamp "YYYYMMDD-HHMMSS" for backup suffixes.
pub fn utc_compact_stamp() -> String {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = epoch.div_euclid(86_400);
    let secs_of_day = epoch.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

#[allow(dead_code)]
/// Current UTC (hour, minute).
pub fn utc_hh_mm() -> (u32, u32) {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let secs_of_day = epoch.rem_euclid(86_400) as u32;
    (secs_of_day / 3600, (secs_of_day % 3600) / 60)
}

/// Current local wall-clock hour and minute. Quiet hours are defined in the
/// machine's local time (docs/model-finder.md), so the finder uses this
/// instead of the UTC clock.
pub fn local_hh_mm() -> (u32, u32) {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let secs_of_day = local_secs_of_day(epoch).unwrap_or_else(|| epoch.rem_euclid(86_400));
    let secs_of_day = secs_of_day.rem_euclid(86_400) as u32;
    (secs_of_day / 3600, (secs_of_day % 3600) / 60)
}

#[cfg(unix)]
fn local_secs_of_day(_epoch: i64) -> Option<i64> {
    // Ask the system date tool, which honors TZ and /etc/localtime, so no
    // extra crate or libc struct layout is needed.
    let out = std::process::Command::new("date")
        .arg("+%H %M %S")
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let mut parts = text.split_whitespace();
    let hh: i64 = parts.next()?.parse().ok()?;
    let mm: i64 = parts.next()?.parse().ok()?;
    let ss: i64 = parts.next()?.parse().ok()?;
    Some(hh * 3600 + mm * 60 + ss)
}

#[cfg(windows)]
fn local_secs_of_day(_epoch: i64) -> Option<i64> {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTimeWin {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    extern "system" {
        fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
    }
    let mut st = SystemTimeWin::default();
    // SAFETY: GetLocalTime only writes into the SYSTEMTIME struct we pass.
    unsafe { GetLocalTime(&mut st) };
    Some(i64::from(st.hour) * 3600 + i64::from(st.minute) * 60 + i64::from(st.second))
}

#[cfg(not(any(unix, windows)))]
fn local_secs_of_day(_epoch: i64) -> Option<i64> {
    None
}

/// Seconds east of UTC (for example -18000 for UTC-5) straight from the
/// system `date +%z` tool. Reading the offset in one shot avoids the
/// second-boundary straddle that two separate clock reads can cause.
#[cfg(unix)]
fn unix_utc_offset_secs() -> Option<i64> {
    let out = std::process::Command::new("date")
        .arg("+%z")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    parse_tz_offset(text.trim())
}

/// Parse a standalone timezone offset ("+HHMM", "-HHMM", "+HH:MM", "-HH:MM",
/// "+HH", "-HH") into seconds east of UTC. Rejects empty input, missing or
/// wrong signs, non-ASCII digits, trailing garbage, and out-of-range hours or
/// minutes. Kept separate from `parse_offset`, which only reads the offset
/// prefix of an ISO 8601 timestamp.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn parse_tz_offset(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let bytes = trimmed.as_bytes();
    let sign = match bytes.first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let body = &trimmed[1..];
    if !body.is_ascii() {
        return None;
    }
    let (hh, mm) = match body.len() {
        2 => (parse_two_digits(body)?, 0),
        4 => (parse_two_digits(&body[..2])?, parse_two_digits(&body[2..])?),
        5 if body.as_bytes()[2] == b':' => {
            (parse_two_digits(&body[..2])?, parse_two_digits(&body[3..])?)
        }
        _ => return None,
    };
    if hh > 14 || mm >= 60 || (hh == 14 && mm != 0) {
        return None;
    }
    Some(sign * (hh * 3600 + mm * 60))
}

/// Parse exactly two ASCII digits into an i64 in 0..=99, rejecting signs,
/// spaces, and any other character.
#[cfg_attr(not(unix), allow(dead_code))]
fn parse_two_digits(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 2 || !b[0].is_ascii_digit() || !b[1].is_ascii_digit() {
        return None;
    }
    Some(i64::from(b[0] - b'0') * 10 + i64::from(b[1] - b'0'))
}

/// Derive the local UTC offset from local and UTC seconds-of-day. Pure so it
/// can be tested without the wall clock: wraps the day difference into
/// (-43_200, 43_200] and rounds to the nearest minute, so one-second jitter
/// between two clock reads cannot flip the result to a neighboring minute.
fn utc_offset_from_day_secs(local_secs: i64, utc_secs: i64) -> i64 {
    let mut diff = local_secs - utc_secs;
    if diff > 43_200 {
        diff -= 86_400;
    } else if diff < -43_200 {
        diff += 86_400;
    }
    (diff + 30).div_euclid(60) * 60
}

/// Seconds east of UTC for the system local timezone right now (for example
/// -18000 for UTC-5). None when the local time cannot be determined.
pub fn local_utc_offset_secs() -> Option<i64> {
    #[cfg(unix)]
    if let Some(offset) = unix_utc_offset_secs() {
        return Some(offset);
    }
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let local = local_secs_of_day(epoch)?;
    let utc = epoch.rem_euclid(86_400);
    Some(utc_offset_from_day_secs(local, utc))
}

/// Current days since the Unix epoch (UTC).
pub fn utc_date_days() -> i64 {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    epoch.div_euclid(86_400)
}

/// Parse `"YYYY-MM-DD"` (prefix) into days since Unix epoch.
pub fn parse_ymd_days(s: &str) -> Option<i64> {
    let date = s.trim().get(..10)?;
    let y: i64 = date.get(0..4)?.parse().ok()?;
    if &date[4..5] != "-" || &date[7..8] != "-" {
        return None;
    }
    let m: u32 = date.get(5..7)?.parse().ok()?;
    let d: u32 = date.get(8..10)?.parse().ok()?;
    Some(days_from_civil(y, m, d))
}

/// Epoch seconds -> UTC ISO 8601 with second precision.
pub fn epoch_to_utc_iso(epoch: i64) -> String {
    let days = epoch.div_euclid(86_400);
    let secs_of_day = epoch.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
        year,
        month,
        day,
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

/// Days since the Unix epoch (possibly negative) -> (year, month, day).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// (year, month, day) -> days since the Unix epoch.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m as i64 - 3 } else { m as i64 + 9 };
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Normalize an ISO 8601 timestamp to UTC second precision. Returns None if the
/// input cannot be parsed. Naive timestamps are treated as UTC.
pub fn normalize_ts(raw: &str) -> Option<String> {
    let epoch = iso_to_epoch(raw)?;
    Some(epoch_to_utc_iso(epoch))
}

/// The "since" query parameter is ISO 8601 or epoch seconds; returns epoch
/// seconds as a float, or None when the value is empty or unparseable.
pub fn parse_since(value: &str) -> Option<f64> {
    if value.is_empty() {
        return None;
    }
    if let Ok(epoch) = value.parse::<f64>() {
        return Some(epoch);
    }
    iso_to_epoch(value).map(|epoch| epoch as f64)
}

/// Parse "YYYY-MM-DDTHH:MM:SS[.fff][Z|±HH:MM|±HHMM|±HH]" into epoch seconds UTC.
fn iso_to_epoch(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    if &s[4..5] != "-" {
        return None;
    }
    let month: u32 = s.get(5..7)?.parse().ok()?;
    if &s[7..8] != "-" {
        return None;
    }
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let sep = s.as_bytes()[10];
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    if &s[13..14] != ":" {
        return None;
    }
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    if &s[16..17] != ":" {
        return None;
    }
    let second: i64 = s.get(17..19)?.parse().ok()?;

    let mut offset_secs: i64 = 0;
    let mut idx = 19;
    // Optional fractional seconds.
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        let start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == start {
            return None;
        }
    }
    if idx < bytes.len() {
        match bytes[idx] {
            b'Z' | b'z' => offset_secs = 0,
            b'+' | b'-' => {
                let sign = if bytes[idx] == b'-' { -1 } else { 1 };
                idx += 1;
                let rest = s.get(idx..)?;
                let (oh, om) = parse_offset(rest)?;
                offset_secs = sign * (oh * 3600 + om * 60);
            }
            _ => return None,
        }
    }

    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs)
}

/// Parse "HH:MM", "HHMM", or "HH" from the start of `rest`.
fn parse_offset(rest: &str) -> Option<(i64, i64)> {
    let b = rest.as_bytes();
    if b.len() < 2 {
        return None;
    }
    let hh: i64 = rest.get(0..2)?.parse().ok()?;
    if b.len() >= 5 && b[2] == b':' {
        let mm: i64 = rest.get(3..5)?.parse().ok()?;
        Some((hh, mm))
    } else if b.len() >= 4 {
        let mm: i64 = rest.get(2..4)?.parse().ok()?;
        Some((hh, mm))
    } else {
        Some((hh, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_roundtrip() {
        // 2026-12-14T12:34:56+00:00
        let iso = "2026-12-14T12:34:56+00:00";
        let epoch = iso_to_epoch(iso).unwrap();
        assert_eq!(epoch_to_utc_iso(epoch), iso);
    }

    #[test]
    fn offset_is_converted_to_utc() {
        // 05:00 at +05:00 is 00:00 UTC.
        assert_eq!(
            normalize_ts("2026-01-02T05:00:00+05:00").unwrap(),
            "2026-01-02T00:00:00+00:00"
        );
        assert_eq!(
            normalize_ts("2026-01-01T23:30:00Z").unwrap(),
            "2026-01-01T23:30:00+00:00"
        );
    }

    #[test]
    fn known_epoch_values() {
        assert_eq!(epoch_to_utc_iso(0), "1970-01-01T00:00:00+00:00");
        assert_eq!(epoch_to_utc_iso(1_700_000_000), "2023-11-14T22:13:20+00:00");
    }

    #[test]
    fn local_utc_offset_is_valid() {
        if let Some(offset) = local_utc_offset_secs() {
            assert_eq!(
                offset % 60,
                0,
                "offset {} should be multiple of 60s",
                offset
            );
            assert!(
                offset.abs() <= 14 * 3600,
                "offset {} should be within +/-14h",
                offset
            );
        }
    }

    #[test]
    fn parse_tz_offset_valid_formats() {
        assert_eq!(parse_tz_offset("+0000"), Some(0));
        assert_eq!(parse_tz_offset("-0500"), Some(-5 * 3600));
        assert_eq!(parse_tz_offset("+0530"), Some(5 * 3600 + 1800));
        assert_eq!(parse_tz_offset("-0330"), Some(-(3 * 3600 + 1800)));
        assert_eq!(parse_tz_offset("+05:30"), Some(5 * 3600 + 1800));
        assert_eq!(parse_tz_offset("-03:30"), Some(-(3 * 3600 + 1800)));
        assert_eq!(parse_tz_offset("+00"), Some(0));
        assert_eq!(parse_tz_offset("+1400"), Some(14 * 3600));
        assert_eq!(parse_tz_offset("-1200"), Some(-12 * 3600));
        assert_eq!(parse_tz_offset("  -0500  "), Some(-5 * 3600));
    }

    #[test]
    fn parse_tz_offset_rejects_bad_input() {
        for bad in [
            "",
            "   ",
            "0500",
            "+abcd",
            "+",
            "+0500extra",
            "+1500",
            "+1430",
            "+0560",
            "-05:60",
            "+5:00",
            "+éé",
        ] {
            assert_eq!(parse_tz_offset(bad), None, "should reject {bad:?}");
        }
    }

    #[test]
    fn utc_offset_from_day_secs_is_jitter_tolerant() {
        // Stable positive offset, plus and minus 1s of read jitter.
        let plus = 5 * 3600 + 1800;
        assert_eq!(utc_offset_from_day_secs(plus, 0), plus);
        assert_eq!(utc_offset_from_day_secs(plus - 1, 0), plus);
        assert_eq!(utc_offset_from_day_secs(plus + 1, 0), plus);
        // Stable negative offset: local 18:00 vs UTC 23:00, with jitter.
        let minus = -5 * 3600;
        assert_eq!(utc_offset_from_day_secs(18 * 3600, 23 * 3600), minus);
        assert_eq!(utc_offset_from_day_secs(18 * 3600 - 1, 23 * 3600), minus);
        assert_eq!(utc_offset_from_day_secs(18 * 3600 + 1, 23 * 3600), minus);
        // Midnight wraparound: UTC+05:00 at local 01:00 vs UTC 20:00 previous day.
        assert_eq!(utc_offset_from_day_secs(3600, 20 * 3600), 5 * 3600);
        assert_eq!(utc_offset_from_day_secs(3600 - 1, 20 * 3600), 5 * 3600);
        assert_eq!(utc_offset_from_day_secs(3600 + 1, 20 * 3600), 5 * 3600);
        // Negative midnight wraparound: UTC-05:00 at local 20:00 vs UTC 01:00 next day.
        assert_eq!(utc_offset_from_day_secs(20 * 3600, 3600), -5 * 3600);
        assert_eq!(utc_offset_from_day_secs(20 * 3600 - 1, 3600), -5 * 3600);
        assert_eq!(utc_offset_from_day_secs(20 * 3600 + 1, 3600), -5 * 3600);
    }
}
