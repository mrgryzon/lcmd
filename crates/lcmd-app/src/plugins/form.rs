//! The forms of plugins. [`FieldForm`] is the one builder of a form from the
//! fields a plugin describes: for the form before a command
//! ([`super::form_dialog`]), the settings of a plugin and [`PluginForm`], what
//! the form of a network location shows.
//!
//! [`PluginForm`] is made from the plugin's manifest (its texts plain). The
//! first password field goes with a choice of keeping the passwords, like that
//! of a server; no password is ever part of the location.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::network::{NetworkLocation, Secret};
use lcmd_core::plugins::protocol::filesystem::FileSystemType;
use lcmd_core::plugins::protocol::form::{Choice, FieldKind, Values, check_settings};
use lcmd_core::plugins::{PluginFileSystem, clean_text, form_passwords, merge_settings};
use libadwaita as adw;
use libadwaita::prelude::*;
use serde_json::Value;

use crate::i18n::{Fill as _, gettext};

mod builder;
mod choices;
mod control;

pub(crate) use builder::{FieldForm, FormContent, Look, problem_text};
#[cfg(test)]
pub(crate) use control::chosen;

pub(crate) struct PluginForm {
    pub(crate) system: PluginFileSystem,
    /// The fields, with what a saved location has that this version of the
    /// plugin does not offer to choose.
    spec: FileSystemType,
    fields: FieldForm,
    /// What was saved.
    saved: BTreeMap<String, toml::Value>,
    /// Ask every time or remember, with a secret field.
    pub(crate) mode: adw::ComboRow,
    /// The row of the first secret field.
    pub(crate) password: adw::PasswordEntryRow,
    has_secret: bool,
    /// The field whose problem is shown.
    marked: Rc<RefCell<Option<String>>>,
}

/// A value of the settings of a location as the protocol has it.
fn to_json(value: &toml::Value) -> Option<Value> {
    match value {
        toml::Value::Datetime(date) => Some(date.to_string().into()),
        other => serde_json::to_value(other).ok(),
    }
}

fn to_values(settings: &BTreeMap<String, toml::Value>) -> Values {
    settings
        .iter()
        .filter_map(|(key, value)| Some((key.clone(), to_json(value)?)))
        .collect()
}

/// `spec`, with the choices of `saved` that it does not offer: a location saved
/// by a newer version of the plugin keeps them.
fn with_saved_choices(spec: &FileSystemType, saved: &Values) -> FileSystemType {
    let mut spec = spec.clone();
    for field in &mut spec.fields {
        let Some(value) = saved.get(&field.key) else {
            continue;
        };
        let (FieldKind::Choice { choices, .. } | FieldKind::Choices { choices, .. }) =
            &mut field.kind
        else {
            continue;
        };
        let given = value.as_str().into_iter().chain(
            value
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        );
        for given in given {
            if !choices.iter().any(|choice| choice.value == given) {
                choices.push(Choice {
                    value: given.to_owned(),
                    label: given.to_owned(),
                    labels: BTreeMap::new(),
                });
            }
        }
    }
    spec
}

impl PluginForm {
    /// The form of `system`, filled with the settings of the saved `location`
    /// (or the defaults).
    pub(crate) fn new(
        system: PluginFileSystem,
        location: Option<&NetworkLocation>,
        language: &str,
    ) -> Self {
        let saved = location.map(|location| location.settings.clone());
        let saved = saved.unwrap_or_default();
        let values = to_values(&saved);
        let spec = with_saved_choices(&system.spec, &values);
        let labels = [gettext("Ask every time"), gettext("Remember password")];
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let mode = adw::ComboRow::builder()
            .title(gettext("Password"))
            .model(&gtk::StringList::new(&labels))
            .build();
        let fields = FieldForm::new(&FormContent {
            look: Look::Rows { mode: &mode },
            plugin: &system.plugin_name,
            language,
            fields: &spec.fields,
            groups: &spec.groups,
            values: &values,
            errors: &BTreeMap::new(),
        });
        // Translators: {plugin} is the name of a plugin.
        fields.set_description(&gettext("Added by the plugin “{plugin}”.").fill(&[(
            "plugin",
            &glib::markup_escape_text(&clean_text(&system.plugin_name)),
        )]));
        let secrets = form_passwords(&spec);
        let has_secret = !secrets.is_empty();
        let password = secrets
            .first()
            .and_then(|(field, _)| fields.password_row(&field.key))
            .unwrap_or_default();
        for (field, key) in &secrets {
            let (Some(row), Some(location)) = (fields.password_row(&field.key), location) else {
                continue;
            };
            let kept = match key {
                None => location.has_own_password(),
                Some(key) => location
                    .password_slot(key)
                    .is_some_and(|slot| location.keyed_passwords.contains_key(&slot)),
            };
            if !kept {
                continue;
            }
            row.set_title(&match key {
                None => gettext("New password (empty keeps the saved one)"),
                // Translators: {field} is the label of a password field.
                Some(_) => gettext("{field} (empty keeps the saved one)")
                    .fill(&[("field", &clean_text(field.label_in(language)))]),
            });
        }
        let marked = Rc::new(RefCell::new(None::<String>));
        Self {
            system,
            spec,
            fields,
            saved,
            mode,
            password,
            has_secret,
            marked,
        }
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        self.fields.widget()
    }

