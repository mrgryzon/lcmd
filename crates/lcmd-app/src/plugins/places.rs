//! The places of plugins (file systems) in the app: what they are called,
//! opening them, and the questions of a plugin while connecting. The host and
//! the file system are in the parent module.
//!
//! A place is shown as `name:/folder`, with the name of its saved connection
//! (or of the file system), never with the id in its URI. What is typed so is
//! read back ([`parse`]). Passwords go to the keyring or the settings by the
//! same setting and code as those of other locations, never into a location.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::network::{CredentialMode, CredentialStorage, Lookup, NetworkLocation, Secret};
use lcmd_core::plugins::protocol::form::FormReply;
use lcmd_core::plugins::{
    ChoiceQuestion, FormQuestion, GivenPassword, PasswordQuestion, PluginFileSystem, PluginPlace,
    Questions, SavedPassword, field_at_fault,
};
use lcmd_core::secret::Password;
use lcmd_core::vfs::CancelToken;
use lcmd_core::vfs::plugin::is_plugin_uri;
use lcmd_core::{Entry, Location, Msg, PluginsConfig, Side, VfsError};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::form_dialog;
use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill as _, gettext};
use crate::window::LcmdWindow;

/// A name for a place: of a saved connection (`connection`), or of a file
/// system without a form.
struct Named {
    plugin: String,
    scheme: String,
    connection: Option<String>,
    name: String,
}

/// What [`shown`] and [`parse`] know, kept by [`set_names`].
static NAMES: Mutex<Vec<Named>> = Mutex::new(Vec::new());

/// Where the saved passwords of places are, as of the last change of the
/// configuration: read on the threads that ask.
struct Saved {
    locations: Vec<NetworkLocation>,
    key: PathBuf,
}

static SAVED: Mutex<Option<Saved>> = Mutex::new(None);

/// Replaces the names: of the saved `locations`, and of the file systems
/// without a form among `systems`.
pub(super) fn set_names(locations: &[NetworkLocation], systems: &[PluginFileSystem]) {
    let mut names: Vec<Named> = locations
        .iter()
        .filter_map(|location| {
            let place = location.plugin_place()?;
            Some(Named {
                plugin: place.plugin,
                scheme: place.scheme,
                connection: place.connection,
                name: location.display_name(),
            })
        })
        .collect();
    names.extend(
        systems
            .iter()
            .filter(|system| system.spec.fields.is_empty())
            .map(|system| Named {
                plugin: system.plugin.clone(),
                scheme: system.spec.scheme.clone(),
                connection: None,
                name: lcmd_core::plugins::clean_text(&system.label),
            }),
    );
    *NAMES.lock().unwrap_or_else(PoisonError::into_inner) = names;
}

pub(super) fn set_saved(locations: &[NetworkLocation]) {
    *SAVED.lock().unwrap_or_else(PoisonError::into_inner) = Some(Saved {
        locations: locations.to_vec(),
        key: crate::network::credentials::key_path(),
    });
}

/// How the file system looks for a password that was saved.
pub(super) fn saved_password() -> SavedPassword {
    Arc::new(|place: &PluginPlace, key: Option<&str>| {
        let (location, key_path) = {
            let saved = SAVED.lock().unwrap_or_else(PoisonError::into_inner);
            let saved = saved.as_ref()?;
            let location = saved.locations.iter().find(|location| {
                location.credential == CredentialMode::Stored
                    && location
                        .plugin_place()
                        .is_some_and(|own| own.is_with(place))
            })?;
            (location.clone(), saved.key.clone())
        };
        match crate::network::credentials::lookup_blocking(&location, key, key_path) {
            Lookup::Found { secret, .. } => Some(Password::new(secret.expose())),
            _ => None,
        }
    })
}

/// Whether `location` is a place of a plugin (not inside an archive there).
pub(crate) fn is_place(location: &Location) -> bool {
    matches!(location, Location::Remote { uri } if is_plugin_uri(uri))
}

