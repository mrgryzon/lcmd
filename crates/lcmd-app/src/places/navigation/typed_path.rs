//! What Enter in the path bar does with the typed or pasted text: a folder is
//! opened, a file is shown in its folder with the cursor on it, in either
//! case also when the path is in quotes.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::address::{Probed, archive_address};
use lcmd_core::platform::quoted::unquoted;
use lcmd_core::vfs::archive::is_archive_file;
use lcmd_core::{EntryKind, Location, Msg, Side, VfsError, VfsRegistry, parent_location};

use super::{CompletionState, Navigation, path_text, resolve_path};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

/// How long Enter waits to learn whether a remote path is a file. A slower
/// server is navigated to as usual, where the panel shows it is loading.
const REMOTE_LOOKUP: Duration = Duration::from_secs(2);

/// How long Enter holds the window for the answer about a local path. A disk
/// answers well within it; a share on a host that is not there takes tens of
/// seconds, which are waited for off the main thread.
pub(crate) const LOCAL_ANSWER: Duration = Duration::from_millis(250);

/// The folder to open for a typed path, and the file in it to go to.
type Found = Option<(Location, Option<Location>)>;

/// What a local path typed in the path bar leads to, or why it cannot be
/// opened.
fn local_target(target: &Location) -> Result<(Location, Option<Location>), String> {
    let Location::Local(path) = target else {
        return Err(nothing_there());
    };
    let Err(error) = std::fs::read_dir(path) else {
        return Ok((target.clone(), None));
    };
    if let Err(error) = std::fs::symlink_metadata(path) {
        return Err(why(&error));
    }
    // A file (or a link that leads nowhere) in a folder that can be
    // listed. A relative path left over here names nothing.
    if path.is_absolute()
        && !path.is_dir()
        && let Some(parent) = path.parent()
    {
        if let Err(error) = std::fs::read_dir(parent) {
            return Err(why(&error));
        }
        return parent_location(target)
            .map(|folder| (folder, Some(target.clone())))
            .ok_or_else(nothing_there);
    }
    Err(why(&error))
}

/// The reason for a typed path that leads nowhere lcmd knows of.
fn nothing_there() -> String {
    gettext("No accessible file or folder at this path")
}

/// The reason for a typed path the system would not open.
fn why(error: &std::io::Error) -> String {
    lcmd_core::plain_error::path_sentence(error).unwrap_or_else(|| {
        // Translators: {error} is the system's reason, such as "Host is down".
        gettext("This path cannot be opened: {error}").fill(&[("error", &error)])
    })
}

/// The reason for a location the registry would not read.
fn why_not(error: &VfsError) -> String {
    lcmd_core::plain_error::sentence(error).unwrap_or_else(|| error.to_string())
}

#[cfg(test)]
thread_local! {
    /// Roots of servers that count as mounted, without `GVfs`.
    pub(super) static TEST_MOUNTED: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };

    /// Those of them whose server has dropped the mount since.
    static TEST_DROPPED: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Makes `root` a server that still counts as mounted but has dropped the
/// mount.
#[cfg(test)]
pub(crate) fn drop_mount_for_test(root: &str) {
    TEST_MOUNTED.with_borrow_mut(|roots| roots.push(root.to_owned()));
    TEST_DROPPED.with_borrow_mut(|roots| roots.push(root.to_owned()));
}

/// Whether the server of `uri` answers that it is not mounted. `GIO` remembers
/// a mount that the server dropped, and [`mounted`] goes on finding it, until
/// an operation on it fails.
pub(crate) async fn dropped(uri: &str) -> bool {
    #[cfg(test)]
    if TEST_MOUNTED.with_borrow(|roots| roots.iter().any(|root| uri.starts_with(root.as_str()))) {
        return TEST_DROPPED
            .with_borrow(|roots| roots.iter().any(|root| uri.starts_with(root.as_str())));
    }
    let file = lcmd_gio::file_for_uri(uri);
    let query = file.query_info_future(
        "standard::type",
        gio::FileQueryInfoFlags::NONE,
        glib::Priority::DEFAULT,
    );
    matches!(
        glib::future_with_timeout(REMOTE_LOOKUP, query).await,
        Ok(Err(error)) if error.matches(gio::IOErrorEnum::NotMounted)
    )
}

