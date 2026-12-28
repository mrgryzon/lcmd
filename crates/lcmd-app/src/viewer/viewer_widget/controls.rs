use std::rc::Rc;

use gtk::prelude::*;

use super::formatted::mode_file;
use super::preview;
use super::{
    Inner, Position, Presentation, ViewerMode, go_to_offset, hex_scroll_rows, hex_set_top,
    perform_search, pick_mode, request_lines, request_lines_before, set_mode, toggle_image_fit,
};
use crate::i18n::gettext;

pub(super) fn connect_mode_button(button: &gtk::ToggleButton, inner: &Rc<Inner>, mode: ViewerMode) {
    let inner = Rc::downgrade(inner);
    button.connect_clicked(move |_| {
        if let Some(inner) = inner.upgrade() {
            pick_mode(&inner, mode);
        }
    });
}

pub(super) fn connect_search_button(button: &gtk::Button, inner: &Rc<Inner>, backwards: bool) {
    let inner = Rc::downgrade(inner);
    button.connect_clicked(move |_| {
        if let Some(inner) = inner.upgrade() {
            perform_search(&inner, backwards);
        }
    });
}

/// Shift+Enter in the search entry finds the previous match (Enter, the
/// entry's own activation, the next one).
pub(super) fn connect_search_backwards(inner: &Rc<Inner>) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(inner);
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        use gtk::gdk::Key;
        let enter = matches!(key, Key::Return | Key::KP_Enter | Key::ISO_Enter);
        if enter
            && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
            && !ctrl_alt_super(modifiers)
            && let Some(inner) = weak.upgrade()
        {
            perform_search(&inner, true);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    inner.search.add_controller(keys);
}

pub(super) fn connect_go_to(button: &gtk::Button, inner: &Rc<Inner>) {
    let inner = Rc::downgrade(inner);
    button.connect_clicked(move |_| {
        if let Some(inner) = inner.upgrade() {
            go_to_entry_offset(&inner);
        }
    });
}

pub(super) fn go_to_entry_offset(inner: &Rc<Inner>) {
    let text = inner.offset.text();
    let text = text.trim();
    let parsed = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .map_or_else(|| text.parse::<u64>(), |hex| u64::from_str_radix(hex, 16));
    match parsed {
        Ok(offset) => {
            inner.last_match.replace(None);
            // An offset is a position in the file's bytes: show them as text.
            preview::to_text(inner);
            if matches!(
                inner.mode.get(),
                ViewerMode::Formatted | ViewerMode::Plugin(_)
            ) {
                set_mode(inner, ViewerMode::Text);
            }
            go_to_offset(inner, offset);
            inner.position.set(Position::Held);
            super::speech::jumped(inner);
            if let Some(popover) = inner.options.popover() {
                popover.popdown();
            }
            focus_content(inner);
        }
        Err(_) => inner
            .status
            .set_text(&gettext("Enter a valid decimal or 0x hexadecimal offset")),
    }
}

/// The user scrolls the text: the next further page replaces a held position.
fn user_scrolled(inner: &Inner) {
    if inner.position.get() == Position::Held {
        inner.position.set(Position::Scrolled);
    }
}

fn release_after_scroll(inner: &Inner) {
    if inner.position.get() == Position::Scrolled {
        inner.position.set(Position::Released);
    }
}

/// Loads more text lines when the view nears either end of the loaded window.
pub(super) fn maybe_load_more_text(inner: &Rc<Inner>) {
    if !super::plugin::shows_text(inner) || inner.busy.get() || inner.requested_line.get().is_some()
    {
        return;
    }
    let adjustment = inner.text_view.vadjustment();
    if adjustment.value() + adjustment.page_size() >= adjustment.upper() - 150.0 {
        // At the end of the file there is no further page.
        if mode_file(inner).is_some_and(|file| inner.next_line.get() < file.progress().line_count) {
            release_after_scroll(inner);
        }
        request_lines(inner, inner.next_line.get(), false);
    } else if adjustment.value() < 150.0 && inner.first_line.get() > 0 {
        release_after_scroll(inner);
        request_lines_before(inner);
    }
}

