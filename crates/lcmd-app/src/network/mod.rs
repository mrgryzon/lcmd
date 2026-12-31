pub(crate) mod builtin;
pub(crate) mod cloud;
pub(crate) mod cloud_form;
pub(crate) mod credentials;
pub(crate) mod ftp;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;
pub(crate) mod net_locations;
pub(crate) mod sftp;
pub(crate) mod ssh;
pub(crate) mod ssh_alias;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{Location, Msg, PlatformServices, Side, n_};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

pub fn available() -> bool {
    capabilities().network_gvfs
}

/// What the platform can do, `GVfs` included.
pub(crate) fn capabilities() -> lcmd_core::Capabilities {
    #[allow(unused_mut)]
    let mut capabilities = lcmd_gio::GioPlatform.capabilities();
    #[cfg(test)]
    if let Some(schemes) = TEST_GVFS_SCHEMES.with_borrow(Clone::clone) {
        lcmd_gio::set_gvfs_capabilities(&mut capabilities, cfg!(windows), &schemes);
    }
    capabilities
}

/// The URI schemes `GVfs` serves; empty without it.
pub(crate) fn gvfs_schemes() -> Vec<String> {
    #[cfg(test)]
    if let Some(schemes) = TEST_GVFS_SCHEMES.with_borrow(Clone::clone) {
        return schemes;
    }
    if available() {
        lcmd_gio::supported_uri_schemes()
    } else {
        Vec::new()
    }
}

/// Whether `GVfs` can connect to addresses of `scheme`. Where it cannot, the
/// built-in client of the protocol, if lcmd has one, is used without asking.
pub(crate) fn gvfs_serves(scheme: &str) -> bool {
    !cfg!(windows)
        && gvfs_schemes()
            .iter()
            .any(|known| known.eq_ignore_ascii_case(scheme))
}

#[cfg(test)]
thread_local! {
    static TEST_GVFS_SCHEMES: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Makes `GVfs` seem to serve `schemes` and no other, for the GUI tests.
/// Takes effect for windows made and settings applied from now on.
#[cfg(test)]
pub(crate) fn fake_gvfs_for_test(schemes: &[&str]) {
    let schemes = schemes.iter().map(ToString::to_string).collect();
    TEST_GVFS_SCHEMES.set(Some(schemes));
}

/// Whether network places can be connected to at all: servers through `GVfs`
/// or the built-in SFTP and FTP clients, or cloud storage (Connect to server, Network
/// locations).
pub fn places_available() -> bool {
    available() || sftp::active() || ftp::active() || crate::network::cloud::available()
}

// Credentials belong in the mount operation, never in configuration or history.
pub fn valid_uri(text: &str) -> bool {
    valid_server_uri(text, false)
}

/// The address of a server folder typed as the target of a job: as
/// [`valid_uri`], also with a user name, as lcmd shows such a folder itself.
pub fn valid_folder_uri(text: &str) -> bool {
    valid_server_uri(text, true)
}

/// `valid_uri`, optionally allowing a user name (no password) in front of the
/// host, as in the root of a mount made for a saved location with a user.
fn valid_server_uri(text: &str, allow_user: bool) -> bool {
    if text.trim() != text || text.chars().any(char::is_control) {
        return false;
    }
    let Ok(uri) = glib::Uri::parse(text, glib::UriFlags::NONE) else {
        return false;
    };
    matches!(
        uri.scheme().as_str(),
        "sftp" | "smb" | "ftp" | "ftps" | "ftpis" | "dav" | "davs" | "nfs" | "afp"
    ) && uri.host().is_some_and(|host| !host.is_empty())
        && uri
            .userinfo()
            .is_none_or(|info| allow_user && !info.is_empty() && !info.contains(':'))
        && uri.query().is_none()
        && uri.fragment().is_none()
}

pub fn valid_location_uri(text: &str) -> bool {
    if valid_server_uri(text, true) {
        return true;
    }
    if text.trim() != text || text.chars().any(char::is_control) {
        return false;
    }
    let Ok(uri) = glib::Uri::parse(text, glib::UriFlags::NONE) else {
        return false;
    };
    uri.scheme() == "network"
        && uri.host().is_none_or(|host| host.is_empty())
        && uri.userinfo().is_none()
        && uri.query().is_none()
        && uri.fragment().is_none()
        && uri.path().starts_with('/')
}

/// The title and the question of a password request. The first line of a
/// message with several is its title (the convention of `GtkMountOperation`),
/// as `GVfs` sends "Authentication Required" and then what to enter: with a
/// title of our own, the dialog would say it twice.
fn title_and_question(message: &str) -> (String, &str) {
    match message.split_once('\n') {
        Some((title, question)) if !title.trim().is_empty() && !question.trim().is_empty() => {
            let title = title.trim();
            // `GVfs`'s usual title is said as lcmd spells its own.
            let usual = [
                "Authentication Required".to_owned(),
                glib::dgettext(Some("gvfs"), "Authentication Required").to_string(),
            ];
            let title = if usual.iter().any(|usual| usual == title) {
                gettext("Authentication required")
            } else {
                title.to_owned()
            };
            (title, question.trim_start())
        }
        _ => (gettext("Authentication required"), message),
    }
}

/// What a login question says after an attempt that the server refused;
/// `with_user` when it asks for the user name too.
pub(crate) fn refused_login_text(with_user: bool) -> String {
    if with_user {
        gettext("The server did not accept the user name and password.")
    } else {
        gettext("The server did not accept the password.")
    }
}

/// A warning line of a login question, said to a screen reader when it shows.
pub(crate) fn login_warning(text: &str) -> gtk::Label {
    let label = ssh::warning_label(text);
    label.connect_map(|label| crate::a11y::announce(label, &label.text()));
    label
}

/// In place of "Remember password" at a login for an address that is not a
/// saved location.
pub(crate) fn unsaved_note() -> gtk::Label {
    let label = gtk::Label::new(Some(&gettext(
        "A password is kept only with a saved location.",
    )));
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_xalign(0.0);
    label.add_css_class("dim-label");
    label
}

/// The dialog that asks for the login of a server.
fn auth_form(title: &str) -> (adw::Dialog, gtk::Box) {
    crate::dialogs::dialog_defaults::form(title, None, crate::dialogs::dialog_defaults::FORM_WIDTH)
}

/// Appends `field` under its caption; the caption shows with the field.
fn append_captioned(content: &gtk::Box, text: &str, field: &impl IsA<gtk::Widget>) {
    let caption = crate::dialogs::dialog_defaults::caption(text, field);
    field
        .bind_property("visible", &caption, "visible")
        .sync_create()
        .build();
    content.append(&caption);
    content.append(field);
}

#[derive(Default)]
struct AttemptSequence(Cell<u64>);

impl AttemptSequence {
    fn begin(&self) -> u64 {
        let attempt = self.0.get().wrapping_add(1);
        self.0.set(attempt);
        attempt
    }

    fn is_current(&self, attempt: u64) -> bool {
        self.0.get() == attempt
    }

    fn invalidate_if_current(&self, attempt: u64) -> bool {
        if !self.is_current(attempt) {
            return false;
        }
        self.0.set(self.0.get().wrapping_add(1));
        true
    }

    fn invalidate(&self) {
        self.0.set(self.0.get().wrapping_add(1));
    }
}

fn prevent_password_saving(operation: &gio::MountOperation) {
    operation.set_password_save(gio::PasswordSave::Never);
}

#[cfg(test)]
type MountCallback = Box<dyn FnOnce(Result<(), glib::Error>)>;

#[cfg(test)]
thread_local! {
    static TEST_PENDING_MOUNT: RefCell<Option<(gio::Cancellable, MountCallback)>> = RefCell::new(None);
    static TEST_HOLD_MOUNT: Cell<bool> = const { Cell::new(false) };
    static TEST_PENDING_OPERATION: RefCell<Option<gio::MountOperation>> = const { RefCell::new(None) };
}

/// Holds back every mount, for the GUI tests to finish them; with it `GVfs`
/// counts as present.
#[cfg(test)]
pub(crate) fn hold_mounts_for_test() {
    TEST_HOLD_MOUNT.set(true);
}

/// Ends the mount that is held back, if there is one, with `result`.
#[cfg(test)]
pub(crate) fn finish_held_mount_for_test(result: Result<(), glib::Error>) -> bool {
    let pending = TEST_PENDING_MOUNT.with_borrow_mut(Option::take);
    let Some((_, callback)) = pending else {
        return false;
    };
    callback(result);
    true
}

fn mount_server(
    uri: &str,
    operation: &gio::MountOperation,
    cancel: &gio::Cancellable,
    callback: impl FnOnce(Result<(), glib::Error>) + 'static,
) {
    #[cfg(test)]
    if TEST_HOLD_MOUNT.get() {
        TEST_PENDING_OPERATION.with_borrow_mut(|pending| *pending = Some(operation.clone()));
        TEST_PENDING_MOUNT.with_borrow_mut(|pending| {
            *pending = Some((cancel.clone(), Box::new(callback)));
        });
        return;
    }
    lcmd_gio::file_for_uri(uri).mount_enclosing_volume(
        gio::MountMountFlags::NONE,
        Some(operation),
        Some(cancel),
        callback,
    );
}

pub fn append_places(
    window: &LcmdWindow,
    side: Side,
    list: &gtk::ListBox,
    popover: &gtk::Popover,
    spaces: &crate::places::navigation::SpaceRows,
) {
    list.append(&crate::places::navigation::heading_row(&gettext("Network")));
    let heading = row_count(list);
    append_saved_locations(window, side, list, popover);

    for mount in gio::VolumeMonitor::get().mounts() {
        let uri = mount.root().uri().to_string();
        if valid_location_uri(&uri) {
            list.append(&mount_row(&mount, &uri, window, side, popover));
        }
    }
    // Kernel and FUSE network mounts (cifs, nfs, sshfs) belong here, too.
    crate::places::navigation::append_mount_rows(
        window,
        side,
        list,
        popover,
        crate::places::mounts::MountClass::Network,
        spaces,
        None,
    );

    // Saved locations and mounts listed already: the search of the network
    // adds to them, and finding nothing more is not worth a line.
    let listed = row_count(list) - heading;
    let status = gtk::Label::new(None);
    status.set_xalign(0.0);
    status.set_wrap(true);
    status.add_css_class("dim-label");
    list.append(&crate::places::navigation::info_row(&status));
    let offline = !gio::NetworkMonitor::default().is_network_available();
    status.set_text(&if offline {
        gettext("Network is unavailable; checking cached locations…")
    } else {
        gettext("Discovering network locations…")
    });

    let root = lcmd_gio::file_for_uri("network:///");
    let list = list.clone();
    let weak_window = window.downgrade();
    let popover = popover.downgrade();
    root.clone().enumerate_children_async(
        "standard::name,standard::display-name,standard::type,standard::target-uri",
        gio::FileQueryInfoFlags::NONE,
        glib::Priority::DEFAULT,
        None::<&gio::Cancellable>,
        move |result| match result {
            Ok(enumerator) => read_network_children(
                &enumerator,
                root,
                list.clone(),
                status.clone(),
                weak_window,
                side,
                popover,
                offline,
                Rc::new(Cell::new(listed)),
            ),
            Err(error) => {
                status.remove_css_class("dim-label");
                status.add_css_class("error");
                // Translators: {error} is the reason, as reported by the system.
                status.set_text(
                    &gettext("Network discovery failed: {error}").fill(&[("error", &error)]),
                );
            }
        },
    );
}

/// How many rows `list` has.
fn row_count(list: &gtk::ListBox) -> usize {
    let mut count = 0;
    while list
        .row_at_index(i32::try_from(count).unwrap_or(i32::MAX))
        .is_some()
    {
        count += 1;
    }
    count
}

/// The saved locations (servers and cloud storage) as rows of the Places menu.
pub fn append_saved_locations(
    window: &LcmdWindow,
    side: Side,
    list: &gtk::ListBox,
    popover: &gtk::Popover,
) -> usize {
    let mut count = 0;
    for location in window.config_snapshot().network.locations {
        // A place of a plugin stays listed while its plugin is off: opening it
        // says why it cannot be.
        let usable = if location.plugin_place().is_some() {
            true
        } else if location.is_cloud() {
            crate::network::cloud::valid_uri(&location.uri)
        } else {
            (available() || builtin::handles(&location.uri)) && valid_uri(&location.uri)
        };
        if usable {
            list.append(&saved_location_row(&location, window, side, popover));
            count += 1;
        }
    }
    count + append_formless_places(window, side, list, popover)
}

/// The file systems of plugins without a form: places that are just opened.
/// One that is saved as a location is listed as that.
fn append_formless_places(
    window: &LcmdWindow,
    side: Side,
    list: &gtk::ListBox,
    popover: &gtk::Popover,
) -> usize {
    let config = window.config_snapshot();
    let saved: Vec<_> = config
        .network
        .locations
        .iter()
        .filter_map(lcmd_core::network::NetworkLocation::plugin_place)
        .collect();
    let mut count = 0;
    for system in crate::plugins::available(&config.plugins) {
        if !system.spec.fields.is_empty()
            || saved
                .iter()
                .any(|place| place.plugin == system.plugin && place.scheme == system.spec.scheme)
        {
            continue;
        }
        let uri = lcmd_core::plugins::PluginPlace::root(&system.plugin, &system.spec.scheme, None)
            .to_uri();
        let row = crate::places::navigation::place_row(
            "folder-remote-symbolic",
            &lcmd_core::plugins::clean_text(&system.label),
            &uri,
        );
        let window = window.downgrade();
        let popover = popover.downgrade();
        row.connect_activate(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
            if let Some(window) = window.upgrade() {
                let location = Location::Remote { uri: uri.clone() };
                crate::plugins::places::open(&window, side, &location);
            }
        });
        list.append(&row);
        count += 1;
    }
    count
}

