//! The user's bookmarks in the Places popup: a "Bookmarks" section with one
//! row per bookmark and an "Add current folder…" row.
//!
//! A bookmark row opens its location. Its label is edited inline (F2 or the
//! pencil button) and Delete or the trash button removes it at once, with a
//! toast in the popup that offers Undo; Ctrl+Up and Ctrl+Down reorder it. The buttons only
//! appear while the row is hovered or focused and are not focus stops
//! themselves, so Up and Down visit exactly one stop per row.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::places::{self, BookmarkError};
use lcmd_core::removal;
use lcmd_core::{BookmarkConfig, Location, Msg, Side};

use crate::i18n::{Fill, gettext};
use crate::places::navigation::{heading_row, place_row};
use crate::window::LcmdWindow;

/// What to focus once the list has been rebuilt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Focus {
    /// The row of the bookmark at this index.
    Bookmark(usize),
    /// The label editor of the bookmark at this index.
    Edit(usize),
    /// The "Add current folder…" row.
    Add,
}

/// Everything a bookmark row needs to change the list it is part of. Holds
/// weak references only: the rows own the closures that own this.
#[derive(Clone)]
pub(crate) struct Ctx {
    window: glib::WeakRef<LcmdWindow>,
    side: Side,
    list: glib::WeakRef<gtk::ListBox>,
    popover: glib::WeakRef<gtk::Popover>,
}

/// The rows of the section, for focusing after a rebuild.
pub(crate) struct SectionRows {
    bookmarks: Vec<gtk::ListBoxRow>,
    add: gtk::ListBoxRow,
}

impl Ctx {
    pub(crate) fn new(
        window: &LcmdWindow,
        side: Side,
        list: &gtk::ListBox,
        popover: &gtk::Popover,
    ) -> Self {
        Self {
            window: window.downgrade(),
            side,
            list: list.downgrade(),
            popover: popover.downgrade(),
        }
    }

    /// Rebuilds the whole popup list, then focuses `focus`.
    pub(crate) fn refresh(&self, focus: Focus) {
        if let (Some(window), Some(list), Some(popover)) = (
            self.window.upgrade(),
            self.list.upgrade(),
            self.popover.upgrade(),
        ) {
            crate::places::navigation::populate_places(
                &window,
                self.side,
                &list,
                &popover,
                Some(focus),
            );
        }
    }

    /// Lists a bookmark again, and focuses it, when its removal is undone
    /// while the popup is open.
    pub(crate) fn follow_undo(&self) {
        let ctx = self.clone();
        crate::window::removal::on_undone(move |_, removal, restored| {
            let Some(popover) = ctx.popover.upgrade() else {
                return false;
            };
            if popover.is_visible() && matches!(removal.item, removal::Removed::Bookmark(_)) {
                ctx.refresh(Focus::Bookmark(restored.index));
            }
            true
        });
    }

    fn bookmarks(&self) -> Vec<BookmarkConfig> {
        self.window
            .upgrade()
            .map(|window| window.config_snapshot().places.bookmarks)
            .unwrap_or_default()
    }

    /// Stores the list; reports a failure in a toast.
    fn save(&self, bookmarks: &[BookmarkConfig]) -> bool {
        let Some(window) = self.window.upgrade() else {
            return false;
        };
        match window.save_config_setting("places.bookmarks", &bookmarks.to_vec()) {
            Ok(()) => true,
            Err(error) => {
                window.show_setting_error(
                    &gettext("Could not save bookmarks: {error}").fill(&[("error", &error)]),
                );
                false
            }
        }
    }

    fn popdown(&self) {
        if let Some(popover) = self.popover.upgrade() {
            popover.popdown();
        }
    }
}

/// Bookmarks the current folder of `side`. Returns what to focus in the
/// Places list, or `None` (after telling the user) when it cannot be added.
pub(crate) fn add_current(window: &LcmdWindow, side: Side) -> Option<Focus> {
    let Some(text) = places::location_text(&window.location(side)) else {
        window.show_setting_error(&gettext(
            "Only local folders and remote locations can be bookmarked",
        ));
        return None;
    };
    let mut bookmarks = window.config_snapshot().places.bookmarks;
    let focus = match places::add(&mut bookmarks, &text, "") {
        Ok(index) => Focus::Edit(index),
        Err(BookmarkError::Duplicate(index)) => {
            window.show_setting_error(&gettext("This folder is already bookmarked"));
            return Some(Focus::Bookmark(index));
        }
        Err(error) => {
            window.show_setting_error(&error.to_string());
            return None;
        }
    };
    if let Err(error) = window.save_config_setting("places.bookmarks", &bookmarks) {
        window.show_setting_error(
            &gettext("Could not save bookmarks: {error}").fill(&[("error", &error)]),
        );
        return None;
    }
    Some(focus)
}

