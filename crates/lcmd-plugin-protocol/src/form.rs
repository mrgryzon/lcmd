//! Forms ("Forms" in `docs/PLUGIN_PROTOCOL.md`): the fields that a manifest
//! (`provides.fields` of a file system and `[settings]`) and the method `form`
//! describe, their rules, and what follows from the values of a form: which
//! fields are shown, which values are the defaults, whether the values fit, and
//! which of them are sent.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::manifest::{ManifestError, ensure, is_valid_id, is_valid_name, name_in};

/// The most fields of one form.
pub const MAX_FIELDS: usize = 32;
/// The most choices of a field of a manifest (also of `suggest`).
pub const MAX_CHOICES: usize = 64;
/// The most choices of a field of a [`method::FORM`](crate::message::method::FORM)
/// request (also of `suggest`).
pub const MAX_FORM_CHOICES: usize = 1000;
/// The most groups of one form.
pub const MAX_GROUPS: usize = 32;
/// The most entries of `default_when` of a field.
pub const MAX_CONDITIONS: usize = 64;
/// The longest `help` and error at a field, in characters.
pub const MAX_HELP: usize = 300;
/// The longest value of one line, in bytes.
pub const MAX_VALUE: usize = 4096;
/// The longest value of a field with `lines`, in bytes.
pub const MAX_LINES_VALUE: usize = 16 * 1024;
/// The fewest and the most `lines`.
pub const LINES: std::ops::RangeInclusive<u8> = 2..=20;
/// The longest values of the settings of one plugin together, in bytes of JSON.
pub const MAX_SETTINGS: usize = 64 * 1024;
/// The most `form` requests of one command.
pub const MAX_FORMS: u8 = 20;
/// The longest `ok` of a form, in characters.
pub const MAX_BUTTON: usize = 30;
/// The longest `text` of a form, in characters.
pub const MAX_FORM_TEXT: usize = 2000;
/// The feature of [`Hello::features`](crate::message::Hello::features) for all
/// of this.
pub const FEATURE: &str = "forms";
/// The member of the parameters of a request that holds the settings of the
/// plugin.
pub const SETTINGS: &str = "settings";

const MAX_LABELS: usize = 200;
const MAX_FORM_KEY: usize = 64;

/// A field of a form.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub key: String,
    pub label: String,
    pub labels: BTreeMap<String, String>,
    pub required: bool,
    pub kind: FieldKind,
    /// Text below the field.
    pub help: Option<String>,
    pub helps: BTreeMap<String, String>,
    /// The value belongs to this computer only.
    pub this_computer: bool,
    /// The field is shown only while this holds.
    pub show_if: Option<Condition>,
    /// The first that holds gives the default.
    pub default_when: Vec<DefaultWhen>,
    /// The id of a [`Group`].
    pub group: Option<String>,
}

/// What a field holds, and its value at first.
#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    Text {
        default: Option<String>,
        hint: TextHint,
    },
    Number {
        default: Option<i64>,
        min: i64,
        max: i64,
    },
    Choice {
        default: Option<String>,
        choices: Vec<Choice>,
    },
    /// Several of a list.
    Choices {
        default: Vec<String>,
        choices: Vec<Choice>,
    },
    Bool {
        default: bool,
    },
    /// Never among the settings.
    Secret,
}

/// What more is known of a text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TextHint {
    #[default]
    Plain,
    /// The path of a file, with a button that chooses one.
    File,
    /// The path of a folder.
    Folder,
    /// Several lines, in a box of this many.
    Lines(u8),
    /// `YYYY-MM-DD`.
    Date,
    /// Values offered while typing; other text is allowed.
    Suggest(Vec<String>),
}

/// One value of a [`FieldKind::Choice`] or [`FieldKind::Choices`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub value: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

impl Choice {
    /// The label in `language`, or the general one.
    pub fn label_in(&self, language: &str) -> &str {
        name_in(&self.labels, language).unwrap_or(&self.label)
    }
}

