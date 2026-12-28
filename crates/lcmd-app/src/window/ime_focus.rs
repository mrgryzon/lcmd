//! Works around a GTK bug on Windows: a dangling input-method message filter.
//!
//! GTK's Windows input-method context (`GtkIMContextIME`) registers a message
//! filter on the display when its text widget gets the keyboard focus and
//! removes it again on focus-out, but only if the widget can still name its
//! surface at that moment. When a container holding the focused text widget is
//! unparented (a dialog closes, rows are rebuilt), GTK unrealizes the subtree
//! first and moves the focus away only afterwards: the focus-out then finds no
//! surface, the filter stays registered, and once the widget is finalized every
//! later window message runs the filter on freed memory —
//! `gtk_im_context_ime_message_filter: assertion 'GTK_IS_IM_CONTEXT_IME (data)'
//! failed` criticals and an access violation.
//!
//! [`install`] watches the focus widget of every toplevel: when a focused text
//! widget is unmapped (which GTK does right before it unrealizes it) while it
//! still holds the focus, the focus is taken off it, so the focus-out reaches
//! the input-method context while the widget still has its surface. GTK would
//! clear that focus a moment later anyway, so nothing else changes. On other
//! platforms [`install`] does nothing.
//!
//! It covers `gtk::Text` (entries, search and spin buttons) and
//! `gtk::TextView`; a custom widget with its own input-method context (the
//! built-in terminal view) ends the focus in its own `unrealize`.
//!
//! The focus can also be on another widget while a text widget's context is
//! active: a search entry with a key capture widget (the list it filters)
//! gives its context to a key controller on that widget, and GTK focuses the
//! context while anything inside has the focus. When such a list goes away
//! with the focus in it, the contexts of the controllers around the focus get
//! their focus-out directly. The focus itself stays, so that a list which only
//! rebuilds its rows keeps its place.

#[cfg(windows)]
mod imp {
    use std::cell::{Cell, RefCell};

    use gtk::prelude::*;
    use gtk::{gio, glib};

    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
        /// Toplevels whose focus widget is already watched.
        static WATCHED: RefCell<Vec<glib::WeakRef<gtk::Window>>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn install() {
        if INSTALLED.with(|installed| installed.replace(true)) {
            return;
        }
        let toplevels = gtk::Window::toplevels();
        watch_new(&toplevels);
        toplevels.connect_items_changed(|model, _, _, added| {
            if added > 0 {
                watch_new(model);
            }
        });
    }

    fn watch_new(toplevels: &gio::ListModel) {
        WATCHED.with(|watched| {
            let mut watched = watched.borrow_mut();
            watched.retain(|weak| weak.upgrade().is_some());
            for window in (0..toplevels.n_items())
                .filter_map(|index| toplevels.item(index).and_downcast::<gtk::Window>())
            {
                if watched
                    .iter()
                    .any(|weak| weak.upgrade().as_ref() == Some(&window))
                {
                    continue;
                }
                watched.push(window.downgrade());
                watch(&window);
            }
        });
    }

    /// Keeps an `unmap` handler on the window's focus widget while it is a
    /// widget with an input-method context.
    fn watch(window: &gtk::Window) {
        let current: RefCell<Option<(glib::WeakRef<gtk::Widget>, glib::SignalHandlerId)>> =
            RefCell::new(None);
        let follow = move |window: &gtk::Window| {
            let previous = current.borrow_mut().take();
            if let Some((widget, handler)) = previous
                && let Some(widget) = widget.upgrade()
            {
                widget.disconnect(handler);
            }
            let Some(focus) = GtkWindowExt::focus(window) else {
                return;
            };
            if !(focus.is::<gtk::Text>() || focus.is::<gtk::TextView>()) {
                let contexts = captured_contexts(&focus);
                if contexts.is_empty() {
                    return;
                }
                let handler = focus.connect_unmap(move |widget| {
                    note(&format!(
                        "focused {} unmapped, ending the input method of its search entry",
                        crate::diagnostics::describe(widget)
                    ));
                    for context in contexts.iter().filter_map(glib::WeakRef::upgrade) {
                        context.focus_out();
                    }
                });
                *current.borrow_mut() = Some((focus.downgrade(), handler));
                return;
            }
            // The window is named here, not asked of the widget: while GTK
            // unparents a subtree the widget may already have lost its root
            // when it is unmapped, and the focus would stay on it.
            let window = window.downgrade();
            let handler = focus.connect_unmap(move |widget| {
                let Some(window) = window.upgrade() else {
                    return;
                };
                if GtkWindowExt::focus(&window).as_ref() == Some(widget) {
                    note(&format!(
                        "focused {} unmapped, unfocusing it",
                        crate::diagnostics::describe(widget)
                    ));
                    GtkWindowExt::set_focus(&window, None::<&gtk::Widget>);
                }
            });
            *current.borrow_mut() = Some((focus.downgrade(), handler));
        };
        follow(window);
        window.connect_focus_widget_notify(follow);
    }

    /// The input-method contexts of the key controllers on `focus` and around
    /// it: GTK gave them the focus together with the widget.
    fn captured_contexts(focus: &gtk::Widget) -> Vec<glib::WeakRef<gtk::IMContext>> {
        std::iter::successors(Some(focus.clone()), WidgetExt::parent)
            .flat_map(|widget| {
                widget
                    .observe_controllers()
                    .iter::<glib::Object>()
                    .filter_map(Result::ok)
                    .collect::<Vec<_>>()
            })
            .filter_map(|controller| {
                let keys = controller.downcast::<gtk::EventControllerKey>().ok()?;
                Some(keys.im_context()?.downgrade())
            })
            .collect()
    }

    /// Always in the diagnostic breadcrumbs; on the terminal only on request.
    fn note(message: &str) {
        crate::diagnostics::breadcrumb(lcmd_core::diagnostics::Kind::Focus, message);
        if std::env::var_os("LCMD_IME_DEBUG").is_some() {
            eprintln!("lcmd: {message}");
        }
    }
}

/// Installs the workaround (once per process; a no-op outside Windows).
pub(crate) fn install() {
    #[cfg(windows)]
    imp::install();
}
