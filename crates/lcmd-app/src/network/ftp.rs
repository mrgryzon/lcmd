//! The built-in FTP and FTPS client (crate `lcmd-ftp`) in the app.
//!
//! Where `GVfs` does not serve them (Windows, or Linux without its backend)
//! `ftp://`, `ftps://` and `ftpis://` locations always use the built-in
//! client; elsewhere it replaces `GVfs` for them when the setting
//! `network.ftp_builtin` is on. One [`FtpVfs`] serves the whole process.
//!
//! Connecting happens here, on a worker thread: the client's questions (a
//! certificate the system does not trust, a password) are answered with
//! dialogs (see [`crate::network::builtin`]). A certificate trusted for good
//! is stored with the saved location at once, as the login may still fail or be
//! given up, and the question does not come again. Before a password crosses the network
//! unencrypted the user is told, once per server.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gtk::prelude::*;
use lcmd_core::VfsRegistry;
use lcmd_core::network::{CredentialMode, NetworkLocation, name_code_page};
use lcmd_ftp::{
    Answer, CertificateInfo, ConnKey, ConnectError, Connected, Fingerprint, FtpUri, FtpVfs, Login,
    NameEncoding, Options, Prompt, Prompter, Security,
};

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill, gettext};
use crate::network::builtin::{self, ChannelPrompter};
use crate::network::sftp::{PasswordDialog, password_dialog};
use crate::network::ssh;
use crate::network::{AuthPlan, CapturedLogin, MountFailure, StoredLogin};
use crate::window::LcmdWindow;

static BACKEND: OnceLock<Option<FtpVfs>> = OnceLock::new();
/// The FTP schemes that go to the built-in client (see [`chosen`]).
static ACTIVE: AtomicU8 = AtomicU8::new(if cfg!(windows) { u8::MAX } else { 0 });
/// The saved locations, for connections the app did not make itself.
static LOCATIONS: Mutex<Vec<NetworkLocation>> = Mutex::new(Vec::new());
/// The servers the user was told about that the password is not encrypted.
static TOLD_UNENCRYPTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// The servers the user was told about that FTPS works with.
static TOLD_TLS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The process-wide backend (`None` when its runtime could not start).
pub fn backend() -> Option<&'static FtpVfs> {
    BACKEND
        .get_or_init(|| {
            let backend = FtpVfs::new(Options::default()).ok()?;
            backend.set_login_source(|key| {
                saved_for(key).map_or_else(Login::default, |location| login_for(&location))
            });
            Some(backend)
        })
        .as_ref()
}

/// Whether FTP locations use the built-in client.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire) != 0 && backend().is_some()
}

/// Whether `uri` is an FTP or FTPS address the built-in client serves now.
pub fn handles(uri: &str) -> bool {
    uri.split_once("://")
        .is_some_and(|(scheme, _)| serves(scheme))
}

/// Whether the built-in client serves addresses of `scheme` now.
fn serves(scheme: &str) -> bool {
    let active = ACTIVE.load(Ordering::Acquire);
    backend().is_some()
        && FtpVfs::schemes()
            .iter()
            .enumerate()
            .any(|(index, known)| active & (1 << index) != 0 && scheme.eq_ignore_ascii_case(known))
}

/// The schemes `config` and what `GVfs` serves give to the built-in client, a
/// bit for each of [`FtpVfs::schemes`].
fn chosen(config: &lcmd_core::Config) -> u8 {
    FtpVfs::schemes()
        .iter()
        .enumerate()
        .filter(|(_, scheme)| {
            let gvfs = crate::network::gvfs_serves(scheme);
            config.network.ftp_builtin_active(gvfs)
        })
        .fold(0, |bits, (index, _)| bits | (1 << index))
}

/// Routes the FTP schemes of `registry` to the built-in client while it is
/// active (the setting can change later: see [`apply_setting`]).
pub fn install(registry: &Arc<VfsRegistry>, config: &lcmd_core::Config) {
    ACTIVE.store(chosen(config), Ordering::Release);
    set_locations(&config.network.locations);
    builtin::remember_registry(registry);
    route(registry);
}

