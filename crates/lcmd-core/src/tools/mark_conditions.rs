//! Conditions of "Select by pattern" besides the name mask: size, modification
//! time and attributes.
//!
//! They reuse the search's model ([`SearchRange`] for size and time,
//! [`SearchAttrs`] for hidden, read-only and kind) and add what a panel entry
//! has beyond it (executable, symbolic link, "in the last N days"). The text
//! the dialog remembers is [`MarkConditionsConfig`] (`[mark_conditions]` in
//! `state.toml`); [`MarkConditionsConfig::conditions`] validates it.
//!
//! Dates are days in UTC, like the search's, so a range covers the same
//! instants in both. [`parse_size`] and [`parse_date`] are also what the search
//! form uses.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::search::{SearchAttrs, SearchKind, SearchRange};
use crate::{Entry, EntryKey};

const DAY: u64 = 86_400;
const DAY_SECONDS: i64 = 86_400;

/// A tri-state attribute choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tri {
    /// Not part of the condition.
    #[default]
    Any,
    Yes,
    No,
}

impl Tri {
    #[must_use]
    pub fn flag(self) -> Option<bool> {
        match self {
            Self::Any => None,
            Self::Yes => Some(true),
            Self::No => Some(false),
        }
    }

    #[must_use]
    pub fn from_index(index: u32) -> Self {
        match index {
            1 => Self::Yes,
            2 => Self::No,
            _ => Self::Any,
        }
    }

    #[must_use]
    pub fn index(self) -> u32 {
        self as u32
    }
}

/// Folders, files or both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkKind {
    #[default]
    Any,
    Files,
    Folders,
}

impl MarkKind {
    #[must_use]
    pub fn from_index(index: u32) -> Self {
        match index {
            1 => Self::Files,
            2 => Self::Folders,
            _ => Self::Any,
        }
    }

    #[must_use]
    pub fn index(self) -> u32 {
        self as u32
    }

    fn search_kind(self) -> SearchKind {
        match self {
            Self::Any => SearchKind::Any,
            Self::Files => SearchKind::Files,
            Self::Folders => SearchKind::Directories,
        }
    }
}

/// What is wrong with a condition field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConditionProblem {
    BadSize,
    BadDate,
    BadDays,
    /// The largest size is below the smallest.
    SizeOrder,
    /// The latest date is before the earliest.
    DateOrder,
}

/// A problem and the field (see [`MarkConditionsConfig`]) that has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConditionError {
    pub field: &'static str,
    pub problem: ConditionProblem,
}

/// The conditions as the dialog remembers them: the text typed, so that it
/// comes back as typed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MarkConditionsConfig {
    /// Smallest size, for example `10 KiB`; empty for none.
    pub min_size: String,
    pub max_size: String,
    /// Earliest modification day, `YYYY-MM-DD`.
    pub min_date: String,
    /// Latest modification day, `YYYY-MM-DD`.
    pub max_date: String,
    /// Modified within this many days before now.
    pub last_days: String,
    pub hidden: Tri,
    pub readonly: Tri,
    pub executable: Tri,
    pub symlink: Tri,
    pub kind: MarkKind,
}

/// Validated conditions; every condition that is set must hold.
#[derive(Clone, Debug, Default)]
pub struct MarkConditions {
    pub size: SearchRange<u64>,
    pub modified: SearchRange<SystemTime>,
    /// Modified at most this many days before the `now` given to
    /// [`MarkConditions::matches`].
    pub last_days: Option<u32>,
    pub attrs: SearchAttrs,
    pub executable: Option<bool>,
    pub symlink: Option<bool>,
}

