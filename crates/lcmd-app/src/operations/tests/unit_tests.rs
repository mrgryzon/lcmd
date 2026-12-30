use super::*;
use crate::tests::patience::{PATIENCE, PATIENCE_SECS};
use lcmd_core::JobEvent;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

#[test]
fn unpack_takes_every_marked_archive_and_skips_other_files() {
    let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
    assert_eq!(
        pick_archives(
            &lcmd_core::vfs::ArchiveVfs::default(),
            paths(&["/d/a.txt", "/d/one.zip", "/d/b.TAR.GZ", "/d/c.7z"])
        ),
        (paths(&["/d/one.zip", "/d/b.TAR.GZ", "/d/c.7z"]), 1)
    );
    assert_eq!(
        pick_archives(
            &lcmd_core::vfs::ArchiveVfs::default(),
            paths(&["/d/one.zip"])
        ),
        (paths(&["/d/one.zip"]), 0)
    );
    // No archive: nothing to unpack (the command only shows a notice).
    assert_eq!(
        pick_archives(
            &lcmd_core::vfs::ArchiveVfs::default(),
            paths(&["/d/data.bin", "/d/other.bin"])
        ),
        (Vec::<PathBuf>::new(), 2)
    );
    assert_eq!(
        pick_archives(&lcmd_core::vfs::ArchiveVfs::default(), paths(&[])),
        (Vec::<PathBuf>::new(), 0)
    );
}

