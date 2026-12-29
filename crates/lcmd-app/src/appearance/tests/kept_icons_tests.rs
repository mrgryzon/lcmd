//! Tests of the kept icons (a race in GTK's icon cache).
//! The ignored ones must run in their own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};

use super::{INTERFACE, INTERFACE_SIZE, Key};
use crate::window::{LcmdWindow, WindowOptions};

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
        let (left, right) = (directory.join("left"), directory.join("right"));
        for root in [&left, &right] {
            std::fs::create_dir_all(root.join("folder")).unwrap();
            for name in ["a.txt", "b.png", "c.zip", "d.mp3", "e.rs", "f.odt"] {
                std::fs::write(root.join(name), "x").unwrap();
            }
        }
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: store.config().clone(),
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
        Self::wait("the window and both listings", &|| {
            harness.window.is_mapped()
                && [Side::Left, Side::Right]
                    .iter()
                    .all(|side| harness.window.panel(*side).entries().len() >= 7)
        });
        harness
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
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// The names in quotes that end in `-symbolic`.
fn icon_names(text: &str) -> impl Iterator<Item = &str> {
    text.split('"').filter(|part| {
        part.ends_with("-symbolic")
            && part.len() > "-symbolic".len()
            && !part.starts_with('-')
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    })
}

fn collect(folder: &Path, names: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "tests") {
                collect(&path, names);
            }
        } else if path
            .extension()
            .is_some_and(|extension| extension == "rs" || extension == "blp")
        {
            let text = std::fs::read_to_string(&path).unwrap();
            names.extend(icon_names(&text).map(str::to_owned));
        }
    }
}

#[test]
fn every_interface_icon_is_kept() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut names = BTreeSet::new();
    collect(&root.join("src"), &mut names);
    collect(&root.join("ui"), &mut names);
    assert!(names.len() > 50, "{names:?}");
    let missing: Vec<_> = names
        .iter()
        .filter(|name| !super::interface_icons().any(|kept| kept == (name, INTERFACE_SIZE)))
        .collect();
    assert!(missing.is_empty(), "add to INTERFACE: {missing:?}");
}

/// The images below `widget` that show a themed icon: the icon and its size.
fn shown_icons(widget: &gtk::Widget, icons: &mut Vec<(gio::Icon, i32)>) {
    if let Some(image) = widget.downcast_ref::<gtk::Image>()
        && image.is_mapped()
    {
        let size = match image.pixel_size() {
            size if size > 0 => size,
            _ if image.has_css_class("lcmd-file-icon") => 24,
            _ if image.icon_size() == gtk::IconSize::Large => 32,
            _ if image
                .ancestor(libadwaita::StatusPage::static_type())
                .is_some()
                && image.has_css_class("icon") =>
            {
                super::PAGE_SIZES[1]
            }
            _ => INTERFACE_SIZE,
        };
        if let Some(name) = image.icon_name() {
            icons.push((gio::ThemedIcon::new(&name).upcast(), size));
        } else if let Some(icon) = image.gicon() {
            icons.push((icon, size));
        }
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        shown_icons(&widget, icons);
        child = widget.next_sibling();
    }
}

/// The images shown below `root` whose icon is not kept: an icon at a size
/// that `kept_icons` does not know. (`audit_current` of the accessibility tests
/// calls it for every dialog and window they open.)
pub(crate) fn unkept(root: &gtk::Widget) -> Vec<String> {
    let mut icons = Vec::new();
    shown_icons(root, &mut icons);
    icons
        .into_iter()
        .filter(|(icon, size)| icon.is::<gio::ThemedIcon>() && !super::is_kept(icon, *size))
        .map(|(icon, size)| {
            let name = gio::prelude::IconExt::to_string(&icon).unwrap_or_default();
            format!("icon not kept at {size} pixels: {name}")
        })
        .collect()
}

/// Waits until the loader threads are done with `icons`, by drawing those not
/// gone yet. A process that ends while they draw SVG icons crashes on its way
/// out (GTK 4.18: pixman frees what the threads still use).
fn finish_loading(icons: &[glib::WeakRef<gtk::IconPaintable>]) {
    for icon in icons.iter().filter_map(glib::WeakRef::upgrade) {
        icon.snapshot(&gtk::Snapshot::new(), 16.0, 16.0);
    }
}

