//! The Miller columns view mode: the folder above the current one on the
//! left, the panel's real listing in the middle and a preview of the item
//! under the cursor on the right.
//!
//! The middle column is the ordinary name column of the panel (cursor, marks,
//! filter, sorting and every operation work as in the other views). The two
//! side columns are light read-only lists that never take the keyboard focus.
//! Their listings come from the VFS registry on worker threads, are bounded,
//! cancelled when the cursor moves on and dropped when they arrive late.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{CancelToken, Entry, EntryKey, Location, Msg, TabState, Vfs, VfsError};

use super::{PanelView, entry_object};
use crate::i18n::{Fill, gettext, pgettext};
use crate::window::LcmdWindow;

/// Entries read from a folder before the listing is cut off.
const READ_LIMIT: usize = 3000;
/// Entries of the previewed folder that are shown.
const PREVIEW_LIMIT: usize = 200;
/// How long the cursor has to rest on a folder before it is listed.
const DEBOUNCE: Duration = Duration::from_millis(150);

pub(super) type NavigateHandler = Rc<dyn Fn(Msg)>;

/// Widgets of the side columns.
pub(super) struct Widgets {
    parent_box: gtk::Box,
    parent_list: gtk::ListBox,
    preview_box: gtk::Box,
    preview_stack: gtk::Stack,
    preview_list: gtk::ListBox,
    detail_icon: gtk::Image,
    detail_name: gtk::Label,
    detail_size: gtk::Label,
    detail_modified: gtk::Label,
    detail_type: gtk::Label,
    empty_label: gtk::Label,
}

#[derive(Default)]
pub(super) struct Miller {
    widgets: OnceCell<Widgets>,
    active: Cell<bool>,
    show_hidden: Cell<bool>,
    parent_gen: Cell<u64>,
    parent_token: RefCell<Option<CancelToken>>,
    parent_of: RefCell<Option<Location>>,
    parent_entries: RefCell<Vec<Arc<Entry>>>,
    current: RefCell<Option<Location>>,
    preview_gen: Cell<u64>,
    preview_token: RefCell<Option<CancelToken>>,
    /// The entry the preview was last scheduled for (`Some(None)`: no entry).
    #[allow(clippy::option_option)]
    preview_key: RefCell<Option<Option<EntryKey>>>,
    timer: RefCell<Option<glib::SourceId>>,
    navigate: RefCell<Option<NavigateHandler>>,
}

struct Listing {
    entries: Vec<Arc<Entry>>,
    truncated: bool,
    error: Option<String>,
}

impl Widgets {
    pub(super) fn new() -> Self {
        let parent_list = side_list(&gettext("Parent folder"));
        let parent_scroll = scroller(&parent_list, &gettext("Parent folder"));
        parent_scroll.set_size_request(160, -1);
        parent_scroll.set_hexpand(false);
        let parent_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        parent_box.append(&parent_scroll);
        parent_box.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        parent_box.set_hexpand(false);
        parent_box.set_visible(false);

        let preview_list = side_list(&gettext("Folder preview"));
        preview_list.set_selection_mode(gtk::SelectionMode::None);
        let list_scroll = scroller(&preview_list, &gettext("Folder preview"));

        let detail_icon = gtk::Image::builder().pixel_size(64).margin_top(24).build();
        let detail_name = gtk::Label::builder()
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .justify(gtk::Justification::Center)
            .css_classes(["title-4"])
            .build();
        let grid = gtk::Grid::builder()
            .row_spacing(6)
            .column_spacing(12)
            .halign(gtk::Align::Center)
            .margin_top(12)
            .build();
        let mut values = Vec::new();
        let titles = [
            // Translators: label of a file's size in the Miller columns preview.
            pgettext("file details", "Size"),
            // Translators: label of a file's modification date in the Miller columns preview.
            pgettext("file details", "Modified"),
            // Translators: label of a file's type (for example "PDF document") in the Miller columns preview.
            pgettext("file details", "Type"),
        ];
        for (row, title) in titles.iter().enumerate() {
            let key = gtk::Label::builder()
                .label(title.as_str())
                .xalign(1.0)
                .valign(gtk::Align::Start)
                .css_classes(["dim-label"])
                .build();
            let value = gtk::Label::builder()
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .max_width_chars(24)
                .selectable(false)
                .build();
            let row = i32::try_from(row).unwrap_or(0);
            grid.attach(&key, 0, row, 1, 1);
            grid.attach(&value, 1, row, 1, 1);
            values.push(value);
        }
        let details = gtk::Box::new(gtk::Orientation::Vertical, 6);
        details.set_margin_start(12);
        details.set_margin_end(12);
        details.append(&detail_icon);
        details.append(&detail_name);
        details.append(&grid);
        details.set_valign(gtk::Align::Start);
        details.update_property(&[gtk::accessible::Property::Label(&gettext("File details"))]);

        let empty_label = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["dim-label"])
            .valign(gtk::Align::Center)
            .margin_start(12)
            .margin_end(12)
            .build();

