//! GUI tests that the rows of a folder are gone once the panel has left it:
//! rows kept by a forgotten reference made the memory grow with every visit.
//! Ignored: each must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ColumnConfig, ConfigStore, CustomColumnConfig, Location, Msg, Side};

use crate::panel::EntryObject;
use crate::window::{LcmdWindow, WindowOptions};

const FILES: usize = 40;

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: libadwaita::Application,
}

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait(what: &str, condition: &dyn Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        pump(Duration::from_millis(10));
    }
}

/// The row boxes (one per cell) below `widget`.
fn cells(widget: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    let mut child = widget.first_child();
    while let Some(current) = child {
        if current.has_css_class("entry-row") {
            out.push(current.clone());
        }
        cells(&current, out);
        child = current.next_sibling();
    }
}

impl Harness {
    /// A folder `full` with files and an empty one, with every column shown.
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        for folder in ["full", "empty", "config"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for index in 0..FILES {
            std::fs::write(root.join(format!("full/file{index}.txt")), "x").unwrap();
        }
        let mut store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let mut modes = store.config().view_modes.clone();
        modes[0].columns = [
            "name",
            "ext",
            "size",
            "modified",
            "attrs",
            "git",
            "comment",
            "owner",
            "custom:kind",
        ]
        .iter()
        .map(|id| ColumnConfig {
            id: (*id).to_owned(),
            visible: true,
            ..ColumnConfig::default()
        })
        .collect();
        let custom = [CustomColumnConfig {
            id: "kind".to_owned(),
            title: "Kind".to_owned(),
            template: "{ext}".to_owned(),
            ..CustomColumnConfig::default()
        }];
        store.set("custom_columns", &custom).unwrap();
        store.set("view_modes", &modes).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(
                Location::local(root.join("empty")),
                Location::local(root.join("empty")),
            ),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_view_modes(modes);
        window.set_default_size(1600, 700);
        window.present();
        gio::prelude::ActionGroupExt::activate_action(&window, "show-only-left", None);
        wait("the window", &|| window.is_mapped() && !window.is_loading());
        pump(Duration::from_millis(300));
        Self {
            window,
            root,
            _app: app,
        }
    }

    fn go(&self, folder: &str, files: usize) {
        let path: &Path = &self.root.join(folder);
        self.window.dispatch(Msg::Navigate(Location::local(path)));
        wait(folder, &|| {
            !self.window.is_loading()
                && self.window.panel(Side::Left).entries().len() == files
                && self.window.location(Side::Left) == Location::local(path)
        });
        // The rows are made and dropped by the next frames.
        pump(Duration::from_millis(200));
    }

    fn list(&self) -> gtk::Widget {
        let panel = self.window.panel(Side::Left);
        if panel.is_brief() {
            panel.grid().upcast()
        } else {
            panel.view().upcast()
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// In every view and with every column on, nothing keeps the cells or the row
/// objects of a folder once the panel shows another one.
#[test]
#[ignore = "requires a display; run in its own process"]
fn leaving_a_folder_frees_its_rows() {
    let harness = Harness::new("rowlifetime");
    for view in ["full", "brief", "thumbnails"] {
        harness.window.dispatch(Msg::SetPanelViewMode {
            side: Side::Left,
            mode: view.into(),
        });
        pump(Duration::from_millis(200));
        let mut seen: Vec<(String, glib::WeakRef<gtk::Widget>)> = Vec::new();
        let mut objects: Vec<glib::WeakRef<EntryObject>> = Vec::new();
        for _ in 0..3 {
            harness.go("full", FILES);
            let mut now = Vec::new();
            cells(&harness.list(), &mut now);
            assert!(now.len() >= 10, "{view}: only {} cells", now.len());
            seen.extend(now.iter().map(|cell| {
                let column = cell.parent().map(|parent| {
                    let mut index = 0;
                    let mut before = parent.prev_sibling();
                    while let Some(sibling) = before {
                        index += 1;
                        before = sibling.prev_sibling();
                    }
                    index
                });
                (format!("column {column:?}"), cell.downgrade())
            }));
            let model = harness.window.panel(Side::Left).selection();
            objects.extend(
                (0..model.n_items())
                    .filter_map(|index| model.item(index).and_downcast::<EntryObject>())
                    .map(|object| object.downgrade()),
            );
            drop(now);
            harness.go("empty", 0);
        }
        let mut kept: Vec<&str> = seen
            .iter()
            .filter(|(_, cell)| cell.upgrade().is_some())
            .map(|(column, _)| column.as_str())
            .collect();
        let count = kept.len();
        kept.dedup();
        assert_eq!(
            count,
            0,
            "{view}: cells of {} seen are still there: {kept:?}",
            seen.len()
        );
        let kept = objects.iter().filter(|object| object.upgrade().is_some());
        assert_eq!(
            kept.count(),
            0,
            "{view}: row objects of {} are still there",
            objects.len()
        );
    }
}

/// A closed tab leaves neither its panel nor its rows behind.
#[test]
#[ignore = "requires a display; run in its own process"]
fn closing_a_tab_frees_its_panel() {
    let harness = Harness::new("tablifetime");
    let mut panels = Vec::new();
    for _ in 0..3 {
        harness.window.dispatch(Msg::OpenTab);
        harness.go("full", FILES);
        let mut now = Vec::new();
        cells(&harness.list(), &mut now);
        panels.push((
            harness
                .window
                .panel(Side::Left)
                .active_content()
                .downgrade(),
            now[0].downgrade(),
        ));
        drop(now);
        let tab_id = harness
            .window
            .with_state(|state| state.panel(Side::Left).active_tab().id);
        harness.window.dispatch(Msg::CloseTab {
            side: Side::Left,
            tab_id,
        });
        pump(Duration::from_millis(500));
    }
    for (index, (panel, cell)) in panels.iter().enumerate() {
        assert!(cell.upgrade().is_none(), "a cell of tab {index} is left");
        assert!(
            panel.upgrade().is_none(),
            "the panel of tab {index} is left"
        );
    }
}