/// Appends the Bookmarks section to the Places list.
pub(crate) fn append_section(
    window: &LcmdWindow,
    ctx: &Ctx,
    list: &gtk::ListBox,
) -> (SectionRows, Vec<(gtk::ListBoxRow, BookmarkConfig)>) {
    list.append(&heading_row(&gettext("Bookmarks")));
    let bookmarks = window.config_snapshot().places.bookmarks;
    let mut rows = Vec::new();
    for (index, bookmark) in bookmarks.iter().enumerate() {
        let row = bookmark_row(ctx, index, bookmark);
        list.append(&row);
        rows.push(row);
    }
    let current = places::location_text(&window.location(ctx.side));
    let add = place_row(
        "list-add-symbolic",
        &gettext("Add current folder…"),
        &current
            .clone()
            .unwrap_or_else(|| gettext("Not available for this location")),
    );
    add.add_css_class("places-add");
    // The folder is in the tooltip: a long path would widen the whole popup.
    crate::places::navigation::clear_detail(&add);
    add.set_sensitive(current.is_some());
    let add_ctx = ctx.clone();
    add.connect_activate(move |_| {
        let Some(window) = add_ctx.window.upgrade() else {
            return;
        };
        if let Some(focus) = add_current(&window, add_ctx.side) {
            add_ctx.refresh(focus);
        }
    });
    list.append(&add);
    let checks = rows.iter().cloned().zip(bookmarks).collect();
    (
        SectionRows {
            bookmarks: rows,
            add,
        },
        checks,
    )
}

/// Focuses what a rebuild was asked to focus.
pub(crate) fn apply_focus(ctx: &Ctx, rows: &SectionRows, focus: Focus) {
    match focus {
        Focus::Bookmark(index) => {
            rows.bookmarks.get(index).unwrap_or(&rows.add).grab_focus();
        }
        Focus::Edit(index) => match rows.bookmarks.get(index) {
            Some(row) => begin_edit(ctx, row, index),
            None => {
                rows.add.grab_focus();
            }
        },
        Focus::Add => {
            rows.add.grab_focus();
        }
    }
}

fn bookmark_row(ctx: &Ctx, index: usize, bookmark: &BookmarkConfig) -> gtk::ListBoxRow {
    let icon = if places::is_remote(bookmark) {
        "folder-remote-symbolic"
    } else {
        "user-bookmarks-symbolic"
    };
    // A place of a plugin without a label is called by its folder or its
    // connection, not by the technical name in its URI.
    let name = crate::plugins::places::short_name(&bookmark.location)
        .filter(|_| bookmark.label.trim().is_empty())
        .unwrap_or_else(|| places::display_name(bookmark));
    let row = place_row(icon, &name, &bookmark.location);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    actions.add_css_class("bookmark-actions");
    actions.set_valign(gtk::Align::Center);
    let edit = action_button("document-edit-symbolic", &gettext("Rename (F2)"));
    let remove_button = action_button("user-trash-symbolic", &gettext("Remove (Delete)"));
    actions.append(&edit);
    actions.append(&remove_button);
    if let Some(content) = row.child().and_downcast::<gtk::Box>() {
        content.append(&actions);
    }

    let open_ctx = ctx.clone();
    let open_bookmark = bookmark.clone();
    row.connect_activate(move |_| open(&open_ctx, &open_bookmark));
    let edit_ctx = ctx.clone();
    let edit_row = row.downgrade();
    edit.connect_clicked(move |_| {
        if let Some(row) = edit_row.upgrade() {
            begin_edit(&edit_ctx, &row, index);
        }
    });
    let remove_ctx = ctx.clone();
    remove_button.connect_clicked(move |button| {
        // The row goes away with the button that was clicked.
        let remove_ctx = remove_ctx.clone();
        defer_after_event(button, move || remove(&remove_ctx, index));
    });

    let keys = gtk::EventControllerKey::new();
    let key_ctx = ctx.clone();
    let key_row = row.downgrade();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(row) = key_row.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let control = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK);
        match key {
            gtk::gdk::Key::F2 => begin_edit(&key_ctx, &row, index),
            gtk::gdk::Key::Delete | gtk::gdk::Key::KP_Delete => {
                remove(&key_ctx, index);
            }
            gtk::gdk::Key::Up | gtk::gdk::Key::Down if control => {
                move_bookmark(
                    &key_ctx,
                    index,
                    if key == gtk::gdk::Key::Up { -1 } else { 1 },
                );
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    });
    row.add_controller(keys);
    row
}