/// A saved location in the Places menu: connects with its saved login.
fn saved_location_row(
    location: &lcmd_core::network::NetworkLocation,
    window: &LcmdWindow,
    side: Side,
    popover: &gtk::Popover,
) -> gtk::ListBoxRow {
    let detail = crate::plugins::places::kind_text(location, &window.config_snapshot().plugins)
        .or_else(|| {
            location.plugin_place().and_then(|_| {
                crate::plugins::places::problem(location, &window.config_snapshot().plugins)
            })
        })
        .unwrap_or_else(|| location.uri.clone());
    let row = crate::places::navigation::place_row(
        if location.is_cloud() {
            "folder-remote-symbolic"
        } else {
            "network-server-symbolic"
        },
        &location.display_name(),
        &detail,
    );
    let location = location.clone();
    let window = window.downgrade();
    let popover = popover.downgrade();
    row.connect_activate(move |_| {
        if let Some(popover) = popover.upgrade() {
            popover.popdown();
        }
        if let Some(window) = window.upgrade() {
            connect_location(&window, side, &location);
        }
    });
    row
}

/// The protocols lcmd can connect with, in the form's order: those whose
/// `GVfs` backend is installed, and those the built-in clients serve.
pub fn available_protocols() -> Vec<lcmd_core::network::Protocol> {
    let schemes = gvfs_schemes();
    lcmd_core::network::Protocol::ALL
        .into_iter()
        .filter(|protocol| {
            builtin::handles(&format!("{}://", protocol.scheme()))
                || schemes
                    .iter()
                    .any(|scheme| scheme.eq_ignore_ascii_case(protocol.scheme()))
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn read_network_children(
    enumerator: &gio::FileEnumerator,
    root: gio::File,
    list: gtk::ListBox,
    status: gtk::Label,
    window: glib::WeakRef<LcmdWindow>,
    side: Side,
    popover: glib::WeakRef<gtk::Popover>,
    offline: bool,
    found: Rc<Cell<usize>>,
) {
    let batch_enumerator = enumerator.clone();
    enumerator.next_files_async(
        64,
        glib::Priority::DEFAULT,
        None::<&gio::Cancellable>,
        move |result| match result {
            // The list was rebuilt (the menu was closed and opened again)
            // since this discovery started: its rows belong to a list that
            // is gone, and adding them would show every server twice.
            _ if status.parent().and_then(|row| row.parent()).is_none() => {}
            Ok(infos) if infos.is_empty() => {
                if found.get() == 0 {
                    status.set_text(&if offline {
                        gettext("No network locations found while offline.")
                    } else {
                        gettext("No network locations found.")
                    });
                } else if let Some(row) = status.parent() {
                    row.set_visible(false);
                }
            }
            Ok(infos) => {
                for info in infos {
                    let child = root.child(info.name());
                    let uri = info
                        .attribute_string("standard::target-uri")
                        .map(|target| target.to_string())
                        .filter(|target| valid_location_uri(target))
                        .unwrap_or_else(|| child.uri().to_string());
                    if !valid_location_uri(&uri) {
                        continue;
                    }
                    let label = info.display_name().to_string();
                    list.append(&discovered_row(&label, &uri, &window, side, &popover));
                    found.set(found.get() + 1);
                    if let Some(window) = window.upgrade() {
                        crate::places::navigation::mark_current_places(&list, &window, side);
                    }
                }
                read_network_children(
                    &batch_enumerator,
                    root,
                    list,
                    status,
                    window,
                    side,
                    popover,
                    offline,
                    found,
                );
            }
            Err(error) => {
                status.remove_css_class("dim-label");
                status.add_css_class("error");
                // Translators: {error} is the reason, as reported by the system.
                status.set_text(
                    &gettext("Network discovery failed: {error}").fill(&[("error", &error)]),
                );
            }
        },
    );
}

fn discovered_row(
    label: &str,
    uri: &str,
    window: &glib::WeakRef<LcmdWindow>,
    side: Side,
    popover: &glib::WeakRef<gtk::Popover>,
) -> gtk::ListBoxRow {
    let row = crate::places::navigation::place_row("network-workgroup-symbolic", label, uri);
    let uri = uri.to_owned();
    let window = window.clone();
    let popover = popover.clone();
    row.connect_activate(move |_| {
        if let Some(popover) = popover.upgrade() {
            popover.popdown();
        }
        if let Some(window) = window.upgrade() {
            if valid_uri(&uri) {
                present(&window, side, Some(&uri));
            } else {
                navigate_to(&window, side, &uri);
            }
        }
    });
    row
}

pub fn navigate_to(window: &LcmdWindow, side: Side, uri: &str) {
    // GioVfs is the registry's fallback for every scheme GIO supports.
    let location = Location::Remote {
        uri: uri.to_owned(),
    };
    window.dispatch(Msg::SwitchActiveTo(side));
    window.dispatch(Msg::Navigate(location));
}

fn mount_row(
    mount: &gio::Mount,
    uri: &str,
    window: &LcmdWindow,
    side: Side,
    popover: &gtk::Popover,
) -> gtk::ListBoxRow {
    // The server's address, not the internal FUSE path `GVfs` mounts it at.
    let row = crate::places::navigation::place_row("drive-harddisk-symbolic", &mount.name(), uri);
    let weak_window = window.downgrade();
    let weak_popover = popover.downgrade();
    let uri = uri.to_owned();
    row.connect_activate(move |_| {
        if let Some(popover) = weak_popover.upgrade() {
            popover.popdown();
        }
        if let Some(window) = weak_window.upgrade() {
            navigate_to(&window, side, &uri);
        }
    });
    // GVfs network mounts exist only on Linux (Windows drives are handled
    // in the Places devices list).
    #[cfg(not(windows))]
    if let Some(content) = row.child().and_downcast::<gtk::Box>() {
        if mount.can_unmount() {
            content.append(&mount_action_button(mount, false, window, popover));
        }
        if mount.can_eject() {
            content.append(&mount_action_button(mount, true, window, popover));
        }
    }
    row
}

#[cfg(not(windows))]
fn mount_action_button(
    mount: &gio::Mount,
    eject: bool,
    window: &LcmdWindow,
    popover: &gtk::Popover,
) -> gtk::Button {
    let button = crate::places::drives::row_icon_button(eject);
    // Translators: tooltip of a button in the Places menu; {name} is a drive or share name.
    let tooltip = if eject {
        gettext("Eject {name}")
    } else {
        gettext("Unmount {name}")
    };
    button.set_tooltip_text(Some(&tooltip.fill(&[("name", &mount.name())])));
    let target = crate::places::drives::target_from_mount(mount.clone());
    let window = window.downgrade();
    let popover = popover.downgrade();
    button.connect_clicked(move |button| {
        let Some(window) = window.upgrade() else {
            return;
        };
        button.set_sensitive(false);
        if let Some(popover) = popover.upgrade() {
            popover.popdown();
        }
        // The panels leave the share first; the result is a notice.
        crate::places::drives::run(&window, &target, eject, None);
    });
    button
}

/// How `install_auth` answers a server's password request.
#[derive(Default)]
pub struct AuthPlan {
    /// Answered automatically on the first request of the operation.
    pub stored: Option<StoredLogin>,
    /// The user name the dialog starts with (else the server's suggestion).
    pub username: Option<String>,
    /// Shows a "Remember password" switch in the dialog, initially in this
    /// state.
    pub remember_switch: Option<bool>,
    /// Says in place of the switch that only a saved location keeps a
    /// password: the address the dialog asks about is not one.
    pub unsaved: bool,
    /// A note above the fields, e.g. that the saved password is unreadable.
    pub notice: Option<String>,
    /// Shows a "Forget saved password" button that calls this.
    pub on_forget: Option<Rc<dyn Fn()>>,
    /// What the user entered in the dialog, for saving after a successful
    /// mount (never before: a rejected password must not be saved).
    pub captured: Rc<RefCell<Option<CapturedLogin>>>,
    /// Key passphrases and host keys of SFTP locations.
    pub ssh: ssh::SshPlan,
}

/// A saved way to log in.
pub enum StoredLogin {
    Password {
        username: Option<String>,
        secret: lcmd_core::network::Secret,
    },
    Anonymous,
}

/// Credentials entered in the password dialog.
pub struct CapturedLogin {
    pub username: Option<String>,
    pub secret: Option<lcmd_core::network::Secret>,
    pub anonymous: bool,
    /// The "Remember password" switch was on.
    pub remember: bool,
}

/// Answers an automatic reply from the stored login; `false` when the
/// request needs the dialog instead.
fn reply_stored(
    operation: &gio::MountOperation,
    stored: &StoredLogin,
    default_user: &str,
    flags: gio::AskPasswordFlags,
) -> bool {
    match stored {
        StoredLogin::Anonymous => {
            if !flags.contains(gio::AskPasswordFlags::ANONYMOUS_SUPPORTED) {
                return false;
            }
            operation.set_anonymous(true);
        }
        StoredLogin::Password { username, secret } => {
            operation.set_anonymous(false);
            let user = username.as_deref().unwrap_or(default_user);
            operation.set_username(Some(user));
            operation.set_password(Some(secret.expose()));
        }
    }
    prevent_password_saving(operation);
    operation.reply(gio::MountOperationResult::Handled);
    true
}

#[allow(clippy::too_many_lines)]
pub(crate) fn install_auth(
    operation: &gio::MountOperation,
    parent: &impl IsA<gtk::Widget>,
    cancel: &gio::Cancellable,
    plan: Rc<AuthPlan>,
) {
    let parent = parent.as_ref().downgrade();
    let cancel = cancel.clone();
    ssh::install_question(operation, parent.clone(), &cancel, plan.clone());
    // The stored login is tried once per operation: a second request in the
    // same operation means the server rejected it.
    let stored_tried = Rc::new(Cell::new(false));
    let stored_sent = Cell::new(false);
    // The question the user's login answered (and whether it was an
    // anonymous one): asked again, the server has refused that login.
    let answered: Rc<RefCell<Option<(String, bool)>>> = Rc::default();
    // `GVfs` suggests the local user name, whatever `~/.ssh/config` says for
    // the server: read that now, to have it when the login is asked for.
    let configured: Rc<RefCell<Option<String>>> = Rc::default();
    if plan.username.is_none()
        && let Some(target) = plan.ssh.target.clone()
        && target.user.is_none()
    {
        let configured = configured.clone();
        glib::spawn_future_local(async move {
            let user = ssh::configured_user(target).await;
            configured.replace(user);
        });
    }
    operation.connect_ask_password(
        move |operation, message, default_user, default_domain, flags| {
            // GMountOperation's default handler (run last) queues an idle
            // UNHANDLED reply, which would answer the server before the user
            // does: this handler owns the request.
            operation.stop_signal_emission_by_name("ask-password");
            #[cfg(test)]
            ssh::count_request(false);
            // A key passphrase is never answered with the location's
            // password, nor asked for in the password dialog.
            if let lcmd_core::network::ssh::PasswordRequest::KeyPassphrase { host } =
                lcmd_core::network::ssh::classify_password_request(
                    message,
                    flags.contains(gio::AskPasswordFlags::NEED_USERNAME),
                    ssh::texts(),
                )
            {
                let parent = parent.upgrade();
                let window = parent
                    .as_ref()
                    .and_then(WidgetExt::root)
                    .and_downcast::<LcmdWindow>();
                ssh::ask_passphrase(operation, window, parent, &cancel, &plan, host);
                return;
            }
            if let Some(stored) = plan.stored.as_ref()
                && !stored_tried.replace(true)
                && reply_stored(operation, stored, default_user, flags)
            {
                stored_sent.set(true);
                return;
            }
            let Some(parent) = parent.upgrade() else {
                operation.reply(gio::MountOperationResult::Aborted);
                return;
            };
            let (title, question) = title_and_question(message);
            let (dialog, content) = auth_form(&title);
            let prompt = gtk::Label::new(Some(question));
            prompt.set_wrap(true);
            prompt.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            prompt.set_xalign(0.0);
            content.append(&prompt);
            ssh::warn_of_unused_key(&plan.ssh, &content, Some(prompt.clone().upcast()));
            let refused = answered
                .borrow()
                .as_ref()
                .and_then(|(asked, anonymous)| (asked == message).then_some(*anonymous));
            let rejected = match refused {
                Some(true) => Some(gettext("The server did not accept an anonymous login.")),
                Some(false) => Some(refused_login_text(
                    flags.contains(gio::AskPasswordFlags::NEED_USERNAME),
                )),
                None => stored_sent
                    .get()
                    .then(|| gettext("The saved login was not accepted.")),
            };
            if let Some(rejected) = rejected {
                content.append(&login_warning(&rejected));
            }
            if let Some(notice) = plan.notice.as_deref() {
                let label = gtk::Label::new(Some(notice));
                label.set_wrap(true);
                label.set_xalign(0.0);
                label.add_css_class("warning");
                content.append(&label);
            }
            if let Some(on_forget) = plan.on_forget.clone() {
                let forget = gtk::Button::with_label(&gettext("Forget saved password"));
                forget.set_halign(gtk::Align::Start);
                forget.connect_clicked(move |button| {
                    on_forget();
                    button.set_sensitive(false);
                    button.set_label(&gettext("Saved password forgotten"));
                });
                content.append(&forget);
            }
            let anonymous = gtk::CheckButton::with_label(&gettext("Connect anonymously"));
            let anonymous_supported = flags.contains(gio::AskPasswordFlags::ANONYMOUS_SUPPORTED);
            anonymous.set_visible(anonymous_supported);
            content.append(&anonymous);
            let user = gtk::Entry::new();
            let configured = configured.borrow();
            let suggested = plan.username.as_deref().or(configured.as_deref());
            user.set_text(suggested.unwrap_or(default_user));
            let needs_username = flags.contains(gio::AskPasswordFlags::NEED_USERNAME);
            user.set_visible(needs_username);
            append_captioned(&content, &gettext("User"), &user);
            let domain = gtk::Entry::new();
            domain.set_text(default_domain);
            let needs_domain = flags.contains(gio::AskPasswordFlags::NEED_DOMAIN);
            domain.set_visible(needs_domain);
            append_captioned(&content, &gettext("Domain"), &domain);
            let password = gtk::PasswordEntry::new();
            password.set_show_peek_icon(true);
            let needs_password = flags.contains(gio::AskPasswordFlags::NEED_PASSWORD);
            password.set_visible(needs_password);
            append_captioned(&content, &gettext("Password"), &password);
            let remember = gtk::CheckButton::with_label(&gettext("Remember password"));
            remember.set_active(plan.remember_switch.unwrap_or(false));
            remember.set_visible(plan.remember_switch.is_some() && needs_password);
            content.append(&remember);
            let unsaved = unsaved_note();
            unsaved.set_visible(plan.unsaved && needs_password);
            content.append(&unsaved);
            let anonymous_user = user.clone();
            let anonymous_domain = domain.clone();
            let anonymous_password = password.clone();
            let anonymous_remember = remember.clone();
            let remember_shown = remember.is_visible();
            let unsaved_shown = unsaved.is_visible();
            anonymous.connect_toggled(move |anonymous| {
                let show_credentials = !anonymous.is_active();
                anonymous_user.set_visible(show_credentials && needs_username);
                anonymous_domain.set_visible(show_credentials && needs_domain);
                anonymous_password.set_visible(show_credentials && needs_password);
                anonymous_remember.set_visible(show_credentials && remember_shown);
                unsaved.set_visible(show_credentials && unsaved_shown);
                if !show_credentials {
                    anonymous_password.set_text("");
                }
            });
            let buttons = crate::dialogs::dialog_defaults::button_row();
            let cancel_button = gtk::Button::with_label(&gettext("Cancel"));
            let submit = gtk::Button::with_label(&gettext("Authenticate"));
            submit.add_css_class("suggested-action");
            buttons.append(&cancel_button);
            buttons.append(&submit);
            content.append(&buttons);
            // The first field still to be filled in, not the forget button or
            // a box: a password typed over a suggested domain would be lost in
            // it.
            let fields = [
                (user.upcast_ref::<gtk::Widget>(), user.text().is_empty()),
                (domain.upcast_ref(), domain.text().is_empty()),
                (password.upcast_ref(), true),
            ];
            let first = fields
                .iter()
                .find(|(field, empty)| field.is_visible() && *empty)
                .or_else(|| fields.iter().find(|(field, _)| field.is_visible()));
            if let Some(&(field, _)) = first {
                crate::dialogs::dialog_defaults::initial_focus(&dialog, field);
            }
            let replied = Rc::new(Cell::new(false));
            let operation_done = operation.clone();
            let replied_done = replied.clone();
            let cancel_done = cancel.clone();
            dialog.connect_closed(move |_| {
                if !replied_done.replace(true) {
                    operation_done.reply(gio::MountOperationResult::Aborted);
                    if !cancel_done.is_cancelled() {
                        cancel_done.cancel();
                    }
                }
            });
            let weak = dialog.downgrade();
            cancel_button.connect_clicked(move |_| {
                if let Some(dialog) = weak.upgrade() {
                    dialog.close();
                }
            });
            let weak = dialog.downgrade();
            let submit_operation = operation.clone();
            let replied_submit = replied.clone();
            let captured = plan.captured.clone();
            let answered = answered.clone();
            let asked = message.to_owned();
            submit.connect_clicked(move |_| {
                if replied_submit.replace(true) {
                    return;
                }
                let use_anonymous = anonymous.is_active();
                if use_anonymous || needs_password {
                    answered.replace(Some((asked.clone(), use_anonymous)));
                }
                submit_operation.set_anonymous(use_anonymous);
                let entered_user = user.text().to_string();
                let entered_password = needs_password
                    .then(|| lcmd_core::network::Secret::new(password.text().as_str()));
                if !use_anonymous {
                    submit_operation.set_username(Some(&entered_user));
                    submit_operation.set_domain(Some(&domain.text()));
                    submit_operation.set_password(Some(&password.text()));
                }
                *captured.borrow_mut() = Some(CapturedLogin {
                    username: (needs_username && !use_anonymous && !entered_user.is_empty())
                        .then_some(entered_user),
                    secret: entered_password.filter(|_| !use_anonymous),
                    anonymous: use_anonymous,
                    remember: remember.is_visible() && remember.is_active(),
                });
                prevent_password_saving(&submit_operation);
                password.set_text("");
                submit_operation.reply(gio::MountOperationResult::Handled);
                if let Some(dialog) = weak.upgrade() {
                    dialog.close();
                }
            });
            let weak = dialog.downgrade();
            let replied_cancel = replied.clone();
            cancel.connect_cancelled_local(move |_| {
                if !replied_cancel.get()
                    && let Some(dialog) = weak.upgrade()
                {
                    dialog.close();
                }
            });
            let weak = dialog.downgrade();
            let replied_aborted = replied.clone();
            operation.connect_aborted(move |_| {
                if !replied_aborted.get()
                    && let Some(dialog) = weak.upgrade()
                {
                    replied_aborted.set(true);
                    dialog.close();
                }
            });
            crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &submit);
            dialog.present(Some(&parent));
        },
    );
}

/// The connect timeout of one `GVfs` mount. It bounds the server, not the
/// user: it stops while a question (password, host key) waits for an answer
/// and starts anew after the reply.
struct ConnectTimeout {
    limit: Duration,
    source: RefCell<Option<glib::SourceId>>,
    expired: Cell<bool>,
    stopped: Cell<bool>,
    expire: Box<dyn Fn()>,
}

impl ConnectTimeout {
    /// Starts timing `operation`, calling `expire` when the time is up. To
    /// be called before [`install_auth`], whose handlers stop the signals.
    fn watch(
        window: &LcmdWindow,
        operation: &gio::MountOperation,
        expire: impl Fn() + 'static,
    ) -> Rc<Self> {
        let seconds = window
            .config_snapshot()
            .network
            .connect_timeout_seconds
            .max(1);
        let timeout = Rc::new(Self {
            limit: Duration::from_secs(u64::from(seconds)),
            source: RefCell::new(None),
            expired: Cell::new(false),
            stopped: Cell::new(false),
            expire: Box::new(expire),
        });
        let asked = timeout.clone();
        operation.connect_ask_password(move |_, _, _, _, _| asked.pause());
        let asked = timeout.clone();
        operation.connect_local("ask-question", false, move |_| {
            asked.pause();
            None
        });
        let replied = timeout.clone();
        operation.connect_reply(move |_, _| replied.start());
        // The server took its question back.
        let aborted = timeout.clone();
        operation.connect_aborted(move |_| aborted.start());
        timeout.start();
        timeout
    }

    fn start(self: &Rc<Self>) {
        self.pause();
        if self.stopped.get() || self.expired.get() {
            return;
        }
        let timeout = self.clone();
        let source = glib::timeout_add_local_once(self.limit, move || {
            timeout.source.take();
            timeout.expired.set(true);
            (timeout.expire)();
        });
        self.source.replace(Some(source));
    }

    fn pause(&self) {
        if let Some(source) = self.source.take() {
            source.remove();
        }
    }

    /// The mount has ended.
    fn stop(&self) {
        self.stopped.set(true);
        self.pause();
    }

    fn expired(&self) -> bool {
        self.expired.get()
    }
}

/// Why mounting a location did not work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MountFailure {
    Cancelled,
    TimedOut,
    Failed(String),
    /// Already explained to the user in a dialog (a changed host key, a
    /// refused SSH login); the text repeats it for status lines.
    Explained(String),
}

impl MountFailure {
    pub fn message(&self) -> String {
        match self {
            Self::Cancelled => gettext("Connection cancelled."),
            Self::TimedOut => gettext("Connection timed out."),
            // Translators: {message} is the reason, as reported by the system.
            Self::Failed(message) => {
                gettext("Connection failed: {message}").fill(&[("message", message)])
            }
            Self::Explained(message) => message.clone(),
        }
    }
}

/// Mounts `location` with its saved login (looked up off the main loop),
/// asking with a dialog over `parent` when needed, within the configured
/// timeout. On success a password entered with "Remember password" is saved
/// and the location's user name updated. Returns a cancellable for the
/// attempt (cancelling it reports `Cancelled`).
pub fn mount_location(
    window: &LcmdWindow,
    parent: &impl IsA<gtk::Widget>,
    location: &lcmd_core::network::NetworkLocation,
    done: impl FnOnce(Result<(), MountFailure>) + 'static,
) -> gio::Cancellable {
    if sftp::handles(&location.uri) {
        return sftp::mount_location(window, parent.as_ref(), location, done);
    }
    if ftp::handles(&location.uri) {
        return ftp::mount_location(window, parent.as_ref(), location, done);
    }
    let cancel = gio::Cancellable::new();
    let window = window.clone();
    let parent = parent.as_ref().clone();
    let location = location.clone();
    let task_cancel = cancel.clone();
    glib::spawn_future_local(async move {
        // A key file reaches ssh through lcmd's generated alias.
        if let Err(failure) = ssh_alias::prepare(&window, &parent, &location).await {
            done(Err(failure));
            return;
        }
        let plan = Rc::new(auth_plan(&window, &location).await);
        if task_cancel.is_cancelled() {
            done(Err(MountFailure::Cancelled));
            return;
        }
        mount_attempt(MountAttempt {
            window,
            parent,
            location,
            plan,
            cancel: task_cancel,
            done: Box::new(done),
            retried: false,
        });
    });
    cancel
}

/// One mount of a saved location (a second one after the user trusted the
/// host keys lcmd fetched).
struct MountAttempt {
    window: LcmdWindow,
    parent: gtk::Widget,
    location: lcmd_core::network::NetworkLocation,
    plan: Rc<AuthPlan>,
    cancel: gio::Cancellable,
    done: Box<dyn FnOnce(Result<(), MountFailure>)>,
    retried: bool,
}

fn mount_attempt(attempt: MountAttempt) {
    let MountAttempt {
        window,
        parent,
        location,
        plan,
        cancel: task_cancel,
        done,
        retried,
    } = attempt;
    let operation = gio::MountOperation::new();
    prevent_password_saving(&operation);
    let timeout_cancel = task_cancel.clone();
    let timeout = ConnectTimeout::watch(&window, &operation, move || timeout_cancel.cancel());
    install_auth(&operation, &parent, &task_cancel, plan.clone());
    let finished = Cell::new(false);
    let mount_cancel = task_cancel.clone();
    let uri = ssh_alias_mount_uri(&location);
    mount_server(&uri, &operation, &task_cancel, move |result| {
        if finished.replace(true) {
            return;
        }
        timeout.stop();
        let mounted = result.is_ok()
            || result
                .as_ref()
                .is_err_and(|error| error.matches(gio::IOErrorEnum::AlreadyMounted));
        if mounted {
            remember_login(&window, &location, &plan);
            ssh::after_mount(&window, &plan);
            done(Ok(()));
        } else if timeout.expired() {
            done(Err(MountFailure::TimedOut));
        } else if mount_cancel.is_cancelled() {
            done(Err(MountFailure::Cancelled));
        } else if let Err(error) = result {
            let message = error.message().to_owned();
            let name = location.display_name();
            glib::spawn_future_local(async move {
                let failure = match ssh::explain_failure(&parent, &plan, &message).await {
                    Some(ssh::Explained::Retry) if !retried => {
                        mount_attempt(MountAttempt {
                            window,
                            parent,
                            location,
                            plan,
                            cancel: mount_cancel,
                            done,
                            retried: true,
                        });
                        return;
                    }
                    Some(ssh::Explained::Refused | ssh::Explained::Retry) => {
                        MountFailure::Cancelled
                    }
                    Some(ssh::Explained::HostKeyChanged(text)) => MountFailure::Explained(text),
                    Some(ssh::Explained::Unreached(reason)) => MountFailure::Failed(reason),
                    Some(ssh::Explained::Login(text)) => {
                        ssh::show_refused_login(&parent, &name, &text);
                        MountFailure::Explained(text)
                    }
                    None => MountFailure::Failed(message),
                };
                done(Err(failure));
            });
        }
    });
}

/// The URI `GVfs` mounts for `location` (the alias of an SFTP location with
/// a key file), or the one a built-in client opens.
pub(crate) fn ssh_alias_mount_uri(location: &lcmd_core::network::NetworkLocation) -> String {
    if sftp::handles(&location.uri) {
        return sftp::location_uri(location);
    }
    if ftp::handles(&location.uri) {
        return ftp::location_uri(location);
    }
    lcmd_core::network::ssh_alias::location_mount_uri(location)
}

/// The login plan of a saved location: its stored password or anonymous
/// login first, and the dialog (with "Remember password") after that.
pub(crate) async fn auth_plan(
    window: &LcmdWindow,
    location: &lcmd_core::network::NetworkLocation,
) -> AuthPlan {
    use crate::network::credentials::{self, Forget};
    use lcmd_core::network::{CredentialMode, CredentialStorage, Lookup};
    let network = window.config_snapshot().network;
    // An address typed in the path bar, or a tab restored for one, comes as a
    // location of its own that the settings do not have.
    let saved = network.locations.iter().any(|item| item.id == location.id);
    let storing = network.credential_storage != CredentialStorage::Never;
    let mut plan = AuthPlan {
        ssh: ssh::SshPlan::for_location(location),
        username: location.username.clone(),
        remember_switch: (storing && saved)
            .then_some(location.credential == CredentialMode::Stored),
        unsaved: storing && !saved,
        ..AuthPlan::default()
    };
    match location.credential {
        CredentialMode::Ask | CredentialMode::Environment => {}
        CredentialMode::Anonymous => plan.stored = Some(StoredLogin::Anonymous),
        CredentialMode::Stored => match crate::network::credentials::lookup(location).await {
            Lookup::Found { secret, .. } => {
                plan.stored = Some(StoredLogin::Password {
                    username: location.username.clone(),
                    secret,
                });
            }
            Lookup::Missing => {}
            Lookup::Unreadable(_) => {
                plan.notice = Some(gettext(
                    "The saved password cannot be read (its key file is missing or damaged). \
                     Enter it again.",
                ));
                let weak = window.downgrade();
                let location = location.clone();
                plan.on_forget = Some(Rc::new(move || {
                    if let Some(window) = weak.upgrade() {
                        let location = location.clone();
                        glib::spawn_future_local(async move {
                            if let Err(message) =
                                credentials::forget(&window, &location, Forget::All).await
                            {
                                window.show_setting_error(&message);
                            }
                        });
                    }
                }));
            }
        },
    }
    plan
}

/// After a successful mount: keeps a changed user name and saves a password
/// entered with "Remember password".
pub(crate) fn remember_login(
    window: &LcmdWindow,
    location: &lcmd_core::network::NetworkLocation,
    plan: &AuthPlan,
) {
    let Some(captured) = plan.captured.borrow_mut().take() else {
        return;
    };
    let mut locations = window.config_snapshot().network.locations;
    let Some(saved) = locations.iter_mut().find(|item| item.id == location.id) else {
        return;
    };
    let mut changed = false;
    if captured.username.is_some() && captured.username != saved.username {
        saved.username.clone_from(&captured.username);
        changed = true;
    }
    let secret = captured
        .secret
        .filter(|_| captured.remember && !captured.anonymous);
    if secret.is_some() && saved.credential != lcmd_core::network::CredentialMode::Stored {
        saved.credential = lcmd_core::network::CredentialMode::Stored;
        changed = true;
    }
    if changed && let Err(message) = window.save_config_setting("network.locations", &locations) {
        window.show_setting_error(&message);
        return;
    }
    if let Some(secret) = secret {
        let window = window.clone();
        let id = location.id.clone();
        glib::spawn_future_local(async move {
            if let Err(message) = crate::network::credentials::save(&window, &id, secret).await {
                // Translators: {message} is the reason, a sentence.
                window.show_setting_error(
                    &gettext("The password was not saved: {message}")
                        .fill(&[("message", &message)]),
                );
            }
        });
    }
}

/// Connects to a saved location and opens it in `side`'s panel; failures
/// are shown as a toast.
pub fn connect_location(
    window: &LcmdWindow,
    side: Side,
    location: &lcmd_core::network::NetworkLocation,
) {
    connect_location_at(window, side, location, None);
}

/// [`connect_location`], opening `target` (a URI on the location's server)
/// instead of the location's own folder.
fn connect_location_at(
    window: &LcmdWindow,
    side: Side,
    location: &lcmd_core::network::NetworkLocation,
    target: Option<&str>,
) {
    if location.plugin_place().is_some() {
        crate::plugins::places::open_location(window, side, location);
        return;
    }
    if location.is_cloud() {
        crate::network::cloud::connect(window, side, location);
        return;
    }
    if !available() && !builtin::handles(&location.uri) {
        return;
    }
    let weak = window.downgrade();
    let uri = target.map_or_else(|| ssh_alias_mount_uri(location), ToOwned::to_owned);
    let name = location.display_name();
    mount_location(window, window, location, move |result| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        match result {
            Ok(()) => navigate_to(&window, side, &uri),
            Err(MountFailure::Cancelled | MountFailure::Explained(_)) => {}
            // Translators: {name} is a location name, {message} the reason.
            Err(failure) => window.show_setting_error(
                &gettext("{name}: {message}")
                    .fill(&[("name", &name), ("message", &failure.message())]),
            ),
        }
    });
}

