use std::rc::Rc;
use std::sync::Arc;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{ColorRuleConfig, Entry, EntryKey, TabLock, TabState};
use libadwaita as adw;
use libadwaita::prelude::BinExt;

use crate::i18n::gettext;

use super::{
    CompiledColorRule, EntryObject, PanelView, TabSlot, color_class_for_entry, compile_color_rules,
    row_paths, tab_title,
};

/// Whether `widget` is a whole row of a list.
fn is_row(widget: &gtk::Widget) -> bool {
    matches!(
        widget.type_().name(),
        "GtkColumnViewRowWidget" | "GtkListItemWidget"
    )
}

impl PanelView {
    /// The status line text of the visible tab.
    #[cfg(test)]
    pub(crate) fn status_text(&self) -> glib::GString {
        self.active_content().imp().status_label.label()
    }

    /// The row of the visible list at `(x, y)` (coordinates of this panel):
    /// its entry, `None` for "..", and the whole row's widget. `None` where
    /// there is no row.
    pub(crate) fn row_at(&self, x: f64, y: f64) -> Option<(Option<Arc<Entry>>, gtk::Widget)> {
        #[allow(clippy::cast_possible_truncation)]
        let point = gtk::graphene::Point::new(x as f32, y as f32);
        self.listed_row(|row| {
            row.is_child_visible()
                && row
                    .compute_bounds(self)
                    .is_some_and(|bounds| bounds.contains_point(&point))
        })
    }

    /// The row `picked` is part of, when it is not inside a cell of it (those
    /// have their own click handlers): see [`Self::row_at`] for the result.
    pub(super) fn row_beside_cells(
        &self,
        picked: &gtk::Widget,
    ) -> Option<(Option<Arc<Entry>>, gtk::Widget)> {
        let mut widget = picked.clone();
        while !is_row(&widget) {
            if widget.has_css_class("entry-row") {
                return None;
            }
            widget = widget.parent()?;
        }
        self.listed_row(|row| *row == widget)
    }

    /// The first row of the visible list that `wanted` takes.
    fn listed_row(
        &self,
        wanted: impl Fn(&gtk::Widget) -> bool,
    ) -> Option<(Option<Arc<Entry>>, gtk::Widget)> {
        let content = self.active_content();
        let imp = content.imp();
        let grid = imp.brief_mode.get();
        let hit = |cell: &gtk::Stack| {
            let mut row: gtk::Widget = cell.clone().upcast();
            while !is_row(&row) {
                row = row.parent()?;
            }
            (cell.is_mapped() && wanted(&row)).then_some(row)
        };
        let entry_of = |item: &glib::WeakRef<gtk::ListItem>| {
            item.upgrade()
                .and_then(|item| item.item())
                .and_downcast::<EntryObject>()
                .map(|object| object.entry())
        };
        let cells = imp.name_cells.borrow();
        let items = imp.name_items.borrow();
        let rows = cells
            .iter()
            .filter(|((in_grid, _), _)| *in_grid == grid)
            .filter_map(|(key, cell)| {
                let row = hit(&cell.upgrade()?)?;
                Some((entry_of(items.get(key)?)?, row))
            });
        let parents = imp.parent_cells.borrow();
        // The list item of ".." may show another row by now.
        let parent = parents.get(&grid).and_then(|(cell, item)| {
            entry_of(item)?.is_none().then_some(())?;
            Some((None, hit(&cell.upgrade()?)?))
        });
        parent.or_else(|| rows.into_iter().next())
    }

    /// The view of the shown tab (of a panel host), or this view itself. The
    /// shown tab always has its view: see [`Self::build_tab`].
    pub(crate) fn active_content(&self) -> Self {
        if self.imp().panel_host.get() {
            self.imp()
                .tab_view
                .selected_page()
                .and_then(|page| page.child().downcast::<TabSlot>().ok())
                .and_then(|slot| slot.content())
                .unwrap_or_else(|| self.clone())
        } else {
            self.clone()
        }
    }
    pub fn selection(&self) -> gtk::SingleSelection {
        self.active_content().imp().selection.get().unwrap().clone()
    }
    pub fn view(&self) -> gtk::ColumnView {
        self.active_content().imp().view.get().unwrap().clone()
    }
    pub fn grid(&self) -> gtk::GridView {
        self.active_content().imp().grid.get().unwrap().clone()
    }
    pub fn tab_view(&self) -> &adw::TabView {
        &self.imp().tab_view
    }
    pub fn tab_bar(&self) -> &adw::TabBar {
        &self.imp().tab_bar
    }