        let preview_stack = gtk::Stack::new();
        preview_stack.set_size_request(220, -1);
        preview_stack.set_hexpand(false);
        preview_stack.add_named(&list_scroll, Some("list"));
        preview_stack.add_named(&details, Some("details"));
        preview_stack.add_named(&empty_label, Some("empty"));
        preview_stack.set_visible_child_name("empty");
        preview_stack.update_property(&[gtk::accessible::Property::Label(&gettext("Preview"))]);
        let preview_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        preview_box.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        preview_box.append(&preview_stack);
        preview_box.set_hexpand(false);
        preview_box.set_visible(false);

        let mut values = values.into_iter();
        let (Some(detail_size), Some(detail_modified), Some(detail_type)) =
            (values.next(), values.next(), values.next())
        else {
            unreachable!("three detail rows are created above");
        };
        Self {
            parent_box,
            parent_list,
            preview_box,
            preview_stack,
            preview_list,
            detail_icon,
            detail_name,
            detail_size,
            detail_modified,
            detail_type,
            empty_label,
        }
    }

    /// The side columns around the panel's own list: `(left, right)`.
    pub(super) fn columns(&self) -> (&gtk::Box, &gtk::Box) {
        (&self.parent_box, &self.preview_box)
    }
}

fn side_list(label: &str) -> gtk::ListBox {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .focusable(false)
        .css_classes(["navigation-sidebar"])
        .build();
    list.update_property(&[gtk::accessible::Property::Label(label)]);
    list
}

fn scroller(list: &gtk::ListBox, label: &str) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::builder()
        .child(list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .hexpand(true)
        .vexpand(true)
        .build();
    scroll.update_property(&[gtk::accessible::Property::Label(label)]);
    scroll
}

fn row_for(entry: &Entry) -> gtk::ListBoxRow {
    let name = entry.name.to_string_lossy().into_owned();
    let icon = gtk::Image::new();
    crate::appearance::theming::set_entry_icon(
        &icon,
        &entry_object::icon_for(&name, entry.is_dir_like()),
        entry,
    );
    // Sized by `appearance.icon_size` like the other file lists.
    icon.add_css_class("lcmd-file-icon");
    let label = gtk::Label::builder()
        .label(&*lcmd_core::shown_name(&name))
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.append(&icon);
    content.append(&label);
    if is_hidden(entry) && !entry.is_broken_link() {
        content.add_css_class(super::column_view::HIDDEN_CLASS);
    }
    let row = gtk::ListBoxRow::builder()
        .child(&content)
        .focusable(false)
        .build();
    row.update_property(&[gtk::accessible::Property::Label(&name)]);
    row
}

fn fill(list: &gtk::ListBox, entries: &[Arc<Entry>]) {
    list.remove_all();
    for entry in entries {
        let row = row_for(entry);
        list.append(&row);
    }
}

/// Directories first, then by name as the panels order them.
fn sort_entries(entries: &mut [Arc<Entry>]) {
    lcmd_core::SortSpec::default().sort(entries);
}

