//! Administrator rights ("Open as administrator", `open-as-administrator`).
//!
//! Two backends, chosen once ([`backend`]):
//!
//! * [`Backend::Helper`] (the normal one on Linux): an app-wide *administrator
//!   mode*. [`enter`] starts `lcmd-helper` through `pkexec` (polkit asks for
//!   authentication; lcmd never sees a password and the GTK process never runs
//!   as root), installs it in the window's registry so that every local path of
//!   both panels, all tabs and all jobs go through it, and reloads the panels.
//!   An `AdwBanner` says so and leaves the mode ([`leave_mode`]); the mode is
//!   never saved in the session. A helper that dies is noticed by a timer
//!   ([`watch`]): the window goes back to normal rights with a toast.
//! * [`Backend::GvfsAdmin`] (Flatpak has no `pkexec` on the host, the `AppImage`'s
//!   FUSE mount is unreadable for root, or the helper binary is missing): a local
//!   folder, archive or disk image that cannot be read is opened again through
//!   the `GVfs` admin backend (`admin:///<path>`, see `lcmd_gio::admin`), per
//!   location, with a key badge above the panel; mounting asks for
//!   authentication through polkit, as GNOME Files does.
//! * [`Backend::None`]: nothing is offered (no helper and no `GVfs` admin backend;
//!   Windows, where the error page says to run lcmd as administrator; lcmd
//!   running as root or elevated on Windows, where the banner is permanent).
//!
//! Offered on the error page of a local location that could not be read for
//! lack of permission, in the notice about a file that cannot be read, in the
//! context menu of folders and archives, and as a command (palette, shortcut).

#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;

use gtk::prelude::*;
use lcmd_core::elevate::helper::{HelperError, HelperVfs, find_helper, spawn_helper};
use lcmd_core::elevate::{can_elevate, is_elevated, running_as_administrator};
use lcmd_core::i18n::Fill;
use lcmd_core::{Entry, LoadState, Location, Msg, PlatformServices, Side};

use crate::i18n::gettext;
use crate::window::LcmdWindow;
use crate::window::file_facts::{FileFacts, Look};

/// What the error page of a location offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Offer {
    /// Nothing about administrator rights.
    Nothing,
    /// The "Open as administrator" button.
    Button,
    /// A sentence saying to run lcmd as administrator (Windows).
    RunAsAdministrator,
}

/// How administrator rights are obtained in this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    /// The elevation helper through `pkexec`: an app-wide mode.
    Helper,
    /// The `GVfs` admin backend: `admin:///` locations, per location.
    GvfsAdmin,
    /// Nothing to offer.
    None,
}

