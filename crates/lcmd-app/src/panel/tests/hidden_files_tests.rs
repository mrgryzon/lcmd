//! GUI test of hidden files drawn dimmed. Ignored: it must run in its own
//! process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ColorRuleConfig, ConfigStore, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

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

/// The mapped name labels below `root` that read `text`.
fn labels(root: &gtk::Widget, text: &str, out: &mut Vec<gtk::Label>) {
    if let Some(label) = root.downcast_ref::<gtk::Label>()
        && label.is_mapped()
        && label.text() == text
    {
        out.push(label.clone());
    }
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        labels(&next, text, out);
    }
}

fn label(window: &LcmdWindow, text: &str) -> Option<gtk::Label> {
    let mut found = Vec::new();
    labels(window.panel(Side::Left).upcast_ref(), text, &mut found);
    found.pop()
}

fn dimmed(label: &gtk::Label) -> bool {
    let mut widget = Some(label.clone().upcast::<gtk::Widget>());
    while let Some(next) = widget {
        if next.has_css_class("hidden-file") {
            return true;
        }
        widget = next.parent();
    }
    false
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn hidden_files_are_dimmed_in_every_view_unless_marked_or_coloured() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    for sheet in ["style.css", "state.css"] {
        let provider = gtk::CssProvider::new();
        provider.load_from_resource(&format!("/io/github/mrgryzon/lcmd/{sheet}"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.hiddenfiles")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-hiddenfiles-{}", std::process::id()));
    let files = directory.join("files");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::create_dir_all(directory.join("config")).unwrap();
    for name in [".dot", ".red.log", "plain.txt", "red.log"] {
        std::fs::write(files.join(name), "x").unwrap();
    }
    let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let rules = vec![ColorRuleConfig {
        mask: "*.log".to_owned(),
        css_class: "entry-color-error".to_owned(),
    }];
    store.set("color_rules", &rules).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&files), Location::local(&files)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    wait("the window", &|| window.is_mapped());

    for view in ["full", "brief", "thumbnails", "miller"] {
        window.dispatch(Msg::SetViewMode(view.into()));
        wait(&format!("the names of {view}"), &|| {
            [".dot", ".red.log", "plain.txt"]
                .iter()
                .all(|name| label(&window, name).is_some())
        });
        let mut found = Vec::new();
        labels(window.panel(Side::Left).upcast_ref(), ".dot", &mut found);
        assert!(found.iter().any(dimmed), "{view}");
        assert!(!dimmed(&label(&window, "plain.txt").unwrap()), "{view}");
    }

    window.dispatch(Msg::SetViewMode("full".into()));
    wait("the full view", &|| label(&window, ".dot").is_some());
    let color = |name: &str| label(&window, name).unwrap().color();
    let plain = color("plain.txt");
    assert!(color(".dot").alpha() < plain.alpha(), "dimmed");
    // The colour rule of the user wins.
    assert_eq!(color(".red.log"), color("red.log"));
    assert!(color("red.log").red() > color("red.log").green() + 0.2);
    // So does the mark: a marked hidden file looks like any marked file.
    for name in [".dot", "plain.txt"] {
        let key = window
            .panel(Side::Left)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .unwrap()
            .key();
        window.dispatch(Msg::ToggleMarkEntry(key));
    }
    wait("the marks", &|| color(".dot") == color("plain.txt"));
    std::fs::remove_dir_all(directory).unwrap();
}
