//! The built-in SFTP client (crate `lcmd-sftp`) in the app.
//!
//! Where `GVfs` does not serve SFTP (Windows, or Linux without its backend)
//! `sftp://` locations always use the built-in client; elsewhere it replaces
//! `GVfs` for SFTP when the setting `network.sftp_builtin` is on. One [`SftpVfs`] serves the whole process
//! (it owns a small runtime and one connection per server, shared by panels
//! and jobs); every registry routes the `sftp` scheme to it while it is
//! active.
//!
//! Connecting happens here, on a worker thread: the client's questions (an
//! unknown host key, a key passphrase, a password, keyboard-interactive
//! prompts) come to the main loop through a channel and are answered with
//! the same dialogs as the `GVfs` flow (see [`crate::network::ssh`]). A
//! connection lost later is made again by the client without asking; when
//! that needs the user, the panel's Retry connects here again.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::VfsRegistry;
use lcmd_core::network::ssh::{self as core_ssh, SshTarget};
use lcmd_core::network::{NetworkLocation, Secret};
use lcmd_sftp::{Answer, ConnectError, Connected, LoggedIn, Login, Prompt, Prompter, SftpVfs};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill, gettext};
use crate::network::builtin::{self, ChannelPrompter};
use crate::network::ssh::{self, AgentAdder, HostKeysNote};
use crate::network::{AuthPlan, CapturedLogin, MountFailure, StoredLogin};
use crate::window::LcmdWindow;

static BACKEND: OnceLock<Option<SftpVfs>> = OnceLock::new();
/// Makes the client forget the key file `key`, unlocked with a passphrase
/// the user typed.
pub fn forget_key(key: &std::path::Path) {
    if let Some(Some(backend)) = BACKEND.get() {
        backend.forget_key(key);
    }
}

/// Whether the `sftp` scheme goes to the built-in client (the setting, or
/// always where `GVfs` does not serve it, as on Windows).
static ACTIVE: AtomicBool = AtomicBool::new(cfg!(windows));
/// The process-wide backend (`None` when its runtime could not start).
pub fn backend() -> Option<&'static SftpVfs> {
    BACKEND.get_or_init(|| SftpVfs::new().ok()).as_ref()
}

/// Whether `sftp://` locations use the built-in client.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire) && backend().is_some()
}

/// Whether `uri` is an SFTP address the built-in client serves now.
pub fn handles(uri: &str) -> bool {
    active()
        && uri
            .get(..7)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("sftp://"))
}

/// Whether `config` and what `GVfs` serves choose the built-in client.
fn chosen(config: &lcmd_core::Config) -> bool {
    let gvfs = crate::network::gvfs_serves("sftp");
    config.network.sftp_builtin_active(gvfs)
}

/// Routes the `sftp` scheme of `registry` to the built-in client while it is
/// active (the setting can change later: see [`apply_setting`]).
pub fn install(registry: &Arc<VfsRegistry>, config: &lcmd_core::Config) {
    ACTIVE.store(chosen(config), Ordering::Release);
    builtin::remember_registry(registry);
    route(registry);
    crate::network::ssh_alias::set_locations(&config.network.locations);
}

fn route(registry: &VfsRegistry) {
    match backend() {
        Some(backend) if active() => {
            registry.register_scheme("sftp", Arc::new(backend.clone()));
        }
        _ => {
            registry.unregister_scheme("sftp");
        }
    }
}

/// Applies a changed `network.sftp_builtin` to every registry: new
/// connections use the client chosen now (panels that show an SFTP folder
/// keep their listing until they are reloaded).
pub fn apply_setting(config: &lcmd_core::Config) {
    let was = active();
    ACTIVE.store(chosen(config), Ordering::Release);
    for registry in &builtin::registries() {
        route(registry);
    }
    crate::network::ssh_alias::set_locations(&config.network.locations);
    if was
        && !active()
        && let Some(backend) = backend()
    {
        // Nothing uses the built-in connections any more.
        let backend = backend.clone();
        gio::spawn_blocking(move || backend.disconnect_all());
    }
}

