//! GUI tests of what Preferences and its forms tell the user. Ignored: each
//! GUI test runs in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, ViewerOpenIn};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::window::notice::Notice;
use crate::window::{LcmdWindow, WindowOptions};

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

fn collect(widget: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(widget.clone());
    let mut child = widget.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        collect(&current, out);
    }
}

fn widgets<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>) -> Vec<T> {
    let mut all = Vec::new();
    collect(root.upcast_ref(), &mut all);
    all.into_iter()
        .filter_map(|widget| widget.downcast().ok())
        .collect()
}

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: adw::Application,
}

impl Harness {
    fn new(name: &str) -> Self {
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
            .application_id(format!("io.github.mrgryzon.lcmd.{name}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("files")).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        std::fs::write(directory.join("files/a.txt"), "a").unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let files = Location::local(directory.join("files"));
        let window = LcmdWindow::new(
            &app,
            AppState::new(files.clone(), files),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        wait("the window", &|| window.is_mapped());
        pump(Duration::from_millis(300));
        Self {
            window,
            directory,
            _app: app,
        }
    }

    /// The labels of the toasts on screen.
    fn toasts(&self) -> Vec<gtk::Label> {
        widgets::<gtk::Label>(&self.window)
            .into_iter()
            .filter(|label| label.is_mapped() && label.is_child_visible())
            .filter(|label| {
                let mut parent = label.parent();
                while let Some(widget) = parent {
                    if widget.css_name() == "toast" {
                        return true;
                    }
                    parent = widget.parent();
                }
                false
            })
            .collect()
    }

    fn toast(&self, text: &str) -> Option<gtk::Label> {
        self.toasts().into_iter().find(|label| label.text() == text)
    }

    fn close(self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn a_notice_over_preferences(open_in: ViewerOpenIn, name: &str) {
    let harness = Harness::new(name);
    let window = &harness.window;
    window
        .save_config_setting("tool_windows.preferences", &open_in)
        .unwrap();
    let (close, root) = crate::settings::test_open_general(window);
    pump(Duration::from_millis(600));
    let clicked = Rc::new(Cell::new(0));
    let count = clicked.clone();
    window.notify(
        Notice::new("Copied 3 items")
            .anywhere()
            .action("Show", move |_| count.set(count.get() + 1))
            .reveals_panels(),
    );
    wait("the toast", &|| harness.toast("Copied 3 items").is_some());
    // Over Preferences, not behind it: inside what Preferences is shown in.
    let label = harness.toast("Copied 3 items").unwrap();
    let surface = root
        .ancestor(adw::ToastOverlay::static_type())
        .expect("Preferences has no place for toasts");
    assert!(
        label.is_ancestor(&surface),
        "the toast is behind Preferences"
    );
    // Closed before it was dealt with: the toast comes along to the panels.
    close();
    wait("Preferences gone", &|| !root.is_mapped());
    wait("the toast again", &|| {
        harness.toast("Copied 3 items").is_some()
    });

    // The button of one shown over Preferences uncovers the panels.
    let (_close, root) = crate::settings::test_open_general(window);
    pump(Duration::from_millis(600));
    window.notify(
        Notice::new("Moved 2 items")
            .high()
            .action("Show", {
                let count = clicked.clone();
                move |_| count.set(count.get() + 10)
            })
            .reveals_panels(),
    );
    wait("the second toast", &|| {
        harness.toast("Moved 2 items").is_some()
    });
    let toast = harness.toast("Moved 2 items").unwrap();
    let mut widget = toast.parent();
    while widget
        .as_ref()
        .is_some_and(|widget| widget.css_name() != "toast")
    {
        widget = widget.and_then(|widget| widget.parent());
    }
    widgets::<gtk::Button>(&widget.unwrap())
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Show"))
        .expect("Show")
        .emit_clicked();
    assert_eq!(clicked.get(), 10);
    wait("Preferences closes", &|| !root.is_mapped());
    harness.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_notice_is_shown_over_the_preferences_page() {
    a_notice_over_preferences(ViewerOpenIn::WindowOverlay, "noticepage");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_notice_is_shown_over_the_preferences_dialog() {
    a_notice_over_preferences(ViewerOpenIn::SeparateWindow, "noticedialog");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_delete_question_says_how_many_names_it_leaves_out() {
    let harness = Harness::new("deletenames");
    let window = &harness.window;
    for index in 0..11 {
        std::fs::write(harness.directory.join(format!("files/f{index:02}")), "x").unwrap();
    }
    window.dispatch(lcmd_core::Msg::Refresh);
    wait("the listing", &|| {
        window.panel(window.active()).entries().len() == 12
    });
    gio::prelude::ActionGroupExt::activate_action(window, "mark-all", None);
    pump(Duration::from_millis(200));
    gio::prelude::ActionGroupExt::activate_action(window, "delete", None);
    let question = || {
        window
            .visible_dialog()
            .and_downcast::<crate::dialogs::question_dialog::QuestionDialog>()
    };
    wait("the question", &|| question().is_some());
    let body = question().unwrap().body();
    assert!(body.ends_with("\nand 4 more"), "{body}");
    assert_eq!(body.lines().count(), 9, "{body}");
    question().unwrap().close();
    harness.close();
}

/// The first widget of type `T` below `root` that `pick` takes.
fn find<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, pick: impl Fn(&T) -> bool) -> Option<T> {
    widgets::<T>(root).into_iter().find(|widget| pick(widget))
}

fn entry_row(root: &impl IsA<gtk::Widget>, name: &str) -> adw::EntryRow {
    find::<adw::EntryRow>(root, |row| row.widget_name() == name)
        .unwrap_or_else(|| panic!("row {name}"))
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_plain_letter_as_a_shortcut_is_warned_about() {
    let harness = Harness::new("plainletter");
    let window = &harness.window;
    window
        .save_config_setting(
            "keymap.bindings",
            &std::collections::BTreeMap::from([
                ("file.copy".to_owned(), vec!["a".to_owned()]),
                ("file.move".to_owned(), vec!["<Control>m".to_owned()]),
                ("viewer.toggle-formatted".to_owned(), vec!["b".to_owned()]),
            ]),
        )
        .unwrap();
    let (close, root) = crate::settings::test_open_page(window, "keyboard");
    pump(Duration::from_millis(600));
    let warned: Vec<String> = widgets::<adw::ActionRow>(&root)
        .into_iter()
        .filter(|row| row.has_css_class("warning"))
        .map(|row| {
            let subtitle = row.subtitle().unwrap_or_default();
            assert!(
                subtitle.contains("looking for a file by name"),
                "{subtitle}"
            );
            row.title().to_string()
        })
        .collect();
    assert_eq!(warned, ["Copy"]);
    close();
    harness.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn enter_in_a_color_rule_saves_it() {
    let harness = Harness::new("colorenter");
    let window = &harness.window;
    let before = window.config_snapshot().color_rules.len();
    let (close, root) = crate::settings::test_open_page(window, "appearance");
    pump(Duration::from_millis(600));
    find::<gtk::Button>(&root, |button| button.widget_name() == "color-rule-add")
        .expect("add button")
        .emit_clicked();
    pump(Duration::from_millis(200));
    let mask = || {
        find::<gtk::Entry>(&root, |entry| {
            entry.widget_name() == format!("color-rule-mask-{before}")
        })
        .expect("mask field")
    };
    let entry = mask();
    entry.grab_focus();
    entry.set_text("*.zzz");
    entry.emit_by_name::<()>("activate", &[]);
    pump(Duration::from_millis(300));
    let rules = window.config_snapshot().color_rules;
    assert_eq!(rules.len(), before + 1, "{rules:?}");
    assert_eq!(rules[before].mask, "*.zzz");
    let entry = mask();
    assert!(
        gtk::prelude::GtkWindowExt::focus(window).is_some_and(|focus| focus.is_ancestor(&entry)),
        "the focus left the saved rule"
    );
    close();
    harness.close();
}

/// The form of a new user command, ready to be tried.
fn user_command_form(window: &LcmdWindow, root: &gtk::Widget, program: &str) -> adw::Dialog {
    find::<gtk::Button>(root, |button| button.widget_name() == "user-commands-add")
        .expect("add button")
        .emit_clicked();
    wait("the form", &|| window.visible_dialog().is_some());
    pump(Duration::from_millis(400));
    let dialog = window.visible_dialog().unwrap();
    entry_row(&dialog, "user-command-title").set_text("Quiet");
    entry_row(&dialog, "user-command-program").set_text(program);
    pump(Duration::from_millis(200));
    dialog
}

#[cfg(unix)]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_test_run_says_how_it_went_and_saving_returns_to_the_command() {
    let harness = Harness::new("testrun");
    let window = &harness.window;
    let (close, root) = crate::settings::test_open_page(window, "user-commands");
    pump(Duration::from_millis(600));
    let dialog = user_command_form(window, &root, "true");
    let test = find::<gtk::Button>(&dialog, |button| {
        button.widget_name() == "user-command-test"
    })
    .expect("test run");
    // It says so inside the form, not behind it.
    let in_form = |text: &str| {
        find::<gtk::Label>(&dialog, |label| label.is_mapped() && label.text() == text).is_some()
    };
    test.emit_clicked();
    wait("the success", &|| in_form("Command Quiet finished"));
    entry_row(&dialog, "user-command-program").set_text("false");
    test.emit_clicked();
    wait("the failure", &|| {
        in_form("Command Quiet failed: Exit code 1")
    });

    find::<gtk::Button>(&dialog, |button| {
        button.widget_name() == "user-command-save"
    })
    .expect("save")
    .emit_clicked();
    wait("the focus on the new command", &|| {
        let Some(row) =
            find::<adw::ActionRow>(&root, |row| row.widget_name() == "user-command-row-quiet")
        else {
            return false;
        };
        gtk::prelude::GtkWindowExt::focus(window).is_some_and(|focus| focus.is_ancestor(&row))
    });
    close();
    harness.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn lists_and_function_keys_are_not_cut_off() {
    let harness = Harness::new("cutoff");
    let window = &harness.window;
    for width in [1100, 360] {
        crate::tests::test_input::resize_shown_window(window, width, 800);
        wait("the width", &|| window.width() <= width);
        pump(Duration::from_millis(300));
        let bar = window.function_key_bar().expect("function keys");
        for key in widgets::<gtk::Button>(&bar) {
            let bounds = key.compute_bounds(window).unwrap();
            #[allow(clippy::cast_precision_loss)]
            let limit = window.width() as f32;
            assert!(
                key.is_mapped() && bounds.x() >= 0.0 && bounds.x() + bounds.width() <= limit,
                "{width}: {:?} {bounds:?}",
                key.label()
            );
        }
    }
    crate::tests::test_input::resize_shown_window(window, 1100, 800);
    pump(Duration::from_millis(300));
    for (page, title) in [("appearance", "Size units"), ("terminal", "Shell")] {
        let (close, root) = crate::settings::test_open_page(window, page);
        pump(Duration::from_millis(600));
        let Some(row) = find::<adw::ComboRow>(&root, |row| row.title() == title) else {
            panic!("no {title} on {page}");
        };
        row.grab_focus();
        adw::prelude::ActionRowExt::activate(&row);
        let model = row.model().unwrap().downcast::<gtk::StringList>().unwrap();
        let choices: Vec<String> = (0..model.n_items())
            .map(|at| model.string(at).unwrap().to_string())
            .collect();
        let listed = || {
            widgets::<gtk::Label>(window)
                .into_iter()
                .filter(|label| {
                    label.is_mapped()
                        && label.ancestor(gtk::Popover::static_type()).is_some()
                        && choices.contains(&label.text().to_string())
                })
                .collect::<Vec<_>>()
        };
        wait("the list", &|| listed().len() >= choices.len().min(4));
        pump(Duration::from_millis(300));
        for label in listed() {
            assert!(
                !label.layout().is_ellipsized(),
                "{title}: {:?} is cut off",
                label.text()
            );
        }
        close();
        pump(Duration::from_millis(300));
    }
    harness.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_choices_of_a_user_command_are_shown_in_full() {
    let harness = Harness::new("commandchoices");
    let window = &harness.window;
    let (close, root) = crate::settings::test_open_page(window, "user-commands");
    pump(Duration::from_millis(600));
    let dialog = user_command_form(window, &root, "program");
    for name in ["Runs", "Run in", "Run"] {
        let row = find::<adw::ComboRow>(&dialog, |row| row.title() == name)
            .unwrap_or_else(|| panic!("row {name}"));
        let shown: Vec<gtk::Label> = widgets::<gtk::Label>(&row)
            .into_iter()
            .filter(|label| {
                label.is_mapped() && label.ancestor(gtk::Popover::static_type()).is_none()
            })
            .collect();
        for label in shown {
            assert!(
                !label.layout().is_ellipsized(),
                "{name}: {:?} is cut off",
                label.text()
            );
        }
    }
    dialog.force_close();
    close();
    harness.close();
}
