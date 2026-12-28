//! The `general.date_format` setting: a strftime-style format applied to every
//! file date shown in the UI. An invalid format falls back to [`DEFAULT_FORMAT`].

use std::sync::RwLock;

/// Format used when the configured one is empty, unsupported or malformed.
pub const DEFAULT_FORMAT: &str = "%Y-%m-%d %H:%M";

/// Longest accepted format string, in bytes.
const MAX_LEN: usize = 64;

/// Conversion letters understood by `g_date_time_format`, minus `%n` and `%t`
/// (a date must stay on one line).
const SPECIFIERS: &str = "aAbBcCdDeFgGhHIjklmMpPrRsSTuUVwWxXyYzZ";
/// Specifiers whose output is a (locale) name, so its width depends on the date.
const NAMED: &str = "aAbBhcxXpPr";

static ACTIVE: RwLock<String> = RwLock::new(String::new());

/// Whether `format` can be used: bounded, single line, only known specifiers,
/// and producing some text.
pub fn is_valid(format: &str) -> bool {
    if format.trim().is_empty()
        || format.len() > MAX_LEN
        || format.chars().any(char::is_control)
        || !specifiers_known(format)
    {
        return false;
    }
    format_with(format, 0).is_some_and(|text| !text.trim().is_empty())
}

fn specifiers_known(format: &str) -> bool {
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            continue;
        }
        let mut next = chars.next();
        // Optional padding flag, `E`/`O` modifier or `:` (as in `%:z`).
        while let Some(flag) = next.filter(|flag| "-_0^#:EO".contains(*flag)) {
            let _ = flag;
            next = chars.next();
        }
        match next {
            Some('%') => {}
            Some(letter) if SPECIFIERS.contains(letter) => {}
            _ => return false,
        }
    }
    true
}

fn format_with(format: &str, seconds: i64) -> Option<String> {
    glib::DateTime::from_unix_local(seconds)
        .ok()?
        .format(format)
        .ok()
        .map(|text| text.to_string())
}

/// `format` if usable, else the default.
pub fn effective(format: &str) -> &str {
    if is_valid(format) {
        format
    } else {
        DEFAULT_FORMAT
    }
}

/// Make `format` the one used by [`format_unix`] (fallback applies).
pub fn set_active(format: &str) {
    let format = effective(format).to_owned();
    *ACTIVE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = format;
}

pub fn active() -> String {
    with_active(str::to_owned)
}

/// Runs `f` on the active format, which [`set_active`] validated already.
fn with_active<R>(f: impl FnOnce(&str) -> R) -> R {
    let active = ACTIVE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(if active.is_empty() {
        DEFAULT_FORMAT
    } else {
        &active
    })
}

/// Local time of `seconds` since the epoch, in the active format. Neither
/// copies nor validates the format: listing a big folder calls this per file.
pub fn format_unix(seconds: i64) -> Option<String> {
    with_active(|format| {
        format_with(format, seconds).or_else(|| format_with(DEFAULT_FORMAT, seconds))
    })
}

#[cfg(test)]
pub fn format_unix_with(format: &str, seconds: i64) -> Option<String> {
    format_with(effective(format), seconds).or_else(|| format_with(DEFAULT_FORMAT, seconds))
}

/// `seconds` since the epoch in UTC, in the active format, followed by
/// "UTC" unless the format shows the zone itself (certificate dates).
pub fn format_unix_utc(seconds: i64) -> String {
    let format = |format: &str| {
        glib::DateTime::from_unix_utc(seconds)
            .ok()?
            .format(format)
            .ok()
            .map(|text| text.to_string())
    };
    with_active(|active| {
        let shows_zone = active.contains("%z") || active.contains("%Z") || active.contains("%:z");
        let text = format(active).or_else(|| format(DEFAULT_FORMAT));
        match text {
            Some(text) if shows_zone => text,
            Some(text) => format!("{text} UTC"),
            None => lcmd_core::metadata::format_utc_iso(seconds),
        }
    })
}

pub fn format_system_time(time: std::time::SystemTime) -> Option<String> {
    let seconds = i64::try_from(time.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()).ok()?;
    format_unix(seconds)
}

