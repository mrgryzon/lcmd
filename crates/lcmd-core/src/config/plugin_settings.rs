//! What is saved for plugins ("Forms" in `docs/PLUGIN_PROTOCOL.md`), by the id of
//! the plugin:
//!
//! | Key | File | Holds |
//! |---|---|---|
//! | `[plugin_settings."<id>"]` | `settings.toml` | the settings of a plugin |
//! | `[plugin_settings_here."<id>"]` | `machine.toml` | those that belong to this computer only (`this_computer`) |
//! | `[[plugin_answers]]` | `state.toml` | the last answers of the forms of commands |
//! | `[plugin_passwords."<id>"]` | `machine.toml` | which `secret` settings are in the keyring |
//! | `[plugins."<id>"]` | `secrets.toml` | the encrypted `secret` settings |
//!
//! Settings are kept as they are in the file: also those of a plugin that is not
//! installed, of a field it does not have, and values that do not fit. What of them
//! a plugin gets is decided when a request is sent. (Only a date without quotes gets
//! them: the TOML reader hands it out as text, which is what plugins get.) A plugin may move a field
//! between the two places, so a value counts in either.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use lcmd_plugin_host::protocol::form::{Field, FieldKind, MAX_SETTINGS, Values, values_to_send};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;
use toml::{Table, Value};

use super::Config;

/// The most forms whose answers are kept.
const MAX_ANSWERS: usize = 100;
/// The most of them of one plugin.
const MAX_PLUGIN_ANSWERS: usize = 32;
/// The longest answers of one form, in bytes of JSON.
const MAX_ANSWER_SIZE: usize = 32 * 1024;
/// The longest answers of all forms together.
const MAX_ANSWERS_SIZE: usize = 128 * 1024;
/// In place of the encrypted text of a password that is in the keyring.
const IN_KEYRING: &str = "keyring";

/// The settings of plugins in one of the files, as they are there.
#[derive(Clone, PartialEq)]
pub struct PluginSettingsConfig(Value);

impl Default for PluginSettingsConfig {
    fn default() -> Self {
        Self(Value::Table(Table::new()))
    }
}

/// Without the values, which are the user's own.
impl fmt::Debug for PluginSettingsConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("PluginSettingsConfig")
            .field(&self.plugins().collect::<Vec<_>>())
            .finish()
    }
}

impl Serialize for PluginSettingsConfig {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PluginSettingsConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Value::deserialize(deserializer).map(Self)
    }
}

impl PluginSettingsConfig {
    pub(super) fn is_empty(&self) -> bool {
        self.0.as_table().is_some_and(Table::is_empty)
    }

    /// The ids of the plugins that have an entry.
    pub fn plugins(&self) -> impl Iterator<Item = &str> {
        self.0
            .as_table()
            .into_iter()
            .flat_map(|table| table.keys().map(String::as_str))
    }

    /// The entry of `plugin`, whatever it is.
    pub(crate) fn entry(&self, plugin: &str) -> Option<&Value> {
        self.0.as_table()?.get(plugin)
    }

    fn get(&self, plugin: &str, key: &str) -> Option<&Value> {
        self.entry(plugin)?.as_table()?.get(key)
    }

    fn set(&mut self, plugin: &str, key: &str, value: Value) {
        let table = table_of(&mut self.0);
        let entry = table
            .entry(plugin.to_owned())
            .or_insert_with(|| Value::Table(Table::new()));
        table_of(entry).insert(key.to_owned(), value);
    }

    fn remove(&mut self, plugin: &str, key: &str) {
        let Some(table) = self.0.as_table_mut() else {
            return;
        };
        if let Some(entry) = table.get_mut(plugin).and_then(Value::as_table_mut)
            && entry.remove(key).is_some()
            && entry.is_empty()
        {
            table.remove(plugin);
        }
    }

    /// Makes the entry of `plugin` as it is in `other`.
    fn copy_entry(&mut self, other: &Self, plugin: &str) {
        match other.entry(plugin) {
            Some(entry) => {
                table_of(&mut self.0).insert(plugin.to_owned(), entry.clone());
            }
            None => self.forget(plugin),
        }
    }

    fn forget(&mut self, plugin: &str) {
        if let Some(table) = self.0.as_table_mut() {
            table.remove(plugin);
        }
    }
}

/// `value` as a table; anything else is replaced by an empty one.
fn table_of(value: &mut Value) -> &mut Table {
    if !value.is_table() {
        *value = Value::Table(Table::new());
    }
    let Value::Table(table) = value else {
        unreachable!("made a table above")
    };
    table
}

/// A value of the file as plugins get it; a date without quotes is its text.
fn to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Datetime(date) => date.to_string().into(),
        other => serde_json::to_value(other).unwrap_or_default(),
    }
}