/// A group of fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    /// Folded at first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub advanced: bool,
}

impl Group {
    /// The label in `language`, or the general one.
    pub fn label_in(&self, language: &str) -> &str {
        name_in(&self.labels, language).unwrap_or(&self.label)
    }
}

/// Holds while the `choice` or `bool` field `field` above is shown and has one
/// of the values `is`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Condition {
    pub field: String,
    pub is: Vec<Value>,
}

/// A default that depends on another field, as [`Condition`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DefaultWhen {
    pub field: String,
    pub is: Vec<Value>,
    pub value: Value,
}

/// A field as a manifest or a message writes it, not checked yet.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldSpec {
    pub key: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<Choice>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub helps: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browse: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggest: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub this_computer: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_if: Option<Condition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_when: Vec<DefaultWhen>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// Fields and their groups: `[settings]`, or those of a `form` request.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Form {
    pub fields: Vec<Field>,
    pub groups: Vec<Group>,
}

/// [`Form`] as a manifest writes it.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct FormSpec {
    #[serde(default)]
    fields: Vec<FieldSpec>,
    #[serde(default)]
    groups: Vec<Group>,
}

/// Why values do not fit a form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingProblem {
    /// A required field is empty.
    Missing,
    /// A value of the wrong type or out of its range.
    Invalid,
}

/// Values of a form, by the `key` of the fields.
pub type Values = BTreeMap<String, Value>;

fn invalid<T>(key: &'static str, reason: &'static str) -> Result<T, ManifestError> {
    Err(ManifestError::Invalid { key, reason })
}

pub(crate) fn ensure_labels(
    label: &str,
    labels: &BTreeMap<String, String>,
) -> Result<(), ManifestError> {
    ensure(
        is_valid_name(label)
            && labels.len() <= MAX_LABELS
            && labels.values().all(|label| is_valid_name(label)),
        "label",
        "empty, too long, too many or with control characters",
    )
}

/// Characters that change how the text around them looks.
fn is_direction(c: char) -> bool {
    matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// Plain text of one line, of at most `max` characters.
pub(crate) fn is_plain_text(text: &str, max: usize) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= max
        && !text.chars().any(|c| c.is_control() || is_direction(c))
}

fn is_line(value: &str) -> bool {
    value.len() <= MAX_VALUE && !value.chars().any(char::is_control)
}

fn is_lines(value: &str) -> bool {
    value.len() <= MAX_LINES_VALUE
        && !value
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
}

/// Whether `text` is `YYYY-MM-DD` and names a day of the calendar.
pub fn is_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 10
        || bytes.iter().enumerate().any(|(index, byte)| match index {
            4 | 7 => *byte != b'-',
            _ => !byte.is_ascii_digit(),
        })
    {
        return false;
    }
    let number = |range: std::ops::Range<usize>| {
        bytes[range]
            .iter()
            .fold(0_u32, |all, byte| all * 10 + u32::from(byte - b'0'))
    };
    let (year, month, day) = (number(0..4), number(5..7), number(8..10));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year > 0 && (1..=days).contains(&day)
}

impl Field {
    /// The label in `language`, or the general one.
    pub fn label_in(&self, language: &str) -> &str {
        name_in(&self.labels, language).unwrap_or(&self.label)
    }

    /// The help in `language`, or the general one.
    pub fn help_in(&self, language: &str) -> Option<&str> {
        name_in(&self.helps, language).or(self.help.as_deref())
    }

    /// The value at first, without regard to `default_when`
    /// ([`default_value`]).
    pub fn default(&self) -> Option<Value> {
        match &self.kind {
            FieldKind::Text { default, .. } | FieldKind::Choice { default, .. } => {
                default.clone().map(Value::from)
            }
            FieldKind::Number { default, .. } => default.map(Value::from),
            FieldKind::Choices { default, .. } => {
                (!default.is_empty()).then(|| default.clone().into())
            }
            FieldKind::Bool { default } => Some((*default).into()),
            FieldKind::Secret => None,
        }
    }