pub(super) fn connect_scrolling(inner: &Rc<Inner>, hex_page: &gtk::Box) {
    let weak = Rc::downgrade(inner);
    inner
        .text_view
        .vadjustment()
        .connect_value_changed(move |_| {
            if let Some(inner) = weak.upgrade() {
                maybe_load_more_text(&inner);
            }
        });
    // Wheel at the very top or bottom of the loaded text changes no adjustment
    // value, so it asks for more lines explicitly (the scrolled window scrolls).
    let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(inner);
    wheel.connect_scroll(move |_, _, _| {
        if let Some(inner) = weak.upgrade() {
            user_scrolled(&inner);
            maybe_load_more_text(&inner);
        }
        glib::Propagation::Proceed
    });
    inner.text_view.add_controller(wheel);
    // Dragging the scrollbar or the text by touch.
    let pointer = gtk::EventControllerLegacy::new();
    pointer.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(inner);
    pointer.connect_event(move |_, event| {
        if matches!(
            event.event_type(),
            gtk::gdk::EventType::ButtonPress | gtk::gdk::EventType::TouchBegin
        ) && let Some(inner) = weak.upgrade()
        {
            user_scrolled(&inner);
        }
        glib::Propagation::Proceed
    });
    inner.text_view.add_controller(pointer);

    // Hex: the scrollbar spans the whole file; the wheel moves three rows a notch.
    let weak = Rc::downgrade(inner);
    inner.hex_adj.connect_value_changed(move |adjustment| {
        let Some(inner) = weak.upgrade() else { return };
        if !inner.hex_guard.get() {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let top = (adjustment.value().max(0.0) * 16.0).round() as u64;
            hex_set_top(&inner, top, true);
        }
    });
    let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(inner);
    wheel.connect_scroll(move |_, _, dy| {
        let Some(inner) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let pending = inner.wheel_remainder.get() + dy * 3.0;
        let whole = pending.trunc();
        inner.wheel_remainder.set(pending - whole);
        #[allow(clippy::cast_possible_truncation)]
        let rows = whole as i64;
        if rows != 0 {
            hex_scroll_rows(&inner, rows);
        }
        glib::Propagation::Stop
    });
    hex_page.add_controller(wheel);
}

/// Switch the text/hex/image page, keeping the keyboard focus in the content
/// (the focused widget of the old page would otherwise vanish with it).
pub(super) fn show_page(inner: &Rc<Inner>, name: &str) {
    let had_focus = root_focus(&inner.stack).is_some_and(|focus| {
        focus == *inner.stack.upcast_ref::<gtk::Widget>() || focus.is_ancestor(&inner.stack)
    });
    inner.stack.set_visible_child_name(name);
    if had_focus {
        focus_content(inner);
    }
}

pub(super) fn focus_content(inner: &Rc<Inner>) {
    match inner.mode.get() {
        ViewerMode::Hex => {
            inner.hex_view.grab_focus();
        }
        ViewerMode::Preview => {
            // The document, the image, or the page that says why there is none.
            if let Some(child) = inner.stack.visible_child() {
                child.grab_focus();
            }
        }
        ViewerMode::Metadata => {
            inner.metadata.widget().grab_focus();
        }
        ViewerMode::Text | ViewerMode::Formatted | ViewerMode::Plugin(_) => {
            if let Some(child) = inner.stack.visible_child() {
                child.grab_focus();
            }
        }
    }
}

/// Whether `key` (without Ctrl/Alt/Super) is one of the keys that close a
/// viewer when no entry is being edited.
pub(crate) fn is_close_key(key: gtk::gdk::Key, modifiers: gtk::gdk::ModifierType) -> bool {
    !modifiers.intersects(
        gtk::gdk::ModifierType::CONTROL_MASK
            | gtk::gdk::ModifierType::ALT_MASK
            | gtk::gdk::ModifierType::SUPER_MASK,
    ) && matches!(
        key,
        gtk::gdk::Key::Escape | gtk::gdk::Key::F10 | gtk::gdk::Key::q | gtk::gdk::Key::Q
    )
}

/// A scrolling key of the viewer content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScrollKey {
    LineUp,
    LineDown,
    PageUp,
    PageDown,
    Start,
    End,
    Left,
    Right,
    /// Shift+Home / Shift+End: first / last column of the widest known line.
    RowStart,
    RowEnd,
}