/// The part of a server URI up to the end of its authority
/// (`sftp://host:2222` for `sftp://host:2222/some/folder`).
fn authority_prefix(uri: &str) -> &str {
    let after_scheme = uri.find("://").map_or(0, |index| index + 3);
    uri[after_scheme..]
        .find('/')
        .map_or(uri, |index| &uri[..after_scheme + index])
}

/// The saved location a panel showing `uri` belongs to: the one that
/// contains it, else any saved location on the same server.
fn saved_location_for(
    locations: &[lcmd_core::network::NetworkLocation],
    uri: &str,
) -> Option<lcmd_core::network::NetworkLocation> {
    // A panel URI carries the user of the mount (`sftp://user@host/…`): the
    // saved location with that user wins, any other on the server follows.
    let (user, uri) = lcmd_core::network::split_uri_user(uri);
    let uri = uri.as_str();
    let authority = authority_prefix(uri);
    let within = |saved: &str| {
        let saved = saved.trim_end_matches('/');
        uri == saved
            || uri
                .strip_prefix(saved)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    let same_user = |location: &&lcmd_core::network::NetworkLocation| {
        user.is_none() || location.username == user
    };
    // The alias of a location with a key file names it.
    if let Some(location) = ssh_alias::location_of(locations, uri) {
        return Some(location);
    }
    locations
        .iter()
        .filter(same_user)
        .find(|location| within(&location.uri))
        .or_else(|| {
            locations
                .iter()
                .filter(same_user)
                .find(|location| authority_prefix(&location.uri) == authority)
        })
        .or_else(|| locations.iter().find(|location| within(&location.uri)))
        .or_else(|| {
            locations
                .iter()
                .find(|location| authority_prefix(&location.uri) == authority)
        })
        .cloned()
}

/// The Retry button of a panel that shows a network location: mounts it
/// again (a session restored after a restart, or a share unmounted behind
/// the application's back), with the saved login when there is one, asking
/// otherwise. Returns `false` without doing anything when the panel shows no
/// network location; `done` runs after a successful mount.
pub fn remount(window: &LcmdWindow, side: Side, done: impl FnOnce() + 'static) -> bool {
    let Location::Remote { uri } = window.location(side) else {
        return false;
    };
    if lcmd_core::vfs::plugin::is_plugin_uri(&uri) {
        return crate::plugins::places::reconnect(window, side, done);
    }
    if lcmd_core::network::is_cloud_uri(&uri) {
        return crate::network::cloud::reconnect(window, side, done);
    }
    if !(gvfs_mounts() || builtin::handles(&uri)) || !valid_location_uri(&uri) {
        return false;
    }
    let Some(location) = location_for_uri(window, &uri) else {
        return false;
    };
    let weak = window.downgrade();
    let name = location.display_name();
    mount_location(window, window, &location, move |result| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        match result {
            Ok(()) => done(),
            Err(MountFailure::Cancelled | MountFailure::Explained(_)) => {}
            // Translators: {name} is a location name, {message} the reason.
            Err(failure) => window.show_setting_error(
                &gettext("{name}: {message}")
                    .fill(&[("name", &name), ("message", &failure.message())]),
            ),
        }
    });
    true
}

