//! GUI tests of undo (Ctrl+Z): move, rename, trash (an isolated trash), copy,
//! several levels, the keys in text fields, the menu text and the reason shown
//! when there is nothing to undo.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display,
//! with `XDG_DATA_HOME` isolated (the trash is never the user's).

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, Location, Msg, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

fn pump(seconds: u64, done: &dyn Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
    while !done() && std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    left: PathBuf,
    right: PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        lcmd_gio::trash::prefer_system_trash();
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let application = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        application.register(None::<&gio::Cancellable>).unwrap();
        let data_home =
            PathBuf::from(std::env::var("XDG_DATA_HOME").expect("isolated XDG_DATA_HOME required"));
        assert!(
            !data_home.as_os_str().is_empty() && !data_home.ends_with(".local/share"),
            "XDG_DATA_HOME must be isolated"
        );
        // On the trash's mount, like the trash tests.
        let root = data_home.join(format!("{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(left.join(name), name).unwrap();
        }
        let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &application,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 700);
        window.present();
        let harness = Self {
            window,
            root,
            left,
            right,
        };
        assert!(harness.listed(Side::Left, &["a.txt", "b.txt", "c.txt"]));
        assert!(harness.listed(Side::Right, &[]));
        harness
    }

    #[allow(clippy::unused_self)]
    fn wait(&self, done: &dyn Fn() -> bool) -> bool {
        pump(PATIENCE_SECS, done)
    }

    fn names(&self, side: Side) -> Option<Vec<String>> {
        let state = self.window.state_snapshot();
        let tab = state.panel(side).active_tab();
        matches!(tab.load, lcmd_core::LoadState::Loaded { .. }).then(|| {
            let mut names: Vec<_> = tab
                .listing
                .entries
                .iter()
                .map(|entry| entry.name.to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        })
    }

    fn listed(&self, side: Side, expected: &[&str]) -> bool {
        self.wait(&|| self.names(side).is_some_and(|names| names == expected))
    }

    fn select(&self, side: Side, name: &str) {
        self.window.dispatch(Msg::SwitchActiveTo(side));
        let panel = self.window.panel(side);
        let selection = panel.selection();
        let object_name = |index: u32| {
            selection
                .item(index)
                .and_downcast::<crate::panel::entry_object::EntryObject>()
                .and_then(|object| object.entry())
                .map(|entry| entry.name.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        assert!(
            pump(PATIENCE_SECS, &|| (0..selection.n_items())
                .any(|index| object_name(index) == name)),
            "{name} is not listed"
        );
        let index = (0..selection.n_items())
            .find(|index| object_name(*index) == name)
            .unwrap();
        selection.set_selected(index);
        panel.focus_list();
        pump(1, &|| false);
    }

    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
    }

    fn jobs_idle(&self) -> bool {
        self.window.operations().test_jobs_idle()
    }

    /// Real XTEST keys.
    #[allow(clippy::unused_self)]
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        pump(1, &|| false);
    }

    /// F6 with the dialog's defaults: moves the cursor item to the other panel.
    fn move_across(&self, name: &str) {
        self.select(Side::Left, name);
        self.activate("move");
        assert!(self.wait(&|| self.window.operations().test_has_form()));
        self.window.operations().test_submit_form("Move");
        assert!(self.wait(&|| self.right.join(name).exists() && self.jobs_idle()));
    }

    /// F8 and "Move to trash" in the confirmation.
    fn trash(&self, name: &str) {
        self.select(Side::Left, name);
        self.activate("delete");
        assert!(self.wait(&|| self.window.operations().test_alert().is_some()));
        let alert = self.window.operations().test_alert().unwrap();
        alert.emit_by_name::<()>("response", &[&"trash"]);
        alert.close();
        let path = self.left.join(name);
        assert!(
            self.wait(&|| !path.exists() && self.jobs_idle()),
            "{name} trashed"
        );
    }

    /// The text of the Undo item in the main menu.
    fn menu_label(&self) -> String {
        fn find(model: &gio::MenuModel) -> Option<String> {
            for index in 0..model.n_items() {
                let action = model
                    .item_attribute_value(index, "action", None)
                    .and_then(|value| value.str().map(str::to_owned));
                if action.as_deref() == Some("win.undo") {
                    return model
                        .item_attribute_value(index, "label", None)
                        .and_then(|value| value.str().map(str::to_owned));
                }
                for link in ["submenu", "section"] {
                    if let Some(found) = model.item_link(index, link).and_then(|c| find(&c)) {
                        return Some(found);
                    }
                }
            }
            None
        }
        find(&self.window.imp_main_menu_model().unwrap()).expect("Undo menu item")
    }

    /// Whether a toast says exactly `message`.
    fn says(&self, message: &str) -> bool {
        fn any(widget: &gtk::Widget, message: &str) -> bool {
            if widget
                .downcast_ref::<gtk::Label>()
                .is_some_and(|label| label.text() == message)
            {
                return true;
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if any(&current, message) {
                    return true;
                }
                child = current.next_sibling();
            }
            false
        }
        self.wait(&|| any(self.window.upcast_ref(), message))
    }

    /// The button of the shown toast, when it is labelled `label`.
    fn toast_button(&self, label: &str) -> Option<gtk::Button> {
        fn find(widget: &gtk::Widget, inside: bool, label: &str) -> Option<gtk::Button> {
            let inside = inside || widget.css_name() == "toast";
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && inside
                && button.label().as_deref() == Some(label)
                && button.is_mapped()
            {
                return Some(button.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = find(&current, inside, label) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        find(self.window.upcast_ref(), false, label)
    }

    fn dismiss_toasts(&self) {
        fn overlay(widget: &gtk::Widget) -> Option<adw::ToastOverlay> {
            if let Some(found) = widget.downcast_ref::<adw::ToastOverlay>() {
                return Some(found.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = overlay(&current) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        overlay(self.window.upcast_ref())
            .expect("toasts")
            .dismiss_all();
        pump(1, &|| false);
    }

    /// Whether a toast says `message` now.
    fn shows(&self, message: &str) -> bool {
        fn any(widget: &gtk::Widget, message: &str) -> bool {
            if widget
                .downcast_ref::<gtk::Label>()
                .is_some_and(|label| label.text() == message && label.is_mapped())
            {
                return true;
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if any(&current, message) {
                    return true;
                }
                child = current.next_sibling();
            }
            false
        }
        any(self.window.upcast_ref(), message)
    }

    /// Closes the toast on the screen, as its button does; a waiting one comes.
    fn close_shown_toast(&self) {
        fn find(widget: &gtk::Widget, inside: bool) -> Option<gtk::Button> {
            let inside = inside || widget.css_name() == "toast";
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && inside
                && button.label().is_none()
                && button.is_mapped()
            {
                return Some(button.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = find(&current, inside) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        find(self.window.upcast_ref(), false)
            .expect("a toast")
            .emit_clicked();
        pump(1, &|| false);
    }

    /// Waits for the Undo button of a toast.
    fn undo_button(&self) -> gtk::Button {
        assert!(
            self.wait(&|| self.toast_button("Undo").is_some()),
            "no Undo button"
        );
        self.toast_button("Undo").unwrap()
    }

    fn undo_enabled(&self) -> bool {
        self.window.lookup_action("undo").is_some_and(|action| {
            action
                .downcast::<gio::SimpleAction>()
                .is_ok_and(|action| action.is_enabled())
        })
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn ctrl_z_moves_a_file_back_and_the_menu_says_what_it_undoes() {
    let h = Harness::new("undomove");
    // Nothing yet: the action is insensitive and says why.
    assert!(h.wait(&|| !h.undo_enabled()));
    assert_eq!(h.menu_label(), "Undo");
    let denial = h.window.action_denial("undo").expect("nothing to undo");
    assert!(
        denial.reason.starts_with("Nothing to undo"),
        "{}",
        denial.reason
    );
    // The shortcut explains itself with a toast instead of staying silent.
    h.select(Side::Left, "a.txt");
    h.press(&["Control_L+z"]);
    assert!(h.left.join("a.txt").exists());

    h.move_across("a.txt");
    assert!(h.wait(&|| h.undo_enabled()));
    assert_eq!(h.menu_label(), "Undo move of 1 item");
    assert!(h.listed(Side::Right, &["a.txt"]));

    h.select(Side::Right, "a.txt");
    h.press(&["Control_L+z"]);
    assert!(
        h.wait(&|| h.left.join("a.txt").exists() && !h.right.join("a.txt").exists()),
        "Ctrl+Z moved the file back"
    );
    assert_eq!(
        std::fs::read_to_string(h.left.join("a.txt")).unwrap(),
        "a.txt"
    );
    assert!(h.wait(&|| h.jobs_idle() && !h.undo_enabled()));
    assert_eq!(h.menu_label(), "Undo");
    assert!(h.listed(Side::Left, &["a.txt", "b.txt", "c.txt"]));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn ctrl_z_undoes_an_inline_rename() {
    let h = Harness::new("undorename");
    h.select(Side::Left, "b.txt");
    h.press(&["F2"]);
    assert!(h.wait(&|| h.window.panel(Side::Left).editing_name_cell().is_some()));
    h.press(&["n", "e", "w", "Return"]);
    assert!(h.wait(&|| h.left.join("new.txt").exists() && !h.left.join("b.txt").exists()));
    assert!(h.wait(&|| h.jobs_idle() && h.undo_enabled()));
    assert_eq!(h.menu_label(), "Undo rename of 1 item");
    h.select(Side::Left, "new.txt");
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.left.join("b.txt").exists() && !h.left.join("new.txt").exists()));
    assert_eq!(
        std::fs::read_to_string(h.left.join("b.txt")).unwrap(),
        "b.txt"
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn ctrl_z_restores_from_the_trash_level_by_level() {
    let h = Harness::new("undotrash");
    h.trash("a.txt");
    h.trash("b.txt");
    assert_eq!(h.menu_label(), "Undo moving 1 item to the trash");
    h.select(Side::Left, "c.txt");
    // Newest first: b.txt comes back, then a.txt.
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.left.join("b.txt").exists() && h.jobs_idle()));
    assert!(!h.left.join("a.txt").exists());
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.left.join("a.txt").exists() && h.jobs_idle()));
    assert_eq!(
        std::fs::read_to_string(h.left.join("a.txt")).unwrap(),
        "a.txt"
    );
    assert!(h.wait(&|| !h.undo_enabled()));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn ctrl_z_in_a_text_field_does_not_undo_a_file_operation() {
    let h = Harness::new("undotext");
    h.move_across("c.txt");
    assert!(h.wait(&|| h.undo_enabled()));
    // The command line owns the keys while it has the focus.
    h.window.focus_command_line();
    pump(1, &|| false);
    let entry = h.window.command_line().expect("command line").entry();
    entry.set_text("echo hello");
    h.press(&["Control_L+z"]);
    assert!(
        h.right.join("c.txt").exists() && !h.left.join("c.txt").exists(),
        "the file operation was undone from a text field"
    );
    assert!(h.window.operations().test_jobs_idle());
    // Back in the panel, the same key undoes it.
    h.select(Side::Right, "c.txt");
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.left.join("c.txt").exists() && h.jobs_idle()));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn undoing_a_copy_moves_the_copy_to_the_trash_unless_it_changed() {
    let h = Harness::new("undocopy");
    for name in ["a.txt", "b.txt"] {
        h.select(Side::Left, name);
        h.activate("copy");
        assert!(h.wait(&|| h.window.operations().test_has_form()));
        h.window.operations().test_submit_form("Copy");
        assert!(h.wait(&|| h.right.join(name).exists() && h.jobs_idle()));
    }
    assert_eq!(h.menu_label(), "Undo copy of 1 item");
    // The second copy is edited: undo refuses it and keeps the file.
    std::fs::write(h.right.join("b.txt"), "edited later").unwrap();
    h.select(Side::Left, "c.txt");
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.jobs_idle()));
    assert_eq!(
        std::fs::read_to_string(h.right.join("b.txt")).unwrap(),
        "edited later"
    );
    // The first copy is unchanged: it goes to the trash, the original stays.
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| !h.right.join("a.txt").exists() && h.jobs_idle()));
    assert!(h.left.join("a.txt").exists());
    assert!(h.wait(&|| !h.undo_enabled()));
}

/// The moved original and the copy it replaced look the same: undoing the copy
/// would take the original away.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn ctrl_z_leaves_a_file_that_was_moved_onto_its_own_copy() {
    let h = Harness::new("undoreplaced");
    h.select(Side::Left, "a.txt");
    h.press(&["F5"]);
    assert!(h.wait(&|| h.window.operations().test_has_form()));
    h.press(&["Return"]);
    assert!(h.wait(&|| h.right.join("a.txt").exists() && h.jobs_idle()));
    assert!(h.wait(&|| h.undo_enabled()));

    h.select(Side::Left, "a.txt");
    h.press(&["F6"]);
    assert!(h.wait(&|| h.window.operations().test_has_form()));
    h.press(&["Return"]);
    assert!(h.wait(&|| h.window.operations().test_question().is_some()));
    let question = h.window.operations().test_question().unwrap();
    question.emit_by_name::<()>("response", &[&"overwrite"]);
    question.close();
    assert!(h.wait(&|| !h.left.join("a.txt").exists() && h.jobs_idle()));

    h.select(Side::Right, "a.txt");
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.jobs_idle()));
    assert_eq!(
        std::fs::read_to_string(h.right.join("a.txt")).expect("the file stays"),
        "a.txt"
    );
    assert!(h.wait(&|| !h.undo_enabled()));
    assert_eq!(h.menu_label(), "Undo");
}

/// A slow undo gets the progress window after a moment; cancelled, it says how
/// far it got and can be undone still.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_slow_undo_shows_its_progress_and_cancelling_keeps_the_rest() {
    let h = Harness::new("undoslow");
    h.move_across("a.txt");
    let operations = h.window.operations();
    operations.test_hold_jobs();
    h.activate("undo");
    assert!(!h.jobs_idle());
    assert!(
        operations.test_progress_window().is_none(),
        "a quick undo must show nothing"
    );
    assert!(h.wait(&|| operations.test_progress_window().is_some()));
    let window = operations.test_progress_window().unwrap();
    assert_eq!(window.title().as_deref(), Some("Undo"));
    operations.test_click_progress_cancel();
    assert!(h.wait(&|| h.jobs_idle()));
    assert!(h.says("Undo cancelled · 0 of 1 item done"));
    assert!(h.right.join("a.txt").exists());
    assert!(h.undo_enabled());
    assert_eq!(h.menu_label(), "Undo move of 1 item");

    operations.test_release_jobs();
    h.activate("undo");
    assert!(h.wait(&|| h.left.join("a.txt").exists() && h.jobs_idle()));
    assert!(operations.test_progress_window().is_none());
}

