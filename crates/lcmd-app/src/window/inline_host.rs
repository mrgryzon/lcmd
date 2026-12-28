//! The in-window host for larger tools (viewer, search, Preferences,
//! multi-rename, synchronize directories).
//!
//! A tool that opens "inside the main window" hands the host a page: its
//! content widget plus a few callbacks. The host puts the page over the
//! panels (a page of the window's content stack) and owns everything around
//! it: the labelled back button (only its icon in a narrow window) and the
//! title in the header bar, the Esc and
//! Alt+Left keys that go back, the disabled main menu, the default widget and
//! the keyboard focus, which returns to where it was when the last page
//! closes. Pages stack: a viewer opened from the search covers it, and going
//! back returns to the search.

use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;
use lcmd_core::Side;
use libadwaita as adw;

use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

/// Keys that go back besides the always-on Esc: a predicate on the key and
/// its modifiers.
pub(crate) type CloseKeys = fn(gtk::gdk::Key, gtk::gdk::ModifierType) -> bool;

/// Asks whether going back may proceed, and calls the closure when it does.
pub(crate) type ConfirmClose = Rc<dyn Fn(Box<dyn FnOnce()>)>;

/// Esc only, without Ctrl, Alt or Super.
pub(crate) fn escape_key(key: gtk::gdk::Key, modifiers: gtk::gdk::ModifierType) -> bool {
    key == gtk::gdk::Key::Escape
        && !modifiers.intersects(
            gtk::gdk::ModifierType::CONTROL_MASK
                | gtk::gdk::ModifierType::ALT_MASK
                | gtk::gdk::ModifierType::SUPER_MASK,
        )
}

/// The texts a page shows in the header bar and the window title.
#[derive(Clone, Debug, Default)]
pub(crate) struct PageTitle {
    /// The centred title in the header bar.
    pub label: String,
    /// The title of the application window while the page is on top.
    pub window: String,
    /// Tooltip of the header title (the full path of a file, say).
    pub tooltip: Option<String>,
}

impl PageTitle {
    /// A title that is also the window title.
    pub fn simple(text: &str) -> Self {
        Self {
            label: text.to_owned(),
            window: text.to_owned(),
            tooltip: None,
        }
    }
}

/// What a tool provides to be shown as a page.
pub(crate) struct InlinePage {
    /// Unique page id; also the name of the stack page.
    pub id: &'static str,
    /// Short name of the tool, shown on the back button of a page above
    /// ("Search", "Viewer").
    pub name: &'static str,
    pub title: PageTitle,
    pub content: gtk::Widget,
    /// Called once the page is closed (stop work, drop state).
    pub on_close: Rc<dyn Fn()>,
    /// Called when going back needs an answer first ("Save changes?"): it
    /// must call the closure to go on, or not to stay.
    pub confirm_close: Option<ConfirmClose>,
    /// Called when the page becomes the top one again after a page above it
    /// closed, and when the tool is invoked again: puts the focus in the
    /// page. Without it the host focuses the first focusable widget.
    pub on_focus: Option<Rc<dyn Fn()>>,
    /// The default widget of the window while this page is on top.
    pub default_widget: Option<gtk::Widget>,
    /// Keys that go back when the focus has been lost or sits in the header
    /// bar (always including Esc for the pages that opt in by `escape`).
    pub close_keys: CloseKeys,
    /// Whether Esc anywhere in the page goes back (the page does not handle
    /// Esc itself).
    pub escape_anywhere: bool,
    /// Whether Alt+Left goes back (off where the page uses the key).
    pub alt_left_back: bool,
}

struct Entry {
    id: &'static str,
    name: &'static str,
    title: PageTitle,
    content: gtk::Widget,
    on_close: Rc<dyn Fn()>,
    confirm_close: Option<ConfirmClose>,
    on_focus: Option<Rc<dyn Fn()>>,
    default_widget: Option<gtk::Widget>,
    close_keys: CloseKeys,
    alt_left_back: bool,
    previous_focus: Option<glib::WeakRef<gtk::Widget>>,
    previous_default: Option<gtk::Widget>,
    escape: Option<gtk::EventControllerKey>,
}

/// The header bar pieces shared by all pages.
struct Chrome {
    back: gtk::Button,
    content: adw::ButtonContent,
    title: gtk::Label,
    keys: gtk::EventControllerKey,
}

/// State of the pages shown in a window; lives in `LcmdWindow`.
#[derive(Default)]
pub(crate) struct HostState {
    pages: Vec<Entry>,
    chrome: Option<Chrome>,
}

fn is_within(widget: &gtk::Widget, root: &impl IsA<gtk::Widget>) -> bool {
    widget == root.upcast_ref::<gtk::Widget>() || widget.is_ancestor(root)
}

