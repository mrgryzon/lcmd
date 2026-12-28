//! File comments in the window: reading them with a listing, the "Edit
//! comment…" dialog and the rules for when it is available.
//!
//! The comments themselves are found and changed by `lcmd_core::comments`
//! (`descript.ion` files through the folder's VFS, or the extended attribute
//! `user.xdg.comment` of local files); a tab keeps what it knows in
//! `TabState::comments` (set by `Msg::SetComments`) and the panel renders from
//! there: the Comment column, the status line of the cursor item and the
//! Properties dialog.
//!
//! Reading never runs on the main thread. With `descript.ion` the file is read
//! once when the listing shows it (again when its size or time change, which
//! the folder watcher reports); with extended attributes the files are read in
//! one background pass: the cursor item always, the other rows only while the
//! Comment column is shown or the panel is sorted by it.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsString;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::comments::{
    self, CommentChange, CommentError, DescriptStore, FolderComments, descript, xattr,
};
use lcmd_core::{
    CancelToken, CommentStorage, Denial, DenialCode, Entry, Location, Msg, Side, SortKey, TabState,
};
use libadwaita as adw;

use crate::i18n::{Fill, gettext, ngettext};
use crate::window::LcmdWindow;

/// The most rows whose extended attributes are read for the Comment column of
/// one folder; beyond it only the cursor item is.
const XATTR_ROW_CAP: usize = 5000;

static EXTENDED_ATTRIBUTES: AtomicBool = AtomicBool::new(false);

/// Tells the module where comments are kept (`comments.storage`).
pub(crate) fn set_storage(storage: CommentStorage) {
    EXTENDED_ATTRIBUTES.store(
        storage == CommentStorage::Xattr && xattr::supported(),
        Ordering::Relaxed,
    );
}

/// The storage in use: extended attributes only where the platform has them.
fn storage() -> CommentStorage {
    if EXTENDED_ATTRIBUTES.load(Ordering::Relaxed) {
        CommentStorage::Xattr
    } else {
        CommentStorage::DescriptIon
    }
}

/// What a handled message means for comments.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Event {
    /// A listing finished (`fresh`) or changed.
    Listing {
        side: Side,
        tab_id: u64,
        fresh: bool,
    },
    /// The cursor or the sort moved.
    Cursor,
    Other,
}

impl Event {
    pub(crate) fn of(msg: &Msg) -> Self {
        match msg {
            Msg::ListingDone { side, tab_id, .. } => Self::Listing {
                side: *side,
                tab_id: *tab_id,
                fresh: true,
            },
            Msg::ListingDelta { side, tab_id, .. } => Self::Listing {
                side: *side,
                tab_id: *tab_id,
                fresh: false,
            },
            Msg::SetCursor(_)
            | Msg::MoveCursor(_)
            | Msg::SwitchActive
            | Msg::SwitchActiveTo(_)
            | Msg::SetPanelSort { .. }
            | Msg::SetSort(_) => Self::Cursor,
            _ => Self::Other,
        }
    }
}

/// What a tab's comments were last read from, so a listing event that changes
/// nothing about it reads nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// The `descript.ion` the listing showed, with the size and time it had.
    File {
        file: Location,
        modified: Option<SystemTime>,
        size: Option<u64>,
        /// The names of the listing that have a sibling differing only in
        /// case (`A.txt` and `a.txt`): each keeps its own entry.
        collisions: Vec<String>,
    },
    /// The names whose extended attribute was read.
    Names(HashSet<OsString>),
}

/// What to do about a tab's comments after its listing changed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    Nothing,
    /// Forget the comments (no file any more, or a place without comments).
    Clear,
    /// Read this `descript.ion`.
    File(Location, Source),
    /// Read the attribute of these names.
    Names(Vec<OsString>),
}

