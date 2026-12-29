//! SSH logins of SFTP locations through `GVfs`: the key passphrase prompt
//! (which also asks whether the key goes to the SSH agent), host key
//! questions and the explanations of a refused login. The recognising and checking is in
//! `lcmd_core::network::ssh`; this module asks and shows.
//!
//! Agent first: when an agent holds the key, `ssh` never asks, and lcmd
//! neither asks nor stores anything. A passphrase is remembered (in the
//! keyring, one item per key file, never as a location's password) only
//! while no agent runs; with an agent, the passphrase prompt offers to add
//! the key to it instead, and that is done once the login worked.
//!
//! Host keys: lcmd never accepts a host key by itself, the safe choice is
//! the default (Enter and Escape), and nothing is remembered outside
//! OpenSSH's `known_hosts`. When `GVfs` cannot pass on the fingerprint
//! (OpenSSH 10), lcmd refuses `GVfs`'s question, fetches the keys with
//! `ssh-keyscan`, shows their fingerprints, and only when the user trusts
//! them adds exactly those keys to `known_hosts` and connects again; `ssh`
//! then checks the key itself. `GVfs`'s "Log In Anyway" is never answered in
//! that flow.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;

use gtk::prelude::*;
use lcmd_core::config::NetworkConfig;
use lcmd_core::network::Secret;
use lcmd_core::network::ssh::{
    self as core_ssh, AgentFacts, AgentLifetime, FailureKind, GvfsTexts, KeyFileState, LoginFacts,
    Question, QuestionKind, SshTarget,
};
use lcmd_core::network::ssh_hostkey::{self as core_hostkey, HostKey, ScanPlan};
use lcmd_core::{BasicPlatform, PlatformServices};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill, gettext, ngettext};
use crate::window::LcmdWindow;

/// `GVfs`'s messages, in English and in the session's language.
pub(crate) fn texts() -> &'static GvfsTexts {
    static TEXTS: OnceLock<GvfsTexts> = OnceLock::new();
    TEXTS.get_or_init(|| {
        GvfsTexts::with_translations(|text| {
            glib::dgettext(Some(core_ssh::GVFS_DOMAIN), text).to_string()
        })
    })
}

thread_local! {
    /// The `known_hosts` names lcmd added keys for in this run: a host that
    /// asks again after that is asked about with `GVfs`'s own question
    /// (no second round of `ssh-keyscan`).
    static TRUSTED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    static TEST_USER: RefCell<Option<String>> = const { RefCell::new(None) };
    static TEST_ASKPASS: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    /// The `ssh-keyscan` program (GUI tests: a missing one).
    static TEST_KEYSCAN: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    /// How often lcmd's handlers got a password or passphrase request and a
    /// question (GUI tests).
    pub(crate) static ASKED: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
}

/// Counts a request for the GUI tests.
#[cfg(test)]
pub(crate) fn count_request(question: bool) {
    let (passwords, questions) = ASKED.get();
    ASKED.set(if question {
        (passwords, questions + 1)
    } else {
        (passwords + 1, questions)
    });
}

/// Uses `program` as the askpass helper (GUI tests: the test binary cannot
/// act as one).
#[cfg(test)]
pub(crate) fn set_test_askpass(program: Option<PathBuf>) {
    TEST_ASKPASS.set(program);
}

/// Uses `program` as `ssh-keyscan` (GUI tests).
#[cfg(test)]
pub(crate) fn set_test_keyscan(program: Option<PathBuf>) {
    TEST_KEYSCAN.set(program);
}

fn keyscan_program() -> PathBuf {
    #[cfg(test)]
    if let Some(program) = TEST_KEYSCAN.with_borrow(Clone::clone) {
        return program;
    }
    PathBuf::from("ssh-keyscan")
}

/// The program `ssh-add` and `ssh-keygen` ask for a passphrase: lcmd itself,
/// in its askpass mode (`main` checks `ASKPASS_ENV`).
fn askpass_program() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(program) = TEST_ASKPASS.with_borrow(Clone::clone) {
        return Some(program);
    }
    std::env::current_exe().ok()
}

/// The SSH side of one mount operation.
#[derive(Default)]
pub struct SshPlan {
    /// The server, for SFTP locations (the alias of a location with a key
    /// file: `ssh -G` resolves it).
    pub target: Option<SshTarget>,
    /// The key file chosen for the location (a missing one is reported).
    pub explicit_key: Option<PathBuf>,
    /// Host keys fetched with `ssh-keyscan` after `GVfs`'s question was
    /// refused: shown for the user to trust when the mount has failed.
    scanned: RefCell<Option<Scanned>>,
    /// A passphrase typed in this operation, for after the mount.
    typed: RefCell<Option<TypedPassphrase>>,
    /// Keys whose remembered passphrase was already tried.
    tried: RefCell<Vec<PathBuf>>,
    /// Passphrase requests so far (another one means the last was wrong).
    requests: Cell<u32>,
    /// The user refused a host key: the failure that follows is no error.
    refused_host_key: Cell<bool>,
}

impl SshPlan {
    pub fn for_uri(uri: &str) -> Self {
        Self {
            target: SshTarget::from_uri(uri),
            ..Self::default()
        }
    }

    /// The plan of a saved location (its alias and key file, if any).
    pub fn for_location(location: &lcmd_core::network::NetworkLocation) -> Self {
        let explicit_key = lcmd_core::network::ssh_alias::SshAlias::for_location(location)
            .and_then(|alias| core_ssh::ssh_home().map(|home| alias.key_path(&home)));
        Self {
            target: SshTarget::from_uri(&lcmd_core::network::ssh_alias::location_mount_uri(
                location,
            )),
            explicit_key,
            ..Self::default()
        }
    }
}

