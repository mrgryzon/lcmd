//! GUI test of the trash: trash files, open the trash, see where they came from,
//! browse a folder, restore (with a conflict), delete for good, empty it. The trash
//! is the test script's isolated `XDG_DATA_HOME`; never the user's.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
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
    data_home: PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        // The trash crate (GVfs's daemon runs with the session bus's environment, not
        // this process's isolated one).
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
        // Files live in the data home itself: the same mount as the trash.
        let root = data_home.join(format!("{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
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
            data_home,
        };
        assert!(harness.wait(&|| harness.names(Side::Left).is_some()));
        harness
    }

    #[allow(clippy::unused_self)]
    fn wait(&self, done: &dyn Fn() -> bool) -> bool {
        pump(PATIENCE_SECS, done)
    }

    /// The names listed by the panel of `side` (None until its listing arrived).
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
        let found = pump(PATIENCE_SECS, &|| {
            (0..selection.n_items()).any(|index| self.object_name(side, index) == name)
        });
        assert!(found, "{name} is not listed");
        let index = (0..selection.n_items())
            .find(|index| self.object_name(side, *index) == name)
            .unwrap();
        selection.set_selected(index);
    }

    fn object_name(&self, side: Side, index: u32) -> String {
        self.window
            .panel(side)
            .selection()
            .item(index)
            .and_downcast::<crate::panel::entry_object::EntryObject>()
            .and_then(|object| object.entry())
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
    }

    fn jobs_idle(&self) -> bool {
        self.window.operations().test_jobs_idle()
    }

    /// Answers the confirmation dialog of the last command.
    fn answer(&self, response: &str) {
        assert!(self.wait(&|| self.window.operations().test_alert().is_some()));
        let alert = self.window.operations().test_alert().unwrap();
        alert.emit_by_name::<()>("response", &[&response]);
        alert.close();
        assert!(self.wait(&|| self.window.operations().test_alert().is_none()));
    }

    fn trash_files(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(self.data_home.join("Trash/files"))
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn trash(&self, name: &str) {
        self.select(Side::Left, name);
        self.activate("delete");
        self.answer("trash");
        let path = self.left.join(name);
        assert!(
            self.wait(&|| !path.exists() && self.jobs_idle()),
            "{name} trashed"
        );
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn labels_of(root: &gtk::Widget, found: &mut Vec<gtk::Label>) {
    if let Some(label) = root.downcast_ref::<gtk::Label>() {
        found.push(label.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        labels_of(&current, found);
        child = current.next_sibling();
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn trash_path_bar_shows_a_title_and_long_original_locations_keep_both_ends() {
    let h = Harness::new("trashbar");
    let deep = h
        .left
        .join("a-rather-long-folder-name-to-fill-the-column/and-another-one-below-it/Projects");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::create_dir_all(h.left.join("album/inner")).unwrap();
    std::fs::write(deep.join("report.txt"), "report").unwrap();
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.window.dispatch(Msg::Navigate(Location::local(&deep)));
    assert!(h.listed(Side::Left, &["report.txt"]));
    h.select(Side::Left, "report.txt");
    h.activate("delete");
    h.answer("trash");
    assert!(h.wait(&|| !deep.join("report.txt").exists() && h.jobs_idle()));
    h.window.dispatch(Msg::Navigate(Location::local(&h.left)));
    assert!(h.listed(
        Side::Left,
        &["a-rather-long-folder-name-to-fill-the-column", "album"]
    ));
    h.trash("album");

    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.activate("show-trash");
    assert!(h.listed(Side::Right, &["album", "report.txt"]));
    assert_eq!(h.window.path_entry().text(), "Trash");

    // The origin column keeps both ends and shows the whole path in a tooltip.
    let origin = deep.to_string_lossy().into_owned();
    let panel = h.window.panel(Side::Right);
    let find = || {
        let mut labels = Vec::new();
        labels_of(panel.view().upcast_ref(), &mut labels);
        labels
            .into_iter()
            .find(|label| label.text() == origin && label.is_mapped())
    };
    assert!(h.wait(&|| find().is_some()));
    let label = find().unwrap();
    assert_eq!(label.ellipsize(), gtk::pango::EllipsizeMode::Middle);
    assert_eq!(label.tooltip_text().as_deref(), Some(origin.as_str()));
    crate::places::gui_tests::places_tests::screenshot("trash-panel");

    // Inside a trashed folder the bar names the way; the title is not a path.
    h.select(Side::Right, "album");
    h.activate("open");
    assert!(h.listed(Side::Right, &["inner"]));
    let bar = h.window.path_entry();
    assert_eq!(bar.text(), "Trash › album");
    bar.emit_activate();
    pump(1, &|| false);
    assert_eq!(bar.text(), "Trash › album");
    assert!(lcmd_core::trash::is_trash(&h.window.location(Side::Right)));

    // A real path typed over the title navigates there.
    bar.set_text(&h.left.to_string_lossy());
    bar.emit_activate();
    assert!(h.wait(&|| h.window.location(Side::Right) == Location::local(&h.left)));
    assert_eq!(
        h.window.path_entry().text(),
        h.left.to_string_lossy().as_ref()
    );
}

/// Whether a label somewhere in `widget` reads `text`.
fn says(widget: &gtk::Widget, text: &str) -> bool {
    widget
        .downcast_ref::<gtk::Label>()
        .is_some_and(|label| label.text() == text)
        || std::iter::successors(widget.first_child(), gtk::Widget::next_sibling)
            .any(|child| says(&child, text))
}

/// Whether a toast is on screen.
fn shows_toast(widget: &gtk::Widget) -> bool {
    widget.css_name() == "toast"
        || std::iter::successors(widget.first_child(), gtk::Widget::next_sibling)
            .any(|child| shows_toast(&child))
}

/// Every label in `widget`, for the message of a failed wait.
fn all_texts(widget: &gtk::Widget) -> Vec<String> {
    let mut texts: Vec<_> = widget
        .downcast_ref::<gtk::Label>()
        .map(|label| label.text().to_string())
        .into_iter()
        .collect();
    for child in std::iter::successors(widget.first_child(), gtk::Widget::next_sibling) {
        texts.extend(all_texts(&child));
    }
    texts
}

fn column_titles(window: &LcmdWindow, side: Side) -> Vec<String> {
    let columns = window.panel(side).view().columns();
    (0..columns.n_items())
        .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
        .filter(gtk::ColumnViewColumn::is_visible)
        .filter_map(|column| column.title().map(|title| title.to_string()))
        .collect()
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn trash_shows_original_locations_restores_and_deletes_for_good() {
    let h = Harness::new("trashtest");
    std::fs::write(h.left.join("report.txt"), "report").unwrap();
    std::fs::create_dir_all(h.left.join("album/inner")).unwrap();
    std::fs::write(h.left.join("album/inner/song.txt"), "song").unwrap();
    std::fs::write(h.left.join("keep.txt"), "keep").unwrap();
    assert!(h.listed(Side::Left, &["album", "keep.txt", "report.txt"]));

    // Outside the trash: Restore and Empty trash are refused with a reason.
    for action in ["restore", "empty-trash"] {
        let denial = h.window.action_denial(action).expect(action);
        assert_eq!(denial.reason, "This works only in the trash", "{action}");
    }

    h.trash("report.txt");
    h.trash("album");
    assert_eq!(h.trash_files(), ["album", "report.txt"]);

    // The trash in the right panel; copying into it is refused with a reason.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.activate("show-trash");
    assert!(h.listed(Side::Right, &["album", "report.txt"]));
    assert_eq!(h.window.location(Side::Right), lcmd_core::trash::root());
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    assert!(h.wait(&|| h.window.action_denial("copy").is_some()));
    assert_eq!(
        h.window.action_denial("copy").unwrap().reason,
        "Items in the trash can only be restored, copied out or deleted"
    );
    assert!(h.window.action_denial("restore").is_some());

    // Name, size, original location and deletion date are shown.
    assert_eq!(
        column_titles(&h.window, Side::Right),
        ["Name", "Size", "Original location", "Deleted"]
    );
    let panel = h.window.panel(Side::Right);
    let selection = panel.selection();
    let object = (0..selection.n_items())
        .filter_map(|index| {
            selection
                .item(index)
                .and_downcast::<crate::panel::entry_object::EntryObject>()
        })
        .find(|object| object.name() == "report.txt")
        .unwrap();
    assert_eq!(object.origin(), h.left.to_string_lossy());
    assert_ne!(object.deleted(), "");
    assert_eq!(object.size(), crate::appearance::size_format::format(6));

    // Browse the trashed folder, read-only.
    h.select(Side::Right, "album");
    h.activate("open");
    assert!(h.listed(Side::Right, &["inner"]));
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    assert!(h.wait(&|| h.window.action_denial("restore").is_some()));
    assert!(h.window.action_denial("delete").is_some());
    h.activate("parent");
    assert!(h.listed(Side::Right, &["album", "report.txt"]));

    // Restore the file: it is back, the trash no longer lists it.
    h.select(Side::Right, "report.txt");
    assert!(h.wait(&|| h.window.action_denial("restore").is_none()));
    h.activate("restore");
    assert!(h.wait(&|| h.left.join("report.txt").exists() && h.jobs_idle()));
    assert_eq!(
        std::fs::read_to_string(h.left.join("report.txt")).unwrap(),
        "report"
    );
    assert!(h.listed(Side::Right, &["album"]));
    assert!(h.listed(Side::Left, &["keep.txt", "report.txt"]));

    // Restore the folder into a place that is gone and over a taken name.
    std::fs::remove_dir_all(&h.left).unwrap();
    std::fs::create_dir_all(&h.left).unwrap();
    std::fs::write(h.left.join("album"), "in the way").unwrap();
    h.select(Side::Right, "album");
    h.activate("restore");
    assert!(h.wait(&|| h.window.operations().test_question().is_some()));
    assert_eq!(
        std::fs::read_to_string(h.left.join("album")).unwrap(),
        "in the way",
        "nothing is overwritten before the answer"
    );
    // A folder and a file cannot replace each other: only what keeps both is
    // offered.
    let question = h.window.operations().test_question().unwrap();
    assert_eq!(question.heading().as_deref(), Some("Name already taken"));
    assert!(question.has_response("abort") && question.has_response("skip"));
    assert_eq!(
        crate::operations::conflict_choice::choices_of(&question),
        ["rename", "rename_existing"]
    );
    assert_eq!(question.default_response().as_deref(), Some("skip"));
    // The source is named, not the file of its record in the trash.
    let mut labels = Vec::new();
    labels_of(
        h.window.operations().test_question().unwrap().upcast_ref(),
        &mut labels,
    );
    assert!(
        labels
            .iter()
            .any(|label| label.text().starts_with("Trash\n"))
    );
    assert!(!labels.iter().any(|label| label.text().contains("trash:")));
    h.window
        .operations()
        .test_question()
        .unwrap()
        .emit_by_name::<()>("response", &[&"rename"]);
    assert!(h.wait(&|| h.jobs_idle()));
    assert_eq!(
        std::fs::read_to_string(h.left.join("album")).unwrap(),
        "in the way"
    );
    assert_eq!(
        std::fs::read_to_string(h.left.join("album (1)/inner/song.txt")).unwrap(),
        "song"
    );
    assert!(h.listed(Side::Right, &[]));

    // Delete permanently from the trash: F8 asks in words that say so.
    std::fs::write(h.left.join("report.txt"), "again").unwrap();
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.window.dispatch(Msg::Refresh);
    assert!(h.listed(Side::Left, &["album", "album (1)", "report.txt"]));
    h.trash("report.txt");
    assert!(h.listed(Side::Right, &["report.txt"]));
    h.select(Side::Right, "report.txt");
    h.activate("delete");
    let alert = h.window.operations().test_alert().expect("confirmation");
    assert!(alert.heading().unwrap().contains("permanently"));
    h.answer("delete");
    assert!(h.wait(&|| h.trash_files().is_empty() && h.jobs_idle()));
    assert!(h.listed(Side::Right, &[]));

    // Empty trash: a confirmation with the item count, then everything is gone.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    assert!(h.wait(&|| h.window.operations().test_alert().is_none()));
    h.activate("empty-trash");
    // Nothing to empty: a notice, no dialog.
    pump(1, &|| false);
    assert!(h.window.operations().test_alert().is_none());
    std::fs::write(h.left.join("one.txt"), "1").unwrap();
    std::fs::write(h.left.join("two.txt"), "2").unwrap();
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.window.dispatch(Msg::Refresh);
    assert!(h.listed(Side::Left, &["album", "album (1)", "one.txt", "two.txt"]));
    h.trash("one.txt");
    h.trash("two.txt");
    assert!(h.listed(Side::Right, &["one.txt", "two.txt"]));
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.activate("empty-trash");
    let alert = h.window.operations().test_alert().expect("confirmation");
    assert_eq!(alert.heading().as_deref(), Some("Empty the trash?"));
    assert!(alert.body().contains("2 items"), "{}", alert.body());
    h.answer("empty");
    assert!(h.wait(&|| h.trash_files().is_empty() && h.jobs_idle()));
    assert!(h.listed(Side::Right, &[]));
    let _ = (Path::new("."), &h.right);
}

/// A trashed folder with read-only folders inside (a Go module cache, an extracted
/// archive) and a link to a read-only folder outside the trash: Empty trash removes
/// it without an error, and the link's target is left as it was.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn trash_empties_folders_with_read_only_folders_inside() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let chmod = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let h = Harness::new("trashreadonly");
    let target = h.right.join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("precious.txt"), "precious").unwrap();
    chmod(&target, 0o555);
    let cache = h.left.join("modcache");
    std::fs::create_dir_all(cache.join("pkg/v1/inner")).unwrap();
    std::fs::write(cache.join("pkg/v1/go.mod"), "module x").unwrap();
    std::fs::write(cache.join("pkg/v1/inner/a.go"), "package a").unwrap();
    std::fs::create_dir_all(cache.join("private")).unwrap();
    std::fs::write(cache.join("private/key"), "k").unwrap();
    symlink(&target, cache.join("pkg/link")).unwrap();
    chmod(&cache.join("pkg/v1/inner"), 0o555);
    chmod(&cache.join("pkg/v1"), 0o555);
    chmod(&cache.join("private"), 0o500);
    assert!(h.listed(Side::Left, &["modcache"]));
    h.trash("modcache");
    assert_eq!(h.trash_files(), ["modcache"]);

    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.activate("show-trash");
    assert!(h.listed(Side::Right, &["modcache"]));
    h.activate("empty-trash");
    h.answer("empty");
    assert!(
        h.wait(&|| h.jobs_idle() || h.window.operations().test_question().is_some()),
        "the job ends"
    );
    assert!(
        h.window.operations().test_question().is_none(),
        "no error is asked about"
    );
    assert!(h.trash_files().is_empty(), "{:?}", h.trash_files());
    assert!(h.listed(Side::Right, &[]));
    let info = std::fs::read_dir(h.data_home.join("Trash/info")).map_or(0, Iterator::count);
    assert_eq!(info, 0, "the records are gone too");
    assert_eq!(
        std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o555
    );
    assert_eq!(
        std::fs::read_to_string(target.join("precious.txt")).unwrap(),
        "precious"
    );
    chmod(&target, 0o755);
}

/// The system trash, counting how often all of it is read.
#[derive(Default)]
struct CountedTrash {
    lists: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl lcmd_core::trash::TrashBackend for CountedTrash {
    fn list(&self) -> Result<Vec<lcmd_core::trash::TrashItem>, lcmd_core::VfsError> {
        self.lists.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        lcmd_core::trash::SystemTrash.list()
    }

    /// Looking one item up is no reading of the panel.
    fn find(&self, id: &str) -> Result<Option<lcmd_core::trash::TrashItem>, lcmd_core::VfsError> {
        lcmd_core::trash::SystemTrash.find(id)
    }

    fn change_stamp(&self) -> Option<(u64, std::time::SystemTime)> {
        lcmd_core::trash::SystemTrash.change_stamp()
    }

    fn content(&self, item: &lcmd_core::trash::TrashItem) -> Option<Location> {
        lcmd_core::trash::SystemTrash.content(item)
    }

    fn restore(
        &self,
        item: &lcmd_core::trash::TrashItem,
        destination: &Path,
    ) -> Result<(), lcmd_core::VfsError> {
        lcmd_core::trash::SystemTrash.restore(item, destination)
    }

    fn purge(&self, item: &lcmd_core::trash::TrashItem) -> Result<(), lcmd_core::VfsError> {
        lcmd_core::trash::SystemTrash.purge(item)
    }
}

/// A panel of the trash reads it again after a job only when it has changed,
/// also when another program changed it.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_job_that_leaves_the_trash_alone_does_not_read_it_again() {
    use lcmd_core::PlatformServices;
    let h = Harness::new("trashreads");
    let counted = CountedTrash::default();
    let lists = counted.lists.clone();
    let count = move || lists.load(std::sync::atomic::Ordering::SeqCst);
    h.window.registry().register_scheme(
        lcmd_core::trash::SCHEME,
        std::sync::Arc::new(lcmd_core::trash::TrashVfs::new(std::sync::Arc::new(
            counted,
        ))),
    );
    for name in ["gone.txt", "one.txt", "two.txt", "other.txt"] {
        std::fs::write(h.left.join(name), name).unwrap();
    }
    assert!(h.listed(Side::Left, &["gone.txt", "one.txt", "other.txt", "two.txt"]));
    h.trash("gone.txt");
    // Left alone for a while, as a full trash mostly is.
    pump(3, &|| false);
    // The job that trashed the file looked at the trash for its undo record.
    let by_the_job = count();
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.activate("show-trash");
    assert!(h.listed(Side::Right, &["gone.txt"]));
    // Whatever follows the first listing is over.
    pump(2, &|| false);
    let read = count();
    // Once, also where the trash is watched: what is reported then, with
    // nothing changed, does not read it again.
    assert_eq!(read, by_the_job + 1);

    let delete = |name: &str| {
        h.select(Side::Left, name);
        h.activate("delete-permanent");
        h.answer("delete");
        let path = h.left.join(name);
        assert!(h.wait(&|| !path.exists() && h.jobs_idle()), "{name}");
    };
    delete("one.txt");
    pump(2, &|| false);
    assert_eq!(count(), read, "nothing changed in the trash");

    // Another program trashes a file: the next job shows it.
    lcmd_core::BasicPlatform
        .trash(&[Location::local(h.left.join("other.txt"))])
        .unwrap();
    delete("two.txt");
    assert!(h.listed(Side::Right, &["gone.txt", "other.txt"]));
    assert_eq!(count(), read + 1);
}

/// The item under the cursor leaves the trash (moved out): the cursor goes to
/// the one that takes its place, not to the top.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn trash_keeps_the_cursor_in_place_after_a_move_out() {
    let h = Harness::new("trashcursor");
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        std::fs::write(h.left.join(name), name).unwrap();
    }
    h.window.dispatch(Msg::Refresh);
    assert!(h.listed(Side::Left, &["a.txt", "b.txt", "c.txt", "d.txt"]));
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        h.trash(name);
    }
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("show-trash");
    assert!(h.listed(Side::Left, &["a.txt", "b.txt", "c.txt", "d.txt"]));
    h.select(Side::Left, "c.txt");
    h.activate("move");
    assert!(h.wait(&|| h.window.operations().test_has_form()));
    h.window.operations().test_submit_form("Move");
    assert!(h.wait(&|| h.right.join("c.txt").exists() && h.jobs_idle()));
    assert!(h.listed(Side::Left, &["a.txt", "b.txt", "d.txt"]));
    pump(2, &|| false);
    let cursor = h
        .window
        .state_snapshot()
        .panel(Side::Left)
        .active_tab()
        .cursor
        .clone();
    let under = cursor.map(|key| key.name.to_string_lossy().into_owned());
    assert_eq!(under.as_deref(), Some("d.txt"));
}

/// The message after "Empty trash" says how many items were emptied.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn trash_empty_message_counts_the_items() {
    let h = Harness::new("trashcount");
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(h.left.join(name), name).unwrap();
    }
    h.window.dispatch(Msg::Refresh);
    assert!(h.listed(Side::Left, &["a.txt", "b.txt", "c.txt"]));
    for name in ["a.txt", "b.txt", "c.txt"] {
        h.trash(name);
    }
    // The messages of those moves leave first: a new one waits behind them.
    assert!(pump(PATIENCE_SECS, &|| !shows_toast(h.window.upcast_ref())));
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("show-trash");
    assert!(h.listed(Side::Left, &["a.txt", "b.txt", "c.txt"]));
    h.activate("empty-trash");
    h.answer("empty");
    assert!(
        pump(PATIENCE_SECS, &|| says(
            h.window.upcast_ref(),
            "Emptied the trash · 3 items"
        )),
        "{:?}",
        all_texts(h.window.upcast_ref())
            .into_iter()
            .filter(|text| text.contains("trash"))
            .collect::<Vec<_>>()
    );
}

