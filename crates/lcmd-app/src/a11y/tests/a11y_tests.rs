//! GUI tests: the accessibility audit (`a11y_audit.rs`) over every dialog,
//! tool window and popover of the application.
//!
//! Ignored: each test must run in its own process on an isolated X11 display
//! and with GTK's test accessibility backend (`GTK_A11Y=test`;
//! `tools/test-in-container.sh --ignored --filter a11y_audit` sets both).
#![allow(
    clippy::too_many_lines,
    clippy::format_push_string,
    clippy::items_after_statements
)]
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    collections::HashSet,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita::prelude::*;

use crate::appearance::kept_icons::tests::unkept;
use crate::{
    a11y::a11y_audit,
    window::{LcmdWindow, WindowOptions},
};

pub(crate) struct Harness {
    pub(crate) window: LcmdWindow,
    pub(crate) directory: PathBuf,
    findings: RefCell<Vec<String>>,
    reported: RefCell<HashSet<String>>,
    _app: libadwaita::Application,
}

impl Harness {
    pub(crate) fn left(&self) -> PathBuf {
        self.directory.join("left")
    }

    pub(crate) fn new(id: &str, settings: &[(&str, &str)]) -> Self {
        assert!(
            a11y_audit::backend_available(),
            "the audit needs GTK_A11Y=test (tools/test-in-container.sh sets it for a11y_audit tests)"
        );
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
        let left = directory.join("left");
        let right = directory.join("right");
        std::fs::create_dir_all(left.join("aaa")).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("aaa").join("inner.txt"), "x").unwrap();
        std::fs::write(left.join("a.txt"), "first").unwrap();
        std::fs::write(left.join("b.txt"), "second").unwrap();
        std::fs::write(left.join("check.sha256"), "0".repeat(64) + "  a.txt\n").unwrap();
        std::fs::write(left.join("part.001"), "1").unwrap();
        crate::tests::test_input::write_zip(
            &left.join("c.zip"),
            &[("one.txt", "1"), ("two.txt", "2")],
        );
        // The same name on the right makes a copy of a.txt a conflict.
        std::fs::write(right.join("a.txt"), "other").unwrap();
        std::fs::write(right.join("zzz.txt"), "z").unwrap();
        let config_dir = directory.join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        if !settings.is_empty() {
            let mut toml = String::new();
            for (key, value) in settings {
                let (section, name) = key.split_once('.').unwrap();
                toml.push_str(&format!("[{section}]\n{name} = \"{value}\"\n"));
            }
            std::fs::write(config_dir.join("config.toml"), toml).unwrap();
        }
        let store = ConfigStore::open(Some(&config_dir)).unwrap();
        let config = store.config().clone();
        let mut state = AppState::new(Location::local(&left), Location::local(&right));
        state.active = Side::Left;
        let window = LcmdWindow::new(
            &app,
            state,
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
            directory,
            findings: RefCell::default(),
            reported: RefCell::default(),
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("both listings", &|| {
            [Side::Left, Side::Right]
                .iter()
                .all(|side| harness.window.panel(*side).entries().len() >= 2)
        });
        harness.window.panel(Side::Left).view().grab_focus();
        Self::pump(Duration::from_millis(300));
        harness
    }

    pub(crate) fn pump(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(crate) fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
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

    pub(crate) fn dialog(&self) -> Option<libadwaita::Dialog> {
        libadwaita::prelude::AdwApplicationWindowExt::visible_dialog(&self.window)
    }

    fn entry_key(&self, side: Side, name: &str) -> lcmd_core::EntryKey {
        let state = self.window.state_snapshot();
        state
            .panel(side)
            .active_tab()
            .listing
            .entries
            .iter()
            .find(|entry| entry.name.to_string_lossy() == name)
            .unwrap_or_else(|| panic!("no entry {name}"))
            .key()
    }

    /// Puts the panel cursor of `side` on `name` and makes the side active.
    pub(crate) fn cursor_on(&self, side: Side, name: &str) {
        self.window.dispatch(Msg::SwitchActiveTo(side));
        let selection = self.window.panel(side).selection();
        let position = (0..selection.n_items())
            .find(|&index| {
                selection
                    .item(index)
                    .and_downcast::<crate::panel::entry_object::EntryObject>()
                    .and_then(|object| object.entry())
                    .is_some_and(|entry| entry.name.to_string_lossy() == name)
            })
            .unwrap_or_else(|| panic!("no entry {name}"));
        selection.set_selected(position);
        self.window.panel(side).view().grab_focus();
        Self::pump(Duration::from_millis(250));
    }

    /// Marks exactly `names` in the active panel.
    pub(crate) fn mark(&self, side: Side, names: &[&str]) {
        self.window.dispatch(Msg::SwitchActiveTo(side));
        self.window.dispatch(Msg::ClearMarks);
        for name in names {
            let key = self.entry_key(side, name);
            self.window.dispatch(Msg::ToggleMarkEntry(key));
        }
        Self::pump(Duration::from_millis(150));
    }

    pub(crate) fn action(&self, name: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, name, None);
    }

    fn toplevels() -> Vec<gtk::Window> {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
            .collect()
    }

    fn record(&self, scenario: &str, findings: Vec<String>) {
        let mut reported = self.reported.borrow_mut();
        for finding in findings {
            // The same widget in several dialogs is one problem.
            let key = finding.replace(|c: char| c.is_ascii_digit(), "#");
            if reported.insert(key) {
                self.findings
                    .borrow_mut()
                    .push(format!("[{scenario}] {finding}"));
            }
        }
    }

