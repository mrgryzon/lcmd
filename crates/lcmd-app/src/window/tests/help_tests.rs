//! GUI tests of F1, the user guide in the web browser. The launcher is a fake
//! (`window::help::seam`): no browser is ever started.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location};
use libadwaita as adw;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::window::help::{GUIDE_ADDRESS, seam};
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    _app: adw::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let config_dir = directory.join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let store = ConfigStore::open(Some(&config_dir)).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&directory), Location::local(&directory)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self { window, _app: app };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        Self::pump(Duration::from_millis(500));
        harness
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

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            Self::pump(Duration::from_millis(10));
        }
    }

    fn press(&self, key: &str) {
        let status = crate::tests::test_input::command("send_keys")
            .arg(key)
            .status()
            .expect("send keys");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(500));
    }

    fn dialog(&self) -> Option<adw::Dialog> {
        adw::prelude::AdwApplicationWindowExt::visible_dialog(&self.window)
    }

    /// The clipboard's text, empty when it holds none.
    fn clipboard_text(&self) -> String {
        let text = Rc::new(RefCell::new(None));
        let read = text.clone();
        self.window
            .clipboard()
            .read_text_async(None::<&gio::Cancellable>, move |result| {
                *read.borrow_mut() = Some(result.ok().flatten().unwrap_or_default().to_string());
            });
        self.wait("the clipboard", &|| text.borrow().is_some());
        text.take().unwrap_or_default()
    }
}

/// The label and action of every item of `model` and of what hangs below it.
fn menu_items(model: &gio::MenuModel, items: &mut Vec<(String, String)>) {
    for index in 0..model.n_items() {
        let attribute = |name: &str| {
            model
                .item_attribute_value(index, name, None)
                .and_then(|value| value.str().map(str::to_owned))
        };
        if let (Some(label), Some(action)) = (attribute("label"), attribute("action")) {
            items.push((label, action));
        }
        for link in ["section", "submenu"] {
            if let Some(child) = model.item_link(index, link) {
                menu_items(&child, items);
            }
        }
    }
}

/// The selectable labels below `widget`.
fn selectable_texts(widget: &gtk::Widget, texts: &mut Vec<String>) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>()
        && label.is_selectable()
    {
        texts.push(label.text().to_string());
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        selectable_texts(&widget, texts);
        child = widget.next_sibling();
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn f1_and_the_help_menu_open_the_guide_in_the_browser() {
    let harness = Harness::new("helpopens");
    crate::launch::launch_context::seam::take();

    harness.press("F1");
    assert_eq!(seam::take(), [GUIDE_ADDRESS]);
    // With the display's launch context (activation token, host environment).
    assert_eq!(crate::launch::launch_context::seam::take(), [true]);
    assert!(harness.dialog().is_none());

    let mut items = Vec::new();
    menu_items(&harness.window.imp_main_menu_model().unwrap(), &mut items);
    let (_, action) = items
        .iter()
        .find(|(label, _)| label == "Help (opens in browser)")
        .expect("Help in the menu");
    assert_eq!(action, "win.help");
    gtk::prelude::WidgetExt::activate_action(&harness.window, action, None).unwrap();
    assert_eq!(seam::take(), [GUIDE_ADDRESS]);
    assert!(harness.dialog().is_none());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_help_menu_opens_the_donation_pages() {
    let harness = Harness::new("helpdonate");
    let mut items = Vec::new();
    menu_items(&harness.window.imp_main_menu_model().unwrap(), &mut items);
    for (label, address) in [
        (
            "Donate with GitHub Sponsors",
            "https://github.com/sponsors/mrgryzon",
        ),
        ("Donate with Ko-fi", "https://ko-fi.com/mrgryzon"),
    ] {
        let (_, action) = items
            .iter()
            .find(|(item, _)| item == label)
            .unwrap_or_else(|| panic!("no {label} in the menu"));
        gtk::prelude::WidgetExt::activate_action(&harness.window, action, None).unwrap();
        assert_eq!(seam::take(), [address]);
    }
    assert!(harness.dialog().is_none());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_browser_that_cannot_start_leaves_the_address_to_copy() {
    let harness = Harness::new("helpfails");
    seam::set_failing(true);
    harness.window.clipboard().set_text("before");

    harness.press("F1");
    harness.wait("the question", &|| harness.dialog().is_some());
    let question = harness
        .dialog()
        .and_downcast::<QuestionDialog>()
        .expect("a question");
    assert_eq!(
        question.heading().as_deref(),
        Some("Could not open the user guide")
    );
    assert!(question.body().contains("no browser here"));
    let mut texts = Vec::new();
    selectable_texts(question.upcast_ref(), &mut texts);
    assert!(
        texts.iter().any(|text| text.contains(GUIDE_ADDRESS)),
        "the address cannot be selected: {texts:?}"
    );

    // Escape closes and leaves the clipboard alone.
    harness.press("Escape");
    harness.wait("the question closed", &|| harness.dialog().is_none());
    assert_eq!(harness.clipboard_text(), "before");

    // Enter gives the default answer, "Copy address".
    harness.press("F1");
    harness.wait("the question again", &|| harness.dialog().is_some());
    harness.press("Return");
    harness.wait("the question closed", &|| harness.dialog().is_none());
    assert_eq!(harness.clipboard_text(), GUIDE_ADDRESS);
}