/// A server's host keys as `ssh-keyscan` gave them.
struct Scanned {
    plan: ScanPlan,
    keys: Vec<HostKey>,
}

struct TypedPassphrase {
    secret: Secret,
    remember: bool,
    /// The encrypted key files `ssh` may have asked about.
    candidates: Vec<PathBuf>,
    /// How to add the key to the agent, if the user wants it there.
    agent: Option<AgentChoice>,
}

/// The agent and the key files, collected off the main loop.
pub(crate) async fn login_facts(
    target: Option<SshTarget>,
    explicit_key: Option<PathBuf>,
) -> LoginFacts {
    let fallback_key = explicit_key.clone();
    gio::spawn_blocking(move || {
        let mut keys = target
            .map(|target| core_ssh::key_files(&target))
            .unwrap_or_default();
        // The chosen key file first, even when `ssh -G` could not list it.
        if let Some(key) = &explicit_key
            && !keys.iter().any(|(path, _)| path == key)
        {
            keys.insert(0, (key.clone(), core_ssh::inspect_key_file(key)));
        }
        let agent = core_ssh::agent_facts();
        let usable: Vec<PathBuf> = keys
            .iter()
            .filter(|(_, state)| state.usable())
            .map(|(path, _)| path.clone())
            .collect();
        let held_keys = if agent.reachable && !usable.is_empty() {
            core_ssh::keys_held_by_agent(&usable)
        } else {
            Vec::new()
        };
        LoginFacts {
            agent,
            keys,
            explicit_key,
            held_keys,
        }
    })
    .await
    .unwrap_or_else(|_| LoginFacts {
        agent: AgentFacts {
            socket: None,
            reachable: false,
            service: core_ssh::ServiceAgent::Unknown,
            keys: None,
        },
        keys: Vec::new(),
        explicit_key: fallback_key,
        held_keys: Vec::new(),
    })
}

pub(crate) fn warning_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_wrap(true);
    label.set_xalign(0.0);
    label.add_css_class("warning");
    label
}

pub(crate) fn dim_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_wrap(true);
    label.set_xalign(0.0);
    label.add_css_class("dim-label");
    label
}

/// Answers a key passphrase request: with a remembered passphrase when no
/// agent runs, else with the "Key passphrase" dialog over `parent`.
pub(crate) fn ask_passphrase(
    operation: &gio::MountOperation,
    window: Option<LcmdWindow>,
    parent: Option<gtk::Widget>,
    cancel: &gio::Cancellable,
    plan: &Rc<crate::network::AuthPlan>,
    host: Option<String>,
) {
    let request = plan.ssh.requests.get() + 1;
    plan.ssh.requests.set(request);
    let operation = operation.clone();
    let cancel = cancel.clone();
    let plan = plan.clone();
    glib::spawn_future_local(async move {
        let facts = login_facts(plan.ssh.target.clone(), plan.ssh.explicit_key.clone()).await;
        let candidates: Vec<PathBuf> = facts
            .keys
            .iter()
            .filter(|(_, state)| *state == KeyFileState::Encrypted)
            .map(|(path, _)| path.clone())
            .collect();
        if cancel.is_cancelled() {
            operation.reply(gio::MountOperationResult::Aborted);
            return;
        }
        let storable = match &window {
            Some(window) => crate::network::credentials::key_store_available(window).await,
            None => false,
        };
        // A remembered passphrase is only a fallback for when no agent runs.
        if storable && !facts.agent.running() {
            for key in &candidates {
                if plan.ssh.tried.borrow().contains(key) {
                    continue;
                }
                plan.ssh.tried.borrow_mut().push(key.clone());
                if let Some(secret) = crate::network::credentials::lookup_key_passphrase(key).await
                {
                    operation.set_password(Some(secret.expose()));
                    operation.set_password_save(gio::PasswordSave::Never);
                    operation.reply(gio::MountOperationResult::Handled);
                    return;
                }
            }
        }
        let Some(parent) = parent else {
            operation.reply(gio::MountOperationResult::Aborted);
            return;
        };
        let host = crate::network::ssh_alias::shown(
            &host
                .or_else(|| plan.ssh.target.as_ref().map(|target| target.host.clone()))
                .unwrap_or_default(),
        );
        let network = window
            .as_ref()
            .filter(|_| facts.agent.running())
            .map(|window| window.config_snapshot().network);
        let dialog = passphrase_dialog(
            &host,
            &candidates,
            request > 1,
            &facts,
            storable,
            network.as_ref(),
        );
        let agent = dialog.agent.clone();
        let window = window.map(|window| window.downgrade());
        let entry = dialog.entry.clone();
        let remember = dialog.remember.clone();
        let replied = Rc::new(Cell::new(false));
        let answer = {
            let operation = operation.clone();
            let cancel = cancel.clone();
            let replied = replied.clone();
            move |_: &QuestionDialog, response: &str| {
                if replied.replace(true) {
                    return;
                }
                if response == "unlock" {
                    let secret = Secret::new(entry.text().as_str());
                    operation.set_password(Some(secret.expose()));
                    operation.set_password_save(gio::PasswordSave::Never);
                    *plan.ssh.typed.borrow_mut() = Some(TypedPassphrase {
                        secret,
                        remember: remember.is_visible() && remember.is_active(),
                        candidates: candidates.clone(),
                        agent: agent
                            .as_ref()
                            .zip(window.as_ref().and_then(glib::WeakRef::upgrade))
                            .and_then(|(agent, window)| agent.answer(&window)),
                    });
                    entry.set_text("");
                    operation.reply(gio::MountOperationResult::Handled);
                } else {
                    entry.set_text("");
                    operation.reply(gio::MountOperationResult::Aborted);
                    if !cancel.is_cancelled() {
                        cancel.cancel();
                    }
                }
            }
        };
        dialog.dialog.connect_response(None, answer);
        close_when_abandoned(&dialog.dialog, &operation, &cancel, &replied, "cancel");
        crate::dialogs::dialog_defaults::initial_focus(&dialog.dialog, &dialog.entry);
        dialog.dialog.present(Some(&parent));
    });
}

