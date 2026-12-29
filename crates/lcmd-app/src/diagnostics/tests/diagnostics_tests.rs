//! GUI tests of the diagnostic log and of the option to turn off the system
//! input method. Ignored: each must run in its own process (GTK starts once).

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location};
use libadwaita as adw;
use libadwaita::prelude::*;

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

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_log_holds_commands_and_dialogs_without_paths() {
    crate::diagnostics::install_hooks();
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.diagnosticslog")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-diagnostics-{}", std::process::id()));
    let (left, right, config_dir) = (
        directory.join("left"),
        directory.join("right"),
        directory.join("config"),
    );
    for dir in [&left, &right, &config_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(left.join("secret-name.txt"), "x").unwrap();

    // The setting is on in the configuration, as the user would have it.
    let mut store = ConfigStore::open(Some(&config_dir)).unwrap();
    store.set("general.diagnostic_log", true).unwrap();
    store.save().unwrap();
    let store = ConfigStore::open(Some(&config_dir)).unwrap();
    assert!(store.config().general.diagnostic_log);
    lcmd_core::diagnostics::init(&glib::home_dir().to_string_lossy());
    crate::diagnostics::configure(
        Some(&config_dir),
        store.config().general.diagnostic_log,
        false,
    );
    assert!(lcmd_core::diagnostics::log_active());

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
    wait("window mapped", &|| window.is_mapped());
    pump(Duration::from_millis(300));

    // A command that opens a dialog, and the dialog closing again. F1 does
    // when the browser cannot be started (a fake launcher).
    crate::window::help::seam::set_failing(true);
    gtk::prelude::WidgetExt::activate_action(&window, "win.help", None).unwrap();
    wait("a dialog", &|| {
        adw::prelude::AdwApplicationWindowExt::visible_dialog(&window).is_some()
    });
    adw::prelude::AdwApplicationWindowExt::visible_dialog(&window)
        .unwrap()
        .force_close();
    wait("the dialog gone", &|| {
        adw::prelude::AdwApplicationWindowExt::visible_dialog(&window).is_none()
    });
    pump(Duration::from_millis(300));
    // A library warning arrives with the home folder hidden.
    glib::g_warning!(
        "lcmd-test",
        "could not read {}/private/file",
        glib::home_dir().display()
    );

    let log_dir = lcmd_core::diagnostics::log_dir().unwrap();
    assert_eq!(log_dir, config_dir.join("logs"));
    let files = lcmd_core::diagnostics::log_files(&log_dir);
    assert_eq!(files.len(), 1, "{files:?}");
    let text = std::fs::read_to_string(&files[0]).unwrap();
    eprintln!("{text}");
    let version = format!("lcmd {}", lcmd_core::VERSION);
    for expected in [
        "==== lcmd diagnostic log",
        version.as_str(),
        "input method: module ",
        "[window] opened ",
        "[command] help",
        "[dialog] opened ",
        "[dialog] closed ",
        "[library] lcmd-test warning: could not read ~/private/file",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    // Neither the temporary folders of the test nor the file names show.
    let temp = std::env::temp_dir().to_string_lossy().into_owned();
    assert!(!text.contains(&temp), "the log names {temp}:\n{text}");
    assert!(
        !text.contains("secret-name"),
        "the log names a file:\n{text}"
    );
    // Each line is complete: the log was flushed while the program runs.
    assert!(text.ends_with('\n'));

    // Turning the setting off closes the log; the file stays.
    crate::diagnostics::apply_setting(false);
    assert!(!lcmd_core::diagnostics::log_active());
    assert!(crate::diagnostics::folder_available());
    assert!(files[0].exists());
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn no_native_input_selects_the_simple_input_method() {
    adw::init().unwrap();
    crate::window::input_method::configure(true, true);
    let settings = gtk::Settings::default().unwrap();
    assert_eq!(
        settings.gtk_im_module().as_deref(),
        Some(crate::window::input_method::SIMPLE_MODULE)
    );
    assert_eq!(
        crate::window::input_method::active_module(),
        crate::window::input_method::SIMPLE_MODULE
    );
    assert_eq!(
        crate::window::input_method::describe(),
        "off (--no-native-input)"
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_system_input_method_stays_when_native_input_is_on() {
    adw::init().unwrap();
    crate::window::input_method::configure(true, false);
    let settings = gtk::Settings::default().unwrap();
    assert_ne!(
        settings.gtk_im_module().as_deref(),
        Some(crate::window::input_method::SIMPLE_MODULE)
    );
    assert_eq!(crate::window::input_method::describe(), "on");
    // On Windows a text widget then gets GTK's `ime` context.
    #[cfg(windows)]
    assert_eq!(crate::window::input_method::active_module(), "ime");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_setting_turns_native_input_off_on_windows_only() {
    adw::init().unwrap();
    // `general.native_input = false` from the configuration file.
    crate::window::input_method::configure(false, false);
    let off = crate::window::input_method::describe() != "on";
    assert_eq!(off, cfg!(windows));
    assert_eq!(
        gtk::Settings::default().unwrap().gtk_im_module().as_deref()
            == Some(crate::window::input_method::SIMPLE_MODULE),
        cfg!(windows)
    );
}

/// Saves a screenshot of the window into `LCMD_SHOT_DIR` (nothing when unset).
fn screenshot(window: &LcmdWindow, name: &str) {
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") else {
        return;
    };
    pump(Duration::from_millis(600));
    crate::devtools::window_texture(window)
        .expect("window texture")
        .save_to_png(std::path::Path::new(&dir).join(format!("{name}.png")))
        .expect("PNG");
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
#[ignore = "requires a graphical display; run in its own process"]
fn the_preferences_switch_starts_and_stops_the_log() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.diagnosticsswitch")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-diagswitch-{}", std::process::id()));
    let (files, config_dir) = (directory.join("files"), directory.join("config"));
    for dir in [&files, &config_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let store = ConfigStore::open(Some(&config_dir)).unwrap();
    assert!(!store.config().general.diagnostic_log, "off by default");
    lcmd_core::diagnostics::init(&glib::home_dir().to_string_lossy());
    crate::diagnostics::configure(Some(&config_dir), false, false);
    assert!(!lcmd_core::diagnostics::log_active());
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
    wait("window mapped", &|| window.is_mapped());
    // Nothing to open yet: the Help menu item is insensitive (unless Windows
    // has collected crash dumps of this user's lcmd before).
    let open_folder = window
        .lookup_action("open-diagnostics-folder")
        .and_then(|action| action.downcast::<gio::SimpleAction>().ok())
        .expect("the open-diagnostics-folder action");
    let dumps = lcmd_core::diagnostics::crash_dump_dir().is_some_and(|dir| dir.is_dir());
    assert_eq!(open_folder.is_enabled(), dumps);

    let (close, root) = crate::settings::test_open_general(&window);
    pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::SwitchRow>())
        .find(|row| row.title() == "Keep a diagnostic log")
        .expect("the setting row")
        .clone();
    assert!(!row.is_active());
    // The group is the last one of the page: show it, in both colour schemes.
    if let Some(scrolled) = root.downcast_ref::<gtk::ScrolledWindow>()
        && let Some(content) = scrolled.child()
        && let Some(point) = row.compute_point(&content, &gtk::graphene::Point::new(0.0, 0.0))
    {
        scrolled
            .vadjustment()
            .set_value(f64::from(point.y()) - 250.0);
    }
    window.set_default_size(1100, 800);
    screenshot(&window, "diagnostics-preferences-light");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    screenshot(&window, "diagnostics-preferences-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    let subtitle = row.subtitle().unwrap_or_default();
    assert!(
        subtitle.contains("never contain file names"),
        "the privacy statement: {subtitle}"
    );
    // The row sits in a group of its own.
    let group = row
        .ancestor(adw::PreferencesGroup::static_type())
        .and_downcast::<adw::PreferencesGroup>()
        .expect("its group");
    assert_eq!(group.title(), "Diagnostics");

    row.set_active(true);
    pump(Duration::from_millis(300));
    assert!(lcmd_core::diagnostics::log_active());
    assert!(window.config_snapshot().general.diagnostic_log);
    assert!(open_folder.is_enabled());
    let log_dir = config_dir.join("logs");
    let files = lcmd_core::diagnostics::log_files(&log_dir);
    assert_eq!(files.len(), 1, "{files:?}");
    let saved = crate::tests::test_input::config_files_text(&config_dir);
    assert!(saved.contains("diagnostic_log = true"), "{saved}");

    row.set_active(false);
    pump(Duration::from_millis(300));
    assert!(!lcmd_core::diagnostics::log_active());
    let text = std::fs::read_to_string(&files[0]).unwrap();
    assert!(text.contains("diagnostic log turned off"), "{text}");
    // The folder holds a file, so the command stays available.
    assert!(open_folder.is_enabled());
    close();
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}