/// What to mount for the server of `uri`: the saved location it belongs to,
/// else one made of the address.
fn location_for_uri(window: &LcmdWindow, uri: &str) -> Option<lcmd_core::network::NetworkLocation> {
    saved_location_for(&window.config_snapshot().network.locations, uri).or_else(|| {
        let (user, plain) = lcmd_core::network::split_uri_user(uri);
        let mut location =
            lcmd_core::network::NetworkLocation::new(authority_prefix(&plain), &plain).ok()?;
        location.username = user;
        Some(location)
    })
}

/// Whether servers can be mounted through `GVfs`, or a test holds the mounts back.
fn gvfs_mounts() -> bool {
    #[cfg(test)]
    if TEST_HOLD_MOUNT.get() {
        return true;
    }
    available()
}

/// Whether `uri` is on a server that lcmd connects to before it reads it: a
/// `GVfs` mount or a built-in client (cloud storage and places of plugins
/// connect by themselves).
pub(crate) fn is_server_uri(uri: &str) -> bool {
    !lcmd_core::vfs::plugin::is_plugin_uri(uri)
        && !lcmd_core::network::is_cloud_uri(uri)
        && !uri.starts_with("network:")
        && valid_location_uri(uri)
        && (gvfs_mounts() || builtin::handles(uri))
}

/// Whether the server of `uri` ([`is_server_uri`]) is not connected yet: never
/// mounted, or dropped since.
pub(crate) async fn needs_mount(uri: &str) -> bool {
    if !is_server_uri(uri) {
        return false;
    }
    if builtin::handles(uri) {
        !builtin::is_connected(uri).await
    } else {
        // Asked first: the answer also makes `GIO` forget a dropped mount.
        crate::places::navigation::dropped(uri).await
            || !crate::places::navigation::mounted(uri).await
    }
}

/// Connects the server of `uri` as a panel does ([`mount_location`], asking
/// over `parent` when the saved login does not do). `done` gets the URI to
/// read: another one when the location is mounted by way of an SSH alias.
pub(crate) fn mount_server_of(
    window: &LcmdWindow,
    parent: &impl IsA<gtk::Widget>,
    uri: &str,
    done: impl FnOnce(Result<String, MountFailure>) + 'static,
) -> Option<gio::Cancellable> {
    let location = location_for_uri(window, uri)?;
    let mounted = ssh_alias_mount_uri(&location);
    let target =
        if builtin::handles(uri) || authority_prefix(&mounted) == authority_prefix(&location.uri) {
            uri.to_owned()
        } else {
            format!(
                "{}{}",
                authority_prefix(&mounted),
                &uri[authority_prefix(uri).len()..]
            )
        };
    Some(mount_location(window, parent, &location, move |result| {
        done(result.map(|()| target));
    }))
}

/// The saved location whose URI is `uri`, if any.
pub fn saved_location(
    window: &LcmdWindow,
    uri: &str,
) -> Option<lcmd_core::network::NetworkLocation> {
    window
        .config_snapshot()
        .network
        .locations
        .into_iter()
        .find(|location| location.uri == uri)
}

/// Creates (or updates) the saved location for `uri` after a successful
/// connection from the Connect to server dialog. `certificate` was trusted for
/// good in that connection, to the host and port of `uri`.
fn save_connected_location(
    window: &LcmdWindow,
    uri: &str,
    captured: Option<CapturedLogin>,
    certificate: Option<lcmd_ftp::Fingerprint>,
) {
    use lcmd_core::network::{CredentialMode, NetworkLocation, ServerAddress};
    // A saved address holds no user: it is a field of its own.
    let (user, uri) = lcmd_core::network::split_uri_user(uri);
    let uri = uri.as_str();
    let mut locations = window.config_snapshot().network.locations;
    let same = |location: &NetworkLocation| {
        location.uri == uri && (user.is_none() || location.username == user)
    };
    let index = if let Some(index) = locations.iter().position(same) {
        index
    } else {
        let name = ServerAddress::parse(uri)
            .map_or_else(|_| uri.to_owned(), |address| address.default_name());
        match NetworkLocation::new(&name, uri) {
            Ok(mut location) => {
                location.username.clone_from(&user);
                locations.push(location);
            }
            Err(error) => {
                window.show_setting_error(&crate::network::credentials::describe(&error));
                return;
            }
        }
        locations.len() - 1
    };
    let mut secret = None;
    if let Some(captured) = captured {
        let location = &mut locations[index];
        if captured.username.is_some() {
            location.username = captured.username;
        }
        if captured.anonymous {
            location.credential = CredentialMode::Anonymous;
        } else if captured.remember && captured.secret.is_some() {
            location.credential = CredentialMode::Stored;
            secret = captured.secret;
        }
    }
    if let Some(certificate) = certificate {
        locations[index].trusted_certificate = Some(certificate.to_string());
    }
    let id = locations[index].id.clone();
    if let Err(message) = window.save_config_setting("network.locations", &locations) {
        window.show_setting_error(&message);
        return;
    }
    if let Some(secret) = secret {
        let window = window.clone();
        glib::spawn_future_local(async move {
            if let Err(message) = crate::network::credentials::save(&window, &id, secret).await {
                // Translators: {message} is the reason, a sentence.
                window.show_setting_error(
                    &gettext("The password was not saved: {message}")
                        .fill(&[("message", &message)]),
                );
            }
        });
    }
}