/// Adds to a password box, below `after`, that the agent holds the location's
/// key file: `ssh` asks for a password when the login with it did not work,
/// also when the agent refused to sign. Finding out runs `ssh`, so the box
/// does not wait for it.
pub(crate) fn warn_of_unused_key(plan: &SshPlan, content: &gtk::Box, after: Option<gtk::Widget>) {
    let Some(key) = plan.explicit_key.clone() else {
        return;
    };
    let target = plan.target.clone();
    let content = content.downgrade();
    glib::spawn_future_local(async move {
        let facts = login_facts(target, Some(key.clone())).await;
        if let Some(content) = content.upgrade()
            && !facts.agent.hidden_from_service()
            && facts.held_keys.contains(&key)
        {
            let label = warning_label(&core_ssh::SshProblem::AgentKeyNotUsed(key).message());
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            content.insert_child_after(&label, after.as_ref());
        }
    });
}

/// Closes `dialog` with `response` when the operation is aborted or
/// cancelled before the user answered.
fn close_when_abandoned(
    dialog: &QuestionDialog,
    operation: &gio::MountOperation,
    cancel: &gio::Cancellable,
    replied: &Rc<Cell<bool>>,
    response: &str,
) {
    let weak = dialog.downgrade();
    let done = replied.clone();
    let id = response.to_owned();
    cancel.connect_cancelled_local(move |_| {
        if !done.get()
            && let Some(dialog) = weak.upgrade()
        {
            dialog.respond(&id);
        }
    });
    let weak = dialog.downgrade();
    let done = replied.clone();
    let id = response.to_owned();
    operation.connect_aborted(move |_| {
        if !done.replace(true)
            && let Some(dialog) = weak.upgrade()
        {
            dialog.respond(&id);
        }
    });
}

pub(crate) struct PassphraseDialog {
    pub(crate) dialog: QuestionDialog,
    pub(crate) entry: gtk::PasswordEntry,
    pub(crate) remember: gtk::CheckButton,
    /// Only when an agent runs.
    pub(crate) agent: Option<AgentOptions>,
}

/// How a key is to be added to the SSH agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AgentChoice {
    lifetime: AgentLifetime,
    confirm: bool,
}

/// "Add the key to the SSH agent" in the passphrase box, and how long and
/// on what terms the agent keeps it.
#[derive(Clone)]
pub(crate) struct AgentOptions {
    content: gtk::Box,
    add: gtk::CheckButton,
    lifetime: gtk::DropDown,
    confirm: gtk::CheckButton,
    /// The agent can ask before it uses a key.
    confirms: bool,
}

impl AgentOptions {
    /// Filled with the last answer.
    fn new(network: &NetworkConfig) -> Self {
        let confirms = core_ssh::own_agent_can_confirm();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let add = gtk::CheckButton::with_mnemonic(&gettext("_Add the key to the SSH agent"));
        add.set_tooltip_text(Some(&gettext(
            "Later connections then need no passphrase for as long as the agent keeps the key",
        )));
        add.set_active(network.add_key_to_agent);
        content.append(&add);
        let options = gtk::Box::new(gtk::Orientation::Vertical, 6);
        options.set_margin_start(24);
        let label = gtk::Label::with_mnemonic(&gettext("_Keep the key"));
        label.set_xalign(0.0);
        let choices = lifetimes();
        let names: Vec<&str> = choices.iter().map(|(_, _, name)| name.as_str()).collect();
        let lifetime = gtk::DropDown::from_strings(&names);
        let chosen = choices
            .iter()
            .position(|(value, _, _)| *value == network.key_lifetime());
        lifetime.set_selected(
            chosen
                .and_then(|index| u32::try_from(index).ok())
                .unwrap_or_default(),
        );
        label.set_mnemonic_widget(Some(&lifetime));
        lifetime.update_property(&[gtk::accessible::Property::Label(&gettext("Keep the key"))]);
        options.append(&label);
        options.append(&lifetime);
        let confirm = gtk::CheckButton::with_mnemonic(&gettext("_Confirm each use of the key"));
        confirm.set_tooltip_text(Some(&gettext(
            "The agent then asks before each use of the key; this needs an SSH askpass program",
        )));
        confirm.set_active(network.agent_key_confirm);
        // Not offered where the agent would refuse the key ever after.
        if confirms {
            options.append(&confirm);
        }
        // Windows' OpenSSH agent and Pageant refuse keys with a time limit
        // or a confirmation, so there the key is only added.
        if cfg!(not(windows)) {
            content.append(&options);
        }
        add.bind_property("active", &options, "sensitive")
            .sync_create()
            .build();
        Self {
            content,
            add,
            lifetime,
            confirm,
            confirms,
        }
    }

