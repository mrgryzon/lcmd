use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::{Location, Msg, Side, TabState};
use libadwaita::prelude::AdwApplicationWindowExt;

use super::typed_path::Activation;
use super::{
    CompletionState, Navigation, clear, fit_places_popup, fit_popup_width, history_row,
    install_completion, install_row_navigation, lock_focus_ring, path_text, populate_places,
    popup_scroller, prepare_popup_focus, return_focus_on_close, watch_mounts_while_open,
};
use crate::i18n::gettext;
use crate::places::bookmarks::{self};
use crate::window::LcmdWindow;

pub(super) fn build_path_controls(header: &gtk::Box) -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    entry.set_tooltip_text(Some(&gettext("Location")));
    header.append(&entry);
    entry
}

/// The line under `header` that says a typed address is waited for.
fn wait_notice(header: &gtk::Box) -> Option<gtk::Label> {
    let panel = header.parent().and_downcast::<gtk::Box>()?;
    let notice = gtk::Label::builder()
        .name("path-wait")
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .margin_start(12)
        .margin_end(12)
        .margin_bottom(4)
        .visible(false)
        .build();
    notice.add_css_class("dim-label");
    notice.add_css_class("caption");
    panel.insert_child_after(&notice, Some(header));
    Some(notice)
}

impl CompletionState {
    /// Shows the panel's location again in a path bar whose edit was left for
    /// something else. The focus still belongs to the bar when its own menu is
    /// open or only the window lost the keyboard; a dialog gives it back, and
    /// an address that is waited for stays named.
    fn abandon_edit(&self, window: &LcmdWindow, side: Side, entry: &gtk::Entry) {
        let left = gtk::prelude::GtkWindowExt::focus(window)
            .is_some_and(|focus| focus != *entry && !focus.is_ancestor(entry));
        if !left || self.waiting.get().is_some() || window.visible_dialog().is_some() {
            return;
        }
        // Not [`Self::set_text`]: an Enter whose answer is on its way counts.
        self.setting_text.set(true);
        entry.set_text(&path_text(&window.location(side)));
        self.setting_text.set(false);
        self.clear_reason(entry);
    }
}

impl Navigation {
    /// Stops waiting for the answer about a typed address and shows the
    /// folder of the panel again; false when nothing was waited for.
    pub fn cancel_wait(&self, window: &LcmdWindow, side: Side) -> bool {
        if !self.completion_state.end_wait(&self.entry) {
            return false;
        }
        self.completion_state
            .set_text(&self.entry, &path_text(&window.location(side)));
        self.completion_state.clear_reason(&self.entry);
        true
    }

