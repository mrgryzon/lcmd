//! The fields of a content plugin as fields for lcmd. The names are the plugin's, so
//! untrusted: they are shortened and cleaned to what a manifest can have.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use lcmd_plugin::protocol::metadata::{FieldType, MAX_FIELDS, MAX_TEXT};
use lcmd_plugin::{Value as Json, json};

use crate::native::system::local_time;
use crate::native::wdx::{self, Value, kind};
use crate::text::{Text, hash};

/// How many fields a plugin is asked for.
pub const MAX_PLUGIN_FIELDS: usize = 1000;
/// Up to so many units, each is a field.
const MAX_UNITS: usize = 8;
const MAX_LABEL: usize = 100;
const MAX_UNIT: usize = 20;
/// The most bytes of all names, so that they fit into the manifest.
const MAX_NAMES: usize = 40 * 1024;
/// 1970 in seconds since 1601.
const EPOCH: i64 = 11_644_473_600;

/// A field for lcmd.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// Made of the names, so that it stays the same while those do.
    pub id: String,
    pub label: String,
    pub kind: FieldType,
    pub unit: Option<String>,
    /// The number of the plugin's field, and of its unit.
    pub index: i32,
    pub unit_index: i32,
    /// The text a plugin gives along with a number.
    is_display: bool,
}

/// The word for the manifest.
pub fn word(kind: FieldType) -> &'static str {
    match kind {
        FieldType::Text => "text",
        FieldType::Number => "number",
        FieldType::Size => "size",
        FieldType::Date => "date",
        FieldType::Duration => "duration",
        FieldType::Bool => "bool",
    }
}

/// The fields lcmd gets, and how many there was no room for.
pub fn fields(all: &[wdx::Field]) -> (Vec<Field>, usize) {
    let mut found = Vec::new();
    let mut ids = BTreeSet::new();
    let (mut bytes, mut left_out) = (0, 0);
    for (index, field) in all.iter().enumerate() {
        let Ok(index) = i32::try_from(index) else {
            break;
        };
        for (name, mut new) in of(field, index) {
            new.id = unique(&id(&name), &mut ids);
            bytes += new.id.len() + new.label.len() + new.unit.as_ref().map_or(0, String::len);
            if found.len() < MAX_FIELDS && bytes <= MAX_NAMES {
                found.push(new);
            } else {
                left_out += 1;
            }
        }
    }
    (found, left_out)
}

/// The fields one field of the plugin becomes, with the names for their ids.
fn of(field: &wdx::Field, index: i32) -> Vec<(String, Field)> {
    let name = clean(&field.name);
    let kind = match field.kind {
        kind::FT_NUMERIC_32 | kind::FT_NUMERIC_64 | kind::FT_NUMERIC_FLOATING => FieldType::Number,
        kind::FT_DATE | kind::FT_DATE_TIME => FieldType::Date,
        kind::FT_BOOLEAN => FieldType::Bool,
        // lcmd has no type for a time of day.
        kind::FT_TIME | kind::FT_MULTIPLE_CHOICE | kind::FT_STRING | kind::FT_STRING_WIDE => {
            FieldType::Text
        }
        // The full text and comparing are for functions lcmd does not have.
        _ => return Vec::new(),
    };
    if name.is_empty() || field.search_only {
        return Vec::new();
    }
    let new = |label: String, kind, unit_index| Field {
        id: String::new(),
        label: cut(&label, MAX_LABEL),
        kind,
        unit: None,
        index,
        unit_index,
        is_display: false,
    };
    let is_number = kind == FieldType::Number;
    let has_units = is_number || matches!(field.kind, kind::FT_STRING | kind::FT_STRING_WIDE);
    let units: Vec<String> = match &field.units {
        units if has_units => clean(units)
            .split('|')
            .map(|unit| unit.trim().to_owned())
            .collect(),
        // Here they are the choices, or have no meaning.
        _ => Vec::new(),
    };
    let bytes = units
        .iter()
        .position(|unit| is_number && unit.eq_ignore_ascii_case("bytes"));
    if let Some(unit) = bytes {
        // lcmd shows sizes in every unit itself.
        let unit = i32::try_from(unit).unwrap_or(0);
        return vec![(name.clone(), new(name, FieldType::Size, unit))];
    }
    let named: Vec<(i32, &String)> = (0..)
        .zip(&units)
        .filter(|(_, unit)| !unit.is_empty())
        .collect();
    let with_unit = |field: Field, unit: &str| Field {
        unit: is_number.then(|| cut(unit, MAX_UNIT)),
        ..field
    };
    let mut fields = match &named[..] {
        [] => vec![(name.clone(), new(name.clone(), kind, 0))],
        several if (2..=MAX_UNITS).contains(&several.len()) => several
            .iter()
            .map(|(place, unit)| {
                let room = MAX_LABEL.saturating_sub(unit.chars().count() + 3).max(1);
                let label = format!("{} ({unit})", cut(&name, room));
                let field = with_unit(new(label, kind, *place), unit);
                (format!("{name} {unit}"), field)
            })
            .collect(),
        [(place, unit), ..] => {
            vec![(
                name.clone(),
                with_unit(new(name.clone(), kind, *place), unit),
            )]
        }
    };
    if field.kind == kind::FT_NUMERIC_FLOATING {
        let label = format!("{} (text)", cut(&name, MAX_LABEL - 7));
        let mut display = new(
            label,
            FieldType::Text,
            named.first().map_or(0, |unit| unit.0),
        );
        display.is_display = true;
        fields.push((format!("{name} text"), display));
    }
    fields
}

