//! GUI tests of the sort arrow in the column headers: it follows the tab's
//! sort order, not only header clicks. Ignored: each must run in its own
//! process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side, SortKey};

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left: PathBuf = directory.join("left");
        let right: PathBuf = directory.join("right");
        for root in [&left, &right] {
            std::fs::create_dir_all(root.join("aaa")).unwrap();
            std::fs::write(root.join("zzz.txt"), "x").unwrap();
        }
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let state = AppState::new(Location::local(&left), Location::local(&right));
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
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self { window, _app: app };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("both listings", &|| {
            [Side::Left, Side::Right]
                .iter()
                .all(|side| harness.window.panel(*side).entries().len() >= 2)
        });
        harness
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

    fn action(&self, name: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, name, None);
        self.wait("action settled", &|| true);
    }

    /// The title and direction of the column the header arrow is on.
    fn indicator(&self) -> Option<(String, gtk::SortType)> {
        let sorter = self
            .window
            .panel(Side::Left)
            .view()
            .sorter()
            .and_downcast::<gtk::ColumnViewSorter>()?;
        let column = sorter.primary_sort_column()?;
        Some((
            column
                .title()
                .map(|title| title.to_string())
                .unwrap_or_default(),
            sorter.primary_sort_order(),
        ))
    }

    /// Saves a screenshot into `LCMD_SHOT_DIR` (nothing when unset).
    fn screenshot(&self, name: &str) {
        let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") else {
            return;
        };
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        crate::devtools::window_texture(&self.window)
            .expect("window texture")
            .save_to_png(std::path::Path::new(&dir).join(format!("{name}.png")))
            .expect("PNG");
    }

    fn sort(&self) -> (SortKey, bool) {
        let spec = self.window.tab_settings(Side::Left).0;
        (spec.key, spec.ascending)
    }
}

#[test]
#[ignore = "GUI test: needs its own process and an X11 display"]
fn header_arrow_follows_the_tab_sort() {
    let h = Harness::new("sortindicator");
    // Startup: sorted by name, ascending, and the header says so.
    assert_eq!(h.sort(), (SortKey::Name, true));
    h.wait("arrow on Name at startup", &|| {
        h.indicator() == Some(("Name".to_owned(), gtk::SortType::Ascending))
    });

    h.screenshot("sort-indicator-startup");

    // A command, not a header click.
    h.action("sort-size");
    h.wait("size sort", &|| h.sort().0 == SortKey::Size);
    h.wait("arrow on Size", &|| {
        h.indicator().map(|(title, _)| title) == Some("Size".to_owned())
    });
    h.screenshot("sort-indicator-size");
    // The same command again flips the direction.
    let (_, ascending) = h.sort();
    h.action("sort-size");
    h.wait("direction flipped", &|| h.sort().1 != ascending);
    h.wait("arrow flipped", &|| {
        let (_, ascending) = h.sort();
        h.indicator().map(|(_, order)| order)
            == Some(if ascending {
                gtk::SortType::Ascending
            } else {
                gtk::SortType::Descending
            })
    });

    // A second tab with its own sort: each tab shows its own arrow.
    h.action("new-tab");
    h.wait("two tabs", &|| {
        h.window
            .with_state(|state| state.panel(Side::Left).tabs.len())
            == 2
    });
    h.action("sort-date");
    h.wait("date sort in tab 2", &|| h.sort().0 == SortKey::Date);
    h.wait("arrow on Date", &|| {
        h.indicator().map(|(title, _)| title) == Some("Date".to_owned())
    });
    h.action("tab-1");
    h.wait("size sort in tab 1", &|| h.sort().0 == SortKey::Size);
    h.wait("arrow back on Size", &|| {
        h.indicator().map(|(title, _)| title) == Some("Size".to_owned())
    });
}
