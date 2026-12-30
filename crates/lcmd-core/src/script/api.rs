//! The script API: the entry binding, the `Time` type and the helper functions.

use std::sync::Arc;
use std::time::SystemTime;

use rhai::{Dynamic, Engine, EvalAltResult, ImmutableString, NativeCallContext, Scope};

use super::time::{self, DEFAULT_TIME_PATTERN, TimeFormatter};
use crate::Entry;
use crate::metadata::{MediaDetails, MediaField, MetadataDateTime};
use crate::plugin_fields::messages::is_message_key;
use crate::plugin_fields::{FieldStore, FieldValue, KEY_PREFIX};
use crate::property::{PropertyValue, format_attributes, format_mode};

/// A time value in scripts (type name `Time`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ScriptTime(pub(crate) SystemTime);

/// The current entry in scripts (type name `Entry`): `entry["unix.uid"]`.
#[derive(Clone, Debug)]
pub(crate) struct ScriptEntry(pub(crate) Arc<Entry>);

/// The photo, music and video details in Multi-rename (type name `Media`):
/// `media.artist`, `()` when the file has none.
#[derive(Clone, Debug)]
pub(crate) struct ScriptMedia(pub(crate) Arc<MediaDetails>);

impl ScriptMedia {
    fn value(&self, field: MediaField) -> Dynamic {
        let details = &*self.0;
        let text = |value: &Option<String>| {
            value.as_deref().map_or(Dynamic::UNIT, |value| {
                Dynamic::from(ImmutableString::from(value))
            })
        };
        let number = |value: Option<u64>| {
            value.map_or(Dynamic::UNIT, |n| Dynamic::from_int(saturating_i64(n)))
        };
        match field {
            MediaField::DateTaken => details
                .date_taken
                .map_or(Dynamic::UNIT, |date| Dynamic::from(ScriptDate(date))),
            MediaField::CameraMake => text(&details.camera_make),
            MediaField::CameraModel => text(&details.camera_model),
            MediaField::Width => number(details.width),
            MediaField::Height => number(details.height),
            MediaField::Artist => text(&details.artist),
            MediaField::Album => text(&details.album),
            MediaField::Title => text(&details.title),
            MediaField::Track => number(details.track.map(u64::from)),
            MediaField::Disc => number(details.disc.map(u64::from)),
            MediaField::Year => number(details.year.map(u64::from)),
            MediaField::Genre => text(&details.genre),
            MediaField::Duration => number(details.duration.map(|duration| duration.as_secs())),
        }
    }
}

impl ScriptMedia {
    pub(crate) fn is_absent(&self, field: MediaField) -> bool {
        self.value(field).is_unit()
    }
}

/// A date and time without a time zone (type name `Date`): `media.date_taken`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScriptDate(pub(crate) MetadataDateTime);

/// The fields of `date` as they are, for [`crate::script::format_civil`].
pub(crate) fn naive_civil(date: &MetadataDateTime) -> time::CivilTime {
    time::CivilTime {
        year: i64::from(date.year),
        month: u32::from(date.month),
        day: u32::from(date.day),
        hour: u32::from(date.hour),
        minute: u32::from(date.minute),
        second: u32::from(date.second),
        nanosecond: 0,
        utc_offset: date.offset.map_or(0, |minutes| i32::from(minutes) * 60),
        zone: std::borrow::Cow::Borrowed(""),
    }
}

/// How a date without a zone reads in a name: no colons.
pub(crate) const NAIVE_DATE_PATTERN: &str = "%Y-%m-%d %H.%M.%S";

fn format_date(date: ScriptDate, pattern: &str) -> String {
    time::format_civil(&naive_civil(&date.0), 0, pattern)
}

/// The entry an expression is evaluated for: borrowed, or shared (no clone needed when
/// the script uses the `entry` object).
#[derive(Clone, Copy, Debug)]
pub enum EntryArg<'a> {
    Borrowed(&'a Entry),
    Shared(&'a Arc<Entry>),
}

impl<'a> From<&'a Entry> for EntryArg<'a> {
    fn from(entry: &'a Entry) -> Self {
        Self::Borrowed(entry)
    }
}

impl<'a> From<&'a Arc<Entry>> for EntryArg<'a> {
    fn from(entry: &'a Arc<Entry>) -> Self {
        Self::Shared(entry)
    }
}

impl EntryArg<'_> {
    fn entry(&self) -> &Entry {
        match self {
            Self::Borrowed(entry) => entry,
            Self::Shared(entry) => entry,
        }
    }

    fn shared(&self) -> Arc<Entry> {
        match self {
            Self::Borrowed(entry) => Arc::new((*entry).clone()),
            Self::Shared(entry) => Arc::clone(entry),
        }
    }
}

