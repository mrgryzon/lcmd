use std::sync::Arc;

use gtk::prelude::*;
use lcmd_core::vfs::archive::needs_content_probe;
use lcmd_core::{Entry, Location, Msg, Side, SortKey};

use super::LcmdWindow;
use super::archive_by_name;
use super::forced_archive;
use super::is_message_for_application;
use super::may_be_mailbox;
use super::needs_remote_probe;
use super::opens_as_archive;
use crate::i18n::{Fill, gettext};

impl LcmdWindow {
    pub fn show_places(&self) {
        self.controller().navigation.borrow()[self.active().index()].show_places();
    }

    pub fn show_places_for(&self, side: Side) {
        if crate::viewer::viewer_integration::quick_view_side(self) == Some(side) {
            crate::viewer::viewer_integration::toggle_panel_quick_view(self, side);
        }
        if !self.panel(side).is_mapped() {
            self.dispatch(Msg::SwitchActiveTo(side));
        }
        self.controller().navigation.borrow()[side.index()].show_places();
    }

    /// Bookmarks the active panel's folder (Ctrl+Shift+D) and opens Places to
    /// label it.
    pub fn add_bookmark(&self) {
        let side = self.active();
        if crate::viewer::viewer_integration::quick_view_side(self) == Some(side) {
            crate::viewer::viewer_integration::toggle_panel_quick_view(self, side);
        }
        if !self.panel(side).is_mapped() {
            self.dispatch(Msg::SwitchActiveTo(side));
        }
        self.controller().navigation.borrow()[side.index()].add_bookmark(self, side);
    }

    pub fn places_popover(&self) -> gtk::Popover {
        self.controller().navigation.borrow()[self.active().index()].places_popover()
    }

    #[cfg(test)]
    pub(crate) fn places_popover_for(&self, side: Side) -> gtk::Popover {
        self.controller().navigation.borrow()[side.index()].places_popover()
    }

    #[cfg(test)]
    pub(crate) fn history_popover_for(&self, side: Side) -> gtk::Popover {
        self.controller().navigation.borrow()[side.index()].history_popover()
    }

    /// Rebuilds the open Places list as an asynchronous update would.
    #[cfg(test)]
    pub(crate) fn rebuild_places_for(&self, side: Side) {
        self.controller().navigation.borrow()[side.index()].rebuild_places(self, side);
    }

    pub(crate) fn places_button_for(&self, side: Side) -> gtk::MenuButton {
        self.controller().navigation.borrow()[side.index()].places_button()
    }

    /// The key icon button of the path bar of `side`.
    #[cfg(test)]
    pub(crate) fn elevated_badge_button(&self, side: Side) -> gtk::Button {
        self.controller().navigation.borrow()[side.index()].elevated_badge_button()
    }

    /// Whether the path bar of `side` shows that its location is opened as
    /// administrator.
    #[cfg(test)]
    pub(crate) fn elevated_badge_shown(&self, side: Side) -> bool {
        self.controller().navigation.borrow()[side.index()].elevated_badge_shown()
    }

    /// Stops the path bar waiting for a typed address (the active panel's
    /// first); false when none waits.
    pub(crate) fn cancel_path_wait(&self) -> bool {
        let active = self.active();
        for side in [active, active.other()] {
            let cancelled =
                self.controller().navigation.borrow()[side.index()].cancel_wait(self, side);
            if cancelled {
                self.focus_active_panel();
                return true;
            }
        }
        false
    }

    pub fn path_entry(&self) -> gtk::Entry {
        self.controller().navigation.borrow()[self.active().index()].path_entry()
    }

    pub fn move_selection(&self, offset: i64, absolute: bool) {
        self.move_selection_with_focus(offset, absolute, true);
    }

    pub(crate) fn move_selection_in_quick_filter(&self, offset: i64) {
        self.move_selection_with_focus(offset, false, false);
    }