/// The server types of the Connect to server dialog, with their URI scheme
/// prefix.
const SERVER_TYPES: [(&str, &str); 7] = [
    ("SFTP", "sftp://"),
    ("SMB", "smb://"),
    ("FTP", "ftp://"),
    ("FTPS", "ftps://"),
    // Translators: FTP with TLS from the first byte.
    (n_!("FTPS, implicit TLS"), "ftpis://"),
    ("WebDAV", "dav://"),
    ("Secure WebDAV", "davs://"),
];

/// The types of [`SERVER_TYPES`] that can be connected to: with `GVfs` its
/// own (FTPS only where its backend is installed), else only those of the
/// built-in clients.
fn offered_server_types(gvfs: bool) -> Vec<usize> {
    let schemes = if gvfs { gvfs_schemes() } else { Vec::new() };
    (0..SERVER_TYPES.len())
        .filter(|index| {
            let prefix = SERVER_TYPES[*index].1;
            let scheme = prefix.trim_end_matches("://");
            builtin::handles(prefix)
                || (gvfs
                    && (!matches!(scheme, "ftps" | "ftpis")
                        || schemes
                            .iter()
                            .any(|known| known.eq_ignore_ascii_case(scheme))))
        })
        .collect()
}

/// One choice of the dialog's type list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnectType {
    /// An index into [`SERVER_TYPES`].
    Server(usize),
    Cloud(lcmd_core::network::CloudProvider),
}

pub fn present(window: &LcmdWindow, side: Side, initial: Option<&str>) {
    if let Some(location) = initial
        .filter(|uri| lcmd_core::vfs::plugin::is_plugin_uri(uri))
        .and_then(crate::plugins::places::parse)
    {
        crate::plugins::places::open(window, side, &location);
        return;
    }
    if !places_available() {
        return;
    }
    // A saved location connects with its saved login.
    if let Some(location) = initial.and_then(|uri| saved_location(window, uri)) {
        connect_location(window, side, &location);
        return;
    }
    // A built-in client opens an address on a server it is connected to; else
    // the dialog connects.
    if let Some(uri) = initial
        && builtin::handles(uri)
    {
        let window = window.clone();
        let uri = uri.to_owned();
        glib::spawn_future_local(async move {
            if builtin::is_connected(&uri).await {
                window.dispatch(Msg::SwitchActiveTo(side));
                window.dispatch(Msg::Navigate(Location::Remote { uri }));
            } else {
                present_dialog(&window, side, Some(&uri));
            }
        });
        return;
    }
    // An address in a location with a key file: through its alias.
    if let Some(uri) = initial
        && let Some(location) =
            ssh_alias::location_of(&window.config_snapshot().network.locations, uri)
    {
        connect_location_at(window, side, &location, Some(uri));
        return;
    }
    present_dialog(window, side, initial);
}

/// What the address field of the Connect to server dialog starts with.
/// `GVfs` takes every server address; without it only those the built-in
/// clients (`builtin`) serve can be used.
fn address_field_text(initial: Option<&str>, gvfs: bool, builtin: fn(&str) -> bool) -> &str {
    initial
        .filter(|uri| gvfs || builtin(uri))
        .unwrap_or("sftp://")
}

/// The Connect to server dialog, with `initial` (a server address) filled
/// in.
#[allow(clippy::too_many_lines)]
fn present_dialog(window: &LcmdWindow, side: Side, initial: Option<&str>) {
    let gvfs = available();
    let (dialog, content, footer) = crate::dialogs::dialog_defaults::scrolled_form(
        &gettext("Connect to server"),
        crate::dialogs::dialog_defaults::FORM_WIDTH,
    );
    let mut kinds: Vec<ConnectType> = Vec::new();
    kinds.extend(
        offered_server_types(gvfs)
            .into_iter()
            .map(ConnectType::Server),
    );
    if crate::network::cloud::available() {
        kinds.extend(lcmd_core::network::CloudProvider::ALL.map(ConnectType::Cloud));
    }
    let labels: Vec<String> = kinds
        .iter()
        .map(|kind| match kind {
            ConnectType::Server(index) => gettext(SERVER_TYPES[*index].0),
            ConnectType::Cloud(provider) => gettext(provider.label()),
        })
        .collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let types = gtk::DropDown::from_strings(&labels);
    crate::a11y::label(&types, &gettext("Type"));
    let initial_cloud = initial.and_then(|uri| lcmd_core::network::CloudUri::parse(uri).ok());
    let initial_kind = if let Some(uri) = &initial_cloud {
        Some(ConnectType::Cloud(uri.provider))
    } else {
        initial
            .and_then(|uri| uri.split_once("://").map(|(scheme, _)| scheme))
            .map(|scheme| {
                let index = SERVER_TYPES
                    .iter()
                    .position(|(_, prefix)| prefix.trim_end_matches("://") == scheme);
                ConnectType::Server(index.unwrap_or_default())
            })
    };
    if let Some(index) =
        initial_kind.and_then(|wanted| kinds.iter().position(|kind| *kind == wanted))
    {
        types.set_selected(u32::try_from(index).unwrap_or_default());
    }
    types.set_tooltip_text(Some(&gettext("Protocol")));
    types.update_property(&[gtk::accessible::Property::Label(&gettext("Protocol"))]);
    content.append(&crate::dialogs::dialog_defaults::caption(
        &gettext("Protocol"),
        &types,
    ));
    content.append(&types);
    let uri = gtk::Entry::new();
    uri.set_placeholder_text(Some("sftp://server/path"));
    uri.set_text(if initial_cloud.is_some() {
        "sftp://"
    } else {
        address_field_text(initial, gvfs, builtin::handles)
    });
    append_captioned(&content, &gettext("Address"), &uri);
    let uri_field = uri.clone();
    let cloud = Rc::new(crate::network::cloud_form::CloudFields::new(
        &crate::network::cloud_form::CONNECT_MODES,
    ));
    let cloud_list = gtk::ListBox::new();
    cloud_list.add_css_class("boxed-list");
    cloud_list.set_selection_mode(gtk::SelectionMode::None);
    // The endpoint, region and addressing are rarely needed (other servers
    // than the provider's own): they wait in an expander.
    let advanced = adw::ExpanderRow::builder()
        .title(gettext("Advanced"))
        .subtitle(crate::network::cloud_form::CloudFields::advanced_subtitle(
            lcmd_core::network::CloudProvider::S3,
        ))
        .build();
    let [account, container, folder, endpoint, region, path_style] = cloud.storage_rows();
    cloud_list.append(&account);
    cloud_list.append(&container);
    cloud_list.append(&folder);
    cloud_list.append(&advanced);
    advanced.add_row(&endpoint);
    advanced.add_row(&region);
    advanced.add_row(&path_style);
    cloud_list.append(&cloud.mode);
    cloud_list.append(&cloud.key_id);
    cloud_list.append(&cloud.secret);
    content.append(&cloud_list);
    if let Some(initial) = &initial_cloud {
        cloud.fill_uri(initial);
    }
    let selected_kind = {
        let kinds = kinds.clone();
        move |types: &gtk::DropDown| {
            kinds
                .get(types.selected() as usize)
                .copied()
                .unwrap_or(ConnectType::Server(0))
        }
    };
    let show_kind = {
        let entry = uri.clone();
        let cloud = cloud.clone();
        let cloud_list = cloud_list.clone();
        let advanced = advanced.clone();
        let selected_kind = selected_kind.clone();
        move |types: &gtk::DropDown, reset: bool| match selected_kind(types) {
            ConnectType::Server(index) => {
                entry.set_visible(true);
                cloud_list.set_visible(false);
                if reset {
                    entry.set_text(SERVER_TYPES[index].1);
                }
            }
            ConnectType::Cloud(provider) => {
                entry.set_visible(false);
                cloud_list.set_visible(true);
                cloud.set_provider(provider);
                advanced.set_subtitle(&crate::network::cloud_form::CloudFields::advanced_subtitle(
                    provider,
                ));
                cloud.secret.set_visible(cloud.uses_keys());
            }
        }
    };
    show_kind(&types, false);
    let show = show_kind.clone();
    let weak_dialog = dialog.downgrade();
    // Set while the drop-down follows the address, which then stays as typed.
    let following = Rc::new(Cell::new(false));
    let typing = following.clone();
    types.connect_selected_notify(move |types| {
        show(types, !typing.get());
        // Back to the height of what the form shows now.
        if let Some(dialog) = weak_dialog.upgrade() {
            dialog.set_content_height(-1);
        }
    });
    let mode_cloud = Rc::downgrade(&cloud);
    cloud.mode.connect_selected_notify(move |_| {
        if let Some(cloud) = mode_cloud.upgrade() {
            cloud.update_key_id();
            cloud.secret.set_visible(cloud.uses_keys());
        }
    });
    let options = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let bookmark = gtk::CheckButton::with_label(&gettext("Save as network location"));
    let remember = gtk::CheckButton::with_label(&gettext("Remember password"));
    let storage_on = window.config_snapshot().network.credential_storage
        != lcmd_core::network::CredentialStorage::Never;
    remember.set_visible(storage_on);
    remember.set_sensitive(false);
    remember.set_margin_start(24);
    // By design: the password is stored under the saved location's id, so a
    // connection that is not saved has nothing to attach it to. Say so while
    // the switch is out of reach.
    let remember_hint = gettext("Save the location to remember its password");
    remember.set_tooltip_text(Some(&remember_hint));
    remember.update_property(&[gtk::accessible::Property::Description(&remember_hint)]);
    let remember_copy = remember.clone();
    bookmark.connect_toggled(move |bookmark| {
        remember_copy.set_sensitive(bookmark.is_active());
        if bookmark.is_active() {
            remember_copy.set_tooltip_text(None);
            remember_copy.update_property(&[gtk::accessible::Property::Description("")]);
        } else {
            remember_copy.set_tooltip_text(Some(&remember_hint));
            remember_copy
                .update_property(&[gtk::accessible::Property::Description(&remember_hint)]);
        }
        if !bookmark.is_active() {
            remember_copy.set_active(false);
        }
    });
    options.append(&bookmark);
    options.append(&remember);
    content.append(&options);
    let error = gtk::Label::new(None);
    error.set_wrap(true);
    error.set_xalign(0.0);
    error.add_css_class("error");
    let error_details = Rc::new(crate::network::cloud_form::FailureDetails::new(&error));
    // In the footer, not in the scrolled form: a failure and its details stay
    // in view whatever the form is scrolled to.
    footer.append(&error);
    error_details.widget().set_margin_bottom(12);
    footer.append(error_details.widget());
    // A failure belongs to the protocol it happened with.
    let old_error = error.downgrade();
    types.connect_selected_notify(move |_| {
        if let Some(error) = old_error.upgrade() {
            error.set_text("");
        }
    });
    let weak_types = types.downgrade();
    uri.connect_changed(move |uri| {
        let Some(types) = weak_types.upgrade() else {
            return;
        };
        let text = uri.text();
        let Some((scheme, _)) = text.split_once("://") else {
            return;
        };
        let named = kinds.iter().position(|kind| {
            matches!(kind, ConnectType::Server(index)
                if SERVER_TYPES[*index].1.trim_end_matches("://").eq_ignore_ascii_case(scheme))
        });
        if let Some(named) = named.and_then(|named| u32::try_from(named).ok()) {
            following.set(true);
            types.set_selected(named);
            following.set(false);
        }
    });

    let saved = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.append(&saved);
    populate_saved_locations(window, side, &dialog, &saved);
    let buttons = crate::dialogs::dialog_defaults::button_row();
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    let connect = gtk::Button::with_label(&gettext("Connect"));
    connect.add_css_class("suggested-action");
    // An attempt takes the Connect button away for as long as it runs, which
    // on a slow server is long enough to look like nothing happens.
    let spinner = adw::Spinner::new();
    spinner.set_widget_name("connect-spinner");
    spinner.set_tooltip_text(Some(&gettext("Connecting…")));
    crate::a11y::label(spinner.upcast_ref::<gtk::Widget>(), &gettext("Connecting…"));
    connect
        .bind_property("sensitive", &spinner, "visible")
        .invert_boolean()
        .sync_create()
        .build();
    buttons.append(&spinner);
    buttons.append(&cancel);
    buttons.append(&connect);
    // The fields go insensitive with the focus in one of them: without a focus
    // in the dialog, Escape would not reach it.
    let weak_cancel = cancel.downgrade();
    let weak_uri = uri.downgrade();
    connect.connect_sensitive_notify(move |connect| {
        let (Some(cancel), Some(uri)) = (weak_cancel.upgrade(), weak_uri.upgrade()) else {
            return;
        };
        if !connect.is_sensitive() {
            cancel.grab_focus();
        } else if cancel.has_focus() {
            // The attempt failed: back to the address to mend it.
            let uri = uri.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(uri) = uri.upgrade() {
                    uri.grab_focus();
                }
            });
        }
    });
    footer.append(&buttons);
    let cancellable = Rc::new(RefCell::new(None::<gio::Cancellable>));
    let attempts = Rc::new(AttemptSequence::default());
    // "Always trust" outlives a failed attempt: the client does not ask about
    // a certificate again that it was told to trust.
    let trusted = ftp::TrustedOnSave::default();
    let active = cancellable.clone();
    let active_attempts = attempts.clone();
    dialog.connect_closed(move |_| {
        active_attempts.invalidate();
        if let Some(cancel) = active.borrow_mut().take() {
            cancel.cancel();
        }
    });
    let weak_dialog = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak_dialog.upgrade() {
            dialog.close();
        }
    });
    let weak_window = window.downgrade();
    let weak_dialog = dialog.downgrade();
    let cloud_bookmark = bookmark.clone();
    let cloud_remember = remember.clone();
    connect.connect_clicked(move |button| {
        if matches!(selected_kind(&types), ConnectType::Cloud(_)) {
            if let (Some(window), Some(dialog)) = (weak_window.upgrade(), weak_dialog.upgrade()) {
                connect_cloud(
                    &window,
                    &dialog,
                    side,
                    &cloud,
                    cloud_bookmark.is_active(),
                    cloud_remember.is_active(),
                    &error,
                    &error_details,
                    button,
                );
            }
            return;
        }
        let text = uri.text().to_string();
        // A user name (not a password) may stand in front of the host, as in
        // the address bar of a mounted place.
        if !valid_server_uri(&text, true) {
            error.set_text(&gettext(
                "Enter a valid server address without credentials, query, or fragment.",
            ));
            return;
        }
        let (Some(window), Some(dialog)) = (weak_window.upgrade(), weak_dialog.upgrade()) else {
            return;
        };
        error.set_text("");
        button.set_sensitive(false);
        uri.set_sensitive(false);
        types.set_sensitive(false);
        let cancel = gio::Cancellable::new();
        *cancellable.borrow_mut() = Some(cancel.clone());
        let attempt = attempts.begin();
        if builtin::handles(&text) {
            connect_builtin(
                &window,
                &dialog,
                side,
                &text,
                &cancel,
                BuiltinConnect {
                    attempts: attempts.clone(),
                    attempt,
                    cancellable: cancellable.clone(),
                    error: error.clone(),
                    widgets: [
                        button.clone().upcast(),
                        uri.clone().upcast(),
                        types.clone().upcast(),
                    ],
                    bookmark: bookmark.is_active(),
                    remember: remember.clone(),
                    trusted: trusted.clone(),
                },
            );
            return;
        }
        let operation = gio::MountOperation::new();
        prevent_password_saving(&operation);
        let plan = Rc::new(AuthPlan {
            ssh: ssh::SshPlan::for_uri(&text),
            ..AuthPlan::default()
        });
        let finished = Cell::new(false);
        let timeout_cancel = cancel.clone();
        let timeout_attempts = attempts.clone();
        let timeout_error = error.clone();
        let timeout_button = button.clone();
        let timeout_uri = uri.clone();
        let timeout_types = types.clone();
        let timeout_active = cancellable.clone();
        let timeout = ConnectTimeout::watch(&window, &operation, move || {
            if timeout_attempts.invalidate_if_current(attempt) {
                timeout_cancel.cancel();
                timeout_active.borrow_mut().take();
                timeout_error.set_text(&gettext("Connection timed out."));
                timeout_button.set_sensitive(true);
                timeout_uri.set_sensitive(true);
                timeout_types.set_sensitive(true);
            }
        });
        install_auth(&operation, &dialog, &cancel, plan.clone());
        let weak_window = window.downgrade();
        let weak_dialog = dialog.downgrade();
        let error = error.clone();
        let button = button.clone();
        let uri_entry = uri.clone();
        let types = types.clone();
        let bookmark = bookmark.is_active();
        let remember = remember.clone();
        let cancellable = cancellable.clone();
        let callback_attempts = attempts.clone();
        let callback_cancel = cancel.clone();
        let mount_uri = text.clone();
        mount_server(&mount_uri, &operation, &cancel, move |result| {
            if finished.replace(true) {
                return;
            }
            let is_current = callback_attempts.is_current(attempt);
            timeout.stop();
            if is_current {
                cancellable.borrow_mut().take();
            }
            let Some(window) = weak_window.upgrade() else {
                return;
            };
            let mounted = result.is_ok()
                || result
                    .as_ref()
                    .is_err_and(|e| e.matches(gio::IOErrorEnum::AlreadyMounted));
            if mounted {
                let location = Location::Remote { uri: text.clone() };
                if !is_current {
                    return;
                }
                let Some(dialog) = weak_dialog.upgrade() else {
                    return;
                };
                if bookmark {
                    let captured = plan.captured.borrow_mut().take().map(|mut login| {
                        login.remember = remember.is_active();
                        login
                    });
                    save_connected_location(&window, &text, captured, None);
                }
                ssh::after_mount(&window, &plan);
                window.dispatch(Msg::SwitchActiveTo(side));
                window.dispatch(Msg::Navigate(location));
                dialog.close();
                return;
            } else if !is_current {
                return;
            } else if callback_cancel.is_cancelled() {
                if timeout.expired() {
                    error.set_text(&gettext("Connection timed out."));
                } else {
                    error.set_text(&gettext("Connection cancelled."));
                }
            } else if let Err(failure) = result {
                let message = failure.message().to_owned();
                let parent = weak_dialog.upgrade().map(Cast::upcast::<gtk::Widget>);
                let plan = plan.clone();
                let error = error.clone();
                let retry_button = button.downgrade();
                glib::spawn_future_local(async move {
                    let explained = match &parent {
                        Some(parent) => ssh::explain_failure(parent, &plan, &message).await,
                        None => None,
                    };
                    match explained {
                        // The host keys are trusted now: connect again.
                        Some(ssh::Explained::Retry) => {
                            if let Some(button) = retry_button.upgrade() {
                                button.emit_clicked();
                            }
                        }
                        Some(ssh::Explained::Refused) => {
                            error.set_text(&gettext("Connection cancelled."));
                        }
                        Some(
                            ssh::Explained::HostKeyChanged(text) | ssh::Explained::Login(text),
                        ) => error.set_text(&text),
                        Some(ssh::Explained::Unreached(reason)) => error.set_text(
                            &gettext("Connection failed: {message}").fill(&[("message", &reason)]),
                        ),
                        // Translators: {message} is the reason, as reported by the system.
                        None => error.set_text(
                            &gettext("Connection failed: {message}").fill(&[("message", &message)]),
                        ),
                    }
                });
            }
            button.set_sensitive(true);
            uri_entry.set_sensitive(true);
            types.set_sensitive(true);
        });
    });
    crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &connect);
    if initial.is_none() {
        // Once on screen, after the dialog has given the focus: typing goes
        // on after "sftp://" instead of replacing it. Only then: the field
        // is shown again when the protocol changes.
        let shown = Cell::new(false);
        uri_field.connect_map(move |field| {
            if shown.replace(true) {
                return;
            }
            let field = field.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(field) = field.upgrade() {
                    field.grab_focus_without_selecting();
                    field.set_position(-1);
                }
            });
        });
    }
    dialog.present(Some(window));
    // With the address filled in, Enter is to connect, not to open the list
    // of protocols.
    if initial.is_some() && WidgetExt::is_visible(&uri_field) {
        uri_field.grab_focus();
    }
}