pub(super) fn scroll_key(
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> Option<ScrollKey> {
    use gtk::gdk::Key;
    if modifiers.intersects(gtk::gdk::ModifierType::ALT_MASK | gtk::gdk::ModifierType::SUPER_MASK) {
        return None;
    }
    let ctrl = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK);
    let shift = modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK);
    let kind = match key {
        Key::Up | Key::KP_Up => ScrollKey::LineUp,
        Key::Down | Key::KP_Down => ScrollKey::LineDown,
        Key::Page_Up | Key::KP_Page_Up => ScrollKey::PageUp,
        Key::Page_Down | Key::KP_Page_Down => ScrollKey::PageDown,
        Key::Home | Key::KP_Home if shift => ScrollKey::RowStart,
        Key::End | Key::KP_End if shift => ScrollKey::RowEnd,
        Key::Home | Key::KP_Home => ScrollKey::Start,
        Key::End | Key::KP_End => ScrollKey::End,
        Key::Left | Key::KP_Left => ScrollKey::Left,
        Key::Right | Key::KP_Right => ScrollKey::Right,
        _ => return None,
    };
    // Ctrl only extends Home/End (same as without it); other Ctrl chords are
    // left to the application.
    (!ctrl
        || matches!(
            kind,
            ScrollKey::Start | ScrollKey::End | ScrollKey::RowStart | ScrollKey::RowEnd
        ))
    .then_some(kind)
}

/// Scrolls a plain scrolled window's adjustment for `kind`.
pub(super) fn scroll_adjustment(adjustment: &gtk::Adjustment, kind: ScrollKey, step: f64) {
    let page = (adjustment.page_size() - step).max(step);
    let max = (adjustment.upper() - adjustment.page_size()).max(adjustment.lower());
    let value = adjustment.value();
    let target = match kind {
        ScrollKey::LineUp | ScrollKey::Left => value - step,
        ScrollKey::LineDown | ScrollKey::Right => value + step,
        ScrollKey::PageUp => value - page,
        ScrollKey::PageDown => value + page,
        ScrollKey::Start | ScrollKey::RowStart => adjustment.lower(),
        ScrollKey::End | ScrollKey::RowEnd => max,
    };
    adjustment.set_value(target.clamp(adjustment.lower(), max));
}

pub(super) fn handle_scroll_key(inner: &Rc<Inner>, kind: ScrollKey) {
    super::speech::key(inner, kind);
    let horizontal = matches!(
        kind,
        ScrollKey::Left | ScrollKey::Right | ScrollKey::RowStart | ScrollKey::RowEnd
    );
    match inner.mode.get() {
        ViewerMode::Plugin(_) if !super::plugin::shows_text(inner) => {
            super::plugin::scroll(inner, kind);
        }
        ViewerMode::Text | ViewerMode::Formatted | ViewerMode::Plugin(_) => {
            if horizontal {
                // Wrapped lines have nothing to scroll sideways.
                if !inner.wrap.get() {
                    scroll_adjustment(&inner.text_view.hadjustment(), kind, 40.0);
                }
                return;
            }
            let adjustment = inner.text_view.vadjustment();
            let count = f64::from(inner.store.n_items().max(1));
            let row = (adjustment.upper() / count).clamp(8.0, 200.0);
            match kind {
                ScrollKey::Start if inner.first_line.get() > 0 => {
                    inner.last_match.replace(None);
                    go_to_offset(inner, 0);
                    inner.position.set(Position::Held);
                }
                ScrollKey::End if !text_fully_loaded(inner) => {
                    let Some(file) = mode_file(inner) else {
                        return;
                    };
                    inner.last_match.replace(None);
                    inner.text_end_pending.set(true);
                    go_to_offset(inner, file.len().saturating_sub(1));
                    inner.position.set(Position::Held);
                }
                _ => {
                    user_scrolled(inner);
                    scroll_adjustment(&adjustment, kind, row);
                }
            }
            maybe_load_more_text(inner);
        }
        ViewerMode::Hex => {
            let rows = i64::try_from(inner.hex_rows.get().max(1)).unwrap_or(1);
            match kind {
                ScrollKey::LineUp => hex_scroll_rows(inner, -1),
                ScrollKey::LineDown => hex_scroll_rows(inner, 1),
                ScrollKey::PageUp => hex_scroll_rows(inner, -(rows - 1).max(1)),
                ScrollKey::PageDown => hex_scroll_rows(inner, (rows - 1).max(1)),
                ScrollKey::Start => hex_set_top(inner, 0, true),
                ScrollKey::End => hex_set_top(inner, u64::MAX, true),
                ScrollKey::Left | ScrollKey::Right | ScrollKey::RowStart | ScrollKey::RowEnd => {
                    scroll_adjustment(&inner.hex_scroll.hadjustment(), kind, 40.0);
                }
            }
        }
        ViewerMode::Preview if preview::shows_document(inner) => {
            inner.document.stop_jump();
            match kind {
                ScrollKey::Start | ScrollKey::RowStart => inner.document.jump(0),
                ScrollKey::End | ScrollKey::RowEnd => inner.document.jump_to_end(),
                ScrollKey::Left | ScrollKey::Right => {}
                _ => {
                    scroll_adjustment(&inner.document.widget().vadjustment(), kind, 40.0);
                }
            }
        }
        ViewerMode::Preview => {
            let adjustment = if horizontal {
                inner.image_scroll.hadjustment()
            } else {
                inner.image_scroll.vadjustment()
            };
            scroll_adjustment(&adjustment, kind, 40.0);
        }
        ViewerMode::Metadata => {
            if !horizontal {
                scroll_adjustment(&inner.metadata.widget().vadjustment(), kind, 40.0);
            }
        }
    }
}