#[test]
fn show_target_points_at_the_first_copied_item_or_the_new_path() {
    let root = std::env::temp_dir().join(format!("lcmd-show-target-{}", std::process::id()));
    std::fs::create_dir_all(root.join("dir")).unwrap();
    let sources = [Location::local("/src/a.txt"), Location::local("/src/b.txt")];
    let into_dir = ShowTarget::transfer(&sources, &Location::local(root.join("dir")), true);
    assert_eq!(into_dir.directory, Location::local(root.join("dir")));
    assert_eq!(
        into_dir.select,
        Some(Location::local(root.join("dir/a.txt")))
    );
    let renamed =
        ShowTarget::transfer(&sources[..1], &Location::local(root.join("new.txt")), false);
    assert_eq!(renamed.directory, Location::local(&root));
    assert_eq!(renamed.select, Some(Location::local(root.join("new.txt"))));
    let remote = Location::Remote {
        uri: "smb://host/share".into(),
    };
    let target = ShowTarget::transfer(&sources, &remote, false);
    assert_eq!((target.directory, target.select), (remote, None));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn new_names_must_be_a_single_path_component() {
    for name in ["a", "a b.txt", ".hidden", "a.b.c", "ü"] {
        assert!(valid_new_name(name), "{name}");
    }
    for name in ["", ".", "..", "a/b", "/a", "a\\b"] {
        assert!(!valid_new_name(name), "{name}");
    }
}

struct RemoteVfs {
    directory: bool,
    removed: Arc<AtomicBool>,
}

impl lcmd_core::Vfs for RemoteVfs {
    // The policy decides from these: `remove` is what the tests use; without
    // `WRITE` the default `info` would describe a read-only file system.
    fn capabilities(&self) -> lcmd_core::VfsCaps {
        lcmd_core::VfsCaps::REMOVE | lcmd_core::VfsCaps::WRITE
    }
    fn read_dir(
        &self,
        _: &Location,
        _: &lcmd_core::CancelToken,
        _: &mut dyn FnMut(Vec<lcmd_core::Entry>),
    ) -> Result<(), lcmd_core::VfsError> {
        Err(lcmd_core::VfsError::Unsupported)
    }
    fn stat(&self, location: &Location) -> Result<lcmd_core::Entry, lcmd_core::VfsError> {
        let kind = if self.directory {
            lcmd_core::EntryKind::Dir
        } else {
            lcmd_core::EntryKind::File
        };
        let mut item = (*entry("remote", kind)).clone();
        item.location = location.clone();
        Ok(item)
    }
    fn open_read(
        &self,
        _: &Location,
    ) -> Result<Box<dyn lcmd_core::ReadSeek + Send>, lcmd_core::VfsError> {
        Err(lcmd_core::VfsError::Unsupported)
    }
    fn open_write(
        &self,
        _: &Location,
        _: lcmd_core::WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, lcmd_core::VfsError> {
        Err(lcmd_core::VfsError::Unsupported)
    }
    fn create_dir(&self, _: &Location) -> Result<(), lcmd_core::VfsError> {
        Err(lcmd_core::VfsError::Unsupported)
    }
    fn remove(&self, _: &Location, recursive: bool) -> Result<(), lcmd_core::VfsError> {
        assert!(recursive);
        self.removed.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn rename(&self, _: &Location, _: &Location) -> Result<(), lcmd_core::VfsError> {
        Err(lcmd_core::VfsError::Unsupported)
    }
}

fn finished(events: &mpsc::Receiver<JobEvent>, id: JobId) -> Outcome {
    loop {
        if let JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        } = events.recv_timeout(PATIENCE).unwrap()
            && event_id == id
        {
            return outcome;
        }
    }
}

fn entry(name: &str, kind: lcmd_core::EntryKind) -> Arc<lcmd_core::Entry> {
    Arc::new(lcmd_core::Entry {
        name: name.into(),
        location: Location::local(name),
        kind,
        size: None,
        modified: None,
        created: None,
        attrs: lcmd_core::Attrs::default(),
        content_type: None,
        extra: lcmd_core::Properties::default(),
    })
}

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

/// Real key events through XTEST, so GTK routes them like a keyboard.
fn press(keys: &[&str]) {
    let status = crate::tests::test_input::command("send_keys")
        .args(keys)
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
    pump(1, &|| false);
}

fn find_entry(root: &impl IsA<gtk::Widget>, placeholder: &str) -> gtk::Entry {
    descendants(root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
        .find(|entry| entry.placeholder_text().unwrap_or_default() == placeholder)
        .unwrap_or_else(|| panic!("entry {placeholder} missing"))
}

fn find_named_entry(root: &impl IsA<gtk::Widget>, name: &str) -> gtk::Entry {
    descendants(root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
        .find(|entry| entry.widget_name() == name)
        .unwrap_or_else(|| panic!("entry {name} missing"))
}

/// F2 edits the cursor item's name in its row; Up/Down commit a changed
/// name and edit the neighbouring item, Escape cancels, Enter commits and
/// the cursor follows. Real key events, so no other shortcut may react.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn f2_inline_rename_moves_between_items_cancels_and_commits() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.inlinerenametest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let root = std::env::current_dir()
        .unwrap()
        .join(format!("target/inline-rename-test-{}", std::process::id()));
    let left = root.join("left");
    let right = root.join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt"] {
        std::fs::write(left.join(name), name).unwrap();
    }
    std::fs::create_dir_all(left.join("folder.d")).unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        lcmd_core::AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1000, 700);
    window.present();
    assert!(pump(PATIENCE_SECS, &|| contains(
        &window,
        Side::Left,
        &left.join("f.txt")
    )));
    let panel = window.panel(Side::Left);
    let focus_list = || {
        panel.focus_list();
        pump(1, &|| false);
    };
    let cursor_name = || {
        panel
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    };
    let editor_text = || {
        panel
            .editing_name_cell()
            .map(|editor| editor.text().to_string())
    };
    // Texts of the labels in the list row that has the keyboard focus.
    let focused_row = || {
        let mut widget = gtk::prelude::GtkWindowExt::focus(&window);
        while let Some(current) = widget {
            let kind = current.type_().name();
            if kind == "GtkColumnViewRowWidget" || kind == "GtkListItemWidget" {
                return descendants(&current)
                    .into_iter()
                    .filter_map(|child| child.downcast::<gtk::Label>().ok())
                    .map(|label| label.text().to_string())
                    .collect::<Vec<_>>();
            }
            widget = current.parent();
        }
        Vec::new()
    };
    let assert_row_focused = |name: &str, when: &str| {
        let row = focused_row();
        assert!(
            row.iter().any(|text| text == name) && !row.iter().any(|text| text == ".."),
            "{when}: keyboard focus is on row {row:?}, not {name}"
        );
    };
    let nothing_else_reacted = || {
        assert!(
            !window
                .state_snapshot()
                .active_tab()
                .filter
                .quick_filter
                .enabled(),
            "typing opened the quick filter"
        );
        assert!(
            window
                .command_line()
                .is_none_or(|line| line.entry().text().is_empty()),
            "the command line took keystrokes"
        );
        assert!(
            window.state_snapshot().active_tab().marks.is_empty(),
            "a key marked an item"
        );
    };

    // F2 on the first item (a folder): the whole name is selected, and the
    // editor shows the real name.
    assert!(pump(PATIENCE_SECS, &|| select(
        &window,
        Side::Left,
        &left.join("folder.d")
    )));
    focus_list();
    press(&["F2"]);
    assert!(
        pump(PATIENCE_SECS, &|| editor_text().is_some()),
        "F2 opened no editor"
    );
    assert_eq!(editor_text().as_deref(), Some("folder.d"));
    assert_eq!(
        panel.editing_name_cell().unwrap().selection_bounds(),
        Some((0, 8))
    );
    // Up stays on the first editable item (the ".." row is not editable).
    press(&["Up"]);
    assert_eq!(cursor_name().as_deref(), Some("folder.d"));
    assert_eq!(editor_text().as_deref(), Some("folder.d"));
    // Unchanged names do nothing when the editor moves on; files select
    // the base name only.
    press(&["Down"]);
    assert_eq!(cursor_name().as_deref(), Some("a.txt"));
    assert_eq!(editor_text().as_deref(), Some("a.txt"));
    assert_eq!(
        panel.editing_name_cell().unwrap().selection_bounds(),
        Some((0, 1))
    );
    press(&["Up"]);
    assert_eq!(cursor_name().as_deref(), Some("folder.d"));
    press(&["Down"]);
    assert_eq!(cursor_name().as_deref(), Some("a.txt"));
    assert!(left.join("folder.d").is_dir());

    // Type a new name (also a space and plain letters): Down renames and
    // edits the next item.
    press(&["x", "space", "y"]);
    assert_eq!(editor_text().as_deref(), Some("x y.txt"));
    nothing_else_reacted();
    press(&["Down"]);
    assert!(
        pump(PATIENCE_SECS, &|| left.join("x y.txt").exists()
            && !left.join("a.txt").exists()),
        "Down did not rename"
    );
    assert!(pump(PATIENCE_SECS, &|| cursor_name().as_deref() == Some("b.txt")));
    // The refresh after the rename must not close the next item's editor.
    pump(2, &|| false);
    assert_eq!(cursor_name().as_deref(), Some("b.txt"));
    assert_eq!(editor_text().as_deref(), Some("b.txt"));

    // Escape cancels and returns the focus to the list.
    press(&["q"]);
    assert_eq!(editor_text().as_deref(), Some("q.txt"));
    press(&["Escape"]);
    assert!(editor_text().is_none(), "Escape left the editor open");
    pump(1, &|| false);
    assert!(left.join("b.txt").exists() && !left.join("q.txt").exists());
    assert_eq!(cursor_name().as_deref(), Some("b.txt"));
    assert!(
        panel
            .view()
            .state_flags()
            .contains(gtk::StateFlags::FOCUS_WITHIN),
        "focus did not return to the list"
    );
    assert_row_focused("b.txt", "after Escape");

    // Enter commits, the cursor follows the renamed item.
    press(&["F2", "z"]);
    assert!(pump(PATIENCE_SECS, &|| editor_text().as_deref() == Some("z.txt")));
    // Sample the focused row all along: it must never be "..".
    let flashed = std::cell::Cell::new(false);
    let selection_flashed = std::cell::Cell::new(false);
    let watch = || {
        if focused_row().iter().any(|text| text == "..") {
            flashed.set(true);
        }
        // Row 0 is the ".." row: the selection must never visit it.
        if panel.selection().selected() == 0 {
            selection_flashed.set(true);
        }
    };
    press(&["Return"]);
    watch();
    assert!(
        pump(PATIENCE_SECS, &|| {
            watch();
            left.join("z.txt").exists() && !left.join("b.txt").exists()
        }),
        "Enter did not rename"
    );
    pump(3, &|| {
        watch();
        false
    });
    assert!(!flashed.get(), "the focus ring visited the \"..\" row");
    assert!(
        !selection_flashed.get(),
        "the selection visited the \"..\" row"
    );
    assert!(pump(PATIENCE_SECS, &|| cursor_name().as_deref() == Some("z.txt")));
    assert!(editor_text().is_none());
    // The focus ring must not visit the ".." row, right after the commit
    // and once the refresh has settled.
    assert_row_focused("z.txt", "after Enter");
    pump(2, &|| false);
    assert_row_focused("z.txt", "after the refresh");
    assert_eq!(cursor_name().as_deref(), Some("z.txt"));
    nothing_else_reacted();

    // Brief view edits in place as well.
    window.dispatch(lcmd_core::Msg::SetViewMode("brief".into()));
    pump(2, &|| false);
    assert!(pump(PATIENCE_SECS, &|| select(
        &window,
        Side::Left,
        &left.join("c.txt")
    )));
    focus_list();
    press(&["F2"]);
    assert!(pump(PATIENCE_SECS, &|| editor_text().as_deref() == Some("c.txt")));
    press(&["w"]);
    press(&["Return"]);
    assert!(
        pump(PATIENCE_SECS, &|| left.join("w.txt").exists()
            && !left.join("c.txt").exists()),
        "brief view did not rename"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// The toast after a copy has a Show button that navigates the target panel
/// to the destination with the cursor on the copied item.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn toast_show_navigates_to_the_copied_item() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.toastshowtest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let root = std::env::current_dir()
        .unwrap()
        .join(format!("target/toast-show-test-{}", std::process::id()));
    let left = root.join("left");
    let right = root.join("right");
    let elsewhere = root.join("elsewhere");
    for directory in [&left, &right, &elsewhere] {
        std::fs::create_dir_all(directory).unwrap();
    }
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(left.join(name), name).unwrap();
    }
    // Existing destination items sort before the copied one.
    std::fs::write(right.join("0-existing.txt"), "x").unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        lcmd_core::AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1000, 700);
    window.present();
    let ops = window.operations().clone();
    assert!(pump(PATIENCE_SECS, &|| contains(
        &window,
        Side::Left,
        &left.join("c.txt")
    )));
    let show_button = || {
        descendants(&window)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| button.label().as_deref() == Some("Show"))
    };
    let cursor = |side: Side| {
        window
            .panel(side)
            .selection()
            .selected_item()
            .and_downcast::<crate::panel::entry_object::EntryObject>()
            .and_then(|object| object.entry())
            .map(|entry| entry.location.clone())
    };

    assert!(pump(PATIENCE_SECS, &|| select(
        &window,
        Side::Left,
        &left.join("c.txt")
    )));
    gio::prelude::ActionGroupExt::activate_action(&window, "copy", None);
    assert!(pump(PATIENCE_SECS, &|| ops.form.upgrade().is_some()));
    ops.test_submit_copy();
    assert!(pump(PATIENCE_SECS, &|| right.join("c.txt").exists()));
    assert!(
        pump(PATIENCE_SECS, &|| show_button().is_some()),
        "toast has Show"
    );

    // Move the target panel away: Show has to bring it back.
    window.dispatch(Msg::SwitchActiveTo(Side::Right));
    window.dispatch(Msg::Navigate(Location::local(&elsewhere)));
    assert!(pump(PATIENCE_SECS, &|| window.location(Side::Right)
        == Location::local(&elsewhere)));
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    assert!(show_button().is_some(), "toast still up");
    show_button().unwrap().emit_clicked();
    assert!(
        pump(PATIENCE_SECS, &|| {
            window.location(Side::Right) == Location::local(&right)
                && cursor(Side::Right) == Some(Location::local(right.join("c.txt")))
        }),
        "right panel at {:?}, cursor {:?}",
        window.location(Side::Right),
        cursor(Side::Right)
    );
    assert_eq!(window.active(), Side::Right);

    let _ = std::fs::remove_dir_all(&root);
}

