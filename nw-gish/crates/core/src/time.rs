//! Just enough time formatting, without a date crate.

use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn gmtime(t: i64) -> libc::tm {
    let tt = t as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::gmtime_r(&tt, &mut tm) };
    tm
}

/// Perl's `scalar gmtime time`: "Sun Nov 30 22:14:00 2026".
pub fn ctime_utc(t: i64) -> String {
    let tm = gmtime(t);
    format!(
        "{} {} {:2} {:02}:{:02}:{:02} {}",
        DAYS[tm.tm_wday.clamp(0, 6) as usize],
        MONTHS[tm.tm_mon.clamp(0, 11) as usize],
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        tm.tm_year + 1900
    )
}

/// ISO 8601 UTC, for status output.
pub fn iso_utc(t: i64) -> String {
    let tm = gmtime(t);
    format!(
        "{}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// git's raw date format with the local offset: `@1764540840 +0100`
/// (same as post-receive's `date +'@%s %z'`).
pub fn git_date(t: i64) -> String {
    let tt = t as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&tt, &mut tm) };
    let off = tm.tm_gmtoff as i64;
    let sign = if off < 0 { '-' } else { '+' };
    let off = off.abs();
    format!("@{} {}{:02}{:02}", t, sign, off / 3600, (off % 3600) / 60)
}

/// "4s", "12m", "3h", "9d".
pub fn age(secs: u64) -> String {
    match secs {
        0..=99 => format!("{secs}s"),
        100..=5999 => format!("{}m", secs / 60),
        6000..=172_799 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(ctime_utc(0), "Thu Jan  1 00:00:00 1970");
        assert_eq!(iso_utc(1_764_540_840), "2025-11-30T22:14:00Z");
        assert!(git_date(5).starts_with("@5 "));
        assert_eq!(age(4), "4s");
        assert_eq!(age(7200), "2h");
    }
}
