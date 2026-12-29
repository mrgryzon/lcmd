//! GUI tests: in-window dialogs take keyboard focus from the panels.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    left: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// A freshly started window whose session said `active` was active.
    fn new(id: &str, active: Side) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = directory.join("left");
        let right = directory.join("right");
        for (root, tag) in [(&left, "l"), (&right, "r")] {
            std::fs::create_dir_all(root.join("aaa")).unwrap();
            std::fs::write(root.join("aaa").join(format!("inner-{tag}.txt")), "x").unwrap();
            std::fs::write(root.join("zzz.txt"), "x").unwrap();
        }
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let mut state = AppState::new(Location::local(&left), Location::local(&right));
        state.active = active;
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
            left,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("both listings", &|| {
            [Side::Left, Side::Right]
                .iter()
                .all(|side| harness.window.panel(*side).entries().len() >= 2)
        });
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

    /// Real XTEST keys; nothing is focused or activated by the test itself.
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("send keys");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    /// The widget with keyboard focus, described for failure messages.
    fn focus_description(&self) -> String {
        match gtk::prelude::GtkWindowExt::focus(&self.window) {
            Some(widget) => format!("{} ({})", widget.type_().name(), widget.css_name()),
            None => "nothing".to_owned(),
        }
    }

    fn dialog(&self) -> Option<libadwaita::Dialog> {
        adw::prelude::AdwApplicationWindowExt::visible_dialog(&self.window)
    }

    /// True when the focused widget is inside the visible dialog.
    fn dialog_has_focus(&self) -> bool {
        let (Some(dialog), Some(focus)) = (
            self.dialog(),
            gtk::prelude::GtkWindowExt::focus(&self.window),
        ) else {
            return false;
        };
        let dialog: gtk::Widget = dialog.upcast();
        focus == dialog || focus.is_ancestor(&dialog)
    }

    /// True when the list of the panel `side` has the focus.
    fn panel_has_focus(&self, side: Side) -> bool {
        gtk::prelude::GtkWindowExt::focus(&self.window).is_some_and(|focus| {
            let view: gtk::Widget = self.window.panel(side).view().upcast();
            let grid: gtk::Widget = self.window.panel(side).grid().upcast();
            focus == view || focus == grid || focus.is_ancestor(&view) || focus.is_ancestor(&grid)
        })
    }

    /// Asserts that a dialog is open and holds focus, and that Tab stays in
    /// it and Escape closes it without the panel having seen any key.
    fn assert_dialog_takes_keys(&self, what: &str) {
        self.wait(&format!("{what} dialog"), &|| self.dialog().is_some());
        // The dialog takes the focus a moment after it is shown.
        Self::pump(Duration::from_millis(500));
        assert!(
            self.dialog_has_focus(),
            "{what}: focus is on {} instead of in the dialog",
            self.focus_description()
        );
        let active = self.window.active();
        let cursor = self
            .window
            .panel(active)
            .selected_entry()
            .map(|e| e.name.clone());
        self.press(&["Tab"]);
        assert_eq!(
            self.window.active(),
            active,
            "{what}: Tab reached the panel"
        );
        assert!(
            self.dialog_has_focus(),
            "{what}: Tab moved focus to {}",
            self.focus_description()
        );
        self.press(&["Down"]);
        assert_eq!(
            self.window
                .panel(active)
                .selected_entry()
                .map(|e| e.name.clone()),
            cursor,
            "{what}: Down moved the panel cursor"
        );
        self.press(&["Escape"]);
        assert!(
            self.dialog().is_none(),
            "{what}: Escape did not close the dialog"
        );
        assert_eq!(self.window.active(), active);
        self.wait("panel focus after the dialog", &|| {
            self.panel_has_focus(active)
        });
    }
}