    pub fn set_bars_visible(&self, status: bool, tabs: bool) {
        self.imp().tab_bar.set_visible(tabs);
        self.imp().status_bars_hidden.set(!status);
        for content in self.built_tabs() {
            content.imp().status_bar.set_visible(status);
        }
    }

    pub fn status_bar_visible(&self) -> bool {
        self.active_content().imp().status_bar.is_visible()
    }

    pub fn quick_filter_entry(&self) -> gtk::Entry {
        self.active_content().imp().quick_filter_entry.get()
    }

    /// The visible tab's filter chip: (bar, edit button, clear button, label).
    pub(crate) fn filter_chip(&self) -> (gtk::Box, gtk::Button, gtk::Button, gtk::Label) {
        let imp = self.active_content();
        let imp = imp.imp();
        (
            imp.filter_chip_bar.get(),
            imp.filter_chip_edit.get(),
            imp.filter_chip_clear.get(),
            imp.filter_chip_label.get(),
        )
    }

    /// The visible tab's search-results chip: (chip, edit button, clear
    /// button, label). It shares the bar and the look of the filter chip.
    pub(crate) fn search_chip(&self) -> (gtk::Box, gtk::Button, gtk::Button, gtk::Label) {
        let imp = self.active_content();
        let imp = imp.imp();
        (
            imp.search_chip.get(),
            imp.search_chip_edit.get(),
            imp.search_chip_clear.get(),
            imp.search_chip_label.get(),
        )
    }

    /// The chip's refresh button; shown for the result of a duplicate search.
    pub(crate) fn search_chip_refresh(&self) -> gtk::Button {
        self.active_content().imp().search_chip_refresh.get()
    }

    pub(crate) fn quick_filter_error(&self) -> gtk::Label {
        self.active_content().imp().quick_filter_error.get()
    }

    pub(crate) fn status_bar(&self) -> gtk::Box {
        self.active_content().imp().status_bar.get()
    }

    pub fn set_panel_host(&self) {
        self.imp().panel_host.set(true);
        self.imp().content_stack.set_visible(false);
        self.imp().status_bar.set_visible(false);
        self.follow_own_width();
    }

    /// Names the file lists of every tab for assistive technology; tabs added
    /// later get the name too.
    pub fn set_list_label(&self, label: &str) {
        self.imp().list_label.replace(label.to_owned());
        for content in self.built_tabs() {
            content.apply_list_label(label);
        }
    }

    /// Gives the lists of a tab that came from the other panel the name of
    /// this one.
    pub(crate) fn name_lists_of(&self, slot: &TabSlot) {
        if let Some(content) = slot.content() {
            content.apply_list_label(&self.imp().list_label.borrow());
        }
    }

    pub(super) fn apply_list_label(&self, label: &str) {
        if let Some(view) = self.imp().view.get() {
            crate::a11y::name_list(view, label);
        }
        if let Some(grid) = self.imp().grid.get() {
            crate::a11y::name_list(grid, label);
        }
    }

    pub fn set_syncing_pages(&self, syncing: bool) {
        self.imp().syncing_pages.set(syncing);
    }

    pub fn syncing_pages(&self) -> bool {
        self.imp().syncing_pages.get()
    }

    pub fn set_closing_tab_id(&self, tab_id: Option<u64>) {
        self.imp().closing_tab_id.set(tab_id);
    }

    pub fn closing_tab_id(&self) -> Option<u64> {
        self.imp().closing_tab_id.get()
    }
    pub fn set_tab_content(&self, tab_id: u64) {
        self.imp().tab_id.set(tab_id);
        self.imp().navigation.set_visible(false);
        self.imp().tab_bar.set_visible(false);
        self.imp().tab_view.set_visible(false);
    }
    pub fn tab_id(&self) -> u64 {
        self.imp().tab_id.get()
    }

    /// Every tab of this panel in the order of the tab bar, shown before or not.
    pub(crate) fn tab_pages(&self) -> Vec<(TabSlot, adw::TabPage)> {
        let pages = self.imp().tab_view.pages();
        (0..pages.n_items())
            .filter_map(|index| {
                let page = pages.item(index)?.downcast::<adw::TabPage>().ok()?;
                let slot = page.child().downcast::<TabSlot>().ok()?;
                Some((slot, page))
            })
            .collect()
    }

