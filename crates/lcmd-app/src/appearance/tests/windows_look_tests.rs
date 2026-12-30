//! GUI tests of "Follow desktop" on Windows, with an invented registry, so
//! that they run on every system. Ignored: each must run in its own process on
//! an isolated X11 display.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adw::prelude::*;
use lcmd_core::appearance::skin::desktop::Environment;
use lcmd_core::appearance::skin::desktop::windows::{Registry, Values};
use libadwaita as adw;

use super::skins_tests::{Harness, skin_subtitle};
use crate::appearance::skins;

#[derive(Clone, Debug, Default)]
struct Fake(Arc<Mutex<Values>>);

impl Registry for Fake {
    fn values(&self) -> Values {
        self.0.lock().unwrap().clone()
    }
}

impl Fake {
    /// A Windows 11 with the shades `dark_1` (the fill in light mode) and
    /// `light_2` (in dark mode).
    fn set(&self, dark_1: [u8; 3], light_2: [u8; 3]) {
        let mut palette = vec![0; 32];
        for (index, [red, green, blue]) in [(1, light_2), (4, dark_1)] {
            palette[index * 4..index * 4 + 3].copy_from_slice(&[red, green, blue]);
        }
        *self.0.lock().unwrap() = Values {
            palette: Some(palette),
            build: Some(26100),
        };
    }

    fn set_build(&self, build: u32) {
        self.0.lock().unwrap().build = Some(build);
    }

    fn windows() -> Self {
        let fake = Self::default();
        fake.set([0, 0x67, 0xc0], [0x4c, 0xc2, 0xff]);
        skins::use_environment(Environment {
            registry: Some(Arc::new(fake.clone())),
            ..Environment::default()
        });
        fake
    }
}

