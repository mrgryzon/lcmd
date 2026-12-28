//! A local file that changes while it is shown is shown again, in the same
//! view, at the same place and with the same search; at the end of a file that
//! grows the view stays at the end.
//!
//! A file monitor only asks for a look: the file is compared with what was
//! read, at most once per [`SETTLE`] and less often when reading it again is
//! slow, so a log written all the time costs little. Only what a file that
//! grew got at its end is indexed. Nothing is watched while the viewer is not
//! shown, and nothing of a file of an archive or server.
//!
//! A monitor on Windows holds the folder of the file, so that no folder above
//! it can be renamed: the file is looked at from time to time there instead.

use std::cell::{Cell, RefCell};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gtk::prelude::*;
use lcmd_core::CancelToken;
use lcmd_core::viewer::ViewerFile;
use libadwaita as adw;

use super::loading::{load_again, show_picture, start_open};
use super::text::{
    clear_rows, drop_last_line, page_lines, replace_operation_cancel, request_lines,
    update_lines_status,
};
use super::{Inner, Position, ViewerMode, formatted, hex_set_top, plugin, preview};
use crate::i18n::gettext;

/// The least time from a change to the look at it, and between two looks.
const SETTLE: Duration = Duration::from_millis(400);
/// A reload that took long is followed by a pause this many times as long.
const PAUSE_FACTOR: u32 = 10;
/// Whether nothing tells of a change, and the file is looked at again and again.
const POLLS: bool = cfg!(windows);
/// The time between such looks.
const POLL: Duration = Duration::from_secs(1);

/// What tells that a file was written to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    /// Device and inode: another file under the name did not grow.
    identity: (u64, u64),
}

impl Stamp {
    pub(super) fn of(path: &Path) -> io::Result<Self> {
        let metadata = path.metadata()?;
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt as _;
            (metadata.dev(), metadata.ino())
        };
        #[cfg(not(unix))]
        let identity = (0, 0);
        Ok(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            identity,
        })
    }
}

/// The state of watching the file of one viewer.
pub(super) struct Watch {
    /// The viewer is on screen.
    shown: Cell<bool>,
    /// What to watch, known once the file was opened ([`paths_of`]).
    pub(super) paths: RefCell<Vec<PathBuf>>,
    /// The viewer is shown and its file was opened: changes are looked for.
    watching: Cell<bool>,
    /// Ask for a look, where there are monitors.
    monitors: RefCell<Vec<gio::FileMonitor>>,
    /// The file as last read.
    pub(super) stamp: Cell<Option<Stamp>>,
    /// The encoding the user chose, to open the file with again.
    pub(super) encoding: RefCell<String>,
    timer: RefCell<Option<glib::SourceId>>,
    /// A look or a reload is on its way.
    busy: Cell<bool>,
    again: Cell<bool>,
    /// How long the last reload took.
    cost: Cell<Duration>,
    cancel: RefCell<CancelToken>,
    /// Says that the file is gone.
    pub(super) banner: adw::Banner,
}

impl Watch {
    pub(super) fn new() -> Self {
        let banner = adw::Banner::new(&gettext(
            "The file was deleted or moved. What was read before is shown.",
        ));
        banner.set_widget_name("viewer-gone");
        Self {
            shown: Cell::new(false),
            paths: RefCell::default(),
            watching: Cell::new(false),
            monitors: RefCell::new(Vec::new()),
            stamp: Cell::new(None),
            encoding: RefCell::new(String::new()),
            timer: RefCell::new(None),
            busy: Cell::new(false),
            again: Cell::new(false),
            cost: Cell::new(Duration::ZERO),
            cancel: RefCell::new(CancelToken::default()),
            banner,
        }
    }

    /// Stops watching and reading again.
    pub(super) fn stop(&self) {
        self.watching.set(false);
        self.monitors.borrow_mut().clear();
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        self.cancel.borrow().cancel();
    }
}