/// Restore from the trash is a job with a progress window; cancelled, it says
/// how far it got.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_cancelled_restore_says_how_far_it_got() {
    let h = Harness::new("restorecancel");
    h.trash("a.txt");
    h.trash("b.txt");
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.activate("show-trash");
    assert!(h.listed(Side::Right, &["a.txt", "b.txt"]));
    h.select(Side::Right, "a.txt");
    h.activate("mark-all");
    let operations = h.window.operations();
    operations.test_hold_jobs();
    assert!(h.wait(&|| h.window.action_denial("restore").is_none()));
    // The notices of the two deletes are shown one after the other, and the
    // one asked about below would wait for them nearly as long as `says` does.
    h.window.operation_widgets().0.dismiss_all();
    h.activate("restore");
    assert!(h.wait(&|| operations.test_progress_window().is_some()));
    operations.test_click_progress_cancel();
    assert!(h.wait(&|| h.jobs_idle()));
    assert!(h.says("Restore cancelled · 0 of 2 items done"));
    assert!(!h.left.join("a.txt").exists());
    operations.test_release_jobs();
}

/// What was restored in the trash panel is not offered for Undo again; the
/// rest of the same delete still is.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn restored_items_leave_the_undo_history() {
    let h = Harness::new("undorestored");
    h.select(Side::Left, "a.txt");
    h.activate("mark-all");
    h.activate("delete");
    assert!(h.wait(&|| h.window.operations().test_alert().is_some()));
    let alert = h.window.operations().test_alert().unwrap();
    alert.emit_by_name::<()>("response", &[&"trash"]);
    alert.close();
    assert!(h.wait(&|| h.names(Side::Left).is_some_and(|names| names.is_empty()) && h.jobs_idle()));
    assert_eq!(h.menu_label(), "Undo moving 3 items to the trash");

    let restore = |name: &str| {
        h.select(Side::Right, name);
        assert!(h.wait(&|| h.window.action_denial("restore").is_none()));
        h.activate("restore");
        assert!(h.wait(&|| h.left.join(name).exists() && h.jobs_idle()));
    };
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.activate("show-trash");
    assert!(h.listed(Side::Right, &["a.txt", "b.txt", "c.txt"]));
    restore("b.txt");
    // The restore itself is told once, then the delete is offered without it.
    h.activate("undo");
    assert_eq!(h.menu_label(), "Undo moving 2 items to the trash");
    assert!(h.listed(Side::Right, &["a.txt", "c.txt"]));
    restore("a.txt");
    restore("c.txt");
    h.activate("undo");
    assert_eq!(h.menu_label(), "Undo");
    assert!(h.wait(&|| !h.undo_enabled()));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_undo_button_of_a_move_message_moves_the_file_back() {
    let h = Harness::new("undobuttonmove");
    h.move_across("a.txt");
    let button = h.undo_button();
    button.emit_clicked();
    assert!(
        h.wait(&|| h.left.join("a.txt").exists() && !h.right.join("a.txt").exists()),
        "moved back"
    );
    assert!(h.wait(&|| h.jobs_idle() && !h.undo_enabled()));
}