/// The names of the listing of `tab` that have a sibling differing only in
/// case, sorted.
fn case_collisions(tab: &TabState) -> Vec<String> {
    let mut by_folded: std::collections::HashMap<String, Vec<&str>> =
        std::collections::HashMap::new();
    for entry in &tab.listing.entries {
        if let Some(name) = entry.name.to_str() {
            by_folded.entry(name.to_lowercase()).or_default().push(name);
        }
    }
    let mut names: Vec<String> = by_folded
        .into_values()
        .filter(|names| names.len() > 1)
        .flatten()
        .map(str::to_owned)
        .collect();
    let order = lcmd_core::NameOrder::current();
    names.sort_by(|left, right| order.compare_names(left, right, true));
    names
}

/// Whether comments are kept for the files of `location` at all.
fn supported_location(location: &Location) -> bool {
    matches!(location, Location::Local(_) | Location::Remote { .. })
        && !lcmd_core::trash::is_trash(location)
}

/// Decides what to read for `tab` (a pure function of the listing and of what
/// was read before). `rows` says that every row's comment is wanted (the
/// Comment column is shown or sorted by).
pub(crate) fn plan(
    tab: &TabState,
    storage: CommentStorage,
    known: Option<&Source>,
    rows: bool,
) -> Plan {
    let nothing = if tab.comments.is_some() || known.is_some() {
        Plan::Clear
    } else {
        Plan::Nothing
    };
    if !supported_location(&tab.location) {
        return nothing;
    }
    match storage {
        CommentStorage::DescriptIon => {
            let found = tab.listing.entries.iter().find(|entry| {
                !entry.is_dir() && entry.name.eq_ignore_ascii_case(comments::FILE_NAME)
            });
            let Some(entry) = found else {
                return nothing;
            };
            let source = Source::File {
                file: entry.location.clone(),
                modified: entry.modified,
                size: entry.size,
                collisions: case_collisions(tab),
            };
            if known == Some(&source) {
                Plan::Nothing
            } else {
                Plan::File(entry.location.clone(), source)
            }
        }
        CommentStorage::Xattr => {
            if !matches!(tab.location, Location::Local(_)) {
                return nothing;
            }
            let read = match known {
                Some(Source::Names(names)) => Some(names),
                _ => None,
            };
            let mut wanted: Vec<OsString> = Vec::new();
            if rows {
                wanted.extend(
                    tab.listing
                        .entries
                        .iter()
                        .take(XATTR_ROW_CAP)
                        .map(|entry| entry.name.clone()),
                );
            }
            if let Some(cursor) = &tab.cursor {
                wanted.push(cursor.name.clone());
            }
            let mut seen = HashSet::new();
            wanted.retain(|name| {
                !read.is_some_and(|read| read.contains(name)) && seen.insert(name.clone())
            });
            if wanted.is_empty() {
                Plan::Nothing
            } else {
                Plan::Names(wanted)
            }
        }
    }
}

/// The comment of `entry` as the tab of `side` knows it.
fn comment_of(window: &LcmdWindow, side: Side, entry: &Entry) -> Option<String> {
    window.with_state(|state| {
        state
            .panel(side)
            .active_tab()
            .comments
            .as_deref()
            .and_then(|comments| comments.get_os(&entry.name))
            .map(str::to_owned)
    })
}

/// The comment all of `entries` share, `None` when they differ or have none.
fn shared_comment(window: &LcmdWindow, side: Side, entries: &[Arc<Entry>]) -> Option<String> {
    let first = comment_of(window, side, entries.first()?)?;
    entries
        .iter()
        .skip(1)
        .all(|entry| comment_of(window, side, entry).as_deref() == Some(first.as_str()))
        .then_some(first)
}