/// Shows the window and Preferences, closes the latter, then makes GTK's
/// loader threads push icons out of the cache while the icons seen are looked
/// up again, as every style change does. Without the kept icons this crashes
/// ("`object_already_finalized`").
#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn icons_survive_the_loader_threads() {
    libadwaita::init().unwrap();
    let harness = Harness::new("kept-icons");
    let mut icons = Vec::new();
    shown_icons(harness.window.upcast_ref(), &mut icons);
    let (close, _) = crate::settings::test_open_page(&harness.window, "appearance");
    Harness::pump(Duration::from_millis(600));
    shown_icons(harness.window.upcast_ref(), &mut icons);
    close();
    Harness::pump(Duration::from_millis(600));
    let mut seen = BTreeSet::new();
    icons.retain(|(icon, size)| seen.insert((gio::prelude::IconExt::to_string(icon), *size)));
    assert!(icons.len() > 20, "{}", icons.len());

    let theme = gtk::IconTheme::for_display(&gtk::prelude::WidgetExt::display(&harness.window));
    let direction = harness.window.direction();
    let look_up = |icon: &gio::Icon, size| {
        theme.lookup_by_gicon(icon, size, 1, direction, gtk::IconLookupFlags::PRELOAD)
    };
    let names = theme.icon_names();
    // Icons nothing else uses, each at a size of its own, so that every one is
    // loaded in a thread.
    let mut others = (17..128).flat_map(|size| names.iter().map(move |name| (name, size)));
    // The icons seen leave the cache's list of the 100 last used ones in the
    // order they are looked up in; `between` varies when that happens.
    let mut loading = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    for between in (20..100).cycle() {
        if Instant::now() > deadline {
            break;
        }
        for (icon, size) in &icons {
            look_up(icon, *size);
        }
        for (name, size) in others.by_ref().take(between) {
            loading.push(look_up(&gio::ThemedIcon::new(name).upcast(), size).downgrade());
        }
        let context = glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
    }
    finish_loading(&loading);
}

/// The icon GTK finds in its cache for an interface icon, and whether it is the
/// one kept.
fn current(theme: &gtk::IconTheme, name: &str) -> (gtk::IconPaintable, bool) {
    let icon = theme.lookup_by_gicon(
        &gio::ThemedIcon::new(name),
        INTERFACE_SIZE,
        1,
        gtk::Widget::default_direction(),
        gtk::IconLookupFlags::PRELOAD,
    );
    let kept = super::KEPT.with_borrow(|kept| kept.interface.contains(&icon));
    (icon, kept)
}

fn settle() {
    let context = glib::MainContext::default();
    while context.pending() {
        context.iteration(false);
    }
}