impl MarkConditionsConfig {
    /// Whether no condition is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Validates the fields.
    ///
    /// # Errors
    /// Every field that cannot be used, in the order of the dialog.
    pub fn conditions(&self) -> Result<MarkConditions, Vec<ConditionError>> {
        let mut errors = Vec::new();
        let min_size = field(
            &mut errors,
            "min_size",
            optional(&self.min_size, parse_size),
        );
        let max_size = field(
            &mut errors,
            "max_size",
            optional(&self.max_size, parse_size),
        );
        let min_date = field(
            &mut errors,
            "min_date",
            optional(&self.min_date, |text| parse_date(text, false)),
        );
        let max_date = field(
            &mut errors,
            "max_date",
            optional(&self.max_date, |text| parse_date(text, true)),
        );
        let last_days = field(
            &mut errors,
            "last_days",
            optional(&self.last_days, parse_days),
        );
        if min_size.zip(max_size).is_some_and(|(min, max)| min > max) {
            errors.push(ConditionError {
                field: "max_size",
                problem: ConditionProblem::SizeOrder,
            });
        }
        if min_date.zip(max_date).is_some_and(|(min, max)| min > max) {
            errors.push(ConditionError {
                field: "max_date",
                problem: ConditionProblem::DateOrder,
            });
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(MarkConditions {
            size: SearchRange {
                min: min_size,
                max: max_size,
            },
            modified: SearchRange {
                min: min_date,
                max: max_date,
            },
            last_days,
            attrs: SearchAttrs {
                hidden: self.hidden.flag(),
                readonly: self.readonly.flag(),
                kind: self.kind.search_kind(),
            },
            executable: self.executable.flag(),
            symlink: self.symlink.flag(),
        })
    }
}

fn field<T>(
    errors: &mut Vec<ConditionError>,
    field: &'static str,
    result: Result<Option<T>, ConditionProblem>,
) -> Option<T> {
    match result {
        Ok(value) => value,
        Err(problem) => {
            errors.push(ConditionError { field, problem });
            None
        }
    }
}

fn optional<T>(
    text: &str,
    parse: impl Fn(&str) -> Result<T, ConditionProblem>,
) -> Result<Option<T>, ConditionProblem> {
    let text = text.trim();
    if text.is_empty() {
        Ok(None)
    } else {
        parse(text).map(Some)
    }
}

fn parse_days(text: &str) -> Result<u32, ConditionProblem> {
    text.trim().parse().map_err(|_| ConditionProblem::BadDays)
}

/// Parses a size: a number (decimals allowed) with an optional unit, `K`, `M`,
/// `G` or `T` (also `KB`, `KiB`, ...; all powers of 1024) or `B`. A plain
/// number is bytes.
///
/// # Errors
/// [`ConditionProblem::BadSize`] for anything else.
pub fn parse_size(text: &str) -> Result<u64, ConditionProblem> {
    let text = text.trim();
    // Both decimal separators, whatever the locale: sizes are shown with one
    // and typed with either.
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ','))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let power = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 0,
        "k" | "kb" | "kib" => 1,
        "m" | "mb" | "mib" => 2,
        "g" | "gb" | "gib" => 3,
        "t" | "tb" | "tib" => 4,
        _ => return Err(ConditionProblem::BadSize),
    };
    let factor = 1024_u64.pow(power);
    if let Ok(whole) = number.parse::<u64>() {
        return whole.checked_mul(factor).ok_or(ConditionProblem::BadSize);
    }
    // "1,000" is a thousand to whoever writes decimals with a point.
    if let Some((_, after)) = number.split_once(',')
        && after.len() == 3
        && crate::units::decimal_separator() != ','
    {
        return Err(ConditionProblem::BadSize);
    }
    let fraction: f64 = number
        .replace(',', ".")
        .parse()
        .map_err(|_| ConditionProblem::BadSize)?;
    #[allow(clippy::cast_precision_loss)]
    let bytes = fraction * factor as f64;
    if bytes.is_finite() && (0.0..1.8e19).contains(&bytes) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Ok(bytes as u64)
    } else {
        Err(ConditionProblem::BadSize)
    }
}

/// Parses `YYYY-MM-DD` as the first instant of that day in UTC, or with `end`
/// as the last one (a nanosecond before the next day).
///
/// # Errors
/// [`ConditionProblem::BadDate`] for anything else, also for days that do not
/// exist.
pub fn parse_date(text: &str, end: bool) -> Result<SystemTime, ConditionProblem> {
    let bad = ConditionProblem::BadDate;
    let mut parts = text.trim().splitn(3, '-');
    let mut number = |digits: usize| -> Result<i64, ConditionProblem> {
        let part = parts.next().ok_or(bad)?;
        if part.len() != digits || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad);
        }
        part.parse().map_err(|_| bad)
    };
    let (year, month, day) = (number(4)?, number(2)?, number(2)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let length = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(bad),
    };
    if !(1..=length).contains(&day) {
        return Err(bad);
    }
    // Days since 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let shifted = (month + 9) % 12;
    let day_of_year = (153 * shifted + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let seconds = days
        .checked_mul(DAY_SECONDS)
        .and_then(|seconds| seconds.checked_add(if end { DAY_SECONDS - 1 } else { 0 }))
        .ok_or(bad)?;
    let magnitude = Duration::from_secs(seconds.unsigned_abs());
    let time = if seconds >= 0 {
        UNIX_EPOCH + magnitude
    } else {
        UNIX_EPOCH - magnitude
    };
    Ok(if end {
        time + Duration::from_nanos(999_999_999)
    } else {
        time
    })
}