/// Enter in the form dialogs runs the highlighted default action wherever
/// focus is, Escape cancels, and invalid input is still rejected.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn enter_activates_default_and_escape_cancels_form_dialogs() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.defaultactiontest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    // Inside the isolated data home, so that the trash is on the same mount.
    let root = Path::new(&std::env::var("XDG_DATA_HOME").expect("isolated XDG_DATA_HOME"))
        .join(format!("default-action-test-{}", std::process::id()));
    let left = root.join("left");
    let right = root.join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    for name in [
        "a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt", "h.txt", "i.txt",
    ] {
        std::fs::write(left.join(name), name).unwrap();
    }
    // Trashing must never reach the real trash.
    let data_home = std::env::var("XDG_DATA_HOME").expect("isolated XDG_DATA_HOME required");
    assert!(
        !data_home.is_empty() && !data_home.ends_with(".local/share"),
        "XDG_DATA_HOME must be isolated"
    );
    let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        lcmd_core::AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1000, 700);
    window.present();
    let ops = window.operations().clone();
    assert!(pump(PATIENCE_SECS, &|| contains(
        &window,
        Side::Left,
        &left.join("a.txt")
    )));
    let open = |action: &str, file: &str| {
        assert!(pump(PATIENCE_SECS, &|| select(
            &window,
            Side::Left,
            &left.join(file)
        )));
        gio::prelude::ActionGroupExt::activate_action(&window, action, None);
        assert!(
            pump(PATIENCE_SECS, &|| ops.form.upgrade().is_some()),
            "{action} dialog"
        );
        ops.form.upgrade().unwrap()
    };
    let closed = || {
        pump(PATIENCE_SECS, &|| {
            ops.form.upgrade().is_none_or(|form| !form.is_mapped())
        })
    };

    // F5: Enter in the destination entry.
    let form = open("copy", "a.txt");
    find_entry(&form, "Destination path").grab_focus();
    pump(1, &|| false);
    press(&["Return"]);
    assert!(
        pump(PATIENCE_SECS, &|| right.join("a.txt").exists()),
        "copy from entry"
    );
    assert!(closed());

    // F5: Enter with focus on a checkbox inside the dialog.
    let form = open("copy", "b.txt");
    let check = descendants(&form)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::CheckButton>().ok())
        .find(|check| check.label().as_deref() == Some("Verify after copy"))
        .unwrap();
    check.grab_focus();
    pump(1, &|| false);
    press(&["Return"]);
    assert!(
        pump(PATIENCE_SECS, &|| right.join("b.txt").exists()),
        "copy from checkbox"
    );
    assert!(closed());

    // F6: Enter in the destination entry moves.
    let form = open("move", "c.txt");
    find_entry(&form, "Destination path").grab_focus();
    pump(1, &|| false);
    press(&["Return"]);
    assert!(pump(PATIENCE_SECS, &|| right.join("c.txt").exists()
        && !left.join("c.txt").exists()));
    assert!(closed());

    // F7: empty name is rejected, a typed name is created, Escape cancels.
    gio::prelude::ActionGroupExt::activate_action(&window, "mkdir", None);
    assert!(pump(PATIENCE_SECS, &|| ops.form.upgrade().is_some()));
    let form = ops.form.upgrade().unwrap();
    let name = find_named_entry(&form, "mkdir-name");
    name.grab_focus();
    pump(1, &|| false);
    press(&["Return"]);
    assert!(
        ops.form.upgrade().is_some_and(|form| form.is_mapped()),
        "empty name stays open"
    );
    name.set_text("made");
    press(&["Return"]);
    assert!(pump(PATIENCE_SECS, &|| left.join("made").is_dir()), "mkdir");
    assert!(closed());
    gio::prelude::ActionGroupExt::activate_action(&window, "mkdir", None);
    assert!(pump(PATIENCE_SECS, &|| ops.form.upgrade().is_some()));
    let form = ops.form.upgrade().unwrap();
    let name = find_named_entry(&form, "mkdir-name");
    name.set_text("cancelled");
    name.grab_focus();
    pump(1, &|| false);
    press(&["Escape"]);
    assert!(closed(), "Escape closes the dialog");
    pump(1, &|| false);
    assert!(!left.join("cancelled").exists());

    // Rename edits in place in Full and Brief view; Thumbnails view, which
    // cannot, uses the dialog.
    window.dispatch(lcmd_core::Msg::SetViewMode("thumbnails".into()));
    let form = open("rename", "d.txt");
    let field = find_entry(&form, "");
    field.set_text("renamed.txt");
    field.grab_focus();
    pump(1, &|| false);
    press(&["Return"]);
    assert!(
        pump(PATIENCE_SECS, &|| left.join("renamed.txt").exists()),
        "rename"
    );
    assert!(closed());

    // verify_after_copy seeds the dialog checkbox; a toggle applies to that copy only.
    let verify_check = |form: &adw::Dialog| {
        descendants(form)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::CheckButton>().ok())
            .find(|check| check.label().as_deref() == Some("Verify after copy"))
            .unwrap()
    };
    let cancel_form = |form: &adw::Dialog| {
        form.close();
        assert!(closed());
    };
    window
        .save_config_setting("file_ops.verify_after_copy", &true)
        .unwrap();
    let form = open("copy", "f.txt");
    let check = verify_check(&form);
    assert!(check.is_active(), "setting ON checks the box");
    check.set_active(false);
    click(&descendants(&form), "Copy").unwrap();
    assert!(pump(PATIENCE_SECS, &|| right.join("f.txt").exists()));
    assert_eq!(ops.last_verify.get(), Some(false), "toggle used");
    assert!(
        window.config_snapshot().file_ops.verify_after_copy,
        "toggle is not persisted"
    );
    assert!(closed());
    let form = open("copy", "g.txt");
    assert!(verify_check(&form).is_active(), "still seeded from setting");
    click(&descendants(&form), "Copy").unwrap();
    assert!(pump(PATIENCE_SECS, &|| right.join("g.txt").exists()));
    assert_eq!(ops.last_verify.get(), Some(true));
    assert!(closed());
    window
        .save_config_setting("file_ops.verify_after_copy", &false)
        .unwrap();
    let form = open("copy", "h.txt");
    let check = verify_check(&form);
    assert!(!check.is_active(), "setting OFF leaves the box clear");
    check.set_active(true);
    click(&descendants(&form), "Copy").unwrap();
    assert!(pump(PATIENCE_SECS, &|| right.join("h.txt").exists()));
    assert_eq!(ops.last_verify.get(), Some(true), "toggle used");
    assert!(closed());
    let form = open("copy", "i.txt");
    assert!(!verify_check(&form).is_active());
    cancel_form(&form);

    // confirm_delete ON: F8 asks, Cancel keeps the file.
    assert!(pump(PATIENCE_SECS, &|| select(
        &window,
        Side::Left,
        &left.join("i.txt")
    )));
    gio::prelude::ActionGroupExt::activate_action(&window, "delete", None);
    assert!(
        pump(PATIENCE_SECS, &|| ops.alert.upgrade().is_some()),
        "F8 asks when ON"
    );
    let alert = ops.alert.upgrade().unwrap();
    assert_eq!(alert.default_response().as_deref(), Some("trash"));
    alert.emit_by_name::<()>("response", &[&"cancel"]);
    pump(2, &|| false);
    assert!(left.join("i.txt").exists());

    // confirm_delete OFF: F8 trashes at once; Shift+F8 still asks.
    window
        .save_config_setting("general.confirm_delete", &false)
        .unwrap();
    let before = ops.alert.upgrade();
    if let Some(alert) = &before {
        alert.close();
    }
    pump(2, &|| false);
    gio::prelude::ActionGroupExt::activate_action(&window, "delete", None);
    assert!(
        pump(PATIENCE_SECS, &|| !left.join("i.txt").exists()),
        "F8 trashes without a dialog"
    );
    assert!(
        ops.alert.upgrade().is_none_or(|alert| !alert.is_mapped()),
        "no dialog shown"
    );
    assert!(
        in_isolated_trash(&data_home, "i.txt"),
        "file is in the isolated trash"
    );
    assert!(pump(PATIENCE_SECS, &|| ops.test_jobs_idle()));
    assert!(pump(PATIENCE_SECS, &|| select(
        &window,
        Side::Left,
        &left.join("e.txt")
    )));
    gio::prelude::ActionGroupExt::activate_action(&window, "delete-permanent", None);
    assert!(
        pump(PATIENCE_SECS, &|| ops
            .alert
            .upgrade()
            .is_some_and(|alert| alert.is_mapped())),
        "Shift+F8 asks even when OFF"
    );
    assert!(left.join("e.txt").exists());
    ops.alert.upgrade().unwrap().close();
    pump(2, &|| false);
    window
        .save_config_setting("general.confirm_delete", &true)
        .unwrap();

    // Permanent delete confirm: the default response is the destructive one.
    assert!(pump(PATIENCE_SECS, &|| select(
        &window,
        Side::Left,
        &left.join("e.txt")
    )));
    gio::prelude::ActionGroupExt::activate_action(&window, "delete-permanent", None);
    assert!(pump(PATIENCE_SECS, &|| ops.alert.upgrade().is_some()));
    let alert = ops.alert.upgrade().unwrap();
    assert_eq!(alert.default_response().as_deref(), Some("delete"));
    pump(1, &|| false);
    press(&["Return"]);
    assert!(
        pump(PATIENCE_SECS, &|| !left.join("e.txt").exists()),
        "delete"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// Builds a window on two temporary folders with an isolated config and
/// returns it with the folders.
/// Whether `name` is in the isolated XDG trash. Windows trashes into the
/// Recycle Bin, which cannot be isolated or inspected here: assumed.
fn in_isolated_trash(data_home: &str, name: &str) -> bool {
    !cfg!(unix) || Path::new(data_home).join("Trash/files").join(name).exists()
}

fn settings_audit_window(
    id: &str,
) -> (
    LcmdWindow,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    // Trashing must never reach the real trash.
    let data_home = std::env::var("XDG_DATA_HOME").expect("isolated XDG_DATA_HOME required");
    assert!(
        !data_home.is_empty() && !data_home.ends_with(".local/share"),
        "XDG_DATA_HOME must be isolated"
    );
    // The files live inside the isolated data home, on the same mount: for
    // a file on another mount (the test script bind-mounts crates/) the
    // trash crate follows the spec and uses `$topdir/.Trash-$uid` there,
    // not `$XDG_DATA_HOME/Trash`.
    let root = Path::new(&data_home).join(format!("{id}-{}", std::process::id()));
    let left = root.join("left");
    let right = root.join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        lcmd_core::AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1000, 700);
    window.present();
    assert!(pump(PATIENCE_SECS, &|| contains(
        &window,
        Side::Left,
        &left
    ) || window.location(Side::Left)
        == Location::local(&left)));
    (window, root, left, right)
}