fn action_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.add_css_class("flat");
    button.add_css_class("circular");
    button.set_tooltip_text(Some(tooltip));
    // Keyboard users have F2 and Delete on the row.
    button.set_focusable(false);
    button.set_focus_on_click(false);
    button
}

/// Opens a bookmark in the panel the popup belongs to. A local folder that is
/// gone is reported instead of navigating; remote locations are tried (the
/// panel reports a failure itself).
fn open(ctx: &Ctx, bookmark: &BookmarkConfig) {
    ctx.popdown();
    let Some(window) = ctx.window.upgrade() else {
        return;
    };
    let name = places::display_name(bookmark);
    match places::to_location(&bookmark.location) {
        Some(Location::Local(path)) if !path.is_dir() => {
            // Translators: {name} is the label of a bookmark, {path} a folder.
            window.show_setting_error(
                &gettext("Bookmark “{name}” is not available: {path} is missing or not a folder")
                    .fill(&[("name", &name), ("path", &path.display())]),
            );
        }
        Some(location) => {
            window.dispatch(Msg::SwitchActiveTo(ctx.side));
            window.dispatch(Msg::Navigate(location));
        }
        None => window.show_setting_error(
            // Translators: {name} is the label of a bookmark, {location} its address.
            &gettext("Bookmark “{name}” has an invalid location: {location}")
                .fill(&[("name", &name), ("location", &bookmark.location)]),
        ),
    }
}

fn move_bookmark(ctx: &Ctx, index: usize, delta: isize) {
    let mut bookmarks = ctx.bookmarks();
    if let Ok(target) = places::move_by(&mut bookmarks, index, delta) {
        if target != index && !ctx.save(&bookmarks) {
            return;
        }
        ctx.refresh(Focus::Bookmark(target));
    }
}

/// Replaces the row's content with a label editor.
fn begin_edit(ctx: &Ctx, row: &gtk::ListBoxRow, index: usize) {
    let Some(bookmark) = ctx.bookmarks().get(index).cloned() else {
        return;
    };
    let entry = gtk::Entry::builder()
        .text(places::display_name(&bookmark))
        .hexpand(true)
        .tooltip_text(gettext("Label: Enter saves, Escape cancels"))
        .build();
    let location = crate::places::navigation::caption_label(&bookmark.location);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.append(&entry);
    text.append(&location);
    let icon = gtk::Image::from_icon_name("document-edit-symbolic");
    icon.add_css_class("dim-label");
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    content.append(&icon);
    content.append(&text);
    row.set_child(Some(&content));
    row.set_activatable(false);
    entry.grab_focus();
    entry.select_region(0, -1);

    // Return and Escape both end the edit; whichever comes first wins.
    let finished = Rc::new(Cell::new(false));
    let save_ctx = ctx.clone();
    let expected = bookmark.location.clone();
    let activate_done = finished.clone();
    let weak_row = row.downgrade();
    let activate_row = weak_row.clone();
    entry.connect_activate(move |entry| {
        if activate_done.replace(true) {
            return;
        }
        leave_focus(&activate_row);
        let mut bookmarks = save_ctx.bookmarks();
        let ctx = save_ctx.clone();
        if bookmarks.get(index).is_none_or(|b| b.location != expected) {
            defer_after_event(entry, move || ctx.refresh(Focus::Bookmark(index)));
            return;
        }
        let text = entry.text();
        // The default name is not stored, so the bookmark keeps following
        // its location's name.
        let label = if text.trim() == places::default_label(&expected) {
            ""
        } else {
            text.as_str()
        };
        if places::rename(&mut bookmarks, index, label).is_ok() && !save_ctx.save(&bookmarks) {
            // Saving failed (and said why): keep editing.
            activate_done.set(false);
            entry.grab_focus();
            return;
        }
        defer_after_event(entry, move || ctx.refresh(Focus::Bookmark(index)));
    });
    let cancel_ctx = ctx.clone();
    let cancel_entry = entry.downgrade();
    cancel_on_escape(&entry, move || {
        if finished.replace(true) {
            return;
        }
        leave_focus(&weak_row);
        if let Some(entry) = cancel_entry.upgrade() {
            let ctx = cancel_ctx.clone();
            defer_after_event(&entry, move || ctx.refresh(Focus::Bookmark(index)));
        }
    });
}

