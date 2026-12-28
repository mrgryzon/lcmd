//! The list of comparison results in the Synchronize window.
//!
//! A comparison can find hundreds of thousands of entries, so the list is a
//! `GtkColumnView` over a model of small key objects (one per item, in the
//! order of `State::items`), a filter for the "Show" drop-down and the name
//! filter, the column sorter and a multi-selection. Only the rows on screen
//! have widgets; their cells are filled from `State::items` when they are
//! bound, and refreshed in place after an action changed an item.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::{DiffItem, DiffStatus, Entry, EntryKind, NameOrder, SyncAction};

use super::{
    State, action_description, display_path, mismatch_tooltip, set_action, side_text, spoken_path,
    status_text, visible,
};
use crate::i18n::{Fill, gettext};

/// What the model holds for one result: the item's index in `State::items` and
/// what the filters read without touching the state.
pub(super) struct Key {
    index: usize,
    status: Cell<DiffStatus>,
    /// The relative paths in lower case, for the name filter.
    path: String,
}

pub(super) fn key_index(object: &glib::Object) -> Option<usize> {
    object
        .downcast_ref::<glib::BoxedAnyObject>()
        .map(|object| object.borrow::<Key>().index)
}

/// What the name filter looks in.
fn searched(item: &DiffItem) -> String {
    display_path(item).to_lowercase()
}

/// The columns, in the order shown.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Column {
    Name,
    LeftSize,
    LeftDate,
    Action,
    RightSize,
    RightDate,
    Status,
}

/// The widgets of one bound (or recycled) cell.
struct Slot {
    item: gtk::ListItem,
    column: Column,
    widget: gtk::Widget,
    /// The bound item's index, `UNBOUND` while the cell is not bound.
    index: Cell<usize>,
}

const UNBOUND: usize = usize::MAX;
/// Widget name of a name cell while it shows an item (tests look for it).
pub(super) const ROW_NAME: &str = "sync-row";
const UNBOUND_NAME: &str = "sync-row-unbound";

/// Called when the action of a row is clicked: list position and item index.
type ActionClicked = Rc<RefCell<Option<Box<dyn Fn(u32, usize)>>>>;

/// The cells by their list item (each column has its own) and column.
type Slots = HashMap<(gtk::ListItem, Column), Rc<Slot>>;

#[derive(Clone, Default)]
struct Cells {
    /// The cells that exist, from their setup to their teardown (hiding a
    /// column tears its cells down).
    slots: Rc<RefCell<Slots>>,
    clicked: ActionClicked,
}

impl Cells {
    fn find(&self, item: &gtk::ListItem, column: Column) -> Option<Rc<Slot>> {
        self.slots.borrow().get(&(item.clone(), column)).cloned()
    }

    /// The bound name cells: one per row on screen.
    fn rows(&self) -> Vec<Rc<Slot>> {
        self.slots
            .borrow()
            .values()
            .filter(|slot| slot.column == Column::Name && slot.index.get() != UNBOUND)
            .cloned()
            .collect()
    }
}

/// The name of a cell widget, by column (tests look for them).
fn cell_name(column: Column) -> &'static str {
    match column {
        Column::Name => ROW_NAME,
        Column::LeftSize => "cell-left-size",
        Column::LeftDate => "cell-left-date",
        Column::Action => "cell-action",
        Column::RightSize => "cell-right-size",
        Column::RightDate => "cell-right-date",
        Column::Status => "cell-status",
    }
}

fn text_label(xalign: f32) -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_xalign(xalign);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label
}

/// Builds the widget of a cell.
fn build(column: Column) -> gtk::Widget {
    match column {
        Column::Name => {
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            content.append(&gtk::Image::new());
            let marker = gtk::Image::from_icon_name(crate::appearance::kept_icons::LINK_EMBLEM);
            marker.set_widget_name("link-marker");
            marker.set_tooltip_text(Some(&gettext("Symbolic link")));
            crate::a11y::label(&marker, &gettext("Symbolic link"));
            marker.set_visible(false);
            content.append(&marker);
            let label = text_label(0.0);
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            label.set_hexpand(true);
            content.append(&label);
            content.upcast()
        }
        Column::Action => {
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            content.set_halign(gtk::Align::Center);
            let image = gtk::Image::new();
            crate::a11y::hide(&image);
            content.append(&image);
            content.append(&text_label(0.5));
            let button = gtk::Button::new();
            button.set_child(Some(&content));
            button.add_css_class("flat");
            button.add_css_class("sync-action");
            button.upcast()
        }
        Column::LeftSize | Column::RightSize => text_label(1.0).upcast(),
        Column::LeftDate | Column::RightDate | Column::Status => text_label(0.0).upcast(),
    }
}