fn route(registry: &VfsRegistry) {
    for scheme in FtpVfs::schemes() {
        match backend().filter(|_| serves(scheme)) {
            Some(backend) => {
                registry.register_scheme(scheme, Arc::new(backend.clone()));
            }
            None => {
                registry.unregister_scheme(scheme);
            }
        }
    }
}

/// Applies a changed `network.ftp_builtin` to every registry: new connections
/// use the client chosen now.
pub fn apply_setting(config: &lcmd_core::Config) {
    let was = active();
    ACTIVE.store(chosen(config), Ordering::Release);
    set_locations(&config.network.locations);
    for registry in &builtin::registries() {
        route(registry);
    }
    if was
        && !active()
        && let Some(backend) = backend()
    {
        // Nothing uses the built-in connections any more.
        let backend = backend.clone();
        gio::spawn_blocking(move || backend.disconnect_all());
    }
}

/// Takes the saved locations (at start-up and whenever they change).
pub(crate) fn set_locations(locations: &[NetworkLocation]) {
    *lock(&LOCATIONS) = locations.to_vec();
}

/// The saved location of the connection `key`.
fn saved_for(key: &ConnKey) -> Option<NetworkLocation> {
    lock(&LOCATIONS)
        .iter()
        .find(|location| FtpUri::parse(&location_uri(location)).is_some_and(|uri| uri.key == *key))
        .cloned()
}

/// The address a saved location is opened at with the built-in client: its
/// URI with its user name (the connection is per user), which an anonymous
/// location has none of.
pub fn location_uri(location: &NetworkLocation) -> String {
    match location.username.as_deref() {
        Some(user) if !user.is_empty() && location.credential != CredentialMode::Anonymous => {
            lcmd_core::network::uri_with_user(&location.uri, user)
        }
        _ => location.uri.clone(),
    }
}

/// How `location` logs in, without its password.
pub(crate) fn login_for(location: &NetworkLocation) -> Login {
    let anonymous = location.credential == CredentialMode::Anonymous;
    Login {
        user: location
            .username
            .clone()
            .filter(|user| !user.is_empty() && !anonymous),
        password: None,
        trusted_certificate: location
            .trusted_certificate
            .as_deref()
            .and_then(Fingerprint::parse),
        encoding: location
            .name_encoding
            .as_deref()
            .and_then(name_code_page)
            .map_or_else(NameEncoding::default, NameEncoding::Always),
    }
}

/// Whether the built-in client has an open connection to the server of `uri`.
pub fn is_connected(uri: &str) -> bool {
    backend().is_some_and(|backend| backend.is_connected(uri))
}

/// Closes the connections of `location` and forgets what was typed for them:
/// its password, user, certificate or address changed or was removed.
pub(crate) fn forget(location: &NetworkLocation) {
    if let Some(Some(backend)) = BACKEND.get() {
        backend.forget(&location_uri(location));
    }
}

/// Closes every connection (the application quits).
pub(crate) fn disconnect_all() {
    if let Some(Some(backend)) = BACKEND.get() {
        backend.disconnect_all();
    }
}

impl Prompter for ChannelPrompter<Prompt, Answer> {
    fn ask(&self, prompt: Prompt) -> Answer {
        self.request(prompt).unwrap_or(Answer::Cancel)
    }
}

/// The server of `uri` for the lists of what the user was told.
fn server_of(uri: &str) -> String {
    FtpUri::parse(uri).map_or_else(
        || uri.to_owned(),
        |uri| format!("{}:{}", uri.key.host, uri.key.port_or_default()),
    )
}

/// The sentence about a password that is not encrypted.
pub(crate) fn unencrypted_note() -> String {
    gettext("FTP is not encrypted: the password and the files can be read on the way.")
}

fn tls_offered_note() -> String {
    gettext(
        "This server also offers FTPS, which encrypts them: change the protocol to FTPS to use it.",
    )
}

