//! Multi-selection, the context menu and the selection shortcuts of the
//! Synchronize results list.
//!
//! The selection only chooses which rows a command applies to. A row's planned
//! action is independent of it, and the Synchronize button still runs the
//! planned actions of all rows. Selection commands act on visible rows only
//! (rows hidden by the "Show" filter are never selected).

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::redundant_closure_for_method_calls,
    clippy::too_many_lines
)]

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use lcmd_core::{DiffItem, DiffStatus, SyncAction, apply_action};

use super::results::Results;
use super::{State, skipped_note, update_summary};
use crate::i18n::{Fill, gettext};
use lcmd_core::n_;

/// Selection by status: (action target, menu label).
pub(super) const STATUS_CHOICES: [(&str, &str); 7] = [
    ("only-left", n_!("Only left")),
    ("only-right", n_!("Only right")),
    ("left-newer", n_!("Left newer")),
    ("right-newer", n_!("Right newer")),
    ("different", n_!("Different")),
    ("mismatch", n_!("Type mismatch")),
    ("same", n_!("Same")),
];

/// Selection by planned action: (action target, menu label).
pub(super) const ACTION_CHOICES: [(&str, &str); 4] = [
    ("copy-right", n_!("Copy →")),
    ("copy-left", n_!("Copy ←")),
    ("delete", n_!("Deletions")),
    ("skip", n_!("Skip")),
];

/// Whether `item` has the status named by a "Select by status" target.
pub(super) fn matches_status(key: &str, item: &DiffItem) -> bool {
    let status = match key {
        "only-left" => DiffStatus::OnlyLeft,
        "only-right" => DiffStatus::OnlyRight,
        "left-newer" => DiffStatus::Newer,
        "right-newer" => DiffStatus::Older,
        "different" => DiffStatus::Different,
        "mismatch" => DiffStatus::TypeMismatch,
        "same" => DiffStatus::Same,
        _ => return false,
    };
    item.status == status
}

/// Whether `item` plans the action named by a "Select by action" target.
pub(super) fn matches_action(key: &str, item: &DiffItem) -> bool {
    match key {
        "copy-right" => item.action == SyncAction::CopyToRight,
        "copy-left" => item.action == SyncAction::CopyToLeft,
        "delete" => matches!(
            item.action,
            SyncAction::DeleteLeft | SyncAction::DeleteRight
        ),
        "skip" => item.action == SyncAction::Skip,
        _ => false,
    }
}

/// The commands that set an action: (action name, action, menu label).
const SET_ACTIONS: [(&str, Option<SyncAction>, &str); 6] = [
    ("copy-right", Some(SyncAction::CopyToRight), n_!("Copy →")),
    ("copy-left", Some(SyncAction::CopyToLeft), n_!("Copy ←")),
    (
        "delete-left",
        Some(SyncAction::DeleteLeft),
        n_!("Delete left"),
    ),
    (
        "delete-right",
        Some(SyncAction::DeleteRight),
        n_!("Delete right"),
    ),
    ("skip", Some(SyncAction::Skip), n_!("Skip (do nothing)")),
    ("default", None, n_!("Default action")),
];

/// See [`Ui::row_compared`]; unset where there is no list to update.
type RowCompared = Rc<RefCell<Option<Box<dyn Fn()>>>>;

/// What the actions, keys and menus of the list work on. A handler of one of
/// these widgets holds it weakly ([`Ui::weakly`]), or they would keep each other
/// and the whole page in memory; what closes the page holds it.
#[derive(Clone)]
pub(super) struct Ui(Rc<Parts>);

impl std::ops::Deref for Ui {
    type Target = Parts;

    fn deref(&self) -> &Parts {
        &self.0
    }
}

pub(super) struct Parts {
    pub state: Rc<RefCell<State>>,
    pub results: Results,
    pub summary: gtk::Label,
    pub sync: gtk::Button,
    /// The line above the summary; it can hold why a synchronization was
    /// refused.
    status: gtk::Label,
    pub group: gio::SimpleActionGroup,
    quiet: Rc<Cell<bool>>,
    /// Whether the compare view is shown; the list shortcuts are off then.
    pub compare_open: Rc<Cell<bool>>,
    /// Updates what is around the list after one row was compared again.
    pub row_compared: RowCompared,
    /// The row a context menu was opened on (target of "Compare").
    pub menu_row: Rc<Cell<Option<usize>>>,
    popover: gtk::PopoverMenu,
}

