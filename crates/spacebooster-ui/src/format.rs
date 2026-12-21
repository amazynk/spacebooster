//! Numbers, sizes and dates for the language shown.
//!
//! Sizes use decimal units (1 GB = 1,000,000,000 bytes), as the file managers of Windows 11,
//! macOS and GNOME show them, so the numbers here match what people see elsewhere.

use chrono::{DateTime, Datelike};

use crate::i18n::{self, tr, trc, trn};

const UNITS: [u64; 4] = [1_000, 1_000_000, 1_000_000_000, 1_000_000_000_000];

/// The decimal separator of the language shown.
fn decimal_mark() -> char {
    if i18n::current() == "en" { '.' } else { ',' }
}

/// The thousands separator of the language shown.
fn group_mark() -> &'static str {
    match i18n::current() {
        "en" => ",",
        // French groups with a narrow no-break space.
        "fr" => "\u{202f}",
        _ => ".",
    }
}

/// A count with thousands separators: `12,345`.
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 * 3);
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push_str(group_mark());
        }
        out.push(d);
    }
    out
}

/// A size: `23.4 GB`, `512 MB`, `840 B`. One decimal below 100 of a unit, none above.
pub fn bytes(b: u64) -> String {
    if b < UNITS[0] {
        return tr!("{} B", b);
    }
    let unit = UNITS.iter().rposition(|u| b >= *u).unwrap_or(0);
    let tenths = (u128::from(b) * 10 + u128::from(UNITS[unit]) / 2) / u128::from(UNITS[unit]);
    let number = if tenths >= 1000 {
        count(u64::try_from((tenths + 5) / 10).unwrap_or(u64::MAX))
    } else {
        format!("{}{}{}", tenths / 10, decimal_mark(), tenths % 10)
    };
    match unit {
        0 => tr!("{} kB", number),
        1 => tr!("{} MB", number),
        2 => tr!("{} GB", number),
        _ => tr!("{} TB", number),
    }
}

/// A day: `3 Mar 2024` in English, in each language's order and words.
pub fn date(epoch_secs: i64) -> String {
    let Some(d) = DateTime::from_timestamp(epoch_secs, 0) else {
        return String::new();
    };
    let d = d.with_timezone(&chrono::Local);
    let month = month_name(d.month());
    tr!("{0} {1} {2}", d.day(), month, d.year())
}

fn month_name(m: u32) -> String {
    match m {
        1 => trc!("month", "Jan"),
        2 => trc!("month", "Feb"),
        3 => trc!("month", "Mar"),
        4 => trc!("month", "Apr"),
        5 => trc!("month", "May"),
        6 => trc!("month", "Jun"),
        7 => trc!("month", "Jul"),
        8 => trc!("month", "Aug"),
        9 => trc!("month", "Sep"),
        10 => trc!("month", "Oct"),
        11 => trc!("month", "Nov"),
        _ => trc!("month", "Dec"),
    }
}

/// When something was last used, relative to `now` for recent days: "Today", "12 days ago",
/// else the date.
pub fn last_used(epoch_secs: i64, now: i64) -> String {
    let days = (now - epoch_secs).max(0) / 86_400;
    match days {
        0 => tr!("Today"),
        1..=59 => trn!("{n} day ago", "{n} days ago", days.unsigned_abs()),
        _ => date(epoch_secs),
    }
}

/// How long ago, in the largest unit that fits: "Today", "3 days ago", "2 weeks ago",
/// "5 months ago", "4 years ago".
pub fn ago(epoch_secs: i64, now: i64) -> String {
    let days = ((now - epoch_secs).max(0) / 86_400).unsigned_abs();
    match days {
        0 => tr!("Today"),
        1..=13 => trn!("{n} day ago", "{n} days ago", days),
        14..=59 => trn!("{n} week ago", "{n} weeks ago", days / 7),
        60..=364 => trn!("{n} month ago", "{n} months ago", days / 30),
        _ => trn!("{n} year ago", "{n} years ago", days / 365),
    }
}

/// Time left before quarantine deletes a session: "23 days left", "5 hours left".
pub fn time_left(secs: i64) -> String {
    if secs <= 0 {
        return tr!("Expires soon");
    }
    let hours = secs.unsigned_abs().div_ceil(3_600);
    if hours < 48 {
        trn!("{n} hour left", "{n} hours left", hours)
    } else {
        trn!("{n} day left", "{n} days left", (secs.unsigned_abs() + 43_200) / 86_400)
    }
}

/// A fraction of the drive as a whole percentage.
pub fn percent(part: u64, whole: u64) -> String {
    if whole == 0 {
        return tr!("{}%", 0);
    }
    let p = (u128::from(part) * 100 + u128::from(whole) / 2) / u128::from(whole);
    tr!("{}%", p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::with_language;

    #[test]
    fn ago_picks_the_largest_unit_that_fits() {
        let now = 1_800_000_000;
        let d = |n: i64| now - n * 86_400;
        with_language("en", || {
            assert_eq!(ago(now - 60, now), "Today");
            assert_eq!(ago(d(1), now), "1 day ago");
            assert_eq!(ago(d(13), now), "13 days ago");
            assert_eq!(ago(d(14), now), "2 weeks ago");
            assert_eq!(ago(d(90), now), "3 months ago");
            assert_eq!(ago(d(365), now), "1 year ago");
            assert_eq!(ago(d(4 * 365 + 30), now), "4 years ago");
        });
    }

    #[test]
    fn sizes() {
        with_language("en", || {
            assert_eq!(bytes(0), "0 B");
            assert_eq!(bytes(999), "999 B");
            assert_eq!(bytes(1_000), "1.0 kB");
            assert_eq!(bytes(23_400_000_000), "23.4 GB");
            assert_eq!(bytes(99_960_000), "100 MB");
            assert_eq!(bytes(512_300_000_000), "512 GB");
            assert_eq!(bytes(1_234_000_000_000_000), "1,234 TB");
        });
        with_language("de", || assert_eq!(bytes(23_400_000_000), "23,4 GB"));
        with_language("fr", || assert_eq!(bytes(23_400_000_000), "23,4 Go"));
    }

    #[test]
    fn counts() {
        with_language("en", || {
            assert_eq!(count(0), "0");
            assert_eq!(count(1_234_567), "1,234,567");
        });
        with_language("nl", || assert_eq!(count(1_234), "1.234"));
    }

    #[test]
    fn relative_times() {
        with_language("en", || {
            let now = 1_700_000_000;
            assert_eq!(last_used(now - 3_600, now), "Today");
            assert_eq!(last_used(now - 3 * 86_400, now), "3 days ago");
            assert_eq!(last_used(now - 86_400, now), "1 day ago");
            assert_eq!(time_left(3 * 86_400 + 5), "3 days left");
            assert_eq!(time_left(7_000), "2 hours left");
            assert_eq!(time_left(-5), "Expires soon");
            assert_eq!(percent(1, 3), "33%");
        });
    }
}