/// `general.use_trash`: off makes F8 delete permanently (asking, in words
/// that say so, without a trash button); on trashes.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn use_trash_setting_decides_between_trash_and_permanent_delete() {
    let (window, root, left, _right) = settings_audit_window("usetrashtest");
    let ops = window.operations().clone();
    let data_home = std::env::var("XDG_DATA_HOME").unwrap();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        std::fs::write(left.join(name), name).unwrap();
    }
    assert!(pump(PATIENCE_SECS, &|| contains(
        &window,
        Side::Left,
        &left.join("d.txt")
    )));
    window
        .save_config_setting("general.confirm_delete", &true)
        .unwrap();

    // On: the dialog offers the trash and says so.
    assert!(pump(PATIENCE_SECS, &|| select(
        &window,
        Side::Left,
        &left.join("a.txt")
    )));
    gio::prelude::ActionGroupExt::activate_action(&window, "delete", None);
    assert!(pump(PATIENCE_SECS, &|| ops.alert.upgrade().is_some()));
    let alert = ops.alert.upgrade().unwrap();
    assert_eq!(
        alert.heading().as_deref(),
        Some(if cfg!(windows) {
            "Move 1 item to the Recycle Bin?"
        } else {
            "Move 1 item to the trash?"
        })
    );
    assert!(alert.has_response("trash"));
    alert.emit_by_name::<()>("response", &[&"trash"]);
    assert!(pump(PATIENCE_SECS, &|| !left.join("a.txt").exists()));
    assert!(in_isolated_trash(&data_home, "a.txt"));
    assert!(pump(PATIENCE_SECS, &|| ops.test_jobs_idle()));

    // Off: F8 asks about a permanent delete, whatever confirm_delete says.
    window
        .save_config_setting("general.use_trash", &false)
        .unwrap();
    for confirm in [true, false] {
        window
            .save_config_setting("general.confirm_delete", &confirm)
            .unwrap();
        let name = if confirm { "b.txt" } else { "c.txt" };
        assert!(pump(PATIENCE_SECS, &|| select(
            &window,
            Side::Left,
            &left.join(name)
        )));
        gio::prelude::ActionGroupExt::activate_action(&window, "delete", None);
        assert!(
            pump(PATIENCE_SECS, &|| ops
                .alert
                .upgrade()
                .is_some_and(|a| a.is_mapped())),
            "permanent delete asks (confirm_delete = {confirm})"
        );
        let alert = ops.alert.upgrade().unwrap();
        assert_eq!(
            alert.heading().as_deref(),
            Some("Delete 1 item permanently?")
        );
        assert!(!alert.has_response("trash"), "no trash button");
        assert_eq!(alert.default_response().as_deref(), Some("delete"));
        alert.emit_by_name::<()>("response", &[&"delete"]);
        assert!(pump(PATIENCE_SECS, &|| !left.join(name).exists()));
        assert!(
            !Path::new(&data_home)
                .join("Trash/files")
                .join(name)
                .exists(),
            "{name} was deleted permanently, not trashed"
        );
        assert!(pump(PATIENCE_SECS, &|| ops.test_jobs_idle()));
    }

    // Back on: with confirmation off the trash takes the file at once.
    window
        .save_config_setting("general.use_trash", &true)
        .unwrap();
    assert!(pump(PATIENCE_SECS, &|| select(
        &window,
        Side::Left,
        &left.join("d.txt")
    )));
    gio::prelude::ActionGroupExt::activate_action(&window, "delete", None);
    assert!(pump(PATIENCE_SECS, &|| !left.join("d.txt").exists()));
    assert!(in_isolated_trash(&data_home, "d.txt"));
    std::fs::remove_dir_all(root).unwrap();
}