    /// The views of the tabs that were shown; the others have none to change.
    pub(crate) fn built_tabs(&self) -> Vec<Self> {
        self.tab_pages()
            .into_iter()
            .filter_map(|(slot, _)| slot.content())
            .collect()
    }

    /// Sets what each view made from now on is wired with.
    pub(crate) fn connect_tab_setup(&self, setup: impl Fn(&Self) + 'static) {
        self.imp().tab_setup.replace(Some(Rc::new(setup)));
    }

    /// The view of the tab in `slot`, made with the settings of this panel if
    /// the tab was never shown. It is empty until the tab is rendered.
    pub(crate) fn build_tab(&self, slot: &TabSlot) -> Self {
        if let Some(content) = slot.content() {
            return content;
        }
        let content: Self = glib::Object::new();
        content.set_tab_content(slot.tab_id());
        content.set_show_parent(self.show_parent());
        self.pass_panel_width(&content);
        let label = self.imp().list_label.borrow().clone();
        if !label.is_empty() {
            content.apply_list_label(&label);
        }
        content.apply_compiled_color_rules(&self.imp().color_rules.borrow());
        content
            .imp()
            .status_bar
            .set_visible(!self.imp().status_bars_hidden.get());
        slot.set_child(Some(&content));
        let setup = self.imp().tab_setup.borrow().clone();
        if let Some(setup) = setup {
            setup(&content);
        }
        content
    }

    /// Makes the view of the tab at `index`, which is about to be shown.
    pub(crate) fn build_tab_at(&self, index: usize) {
        if let Some((slot, _)) = self.tab_pages().get(index) {
            self.build_tab(slot);
        }
    }

    pub fn set_color_rules(&self, rules: &[ColorRuleConfig]) {
        self.apply_compiled_color_rules(&compile_color_rules(rules));
    }

    pub(super) fn apply_compiled_color_rules(&self, rules: &[CompiledColorRule]) {
        let mut stored_rules = self.imp().color_rules.borrow_mut();
        stored_rules.clear();
        stored_rules.extend_from_slice(rules);
        drop(stored_rules);
        if self.imp().panel_host.get() {
            for content in self.built_tabs() {
                content.apply_compiled_color_rules(rules);
            }
        }

        let imp = self.imp();
        let model = imp.model.get().unwrap();
        let selected = imp.selection.get().unwrap().selected();
        let mut objects = Vec::with_capacity(model.n_items() as usize);
        let paths = imp.location.borrow().as_ref().and_then(row_paths);
        let split = self.split_names();
        let mut cache = imp.cache.borrow_mut();
        cache.clear();
        for index in 0..model.n_items() {
            let Some(object) = model.item(index).and_downcast::<EntryObject>() else {
                continue;
            };
            if let Some(entry) = object.entry() {
                let color_class = color_class_for_entry(rules, &entry.name.to_string_lossy());
                let object =
                    EntryObject::new(entry.clone(), object.marked(), color_class, paths.as_ref());
                object.apply_name_split(split);
                cache.insert(entry.key(), object.clone());
                objects.push(object);
            } else {
                objects.push(object);
            }
        }
        imp.rendering.set(true);
        model.splice(0, model.n_items(), &objects);
        imp.selection.get().unwrap().set_selected(
            if selected < u32::try_from(objects.len()).unwrap_or(u32::MAX) {
                selected
            } else if objects.is_empty() {
                gtk::INVALID_LIST_POSITION
            } else {
                0
            },
        );
        imp.rendering.set(false);
    }

    pub fn selected_tab_index(&self) -> Option<usize> {
        let page = self.imp().tab_view.selected_page()?;
        usize::try_from(self.imp().tab_view.page_position(&page)).ok()
    }

    pub fn select_tab_page(&self, index: usize) {
        let pages = self.imp().tab_view.pages();
        if let Some(page) = u32::try_from(index)
            .ok()
            .and_then(|index| pages.item(index))
            .and_downcast::<adw::TabPage>()
        {
            self.imp().tab_view.set_selected_page(&page);
        }
    }

    pub(crate) fn tab_page(&self, tab_id: u64) -> Option<(TabSlot, adw::TabPage)> {
        self.tab_pages()
            .into_iter()
            .find(|(slot, _)| slot.tab_id() == tab_id)
    }

