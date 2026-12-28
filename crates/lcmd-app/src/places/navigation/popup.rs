use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{Msg, Side};

use super::{focusable_rows, go, is_within, place_row, row_labels, row_location, show_focus_ring};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

/// How long a type-ahead prefix stays valid.
pub(super) const TYPE_AHEAD_TIMEOUT: Duration = Duration::from_millis(1000);

/// Keyboard movement through the Places list: Up, Down, Home, End, Page Up
/// and Page Down go straight to the next focusable row, and typing letters
/// jumps to the next row whose name starts with them.
///
/// `GtkListBox` moves its keyboard cursor over every row, including headings
/// and status lines that cannot take focus. Each of them costs a key press in
/// which nothing visibly happens, and below the last entry the cursor can sit
/// on such an invisible stop, so Up had to be pressed twice to move. Focus
/// stops at both ends; it does not wrap.
///
/// Type-ahead: a letter jumps to the next row (after the current one,
/// wrapping) whose name starts with it; further letters typed within a second
/// extend the prefix and search from the current row; repeating one letter
/// cycles through the rows that start with it.
#[allow(clippy::too_many_lines)]
pub(super) fn install_row_navigation(list: &gtk::ListBox) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = list.downgrade();
    let typed: Rc<RefCell<(String, Instant)>> =
        Rc::new(RefCell::new((String::new(), Instant::now())));
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        use gtk::gdk::Key;
        let Some(list) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        show_focus_ring(&list);
        if modifiers
            .intersects(gtk::gdk::ModifierType::CONTROL_MASK | gtk::gdk::ModifierType::ALT_MASK)
        {
            return glib::Propagation::Proceed;
        }
        let shift = modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK);
        // Focus never leaves the list with Tab; the arrows move.
        let tab = matches!(key, Key::Tab | Key::ISO_Left_Tab);
        let navigation = matches!(
            key,
            Key::Up
                | Key::Down
                | Key::Home
                | Key::End
                | Key::KP_Up
                | Key::KP_Down
                | Key::Page_Up
                | Key::Page_Down
                | Key::KP_Page_Up
                | Key::KP_Page_Down
        );
        let letter = key
            .to_unicode()
            .filter(|character| !character.is_control() && !character.is_whitespace());
        if (navigation && shift) || (!navigation && !tab && letter.is_none()) {
            return glib::Propagation::Proceed;
        }
        let root = list.root();
        let focus = root.as_ref().and_then(gtk::prelude::RootExt::focus);
        let current = focus.as_ref().and_then(|focus| {
            focus
                .clone()
                .downcast::<gtk::ListBoxRow>()
                .ok()
                .filter(|row| row.parent().as_ref() == Some(list.upcast_ref()))
        });
        let Some(current) = current else {
            // An inline editor or a button inside a row: text editing keeps
            // its keys to itself, other widgets use the default.
            return if focus.is_some_and(|focus| focus.is::<gtk::Text>()) && navigation {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            };
        };
        if tab {
            return glib::Propagation::Stop;
        }
        let rows = focusable_rows(&list);
        let Some(position) = rows.iter().position(|row| *row == current) else {
            return glib::Propagation::Proceed;
        };
        let end = rows.len() - 1;
        if navigation {
            typed.borrow_mut().0.clear();
        }
        let target = if let Some(letter) = letter.filter(|_| !navigation) {
            let mut typed = typed.borrow_mut();
            if typed.1.elapsed() > TYPE_AHEAD_TIMEOUT {
                typed.0.clear();
            }
            typed.1 = Instant::now();
            typed.0.extend(letter.to_lowercase());
            let first = typed.0.chars().next().unwrap_or_default();
            let cycling = typed.0.chars().count() > 1 && typed.0.chars().all(|c| c == first);
            let single = typed.0.chars().count() == 1;
            let (prefix, skip_current) = if cycling {
                (first.to_string(), true)
            } else {
                (typed.0.clone(), single)
            };
            let start = position + usize::from(skip_current);
            (0..rows.len())
                .map(|offset| (start + offset) % rows.len())
                .find(|&index| {
                    row_labels(&rows[index])
                        .0
                        .to_lowercase()
                        .starts_with(&prefix)
                })
                .unwrap_or(position)
        } else {
            match key {
                Key::Up | Key::KP_Up => position.saturating_sub(1),
                Key::Down | Key::KP_Down => (position + 1).min(end),
                Key::Home => 0,
                Key::End => end,
                _ => {
                    let page = list
                        .ancestor(gtk::ScrolledWindow::static_type())
                        .map_or(300, |scroll| scroll.height())
                        .max(1);
                    let up = matches!(key, Key::Page_Up | Key::KP_Page_Up);
                    let mut index = position;
                    let mut covered = 0;
                    while covered < page - current.height().max(1) {
                        let next = if up {
                            index.checked_sub(1)
                        } else {
                            (index < end).then_some(index + 1)
                        };
                        let Some(next) = next else { break };
                        index = next;
                        covered += rows[index].height().max(1);
                    }
                    if index == position {
                        if up { 0 } else { end }
                    } else {
                        index
                    }
                }
            }
        };
        rows[target].grab_focus();
        show_focus_ring(&list);
        glib::Propagation::Stop
    });
    list.add_controller(keys);
}