/// The place `name` stands for: a saved one before a file system without a form,
/// and none when there are two of a kind.
fn named<'a>(names: &'a [Named], name: &str) -> Option<&'a Named> {
    let only = |saved: bool| {
        let mut found = names
            .iter()
            .filter(|named| named.name == name && named.connection.is_some() == saved);
        (found.next(), found.next())
    };
    match only(true) {
        (None, _) => match only(false) {
            (found, None) => found,
            _ => None,
        },
        (found, None) => found,
        _ => None,
    }
}

/// The name of the place, when one is known that can be typed: no `:`, `/` or
/// `\`, at least two characters (`C:` is a drive) and only this place.
fn typed_name(place: &PluginPlace) -> Option<String> {
    let names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    let of_system = |named: &Named| named.plugin == place.plugin && named.scheme == place.scheme;
    let name = &names
        .iter()
        .find(|named| of_system(named) && named.connection == place.connection)?
        .name;
    let usable = name.chars().count() >= 2
        && name.trim() == name
        && !name
            .chars()
            .any(|c| matches!(c, ':' | '/' | '\\') || c.is_control())
        && named(&names, name).is_some_and(|named| {
            // A file system without a form has one place, however it was saved.
            of_system(named) && (named.connection == place.connection || place.connection.is_none())
        });
    usable.then(|| name.clone())
}

/// `text` as lcmd shows it: the URI of a place of a plugin with the name of
/// the connection, also in front of the inside of an archive there.
pub(crate) fn shown(text: &str) -> Option<String> {
    if !is_plugin_uri(text) {
        return None;
    }
    let (uri, inside) = match text.split_once('!') {
        Some((uri, inside)) => (uri, Some(inside)),
        None => (text, None),
    };
    let place = PluginPlace::parse(uri)?;
    let mut shown = format!("{}:{}", typed_name(&place)?, place.request_path());
    if let Some(inside) = inside {
        shown.push('!');
        shown.push_str(inside);
    }
    Some(shown)
}

/// `text`, a message, with the places of plugins in it as lcmd shows them.
pub(crate) fn readable(text: &str) -> String {
    let start = format!("{}://", lcmd_core::vfs::plugin::SCHEME);
    let mut parts = text.split(&start);
    let mut readable = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        // A URI has no spaces; a colon after it belongs to the sentence.
        let end = part.find(char::is_whitespace).unwrap_or(part.len());
        let (token, rest) = part.split_at(end);
        let uri = format!("{start}{}", token.trim_end_matches(':'));
        let after = &token[token.trim_end_matches(':').len()..];
        readable.push_str(&shown(&uri).unwrap_or(uri));
        readable.push_str(after);
        readable.push_str(rest);
    }
    readable
}

/// The place typed: its URI, or `name:/folder` as [`shown`] writes it.
pub(crate) fn parse(text: &str) -> Option<Location> {
    if is_plugin_uri(text) {
        // Without a user of its own to lose, as written.
        return PluginPlace::parse(text).map(|place| Location::Remote {
            uri: place.to_uri(),
        });
    }
    let (name, path) = text.split_once(":/")?;
    // `name://…` is a URI of another kind.
    if path.starts_with('/') {
        return None;
    }
    let root = {
        let names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
        let found = named(&names, name)?;
        PluginPlace::root(&found.plugin, &found.scheme, found.connection.as_deref())
    };
    if typed_name(&root).as_deref() != Some(name) {
        return None;
    }
    below(root, path)
}

fn below(mut place: PluginPlace, path: &str) -> Option<Location> {
    for name in path.split('/') {
        match name {
            "" | "." => {}
            ".." => {
                place.path.pop();
            }
            name => place.path.push(name.to_owned()),
        }
    }
    // Refuses names no plugin may have.
    PluginPlace::parse(&place.to_uri()).map(|place| Location::Remote {
        uri: place.to_uri(),
    })
}

