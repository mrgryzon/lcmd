//! Routing of the panel keys: one window-level decision for the keys that
//! drive a panel, so they follow the **active panel** (core state) instead of
//! wherever GTK happens to have put the keyboard focus.
//!
//! GTK moves the focus on its own when the focused widget disappears (a
//! button that hides itself, a tab page that is replaced): it falls back to an
//! ancestor that can take it, such as the `GtkPaned` between the panels (whose
//! handle then moves with Left and Right) or the scrolled window of a tab that
//! is not laid out yet (from where Left and Right walk the focus into the
//! other panel). Window shortcuts (Up, Down, Enter, Space…) already act on the
//! active panel, so the arrow keys and the active panel could disagree.
//!
//! The design:
//!
//! - [`install`] adds one capture-phase key controller to the window. It runs
//!   before the window's shortcut controller (GTK runs a widget's controllers
//!   last added first; `LcmdWindow::replace_shortcut_controller` adds this one
//!   again after every new shortcut controller) and before any widget below.
//! - A small, explicit list of places keeps its own keys ([`keys_stay_with`]):
//!   in-window dialogs, the open main menu, inline tool pages, the terminal and
//!   the full-window shell, the Quick View, text fields and text views, and
//!   open popovers and menus. Everything else belongs to the active panel.
//! - For the active panel the router handles: Left and Right (parent, enter a
//!   folder or archive, neighbours in the Brief and Thumbnails grid, also with
//!   Shift which marks), the keys of the pages shown instead of the list (error,
//!   diagnosis, loading: Left goes back, Right does nothing (Escape cancels a
//!   running read, loading page or not), Enter and Space
//!   press the focused page button, Up and Down move between the buttons,
//!   mnemonic letters) and Up, Down and Enter in the Quick filter. Other keys
//!   go on to the shortcuts, and so do Left and Right when the user bound a
//!   shortcut to them (`LcmdWindow::shortcut_matches`). Ctrl with a movement
//!   key that no shortcut has is swallowed in the list: GTK would move the
//!   focus frame away from the cursor row.
//! - After acting, and whenever GTK parks the focus on a stray container (a
//!   `GtkPaned` of the window, the scrolled window of a panel list) because the
//!   focused widget went away, the focus goes back to the active panel's list
//!   ([`install`]'s focus guard), so the focus ring is where the keys act.
use std::sync::Arc;

use glib::subclass::prelude::ObjectSubclassIsExt;
use gtk::prelude::*;
use lcmd_core::{Entry, Location, Msg, Side};

use super::PanelView;
use crate::window::LcmdWindow;

/// Right on an entry not listed as a folder, once it has been looked at;
/// `is_dir` is the answer of [`LcmdWindow::look_for_folder`].
fn right_on_file(window: &LcmdWindow, entry: &Arc<Entry>, is_dir: Option<bool>) {
    let under_cursor = window
        .panel(window.active())
        .selected_entry()
        .is_some_and(|selected| selected.key() == entry.key());
    // Without an answer the file is not read: nothing to browse.
    if is_dir == Some(true) {
        enter_folder(window, entry, true);
    } else if !under_cursor || is_dir.is_none() {
    } else if window.opens_as_archive(entry) {
        // Right browses archives and disk images like folders, whatever
        // "Open archives and disk images with Enter" says.
        window.enter_archive();
    } else if window.config_snapshot().archives.enabled && crate::window::needs_remote_probe(entry)
    {
        // A remote `.img` and the like: read it to see whether it is one.
        window.probe_remote_archive(entry.clone(), false);
    }
}

/// Enter restricted to folders: the view's own activation (a usage view opens the
/// folder's usage, the Others row the next page), otherwise the folder itself.
fn enter_folder(window: &LcmdWindow, entry: &Entry, is_folder: bool) {
    if crate::tools::usage_view::activate(window, entry) {
        return;
    }
    if is_folder && window.has_to_be_restored(entry) {
        return;
    }
    if is_folder {
        window.dispatch(Msg::Navigate(entry.location.clone()));
    }
}

