//! The user's locale for sorting and for numbers, which need not be the
//! language of lcmd's texts: the `LC_COLLATE` and `LC_NUMERIC` categories on
//! Unix, the regional format on Windows.

use icu_decimal::DecimalFormatter;
use icu_decimal::input::Decimal;
use icu_decimal::options::DecimalFormatterOptions;
use icu_locale_core::Locale;

/// The locale names are sorted by; `None` in the `C`/`POSIX` locale.
#[must_use]
pub fn collation_locale() -> Option<String> {
    #[cfg(windows)]
    {
        windows_international("LocaleName")
    }
    #[cfg(not(windows))]
    {
        category("LC_COLLATE", |name| std::env::var(name).ok())
    }
}

/// The decimal separator the user writes numbers with.
#[must_use]
pub fn decimal_separator() -> char {
    #[cfg(windows)]
    {
        // What "Region" in the Control Panel says, also when the user changed it.
        windows_international("sDecimal")
            .and_then(|text| text.chars().next())
            .filter(|separator| !separator.is_alphanumeric())
            .unwrap_or('.')
    }
    #[cfg(not(windows))]
    {
        decimal_separator_of(category("LC_NUMERIC", |name| std::env::var(name).ok()).as_deref())
    }
}

#[cfg(windows)]
fn windows_international(value: &str) -> Option<String> {
    windows_registry::CURRENT_USER
        .open(r"Control Panel\International")
        .and_then(|key| key.get_string(value))
        .ok()
        .filter(|text| !text.is_empty())
}

/// The locale of a POSIX category: `LC_ALL`, else the variable of the
/// category, else `LANG`; empty values do not count. `None` for `C`/`POSIX`.
pub fn category(variable: &str, env: impl Fn(&str) -> Option<String>) -> Option<String> {
    ["LC_ALL", variable, "LANG"]
        .into_iter()
        .find_map(|name| env(name).filter(|value| !value.is_empty()))
        .filter(|value| language_tag(value).is_some())
}

/// The BCP 47 tag of a locale name (`sr_RS.UTF-8@latin` is `sr-Latn-RS`);
/// `None` for `C`/`POSIX` and what is no locale name.
#[must_use]
pub fn language_tag(name: &str) -> Option<String> {
    let (base, modifier) = name.split_once('@').unwrap_or((name, ""));
    let base = base.split('.').next().unwrap_or_default();
    if base.is_empty() || base == "C" || base == "POSIX" {
        return None;
    }
    let mut parts: Vec<&str> = base.split(['_', '-']).collect();
    match modifier {
        "latin" => parts.insert(1, "Latn"),
        "cyrillic" => parts.insert(1, "Cyrl"),
        _ => {}
    }
    let tag = parts.join("-");
    tag.parse::<Locale>().ok().map(|_| tag)
}

/// The decimal separator of a locale (CLDR data); `.` without one.
#[must_use]
pub fn decimal_separator_of(locale: Option<&str>) -> char {
    let separator = || {
        let tag = language_tag(locale?)?;
        // lcmd writes Western digits, so their separator.
        let mut locale: Locale = tag.parse().ok()?;
        locale.extensions.unicode.keywords.set(
            icu_locale_core::extensions::unicode::key!("nu"),
            icu_locale_core::extensions::unicode::value!("latn"),
        );
        let formatter =
            DecimalFormatter::try_new((&locale).into(), DecimalFormatterOptions::default()).ok()?;
        let text = formatter
            .format(&"1.5".parse::<Decimal>().ok()?)
            .to_string();
        text.chars().find(|c| !c.is_numeric())
    };
    separator().unwrap_or('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn a_category_follows_lc_all_then_its_variable_then_lang() {
        let found = |pairs: &[(&str, &str)]| category("LC_COLLATE", env(pairs));
        assert_eq!(found(&[]), None);
        assert_eq!(found(&[("LANG", "pl_PL.UTF-8")]).unwrap(), "pl_PL.UTF-8");
        assert_eq!(
            found(&[("LANG", "pl_PL"), ("LC_COLLATE", "sv_SE")]).unwrap(),
            "sv_SE"
        );
        assert_eq!(
            found(&[("LC_ALL", "de_DE"), ("LC_COLLATE", "sv_SE")]).unwrap(),
            "de_DE"
        );
        assert_eq!(
            found(&[("LC_ALL", ""), ("LANG", "cs_CZ")]).unwrap(),
            "cs_CZ"
        );
        for c in ["C", "POSIX", "C.UTF-8", "C.utf8"] {
            assert_eq!(found(&[("LANG", "pl_PL"), ("LC_COLLATE", c)]), None, "{c}");
        }
    }

    #[test]
    fn locale_names_become_language_tags() {
        assert_eq!(language_tag("pl_PL.UTF-8").unwrap(), "pl-PL");
        assert_eq!(language_tag("de_DE@euro").unwrap(), "de-DE");
        assert_eq!(language_tag("sr_RS.UTF-8@latin").unwrap(), "sr-Latn-RS");
        assert_eq!(language_tag("pl-PL").unwrap(), "pl-PL");
        assert_eq!(language_tag("not a locale"), None);
    }

    #[test]
    fn the_decimal_separator_of_a_locale() {
        for (locale, separator) in [
            ("pl_PL.UTF-8", ','),
            ("de_DE", ','),
            ("de_CH", '.'),
            ("sv_SE", ','),
            ("cs_CZ", ','),
            ("tr_TR", ','),
            ("en_US", '.'),
            ("C", '.'),
            ("POSIX", '.'),
        ] {
            assert_eq!(decimal_separator_of(Some(locale)), separator, "{locale}");
        }
        assert_eq!(decimal_separator_of(None), '.');
    }
}