/// The address a saved location is opened at with the built-in client: its
/// URI with its user name (the connection is per user).
pub fn location_uri(location: &NetworkLocation) -> String {
    match location.username.as_deref() {
        Some(user) if !user.is_empty() => lcmd_core::network::uri_with_user(&location.uri, user),
        _ => location.uri.clone(),
    }
}

/// Whether the built-in client has an open connection to the server of
/// `uri` (asked off the main loop).
pub async fn is_connected(uri: &str) -> bool {
    let Some(backend) = backend() else {
        return false;
    };
    let backend = backend.clone();
    let uri = uri.to_owned();
    gio::spawn_blocking(move || backend.is_connected(&uri))
        .await
        .unwrap_or(false)
}

impl Prompter for ChannelPrompter<Prompt, Answer> {
    fn ask(&self, prompt: Prompt) -> Answer {
        self.request(prompt).unwrap_or(Answer::Cancel)
    }
}

/// A passphrase the user typed in this connection, for after it.
struct Typed {
    key: PathBuf,
    secret: Secret,
    remember: bool,
    /// How to add the key to the agent, if the user wants it there.
    agent: Option<ssh::AgentChoice>,
}

/// What one connection asks with and learns.
struct Asker {
    window: LcmdWindow,
    parent: gtk::Widget,
    plan: Rc<AuthPlan>,
    /// The server as `ssh` would name it (for the explanations).
    target: Option<SshTarget>,
    storable: Cell<Option<bool>>,
    /// Key files whose remembered passphrase was tried.
    tried: RefCell<Vec<PathBuf>>,
    typed: RefCell<Option<Typed>>,
    /// Password questions shown so far.
    password_prompts: Cell<u32>,
    cancel: gio::Cancellable,
}

impl Asker {
    async fn storable(&self) -> bool {
        if let Some(storable) = self.storable.get() {
            return storable;
        }
        let storable = crate::network::credentials::key_store_available(&self.window).await;
        self.storable.set(Some(storable));
        storable
    }

    async fn answer(&self, prompt: Prompt) -> Answer {
        if self.cancel.is_cancelled() {
            return Answer::Cancel;
        }
        match prompt {
            Prompt::UnknownHostKey {
                host,
                key,
                other_types,
                known_hosts,
            } => {
                let dialog = ssh::host_keys_dialog(
                    &host,
                    &[key],
                    &known_hosts,
                    HostKeysNote::GoOn { other_types },
                );
                let trusted = self.respond(&dialog, "cancel", None).await == "trust";
                if trusted {
                    Answer::Accept
                } else {
                    Answer::Cancel
                }
            }
            Prompt::KeyPassphrase {
                key,
                host,
                retry,
                agent_running,
            } => self.passphrase(key, &host, retry, agent_running).await,
            Prompt::Password { user, host, retry } => self.password(&user, &host, retry).await,
            Prompt::KeyboardInteractive {
                host,
                name,
                instructions,
                prompts,
            } => {
                self.keyboard_interactive(&host, &name, &instructions, &prompts)
                    .await
            }
        }
    }

    async fn respond(
        &self,
        dialog: &QuestionDialog,
        cancel_id: &str,
        focus: Option<&gtk::Widget>,
    ) -> String {
        builtin::respond(&self.parent, &self.cancel, dialog, cancel_id, focus).await
    }

    async fn passphrase(
        &self,
        key: PathBuf,
        host: &str,
        retry: bool,
        agent_running: bool,
    ) -> Answer {
        let storable = self.storable().await;
        // A remembered passphrase is only a fallback for when no agent runs.
        if storable && !agent_running && !self.tried.borrow().contains(&key) {
            self.tried.borrow_mut().push(key.clone());
            if let Some(secret) = crate::network::credentials::lookup_key_passphrase(&key).await {
                return Answer::Secret(secret);
            }
        }
        let facts = ssh::login_facts(None, Some(key.clone())).await;
        let shown = crate::network::ssh_alias::shown(host);
        let network = agent_running.then(|| self.window.config_snapshot().network);
        let dialog = ssh::passphrase_dialog(
            &shown,
            std::slice::from_ref(&key),
            retry,
            &facts,
            storable && !agent_running,
            network.as_ref(),
        );
        let entry = dialog.entry.clone();
        let remember = dialog.remember.clone();
        let agent = dialog.agent.clone();
        let response = self
            .respond(&dialog.dialog, "cancel", Some(entry.upcast_ref()))
            .await;
        let secret = Secret::new(entry.text().as_str());
        entry.set_text("");
        if response != "unlock" {
            return Answer::Cancel;
        }
        *self.typed.borrow_mut() = Some(Typed {
            key,
            secret: secret.clone(),
            remember: remember.is_visible() && remember.is_active(),
            agent: agent.and_then(|agent| agent.answer(&self.window)),
        });
        Answer::Secret(secret)
    }

