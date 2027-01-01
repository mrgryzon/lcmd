//! Reads that take long (watching them for progress, saying that they wait and
//! giving them up) and folders that disappear while they are shown.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gtk::prelude::*;
use lcmd_core::platform::folder_watch;
use lcmd_core::{CancelToken, Location, Msg, Side, Stall, VfsRegistry};
use libadwaita::prelude::*;

use super::LcmdWindow;
use crate::i18n::{Fill, gettext, ngettext};

/// How often a running read is looked at.
const POLL: Duration = Duration::from_millis(250);

/// How long a folder seen missing has to come back (`git checkout` and the
/// like delete a folder and make it again).
const SECOND_LOOK: Duration = Duration::from_millis(500);

#[cfg(test)]
thread_local! {
    /// How much faster than the clock a read is quiet, so that tests need not
    /// wait for a minute.
    pub(crate) static QUIET_SPEED: Cell<u32> = const { Cell::new(1) };
}

fn quiet_since(last: Instant) -> Duration {
    #[cfg(test)]
    return last.elapsed() * QUIET_SPEED.get();
    #[cfg(not(test))]
    last.elapsed()
}

/// What tells a folder apart from another one made under its name later.
pub(super) type Identity = (Option<SystemTime>, u64, u64);

pub(super) fn identity(path: &std::path::Path) -> Option<Identity> {
    let metadata = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let (device, inode) = {
        use std::os::unix::fs::MetadataExt as _;
        (metadata.dev(), metadata.ino())
    };
    #[cfg(not(unix))]
    let (device, inode) = (0, 0);
    Some((metadata.created().ok(), device, inode))
}

/// Whether the backend of `location` gives up a silent server by itself.
fn has_own_limit(location: &Location) -> bool {
    matches!(location, Location::Remote { uri }
        if lcmd_core::network::is_cloud_uri(uri)
            || lcmd_core::vfs::plugin::is_plugin_uri(uri)
            || crate::network::builtin::handles(uri))
}

/// The server of a remote address, without user and port.
pub(crate) fn host(location: &Location) -> Option<&str> {
    let Location::Remote { uri } = location else {
        return None;
    };
    let (_, rest) = uri.split_once("://")?;
    let authority = rest.split('/').next()?;
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host.strip_prefix('[') {
        Some(address) => address.split(']').next()?,
        None => host.split(':').next()?,
    };
    (!host.is_empty()).then_some(host)
}

/// What a panel calls the place it reads: the folder's name, and the server.
pub(crate) fn place_name(location: &Location) -> String {
    let name = lcmd_core::location_name(location)
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty());
    match (name, host(location)) {
        (Some(name), Some(host)) if name != host => {
            // Translators: {folder} is a folder name, {host} a server name.
            gettext("{folder} on {host}").fill(&[("folder", &name), ("host", &host)])
        }
        (Some(name), _) => name,
        (None, Some(host)) => host.to_owned(),
        (None, None) => crate::network::ssh_alias::shown_location(location),
    }
}

/// The line that says a read is still waiting.
pub(crate) fn waiting_text(location: &Location) -> String {
    let name = host(location).map_or_else(|| place_name(location), str::to_owned);
    // Translators: {name} is a server or folder name.
    gettext("Still waiting for {name}…").fill(&[("name", &name)])
}

/// Whether a question (a password, a certificate, a host key, …) may be open:
/// waiting for the answer is not the server's silence.
fn question_open() -> bool {
    let toplevels = gtk::Window::toplevels();
    (0..toplevels.n_items())
        .filter_map(|index| toplevels.item(index).and_downcast::<gtk::Window>())
        .filter(WidgetExt::is_visible)
        .any(|window| {
            window.is_modal()
                || window
                    .downcast_ref::<libadwaita::ApplicationWindow>()
                    .is_some_and(|window| window.visible_dialog().is_some())
                || window
                    .downcast_ref::<libadwaita::Window>()
                    .is_some_and(|window| window.visible_dialog().is_some())
        })
}

/// What a look at a folder that should be there found.
fn look_again(registry: &VfsRegistry, location: &Location, seen_gone: bool) -> Option<Found> {
    let gone = |location: &Location| match registry.resolve(location).stat(location) {
        Ok(entry) => {
            matches!(location, Location::Local(_)) && !entry.is_dir() && !path_is_dir(location)
        }
        Err(error) => error.is_not_found(),
    };
    if !gone(location) {
        return seen_gone.then_some(Found::Back);
    }
    let mut parent = lcmd_core::parent_location(location)?;
    loop {
        // Anything but "not there" (no permission, say) is a folder that exists
        // as far as can be told; a server that no longer answers is not.
        match registry.resolve(&parent).stat(&parent) {
            Err(error) if error.is_not_found() => {
                parent = lcmd_core::parent_location(&parent)?;
            }
            Err(error) if !error.is_permission_denied() => return None,
            _ => return Some(Found::Gone(parent)),
        }
    }
}

