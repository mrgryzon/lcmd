//! Times as FTP writes them, without a calendar library.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) const DAY: i64 = 86_400;

/// Days since 1970 of a date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Year, month and day of a day since 1970, the inverse of
/// [`days_from_civil`].
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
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
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// Seconds since 1970 of a date and a time of day; `None` for one that does
/// not exist.
pub(crate) fn seconds(date: (i64, i64, i64), time: (i64, i64, i64)) -> Option<i64> {
    let (year, month, day) = date;
    let (hour, minute, second) = time;
    if !(1601..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if civil_from_days(days) != (year, month, day) {
        return None;
    }
    Some(days * DAY + hour * 3600 + minute * 60 + second.min(59))
}

/// The year of `seconds` since 1970.
pub(crate) fn year_of(seconds: i64) -> i64 {
    civil_from_days(seconds.div_euclid(DAY)).0
}

pub(crate) fn to_system(seconds: i64) -> Option<SystemTime> {
    let distance = Duration::from_secs(seconds.unsigned_abs());
    if seconds < 0 {
        UNIX_EPOCH.checked_sub(distance)
    } else {
        UNIX_EPOCH.checked_add(distance)
    }
}

/// Whole seconds since 1970 (rounded down).
pub(crate) fn from_system(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        Err(before) => {
            let distance = before.duration();
            let whole = i64::try_from(distance.as_secs()).unwrap_or(i64::MAX);
            -whole - i64::from(distance.subsec_nanos() > 0)
        }
    }
}

/// Parses a time value of RFC 3659 (`YYYYMMDDHHMMSS[.sss]`, UTC); the
/// fraction is left out. Also the 15 digits of servers that write the year
/// 2000 as `19100`.
pub(crate) fn parse_time_val(text: &[u8]) -> Option<i64> {
    let whole = text.split(|byte| *byte == b'.').next()?;
    if !whole.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let number = |digits: &[u8]| {
        digits
            .iter()
            .fold(0_i64, |value, digit| value * 10 + i64::from(digit - b'0'))
    };
    let (year, rest) = match whole.len() {
        14 => (number(&whole[..4]), &whole[4..]),
        15 if whole.starts_with(b"19") => (1900 + number(&whole[2..5]), &whole[5..]),
        _ => return None,
    };
    seconds(
        (year, number(&rest[..2]), number(&rest[2..4])),
        (
            number(&rest[4..6]),
            number(&rest[6..8]),
            number(&rest[8..10]),
        ),
    )
}

/// `YYYYMMDDHHMMSS` in UTC; `None` outside the years 1601 to 9999.
pub(crate) fn format_time_val(time: SystemTime) -> Option<String> {
    let seconds = from_system(time);
    let (year, month, day) = civil_from_days(seconds.div_euclid(DAY));
    if !(1601..=9999).contains(&year) {
        return None;
    }
    let rest = seconds.rem_euclid(DAY);
    Some(format!(
        "{year:04}{month:02}{day:02}{:02}{:02}{:02}",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_values_parse_and_print() {
        assert_eq!(parse_time_val(b"19700101000000"), Some(0));
        assert_eq!(parse_time_val(b"20261224143657"), Some(1_798_123_017));
        assert_eq!(parse_time_val(b"20261224143657.123"), Some(1_798_123_017));
        assert_eq!(parse_time_val(b"191261224143657"), Some(1_798_123_017));
        assert_eq!(parse_time_val(b"19691231235959"), Some(-1));
        for bad in [
            &b""[..],
            b"2026",
            b"20260230000000",
            b"20261324143657",
            b"20261224243657",
            b"2026122414365x",
            b"-2261224143657",
        ] {
            assert_eq!(parse_time_val(bad), None);
        }
        assert_eq!(
            format_time_val(to_system(1_798_123_017).unwrap()).as_deref(),
            Some("20261224143657")
        );
        assert_eq!(
            format_time_val(UNIX_EPOCH - Duration::from_millis(1)).as_deref(),
            Some("19691231235959")
        );
    }

    proptest::proptest! {
        #[test]
        fn time_values_round_trip(seconds in -11_000_000_000_i64..250_000_000_000) {
            let text = format_time_val(to_system(seconds).unwrap()).unwrap();
            proptest::prop_assert_eq!(parse_time_val(text.as_bytes()), Some(seconds));
        }

        #[test]
        fn any_bytes_are_harmless(text in proptest::collection::vec(proptest::num::u8::ANY, 0..20)) {
            let _ = parse_time_val(&text);
        }
    }
}
