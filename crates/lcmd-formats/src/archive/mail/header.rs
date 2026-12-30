//! Header fields as text, and the time in a `Date` field.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::charset::Charset;
use crate::coding::decode_header_words;
use crate::time::days_from_civil;

/// The name of the header field that `line` starts, without the colon.
pub(super) fn field_name(line: &[u8]) -> Option<&[u8]> {
    let colon = memchr::memchr(b':', line)?;
    let name = line[..colon].trim_ascii_end();
    (!name.is_empty() && name.iter().all(u8::is_ascii_graphic)).then_some(name)
}

/// The fields of the header `raw`, unfolded: names as written, values as text with
/// encoded words still in them. Lines that belong to no field are left out.
pub(super) fn fields(raw: &[u8]) -> impl Iterator<Item = (String, String)> + '_ {
    let mut lines = raw.split(|&byte| byte == b'\n').peekable();
    std::iter::from_fn(move || {
        loop {
            let line = lines.next()?;
            if line.starts_with(b" ") || line.starts_with(b"\t") {
                continue;
            }
            let Some(name) = field_name(line) else {
                continue;
            };
            let name = String::from_utf8_lossy(name).into_owned();
            let colon = memchr::memchr(b':', line).unwrap_or(0);
            let mut value = line[colon + 1..].trim_ascii().to_vec();
            while let Some(more) =
                lines.next_if(|line| line.starts_with(b" ") || line.starts_with(b"\t"))
            {
                if !value.is_empty() {
                    value.push(b' ');
                }
                value.extend_from_slice(more.trim_ascii());
            }
            return Some((name, Charset::Guess.decode(&value)));
        }
    })
}

/// The first field called `name` (lower case).
pub(in crate::archive) fn value(raw: &[u8], name: &str) -> Option<String> {
    fields(raw)
        .find(|(field, _)| field.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
}

/// A value as people read it: encoded words decoded, on one line whatever is
/// encoded in them.
pub(super) fn readable(value: &str) -> String {
    decode_header_words(value)
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The contents of `headers.txt`: one field on each line.
pub(in crate::archive) fn as_text(raw: &[u8], cut: bool) -> String {
    let mut text = String::new();
    for (name, value) in fields(raw) {
        text.push_str(&name);
        text.push_str(": ");
        text.push_str(&readable(&value));
        text.push('\n');
    }
    if cut {
        text.push_str("…\n");
    }
    text
}

/// Minutes east of UTC for a zone: `+0130`, or one of the names of RFC 822.
/// An unknown zone counts as UTC, as RFC 5322 says.
fn zone_minutes(zone: &str) -> i64 {
    let hours = match zone.to_ascii_uppercase().as_str() {
        "EDT" => -4,
        "EST" | "CDT" => -5,
        "CST" | "MDT" => -6,
        "MST" | "PDT" => -7,
        "PST" => -8,
        "CET" => 1,
        "CEST" => 2,
        _ => {
            let (sign, digits) = match zone.split_at_checked(1) {
                Some(("+", digits)) => (1, digits),
                Some(("-", digits)) => (-1, digits),
                _ => return 0,
            };
            if digits.len() != 4 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return 0;
            }
            let number: i64 = digits.parse().unwrap_or(0);
            return sign * (number / 100 * 60 + number % 100);
        }
    };
    hours * 60
}

/// The time in a `Date` field: `Tue, 14 Nov 2023 22:13:20 +0100 (CET)`, also
/// without the day of the week, the seconds or the zone, and with a year of two
/// digits.
pub(in crate::archive) fn date(value: &str) -> Option<SystemTime> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    // Real dates are short.
    let value: String = value.chars().take(200).collect();
    let mut words = value
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|word| !word.is_empty())
        .skip_while(|word| !word.starts_with(|ch: char| ch.is_ascii_digit()));
    let number = |text: &str, digits: usize| -> Option<i64> {
        (!text.is_empty() && text.len() <= digits && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    };
    let day = number(words.next()?, 2)?;
    let month = words.next()?.to_ascii_lowercase();
    let month = MONTHS.iter().position(|name| month.starts_with(name))? + 1;
    let year = words.next()?;
    let year = match (number(year, 4)?, year.len()) {
        (year @ 0..50, 2) => year + 2000,
        (year, 2 | 3) => year + 1900,
        (year, _) => year,
    };
    let mut clock = words.next()?.split(':');
    let hour = number(clock.next()?, 2)?;
    let minute = number(clock.next()?, 2)?;
    let second = clock.next().map_or(Some(0), |second| number(second, 2))?;
    let zone = words.next().map_or(0, zone_minutes);
    if !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, u8::try_from(month).ok()?, u8::try_from(day).ok()?);
    let seconds = days * 86_400 + hour * 3600 + (minute - zone) * 60 + second;
    UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(seconds).ok()?))
}