    /// The answer, which is also what the next passphrase box starts with.
    pub(crate) fn answer(&self, window: &LcmdWindow) -> Option<AgentChoice> {
        let choices = lifetimes();
        let (value, lifetime, _) = choices
            .get(self.lifetime.selected() as usize)
            .unwrap_or(&choices[0]);
        let add = self.add.is_active();
        let confirm = self.confirms && self.confirm.is_active();
        let network = window.config_snapshot().network;
        let mut saved = Ok(());
        if network.add_key_to_agent != add {
            saved = window.save_config_setting("network.add_key_to_agent", &add);
        }
        if cfg!(not(windows)) && network.agent_key_lifetime != *value {
            saved = saved.and(window.save_config_setting("network.agent_key_lifetime", value));
        }
        if cfg!(not(windows)) && self.confirms && network.agent_key_confirm != confirm {
            saved = saved.and(window.save_config_setting("network.agent_key_confirm", &confirm));
        }
        if let Err(message) = saved {
            window.show_setting_error(&message);
        }
        add.then_some(if cfg!(windows) {
            AgentChoice {
                lifetime: AgentLifetime::AgentDefault,
                confirm: false,
            }
        } else {
            AgentChoice {
                lifetime: *lifetime,
                confirm,
            }
        })
    }
}

/// Whether an SSH agent runs that keys can be added to. An agent that hangs
/// takes seconds to be given up: call off the main thread.
pub(crate) fn agent_usable() -> bool {
    if cfg!(windows) {
        crate::network::sftp::backend().is_some_and(lcmd_sftp::SftpVfs::agent_running)
    } else {
        core_ssh::own_agent_socket().is_some_and(|socket| core_ssh::agent_reachable(&socket))
    }
}

pub(crate) fn passphrase_dialog(
    host: &str,
    candidates: &[PathBuf],
    retry: bool,
    facts: &LoginFacts,
    storable: bool,
    agent: Option<&NetworkConfig>,
) -> PassphraseDialog {
    let body = match candidates {
        // Translators: {path} is an SSH key file, {host} a server name.
        [key] => gettext("Enter the passphrase of the SSH key {path} to log in to {host}.")
            .fill(&[("path", &key.display().to_string()), ("host", &host)]),
        [] => gettext("Enter the passphrase of your SSH key to log in to {host}.")
            .fill(&[("host", &host)]),
        // Translators: {host} is a server name, {paths} a list of SSH key files.
        keys => gettext(
            "Enter the passphrase of your SSH key to log in to {host}. SSH tries these \
             keys: {paths}.",
        )
        .fill(&[
            ("host", &host),
            (
                "paths",
                &keys
                    .iter()
                    .map(|key| key.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        ]),
    };
    let dialog = QuestionDialog::new(Some(&gettext("Key passphrase")), Some(&body));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    if retry {
        content.append(&warning_label(&gettext("The passphrase was not accepted.")));
    }
    if facts.agent.hidden_from_service()
        && let Some(socket) = &facts.agent.socket
    {
        content.append(&warning_label(
            &core_ssh::SshProblem::AgentHiddenFromService {
                socket: socket.clone(),
            }
            .message(),
        ));
    }
    // Asked for although the agent holds it: the login did not work with the
    // agent's copy.
    if !facts.agent.hidden_from_service()
        && let Some(key) = candidates.iter().find(|key| facts.held_keys.contains(key))
    {
        content.append(&warning_label(
            &core_ssh::SshProblem::AgentKeyNotUsed(key.clone()).message(),
        ));
    }
    let entry = gtk::PasswordEntry::new();
    let label = gettext("Key passphrase");
    entry.set_placeholder_text(Some(&label));
    entry.update_property(&[gtk::accessible::Property::Label(&label)]);
    entry.set_show_peek_icon(true);
    entry.set_activates_default(true);
    content.append(&entry);
    let remember = gtk::CheckButton::with_label(&gettext("Remember passphrase"));
    remember.set_tooltip_text(Some(&gettext(
        "Keeps the passphrase in the keyring for this key file; it is used only while no \
         SSH agent runs",
    )));
    remember.set_visible(storable && !facts.agent.running());
    content.append(&remember);
    let agent = agent.map(AgentOptions::new);
    if let Some(agent) = &agent {
        content.append(&agent.content);
    }
    dialog.set_extra_child(Some(&content));
    dialog.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("unlock", &gettext("Unlock")),
    ]);
    dialog.set_response_appearance("unlock", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("unlock"));
    dialog.set_close_response("cancel");
    PassphraseDialog {
        dialog,
        entry,
        remember,
        agent,
    }
}

/// Handles `ask-question` (an unknown or mismatching host key, or another
/// question of a backend) with a dialog over `parent`.
pub(crate) fn install_question(
    operation: &gio::MountOperation,
    parent: glib::WeakRef<gtk::Widget>,
    cancel: &gio::Cancellable,
    plan: Rc<crate::network::AuthPlan>,
) {
    let cancel = cancel.clone();
    operation.connect_local("ask-question", false, move |values| {
        let operation = values.first()?.get::<gio::MountOperation>().ok()?;
        // GMountOperation's default handler answers UNHANDLED from an idle
        // callback, before the user could: this handler owns the question.
        operation.stop_signal_emission_by_name("ask-question");
        #[cfg(test)]
        count_request(true);
        let message = values
            .get(1)
            .and_then(|value| value.get::<String>().ok())
            .unwrap_or_default();
        let choices: Vec<String> = values
            .get(2)
            .and_then(|value| value.get::<glib::StrV>().ok())
            .map(|choices| choices.iter().map(ToString::to_string).collect())
            .unwrap_or_default();
        let Some(parent) = parent.upgrade() else {
            operation.reply(gio::MountOperationResult::Aborted);
            return None;
        };
        let question = core_ssh::classify_question(&message, &choices, texts());
        if question.kind == QuestionKind::UnknownHostKey
            && question.fingerprint.is_none()
            && let Some(safe) = question.safe_choice
            && let Some(target) = plan.ssh.target.clone()
        {
            // GVfs could not read the fingerprint: fetch the keys first, and
            // only when that fails ask GVfs's question without one.
            let cancel = cancel.clone();
            let plan = plan.clone();
            glib::spawn_future_local(async move {
                let scanned = scan_host_keys(target).await;
                if cancel.is_cancelled() {
                    operation.reply(gio::MountOperationResult::Aborted);
                    return;
                }
                match scanned {
                    Some(scanned) => {
                        *plan.ssh.scanned.borrow_mut() = Some(scanned);
                        operation.set_choice(i32::try_from(safe).unwrap_or(i32::MAX));
                        operation.reply(gio::MountOperationResult::Handled);
                    }
                    None => {
                        present_question(&operation, &parent, &cancel, &plan, &question, &message);
                    }
                }
            });
            return None;
        }
        present_question(&operation, &parent, &cancel, &plan, &question, &message);
        None
    });
}