/// The variables every entry expression can use, in bit order of [`UsedVariables`].
pub const ENTRY_VARIABLES: &[&str] = &[
    "name", "ext", "size", "modified", "created", "accessed", "kind", "is_dir", "is_link",
    "hidden", "entry",
];

/// The entry variables a script mentions (a superset of those it uses).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct UsedVariables(u16);

impl UsedVariables {
    /// Every identifier-like word of `source` (including words inside strings and
    /// comments, which only over-approximates) that names an entry variable.
    pub(crate) fn scan(source: &str) -> Self {
        let mut used = 0_u16;
        for word in source.split(|ch: char| !(ch.is_alphanumeric() || ch == '_')) {
            if let Some(index) = ENTRY_VARIABLES.iter().position(|name| *name == word) {
                used |= 1 << index;
            }
        }
        Self(used)
    }

    pub(crate) fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    fn contains(self, index: usize) -> bool {
        self.0 & (1 << index) != 0
    }
}

/// A scope declaring every entry variable, for compiling with strict variables. The
/// values are not constants, so the optimiser cannot fold them into the AST.
pub(crate) fn compile_scope() -> Scope<'static> {
    let mut scope = Scope::new();
    for name in ENTRY_VARIABLES {
        scope.push_dynamic(*name, Dynamic::UNIT);
    }
    scope
}

/// Pushes the `used` entry variables of `entry` as constants.
pub(crate) fn bind_entry(scope: &mut Scope<'_>, entry: EntryArg<'_>, used: UsedVariables) {
    let fields = entry.entry();
    for (index, name) in ENTRY_VARIABLES.iter().enumerate() {
        if !used.contains(index) {
            continue;
        }
        let value = match *name {
            "is_dir" => Dynamic::from_bool(fields.is_dir_like()),
            "is_link" => Dynamic::from_bool(fields.is_link()),
            "entry" => Dynamic::from(ScriptEntry(entry.shared())),
            key => property_dynamic(fields.property(key)),
        };
        scope.push_constant_dynamic(*name, value);
    }
}

fn saturating_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Converts a property value for scripts; a missing property is `()`.
pub(crate) fn property_dynamic(value: Option<PropertyValue>) -> Dynamic {
    match value {
        None => Dynamic::UNIT,
        Some(PropertyValue::Bool(value)) => Dynamic::from_bool(value),
        Some(PropertyValue::Int(value)) => Dynamic::from_int(value),
        Some(PropertyValue::UInt(value) | PropertyValue::Size(value)) => {
            Dynamic::from_int(saturating_i64(value))
        }
        Some(PropertyValue::Mode(value) | PropertyValue::Attributes(value)) => {
            Dynamic::from_int(i64::from(value))
        }
        Some(PropertyValue::Time(value)) => Dynamic::from(ScriptTime(value)),
        Some(PropertyValue::Text(value)) => Dynamic::from(ImmutableString::from(&*value)),
    }
}

/// Template text of a value: `()` is empty, strings are verbatim, times use the
/// default pattern, everything else is Rhai's `to_string`.
pub(crate) fn display(value: &Dynamic, formatter: &dyn TimeFormatter) -> String {
    if value.is_unit() {
        String::new()
    } else if let Some(text) = value.read_lock::<ImmutableString>() {
        text.to_string()
    } else if let Some(time) = value.read_lock::<ScriptTime>() {
        time::format_time(formatter, time.0, DEFAULT_TIME_PATTERN)
    } else if let Some(date) = value.read_lock::<ScriptDate>() {
        format_date(*date, NAIVE_DATE_PATTERN)
    } else {
        value.to_string()
    }
}

fn too_long(context: &NativeCallContext) -> EvalAltResult {
    EvalAltResult::ErrorDataTooLarge("Length of string".into(), context.call_position())
}

fn byte_count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// The low 32 bits of a mode or attribute value.
fn bits(value: i64) -> u32 {
    u32::try_from(value & 0xFFFF_FFFF).unwrap_or(0)
}

fn octal(value: i64) -> String {
    if value < 0 {
        format!("-{:o}", value.unsigned_abs())
    } else {
        format!("{value:o}")
    }
}

/// The file name part of a `/` or `\` separated path.
fn basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    match trimmed.rfind(['/', '\\']) {
        Some(index) => &trimmed[index + 1..],
        None => trimmed,
    }
}