thread_local! {
    /// The backend, once detected.
    static BACKEND: Cell<Option<Backend>> = const { Cell::new(None) };
    /// Whether a helper is being started (the user is authenticating).
    static ENTERING: Cell<bool> = const { Cell::new(false) };
    /// Tests: the program and arguments that start the helper instead of
    /// `pkexec` (as the normal user: polkit cannot authenticate here).
    #[cfg(test)]
    static TEST_LAUNCHER: std::cell::RefCell<Option<(PathBuf, Vec<String>)>> = const { std::cell::RefCell::new(None) };
    /// Tests: the result of mounting the admin backend instead of mounting it
    /// (`Err` is the message), and how many times it was asked for.
    #[cfg(test)]
    static TEST_MOUNT: std::cell::RefCell<Option<Result<(), String>>> = const { std::cell::RefCell::new(None) };
    #[cfg(test)]
    static TEST_MOUNTS: Cell<usize> = const { Cell::new(0) };
    /// Tests: the texts of the notices about files that cannot be read.
    #[cfg(test)]
    static TEST_NOTICES: std::cell::RefCell<Vec<(String, Option<String>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The backend of this process, detected once: the helper where `pkexec` and
/// the helper program exist outside a sandbox (not Flatpak, not the `AppImage`:
/// root could not read its FUSE mount, nor Windows), else the `GVfs` admin
/// backend where GIO has it, else nothing. Nothing at all when lcmd runs as
/// administrator already.
pub(crate) fn backend() -> Backend {
    BACKEND.with(|backend| {
        backend.get().unwrap_or_else(|| {
            let found = detect();
            backend.set(Some(found));
            found
        })
    })
}

fn detect() -> Backend {
    let capabilities = lcmd_gio::GioPlatform.capabilities();
    choose(Facts {
        administrator: running_as_administrator(),
        windows: cfg!(windows),
        sandboxed: capabilities.flatpak_sandbox,
        appimage: capabilities.appimage,
        // The tests choose the backend themselves (see `set_backend_for_test`).
        helper_installed: !cfg!(test) && helper_programs().is_some(),
        gvfs_admin: lcmd_gio::admin::available(),
    })
}

/// What decides the backend.
#[derive(Clone, Copy, Debug)]
#[allow(clippy::struct_excessive_bools)]
struct Facts {
    /// lcmd runs as root already.
    administrator: bool,
    windows: bool,
    /// Flatpak: the host's `pkexec` and helper are out of reach.
    sandboxed: bool,
    /// `AppImage`: root cannot read the user's FUSE mount.
    appimage: bool,
    /// `pkexec` and the helper program exist.
    helper_installed: bool,
    /// The `GVfs` admin backend can be mounted.
    gvfs_admin: bool,
}

fn choose(facts: Facts) -> Backend {
    if facts.administrator || facts.windows {
        Backend::None
    } else if facts.helper_installed && !facts.sandboxed && !facts.appimage {
        Backend::Helper
    } else if facts.gvfs_admin {
        Backend::GvfsAdmin
    } else {
        Backend::None
    }
}

/// `pkexec` and the helper program, where both exist.
fn helper_programs() -> Option<(PathBuf, PathBuf)> {
    let pkexec = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join("pkexec"))
        .find(|candidate| candidate.is_file())?;
    let helper = find_helper(&std::env::current_exe().ok()?)?;
    Some((pkexec, helper))
}

/// Whether administrator rights can be obtained in this process (asked once:
/// GIO's URI schemes and the installed programs do not change while lcmd runs).
pub(crate) fn available() -> bool {
    backend() != Backend::None
}

/// Tests: forces the backend.
#[cfg(test)]
pub(crate) fn set_backend_for_test(backend: Backend) {
    BACKEND.with(|cell| cell.set(Some(backend)));
}

/// Tests: starts the helper with `program` and `args` instead of `pkexec`.
#[cfg(test)]
pub(crate) fn set_launcher_for_test(program: PathBuf, args: Vec<String>) {
    TEST_LAUNCHER.with_borrow_mut(|launcher| *launcher = Some((program, args)));
}

/// Tests: makes the `GVfs` admin backend the available one, or nothing (as if
/// GIO did or did not list the scheme).
#[cfg(test)]
pub(crate) fn set_available_for_test(available: bool) {
    set_backend_for_test(if available {
        Backend::GvfsAdmin
    } else {
        Backend::None
    });
}

/// Tests: mounting the admin backend returns `result` instead of asking.
#[cfg(test)]
pub(crate) fn set_mount_result_for_test(result: Result<(), String>) {
    TEST_MOUNT.with_borrow_mut(|mount| *mount = Some(result));
}

/// Tests: how many times the admin backend was mounted.
#[cfg(test)]
pub(crate) fn mounts_for_test() -> usize {
    TEST_MOUNTS.get()
}

/// Tests: the notices about files that cannot be read (text, button label).
#[cfg(test)]
pub(crate) fn notices_for_test() -> Vec<(String, Option<String>)> {
    TEST_NOTICES.with_borrow(Clone::clone)
}

/// What the error page of `location` offers, when it could (`denied`) not be
/// read for lack of permission; `elevated`: the window works with
/// administrator rights already, or lcmd itself runs as administrator (nothing
/// more to offer then).
pub(crate) fn offer(location: &Location, denied: bool, elevated: bool) -> Offer {
    if !denied || !can_elevate(location) || elevated || running_as_administrator() {
        Offer::Nothing
    } else if cfg!(windows) {
        Offer::RunAsAdministrator
    } else if available() {
        Offer::Button
    } else {
        Offer::Nothing
    }
}

/// What "Open as administrator" opens in a panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    /// The local location to open again as administrator.
    pub location: Location,
    /// The entry to put the cursor on there (its local location).
    pub select: Option<Location>,
}

/// What "Open as administrator" opens in the panel on `side`: the location of
/// its "Permission denied" page; else the folder, archive or disk image under
/// the cursor; else the panel's folder, with the cursor on the same entry.
/// `None` when nothing there is local or the backend is not available.
///
/// Reads no file: an item under the cursor counts as its name and the listing
/// say ([`open_active`] looks at it).
pub(crate) fn target(window: &LcmdWindow, side: Side) -> Option<Target> {
    target_with(window, side, |entry| Look::new(window, entry).guess())
}