impl Ui {
    /// `run` with this, as long as the page exists.
    pub(super) fn weakly(&self, run: impl Fn(&Self) + 'static) -> impl Fn() + 'static {
        let weak = Rc::downgrade(&self.0);
        move || {
            if let Some(ui) = weak.upgrade() {
                run(&Self(ui));
            }
        }
    }

    pub(super) fn downgrade(&self) -> Weak<Parts> {
        Rc::downgrade(&self.0)
    }

    pub(super) fn upgrade(weak: &Weak<Parts>) -> Option<Self> {
        weak.upgrade().map(Self)
    }

    fn selected_indices(&self) -> Vec<usize> {
        self.results.selected_indices()
    }

    /// Runs bulk selection changes with the change handler suppressed, then
    /// refreshes once.
    fn bulk(&self, change: impl FnOnce(&Self)) {
        self.quiet.set(true);
        change(self);
        self.quiet.set(false);
        self.selection_changed();
    }

    pub(super) fn select_all(&self) {
        self.bulk(|ui| {
            ui.results.selection.select_all();
        });
    }

    pub(super) fn select_none(&self) {
        self.bulk(|ui| {
            ui.results.selection.unselect_all();
        });
    }

    pub(super) fn invert(&self) {
        self.bulk(|ui| {
            let count = ui.results.shown_count();
            let selection = &ui.results.selection;
            let all = gtk::Bitset::new_range(0, count);
            all.subtract(&selection.selection());
            selection.set_selection(&all, &gtk::Bitset::new_range(0, count));
        });
    }

    /// Replaces the selection by the visible rows whose item matches.
    pub(super) fn select_where(&self, matches: impl Fn(&DiffItem) -> bool) {
        self.bulk(|ui| {
            let count = ui.results.shown_count();
            let hits = gtk::Bitset::new_empty();
            {
                let state = ui.state.borrow();
                for position in 0..count {
                    if ui
                        .results
                        .index_at(position)
                        .and_then(|index| state.items.get(index))
                        .is_some_and(&matches)
                    {
                        hits.add(position);
                    }
                }
            }
            ui.results
                .selection
                .set_selection(&hits, &gtk::Bitset::new_range(0, count));
        });
    }

    /// Hidden rows are not in the list, so they lose their selection on their
    /// own; this refreshes what depends on the selection.
    pub(super) fn drop_hidden_from_selection(&self) {
        self.bulk(|_| {});
    }

    /// Updates the count in the summary and which commands are enabled.
    pub(super) fn selection_changed(&self) {
        if self.quiet.get() {
            return;
        }
        let selected = self.selected_indices();
        {
            let mut state = self.state.borrow_mut();
            state.selected = selected.len();
            state.note.clear();
            update_summary(&state, &self.summary, &self.sync);
        }
        let state = self.state.borrow();
        let enable = |name: &str, enabled: bool| {
            if let Some(action) = self
                .group
                .lookup_action(name)
                .and_downcast::<gio::SimpleAction>()
            {
                action.set_enabled(enabled);
            }
        };
        for (name, action, _) in SET_ACTIONS {
            let valid = selected.iter().any(|&index| {
                state.items.get(index).is_some_and(|item| {
                    item.allows(action.unwrap_or(lcmd_core::default_action(item.status)))
                })
            });
            enable(name, valid);
        }
        enable("copy-path", !selected.is_empty());
        enable(
            "cycle",
            selected.iter().any(|&index| {
                state
                    .items
                    .get(index)
                    .is_some_and(|item| item.next_action().is_some())
            }),
        );
        enable(
            "compare",
            selected.iter().any(|&index| {
                state
                    .items
                    .get(index)
                    .is_some_and(super::compare_view::comparable)
            }),
        );
    }

    fn apply(&self, action: Option<SyncAction>) {
        self.apply_to(&self.selected_indices(), action);
    }

    fn apply_to(&self, selected: &[usize], action: Option<SyncAction>) {
        let mut state = self.state.borrow_mut();
        let outcome = apply_action(&mut state.items, selected, action);
        self.results.refill(&state);
        let mut notes = Vec::new();
        if outcome.total > 0 {
            // Translators: {applied} and {total} are numbers of rows.
            notes.push(
                gettext("applied to {applied} of {total}")
                    .fill(&[("applied", &outcome.applied), ("total", &outcome.total)]),
            );
        }
        if !outcome.skipped.is_empty() {
            notes.push(skipped_note(outcome.skipped.len()));
        }
        if !notes.is_empty() {
            state.note = notes.join(" · ");
        }
        update_summary(&state, &self.summary, &self.sync);
        // A refusal was about the actions as they were.
        if std::mem::take(&mut state.refused) {
            self.status.set_label(&super::compared_status(&state));
            self.status.remove_css_class("error");
        }
    }

    /// Moves the planned action of the selected rows (or of the focused row)
    /// on to the next one that deletes and replaces nothing.
    fn cycle(&self) {
        let selected = self.selected_indices();
        let lead = self
            .focused_index()
            .filter(|index| selected.contains(index));
        let next = {
            let state = self.state.borrow();
            lead.iter()
                .chain(selected.iter())
                .find_map(|&index| state.items.get(index)?.next_action())
        };
        let Some(next) = next else { return };
        let targets: Vec<usize> = {
            let state = self.state.borrow();
            selected
                .into_iter()
                .filter(|&index| {
                    state
                        .items
                        .get(index)
                        // A copy on a type mismatch would replace: never cycled.
                        .is_some_and(|item| {
                            next == SyncAction::Skip || item.status != DiffStatus::TypeMismatch
                        })
                })
                .collect()
        };
        self.apply_to(&targets, Some(next));
    }

    /// The action cell of a row was clicked: the next harmless action, or the
    /// menu where every other choice deletes something.
    fn action_clicked(&self, position: u32, index: usize) {
        let next = self
            .state
            .borrow()
            .items
            .get(index)
            .and_then(DiffItem::next_action);
        match next {
            Some(next) => self.apply_to(&[index], Some(next)),
            None => self.popup_menu_at(Some((position, index))),
        }
    }

    /// The index of the row with the keyboard focus.
    pub(super) fn focused_index(&self) -> Option<usize> {
        focus_of(self.results.view.upcast_ref())
            .and_then(|focus| self.results.row_of(&focus))
            .map(|(_, index)| index)
    }

    /// Selects the row of `position` unless it is part of the selection, and
    /// opens the context menu at it.
    fn popup_menu_at(&self, row: Option<(u32, usize)>) {
        if let Some((position, _)) = row
            && !self.results.selection.is_selected(position)
        {
            self.bulk(|ui| {
                ui.results.selection.select_item(position, true);
            });
        }
        let row = row
            .map(|(_, index)| index)
            .or_else(|| self.selected_indices().first().copied());
        self.menu_row.set(row);
        let rect = row
            .and_then(|index| self.results.row_bounds(index))
            .map_or_else(
                || gtk::gdk::Rectangle::new(0, 0, 1, 1),
                |bounds| {
                    gtk::gdk::Rectangle::new(
                        bounds.x() as i32,
                        bounds.y() as i32,
                        1,
                        bounds.height() as i32,
                    )
                },
            );
        self.popup(rect);
    }

    /// The Menu key and Shift+F10: the menu of the focused row.
    pub(super) fn popup_menu(&self) {
        let row =
            focus_of(self.results.view.upcast_ref()).and_then(|focus| self.results.row_of(&focus));
        self.popup_menu_at(row);
    }

    /// Selects or unselects the focused row; false when no row has the focus.
    pub(super) fn toggle_focused(&self) -> bool {
        let Some((position, _)) =
            focus_of(self.results.view.upcast_ref()).and_then(|focus| self.results.row_of(&focus))
        else {
            return false;
        };
        let selection = &self.results.selection;
        if selection.is_selected(position) {
            selection.unselect_item(position);
        } else {
            selection.select_item(position, false);
        }
        true
    }

    fn copy_paths(&self) {
        let state = self.state.borrow();
        let text = self
            .selected_indices()
            .iter()
            .filter_map(|&index| state.items.get(index))
            .map(|item| item.shown_path().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            self.results.view.clipboard().set_text(&text);
        }
    }

    /// Opens the context menu with the (possibly adjusted) selection.
    fn popup(&self, rect: gtk::gdk::Rectangle) {
        let popover = &self.popover;
        // The rectangle is in list coordinates; the popover is parented higher up.
        let rect = popover
            .parent()
            .and_then(|host| {
                self.results.view.compute_point(
                    &host,
                    &gtk::graphene::Point::new(rect.x() as f32, rect.y() as f32),
                )
            })
            .map_or(rect, |point| {
                gtk::gdk::Rectangle::new(
                    point.x() as i32,
                    point.y() as i32,
                    rect.width(),
                    rect.height(),
                )
            });
        popover.set_pointing_to(Some(&rect));
        popover.popup();
    }
}

fn menu_model() -> gio::Menu {
    let menu = gio::Menu::new();
    let compare = gio::Menu::new();
    compare.append(Some(&gettext("Compare side by side")), Some("sync.compare"));
    menu.append_section(None, &compare);
    let actions = gio::Menu::new();
    for (name, _, label) in SET_ACTIONS {
        actions.append(Some(&gettext(label)), Some(&format!("sync.{name}")));
    }
    menu.append_section(None, &actions);
    let selection = gio::Menu::new();
    selection.append(Some(&gettext("Select all")), Some("sync.select-all"));
    selection.append(Some(&gettext("Select none")), Some("sync.select-none"));
    selection.append(Some(&gettext("Invert selection")), Some("sync.invert"));
    let by_status = gio::Menu::new();
    for (key, label) in STATUS_CHOICES {
        by_status.append(
            Some(&gettext(label)),
            Some(&format!("sync.select-status::{key}")),
        );
    }
    selection.append_submenu(Some(&gettext("Select by status")), &by_status);
    let by_action = gio::Menu::new();
    for (key, label) in ACTION_CHOICES {
        by_action.append(
            Some(&gettext(label)),
            Some(&format!("sync.select-action::{key}")),
        );
    }
    selection.append_submenu(Some(&gettext("Select by action")), &by_action);
    menu.append_section(None, &selection);
    let other = gio::Menu::new();
    other.append(Some(&gettext("Copy path")), Some("sync.copy-path"));
    menu.append_section(None, &other);
    menu
}

/// The widget with the keyboard focus in the window holding `widget`.
pub(super) fn focus_of(widget: &gtk::Widget) -> Option<gtk::Widget> {
    widget
        .root()
        .and_then(|root| gtk::prelude::RootExt::focus(&root))
}

/// Whether keyboard focus is in a text field, where the selection shortcuts
/// must not steal keys.
pub(super) fn editing_text(window: &gtk::Widget) -> bool {
    let mut widget = focus_of(window);
    while let Some(current) = widget {
        if current.is::<gtk::Editable>() {
            return true;
        }
        widget = current.parent();
    }
    false
}

/// Wires selection, the context menu and the actions.
pub(super) fn install(
    window: &gtk::Widget,
    state: &Rc<RefCell<State>>,
    results: &Results,
    summary: &gtk::Label,
    sync: &gtk::Button,
    status: &gtk::Label,
) -> Ui {
    let rows = results.view.clone();
    let popover = gtk::PopoverMenu::from_model(Some(&menu_model()));
    let ui = Ui(Rc::new(Parts {
        state: state.clone(),
        results: results.clone(),
        summary: summary.clone(),
        sync: sync.clone(),
        status: status.clone(),
        group: gio::SimpleActionGroup::new(),
        quiet: Rc::new(Cell::new(false)),
        compare_open: Rc::new(Cell::new(false)),
        row_compared: Rc::default(),
        menu_row: Rc::new(Cell::new(None)),
        popover: popover.clone(),
    }));
    let add = |name: &str, run: Box<dyn Fn()>| {
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate(move |_, _| run());
        ui.group.add_action(&action);
    };
    for (name, action, _) in SET_ACTIONS {
        add(name, Box::new(ui.weakly(move |ui| ui.apply(action))));
        if let Some(action) = ui
            .group
            .lookup_action(name)
            .and_downcast::<gio::SimpleAction>()
        {
            action.set_enabled(false);
        }
    }
    add("select-all", Box::new(ui.weakly(Ui::select_all)));
    add("select-none", Box::new(ui.weakly(Ui::select_none)));
    add("invert", Box::new(ui.weakly(Ui::invert)));
    {
        add("copy-path", Box::new(ui.weakly(Ui::copy_paths)));
        if let Some(action) = ui
            .group
            .lookup_action("copy-path")
            .and_downcast::<gio::SimpleAction>()
        {
            action.set_enabled(false);
        }
    }
    for (name, by_status) in [("select-status", true), ("select-action", false)] {
        let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
        let weak = ui.downgrade();
        action.connect_activate(move |_, parameter| {
            let (Some(me), Some(key)) = (
                Ui::upgrade(&weak),
                parameter.and_then(glib::Variant::str).map(str::to_owned),
            ) else {
                return;
            };
            if by_status {
                me.select_where(|item| matches_status(&key, item));
            } else {
                me.select_where(|item| matches_action(&key, item));
            }
        });
        ui.group.add_action(&action);
    }
    {
        // Its handler is connected by the compare view.
        let action = gio::SimpleAction::new("compare", None);
        action.set_enabled(false);
        ui.group.add_action(&action);
    }
    window.insert_action_group("sync", Some(&ui.group));

    {
        let changed = ui.weakly(Ui::selection_changed);
        results
            .selection
            .connect_selection_changed(move |_, _, _| changed());
    }

    {
        let cycle = ui.weakly(Ui::cycle);
        let action = gio::SimpleAction::new("cycle", None);
        action.set_enabled(false);
        action.connect_activate(move |_, _| cycle());
        ui.group.add_action(&action);
    }
    {
        let ui = ui.downgrade();
        results.connect_action_clicked(move |position, index| {
            if let Some(ui) = Ui::upgrade(&ui) {
                ui.action_clicked(position, index);
            }
        });
    }

    popover.set_widget_name("sync-context-menu");
    popover.set_has_arrow(false);
    popover.set_halign(gtk::Align::Start);
    // Not a child of the list itself, so the list's children stay its rows.
    let host = rows
        .ancestor(gtk::ScrolledWindow::static_type())
        .unwrap_or_else(|| rows.clone().upcast());
    popover.set_parent(&host);
    {
        let popover = popover.clone();
        host.connect_destroy(move |_| popover.unparent());
    }

    // Right click: an unselected row becomes the only selected row first.
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_SECONDARY);
    {
        let ui = ui.downgrade();
        click.connect_pressed(move |gesture, _, x, y| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            let Some(ui) = Ui::upgrade(&ui) else {
                return;
            };
            let row = ui
                .results
                .view
                .pick(x, y, gtk::PickFlags::DEFAULT)
                .and_then(|widget| ui.results.row_of(&widget));
            ui.menu_row.set(row.map(|(_, index)| index));
            if let Some((position, _)) = row
                && !ui.results.selection.is_selected(position)
            {
                ui.bulk(|ui| {
                    ui.results.selection.select_item(position, true);
                });
            }
            ui.popup(gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1));
        });
    }
    rows.add_controller(click);
    ui
}