    /// Closes dialogs, inline pages and extra windows that a scenario left.
    pub(crate) fn clean_up(&self, known: &[gtk::Window]) {
        for _ in 0..8 {
            if let Some(dialog) = self.dialog() {
                dialog.force_close();
                Self::pump(Duration::from_millis(250));
                continue;
            }
            if let Some(id) = crate::window::inline_host::top_id(&self.window) {
                crate::window::inline_host::close(&self.window, id);
                Self::pump(Duration::from_millis(250));
                continue;
            }
            break;
        }
        for window in Self::toplevels() {
            if window != *self.window.upcast_ref::<gtk::Window>() && !known.contains(&window) {
                window.close();
                window.destroy();
            }
        }
        Self::pump(Duration::from_millis(250));
        self.window.panel(self.window.active()).view().grab_focus();
        Self::pump(Duration::from_millis(100));
    }

    /// Audits what the scenario put on screen: the dialog on top, else the
    /// inline page, plus every new window. `open` opens it.
    pub(crate) fn scenario(&self, name: &str, open: &dyn Fn(&Self)) {
        self.scenario_in(name, open, false);
    }

    /// Like `scenario`, for a popover or another part of the main window.
    pub(crate) fn popover_scenario(&self, name: &str, open: &dyn Fn(&Self)) {
        self.scenario_in(name, open, true);
    }

    fn scenario_in(&self, name: &str, open: &dyn Fn(&Self), in_main_window: bool) {
        let known = Self::toplevels();
        open(self);
        Self::pump(Duration::from_millis(900));
        self.audit_current(name, &known, in_main_window);
        self.clean_up(&known);
    }

    /// Audits what is on screen now: the dialog on top, else the inline page,
    /// plus every window not in `known`.
    pub(crate) fn audit_current(&self, name: &str, known: &[gtk::Window], in_main_window: bool) {
        let mut findings = Vec::new();
        let mut shown = false;
        if let Some(dialog) = self.dialog() {
            shown = true;
            Self::pump(Duration::from_millis(400));
            findings.extend(a11y_audit::audit_dialog_title(&dialog));
            findings.extend(a11y_audit::audit_question_dialog(&dialog));
            let root: gtk::Widget = dialog.clone().upcast();
            findings.extend(a11y_audit::audit_tree(&root));
            findings.extend(a11y_audit::audit_tab_confinement(
                self.window.upcast_ref(),
                &root,
            ));
            findings.extend(a11y_audit::audit_keyboard_access(&root));
        } else if let Some(id) = crate::window::inline_host::top_id(&self.window) {
            shown = true;
            if let Some(page) = crate::window::inline_host::content(&self.window, id) {
                findings.extend(a11y_audit::audit_tree(&page));
                findings.extend(a11y_audit::audit_keyboard_access(&page));
            } else {
                findings.push(format!("inline page {id} has no content"));
            }
        }
        for window in Self::toplevels() {
            if window == *self.window.upcast_ref::<gtk::Window>() || known.contains(&window) {
                continue;
            }
            shown = true;
            findings.extend(a11y_audit::audit_window_title(&window));
            let root: gtk::Widget = window.clone().upcast();
            findings.extend(a11y_audit::audit_tree(&root));
            findings.extend(a11y_audit::audit_keyboard_access(&root));
        }
        if !shown && in_main_window {
            let root: gtk::Widget = self.window.clone().upcast();
            findings.extend(a11y_audit::audit_tree(&root));
        } else if !shown {
            findings.push("nothing was shown (the scenario no longer opens its dialog)".to_owned());
        }
        for window in Self::toplevels() {
            findings.extend(unkept(window.upcast_ref()));
        }
        self.record(name, findings);
    }

