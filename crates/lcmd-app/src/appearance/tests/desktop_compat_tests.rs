//! GUI smoke test of desktop-environment independence: an icon theme that is
//! not Adwaita (as on KDE), no settings portal, the dark theme, and no `GLib`
//! warnings. Ignored: GTK can be initialised once per process. Run it once per
//! desktop, e.g. `XDG_CURRENT_DESKTOP=KDE` and `XDG_CURRENT_DESKTOP=GNOME`:
//! `tools/test-in-container.sh --ignored --filter desktop_compat`.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    collections::BTreeSet,
    path::Path,
    rc::Rc,
    sync::Mutex,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};

use crate::window::{LcmdWindow, WindowOptions};

static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Every `…-symbolic` icon name written in the sources and UI definitions.
fn referenced_icons() -> BTreeSet<String> {
    fn walk(directory: &Path, found: &mut BTreeSet<String>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, found);
                continue;
            }
            let extension = path.extension().and_then(|e| e.to_str());
            if !matches!(extension, Some("rs" | "blp")) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for part in text.split('"') {
                if part.ends_with("-symbolic")
                    && !part.starts_with('-')
                    && part
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                {
                    found.insert(part.to_owned());
                }
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = BTreeSet::new();
    walk(&root.join("src"), &mut found);
    walk(&root.join("ui"), &mut found);
    for command in lcmd_app::command_surfaces::COMMANDS {
        found.insert(command.icon.to_owned());
    }
    // Kept for libadwaita's own entry rows (`appearance/kept_icons.rs`), which
    // brings it. Older versions (1.7) have and use document-edit-symbolic.
    found.remove("adw-entry-edit-symbolic");
    found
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

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn desktop_compat_icons_theme_and_logs() {
    glib::log_set_default_handler(|domain, level, message| {
        // GVfs says so when the machine has no UDisks2 (a container, a minimal
        // VM); that is about the machine, not lcmd.
        let monitor_missing = domain == Some("GVFS-RemoteVolumeMonitor")
            && message.contains("remote volume monitor with dbus name")
            && message.ends_with("is not supported");
        if !monitor_missing
            && matches!(
                level,
                glib::LogLevel::Warning | glib::LogLevel::Critical | glib::LogLevel::Error
            )
        {
            LOG.lock()
                .unwrap()
                .push(format!("{}: {message}", domain.unwrap_or("-")));
        }
    });
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    eprintln!("XDG_CURRENT_DESKTOP={desktop:?}");

    // A theme without the GNOME icons, as a desktop with its own icon theme.
    let settings = gtk::Settings::default().unwrap();
    settings.set_gtk_icon_theme_name(Some("hicolor"));

    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.desktopcompat")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-desktopcompat-{}", std::process::id()));
    let left = directory.join("left");
    let right = directory.join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join("a.txt"), "x").unwrap();
    std::fs::create_dir_all(directory.join("config")).unwrap();
    std::fs::write(
        directory.join("config/lcmd.toml"),
        "[appearance]\ntheme = \"dark\"\n",
    )
    .unwrap();
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    assert_eq!(config.appearance.theme, "dark");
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
    let deadline = Instant::now() + PATIENCE;
    let listed = || !window.panel(Side::Left).entries().is_empty();
    while !(window.is_mapped() && listed()) && Instant::now() < deadline {
        pump(Duration::from_millis(50));
    }
    assert!(window.is_mapped(), "window did not start");
    assert!(listed(), "the folder was not listed");
    pump(Duration::from_millis(500));

    assert!(
        libadwaita::StyleManager::default().is_dark(),
        "appearance.theme = dark did not give the dark style"
    );

    let theme = gtk::IconTheme::for_display(&gtk::prelude::WidgetExt::display(&window));
    assert_eq!(theme.theme_name().as_str(), "hicolor");
    let missing: Vec<_> = referenced_icons()
        .into_iter()
        .filter(|name| !theme.has_icon(name))
        .collect();
    assert!(
        missing.is_empty(),
        "icons unavailable without the Adwaita theme: {missing:?}"
    );
    // Every toolbar command button resolves to a real icon.
    for command in lcmd_app::command_surfaces::COMMANDS {
        let paintable = theme.lookup_icon(
            command.icon,
            &[],
            16,
            1,
            gtk::TextDirection::Ltr,
            gtk::IconLookupFlags::empty(),
        );
        assert!(
            paintable
                .icon_name()
                .is_some_and(|name| name.to_string_lossy() != "image-missing"),
            "{} resolves to image-missing",
            command.icon
        );
    }

    let log = LOG.lock().unwrap().clone();
    assert!(log.is_empty(), "GLib warnings during startup: {log:#?}");
    let _ = std::fs::remove_dir_all(&directory);
}
