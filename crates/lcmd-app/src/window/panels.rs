use crate::dialogs::name_field::NameContext;
use gtk::prelude::*;
use lcmd_core::{Location, Msg, Side, SortKey};

use super::LcmdWindow;
use crate::i18n::gettext;
use crate::panel::PanelView;

impl LcmdWindow {
    #[allow(clippy::too_many_lines)]
    pub(super) fn setup_panels(&self) {
        for side in [Side::Left, Side::Right] {
            let panel = self.panel(side);
            panel.set_panel_host();
            let weak = self.downgrade();
            panel.connect_columns_fit_changed(move || {
                if let Some(window) = weak.upgrade() {
                    window.columns_fit_changed(side);
                }
            });
            panel.set_list_label(&match side {
                Side::Left => gettext("Files in the left panel"),
                Side::Right => gettext("Files in the right panel"),
            });
            let tabs = self
                .controller()
                .store
                .borrow()
                .state()
                .panel(side)
                .tabs
                .clone();
            panel.set_syncing_pages(true);
            for tab in &tabs {
                let (content, _) = panel.append_tab(tab, panel.show_parent());
                self.setup_panel_page(side, &content);
            }
            let active_tab = self
                .controller()
                .store
                .borrow()
                .state()
                .panel(side)
                .active_tab;
            panel.select_tab_page(active_tab);
            panel.set_syncing_pages(false);

            let weak = self.downgrade();
            panel.tab_view().connect_selected_page_notify(move |view| {
                let Some(window) = weak.upgrade() else { return };
                let panel = window.panel(side);
                if panel.syncing_pages() {
                    return;
                }
                let Some(page) = view.selected_page() else {
                    return;
                };
                let Ok(index) = usize::try_from(view.page_position(&page)) else {
                    return;
                };
                window.dispatch(Msg::SelectTab { side, index });
            });
            let weak = self.downgrade();
            panel
                .tab_view()
                .connect_page_reordered(move |view, page, position| {
                    let Some(window) = weak.upgrade() else { return };
                    if window.panel(side).syncing_pages() {
                        return;
                    }
                    let Ok(content) = page.child().downcast::<PanelView>() else {
                        return;
                    };
                    if let Ok(position) = usize::try_from(position) {
                        window.dispatch(Msg::MoveTab {
                            from: side,
                            to: side,
                            tab_id: content.tab_id(),
                            position,
                        });
                    }
                    let _ = view;
                });
            let weak = self.downgrade();
            panel.tab_view().connect_page_detached(move |_, page, _| {
                let Some(window) = weak.upgrade() else { return };
                if window.panel(side).syncing_pages() {
                    return;
                }
                if let Ok(content) = page.child().downcast::<PanelView>() {
                    super::tab_windows::remember_detached(&window, side, content.tab_id());
                }
            });
            let weak = self.downgrade();
            panel
                .tab_view()
                .connect_page_attached(move |_, page, position| {
                    let Some(window) = weak.upgrade() else { return };
                    if window.panel(side).syncing_pages() {
                        return;
                    }
                    let Ok(content) = page.child().downcast::<PanelView>() else {
                        return;
                    };
                    // A page of another window's tab bar: the tab moves by its
                    // state, the page is replaced.
                    if let Some(source) = super::tab_windows::take_foreign_detached(&window) {
                        if let Ok(position) = usize::try_from(position) {
                            window.adopt_dropped_page(side, page, source, position);
                        }
                        return;
                    }
                    let tab_id = content.tab_id();
                    let source = {
                        let store = window.controller().store.borrow();
                        [Side::Left, Side::Right].into_iter().find(|candidate| {
                            store
                                .state()
                                .panel(*candidate)
                                .tabs
                                .iter()
                                .any(|tab| tab.id == tab_id)
                        })
                    };
                    if let Some(source) = source
                        && source != side
                        && let Ok(position) = usize::try_from(position)
                    {
                        window.dispatch(Msg::MoveTab {
                            from: source,
                            to: side,
                            tab_id,
                            position,
                        });
                    }
                });
            let weak = self.downgrade();
            panel.tab_view().connect_close_page(move |view, page| {
                let Some(window) = weak.upgrade() else {
                    view.close_page_finish(page, true);
                    return glib::Propagation::Stop;
                };
                let panel = window.panel(side);
                if panel.syncing_pages() {
                    view.close_page_finish(page, true);
                    return glib::Propagation::Stop;
                }
                let Ok(content) = page.child().downcast::<PanelView>() else {
                    view.close_page_finish(page, false);
                    return glib::Propagation::Stop;
                };
                let tab_id = content.tab_id();
                if window.tab_is_locked(side, tab_id) {
                    view.close_page_finish(page, false);
                    window.close_tab_or_explain(side, tab_id);
                    return glib::Propagation::Stop;
                }
                let can_close = {
                    let store = window.controller().store.borrow();
                    store.state().panel(side).tabs.len() > 1
                        && store
                            .state()
                            .panel(side)
                            .tabs
                            .iter()
                            .any(|tab| tab.id == tab_id)
                };
                if !can_close {
                    view.close_page_finish(page, false);
                    return glib::Propagation::Stop;
                }
                panel.set_closing_tab_id(Some(tab_id));
                window.dispatch(Msg::CloseTab { side, tab_id });
                panel.set_closing_tab_id(None);
                view.close_page_finish(page, true);
                glib::Propagation::Stop
            });
            let click = gtk::GestureClick::new();
            click.set_button(2);
            let weak = self.downgrade();
            click.connect_pressed(move |_, _, _, _| {
                if let Some(window) = weak.upgrade() {
                    let id = window
                        .controller()
                        .store
                        .borrow()
                        .state()
                        .panel(side)
                        .active_tab()
                        .id;
                    window.close_tab_or_explain(side, id);
                }
            });
            panel.tab_bar().add_controller(click);
            self.setup_tab_menu(side);
            let click = gtk::GestureClick::new();
            let weak = self.downgrade();
            click.connect_pressed(move |_, _, _, _| {
                if let Some(window) = weak.upgrade() {
                    window.activate_clicked_panel(side);
                }
            });
            panel.add_controller(click);
        }
    }