    /// Whether `value` fits; never for a secret.
    pub fn accepts(&self, value: &Value) -> bool {
        match &self.kind {
            FieldKind::Text { hint, .. } => value.as_str().is_some_and(|text| match hint {
                TextHint::Lines(_) => is_lines(text),
                TextHint::Date => is_date(text),
                TextHint::Plain | TextHint::File | TextHint::Folder | TextHint::Suggest(_) => {
                    is_line(text)
                }
            }),
            FieldKind::Number { min, max, .. } => value
                .as_i64()
                .is_some_and(|number| (*min..=*max).contains(&number)),
            FieldKind::Choice { choices, .. } => value
                .as_str()
                .is_some_and(|value| choices.iter().any(|choice| choice.value == value)),
            FieldKind::Choices { choices, .. } => value.as_array().is_some_and(|values| {
                let mut seen = BTreeSet::new();
                values.iter().all(|value| {
                    value.as_str().is_some_and(|value| {
                        seen.insert(value) && choices.iter().any(|choice| choice.value == value)
                    })
                })
            }),
            FieldKind::Bool { .. } => value.is_boolean(),
            FieldKind::Secret => false,
        }
    }

    fn is_secret(&self) -> bool {
        self.kind == FieldKind::Secret
    }
}

/// The value of `field` in `given`, unless it is left empty: missing, `null` or
/// an empty text. An empty list is an answer: nothing chosen.
fn given_value<'a>(field: &Field, given: &'a Values) -> Option<&'a Value> {
    given
        .get(&field.key)
        .filter(|value| !value.is_null() && value.as_str() != Some(""))
}

/// What one field comes to for given values.
struct Resolved<'a> {
    field: &'a Field,
    shown: bool,
    default: Option<Value>,
    /// What conditions of later fields look at.
    value: Option<Value>,
}

/// Goes through the fields in their order; conditions only look back.
fn resolve<'a>(fields: &'a [Field], given: &Values) -> Vec<Resolved<'a>> {
    let mut resolved: Vec<Resolved<'a>> = Vec::with_capacity(fields.len());
    for field in fields {
        let holds = |name: &str, is: &[Value]| {
            resolved.iter().any(|other| {
                other.field.key == name
                    && other.shown
                    && other.value.as_ref().is_some_and(|value| is.contains(value))
            })
        };
        let shown = field
            .show_if
            .as_ref()
            .is_none_or(|condition| holds(&condition.field, &condition.is));
        let default = field
            .default_when
            .iter()
            .find(|when| holds(&when.field, &when.is))
            .map(|when| when.value.clone())
            .or_else(|| field.default());
        let value = given_value(field, given)
            .filter(|value| field.accepts(value))
            .cloned()
            .or_else(|| default.clone())
            .or_else(|| match &field.kind {
                // A list shows its first entry.
                FieldKind::Choice { choices, .. } => {
                    choices.first().map(|choice| choice.value.clone().into())
                }
                _ => None,
            });
        resolved.push(Resolved {
            field,
            shown,
            default,
            value,
        });
    }
    resolved
}

/// The keys of the fields that are shown for the values `given`.
pub fn shown<'a>(fields: &'a [Field], given: &Values) -> BTreeSet<&'a str> {
    resolve(fields, given)
        .into_iter()
        .filter(|item| item.shown)
        .map(|item| item.field.key.as_str())
        .collect()
}

/// The default of the field `key` when the other fields have the values `given`.
pub fn default_value(fields: &[Field], key: &str, given: &Values) -> Option<Value> {
    resolve(fields, given)
        .into_iter()
        .find(|item| item.field.key == key)
        .and_then(|item| item.default)
}

