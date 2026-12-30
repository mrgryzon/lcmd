use std::sync::Arc;
use std::time::Duration;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{EntryKey, Location};

use super::{EntryObject, NameKey, PanelView, Press, column_view, view_root};

impl PanelView {
    pub(crate) fn rename_entry(&self, entry: Arc<lcmd_core::Entry>, name: String, follow: bool) {
        if let Some(handler) = self.imp().rename.borrow().as_ref() {
            handler(entry, name, follow);
        }
    }

    /// Remember the text and the selection (or caret, as an empty range) of
    /// the editor of a row that is being recycled.
    pub(crate) fn stash_edit(&self, key: EntryKey, text: String, selection: (i32, i32)) {
        *self.imp().edit_stash.borrow_mut() = Some((key, text, selection));
    }

    /// Before the rows of the model are replaced: if the row with the open name
    /// editor is one of them, close the editor and keep what was typed for
    /// [`PanelView::restore_edit`]. GTK takes the focus from such a row before
    /// it unbinds it, and a focus-leave commits the half-typed name. `replaced`
    /// says whether the row at a model position goes. Returns the entry edited.
    pub(super) fn set_aside_edit(&self, replaced: impl Fn(usize) -> bool) -> Option<EntryKey> {
        let grid = self.imp().brief_mode.get();
        // Nothing of the maps stays borrowed: hiding the editor runs handlers.
        let (key, cell) = self
            .imp()
            .name_cells
            .borrow()
            .iter()
            .filter(|((in_grid, _), _)| *in_grid == grid)
            .filter_map(|(key, cell)| Some((key.clone(), cell.upgrade()?)))
            .find(|(_, cell)| cell.visible_child_name().as_deref() == Some("editor"))?;
        let item = self.imp().name_items.borrow().get(&key)?.upgrade()?;
        if !replaced(item.position() as usize) {
            return None;
        }
        let editor = cell.child_by_name("editor").and_downcast::<gtk::Entry>()?;
        let selection = editor
            .selection_bounds()
            .unwrap_or_else(|| (editor.position(), editor.position()));
        self.stash_edit(key.1.clone(), editor.text().to_string(), selection);
        cell.set_visible_child_name("display");
        Some(key.1)
    }

    /// Set (or clear) the location the cursor should move to as soon as a
    /// refreshed listing contains it.
    pub(crate) fn set_follow_target(&self, target: Option<Location>) {
        *self.active_content().imp().follow_target.borrow_mut() = target;
    }

    /// Whether the cursor of this tab is still to go to `target`.
    pub(crate) fn follows(&self, target: &Location) -> bool {
        self.imp().follow_target.borrow().as_ref() == Some(target)
    }

    /// Tests: the location the cursor still waits for.
    #[cfg(test)]
    pub(crate) fn follow_target_for_test(&self) -> Option<Location> {
        self.active_content().imp().follow_target.borrow().clone()
    }

    /// Whether a restored inline editor has not got the keyboard focus yet. A
    /// focus-leave that finds no focus owner in that state belongs to the
    /// recycled row, not to the user (decided by state, not by time).
    pub(crate) fn edit_restoring(&self) -> bool {
        self.imp().edit_restoring.get()
    }

    /// The restored editor got the keyboard focus (or was closed): later
    /// focus-leaves are the user's.
    pub(crate) fn end_edit_restoring(&self) {
        self.imp().edit_restoring.set(false);
    }

    pub(crate) fn clear_edit_stash(&self) {
        self.imp().edit_restoring.set(false);
        self.imp().edit_stash.borrow_mut().take();
    }

