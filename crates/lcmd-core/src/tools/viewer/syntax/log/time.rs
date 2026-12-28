//! Timestamps.

use super::super::scan::is_word;

/// What a timestamp looks like; it decides what may follow it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stamp {
    /// `Jan  2 03:04:05`: a host name and a process follow.
    Syslog,
    /// `2024-01-02T03:04:05`, as `journalctl -o short-iso` writes it.
    Iso,
    /// Any other date with a time.
    Dated,
    /// A date or a time of day alone.
    Plain,
}

pub(crate) fn digits(bytes: &[u8], at: usize, count: usize) -> bool {
    bytes.len() >= at + count && bytes[at..at + count].iter().all(u8::is_ascii_digit)
}

fn digit_run(bytes: &[u8], at: usize, limit: usize) -> usize {
    bytes
        .get(at..)
        .unwrap_or_default()
        .iter()
        .take(limit)
        .take_while(|byte| byte.is_ascii_digit())
        .count()
}

fn month_at(bytes: &[u8], at: usize) -> bool {
    matches!(
        bytes.get(at..at + 3),
        Some(
            b"Jan"
                | b"Feb"
                | b"Mar"
                | b"Apr"
                | b"May"
                | b"Jun"
                | b"Jul"
                | b"Aug"
                | b"Sep"
                | b"Oct"
                | b"Nov"
                | b"Dec"
        )
    )
}

fn day_at(bytes: &[u8], at: usize) -> bool {
    matches!(
        bytes.get(at..at + 3),
        Some(b"Mon" | b"Tue" | b"Wed" | b"Thu" | b"Fri" | b"Sat" | b"Sun")
    )
}

/// The end of a timestamp starting at `at`, if one does:
/// `2024-01-02[T ]03:04:05[.123][Z|+01:00]`, `2024/01/02 03:04:05`,
/// `01/02/2024 03:04:05 PM`, `02.01.2024`, `Jan  2 03:04:05`,
/// `Jan 02, 2024 3:04:05 PM`, `Tue Jan  2 03:04:05.123 2024`,
/// `02 Jan 2024 03:04:05`, `10/Oct/2000:13:55:36 -0700`, `03:04:05[.123]`.
pub(crate) fn timestamp(bytes: &[u8], at: usize) -> Option<(usize, Stamp)> {
    let first = *bytes.get(at)?;
    if at > 0 && is_word(bytes[at - 1]) {
        return None;
    }
    let (stop, stamp) = if first.is_ascii_digit() {
        numeric(bytes, at)?
    } else if first.is_ascii_uppercase() {
        named(bytes, at)?
    } else {
        return None;
    };
    // The timestamp must end at a boundary.
    (stop >= bytes.len() || !is_word(bytes[stop])).then_some((stop, stamp))
}

fn numeric(bytes: &[u8], at: usize) -> Option<(usize, Stamp)> {
    let lead = digit_run(bytes, at, 5);
    let next = *bytes.get(at + lead)?;
    match (lead, next) {
        // 2024-01-02, 2024/01/02
        (4, b'-' | b'/') => {
            (digits(bytes, at + 5, 2)
                && bytes.get(at + 7) == Some(&next)
                && digits(bytes, at + 8, 2))
            .then_some(())?;
            let stop = at + 10;
            match bytes.get(stop) {
                Some(b'T') => Some(with_time(bytes, stop + 1, stop, Stamp::Iso)),
                Some(b' ' | b'\t' | b'_') => Some(with_time(bytes, stop + 1, stop, Stamp::Dated)),
                Some(b'-' | b':') if digits(bytes, stop + 1, 2) => {
                    Some(with_time(bytes, stop + 1, stop, Stamp::Dated))
                }
                _ => Some((stop, Stamp::Plain)),
            }
        }
        // 10/Oct/2000:13:55:36, 03/05/2024, 3/5/2024
        (1 | 2, b'/') if month_at(bytes, at + lead + 1) => {
            (bytes.get(at + lead + 4) == Some(&b'/')
                && digits(bytes, at + lead + 5, 4)
                && bytes.get(at + lead + 9) == Some(&b':'))
            .then_some(())?;
            let stop = time_end(bytes, at + lead + 10)?;
            Some((zone_end_spaced(bytes, stop), Stamp::Dated))
        }
        (1 | 2, b'/') | (2, b'.') => {
            let second = at + lead + 1;
            let middle = digit_run(bytes, second, 3);
            let year = second + middle + 1;
            let valid = (1..=2).contains(&middle)
                && (next == b'/' || middle == 2)
                && bytes.get(second + middle) == Some(&next)
                && digit_run(bytes, year, 5) == 4
                && matches!(bytes.get(year..year + 2), Some(b"19" | b"20"))
                // Not a part of a longer dotted number.
                && !(next == b'.' && at > 0 && bytes[at - 1] == b'.')
                && !(bytes.get(year + 4) == Some(&b'.') && digits(bytes, year + 5, 1));
            valid.then_some(())?;
            let stop = year + 4;
            match bytes.get(stop) {
                Some(b' ' | b'-') => {
                    let gap = stop + 1 + usize::from(bytes.get(stop + 1) == Some(&b' '));
                    let (end, stamp) = with_time(bytes, gap, stop, Stamp::Dated);
                    Some((meridiem_end(bytes, end), stamp))
                }
                _ => Some((stop, Stamp::Plain)),
            }
        }
        // 03:04:05
        (2, b':') => {
            let stop = time_end(bytes, at)?;
            // `00:11:22:33:44:55` is a hardware address.
            (!(bytes.get(stop) == Some(&b':')
                && bytes.get(stop + 1).is_some_and(u8::is_ascii_hexdigit)))
            .then_some(())?;
            Some((meridiem_end(bytes, stop), Stamp::Plain))
        }
        // Android's `03-05 10:15:30.123`.
        (2, b'-') if digits(bytes, at + 3, 2) && bytes.get(at + 5) == Some(&b' ') => {
            let stop = time_end(bytes, at + 6)?;
            Some((stop, Stamp::Dated))
        }
        // `05 Mar 2024 10:15:30.123` (Redis).
        (1 | 2, b' ') if month_at(bytes, at + lead + 1) => {
            let year = at + lead + 5;
            (bytes.get(at + lead + 4) == Some(&b' ') && digits(bytes, year, 4)).then_some(())?;
            (bytes.get(year + 4) == Some(&b' ')).then_some(())?;
            Some((time_end(bytes, year + 5)?, Stamp::Dated))
        }
        // glog's `0305 10:15:30.123456` follows the level letter.
        (4, b' ') if at > 0 => Some((time_end(bytes, at + 5)?, Stamp::Dated)),
        _ => None,
    }
}

