//! GUI tests of "Copy here" (Shift+F5): one item under a new name, several
//! with a name mask, folders, the refused names, Undo and the screenshots.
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
        std::fs::create_dir_all(&right).unwrap();
        std::fs::create_dir_all(&left).unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(left.join(name), name).unwrap();
        }
        std::fs::create_dir_all(left.join("dir/sub")).unwrap();
        std::fs::write(left.join("dir/inner.txt"), "inner").unwrap();
        std::fs::write(left.join("dir/sub/deep.txt"), "deep").unwrap();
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
        let harness = Self { window, root, left };
        assert!(harness.listed(Side::Left, &["a.txt", "b.txt", "c.txt", "dir"]));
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

    fn mark(&self, name: &str) {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        let key = self
            .window
            .state_snapshot()
            .panel(Side::Left)
            .active_tab()
            .listing
            .entries
            .iter()
            .find(|entry| entry.name.to_string_lossy() == name)
            .map(|entry| entry.key())
            .unwrap();
        self.window.dispatch(Msg::ToggleMarkEntry(key));
        pump(1, &|| false);
    }

    /// The name of the item under the cursor of the left panel.
    fn cursor(&self) -> Option<String> {
        self.window
            .panel(Side::Left)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }

    fn open(&self) {
        self.activate("copy-here");
        assert!(self.wait(&|| self.window.operations().test_has_form()));
        pump(1, &|| false);
    }

    fn find(&self, name: &str) -> Option<gtk::Widget> {
        let form = self.window.operations().test_form()?;
        let mut stack = vec![form.child()?];
        while let Some(widget) = stack.pop() {
            if widget.widget_name() == name {
                return Some(widget);
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                stack.push(current);
            }
        }
        None
    }

    fn field(&self) -> gtk::Entry {
        self.find("copy-here-name")
            .and_downcast::<gtk::Entry>()
            .expect("name field")
    }

    fn error(&self) -> gtk::Label {
        self.find("copy-here-error")
            .and_downcast::<gtk::Label>()
            .expect("error row")
    }

    fn button(&self, label: &str) -> gtk::Button {
        let form = self.window.operations().test_form().unwrap();
        let mut stack = vec![form.child().unwrap()];
        while let Some(widget) = stack.pop() {
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && button.label().as_deref() == Some(label)
            {
                return button.clone();
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                stack.push(current);
            }
        }
        panic!("no {label} button");
    }

    fn type_name(&self, text: &str) {
        self.field().set_text(text);
        pump(1, &|| false);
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

fn read(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn one_file_is_copied_under_a_new_name_and_undo_removes_it() {
    let h = Harness::new("copyhere-one");
    h.select(Side::Left, "a.txt");
    // The real key opens the dialog.
    h.press(&["Shift_L+F5"]);
    assert!(h.wait(&|| h.window.operations().test_has_form()));
    pump(1, &|| false);
    let field = h.field();
    // The name is there, the part before the extension selected, and nothing
    // can be copied until the name changes (without scolding yet).
    assert_eq!(field.text(), "a.txt");
    assert!(h.wait(&|| field.selection_bounds() == Some((0, 1))));
    assert!(!h.button("Copy").is_sensitive());
    assert!(!h.error().is_visible());
    h.type_name("a2.txt");
    assert!(h.button("Copy").is_sensitive());
    h.button("Copy").emit_clicked();
    let copy = h.left.join("a2.txt");
    assert!(h.wait(&|| copy.exists() && h.jobs_idle()));
    assert_eq!(read(&copy), "a.txt");
    assert_eq!(read(&h.left.join("a.txt")), "a.txt");
    assert!(h.wait(&|| h.cursor().as_deref() == Some("a2.txt")));
    // Undo takes the copy away again and leaves the original.
    assert!(h.wait(&|| h.undo_enabled()));
    h.activate("undo");
    assert!(h.wait(&|| !copy.exists() && h.jobs_idle()));
    assert!(h.left.join("a.txt").exists());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn marked_files_are_copied_with_a_mask() {
    let h = Harness::new("copyhere-mask");
    h.mark("a.txt");
    h.mark("b.txt");
    h.open();
    assert_eq!(h.field().text(), "*_copy.*");
    assert!(h.find("copy-here-hint").is_some());
    assert!(h.button("Copy").is_sensitive());
    h.button("Copy").emit_clicked();
    assert!(h.wait(&|| h.left.join("a_copy.txt").exists()
        && h.left.join("b_copy.txt").exists()
        && h.jobs_idle()));
    assert_eq!(read(&h.left.join("a_copy.txt")), "a.txt");
    assert_eq!(read(&h.left.join("b_copy.txt")), "b.txt");
    assert!(!h.left.join("c_copy.txt").exists());
    // The cursor is on the first new copy.
    assert!(h.wait(&|| h.cursor().as_deref() == Some("a_copy.txt")));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_folder_is_copied_with_everything_in_it() {
    let h = Harness::new("copyhere-folder");
    h.select(Side::Left, "dir");
    h.open();
    let field = h.field();
    // A folder's whole name is selected.
    assert!(h.wait(&|| field.selection_bounds() == Some((0, 3))));
    h.type_name("dir2");
    h.button("Copy").emit_clicked();
    assert!(h.wait(&|| h.left.join("dir2/sub/deep.txt").exists() && h.jobs_idle()));
    assert_eq!(read(&h.left.join("dir2/inner.txt")), "inner");
    assert!(h.left.join("dir/inner.txt").exists());
    assert!(h.wait(&|| h.cursor().as_deref() == Some("dir2")));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_same_name_and_unusable_names_are_refused() {
    let h = Harness::new("copyhere-errors");
    h.select(Side::Left, "a.txt");
    h.open();
    h.type_name("b.txt");
    assert!(h.button("Copy").is_sensitive());
    assert!(!h.error().is_visible());
    // The old name again: an error row and no Copy.
    h.type_name("a.txt");
    assert!(h.error().is_visible());
    assert!(
        h.error().label().contains("different"),
        "{}",
        h.error().label()
    );
    assert!(!h.button("Copy").is_sensitive());
    assert!(!h.button("Queue (F2)").is_sensitive());
    for bad in ["", "..", ".", "x/y", "x\\y"] {
        h.type_name(bad);
        assert!(!h.button("Copy").is_sensitive(), "{bad:?}");
        assert!(h.error().is_visible(), "{bad:?}");
    }
    h.type_name("fine.txt");
    assert!(h.button("Copy").is_sensitive());
    assert!(!h.error().is_visible());
    h.button("Cancel").emit_clicked();
    assert!(h.wait(&|| !h.window.operations().test_has_form()));
    assert!(!h.left.join("fine.txt").exists());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_mask_that_changes_nothing_is_refused_and_one_that_collides_asks() {
    let h = Harness::new("copyhere-collide");
    h.mark("a.txt");
    h.mark("b.txt");
    h.open();
    h.type_name("*.*");
    assert!(h.error().is_visible());
    assert!(!h.button("Copy").is_sensitive());
    // Both files get the name x.txt: the second meets the first.
    h.type_name("x.*");
    assert!(!h.error().is_visible());
    h.button("Copy").emit_clicked();
    assert!(h.wait(&|| h.window.operations().test_question().is_some()));
    let question = h.window.operations().test_question().unwrap();
    question.emit_by_name::<()>("response", &[&"skip"]);
    question.close();
    assert!(h.wait(&|| h.jobs_idle() && h.window.operations().test_question().is_none()));
    assert_eq!(read(&h.left.join("x.txt")), "a.txt");
}

/// Whether the row showing `name` lies completely in the view of the left list.
fn row_visible(h: &Harness, name: &str) -> bool {
    let panel = h.window.panel(Side::Left);
    let list: gtk::Widget = panel.view().upcast();
    let scroll = list
        .ancestor(gtk::ScrolledWindow::static_type())
        .expect("a scrolled list");
    let mut widgets = vec![list];
    while let Some(widget) = widgets.pop() {
        if widget
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.text() == name && label.is_mapped())
            && let Some(bounds) = widget.compute_bounds(&scroll)
        {
            let bottom = f64::from(bounds.y()) + f64::from(bounds.height());
            return bounds.y() >= 0.0 && bottom <= f64::from(scroll.height()) + 0.5;
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            widgets.push(current);
        }
    }
    false
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_copy_listed_just_below_the_view_is_scrolled_to() {
    check_copy_below_the_view("copyhere-below", 100);
}

/// The same in a folder little higher than the view.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_copy_listed_below_a_short_folder_is_scrolled_to() {
    check_copy_below_the_view("copyhere-short", 8);
}

fn check_copy_below_the_view(id: &str, files: usize) {
    let h = Harness::new(id);
    let names: Vec<_> = (0..files).map(|index| format!("f{index:03}.txt")).collect();
    for name in &names {
        std::fs::write(h.left.join(name), name).unwrap();
    }
    assert!(h.wait(&|| {
        h.names(Side::Left)
            .is_some_and(|listed| listed.len() == files + 4)
    }));
    assert!(h.wait(&|| row_visible(&h, "f000.txt")));
    pump(1, &|| false);
    // The last row that is wholly in view: its copy sorts right below it.
    let last = names
        .iter()
        .take_while(|name| row_visible(&h, name))
        .last()
        .expect("rows in view");
    assert!(
        !row_visible(&h, &names[files - 1]),
        "the folder does not scroll"
    );
    let copy = last.replace(".txt", "a.txt");
    h.select(Side::Left, last);
    h.open();
    h.type_name(&copy);
    h.button("Copy").emit_clicked();
    assert!(h.wait(&|| h.cursor().as_deref() == Some(copy.as_str()) && h.jobs_idle()));
    pump(1, &|| false);
    assert!(
        h.wait(&|| row_visible(&h, &copy)),
        "{copy} is not wholly in view"
    );
}

fn screenshot(name: &str) {
    let (Some(dir), Some(display)) = (
        std::env::var_os("LCMD_SHOT_DIR"),
        std::env::var_os("DISPLAY"),
    ) else {
        return;
    };
    pump(1, &|| false);
    let status = std::process::Command::new("import")
        .arg("-display")
        .arg(display)
        .args(["-window", "root"])
        .arg(std::path::Path::new(&dir).join(name))
        .status()
        .expect("import");
    assert!(status.success(), "screenshot failed");
}

/// With `LCMD_SHOT_DIR` set, saves the dialog for one item (with the error)
/// and for several, in both colour schemes.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn copy_here_screenshots() {
    let h = Harness::new("copyhere-shots");
    for (scheme, name) in [
        (adw::ColorScheme::ForceLight, "light"),
        (adw::ColorScheme::ForceDark, "dark"),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        h.select(Side::Left, "a.txt");
        h.open();
        screenshot(&format!("copy-here-one-{name}.png"));
        h.type_name("a.txt");
        screenshot(&format!("copy-here-error-{name}.png"));
        h.button("Cancel").emit_clicked();
        assert!(h.wait(&|| !h.window.operations().test_has_form()));
        h.mark("a.txt");
        h.mark("b.txt");
        h.open();
        screenshot(&format!("copy-here-several-{name}.png"));
        h.button("Cancel").emit_clicked();
        assert!(h.wait(&|| !h.window.operations().test_has_form()));
        h.mark("a.txt");
        h.mark("b.txt");
    }
}