/// Whether the entry of `side` is the newer one of a pair.
fn newer(item: &DiffItem, left: bool) -> bool {
    item.status
        == if left {
            DiffStatus::Newer
        } else {
            DiffStatus::Older
        }
}

fn date_text(entry: Option<&Entry>) -> String {
    entry
        .and_then(|entry| entry.modified)
        .and_then(crate::appearance::date_format::format_system_time)
        .unwrap_or_default()
}

fn set_text(label: &gtk::Label, text: &str, bold: bool) {
    if label.label() != text {
        label.set_label(text);
    }
    label.set_tooltip_text((!text.is_empty()).then_some(text));
    if bold {
        label.add_css_class("sync-newer");
    } else {
        label.remove_css_class("sync-newer");
    }
}

/// Shows row `index` of `state` in the cell.
fn fill(slot: &Slot, state: &State, index: usize) {
    let Some(item) = state.items.get(index) else {
        return;
    };
    match slot.column {
        Column::Name => fill_name(slot, item),
        Column::Action => {
            if let Some(button) = slot.widget.downcast_ref::<gtk::Button>() {
                set_action(button, item);
            }
        }
        Column::Status => {
            if let Some(label) = slot.widget.downcast_ref::<gtk::Label>() {
                set_text(label, &status_text(item.status), false);
                mismatch_tooltip(label, item);
            }
        }
        column => {
            let Some(label) = slot.widget.downcast_ref::<gtk::Label>() else {
                return;
            };
            let left = matches!(column, Column::LeftSize | Column::LeftDate);
            let entry = if left { &item.left } else { &item.right };
            let via_link = if left {
                item.left_via_link
            } else {
                item.right_via_link
            };
            let text = if matches!(column, Column::LeftSize | Column::RightSize) {
                side_text(entry.as_ref(), via_link)
            } else {
                date_text(entry.as_ref())
            };
            set_text(label, &text, newer(item, left));
            let date = date_text(entry.as_ref());
            if matches!(column, Column::LeftSize | Column::RightSize) && !date.is_empty() {
                label.set_tooltip_text(Some(&format!("{text}, {date}")));
            }
        }
    }
}

fn fill_name(slot: &Slot, item: &DiffItem) {
    let Some(content) = slot.widget.downcast_ref::<gtk::Box>() else {
        return;
    };
    let (Some(icon), Some(label)) = (
        content.first_child().and_downcast::<gtk::Image>(),
        content.last_child().and_downcast::<gtk::Label>(),
    ) else {
        return;
    };
    let entry = item.left.as_ref().or(item.right.as_ref());
    if let Some(entry) = entry {
        crate::appearance::kept_icons::show(
            &icon,
            &crate::panel::entry_object::icon_for_kind(
                &entry.name.to_string_lossy(),
                matches!(entry.kind, EntryKind::Dir),
                false,
            ),
        );
    }
    let linked = |entry: &Option<Entry>, via_link: bool| {
        entry
            .as_ref()
            .is_some_and(|entry| super::row_is_link(via_link)(entry))
    };
    if let Some(marker) = icon.next_sibling() {
        marker.set_visible(
            linked(&item.left, item.left_via_link) || linked(&item.right, item.right_via_link),
        );
    }
    set_text(&label, &display_path(item), false);
    slot.item.set_accessible_label(
        // Translators: how a screen reader reads a row of the synchronization
        // list; {path} is the file, {status} for example "Left newer", {action}
        // what will be done with it.
        &gettext("{path}, {status}, {action}").fill(&[
            ("path", &spoken_path(item)),
            ("status", &status_text(item.status)),
            ("action", &action_description(item)),
        ]),
    );
}

#[derive(Clone)]
pub(super) struct Results {
    pub view: gtk::ColumnView,
    store: gio::ListStore,
    filter: gtk::CustomFilter,
    /// The "Show" drop-down's selection.
    mode: Rc<Cell<u32>>,
    /// The name filter, in lower case.
    text: Rc<RefCell<String>>,
    pub selection: gtk::MultiSelection,
    cells: Cells,
    columns: Vec<(Column, gtk::ColumnViewColumn)>,
}