/// Why a setting of a plugin was not taken. The texts are for developers: the app
/// says it in its own words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum PluginSettingError {
    /// The plugin has no such field, or it is a `secret`.
    #[error("no such setting")]
    NoSuchField,
    /// The value does not fit the field.
    #[error("the value does not fit")]
    Misfit,
    /// The settings of the plugin together are longer than allowed.
    #[error("the settings are too long")]
    TooLong,
}

/// The passwords of `secret` settings, by plugin and key: encrypted, or a note that
/// one is in the keyring. Read and written by [`crate::network::plugin_passwords`].
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct PluginPasswords(BTreeMap<String, BTreeMap<String, String>>);

/// Without the encrypted texts.
impl fmt::Debug for PluginPasswords {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: BTreeMap<_, Vec<_>> = self
            .0
            .iter()
            .map(|(plugin, keys)| (plugin, keys.keys().collect()))
            .collect();
        formatter
            .debug_tuple("PluginPasswords")
            .field(&keys)
            .finish()
    }
}

/// What is of the wrong form is left out: it is no password.
impl<'de> Deserialize<'de> for PluginPasswords {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let passwords = value
            .as_table()
            .into_iter()
            .flatten()
            .filter_map(|(plugin, keys)| {
                let keys: BTreeMap<_, _> = keys
                    .as_table()?
                    .iter()
                    .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                    .collect();
                (!keys.is_empty()).then(|| (plugin.clone(), keys))
            })
            .collect();
        Ok(Self(passwords))
    }
}

/// Where a password of [`PluginPasswords`] is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeptIn<'a> {
    Keyring,
    /// The encrypted text.
    Settings(&'a str),
}

impl PluginPasswords {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The plugins with a password.
    pub fn plugins(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    /// The settings of `plugin` that have a password.
    pub fn keys(&self, plugin: &str) -> impl Iterator<Item = &str> {
        self.0
            .get(plugin)
            .into_iter()
            .flat_map(|keys| keys.keys().map(String::as_str))
    }

    pub(crate) fn find(&self, plugin: &str, key: &str) -> Option<KeptIn<'_>> {
        let value = self.0.get(plugin)?.get(key)?;
        Some(if value == IN_KEYRING {
            KeptIn::Keyring
        } else {
            KeptIn::Settings(value)
        })
    }

    pub(crate) fn note(&mut self, plugin: &str, key: &str, kept: KeptIn<'_>) {
        let value = match kept {
            KeptIn::Keyring => IN_KEYRING,
            KeptIn::Settings(sealed) => sealed,
        };
        self.0
            .entry(plugin.to_owned())
            .or_default()
            .insert(key.to_owned(), value.to_owned());
    }

    pub(crate) fn remove(&mut self, plugin: &str, key: &str) {
        if let Some(keys) = self.0.get_mut(plugin) {
            keys.remove(key);
            if keys.is_empty() {
                self.0.remove(plugin);
            }
        }
    }

    /// Makes the entry of one password as it is in `other`: a store works on a
    /// copy, on another thread, and the rest may have changed meanwhile.
    pub fn take_entry(&mut self, other: &Self, plugin: &str, key: &str) {
        match other.find(plugin, key) {
            Some(kept) => self.note(plugin, key, kept),
            None => self.remove(plugin, key),
        }
    }

    fn same_for(&self, other: &Self, plugin: &str) -> bool {
        self.0.get(plugin) == other.0.get(plugin)
    }
}

/// Takes the encrypted passwords out of `value`, the serialized
/// [`PluginPasswords`]; they go to `secrets.toml`.
pub(super) fn take_sealed(value: &mut Value) -> Table {
    let mut sealed = Table::new();
    let Some(plugins) = value.as_table_mut() else {
        return sealed;
    };
    for (plugin, keys) in std::mem::take(plugins) {
        let Value::Table(keys) = keys else {
            continue;
        };
        let (noted, secret): (Table, Table) = keys
            .into_iter()
            .partition(|(_, value)| value.as_str() == Some(IN_KEYRING));
        if !noted.is_empty() {
            plugins.insert(plugin.clone(), Value::Table(noted));
        }
        if !secret.is_empty() {
            sealed.insert(plugin, Value::Table(secret));
        }
    }
    sealed
}

/// The opposite of [`take_sealed`]. A password noted as being in the keyring stays
/// so: it was saved later.
pub(super) fn put_sealed(value: &mut Value, sealed: Table) {
    let plugins = table_of(value);
    for (plugin, secret) in sealed {
        let Value::Table(secret) = secret else {
            continue;
        };
        let keys = table_of(
            plugins
                .entry(plugin)
                .or_insert_with(|| Value::Table(Table::new())),
        );
        for (key, value) in secret {
            keys.entry(key).or_insert(value);
        }
    }
}

