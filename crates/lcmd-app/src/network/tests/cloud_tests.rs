//! GUI tests of cloud storage (S3, Azure Blob). No cloud service is ever
//! contacted: the panel test serves its bucket from `object_store`'s in-memory
//! store (the backend's test seam), and the Connect dialog test connects to a
//! closed port on the loopback interface. The keyring is disabled, so secrets
//! go to the encrypted settings backend. Each test is ignored and must run in
//! its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    io::{Read, Write},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_cloud::object_store::memory::InMemory;
use lcmd_core::network::{CloudProvider, CloudUri, CredentialMode, CredentialStorage, Lookup};
use lcmd_core::vfs::WriteOpts;
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, Side, Vfs};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::network::net_locations::EditForm;
use crate::window::{LcmdWindow, WindowOptions};

const SECRET: &str = "s3cr3t-Cl0ud-K3y";
const BUCKET: &str = "s3://lcmd-test-bucket/";

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    left: PathBuf,
    app: adw::Application,
}

impl Harness {
    fn new(id: &str, right: Location) -> Self {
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
        let _ = std::fs::remove_dir_all(&directory);
        let left = directory.join("left");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        crate::network::credentials::disable_keyring();
        crate::network::credentials::set_config_dir(Some(directory.join("config")));
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        store.config_mut().network.credential_storage = CredentialStorage::Encrypted;
        store.save().unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), right),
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
            left,
            app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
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

    fn loaded(&self, side: Side) -> bool {
        let state = self.window.state_snapshot();
        matches!(
            state.panel(side).active_tab().load,
            LoadState::Loaded { .. }
        )
    }

    /// Makes `side` active and puts its cursor on the row called `name`.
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

    /// The Connect to server dialog, opened for `initial`. It can come a
    /// moment later: a built-in client is first asked for a connection.
    fn connect_dialog(&self, initial: Option<&str>) -> adw::Dialog {
        crate::network::present(&self.window, Side::Left, initial);
        self.wait("Connect dialog", &|| self.window.visible_dialog().is_some());
        self.window.visible_dialog().unwrap()
    }

    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
    }

    fn config_text(&self) -> String {
        crate::tests::test_input::config_files_text(&self.directory.join("config"))
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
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

/// The visible preference rows (entries, switches, combos) under `root`, by
/// title.
fn visible_rows(root: &gtk::Widget) -> Vec<String> {
    widgets_of::<adw::PreferencesRow>(root)
        .into_iter()
        .filter(|row| row.is_visible() && row.parent().is_some_and(|parent| parent.is_visible()))
        .map(|row| row.title().to_string())
        .collect()
}

fn entry_row(root: &gtk::Widget, title: &str) -> adw::EntryRow {
    widgets_of::<adw::EntryRow>(root)
        .into_iter()
        .find(|row| row.title() == title)
        .unwrap_or_else(|| panic!("no row {title}"))
}

fn write_object(vfs: &dyn Vfs, uri: &str, data: &[u8]) {
    let mut writer = vfs
        .open_write(
            &Location::Remote {
                uri: uri.to_owned(),
            },
            WriteOpts,
        )
        .unwrap();
    writer.write_all(data).unwrap();
    writer.flush().unwrap();
}

fn read_object(vfs: &dyn Vfs, uri: &str) -> Option<Vec<u8>> {
    let mut reader = vfs
        .open_read(&Location::Remote {
            uri: uri.to_owned(),
        })
        .ok()?;
    let mut data = Vec::new();
    reader.read_to_end(&mut data).ok()?;
    Some(data)
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn cloud_bucket_lists_copies_in_and_out_and_deletes_folders() {
    // The bucket lives in memory; the backend never reaches a network.
    let backend = crate::network::cloud::backend().expect("cloud backend");
    let bucket = CloudUri::parse(BUCKET).unwrap();
    backend.insert_store(&bucket, Arc::new(InMemory::new()));
    write_object(
        backend,
        "s3://lcmd-test-bucket/docs/readme.txt",
        b"inside the bucket",
    );
    write_object(
        backend,
        "s3://lcmd-test-bucket/docs/deep/notes.txt",
        b"notes",
    );
    write_object(backend, "s3://lcmd-test-bucket/top.txt", b"top");
    backend
        .create_dir(&Location::Remote {
            uri: "s3://lcmd-test-bucket/empty".to_owned(),
        })
        .unwrap();

    let harness = Harness::new(
        "cloudpanel",
        Location::Remote {
            uri: BUCKET.to_owned(),
        },
    );
    std::fs::write(harness.left.join("local.txt"), b"from the local disk").unwrap();
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.window.dispatch(Msg::Refresh);
    harness.wait("bucket listing", &|| {
        harness.loaded(Side::Right) && harness.names(Side::Right) == ["docs", "empty", "top.txt"]
    });
    let folder = |name: &str| {
        harness
            .window
            .panel(Side::Right)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .is_some_and(|entry| entry.is_dir_like())
    };
    assert!(
        folder("docs") && folder("empty"),
        "key prefixes and markers are folders"
    );
    harness.wait("file system info", &|| {
        harness.window.panel_fs_info(Side::Right).is_some()
    });
    let info = harness.window.panel_fs_info(Side::Right).unwrap();
    assert_eq!(info.label, "S3 bucket");

    // Copy a local file into the bucket (F5 form, Copy).
    harness.select(Side::Left, "local.txt");
    harness.activate("copy");
    harness.wait("copy form", &|| harness.window.operations().test_has_form());
    Harness::pump(Duration::from_millis(300));
    harness.window.operations().test_submit_copy();
    harness.wait("uploaded object", &|| {
        read_object(backend, "s3://lcmd-test-bucket/local.txt").as_deref()
            == Some(b"from the local disk".as_slice())
    });
    harness.wait("uploaded object listed", &|| {
        harness.names(Side::Right).contains(&"local.txt".to_owned())
    });

    // Copy a folder out of the bucket, with everything under its prefix.
    harness.select(Side::Right, "docs");
    harness.activate("copy");
    harness.wait("copy form", &|| harness.window.operations().test_has_form());
    Harness::pump(Duration::from_millis(300));
    harness.window.operations().test_submit_copy();
    let copied = harness.left.join("docs");
    harness.wait("downloaded folder", &|| {
        std::fs::read(copied.join("deep/notes.txt")).is_ok_and(|data| data == b"notes")
            && std::fs::read(copied.join("readme.txt"))
                .is_ok_and(|data| data == b"inside the bucket")
    });
    harness.wait("operations idle", &|| {
        harness.window.operations().test_jobs_idle()
    });

    // Deleting a folder deletes every object under its prefix; the
    // confirmation says how many.
    harness.select(Side::Right, "docs");
    harness.activate("delete");
    harness.wait("delete confirmation", &|| {
        harness.window.operations().test_alert().is_some()
    });
    let alert = harness.window.operations().test_alert().unwrap();
    harness.wait("object count", &|| {
        alert
            .body()
            .contains("This deletes 2 objects in total, everything under the selected folders.")
    });
    harness.window.operations().test_confirm_delete();
    harness.wait("folder deleted", &|| {
        harness.names(Side::Right) == ["empty", "local.txt", "top.txt"]
    });
    assert!(read_object(backend, "s3://lcmd-test-bucket/docs/deep/notes.txt").is_none());
    assert!(read_object(backend, "s3://lcmd-test-bucket/top.txt").is_some());
    // Enter on an object opens it in the viewer (no desktop application can
    // open an s3:// URI), read through ranged requests.
    harness.select(Side::Right, "top.txt");
    harness.window.activate_selected();
    // The full viewer shows it: its status line names the s3 location and
    // its text rows hold the object's content.
    harness.wait("object in the viewer", &|| {
        gtk::Window::list_toplevels().iter().any(|toplevel| {
            let status = widgets_of::<gtk::Label>(toplevel).iter().any(|label| {
                label.widget_name() == "viewer-status"
                    && label.text().contains("s3://lcmd-test-bucket/top.txt")
            });
            let text = widgets_of::<gtk::ListView>(toplevel).iter().any(|list| {
                list.model().is_some_and(|model| {
                    (0..model.n_items())
                        .filter_map(|index| model.item(index).and_downcast::<gtk::StringObject>())
                        .any(|row| row.string().contains("top"))
                })
            });
            status && text
        })
    });
    // The root of a bucket has no parent folder to go up to.
    assert_eq!(
        lcmd_core::store::parent_location(&Location::Remote {
            uri: BUCKET.to_owned()
        }),
        None
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn cloud_open_with_menu_gives_the_application_a_temporary_copy() {
    use crate::archives::archive_open::seam;
    use crate::network::gui_tests::ftp_tests::{choose_in_submenu, fake_application};

    let marker = fake_application("%U");
    let backend = crate::network::cloud::backend().expect("cloud backend");
    let bucket = CloudUri::parse(BUCKET).unwrap();
    backend.insert_store(&bucket, Arc::new(InMemory::new()));
    write_object(backend, "s3://lcmd-test-bucket/top.txt", b"in the bucket");

    let harness = Harness::new(
        "cloudopenmenu",
        Location::Remote {
            uri: BUCKET.to_owned(),
        },
    );
    seam::set_base(&harness.directory.join("open"));
    harness.wait("bucket listing", &|| {
        harness.loaded(Side::Right) && harness.names(Side::Right) == ["top.txt"]
    });
    harness.select(Side::Right, "top.txt");
    choose_in_submenu(&harness.window);
    let question = || {
        let dialogs = harness.window.dialogs();
        (0..dialogs.n_items()).find_map(|index| {
            dialogs
                .item(index)
                .and_downcast::<crate::dialogs::question_dialog::QuestionDialog>()
        })
    };
    harness.wait("the question", &|| question().is_some());
    question().unwrap().respond("open");
    let started = || std::fs::read_to_string(&marker).unwrap_or_default();
    harness.wait("the application", &|| started().ends_with("top.txt\n"));
    let copy = PathBuf::from(started().lines().last().unwrap());
    assert!(copy.starts_with(harness.directory.join("open")), "{copy:?}");
    assert_eq!(std::fs::read(&copy).unwrap(), b"in the bucket");
    harness.wait("jobs done", &|| {
        harness.window.operations().test_jobs_idle()
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn cloud_account_level_lists_creates_and_deletes_containers() {
    // The account lives in memory; the backend never reaches a network.
    let backend = crate::network::cloud::backend().expect("cloud backend");
    let account = CloudUri::parse("azure://guiaccount/").unwrap();
    backend.insert_memory_account(&account, &["alpha"]);
    write_object(backend, "azure://guiaccount/alpha/a.txt", b"inside alpha");
    let harness = Harness::new(
        "cloudaccount",
        Location::Remote {
            uri: "azure://guiaccount/".to_owned(),
        },
    );
    harness.wait("container listing", &|| {
        harness.loaded(Side::Right) && harness.names(Side::Right) == ["alpha"]
    });
    harness.wait("file system info", &|| {
        harness.window.panel_fs_info(Side::Right).is_some()
    });
    assert_eq!(
        harness.window.panel_fs_info(Side::Right).unwrap().label,
        "Azure storage account"
    );
    // At the account level: new folders and deleting, but no files, no
    // renaming, and nothing copied in.
    harness.select(Side::Right, "alpha");
    assert!(harness.window.action_denial("mkdir").is_none());
    assert!(harness.window.action_denial("delete").is_none());
    assert!(harness.window.action_denial("rename").is_some());
    assert!(harness.window.action_denial("new-file").is_some());
    std::fs::write(harness.left.join("local.txt"), b"x").unwrap();
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.window.dispatch(Msg::Refresh);
    harness.select(Side::Left, "local.txt");
    assert!(harness.window.action_denial("copy").is_some());

    // F7 creates a container.
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.activate("mkdir");
    harness.wait("new folder form", &|| {
        harness.window.operations().test_has_form()
    });
    let form: gtk::Widget = harness.window.operations().test_form().unwrap().upcast();
    let entry = widgets_of::<gtk::Entry>(&form).into_iter().next().unwrap();
    entry.set_text("beta");
    widgets_of::<gtk::Button>(&form)
        .into_iter()
        .find(|button| button.label().is_some_and(|label| label == "Create"))
        .unwrap()
        .emit_clicked();
    harness.wait("new container", &|| {
        harness.names(Side::Right) == ["alpha", "beta"]
    });

    // The cursor goes to the new container once it is shown.
    harness.wait("cursor on the new container", &|| {
        let panel = harness.window.panel(Side::Right);
        panel.follow_target_for_test().is_none()
            && panel
                .selection()
                .selected_item()
                .and_downcast::<crate::panel::EntryObject>()
                .is_some_and(|row| row.name() == "beta")
    });

    // A container is entered like a folder, and left to the account level.
    let alpha = harness
        .window
        .panel(Side::Right)
        .entries()
        .iter()
        .find(|entry| entry.name == "alpha")
        .map(|entry| entry.location.clone())
        .unwrap();
    assert_eq!(
        alpha,
        Location::Remote {
            uri: "azure://guiaccount/alpha/".to_owned()
        }
    );
    harness.window.dispatch(Msg::Navigate(alpha));
    harness.wait("container contents", &|| {
        harness.loaded(Side::Right) && harness.names(Side::Right) == ["a.txt"]
    });
    harness.window.dispatch(Msg::GoParent);
    harness.wait("account level again", &|| {
        harness.loaded(Side::Right) && harness.names(Side::Right) == ["alpha", "beta"]
    });

    // F8 deletes a container, after the usual confirmation.
    harness.select(Side::Right, "alpha");
    harness.activate("delete");
    harness.wait("delete confirmation", &|| {
        harness.window.operations().test_alert().is_some()
    });
    harness.window.operations().test_confirm_delete();
    harness.wait("container deleted", &|| {
        harness.names(Side::Right) == ["beta"]
    });
    assert!(read_object(backend, "azure://guiaccount/alpha/a.txt").is_none());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn cloud_connect_dialog_and_edit_form_show_fields_per_type_and_keep_secrets_out_of_the_config() {
    let harness = Harness::new("cloudconnect", Location::local(std::env::temp_dir()));

    // Connect to server: S3 shows its fields, Azure its own.
    let dialog = harness.connect_dialog(None);
    let root: gtk::Widget = dialog.clone().upcast();
    let types = widgets_of::<gtk::DropDown>(&root)
        .into_iter()
        .next()
        .expect("type list");
    let model = types.model().unwrap();
    let index_of = |label: &str| {
        (0..model.n_items())
            .find(|index| {
                model
                    .item(*index)
                    .and_downcast::<gtk::StringObject>()
                    .is_some_and(|item| item.string() == label)
            })
            .unwrap_or_else(|| panic!("type {label} offered"))
    };
    types.set_selected(index_of("Amazon S3 (or compatible)"));
    Harness::pump(Duration::from_millis(200));
    let rows = visible_rows(&root);
    for expected in [
        "Bucket (optional)",
        "Folder (optional)",
        "Endpoint (optional)",
        "Region (optional)",
        "Path-style addressing",
        "Credentials",
        "Access key ID",
        "Secret access key",
    ] {
        assert!(
            rows.iter().any(|row| row == expected),
            "{expected}: {rows:?}"
        );
    }
    assert!(!rows.iter().any(|row| row == "Storage account"), "{rows:?}");
    let advanced = widgets_of::<adw::ExpanderRow>(&root)
        .into_iter()
        .next()
        .expect("advanced settings");
    crate::places::gui_tests::places_tests::screenshot("cloud-connect-s3-light");
    advanced.set_expanded(true);
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(300));
    crate::places::gui_tests::places_tests::screenshot("cloud-connect-s3-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    assert!(advanced.subtitle().contains("S3-compatible"));
    types.set_selected(index_of("Azure Blob Storage"));
    Harness::pump(Duration::from_millis(200));
    // The Advanced section speaks of Azure, not S3.
    assert!(
        !advanced.subtitle().contains("S3"),
        "{}",
        advanced.subtitle()
    );
    assert!(
        advanced.subtitle().contains("Azure"),
        "{}",
        advanced.subtitle()
    );
    let rows = visible_rows(&root);
    for expected in [
        "Storage account",
        "Container (optional)",
        "Account key or SAS token",
    ] {
        assert!(
            rows.iter().any(|row| row == expected),
            "{expected}: {rows:?}"
        );
    }
    for hidden in [
        "Region (optional)",
        "Path-style addressing",
        "Access key ID",
    ] {
        assert!(!rows.iter().any(|row| row == hidden), "{hidden}: {rows:?}");
    }

    // A failing connection (a closed port on the loopback interface) is
    // reported, and neither the location nor its secret is saved.
    types.set_selected(index_of("Amazon S3 (or compatible)"));
    Harness::pump(Duration::from_millis(100));
    entry_row(&root, "Bucket (optional)").set_text("photos");
    entry_row(&root, "Endpoint (optional)").set_text("http://127.0.0.1:9");
    entry_row(&root, "Access key ID").set_text("AKIDEXAMPLE");
    widgets_of::<adw::PasswordEntryRow>(&root)
        .into_iter()
        .find(|row| row.title() == "Secret access key")
        .unwrap()
        .set_text(SECRET);
    for label in ["Save as network location", "Remember password"] {
        widgets_of::<gtk::CheckButton>(&root)
            .into_iter()
            .find(|button| button.label().as_deref() == Some(label))
            .unwrap()
            .set_active(true);
    }
    widgets_of::<gtk::Button>(&root)
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Connect"))
        .unwrap()
        .emit_clicked();
    harness.wait("connection failure", &|| {
        widgets_of::<gtk::Label>(&root)
            .iter()
            .any(|label| label.text().starts_with("Connection failed:"))
    });
    assert_eq!(
        harness.window.config_snapshot().network.locations,
        Vec::new()
    );
    assert!(!harness.config_text().contains(SECRET));
    dialog.close();
    harness.wait("dialog closed", &|| {
        harness.window.visible_dialog().is_none()
    });

    // The edit form saves an S3 location with its settings; the secret goes
    // to the encrypted store, never into the configuration file as typed.
    crate::network::net_locations::open(&harness.window);
    harness.wait("manager open", &|| {
        crate::network::net_locations::current().is_some()
    });
    let manager = crate::network::net_locations::current().unwrap();
    EditForm::open(&manager, None);
    harness.wait("form open", &|| manager.form.borrow().is_some());
    let form = manager.form.borrow().clone().unwrap();
    let model = form.protocol.model().unwrap();
    let s3 = (0..model.n_items())
        .find(|index| {
            model
                .item(*index)
                .and_downcast::<gtk::StringObject>()
                .is_some_and(|item| item.string() == "Amazon S3 (or compatible)")
        })
        .expect("S3 offered");
    form.protocol.set_selected(s3);
    Harness::pump(Duration::from_millis(100));
    assert!(!form.host.is_visible() && !form.username.is_visible());
    form.name.set_text("Photos");
    form.cloud.container.set_text("photos");
    form.cloud.folder.set_text("2026/summer");
    form.cloud.endpoint.set_text("https://minio.example:9000");
    form.cloud.region.set_text("eu-central-1");
    form.cloud.path_style.set_active(true);
    form.cloud.set_mode(CredentialMode::Stored);
    Harness::pump(Duration::from_millis(100));
    assert!(form.cloud.key_id.is_visible() && form.cloud.secret.is_visible());
    form.cloud.key_id.set_text("AKIDEXAMPLE");
    form.cloud.secret.set_text(SECRET);
    Harness::pump(Duration::from_millis(300));
    crate::places::gui_tests::places_tests::screenshot("cloud-edit-form-light");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(300));
    crate::places::gui_tests::places_tests::screenshot("cloud-edit-form-dark");
    form.submit();
    harness.wait("secret saved", &|| {
        harness
            .window
            .config_snapshot()
            .network
            .locations
            .first()
            .is_some_and(|location| location.secret.is_some())
    });
    let saved = harness.window.config_snapshot().network.locations[0].clone();
    assert_eq!(saved.uri, "s3://photos/2026/summer");
    assert_eq!(
        saved.endpoint.as_deref(),
        Some("https://minio.example:9000")
    );
    assert_eq!(saved.region.as_deref(), Some("eu-central-1"));
    assert!(saved.path_style);
    assert_eq!(saved.username.as_deref(), Some("AKIDEXAMPLE"));
    assert_eq!(saved.credential, CredentialMode::Stored);
    assert_eq!(saved.cloud().unwrap().provider, CloudProvider::S3);
    let text = harness.config_text();
    assert!(!text.contains(SECRET), "secret in the config file:\n{text}");
    assert!(text.contains("path_style = true"), "{text}");
    let lookup = glib::MainContext::default().block_on(crate::network::credentials::lookup(&saved));
    match lookup {
        Lookup::Found { secret, .. } => assert_eq!(secret.expose(), SECRET),
        other => panic!("secret not found: {other:?}"),
    }
    assert_no_secret(&harness.directory.join("config"));
    manager.dialog.close();
}

/// A local server answering every request with a 403 and an S3 error body that
/// echoes signing material (which must never reach the dialog).
fn forbidden_server() -> String {
    refusing_server("AccessDenied")
}

/// The same with the service's error code `code`.
fn refusing_server(code: &'static str) -> String {
    use std::io::{BufRead as _, Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let body = format!(
                "<Error><Code>{code}</Code><Message>Access Denied by the bucket policy</Message><StringToSign>STRING-TO-SIGN-LEAK</StringToSign></Error>"
            );
            let _ = write!(
                stream,
                "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nContent-Type: application/xml\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    endpoint
}

/// Waits until `label` is allocated its whole natural height and lies inside
/// the visible part of the scrolled window around it (all lines readable
/// without scrolling).
fn assert_fully_visible(root: &gtk::Widget, label: &gtk::Label) {
    // The details sit outside any scrolled window (in the dialog's footer, or
    // below the list of the manager's page); a scrolled one would clip them.
    let scroller = label.ancestor(gtk::ScrolledWindow::static_type());
    let (frame, visible) = match &scroller {
        Some(scroller) => (scroller.clone(), scroller.height()),
        None => (root.clone(), root.height()),
    };
    let state = || {
        let natural = label.measure(gtk::Orientation::Vertical, label.width()).1;
        (
            natural,
            label.height(),
            label.compute_bounds(&frame),
            visible,
        )
    };
    let fits = || {
        let (natural, height, bounds, visible) = state();
        height >= natural
            && bounds.is_some_and(|b| {
                b.y() >= 0.0 && f64::from(b.y() + b.height()) <= f64::from(visible)
            })
    };
    let end = std::time::Instant::now() + PATIENCE;
    while !fits() && std::time::Instant::now() < end {
        Harness::pump(Duration::from_millis(100));
    }
    assert!(fits(), "details not fully visible: {:?}", state());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn failed_connection_test_shows_selectable_details_without_secrets() {
    let harness = Harness::new("clouddetails", Location::local(std::env::temp_dir()));
    let endpoint = forbidden_server();
    let dialog = harness.connect_dialog(None);
    let root: gtk::Widget = dialog.clone().upcast();
    let types = widgets_of::<gtk::DropDown>(&root)
        .into_iter()
        .next()
        .expect("type list");
    let model = types.model().unwrap();
    let s3 = (0..model.n_items())
        .find(|index| {
            model
                .item(*index)
                .and_downcast::<gtk::StringObject>()
                .is_some_and(|item| item.string() == "Amazon S3 (or compatible)")
        })
        .expect("S3 offered");
    types.set_selected(s3);
    Harness::pump(Duration::from_millis(100));
    entry_row(&root, "Bucket (optional)").set_text("photos");
    entry_row(&root, "Endpoint (optional)").set_text(&endpoint);
    entry_row(&root, "Access key ID").set_text("AKIDEXAMPLE");
    widgets_of::<adw::PasswordEntryRow>(&root)
        .into_iter()
        .find(|row| row.title() == "Secret access key")
        .unwrap()
        .set_text(SECRET);
    let details = widgets_of::<gtk::Expander>(&root)
        .into_iter()
        .find(|expander| expander.label().as_deref() == Some("Details"))
        .expect("details expander");
    assert!(!details.is_visible(), "no details before a failure");
    widgets_of::<gtk::Button>(&root)
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Connect"))
        .unwrap()
        .emit_clicked();
    harness.wait("details", &|| details.is_visible());
    let label = details
        .child()
        .and_downcast::<gtk::Label>()
        .expect("details text");
    assert!(label.is_selectable());
    let text = label.text().to_string();
    for expected in [
        "HTTP status: 403",
        "Error code: AccessDenied",
        "Access Denied by the bucket policy",
        "s3://photos/",
    ] {
        assert!(text.contains(expected), "{expected} missing in:\n{text}");
    }
    for leak in [SECRET, "STRING-TO-SIGN-LEAK"] {
        assert!(!text.contains(leak), "{leak} in:\n{text}");
    }
    assert!(
        widgets_of::<gtk::Label>(&root)
            .iter()
            .any(|label| label.text().starts_with("Connection failed:")),
        "the summary stays"
    );
    details.set_expanded(true);
    Harness::pump(Duration::from_millis(300));
    assert_fully_visible(&root, &label);
    Harness::pump(Duration::from_millis(1500));
    assert_fully_visible(&root, &label);
    crate::places::gui_tests::places_tests::screenshot("cloud-failure-details-light");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(1500));
    assert_fully_visible(&root, &label);
    crate::places::gui_tests::places_tests::screenshot("cloud-failure-details-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    dialog.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn network_locations_test_connection_shows_failure_details() {
    let harness = Harness::new("clouddetailsmgr", Location::local(std::env::temp_dir()));
    let endpoint = forbidden_server();
    crate::network::net_locations::open(&harness.window);
    harness.wait("manager open", &|| {
        crate::network::net_locations::current().is_some()
    });
    let manager = crate::network::net_locations::current().unwrap();
    EditForm::open(&manager, None);
    harness.wait("form open", &|| manager.form.borrow().is_some());
    let form = manager.form.borrow().clone().unwrap();
    let model = form.protocol.model().unwrap();
    let s3 = (0..model.n_items())
        .find(|index| {
            model
                .item(*index)
                .and_downcast::<gtk::StringObject>()
                .is_some_and(|item| item.string() == "Amazon S3 (or compatible)")
        })
        .expect("S3 offered");
    form.protocol.set_selected(s3);
    Harness::pump(Duration::from_millis(100));
    form.name.set_text("Photos");
    form.cloud.container.set_text("photos");
    form.cloud.endpoint.set_text(&endpoint);
    form.cloud.set_mode(CredentialMode::Anonymous);
    form.submit();
    harness.wait("location saved", &|| manager.selected().is_some());
    manager.test.emit_clicked();
    let details = manager.status_details.widget().clone();
    harness.wait("details", &|| details.is_visible());
    let label = details
        .child()
        .and_downcast::<gtk::Label>()
        .expect("details text");
    let text = label.text().to_string();
    assert!(text.contains("HTTP status: 403"), "{text}");
    assert!(text.contains("Error code: AccessDenied"), "{text}");
    assert!(!text.contains("STRING-TO-SIGN-LEAK"), "{text}");
    details.set_expanded(true);
    let root: gtk::Widget = manager.dialog.clone().upcast();
    assert_fully_visible(&root, &label);
    Harness::pump(Duration::from_millis(500));
    crate::places::gui_tests::places_tests::screenshot("cloud-failure-details-manager");
    manager.dialog.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_protocol_of_the_connect_dialog_follows_the_address_and_drops_an_old_error() {
    let harness = Harness::new("connectscheme", Location::local(std::env::temp_dir()));
    // As on Windows: with the built-in client the dialog comes a moment
    // after `present` returns, once it knows no connection is open.
    harness
        .window
        .save_config_setting("network.sftp_builtin", &true)
        .unwrap();
    harness.window.apply_settings_update("network.sftp_builtin");
    let dialog = harness.connect_dialog(Some("sftp://"));
    let root: gtk::Widget = dialog.clone().upcast();
    let types = widgets_of::<gtk::DropDown>(&root)
        .into_iter()
        .next()
        .expect("type list");
    let chosen = || {
        types
            .selected_item()
            .and_downcast::<gtk::StringObject>()
            .map(|item| item.string().to_string())
            .unwrap_or_default()
    };
    let address = widgets_of::<gtk::Entry>(&root)
        .into_iter()
        .find(|entry| entry.text().starts_with("sftp://"))
        .expect("the address");
    let error = || {
        widgets_of::<gtk::Label>(&root)
            .into_iter()
            .find(|label| label.has_css_class("error"))
            .expect("the error line")
    };

    address.set_text("ftp://host.invalid/folder");
    assert_eq!(chosen(), "FTP");
    assert_eq!(address.text(), "ftp://host.invalid/folder");

    address.set_text("sftp://host/?query");
    assert_eq!(chosen(), "SFTP");
    widgets_of::<gtk::Button>(&root)
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Connect"))
        .expect("Connect")
        .emit_clicked();
    assert!(!error().text().is_empty());
    types.set_selected(u32::from(types.selected() == 0));
    assert_eq!(error().text(), "");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn connect_dialog_fits_a_1024_by_768_screen_for_every_type_and_explains_remember_password() {
    let harness = Harness::new("connectfit", Location::local(std::env::temp_dir()));
    harness.window.set_default_size(1024, 768);
    Harness::pump(Duration::from_millis(300));
    let dialog = harness.connect_dialog(None);
    let root: gtk::Widget = dialog.clone().upcast();
    let types = widgets_of::<gtk::DropDown>(&root)
        .into_iter()
        .next()
        .expect("type list");
    let connect = widgets_of::<gtk::Button>(&root)
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Connect"))
        .expect("Connect button");
    let advanced = widgets_of::<adw::ExpanderRow>(&root)
        .into_iter()
        .next()
        .expect("advanced settings");
    // The fullest form: every optional row shown, the saved options ticked.
    advanced.set_expanded(true);
    let content = dialog.child().expect("dialog content");
    for index in 0..types.model().unwrap().n_items() {
        types.set_selected(index);
        Harness::pump(Duration::from_millis(300));
        let name = types
            .selected_item()
            .and_downcast::<gtk::StringObject>()
            .unwrap()
            .string();
        // The window is 768 px high: the dialog cannot be taller, and the
        // Connect button must lie inside it.
        assert!(
            content.height() <= 768,
            "{name}: dialog {} px high",
            content.height()
        );
        let bounds = connect
            .compute_bounds(&content)
            .unwrap_or_else(|| panic!("{name}: Connect button has no bounds"));
        assert!(
            connect.is_mapped() && bounds.y() >= 0.0,
            "{name}: Connect not shown"
        );
        assert!(
            f64::from(bounds.y() + bounds.height()) <= f64::from(content.height()) + 0.5,
            "{name}: Connect button below the dialog ({} > {})",
            bounds.y() + bounds.height(),
            content.height()
        );
    }
    types.set_selected(
        (0..types.model().unwrap().n_items())
            .find(|index| {
                types
                    .model()
                    .unwrap()
                    .item(*index)
                    .and_downcast::<gtk::StringObject>()
                    .is_some_and(|item| item.string() == "Amazon S3 (or compatible)")
            })
            .expect("S3 offered"),
    );
    Harness::pump(Duration::from_millis(300));
    crate::places::gui_tests::places_tests::screenshot("connect-fit-s3-light");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(300));
    crate::places::gui_tests::places_tests::screenshot("connect-fit-s3-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);

    // "Remember password" belongs to a saved location: it says so while it is
    // out of reach, and works once the location is to be saved.
    let check = |label: &str| {
        widgets_of::<gtk::CheckButton>(&root)
            .into_iter()
            .find(|button| button.label().as_deref() == Some(label))
            .unwrap_or_else(|| panic!("no check button {label}"))
    };
    let save = check("Save as network location");
    let remember = check("Remember password");
    assert!(!remember.is_sensitive());
    assert_eq!(
        remember.tooltip_text().as_deref(),
        Some("Save the location to remember its password")
    );
    save.set_active(true);
    assert!(remember.is_sensitive());
    assert_eq!(remember.tooltip_text(), None);
    remember.set_active(true);
    save.set_active(false);
    assert!(!remember.is_sensitive() && !remember.is_active());
    assert!(remember.tooltip_text().is_some());
    dialog.close();
}

/// No file under `directory` holds the secret as typed.
fn assert_no_secret(directory: &Path) {
    for entry in std::fs::read_dir(directory).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            assert_no_secret(&path);
        } else if let Ok(data) = std::fs::read(&path) {
            assert!(
                !data
                    .windows(SECRET.len())
                    .any(|window| window == SECRET.as_bytes()),
                "secret in {}",
                path.display()
            );
        }
    }
}

mod aws;
mod azure;

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_refused_secret_is_said_when_it_is_asked_again() {
    let harness = Harness::new("cloudrefused", Location::local(std::env::temp_dir()));
    let location = lcmd_core::network::NetworkLocation {
        id: "a".repeat(32),
        name: "Photos".to_owned(),
        uri: "s3://refused-photos/".to_owned(),
        username: Some("AKIDEXAMPLE".to_owned()),
        credential: CredentialMode::Ask,
        endpoint: Some(refusing_server("SignatureDoesNotMatch")),
        path_style: true,
        ..lcmd_core::network::NetworkLocation::default()
    };
    let said = "The server did not accept the secret.";
    let ask = || {
        crate::network::cloud::configure(&harness.window, &location, None, |_| {});
        harness.wait("the question", &|| {
            harness.window.visible_dialog().is_some()
        });
        Harness::pump(Duration::from_millis(300));
        harness.window.visible_dialog().unwrap()
    };
    let shown = |dialog: &adw::Dialog| {
        widgets_of::<gtk::Label>(dialog.upcast_ref())
            .iter()
            .any(|label| label.text() == said)
    };
    crate::a11y::take_announcements();
    let dialog = ask();
    assert!(!shown(&dialog), "nothing was tried yet");
    widgets_of::<gtk::PasswordEntry>(dialog.upcast_ref())
        .first()
        .unwrap()
        .set_text(SECRET);
    widgets_of::<gtk::Button>(dialog.upcast_ref())
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Connect"))
        .unwrap()
        .emit_clicked();
    harness.wait("the question closed", &|| {
        harness.window.visible_dialog().is_none()
    });
    let dialog = ask();
    assert!(shown(&dialog));
    assert!(crate::a11y::take_announcements().contains(&said.to_owned()));
    dialog.force_close();
}

/// An S3 server on the loopback interface with one object in every bucket; it
/// records the request lines.
fn listing_server() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::BufRead as _;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            seen.lock().unwrap().push(head);
            let body = "<ListBucketResult><Name>photos</Name><KeyCount>1</KeyCount>\
                <IsTruncated>false</IsTruncated><Contents><Key>hello.txt</Key>\
                <LastModified>2026-01-01T00:00:00.000Z</LastModified><ETag>\"x\"</ETag>\
                <Size>5</Size></Contents></ListBucketResult>";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/xml\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (endpoint, requests)
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_connection_that_was_not_saved_goes_to_its_own_server_after_a_restart() {
    const KEY_ID: &str = "AKIDRESTART";
    let harness = Harness::new("cloudrestart", Location::local(std::env::temp_dir()));
    let (endpoint, requests) = listing_server();
    let config = harness.directory.join("config");
    crate::window::session_autosave::install(lcmd_core::SessionStore::open(Some(&config)).unwrap());

    // Connect to server, without saving.
    let dialog = harness.connect_dialog(Some("s3://photos/"));
    let root: gtk::Widget = dialog.clone().upcast();
    entry_row(&root, "Endpoint (optional)").set_text(&endpoint);
    entry_row(&root, "Access key ID").set_text(KEY_ID);
    widgets_of::<adw::PasswordEntryRow>(&root)
        .into_iter()
        .find(|row| row.title() == "Secret access key")
        .unwrap()
        .set_text(SECRET);
    if let Some(save) = widgets_of::<adw::SwitchRow>(&root)
        .into_iter()
        .find(|row| row.title().starts_with("Save"))
    {
        save.set_active(false);
    }
    for save in widgets_of::<gtk::CheckButton>(&root) {
        save.set_active(false);
    }
    widgets_of::<gtk::Button>(&root)
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Connect"))
        .unwrap()
        .emit_clicked();
    harness.wait("the bucket", &|| harness.names(Side::Left) == ["hello.txt"]);
    assert_eq!(harness.window.config_snapshot().network.locations, []);

    crate::window::session_autosave::finish(&harness.window);
    let text = std::fs::read_to_string(config.join("session.toml")).unwrap();
    assert!(text.contains(&endpoint), "{text}");
    assert!(!text.contains(SECRET) && !text.contains(KEY_ID), "{text}");

    // A new process knows nothing but the session.
    let bucket = CloudUri::parse("s3://photos/").unwrap();
    crate::network::cloud::backend().unwrap().forget(&bucket);
    crate::network::cloud::forget_remembered();
    let session = lcmd_core::SessionStore::open(Some(&config)).unwrap();
    let before = requests.lock().unwrap().len();
    crate::network::cloud::prepare(Some(session.session()), &[], 5);
    let state = crate::application::restored_state(
        &session.session().windows[0],
        &Location::local(&harness.left),
    );
    let window =
        crate::application::build_window(&harness.app, &harness.window.config_store(), state);
    window.present();
    crate::network::cloud::restore(&window);
    let panel = window.panel(Side::Left);
    let button = panel.retry_button();
    harness.wait("the page of a server that is not connected", &|| {
        button
            .ancestor(adw::StatusPage::static_type())
            .and_downcast::<adw::StatusPage>()
            .is_some_and(|page| page.title() == "Not connected")
    });
    assert_eq!(
        requests.lock().unwrap().len(),
        before,
        "nothing was asked yet"
    );

    button.emit_clicked();
    harness.wait("the sign-in", &|| window.visible_dialog().is_some());
    let question = window
        .visible_dialog()
        .and_downcast::<crate::dialogs::question_dialog::QuestionDialog>()
        .expect("the sign-in");
    let root: gtk::Widget = question.clone().upcast();
    widgets_of::<gtk::Entry>(&root)[0].set_text(KEY_ID);
    widgets_of::<gtk::PasswordEntry>(&root)[0].set_text(SECRET);
    question.respond("connect");
    harness.wait("the bucket again", &|| {
        panel
            .entries()
            .iter()
            .any(|entry| entry.name == "hello.txt")
    });
    let requests = requests.lock().unwrap();
    assert!(requests.len() > before);
    assert!(
        requests.last().unwrap().contains(KEY_ID),
        "signed with the typed id"
    );
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_copy_to_a_saved_location_that_is_not_connected_reaches_no_server() {
    let harness = Harness::new("cloudheldcopy", Location::local(std::env::temp_dir()));
    let (endpoint, requests) = listing_server();
    let mut saved = lcmd_core::network::NetworkLocation::new("Mine", "s3://held-target/").unwrap();
    saved.endpoint = Some(endpoint);
    saved.username = Some("AKIDEXAMPLE".to_owned());
    // Added while lcmd runs.
    harness
        .window
        .save_config_setting("network.locations", &vec![saved])
        .unwrap();
    std::fs::write(harness.left.join("local.txt"), b"private").unwrap();
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.window.dispatch(Msg::Refresh);
    harness.select(Side::Left, "local.txt");

    harness.activate("copy");
    harness.wait("copy form", &|| harness.window.operations().test_has_form());
    Harness::pump(Duration::from_millis(300));
    let form: gtk::Widget = harness.window.operations().test_form().unwrap().upcast();
    widgets_of::<gtk::Entry>(&form)[0].set_text("s3://held-target/");
    harness.window.operations().test_submit_copy();
    // What the job says is shown in one of the windows.
    let told = || {
        gtk::Window::list_toplevels().iter().any(|toplevel| {
            widgets_of::<gtk::Label>(toplevel).iter().any(|label| {
                label.is_mapped()
                    && label
                        .text()
                        .contains("The server of this folder is not connected.")
            })
        })
    };
    harness.wait("the reason", &told);
    assert!(requests.lock().unwrap().is_empty(), "{requests:?}");
}
