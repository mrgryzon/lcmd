//! The launch context of every application lcmd starts (see `launch_context`):
//! it is the display's context (it carries the XDG activation token that lets a
//! running application raise its window) with the host environment applied.
//! Ignored: GTK is initialised once per process (see `places_tests`). No
//! program is started: the launchers record the context they would have got.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Entry, Location, Side};
use libadwaita as adw;

use crate::launch::launch_context::{self, seam};
use crate::panel::interactions::launch_seam;
use crate::window::{LcmdWindow, WindowOptions};

fn pump_until(what: &str, condition: &dyn Fn() -> bool) {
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

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn launches_get_the_display_context_with_the_host_environment() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.launchctx")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root = std::env::temp_dir().join(format!("lcmd-launchctx-{}", std::process::id()));
    let left = root.join("left");
    for dir in [&left, &root.join("right"), &root.join("config")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(left.join("note.txt"), "x").unwrap();
    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), Location::local(root.join("right"))),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump_until("listing", &|| {
        window
            .panel(Side::Left)
            .entries()
            .iter()
            .any(|entry| entry.name == "note.txt")
    });

    // The helper: the display's context, with the AppImage changes applied.
    let context = launch_context::for_widget(&window);
    assert!(context.is::<gtk::gdk::AppLaunchContext>());
    let changes: Vec<(String, Option<std::ffi::OsString>)> = vec![
        ("LD_LIBRARY_PATH".to_owned(), Some("/host/lib".into())),
        ("GTK_PATH".to_owned(), None),
    ];
    lcmd_gio::apply_host_env_changes(&context, &changes);
    let environment = context.environment();
    assert!(
        environment
            .iter()
            .any(|entry| entry == "LD_LIBRARY_PATH=/host/lib"),
        "{environment:?}"
    );
    assert!(
        !environment
            .iter()
            .any(|entry| entry.to_string_lossy().starts_with("GTK_PATH=")),
        "{environment:?}"
    );

    // The open paths hand it down: Enter on a file and F4 without an editor command.
    let entry: Entry = window
        .panel(Side::Left)
        .entries()
        .iter()
        .find(|entry| entry.name == "note.txt")
        .map(|entry| (**entry).clone())
        .unwrap();
    let _ = seam::take();
    let _ = launch_seam::take_shell_opened();
    window.interactions().open_default(&entry);
    pump_until("default launch", &|| true);
    window.interactions().open_in_editor(&left.join("note.txt"));
    let remote = Entry {
        location: Location::Remote {
            // Not of a server that a client of lcmd reads: that file is fetched
            // first, on Windows also over SFTP.
            uri: "smb://example.invalid/note.txt".into(),
        },
        ..entry
    };
    window.interactions().open_default(&remote);
    // On Windows a local file goes through the shell (`ShellExecuteW`), which
    // gets no context, not GIO: only the editor and the remote location have one.
    let expected: &[bool] = if cfg!(windows) {
        &[true, true]
    } else {
        &[true, true, true]
    };
    assert_eq!(seam::take(), expected);
    let to_the_shell = if cfg!(windows) {
        vec![left.join("note.txt")]
    } else {
        Vec::new()
    };
    assert_eq!(launch_seam::take_shell_opened(), to_the_shell);
    let _ = std::fs::remove_dir_all(&root);
}
