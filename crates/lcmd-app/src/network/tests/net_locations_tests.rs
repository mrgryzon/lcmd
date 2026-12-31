//! GUI tests of the Network locations window, saved passwords and the
//! stored-login answer of mount operations. The keyring is disabled, so
//! passwords go to the encrypted settings backend; no server is contacted
//! (password requests are emitted by the tests themselves). Each test is
//! ignored and must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::network::{
    CredentialMode, CredentialStorage, Lookup, NetworkLocation, Protocol, Secret,
};
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::network::net_locations::{EditForm, Manager};
use crate::window::{LcmdWindow, WindowOptions};

const PLAINTEXT: &str = "pl41ntext-Pa55word";

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: adw::Application,
}

impl Harness {
    fn new(id: &str, storage: CredentialStorage) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let work = directory.join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        // Never a keyring, and the key file inside the test's directory.
        crate::network::credentials::disable_keyring();
        crate::network::credentials::set_config_dir(Some(directory.join("config")));
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        store.config_mut().network.credential_storage = storage;
        store.save().unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&work)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            directory,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        assert!(
            crate::network::available(),
            "GVfs network backends are unavailable"
        );
        harness
    }

    fn pump(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn config_path(&self) -> PathBuf {
        self.directory.join("config")
    }

    fn config_text(&self) -> String {
        crate::tests::test_input::config_files_text(&self.config_path())
    }

    fn key_path(&self) -> PathBuf {
        self.directory.join("config").join("credentials.key")
    }

    fn locations(&self) -> Vec<NetworkLocation> {
        self.window.config_snapshot().network.locations
    }

    fn manager(&self) -> Rc<Manager> {
        crate::network::net_locations::open(&self.window);
        self.wait("manager open", &|| {
            crate::network::net_locations::current().is_some()
        });
        crate::network::net_locations::current().unwrap()
    }

    fn form(&self, manager: &Rc<Manager>) -> Rc<EditForm> {
        self.wait("form open", &|| manager.form.borrow().is_some());
        manager.form.borrow().clone().unwrap()
    }

    fn row_texts(manager: &Manager) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        let mut child = manager.list.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if let Ok(row) = widget.downcast::<adw::ActionRow>() {
                rows.push((
                    row.title().to_string(),
                    row.subtitle().unwrap_or_default().to_string(),
                ));
            }
        }
        rows
    }

    fn protocol_index(form: &EditForm, protocol: Protocol) -> u32 {
        let model = form.protocol.model().unwrap();
        (0..model.n_items())
            .find(|index| {
                model
                    .item(*index)
                    .and_downcast::<gtk::StringObject>()
                    .is_some_and(|item| item.string() == protocol.label())
            })
            .expect("protocol offered")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn texts(widget: &gtk::Widget, found: &mut Vec<String>) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        found.push(label.text().to_string());
    }
    if let Some(button) = widget.downcast_ref::<gtk::CheckButton>()
        && let Some(label) = button.label()
    {
        found.push(label.to_string());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        texts(&current, found);
        child = current.next_sibling();
    }
}

/// The texts of the labels of `widget` that are on screen.
fn shown_texts(widget: &gtk::Widget) -> Vec<String> {
    let mut found = Vec::new();
    if let Some(label) = widget.downcast_ref::<gtk::Label>()
        && label.is_mapped()
    {
        found.push(label.text().to_string());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        found.extend(shown_texts(&current));
        child = current.next_sibling();
    }
    found
}

fn assert_no_plaintext(path: &Path) {
    let text = crate::tests::test_input::config_files_text(path);
    assert!(
        !text.contains(PLAINTEXT),
        "plaintext in {}:\n{text}",
        path.display()
    );
}

fn widgets_of<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Vec<T> {
    let mut found = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(widget) = stack.pop() {
        if let Ok(item) = widget.clone().downcast::<T>() {
            found.push(item);
        }
        let mut child = widget.last_child();
        while let Some(current) = child {
            child = current.prev_sibling();
            stack.push(current);
        }
    }
    found
}