fn path_is_dir(location: &Location) -> bool {
    matches!(location, Location::Local(path) if path.is_dir())
}

enum Found {
    Back,
    Gone(Location),
}

/// Starts watching the local folder `path` on the calling (worker) thread, so
/// that a hung mount does not hold the window, and hands the watcher over.
pub(super) fn watch_local(
    window: glib::SendWeakRef<LcmdWindow>,
    sender: crate::window::msg_channel::MsgSender,
    path: &std::path::Path,
    side: Side,
    tab_id: u64,
    r#gen: u64,
) {
    let folder = identity(path);
    let failed = watch_failed(window.clone(), path, side, tab_id, r#gen);
    // A polling watcher goes on after an error.
    let poll = || {
        super::start_watcher::<notify::PollWatcher>(
            path,
            sender.clone(),
            side,
            tab_id,
            r#gen,
            std::sync::Arc::new(|| {}),
        )
    };
    let watcher = if super::needs_polling(path) {
        poll()
    } else {
        super::start_watcher::<notify::RecommendedWatcher>(
            path,
            sender.clone(),
            side,
            tab_id,
            r#gen,
            failed.clone(),
        )
        .or_else(|_| poll())
    };
    let watcher = match watcher {
        Ok(watcher) => watcher,
        Err(error) => {
            eprintln!("Could not start file watcher: {error}");
            return;
        }
    };
    // What the folder's own watcher does not report.
    let beside = watch_beside(path, sender.clone(), side, tab_id, r#gen, failed);
    let restore = {
        let (window, path) = (window.clone(), path.to_path_buf());
        move || {
            let (window, sender, path) = (window.clone(), sender.clone(), path.clone());
            std::thread::spawn(move || {
                watch_local_again(window, &sender, &path, side, tab_id, r#gen);
            });
        }
    };
    let watcher = releasable(path, Box::new((watcher, beside)), restore);
    glib::idle_add_once(move || {
        let Some(window) = window.upgrade() else {
            return;
        };
        // Not for a listing the tab has left meanwhile.
        let current = window.with_state(|state| {
            state
                .panel(side)
                .tabs
                .iter()
                .any(|tab| tab.id == tab_id && tab.listing.generation == r#gen)
        });
        if current {
            window.controller().watchers.borrow_mut().insert(
                (side, tab_id),
                Box::new(LocalWatch {
                    _watcher: watcher,
                    folder,
                }),
            );
        }
    });
}

/// [`watch_local`] for a listing that was not watched for a while: what changed
/// in the meantime, also the folder being gone, is then looked for.
pub(super) fn watch_local_again(
    window: glib::SendWeakRef<LcmdWindow>,
    sender: &crate::window::msg_channel::MsgSender,
    path: &std::path::Path,
    side: Side,
    tab_id: u64,
    r#gen: u64,
) {
    if path.is_dir() {
        watch_local(window, sender.clone(), path, side, tab_id, r#gen);
    }
    let _ = sender.send(Msg::WatchChanged {
        side,
        tab_id,
        r#gen,
        paths: Vec::new(),
        rescan: true,
    });
}

/// What the watchers of a listing call on an error: the first one has the
/// window read the folder and watch it again ([`LcmdWindow::watch_ended`]).
pub(super) fn watch_failed(
    window: glib::SendWeakRef<LcmdWindow>,
    path: &std::path::Path,
    side: Side,
    tab_id: u64,
    r#gen: u64,
) -> super::WatchFailed {
    let path = path.to_path_buf();
    let told = std::sync::atomic::AtomicBool::new(false);
    std::sync::Arc::new(move || {
        if !told.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let (window, path) = (window.clone(), path.clone());
            glib::idle_add_once(move || {
                if let Some(window) = window.upgrade() {
                    window.watch_ended(side, tab_id, r#gen, path);
                }
            });
        }
    })
}

/// On Windows an open watcher holds every folder above the watched one:
/// `watcher` is registered so that a job can close it while it renames or
/// removes one of them ([`lcmd_core::platform::folder_watch`]).
pub(super) fn releasable(
    folder: &std::path::Path,
    watcher: Box<dyn std::any::Any + Send>,
    restore: impl Fn() + Send + Sync + 'static,
) -> Box<dyn std::any::Any + Send> {
    if cfg!(windows) {
        Box::new(lcmd_core::platform::folder_watch::register(
            folder.to_path_buf(),
            watcher,
            restore,
        ))
    } else {
        watcher
    }
}

/// Watches for `path` being renamed or moved away in a way its own watcher does
/// not see ([`lcmd_core::platform::folder_watch`]).
#[cfg_attr(
    not(target_os = "linux"),
    allow(clippy::needless_pass_by_value, clippy::unnecessary_wraps)
)]
fn watch_beside(
    path: &std::path::Path,
    sender: crate::window::msg_channel::MsgSender,
    side: Side,
    tab_id: u64,
    r#gen: u64,
    failed: super::WatchFailed,
) -> Option<Box<dyn std::any::Any + Send>> {
    if cfg!(windows) {
        return super::start_parent_watcher::<notify::RecommendedWatcher>(
            path, sender, side, tab_id, r#gen, failed,
        );
    }
    #[cfg(target_os = "linux")]
    {
        // A network folder may hang; it is polled, which holds nothing.
        if super::needs_polling(path) {
            return None;
        }
        let ancestors = lcmd_core::platform::folder_watch::ancestors(path);
        let watch = super::ancestor_watch::AncestorWatch::new(&ancestors, move || {
            let _ = sender.send(Msg::WatchChanged {
                side,
                tab_id,
                r#gen,
                paths: Vec::new(),
                rescan: false,
            });
        })?;
        Some(Box::new(watch))
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// The watcher of a local folder and which folder it was started on.
pub(super) struct LocalWatch {
    /// The folder's watcher and the one of [`watch_beside`].
    _watcher: Box<dyn std::any::Any + Send>,
    pub(super) folder: Option<Identity>,
}

impl LcmdWindow {
    /// The watch of the listing `r#gen` of `folder` ended with an error: when
    /// the folder answers again, the tab reads it anew, which watches it again.
    /// Until then it is tried at growing intervals, for as long as the tab
    /// shows that listing.
    pub(super) fn watch_ended(&self, side: Side, tab_id: u64, r#gen: u64, folder: PathBuf) {
        let wait = folder_watch::retry_delay(&folder, std::time::Instant::now());
        let weak = self.downgrade();
        glib::timeout_add_local_once(wait, move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            if !window.shows_listing(side, tab_id, r#gen) {
                return;
            }
            let weak: glib::SendWeakRef<LcmdWindow> = window.downgrade().into();
            // A share that is away can take long to say so.
            std::thread::spawn(move || {
                let there = folder.is_dir();
                glib::idle_add_once(move || {
                    let Some(window) = weak.upgrade() else {
                        return;
                    };
                    if !window.shows_listing(side, tab_id, r#gen) {
                        return;
                    }
                    if there {
                        window.dispatch(Msg::RefreshTab { side, tab_id });
                    } else {
                        window.watch_ended(side, tab_id, r#gen, folder);
                    }
                });
            });
        });
    }

    fn shows_listing(&self, side: Side, tab_id: u64, r#gen: u64) -> bool {
        self.with_state(|state| {
            state
                .panel(side)
                .tabs
                .iter()
                .any(|tab| tab.id == tab_id && tab.listing.generation == r#gen)
        })
    }

    /// Watches the progress of the read of `location`: says when it waits, and
    /// gives it up when nothing comes.
    pub(super) fn watch_progress(
        &self,
        side: Side,
        tab_id: u64,
        r#gen: u64,
        location: &Location,
        token: CancelToken,
    ) {
        if !matches!(location, Location::Local(_) | Location::Remote { .. }) {
            return;
        }
        let weak = self.downgrade();
        let location = location.clone();
        let last = Cell::new((Instant::now(), token.activity()));
        glib::timeout_add_local(POLL, move || {
            let Some(window) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let key = (side, tab_id, r#gen);
            if token.is_cancelled() || !window.controller().tokens.borrow().contains_key(&key) {
                return glib::ControlFlow::Break;
            }
            let (since, activity) = last.get();
            if token.activity() != activity || question_open() {
                last.set((Instant::now(), token.activity()));
                return glib::ControlFlow::Continue;
            }
            let shows_rows = window.with_state(|state| {
                state
                    .panel(side)
                    .tabs
                    .iter()
                    .any(|tab| tab.id == tab_id && !tab.listing.entries.is_empty())
            });
            let own_limit = has_own_limit(&location);
            match lcmd_core::stall(&location, quiet_since(since), shows_rows, own_limit) {
                Stall::Fine => {}
                Stall::Waiting => window.dispatch(Msg::ListingWaiting {
                    side,
                    tab_id,
                    r#gen,
                }),
                Stall::GiveUp => {
                    token.cancel();
                    window
                        .controller()
                        .watchers
                        .borrow_mut()
                        .remove(&(side, tab_id));
                    // Translators: {name} is a server or folder name.
                    let message =
                        gettext("No answer from {name} for more than a minute").fill(&[(
                            "name",
                            &host(&location).map_or_else(|| place_name(&location), str::to_owned),
                        )]);
                    window.dispatch(Msg::ListingFailed {
                        side,
                        tab_id,
                        r#gen,
                        message,
                        diagnosis: None,
                        denied: false,
                        unconnected: false,
                    });
                    return glib::ControlFlow::Break;
                }
            }
            glib::ControlFlow::Continue
        });
    }

    /// Cancels the read the active panel waits for, if there is one.
    pub(crate) fn cancel_loading(&self) -> bool {
        let side = self.active();
        let (tab_id, loading) = self.with_active_tab(side, |tab| {
            (
                tab.id,
                matches!(tab.load, lcmd_core::LoadState::Loading { .. }),
            )
        });
        if loading {
            self.dispatch(Msg::CancelLoad { side, tab_id });
            self.focus_active_panel();
        }
        loading
    }

    /// Looks, off the main thread and after a moment, whether the folder of a
    /// tab is still there ([`lcmd_core::Effect::CheckFolder`]).
    pub(super) fn check_folder(
        &self,
        side: Side,
        tab_id: u64,
        location: Location,
        seen_gone: bool,
    ) {
        let registry: Arc<VfsRegistry> = self.registry();
        let sender = self.controller().sender.clone();
        std::thread::spawn(move || {
            std::thread::sleep(SECOND_LOOK);
            let msg = match look_again(&registry, &location, seen_gone) {
                Some(Found::Back) => Msg::FolderBack {
                    side,
                    tab_id,
                    location,
                },
                Some(Found::Gone(parent)) => Msg::FolderGone {
                    side,
                    tab_id,
                    location,
                    parent,
                },
                None => return,
            };
            let _ = sender.send(msg);
        });
    }

    /// After an operation: looks at the folders on show that nothing watches.
    pub(crate) fn check_shown_folders(&self) {
        for side in [Side::Left, Side::Right] {
            let shown = self.with_active_tab(side, |tab| {
                let unwatched = match &tab.location {
                    Location::Archive { .. } => true,
                    Location::Remote { uri } => !super::remote_is_watched(uri),
                    _ => false,
                };
                (unwatched && tab.listed.as_ref() == Some(&tab.location) && !tab.lock.is_locked())
                    .then(|| (tab.id, tab.location.clone()))
            });
            if let Some((tab_id, location)) = shown {
                self.check_folder(side, tab_id, location, false);
            }
        }
    }

    /// Says that the folder a panel showed is gone (the path bar says where
    /// the panel is now).
    pub(super) fn notify_folder_gone(&self, gone: &Location) {
        self.notify_folders_gone(std::slice::from_ref(gone));
    }

    /// Says in one notice that the folders of one or more tabs are gone.
    pub(super) fn notify_folders_gone(&self, gone: &[Location]) {
        let message = match gone {
            // The name alone: a whole path would be cut off in a narrow window.
            // Translators: {folder} is a folder name.
            [one] => gettext("The folder “{folder}” no longer exists")
                .fill(&[("folder", &place_name(one))]),
            many => ngettext(
                "{n} folder no longer exists",
                "{n} folders no longer exist",
                many.len() as u64,
            )
            .fill(&[("n", &many.len())]),
        };
        crate::a11y::announce(self, &message);
        self.notify(crate::window::notice::Notice::new(message).high());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_is_taken_without_user_and_port() {
        let remote = |uri: &str| Location::Remote { uri: uri.into() };
        for (uri, expected) in [
            ("sftp://me@nas.local:2222/home", Some("nas.local")),
            ("ftp://[fe80::1]:21/", Some("fe80::1")),
            ("trash:///", None),
        ] {
            assert_eq!(host(&remote(uri)), expected, "{uri}");
        }
    }
}