/// The folder `text` names inside the place `base` (no leading separator).
pub(crate) fn relative(base: &Location, text: &str) -> Option<Location> {
    below(PluginPlace::of(base)?, text)
}

/// `name` in the folder `base`.
pub(crate) fn child(base: &Location, name: &str) -> Option<Location> {
    PluginPlace::of(base).map(|place| Location::Remote {
        uri: place.child(name).to_uri(),
    })
}

/// The last name of the folder of `uri`, or that of the place at its root:
/// the label of a tab.
pub(crate) fn short_name(uri: &str) -> Option<String> {
    let place = PluginPlace::parse(uri)?;
    match place.path.last() {
        Some(name) => Some(name.clone()),
        None => typed_name(&place),
    }
}

/// Why connecting failed.
struct Failure {
    message: String,
    /// The field of the connection form the plugin blamed.
    field: Option<String>,
}

thread_local! {
    /// The field a plugin blamed the last time a saved location was connected,
    /// by its id, with the message: the form of the location marks it.
    static FAULTS: RefCell<BTreeMap<String, (String, String)>> = const { RefCell::new(BTreeMap::new()) };
}

/// The field to mark in the form of the location `id`, and why.
pub(crate) fn fault(id: &str) -> Option<(String, String)> {
    FAULTS.with_borrow(|faults| faults.get(id).cloned())
}

/// The settings of the location `id` changed: nothing is known of them.
pub(crate) fn forget_fault(id: &str) {
    FAULTS.with_borrow_mut(|faults| faults.remove(id));
}

/// What a plugin is asked about, for the main loop.
enum Message {
    Password(
        PasswordQuestion,
        CancelToken,
        mpsc::Sender<Option<GivenPassword>>,
    ),
    Choice(ChoiceQuestion, CancelToken, mpsc::Sender<Option<String>>),
    Form(
        Box<FormQuestion>,
        CancelToken,
        mpsc::Sender<Option<FormReply>>,
    ),
    Done(Result<Box<Outcome>, Option<Failure>>),
}

struct Outcome {
    /// To keep, by the key the plugin gave.
    passwords: BTreeMap<Option<String>, Password>,
    answers: BTreeMap<String, String>,
    /// The entry of the location, when it is not the root of the place.
    entry: Option<Entry>,
}

struct Asker {
    sender: async_channel::Sender<Message>,
}

impl Questions for Asker {
    fn password(&self, question: &PasswordQuestion, cancel: &CancelToken) -> Option<GivenPassword> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send_blocking(Message::Password(question.clone(), cancel.clone(), reply))
            .ok()?;
        answer.recv().ok()?
    }

    fn choose(&self, question: &ChoiceQuestion, cancel: &CancelToken) -> Option<String> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send_blocking(Message::Choice(question.clone(), cancel.clone(), reply))
            .ok()?;
        answer.recv().ok()?
    }

    fn form(&self, question: &FormQuestion, cancel: &CancelToken) -> Option<FormReply> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send_blocking(Message::Form(
                Box::new(question.clone()),
                cancel.clone(),
                reply,
            ))
            .ok()?;
        answer.recv().ok()?
    }
}

/// Shows `dialog` over `parent` and waits for its response; `cancel` closes it.
async fn respond(
    dialog: &QuestionDialog,
    parent: &gtk::Widget,
    cancel: &CancelToken,
    focus: Option<&gtk::Widget>,
) -> String {
    let (sender, receiver) = async_channel::bounded(1);
    dialog.connect_response(None, move |_, response| {
        let _ = sender.try_send(response.to_owned());
    });
    let weak = dialog.downgrade();
    let token = cancel.clone();
    let watch = glib::timeout_add_local(Duration::from_millis(100), move || {
        if token.is_cancelled()
            && let Some(dialog) = weak.upgrade()
        {
            dialog.respond("cancel");
        }
        glib::ControlFlow::Continue
    });
    if let Some(focus) = focus {
        crate::dialogs::dialog_defaults::initial_focus(dialog, focus);
    }
    if let Some(window) = parent.root().and_downcast::<gtk::Window>() {
        dialog.limit_width(window.width());
    }
    dialog.present(Some(parent));
    let response = receiver.recv().await;
    watch.remove();
    response.unwrap_or_else(|_| "cancel".to_owned())
}