/// Enter on a link in the trash says why nothing opens, instead of starting a
/// file manager on an empty window.
#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn trash_enter_on_a_link_says_how_to_open_it() {
    let h = Harness::new("trashlink");
    let folder = h.root.join("folder");
    std::fs::create_dir(&folder).unwrap();
    std::os::unix::fs::symlink(&folder, h.left.join("to-folder")).unwrap();
    std::os::unix::fs::symlink("nowhere", h.left.join("dangling")).unwrap();
    h.window.dispatch(Msg::Refresh);
    assert!(h.listed(Side::Left, &["dangling", "to-folder"]));
    for name in ["to-folder", "dangling"] {
        h.trash(name);
    }
    assert!(pump(PATIENCE_SECS, &|| !shows_toast(h.window.upcast_ref())));
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("show-trash");
    assert!(h.listed(Side::Left, &["dangling", "to-folder"]));
    for name in ["to-folder", "dangling"] {
        h.select(Side::Left, name);
        h.activate("open");
        let message =
            format!("{name} is a link. Restore it or copy it out of the trash to open it.");
        assert!(
            pump(PATIENCE_SECS, &|| says(h.window.upcast_ref(), &message)),
            "{:?}",
            all_texts(h.window.upcast_ref())
        );
        assert_eq!(h.window.location(Side::Left), lcmd_core::trash::root());
        assert!(h.window.visible_dialog().is_none());
    }
}