/// Whether the text view holds the whole file, so End is just a scroll.
pub(super) fn text_fully_loaded(inner: &Rc<Inner>) -> bool {
    inner.first_line.get() == 0
        && mode_file(inner).is_some_and(|file| {
            let progress = file.progress();
            progress.complete && inner.next_line.get() >= progress.line_count
        })
}

#[allow(clippy::too_many_lines)] // One match over the viewer's fixed keys.
pub(super) fn connect_keys(root: &gtk::Box, inner: &Rc<Inner>, presentation: Presentation) {
    let controller = gtk::EventControllerKey::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(inner);
    controller.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(inner) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let ctrl = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK);
        let focus = root_focus(&inner.stack);
        // Escape closes the menu of the text, wherever the focus is.
        if key == gtk::gdk::Key::Escape
            && inner
                .text_menu
                .borrow()
                .as_ref()
                .is_some_and(|menu| menu.dismiss())
        {
            return glib::Propagation::Stop;
        }
        // An open popover (context menu, go-to/encoding menu, ...) owns its keys.
        if focus
            .as_ref()
            .is_some_and(|focus| focus.ancestor(gtk::Popover::static_type()).is_some())
        {
            return glib::Propagation::Proceed;
        }
        // A rendered document is searched in its text.
        let plain_modes = !preview::shows_picture(&inner)
            && inner.mode.get() != ViewerMode::Metadata
            && (!matches!(inner.mode.get(), ViewerMode::Plugin(_))
                || super::plugin::shows_text(&inner));
        if presentation == Presentation::Full && ctrl && key == gtk::gdk::Key::f && plain_modes {
            preview::to_text(&inner);
            inner.search_bar.set_search_mode(true);
            inner.search.grab_focus();
            return glib::Propagation::Stop;
        }
        if presentation == Presentation::Full && ctrl && key == gtk::gdk::Key::g && plain_modes {
            preview::to_text(&inner);
            inner.options.popup();
            inner.offset.grab_focus();
            return glib::Propagation::Stop;
        }
        // The menu keys open the menu of an image (before F10 closes).
        let menu_key = key == gtk::gdk::Key::Menu
            || (key == gtk::gdk::Key::F10
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK));
        if presentation == Presentation::Full
            && menu_key
            && !ctrl_alt_super(modifiers)
            && preview::shows_picture(&inner)
            && inner.image_scroll.is_mapped()
        {
            inner.full_screen.popup();
            return glib::Propagation::Stop;
        }
        // And the menu of text, unless an entry has its own.
        if menu_key
            && !ctrl_alt_super(modifiers)
            && !focus.as_ref().is_some_and(ObjectExt::is::<gtk::Editable>)
            && super::selection::popup_menu(&inner)
        {
            return glib::Propagation::Stop;
        }
        let input_focused = focus.as_ref().is_some_and(ObjectExt::is::<gtk::Editable>);
        let close = inner.close_handler.borrow().clone();
        if presentation == Presentation::Full
            && let Some(close) = close
            && !ctrl_alt_super(modifiers)
        {
            if input_focused {
                if key == gtk::gdk::Key::Escape {
                    // Escape in an entry: clear the search text, else leave the entry
                    // (and fold the search bar away). The focus is the entry's inner
                    // text widget.
                    let in_search = focus.as_ref().is_some_and(|focus| {
                        focus == inner.search.upcast_ref::<gtk::Widget>()
                            || focus.is_ancestor(&inner.search)
                    });
                    if in_search && !inner.search.text().is_empty() {
                        inner.search.set_text("");
                    } else {
                        focus_content(&inner);
                        if in_search {
                            inner.search_bar.set_search_mode(false);
                        }
                    }
                    return glib::Propagation::Stop;
                }
            } else if is_close_key(key, modifiers)
                || (key == gtk::gdk::Key::F3
                    && !modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                    && inner.search.text().is_empty())
            {
                close();
                return glib::Propagation::Stop;
            }
        }
        // GTK's Tab passes over what is inside a focused scrolled window.
        if key == gtk::gdk::Key::Tab
            && modifiers.is_empty()
            && preview::shows_document(&inner)
            && inner.document.enter_rows()
        {
            return glib::Propagation::Stop;
        }
        // Shift with the keys that move extends the selection.
        if !input_focused
            && let Some(motion) = super::select_input::motion(key, modifiers)
            && super::select_input::extend(&inner, motion)
        {
            return glib::Propagation::Stop;
        }
        if !input_focused && let Some(kind) = scroll_key(key, modifiers) {
            handle_scroll_key(&inner, kind);
            return glib::Propagation::Stop;
        }
        match key {
            gtk::gdk::Key::F3 if presentation == Presentation::Full => {
                perform_search(
                    &inner,
                    modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK),
                );
                glib::Propagation::Stop
            }
            gtk::gdk::Key::w | gtk::gdk::Key::W
                if !input_focused
                    && !ctrl_alt_super(modifiers)
                    && super::plugin::shows_text(&inner) =>
            {
                inner.wrap_button.set_active(!inner.wrap_button.is_active());
                glib::Propagation::Stop
            }
            gtk::gdk::Key::s | gtk::gdk::Key::S
                if presentation == Presentation::Full
                    && !input_focused
                    && !ctrl_alt_super(modifiers)
                    && super::plugin::shows_text(&inner) =>
            {
                // The Syntax list opens; Esc closes it and the focus returns.
                inner.syntax_list.grab_focus();
                inner.syntax_list.emit_activate();
                glib::Propagation::Stop
            }
            gtk::gdk::Key::f | gtk::gdk::Key::F
                if !input_focused
                    && !ctrl_alt_super(modifiers)
                    && preview::shows_picture(&inner) =>
            {
                toggle_image_fit(&inner);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::_1 if !input_focused && !ctrl => {
                pick_mode(&inner, ViewerMode::Text);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::_2 if !input_focused && !ctrl => {
                pick_mode(&inner, ViewerMode::Hex);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::_3 if !input_focused && !ctrl => {
                pick_mode(&inner, ViewerMode::Preview);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::_4 if !input_focused && !ctrl => {
                pick_mode(&inner, ViewerMode::Metadata);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::_5 | gtk::gdk::Key::_6 | gtk::gdk::Key::_7
                if !input_focused && !ctrl =>
            {
                if let Some(mode) = super::plugin::view_of_key(key) {
                    pick_mode(&inner, mode);
                }
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    root.add_controller(controller);
}

pub(super) fn ctrl_alt_super(modifiers: gtk::gdk::ModifierType) -> bool {
    modifiers.intersects(
        gtk::gdk::ModifierType::CONTROL_MASK
            | gtk::gdk::ModifierType::ALT_MASK
            | gtk::gdk::ModifierType::SUPER_MASK,
    )
}

pub(super) fn root_focus(widget: &impl IsA<gtk::Widget>) -> Option<gtk::Widget> {
    widget
        .root()
        .and_downcast::<gtk::Window>()
        .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
}

pub(super) fn root_focus_is_editable(widget: &impl IsA<gtk::Widget>) -> bool {
    widget
        .root()
        .and_downcast::<gtk::Window>()
        .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
        .is_some_and(|focus| focus.is::<gtk::Editable>())
}
