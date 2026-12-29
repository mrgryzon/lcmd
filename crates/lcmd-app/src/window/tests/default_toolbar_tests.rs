//! GUI test of the toolbar a new user gets. Ignored: it must run in its own
//! process on an isolated X11 display. With `LCMD_SHOT_DIR` set it saves
//! light and dark screenshots, wide and narrow.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use adw::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location};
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

/// The toolbar button with the tooltip `title`.
fn button(window: &LcmdWindow, title: &str) -> gtk::Button {
    fn find(widget: &gtk::Widget, title: &str) -> Option<gtk::Button> {
        if let Some(button) = widget.downcast_ref::<gtk::Button>()
            && button.tooltip_text().as_deref() == Some(title)
        {
            return Some(button.clone());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(found) = find(&current, title) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }
    find(window.toolbar_slot().upcast_ref(), title)
        .unwrap_or_else(|| panic!("no toolbar button {title}"))
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_default_toolbar_has_the_filter_and_the_search() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.defaulttoolbar")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root = std::env::temp_dir().join(format!("lcmd-defaulttoolbar-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), "x").unwrap();
    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&root), Location::local(&root)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    wait("the window", &|| window.is_mapped());
    pump(Duration::from_millis(300));

    let theme = gtk::IconTheme::for_display(&gtk::prelude::WidgetExt::display(&window));
    for (title, icon) in [
        ("Quick filter", "view-filter-symbolic"),
        ("Search files", "system-search-symbolic"),
    ] {
        let button = button(&window, title);
        assert_eq!(button.icon_name().as_deref(), Some(icon), "{title}");
        assert!(theme.has_icon(icon), "{icon}");
        assert!(button.is_mapped() && button.is_focusable(), "{title}");
    }

    let shots = std::env::var_os("LCMD_SHOT_DIR").map(std::path::PathBuf::from);
    let manager = adw::StyleManager::default();
    for (width, height) in [(1100, 700), (360, 640)] {
        crate::tests::test_input::resize_shown_window(&window, width, height);
        pump(Duration::from_millis(900));
        assert!(
            window.width() <= width,
            "the toolbar widens the window: {}",
            window.width()
        );
        let shown = window.toolbar_slot().hadjustment();
        println!(
            "toolbar at {width}: {} of {} px shown",
            shown.page_size(),
            shown.upper()
        );
        if let Some(shots) = &shots {
            for (name, scheme) in [
                ("light", adw::ColorScheme::ForceLight),
                ("dark", adw::ColorScheme::ForceDark),
            ] {
                manager.set_color_scheme(scheme);
                pump(Duration::from_millis(900));
                crate::devtools::window_texture(&window)
                    .expect("window texture")
                    .save_to_png(shots.join(format!("toolbar-{width}-{name}.png")))
                    .unwrap();
            }
            manager.set_color_scheme(adw::ColorScheme::Default);
        }
    }

    // In the narrow window the last button scrolls into view with the focus.
    let search = button(&window, "Search files");
    search.grab_focus();
    let shown = window.toolbar_slot().hadjustment();
    wait("the search button in view", &|| {
        search
            .compute_bounds(window.toolbar_slot())
            .is_some_and(|bounds| {
                bounds.x() >= -1.0
                    && f64::from(bounds.x() + bounds.width()) <= shown.page_size() + 1.0
            })
    });
    search.emit_clicked();
    wait("the search page", &|| {
        crate::window::inline_host::top_id(&window) == Some("search")
    });
    window.destroy();
    std::fs::remove_dir_all(root).unwrap();
}
