//! The forms of plugins. [`FieldForm`] is the one builder of a form from the
//! fields a plugin describes; the form before a command is made with it
//! ([`super::form_dialog`]). [`PluginForm`] is what the form of a network
//! location shows.
//!
//! The fields of a place of a plugin in the form of a network location, made
//! from what the plugin's manifest says (labels as plain text). The password
//! field goes with a choice of keeping it, like that of a server; its text is
//! never part of the location.

use std::collections::BTreeMap;

use gtk::prelude::*;
use lcmd_core::plugins::protocol::filesystem::{Field, FieldKind, SettingProblem};
use lcmd_core::plugins::{PluginFileSystem, check_settings, clean_text};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::i18n::{Fill as _, gettext};

mod builder;
mod choices;
mod control;

pub(crate) use builder::{FieldForm, FormContent};
#[cfg(test)]
pub(crate) use control::chosen;

enum Input {
    Text(adw::EntryRow),
    /// A whole number, typed.
    Number(adw::EntryRow),
    Choice(adw::ComboRow, Vec<String>),
    Bool(adw::SwitchRow),
    Secret,
    /// Not shown, and no value of it is saved.
    Unsupported,
}

pub(crate) struct PluginForm {
    pub(crate) system: PluginFileSystem,
    pub(crate) group: adw::PreferencesGroup,
    inputs: Vec<(Field, Input)>,
    /// Ask every time or remember, and the password; with a secret field.
    pub(crate) mode: adw::ComboRow,
    pub(crate) password: adw::PasswordEntryRow,
    has_secret: bool,
}

impl PluginForm {
    /// The form of `system`, filled with `settings` (or the defaults).
    pub(crate) fn new(
        system: PluginFileSystem,
        settings: Option<&BTreeMap<String, toml::Value>>,
        language: &str,
    ) -> Self {
        let group = adw::PreferencesGroup::new();
        // Translators: {plugin} is the name of a plugin.
        group.set_description(Some(&gettext("Added by the plugin “{plugin}”.").fill(&[(
            "plugin",
            &glib::markup_escape_text(&clean_text(&system.plugin_name)),
        )])));
        let empty = BTreeMap::new();
        let settings_given = settings.is_some();
        let settings = settings.unwrap_or(&empty);
        let labels = [gettext("Ask every time"), gettext("Remember password")];
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let mode = adw::ComboRow::builder()
            .title(gettext("Password"))
            .model(&gtk::StringList::new(&labels))
            .build();
        let password = adw::PasswordEntryRow::builder()
            .title(gettext("Password"))
            .build();
        password.set_use_markup(false);
        let mut inputs = Vec::new();
        let mut has_secret = false;
        for field in &system.spec.fields {
            let title = clean_text(field.label_in(language));
            let value = settings.get(&field.key);
            let input = match &field.kind {
                FieldKind::Text { default, .. } => {
                    let row = entry_row(&title);
                    let text = value
                        .and_then(toml::Value::as_str)
                        .or_else(|| default.as_deref().filter(|_| !settings_given));
                    row.set_text(text.unwrap_or_default());
                    group.add(&row);
                    Input::Text(row)
                }
                FieldKind::Number { default, .. } => {
                    let row = entry_row(&title);
                    row.set_input_purpose(gtk::InputPurpose::Digits);
                    let number = value
                        .and_then(toml::Value::as_integer)
                        .or_else(|| default.filter(|_| !settings_given));
                    row.set_text(&number.map(|n| n.to_string()).unwrap_or_default());
                    group.add(&row);
                    Input::Number(row)
                }
                FieldKind::Choice { default, choices } => {
                    let names: Vec<String> = choices
                        .iter()
                        .map(|choice| clean_text(choice.label_in(language)))
                        .collect();
                    let names: Vec<&str> = names.iter().map(String::as_str).collect();
                    let row = adw::ComboRow::builder()
                        .model(&gtk::StringList::new(&names))
                        .build();
                    row.set_use_markup(false);
                    row.set_title(&title);
                    let values: Vec<String> =
                        choices.iter().map(|choice| choice.value.clone()).collect();
                    let chosen = value
                        .and_then(toml::Value::as_str)
                        .or(default.as_deref())
                        .and_then(|chosen| values.iter().position(|v| v == chosen));
                    row.set_selected(u32::try_from(chosen.unwrap_or(0)).unwrap_or_default());
                    group.add(&row);
                    Input::Choice(row, values)
                }
                FieldKind::Bool { default } => {
                    let row = adw::SwitchRow::new();
                    row.set_use_markup(false);
                    row.set_title(&title);
                    row.set_active(value.and_then(toml::Value::as_bool).unwrap_or(*default));
                    group.add(&row);
                    Input::Bool(row)
                }
                // Several choices and further passwords have no rows here yet.
                FieldKind::Choices { .. } => Input::Unsupported,
                FieldKind::Secret if has_secret => Input::Unsupported,
                FieldKind::Secret => {
                    has_secret = true;
                    mode.set_title(&title);
                    mode.set_use_markup(false);
                    password.set_title(&title);
                    group.add(&mode);
                    group.add(&password);
                    Input::Secret
                }
            };
            inputs.push((field.clone(), input));
        }
        Self {
            system,
            group,
            inputs,
            mode,
            password,
            has_secret,
        }
    }