    #[allow(clippy::too_many_lines)]
    pub fn new(window: &LcmdWindow, side: Side) -> Self {
        let header = window.panel(side).navigation();
        let history_button = gtk::MenuButton::builder()
            .icon_name("document-open-recent-symbolic")
            .tooltip_text(gettext("History"))
            .build();
        let history_popover = gtk::Popover::new();
        let history = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let history_scroll = popup_scroller(400);
        history_scroll.set_child(Some(&history));
        history_popover.set_child(Some(&history_scroll));
        prepare_popup_focus(&history_popover);
        history_button.set_popover(Some(&history_popover));
        header.append(&history_button);

        let places_button = gtk::MenuButton::builder()
            .icon_name("folder-symbolic")
            .tooltip_text(gettext("Places"))
            .build();
        let places = gtk::Popover::new();
        let places_scroll = popup_scroller(500);
        let places_list = gtk::ListBox::new();
        places_list.set_selection_mode(gtk::SelectionMode::Single);
        places_list.add_css_class("places-list");
        places_list.update_property(&[gtk::accessible::Property::Label(&gettext("Places"))]);
        install_row_navigation(&places_list);
        places_scroll.set_child(Some(&places_list));
        places.set_child(Some(&places_scroll));
        crate::window::removal::toasts_in_popover(window, &places);
        lock_focus_ring(&places);
        places_button.set_popover(Some(&places));
        header.append(&places_button);

        // Before the path entry, which stays the last child of the header.
        let weak = window.downgrade();
        let elevated_badge = crate::elevate::badge(move || {
            if let Some(window) = weak.upgrade() {
                crate::elevate::leave(&window, side);
            }
        });
        header.append(&elevated_badge);
        let entry = build_path_controls(header);
        // Size the popup before it is presented: resizing it from its own
        // `show` handler makes GTK drop the freshly mapped popup again.
        let entry_copy = entry.downgrade();
        history_button.set_create_popup_func(move |_| {
            if let Some(entry) = entry_copy.upgrade() {
                fit_popup_width(&history_scroll, &entry);
            }
        });
        let entry_copy = entry.downgrade();
        places_button.set_create_popup_func(move |_| {
            if let Some(entry) = entry_copy.upgrade() {
                fit_places_popup(&places_scroll, &entry);
            }
        });

        let completion_state = Rc::new(CompletionState::default());
        *completion_state.notice.borrow_mut() = wait_notice(header);
        let (completion, choices, refresh) =
            install_completion(&entry, window, side, &completion_state);
        let weak = window.downgrade();
        let completion_copy = completion.downgrade();
        let choices_copy = choices.downgrade();
        let state = Rc::clone(&completion_state);
        entry.connect_activate(move |entry| {
            let Some(window) = weak.upgrade() else { return };
            let selected = choices_copy
                .upgrade()
                .filter(|_| completion_copy.upgrade().is_some_and(|p| p.is_visible()))
                .and_then(|list| list.selected_row())
                .and_then(|row| row.child())
                .and_downcast::<gtk::Label>()
                .map(|label| label.text().to_string());
            let current = window.location(side);
            if selected.is_none()
                && crate::window::location_title::title(&current)
                    .is_some_and(|title| title == entry.text())
            {
                // The title of a virtual location is not a path: nothing to go to.
                state.clear_reason(entry);
                window.panel(side).view().grab_focus();
                return;
            }
            let text = selected.unwrap_or_else(|| entry.text().to_string());
            if let Some(completion) = completion_copy.upgrade() {
                completion.popdown();
            }
            // Also drops a completion or a remote lookup still running.
            state.generation.set(state.generation.get().wrapping_add(1));
            Activation {
                window,
                side,
                entry: entry.clone(),
                state: Rc::clone(&state),
                current,
            }
            .open(&text);
        });
        let keys = gtk::EventControllerKey::new();
        let weak = window.downgrade();
        let entry_copy = entry.downgrade();
        let entry_weak = entry.downgrade();
        let completion_copy = completion.downgrade();
        let choices_copy = choices.downgrade();
        let state = Rc::clone(&completion_state);
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape {
                if let Some(completion) = completion_copy.upgrade() {
                    // The first Esc only closes the list; the next one cancels
                    // editing (documented in docs/UI.md, "Path bar completion").
                    if completion.is_visible() {
                        completion.popdown();
                        return glib::Propagation::Stop;
                    }
                }
                if let Some(window) = weak.upgrade() {
                    if let Some(entry) = entry_copy.upgrade() {
                        state.end_wait(&entry);
                        state.set_text(&entry, &path_text(&window.location(side)));
                        state.clear_reason(&entry);
                    }
                    window.panel(side).view().grab_focus();
                }
                glib::Propagation::Stop
            } else if (key == gtk::gdk::Key::Down || key == gtk::gdk::Key::Up)
                && completion_copy.upgrade().is_some_and(|p| p.is_visible())
            {
                if let Some(list) = choices_copy.upgrade() {
                    let current = list.selected_row().map_or(-1, |row| row.index());
                    let next = if key == gtk::gdk::Key::Down {
                        current + 1
                    } else if current < 0 {
                        let mut count = 0;
                        while list.row_at_index(count).is_some() {
                            count += 1;
                        }
                        count - 1
                    } else {
                        (current - 1).max(0)
                    };
                    if let Some(row) = list.row_at_index(next) {
                        list.select_row(Some(&row));
                        if let (Some(popover), Some(bounds)) =
                            (completion_copy.upgrade(), row.compute_bounds(&list))
                            && let Some(scroll) =
                                popover.child().and_downcast::<gtk::ScrolledWindow>()
                        {
                            let adjustment = scroll.vadjustment();
                            let top = f64::from(bounds.y());
                            let bottom = top + f64::from(bounds.height());
                            if top < adjustment.value() {
                                adjustment.set_value(top);
                            } else if bottom > adjustment.value() + adjustment.page_size() {
                                adjustment.set_value(bottom - adjustment.page_size());
                            }
                        }
                    }
                }
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        entry.add_controller(keys);
        // Ctrl+Space, Alt+Down, Tab and Left run before the entry's own handling: the
        // text widget would otherwise use them (caret, focus change).
        let early = gtk::EventControllerKey::new();
        early.set_propagation_phase(gtk::PropagationPhase::Capture);
        let completion_copy = completion.downgrade();
        let choices_copy = choices.downgrade();
        early.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(entry) = entry_weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let plain = !modifiers.intersects(
                gtk::gdk::ModifierType::CONTROL_MASK
                    | gtk::gdk::ModifierType::ALT_MASK
                    | gtk::gdk::ModifierType::SHIFT_MASK
                    | gtk::gdk::ModifierType::SUPER_MASK,
            );
            // Ctrl+Space, and Alt+Down for an input method that takes
            // Ctrl+Space as its on/off switch (Fcitx 5 does by default).
            let on_demand = (key == gtk::gdk::Key::space
                && modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
                && !modifiers.intersects(
                    gtk::gdk::ModifierType::ALT_MASK | gtk::gdk::ModifierType::SHIFT_MASK,
                ))
                || (key == gtk::gdk::Key::Down
                    && modifiers.contains(gtk::gdk::ModifierType::ALT_MASK)
                    && !modifiers.intersects(
                        gtk::gdk::ModifierType::CONTROL_MASK
                            | gtk::gdk::ModifierType::SHIFT_MASK
                            | gtk::gdk::ModifierType::SUPER_MASK,
                    ));
            if on_demand {
                refresh(&entry);
                return glib::Propagation::Stop;
            }
            if plain
                && (key == gtk::gdk::Key::Tab || key == gtk::gdk::Key::Left)
                && completion_copy.upgrade().is_some_and(|p| p.is_visible())
                && let Some(text) = choices_copy
                    .upgrade()
                    .and_then(|list| list.selected_row())
                    .and_then(|row| row.child())
                    .and_downcast::<gtk::Label>()
                    .map(|label| label.text().to_string())
            {
                // Fill the highlighted folder in and keep typing inside it;
                // changing the text refreshes the list for the new prefix.
                let text = if text.ends_with(['/', '\\']) {
                    text
                } else {
                    format!("{text}{}", std::path::MAIN_SEPARATOR)
                };
                entry.set_text(&text);
                entry.set_position(-1);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        entry.add_controller(early);
        let focus = gtk::EventControllerFocus::new();
        let completion_copy = completion.downgrade();
        let weak = window.downgrade();
        let entry_copy = entry.downgrade();
        let state = Rc::clone(&completion_state);
        focus.connect_leave(move |_| {
            if let Some(completion) = completion_copy.upgrade() {
                completion.popdown();
            }
            // Once the focus has arrived where it goes.
            let weak = weak.clone();
            let entry_copy = entry_copy.clone();
            let state = Rc::clone(&state);
            glib::idle_add_local_once(move || {
                if let (Some(window), Some(entry)) = (weak.upgrade(), entry_copy.upgrade()) {
                    state.abandon_edit(&window, side, &entry);
                }
            });
        });
        entry.add_controller(focus);
        let click = gtk::GestureClick::new();
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = window.downgrade();
        let entry_copy = entry.downgrade();
        click.connect_pressed(move |_, _, _, _| {
            if let (Some(window), Some(entry)) = (weak.upgrade(), entry_copy.upgrade()) {
                if window.active() != side {
                    window.dispatch(Msg::SwitchActiveTo(side));
                }
                if entry.text() == window.location(side).to_string() {
                    let text = entry.text().to_string();
                    glib::idle_add_local_once(move || {
                        if entry.text() == text {
                            entry.select_region(0, -1);
                        }
                    });
                }
            }
        });
        entry.add_controller(click);

        let weak = window.downgrade();
        let list = places_list.clone();
        // The first Places popup finds the drives already read.
        #[cfg(windows)]
        crate::places::volume_cache::warm();
        let pending_focus = Rc::new(Cell::new(None));
        let pending = Rc::clone(&pending_focus);
        places.connect_show(move |popover| {
            if let Some(window) = weak.upgrade() {
                // A fresh opening starts over: no row remembered from the last
                // one (the list keeps its focus child while closed).
                list.remove_all();
                populate_places(&window, side, &list, popover, pending.take());
                watch_mounts_while_open(&window, side, &list, popover);
            }
        });
        let places_ctx = bookmarks::Ctx::new(window, side, &places_list, &places);
        places_ctx.follow_undo();
        // Hand focus back to the panel the menu was opened for when it closes.
        return_focus_on_close(&places, &places_button, window, side);
        return_focus_on_close(&history_popover, &history_button, window, side);
        Self {
            entry,
            completion,
            completion_state,
            displayed: RefCell::new(None),
            history,
            history_popover,
            places_button,
            places,
            places_ctx,
            pending_focus,
            elevated_badge,
        }
    }

    pub(super) fn resolve_location(text: &str, current: &Location) -> Option<Location> {
        if text.is_empty() {
            return None;
        }
        // A place of a plugin, by its URI or as it is shown (`name:/folder`).
        if let Some(location) = crate::plugins::places::parse(text) {
            return Some(location);
        }
        let drive_path = cfg!(windows) && lcmd_core::platform::winpath::starts_with_drive(text);
        let trash = Location::Remote {
            uri: text.to_owned(),
        };
        if text.starts_with("trash://") && lcmd_core::trash::is_trash(&trash) {
            return Some(trash);
        }
        if text.contains("://") && !drive_path {
            // The real address of a location with a key file goes through
            // its alias (which the address bar never shows).
            if let Some(uri) = crate::network::ssh_alias::aliased(text) {
                return Some(Location::Remote { uri });
            }
            return (crate::network::valid_location_uri(text)
                || crate::network::cloud::valid_uri(text)
                || (lcmd_core::elevate::is_admin_uri(text)
                    && lcmd_gio::admin::local_path(text).is_some()))
            .then(|| Location::Remote {
                uri: text.to_owned(),
            });
        }
        if crate::plugins::places::is_place(current)
            && !Path::new(text).has_root()
            && !text.starts_with('~')
            && !text.contains("://")
        {
            return crate::plugins::places::relative(current, text);
        }
        if let Location::Remote { uri } = current
            && crate::network::cloud::valid_uri(uri)
            && !Path::new(text).has_root()
            && !text.starts_with('~')
        {
            return crate::network::cloud::resolve_relative(uri, text)
                .map(|uri| Location::Remote { uri });
        }
        if let Location::Remote { uri } = current
            && !Path::new(text).has_root()
            && !text.starts_with('~')
        {
            let target = lcmd_gio::file_for_uri(uri).resolve_relative_path(text);
            let uri = target.uri().to_string();
            return crate::network::valid_location_uri(&uri).then_some(Location::Remote { uri });
        }
        if let Location::Archive { container, inner } = current {
            let container_text = container.to_string();
            let absolute_inner = text.strip_prefix(&format!("{container_text}!"));
            let relative = absolute_inner.unwrap_or(text);
            if absolute_inner.is_some() || !Path::new(text).has_root() && !text.starts_with('~') {
                let mut path = if absolute_inner.is_some() {
                    PathBuf::new()
                } else {
                    inner.0.clone()
                };
                for component in Path::new(relative).components() {
                    match component {
                        std::path::Component::Normal(name) => path.push(name),
                        std::path::Component::CurDir | std::path::Component::RootDir => {}
                        std::path::Component::ParentDir if path.pop() => {}
                        _ => return None,
                    }
                }
                return Some(Location::Archive {
                    container: container.clone(),
                    inner: lcmd_core::location::ArchivePath(path),
                });
            }
        }
        Some(Location::local(resolve_path(text, current)))
    }

    pub fn edit(&self, location: &Location) {
        self.completion_state.clear_reason(&self.entry);
        self.completion.popdown();
        self.completion_state
            .set_text(&self.entry, &path_text(location));
        self.entry.grab_focus();
        self.entry.select_region(0, -1);
    }

    pub fn show_places(&self) {
        self.places_button.popup();
    }

    #[cfg(test)]
    pub(crate) fn history_popover(&self) -> gtk::Popover {
        self.history_popover.clone()
    }

    #[cfg(test)]
    pub(crate) fn rebuild_places(&self, window: &LcmdWindow, side: Side) {
        if let Some(list) = self
            .places
            .child()
            .and_downcast::<libadwaita::ToastOverlay>()
            .and_then(|toasts| toasts.child())
            .and_downcast::<gtk::ScrolledWindow>()
            .and_then(|scroll| scroll.child())
            .and_then(|child| child.first_child())
            .and_downcast::<gtk::ListBox>()
        {
            populate_places(window, side, &list, &self.places, None);
        }
    }

    pub(crate) fn places_button(&self) -> gtk::MenuButton {
        self.places_button.clone()
    }

    pub fn places_popover(&self) -> gtk::Popover {
        self.places.clone()
    }

    /// Bookmarks this panel's folder and lets the user label it in the
    /// Places menu (opening it if needed).
    pub fn add_bookmark(&self, window: &LcmdWindow, side: Side) {
        let Some(focus) = bookmarks::add_current(window, side) else {
            return;
        };
        if self.places.is_visible() {
            self.places_ctx.refresh(focus);
        } else {
            self.pending_focus.set(Some(focus));
            self.places_button.popup();
        }
    }

    #[cfg(test)]
    pub(crate) fn elevated_badge_shown(&self) -> bool {
        self.elevated_badge.is_visible()
    }

    #[cfg(test)]
    pub(crate) fn elevated_badge_button(&self) -> gtk::Button {
        self.elevated_badge.clone()
    }

    pub fn path_entry(&self) -> gtk::Entry {
        self.entry.clone()
    }

    #[allow(clippy::too_many_lines)]
    pub fn update(&self, window: &LcmdWindow, side: Side, tab: &TabState) {
        let displayed = (tab.id, tab.location.clone());
        if self.displayed.borrow().as_ref() != Some(&displayed) {
            self.completion.popdown();
            self.completion_state
                .set_text(&self.entry, &path_text(&tab.location));
            self.completion_state.clear_reason(&self.entry);
            *self.displayed.borrow_mut() = Some(displayed);
        }
        crate::elevate::update_badge(&self.elevated_badge, &tab.location);
        clear(&self.history);
        for (backwards, entries) in [
            (
                true,
                tab.history
                    .back_entries()
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>(),
            ),
            (
                false,
                tab.history
                    .forward_entries()
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>(),
            ),
        ] {
            for (index, location) in entries.into_iter().enumerate() {
                let button = history_row(
                    backwards,
                    &crate::network::ssh_alias::shown_location(&location),
                );
                let weak = window.downgrade();
                let popover = self.history_popover.downgrade();
                button.connect_clicked(move |_| {
                    if let Some(popover) = popover.upgrade() {
                        popover.popdown();
                    }
                    if let Some(window) = weak.upgrade() {
                        window.dispatch(Msg::SwitchActiveTo(side));
                        window.dispatch(Msg::HistoryJump {
                            backwards,
                            steps: index + 1,
                        });
                    }
                });
                self.history.append(&button);
            }
        }
        if self.history.first_child().is_none() {
            let empty = gtk::Label::new(Some(&gettext("No history")));
            empty.add_css_class("dim-label");
            empty.set_margin_top(6);
            empty.set_margin_bottom(6);
            self.history.append(&empty);
        }
    }
}

pub(super) fn resolve_path(text: &str, current: &Location) -> PathBuf {
    // `C:\x`, `c:/x`, `\\?\C:\x` and `//server/share` are all plain Windows paths.
    let typed = lcmd_core::platform::winpath::typed_path(text);
    let text = typed.as_ref();
    let path = if text == "~" {
        glib::home_dir()
    } else if let Some(rest) = text
        .strip_prefix("~/")
        .or_else(|| text.strip_prefix("~\\").filter(|_| cfg!(windows)))
    {
        glib::home_dir().join(rest)
    } else {
        PathBuf::from(text)
    };
    if path.is_absolute() {
        path
    } else if let Location::Local(current) = current {
        current.join(path)
    } else {
        path
    }
}
