use super::*;
use crate::tests::patience::PATIENCE;
use std::time::Instant;

fn wait_until(predicate: impl Fn() -> bool, what: &str) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !predicate() && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

fn settle() {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn first_entry_row(root: &gtk::Widget) -> Option<gtk::Widget> {
    let mut child = root.first_child();
    while let Some(widget) = child {
        if widget.has_css_class("entry-row") && widget.is_mapped() {
            return Some(widget);
        }
        if let Some(found) = first_entry_row(&widget) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

#[allow(clippy::cast_possible_truncation)]
fn top_of(widget: &gtk::Widget, panel: &PanelView) -> i32 {
    widget
        .compute_point(panel, &gtk::graphene::Point::new(0.0, 0.0))
        .expect("widget inside the panel")
        .y()
        .round() as i32
}

/// Heights of a Full-view list row, the panel toolbar, the status bar and the
/// header bar. The panel toolbar and status bar include their margins.
fn measure(window: &LcmdWindow) -> [i32; 4] {
    let panel = window.panel(Side::Left);
    let entry_row = first_entry_row(panel.view().upcast_ref()).expect("a mapped list row");
    let mut list_row = entry_row.parent();
    while let Some(widget) = list_row
        .as_ref()
        .filter(|widget| widget.css_name() != "row")
    {
        list_row = widget.parent();
    }
    let list_row = list_row.expect("list row widget");
    let header = window
        .imp()
        .main_menu_button
        .ancestor(adw::HeaderBar::static_type())
        .expect("header bar");
    // Everything above the tab bar / list, and everything from the status line down.
    [
        list_row.height(),
        top_of(panel.tab_bar().upcast_ref(), panel),
        panel.height() - top_of(panel.status_bar().upcast_ref(), panel),
        header.height(),
    ]
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn compact_layout_density_shrinks_spacing_live_and_regular_is_restored() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.densitytest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir()
        .unwrap()
        .join(format!("target/layout-density-test-{}", std::process::id()));
    let listing = directory.join("listing");
    std::fs::create_dir_all(&listing).unwrap();
    for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
        std::fs::write(listing.join(name), name).unwrap();
    }
    let store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    let config = store.config().clone();
    assert!(!is_compact_layout(&config), "Regular is the default");
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&listing), Location::local(&listing)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    wait_until(|| !window.is_loading(), "directory listings");
    wait_until(
        || first_entry_row(window.panel(Side::Left).view().upcast_ref()).is_some(),
        "mapped list rows",
    );
    settle();
    assert!(!window.has_css_class(COMPACT_LAYOUT_CLASS));
    let regular = measure(&window);

    window
        .save_config_setting("appearance.layout_density", &"compact")
        .unwrap();
    assert!(window.has_css_class(COMPACT_LAYOUT_CLASS));
    settle();
    let compact = measure(&window);
    eprintln!("regular {regular:?}, compact {compact:?}");
    for (index, what) in ["list row", "panel toolbar", "status bar", "header bar"]
        .iter()
        .enumerate()
    {
        assert!(
            compact[index] < regular[index],
            "{what} should shrink: regular {regular:?}, compact {compact:?}"
        );
    }
    // Still usable: rows fit the 24 px file icons and text, buttons stay clickable.
    assert!(compact[0] >= 24, "compact rows are too short: {compact:?}");
    assert!(
        compact[1] >= 28,
        "compact panel toolbar is too short: {compact:?}"
    );

    window
        .save_config_setting("appearance.layout_density", &"regular")
        .unwrap();
    assert!(!window.has_css_class(COMPACT_LAYOUT_CLASS));
    settle();
    assert_eq!(measure(&window), regular);
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

/// The buttons of the function-key bar, left to right.
fn function_keys(window: &LcmdWindow) -> Vec<gtk::Widget> {
    let bar = window.function_key_bar().expect("function-key bar");
    std::iter::successors(bar.first_child(), gtk::Widget::next_sibling).collect()
}

/// As on a screen of 1920x1200 at 200 %, with a font wider than GNOME's.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn function_key_bar_fits_a_narrow_window() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    // In both test images.
    gtk::Settings::default()
        .unwrap()
        .set_gtk_font_name(Some("DejaVu Sans 10"));
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.narrowkeystest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-narrow-keys-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&directory), Location::local(&directory)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    let width = 880;
    window.set_default_size(width, 600);
    window.present();
    wait_until(|| !window.is_loading(), "directory listings");
    settle();
    let width = window.width();
    assert!(width <= 880, "{width}");
    let keys = function_keys(&window);
    assert_eq!(keys.len(), 9);
    #[allow(clippy::cast_precision_loss)]
    for key in &keys {
        let bounds = key.compute_bounds(&window).unwrap();
        assert!(
            bounds.x() >= 0.0 && bounds.x() + bounds.width() <= width as f32,
            "{bounds:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&directory);
}
