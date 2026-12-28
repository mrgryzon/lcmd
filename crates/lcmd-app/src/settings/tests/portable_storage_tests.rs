//! GUI test: in portable mode Preferences does not offer the keyring for
//! saved passwords. Ignored: each GUI test runs in its own process on an
//! isolated X11 display.

use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use gtk::prelude::*;
use lcmd_core::portable::{self, Mode};
use lcmd_core::{AppState, ConfigStore, Location};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::window::{LcmdWindow, WindowOptions};

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + duration;
    while std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn collect(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        collect(&next, out);
    }
}

fn labels(row: &adw::ComboRow) -> Vec<String> {
    let model = row.model().unwrap();
    (0..model.n_items())
        .map(|index| {
            model
                .item(index)
                .and_downcast::<gtk::StringObject>()
                .unwrap()
                .string()
                .to_string()
        })
        .collect()
}

/// A system without a keyring (Windows): the same as portable mode, in its own
/// words.
fn without_a_system_keyring(window: &LcmdWindow, find_row: &dyn Fn(&gtk::Widget) -> adw::ComboRow) {
    crate::network::credentials::set_no_system_keyring(true);
    let (close, root) = crate::settings::test_open_page(window, "network");
    pump(Duration::from_millis(600));
    let row = find_row(&root);
    let shown = labels(&row);
    assert!(
        !shown.iter().any(|label| label.contains("keyring")),
        "{shown:?}"
    );
    assert_eq!(shown[row.selected() as usize], "Encrypted in settings");
    let subtitle = row.subtitle().unwrap_or_default();
    assert!(
        subtitle.starts_with("There is no system keyring"),
        "{subtitle}"
    );
    close();
    crate::network::credentials::set_no_system_keyring(false);
    pump(Duration::from_millis(300));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn portable_mode_offers_no_keyring_for_saved_passwords() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.portablestorage")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-portable-storage-{}", std::process::id()));
    std::fs::create_dir_all(directory.join("config")).unwrap();
    std::fs::create_dir_all(directory.join("files")).unwrap();
    // A setting saved before the copy became portable: "automatic".
    std::fs::write(
        directory.join("config").join("lcmd.toml"),
        "[network]\ncredential_storage = \"automatic\"\n",
    )
    .unwrap();
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    let state = AppState::new(
        Location::local(directory.join("files")),
        Location::local(directory.join("files")),
    );
    let window = LcmdWindow::new(
        &app,
        state,
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump(Duration::from_millis(500));

    let find_row = |root: &gtk::Widget| {
        let mut all = Vec::new();
        collect(root, &mut all);
        all.iter()
            .filter_map(|widget| widget.downcast_ref::<adw::ComboRow>())
            .find(|row| row.title() == "Save passwords of network locations")
            .expect("password storage row")
            .clone()
    };

    // Normal: the keyring choice is there, where the system has a keyring.
    let has_keyring = lcmd_gio::keyring::possible();
    let (close, root) = crate::settings::test_open_page(&window, "network");
    pump(Duration::from_millis(600));
    let row = find_row(&root);
    assert_eq!(
        labels(&row).iter().any(|label| label.contains("keyring")),
        has_keyring,
        "{:?}",
        labels(&row)
    );
    close();
    pump(Duration::from_millis(300));

    without_a_system_keyring(&window, &find_row);

    // Portable: no keyring choice, a stored "automatic" shows as encrypted, and
    // the row says why.
    portable::set_for_tests(
        Mode::On {
            program_dir: directory.clone(),
            data_dir: directory.join("lcmd-data"),
        },
        false,
    );
    let (close, root) = crate::settings::test_open_page(&window, "network");
    pump(Duration::from_millis(600));
    let row = find_row(&root);
    let shown = labels(&row);
    assert!(
        !shown.iter().any(|label| label.contains("keyring")),
        "{shown:?}"
    );
    assert_eq!(shown[row.selected() as usize], "Encrypted in settings");
    assert!(
        row.subtitle().unwrap_or_default().contains("portable"),
        "{:?}",
        row.subtitle()
    );
    row.set_selected(u32::try_from(shown.len() - 1).unwrap());
    pump(Duration::from_millis(300));
    assert_eq!(
        window.config_snapshot().network.credential_storage,
        lcmd_core::network::CredentialStorage::Never
    );
    close();
    portable::set_for_tests(Mode::Off, false);
    let _ = std::fs::remove_dir_all(&directory);
}