    /// A button press somewhere in the panel of `side`: it becomes the active
    /// one. A part that takes no focus, as the status line or the space under
    /// the list, would leave the keyboard focus (and the focus ring) in the
    /// other panel.
    fn activate_clicked_panel(&self, side: Side) {
        self.dispatch(Msg::SwitchActiveTo(side));
        let other: gtk::Widget = self.panel(side.other()).clone().upcast();
        if gtk::prelude::GtkWindowExt::focus(self).is_some_and(|focus| focus.is_ancestor(&other)) {
            self.panel(side).focus_list();
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn setup_panel_page(&self, side: Side, panel: &PanelView) {
        // The handlers below belong to widgets of the panel itself: they hold it
        // weakly, or a closed tab would never be freed.
        let weak = self.downgrade();
        let content = panel.downgrade();
        panel.quick_filter_entry().connect_changed(move |entry| {
            let Some((window, content)) = weak.upgrade().zip(content.upgrade()) else {
                return;
            };
            if content.rendering() {
                return;
            }
            let state = window.state_snapshot();
            let Some(side) = [Side::Left, Side::Right]
                .into_iter()
                .find(|side| state.panel(*side).active_tab().id == content.tab_id())
            else {
                return;
            };
            window.dispatch(Msg::SetQuickFilter {
                side,
                query: entry.text().to_string(),
                mode: window.config_snapshot().general.quick_filter_mode,
            });
        });
        let weak = self.downgrade();
        panel.connect_mark_click(move |key, modifiers| {
            let Some(window) = weak.upgrade() else { return };
            window.dispatch(Msg::SwitchActiveTo(side));
            if modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK) {
                window.dispatch(Msg::MarkRange(key));
            } else {
                window.dispatch(Msg::ToggleMarkEntry(key.clone()));
                let selection = window.panel(side).selection();
                if let Some(position) = (0..selection.n_items()).find(|&index| {
                    selection
                        .item(index)
                        .and_downcast::<crate::panel::entry_object::EntryObject>()
                        .and_then(|object| object.entry())
                        .is_some_and(|entry| entry.key() == key)
                }) {
                    selection.set_selected(position);
                }
            }
            // The click was claimed for the mark, so GTK left the focus frame
            // on the row that had it: it goes with the cursor.
            let panel = window.panel(side);
            if panel.list_has_focus() {
                panel.focus_cursor_row();
            }
        });
        let weak = self.downgrade();
        let content = panel.downgrade();
        panel.selection().connect_selected_notify(move |_| {
            if let Some((window, content)) = weak.upgrade().zip(content.upgrade()) {
                if content.rendering()
                    || window.with_state(|state| state.panel(side).active_tab().id)
                        != content.tab_id()
                {
                    return;
                }
                if window.active() != side {
                    window.dispatch(Msg::SwitchActiveTo(side));
                }
                window.dispatch(Msg::SetCursor(
                    content.selected_entry().map(|entry| entry.key()),
                ));
            }
        });
        let weak = self.downgrade();
        panel.view().connect_activate(move |_, position| {
            if let Some(window) = weak.upgrade() {
                window.dispatch(Msg::SwitchActiveTo(side));
                window.panel(side).selection().set_selected(position);
                window.activate_selected();
            }
        });
        let weak = self.downgrade();
        panel.grid().connect_activate(move |_, position| {
            if let Some(window) = weak.upgrade() {
                window.dispatch(Msg::SwitchActiveTo(side));
                window.panel(side).selection().set_selected(position);
                window.activate_selected();
            }
        });
        let panel = panel.clone();
        let sorter = panel
            .view()
            .sorter()
            .and_downcast::<gtk::ColumnViewSorter>()
            .unwrap();
        let sort_panel = panel.downgrade();
        let weak = self.downgrade();
        sorter.connect_changed(move |sorter, _| {
            let Some((window, sort_panel)) = weak.upgrade().zip(sort_panel.upgrade()) else {
                return;
            };
            if sort_panel.rendering() {
                return;
            }
            let Some(column) = sorter.primary_sort_column() else {
                return;
            };
            let key = match sort_panel.column_id(&column).as_deref() {
                Some("name") => SortKey::Name,
                Some("ext") => SortKey::Ext,
                Some("size") => SortKey::Size,
                Some("modified" | "deleted") => SortKey::Date,
                Some("attrs") => SortKey::Attrs,
                Some(lcmd_core::git::COLUMN_ID) => SortKey::Git,
                Some(lcmd_core::comments::COLUMN_ID) => SortKey::Comment,
                Some(lcmd_core::owner::COLUMN_ID) => SortKey::Owner,
                Some(other) => match lcmd_core::custom_column_id(other) {
                    Some(id) => SortKey::Custom(id.to_owned()),
                    None => return,
                },
                None => return,
            };
            window.dispatch(Msg::SwitchActiveTo(side));
            let mut spec = window
                .controller()
                .store
                .borrow()
                .state()
                .panel(side)
                .active_tab()
                .sort
                .clone();
            spec.key = key;
            spec.ascending = sorter.primary_sort_order() == gtk::SortType::Ascending;
            window.dispatch(Msg::SetSort(spec));
        });
        let (_, chip_edit, chip_clear, _) = panel.filter_chip();
        let weak = self.downgrade();
        chip_edit.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                window.edit_filter(side);
            }
        });
        let weak = self.downgrade();
        chip_clear.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                window.clear_filters(side);
            }
        });
        let (_, search_edit, search_clear, _) = panel.search_chip();
        let weak = self.downgrade();
        search_edit.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                window.dispatch(Msg::SwitchActiveTo(side));
                if crate::tools::duplicates_view::is_results(&window.location(side)) {
                    window.operations().find_duplicates();
                } else {
                    crate::search::search_window::reopen_for(&window, side);
                }
            }
        });
        let weak = self.downgrade();
        panel.search_chip_refresh().connect_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                window.dispatch(Msg::SwitchActiveTo(side));
                crate::tools::duplicates_view::refresh(&window, side);
            }
        });
        let weak = self.downgrade();
        search_clear.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                crate::panel::results_view::leave(&window, side);
            }
        });
        let weak = self.downgrade();
        panel.loading_cancel_button().connect_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                window.dispatch(Msg::SwitchActiveTo(side));
                window.cancel_loading();
            }
        });
        for retry in [panel.retry_button(), panel.diagnosis_retry_button()] {
            let weak = self.downgrade();
            retry.connect_clicked(move |_| {
                if let Some(window) = weak.upgrade() {
                    window.dispatch(Msg::SwitchActiveTo(side));
                    // A location opened as administrator: authenticate again.
                    if crate::elevate::retry(&window, side) {
                        return;
                    }
                    // A network location that is not mounted (any more) is
                    // mounted again first; the refresh follows the mount.
                    let weak = window.downgrade();
                    let remounting = crate::network::remount(&window, side, move || {
                        let Some(window) = weak.upgrade() else {
                            return;
                        };
                        match window.location(side) {
                            // The real address of a location with a key
                            // file (listed by the built-in SFTP client, now
                            // off) is mounted and opened as its SSH alias.
                            Location::Remote { uri }
                                if lcmd_core::network::ssh_alias::to_mount_uri(&uri) != uri =>
                            {
                                crate::network::navigate_to(&window, side, &uri);
                            }
                            _ => window.dispatch(Msg::Refresh),
                        }
                    });
                    if !remounting {
                        window.dispatch(Msg::Refresh);
                    }
                }
            });
        }
        let weak = self.downgrade();
        panel.elevate_button().connect_clicked(move |_| {
            if let Some(window) = weak.upgrade()
                && let Some(target) = crate::elevate::target(&window, side)
            {
                crate::elevate::open(&window, side, &target);
            }
        });
        let weak = self.downgrade();
        let content = panel.downgrade();
        panel
            .diagnosis_copy_button()
            .connect_clicked(move |button| {
                let Some(report) = content
                    .upgrade()
                    .and_then(|content| content.diagnosis_report())
                else {
                    return;
                };
                button.clipboard().set_text(&report);
                if let Some(window) = weak.upgrade() {
                    window.notify(
                        crate::window::notice::Notice::new(gettext(
                            "Details copied to the clipboard",
                        ))
                        .anywhere()
                        .replacing("diagnosis-copied"),
                    );
                }
            });
        let click = gtk::GestureClick::new();
        let weak = self.downgrade();
        click.connect_pressed(move |_, _, _, _| {
            if let Some(window) = weak.upgrade() {
                window.activate_clicked_panel(side);
            }
        });
        panel.add_controller(click);
        let weak = self.downgrade();
        panel.connect_name_check(move |entry| {
            let Some(window) = weak.upgrade() else {
                return Box::new(|_| None);
            };
            let folder = lcmd_core::parent_location(&entry.location);
            let folder_names = NameContext::of(&window, side, folder.as_ref());
            let old = entry.name.to_string_lossy().into_owned();
            Box::new(move |name| folder_names.problem(name, Some(&old)))
        });
        let weak = self.downgrade();
        panel.connect_rename(move |entry, name, follow| {
            if let Some(window) = weak.upgrade() {
                window
                    .operations()
                    .rename_entry(side, &entry, &name, follow);
            }
        });
        let weak = self.downgrade();
        panel.connect_miller_navigate({
            let weak = self.downgrade();
            move |message| {
                if let Some(window) = weak.upgrade() {
                    window.dispatch(Msg::SwitchActiveTo(side));
                    window.dispatch(message);
                    window.panel(side).focus_list();
                }
            }
        });
        panel.connect_context_click(move |entry, widget, x, y, shift| {
            if let Some(window) = weak.upgrade() {
                window.right_click(side, entry.as_deref(), widget, (x, y), shift);
            }
        });
    }

    pub(super) fn sync_panel_tabs(&self, side: Side) {
        let (tabs, active) = {
            let store = self.controller().store.borrow();
            let panel = store.state().panel(side);
            (panel.tabs.clone(), panel.active_tab)
        };
        let panel = self.panel(side);
        panel.set_syncing_pages(true);
        let current = panel.tab_pages();
        for (content, page) in &current {
            let exists = tabs.iter().any(|tab| tab.id == content.tab_id());
            if !exists && panel.closing_tab_id() != Some(content.tab_id()) {
                panel.tab_view().close_page(page);
            }
        }
        for tab in &tabs {
            if panel.tab_page(tab.id).is_none() {
                let (content, _) = panel.append_tab(tab, panel.show_parent());
                self.setup_panel_page(side, &content);
            } else {
                panel.refresh_tab_label(tab);
            }
        }
        for (index, tab) in tabs.iter().enumerate() {
            if let Some((content, _)) = panel.tab_page(tab.id) {
                panel.set_page_order(&content, index);
            }
        }
        panel.select_tab_page(active);
        panel.set_syncing_pages(false);
    }
}