/// [`target`] with what `facts` tells about the item under the cursor.
fn target_with(
    window: &LcmdWindow,
    side: Side,
    facts: impl FnOnce(&Entry) -> FileFacts,
) -> Option<Target> {
    if !can_enter(window) {
        return None;
    }
    let state = window.state_snapshot();
    let tab = state.panel(side).active_tab();
    if matches!(tab.load, LoadState::Failed { denied: true, .. }) {
        return can_elevate(&tab.location).then(|| Target {
            location: tab.location.clone(),
            select: None,
        });
    }
    let entry = window.panel(side).selected_entry();
    if let Some(entry) = entry.as_ref().filter(|entry| can_elevate(&entry.location)) {
        let facts = facts(entry);
        if facts.is_dir {
            return Some(Target {
                location: entry.location.clone(),
                select: None,
            });
        }
        if facts.browses {
            return Some(Target {
                location: archive_root(&entry.location),
                select: None,
            });
        }
    }
    can_elevate(&tab.location).then(|| Target {
        location: tab.location.clone(),
        select: entry.map(|entry| entry.location.clone()),
    })
}

fn archive_root(container: &Location) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: lcmd_core::location::ArchivePath(std::path::PathBuf::new()),
    }
}

/// The `open-as-administrator` command: opens [`target`] of the active panel.
pub(crate) fn open_active(window: &LcmdWindow) {
    let side = window.active();
    let local = window
        .panel(side)
        .selected_entry()
        .filter(|entry| matches!(entry.location, Location::Local(_)));
    let Some(entry) = local.filter(|_| can_enter(window)) else {
        if let Some(target) = target(window, side) {
            open(window, side, &target);
        }
        return;
    };
    let folder = window.location(side);
    let title = crate::launch::run_program::opening_title(&entry);
    let look = Look::new(window, &entry);
    crate::launch::slow_lookup::after_lookup(
        window,
        Some(format!("administrator {}", entry.location)),
        &title,
        move || look.read(),
        move |window, facts| {
            if window.active() != side || window.location(side) != folder {
                return;
            }
            if let Some(target) = target_with(window, side, |_| facts) {
                open(window, side, &target);
            }
        },
    );
}

/// Opens `target` as administrator in the panel on `side`. With the helper:
/// enters administrator mode (both panels reload), then shows `target` in the
/// panel when it is not there already. With the `GVfs` admin backend: mounts the admin
/// backend (the system asks for authentication), then navigates there. When
/// mounting fails or is cancelled, the panel shows the location with the
/// reason on its error page (Left goes back, Retry asks again).
pub(crate) fn open(window: &LcmdWindow, side: Side, target: &Target) {
    if backend() == Backend::Helper {
        open_with_helper(window, side, target);
        return;
    }
    let Some(location) = lcmd_gio::admin::elevated(&target.location) else {
        return;
    };
    let select = target.select.as_ref().and_then(lcmd_gio::admin::elevated);
    let weak = window.downgrade();
    mount(window, move |result| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        window.dispatch(Msg::SwitchActiveTo(side));
        window.dispatch(Msg::Navigate(location));
        match result {
            Ok(()) => {
                if let Some(select) = select {
                    window.select_location_when_loaded(side, select);
                }
            }
            Err(message) => fail_listing(&window, side, message),
        }
    });
}

/// The `leave-administrator` command: leaves administrator mode, or with the
/// `GVfs` backend the active panel goes back to normal rights.
pub(crate) fn leave_active(window: &LcmdWindow) {
    leave(window, window.active());
}

/// Whether there is something to leave: administrator mode, or the panel on
/// `side` shows a location opened as administrator.
pub(crate) fn can_leave(window: &LcmdWindow, side: Side) -> bool {
    window.registry().is_elevated() || is_elevated(&window.location(side))
}

/// The location `location` has with normal rights (see
/// [`lcmd_core::elevate::unelevated`]).
pub(crate) fn unelevated(location: &Location) -> Option<Location> {
    lcmd_gio::admin::unelevated(location)
}