/// Modifiers that make a key something other than a panel key (Shift is
/// checked separately).
fn command_modifiers() -> gtk::gdk::ModifierType {
    gtk::gdk::ModifierType::CONTROL_MASK
        | gtk::gdk::ModifierType::ALT_MASK
        | gtk::gdk::ModifierType::SUPER_MASK
        | gtk::gdk::ModifierType::META_MASK
        | gtk::gdk::ModifierType::HYPER_MASK
}

/// Whether `widget` keeps the keys itself: a text field (an `EditableLabel`
/// only while it edits), a text view, an open popover or a menu button whose
/// menu is open.
fn owns_keys(widget: &gtk::Widget) -> bool {
    widget
        .downcast_ref::<gtk::Editable>()
        .is_some_and(|editable| {
            editable
                .downcast_ref::<gtk::EditableLabel>()
                .is_none_or(gtk::EditableLabel::is_editing)
        })
        || widget.is::<gtk::TextView>()
        || widget.is::<gtk::Popover>()
        || widget
            .downcast_ref::<gtk::MenuButton>()
            .and_then(gtk::MenuButton::popover)
            .is_some_and(|popover| popover.is_visible())
}

/// Whether the keys stay with what has the focus instead of going to the
/// active panel: the explicit list of the module documentation.
fn keys_stay_with(window: &LcmdWindow, focus: Option<&gtk::Widget>) -> bool {
    if window.dialog_is_open()
        || window.main_menu_has_focus()
        || crate::window::inline_host::any_active(window)
        || window.terminal_has_focus()
        || window.shell_fullscreen()
        || crate::viewer::viewer_integration::quick_view_has_focus(window)
    {
        return true;
    }
    let mut ancestor = focus.cloned();
    while let Some(widget) = ancestor {
        if owns_keys(&widget) {
            return true;
        }
        ancestor = widget.parent();
    }
    false
}

/// Gives the keyboard focus to the list of the active panel unless it has it
/// already; `cursor_row`: on its cursor row (a plain grab focuses the row the
/// list last had the focus on).
fn focus_panel_list(window: &LcmdWindow, cursor_row: bool) {
    let panel = window.panel(window.active());
    let list: gtk::Widget = if panel.is_brief() {
        panel.grid().upcast()
    } else {
        panel.view().upcast()
    };
    if list.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN) {
        return;
    }
    window.focus_active_panel();
    if cursor_row {
        panel.focus_cursor_row();
    }
}