    /// Reopen the editor of a recycled row that was being edited.
    pub(crate) fn restore_edit(&self, key: &EntryKey, cell: &gtk::Stack, grid: bool) {
        if grid != self.imp().brief_mode.get() {
            return;
        }
        let stashed = {
            let mut stash = self.imp().edit_stash.borrow_mut();
            if stash.as_ref().is_some_and(|(stashed, _, _)| stashed == key) {
                stash.take()
            } else {
                None
            }
        };
        let Some((_, text, (start, end))) = stashed else {
            return;
        };
        let Some(editor) = cell.child_by_name("editor").and_downcast::<gtk::Entry>() else {
            return;
        };
        editor.set_text(&text);
        cell.set_visible_child_name("editor");
        // GTK may still deliver the focus-leave of the editor that was
        // unmapped with the old row, now that this one is visible: it must not
        // close the restored editor (and drop the stash of a later rebuild).
        self.imp().edit_restoring.set(true);
        glib::idle_add_local_once(move || {
            // Focusing selects everything; put back what was selected (the
            // base name of a just-opened editor) or the caret.
            editor.grab_focus();
            editor.select_region(start, end);
        });
    }

    /// Give the keyboard focus back to the list of the visible view, on the
    /// cursor row (a plain `grab_focus` would focus the first row).
    pub(crate) fn focus_list(&self) {
        // The view mode is kept by the panel of the visible tab, not by its host.
        if self.active_content().imp().brief_mode.get() {
            self.grid().grab_focus();
        } else {
            self.view().grab_focus();
        }
        self.focus_cursor_row();
    }

    /// Move the list's keyboard focus (not just its selection) to the cursor
    /// row, if the list has the focus.
    pub(crate) fn focus_cursor_row(&self) {
        let active = self.active_content();
        if active != *self {
            return active.focus_cursor_row();
        }
        let selected = self.imp().selection.get().unwrap().selected();
        if selected != gtk::INVALID_LIST_POSITION {
            self.scroll_to_position_with(selected, true);
        }
    }

    /// Whether the panel shows a page instead of its list (the error page, the
    /// diagnosis of a partition, the loading page).
    pub(crate) fn shows_status_page(&self) -> bool {
        self.active_content()
            .imp()
            .content_stack
            .visible_child_name()
            .is_some_and(|name| name != "list")
    }

    /// Whether the window's focus widget is in the visible list, also when the
    /// window itself is not active (then no widget has the `FOCUS_WITHIN` flag).
    pub(crate) fn list_holds_focus_widget(&self) -> bool {
        let list: gtk::Widget = if self.active_content().imp().brief_mode.get() {
            self.grid().upcast()
        } else {
            self.view().upcast()
        };
        self.root()
            .and_downcast::<gtk::Window>()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
            .is_some_and(|focus| focus == list || focus.is_ancestor(&list))
    }