    async fn password(&self, user: &str, host: &str, retry: bool) -> Answer {
        // The saved password is tried before anyone is asked: a "retry" on
        // the first question means the saved one was refused.
        let first = self
            .password_prompts
            .replace(self.password_prompts.get() + 1)
            == 0;
        let notice = match (retry, first && self.plan.stored.is_some()) {
            (true, true) => Some(gettext("The saved login was not accepted.")),
            (true, false) => Some(crate::network::refused_login_text(false)),
            (false, _) => None,
        };
        let PasswordDialog {
            dialog,
            entry,
            remember,
        } = password_dialog(
            user,
            host,
            &[notice, self.plan.notice.clone()],
            self.plan.remember_switch,
        );
        if let Some(content) = dialog.extra_child().and_downcast::<gtk::Box>() {
            if self.plan.unsaved {
                content.append(&crate::network::unsaved_note());
            }
            ssh::warn_of_unused_key(&self.plan.ssh, &content, None);
        }
        let response = self
            .respond(&dialog, "cancel", Some(entry.upcast_ref()))
            .await;
        let secret = Secret::new(entry.text().as_str());
        entry.set_text("");
        if response != "log-in" {
            return Answer::Cancel;
        }
        // Saved after the login worked, never before.
        *self.plan.captured.borrow_mut() = Some(CapturedLogin {
            username: None,
            secret: Some(secret.clone()),
            anonymous: false,
            remember: remember.is_visible() && remember.is_active(),
        });
        Answer::Secret(secret)
    }

    async fn keyboard_interactive(
        &self,
        host: &str,
        name: &str,
        instructions: &str,
        prompts: &[(String, bool)],
    ) -> Answer {
        let (dialog, entries) = keyboard_dialog(host, name, instructions, prompts);
        let first = entries
            .first()
            .map(|entry| entry.clone().upcast::<gtk::Widget>());
        let response = self.respond(&dialog, "cancel", first.as_ref()).await;
        let answers: Vec<Secret> = entries
            .iter()
            .map(|entry| Secret::new(entry.text().as_str()))
            .collect();
        for entry in &entries {
            entry.set_text("");
        }
        if response == "answer" {
            Answer::Responses(answers)
        } else {
            Answer::Cancel
        }
    }

    /// After a login with a typed passphrase: adds the key to the agent, or
    /// remembers the passphrase, as the user chose.
    fn after_login(&self, logged_in: &LoggedIn) {
        let LoggedIn::KeyFile { path, typed: true } = logged_in else {
            return;
        };
        let Some(typed) = self.typed.borrow_mut().take() else {
            return;
        };
        // The passphrase belongs to the key that logged in, never a guess.
        if &typed.key != path {
            return;
        }
        if let Some(choice) = typed.agent {
            let adder = AgentAdder::Builtin;
            ssh::add_typed_key(&self.window, typed.key, typed.secret, adder, choice);
            return;
        }
        if !typed.remember {
            return;
        }
        let window = self.window.clone();
        glib::spawn_future_local(async move {
            if let Err(message) =
                crate::network::credentials::save_key_passphrase(&window, &typed.key, typed.secret)
                    .await
            {
                // Translators: {message} is the reason, a sentence.
                window.show_setting_error(
                    &gettext("The passphrase was not saved: {message}")
                        .fill(&[("message", &message)]),
                );
            }
        });
    }