/// Up, Down and Enter while typing in the Quick filter of the panel on `side`;
/// every other key stays with the text field.
fn quick_filter_key(
    window: &LcmdWindow,
    side: Side,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> glib::Propagation {
    use gtk::gdk::Key;
    if !matches!(key, Key::Up | Key::Down | Key::Return | Key::KP_Enter)
        || modifiers.intersects(command_modifiers() | gtk::gdk::ModifierType::SHIFT_MASK)
    {
        return glib::Propagation::Proceed;
    }
    window.dispatch(Msg::SwitchActiveTo(side));
    let panel = window.panel(side);
    if key == Key::Up || key == Key::Down {
        window.move_selection_in_quick_filter(if key == Key::Up { -1 } else { 1 });
    } else if let Some(entry) = panel.selected_entry() {
        // Enter on a file keeps the filter; only folders are entered.
        if entry.is_dir_like() || crate::tools::usage_view::is_others_entry(&entry) {
            window.close_quick_filter();
            enter_folder(window, &entry, entry.is_dir_like());
        } else {
            window.look_for_folder(entry, |window, entry, is_dir| {
                if is_dir == Some(true) {
                    window.close_quick_filter();
                    enter_folder(window, entry, true);
                }
            });
        }
    }
    glib::Propagation::Stop
}

/// The button of the page the panel shows instead of its list (error,
/// diagnosis) that has the focus, if any.
fn focused_page_button(panel: &PanelView, focus: Option<&gtk::Widget>) -> Option<gtk::Button> {
    let page = panel.active_content().imp().content_stack.visible_child()?;
    let focus = focus?;
    let button = focus
        .downcast_ref::<gtk::Button>()
        .cloned()
        .or_else(|| focus.ancestor(gtk::Button::static_type()).and_downcast())?;
    button.is_ancestor(&page).then_some(button)
}

/// Keys on the pages shown instead of the list (error, diagnosis, loading).
/// Left goes back (the parent, the cursor on the entry that failed; Escape on
/// the loading page too, which cancels the read), Right does
/// nothing (neither lets GTK move the focus to the other panel), Enter and
/// Space press the focused button, like any GTK button (the window shortcuts
/// would otherwise take them for the missing list). Up, Down and the mnemonic
/// letters are [`PanelView::error_page_key`].
fn status_page_key(
    window: &LcmdWindow,
    panel: &PanelView,
    focus: Option<&gtk::Widget>,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> glib::Propagation {
    use gtk::gdk::Key;
    let plain = !modifiers.intersects(command_modifiers() | gtk::gdk::ModifierType::SHIFT_MASK);
    match key {
        Key::Left | Key::KP_Left if plain => {
            crate::tools::usage_view::go_parent(window);
            focus_panel_list(window, false);
            glib::Propagation::Stop
        }
        Key::Right | Key::KP_Right if plain => glib::Propagation::Stop,
        Key::Return | Key::KP_Enter | Key::ISO_Enter | Key::space | Key::KP_Space if plain => {
            match focused_page_button(panel, focus) {
                Some(button) => {
                    button.activate();
                    glib::Propagation::Stop
                }
                None => glib::Propagation::Proceed,
            }
        }
        _ => glib::Propagation::Proceed,
    }
}

/// Left and Right in the list of the active panel (plain, or with Shift in the
/// Brief and Thumbnails grid, which marks).
fn horizontal_key(
    window: &LcmdWindow,
    panel: &PanelView,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> glib::Propagation {
    use gtk::gdk::Key;
    use lcmd_core::grid_nav::GridMove;
    let left = match key {
        Key::Left | Key::KP_Left => true,
        Key::Right | Key::KP_Right => false,
        _ => return glib::Propagation::Proceed,
    };
    let shift = modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK);
    if modifiers.intersects(command_modifiers()) {
        return glib::Propagation::Proceed;
    }
    if panel.is_brief() {
        // The visual neighbour in the same row; nothing at the row's ends.
        window.move_in_grid(
            if left {
                GridMove::Left
            } else {
                GridMove::Right
            },
            shift,
        );
        focus_panel_list(window, true);
        return glib::Propagation::Stop;
    }
    if shift {
        return glib::Propagation::Proceed;
    }
    if left {
        crate::tools::usage_view::go_parent(window);
    } else if let Some(entry) = panel.selected_entry() {
        if entry.is_dir_like() || matches!(entry.location, Location::Virtual { .. }) {
            enter_folder(window, &entry, entry.is_dir_like());
        } else {
            window.look_for_folder(entry, |window, entry, is_dir| {
                right_on_file(window, entry, is_dir);
            });
        }
    } else if panel.selection().selected_item().is_some() {
        // The ".." row: Right is the same as Left.
        crate::tools::usage_view::go_parent(window);
    }
    focus_panel_list(window, false);
    glib::Propagation::Stop
}

/// Whether GTK's lists and grids would move their focus row alone on this key,
/// away from the cursor row that the commands act on: `GtkListBase` binds the
/// movement keys with Ctrl (and Ctrl+Shift) to that.
fn moves_the_focus_alone(key: gtk::gdk::Key, modifiers: gtk::gdk::ModifierType) -> bool {
    use gtk::gdk::{Key, ModifierType};
    modifiers & command_modifiers() == ModifierType::CONTROL_MASK
        && matches!(
            key,
            Key::Up
                | Key::KP_Up
                | Key::Down
                | Key::KP_Down
                | Key::Left
                | Key::KP_Left
                | Key::Right
                | Key::KP_Right
                | Key::Home
                | Key::KP_Home
                | Key::End
                | Key::KP_End
                | Key::Page_Up
                | Key::KP_Page_Up
                | Key::Page_Down
                | Key::KP_Page_Down
        )
}

/// Whether `focus` is a list or grid of the panel, or a row or cell of one.
fn in_a_panel_list(panel: &PanelView, focus: &gtk::Widget) -> bool {
    focus.is_ancestor(panel)
        && std::iter::successors(Some(focus.clone()), gtk::Widget::parent).any(|widget| {
            widget.is::<gtk::ColumnView>()
                || widget.is::<gtk::GridView>()
                || widget.is::<gtk::ListView>()
        })
}

/// The routing decision for one key press (see the module documentation).
fn route(
    window: &LcmdWindow,
    event: Option<&gtk::gdk::Event>,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> glib::Propagation {
    let focus = gtk::prelude::GtkWindowExt::focus(window);
    if window.dialog_is_open()
        || window.main_menu_has_focus()
        || crate::window::inline_host::any_active(window)
    {
        return glib::Propagation::Proceed;
    }
    // Alt+letter presses a page button whatever has the focus (GTK mnemonics
    // would also reach the other panel); the other page keys need the focus
    // on a page button.
    let alt = modifiers == gtk::gdk::ModifierType::ALT_MASK;
    if (alt || modifiers.is_empty()) && window.panel(window.active()).error_page_key(key, alt) {
        return glib::Propagation::Stop;
    }
    if let Some(focus) = &focus
        && let Some(side) = [Side::Left, Side::Right].into_iter().find(|side| {
            let entry = window.panel(*side).quick_filter_entry();
            *focus == entry || focus.is_ancestor(&entry)
        })
    {
        return quick_filter_key(window, side, key, modifiers);
    }
    if keys_stay_with(window, focus.as_ref()) {
        return glib::Propagation::Proceed;
    }
    // A shortcut the user bound to Left or Right wins (the window's shortcut
    // controller runs after the router); Enter and Space on a page button do
    // not, they are the button's.
    let arrow = matches!(
        key,
        gtk::gdk::Key::Left
            | gtk::gdk::Key::KP_Left
            | gtk::gdk::Key::Right
            | gtk::gdk::Key::KP_Right
    );
    if arrow && event.is_some_and(|event| window.shortcut_matches(event)) {
        return glib::Propagation::Proceed;
    }
    // Escape stops waiting for a typed address, and cancels a read that takes
    // long, back to what was shown before;
    // otherwise it keeps its other meanings.
    if key == gtk::gdk::Key::Escape
        && modifiers.is_empty()
        && (window.cancel_path_wait() || window.cancel_loading())
    {
        return glib::Propagation::Stop;
    }
    // A shortcut of the user wins here too.
    if moves_the_focus_alone(key, modifiers)
        && focus
            .as_ref()
            .is_some_and(|focus| in_a_panel_list(window.panel(window.active()), focus))
        && !event.is_some_and(|event| window.shortcut_matches(event))
    {
        return glib::Propagation::Stop;
    }
    let panel = window.panel(window.active());
    if panel.shows_status_page() {
        return status_page_key(window, panel, focus.as_ref(), key, modifiers);
    }
    horizontal_key(window, panel, key, modifiers)
}

/// Whether the focus rests on a container GTK fell back to after the focused
/// widget went away: a `GtkPaned` of the window or the scrolled window around
/// a panel's list (or around a page shown instead of it).
fn stray_focus(window: &LcmdWindow, focus: &gtk::Widget) -> bool {
    focus.is::<gtk::Paned>()
        || (focus.is::<gtk::ScrolledWindow>()
            && [Side::Left, Side::Right]
                .into_iter()
                .any(|side| focus.is_ancestor(window.panel(side))))
}

/// Installs the router and the focus guard on `window`; returns the router's
/// controller, which the window adds again after each new shortcut controller.
pub(crate) fn install(window: &LcmdWindow) -> gtk::EventControllerKey {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = window.downgrade();
    keys.connect_key_pressed(move |controller, key, _, modifiers| {
        weak.upgrade().map_or(glib::Propagation::Proceed, |window| {
            route(&window, controller.current_event().as_ref(), key, modifiers)
        })
    });
    window.add_controller(keys.clone());
    // The focus guard. GTK moves the focus during its own focus change or
    // layout; the panel takes it back once that is over.
    gtk::prelude::GtkWindowExt::connect_focus_widget_notify(window, |window| {
        if !gtk::prelude::GtkWindowExt::focus(window)
            .is_some_and(|focus| stray_focus(window, &focus))
        {
            return;
        }
        let weak = window.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(window) = weak.upgrade()
                && gtk::prelude::GtkWindowExt::focus(&window)
                    .is_some_and(|focus| stray_focus(&window, &focus))
                && !keys_stay_with(&window, None)
            {
                focus_panel_list(&window, true);
            }
        });
    });
    keys
}
