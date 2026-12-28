//! Columns that give way in a narrow panel.
//!
//! Which columns of a view fit a width is decided by
//! [`lcmd_core::visible_columns`] (the thresholds of the view) and
//! [`lcmd_core::narrow_columns`] (room for the Name column); this module follows the width of the panel
//! and applies the answer. The width is that of the panel itself, so hiding a
//! column never changes what is measured.
//!
//! It is read right after the window was laid out, in the same frame: GTK lays
//! out again before it draws, so a column never shows for one frame where it
//! has no room. Nothing is scheduled while nothing is laid out.

use std::{cell::RefCell, rc::Rc};

use glib::subclass::prelude::*;
use gtk::prelude::*;

use super::{COLUMN_IDS, PanelView, column_shown, column_view, extension_separate};

impl PanelView {
    /// Follows the width of this panel from now on (a panel host only).
    pub(super) fn follow_own_width(&self) {
        let layout: Rc<RefCell<Option<(gtk::gdk::FrameClock, glib::SignalHandlerId)>>> =
            Rc::default();
        let connected = layout.clone();
        self.connect_realize(move |panel| {
            let Some(clock) = panel.frame_clock() else {
                return;
            };
            // Connected after the surface of the window, so it runs once the
            // widgets have their new sizes.
            let weak = panel.downgrade();
            let handler = clock.connect_layout(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.follow_width();
                }
            });
            if let Some((old, handler)) = connected.replace(Some((clock, handler))) {
                old.disconnect(handler);
            }
        });
        self.connect_unrealize(move |_| {
            if let Some((clock, handler)) = layout.take() {
                clock.disconnect(handler);
            }
        });
    }

    /// Gives the width the panel has now to each of its tabs.
    fn follow_width(&self) {
        // A panel that is not shown keeps what it had.
        let Ok(width @ 1..) = u32::try_from(self.width()) else {
            return;
        };
        if !self.is_mapped() {
            return;
        }
        self.follow_page_room();
        let mut changed = self.set_panel_width(width);
        for (content, _) in self.tab_pages() {
            content.follow_page_room();
            changed |= content.set_panel_width(width);
        }
        if changed && let Some(handler) = self.imp().columns_fit_changed.borrow().clone() {
            handler();
        }
    }

    /// Shows the columns that fit `width`; whether that changed any.
    fn set_panel_width(&self, width: u32) -> bool {
        if self.imp().panel_width.replace(width) == width {
            return false;
        }
        let changed = self.apply_column_visibility();
        if changed {
            self.refresh_own_extension_column();
        }
        changed
    }

    /// The width of the panel in logical pixels, as last laid out; 0 before.
    /// A hidden panel keeps the width it had.
    pub(crate) fn panel_width(&self) -> u32 {
        self.imp().panel_width.get()
    }

    /// Calls `handler` when a change of the width showed or hid columns.
    pub(crate) fn connect_columns_fit_changed(&self, handler: impl Fn() + 'static) {
        *self.imp().columns_fit_changed.borrow_mut() = Some(Rc::new(handler));
    }

    /// Gives a new tab of this panel the width known by now.
    pub(super) fn pass_panel_width(&self, content: &Self) {
        content.imp().panel_width.set(self.imp().panel_width.get());
    }

    /// Whether the visible tab hides the column `id` to leave the Name column
    /// its room.
    pub(crate) fn narrowed_away(&self, id: &str) -> bool {
        let content = self.active_content();
        let fit = content.imp().column_fit.borrow();
        fit.hidden.iter().any(|hidden| hidden == id)
    }

    /// Shows and hides the columns of the configured view as its mode says and
    /// the width allows, and narrows the automatic widths where the Name column
    /// would be squeezed. Widths set by the user, order and sorting are left
    /// alone. Returns whether a column appeared or disappeared.
    pub(super) fn apply_column_visibility(&self) -> bool {
        let imp = self.imp();
        let (Some(columns), mode) = (imp.columns.get(), imp.mode_columns.borrow()) else {
            return false;
        };
        if mode.is_empty() {
            return false; // no view with columns was configured yet
        }
        let width = imp.panel_width.get();
        let mut shown = lcmd_core::visible_columns(&mode, width);
        let fit = self.fit_columns(&mode, &shown, width);
        self.apply_fitted_widths(&mode, fit.compact);
        shown.retain(|id| !fit.hidden.iter().any(|hidden| hidden == id));
        let comments = shown.contains(&lcmd_core::comments::COLUMN_ID);
        // A Comment column without a width of its own takes the free width;
        // else Name does.
        let comment_fills = comments
            && mode
                .iter()
                .any(|config| config.id == lcmd_core::comments::COLUMN_ID && config.width == 0);
        let mut changed = false;
        let mut show = |column: &gtk::ColumnViewColumn, visible: bool| {
            changed |= column.is_visible() != visible;
            column.set_visible(visible);
        };
        for (id, column) in COLUMN_IDS.into_iter().zip(columns) {
            let config = mode.iter().find(|config| config.id == id);
            if id == "ext" {
                imp.ext_configured.set(Some(shown.contains(&id)));
            }
            show(
                column,
                column_shown(id, shown.contains(&id), extension_separate()),
            );
            let Some(config) = config else { continue };
            // Name keeps what its names need, at least its minimum
            // (style.css), next to a Comment column that fills. The original
            // location in the trash shares the free width with it.
            column.set_expand(
                config.width == 0
                    && if matches!(id, lcmd_core::comments::COLUMN_ID | "origin") {
                        true
                    } else {
                        id == "name" && !comment_fills
                    },
            );
        }
        for custom in imp.custom_columns.borrow().iter() {
            let visible = shown
                .iter()
                .any(|id| lcmd_core::custom_column_id(id).unwrap_or(id) == custom.id.as_str());
            show(&custom.column, visible);
        }
        imp.column_fit.replace(fit);
        changed
    }

    /// Which of the columns `shown` make way for the Name column in a panel
    /// `width` wide; none while the width is not known.
    fn fit_columns(
        &self,
        mode: &[lcmd_core::ColumnDef],
        shown: &[&str],
        width: u32,
    ) -> lcmd_core::ColumnFit {
        let imp = self.imp();
        let Some(columns) = imp.columns.get() else {
            return lcmd_core::ColumnFit::default();
        };
        if width == 0 {
            return lcmd_core::ColumnFit::default();
        }
        let pixels = |width: i32| u32::try_from(width).unwrap_or_default();
        let auto_widths = imp.auto_widths.borrow();
        let widths = imp.column_widths.borrow();
        let customs = imp.custom_columns.borrow();
        let mut name = 0;
        let mut rooms = Vec::new();
        for config in mode
            .iter()
            .filter(|config| shown.contains(&config.id.as_str()))
        {
            let id = config.id.as_str();
            let index = COLUMN_IDS.iter().position(|other| *other == id);
            if id == "name" {
                let minimum = pixels(column_view::name_column_minimum(&self.view()));
                let set = index.map_or(0, |index| pixels(columns[index].fixed_width()));
                name = if set == 0 { minimum } else { set.min(minimum) };
                continue;
            }
            if id == "ext" && !extension_separate() {
                continue;
            }
            let (full, compact) = if let Some(index) = index {
                let now = columns[index].fixed_width();
                match (auto_widths.get(index), widths.get(index)) {
                    // Still the automatic width, not one the user dragged.
                    (Some(&auto), Some(&(full, compact))) if auto > 0 && auto == now => {
                        (full, compact)
                    }
                    _ => (now, now),
                }
            } else {
                let custom = lcmd_core::custom_column_id(id).unwrap_or(id);
                let Some(custom) = customs.iter().find(|other| other.id == custom) else {
                    continue;
                };
                (custom.column.fixed_width(), custom.column.fixed_width())
            };
            rooms.push(lcmd_core::ColumnRoom {
                id,
                hide_below: config.hide_below,
                full: pixels(full),
                compact: pixels(compact),
            });
        }
        lcmd_core::narrow_columns(&rooms, name, width)
    }

    /// Gives the columns with an automatic width their wide or narrow one. The
    /// config never gets either: the baseline of what to save follows.
    fn apply_fitted_widths(&self, mode: &[lcmd_core::ColumnDef], compact: bool) {
        let imp = self.imp();
        let Some(columns) = imp.columns.get() else {
            return;
        };
        let mut auto_widths = imp.auto_widths.borrow_mut();
        let mut baseline = imp.width_baseline.borrow_mut();
        let widths = imp.column_widths.borrow();
        for (index, column) in columns.iter().enumerate() {
            let (Some(auto), Some(&(full, narrow))) =
                (auto_widths.get_mut(index), widths.get(index))
            else {
                continue;
            };
            let configured = mode
                .iter()
                .any(|config| config.id == COLUMN_IDS[index] && config.width != 0);
            let width = if compact { narrow } else { full };
            if configured || *auto <= 0 || column.fixed_width() != *auto || *auto == width {
                continue;
            }
            column.set_fixed_width(width);
            *auto = width;
            if let Some(old) = baseline.get_mut(index) {
                *old = width;
            }
        }
    }
}