/// Moves the focus from the editor to its row, so the entry's input-method
/// context gets its focus-out before the entry is destroyed.
///
/// On Windows, GTK's IME context stays registered as a message filter of the
/// surface while its entry has focus; finalizing a focused entry inside the
/// surface that lives on (the Places popup) leaves a dangling filter, and
/// every later message ends in `gtk_im_context_ime_message_filter` criticals
/// and an access violation. Unfocusing first avoids it.
fn leave_focus(row: &glib::WeakRef<gtk::ListBoxRow>) {
    if let Some(row) = row.upgrade() {
        row.grab_focus();
    }
}

/// Runs `f` on the next main-loop pass and keeps `widget` alive until then,
/// so an editable's own activate or key handler never destroys the editable
/// while GTK is still inside its event handling (call [`leave_focus`] first).
pub(crate) fn defer_after_event(widget: &impl IsA<gtk::Widget>, f: impl FnOnce() + 'static) {
    let keep = widget.clone().upcast::<gtk::Widget>();
    glib::idle_add_local_once(move || {
        f();
        drop(keep);
    });
}

/// Removes the bookmark; the popup's toast offers it back.
fn remove(ctx: &Ctx, index: usize) {
    let Some(window) = ctx.window.upgrade() else {
        return;
    };
    let toasts = ctx
        .popover
        .upgrade()
        .and_then(|popover| popover.child().and_downcast::<libadwaita::ToastOverlay>());
    if window
        .remove_entry(toasts.as_ref(), |config| {
            removal::remove_bookmark(config, index)
        })
        .is_none()
    {
        return;
    }
    let count = ctx.bookmarks().len();
    ctx.refresh(match count.checked_sub(1) {
        Some(last) => Focus::Bookmark(index.min(last)),
        None => Focus::Add,
    });
}

/// Escape cancels an inline edit instead of closing the whole popup.
fn cancel_on_escape(widget: &impl IsA<gtk::Widget>, cancel: impl Fn() + 'static) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape {
            cancel();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    widget.add_controller(keys);
}

/// Dims the rows whose location is not available. The check (a stat, or a
/// GIO query for remote locations) runs off the main thread, so a stalled
/// mount cannot freeze the menu.
pub(crate) fn dim_unavailable(
    popover: &gtk::Popover,
    checks: Vec<(gtk::ListBoxRow, BookmarkConfig)>,
) {
    if checks.is_empty() {
        return;
    }
    let locations = checks
        .iter()
        .map(|(_, bookmark)| places::to_location(&bookmark.location))
        .collect::<Vec<_>>();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let available = locations
            .iter()
            .map(|location| match location {
                Some(Location::Local(path)) => path.is_dir(),
                // Not asked for places of plugins: that would start them.
                Some(Location::Remote { uri }) if lcmd_core::vfs::plugin::is_plugin_uri(uri) => {
                    true
                }
                Some(Location::Remote { uri }) => {
                    lcmd_gio::file_for_uri(uri).query_exists(gio::Cancellable::NONE)
                }
                _ => false,
            })
            .collect::<Vec<_>>();
        let _ = sender.send(available);
    });
    let popover = popover.clone();
    glib::timeout_add_local(Duration::from_millis(50), move || {
        if !popover.is_visible() {
            return glib::ControlFlow::Break;
        }
        match receiver.try_recv() {
            Ok(available) => {
                for ((row, bookmark), available) in checks.iter().zip(available) {
                    if !available {
                        row.add_css_class("bookmark-missing");
                        // Translators: {location} is the address of a bookmark.
                        row.set_tooltip_text(Some(&gettext("Not available: {location}").fill(&[
                            (
                                "location",
                                &crate::network::ssh_alias::shown(&bookmark.location),
                            ),
                        ])));
                    }
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(_) => glib::ControlFlow::Break,
        }
    });
}