    pub(crate) fn has_secret(&self) -> bool {
        self.has_secret
    }

    /// The text rows (Enter in any of them submits the form).
    pub(crate) fn entries(&self) -> Vec<adw::EntryRow> {
        self.inputs
            .iter()
            .filter_map(|(_, input)| match input {
                Input::Text(row) | Input::Number(row) => Some(row.clone()),
                _ => None,
            })
            .collect()
    }

    /// The settings as entered, or the first problem with the row to mark.
    pub(crate) fn settings(
        &self,
        language: &str,
    ) -> Result<BTreeMap<String, toml::Value>, (String, Option<adw::EntryRow>)> {
        let mut entered = BTreeMap::new();
        for (field, input) in &self.inputs {
            let value = match input {
                Input::Text(row) => {
                    let text = row.text().to_string();
                    (!text.is_empty()).then_some(toml::Value::String(text))
                }
                Input::Number(row) => {
                    let text = row.text().trim().to_owned();
                    if text.is_empty() {
                        None
                    } else {
                        let number: i64 = text
                            .parse()
                            .map_err(|_| (invalid(field, language), Some(row.clone())))?;
                        Some(toml::Value::Integer(number))
                    }
                }
                Input::Choice(row, values) => values
                    .get(row.selected() as usize)
                    .map(|value| toml::Value::String(value.clone())),
                Input::Bool(row) => Some(toml::Value::Boolean(row.is_active())),
                Input::Secret | Input::Unsupported => None,
            };
            if let Some(value) = value {
                entered.insert(field.key.clone(), value);
            }
        }
        if let Err((key, problem)) = check_settings(&self.system.spec, &entered) {
            let (field, input) = self
                .inputs
                .iter()
                .find(|(field, _)| field.key == key)
                .ok_or_else(|| (gettext("These settings are not valid."), None))?;
            let row = match input {
                Input::Text(row) | Input::Number(row) => Some(row.clone()),
                _ => None,
            };
            let message = match problem {
                SettingProblem::Missing => {
                    // Translators: {field} is the label of a field of a form.
                    gettext("Enter “{field}”.")
                        .fill(&[("field", &clean_text(field.label_in(language)))])
                }
                SettingProblem::Invalid => invalid(field, language),
            };
            return Err((message, row));
        }
        Ok(entered)
    }
}

fn invalid(field: &Field, language: &str) -> String {
    let label = clean_text(field.label_in(language));
    if let FieldKind::Number { min, max, .. } = field.kind
        && (min > i64::MIN || max < i64::MAX)
    {
        // Translators: {field} is the label of a number field, {min} and {max} its limits.
        return gettext("“{field}” must be a whole number from {min} to {max}.").fill(&[
            ("field", &label),
            ("min", &min.to_string()),
            ("max", &max.to_string()),
        ]);
    }
    // Translators: {field} is the label of a field of a form.
    gettext("“{field}” is not valid.").fill(&[("field", &label)])
}

fn entry_row(title: &str) -> adw::EntryRow {
    let row = adw::EntryRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row.connect_changed(|row| row.remove_css_class("error"));
    row
}