/// The last answers of the forms that commands of plugins show, the ones used
/// longest ago first. Never a password.
#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct PluginAnswers(Vec<FormAnswers>);

#[derive(Clone, PartialEq, Serialize)]
struct FormAnswers {
    plugin: String,
    command: String,
    form: String,
    values: Table,
}

impl FormAnswers {
    fn is(&self, plugin: &str, command: &str, form: &str) -> bool {
        (
            self.plugin.as_str(),
            self.command.as_str(),
            self.form.as_str(),
        ) == (plugin, command, form)
    }

    fn size(&self) -> usize {
        serde_json::to_vec(self).map_or(usize::MAX, |bytes| bytes.len())
    }
}

/// Without the answers, which are the user's own.
impl fmt::Debug for PluginAnswers {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PluginAnswers")
            .field("forms", &self.0.len())
            .finish()
    }
}

/// What is of the wrong form is left out, as after a limit was passed.
impl<'de> Deserialize<'de> for PluginAnswers {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let mut answers = Self::default();
        for entry in value.as_array().into_iter().flatten() {
            let text = |key| entry.get(key).and_then(Value::as_str).map(str::to_owned);
            let values = entry.get("values").and_then(Value::as_table);
            if let (Some(plugin), Some(command), Some(form), Some(values)) =
                (text("plugin"), text("command"), text("form"), values)
            {
                answers.push(FormAnswers {
                    plugin,
                    command,
                    form,
                    values: values.clone(),
                });
            }
        }
        answers.limit();
        Ok(answers)
    }
}

impl PluginAnswers {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The last answers of the form `form` of the command `command` of `plugin`. An
    /// empty text is a field that the user cleared.
    #[must_use]
    pub fn get(&self, plugin: &str, command: &str, form: &str) -> Values {
        self.0
            .iter()
            .find(|answers| answers.is(plugin, command, form))
            .map(|answers| {
                answers
                    .values
                    .iter()
                    .map(|(key, value)| (key.clone(), to_json(value)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Keeps the answers of a form; the caller leaves out passwords. Those used
    /// longest ago are dropped when there are too many.
    pub fn keep(&mut self, plugin: &str, command: &str, form: &str, values: &Values) {
        self.push(FormAnswers {
            plugin: plugin.to_owned(),
            command: command.to_owned(),
            form: form.to_owned(),
            values: values
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), Value::try_from(value).ok()?)))
                .collect(),
        });
        self.limit();
    }

    /// Forgets those of `plugin`.
    pub fn forget(&mut self, plugin: &str) {
        self.0.retain(|answers| answers.plugin != plugin);
    }

    /// The plugins with answers.
    pub fn plugins(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|answers| answers.plugin.as_str())
    }

    fn push(&mut self, new: FormAnswers) {
        self.0
            .retain(|answers| !answers.is(&new.plugin, &new.command, &new.form));
        if !new.values.is_empty() && new.size() <= MAX_ANSWER_SIZE {
            self.0.push(new);
        }
    }

    /// Drops what is too much, the ones used longest ago first.
    fn limit(&mut self) {
        let mut size = 0_usize;
        let mut of_plugin: BTreeMap<String, usize> = BTreeMap::new();
        let mut kept = 0;
        let mut newest: Vec<_> = std::mem::take(&mut self.0)
            .into_iter()
            .rev()
            .filter(|answers| {
                let count = of_plugin.entry(answers.plugin.clone()).or_default();
                let more = size.saturating_add(answers.size());
                let fits =
                    kept < MAX_ANSWERS && *count < MAX_PLUGIN_ANSWERS && more <= MAX_ANSWERS_SIZE;
                if fits {
                    *count += 1;
                    kept += 1;
                    size = more;
                }
                fits
            })
            .collect();
        newest.reverse();
        self.0 = newest;
    }
}

/// What is saved for one plugin ([`Config::saved_for_plugins`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedForPlugin {
    /// Settings, in either of the two places.
    pub settings: bool,
    /// The settings that have a password.
    pub passwords: Vec<String>,
    /// Last answers of the forms of its commands.
    pub answers: bool,
}

impl Config {
    /// The saved values of the settings of `plugin` with the fields `fields`, as they
    /// are: they may not fit. Each comes from the place its field names, or else from
    /// the other one.
    #[must_use]
    pub fn plugin_values(&self, plugin: &str, fields: &[Field]) -> Values {
        values_of(
            &self.plugin_settings,
            &self.plugin_settings_here,
            plugin,
            fields,
        )
    }