/// A trash that only names its items, as the Recycle Bin.
struct ClosedTrash;

impl lcmd_core::trash::TrashBackend for ClosedTrash {
    fn list(&self) -> Result<Vec<lcmd_core::trash::TrashItem>, lcmd_core::VfsError> {
        lcmd_core::trash::SystemTrash.list()
    }

    fn content(&self, _item: &lcmd_core::trash::TrashItem) -> Option<Location> {
        None
    }

    fn shows_content(&self) -> bool {
        false
    }

    fn restore(
        &self,
        item: &lcmd_core::trash::TrashItem,
        destination: &Path,
    ) -> Result<(), lcmd_core::VfsError> {
        lcmd_core::trash::SystemTrash.restore(item, destination)
    }

    fn purge(&self, item: &lcmd_core::trash::TrashItem) -> Result<(), lcmd_core::VfsError> {
        lcmd_core::trash::SystemTrash.purge(item)
    }
}

/// Where the trash cannot be browsed, Enter and Right say what to do
/// and the panel stays where it is; the same is said of a path typed there.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn trash_enter_where_items_do_not_open_says_to_restore_first() {
    let h = Harness::new("trashclosed");
    h.window.registry().register_scheme(
        lcmd_core::trash::SCHEME,
        std::sync::Arc::new(lcmd_core::trash::TrashVfs::new(std::sync::Arc::new(
            ClosedTrash,
        ))),
    );
    std::fs::create_dir(h.left.join("folder")).unwrap();
    std::fs::write(h.left.join("notes.txt"), "x").unwrap();
    h.window.dispatch(Msg::Refresh);
    let both = ["folder", "notes.txt"];
    assert!(h.listed(Side::Left, &both));
    for name in both {
        h.trash(name);
    }
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("show-trash");
    assert!(h.listed(Side::Left, &both));
    let message = "Items in the trash cannot be opened or read there. Restore the item first.";
    for name in both {
        // The second as Right does it; "Browse inside" is off in the trash.
        let ways: [(&str, &dyn Fn()); 2] = [
            ("Enter", &|| h.activate("open")),
            ("Right", &|| h.window.enter_archive()),
        ];
        for (way, open) in ways {
            assert!(pump(PATIENCE_SECS, &|| !shows_toast(h.window.upcast_ref())));
            h.select(Side::Left, name);
            open();
            assert!(
                pump(PATIENCE_SECS, &|| says(h.window.upcast_ref(), message)),
                "{name} {way}: {:?}",
                all_texts(h.window.upcast_ref())
            );
            assert_eq!(h.window.location(Side::Left), lcmd_core::trash::root());
        }
    }
    let folder = h
        .window
        .state_snapshot()
        .panel(Side::Left)
        .active_tab()
        .listing
        .entries
        .iter()
        .find(|entry| entry.name == "folder")
        .map(|entry| entry.location.clone())
        .unwrap();
    let error = h
        .window
        .registry()
        .resolve(&folder)
        .read_dir(&folder, &lcmd_core::CancelToken::default(), &mut |_| {})
        .unwrap_err();
    assert_eq!(error.to_string(), message);
}

