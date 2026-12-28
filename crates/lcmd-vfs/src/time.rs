//! Time values in scripts and the host hook for local time.
//!
//! Core cannot know the local time zone without `GLib`, so scripts see times through a
//! [`TimeFormatter`]: it turns a [`SystemTime`] into broken-down [`CivilTime`] in the
//! zone the user wants. The default [`Utc`] needs nothing from the platform; the app
//! injects one backed by `glib::DateTime` for local time. Formatting itself (the
//! strftime subset of [`format_civil`]) is done here, so every formatter supports the
//! same patterns.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Broken-down civil time of an instant in some time zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CivilTime {
    /// Proleptic Gregorian year (may be zero or negative).
    pub year: i64,
    /// 1–12.
    pub month: u32,
    /// 1–31.
    pub day: u32,
    /// 0–23.
    pub hour: u32,
    /// 0–59.
    pub minute: u32,
    /// 0–60 (60 for a leap second, if the formatter reports one).
    pub second: u32,
    pub nanosecond: u32,
    /// Offset from UTC in seconds (east positive), used by `%z`.
    pub utc_offset: i32,
    /// Zone abbreviation for `%Z` (e.g. `UTC`, `CET`); may be empty.
    pub zone: Cow<'static, str>,
}

impl CivilTime {
    /// The civil time of `time` in UTC.
    pub fn utc(time: SystemTime) -> Self {
        let (seconds, nanosecond) = unix_parts(time);
        let days = seconds.div_euclid(86_400);
        let day_seconds = seconds.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        let (hour, minute, second) = (
            day_seconds / 3600,
            day_seconds % 3600 / 60,
            day_seconds % 60,
        );
        Self {
            year,
            month,
            day,
            hour: u32::try_from(hour).unwrap_or(0),
            minute: u32::try_from(minute).unwrap_or(0),
            second: u32::try_from(second).unwrap_or(0),
            nanosecond,
            utc_offset: 0,
            zone: Cow::Borrowed("UTC"),
        }
    }

    /// Days since 1970-01-01 of this civil date.
    fn days(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }

    /// 0 = Sunday … 6 = Saturday.
    fn weekday(&self) -> u32 {
        // 1970-01-01 was a Thursday.
        u32::try_from((self.days() + 4).rem_euclid(7)).unwrap_or(0)
    }

    /// 1–366.
    fn day_of_year(&self) -> i64 {
        self.days() - days_from_civil(self.year, 1, 1) + 1
    }
}

/// Turns instants into civil time for display. Implementations must be cheap: they run
/// for every formatted time of every rendered row.
pub trait TimeFormatter: Send + Sync {
    /// The civil time of `time` in the zone to display.
    fn civil(&self, time: SystemTime) -> CivilTime;

    /// The date of `time` as the user's locale writes it (`%x`-like); used by the
    /// rename placeholder `[d]` (which replaces `/` with `-`). The default is ISO
    /// (`2024-01-31`); the app overrides it with the locale's format.
    fn date_text(&self, time: SystemTime) -> String {
        let (seconds, _) = unix_parts(time);
        format_civil(&self.civil(time), seconds, "%Y-%m-%d")
    }

    /// The time of day of `time` in the user's locale (`%X`-like); used by the rename
    /// placeholder `[t]` (which replaces `:` with `.`). The default is `13:45:59`.
    fn time_text(&self, time: SystemTime) -> String {
        let (seconds, _) = unix_parts(time);
        format_civil(&self.civil(time), seconds, "%H:%M:%S")
    }

    /// [`Self::date_text`] of a date and time that has no time zone (the one a
    /// camera wrote into a photo): the fields are shown as they are.
    fn civil_date_text(&self, civil: &CivilTime) -> String {
        format_civil(civil, 0, "%Y-%m-%d")
    }

    /// [`Self::time_text`] of a time without a zone, like
    /// [`Self::civil_date_text`].
    fn civil_time_text(&self, civil: &CivilTime) -> String {
        format_civil(civil, 0, "%H:%M:%S")
    }
}

/// The default formatter: UTC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Utc;

impl TimeFormatter for Utc {
    fn civil(&self, time: SystemTime) -> CivilTime {
        CivilTime::utc(time)
    }
}

/// Default pattern of a time rendered without `format` (as in `PropertyValue::display`).
pub const DEFAULT_TIME_PATTERN: &str = "%Y-%m-%d %H:%M:%S";

/// Seconds since the Unix epoch (rounded towards negative infinity) and nanoseconds.
pub fn unix_parts(time: SystemTime) -> (i64, u32) {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => (
            i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
            after.subsec_nanos(),
        ),
        Err(before) => {
            let before = before.duration();
            let whole = i64::try_from(before.as_secs()).unwrap_or(i64::MAX);
            match before.subsec_nanos() {
                0 => (-whole, 0),
                nanos => (-whole - 1, 1_000_000_000 - nanos),
            }
        }
    }
}

/// The instant `seconds` after the Unix epoch (negative: before it).
pub fn from_unix(seconds: i64) -> SystemTime {
    let magnitude = Duration::from_secs(seconds.unsigned_abs());
    if seconds >= 0 {
        UNIX_EPOCH.checked_add(magnitude)
    } else {
        UNIX_EPOCH.checked_sub(magnitude)
    }
    .unwrap_or(UNIX_EPOCH)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let month_prime = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Formats `civil` with a strftime-style `pattern`. Supported conversions:
///
/// | | |
/// |---|---|
/// | `%Y` year, `%y` two-digit year | `%m` month 01–12, `%d` day 01–31, `%e` day, space-padded |
/// | `%H` hour 00–23, `%I` hour 01–12, `%p` `AM`/`PM` | `%M` minute, `%S` second |
/// | `%j` day of the year 001–366 | `%a`/`%A` weekday, `%b`/`%B` month (English) |
/// | `%u` weekday 1–7 (Monday = 1), `%w` 0–6 (Sunday = 0) | `%F` = `%Y-%m-%d`, `%T` = `%H:%M:%S`, `%R` = `%H:%M` |
/// | `%z` UTC offset `+hhmm`, `%Z` zone abbreviation | `%s` Unix seconds, `%n` newline, `%t` tab, `%%` `%` |
///
/// Other conversions are copied unchanged.
pub fn format_civil(civil: &CivilTime, unix_seconds: i64, pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 16);
    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let Some(spec) = chars.next() else {
            out.push('%');
            break;
        };
        write_spec(&mut out, civil, unix_seconds, spec);
    }
    out
}