/// How long `ssh-keyscan` may take.
const KEYSCAN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Who `ssh` would log in as on `target`'s server, for an address that names
/// no user (`User` of `~/.ssh/config`).
pub(crate) async fn configured_user(target: SshTarget) -> Option<String> {
    #[cfg(test)]
    if let Some(user) = TEST_USER.with_borrow(Clone::clone) {
        return Some(user);
    }
    gio::spawn_blocking(move || core_ssh::effective_config(&target))
        .await
        .ok()
        .flatten()?
        .user
}

/// What [`configured_user`] answers in a GUI test, which has no SSH
/// configuration of its own.
#[cfg(test)]
pub(crate) fn set_configured_user_for_test(user: &str) {
    TEST_USER.set(Some(user.to_owned()));
}

/// The host keys of `target`'s server, fetched as `ssh` would ask for them;
/// `None` when that is not possible (no `ssh-keyscan`, a proxy, no answer)
/// or lcmd already added keys for the host in this run.
async fn scan_host_keys(target: SshTarget) -> Option<Scanned> {
    let program = keyscan_program();
    let scanned = gio::spawn_blocking(move || {
        let config = core_ssh::effective_config(&target)?;
        let plan = ScanPlan::new(&target, &config)?;
        let keys = core_hostkey::scan(&program, &plan, KEYSCAN_TIMEOUT).ok()?;
        Some(Scanned { plan, keys })
    })
    .await
    .ok()
    .flatten()?;
    let again = TRUSTED.with_borrow(|trusted| trusted.contains(&scanned.plan.known_hosts_name));
    (!again).then_some(scanned)
}

/// The response id of choice `index`.
fn choice_id(index: usize) -> String {
    format!("choice-{index}")
}

fn present_question(
    operation: &gio::MountOperation,
    parent: &gtk::Widget,
    cancel: &gio::Cancellable,
    plan: &Rc<crate::network::AuthPlan>,
    question: &Question,
    message: &str,
) {
    let host = crate::network::ssh_alias::shown(
        &question
            .host
            .clone()
            .or_else(|| plan.ssh.target.as_ref().map(|target| target.host.clone()))
            .unwrap_or_default(),
    );
    let (heading, body) = question_text(question, &host, message);
    let dialog = QuestionDialog::new(Some(&heading), Some(&body));
    let content = if question.kind == QuestionKind::Other {
        gtk::Box::new(gtk::Orientation::Vertical, 6)
    } else {
        fingerprint_content(question, &host)
    };
    let safe = question
        .safe_choice
        .map_or_else(|| "cancel".to_owned(), choice_id);
    let mut responses = Vec::new();
    if question.safe_choice.is_none() {
        responses.push(("cancel".to_owned(), gettext("Cancel")));
    }
    responses.extend(
        question
            .choices
            .iter()
            .enumerate()
            .map(|(index, choice)| (choice_id(index), choice.clone())),
    );
    let appearance = if question.kind == QuestionKind::HostKeyMismatch {
        adw::ResponseAppearance::Destructive
    } else {
        adw::ResponseAppearance::Default
    };
    dialog.add_capped_responses(&responses, &safe, appearance, &content);
    if content.first_child().is_some() {
        dialog.set_extra_child(Some(&content));
    }
    // Enter and Escape refuse: never a default "accept".
    dialog.set_default_response(Some(&safe));
    dialog.set_close_response(&safe);
    let replied = Rc::new(Cell::new(false));
    {
        let operation = operation.clone();
        let replied = replied.clone();
        let plan = plan.clone();
        let safe_choice = question.safe_choice;
        let host_key = question.kind != QuestionKind::Other;
        dialog.connect_response(None, move |_, response| {
            if replied.replace(true) {
                return;
            }
            let choice = response
                .strip_prefix("choice-")
                .and_then(|index| index.parse::<usize>().ok());
            if let Some(index) = choice {
                if host_key && index != 0 || Some(index) == safe_choice {
                    plan.ssh.refused_host_key.set(true);
                }
                operation.set_choice(i32::try_from(index).unwrap_or(i32::MAX));
                operation.reply(gio::MountOperationResult::Handled);
            } else {
                plan.ssh.refused_host_key.set(true);
                operation.reply(gio::MountOperationResult::Aborted);
            }
        });
    }
    close_when_abandoned(&dialog, operation, cancel, &replied, &safe);
    dialog.present(Some(parent));
}