impl LcmdWindow {
    /// Reads the comments the listing of tab `tab_id` shows, if it has changed
    /// since the last read. `fresh` forgets what was read before (a finished
    /// listing: files may have changed meanwhile).
    pub(crate) fn refresh_comments(&self, side: Side, tab_id: u64, fresh: bool) {
        let sources = self.comment_sources();
        let storage = storage();
        let key = (side, tab_id);
        if fresh {
            sources.borrow_mut().remove(&key);
        }
        let planned = self.with_state(|state| {
            let tab = state.panel(side).tabs.iter().find(|tab| tab.id == tab_id)?;
            if !matches!(tab.load, lcmd_core::LoadState::Loaded { .. }) {
                return None;
            }
            let rows = self.comment_rows_wanted(side, tab);
            let known = sources.borrow();
            Some((
                plan(tab, storage, known.get(&key), rows),
                tab.location.clone(),
            ))
        });
        let Some((planned, location)) = planned else {
            return;
        };
        match planned {
            Plan::Nothing => {}
            Plan::Clear => {
                sources.borrow_mut().remove(&key);
                self.dispatch(Msg::SetComments {
                    side,
                    tab_id,
                    location,
                    comments: None,
                    covered: None,
                });
            }
            Plan::File(file, source) => {
                let collisions = match &source {
                    Source::File { collisions, .. } => collisions.clone(),
                    Source::Names(_) => Vec::new(),
                };
                sources.borrow_mut().insert(key, source);
                self.read_descript_ion(side, tab_id, location, file, collisions);
            }
            Plan::Names(names) => {
                {
                    let mut sources = sources.borrow_mut();
                    let mut read = match sources.remove(&key) {
                        Some(Source::Names(read)) => read,
                        _ => HashSet::new(),
                    };
                    read.extend(names.iter().cloned());
                    sources.insert(key, Source::Names(read));
                }
                self.read_attributes(side, tab_id, location, names);
            }
        }
    }

    /// Whether the Comment column is shown by the tab's view mode or the tab
    /// is sorted by it.
    fn comment_rows_wanted(&self, side: Side, tab: &TabState) -> bool {
        if tab.sort.key == SortKey::Comment {
            return true;
        }
        self.view_mode_shows(side, &tab.view_mode, comments::COLUMN_ID)
    }

    /// Reads `file` (the `descript.ion` of `location`) on a worker thread; the
    /// answer arrives as `Msg::SetComments`.
    fn read_descript_ion(
        &self,
        side: Side,
        tab_id: u64,
        location: Location,
        file: Location,
        collisions: Vec<String>,
    ) {
        let legacy = self.config_snapshot().comments.legacy_code_page();
        let sender = self.msg_sender();
        let vfs = self.registry().resolve(&file);
        let spawned = std::thread::Builder::new()
            .name("comments".to_owned())
            .spawn(move || {
                let store = DescriptStore::new(&*vfs, legacy);
                let found = match store.read_file(&file, &CancelToken::default()) {
                    Ok(document) => {
                        Some(Arc::new(document.to_folder_comments().among_files(
                            &|name| collisions.iter().any(|known| known == name),
                        )))
                    }
                    Err(error) => {
                        eprintln!("lcmd: could not read {file}: {error}");
                        None
                    }
                };
                let _ = sender.send(Msg::SetComments {
                    side,
                    tab_id,
                    location,
                    comments: found,
                    covered: None,
                });
            });
        if let Err(error) = spawned {
            eprintln!("lcmd: could not start a thread for the comments: {error}");
        }
    }

    /// Reads the extended attributes of `names` in the local folder `location`
    /// on a worker thread.
    fn read_attributes(&self, side: Side, tab_id: u64, location: Location, names: Vec<OsString>) {
        let Location::Local(directory) = location.clone() else {
            return;
        };
        let sender = self.msg_sender();
        let spawned = std::thread::Builder::new()
            .name("comments".to_owned())
            .spawn(move || {
                let found = xattr::read_names(&directory, &names);
                let covered = names
                    .iter()
                    .filter_map(|name| name.to_str().map(str::to_owned))
                    .collect();
                let _ = sender.send(Msg::SetComments {
                    side,
                    tab_id,
                    location,
                    comments: Some(Arc::new(found)),
                    covered: Some(covered),
                });
            });
        if let Err(error) = spawned {
            eprintln!("lcmd: could not start a thread for the comments: {error}");
        }
    }

