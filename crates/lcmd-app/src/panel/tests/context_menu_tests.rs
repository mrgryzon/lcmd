//! GUI tests of the panel context menu: right click in every view, marks, the
//! empty-space folder menu, the keyboard command, clipboard use and the policy.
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
use lcmd_core::{AppState, ConfigStore, Entry, Location, Msg, Side};
use libadwaita::prelude::*;

use crate::i18n::gettext;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    left: PathBuf,
    right: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        Self::with_config(id, &std::env::var("LCMD_TEST_CONFIG").unwrap_or_default())
    }

    fn with_config(id: &str, config: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        for dir in [&left, &right] {
            std::fs::create_dir_all(dir.join("aaa")).unwrap();
        }
        for name in ["bbb.txt", "ccc.txt", "zzz.txt"] {
            std::fs::write(left.join(name), name).unwrap();
        }
        std::fs::write(right.join("ddd.txt"), "ddd").unwrap();
        crate::tests::test_input::write_zip(
            &left.join("test.zip"),
            &[("guide.txt", "hello"), ("docs/inner.txt", "x")],
        );
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config").join("lcmd.toml"), config).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let state = AppState::new(Location::local(&left), Location::local(&right));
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
            root,
            left,
            right,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("both listings and infos", &|| {
            [Side::Left, Side::Right].iter().all(|side| {
                harness.window.panel(*side).entries().len() >= 2
                    && harness.window.panel_fs_info(*side).is_some()
            })
        });
        harness.window.panel(Side::Left).focus_list();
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

    /// Real XTEST keys.
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn entry(&self, side: Side, name: &str) -> Entry {
        self.wait(&format!("{name} listed"), &|| {
            self.window
                .panel(side)
                .entries()
                .iter()
                .any(|entry| entry.name == name)
        });
        self.window
            .panel(side)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| (**entry).clone())
            .unwrap()
    }

    /// A real right click: the secondary-button gesture of the row that shows
    /// `name`. Returns the pointer position used, in the row's coordinates.
    fn right_click(&self, side: Side, name: &str) -> (f64, f64) {
        let entry = self.entry(side, name);
        let panel = self.window.panel(side);
        self.wait(&format!("row of {name} realised"), &|| {
            panel.name_cell_widget(&entry.key()).is_some()
        });
        let cell = panel.name_cell_widget(&entry.key()).unwrap();
        let mut row: gtk::Widget = cell.upcast();
        while !row.has_css_class("entry-row") {
            row = row.parent().expect("entry-row ancestor");
        }
        let point = (30.0, 8.0);
        Self::emit_secondary_press(&row, point);
        Self::pump(Duration::from_millis(400));
        point
    }

    fn right_click_empty(&self, side: Side) {
        let panel = self.window.panel(side);
        let list: gtk::Widget = if panel.is_brief() {
            panel.grid().upcast()
        } else {
            panel.view().upcast()
        };
        // Below the last row.
        Self::emit_secondary_press(&list, (200.0, f64::from(list.height()) - 5.0));
        Self::pump(Duration::from_millis(400));
    }

    fn emit_secondary_press(widget: &gtk::Widget, (x, y): (f64, f64)) {
        let controllers = widget.observe_controllers();
        let gesture = (0..controllers.n_items())
            .filter_map(|index| controllers.item(index).and_downcast::<gtk::GestureClick>())
            .find(|gesture| gesture.button() == 3)
            .expect("a secondary-button gesture");
        gesture.emit_by_name::<()>("pressed", &[&1i32, &x, &y]);
    }

    fn popover(&self) -> Option<gtk::PopoverMenu> {
        self.window.interactions().context_popover()
    }

    fn menu_labels(&self) -> Vec<String> {
        fn collect(model: &gio::MenuModel, out: &mut Vec<String>) {
            for index in 0..model.n_items() {
                if let Some(label) = model
                    .item_attribute_value(index, "label", None)
                    .and_then(|value| value.str().map(str::to_owned))
                {
                    out.push(label);
                }
                for kind in [gio::MENU_LINK_SECTION, gio::MENU_LINK_SUBMENU] {
                    if let Some(linked) = model.item_link(index, kind) {
                        collect(&linked, out);
                    }
                }
            }
        }
        let mut labels = Vec::new();
        if let Some(model) = self.popover().and_then(|popover| popover.menu_model()) {
            collect(&model, &mut labels);
        }
        labels
    }

    /// Activate a menu item of the open popover the way a click does: the
    /// button runs its action and the popover closes (`closed` fires).
    fn activate_item(&self, label: &str) {
        fn find(widget: &gtk::Widget, label: &str) -> Option<gtk::Widget> {
            if widget.css_name() == "modelbutton" {
                let mut texts = Vec::new();
                collect_labels(widget, &mut texts);
                if texts.iter().any(|text| text == label) {
                    return Some(widget.clone());
                }
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = find(&current, label) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        fn collect_labels(widget: &gtk::Widget, out: &mut Vec<String>) {
            if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                out.push(label.text().to_string());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                collect_labels(&current, out);
                child = current.next_sibling();
            }
        }
        let popover = self.popover().expect("an open menu");
        let button = find(popover.upcast_ref(), label)
            .unwrap_or_else(|| panic!("menu item {label}: {:?}", self.menu_labels()));
        assert!(button.is_sensitive(), "{label} is insensitive");
        button.activate();
        Self::pump(Duration::from_millis(500));
        assert!(self.popover().is_none(), "menu closed after {label}");
    }

    fn item_sensitive(&self, label: &str) -> bool {
        fn find(widget: &gtk::Widget, label: &str) -> Option<bool> {
            if widget.css_name() == "modelbutton" {
                let mut child = widget.first_child();
                let mut stack = Vec::new();
                while let Some(current) = child {
                    stack.push(current.clone());
                    child = current.next_sibling();
                }
                if stack.iter().any(|widget| {
                    widget
                        .downcast_ref::<gtk::Label>()
                        .is_some_and(|l| l.text() == label)
                }) {
                    return Some(widget.is_sensitive());
                }
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = find(&current, label) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        let popover = self.popover().expect("an open menu");
        find(popover.upcast_ref(), label).unwrap_or_else(|| panic!("no item {label}"))
    }

    fn item_labels_contain(&self, label: &str) -> bool {
        self.menu_labels().iter().any(|l| l == label)
    }

    fn mark(&self, names: &[&str]) {
        for name in names {
            let entry = self.entry(Side::Left, name);
            self.window
                .panel(Side::Left)
                .select_location(&entry.location);
            self.window.dispatch(Msg::ToggleMarkEntry(entry.key()));
        }
    }

    fn enabled(&self, action: &str) -> bool {
        self.window
            .lookup_action(action)
            .unwrap_or_else(|| panic!("no action {action}"))
            .is_enabled()
    }

    fn cursor(&self, side: Side) -> Option<String> {
        self.window
            .panel(side)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }

    fn close_menu(&self) {
        self.press(&["Escape"]);
        self.wait("menu closed", &|| self.popover().is_none());
        Self::pump(Duration::from_millis(300));
    }

    fn clipboard_text(&self) -> String {
        let result = Rc::new(RefCell::new(None));
        let sink = result.clone();
        gtk::gdk::Display::default()
            .unwrap()
            .clipboard()
            .read_text_async(None::<&gio::Cancellable>, move |text| {
                *sink.borrow_mut() = Some(text);
            });
        self.wait("clipboard text", &|| result.borrow().is_some());
        let text = result.borrow_mut().take().unwrap();
        text.unwrap()
            .map(|text| text.to_string())
            .unwrap_or_default()
    }

    fn operation_names(&self, side: Side) -> Vec<String> {
        let mut names: Vec<_> = self
            .window
            .operation_entries(side)
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn check_right_click_in_view(id: &str, view: &str) {
    let h = Harness::new(id);
    if view == "miller" {
        gio::prelude::ActionGroupExt::activate_action(&h.window, "miller", None);
        h.wait("Miller mode", &|| h.window.panel(Side::Left).is_miller());
    } else if view == "brief" {
        h.window.dispatch(Msg::SetViewMode("brief".into()));
        h.wait("Brief mode", &|| h.window.panel(Side::Left).is_brief());
    }
    // Start in the other panel so that the click has to activate this one.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    let point = h.right_click(Side::Left, "bbb.txt");
    assert_eq!(h.window.active(), Side::Left, "{view}: panel activated");
    assert_eq!(h.cursor(Side::Left).as_deref(), Some("bbb.txt"), "{view}");
    let popover = h.popover().unwrap_or_else(|| panic!("{view}: menu open"));
    let labels = h.menu_labels();
    let move_to_trash = gettext("Move to trash");
    for wanted in [
        "Open",
        "Cut",
        "Copy",
        "Copy full paths",
        "Copy names",
        "Create link…",
        "Rename",
        move_to_trash.as_str(),
        "Delete permanently",
    ] {
        assert!(
            labels.iter().any(|l| l == wanted),
            "{view}: {wanted} in {labels:?}"
        );
    }
    // At the pointer, not at the centre of the list.
    let rect = popover.pointing_to().1;
    let panel = h.window.panel(Side::Left);
    assert_eq!(popover.parent().as_ref(), Some(panel.upcast_ref()));
    assert!(rect.x() >= 20 && rect.y() > 0, "{view}: {rect:?}");
    assert!(
        f64::from(rect.x()) < f64::from(panel.width()) / 2.0,
        "{view}: {rect:?}"
    );
    let _ = point;
    // Escape closes it and the list has the focus again.
    h.close_menu();
    h.wait("focus back in the list", &|| panel.list_has_focus());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn right_click_in_full_view_opens_the_menu_for_the_row() {
    check_right_click_in_view("ctxfull", "full");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn right_click_in_brief_view_opens_the_menu_for_the_row() {
    check_right_click_in_view("ctxbrief", "brief");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn right_click_in_miller_view_opens_the_menu_for_the_row() {
    check_right_click_in_view("ctxmiller", "miller");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menu_acts_on_marked_rows_or_on_the_clicked_row_only() {
    let h = Harness::new("ctxmarks");
    for name in ["bbb.txt", "ccc.txt"] {
        let entry = h.entry(Side::Left, name);
        h.window.panel(Side::Left).select_location(&entry.location);
        h.window.dispatch(Msg::ToggleMarkEntry(entry.key()));
    }
    // A marked row: the menu acts on all marked rows.
    h.right_click(Side::Left, "bbb.txt");
    assert_eq!(h.operation_names(Side::Left), ["bbb.txt", "ccc.txt"]);
    h.close_menu();
    // An unmarked row: only that row while the menu is open; the marks stay.
    h.right_click(Side::Left, "zzz.txt");
    assert_eq!(h.cursor(Side::Left).as_deref(), Some("zzz.txt"));
    assert_eq!(h.operation_names(Side::Left), ["zzz.txt"]);
    h.close_menu();
    assert_eq!(h.operation_names(Side::Left), ["bbb.txt", "ccc.txt"]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn right_click_on_empty_space_opens_the_folder_menu() {
    let h = Harness::new("ctxempty");
    h.right_click_empty(Side::Left);
    assert!(h.popover().is_some(), "folder menu open");
    let labels = h.menu_labels();
    for wanted in [
        "New folder",
        "New file…",
        "Open terminal here",
        "Refresh",
        "Properties",
    ] {
        assert!(labels.iter().any(|l| l == wanted), "{wanted} in {labels:?}");
    }
    assert!(
        !labels
            .iter()
            .any(|l| l == "Rename" || l == "Delete permanently"),
        "{labels:?}"
    );
    h.close_menu();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn shift_f10_and_the_menu_key_open_the_menu_at_the_cursor_row() {
    let h = Harness::new("ctxkey");
    let entry = h.entry(Side::Left, "ccc.txt");
    h.window.panel(Side::Left).select_location(&entry.location);
    h.window.panel(Side::Left).focus_list();
    for key in ["Shift_L+F10", "Menu"] {
        h.press(&[key]);
        let popover = h.popover().unwrap_or_else(|| panic!("{key}: menu open"));
        assert!(h.menu_labels().iter().any(|l| l == "Rename"), "{key}");
        let rect = popover.pointing_to().1;
        let panel = h.window.panel(Side::Left);
        let cell = panel.name_cell_widget(&entry.key()).unwrap();
        let bounds = cell.compute_bounds(panel).unwrap();
        assert!(
            (f64::from(rect.y()) - f64::from(bounds.y() + bounds.height())).abs() <= 2.0,
            "{key}: {rect:?} vs {bounds:?}"
        );
        assert_eq!(h.cursor(Side::Left).as_deref(), Some("ccc.txt"));
        h.close_menu();
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn copy_then_paste_into_a_folder_item_from_the_menu() {
    let h = Harness::new("ctxpaste");
    h.right_click(Side::Left, "bbb.txt");
    gio::prelude::ActionGroupExt::activate_action(&h.window, "clipboard-copy", None);
    h.close_menu();
    // Paste into the folder item of the other panel.
    h.right_click(Side::Right, "aaa");
    assert!(h.menu_labels().iter().any(|l| l == "Paste into folder"));
    gio::prelude::ActionGroupExt::activate_action(&h.window, "context-paste-folder", None);
    h.close_menu();
    let target = h.right.join("aaa").join("bbb.txt");
    h.wait("file pasted into the folder", &|| target.exists());
    assert!(h.left.join("bbb.txt").exists(), "copy keeps the source");
    // On the empty space Paste goes into the current folder.
    h.right_click_empty(Side::Right);
    assert!(h.menu_labels().iter().any(|l| l == "Paste"));
    gio::prelude::ActionGroupExt::activate_action(&h.window, "clipboard-paste", None);
    h.close_menu();
    h.wait("file pasted into the folder", &|| {
        h.right.join("bbb.txt").exists()
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn in_a_zip_the_menu_greys_what_the_archive_does_not_allow() {
    let h = Harness::new("ctxzip");
    h.window.dispatch(Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(h.left.join("test.zip"))),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    }));
    h.wait("archive listing", &|| {
        h.window.panel_fs_info(Side::Left).is_some()
            && h.window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == "guide.txt")
    });
    // Something to paste, so that only the policy decides about Paste.
    gtk::gdk::Display::default()
        .unwrap()
        .clipboard()
        .set_text("text");
    Harness::pump(Duration::from_millis(300));
    h.right_click(Side::Left, "guide.txt");
    let labels = h.menu_labels();
    for wanted in ["Cut", "Rename", "Delete permanently"] {
        assert!(labels.iter().any(|l| l == wanted), "{wanted} in {labels:?}");
    }
    assert!(!h.enabled("clipboard-cut"));
    assert!(!h.enabled("context-rename"));
    assert!(h.enabled("clipboard-paste"), "a ZIP can be added to");
    assert!(
        h.enabled("context-delete"),
        "members of a ZIP can be deleted"
    );
    assert!(
        !h.item_labels_contain("Move to trash"),
        "an archive has no trash: {labels:?}"
    );
    // The entry that deletes for good says so, and its question offers no
    // trash where there is none.
    assert!(!h.item_labels_contain("Delete"), "{labels:?}");
    h.activate_item("Delete permanently");
    h.wait("the question", &|| h.window.visible_dialog().is_some());
    let buttons = dialog_buttons(&h.window);
    assert!(
        buttons.iter().any(|l| l == "Delete permanently"),
        "{buttons:?}"
    );
    assert!(!buttons.iter().any(|l| l == "Move to trash"), "{buttons:?}");
    h.press(&["Escape"]);
    h.wait("closed", &|| h.window.visible_dialog().is_none());
    // A folder inside can be entered, so its Open is not greyed.
    h.right_click(Side::Left, "docs");
    h.activate_item("Open");
    h.wait("inside the folder", &|| {
        h.window
            .panel(Side::Left)
            .entries()
            .iter()
            .any(|entry| entry.name == "inner.txt")
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menu_has_no_move_to_trash_while_deletions_are_permanent() {
    let h = Harness::with_config("ctxnotrash", "[general]\nuse_trash = false\n");
    h.right_click(Side::Left, "bbb.txt");
    let labels = h.menu_labels();
    assert!(h.item_labels_contain("Delete permanently"), "{labels:?}");
    assert!(!h.item_labels_contain("Move to trash"), "{labels:?}");
    h.close_menu();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menu_offers_unpack_for_archives_only() {
    let h = Harness::new("ctxunpack");
    h.right_click(Side::Left, "test.zip");
    let labels = h.menu_labels();
    let position = |wanted: &str| labels.iter().position(|label| label == wanted);
    assert!(position("Unpack…") < position("Cut"), "{labels:?}");
    assert!(position("Unpack…").is_some(), "{labels:?}");
    h.activate_item("Unpack…");
    h.wait("the unpack dialog", &|| h.window.visible_dialog().is_some());
    h.press(&["Escape"]);
    h.wait("closed", &|| h.window.visible_dialog().is_none());
    // Several marked archives are offered it too; other files are not.
    std::fs::copy(h.left.join("test.zip"), h.left.join("two.zip")).unwrap();
    h.mark(&["test.zip", "two.zip"]);
    h.right_click(Side::Left, "two.zip");
    assert!(h.item_labels_contain("Unpack…"));
    h.close_menu();
    h.right_click(Side::Left, "bbb.txt");
    assert!(!h.item_labels_contain("Unpack…"));
    h.close_menu();
}

/// The labels of the buttons of the open in-window dialog.
fn dialog_buttons(window: &LcmdWindow) -> Vec<String> {
    let mut buttons = Vec::new();
    if let Some(dialog) = window.visible_dialog() {
        collect_buttons(dialog.upcast_ref(), &mut buttons);
    }
    buttons
        .iter()
        .filter_map(|button| button.label().map(|label| label.to_string()))
        .collect()
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn paste_is_always_listed_but_insensitive_with_an_empty_clipboard() {
    let h = Harness::new("ctxpastegrey");
    if let Some(display) = gtk::gdk::Display::default() {
        let _ = display
            .clipboard()
            .set_content(None::<&gtk::gdk::ContentProvider>);
    }
    Harness::pump(Duration::from_millis(300));
    h.right_click(Side::Left, "aaa");
    let labels = h.menu_labels();
    assert!(
        labels.iter().any(|l| l == "Paste into folder"),
        "{labels:?}"
    );
    assert!(!h.item_sensitive("Paste into folder"));
    h.close_menu();
    // The keyboard command is available again once the menu is closed.
    h.wait("paste action restored", &|| h.enabled("clipboard-paste"));
    h.right_click_empty(Side::Left);
    assert!(!h.item_sensitive("Paste"));
    h.close_menu();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn paste_is_sensitive_with_text_on_the_clipboard() {
    let h = Harness::new("ctxpastetext");
    if let Some(display) = gtk::gdk::Display::default() {
        display.clipboard().set_text("pasted as a file");
    }
    Harness::pump(Duration::from_millis(300));
    h.right_click(Side::Left, "aaa");
    assert!(h.item_sensitive("Paste into folder"));
    h.close_menu();
    h.right_click_empty(Side::Left);
    assert!(h.item_sensitive("Paste"));
    h.close_menu();
}

/// Mark two rows, right click a third and run `label` through the popover:
/// only the clicked row is affected and the marks stay.
fn clicked_row_scope(id: &str, label: &str, check: &dyn Fn(&Harness)) {
    let h = Harness::new(id);
    h.mark(&["bbb.txt", "ccc.txt"]);
    h.right_click(Side::Left, "zzz.txt");
    assert_eq!(h.operation_names(Side::Left), ["zzz.txt"]);
    h.activate_item(label);
    h.wait("scope cleared", &|| {
        h.operation_names(Side::Left).len() == 2 || label == "Delete permanently"
    });
    check(&h);
}

fn paste_into_right(h: &Harness) {
    h.right_click_empty(Side::Right);
    h.activate_item("Paste");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menu_copy_of_an_unmarked_row_copies_only_that_row() {
    clicked_row_scope("ctxscopecopy", "Copy", &|h| {
        paste_into_right(h);
        let right = h.right.clone();
        h.wait("zzz pasted", &|| right.join("zzz.txt").exists());
        Harness::pump(Duration::from_millis(500));
        assert!(!right.join("bbb.txt").exists() && !right.join("ccc.txt").exists());
        assert_eq!(h.operation_names(Side::Left), ["bbb.txt", "ccc.txt"]);
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menu_cut_of_an_unmarked_row_moves_only_that_row() {
    clicked_row_scope("ctxscopecut", "Cut", &|h| {
        paste_into_right(h);
        let right = h.right.clone();
        h.wait("zzz moved", &|| right.join("zzz.txt").exists());
        Harness::pump(Duration::from_millis(500));
        h.wait("zzz removed from the source", &|| {
            !h.left.join("zzz.txt").exists()
        });
        assert!(h.left.join("bbb.txt").exists() && h.left.join("ccc.txt").exists());
        assert!(!right.join("bbb.txt").exists());
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menu_delete_of_an_unmarked_row_deletes_only_that_row() {
    clicked_row_scope("ctxscopedelete", "Delete permanently", &|h| {
        // The confirmation was opened by the action, after which the scope was
        // cleared: it must still delete only the clicked row.
        h.window.operations().test_confirm_delete();
        h.wait("zzz deleted", &|| !h.left.join("zzz.txt").exists());
        Harness::pump(Duration::from_millis(500));
        assert!(h.left.join("bbb.txt").exists() && h.left.join("ccc.txt").exists());
        h.wait("marks kept", &|| {
            h.operation_names(Side::Left) == ["bbb.txt", "ccc.txt"]
        });
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menu_trash_of_an_unmarked_row_asks_about_that_row_only() {
    let h = Harness::new("ctxscopetrash");
    h.mark(&["bbb.txt", "ccc.txt"]);
    h.right_click(Side::Left, "zzz.txt");
    if !h.item_labels_contain(&gettext("Move to trash")) {
        return;
    }
    h.activate_item(&gettext("Move to trash"));
    h.window.operations().test_confirm_delete();
    h.wait("zzz gone or trashed", &|| !h.left.join("zzz.txt").exists());
    Harness::pump(Duration::from_millis(500));
    assert!(h.left.join("bbb.txt").exists() && h.left.join("ccc.txt").exists());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menu_rename_of_an_unmarked_row_edits_that_row() {
    clicked_row_scope("ctxscoperename", "Rename", &|h| {
        let entry = h.entry(Side::Left, "zzz.txt");
        let cell = h
            .window
            .panel(Side::Left)
            .name_cell_widget(&entry.key())
            .unwrap();
        h.wait("inline editor on the clicked row", &|| {
            cell.visible_child_name().as_deref() == Some("editor")
        });
        h.press(&["Escape"]);
    });
}

/// The labels and entry texts of the open in-window dialog.
fn dialog_texts(window: &LcmdWindow) -> Vec<String> {
    fn walk(widget: &gtk::Widget, out: &mut Vec<String>) {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            out.push(label.text().to_string());
        }
        if let Some(editable) = widget.dynamic_cast_ref::<gtk::Editable>() {
            out.push(editable.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            walk(&current, out);
            child = current.next_sibling();
        }
    }
    let mut out = Vec::new();
    if let Some(dialog) = window.visible_dialog() {
        walk(dialog.upcast_ref(), &mut out);
    }
    out
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menu_properties_and_pack_of_an_unmarked_row_use_that_row() {
    let h = Harness::new("ctxscopeprops");
    h.mark(&["bbb.txt", "ccc.txt"]);
    h.right_click(Side::Left, "zzz.txt");
    h.activate_item("Properties");
    Harness::pump(Duration::from_millis(500));
    let texts = dialog_texts(&h.window);
    assert!(texts.iter().any(|t| t == "zzz.txt"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "bbb.txt"), "{texts:?}");
    h.press(&["Escape"]);
    h.wait("properties closed", &|| h.window.visible_dialog().is_none());
    Harness::pump(Duration::from_millis(300));
    h.right_click(Side::Left, "zzz.txt");
    h.activate_item("Pack…");
    Harness::pump(Duration::from_millis(700));
    h.wait("pack dialog", &|| pack_path().is_some());
    let path = pack_path().unwrap();
    assert!(
        path.ends_with("zzz.txt.zip") || path.contains("zzz"),
        "{path}"
    );
}

impl Harness {
    /// The focus is inside the active panel (not the menu bar).
    fn focus_in_panel(&self, side: Side) -> bool {
        let panel = self.window.panel(side);
        gtk::prelude::GtkWindowExt::focus(&self.window)
            .is_some_and(|focus| focus.is_ancestor(panel) && focus.is_mapped())
    }

    /// After a dialog opened from a menu closed: the focus is in the list and
    /// Right enters a folder, Left goes back.
    fn assert_arrows_work(&self, what: &str) {
        self.wait("dialog closed", &|| self.window.visible_dialog().is_none());
        Self::pump(Duration::from_millis(500));
        assert!(self.focus_in_panel(Side::Left), "{what}: focus in panel");
        let aaa = self.entry(Side::Left, "aaa");
        self.window.panel(Side::Left).select_location(&aaa.location);
        Self::pump(Duration::from_millis(200));
        self.press(&["Right"]);
        self.wait("entered aaa", &|| {
            self.window.location(Side::Left) == Location::local(self.left.join("aaa"))
        });
        self.press(&["Left"]);
        self.wait("back", &|| {
            self.window.location(Side::Left) == Location::local(&self.left)
        });
        assert!(
            self.focus_in_panel(Side::Left),
            "{what}: focus after arrows"
        );
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn properties_from_the_menu_closed_with_escape_keep_the_arrows_in_the_panel() {
    let h = Harness::new("ctxfocusprops");
    h.right_click(Side::Left, "zzz.txt");
    h.activate_item("Properties");
    Harness::pump(Duration::from_millis(600));
    assert!(h.window.visible_dialog().is_some());
    h.press(&["Escape"]);
    h.assert_arrows_work("properties/escape");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn properties_from_the_menu_closed_with_the_button_keep_the_arrows_in_the_panel() {
    let h = Harness::new("ctxfocusbtn");
    h.right_click(Side::Left, "zzz.txt");
    h.activate_item("Properties");
    Harness::pump(Duration::from_millis(600));
    let dialog = h.window.visible_dialog().expect("dialog");
    dialog.close();
    h.assert_arrows_work("properties/close");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cancelled_delete_from_the_menu_keeps_the_arrows_in_the_panel() {
    let h = Harness::new("ctxfocusdel");
    h.right_click(Side::Left, "zzz.txt");
    h.activate_item("Delete permanently");
    Harness::pump(Duration::from_millis(600));
    assert!(h.window.visible_dialog().is_some());
    h.press(&["Escape"]);
    h.assert_arrows_work("delete");
    assert!(h.left.join("zzz.txt").exists());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn properties_from_the_menu_key_keep_the_arrows_in_the_panel() {
    let h = Harness::new("ctxfocuskey");
    let entry = h.entry(Side::Left, "zzz.txt");
    h.window.panel(Side::Left).select_location(&entry.location);
    h.window.panel(Side::Left).focus_list();
    h.press(&["Menu"]);
    assert!(h.popover().is_some());
    h.activate_item("Properties");
    Harness::pump(Duration::from_millis(600));
    h.press(&["Escape"]);
    h.assert_arrows_work("menu key");
}

fn find_widget<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Option<T> {
    if let Some(found) = root.downcast_ref::<T>() {
        return Some(found.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(found) = find_widget::<T>(&current) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

fn collect_buttons(w: &gtk::Widget, out: &mut Vec<gtk::Button>) {
    if let Some(b) = w.downcast_ref::<gtk::Button>() {
        out.push(b.clone());
    }
    let mut c = w.first_child();
    while let Some(x) = c {
        collect_buttons(&x, out);
        c = x.next_sibling();
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn stacked_dialogs_from_the_menu_return_the_focus_when_the_last_one_closes() {
    let h = Harness::new("ctxfocusstack");
    h.right_click(Side::Left, "bbb.txt");
    h.activate_item("Properties");
    Harness::pump(Duration::from_millis(600));
    let dialog = h.window.visible_dialog().expect("editor");
    // An unapplied edit makes closing ask for a confirmation.
    let check: gtk::CheckButton = find_widget(dialog.upcast_ref()).expect("a permission check");
    check.set_active(!check.is_active());
    Harness::pump(Duration::from_millis(200));
    h.press(&["Escape"]);
    let alert = h.window.visible_dialog().expect("a question");
    assert!(alert.is::<crate::dialogs::question_dialog::QuestionDialog>());
    // Keep editing: the editor stays and the panel does not take the focus.
    h.press(&["Escape"]);
    Harness::pump(Duration::from_millis(500));
    assert!(h.window.visible_dialog().is_some());
    assert!(!h.focus_in_panel(Side::Left));
    // Discard: the last dialog closes and the panel gets the focus.
    h.press(&["Escape"]);
    let alert = h
        .window
        .visible_dialog()
        .and_downcast::<crate::dialogs::question_dialog::QuestionDialog>()
        .expect("a question");
    let mut buttons = Vec::new();
    collect_buttons(alert.upcast_ref(), &mut buttons);
    buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("Discard"))
        .expect("Discard")
        .emit_clicked();
    h.assert_arrows_work("stacked");
}

/// The text of the pack dialog's archive path field, if the dialog is open.
fn pack_path() -> Option<String> {
    fn walk(widget: &gtk::Widget) -> Option<String> {
        if widget.widget_name() == "pack-path"
            && let Some(editable) = widget.dynamic_cast_ref::<gtk::Editable>()
        {
            return Some(editable.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(found) = walk(&current) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }
    gtk::Window::list_toplevels()
        .iter()
        .find_map(|window| walk(window.upcast_ref()))
}

#[cfg(embedded_terminal)]
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn open_terminal_here_shows_and_never_hides_the_terminal() {
    let h = Harness::new("ctxterminal");
    h.window.toggle_terminal();
    h.wait("terminal shown", &|| h.window.terminal_visible());
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.right_click_empty(Side::Right);
    h.activate_item("Open terminal here");
    Harness::pump(Duration::from_millis(500));
    assert!(h.window.terminal_visible(), "still visible");
    assert_eq!(h.window.active(), Side::Right);
    // Closed terminal: the entry opens it.
    h.window.toggle_terminal();
    h.wait("terminal hidden", &|| !h.window.terminal_visible());
    h.right_click_empty(Side::Left);
    h.activate_item("Open terminal here");
    h.wait("terminal shown again", &|| h.window.terminal_visible());
}

fn screenshot(name: &str) {
    let (Some(dir), Some(display)) = (
        std::env::var_os("LCMD_SHOT_DIR"),
        std::env::var_os("DISPLAY"),
    ) else {
        return;
    };
    Harness::pump(Duration::from_millis(500));
    let status = std::process::Command::new("import")
        .arg("-display")
        .arg(display)
        .args(["-window", "root"])
        .arg(std::path::Path::new(&dir).join(name))
        .status()
        .expect("import");
    assert!(status.success(), "screenshot failed");
}

/// With `LCMD_SHOT_DIR` set, saves the open menu in both colour schemes.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn context_menu_screenshots() {
    let h = Harness::new("ctxshots");
    for (scheme, name) in [
        (libadwaita::ColorScheme::ForceLight, "light"),
        (libadwaita::ColorScheme::ForceDark, "dark"),
    ] {
        libadwaita::StyleManager::default().set_color_scheme(scheme);
        h.right_click(Side::Left, "bbb.txt");
        assert!(h.popover().is_some());
        screenshot(&format!("context-menu-{name}.png"));
        h.close_menu();
        h.right_click_empty(Side::Left);
        screenshot(&format!("context-folder-menu-{name}.png"));
        h.close_menu();
    }
}

/// "Copy names" and "Copy full paths" from the menu: the marked rows when the
/// clicked row is marked, else only the clicked row; never the whole folder.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menu_copy_names_and_paths_use_marks_or_the_clicked_row() {
    let h = Harness::new("ctxcopynames");
    // No marks: the clicked row only.
    h.right_click(Side::Left, "zzz.txt");
    h.activate_item("Copy names");
    Harness::pump(Duration::from_millis(300));
    assert_eq!(h.clipboard_text(), "zzz.txt");
    h.right_click(Side::Left, "zzz.txt");
    h.activate_item("Copy full paths");
    let zzz = h.left.join("zzz.txt");
    Harness::pump(Duration::from_millis(300));
    assert_eq!(h.clipboard_text(), zzz.to_str().unwrap());
    h.mark(&["bbb.txt", "ccc.txt"]);
    // A marked row: all marked rows.
    h.right_click(Side::Left, "bbb.txt");
    h.activate_item("Copy names");
    Harness::pump(Duration::from_millis(300));
    assert_eq!(h.clipboard_text(), "bbb.txt\nccc.txt");
    // An unmarked row while others are marked: that row only.
    h.right_click(Side::Left, "zzz.txt");
    h.activate_item("Copy names");
    Harness::pump(Duration::from_millis(300));
    assert_eq!(h.clipboard_text(), "zzz.txt");
    h.right_click(Side::Left, "zzz.txt");
    h.activate_item("Copy full paths");
    Harness::pump(Duration::from_millis(300));
    assert_eq!(h.clipboard_text(), zzz.to_str().unwrap());
}

/// The height a maximized window has on a 1280x800 screen below a top bar of
/// 32 px and above a bottom panel of 44 px.
pub(crate) const SMALL_HEIGHT: i32 = 800 - 32 - 44;

fn walk_widgets(widget: &gtk::Widget, visit: &mut dyn FnMut(&gtk::Widget)) {
    visit(widget);
    let mut child = widget.first_child();
    while let Some(current) = child {
        walk_widgets(&current, visit);
        child = current.next_sibling();
    }
}

fn natural_height(widget: &gtk::Widget) -> i32 {
    widget.measure(gtk::Orientation::Vertical, -1).1
}

/// Takes the shadow off popovers. Where the display draws shadows (Windows, and
/// a desktop with a compositor, unlike Xvfb), a popover's height counts the
/// shadow around it, which takes no room: the menu may be that much taller than
/// the screen and still shows all its entries.
pub(crate) fn drop_popover_shadows() {
    let css = gtk::CssProvider::new();
    css.load_from_string("popover > contents { box-shadow: none; }");
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().expect("a display"),
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
    );
}

/// The height the menu needs for each of its pages: the menu itself first,
/// then one for every submenu.
pub(crate) fn page_heights(popover: &gtk::PopoverMenu) -> Vec<i32> {
    let mut stack = None;
    walk_widgets(popover.upcast_ref(), &mut |widget| {
        if stack.is_none() {
            stack = widget.downcast_ref::<gtk::Stack>().cloned();
        }
    });
    let stack = stack.expect("the pages of the menu");
    let shown = stack.visible_child().expect("a page");
    // What the popover adds around a page.
    let frame = natural_height(popover.upcast_ref()) - natural_height(&shown);
    let mut heights = vec![natural_height(&shown) + frame];
    let mut child = stack.first_child();
    while let Some(current) = child {
        if current != shown {
            heights.push(natural_height(&current) + frame);
        }
        child = current.next_sibling();
    }
    heights
}

/// The label of each item of `model` and of its sections, not of its submenus.
fn own_labels(model: &gio::MenuModel, out: &mut Vec<String>) {
    for index in 0..model.n_items() {
        if let Some(label) = model
            .item_attribute_value(index, "label", None)
            .and_then(|value| value.str().map(str::to_owned))
        {
            out.push(label);
        }
        if let Some(section) = model.item_link(index, gio::MENU_LINK_SECTION) {
            own_labels(&section, out);
        }
    }
}

/// The submenu `label` below `model`.
fn submenu_of(model: &gio::MenuModel, label: &str) -> Option<gio::MenuModel> {
    for index in 0..model.n_items() {
        let own = model
            .item_attribute_value(index, "label", None)
            .and_then(|value| value.str().map(str::to_owned));
        if let Some(submenu) = model.item_link(index, gio::MENU_LINK_SUBMENU) {
            if own.as_deref() == Some(label) {
                return Some(submenu);
            }
            if let Some(found) = submenu_of(&submenu, label) {
                return Some(found);
            }
        }
        if let Some(found) = model
            .item_link(index, gio::MENU_LINK_SECTION)
            .and_then(|section| submenu_of(&section, label))
        {
            return Some(found);
        }
    }
    None
}

impl Harness {
    /// The window of a small screen, with more files than fit in it.
    fn small_screen(id: &str) -> Self {
        let h = Self::new(id);
        drop_popover_shadows();
        for index in 0..60 {
            std::fs::write(h.left.join(format!("m{index:02}.txt")), "x").unwrap();
        }
        // "arc.zip" is on the screen without scrolling.
        for copy in ["arc.zip", "two.zip"] {
            std::fs::copy(h.left.join("test.zip"), h.left.join(copy)).unwrap();
        }
        h.window.set_default_size(1280, SMALL_HEIGHT);
        h.window.dispatch(Msg::Refresh);
        h.wait("the files", &|| {
            h.window.panel(Side::Left).entries().len() > 60
        });
        Self::pump(Duration::from_millis(500));
        h
    }

    /// The room the menu of the middle row of the list has: what is above or
    /// below that row, and at most half of the window.
    fn room_at_the_middle_row(&self) -> i32 {
        let mut rows = Vec::new();
        walk_widgets(self.window.panel(Side::Left).upcast_ref(), &mut |widget| {
            if widget.has_css_class("entry-row")
                && widget.is_mapped()
                && let Some(bounds) = widget.compute_bounds(&self.window)
                && bounds.height() > 0.0
                && bounds.y() + bounds.height() <= self.window.view_height()
            {
                rows.push((bounds.y(), bounds.height()));
            }
        });
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert!(rows.len() > 10, "rows: {rows:?}");
        let (top, height) = rows[rows.len() / 2];
        #[allow(clippy::cast_possible_truncation)]
        let room = top.max(self.window.view_height() - top - height) as i32;
        room.min(SMALL_HEIGHT / 2)
    }

    /// [`page_heights`] of the open menu.
    fn page_heights(&self) -> Vec<i32> {
        page_heights(&self.popover().expect("an open menu"))
    }

    /// Shows the submenu `label` of the open menu.
    fn open_submenu(&self, label: &str) {
        let popover = self.popover().expect("an open menu");
        let mut button = None;
        walk_widgets(popover.upcast_ref(), &mut |widget| {
            if button.is_none() && widget.css_name() == "modelbutton" {
                let mut found = false;
                walk_widgets(widget, &mut |inner| {
                    found |= inner
                        .downcast_ref::<gtk::Label>()
                        .is_some_and(|text| text.text() == label);
                });
                if found {
                    button = Some(widget.clone());
                }
            }
        });
        assert!(button.expect("the submenu").activate());
        Self::pump(Duration::from_millis(500));
    }

    /// Opens the menu of `name` and checks that it and its submenus fit.
    fn assert_menu_fits(&self, name: &str, what: &str, language: &str) {
        self.right_click(Side::Left, name);
        let room = self.room_at_the_middle_row();
        let heights = self.page_heights();
        {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "menu {language} {what}: room {room}, pages {heights:?}"
            );
        }
        assert!(
            heights.iter().all(|height| *height <= room),
            "{language} {what}: {heights:?} in {room}"
        );
    }

    fn menu_model(&self) -> gio::MenuModel {
        self.popover()
            .and_then(|popover| popover.menu_model())
            .expect("an open menu")
    }
}

/// The height of the window's content, without the frame of its decoration.
trait ViewHeight {
    fn view_height(&self) -> f32;
}

impl ViewHeight for LcmdWindow {
    fn view_height(&self) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let height = self.height() as f32;
        height
    }
}

/// The menus of the items of a small screen, in the language of this process.
/// The labels of the main menu that name a panel are in the language of the
/// program, side by side and one above the other.
fn check_panel_menu_labels(window: &LcmdWindow, language: &str) {
    fn collect(model: &gio::MenuModel, out: &mut Vec<String>) {
        own_labels(model, out);
        for index in 0..model.n_items() {
            for link in [gio::MENU_LINK_SUBMENU, gio::MENU_LINK_SECTION] {
                if let Some(child) = model.item_link(index, link) {
                    collect(&child, out);
                }
            }
        }
    }
    let menu = gtk::subclass::prelude::ObjectSubclassIsExt::imp(window)
        .main_menu_button
        .menu_model()
        .unwrap();
    for (orientation, english) in [
        (
            gtk::Orientation::Vertical,
            ["Top", "Bottom", "Show only top", "Show only bottom"],
        ),
        (
            gtk::Orientation::Horizontal,
            ["Left", "Right", "Show only left", "Show only right"],
        ),
    ] {
        lcmd_app::command_surfaces::update_panel_menu_labels(&menu, orientation);
        let mut labels = Vec::new();
        collect(&menu, &mut labels);
        for label in english {
            assert!(labels.contains(&gettext(label)), "{language}: {label}");
            assert_eq!(
                labels.iter().any(|shown| shown == label),
                language == "en",
                "{language}: {label}"
            );
        }
    }
    lcmd_app::command_surfaces::update_panel_menu_labels(&menu, window.panels_orientation());
}

fn check_menus_fit(language: &str) {
    // The longest menu: with the entry that only Windows has.
    lcmd_app::command_surfaces::offer_system_menu_for_test();
    let h = Harness::small_screen("ctxfit");
    check_panel_menu_labels(&h.window, language);
    let shots = |name: &str| {
        for (scheme, suffix) in [
            (libadwaita::ColorScheme::ForceLight, "light"),
            (libadwaita::ColorScheme::ForceDark, "dark"),
        ] {
            libadwaita::StyleManager::default().set_color_scheme(scheme);
            screenshot(&format!("menu-{language}-{name}-{suffix}.png"));
        }
    };
    let more = crate::i18n::pgettext("context menu", "More");
    // A file and an archive: what is at the top, and that the rest is there.
    for (name, what) in [("bbb.txt", "file"), ("arc.zip", "zip"), ("aaa", "folder")] {
        h.assert_menu_fits(name, what, language);
        shots(what);
        h.open_submenu(&more);
        shots(&format!("{what}-more"));
        h.close_menu();
    }
    // In the middle of the list, as far as the screenshot goes.
    h.assert_menu_fits("m04.txt", "row in the middle", language);
    shots("middle-row");
    h.close_menu();
    h.mark(&["bbb.txt", "arc.zip", "two.zip"]);
    h.assert_menu_fits("arc.zip", "several marked", language);
    h.close_menu();
    h.window.dispatch(Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(h.left.join("test.zip"))),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    }));
    h.wait("archive listing", &|| {
        h.window
            .panel(Side::Left)
            .entries()
            .iter()
            .any(|entry| entry.name == "guide.txt")
    });
    h.right_click(Side::Left, "guide.txt");
    assert!(
        h.page_heights()
            .iter()
            .all(|height| *height <= SMALL_HEIGHT / 2),
        "{language} in an archive: {:?}",
        h.page_heights()
    );
    shots("in-zip");
    h.close_menu();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menus_fit_a_small_screen() {
    check_menus_fit("en");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menus_fit_a_small_screen_in_german_and_polish() {
    const CHILD: &str = "LCMD_TEST_MENU_LANGUAGE";
    let module = module_path!().split_once("::").expect("crate name").1;
    let name = format!("{module}::menus_fit_a_small_screen_in_german_and_polish");
    if let Ok(language) = std::env::var(CHILD) {
        let dir = crate::i18n::locale_dir().expect("catalogs");
        assert_eq!(crate::i18n::init_with(Some(&dir), &language), None);
        check_menus_fit(&language);
        assert_ne!(crate::i18n::gettext("Cancel"), "Cancel", "{language}");
        return;
    }
    // gettext ignores LANGUAGE in the C locale: any real one will do. Windows
    // has no `locale` command and takes LANGUAGE as it is.
    let locale = (!cfg!(windows)).then(|| {
        let installed = std::process::Command::new("locale")
            .arg("-a")
            .output()
            .expect("locale -a");
        String::from_utf8_lossy(&installed.stdout)
            .lines()
            .find(|name| name.to_lowercase().contains("utf") && !name.starts_with("C."))
            .expect("a UTF-8 locale")
            .to_owned()
    });
    for language in ["de", "pl"] {
        let status = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--ignored", "--exact", &name, "--nocapture"])
            .env(CHILD, language)
            .env("LANGUAGE", language)
            .envs(locale.iter().map(|locale| ("LC_ALL", locale)))
            .env_remove("LCMD_LANGUAGE_APPLIED")
            .status()
            .expect("child test");
        assert!(status.success(), "{language}: {status}");
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn menu_keeps_the_common_entries_at_the_top_and_the_rest_under_more() {
    let h = Harness::new("ctxgroups");
    // Windows calls the trash the Recycle Bin.
    let move_to_trash = gettext("Move to trash");
    let top = |h: &Harness| {
        let mut labels = Vec::new();
        own_labels(&h.menu_model(), &mut labels);
        labels
    };
    let inside = |h: &Harness, submenu: &str| {
        let mut labels = Vec::new();
        own_labels(
            &submenu_of(&h.menu_model(), submenu).unwrap_or_else(|| panic!("{submenu}")),
            &mut labels,
        );
        labels
    };
    h.right_click(Side::Left, "test.zip");
    assert_eq!(
        top(&h),
        [
            "Open",
            "Open with",
            "Unpack…",
            "Cut",
            "Copy",
            "Paste",
            "Rename",
            move_to_trash.as_str(),
            "Properties",
            "More"
        ]
    );
    let more = inside(&h, "More");
    for wanted in [
        "Delete permanently",
        "Copy full paths",
        "Copy names",
        "Pack…",
        "Create link…",
        "Change attributes",
        "File tools",
    ] {
        assert!(more.iter().any(|l| l == wanted), "{wanted} in {more:?}");
    }
    assert!(inside(&h, "Open with").iter().any(|l| l == "Browse inside"));
    assert!(inside(&h, "File tools").iter().any(|l| l == "Split file…"));
    h.close_menu();
    h.right_click(Side::Left, "aaa");
    assert_eq!(
        top(&h),
        [
            "Open",
            "Cut",
            "Copy",
            "Paste into folder",
            "Pack…",
            "Rename",
            move_to_trash.as_str(),
            "Properties",
            "More"
        ]
    );
    assert!(inside(&h, "More").iter().any(|l| l == "Calculate size"));
    assert!(!inside(&h, "More").iter().any(|l| l == "Pack…"));
    h.close_menu();
    h.right_click(Side::Left, "bbb.txt");
    assert_eq!(
        top(&h),
        [
            "Open",
            "Open with",
            "Cut",
            "Copy",
            "Paste",
            "Pack…",
            "Rename",
            move_to_trash.as_str(),
            "Properties",
            "More"
        ]
    );
    assert!(!inside(&h, "More").iter().any(|l| l == "Pack…"));
    h.close_menu();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_keyboard_reaches_the_entries_under_more() {
    let h = Harness::new("ctxmorekeys");
    let entry = h.entry(Side::Left, "zzz.txt");
    h.window.panel(Side::Left).select_location(&entry.location);
    h.window.panel(Side::Left).focus_list();
    gtk::gdk::Display::default()
        .unwrap()
        .clipboard()
        .set_text("nothing yet");
    h.press(&["Menu"]);
    assert!(h.popover().is_some());
    // Up from the first entry is the last one, "More"; Right opens it.
    h.press(&["Up"]);
    h.press(&["Right"]);
    Harness::pump(Duration::from_millis(500));
    h.press(&["Down"]);
    h.press(&["Return"]);
    h.wait("menu closed", &|| h.popover().is_none());
    Harness::pump(Duration::from_millis(300));
    let copied = h.clipboard_text();
    assert!(copied.ends_with("zzz.txt"), "{copied}");
}

/// The disk of the item does not answer: the menu opens all the same, decided
/// by the names, and neither Ctrl+PgDn nor "Open as administrator" waits.
#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn nothing_waits_for_a_file_that_does_not_answer() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::Ordering;

    use crate::operations::destination::HOLD;

    let h = Harness::new("ctxslow");
    crate::elevate::set_available_for_test(true);
    crate::elevate::set_mount_result_for_test(Ok(()));
    // A program by its content only, and a disk image by its name only.
    let tool = h.left.join("tool");
    std::fs::write(&tool, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(h.left.join("box.img"), "no image").unwrap();
    h.window.dispatch(Msg::Refresh);
    let document = gettext("Open as document");
    let admin = gettext("Open as administrator");

    h.right_click(Side::Left, "tool");
    assert!(h.item_labels_contain(&document), "{:?}", h.menu_labels());
    h.close_menu();
    h.right_click(Side::Left, "box.img");
    assert!(!h.item_labels_contain(&admin), "{:?}", h.menu_labels());
    h.close_menu();

    HOLD.store(true, Ordering::Relaxed);
    h.right_click(Side::Left, "tool");
    assert!(h.popover().is_some(), "the menu opens");
    assert!(!h.item_labels_contain(&document), "{:?}", h.menu_labels());
    h.close_menu();
    h.right_click(Side::Left, "box.img");
    assert!(h.item_labels_contain(&admin), "{:?}", h.menu_labels());
    h.close_menu();

    let folder = h.window.location(Side::Left);
    let zip = h.entry(Side::Left, "test.zip");
    h.window.panel(Side::Left).select_location(&zip.location);
    WidgetExt::activate_action(&h.window, "win.enter-archive", None).unwrap();
    Harness::pump(Duration::from_millis(500));
    assert_eq!(h.window.location(Side::Left), folder, "not read yet");
    HOLD.store(false, Ordering::Relaxed);
    h.wait("in the archive", &|| {
        matches!(h.window.location(Side::Left), Location::Archive { .. })
    });
    h.window.dispatch(Msg::Navigate(folder.clone()));

    let zip = h.entry(Side::Left, "test.zip");
    h.wait("back in the folder", &|| {
        h.window.location(Side::Left) == folder
    });
    h.window.panel(Side::Left).select_location(&zip.location);
    let mounts = crate::elevate::mounts_for_test();
    HOLD.store(true, Ordering::Relaxed);
    WidgetExt::activate_action(&h.window, "win.open-as-administrator", None).unwrap();
    Harness::pump(Duration::from_millis(500));
    assert_eq!(crate::elevate::mounts_for_test(), mounts, "not read yet");
    HOLD.store(false, Ordering::Relaxed);
    h.wait("asked for the rights", &|| {
        crate::elevate::mounts_for_test() == mounts + 1
    });
}

/// A real click at `point` of `widget`, which the panel's window holds.
fn click_at(harness: &Harness, widget: &gtk::Widget, (x, y): (f64, f64), mode: &str) {
    #[allow(clippy::cast_possible_truncation)]
    let point = widget
        .compute_point(
            &harness.window,
            &gtk::graphene::Point::new(x as f32, y as f32),
        )
        .expect("in the window");
    let (dx, dy) = harness.window.surface_transform();
    let status = crate::tests::test_input::command("send_click")
        .args([
            format!("{}", f64::from(point.x()) + dx),
            format!("{}", f64::from(point.y()) + dy),
            mode.to_owned(),
        ])
        .status()
        .expect("python3");
    assert!(status.success(), "click injection failed");
    Harness::pump(Duration::from_millis(500));
}

/// The row widget of `name` and a point of it in the padding between the name
/// column and the next one, which no cell covers.
fn padding_of(harness: &Harness, name: &str) -> (gtk::Widget, (f64, f64)) {
    let entry = harness.entry(Side::Left, name);
    let panel = harness.window.panel(Side::Left);
    // The cells exist before their first layout, all at the top with no height.
    harness.wait("the row laid out", &|| {
        panel
            .name_cell_widget(&entry.key())
            .is_some_and(|cell| cell.height() > 0)
    });
    let mut cell: gtk::Widget = panel.name_cell_widget(&entry.key()).unwrap().upcast();
    while !cell.has_css_class("entry-row") {
        cell = cell.parent().expect("entry-row ancestor");
    }
    let row = cell
        .parent()
        .and_then(|padded| padded.parent())
        .expect("row");
    let bounds = cell.compute_bounds(&row).unwrap();
    let point = (
        f64::from(bounds.x() + bounds.width()) + 2.0,
        f64::from(bounds.y() + bounds.height() / 2.0),
    );
    let mut picked = row.pick(point.0, point.1, gtk::PickFlags::DEFAULT);
    assert!(picked.is_some(), "a point of the row");
    while let Some(widget) = picked {
        assert!(!widget.has_css_class("entry-row"), "not the padding");
        picked = widget.parent();
    }
    (row, point)
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_padding_between_columns_belongs_to_the_row() {
    let harness = Harness::new("rowpadding");
    let panel = harness.window.panel(Side::Left);
    let marked = || harness.window.operation_marks_of(Side::Left).len();

    // Right click: the menu of the file, not that of the folder.
    let (row, point) = padding_of(&harness, "ccc.txt");
    click_at(&harness, &row, point, "right");
    assert!(harness.popover().is_some());
    let labels = harness.menu_labels();
    assert!(labels.contains(&gettext("Rename")), "{labels:?}");
    assert_eq!(harness.cursor(Side::Left).as_deref(), Some("ccc.txt"));
    harness.close_menu();

    // Ctrl+click marks, as on the cells.
    let (row, point) = padding_of(&harness, "bbb.txt");
    assert_eq!(marked(), 0);
    click_at(&harness, &row, point, "control");
    assert_eq!(marked(), 1);
    click_at(&harness, &row, point, "control");
    assert_eq!(marked(), 0);

    // A press there is where a drag starts, not where the cursor is.
    panel.select_location(&harness.entry(Side::Left, "zzz.txt").location);
    Harness::pump(Duration::from_millis(600));
    let _ = panel.take_press();
    click_at(&harness, &row, point, "press");
    let dragged: Vec<_> = harness
        .window
        .drag_entries(Side::Left)
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    click_at(&harness, &row, point, "release");
    assert_eq!(dragged, ["bbb.txt"]);

    // A double click opens it.
    Harness::pump(Duration::from_millis(600));
    let (row, point) = padding_of(&harness, "aaa");
    click_at(&harness, &row, point, "double");
    harness.wait("entered", &|| {
        harness.window.location(Side::Left) == Location::local(harness.left.join("aaa"))
    });
}

#[cfg(unix)]
#[path = "system_menu_tests.rs"]
mod system_menu_tests;