impl Results {
    pub(super) fn new(view: &gtk::ColumnView, state: &Rc<RefCell<State>>) -> Self {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let mode = Rc::new(Cell::new(0));
        let text = Rc::new(RefCell::new(String::new()));
        let filter = {
            let mode = mode.clone();
            let text = text.clone();
            gtk::CustomFilter::new(move |object| {
                object
                    .downcast_ref::<glib::BoxedAnyObject>()
                    .is_some_and(|object| {
                        let key = object.borrow::<Key>();
                        visible(key.status.get(), mode.get())
                            && key.path.contains(text.borrow().as_str())
                    })
            })
        };
        let shown = gtk::FilterListModel::new(Some(store.clone()), Some(filter.clone()));
        let sorted = gtk::SortListModel::new(Some(shown), view.sorter());
        sorted.set_incremental(true);
        let selection = gtk::MultiSelection::new(Some(sorted));
        view.set_model(Some(&selection));
        view.set_single_click_activate(false);
        let cells = Cells::default();
        let columns = [
            (Column::Name, gettext("Name")),
            // Translators: column header of the synchronization list: the size on the left side.
            (Column::LeftSize, gettext("Left size")),
            // Translators: column header: the modification date on the left side.
            (Column::LeftDate, gettext("Left date")),
            (Column::Action, gettext("Action")),
            // Translators: column header of the synchronization list: the size on the right side.
            (Column::RightSize, gettext("Right size")),
            // Translators: column header: the modification date on the right side.
            (Column::RightDate, gettext("Right date")),
            (Column::Status, gettext("Status")),
        ]
        .into_iter()
        .map(|(column, title)| {
            let widget = make_column(column, &title, &cells, state);
            view.append_column(&widget);
            (column, widget)
        })
        .collect();
        crate::appearance::name_order::resort_on_change(view);
        Self {
            view: view.clone(),
            store,
            filter,
            mode,
            text,
            selection,
            cells,
            columns,
        }
    }

    /// Runs `clicked` when the action of a row is clicked.
    pub(super) fn connect_action_clicked(&self, clicked: impl Fn(u32, usize) + 'static) {
        *self.cells.clicked.borrow_mut() = Some(Box::new(clicked));
    }

    /// Shows or hides the date and the size columns (narrow windows).
    pub(super) fn set_columns_shown(&self, sizes: bool, dates: bool) {
        for (column, widget) in &self.columns {
            match column {
                Column::LeftSize | Column::RightSize => widget.set_visible(sizes),
                Column::LeftDate | Column::RightDate => widget.set_visible(dates),
                _ => {}
            }
        }
    }

    /// The number of cells that exist (tests: none may pile up).
    #[cfg(test)]
    pub(super) fn cell_count(&self) -> usize {
        self.cells.slots.borrow().len()
    }

    /// Adds the items to the state and the list with one model change.
    pub(super) fn append(&self, state: &RefCell<State>, items: Vec<DiffItem>) {
        if items.is_empty() {
            return;
        }
        let keys: Vec<glib::BoxedAnyObject> = {
            let mut state = state.borrow_mut();
            let start = state.items.len();
            let keys = items
                .iter()
                .enumerate()
                .map(|(offset, item)| {
                    glib::BoxedAnyObject::new(Key {
                        index: start + offset,
                        status: Cell::new(item.status),
                        path: searched(item),
                    })
                })
                .collect();
            state.items.extend(items);
            keys
        };
        self.store.splice(self.store.n_items(), 0, &keys);
    }

    /// Empties the list (the state's items are reset by the caller).
    pub(super) fn clear(&self) {
        self.store.remove_all();
    }

    /// Applies the "Show" choice; rows that stay keep their selection.
    pub(super) fn set_mode(&self, mode: u32) {
        if self.mode.replace(mode) != mode {
            self.filter.changed(gtk::FilterChange::Different);
        }
    }

    /// Lists only the rows whose path contains `text`, ignoring case.
    pub(super) fn set_name_filter(&self, text: &str) {
        let text = text.to_lowercase();
        if *self.text.borrow() != text {
            *self.text.borrow_mut() = text;
            self.filter.changed(gtk::FilterChange::Different);
        }
    }