    /// Called after every message the window handled: reads comments where a
    /// listing finished or changed, and shows the cursor item's comment in the
    /// status line.
    pub(crate) fn comments_after(&self, event: Event) {
        match event {
            Event::Listing {
                side,
                tab_id,
                fresh,
            } => self.refresh_comments(side, tab_id, fresh),
            Event::Cursor => {
                if storage() == CommentStorage::Xattr {
                    for side in [Side::Left, Side::Right] {
                        let tab_id = self.with_state(|state| state.panel(side).active_tab().id);
                        self.refresh_comments(side, tab_id, false);
                    }
                }
            }
            Event::Other => {}
        }
        self.with_state(|state| {
            for side in [Side::Left, Side::Right] {
                self.panel(side)
                    .update_cursor_comment(state.panel(side).active_tab());
            }
        });
    }

    /// `comments.storage` or the Comment column changed: read again what the
    /// tabs now need, and forget the comments the storage no longer holds.
    pub(crate) fn comments_setup_changed(&self) {
        self.comment_sources().borrow_mut().clear();
        let tabs: Vec<(Side, u64, bool)> = self.with_state(|state| {
            [Side::Left, Side::Right]
                .into_iter()
                .flat_map(|side| {
                    state
                        .panel(side)
                        .tabs
                        .iter()
                        .map(move |tab| (side, tab.id, tab.comments.is_some()))
                })
                .collect()
        });
        for (side, tab_id, had) in tabs {
            if had {
                let location = self.with_state(|state| {
                    state
                        .panel(side)
                        .tabs
                        .iter()
                        .find(|tab| tab.id == tab_id)
                        .map(|tab| tab.location.clone())
                });
                if let Some(location) = location {
                    self.dispatch(Msg::SetComments {
                        side,
                        tab_id,
                        location,
                        comments: None,
                        covered: None,
                    });
                }
            }
            self.refresh_comments(side, tab_id, true);
        }
        self.refresh_policy_actions();
    }

    /// Why the comment of the active panel's items cannot be changed; `None`
    /// when it can (or the folder's file system is not known yet).
    pub(crate) fn comment_denial(&self) -> Option<Denial> {
        let side = self.active();
        let location = self.location(side);
        let unsupported = |reason: String| {
            Some(Denial {
                code: DenialCode::Unsupported,
                reason,
            })
        };
        match &location {
            Location::Archive { .. } => {
                return unsupported(gettext("Comments cannot be kept inside archives"));
            }
            Location::Virtual { .. } => {
                return unsupported(gettext(
                    "Comments cannot be changed in search results and other views",
                ));
            }
            _ => {}
        }
        if lcmd_core::trash::is_trash(&location) {
            return unsupported(gettext("Comments cannot be kept in the Trash"));
        }
        if storage() == CommentStorage::Xattr {
            if matches!(location, Location::Local(_)) {
                return None;
            }
            return unsupported(gettext(
                "Extended attributes keep comments of local files only",
            ));
        }
        let info = self.panel_fs_info(side)?;
        if info.read_only.is_some() || !info.caps.contains(lcmd_core::VfsCaps::WRITE) {
            return unsupported(gettext(
                "Comments cannot be changed in a read-only location",
            ));
        }
        None
    }

    /// The "Edit comment…" command: the marked items, else the cursor item.
    pub(crate) fn edit_comment(&self) {
        if self.refuse_denied_action("edit-comment") {
            return;
        }
        let side = self.active();
        let entries = self.operation_entries(side);
        if entries.is_empty() {
            return;
        }
        self.edit_comment_for(side, entries, None);
    }

