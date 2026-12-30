//! GUI tests of the app-wide administrator mode with the elevation helper.
//! `pkexec` and polkit cannot authenticate here, so a test hook starts the
//! `lcmd-helper` binary directly with the user's own rights (or a stand-in
//! that exits like `pkexec` after a cancelled authentication): the window,
//! its registry, the banner, the jobs and the panels behave as in a real
//! elevated session; only the rights do not change.
//! Each test is ignored and runs in its own process on an isolated X11 display.
#![allow(clippy::unused_self, dead_code)]

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, Side};

use crate::elevate::Backend;
use crate::window::{LcmdWindow, WindowOptions};

/// The `lcmd-helper` binary in the target folder of the test executable (built
/// by `cargo test --workspace`, which builds it for its own tests).
pub(crate) fn helper_binary() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let found = exe
        .ancestors()
        .skip(1)
        .take(6)
        .map(|folder| folder.join("lcmd-helper"))
        .find(|candidate| candidate.is_file());
    found.unwrap_or_else(|| {
        panic!(
            "lcmd-helper not found above {}: build it with `cargo build -p lcmd-helper`",
            exe.display()
        )
    })
}

/// Chooses the helper backend and starts the real helper without `pkexec`.
pub(crate) fn use_test_helper() {
    crate::elevate::set_backend_for_test(Backend::Helper);
    crate::elevate::set_launcher_for_test(helper_binary(), Vec::new());
}

pub(crate) struct Harness {
    pub(crate) window: LcmdWindow,
    root: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    pub(crate) fn new(id: &str) -> Self {
        use_test_helper();
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (left, right) = (root.join("left"), root.join("right"));
        for dir in [&left, &right] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(left.join("a.txt"), "alpha").unwrap();
        std::fs::write(left.join("b.txt"), "beta").unwrap();
        std::fs::create_dir_all(left.join("sub")).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1200, 800);
        window.present();
        let harness = Self {
            window,
            root,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("listing", &|| harness.listed(Side::Left, "a.txt"));
        harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        harness.window.panel(Side::Left).view().grab_focus();
        harness
    }

    fn left(&self) -> PathBuf {
        self.root.join("left")
    }

    fn right(&self) -> PathBuf {
        self.root.join("right")
    }

    fn listed(&self, side: Side, name: &str) -> bool {
        self.window
            .panel(side)
            .entries()
            .iter()
            .any(|entry| entry.name == name)
    }