    /// The buttons below `root` whose label or tooltip contains `text`.
    pub(crate) fn button(&self, root: &gtk::Widget, text: &str) -> Option<gtk::Button> {
        fn walk(widget: &gtk::Widget, text: &str) -> Option<gtk::Button> {
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && widget.is_mapped()
                && (button.label().is_some_and(|label| label.contains(text))
                    || button.tooltip_text().is_some_and(|tip| tip.contains(text)))
            {
                return Some(button.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = walk(&current, text) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        walk(root, text)
    }

    /// The first widget of type `T` below `root`.
    pub(crate) fn first<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Option<T> {
        if let Some(found) = root.downcast_ref::<T>() {
            return Some(found.clone());
        }
        let mut child = root.first_child();
        while let Some(current) = child {
            if let Some(found) = Self::first::<T>(&current) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }

    /// Asserts there were no findings, listing all of them otherwise.
    pub(crate) fn finish(&self) {
        let findings = self.findings.borrow();
        assert!(
            findings.is_empty(),
            "{} accessibility findings:\n{}",
            findings.len(),
            findings.join("\n")
        );
    }

    /// Audits the main window itself (all panels, toolbar, menus closed).
    fn audit_main(&self, name: &str) {
        let root: gtk::Widget = self.window.clone().upcast();
        let mut findings = a11y_audit::audit_tree(&root);
        findings.extend(a11y_audit::audit_keyboard_access(&root));
        self.record(name, findings);
    }

    /// Opens every menu button of `root` in turn and audits its popover.
    fn audit_popovers(&self, root: &gtk::Widget) {
        let mut buttons = Vec::new();
        fn collect(widget: &gtk::Widget, found: &mut Vec<gtk::MenuButton>) {
            if let Some(button) = widget.downcast_ref::<gtk::MenuButton>() {
                found.push(button.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                collect(&current, found);
                child = current.next_sibling();
            }
        }
        collect(root, &mut buttons);
        for button in buttons {
            if !button.is_mapped() || !button.is_sensitive() {
                continue;
            }
            button.popup();
            Self::pump(Duration::from_millis(500));
            let label = format!("menu {}", a11y_audit::describe(button.upcast_ref(), root));
            if let Some(popover) = button.popover() {
                let popover_root: gtk::Widget = popover.clone().upcast();
                let mut findings = a11y_audit::audit_tree(&popover_root);
                findings.extend(unkept(&popover_root));
                if !popover.is_mapped() {
                    findings.push("popover did not open".to_owned());
                }
                self.record(&label, findings);
            } else {
                self.record(&label, vec!["menu button without popover".to_owned()]);
            }
            button.popdown();
            Self::pump(Duration::from_millis(200));
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_quick_tour() {
    let h = Harness::new("a11ytour", &[]);
    h.action("tour");
    let mut findings = Vec::new();
    for step in 1..=crate::window::quick_tour::STEPS {
        Harness::pump(Duration::from_millis(400));
        let tour = crate::window::quick_tour::current(&h.window).expect("the tour");
        let card: gtk::Widget = tour.widgets().0.clone().upcast();
        assert_eq!(card.accessible_role(), gtk::AccessibleRole::Dialog);
        findings.extend(
            [
                a11y_audit::audit_tree(&card),
                a11y_audit::audit_keyboard_access(&card),
            ]
            .concat()
            .into_iter()
            .map(|finding| format!("[step {step}] {finding}")),
        );
        tour.buttons()[2].emit_clicked();
    }
    assert!(findings.is_empty(), "{}", findings.join("\n"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_main_window_and_menus() {
    let h = Harness::new("a11ymain", &[]);
    h.audit_main("main window");
    let root: gtk::Widget = h.window.clone().upcast();
    h.audit_popovers(&root);
    h.finish();
}

/// The banner of administrator mode: named, reachable with the keyboard, and the
/// window still passes the audit while it is revealed (the helper runs with the
/// user's own rights: see `elevation_mode_tests`).
#[test]
#[ignore = "requires a graphical display; run in its own process"]
#[cfg(unix)]
fn a11y_audit_administrator_mode_banner() {
    crate::elevate::gui_tests::elevation_mode_tests::use_test_helper();
    let h = Harness::new("a11yelev", &[]);
    gio::prelude::ActionGroupExt::activate_action(&h.window, "open-as-administrator", None);
    let banner = h.window.elevation_banner();
    let deadline = Instant::now() + PATIENCE;
    while !banner.is_revealed() && Instant::now() < deadline {
        Harness::pump(Duration::from_millis(20));
    }
    assert!(banner.is_revealed(), "the banner is shown");
    Harness::pump(Duration::from_millis(600));
    h.audit_main("main window in administrator mode");
    h.finish();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_file_operation_dialogs() {
    let h = Harness::new("a11yops", &[]);
    h.mark(Side::Left, &["a.txt", "b.txt"]);
    h.scenario("copy", &|h| h.action("copy"));
    h.scenario("move", &|h| h.action("move"));
    // The destination's history list, open (the arrow button next to the entry).
    h.window.operations().set_history(vec![
        "/tmp/earlier-a".to_owned(),
        "/tmp/earlier-b".to_owned(),
    ]);
    h.scenario("copy with the history list open", &|h| {
        h.action("copy");
        Harness::pump(Duration::from_millis(400));
        if let Some(dialog) = h.dialog().and_then(|dialog| dialog.child())
            && let Some(arrow) = first_button_after_entry(&dialog)
        {
            arrow.emit_clicked();
        }
    });
    h.cursor_on(Side::Left, "b.txt");
    h.popover_scenario("rename", &|h| h.action("rename"));
    h.scenario("new folder", &|h| h.action("mkdir"));
    h.scenario("new file", &|h| h.action("new-file"));
    h.scenario("new disk image", &|h| h.action("new-disk-image"));
    h.scenario("create link", &|h| h.action("link"));
    h.mark(Side::Left, &["a.txt", "b.txt"]);
    h.scenario("delete", &|h| h.action("delete"));
    h.scenario("delete permanently", &|h| h.action("delete-permanent"));
    h.scenario("pack", &|h| h.action("pack"));
    h.mark(Side::Left, &["c.zip"]);
    h.scenario("unpack", &|h| h.action("unpack"));
    h.cursor_on(Side::Left, "a.txt");
    h.scenario("split", &|h| h.action("split"));
    h.mark(Side::Left, &["part.001"]);
    h.scenario("combine", &|h| h.action("combine"));
    h.scenario("encode", &|h| h.action("encode"));
    h.scenario("decode", &|h| h.action("decode"));
    h.scenario("checksum create", &|h| h.action("checksum-create"));
    h.mark(Side::Left, &["check.sha256"]);
    h.scenario("checksum verify", &|h| h.action("checksum-verify"));
    h.finish();
}

fn all<T: IsA<gtk::Widget>>(root: &gtk::Widget, found: &mut Vec<T>) {
    if let Some(widget) = root.downcast_ref::<T>() {
        found.push(widget.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        all(&current, found);
        child = current.next_sibling();
    }
}

/// The form of a place of the plugin "Forms" with every field shown; with
/// `errors` also with a field marked.
fn plugin_connection_form(h: &Harness, errors: bool) {
    h.action("network-locations");
    h.wait("manager", &|| h.dialog().is_some());
    let manager = crate::network::net_locations::current().unwrap();
    crate::network::net_locations::EditForm::open(&manager, None);
    Harness::pump(Duration::from_millis(600));
    let form = manager.form.borrow().clone().unwrap();
    let model = form.protocol.model().and_downcast::<gtk::StringList>();
    let model = model.unwrap();
    let mail = (0..model.n_items())
        .find(|index| {
            model
                .string(*index)
                .is_some_and(|text| text.contains("Mail"))
        })
        .expect("the file system of the plugin");
    form.protocol.set_selected(mail);
    Harness::pump(Duration::from_millis(400));
    let mut switches = Vec::<libadwaita::SwitchRow>::new();
    all(form.dialog.upcast_ref(), &mut switches);
    for row in switches.iter().filter(|row| row.title() == "Use a proxy") {
        row.set_active(true);
    }
    form.plugin_form().unwrap().mode.set_selected(1);
    if errors {
        form.submit();
    }
}

fn plugin_settings(h: &Harness, errors: bool) {
    let (_, root) = crate::settings::test_open_page(&h.window, "plugins");
    Harness::pump(Duration::from_millis(600));
    let mut rows = Vec::<libadwaita::ButtonRow>::new();
    all(&root, &mut rows);
    let row = rows.iter().find(|row| row.title() == "Settings…");
    row.expect("the row of the settings")
        .emit_by_name::<()>("activated", &[]);
    Harness::pump(Duration::from_millis(600));
    if errors {
        let mut entries = Vec::<gtk::Entry>::new();
        all(h.dialog().unwrap().upcast_ref(), &mut entries);
        entries[0].set_text("many");
        Harness::pump(Duration::from_millis(1200));
    }
}

fn saved_settings_of_plugins(h: &Harness) {
    let mut table = toml::Table::new();
    let limit = [("limit".to_owned(), toml::Value::Integer(7))];
    table.insert(
        "gone.plugin".to_owned(),
        toml::Value::Table(limit.into_iter().collect()),
    );
    h.window
        .save_config_setting("plugin_settings", &table)
        .unwrap();
    let (_, root) = crate::settings::test_open_page(&h.window, "plugins");
    Harness::pump(Duration::from_millis(600));
    let mut rows = Vec::<libadwaita::ButtonRow>::new();
    all(&root, &mut rows);
    let row = rows
        .iter()
        .find(|row| row.title() == "Remove saved settings…");
    row.expect("the row").emit_by_name::<()>("activated", &[]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_plugin_form() {
    use crate::plugins::gui_tests::forms_tests::{every_kind, run_command, script, turn_on};

    let h = Harness::new("a11ypluginform", &[]);
    crate::network::credentials::set_config_dir(Some(h.directory.join("config")));
    turn_on(&h.window);
    let open = |form: serde_json::Value| {
        move |h: &Harness| {
            script(std::slice::from_ref(&form));
            run_command(&h.window);
            h.wait("the form", &|| h.dialog().is_some_and(|d| d.is_mapped()));
        }
    };
    h.scenario("plugin form", &open(every_kind()));
    let mut wrong = every_kind();
    wrong["errors"] = serde_json::json!({"name": "Taken.", "to": "Nobody.", "note": "Too long."});
    h.scenario("plugin form with errors", &open(wrong));
    for errors in [false, true] {
        h.scenario(&format!("plugin connection form, errors {errors}"), &|h| {
            plugin_connection_form(h, errors);
        });
        h.scenario(&format!("plugin settings, errors {errors}"), &|h| {
            plugin_settings(h, errors);
        });
    }
    h.scenario("saved settings of plugins", &|h| {
        saved_settings_of_plugins(h);
    });
    crate::plugins::shutdown();
    h.finish();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_tools_and_windows() {
    let h = Harness::new("a11ytools", &[]);
    h.cursor_on(Side::Left, "a.txt");
    h.popover_scenario("command palette", &|h| h.action("command-palette"));
    h.scenario("shortcuts", &|h| h.action("shortcuts"));
    // F1 asks only when the browser cannot be started.
    crate::window::help::seam::set_failing(true);
    h.scenario("help failure", &|h| h.action("help"));
    crate::window::help::seam::set_failing(false);
    h.scenario("about", &|h| h.action("about"));
    // The licences behind the About window's legal page, then one component.
    let licences = |h: &Harness| {
        fn link(widget: &gtk::Widget) -> Option<gtk::Label> {
            if let Some(label) = widget.downcast_ref::<gtk::Label>()
                && label.label().contains("lcmd-licenses:")
            {
                return Some(label.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = link(&current) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        h.action("about");
        Harness::pump(Duration::from_millis(600));
        link(h.window.upcast_ref())
            .expect("link")
            .emit_by_name::<bool>("activate-link", &[&"lcmd-licenses:"]);
        Harness::pump(Duration::from_millis(600));
    };
    h.scenario("third-party licenses", &licences);
    h.scenario("third-party component", &|h| {
        licences(h);
        let list = Harness::first::<gtk::ListView>(h.window.upcast_ref()).expect("components");
        list.emit_by_name::<()>("activate", &[&0u32]);
    });
    h.scenario("add skin", &|h| h.action("add-skin"));
    h.scenario("remove skin, none there", &|h| h.action("remove-skin"));
    let skin = std::env::temp_dir().join(format!("lcmd-a11y-skin-{}", std::process::id()));
    std::fs::create_dir_all(&skin).unwrap();
    std::fs::write(
        skin.join("skin.toml"),
        "name = 'Sand'\naccent = '#b5480f'\n",
    )
    .unwrap();
    h.scenario("add skin, summary", &|h| {
        crate::appearance::skin_add::read(&h.window, skin.clone());
    });
    let installed = crate::appearance::skins::folder(&h.window).join("Sand");
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::copy(skin.join("skin.toml"), installed.join("skin.toml")).unwrap();
    h.scenario("remove skin", &|h| h.action("remove-skin"));
    std::fs::remove_dir_all(&installed).unwrap();
    std::fs::remove_dir_all(&skin).unwrap();
    h.scenario("preferences", &|h| h.action("preferences"));
    h.scenario("custom column form", &|h| {
        fn find(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
            if widget.widget_name() == name {
                return Some(widget.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = find(&current, name) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        gtk::prelude::ActionGroupExt::activate_action(
            &h.window,
            "preferences-page",
            Some(&"panels".to_variant()),
        );
        Harness::pump(Duration::from_millis(600));
        find(h.window.upcast_ref(), "custom-columns-add")
            .and_downcast::<gtk::Button>()
            .expect("add button")
            .emit_clicked();
    });
    h.mark(Side::Left, &["a.txt", "b.txt"]);
    h.scenario("multi-rename", &|h| h.action("multi-rename"));
    h.cursor_on(Side::Left, "a.txt");
    h.scenario("search", &|h| h.action("file-search"));
    h.scenario("synchronize", &|h| h.action("synchronize"));
    h.scenario("synchronize results", &|h| {
        h.action("synchronize");
        Harness::pump(Duration::from_millis(500));
        // The page's default button is Compare.
        gtk::prelude::WidgetExt::activate_default(&h.window);
        Harness::pump(Duration::from_secs(1));
    });
    h.scenario("find duplicates", &|h| h.action("find-duplicates"));
    h.scenario("disk usage", &|h| h.action("disk-usage"));
    h.scenario("save file list", &|h| h.action("save-file-list"));
    h.scenario("copy file list", &|h| h.action("copy-file-list"));
    h.scenario("properties", &|h| h.action("context-properties"));
    h.scenario("viewer", &|h| h.action("view"));
    h.popover_scenario("quick view", &|h| h.action("quick-view"));
    h.action("quick-view");
    h.scenario("select by pattern", &|h| h.action("mark-mask"));
    h.scenario("unselect by pattern", &|h| h.action("unmark-mask"));
    h.scenario("filter by pattern", &|h| h.action("filter"));
    h.scenario("connect to server", &|h| h.action("connect-server"));
    h.scenario("network locations", &|h| h.action("network-locations"));
    h.scenario("open with", &|h| h.action("open-with-other"));
    h.popover_scenario("places", &|h| h.action("places-left"));
    h.scenario("compare by content", &|h| {
        h.cursor_on(Side::Right, "a.txt");
        h.cursor_on(Side::Left, "a.txt");
        h.action("compare");
    });
    h.popover_scenario("compare directories", &|h| h.action("compare-dirs"));
    h.finish();
}

/// The Preferences page of user commands, its form, and the questions and the
/// output window of a command that runs.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_user_command_dialogs() {
    let h = Harness::new("a11yusercmd", &[]);
    let (program, mut arguments) = crate::tests::test_program::script(
        &std::env::temp_dir(),
        &format!("lcmd-a11yusercmd-{}", std::process::id()),
        "echo \"$1\"",
        "$args[0]",
    );
    arguments.push("{ask:Say what}".to_owned());
    let command = lcmd_core::UserCommandConfig {
        id: "show".to_owned(),
        title: "Show it".to_owned(),
        program,
        arguments,
        show_output: true,
        confirm: true,
        ..lcmd_core::UserCommandConfig::default()
    };
    h.window
        .save_config_setting("user_commands", &vec![command])
        .unwrap();
    let named = |root: &gtk::Widget, name: &str| -> Option<gtk::Widget> {
        fn walk(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
            if widget.widget_name() == name {
                return Some(widget.clone());
            }
            let mut child = widget.first_child();
            while let Some(next) = child {
                if let Some(found) = walk(&next, name) {
                    return Some(found);
                }
                child = next.next_sibling();
            }
            None
        }
        walk(root, name)
    };
    h.scenario("user commands page", &|h| {
        gio::prelude::ActionGroupExt::activate_action(
            &h.window,
            "preferences-page",
            Some(&"user-commands".to_variant()),
        );
    });
    h.scenario("user command form", &|h| {
        let (_close, root) = crate::settings::test_open_page(&h.window, "user-commands");
        named(&root, "user-command-row-show")
            .and_then(|row| {
                let mut all = Vec::new();
                fn buttons(widget: &gtk::Widget, all: &mut Vec<gtk::Button>) {
                    if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                        all.push(button.clone());
                    }
                    let mut child = widget.first_child();
                    while let Some(next) = child {
                        buttons(&next, all);
                        child = next.next_sibling();
                    }
                }
                buttons(&row, &mut all);
                all.into_iter()
                    .find(|b| b.tooltip_text().as_deref() == Some("Edit command"))
            })
            .expect("edit button")
            .emit_clicked();
    });
    let run = |h: &Harness| {
        gio::prelude::ActionGroupExt::activate_action(
            &h.window,
            "run-user-command",
            Some(&"user.show".to_variant()),
        );
        h.wait("asked value", &|| {
            h.dialog()
                .is_some_and(|dialog| named(dialog.upcast_ref(), "user-command-ask").is_some())
        });
        let dialog: gtk::Widget = h.dialog().unwrap().upcast();
        named(&dialog, "user-command-ask-0")
            .and_downcast::<gtk::Entry>()
            .unwrap()
            .set_text("hello");
    };
    h.scenario("user command asked value", &|h| {
        gio::prelude::ActionGroupExt::activate_action(
            &h.window,
            "run-user-command",
            Some(&"user.show".to_variant()),
        );
        h.wait("asked value", &|| h.dialog().is_some());
    });
    h.scenario("user command confirmation", &|h| {
        run(h);
        let dialog: gtk::Widget = h.dialog().unwrap().upcast();
        named(&dialog, "user-command-ask-run")
            .and_downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        h.wait("confirmation", &|| {
            h.dialog().is_some_and(|dialog| {
                dialog.is::<crate::dialogs::question_dialog::QuestionDialog>()
            })
        });
    });
    // Without the confirmation the output window follows the asked value.
    let mut command = h.window.config_snapshot().user_commands[0].clone();
    command.confirm = false;
    h.window
        .save_config_setting("user_commands", &vec![command])
        .unwrap();
    h.scenario("user command output", &|h| {
        run(h);
        let dialog: gtk::Widget = h.dialog().unwrap().upcast();
        named(&dialog, "user-command-ask-run")
            .and_downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        h.wait("output", &|| {
            h.dialog()
                .is_some_and(|dialog| named(dialog.upcast_ref(), "user-command-output").is_some())
        });
    });
    h.finish();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_user_script_dialogs() {
    let h = Harness::new("a11yuserscript", &[]);
    let script = |id: &str, text: &str| lcmd_core::UserCommandConfig {
        id: id.to_owned(),
        title: id.to_owned(),
        kind: lcmd_core::UserCommandKind::Script,
        script: text.to_owned(),
        confirm: true,
        ..lcmd_core::UserCommandConfig::default()
    };
    h.window
        .save_config_setting(
            "user_commands",
            &vec![
                script("ask", "ask(\"Name of the copy\", \"copy\");"),
                script("choose", "choose(\"Pick a size\", [\"small\", \"large\"]);"),
                script("confirm", "confirm(\"Delete the old copies?\");"),
                script("program", "start(\"true\", [\"a b\"]);"),
            ],
        )
        .unwrap();
    let named = |root: &gtk::Widget, name: &str| -> Option<gtk::Widget> {
        fn walk(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
            if widget.widget_name() == name {
                return Some(widget.clone());
            }
            let mut child = widget.first_child();
            while let Some(next) = child {
                if let Some(found) = walk(&next, name) {
                    return Some(found);
                }
                child = next.next_sibling();
            }
            None
        }
        walk(root, name)
    };
    h.scenario("user script form", &|h| {
        let (_close, root) = crate::settings::test_open_page(&h.window, "user-commands");
        named(&root, "user-commands-add")
            .and_downcast::<gtk::Button>()
            .expect("add button")
            .emit_clicked();
        h.wait("form", &|| h.dialog().is_some());
        let form: gtk::Widget = h.dialog().unwrap().upcast();
        named(&form, "user-command-kind")
            .and_downcast::<libadwaita::ComboRow>()
            .unwrap()
            .set_selected(1);
    });
    for (id, part) in [
        ("ask", Some("user-script-ask")),
        ("choose", Some("user-script-choose")),
        ("confirm", None),
        ("program", None),
    ] {
        h.scenario(&format!("user script {id}"), &|h| {
            gio::prelude::ActionGroupExt::activate_action(
                &h.window,
                "run-user-command",
                Some(&format!("user.{id}").to_variant()),
            );
            h.wait("the question", &|| {
                h.dialog().is_some_and(|dialog| match part {
                    Some(part) => named(dialog.upcast_ref(), part).is_some(),
                    None => dialog.is::<crate::dialogs::question_dialog::QuestionDialog>(),
                })
            });
        });
        Harness::pump(std::time::Duration::from_millis(300));
    }
    h.finish();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_conflict_and_errors() {
    let h = Harness::new("a11yconflict", &[]);
    h.mark(Side::Left, &["a.txt"]);
    h.scenario("conflict", &|h| {
        h.action("copy");
        h.wait("copy form", &|| h.window.operations().test_has_form());
        Harness::pump(Duration::from_millis(400));
        h.window.operations().test_submit_copy();
        h.wait("conflict question", &|| {
            h.window.operations().test_question().is_some()
        });
    });
    h.finish();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_network_and_cloud_forms() {
    let h = Harness::new("a11ynet", &[]);
    // Connect to server: one pass per protocol, S3 and Azure Blob included.
    let known = Harness::toplevels();
    h.action("connect-server");
    h.wait("connect dialog", &|| h.dialog().is_some());
    let root: gtk::Widget = h.dialog().unwrap().upcast();
    let types = Harness::first::<gtk::DropDown>(&root).expect("protocol drop-down");
    let count = types.model().map_or(0, |model| model.n_items());
    assert!(count >= 2, "protocols: {count}");
    for index in 0..count {
        types.set_selected(index);
        Harness::pump(Duration::from_millis(400));
        let label = types
            .selected_item()
            .and_downcast::<gtk::StringObject>()
            .map_or_else(String::new, |item| item.string().to_string());
        h.audit_current(&format!("connect to server ({label})"), &known, false);
    }
    h.clean_up(&known);

    // The manager of saved locations, and its form for a new location.
    h.scenario("network locations (empty)", &|h| {
        h.action("network-locations");
    });
    let known = Harness::toplevels();
    h.action("network-locations");
    h.wait("manager", &|| h.dialog().is_some());
    Harness::pump(Duration::from_millis(600));
    let root: gtk::Widget = h.dialog().unwrap().upcast();
    let add = h.button(&root, "Add location").expect("add button");
    add.emit_clicked();
    Harness::pump(Duration::from_millis(900));
    let form = h.dialog().unwrap();
    let form_root: gtk::Widget = form.clone().upcast();
    if let Some(types) = Harness::first::<gtk::DropDown>(&form_root) {
        let count = types.model().map_or(0, |model| model.n_items());
        for index in 0..count {
            types.set_selected(index);
            Harness::pump(Duration::from_millis(400));
            h.audit_current(&format!("location form (type {index})"), &known, false);
        }
    }
    h.clean_up(&known);
    h.finish();
}

// Unix only: the error comes from a folder with mode 0o555.
#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_job_errors_and_archives() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new("a11yerrors", &[]);
    // A job error: files that cannot be deleted in a read-only folder.
    let locked = h.left().join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    for name in ["x.txt", "y.txt"] {
        std::fs::write(locked.join(name), name).unwrap();
    }
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    h.window.dispatch(Msg::Navigate(Location::local(&locked)));
    h.wait("locked listing", &|| {
        h.window
            .state_snapshot()
            .panel(Side::Left)
            .active_tab()
            .listing
            .entries
            .iter()
            .any(|entry| entry.name.to_string_lossy() == "x.txt")
    });
    h.mark(Side::Left, &["x.txt", "y.txt"]);
    h.scenario("job error", &|h| {
        h.action("delete-permanent");
        h.wait("delete confirmation", &|| {
            h.window.operations().test_alert().is_some()
        });
        Harness::pump(Duration::from_millis(400));
        h.window.operations().test_confirm_delete();
        h.wait("error question", &|| {
            h.window.operations().test_question().is_some()
        });
    });
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Browsing a zip, packing and unpacking go through the dialogs above;
    // here the password prompt of an encrypted archive.
    h.scenario("archive password", &|h| {
        crate::archives::archive_password::ask(
            &h.window,
            &Location::local(h.left().join("c.zip")),
            false,
            None,
            |_| {},
        );
    });
    h.scenario("archive password (wrong)", &|h| {
        crate::archives::archive_password::ask(
            &h.window,
            &Location::local(h.left().join("c.zip")),
            true,
            None,
            |_| {},
        );
    });
    h.finish();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_preferences_dialogs_viewer_and_progress() {
    let h = Harness::new("a11ymore", &[]);
    // The viewer in each of its modes.
    h.cursor_on(Side::Left, "a.txt");
    let known = Harness::toplevels();
    h.action("view");
    Harness::pump(Duration::from_millis(1200));
    h.audit_current("viewer (text)", &known, false);
    if let Some(id) = crate::window::inline_host::top_id(&h.window)
        && let Some(page) = crate::window::inline_host::content(&h.window, id)
    {
        for mode in ["Hex", "Preview", "Metadata"] {
            if let Some(button) = h.button(&page, mode) {
                button.emit_clicked();
                Harness::pump(Duration::from_millis(700));
                h.audit_current(&format!("viewer ({mode})"), &known, false);
            }
        }
    }
    h.clean_up(&known);

    // The progress window of a running job.
    let bulk = h.left().join("bulk");
    std::fs::create_dir_all(&bulk).unwrap();
    for index in 0..3000 {
        std::fs::write(bulk.join(format!("f{index}.txt")), "x").unwrap();
    }
    h.window.dispatch(Msg::Refresh);
    Harness::pump(Duration::from_millis(600));
    h.mark(Side::Left, &["bulk"]);
    let known = Harness::toplevels();
    h.action("copy");
    h.wait("copy form", &|| h.window.operations().test_has_form());
    Harness::pump(Duration::from_millis(400));
    h.window.operations().test_submit_copy();
    h.wait("progress window", &|| {
        Harness::toplevels().len() > known.len()
    });
    if let Some(window) = Harness::toplevels()
        .into_iter()
        .find(|w| !known.contains(w))
    {
        let root: gtk::Widget = window.upcast();
        if let Some(pause) = h.button(&root, "Pause") {
            pause.emit_clicked();
        }
    }
    Harness::pump(Duration::from_millis(500));
    h.audit_current("job progress", &known, false);
    if let Some(window) = Harness::toplevels()
        .into_iter()
        .find(|w| !known.contains(w))
        && let Some(cancel) = h.button(window.upcast_ref(), "Cancel")
    {
        cancel.emit_clicked();
    }
    Harness::pump(Duration::from_millis(500));
    h.clean_up(&known);
    // Dialogs opened from Preferences: the font picker and the shortcut capture.
    let known = Harness::toplevels();
    h.action("preferences");
    Harness::pump(Duration::from_millis(1200));
    let page = crate::window::inline_host::content(
        &h.window,
        crate::window::inline_host::top_id(&h.window).expect("preferences page"),
    )
    .expect("preferences content");
    let choose = h.button(&page, "Choose").expect("font button");
    choose.emit_clicked();
    Harness::pump(Duration::from_millis(900));
    h.audit_current("font picker", &known, false);
    if let Some(dialog) = h.dialog() {
        dialog.force_close();
        Harness::pump(Duration::from_millis(400));
    }
    let unassigned = h.button(&page, "Unassigned").expect("shortcut button");
    unassigned.emit_clicked();
    Harness::pump(Duration::from_millis(900));
    h.audit_current("shortcut capture", &known, false);
    h.clean_up(&known);

    h.finish();
}

/// The audit itself: it must report what is wrong, or a green run means nothing.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_detects_missing_names_and_labels() {
    let h = Harness::new("a11yteeth", &[]);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    // Each of these is a defect the audit must name.
    let icon_only = gtk::Button::from_icon_name("edit-copy-symbolic");
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("Placeholder only"));
    let switch = gtk::Switch::new();
    let dropdown = gtk::DropDown::from_strings(&["a", "b"]);
    let picture = gtk::Image::from_icon_name("dialog-warning-symbolic");
    let list = gtk::ListView::new(
        Some(gtk::NoSelection::new(Some(gtk::StringList::new(&["x"])))),
        None::<gtk::ListItemFactory>,
    );
    for widget in [
        icon_only.upcast_ref::<gtk::Widget>(),
        entry.upcast_ref(),
        switch.upcast_ref(),
        dropdown.upcast_ref(),
        picture.upcast_ref(),
        list.upcast_ref(),
    ] {
        content.append(widget);
    }
    // And these are fine.
    let named = gtk::Button::from_icon_name("edit-copy-symbolic");
    named.set_tooltip_text(Some("Copy"));
    let label = gtk::Label::new(Some("Name"));
    let labelled = gtk::Entry::new();
    crate::a11y::labelled_by(&labelled, &label);
    let hidden = gtk::Image::from_icon_name("dialog-warning-symbolic");
    crate::a11y::hide(&hidden);
    // A drop-down keeps naming itself after the item it shows unless the
    // relation is reset: a label property alone does not count (a screen
    // reader would say "a, combo box"); `a11y::label` does both.
    let half_named = gtk::DropDown::from_strings(&["half", "b"]);
    half_named.update_property(&[gtk::accessible::Property::Label("Half")]);
    let well_named = gtk::DropDown::from_strings(&["well", "b"]);
    crate::a11y::label(&well_named, "Well");
    content.append(&half_named);
    let fine = gtk::Box::new(gtk::Orientation::Vertical, 6);
    for widget in [
        named.upcast_ref::<gtk::Widget>(),
        label.upcast_ref(),
        labelled.upcast_ref(),
        hidden.upcast_ref(),
        well_named.upcast_ref(),
    ] {
        fine.append(widget);
    }
    content.append(&fine);
    let window = gtk::Window::builder()
        .title("probe")
        .transient_for(&h.window)
        .child(&content)
        .build();
    window.present();
    Harness::pump(Duration::from_millis(900));
    let root: gtk::Widget = window.clone().upcast();
    assert!(
        window.is_mapped() && icon_only.is_mapped(),
        "the probe window is not shown"
    );
    let findings = a11y_audit::audit_tree(&root);
    let text = findings.join("\n");
    for expected in [
        "no name: GtkWindow > GtkBox > GtkButton [icon edit-copy-symbolic]",
        "no label: GtkWindow > GtkBox > GtkEntry [placeholder \"Placeholder only\"]",
        "no label: GtkWindow > GtkBox > GtkSwitch",
        "no label: GtkWindow > GtkBox > GtkDropDown",
        "unnamed image: GtkWindow > GtkBox > GtkImage [icon dialog-warning-symbolic]",
        "no name: GtkWindow > GtkBox > GtkListView",
    ] {
        assert!(
            findings.iter().any(|finding| finding.starts_with(expected)),
            "the audit missed {expected:?}; it found:\n{text}"
        );
    }
    // The controls that are named, labelled or hidden stay unreported.
    for fine in ["tooltip \"Copy\"", "GtkLabel"] {
        assert!(!text.contains(fine), "{fine} was reported:\n{text}");
    }
    let dropdowns = findings
        .iter()
        .filter(|f| f.starts_with("no label") && f.contains("GtkDropDown"))
        .count();
    assert_eq!(
        dropdowns, 2,
        "the bare drop-down and the one with only a label property:\n{text}"
    );
    let entries = findings.iter().filter(|f| f.contains("GtkEntry")).count();
    assert_eq!(entries, 1, "only the entry without a label:\n{text}");
    let images = findings
        .iter()
        .filter(|f| f.starts_with("unnamed image"))
        .count();
    assert_eq!(images, 1, "only the visible, unnamed image:\n{text}");
    window.destroy();
}

/// The arrow button joined to the first entry of `root` (the history entry).
fn first_button_after_entry(root: &gtk::Widget) -> Option<gtk::Button> {
    if let Some(entry) = root.downcast_ref::<gtk::Entry>() {
        return entry.next_sibling().and_downcast::<gtk::Button>();
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(found) = first_button_after_entry(&current) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

/// The column rows of a view with added columns, and the dialog that adds more.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_view_columns_and_add_column() {
    fn button(widget: &gtk::Widget, name: &str) -> Option<gtk::Button> {
        if widget.widget_name() == name {
            return widget.clone().downcast().ok();
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(found) = button(&current, name) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }
    let h = Harness::new("a11ycolumns", &[]);
    let mut modes = h.window.config_snapshot().view_modes;
    lcmd_core::set_view_column(&mut modes[0], lcmd_core::git::COLUMN_ID, true);
    // No panel is this wide: the row carries its note.
    for column in &mut modes[0].columns {
        if column.id == lcmd_core::git::COLUMN_ID {
            column.hide_below = 9000;
        }
    }
    h.window
        .save_config_setting("view_modes", &modes)
        .expect("saved");
    let open = |h: &Harness| {
        gtk::prelude::ActionGroupExt::activate_action(
            &h.window,
            "preferences-page",
            Some(&"panels".to_variant()),
        );
        Harness::pump(Duration::from_millis(600));
    };
    h.scenario("view columns", &|h| open(h));
    h.scenario("add column", &|h| {
        open(h);
        button(h.window.upcast_ref(), "view-add-column")
            .expect("add button")
            .emit_clicked();
    });
    h.finish();
}
