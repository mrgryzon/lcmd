use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::clipboard_files::{FileSelection, already_in, file_selection};
use lcmd_core::{Entry, Location, Side};

#[cfg(test)]
use super::drops::{DropKeys, DroppedFiles};
#[cfg(not(windows))]
use super::gnome_copied_files;
#[cfg(windows)]
use super::windows_clipboard;
use super::{Interactions, KDE_CUT_SELECTION, parse_clipboard_uris};
use crate::i18n::{Fill, gettext, ngettext};

/// Marks a clipboard or drag that holds [`InternalFiles`]. Its data says
/// nothing (no names, no URIs): it only makes the selection non-empty for other
/// programs and clipboard managers.
const INTERNAL_FILES_MIME: &str = "application/x-lcmd-files";

/// Files other programs cannot get (archive members, files on servers), on the
/// clipboard or dragged within lcmd. GDK hands the value to readers in this
/// process as it is, without serialising it.
#[derive(Clone, Debug, glib::Boxed)]
#[boxed_type(name = "LcmdInternalFiles")]
pub(super) struct InternalFiles {
    locations: Vec<Location>,
    cut: bool,
}

impl InternalFiles {
    pub(super) fn into_locations(self) -> Vec<Location> {
        self.locations
    }

    fn provider(self) -> gtk::gdk::ContentProvider {
        gtk::gdk::ContentProvider::new_union(&[
            gtk::gdk::ContentProvider::for_value(&self.to_value()),
            gtk::gdk::ContentProvider::for_bytes(
                INTERNAL_FILES_MIME,
                &glib::Bytes::from_static(b"1"),
            ),
        ])
    }

    fn from_provider(provider: &gtk::gdk::ContentProvider) -> Option<Self> {
        provider
            .value(Self::static_type())
            .ok()
            .and_then(|value| value.get::<Self>().ok())
    }

    /// The files lcmd itself has put on the clipboard, if it still owns it.
    fn on_clipboard() -> Option<Self> {
        let content = gtk::gdk::Display::default()?.clipboard().content()?;
        Self::from_provider(&content)
    }
}