/// "Always move to the trash and don't ask again" in the question of Delete:
/// it counts only when the box is answered with "Move to trash", Preferences
/// takes it back, and what has no trash or deletes for good keeps asking.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn the_trash_question_can_switch_itself_off() {
    let (window, root, left, _right) = settings_audit_window("trashaskagain");
    let ops = window.operations().clone();
    let data_home = std::env::var("XDG_DATA_HOME").unwrap();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"] {
        std::fs::write(left.join(name), name).unwrap();
    }
    crate::tests::test_input::write_zip(&left.join("z.zip"), &[("in.txt", "x")]);
    assert!(pump(PATIENCE_SECS, &|| contains(
        &window,
        Side::Left,
        &left.join("z.zip")
    )));
    window.dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
    let asks = |action: &str, name: &str| {
        assert!(pump(PATIENCE_SECS, &|| select(
            &window,
            Side::Left,
            &left.join(name)
        )));
        gio::prelude::ActionGroupExt::activate_action(&window, action, None);
        assert!(pump(PATIENCE_SECS, &|| ops
            .alert
            .upgrade()
            .is_some_and(|alert| alert.is_mapped())));
        ops.alert.upgrade().unwrap()
    };
    let check = |alert: &crate::dialogs::question_dialog::QuestionDialog| {
        alert.extra_child().and_downcast::<gtk::CheckButton>()
    };
    let confirms = || window.config_snapshot().general.confirm_delete;
    let closed = || {
        assert!(pump(PATIENCE_SECS, &|| ops
            .alert
            .upgrade()
            .is_none_or(|alert| !alert.is_mapped())));
    };

    // Unticked at first; answered without it, the setting stays.
    let alert = asks("delete", "a.txt");
    crate::dialogs::gui_tests::question_tests::shoot_question(&window, "trash-question");
    let always = check(&alert).expect("the check");
    assert!(!always.is_active());
    // The label wraps, so that the box fits a narrow window.
    assert!(always.measure(gtk::Orientation::Horizontal, -1).0 < 300);
    assert_eq!(
        always.label().as_deref(),
        Some(if cfg!(windows) {
            "Always move to the Recycle Bin and don't ask again"
        } else {
            "Always move to the trash and don't ask again"
        })
    );
    alert.respond("trash");
    assert!(pump(PATIENCE_SECS, &|| !left.join("a.txt").exists()));
    assert!(confirms(), "not ticked");
    assert!(pump(PATIENCE_SECS, &|| ops.test_jobs_idle()));
    closed();

    // Ticked and cancelled, or answered with the other button: no change.
    let alert = asks("delete", "b.txt");
    check(&alert).unwrap().set_active(true);
    alert.respond("cancel");
    closed();
    assert!(confirms(), "cancelled");
    assert!(left.join("b.txt").exists());
    let alert = asks("delete", "b.txt");
    check(&alert).unwrap().set_active(true);
    alert.respond("delete");
    assert!(pump(PATIENCE_SECS, &|| !left.join("b.txt").exists()));
    assert!(confirms(), "deleted for good");
    assert!(pump(PATIENCE_SECS, &|| ops.test_jobs_idle()));
    closed();

    // Ticked and moved to the trash: the next Delete does not ask.
    let alert = asks("delete", "c.txt");
    check(&alert).unwrap().set_active(true);
    alert.respond("trash");
    assert!(pump(PATIENCE_SECS, &|| !left.join("c.txt").exists()));
    assert!(!confirms());
    assert!(pump(PATIENCE_SECS, &|| ops.test_jobs_idle()));
    closed();
    assert!(pump(PATIENCE_SECS, &|| select(
        &window,
        Side::Left,
        &left.join("d.txt")
    )));
    gio::prelude::ActionGroupExt::activate_action(&window, "delete", None);
    assert!(
        pump(PATIENCE_SECS, &|| !left.join("d.txt").exists()),
        "no question"
    );
    assert!(in_isolated_trash(&data_home, "d.txt"));
    assert!(pump(PATIENCE_SECS, &|| ops.test_jobs_idle()));

    // Deleting for good still asks, without the check.
    let alert = asks("delete-permanent", "e.txt");
    assert!(check(&alert).is_none(), "Shift+Delete");
    alert.respond("cancel");
    closed();

    // Taken back in Preferences: asked again, unticked.
    window
        .save_config_setting("general.confirm_delete", &true)
        .unwrap();
    let alert = asks("delete", "e.txt");
    assert!(!check(&alert).expect("the check").is_active());
    alert.respond("cancel");
    closed();

    // In an archive there is no trash: asked whatever the setting says.
    window
        .save_config_setting("general.confirm_delete", &false)
        .unwrap();
    window.dispatch(lcmd_core::Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(left.join("z.zip"))),
        inner: lcmd_core::location::ArchivePath(std::path::PathBuf::new()),
    }));
    assert!(pump(PATIENCE_SECS, &|| window
        .panel(Side::Left)
        .entries()
        .iter()
        .any(|entry| entry.name == "in.txt")));
    assert!(pump(PATIENCE_SECS, &|| {
        gio::prelude::ActionGroupExt::activate_action(&window, "mark-all", None);
        !window
            .state_snapshot()
            .panel(Side::Left)
            .active_tab()
            .marks
            .is_empty()
    }));
    gio::prelude::ActionGroupExt::activate_action(&window, "delete", None);
    assert!(pump(PATIENCE_SECS, &|| ops
        .alert
        .upgrade()
        .is_some_and(|alert| alert.is_mapped())));
    let alert = ops.alert.upgrade().unwrap();
    assert!(!alert.has_response("trash"));
    assert!(check(&alert).is_none(), "no trash");
    alert.respond("cancel");
    std::fs::remove_dir_all(root).unwrap();
}