fn in_panels(window: &LcmdWindow, widget: &gtk::Widget) -> bool {
    [Side::Left, Side::Right]
        .into_iter()
        .any(|side| is_within(widget, window.panel(side)))
}

/// Whether any page is shown (true while the host is being modified).
pub(crate) fn any_active(window: &LcmdWindow) -> bool {
    window
        .inline_host_state()
        .try_borrow()
        .map_or(true, |state| !state.pages.is_empty())
}

/// Whether the page `id` is open (true while the host is being modified).
pub(crate) fn is_active(window: &LcmdWindow, id: &str) -> bool {
    window
        .inline_host_state()
        .try_borrow()
        .map_or(true, |state| state.pages.iter().any(|entry| entry.id == id))
}

/// The id of the page on top.
pub(crate) fn top_id(window: &LcmdWindow) -> Option<&'static str> {
    window
        .inline_host_state()
        .try_borrow()
        .ok()
        .and_then(|state| state.pages.last().map(|entry| entry.id))
}

/// The content widget of the page `id`.
pub(crate) fn content(window: &LcmdWindow, id: &str) -> Option<gtk::Widget> {
    window
        .inline_host_state()
        .try_borrow()
        .ok()
        .and_then(|state| {
            state
                .pages
                .iter()
                .find(|entry| entry.id == id)
                .map(|entry| entry.content.clone())
        })
}

/// Shows `page` over the panels (or over the page below). A page whose id is
/// already open keeps its place and gets the new content.
pub(crate) fn push(window: &LcmdWindow, page: InlinePage) {
    let InlinePage {
        id,
        name,
        title,
        content,
        on_close,
        confirm_close,
        on_focus,
        default_widget,
        close_keys,
        escape_anywhere,
        alt_left_back,
    } = page;
    content.set_hexpand(true);
    content.set_vexpand(true);
    let escape = escape_anywhere.then(|| {
        let keys = gtk::EventControllerKey::new();
        let weak = window.downgrade();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            if close_keys(key, modifiers)
                && let Some(window) = weak.upgrade()
            {
                request_close(&window, id);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        content.add_controller(keys.clone());
        keys
    });
    let stack = window.content_stack();
    let replaced = {
        let mut state = window.inline_host_state().borrow_mut();
        state
            .pages
            .iter()
            .position(|entry| entry.id == id)
            .map(|index| {
                let entry = &mut state.pages[index];
                let old = std::mem::replace(&mut entry.content, content.clone());
                if let Some(keys) = entry.escape.take() {
                    old.remove_controller(&keys);
                }
                entry.escape.clone_from(&escape);
                entry.name = name;
                entry.title.clone_from(&title);
                entry.on_close.clone_from(&on_close);
                entry.confirm_close.clone_from(&confirm_close);
                entry.on_focus.clone_from(&on_focus);
                entry.default_widget.clone_from(&default_widget);
                entry.close_keys = close_keys;
                entry.alt_left_back = alt_left_back;
                old
            })
    };
    if let Some(old) = replaced {
        remove_page(window, &old);
        add_page(stack, &content, id);
        refresh(window);
        show_top(window);
        return;
    }
    let entry = Entry {
        id,
        name,
        title,
        content: content.clone(),
        on_close,
        confirm_close,
        on_focus,
        default_widget: default_widget.clone(),
        close_keys,
        alt_left_back,
        previous_focus: gtk::prelude::GtkWindowExt::focus(window).map(|widget| widget.downgrade()),
        previous_default: window.default_widget(),
        escape,
    };
    add_page(stack, &content, id);
    let first = {
        let mut state = window.inline_host_state().borrow_mut();
        state.pages.push(entry);
        state.chrome.is_none()
    };
    if first {
        install_chrome(window);
    }
    if default_widget.is_some() {
        window.set_default_widget(default_widget.as_ref());
    }
    refresh(window);
    show_top(window);
}

/// Every page has a toast overlay of its own: the one of the panels is hidden
/// while a page is shown, and so would be what a page has to say.
fn add_page(stack: &gtk::Stack, content: &gtk::Widget, id: &str) {
    let overlay = adw::ToastOverlay::new();
    overlay.set_child(Some(content));
    stack.add_named(&overlay, Some(id));
}

fn remove_page(window: &LcmdWindow, content: &gtk::Widget) {
    let stack = window.content_stack();
    if let Some(overlay) = content.parent().and_downcast::<adw::ToastOverlay>() {
        window.carry_toasts(&overlay);
        overlay.set_child(None::<&gtk::Widget>);
        stack.remove(&overlay);
    }
}

/// The toast overlay of the page shown over the panels, if there is one.
pub(crate) fn page_toast_overlay(window: &LcmdWindow) -> Option<adw::ToastOverlay> {
    window.content_stack().visible_child().and_downcast()
}

/// Makes the top page visible and updates the window title.
fn show_top(window: &LcmdWindow) {
    let top = window
        .inline_host_state()
        .borrow()
        .pages
        .last()
        .map(|entry| (entry.id, entry.title.window.clone()));
    if let Some((id, title)) = top {
        window.content_stack().set_visible_child_name(id);
        window.set_title(Some(&title));
    }
}

/// Puts the header bar pieces in place for the first page.
fn install_chrome(window: &LcmdWindow) {
    let header = window.header_bar();
    let content = adw::ButtonContent::new();
    content.set_icon_name("go-previous-symbolic");
    let back = gtk::Button::new();
    back.set_child(Some(&content));
    back.set_widget_name("inline-back");
    let weak = window.downgrade();
    back.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade()
            && let Some(id) = top_id(&window)
        {
            request_close(&window, id);
        }
    });
    header.pack_start(&back);
    let title = gtk::Label::new(None);
    title.add_css_class("title");
    title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    header.remove(window.toolbar_slot());
    header.set_title_widget(Some(&title));
    window.main_menu_button().set_sensitive(false);

    // Back keys still work when the focus sits in the header bar or nowhere.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = window.downgrade();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(window) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let top = window
            .inline_host_state()
            .try_borrow()
            .ok()
            .and_then(|state| {
                state.pages.last().map(|entry| {
                    (
                        entry.id,
                        entry.content.clone(),
                        entry.close_keys,
                        entry.alt_left_back,
                    )
                })
            });
        let Some((id, content, close_keys, alt_left_back)) = top else {
            return glib::Propagation::Proceed;
        };
        let focus = gtk::prelude::GtkWindowExt::focus(&window);
        let orphaned = focus
            .as_ref()
            .is_none_or(|focus| is_within(focus, window.header_bar()));
        let in_page = focus
            .as_ref()
            .is_some_and(|focus| is_within(focus, &content));
        let alt_left = key == gtk::gdk::Key::Left
            && modifiers
                & (gtk::gdk::ModifierType::CONTROL_MASK
                    | gtk::gdk::ModifierType::ALT_MASK
                    | gtk::gdk::ModifierType::SHIFT_MASK
                    | gtk::gdk::ModifierType::SUPER_MASK)
                == gtk::gdk::ModifierType::ALT_MASK;
        if (alt_left && alt_left_back && (orphaned || in_page))
            || (orphaned && close_keys(key, modifiers))
        {
            request_close(&window, id);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    window.add_controller(keys.clone());
    window.inline_host_state().borrow_mut().chrome = Some(Chrome {
        back,
        content,
        title,
        keys,
    });
}