    /// Explains why the connection failed (a dialog for what needs more
    /// than a line).
    async fn explain(&self, error: ConnectError, name: &str) -> MountFailure {
        match error {
            ConnectError::Cancelled | ConnectError::HostKeyRefused => MountFailure::Cancelled,
            ConnectError::TimedOut => MountFailure::TimedOut,
            error @ ConnectError::HostKeyChanged { .. } => {
                let text = error_text(&error);
                self.warn(
                    &gettext("Warning: the server's identity has changed"),
                    &text,
                );
                MountFailure::Explained(text)
            }
            error @ ConnectError::HostKeyRevoked { .. } => {
                let text = error_text(&error);
                self.warn(&gettext("Warning: the server's key is revoked"), &text);
                MountFailure::Explained(text)
            }
            ConnectError::LoginRefused { attempts, .. }
                if attempts.password_refused || self.plan.captured.borrow().is_some() =>
            {
                let text = gettext("The server refused the login.");
                ssh::show_refused_login(&self.parent, name, &text);
                MountFailure::Explained(text)
            }
            ConnectError::LoginRefused { .. } => {
                let facts =
                    ssh::login_facts(self.target.clone(), self.plan.ssh.explicit_key.clone()).await;
                let problems = core_ssh::diagnose_refused_login(&facts);
                let text = core_ssh::refused_login_message(&problems);
                ssh::show_refused_login(&self.parent, name, &text);
                MountFailure::Explained(text)
            }
            error => MountFailure::Failed(error_text(&error)),
        }
    }

    fn warn(&self, heading: &str, text: &str) {
        let dialog = QuestionDialog::new(Some(heading), Some(text));
        dialog.add_response("close", &gettext("Close"));
        dialog.set_default_response(Some("close"));
        dialog.set_close_response("close");
        dialog.present(Some(&self.parent));
    }
}

/// The password question of the built-in client.
pub(crate) struct PasswordDialog {
    pub(crate) dialog: QuestionDialog,
    pub(crate) entry: gtk::PasswordEntry,
    pub(crate) remember: gtk::CheckButton,
}

/// The password question for `user` on `host`, with `notices` (warnings)
/// above the field and a "Remember password" switch when `remember` is
/// set (initially in that state).
pub(crate) fn password_dialog(
    user: &str,
    host: &str,
    notices: &[Option<String>],
    remember: Option<bool>,
) -> PasswordDialog {
    // Translators: {user} is a user name, {host} a server name.
    let body = gettext("Enter the password of {user} on {host}.")
        .fill(&[("user", &user), ("host", &host)]);
    let dialog = QuestionDialog::new(Some(&gettext("Authentication required")), Some(&body));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    for notice in notices.iter().flatten() {
        content.append(&crate::network::login_warning(notice));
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
    dialog.set_extra_child(Some(&content));
    dialog.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("log-in", &gettext("Authenticate")),
    ]);
    dialog.set_response_appearance("log-in", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("log-in"));
    dialog.set_close_response("cancel");
    PasswordDialog {
        dialog,
        entry,
        remember: switch,
    }
}

/// The keyboard-interactive questions of `host`: one field per prompt (a
/// password field when the answer is not to be shown).
pub(crate) fn keyboard_dialog(
    host: &str,
    name: &str,
    instructions: &str,
    prompts: &[(String, bool)],
) -> (QuestionDialog, Vec<gtk::Editable>) {
    let heading = if name.trim().is_empty() {
        gettext("Authentication required")
    } else {
        name.trim().to_owned()
    };
    // Translators: {host} is a server name.
    let mut body = gettext("The server {host} asks:").fill(&[("host", &host)]);
    if !instructions.trim().is_empty() {
        body.push('\n');
        body.push_str(instructions.trim());
    }
    let dialog = QuestionDialog::new(Some(&heading), Some(&body));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let mut entries: Vec<gtk::Editable> = Vec::new();
    for (text, echo) in prompts {
        let label = gtk::Label::new(Some(text.trim()));
        label.set_xalign(0.0);
        label.set_wrap(true);
        content.append(&label);
        let entry: gtk::Editable = if *echo {
            gtk::Entry::builder()
                .activates_default(true)
                .build()
                .upcast()
        } else {
            gtk::PasswordEntry::builder()
                .show_peek_icon(true)
                .activates_default(true)
                .build()
                .upcast()
        };
        entry.update_property(&[gtk::accessible::Property::Label(text.trim())]);
        content.append(&entry);
        entries.push(entry);
    }
    dialog.set_extra_child(Some(&content));
    dialog.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("answer", &gettext("Authenticate")),
    ]);
    dialog.set_response_appearance("answer", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("answer"));
    dialog.set_close_response("cancel");
    (dialog, entries)
}