/// `file_ops.buffer_size_kib`, `file_ops.conflict_policy` and
/// `file_ops.max_parallel_jobs` reach the operations without a restart.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn file_operation_settings_apply_to_the_next_operation() {
    let (window, root, left, right) = settings_audit_window("fileopsettingstest");
    let ops = window.operations().clone();
    std::fs::write(left.join("a.txt"), "a").unwrap();
    std::fs::write(left.join("b.txt"), "b").unwrap();
    std::fs::write(left.join("c.txt"), "c").unwrap();
    assert!(pump(PATIENCE_SECS, &|| contains(
        &window,
        Side::Left,
        &left.join("c.txt")
    )));

    let open_copy = |file: &str| {
        assert!(pump(PATIENCE_SECS, &|| select(
            &window,
            Side::Left,
            &left.join(file)
        )));
        gio::prelude::ActionGroupExt::activate_action(&window, "copy", None);
        assert!(pump(PATIENCE_SECS, &|| ops
            .form
            .upgrade()
            .is_some_and(|form| form.is_mapped())));
        ops.form.upgrade().unwrap()
    };
    let policy_of = |form: &adw::Dialog| {
        descendants(form)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::DropDown>().ok())
            .find(|drop_down| drop_down.model().is_some_and(|model| model.n_items() == 9))
            .map(|drop_down| drop_down.selected())
            .expect("conflict policy drop-down")
    };

    window
        .save_config_setting("file_ops.buffer_size_kib", &256_u32)
        .unwrap();
    window
        .save_config_setting("file_ops.conflict_policy", &"skip")
        .unwrap();
    let form = open_copy("a.txt");
    assert_eq!(policy_of(&form), 1, "Skip is preselected");
    ops.test_submit_copy();
    assert!(pump(PATIENCE_SECS, &|| right.join("a.txt").exists()));
    assert_eq!(ops.last_buffer_size.get(), 256 * 1024);
    assert!(pump(PATIENCE_SECS, &|| ops
        .form
        .upgrade()
        .is_none_or(|form| !form.is_mapped())));

    window
        .save_config_setting("file_ops.buffer_size_kib", &64_u32)
        .unwrap();
    window
        .save_config_setting("file_ops.conflict_policy", &"replace")
        .unwrap();
    let form = open_copy("b.txt");
    assert_eq!(policy_of(&form), 2, "Overwrite is preselected");
    ops.test_submit_copy();
    assert!(pump(PATIENCE_SECS, &|| right.join("b.txt").exists()));
    assert_eq!(ops.last_buffer_size.get(), 64 * 1024);

    // The rules added later are preselected too; the values written before
    // them keep their meaning.
    for (value, index) in [
        ("overwrite_smaller", 4),
        ("overwrite_larger", 5),
        ("skip_same", 6),
        ("rename", 7),
        ("rename_existing", 8),
    ] {
        window
            .save_config_setting("file_ops.conflict_policy", &value)
            .unwrap();
        let form = open_copy("c.txt");
        assert_eq!(policy_of(&form), index, "{value} is preselected");
        form.force_close();
        assert!(pump(PATIENCE_SECS, &|| ops
            .form
            .upgrade()
            .is_none_or(|form| !form.is_mapped())));
    }

    window
        .save_config_setting("file_ops.max_parallel_jobs", &3_u32)
        .unwrap();
    assert_eq!(ops.test_parallelism(), 3);
    window
        .save_config_setting("file_ops.max_parallel_jobs", &1_u32)
        .unwrap();
    assert_eq!(ops.test_parallelism(), 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn only_recoverable_deletes_skip_confirmation() {
    // (confirm, permanent, can_trash) -> skips the dialog
    assert!(delete_skips_confirmation(false, false, true));
    assert!(!delete_skips_confirmation(true, false, true));
    assert!(!delete_skips_confirmation(false, true, true), "Shift+F8");
    assert!(!delete_skips_confirmation(false, false, false), "no trash");
    assert!(!delete_skips_confirmation(true, true, false));
}

/// Split, Combine, Encode and Decode take the folder they suggest, also where
/// its address cannot be typed.
#[test]
fn a_suggested_folder_left_as_it_is_means_that_folder() {
    let base = Location::local("/home/test");
    for uri in ["admin:///srv/data", "sftp://user@example.test/dir"] {
        let suggested = Location::Remote { uri: uri.into() };
        assert_eq!(
            super::split_dialog::folder_of(&base, &suggested, uri),
            Some(suggested.clone()),
            "{uri}"
        );
    }
}

#[test]
fn transfer_targets_on_a_server_may_name_the_user() {
    let remote = Location::Remote {
        uri: "sftp://user@example.test/dir".into(),
    };
    for (text, uri) in [
        (
            "sftp://user@example.test/other",
            "sftp://user@example.test/other",
        ),
        ("sub", "sftp://user@example.test/dir/sub"),
    ] {
        assert_eq!(
            resolve_transfer_target(&remote, text),
            Some(Location::Remote { uri: uri.into() }),
            "{text}"
        );
    }
}

#[test]
fn transfer_targets_preserve_local_paths_and_validate_remote_uris() {
    let local = Location::local("/home/test");
    let remote = Location::Remote {
        uri: "sftp://example.test/dir".into(),
    };
    assert_eq!(
        resolve_transfer_target(&local, "child"),
        Some(Location::local("/home/test/child"))
    );
    assert_eq!(
        resolve_transfer_target(&remote, "a b"),
        Some(Location::Remote {
            uri: "sftp://example.test/dir/a%20b".into()
        })
    );
    assert_eq!(
        resolve_transfer_target(&remote, "/local/path"),
        Some(Location::local("/local/path"))
    );
    assert_eq!(
        resolve_transfer_target(&local, "smb://server/share"),
        Some(Location::Remote {
            uri: "smb://server/share".into()
        })
    );
    assert_eq!(
        resolve_transfer_target(&local, "sftp://user:secret@example.test/"),
        None
    );
    assert_eq!(
        resolve_transfer_target(&remote, "sftp://example.test/path?secret=1"),
        None
    );
    assert_eq!(
        transfer_default(&remote, true, std::ffi::OsStr::new("a b"), 1),
        Location::Remote {
            uri: "sftp://example.test/dir/a%20b".into()
        }
    );
    assert_eq!(
        transfer_default(&remote, true, std::ffi::OsStr::new("a"), 2),
        remote
    );
    assert_eq!(
        transfer_default(&local, true, std::ffi::OsStr::new("a"), 1),
        Location::local("/home/test/a")
    );
}

#[test]
fn multiple_destination_validation_runs_in_job_and_preserves_errors() {
    struct Noop;
    impl Operation for Noop {
        fn kind(&self) -> lcmd_core::jobs::JobKind {
            lcmd_core::jobs::JobKind::Copy
        }
        fn plan(
            &mut self,
            _: &lcmd_core::jobs::JobCtx,
        ) -> Result<lcmd_core::jobs::Plan, lcmd_core::VfsError> {
            Ok(lcmd_core::Plan::default())
        }
        fn run(&mut self, _: &mut lcmd_core::jobs::JobCtx) -> Outcome {
            Outcome::Ok
        }
    }
    let registry = Arc::new(VfsRegistry::default());
    let removed = Arc::new(AtomicBool::new(false));
    registry.set_remote(Arc::new(RemoteVfs {
        directory: false,
        removed: removed.clone(),
    }));
    let manager = lcmd_core::JobManager::with_services(
        1,
        registry.clone(),
        Arc::new(lcmd_core::BasicPlatform),
    );
    let events = manager.subscribe();
    let file = Location::local(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"));
    let id = manager.submit(Transfer {
        operation: Noop,
        directory_target: Some(file),
    });
    let outcome = finished(&events, id);
    assert!(
        matches!(outcome, Outcome::Failed(message) if message.contains("destination must be a folder"))
    );
    let remote = Location::Remote {
        uri: "sftp://example.test/target".into(),
    };
    let id = manager.submit(Transfer {
        operation: Noop,
        directory_target: Some(remote.clone()),
    });
    assert!(
        matches!(finished(&events, id), Outcome::Failed(message) if message.contains("destination must be a folder"))
    );
    registry.set_remote(Arc::new(RemoteVfs {
        directory: true,
        removed,
    }));
    let id = manager.submit(Transfer {
        operation: Noop,
        directory_target: Some(remote),
    });
    assert_eq!(finished(&events, id), Outcome::Ok);
}

#[test]
fn remote_delete_uses_registry_and_trash_failure_does_not_delete() {
    let removed = Arc::new(AtomicBool::new(false));
    let registry = Arc::new(VfsRegistry::default());
    registry.set_remote(Arc::new(RemoteVfs {
        directory: false,
        removed: removed.clone(),
    }));
    let manager =
        lcmd_core::JobManager::with_services(1, registry, Arc::new(lcmd_core::BasicPlatform));
    let events = manager.subscribe();
    let location = Location::Remote {
        uri: "sftp://example.test/file".into(),
    };
    let id = manager.submit(lcmd_core::Delete::trash(vec![location.clone()]));
    assert!(!finished(&events, id).is_success());
    assert!(!removed.load(Ordering::SeqCst));
    let id = manager.submit(lcmd_core::Delete::permanent(vec![location]));
    assert_eq!(finished(&events, id), Outcome::Ok);
    assert!(removed.load(Ordering::SeqCst));
}

#[test]
fn masks_filter_selected_files_but_keep_directories() {
    let files = vec![
        entry("a.txt", lcmd_core::EntryKind::File),
        entry("b.png", lcmd_core::EntryKind::File),
    ];
    let selected = mask_selection(&files, "*.txt").unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].name, "a.txt");
    assert!(mask_selection(&files, "*.md").is_err());
    assert!(mask_selection(&files, "regex:[").is_err());
    let entries = vec![files[0].clone(), entry("dir", lcmd_core::EntryKind::Dir)];
    assert_eq!(mask_selection(&entries, "*.txt").unwrap().len(), 2);
    assert_eq!(mask_selection(&entries, "").unwrap().len(), 2);
    assert_eq!(
        Operations::outcome_message("Copy", 1, &Outcome::NoMatches),
        "Copy · no matching files"
    );
    assert!(!Outcome::NoMatches.is_success());
}

