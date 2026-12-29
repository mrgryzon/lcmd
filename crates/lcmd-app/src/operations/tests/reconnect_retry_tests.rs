//! GUI test of Retry after a server dropped its mount: the server is connected
//! again before the job tries the item. No server is contacted: the mount is
//! held back and finished by the test.
//!
//! Each test is ignored and must run in its own process on an isolated X11
//! display.

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{Answer, AppState, JobQuestion, LoadState, Location, Msg, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "GTK can be initialised only once per process"]
fn retry_connects_a_dropped_server_first() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.retryconnect")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root = std::env::temp_dir().join(format!("lcmd-retry-connect-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&root), Location::local(&root)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    window.present();
    crate::network::credentials::disable_keyring();
    crate::network::hold_mounts_for_test();
    // Addresses of network mounts, not of SFTP: on Windows the built-in client
    // connects those, and no mount is held back.
    let ask = |server: &str| {
        let (sender, receiver) = mpsc::channel();
        window.operations().question(
            7,
            &JobQuestion::Error {
                loc: Location::Remote {
                    uri: format!("{server}/dir/file"),
                },
                err: "The specified location is not mounted".into(),
                summary: None,
                can_retry: true,
            },
            sender,
        );
        wait("the question", || {
            window.operations().test_alert().is_some()
        });
        (window.operations().test_alert().unwrap(), receiver)
    };

    // Mounted again, or the mount given up: the job gets its answer either way.
    for result in [None, Some(gio::IOErrorEnum::Cancelled)] {
        let (alert, answer) = ask("smb://nowhere.invalid");
        alert.respond("retry");
        let finish = || match result {
            None => Ok(()),
            Some(kind) => Err(glib::Error::new(kind, "cancelled")),
        };
        assert_eq!(answer.try_recv(), Err(mpsc::TryRecvError::Empty));
        wait("the mount", || {
            crate::network::finish_held_mount_for_test(finish())
        });
        let got = Rc::new(RefCell::new(None));
        wait("the answer", || {
            if let Ok(answer) = answer.try_recv() {
                got.replace(Some(answer));
            }
            got.borrow().is_some()
        });
        assert_eq!(got.take(), Some(Answer::Retry));
    }

    // A server that dropped the mount while GVfs still names it is connected
    // again by the first Retry.
    crate::places::navigation::drop_mount_for_test("smb://stale.invalid");
    let (alert, answer) = ask("smb://stale.invalid");
    alert.respond("retry");
    wait("the mount of the dropped server", || {
        assert_eq!(answer.try_recv(), Err(mpsc::TryRecvError::Empty));
        crate::network::finish_held_mount_for_test(Ok(()))
    });
    wait("the answer", || answer.try_recv() == Ok(Answer::Retry));

    // Skip needs no server.
    let (alert, answer) = ask("smb://nowhere.invalid");
    alert.respond("skip");
    wait("the alert closed", || {
        window.operations().test_alert().is_none()
    });
    assert_eq!(answer.try_recv(), Ok(Answer::Skip));
    assert!(!crate::network::finish_held_mount_for_test(Ok(())));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "GTK can be initialised only once per process"]
fn a_folder_of_a_server_that_is_not_connected_offers_to_connect() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.notconnected")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    crate::network::credentials::disable_keyring();
    crate::network::hold_mounts_for_test();
    let root = std::env::temp_dir().join(format!("lcmd-not-connected-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let share = Location::Remote {
        uri: "smb://nowhere.invalid/share".to_owned(),
    };
    let window = LcmdWindow::new(
        &app,
        AppState::new(share, Location::local(&root)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    window.present();
    let panel = window.panel(Side::Left);
    let button = panel.retry_button();
    let page: adw::StatusPage = button
        .ancestor(adw::StatusPage::static_type())
        .and_downcast()
        .expect("the error page");

    // What the listing of a restored tab ends with when its mount is gone.
    window.dispatch(Msg::Refresh);
    let (tab_id, r#gen) = {
        let state = window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        let LoadState::Loading { r#gen } = tab.load else {
            panic!("{:?}", tab.load);
        };
        (tab.id, r#gen)
    };
    window.dispatch(Msg::ListingFailed {
        side: Side::Left,
        tab_id,
        r#gen,
        message: "I/O error: The specified location is not mounted".to_owned(),
        diagnosis: None,
        denied: false,
        unconnected: true,
    });
    wait("the page", || page.title() == "Not connected");
    assert_eq!(
        page.description().as_deref(),
        Some("The server of this folder is not connected.")
    );
    let label = button.child().and_downcast::<gtk::Label>().unwrap();
    assert_eq!(label.text(), "Connect");

    // The button connects the server.
    button.emit_clicked();
    wait("the mount", || {
        crate::network::finish_held_mount_for_test(Err(glib::Error::new(
            gio::IOErrorEnum::Cancelled,
            "cancelled",
        )))
    });
    let _ = std::fs::remove_dir_all(&root);
}