    /// Shows a freshly compared item in place of row `index`.
    pub(super) fn refresh_row(&self, state: &State, index: usize) {
        if let (Some(item), Some(object)) = (
            state.items.get(index),
            u32::try_from(index)
                .ok()
                .and_then(|index| self.store.item(index)),
        ) && let Some(object) = object.downcast_ref::<glib::BoxedAnyObject>()
        {
            let status = object.borrow::<Key>().status.replace(item.status);
            if status != item.status {
                self.filter.changed(gtk::FilterChange::Different);
            }
        }
        self.refill(state);
    }

    /// Updates the rows on screen after items changed.
    pub(super) fn refill(&self, state: &State) {
        for slot in self.cells.slots.borrow().values() {
            fill(slot, state, slot.index.get());
        }
    }

    /// Whether item `index` is listed under the current filters.
    pub(super) fn is_shown(&self, state: &State, index: usize) -> bool {
        state.items.get(index).is_some_and(|item| {
            visible(item.status, self.mode.get())
                && searched(item).contains(self.text.borrow().as_str())
        })
    }

    /// Number of listed rows.
    pub(super) fn shown_count(&self) -> u32 {
        self.selection.n_items()
    }

    /// The item index of the row at `position` of the list.
    pub(super) fn index_at(&self, position: u32) -> Option<usize> {
        self.selection.item(position).as_ref().and_then(key_index)
    }

    /// The position of item `index`, or of the listed item that follows it in
    /// the comparison order (else the last row).
    pub(super) fn position_near(&self, index: usize) -> Option<u32> {
        let mut next: Option<(usize, u32)> = None;
        for position in 0..self.shown_count() {
            let found = self.index_at(position)?;
            if found == index {
                return Some(position);
            }
            if found > index && next.is_none_or(|(best, _)| found < best) {
                next = Some((found, position));
            }
        }
        next.map(|(_, position)| position)
            .or_else(|| self.shown_count().checked_sub(1))
    }

    /// Item indexes of the selected rows, in list order.
    pub(super) fn selected_indices(&self) -> Vec<usize> {
        let selected = self.selection.selection();
        (0..selected.size())
            .filter_map(|n| self.index_at(selected.nth(u32::try_from(n).ok()?)))
            .collect()
    }

    /// The row (its list position and item index) that holds `widget`, which
    /// may be the row's own focus widget, a cell or a child of one.
    pub(super) fn row_of(&self, widget: &gtk::Widget) -> Option<(u32, usize)> {
        let rows = self.cells.rows();
        let view = self.view.upcast_ref::<gtk::Widget>();
        let mut current = Some(widget.clone());
        while let Some(candidate) = current {
            if candidate == *view {
                break;
            }
            let mut inside = rows
                .iter()
                .filter(|slot| slot.widget == candidate || slot.widget.is_ancestor(&candidate));
            // Exactly one row below it: `candidate` is in that row.
            if let (Some(slot), None) = (inside.next(), inside.next()) {
                return Some((slot.item.position(), slot.index.get()));
            }
            // A cell of another column: its row is further up.
            current = candidate.parent();
        }
        None
    }

    /// Scrolls to the row at `position` and gives it the keyboard focus; the
    /// list view does that once it has created the row, at the next layout
    /// (it only moves the focus within the list, so the list gets it first).
    pub(super) fn focus_position(&self, position: u32) {
        self.view.grab_focus();
        self.view
            .scroll_to(position, None, gtk::ListScrollFlags::FOCUS, None);
    }

    /// Moves the keyboard focus to the list, onto the first selected row.
    pub(super) fn focus(&self) {
        if self.shown_count() == 0 {
            return;
        }
        let selected = self.selection.selection();
        let position = if selected.is_empty() {
            0
        } else {
            selected.minimum()
        };
        if selected.is_empty() {
            self.selection.select_item(position, true);
        }
        self.focus_position(position);
    }

    /// The bounds of the row at item `index` in the list's coordinates, when
    /// it is on screen.
    pub(super) fn row_bounds(&self, index: usize) -> Option<gtk::graphene::Rect> {
        self.cells
            .rows()
            .iter()
            .find(|slot| slot.index.get() == index)
            .and_then(|slot| slot.widget.compute_bounds(&self.view))
    }
}