/// Opens the panel on `side` again with normal rights at the same path, with
/// the cursor on the same entry when it exists there. A place that cannot be
/// read shows the "Permission denied" page, which offers administrator rights
/// again.
pub(crate) fn leave(window: &LcmdWindow, side: Side) {
    if window.registry().is_elevated() {
        leave_mode(window);
        return;
    }
    let location = window.location(side);
    let Some(plain) = unelevated(&location) else {
        return;
    };
    let cursor = window
        .panel(side)
        .selected_entry()
        .and_then(|entry| unelevated(&entry.location));
    window.dispatch(Msg::SwitchActiveTo(side));
    window.dispatch(Msg::Navigate(plain));
    if let Some(cursor) = cursor {
        window.select_location_when_loaded(side, cursor);
    }
}

/// Whether "Open as administrator" has anything to do in `window`: a backend
/// exists and, with the helper, the window does not work with administrator
/// rights already.
pub(crate) fn can_enter(window: &LcmdWindow) -> bool {
    match backend() {
        Backend::Helper => !window.registry().is_elevated(),
        Backend::GvfsAdmin => true,
        Backend::None => false,
    }
}

/// Wires the banner of `window` (its button leaves administrator mode) and
/// shows it at once when lcmd runs as administrator.
pub(crate) fn init(window: &LcmdWindow) {
    let weak = window.downgrade();
    window.elevation_banner().connect_button_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            leave_mode(&window);
        }
    });
    sync_banner(window);
}

/// Shows or hides the banner for the state of `window`: administrator mode, or
/// lcmd started as administrator (permanent, without a button to leave).
pub(crate) fn sync_banner(window: &LcmdWindow) {
    let banner = window.elevation_banner();
    if running_as_administrator() {
        banner.set_title(&gettext("lcmd is running with administrator rights"));
        banner.set_button_label(None);
        banner.set_revealed(true);
    } else {
        banner.set_title(&gettext("This window works with administrator rights"));
        banner.set_button_label(Some(&gettext("Leave administrator mode")));
        banner.set_revealed(window.registry().is_elevated());
    }
}

/// What starts the helper: `pkexec` and the helper program.
fn launcher() -> Option<(PathBuf, Vec<String>)> {
    #[cfg(test)]
    if let Some(launcher) = TEST_LAUNCHER.with_borrow(Clone::clone) {
        return Some(launcher);
    }
    let (pkexec, helper) = helper_programs()?;
    Some((pkexec, vec![helper.to_string_lossy().into_owned()]))
}

/// Enters administrator mode and calls `done` once the helper runs and both
/// panels reload (at once when the window is elevated already). The system
/// asks for authentication; when that is cancelled or fails, or the helper
/// cannot start, a toast says why and nothing changes.
pub(crate) fn enter(window: &LcmdWindow, done: impl FnOnce(&LcmdWindow) + 'static) {
    if window.registry().is_elevated() {
        done(window);
        return;
    }
    if backend() != Backend::Helper || ENTERING.replace(true) {
        return;
    }
    let Some((program, args)) = launcher() else {
        ENTERING.set(false);
        report(
            window,
            &HelperError::Start(gettext("the helper program was not found")),
        );
        return;
    };
    let weak = window.downgrade();
    glib::spawn_future_local(async move {
        // Blocks while the user authenticates.
        let result = gio::spawn_blocking(move || spawn_helper(&program, &args)).await;
        ENTERING.set(false);
        let Some(window) = weak.upgrade() else {
            // The connection is dropped here: the helper ends.
            return;
        };
        match result {
            Ok(Ok(connection)) => {
                let helper = Arc::new(HelperVfs::new(Arc::new(connection)));
                let file_ops = window.config_snapshot().file_ops;
                helper.set_native_copy(file_ops.native_copy);
                helper.set_copy_owner(file_ops.admin_copy_owner);
                window.registry().elevate(Arc::clone(&helper));
                mode_changed(&window);
                watch(&window, &helper);
                done(&window);
            }
            Ok(Err(error)) => report(&window, &error),
            Err(_) => report(
                &window,
                &HelperError::Start(gettext("the helper could not be started")),
            ),
        }
    });
}

/// Leaves administrator mode: local paths use the user's own rights again, the
/// panels reload and the helper ends (its connection is dropped; running jobs
/// finish first).
pub(crate) fn leave_mode(window: &LcmdWindow) {
    if window.registry().unelevate().is_some() {
        mode_changed(window);
    }
}