impl MarkConditions {
    /// Whether no condition is set (the name mask alone decides).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.size.min.is_none()
            && self.size.max.is_none()
            && self.modified.min.is_none()
            && self.modified.max.is_none()
            && self.last_days.is_none()
            && self.attrs == SearchAttrs::default()
            && self.executable.is_none()
            && self.symlink.is_none()
    }

    /// Whether `entry` meets every condition. `folder_size` is the calculated
    /// total of a folder; a folder without one fails a size condition. `now` is
    /// the moment "in the last N days" counts back from.
    #[must_use]
    pub fn matches(&self, entry: &Entry, folder_size: Option<u64>, now: SystemTime) -> bool {
        if self.size.min.is_some() || self.size.max.is_some() {
            let size = if entry.is_dir() {
                folder_size
            } else {
                entry.size
            };
            if !size.is_some_and(|size| self.size.contains(&size)) {
                return false;
            }
        }
        if !self.modified_matches(entry.modified, now) {
            return false;
        }
        let dir_like = entry.is_dir_like();
        match self.attrs.kind {
            SearchKind::Files if dir_like => return false,
            SearchKind::Directories if !dir_like => return false,
            _ => {}
        }
        self.attrs
            .hidden
            .is_none_or(|value| value == entry.attrs.hidden)
            && self
                .attrs
                .readonly
                .is_none_or(|value| value == entry.attrs.readonly)
            && self
                .executable
                .is_none_or(|value| value == is_executable(entry))
            && self.symlink.is_none_or(|value| value == entry.is_link())
    }

    fn modified_matches(&self, modified: Option<SystemTime>, now: SystemTime) -> bool {
        let mut range = self.modified.clone();
        if let Some(days) = self.last_days {
            let cutoff = now
                .checked_sub(Duration::from_secs(u64::from(days) * DAY))
                .unwrap_or(UNIX_EPOCH);
            range.min = Some(range.min.map_or(cutoff, |min| min.max(cutoff)));
        }
        if range.min.is_none() && range.max.is_none() {
            return true;
        }
        modified.is_some_and(|modified| range.contains(&modified))
    }

    /// The entries of `entries` whose name `mask` matches and that meet the
    /// conditions; `folder_sizes` holds the calculated folder totals.
    pub fn select<'a>(
        &'a self,
        entries: impl IntoIterator<Item = &'a std::sync::Arc<Entry>> + 'a,
        mask: &'a crate::Mask,
        folder_sizes: &'a HashMap<EntryKey, u64>,
        now: SystemTime,
    ) -> impl Iterator<Item = &'a std::sync::Arc<Entry>> + 'a {
        entries.into_iter().filter(move |entry| {
            mask.matches(&entry.name.to_string_lossy())
                && self.matches(entry, folder_sizes.get(&entry.key()).copied(), now)
        })
    }
}