/// Hands keyboard focus back to the panel's file list when `popover` closes.
///
/// GTK moves focus to the popup's menu button once the popup is gone (the
/// button took focus on the click that opened it), after `closed` has been
/// emitted, so focus is also put right once the main loop is idle again, but
/// only if it ended up on that button: a click elsewhere that closed the
/// popup keeps the focus it gave. The popup is a child of the button, so a
/// popup opened again before that idle check (a shortcut pressed right after
/// closing it; seen on Windows, where input is handled before idle callbacks)
/// keeps its focus too.
pub(super) fn return_focus_on_close(
    popover: &gtk::Popover,
    button: &gtk::MenuButton,
    window: &LcmdWindow,
    side: Side,
) {
    let window = window.downgrade();
    let button = button.downgrade();
    popover.connect_closed(move |popover| {
        let Some(win) = window.upgrade() else { return };
        focus_panel(&win, side);
        let (window, button, popover) = (window.clone(), button.clone(), popover.downgrade());
        glib::idle_add_local_once(move || {
            let (Some(win), Some(button), Some(popover)) =
                (window.upgrade(), button.upgrade(), popover.upgrade())
            else {
                return;
            };
            if popover.is_mapped() {
                return;
            }
            let on_button = gtk::prelude::GtkWindowExt::focus(&win)
                .is_some_and(|focus| is_within(&focus, &button));
            if on_button {
                focus_panel(&win, side);
            }
        });
    });
}

pub(super) fn focus_panel(window: &LcmdWindow, side: Side) {
    let panel = window.panel(side);
    if panel.grid().is_mapped() {
        panel.grid().grab_focus();
    } else {
        panel.view().grab_focus();
    }
}

/// Keeps the focus ring visible for as long as `popover` is shown.
///
/// GTK clears the window's `focus-visible` at moments the popup cannot
/// predict: on a pointer press, and (measured) right after focus moved to a
/// button in the very key event that moved it, which hid the ring on "Connect
/// to server..." in about one run in seven. Setting it back after each
/// individual focus change raced with those, so this reacts to the property
/// itself: while the popup is mapped, a change to `false` is undone at once.
pub(super) fn lock_focus_ring(popover: &gtk::Popover) {
    let handler: Rc<RefCell<Option<(gtk::Window, glib::SignalHandlerId)>>> = Rc::default();
    let stored = Rc::clone(&handler);
    popover.connect_map(move |popover| {
        let Some(window) = popover.root().and_downcast::<gtk::Window>() else {
            return;
        };
        if let Some((old, id)) = stored.borrow_mut().take() {
            old.disconnect(id);
        }
        let weak = popover.downgrade();
        let id = window.connect_notify_local(Some("focus-visible"), move |window, _| {
            if weak.upgrade().is_some_and(|popover| popover.is_mapped())
                && !window.gets_focus_visible()
            {
                window.set_focus_visible(true);
            }
        });
        window.set_focus_visible(true);
        *stored.borrow_mut() = Some((window, id));
    });
    popover.connect_unmap(move |_| {
        if let Some((window, id)) = handler.borrow_mut().take() {
            window.disconnect(id);
        }
    });
}

/// Gives a popup opened by a pointer click the same keyboard behaviour as one
/// opened with a shortcut: focus inside it and a visible focus ring. For
/// popups whose content has no initial focus of its own (the history list).
pub(super) fn prepare_popup_focus(popover: &gtk::Popover) {
    popover.connect_map(|popover| {
        let popover = popover.clone();
        glib::idle_add_local_once(move || {
            if !popover.is_mapped() {
                return;
            }
            let inside = popover
                .root()
                .as_ref()
                .and_then(gtk::prelude::RootExt::focus)
                .is_some_and(|focus| is_within(&focus, &popover));
            if !inside {
                popover.child_focus(gtk::DirectionType::TabForward);
            }
            show_focus_ring(&popover);
        });
    });
}

/// The row a freshly built Places list focuses: the row that was focused
/// before a rebuild (matched by name and location), else `current` (the row
/// with the check mark: the panel's folder, else the deepest entry that
/// contains it), else the first entry.
pub(super) fn initial_row(
    list: &gtk::ListBox,
    previous: Option<&(String, String)>,
    current: Option<&gtk::ListBoxRow>,
) -> Option<gtk::ListBoxRow> {
    let rows = focusable_rows(list);
    previous
        .and_then(|previous| {
            rows.iter()
                .find(|row| (row_labels(row).0, row_location(row)) == *previous)
        })
        .or(current)
        .or(rows.first())
        .cloned()
}

/// Scrolls the scrolled window around `list` back to the top.
pub(super) fn scroll_to_top(list: &gtk::ListBox) {
    if let Some(scroll) = list
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
    {
        scroll.vadjustment().set_value(0.0);
    }
}

/// A non-interactive row (section heading, status line): never focused.
pub(crate) fn info_row(child: &impl IsA<gtk::Widget>) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(child));
    row.set_activatable(false);
    row.set_selectable(false);
    row.set_focusable(false);
    row
}