    pub(crate) fn has_secret(&self) -> bool {
        self.has_secret
    }

    /// Shows the password fields or hides them, as the choice of keeping says.
    pub(crate) fn show_passwords(&self, show: bool) {
        self.fields.show_passwords(show);
    }

    /// Enter in an entry calls `submit`.
    pub(crate) fn connect_activate(&self, submit: impl Fn() + 'static) {
        self.fields.connect_activate(submit);
    }

    /// Calls `fixed` when the user edits the field whose problem is shown.
    pub(crate) fn connect_fixed(&self, fixed: impl Fn() + 'static) {
        let marked = Rc::clone(&self.marked);
        self.fields.connect_changed(move |key| {
            if marked
                .borrow_mut()
                .take_if(|marked| marked == key)
                .is_some()
            {
                fixed();
            }
        });
    }

    /// The settings to save: those entered, with what the form does not know of
    /// the saved ones. Or the first problem, its field marked: the message and
    /// the row for the form to mark, when the field does not say it itself.
    pub(crate) fn settings(
        &self,
        language: &str,
    ) -> Result<BTreeMap<String, toml::Value>, (String, Option<adw::EntryRow>)> {
        let secrets: BTreeSet<&str> = self
            .spec
            .fields
            .iter()
            .filter(|field| field.kind == FieldKind::Secret)
            .map(|field| field.key.as_str())
            .collect();
        let mut values = self.fields.values();
        values.retain(|key, _| !secrets.contains(key.as_str()));
        if let Err((field, problem)) = check_settings(&self.spec.fields, &values) {
            let labels: Vec<String> = self
                .spec
                .fields
                .iter()
                .map(|field| clean_text(field.label_in(language)))
                .collect();
            let message = problem_text(field, problem, &self.spec.fields, &labels);
            return Err(self.mark(&field.key, message));
        }
        let entered = values
            .into_iter()
            .filter_map(|(key, value)| Some((key, toml::Value::try_from(value).ok()?)))
            .collect();
        Ok(merge_settings(&self.spec.fields, &self.saved, &entered))
    }

    /// Marks the field `key` as the reason of `message` and focuses it. Returns
    /// what is left for the form to show.
    pub(crate) fn mark(&self, key: &str, message: String) -> (String, Option<adw::EntryRow>) {
        let Some(target) = self.fields.target(key) else {
            return (message, None);
        };
        self.fields.show_error(key, &message);
        *self.marked.borrow_mut() = Some(key.to_owned());
        match target.downcast::<adw::EntryRow>() {
            Ok(row) => (message, Some(row)),
            Err(target) => {
                target.grab_focus();
                let said_at_field = !target.is::<adw::PreferencesRow>();
                (
                    if said_at_field {
                        String::new()
                    } else {
                        message
                    },
                    None,
                )
            }
        }
    }

    /// Whether the plugin would get the same from `a` as from `b`.
    pub(crate) fn same_place(
        &self,
        a: &BTreeMap<String, toml::Value>,
        b: &BTreeMap<String, toml::Value>,
    ) -> bool {
        let sent = |settings| self.spec.settings(&to_values(settings)).ok();
        a == b || sent(a).is_some_and(|a| Some(a) == sent(b))
    }

    /// The typed passwords of the fields that are shown, each with its key.
    pub(crate) fn typed_passwords(&self) -> Vec<(Option<String>, Secret)> {
        form_passwords(&self.spec)
            .into_iter()
            .filter(|(field, _)| self.fields.is_shown(&field.key))
            .filter_map(|(field, key)| {
                let text = self.fields.password_row(&field.key)?.text();
                (!text.is_empty()).then(|| (key, Secret::new(text.as_str())))
            })
            .collect()
    }

    /// Where `location` lists the passwords of the form's fields other than the
    /// first: they stay when its settings change, unlike those a plugin asks
    /// for with a key of its own.
    pub(crate) fn password_slots(&self, location: &NetworkLocation) -> BTreeSet<String> {
        form_passwords(&self.spec)
            .into_iter()
            .filter_map(|(_, key)| location.password_slot(&key?))
            .collect()
    }

    pub(crate) fn clear_passwords(&self) {
        self.fields.clear_passwords();
    }

    /// The titles of the password fields when none is saved any more.
    pub(crate) fn forget_saved_titles(&self, language: &str) {
        for field in self
            .spec
            .fields
            .iter()
            .filter(|field| field.kind == FieldKind::Secret)
        {
            if let Some(row) = self.fields.password_row(&field.key) {
                row.set_title(&clean_text(field.label_in(language)));
            }
        }
    }
}