    pub(super) fn move_selection_with_focus(&self, offset: i64, absolute: bool, focus: bool) {
        let panel = self.panel(self.active());
        let selection = panel.selection();
        let count = selection.n_items();
        if count == 0 {
            return;
        }
        let current = if selection.selected() == gtk::INVALID_LIST_POSITION {
            0
        } else {
            i64::from(selection.selected())
        };
        let target = u32::try_from(
            if absolute { offset } else { current + offset }.clamp(0, i64::from(count - 1)),
        )
        .expect("clamped selection index");
        selection.set_selected(target);
        let flags = if focus {
            gtk::ListScrollFlags::FOCUS
        } else {
            gtk::ListScrollFlags::NONE
        };
        if panel.is_brief() {
            panel.grid().scroll_to(target, flags, None);
        } else {
            panel.view().scroll_to(target, None, flags, None);
        }
    }

    pub fn sort_by(&self, key: SortKey) {
        self.sort_panel_by(self.active(), key);
    }

    pub(crate) fn sort_panel_by(&self, side: Side, key: SortKey) {
        let mut sort = self
            .controller()
            .store
            .borrow()
            .state()
            .panel(side)
            .active_tab()
            .sort
            .clone();
        if sort.key == key {
            sort.ascending = !sort.ascending;
        } else {
            sort.key = key;
            sort.ascending = true;
        }
        self.dispatch(Msg::SetPanelSort { side, sort });
    }

    /// Menu selection of a sort column: a new column sorts ascending, while
    /// the already active column keeps its direction (the direction has its
    /// own menu items; repeating the sort shortcut still toggles it).
    pub(crate) fn select_panel_sort_key(&self, side: Side, key: SortKey) {
        let current = self
            .state_snapshot()
            .panel(side)
            .active_tab()
            .sort
            .key
            .clone();
        if current != key {
            self.sort_panel_by(side, key);
        }
    }

    pub(crate) fn set_panel_sort_order(&self, side: Side, ascending: bool) {
        let mut sort = self.state_snapshot().panel(side).active_tab().sort.clone();
        if sort.ascending != ascending {
            sort.ascending = ascending;
            self.dispatch(Msg::SetPanelSort { side, sort });
        }
    }

    pub fn quick_search(&self, character: char, reset: bool) {
        let query = if reset {
            String::new()
        } else {
            self.controller()
                .store
                .borrow()
                .state()
                .active_tab()
                .filter
                .quick_search
                .clone()
        };
        self.dispatch(Msg::QuickSearch(format!("{query}{character}")));
        // The dispatch only selects the match: without this a match outside
        // the view stays unseen, while the focus frame stays on the old row.
        let panel = self.panel(self.active());
        if !panel.shows_status_page() {
            panel.focus_cursor_row();
        }
    }

    pub fn open_quick_filter(&self) {
        let side = self.active();
        let state = self.state_snapshot();
        let filter = &state.panel(side).active_tab().filter.quick_filter;
        self.dispatch(Msg::SetQuickFilter {
            side,
            query: filter.query().to_owned(),
            mode: self.config_snapshot().general.quick_filter_mode,
        });
        self.panel(side).quick_filter_entry().grab_focus();
    }

    /// The "search" command: closes the active panel's quick filter when it
    /// is on (like Escape), otherwise opens it.
    pub fn toggle_quick_filter(&self) {
        let open = self
            .state_snapshot()
            .panel(self.active())
            .active_tab()
            .filter
            .quick_filter
            .enabled();
        if open {
            self.close_quick_filter();
        } else {
            self.open_quick_filter();
        }
    }

    /// Clears both persistent filters of `side` (the pattern filter of its
    /// active tab and the panel's quick filter); focus returns to the list.
    pub fn clear_filters(&self, side: Side) {
        self.dispatch(Msg::SwitchActiveTo(side));
        self.dispatch(Msg::DisableQuickFilter(side));
        self.dispatch(Msg::SetFilter(lcmd_core::Mask::default()));
        self.panel(side).focus_list();
    }