/// The heading and message of a question dialog.
fn question_text(question: &Question, host: &str, message: &str) -> (String, String) {
    match question.kind {
        QuestionKind::UnknownHostKey => (
            gettext("Verify the server's identity"),
            // Translators: {host} is a server name.
            gettext(
                "lcmd has not connected to {host} before, so it cannot tell whether this is \
                 really that server. Compare the server's key fingerprint with the one its \
                 administrator gives you, and log in only if they match.",
            )
            .fill(&[("host", &host)]),
        ),
        QuestionKind::HostKeyMismatch => (
            gettext("Warning: the server's identity does not match"),
            // Translators: {host} is a server name, {address} its IP address.
            gettext(
                "The host key of {host} differs from the key known for its address \
                 {address}. Someone may be intercepting the connection. Cancel unless the \
                 server's administrator confirmed that its key or address changed.",
            )
            .fill(&[
                ("host", &host),
                ("address", &question.address.as_deref().unwrap_or("?")),
            ]),
        ),
        QuestionKind::Other => (gettext("Question from the server"), message.to_owned()),
    }
}

/// The fingerprint of a host key question, or how to see it.
fn fingerprint_content(question: &Question, host: &str) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    if let Some(fingerprint) = &question.fingerprint {
        let title = gtk::Label::new(Some(&gettext("Key fingerprint")));
        title.set_xalign(0.0);
        title.add_css_class("heading");
        let value = gtk::Label::new(Some(fingerprint));
        value.set_xalign(0.0);
        value.set_selectable(true);
        value.set_wrap(true);
        value.set_wrap_mode(gtk::pango::WrapMode::Char);
        value.add_css_class("monospace");
        value.update_property(&[gtk::accessible::Property::Label(&gettext(
            "Key fingerprint",
        ))]);
        content.append(&title);
        content.append(&value);
    } else if question.kind == QuestionKind::UnknownHostKey {
        // Translators: {host} is a server name.
        content.append(&dim_label(
            &gettext(
                "GVfs did not pass on the key fingerprint. To compare it, connect once \
                 with “ssh {host}” in a terminal: ssh shows the fingerprint, and once you \
                 accept the key there, lcmd connects without this question.",
            )
            .fill(&[("host", &host)]),
        ));
    }
    content
}

/// How an SFTP mount failure is explained.
pub(crate) enum Explained {
    /// The user refused a host key: nothing to report.
    Refused,
    /// The server's host key changed (a warning dialog was shown).
    HostKeyChanged(String),
    /// The login was refused; the text says why.
    Login(String),
    /// The server was never reached; the text is the reason.
    Unreached(String),
    /// The user trusted the host keys `ssh-keyscan` fetched (they are in
    /// `known_hosts` now): mount again.
    Retry,
}

/// Where `ssh`'s `known_hosts` files have keys of `target` (read off the main
/// thread).
async fn saved_keys(
    config: Option<core_ssh::EffectiveConfig>,
    alias: Option<&str>,
    target: &SshTarget,
) -> Vec<(std::path::PathBuf, usize)> {
    let name = alias.map_or_else(|| target.known_hosts_name(), ToOwned::to_owned);
    gio::spawn_blocking(move || {
        let mut files = config
            .map(|config| config.user_known_hosts_files)
            .unwrap_or_default();
        if files.is_empty() {
            files.extend(core_ssh::ssh_home().map(|home| home.join(".ssh").join("known_hosts")));
        }
        files.push("/etc/ssh/ssh_known_hosts".into());
        lcmd_core::network::known_hosts::lines_naming(&files, &name)
    })
    .await
    .unwrap_or_default()
}

/// Explains a failed SFTP mount whose error was `message`, or `None` when
/// it has nothing to do with SSH. A changed host key is shown as a warning
/// over `parent` (there is nothing to accept: `ssh` refuses it, and lcmd
/// never bypasses `known_hosts`).
pub(crate) async fn explain_failure(
    parent: &gtk::Widget,
    plan: &crate::network::AuthPlan,
    message: &str,
) -> Option<Explained> {
    let scanned = plan.ssh.scanned.borrow_mut().take();
    if let Some(scanned) = scanned {
        return Some(trust_scanned_keys(parent, scanned).await);
    }
    if plan.ssh.refused_host_key.get() {
        return Some(Explained::Refused);
    }
    let target = plan.ssh.target.clone()?;
    match core_ssh::classify_failure(message, texts()) {
        FailureKind::HostKeyChanged => {
            let worker_target = target.clone();
            let config = gio::spawn_blocking(move || core_ssh::effective_config(&worker_target))
                .await
                .ok()
                .flatten();
            // The server `ssh` really connects to (an alias resolved): its
            // keys are saved under that name.
            let shown_target = config
                .as_ref()
                .and_then(|config| config.hostname.clone())
                .map_or_else(
                    || target.clone(),
                    |host| SshTarget {
                        host,
                        port: config.as_ref().and_then(|config| config.port),
                        user: None,
                    },
                );
            let alias = config
                .as_ref()
                .and_then(|config| config.host_key_alias.clone());
            let saved = saved_keys(config, alias.as_deref(), &shown_target).await;
            let text = core_ssh::host_key_changed_message(&shown_target, alias.as_deref(), &saved);
            let dialog = QuestionDialog::new(
                Some(&gettext("Warning: the server's identity has changed")),
                Some(&text),
            );
            dialog.add_response("close", &gettext("Close"));
            dialog.set_default_response(Some("close"));
            dialog.set_close_response("close");
            dialog.present(Some(parent));
            Some(Explained::HostKeyChanged(text))
        }
        // A password was given: that is what the server refused, and the
        // key reasons would mislead.
        FailureKind::PermissionDenied
            if plan.stored.is_some() || plan.captured.borrow().is_some() =>
        {
            None
        }
        FailureKind::PermissionDenied => {
            let facts = login_facts(Some(target), plan.ssh.explicit_key.clone()).await;
            let problems = core_ssh::diagnose_refused_login(&facts);
            Some(Explained::Login(core_ssh::refused_login_message(&problems)))
        }
        kind @ (FailureKind::ConnectionFailed | FailureKind::UnknownName) => {
            let worker_target = target.clone();
            let unknown = gio::spawn_blocking(move || {
                let config = core_ssh::effective_config(&worker_target);
                core_ssh::name_not_found(
                    kind,
                    &worker_target,
                    config.as_ref(),
                    BasicPlatform.capabilities().flatpak_sandbox,
                    core_ssh::system_looks_up,
                )
            })
            .await
            .unwrap_or(false);
            if unknown {
                return Some(Explained::Unreached(
                    lcmd_core::network::name_lookup_failed(),
                ));
            }
            // Through a proxy, `GVfs`'s own words are all that is known.
            if kind == FailureKind::UnknownName {
                return None;
            }
            let facts = login_facts(Some(target), plan.ssh.explicit_key.clone()).await;
            let problems = core_ssh::local_problems(core_ssh::diagnose_refused_login(&facts));
            (!problems.is_empty())
                .then(|| Explained::Login(core_ssh::failed_connection_message(&problems)))
        }
        FailureKind::Other => None,
    }
}