/// A file with an execute bit; without Unix permissions (Windows, archives of
/// other systems) a file with an executable extension.
fn is_executable(entry: &Entry) -> bool {
    if entry.is_dir_like() {
        return false;
    }
    match entry.attrs.unix_mode {
        Some(mode) => mode & 0o111 != 0,
        None => std::path::Path::new(&entry.name)
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|extension| {
                ["exe", "com", "bat", "cmd", "msi", "ps1"]
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known))
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attrs, EntryKind, Location, Mask, Properties};
    use std::ffi::OsString;
    use std::sync::Arc;

    const NOW: u64 = 1_700_000_000;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn entry(name: &str, kind: EntryKind, size: Option<u64>, age_days: Option<u64>) -> Entry {
        Entry {
            name: OsString::from(name),
            location: Location::local(format!("/work/{name}")),
            kind,
            size,
            modified: age_days.map(|days| at(NOW - days * DAY)),
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: Properties::default(),
        }
    }

    fn file(name: &str, size: u64, age_days: u64) -> Entry {
        entry(name, EntryKind::File, Some(size), Some(age_days))
    }

    fn config(set: impl FnOnce(&mut MarkConditionsConfig)) -> MarkConditions {
        let mut config = MarkConditionsConfig::default();
        set(&mut config);
        config.conditions().unwrap()
    }

    #[test]
    fn sizes_parse_with_units() {
        let cases = [
            ("0", Some(0)),
            ("1024", Some(1024)),
            (" 10 k ", Some(10 * 1024)),
            ("10KiB", Some(10 * 1024)),
            ("1.5M", Some(3 * 512 * 1024)),
            // As shown in a locale with a decimal comma.
            ("1,5M", Some(3 * 512 * 1024)),
            ("1,5,0", None),
            // A group of digits, not a decimal, where decimals have a point.
            ("1,000", None),
            ("1.000", Some(1)),
            ("2 GB", Some(2 << 30)),
            ("1T", Some(1 << 40)),
            ("5 b", Some(5)),
            ("", None),
            ("k", None),
            ("-1", None),
            ("1x", None),
            ("1..2", None),
            ("99999999999T", None),
        ];
        for (text, expected) in cases {
            assert_eq!(parse_size(text).ok(), expected, "{text:?}");
        }
    }

    #[test]
    fn dates_parse_as_utc_days() {
        assert_eq!(parse_date("1970-01-01", false), Ok(UNIX_EPOCH));
        assert_eq!(
            parse_date("1970-01-01", true),
            Ok(at(DAY - 1) + Duration::from_nanos(999_999_999))
        );
        assert_eq!(parse_date("2023-11-14", false), Ok(at(1_699_920_000)));
        assert_eq!(parse_date("2024-02-29", false), Ok(at(1_709_164_800)));
        assert_eq!(
            parse_date("1969-12-31", false),
            Ok(UNIX_EPOCH - Duration::from_secs(DAY))
        );
        for bad in [
            "",
            "2023-1-1",
            "2023-13-01",
            "2023-02-29",
            "2023-04-31",
            "2023-00-10",
            "x",
            "2023/01/01",
            "2023-01-01-01",
            "2023-01-00",
        ] {
            assert_eq!(
                parse_date(bad, false),
                Err(ConditionProblem::BadDate),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn invalid_fields_are_reported_with_their_field() {
        let config = MarkConditionsConfig {
            min_size: "abc".into(),
            max_date: "2023-02-30".into(),
            last_days: "-3".into(),
            ..MarkConditionsConfig::default()
        };
        let fields: Vec<_> = config
            .conditions()
            .unwrap_err()
            .iter()
            .map(|error| error.field)
            .collect();
        assert_eq!(fields, ["min_size", "max_date", "last_days"]);
        let order = MarkConditionsConfig {
            min_size: "2k".into(),
            max_size: "1k".into(),
            min_date: "2023-05-02".into(),
            max_date: "2023-05-01".into(),
            ..MarkConditionsConfig::default()
        };
        let problems: Vec<_> = order
            .conditions()
            .unwrap_err()
            .iter()
            .map(|error| (error.field, error.problem))
            .collect();
        assert_eq!(
            problems,
            [
                ("max_size", ConditionProblem::SizeOrder),
                ("max_date", ConditionProblem::DateOrder)
            ]
        );
    }

    #[test]
    fn default_conditions_match_everything() {
        let conditions = MarkConditionsConfig::default().conditions().unwrap();
        assert!(conditions.is_empty());
        assert!(MarkConditionsConfig::default().is_empty());
        let nothing_known = entry("x", EntryKind::Special, None, None);
        assert!(conditions.matches(&nothing_known, None, at(NOW)));
    }

    #[test]
    fn size_conditions() {
        let cases: [(&str, &str, u64, bool); 7] = [
            ("1k", "", 1024, true),
            ("1k", "", 1023, false),
            ("", "1k", 1024, true),
            ("", "1k", 1025, false),
            ("1k", "2k", 1500, true),
            ("1k", "2k", 3000, false),
            ("", "", 5, true),
        ];
        for (min, max, size, expected) in cases {
            let conditions = config(|c| {
                c.min_size = min.into();
                c.max_size = max.into();
            });
            assert_eq!(
                conditions.matches(&file("f", size, 0), None, at(NOW)),
                expected,
                "{min:?}..{max:?} vs {size}"
            );
        }
    }

    #[test]
    fn folders_count_for_size_only_when_their_size_is_known() {
        let folder = entry("d", EntryKind::Dir, Some(4096), Some(0));
        let big = config(|c| c.min_size = "1m".into());
        assert!(!big.matches(&folder, None, at(NOW)), "unknown size");
        assert!(!big.matches(&folder, Some(10), at(NOW)));
        assert!(big.matches(&folder, Some(3 << 20), at(NOW)));
        // The listed 4096 bytes of a folder never count.
        let small = config(|c| c.max_size = "10k".into());
        assert!(!small.matches(&folder, None, at(NOW)));
        assert!(small.matches(&folder, Some(0), at(NOW)));
        // Not about size: unknown is fine.
        let hidden_only = config(|c| c.hidden = Tri::No);
        assert!(hidden_only.matches(&folder, None, at(NOW)));
        // A file without a size fails a size condition.
        let unknown = entry("f", EntryKind::File, None, None);
        assert!(!big.matches(&unknown, None, at(NOW)));
    }

    #[test]
    fn date_conditions() {
        // NOW is 2023-11-14 22:13:20 UTC; age 0 is that instant.
        let cases: [(&str, &str, u64, bool); 6] = [
            ("2023-11-14", "", 0, true),
            ("2023-11-15", "", 0, false),
            ("", "2023-11-13", 1, true),
            ("", "2023-11-13", 0, false),
            ("2023-11-01", "2023-11-10", 1, false),
            ("2023-11-01", "2023-11-10", 10, true),
        ];
        for (min, max, age, expected) in cases {
            let conditions = config(|c| {
                c.min_date = min.into();
                c.max_date = max.into();
            });
            assert_eq!(
                conditions.matches(&file("f", 1, age), None, at(NOW)),
                expected,
                "{min:?}..{max:?} age {age}"
            );
        }
        let dated = config(|c| c.min_date = "2000-01-01".into());
        let undated = entry("f", EntryKind::File, Some(1), None);
        assert!(
            !dated.matches(&undated, None, at(NOW)),
            "no time never matches"
        );
    }

    #[test]
    fn last_days_counts_back_from_the_injected_now() {
        let week = config(|c| c.last_days = "7".into());
        assert!(week.matches(&file("a", 1, 0), None, at(NOW)));
        assert!(
            week.matches(&file("a", 1, 7), None, at(NOW)),
            "the boundary counts"
        );
        assert!(!week.matches(&file("a", 1, 8), None, at(NOW)));
        assert!(
            !week.matches(&file("a", 1, 8), None, at(NOW + DAY)),
            "later now, later cutoff"
        );
        assert!(!week.matches(&file("a", 1, 7), None, at(NOW + DAY)));
        // A file from the future is not older than N days.
        let future = entry("f", EntryKind::File, Some(1), None);
        let mut future = future;
        future.modified = Some(at(NOW + 10 * DAY));
        assert!(week.matches(&future, None, at(NOW)));
        // Combined with a date range the later lower bound wins.
        let both = config(|c| {
            c.last_days = "30".into();
            c.min_date = "2023-11-10".into();
        });
        assert!(both.matches(&file("a", 1, 2), None, at(NOW)));
        assert!(!both.matches(&file("a", 1, 10), None, at(NOW)));
        // `0` days means since this very moment.
        let zero = config(|c| c.last_days = "0".into());
        assert!(zero.matches(&file("a", 1, 0), None, at(NOW)));
        assert!(!zero.matches(&file("a", 1, 1), None, at(NOW)));
        // A huge count does not overflow.
        let huge = config(|c| c.last_days = "4294967295".into());
        assert!(huge.matches(&file("a", 1, 3000), None, at(NOW)));
    }

    #[test]
    fn attribute_conditions() {
        let mut hidden = file(".h", 1, 0);
        hidden.attrs.hidden = true;
        let mut readonly = file("r", 1, 0);
        readonly.attrs.readonly = true;
        let mut script = file("run.sh", 1, 0);
        script.attrs.unix_mode = Some(0o755);
        let mut plain = file("plain", 1, 0);
        plain.attrs.unix_mode = Some(0o644);
        let folder = entry("d", EntryKind::Dir, None, Some(0));
        let mut folder_x = folder.clone();
        folder_x.attrs.unix_mode = Some(0o755);
        let link = |to_dir| {
            entry(
                "l",
                EntryKind::Symlink {
                    target: "t".into(),
                    broken: false,
                    to_dir,
                },
                Some(1),
                Some(0),
            )
        };
        let windows_exe = file("SETUP.EXE", 1, 0);
        let windows_text = file("notes.txt", 1, 0);

        let cases: Vec<(&str, MarkConditions, Vec<&Entry>, Vec<&Entry>)> = vec![
            (
                "hidden",
                config(|c| c.hidden = Tri::Yes),
                vec![&hidden],
                vec![&plain, &readonly],
            ),
            (
                "not hidden",
                config(|c| c.hidden = Tri::No),
                vec![&plain, &readonly],
                vec![&hidden],
            ),
            (
                "read-only",
                config(|c| c.readonly = Tri::Yes),
                vec![&readonly],
                vec![&plain],
            ),
            (
                "executable",
                config(|c| c.executable = Tri::Yes),
                vec![&script, &windows_exe],
                vec![&plain, &folder_x, &windows_text],
            ),
            (
                "not executable",
                config(|c| c.executable = Tri::No),
                vec![&plain, &folder_x, &windows_text],
                vec![&script, &windows_exe],
            ),
            (
                "files",
                config(|c| c.kind = MarkKind::Files),
                vec![&plain, &hidden],
                vec![&folder],
            ),
            (
                "folders",
                config(|c| c.kind = MarkKind::Folders),
                vec![&folder],
                vec![&plain],
            ),
        ];
        for (name, conditions, yes, no) in cases {
            for entry in yes {
                assert!(
                    conditions.matches(entry, None, at(NOW)),
                    "{name}: {:?}",
                    entry.name
                );
            }
            for entry in no {
                assert!(
                    !conditions.matches(entry, None, at(NOW)),
                    "{name}: {:?}",
                    entry.name
                );
            }
        }

        let symlinks = config(|c| c.symlink = Tri::Yes);
        assert!(symlinks.matches(&link(false), None, at(NOW)));
        assert!(symlinks.matches(&link(true), None, at(NOW)));
        assert!(!symlinks.matches(&plain, None, at(NOW)));
        let no_symlinks = config(|c| c.symlink = Tri::No);
        assert!(!no_symlinks.matches(&link(false), None, at(NOW)));
        // A link to a folder is a folder for the kind condition.
        let folders = config(|c| c.kind = MarkKind::Folders);
        assert!(folders.matches(&link(true), None, at(NOW)));
        assert!(!folders.matches(&link(false), None, at(NOW)));
    }

    #[test]
    fn conditions_combine_with_each_other_and_the_name_mask() {
        let entries: Vec<Arc<Entry>> = vec![
            Arc::new(file("a.log", 5000, 1)),
            Arc::new(file("b.log", 50, 1)),
            Arc::new(file("c.log", 5000, 40)),
            Arc::new(file("d.txt", 5000, 1)),
            Arc::new(entry("logs", EntryKind::Dir, Some(4096), Some(1))),
        ];
        let names = |conditions: &MarkConditions, mask: &str, sizes: &HashMap<EntryKey, u64>| {
            conditions
                .select(&entries, &Mask::parse(mask).unwrap(), sizes, at(NOW))
                .map(|entry| entry.name.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let none = HashMap::new();
        let conditions = config(|c| {
            c.min_size = "1k".into();
            c.last_days = "7".into();
        });
        assert_eq!(names(&conditions, "*.log", &none), ["a.log"]);
        assert_eq!(names(&conditions, "*", &none), ["a.log", "d.txt"]);
        let sizes = HashMap::from([(entries[4].key(), 9000)]);
        assert_eq!(names(&conditions, "*", &sizes), ["a.log", "d.txt", "logs"]);
        assert_eq!(
            names(&MarkConditions::default(), "*.log", &none),
            ["a.log", "b.log", "c.log"]
        );
    }

    #[test]
    fn remembered_conditions_round_trip_through_toml() {
        let config = MarkConditionsConfig {
            min_size: "10 KiB".into(),
            last_days: "3".into(),
            hidden: Tri::No,
            kind: MarkKind::Files,
            ..MarkConditionsConfig::default()
        };
        let text = toml::to_string(&config).unwrap();
        assert_eq!(
            toml::from_str::<MarkConditionsConfig>(&text).unwrap(),
            config
        );
        // Unknown or missing values fall back to the defaults.
        assert_eq!(
            toml::from_str::<MarkConditionsConfig>("last_days = \"2\"")
                .unwrap()
                .last_days,
            "2"
        );
        assert_eq!(
            toml::from_str::<MarkConditionsConfig>("").unwrap(),
            MarkConditionsConfig::default()
        );
    }
}