/// The Connect to server dialog's state for one attempt of a built-in client.
struct BuiltinConnect {
    attempts: Rc<AttemptSequence>,
    attempt: u64,
    cancellable: Rc<RefCell<Option<gio::Cancellable>>>,
    error: gtk::Label,
    /// Insensitive while connecting.
    widgets: [gtk::Widget; 3],
    bookmark: bool,
    remember: gtk::CheckButton,
    trusted: ftp::TrustedOnSave,
}

/// Connects to `text` from the Connect to server dialog with the built-in
/// client of its scheme; on success the location is saved (when asked) and opened.
fn connect_builtin(
    window: &LcmdWindow,
    dialog: &adw::Dialog,
    side: Side,
    text: &str,
    cancel: &gio::Cancellable,
    state: BuiltinConnect,
) {
    let weak_window = window.downgrade();
    let weak_dialog = dialog.downgrade();
    let text = text.to_owned();
    let connect = if ftp::handles(&text) {
        ftp::connect_uri
    } else {
        sftp::connect_uri
    };
    // Offered in the certificate question only when the location will be
    // saved, and stored only with it.
    let on_save = state.bookmark.then(|| state.trusted.clone());
    connect(
        window,
        dialog.upcast_ref(),
        &text.clone(),
        cancel,
        on_save,
        move |result: Result<Option<CapturedLogin>, MountFailure>| {
            let is_current = state.attempts.is_current(state.attempt);
            if is_current {
                state.cancellable.borrow_mut().take();
            }
            for widget in &state.widgets {
                widget.set_sensitive(true);
            }
            let Some(window) = weak_window.upgrade() else {
                return;
            };
            if !is_current {
                return;
            }
            match result {
                Ok(captured) => {
                    let Some(dialog) = weak_dialog.upgrade() else {
                        return;
                    };
                    if state.bookmark {
                        let captured = captured.map(|mut login| {
                            login.remember = state.remember.is_active();
                            login
                        });
                        let certificate = ftp::trusted_for(&state.trusted, &text);
                        save_connected_location(&window, &text, captured, certificate);
                    }
                    window.dispatch(Msg::SwitchActiveTo(side));
                    window.dispatch(Msg::Navigate(Location::Remote { uri: text }));
                    dialog.close();
                }
                Err(failure) => state.error.set_text(&failure.message()),
            }
        },
    );
}

/// Connects to the cloud storage entered in the Connect to server dialog: the
/// typed secret goes to the backend (and, with "Remember password", to the
/// credential store), never into the configuration.
#[allow(clippy::too_many_arguments)]
fn connect_cloud(
    window: &LcmdWindow,
    dialog: &adw::Dialog,
    side: Side,
    fields: &crate::network::cloud_form::CloudFields,
    save: bool,
    remember: bool,
    error: &gtk::Label,
    details: &Rc<crate::network::cloud_form::FailureDetails>,
    button: &gtk::Button,
) {
    use lcmd_core::network::{CredentialMode, CredentialStorage, NetworkLocation, Secret};
    let fail = |message: &str, row: Option<&adw::EntryRow>| {
        error.set_text(message);
        if let Some(row) = row {
            row.add_css_class("error");
            row.grab_focus();
        }
    };
    let base = match NetworkLocation::new("", "") {
        Ok(base) => base,
        Err(problem) => return fail(&crate::network::credentials::describe(&problem), None),
    };
    let location = match fields.entered_location(base, "") {
        Ok(location) => location,
        Err((message, row)) => return fail(&message, row.as_ref()),
    };
    let secret = if location.credential == CredentialMode::Ask {
        let typed = fields.secret.text();
        if typed.is_empty() {
            error.set_text(&gettext("Enter the secret."));
            fields.secret.grab_focus();
            return;
        }
        Some(Secret::new(typed.as_str()))
    } else {
        None
    };
    let storage_on =
        window.config_snapshot().network.credential_storage != CredentialStorage::Never;
    let keep = secret.clone().filter(|_| save && remember && storage_on);
    error.set_text(&gettext("Connecting…"));
    button.set_sensitive(false);
    let weak_window = window.downgrade();
    let weak_dialog = dialog.downgrade();
    let error = error.clone();
    let details = details.clone();
    let button = button.clone();
    let secret_row = fields.secret.clone();
    let tested = location.clone();
    crate::network::cloud::test(window, &tested, secret, move |result| {
        button.set_sensitive(true);
        let Some(window) = weak_window.upgrade() else {
            return;
        };
        match result {
            Ok(()) => {
                secret_row.set_text("");
                error.set_text("");
                if save {
                    save_cloud_location(&window, location.clone(), keep);
                }
                let uri = location
                    .cloud()
                    .map_or_else(|| location.uri.clone(), |cloud| cloud.to_uri());
                navigate_to(&window, side, &uri);
                if let Some(dialog) = weak_dialog.upgrade() {
                    dialog.close();
                }
            }
            Err(None) => error.set_text(&gettext("Connection cancelled.")),
            // Translators: {message} is the reason, as reported by the system.
            Err(Some(failure)) => {
                error.set_text(
                    &gettext("Connection failed: {message}").fill(&[("message", &failure.summary)]),
                );
                details.set(failure.detail.as_deref());
            }
        }
    });
}

/// Saves a cloud location connected to from the dialog (replacing the
/// settings of a saved location with the same address); `secret` is saved in
/// the credential store when given.
fn save_cloud_location(
    window: &LcmdWindow,
    mut location: lcmd_core::network::NetworkLocation,
    secret: Option<lcmd_core::network::Secret>,
) {
    use lcmd_core::network::CredentialMode;
    let mut locations = window.config_snapshot().network.locations;
    if secret.is_some() {
        location.credential = CredentialMode::Stored;
    }
    let index = if let Some(index) = locations.iter().position(|item| item.uri == location.uri) {
        let existing = &mut locations[index];
        location.id.clone_from(&existing.id);
        location.name.clone_from(&existing.name);
        location.secret = existing.secret.take();
        location.in_keyring = existing.in_keyring;
        location.extra = std::mem::take(&mut existing.extra);
        *existing = location;
        index
    } else {
        locations.push(location);
        locations.len() - 1
    };
    let id = locations[index].id.clone();
    if let Err(message) = window.save_config_setting("network.locations", &locations) {
        window.show_setting_error(&message);
        return;
    }
    if let Some(secret) = secret {
        let window = window.clone();
        glib::spawn_future_local(async move {
            if let Err(message) = crate::network::credentials::save(&window, &id, secret).await {
                // Translators: {message} is the reason, a sentence.
                window.show_setting_error(
                    &gettext("The password was not saved: {message}")
                        .fill(&[("message", &message)]),
                );
            }
        });
    }
}

