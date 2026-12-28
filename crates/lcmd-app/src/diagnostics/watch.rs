//! Notes windows and dialogs that open and close and the focus moving
//! between text widgets, by type name only.
//!
//! Window and dialog titles, labels and text are never read: they may hold
//! file names.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};
use lcmd_core::diagnostics::Kind;
use libadwaita as adw;
use libadwaita::prelude::*;

thread_local! {
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
    /// Toplevels that are watched already, with the model of their dialogs
    /// (a model that nothing holds is freed, and its signal never comes).
    static WATCHED: RefCell<Vec<(glib::WeakRef<gtk::Window>, Option<gio::ListModel>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Starts noting the toplevel windows, the dialogs inside them and the focus
/// of text widgets, for every window now and later. Once per process.
pub(crate) fn watch_windows() {
    if INSTALLED.with(|installed| installed.replace(true)) {
        return;
    }
    let toplevels = gtk::Window::toplevels();
    track(&toplevels, Kind::Window, |item| {
        // A window is in the list while it is still being constructed (its
        // own classes are not initialised yet): look at it a moment later.
        if let Some(window) = item.downcast_ref::<gtk::Window>() {
            let window = window.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(window) = window.upgrade() {
                    watch_window(&window);
                }
            });
        }
    });
}

/// Notes the items of `model` coming and going (by type name) and calls
/// `added` for each one that is there or comes.
fn track(model: &gio::ListModel, kind: Kind, added: impl Fn(&glib::Object) + 'static) {
    let names: Rc<RefCell<Vec<String>>> = Rc::default();
    let sync = {
        let names = names.clone();
        move |model: &gio::ListModel, position: u32, removed: u32, count: u32, announce: bool| {
            let mut names = names.borrow_mut();
            let position = (position as usize).min(names.len());
            let end = (position + removed as usize).min(names.len());
            let gone: Vec<String> = names.drain(position..end).collect();
            if announce {
                for name in gone {
                    super::breadcrumb(kind, &format!("closed {name}"));
                }
            }
            for index in position..position + count as usize {
                let Some(item) = u32::try_from(index)
                    .ok()
                    .and_then(|index| model.item(index))
                else {
                    continue;
                };
                let name = item.type_().name().to_owned();
                if announce {
                    super::breadcrumb(kind, &format!("opened {name}"));
                }
                let at = index.min(names.len());
                names.insert(at, name);
                added(&item);
            }
        }
    };
    sync(model, 0, 0, model.n_items(), false);
    model.connect_items_changed(move |model, position, removed, count| {
        sync(model, position, removed, count, true);
    });
}

fn watch_window(window: &gtk::Window) {
    let known = WATCHED.with(|watched| {
        let mut watched = watched.borrow_mut();
        watched.retain(|(weak, _)| weak.upgrade().is_some());
        watched
            .iter()
            .any(|(weak, _)| weak.upgrade().as_ref() == Some(window))
    });
    if known {
        return;
    }
    // Dialogs that libadwaita shows inside the window.
    let dialogs = if let Some(window) = window.downcast_ref::<adw::ApplicationWindow>() {
        Some(window.dialogs())
    } else {
        window
            .downcast_ref::<adw::Window>()
            .map(adw::prelude::AdwWindowExt::dialogs)
    };
    if let Some(dialogs) = &dialogs {
        track(dialogs, Kind::Dialog, |_| {});
    }
    WATCHED.with(|watched| watched.borrow_mut().push((window.downgrade(), dialogs)));
    // Focus moving into or out of a text widget.
    let previous: RefCell<Option<glib::WeakRef<gtk::Widget>>> = RefCell::new(None);
    window.connect_focus_widget_notify(move |window| {
        let current = GtkWindowExt::focus(window);
        let before = previous.borrow().as_ref().and_then(glib::WeakRef::upgrade);
        let is_text = |widget: &Option<gtk::Widget>| widget.as_ref().is_some_and(is_text_widget);
        if is_text(&before) || is_text(&current) {
            super::breadcrumb(
                Kind::Focus,
                &format!(
                    "from {} to {}",
                    before
                        .as_ref()
                        .map_or_else(|| "nothing".to_owned(), describe),
                    current
                        .as_ref()
                        .map_or_else(|| "nothing".to_owned(), describe),
                ),
            );
        }
        *previous.borrow_mut() = current.as_ref().map(ObjectExt::downgrade);
    });
}

/// Entries, search and spin buttons (`GtkText` inside) and text views.
fn is_text_widget(widget: &gtk::Widget) -> bool {
    widget.is::<gtk::Text>() || widget.is::<gtk::TextView>()
}

/// The widget's type and those of its first ancestors, `A < B < C`.
pub(crate) fn describe(widget: &gtk::Widget) -> String {
    let mut names = Vec::new();
    let mut next = Some(widget.clone());
    while let Some(current) = next {
        names.push(current.type_().name().to_owned());
        if names.len() == 5 {
            names.push("...".to_owned());
            break;
        }
        next = current.parent();
    }
    names.join(" < ")
}