    /// Sets the label and tooltip of `tab`'s page from its location: the name
    /// of its folder and its full path. Called after every render of the tab,
    /// so a navigation in a background tab updates it too.
    pub fn refresh_tab_label(&self, tab: &TabState) {
        if let Some((_, page)) = self.tab_page(tab.id) {
            let title = tab_title(tab);
            if page.title() != title {
                page.set_title(&title);
            }
            let tooltip = tab_tooltip(tab);
            if page.tooltip().as_deref() != Some(tooltip.as_str()) {
                page.set_tooltip(&tooltip);
            }
            set_lock_indicator(&page, tab.lock);
        }
    }

    /// The view of tab `tab_id`, if it is in this panel and was shown.
    pub fn tab_content(&self, tab_id: u64) -> Option<Self> {
        self.tab_page(tab_id)?.0.content()
    }

    pub(crate) fn set_page_order(&self, page: &adw::TabPage, position: usize) {
        if let Ok(position) = i32::try_from(position) {
            self.imp().tab_view.reorder_page(page, position);
        }
    }
    pub fn connect_mark_click(&self, handler: impl Fn(EntryKey, gtk::gdk::ModifierType) + 'static) {
        *self.imp().mark_click.borrow_mut() = Some(Box::new(handler));
    }
    /// `handler(entry, new_name, follow)`: `follow` asks for the cursor to
    /// move to the renamed item once it has its new name.
    pub fn connect_rename(&self, handler: impl Fn(Arc<lcmd_core::Entry>, String, bool) + 'static) {
        *self.imp().rename.borrow_mut() = Some(Box::new(handler));
    }
    /// The line under the list of this page that says why the inline editor's
    /// text is refused.
    pub(crate) fn name_error(&self) -> gtk::Label {
        self.imp().name_error.get()
    }
    /// `handler(entry)` makes the check of the names typed for `entry` in the
    /// inline editor; it is asked once when an edit starts.
    pub(crate) fn connect_name_check(
        &self,
        handler: impl Fn(&lcmd_core::Entry) -> super::NameCheck + 'static,
    ) {
        *self.imp().name_check.borrow_mut() = Some(Box::new(handler));
    }
    pub(crate) fn name_check(&self, entry: &lcmd_core::Entry) -> Option<super::NameCheck> {
        self.imp()
            .name_check
            .borrow()
            .as_ref()
            .map(|handler| handler(entry))
    }
    pub fn connect_context_click(
        &self,
        handler: impl Fn(Option<Arc<lcmd_core::Entry>>, &gtk::Widget, f64, f64, bool) + 'static,
    ) {
        *self.imp().context_click.borrow_mut() = Some(Box::new(handler));
    }
}

/// The indicator icon of a locked tab and the words for the lock.
fn lock_texts(lock: TabLock) -> (&'static str, String) {
    // A closed padlock for a tab that stays, an open one for a tab that may
    // change folders (and returns to its own).
    match lock {
        TabLock::Unlocked => ("", String::new()),
        TabLock::Fixed => ("changes-prevent-symbolic", gettext("Locked tab")),
        TabLock::Roaming => (
            "changes-allow-symbolic",
            gettext("Locked tab, folder changes allowed"),
        ),
    }
}

/// The tooltip of a tab's page (Pango markup): the folder's path (the title,
/// where the path is an internal address) and, on a line of its own, the lock.
/// The tab bar shows no tooltip of the padlock and gives assistive technology
/// only this text as the tab's description.
pub(super) fn tab_tooltip(tab: &TabState) -> String {
    let place = crate::window::location_title::title(&tab.location)
        .or_else(|| crate::tools::usage_view::title(&tab.location))
        .unwrap_or_else(|| tab.location.to_string());
    let mut tooltip = glib::markup_escape_text(&place).to_string();
    let (_, lock) = lock_texts(tab.lock);
    if !lock.is_empty() {
        tooltip.push('\n');
        tooltip.push_str(&glib::markup_escape_text(&lock));
    }
    tooltip
}

/// Shows the lock of a tab as the indicator icon of its page.
pub(super) fn set_lock_indicator(page: &adw::TabPage, lock: TabLock) {
    let (icon, tooltip) = lock_texts(lock);
    if page.indicator_tooltip().as_str() == tooltip {
        return;
    }
    if icon.is_empty() {
        page.set_indicator_icon(None::<&gio::Icon>);
    } else {
        page.set_indicator_icon(Some(&gio::ThemedIcon::new(icon)));
    }
    page.set_indicator_tooltip(&tooltip);
}
