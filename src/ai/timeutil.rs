//! UTC civil-time helpers for usage windows, billing cycles and reset timestamps.
//!
//! All timestamps are Unix seconds. Conversions use Howard Hinnant's `days_from_civil`
//! / `civil_from_days` algorithms (the same ones behind `linux::fmt_ts`); no external
//! date crate. Weeks start on Monday (ISO). A "month" is a calendar month in UTC.
use crate::linux::fmt_ts;

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy
}

/// (year, month 1-12, day 1-31) for a day count since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Unix seconds -> day index (days since epoch, UTC).
pub fn day_index(secs: u64) -> u64 {
    secs / 86_400
}

/// Start of the UTC day containing `secs`.
pub fn day_start(secs: u64) -> u64 {
    day_index(secs) * 86_400
}

/// Start of the ISO week (Monday 00:00 UTC) containing `secs`.
pub fn week_start(secs: u64) -> u64 {
    let days = day_index(secs) as i64;
    // 1970-01-01 was a Thursday; shift so Monday = 0
    let dow = (days + 3).rem_euclid(7);
    ((days - dow).max(0)) as u64 * 86_400
}

/// (year, month, day) of a timestamp.
pub fn civil(secs: u64) -> (i64, u32, u32) {
    civil_from_days(day_index(secs) as i64)
}

/// Sortable month key: year*12 + (month-1).
pub fn month_index(secs: u64) -> u64 {
    let (y, m, _) = civil(secs);
    (y * 12 + m as i64 - 1) as u64
}

/// Start of the UTC month containing `secs`.
pub fn month_start(secs: u64) -> u64 {
    let (y, m, _) = civil(secs);
    days_from_civil(y, m, 1) as u64 * 86_400
}

/// Start of the month `n` months after the month containing `secs` (n may be negative).
pub fn month_add(secs: u64, n: i64) -> u64 {
    let (y, m, _) = civil(secs);
    let k = y * 12 + m as i64 - 1 + n;
    days_from_civil(k.div_euclid(12), (k.rem_euclid(12) + 1) as u32, 1) as u64 * 86_400
}

/// "YYYY-MM-DD" for a day index.
pub fn fmt_day(idx: u64) -> String {
    let (y, m, d) = civil_from_days(idx as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Parse a day index from "YYYY-MM-DD".
pub fn parse_day(s: &str) -> Option<u64> {
    let (y, m, d) = scan_ymd(s)?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d) as u64)
}

fn scan_ymd(s: &str) -> Option<(i64, u32, u32)> {
    let b = s.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y = s.get(0..4)?.parse::<i64>().ok()?;
    let m = s.get(5..7)?.parse::<u32>().ok()?;
    let d = s.get(8..10)?.parse::<u32>().ok()?;
    Some((y, m, d))
}

/// Parse an ISO-8601 timestamp ("2026-12-05T09:00:31.400196305Z", with optional
/// `±HH:MM`/`±HHMM` offset, space instead of `T`, or a plain "YYYY-MM-DD") to Unix seconds.
pub fn parse_iso(s: &str) -> Option<u64> {
    let s = s.trim();
    let (y, mo, d) = scan_ymd(s)?;
    let mut rest = &s[10..];
    if rest.is_empty() {
        return Some(days_from_civil(y, mo, d) as u64);
    }
    let first = rest.as_bytes()[0];
    if first != b'T' && first != b't' && first != b' ' && first != b'_' {
        return None;
    }
    rest = &rest[1..];
    let hh: u64 = rest.get(0..2)?.parse().ok()?;
    let mut rest2 = &rest[2..];
    let mut mm = 0u64;
    let mut ss = 0u64;
    if rest2.starts_with(':') {
        mm = rest2.get(1..3)?.parse().ok()?;
        rest2 = &rest2[3..];
        if rest2.starts_with(':') {
            ss = rest2.get(1..3).and_then(|x| x.parse().ok()).unwrap_or(0);
            rest2 = if rest2.len() >= 3 { &rest2[3..] } else { "" };
        }
    }
    if hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // fraction (ignored: sub-second precision is not needed) and offset
    if let Some(r) = rest2.strip_prefix('.') {
        rest2 = &r[r.chars().take_while(|c| c.is_ascii_digit()).count()..];
    }
    let mut offset_secs = 0i64;
    let off = rest2.trim();
    if !off.is_empty() && off != "Z" && off != "z" {
        let (sign, body) = match off.as_bytes()[0] {
            b'+' => (1i64, &off[1..]),
            b'-' => (-1i64, &off[1..]),
            _ => return None,
        };
        let (oh, om) = if let Some((h, m)) = body.split_once(':') {
            (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?)
        } else if body.len() == 4 {
            (body[0..2].parse().ok()?, body[2..4].parse().ok()?)
        } else {
            (body.parse::<i64>().ok()?, 0)
        };
        offset_secs = sign * (oh * 3600 + om * 60);
    }
    let secs = days_from_civil(y, mo, d) * 86_400 + (hh * 3600 + mm * 60 + ss) as i64 - offset_secs;
    if secs < 0 { None } else { Some(secs as u64) }
}

