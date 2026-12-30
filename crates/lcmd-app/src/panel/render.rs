use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{Entry, EntryKey, LoadState, TabState};

use super::{
    EntryObject, LOADING_DELAY, PanelView, color_class_for_entry, column_view, cursor_comment,
    diagnosis_page, has_parent_row, loading_key, loading_title, row_paths, set_mnemonic_label,
    tab_title,
};
use crate::i18n::{Fill, gettext, ngettext};

impl PanelView {
    pub fn render(&self, tab: &TabState) {
        self.render_changed(tab, false);
    }

    /// [`Self::render`] after a change of the folder
    /// ([`lcmd_core::Msg::ListingDelta`]): a row whose entry is the one it
    /// shows is left as it is, and only the changed ranges are replaced in the
    /// list. Such a change adds no mark and brings no new Git status, comments
    /// or folder sizes.
    pub(crate) fn render_delta(&self, tab: &TabState) {
        self.render_changed(tab, true);
    }

    /// What a folder says whose `count` items are all hidden files that are
    /// not shown, with the key that shows them if there is one.
    fn only_hidden_text(&self, count: usize) -> String {
        let key = self
            .root()
            .and_downcast::<crate::window::LcmdWindow>()
            .and_then(|window| {
                let bindings = window.config_snapshot().keymap.bindings;
                lcmd_app::command_surfaces::primary_accel(
                    "panel.toggle-hidden",
                    &lcmd_app::command_surfaces::effective_accels(&bindings),
                )
            })
            .and_then(gtk::accelerator_parse)
            .map(|(key, modifiers)| gtk::accelerator_get_label(key, modifiers));
        let count = count as u64;
        match key {
            // Translators: in an empty-looking folder. {n} is the number of
            // hidden files and folders, {key} the shortcut, such as "Ctrl+H".
            Some(key) => ngettext(
                "This folder has only {n} hidden item. {key} shows it.",
                "This folder has only {n} hidden items. {key} shows them.",
                count,
            )
            .fill(&[("n", &count), ("key", &key)]),
            // Translators: {n} is the number of hidden files and folders.
            None => ngettext(
                "This folder has only {n} hidden item.",
                "This folder has only {n} hidden items.",
                count,
            )
            .fill(&[("n", &count)]),
        }
    }

