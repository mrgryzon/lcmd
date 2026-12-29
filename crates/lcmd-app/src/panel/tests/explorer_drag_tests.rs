//! GUI tests of what a drag offers Windows Explorer. Ignored: each must run
//! in its own process on an interactive desktop. A real drop needs the mouse
//! and Explorer, and is checked by hand.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

const SHELL_ID_LIST: &str = "application/x.windows.Shell IDList Array";
const NAME: &str = "Zoë Müller 😀.txt";

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    left: PathBuf,
    right: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// `left` holds [`NAME`] and `test.zip`, `right` is empty.
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (left, right) = (root.join("left"), root.join("right"));
        for folder in [&left, &right, &root.join("config")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(left.join(NAME), "local").unwrap();
        crate::tests::test_input::write_zip(&left.join("test.zip"), &[("guide.txt", "guide")]);
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            root,
            left,
            right,
            _app: app,
        };
        harness.listed(Side::Left, NAME);
        harness
    }

    fn pump(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; toasts {:?}",
                self.toasts()
            );
            Self::pump(Duration::from_millis(10));
        }
    }

    fn listed(&self, side: Side, name: &str) {
        self.wait(name, &|| {
            self.window.panel_fs_info(side).is_some()
                && self
                    .window
                    .panel(side)
                    .entries()
                    .iter()
                    .any(|entry| entry.name == name)
        });
    }

    /// Puts the cursor on `name` of the panel of `side`.
    fn cursor(&self, side: Side, name: &str) {
        self.listed(side, name);
        self.window.dispatch(Msg::SwitchActiveTo(side));
        let entry = self
            .window
            .panel(side)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.location.clone())
            .unwrap();
        self.window.panel(side).select_location(&entry);
        self.window.panel(side).focus_list();
        Self::pump(Duration::from_millis(200));
    }

    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
        Self::pump(Duration::from_millis(300));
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
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// What a drag of the cursor entry of the left panel carries.
fn dragged(h: &Harness) -> gtk::gdk::ContentProvider {
    h.window
        .interactions()
        .test_drag_content(Side::Left)
        .expect("something to drag")
}

/// What Explorer gets when it asks for the item ID lists.
fn asked(content: &gtk::gdk::ContentProvider) -> Result<Vec<u8>, glib::Error> {
    let stream = gio::MemoryOutputStream::new_resizable();
    glib::MainContext::default().block_on(content.write_mime_type_future(
        SHELL_ID_LIST,
        &stream,
        glib::Priority::DEFAULT,
    ))?;
    stream.close(None::<&gio::Cancellable>)?;
    Ok(stream.steal_as_bytes().to_vec())
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_drag_offers_explorer_local_files_only() {
    let h = Harness::new("windrag");
    h.cursor(Side::Left, NAME);
    let content = dragged(&h);
    assert!(content.formats().contain_mime_type(SHELL_ID_LIST));
    assert!(
        content
            .formats()
            .contains_type(gtk::gdk::FileList::static_type())
    );
    let bytes = asked(&content).unwrap();
    assert_eq!(bytes[..4], [1, 0, 0, 0]);
    // Asked again, as Explorer does during one drag.
    assert_eq!(asked(&content).unwrap(), bytes);

    // Marked files are all offered.
    h.activate("mark-all");
    let bytes = asked(&dragged(&h)).unwrap();
    assert_eq!(bytes[..4], [2, 0, 0, 0]);

    // A file that is gone: Explorer gets nothing, and lcmd says why, once.
    let content = dragged(&h);
    std::fs::remove_file(h.left.join(NAME)).unwrap();
    assert!(asked(&content).is_err());
    assert!(asked(&content).is_err());
    h.wait("refusal", &|| {
        h.toasts()
            .iter()
            .filter(|toast| toast.starts_with("Nothing was handed over"))
            .count()
            == 1
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_drag_of_archive_members_offers_explorer_nothing() {
    let h = Harness::new("windragzip");
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.cursor(Side::Left, "test.zip");
    h.activate("enter-archive");
    h.cursor(Side::Left, "guide.txt");
    let content = dragged(&h);
    assert!(!content.formats().contain_mime_type(SHELL_ID_LIST));
    assert!(!content.formats().contain_mime_type("text/uri-list"));
}