/// Shows the host keys `ssh-keyscan` fetched; when the user trusts them,
/// adds exactly those keys to the `known_hosts` file `ssh` uses.
async fn trust_scanned_keys(parent: &gtk::Widget, scanned: Scanned) -> Explained {
    let (sender, receiver) = async_channel::bounded(1);
    let host = crate::network::ssh_alias::shown(&scanned.plan.host);
    let dialog = host_keys_dialog(
        &host,
        &scanned.keys,
        &scanned.plan.known_hosts_file,
        HostKeysNote::ConnectAgain,
    );
    dialog.connect_response(None, move |_, response| {
        let _ = sender.try_send(response == "trust");
    });
    dialog.present(Some(parent));
    if !receiver.recv().await.unwrap_or(false) {
        return Explained::Refused;
    }
    let name = scanned.plan.known_hosts_name.clone();
    let written = gio::spawn_blocking(move || {
        let lines = core_hostkey::known_hosts_lines(&scanned.plan, &scanned.keys)?;
        core_hostkey::append_known_hosts(&scanned.plan.known_hosts_file, &lines)
    })
    .await;
    match written {
        Ok(Ok(())) => {
            TRUSTED.with_borrow_mut(|trusted| trusted.push(name));
            Explained::Retry
        }
        Ok(Err(error)) => Explained::Login(
            // Translators: {error} is the reason.
            gettext("The host key could not be saved in known_hosts: {error}")
                .fill(&[("error", &error.to_string())]),
        ),
        Err(_) => Explained::Login(gettext("The host key could not be saved in known_hosts.")),
    }
}

/// What the host key question says will happen after "Trust and connect".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HostKeysNote {
    /// `GVfs` connects again and `ssh` checks the key (keys lcmd fetched).
    ConnectAgain,
    /// The built-in client goes on with this connection; `other_types`
    /// are the key types the server is already known with (a server that
    /// no longer offers them deserves a warning).
    GoOn { other_types: Vec<String> },
}

/// The question about a server's host keys (fetched by lcmd, or presented
/// to the built-in client): their fingerprints, "Cancel" the default (Enter
/// and Escape) and "Trust and connect".
pub(crate) fn host_keys_dialog(
    host: &str,
    keys: &[HostKey],
    known_hosts: &std::path::Path,
    note: HostKeysNote,
) -> QuestionDialog {
    let question = Question {
        kind: QuestionKind::UnknownHostKey,
        host: Some(host.to_owned()),
        fingerprint: None,
        address: None,
        choices: Vec::new(),
        safe_choice: None,
    };
    let (heading, body) = question_text(&question, host, "");
    let dialog = QuestionDialog::new(Some(&heading), Some(&body));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let title = gtk::Label::new(Some(&ngettext(
        "Key fingerprint",
        "Key fingerprints",
        u64::try_from(keys.len()).unwrap_or(u64::MAX),
    )));
    title.set_xalign(0.0);
    title.add_css_class("heading");
    content.append(&title);
    for key in keys {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let kind = gtk::Label::new(Some(&key.type_label()));
        kind.set_xalign(0.0);
        kind.set_width_chars(10);
        kind.add_css_class("dim-label");
        let value = gtk::Label::new(Some(&key.fingerprint()));
        value.set_xalign(0.0);
        value.set_hexpand(true);
        value.set_selectable(true);
        value.set_wrap(true);
        value.set_wrap_mode(gtk::pango::WrapMode::Char);
        value.add_css_class("monospace");
        // Translators: {type} is a key type such as ED25519.
        value.update_property(&[gtk::accessible::Property::Label(
            &gettext("{type} key fingerprint").fill(&[("type", &key.type_label())]),
        )]);
        row.append(&kind);
        row.append(&value);
        content.append(&row);
    }
    let path = known_hosts.display().to_string();
    match note {
        HostKeysNote::ConnectAgain => {
            // Translators: {path} is the known_hosts file.
            content.append(&dim_label(
                &gettext(
                    "If you trust the key, lcmd adds it to {path} and connects again; SSH then \
                     checks that the server still presents this key.",
                )
                .fill(&[("path", &path)]),
            ));
        }
        HostKeysNote::GoOn { other_types } => {
            if !other_types.is_empty() {
                // Translators: {types} is a list of SSH key types such as ED25519.
                content.prepend(&warning_label(
                    &gettext(
                        "This server is known with a key of another type ({types}), which \
                         it does not offer now. Trust this key only if you know why it \
                         changed.",
                    )
                    .fill(&[("types", &other_types.join(", "))]),
                ));
            }
            // Translators: {path} is the known_hosts file.
            content.append(&dim_label(
                &gettext(
                    "If you trust the key, lcmd adds it to {path} and connects; later \
                     connections check that the server still presents this key.",
                )
                .fill(&[("path", &path)]),
            ));
        }
    }

    dialog.set_extra_child(Some(&content));
    dialog.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("trust", &gettext("Trust and connect")),
    ]);
    // Enter and Escape refuse: never a default "accept".
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog
}

