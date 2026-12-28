//! GUI test of the colour rows in Preferences (hex entry and picker button). Ignored: each GUI test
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
fn color_row_syncs_entry_and_picker_and_saves() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.colorrow")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-colorrow-{}", std::process::id()));
    std::fs::create_dir_all(directory.join("config")).unwrap();
    std::fs::create_dir_all(directory.join("files")).unwrap();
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

    let (close, root) = crate::settings::test_open_page(&window, "appearance");
    pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    // "From the skin" is the default; "Custom" shows the colour entry.
    let source = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::ComboRow>())
        .find(|row| row.title() == "Mark color")
        .expect("mark color row")
        .clone();
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::EntryRow>())
        .find(|row| row.title() == "Custom mark color")
        .expect("custom mark color row")
        .clone();
    assert_eq!(source.selected(), 0);
    assert!(!row.is_visible());
    source.set_selected(1);
    pump(Duration::from_millis(300));
    assert!(row.is_visible());
    assert_eq!(window.config_snapshot().appearance.mark_color, "#3584e4");
    let mut inner = Vec::new();
    collect(row.upcast_ref(), &mut inner);
    let button = inner
        .iter()
        .find_map(|widget| widget.downcast_ref::<gtk::ColorDialogButton>())
        .expect("picker button")
        .clone();
    let saved = || crate::tests::test_input::config_files_text(&directory.join("config"));

    // Typing a hex value updates the picker; Enter / apply saves it.
    row.set_text("#ff0000");
    assert_eq!(
        crate::settings::color_setting::to_hex(&button.rgba()),
        "#ff0000"
    );
    assert!(!row.has_css_class("error"));
    assert!(
        !saved().contains("#ff0000"),
        "typing alone does not save yet"
    );
    row.emit_by_name::<()>("apply", &[]);
    pump(Duration::from_millis(300));
    assert_eq!(window.config_snapshot().appearance.mark_color, "#ff0000");
    assert!(saved().contains("mark_color = \"#ff0000\""), "{}", saved());

    // Text that is not a colour shows the error style and is not saved.
    row.set_text("nonsense");
    assert!(row.has_css_class("error"));
    row.emit_by_name::<()>("apply", &[]);
    pump(Duration::from_millis(300));
    assert_eq!(window.config_snapshot().appearance.mark_color, "#ff0000");

    // Picking a colour writes the entry and saves.
    button.set_rgba(&gtk::gdk::RGBA::new(0.0, 1.0, 0.0, 1.0));
    pump(Duration::from_millis(300));
    assert_eq!(row.text(), "#00ff00");
    assert!(!row.has_css_class("error"));
    assert_eq!(window.config_snapshot().appearance.mark_color, "#00ff00");
    assert!(saved().contains("mark_color = \"#00ff00\""), "{}", saved());
    source.set_selected(0);
    pump(Duration::from_millis(300));
    assert!(!row.is_visible());
    assert_eq!(window.config_snapshot().appearance.mark_color, "skin");
    close();
    let _ = std::fs::remove_dir_all(&directory);
}