    /// Saves the setting `key` of `plugin`, whose settings are `fields`; without a
    /// `value` the default counts again. All other settings stay as they are.
    ///
    /// # Errors
    /// The value is not one of this setting, or there would be too much; nothing is
    /// changed then. A password is refused: see [`crate::network::plugin_passwords`].
    pub fn set_plugin_value(
        &mut self,
        plugin: &str,
        fields: &[Field],
        key: &str,
        value: Option<&serde_json::Value>,
    ) -> Result<(), PluginSettingError> {
        let field = fields
            .iter()
            .find(|field| field.key == key && field.kind != FieldKind::Secret)
            .ok_or(PluginSettingError::NoSuchField)?;
        // The host sends the default for an empty text, too.
        let Some(value) = value.filter(|value| value.as_str() != Some("")) else {
            self.plugin_settings.remove(plugin, key);
            self.plugin_settings_here.remove(plugin, key);
            return Ok(());
        };
        if !field.accepts(value) {
            return Err(PluginSettingError::Misfit);
        }
        let stored = Value::try_from(value).map_err(|_| PluginSettingError::Misfit)?;
        let mut all = self.plugin_values(plugin, fields);
        all.insert(key.to_owned(), value.clone());
        let sent = serde_json::to_vec(&values_to_send(fields, &all));
        if sent.map_or(usize::MAX, |bytes| bytes.len()) > MAX_SETTINGS {
            return Err(PluginSettingError::TooLong);
        }
        let (home, other) = if field.this_computer {
            (&mut self.plugin_settings_here, &mut self.plugin_settings)
        } else {
            (&mut self.plugin_settings, &mut self.plugin_settings_here)
        };
        home.set(plugin, key, stored);
        other.remove(plugin, key);
        Ok(())
    }

    /// The plugins for which anything is saved, installed or not.
    #[must_use]
    pub fn saved_for_plugins(&self) -> BTreeMap<String, SavedForPlugin> {
        let mut saved: BTreeMap<String, SavedForPlugin> = BTreeMap::new();
        for plugin in self
            .plugin_settings
            .plugins()
            .chain(self.plugin_settings_here.plugins())
        {
            saved.entry(plugin.to_owned()).or_default().settings = true;
        }
        for plugin in self.plugin_passwords.plugins() {
            saved.entry(plugin.to_owned()).or_default().passwords = self
                .plugin_passwords
                .keys(plugin)
                .map(str::to_owned)
                .collect();
        }
        for plugin in self.plugin_answers.plugins() {
            saved.entry(plugin.to_owned()).or_default().answers = true;
        }
        saved
    }

    /// Makes the settings of `plugin`, not its passwords and answers, as they are
    /// in `before`: what was removed or changed since is taken back.
    pub fn restore_plugin_settings(&mut self, plugin: &str, before: &Self) {
        self.plugin_settings
            .copy_entry(&before.plugin_settings, plugin);
        self.plugin_settings_here
            .copy_entry(&before.plugin_settings_here, plugin);
    }

    /// Removes the settings and answers saved for `plugin`. Its passwords are removed
    /// from their store first: [`crate::network::plugin_passwords::forget_all`].
    pub fn forget_plugin_settings(&mut self, plugin: &str) {
        self.plugin_settings.forget(plugin);
        self.plugin_settings_here.forget(plugin);
        self.plugin_answers.forget(plugin);
    }
}

/// [`Config::plugin_values`] of the two places.
pub(crate) fn values_of(
    settings: &PluginSettingsConfig,
    here: &PluginSettingsConfig,
    plugin: &str,
    fields: &[Field],
) -> Values {
    fields
        .iter()
        .filter(|field| field.kind != FieldKind::Secret)
        .filter_map(|field| {
            let (home, other) = if field.this_computer {
                (here, settings)
            } else {
                (settings, here)
            };
            let value = home
                .get(plugin, &field.key)
                .or_else(|| other.get(plugin, &field.key))?;
            Some((field.key.clone(), to_json(value)))
        })
        .collect()
}

/// The plugins whose settings or passwords differ.
pub(crate) fn changed_plugins(
    old: (
        &PluginSettingsConfig,
        &PluginSettingsConfig,
        &PluginPasswords,
    ),
    new: (
        &PluginSettingsConfig,
        &PluginSettingsConfig,
        &PluginPasswords,
    ),
) -> BTreeSet<String> {
    [old, new]
        .iter()
        .flat_map(|(settings, here, passwords)| {
            settings
                .plugins()
                .chain(here.plugins())
                .chain(passwords.plugins())
        })
        .filter(|plugin| {
            old.0.entry(plugin) != new.0.entry(plugin)
                || old.1.entry(plugin) != new.1.entry(plugin)
                || !old.2.same_for(new.2, plugin)
        })
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
#[path = "plugin_settings_tests.rs"]
mod tests;