/// Shows a refused login in a dialog over `parent` (a toast is too small
/// for the reasons).
pub(crate) fn show_refused_login(parent: &gtk::Widget, name: &str, text: &str) {
    // Translators: {name} is a location or server name.
    let heading = gettext("Could not log in to {name}").fill(&[("name", &name)]);
    let dialog = QuestionDialog::new(Some(&heading), Some(text));
    dialog.add_response("close", &gettext("Close"));
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    dialog.present(Some(parent));
}

/// After a successful mount: the key of a passphrase typed in this operation
/// is added to the agent, or the passphrase is remembered for it, as the user
/// chose.
pub(crate) fn after_mount(window: &LcmdWindow, plan: &crate::network::AuthPlan) {
    let Some(typed) = plan.ssh.typed.borrow_mut().take() else {
        return;
    };
    if typed.agent.is_none() && !typed.remember {
        return;
    }
    let Some(askpass) = askpass_program() else {
        return;
    };
    let window = window.clone();
    glib::spawn_future_local(async move {
        let candidates = typed.candidates.clone();
        let secret = typed.secret.clone();
        let worker_askpass = askpass.clone();
        let found = gio::spawn_blocking(move || {
            let key = core_ssh::key_for_passphrase(&candidates, &secret, &worker_askpass);
            (key, core_ssh::agent_facts().running())
        })
        .await;
        // Which key the passphrase belongs to must be known: never store it
        // under a guess.
        let Ok((Some(key), agent_running)) = found else {
            return;
        };
        if let Some(choice) = typed.agent {
            let adder = AgentAdder::SshAdd(askpass);
            add_typed_key(&window, key, typed.secret, adder, choice);
        } else if typed.remember
            && !agent_running
            && let Err(message) =
                crate::network::credentials::save_key_passphrase(&window, &key, typed.secret).await
        {
            // Translators: {message} is the reason, a sentence.
            window.show_setting_error(
                &gettext("The passphrase was not saved: {message}").fill(&[("message", &message)]),
            );
        }
    });
}

/// The lifetimes "Keep the key" lists: the value of the setting, the time
/// and the label.
fn lifetimes() -> [(&'static str, AgentLifetime, String); 4] {
    [
        (
            "agent",
            AgentLifetime::AgentDefault,
            gettext("As long as the agent keeps keys"),
        ),
        ("1h", AgentLifetime::Seconds(3600), gettext("For 1 hour")),
        (
            "8h",
            AgentLifetime::Seconds(8 * 3600),
            gettext("For 8 hours"),
        ),
        (
            "1d",
            AgentLifetime::Seconds(24 * 3600),
            gettext("For 1 day"),
        ),
    ]
}

/// How a key is added to the SSH agent.
#[derive(Clone, Debug)]
pub(crate) enum AgentAdder {
    /// `ssh-add`, which reads the passphrase from lcmd's askpass mode.
    SshAdd(PathBuf),
    /// The built-in SFTP client decrypts the key and adds it itself (no
    /// `ssh-add` needed, as on Windows).
    Builtin,
}

/// Adds `key` to the agent with `adder` (blocks: call off the main loop).
fn add_to_agent(
    adder: &AgentAdder,
    key: &std::path::Path,
    secret: &Secret,
    lifetime: AgentLifetime,
    confirm: bool,
) -> Result<(), String> {
    match adder {
        AgentAdder::SshAdd(askpass) => {
            core_ssh::add_to_agent(key, secret, lifetime, confirm, askpass)
                .map_err(|error| error.to_string())
        }
        AgentAdder::Builtin => {
            let Some(backend) = crate::network::sftp::backend() else {
                return Err(gettext("The built-in SFTP client is not available."));
            };
            let seconds = match lifetime {
                AgentLifetime::AgentDefault => None,
                AgentLifetime::Seconds(seconds) => Some(seconds),
            };
            backend.add_key_to_agent(key, secret, seconds, confirm)
        }
    }
}

/// Adds `key`, whose passphrase logged in, to the SSH agent as `choice`
/// says (like `ssh-add` with its options), and says how that went.
pub(crate) fn add_typed_key(
    window: &LcmdWindow,
    key: PathBuf,
    secret: Secret,
    adder: AgentAdder,
    choice: AgentChoice,
) {
    let weak = window.downgrade();
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || {
            add_to_agent(&adder, &key, &secret, choice.lifetime, choice.confirm)
        })
        .await;
        let Some(window) = weak.upgrade() else {
            return;
        };
        match result {
            Ok(Ok(())) => {
                window.show_setting_error(&gettext("The key was added to the SSH agent."));
            }
            Ok(Err(error)) => window.show_setting_error(
                // Translators: {error} is the reason, as reported by ssh-add.
                &gettext("The key was not added to the SSH agent: {error}")
                    .fill(&[("error", &error)]),
            ),
            Err(_) => {}
        }
    });
}