fn plain_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_xalign(0.0);
    label
}

/// The password a plugin asks for; `remember` is the state of the switch,
/// `None` when this one cannot be kept.
async fn ask_password(
    question: &PasswordQuestion,
    body: &str,
    parent: &gtk::Widget,
    cancel: &CancelToken,
    remember: Option<bool>,
    unsaved: bool,
) -> Option<GivenPassword> {
    let dialog = QuestionDialog::new(Some(&gettext("Authentication required")), Some(body));
    dialog.set_widget_name("plugin-password-question");
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    if let Some(prompt) = &question.prompt {
        content.append(&plain_label(prompt));
    }
    if question.wrong {
        content.append(&crate::network::login_warning(
            &crate::network::refused_login_text(false),
        ));
    }
    let entry = gtk::PasswordEntry::new();
    let label = gettext("Password");
    entry.set_placeholder_text(Some(&label));
    entry.update_property(&[gtk::accessible::Property::Label(&label)]);
    entry.set_show_peek_icon(true);
    entry.set_activates_default(true);
    content.append(&entry);
    let switch = gtk::CheckButton::with_label(&gettext("Remember password"));
    switch.set_active(remember.unwrap_or(false));
    switch.set_visible(remember.is_some());
    content.append(&switch);
    if unsaved {
        content.append(&crate::network::unsaved_note());
    }
    dialog.set_extra_child(Some(&content));
    dialog.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("log-in", &gettext("Authenticate")),
    ]);
    dialog.set_response_appearance("log-in", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("log-in"));
    dialog.set_close_response("cancel");
    let response = respond(&dialog, parent, cancel, Some(entry.upcast_ref())).await;
    let password = Password::new(entry.text().as_str());
    entry.set_text("");
    (response == "log-in").then(|| GivenPassword {
        password,
        remember: remember.is_some() && switch.is_active(),
    })
}

/// The question of a plugin with its answers; nothing is suggested.
async fn ask_choice(
    question: &ChoiceQuestion,
    body: &str,
    parent: &gtk::Widget,
    cancel: &CancelToken,
) -> Option<String> {
    // Translators: heading of a question a plugin asks.
    let dialog = QuestionDialog::new(Some(&gettext("A question from a plugin")), Some(body));
    dialog.set_widget_name("plugin-choice-question");
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let title = plain_label(&question.title);
    title.add_css_class("heading");
    content.append(&title);
    if !question.text.is_empty() {
        content.append(&plain_label(&question.text));
    }
    let mut responses = vec![("cancel".to_owned(), gettext("Cancel"))];
    responses.extend(
        question
            .choices
            .iter()
            .enumerate()
            .map(|(index, choice)| (format!("choice-{index}"), choice.label.clone())),
    );
    dialog.add_capped_responses(
        &responses,
        "cancel",
        adw::ResponseAppearance::Default,
        &content,
    );
    dialog.set_extra_child(Some(&content));
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let response = respond(&dialog, parent, cancel, None).await;
    let index: usize = response.strip_prefix("choice-")?.parse().ok()?;
    question.choices.get(index).map(|choice| choice.id.clone())
}

/// The saved location of the connection of `location`.
fn saved_location(window: &LcmdWindow, location: &Location) -> Option<NetworkLocation> {
    let place = PluginPlace::of(location)?;
    window
        .config_snapshot()
        .network
        .locations
        .into_iter()
        .find(|saved| saved.plugin_place().is_some_and(|own| own.is_with(&place)))
}