    /// Opens the comment dialog for `entries` of the panel on `side`. `saved`
    /// runs with the new text (`None`: cleared) once it is written.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn edit_comment_for(
        &self,
        side: Side,
        entries: Vec<Arc<Entry>>,
        saved: Option<Rc<dyn Fn(Option<String>)>>,
    ) -> adw::Dialog {
        let initial = shared_comment(self, side, &entries).unwrap_or_default();
        let (dialog, content) = crate::dialogs::dialog_defaults::form(
            &gettext("Edit comment"),
            None,
            crate::dialogs::dialog_defaults::FORM_WIDTH,
        );
        content.set_widget_name("comment-dialog");
        let subtitle = if let [entry] = entries.as_slice() {
            entry.name.to_string_lossy().into_owned()
        } else {
            // Translators: the dialog that edits the comment of several files
            // at once; {n} is how many items it changes.
            ngettext("{n} item", "{n} items", entries.len() as u64).fill(&[("n", &entries.len())])
        };
        let caption = gtk::Label::new(Some(&subtitle));
        caption.set_xalign(0.0);
        caption.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        caption.add_css_class("dim-label");
        caption.set_widget_name("comment-subject");
        content.append(&caption);

        let text = gtk::TextView::new();
        text.set_widget_name("comment-text");
        text.set_wrap_mode(gtk::WrapMode::WordChar);
        text.set_accepts_tab(false);
        text.set_top_margin(6);
        text.set_bottom_margin(6);
        text.set_left_margin(8);
        text.set_right_margin(8);
        text.buffer().set_text(&initial);
        text.update_property(&[gtk::accessible::Property::Label(&gettext("Comment"))]);
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_child(Some(&text));
        scroller.set_min_content_height(120);
        scroller.set_vexpand(true);
        scroller.add_css_class("card");
        content.append(&scroller);
        let hint = gtk::Label::new(Some(&gettext(
            "Press Ctrl+Enter to save. An empty comment removes it.",
        )));
        hint.set_xalign(0.0);
        hint.set_wrap(true);
        hint.add_css_class("dim-label");
        hint.add_css_class("caption");
        content.append(&hint);

        let row = crate::dialogs::dialog_defaults::button_row();
        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        let save = gtk::Button::with_label(&gettext("Save"));
        save.add_css_class("suggested-action");
        save.set_widget_name("comment-save");
        row.append(&cancel);
        row.append(&save);
        content.append(&row);
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &save);
        {
            let weak = dialog.downgrade();
            cancel.connect_clicked(move |_| {
                if let Some(dialog) = weak.upgrade() {
                    dialog.close();
                }
            });
        }
        // Enter writes a new line; Ctrl+Enter saves.
        let keys = gtk::EventControllerKey::new();
        {
            let save = save.downgrade();
            keys.connect_key_pressed(move |_, key, _, modifiers| {
                let enter = matches!(
                    key,
                    gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter | gtk::gdk::Key::ISO_Enter
                );
                if enter
                    && modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
                    && let Some(save) = save.upgrade()
                {
                    save.emit_clicked();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        text.add_controller(keys);

        let weak_window = self.downgrade();
        let weak_dialog = dialog.downgrade();
        let buffer = text.buffer();
        save.connect_clicked(move |_| {
            let (start, end) = buffer.bounds();
            let typed = buffer.text(&start, &end, false).to_string();
            let Some(dialog) = weak_dialog.upgrade() else {
                return;
            };
            dialog.close();
            // Nothing typed, nothing changed: the dialog showed an empty text
            // for items with different comments, which must stay.
            if descript::normalize(&typed) == descript::normalize(&initial) {
                return;
            }
            if let Some(window) = weak_window.upgrade() {
                window.save_comments(side, &entries, &typed, saved.clone());
            }
        });
        crate::dialogs::dialog_defaults::initial_focus(&dialog, &text);
        dialog.present(Some(self));
        dialog
    }

    /// Writes `typed` as the comment of `entries` off the main thread, then
    /// shows it (or the error).
    fn save_comments(
        &self,
        side: Side,
        entries: &[Arc<Entry>],
        typed: &str,
        saved: Option<Rc<dyn Fn(Option<String>)>>,
    ) {
        let comment = descript::normalize(typed);
        let (tab_id, location) = self.with_state(|state| {
            let tab = state.panel(side).active_tab();
            (tab.id, tab.location.clone())
        });
        let legacy = self.config_snapshot().comments.legacy_code_page();
        let registry = self.registry();
        let entries: Vec<Arc<Entry>> = entries.to_vec();
        let new_text = (!comment.is_empty()).then(|| comment.clone());
        let storage = storage();
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let job = {
                let location = location.clone();
                gio::spawn_blocking(move || {
                    write_comments(&registry, storage, legacy, &location, &entries, &comment)
                })
            };
            let outcome = job.await;
            let Some(window) = weak.upgrade() else {
                return;
            };
            match outcome {
                Ok(Ok(update)) => {
                    window.dispatch(Msg::SetComments {
                        side,
                        tab_id,
                        location,
                        comments: Some(update.comments),
                        covered: update.covered,
                    });
                    if let Some(saved) = saved {
                        saved(new_text);
                    }
                }
                Ok(Err(error)) => {
                    window.notify(crate::window::notice::Notice::new(
                        // Translators: {error} says why the comment could not be saved.
                        gettext("Could not save the comment: {error}").fill(&[("error", &error)]),
                    ));
                }
                Err(_) => eprintln!("lcmd: the comment writer panicked"),
            }
        });
    }
}