    /// Re-opens the filter of `side` for editing: the quick filter when it is
    /// the one narrowing the listing, otherwise the pattern dialog.
    pub(super) fn edit_filter(&self, side: Side) {
        self.dispatch(Msg::SwitchActiveTo(side));
        let quick = self
            .state_snapshot()
            .panel(side)
            .active_tab()
            .filter
            .quick_filter
            .clone();
        if quick.enabled() && !quick.query().is_empty() {
            self.open_quick_filter();
        } else {
            self.text_dialog("Filter by pattern", "filter");
        }
    }

    pub fn quick_filter_has_focus(&self) -> bool {
        let entry = self.panel(self.active()).quick_filter_entry();
        gtk::prelude::GtkWindowExt::focus(self)
            .is_some_and(|focus| focus == entry || focus.is_ancestor(&entry))
    }

    pub fn close_quick_filter(&self) {
        let side = self.active();
        self.dispatch(Msg::DisableQuickFilter(side));
        self.panel(side).focus_list();
    }

    /// Up, Down, Left or Right in the Brief and Thumbnails grid; `mark` is
    /// Shift: toggle the marks of the items the cursor leaves.
    pub(crate) fn move_in_grid(&self, movement: lcmd_core::grid_nav::GridMove, mark: bool) {
        let panel = self.panel(self.active());
        let selection = panel.selection();
        let count = selection.n_items() as usize;
        if count == 0 {
            return;
        }
        let current = if selection.selected() == gtk::INVALID_LIST_POSITION {
            0
        } else {
            selection.selected() as usize
        };
        let target =
            lcmd_core::grid_nav::grid_target(current, count, panel.grid_columns(), movement);
        if mark {
            self.toggle_marks_to(current, target);
        } else {
            self.move_selection(i64::try_from(target).unwrap_or(0), true);
        }
    }

    pub fn toggle_marks_and_move(&self, offset: i64) {
        let panel = self.panel(self.active());
        if panel.is_brief() {
            let movement = if offset < 0 {
                lcmd_core::grid_nav::GridMove::Up
            } else {
                lcmd_core::grid_nav::GridMove::Down
            };
            self.move_in_grid(movement, true);
            return;
        }
        let selection = panel.selection();
        let current = selection.selected();
        if current == gtk::INVALID_LIST_POSITION || selection.n_items() == 0 {
            return;
        }
        let target = u32::try_from(
            i64::from(current)
                .saturating_add(offset)
                .clamp(0, i64::from(selection.n_items() - 1)),
        )
        .expect("clamped selection index");
        self.toggle_marks_to(current as usize, target as usize);
    }

    /// Shift+Home, End, Page Up and Page Down: gives the items from the
    /// cursor to where `offset` leads (from the start of the list when
    /// `absolute`) the opposite of the first one's mark, as Total Commander
    /// does, and moves the cursor there.
    pub fn mark_and_jump(&self, offset: i64, absolute: bool) {
        let selection = self.panel(self.active()).selection();
        let count = selection.n_items() as usize;
        let current = selection.selected();
        if current == gtk::INVALID_LIST_POSITION || count == 0 {
            return;
        }
        let current = current as usize;
        let requested = if absolute {
            offset
        } else {
            i64::from(selection.selected()).saturating_add(offset)
        };
        let (range, target) = lcmd_core::grid_nav::jump_range(current, requested, count);
        let object = |index: usize| {
            selection
                .item(u32::try_from(index).ok()?)
                .and_downcast::<crate::panel::entry_object::EntryObject>()
                .filter(|object| object.entry().is_some())
        };
        // From the cursor on: the first item that has a mark to look at.
        let marked = if target < current {
            range.clone().rev().find_map(object)
        } else {
            range.clone().find_map(object)
        }
        .is_some_and(|first| !first.marked());
        let keys: Vec<_> = range
            .filter_map(|index| object(index)?.entry().map(|entry| entry.key()))
            .collect();
        if !keys.is_empty() {
            self.dispatch(Msg::MarkKeys {
                side: self.active(),
                keys,
                marked,
            });
        }
        if target != current {
            self.move_selection(i64::try_from(target).unwrap_or(0), true);
        }
    }