/// The tools that cut, join and check files are not offered for items in the
/// trash, neither in the menu nor as commands.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn trash_offers_no_split_combine_or_checksums() {
    fn offers(model: &gio::MenuModel, action: &str) -> bool {
        (0..model.n_items()).any(|index| {
            model
                .item_attribute_value(index, "action", None)
                .and_then(|value| value.str().map(|name| name == action))
                .unwrap_or_default()
                || [gio::MENU_LINK_SECTION, gio::MENU_LINK_SUBMENU]
                    .into_iter()
                    .filter_map(|kind| model.item_link(index, kind))
                    .any(|linked| offers(&linked, action))
        })
    }

    let h = Harness::new("trashtools");
    // A part of a split file, which is also offered for combining, and a list
    // of checksums.
    let names = ["big.bin.001", "list.sha256"];
    for name in names {
        std::fs::write(h.left.join(name), name).unwrap();
    }
    h.window.dispatch(Msg::Refresh);
    assert!(h.listed(Side::Left, &names));
    for name in names {
        h.trash(name);
    }
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("show-trash");
    assert!(h.listed(Side::Left, &names));
    for name in names {
        h.select(Side::Left, name);
        let entry = h.window.panel(Side::Left).selected_entry().unwrap();
        let menu = h.window.interactions().test_item_menu(&entry);
        let menu = menu.upcast_ref::<gio::MenuModel>();
        assert!(offers(menu, "win.restore"), "{name}");
        for action in ["win.split", "win.combine", "win.checksum-verify"] {
            assert!(!offers(menu, action), "{name}: {action}");
        }
        for action in [
            "split",
            "combine",
            "encode",
            "decode",
            "checksum-create",
            "checksum-verify",
        ] {
            assert!(
                h.wait(&|| h
                    .window
                    .lookup_action(action)
                    .and_downcast::<gio::SimpleAction>()
                    .is_some_and(|action| !action.is_enabled())),
                "{name}: {action} is enabled"
            );
        }
    }
    crate::places::gui_tests::places_tests::screenshot("trash-tools");
    let entry = h.window.panel(Side::Left).selected_entry().unwrap();
    let popover =
        h.window
            .interactions()
            .show_context_menu(Side::Left, Some(&entry), (120.0, 80.0));
    assert!(popover.is_some());
    crate::places::gui_tests::places_tests::screenshot("trash-menu");
}