/// The menu of the "more actions" button: what deletes is only here, in the
/// context menu and on its keys.
pub(super) fn more_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let delete = gio::Menu::new();
    delete.append(Some(&gettext("Delete left")), Some("sync.delete-left"));
    delete.append(Some(&gettext("Delete right")), Some("sync.delete-right"));
    menu.append_section(None, &delete);
    let other = gio::Menu::new();
    other.append(Some(&gettext("Default action")), Some("sync.default"));
    other.append(Some(&gettext("Compare side by side")), Some("sync.compare"));
    other.append(Some(&gettext("Copy path")), Some("sync.copy-path"));
    menu.append_section(None, &other);
    menu
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcmd_core::{Entry, EntryKind, Location};

    fn item(status: DiffStatus, action: SyncAction) -> DiffItem {
        let entry = Some(Entry {
            name: "x".into(),
            location: Location::local("/x"),
            kind: EntryKind::File,
            size: Some(1),
            modified: None,
            created: None,
            attrs: lcmd_core::Attrs::default(),
            content_type: None,
            extra: lcmd_core::Properties::default(),
        });
        DiffItem {
            rel_path: "x".into(),
            right_path: None,
            clash: None,
            left: entry.clone(),
            right: entry,
            status,
            action,
            left_via_link: false,
            right_via_link: false,
        }
    }

    #[test]
    fn status_and_action_selectors() {
        let only_left = item(DiffStatus::OnlyLeft, SyncAction::CopyToRight);
        assert!(matches_status("only-left", &only_left));
        assert!(!matches_status("same", &only_left));
        assert!(!matches_status("nonsense", &only_left));
        for (key, _) in STATUS_CHOICES {
            let hits = [
                DiffStatus::OnlyLeft,
                DiffStatus::OnlyRight,
                DiffStatus::Newer,
                DiffStatus::Older,
                DiffStatus::Different,
                DiffStatus::TypeMismatch,
                DiffStatus::Same,
            ]
            .into_iter()
            .filter(|&status| matches_status(key, &item(status, SyncAction::Skip)))
            .count();
            assert_eq!(hits, 1, "{key} selects exactly one status");
        }
        assert!(matches_action("copy-right", &only_left));
        assert!(!matches_action("skip", &only_left));
        assert!(matches_action(
            "delete",
            &item(DiffStatus::OnlyRight, SyncAction::DeleteRight)
        ));
        assert!(matches_action(
            "delete",
            &item(DiffStatus::OnlyLeft, SyncAction::DeleteLeft)
        ));
    }
}