/// Watches the file of `inner` while `root` is shown.
pub(super) fn attach(root: &gtk::Box, inner: &Rc<Inner>) {
    let weak = Rc::downgrade(inner);
    root.connect_map(move |_| {
        if let Some(inner) = weak.upgrade() {
            inner.watch.shown.set(true);
            start(&inner);
        }
    });
    let weak = Rc::downgrade(inner);
    root.connect_unmap(move |_| {
        if let Some(inner) = weak.upgrade() {
            inner.watch.shown.set(false);
            inner.watch.stop();
        }
    });
}

/// The paths to watch for the file at `path`: writes through a symbolic link
/// are seen where the file is. For a worker, as it may block.
pub(super) fn paths_of(path: &Path) -> Vec<PathBuf> {
    let mut paths = vec![path.to_path_buf()];
    if path.is_symlink()
        && let Ok(target) = path.canonicalize()
    {
        paths.push(target);
    }
    paths
}

/// Watches the file once it is shown and was opened: before that, it may be on
/// a drive that does not answer, where even asking to watch it blocks. Then
/// looks at it, for what changed while nothing watched.
pub(super) fn start(inner: &Rc<Inner>) {
    if inner.closed.get() || !inner.watch.shown.get() {
        return;
    }
    if inner.watch.watching.get() || inner.watch.paths.borrow().is_empty() {
        schedule(inner);
        return;
    }
    inner.watch.watching.set(true);
    let watched = if POLLS {
        Vec::new()
    } else {
        inner.watch.paths.borrow().clone()
    };
    for path in &watched {
        let file = gio::File::for_path(path);
        let flags = gio::FileMonitorFlags::WATCH_MOVES;
        let Ok(monitor) = file.monitor_file(flags, None::<&gio::Cancellable>) else {
            continue;
        };
        let weak = Rc::downgrade(inner);
        monitor.connect_changed(move |_, _, _, _| {
            if let Some(inner) = weak.upgrade() {
                schedule(&inner);
            }
        });
        inner.watch.monitors.borrow_mut().push(monitor);
    }
    schedule(inner);
}

/// Looks at the file in a while, unless a look is already to come.
fn schedule(inner: &Rc<Inner>) {
    if inner.closed.get() || !inner.watch.watching.get() {
        return;
    }
    if inner.watch.timer.borrow().is_some() {
        return;
    }
    let least = if POLLS { POLL } else { SETTLE };
    let delay = least.max(inner.watch.cost.get() * PAUSE_FACTOR);
    let weak = Rc::downgrade(inner);
    let timer = glib::timeout_add_local_once(delay, move || {
        if let Some(inner) = weak.upgrade() {
            inner.watch.timer.take();
            look(&inner);
        }
    });
    inner.watch.timer.replace(Some(timer));
}

fn look(inner: &Rc<Inner>) {
    // Not opened yet: the opening asks again.
    let Some(known) = inner.watch.stamp.get() else {
        return;
    };
    if inner.watch.busy.replace(true) {
        inner.watch.again.set(true);
        return;
    }
    let path = inner.path.clone();
    let weak = Rc::downgrade(inner);
    glib::spawn_future_local(async move {
        let found = gio::spawn_blocking(move || Stamp::of(&path)).await;
        let Some(inner) = weak.upgrade() else { return };
        if inner.closed.get() {
            return;
        }
        match found {
            Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => gone(&inner),
            Ok(Ok(stamp)) => {
                inner.watch.banner.set_revealed(false);
                if stamp != known {
                    // A search or a jump of the user goes first.
                    if inner.busy.get() {
                        inner.watch.again.set(true);
                    } else {
                        reload(&inner, known, stamp).await;
                    }
                }
            }
            _ => {}
        }
        inner.watch.busy.set(false);
        if inner.watch.again.take() || POLLS {
            schedule(&inner);
        }
    });
}

fn gone(inner: &Inner) {
    let banner = &inner.watch.banner;
    if !banner.is_revealed() {
        banner.set_revealed(true);
        // A banner is not announced by itself.
        crate::a11y::announce(&inner.status, &banner.title());
    }
}