    /// Whether the visible list (or one of its rows) has the keyboard focus.
    pub(crate) fn list_has_focus(&self) -> bool {
        let list: gtk::Widget = if self.active_content().imp().brief_mode.get() {
            self.grid().upcast()
        } else {
            self.view().upcast()
        };
        list.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN)
    }

    /// Report a context menu request (right click or key) at `(x, y)` in the
    /// coordinates of `widget`; `entry` is `None` on empty space. `shift`: with
    /// the Shift key down.
    pub(crate) fn context_click(
        &self,
        entry: Option<Arc<lcmd_core::Entry>>,
        widget: &gtk::Widget,
        x: f64,
        y: f64,
        shift: bool,
    ) {
        let active = self.active_content();
        if let Some(handler) = active.imp().context_click.borrow().as_ref() {
            handler(entry, widget, x, y, shift);
        }
    }

    /// The realised name cell of a row in the visible list, if any.
    pub(crate) fn name_cell_widget(&self, key: &EntryKey) -> Option<gtk::Stack> {
        let active = self.active_content();
        let brief = active.imp().brief_mode.get();
        active
            .imp()
            .name_cells
            .borrow()
            .get(&(brief, key.clone()))
            .and_then(glib::WeakRef::upgrade)
    }

    /// The point of the cursor row for a keyboard-opened context menu, in the
    /// coordinates of the returned widget (the list); the row's name cell is
    /// used when it is realised, else the top-left of the list.
    /// Whether the cursor row has been laid out (or is not shown at all), so that
    /// [`PanelView::cursor_anchor`] finds its place; right after a listing
    /// arrives the first layout may still be to come.
    pub(crate) fn cursor_row_laid_out(&self) -> bool {
        let active = self.active_content();
        active
            .selected_entry()
            .and_then(|entry| active.name_cell_widget(&entry.key()))
            .is_none_or(|cell| cell.width() > 0)
    }

    pub(crate) fn cursor_anchor(&self) -> (gtk::Widget, f64, f64) {
        let active = self.active_content();
        let brief = active.imp().brief_mode.get();
        let list: gtk::Widget = if brief {
            active.grid().upcast()
        } else {
            active.view().upcast()
        };
        let cell = active
            .selected_entry()
            .and_then(|entry| active.name_cell_widget(&entry.key()))
            .and_then(|cell| {
                let bounds = cell.compute_bounds(&list)?;
                Some((
                    f64::from(bounds.x()) + 24.0,
                    f64::from(bounds.y()) + f64::from(bounds.height()),
                ))
            });
        let (x, y) = cell.unwrap_or((24.0, 24.0));
        (list, x, y)
    }

    pub(crate) fn select_location(&self, location: &Location) -> bool {
        let selection = self.selection();
        let Some(position) = (0..selection.n_items()).find(|&index| {
            selection
                .item(index)
                .and_downcast::<EntryObject>()
                .and_then(|object| object.entry())
                .is_some_and(|entry| entry.location == *location)
        }) else {
            return false;
        };
        selection.set_selected(position);
        true
    }
    /// Registry key of the visible view's name cell of `key`.
    pub(super) fn name_key(&self, key: EntryKey) -> NameKey {
        (self.imp().brief_mode.get(), key)
    }
    pub(crate) fn register_name_cell(
        &self,
        key: EntryKey,
        cell: &gtk::Stack,
        item: &gtk::ListItem,
        grid: bool,
    ) {
        let key = (grid, key);
        self.imp()
            .name_items
            .borrow_mut()
            .insert(key.clone(), item.downgrade());
        self.imp()
            .name_cells
            .borrow_mut()
            .insert(key, cell.downgrade());
    }
    /// Notes a name cell without an editor; false once the panel has been
    /// renamed in, when a new cell gets its editor at once.
    pub(super) fn keep_name_cell(&self, cell: &gtk::Stack, item: &gtk::ListItem) -> bool {
        let imp = self.imp();
        if imp.name_editors_made.get() {
            return false;
        }
        note_waiting(&mut imp.cells_without_editor.borrow_mut(), cell, item);
        true
    }
    /// Gives every name cell its editor, those that wait for a row to show too:
    /// from the first rename on, the row an editor moves to has one.
    fn make_name_editors(&self) {
        self.imp().name_editors_made.set(true);
        for (cell, item) in self.imp().cells_without_editor.take() {
            if let Some((cell, item)) = cell.upgrade().zip(item.upgrade()) {
                column_view::add_name_editor(&cell, &item, &self.downgrade());
            }
        }
    }
    pub(crate) fn register_parent_cell(&self, cell: &gtk::Stack, item: &gtk::ListItem, grid: bool) {
        self.imp()
            .parent_cells
            .borrow_mut()
            .insert(grid, (cell.downgrade(), item.downgrade()));
    }
    pub(crate) fn unregister_name_cell(&self, key: &EntryKey, cell: &gtk::Stack, grid: bool) {
        let key = &(grid, key.clone());
        let mut cells = self.imp().name_cells.borrow_mut();
        if cells.get(key).and_then(glib::WeakRef::upgrade).as_ref() == Some(cell) {
            cells.remove(key);
            self.imp().name_items.borrow_mut().remove(key);
        }
    }
    pub fn begin_rename(&self) -> bool {
        let active = self.active_content();
        if active != *self {
            return active.begin_rename();
        }
        let Some(entry) = self.selected_entry() else {
            return false;
        };
        let label = self
            .imp()
            .name_cells
            .borrow()
            .get(&self.name_key(entry.key()))
            .and_then(glib::WeakRef::upgrade);
        if let Some(cell) = label {
            self.make_name_editors();
            let Some(editor) = cell.child_by_name("editor").and_downcast::<gtk::Entry>() else {
                return false;
            };
            let name = entry.name.to_string_lossy();
            editor.set_text(&name);
            cell.set_visible_child_name("editor");
            editor.grab_focus();
            let (start, end) = column_view::name_selection_range(&name, entry.is_dir_like());
            editor.select_region(start, end);
            // Focus handling finishes in a later main-loop iteration and may
            // reset the selection (select-on-focus), so apply it once more.
            let weak = editor.downgrade();
            let original = name.to_string();
            glib::idle_add_local_once(move || {
                if let Some(editor) = weak.upgrade()
                    && editor.is_mapped()
                    && editor.text() == original
                    && match editor.selection_bounds() {
                        // Only undo what focus handling did (caret reset to
                        // the start or everything selected), never the
                        // caret or selection the user or a caller set.
                        None => editor.position() == 0,
                        Some(bounds) => {
                            bounds == (0, i32::try_from(original.chars().count()).unwrap_or(0))
                                && bounds != (start, end)
                        }
                    }
                {
                    editor.select_region(start, end);
                }
            });
            true
        } else {
            false
        }
    }
    /// F2: edit the name of the cursor item in its row. Returns `false` when
    /// the view cannot edit in place (Thumbnails, Branch view) or there is no
    /// editable item (`..`, empty folder); the caller then uses the dialog.
    pub fn begin_inline_rename(&self) -> bool {
        let active = self.active_content();
        if active != *self {
            return active.begin_inline_rename();
        }
        let imp = self.imp();
        if imp.thumbnail_mode.get() || imp.location.borrow().as_ref().and_then(view_root).is_some()
        {
            return false;
        }
        let selected = imp.selection.get().unwrap().selected();
        if self.selected_entry().is_none() {
            return false;
        }
        self.begin_inline_rename_at(selected);
        true
    }

    /// Put the cursor on `position` and open its editor, scrolling the row into
    /// view first when it has not been created yet.
    pub(crate) fn begin_inline_rename_at(&self, position: u32) {
        self.imp().selection.get().unwrap().set_selected(position);
        self.scroll_to_position_with(position, false);
        let weak = self.downgrade();
        let mut attempts = 0;
        let mut attempt = move || {
            let Some(panel) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            attempts += 1;
            if panel.begin_rename() || attempts >= 25 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        };
        if attempt() == glib::ControlFlow::Continue {
            glib::timeout_add_local(Duration::from_millis(20), attempt);
        }
    }

    /// Position of the nearest editable item from the cursor in direction
    /// `delta` (-1 up, +1 down); `None` at either end. The `..` row is skipped.
    pub(crate) fn inline_rename_neighbour(&self, delta: i32) -> Option<u32> {
        let selection = self.imp().selection.get().unwrap();
        let current = selection.selected();
        if current == gtk::INVALID_LIST_POSITION {
            return None;
        }
        let mut position = i64::from(current);
        loop {
            position += i64::from(delta);
            let index = u32::try_from(position)
                .ok()
                .filter(|index| *index < selection.n_items())?;
            if selection
                .item(index)
                .and_downcast::<EntryObject>()
                .is_some_and(|object| object.entry().is_some())
            {
                return Some(index);
            }
        }
    }
    /// Key handling for an open name editor that has the keyboard focus:
    /// Escape, Up and Down (see `column_view::editor_key`). Returns whether the
    /// key was consumed.
    pub fn handle_editor_key(&self, key: gtk::gdk::Key, modifiers: gtk::gdk::ModifierType) -> bool {
        let active = self.active_content();
        if active != *self {
            return active.handle_editor_key(key, modifiers);
        }
        let Some(editor) = self.editing_name_cell() else {
            return false;
        };
        let focused = self
            .root()
            .and_downcast::<gtk::Window>()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
            .is_some_and(|focus| focus == editor || focus.is_ancestor(&editor));
        let Some(key_of_row) = self
            .selected_entry()
            .map(|entry| self.name_key(entry.key()))
        else {
            return false;
        };
        let (stack, item) = {
            let cells = self.imp().name_cells.borrow();
            let items = self.imp().name_items.borrow();
            (
                cells.get(&key_of_row).and_then(glib::WeakRef::upgrade),
                items.get(&key_of_row).cloned(),
            )
        };
        let (Some(stack), Some(item)) = (stack, item) else {
            return false;
        };
        focused && column_view::editor_key(&stack, &item, &self.downgrade(), key, modifiers)
    }
    pub fn editing_name_cell(&self) -> Option<gtk::Entry> {
        let active = self.active_content();
        if active != *self {
            return active.editing_name_cell();
        }
        let entry = self.selected_entry()?;
        let cell = self
            .imp()
            .name_cells
            .borrow()
            .get(&self.name_key(entry.key()))
            .and_then(glib::WeakRef::upgrade)?;
        if cell.visible_child_name().as_deref() != Some("editor") {
            return None;
        }
        cell.child_by_name("editor")?.downcast::<gtk::Entry>().ok()
    }
    pub fn name_cell_display(&self) -> Option<gtk::Label> {
        let active = self.active_content();
        if active != *self {
            return active.name_cell_display();
        }
        let entry = self.selected_entry()?;
        let cell = self
            .imp()
            .name_cells
            .borrow()
            .get(&self.name_key(entry.key()))
            .and_then(glib::WeakRef::upgrade)?;
        cell.child_by_name("display")?.downcast::<gtk::Label>().ok()
    }
    /// Remembers the row a primary-button press landed on (`None` for the
    /// parent row), for the drag that may follow.
    pub(crate) fn note_press(&self, key: Option<EntryKey>) {
        *self.active_content().imp().pressed_entry.borrow_mut() = Press::On(key);
    }
    /// The row the last press landed on, once: see [`Self::note_press`].
    pub(crate) fn take_press(&self) -> Press {
        self.active_content()
            .imp()
            .pressed_entry
            .replace(Press::None)
    }
    pub(crate) fn mark_click(&self, key: EntryKey, modifiers: gtk::gdk::ModifierType) {
        let active = self.active_content();
        if let Some(handler) = active.imp().mark_click.borrow().as_ref() {
            handler(key, modifiers);
        }
    }
}

