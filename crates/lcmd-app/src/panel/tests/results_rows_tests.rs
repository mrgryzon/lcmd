//! GUI tests of results lists in a panel: the folder of each search result, the
//! cursor after "Show in panel", and undo bringing rows back.
//!
//! Each test is ignored and runs in its own process on an isolated X11 display,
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

use crate::panel::entry_object::EntryObject;
use crate::window::{LcmdWindow, WindowOptions};

pub(super) fn pump(seconds: u64, done: &dyn Fn() -> bool) -> bool {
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

pub(super) struct Harness {
    pub(super) window: LcmdWindow,
    root: PathBuf,
    pub(super) left: PathBuf,
    pub(super) right: PathBuf,
}

impl Harness {
    /// A window showing a folder with `top.txt`, `one/same.txt`,
    /// `two/same.txt` (two sets of duplicates) on the left and an empty one on
    /// the right.
    pub(super) fn new(id: &str) -> Self {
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
        for folder in [left.join("one"), left.join("two"), right.clone()] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(left.join("top.txt"), "top").unwrap();
        std::fs::write(left.join("one/same.txt"), "twins").unwrap();
        std::fs::write(left.join("two/same.txt"), "twins").unwrap();
        let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
        let mut config = store.config().clone();
        config.search.open_in = lcmd_core::ViewerOpenIn::SeparateWindow;
        let window = LcmdWindow::new(
            &application,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: true,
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
        harness.wait("the folders", &|| {
            harness.rows(Side::Left).len() == 4 && harness.loaded(Side::Right)
        });
        harness
    }

    #[allow(clippy::unused_self)]
    pub(super) fn wait(&self, what: &str, done: &dyn Fn() -> bool) {
        assert!(pump(PATIENCE_SECS, done), "timed out waiting for {what}");
    }

    fn loaded(&self, side: Side) -> bool {
        matches!(
            self.window.state_snapshot().panel(side).active_tab().load,
            lcmd_core::LoadState::Loaded { .. }
        )
    }

    fn objects(&self, side: Side) -> Vec<EntryObject> {
        let selection = self.window.panel(side).selection();
        (0..selection.n_items())
            .filter_map(|index| selection.item(index).and_downcast::<EntryObject>())
            .collect()
    }

    /// What the rows are called, `..` included.
    pub(super) fn rows(&self, side: Side) -> Vec<String> {
        let mut rows: Vec<String> = self
            .objects(side)
            .iter()
            .map(EntryObject::display_name)
            .collect();
        rows.sort();
        rows
    }

    pub(super) fn cursor(&self, side: Side) -> Option<PathBuf> {
        match self.window.panel(side).selected_entry()?.location.clone() {
            Location::Local(path) => Some(path),
            _ => None,
        }
    }

    pub(super) fn select(&self, side: Side, row: &str) {
        self.window.dispatch(Msg::SwitchActiveTo(side));
        self.wait(row, &|| self.rows(side).iter().any(|name| name == row));
        // The listing put its own cursor first (a command's result).
        pump(1, &|| false);
        let index = self
            .objects(side)
            .iter()
            .position(|object| object.display_name() == row)
            .unwrap();
        let panel = self.window.panel(side);
        panel
            .selection()
            .set_selected(u32::try_from(index).unwrap());
        panel.focus_list();
        pump(1, &|| false);
    }

    pub(super) fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
    }

    /// F8 and "Move to trash" on the cursor row of the left panel.
    pub(super) fn trash(&self, row: &str, gone: &str) {
        self.select(Side::Left, row);
        self.activate("delete");
        self.wait("the confirmation", &|| {
            self.window.operations().test_alert().is_some()
        });
        let alert = self.window.operations().test_alert().unwrap();
        alert.emit_by_name::<()>("response", &[&"trash"]);
        alert.close();
        self.wait("the delete", &|| {
            !self.left.join(gone).exists() && self.window.operations().test_jobs_idle()
        });
        self.wait("the row to leave", &|| {
            !self.rows(Side::Left).iter().any(|name| name == row)
        });
    }

    fn undo(&self, back: &str) {
        self.activate("undo");
        self.wait("the undo", &|| {
            self.left.join(back).exists() && self.window.operations().test_jobs_idle()
        });
    }

    /// Searches `*.txt` in the left folder and shows all results in the left
    /// panel, with the search window on the row of `selected`.
    pub(super) fn feed_search(&self, selected: &str) {
        use crate::search::search_window::{create, widget};
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        let builder = create(&self.window, None);
        widget::<gtk::Editable>(&builder, "mask").set_text("*.txt");
        let start: gtk::Button = widget(&builder, "start");
        start.emit_clicked();
        self.wait("the search", &|| start.is_sensitive());
        let selection = widget::<gtk::ColumnView>(&builder, "results")
            .model()
            .and_downcast::<gtk::MultiSelection>()
            .unwrap();
        let selected = Location::local(self.left.join(selected));
        let index = (0..selection.n_items())
            .find(|&index| {
                selection
                    .item(index)
                    .and_downcast::<glib::BoxedAnyObject>()
                    .is_some_and(|row| {
                        row.borrow::<crate::search::search_results::Row>()
                            .entry
                            .location
                            == selected
                    })
            })
            .expect("the result");
        selection.select_item(index, true);
        widget::<gtk::Button>(&builder, "feed").emit_clicked();
        self.wait("the results panel", &|| {
            matches!(self.window.location(Side::Left), Location::Virtual { .. })
                && self.loaded(Side::Left)
                && self.rows(Side::Left).len() == 3
        });
    }

    fn cursor_is(&self, path: &str) {
        let path = self.left.join(path);
        assert!(
            pump(PATIENCE_SECS, &|| self.cursor(Side::Left).as_ref()
                == Some(&path)),
            "cursor on {:?}, not {path:?}",
            self.cursor(Side::Left)
        );
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

const RESULTS: [&str; 3] = ["one/same.txt", "top.txt", "two/same.txt"];

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn results_name_their_folders_and_the_cursor_is_on_the_selected_one() {
    let h = Harness::new("resultsfolders");
    h.feed_search("two/same.txt");
    assert_eq!(h.rows(Side::Left), RESULTS);
    h.cursor_is("two/same.txt");
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn undo_brings_rows_back_to_search_results() {
    let h = Harness::new("resultsundo");
    h.feed_search("top.txt");
    for _ in 0..2 {
        h.trash("two/same.txt", "two/same.txt");
        h.select(Side::Left, "one/same.txt");
        h.undo("two/same.txt");
        h.wait("the row", &|| h.rows(Side::Left) == RESULTS);
        h.cursor_is("two/same.txt");
    }
    // A rename, undone: the cursor follows the item back.
    h.select(Side::Left, "two/same.txt");
    let entry = h.window.panel(Side::Left).selected_entry().unwrap();
    h.window
        .operations()
        .rename_entry(Side::Left, &entry, "other.txt", true);
    h.wait("the rename", &|| {
        h.left.join("two/other.txt").exists() && h.window.operations().test_jobs_idle()
    });
    h.wait("the new name", &|| {
        h.rows(Side::Left).iter().any(|row| row == "two/other.txt")
    });
    h.select(Side::Left, "top.txt");
    h.undo("two/same.txt");
    h.wait("the old name", &|| h.rows(Side::Left) == RESULTS);
    h.cursor_is("two/same.txt");
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn undo_brings_a_row_back_to_the_branch_view() {
    let h = Harness::new("branchundo");
    crate::tools::branch_view::open(&h.window);
    h.wait("the branch view", &|| {
        h.rows(Side::Left).iter().any(|row| row == "two/same.txt")
    });
    h.trash("two/same.txt", "two/same.txt");
    h.select(Side::Left, "top.txt");
    h.undo("two/same.txt");
    h.cursor_is("two/same.txt");
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn undo_brings_a_group_of_duplicates_back() {
    let h = Harness::new("duplicatesundo");
    h.window.operations().find_duplicates();
    let start =
        || find(h.window.upcast_ref(), "duplicates-dialog-start").and_downcast::<gtk::Button>();
    h.wait("the dialog", &|| start().is_some());
    pump(1, &|| false);
    start().unwrap().emit_clicked();
    let rows = |h: &Harness| {
        h.objects(Side::Left)
            .iter()
            .filter_map(EntryObject::entry)
            .map(|entry| entry.location.to_string())
            .collect::<Vec<_>>()
    };
    h.wait("the duplicates", &|| rows(&h).len() == 2);
    let one = h.left.join("one/same.txt").display().to_string();
    let two = h.left.join("two/same.txt").display().to_string();
    // Rows of one name are told apart by their paths.
    assert_eq!(h.rows(Side::Left), [one.clone(), two.clone()]);
    h.select(Side::Left, &two);
    h.activate("delete");
    h.wait("the confirmation", &|| {
        h.window.operations().test_alert().is_some()
    });
    let alert = h.window.operations().test_alert().unwrap();
    alert.emit_by_name::<()>("response", &[&"trash"]);
    alert.close();
    // Its twin is no duplicate any more and leaves too.
    h.wait("the group to leave", &|| rows(&h).is_empty());
    h.undo("two/same.txt");
    h.wait("the group", &|| rows(&h) == [one.clone(), two.clone()]);
    h.cursor_is("two/same.txt");
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn undo_brings_a_row_back_to_disk_usage() {
    use lcmd_core::disk_usage::{SizeMeasure, UsageOptions};
    let h = Harness::new("usageundo");
    crate::tools::usage_view::start_usage(
        &h.window,
        Side::Left,
        UsageOptions {
            measure: SizeMeasure::Apparent,
            ..UsageOptions::new(Location::local(&h.left))
        },
    );
    let names = |h: &Harness| {
        let mut names: Vec<String> = h
            .objects(Side::Left)
            .iter()
            .filter_map(EntryObject::entry)
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let all = ["one", "top.txt", "two"];
    h.wait("the usage panel", &|| {
        crate::tools::usage_view::is_usage(&h.window.location(Side::Left))
            && !crate::tools::usage_view::scanning(&h.window, Side::Left)
            && names(&h) == all
    });
    let total = || crate::tools::usage_view::info(&h.window.location(Side::Left)).map(|i| i.text);
    let before = total();
    h.trash("top.txt", "top.txt");
    h.select(Side::Left, "two");
    h.undo("top.txt");
    h.wait("the row", &|| names(&h) == all);
    h.cursor_is("top.txt");
    assert_eq!(total(), before);
}

/// Items moved out of the results by a drag or a paste leave the list as with
/// Move (F6), and Undo lists them again.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_move_by_drop_or_paste_takes_the_rows_and_undo_brings_them_back() {
    let h = Harness::new("dropmove");
    h.feed_search("top.txt");
    let left = |h: &Harness| h.rows(Side::Left);
    let idle = || h.window.operations().test_jobs_idle();

    h.select(Side::Left, "top.txt");
    let interactions = h.window.interactions();
    assert!(interactions.test_drag_and_drop(
        Side::Left,
        interactions,
        Side::Right,
        gtk::gdk::ModifierType::SHIFT_MASK,
    ));
    h.wait("the move", &|| h.right.join("top.txt").exists() && idle());
    h.wait("the row to leave", &|| {
        left(&h) == ["one/same.txt", "two/same.txt"]
    });
    h.undo("top.txt");
    h.wait("the row", &|| left(&h) == RESULTS);
    h.cursor_is("top.txt");

    h.select(Side::Left, "two/same.txt");
    h.activate("clipboard-cut");
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.activate("clipboard-paste");
    h.wait("the paste", &|| h.right.join("same.txt").exists() && idle());
    h.wait("the pasted row to leave", &|| {
        left(&h) == ["one/same.txt", "top.txt"]
    });
    h.undo("two/same.txt");
    h.wait("the pasted row", &|| left(&h) == RESULTS);
}

pub(super) fn find(root: &gtk::Widget, id: &str) -> Option<gtk::Widget> {
    if root.widget_name() == id {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(found) = find(&current, id) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}
