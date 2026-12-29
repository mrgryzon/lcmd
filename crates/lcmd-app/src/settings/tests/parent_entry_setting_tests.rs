//! GUI test of "Show parent folder entry" in Preferences. Ignored: each GUI
//! test runs in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};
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
fn the_parent_folder_entry_follows_its_switch_at_once() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.parententry")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-parent-entry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let files = directory.join("files");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("a.txt"), "a").unwrap();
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
    let rows = |side| window.panel(side).selection().n_items();
    pump_until("both rows", &|| {
        rows(Side::Left) == 2 && rows(Side::Right) == 2
    });

    let (close, root) = crate::settings::test_open_general(&window);
    pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::SwitchRow>())
        .find(|row| row.title() == "Show parent folder entry")
        .expect("the setting row")
        .clone();
    row.set_active(false);
    pump_until("no parent entry", &|| {
        rows(Side::Left) == 1 && rows(Side::Right) == 1
    });
    row.set_active(true);
    pump_until("the parent entry again", &|| {
        rows(Side::Left) == 2 && rows(Side::Right) == 2
    });
    close();
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}
