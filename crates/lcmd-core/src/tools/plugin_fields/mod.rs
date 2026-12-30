//! The fields that metadata plugins give files (`kind = "metadata"`,
//! `docs/PLUGIN_PROTOCOL.md`), as properties named
//! `plugin.<plugin>.<provider>.<field>`.
//!
//! A [`FieldStore`] knows the providers that are on (from their manifests,
//! without starting anything) and keeps the values read so far; asking it
//! never blocks on a plugin. [`FieldReader`] reads what is missing on threads
//! of its own. Scripts and custom columns take values from the store
//! ([`crate::script::ScriptEngine::with_values`]).
//!
//! Only local files are read, like the built-in properties read from file
//! contents.
//!
//! The fields of e-mail messages ([`messages`]) are built in and go the same way.

pub mod messages;
mod reader;
pub(crate) use reader::open_regular;

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::i18n::gettext;
use crate::n_;
use crate::plugins::protocol::metadata::{MAX_TEXT, MetadataType};
use crate::vfs::archive::plugin::MimeGuess;
use crate::{Entry, EntryKind, Location, PropertyDescriptor, PropertyType};

pub use crate::plugins::protocol::metadata::FieldType;
pub use reader::{FieldReader, FieldRequest};

/// What the keys of plugin fields start with.
pub const KEY_PREFIX: &str = "plugin.";

/// The most files whose values are kept.
pub const MAX_FILES: usize = 100_000;
/// About the most memory the kept values take.
const MAX_BYTES: usize = 64 * 1024 * 1024;
/// The latest date a plugin may give (the year 9999), either side of 1970.
const MAX_DATE: f64 = 253_402_300_799.0;
const MAX_DURATION: f64 = 1e12;

/// The key `plugin.<plugin>.<provider>.<field>` taken apart. The ids of
/// providers and fields have no dots, that of the plugin may.
#[must_use]
pub fn split_key(key: &str) -> Option<(&str, &str, &str)> {
    let mut parts = key.strip_prefix(KEY_PREFIX)?.rsplitn(3, '.');
    let field = parts.next()?;
    let provider = parts.next()?;
    let plugin = parts.next()?;
    (!field.is_empty() && !provider.is_empty() && !plugin.is_empty())
        .then_some((plugin, provider, field))
}

/// The keys of fields read from files (of plugins and of messages) that `source`
/// (a template, mask or script) names in a string literal, each once.
#[must_use]
pub fn keys_in(source: &str) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for quoted in source.split('"').skip(1) {
        if is_field_key(quoted) && !keys.iter().any(|key| key == quoted) {
            keys.push(quoted.to_owned());
        }
    }
    keys
}

/// Whether `key` names a field that is read from a file by a [`FieldReader`]:
/// one of a plugin or of e-mail messages.
#[must_use]
pub fn is_field_key(key: &str) -> bool {
    split_key(key).is_some() || messages::is_message_key(key)
}

/// The value of a field of a file.
#[derive(Clone, Debug, PartialEq)]
pub enum FieldValue {
    Text(Arc<str>),
    Number(f64),
    Size(u64),
    Date(SystemTime),
    Duration(Duration),
    Bool(bool),
}

impl FieldValue {
    /// What a plugin sent for a field of type `kind`, checked; `None` when it
    /// is not of that type or out of range.
    #[must_use]
    pub fn from_json(kind: FieldType, value: &Value) -> Option<Self> {
        match kind {
            FieldType::Text => clean_text(value.as_str()?).map(Self::Text),
            FieldType::Number => value.as_f64().filter(|n| n.is_finite()).map(Self::Number),
            FieldType::Size => value.as_u64().map(Self::Size),
            FieldType::Date => {
                let seconds = value.as_f64().filter(|s| s.abs() <= MAX_DATE)?;
                let distance = Duration::try_from_secs_f64(seconds.abs()).ok()?;
                if seconds < 0.0 {
                    UNIX_EPOCH.checked_sub(distance)
                } else {
                    UNIX_EPOCH.checked_add(distance)
                }
                .map(Self::Date)
            }
            FieldType::Duration => {
                let seconds = value
                    .as_f64()
                    .filter(|s| (0.0..=MAX_DURATION).contains(s))?;
                Duration::try_from_secs_f64(seconds)
                    .ok()
                    .map(Self::Duration)
            }
            FieldType::Bool => value.as_bool().map(Self::Bool),
        }
    }

    /// The text of a column cell or a row in Properties. A number gets `unit`;
    /// sizes and dates are written by the caller.
    #[must_use]
    pub fn display(
        &self,
        unit: Option<&str>,
        format_size: impl Fn(u64) -> String,
        format_date: impl Fn(SystemTime) -> String,
    ) -> String {
        match self {
            Self::Text(text) => text.to_string(),
            Self::Number(number) => {
                let number = lcmd_vfs::units::localize_decimal(format_number(*number));
                match unit {
                    Some(unit) => format!("{number} {unit}"),
                    None => number,
                }
            }
            Self::Size(bytes) => format_size(*bytes),
            Self::Date(time) => format_date(*time),
            Self::Duration(duration) => crate::metadata::format_duration(*duration),
            Self::Bool(value) => gettext(if *value { n_!("yes") } else { n_!("no") }),
        }
    }