/// A local path whose lookup does not end while it is set: a share of a host
/// that does not answer.
#[cfg(test)]
pub(super) static TEST_SILENT: std::sync::Mutex<Option<std::path::PathBuf>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
fn wait_while_silent(target: &Location) {
    loop {
        let silent = TEST_SILENT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match (target, silent) {
            (Location::Local(path), Some(silent)) if *path == silent => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => return,
        }
    }
}

/// What is at `location`, to read an address inside an archive.
fn probe(registry: &VfsRegistry, location: &Location) -> Probed {
    let is_archive = |name: &str, path: Option<&Path>| {
        is_archive_file(name, path) || registry.archives().is_plugin_name(name)
    };
    if let Location::Local(path) = location {
        return match (path.is_file(), path.file_name()) {
            (true, Some(name)) if is_archive(&name.to_string_lossy(), Some(path)) => {
                Probed::Archive
            }
            (true, _) => Probed::File,
            _ => Probed::Missing,
        };
    }
    match registry.resolve(location).stat(location) {
        Ok(entry) if entry.is_dir() => Probed::Folder,
        Ok(entry) if is_archive(&entry.name.to_string_lossy(), None) => Probed::Archive,
        Ok(_) => Probed::File,
        Err(error) if error.is_not_found() => Probed::Missing,
        Err(_) => Probed::Unreadable,
    }
}

/// The folder to open for `text` read as `archive!folder`.
fn archive_target(registry: &VfsRegistry, text: &str, current: &Location) -> Found {
    let (location, found) = archive_address(
        text,
        |head| resolve_path(head, current),
        |location| probe(registry, location),
    )?;
    match found {
        Probed::File | Probed::Archive => {
            parent_location(&location).map(|folder| (folder, Some(location)))
        }
        _ => Some((location, None)),
    }
}

/// What an address given from outside (the command line) leads to when it is
/// no path or URI by itself: a plugin's place by its name, or a place inside
/// an archive.
pub(crate) fn typed_target(registry: &VfsRegistry, text: &str, current: &Location) -> Found {
    crate::plugins::places::parse(text)
        .map(|place| (place, None))
        .or_else(|| archive_target(registry, text, current))
}

/// Whether `GVfs` has the server of `uri` mounted.
pub(crate) async fn mounted(uri: &str) -> bool {
    #[cfg(test)]
    if TEST_MOUNTED.with_borrow(|roots| roots.iter().any(|root| uri.starts_with(root.as_str()))) {
        return true;
    }
    let uri = uri.to_owned();
    // It may ask the mount daemon: off the main thread.
    gio::spawn_blocking(move || {
        lcmd_gio::file_for_uri(&uri)
            .find_enclosing_mount(gio::Cancellable::NONE)
            .is_ok()
    })
    .await
    .unwrap_or(false)
}