/// Texts that together cover the widest output of `format`: digits are `8`
/// (the widest in most fonts) and, if the format shows names, every month and
/// weekday name is tried (with morning and afternoon hours).
pub fn width_samples(format: &str) -> Vec<String> {
    let format = effective(format);
    let named = format
        .match_indices('%')
        .filter_map(|(at, _)| {
            format[at + 1..]
                .trim_start_matches(|c| "-_0^#:EO".contains(c))
                .chars()
                .next()
        })
        .any(|letter| NAMED.contains(letter));
    let (months, days): (Vec<i32>, Vec<i32>) = if named {
        ((1..=12).collect(), (22..=28).collect())
    } else {
        (vec![8], vec![28])
    };
    let mut samples = Vec::new();
    for month in months {
        for day in &days {
            for hour in [8, 20] {
                // 8888-MM-DD hh:08:08 -- the year is the widest four-digit one.
                let Ok(date) = glib::DateTime::from_local(8888, month, *day, hour, 8, 8.0) else {
                    continue;
                };
                if let Ok(text) = date.format(format) {
                    let text = text.to_string();
                    if !samples.contains(&text) {
                        samples.push(text);
                    }
                }
            }
        }
    }
    if samples.is_empty() {
        samples.push(DEFAULT_FORMAT.replace('%', "8"));
    }
    samples
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2023-11-14 22:13:20 UTC; TZ-independent checks use only the year.
    const SECONDS: i64 = 1_700_000_000;

    #[test]
    fn default_format_matches_the_previous_hardcoded_text() {
        let text = format_unix_with(DEFAULT_FORMAT, SECONDS).unwrap();
        assert_eq!(text.len(), "2023-11-14 22:13".len());
        assert!(text.starts_with("2023-11-1"));
    }

    #[test]
    fn custom_formats_are_applied() {
        assert_eq!(format_unix_with("%Y", SECONDS).as_deref(), Some("2023"));
        let text = format_unix_with("%d.%m.%Y", SECONDS).unwrap();
        assert!(text.ends_with(".11.2023"));
        assert_eq!(
            format_unix_with("year %Y %%", SECONDS).as_deref(),
            Some("year 2023 %")
        );
    }

    #[test]
    fn invalid_formats_fall_back_to_the_default() {
        let default = format_unix_with(DEFAULT_FORMAT, SECONDS);
        for bad in [
            "",
            "   ",
            "%Q",
            "abc%",
            "%Y\n",
            "%n",
            &"%Y".repeat(40),
            "%-",
        ] {
            assert!(!is_valid(bad), "{bad:?}");
            assert_eq!(effective(bad), DEFAULT_FORMAT);
            assert_eq!(format_unix_with(bad, SECONDS), default, "{bad:?}");
        }
        for good in [
            "%Y",
            "%d %b %Y",
            "%-d/%-m/%y %H:%M:%S",
            "%A, %e %B %Y",
            "%Y-%m-%d",
        ] {
            assert!(is_valid(good), "{good:?}");
        }
    }

    #[test]
    fn active_format_is_used_and_falls_back() {
        set_active("%Y");
        assert_eq!(format_unix(SECONDS).as_deref(), Some("2023"));
        assert_eq!(format_unix_utc(SECONDS), "2023 UTC");
        set_active("%Y %z");
        assert_eq!(format_unix_utc(SECONDS), "2023 +0000");
        set_active("%Q");
        assert_eq!(active(), DEFAULT_FORMAT);
        set_active(DEFAULT_FORMAT);
        // UTC whatever the local zone is.
        assert_eq!(format_unix_utc(SECONDS), "2023-11-14 22:13 UTC");
    }

    #[test]
    fn width_samples_use_wide_digits_and_names() {
        assert_eq!(
            width_samples(DEFAULT_FORMAT),
            ["8888-08-28 08:08", "8888-08-28 20:08"]
        );
        let named = width_samples("%A %d %B %Y");
        assert!(named.len() > 12, "{named:?}");
        let longest = named.iter().map(String::len).max().unwrap();
        assert!(named.iter().any(|text| text.len() == longest));
        // Invalid formats are measured as the default.
        assert_eq!(width_samples("%Q"), width_samples(DEFAULT_FORMAT));
    }
}
