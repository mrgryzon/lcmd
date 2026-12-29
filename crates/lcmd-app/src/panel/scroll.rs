use std::cell::Cell;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{Location, TabState};
use libadwaita as adw;

use super::{EntryObject, PanelView, tab_title};

impl PanelView {
    /// Tells the state which row was at the top of the list of `left`, the
    /// folder this panel stops showing, so that going back to it can put the
    /// list in the same place. Sent once the current update is done.
    pub(super) fn report_top_of(&self, left: Location) {
        let imp = self.imp();
        let model = imp.model.get().unwrap();
        let adjustment = imp.view.get().unwrap().vadjustment().expect("scrolls");
        let rows = model.n_items();
        if imp.brief_mode.get()
            || rows == 0
            || adjustment.upper() <= 0.0
            || imp.restore_top.get().is_some()
        {
            return;
        }
        // Rows are of one height; the first one cut by the top edge counts.
        let row_height = adjustment.upper() / f64::from(rows);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let first = ((adjustment.value() / row_height).round().max(0.0) as u32).min(rows - 1);
        let parent_rows = u32::from(
            model
                .item(0)
                .and_downcast::<EntryObject>()
                .is_some_and(|object| object.entry().is_none()),
        );
        // The scroll to a cursor that was just moved is applied at the next
        // layout, so until then the adjustment still shows the old frame. A
        // cursor outside the frame says the position is not settled (or was
        // scrolled away from on purpose, which a return reveals anyway):
        // report nothing instead of a position that would be restored wrongly.
        let cursor = imp.selection.get().unwrap().selected();
        if cursor != gtk::INVALID_LIST_POSITION {
            let cursor_top = f64::from(cursor) * row_height;
            if cursor_top < adjustment.value() - 0.5
                || cursor_top + row_height > adjustment.value() + adjustment.page_size() + 0.5
            {
                return;
            }
        }
        let top = first.saturating_sub(parent_rows);
        let key = model
            .item(first)
            .and_downcast::<EntryObject>()
            .and_then(|object| object.entry())
            .map(|entry| entry.key());
        let tab_id = self.tab_id();
        let weak = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(window) = weak
                .upgrade()
                .and_then(|panel| panel.root())
                .and_downcast::<crate::window::LcmdWindow>()
            {
                window.remember_view_top(tab_id, left, key, top as usize);
            }
        });
    }

    /// The scroll value of the Full list when the row at `position` is wholly
    /// in view (`None` in the Brief view or when it is not).
    pub(super) fn visible_scroll_value(&self, position: u32) -> Option<f64> {
        let imp = self.imp();
        if imp.brief_mode.get() {
            return None;
        }
        let adjustment = imp.view.get()?.vadjustment()?;
        let rows = imp.model.get()?.n_items();
        if rows == 0 || adjustment.upper() <= adjustment.page_size() {
            return None;
        }
        let row_height = adjustment.upper() / f64::from(rows);
        let (top, value) = (f64::from(position) * row_height, adjustment.value());
        (top >= value - 0.5 && top + row_height <= value + adjustment.page_size() + 0.5)
            .then_some(value)
    }

    /// The vertical adjustment and the whole row of the cursor, when the row is
    /// laid out, and whether it lies completely inside the viewport (measured
    /// from the row widgets: the row heights GTK estimates for rows it has not
    /// made are not reliable).
    pub(super) fn cursor_row_in_view(&self) -> Option<(gtk::Adjustment, bool)> {
        let imp = self.imp();
        let brief = imp.brief_mode.get();
        let entry = self.selected_entry()?;
        let cell = imp
            .name_cells
            .borrow()
            .get(&(brief, entry.key()))
            .and_then(glib::WeakRef::upgrade)?;
        let adjustment = self.shown_adjustment()?;
        // The row widget is the child of the list itself (the inner list of a
        // column view, the grid).
        let mut row = cell.upcast::<gtk::Widget>();
        let list = loop {
            let parent = row.parent()?;
            if parent.type_().name() == "GtkColumnListView" || parent.is::<gtk::GridView>() {
                break parent;
            }
            row = parent;
        };
        let bounds = row.compute_bounds(&list)?;
        // GTK keeps the widgets of some rows outside the view: it does not
        // lay them out, so their bounds are still those of where they were.
        let whole = row.is_child_visible()
            && bounds.y() >= -0.5
            && bounds.y() + bounds.height()
                <= f32::from(u16::try_from(list.height()).unwrap_or(u16::MAX)) + 0.5;
        Some((adjustment, whole))
    }

    /// The user moved the cursor to a row that is completely in view: the list
    /// must not move. GTK scrolls to the focused row and, when it re-anchors the
    /// list on it, moves the list by the rounding of the row heights it
    /// estimates (a pixel, more with rows of different heights), and it did so
    /// on every step. The value found now is put back for the layouts that
    /// follow; a row that is not completely in view is left to GTK, which
    /// scrolls by the least that shows it.
    pub(super) fn keep_frame_still(&self) {
        let imp = self.imp();
        let generation = self.end_keep_still();
        if imp.switch_pending.get() {
            // A cursor moved before the new list is laid out: the grid may
            // stop short of it, as of the row the switch revealed.
            let cursor = imp.selection.get().unwrap().selected();
            imp.revealed_position.set(cursor);
            self.settle_reveal(cursor);
            return;
        }
        let Some((adjustment, true)) = self.cursor_row_in_view() else {
            return;
        };
        self.pin_value(&adjustment, adjustment.value(), generation);
    }

    /// Leaves the list at `value` whatever the layouts of the next frames do,
    /// unless the user scrolls or moves the cursor.
    pub(super) fn keep_scrolled_at(&self, value: f64) {
        let generation = self.end_keep_still();
        if let Some(adjustment) = self.shown_adjustment() {
            self.pin_value(&adjustment, value, generation);
        }
    }

    /// The guard number `generation`: undoes every change of the scroll value
    /// for a few frames.
    fn pin_value(&self, adjustment: &gtk::Adjustment, value: f64, generation: u32) {
        let imp = self.imp();
        let handler = adjustment.connect_value_notify(move |adjustment| {
            if (adjustment.value() - value).abs() > 0.01 {
                adjustment.set_value(value);
            }
        });
        imp.still_guard.replace(Some((adjustment.clone(), handler)));
        // The layouts that follow the key press are done after a few frames.
        let frames = Cell::new(0_u8);
        self.add_tick_callback(move |panel, _| {
            let imp = panel.imp();
            if imp.still_generation.get() != generation {
                return glib::ControlFlow::Break;
            }
            frames.set(frames.get() + 1);
            if frames.get() < 3 {
                return glib::ControlFlow::Continue;
            }
            if let Some((adjustment, handler)) = imp.still_guard.borrow_mut().take() {
                adjustment.disconnect(handler);
            }
            glib::ControlFlow::Break
        });
    }

    /// Tells the wheel, a touch and the scroll bar of a list from the scrolling
    /// the panel does itself.
    pub(super) fn watch_user_scroll(&self, scroller: &gtk::ScrolledWindow) {
        use gtk::gdk::EventType;
        let watch = |widget: &gtk::Widget, events: &'static [EventType]| {
            let controller = gtk::EventControllerLegacy::new();
            controller.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak = self.downgrade();
            controller.connect_event(move |_, event| {
                if events.contains(&event.event_type())
                    && let Some(panel) = weak.upgrade()
                {
                    panel.user_scrolled();
                }
                glib::Propagation::Proceed
            });
            widget.add_controller(controller);
        };
        watch(
            scroller.upcast_ref(),
            &[EventType::Scroll, EventType::TouchUpdate],
        );
        watch(
            &scroller.vscrollbar(),
            &[EventType::ButtonPress, EventType::TouchBegin],
        );
    }

    /// The user scrolls: whatever was still to move the list, or to hold it,
    /// gives way.
    fn user_scrolled(&self) {
        let imp = self.imp();
        imp.scrolled_away.set(true);
        imp.scroll_generation
            .set(imp.scroll_generation.get().wrapping_add(1));
        self.end_keep_still();
        // A cursor row that is not listed yet is still shown once it is.
        if imp.revealed_position.get() != gtk::INVALID_LIST_POSITION {
            imp.reveal_pending.set(false);
            imp.restore_pending.set(false);
            imp.restore_top.set(None);
            imp.revealed_position.set(gtk::INVALID_LIST_POSITION);
        }
    }

    /// Ends the guard of [`Self::keep_frame_still`]; returns the number of the
    /// next one.
    fn end_keep_still(&self) -> u32 {
        let imp = self.imp();
        let generation = imp.still_generation.get().wrapping_add(1);
        imp.still_generation.set(generation);
        if let Some((adjustment, handler)) = imp.still_guard.borrow_mut().take() {
            adjustment.disconnect(handler);
        }
        generation
    }

    /// The scroll value of the list on show when the user has scrolled it away
    /// from the cursor row.
    pub(super) fn scrolled_away_value(&self) -> Option<f64> {
        let imp = self.imp();
        let adjustment = self.shown_adjustment()?;
        let cursor = imp.selection.get()?.selected();
        let in_view = if cursor == 0 {
            // The parent row has no name cell to measure.
            adjustment.value() < 1.0
        } else {
            self.cursor_row_in_view().is_some_and(|(_, whole)| whole)
        };
        (imp.scrolled_away.get() && !in_view).then(|| adjustment.value())
    }

    /// The vertical adjustment of the list on show.
    fn shown_adjustment(&self) -> Option<gtk::Adjustment> {
        let imp = self.imp();
        if imp.brief_mode.get() {
            gtk::prelude::ScrollableExt::vadjustment(imp.grid.get()?)
        } else {
            gtk::prelude::ScrollableExt::vadjustment(imp.view.get()?)
        }
    }

    /// Whether the cursor belongs on an entry that is not listed yet, so that
    /// no row shows the focus frame (a rule of `state.css`).
    pub(super) fn set_awaiting_cursor(&self, awaiting: bool) {
        const CLASS: &str = "awaiting-cursor";
        if awaiting {
            self.add_css_class(CLASS);
        } else {
            self.remove_css_class(CLASS);
        }
    }

    /// Puts the list on show back at `value` if a scroll that is about to be laid
    /// out moves it (checked for the next few frames only, and no longer once
    /// the cursor has moved, which the list then has to follow, or the user has
    /// scrolled).
    pub(super) fn hold_scroll_value(&self, value: f64) {
        let Some(adjustment) = self.shown_adjustment() else {
            return;
        };
        let scrolls = self.imp().scroll_generation.get();
        let frames = Cell::new(0_u8);
        let cursor = self.imp().selection.get().unwrap().selected();
        self.add_tick_callback(move |panel, _| {
            if panel.imp().selection.get().unwrap().selected() != cursor
                || panel.imp().scroll_generation.get() != scrolls
            {
                return glib::ControlFlow::Break;
            }
            if (adjustment.value() - value).abs() > 0.5 {
                adjustment.set_value(value);
            }
            frames.set(frames.get() + 1);
            if frames.get() >= 4 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    /// A list that fits in the view never grows past its page size, so the
    /// layout never calls `try_restore_top` for it and the restore would stay
    /// pending, skipping the cursor reveal and with it the move of the focus
    /// frame to the cursor row (until something else renders). The frames after
    /// the render lay the list out; a restore still waiting then has nothing to
    /// scroll and is dropped, and the cursor row gets the focus.
    pub(super) fn settle_restore(&self) {
        if self.imp().restore_top.get().is_none() {
            return;
        }
        let frames = Cell::new(0_u8);
        self.add_tick_callback(move |panel, _| {
            let imp = panel.imp();
            if imp.restore_top.get().is_none() {
                return glib::ControlFlow::Break;
            }
            frames.set(frames.get() + 1);
            if frames.get() == 2 {
                // The layout of the first frame is done: the adjustment is
                // current even when its height did not change.
                panel.try_restore_top();
                if imp.restore_top.get().is_none() {
                    return glib::ControlFlow::Break;
                }
            }
            if frames.get() < 3 {
                return glib::ControlFlow::Continue;
            }
            imp.restore_top.set(None);
            let cursor = imp.selection.get().unwrap().selected();
            if cursor != gtk::INVALID_LIST_POSITION {
                panel.scroll_to_position(cursor);
            }
            glib::ControlFlow::Break
        });
    }

    /// Scrolls the list so the remembered row is at the top, aligned to a whole
    /// row, once the list has been laid out (its height is known).
    pub(super) fn try_restore_top(&self) {
        let imp = self.imp();
        let Some(top) = imp.restore_top.get() else {
            return;
        };
        let Some(view) = imp.view.get() else {
            return;
        };
        let adjustment = view.vadjustment().expect("a column view scrolls");
        let rows = imp.model.get().unwrap().n_items();
        // Before the first layout the list is as high as the view.
        if rows == 0
            || adjustment.page_size() <= 0.0
            || adjustment.upper() <= adjustment.page_size()
        {
            return;
        }
        imp.restore_top.set(None);
        let row_height = adjustment.upper() / f64::from(rows);
        let max = (adjustment.upper() - adjustment.page_size()).max(0.0);
        let value = (f64::from(top.min(rows - 1)) * row_height).min(max);
        adjustment.set_value(value);
        let cursor = imp.selection.get().unwrap().selected();
        if cursor != gtk::INVALID_LIST_POSITION {
            let cursor_top = f64::from(cursor) * row_height;
            let in_frame = cursor_top >= value - 0.5
                && cursor_top + row_height <= value + adjustment.page_size() + 0.5;
            // Within the frame the call only moves the keyboard focus. A cursor
            // outside it (the navigation named another entry than the one the
            // folder was left on) is brought into view as it always was.
            if in_frame {
                self.scroll_to_position(cursor);
                self.hold_scroll_value(value);
            } else {
                // The least scroll that shows the row, worked out from the
                // rows' height here: GTK's own scroll to a row that is not
                // laid out yet fell one row short on Windows. GTK is still
                // called for the keyboard focus.
                let wanted = if cursor_top < value {
                    cursor_top
                } else {
                    cursor_top + row_height - adjustment.page_size()
                };
                let wanted = wanted.clamp(0.0, max);
                adjustment.set_value(wanted);
                self.scroll_to_position_with(cursor, self.list_has_focus());
                self.hold_scroll_value(wanted);
            }
        }
    }

    /// Keeps the cursor row just revealed at `position` in view in the grid
    /// (Brief and thumbnails) while its first layouts settle: GTK works the
    /// scroll out from the heights it estimates for tiles it has not made, and
    /// GTK 4.18 can stop short of the row in a big folder, or show it and move
    /// the list away again when the tiles get their real height. The scroll is
    /// repeated whenever the row is not whole, until it stayed whole for a few
    /// frames. It ends early when the cursor moves.
    pub(super) fn settle_reveal(&self, position: u32) {
        // The first row is the top of the list, which GTK reaches as asked;
        // the parent row also has no name cell to measure, and repeating the
        // scroll to it would undo the user's own.
        if !self.imp().brief_mode.get() || position == 0 {
            return;
        }
        self.settle_row(position);
    }

    /// Brings the cursor row, just put on a new item (the result of a job),
    /// into view; the keyboard focus moves with it where the list has it. A
    /// scroll asked for before the list laid the new row out can stop short of
    /// it, so it is repeated until the row stays whole.
    pub(crate) fn reveal_cursor_row(&self) {
        let active = self.active_content();
        if active != *self {
            return active.reveal_cursor_row();
        }
        let position = self.imp().selection.get().unwrap().selected();
        if position == gtk::INVALID_LIST_POSITION {
            return;
        }
        self.imp().revealed_position.set(position);
        self.scroll_to_position(position);
        if position > 0 {
            self.settle_row(position);
        }
    }

    /// Repeats the scroll to the cursor row at `position` over the next frames
    /// until it stayed whole for a few of them (see [`Self::settle_reveal`]).
    fn settle_row(&self, position: u32) {
        /// Frames in a row the row has to stay where it is.
        const STABLE_FRAMES: u8 = 6;
        /// Frames the list may take to lay its rows out (about half a second).
        const MAX_FRAMES: u8 = 30;
        let brief = self.imp().brief_mode.get();
        let frames = Cell::new(0_u8);
        let stable = Cell::new(0_u8);
        let last = Cell::new(f64::NAN);
        self.add_tick_callback(move |panel, _| {
            let imp = panel.imp();
            if imp.brief_mode.get() != brief
                || imp.revealed_position.get() != position
                || imp.selection.get().unwrap().selected() != position
                || frames.get() >= MAX_FRAMES
            {
                return glib::ControlFlow::Break;
            }
            frames.set(frames.get() + 1);
            // The first frame lays the list out at the position asked for.
            if frames.get() < 2 {
                return glib::ControlFlow::Continue;
            }
            if let Some((adjustment, true)) = panel.cursor_row_in_view() {
                let value = adjustment.value();
                if (value - last.replace(value)).abs() < 1.0 {
                    stable.set(stable.get() + 1);
                } else {
                    stable.set(0);
                }
                if stable.get() >= STABLE_FRAMES {
                    return glib::ControlFlow::Break;
                }
            } else {
                stable.set(0);
                panel.scroll_to_position(position);
            }
            glib::ControlFlow::Continue
        });
    }

    /// Brings the cursor row into view in the list a view switch has just
    /// shown. Until that list is laid out, `keep_frame_still` must not pin
    /// it: a cursor moved at once has to take the list with it.
    pub(super) fn reveal_after_view_switch(&self, position: u32) {
        let imp = self.imp();
        imp.switch_pending.set(true);
        let frames = Cell::new(0_u8);
        self.add_tick_callback(move |panel, _| {
            frames.set(frames.get() + 1);
            if frames.get() < 3 {
                return glib::ControlFlow::Continue;
            }
            panel.imp().switch_pending.set(false);
            glib::ControlFlow::Break
        });
        imp.revealed_position.set(position);
        self.scroll_to_position(position);
        self.settle_reveal(position);
    }

    /// Scrolls the visible list so `position` is in view. Keyboard focus moves
    /// along with it only when the list already has focus, so rendering never
    /// steals focus from the other panel, the path bar or the Quick filter.
    pub(super) fn scroll_to_position(&self, position: u32) {
        self.scroll_to_position_with(position, self.list_has_focus());
    }

    /// Gives the keyboard focus to the row at `position` right away (a scroll
    /// with the focus flag only does it at the next layout, too late to keep GTK
    /// from dropping the focus of a row that is about to leave the model). The
    /// row needs a realised widget; the parent row and rows out of view fall
    /// back to the scroll.
    pub(super) fn grab_row_focus(&self, position: u32) {
        let row = self
            .imp()
            .model
            .get()
            .unwrap()
            .item(position)
            .and_downcast::<EntryObject>()
            .and_then(|object| object.entry())
            .and_then(|entry| {
                let mut widget = self.name_cell_widget(&entry.key())?.upcast::<gtk::Widget>();
                while !widget.is_focusable() {
                    widget = widget.parent()?;
                }
                Some(widget)
            });
        if !row.is_some_and(|row| row.grab_focus()) {
            self.scroll_to_position_with(position, true);
        }
    }

    /// Scrolls so `position` is in view, optionally moving the keyboard focus
    /// to its row (never wanted while a name editor is being moved).
    pub(super) fn scroll_to_position_with(&self, position: u32, focus: bool) {
        let imp = self.imp();
        let flags = if focus {
            gtk::ListScrollFlags::FOCUS
        } else {
            gtk::ListScrollFlags::NONE
        };
        if imp.brief_mode.get() {
            imp.grid.get().unwrap().scroll_to(position, flags, None);
        } else {
            imp.view
                .get()
                .unwrap()
                .scroll_to(position, None, flags, None);
        }
    }

    pub fn append_tab(&self, tab: &TabState, show_parent: bool) -> (Self, adw::TabPage) {
        let content: Self = glib::Object::new();
        content.set_tab_content(tab.id);
        content.set_show_parent(show_parent);
        self.pass_panel_width(&content);
        let label = self.imp().list_label.borrow().clone();
        if !label.is_empty() {
            content.apply_list_label(&label);
        }
        content.apply_compiled_color_rules(&self.imp().color_rules.borrow());
        let page = self.imp().tab_view.append(&content);
        page.set_title(&tab_title(tab));
        page.set_tooltip(&super::accessors::tab_tooltip(tab));
        super::accessors::set_lock_indicator(&page, tab.lock);
        (content, page)
    }
}