impl CompletionState {
    /// Says below the path bar that the answer to `request` for `what` is
    /// still waited for, until [`Self::end_wait`], or until the text or the
    /// panel's location changes.
    fn start_wait(
        self: &Rc<Self>,
        window: &LcmdWindow,
        side: Side,
        entry: &gtk::Entry,
        request: u64,
        what: &str,
    ) {
        if self.generation.get() != request {
            return;
        }
        self.waiting.set(Some(request));
        start_pulsing(entry);
        if let Some(notice) = self.notice.borrow().as_ref() {
            // Translators: shown under the path bar; {path} is the typed address.
            let text = gettext("Waiting for {path}… Press Esc to stop.").fill(&[("path", &what)]);
            notice.remove_css_class("error");
            notice.add_css_class("dim-label");
            notice.set_wrap(false);
            notice.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            notice.set_text(&text);
            notice.set_visible(true);
            crate::a11y::announce(window, &text);
        }
        let state = Rc::clone(self);
        let entry = entry.clone();
        let window = window.downgrade();
        let current = window.upgrade().map(|window| window.location(side));
        glib::timeout_add_local(Duration::from_millis(100), move || {
            if state.waiting.get() != Some(request) {
                return glib::ControlFlow::Break;
            }
            let moved = window.upgrade().map(|window| window.location(side)) != current;
            if moved || state.generation.get() != request {
                state.end_wait(&entry);
                return glib::ControlFlow::Break;
            }
            entry.progress_pulse();
            glib::ControlFlow::Continue
        });
    }

    /// [`Self::start_wait`] unless the answer comes within [`LOCAL_ANSWER`]:
    /// the returned flag is set by [`Self::answered`].
    fn wait_later(
        self: &Rc<Self>,
        window: &LcmdWindow,
        side: Side,
        entry: &gtk::Entry,
        request: u64,
        what: String,
    ) -> Rc<Cell<bool>> {
        let answered = Rc::new(Cell::new(false));
        let done = Rc::clone(&answered);
        let state = Rc::clone(self);
        let entry = entry.clone();
        let window = window.downgrade();
        glib::timeout_add_local_once(LOCAL_ANSWER, move || {
            if let Some(window) = window.upgrade()
                && !done.get()
            {
                state.start_wait(&window, side, &entry, request, &what);
            }
        });
        answered
    }

    /// The answer to `request` is there.
    fn answered(&self, entry: &gtk::Entry, request: u64) {
        if self.waiting.get() == Some(request) {
            self.end_wait(entry);
        }
    }

    /// Takes the notice and the progress away; false when nothing was waited
    /// for.
    pub(super) fn end_wait(&self, entry: &gtk::Entry) -> bool {
        if self.waiting.take().is_none() {
            return false;
        }
        // A change of the fraction ends the pulsing and hides the bar;
        // setting the zero it already has would do neither.
        entry.set_progress_fraction(1.0);
        entry.set_progress_fraction(0.0);
        if let Some(notice) = self.notice.borrow().as_ref() {
            notice.set_visible(false);
        }
        true
    }
}

/// Starts the pulsing of a path field whose answer is waited for. The bar that
/// an earlier wait in this field left is hidden (`GtkEntry` hides it at fraction
/// zero) and a pulse alone does not show it again, so a fraction comes first.
pub(crate) fn start_pulsing(entry: &gtk::Entry) {
    entry.set_progress_fraction(f64::EPSILON);
    entry.set_progress_pulse_step(0.1);
    entry.progress_pulse();
}

/// The result of `work`, run on a worker thread, if it comes within `limit`.
pub(crate) fn wait_for<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = mpsc::channel();
    gio::spawn_blocking(move || {
        // Nobody left to tell after the limit.
        let _ = sender.send(work());
    });
    receiver.recv_timeout(limit).ok()
}

/// Runs `work` on a worker thread and hands its result to `done` on this one:
/// before returning when it comes within `limit`, else from the main loop
/// once it is there. Returns whether `done` has already run.
pub(crate) fn answer_within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) -> bool {
    let (sender, receiver) = mpsc::channel();
    gio::spawn_blocking(move || {
        // Nobody left to tell when the window is gone.
        let _ = sender.send(work());
    });
    match receiver.recv_timeout(limit) {
        Ok(result) => {
            done(result);
            true
        }
        Err(RecvTimeoutError::Disconnected) => true,
        Err(RecvTimeoutError::Timeout) => {
            glib::spawn_future_local(async move {
                if let Ok(Ok(result)) = gio::spawn_blocking(move || receiver.recv()).await {
                    done(result);
                }
            });
            false
        }
    }
}