/// The date ending at `date_end`, with the time at `time` when there is one.
fn with_time(bytes: &[u8], time: usize, date_end: usize, stamp: Stamp) -> (usize, Stamp) {
    match time_end(bytes, time) {
        Some(stop) => (zone_end(bytes, stop), stamp),
        None => (date_end, Stamp::Plain),
    }
}

fn named(bytes: &[u8], at: usize) -> Option<(usize, Stamp)> {
    let month = if day_at(bytes, at) && bytes.get(at + 3) == Some(&b' ') {
        at + 4
    } else {
        at
    };
    if !month_at(bytes, month) || bytes.get(month + 3) != Some(&b' ') {
        // `Tue 2024-03-05 10:15:30` of `journalctl -o with-unit`.
        if month != at && digits(bytes, month, 4) {
            return numeric(bytes, month);
        }
        return None;
    }
    let mut day = month + 4;
    if bytes.get(day) == Some(&b' ') {
        day += 1;
    }
    let day_digits = digit_run(bytes, day, 3);
    (1..=2).contains(&day_digits).then_some(())?;
    let mut time = day + day_digits;
    // `Mar 05, 2024 10:15:30 AM` of java.util.logging.
    let long = bytes.get(time) == Some(&b',') && bytes.get(time + 1) == Some(&b' ');
    if long {
        digits(bytes, time + 2, 4).then_some(())?;
        time += 6;
    }
    (bytes.get(time) == Some(&b' ')).then_some(())?;
    time += 1;
    if long && digit_run(bytes, time, 2) == 1 {
        (bytes.get(time + 1) == Some(&b':')
            && digits(bytes, time + 2, 2)
            && bytes.get(time + 4) == Some(&b':')
            && digits(bytes, time + 5, 2))
        .then_some(())?;
        return Some((meridiem_end(bytes, time + 7), Stamp::Dated));
    }
    let mut stop = time_end(bytes, time)?;
    if long {
        return Some((meridiem_end(bytes, stop), Stamp::Dated));
    }
    // The year of `ctime`: `Tue Mar  5 10:15:30 2024`.
    if month != at && bytes.get(stop) == Some(&b' ') && digit_run(bytes, stop + 1, 5) == 4 {
        stop += 5;
        return Some((stop, Stamp::Dated));
    }
    Some((stop, Stamp::Syslog))
}

/// `HH:MM[:SS[.fff]]` at `at`; the index after it. Windows also writes the
/// milliseconds after a colon.
pub(crate) fn time_end(bytes: &[u8], at: usize) -> Option<usize> {
    if !(digits(bytes, at, 2) && bytes.get(at + 2) == Some(&b':') && digits(bytes, at + 3, 2)) {
        return None;
    }
    let mut stop = at + 5;
    if bytes.get(stop) == Some(&b':') && digits(bytes, stop + 1, 2) {
        stop += 3;
        let fraction = match bytes.get(stop) {
            Some(b'.' | b',') => digits(bytes, stop + 1, 1),
            Some(b':') => digits(bytes, stop + 1, 3),
            _ => false,
        };
        if fraction {
            stop += 1;
            while stop < bytes.len() && bytes[stop].is_ascii_digit() {
                stop += 1;
            }
        }
    }
    Some(stop)
}

/// ` AM` or ` PM` after a time.
fn meridiem_end(bytes: &[u8], at: usize) -> usize {
    if matches!(bytes.get(at..at + 3), Some(b" AM" | b" PM"))
        && !bytes.get(at + 3).is_some_and(|&byte| is_word(byte))
    {
        at + 3
    } else {
        at
    }
}

/// A time zone directly after a time: `Z`, `+01:00`, `+0100`, `-05`.
fn zone_end(bytes: &[u8], at: usize) -> usize {
    match bytes.get(at) {
        Some(b'Z') => at + 1,
        Some(b'+' | b'-') if digits(bytes, at + 1, 2) => {
            let mut stop = at + 3;
            if bytes.get(stop) == Some(&b':') && digits(bytes, stop + 1, 2) {
                stop += 3;
            } else if digits(bytes, stop, 2) {
                stop += 2;
            }
            stop
        }
        _ => zone_end_spaced(bytes, meridiem_end(bytes, at)),
    }
}

/// A time zone after a space (`13:55:36 -0700`).
fn zone_end_spaced(bytes: &[u8], at: usize) -> usize {
    if bytes.get(at) != Some(&b' ') || !matches!(bytes.get(at + 1), Some(b'+' | b'-')) {
        at
    } else if digits(bytes, at + 2, 4) {
        at + 6
    } else if digits(bytes, at + 2, 2)
        && bytes.get(at + 4) == Some(&b':')
        && digits(bytes, at + 5, 2)
    {
        at + 7
    } else {
        at
    }
}