/// With `LCMD_SHOT_DIR` set, saves the screen in both colour schemes.
fn screenshots(name: &str) {
    let (Some(dir), Some(display)) = (
        std::env::var_os("LCMD_SHOT_DIR"),
        std::env::var_os("DISPLAY"),
    ) else {
        return;
    };
    for (scheme, suffix) in [
        (adw::ColorScheme::ForceLight, "light"),
        (adw::ColorScheme::ForceDark, "dark"),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        pump(1, &|| false);
        let status = std::process::Command::new("import")
            .arg("-display")
            .arg(&display)
            .args(["-window", "root"])
            .arg(std::path::Path::new(&dir).join(format!("{name}-{suffix}.png")))
            .status()
            .expect("import");
        assert!(status.success(), "screenshot failed");
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_rename_in_the_list_says_so_and_its_undo_button_takes_it_back() {
    let h = Harness::new("undobuttonrename");
    for (key, new) in [("F2", "new.txt"), ("Shift_L+F6", "other.txt")] {
        h.select(Side::Left, "b.txt");
        h.press(&[key]);
        assert!(h.wait(&|| h.window.panel(Side::Left).editing_name_cell().is_some()));
        let editor = h.window.panel(Side::Left).editing_name_cell().unwrap();
        editor.set_text(new);
        h.press(&["Return"]);
        assert!(h.wait(&|| h.left.join(new).exists() && h.jobs_idle()));
        assert!(h.says("Renamed · 1 item"), "{key}");
        if key == "F2" {
            screenshots("rename-message");
        }
        let button = h.undo_button();
        button.emit_clicked();
        assert!(
            h.wait(&|| h.left.join("b.txt").exists() && !h.left.join(new).exists()),
            "{key}: taken back"
        );
        // The message of the undo, so that the next one is not queued behind it.
        assert!(h.says("Rename undone · 1 item"), "{key}");
        assert!(h.wait(&|| h.jobs_idle() && h.listed(Side::Left, &["a.txt", "b.txt", "c.txt"])));
        h.dismiss_toasts();
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_rename_in_the_list_that_changes_nothing_says_nothing() {
    let h = Harness::new("undorenamesame");
    h.select(Side::Left, "b.txt");
    h.press(&["F2"]);
    assert!(h.wait(&|| h.window.panel(Side::Left).editing_name_cell().is_some()));
    h.press(&["Return"]);
    assert!(h.wait(&|| h.window.panel(Side::Left).editing_name_cell().is_none()));
    pump(1, &|| false);
    assert!(h.jobs_idle() && !h.undo_enabled());
    assert!(h.toast_button("Undo").is_none());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_undo_button_of_a_rename_message_never_undoes_a_later_operation() {
    let h = Harness::new("undorenametrash");
    h.select(Side::Left, "a.txt");
    h.press(&["F2"]);
    assert!(h.wait(&|| h.window.panel(Side::Left).editing_name_cell().is_some()));
    let editor = h.window.panel(Side::Left).editing_name_cell().unwrap();
    editor.set_text("d.txt");
    h.press(&["Return"]);
    assert!(h.wait(&|| h.left.join("d.txt").exists() && h.jobs_idle()));
    let button = h.undo_button();
    // Not a rename: its message waits and does not replace that of the rename.
    h.trash("b.txt");
    assert!(h.says("Renamed · 1 item"));
    button.emit_clicked();
    assert!(h.says("Not undone: there are newer operations. Undo those first"));
    assert!(h.left.join("d.txt").exists() && !h.left.join("b.txt").exists());
    assert_eq!(h.window.operations().test_undo_items(), Some(1));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn renames_in_a_row_leave_one_message_for_the_last_one() {
    let h = Harness::new("undorenamerow");
    h.select(Side::Left, "a.txt");
    h.press(&["F2"]);
    let mut shown = None;
    for (new, key) in [("a1.txt", "Down"), ("b1.txt", "Down"), ("c1.txt", "Return")] {
        assert!(h.wait(&|| h.window.panel(Side::Left).editing_name_cell().is_some()));
        let editor = h.window.panel(Side::Left).editing_name_cell().unwrap();
        editor.set_text(new);
        h.press(&[key]);
        assert!(
            h.wait(&|| h.left.join(new).exists() && h.jobs_idle()),
            "{new}"
        );
        // Every message replaces the one before, which has the same text.
        assert!(
            h.wait(&|| {
                h.toast_button("Undo")
                    .is_some_and(|button| shown.as_ref() != Some(&button))
            }),
            "the message about {new}"
        );
        shown = h.toast_button("Undo");
    }
    assert!(h.says("Renamed · 1 item"));
    // The message shown is that of the last rename.
    h.undo_button().emit_clicked();
    assert!(h.wait(&|| h.left.join("c.txt").exists() && h.jobs_idle()));
    assert!(h.left.join("a1.txt").exists() && h.left.join("b1.txt").exists());
    // No older message waits behind it: after the one of the undo is closed,
    // none comes.
    assert!(h.says("Rename undone · 1 item"));
    h.close_shown_toast();
    assert!(!h.shows("Renamed · 1 item"), "an older message was waiting");
    // Ctrl+Z still goes back through all of them.
    for name in ["b.txt", "a.txt"] {
        assert!(h.wait(&|| h.jobs_idle()));
        h.select(Side::Left, "c.txt");
        h.press(&["Control_L+z"]);
        assert!(
            h.wait(&|| h.left.join(name).exists() && h.jobs_idle()),
            "{name}"
        );
    }
    assert!(h.wait(&|| !h.undo_enabled()));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_undo_button_never_undoes_a_later_operation() {
    let h = Harness::new("undobuttonlater");
    h.move_across("a.txt");
    let button = h.undo_button();
    h.trash("b.txt");
    button.emit_clicked();
    assert!(h.says("Not undone: there are newer operations. Undo those first"));
    pump(1, &|| false);
    assert!(h.jobs_idle());
    assert!(h.right.join("a.txt").exists() && !h.left.join("b.txt").exists());
    assert_eq!(h.window.operations().test_undo_items(), Some(1));
    assert_eq!(h.menu_label(), "Undo moving 1 item to the trash");
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_undo_button_says_whether_the_operation_was_undone() {
    let h = Harness::new("undobuttongone");
    // What the button of the message of a job does, long after the message.
    let press = |entry: u64| {
        h.dismiss_toasts();
        h.window.operations().undo_entry(entry);
    };
    let last = || h.window.operations().journal_last_id().expect("an entry");
    h.move_across("a.txt");
    let entry = last();
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.left.join("a.txt").exists() && h.jobs_idle() && !h.undo_enabled()));
    press(entry);
    assert!(h.says("This is undone already"));

    h.move_across("b.txt");
    let entry = last();
    // Another program changes it: the step is dropped, not undone.
    std::fs::write(h.right.join("b.txt"), "changed since").unwrap();
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.jobs_idle() && !h.undo_enabled()));
    press(entry);
    assert!(h.says("This can no longer be undone"));
    assert!(h.right.join("b.txt").exists());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_undo_button_of_a_trash_message_restores_the_item() {
    let h = Harness::new("undobuttontrash");
    h.trash("a.txt");
    h.undo_button().emit_clicked();
    assert!(h.wait(&|| h.left.join("a.txt").exists() && h.jobs_idle()));
}

impl Harness {
    /// Removes the one bookmark, as Preferences does.
    fn remove_bookmark(&self) {
        let bookmarks = vec![lcmd_core::BookmarkConfig {
            location: "/tmp".to_owned(),
            label: "Temp".to_owned(),
        }];
        self.window
            .save_config_setting("places.bookmarks", &bookmarks)
            .unwrap();
        self.window.remove_entry(None, |config| {
            lcmd_core::removal::remove_bookmark(config, 0)
        });
        assert_eq!(self.bookmarks(), 0);
    }

    fn bookmarks(&self) -> usize {
        self.window.config_snapshot().places.bookmarks.len()
    }

    /// F2: b.txt becomes new.txt.
    fn rename_b(&self) {
        self.select(Side::Left, "b.txt");
        self.press(&["F2"]);
        assert!(self.wait(&|| self.window.panel(Side::Left).editing_name_cell().is_some()));
        self.press(&["n", "e", "w", "Return"]);
        assert!(self.wait(&|| self.left.join("new.txt").exists() && self.jobs_idle()));
        assert!(self.wait(&|| self.menu_label() == "Undo rename of 1 item"));
        self.select(Side::Left, "new.txt");
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn ctrl_z_undoes_a_rename_made_after_a_removal_first() {
    let h = Harness::new("undonewer");
    // A removal alone is something to undo, for the menu too.
    h.remove_bookmark();
    assert!(h.undo_enabled());
    assert_eq!(h.menu_label(), "Undo");

    h.rename_b();
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.left.join("b.txt").exists() && h.jobs_idle()));
    assert_eq!(h.bookmarks(), 0, "the removal is older than the rename");
    assert!(h.wait(&|| h.menu_label() == "Undo" && h.undo_enabled()));
    h.select(Side::Left, "b.txt");
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.bookmarks() == 1));
    assert!(h.wait(&|| !h.undo_enabled()));

    // The button of the toast takes back what it names, whatever came later.
    h.remove_bookmark();
    h.rename_b();
    let toast = h.window.removal_toast().expect("still offered");
    toast.emit_by_name::<()>("button-clicked", &[]);
    assert!(h.wait(&|| h.bookmarks() == 1));
    assert!(h.left.join("new.txt").exists());
    assert_eq!(h.menu_label(), "Undo rename of 1 item");
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn ctrl_z_undoes_a_removal_made_after_a_rename_first() {
    let h = Harness::new("undoolder");
    h.rename_b();
    h.remove_bookmark();
    assert_eq!(h.menu_label(), "Undo");
    // The command of the menu and the palette goes the way of the key.
    h.activate("undo");
    assert!(h.wait(&|| h.bookmarks() == 1));
    assert!(h.left.join("new.txt").exists());
    assert!(h.wait(&|| h.menu_label() == "Undo rename of 1 item"));
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.left.join("b.txt").exists() && h.jobs_idle()));

    h.rename_b();
    h.remove_bookmark();
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.bookmarks() == 1));
    assert!(h.left.join("new.txt").exists());
    h.press(&["Control_L+z"]);
    assert!(h.wait(&|| h.left.join("b.txt").exists() && h.jobs_idle()));
}