    /// Whether `tab` is reading the folder on show once more, or has just done
    /// so (the render that shows the end of that read).
    fn rereads(&self, tab: &TabState) -> bool {
        let imp = self.imp();
        let LoadState::Loading { r#gen } = tab.load else {
            return imp.rereading.replace(false);
        };
        let read = Some((tab.id, r#gen));
        if imp.read_seen.replace(read) != read {
            imp.rereading
                .set(imp.location.borrow().as_ref() == Some(&tab.location));
        }
        imp.rereading.get()
    }

    /// Gives a screen reader the sentence of a folder that looks empty, once
    /// each time such a folder is entered, and only in the panel with the focus.
    fn say_empty_note(&self, tab: &TabState, says: bool, changed_location: bool) {
        let imp = self.imp();
        if changed_location {
            imp.note_said.take();
        }
        if !says || imp.note_said.borrow().as_ref() == Some(&tab.location) {
            return;
        }
        imp.note_said.replace(Some(tab.location.clone()));
        if self.is_mapped() && self.in_active_panel() {
            crate::a11y::announce(&*imp.status_label, &imp.empty_note.label());
        }
    }

    /// Whether this view is in the panel that has the focus.
    fn in_active_panel(&self) -> bool {
        std::iter::successors(Some(self.clone().upcast::<gtk::Widget>()), |widget| {
            widget.parent()
        })
        .any(|widget| widget.is::<PanelView>() && widget.has_css_class("active"))
    }

    #[allow(clippy::too_many_lines)]
    fn render_changed(&self, tab: &TabState, delta: bool) {
        let active = self.active_content();
        if active != *self {
            active.render_changed(tab, delta);
            if let Some(page) = self.imp().tab_view.selected_page() {
                page.set_title(&tab_title(tab));
                page.set_tooltip(&super::accessors::tab_tooltip(tab));
            }
            return;
        }
        let imp = self.imp();
        imp.rendering.set(true);
        let filter = &tab.filter.quick_filter;
        imp.quick_filter_bar.set_visible(filter.enabled());
        if imp.quick_filter_entry.text() != filter.query() {
            imp.quick_filter_entry.set_text(filter.query());
        }
        if let Some(error) = filter.error() {
            imp.quick_filter_entry.add_css_class("error");
            imp.quick_filter_error.set_label(
                &gettext("Invalid regular expression: {error}").fill(&[("error", &error)]),
            );
            imp.quick_filter_error.set_visible(true);
        } else {
            imp.quick_filter_entry.remove_css_class("error");
            imp.quick_filter_error.set_visible(false);
        }
        imp.listing_busy
            .set(matches!(tab.load, LoadState::Loading { .. }));
        imp.spinner
            .set_visible(imp.listing_busy.get() || imp.reading_fields.get());
        let visible: Vec<_> = tab.visible_entries().cloned().collect();
        let (marked, size) = tab.marks.summary(&tab.listing.entries);
        let chip = lcmd_app::filter_indicator::describe(
            tab.filter.mask.pattern(),
            filter.query(),
            filter.mode(),
            filter.error().is_some(),
        );
        let search = crate::search::search_form::results_info(&tab.location).map(|info| {
            let roots = if info.form.extra_roots.trim().is_empty() {
                info.form.root.clone()
            } else {
                format!("{}; {}", info.form.root, info.form.extra_roots.trim())
            };
            lcmd_app::filter_indicator::describe_search(
                &info.form.name,
                info.form.name_regex,
                &info.form.content,
                &roots,
            )
        });
        // The result of a duplicate search has a chip of its own kind.
        let search = search.or_else(|| crate::tools::duplicates_view::chip(&tab.location));
        imp.filter_chip_bar
            .set_visible(chip.is_some() || search.is_some());
        imp.filter_chip.set_visible(chip.is_some());
        if let Some(chip) = &chip {
            imp.filter_chip_label.set_label(&chip.label);
            imp.filter_chip.set_tooltip_text(Some(&chip.tooltip));
            imp.filter_chip_bar.set_tooltip_text(Some(&chip.tooltip));
        } else {
            imp.filter_chip_bar.set_tooltip_text(None);
        }
        imp.search_chip.set_visible(search.is_some());
        imp.search_chip_refresh
            .set_visible(crate::tools::duplicates_view::is_results(&tab.location));
        if let Some(search) = &search {
            imp.search_chip_label.set_label(&search.label);
            imp.search_chip.set_tooltip_text(Some(&search.tooltip));
        }
        let size = self.marked_total_with_folder_sizes(tab, size);
        let mut status = format!(
            "{} · {} {}",
            lcmd_core::plural::plural_len(
                tab.listing.entries.len(),
                "{marked} of 1 item",
                "{marked} of {n} items",
            )
            .replace("{marked}", &marked.to_string()),
            crate::appearance::size_format::format(size),
            lcmd_app::filter_indicator::shown_text(
                visible.len(),
                tab.listing.entries.len(),
                chip.is_some()
            )
        );
        let note = crate::tools::branch_view::status_note(
            &tab.location,
            matches!(tab.load, LoadState::Loading { .. }),
        )
        .or_else(|| crate::tools::duplicates_view::status_note(&tab.location));
        if let Some(note) = &note {
            status.push_str(" · ");
            status.push_str(note);
        }
        // With rows on show the loading page is not there to say it.
        if tab.waiting && !visible.is_empty() {
            status.push_str(" · ");
            status.push_str(&crate::window::waiting_text(&tab.location));
        }
        let comments = tab.comments.as_deref();
        let git = tab
            .git
            .as_ref()
            .filter(|_| crate::tools::git_view::enabled());
        let git_parts = git
            .map(crate::tools::git_view::status_parts)
            .unwrap_or_default();
        for part in &git_parts {
            status.push_str(" · ");
            status.push_str(part);
        }
        imp.status_base.replace(status.clone());
        imp.status_has_tip
            .set(note.is_some() || !git_parts.is_empty());
        let cursor_comment = cursor_comment(tab);
        if let Some(comment) = &cursor_comment {
            status.push_str(" · ");
            status.push_str(&lcmd_core::comments::one_line(comment));
        }
        imp.status_label.set_label(&status);
        // Marks are no widget state: say the new status when they change in
        // the tab that was already shown.
        let seen = Some((tab.id, marked));
        let before = imp.marked_seen.replace(seen);
        // A folder being read again is listed bit by bit: its counts are not
        // news (an operation that asked for the read says what it did).
        if !self.rereads(tab)
            && matches!(before, Some((id, count)) if id == tab.id && count != marked)
        {
            crate::a11y::announce(&*imp.status_label, &status);
        }
        imp.status_label.set_tooltip_text(
            (note.is_some() || !git_parts.is_empty() || cursor_comment.is_some())
                .then_some(status.as_str()),
        );
        imp.view_stack
            .get()
            .unwrap()
            .set_visible_child_name(if imp.brief_mode.get() {
                "brief"
            } else {
                "full"
            });
        if let LoadState::Failed {
            diagnosis: Some(diagnosis),
            ..
        } = &tab.load
        {
            self.end_loading_page();
            diagnosis_page::fill(
                &imp.diagnosis_page,
                &imp.diagnosis_groups,
                &imp.diagnosis_retry_button,
                diagnosis,
            );
            imp.diagnosis.replace(Some(diagnosis.clone()));
            let had_focus = imp
                .list_slot
                .state_flags()
                .contains(gtk::StateFlags::FOCUS_WITHIN);
            imp.content_stack.set_visible_child_name("diagnosis");
            if had_focus {
                // The page replaces the list: keep the focus (and the arrow keys)
                // in the panel.
                imp.diagnosis_retry_button.grab_focus();
                if !imp.diagnosis_retry_button.is_focus() {
                    imp.diagnosis_copy_button.grab_focus();
                }
            }
        } else if let LoadState::Failed {
            message,
            denied,
            unconnected,
            ..
        } = &tab.load
        {
            self.end_loading_page();
            imp.diagnosis.replace(None);
            let unconnected = *unconnected
                && matches!(&tab.location, lcmd_core::Location::Remote { uri }
                    if crate::network::is_server_uri(uri)
                        || lcmd_core::network::is_cloud_uri(uri));
            imp.retry_key.set(set_mnemonic_label(
                &imp.retry_button,
                &if unconnected {
                    // Translators: the "_" marks the letter that presses the button
                    // on the page of a server that is not connected (key C).
                    gettext("_Connect")
                } else {
                    // Translators: the "_" marks the letter that presses the button
                    // on the page of a folder that could not be read (key R).
                    gettext("_Retry")
                },
            ));
            imp.error_page.set_title(&if unconnected {
                gettext("Not connected")
            } else if *denied {
                gettext("Permission denied")
            } else {
                gettext("Unable to open folder")
            });
            let elevated = self
                .root()
                .and_downcast::<crate::window::LcmdWindow>()
                .is_some_and(|window| window.registry().is_elevated());
            let elevation = crate::elevate::offer(&tab.location, *denied, elevated);
            // Errors read "location not found: …": a sentence on this page.
            let message = crate::plugins::places::readable(message);
            let mut letters = message.chars();
            let message: String = if unconnected {
                gettext("The server of this folder is not connected.")
            } else {
                letters
                    .next()
                    .into_iter()
                    .flat_map(char::to_uppercase)
                    .chain(letters)
                    .collect()
            };
            imp.elevate_button
                .set_visible(elevation == crate::elevate::Offer::Button);
            let message = if elevation == crate::elevate::Offer::RunAsAdministrator {
                format!(
                    "{message}\n\n{}",
                    // Translators: shown on Windows below "permission denied: <folder>".
                    gettext("To open it, run lcmd as administrator.")
                )
            } else {
                message
            };
            // The description is markup, the message quotes a path.
            imp.error_page
                .set_description(Some(&glib::markup_escape_text(&message)));
            let had_focus = imp
                .list_slot
                .state_flags()
                .contains(gtk::StateFlags::FOCUS_WITHIN);
            imp.content_stack.set_visible_child_name("error");
            if had_focus {
                // The administrator button is the first choice when offered.
                if imp.elevate_button.is_visible() {
                    imp.elevate_button.grab_focus();
                } else {
                    imp.retry_button.grab_focus();
                }
            }
        } else {
            let want = loading_key(tab);
            if want != imp.loading_key.get() {
                imp.loading_key.set(want);
                imp.loading_shown.set(false);
                if let Some(key) = want {
                    let panel = self.downgrade();
                    let title = loading_title(&tab.location);
                    // The description is markup. A virtual listing has no
                    // place to name (its address is an internal one).
                    let place = (!matches!(tab.location, lcmd_core::Location::Virtual { .. }))
                        .then(|| {
                            glib::markup_escape_text(&crate::window::place_name(&tab.location))
                        });
                    imp.loading_page.set_description(place.as_deref());
                    glib::timeout_add_local_once(LOADING_DELAY, move || {
                        if let Some(panel) = panel.upgrade() {
                            panel.show_loading_page(key, &title);
                        }
                    });
                }
            }
            self.show_waiting(tab);
            let loading = want.is_some() && imp.loading_shown.get();
            let had_focus = !loading && imp.loading_cancel_button.has_focus();
            imp.content_stack
                .set_visible_child_name(if loading { "loading" } else { "list" });
            if had_focus {
                self.focus_list();
            }
        }
        // A results view says for itself that it has nothing.
        let hidden = tab.only_hidden();
        let says = matches!(tab.load, LoadState::Loaded { .. })
            && (tab.listing.entries.is_empty() || hidden.is_some())
            && !matches!(tab.location, lcmd_core::Location::Virtual { .. })
            && !lcmd_core::vfs::branch::is_branch_location(&tab.location);
        if says {
            let text = hidden.map_or_else(
                || gettext("This folder is empty"),
                |count| self.only_hidden_text(count),
            );
            imp.empty_note.set_label(&text);
        }
        imp.empty_note.set_visible(says);
        let changed_location = imp.location.borrow().as_ref() != Some(&tab.location);
        self.say_empty_note(tab, says, changed_location);
        let new_listing = changed_location || imp.generation.get() != tab.listing.generation;
        self.sync_folder_sizes(tab, new_listing);
        let shown = (imp.brief_mode.get(), imp.thumbnail_mode.get());
        let switched_view = imp.shown_view.replace(shown) != shown;
        if new_listing {
            if changed_location {
                imp.cache.borrow_mut().clear();
                imp.edit_stash.borrow_mut().take();
            }
            // A new read of the same folder keeps the row objects of entries
            // that did not change (the swap behind a cached listing then
            // leaves the rows, and with them the scroll position, alone).

            let left = imp.location.borrow_mut().replace(tab.location.clone());
            imp.generation.set(tab.listing.generation);
            imp.reveal_pending.set(true);
            imp.revealed_position.set(gtk::INVALID_LIST_POSITION);
            if changed_location {
                if let Some(left) = left {
                    self.report_top_of(left);
                }
                imp.restore_top.set(None);
                imp.scrolled_away.set(false);
                imp.restore_pending.set(
                    !imp.brief_mode.get()
                        && tab
                            .view_memory
                            .get(&tab.location)
                            .is_some_and(|pos| pos.top_index.is_some()),
                );
            }
        }
        let parent = has_parent_row(imp.show_parent.get(), &tab.location);
        let parent_rows = usize::from(parent);
        let model = imp.model.get().unwrap();
        let row_count = visible.len() + parent_rows;
        // The rows on show are told apart from the new ones where they stand
        // for the same listing and view. The order of a listing that sorts by
        // more than its entries may change altogether: that is compared as a
        // whole.
        let shown = imp.shown.borrow();
        let delta = delta
            && !new_listing
            && !switched_view
            && tab.sort.is_builtin()
            && model.n_items() as usize == shown.len() + parent_rows;
        let mut cache = imp.cache.borrow_mut();
        // Objects of entries that are gone are dropped once they outnumber the
        // listing (a delta drops its own below); this used to hash a key of
        // every entry on every render.
        let spare = if delta {
            tab.listing.entries.len() / 4 + 64
        } else {
            0
        };
        if cache.len() > tab.listing.entries.len() + spare {
            prune(&mut cache, tab);
        }
        let paths = row_paths(&tab.location);
        let split = self.split_names();
        let color_rules = imp.color_rules.borrow();
        // The row object of `entry`, made or brought up to date.
        let row = |cache: &mut HashMap<EntryKey, EntryObject>, entry: &Arc<Entry>| {
            let key = entry.key();
            let marked = !tab.marks.is_empty() && tab.marks.contains(&key);
            let cached = cache.get(&key).filter(|obj| {
                obj.entry()
                    .is_some_and(|known| Arc::ptr_eq(&known, entry) || *known == **entry)
                    && obj.has_path()
                        == (paths.is_some() || lcmd_core::duplicates::group_of(entry).is_some())
            });
            let mark_changed = cached.is_some_and(|obj| obj.is_marked() != marked);
            if cached.is_none() {
                // The colour class comes from the rules once, when the object is
                // made; new rules clear the cache (`apply_compiled_color_rules`).
                let color_class =
                    color_class_for_entry(&color_rules, &entry.name.to_string_lossy());
                let object = EntryObject::new(entry.clone(), marked, color_class, paths.as_ref());
                object.apply_name_split(split);
                cache.insert(key.clone(), object);
            } else if mark_changed {
                // In place: the object stays in the model (no splice, so GTK
                // keeps the keyboard focus on its row) and a row that shows it
                // updates itself from the `marked` notification.
                if let Some(obj) = cached {
                    obj.set_marked(marked);
                }
            }
            let obj = cache.get(&key).expect("object was just cached");
            self.apply_folder_size(entry, obj);
            obj.apply_git(
                git.and_then(|view| {
                    view.cell(&entry.name, matches!(entry.kind, lcmd_core::EntryKind::Dir))
                })
                .as_ref(),
            );
            obj.apply_comment(comments.and_then(|comments| comments.get_os(&entry.name)));
            obj.clone()
        };
        let old_len = model.n_items() as usize;
        let list_had_focus = self.list_has_focus() || self.list_holds_focus_widget();
        let selected = self.selection().selected() as usize;
        let away = if new_listing {
            None
        } else {
            self.scrolled_away_value()
        };
        let cursor_before = self.selected_entry().map(|entry| entry.key());
        // The rows the changes put in.
        let mut rows = Vec::new();
        let changes = if delta {
            let branch = lcmd_core::vfs::branch::is_branch_location(&tab.location);
            let changes = diff(&shown, &visible, |left, right| {
                tab.sort.listing_comparator(branch, left, right)
            });
            for change in &changes {
                rows.extend(
                    visible[change.at..change.at + change.added]
                        .iter()
                        .map(|entry| row(&mut cache, entry)),
                );
            }
            forget_rows(&mut cache, tab, model, parent_rows, &changes);
            coalesce(
                changes,
                &mut rows,
                selected.checked_sub(parent_rows),
                MOST_SPLICES,
                |old| {
                    model
                        .item(u32::try_from(old + parent_rows).expect("model index"))
                        .and_downcast()
                        .expect("a row of the model")
                },
            )
            .into_iter()
            .map(|change| Change {
                old: change.old + parent_rows,
                at: change.at + parent_rows,
                ..change
            })
            .collect()
        } else {
            rows.reserve(row_count);
            if parent {
                let old = if changed_location {
                    None
                } else {
                    model
                        .item(0)
                        .and_downcast::<EntryObject>()
                        .filter(|o| o.entry().is_none())
                };
                rows.push(old.unwrap_or_else(EntryObject::parent));
            }
            rows.extend(visible.iter().map(|entry| row(&mut cache, entry)));
            whole_change(model, &rows)
        };
        drop(color_rules);
        drop(cache);
        drop(shown);
        let removed_rows: usize = changes.iter().map(|change| change.removed).sum();
        // The rows from the first change to the end of the last one, as they
        // are afterwards.
        let changed_from = changes.first().map_or(old_len, |change| change.at);
        let changed_to = changes
            .last()
            .map_or(changed_from, |change| change.at + change.added);
        let rows_changed = !changes.is_empty();
        let cursor_replaced = changes
            .iter()
            .any(|change| (change.old..change.old + change.removed).contains(&selected));
        let set_aside = (!changed_location)
            .then(|| {
                self.set_aside_edit(|position| {
                    changes
                        .iter()
                        .any(|change| (change.old..change.old + change.removed).contains(&position))
                })
            })
            .flatten();
        // An open name editor (inline rename moving to the next item) keeps the
        // focus itself; taking it to another row would close the editor.
        let editing = self.editing_name_cell().is_some();
        if list_had_focus && !editing {
            // The row with the keyboard focus is about to be removed, and GTK
            // would drop the focus to the first row (or to the first focusable
            // widget of the window). Move it to a row that stays first: the one
            // before the removed range, else the one after it.
            if let Some(change) = changes
                .iter()
                .find(|change| (change.old..change.old + change.removed).contains(&selected))
            {
                let survivor = if change.old > 0 {
                    Some(change.old - 1)
                } else if change.old + change.removed < old_len {
                    Some(change.old + change.removed)
                } else {
                    None
                };
                if let Some(survivor) = survivor {
                    self.grab_row_focus(u32::try_from(survivor).expect("model index"));
                }
            }
        }
        for change in &changes {
            model.splice(
                u32::try_from(change.at).expect("model index"),
                u32::try_from(change.removed).expect("model length"),
                &rows[change.from..change.from + change.added],
            );
        }
        // With no row left to stay on (the only one was replaced) GTK has
        // dropped the focus after all: take it back into the list.
        if list_had_focus && removed_rows > 0 && !editing && !self.list_holds_focus_widget() {
            self.focus_list();
        }
        // The focus is left where it is while a name is typed, also when the
        // editor was set aside for its row: a row focused by scrolling gets the
        // focus at the next layout, after the editor is back, which would end
        // the edit and take the half-typed name.
        let refocus = !editing
            && !set_aside
                .as_ref()
                .is_some_and(|key| visible.iter().any(|entry| entry.has_key(key)));
        // The file whose name was being typed is gone: so is the editor.
        if let Some(key) = set_aside
            && !visible.iter().any(|entry| entry.has_key(&key))
        {
            self.clear_edit_stash();
            if list_had_focus {
                self.focus_list();
            }
        }
        let model_position =
            |index: usize| u32::try_from(index + parent_rows).expect("model index");
        // A rename in flight: the cursor goes straight to the new name once it
        // is listed, instead of to wherever the old name was.
        let followed = imp
            .follow_target
            .borrow()
            .as_ref()
            .and_then(|target| visible.iter().position(|entry| entry.location == *target));
        let cursor_position = followed
            .or_else(|| {
                tab.cursor
                    .as_ref()
                    .and_then(|key| visible.iter().position(|entry| entry.has_key(key)))
            })
            .map(model_position);
        let selected = cursor_position.unwrap_or_else(|| {
            if row_count == 0 {
                gtk::INVALID_LIST_POSITION
            } else if tab.cursor.is_some() {
                // The cursor's entry is not listed (yet): never fall back to
                // the ".." row while the folder is read. Keep the old position
                // while entries arrive, or show no cursor until it is known.
                match (visible.len(), tab.cursor_hint) {
                    (0, _) => gtk::INVALID_LIST_POSITION,
                    (count, Some(hint)) => model_position(hint.min(count - 1)),
                    (_, None) if matches!(tab.load, LoadState::Loading { .. }) => {
                        gtk::INVALID_LIST_POSITION
                    }
                    (_, None) => 0,
                }
            } else {
                0
            }
        });
        self.selection().set_selected(selected);
        // GTK keeps the focus on some row of the list, the ".." row here: its
        // frame is not shown while the place of the cursor is not known.
        self.set_awaiting_cursor(selected == gtk::INVALID_LIST_POSITION);
        if imp.restore_pending.get()
            && (!matches!(tab.load, LoadState::Loading { .. }) || tab.fresh.is_some())
        {
            // The folder was left before: put it back as it was (its listing is
            // complete, or the cached one stands in until the fresh read swaps).
            imp.restore_pending.set(false);
            let keys: Vec<_> = visible.iter().map(|entry| entry.key()).collect();
            let top = tab
                .view_memory
                .get(&tab.location)
                .and_then(|pos| pos.top_in(&keys));
            if let Some(top) = top {
                imp.restore_top.set(Some(model_position(top)));
                imp.reveal_pending.set(false);
                // Not restored here: until the next layout the adjustment still
                // describes the rows of the model that was just replaced (a
                // big folder left a few moments ago), and a scroll value
                // computed from it is wrong. The layout reports the new height
                // (`try_restore_top` from the adjustment's notifications), and
                // `settle_restore` covers a list whose height did not change.
                self.settle_restore();
            }
        }
        let restoring = imp.restore_pending.get() || imp.restore_top.get().is_some();
        if restoring
            && let Some(target) = cursor_position
            && (target != imp.revealed_position.get()
                || changes.iter().any(|change| {
                    (change.at..change.at + change.added).contains(&(target as usize))
                }))
        {
            // The scroll position is put back after the next layouts, or when
            // the folder is read. The cursor row is shown and gets the focus
            // now, or the frame would be seen on the ".." row until then.
            imp.revealed_position.set(target);
            self.scroll_to_position_with(target, refocus && self.list_has_focus());
        }
        if !restoring
            && list_had_focus
            && selected != gtk::INVALID_LIST_POSITION
            && let Some(value) = away
            && self.selected_entry().map(|entry| entry.key()) == cursor_before
        {
            // The user looks at another part of the folder: only the focus
            // goes back to the cursor row, where that one was replaced.
            if cursor_replaced {
                self.scroll_to_position_with(selected, refocus);
                self.keep_scrolled_at(value);
            }
        } else if !restoring
            && list_had_focus
            && selected != gtk::INVALID_LIST_POSITION
            && rows_changed
            && (changed_from.saturating_sub(1)..=changed_to).contains(&(selected as usize))
        {
            // The frame follows the cursor row after rows were removed or
            // inserted next to it (an open name editor keeps the focus).
            let kept = self.visible_scroll_value(selected);
            self.scroll_to_position_with(selected, refocus);
            if let Some(value) = kept {
                // GTK re-anchors on the replaced row and moves the frame by a
                // row; a cursor row that was in view keeps the frame still.
                self.hold_scroll_value(value);
            }
        }
        if imp.reveal_pending.get() && !restoring {
            // Selecting a row does not scroll the list, and replacing the model
            // leaves the viewport at the top. Reveal the cursor once its row is
            // in the model (it may arrive in a later chunk, and later chunks may
            // move it), but only while this listing is still loading so that
            // later updates never fight the user's own scrolling.
            let target = if tab.cursor.is_some() {
                cursor_position
            } else {
                (selected != gtk::INVALID_LIST_POSITION).then_some(selected)
            };
            if let Some(target) = target
                && target != imp.revealed_position.get()
            {
                imp.revealed_position.set(target);
                self.scroll_to_position(target);
                self.settle_reveal(target);
            }
            if !matches!(tab.load, LoadState::Loading { .. }) {
                imp.reveal_pending.set(false);
            }
        }
        if switched_view && !new_listing && !restoring && selected != gtk::INVALID_LIST_POSITION {
            // The list now shown has a scroll position of its own, from before.
            self.reveal_after_view_switch(selected);
        }
        imp.shown.replace(visible);
        self.miller_sync(tab, new_listing);
        self.usage_sync(&tab.location);
        column_view::sync_sort_indicator(self, Some(&tab.sort));
        imp.rendering.set(false);
    }
}

/// The most separate ranges a delta replaces in the list: every one is a signal
/// the list works through, so ranges close to each other are joined beyond this.
const MOST_SPLICES: usize = 200;

/// Rows to replace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Change {
    /// The first of them among the rows on show.
    old: usize,
    /// The first of the rows that replace them among the new ones; the position
    /// of the splice, as those before it are in place by then.
    at: usize,
    removed: usize,
    added: usize,
    /// Where the rows to put in start in the list of them.
    from: usize,
}

/// The changes from the entries `old` to the entries `new`, both in the order
/// `compare` gives: a row stays only where the entry is the same one. The
/// comparisons are made where the two differ, so this is one pass of pointer
/// comparisons for a few changed entries. A wrong order costs rows replaced
/// needlessly, never a wrong list.
fn diff<T>(old: &[Arc<T>], new: &[Arc<T>], compare: impl Fn(&T, &T) -> Ordering) -> Vec<Change> {
    let mut changes: Vec<Change> = Vec::new();
    let (mut left, mut right, mut from) = (0, 0, 0);
    while left < old.len() || right < new.len() {
        let order = match (old.get(left), new.get(right)) {
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => {
                (left, right) = (left + 1, right + 1);
                continue;
            }
            (Some(a), Some(b)) => compare(a, b),
            (Some(_), None) => Ordering::Less,
            (None, _) => Ordering::Greater,
        };
        let removed = usize::from(order != Ordering::Greater);
        let added = usize::from(order != Ordering::Less);
        match changes.last_mut() {
            Some(last) if last.old + last.removed == left && last.at + last.added == right => {
                last.removed += removed;
                last.added += added;
            }
            _ => changes.push(Change {
                old: left,
                at: right,
                removed,
                added,
                from,
            }),
        }
        (left, right, from) = (left + removed, right + added, from + added);
    }
    changes
}

/// Joins the ranges with the fewest unchanged rows between them until at most
/// `most` are left (and one more where the row `keep` lies between two: a row
/// that stays is not taken out of the list, or it would lose the focus). The
/// unchanged rows taken in are put in again, from `unchanged`.
fn coalesce<R>(
    changes: Vec<Change>,
    rows: &mut Vec<R>,
    keep: Option<usize>,
    most: usize,
    unchanged: impl Fn(usize) -> R,
) -> Vec<Change> {
    if changes.len() <= most {
        return changes;
    }
    let gap = |pair: &[Change]| pair[1].old - pair[0].old - pair[0].removed;
    let mut gaps: Vec<usize> = changes.windows(2).map(gap).collect();
    // Joining every gap up to this one leaves at most `most` ranges.
    let (_, &mut widest, _) = gaps.select_nth_unstable(changes.len() - most - 1);
    let mut added = std::mem::take(rows).into_iter();
    let mut joined: Vec<Change> = Vec::with_capacity(most + 1);
    for change in changes {
        let from = rows.len();
        match joined.last_mut() {
            Some(last)
                if change.old - last.old - last.removed <= widest
                    && !keep.is_some_and(|keep| {
                        (last.old + last.removed..change.old).contains(&keep)
                    }) =>
            {
                rows.extend((last.old + last.removed..change.old).map(&unchanged));
                last.removed = change.old + change.removed - last.old;
                last.added = change.at + change.added - last.at;
            }
            _ => joined.push(Change { from, ..change }),
        }
        rows.extend(added.by_ref().take(change.added));
    }
    joined
}

/// The one range between the rows that stay at the start and at the end.
fn whole_change(model: &gtk::gio::ListStore, rows: &[EntryObject]) -> Vec<Change> {
    let old_len = model.n_items() as usize;
    let same = |old: usize, new: usize| {
        model
            .item(u32::try_from(old).expect("model index"))
            .as_ref()
            == Some(rows[new].upcast_ref())
    };
    let mut prefix = 0;
    while prefix < old_len.min(rows.len()) && same(prefix, prefix) {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_len.min(rows.len()) - prefix
        && same(old_len - 1 - suffix, rows.len() - 1 - suffix)
    {
        suffix += 1;
    }
    let removed = old_len - prefix - suffix;
    let added = rows.len() - prefix - suffix;
    if removed == 0 && added == 0 {
        return Vec::new();
    }
    vec![Change {
        old: prefix,
        at: prefix,
        removed,
        added,
        from: prefix,
    }]
}

/// Row objects that are not needed any more beyond this number are released a
/// part at a time: releasing those of a very large folder at once holds the
/// window up.
const RELEASED_AT_ONCE: usize = 2000;

/// Releases `rows` while the main loop has nothing else to do.
fn release_later(mut rows: Vec<EntryObject>) {
    if rows.len() <= RELEASED_AT_ONCE {
        return;
    }
    glib::idle_add_local(move || {
        rows.truncate(rows.len().saturating_sub(RELEASED_AT_ONCE));
        if rows.is_empty() {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

/// Drops the cached objects of the entries that are not listed any more.
fn prune(cache: &mut HashMap<EntryKey, EntryObject>, tab: &TabState) {
    let current: HashSet<_> = tab
        .listing
        .entries
        .iter()
        .map(|entry| entry.key())
        .collect();
    let mut released = Vec::new();
    cache.retain(|key, object| {
        let keep = current.contains(key);
        if !keep {
            released.push(object.clone());
        }
        keep
    });
    release_later(released);
}

/// Drops the cached objects of the rows a delta takes out for good.
fn forget_rows(
    cache: &mut HashMap<EntryKey, EntryObject>,
    tab: &TabState,
    model: &gtk::gio::ListStore,
    parent_rows: usize,
    changes: &[Change],
) {
    let removed: usize = changes.iter().map(|change| change.removed).sum();
    if tab.listing.entries.is_empty() {
        release_later(cache.drain().map(|(_, object)| object).collect());
        return;
    }
    // Looking up most of the listing is as much work as keeping what is in it.
    if removed > tab.listing.entries.len() {
        prune(cache, tab);
        return;
    }
    for change in changes {
        for old in change.old..change.old + change.removed {
            let Some(row) = model
                .item(u32::try_from(old + parent_rows).expect("model index"))
                .and_downcast::<EntryObject>()
            else {
                continue;
            };
            let Some(entry) = row.entry() else { continue };
            let key = entry.key();
            // A changed entry has a new object there by now.
            if cache.get(&key) == Some(&row) {
                cache.remove(&key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replaces `changes` in `list` the way the model is spliced.
    fn apply(list: &[u64], changes: &[Change], rows: &[u64]) -> Vec<u64> {
        let mut list = list.to_vec();
        for change in changes {
            list.splice(
                change.at..change.at + change.removed,
                rows[change.from..change.from + change.added]
                    .iter()
                    .copied(),
            );
        }
        list
    }

    /// Whatever was taken out and put in, splicing the changes gives the new
    /// list, only the new entries are made anew and the row to keep stays in
    /// the list.
    #[test]
    fn changes_turn_the_old_rows_into_the_new_ones() {
        // Pseudo-random lists (the same in every run).
        let mut seed = 1_u64;
        let mut random = move |below: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % below
        };
        for _ in 0..2000 {
            let (in_old, in_new, most) = (
                random(5),
                random(5),
                1 + usize::try_from(random(7)).unwrap(),
            );
            let values = random(120);
            let old: Vec<Arc<u64>> = (0..values)
                .filter(|_| random(5) <= in_old)
                .map(Arc::new)
                .collect();
            // An entry of both is the same one.
            let new: Vec<Arc<u64>> = (0..values)
                .filter(|_| random(5) <= in_new)
                .map(|value| {
                    old.iter()
                        .find(|known| ***known == value)
                        .map_or_else(|| Arc::new(value), Arc::clone)
                })
                .collect();
            let changes = diff(&old, &new, Ord::cmp);
            let mut rows: Vec<u64> = changes
                .iter()
                .flat_map(|change| &new[change.at..change.at + change.added])
                .map(|value| **value)
                .collect();
            let removed: usize = changes.iter().map(|change| change.removed).sum();
            let both = new.iter().filter(|value| old.contains(value)).count();
            assert_eq!(old.len() - removed, both);
            let before: Vec<u64> = old.iter().map(|value| **value).collect();
            let after: Vec<u64> = new.iter().map(|value| **value).collect();
            assert_eq!(apply(&before, &changes, &rows), after);

            let keep = old
                .iter()
                .position(|value| new.contains(value) && random(3) == 0);
            let joined = coalesce(changes, &mut rows, keep, most, |at| *old[at]);
            assert!(joined.len() <= most + 1);
            assert_eq!(apply(&before, &joined, &rows), after);
            if let Some(keep) = keep {
                assert!(
                    joined
                        .iter()
                        .all(|change| !(change.old..change.old + change.removed).contains(&keep))
                );
            }
        }
    }
}