/// What a finished write tells the tab.
struct Update {
    comments: Arc<FolderComments>,
    covered: Option<Vec<String>>,
}

/// Writes `comment` (empty: clears) for `entries` and returns the comments the
/// tab should now show. Runs on a worker thread.
fn write_comments(
    registry: &lcmd_core::VfsRegistry,
    storage: CommentStorage,
    legacy: lcmd_core::code_page::CodePage,
    location: &Location,
    entries: &[Arc<Entry>],
    comment: &str,
) -> Result<Update, CommentError> {
    let cancel = CancelToken::default();
    match storage {
        CommentStorage::DescriptIon => {
            let vfs = registry.resolve(location);
            let store = DescriptStore::new(&*vfs, legacy);
            let changes: Vec<CommentChange> = entries
                .iter()
                .map(|entry| {
                    if comment.is_empty() {
                        CommentChange::clear(entry.name.clone())
                    } else {
                        CommentChange::set(entry.name.clone(), comment)
                    }
                })
                .collect();
            store.update(location, &changes, &cancel)?;
            // An entry of other case belongs to the file of that name when
            // the folder has one (`A.txt` and `a.txt`).
            let files = store.file_names(location, &cancel);
            Ok(Update {
                comments: Arc::new(
                    store
                        .read(location, &cancel)?
                        .among_files(&|name| files.contains(name)),
                ),
                covered: None,
            })
        }
        CommentStorage::Xattr => {
            let Location::Local(directory) = location else {
                return Err(CommentError::ReadOnly);
            };
            let mut names = Vec::new();
            for entry in entries {
                let Location::Local(path) = &entry.location else {
                    return Err(CommentError::ReadOnly);
                };
                xattr::write(path, (!comment.is_empty()).then_some(comment))
                    .map_err(|error| lcmd_core::VfsError::from_io(&path.display(), error))?;
                names.push(entry.name.clone());
            }
            Ok(Update {
                comments: Arc::new(xattr::read_names(directory, &names)),
                covered: Some(
                    names
                        .iter()
                        .filter_map(|name| name.to_str().map(str::to_owned))
                        .collect(),
                ),
            })
        }
    }
}

/// The Comment row of the Properties dialog needs the comment of its items.
pub(crate) fn properties_comment(
    window: &LcmdWindow,
    side: Side,
    entries: &[Entry],
) -> Option<String> {
    let first = entries.first()?;
    let arcs: Vec<Arc<Entry>> = entries.iter().cloned().map(Arc::new).collect();
    if entries.len() == 1 {
        comment_of(window, side, first)
    } else {
        shared_comment(window, side, &arcs)
    }
}