/// Whenever GTK has emptied its cache, the icons are kept before anything else
/// can look them up.
#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn icons_are_kept_as_soon_as_the_theme_changes() {
    const NAME: &str = "edit-copy-symbolic";
    libadwaita::init().unwrap();
    let display = gtk::gdk::Display::default().unwrap();
    let theme = gtk::IconTheme::for_display(&display);
    let settings = gtk::Settings::default().unwrap();
    super::install();
    assert!(current(&theme, NAME).1, "at the start");
    let file = gio::ThemedIcon::new("text-x-generic").upcast::<gio::Icon>();
    super::keep(&file, 24);

    // Set by lcmd or the desktop: at once, not when "changed" comes.
    settings.set_gtk_icon_theme_name(Some("hicolor"));
    assert!(current(&theme, NAME).1, "after the name of the theme");
    let folder = std::env::temp_dir().join(format!("lcmd-kept-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    theme.add_search_path(&folder);
    assert!(current(&theme, NAME).1, "after the search path");
    theme.add_resource_path("/io/github/mrgryzon/lcmd/none");
    assert!(current(&theme, NAME).1, "after the resource path");
    // File icons are looked up anew as well.
    let files = super::KEPT.with_borrow(|kept| kept.files[&Key::new(&file, 24)].clone());
    let shown = theme.lookup_by_gicon(
        &file,
        24,
        1,
        gtk::Widget::default_direction(),
        gtk::IconLookupFlags::empty(),
    );
    assert!(files.contains(&shown));
    let (before, _) = current(&theme, NAME);
    settle();
    assert_eq!(current(&theme, NAME).0, before, "nothing left to renew");

    // Found by GTK in the folders, for which it looks every 5 seconds while it
    // looks an icon up; an image that came and went had it first.
    Harness::pump(Duration::from_millis(6100));
    std::fs::create_dir_all(folder.join("hicolor")).unwrap();
    let (between, kept) = current(&theme, NAME);
    assert!(between != before && !kept, "GTK looked at the folders");
    Harness::wait("the icons looked up anew", &|| current(&theme, NAME).1);
    assert_ne!(current(&theme, NAME).0, between, "from an empty cache");
    let _ = std::fs::remove_dir_all(&folder);
}

/// Beyond the limit, file icons nothing shows are let go and finalized on this
/// thread, out of GTK's cache; those in use stay.
#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn unused_file_icons_are_let_go() {
    libadwaita::init().unwrap();
    super::install();
    let icon = gio::ThemedIcon::new("text-x-generic").upcast::<gio::Icon>();
    let icons = |size| super::KEPT.with_borrow(|kept| kept.files[&Key::new(&icon, size)].clone());
    super::keep(&icon, 20);
    super::keep(&icon, 21);
    // Another object that names the same icon is the same icon.
    let count = || super::KEPT.with_borrow(|kept| kept.files.len());
    let before = count();
    super::keep(&gio::ThemedIcon::new("text-x-generic").upcast(), 20);
    assert_eq!(count(), before);
    let used = icons(21);
    let unused: Vec<_> = icons(20).iter().map(ObjectExt::downgrade).collect();
    let mut size = 21;
    while super::KEPT.with_borrow(|kept| kept.files.contains_key(&Key::new(&icon, 20))) {
        size += 1;
        assert!(size < 4000, "nothing let go");
        super::keep(&icon, size);
        // The loader threads have each icon for a moment.
        if size % 50 == 0 {
            Harness::pump(Duration::from_millis(50));
        }
    }
    assert!(
        size > 1000,
        "let go only at the limit, not at {size} pixels"
    );
    assert!(unused.iter().all(|icon| icon.upgrade().is_none()));
    assert_eq!(icons(21), used, "in use");
    let kept: Vec<_> = super::KEPT.with_borrow(|kept| {
        let icons = kept.files.values().flatten();
        icons.map(ObjectExt::downgrade).collect()
    });
    finish_loading(&kept);
}

/// Changes the icon theme again and again, as a skin or the desktop does, while
/// images come and go: icons looked up after a change and let go at once are
/// held by GTK's list of the last used ones only, and the loader threads push
/// them out of it while the kept icons are looked up anew.
#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn icons_survive_changes_of_the_theme() {
    libadwaita::init().unwrap();
    let display = gtk::gdk::Display::default().unwrap();
    let settings = gtk::Settings::default().unwrap();
    super::install();
    Harness::pump(Duration::from_millis(100));
    let theme = gtk::IconTheme::for_display(&display);
    let direction = gtk::Widget::default_direction();
    let names = theme.icon_names();
    let mut others = (17..128)
        .flat_map(|size| names.iter().map(move |name| (name, size)))
        .cycle();
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut changes = 0;
    let mut loading = Vec::new();
    while Instant::now() < deadline {
        settings.set_gtk_icon_theme_name(Some(if changes % 2 == 0 {
            "hicolor"
        } else {
            "Adwaita"
        }));
        changes += 1;
        // Images that change before the main loop runs again.
        for name in INTERFACE {
            let icon = gio::ThemedIcon::new(name);
            let preload = gtk::IconLookupFlags::PRELOAD;
            theme.lookup_by_gicon(&icon, INTERFACE_SIZE, 1, direction, preload);
        }
        for (name, size) in others.by_ref().take(changes % 100) {
            let preload = gtk::IconLookupFlags::PRELOAD;
            let icon = theme.lookup_icon(name, &[], size, 1, direction, preload);
            loading.push(icon.downgrade());
        }
        while context.pending() {
            context.iteration(false);
        }
    }
    println!("{changes} changes of the theme");
    finish_loading(&loading);
}