/// What a column sorts by.
fn compare_items(column: Column, a: &DiffItem, b: &DiffItem) -> Ordering {
    fn side(item: &DiffItem, left: bool) -> Option<&Entry> {
        if left {
            item.left.as_ref()
        } else {
            item.right.as_ref()
        }
    }
    let left = matches!(column, Column::LeftSize | Column::LeftDate);
    match column {
        Column::Name => NameOrder::current().compare_paths(&a.rel_path, &b.rel_path),
        Column::LeftSize | Column::RightSize => {
            let size = |item: &DiffItem| {
                side(item, left)
                    .filter(|entry| !entry.is_dir())
                    .and_then(|entry| entry.size)
            };
            size(a).cmp(&size(b))
        }
        Column::LeftDate | Column::RightDate => {
            let date = |item: &DiffItem| side(item, left).and_then(|entry| entry.modified);
            date(a).cmp(&date(b))
        }
        Column::Action => action_rank(a.action).cmp(&action_rank(b.action)),
        Column::Status => (a.status as u8).cmp(&(b.status as u8)),
    }
}

fn action_rank(action: SyncAction) -> u8 {
    match action {
        SyncAction::CopyToRight => 0,
        SyncAction::CopyToLeft => 1,
        SyncAction::DeleteLeft => 2,
        SyncAction::DeleteRight => 3,
        SyncAction::Skip => 4,
    }
}

/// The factory of a column's cells.
fn make_factory(
    column: Column,
    cells: &Cells,
    state: &Rc<RefCell<State>>,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    {
        let cells = cells.clone();
        factory.connect_setup(move |_, object| {
            let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let widget = build(column);
            widget.set_widget_name(cell_name(column));
            item.set_child(Some(&widget));
            let slot = Rc::new(Slot {
                item: item.clone(),
                column,
                widget,
                index: Cell::new(UNBOUND),
            });
            if let Some(button) = slot.widget.downcast_ref::<gtk::Button>() {
                let weak = Rc::downgrade(&slot);
                let clicked = cells.clicked.clone();
                button.connect_clicked(move |_| {
                    if let Some(slot) = weak.upgrade()
                        && slot.index.get() != UNBOUND
                        && let Some(clicked) = &*clicked.borrow()
                    {
                        clicked(slot.item.position(), slot.index.get());
                    }
                });
            }
            cells
                .slots
                .borrow_mut()
                .insert((item.clone(), column), slot);
        });
    }
    {
        let cells = cells.clone();
        let state = state.clone();
        factory.connect_bind(move |_, object| {
            let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let Some(index) = item.item().as_ref().and_then(key_index) else {
                return;
            };
            let Some(slot) = cells.find(item, column) else {
                return;
            };
            slot.index.set(index);
            if column == Column::Name {
                slot.widget.set_widget_name(ROW_NAME);
            }
            if let Ok(state) = state.try_borrow() {
                fill(&slot, &state, index);
            }
        });
    }
    {
        let cells = cells.clone();
        factory.connect_unbind(move |_, object| {
            if let Some(item) = object.downcast_ref::<gtk::ListItem>()
                && let Some(slot) = cells.find(item, column)
            {
                slot.index.set(UNBOUND);
                if column == Column::Name {
                    slot.widget.set_widget_name(UNBOUND_NAME);
                }
            }
        });
    }
    {
        let cells = cells.clone();
        factory.connect_teardown(move |_, object| {
            if let Some(item) = object.downcast_ref::<gtk::ListItem>() {
                cells.slots.borrow_mut().remove(&(item.clone(), column));
            }
        });
    }
    factory
}

fn make_column(
    column: Column,
    title: &str,
    cells: &Cells,
    state: &Rc<RefCell<State>>,
) -> gtk::ColumnViewColumn {
    let factory = make_factory(column, cells, state);
    let widget = gtk::ColumnViewColumn::new(Some(title), Some(factory));
    let sorter = {
        let state = state.clone();
        gtk::CustomSorter::new(move |a, b| {
            let order = key_index(a)
                .zip(key_index(b))
                .and_then(|(a, b)| {
                    let state = state.try_borrow().ok()?;
                    Some(compare_items(
                        column,
                        state.items.get(a)?,
                        state.items.get(b)?,
                    ))
                })
                .unwrap_or(Ordering::Equal);
            order.into()
        })
    };
    widget.set_sorter(Some(&sorter));
    widget.set_resizable(true);
    match column {
        Column::Name => widget.set_expand(true),
        Column::LeftSize | Column::RightSize => widget.set_fixed_width(96),
        Column::LeftDate | Column::RightDate => widget.set_fixed_width(150),
        Column::Action => widget.set_fixed_width(190),
        Column::Status => widget.set_fixed_width(120),
    }
    widget
}
