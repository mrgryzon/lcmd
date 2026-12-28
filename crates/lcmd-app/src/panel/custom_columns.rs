//! The app-wide script engine (local time) and the compiled custom columns.
//!
//! Custom columns are defined in the config (`[[custom_columns]]`); the window
//! compiles them when the config is loaded or changes and hands the result to the
//! core state (sorting) and to the panels (rendering) through [`current`].

use std::borrow::Cow;
use std::cell::RefCell;
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use lcmd_core::script::{CivilTime, ScriptEngine, ScriptLimits, TimeFormatter};
use lcmd_core::{CustomColumnConfig, CustomColumns};

use crate::i18n::{Fill, gettext};

/// Formats times in the local time zone.
struct LocalTime;

impl LocalTime {
    /// `time` formatted by `GLib` in the local zone and the user's locale.
    fn locale_text(time: SystemTime, format: &str) -> Option<String> {
        let seconds = i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
        let date = glib::DateTime::from_unix_local(seconds).ok()?;
        Some(date.format(format).ok()?.to_string())
    }
}

impl LocalTime {
    /// A date and time without a zone in the locale's `pattern`. UTC stands in
    /// for "no zone": the fields are not converted.
    fn naive_text(civil: &CivilTime, pattern: &str) -> Option<String> {
        let field = |value: u32| i32::try_from(value).ok();
        let date = glib::DateTime::from_utc(
            i32::try_from(civil.year).ok()?,
            field(civil.month)?,
            field(civil.day)?,
            field(civil.hour)?,
            field(civil.minute)?,
            f64::from(civil.second.min(59)),
        )
        .ok()?;
        date.format(pattern).ok().map(Into::into)
    }
}

impl TimeFormatter for LocalTime {
    /// The date in the locale's format (`[d]` of a rename mask).
    fn date_text(&self, time: SystemTime) -> String {
        Self::locale_text(time, "%x").unwrap_or_else(|| lcmd_core::script::Utc.date_text(time))
    }

    /// The time of day in the locale's format (`[t]` of a rename mask).
    fn time_text(&self, time: SystemTime) -> String {
        Self::locale_text(time, "%X").unwrap_or_else(|| lcmd_core::script::Utc.time_text(time))
    }

    fn civil_date_text(&self, civil: &CivilTime) -> String {
        Self::naive_text(civil, "%x")
            .unwrap_or_else(|| lcmd_core::script::Utc.civil_date_text(civil))
    }

    fn civil_time_text(&self, civil: &CivilTime) -> String {
        Self::naive_text(civil, "%X")
            .unwrap_or_else(|| lcmd_core::script::Utc.civil_time_text(civil))
    }

    fn civil(&self, time: SystemTime) -> CivilTime {
        let (seconds, nanosecond) = match time.duration_since(UNIX_EPOCH) {
            Ok(after) => (
                i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
                after.subsec_nanos(),
            ),
            Err(_) => return CivilTime::utc(time),
        };
        let Ok(date) = glib::DateTime::from_unix_local(seconds) else {
            return CivilTime::utc(time);
        };
        let field = |value: i32| u32::try_from(value).unwrap_or(0);
        CivilTime {
            year: i64::from(date.year()),
            month: field(date.month()),
            day: field(date.day_of_month()),
            hour: field(date.hour()),
            minute: field(date.minute()),
            second: field(date.second()),
            nanosecond,
            utc_offset: i32::try_from(date.utc_offset().as_seconds()).unwrap_or(0),
            zone: Cow::Owned(date.timezone_abbreviation().to_string()),
        }
    }
}

/// The one script engine of the app: sandboxed, with local time.
pub(crate) fn engine() -> &'static ScriptEngine {
    static ENGINE: OnceLock<ScriptEngine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        ScriptEngine::with_values(
            ScriptLimits::default(),
            Arc::new(LocalTime),
            Arc::clone(crate::plugins::fields::store()),
        )
    })
}

thread_local! {
    static CURRENT: RefCell<Arc<CustomColumns>> = RefCell::default();
}

/// Compiles `configs`, makes the result the current custom columns and returns it.
/// Ignored definitions are reported on stderr.
pub(crate) fn compile(configs: &[CustomColumnConfig]) -> Arc<CustomColumns> {
    let columns = Arc::new(CustomColumns::build(engine(), configs));
    for problem in columns.problems() {
        eprintln!(
            "Ignoring custom column #{} {:?}: {}",
            problem.index + 1,
            problem.id,
            problem.reason
        );
    }
    for column in columns.iter() {
        if let Some(error) = column.error() {
            eprintln!("Custom column {:?}: {error}", column.id);
        }
    }
    CURRENT.with(|current| *current.borrow_mut() = Arc::clone(&columns));
    columns
}

/// The custom columns of the loaded config.
pub(crate) fn current() -> Arc<CustomColumns> {
    CURRENT.with(|current| Arc::clone(&current.borrow()))
}

/// Sentence for the header tooltip of a column whose template does not compile.
pub(crate) fn error_tooltip(error: &str) -> String {
    // Translators: {error} is the error message of the column template.
    gettext("The template of this column has an error and its cells stay empty. {error}")
        .fill(&[("error", &error)])
}