/// The settings to send for the values the user gave for a connection: checked,
/// with the defaults, without empty, hidden and unknown ones and without
/// secrets. Otherwise the first field that does not fit.
pub fn check_settings<'a>(
    fields: &'a [Field],
    given: &Values,
) -> Result<Values, (&'a Field, SettingProblem)> {
    let mut settings = Values::new();
    for item in resolve(fields, given) {
        let field = item.field;
        if !item.shown || field.is_secret() {
            continue;
        }
        let value = given_value(field, given).cloned().or(item.default);
        match value {
            Some(value) if !field.accepts(&value) => {
                return Err((field, SettingProblem::Invalid));
            }
            Some(value) if !(field.required && is_nothing(&value)) => {
                settings.insert(field.key.clone(), value);
            }
            _ if field.required => return Err((field, SettingProblem::Missing)),
            _ => {}
        }
    }
    Ok(settings)
}

/// An empty list of a required field.
fn is_nothing(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

/// The settings of a plugin to send: what was saved, or the default where
/// nothing was saved or what was saved does not fit any more. Hidden and unknown
/// ones and secrets are left out. `required` is not checked: the plugin says so
/// itself when it needs a value.
pub fn values_to_send(fields: &[Field], saved: &Values) -> Values {
    resolve(fields, saved)
        .into_iter()
        .filter(|item| item.shown && !item.field.is_secret())
        .filter_map(|item| {
            let value = given_value(item.field, saved)
                .filter(|value| item.field.accepts(value))
                .cloned()
                .or(item.default)?;
            Some((item.field.key.clone(), value))
        })
        .collect()
}

/// The answers of a form the user filled in, ready for the plugin: checked,
/// with secrets, without hidden, unknown and empty ones. No default is filled in:
/// what the user cleared stays empty. A `bool` is always there.
pub fn check_answers<'a>(
    fields: &'a [Field],
    given: &Values,
) -> Result<Values, (&'a Field, SettingProblem)> {
    let mut answers = Values::new();
    for item in resolve(fields, given) {
        let field = item.field;
        if !item.shown {
            continue;
        }
        let value = match given_value(field, given) {
            Some(value) => {
                let fits = if field.is_secret() {
                    value.as_str().is_some_and(is_line)
                } else {
                    field.accepts(value)
                };
                if !fits {
                    return Err((field, SettingProblem::Invalid));
                }
                Some(value.clone())
            }
            None => matches!(field.kind, FieldKind::Bool { .. }).then_some(Value::Bool(false)),
        };
        match value {
            Some(value) if !(field.required && is_nothing(&value)) => {
                answers.insert(field.key.clone(), value);
            }
            _ if field.required => return Err((field, SettingProblem::Missing)),
            _ => {}
        }
    }
    Ok(answers)
}

impl Form {
    /// Checks fields and groups; `max_choices` is [`MAX_CHOICES`] or
    /// [`MAX_FORM_CHOICES`].
    pub fn check(
        fields: Vec<FieldSpec>,
        groups: Vec<Group>,
        max_choices: usize,
    ) -> Result<Self, ManifestError> {
        ensure(groups.len() <= MAX_GROUPS, "groups", "too many")?;
        let mut ids = BTreeSet::new();
        for group in &groups {
            ensure(is_valid_id(&group.id), "id", "not a valid id of a group")?;
            ensure(
                ids.insert(group.id.as_str()),
                "id",
                "a group is there twice",
            )?;
            ensure_labels(&group.label, &group.labels)?;
        }
        ensure(fields.len() <= MAX_FIELDS, "fields", "too many")?;
        let mut checked: Vec<Field> = Vec::with_capacity(fields.len());
        for spec in fields {
            let field = spec.check(&checked, max_choices)?;
            ensure(
                checked.iter().all(|other| other.key != field.key),
                "key",
                "used twice",
            )?;
            ensure(
                field
                    .group
                    .as_deref()
                    .is_none_or(|group| ids.contains(group)),
                "group",
                "names no group of \"groups\"",
            )?;
            checked.push(field);
        }
        Ok(Self {
            fields: checked,
            groups,
        })
    }
}

