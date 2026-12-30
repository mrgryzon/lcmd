//! Requests to a plugin about a place: who may send one, when, with what, and
//! what lcmd answers when the plugin asks something meanwhile.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lcmd_plugin_host::protocol::filesystem::{
    Ability, Connection, FileSystemType, PathParams, Place, Requests, SettingProblem, WRITE,
};
use lcmd_plugin_host::protocol::form::{Field, FieldKind};
use lcmd_plugin_host::protocol::message::{AskParams, PasswordParams};
use lcmd_plugin_host::protocol::{ErrorCode, ErrorReply};
use lcmd_plugin_host::{Abandoned, Call, Callbacks, Event, PluginError, Problem, clean_text};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{ChoiceQuestion, Connected, PasswordQuestion, PluginPlace, Questions, Shared};
use crate::VfsError;
use crate::i18n::{Fill as _, gettext};
use crate::secret::Password;
use crate::vfs::CancelToken;

/// How often a wait looks at its [`CancelToken`].
const CANCEL_POLL: Duration = Duration::from_millis(20);

/// What the key of a password starts with that belongs to a field of the form. No
/// plugin may send such a key, so that a key of its choice is never taken for a field.
const FIELD_KEY: &str = "\0field\0";

/// The `secret` fields of a connection form, each with the key under which lcmd keeps
/// its password; the first is the connection's own password, without a key. The keys
/// are those of [`Connected::passwords`] and of
/// [`NetworkLocation::credential_id`](crate::network::NetworkLocation::credential_id).
#[must_use]
pub fn form_passwords(spec: &FileSystemType) -> Vec<(&Field, Option<String>)> {
    spec.fields
        .iter()
        .filter(|field| field.kind == FieldKind::Secret)
        .enumerate()
        .map(|(index, field)| {
            let key = (index > 0).then(|| format!("{FIELD_KEY}{}", field.key));
            (field, key)
        })
        .collect()
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A file or folder of a place, with what a request about it needs.
#[derive(Clone)]
pub(super) struct Target {
    pub(super) shared: Arc<Shared>,
    pub(super) place: PluginPlace,
    /// The name of the plugin.
    plugin_name: String,
    /// The name of the connection, or of the file system.
    place_name: String,
    pub(super) spec: Arc<FileSystemType>,
    connection: Option<Connection>,
}

impl Target {
    /// Finds what `place` is, without starting anything.
    pub(super) fn find(shared: &Arc<Shared>, place: PluginPlace) -> Result<Self, VfsError> {
        let location = place.to_uri();
        let found = shared.host.found(&place.plugin);
        let language = shared.host.language();
        let name = found
            .as_ref()
            .map_or_else(|| place.plugin.clone(), |found| found.name(language));
        let error = |problem| {
            Err(PluginError {
                plugin: name.clone(),
                problem,
                output: String::new(),
            }
            .into_vfs(&location))
        };
        let Some(found) = found else {
            return error(Problem::Unknown);
        };
        if !shared.is_enabled(&place.plugin) {
            return error(Problem::TurnedOff);
        }
        let manifest = match &found.manifest {
            Ok(manifest) => manifest,
            Err(problem) => return error(problem.clone()),
        };
        let refused = |kind, text: String| {
            Err(VfsError::Io {
                location: location.clone(),
                source: io::Error::new(kind, text),
            })
        };
        let Some(spec) = manifest
            .file_systems()
            .into_iter()
            .find(|spec| spec.scheme == place.scheme)
        else {
            return refused(
                io::ErrorKind::NotFound,
                // Translators: {plugin} is the name of a plugin, {place} the technical name of a kind of server or place it adds.
                gettext("The plugin “{plugin}” has no places of the kind “{place}”")
                    .fill(&[("plugin", &name), ("place", &place.scheme)]),
            );
        };
        let label = spec.label_in(language).to_owned();
        let (connection, place_name) = match &place.connection {
            None if spec.fields.is_empty() => (None, label),
            id => {
                let saved = id.as_ref().and_then(|id| shared.connection(&place, id));
                let Some(saved) = saved else {
                    return refused(
                        io::ErrorKind::NotFound,
                        gettext("The connection of this place is not saved any more"),
                    );
                };
                let settings = match spec.settings(&saved.settings) {
                    Ok(settings) => settings,
                    Err((field, problem)) => {
                        let text = match problem {
                            SettingProblem::Missing => {
                                // Translators: {field} is the label of a field in the form of a connection.
                                gettext("“{field}” is missing in the settings of this connection")
                            }
                            SettingProblem::Invalid => {
                                // Translators: {field} is the label of a field in the form of a connection.
                                gettext("“{field}” is not valid in the settings of this connection")
                            }
                        };
                        return refused(
                            io::ErrorKind::InvalidInput,
                            text.fill(&[("field", &field.label_in(language))]),
                        );
                    }
                };
                let name = if saved.name.trim().is_empty() {
                    label
                } else {
                    saved.name.clone()
                };
                // Without a form the plugin has one place, however it was saved.
                let connection = (!spec.fields.is_empty()).then(|| Connection {
                    id: saved.id.clone(),
                    settings,
                });
                (connection, name)
            }
        };
        Ok(Self {
            shared: Arc::clone(shared),
            place,
            plugin_name: name,
            place_name,
            spec: Arc::new(spec),
            connection,
        })
    }

    pub(super) fn can(&self, ability: Ability) -> bool {
        self.spec.can.contains(&ability)
    }

    pub(super) fn require(&self, ability: Ability) -> Result<(), VfsError> {
        if self.can(ability) {
            Ok(())
        } else {
            Err(VfsError::Unsupported)
        }
    }

    pub(super) fn child(&self, name: &str) -> Self {
        Self {
            place: self.place.child(name),
            ..self.clone()
        }
    }

    pub(super) fn is_root(&self) -> bool {
        self.place.path.is_empty()
    }

    pub(super) fn params(&self) -> Place {
        Place {
            scheme: self.place.scheme.clone(),
            connection: self.connection.clone(),
        }
    }

    pub(super) fn path_params(&self) -> PathParams {
        PathParams {
            place: self.params(),
            path: self.place.request_path(),
        }
    }

    /// Under which what the user answered is kept.
    pub(super) fn sign_in_key(&self) -> String {
        sign_in_key(&self.place)
    }

    /// The form of a connection of this place.
    pub(super) fn spec(&self) -> &FileSystemType {
        &self.spec
    }

    /// The language of the texts of the plugin.
    pub(super) fn language(&self) -> &str {
        self.shared.host.language()
    }

    pub(super) fn settings(&self) -> Option<&BTreeMap<String, Value>> {
        self.connection
            .as_ref()
            .map(|connection| &connection.settings)
    }

    fn sign_in<T>(&self, act: impl FnOnce(&mut SignIn) -> T) -> T {
        let mut all = lock(&self.shared.sign_ins);
        act(all.entry(self.sign_in_key()).or_default())
    }

    /// The password the user typed since lcmd runs, or a saved one that was not
    /// refused.
    pub(super) fn known_password(&self, key: &str) -> Option<Password> {
        let (known, refused) = self.sign_in(|sign_in| {
            (
                sign_in.passwords.get(key).cloned(),
                sign_in.refused.contains(key),
            )
        });
        if known.is_some() || refused {
            return known;
        }
        // Without the lock: the keyring may take its time.
        let saved = self.shared.options.saved_password.as_ref()?(
            &self.place,
            Some(key).filter(|key| !key.is_empty()),
        )?;
        self.sign_in(|sign_in| {
            sign_in
                .passwords
                .entry(key.to_owned())
                .or_insert(saved)
                .clone()
                .into()
        })
    }

    pub(super) fn password_question(
        &self,
        key: &str,
        prompt: Option<&str>,
        wrong: bool,
    ) -> PasswordQuestion {
        PasswordQuestion {
            plugin: self.plugin_name.clone(),
            place: self.place_name.clone(),
            key: Some(key.to_owned()).filter(|key| !key.is_empty()),
            prompt: prompt.map(str::to_owned),
            wrong,
        }
    }

    /// Whether requests wait for each other.
    pub(super) fn takes_turns(&self) -> bool {
        self.spec.requests != Requests::Many
    }

    fn turn_key(&self) -> Option<String> {
        match self.spec.requests {
            Requests::One => Some(format!("{}/{}", self.place.plugin, self.place.scheme)),
            Requests::OnePerConnection => Some(self.sign_in_key()),
            Requests::Many => None,
        }
    }

    fn error(&self, problem: Problem) -> PluginError {
        PluginError {
            plugin: self.plugin_name.clone(),
            problem,
            output: String::new(),
        }
    }

    /// An answer that breaks a rule of the methods.
    pub(super) fn broken(&self, reason: &str) -> VfsError {
        self.error(Problem::Protocol(reason.to_owned()))
            .into_vfs(&self.place.to_uri())
    }

    /// Data that is not what was announced.
    pub(super) fn damaged(&self, reason: &str) -> VfsError {
        VfsError::Io {
            location: self.place.to_uri(),
            source: io::Error::new(
                io::ErrorKind::InvalidData,
                self.error(Problem::Protocol(reason.to_owned())),
            ),
        }
    }

    pub(super) fn io(&self, error: io::Error) -> VfsError {
        VfsError::from_io(&self.place.to_uri(), error)
    }

    /// The error of a request that failed. Whatever says that the plugin or its
    /// server is gone has a kind that stands for a lost connection, as with other
    /// remote places: jobs then ask whether to try again, instead of skipping one
    /// file after the other.
    fn failure(&self, mut error: PluginError, cancel: &CancelToken) -> VfsError {
        let location = self.place.to_uri();
        if let Problem::Reply(reply) = &mut error.problem
            && reply.field.as_ref().is_some_and(|name| {
                let fields = &self.spec.fields;
                fields.iter().all(|field| field.key != *name)
            })
        {
            // Not of the form of this place.
            reply.field = None;
        }
        let lost = |kind, error: PluginError| VfsError::Io {
            location: location.clone(),
            source: io::Error::new(kind, error),
        };
        if error.is_cancelled() {
            return if cancel.is_cancelled() {
                VfsError::Cancelled
            } else {
                // A plugin that gives up by itself has failed.
                self.error(Problem::Reply(ErrorReply::new(ErrorCode::Cancelled, "")))
                    .into_vfs(&location)
            };
        }
        match error.code() {
            Some(ErrorCode::UnknownMethod) => VfsError::Unsupported,
            Some(ErrorCode::Unavailable) => lost(io::ErrorKind::ConnectionAborted, error),
            Some(code) if needs_user(code) => {
                let text = match code {
                    ErrorCode::WrongPassword => {
                        gettext("The password was refused. Connect again to enter it.")
                    }
                    ErrorCode::PasswordRequired => {
                        gettext("A password is needed. Connect again to enter it.")
                    }
                    _ => gettext("There is a question to answer first. Connect again to see it."),
                };
                let mut reply = ErrorReply::new(code, text);
                reply.field = error.field().map(str::to_owned);
                lost(
                    io::ErrorKind::NotConnected,
                    self.error(Problem::Reply(reply)),
                )
            }
            Some(_) => error.into_vfs(&location),
            None => match error.problem {
                Problem::Ended(_)
                | Problem::Protocol(_)
                | Problem::Killed
                | Problem::Stopped
                | Problem::GaveUp(_)
                | Problem::Start(_)
                | Problem::Handshake(_) => lost(io::ErrorKind::ConnectionAborted, error),
                _ => error.into_vfs(&location),
            },
        }
    }

    /// Opens a request, once it is its turn.
    pub(super) fn open(
        &self,
        method: &str,
        params: &impl Serialize,
        cancel: &CancelToken,
    ) -> Result<Open, VfsError> {
        self.open_with(method, params, cancel, None)
    }

    fn open_with(
        &self,
        method: &str,
        params: &impl Serialize,
        cancel: &CancelToken,
        interactive: Option<&Arc<Interactive>>,
    ) -> Result<Open, VfsError> {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let params =
            serde_json::to_value(params).map_err(|error| self.broken(&error.to_string()))?;
        let turn = self
            .turn_key()
            .map(|key| Turn::take(&self.shared, key, cancel))
            .transpose()?;
        // It may have been turned off meanwhile.
        if !self.shared.is_enabled(&self.place.plugin) {
            return Err(self.failure(self.error(Problem::TurnedOff), cancel));
        }
        let asker = Arc::new(Asker {
            target: self.clone(),
            interactive: interactive.cloned(),
        });
        let call = self
            .shared
            .host
            .open(&self.place.plugin, method, params, asker, cancel)
            .map_err(|error| self.failure(error, cancel))?;
        Ok(Open {
            call: Some(call),
            turn,
            target: self.clone(),
            cancel: cancel.clone(),
            settles: method == WRITE,
        })
    }

    /// A request with nothing but a result.
    pub(super) fn call(
        &self,
        method: &str,
        params: &impl Serialize,
        cancel: &CancelToken,
    ) -> Result<Value, VfsError> {
        self.open(method, params, cancel)?.result()
    }

    /// [`Target::call`] for a method that may ask the user.
    pub(super) fn call_interactive(
        &self,
        method: &str,
        params: &impl Serialize,
        cancel: &CancelToken,
        interactive: &Arc<Interactive>,
    ) -> Result<Value, VfsError> {
        let result = self
            .open_with(method, params, cancel, Some(interactive))
            .and_then(Open::result);
        if result.is_err() && *lock(&interactive.declined) {
            // The user closed a dialog: nothing to report.
            return Err(VfsError::Cancelled);
        }
        result
    }

    pub(super) fn parse<T: DeserializeOwned>(
        &self,
        method: &str,
        value: Value,
    ) -> Result<T, VfsError> {
        serde_json::from_value(value)
            .map_err(|error| self.broken(&format!("the result of {method}: {error}")))
    }
}

pub(super) fn sign_in_key(place: &PluginPlace) -> String {
    format!(
        "{}/{}/{}",
        place.plugin,
        place.scheme,
        place.connection.as_deref().unwrap_or_default()
    )
}

/// Errors that only [`super::PluginFileSystems::connect`] can do something about.
pub(super) fn needs_user(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::PasswordRequired | ErrorCode::WrongPassword | ErrorCode::QuestionRequired
    )
}

