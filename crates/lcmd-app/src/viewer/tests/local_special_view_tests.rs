//! GUI test: F3 and Quick View on a local FIFO (and a link to it) explain why
//! nothing opens, and never open the pipe (that would block).
//! Ignored: each runs in its own process on an isolated X11 display.
#![cfg(unix)]
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita::prelude::AdwApplicationWindowExt;

use crate::window::{LcmdWindow, WindowOptions};

const MESSAGE: &str = "pipe is a pipe (FIFO) and cannot be opened or viewed.";
const LINK_MESSAGE: &str = "link-to-pipe is a pipe (FIFO) and cannot be opened or viewed.";

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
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
        let _ = std::fs::remove_dir_all(&directory);
        let left = directory.join("left");
        let right = directory.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let fifo = left.join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        std::os::unix::fs::symlink(&fifo, left.join("link-to-pipe")).unwrap();
        std::fs::write(left.join("plain.txt"), "hello").unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: false,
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
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        harness.wait("listing", &|| {
            harness
                .window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == "link-to-pipe")
        });
        harness.window.panel(Side::Left).view().grab_focus();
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
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn toasts(&self) -> Vec<String> {
        fn collect(widget: &gtk::Widget, inside: bool, found: &mut Vec<String>) {
            let inside = inside || widget.css_name() == "toast";
            if inside && let Some(label) = widget.downcast_ref::<gtk::Label>() {
                found.push(label.text().to_string());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                collect(&current, inside, found);
                child = current.next_sibling();
            }
        }
        let mut found = Vec::new();
        collect(self.window.upcast_ref(), false, &mut found);
        found
    }

    fn row(&self, name: &str) -> (u32, crate::panel::EntryObject) {
        let selection = self.window.panel(Side::Left).selection();
        (0..selection.n_items())
            .filter_map(|index| {
                selection
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .map(|row| (index, row))
            })
            .find(|(_, row)| row.name() == name)
            .unwrap_or_else(|| panic!("no row {name}"))
    }

    fn select(&self, name: &str) {
        let (index, _) = self.row(name);
        let panel = self.window.panel(Side::Left);
        panel.selection().set_selected(index);
        panel.focus_cursor_row();
    }

    fn wait_toast_with(&self, message: &str) {
        self.wait("the notice", &|| self.toasts().iter().any(|t| t == message));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn label_texts(widget: &gtk::Widget, found: &mut Vec<String>) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        found.push(label.text().to_string());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        label_texts(&current, found);
        child = current.next_sibling();
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn f3_on_a_local_fifo_explains_instead_of_doing_nothing() {
    let h = Harness::new("localfifoview");
    let start = Instant::now();
    for (name, message) in [("pipe", MESSAGE), ("link-to-pipe", LINK_MESSAGE)] {
        h.select(name);
        crate::viewer::viewer_integration::open_viewer(&h.window);
        h.wait_toast_with(message);
    }
    // No viewer, no dialog, and nothing blocked on the pipe.
    assert!(!crate::viewer::viewer_integration::inline_viewer_active(
        &h.window
    ));
    assert!(h.window.visible_dialog().is_none());
    assert!(start.elapsed() < Duration::from_secs(8));
    // Enter explains it too, instead of handing the pipe to an application.
    h.select("pipe");
    h.window.activate_selected();
    h.wait_toast_with(MESSAGE);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_view_on_a_local_fifo_shows_the_message() {
    let h = Harness::new("localfifoquick");
    h.select("pipe");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    h.wait("the message in the Quick View", &|| {
        let mut labels = Vec::new();
        label_texts(h.window.upcast_ref(), &mut labels);
        labels.iter().any(|text| text == MESSAGE)
    });
}
