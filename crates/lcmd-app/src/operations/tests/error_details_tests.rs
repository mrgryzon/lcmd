//! GUI test of the question about a failed item: a plain sentence, the
//! technical text under "Details". It is ignored and must run in its own
//! process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{AppState, JobQuestion, Location};
use libadwaita as adw;

use crate::places::gui_tests::places_tests::screenshot;
use crate::window::{LcmdWindow, WindowOptions};

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn find<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, name: &str) -> T {
    crate::operations::descendants(root)
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .and_then(|widget| widget.downcast::<T>().ok())
        .unwrap_or_else(|| panic!("no widget {name}"))
}

#[test]
#[ignore = "GUI test: needs its own process and an X11 display"]
fn a_failed_item_is_said_in_a_sentence_with_the_technical_text_under_details() {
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
        .application_id("io.github.mrgryzon.lcmd.errordetails")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root = std::env::temp_dir().join(format!("lcmd-errordetails-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&root), Location::local(&root)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    let technical = "I/O error at sftp://nas.example/films/a.mkv: \
                     Error reading from unix: Connection reset by peer (g-io-error-quark, 44)";
    let (sender, _receiver) = mpsc::channel();
    window.operations().question(
        7,
        &JobQuestion::Error {
            loc: Location::Remote {
                uri: "sftp://nas.example/films/a.mkv".into(),
            },
            err: technical.into(),
            summary: Some("The connection was lost.".into()),
            can_retry: true,
        },
        sender,
    );
    wait("the question", || {
        window.operations().test_alert().is_some()
    });
    let alert = window.operations().test_alert().unwrap();
    assert_eq!(
        alert.body(),
        "sftp://nas.example/films/a.mkv\nThe connection was lost."
    );
    let details = find::<gtk::Expander>(&alert, "error-details");
    assert!(!details.is_expanded());
    screenshot("error-question-light");
    details.set_expanded(true);
    let text = find::<gtk::Label>(&alert, "error-details-text");
    assert_eq!(text.label(), technical);
    assert!(text.is_selectable());
    screenshot("error-details-light");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    screenshot("error-details-dark");
    find::<gtk::Button>(&alert, "error-details-copy").emit_clicked();
    let copied = Rc::new(RefCell::new(None));
    let got = copied.clone();
    alert
        .clipboard()
        .read_text_async(gio::Cancellable::NONE, move |text| {
            *got.borrow_mut() = Some(text.ok().flatten().map(|text| text.to_string()));
        });
    wait("the clipboard", || copied.borrow().is_some());
    assert_eq!(copied.take().flatten().as_deref(), Some(technical));
    alert.respond("abort");
}