impl FormSpec {
    pub(crate) fn check(self) -> Result<Form, ManifestError> {
        Form::check(self.fields, self.groups, MAX_CHOICES)
    }
}

/// Checks a condition against the fields `above`.
fn check_condition(
    above: &[Field],
    key: &'static str,
    field: &str,
    is: &[Value],
) -> Result<(), ManifestError> {
    let Some(other) = above.iter().find(|other| other.key == field) else {
        return invalid(key, "\"field\" names no field above this one");
    };
    ensure(
        matches!(
            other.kind,
            FieldKind::Choice { .. } | FieldKind::Bool { .. }
        ),
        key,
        "\"field\" is not a \"choice\" or \"bool\"",
    )?;
    ensure(
        !is.is_empty()
            && is.len() <= MAX_FORM_CHOICES
            && is.iter().all(|value| other.accepts(value)),
        key,
        "\"is\" is empty or has a value that the other field cannot have",
    )
}

impl FieldSpec {
    fn check(self, above: &[Field], max_choices: usize) -> Result<Field, ManifestError> {
        ensure(is_valid_id(&self.key), "key", "not a valid name of a field")?;
        ensure_labels(&self.label, &self.labels)?;
        ensure(
            self.help
                .iter()
                .chain(self.helps.values())
                .all(|help| is_plain_text(help, MAX_HELP))
                && self.helps.len() <= MAX_LABELS
                && (self.help.is_some() || self.helps.is_empty()),
            "help",
            "empty, too long, with control characters, or only translations",
        )?;
        let kind = self.kind(max_choices)?;
        let this_computer = match self.this_computer {
            Some(_) if kind == FieldKind::Secret => {
                return invalid("this_computer", "not for a \"secret\"");
            }
            Some(set) => set,
            None => self.known_browse().is_some(),
        };
        if let Some(condition) = &self.show_if {
            check_condition(above, "show_if", &condition.field, &condition.is)?;
        }
        ensure(
            self.default_when.len() <= MAX_CONDITIONS,
            "default_when",
            "too many",
        )?;
        ensure(
            self.default_when.is_empty() || kind != FieldKind::Secret,
            "default_when",
            "not allowed for a \"secret\"",
        )?;
        let field = Field {
            key: self.key,
            label: self.label,
            labels: self.labels,
            required: self.required,
            kind,
            help: self.help,
            helps: self.helps,
            this_computer,
            show_if: self.show_if,
            default_when: self.default_when,
            group: self.group,
        };
        ensure(
            field.default().is_none_or(|value| field.accepts(&value)),
            "default",
            BAD_DEFAULT,
        )?;
        for when in &field.default_when {
            check_condition(above, "default_when", &when.field, &when.is)?;
            ensure(
                field.accepts(&when.value),
                "default_when",
                "\"value\" does not fit the field",
            )?;
        }
        Ok(field)
    }

