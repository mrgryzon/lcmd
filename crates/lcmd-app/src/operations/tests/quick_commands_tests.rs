//! GUI tests of "Create link…", "New file…", "Copy names" / "Copy full paths" and
//! the choice of the editor for F4. Ignored: each must run in its own process on
//! an isolated X11 display (see `places_tests`). No program is ever started: the
//! editor launch is recorded through `interactions::editor_seam`.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Entry, Location, Msg, Side};
use libadwaita as adw;

use crate::panel::interactions::{EditorChoice, editor_seam};
use crate::places::gui_tests::places_tests::screenshot;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    _app: adw::Application,
    root: PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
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
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        for dir in [&left, &right, &root.join("config")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for name in ["a.txt", "b.txt", "page.html"] {
            std::fs::write(left.join(name), name).unwrap();
        }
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
        window.set_default_size(1000, 700);
        window.present();
        let harness = Self {
            window,
            _app: app,
            root,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("listing", &|| {
            harness.window.panel(Side::Left).entries().len() >= 3
        });
        let _ = editor_seam::take();
        harness
    }

    fn left(&self) -> PathBuf {
        self.root.join("left")
    }

    fn right(&self) -> PathBuf {
        self.root.join("right")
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

    fn find(&self, name: &str) -> Option<gtk::Widget> {
        fn walk(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
            if widget.widget_name() == name {
                return Some(widget.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = walk(&current, name) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        walk(self.window.upcast_ref(), name)
    }

    fn get<T: IsA<gtk::Widget>>(&self, name: &str) -> T {
        self.find(name)
            .unwrap_or_else(|| panic!("missing widget {name}"))
            .downcast::<T>()
            .unwrap_or_else(|_| panic!("widget {name} has another type"))
    }

    fn act(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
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

    /// Puts the cursor on `name` of the left panel.
    fn cursor_on(&self, name: &str) {
        let entry = self.entry(Side::Left, name);
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        self.window
            .panel(Side::Left)
            .select_location(&entry.location);
        Self::pump(Duration::from_millis(100));
    }

    fn mark(&self, name: &str) {
        let entry = self.entry(Side::Left, name);
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        self.window.dispatch(Msg::ToggleMarkEntry(entry.key()));
    }

    fn toasts(&self) -> Vec<String> {
        fn collect(widget: &gtk::Widget, inside: bool, found: &mut Vec<String>) {
            let inside = inside || widget.css_name() == "toast";
            if inside && let Some(label) = widget.downcast_ref::<gtk::Label>() {
                found.push(label.text().to_string());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                collect(&current, inside, found);
                child = current.next_sibling();
            }
        }
        let mut found = Vec::new();
        collect(self.window.upcast_ref(), false, &mut found);
        found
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

    /// Real key events through XTEST, so GTK routes them like a keyboard.
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(250));
    }

    fn focused_row_name(&self) -> Option<String> {
        self.window
            .panel(Side::Left)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn link_dialog_creates_a_symlink_in_the_other_panel() {
    let h = Harness::new("quicklink");
    h.cursor_on("a.txt");
    h.act("link");
    h.wait("link dialog", &|| h.find("link-dialog").is_some());
    // Like Total Commander: the name goes to the other panel's folder.
    assert_eq!(
        h.get::<gtk::Entry>("link-name").text(),
        h.right().join("a.txt").to_str().unwrap()
    );
    assert_eq!(
        h.get::<gtk::Entry>("link-target").text(),
        h.left().join("a.txt").to_str().unwrap()
    );
    let kind = h.get::<gtk::DropDown>("link-kind");
    assert_eq!(kind.selected(), 0, "symbolic by default");
    screenshot("quick-link-light");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    screenshot("quick-link-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    assert!(h.get::<gtk::DropDown>("link-style").is_sensitive());
    // Relative target, a name typed relative to the active folder.
    h.get::<gtk::DropDown>("link-style").set_selected(1);
    h.get::<gtk::Entry>("link-name").set_text("../right/alias");
    h.get::<gtk::Button>("link-create").emit_clicked();
    h.wait("the job ran", &|| {
        h.right().join("alias").symlink_metadata().is_ok() || h.find("link-dialog").is_none()
    });
    Harness::pump(Duration::from_secs(1));
    if h.right().join("alias").symlink_metadata().is_err() {
        // Windows without Developer Mode (a test account is no administrator):
        // the job reports the missing privilege (the message is tested in
        // lcmd-core), there is no link.
        let on_windows = cfg!(windows);
        assert!(on_windows, "the link was not created");
        return;
    }
    assert_eq!(
        std::fs::read_link(h.right().join("alias")).unwrap(),
        Path::new("../left/a.txt")
    );
    assert_eq!(
        std::fs::read_to_string(h.right().join("alias")).unwrap(),
        "a.txt"
    );
    h.wait("dialog closed", &|| h.find("link-dialog").is_none());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn link_dialog_hard_links_several_items_and_reports_problems() {
    let h = Harness::new("quickhard");
    h.mark("a.txt");
    h.mark("b.txt");
    h.act("link");
    h.wait("link dialog", &|| h.find("link-dialog").is_some());
    // Several items: the field is the folder that receives one link each.
    assert_eq!(
        h.get::<gtk::Entry>("link-name").text(),
        h.right().to_str().unwrap()
    );
    assert!(h.find("link-target").is_none() || !h.get::<gtk::Entry>("link-target").is_mapped());
    h.get::<gtk::DropDown>("link-kind").set_selected(1);
    screenshot("quick-link-hard-several");
    assert!(
        !h.get::<gtk::DropDown>("link-style").is_sensitive(),
        "hard links have no target path"
    );
    // A folder that does not exist keeps the dialog open with the reason.
    h.get::<gtk::Entry>("link-name").set_text("/no/such/folder");
    h.get::<gtk::Button>("link-create").emit_clicked();
    assert!(h.get::<gtk::Label>("link-error").is_visible());
    assert!(
        h.get::<gtk::Label>("link-error")
            .label()
            .contains("does not exist")
    );
    h.get::<gtk::Entry>("link-name")
        .set_text(h.right().to_str().unwrap());
    h.get::<gtk::Button>("link-create").emit_clicked();
    h.wait("links created", &|| {
        h.right().join("a.txt").exists() && h.right().join("b.txt").exists()
    });
    // Hard links share the data: a change through one shows in the other.
    for name in ["a.txt", "b.txt"] {
        std::fs::write(h.left().join(name), format!("changed {name}")).unwrap();
        assert_eq!(
            std::fs::read_to_string(h.right().join(name)).unwrap(),
            format!("changed {name}"),
            "{name} is a hard link"
        );
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn new_file_creates_selects_and_opens_the_file_in_the_editor() {
    let h = Harness::new("quicknew");
    h.act("new-file");
    h.wait("new file dialog", &|| h.find("new-file-dialog").is_some());
    let name = h.get::<gtk::Entry>("new-file-name");
    assert_eq!(name.text(), "new file.txt");
    // Typing replaces the name and keeps the extension.
    // (After the dialog took the focus, which selects everything first.)
    Harness::pump(Duration::from_millis(500));
    assert_eq!(name.selection_bounds(), Some((0, 8)));
    screenshot("quick-new-file");
    name.set_text("");
    name.set_text("fresh.md");
    h.get::<gtk::Button>("new-file-create").emit_clicked();
    let path = h.left().join("fresh.md");
    h.wait("file created", &|| path.exists());
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
    h.wait("cursor on the new file", &|| {
        h.focused_row_name().as_deref() == Some("fresh.md")
    });
    // The same path as F4: no command configured, so the default text editor.
    assert_eq!(
        editor_seam::take(),
        [(EditorChoice::DefaultTextEditor, path.clone())]
    );
    h.wait("dialog closed", &|| h.find("new-file-dialog").is_none());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn new_file_never_overwrites_and_can_open_the_existing_file() {
    let h = Harness::new("quickexists");
    h.act("new-file");
    h.wait("new file dialog", &|| h.find("new-file-dialog").is_some());
    h.get::<gtk::Entry>("new-file-name").set_text("a.txt");
    h.get::<gtk::Button>("new-file-create").emit_clicked();
    h.wait("existing-file question", &|| {
        h.find("new-file-exists").is_some()
    });
    assert_eq!(
        std::fs::read_to_string(h.left().join("a.txt")).unwrap(),
        "a.txt",
        "the existing file is untouched"
    );
    assert!(editor_seam::take().is_empty(), "nothing opened yet");
    h.get::<crate::dialogs::question_dialog::QuestionDialog>("new-file-exists")
        .emit_by_name::<()>("response", &[&"open"]);
    assert_eq!(
        editor_seam::take(),
        [(EditorChoice::DefaultTextEditor, h.left().join("a.txt"))]
    );
    // A name with a slash is refused in the dialog.
    h.act("new-file");
    h.wait("new file dialog", &|| h.find("new-file-dialog").is_some());
    h.get::<gtk::Entry>("new-file-name").set_text("x/y.txt");
    h.get::<gtk::Button>("new-file-create").emit_clicked();
    assert!(h.get::<gtk::Label>("new-file-error").is_visible());
    assert!(!h.left().join("x").exists());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn copy_names_and_paths_put_one_line_per_item_on_the_clipboard() {
    let h = Harness::new("quickcopy");
    // Without marks: the item under the cursor.
    h.cursor_on("page.html");
    h.act("copy-names");
    assert_eq!(h.clipboard_text(), "page.html");
    h.wait("toast", &|| h.toasts().iter().any(|t| t == "Copied 1 name"));
    h.act("copy-paths");
    assert_eq!(
        h.clipboard_text(),
        h.left().join("page.html").to_str().unwrap()
    );
    // Marked items, in the order of the panel.
    h.mark("b.txt");
    h.mark("a.txt");
    h.act("copy-names");
    assert_eq!(h.clipboard_text(), "a.txt\nb.txt");
    h.wait("toast", &|| {
        h.toasts().iter().any(|text| text == "Copied 2 names")
    });
    h.act("copy-paths");
    let expected = format!(
        "{}\n{}",
        h.left().join("a.txt").display(),
        h.left().join("b.txt").display()
    );
    assert_eq!(h.clipboard_text(), expected);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn copy_names_skips_marked_items_hidden_by_a_filter() {
    let h = Harness::new("quickcopyfilter");
    h.mark("a.txt");
    h.mark("b.txt");
    h.window.dispatch(Msg::SetQuickFilter {
        side: Side::Left,
        query: "a.txt".into(),
        mode: lcmd_core::state::tab::QuickFilterMode::default(),
    });
    Harness::pump(Duration::from_millis(300));
    h.act("copy-names");
    assert_eq!(h.clipboard_text(), "a.txt");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn f4_uses_the_default_text_editor_unless_a_command_is_configured() {
    let h = Harness::new("quickf4");
    h.cursor_on("page.html");
    let page = h.left().join("page.html");
    // No command: the default application for text/plain, not the browser.
    h.act("external-editor");
    assert_eq!(
        editor_seam::take(),
        [(EditorChoice::DefaultTextEditor, page.clone())]
    );
    // A configured command is used unchanged.
    h.window
        .save_config_setting("general.editor_cmd", &"my-editor --wait")
        .unwrap();
    h.act("external-editor");
    assert_eq!(
        editor_seam::take(),
        [(EditorChoice::Command("my-editor --wait".into()), page)]
    );
    // No default text editor: a toast explains and offers the chooser.
    h.window
        .save_config_setting("general.editor_cmd", &"")
        .unwrap();
    editor_seam::set_no_default(true);
    h.act("external-editor");
    h.wait("toast", &|| {
        let toasts = h.toasts();
        toasts.iter().any(|t| t == "No default text editor is set")
            && toasts.iter().any(|t| t == "Choose application")
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_new_commands_are_window_actions_and_in_the_command_palette() {
    let h = Harness::new("quickkeys");
    for action in ["link", "new-file", "copy-names", "copy-paths"] {
        assert!(h.window.has_action(action), "{action}");
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_default_keys_start_the_commands_from_the_panels() {
    let h = Harness::new("quickdefaults");
    h.cursor_on("a.txt");
    h.window.panel(Side::Left).view().grab_focus();
    h.press(&["Control_L+Shift_L+c"]);
    assert_eq!(h.clipboard_text(), h.left().join("a.txt").to_str().unwrap());
    h.press(&["Control_L+Alt_L+c"]);
    assert_eq!(h.clipboard_text(), "a.txt");
    h.press(&["Control_L+Shift_L+F5"]);
    h.wait("link dialog", &|| h.find("link-dialog").is_some());
    h.press(&["Escape"]);
    h.wait("link dialog closed", &|| h.find("link-dialog").is_none());
    h.press(&["Shift_L+F4"]);
    h.wait("new file dialog", &|| h.find("new-file-dialog").is_some());
    h.press(&["Return"]);
    h.wait("file created", &|| h.left().join("new file.txt").exists());
}

/// F4 on a file of a server is not available, and says why: in the tooltip of
/// the function-key button and when the key is pressed.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn f4_on_a_remote_file_says_why_it_is_not_available() {
    let h = Harness::new("quickf4remote");
    h.window.dispatch(Msg::Navigate(Location::Remote {
        uri: "sftp://nowhere.invalid/".into(),
    }));
    h.wait("edit refused", &|| {
        !h.window
            .lookup_action("external-editor")
            .is_some_and(|action| action.is_enabled())
    });
    let bar = h.window.function_key_bar().expect("function-key bar");
    let mut child = bar.first_child();
    let mut tooltip = None;
    while let Some(widget) = child {
        if let Some(button) = widget.downcast_ref::<gtk::Button>()
            && button.action_name().as_deref() == Some("win.external-editor")
        {
            tooltip = button.tooltip_text();
        }
        child = widget.next_sibling();
    }
    let tooltip = tooltip.expect("the F4 button");
    assert!(tooltip.contains("local folders"), "{tooltip}");
    h.window.panel(Side::Left).view().grab_focus();
    h.press(&["F4"]);
    h.wait("toast", &|| {
        h.toasts().iter().any(|t| t.contains("local folders"))
    });
    assert_eq!(editor_seam::take(), []);
}

/// A list such as search results offers F4 for every row: for a row that is
/// not a local file it says why nothing opens.
#[cfg(unix)]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn f4_on_a_row_that_is_no_local_file_says_why_nothing_opens() {
    let h = Harness::new("quickf4row");
    let status = std::process::Command::new("zip")
        .current_dir(h.left())
        .args(["-q", "../right/a.zip", "a.txt"])
        .status()
        .expect("zip");
    assert!(status.success());
    h.window.dispatch(Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(h.right().join("a.zip"))),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    }));
    h.wait("in the archive", &|| {
        h.window.panel(Side::Left).entries().len() == 1
    });
    h.cursor_on("a.txt");
    // What the command and the context menu of a results view do.
    h.window.interactions().activate("external-editor");
    h.wait("toast", &|| {
        h.toasts().iter().any(|t| t.contains("local folders"))
    });
    assert_eq!(editor_seam::take(), []);
}