/// "YYYY-MM-DDTHH:MM:SSZ" (ISO, UTC).
pub fn fmt_iso(secs: u64) -> String {
    fmt_ts(secs).replace(' ', "T") + "Z"
}

/// "3d 4h", "2h 05m", "12m", "<1m"; past times render as "overdue", unknown as "?".
pub fn human_until(now: u64, target: Option<u64>) -> String {
    let Some(t) = target else { return "?".into() };
    if t <= now {
        return "overdue".into();
    }
    let s = t - now;
    if s >= 86_400 {
        format!("{}d {}h", s / 86_400, s % 86_400 / 3600)
    } else if s >= 3600 {
        format!("{}h {:02}m", s / 3600, s % 3600 / 60)
    } else if s >= 60 {
        format!("{}m", s / 60)
    } else {
        "<1m".into()
    }
}

/// Render a money amount with its currency code ("12.40 USD"); currencies are never mixed.
pub fn fmt_money(v: f64, currency: &str) -> String {
    format!("{:.2} {}", v, currency)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_roundtrip() {
        for s in [0u64, 86_399, 1_761_876_000, 1_795_000_000, 4_102_444_800] {
            let (y, m, d) = civil(s);
            assert_eq!(days_from_civil(y, m, d) as u64 * 86_400, day_start(s));
        }
        assert_eq!(fmt_day(0), "1970-01-01");
        assert_eq!(
            parse_day("2026-12-07"),
            Some(days_from_civil(2026, 12, 7) as u64)
        );
        assert_eq!(fmt_day(parse_day("2026-12-07").unwrap()), "2026-12-07");
        assert_eq!(parse_day("2026-13-01"), None);
    }

    #[test]
    fn iso_parsing() {
        assert_eq!(
            parse_iso("2026-12-05T09:00:31Z"),
            parse_iso("2026-12-05 09:00:31.400196305Z")
        );
        assert_eq!(
            parse_iso("2026-12-05T09:00:31+00:00"),
            parse_iso("2026-12-05T09:00:31Z")
        );
        assert_eq!(
            parse_iso("2026-12-05T11:00:31+02:00"),
            parse_iso("2026-12-05T09:00:31Z")
        );
        assert_eq!(
            parse_iso("2026-12-05T06:00:31-0300"),
            parse_iso("2026-12-05T09:00:31Z")
        );
        assert_eq!(
            parse_iso("2026-12-05"),
            Some(day_start(parse_iso("2026-12-05T00:00:00Z").unwrap()))
        );
        assert_eq!(
            parse_iso("2026-12-05T09:00:31"),
            parse_iso("2026-12-05T09:00:31Z"),
            "naive treated as UTC"
        );
        assert_eq!(parse_iso("garbage"), None);
        assert_eq!(
            fmt_iso(parse_iso("2026-12-05T09:00:31Z").unwrap()),
            "2026-12-05T09:00:31Z"
        );
    }

    #[test]
    fn buckets() {
        let t = parse_iso("2026-12-05T15:30:00Z").unwrap();
        assert_eq!(fmt_day(day_index(t)), "2026-12-05");
        // 2026-12-05 is a Saturday; the week starts Monday 2026-11-30
        assert_eq!(fmt_day(day_index(week_start(t))), "2026-11-30");
        assert_eq!(fmt_day(day_index(month_start(t))), "2026-12-01");
        assert_eq!(fmt_day(day_index(month_add(t, 1))), "2027-01-01");
        assert_eq!(fmt_day(day_index(month_add(t, -2))), "2026-10-01");
        assert_eq!(month_index(t), month_index(month_start(t)));
    }

    #[test]
    fn human_until_formats() {
        let now = 1_000_000u64;
        assert_eq!(human_until(now, Some(now + 3 * 86_400 + 4 * 3600)), "3d 4h");
        assert_eq!(human_until(now, Some(now + 2 * 3600 + 5 * 60)), "2h 05m");
        assert_eq!(human_until(now, Some(now + 59)), "<1m");
        assert_eq!(human_until(now, Some(now - 1)), "overdue");
        assert_eq!(human_until(now, None), "?");
    }

    #[test]
    fn money() {
        assert_eq!(fmt_money(12.4, "USD"), "12.40 USD");
    }
}
