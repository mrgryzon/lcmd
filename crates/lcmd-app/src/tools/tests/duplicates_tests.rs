//! GUI tests of "Find duplicates": the dialog, the result in a panel, the mark
//! helpers and deleting from the result. Ignored: each must run in its own
//! process on an isolated X11 display (see `places_tests`). Files live inside the
//! isolated data home so that the trash is on the same mount and never the real one.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita as adw;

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
        // Inside the isolated data home: the trash is on the same mount.
        let data_home = std::env::var("XDG_DATA_HOME").expect("isolated XDG_DATA_HOME required");
        assert!(
            !data_home.is_empty() && !data_home.ends_with(".local/share"),
            "XDG_DATA_HOME must be isolated"
        );
        let root = Path::new(&data_home).join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        for dir in [&left, &right, &root.join("config")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // Two groups and a decoy: A (2000 bytes) twice, B (500 bytes) three times,
        // C has the size of A but other content; empty files are never duplicates.
        let write = |dir: &Path, name: &str, byte: u8, len: usize| {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![byte; len]).unwrap();
        };
        write(&left, "photos/a.bin", b'A', 2000);
        write(&left, "photos/sub/a-copy.bin", b'A', 2000);
        write(&left, "b.bin", b'B', 500);
        write(&left, "b2.bin", b'B', 500);
        write(&left, "decoy.bin", b'C', 2000);
        write(&left, "empty1", b'x', 0);
        write(&left, "empty2", b'x', 0);
        write(&right, "b-in-right.bin", b'B', 500);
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
        window.set_default_size(1100, 700);
        window.present();
        let harness = Self {
            window,
            _app: app,
            root,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("listing", &|| {
            harness.window.panel(Side::Left).entries().len() >= 6
                && !harness.window.panel(Side::Right).entries().is_empty()
        });
        harness
    }

    fn left(&self) -> PathBuf {
        self.root.join("left")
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

    fn in_results(&self) -> bool {
        crate::tools::duplicates_view::is_results(&self.window.location(Side::Left))
    }

    /// The rows of the left panel as (group, path relative to the left folder).
    fn rows(&self) -> Vec<(u64, String)> {
        let left = self.left();
        self.window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| {
                let Location::Local(path) = &entry.location else {
                    panic!("local rows expected");
                };
                (
                    lcmd_core::duplicates::group_of(entry).expect("a group number"),
                    path.strip_prefix(&left).map_or_else(
                        |_| path.display().to_string(),
                        |relative| relative.display().to_string(),
                    ),
                )
            })
            .collect()
    }

    /// The relative paths of the marked rows, sorted.
    fn marked(&self) -> Vec<String> {
        let left = self.left();
        let state = self.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        let mut names: Vec<String> = tab
            .listing
            .entries
            .iter()
            .filter(|entry| tab.marks.contains(&entry.key()))
            .filter_map(|entry| match &entry.location {
                Location::Local(path) => path
                    .strip_prefix(&left)
                    .ok()
                    .map(|relative| relative.display().to_string()),
                _ => None,
            })
            .collect();
        names.sort();
        names
    }

    /// Opens the dialog, lets `configure` change it, and starts the search.
    fn search(&self, configure: &dyn Fn(&Self)) {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        self.window.operations().find_duplicates();
        self.wait("duplicates dialog", &|| {
            self.find("duplicates-dialog-start").is_some()
        });
        Self::pump(Duration::from_millis(300));
        configure(self);
        self.get::<gtk::Button>("duplicates-dialog-start")
            .emit_clicked();
    }

    fn results_toast(&self) -> Vec<String> {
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
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn set_modified(path: &Path, seconds: u64) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
        .unwrap();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn finds_two_groups_marks_all_but_one_and_deletes_to_the_trash() {
    let h = Harness::new("duplicatesflow");
    // The mark helpers are not available outside a result.
    assert!(
        h.window
            .action_denial("mark-duplicates-but-first")
            .is_some(),
        "mark helpers are insensitive in a normal folder"
    );
    set_modified(&h.left().join("photos/a.bin"), 3_000_000);
    set_modified(&h.left().join("photos/sub/a-copy.bin"), 1_000_000);
    set_modified(&h.left().join("b.bin"), 1_000_000);
    set_modified(&h.left().join("b2.bin"), 2_000_000);
    h.search(&|h| {
        // Defaults: same content, empty files left out.
        assert_eq!(
            h.get::<adw::ComboRow>("duplicates-dialog-compare")
                .selected(),
            0
        );
        assert!(
            !h.get::<adw::SwitchRow>("duplicates-dialog-empty")
                .is_active()
        );
        assert!(
            h.find("duplicates-dialog-other").is_none(),
            "no option for the other panel's folder"
        );
        screenshot("duplicates-dialog");
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        screenshot("duplicates-dialog-dark");
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    });
    h.wait("results listed", &|| h.in_results() && h.rows().len() == 4);
    // The group that wastes the most comes first. The decoy (same size, other
    // content), the empty files and the other panel's copy are not there.
    let expected = [
        (1, "photos/a.bin"),
        (1, "photos/sub/a-copy.bin"),
        (2, "b.bin"),
        (2, "b2.bin"),
    ];
    assert_eq!(
        h.rows(),
        expected
            .iter()
            .map(|(group, path)| (*group, (*path).to_owned()))
            .collect::<Vec<_>>()
    );
    // Normal operations are available on the rows, the mark helpers now too.
    assert!(
        h.window
            .action_denial("mark-duplicates-but-first")
            .is_none()
    );
    assert!(h.window.action_denial("delete").is_none());
    // The panel says what it shows: the Group column, the chip, the summary.
    let panel = h.window.panel(Side::Left);
    let (chip, _, _, label) = panel.search_chip();
    assert!(chip.is_visible());
    assert_eq!(label.label(), "Duplicate files");
    let summary = lcmd_core::duplicates::Summary {
        groups: 2,
        files: 4,
        wasted: 2500,
    };
    assert_eq!(
        crate::tools::duplicates_view::status_note(&h.window.location(Side::Left)),
        Some(crate::tools::duplicates_view::summary_text(summary))
    );
    h.wait("summary toast", &|| {
        h.results_toast()
            .iter()
            .any(|text| text.starts_with("2 groups, 4 files, "))
    });
    screenshot("duplicates-results");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    screenshot("duplicates-results-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);

    // "Mark all but the first in each group".
    h.act("mark-duplicates-but-first");
    h.wait("marks", &|| h.marked().len() == 2);
    assert_eq!(h.marked(), ["b2.bin", "photos/sub/a-copy.bin"]);
    // The panel shows the marks, not only the state holds them.
    h.wait("marks shown", &|| {
        h.window
            .panel(Side::Left)
            .status_text()
            .starts_with("2 of ")
    });
    // "Mark all but the newest": a.bin is the newest of group 1, b2.bin of group 2.
    h.act("mark-duplicates-but-newest");
    h.wait("marks changed", &|| {
        h.marked() == ["b.bin", "photos/sub/a-copy.bin"]
    });

    // Delete the marked rows to the trash: they leave the result and the disk.
    h.act("mark-duplicates-but-first");
    h.wait("marks", &|| {
        h.marked() == ["b2.bin", "photos/sub/a-copy.bin"]
    });
    h.window
        .save_config_setting("general.confirm_delete", &false)
        .unwrap();
    h.act("delete");
    h.wait("files trashed", &|| {
        !h.left().join("b2.bin").exists() && !h.left().join("photos/sub/a-copy.bin").exists()
    });
    h.wait("rows gone from the result", &|| {
        h.rows()
            .iter()
            .all(|(_, path)| path == "photos/a.bin" || path == "b.bin")
    });
    assert!(h.left().join("photos/a.bin").exists() && h.left().join("b.bin").exists());
    let data_home = std::env::var("XDG_DATA_HOME").unwrap();
    assert!(
        Path::new(&data_home).join("Trash/files/b2.bin").exists(),
        "trashed into the isolated trash"
    );
    assert!(h.in_results(), "the panel still shows the result");

    // The path bar shows a readable title; typing a real path there navigates.
    let bar = h.window.path_entry();
    assert_eq!(bar.text(), "Duplicate files");
    bar.emit_activate();
    Harness::pump(Duration::from_millis(300));
    assert!(h.in_results(), "the unchanged title is not a path to go to");
    bar.set_text(&h.left().join("photos").to_string_lossy());
    bar.emit_activate();
    h.wait("typed path opened", &|| {
        h.window.location(Side::Left) == Location::local(h.left().join("photos"))
    });
    h.window.dispatch(Msg::HistoryBack);
    h.wait("back in the results", &|| h.in_results());
    assert_eq!(h.window.path_entry().text(), "Duplicate files");

    // Esc leaves the result for the folder the search started from.
    crate::panel::results_view::leave(&h.window, Side::Left);
    h.wait("back in the folder", &|| {
        h.window.location(Side::Left) == Location::local(h.left())
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn name_and_size_mode_is_an_option_of_the_dialog() {
    let h = Harness::new("duplicatesnames");
    // Two files of the same name and size in different folders, other content;
    // the other panel's folder is never searched.
    std::fs::write(h.left().join("photos/same.txt"), "1111").unwrap();
    std::fs::write(h.left().join("photos/sub/same.txt"), "2222").unwrap();
    std::fs::write(h.root.join("right/same.txt"), "3333").unwrap();
    h.window.dispatch(Msg::Refresh);
    h.search(&|h| {
        let compare = h.get::<adw::ComboRow>("duplicates-dialog-compare");
        compare.set_selected(1);
    });
    h.wait("results listed", &|| h.in_results() && h.rows().len() == 2);
    // The files of one name and size form a group (content differs).
    let rows = h.rows();
    assert!(rows.iter().all(|(group, _)| *group == 1));
    let mut names: Vec<String> = rows.into_iter().map(|(_, path)| path).collect();
    names.sort();
    assert_eq!(names, ["photos/same.txt", "photos/sub/same.txt"]);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_search_without_duplicates_says_so_and_changes_nothing() {
    let h = Harness::new("duplicatesnone");
    h.search(&|h| {
        // Only files of at least 1 MiB: nothing of that size here.
        h.get::<adw::SpinRow>("duplicates-dialog-minimum")
            .set_value(1024.0);
    });
    h.wait("toast", &|| {
        h.results_toast()
            .iter()
            .any(|text| text.starts_with("No duplicate files found"))
    });
    assert!(!h.in_results());
    assert_eq!(h.window.location(Side::Left), Location::local(h.left()));
}

/// The result of the harness's search, left on the screen: the helper starts
/// from the defaults and waits for the four rows.
fn find_default(h: &Harness) {
    h.search(&|_| {});
    h.wait("results listed", &|| h.in_results() && h.rows().len() == 4);
}

impl Harness {
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn escape_leaves_the_duplicate_results_like_every_results_view() {
    let h = Harness::new("duplicatesescape");
    find_default(&h);
    // Esc in the panel leaves for the folder the search started from, also
    // when nothing moved the focus since the result arrived.
    h.press(&["Escape"]);
    h.wait("back in the folder", &|| {
        h.window.location(Side::Left) == Location::local(h.left())
    });
    // Back returns to the result, the quick filter takes the first Esc.
    h.window.dispatch(Msg::HistoryBack);
    h.wait("back in the results", &|| h.in_results());
    h.window.panel(Side::Left).focus_list();
    h.act("search");
    Harness::pump(Duration::from_millis(300));
    h.press(&["Escape"]);
    assert!(h.in_results(), "Esc closes the quick filter first");
    h.window.panel(Side::Left).focus_list();
    h.press(&["Escape"]);
    h.wait("back in the folder", &|| {
        h.window.location(Side::Left) == Location::local(h.left())
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn refresh_drops_deleted_files_and_groups_without_a_new_search() {
    let h = Harness::new("duplicatesrefresh");
    find_default(&h);
    // Deleted behind the application's back: the result still lists them.
    std::fs::remove_file(h.left().join("b2.bin")).unwrap();
    std::fs::remove_file(h.left().join("photos/sub/a-copy.bin")).unwrap();
    std::fs::remove_file(h.left().join("photos/a.bin")).unwrap();
    assert_eq!(h.rows().len(), 4);
    let location = h.window.location(Side::Left);
    // The panel's refresh command (Ctrl+R) checks the result again.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.act("refresh");
    h.wait("no longer duplicated files gone", &|| h.rows().is_empty());
    assert_eq!(h.window.location(Side::Left), location, "still the result");
    assert!(h.in_results());
    assert_eq!(
        crate::tools::duplicates_view::info(&location)
            .unwrap()
            .summary
            .groups,
        0
    );
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn refresh_keeps_groups_that_are_still_duplicates_and_has_a_button() {
    let h = Harness::new("duplicatesrefreshkeeps");
    std::fs::write(h.left().join("b3.bin"), vec![b'B'; 500]).unwrap();
    h.window.dispatch(Msg::Refresh);
    h.search(&|_| {});
    h.wait("results listed", &|| h.in_results() && h.rows().len() == 5);
    std::fs::remove_file(h.left().join("b3.bin")).unwrap();
    std::fs::remove_file(h.left().join("photos/a.bin")).unwrap();
    let button = h.get::<gtk::Button>("search-chip-refresh");
    assert!(button.is_visible(), "the result has a refresh button");
    button.emit_clicked();
    h.wait("the lone survivor and the deleted file are gone", &|| {
        h.rows().len() == 2
    });
    let mut rows: Vec<String> = h.rows().into_iter().map(|(_, path)| path).collect();
    rows.sort();
    assert_eq!(rows, ["b.bin", "b2.bin"]);
    assert_eq!(
        crate::tools::duplicates_view::info(&h.window.location(Side::Left))
            .unwrap()
            .summary
            .groups,
        1
    );
    // A normal folder has no refresh button.
    crate::panel::results_view::leave(&h.window, Side::Left);
    h.wait("folder", &|| !h.in_results());
    assert!(!h.get::<gtk::Button>("search-chip-refresh").is_visible());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_progress_window_keeps_its_size_with_a_very_long_path() {
    let h = Harness::new("duplicatesprogresssize");
    let ops = h.window.operations();
    let short = Location::local(h.left().join("short"));
    ops.test_progress_update(Side::Left, &short);
    h.wait("progress window", &|| {
        ops.test_progress_window().is_some_and(|w| w.is_mapped())
    });
    Harness::pump(Duration::from_millis(500));
    let window = ops.test_progress_window().unwrap();
    let (width, height) = (window.width(), window.height());
    assert!(width > 0 && height > 0);
    let long = Location::local(h.left().join("very-long-folder-name".repeat(30)).join("x"));
    ops.test_progress_update(Side::Left, &long);
    Harness::pump(Duration::from_millis(600));
    assert_eq!(
        (window.width(), window.height()),
        (width, height),
        "a long path must not resize the progress window"
    );
    screenshot("duplicates-progress-long-path");
    ops.test_progress_update(Side::Left, &short);
    Harness::pump(Duration::from_millis(400));
    assert_eq!((window.width(), window.height()), (width, height));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_refresh_asked_while_one_runs_is_not_lost() {
    let h = Harness::new("duplicatesrefreshpending");
    find_default(&h);
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    // The first refresh runs, a file goes, and a second one is asked for at once.
    crate::tools::duplicates_view::refresh(&h.window, Side::Left);
    std::fs::remove_file(h.left().join("b2.bin")).unwrap();
    crate::tools::duplicates_view::refresh(&h.window, Side::Left);
    std::fs::remove_file(h.left().join("photos/a.bin")).unwrap();
    crate::tools::duplicates_view::refresh(&h.window, Side::Left);
    // b.bin lost its twin b2.bin and a-copy.bin lost a.bin: nothing is left.
    h.wait("the final state", &|| h.rows().is_empty());
}

fn buttons(root: &impl IsA<gtk::Widget>) -> Vec<gtk::Button> {
    fn walk(widget: &gtk::Widget, out: &mut Vec<gtk::Button>) {
        if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            out.push(button.clone());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            walk(&current, out);
            child = current.next_sibling();
        }
    }
    let mut out = Vec::new();
    walk(root.upcast_ref(), &mut out);
    out
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_background_job_comes_back_from_the_job_list_and_the_command() {
    let h = Harness::new("duplicatesbackground");
    let ops = h.window.operations();
    let (_, jobs_button, _, list) = h.window.operation_widgets();
    assert!(!jobs_button.is_visible());
    ops.show_background_jobs(); // no job: only a notice
    assert!(ops.test_progress_window().is_none());
    let spot = Location::local(h.left().join("photos"));
    ops.test_progress_update(Side::Left, &spot);
    h.wait("progress window", &|| {
        ops.test_progress_window().is_some_and(|w| w.is_mapped())
    });
    let first = ops.test_progress_window().unwrap();
    let background = |window: &gtk::Window| {
        buttons(window)
            .into_iter()
            .find(|b| b.label().as_deref() == Some("Background"))
            .expect("Background button")
    };
    background(&first).emit_clicked();
    assert!(ops.test_progress_window().is_none());
    assert!(jobs_button.is_visible(), "the indicator stays");
    // Back through the job list.
    let show = buttons(&list)
        .into_iter()
        .find(|b| b.tooltip_text().as_deref() == Some("Show progress") && b.label().is_some())
        .expect("row button");
    assert!(show.label().unwrap().starts_with("Found duplicate files"));
    show.emit_clicked();
    h.wait("window back", &|| {
        ops.test_progress_window().is_some_and(|w| w.is_mapped())
    });
    // The command does not duplicate the window.
    let again = ops.test_progress_window().unwrap();
    ops.show_background_jobs();
    assert_eq!(ops.test_progress_window().as_ref(), Some(&again));
    // Progress is live again.
    ops.test_progress_update(Side::Left, &Location::local(h.left().join("b.bin")));
    Harness::pump(Duration::from_millis(300));
    background(&again).emit_clicked();
    // The command with one job brings it back.
    ops.show_background_jobs();
    h.wait("window back by command", &|| {
        ops.test_progress_window().is_some_and(|w| w.is_mapped())
    });
    background(&ops.test_progress_window().unwrap()).emit_clicked();
    // Several jobs: the command opens the list instead.
    ops.test_insert_job(9_000_001, "Copied items", Side::Left);
    ops.show_background_jobs();
    Harness::pump(Duration::from_millis(300));
    assert!(ops.test_progress_window().is_none());
    assert!(jobs_button.popover().is_some_and(|p| p.is_visible()));
    assert_eq!(
        buttons(&list)
            .iter()
            .filter(|b| b.tooltip_text().as_deref() == Some("Show progress") && b.label().is_some())
            .count(),
        2
    );
    screenshot("jobs-list-two-jobs");
    // A row switches to that job.
    let copy = buttons(&list)
        .into_iter()
        .find(|b| b.label().is_some_and(|l| l.starts_with("Copied items")))
        .unwrap();
    copy.emit_clicked();
    assert_eq!(ops.test_progress_id(), Some(9_000_001));
    ops.test_remove_job(9_000_001);
    ops.test_remove_job(9_000_000);
    assert!(!jobs_button.is_visible());
}

fn find_in(root: &impl IsA<gtk::Widget>, name: &str) -> Option<gtk::Widget> {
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
    walk(root.upcast_ref(), name)
}

fn labels(root: &impl IsA<gtk::Widget>) -> Vec<String> {
    fn walk(widget: &gtk::Widget, out: &mut Vec<String>) {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            out.push(label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            walk(&current, out);
            child = current.next_sibling();
        }
    }
    let mut out = Vec::new();
    walk(root.upcast_ref(), &mut out);
    out
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn real_jobs_come_back_from_the_list_and_the_command_and_a_queued_one_says_so() {
    let h = Harness::new("duplicatesrealjobs");
    let ops = h.window.operations();
    let (_, jobs_button, _, list) = h.window.operation_widgets();
    let background = |window: &gtk::Window| {
        buttons(window)
            .into_iter()
            .find(|b| b.label().as_deref() == Some("Background"))
            .expect("Background button")
    };
    let rows = || {
        buttons(&list)
            .into_iter()
            .filter(|b| b.tooltip_text().as_deref() == Some("Show progress") && b.label().is_some())
            .collect::<Vec<_>>()
    };
    let start = || {
        let options = lcmd_core::duplicates::DuplicateOptions::new(vec![Location::local(h.left())]);
        ops.start_duplicate_search(options, Side::Left, Location::local(h.left()));
    };
    // The jobs wait at their start; parallelism is 1, so the second one queues.
    ops.test_hold_jobs();
    start();
    let first = ops.test_job_ids()[0];
    h.wait("first progress window", &|| {
        ops.test_progress_id() == Some(first)
            && ops.test_progress_window().is_some_and(|w| w.is_mapped())
    });
    background(&ops.test_progress_window().unwrap()).emit_clicked();
    assert!(ops.test_progress_window().is_none());
    start();
    let second = ops.test_job_ids()[1];
    h.wait("second progress window", &|| {
        ops.test_progress_id() == Some(second)
    });
    background(&ops.test_progress_window().unwrap()).emit_clicked();
    assert!(ops.test_progress_window().is_none());
    assert!(jobs_button.is_visible());
    h.wait("queued status of the second job", &|| {
        labels(&list)
            .iter()
            .filter(|t| *t == "Waiting in the queue")
            .count()
            == 1
    });
    assert_eq!(
        labels(&list)
            .iter()
            .filter(|t| *t == "Waiting in the queue")
            .count(),
        1,
        "only the second job waits"
    );
    // The command with two jobs opens the list.
    ops.show_background_jobs();
    Harness::pump(Duration::from_millis(300));
    assert!(jobs_button.popover().is_some_and(|p| p.is_visible()));
    screenshot("jobs-list-real-queued");
    // The first row brings the first job back, with live progress.
    assert_eq!(rows().len(), 2);
    rows()[0].emit_clicked();
    assert_eq!(ops.test_progress_id(), Some(first));
    let window = ops.test_progress_window().unwrap();
    let spot = Location::local(h.left().join("photos/a.bin"));
    ops.test_report_current(first, &spot);
    let current = find_in(&window, "job-current").expect("current label");
    assert!(
        current
            .downcast_ref::<gtk::Label>()
            .unwrap()
            .label()
            .contains("a.bin"),
        "the window shows the job's current item"
    );
    background(&window).emit_clicked();
    assert!(ops.test_progress_window().is_none());
    // The second row brings the queued job back.
    ops.show_background_jobs();
    Harness::pump(Duration::from_millis(300));
    rows()[1].emit_clicked();
    assert_eq!(ops.test_progress_id(), Some(second));
    assert!(
        labels(ops.test_progress_window().as_ref().unwrap())
            .iter()
            .any(|t| t == "Pause")
    );
    // Let them run: the window closes with its job, the list empties.
    ops.test_release_jobs();
    h.wait("jobs finished", &|| ops.test_jobs_idle());
    assert!(ops.test_progress_window().is_none());
    assert!(!jobs_button.is_visible());
}

/// Whether a label on screen shows `text`.
fn shows(widget: &gtk::Widget, text: &str) -> bool {
    if widget
        .downcast_ref::<gtk::Label>()
        .is_some_and(|label| label.is_mapped() && label.text().contains(text))
    {
        return true;
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if shows(&current, text) {
            return true;
        }
        child = current.next_sibling();
    }
    false
}

/// The dialog names the folder to search; `&` and `<` in it are text.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_dialog_shows_markup_characters_of_the_folder() {
    let h = Harness::new("dupmarkup");
    let odd = h.left().join("a&b 1");
    std::fs::create_dir_all(&odd).unwrap();
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.window.dispatch(Msg::Navigate(Location::local(&odd)));
    h.wait("the folder", &|| {
        h.window.location(Side::Left) == Location::local(&odd)
    });
    h.window.operations().find_duplicates();
    h.wait("duplicates dialog", &|| {
        h.find("duplicates-dialog-where").is_some()
    });
    h.wait("the folder in the dialog", &|| {
        shows(&h.get::<gtk::Widget>("duplicates-dialog-where"), "a&b 1")
    });
}

/// The question about last copies, waited for.
fn question(h: &Harness) -> crate::dialogs::question_dialog::QuestionDialog {
    h.wait("the question", &|| {
        h.window
            .operations()
            .test_alert()
            .is_some_and(|alert| alert.is_mapped())
    });
    h.window.operations().test_alert().unwrap()
}

fn respond(alert: &crate::dialogs::question_dialog::QuestionDialog, response: &str) {
    alert.emit_by_name::<()>("response", &[&response]);
    alert.force_close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn deleting_every_copy_asks_once_and_keep_one_of_each_unmarks() {
    let h = Harness::new("duplicateslast");
    find_default(&h);
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    // One copy of each group: no question beyond the usual one.
    h.act("mark-duplicates-but-first");
    h.wait("marks", &|| h.marked().len() == 2);
    h.act("delete");
    let alert = question(&h);
    assert_eq!(
        alert.heading().as_deref(),
        Some("Move 2 items to the trash?")
    );
    respond(&alert, "cancel");
    h.wait("closed", &|| !alert.is_mapped());

    h.act("mark-all");
    h.wait("all marked", &|| h.marked().len() == 4);
    h.act("delete");
    let alert = question(&h);
    assert_eq!(
        alert.heading().as_deref(),
        Some("Every copy is marked in 2 groups")
    );
    assert_eq!(
        alert.body(),
        "No copy of the files would be left in 2 groups.\n\n“Delete all” moves 4 items to the trash."
    );
    assert_eq!(alert.default_response().as_deref(), Some("keep"));
    screenshot("duplicates-last-copies");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    screenshot("duplicates-last-copies-dark");
    // The opening animation has to end first: libadwaita loses the sheet of a
    // dialog that becomes a bottom sheet while it still opens.
    Harness::pump(Duration::from_millis(600));
    h.window.set_default_size(360, 640);
    Harness::pump(Duration::from_millis(600));
    screenshot("duplicates-last-copies-360-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    Harness::pump(Duration::from_millis(400));
    screenshot("duplicates-last-copies-360");
    h.window.set_default_size(1100, 700);
    // Enter gives the safe answer: nothing is deleted.
    h.press(&["Return"]);
    h.wait("one of each unmarked", &|| {
        h.marked() == ["b2.bin", "photos/sub/a-copy.bin"]
    });
    assert!(h.left().join("b.bin").exists() && h.left().join("photos/a.bin").exists());
    assert!(h.left().join("b2.bin").exists());

    // Deleting for good keeps its own question after "Delete all".
    h.act("mark-all");
    h.wait("all marked", &|| h.marked().len() == 4);
    h.act("delete-permanent");
    let alert = question(&h);
    assert_eq!(
        alert.body(),
        "No copy of the files would be left in 2 groups."
    );
    respond(&alert, "all");
    h.wait("the question about deleting for good", &|| {
        h.window
            .operations()
            .test_alert()
            .is_some_and(|alert| alert.heading().as_deref() == Some("Delete 4 items permanently?"))
    });
    respond(&question(&h), "cancel");
    assert_eq!(h.rows().len(), 4);

    // Cancel deletes nothing; "Delete all" moves to the trash at once, with
    // no second question although "Confirm before deleting" is on.
    assert!(h.window.config_snapshot().general.confirm_delete);
    h.act("delete");
    let alert = question(&h);
    respond(&alert, "cancel");
    h.wait("closed", &|| !alert.is_mapped());
    assert_eq!(h.rows().len(), 4);
    h.act("delete");
    respond(&question(&h), "all");
    h.wait("all gone", &|| h.rows().is_empty());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn copies_hidden_by_a_filter_count_in_the_question() {
    let h = Harness::new("duplicateshidden");
    find_default(&h);
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.act("mark-all");
    h.wait("all marked", &|| h.marked().len() == 4);
    // Only a-copy.bin stays shown: deleting takes it, the hidden a.bin stays.
    h.window.dispatch(Msg::SetQuickFilter {
        side: Side::Left,
        query: "a-".into(),
        mode: lcmd_core::state::tab::QuickFilterMode::default(),
    });
    h.wait("filtered", &|| {
        h.window
            .with_active_tab(Side::Left, |tab| tab.visible_entries().count())
            == 1
    });
    h.act("delete");
    let alert = question(&h);
    assert_eq!(
        alert.heading().as_deref(),
        Some("Every copy is marked in 1 group")
    );
    assert_eq!(
        alert.body(),
        "The filter hides marked copies in 1 group. Hidden files are not deleted.\n\n\
         “Delete all” moves 1 item to the trash."
    );
    respond(&alert, "cancel");
}