/// The name without its extension (same rule as `ext`: dotfiles keep their name).
fn stem(name: &str) -> &str {
    match crate::entry::extension(name, false) {
        Some(ext) => &name[..name.len() - ext.len() - 1],
        None => name,
    }
}

fn pad(
    context: &NativeCallContext,
    formatter: &dyn TimeFormatter,
    value: &Dynamic,
    width: i64,
    fill: char,
    left: bool,
) -> Result<String, Box<EvalAltResult>> {
    let text = display(value, formatter);
    let width = usize::try_from(width).unwrap_or(0);
    let max = context.engine().max_string_size();
    if max > 0 && width > max {
        return Err(too_long(context).into());
    }
    let missing = width.saturating_sub(text.chars().count());
    if missing == 0 {
        return Ok(text);
    }
    let padding: String = std::iter::repeat_n(fill, missing).collect();
    let (mut first, second) = if left {
        (padding, text)
    } else {
        (text, padding)
    };
    first.push_str(&second);
    Ok(first)
}

/// Registers native functions on an engine and records their names.
struct Registrar<'a> {
    engine: &'a mut Engine,
    names: Vec<&'static str>,
}

/// Registers a native function and records its name.
macro_rules! register_fn {
    ($api:expr, $name:expr, $func:expr $(,)?) => {{
        $api.names.push($name);
        $api.engine.register_fn($name, $func);
    }};
}

/// The field of a plugin, `()` when it has no value or was not read yet.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn field_dynamic(value: Option<FieldValue>) -> Dynamic {
    // Whole numbers that an `f64` holds exactly are integers in scripts.
    let number = |number: f64| {
        if number.fract() == 0.0 && number.abs() < 9e15 {
            Dynamic::from_int(number as i64)
        } else {
            Dynamic::from_float(number)
        }
    };
    match value {
        None => Dynamic::UNIT,
        Some(FieldValue::Text(text)) => Dynamic::from(ImmutableString::from(&*text)),
        Some(FieldValue::Number(value)) => number(value),
        Some(FieldValue::Size(bytes)) => Dynamic::from_int(saturating_i64(bytes)),
        Some(FieldValue::Date(time)) => Dynamic::from(ScriptTime(time)),
        Some(FieldValue::Duration(duration)) => number(duration.as_secs_f64()),
        Some(FieldValue::Bool(value)) => Dynamic::from_bool(value),
    }
}