fn error_text(error: &ConnectError) -> String {
    error.to_string()
}

/// Connects the built-in client to the server of `uri` with `login`,
/// answering its questions with dialogs over `parent`. `plan` holds the
/// saved login and receives a typed password (saved by the caller once the
/// connection worked).
async fn connect(
    window: &LcmdWindow,
    parent: &gtk::Widget,
    uri: &str,
    login: Login,
    plan: Rc<AuthPlan>,
    cancel: &gio::Cancellable,
) -> Result<Connected, MountFailure> {
    let Some(backend) = backend() else {
        return Err(MountFailure::Failed(gettext(
            "The built-in SFTP client is not available.",
        )));
    };
    let timeout = window
        .config_snapshot()
        .network
        .connect_timeout_seconds
        .max(1);
    backend.set_connect_timeout(Duration::from_secs(u64::from(timeout)));
    let asker = Rc::new(Asker {
        window: window.clone(),
        parent: parent.clone(),
        target: SshTarget::from_uri(uri),
        plan,
        storable: Cell::new(None),
        tried: RefCell::new(Vec::new()),
        typed: RefCell::new(None),
        password_prompts: Cell::new(0),
        cancel: cancel.clone(),
    });
    let worker_uri = uri.to_owned();
    let worker_backend = backend.clone();
    let answering = asker.clone();
    let result = builtin::run_with_questions(
        cancel,
        async move |prompt| answering.answer(prompt).await,
        move |prompter, token| worker_backend.connect(&worker_uri, login, prompter, token),
    )
    .await;
    let name = asker
        .target
        .as_ref()
        .map_or_else(|| uri.to_owned(), |target| target.host.clone());
    match result {
        Some(Ok(connected)) => {
            asker.after_login(&connected.logged_in);
            Ok(connected)
        }
        Some(Err(error)) => Err(asker.explain(error, &name).await),
        None => Err(MountFailure::Failed(gettext(
            "The built-in SFTP client stopped unexpectedly.",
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
        let password = match &plan.stored {
            Some(StoredLogin::Password { secret, .. }) => Some(secret.clone()),
            _ => None,
        };
        let key_file = plan.ssh.explicit_key.clone();
        let login = Login {
            user: location.username.clone().filter(|user| !user.is_empty()),
            identities_only: location.identities_only && key_file.is_some(),
            key_file,
            password,
        };
        let uri = location_uri(&location);
        // An open connection serves (a Retry after another error).
        if is_connected(&uri).await {
            done(Ok(()));
            return;
        }
        let result = connect(&window, &parent, &uri, login, plan.clone(), &task_cancel).await;
        if result.is_ok() {
            crate::network::remember_login(&window, &location, &plan);
        }
        done(result.map(|_| ()));
    });
    cancel
}

/// Connects to `uri` typed in the Connect to server dialog (`parent`):
/// `done` gets the password the user typed (for saving the location) or
/// why it failed.
pub fn connect_uri(
    window: &LcmdWindow,
    parent: &gtk::Widget,
    uri: &str,
    cancel: &gio::Cancellable,
    // Host keys are stored as `ssh` stores them, saved location or not.
    _on_save: Option<crate::network::ftp::TrustedOnSave>,
    done: impl FnOnce(Result<Option<CapturedLogin>, MountFailure>) + 'static,
) {
    let window = window.clone();
    let parent = parent.clone();
    let uri = uri.to_owned();
    let cancel = cancel.clone();
    glib::spawn_future_local(async move {
        let plan = Rc::new(AuthPlan::default());
        let (user, _) = lcmd_core::network::split_uri_user(&uri);
        let login = Login {
            user,
            ..Login::default()
        };
        let result = connect(&window, &parent, &uri, login, plan.clone(), &cancel).await;
        done(result.map(|_| plan.captured.borrow_mut().take()));
    });
}