    /// The kind with its hints.
    fn kind(&self, max_choices: usize) -> Result<FieldKind, ManifestError> {
        let kind = self.kind.as_str();
        ensure(
            ["text", "number", "choice", "choices", "bool", "secret"].contains(&kind),
            "type",
            "not \"text\", \"number\", \"choice\", \"choices\", \"bool\" or \"secret\"",
        )?;
        ensure(
            kind == "number" || (self.min.is_none() && self.max.is_none()),
            "min",
            "only for a \"number\"",
        )?;
        let listed = kind == "choice" || kind == "choices";
        ensure(
            listed == self.choices.is_some(),
            "choices",
            "required for a \"choice\" and \"choices\", and only there",
        )?;
        if kind != "text" {
            self.check_no_hints()?;
        }
        let choices = self.choices.clone().unwrap_or_default();
        if listed {
            let mut values = BTreeSet::new();
            ensure(
                (1..=max_choices).contains(&choices.len())
                    && choices.iter().all(|choice| {
                        !choice.value.is_empty()
                            && is_line(&choice.value)
                            && values.insert(&choice.value)
                    }),
                "choices",
                "none, too many, or one without a \"value\" of its own",
            )?;
            for choice in &choices {
                ensure_labels(&choice.label, &choice.labels)?;
            }
        }
        let text = || match &self.default {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => invalid("default", BAD_DEFAULT),
        };
        Ok(match kind {
            "text" => FieldKind::Text {
                default: text()?,
                hint: self.hint(max_choices)?,
            },
            "number" => {
                let (min, max) = (self.min.unwrap_or(i64::MIN), self.max.unwrap_or(i64::MAX));
                ensure(min <= max, "min", "more than \"max\"")?;
                let default = match &self.default {
                    None => None,
                    Some(value) => match value.as_i64() {
                        Some(number) => Some(number),
                        None => return invalid("default", BAD_DEFAULT),
                    },
                };
                FieldKind::Number { default, min, max }
            }
            "choice" => FieldKind::Choice {
                default: text()?,
                choices,
            },
            "choices" => {
                let default = match &self.default {
                    None => Vec::new(),
                    Some(Value::Array(values)) => values
                        .iter()
                        .map(|value| value.as_str().map(str::to_owned))
                        .collect::<Option<_>>()
                        .ok_or(ManifestError::Invalid {
                            key: "default",
                            reason: BAD_DEFAULT,
                        })?,
                    Some(_) => return invalid("default", BAD_DEFAULT),
                };
                FieldKind::Choices { default, choices }
            }
            "bool" => FieldKind::Bool {
                default: match &self.default {
                    None => false,
                    Some(Value::Bool(value)) => *value,
                    Some(_) => return invalid("default", BAD_DEFAULT),
                },
            },
            // "secret": the others were refused above.
            _ => {
                ensure(
                    self.default.is_none(),
                    "default",
                    "not allowed for a \"secret\"",
                )?;
                FieldKind::Secret
            }
        })
    }

    /// What only a `text` may have.
    fn check_no_hints(&self) -> Result<(), ManifestError> {
        let reason = "only for a \"text\"";
        ensure(self.known_browse().is_none(), "browse", reason)?;
        ensure(self.lines.is_none(), "lines", reason)?;
        ensure(self.known_format().is_none(), "format", reason)?;
        ensure(self.suggest.is_none(), "suggest", reason)
    }

    /// The hint `browse` names; a value this version does not know is as if the
    /// key were not there, so that later versions may add some.
    fn known_browse(&self) -> Option<TextHint> {
        match self.browse.as_deref()? {
            "file" => Some(TextHint::File),
            "folder" => Some(TextHint::Folder),
            _ => None,
        }
    }

    /// As [`FieldSpec::known_browse`], for `format`.
    fn known_format(&self) -> Option<TextHint> {
        (self.format.as_deref()? == "date").then_some(TextHint::Date)
    }

    fn hint(&self, max_choices: usize) -> Result<TextHint, ManifestError> {
        let (browse, format) = (self.known_browse(), self.known_format());
        let hints = [
            browse.is_some(),
            self.lines.is_some(),
            format.is_some(),
            self.suggest.is_some(),
        ];
        ensure(
            hints.into_iter().filter(|set| *set).count() <= 1,
            "type",
            "only one of \"browse\", \"lines\", \"format\" and \"suggest\"",
        )?;
        if let Some(hint) = browse.or(format) {
            return Ok(hint);
        }
        if let Some(lines) = self.lines {
            return match u8::try_from(lines) {
                Ok(lines) if LINES.contains(&lines) => Ok(TextHint::Lines(lines)),
                _ => invalid("lines", "not from 2 to 20"),
            };
        }
        if let Some(suggest) = &self.suggest {
            ensure(
                (1..=max_choices).contains(&suggest.len())
                    && suggest.iter().all(|text| !text.is_empty() && is_line(text)),
                "suggest",
                "none, too many, or one is not a line of text",
            )?;
            return Ok(TextHint::Suggest(suggest.clone()));
        }
        Ok(TextHint::Plain)
    }
}