/// `text` without control characters and spaces around it.
fn clean(text: &Text) -> String {
    let text = text.to_lossy();
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    text.trim().to_owned()
}

fn cut(text: &str, length: usize) -> String {
    let text: String = text.chars().take(length).collect();
    text.trim_end().to_owned()
}

/// An id for `name`. A name with characters an id cannot have, or a long one, gets a number
/// made of all of it.
fn id(name: &str) -> String {
    const LONGEST: usize = 48;
    let mut id = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            id.push(c);
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    let is_plain = |c: char| c.is_ascii_alphanumeric() || " -_".contains(c);
    let is_whole = id.len() <= LONGEST && name.chars().all(is_plain);
    id.truncate(LONGEST);
    id.truncate(id.trim_end_matches('-').len());
    if !is_whole || id.is_empty() {
        if !id.is_empty() {
            id.push('-');
        }
        // Writing to a string does not fail.
        let _ = write!(id, "{:08x}", hash(name));
    }
    id
}

/// `id`, or with a number when it is taken.
fn unique(id: &str, taken: &mut BTreeSet<String>) -> String {
    let mut found = id.to_owned();
    let mut number = 1;
    while !taken.insert(found.clone()) {
        number += 1;
        found = format!("{id}-{number}");
    }
    found
}

impl Field {
    /// A value of the plugin as lcmd wants it for this field. The plugin may return another
    /// type than it has said; what then makes no sense is no value.
    pub fn value(&self, value: &Value) -> Option<Json> {
        if self.is_display {
            return match value {
                Value::Float(_, Some(shown)) => text(shown),
                _ => None,
            };
        }
        match self.kind {
            FieldType::Text => match value {
                Value::Text(value) | Value::Float(_, Some(value)) => text(value),
                Value::Integer(number) => Some(json!(number.to_string())),
                Value::Float(number, None) => number.is_finite().then(|| json!(number.to_string())),
                Value::Time([hour, minute, second]) => {
                    let is_time = *hour < 24 && *minute < 60 && *second < 60;
                    is_time.then(|| json!(format!("{hour:02}:{minute:02}:{second:02}")))
                }
                Value::Date([year, month, day]) => {
                    let is_date = (1..=12).contains(month) && (1..=31).contains(day);
                    is_date.then(|| json!(format!("{year:04}-{month:02}-{day:02}")))
                }
                Value::Bool(_) | Value::DateTime(_) => None,
            },
            FieldType::Number => match value {
                Value::Integer(number) => Some(json!(number)),
                Value::Float(number, _) => number.is_finite().then(|| json!(number)),
                _ => None,
            },
            FieldType::Size => match value {
                Value::Integer(size) => u64::try_from(*size).ok().map(|size| json!(size)),
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // checked
                #[allow(clippy::cast_precision_loss)] // only a limit
                Value::Float(size, _) => (0.0..i64::MAX as f64)
                    .contains(size)
                    .then(|| json!(*size as u64)),
                _ => None,
            },
            FieldType::Date => match value {
                Value::Date(date) => local_time(*date, [0; 3]).map(|seconds| json!(seconds)),
                Value::DateTime(time) => date_time(*time),
                _ => None,
            },
            FieldType::Bool => match value {
                Value::Bool(is_true) => Some(json!(is_true)),
                Value::Integer(number) => Some(json!(*number != 0)),
                _ => None,
            },
            FieldType::Duration => None,
        }
    }
}

