//! Forms of plugins between the host and the app: what a form holds at first, which
//! answers are kept for the next time, and how an edited connection form goes into
//! the saved settings. What a form is, and whether its values fit, is in
//! [`lcmd_plugin_host::protocol::form`].

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use lcmd_plugin_host::protocol::form::{
    Field, FieldKind, FormReply, FormRequest, Values, check_answers, shown,
};
use lcmd_plugin_host::protocol::{ErrorCode, ErrorReply};
use lcmd_plugin_host::{PluginError, clean_text};
use serde_json::Value;

use super::request::{Target, form_passwords, lock};
use super::{PasswordQuestion, PluginFileSystems, PluginPlace, Questions};
use crate::config::PluginAnswers;
use crate::i18n::{Fill as _, gettext};
use crate::secret::Password;
use crate::vfs::CancelToken;
use crate::{Location, VfsError};

/// A command of a plugin shows a form.
#[derive(Clone, Debug)]
pub struct FormQuestion {
    /// The name of the plugin, which the dialog must show.
    pub plugin: String,
    /// The title of the command.
    pub command: String,
    /// The checked form. Its texts come from the plugin: plain text.
    pub request: FormRequest,
    /// What the user answered the last time, without passwords.
    last: Values,
}

impl FormQuestion {
    pub(crate) fn new(plugin: &str, command: &str, request: &FormRequest, last: Values) -> Self {
        let mut last = last;
        last.retain(|key, value| {
            request.form.fields.iter().any(|field| {
                field.key == *key && (field.accepts(value) || is_cleared(field, value))
            })
        });
        Self {
            plugin: plugin.to_owned(),
            command: command.to_owned(),
            request: request.clone(),
            last,
        }
    }

    /// What the fields hold at first: the values the plugin gave, or else the last
    /// answers. An empty text is a field that is empty; one that is missing has its
    /// default ([`default_value`](lcmd_plugin_host::protocol::form::default_value) of
    /// these values).
    #[must_use]
    pub fn start(&self) -> Values {
        let mut start = self.last.clone();
        start.extend(self.request.values.clone());
        start
    }
}

/// Whether `value` stands for a field that the user cleared.
fn is_cleared(field: &Field, value: &Value) -> bool {
    field.kind != FieldKind::Secret && value.as_str() == Some("")
}

/// The answers to keep of `given`, which the user accepted: never a password. What the
/// user cleared is an empty text, and a field that was hidden keeps its answer of
/// `last`. `None` when they do not fit the form.
fn answers_to_keep(fields: &[Field], given: &Values, last: &Values) -> Option<Values> {
    let checked = check_answers(fields, given).ok()?;
    let shown = shown(fields, given);
    let kept = fields
        .iter()
        .filter(|field| field.kind != FieldKind::Secret)
        .filter_map(|field| {
            let value = if shown.contains(field.key.as_str()) {
                checked
                    .get(&field.key)
                    .cloned()
                    .unwrap_or_else(|| "".into())
            } else {
                last.get(&field.key)?.clone()
            };
            Some((field.key.clone(), value))
        })
        .collect();
    Some(kept)
}

/// The last answers of the forms of commands, for the jobs that show them; the app
/// keeps them in the configuration ([`Config::plugin_answers`](crate::Config)).
#[derive(Debug, Default)]
pub struct AnswerMemory(Mutex<Remembered>);

#[derive(Debug, Default)]
struct Remembered {
    answers: PluginAnswers,
    changed: bool,
}

impl AnswerMemory {
    /// Takes the answers of the configuration, unless there are newer ones which it
    /// does not have yet.
    pub fn load(&self, answers: &PluginAnswers) {
        let mut memory = lock(&self.0);
        if !memory.changed {
            memory.answers = answers.clone();
        }
    }

    /// The answers, when some were given since the last call: to be written to the
    /// configuration.
    pub fn take_changed(&self) -> Option<PluginAnswers> {
        let mut memory = lock(&self.0);
        std::mem::take(&mut memory.changed).then(|| memory.answers.clone())
    }

    /// Keeps the answers of the form `form` of the command `command` of `plugin`, which
    /// must be without passwords.
    pub fn keep(&self, plugin: &str, command: &str, form: &str, answers: &Values) {
        let mut memory = lock(&self.0);
        memory.answers.keep(plugin, command, form, answers);
        memory.changed = true;
    }

    /// Forgets those of `plugin`, when its saved settings are removed.
    pub fn forget(&self, plugin: &str) {
        lock(&self.0).answers.forget(plugin);
    }
}

/// The forms of one run of a command.
pub(crate) struct CommandForms {
    /// The id of the plugin.
    pub(crate) plugin: String,
    pub(crate) plugin_name: String,
    /// The id of the command.
    pub(crate) command: String,
    pub(crate) title: String,
    pub(crate) memory: Arc<AnswerMemory>,
}