/// What one connection asks with and learns.
struct Asker {
    window: LcmdWindow,
    parent: gtk::Widget,
    plan: Rc<AuthPlan>,
    server: String,
    /// The id of the saved location: a certificate can be trusted for good.
    saved: Option<String>,
    /// Set for a connection whose location is to be saved: the certificate
    /// trusted for good is left here, and stored only with the location.
    on_save: Option<TrustedOnSave>,
    /// A password was typed in this connection.
    typed: Cell<bool>,
    cancel: gio::Cancellable,
}

impl Asker {
    async fn respond(&self, dialog: &QuestionDialog, focus: Option<&gtk::Widget>) -> String {
        builtin::respond(&self.parent, &self.cancel, dialog, "cancel", focus).await
    }

    async fn answer(&self, prompt: Prompt) -> Answer {
        if self.cancel.is_cancelled() {
            return Answer::Cancel;
        }
        match prompt {
            Prompt::Certificate {
                host,
                certificate,
                changed_from,
            } => {
                let keeps = self.saved.is_some() || self.on_save.is_some();
                let dialog = certificate_dialog(&host, &certificate, changed_from, keeps);
                match self.respond(&dialog, None).await.as_str() {
                    "once" => {
                        // The latest answer counts.
                        if let Some(on_save) = &self.on_save {
                            on_save.take();
                        }
                        Answer::Trust
                    }
                    "always" => {
                        if let Some(id) = &self.saved {
                            trust(&self.window, id, &self.server, certificate.fingerprint);
                        }
                        if let Some(on_save) = &self.on_save {
                            let chosen = (self.server.clone(), certificate.fingerprint);
                            on_save.replace(Some(chosen));
                        }
                        Answer::Trust
                    }
                    _ => Answer::Cancel,
                }
            }
            Prompt::Password {
                user,
                host,
                retry,
                encrypted,
                tls_offered,
                message,
            } => {
                let mut notices = Vec::new();
                if retry {
                    notices.push(crate::network::refused_login_text(false));
                }
                if let Some(message) = message {
                    // Translators: {message} is the answer of an FTP server.
                    notices
                        .push(gettext("The server said: {message}").fill(&[("message", &message)]));
                }
                notices.extend(self.plan.notice.clone());
                if !encrypted {
                    lock(&TOLD_UNENCRYPTED).insert(self.server.clone());
                    notices.push(unencrypted_note());
                    if tls_offered {
                        lock(&TOLD_TLS).insert(self.server.clone());
                        notices.push(tls_offered_note());
                    }
                }
                let notices: Vec<Option<String>> = notices.into_iter().map(Some).collect();
                let PasswordDialog {
                    dialog,
                    entry,
                    remember,
                } = password_dialog(&user, &host, &notices, self.plan.remember_switch);
                if self.plan.unsaved
                    && let Some(content) = dialog.extra_child().and_downcast::<gtk::Box>()
                {
                    content.append(&crate::network::unsaved_note());
                }
                let response = self.respond(&dialog, Some(entry.upcast_ref())).await;
                let secret = lcmd_core::network::Secret::new(entry.text().as_str());
                entry.set_text("");
                if response != "log-in" {
                    return Answer::Cancel;
                }
                self.typed.set(true);
                // Saved after the login worked, never before.
                *self.plan.captured.borrow_mut() = Some(CapturedLogin {
                    username: None,
                    secret: Some(secret.clone()),
                    anonymous: false,
                    remember: remember.is_visible() && remember.is_active(),
                });
                Answer::Secret(secret)
            }
        }
    }

    /// Before a saved password is sent over plain FTP: says so, once per
    /// server.
    async fn warn_unencrypted(&self, host: &str) -> bool {
        if lock(&TOLD_UNENCRYPTED).contains(&self.server) {
            return true;
        }
        let dialog = unencrypted_dialog(host);
        let send = self.respond(&dialog, None).await == "connect";
        if send {
            lock(&TOLD_UNENCRYPTED).insert(self.server.clone());
        }
        send
    }

