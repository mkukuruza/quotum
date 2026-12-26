//! UTC time without a date library: RFC 3339 in and out, tolerant epoch input.

use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

const MIN_EPOCH: i64 = 946_684_800; // 2000-01-01
const MAX_EPOCH: i64 = 4_102_444_800; // 2100-01-01

pub(crate) fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
        .unwrap_or(0)
}

pub(crate) fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(0))
        .unwrap_or(0)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if is_leap(y) => 29,
        _ => 28,
    }
}

/// `2026-12-26T19:02:02Z`, with optional fraction and `+HH:MM` offsets.
/// Years outside 2000..=2100 are damaged stamps, not times.
pub fn parse_rfc3339_to_epoch_secs(text: &str) -> Option<i64> {
    let b = text.trim().as_bytes();
    if b.len() < 20 {
        return None;
    }
    let num = |at: usize, len: usize| -> Option<i64> {
        let part = b.get(at..at + len)?;
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(part).ok()?.parse().ok()
    };
    let at = |i: usize| b.get(i).copied();
    let separators_ok = at(4) == Some(b'-')
        && at(7) == Some(b'-')
        && matches!(at(10), Some(b'T' | b't'))
        && at(13) == Some(b':')
        && at(16) == Some(b':');
    if !separators_ok {
        return None;
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi, s) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if !(2000..=2100).contains(&y)
        || !(1..=12).contains(&mo)
        || d < 1
        || d > days_in_month(y, mo)
        || h > 23
        || mi > 59
        || s > 60
    {
        return None;
    }
    let mut i = 19;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    let offset = match *b.get(i)? {
        b'Z' | b'z' => {
            i += 1;
            0
        }
        sign @ (b'+' | b'-') => {
            let (oh, om) = (num(i + 1, 2)?, num(i + 4, 2)?);
            if *b.get(i + 3)? != b':' || oh > 23 || om > 59 {
                return None;
            }
            i += 6;
            let secs = oh * 3600 + om * 60;
            if sign == b'+' { secs } else { -secs }
        }
        _ => return None,
    };
    if i != b.len() {
        return None;
    }
    let epoch = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s.min(59) - offset;
    (MIN_EPOCH..=MAX_EPOCH).contains(&epoch).then_some(epoch)
}

pub fn format_rfc3339_utc(epoch_secs: i64) -> String {
    let days = epoch_secs.div_euclid(86_400);
    let rem = epoch_secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn in_range(epoch: f64) -> Option<i64> {
    if !epoch.is_finite() || epoch <= 0.0 {
        return None;
    }
    // Milliseconds are told from seconds by size.
    let secs = if epoch > 10_000_000_000.0 {
        epoch / 1000.0
    } else {
        epoch
    };
    let secs = secs.floor();
    if !(MIN_EPOCH as f64..=MAX_EPOCH as f64).contains(&secs) {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    Some(secs as i64)
}

/// A reset or expiry as providers write it: ISO text, epoch seconds,
/// epoch milliseconds, or digits in a string. Booleans and junk are no time.
pub fn parse_epoch_flexible(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => in_range(n.as_f64()?),
        Value::String(s) => {
            let t = s.trim();
            if !t.is_empty() && t.len() <= 20 && t.bytes().all(|c| c.is_ascii_digit()) {
                in_range(t.parse::<f64>().ok()?)
            } else {
                parse_rfc3339_to_epoch_secs(t)
            }
        }
        _ => None,
    }
}

/// RFC 3339 text for a flexible value, empty when it is no time.
pub(crate) fn reset_text(value: Option<&Value>) -> String {
    value
        .and_then(parse_epoch_flexible)
        .map(format_rfc3339_utc)
        .unwrap_or_default()
}