/// Keeps what the user answered while `location` was connected.
fn keep(window: &LcmdWindow, location: &Location, outcome: &Outcome) {
    let Some(place) = PluginPlace::of(location) else {
        return;
    };
    let mut locations = window.config_snapshot().network.locations;
    let Some(saved) = locations
        .iter_mut()
        .find(|saved| saved.plugin_place().is_some_and(|own| own.is_with(&place)))
    else {
        return;
    };
    let secrets: Vec<(Option<String>, Secret)> = outcome
        .passwords
        .iter()
        .filter_map(|(key, password)| {
            let text = std::str::from_utf8(password.as_bytes()).ok()?;
            Some((key.clone(), Secret::new(text)))
        })
        .collect();
    let mut changed = false;
    if !secrets.is_empty() && saved.credential != CredentialMode::Stored {
        saved.credential = CredentialMode::Stored;
        changed = true;
    }
    for (key, answer) in &outcome.answers {
        changed |= saved.answers.insert(key.clone(), answer.clone()).as_ref() != Some(answer);
    }
    let id = saved.id.clone();
    if changed && let Err(message) = window.save_config_setting("network.locations", &locations) {
        window.show_setting_error(&message);
        return;
    }
    if secrets.is_empty() {
        return;
    }
    let window = window.clone();
    glib::spawn_future_local(async move {
        // One after the other: each changes the location.
        for (key, secret) in secrets {
            let saved =
                crate::network::credentials::save_for(&window, &id, key.as_deref(), secret).await;
            if let Err(message) = saved {
                // Translators: {message} is the reason, a sentence.
                window.show_setting_error(
                    &gettext("The password was not saved: {message}")
                        .fill(&[("message", &message)]),
                );
            }
        }
    });
}

/// Dialogs over `window` for what a plugin asks outside of a place, with these
/// sentences about who asks. Nothing is kept.
pub(super) fn questions(
    window: &LcmdWindow,
    password_body: String,
    choice_body: String,
) -> Arc<dyn Questions> {
    let (sender, receiver) = async_channel::unbounded::<Message>();
    let weak = window.downgrade();
    glib::spawn_future_local(async move {
        // Ends when the job that asks is gone.
        while let Ok(message) = receiver.recv().await {
            let Some(window) = weak.upgrade() else {
                return;
            };
            let parent: gtk::Widget = window.clone().upcast();
            match message {
                Message::Password(question, cancel, reply) => {
                    let answer =
                        ask_password(&question, &password_body, &parent, &cancel, None, false)
                            .await;
                    let _ = reply.send(answer);
                }
                Message::Choice(question, cancel, reply) => {
                    let answer = ask_choice(&question, &choice_body, &parent, &cancel).await;
                    let _ = reply.send(answer);
                }
                Message::Form(question, cancel, reply) => {
                    let _ = reply.send(form_dialog::show(&question, &window, &cancel).await);
                }
                Message::Done(_) => return,
            }
        }
    });
    Arc::new(Asker { sender })
}