    /// Explains why the connection failed (a dialog for what needs more than
    /// a line).
    fn explain(&self, error: ConnectError, name: &str) -> MountFailure {
        match error {
            ConnectError::Cancelled | ConnectError::CertificateRefused => MountFailure::Cancelled,
            ConnectError::TimedOut => MountFailure::TimedOut,
            ConnectError::LoginRefused { tls_offered, .. } => {
                let mut text = error.to_string();
                if tls_offered {
                    text.push('\n');
                    text.push_str(&gettext(
                        "The server offers FTPS; it may let nobody in without it.",
                    ));
                }
                ssh::show_refused_login(&self.parent, name, &text);
                MountFailure::Explained(text)
            }
            error @ ConnectError::CertificateRevoked { .. } => {
                let text = error.to_string();
                ssh::show_refused_login(&self.parent, name, &text);
                MountFailure::Explained(text)
            }
            error => MountFailure::Failed(error.to_string()),
        }
    }
}

/// The question before a saved password goes over plain FTP.
pub(crate) fn unencrypted_dialog(host: &str) -> QuestionDialog {
    // Translators: {host} is a server.
    let heading = gettext("Send the password to {host} unencrypted?").fill(&[("host", &host)]);
    let dialog = QuestionDialog::new(Some(&heading), Some(&unencrypted_note()));
    dialog.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("connect", &gettext("Connect")),
    ]);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog
}

fn date(time: Option<SystemTime>) -> Option<String> {
    let seconds = time?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let seconds = i64::try_from(seconds).ok()?;
    crate::appearance::date_format::format_unix(seconds)
}

/// Appends `value` (chosen by the server: plain text) under its caption.
fn fact(content: &gtk::Box, caption: &str, value: &str, monospace: bool) {
    if value.is_empty() {
        return;
    }
    let group = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let title = gtk::Label::new(Some(caption));
    title.set_xalign(0.0);
    title.set_wrap(true);
    title.add_css_class("heading");
    let text = gtk::Label::new(Some(value));
    text.set_xalign(0.0);
    text.set_wrap(true);
    text.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    text.set_selectable(true);
    if monospace {
        text.set_wrap_mode(gtk::pango::WrapMode::Char);
        text.add_css_class("monospace");
    }
    text.update_relation(&[gtk::accessible::Relation::LabelledBy(&[title.upcast_ref()])]);
    group.append(&title);
    group.append(&text);
    content.append(&group);
}

/// The question about a certificate the system does not trust. Refusing is
/// the default; `always` offers to store it.
pub(crate) fn certificate_dialog(
    host: &str,
    certificate: &CertificateInfo,
    changed_from: Option<Fingerprint>,
    always: bool,
) -> QuestionDialog {
    let changed = changed_from.is_some_and(|old| old != certificate.fingerprint);
    let (heading, body) = if changed {
        (
            // Translators: {host} is a server.
            gettext("The certificate of {host} has changed").fill(&[("host", &host)]),
            gettext(
                "This is not the certificate you trusted before. The server may have a new one, \
                 or somebody between you and the server may be pretending to be it and could \
                 read your password and files. Nothing secret was sent yet. Trust it only if you \
                 know why it changed.",
            ),
        )
    } else {
        (
            // Translators: {host} is a server.
            gettext("Trust the certificate of {host}?").fill(&[("host", &host)]),
            gettext(
                "The system does not trust this certificate, so lcmd cannot tell whether this is \
                 really the server. Nothing secret was sent yet.",
            ),
        )
    };
    let dialog = QuestionDialog::new(Some(&heading), Some(&body));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    for problem in &certificate.problems {
        content.append(&ssh::warning_label(&problem.translated()));
    }
    fact(&content, &gettext("Holder"), &certificate.subject, false);
    fact(&content, &gettext("Issued by"), &certificate.issuer, false);
    fact(
        &content,
        // Translators: the host names a certificate is made for.
        &gettext("Names"),
        &certificate.names.join(", "),
        false,
    );
    let validity = match (date(certificate.not_before), date(certificate.not_after)) {
        // Translators: {from} and {to} are dates.
        (Some(from), Some(to)) => gettext("{from} to {to}").fill(&[("from", &from), ("to", &to)]),
        _ => String::new(),
    };
    fact(&content, &gettext("Valid"), &validity, false);
    fact(
        &content,
        &gettext("SHA-256 fingerprint"),
        &certificate.fingerprint.to_string(),
        true,
    );
    if let Some(old) = changed_from.filter(|_| changed) {
        fact(
            &content,
            &gettext("Fingerprint trusted before"),
            &old.to_string(),
            true,
        );
    }
    dialog.set_extra_child(Some(&content));
    dialog.add_response("cancel", &gettext("Cancel"));
    dialog.add_response("once", &gettext("Trust once"));
    if always {
        dialog.add_response("always", &gettext("Always trust"));
    }
    // Enter and Escape refuse: never a default "accept".
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog
}