/// Adds a cell to those that wait for an editor. The cells of a view that was
/// rebuilt are gone: they are dropped when the list would grow, so that a panel
/// that is never renamed in does not collect them.
fn note_waiting<C: glib::object::ObjectType, I: glib::object::ObjectType>(
    cells: &mut Vec<(glib::WeakRef<C>, glib::WeakRef<I>)>,
    cell: &C,
    item: &I,
) {
    if cells.len() == cells.capacity() {
        cells.retain(|(cell, item)| cell.upgrade().is_some() && item.upgrade().is_some());
        // Room for as many again, or each further cell would look at all.
        cells.reserve(cells.len() + 1);
    }
    cells.push((cell.downgrade(), item.downgrade()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_that_are_gone_are_not_collected() {
        let object = glib::Object::new::<glib::Object>;
        let mut cells = Vec::new();
        let alive: Vec<_> = (0..10).map(|_| (object(), object())).collect();
        for (cell, item) in &alive {
            note_waiting(&mut cells, cell, item);
        }
        // Views built and dropped again, over and over.
        for _ in 0..1000 {
            note_waiting(&mut cells, &object(), &object());
        }
        assert!(cells.len() <= 4 * alive.len(), "{}", cells.len());
        let kept = cells
            .iter()
            .filter(|(cell, item)| cell.upgrade().is_some() && item.upgrade().is_some());
        assert_eq!(kept.count(), alive.len());
    }
}