/// Connects to the place of `location`, asking over `parent` what the plugin
/// asks. `done` gets the entry of the location when it is not the root, or why
/// it failed (`None`: the user declined).
pub(crate) fn connect(
    window: &LcmdWindow,
    parent: &impl IsA<gtk::Widget>,
    location: Location,
    done: impl FnOnce(Result<Option<Entry>, Option<String>>) + 'static,
) {
    let systems = super::systems(&window.config_snapshot().plugins);
    let registry = window.registry();
    let (sender, receiver) = async_channel::unbounded::<Message>();
    let asker = Arc::new(Asker {
        sender: sender.clone(),
    });
    let worker_location = location.clone();
    std::thread::spawn(move || {
        let cancel = CancelToken::default();
        let result = match systems.connect(&worker_location, asker, &cancel) {
            Ok(connected) => {
                let below = PluginPlace::of(&worker_location).is_some_and(|p| !p.path.is_empty());
                let entry = below
                    .then(|| {
                        registry
                            .resolve(&worker_location)
                            .stat(&worker_location)
                            .ok()
                    })
                    .flatten();
                Ok(Box::new(Outcome {
                    passwords: connected.passwords,
                    answers: connected.answers,
                    entry,
                }))
            }
            Err(VfsError::Cancelled) => Err(None),
            Err(error) => {
                let vfs = registry.resolve(&worker_location);
                let message = lcmd_core::vfs::error_message(vfs.as_ref(), &worker_location, &error);
                Err(Some(Failure {
                    message: readable(&message),
                    field: field_at_fault(&error).map(str::to_owned),
                }))
            }
        };
        let _ = sender.send_blocking(Message::Done(result));
    });
    let window = window.clone();
    let parent: gtk::Widget = parent.as_ref().clone();
    glib::spawn_future_local(async move {
        while let Ok(message) = receiver.recv().await {
            match message {
                Message::Password(question, cancel, reply) => {
                    let saved = saved_location(&window, &location);
                    let storage = window.config_snapshot().network.credential_storage;
                    let storing = storage != CredentialStorage::Never;
                    let unsaved = storing && saved.is_none();
                    let switch = saved
                        .filter(|_| storing)
                        .filter(|saved| saved.can_keep_password(question.key.as_deref()))
                        .map(|saved| saved.credential == CredentialMode::Stored);
                    // Translators: {plugin} is the name of a plugin, {place} that of a server or place.
                    let body = gettext("The plugin “{plugin}” asks for the password of “{place}”.")
                        .fill(&[("plugin", &question.plugin), ("place", &question.place)]);
                    let answer =
                        ask_password(&question, &body, &parent, &cancel, switch, unsaved).await;
                    let _ = reply.send(answer);
                }
                Message::Choice(question, cancel, reply) => {
                    // Translators: {plugin} is the name of a plugin, {place} that of a server or place.
                    let body = gettext("The plugin “{plugin}” asks about “{place}”.")
                        .fill(&[("plugin", &question.plugin), ("place", &question.place)]);
                    let _ = reply.send(ask_choice(&question, &body, &parent, &cancel).await);
                }
                // Only commands show forms.
                Message::Form(_, _, reply) => {
                    let _ = reply.send(None);
                }
                Message::Done(Ok(outcome)) => {
                    if let Some(saved) = saved_location(&window, &location) {
                        forget_fault(&saved.id);
                    }
                    keep(&window, &location, &outcome);
                    done(Ok(outcome.entry));
                    return;
                }
                Message::Done(Err(failure)) => {
                    if let (Some(saved), Some(failure)) =
                        (saved_location(&window, &location), &failure)
                    {
                        forget_fault(&saved.id);
                        if let Some(field) = &failure.field {
                            let fault = (field.clone(), failure.message.clone());
                            FAULTS.with_borrow_mut(|faults| faults.insert(saved.id, fault));
                        }
                    }
                    done(Err(failure.map(|failure| failure.message)));
                    return;
                }
            }
        }
    });
}

/// Opens `location`, a place of a plugin, in `side`'s panel once it is
/// connected; the panel stays where it is when the user declines.
pub(crate) fn open(window: &LcmdWindow, side: Side, location: &Location) {
    let weak = window.downgrade();
    let target = location.clone();
    let name = shown(&location.to_string()).unwrap_or_else(|| location.to_string());
    connect(window, window, location.clone(), move |result| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        match result {
            Ok(entry) => {
                window.dispatch(Msg::SwitchActiveTo(side));
                let file = entry.filter(|entry| !entry.is_dir_like());
                match file
                    .as_ref()
                    .and_then(|_| lcmd_core::parent_location(&target))
                {
                    Some(folder) => {
                        window.dispatch(Msg::Navigate(folder));
                        window.select_location_when_loaded(side, target);
                    }
                    None => window.dispatch(Msg::Navigate(target)),
                }
                window.panel(side).focus_list();
            }
            Err(None) => {}
            // Translators: {name} is a location name, {message} the reason.
            Err(Some(message)) => window.show_setting_error(
                &gettext("{name}: {message}").fill(&[("name", &name), ("message", &message)]),
            ),
        }
    });
}

