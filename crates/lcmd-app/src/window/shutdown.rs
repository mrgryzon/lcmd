//! The moment before the computer goes down: while jobs run, lcmd holds a
//! delay lock of systemd-logind. `systemctl poweroff`, and a desktop that asks
//! nobody before a shutdown (niri, sway), then still leave the jobs a few
//! seconds to stop and remove their unfinished files.
//!
//! The lock only delays, for at most `InhibitDelayMaxSec` (5 seconds unless
//! the administrator changed it). It never forbids a shutdown. It is driven by
//! [`logout`](crate::window::logout), in the rhythm of the logout inhibitor.
//! Without logind, or in a sandbox that does not let lcmd talk to it, nothing
//! happens.

use std::cell::{Cell, RefCell};
use std::os::fd::OwnedFd;
use std::time::Duration;

use gio::prelude::*;

use crate::i18n::gettext;
use crate::window::session_windows;

const NAME: &str = "org.freedesktop.login1";
const PATH: &str = "/org/freedesktop/login1";
const INTERFACE: &str = "org.freedesktop.login1.Manager";

/// How long to wait for the jobs: a little less than the usual delay.
const CANCEL_LIMIT: Duration = Duration::from_millis(4500);
/// The longest wait for an answer of logind, in milliseconds.
const ANSWER_LIMIT: i32 = 5000;

/// The lock, given back when dropped, and the signal it is for.
struct Lock {
    _lock: OwnedFd,
    _signal: gio::SignalSubscription,
}

thread_local! {
    static HELD: RefCell<Option<Lock>> = const { RefCell::new(None) };
    /// Whether the lock is wanted: an answer that comes later is dropped.
    static WANTED: Cell<bool> = const { Cell::new(false) };
    static ASKING: Cell<bool> = const { Cell::new(false) };
}

/// Takes the lock while `jobs` run, and gives it back without them.
pub(super) fn follow(jobs: bool) {
    WANTED.set(jobs);
    if !jobs {
        HELD.take();
        return;
    }
    if ASKING.get() || HELD.with_borrow(Option::is_some) {
        return;
    }
    ASKING.set(true);
    glib::spawn_future_local(async {
        let lock = take().await;
        ASKING.set(false);
        if WANTED.get() {
            HELD.set(lock);
        }
    });
}

async fn take() -> Option<Lock> {
    let bus = system_bus().await.ok()?;
    // Before the lock, so that no shutdown is missed in between.
    let signal = bus.subscribe_to_signal(
        Some(NAME),
        Some(INTERFACE),
        Some("PrepareForShutdown"),
        Some(PATH),
        None,
        gio::DBusSignalFlags::NONE,
        |signal| {
            // False: a shutdown was called off.
            if signal.parameters.get::<(bool,)>() == Some((true,)) {
                prepare();
            }
        },
    );
    // Translators: why lcmd delays a shutdown for a moment, as "systemd-inhibit --list" shows it.
    let why = gettext("File operations are running");
    let (answer, files) = bus
        .call_with_unix_fd_list_future(
            Some(NAME),
            PATH,
            INTERFACE,
            "Inhibit",
            Some(&("shutdown", "lcmd", why, "delay").to_variant()),
            Some(glib::VariantTy::new("(h)").ok()?),
            gio::DBusCallFlags::NO_AUTO_START,
            ANSWER_LIMIT,
            None::<&gio::UnixFDList>,
        )
        .await
        .ok()?;
    let glib::variant::Handle(index) = answer.try_child_value(0)?.get()?;
    Some(Lock {
        _lock: files?.get(index).ok()?,
        _signal: signal,
    })
}

/// The computer is about to go down: the jobs are cancelled as at the end of
/// the session, then the lock is given back. The main loop does not run
/// meanwhile: nothing may start anew.
fn prepare() {
    if let Some(window) = session_windows::open_windows().first() {
        window.operations().cancel_and_wait(CANCEL_LIMIT);
    }
    WANTED.set(false);
    // Not here: this runs inside the subscription that is dropped with it.
    glib::idle_add_local_once(|| {
        if !WANTED.get() {
            HELD.take();
        }
    });
}

async fn system_bus() -> Result<gio::DBusConnection, glib::Error> {
    #[cfg(test)]
    if let Some(address) = TEST_BUS.with_borrow(Clone::clone) {
        return gio::DBusConnection::for_address_future(
            &address,
            gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
                | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
            None,
        )
        .await;
    }
    let bus = gio::bus_get_future(gio::BusType::System).await?;
    // Else lcmd would end with the bus.
    bus.set_exit_on_close(false);
    Ok(bus)
}

#[cfg(test)]
thread_local! {
    /// The bus of a stand-in for logind.
    pub(super) static TEST_BUS: RefCell<Option<String>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn held() -> bool {
    HELD.with_borrow(Option::is_some)
}
