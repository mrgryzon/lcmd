//! GUI tests of "Follow desktop" with KDE Plasma and `DankMaterialShell`: an
//! invented home, live changes of its files and screenshots. Ignored: each
//! must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self, clippy::assert_is_empty)]

use std::fs;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::Duration;

use adw::prelude::*;
use lcmd_core::appearance::skin::desktop::Environment;
use libadwaita as adw;

use super::skins_tests::{Harness, skin_subtitle};
use crate::appearance::font_settings::FontTarget;
use crate::appearance::{skins, theming};

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../lcmd-core/tests/data/desktop/",
            $name
        ))
    };
}

/// An invented home of a session on the desktop `name`.
struct Desktop {
    root: PathBuf,
    socket: std::cell::RefCell<Option<UnixListener>>,
}

impl Desktop {
    fn new(id: &str, name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("lcmd-{id}-home-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("run")).unwrap();
        fs::create_dir_all(root.join(".config")).unwrap();
        let home = root.to_str().unwrap().to_owned();
        let environment = Environment::from_vars(
            |variable| match variable {
                "HOME" => Some(home.clone()),
                "XDG_CURRENT_DESKTOP" => Some(name.to_owned()),
                "XDG_RUNTIME_DIR" => Some(format!("{home}/run")),
                "XDG_CONFIG_DIRS" => Some(format!("{home}/etc")),
                "XDG_DATA_DIRS" => Some(format!("{home}/usr")),
                _ => None,
            },
            false,
        );
        skins::use_environment(environment);
        Self {
            root,
            socket: std::cell::RefCell::default(),
        }
    }

    /// Writes a file the way the desktops do: a new one renamed over it.
    fn replace(&self, name: &str, text: &str) {
        let path = self.root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let new = path.with_extension("new");
        fs::write(&new, text).unwrap();
        fs::rename(new, path).unwrap();
    }

    fn remove(&self, name: &str) {
        fs::remove_file(self.root.join(name)).unwrap();
    }

    fn start_shell(&self) {
        let path = self
            .root
            .join(format!("run/dms-{}.sock", std::process::id()));
        *self.socket.borrow_mut() = Some(UnixListener::bind(path).unwrap());
    }

    fn stop_shell(&self) {
        self.socket.borrow_mut().take();
        self.remove(&format!("run/dms-{}.sock", std::process::id()));
    }

    fn shell(&self, colors: &str) {
        self.replace(".cache/dms/dms-colors.json", colors);
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn dark() -> bool {
    adw::StyleManager::default().is_dark()
}

fn window_bg(harness: &Harness, color: &str, what: &str) {
    harness.wait(what, &|| harness.color("window_bg_color") == color);
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn follow_plasma_and_its_changes() {
    let desktop = Desktop::new("plasma", "KDE");
    let harness = Harness::new("plasma", &[], "desktop");
    // Without any file: Breeze Light, the default.
    window_bg(&harness, "#eff0f1", "Breeze Light");
    assert!(!dark());

    desktop.replace(".config/kdeglobals", fixture!("kde-light.kdeglobals"));
    window_bg(&harness, "#f6f0e4", "a file that appears");
    assert_eq!(harness.color("accent_bg_color"), "#b4480f");
    assert_eq!(harness.color("headerbar_bg_color"), "#e4dac6");
    assert!(!dark());
    assert!(skins::messages().is_empty(), "{:?}", skins::messages());
    let viewer = crate::appearance::font_settings::active(FontTarget::Viewer);
    assert_eq!(viewer.unwrap().family, "DejaVu Sans Mono");
    assert!(crate::appearance::font_settings::active(FontTarget::FileList).is_none());
    assert_eq!(theming::file_theme_name().as_deref(), Some("Adwaita"));
    assert!(skin_subtitle(&harness).starts_with("Follows KDE Plasma."));

    desktop.replace(".config/kdeglobals", fixture!("kde-dark.kdeglobals"));
    window_bg(&harness, "#181e2e", "a file replaced by rename");
    assert!(dark());
    // An icon theme that is not installed is left alone.
    assert_eq!(theming::file_theme_name(), None);

    // Every override wins.
    harness.set("appearance.theme", "light");
    assert!(!dark());
    harness.set("appearance.theme", "skin");
    assert!(dark());
    harness.set("appearance.accent_color", "teal");
    assert_eq!(harness.color("accent_bg_color"), "#2190a4");
    harness.set("appearance.accent_color", "skin");
    assert_eq!(harness.color("accent_bg_color"), "#5a78e6");
    harness.set("appearance.layout_density", "compact");
    assert!(harness.window.has_css_class("compact"));
    harness.set("appearance.layout_density", "skin");
    harness
        .window
        .save_config_setting(
            FontTarget::Viewer.key(),
            &lcmd_core::fonts::FontSpec::new("DejaVu Serif", None),
        )
        .unwrap();
    desktop.replace(".config/kdeglobals", fixture!("kde-light.kdeglobals"));
    window_bg(&harness, "#f6f0e4", "light again");
    let viewer = crate::appearance::font_settings::active(FontTarget::Viewer);
    assert_eq!(viewer.unwrap().family, "DejaVu Serif");

    desktop.remove(".config/kdeglobals");
    window_bg(&harness, "#eff0f1", "a removed file");

    // Nothing is followed or watched with another skin.
    harness.set("appearance.skin", "adwaita");
    let plain = harness.color("window_bg_color");
    assert_ne!(plain, "#eff0f1");
    desktop.replace(".config/kdeglobals", fixture!("kde-dark.kdeglobals"));
    Harness::pump(Duration::from_millis(700));
    assert_eq!(harness.color("window_bg_color"), plain);
    harness.set("appearance.skin", "desktop");
    window_bg(&harness, "#181e2e", "followed again");
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn follow_the_shell_when_it_runs() {
    let desktop = Desktop::new("shell", "niri");
    let harness = Harness::new("shell", &[], "desktop");
    let plain = harness.colors();
    // Files of a shell that does not run.
    desktop.shell(fixture!("dms-light.json"));
    desktop.replace(
        ".cache/dms/dms-typography.json",
        fixture!("dms-typography.json"),
    );
    Harness::pump(Duration::from_millis(900));
    assert_eq!(harness.colors(), plain);
    assert!(!skin_subtitle(&harness).starts_with("Follows"));

    desktop.start_shell();
    window_bg(&harness, "#efe9f7", "the shell");
    assert!(!dark());
    assert_eq!(harness.color("view_bg_color"), "#f6f0fc");
    assert_eq!(harness.color("accent_bg_color"), "#6b3fa8");
    let font = crate::appearance::font_settings::active(FontTarget::FileList);
    assert_eq!(font.unwrap().family, "DejaVu Serif");
    assert!(skin_subtitle(&harness).starts_with("Follows Dux (DankMaterialShell)."));

    // The mode of the file decides while the system states no preference.
    desktop.shell(fixture!("dms-dark.json"));
    window_bg(&harness, "#1a2120", "replaced by rename");
    assert!(dark());
    harness.set("appearance.theme", "light");
    window_bg(&harness, "#e8efed", "the override");
    harness.set("appearance.theme", "skin");
    assert!(dark());

    desktop.replace(".config/niri/dms/layout.kdl", fixture!("layout.kdl"));
    desktop.shell("{ half");
    harness.wait("a broken file", &|| !skins::messages().is_empty());
    assert_eq!(harness.color("window_bg_color"), plain[0]);
    desktop.shell(fixture!("dms-mono.json"));
    window_bg(&harness, "#1f1f1f", "the file again");
    assert!(skins::messages().is_empty(), "{:?}", skins::messages());

    desktop.remove(".cache/dms/dms-colors.json");
    harness.wait("a removed file", &|| harness.colors() == plain);
    desktop.shell(fixture!("dms-dark.json"));
    window_bg(&harness, "#1a2120", "and back");
    desktop.stop_shell();
    harness.wait("the shell gone", &|| harness.colors() == plain);
}

/// The main window, Preferences, the command palette, a dialog and a popover.
fn shoot(harness: &Harness, look: &str) {
    let window = &harness.window;
    let pause = || Harness::pump(Duration::from_millis(600));
    harness.shot(&format!("{look}-main"));
    let (close, _) = crate::settings::test_open_page(window, "appearance");
    harness.shot(&format!("{look}-preferences"));
    close();
    pause();
    for (name, action) in [
        ("palette", None),
        ("dialog", Some("win.mkdir")),
        ("popover", Some("win.places-active")),
    ] {
        match action {
            None => crate::commands::command_palette::open(window),
            Some(action) => gtk::prelude::WidgetExt::activate_action(window, action, None).unwrap(),
        }
        harness.shot(&format!("{look}-{name}"));
        escape();
        pause();
    }
}

/// Closes what is on top, with a real key.
fn escape() {
    let status = crate::tests::test_input::command("send_keys")
        .arg("Escape")
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn shots_of_the_desktop_looks() {
    if std::env::var_os("LCMD_SHOT_DIR").is_none() {
        return;
    }
    let desktop = Desktop::new("shots", "KDE");
    desktop.replace(".config/kdeglobals", fixture!("breeze-light.kdeglobals"));
    let harness = Harness::new("shots", &[], "desktop");
    let plasma = [
        ("breeze-light", fixture!("breeze-light.kdeglobals")),
        ("breeze-dark", fixture!("breeze-dark.kdeglobals")),
    ];
    for (look, file) in plasma {
        desktop.replace(".config/kdeglobals", file);
        Harness::pump(Duration::from_millis(900));
        if look == "breeze-light" {
            mark_first(&harness);
        }
        shoot(&harness, look);
    }
    let shell = Desktop::new("shots-shell", "niri");
    shell.start_shell();
    for (look, file) in [
        ("dms-colorful", fixture!("dms-light.json")),
        ("dms-mono", fixture!("dms-mono.json")),
    ] {
        shell.shell(file);
        // The environment changed: read the other source.
        harness.set("appearance.skin", "adwaita");
        harness.set("appearance.skin", "desktop");
        for mode in ["light", "dark"] {
            harness.set("appearance.theme", mode);
            shoot(&harness, &format!("{look}-{mode}"));
        }
        harness.set("appearance.theme", "skin");
    }
}

/// Marks a file and leaves the cursor below it, so that both show.
fn mark_first(harness: &Harness) {
    for _ in 0..3 {
        gtk::prelude::WidgetExt::activate_action(&harness.window, "win.mark-insert", None).unwrap();
    }
    Harness::pump(Duration::from_millis(300));
}