/// One Enter in a panel's path bar.
pub(super) struct Activation {
    pub window: LcmdWindow,
    pub side: Side,
    pub entry: gtk::Entry,
    pub state: Rc<CompletionState>,
    /// The panel's location when Enter was pressed.
    pub current: Location,
}

impl Activation {
    pub fn open(self, text: &str) {
        let literal = Navigation::resolve_location(text, &self.current);
        // Without the quotes, unless something is named with them.
        let plain =
            unquoted(text).and_then(|text| Navigation::resolve_location(&text, &self.current));
        if self.window.registry().is_elevated() && !matches!(literal, Some(Location::Remote { .. }))
        {
            let mut texts = vec![text.to_owned()];
            texts.extend(unquoted(text));
            self.open_elevated(literal, plain, texts);
            return;
        }
        match (literal, plain) {
            (Some(literal), _) if lcmd_core::trash::is_trash(&literal) => {
                self.show(literal, None);
            }
            (Some(literal @ Location::Remote { .. }), plain) => {
                self.open_remote(&literal, plain.as_ref());
            }
            (Some(literal @ Location::Local(_)), plain) => {
                let mut texts = vec![text.to_owned()];
                texts.extend(unquoted(text));
                self.open_local(literal, plain, texts);
            }
            (literal, Some(plain)) if !literal.as_ref().is_some_and(|l| self.exists(l)) => {
                if matches!(plain, Location::Remote { .. }) {
                    self.open_remote(&plain, None);
                } else {
                    self.open_path(&plain);
                }
            }
            (Some(literal), _) => self.open_path(&literal),
            (None, _) => self.invalid(&nothing_there()),
        }
    }

    fn exists(&self, location: &Location) -> bool {
        match location {
            Location::Local(path) => path.is_absolute() && std::fs::symlink_metadata(path).is_ok(),
            _ => self
                .window
                .registry()
                .resolve(location)
                .stat(location)
                .is_ok(),
        }
    }

    /// A local path (or, when nothing is named `literal`, the unquoted
    /// `plain`, or one of `texts` read as a place inside an archive), looked
    /// up off the main thread: it may name a share of a host that does not
    /// answer.
    fn open_local(self, literal: Location, plain: Option<Location>, texts: Vec<String>) {
        self.state.clear_reason(&self.entry);
        let request = self.state.generation.get();
        let registry = self.window.registry();
        let current = self.current.clone();
        let lookup = move || {
            #[cfg(test)]
            wait_while_silent(&literal);
            let exists = |location: &Location| match location {
                Location::Local(path) => {
                    path.is_absolute() && std::fs::symlink_metadata(path).is_ok()
                }
                _ => false,
            };
            let (target, mut found) = match plain {
                Some(plain) if !exists(&literal) => {
                    let found = local_target(&plain);
                    (plain, found)
                }
                _ => {
                    let found = local_target(&literal);
                    (literal, found)
                }
            };
            if found.is_err()
                && let Some(inside) = texts
                    .iter()
                    .find_map(|text| archive_target(&registry, text, &current))
            {
                found = Ok(inside);
            }
            (target, found)
        };
        let window = self.window.clone();
        let side = self.side;
        let entry = self.entry.clone();
        let state = Rc::clone(&self.state);
        let what = entry.text().to_string();
        let answered = answer_within(LOCAL_ANSWER, lookup, move |(target, found)| {
            self.state.answered(&self.entry, request);
            if self.outdated(request) {
                return;
            }
            match (target, found) {
                (_, Ok((folder, file))) => self.show(folder, file),
                // A quoted address.
                (uri @ Location::Remote { .. }, Err(_)) => self.open_remote(&uri, None),
                (_, Err(reason)) => self.invalid(&reason),
            }
        });
        if !answered {
            state.start_wait(&window, side, &entry, request, &what);
        }
    }