/// Stores a certificate trusted for good with the saved location `id`, if that
/// still leads to `server` (as [`server_of`] writes it).
fn trust(window: &LcmdWindow, id: &str, server: &str, certificate: Fingerprint) {
    let mut locations = window.config_snapshot().network.locations;
    let Some(location) = locations
        .iter_mut()
        .find(|item| item.id == id && server_of(&item.uri) == server)
    else {
        return;
    };
    location.trusted_certificate = Some(certificate.to_string());
    if let Err(message) = window.save_config_setting("network.locations", &locations) {
        window.show_setting_error(&message);
    }
}

/// The certificate the user chose to trust for good while connecting to a
/// location that is not saved yet, and its server (`host:port`); see
/// [`connect_uri`].
pub(crate) type TrustedOnSave = Rc<RefCell<Option<(String, Fingerprint)>>>;

/// The certificate in `trusted` if it was chosen for the server of `uri`.
pub(crate) fn trusted_for(trusted: &TrustedOnSave, uri: &str) -> Option<Fingerprint> {
    let server = server_of(uri);
    trusted
        .borrow()
        .as_ref()
        .filter(|(chosen, _)| *chosen == server)
        .map(|(_, certificate)| *certificate)
}

/// Where a certificate trusted for good goes: without either, it cannot be.
#[derive(Default)]
struct Keep {
    /// The id of the saved location.
    saved: Option<String>,
    on_save: Option<TrustedOnSave>,
}

/// Connects the built-in client to the server of `uri` with `login`,
/// answering its questions with dialogs over `parent`. `plan` holds the saved
/// login and receives a typed password (saved by the caller once the
/// connection worked); `keep` says where a trusted certificate is stored.
async fn connect(
    window: &LcmdWindow,
    parent: &gtk::Widget,
    uri: &str,
    login: Login,
    plan: Rc<AuthPlan>,
    keep: Keep,
    cancel: &gio::Cancellable,
) -> Result<Connected, MountFailure> {
    let Some(backend) = backend() else {
        return Err(MountFailure::Failed(gettext(
            "The built-in FTP client is not available.",
        )));
    };
    let Some(parsed) = FtpUri::parse(uri) else {
        return Err(MountFailure::Failed(ConnectError::NotAnAddress.to_string()));
    };
    let timeout = window
        .config_snapshot()
        .network
        .connect_timeout_seconds
        .max(1);
    backend.set_options(Options {
        connect_timeout: Duration::from_secs(u64::from(timeout)),
        ..Options::default()
    });
    let asker = Rc::new(Asker {
        window: window.clone(),
        parent: parent.clone(),
        plan,
        server: server_of(uri),
        saved: keep.saved,
        on_save: keep.on_save,
        typed: Cell::new(false),
        cancel: cancel.clone(),
    });
    let host = parsed.key.display_host();
    let unencrypted = parsed.key.security == Security::Plain;
    let had_password = login.password.is_some();
    if unencrypted && had_password && !asker.warn_unencrypted(&host).await {
        return Err(MountFailure::Cancelled);
    }
    let worker_uri = uri.to_owned();
    let worker_backend = backend.clone();
    let answering = asker.clone();
    let result = builtin::run_with_questions(
        cancel,
        async move |prompt| answering.answer(prompt).await,
        move |prompter: Arc<ChannelPrompter<Prompt, Answer>>, token| {
            worker_backend.connect(&worker_uri, login, prompter, token)
        },
    )
    .await;
    match result {
        Some(Ok(connected)) => {
            if connected.tls_offered
                && (had_password || asker.typed.get())
                && lock(&TOLD_TLS).insert(asker.server.clone())
            {
                // Translators: {host} is a server.
                let text = gettext(
                    "The password went to {host} unencrypted. The server also offers FTPS.",
                )
                .fill(&[("host", &host)]);
                asker
                    .window
                    .notify(crate::window::notice::Notice::new(&text));
            }
            Ok(connected)
        }
        Some(Err(error)) => Err(asker.explain(error, &host)),
        None => Err(MountFailure::Failed(gettext(
            "The built-in FTP client stopped unexpectedly.",
        ))),
    }
}