pub(super) fn row(
    name: &str,
    icon: &str,
    path: PathBuf,
    window: &LcmdWindow,
    side: Side,
    popover: &gtk::Popover,
) -> gtk::ListBoxRow {
    let row = place_row(icon, name, &path.to_string_lossy());
    let weak = window.downgrade();
    let popover = popover.downgrade();
    row.connect_activate(move |_| {
        if let Some(window) = weak.upgrade() {
            go(&window, side, path.clone());
        }
        if let Some(popover) = popover.upgrade() {
            popover.popdown();
        }
    });
    row
}

/// The Places entry of the trash: it opens `trash:///` in the panel.
pub(super) fn trash_row(
    window: &LcmdWindow,
    side: Side,
    popover: &gtk::Popover,
) -> gtk::ListBoxRow {
    let row = place_row(
        "user-trash-symbolic",
        &gettext("Trash"),
        lcmd_core::trash::ROOT_URI,
    );
    let weak = window.downgrade();
    let popover = popover.downgrade();
    row.connect_activate(move |_| {
        if let Some(popover) = popover.upgrade() {
            popover.popdown();
        }
        if let Some(window) = weak.upgrade() {
            window.dispatch(Msg::SwitchActiveTo(side));
            window.dispatch(Msg::Navigate(lcmd_core::trash::root()));
        }
    });
    row
}

/// Narrowest a path popup may get, even next to a very narrow path entry.
pub(super) const POPUP_MIN_WIDTH: i32 = 320;

/// Scroller for path popups (history, completion).
///
/// A `ScrolledWindow` with the default automatic horizontal policy and no
/// natural-width propagation requests only its scrollbar's width, so a popover
/// around it collapses to a sliver and clips every row. These popups scroll
/// vertically only and take their content's natural width instead; the width
/// is bounded by [`fit_popup_width`].
pub(super) fn popup_scroller(max_height: i32) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_width(true)
        .propagate_natural_height(true)
        .max_content_height(max_height)
        // A scroller is a focus stop of its own by default (for keyboard
        // scrolling): Down past the last row would land on it, an invisible
        // item below the list. The rows scroll themselves into view.
        .focusable(false)
        .build()
}

/// Sizes the Places popup to its content: as wide as its widest row, at least
/// [`PLACES_MIN_WIDTH`] and at most 60% of the window, and as high as its
/// content, at most the window's height minus room for the panel's header and
/// the status bar. Longer locations ellipsize and long lists scroll.
pub(super) fn fit_places_popup(scroll: &gtk::ScrolledWindow, anchor: &impl IsA<gtk::Widget>) {
    let (width, height) = anchor
        .root()
        .map_or((1000, 700), |root| (root.width(), root.height()));
    scroll.set_max_content_width((width * 3 / 5).max(PLACES_MIN_WIDTH));
    scroll.set_max_content_height((height - 140).max(200));
    scroll.set_size_request(PLACES_MIN_WIDTH, -1);
}

/// Narrowest the Places popup gets.
pub(super) const PLACES_MIN_WIDTH: i32 = 260;

/// Make a popup at least as wide as `anchor` (the path entry) and at most
/// about as wide as its window; longer paths ellipsize inside that.
pub(super) fn fit_popup_width(scroll: &gtk::ScrolledWindow, anchor: &impl IsA<gtk::Widget>) {
    let cap = anchor
        .root()
        .map_or(0, |root| root.width() - 48)
        .max(POPUP_MIN_WIDTH);
    let min = anchor.width().clamp(POPUP_MIN_WIDTH, cap);
    scroll.set_max_content_width(cap);
    // `min-content-width` is ignored when the horizontal scrollbar policy is
    // `Never`, so the floor is a plain size request.
    scroll.set_size_request(min, -1);
}

/// A left-aligned popup label that shrinks with a middle ellipsis, keeping
/// both the start and the final component of long paths visible.
pub(super) fn path_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    label
}

/// Folder name shown above the full location in a history row.
pub(super) fn location_name(location: &str) -> &str {
    location
        .trim_end_matches(['/', '!'])
        .rsplit(['/', '!'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(location)
}

pub(super) fn history_row(backwards: bool, location: &str) -> gtk::Button {
    let icon = gtk::Image::from_icon_name(if backwards {
        "go-previous-symbolic"
    } else {
        "go-next-symbolic"
    });
    icon.add_css_class("dim-label");
    let name = path_label(location_name(location));
    name.add_css_class("heading");
    let path = path_label(location);
    path.add_css_class("dim-label");
    path.add_css_class("caption");
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.append(&name);
    text.append(&path);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    content.append(&icon);
    content.append(&text);
    let button = gtk::Button::builder()
        .child(&content)
        .tooltip_text(
            if backwards {
                // Translators: {location} is a folder path or URI in the history.
                gettext("Back to {location}")
            } else {
                // Translators: {location} is a folder path or URI in the history.
                gettext("Forward to {location}")
            }
            .fill(&[("location", &location)]),
        )
        .build();
    button.add_css_class("flat");
    button
}