/// Remembered by the controller: what each tab's comments came from.
pub(crate) type Sources = RefCell<std::collections::HashMap<(Side, u64), Source>>;

#[cfg(test)]
mod plan_tests {
    use std::sync::Arc;

    use super::*;
    use lcmd_core::{Attrs, EntryKey, EntryKind, Listing};

    fn entry(name: &str, size: u64) -> Arc<Entry> {
        Arc::new(Entry {
            name: name.into(),
            location: Location::local(format!("/data/{name}")),
            kind: EntryKind::File,
            size: Some(size),
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: lcmd_core::Properties::default(),
        })
    }

    fn tab(names: &[(&str, u64)]) -> TabState {
        let mut tab = TabState::new(Location::local("/data"), 1);
        tab.load = lcmd_core::LoadState::Loaded { r#gen: 1 };
        tab.listing = Arc::new(Listing {
            location: tab.location.clone(),
            entries: names
                .iter()
                .map(|(name, size)| entry(name, *size))
                .collect(),
            generation: 1,
            complete: true,
        });
        tab
    }

    #[test]
    fn a_descript_ion_in_the_listing_is_read_once_and_again_when_it_changes() {
        let tab = tab(&[("a.txt", 1), ("DESCRIPT.ION", 40)]);
        let Plan::File(file, source) = plan(&tab, CommentStorage::DescriptIon, None, false) else {
            panic!("the file is read");
        };
        assert_eq!(file, Location::local("/data/DESCRIPT.ION"));
        assert_eq!(
            plan(&tab, CommentStorage::DescriptIon, Some(&source), false),
            Plan::Nothing
        );
        let changed = self::tab(&[("a.txt", 1), ("DESCRIPT.ION", 41)]);
        assert!(matches!(
            plan(&changed, CommentStorage::DescriptIon, Some(&source), false),
            Plan::File(..)
        ));
    }

    #[test]
    fn a_folder_without_the_file_forgets_its_comments() {
        let mut tab = tab(&[("a.txt", 1)]);
        assert_eq!(
            plan(&tab, CommentStorage::DescriptIon, None, false),
            Plan::Nothing
        );
        tab.comments = Some(Arc::new(FolderComments::from_pairs([(
            "a.txt".to_owned(),
            "x".to_owned(),
        )])));
        assert_eq!(
            plan(&tab, CommentStorage::DescriptIon, None, false),
            Plan::Clear
        );
    }

    #[test]
    fn archives_and_virtual_folders_have_no_comments() {
        let mut tab = tab(&[("descript.ion", 5)]);
        tab.location = Location::Virtual {
            id: "search".into(),
        };
        assert_eq!(
            plan(&tab, CommentStorage::DescriptIon, None, false),
            Plan::Nothing
        );
    }

    #[test]
    fn attributes_are_read_for_the_cursor_and_for_all_rows_only_when_wanted() {
        let mut tab = tab(&[("a.txt", 1), ("b.txt", 2), ("c.txt", 3)]);
        tab.cursor = Some(EntryKey {
            location: tab.location.clone(),
            name: "b.txt".into(),
        });
        assert_eq!(
            plan(&tab, CommentStorage::Xattr, None, false),
            Plan::Names(vec!["b.txt".into()])
        );
        let Plan::Names(all) = plan(&tab, CommentStorage::Xattr, None, true) else {
            panic!("names are read");
        };
        assert_eq!(all.len(), 3);
        let known = Source::Names(["a.txt", "b.txt"].map(OsString::from).into());
        assert_eq!(
            plan(&tab, CommentStorage::Xattr, Some(&known), true),
            Plan::Names(vec!["c.txt".into()])
        );
        assert_eq!(
            plan(&tab, CommentStorage::Xattr, Some(&known), false),
            Plan::Nothing
        );
    }
}