/// The saved location `location` in `side`'s panel.
pub(crate) fn open_location(window: &LcmdWindow, side: Side, location: &NetworkLocation) {
    let uri = location.mount_uri();
    open(window, side, &Location::Remote { uri });
}

/// The Retry of a panel that shows a place: connects again; `false` for other
/// panels.
pub(crate) fn reconnect(window: &LcmdWindow, side: Side, done: impl FnOnce() + 'static) -> bool {
    let location = window.location(side);
    if !is_place(&location) {
        return false;
    }
    let weak = window.downgrade();
    let name = shown(&location.to_string()).unwrap_or_else(|| location.to_string());
    connect(window, window, location, move |result| match result {
        Ok(_) => done(),
        Err(None) => {}
        Err(Some(message)) => {
            if let Some(window) = weak.upgrade() {
                // Translators: {name} is a location name, {message} the reason.
                window.show_setting_error(
                    &gettext("{name}: {message}").fill(&[("name", &name), ("message", &message)]),
                );
            }
        }
    });
    true
}

/// Forgets the passwords and answers lcmd holds for a saved location, after
/// its password was changed or removed.
pub(crate) fn forget(location: &NetworkLocation) {
    if let (Some(systems), Some(place)) = (super::made_systems(), location.plugin_place()) {
        systems.forget_answers(&place);
    }
}

/// Forgets the answers to a plugin's questions lcmd holds for a saved
/// location, after the saved ones were removed.
pub(crate) fn forget_choices(location: &NetworkLocation) {
    if let (Some(systems), Some(place)) = (super::made_systems(), location.plugin_place()) {
        systems.forget_choices(&place);
    }
}

/// Why the saved location of a plugin cannot be used now.
pub(crate) fn problem(location: &NetworkLocation, config: &PluginsConfig) -> Option<String> {
    let place = location.plugin_place()?;
    let found = super::found(config);
    let Some((plugin, _)) = found.iter().find(|(plugin, _)| plugin.id == place.plugin) else {
        // Translators: {plugin} is the id of a plugin.
        return Some(
            gettext("The plugin “{plugin}” is not installed").fill(&[("plugin", &place.plugin)]),
        );
    };
    let name = lcmd_core::plugins::clean_text(&plugin.name(&super::language()));
    if !config.is_on(plugin) {
        // Translators: {plugin} is the name of a plugin.
        return Some(gettext("The plugin “{plugin}” is off").fill(&[("plugin", &name)]));
    }
    let known = super::available(config)
        .iter()
        .any(|system| system.plugin == place.plugin && system.spec.scheme == place.scheme);
    // Translators: {plugin} is the name of a plugin.
    (!known).then(|| gettext("The plugin “{plugin}” cannot be used").fill(&[("plugin", &name)]))
}

/// What a row of a saved place says instead of the URI: the file system and
/// the plugin.
pub(crate) fn kind_text(location: &NetworkLocation, config: &PluginsConfig) -> Option<String> {
    let place = location.plugin_place()?;
    super::available(config)
        .into_iter()
        .find(|system| system.plugin == place.plugin && system.spec.scheme == place.scheme)
        .map(|system| system_title(&system))
}

/// `label (plugin)`, as a kind of location is offered.
pub(crate) fn system_title(system: &PluginFileSystem) -> String {
    // Translators: {label} is a kind of server or place a plugin adds, {plugin} the plugin's name.
    gettext("{label} ({plugin})").fill(&[
        ("label", &lcmd_core::plugins::clean_text(&system.label)),
        (
            "plugin",
            &lcmd_core::plugins::clean_text(&system.plugin_name),
        ),
    ])
}