    /// A path in the archive on show.
    fn open_path(self, target: &Location) {
        if matches!(target, Location::Local(_)) {
            self.open_local(target.clone(), None, Vec::new());
            return;
        }
        let (folder, file) = match self.window.registry().resolve(target).stat(target) {
            Ok(entry) if entry.is_dir() => (Some(target.clone()), None),
            Ok(_) => (parent_location(target), Some(target.clone())),
            Err(error) => {
                self.invalid(&why_not(&error));
                return;
            }
        };
        match folder {
            Some(folder) => self.show(folder, file),
            None => self.invalid(&nothing_there()),
        }
    }

    /// [`Self::open_path`] of the first of `literal` and `plain` that exists,
    /// in a window that works with administrator rights: the helper is asked,
    /// which sees what the user may not, and off the main thread.
    fn open_elevated(self, literal: Option<Location>, plain: Option<Location>, texts: Vec<String>) {
        self.state.clear_reason(&self.entry);
        let request = self.state.generation.get();
        let registry = self.window.registry();
        let current = self.current.clone();
        let answered = self.state.wait_later(
            &self.window,
            self.side,
            &self.entry,
            request,
            self.entry.text().to_string(),
        );
        glib::spawn_future_local(async move {
            let (remote, paths): (Vec<_>, Vec<_>) = [literal, plain]
                .into_iter()
                .flatten()
                .partition(|location| matches!(location, Location::Remote { .. }));
            let found = gio::spawn_blocking(move || {
                let mut reason = None;
                let found = paths
                    .into_iter()
                    .find_map(|path| {
                        let entry = registry
                            .resolve(&path)
                            .stat(&path)
                            .map_err(|error| reason = Some(why_not(&error)))
                            .ok()?;
                        if entry.is_dir_like() {
                            Some((path, None))
                        } else {
                            parent_location(&path).map(|folder| (folder, Some(path)))
                        }
                    })
                    .or_else(|| {
                        texts
                            .iter()
                            .find_map(|text| archive_target(&registry, text, &current))
                    });
                (found, reason)
            })
            .await
            .ok();
            let (found, reason) = found.unwrap_or_default();
            let reason = reason.unwrap_or_else(nothing_there);
            answered.set(true);
            self.state.answered(&self.entry, request);
            if self.outdated(request) {
                return;
            }
            let (folder, file) = match found {
                Some((folder, file)) => (Some(folder), file),
                None => (None, None),
            };
            match (folder, remote.first()) {
                (Some(folder), _) => self.show(folder, file),
                (None, Some(uri)) => self.open_remote(uri, None),
                (None, None) => self.invalid(&reason),
            }
        });
    }

    /// Whether the text was edited, or the panel went elsewhere, since
    /// `request` (a lookup that ran meanwhile no longer matters).
    fn outdated(&self, request: u64) -> bool {
        self.state.generation.get() != request || self.window.location(self.side) != self.current
    }

    /// Opens `folder` with the cursor on `file`, as "Go to file" does.
    fn show(self, folder: Location, file: Option<Location>) {
        self.state.clear_reason(&self.entry);
        self.state.set_text(&self.entry, &path_text(&folder));
        self.window.dispatch(Msg::SwitchActiveTo(self.side));
        self.window.dispatch(Msg::Navigate(folder));
        if let Some(file) = file {
            self.window.select_location_when_loaded(self.side, file);
        }
        self.window.panel(self.side).view().grab_focus();
    }

    fn invalid(&self, reason: &str) {
        self.state.show_reason(&self.window, &self.entry, reason);
    }

