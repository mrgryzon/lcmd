//! GUI tests of names with line breaks and other control characters: they are
//! shown with a visible mark, and everything that works on the file keeps its
//! real name.
//! Ignored: each must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

const NAME: &str = "two\nlines\there.txt";
const SHOWN: &str = "two␊lines␉here.txt";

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

/// The texts of the labels on show below `widget`.
fn labels(widget: &gtk::Widget, texts: &mut Vec<String>) {
    if !widget.is_visible() || !widget.is_child_visible() {
        return;
    }
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        texts.push(label.text().to_string());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        labels(&current, texts);
        child = current.next_sibling();
    }
}

fn shows(window: &LcmdWindow, text: &str) -> bool {
    let mut texts = Vec::new();
    labels(window.upcast_ref(), &mut texts);
    texts.iter().any(|label| label.contains(text))
}

fn screenshots(window: &LcmdWindow, name: &str) {
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR").map(PathBuf::from) else {
        return;
    };
    for (mode, scheme) in [
        ("light", adw::ColorScheme::ForceLight),
        ("dark", adw::ColorScheme::ForceDark),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        pump(Duration::from_millis(700));
        crate::devtools::window_texture(window.upcast_ref::<gtk::Window>())
            .expect("a texture of the window")
            .save_to_png(dir.join(format!("{name}-{mode}.png")))
            .expect("save");
    }
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_name_with_a_line_break_is_marked_and_stays_the_same_file() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.controlnames")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root = std::env::temp_dir().join(format!("lcmd-controlnames-{}", std::process::id()));
    let left = root.join("left");
    let right = root.join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join(NAME), "x").unwrap();
    std::fs::write(left.join("plain.txt"), "y").unwrap();
    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), Location::local(&right)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1100, 600);
    window.present();
    let panel = window.panel(Side::Left);
    wait("the listing", &|| panel.entries().len() == 2);
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    wait("the marked name", &|| shows(&window, SHOWN));
    assert!(!shows(&window, "two\nlines"));
    // The entry, and so every operation, keeps the real name.
    assert!(
        panel
            .entries()
            .iter()
            .any(|entry| entry.name.to_str() == Some(NAME))
    );
    screenshots(&window, "control-name-panel");

    for mode in ["brief", "thumbnails"] {
        window.dispatch(Msg::SetViewMode(mode.into()));
        wait(mode, &|| {
            shows(&window, SHOWN) && !shows(&window, "two\nlines")
        });
    }
    window.dispatch(Msg::SetViewMode("full".into()));

    // The delete question: one line per item.
    let key = panel
        .entries()
        .iter()
        .find(|entry| entry.name.to_str() == Some(NAME))
        .map(|entry| entry.key())
        .unwrap();
    window.dispatch(Msg::ToggleMarkEntry(key));
    window.operations().delete(true);
    wait("the question", &|| {
        window.operations().test_has_alert() && shows(&window, SHOWN)
    });
    assert!(!shows(&window, "two\nlines"));
    screenshots(&window, "control-name-delete");
    window.operations().test_confirm_delete();
    wait("the deletion", &|| !left.join(NAME).exists());
    assert!(left.join("plain.txt").exists());
    let _ = std::fs::remove_dir_all(&root);
}