impl Interactions {
    pub(super) fn copy_to_clipboard(&self, cut: bool) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let entries = window.operation_entries(window.active());
        let selection = file_selection(entries.iter().map(|entry| &entry.location));
        let result: Result<(), String> = match selection {
            FileSelection::Nothing => {
                let message = if cut {
                    gettext("Nothing to cut. The clipboard is unchanged")
                } else {
                    gettext("Nothing to copy. The clipboard is unchanged")
                };
                window.notify(crate::window::notice::Notice::new(message).high());
                return;
            }
            FileSelection::Local(paths) => Self::set_clipboard_files(&paths, cut),
            FileSelection::Internal(locations) => {
                let count = locations.len() as u64;
                let result = Self::set_clipboard_internal(InternalFiles { locations, cut })
                    .map_err(|error| error.to_string());
                if result.is_ok() {
                    let message = if cut {
                        // Translators: toast after Ctrl+X on files in archives or on servers.
                        ngettext(
                            "Cut 1 item. It can be pasted only in lcmd",
                            "Cut {n} items. They can be pasted only in lcmd",
                            count,
                        )
                    } else {
                        // Translators: toast after Ctrl+C on files in archives or on servers.
                        ngettext(
                            "Copied 1 item. It can be pasted only in lcmd",
                            "Copied {n} items. They can be pasted only in lcmd",
                            count,
                        )
                    };
                    window.notify(crate::window::notice::Notice::new(message).high());
                }
                result
            }
        };
        if let Err(error) = result {
            self.show_error(
                &gettext("Could not update clipboard: {error}").fill(&[("error", &error)]),
            );
        }
    }

    fn set_clipboard_internal(files: InternalFiles) -> Result<(), glib::BoolError> {
        let Some(display) = gtk::gdk::Display::default() else {
            return Err(glib::bool_error!("No display"));
        };
        #[cfg(windows)]
        windows_clipboard::forget_own_files();
        display.clipboard().set_content(Some(&files.provider()))
    }

    /// "Copy names" and "Copy full paths": the marked items, else the cursor item,
    /// one per line, as text.
    pub(super) fn copy_text(&self, kind: lcmd_core::clipboard_text::TextKind) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let entries = window.operation_entries(window.active());
        let (text, count) =
            lcmd_core::clipboard_text::entries_text(entries.iter().map(AsRef::as_ref), kind);
        if count == 0 {
            return;
        }
        Self::set_clipboard_text(&text);
        let message = match kind {
            lcmd_core::clipboard_text::TextKind::Names => {
                ngettext("Copied 1 name", "Copied {n} names", count as u64)
            }
            lcmd_core::clipboard_text::TextKind::Paths => {
                ngettext("Copied 1 path", "Copied {n} paths", count as u64)
            }
        };
        // High: replaces the toast of an earlier copy instead of queueing behind it.
        window.notify(crate::window::notice::Notice::new(message).high());
    }

    /// Puts local files on the clipboard for Explorer and other programs.
    #[cfg(windows)]
    pub(super) fn set_clipboard_files(paths: &[PathBuf], cut: bool) -> Result<(), String> {
        windows_clipboard::write(paths, cut)
    }

    #[cfg(not(windows))]
    pub(super) fn set_clipboard_files(paths: &[PathBuf], cut: bool) -> Result<(), String> {
        let Some(display) = gtk::gdk::Display::default() else {
            return Err("No display".to_owned());
        };
        let files: Vec<_> = paths.iter().map(gio::File::for_path).collect();
        let file_list = gtk::gdk::FileList::from_array(&files);
        let file_provider = gtk::gdk::ContentProvider::for_value(&file_list.to_value());
        let uris = files
            .iter()
            .map(|file| file.uri().to_string())
            .collect::<Vec<_>>();
        let uri_data = format!("{}\r\n", uris.join("\r\n"));
        let uri_provider = gtk::gdk::ContentProvider::for_bytes(
            "text/uri-list",
            &glib::Bytes::from_owned(uri_data.into_bytes()),
        );
        let content = gnome_copied_files(&uris, cut);
        let special_provider = gtk::gdk::ContentProvider::for_bytes(
            "x-special/gnome-copied-files",
            &glib::Bytes::from_owned(content.into_bytes()),
        );
        // Dolphin and other KDE applications mark a cut with this format.
        let kde_provider = gtk::gdk::ContentProvider::for_bytes(
            KDE_CUT_SELECTION,
            &glib::Bytes::from_static(if cut { b"1" } else { b"0" }),
        );
        let provider = gtk::gdk::ContentProvider::new_union(&[
            file_provider,
            uri_provider,
            special_provider,
            kde_provider,
        ]);
        display
            .clipboard()
            .set_content(Some(&provider))
            .map_err(|error| error.to_string())
    }

    pub(super) fn set_clipboard_text(text: &str) {
        #[cfg(windows)]
        windows_clipboard::forget_own_files();
        if let Some(display) = gtk::gdk::Display::default() {
            display.clipboard().set_text(text);
        }
    }

    /// Whether Paste has something to do: files, or text or an image that
    /// becomes a new file ([`crate::operations::paste_content`]).
    pub(super) fn clipboard_pastable() -> bool {
        #[cfg(windows)]
        if windows_clipboard::has_files() {
            return true;
        }
        gtk::gdk::Display::default().is_some_and(|display| {
            let formats = display.clipboard().formats();
            formats.contains_type(gtk::gdk::FileList::static_type())
                || formats.contains_type(InternalFiles::static_type())
                || crate::operations::paste_content::clipboard_has_content(&formats)
        })
    }

    pub(super) fn paste(&self) {
        self.paste_into(None);
    }

    /// Paste the clipboard files into `target`, by default the active panel's
    /// folder.
    pub(super) fn paste_into(&self, target: Option<Location>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        // A file list lcmd wrote is newer than files GDK may not have
        // replaced yet; otherwise GDK empties the clipboard before it keeps
        // [`InternalFiles`] there.
        #[cfg(windows)]
        if windows_clipboard::has_files()
            && (windows_clipboard::holds_own_files() || InternalFiles::on_clipboard().is_none())
        {
            self.paste_windows_files(window.active(), target);
            return;
        }
        if let Some(mut files) = InternalFiles::on_clipboard() {
            if files.cut {
                self.leave_cut_in_place(&mut files.locations, window.active(), target.as_ref());
            }
            self.submit_internal(files.locations, window.active(), files.cut, target);
            return;
        }
        self.paste_read(&["x-special/gnome-copied-files"], window.active(), target);
    }

    /// Pastes the file list of the Windows clipboard, read away from the main
    /// thread: the program that owns it may take its time to hand it over. A
    /// cut is moved, and the clipboard emptied when the move has succeeded.
    #[cfg(windows)]
    fn paste_windows_files(&self, side: Side, target: Option<Location>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let target = target.unwrap_or_else(|| window.location(side));
        let weak = Rc::downgrade(window.interactions());
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(windows_clipboard::read).await;
            let Some(interactions) = weak.upgrade() else {
                return;
            };
            let Some(window) = interactions.window.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(Some(files))) => {
                    let mut sources: Vec<_> =
                        files.paths.into_iter().map(Location::local).collect();
                    if files.moving {
                        interactions.leave_cut_in_place(&mut sources, side, Some(&target));
                        let sequence = files.sequence;
                        window
                            .operations()
                            .after_next_success(Some(Box::new(move || {
                                windows_clipboard::empty_if_unchanged(sequence);
                            })));
                    }
                    interactions.submit_internal(sources, side, files.moving, Some(target));
                    // Not for a later job when this paste was refused.
                    window.operations().after_next_success(None);
                }
                // Replaced meanwhile: whatever is there now.
                Ok(Ok(None)) => interactions.read_file_list(side, Some(target)),
                Ok(Err(message)) => interactions.show_error(&message),
                Err(_) => {}
            }
        });
    }

    /// Read the clipboard as one of `mimes`. The GNOME format is asked for on
    /// its own first: offered together with `text/uri-list`, GDK may hand out
    /// the plain list for our own clipboard, which loses "cut" (a move would
    /// become a copy).
    pub(super) fn paste_read(
        &self,
        mimes: &'static [&'static str],
        side: Side,
        target: Option<Location>,
    ) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let Some(display) = gtk::gdk::Display::default() else {
            return;
        };
        let weak = Rc::downgrade(window.interactions());
        display.clipboard().read_async(
            mimes,
            glib::Priority::DEFAULT,
            None::<&gio::Cancellable>,
            move |result| match result {
                Ok((stream, mime_type)) => {
                    let weak = weak.clone();
                    let target = target.clone();
                    stream.read_bytes_async(
                        16 * 1024 * 1024,
                        glib::Priority::DEFAULT,
                        None::<&gio::Cancellable>,
                        move |result| {
                            let Some(interactions) = weak.upgrade() else {
                                return;
                            };
                            let Ok(bytes) = result else {
                                interactions.read_file_list(side, target.clone());
                                return;
                            };
                            let data = String::from_utf8_lossy(bytes.as_ref());
                            let (paths, moving) = parse_clipboard_uris(&data, mime_type.as_str());
                            if paths.is_empty() {
                                interactions.read_file_list(side, target.clone());
                            } else if mime_type.as_str() == "text/uri-list" {
                                // A plain list: KDE marks a cut separately.
                                interactions.read_kde_cut(paths, side, target);
                            } else {
                                let mut sources: Vec<_> =
                                    paths.into_iter().map(Location::local).collect();
                                if moving {
                                    interactions.leave_cut_in_place(
                                        &mut sources,
                                        side,
                                        target.as_ref(),
                                    );
                                }
                                interactions.submit_drop_to(sources, side, moving, target);
                            }
                        },
                    );
                }
                Err(_) => {
                    if let Some(interactions) = weak.upgrade() {
                        if mimes[0] == "x-special/gnome-copied-files" {
                            interactions.paste_read(&["text/uri-list"], side, target.clone());
                        } else {
                            interactions.read_file_list(side, target.clone());
                        }
                    }
                }
            },
        );
    }

    /// Submits `paths` from a plain `text/uri-list` clipboard; a move when
    /// the KDE cut marker says so.
    pub(super) fn read_kde_cut(&self, paths: Vec<PathBuf>, side: Side, target: Option<Location>) {
        let weak = self.window.clone();
        let submit = move |moving: bool| {
            if let Some(window) = weak.upgrade() {
                let mut sources: Vec<_> = paths.into_iter().map(Location::local).collect();
                if moving {
                    window
                        .interactions()
                        .leave_cut_in_place(&mut sources, side, target.as_ref());
                }
                window
                    .interactions()
                    .submit_drop_to(sources, side, moving, target);
            }
        };
        let Some(display) = gtk::gdk::Display::default() else {
            return submit(false);
        };
        if !display
            .clipboard()
            .formats()
            .contain_mime_type(KDE_CUT_SELECTION)
        {
            return submit(false);
        }
        display.clipboard().read_async(
            &[KDE_CUT_SELECTION],
            glib::Priority::DEFAULT,
            None::<&gio::Cancellable>,
            move |result| {
                let Ok((stream, _)) = result else {
                    return submit(false);
                };
                stream.read_bytes_async(
                    16,
                    glib::Priority::DEFAULT,
                    None::<&gio::Cancellable>,
                    move |result| {
                        submit(result.is_ok_and(|bytes| bytes.as_ref().starts_with(b"1")));
                    },
                );
            },
        );
    }

    pub(super) fn read_file_list(&self, side: Side, target: Option<Location>) {
        let Some(display) = gtk::gdk::Display::default() else {
            return;
        };
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let weak = Rc::downgrade(window.interactions());
        display.clipboard().read_value_async(
            gtk::gdk::FileList::static_type(),
            glib::Priority::DEFAULT,
            None::<&gio::Cancellable>,
            move |result| {
                let Some(interactions) = weak.upgrade() else {
                    return;
                };
                let files = result
                    .ok()
                    .and_then(|value| value.get::<gtk::gdk::FileList>().ok());
                let Some(files) = files else {
                    // No files: text or an image becomes a new file.
                    if let Some(window) = interactions.window.upgrade() {
                        crate::operations::paste_content::paste_content(&window, side, target);
                    }
                    return;
                };
                let sources: Vec<_> = files
                    .files()
                    .into_iter()
                    .filter_map(|file| file.path().map(Location::local))
                    .collect();
                if sources.is_empty() {
                    if let Some(window) = interactions.window.upgrade() {
                        crate::operations::paste_content::paste_content(&window, side, target);
                    }
                    return;
                }
                interactions.submit_drop_to(sources, side, false, target);
            },
        );
    }

    pub(crate) fn drag_content(&self, side: Side) -> Option<gtk::gdk::ContentProvider> {
        let window = self.window.upgrade()?;
        let entries = window.drag_entries(side);
        match file_selection(entries.iter().map(|entry| &entry.location)) {
            FileSelection::Nothing => None,
            FileSelection::Local(paths) => {
                let content = Self::content_for_paths(&paths)?;
                #[cfg(windows)]
                let content = Self::with_shell_files(&window, content, paths);
                Some(content)
            }
            FileSelection::Internal(locations) => {
                let message = ngettext(
                    "This item can be dropped only in lcmd",
                    "These {n} items can be dropped only in lcmd",
                    locations.len() as u64,
                );
                window.notify(crate::window::notice::Notice::new(message).high());
                Some(
                    InternalFiles {
                        locations,
                        cut: false,
                    }
                    .provider(),
                )
            }
        }
    }

    /// `content` of a drag of `paths`, also in the format Explorer takes.
    #[cfg(windows)]
    fn with_shell_files(
        window: &crate::window::LcmdWindow,
        content: gtk::gdk::ContentProvider,
        paths: Vec<PathBuf>,
    ) -> gtk::gdk::ContentProvider {
        let weak = window.downgrade();
        let shell = super::windows_drag::provider(paths, move |path| {
            if let Some(window) = weak.upgrade() {
                let message = gettext(
                    // Translators: a drag from lcmd to Windows Explorer.
                    "Nothing was handed over: Windows cannot take “{path}” from a drag",
                )
                .fill(&[("path", &path)]);
                window.notify(crate::window::notice::Notice::new(message).high());
            }
        });
        gtk::gdk::ContentProvider::new_union(&[content, shell])
    }

    /// Whether Paste is offered for what the clipboard holds.
    #[cfg(all(test, windows))]
    pub(crate) fn test_clipboard_pastable() -> bool {
        Self::clipboard_pastable()
    }

    /// Puts `locations` on the clipboard as a selection of files other
    /// programs cannot get (for mixtures the panels cannot easily select).
    #[cfg(test)]
    pub(crate) fn test_set_internal_clipboard(locations: Vec<Location>, cut: bool) {
        Self::set_clipboard_internal(InternalFiles { locations, cut }).expect("clipboard");
    }

    /// The content dragging the items of `side` offers.
    #[cfg(all(test, windows))]
    pub(crate) fn test_drag_content(&self, side: Side) -> Option<gtk::gdk::ContentProvider> {
        self.drag_content(side)
    }

    /// The files dragging the items of `side` carries (what a drop target gets).
    #[cfg(test)]
    pub(crate) fn test_drag_files(&self, side: Side) -> Vec<PathBuf> {
        let Some(provider) = self.drag_content(side) else {
            return Vec::new();
        };
        provider
            .value(gtk::gdk::FileList::static_type())
            .ok()
            .and_then(|value| value.get::<gtk::gdk::FileList>().ok())
            .map(|files| {
                files
                    .files()
                    .into_iter()
                    .filter_map(|file| file.path())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Drops `paths` on `side` as if they were dragged there (Ctrl: copy).
    #[cfg(test)]
    pub(crate) fn test_drop_paths(
        &self,
        side: Side,
        paths: Vec<PathBuf>,
        modifiers: gtk::gdk::ModifierType,
    ) {
        self.drop_files(
            side,
            DroppedFiles::Local(paths),
            DropKeys::pressed(modifiers),
        );
    }

    /// Drags the items of `source` and drops them on `side` of `target`, as
    /// the drag and the drop target of the panels do where lcmd reads the keys.
    #[cfg(test)]
    pub(crate) fn test_drag_and_drop(
        &self,
        source: Side,
        target: &Interactions,
        side: Side,
        modifiers: gtk::gdk::ModifierType,
    ) -> bool {
        self.test_drag_with(source, target, side, DropKeys::pressed(modifiers))
    }

    /// The same with the action a Wayland compositor selected.
    #[cfg(test)]
    pub(crate) fn test_drag_and_drop_selected(
        &self,
        source: Side,
        target: &Interactions,
        side: Side,
        selected: gtk::gdk::DragAction,
    ) -> bool {
        self.test_drag_with(source, target, side, DropKeys::selected(selected))
    }

    #[cfg(test)]
    fn test_drag_with(
        &self,
        source: Side,
        target: &Interactions,
        side: Side,
        keys: DropKeys,
    ) -> bool {
        let files = self
            .drag_content(source)
            .and_then(|provider| DroppedFiles::from_provider(&provider));
        let Some(files) = files else {
            return false;
        };
        target.drop_files(side, files, keys);
        true
    }

    pub(super) fn content_for_paths(paths: &[PathBuf]) -> Option<gtk::gdk::ContentProvider> {
        if paths.is_empty() {
            return None;
        }
        let files: Vec<_> = paths.iter().map(gio::File::for_path).collect();
        let file_list = gtk::gdk::FileList::from_array(&files);
        let file_provider = gtk::gdk::ContentProvider::for_value(&file_list.to_value());
        let uri_data = format!(
            "{}\r\n",
            files
                .iter()
                .map(|file| file.uri().to_string())
                .collect::<Vec<_>>()
                .join("\r\n")
        );
        let uri_provider = gtk::gdk::ContentProvider::for_bytes(
            "text/uri-list",
            &glib::Bytes::from_owned(uri_data.into_bytes()),
        );
        Some(gtk::gdk::ContentProvider::new_union(&[
            file_provider,
            uri_provider,
        ]))
    }

    /// Starts the copy or move of [`InternalFiles`] into `target` (by default
    /// the folder of `side`). Moving items into the folder they are in does
    /// nothing.
    pub(super) fn submit_internal(
        &self,
        mut sources: Vec<Location>,
        side: Side,
        moving: bool,
        target: Option<Location>,
    ) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let target = target.unwrap_or_else(|| window.location(side));
        if moving {
            sources.retain(|source| !already_in(source, &target));
            // Refused before a job starts, as Move (F6) is. A move into an
            // archive that is rewritten as a whole is refused for that instead.
            let into_archive = matches!(target, Location::Archive { .. })
                && !window.operations().changed_in_place(side);
            if !into_archive
                && let Some(denial) =
                    crate::operations::policy_ui::move_away_denial(&window.registry(), &sources)
            {
                window.show_denial(&denial);
                return;
            }
        }
        self.submit_drop_to(sources, side, moving, Some(target));
    }

    /// Takes out of a cut what is in the folder it is pasted into: it stays,
    /// and a notice says so.
    fn leave_cut_in_place(
        &self,
        sources: &mut Vec<Location>,
        side: Side,
        target: Option<&Location>,
    ) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let target = target.cloned().unwrap_or_else(|| window.location(side));
        let before = sources.len();
        sources.retain(|source| !already_in(source, &target));
        let there = (before - sources.len()) as u64;
        if there > 0 {
            let message = ngettext(
                "1 item is already in this folder",
                "{n} items are already in this folder",
                there,
            );
            window.notify(crate::window::notice::Notice::new(message).high());
        }
    }

    pub(super) fn submit_drop_to(
        &self,
        mut sources: Vec<Location>,
        side: Side,
        moving: bool,
        target: Option<Location>,
    ) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let target = target.unwrap_or_else(|| window.location(side));
        // A drag dropped back where it came from moves nothing.
        if moving {
            sources.retain(|source| !already_in(source, &target));
        }
        window
            .operations()
            .transfer_locations(sources, target, moving, side);
    }

    /// Opens the properties editor for the active panel's items (the marked
    /// ones, else the cursor item) on `page`.
    pub(crate) fn open_properties(&self, page: crate::properties::Page) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        let entries: Vec<Entry> = window
            .operation_entries(side)
            .iter()
            .map(|entry| (**entry).clone())
            .collect();
        crate::properties::open(&window, entries, side, page);
    }

    pub(super) fn show_error(&self, message: &str) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        window.notify(crate::window::notice::Notice::new(message));
    }
}
