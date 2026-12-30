use std::cell::Cell;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use libadwaita as adw;

use super::{
    COLUMN_IDS, CustomViewColumn, EntryObject, PanelView, column_shown, column_view,
    extension_separate, find_label, names_split,
};
use crate::i18n::{Fill, gettext};

impl PanelView {
    pub fn configured_mode(&self) -> String {
        self.active_content().imp().configured_mode.borrow().clone()
    }
    /// Has every tab of this panel configure its columns again at its next
    /// render.
    pub fn invalidate_mode(&self) {
        self.imp().configured_mode.borrow_mut().clear();
        for (content, _) in self.tab_pages() {
            content.imp().configured_mode.borrow_mut().clear();
        }
    }
    /// The id of a column of the visible tab's view: a built-in id, or `custom:<id>`.
    pub fn column_id(&self, column: &gtk::ColumnViewColumn) -> Option<String> {
        let content = self.active_content();
        if let Some(index) = content
            .imp()
            .columns
            .get()
            .unwrap()
            .iter()
            .position(|candidate| candidate == column)
        {
            return Some(COLUMN_IDS[index].to_owned());
        }
        content
            .imp()
            .custom_columns
            .borrow()
            .iter()
            .find(|custom| custom.column == *column)
            .map(|custom| lcmd_core::custom_column_view_id(&custom.id))
    }
    pub fn is_brief(&self) -> bool {
        self.active_content()
            .imp()
            .view_stack
            .get()
            .unwrap()
            .visible_child_name()
            .as_deref()
            == Some("brief")
    }
    /// How many items one row of the Brief or Thumbnails grid holds, read from
    /// the laid-out item widgets (GTK does not expose it).
    pub fn grid_columns(&self) -> usize {
        let grid = self.grid();
        let mut top = f32::MAX;
        let mut tops = Vec::new();
        let mut child = grid.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if widget.type_().name() != "GtkListItemWidget" || !widget.is_child_visible() {
                continue;
            }
            if let Some(bounds) = widget.compute_bounds(&grid) {
                top = top.min(bounds.y());
                tops.push(bounds.y());
            }
        }
        tops.iter()
            .filter(|y| (**y - top).abs() < 2.0)
            .count()
            .max(1)
    }
    /// How many columns the grid may have: the Brief view up to 3, the
    /// Thumbnails view up to 8 (16 for small thumbnails), and with big
    /// thumbnails even a single one, so a narrow panel does not get wider than
    /// its window.
    pub(super) fn apply_grid_columns(&self) {
        let imp = self.imp();
        let Some(grid) = imp.grid.get() else {
            return;
        };
        if imp.thumbnail_mode.get() {
            let size = column_view::thumbnail_size(self);
            grid.set_min_columns(if size >= 256 { 1 } else { 2 });
            grid.set_max_columns(if size <= 96 { 16 } else { 8 });
        } else {
            grid.set_min_columns(2);
            grid.set_max_columns(3);
        }
    }

    /// Lays the Thumbnails view out again after `appearance.thumbnail_size`
    /// changed, in this panel and all its tabs: the tiles are bound again (a
    /// thumbnail already in the cache in the right size is only read, never
    /// made again) and the cursor stays in view and keeps the focus.
    pub fn refresh_thumbnail_size(&self) {
        self.refresh_own_thumbnail_size();
        if self.imp().panel_host.get() {
            let pages = self.imp().tab_view.pages();
            for index in 0..pages.n_items() {
                if let Some(page) = pages.item(index).and_downcast::<adw::TabPage>()
                    && let Ok(content) = page.child().downcast::<Self>()
                    && content != *self
                {
                    content.refresh_own_thumbnail_size();
                }
            }
        }
    }

    pub(super) fn refresh_own_thumbnail_size(&self) {
        let imp = self.imp();
        let Some(grid) = imp.grid.get() else {
            return;
        };
        if !imp.thumbnail_mode.get() {
            return;
        }
        let focused = grid.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN);
        let cursor = imp
            .selection
            .get()
            .map_or(gtk::INVALID_LIST_POSITION, gtk::SingleSelection::selected);
        self.apply_grid_columns();
        grid.set_factory(Some(&column_view::create_grid_factory(self)));
        if cursor != gtk::INVALID_LIST_POSITION {
            self.scroll_to_position_with(cursor, focused);
        }
    }

    pub fn is_thumbnail_mode(&self) -> bool {
        self.active_content().imp().thumbnail_mode.get()
    }
    #[allow(clippy::too_many_lines)]
    pub fn configure_columns(&self, mode: &lcmd_core::ViewModeDef) {
        let active = self.active_content();
        if active != *self {
            active.configure_columns(mode);
            return;
        }
        let columns = self.imp().columns.get().unwrap();
        let mut auto_widths = vec![0; columns.len()];
        let mut column_widths = vec![(0, 0); columns.len()];
        // Built-in columns already placed, and the whole order of the view.
        let mut ordered = Vec::new();
        let mut order: Vec<gtk::ColumnViewColumn> = Vec::new();
        let mut customs: Vec<CustomViewColumn> = Vec::new();
        let definitions = crate::panel::custom_columns::current();
        self.imp()
            .mode_columns
            .borrow_mut()
            .clone_from(&mode.columns);
        for config in &mode.columns {
            if config.id == lcmd_core::duplicates::GROUP_COLUMN {
                if !customs.iter().any(|custom| custom.id == config.id) {
                    let custom = self.group_view_column(config);
                    order.push(custom.column.clone());
                    customs.push(custom);
                }
                continue;
            }
            if let Some(custom_id) = lcmd_core::custom_column_id(&config.id) {
                // A custom column that is not defined (any more) is not shown.
                let Some(definition) = definitions.get(custom_id) else {
                    continue;
                };
                // A column of messages that is not shown costs nothing: it is
                // not even made.
                if definition.is_builtin() && !config.visible {
                    continue;
                }
                if customs.iter().any(|custom| custom.id == custom_id) {
                    continue;
                }
                let column = column_view::create_custom_column(self, definition);
                let width = if config.width != 0 {
                    i32::try_from(config.width).unwrap_or(i32::MAX)
                } else {
                    column_view::auto_column_width(&self.view(), &config.id).unwrap_or(-1)
                };
                column.set_fixed_width(width);
                order.push(column.clone());
                customs.push(CustomViewColumn {
                    id: custom_id.to_owned(),
                    column,
                    error: definition.error().map(str::to_owned),
                    baseline: Cell::new(width),
                });
                continue;
            }
            let Some(index) = COLUMN_IDS.iter().position(|id| *id == config.id) else {
                continue;
            };
            if ordered.contains(&index) {
                continue;
            }
            ordered.push(index);
            let column = &columns[index];
            order.push(column.clone());
            let auto = if config.width == 0 {
                column_view::auto_column_width(&self.view(), config.id.as_str()).unwrap_or(0)
            } else {
                0
            };
            auto_widths[index] = auto;
            if auto > 0 {
                let compact = column_view::compact_column_width(&self.view(), &config.id);
                column_widths[index] = (auto, compact.unwrap_or(auto).min(auto));
            }
            column.set_fixed_width(if config.width != 0 {
                i32::try_from(config.width).unwrap_or(i32::MAX)
            } else if auto > 0 {
                auto
            } else {
                -1
            });
        }
        for (index, column) in columns.iter().enumerate() {
            if !ordered.contains(&index) {
                ordered.push(index);
                order.push(column.clone());
            }
        }
        for column in columns {
            self.view().remove_column(column);
        }
        for custom in self.imp().custom_columns.take() {
            self.view().remove_column(&custom.column);
        }
        *self.imp().custom_columns.borrow_mut() = customs;
        *self.imp().auto_widths.borrow_mut() = auto_widths;
        *self.imp().column_widths.borrow_mut() = column_widths;
        // Before the columns are added: a hidden one makes no cells.
        self.apply_column_visibility();
        for column in &order {
            self.view().append_column(column);
        }
        self.apply_header_tooltips(&order);
        self.refresh_own_extension_column();
        column_view::sync_sort_indicator(self, None);
        *self.imp().width_baseline.borrow_mut() = columns
            .iter()
            .map(gtk::ColumnViewColumn::fixed_width)
            .collect();
    }

    /// The fields read from files that the custom columns on show name.
    pub(crate) fn plugin_keys(&self) -> Vec<String> {
        let definitions = crate::panel::custom_columns::current();
        let mut keys: Vec<String> = self
            .imp()
            .custom_columns
            .borrow()
            .iter()
            .filter(|custom| custom.column.is_visible())
            .filter_map(|custom| definitions.get(&custom.id))
            .flat_map(|definition| definition.plugin_keys().iter().cloned())
            .collect();
        keys.sort();
        keys.dedup();
        keys
    }

    /// Shows in the status line that the files of the folder are being read
    /// for its order.
    pub(crate) fn set_reading_fields(&self, reading: bool) {
        let content = self.active_content();
        let imp = content.imp();
        if imp.reading_fields.replace(reading) == reading {
            return;
        }
        imp.spinner.set_visible(reading || imp.listing_busy.get());
        imp.spinner.set_tooltip_text(
            reading
                .then(|| gettext("Reading the files to sort them"))
                .as_deref(),
        );
        if reading {
            crate::a11y::announce(
                &*imp.status_label,
                &gettext("Reading the files to sort them"),
            );
        }
    }

    /// Says once that a plugin could not read a file.
    pub(crate) fn tell_field_error(&self, error: Option<std::sync::Arc<str>>) {
        if let Some(error) = error
            && crate::plugins::fields::first_of_its_kind(&error)
            && let Some(window) = self.root().and_downcast::<crate::window::LcmdWindow>()
        {
            window.notify(crate::window::notice::Notice::new(error.to_string()));
        }
    }

    /// The Group column of a duplicate search, laid out like `config` says.
    pub(super) fn group_view_column(&self, config: &lcmd_core::ColumnDef) -> CustomViewColumn {
        let column = column_view::create_group_column(self);
        let width = if config.width != 0 {
            i32::try_from(config.width).unwrap_or(i32::MAX)
        } else {
            column_view::auto_column_width(&self.view(), &config.id).unwrap_or(-1)
        };
        column.set_fixed_width(width);
        CustomViewColumn {
            id: config.id.clone(),
            column,
            error: None,
            baseline: Cell::new(width),
        }
    }

    /// Says once that the template of a custom column never ends and is not run
    /// any more, and puts that into the header tooltip.
    pub(crate) fn tell_runaway_column(&self, definition: &lcmd_core::CustomColumn) {
        if !definition.take_report() {
            return;
        }
        let weak = self.downgrade();
        let title = definition.title.clone();
        glib::idle_add_local_once(move || {
            let Some(panel) = weak.upgrade() else { return };
            let order: Vec<gtk::ColumnViewColumn> = {
                let columns = panel.view().columns();
                (0..columns.n_items())
                    .filter_map(|index| columns.item(index).and_downcast())
                    .collect()
            };
            panel.apply_header_tooltips(&order);
            if let Some(window) = panel.root().and_downcast::<crate::window::LcmdWindow>() {
                window.notify(
                    crate::window::notice::Notice::new(
                        // Translators: {title} is the header of a custom column.
                        gettext("The column “{title}” stopped: its template does not finish.")
                            .fill(&[("title", &title)]),
                    )
                    .high(),
                );
            }
        });
    }

    /// Header tooltips and alignment: the template error of a custom column that does not
    /// compile. The header widgets may be created after the columns are added, so
    /// this also runs once more when the main loop is idle.
    pub(super) fn apply_header_tooltips(&self, order: &[gtk::ColumnViewColumn]) {
        fn apply(panel: &PanelView, order: &[gtk::ColumnViewColumn]) {
            let Some(header) = panel
                .view()
                .first_child()
                .filter(|widget| widget.css_name() == "header")
            else {
                return;
            };
            let customs = panel.imp().custom_columns.borrow();
            let definitions = crate::panel::custom_columns::current();
            let mut child = header.first_child();
            for column in order {
                let Some(title) = child else { break };
                child = title.next_sibling();
                let custom = customs.iter().find(|custom| custom.column == *column);
                let error = custom.and_then(|custom| custom.error.as_deref());
                let runaway = custom
                    .and_then(|custom| definitions.get(&custom.id))
                    .is_some_and(|definition| definition.gave_up());
                title.set_tooltip_text(
                    if runaway {
                        Some(gettext(
                            "The template of this column does not finish; it is not run until it is changed.",
                        ))
                    } else {
                        error.map(crate::panel::custom_columns::error_tooltip)
                    }
                    .as_deref(),
                );
                // The title of a right-aligned column sits above its numbers.
                if let Some(custom) = custom
                    && let Some(label) = find_label(&title)
                {
                    let end = definitions
                        .get(&custom.id)
                        .is_some_and(|definition| definition.align == lcmd_core::ColumnAlign::End);
                    label.set_xalign(if end { 1.0 } else { 0.0 });
                    label.set_hexpand(end);
                }
            }
        }
        apply(self, order);
        let weak = self.downgrade();
        let order = order.to_vec();
        glib::idle_add_local_once(move || {
            if let Some(panel) = weak.upgrade() {
                apply(&panel, &order);
            }
        });
    }

    /// Show the custom columns as the compiled definitions are now: rebuild the
    /// custom columns of this panel and of all its tabs from their view modes.
    pub fn refresh_custom_columns(
        &self,
        modes: &[lcmd_core::ViewModeConfig],
        view_mode_of: &dyn Fn(u64) -> Option<String>,
    ) {
        let mut contents = vec![self.clone()];
        if self.imp().panel_host.get() {
            let pages = self.imp().tab_view.pages();
            for index in 0..pages.n_items() {
                if let Some(page) = pages.item(index).and_downcast::<adw::TabPage>()
                    && let Ok(content) = page.child().downcast::<Self>()
                    && content != *self
                {
                    contents.push(content);
                }
            }
        }
        for content in contents {
            let Some(id) = view_mode_of(content.tab_id()) else {
                continue;
            };
            content.imp().configured_mode.borrow_mut().clear();
            content.configure_mode(&id, modes.iter().find(|mode| mode.id == id));
        }
    }

    /// Recompute the fixed widths of the columns without a configured width, in
    /// this panel and all its tabs. Call when the font, text scale, date or size
    /// format or the layout density change; never on listing changes.
    pub fn refresh_column_widths(&self) {
        self.refresh_own_column_widths();
        if self.imp().panel_host.get() {
            let pages = self.imp().tab_view.pages();
            for index in 0..pages.n_items() {
                if let Some(page) = pages.item(index).and_downcast::<adw::TabPage>()
                    && let Ok(content) = page.child().downcast::<Self>()
                    && content != *self
                {
                    content.refresh_own_column_widths();
                }
            }
        }
    }

    /// Show or hide the Ext column after `general.extension_display` changed, in
    /// this panel and all its tabs. Only column visibility changes: no rows are
    /// rebuilt and nothing is listed again.
    pub fn refresh_extension_column(&self) {
        self.apply_column_visibility();
        self.refresh_own_extension_column();
        if self.imp().panel_host.get() {
            let pages = self.imp().tab_view.pages();
            for index in 0..pages.n_items() {
                if let Some(page) = pages.item(index).and_downcast::<adw::TabPage>()
                    && let Ok(content) = page.child().downcast::<Self>()
                    && content != *self
                {
                    content.apply_column_visibility();
                    content.refresh_own_extension_column();
                }
            }
        }
    }

    pub(super) fn refresh_own_extension_column(&self) {
        let imp = self.imp();
        if let (Some(columns), Some(configured)) = (imp.columns.get(), imp.ext_configured.get())
            && let Some(index) = COLUMN_IDS.iter().position(|id| *id == "ext")
        {
            columns[index].set_visible(column_shown("ext", configured, extension_separate()));
        }
        column_view::sync_sort_indicator(self, None);
        let split = self.split_names();
        if let Some(model) = imp.model.get() {
            for index in 0..model.n_items() {
                if let Some(object) = model.item(index).and_downcast::<EntryObject>() {
                    object.apply_name_split(split);
                }
            }
        }
        for object in imp.cache.borrow().values() {
            object.apply_name_split(split);
        }
    }

    /// Whether this panel's Name rows currently drop the extension.
    pub(super) fn split_names(&self) -> bool {
        names_split(self.imp().ext_configured.get(), extension_separate())
    }

    /// Re-render the Date text of every row after `general.date_format`
    /// changed, in this panel and all its tabs. Bound labels follow, so the
    /// directories are not listed again.
    pub fn refresh_dates(&self) {
        self.refresh_own_dates();
        if self.imp().panel_host.get() {
            let pages = self.imp().tab_view.pages();
            for index in 0..pages.n_items() {
                if let Some(page) = pages.item(index).and_downcast::<adw::TabPage>()
                    && let Ok(content) = page.child().downcast::<Self>()
                    && content != *self
                {
                    content.refresh_own_dates();
                }
            }
        }
    }

    /// Re-render the Size text of every row after `general.size_units` changed,
    /// in this panel and all its tabs, folder sizes included.
    pub fn refresh_sizes(&self) {
        self.refresh_own_sizes();
        if self.imp().panel_host.get() {
            let pages = self.imp().tab_view.pages();
            for index in 0..pages.n_items() {
                if let Some(page) = pages.item(index).and_downcast::<adw::TabPage>()
                    && let Ok(content) = page.child().downcast::<Self>()
                    && content != *self
                {
                    content.refresh_own_sizes();
                }
            }
        }
    }

    /// Re-render the Owner text of every row once more account names are
    /// known, in this panel and all its tabs.
    pub fn refresh_owners(&self) {
        self.refresh_own_owners();
        if self.imp().panel_host.get() {
            let pages = self.imp().tab_view.pages();
            for index in 0..pages.n_items() {
                if let Some(page) = pages.item(index).and_downcast::<adw::TabPage>()
                    && let Ok(content) = page.child().downcast::<Self>()
                    && content != *self
                {
                    content.refresh_own_owners();
                }
            }
        }
    }

    pub(super) fn refresh_own_owners(&self) {
        let imp = self.imp();
        if let Some(model) = imp.model.get() {
            for index in 0..model.n_items() {
                if let Some(object) = model.item(index).and_downcast::<EntryObject>() {
                    object.refresh_owner();
                }
            }
        }
        for object in imp.cache.borrow().values() {
            object.refresh_owner();
        }
    }

    pub(super) fn refresh_own_sizes(&self) {
        let imp = self.imp();
        let mut objects = Vec::new();
        if let Some(model) = imp.model.get() {
            for index in 0..model.n_items() {
                if let Some(object) = model.item(index).and_downcast::<EntryObject>() {
                    objects.push(object);
                }
            }
        }
        objects.extend(imp.cache.borrow().values().cloned());
        for object in objects {
            object.refresh_size();
            if let Some(entry) = object.entry() {
                self.apply_folder_size(&entry, &object);
            }
        }
    }

    pub(super) fn refresh_own_dates(&self) {
        let imp = self.imp();
        if let Some(model) = imp.model.get() {
            for index in 0..model.n_items() {
                if let Some(object) = model.item(index).and_downcast::<EntryObject>() {
                    object.refresh_date();
                }
            }
        }
        for object in imp.cache.borrow().values() {
            object.refresh_date();
        }
    }

    pub(super) fn refresh_own_column_widths(&self) {
        let imp = self.imp();
        let Some(columns) = imp.columns.get() else {
            return;
        };
        {
            let mut auto_widths = imp.auto_widths.borrow_mut();
            let mut baseline = imp.width_baseline.borrow_mut();
            let mut widths = imp.column_widths.borrow_mut();
            let compact_now = imp.column_fit.borrow().compact;
            for (index, id) in COLUMN_IDS.into_iter().enumerate() {
                let Some(previous) = auto_widths.get(index).copied().filter(|width| *width > 0)
                else {
                    continue;
                };
                let column = &columns[index];
                // The user resized this column: that width sticks.
                if column.fixed_width() != previous {
                    continue;
                }
                let view = imp.view.get().unwrap();
                let Some(full) = column_view::auto_column_width(view, id) else {
                    continue;
                };
                let compact = column_view::compact_column_width(view, id)
                    .unwrap_or(full)
                    .min(full);
                if let Some(old) = widths.get_mut(index) {
                    *old = (full, compact);
                }
                let width = if compact_now { compact } else { full };
                if width != previous {
                    column.set_fixed_width(width);
                    auto_widths[index] = width;
                    if let Some(old) = baseline.get_mut(index) {
                        *old = width;
                    }
                }
            }
        }
        self.apply_column_visibility();
        self.refresh_own_extension_column();
    }

    pub fn configure_mode(&self, id: &str, mode: Option<&lcmd_core::ViewModeConfig>) {
        let active = self.active_content();
        if active != *self {
            active.configure_mode(id, mode);
            return;
        }
        let imp = self.imp();
        if *imp.configured_mode.borrow() == id {
            return;
        }
        id.clone_into(&mut imp.configured_mode.borrow_mut());
        let mode = mode.map(lcmd_core::ViewModeDef::from);
        let kind = mode.as_ref().map(|mode| mode.kind);
        let thumbnails = kind == Some(lcmd_core::ViewKind::Thumbnails) || id == "thumbnails";
        let brief = matches!(
            kind,
            Some(lcmd_core::ViewKind::Brief | lcmd_core::ViewKind::Thumbnails)
        ) || (mode.is_none() && matches!(id, "brief" | "thumbnails"));
        let thumbnail_mode_changed = imp.thumbnail_mode.replace(thumbnails) != thumbnails;
        imp.brief_mode.set(brief);
        if thumbnail_mode_changed {
            self.grid()
                .set_factory(Some(&column_view::create_grid_factory(self)));
            self.apply_grid_columns();
        }
        let miller = kind == Some(lcmd_core::ViewKind::Miller) || id == "miller";
        self.set_miller_active(miller);
        if miller {
            // The middle column lists names only; the side columns give context.
            imp.rendering.set(true);
            self.configure_columns(&lcmd_core::ViewModeDef {
                id: id.to_owned(),
                name: gettext("Miller columns"),
                kind: lcmd_core::ViewKind::Miller,
                columns: vec![lcmd_core::ColumnDef::new("name", 0, true)],
            });
            imp.rendering.set(false);
        } else if let Some(mode) = mode.filter(|mode| mode.kind == lcmd_core::ViewKind::Columns) {
            imp.rendering.set(true);
            self.configure_columns(&mode);
            imp.rendering.set(false);
        } else if id == "full" {
            imp.rendering.set(true);
            self.configure_columns(&lcmd_core::ViewModeDef::from(
                &lcmd_core::ViewModeConfig::default(),
            ));
            imp.rendering.set(false);
        }
    }

    pub fn save_column_widths(&self, mode: &mut lcmd_core::ViewModeConfig) {
        let active = self.active_content();
        if active != *self {
            active.save_column_widths(mode);
            return;
        }
        let mut baseline = self.imp().width_baseline.borrow_mut();
        for (index, (id, column)) in COLUMN_IDS
            .into_iter()
            .zip(self.imp().columns.get().unwrap())
            .enumerate()
        {
            let width = column.fixed_width();
            if baseline.get(index).is_some_and(|old| *old != width)
                && let Some(config) = mode.columns.iter_mut().find(|config| config.id == id)
            {
                config.width = u32::try_from(width).unwrap_or_default();
            }
            if let Some(old) = baseline.get_mut(index) {
                *old = width;
            }
        }
        for custom in self.imp().custom_columns.borrow().iter() {
            let width = custom.column.fixed_width();
            if custom.baseline.replace(width) != width
                && let Some(config) = mode
                    .columns
                    .iter_mut()
                    .find(|config| lcmd_core::custom_column_id(&config.id) == Some(&custom.id))
            {
                config.width = u32::try_from(width).unwrap_or_default();
            }
        }
    }
}