    /// Toggles the marks of the items the cursor leaves going from `current` to
    /// `target` (the cursor item alone when it cannot move) and moves it.
    pub(super) fn toggle_marks_to(&self, current: usize, target: usize) {
        let selection = self.panel(self.active()).selection();
        let keys: Vec<_> = lcmd_core::grid_nav::toggled_range(current, target)
            .filter_map(|index| {
                selection
                    .item(u32::try_from(index).ok()?)
                    .and_downcast::<crate::panel::entry_object::EntryObject>()
                    .and_then(|object| object.entry())
                    .map(|entry| entry.key())
            })
            .collect();
        self.dispatch(Msg::ToggleMarks {
            side: self.active(),
            keys,
        });
        if target != current {
            self.move_selection(i64::try_from(target).unwrap_or(0), true);
        }
    }

    /// Opens the select / unselect / filter pattern dialog (`action` is
    /// `"mark"`, `"unmark"` or `"filter"`).
    pub fn text_dialog(&self, _title: &str, action: &'static str) {
        if let Some(action) = crate::dialogs::pattern_dialog::PatternAction::from_name(action) {
            crate::dialogs::pattern_dialog::open(self, action);
        }
    }

    pub fn activate_selected(&self) {
        let panel = self.panel(self.active());
        if let Some(entry) = panel.selected_entry() {
            if crate::tools::usage_view::activate(self, &entry) {
                return;
            }
            if self.has_to_be_restored(&entry) {
                return;
            }
            if entry.is_dir_like() {
                self.dispatch(Msg::Navigate(entry.location.clone()));
            } else {
                self.look_for_folder(entry, Self::activate_non_folder);
            }
        } else if panel.selection().selected_item().is_some() {
            crate::tools::usage_view::go_parent(self);
        }
    }

    /// Whether `entry` is in a trash that only names its items (the Recycle
    /// Bin), so that it opens only after a restore; a notice says so.
    pub(crate) fn has_to_be_restored(&self, entry: &lcmd_core::Entry) -> bool {
        let closed = lcmd_core::trash::is_trash(&entry.location)
            && !self.registry().resolve(&entry.location).opens_items();
        if closed {
            self.notify(
                crate::window::notice::Notice::new(lcmd_core::trash::restore_first()).timeout(6),
            );
        }
        closed
    }

    /// Runs `then` with whether `entry`, which is not listed as a folder, is
    /// one (a listing can be out of date). A local file may be on a computer
    /// that is off, so it is looked at off the main thread; `None` when it
    /// does not answer. Whatever reads the file belongs in `then`. The answer
    /// is dropped when the user has gone elsewhere meanwhile.
    pub(crate) fn look_for_folder(
        &self,
        entry: Arc<Entry>,
        then: impl FnOnce(&Self, &Arc<Entry>, Option<bool>) + 'static,
    ) {
        let Location::Local(path) = &entry.location else {
            then(self, &entry, Some(false));
            return;
        };
        let path = path.clone();
        let side = self.active();
        let folder = self.location(side);
        let title = crate::launch::run_program::opening_title(&entry);
        crate::launch::slow_lookup::after_lookup(
            self,
            Some(format!("open {}", entry.location)),
            &title,
            move || {
                std::fs::metadata(path)
                    .ok()
                    .map(|metadata| metadata.is_dir())
            },
            move |window, found| {
                if window.active() == side && window.location(side) == folder {
                    then(window, &entry, found);
                }
            },
        );
    }

