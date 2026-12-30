//! GUI tests of FTP and FTPS through the built-in client, against the scripted
//! server of the `lcmd-ftp` tests (on 127.0.0.1, with throwaway certificates).
//! The keyring is disabled, so passwords go to the encrypted settings backend.
//! Each test is ignored and must run in its own process on an isolated X11
//! display: `tools/test-in-container.sh --ignored --filter ftp_builtin`. With
//! `LCMD_SHOT_DIR` they save screenshots of the dialogs and the form.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use crate::tests::tab_stops::tab_stops;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::network::{CredentialMode, CredentialStorage, NetworkLocation, Protocol};
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, Side};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::certificate::Certificate;
use super::fake::{Rules, Server, Tls, What};
use crate::dialogs::question_dialog::QuestionDialog;
use crate::network::MountFailure;
use crate::network::net_locations::{EditForm, Manager};
use crate::window::{LcmdWindow, WindowOptions};

const PASSWORD: &str = "pl41n-Ftp-Pa55";
const WRONG: &str = "wr0ng-Ftp-Pa55";

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: adw::Application,
}

impl Harness {
    /// A window with the built-in client on.
    fn new(id: &str) -> Self {
        let harness = Self::start(id);
        harness.builtin(true);
        harness
    }

    fn start(id: &str) -> Self {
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
        crate::network::credentials::disable_keyring();
        crate::network::credentials::set_config_dir(Some(directory.join("config")));
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        store.config_mut().network.credential_storage = CredentialStorage::Encrypted;
        store.save().unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&work)),
            WindowOptions {
                show_parent: false,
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
        harness
    }

    /// Turns the built-in client on or off as Preferences would.
    fn builtin(&self, on: bool) {
        self.window
            .save_config_setting("network.ftp_builtin", &on)
            .unwrap();
        self.window.apply_settings_update("network.ftp_builtin");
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

    fn question(&self) -> Option<QuestionDialog> {
        adw::prelude::AdwApplicationWindowExt::visible_dialog(&self.window)
            .and_downcast::<QuestionDialog>()
    }

    /// Waits for a question whose heading starts with `heading`, not `old`.
    fn wait_question(&self, heading: &str, old: Option<&QuestionDialog>) -> QuestionDialog {
        let found = || {
            self.question().filter(|dialog| {
                Some(dialog) != old
                    && dialog
                        .heading()
                        .is_some_and(|text| text.starts_with(heading))
            })
        };
        self.wait(heading, &|| found().is_some());
        found().unwrap()
    }

    fn location(&self, name: &str, uri: &str, user: Option<&str>) -> NetworkLocation {
        let mut location = NetworkLocation::new(name, uri).unwrap();
        location.username = user.map(str::to_owned);
        let mut locations = self.locations();
        locations.push(location.clone());
        self.save(&locations);
        location
    }

    fn locations(&self) -> Vec<NetworkLocation> {
        self.window.config_snapshot().network.locations
    }

    fn saved(&self, id: &str) -> NetworkLocation {
        self.locations()
            .into_iter()
            .find(|location| location.id == id)
            .unwrap()
    }

    fn save(&self, locations: &[NetworkLocation]) {
        self.window
            .save_config_setting("network.locations", &locations.to_vec())
            .unwrap();
        self.window.apply_settings_update("network.locations");
    }

    fn mount_later(
        &self,
        location: &NetworkLocation,
    ) -> Rc<RefCell<Option<Result<(), MountFailure>>>> {
        let result = Rc::new(RefCell::new(None));
        let slot = result.clone();
        let _cancel = crate::network::mount_location(&self.window, &self.window, location, {
            move |outcome| *slot.borrow_mut() = Some(outcome)
        });
        result
    }

    fn result(
        &self,
        result: &Rc<RefCell<Option<Result<(), MountFailure>>>>,
    ) -> Result<(), MountFailure> {
        self.wait("mount result", &|| result.borrow().is_some());
        result.borrow_mut().take().unwrap()
    }

    fn loaded(&self, side: Side) -> bool {
        self.window
            .with_active_tab(side, |tab| matches!(tab.load, LoadState::Loaded { .. }))
    }

    fn failed(&self, side: Side) -> bool {
        self.window
            .with_active_tab(side, |tab| matches!(tab.load, LoadState::Failed { .. }))
    }

    fn names(&self, side: Side) -> Vec<String> {
        let mut names: Vec<String> = self
            .window
            .panel(side)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn select(&self, side: Side, name: &str) {
        self.window.dispatch(Msg::SwitchActiveTo(side));
        let panel = self.window.panel(side);
        let position = || {
            (0..panel.selection().n_items()).find(|&index| {
                panel
                    .selection()
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .is_some_and(|row| row.name() == name)
            })
        };
        self.wait(name, &|| position().is_some());
        panel.selection().set_selected(position().unwrap());
        Self::pump(Duration::from_millis(100));
    }

    /// F5 and Copy, from the cursor of `side`.
    fn copy(&self, side: Side, name: &str) {
        self.select(side, name);
        gio::prelude::ActionGroupExt::activate_action(&self.window, "copy", None);
        self.wait("copy form", &|| self.window.operations().test_has_form());
        Self::pump(Duration::from_millis(300));
        self.window.operations().test_submit_copy();
    }

    fn config_text(&self) -> String {
        crate::tests::test_input::config_files_text(&self.directory.join("config"))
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

    fn close_form(&self, manager: &Rc<Manager>, form: &Rc<EditForm>) {
        form.dialog.force_close();
        self.wait("form closed", &|| manager.form.borrow().is_none());
    }

    /// Saves `form` and waits until it is gone from the window. It fades out
    /// after it closed, and Tab in the next form could still reach it.
    fn save_form(&self, manager: &Rc<Manager>, form: &Rc<EditForm>) {
        form.submit();
        self.wait("form saved and gone", &|| {
            manager.form.borrow().is_none() && form.dialog.root().is_none()
        });
    }

    /// Screenshots in light and dark, and in a narrow window.
    /// The accessibility audits (see `a11y/a11y_audit.rs`) of the dialog on
    /// top, in the `ftp_builtin_a11y_audit_*` runs: these dialogs need a
    /// server, so the general audit cannot open them.
    fn audit(&self, name: &str) {
        use crate::a11y::a11y_audit;
        if !a11y_audit::backend_available() {
            return;
        }
        let dialog = self.window.visible_dialog().expect("a dialog to audit");
        let root: gtk::Widget = dialog.clone().upcast();
        let mut findings = Vec::new();
        findings.extend(a11y_audit::audit_dialog_title(&dialog));
        findings.extend(a11y_audit::audit_question_dialog(&dialog));
        findings.extend(a11y_audit::audit_tree(&root));
        findings.extend(a11y_audit::audit_keyboard_access(&root));
        findings.extend(a11y_audit::audit_tab_confinement(
            self.window.upcast_ref(),
            &root,
        ));
        assert!(findings.is_empty(), "{name}: {findings:#?}");
    }

    /// Audits the dialog on top, and takes pictures of it if asked for.
    fn screenshots(&self, name: &str) {
        self.audit(name);
        if std::env::var_os("LCMD_SHOT_DIR").is_none() {
            return;
        }
        let shot = crate::places::gui_tests::places_tests::screenshot;
        let style = adw::StyleManager::default();
        shot(&format!("{name}-light"));
        style.set_color_scheme(adw::ColorScheme::ForceDark);
        shot(&format!("{name}-dark"));
        style.set_color_scheme(adw::ColorScheme::Default);
        self.window.set_default_size(360, 760);
        self.wait("a narrow window", &|| self.window.width() <= 360);
        Self::pump(Duration::from_millis(600));
        shot(&format!("{name}-narrow"));
        self.window.set_default_size(1100, 800);
        self.wait("a wide window", &|| self.window.width() > 1000);
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn widgets_of<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>) -> Vec<T> {
    let mut found = Vec::new();
    let mut stack = vec![root.clone().upcast::<gtk::Widget>()];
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

fn texts(dialog: &QuestionDialog) -> String {
    widgets_of::<gtk::Label>(dialog)
        .into_iter()
        .filter(WidgetExt::is_visible)
        .map(|label| label.text().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn answers(dialog: &QuestionDialog) -> Vec<String> {
    widgets_of::<gtk::Button>(dialog)
        .into_iter()
        .map(|button| button.widget_name().to_string())
        .filter(|name| dialog.has_response(name))
        .collect()
}

fn suggested(dialog: &QuestionDialog) -> bool {
    widgets_of::<gtk::Button>(dialog)
        .iter()
        .any(|button| button.has_css_class("suggested-action"))
}

fn type_password(dialog: &QuestionDialog, password: &str, remember: bool) {
    let entry = widgets_of::<gtk::PasswordEntry>(dialog).remove(0);
    entry.set_text(password);
    if remember {
        widgets_of::<gtk::CheckButton>(dialog)[0].set_active(true);
    }
    dialog.respond("log-in");
}

fn anonymous_server() -> Server {
    let server = Server::start(Rules::default());
    server.put("/pub", What::Folder);
    server.put("/pub/readme.txt", What::File(b"from the server".to_vec()));
    server
}

fn tls_rules(certificate: &Arc<Certificate>, implicit: bool) -> Rules {
    Rules {
        tls: Some(Tls {
            certificate: Some(certificate.clone()),
            implicit,
            ..Tls::default()
        }),
        ..Rules::default()
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_is_off_by_default_and_follows_the_setting() {
    let harness = Harness::start("ftpsetting");
    let server = anonymous_server();
    let uri = server.uri("ftp", "/pub");
    assert!(!crate::network::ftp::handles(&uri), "off by default");

    harness.builtin(true);
    for scheme in ["ftp://h/", "ftps://h/", "ftpis://h/", "FTP://h/"] {
        assert!(crate::network::ftp::handles(scheme), "{scheme}");
    }
    crate::network::navigate_to(&harness.window, Side::Left, &uri);
    harness.wait("listed by the built-in client", &|| {
        harness.loaded(Side::Left) && harness.names(Side::Left) == ["readme.txt"]
    });
    assert!(server.count("USER") > 0);

    harness.builtin(false);
    assert!(!crate::network::ftp::handles(&uri));
    harness.wait("connections closed", &|| server.connections().0 == 0);
    let before = server.connections().2;
    harness.builtin(true);
    harness.window.dispatch(Msg::Refresh);
    harness.wait("the built-in client again", &|| {
        server.connections().2 > before && harness.loaded(Side::Left)
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_anonymous_browses_and_copies_both_ways_and_retries() {
    let harness = Harness::new("ftpcopy");
    let server = anonymous_server();
    let location = harness.location("Public", &server.uri("ftp", "/pub"), None);
    std::fs::write(
        harness.directory.join("work/local.txt"),
        b"from the local disk",
    )
    .unwrap();
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.window.dispatch(Msg::Refresh);

    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    crate::network::connect_location(&harness.window, Side::Right, &location);
    harness.wait("listing", &|| {
        harness.loaded(Side::Right) && harness.names(Side::Right) == ["readme.txt"]
    });
    assert!(harness.question().is_none(), "anonymous asks nothing");

    harness.copy(Side::Left, "local.txt");
    harness.wait("uploaded", &|| {
        server.file("/pub/local.txt").as_deref() == Some(b"from the local disk".as_slice())
    });
    harness.wait("uploaded file listed", &|| {
        harness.names(Side::Right).contains(&"local.txt".to_owned())
    });
    harness.copy(Side::Right, "readme.txt");
    harness.wait("downloaded", &|| {
        std::fs::read(harness.directory.join("work/readme.txt"))
            .is_ok_and(|data| data == b"from the server")
    });
    harness.wait("jobs done", &|| {
        harness.window.operations().test_jobs_idle()
    });

    // A cut connection while the server takes no more: Retry connects again.
    server.rule(|rules| rules.most = 0);
    let uri = location.uri.clone();
    crate::network::ftp::backend()
        .unwrap()
        .break_connection(&uri);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.window.dispatch(Msg::Refresh);
    harness.wait("listing failed", &|| harness.failed(Side::Right));
    server.rule(|rules| rules.most = 10);
    harness
        .window
        .panel(Side::Right)
        .diagnosis_retry_button()
        .emit_clicked();
    harness.wait("listed again", &|| {
        harness.loaded(Side::Right) && harness.names(Side::Right).len() == 2
    });
}

/// No program can read a file of the built-in client by its address: Enter
/// copies it and opens the copy.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_enter_on_a_file_opens_a_temporary_copy() {
    use crate::archives::archive_open::seam;
    let harness = Harness::new("ftpenter");
    seam::set_base(&harness.directory.join("open"));
    let server = anonymous_server();
    // A comment stays on the server, and a link is followed.
    server.put(
        "/pub/descript.ion",
        What::File(b"link.txt about it\r\n".to_vec()),
    );
    server.put("/pub/link.txt", What::Link(b"/pub/readme.txt".to_vec()));
    crate::network::navigate_to(&harness.window, Side::Left, &server.uri("ftp", "/pub"));
    harness.wait("listing", &|| {
        harness.loaded(Side::Left) && harness.names(Side::Left).len() == 3
    });

    for name in ["readme.txt", "link.txt"] {
        harness.select(Side::Left, name);
        harness.window.activate_selected();
        let question = harness.wait_question("Open", None);
        assert!(texts(&question).contains("copied to a temporary folder"));
        let mut buttons = widgets_of::<gtk::Button>(&question).into_iter();
        assert!(buttons.any(|button| button.label().as_deref() == Some("Copy and open")));
        question.respond("open");
        harness.wait("opened", &|| !seam::peek_opened().is_empty());
        let opened = seam::take_opened();
        assert_eq!(opened.len(), 1);
        assert!(opened[0].starts_with(harness.directory.join("open")));
        assert_eq!(opened[0].file_name().unwrap(), name);
        assert_eq!(std::fs::read(&opened[0]).unwrap(), b"from the server");
        let beside = std::fs::read_dir(opened[0].parent().unwrap()).unwrap();
        assert_eq!(beside.count(), 1);
        harness.wait("jobs done", &|| {
            harness.window.operations().test_jobs_idle()
        });
        harness.wait("the question closed", &|| harness.question().is_none());
    }
}

/// An application gets no address of the built-in client either: "Open with"
/// starts it for a temporary copy.
/// Makes an application for text files the only one for them; it is started
/// with `field` and writes what it gets, one line each, after a line for the
/// start, to the returned file. To be called before anything lists
/// applications.
pub(crate) fn fake_application(field: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let data = std::env::var("XDG_DATA_HOME")
        .expect("XDG_DATA_HOME: run through tools/test-in-container.sh");
    assert!(data.starts_with("/tmp"), "XDG directories must be isolated");
    let applications = PathBuf::from(data).join("applications");
    std::fs::create_dir_all(&applications).unwrap();
    let marker = applications.join("lcmd-fake.marker");
    let _ = std::fs::remove_file(&marker);
    let script = applications.join("lcmd-fake.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' start \"$@\" >> {}\n",
            marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        applications.join("lcmd-fake.desktop"),
        format!(
            "[Desktop Entry]\nType=Application\nName=Lcmd Fake App\nExec={} {field}\n\
             MimeType=text/plain;\n",
            script.display()
        ),
    )
    .unwrap();
    std::fs::write(
        applications.join("mimeinfo.cache"),
        "[MIME Cache]\ntext/plain=lcmd-fake.desktop;\n",
    )
    .unwrap();
    marker
}

/// Chooses the preselected application under "Open with".
fn open_with_selected(harness: &Harness) {
    // The action, as Shift+F3 takes it: it must not be refused for the server.
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "open-with-other", None);
    let chooser =
        || crate::launch::open_with::OPEN_CHOOSER.with(|slot| slot.borrow().as_ref()?.upgrade());
    harness.wait("chooser", &|| chooser().is_some());
    let dialog = chooser().unwrap();
    let open = widgets_of::<gtk::Button>(&dialog)
        .into_iter()
        .find(|button| button.widget_name() == "open-with-open")
        .unwrap();
    harness.wait("an application selected", &|| open.is_sensitive());
    open.emit_clicked();
}

/// Chooses the fake application in the "Open with" submenu of the right-click
/// menu of the file under the cursor.
pub(crate) fn choose_in_submenu(window: &LcmdWindow) {
    let entry = window.panel(window.active()).selected_entry().unwrap();
    // Builds the menu, as the right click does.
    window.interactions().test_item_menu(&entry);
    gio::prelude::ActionGroupExt::activate_action(
        window,
        "open-with",
        Some(&"lcmd-fake.desktop".to_variant()),
    );
}

/// The application of the submenu gets copies, as the one of the chooser does:
/// of one file, and of the marked ones in one start after one question.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_open_with_menu_gives_the_application_temporary_copies() {
    use crate::archives::archive_open::seam;
    let marker = fake_application("%U");
    let harness = Harness::new("ftpopenmenu");
    seam::set_base(&harness.directory.join("open"));
    let server = anonymous_server();
    server.put("/pub/notes.txt", What::File(b"some notes".to_vec()));
    crate::network::navigate_to(&harness.window, Side::Left, &server.uri("ftp", "/pub"));
    harness.wait("listing", &|| {
        harness.loaded(Side::Left) && harness.names(Side::Left).len() == 2
    });
    harness.select(Side::Left, "readme.txt");
    let lines = || -> Vec<String> {
        std::fs::read_to_string(&marker)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    };
    let contents = || -> Vec<String> {
        let mut contents: Vec<String> = lines()
            .iter()
            .skip(1)
            .map(|path| {
                assert!(
                    std::path::Path::new(path).starts_with(harness.directory.join("open")),
                    "not a temporary copy: {path}"
                );
                std::fs::read_to_string(path).unwrap()
            })
            .collect();
        contents.sort();
        contents
    };

    choose_in_submenu(&harness.window);
    let question = harness.wait_question("Open", None);
    assert!(texts(&question).contains("copied to a temporary folder"));
    question.respond("open");
    harness.wait("the application", &|| lines().len() == 2);
    assert_eq!(contents(), ["from the server"]);
    harness.wait("jobs done", &|| {
        harness.window.operations().test_jobs_idle()
    });

    std::fs::remove_file(&marker).unwrap();
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "mark-all", None);
    Harness::pump(Duration::from_millis(100));
    choose_in_submenu(&harness.window);
    let question = harness.wait_question("Open 2 files?", Some(&question));
    question.respond("open");
    harness.wait("the application", &|| lines().len() == 3);
    Harness::pump(Duration::from_millis(500));
    assert_eq!(lines().len(), 3, "one start: {:?}", lines());
    assert_eq!(contents(), ["from the server", "some notes"]);
    harness.wait("jobs done", &|| {
        harness.window.operations().test_jobs_idle()
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_open_with_gives_the_application_a_temporary_copy() {
    use crate::archives::archive_open::seam;
    let marker = fake_application("%U");

    let harness = Harness::new("ftpopenwith");
    seam::set_base(&harness.directory.join("open"));
    let server = anonymous_server();
    crate::network::navigate_to(&harness.window, Side::Left, &server.uri("ftp", "/pub"));
    harness.wait("listing", &|| {
        harness.loaded(Side::Left) && harness.names(Side::Left).len() == 1
    });
    harness.select(Side::Left, "readme.txt");
    // "Open" of the right-click menu, which does what Enter does.
    assert!(!harness.window.refuse_denied_action("context-open"));

    open_with_selected(&harness);
    let question = harness.wait_question("Open", None);
    assert!(texts(&question).contains("copied to a temporary folder"));
    question.respond("open");
    let started = || std::fs::read_to_string(&marker).unwrap_or_default();
    harness.wait("the application", &|| started().ends_with("readme.txt\n"));
    let copy = PathBuf::from(started().lines().last().unwrap());
    assert!(copy.starts_with(harness.directory.join("open")), "{copy:?}");
    assert_eq!(std::fs::read(&copy).unwrap(), b"from the server");
    std::fs::remove_file(&marker).unwrap();
    harness.wait("jobs done", &|| {
        harness.window.operations().test_jobs_idle()
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_asks_about_an_unknown_and_a_changed_certificate() {
    certificate_questions();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_a11y_audit_certificate_dialogs() {
    assert!(crate::a11y::a11y_audit::backend_available());
    certificate_questions();
}

#[allow(clippy::too_many_lines)]
fn certificate_questions() {
    let harness = Harness::new("ftpcertificate");
    let certificate = Arc::new(Certificate::new("Test <b>server</b>"));
    let server = Server::start(tls_rules(&certificate, false));
    let location = harness.location("Secure", &server.uri("ftps", "/"), None);

    // Refused: nothing is stored, nothing was sent.
    let result = harness.mount_later(&location);
    let dialog = harness.wait_question("Trust the certificate of", None);
    let text = texts(&dialog);
    assert!(text.contains("self-signed"), "{text}");
    // As written in RFC 4514, and never as markup.
    assert!(
        text.contains(r"CN=Test \<b\>server\</b\>"),
        "plain text: {text}"
    );
    assert!(text.contains("localhost, 127.0.0.1"), "{text}");
    assert!(text.contains("SHA-256 fingerprint"), "{text}");
    assert_eq!(answers(&dialog), ["cancel", "once", "always"]);
    assert!(!suggested(&dialog), "no accepting answer is suggested");
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    harness.screenshots("ftp-certificate");
    dialog.respond("cancel");
    assert_eq!(harness.result(&result), Err(MountFailure::Cancelled));
    assert_eq!(server.count("USER"), 0);
    assert_eq!(harness.saved(&location.id).trusted_certificate, None);

    // Once: connected, and asked again after a disconnection.
    let result = harness.mount_later(&location);
    let dialog = harness.wait_question("Trust the certificate of", None);
    dialog.respond("once");
    assert_eq!(harness.result(&result), Ok(()));
    assert_eq!(harness.saved(&location.id).trusted_certificate, None);
    crate::network::ftp::forget(&location);

    // Always: stored with the location, and not asked again.
    let result = harness.mount_later(&location);
    let dialog = harness.wait_question("Trust the certificate of", Some(&dialog));
    dialog.respond("always");
    assert_eq!(harness.result(&result), Ok(()));
    let trusted = harness
        .saved(&location.id)
        .trusted_certificate
        .expect("stored");
    assert_eq!(trusted.len(), 32 * 3 - 1);
    assert!(harness.config_text().contains(&trusted));
    harness.wait("answered", &|| harness.question().is_none());
    let saved = harness.saved(&location.id);
    crate::network::ftp::forget(&saved);
    let result = harness.mount_later(&saved);
    assert_eq!(harness.result(&result), Ok(()));
    assert!(harness.question().is_none());

    // Another certificate: said clearly, with both fingerprints.
    let other = Arc::new(Certificate::new("Test"));
    server.rule(|rules| *rules = tls_rules(&other, false));
    crate::network::ftp::forget(&saved);
    let result = harness.mount_later(&saved);
    let dialog = harness.wait_question("The certificate of", None);
    assert!(dialog.heading().unwrap().ends_with("has changed"));
    let text = texts(&dialog);
    assert!(
        text.contains("not the certificate you trusted before"),
        "{text}"
    );
    assert!(text.contains(&trusted), "{text}");
    assert!(!suggested(&dialog));
    harness.screenshots("ftp-certificate-changed");
    dialog.respond("cancel");
    assert_eq!(harness.result(&result), Err(MountFailure::Cancelled));
    assert_eq!(
        harness.saved(&location.id).trusted_certificate.as_deref(),
        Some(trusted.as_str())
    );

    // A typed address that is not saved has no "Always trust".
    harness.save(&[]);
    crate::network::ftp::forget(&saved);
    let done = Rc::new(RefCell::new(None));
    let slot = done.clone();
    crate::network::ftp::connect_uri(
        &harness.window,
        harness.window.upcast_ref(),
        &saved.uri,
        &gio::Cancellable::new(),
        None,
        move |result| *slot.borrow_mut() = Some(result.map(|_| ())),
    );
    let dialog = harness.wait_question("Trust the certificate of", None);
    assert_eq!(answers(&dialog), ["cancel", "once"]);
    dialog.respond("once");
    harness.wait("connected", &|| done.borrow().is_some());
    assert_eq!(done.borrow_mut().take(), Some(Ok(())));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_always_trust_is_kept_when_the_login_is_given_up() {
    let harness = Harness::new("ftpalways");
    let certificate = Arc::new(Certificate::new("First"));
    let start = |certificate: &Arc<Certificate>| Rules {
        login: Some(("me", PASSWORD)),
        ..tls_rules(certificate, false)
    };
    let server = Server::start(start(&certificate));
    let location = harness.location("Secure", &server.uri("ftps", "/"), Some("me"));
    let other = harness.location("Other user", &server.uri("ftps", "/"), Some("you"));
    let trusted = |id: &str| harness.saved(id).trusted_certificate;

    // Once is never stored.
    let result = harness.mount_later(&location);
    let dialog = harness.wait_question("Trust the certificate of", None);
    dialog.respond("once");
    let dialog = harness.wait_question("Authentication required", None);
    dialog.respond("cancel");
    assert_eq!(harness.result(&result), Err(MountFailure::Cancelled));
    assert_eq!(trusted(&location.id), None);
    crate::network::ftp::forget(&location);

    let result = harness.mount_later(&location);
    let dialog = harness.wait_question("Trust the certificate of", None);
    dialog.respond("always");
    let dialog = harness.wait_question("Authentication required", None);
    dialog.respond("cancel");
    assert_eq!(harness.result(&result), Err(MountFailure::Cancelled));
    let first = trusted(&location.id).expect("stored although the login was given up");
    assert!(harness.config_text().contains(&first));
    assert_eq!(trusted(&other.id), None, "another saved location");

    // As after a restart: not asked again.
    let saved = harness.saved(&location.id);
    crate::network::ftp::forget(&saved);
    let result = harness.mount_later(&saved);
    let dialog = harness.wait_question("Authentication required", None);
    dialog.respond("cancel");
    assert_eq!(harness.result(&result), Err(MountFailure::Cancelled));

    // Another certificate asks again, and "once" for it stores nothing.
    let second = Arc::new(Certificate::new("Second"));
    server.rule(|rules| *rules = start(&second));
    let result = harness.mount_later(&saved);
    let dialog = harness.wait_question("The certificate of", None);
    dialog.respond("once");
    let dialog = harness.wait_question("Authentication required", None);
    type_password(&dialog, PASSWORD, false);
    assert_eq!(harness.result(&result), Ok(()));
    assert_eq!(trusted(&location.id).as_deref(), Some(first.as_str()));

    // The location leads to another server when the answer comes.
    crate::network::ftp::forget(&saved);
    let result = harness.mount_later(&saved);
    let dialog = harness.wait_question("The certificate of", None);
    let mut locations = harness.locations();
    locations[0].uri = "ftps://elsewhere.invalid/".to_owned();
    locations[0].trusted_certificate = None;
    harness.save(&locations);
    dialog.respond("always");
    let dialog = harness.wait_question("Authentication required", None);
    dialog.respond("cancel");
    assert_eq!(harness.result(&result), Err(MountFailure::Cancelled));
    assert_eq!(trusted(&location.id), None);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_wrong_then_right_password_is_saved_only_sealed() {
    password_questions();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_a11y_audit_password_dialog() {
    assert!(crate::a11y::a11y_audit::backend_available());
    password_questions();
}

fn password_questions() {
    let harness = Harness::new("ftppassword");
    let server = anonymous_server();
    server.rule(|rules| rules.login = Some(("me", PASSWORD)));
    let location = harness.location("Mine", &server.uri("ftp", "/pub"), Some("me"));

    let result = harness.mount_later(&location);
    let dialog = harness.wait_question("Authentication required", None);
    assert!(texts(&dialog).contains("not encrypted"));
    harness.screenshots("ftp-password");
    type_password(&dialog, WRONG, false);
    let dialog = harness.wait_question("Authentication required", Some(&dialog));
    let text = texts(&dialog);
    assert!(
        text.contains("The server did not accept the password."),
        "{text}"
    );
    assert!(!text.contains(WRONG), "{text}");
    type_password(&dialog, PASSWORD, true);
    assert_eq!(harness.result(&result), Ok(()));
    harness.wait("password saved", &|| {
        harness.saved(&location.id).secret.is_some()
    });
    let saved = harness.saved(&location.id);
    assert_eq!(saved.credential, CredentialMode::Stored);
    let text = harness.config_text();
    assert!(!text.contains(PASSWORD) && !text.contains(WRONG), "{text}");

    // The saved one logs in; the user was told about this server already.
    crate::network::ftp::forget(&saved);
    harness.wait("closed", &|| server.connections().0 == 0);
    let before = server.count("PASS");
    let result = harness.mount_later(&saved);
    assert_eq!(harness.result(&result), Ok(()));
    assert!(server.count("PASS") > before);

    // The server takes another password now: the error names no password.
    server.rule(|rules| rules.login = Some(("me", "changed")));
    crate::network::ftp::forget(&saved);
    let result = harness.mount_later(&saved);
    let dialog = harness.wait_question("Authentication required", None);
    assert!(texts(&dialog).contains("did not accept the password"));
    dialog.respond("cancel");
    let failure = harness.result(&result).unwrap_err();
    assert!(!failure.message().contains(PASSWORD), "{failure:?}");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_says_before_a_saved_password_goes_unencrypted() {
    unencrypted_question();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_a11y_audit_unencrypted_dialog() {
    assert!(crate::a11y::a11y_audit::backend_available());
    unencrypted_question();
}

fn unencrypted_question() {
    let harness = Harness::new("ftpsaved");
    let server = anonymous_server();
    server.rule(|rules| rules.login = Some(("me", PASSWORD)));
    let mut location = harness.location("Mine", &server.uri("ftp", "/pub"), Some("me"));
    location.credential = CredentialMode::Stored;
    harness.save(std::slice::from_ref(&location));
    let stored = Rc::new(std::cell::Cell::new(false));
    let flag = stored.clone();
    let window = harness.window.clone();
    let id = location.id.clone();
    glib::spawn_future_local(async move {
        crate::network::credentials::save(&window, &id, lcmd_core::network::Secret::new(PASSWORD))
            .await
            .unwrap();
        flag.set(true);
    });
    harness.wait("password stored", &|| stored.get());
    let location = harness.saved(&location.id);

    let result = harness.mount_later(&location);
    let dialog = harness.wait_question("Send the password to", None);
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    harness.screenshots("ftp-unencrypted");
    dialog.respond("cancel");
    assert_eq!(harness.result(&result), Err(MountFailure::Cancelled));
    assert_eq!(server.connections().2, 0, "nothing was sent");

    let result = harness.mount_later(&location);
    let dialog = harness.wait_question("Send the password to", Some(&dialog));
    dialog.respond("connect");
    assert_eq!(harness.result(&result), Ok(()));
    harness.wait("answered", &|| harness.question().is_none());

    // Once per server.
    crate::network::ftp::forget(&location);
    let result = harness.mount_later(&location);
    assert_eq!(harness.result(&result), Ok(()));
    assert!(harness.question().is_none());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_form_round_trip_with_implicit_tls() {
    form_round_trip();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_a11y_audit_form() {
    assert!(crate::a11y::a11y_audit::backend_available());
    form_round_trip();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_form_tab_passes_rows_that_only_inform() {
    let harness = Harness::new("ftptab");
    harness
        .window
        .save_config_setting("network.credential_storage", &CredentialStorage::Never)
        .unwrap();
    let manager = harness.manager();
    EditForm::open(&manager, None);
    let form = harness.form(&manager);
    let model = form.protocol.model().unwrap();
    let position = |protocol: Protocol| {
        (0..model.n_items())
            .find(|index| {
                model
                    .item(*index)
                    .and_downcast::<gtk::StringObject>()
                    .is_some_and(|item| item.string() == protocol.label())
            })
            .expect("protocol offered")
    };
    form.protocol.set_selected(position(Protocol::Ftp));
    // "Remember password": the storage being off is said in a row of its own.
    form.mode.set_selected(1);
    harness.wait("the form", &|| {
        form.unencrypted.is_mapped() && form.storage_off.is_mapped()
    });
    harness.screenshots("ftp-form-notes");

    for direction in [
        gtk::DirectionType::TabForward,
        gtk::DirectionType::TabBackward,
    ] {
        let stops = tab_stops(&form.name, direction);
        for row in [
            form.username.upcast_ref::<adw::PreferencesRow>(),
            form.mode.upcast_ref(),
            form.password.upcast_ref(),
        ] {
            assert!(
                !row.is_visible()
                    || stops
                        .iter()
                        .any(|stop| stop.is_ancestor(row) || stop == row),
                "{direction:?}: Tab went past {}",
                row.title()
            );
        }
        for row in [&form.unencrypted, &form.storage_off] {
            assert!(
                !stops.contains(row.upcast_ref::<gtk::Widget>()),
                "{direction:?}: Tab stops at {}",
                row.title()
            );
        }
    }

    // The line for ~/.ssh/config is copied from its text: Tab stops there, once.
    form.protocol.set_selected(position(Protocol::Sftp));
    form.include_line.set_visible(true);
    harness.wait("the line", &|| form.include_line.is_mapped());
    let stops = tab_stops(&form.name, gtk::DirectionType::TabForward);
    let at_line: Vec<_> = stops
        .iter()
        .filter(|stop| {
            stop.is_ancestor(&form.include_line)
                || *stop == form.include_line.upcast_ref::<gtk::Widget>()
        })
        .collect();
    assert!(
        matches!(at_line[..], [stop] if stop.is::<gtk::Label>()),
        "{at_line:?}"
    );
    assert!(
        stops.iter().any(|stop| stop.is_ancestor(&form.username)),
        "Tab went past the rows after the line"
    );
}

#[allow(clippy::too_many_lines)]
fn form_round_trip() {
    let harness = Harness::new("ftpform");
    let manager = harness.manager();
    EditForm::open(&manager, None);
    let form = harness.form(&manager);
    let index = |form: &EditForm, protocol: Protocol| {
        let model = form.protocol.model().unwrap();
        (0..model.n_items())
            .find(|index| {
                model
                    .item(*index)
                    .and_downcast::<gtk::StringObject>()
                    .is_some_and(|item| item.string() == protocol.label())
            })
            .expect("protocol offered")
    };
    form.protocol.set_selected(index(&form, Protocol::Ftp));
    assert!(form.unencrypted.is_visible() && form.advanced.is_visible());
    form.protocol.set_selected(index(&form, Protocol::Ftps));
    assert!(!form.unencrypted.is_visible());
    form.protocol.set_selected(index(&form, Protocol::Ftpis));
    assert!(!form.unencrypted.is_visible() && form.advanced.is_visible());
    assert!(!form.certificate.is_visible());
    form.name.set_text("Old server");
    form.host.set_text("old.example");
    form.advanced.set_expanded(true);
    form.encoding.set_selected(1);
    harness.screenshots("ftp-form");
    harness.save_form(&manager, &form);
    let mut saved = harness.locations().remove(0);
    assert_eq!(saved.uri, "ftpis://old.example/");
    assert_eq!(saved.username, None);
    assert_eq!(saved.name_encoding.as_deref(), Some("cp1250"));

    // Read back, with a certificate.
    let fingerprint = vec!["AB"; 32].join(":");
    saved.trusted_certificate = Some(fingerprint.clone());
    harness.save(std::slice::from_ref(&saved));
    manager.refresh(Some(&saved.id));
    EditForm::open(&manager, Some(saved.clone()));
    let form = harness.form(&manager);
    assert_eq!(form.protocol.selected(), index(&form, Protocol::Ftpis));
    assert_eq!(form.encoding.selected(), 1);
    assert!(form.certificate.is_visible());
    let subtitle = form.certificate.subtitle().unwrap_or_default();
    assert!(subtitle.contains(&fingerprint), "{subtitle}");
    harness.screenshots("ftp-form-certificate");
    harness.save_form(&manager, &form);
    assert_eq!(harness.locations()[0], saved);

    // Another host: the certificate was for the old one.
    EditForm::open(&manager, Some(saved.clone()));
    let form = harness.form(&manager);
    form.host.set_text("new.example");
    harness.save_form(&manager, &form);
    let moved = harness.locations().remove(0);
    assert_eq!(moved.trusted_certificate, None);

    // Forgotten in the form, and it stays forgotten after Save.
    let mut moved = moved;
    moved.trusted_certificate = Some(fingerprint);
    harness.save(std::slice::from_ref(&moved));
    EditForm::open(&manager, Some(moved));
    let form = harness.form(&manager);
    form.forget_certificate.emit_clicked();
    assert_eq!(harness.locations()[0].trusted_certificate, None);
    harness.save_form(&manager, &form);
    assert_eq!(harness.locations()[0].trusted_certificate, None);

    // Through GVfs the encoding is not offered, and stays as it is.
    harness.builtin(false);
    let saved = harness.locations().remove(0);
    EditForm::open(&manager, Some(saved.clone()));
    let form = harness.form(&manager);
    assert!(!form.advanced.is_visible());
    harness.save_form(&manager, &form);
    assert_eq!(harness.locations()[0].name_encoding, saved.name_encoding);
    EditForm::open(&manager, Some(saved));
    let form = harness.form(&manager);
    harness.close_form(&manager, &form);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_connect_to_server_takes_an_implicit_tls_address() {
    let harness = Harness::new("ftpconnect");
    let certificate = Arc::new(Certificate::new("Test"));
    let server = Server::start(tls_rules(&certificate, true));
    server.put("/file.txt", What::File(b"x".to_vec()));
    let uri = server.uri("ftpis", "/");
    crate::network::present(&harness.window, Side::Left, Some(&uri));
    harness.wait("dialog", &|| {
        adw::prelude::AdwApplicationWindowExt::visible_dialog(&harness.window).is_some()
    });
    let dialog = adw::prelude::AdwApplicationWindowExt::visible_dialog(&harness.window).unwrap();
    let types = widgets_of::<gtk::DropDown>(&dialog).remove(0);
    let selected = types
        .selected_item()
        .and_downcast::<gtk::StringObject>()
        .unwrap()
        .string();
    assert_eq!(selected, "FTPS, implicit TLS");
    let offered = types.model().unwrap();
    let offered: Vec<String> = (0..offered.n_items())
        .filter_map(|index| offered.item(index).and_downcast::<gtk::StringObject>())
        .map(|item| item.string().to_string())
        .collect();
    for wanted in ["FTP", "FTPS", "FTPS, implicit TLS"] {
        assert!(offered.iter().any(|kind| kind == wanted), "{offered:?}");
    }
    harness.screenshots("ftp-connect");
    widgets_of::<gtk::Button>(&dialog)
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Connect"))
        .unwrap()
        .emit_clicked();
    let question = harness.wait_question("Trust the certificate of", None);
    question.respond("once");
    harness.wait("listing", &|| {
        harness.loaded(Side::Left) && harness.names(Side::Left) == ["file.txt"]
    });
}

/// The Connect to server dialog for `uri`, with "Save as network location"
/// set to `save`, after Connect was pressed.
fn connect_from_the_dialog(harness: &Harness, uri: &str, save: bool) -> adw::Dialog {
    crate::network::present(&harness.window, Side::Left, Some(uri));
    let visible = || adw::prelude::AdwApplicationWindowExt::visible_dialog(&harness.window);
    harness.wait("dialog", &|| visible().is_some());
    let dialog = visible().unwrap();
    widgets_of::<gtk::CheckButton>(&dialog)
        .into_iter()
        .find(|check| check.label().as_deref() == Some("Save as network location"))
        .unwrap()
        .set_active(save);
    widgets_of::<gtk::Button>(&dialog)
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Connect"))
        .unwrap()
        .emit_clicked();
    dialog
}

/// Waits until the dialog's attempt ended and its connection is closed: an
/// address with an open connection is opened without the dialog.
fn given_up(harness: &Harness, dialog: &adw::Dialog, uri: &str) {
    harness.wait("given up", &|| {
        harness.question().is_none()
            && widgets_of::<gtk::Label>(dialog)
                .into_iter()
                .any(|label| label.has_css_class("error") && !label.text().is_empty())
            && !crate::network::ftp::is_connected(uri)
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_always_trust_from_connect_to_server_needs_a_saved_location() {
    let harness = Harness::new("ftpconnectalways");
    let certificate = Arc::new(Certificate::new("Test"));
    let server = Server::start(Rules {
        login: Some(("me", PASSWORD)),
        ..tls_rules(&certificate, true)
    });
    server.put("/file.txt", What::File(b"x".to_vec()));
    let uri = server.uri("ftpis", "/").replacen("://", "://me@", 1);
    let open = || adw::prelude::AdwApplicationWindowExt::visible_dialog(&harness.window);

    // Not to be saved: nothing to keep the certificate with.
    let dialog = connect_from_the_dialog(&harness, &uri, false);
    // The fields are out of reach: Cancel has the focus, so Escape closes.
    assert!(
        gtk::prelude::GtkWindowExt::focus(&harness.window)
            .and_downcast::<gtk::Button>()
            .is_some_and(|button| button.label().as_deref() == Some("Cancel")),
        "the focus stays in the dialog"
    );
    let question = harness.wait_question("Trust the certificate of", None);
    assert_eq!(answers(&question), ["cancel", "once"]);
    let working = || {
        widgets_of::<adw::Spinner>(&dialog)
            .into_iter()
            .any(|spinner| spinner.widget_name() == "connect-spinner" && spinner.is_visible())
    };
    assert!(working(), "an attempt shows that it is under way");
    question.respond("cancel");
    given_up(&harness, &dialog, &uri);
    assert!(!working(), "and that it is over");
    dialog.force_close();
    harness.wait("closed", &|| open().is_none());

    // To be saved, but the login is given up: nothing is stored.
    let dialog = connect_from_the_dialog(&harness, &uri, true);
    let question = harness.wait_question("Trust the certificate of", None);
    assert_eq!(answers(&question), ["cancel", "once", "always"]);
    assert_eq!(question.default_response().as_deref(), Some("cancel"));
    question.respond("always");
    let password = harness.wait_question("Authentication required", None);
    password.respond("cancel");
    harness.wait("answered", &|| harness.question().is_none());
    given_up(&harness, &dialog, &uri);
    assert_eq!(harness.locations().len(), 0);
    assert!(!harness.config_text().contains("trusted_certificate"));

    // The same dialog again does not ask about the certificate, and the choice
    // still holds: stored with the location that is saved.
    widgets_of::<gtk::Button>(&dialog)
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Connect"))
        .unwrap()
        .emit_clicked();
    let password = harness.wait_question("Authentication required", None);
    type_password(&password, PASSWORD, false);
    harness.wait("listing", &|| {
        harness.loaded(Side::Left) && harness.names(Side::Left) == ["file.txt"]
    });
    let locations = harness.locations();
    assert_eq!(locations.len(), 1);
    let trusted = locations[0].trusted_certificate.clone().expect("stored");
    assert_eq!(trusted.len(), 32 * 3 - 1);
    assert_eq!(locations[0].username.as_deref(), Some("me"));

    // As after a restart: not asked about the certificate.
    crate::network::ftp::forget(&locations[0]);
    let result = harness.mount_later(&locations[0]);
    let password = harness.wait_question("Authentication required", None);
    password.respond("cancel");
    assert_eq!(harness.result(&result), Err(MountFailure::Cancelled));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_offers_to_remember_only_for_a_saved_location() {
    let harness = Harness::new("ftpunsaved");
    let server = anonymous_server();
    server.rule(|rules| rules.login = Some(("me", PASSWORD)));
    let note = "A password is kept only with a saved location.";
    let offered = |dialog: &QuestionDialog| {
        widgets_of::<gtk::CheckButton>(dialog)
            .iter()
            .any(WidgetExt::is_visible)
    };

    // An address typed in the path bar: a location the settings do not have.
    let mut typed = NetworkLocation::new("Typed", &server.uri("ftp", "/pub")).unwrap();
    typed.username = Some("me".to_owned());
    let result = harness.mount_later(&typed);
    let dialog = harness.wait_question("Authentication required", None);
    assert!(!offered(&dialog), "a tick nothing would keep");
    assert!(texts(&dialog).contains(note), "{}", texts(&dialog));
    harness.screenshots("ftp-password-unsaved");
    dialog.respond("cancel");
    harness.result(&result).unwrap_err();

    let location = harness.location("Mine", &server.uri("ftp", "/pub"), Some("me"));
    let result = harness.mount_later(&location);
    let dialog = harness.wait_question("Authentication required", None);
    assert!(offered(&dialog));
    assert!(!texts(&dialog).contains(note), "{}", texts(&dialog));
    dialog.respond("cancel");
    harness.result(&result).unwrap_err();
}

/// Several marked files of a server: one question, one start of the
/// application with all copies, and a file that cannot be copied is left out.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ftp_builtin_open_with_asks_once_and_starts_once_for_several_files() {
    use crate::archives::archive_open::seam;
    let marker = fake_application("%F");
    let harness = Harness::new("ftpopenseveral");
    seam::set_base(&harness.directory.join("open"));
    let server = anonymous_server();
    server.put("/pub/notes.txt", What::File(b"some notes".to_vec()));
    server.put("/pub/other.txt", What::File(b"something else".to_vec()));
    crate::network::navigate_to(&harness.window, Side::Left, &server.uri("ftp", "/pub"));
    harness.wait("listing", &|| {
        harness.loaded(Side::Left) && harness.names(Side::Left).len() == 3
    });
    harness.select(Side::Left, "notes.txt");
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "mark-all", None);
    Harness::pump(Duration::from_millis(100));
    let lines = || -> Vec<String> {
        std::fs::read_to_string(&marker)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    };
    let contents = |lines: &[String]| -> Vec<String> {
        lines
            .iter()
            .skip(1)
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect()
    };

    open_with_selected(&harness);
    let question = harness.wait_question("Open 3 files?", None);
    assert!(texts(&question).contains("3 files are copied to a temporary folder"));
    question.respond("open");
    harness.wait("the application", &|| lines().len() == 4);
    Harness::pump(Duration::from_millis(500));
    let started = lines();
    assert_eq!(started.len(), 4, "one start: {started:?}");
    assert_eq!(started[0], "start");
    let mut got = contents(&started);
    got.sort();
    assert_eq!(got, ["from the server", "some notes", "something else"]);
    harness.wait("jobs done", &|| {
        harness.window.operations().test_jobs_idle()
    });

    // One file is gone from the server: the failure is told, the others open.
    server
        .state
        .lock()
        .unwrap()
        .nodes
        .remove(b"/pub/notes.txt".as_slice());
    std::fs::remove_file(&marker).unwrap();
    open_with_selected(&harness);
    let question = harness.wait_question("Open 3 files?", Some(&question));
    question.respond("open");
    let failed = harness.wait_question("", Some(&question));
    assert!(texts(&failed).contains("notes.txt"), "{}", texts(&failed));
    failed.respond("skip");
    harness.wait("the application", &|| lines().len() == 3);
    let mut got = contents(&lines());
    got.sort();
    assert_eq!(got, ["from the server", "something else"]);
    harness.wait("jobs done", &|| {
        harness.window.operations().test_jobs_idle()
    });
}