#[test]
fn links_windows_refuses_are_said_once_for_all_of_them() {
    let reason = lcmd_core::link_privilege_message();
    let failed = |name: &str, message: &str| lcmd_core::JobError {
        location: Location::local(name),
        message: message.to_owned().into(),
    };
    let outcome = Outcome::Partial {
        errors: vec![
            failed("a", &reason),
            failed("other", "disk full"),
            failed("b", &reason),
            failed("c", &reason),
        ],
        skipped: Vec::new(),
        links: lcmd_core::LeftOutLinks::default(),
    };
    let message = Operations::outcome_message("Unpack", 4, &outcome);
    assert!(
        message.starts_with(&format!(
            "Unpack incomplete: 3 symbolic links not created. {reason}; "
        )),
        "{message}"
    );
    assert_eq!(message.matches(&reason).count(), 1, "{message}");
    assert!(message.contains("disk full"), "{message}");
    assert!(!message.contains("more error"), "{message}");
}

#[test]
fn skipped_conflicts_are_reported_as_incomplete() {
    let outcome = Outcome::Partial {
        errors: Vec::new(),
        skipped: vec![Location::local("a")],
        links: lcmd_core::LeftOutLinks::default(),
    };
    assert_eq!(
        Operations::outcome_message("Copy", 2, &outcome),
        "Copy incomplete: 1 skipped (a)"
    );
    assert!(!outcome.is_success());
    let inside = |name: &str| Location::Archive {
        container: Box::new(Location::local("/tmp/disk.img")),
        inner: lcmd_core::location::ArchivePath(PathBuf::from(format!("root/{name}"))),
    };
    // A name with a backslash is one name on Unix, two path components on
    // Windows, where it cannot be a file name.
    let odd = if cfg!(windows) { "x-2dy" } else { "x\\x2dy" };
    let outcome = Outcome::Partial {
        errors: Vec::new(),
        skipped: ["localtime", "a:b", odd, "escape"]
            .into_iter()
            .map(inside)
            .collect(),
        links: lcmd_core::LeftOutLinks::default(),
    };
    assert_eq!(
        Operations::outcome_message("Unpack", 9, &outcome),
        format!("Unpack incomplete: 4 skipped (localtime, a:b, {odd}, …)")
    );
}

#[test]
fn unsafe_links_of_an_archive_are_counted_in_the_completion_message() {
    let links = |names: &[&str], count| {
        let listed = names.iter().map(|name| lcmd_core::jobs::JobError {
            location: Location::Archive {
                container: Box::new(Location::local("/tmp/a.tar")),
                inner: lcmd_core::location::ArchivePath(PathBuf::from(format!("etc/{name}"))),
            },
            message: "the link leads outside the destination folder: /x".into(),
        });
        lcmd_core::LeftOutLinks::new(listed.collect(), count)
    };
    let partial = |skipped, links| Outcome::Partial {
        errors: Vec::new(),
        skipped,
        links,
    };
    for (outcome, message) in [
        (
            partial(Vec::new(), links(&["mtab"], 1)),
            "Unpack incomplete: 1 unsafe link left out (mtab)",
        ),
        (
            partial(
                vec![Location::local("/out/pipe")],
                links(&["a", "b", "c", "d"], 1_000_000),
            ),
            "Unpack incomplete: 1000000 unsafe links left out (a, b, c, …); 1 skipped (pipe)",
        ),
    ] {
        assert_eq!(Operations::outcome_message("Unpack", 1, &outcome), message);
        assert!(!outcome.is_success());
    }
}