impl CommandForms {
    /// Shows a form and keeps the answers for the next time.
    pub(crate) fn show(
        &self,
        request: &FormRequest,
        questions: &dyn Questions,
        cancel: &CancelToken,
    ) -> Result<FormReply, ErrorReply> {
        let last = lock(&self.memory.0)
            .answers
            .get(&self.plugin, &self.command, &request.key);
        let question = FormQuestion::new(&self.plugin_name, &self.title, request, last);
        let reply = questions
            .form(&question, cancel)
            .filter(|_| !cancel.is_cancelled())
            .ok_or_else(ErrorReply::cancelled)?;
        if let Some(kept) = answers_to_keep(&request.form.fields, &reply.values, &question.last) {
            self.memory
                .keep(&self.plugin, &self.command, &request.key, &kept);
        }
        Ok(reply)
    }
}

/// The place of a plugin that one of its own commands was started in.
pub(crate) struct CommandPlace(Target);

impl PluginFileSystems {
    /// The place `folder` is in, when it is one of `plugin` that can be used. The
    /// location decides whose it is, not what a plugin says.
    pub(crate) fn place_of_command(&self, plugin: &str, folder: &Location) -> Option<CommandPlace> {
        let place = PluginPlace::of(folder).filter(|place| place.plugin == plugin)?;
        Target::find(&self.shared, place).ok().map(CommandPlace)
    }
}

impl CommandPlace {
    /// The checked settings of the connection; `None` without a form.
    pub(crate) fn settings(&self) -> Option<&BTreeMap<String, Value>> {
        self.0.settings()
    }

    /// The password of the place, or of the `secret` field `field` of its connection
    /// form, asked for only when it is not known, or was refused. What the user types
    /// is for this command alone: whether the place takes it is not known here.
    pub(crate) fn password(
        &self,
        field: Option<&str>,
        prompt: Option<&str>,
        wrong: bool,
        questions: &dyn Questions,
        cancel: &CancelToken,
    ) -> Result<Password, ErrorReply> {
        // Only a field of the form of this very place: another file system of the
        // plugin may have one of the same name.
        let named = field
            .map(|name| {
                form_passwords(self.0.spec())
                    .into_iter()
                    .find(|(secret, _)| secret.key == name)
                    .ok_or_else(|| {
                        ErrorReply::new(ErrorCode::InvalidParams, "no such secret field here")
                    })
            })
            .transpose()?;
        let key = named
            .as_ref()
            .and_then(|(_, key)| key.clone())
            .unwrap_or_default();
        if !wrong && let Some(known) = self.0.known_password(&key) {
            return Ok(known);
        }
        let mut question: PasswordQuestion = self.0.password_question(&key, prompt, wrong);
        // The first password is that of the place; another has the name of its field.
        let label = named
            .filter(|_| !key.is_empty())
            .map(|(secret, _)| clean_text(secret.label_in(self.0.language())));
        question.prompt.get_or_insert_with(|| {
            let plugin = clean_text(&question.plugin);
            let place = clean_text(&question.place);
            match &label {
                // Translators: {field} is the label of a password field of a connection.
                Some(field) => gettext("The plugin “{plugin}” asks for “{field}” of “{place}”.")
                    .fill(&[("plugin", &plugin), ("field", field), ("place", &place)]),
                None => gettext("The plugin “{plugin}” asks for the password of “{place}”.")
                    .fill(&[("plugin", &plugin), ("place", &place)]),
            }
        });
        questions
            .password(&question, cancel)
            .map(|given| given.password)
            .ok_or_else(ErrorReply::cancelled)
    }
}

/// The field of the connection form that a plugin named as the reason of `error`: one
/// of the form of the place the request was for.
#[must_use]
pub fn field_at_fault(error: &VfsError) -> Option<&str> {
    let VfsError::Io { source, .. } = error else {
        return None;
    };
    let inner = source.get_ref()?;
    if let Some(explained) = inner.downcast_ref::<lcmd_vfs::error::Explained>() {
        return explained.field.as_deref();
    }
    inner.downcast_ref::<PluginError>()?.field()
}

/// The settings to save for a connection whose form with the fields `fields` was
/// filled in with `entered`, when `saved` were there before.
///
/// What the form does not know is kept: a setting of another version of the plugin, and
/// the value of a field that is hidden now, unless the form still has one. A shown
/// field that was left empty has none. A password is never among them, also when the
/// field was no password before.
#[must_use]
pub fn merge_settings(
    fields: &[Field],
    saved: &BTreeMap<String, toml::Value>,
    entered: &BTreeMap<String, toml::Value>,
) -> BTreeMap<String, toml::Value> {
    let given: Values = entered
        .iter()
        .filter_map(|(key, value)| Some((key.clone(), serde_json::to_value(value).ok()?)))
        .collect();
    let shown = shown(fields, &given);
    let mut merged = saved.clone();
    for field in fields {
        let secret = field.kind == FieldKind::Secret;
        match entered.get(&field.key).filter(|_| !secret) {
            Some(value) => {
                merged.insert(field.key.clone(), value.clone());
            }
            None if secret || shown.contains(field.key.as_str()) => {
                merged.remove(&field.key);
            }
            None => {}
        }
    }
    merged
}

#[cfg(test)]
#[path = "forms_tests.rs"]
mod tests;