/// [`crate::network::mount_location`] with the built-in client: connects to
/// `location` with its saved login, asking over `parent` when needed. On
/// success a password entered with "Remember password" is saved.
pub fn mount_location(
    window: &LcmdWindow,
    parent: &gtk::Widget,
    location: &NetworkLocation,
    done: impl FnOnce(Result<(), MountFailure>) + 'static,
) -> gio::Cancellable {
    let cancel = gio::Cancellable::new();
    let window = window.clone();
    let parent = parent.clone();
    let location = location.clone();
    let task_cancel = cancel.clone();
    glib::spawn_future_local(async move {
        let plan = Rc::new(crate::network::auth_plan(&window, &location).await);
        if task_cancel.is_cancelled() {
            done(Err(MountFailure::Cancelled));
            return;
        }
        let uri = location_uri(&location);
        // An open connection serves (a Retry after another error).
        if is_connected(&uri) {
            done(Ok(()));
            return;
        }
        // The settings are the saved ones: a Retry of a folder that is not
        // saved builds a location of its own.
        let saved = window
            .config_snapshot()
            .network
            .locations
            .iter()
            .any(|item| item.id == location.id);
        let mut login = login_for(&location);
        if let Some(StoredLogin::Password { secret, .. }) = &plan.stored {
            login.password = Some(secret.clone());
        }
        let result = connect(
            &window,
            &parent,
            &uri,
            login,
            plan.clone(),
            Keep {
                saved: saved.then(|| location.id.clone()),
                on_save: None,
            },
            &task_cancel,
        )
        .await;
        if result.is_ok() {
            crate::network::remember_login(&window, &location, &plan);
        }
        done(result.map(|_| ()));
    });
    cancel
}

/// Connects to `uri` typed in the Connect to server dialog (`parent`): `done`
/// gets the password the user typed (for saving the location) or why it
/// failed. A certificate can be trusted for good when a saved location of the
/// server exists, or with `on_save` when this one is to be saved: the caller
/// stores what is left there with the location.
pub fn connect_uri(
    window: &LcmdWindow,
    parent: &gtk::Widget,
    uri: &str,
    cancel: &gio::Cancellable,
    on_save: Option<TrustedOnSave>,
    done: impl FnOnce(Result<Option<CapturedLogin>, MountFailure>) + 'static,
) {
    let window = window.clone();
    let parent = parent.clone();
    let uri = uri.to_owned();
    let cancel = cancel.clone();
    glib::spawn_future_local(async move {
        let plan = Rc::new(AuthPlan::default());
        // What a saved location of this server says about it still holds.
        let saved = FtpUri::parse(&uri).and_then(|parsed| saved_for(&parsed.key));
        let login = saved.as_ref().map_or_else(Login::default, login_for);
        let keep = Keep {
            saved: saved.map(|location| location.id),
            on_save,
        };
        let result = connect(&window, &parent, &uri, login, plan.clone(), keep, &cancel).await;
        done(result.map(|_| plan.captured.borrow_mut().take()));
    });
}