/// Updates the back button and the title for the page on top.
pub(crate) fn refresh(window: &LcmdWindow) {
    let state = window.inline_host_state().borrow();
    let Some(chrome) = &state.chrome else { return };
    let Some(top) = state.pages.last() else {
        return;
    };
    let below = state
        .pages
        .len()
        .checked_sub(2)
        .and_then(|index| state.pages.get(index));
    let (label, tooltip) = below.map_or_else(
        || (gettext("Panels"), gettext("Back to panels (Esc)")),
        |entry| {
            (
                gettext(entry.name),
                // Translators: {name} is the lowercase title of the previous page.
                gettext("Back to {name} (Esc)")
                    .fill(&[("name", &gettext(entry.name).to_lowercase())]),
            )
        },
    );
    // In a narrow window the label would push the window buttons and the
    // right edge of the page out; the tooltip and accessible name still say
    // where the button goes.
    if window.layout().is_narrow() {
        chrome.back.set_icon_name("go-previous-symbolic");
    } else {
        chrome.content.set_label(&label);
        chrome.back.set_child(Some(&chrome.content));
    }
    chrome.back.set_tooltip_text(Some(&tooltip));
    chrome
        .back
        .update_property(&[gtk::accessible::Property::Label(&tooltip)]);
    chrome.title.set_text(&top.title.label);
    chrome.title.set_tooltip_text(top.title.tooltip.as_deref());
}

/// Changes the texts of the page `id`.
pub(crate) fn set_title(window: &LcmdWindow, id: &str, title: &PageTitle) {
    let is_top = {
        let Ok(mut state) = window.inline_host_state().try_borrow_mut() else {
            return;
        };
        let Some(entry) = state.pages.iter_mut().find(|entry| entry.id == id) else {
            return;
        };
        entry.title.clone_from(title);
        state.pages.last().is_some_and(|top| top.id == id)
    };
    if is_top {
        refresh(window);
        window.set_title(Some(&title.window));
    }
}

