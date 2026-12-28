//! UTC timestamps in the forms request signing needs, without a calendar
//! library.

use std::time::{SystemTime, UNIX_EPOCH};

/// A UTC time split into its calendar fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Utc {
    year: i64,
    month: u32,
    day: u32,
    hour: u64,
    minute: u64,
    second: u64,
    /// 0 = Sunday.
    weekday: u64,
}

fn utc(time: SystemTime) -> Utc {
    // Times before 1970 do not occur in requests; they count as the epoch.
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let days = seconds / 86_400;
    let rest = seconds % 86_400;
    // Days to civil date (Howard Hinnant's algorithm), for days since 1970.
    let shifted = i64::try_from(days).unwrap_or(i64::MAX / 2) + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    Utc {
        year,
        month: u32::try_from(month).unwrap_or(1),
        day: u32::try_from(day).unwrap_or(1),
        hour: rest / 3600,
        minute: rest % 3600 / 60,
        second: rest % 60,
        // 1970-01-01 was a Thursday.
        weekday: (days + 4) % 7,
    }
}

/// `20150830T123600Z` (`x-amz-date`).
pub(crate) fn amz_date(time: SystemTime) -> String {
    let utc = utc(time);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second
    )
}

/// `Fri, 26 Jun 2015 23:39:12 GMT` (`x-ms-date`, RFC 1123).
pub(crate) fn http_date(time: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let utc = utc(time);
    let weekday = usize::try_from(utc.weekday).unwrap_or_default();
    let month = usize::try_from(utc.month.saturating_sub(1)).unwrap_or_default();
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        DAYS[weekday % 7],
        utc.day,
        MONTHS[month % 12],
        utc.year,
        utc.hour,
        utc.minute,
        utc.second
    )
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    // Howard Hinnant's algorithm, the inverse of `utc`.
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn from_fields(
    year: i64,
    month: i64,
    day: i64,
    hour: u64,
    minute: u64,
    second: u64,
) -> Option<SystemTime> {
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let days = u64::try_from(days_from_civil(year, month, day)).ok()?;
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second.min(59);
    UNIX_EPOCH.checked_add(std::time::Duration::from_secs(seconds))
}

/// Parses `Fri, 26 Jun 2015 23:39:12 GMT` (`Last-Modified`, RFC 1123);
/// `None` for anything else.
pub(crate) fn parse_http_date(text: &str) -> Option<SystemTime> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (_, rest) = text.trim().split_once(", ")?;
    let mut parts = rest.split(' ');
    let day = parts.next()?.parse::<i64>().ok()?;
    let month = parts.next()?;
    let month = i64::try_from(MONTHS.iter().position(|name| *name == month)?).ok()? + 1;
    let year = parts.next()?.parse::<i64>().ok()?;
    let clock = parts.next()?;
    if parts.next()? != "GMT" || parts.next().is_some() {
        return None;
    }
    let mut clock = clock.split(':');
    let hour = clock.next()?.parse().ok()?;
    let minute = clock.next()?.parse().ok()?;
    let second = clock.next()?.parse().ok()?;
    if clock.next().is_some() {
        return None;
    }
    from_fields(year, month, day, hour, minute, second)
}

/// Parses `2023-03-10T13:41:25.6073473Z` (ISO 8601 in UTC, optional
/// fraction, which is dropped); `None` for anything else.
pub(crate) fn parse_iso(text: &str) -> Option<SystemTime> {
    let text = text.trim().strip_suffix('Z')?;
    let (date, clock) = text.split_once('T')?;
    let mut date = date.split('-');
    let year = date.next()?.parse().ok()?;
    let month = date.next()?.parse().ok()?;
    let day = date.next()?.parse().ok()?;
    if date.next().is_some() {
        return None;
    }
    let clock = clock.split_once('.').map_or(clock, |(whole, fraction)| {
        if fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            whole
        } else {
            "x"
        }
    });
    let mut clock = clock.split(':');
    let hour = clock.next()?.parse().ok()?;
    let minute = clock.next()?.parse().ok()?;
    let second = clock.next()?.parse().ok()?;
    if clock.next().is_some() {
        return None;
    }
    from_fields(year, month, day, hour, minute, second)
}

#[cfg(test)]
pub(crate) fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + std::time::Duration::from_secs(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_format_for_both_services() {
        // 2015-08-30T12:36:00Z
        assert_eq!(amz_date(at(1_440_938_160)), "20150830T123600Z");
        // 2015-06-26T23:39:12Z
        assert_eq!(
            http_date(at(1_435_361_952)),
            "Fri, 26 Jun 2015 23:39:12 GMT"
        );
        assert_eq!(http_date(at(0)), "Thu, 01 Jan 1970 00:00:00 GMT");
        // A leap day and the end of a year.
        assert_eq!(amz_date(at(1_709_208_000)), "20240229T120000Z");
        assert_eq!(
            http_date(at(1_735_689_599)),
            "Tue, 31 Dec 2024 23:59:59 GMT"
        );
    }

    #[test]
    fn dates_parse_back_and_refuse_nonsense() {
        for seconds in [
            0,
            1_435_361_952,
            1_709_208_000,
            1_735_689_599,
            4_102_444_799,
        ] {
            assert_eq!(parse_http_date(&http_date(at(seconds))), Some(at(seconds)));
        }
        assert_eq!(
            parse_iso("2015-06-26T23:39:12.6073473Z"),
            Some(at(1_435_361_952))
        );
        assert_eq!(parse_iso("2015-06-26T23:39:12Z"), Some(at(1_435_361_952)));
        for bad in [
            "",
            "yesterday",
            "2015-13-26T23:39:12Z",
            "2015-06-26T24:39:12Z",
            "2015-06-26T23:39:12",
            "2015-06-26T23:39:12.xZ",
            "1969-12-31T23:59:59Z",
            "2015-06-26T23:39Z",
            "-5-06-26T23:39:12Z",
        ] {
            assert_eq!(parse_iso(bad), None, "{bad}");
        }
        for bad in [
            "",
            "Fri, 26 Jun 2015 23:39:12 PST",
            "Fri, 32 Jun 2015 23:39:12 GMT",
            "Fri, 26 Foo 2015 23:39:12 GMT",
            "Fri, 26 Jun 2015 23:39 GMT",
            "26 Jun 2015 23:39:12 GMT",
        ] {
            assert_eq!(parse_http_date(bad), None, "{bad}");
        }
    }
}