/// The window changed between normal rights and administrator mode.
fn mode_changed(window: &LcmdWindow) {
    sync_banner(window);
    window.refresh_all_tabs();
    window.refresh_panel_actions();
}

/// A toast about why administrator mode did not start.
fn report(window: &LcmdWindow, error: &HelperError) {
    // Translators: {reason} says why, such as "Authentication was cancelled".
    let text = gettext("Could not switch to administrator mode: {reason}")
        .fill(&[("reason", &error.to_string())]);
    window.notify(
        crate::window::notice::Notice::new(text)
            .high()
            .replacing("administrator-mode"),
    );
}

/// Notices when `helper` dies (killed, crashed): the window goes back to normal
/// rights with a toast and reloads the panels. The connection's reader thread
/// knows when the helper's output ends and says so through
/// [`lcmd_core::elevate::helper::HelperConnection::on_closed`]; the message is
/// forwarded to the main loop, so nothing runs while the helper is fine.
fn watch(window: &LcmdWindow, helper: &Arc<HelperVfs>) {
    let weak: glib::SendWeakRef<LcmdWindow> = window.downgrade().into();
    let helper_ref = Arc::downgrade(helper);
    helper.connection().on_closed(move || {
        // From the reader thread to the main loop.
        glib::MainContext::default().invoke(move || {
            let (Some(window), Some(helper)) = (weak.upgrade(), helper_ref.upgrade()) else {
                return;
            };
            helper_stopped(&window, &helper);
        });
    });
}

/// The helper's output ended: leaves the mode unless it was left (or left and
/// entered again, with another helper) already.
fn helper_stopped(window: &LcmdWindow, helper: &Arc<HelperVfs>) {
    let registry = window.registry();
    if registry
        .elevation()
        .is_none_or(|current| !Arc::ptr_eq(&current, helper))
    {
        return;
    }
    if registry.drop_dead_elevation() {
        mode_changed(window);
        window.notify(
            crate::window::notice::Notice::new(gettext(
                "The administrator helper stopped. This window works with normal rights again",
            ))
            .high()
            .replacing("administrator-mode"),
        );
    }
}

/// `open` with the helper: enters the mode, then shows the target.
fn open_with_helper(window: &LcmdWindow, side: Side, target: &Target) {
    let target = target.clone();
    enter(window, move |window| {
        window.dispatch(Msg::SwitchActiveTo(side));
        if window.location(side) != target.location {
            window.dispatch(Msg::Navigate(target.location));
        }
        if let Some(select) = target.select {
            window.select_location_when_loaded(side, select);
        }
    });
}

/// Shows `message` as the failure of the listing the panel on `side` just
/// started (the listing itself would only say "not mounted").
fn fail_listing(window: &LcmdWindow, side: Side, message: String) {
    let state = window.state_snapshot();
    let tab = state.panel(side).active_tab();
    if let LoadState::Loading { r#gen } = tab.load {
        window.dispatch(Msg::ListingFailed {
            side,
            tab_id: tab.id,
            r#gen,
            message,
            diagnosis: None,
            denied: false,
            unconnected: false,
        });
    }
}

/// The Retry button of a panel that shows a location opened as administrator:
/// mounts the admin backend again (asking again after a cancelled or failed
/// authentication, or after the backend went away), then lists the location
/// again. `false` without doing anything for other locations.
pub(crate) fn retry(window: &LcmdWindow, side: Side) -> bool {
    if backend() != Backend::GvfsAdmin || !is_elevated(&window.location(side)) || !available() {
        return false;
    }
    let weak = window.downgrade();
    mount(window, move |result| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        window.dispatch(Msg::SwitchActiveTo(side));
        window.dispatch(Msg::Refresh);
        if let Err(message) = result {
            fail_listing(&window, side, message);
        }
    });
    true
}

/// Mounts the `GVfs` admin backend (polkit asks for authentication; nothing
/// when it is mounted already) and calls `done` with the result (`Err`: the
/// message from `GVfs`).
fn mount(window: &LcmdWindow, done: impl FnOnce(Result<(), String>) + 'static) {
    #[cfg(test)]
    {
        TEST_MOUNTS.set(TEST_MOUNTS.get() + 1);
        if let Some(result) = TEST_MOUNT.with_borrow(Clone::clone) {
            gtk::glib::idle_add_local_once(move || done(result));
            return;
        }
    }
    let root = lcmd_gio::file_for_uri(&format!("{}:///", lcmd_core::elevate::ADMIN_SCHEME));
    let operation = gtk::MountOperation::new(Some(window));
    root.mount_enclosing_volume(
        gtk::gio::MountMountFlags::NONE,
        Some(&operation),
        None::<&gtk::gio::Cancellable>,
        move |result| match result {
            Ok(()) => done(Ok(())),
            Err(error) if error.matches(gtk::gio::IOErrorEnum::AlreadyMounted) => done(Ok(())),
            Err(error) => done(Err(error.message().to_owned())),
        },
    );
}

