//! GUI test of the sentence in an empty folder. Ignored: it must run in its
//! own process on an isolated X11 display. With `LCMD_SHOT_DIR` set it saves
//! light and dark screenshots.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use adw::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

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

fn wait(what: &str, condition: &dyn Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        pump(Duration::from_millis(20));
    }
}

/// The sentence the panel of `side` shows, if it shows one.
fn sentence(window: &LcmdWindow, side: Side) -> Option<String> {
    fn find(widget: &gtk::Widget) -> Option<String> {
        if widget.widget_name() == "empty-folder-note" {
            return widget
                .is_mapped()
                .then(|| widget.downcast_ref::<gtk::Label>())
                .flatten()
                .map(|label| label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(text) = find(&current) {
                return Some(text);
            }
            child = current.next_sibling();
        }
        None
    }
    find(window.panel(side).upcast_ref())
}

const EMPTY: &str = "This folder is empty";

/// The sentences of this page a screen reader was given.
fn told() -> Vec<String> {
    crate::a11y::take_announcements()
        .into_iter()
        .filter(|said| said.starts_with("This folder"))
        .collect()
}

fn says_empty(window: &LcmdWindow, side: Side) -> bool {
    sentence(window, side).as_deref() == Some("This folder is empty")
}

/// Windows hides files by their attribute, not by their name.
fn hide_by_attribute(path: &std::path::Path) {
    #[cfg(windows)]
    assert!(
        std::process::Command::new("attrib")
            .arg("+h")
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
    #[cfg(not(windows))]
    let _ = path;
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
#[allow(clippy::too_many_lines)]
fn an_empty_folder_says_that_it_is_empty() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.emptyfolder")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root = std::env::temp_dir().join(format!("lcmd-emptyfolder-{}", std::process::id()));
    let empty = root.join("empty");
    let full = root.join("full");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir_all(&full).unwrap();
    std::fs::write(full.join("a.txt"), "x").unwrap();
    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&empty), Location::local(&full)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1100, 700);
    crate::a11y::take_announcements();
    window.present();
    wait("the sentence", &|| says_empty(&window, Side::Left));
    assert!(!says_empty(&window, Side::Right));
    // A screen reader is told, once.
    pump(Duration::from_millis(300));
    assert_eq!(told(), [EMPTY]);
    window.dispatch(Msg::Refresh);
    pump(Duration::from_millis(500));
    assert_eq!(told(), Vec::<String>::new(), "a refresh");
    // Again when the folder is entered again.
    window.dispatch(Msg::Navigate(Location::local(&full)));
    wait("the other folder", &|| !says_empty(&window, Side::Left));
    assert_eq!(told(), Vec::<String>::new());
    window.dispatch(Msg::Navigate(Location::local(&empty)));
    wait("entered again", &|| says_empty(&window, Side::Left));
    assert_eq!(told(), [EMPTY]);
    // Not for the panel without the focus.
    let tab_id = window.with_active_tab(Side::Right, |tab| tab.id);
    window.dispatch(Msg::NavigateTab {
        side: Side::Right,
        tab_id,
        location: Location::local(&empty),
    });
    wait("the other panel", &|| says_empty(&window, Side::Right));
    assert_eq!(told(), Vec::<String>::new(), "the other panel");

    if let Some(shots) = std::env::var_os("LCMD_SHOT_DIR").map(std::path::PathBuf::from) {
        let manager = adw::StyleManager::default();
        for (width, height) in [(1100, 700), (360, 640)] {
            window.set_default_size(width, height);
            for (name, scheme) in [
                ("light", adw::ColorScheme::ForceLight),
                ("dark", adw::ColorScheme::ForceDark),
            ] {
                manager.set_color_scheme(scheme);
                pump(Duration::from_millis(900));
                crate::devtools::window_texture(&window)
                    .expect("window texture")
                    .save_to_png(shots.join(format!("empty-{width}-{name}.png")))
                    .unwrap();
            }
        }
        manager.set_color_scheme(adw::ColorScheme::Default);
        window.set_default_size(1100, 700);
    }

    for view in ["brief", "thumbnails", "miller", "full"] {
        window.dispatch(Msg::SetViewMode(view.into()));
        pump(Duration::from_millis(300));
        assert!(says_empty(&window, Side::Left), "{view}");
    }

    // A file appears, then the folder is left empty again.
    std::fs::write(empty.join("new.txt"), "x").unwrap();
    window.dispatch(Msg::Refresh);
    wait("the file", &|| !says_empty(&window, Side::Left));
    std::fs::remove_file(empty.join("new.txt")).unwrap();
    window.dispatch(Msg::Refresh);
    wait("empty again", &|| says_empty(&window, Side::Left));

    // Only hidden files: said with their number and the key that shows them.
    let hidden = root.join("hidden");
    std::fs::create_dir_all(hidden.join(".folder")).unwrap();
    std::fs::write(hidden.join(".file"), "x").unwrap();
    for name in [".file", ".folder"] {
        hide_by_attribute(&hidden.join(name));
    }
    window.dispatch(Msg::Navigate(Location::local(&hidden)));
    wait("the hidden files", &|| {
        window.panel(Side::Left).entries().len() == 2
    });
    assert_eq!(sentence(&window, Side::Left), None, "they are shown");
    window.dispatch(Msg::ToggleHidden);
    let only = "This folder has only 2 hidden items. Ctrl+H shows them.";
    wait("the number", &|| {
        sentence(&window, Side::Left).as_deref() == Some(only)
    });
    assert_eq!(told(), [only]);
    if let Some(shots) = std::env::var_os("LCMD_SHOT_DIR").map(std::path::PathBuf::from) {
        let manager = adw::StyleManager::default();
        for (width, height) in [(1100, 700), (360, 640)] {
            window.set_default_size(width, height);
            for (name, scheme) in [
                ("light", adw::ColorScheme::ForceLight),
                ("dark", adw::ColorScheme::ForceDark),
            ] {
                manager.set_color_scheme(scheme);
                pump(Duration::from_millis(900));
                crate::devtools::window_texture(&window)
                    .expect("window texture")
                    .save_to_png(shots.join(format!("hidden-only-{width}-{name}.png")))
                    .unwrap();
            }
        }
        manager.set_color_scheme(adw::ColorScheme::Default);
        window.set_default_size(1100, 700);
    }
    // Another key, and none.
    for (keys, expected) in [
        (
            vec!["<Alt>period".to_owned()],
            "This folder has only 2 hidden items. Alt+. shows them.",
        ),
        (Vec::new(), "This folder has only 2 hidden items."),
    ] {
        let bindings = std::collections::BTreeMap::from([("panel.toggle-hidden".to_owned(), keys)]);
        window
            .save_config_setting("keymap.bindings", &bindings)
            .unwrap();
        wait(expected, &|| {
            sentence(&window, Side::Left).as_deref() == Some(expected)
        });
    }
    // One visible file and nothing is said.
    std::fs::write(hidden.join("seen"), "x").unwrap();
    window.dispatch(Msg::Refresh);
    wait("the visible file", &|| {
        sentence(&window, Side::Left).is_none()
    });

    // A folder that cannot be read has its own page.
    window.dispatch(Msg::Navigate(Location::local(root.join("missing"))));
    wait("the error page", &|| !says_empty(&window, Side::Left));
    std::fs::remove_dir_all(root).unwrap();
}