/// The saved locations in the Connect to server dialog: activating one
/// connects to it with its saved login; "Manage…" opens the manager.
fn populate_saved_locations(
    window: &LcmdWindow,
    side: Side,
    dialog: &adw::Dialog,
    container: &gtk::Box,
) {
    let config = window.config_snapshot();
    let locations = config.network.locations;
    let heading = gtk::Label::new(Some(&gettext("Saved locations")));
    heading.set_xalign(0.0);
    heading.add_css_class("heading");
    heading.set_visible(!locations.is_empty());
    container.append(&heading);
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    for location in &locations {
        // The address of a place of a plugin is lcmd's own: say what it is.
        let address = if location.plugin_place().is_some() {
            crate::plugins::places::kind_text(location, &config.plugins)
                .or_else(|| crate::plugins::places::problem(location, &config.plugins))
                .unwrap_or_default()
        } else {
            location.uri.clone()
        };
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&location.display_name()))
            .subtitle(glib::markup_escape_text(&address))
            .activatable(true)
            .build();
        row.set_tooltip_text(Some(&gettext(location.credential_state().description())));
        let weak_window = window.downgrade();
        let weak_dialog = dialog.downgrade();
        let location = location.clone();
        row.connect_activated(move |_| {
            if let Some(dialog) = weak_dialog.upgrade() {
                dialog.close();
            }
            if let Some(window) = weak_window.upgrade() {
                connect_location(&window, side, &location);
            }
        });
        list.append(&row);
    }
    list.set_visible(!locations.is_empty());
    container.append(&list);
    let manage = gtk::Button::with_label(&gettext("Manage…"));
    manage.set_halign(gtk::Align::Start);
    manage.set_margin_top(8);
    manage.set_tooltip_text(Some(&gettext("Manage network locations")));
    let weak_window = window.downgrade();
    let weak_dialog = dialog.downgrade();
    manage.connect_clicked(move |_| {
        if let Some(dialog) = weak_dialog.upgrade() {
            dialog.close();
        }
        if let Some(window) = weak_window.upgrade() {
            crate::network::net_locations::open(&window);
        }
    });
    container.append(&manage);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::patience::PATIENCE;
    #[cfg(unix)]
    use crate::tests::patience::PATIENCE_SECS;

    #[test]
    fn the_user_of_a_mount_picks_the_saved_location() {
        let saved = |name: &str, user: &str| lcmd_core::network::NetworkLocation {
            name: name.to_owned(),
            uri: "sftp://localhost/".to_owned(),
            username: Some(user.to_owned()),
            ..lcmd_core::network::NetworkLocation::default()
        };
        let locations = [saved("first", "test"), saved("second", "other")];
        let found = |uri: &str| saved_location_for(&locations, uri).map(|found| found.name);
        assert_eq!(found("sftp://other@localhost/a"), Some("second".to_owned()));
        assert_eq!(found("sftp://test@localhost/"), Some("first".to_owned()));
        assert_eq!(found("sftp://localhost/"), Some("first".to_owned()));
        assert_eq!(found("sftp://third@localhost/"), Some("first".to_owned()));
        assert!(valid_location_uri("sftp://other@localhost/"));
        assert!(!valid_location_uri("sftp://other:secret@localhost/"));
        assert!(!valid_uri("sftp://other@localhost/"));
    }

    #[test]
    fn the_address_field_keeps_what_the_dialog_can_connect_to() {
        let builtin: fn(&str) -> bool = |uri| uri.starts_with("sftp://");
        let off: fn(&str) -> bool = |_| false;
        let typed = "sftp://user@host:2222/path";
        // With GVfs every address stays.
        assert_eq!(address_field_text(Some(typed), true, off), typed);
        assert_eq!(
            address_field_text(Some("smb://h/s"), true, off),
            "smb://h/s"
        );
        // Without it only what the built-in SFTP client serves.
        assert_eq!(address_field_text(Some(typed), false, builtin), typed);
        assert_eq!(
            address_field_text(Some("smb://h/s"), false, builtin),
            "sftp://"
        );
        assert_eq!(address_field_text(Some(typed), false, off), "sftp://");
        assert_eq!(address_field_text(None, false, builtin), "sftp://");
    }

    #[test]
    fn retry_finds_the_saved_location_of_a_server() {
        let saved = |uri: &str| lcmd_core::network::NetworkLocation {
            uri: uri.to_owned(),
            ..lcmd_core::network::NetworkLocation::default()
        };
        let locations = [
            saved("sftp://alpha/srv/data"),
            saved("sftp://beta:2222/"),
            saved("smb://beta/share"),
        ];
        let found = |uri: &str| saved_location_for(&locations, uri).map(|found| found.uri);

        assert_eq!(authority_prefix("sftp://beta:2222/a/b"), "sftp://beta:2222");
        assert_eq!(authority_prefix("smb://beta"), "smb://beta");
        // Inside a saved location, and beside it on the same server.
        assert_eq!(
            found("sftp://alpha/srv/data/deep/er"),
            Some("sftp://alpha/srv/data".to_owned())
        );
        assert_eq!(
            found("sftp://alpha/home"),
            Some("sftp://alpha/srv/data".to_owned())
        );
        // The scheme and port are part of the server.
        assert_eq!(
            found("smb://beta/share/x"),
            Some("smb://beta/share".to_owned())
        );
        assert_eq!(found("sftp://beta/x"), None);
        assert_eq!(found("ftp://gamma/"), None);
        // A longer name is not inside the saved folder, but is on its server.
        assert_eq!(
            found("smb://beta/shared"),
            Some("smb://beta/share".to_owned())
        );
    }

    fn wait_for(mut condition: impl FnMut() -> bool, seconds: u64) {
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
        while !condition() {
            while context.pending() {
                context.iteration(false);
            }
            assert!(std::time::Instant::now() < deadline, "UI smoke timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn children(widget: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
        let mut result = Vec::new();
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            result.push(current);
        }
        result
    }

    // GVfs (network places) is not available on Windows.
    #[cfg(unix)]
    #[test]
    #[ignore = "requires a display, a GVFS session and a dedicated GTK thread"]
    #[allow(clippy::too_many_lines)]
    fn connect_wrong_host_and_timeout_ui_smoke() {
        gtk::init().unwrap();
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        assert!(available(), "GVFS network backends are unavailable");
        let app = adw::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.networktest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let config_path = format!("target/lcmd-network-smoke-{}", std::process::id());
        assert!(!std::path::Path::new(&config_path).exists());
        let mut store = lcmd_core::ConfigStore::open_at(config_path).unwrap();
        // Far longer than a name lookup takes on a busy machine: the time limit
        // is checked further down.
        store.config_mut().network.connect_timeout_seconds = 60;
        let config = store.config().clone();
        let config_store = Rc::new(RefCell::new(Some(store)));
        let window = LcmdWindow::new(
            &app,
            lcmd_core::AppState::default(),
            crate::window::WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: config_store.clone(),
            },
        );
        window.present();
        present(
            &window,
            Side::Left,
            Some("sftp://lcmd-nonexistent.invalid/"),
        );
        let dialog = window.visible_dialog().expect("Connect dialog");
        let outer = dialog.child().unwrap().downcast::<gtk::Box>().unwrap();
        let outer_children = children(&outer);
        let scroller = outer_children[0]
            .clone()
            .downcast::<gtk::ScrolledWindow>()
            .unwrap();
        let content = scroller
            .child()
            .and_then(|viewport| viewport.downcast::<gtk::Viewport>().ok())
            .and_then(|viewport| viewport.child())
            .and_then(|child| child.downcast::<gtk::Box>().ok())
            .unwrap();
        let widgets = children(&content);
        // Before them: the heading and each field's caption.
        let types = widgets[2].clone().downcast::<gtk::DropDown>().unwrap();
        let uri = widgets[4].clone().downcast::<gtk::Entry>().unwrap();
        // widgets[5] is the cloud storage list, hidden for server types.
        let footer_children = children(&outer_children[1]);
        let error = footer_children[0].clone().downcast::<gtk::Label>().unwrap();
        // (The spinner in front of them is not a button.)
        let buttons: Vec<gtk::Widget> = children(&footer_children[2])
            .into_iter()
            .filter(glib::object::ObjectExt::is::<gtk::Button>)
            .collect();
        let cancel_button = buttons[0].clone().downcast::<gtk::Button>().unwrap();
        let connect = buttons[1].clone().downcast::<gtk::Button>().unwrap();

        connect.emit_clicked();
        assert!(!connect.is_sensitive());
        let responsive = Rc::new(Cell::new(false));
        let tick = responsive.clone();
        glib::idle_add_local_once(move || tick.set(true));
        wait_for(|| !error.text().is_empty(), 65);
        assert!(
            responsive.get(),
            "main loop did not dispatch an idle callback"
        );
        // The same with a network ("Hostname not known" of GVfs) and without
        // one (only "Connection failed", as ssh could not ask).
        assert_eq!(
            error.text(),
            format!(
                "Connection failed: {}",
                lcmd_core::network::name_lookup_failed()
            )
        );
        assert!(connect.is_sensitive() && uri.is_sensitive() && types.is_sensitive());
        eprintln!("network-smoke: wrong-host error: {}", error.text());

        config_store
            .borrow_mut()
            .as_mut()
            .unwrap()
            .config_mut()
            .network
            .connect_timeout_seconds = 1;
        TEST_HOLD_MOUNT.set(true);
        connect.emit_clicked();
        assert!(!connect.is_sensitive() && !uri.is_sensitive() && !types.is_sensitive());
        let start = std::time::Instant::now();
        wait_for(|| error.text() == "Connection timed out.", PATIENCE_SECS);
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(900));
        assert!(connect.is_sensitive() && uri.is_sensitive() && types.is_sensitive());
        let (cancel, callback) =
            TEST_PENDING_MOUNT.with_borrow_mut(|pending| pending.take().unwrap());
        assert!(cancel.is_cancelled());
        connect.emit_clicked();
        assert!(error.text().is_empty() && !connect.is_sensitive());
        callback(Err(glib::Error::new(
            gio::IOErrorEnum::Failed,
            "late failure",
        )));
        assert!(error.text().is_empty() && !connect.is_sensitive());
        let (retry_cancel, retry_callback) =
            TEST_PENDING_MOUNT.with_borrow_mut(|pending| pending.take().unwrap());
        TEST_HOLD_MOUNT.set(false);
        cancel_button.emit_clicked();
        wait_for(|| window.visible_dialog().is_none(), PATIENCE_SECS);
        assert!(retry_cancel.is_cancelled());
        retry_callback(Err(glib::Error::new(
            gio::IOErrorEnum::Cancelled,
            "cancelled",
        )));
        eprintln!(
            "network-smoke: configured 1s timeout after {elapsed:?}; stale callback ignored; retry cancelled"
        );
        window.close();
    }

    #[test]
    #[ignore = "requires a graphical display; run in its own process"]
    fn connect_to_server_starts_in_the_address() {
        gtk::init().unwrap();
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.connectfocustest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let path = format!("target/lcmd-connect-focus-{}", std::process::id());
        let store = lcmd_core::ConfigStore::open_at(path).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            lcmd_core::AppState::default(),
            crate::window::WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.present();
        present(&window, Side::Left, None);
        let focused_entry = || {
            gtk::prelude::GtkWindowExt::focus(&window)?
                .ancestor(gtk::Entry::static_type())
                .and_downcast::<gtk::Entry>()
        };
        let end = std::time::Instant::now() + crate::tests::patience::PATIENCE;
        while focused_entry().is_none() && std::time::Instant::now() < end {
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(5));
        }
        let entry = focused_entry().expect("the focus is in an entry");
        assert_eq!(entry.text(), "sftp://");
        // Nothing selected: typing adds the server to the protocol.
        assert_eq!(entry.selection_bounds(), None);
        assert_eq!(entry.position(), 7);
        window.close();
    }

    /// The connect timeout is the server's: the time the user takes to
    /// answer a password question does not count, silence after it does.
    #[cfg(unix)]
    #[test]
    #[ignore = "requires a graphical display; run in its own process"]
    fn connect_timeout_waits_while_the_password_is_asked() {
        gtk::init().unwrap();
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.asktimeouttest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let path = format!("target/lcmd-ask-timeout-{}", std::process::id());
        let mut store = lcmd_core::ConfigStore::open_at(path).unwrap();
        store.config_mut().network.connect_timeout_seconds = 1;
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            lcmd_core::AppState::default(),
            crate::window::WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.present();
        TEST_HOLD_MOUNT.set(true);
        let location = lcmd_core::network::NetworkLocation {
            uri: "smb://lcmd-nonexistent.invalid/share".into(),
            ..Default::default()
        };
        let result = Rc::new(RefCell::new(None));
        let done = result.clone();
        let cancel = mount_location(&window, &window, &location, move |outcome| {
            *done.borrow_mut() = Some(outcome);
        });
        wait_for(
            || TEST_PENDING_OPERATION.with_borrow(Option::is_some),
            PATIENCE_SECS,
        );
        let operation = TEST_PENDING_OPERATION.with_borrow_mut(|o| o.take().unwrap());
        operation.emit_by_name::<()>(
            "ask-password",
            &[
                &"Enter credentials",
                &"user",
                &"",
                &gio::AskPasswordFlags::NEED_PASSWORD,
            ],
        );
        let question = window.visible_dialog().expect("password question");
        let pass = |millis| {
            let start = std::time::Instant::now();
            wait_for(
                || start.elapsed() >= Duration::from_millis(millis),
                PATIENCE_SECS,
            );
        };
        pass(2000);
        assert!(!cancel.is_cancelled(), "timed out while asking");
        assert_eq!(window.visible_dialog(), Some(question));
        operation.reply(gio::MountOperationResult::Handled);
        let answered = std::time::Instant::now();
        wait_for(|| cancel.is_cancelled(), PATIENCE_SECS);
        assert!(answered.elapsed() >= Duration::from_millis(900));
        assert!(finish_held_mount_for_test(Err(glib::Error::new(
            gio::IOErrorEnum::Cancelled,
            "cancelled",
        ))));
        wait_for(|| result.borrow().is_some(), PATIENCE_SECS);
        assert_eq!(*result.borrow(), Some(Err(MountFailure::TimedOut)));
        window.close();
    }

    // Mounting an address is GVfs', which Windows does not have.
    #[cfg(unix)]
    #[test]
    #[ignore = "requires a graphical display; run in its own process"]
    fn connect_dialog_accepts_an_address_with_a_user() {
        gtk::init().unwrap();
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        assert!(available(), "GVFS network backends are unavailable");
        let app = adw::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.userurltest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        // The test script runs every test in a throwaway copy of the crates.
        let path = format!("target/lcmd-user-url-{}", std::process::id());
        let store = lcmd_core::ConfigStore::open_at(path).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            lcmd_core::AppState::default(),
            crate::window::WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.present();
        // What the address bar shows for a mounted place, typed again.
        let typed = "sftp://me@lcmd-nonexistent.invalid/dir";
        TEST_HOLD_MOUNT.set(true);
        present(&window, Side::Left, Some(typed));
        let dialog = window.visible_dialog().expect("Connect dialog");
        let outer = dialog.child().unwrap().downcast::<gtk::Box>().unwrap();
        let footer = children(&children(&outer)[1]);
        let error = footer[0].clone().downcast::<gtk::Label>().unwrap();
        let connect = children(&footer[2])
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .nth(1)
            .unwrap();
        connect.emit_clicked();
        assert_eq!(error.text(), "");
        assert!(TEST_PENDING_MOUNT.with_borrow_mut(Option::take).is_some());
        TEST_HOLD_MOUNT.set(false);

        // "Save as network location" keeps the user apart from the address.
        save_connected_location(&window, typed, None, None);
        save_connected_location(&window, typed, None, None);
        let locations = window.config_snapshot().network.locations;
        assert_eq!(locations.len(), 1);
        assert_eq!(locations[0].uri, "sftp://lcmd-nonexistent.invalid/dir");
        assert_eq!(locations[0].username.as_deref(), Some("me"));
        window.close();
    }

    #[test]
    fn server_uris_do_not_allow_secrets() {
        for uri in ["sftp://example.org/a", "smb://host/share", "davs://host/"] {
            assert!(valid_uri(uri), "{uri}");
        }
        for uri in [
            "sftp://user:password@host/",
            "sftp://user%3Apassword@host/",
            "sftp://user@host/",
            "sftp://host/?password=x",
            "sftp://host/#secret",
            "file:///etc",
            "sftp://",
            "sftp://host/\n",
        ] {
            assert!(!valid_uri(uri), "{uri}");
        }
    }

    #[test]
    fn network_namespace_is_a_valid_location_but_not_a_server() {
        assert!(valid_location_uri("network:///"));
        assert!(valid_location_uri("network:///servers"));
        assert!(!valid_uri("network:///"));
        assert!(!valid_location_uri("network://host/share"));
        assert!(!valid_location_uri("network:///share?query"));
    }

    #[test]
    fn timed_out_attempt_cannot_invalidate_a_retry() {
        let attempts = AttemptSequence::default();
        let first = attempts.begin();
        assert!(attempts.invalidate_if_current(first));
        assert!(!attempts.is_current(first));

        let retry = attempts.begin();
        assert!(attempts.is_current(retry));
        assert!(!attempts.invalidate_if_current(first));
        assert!(attempts.is_current(retry));
    }

    /// `GVfs`'s message starts with the title of the question; the dialog
    /// says it once.
    #[test]
    fn the_first_line_of_a_password_request_is_its_title() {
        assert_eq!(
            title_and_question("Authentication Required\nEnter user and password for “nas”:"),
            (
                "Authentication required".to_owned(),
                "Enter user and password for “nas”:"
            )
        );
        for message in ["Enter credentials", "Enter credentials\n", "\nEnter"] {
            assert_eq!(
                title_and_question(message),
                ("Authentication required".to_owned(), message)
            );
        }
    }

    #[test]
    fn mount_operation_never_saves_passwords() {
        let operation = gio::MountOperation::new();
        prevent_password_saving(&operation);
        assert_eq!(operation.password_save(), gio::PasswordSave::Never);
    }

    #[test]
    #[ignore = "requires a display and a dedicated GTK thread"]
    fn a_login_that_is_asked_again_was_not_accepted() {
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        gtk::init().unwrap();
        adw::init().unwrap();
        let window = adw::Window::new();
        window.present();
        let operation = gio::MountOperation::new();
        let cancel = gio::Cancellable::new();
        install_auth(&operation, &window, &cancel, Rc::new(AuthPlan::default()));
        let pump = || {
            let end = std::time::Instant::now() + Duration::from_millis(500);
            while std::time::Instant::now() < end {
                glib::MainContext::default().iteration(false);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let texts = |dialog: &adw::Dialog| {
            let content = dialog.child().unwrap().downcast::<gtk::Box>().unwrap();
            children(&content)
        };
        for (flags, refusal) in [
            (
                gio::AskPasswordFlags::NEED_PASSWORD,
                "The server did not accept the password.",
            ),
            (
                gio::AskPasswordFlags::NEED_USERNAME | gio::AskPasswordFlags::NEED_PASSWORD,
                "The server did not accept the user name and password.",
            ),
        ] {
            let question = format!("Enter the login {}", flags.bits());
            for attempt in 0..2 {
                crate::a11y::take_announcements();
                operation.emit_by_name::<()>("ask-password", &[&question, &"user", &"", &flags]);
                pump();
                let dialog = window.visible_dialog().expect("authentication dialog");
                let parts = texts(&dialog);
                let said = parts.iter().any(|part| {
                    part.downcast_ref::<gtk::Label>()
                        .is_some_and(|label| label.text() == refusal)
                });
                assert_eq!(said, attempt == 1, "{refusal} at attempt {attempt}");
                assert_eq!(
                    crate::a11y::take_announcements().contains(&refusal.to_owned()),
                    attempt == 1
                );
                let buttons = children(parts.last().unwrap());
                buttons[1]
                    .clone()
                    .downcast::<gtk::Button>()
                    .unwrap()
                    .emit_clicked();
                pump();
            }
        }
    }

    #[test]
    #[ignore = "requires a display and a dedicated GTK thread"]
    fn the_login_of_an_sftp_address_starts_with_the_configured_user() {
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        gtk::init().unwrap();
        adw::init().unwrap();
        let window = adw::Window::new();
        window.present();
        ssh::set_configured_user_for_test("alice");
        let operation = gio::MountOperation::new();
        let plan = AuthPlan {
            ssh: ssh::SshPlan::for_uri("sftp://nas/"),
            ..AuthPlan::default()
        };
        install_auth(&operation, &window, &gio::Cancellable::new(), Rc::new(plan));
        let pump = || {
            let end = std::time::Instant::now() + Duration::from_millis(500);
            while std::time::Instant::now() < end {
                glib::MainContext::default().iteration(false);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        pump();
        operation.emit_by_name::<()>(
            "ask-password",
            &[
                &"Enter user and password",
                &"me",
                &"",
                &(gio::AskPasswordFlags::NEED_USERNAME | gio::AskPasswordFlags::NEED_PASSWORD),
            ],
        );
        pump();
        let dialog = window.visible_dialog().expect("authentication dialog");
        let content = dialog.child().unwrap().downcast::<gtk::Box>().unwrap();
        assert!(children(&content).iter().any(|child| {
            child
                .downcast_ref::<gtk::Entry>()
                .is_some_and(|entry| entry.text() == "alice")
        }));
    }

    #[test]
    #[ignore = "requires a display and a dedicated GTK thread"]
    fn the_login_question_starts_at_the_first_field_still_needed() {
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        gtk::init().unwrap();
        adw::init().unwrap();
        let window = adw::Window::new();
        window.present();
        let pump = || {
            let end = std::time::Instant::now() + Duration::from_millis(500);
            while std::time::Instant::now() < end {
                glib::MainContext::default().iteration(false);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let smb = gio::AskPasswordFlags::NEED_USERNAME
            | gio::AskPasswordFlags::NEED_DOMAIN
            | gio::AskPasswordFlags::NEED_PASSWORD;
        // The user and domain suggested, and the number of the field that
        // gets the focus: user, domain, password.
        for (user, domain, expected) in
            [("me", "WORKGROUP", 2), ("me", "", 1), ("", "WORKGROUP", 0)]
        {
            let operation = gio::MountOperation::new();
            let cancel = gio::Cancellable::new();
            install_auth(&operation, &window, &cancel, Rc::new(AuthPlan::default()));
            operation
                .emit_by_name::<()>("ask-password", &[&"Enter the login", &user, &domain, &smb]);
            pump();
            let dialog = window.visible_dialog().expect("authentication dialog");
            let content = dialog.child().unwrap().downcast::<gtk::Box>().unwrap();
            let fields: Vec<gtk::Widget> = children(&content)
                .into_iter()
                .filter(|part| part.is::<gtk::Entry>() || part.is::<gtk::PasswordEntry>())
                .collect();
            assert_eq!(fields.len(), 3);
            let focus = gtk::prelude::GtkWindowExt::focus(&window).expect("a focused field");
            let focused = fields
                .iter()
                .position(|field| focus == *field || focus.is_ancestor(field));
            assert_eq!(focused, Some(expected), "{user:?} {domain:?}");
            dialog.force_close();
            pump();
        }
    }

    #[test]
    #[ignore = "requires a display and a dedicated GTK thread"]
    fn cancelling_authentication_aborts_mount() {
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        gtk::init().unwrap();
        adw::init().unwrap();
        let window = adw::Window::new();
        window.present();
        let (parent, _) = auth_form("Parent");
        parent.present(Some(&window));
        let operation = gio::MountOperation::new();
        let cancel = gio::Cancellable::new();
        install_auth(&operation, &parent, &cancel, Rc::new(AuthPlan::default()));
        let reply = Rc::new(RefCell::new(Vec::new()));
        let recorded = reply.clone();
        operation.connect_reply(move |_, result| recorded.borrow_mut().push(result));
        operation.emit_by_name::<()>(
            "ask-password",
            &[
                &"Enter credentials",
                &"user",
                &"",
                &(gio::AskPasswordFlags::NEED_USERNAME | gio::AskPasswordFlags::NEED_PASSWORD),
            ],
        );
        let auth = window.visible_dialog().expect("authentication dialog");
        assert_ne!(auth, parent);
        assert!(
            reply.borrow().is_empty(),
            "unexpected reply before user input"
        );
        // A user cannot click within the first frame.
        let content = auth.child().unwrap().downcast::<gtk::Box>().unwrap();
        let buttons = children(children(&content).last().unwrap());
        let cancel_button = buttons[0].clone().downcast::<gtk::Button>().unwrap();
        assert_eq!(cancel_button.label().as_deref(), Some("Cancel"));
        cancel_button.emit_clicked();
        while glib::MainContext::default().pending() {
            glib::MainContext::default().iteration(false);
        }
        assert!(reply.borrow().contains(&gio::MountOperationResult::Aborted));
        assert!(cancel.is_cancelled());
        let operation = gio::MountOperation::new();
        let cancel = gio::Cancellable::new();
        install_auth(&operation, &parent, &cancel, Rc::new(AuthPlan::default()));
        operation.emit_by_name::<()>(
            "ask-password",
            &[
                &"Enter credentials",
                &"user",
                &"",
                &gio::AskPasswordFlags::NEED_PASSWORD,
            ],
        );
        // Cancelled the moment the dialog appeared: it must still go away.
        cancel.cancel();
        let main_loop = glib::MainContext::default();
        let deadline = std::time::Instant::now() + PATIENCE;
        while window.visible_dialog() != Some(parent.clone())
            && std::time::Instant::now() < deadline
        {
            while main_loop.pending() {
                main_loop.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(window.visible_dialog(), Some(parent));
        window.close();
    }
}