pub(super) fn is_hidden(entry: &Entry) -> bool {
    // Where the dot is the convention (not on Windows) it hides links too.
    entry.attrs.hidden || (cfg!(not(windows)) && entry.name.to_string_lossy().starts_with('.'))
}

/// Whether `entry` (a row of the parent column) is the folder being shown.
fn is_current(current: &Location, entry: &Location) -> bool {
    if current == entry {
        return true;
    }
    matches!(
        current,
        Location::Archive { container, inner }
            if inner.0.as_os_str().is_empty() && **container == *entry
    )
}

fn read_bounded(vfs: &dyn Vfs, location: &Location, token: &CancelToken) -> Listing {
    let mut entries: Vec<Entry> = Vec::new();
    let mut truncated = false;
    let result = vfs.read_dir(location, token, &mut |batch| {
        if truncated {
            return;
        }
        // Like the list: not what a job here has not finished.
        entries.extend(
            batch
                .into_iter()
                .filter(|entry| !lcmd_core::is_unfinished_here(&entry.name)),
        );
        if entries.len() >= READ_LIMIT {
            truncated = true;
            token.cancel();
        }
    });
    let error = match result {
        Ok(()) | Err(VfsError::Cancelled) => None,
        Err(error) => Some(lcmd_core::vfs::error_message(vfs, location, &error)),
    };
    Listing {
        entries: entries.into_iter().map(Arc::new).collect(),
        truncated,
        error,
    }
}

impl PanelView {
    fn miller(&self) -> &Miller {
        &self.imp().miller
    }

    pub(crate) fn connect_miller_navigate(&self, handler: impl Fn(Msg) + 'static) {
        *self.miller().navigate.borrow_mut() = Some(Rc::new(handler));
    }

    pub(super) fn install_miller(&self, widgets: Widgets) {
        let weak = self.downgrade();
        widgets.parent_list.connect_row_activated(move |_, row| {
            if let Some(panel) = weak.upgrade() {
                panel.miller_open_parent_row(row.index());
            }
        });
        // The side columns are read-only context: a right click there opens
        // the menu of the current folder.
        for column in [&widgets.parent_box, &widgets.preview_box] {
            let click = gtk::GestureClick::new();
            click.set_button(3);
            let weak = self.downgrade();
            let column_weak = column.downgrade();
            click.connect_pressed(move |gesture, _, x, y| {
                if let Some((panel, column)) = weak.upgrade().zip(column_weak.upgrade()) {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    let shift = super::column_view::with_shift(gesture);
                    panel.context_click(None, column.upcast_ref(), x, y, shift);
                }
            });
            column.add_controller(click);
        }
        let _ = self.miller().widgets.set(widgets);
    }

    /// Whether this panel shows its folder as Miller columns.
    pub fn is_miller(&self) -> bool {
        self.active_content().miller().active.get()
    }