    fn weight(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            _ => 0,
        }
    }
}

fn format_number(number: f64) -> String {
    let text = format!("{number:.4}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// Without control characters, at most [`MAX_TEXT`] characters; `None` when
/// nothing is left.
fn clean_text(text: &str) -> Option<Arc<str>> {
    clean_text_to(text, MAX_TEXT)
}

/// The same with another limit.
pub(crate) fn clean_text_to(text: &str, max: usize) -> Option<Arc<str>> {
    let mut out = String::new();
    for (count, c) in text.trim().chars().enumerate() {
        if count == max {
            out.push('…');
            break;
        }
        // Also the characters that turn the direction of text around.
        let bad = c.is_control()
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}');
        out.push(if bad { ' ' } else { c });
    }
    (!out.trim().is_empty()).then(|| out.into())
}

/// A table `kind = "metadata"` of a plugin that is on.
#[derive(Clone, Debug)]
pub struct Provider {
    /// The id of the plugin.
    pub plugin: String,
    /// Its name, safe to show.
    pub plugin_name: String,
    /// The name of the table in the language of lcmd.
    pub name: String,
    /// The language for the labels of the fields.
    pub language: String,
    pub table: MetadataType,
}

impl Provider {
    /// The key of the field `id`.
    #[must_use]
    pub fn key(&self, id: &str) -> String {
        format!("{KEY_PREFIX}{}.{}.{id}", self.plugin, self.table.id)
    }

    pub(crate) fn id(&self) -> String {
        format!("{}.{}", self.plugin, self.table.id)
    }
}

/// What is known about one field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldInfo {
    pub key: String,
    pub plugin_name: String,
    pub provider_name: String,
    pub label: String,
    pub kind: FieldType,
    pub unit: Option<String>,
}

/// What a file's values were read from: a file with another size or
/// modification time is read again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FileKey {
    location: Location,
    size: Option<u64>,
    modified: Option<SystemTime>,
}

impl FileKey {
    pub(crate) fn of(entry: &Entry) -> Self {
        Self {
            location: entry.location.clone(),
            size: entry.size,
            modified: entry.modified,
        }
    }
}

/// What a provider said about a file.
#[derive(Debug, Default)]
struct Record {
    /// `None`: asked, and there is no value.
    values: HashMap<String, Option<FieldValue>>,
    error: Option<Arc<str>>,
}

#[derive(Default)]
struct File {
    /// By [`Provider::id`].
    records: HashMap<String, Record>,
    weight: usize,
}

#[derive(Default)]
struct Cache {
    files: HashMap<FileKey, File>,
    /// Oldest first.
    order: VecDeque<FileKey>,
    weight: usize,
}

/// The providers that are on and the values read from files so far, shared by
/// all windows. No method waits for a plugin.
#[derive(Default)]
pub struct FieldStore {
    providers: RwLock<Arc<[Provider]>>,
    cache: Mutex<Cache>,
    mime: Option<MimeGuess>,
}