fn write_spec(out: &mut String, civil: &CivilTime, unix_seconds: i64, spec: char) {
    let hour12 = match civil.hour % 12 {
        0 => 12,
        hour => hour,
    };
    let month_name = MONTHS[usize::try_from(civil.month.clamp(1, 12) - 1).unwrap_or(0)];
    let weekday_name = WEEKDAYS[usize::try_from(civil.weekday()).unwrap_or(0)];
    // Writing to a String cannot fail.
    let _ = match spec {
        'Y' => write!(out, "{:04}", civil.year),
        'y' => write!(out, "{:02}", civil.year.rem_euclid(100)),
        'm' => write!(out, "{:02}", civil.month),
        'd' => write!(out, "{:02}", civil.day),
        'e' => write!(out, "{:>2}", civil.day),
        'H' => write!(out, "{:02}", civil.hour),
        'I' => write!(out, "{hour12:02}"),
        'p' => write!(out, "{}", if civil.hour < 12 { "AM" } else { "PM" }),
        'M' => write!(out, "{:02}", civil.minute),
        'S' => write!(out, "{:02}", civil.second),
        'j' => write!(out, "{:03}", civil.day_of_year()),
        'a' => write!(out, "{}", &weekday_name[..3]),
        'A' => write!(out, "{weekday_name}"),
        'b' => write!(out, "{}", &month_name[..3]),
        'B' => write!(out, "{month_name}"),
        'u' => write!(out, "{}", (civil.weekday() + 6) % 7 + 1),
        'w' => write!(out, "{}", civil.weekday()),
        'F' => write!(out, "{:04}-{:02}-{:02}", civil.year, civil.month, civil.day),
        'T' => write!(
            out,
            "{:02}:{:02}:{:02}",
            civil.hour, civil.minute, civil.second
        ),
        'R' => write!(out, "{:02}:{:02}", civil.hour, civil.minute),
        'z' => {
            let sign = if civil.utc_offset < 0 { '-' } else { '+' };
            let offset = civil.utc_offset.unsigned_abs();
            write!(out, "{sign}{:02}{:02}", offset / 3600, offset % 3600 / 60)
        }
        'Z' => write!(out, "{}", civil.zone),
        's' => write!(out, "{unix_seconds}"),
        'n' => writeln!(out),
        't' => write!(out, "\t"),
        '%' => write!(out, "%"),
        other => write!(out, "%{other}"),
    };
}

/// Formats `time` with `pattern` (see [`format_civil`]) in the formatter's zone.
pub fn format_time(formatter: &dyn TimeFormatter, time: SystemTime, pattern: &str) -> String {
    let civil = formatter.civil(time);
    format_civil(&civil, unix_parts(time).0, pattern)
}

/// The year, month and day of `days` days since 1970-01-01 (proleptic Gregorian).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (
        year,
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> SystemTime {
        from_unix(seconds)
    }

    #[test]
    fn utc_civil_time_and_calendar_helpers() {
        let civil = CivilTime::utc(at(1_700_000_000));
        assert_eq!(
            (
                civil.year,
                civil.month,
                civil.day,
                civil.hour,
                civil.minute,
                civil.second
            ),
            (2023, 11, 14, 22, 13, 20)
        );
        assert_eq!(civil.weekday(), 2); // Tuesday
        assert_eq!(civil.day_of_year(), 318);
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        for days in [-800_000, -1, 0, 59, 60, 11_016, 19_000, 2_000_000] {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days);
        }
        let before = CivilTime::utc(UNIX_EPOCH - Duration::from_millis(500));
        assert_eq!((before.year, before.second), (1969, 59));
        assert_eq!(before.nanosecond, 500_000_000);
        assert_eq!(unix_parts(UNIX_EPOCH - Duration::from_millis(500)).0, -1);
        assert_eq!(unix_parts(at(-5)), (-5, 0));
    }

    #[test]
    fn strftime_subset() {
        let time = at(1_700_000_000);
        let format = |pattern| format_time(&Utc, time, pattern);
        assert_eq!(format("%Y-%m-%d %H:%M:%S"), "2023-11-14 22:13:20");
        assert_eq!(format("%F %T|%R"), "2023-11-14 22:13:20|22:13");
        assert_eq!(format("%y %e %j %I %p"), "23 14 318 10 PM");
        assert_eq!(format("%a %A %b %B %u %w"), "Tue Tuesday Nov November 2 2");
        assert_eq!(format("%z %Z %s"), "+0000 UTC 1700000000");
        assert_eq!(format("100%% %q %"), "100% %q %");
        assert_eq!(format("%n%t"), "\n\t");
        assert_eq!(format_time(&Utc, at(0), "%I %p %a"), "12 AM Thu");
        let civil = CivilTime {
            utc_offset: -(5 * 3600 + 30 * 60),
            zone: Cow::Borrowed("X"),
            ..CivilTime::utc(time)
        };
        assert_eq!(format_civil(&civil, 0, "%z %Z"), "-0530 X");
    }
}
