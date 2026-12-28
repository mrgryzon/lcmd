//! GUI test of the language setting in Preferences. Ignored: each GUI test
//! runs in its own process on an isolated X11 display.

use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use gtk::prelude::*;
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

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn language_setting_is_saved_and_unknown_codes_show_the_system_default() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.language")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-language-{}", std::process::id()));
    std::fs::create_dir_all(directory.join("config")).unwrap();
    std::fs::create_dir_all(directory.join("files")).unwrap();
    // A saved language without a translation behaves like the system default.
    std::fs::write(
        directory.join("config").join("lcmd.toml"),
        "[interface]\nlanguage = \"zz\"\n",
    )
    .unwrap();
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    assert_eq!(config.interface.language, "zz");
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

    let (close, root) = crate::settings::test_open_general(&window);
    pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::ComboRow>())
        .find(|row| row.title() == "Language")
        .expect("language row")
        .clone();
    let model = row.model().unwrap();
    let labels = (0..model.n_items())
        .map(|index| {
            model
                .item(index)
                .and_downcast::<gtk::StringObject>()
                .unwrap()
                .string()
                .to_string()
        })
        .collect::<Vec<_>>();
    assert_eq!(labels.first().map(String::as_str), Some("System default"));
    assert!(labels.contains(&"English".to_owned()), "{labels:?}");
    if std::env::var_os("LCMD_LOCALE_DIR").is_none() {
        for name in ["Čeština", "Français", "Polski", "Slovenčina"] {
            assert!(labels.contains(&name.to_owned()), "{labels:?}");
        }
    }
    assert_eq!(
        row.selected(),
        0,
        "an unknown code shows the system default"
    );

    let english = labels.iter().position(|label| label == "English").unwrap();
    row.set_selected(u32::try_from(english).unwrap());
    pump(Duration::from_millis(300));
    assert_eq!(window.config_snapshot().interface.language, "en");
    let saved = crate::tests::test_input::config_files_text(&directory.join("config"));
    assert!(saved.contains("language = \"en\""), "{saved}");
    row.set_selected(0);
    pump(Duration::from_millis(300));
    assert_eq!(window.config_snapshot().interface.language, "system");
    close();
    let _ = std::fs::remove_dir_all(&directory);
}