    /// The ids of the parent column rows, for tests.
    #[cfg(test)]
    pub(crate) fn miller_parent_names(&self) -> Vec<String> {
        self.active_content()
            .miller()
            .parent_entries
            .borrow()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    /// The name highlighted in the parent column, for tests.
    #[cfg(test)]
    pub(crate) fn miller_parent_highlight(&self) -> Option<String> {
        let this = self.active_content();
        let this = &this;
        let list = &this.miller().widgets.get()?.parent_list;
        let index = usize::try_from(list.selected_row()?.index()).ok()?;
        this.miller()
            .parent_entries
            .borrow()
            .get(index)
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }

    /// What the preview column shows, for tests: `list` with the entry names,
    /// `details` with the file name, or `empty` with its message.
    #[cfg(test)]
    pub(crate) fn miller_preview(&self) -> (String, Vec<String>) {
        let this = self.active_content();
        let Some(widgets) = this.miller().widgets.get() else {
            return (String::new(), Vec::new());
        };
        let page = widgets
            .preview_stack
            .visible_child_name()
            .map(|name| name.to_string())
            .unwrap_or_default();
        let mut texts = Vec::new();
        match page.as_str() {
            "list" => {
                let mut row = widgets.preview_list.first_child();
                while let Some(current) = row {
                    if let Some(label) = super::find_label(&current) {
                        texts.push(label.label().to_string());
                    }
                    row = current.next_sibling();
                }
            }
            "details" => {
                texts.push(widgets.detail_name.label().to_string());
                texts.push(widgets.detail_size.label().to_string());
                texts.push(widgets.detail_type.label().to_string());
            }
            _ => texts.push(widgets.empty_label.label().to_string()),
        }
        (page, texts)
    }

    /// Turn the side columns on or off after the view mode changed.
    pub(super) fn set_miller_active(&self, active: bool) {
        let miller = self.miller();
        if miller.active.replace(active) == active {
            return;
        }
        let Some(widgets) = miller.widgets.get() else {
            return;
        };
        widgets.preview_box.set_visible(active);
        if active {
            return;
        }
        widgets.parent_box.set_visible(false);
        self.miller_cancel_all();
        miller.parent_of.borrow_mut().take();
        miller.preview_key.borrow_mut().take();
        miller.parent_entries.borrow_mut().clear();
        fill(&widgets.parent_list, &[]);
        fill(&widgets.preview_list, &[]);
    }

    fn miller_cancel_all(&self) {
        let miller = self.miller();
        miller.parent_gen.set(miller.parent_gen.get() + 1);
        miller.preview_gen.set(miller.preview_gen.get() + 1);
        for token in [&miller.parent_token, &miller.preview_token] {
            if let Some(token) = token.borrow_mut().take() {
                token.cancel();
            }
        }
        miller.timer.borrow_mut().take();
    }

    /// Bring the side columns in line with a rendered tab.
    pub(super) fn miller_sync(&self, tab: &TabState, new_listing: bool) {
        let miller = self.miller();
        if !miller.active.get() {
            return;
        }
        miller.show_hidden.set(tab.filter.show_hidden);
        *miller.current.borrow_mut() = Some(tab.location.clone());
        self.miller_sync_parent(&tab.location);
        self.miller_schedule_preview(new_listing);
    }

    fn miller_sync_parent(&self, location: &Location) {
        let miller = self.miller();
        let Some(widgets) = miller.widgets.get() else {
            return;
        };
        let parent = lcmd_core::parent_location(location);
        let Some(parent) = parent else {
            widgets.parent_box.set_visible(false);
            miller.parent_of.borrow_mut().take();
            miller.parent_entries.borrow_mut().clear();
            return;
        };
        widgets.parent_box.set_visible(true);
        if miller.parent_of.borrow().as_ref() == Some(&parent) {
            self.miller_highlight_parent();
            return;
        }
        *miller.parent_of.borrow_mut() = Some(parent.clone());
        if let Some(token) = miller.parent_token.borrow_mut().take() {
            token.cancel();
        }
        let Some(window) = self.root().and_downcast::<LcmdWindow>() else {
            return;
        };
        let generation = miller.parent_gen.get() + 1;
        miller.parent_gen.set(generation);
        let token = CancelToken::default();
        *miller.parent_token.borrow_mut() = Some(token.clone());
        let vfs = window.registry().resolve(&parent);
        let handle = gio::spawn_blocking(move || read_bounded(vfs.as_ref(), &parent, &token));
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(listing) = handle.await else { return };
            if let Some(panel) = weak.upgrade()
                && panel.miller().parent_gen.get() == generation
            {
                panel.miller_show_parent(listing);
            }
        });
    }

    fn miller_show_parent(&self, listing: Listing) {
        let miller = self.miller();
        let Some(widgets) = miller.widgets.get() else {
            return;
        };
        let mut entries: Vec<_> = listing.entries;
        let current = miller.current.borrow().clone();
        let show_hidden = miller.show_hidden.get();
        entries.retain(|entry| {
            show_hidden
                || !is_hidden(entry)
                || current
                    .as_ref()
                    .is_some_and(|current| is_current(current, &entry.location))
        });
        sort_entries(&mut entries);
        fill(&widgets.parent_list, &entries);
        *miller.parent_entries.borrow_mut() = entries;
        self.miller_highlight_parent();
    }

    /// The order of names changed: the columns beside the list follow.
    pub(crate) fn miller_resort(&self) {
        let miller = self.miller();
        let Some(widgets) = miller.widgets.get() else {
            return;
        };
        sort_entries(&mut miller.parent_entries.borrow_mut());
        fill(&widgets.parent_list, &miller.parent_entries.borrow());
        self.miller_highlight_parent();
        if self.is_miller() {
            self.miller_schedule_preview(true);
        }
    }

    /// Select the current folder in the parent column and scroll it into view.
    fn miller_highlight_parent(&self) {
        let miller = self.miller();
        let Some(widgets) = miller.widgets.get() else {
            return;
        };
        let current = miller.current.borrow().clone();
        let index = current.and_then(|current| {
            miller
                .parent_entries
                .borrow()
                .iter()
                .position(|entry| is_current(&current, &entry.location))
        });
        let row = index
            .and_then(|index| i32::try_from(index).ok())
            .and_then(|index| widgets.parent_list.row_at_index(index));
        match row {
            Some(row) => {
                widgets.parent_list.select_row(Some(&row));
                let list = widgets.parent_list.clone();
                glib::idle_add_local_once(move || reveal_row(&list, &row));
            }
            None => widgets.parent_list.unselect_all(),
        }
    }

    fn miller_open_parent_row(&self, index: i32) {
        let miller = self.miller();
        let Some(entry) = usize::try_from(index)
            .ok()
            .and_then(|index| miller.parent_entries.borrow().get(index).cloned())
        else {
            return;
        };
        let current = miller.current.borrow().clone();
        let message = if current
            .as_ref()
            .is_some_and(|current| is_current(current, &entry.location))
        {
            Msg::GoParent
        } else if entry.is_dir_like() {
            Msg::Navigate(entry.location.clone())
        } else if let Some(parent) = miller.parent_of.borrow().clone() {
            Msg::OpenAt {
                location: parent,
                cursor: Some(entry.key()),
                new_tab: false,
            }
        } else {
            return;
        };
        let handler = miller.navigate.borrow().clone();
        if let Some(handler) = handler {
            handler(message);
        }
    }

    /// The cursor moved (or the listing changed): update the preview, listing
    /// a folder only after the cursor has rested on it for a moment.
    pub(super) fn miller_schedule_preview(&self, force: bool) {
        let miller = self.miller();
        if !miller.active.get() || miller.widgets.get().is_none() {
            return;
        }
        let entry = self
            .imp()
            .selection
            .get()
            .and_then(gtk::SingleSelection::selected_item)
            .and_downcast::<EntryObject>()
            .and_then(|object| object.entry());
        let key = entry.as_ref().map(|entry| entry.key());
        if !force && miller.preview_key.borrow().as_ref() == Some(&key) {
            return;
        }
        *miller.preview_key.borrow_mut() = Some(key);
        // Whatever was being listed is out of date now.
        miller.preview_gen.set(miller.preview_gen.get() + 1);
        if let Some(token) = miller.preview_token.borrow_mut().take() {
            token.cancel();
        }
        if let Some(id) = miller.timer.borrow_mut().take() {
            id.remove();
        }
        match entry {
            None => self.miller_show_message(&gettext("Nothing to preview")),
            Some(entry) if entry.is_dir_like() => {
                let weak = self.downgrade();
                let id = glib::timeout_add_local_once(DEBOUNCE, move || {
                    if let Some(panel) = weak.upgrade() {
                        panel.miller().timer.borrow_mut().take();
                        panel.miller_list_preview(&entry);
                    }
                });
                *miller.timer.borrow_mut() = Some(id);
            }
            Some(entry) => self.miller_show_details(&entry),
        }
    }

    fn miller_show_message(&self, message: &str) {
        let Some(widgets) = self.miller().widgets.get() else {
            return;
        };
        widgets.empty_label.set_label(message);
        widgets.preview_stack.set_visible_child_name("empty");
    }

    fn miller_show_details(&self, entry: &Entry) {
        let Some(widgets) = self.miller().widgets.get() else {
            return;
        };
        let name = entry.name.to_string_lossy().into_owned();
        crate::appearance::theming::set_entry_icon(
            &widgets.detail_icon,
            &entry_object::icon_for(&name, false),
            entry,
        );
        widgets.detail_name.set_label(&lcmd_core::shown_name(&name));
        widgets.detail_size.set_label(&entry.size.map_or_else(
            || gettext("Unknown"),
            crate::appearance::size_format::format,
        ));
        widgets.detail_modified.set_label(
            &entry
                .modified
                .and_then(crate::appearance::date_format::format_system_time)
                .unwrap_or_else(|| gettext("Unknown")),
        );
        let content_type = entry
            .content_type
            .clone()
            .unwrap_or_else(|| gio::content_type_guess(Some(&name), None).0.to_string());
        widgets
            .detail_type
            .set_label(&crate::file_types::description(&content_type));
        widgets.preview_stack.set_visible_child_name("details");
    }

    fn miller_list_preview(&self, entry: &Entry) {
        let miller = self.miller();
        let Some(window) = self.root().and_downcast::<LcmdWindow>() else {
            return;
        };
        let generation = miller.preview_gen.get() + 1;
        miller.preview_gen.set(generation);
        let token = CancelToken::default();
        *miller.preview_token.borrow_mut() = Some(token.clone());
        let location = entry.location.clone();
        let vfs = window.registry().resolve(&location);
        let handle = gio::spawn_blocking(move || read_bounded(vfs.as_ref(), &location, &token));
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(listing) = handle.await else { return };
            if let Some(panel) = weak.upgrade()
                && panel.miller().preview_gen.get() == generation
            {
                panel.miller_show_listing(listing);
            }
        });
    }

    fn miller_show_listing(&self, listing: Listing) {
        let miller = self.miller();
        let Some(widgets) = miller.widgets.get() else {
            return;
        };
        if let Some(error) = &listing.error {
            self.miller_show_message(
                &gettext("Cannot read this folder\n{error}").fill(&[("error", error)]),
            );
            return;
        }
        let mut entries = listing.entries;
        if !miller.show_hidden.get() {
            entries.retain(|entry| !is_hidden(entry));
        }
        if entries.is_empty() {
            self.miller_show_message(&gettext("Empty folder"));
            return;
        }
        sort_entries(&mut entries);
        let more = listing.truncated || entries.len() > PREVIEW_LIMIT;
        entries.truncate(PREVIEW_LIMIT);
        fill(&widgets.preview_list, &entries);
        if more {
            let row = gtk::ListBoxRow::builder()
                .child(
                    &gtk::Label::builder()
                        .label(gettext("More items are not shown"))
                        .xalign(0.0)
                        .css_classes(["dim-label"])
                        .build(),
                )
                .focusable(false)
                .activatable(false)
                .build();
            widgets.preview_list.append(&row);
        }
        widgets.preview_stack.set_visible_child_name("list");
    }
}

/// Scroll the parent column so `row` is visible.
fn reveal_row(list: &gtk::ListBox, row: &gtk::ListBoxRow) {
    let Some(scroll) = list.ancestor(gtk::ScrolledWindow::static_type()) else {
        return;
    };
    let Ok(scroll) = scroll.downcast::<gtk::ScrolledWindow>() else {
        return;
    };
    let Some(bounds) = row.compute_bounds(list) else {
        return;
    };
    let adjustment = scroll.vadjustment();
    let middle = f64::from(bounds.y()) + f64::from(bounds.height()) / 2.0;
    let target = (middle - adjustment.page_size() / 2.0)
        .clamp(0.0, (adjustment.upper() - adjustment.page_size()).max(0.0));
    adjustment.set_value(target);
}

use super::EntryObject;