const BAD_DEFAULT: &str = "does not fit the field";

/// Parameters of `form`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FormParams {
    /// Names the form among those of the command; its last answers are kept by
    /// it.
    pub key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// The button that accepts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<String>,
    pub fields: Vec<FieldSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<Group>,
    /// What the fields hold at first, instead of the last answers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: Values,
    /// What is wrong with fields, by their `key`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub errors: BTreeMap<String, String>,
}

/// Without the values: they may hold a password.
impl fmt::Debug for FormParams {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&str> = self.fields.iter().map(|field| field.key.as_str()).collect();
        formatter
            .debug_struct("FormParams")
            .field("key", &self.key)
            .field("fields", &keys)
            .finish_non_exhaustive()
    }
}

/// A checked `form` request.
#[derive(Clone, PartialEq)]
pub struct FormRequest {
    pub key: String,
    pub text: String,
    pub ok: Option<String>,
    pub form: Form,
    /// Only of fields of the form, and only values that fit.
    pub values: Values,
    /// Only of fields of the form.
    pub errors: BTreeMap<String, String>,
}

/// Without the values of secret fields.
impl fmt::Debug for FormRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let values: Values = self
            .values
            .iter()
            .map(|(key, value)| {
                let secret = self
                    .form
                    .fields
                    .iter()
                    .any(|field| field.key == *key && field.is_secret());
                let value = if secret {
                    "<redacted>".into()
                } else {
                    value.clone()
                };
                (key.clone(), value)
            })
            .collect();
        formatter
            .debug_struct("FormRequest")
            .field("key", &self.key)
            .field("text", &self.text)
            .field("ok", &self.ok)
            .field("form", &self.form)
            .field("values", &values)
            .field("errors", &self.errors)
            .finish()
    }
}

impl FormParams {
    /// Checks the request; its texts must be cleaned already.
    pub fn check(self) -> Result<FormRequest, ManifestError> {
        ensure(
            is_valid_id(&self.key) && self.key.len() <= MAX_FORM_KEY,
            "key",
            "not a valid key of a form",
        )?;
        ensure(
            self.text.chars().count() <= MAX_FORM_TEXT,
            "text",
            "too long",
        )?;
        ensure(
            self.ok
                .as_deref()
                .is_none_or(|ok| is_plain_text(ok, MAX_BUTTON)),
            "ok",
            "empty, too long or with control characters",
        )?;
        ensure(!self.fields.is_empty(), "fields", "none")?;
        let form = Form::check(self.fields, self.groups, MAX_FORM_CHOICES)?;
        ensure(
            self.errors
                .values()
                .all(|error| is_plain_text(error, MAX_HELP)),
            "errors",
            "empty, too long or with control characters",
        )?;
        let field = |key: &str| form.fields.iter().find(|field| field.key == key);
        let values = self
            .values
            .into_iter()
            .filter(|(key, value)| {
                field(key).is_some_and(|field| {
                    if field.is_secret() {
                        value.as_str().is_some_and(is_line)
                    } else {
                        field.accepts(value)
                    }
                })
            })
            .collect();
        let errors = self
            .errors
            .into_iter()
            .filter(|(key, _)| field(key).is_some())
            .collect();
        Ok(FormRequest {
            key: self.key,
            text: self.text,
            ok: self.ok,
            form,
            values,
            errors,
        })
    }
}

/// Result of `form`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FormReply {
    pub values: Values,
}

impl fmt::Debug for FormReply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FormReply(<redacted>)")
    }
}

#[cfg(test)]
mod tests;