/// Seconds since 1970, from a `FILETIME`; 0 is no time.
fn date_time(time: u64) -> Option<Json> {
    let time = i64::try_from(time).ok().filter(|time| *time > 0)?;
    #[allow(clippy::cast_precision_loss)] // of what is less than a second
    let part = (time % 10_000_000) as f64 / 1e7;
    #[allow(clippy::cast_precision_loss)] // too small for that
    let seconds = (time / 10_000_000 - EPOCH) as f64;
    Some(json!(seconds + part))
}

/// A text of one line, a little longer than lcmd shows at most.
fn text(text: &Text) -> Option<Json> {
    let text = text.to_lossy();
    let text: String = text
        .chars()
        .take(MAX_TEXT + 1)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    (!text.trim().is_empty()).then(|| json!(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin_field(name: &str, units: &str, kind: i32) -> wdx::Field {
        wdx::Field {
            name: Text::Unicode(name.into()),
            units: Text::Unicode(units.into()),
            kind,
            search_only: false,
        }
    }

    /// `id: label, type, unit [index.unit]` of each field.
    fn shown(all: &[wdx::Field]) -> Vec<String> {
        let show = |field: &Field| {
            let unit = field.unit.as_deref().unwrap_or("-");
            format!(
                "{}: {}, {}, {unit} [{}.{}]",
                field.id,
                field.label,
                word(field.kind),
                field.index,
                field.unit_index
            )
        };
        fields(all).0.iter().map(show).collect()
    }

    #[test]
    fn types_and_units_become_fields() {
        let many = "a|b|c|d|e|f|g|h|i";
        let all = [
            plugin_field("Tracks", "", kind::FT_NUMERIC_32),
            plugin_field("Bit rate", "kbit/s", kind::FT_NUMERIC_64),
            plugin_field("Length", "s|min", kind::FT_NUMERIC_32),
            plugin_field("Weight", "kbytes|Bytes|mbytes", kind::FT_NUMERIC_64),
            plugin_field("Many", many, kind::FT_NUMERIC_32),
            plugin_field("Gain", "dB", kind::FT_NUMERIC_FLOATING),
            plugin_field("Day", "", kind::FT_DATE),
            plugin_field("Hour", "", kind::FT_TIME),
            plugin_field("Taken", "", kind::FT_DATE_TIME),
            plugin_field("Is it", "", kind::FT_BOOLEAN),
            plugin_field("Kind", "one|two", kind::FT_MULTIPLE_CHOICE),
            plugin_field("Name", "short|long", kind::FT_STRING),
            plugin_field("Wide", "", kind::FT_STRING_WIDE),
            plugin_field("Text", "", 9),
            plugin_field("Text", "", 12),
            plugin_field("Compare", "", 100),
            plugin_field("Unknown", "", -7),
            plugin_field(" ", "", kind::FT_STRING),
        ];
        assert_eq!(
            shown(&all),
            [
                "tracks: Tracks, number, - [0.0]",
                "bit-rate: Bit rate, number, kbit/s [1.0]",
                "length-s: Length (s), number, s [2.0]",
                "length-min: Length (min), number, min [2.1]",
                "weight: Weight, size, - [3.1]",
                "many: Many, number, a [4.0]",
                "gain: Gain, number, dB [5.0]",
                "gain-text: Gain (text), text, - [5.0]",
                "day: Day, date, - [6.0]",
                "hour: Hour, text, - [7.0]",
                "taken: Taken, date, - [8.0]",
                "is-it: Is it, bool, - [9.0]",
                "kind: Kind, text, - [10.0]",
                "name-short: Name (short), text, - [11.0]",
                "name-long: Name (long), text, - [11.1]",
                "wide: Wide, text, - [12.0]",
            ]
        );
        let mut search = plugin_field("a", "", kind::FT_STRING);
        search.search_only = true;
        assert_eq!(fields(&[search]), (Vec::new(), 0));
    }

    #[test]
    fn ids_are_unique_and_valid_whatever_the_names_are() {
        use lcmd_plugin::protocol::metadata::is_key_part;
        let long = "x".repeat(4000);
        let names = [
            "a b", "a-b", "A B", "a/b", "Żółw", "żółw", "日本", "...", "a\u{7}b", &long, "--",
            "a b-2",
        ];
        let mut all: Vec<_> = names
            .iter()
            .map(|name| plugin_field(name, "", kind::FT_STRING))
            .collect();
        all.push(plugin_field(&long, &format!("{long}|{long}"), 3));
        all.push(wdx::Field {
            name: Text::Bytes(b"a\xff".to_vec()),
            ..all[0].clone()
        });
        let (found, left_out) = fields(&all);
        assert_eq!((found.len(), left_out), (names.len() + 4, 0));
        let ids: BTreeSet<&str> = found.iter().map(|field| field.id.as_str()).collect();
        assert_eq!(ids.len(), found.len());
        for field in &found {
            assert!(is_key_part(&field.id, 64), "{}", field.id);
            assert!((1..=100).contains(&field.label.chars().count()));
            let unit = field.unit.as_deref();
            assert!(unit.is_none_or(|unit| (1..=20).contains(&unit.chars().count())));
        }
        assert_eq!((&*found[0].id, &*found[1].id), ("a-b", "a-b-2"));
        assert_eq!(fields(&all).0, found);
    }

    #[test]
    fn too_many_fields_are_left_out() {
        let all = |length: usize| -> Vec<_> {
            (0..300)
                .map(|n| plugin_field(&format!("{n}{}", "ż".repeat(length)), "", kind::FT_STRING))
                .collect()
        };
        let (found, left_out) = fields(&all(0));
        assert_eq!((found.len(), left_out), (MAX_FIELDS, 100));
        let (found, left_out) = fields(&all(100));
        assert!(found.len() < MAX_FIELDS && found.len() + left_out == 300);
    }

    #[test]
    fn values_get_the_form_lcmd_wants() {
        let of = |kind, unit: &str| fields(&[plugin_field("a", unit, kind)]).0;
        let value = |kind, value: Value| of(kind, "")[0].value(&value);
        let string = |text: &str| Value::Text(Text::Unicode(text.into()));
        for (kind, given, expected) in [
            (1, Value::Integer(-5), json!(-5)),
            (2, Value::Integer(i64::MAX), json!(i64::MAX)),
            (3, Value::Float(1.5, None), json!(1.5)),
            (3, Value::Integer(2), json!(2)),
            (6, Value::Bool(true), json!(true)),
            (6, Value::Integer(0), json!(false)),
            (5, Value::Time([7, 5, 9]), json!("07:05:09")),
            (8, Value::Date([812, 5, 9]), json!("0812-05-09")),
            (8, string("a\tb\nc"), json!("a b c")),
            (8, Value::Integer(7), json!("7")),
            (
                8,
                Value::Text(Text::Bytes(b"a\xff".to_vec())),
                json!("a\u{fffd}"),
            ),
            // 1970, half a second later, and long before.
            (10, Value::DateTime(116_444_736_000_000_000), json!(0.0)),
            (10, Value::DateTime(116_444_736_005_000_000), json!(0.5)),
            (10, Value::DateTime(10_000_000), json!(-11_644_473_599.0)),
        ] {
            assert_eq!(value(kind, given.clone()), Some(expected), "{given:?}");
        }
        for (kind, given) in [
            (1, string("no value")),
            (3, Value::Float(f64::NAN, None)),
            (3, Value::Float(f64::INFINITY, None)),
            (4, Value::Date([2026, 2, 31])),
            (4, Value::Date([0, 0, 0])),
            (4, Value::Integer(5)),
            (5, Value::Time([24, 0, 0])),
            (6, string("yes")),
            (8, string("")),
            (8, string("  ")),
            (8, Value::Date([2026, 13, 1])),
            (10, Value::DateTime(0)),
            (10, Value::DateTime(u64::MAX)),
        ] {
            assert_eq!(value(kind, given.clone()), None, "{given:?}");
        }
        let size = |value: Value| of(2, "bytes")[0].value(&value);
        assert_eq!(size(Value::Integer(5)), Some(json!(5)));
        assert_eq!(size(Value::Float(5.5, None)), Some(json!(5)));
        for odd in [
            Value::Integer(-1),
            Value::Float(-1.0, None),
            Value::Float(1e300, None),
        ] {
            assert_eq!(size(odd), None);
        }
        let display = &of(3, "")[1];
        let shown = Some(Text::Unicode("1.50 dB".into()));
        assert_eq!(
            display.value(&Value::Float(1.5, shown)),
            Some(json!("1.50 dB"))
        );
        assert_eq!(display.value(&Value::Float(1.5, None)), None);
        let long = value(8, string(&"ż".repeat(5000))).unwrap();
        assert_eq!(long.as_str().unwrap().chars().count(), MAX_TEXT + 1);
    }

    #[test]
    fn a_date_begins_at_midnight_here() {
        let field = &fields(&[plugin_field("a", "", kind::FT_DATE)]).0[0];
        let day = field.value(&Value::Date([2026, 12, 24])).unwrap();
        // 2026-12-24 00:00 UTC, and no time zone is further away.
        assert!((day.as_i64().unwrap() - 1_798_070_400).abs() <= 14 * 3600);
    }
}
