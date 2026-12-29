//! GUI tests of the commands added at run time: every surface follows the
//! list when a command is added, renamed and removed, and a removed
//! command keeps its toolbar entry and shortcut in the configuration.
//! Each test is ignored and runs in its own process on an isolated X11
//! display; keys are real XTEST events.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, DynamicCommand, Location};
use libadwaita::prelude::*;

use crate::commands::{command_palette, dynamic_run};
use crate::window::{LcmdWindow, WindowOptions};

pub(super) struct Harness {
    pub(super) window: LcmdWindow,
    _app: libadwaita::Application,
    pub(super) directory: std::path::PathBuf,
}

impl Harness {
    pub(super) fn new(id: &str) -> Self {
        Self::configured(id, |_, _| {})
    }

    /// A window that starts with the configuration `configure` makes of the
    /// default one; it also gets the test folder.
    pub(super) fn configured(
        id: &str,
        configure: impl FnOnce(&std::path::Path, &mut lcmd_core::Config),
    ) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("config")).unwrap();
        std::fs::create_dir_all(directory.join("work/sub")).unwrap();
        for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
            std::fs::write(directory.join("work").join(name), name).unwrap();
        }
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        configure(&directory, store.config_mut());
        let config = store.config().clone();
        let work = directory.join("work");
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&work)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            _app: app,
            directory,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.press(&[]);
        harness
            .window
            .panel(harness.window.active())
            .view()
            .grab_focus();
        Self::pump(Duration::from_millis(300));
        harness
    }

    pub(super) fn pump(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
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

    pub(super) fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(250));
    }

    #[allow(dead_code)]
    fn type_text(&self, text: &str) {
        for character in text.chars() {
            let name = match character {
                ' ' => "space".to_owned(),
                other => other.to_string(),
            };
            self.press(&[&name]);
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// `(label, target, accel)` of every menu item that runs a command added at
/// run time.
fn user_menu_items(window: &LcmdWindow) -> Vec<(String, String, Option<String>)> {
    fn walk(model: &gio::MenuModel, out: &mut Vec<(String, String, Option<String>)>) {
        for index in 0..model.n_items() {
            let action = model
                .item_attribute_value(index, "action", None)
                .and_then(|v| v.str().map(str::to_owned));
            if action.as_deref() == Some("win.run-user-command") {
                let text = |name| {
                    model
                        .item_attribute_value(index, name, None)
                        .and_then(|v| v.str().map(str::to_owned))
                };
                out.push((
                    text("label").unwrap_or_default(),
                    text("target").unwrap_or_default(),
                    text("accel"),
                ));
            }
            for link in ["submenu", "section"] {
                if let Some(child) = model.item_link(index, link) {
                    walk(&child, out);
                }
            }
        }
    }
    let mut items = Vec::new();
    if let Some(model) = window.main_menu_button().menu_model() {
        walk(&model, &mut items);
    }
    items
}

/// `(tooltip, target)` of the toolbar buttons that run such commands.
fn toolbar_items(window: &LcmdWindow) -> Vec<(String, String)> {
    let mut items = Vec::new();
    let slot = window.toolbar_slot().child();
    let bar = slot.and_then(|child| {
        child
            .downcast_ref::<gtk::Viewport>()
            .and_then(gtk::Viewport::child)
            .or(Some(child))
    });
    let mut child = bar.and_then(|bar| bar.first_child());
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Some(button) = widget.downcast_ref::<gtk::Button>()
            && button.action_name().as_deref() == Some("win.run-user-command")
        {
            items.push((
                button.tooltip_text().unwrap_or_default().to_string(),
                button
                    .action_target_value()
                    .and_then(|target| target.str().map(str::to_owned))
                    .unwrap_or_default(),
            ));
        }
    }
    items
}

fn function_key_labels(window: &LcmdWindow) -> Vec<String> {
    let mut labels = Vec::new();
    let mut child = window.function_key_bar().and_then(|bar| bar.first_child());
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            labels.push(button.label().unwrap_or_default().to_string());
        }
    }
    labels
}

fn row_titles(root: &gtk::Widget) -> Vec<String> {
    fn walk(widget: &gtk::Widget, titles: &mut Vec<String>) {
        if let Some(row) = widget.downcast_ref::<libadwaita::ActionRow>() {
            titles.push(row.title().to_string());
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            child = next.next_sibling();
            walk(&next, titles);
        }
    }
    let mut titles = Vec::new();
    walk(root, &mut titles);
    titles
}

fn keyboard_row_titles(window: &LcmdWindow) -> Vec<String> {
    let (close, root) = crate::settings::test_open_page(window, "keyboard");
    let titles = row_titles(&root);
    close();
    titles
}