/// Registers the `Time` and `Entry` types and the helper functions; returns the
/// names of the functions (the editor registry describes them, a test compares).
pub(crate) fn register(
    engine: &mut Engine,
    formatter: &Arc<dyn TimeFormatter>,
    fields: Option<Arc<FieldStore>>,
) -> Vec<&'static str> {
    engine.register_type_with_name::<ScriptTime>("Time");
    engine.register_type_with_name::<ScriptEntry>("Entry");

    // Entry: any property by key; `()` when missing.
    engine.register_indexer_get(move |entry: &mut ScriptEntry, key: &str| {
        if key.starts_with(KEY_PREFIX) || is_message_key(key) {
            return field_dynamic(fields.as_ref().and_then(|store| store.value(&entry.0, key)));
        }
        property_dynamic(entry.0.property(key))
    });

    engine.register_type_with_name::<ScriptMedia>("Media");
    engine.register_type_with_name::<ScriptDate>("Date");

    let mut api = Registrar {
        engine,
        names: Vec::new(),
    };

    // Photo, music and video details.
    for field in MediaField::ALL {
        api.names.push(field.key());
        api.engine
            .register_get(field.key(), move |media: &mut ScriptMedia| {
                media.value(field)
            });
    }
    register_fn!(
        api,
        "format",
        |date: ScriptDate, pattern: &str| format_date(date, pattern)
    );
    for name in ["to_string", "to_debug"] {
        register_fn!(api, name, |date: ScriptDate| format_date(
            date,
            NAIVE_DATE_PATTERN
        ));
    }

    // Time.
    let time_formatter = Arc::clone(formatter);
    register_fn!(api, "format", move |time: ScriptTime, pattern: &str| {
        time::format_time(&*time_formatter, time.0, pattern)
    });
    register_fn!(api, "format", |(): (), _: &str| String::new());
    register_fn!(api, "unix", |time: ScriptTime| time::unix_parts(time.0).0);
    register_fn!(api, "unix", |(): ()| Dynamic::UNIT);
    register_fn!(api, "time", |seconds: i64| ScriptTime(time::from_unix(
        seconds
    )));
    for (name, display_formatter) in [
        ("to_string", Arc::clone(formatter)),
        ("to_debug", Arc::clone(formatter)),
    ] {
        register_fn!(api, name, move |time: ScriptTime| {
            time::format_time(&*display_formatter, time.0, DEFAULT_TIME_PATTERN)
        });
    }
    register_fn!(api, "==", |left: ScriptTime, right: ScriptTime| left
        == right);
    register_fn!(api, "!=", |left: ScriptTime, right: ScriptTime| left
        != right);
    register_fn!(api, "<", |left: ScriptTime, right: ScriptTime| left < right);
    register_fn!(api, "<=", |left: ScriptTime, right: ScriptTime| left
        <= right);
    register_fn!(api, ">", |left: ScriptTime, right: ScriptTime| left > right);
    register_fn!(api, ">=", |left: ScriptTime, right: ScriptTime| left
        >= right);
    register_fn!(api, "-", |left: ScriptTime, right: ScriptTime| {
        time::unix_parts(left.0)
            .0
            .saturating_sub(time::unix_parts(right.0).0)
    });

    // Sizes, modes, attributes.
    register_fn!(api, "fmt_size", |bytes: i64| {
        crate::SizeFormat::AutoIec.format_plain(byte_count(bytes))
    });
    register_fn!(api, "fmt_size_iec", |bytes: i64| {
        crate::SizeFormat::AutoIec.format_plain(byte_count(bytes))
    });
    register_fn!(api, "fmt_size_si", |bytes: i64| {
        crate::SizeFormat::AutoSi.format_plain(byte_count(bytes))
    });
    register_fn!(api, "octal", octal);
    register_fn!(api, "mode_string", |mode: i64| format_mode(bits(mode)));
    register_fn!(api, "attr_string", |attributes: i64| {
        format_attributes(bits(attributes))
    });
    for name in [
        "fmt_size",
        "fmt_size_iec",
        "fmt_size_si",
        "octal",
        "mode_string",
        "attr_string",
    ] {
        register_fn!(api, name, |(): ()| String::new());
    }

    // Strings.
    register_fn!(api, "basename", |path: &str| basename(path).to_owned());
    register_fn!(api, "stem", |name: &str| stem(name).to_owned());
    register_fn!(api, "basename", |(): ()| String::new());
    register_fn!(api, "stem", |(): ()| String::new());
    for (name, left) in [("pad_left", true), ("pad_right", false)] {
        let two = Arc::clone(formatter);
        register_fn!(
            api,
            name,
            move |context: NativeCallContext, value: Dynamic, width: i64| {
                pad(&context, &*two, &value, width, ' ', left)
            },
        );
        let three = Arc::clone(formatter);
        register_fn!(
            api,
            name,
            move |context: NativeCallContext, value: Dynamic, width: i64, fill: char| {
                pad(&context, &*three, &value, width, fill, left)
            },
        );
    }
    let text_formatter = Arc::clone(formatter);
    register_fn!(api, "text", move |value: Dynamic| {
        display(&value, &*text_formatter)
    });
    api.names
}

/// Keys shared with the property catalogue, checked by a test.
#[cfg(test)]
pub(crate) const PROPERTY_VARIABLES: &[&str] = &[
    crate::property::keys::NAME,
    crate::property::keys::EXT,
    crate::property::keys::SIZE,
    crate::property::keys::MODIFIED,
    crate::property::keys::CREATED,
    crate::property::keys::ACCESSED,
    crate::property::keys::KIND,
    crate::property::keys::HIDDEN,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_and_helpers() {
        for key in PROPERTY_VARIABLES {
            assert!(ENTRY_VARIABLES.contains(key), "{key}");
            assert!(crate::property::is_standard(key), "{key}");
        }
        assert!(ENTRY_VARIABLES.len() <= 16);
        let used = UsedVariables::scan("fmt_size(size) + entry[\"x\"] + names");
        assert!(used.contains(2) && used.contains(10) && !used.contains(0));
        assert_eq!(basename("/a/b/c.txt"), "c.txt");
        assert_eq!(basename("dir/"), "dir");
        assert_eq!(basename(r"C:\x\y"), "y");
        assert_eq!(basename("plain"), "plain");
        assert_eq!(stem("report.tar.gz"), "report.tar");
        assert_eq!(stem(".bashrc"), ".bashrc");
        assert_eq!(stem("Makefile"), "Makefile");
        assert_eq!(octal(0o755), "755");
        assert_eq!(octal(-8), "-10");
        assert_eq!(bits(0o100_644), 0o100_644);
    }
}