impl FieldStore {
    /// `mime` guesses the MIME type of a file from its name, for providers
    /// that go by it.
    #[must_use]
    pub fn new(mime: Option<MimeGuess>) -> Self {
        Self {
            mime,
            ..Self::default()
        }
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The providers that are on.
    #[must_use]
    pub fn providers(&self) -> Arc<[Provider]> {
        Arc::clone(
            &self
                .providers
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Replaces the providers and forgets every value.
    pub fn set_providers(&self, providers: Vec<Provider>) {
        *self
            .providers
            .write()
            .unwrap_or_else(PoisonError::into_inner) = providers.into();
        self.clear();
    }

    /// Forgets every value (after a plugin was allowed to start again).
    pub fn clear(&self) {
        *self.cache() = Cache::default();
    }

    /// Every field of the providers that are on.
    #[must_use]
    pub fn fields(&self) -> Vec<FieldInfo> {
        self.providers()
            .iter()
            .flat_map(|provider| {
                provider.table.fields.iter().map(|field| FieldInfo {
                    key: provider.key(&field.id),
                    plugin_name: provider.plugin_name.clone(),
                    provider_name: provider.name.clone(),
                    label: field.label_in(&provider.language).to_owned(),
                    kind: field.kind,
                    unit: field.unit.clone(),
                })
            })
            .collect()
    }

    /// The field with this key, when its provider is on.
    #[must_use]
    pub fn field(&self, key: &str) -> Option<FieldInfo> {
        if let Some((label, kind)) = messages::label(key) {
            return Some(FieldInfo {
                key: key.to_owned(),
                plugin_name: messages::group_name(),
                provider_name: messages::group_name(),
                label,
                kind,
                unit: None,
            });
        }
        let (plugin, table, id) = split_key(key)?;
        let providers = self.providers();
        let provider = providers
            .iter()
            .find(|provider| provider.plugin == plugin && provider.table.id == table)?;
        let field = provider.table.fields.iter().find(|field| field.id == id)?;
        Some(FieldInfo {
            key: key.to_owned(),
            plugin_name: provider.plugin_name.clone(),
            provider_name: provider.name.clone(),
            label: field.label_in(&provider.language).to_owned(),
            kind: field.kind,
            unit: field.unit.clone(),
        })
    }

    /// The fields as properties, for completion.
    #[must_use]
    pub fn descriptors(&self) -> Vec<PropertyDescriptor> {
        let built_in = [messages::SENDER, messages::SUBJECT, messages::DATE]
            .into_iter()
            .filter_map(|key| self.field(key));
        self.fields()
            .into_iter()
            .chain(built_in)
            .map(|field| PropertyDescriptor {
                key: field.key.into(),
                label: Cow::Owned(field.label),
                ty: match field.kind {
                    FieldType::Text => PropertyType::Text,
                    FieldType::Number | FieldType::Duration => PropertyType::Int,
                    FieldType::Size => PropertyType::Size,
                    FieldType::Date => PropertyType::Time,
                    FieldType::Bool => PropertyType::Bool,
                },
                description: Cow::Owned(field.plugin_name),
            })
            .collect()
    }

    /// Whether `provider` reads this item: a local file (or a folder, when it
    /// takes them) with one of its suffixes or MIME types. Nothing is opened.
    /// A placeholder of a cloud file is left alone, as reading would download
    /// it.
    #[must_use]
    pub fn applies(&self, provider: &Provider, entry: &Entry) -> bool {
        let table = &provider.table;
        if !matches!(entry.location, Location::Local(_))
            || entry.kind == EntryKind::Special
            || entry.needs_recall()
            || (entry.is_dir_like() && !table.folders)
        {
            return false;
        }
        if table.all {
            return true;
        }
        let name = entry.name.to_string_lossy().to_lowercase();
        if table
            .suffixes
            .iter()
            .any(|suffix| name.len() > suffix.len() && name.ends_with(suffix))
        {
            return true;
        }
        if table.mime_types.is_empty() || entry.is_dir_like() {
            return false;
        }
        let guessed = || self.mime.as_ref().and_then(|guess| guess(&name, b""));
        entry
            .content_type
            .as_deref()
            .map(str::to_owned)
            .or_else(guessed)
            .is_some_and(|mime| table.mime_types.contains(&mime))
    }

    /// The value of a field, when it has been read.
    #[must_use]
    pub fn value(&self, entry: &Entry, key: &str) -> Option<FieldValue> {
        if let Some(field) = messages::field_id(key) {
            let cache = self.cache();
            let file = cache.files.get(&messages::file_key(entry))?;
            let record = file.records.get(messages::PROVIDER)?;
            return record.values.get(field)?.clone();
        }
        let (plugin, table, field) = split_key(key)?;
        let cache = self.cache();
        let file = cache.files.get(&FileKey::of(entry))?;
        let record = file
            .records
            .get(&key[KEY_PREFIX.len()..][..plugin.len() + 1 + table.len()])?;
        record.values.get(field)?.clone()
    }

    /// Why `provider` could not read this file, a sentence that names the
    /// plugin.
    #[must_use]
    pub fn error(&self, provider: &Provider, entry: &Entry) -> Option<Arc<str>> {
        let cache = self.cache();
        let file = cache.files.get(&FileKey::of(entry))?;
        file.records.get(&provider.id())?.error.clone()
    }

    /// Whether every one of `fields` has been asked for.
    pub(crate) fn knows(&self, key: &FileKey, provider: &str, fields: &[String]) -> bool {
        self.cache()
            .files
            .get(key)
            .and_then(|file| file.records.get(provider))
            .is_some_and(|record| fields.iter().all(|field| record.values.contains_key(field)))
    }

    /// Keeps what was read; `values` has every field that was asked for.
    pub(crate) fn insert(
        &self,
        key: FileKey,
        provider: &str,
        values: Vec<(String, Option<FieldValue>)>,
        error: Option<Arc<str>>,
    ) {
        let mut cache = self.cache();
        let cache = &mut *cache;
        let file = cache.files.entry(key.clone()).or_insert_with(|| {
            cache.order.push_back(key);
            File::default()
        });
        let added: usize = values
            .iter()
            .map(|(id, value)| 64 + id.len() + value.as_ref().map_or(0, FieldValue::weight))
            .sum::<usize>()
            + error.as_ref().map_or(0, |error| error.len());
        file.weight += added;
        cache.weight += added;
        let record = file.records.entry(provider.to_owned()).or_default();
        record.values.extend(values);
        record.error = error;
        while cache.files.len() > MAX_FILES || cache.weight > MAX_BYTES {
            let Some(oldest) = cache.order.pop_front() else {
                break;
            };
            if let Some(file) = cache.files.remove(&oldest) {
                cache.weight = cache.weight.saturating_sub(file.weight);
            }
        }
    }
}

#[cfg(test)]
mod tests;