/// Undo after a restore or a move out of the trash says that it cannot be
/// undone, and names what the next Undo takes: never the "move to trash" of
/// an item that is out of the trash again.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn trash_undo_after_a_restore_or_move_out_says_why_it_cannot() {
    let h = Harness::new("trashundo");
    for name in ["a.txt", "b.txt"] {
        std::fs::write(h.left.join(name), name).unwrap();
    }
    h.window.dispatch(Msg::Refresh);
    assert!(h.listed(Side::Left, &["a.txt", "b.txt"]));
    h.trash("a.txt");
    h.trash("b.txt");
    assert!(pump(PATIENCE_SECS, &|| !shows_toast(h.window.upcast_ref())));
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("show-trash");
    assert!(h.listed(Side::Left, &["a.txt", "b.txt"]));
    let says_and_keeps = |restored: &str, message: &str| {
        assert!(pump(PATIENCE_SECS, &|| !shows_toast(h.window.upcast_ref())));
        h.activate("undo");
        assert!(
            pump(PATIENCE_SECS, &|| says(h.window.upcast_ref(), message)),
            "{:?}",
            all_texts(h.window.upcast_ref())
        );
        // Nothing was undone: the file is still out of the trash.
        assert!(h.jobs_idle());
        assert!(h.left.join(restored).exists() || h.right.join(restored).exists());
    };

    h.select(Side::Left, "b.txt");
    h.activate("move");
    assert!(h.wait(&|| h.window.operations().test_has_form()));
    h.window.operations().test_submit_form("Move");
    assert!(h.wait(&|| h.right.join("b.txt").exists() && h.jobs_idle()));
    // a.txt is still in the trash, so its step is next.
    says_and_keeps(
        "b.txt",
        "Restoring or moving out of the trash cannot be undone. \
         Undo again for “Undo moving 1 item to the trash”.",
    );
    crate::places::gui_tests::places_tests::screenshot("trash-undo-refused");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    crate::places::gui_tests::places_tests::screenshot("trash-undo-refused-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);

    assert!(h.listed(Side::Left, &["a.txt"]));
    h.select(Side::Left, "a.txt");
    h.activate("restore");
    assert!(h.wait(&|| h.left.join("a.txt").exists() && h.jobs_idle()));
    // Nothing is left to undo.
    says_and_keeps(
        "a.txt",
        "Restoring or moving out of the trash cannot be undone",
    );
}