    /// A URI: asks off the main thread whether it names a file, where that
    /// needs no login, and else opens it like a folder.
    fn open_remote(self, literal: &Location, plain: Option<&Location>) {
        let uri_of = |location: &Location| match location {
            Location::Remote { uri } => Some(uri.clone()),
            _ => None,
        };
        let fallback = plain.unwrap_or(literal);
        let Some(fallback_uri) = uri_of(fallback) else {
            // Quoted text in a remote folder that is a local path.
            if self.window.registry().is_elevated() {
                self.open_elevated(None, Some(fallback.clone()), Vec::new());
            } else {
                self.open_path(fallback);
            }
            return;
        };
        // A place of a plugin is connected first, and a file typed is shown.
        if lcmd_core::vfs::plugin::is_plugin_uri(&fallback_uri) {
            self.state.clear_reason(&self.entry);
            self.open_uri(&fallback_uri);
            return;
        }
        // `admin:///…`: the local path, opened as administrator.
        if let Some(path) = lcmd_gio::admin::local_path(&fallback_uri) {
            if self.window.registry().is_elevated() {
                self.open_elevated(Some(Location::Local(path)), None, Vec::new());
            } else {
                self.open_as_administrator(path);
            }
            return;
        }
        self.state.clear_reason(&self.entry);
        let candidates: Vec<String> = [Some(literal), plain]
            .into_iter()
            .flatten()
            .filter_map(uri_of)
            // A trailing slash says it is a folder: nothing to ask.
            .filter(|uri| !uri.ends_with('/'))
            .collect();
        let request = self.state.generation.get();
        let answered = self.state.wait_later(
            &self.window,
            self.side,
            &self.entry,
            request,
            self.entry.text().to_string(),
        );
        glib::spawn_future_local(async move {
            let found =
                glib::future_with_timeout(REMOTE_LOOKUP, look_up(self.window.clone(), candidates))
                    .await
                    .ok()
                    .flatten();
            let (uri, file) = found.unwrap_or((fallback_uri, None));
            // A server that is mounted already needs no Connect dialog.
            let open = file.is_none()
                && !crate::network::cloud::valid_uri(&uri)
                && !crate::network::builtin::handles(&uri)
                && crate::network::valid_location_uri(&uri)
                && glib::future_with_timeout(REMOTE_LOOKUP, mounted(&uri))
                    .await
                    .unwrap_or(false);
            answered.set(true);
            self.state.answered(&self.entry, request);
            if self.outdated(request) {
                return;
            }
            match file {
                Some(file) if parent_location(&file).is_some() => {
                    if let Some(folder) = parent_location(&file) {
                        self.show(folder, Some(file));
                    }
                }
                _ if open => {
                    let uri = lcmd_gio::file_for_uri(&uri).uri().to_string();
                    self.show(Location::Remote { uri }, None);
                }
                _ => self.open_uri(&uri),
            }
        });
    }

    fn open_uri(&self, uri: &str) {
        let Self {
            window,
            side,
            entry,
            state,
            current,
        } = self;
        // The keyboard goes back to the panel: nothing else takes it from the
        // path bar when the address opens without a dialog.
        window.panel(*side).focus_list();
        if let Some(location) = crate::plugins::places::parse(uri) {
            state.set_text(entry, &path_text(current));
            crate::plugins::places::open(window, *side, &location);
        } else if crate::network::cloud::valid_uri(uri) {
            // Cloud storage opens directly (with its saved location's
            // credentials when there is one, else anonymously).
            state.set_text(entry, &path_text(current));
            crate::network::cloud::open_uri(window, *side, uri);
        } else if crate::network::available() || crate::network::builtin::handles(uri) {
            state.set_text(entry, &path_text(current));
            crate::network::present(window, *side, Some(uri));
        } else {
            self.invalid(&gettext("Network locations are not available"));
        }
    }

