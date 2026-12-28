//! GUI tests of the delay lock of systemd-logind, with a stand-in for it on a
//! bus of its own.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use std::cell::{Cell, RefCell};
use std::io::{BufRead as _, BufReader, Read as _};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gio::prelude::*;
use gtk::prelude::*;
use lcmd_core::{Location, Msg, Outcome, Side};

use super::quit_tests::{act, folders, pump, show, start};
use crate::window::shutdown::{TEST_BUS, held};

const PATH: &str = "/org/freedesktop/login1";
const INTERFACE: &str = "org.freedesktop.login1.Manager";
const XML: &str = r#"<node><interface name="org.freedesktop.login1.Manager">
<method name="Inhibit">
<arg type="s" direction="in"/><arg type="s" direction="in"/>
<arg type="s" direction="in"/><arg type="s" direction="in"/>
<arg type="h" direction="out"/>
</method></interface></node>"#;

/// A message bus of its own, stopped when dropped.
struct Bus {
    daemon: Child,
    connection: gio::DBusConnection,
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

fn bus() -> Bus {
    let mut daemon = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("dbus-daemon");
    let mut address = String::new();
    BufReader::new(daemon.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let address = address.trim().to_owned();
    let connection = gio::DBusConnection::for_address_sync(
        &address,
        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None,
        gio::Cancellable::NONE,
    )
    .unwrap();
    TEST_BUS.set(Some(address));
    Bus { daemon, connection }
}

/// What the stand-in was asked, and how many locks it got back.
#[derive(Default)]
struct Login {
    asked: RefCell<Vec<(String, String, String, String)>>,
    returned: Arc<AtomicUsize>,
}

impl Login {
    fn open(bus: &Bus) -> Rc<Self> {
        let login = Rc::new(Self::default());
        let info = gio::DBusNodeInfo::for_xml(XML).unwrap();
        let own = Rc::clone(&login);
        bus.connection
            .register_object(PATH, &info.lookup_interface(INTERFACE).unwrap())
            .method_call(move |_, _, _, _, _, parameters, invocation| {
                own.asked.borrow_mut().push(parameters.get().unwrap());
                let (mut reader, writer) = std::io::pipe().unwrap();
                let returned = Arc::clone(&own.returned);
                std::thread::spawn(move || {
                    let _ = reader.read(&mut [0]);
                    returned.fetch_add(1, Ordering::SeqCst);
                });
                let files = gio::UnixFDList::new();
                let index = files.append(&writer).unwrap();
                invocation.return_value_with_unix_fd_list(
                    Some(&(glib::variant::Handle(index),).to_variant()),
                    Some(&files),
                );
            })
            .build()
            .unwrap();
        bus.connection
            .call_sync(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "RequestName",
                Some(&("org.freedesktop.login1", 0_u32).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                10_000,
                gio::Cancellable::NONE,
            )
            .unwrap();
        login
    }

    fn returned(&self) -> usize {
        self.returned.load(Ordering::SeqCst)
    }
}

/// Runs the main loop for `time`.
fn settle(time: Duration) {
    let until = Instant::now() + time;
    pump(&|| Instant::now() >= until);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_shutdown_is_delayed_only_while_jobs_last() {
    let root = folders("shutdown-lock");
    let bus = bus();
    let login = Login::open(&bus);
    start(&root, {
        let login = Rc::clone(&login);
        move |windows| {
            let operations = windows[0].operations();
            // A job that ends at once is not worth it.
            operations.test_insert_job(1, "Copy", Side::Left);
            settle(Duration::from_millis(300));
            operations.test_finish_job(1, Outcome::Ok);
            settle(Duration::from_millis(1500));
            assert!(login.asked.borrow().is_empty());

            operations.test_insert_job(2, "Copy", Side::Left);
            operations.test_insert_job(3, "Copy", Side::Left);
            assert!(pump(&held));
            let asked = login.asked.borrow().clone();
            let [(what, who, _, mode)] = asked.as_slice() else {
                panic!("{asked:?}");
            };
            assert_eq!(
                (what.as_str(), who.as_str(), mode.as_str()),
                ("shutdown", "lcmd", "delay")
            );
            operations.test_finish_job(2, Outcome::Ok);
            settle(Duration::from_millis(500));
            assert!(held() && login.returned() == 0);
            operations.test_finish_job(3, Outcome::Ok);
            assert!(pump(&|| login.returned() == 1));
            assert!(!held());

            // Again for the next job, once.
            operations.test_insert_job(4, "Copy", Side::Left);
            assert!(pump(&held));
            assert_eq!(login.asked.borrow().len(), 2);
            operations.test_finish_job(4, Outcome::Ok);
            assert!(pump(&|| login.returned() == 2));
            act(&windows[0], "quit");
            true
        }
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_shutdown_cancels_the_jobs_before_the_lock_goes_back() {
    let root = folders("shutdown-cancel");
    std::fs::write(root.join("one/file.txt"), b"new").unwrap();
    std::fs::write(root.join("two/file.txt"), b"old").unwrap();
    let bus = bus();
    let login = Login::open(&bus);
    let connection = bus.connection.clone();
    start(&root, {
        let root = root.clone();
        let step = Cell::new(0);
        move |windows| {
            let window = &windows[0];
            step.set(step.get() + 1);
            if step.get() == 1 {
                show(windows, &root, &["one"]);
                window.dispatch(Msg::SwitchActiveTo(Side::Right));
                window.dispatch(Msg::OpenTabAt(Location::local(root.join("two"))));
                window.dispatch(Msg::SwitchActiveTo(Side::Left));
                return false;
            }
            assert!(pump(&|| !window.panel(Side::Left).entries().is_empty()));
            window
                .panel(Side::Left)
                .select_location(&Location::local(root.join("one/file.txt")));
            // A copy that stops at a question: a job that stays.
            act(window, "copy");
            assert!(pump(&|| window.operations().test_has_form()));
            window.operations().test_submit_form("Copy");
            assert!(pump(&|| window.operations().test_question().is_some()));
            assert!(pump(&held));

            let say = |down: bool| {
                connection
                    .emit_signal(
                        None,
                        PATH,
                        INTERFACE,
                        "PrepareForShutdown",
                        Some(&(down,).to_variant()),
                    )
                    .unwrap();
            };
            // Called off: nothing happens.
            say(false);
            settle(Duration::from_millis(500));
            assert_eq!(window.operations().test_unfinished_jobs(), 1);
            assert!(held() && login.returned() == 0);

            say(true);
            assert!(pump(&|| login.returned() == 1));
            assert_eq!(window.operations().test_unfinished_jobs(), 0);
            assert_eq!(std::fs::read(root.join("two/file.txt")).unwrap(), b"old");
            assert_eq!(std::fs::read_dir(root.join("two")).unwrap().count(), 1);
            // lcmd is still there: the shutdown may take its time.
            assert!(window.is_visible());
            act(window, "quit");
            true
        }
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn without_logind_jobs_run_as_ever() {
    let root = folders("shutdown-none");
    let _bus = bus();
    start(&root, |windows| {
        let operations = windows[0].operations();
        operations.test_insert_job(1, "Copy", Side::Left);
        settle(Duration::from_secs(2));
        assert!(!held());
        operations.test_finish_job(1, Outcome::Ok);
        settle(Duration::from_millis(500));
        act(&windows[0], "quit");
        true
    });
    let _ = std::fs::remove_dir_all(&root);
}