/// Where the trash cannot take an item, it stays as it is until the user says
/// that it is to be deleted permanently.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn without_a_trash_f8_asks_before_anything_is_deleted() {
    let h = Harness::new("notrash");
    std::fs::create_dir_all(h.left.join("folder/locked")).unwrap();
    std::fs::write(h.left.join("folder/locked/f"), "data").unwrap();
    // A file where the home trash would be: it cannot be made.
    let trash = h.data_home.join("Trash");
    std::fs::write(&trash, "in the way").unwrap();
    assert!(h.listed(Side::Left, &["folder"]));
    let kept = h.left.join("folder/locked/f");

    for response in ["skip", "delete"] {
        h.select(Side::Left, "folder");
        h.activate("delete");
        h.answer("trash");
        assert!(h.wait(&|| h.window.operations().test_question().is_some()));
        let dialog = h.window.operations().test_question().unwrap();
        let body = dialog.body();
        for part in [
            "1 item cannot be moved to the trash",
            "no trash for this location",
            "folder",
        ] {
            assert!(body.contains(part), "{part}: {body}");
        }
        assert_eq!(dialog.default_response().as_deref(), Some("skip"));
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "data");
        dialog.emit_by_name::<()>("response", &[&response]);
        dialog.close();
        drop(dialog);
        assert!(h.wait(&|| h.window.operations().test_question().is_none() && h.jobs_idle()));
        if response == "skip" {
            assert_eq!(std::fs::read_to_string(&kept).unwrap(), "data");
            // Nothing was moved, and the message says so.
            let message = "Nothing moved to the trash · 1 skipped (folder)";
            assert!(
                pump(PATIENCE_SECS, &|| says(h.window.upcast_ref(), message)),
                "{:?}",
                all_texts(h.window.upcast_ref())
            );
        }
    }
    assert!(h.wait(&|| !h.left.join("folder").exists()));
    assert_eq!(std::fs::read_to_string(&trash).unwrap(), "in the way");
}