/// Goes back from the page `id` once its `confirm_close` agrees, from an
/// idle callback (the request often comes from a widget that is about to
/// go away).
pub(crate) fn request_close(window: &LcmdWindow, id: &'static str) {
    let weak = window.downgrade();
    glib::idle_add_local_once(move || {
        let Some(window) = weak.upgrade() else { return };
        let confirm = window
            .inline_host_state()
            .try_borrow()
            .ok()
            .and_then(|state| {
                state
                    .pages
                    .iter()
                    .find(|entry| entry.id == id)
                    .map(|entry| entry.confirm_close.clone())
            });
        match confirm {
            None => {}
            Some(None) => close(&window, id),
            Some(Some(confirm)) => {
                let weak = window.downgrade();
                confirm(Box::new(move || {
                    if let Some(window) = weak.upgrade() {
                        close(&window, id);
                    }
                }));
            }
        }
    });
}

/// Focuses the page `id` after the tool was invoked again.
pub(crate) fn focus_page(window: &LcmdWindow, id: &str) {
    let focus = window
        .inline_host_state()
        .try_borrow()
        .ok()
        .and_then(|state| {
            let top = state.pages.last()?;
            (top.id == id).then(|| (top.on_focus.clone(), top.content.clone()))
        });
    match focus {
        Some((Some(on_focus), _)) => on_focus(),
        Some((None, content)) => {
            content.child_focus(gtk::DirectionType::TabForward);
        }
        None => {}
    }
}

/// Closes the page `id` and every page above it. The focus goes back to the
/// page below, or to the panel that had it before the first page opened.
pub(crate) fn close(window: &LcmdWindow, id: &str) {
    loop {
        let top = {
            let Ok(mut state) = window.inline_host_state().try_borrow_mut() else {
                return;
            };
            if !state.pages.iter().any(|entry| entry.id == id) {
                return;
            }
            state.pages.pop()
        };
        let Some(entry) = top else { return };
        let done = entry.id == id;
        pop_one(window, &entry);
        if done {
            return;
        }
    }
}

fn pop_one(window: &LcmdWindow, entry: &Entry) {
    (entry.on_close)();
    if let Some(keys) = &entry.escape {
        entry.content.remove_controller(keys);
    }
    remove_page(window, &entry.content);
    let below = {
        let state = window.inline_host_state().borrow();
        state.pages.last().map(|below| {
            (
                below.on_focus.clone(),
                below.content.clone(),
                below.default_widget.clone(),
            )
        })
    };
    if let Some((on_focus, content, default_widget)) = below {
        window.set_default_widget(default_widget.as_ref());
        refresh(window);
        show_top(window);
        if let Some(on_focus) = on_focus {
            on_focus();
        } else {
            let previous = entry
                .previous_focus
                .as_ref()
                .and_then(glib::WeakRef::upgrade)
                .filter(|widget| is_within(widget, &content) && widget.is_mapped());
            match previous {
                Some(widget) if widget.grab_focus() => {}
                _ => {
                    content.child_focus(gtk::DirectionType::TabForward);
                }
            }
        }
        return;
    }
    // The last page: the panels are back.
    let chrome = window.inline_host_state().borrow_mut().chrome.take();
    if let Some(chrome) = chrome {
        window.header_bar().remove(&chrome.back);
        window
            .header_bar()
            .set_title_widget(Some(&gtk::Box::new(gtk::Orientation::Horizontal, 0)));
        window.header_bar().pack_start(window.toolbar_slot());
        window.remove_controller(&chrome.keys);
    }
    window.main_menu_button().set_sensitive(true);
    window.set_default_widget(entry.previous_default.as_ref());
    window.content_stack().set_visible_child_name("panels");
    window.restore_main_title();
    let previous = entry
        .previous_focus
        .as_ref()
        .and_then(glib::WeakRef::upgrade)
        .filter(|widget| in_panels(window, widget));
    match previous {
        Some(widget) if widget.is_mapped() && widget.grab_focus() => window.focus_on_cursor_row(),
        _ => window.focus_active_panel(),
    }
    // A closing dialog or popover may hand the focus elsewhere a moment later.
    let weak = window.downgrade();
    glib::idle_add_local_once(move || {
        let Some(window) = weak.upgrade() else { return };
        if any_active(&window) {
            return;
        }
        let focus = gtk::prelude::GtkWindowExt::focus(&window);
        if focus.is_none_or(|focus| !in_panels(&window, &focus)) {
            window.focus_active_panel();
        }
    });
}

/// Whether a tool opens inside the main window, from its setting.
pub(crate) fn inline_wanted(open_in: lcmd_core::ViewerOpenIn) -> bool {
    open_in == lcmd_core::ViewerOpenIn::WindowOverlay
}

/// Takes the content out of a window built from a UI file; the window itself
/// is not needed for an inline page.
pub(crate) fn take_content(window: &gtk::Window) -> Option<gtk::Widget> {
    let content = window.child()?;
    window.set_child(None::<&gtk::Widget>);
    window.destroy();
    Some(content)
}