fn find_button(root: &impl IsA<gtk::Widget>, tooltip: &str) -> gtk::Button {
    widgets_of::<gtk::Button>(root.as_ref())
        .into_iter()
        .find(|button| button.tooltip_text().as_deref() == Some(tooltip))
        .unwrap_or_else(|| panic!("no button with tooltip {tooltip}"))
}

fn find_label_button(root: &gtk::Widget, label: &str) -> gtk::Button {
    widgets_of::<gtk::Button>(root)
        .into_iter()
        .find(|button| button.label().as_deref() == Some(label))
        .unwrap_or_else(|| panic!("no button {label}"))
}

fn check_button(root: &gtk::Widget, label: &str) -> gtk::CheckButton {
    widgets_of::<gtk::CheckButton>(root)
        .into_iter()
        .find(|button| button.label().as_deref() == Some(label))
        .unwrap_or_else(|| panic!("no check button {label}"))
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn network_locations_add_edit_duplicate_delete_with_an_encrypted_password() {
    let harness = Harness::new("netlocations", CredentialStorage::Encrypted);
    let manager = harness.manager();
    assert_eq!(Harness::row_texts(&manager).len(), 0);

    // Add: SFTP with a remembered password.
    EditForm::open(&manager, None);
    let form = harness.form(&manager);
    // The list of protocols shows the long names in full.
    gtk::prelude::WidgetExt::activate(&form.protocol);
    let long = "Azure Data Lake Storage (dfs)";
    let listed = || {
        widgets_of::<gtk::Label>(form.protocol.upcast_ref())
            .into_iter()
            .find(|label| label.text() == long && label.is_mapped())
    };
    harness.wait("the protocol list", &|| listed().is_some());
    Harness::pump(Duration::from_millis(200));
    assert!(!listed().unwrap().layout().is_ellipsized());
    for popover in widgets_of::<gtk::Popover>(form.protocol.upcast_ref()) {
        popover.popdown();
    }

    form.name.set_text("Office");
    form.protocol
        .set_selected(Harness::protocol_index(&form, Protocol::Sftp));
    form.host.set_text("office.example");
    form.port.set_text("2222");
    form.path.set_text("srv/data");
    form.username.set_text("alice");
    form.mode.set_selected(1);
    assert!(
        form.password.is_visible(),
        "password shown for Remember password"
    );
    assert!(!form.saved.is_visible(), "nothing saved yet");
    form.password.set_text(PLAINTEXT);
    crate::places::gui_tests::places_tests::screenshot("network-location-add-light");
    form.submit();
    harness.wait("form closed", &|| manager.form.borrow().is_none());
    harness.wait("password saved", &|| {
        harness
            .locations()
            .first()
            .is_some_and(|location| location.secret.is_some())
    });
    let added = harness.locations()[0].clone();
    assert_eq!(added.name, "Office");
    assert_eq!(added.uri, "sftp://office.example:2222/srv/data");
    assert_eq!(added.username.as_deref(), Some("alice"));
    assert_eq!(added.credential, CredentialMode::Stored);
    assert!(!added.in_keyring);
    harness.wait("subtitle", &|| {
        Harness::row_texts(&manager)
            == [(
                "Office".to_owned(),
                "sftp://office.example:2222/srv/data · Password stored encrypted in settings"
                    .to_owned(),
            )]
    });
    let sealed = added.secret.clone().unwrap();
    assert!(sealed.starts_with("v1:"));
    assert_no_plaintext(&harness.config_path());
    assert!(harness.config_text().contains(&sealed));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(harness.key_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // The stored password is found again (keyring first, then the settings).
    let location = added.clone();
    let lookup = Rc::new(RefCell::new(None));
    let result = lookup.clone();
    glib::spawn_future_local(async move {
        *result.borrow_mut() = Some(crate::network::credentials::lookup(&location).await);
    });
    harness.wait("lookup", &|| lookup.borrow().is_some());
    match lookup.borrow_mut().take().unwrap() {
        Lookup::Found { secret, backend } => {
            assert_eq!(secret.expose(), PLAINTEXT);
            assert_eq!(backend, lcmd_core::network::Backend::EncryptedSettings);
        }
        other => panic!("{other:?}"),
    }

    // Edit the name: the password (keyed by id) is kept and never shown.
    manager
        .list
        .select_row(manager.list.row_at_index(0).as_ref());
    EditForm::open(&manager, manager.selected());
    let form = harness.form(&manager);
    assert_eq!(form.password.text(), "", "the password is never read back");
    assert!(form.saved.is_visible(), "the saved state is shown");
    assert_eq!(form.saved.subtitle().as_deref(), Some("••••• saved"));
    assert_eq!(form.port.text(), "2222");
    assert_eq!(form.path.text(), "/srv/data");
    crate::places::gui_tests::places_tests::screenshot("network-location-edit-light");
    form.name.set_text("Office NAS");
    form.submit();
    harness.wait("form closed", &|| manager.form.borrow().is_none());
    let edited = harness.locations()[0].clone();
    assert_eq!(edited.name, "Office NAS");
    assert_eq!(edited.id, added.id);
    assert_eq!(edited.secret.as_deref(), Some(sealed.as_str()));
    crate::places::gui_tests::places_tests::screenshot("network-locations-light");

    // Inline validation keeps the form open.
    EditForm::open(&manager, None);
    let form = harness.form(&manager);
    form.submit();
    assert_eq!(form.error.text(), "Enter a host name.");
    assert!(form.host.has_css_class("error"));
    form.host.set_text("host");
    form.port.set_text("70000");
    form.submit();
    assert_eq!(
        form.error.text(),
        "The port must be a number from 1 to 65535."
    );
    // The message goes as the port is corrected, before the next Save.
    form.port.set_text("22");
    assert!(!form.error.is_visible() && !form.port.has_css_class("error"));
    form.dialog.close();
    harness.wait("form closed", &|| manager.form.borrow().is_none());
    assert_eq!(harness.locations().len(), 1);

    // Duplicate: a new id, no copied password.
    manager
        .list
        .select_row(manager.list.row_at_index(0).as_ref());
    find_button(&manager.dialog, "Duplicate location").emit_clicked();
    harness.wait("duplicated", &|| harness.locations().len() == 2);
    let copy = harness.locations()[1].clone();
    assert_eq!(copy.name, "Office NAS (copy)");
    assert_ne!(copy.id, added.id);
    assert_eq!(copy.secret, None);
    assert_eq!(copy.credential, CredentialMode::Ask);

    // Delete asks first; confirmed, the entry and its sealed password go.
    manager
        .list
        .select_row(manager.list.row_at_index(0).as_ref());
    find_button(&manager.dialog, "Delete location (Delete)").emit_clicked();
    harness.wait("confirmation", &|| {
        harness
            .window
            .visible_dialog()
            .is_some_and(|dialog| dialog.is::<crate::dialogs::question_dialog::QuestionDialog>())
    });
    let alert = harness
        .window
        .visible_dialog()
        .and_downcast::<crate::dialogs::question_dialog::QuestionDialog>()
        .unwrap();
    assert_eq!(alert.heading().as_deref(), Some("Delete “Office NAS”?"));
    alert.emit_by_name::<()>("response", &[&"delete"]);
    harness.wait("deleted", &|| harness.locations().len() == 1);
    assert!(!harness.config_text().contains(&sealed));
    assert_eq!(Harness::row_texts(&manager).len(), 1);
    assert_no_plaintext(&harness.config_path());

    // A missing key makes a saved password unreadable, not a crash; the
    // password is asked for, and the saved one can be forgotten.
    let mut locations = harness.locations();
    locations[0].credential = CredentialMode::Stored;
    harness
        .window
        .save_config_setting("network.locations", &locations)
        .unwrap();
    let id = locations[0].id.clone();
    let window = harness.window.clone();
    let saved = Rc::new(RefCell::new(None));
    let result = saved.clone();
    glib::spawn_future_local(async move {
        *result.borrow_mut() =
            Some(crate::network::credentials::save(&window, &id, Secret::new(PLAINTEXT)).await);
    });
    harness.wait("saved", &|| saved.borrow().is_some());
    assert!(saved.borrow_mut().take().unwrap().is_ok());
    std::fs::remove_file(harness.key_path()).unwrap();
    let location = harness.locations()[0].clone();
    let plan = Rc::new(RefCell::new(None));
    let result = plan.clone();
    let window = harness.window.clone();
    glib::spawn_future_local(async move {
        *result.borrow_mut() = Some(crate::network::auth_plan(&window, &location).await);
    });
    harness.wait("plan", &|| plan.borrow().is_some());
    let plan = plan.borrow_mut().take().unwrap();
    assert!(plan.stored.is_none(), "an unreadable password is not used");
    assert!(plan.notice.is_some());
    (plan.on_forget.expect("offers to forget"))();
    harness.wait("forgotten", &|| harness.locations()[0].secret.is_none());
    assert_no_plaintext(&harness.config_path());
    manager.dialog.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn network_locations_dark_screenshots() {
    let harness = Harness::new("netlocationsdark", CredentialStorage::Automatic);
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    let mut office = NetworkLocation::new("Office", "sftp://office.example/srv").unwrap();
    office.username = Some("alice".to_owned());
    office.credential = CredentialMode::Stored;
    office.in_keyring = true;
    let mut share = NetworkLocation::new("Team share", "smb://nas.local/team").unwrap();
    share.credential = CredentialMode::Stored;
    share.secret = Some("v1:placeholder".to_owned());
    let public = NetworkLocation {
        credential: CredentialMode::Anonymous,
        ..NetworkLocation::new("Mirror", "ftp://mirror.example/pub").unwrap()
    };
    let dav = NetworkLocation::new("Cloud", "davs://cloud.example/remote.php/dav").unwrap();
    harness
        .window
        .save_config_setting(
            "network.locations",
            &vec![office.clone(), share, public, dav],
        )
        .unwrap();
    let manager = harness.manager();
    let rows = Harness::row_texts(&manager);
    assert_eq!(rows.len(), 4);
    assert!(rows[0].1.ends_with("Password in keyring"), "{rows:?}");
    assert!(
        rows[1].1.ends_with("Password stored encrypted in settings"),
        "{rows:?}"
    );
    assert!(rows[2].1.ends_with("Anonymous"), "{rows:?}");
    assert!(rows[3].1.ends_with("Asks for password"), "{rows:?}");
    crate::places::gui_tests::places_tests::screenshot("network-locations-dark");
    EditForm::open(&manager, Some(office));
    let form = harness.form(&manager);
    assert!(form.saved.is_visible());
    Harness::pump(Duration::from_millis(300));
    crate::places::gui_tests::places_tests::screenshot("network-location-edit-dark");
    form.dialog.close();
    manager.dialog.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn network_locations_appear_in_connect_dialog_and_places() {
    let harness = Harness::new("netconnect", CredentialStorage::Encrypted);
    let location = NetworkLocation::new("Build server", "sftp://build.example/home").unwrap();
    // A saved place of a plugin: its address says nothing to anyone.
    let place = NetworkLocation {
        id: "work".to_owned(),
        name: "Work mail".to_owned(),
        uri: lcmd_core::plugins::PluginPlace::root("imap-python", "imap", Some("work")).to_uri(),
        ..NetworkLocation::default()
    };
    harness
        .window
        .save_config_setting("network.locations", &vec![location, place])
        .unwrap();

    crate::network::present(&harness.window, Side::Left, None);
    let dialog = harness.window.visible_dialog().expect("Connect dialog");
    let mut found = Vec::new();
    texts(dialog.upcast_ref(), &mut found);
    for expected in [
        "Saved locations",
        "Build server",
        "Work mail",
        "Save as network location",
        "Remember password",
    ] {
        assert!(
            found.iter().any(|text| text == expected),
            "{expected}: {found:?}"
        );
    }
    assert!(
        !found.iter().any(|text| text.contains("lcmd-plugin:")),
        "{found:?}"
    );
    find_button(&dialog, "Manage network locations").emit_clicked();
    harness.wait("manager open", &|| {
        crate::network::net_locations::current().is_some()
    });
    let manager = crate::network::net_locations::current().unwrap();
    assert_eq!(Harness::row_texts(&manager)[0].0, "Build server");
    manager.dialog.close();
    harness.wait("manager closed", &|| {
        harness.window.visible_dialog().is_none()
    });

    harness.window.show_places_for(Side::Left);
    let popup = harness.window.places_popover_for(Side::Left);
    harness.wait("places shown", &|| popup.is_mapped());
    Harness::pump(Duration::from_millis(200));
    let mut found = Vec::new();
    texts(popup.upcast_ref(), &mut found);
    let network = found
        .iter()
        .position(|text| text == "Network")
        .expect("Network heading");
    let saved = found
        .iter()
        .position(|text| text == "Build server")
        .expect("saved location in Places");
    assert!(saved > network, "listed under Network: {found:?}");
    // The search of the network finds nothing more here. With a location
    // listed, no line under it says that there is none.
    harness.wait("discovery ended", &|| {
        !shown_texts(popup.upcast_ref())
            .iter()
            .any(|text| text.contains("cached locations") || text.starts_with("Discovering"))
    });
    let shown = shown_texts(popup.upcast_ref());
    assert!(
        !shown
            .iter()
            .any(|text| text.starts_with("No network locations")),
        "{shown:?}"
    );
    eprintln!("Places shows: {shown:?}");
    popup.popdown();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn network_auth_answers_with_the_stored_login_then_asks() {
    let harness = Harness::new("netauth", CredentialStorage::Encrypted);
    let operation = gio::MountOperation::new();
    let cancel = gio::Cancellable::new();
    let plan = Rc::new(crate::network::AuthPlan {
        stored: Some(crate::network::StoredLogin::Password {
            username: Some("alice".to_owned()),
            secret: Secret::new(PLAINTEXT),
        }),
        username: Some("alice".to_owned()),
        remember_switch: Some(true),
        ..crate::network::AuthPlan::default()
    });
    crate::network::install_auth(&operation, &harness.window, &cancel, plan.clone());
    let replies = Rc::new(RefCell::new(Vec::new()));
    let recorded = replies.clone();
    operation.connect_reply(move |_, result| recorded.borrow_mut().push(result));
    let flags = gio::AskPasswordFlags::NEED_USERNAME | gio::AskPasswordFlags::NEED_PASSWORD;
    operation.emit_by_name::<()>(
        "ask-password",
        &[&"Password for build", &"local", &"", &flags],
    );
    // Only this answer: no late UNHANDLED reply from GIO's default handler.
    Harness::pump(Duration::from_millis(300));
    assert_eq!(*replies.borrow(), [gio::MountOperationResult::Handled]);
    assert_eq!(operation.username().as_deref(), Some("alice"));
    assert_eq!(operation.password().as_deref(), Some(PLAINTEXT));
    assert!(!operation.is_anonymous());
    assert_eq!(operation.password_save(), gio::PasswordSave::Never);
    assert!(
        harness.window.visible_dialog().is_none(),
        "no dialog for the stored login"
    );

    // The server asks again in the same operation: it rejected the login.
    operation.emit_by_name::<()>(
        "ask-password",
        &[&"Password for build", &"local", &"", &flags],
    );
    let dialog = harness.window.visible_dialog().expect("password dialog");
    Harness::pump(Duration::from_millis(300));
    assert_eq!(replies.borrow().len(), 1, "waits for the user");
    let mut found = Vec::new();
    texts(dialog.upcast_ref(), &mut found);
    assert!(
        found
            .iter()
            .any(|text| text == "The saved login was not accepted."),
        "{found:?}"
    );
    let user = widgets_of::<gtk::Entry>(dialog.upcast_ref())
        .into_iter()
        .find(WidgetExt::is_visible)
        .unwrap();
    assert_eq!(user.text(), "alice", "user name filled in");
    let remember = check_button(dialog.upcast_ref(), "Remember password");
    assert!(remember.is_visible() && remember.is_active());
    widgets_of::<gtk::PasswordEntry>(dialog.upcast_ref())[0].set_text("new-password");
    crate::places::gui_tests::places_tests::screenshot("network-auth-retry");
    find_label_button(dialog.upcast_ref(), "Authenticate").emit_clicked();
    harness.wait("dialog closed", &|| {
        harness.window.visible_dialog().is_none()
    });
    Harness::pump(Duration::from_millis(300));
    assert_eq!(
        *replies.borrow(),
        [
            gio::MountOperationResult::Handled,
            gio::MountOperationResult::Handled
        ]
    );
    assert_eq!(operation.password().as_deref(), Some("new-password"));
    let captured = plan.captured.borrow_mut().take().expect("captured login");
    assert!(captured.remember);
    assert_eq!(captured.username.as_deref(), Some("alice"));
    assert_eq!(captured.secret.unwrap().expose(), "new-password");

    // Anonymous locations answer anonymously when the server allows it.
    let operation = gio::MountOperation::new();
    let plan = Rc::new(crate::network::AuthPlan {
        stored: Some(crate::network::StoredLogin::Anonymous),
        ..crate::network::AuthPlan::default()
    });
    crate::network::install_auth(&operation, &harness.window, &cancel, plan);
    let flags = gio::AskPasswordFlags::NEED_PASSWORD | gio::AskPasswordFlags::ANONYMOUS_SUPPORTED;
    operation.emit_by_name::<()>("ask-password", &[&"Log in", &"", &"", &flags]);
    assert!(operation.is_anonymous());
    assert!(harness.window.visible_dialog().is_none());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn network_auth_offers_to_remember_only_for_a_saved_location() {
    let harness = Harness::new("netunsaved", CredentialStorage::Encrypted);
    let saved = NetworkLocation::new("Share", "smb://nas.invalid/team").unwrap();
    harness
        .window
        .save_config_setting("network.locations", &vec![saved.clone()])
        .unwrap();
    // As a tab at an address that is not saved gets one.
    let typed = NetworkLocation::new("Typed", "smb://other.invalid/share").unwrap();
    for (location, kept) in [(typed, false), (saved, true)] {
        let plan = Rc::new(RefCell::new(None));
        let result = plan.clone();
        let window = harness.window.clone();
        glib::spawn_future_local(async move {
            *result.borrow_mut() = Some(crate::network::auth_plan(&window, &location).await);
        });
        harness.wait("plan", &|| plan.borrow().is_some());
        let plan = Rc::new(plan.borrow_mut().take().unwrap());
        let operation = gio::MountOperation::new();
        let cancel = gio::Cancellable::new();
        crate::network::install_auth(&operation, &harness.window, &cancel, plan);
        let flags = gio::AskPasswordFlags::NEED_PASSWORD;
        operation.emit_by_name::<()>("ask-password", &[&"Log in", &"", &"", &flags]);
        let dialog = harness.window.visible_dialog().expect("password dialog");
        Harness::pump(Duration::from_millis(300));
        let offered = widgets_of::<gtk::CheckButton>(dialog.upcast_ref())
            .iter()
            .any(WidgetExt::is_visible);
        assert_eq!(offered, kept);
        let said = shown_texts(dialog.upcast_ref())
            .iter()
            .any(|text| text == "A password is kept only with a saved location.");
        assert_eq!(said, !kept);
        crate::places::gui_tests::places_tests::screenshot(if kept {
            "network-auth-saved"
        } else {
            "network-auth-unsaved"
        });
        dialog.close();
        harness.wait("dialog closed", &|| {
            harness.window.visible_dialog().is_none()
        });
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn network_locations_key_file_of_an_sftp_location() {
    let harness = Harness::new("netlocationskey", CredentialStorage::Automatic);
    let manager = harness.manager();
    EditForm::open(&manager, None);
    let form = harness.form(&manager);
    form.name.set_text("Key NAS");
    form.protocol
        .set_selected(Harness::protocol_index(&form, Protocol::Sftp));
    assert!(form.key_file.is_visible(), "SFTP: a key file can be chosen");
    assert!(form.identities_only.is_visible());
    assert!(!form.identities_only.is_active(), "the agent stays usable");
    // Any other protocol (which ones GVfs offers depends on its backends).
    let sftp = Harness::protocol_index(&form, Protocol::Sftp);
    form.protocol.set_selected(u32::from(sftp == 0));
    assert!(!form.key_file.is_visible(), "only for SFTP");
    form.protocol
        .set_selected(Harness::protocol_index(&form, Protocol::Sftp));
    form.host.set_text("nas.example");

    // The Flatpak's file chooser gives a document portal path for a file it
    // cannot reach: ssh (on the host) could not read it.
    form.set_chosen_key(Path::new("/run/user/1000/doc/1a2b3c/id_ed25519"));
    assert_eq!(form.key_file.text(), "");
    assert!(form.error.is_visible());
    assert!(
        form.error.text().contains("Type the key file's real path"),
        "{}",
        form.error.text()
    );
    form.set_chosen_key(Path::new("/srv/keys/nas"));
    assert_eq!(form.key_file.text(), "/srv/keys/nas");
    assert!(!form.error.is_visible());

    // A relative path is refused on saving.
    form.key_file.set_text("keys/nas");
    form.submit();
    assert!(form.error.is_visible());
    assert_eq!(harness.locations().len(), 0);

    form.key_file.set_text("~/.ssh/nas_key");
    form.identities_only.set_active(true);
    crate::places::gui_tests::places_tests::screenshot("network-location-key-file-light");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(200));
    crate::places::gui_tests::places_tests::screenshot("network-location-key-file-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    form.submit();
    harness.wait("form closed", &|| manager.form.borrow().is_none());
    let saved = harness.locations()[0].clone();
    assert_eq!(saved.key_file.as_deref(), Some("~/.ssh/nas_key"));
    assert!(saved.identities_only);
    // Only the path is stored.
    assert!(
        harness
            .config_text()
            .contains("key_file = \"~/.ssh/nas_key\"")
    );

    // Editing shows it again; clearing it drops "Use only this key" too.
    manager
        .list
        .select_row(manager.list.row_at_index(0).as_ref());
    EditForm::open(&manager, manager.selected());
    let form = harness.form(&manager);
    assert_eq!(form.key_file.text(), "~/.ssh/nas_key");
    assert!(form.identities_only.is_active());
    form.key_file.set_text("");
    form.submit();
    harness.wait("form closed", &|| manager.form.borrow().is_none());
    let saved = harness.locations()[0].clone();
    assert_eq!(saved.key_file, None);
    assert!(!saved.identities_only);
    manager.dialog.close();
}

/// No keyring takes the password (none is there, or it refuses): it goes to
/// the settings file, which is said, with a way to forget it.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_password_without_a_keyring_is_said_and_can_be_forgotten() {
    use crate::dialogs::question_dialog::QuestionDialog;
    let harness = Harness::new("keyringrefused", CredentialStorage::Automatic);
    let mut location =
        NetworkLocation::new("Office", "sftp://office.example/").expect("a location");
    location.credential = CredentialMode::Stored;
    let id = location.id.clone();
    harness
        .window
        .save_config_setting("network.locations", &vec![location])
        .unwrap();
    let save = || {
        let saved = Rc::new(RefCell::new(None));
        let result = saved.clone();
        let window = harness.window.clone();
        let id = id.clone();
        glib::spawn_future_local(async move {
            *result.borrow_mut() =
                Some(crate::network::credentials::save(&window, &id, Secret::new(PLAINTEXT)).await);
        });
        harness.wait("saved", &|| saved.borrow().is_some());
        saved.borrow_mut().take().unwrap().unwrap();
        Harness::pump(Duration::from_millis(300));
    };
    let notice = || {
        harness
            .window
            .visible_dialog()
            .and_downcast::<QuestionDialog>()
    };

    // The harness has no keyring at all.
    save();
    let dialog = notice().expect("the notice");
    assert!(dialog.body().contains("Office"), "{}", dialog.body());
    assert!(!dialog.body().contains(PLAINTEXT));
    crate::places::gui_tests::places_tests::screenshot("password-in-settings-light");
    let style = adw::StyleManager::default();
    style.set_color_scheme(adw::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(400));
    crate::places::gui_tests::places_tests::screenshot("password-in-settings-dark");
    style.set_color_scheme(adw::ColorScheme::ForceLight);
    // One notice, however often it happens while it is shown.
    save();
    assert_eq!(notice().as_ref(), Some(&dialog));
    assert!(harness.locations()[0].secret.is_some());
    let manager = harness.manager();
    let subtitle = || Harness::row_texts(&manager)[0].1.clone();
    assert!(
        subtitle().ends_with("Password stored encrypted in settings"),
        "{}",
        subtitle()
    );
    dialog.respond("forget");
    harness.wait("forgotten", &|| {
        let location = &harness.locations()[0];
        location.secret.is_none() && location.credential == CredentialMode::Ask
    });
    // The open list says so too.
    harness.wait("list refreshed", &|| {
        subtitle().ends_with("Asks for password")
    });
    manager.dialog.close();
    assert_no_plaintext(&harness.config_path());
}

/// Where there can be no keyring (Windows) the settings file is the normal
/// place for a password: nothing is said.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_password_on_a_system_without_a_keyring_is_saved_without_a_notice() {
    let harness = Harness::new("nokeyring", CredentialStorage::Automatic);
    crate::network::credentials::set_no_system_keyring(true);
    let mut location =
        NetworkLocation::new("Office", "sftp://office.example/").expect("a location");
    location.credential = CredentialMode::Stored;
    let id = location.id.clone();
    harness
        .window
        .save_config_setting("network.locations", &vec![location])
        .unwrap();
    let saved = Rc::new(RefCell::new(None));
    let result = saved.clone();
    let window = harness.window.clone();
    glib::spawn_future_local(async move {
        *result.borrow_mut() =
            Some(crate::network::credentials::save(&window, &id, Secret::new(PLAINTEXT)).await);
    });
    harness.wait("saved", &|| saved.borrow().is_some());
    saved.borrow_mut().take().unwrap().unwrap();
    Harness::pump(Duration::from_millis(300));
    assert!(harness.window.visible_dialog().is_none());
    assert!(harness.locations()[0].secret.is_some());
    assert_no_plaintext(&harness.config_path());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_password_request_says_authentication_required_once() {
    let harness = Harness::new("netauthtitle", CredentialStorage::Encrypted);
    let operation = gio::MountOperation::new();
    let cancel = gio::Cancellable::new();
    crate::network::install_auth(
        &operation,
        &harness.window,
        &cancel,
        Rc::new(crate::network::AuthPlan::default()),
    );
    // As `GVfs` words it: the title and the question in one message.
    operation.emit_by_name::<()>(
        "ask-password",
        &[
            &"Authentication Required\nEnter user and password for “nas.invalid”:",
            &"alice",
            &"",
            &(gio::AskPasswordFlags::NEED_USERNAME | gio::AskPasswordFlags::NEED_PASSWORD),
        ],
    );
    let dialog = harness.window.visible_dialog().expect("password dialog");
    Harness::pump(Duration::from_millis(500));
    let mut found = Vec::new();
    texts(dialog.upcast_ref(), &mut found);
    let said = found
        .iter()
        .filter(|text| text.to_lowercase().contains("authentication required"))
        .count();
    assert_eq!(said, 1, "{found:?}");
    assert!(
        found
            .iter()
            .any(|text| text == "Enter user and password for “nas.invalid”:"),
        "{found:?}"
    );
    crate::places::gui_tests::places_tests::screenshot("network-auth-title");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    crate::places::gui_tests::places_tests::screenshot("network-auth-title-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    dialog.close();
}