/// Another window takes the focus and gives it back.
fn leave_and_return(harness: &Harness) {
    let other = adw::Window::new();
    other.set_application(harness.window.application().as_ref());
    other.present();
    harness.wait("the other window is active", &|| other.is_active());
    other.close();
    harness.window.present();
    harness.wait("lcmd is active again", &|| harness.window.is_active());
    Harness::pump(Duration::from_millis(300));
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn follow_windows_and_its_accent() {
    let registry = Fake::windows();
    let harness = Harness::new("windows", &[], "desktop");
    harness.set("appearance.theme", "light");
    harness.wait("the darker shade", &|| {
        harness.color("accent_bg_color") == "#0067c0"
    });
    assert!(skins::messages().is_empty(), "{:?}", skins::messages());
    assert!(skin_subtitle(&harness).starts_with("Follows Windows."));
    harness.set("appearance.theme", "dark");
    harness.wait("the lighter shade", &|| {
        harness.color("accent_bg_color") == "#4cc2ff"
    });
    harness.set("appearance.theme", "light");

    // Noticed when a window of lcmd becomes active again.
    registry.set([0x90, 0x20, 0x60], [0xe0, 0x80, 0xc0]);
    Harness::pump(Duration::from_millis(500));
    assert_eq!(harness.color("accent_bg_color"), "#0067c0");
    leave_and_return(&harness);
    harness.wait("the new accent", &|| {
        harness.color("accent_bg_color") == "#902060"
    });

    // The user's choice wins.
    harness.set("appearance.accent_color", "teal");
    assert_eq!(harness.color("accent_bg_color"), "#2190a4");
    harness.set("appearance.accent_color", "skin");
    assert_eq!(harness.color("accent_bg_color"), "#902060");

    // Nothing is read for another skin.
    harness.set("appearance.skin", "adwaita");
    let plain = harness.color("accent_bg_color");
    assert_ne!(plain, "#902060");
    registry.set([0, 0x67, 0xc0], [0x4c, 0xc2, 0xff]);
    leave_and_return(&harness);
    assert_eq!(harness.color("accent_bg_color"), plain);
    harness.set("appearance.skin", "desktop");
    harness.wait("followed again", &|| {
        harness.color("accent_bg_color") == "#0067c0"
    });
}

/// The file the display's icon theme shows for `name`.
fn shown(harness: &Harness, name: &str, direction: gtk::TextDirection) -> String {
    let theme = gtk::IconTheme::for_display(&gtk::prelude::WidgetExt::display(&harness.window));
    let icon = theme.lookup_icon(name, &[], 16, 1, direction, gtk::IconLookupFlags::empty());
    let file = icon.file().and_then(|file| file.path());
    // Those of the program's resources have no path.
    file.map(|path| path.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

/// Whether the icon comes from the themes written of the Fluent files.
fn fluent(harness: &Harness, name: &str) -> bool {
    shown(harness, name, gtk::TextDirection::Ltr).contains("lcmd-skin-icons-")
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn follow_windows_shows_fluent_icons() {
    let registry = Fake::windows();
    let harness = Harness::new("windows-icons", &[], "desktop");
    harness.wait("the Fluent icons", &|| fluent(&harness, "go-next-symbolic"));
    for name in [
        "edit-copy-symbolic",
        "pan-down-symbolic",
        "window-close-symbolic",
    ] {
        assert!(fluent(&harness, name), "{name}");
    }
    // The mirrored one in right-to-left, not Windows' left-to-right one.
    let mirrored = shown(&harness, "go-next-symbolic", gtk::TextDirection::Rtl);
    assert!(
        mirrored.ends_with("go-next-symbolic-rtl.svg") && mirrored.contains("lcmd-skin-icons-"),
        "{mirrored}"
    );
    // Kept like Adwaita's, against GTK's race (see `kept_icons`), also after
    // the theme changed.
    let kept = |name: &str| {
        crate::appearance::kept_icons::kept_files()
            .iter()
            .map(|file| file.to_string_lossy().replace('\\', "/"))
            .any(|file| file.contains("lcmd-skin-icons-") && file.ends_with(name))
    };
    crate::appearance::kept_icons::install();
    harness.wait("the Fluent icons kept", &|| {
        kept("/go-next-symbolic.svg") && kept("/window-close-symbolic.svg")
    });

    // Recoloured as a symbolic icon.
    let theme = gtk::IconTheme::for_display(&gtk::prelude::WidgetExt::display(&harness.window));
    let icon = theme.lookup_icon(
        "edit-copy-symbolic",
        &[],
        16,
        1,
        gtk::TextDirection::Ltr,
        gtk::IconLookupFlags::empty(),
    );
    assert!(icon.is_symbolic());

    // An interface theme the user chose wins, for the ".." row too.
    harness.set("appearance.interface_icon_theme", "Adwaita");
    harness.wait("Adwaita's", &|| !fluent(&harness, "go-next-symbolic"));
    let files = crate::appearance::theming::file_theme_name();
    assert!(
        !files
            .as_ref()
            .is_some_and(|name| name.starts_with("lcmd-skin-")),
        "{files:?}"
    );
    harness.set("appearance.interface_icon_theme", "skin");
    harness.wait("Fluent again", &|| fluent(&harness, "go-next-symbolic"));

    // Another skin and back.
    harness.set("appearance.skin", "adwaita");
    harness.wait("Adwaita's", &|| !fluent(&harness, "go-next-symbolic"));
    harness.set("appearance.skin", "desktop");
    harness.wait("Fluent again", &|| fluent(&harness, "go-next-symbolic"));

    // Windows 10 keeps Adwaita's.
    registry.set_build(19045);
    leave_and_return(&harness);
    harness.wait("Adwaita's", &|| !fluent(&harness, "go-next-symbolic"));
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn windows_high_contrast_takes_nothing_from_windows() {
    let _registry = Fake::windows();
    let harness = Harness::new("windows-contrast", &[], "desktop");
    assert!(adw::StyleManager::default().is_high_contrast());
    assert_eq!(skins::followed(), None);
    assert_ne!(harness.color("accent_bg_color"), "#0067c0");
    assert!(!skin_subtitle(&harness).starts_with("Follows"));
    assert!(!fluent(&harness, "go-next-symbolic"));
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_start_sets_up_the_icons_once() {
    let _registry = Fake::windows();
    gtk::init().unwrap();
    let settings = gtk::Settings::default().unwrap();
    let names = Rc::new(Cell::new(0));
    settings.connect_gtk_icon_theme_name_notify({
        let names = Rc::clone(&names);
        move |_| names.set(names.get() + 1)
    });
    let harness = Harness::new("windows-once", &[], "desktop");
    harness.wait("the Fluent icons", &|| fluent(&harness, "go-next-symbolic"));
    Harness::pump(Duration::from_millis(500));
    // Each more would look up all the interface icons again and style
    // everything anew.
    assert_eq!(crate::appearance::kept_icons::renewals(), 1);
    assert_eq!(names.get(), 1);
}

/// What the skin and the icon themes leave behind.
fn look(harness: &Harness) -> Vec<String> {
    let settings = gtk::Settings::default().unwrap();
    vec![
        format!("{:?}", settings.gtk_icon_theme_name()),
        format!("{:?}", crate::appearance::theming::file_theme_name()),
        format!("{:?}", adw::StyleManager::default().color_scheme()),
        harness.color("accent_bg_color"),
        shown(harness, "go-next-symbolic", gtk::TextDirection::Ltr),
        shown(harness, "folder", gtk::TextDirection::Ltr),
    ]
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_skin_changed_live_ends_as_a_fresh_start() {
    let _registry = Fake::windows();
    let harness = Harness::new("windows-again", &[], "desktop");
    harness.wait("the Fluent icons", &|| fluent(&harness, "go-next-symbolic"));
    let fresh = look(&harness);
    harness.set("appearance.skin", "adwaita");
    harness.wait("Adwaita's", &|| !fluent(&harness, "go-next-symbolic"));
    harness.set("appearance.theme", "dark");
    harness.set("appearance.skin", "desktop");
    harness.set("appearance.theme", "skin");
    harness.wait("as at the start", &|| look(&harness) == fresh);
}