    pub(crate) fn pump(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(crate) fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            Self::pump(Duration::from_millis(20));
        }
    }

    pub(crate) fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn elevated(&self) -> bool {
        self.window.registry().is_elevated()
    }

    fn banner(&self) -> libadwaita::Banner {
        self.window.elevation_banner()
    }

    fn enabled(&self, action: &str) -> bool {
        self.window
            .lookup_action(action)
            .unwrap_or_else(|| panic!("no action {action}"))
            .is_enabled()
    }

    /// The text of every label inside the window's toasts.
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

    pub(crate) fn enter(&self) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, "open-as-administrator", None);
        self.wait("administrator mode", &|| self.elevated());
        self.wait("banner", &|| self.banner().is_revealed());
    }

    fn is_loaded(&self, side: Side) -> bool {
        matches!(
            self.window.state_snapshot().panel(side).active_tab().load,
            LoadState::Loaded { .. }
        )
    }

    /// The generation of the last listing request of the panel on `side`.
    fn load_generation(&self, side: Side) -> u64 {
        match self.window.state_snapshot().panel(side).active_tab().load {
            LoadState::Loading { r#gen }
            | LoadState::Loaded { r#gen }
            | LoadState::Failed { r#gen, .. } => r#gen,
            LoadState::Idle => 0,
        }
    }

    fn requests(&self) -> std::collections::BTreeMap<&'static str, u64> {
        self.window
            .registry()
            .elevation()
            .map(|helper| helper.connection().request_counts())
            .unwrap_or_default()
    }

    fn select(&self, side: Side, name: &str) {
        let panel = self.window.panel(side);
        let find = || {
            (0..panel.selection().n_items()).find(|&index| {
                panel
                    .selection()
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .is_some_and(|row| row.name() == name)
            })
        };
        self.wait(name, &|| find().is_some());
        panel.selection().set_selected(find().unwrap());
        panel.focus_cursor_row();
        Self::pump(Duration::from_millis(200));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_mode_enter_from_the_command_and_leave_from_the_banner() {
    let h = Harness::new("elevmode-enter");
    assert!(!h.elevated());
    assert!(!h.banner().is_revealed(), "no banner in normal mode");
    assert!(crate::commands::command_palette::available_for_test(
        &h.window,
        "nav.open-as-administrator"
    ));
    assert!(!crate::commands::command_palette::available_for_test(
        &h.window,
        "nav.leave-administrator"
    ));
    crate::places::gui_tests::places_tests::screenshot("elevation-normal");

    h.enter();
    assert!(h.banner().is_revealed());
    assert_eq!(
        h.banner().title(),
        "This window works with administrator rights"
    );
    assert_eq!(
        h.banner().button_label().as_deref(),
        Some("Leave administrator mode")
    );
    // Both panels (not only the active one) are listed through the helper,
    // and the mode is not offered again.
    h.wait("both panels reloaded", &|| {
        h.requests().get("read_dir").copied().unwrap_or(0) >= 2
    });
    assert!(!crate::commands::command_palette::available_for_test(
        &h.window,
        "nav.open-as-administrator"
    ));
    assert!(crate::commands::command_palette::available_for_test(
        &h.window,
        "nav.leave-administrator"
    ));
    // The session keeps plain local locations: the mode is never persisted.
    let mut session = lcmd_core::WindowSession::default();
    crate::application::capture_session(&h.window, &mut session);
    for panel in &session.panels {
        for tab in &panel.tabs {
            assert_eq!(tab.location.kind, "local", "{:?}", tab.location);
            assert!(tab.location.uri.is_none(), "{:?}", tab.location);
        }
    }
    crate::places::gui_tests::places_tests::screenshot("elevation-light");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    crate::places::gui_tests::places_tests::screenshot("elevation-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);

    // The helper lives as long as the mode.
    let helper = Arc::downgrade(&h.window.registry().elevation().unwrap());
    // The banner button leaves the mode.
    h.banner().emit_by_name::<()>("button-clicked", &[]);
    h.wait("left", &|| !h.elevated());
    assert!(!h.banner().is_revealed());
    h.wait("helper dropped", &|| helper.upgrade().is_none());
    assert!(h.listed(Side::Left, "a.txt"), "the panel listed again");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_mode_from_the_error_page_retries_the_location() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new("elevmode-page");
    let locked = h.left().join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(std::fs::read_dir(&locked).is_err(), "not run as root");
    h.select(Side::Left, "locked");
    h.press(&["Return"]);
    h.wait("error page", &|| {
        h.window.panel(Side::Left).error_page_state().is_some()
    });
    let (title, _, offered) = h.window.panel(Side::Left).error_page_state().unwrap();
    assert_eq!(title, "Permission denied");
    assert!(offered, "the page offers administrator rights");
    h.window.panel(Side::Left).elevate_button().emit_clicked();
    h.wait("administrator mode", &|| h.elevated());
    // The location was listed again through the helper (which has the user's
    // rights in this test, so it fails the same way) and the page no longer
    // offers the mode.
    h.wait("the retry went through the helper", &|| {
        h.requests().iter().any(|(_, count)| *count > 0)
            && matches!(
                h.window
                    .state_snapshot()
                    .panel(Side::Left)
                    .active_tab()
                    .load,
                LoadState::Failed { .. }
            )
    });
    assert_eq!(h.window.location(Side::Left), Location::local(&locked));
    h.wait("no button", &|| {
        h.window
            .panel(Side::Left)
            .error_page_state()
            .is_some_and(|(_, _, offered)| !offered)
    });
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_mode_copies_between_panels_in_the_helper() {
    let h = Harness::new("elevmode-copy");
    let listed_before = [Side::Left, Side::Right].map(|side| h.load_generation(side));
    h.enter();
    // Entering reloads both panels through the helper. The listing that was
    // there already does not count: a reply that arrives after the cursor is
    // set replaces the rows and drops it, and F5 then finds nothing to copy.
    h.wait("both panels listed through the helper", &|| {
        [Side::Left, Side::Right]
            .into_iter()
            .zip(listed_before)
            .all(|(side, before)| h.load_generation(side) > before && h.is_loaded(side))
    });
    h.wait("a.txt listed", &|| h.listed(Side::Left, "a.txt"));
    h.select(Side::Left, "a.txt");
    h.window.focus_active_panel();
    h.wait("cursor on a.txt", &|| {
        h.window
            .panel(Side::Left)
            .selected_entry()
            .is_some_and(|entry| entry.name == "a.txt")
    });
    let before = h.requests().get("copy_file").copied().unwrap_or(0);
    h.press(&["F5"]);
    h.wait("copy dialog", &|| h.window.operations().test_has_form());
    Harness::pump(Duration::from_millis(500));
    h.press(&["Return"]);
    h.wait("copied file", &|| {
        std::fs::read_to_string(h.right().join("a.txt")).is_ok_and(|text| text == "alpha")
    });
    let counts = h.requests();
    assert!(
        counts.get("copy_file").copied().unwrap_or(0) > before,
        "the copy ran in the helper: {counts:?}"
    );
    // The right panel lists it without a watcher.
    h.wait("right panel refreshed", &|| h.listed(Side::Right, "a.txt"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_mode_has_no_watcher_but_refreshes_with_ctrl_r() {
    let h = Harness::new("elevmode-watch");
    // Normal mode: the watcher lists new files by itself.
    std::fs::write(h.left().join("seen-by-watcher.txt"), "x").unwrap();
    h.wait("watcher", &|| h.listed(Side::Left, "seen-by-watcher.txt"));
    h.enter();
    h.wait("listed again", &|| {
        h.listed(Side::Left, "seen-by-watcher.txt")
    });
    std::fs::write(h.left().join("unseen.txt"), "x").unwrap();
    Harness::pump(Duration::from_millis(2500));
    assert!(
        !h.listed(Side::Left, "unseen.txt"),
        "no folder watcher while elevated"
    );
    h.window.panel(Side::Left).view().grab_focus();
    h.press(&["Control_L+r"]);
    h.wait("Ctrl+R", &|| h.listed(Side::Left, "unseen.txt"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_mode_denies_what_needs_the_user_with_a_reason() {
    let h = Harness::new("elevmode-policy");
    h.select(Side::Left, "a.txt");
    h.wait("trash allowed", &|| h.enabled("context-trash"));
    h.enter();
    h.wait("trash refused", &|| !h.enabled("context-trash"));
    assert!(!h.enabled("external-editor"), "Edit is refused");
    assert!(h.enabled("delete"), "permanent deletion stays");
    assert!(h.enabled("copy"));
    // The reason is a toast when the shortcut is used.
    let denial = h.window.action_denial("context-trash").unwrap();
    assert_eq!(denial.code, lcmd_core::policy::DenialCode::Elevated);
    h.window.show_denial(&denial);
    h.wait("reason toast", &|| {
        h.toasts()
            .iter()
            .any(|text| text.contains("administrator rights"))
    });
    // Leaving brings them back.
    h.banner().emit_by_name::<()>("button-clicked", &[]);
    h.wait("trash allowed again", &|| h.enabled("context-trash"));
}

/// A stand-in for `pkexec` that exits with `code` without answering.
fn failing_launcher(code: &str) {
    crate::elevate::set_launcher_for_test(
        PathBuf::from("/bin/sh"),
        vec!["-c".into(), format!("exit {code}")],
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_mode_cancelled_authentication_changes_nothing() {
    let h = Harness::new("elevmode-cancel");
    for (code, reason) in [
        ("126", "Authentication was cancelled"),
        ("127", "You are not authorized to act as administrator"),
    ] {
        failing_launcher(code);
        gio::prelude::ActionGroupExt::activate_action(&h.window, "open-as-administrator", None);
        h.wait("the reason", &|| {
            h.toasts().iter().any(|text| text.contains(reason))
        });
        assert!(!h.elevated());
        assert!(!h.banner().is_revealed());
        assert!(h.listed(Side::Left, "a.txt"));
    }
    // A missing helper program says so as well.
    crate::elevate::set_launcher_for_test(h.root.join("no-such-helper"), Vec::new());
    gio::prelude::ActionGroupExt::activate_action(&h.window, "open-as-administrator", None);
    h.wait("start failure", &|| {
        h.toasts()
            .iter()
            .any(|text| text.contains("could not be started"))
    });
    assert!(!h.elevated());
    // And the mode can still be entered afterwards.
    use_test_helper();
    h.enter();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_mode_ends_with_a_toast_when_the_helper_is_killed() {
    let h = Harness::new("elevmode-killed");
    // The wrapper records its process id and becomes the helper.
    let pid_file = h.root.join("helper.pid");
    crate::elevate::set_launcher_for_test(
        PathBuf::from("/bin/sh"),
        vec![
            "-c".into(),
            "echo $$ > \"$1\"; exec \"$2\"".into(),
            "sh".into(),
            pid_file.to_string_lossy().into_owned(),
            helper_binary().to_string_lossy().into_owned(),
        ],
    );
    h.enter();
    let pid = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .to_owned();
    // Only the process this test started.
    let status = std::process::Command::new("kill")
        .args(["-KILL", &pid])
        .status()
        .unwrap();
    assert!(status.success());
    h.wait("mode left", &|| !h.elevated());
    assert!(!h.banner().is_revealed());
    h.wait("toast", &|| {
        h.toasts()
            .iter()
            .any(|text| text.contains("The administrator helper stopped"))
    });
    h.wait("panels listed with normal rights", &|| {
        h.listed(Side::Left, "a.txt")
    });
    // The mode can be entered again.
    use_test_helper();
    h.enter();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_without_the_helper_keeps_the_gvfs_admin_backend() {
    let h = Harness::new("elevmode-fallback");
    crate::elevate::set_available_for_test(true);
    crate::elevate::set_mount_result_for_test(Ok(()));
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    gio::prelude::ActionGroupExt::activate_action(&h.window, "open-as-administrator", None);
    // The per-location behaviour: an admin:/// location and no app-wide mode.
    h.wait("admin location", &|| {
        lcmd_core::elevate::is_elevated(&h.window.location(Side::Left))
    });
    assert!(!h.elevated());
    assert!(!h.banner().is_revealed());
    assert_eq!(crate::elevate::mounts_for_test(), 1);
}

/// The helper with more rights than the user: a proxy in front of the real
/// helper maps `…/admin-only` (which the user may not read) to `…/for-helper`
/// (the same length, so the frames stay as they are) and back.
fn use_privileged_helper() {
    const PROXY: &str = r"
import os, subprocess, sys, threading
helper = subprocess.Popen([sys.argv[1]], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
def forward(source, target, old, new):
    while data := os.read(source, 1 << 20):
        view = memoryview(data.replace(old, new))
        while view:
            view = view[os.write(target, view):]
    os.close(target)
answers = threading.Thread(
    target=forward, args=(helper.stdout.fileno(), 1, b'for-helper', b'admin-only'))
answers.start()
forward(0, helper.stdin.fileno(), b'admin-only', b'for-helper')
answers.join()
helper.wait()
";
    crate::elevate::set_launcher_for_test(
        PathBuf::from("python3"),
        vec![
            "-c".to_owned(),
            PROXY.to_owned(),
            helper_binary().display().to_string(),
        ],
    );
}

/// `admin-only`, which the user may not read, and its content for
/// [`use_privileged_helper`]: a folder `inner`, a file `secret.txt`.
fn admin_only_folder(h: &Harness) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let (locked, content) = (h.root.join("admin-only"), h.root.join("for-helper"));
    std::fs::create_dir_all(content.join("inner")).unwrap();
    std::fs::write(content.join("secret.txt"), "x").unwrap();
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(std::fs::read_dir(&locked).is_err(), "not run as root");
    locked
}

/// Types `text` into the left panel's path bar and presses Enter.
fn enter_path(h: &Harness, text: &str) -> gtk::Entry {
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.window.edit_path();
    let entry = h.window.path_entry();
    entry.set_text(text);
    entry.emit_activate();
    entry
}

/// The paths the completion of `entry` offers, while it is open.
fn completions(entry: &gtk::Entry) -> Vec<String> {
    let mut child = entry.first_child();
    while let Some(widget) = child {
        if let Some(popover) = widget.downcast_ref::<gtk::Popover>() {
            let list = popover
                .child()
                .and_downcast::<gtk::ScrolledWindow>()
                .and_then(|scroll| scroll.child())
                .and_then(|view| view.first_child().or(Some(view)))
                .and_downcast::<gtk::ListBox>();
            if let Some(list) = list.filter(|_| popover.is_visible()) {
                return (0..)
                    .map_while(|index| list.row_at_index(index))
                    .filter_map(|row| row.child().and_downcast::<gtk::Label>())
                    .map(|label| label.text().to_string())
                    .collect();
            }
        }
        child = widget.next_sibling();
    }
    Vec::new()
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_mode_path_bar_opens_what_only_the_administrator_may_read() {
    let h = Harness::new("elevmode-pathbar");
    use_privileged_helper();
    let locked = admin_only_folder(&h);
    h.enter();
    let cursor = |name: &str| {
        h.window
            .state_snapshot()
            .panel(Side::Left)
            .active_tab()
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.name == name)
    };
    let leave_folder = || {
        h.window.dispatch(Msg::Navigate(Location::local(h.left())));
        h.wait("back", &|| h.listed(Side::Left, "a.txt"));
    };

    // The folder itself, in quotes too, and as admin:// address.
    let path = locked.display().to_string();
    for text in [
        path.clone(),
        format!("\"{path}\""),
        format!("{path}/"),
        format!("admin://{path}"),
    ] {
        let entry = enter_path(&h, &text);
        h.wait(&format!("{text} opened"), &|| {
            h.listed(Side::Left, "secret.txt")
        });
        assert!(!entry.has_css_class("error"), "{text}");
        leave_folder();
    }
    // A file in it, by its full path, by a relative one and by admin://.
    for text in [
        format!("{path}/secret.txt"),
        "../admin-only/secret.txt".to_owned(),
        format!("admin://{path}/secret.txt"),
    ] {
        enter_path(&h, &text);
        h.wait(&format!("cursor for {text}"), &|| cursor("secret.txt"));
        leave_folder();
    }
    // The user's own places, and nothing at all.
    enter_path(&h, "~");
    h.wait("home", &|| {
        h.window.location(Side::Left) == Location::local(glib::home_dir())
    });
    leave_folder();
    for text in [
        format!("{path}/missing"),
        format!("{path}/secret.txt/"),
        format!("\"{path}/missing\""),
    ] {
        let entry = enter_path(&h, &text);
        h.wait(&format!("{text} refused"), &|| entry.has_css_class("error"));
        assert_eq!(h.window.location(Side::Left), Location::local(h.left()));
    }

    // The completion lists the folder's folders.
    h.window.edit_path();
    let entry = h.window.path_entry();
    entry.set_text(&format!("{path}/"));
    h.wait("completion", &|| {
        completions(&entry) == [format!("{path}/inner")]
    });
    assert!(!entry.has_css_class("error"));
    entry.set_text(&format!("{path}/missing/"));
    h.wait("no such folder", &|| entry.has_css_class("error"));
    assert!(
        entry
            .tooltip_text()
            .is_some_and(|text| text.contains("Could not read folder"))
    );
}

/// Which files are mailboxes is decided by content, which only the helper may read.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_mode_opens_a_mailbox_only_the_administrator_may_read() {
    let h = Harness::new("elevmode-mailbox");
    use_privileged_helper();
    let locked = admin_only_folder(&h);
    std::fs::write(
        h.root.join("for-helper").join("ann"),
        "From bob@example.org Tue Nov 14 22:13:20 2023\nFrom: bob@example.org\n\
         Subject: Hello\n\nText.\n",
    )
    .unwrap();
    h.enter();
    enter_path(&h, &locked.display().to_string());
    h.wait("the folder", &|| h.listed(Side::Left, "ann"));
    h.select(Side::Left, "ann");
    h.window.focus_active_panel();
    h.press(&["Return"]);
    h.wait("the mailbox", &|| {
        h.listed(
            Side::Left,
            "2023-11-14 22.13.20 bob@example.org - Hello.eml",
        )
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_mode_is_not_started_by_a_path_the_user_may_not_read() {
    let h = Harness::new("elevmode-pathbar-user");
    use_privileged_helper();
    let locked = admin_only_folder(&h);
    let path = locked.display().to_string();
    for text in [
        path.clone(),
        format!("\"{path}\""),
        format!("{path}/secret.txt"),
    ] {
        let entry = enter_path(&h, &text);
        Harness::pump(Duration::from_millis(500));
        assert!(entry.has_css_class("error"), "{text}");
        assert_eq!(
            entry.tooltip_text().as_deref(),
            Some("You do not have permission to do this.")
        );
        assert_eq!(h.window.location(Side::Left), Location::local(h.left()));
        assert!(!h.elevated(), "{text}");
    }
    h.window.edit_path();
    let entry = h.window.path_entry();
    entry.set_text(&format!("{path}/"));
    Harness::pump(Duration::from_millis(500));
    assert_eq!(completions(&entry), Vec::<String>::new());
    assert!(!h.elevated());
}

/// Administrator mode has no trash (it would be the administrator's): Delete
/// asks even with "Confirm before deleting" off, and offers nothing that
/// would stop it asking.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_mode_delete_asks_whatever_the_setting_says() {
    let h = Harness::new("elevmode-delete");
    h.window
        .save_config_setting("general.confirm_delete", &false)
        .unwrap();
    let listed_before = h.load_generation(Side::Left);
    h.enter();
    // Entering lists the panels again through the helper; the cursor is put
    // on the file only then.
    h.wait("listed through the helper", &|| {
        h.load_generation(Side::Left) > listed_before && h.is_loaded(Side::Left)
    });
    h.wait("a.txt listed", &|| h.listed(Side::Left, "a.txt"));
    h.select(Side::Left, "a.txt");
    gio::prelude::ActionGroupExt::activate_action(&h.window, "delete", None);
    h.wait("the question", &|| {
        h.window
            .operations()
            .test_alert()
            .is_some_and(|alert| alert.is_mapped())
    });
    let alert = h.window.operations().test_alert().unwrap();
    assert_eq!(
        alert.heading().as_deref(),
        Some("Delete 1 item permanently?")
    );
    assert!(!alert.has_response("trash"));
    assert!(alert.extra_child().is_none(), "no \"don't ask again\"");
    alert.respond("cancel");
    assert!(h.left().join("a.txt").exists());
}

/// The same while the panel does not know its file system yet, when the
/// entries alone would look like any local files.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevation_mode_delete_asks_before_the_file_system_is_known() {
    let h = Harness::new("elevmode-delete-unknown");
    h.window
        .save_config_setting("general.confirm_delete", &false)
        .unwrap();
    let listed_before = h.load_generation(Side::Left);
    h.enter();
    h.wait("listed through the helper", &|| {
        h.load_generation(Side::Left) > listed_before && h.is_loaded(Side::Left)
    });
    let entries: Vec<_> = h
        .window
        .panel(Side::Left)
        .entries()
        .into_iter()
        .filter(|entry| entry.name == "a.txt")
        .collect();
    assert_eq!(entries.len(), 1);
    // The answer of the new listing needs the main loop, which does not run
    // between these two calls.
    h.window
        .dispatch(Msg::Navigate(Location::local(h.left().join("sub"))));
    assert!(h.window.panel_fs_info(Side::Left).is_none());
    h.window
        .operations()
        .delete_entries(Side::Left, entries, false);
    h.wait("the question", &|| {
        h.window
            .operations()
            .test_alert()
            .is_some_and(|alert| alert.is_mapped())
    });
    let alert = h.window.operations().test_alert().unwrap();
    assert!(!alert.has_response("trash"));
    alert.respond("cancel");
    assert!(h.left().join("a.txt").exists());
}