/// For Enter on a local file that cannot be read: says so in a notice that
/// names the file (with "Open as administrator", which opens its folder that
/// way with the cursor on it) and returns `true`. `false` for anything else,
/// which opens as usual.
pub(crate) fn refuse_unreadable(window: &LcmdWindow, entry: &Entry) -> bool {
    let Location::Local(path) = &entry.location else {
        return false;
    };
    // Only regular files: opening one never blocks (a FIFO would). A program
    // that may be run but not read runs as before.
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    let runnable = std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runnable = false;
    if !metadata.is_file() || runnable {
        return false;
    }
    match std::fs::File::open(path) {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {}
        _ => return false,
    }
    // Translators: {name} is a file name.
    let text = gettext("Cannot open “{name}”: permission denied")
        .fill(&[("name", &entry.name.to_string_lossy())]);
    let side = window.active();
    let parent = lcmd_core::parent_location(&entry.location);
    let target = parent.filter(|_| available()).map(|location| Target {
        location,
        select: Some(entry.location.clone()),
    });
    let label = target.as_ref().map(|_| gettext("Open as administrator"));
    #[cfg(test)]
    TEST_NOTICES.with_borrow_mut(|notices| notices.push((text.clone(), label.clone())));
    let mut notice = crate::window::notice::Notice::new(text).replacing("unreadable-file");
    if let (Some(target), Some(label)) = (target, label) {
        notice = notice.action(label, move |window| open(window, side, &target));
    }
    window.notify(notice);
    true
}

/// The badge of the path bar: shown while the panel's location is opened as
/// administrator. A flat button (the key icon) that returns the panel to
/// normal rights; `on_click` does that for its panel.
pub(crate) fn badge(on_click: impl Fn() + 'static) -> gtk::Button {
    let button = gtk::Button::from_icon_name("dialog-password-symbolic");
    button.add_css_class("flat");
    button.add_css_class("warning");
    button.add_css_class("elevated-badge");
    button.set_valign(gtk::Align::Center);
    button.set_visible(false);
    button.set_tooltip_text(Some(&gettext(
        "Opened as administrator. Click to return to normal rights",
    )));
    button.update_property(&[gtk::accessible::Property::Label(&gettext(
        "Opened as administrator: return to normal rights",
    ))]);
    button.connect_clicked(move |_| on_click());
    button
}

/// Shows `badge` when `location` is opened as administrator.
pub(crate) fn update_badge(badge: &gtk::Button, location: &Location) {
    badge.set_visible(is_elevated(location));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            administrator: false,
            windows: false,
            sandboxed: false,
            appimage: false,
            helper_installed: true,
            gvfs_admin: true,
        }
    }

    #[test]
    fn the_helper_is_the_backend_wherever_it_can_run() {
        assert_eq!(choose(facts()), Backend::Helper);
        let without_gvfs = Facts {
            gvfs_admin: false,
            ..facts()
        };
        assert_eq!(choose(without_gvfs), Backend::Helper);
    }

    #[test]
    fn where_the_helper_cannot_run_the_gvfs_backend_stays() {
        for fallback in [
            Facts {
                sandboxed: true,
                ..facts()
            },
            Facts {
                appimage: true,
                ..facts()
            },
            Facts {
                helper_installed: false,
                ..facts()
            },
        ] {
            assert_eq!(choose(fallback), Backend::GvfsAdmin, "{fallback:?}");
            let nothing = Facts {
                gvfs_admin: false,
                ..fallback
            };
            assert_eq!(choose(nothing), Backend::None, "{nothing:?}");
        }
    }

    #[test]
    fn nothing_is_offered_on_windows_or_to_an_administrator() {
        for facts in [
            Facts {
                windows: true,
                ..facts()
            },
            Facts {
                administrator: true,
                ..facts()
            },
        ] {
            assert_eq!(choose(facts), Backend::None, "{facts:?}");
        }
    }
}