use libadwaita as adw;

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn delete_confirmation_takes_keyboard_focus() {
    let harness = Harness::new("dialogfocusdelete", Side::Left);
    harness.press(&["Down"]);
    harness.press(&["F8"]);
    assert_eq!(
        harness.dialog().map(|d| d.type_().name()),
        Some("LcmdQuestionDialog")
    );
    harness.assert_dialog_takes_keys("delete confirmation");
    assert!(harness.left.join("aaa").exists());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn delete_confirmation_enter_acts_on_the_dialog() {
    let harness = Harness::new("dialogfocusenter", Side::Left);
    harness.wait("focus in the panel", &|| {
        harness.panel_has_focus(Side::Left)
    });
    harness.press(&["Down", "Down"]);
    harness.wait("the cursor on zzz.txt", &|| {
        harness
            .window
            .panel(Side::Left)
            .selected_entry()
            .is_some_and(|entry| entry.name == "zzz.txt")
    });
    harness.press(&["F8"]);
    harness.wait("focus in the dialog", &|| harness.dialog_has_focus());
    // Enter activates the default response (trash, or permanent when the
    // test machine has no trash); either way the file goes and the dialog closes.
    harness.press(&["Return"]);
    harness.wait("file deleted", &|| !harness.left.join("zzz.txt").exists());
    assert!(harness.dialog().is_none());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn connect_dialog_takes_keyboard_focus() {
    let harness = Harness::new("dialogfocusconnect", Side::Left);
    crate::network::present(&harness.window, Side::Left, None);
    harness.assert_dialog_takes_keys("connect to server");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn make_directory_dialog_takes_keyboard_focus() {
    let harness = Harness::new("dialogfocusmkdir", Side::Left);
    harness.press(&["F7"]);
    harness.assert_dialog_takes_keys("new folder");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn properties_dialog_takes_keyboard_focus() {
    let harness = Harness::new("dialogfocusprops", Side::Left);
    harness.press(&["Down"]);
    harness.press(&["Alt_L+Return"]);
    harness.assert_dialog_takes_keys("properties");
}

/// The first widget below `root` that matches `wanted`.
fn find(root: &gtk::Widget, wanted: &dyn Fn(&gtk::Widget) -> bool) -> Option<gtk::Widget> {
    if wanted(root) {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(found) = find(&current, wanted) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

impl Harness {
    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
    }

    fn focus(&self) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(&self.window)
    }

    /// Opens the tool page `page` with `open` and returns its content and the
    /// widget that has the focus in it.
    fn open_page(&self, page: &str, open: &dyn Fn(&Self)) -> (gtk::Widget, gtk::Widget) {
        open(self);
        self.wait(&format!("the {page} page"), &|| {
            crate::window::inline_host::top_id(&self.window) == Some(page)
        });
        Self::pump(Duration::from_millis(700));
        let content = crate::window::inline_host::content(&self.window, page).unwrap();
        let focus = self.focus().expect("focus in the page");
        assert!(
            focus.is_ancestor(&content),
            "{page}: opened with the focus on {}",
            self.focus_description()
        );
        (content, focus)
    }

    /// Closes the question over a tool page with Escape.
    fn escape_question(&self) {
        self.wait("a question", &|| self.dialog().is_some());
        Self::pump(Duration::from_millis(500));
        self.press(&["Escape"]);
        self.wait("the question closed", &|| self.dialog().is_none());
        Self::pump(Duration::from_millis(500));
    }

    fn assert_focus(&self, what: &str, widget: &gtk::Widget) {
        assert_eq!(
            self.focus().as_ref(),
            Some(widget),
            "{what}: focus is on {} instead of the {}",
            self.focus_description(),
            widget.type_().name()
        );
    }

    /// Presents a question on the window: no command asks one everywhere
    /// without doing something too.
    fn ask(&self) {
        let dialog = crate::dialogs::question_dialog::QuestionDialog::new(
            Some("A question"),
            Some("Nothing happens whatever the answer."),
        );
        dialog.add_response("close", "Close");
        dialog.set_default_response(Some("close"));
        dialog.set_close_response("close");
        adw::prelude::AdwDialogExt::present(&dialog, Some(&self.window));
    }

    /// A question opened from the page gives the focus back to the widget that
    /// had it; when that widget is gone, to another one of the page. Never to a
    /// panel behind the page.
    fn page_keeps_focus(&self, page: &str, open: &dyn Fn(&Self)) {
        let (content, focus) = self.open_page(page, open);
        self.ask();
        self.escape_question();
        self.assert_focus(page, &focus);

        // Another widget of the page, which goes away while the question is
        // open.
        let other = find(&content, &|widget| {
            !widget.is::<gtk::Text>()
                && !widget.is::<gtk::Paned>()
                && !widget.is::<gtk::Entry>()
                && widget.is_mapped()
                && widget.is_sensitive()
                && widget.is_focusable()
                && *widget != focus
                && widget.grab_focus()
        })
        .expect("another widget in the page");
        let focus = other;
        self.ask();
        self.wait("a question", &|| self.dialog().is_some());
        focus.set_visible(false);
        self.escape_question();
        let now = self.focus().expect("focus after the widget went");
        assert!(
            now != focus && now.is_ancestor(&content) && now.is_mapped(),
            "{page}: with its widget gone the focus is on {}",
            self.focus_description()
        );
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn search_page_takes_the_focus_back_after_a_question() {
    let harness = Harness::new("pagefocussearch", Side::Left);
    harness.page_keeps_focus("search", &|h| h.activate("file-search"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn sync_page_takes_the_focus_back_after_a_question() {
    let harness = Harness::new("pagefocussync", Side::Left);
    harness.page_keeps_focus("sync", &|h| h.activate("synchronize"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn multi_rename_page_takes_the_focus_back_after_a_question() {
    let harness = Harness::new("pagefocusrename", Side::Left);
    harness.press(&["Down"]);
    harness.page_keeps_focus("multi-rename", &|h| h.activate("multi-rename"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn viewer_page_takes_the_focus_back_after_a_question() {
    let harness = Harness::new("pagefocusviewer", Side::Left);
    harness.press(&["Down", "Down"]);
    harness.page_keeps_focus("viewer", &|h| h.activate("view"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn compare_page_takes_the_focus_back_after_a_question() {
    let harness = Harness::new("pagefocuscompare", Side::Left);
    harness.press(&["Down", "Down"]);
    harness.page_keeps_focus("compare-files", &|h| h.activate("compare"));
}

/// The path the audit found, with real keys: Preferences > Toolbar > "Restore
/// default buttons", Return, Escape.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn preferences_page_takes_the_focus_back_after_a_question() {
    let harness = Harness::new("pagefocusprefs", Side::Left);
    harness.activate("preferences");
    harness.wait("the page", &|| {
        crate::window::inline_host::top_id(&harness.window) == Some("preferences")
    });
    let content =
        crate::window::inline_host::content(&harness.window, "preferences").expect("content");
    let row = find(&content, &|widget| {
        widget.is::<gtk::ListBoxRow>()
            && find(widget, &|child| {
                child
                    .downcast_ref::<gtk::Label>()
                    .is_some_and(|label| label.label() == "Toolbar")
            })
            .is_some()
    })
    .expect("the Toolbar entry");
    row.activate();
    let reset = || {
        find(&content, &|widget| widget.widget_name() == "toolbar-reset")
            .filter(gtk::prelude::WidgetExt::is_mapped)
    };
    harness.wait("the Toolbar page", &|| reset().is_some());
    Harness::pump(Duration::from_millis(500));
    let reset = reset().unwrap();
    assert!(reset.grab_focus());
    harness.press(&["Return"]);
    harness.escape_question();
    harness.assert_focus("preferences", &reset);
}

/// Closing Preferences leaves the keyboard focus on the cursor row, however
/// they were opened and whatever they changed.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn closing_preferences_keeps_the_focus_on_the_cursor_row() {
    let harness = Harness::new("prefscursorrow", Side::Left);
    for name in ["b.txt", "c.txt", "d.txt"] {
        std::fs::write(harness.left.join(name), "x").unwrap();
    }
    harness.window.dispatch(lcmd_core::Msg::Refresh);
    harness.wait("the new files", &|| {
        harness.window.panel(Side::Left).entries().len() >= 5
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Down", "Down", "Down"]);

    let focused_name = || {
        let focus = gtk::prelude::GtkWindowExt::focus(&harness.window)?;
        let mut names = Vec::new();
        labels(&focus, &mut names);
        Some(names.join(" "))
    };
    let check = |what: &str| {
        Harness::pump(Duration::from_millis(700));
        let cursor = harness
            .window
            .panel(Side::Left)
            .selected_entry()
            .expect("a cursor entry")
            .name
            .clone();
        let cursor = cursor.to_string_lossy().into_owned();
        let stem = cursor.split('.').next().unwrap().to_owned();
        let focused = focused_name().unwrap_or_default();
        assert!(
            focused
                .split_whitespace()
                .any(|word| word.starts_with(&stem))
                && !focused.contains("aaa")
                && !focused.contains("zzz"),
            "{what}: focus is on {focused:?} ({}), cursor on {cursor:?}",
            harness.focus_description()
        );
    };
    check("before");

    let open = || {
        harness.wait("the page", &|| {
            crate::window::inline_host::top_id(&harness.window) == Some("preferences")
        });
        Harness::pump(Duration::from_millis(500));
    };
    let close = || {
        harness.press(&["Escape"]);
        harness.wait("the page closed", &|| {
            crate::window::inline_host::top_id(&harness.window).is_none()
        });
    };

    harness.press(&["Control_L+comma"]);
    open();
    close();
    check("opened with the shortcut");

    harness.window.main_menu_button().popup();
    Harness::pump(Duration::from_millis(500));
    harness.activate("preferences");
    harness.window.main_menu_button().popdown();
    open();
    close();
    check("opened from the main menu");

    harness.press(&["Control_L+comma"]);
    open();
    harness
        .window
        .save_config_setting("general.show_parent_entry", &false)
        .unwrap();
    Harness::pump(Duration::from_millis(500));
    close();
    check("after a setting changed the list");

    harness.press(&["Control_L+comma"]);
    open();
    for name in ["aaa1.log", "b.txt", "c.txt", "d.txt", "zzz.txt"] {
        std::fs::write(harness.left.join(name), "changed").unwrap();
    }
    harness.window.dispatch(lcmd_core::Msg::Refresh);
    Harness::pump(Duration::from_secs(1));
    close();
    check("after the folder was read again");

    // The same with Preferences as a dialog.
    harness
        .window
        .save_config_setting("tool_windows.preferences", &"separate_window")
        .unwrap();
    harness.press(&["Control_L+comma"]);
    harness.wait("the dialog", &|| harness.dialog().is_some());
    Harness::pump(Duration::from_millis(500));
    for name in ["aaa2.log", "b.txt", "c.txt", "d.txt", "zzz.txt"] {
        std::fs::write(harness.left.join(name), "changed again").unwrap();
    }
    harness.window.dispatch(lcmd_core::Msg::Refresh);
    Harness::pump(Duration::from_secs(1));
    harness.press(&["Escape"]);
    harness.wait("the dialog closed", &|| harness.dialog().is_none());
    check("after a dialog");
}

fn labels(widget: &gtk::Widget, into: &mut Vec<String>) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        into.push(label.text().to_string());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        labels(&current, into);
        child = current.next_sibling();
    }
}
