//! GUI test of a notice given while Preferences is shown. Ignored: each GUI
//! test runs in its own process on an isolated X11 display.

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

fn shown(window: &LcmdWindow, text: &str) -> bool {
    let mut all = Vec::new();
    collect(window.upcast_ref(), &mut all);
    all.iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
        .any(|label| label.is_mapped() && label.text().contains(text))
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_refused_value_is_reported_over_preferences() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.pagenotice")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-page-notice-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let files = directory.join("files");
    std::fs::create_dir_all(&files).unwrap();
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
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
    pump(Duration::from_millis(300));

    let (close, root) = crate::settings::test_open_general(&window);
    pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::EntryRow>())
        .find(|row| row.title() == "Date format")
        .expect("the setting row")
        .clone();
    row.set_text("%Q");
    row.emit_by_name::<()>("apply", &[]);
    pump(Duration::from_millis(600));
    assert!(
        shown(&window, "Invalid date format"),
        "the refusal is hidden"
    );
    close();
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}