    fn open_as_administrator(self, path: std::path::PathBuf) {
        if !crate::elevate::available() {
            self.invalid(&gettext(
                "Opening locations as administrator is not available",
            ));
            return;
        }
        self.state.clear_reason(&self.entry);
        self.state.set_text(&self.entry, &path_text(&self.current));
        // Off the main thread: it may name a share of a host that does not
        // answer.
        let request = self.state.generation.get();
        let lookup = {
            let path = path.clone();
            move || {
                #[cfg(test)]
                wait_while_silent(&Location::Local(path.clone()));
                std::fs::metadata(&path).is_ok_and(|metadata| !metadata.is_dir())
            }
        };
        let window = self.window.clone();
        let side = self.side;
        let entry = self.entry.clone();
        let state = Rc::clone(&self.state);
        let what = path.display().to_string();
        let answered = answer_within(LOCAL_ANSWER, lookup, move |is_file| {
            self.state.answered(&self.entry, request);
            if self.outdated(request) {
                return;
            }
            let file = is_file.then(|| Location::Local(path.clone()));
            let location = file
                .as_ref()
                .and_then(parent_location)
                .unwrap_or(Location::Local(path));
            crate::elevate::open(
                &self.window,
                self.side,
                &crate::elevate::Target {
                    location,
                    select: file,
                },
            );
        });
        if !answered {
            state.start_wait(&window, side, &entry, request, &what);
        }
    }
}

/// The first of `candidates` that exists, and its location when it is a file
/// (spelled as the folder's listing spells it). Servers that would first need
/// a connection or a login are not asked.
async fn look_up(
    window: LcmdWindow,
    candidates: Vec<String>,
) -> Option<(String, Option<Location>)> {
    for uri in candidates {
        let asked = if crate::network::cloud::valid_uri(&uri) {
            if crate::network::cloud::needs_login(&window, &uri) {
                continue;
            }
            uri.clone()
        } else if crate::network::builtin::handles(&uri) {
            if !crate::network::builtin::is_connected(&uri).await {
                continue;
            }
            uri.clone()
        } else {
            lcmd_gio::file_for_uri(&uri).uri().to_string()
        };
        let location = Location::Remote { uri: asked };
        let registry = window.registry();
        let entry = gio::spawn_blocking(move || registry.resolve(&location).stat(&location)).await;
        let Ok(Ok(entry)) = entry else { continue };
        let file = matches!(
            entry.kind,
            EntryKind::File | EntryKind::Symlink { to_dir: false, .. }
        );
        return Some((uri, file.then_some(entry.location)));
    }
    None
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use gtk::prelude::*;

    use super::{answer_within, start_pulsing};

    #[test]
    #[ignore = "GTK can be initialised only once per process"]
    fn a_later_wait_shows_the_progress_bar_again() {
        gtk::init().expect("a display");
        let entry = gtk::Entry::new();
        // What the end of a wait does, also of one answered at once.
        entry.set_progress_fraction(1.0);
        entry.set_progress_fraction(0.0);
        start_pulsing(&entry);
        let mut child = entry.first_child();
        while let Some(widget) = child {
            if let Some(bar) = widget.downcast_ref::<gtk::ProgressBar>() {
                assert!(bar.get_visible(), "the pulsing bar is hidden");
                return;
            }
            child = widget.next_sibling();
        }
        panic!("the entry has no progress bar");
    }

    #[test]
    fn a_slow_answer_is_not_waited_for() {
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let got = Rc::new(Cell::new(0));
                let fast = Rc::clone(&got);
                assert!(answer_within(
                    Duration::from_secs(10),
                    || 1,
                    move |n| fast.set(n)
                ));
                assert_eq!(got.get(), 1);

                let slow = Rc::clone(&got);
                let (release, held) = std::sync::mpsc::channel::<()>();
                let start = Instant::now();
                let answered = answer_within(
                    Duration::from_millis(50),
                    move || {
                        let _ = held.recv();
                        2
                    },
                    move |n| slow.set(n),
                );
                assert!(!answered);
                assert!(start.elapsed() < Duration::from_secs(5));
                assert_eq!(got.get(), 1);
                release.send(()).unwrap();
                while got.get() != 2 {
                    assert!(start.elapsed() < Duration::from_secs(10));
                    context.iteration(false);
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
            .unwrap();
    }
}