    /// The rest of Enter on an entry that is not listed as a folder; `is_dir`
    /// is the answer of [`Self::look_for_folder`].
    fn activate_non_folder(&self, entry: &Arc<Entry>, is_dir: Option<bool>) {
        let archives = self.config_snapshot().archives;
        let browse = archives.enabled
            && archives.enter_to_browse
            && !is_message_for_application(&self.registry().archives(), entry);
        match is_dir {
            Some(true) => self.dispatch(Msg::Navigate(entry.location.clone())),
            // No answer: only the name tells, as reading the file would block.
            // An archive is browsed, so that the panel says why.
            None if browse && archive_by_name(&self.registry().archives(), entry) => {
                self.open_archive(entry.location.clone());
            }
            // In administrator mode the helper may see what this process cannot.
            None if browse && self.registry().is_elevated() && self.needs_probe(entry) => {
                self.probe_remote_archive(entry.clone(), true);
            }
            None => crate::launch::run_program::activate(self, entry),
            Some(false) if entry.is_link() && lcmd_core::trash::is_trash(&entry.location) => {
                // The trash does not follow a link: there is nothing to open
                // here, and an application would look for it in vain.
                // Translators: {name} is the name of a symbolic link in the trash.
                self.notify(
                    crate::window::notice::Notice::new(
                        gettext(
                            "{name} is a link. Restore it or copy it out of the trash to open it.",
                        )
                        .fill(&[(
                            "name",
                            &lcmd_core::shown_name(&entry.name.to_string_lossy()),
                        )]),
                    )
                    .timeout(6),
                );
            }
            Some(false) if browse && opens_as_archive(&self.registry().archives(), entry) => {
                self.open_archive(entry.location.clone());
            }
            Some(false) if browse && self.needs_probe(entry) => {
                self.probe_remote_archive(entry.clone(), true);
            }
            Some(false) => self.activate_file(entry),
        }
    }

    /// Enter on a file that is not browsed like a folder: runs it or opens it
    /// with its default application.
    pub(super) fn activate_file(&self, entry: &lcmd_core::Entry) {
        if crate::elevate::refuse_unreadable(self, entry) {
            // Said why in a notice (with "Open as administrator").
        } else {
            crate::launch::run_program::activate(self, entry);
        }
    }

    /// Whether [`Self::probe_remote_archive`] has to look at `entry`, for which
    /// [`opens_as_archive`] is false ([`needs_remote_probe`]). In administrator mode also
    /// at a local file that may be a mailbox: this process may not read it.
    pub(crate) fn needs_probe(&self, entry: &Entry) -> bool {
        needs_remote_probe(entry)
            || self.registry().is_elevated()
                && matches!(entry.location, Location::Local(_))
                && may_be_mailbox(entry)
    }

    /// Decides by content whether the remote file `entry` (a name that needs
    /// it: `.img`, …) is a disc or disk image, reading its first bytes through
    /// GIO off the main thread, or whether a file on a server or in an archive is
    /// a message (for Right) or a mailbox, and then browses it like a folder. Otherwise
    /// `open_otherwise` has Enter go on as for any file (default application);
    /// a file that cannot be read is browsed, so that the panel says why, unless it is
    /// only without an ending, as mailboxes are.
    pub(crate) fn probe_remote_archive(
        &self,
        entry: std::sync::Arc<lcmd_core::Entry>,
        open_otherwise: bool,
    ) {
        let weak = self.downgrade();
        let archives = self.registry().archives();
        let mailbox = may_be_mailbox(&entry);
        glib::spawn_future_local(async move {
            let location = entry.location.clone();
            let name = entry.name.to_string_lossy().into_owned();
            let unreadable = !mailbox || needs_content_probe(&name);
            let probed = gio::spawn_blocking(move || {
                if mailbox {
                    archives.is_mailbox(&location, &lcmd_core::CancelToken::default())
                } else if matches!(location, Location::Archive { .. }) {
                    archives.is_message(&location, &lcmd_core::CancelToken::default())
                } else {
                    lcmd_gio::vfs::probe_archive(&location, &name)
                }
            })
            .await;
            let Some(window) = weak.upgrade() else {
                return;
            };
            // A failed read (or a panicked worker) is browsed, like an
            // unreadable local image.
            if probed.map_or(unreadable, |result| result.unwrap_or(unreadable)) {
                window.open_archive(entry.location.clone());
            } else if open_otherwise {
                window.activate_file(&entry);
            }
        });
    }