/// An open request, with its turn.
pub(super) struct Open {
    /// Only `None` while it is dropped.
    call: Option<Call>,
    turn: Option<Turn>,
    target: Target,
    cancel: CancelToken,
    /// Dropping it waits until the plugin is done with it.
    settles: bool,
}

impl Open {
    fn with_call<T>(
        &mut self,
        act: impl FnOnce(&mut Call) -> Result<T, PluginError>,
    ) -> Result<T, VfsError> {
        let call = self.call.as_mut().ok_or(VfsError::Cancelled)?;
        act(call).map_err(|error| self.target.failure(error, &self.cancel))
    }

    pub(super) fn next_event(&mut self) -> Result<Option<Event>, VfsError> {
        self.with_call(Call::next_event)
    }

    pub(super) fn send(&mut self, bytes: &[u8]) -> Result<(), VfsError> {
        self.with_call(|call| call.send(bytes))
    }

    pub(super) fn finish_input(&mut self) -> Result<(), VfsError> {
        self.with_call(Call::finish_input)
    }

    pub(super) fn is_answered(&self) -> bool {
        self.call.as_ref().is_none_or(Call::is_answered)
    }

    /// Waits for the result of a method that sends nothing else.
    pub(super) fn result(mut self) -> Result<Value, VfsError> {
        loop {
            match self.next_event()? {
                Some(Event::Done(value)) => return Ok(value),
                Some(Event::Progress(_)) => {}
                Some(Event::Partial(_) | Event::Data(_) | Event::DataEnd) => {
                    return Err(self.target.broken("more than a result was sent"));
                }
                None => return Ok(Value::Null),
            }
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let left = self.call.take().map(Call::abandon);
        // A file must not be written any more, or held open (which keeps it from
        // being removed on Windows), when what the request left is cleaned up. The
        // answer to a cancel is bounded by the cancel time of the host.
        if self.settles
            && let Some(left) = &left
        {
            while !left.is_over() {
                std::thread::sleep(CANCEL_POLL);
            }
        }
        if let Some(turn) = &mut self.turn {
            turn.left = left;
        }
    }
}

/// Whose turn it is with plugins that take one request at a time.
#[derive(Default)]
pub(super) struct Turns {
    state: Mutex<Busy>,
    free: Condvar,
}

#[derive(Default)]
struct Busy {
    taken: HashSet<String>,
    /// The last request was given up; the plugin may still be at work on it.
    left: HashMap<String, Abandoned>,
}

struct Turn {
    shared: Arc<Shared>,
    key: String,
    left: Option<Abandoned>,
}

impl Turn {
    fn take(shared: &Arc<Shared>, key: String, cancel: &CancelToken) -> Result<Self, VfsError> {
        let turns = &shared.turns;
        let mut state = lock(&turns.state);
        loop {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            if state.left.get(&key).is_some_and(Abandoned::is_over) {
                state.left.remove(&key);
            }
            if !state.taken.contains(&key) && !state.left.contains_key(&key) {
                state.taken.insert(key.clone());
                return Ok(Self {
                    shared: Arc::clone(shared),
                    key,
                    left: None,
                });
            }
            state = turns
                .free
                .wait_timeout(state, CANCEL_POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut state = lock(&self.shared.turns.state);
        state.taken.remove(&self.key);
        if let Some(left) = self.left.take().filter(|left| !left.is_over()) {
            state.left.insert(self.key.clone(), left);
        }
        drop(state);
        self.shared.turns.free.notify_all();
    }
}

/// What lcmd knows about the login at a place while it runs.
#[derive(Default)]
pub(super) struct SignIn {
    /// By the key the plugin gave, empty for none.
    passwords: HashMap<String, Password>,
    /// These were refused: the saved one must not be tried over and over, which
    /// could lock the account.
    refused: HashSet<String>,
    /// The user typed these and wants them kept, which has not been done.
    keep: HashSet<String>,
    /// Answers to keep, by question.
    answers: BTreeMap<String, String>,
}

impl SignIn {
    pub(super) fn forget_choices(&mut self) {
        self.answers.clear();
    }

    /// What to keep, once the plugin is connected: also from earlier attempts, whose
    /// passwords it may have used without being connected in the end. One that was
    /// refused is not among them.
    pub(super) fn take_kept(&mut self) -> Connected {
        let passwords = std::mem::take(&mut self.keep)
            .into_iter()
            .filter_map(|key| {
                let password = self.passwords.get(&key)?.clone();
                Some((Some(key).filter(|key| !key.is_empty()), password))
            })
            .collect();
        Connected {
            passwords,
            answers: self.answers.clone(),
        }
    }
}

/// A request during which the user may be asked.
pub(super) struct Interactive {
    pub(super) questions: Arc<dyn Questions>,
    declined: Mutex<bool>,
}

impl Interactive {
    pub(super) fn new(questions: Arc<dyn Questions>) -> Self {
        Self {
            questions,
            declined: Mutex::default(),
        }
    }

    fn decline(&self) -> ErrorReply {
        *lock(&self.declined) = true;
        ErrorReply::cancelled()
    }
}

/// Answers what a plugin asks during a request.
struct Asker {
    target: Target,
    interactive: Option<Arc<Interactive>>,
}

impl Asker {
    fn sign_in<T>(&self, act: impl FnOnce(&mut SignIn) -> T) -> T {
        self.target.sign_in(act)
    }

    /// The password kept under `key`: a known one, or else that the user types.
    fn give(
        &self,
        key: &str,
        prompt: Option<&str>,
        wrong: bool,
        cancel: &CancelToken,
    ) -> Result<Password, ErrorReply> {
        if wrong {
            self.sign_in(|sign_in| {
                sign_in.passwords.remove(key);
                sign_in.keep.remove(key);
                sign_in.refused.insert(key.to_owned());
            });
        } else if let Some(password) = self.target.known_password(key) {
            return Ok(password);
        }
        let Some(interactive) = &self.interactive else {
            let code = if wrong {
                ErrorCode::WrongPassword
            } else {
                ErrorCode::PasswordRequired
            };
            return Err(ErrorReply::new(code, "the user has to be asked"));
        };
        let wrong = wrong || self.sign_in(|sign_in| sign_in.refused.contains(key));
        let question = self.target.password_question(key, prompt, wrong);
        let given = interactive
            .questions
            .password(&question, cancel)
            .ok_or_else(|| interactive.decline())?;
        self.sign_in(|sign_in| {
            sign_in.refused.remove(key);
            sign_in
                .passwords
                .insert(key.to_owned(), given.password.clone());
            if given.remember {
                sign_in.keep.insert(key.to_owned());
            } else {
                sign_in.keep.remove(key);
            }
        });
        Ok(given.password)
    }
}

impl Callbacks for Asker {
    fn password(
        &self,
        params: &PasswordParams,
        cancel: &CancelToken,
    ) -> Result<Password, ErrorReply> {
        let key = params.key.as_deref().unwrap_or_default();
        if key.starts_with(FIELD_KEY) {
            // It would name the password of a field, which has a parameter.
            return Err(ErrorReply::new(
                ErrorCode::InvalidParams,
                "not a valid \"key\"",
            ));
        }
        self.give(key, params.prompt.as_deref(), params.wrong, cancel)
    }

    fn named_password(
        &self,
        params: &PasswordParams,
        cancel: &CancelToken,
    ) -> Result<Password, ErrorReply> {
        let Some(field) = &params.field else {
            return Err(ErrorReply::new(
                ErrorCode::Unsupported,
                "\"of\" is only for commands",
            ));
        };
        // The host knows the fields of all file systems of the plugin, not which
        // one the request is for.
        let (field, key) = form_passwords(&self.target.spec)
            .into_iter()
            .find(|(secret, _)| secret.key == *field)
            .ok_or_else(|| {
                ErrorReply::new(ErrorCode::InvalidParams, "no such secret field here")
            })?;
        let label = clean_text(field.label_in(self.target.shared.host.language()));
        let prompt = params.prompt.as_deref().unwrap_or(&label);
        self.give(
            key.as_deref().unwrap_or_default(),
            Some(prompt),
            params.wrong,
            cancel,
        )
    }

    fn ask(&self, params: &AskParams, cancel: &CancelToken) -> Result<String, ErrorReply> {
        let known = self
            .sign_in(|sign_in| sign_in.answers.get(&params.key).cloned())
            .or_else(|| {
                let place = &self.target.place;
                let saved = self
                    .target
                    .shared
                    .connection(place, place.connection.as_deref()?)?;
                saved.answers.get(&params.key).cloned()
            });
        let offered = |id: &str| params.choices.iter().find(|choice| choice.id == id);
        if let Some(known) = known.filter(|id| offered(id).is_some_and(|choice| choice.remember)) {
            return Ok(known);
        }
        let Some(interactive) = &self.interactive else {
            return Err(ErrorReply::new(
                ErrorCode::QuestionRequired,
                "the user has to be asked",
            ));
        };
        let chosen = interactive.questions.choose(
            &ChoiceQuestion {
                plugin: self.target.plugin_name.clone(),
                place: self.target.place_name.clone(),
                title: params.title.clone(),
                text: params.text.clone(),
                choices: params.choices.clone(),
            },
            cancel,
        );
        let Some(choice) = chosen.as_deref().and_then(offered) else {
            return Err(interactive.decline());
        };
        if choice.remember {
            self.sign_in(|sign_in| {
                sign_in
                    .answers
                    .insert(params.key.clone(), choice.id.clone());
            });
        }
        Ok(choice.id.clone())
    }
}
