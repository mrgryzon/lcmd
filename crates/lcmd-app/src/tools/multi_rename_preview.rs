//! The preview list of Multi-rename: old name, new name and status, one row per
//! item, in a `GtkColumnView`.
//!
//! The model holds only the items' indices; the texts are in a shared vector
//! that the cells read when they are bound, so a rebuild of a large preview
//! refills the few cells on screen instead of the model.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::pango;
use gtk::prelude::*;
use lcmd_core::rename::changed_span;

use crate::i18n::{Fill, gettext, pgettext};

/// What happens to an item.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum RowState {
    #[default]
    Unchanged,
    Changes,
    Problem,
    /// The file lacks a value its new name needs: it keeps its name.
    Skipped,
    Renamed,
}

/// One row of the preview.
#[derive(Clone, Default)]
pub(super) struct RowView {
    pub old: String,
    pub new: String,
    pub status: String,
    pub state: RowState,
    pub directory: bool,
}

/// Which rows are listed; the numbers are the positions in the "Show" list.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Show {
    All,
    Changes,
    Problems,
}

impl Show {
    pub(super) fn from_position(position: u32) -> Self {
        match position {
            1 => Self::Changes,
            2 => Self::Problems,
            _ => Self::All,
        }
    }

    fn includes(self, state: RowState) -> bool {
        match self {
            Self::All => true,
            Self::Changes => state != RowState::Unchanged,
            Self::Problems => matches!(state, RowState::Problem | RowState::Skipped),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Column {
    Old,
    New,
    Status,
}

/// What a column header needs around its title.
const HEADER_PADDING: i32 = 28;

/// The cells that exist, from their setup to their teardown.
type Cells = Rc<RefCell<HashMap<(gtk::ListItem, Column), gtk::Widget>>>;

#[derive(Clone)]
pub(super) struct Preview {
    pub view: gtk::ColumnView,
    pub selection: gtk::SingleSelection,
    pub old_column: gtk::ColumnViewColumn,
    status_column: gtk::ColumnViewColumn,
    store: gio::ListStore,
    filter: gtk::CustomFilter,
    show: Rc<Cell<Show>>,
    pub rows: Rc<RefCell<Vec<RowView>>>,
    cells: Cells,
    /// The window is narrow: the status is its icon only.
    compact: Rc<Cell<bool>>,
}

fn index_of(object: &glib::Object) -> Option<usize> {
    object
        .downcast_ref::<glib::BoxedAnyObject>()
        .map(|object| *object.borrow::<usize>())
}

fn label() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_xalign(0.0);
    label.set_ellipsize(pango::EllipsizeMode::Middle);
    label.set_hexpand(true);
    label
}

fn build(column: Column) -> gtk::Widget {
    match column {
        Column::New => label().upcast(),
        Column::Old | Column::Status => {
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let image = gtk::Image::new();
            crate::a11y::hide(&image);
            content.append(&image);
            let text = label();
            if column == Column::Status {
                text.set_ellipsize(pango::EllipsizeMode::End);
            }
            content.append(&text);
            content.upcast()
        }
    }
}

fn set_text(label: &gtk::Label, text: &str, dim: bool) {
    label.set_text(text);
    label.set_tooltip_text((!text.is_empty()).then_some(text));
    label.remove_css_class("dim-label");
    if dim {
        label.add_css_class("dim-label");
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Bold and underline on the part of the new name that differs, so that the
/// change does not rest on colour.
fn mark_change(label: &gtk::Label, row: &RowView) {
    let range = changed_span(&row.old, &row.new);
    if range.is_empty() || row.state == RowState::Unchanged {
        label.set_attributes(None);
        return;
    }
    let (Ok(start), Ok(end)) = (u32::try_from(range.start), u32::try_from(range.end)) else {
        return;
    };
    let attributes = pango::AttrList::new();
    let mut bold = pango::AttrInt::new_weight(pango::Weight::Bold);
    bold.set_start_index(start);
    bold.set_end_index(end);
    attributes.insert(bold);
    let mut underline = pango::AttrInt::new_underline(pango::Underline::Single);
    underline.set_start_index(start);
    underline.set_end_index(end);
    attributes.insert(underline);
    label.set_attributes(Some(&attributes));
}

fn parts(widget: &gtk::Widget) -> Option<(gtk::Image, gtk::Label)> {
    Some((
        widget.first_child().and_downcast::<gtk::Image>()?,
        widget.last_child().and_downcast::<gtk::Label>()?,
    ))
}

fn fill(
    item: &gtk::ListItem,
    widget: &gtk::Widget,
    column: Column,
    rows: &[RowView],
    compact: bool,
) {
    let Some(row) = item
        .item()
        .as_ref()
        .and_then(index_of)
        .and_then(|i| rows.get(i))
    else {
        return;
    };
    let dim = row.state == RowState::Unchanged;
    match column {
        Column::New => {
            if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                set_text(label, &row.new, dim);
                mark_change(label, row);
            }
        }
        Column::Old => {
            let Some((icon, label)) = parts(widget) else {
                return;
            };
            crate::appearance::kept_icons::show(
                &icon,
                &crate::panel::entry_object::icon_for_kind(&row.old, row.directory, false),
            );
            set_text(&label, &row.old, dim);
            item.set_accessible_label(
                // Translators: how a screen reader reads a row of the multi-rename
                // preview; {old} and {new} are file names, {status} what happens.
                &gettext("{old}, new name {new}, {status}").fill(&[
                    ("old", &row.old),
                    ("new", &row.new),
                    ("status", &row.status),
                ]),
            );
        }
        Column::Status => {
            let Some((icon, label)) = parts(widget) else {
                return;
            };
            let name = match row.state {
                RowState::Unchanged => None,
                RowState::Changes => Some("go-next-symbolic"),
                RowState::Problem => Some("dialog-error-symbolic"),
                RowState::Skipped => Some("dialog-warning-symbolic"),
                RowState::Renamed => Some("object-select-symbolic"),
            };
            icon.set_icon_name(name);
            icon.set_visible(name.is_some() || compact);
            for widget in [icon.upcast_ref::<gtk::Widget>(), label.upcast_ref()] {
                widget.remove_css_class("error");
                widget.remove_css_class("warning");
            }
            // A parse error spans lines; a row has one.
            set_text(&label, &one_line(&row.status), dim);
            if row.state == RowState::Problem {
                icon.add_css_class("error");
                label.add_css_class("error");
            }
            if row.state == RowState::Skipped {
                icon.add_css_class("warning");
                label.add_css_class("warning");
            }
            label.set_visible(!compact);
            widget.set_tooltip_text(Some(&row.status));
        }
    }
}

impl Preview {
    /// A preview of `count` items in `view`.
    pub(super) fn new(view: &gtk::ColumnView, rows: Vec<RowView>) -> Self {
        let count = rows.len();
        let rows = Rc::new(RefCell::new(rows));
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let indices: Vec<glib::BoxedAnyObject> =
            (0..count).map(glib::BoxedAnyObject::new).collect();
        store.extend_from_slice(&indices);
        let show = Rc::new(Cell::new(Show::All));
        let filter = {
            let show = Rc::clone(&show);
            let rows = Rc::clone(&rows);
            gtk::CustomFilter::new(move |object| {
                show.get() == Show::All
                    || index_of(object)
                        .and_then(|i| rows.borrow().get(i).map(|row| row.state))
                        .is_some_and(|state| show.get().includes(state))
            })
        };
        let shown = gtk::FilterListModel::new(Some(store.clone()), Some(filter.clone()));
        let selection = gtk::SingleSelection::new(Some(shown));
        selection.set_can_unselect(false);
        view.set_model(Some(&selection));
        crate::a11y::name_list(view, &gettext("Preview of the new names"));
        let cells: Cells = Rc::default();
        let compact = Rc::new(Cell::new(false));
        let columns: Vec<gtk::ColumnViewColumn> = [
            (Column::Old, gettext("Old name")),
            (Column::New, gettext("New name")),
            // Translators: column header of the preview table: what happens to the item.
            (Column::Status, pgettext("column header", "Status")),
        ]
        .into_iter()
        .map(|(column, title)| {
            let factory = gtk::SignalListItemFactory::new();
            {
                let cells = Rc::clone(&cells);
                factory.connect_setup(move |_, item| {
                    let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                        return;
                    };
                    let widget = build(column);
                    item.set_child(Some(&widget));
                    cells.borrow_mut().insert((item.clone(), column), widget);
                });
            }
            {
                let cells = Rc::clone(&cells);
                let rows = Rc::clone(&rows);
                let compact = Rc::clone(&compact);
                factory.connect_bind(move |_, item| {
                    let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                        return;
                    };
                    let widget = cells.borrow().get(&(item.clone(), column)).cloned();
                    if let Some(widget) = widget {
                        fill(item, &widget, column, &rows.borrow(), compact.get());
                    }
                });
            }
            {
                let cells = Rc::clone(&cells);
                factory.connect_teardown(move |_, item| {
                    if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                        cells.borrow_mut().remove(&(item.clone(), column));
                    }
                });
            }
            let widget = gtk::ColumnViewColumn::new(Some(&title), Some(factory));
            widget.set_expand(true);
            widget.set_resizable(true);
            view.append_column(&widget);
            widget
        })
        .collect();
        // The header of "Old name" sorts by name; the sorter itself orders
        // nothing (the order is that of the rename and set by the tool).
        columns[0].set_sorter(Some(&gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal)));
        Self {
            view: view.clone(),
            selection,
            old_column: columns[0].clone(),
            status_column: columns[2].clone(),
            store,
            filter,
            show,
            rows,
            cells,
            compact,
        }
    }

    /// Replaces the rows; selection and scroll position stay.
    pub(super) fn set_rows(&self, rows: Vec<RowView>) {
        debug_assert_eq!(rows.len(), self.store.n_items() as usize);
        *self.rows.borrow_mut() = rows;
        if self.show.get() != Show::All {
            self.filter.changed(gtk::FilterChange::Different);
        }
        self.refill();
    }

    pub(super) fn refill(&self) {
        let rows = self.rows.borrow();
        for ((item, column), widget) in self.cells.borrow().iter() {
            fill(item, widget, *column, &rows, self.compact.get());
        }
    }

    pub(super) fn show_mode(&self) -> Show {
        self.show.get()
    }

    pub(super) fn set_show(&self, show: Show) {
        if self.show.replace(show) != show {
            self.filter.changed(gtk::FilterChange::Different);
        }
    }

    /// The status column shows only its icon (narrow windows).
    pub(super) fn set_compact(&self, compact: bool) {
        self.compact.set(compact);
        // Narrow, the column holds the icon alone, but its header stays whole
        // in every language.
        let width = self.status_column.title().map_or(44, |title| {
            let (text, _) = self.view.create_pango_layout(Some(&title)).pixel_size();
            (text + HEADER_PADDING).max(44)
        });
        self.status_column
            .set_fixed_width(if compact { width } else { -1 });
        self.status_column.set_expand(!compact);
        self.refill();
    }

    /// The index (in the order of the rename) of the selected item.
    pub(super) fn selected_item(&self) -> Option<usize> {
        self.selection.selected_item().as_ref().and_then(index_of)
    }

    /// Selects the row of the item `index`, when it is listed.
    pub(super) fn select_item(&self, index: usize) {
        let position = (0..self.selection.n_items())
            .find(|&at| self.selection.item(at).as_ref().and_then(index_of) == Some(index));
        if let Some(position) = position {
            self.selection.set_selected(position);
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.selection.n_items() == 0
    }

    /// Gives the focus to the selected row.
    pub(super) fn focus(&self) {
        let selected = self.selection.selected();
        self.view.grab_focus();
        if selected != gtk::INVALID_LIST_POSITION {
            self.view.scroll_to(
                selected,
                None,
                gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT,
                None,
            );
        }
    }

    /// The number of cells that exist (tests: none may pile up).
    #[cfg(test)]
    pub(super) fn cell_count(&self) -> usize {
        self.cells.borrow().len()
    }
}