    /// Opens the item under the cursor like any document, without running it
    /// even when it is a program.
    pub(crate) fn open_as_document(&self) {
        if let Some(entry) = self.panel(self.active()).selected_entry() {
            self.interactions().open_default(&entry);
        }
    }

    /// The "Browse inside" command (Ctrl+PgDn by default): browses the file
    /// under the cursor as an archive whatever its name, so also a
    /// self-extracting archive (a program, which Enter runs) or an archive with
    /// an unusual name; the archive layer recognises it by content. A file
    /// nothing recognises is not opened: a notice says so.
    pub(crate) fn enter_archive(&self) {
        let panel = self.panel(self.active());
        let Some(entry) = panel.selected_entry() else {
            return;
        };
        if self.has_to_be_restored(&entry) {
            // Said in a notice.
        } else if entry.is_dir_like() {
            self.dispatch(Msg::Navigate(entry.location.clone()));
        } else if !self.config_snapshot().archives.enabled {
            // Archive support is off: nothing to browse.
        } else {
            self.look_inside(&entry);
        }
    }

    /// Browses the file `entry` if it is an archive or disk image. Telling,
    /// and finding the first volume of a set, reads the disk, off the main
    /// thread: it may be on a computer that is off.
    fn look_inside(&self, entry: &Arc<Entry>) {
        let side = self.active();
        let folder = self.location(side);
        let title = crate::launch::run_program::opening_title(entry);
        let archives = self.registry().archives();
        let entry = entry.clone();
        crate::launch::slow_lookup::after_lookup(
            self,
            Some(format!("browse {}", entry.location)),
            &title,
            move || {
                let found = if opens_as_archive(&archives, &entry) {
                    Some(true)
                } else {
                    // A file that cannot be read is opened, too: the panel
                    // then says why.
                    forced_archive(&entry).then(|| {
                        archives
                            .recognises(&entry.location, &lcmd_core::CancelToken::default())
                            .unwrap_or(true)
                    })
                };
                found.map(|found| found.then(|| main_volume(entry.location.clone())))
            },
            move |window, found| {
                if window.active() != side || window.location(side) != folder {
                    return;
                }
                match found {
                    Some(Some(container)) => window.browse(container),
                    Some(None) => window.notify(crate::window::notice::Notice::new(gettext(
                        "Not an archive or disk image",
                    ))),
                    None => {}
                }
            },
        );
    }

    /// Whether `entry` is a file lcmd browses like a folder and archive support is on.
    pub(crate) fn opens_as_archive(&self, entry: &lcmd_core::Entry) -> bool {
        self.config_snapshot().archives.enabled
            && opens_as_archive(&self.registry().archives(), entry)
    }

    /// Browses the archive `container`; a later volume of a multipart archive
    /// opens the whole set, through its main volume.
    pub(crate) fn open_archive(&self, container: Location) {
        self.browse(main_volume(container));
    }

    /// Shows the root of the archive `container` in the active panel.
    fn browse(&self, container: Location) {
        self.dispatch(Msg::Navigate(Location::Archive {
            container: Box::new(container),
            inner: lcmd_core::location::ArchivePath(std::path::PathBuf::new()),
        }));
    }
}

/// The first volume of the multipart archive `container` belongs to, else
/// `container` itself. Looks at its folder.
fn main_volume(container: Location) -> Location {
    match &container {
        Location::Local(path) => {
            lcmd_core::vfs::archive::volumes::main_volume(path).map_or(container, Location::Local)
        }
        _ => container,
    }
}