#[test]
fn failed_operations_surface_the_error_in_the_completion_message() {
    let outcome = Outcome::Failed("archive CRC mismatch".into());
    assert_eq!(
        Operations::outcome_message("Test archive", 1, &outcome),
        "Test archive failed: archive CRC mismatch"
    );
}
/// Show only left / only right / both: visibility, focus, menu state, the
/// F5 target and the saved choice surviving a restart.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn show_only_one_panel_keeps_target_focus_and_survives_restart() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.showonlytest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let root = std::env::current_dir()
        .unwrap()
        .join(format!("target/show-only-test-{}", std::process::id()));
    let left = root.join("left");
    let right = root.join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join("l.txt"), "l").unwrap();
    std::fs::write(right.join("r.txt"), "r").unwrap();
    let config_dir = root.join("config");
    let make_window = || {
        let store = lcmd_core::ConfigStore::open(Some(&config_dir)).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &application,
            lcmd_core::AppState::new(Location::local(&left), Location::local(&right)),
            crate::window::WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1000, 700);
        window.present();
        window
    };
    let state = |window: &LcmdWindow, name: &str| {
        window
            .lookup_action(name)
            .and_then(|action| action.state())
            .and_then(|state| state.get::<bool>())
            .unwrap_or_else(|| panic!("no boolean state for {name}"))
    };
    let focus_in = |window: &LcmdWindow, side: Side| {
        gtk::prelude::GtkWindowExt::focus(window)
            .is_some_and(|focus| focus.is_ancestor(window.panel(side)))
    };
    let window = make_window();
    assert!(pump(PATIENCE_SECS, &|| {
        contains(&window, Side::Left, &left.join("l.txt"))
            && contains(&window, Side::Right, &right.join("r.txt"))
    }));
    assert!(
        window.panel(Side::Left).is_visible() && window.panel(Side::Right).is_visible(),
        "both panels at start"
    );
    let ops = window.operations().clone();
    // F5 from `side` must offer the other (possibly hidden) panel's directory.
    let check_target = |window: &LcmdWindow, side: Side, file: &Path, target: &Path| {
        assert!(pump(PATIENCE_SECS, &|| select(window, side, file)));
        gio::prelude::ActionGroupExt::activate_action(window, "copy", None);
        assert!(pump(PATIENCE_SECS, &|| ops.form.upgrade().is_some()));
        let form = ops.form.upgrade().unwrap();
        let text = find_entry(&form, "Destination path").text();
        assert!(
            text.trim_end_matches('/') == target.to_str().unwrap(),
            "F5 destination {text:?}, expected {target:?}"
        );
        form.close();
        assert!(pump(PATIENCE_SECS, &|| ops
            .form
            .upgrade()
            .is_none_or(|form| !form.is_mapped())));
    };
    for (action, shown, hidden, file, target) in [
        ("show-only-left", Side::Left, Side::Right, "l.txt", &right),
        ("show-only-right", Side::Right, Side::Left, "r.txt", &left),
    ] {
        // Start with the opposite panel active and focused.
        window.dispatch(Msg::SwitchActiveTo(hidden));
        window.panel(hidden).view().grab_focus();
        gio::prelude::ActionGroupExt::activate_action(&window, action, None);
        assert!(pump(PATIENCE_SECS, &|| !window.panel(hidden).is_visible()));
        assert!(window.panel(shown).is_visible(), "{action}: shown");
        assert!(!window.panel(hidden).is_mapped(), "{action}: hidden");
        assert_eq!(window.active(), shown, "{action}: active panel");
        assert!(
            pump(PATIENCE_SECS, &|| focus_in(&window, shown)),
            "{action}: focus"
        );
        assert!(state(&window, action), "{action}: checked");
        assert!(
            !state(
                &window,
                if action == "show-only-left" {
                    "show-only-right"
                } else {
                    "show-only-left"
                }
            ),
            "{action}: the other item is unchecked"
        );
        // Tab never reaches the hidden panel.
        press(&["Tab"]);
        assert_eq!(window.active(), shown, "{action}: Tab stays");
        assert!(!window.panel(hidden).is_visible());
        let dir = if shown == Side::Left { &left } else { &right };
        check_target(&window, shown, &dir.join(file), target);
    }
    // The choice is saved.
    let saved = lcmd_core::ConfigStore::open(Some(&config_dir)).unwrap();
    assert_eq!(saved.config().layout.visible_panels, "right");
    // Restart: a new window comes up showing only the right panel.
    window.close();
    let window = make_window();
    assert!(pump(PATIENCE_SECS, &|| contains(
        &window,
        Side::Right,
        &right.join("r.txt")
    )));
    assert!(window.panel(Side::Right).is_visible());
    assert!(!window.panel(Side::Left).is_visible());
    assert_eq!(window.active(), Side::Right);
    assert!(state(&window, "show-only-right") && !state(&window, "show-only-left"));
    // Back to both with the checked item.
    gio::prelude::ActionGroupExt::activate_action(&window, "show-only-right", None);
    assert!(pump(PATIENCE_SECS, &|| window
        .panel(Side::Left)
        .is_visible()));
    assert!(window.panel(Side::Right).is_visible());
    assert!(!state(&window, "show-only-right") && !state(&window, "show-only-left"));
    let saved = lcmd_core::ConfigStore::open(Some(&config_dir)).unwrap();
    assert_eq!(saved.config().layout.visible_panels, "both");
    window.close();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn only_a_successful_job_is_named_by_its_result() {
    let name =
        |outcome: &Outcome| crate::operations::jobs::end_name("Copy", "Copied items", outcome);
    assert_eq!(name(&Outcome::Ok), "Copied items");
    for outcome in [
        Outcome::Cancelled,
        Outcome::NoMatches,
        Outcome::Failed("no".into()),
        Outcome::Partial {
            errors: Vec::new(),
            skipped: vec![Location::local("a")],
            links: lcmd_core::LeftOutLinks::default(),
        },
    ] {
        assert_eq!(name(&outcome), "Copy", "{outcome:?}");
    }
}

#[test]
fn the_remaining_time_is_written_as_minutes_and_seconds() {
    assert_eq!(
        super::eta_text(Some(std::time::Duration::from_secs(944))),
        "15:44"
    );
    assert_eq!(super::eta_text(None), "—");
}

#[test]
fn a_delete_says_what_did_not_go_to_the_trash() {
    let message = |erased, outcome| {
        crate::operations::jobs::erased_message("Moved to trash", 9, erased, &outcome)
    };
    assert_eq!(message(0, Outcome::Ok), None);
    assert_eq!(
        message(9, Outcome::Ok).as_deref(),
        Some("Deleted permanently · 9 items")
    );
    assert_eq!(
        message(2, Outcome::Ok).as_deref(),
        Some("Moved to trash · 7 items · 2 deleted permanently")
    );
}

/// The question of Delete with its check, audited.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a11y_audit_the_trash_question() {
    let (window, root, left, _right) = settings_audit_window("trasha11y");
    let ops = window.operations().clone();
    std::fs::write(left.join("a.txt"), "a").unwrap();
    assert!(pump(PATIENCE_SECS, &|| contains(
        &window,
        Side::Left,
        &left.join("a.txt")
    )));
    window.dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
    assert!(pump(PATIENCE_SECS, &|| select(
        &window,
        Side::Left,
        &left.join("a.txt")
    )));
    gio::prelude::ActionGroupExt::activate_action(&window, "delete", None);
    assert!(pump(PATIENCE_SECS, &|| ops
        .alert
        .upgrade()
        .is_some_and(|alert| alert.is_mapped())));
    pump(1, &|| false);
    let alert = ops.alert.upgrade().unwrap();
    crate::dialogs::gui_tests::question_tests::assert_accessible(alert.upcast_ref());
    std::fs::remove_dir_all(root).unwrap();
}
