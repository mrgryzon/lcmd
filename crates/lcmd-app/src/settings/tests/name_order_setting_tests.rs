//! GUI test of the two switches of the order of names in Preferences. Ignored:
//! each GUI test runs in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::panel::EntryObject;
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

fn names(window: &LcmdWindow, side: Side) -> String {
    let selection = window.panel(side).selection().clone();
    (0..selection.n_items())
        .filter_map(|at| selection.item(at).and_downcast::<EntryObject>())
        .filter_map(|object| object.entry())
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn both_panels_are_sorted_again_as_the_switches_of_name_order_change() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.nameorder")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-name-order-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let files = directory.join("files");
    std::fs::create_dir_all(&files).unwrap();
    for name in ["Z", "ł", "m", "b", "A", "l"] {
        std::fs::write(files.join(name), name).unwrap();
    }
    crate::appearance::name_order::set_locale(Some("pl_PL.UTF-8".to_owned()));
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
    let both = |expected: &str| {
        pump_until(expected, &|| {
            names(&window, Side::Left) == expected && names(&window, Side::Right) == expected
        });
    };
    // Both switches are on by default.
    both("A b l ł m Z");

    let (close, root) = crate::settings::test_open_panels(&window);
    pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let row = |title: &str| {
        all.iter()
            .filter_map(|widget| widget.downcast_ref::<adw::SwitchRow>())
            .find(|row| row.title() == title)
            .unwrap_or_else(|| panic!("the row {title}"))
            .clone()
    };
    let language = row("Sort names by the rules of your language");
    let case = row("Ignore case when sorting names");
    assert!(language.is_active() && case.is_active());
    language.set_active(false);
    both("A b l m Z ł");
    case.set_active(false);
    both("A Z b l m ł");
    case.set_active(true);
    language.set_active(true);
    both("A b l ł m Z");
    close();
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}
