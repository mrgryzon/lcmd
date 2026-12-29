//! GUI test of "Open archives and disk images with Enter" in Preferences. Ignored: each GUI
//! test runs in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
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

fn pump_until(what: &str, predicate: &dyn Fn() -> bool) {
    let deadline = std::time::Instant::now() + PATIENCE;
    while !predicate() && std::time::Instant::now() < deadline {
        pump(Duration::from_millis(20));
    }
    assert!(predicate(), "timed out waiting for {what}");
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
fn open_archives_with_enter_is_a_typed_setting_that_takes_effect() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.enterbrowse")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-enter-browse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(directory.join("config")).unwrap();
    let files = directory.join("files");
    std::fs::create_dir_all(&files).unwrap();
    crate::tests::test_input::write_zip(&files.join("fixture.zip"), &[("a.txt", "a")]);
    // An old file with the key: it loads as the typed field.
    std::fs::write(
        directory.join("config").join("lcmd.toml"),
        "[archives]\nenter_to_browse = false\n",
    )
    .unwrap();
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    assert!(!config.archives.enter_to_browse);
    assert!(config.archives.extra.is_empty());
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&files), Location::local(&files)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump(Duration::from_millis(500));
    pump_until("listing", &|| {
        window
            .state_snapshot()
            .panel(lcmd_core::Side::Left)
            .active_tab()
            .visible_entries()
            .any(|entry| entry.name == "fixture.zip")
    });

    let (close, root) = crate::settings::test_open_archives(&window);
    pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::SwitchRow>())
        .find(|row| row.title() == "Open archives and disk images with Enter")
        .expect("the setting row")
        .clone();
    assert!(!row.is_active());
    assert_eq!(
        row.subtitle().as_deref(),
        Some(
            "When off, Enter opens them in their default application. Right arrow and \
             Ctrl+Page Down always open them like folders."
        )
    );
    row.set_active(true);
    pump(Duration::from_millis(300));
    assert!(window.config_snapshot().archives.enter_to_browse);
    let saved = crate::tests::test_input::config_files_text(&directory.join("config"));
    assert!(saved.contains("enter_to_browse = true"), "{saved}");
    close();
    pump(Duration::from_millis(300));

    // Enter now browses the archive.
    let panel = window.panel(lcmd_core::Side::Left);
    let index = (0..panel.selection().n_items())
        .find(|&index| {
            panel
                .selection()
                .item(index)
                .and_downcast::<crate::panel::EntryObject>()
                .is_some_and(|row| row.name() == "fixture.zip")
        })
        .expect("archive row");
    panel.selection().set_selected(index);
    window.activate_selected();
    pump_until("archive opened", &|| {
        matches!(
            window
                .state_snapshot()
                .panel(lcmd_core::Side::Left)
                .active_tab()
                .location,
            Location::Archive { .. }
        )
    });
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}