fn bindings(pairs: &[(&str, &[&str])]) -> std::collections::BTreeMap<String, Vec<String>> {
    pairs
        .iter()
        .map(|(id, keys)| {
            (
                (*id).to_owned(),
                keys.iter().map(|key| (*key).to_owned()).collect(),
            )
        })
        .collect()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn commands_added_at_run_time_reach_every_surface_and_come_back() {
    let harness = Harness::new("dynamic-commands");
    let window = &harness.window;
    let runs = Rc::new(Cell::new(0));
    let hello = || {
        DynamicCommand::new("user.hello", "Hello_there")
            .with_icon("folder-symbolic")
            .with_category("Tabs")
    };

    // The configuration names the command before it exists: nothing shows.
    let mut toolbar = window.config_snapshot().toolbar;
    toolbar.push("user.hello".to_owned());
    window.save_config_setting("toolbar", &toolbar).unwrap();
    window
        .save_config_setting(
            "keymap.bindings",
            &bindings(&[
                ("user.hello", &["<Control><Alt>j"]),
                ("user.fkey", &["F10"]),
            ]),
        )
        .unwrap();
    assert_eq!(toolbar_items(window).len(), 0);
    assert_eq!(user_menu_items(window).len(), 0);
    assert!(
        !function_key_labels(window)
            .iter()
            .any(|l| l.contains("F10"))
    );
    assert!(
        !keyboard_row_titles(window)
            .iter()
            .any(|t| t == "Hello_there")
    );
    harness.press(&["Control_L+Alt_L+j"]);
    assert_eq!(runs.get(), 0);

    // Add: toolbar, menu (with its shortcut), F-key bar, palette, keyboard
    // page and the live shortcut follow.
    let counter = runs.clone();
    dynamic_run::add(hello(), move |_| counter.set(counter.get() + 1)).unwrap();
    dynamic_run::add(DynamicCommand::new("user.fkey", "Key ten"), |_| {}).unwrap();
    assert!(dynamic_run::add(hello(), |_| {}).is_err(), "duplicate id");
    assert_eq!(
        toolbar_items(window),
        [("Hello_there".to_owned(), "user.hello".to_owned())]
    );
    let menu = user_menu_items(window);
    assert_eq!(menu.len(), 2);
    assert_eq!(
        menu[0].0, "Hello__there",
        "an underscore is escaped in menus"
    );
    assert_eq!(menu[0].2.as_deref(), Some("<Control><Alt>j"));
    assert!(function_key_labels(window).contains(&"F10 Key ten".to_owned()));
    assert!(
        keyboard_row_titles(window)
            .iter()
            .any(|t| t == "Hello_there")
    );
    let spec = lcmd_app::command_surfaces::registry();
    assert_eq!(spec.get("user.hello").unwrap().title, "Hello_there");
    harness.press(&["Control_L+Alt_L+j"]);
    assert_eq!(runs.get(), 1, "the shortcut runs the command");

    // The palette lists it and runs it.
    harness.press(&["Control_L+Shift_L+p"]);
    harness.wait("palette", &|| command_palette::view().is_some());
    assert!(
        command_palette::view()
            .unwrap()
            .rows
            .iter()
            .any(|row| row.0 == "user.hello")
    );
    harness.press(&["Escape"]);

    // The keyboard page follows while it is open.
    let (close, root) = crate::settings::test_open_page(window, "keyboard");
    assert!(row_titles(&root).iter().any(|t| t == "Hello_there"));
    dynamic_run::update(hello()).unwrap();
    dynamic_run::update(DynamicCommand::new("user.hello", "Hi").with_category("Tabs")).unwrap();
    let titles = row_titles(&root);
    assert!(titles.iter().any(|t| t == "Hi"));
    assert!(!titles.iter().any(|t| t == "Hello_there"));
    // Rename: the other surfaces too.
    assert_eq!(toolbar_items(window)[0].0, "Hi");
    assert_eq!(user_menu_items(window)[0].0, "Hi");

    // Remove: gone from every surface and from the live accelerators; the
    // configuration keeps the toolbar entry and the shortcut.
    assert!(dynamic_run::remove("user.hello"));
    assert!(dynamic_run::remove("user.fkey"));
    assert_eq!(toolbar_items(window).len(), 0);
    assert_eq!(user_menu_items(window).len(), 0);
    assert!(
        !function_key_labels(window)
            .iter()
            .any(|l| l.contains("F10"))
    );
    assert!(!row_titles(&root).iter().any(|t| t == "Hi"));
    close();
    assert!(
        lcmd_app::command_surfaces::registry()
            .get("user.hello")
            .is_none()
    );
    assert!(
        !lcmd_app::command_surfaces::effective_accels(&window.config_snapshot().keymap.bindings)
            .contains_key("user.hello")
    );
    harness.press(&["Control_L+Alt_L+j"]);
    assert_eq!(runs.get(), 1, "a removed command's shortcut does nothing");
    let config = window.config_snapshot();
    assert!(config.toolbar.contains(&"user.hello".to_owned()));
    assert_eq!(
        config.keymap.bindings.get("user.hello"),
        Some(&vec!["<Control><Alt>j".to_owned()])
    );

    // Adding the same id again brings everything back.
    let counter = runs.clone();
    dynamic_run::add(hello(), move |_| counter.set(counter.get() + 10)).unwrap();
    assert_eq!(toolbar_items(window).len(), 1);
    assert_eq!(
        user_menu_items(window)[0].2.as_deref(),
        Some("<Control><Alt>j")
    );
    harness.press(&["Control_L+Alt_L+j"]);
    assert_eq!(runs.get(), 11);
    assert!(dynamic_run::remove("user.hello"));
}
