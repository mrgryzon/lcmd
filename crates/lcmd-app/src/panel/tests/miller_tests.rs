//! GUI tests of the Miller columns view mode.
//! Ignored: each must run in its own process on an isolated X11 display.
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

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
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
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("work").join("left");
        let right = root.join("work").join("right");
        std::fs::create_dir_all(left.join("aaa").join("sub")).unwrap();
        std::fs::create_dir_all(left.join("bbb")).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("aaa").join("inner.txt"), "x").unwrap();
        std::fs::write(left.join("zzz.txt"), "hello").unwrap();
        std::fs::write(left.join("yyy.txt"), "hello").unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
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
        window.set_default_size(1200, 800);
        window.present();
        let harness = Self {
            window,
            root,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("listings", &|| {
            harness.window.panel(Side::Left).entries().len() >= 4
        });
        harness
    }

    fn left(&self) -> PathBuf {
        self.root.join("work").join("left")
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

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn select(&self, path: &std::path::Path) {
        let location = Location::local(path);
        self.wait("entry to select", &|| {
            self.window.panel(Side::Left).select_location(&location)
        });
        Self::pump(Duration::from_millis(400));
    }

    fn miller(&self) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, "miller", None);
        self.wait("Miller mode", &|| self.window.panel(Side::Left).is_miller());
    }

    fn cursor_name(&self) -> Option<String> {
        self.window
            .panel(Side::Left)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn miller_view_shows_parent_and_preview() {
    let h = Harness::new("millerpreview");
    h.miller();
    let panel = h.window.panel(Side::Left);
    h.wait("parent column", &|| {
        panel.miller_parent_highlight().as_deref() == Some("left")
    });
    assert_eq!(panel.miller_parent_names(), ["left", "right"]);

    h.select(&h.left().join("aaa"));
    h.wait("folder preview", &|| {
        panel.miller_preview()
            == (
                "list".to_owned(),
                vec!["sub".to_owned(), "inner.txt".to_owned()],
            )
    });
    h.select(&h.left().join("zzz.txt"));
    h.wait("file details", &|| {
        let (page, texts) = panel.miller_preview();
        page == "details" && texts[0] == "zzz.txt" && texts[1].contains('5')
    });
    h.select(&h.left().join("bbb"));
    h.wait("empty folder", &|| {
        panel.miller_preview() == ("empty".to_owned(), vec!["Empty folder".to_owned()])
    });
    assert_eq!(
        h.window.tab_settings(Side::Left).1,
        "miller",
        "the mode is stored per tab"
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn miller_keys_go_up_and_into_folders() {
    let h = Harness::new("millerkeys");
    h.miller();
    h.window.panel(Side::Left).focus_list();
    h.select(&h.left().join("aaa"));
    h.press(&["Right"]);
    h.wait("entered aaa", &|| {
        h.window.location(Side::Left) == Location::local(h.left().join("aaa"))
    });
    let panel = h.window.panel(Side::Left);
    h.wait("parent shows left", &|| {
        panel.miller_parent_highlight().as_deref() == Some("aaa")
    });
    assert_eq!(
        panel.miller_parent_names(),
        ["aaa", "bbb", "yyy.txt", "zzz.txt"]
    );
    h.press(&["Left"]);
    h.wait("back in left", &|| {
        h.window.location(Side::Left) == Location::local(h.left())
    });
    h.wait("cursor on aaa", &|| {
        h.cursor_name().as_deref() == Some("aaa")
    });
    h.press(&["Down"]);
    h.wait("cursor on bbb", &|| {
        h.cursor_name().as_deref() == Some("bbb")
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn miller_marks_copy_and_switching_back() {
    let h = Harness::new("millercopy");
    h.miller();
    h.select(&h.left().join("yyy.txt"));
    h.window.dispatch(Msg::ToggleMark);
    h.wait("one mark", &|| {
        h.window
            .state_snapshot()
            .panel(Side::Left)
            .active_tab()
            .marks
            .len()
            == 1
    });
    gio::prelude::ActionGroupExt::activate_action(&h.window, "copy", None);
    h.wait("copy dialog", &|| h.window.operations().test_has_form());
    h.window.operations().test_submit_copy();
    let right = h.root.join("work").join("right");
    h.wait("copied", &|| right.join("yyy.txt").exists());

    gio::prelude::ActionGroupExt::activate_action(&h.window, "full", None);
    h.wait("Full mode", &|| !h.window.panel(Side::Left).is_miller());
    assert_eq!(h.window.tab_settings(Side::Left).1, "full");
    assert!(h.window.panel(Side::Left).view().is_mapped());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn miller_view_works_inside_an_archive() {
    let h = Harness::new("millerarchive");
    let zip = h.root.join("work").join("fixture.zip");
    crate::tests::test_input::write_zip(&zip, &[("docs/a.txt", "a"), ("readme.txt", "r")]);
    h.miller();
    h.window.dispatch(Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(&zip)),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    }));
    let panel = h.window.panel(Side::Left);
    h.wait("archive listing", &|| panel.entries().len() >= 2);
    h.wait("archive in the parent column", &|| {
        panel.miller_parent_highlight().as_deref() == Some("fixture.zip")
    });
    h.select_in_archive(&zip, "docs");
    h.wait("archive folder preview", &|| {
        panel.miller_preview() == ("list".to_owned(), vec!["a.txt".to_owned()])
    });
}

impl Harness {
    fn select_in_archive(&self, zip: &std::path::Path, inner: &str) {
        let location = Location::Archive {
            container: Box::new(Location::local(zip)),
            inner: lcmd_core::location::ArchivePath(PathBuf::from(inner)),
        };
        self.wait("archive entry", &|| {
            self.window.panel(Side::Left).select_location(&location)
        });
        Self::pump(Duration::from_millis(400));
    }
}

/// The natural widths of the file icons (`lcmd-file-icon`) below `root`.
fn file_icon_sizes(root: &gtk::Widget) -> Vec<i32> {
    let mut sizes = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(widget) = stack.pop() {
        if widget.has_css_class("lcmd-file-icon") && widget.is_mapped() {
            sizes.push(widget.measure(gtk::Orientation::Horizontal, -1).0);
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            stack.push(next.clone());
            child = next.next_sibling();
        }
    }
    sizes
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn icon_size_setting_resizes_icons_in_brief_and_miller_views() {
    let h = Harness::new("iconsizeviews");
    for (action, miller) in [("brief", false), ("miller", true)] {
        gio::prelude::ActionGroupExt::activate_action(&h.window, action, None);
        h.wait(action, &|| h.window.panel(Side::Left).is_miller() == miller);
        for size in [40_u32, 16] {
            h.window
                .save_config_setting("appearance.icon_size", &size)
                .unwrap();
            let panel: gtk::Widget = h.window.panel(Side::Left).clone().upcast();
            // Lets the new style provider reach the icons before measuring.
            Harness::pump(Duration::from_millis(500));
            h.wait(&format!("{action} icons at {size}"), &|| {
                let sizes = file_icon_sizes(&panel);
                !sizes.is_empty() && sizes.iter().all(|s| *s == i32::try_from(size).unwrap())
            });
        }
    }
}