/// The new file, indexed to its end, and whether it is the old one with more
/// at its end.
fn open_again(
    old: &ViewerFile,
    path: &Path,
    same_file: bool,
    cancel: &CancelToken,
) -> io::Result<(ViewerFile, bool)> {
    let grown = if same_file { old.grown(path)? } else { None };
    let appended = grown.is_some();
    let file = if let Some(file) = grown {
        file
    } else {
        let file = ViewerFile::open(path, Some(old.encoding()))?;
        file.set_syntax(old.syntax());
        file
    };
    loop {
        let progress = file.progress();
        if progress.complete || progress.error.is_some() {
            return Ok((file, appended));
        }
        if cancel.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

async fn reload(inner: &Rc<Inner>, known: Stamp, stamp: Stamp) {
    let Some(old) = inner.file.borrow().clone() else {
        return;
    };
    // Nothing to keep the place in, or the bytes are only shown for want of a
    // picture that may be whole now: open as for the first time.
    // A compressed file is unpacked anew.
    if old.is_empty() || inner.fallback.get() || inner.unpacked.borrow().is_some() {
        let encoding = inner.watch.encoding.borrow().clone();
        start_open(inner, encoding, inner.forced_text.get());
        return;
    }
    let started = Instant::now();
    let cancel = CancelToken::default();
    inner.watch.cancel.replace(cancel.clone());
    let path = inner.path.clone();
    let same_file = known.identity == stamp.identity;
    let previous = Arc::clone(&old);
    let opened =
        gio::spawn_blocking(move || open_again(&previous, &path, same_file, &cancel)).await;
    // A file that cannot be read now is looked at again when it changes.
    let Ok(Ok((file, appended))) = opened else {
        return;
    };
    let current = inner
        .file
        .borrow()
        .as_ref()
        .is_some_and(|shown| Arc::ptr_eq(shown, &old));
    if inner.closed.get() || !current {
        return;
    }
    if inner.busy.get() {
        inner.watch.again.set(true);
        return;
    }
    inner.watch.stamp.set(Some(stamp));
    show(inner, &old, Arc::new(file), appended);
    inner.watch.cost.set(started.elapsed());
}

/// Puts `file` in the place of `old` in the view shown.
fn show(inner: &Rc<Inner>, old: &ViewerFile, file: Arc<ViewerFile>, appended: bool) {
    let mode = inner.mode.get();
    let old_lines = old.progress().line_count;
    let lines = file.progress().line_count;
    // Where the view is, before anything changes.
    let adjustment = inner.text_view.vadjustment();
    let holds_end = inner.next_line.get() >= old_lines;
    let text_follows = appended
        && holds_end
        && adjustment.value() + adjustment.page_size() >= adjustment.upper() - 1.0;
    let hex_follows = appended && inner.hex_top.get() + inner.hex_rows.get() * 16 >= old.len();
    let top = super::modes::top_visible_line(&inner.list, &inner.text_view);
    let formatted_top = (mode == ViewerMode::Formatted).then_some(top).flatten();
    let document_top = preview::shows_document(inner)
        .then(|| inner.document.top_line())
        .flatten();

    // The places of a selection hold where only more came at the end of the
    // text or the bytes; anything else is laid out anew, so it goes, with the
    // drag that may be making it.
    if !(appended && matches!(mode, ViewerMode::Text | ViewerMode::Hex)) {
        super::select_input::release(inner);
        super::selection::clear(inner);
        super::selection::cancel(inner);
    }
    inner.file.replace(Some(Arc::clone(&file)));
    old.cancel();
    inner.pending_offset.set(None);
    if inner.current_offset.get() > file.len() {
        inner.current_offset.set(file.len());
    }
    let stale_match = inner
        .last_match
        .borrow()
        .as_ref()
        .is_some_and(|(_, _, offset)| *offset >= file.len());
    if stale_match {
        inner.last_match.replace(None);
    }
    forget_hidden(inner, mode);
    match mode {
        ViewerMode::Text => {
            if !appended {
                inner.highlight.set(None);
                // The line and offset of a jump or search were the old file's.
                inner.position.set(Position::Released);
                let line = top.unwrap_or_else(|| inner.first_line.get());
                if line < lines {
                    super::modes::reload_text_at(inner, line);
                } else {
                    // The file no longer reaches the place: show its end.
                    load_end(inner, lines);
                }
            } else if holds_end {
                append(inner, lines, text_follows);
            }
            update_lines_status(inner);
        }
        ViewerMode::Hex => {
            let top = if hex_follows {
                super::modes::hex_max_top(file.len(), inner.hex_rows.get())
            } else {
                inner.hex_top.get()
            };
            hex_set_top(inner, top, false);
        }
        ViewerMode::Formatted => {
            inner.format_line.set(formatted_top.unwrap_or(0));
            formatted::request_format(inner);
        }
        ViewerMode::Preview if preview::shows_document(inner) => {
            inner.document.clear();
            preview::show_document(inner, document_top);
        }
        ViewerMode::Preview => picture_again(inner, file),
        ViewerMode::Metadata => super::modes::show_metadata(inner),
        ViewerMode::Plugin(index) => plugin::reload(inner, index),
    }
}

/// Drops what was made of the old file for the views not shown.
fn forget_hidden(inner: &Inner, mode: ViewerMode) {
    if mode != ViewerMode::Formatted
        && let Some(formatted) = inner.formatted.take()
    {
        formatted.file.cancel();
    }
    if !preview::shows_document(inner) {
        inner.document.clear();
    }
    if !matches!(mode, ViewerMode::Preview | ViewerMode::Plugin(_)) {
        inner.image.set_paintable(None::<&gtk::gdk::Paintable>);
        inner.image_size.set(None);
        inner.drawing.replace(None);
    }
    if !matches!(mode, ViewerMode::Plugin(_)) {
        plugin::drop_loaded(inner);
    }
}

/// Adds what a grown file got to the loaded lines, which reach its old end;
/// `follow` keeps the end in view.
fn append(inner: &Rc<Inner>, lines: u64, follow: bool) {
    let page = u64::from(page_lines(inner));
    if follow && lines.saturating_sub(inner.next_line.get()) > page {
        // More than a page came: show the last one.
        load_end(inner, lines);
        return;
    }
    // The last line may have got longer: read it again.
    drop_last_line(inner);
    inner.partial_indexed_bytes.set(None);
    request_lines(inner, inner.next_line.get(), false);
    inner.text_end_pending.set(follow);
}

/// Loads the last page of a file of `lines` lines and scrolls to its end.
fn load_end(inner: &Rc<Inner>, lines: u64) {
    let start = lines.saturating_sub(u64::from(page_lines(inner)));
    let _ = replace_operation_cancel(inner);
    inner.busy.set(false);
    clear_rows(inner);
    inner.first_line.set(start);
    inner.next_line.set(start);
    inner.partial_indexed_bytes.set(None);
    inner.text_end_pending.set(true);
    request_lines(inner, start, true);
}

/// Decodes the picture again; the old one stays until the new one is there,
/// and when the new file cannot be decoded (it is still being written).
fn picture_again(inner: &Rc<Inner>, file: Arc<ViewerFile>) {
    let path = inner.path.clone();
    let name = inner.name.clone();
    let weak = Rc::downgrade(inner);
    glib::spawn_future_local(async move {
        let decoded = gio::spawn_blocking(move || load_again(path, name.as_os_str())).await;
        let Some(inner) = weak.upgrade() else { return };
        let current = inner
            .file
            .borrow()
            .as_ref()
            .is_some_and(|shown| Arc::ptr_eq(shown, &file));
        if let Ok(Ok(picture)) = decoded
            && current
            && !inner.closed.get()
            && inner.mode.get() == ViewerMode::Preview
        {
            show_picture(&inner, picture);
        }
    });
}
