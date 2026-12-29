//! GUI tests of several main windows: the "New window" command, copying between
//! windows (F5 and drag and drop), saving and restoring the windows,
//! `--new-window` and the password prompt of a job that moves to another window.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::{PATIENCE, PATIENCE_SECS};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{Answer, ConfigStore, JobQuestion, Location, Msg, Session, SessionStore, Side};
use libadwaita as adw;

use crate::application;
use crate::launch::open::{Initial, Target};
use crate::window::LcmdWindow;
use crate::window::session_windows;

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

fn settle() {
    pump(1, &|| false);
}

/// One application with the configuration of one window, and a folder tree
/// `a/left`, `a/right`, `b/left`, `b/right` for the windows to show.
struct Harness {
    app: adw::Application,
    store: Rc<RefCell<Option<ConfigStore>>>,
    root: PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        for folder in ["a/left", "a/right", "b/left", "b/right", "config"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("a/left/one.txt"), b"one").unwrap();
        std::fs::write(root.join("b/left/two.txt"), b"two").unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        Self {
            app,
            store: Rc::new(RefCell::new(Some(store))),
            root,
        }
    }

    fn folder(&self, name: &str) -> Location {
        Location::local(self.root.join(name))
    }

    /// A main window showing the folders `name/left` and `name/right`.
    fn window(&self, name: &str) -> LcmdWindow {
        let config = self.store.borrow().as_ref().unwrap().config().clone();
        let state = application::fresh_state(
            &config,
            &self.folder(&format!("{name}/left")),
            &self.folder(&format!("{name}/right")),
        );
        let window = application::build_window(&self.app, &self.store, state);
        window.set_default_size(1000, 700);
        window.present();
        window
    }

    /// Selects `name` in the left panel of `window` and waits until it is listed.
    fn select(window: &LcmdWindow, name: &str) {
        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        let selection = window.panel(Side::Left).selection();
        let index_of = || {
            (0..selection.n_items()).find(|index| {
                selection
                    .item(*index)
                    .and_downcast::<crate::panel::entry_object::EntryObject>()
                    .and_then(|object| object.entry())
                    .is_some_and(|entry| entry.name.to_string_lossy() == name)
            })
        };
        assert!(
            pump(PATIENCE_SECS, &|| index_of().is_some()),
            "{name} is not listed"
        );
        selection.set_selected(index_of().unwrap());
        window.panel(Side::Left).focus_list();
        settle();
    }

    fn tab_folders(window: &LcmdWindow, side: Side) -> Vec<PathBuf> {
        window
            .state_snapshot()
            .panel(side)
            .tabs
            .iter()
            .filter_map(|tab| match &tab.location {
                Location::Local(path) => Some(path.clone()),
                _ => None,
            })
            .collect()
    }

    fn session_file(&self) -> PathBuf {
        self.root.join("session.toml")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        for window in session_windows::open_windows() {
            window.close();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn exists(root: &Path, name: &str) -> bool {
    root.join(name).is_file()
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_new_window_command_opens_a_second_window_with_its_own_panels_and_tabs() {
    let h = Harness::new("newwindow-command");
    let a = h.window("a");
    assert_eq!(session_windows::open_windows().len(), 1);
    // The command's default shortcut.
    assert!(
        lcmd_app::command_surfaces::effective_accels(&std::collections::BTreeMap::new())
            .get("app.new-window")
            .is_some_and(|accels| accels.iter().any(|accel| accel == "<Control>n"))
    );
    gio::prelude::ActionGroupExt::activate_action(&a, "new-window", None);
    assert!(pump(PATIENCE_SECS, &|| session_windows::open_windows()
        .len()
        == 2));
    let b = session_windows::open_windows()
        .into_iter()
        .find(|window| *window != a)
        .unwrap();
    // The new window starts where the first one is, with one tab per panel.
    assert_eq!(b.location(Side::Left), h.folder("a/left"));
    assert_eq!(b.location(Side::Right), h.folder("a/right"));
    assert_eq!(Harness::tab_folders(&b, Side::Left).len(), 1);
    // Its tabs and folders are its own.
    b.dispatch(Msg::SwitchActiveTo(Side::Left));
    b.dispatch(Msg::OpenTabAt(h.folder("b/left")));
    assert_eq!(Harness::tab_folders(&b, Side::Left).len(), 2);
    assert_eq!(Harness::tab_folders(&a, Side::Left).len(), 1);
    assert_eq!(a.location(Side::Left), h.folder("a/left"));
    // One job queue and one pattern history for both.
    a.set_pattern_history(vec![lcmd_core::Pattern::glob("*.rs")]);
    assert_eq!(b.pattern_history(), vec![lcmd_core::Pattern::glob("*.rs")]);
    assert!(std::rc::Rc::ptr_eq(
        &a.operations().test_shared(),
        &b.operations().test_shared()
    ));
}

/// Whether a toast of `window` shows `text`.
fn toast_shown(window: &LcmdWindow, text: &str) -> bool {
    let mut widgets = Vec::new();
    collect(window.upcast_ref(), &mut widgets);
    widgets.iter().any(|widget| {
        widget
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.text() == text)
    })
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_only_tab_of_a_panel_does_not_move_to_a_new_window() {
    let h = Harness::new("newwindow-onlytab");
    let a = h.window("a");
    Harness::select(&a, "one.txt");
    gio::prelude::ActionGroupExt::activate_action(&a, "move-tab-new-window", None);
    let why = "This is the only tab of the panel. Use “New window” for a second window.";
    assert!(
        pump(PATIENCE_SECS, &|| toast_shown(&a, why)),
        "no reason shown"
    );
    assert_eq!(session_windows::open_windows().len(), 1);
    assert_eq!(Harness::tab_folders(&a, Side::Left).len(), 1);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn f5_copies_to_the_other_panel_of_the_window_and_a_drop_copies_between_windows() {
    let h = Harness::new("newwindow-copy");
    let a = h.window("a");
    let b = h.window("b");
    // F5 in b: the target is b's own other panel, not a panel of the other window.
    Harness::select(&b, "two.txt");
    gio::prelude::ActionGroupExt::activate_action(&b, "copy", None);
    assert!(pump(PATIENCE_SECS, &|| b.operations().test_has_form()));
    b.operations().test_submit_form("Copy");
    assert!(pump(PATIENCE_SECS, &|| exists(&h.root, "b/right/two.txt")));
    assert!(pump(PATIENCE_SECS, &|| b.operations().test_jobs_idle()));
    assert!(!exists(&h.root, "a/right/two.txt"));
    assert!(!exists(&h.root, "a/left/two.txt"));

    // Dragging one.txt from a's left panel onto b's right panel (the same
    // drop handler a real drag ends in; Ctrl copies).
    Harness::select(&a, "one.txt");
    let dragged = a.interactions().test_drag_files(Side::Left);
    assert_eq!(dragged, vec![h.root.join("a/left/one.txt")]);
    b.interactions()
        .test_drop_paths(Side::Right, dragged, gtk::gdk::ModifierType::CONTROL_MASK);
    assert!(pump(PATIENCE_SECS, &|| exists(&h.root, "b/right/one.txt")));
    assert!(pump(PATIENCE_SECS, &|| b.operations().test_jobs_idle()));
    // A copy: the source stays; and nothing went to window a's own panels.
    assert!(exists(&h.root, "a/left/one.txt"));
    assert!(!exists(&h.root, "a/right/one.txt"));
    // The same queue: a lists the job window b started.
    assert_eq!(a.operations().test_job_ids(), b.operations().test_job_ids());
}

/// A window with an extra tab in its left panel, to tell it from the other.
fn with_tab(h: &Harness, window: &LcmdWindow, folder: &str) {
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    window.dispatch(Msg::OpenTabAt(h.folder(folder)));
    assert!(pump(PATIENCE_SECS, &|| !window.is_loading()));
}

/// What the next start restores from `h`'s session file: `all` windows or the
/// one closed last. The windows are the ones `activate` opens.
fn restart(h: &Harness, all: bool) -> Vec<LcmdWindow> {
    let store = SessionStore::open_at(h.session_file()).unwrap();
    let restore = application::restore_set(Some(&store), all);
    let home = Location::local(&h.root);
    let mut windows = Vec::new();
    if let Some(saved) = &restore.primary {
        let state =
            application::window_state_of(saved, [None, None], &[home.clone(), home.clone()]);
        let window = application::build_window(&h.app, &h.store, state);
        window.set_session_base(saved.clone());
        window.present();
        windows.push(window);
    }
    windows.extend(application::restore_other_windows(
        &h.app,
        &h.store,
        &restore.others,
        &home,
        false,
    ));
    windows
}

/// Saves the windows as the application does at the end of a run.
fn quit(h: &Harness) -> Session {
    let mut store = SessionStore::open_at(h.session_file()).unwrap();
    session_windows::record_quit(store.session_mut());
    store.save().unwrap();
    store.session().clone()
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn two_windows_are_restored_with_the_setting_and_only_the_last_closed_one_without() {
    let h = Harness::new("newwindow-restore");
    let a = h.window("a");
    let b = h.window("b");
    with_tab(&h, &a, "b/right");
    // Both windows are open when the application quits.
    let session = quit(&h);
    assert_eq!(session.windows.len(), 2);
    for window in [&a, &b] {
        window.close();
    }
    settle();
    assert!(
        !h.store
            .borrow()
            .as_ref()
            .unwrap()
            .config()
            .general
            .restore_all_windows,
        "off by default"
    );
    // Default: only the window used last (b, opened last).
    let restored = restart(&h, false);
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].location(Side::Left), h.folder("b/left"));
    for window in &restored {
        window.close();
    }
    settle();
    // The setting: both, each with its own tabs.
    restored_with_setting(&h);
}

fn restored_with_setting(h: &Harness) {
    let a = h.window("a");
    with_tab(h, &a, "b/right");
    let b = h.window("b");
    b.save_config_setting("general.restore_all_windows", &true)
        .unwrap();
    let all = h
        .store
        .borrow()
        .as_ref()
        .unwrap()
        .config()
        .general
        .restore_all_windows;
    assert!(all);
    quit(h);
    a.close();
    b.close();
    settle();
    let restored = restart(h, all);
    assert_eq!(restored.len(), 2);
    let folders: Vec<_> = restored
        .iter()
        .map(|window| Harness::tab_folders(window, Side::Left))
        .collect();
    assert!(
        folders.contains(&vec![h.root.join("a/left"), h.root.join("b/right")]),
        "{folders:?}"
    );
    assert!(
        folders.contains(&vec![h.root.join("b/left")]),
        "{folders:?}"
    );
    // The right panels came back too.
    for window in &restored {
        assert_eq!(Harness::tab_folders(window, Side::Right).len(), 1);
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn closing_a_window_does_not_change_the_others_and_the_window_closed_last_is_restored() {
    let h = Harness::new("newwindow-closed");
    let a = h.window("a");
    let b = h.window("b");
    let c = h.window("a");
    with_tab(&h, &c, "b/left");
    // b is closed while a and c remain: nothing is written, and a and c stay as they were.
    b.close();
    settle();
    assert!(
        !h.session_file().exists(),
        "nothing is saved while the application runs"
    );
    assert_eq!(session_windows::open_windows().len(), 2);
    // Now a, then c (the last one): the window closed last is c.
    a.close();
    settle();
    c.close();
    settle();
    assert_eq!(session_windows::open_windows().len(), 0);
    let session = quit(&h);
    assert_eq!(session.windows.len(), 1);
    let restored = restart(&h, false);
    assert_eq!(restored.len(), 1);
    assert_eq!(
        Harness::tab_folders(&restored[0], Side::Left),
        vec![h.root.join("a/left"), h.root.join("b/left")]
    );
    // Even with "all windows" the windows closed one by one are not back.
    for window in restored {
        window.close();
    }
    settle();
    assert_eq!(restart(&h, true).len(), 1);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn new_window_forwarded_to_a_running_instance_opens_the_folder_in_a_new_window() {
    // `lcmd --new-window DIR` in a second process reaches the running one as
    // `GApplication`'s command line, which hands the parsed options to
    // `open_request`; the forwarding itself (D-Bus) is `GApplication`'s and is
    // not tested here, only what the running instance does with the request.
    let h = Harness::new("newwindow-cli");
    let a = h.window("a");
    let pending = RefCell::new(None);
    let initial =
        |folder: &str| Initial::assign(Some(Target::dir(h.root.join(folder))), None, vec![]);
    // Without the flag: a new tab in the active window.
    application::open_request(h.app.upcast_ref(), initial("b/left"), false, &pending);
    assert!(pump(PATIENCE_SECS, &|| Harness::tab_folders(
        &a,
        Side::Left
    )
    .len()
        == 2));
    assert_eq!(session_windows::open_windows().len(), 1);
    // With it: a new window showing the folder in its left panel.
    application::open_request(h.app.upcast_ref(), initial("b/right"), true, &pending);
    assert!(pump(PATIENCE_SECS, &|| session_windows::open_windows()
        .len()
        == 2));
    let b = session_windows::open_windows()
        .into_iter()
        .find(|window| *window != a)
        .unwrap();
    assert_eq!(b.location(Side::Left), h.folder("b/right"));
    assert_eq!(
        Harness::tab_folders(&a, Side::Left).len(),
        2,
        "a is unchanged"
    );
    assert!(pending.borrow().is_none());
    // With the flag and no folder: a new window like the command makes.
    application::open_request(h.app.upcast_ref(), Initial::default(), true, &pending);
    assert!(pump(PATIENCE_SECS, &|| session_windows::open_windows()
        .len()
        == 3));
}

fn password_question(h: &Harness) -> JobQuestion {
    JobQuestion::Password {
        archive: h.folder("a/left/secret.zip"),
        wrong: false,
        can_skip: false,
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_password_prompt_moves_to_another_window_when_its_window_is_closed() {
    let h = Harness::new("newwindow-password");
    let a = h.window("a");
    let b = h.window("b");
    let answers = b.operations().test_ask(7, &password_question(&h));
    assert!(pump(PATIENCE_SECS, &|| b
        .operations()
        .test_prompt_over(&b)
        .is_some()));
    b.close();
    // The same prompt, shown again over the remaining window; the job still waits.
    assert!(pump(PATIENCE_SECS, &|| a
        .operations()
        .test_prompt_over(&a)
        .is_some()));
    assert!(answers.try_recv().is_err(), "nothing was answered");
    // Answering it reaches the job.
    let dialog = a.operations().test_prompt_over(&a).unwrap();
    let entry = find_named::<gtk::PasswordEntry>(&dialog, "archive-password-entry").unwrap();
    entry.set_text("secret");
    let unlock = find_named::<gtk::Button>(&dialog, "archive-password-unlock").unwrap();
    unlock.emit_clicked();
    // The check runs on a worker thread; the main loop must go on.
    let answer = RefCell::new(None);
    pump(PATIENCE_SECS, &|| {
        if answer.borrow().is_none() {
            *answer.borrow_mut() = answers.try_recv().ok();
        }
        answer.borrow().is_some()
    });
    let answer = answer.into_inner();
    assert!(
        matches!(answer, Some(Answer::Password(_))),
        "the password reaches the job"
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_certificate_prompt_moves_to_another_window_too() {
    let h = Harness::new("newwindow-certificate");
    let a = h.window("a");
    let b = h.window("b");
    let question = JobQuestion::Certificate {
        file: h.folder("a/left/locked.txt"),
        users: vec!["user".to_owned()],
        again: false,
    };
    let answers = b.operations().test_ask(8, &question);
    assert!(pump(PATIENCE_SECS, &|| b
        .operations()
        .test_prompt_over(&b)
        .is_some()));
    b.close();
    assert!(pump(PATIENCE_SECS, &|| a
        .operations()
        .test_prompt_over(&a)
        .is_some()));
    assert!(answers.try_recv().is_err());
    let dialog = a.operations().test_prompt_over(&a).unwrap();
    assert_eq!(dialog.widget_name(), "efs-certificate-dialog");
    // Closing the dialog is a cancel.
    dialog.force_close();
    assert!(matches!(answers.recv_timeout(PATIENCE), Ok(Answer::Abort)));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_password_prompt_of_the_only_window_is_cancelled_when_it_closes() {
    let h = Harness::new("newwindow-password-last");
    let a = h.window("a");
    let answers = a.operations().test_ask(9, &password_question(&h));
    assert!(pump(PATIENCE_SECS, &|| a
        .operations()
        .test_prompt_over(&a)
        .is_some()));
    a.close();
    assert!(matches!(answers.recv_timeout(PATIENCE), Ok(Answer::Abort)));
}

fn find_named<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, name: &str) -> Option<T> {
    let mut stack = vec![root.clone().upcast::<gtk::Widget>()];
    while let Some(widget) = stack.pop() {
        if widget.widget_name() == name
            && let Ok(found) = widget.clone().downcast::<T>()
        {
            return Some(found);
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            stack.push(next.clone());
            child = next.next_sibling();
        }
    }
    None
}

fn collect(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        collect(&next, out);
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn restore_all_windows_is_a_preferences_setting_that_is_saved() {
    let h = Harness::new("newwindow-setting");
    let a = h.window("a");
    let (close, root) = crate::settings::test_open_general(&a);
    pump(1, &|| false);
    let mut all = Vec::new();
    collect(&root, &mut all);
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::SwitchRow>())
        .find(|row| row.title() == "Restore all windows at start")
        .expect("the setting row")
        .clone();
    assert!(!row.is_active(), "off by default");
    row.set_active(true);
    pump(1, &|| false);
    assert!(a.config_snapshot().general.restore_all_windows);
    let saved = crate::tests::test_input::config_files_text(&h.root.join("config"));
    assert!(saved.contains("restore_all_windows = true"), "{saved}");
    close();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn automount_removable_is_a_preferences_setting_that_is_saved() {
    let h = Harness::new("automount-setting");
    let a = h.window("a");
    let (close, root) = crate::settings::test_open_general(&a);
    pump(1, &|| false);
    let mut all = Vec::new();
    collect(&root, &mut all);
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::SwitchRow>())
        .find(|row| row.title() == "Mount removable drives when inserted");
    if cfg!(windows) {
        assert!(row.is_none(), "Windows mounts drives itself");
        close();
        return;
    }
    let row = row.expect("the setting row").clone();
    assert!(!row.is_active(), "off by default");
    row.set_active(true);
    pump(1, &|| false);
    assert!(a.config_snapshot().general.automount_removable);
    let saved = crate::tests::test_input::config_files_text(&h.root.join("config"));
    assert!(saved.contains("automount_removable = true"), "{saved}");
    close();
}
