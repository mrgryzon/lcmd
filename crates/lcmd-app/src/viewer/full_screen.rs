//! Full screen for the image of a viewer, in its own window or inside the
//! main window: the window goes full screen on a dark background without
//! header or status bar, the pointer hides while it rests, and leaving puts
//! the window back as it was. What the viewer widget itself hides is in
//! `viewer_widget::immersive`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use libadwaita as adw;

use crate::window::LcmdWindow;

/// How long the pointer rests before it is hidden.
const POINTER_TIME: Duration = Duration::from_secs(2);
const CLASS: &str = "viewer-full-screen";

/// Who ends the full screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeftBy {
    Viewer,
    /// The window already left it (a key or gesture of the desktop).
    Window,
}

/// The window as it was before.
#[derive(Clone, Copy)]
struct Before {
    fullscreen: bool,
    maximized: bool,
}

impl Before {
    /// Whether leaving asks the window to leave full screen. One that has left
    /// already is not asked again: on GNOME that makes the window as large as
    /// the screen instead of giving it its old size back.
    fn unfullscreen(self, left_by: LeftBy) -> bool {
        !self.fullscreen && left_by == LeftBy::Viewer
    }
}

pub(crate) struct FullScreen {
    window: glib::WeakRef<gtk::Window>,
    main: glib::WeakRef<LcmdWindow>,
    /// What holds the viewer in its window or page.
    container: gtk::Box,
    before: Cell<Option<Before>>,
    /// Hides or shows the parts of the viewer shown now.
    apply: Box<dyn Fn(bool)>,
    /// Hides the pointer when it runs out.
    timer: RefCell<Option<glib::SourceId>>,
    /// Where the pointer was last seen.
    pointer: Cell<(f64, f64)>,
    watch: RefCell<Option<glib::SignalHandlerId>>,
}

impl FullScreen {
    pub(crate) fn new(
        window: &gtk::Window,
        main: &glib::WeakRef<LcmdWindow>,
        container: &gtk::Box,
        apply: impl Fn(bool) + 'static,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            window: window.downgrade(),
            main: main.clone(),
            container: container.clone(),
            before: Cell::new(None),
            apply: Box::new(apply),
            timer: RefCell::new(None),
            pointer: Cell::new((-1.0, -1.0)),
            watch: RefCell::new(None),
        });
        // Left by other means (a window manager's own key).
        let weak = Rc::downgrade(&this);
        let watch = window.connect_fullscreened_notify(move |window| {
            if !window.is_fullscreen()
                && let Some(this) = weak.upgrade()
            {
                this.finish(LeftBy::Window);
            }
        });
        this.watch.replace(Some(watch));
        // Another page or the closing viewer takes its place.
        let weak = Rc::downgrade(&this);
        container.connect_unmap(move |_| {
            if let Some(this) = weak.upgrade()
                && !this.on_top_of_the_window()
            {
                this.leave();
            }
        });
        let motion = gtk::EventControllerMotion::new();
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&this);
        motion.connect_motion(move |_, x, y| {
            // GTK also reports motion when only the content under it changes.
            if let Some(this) = weak.upgrade()
                && this.pointer.replace((x, y)) != (x, y)
                && this.is_active()
            {
                this.show_pointer_for_a_moment();
            }
        });
        container.add_controller(motion);
        this
    }

    pub(crate) fn is_active(&self) -> bool {
        self.before.get().is_some()
    }

    /// The main window when it is the one that goes full screen.
    fn inline(&self) -> Option<LcmdWindow> {
        let window = self.window.upgrade()?.downcast::<LcmdWindow>().ok()?;
        (self.main.upgrade().as_ref() == Some(&window)).then_some(window)
    }

    /// Whether the viewer is still the page the main window shows. It is
    /// unmapped for a moment all the same when the layout of the window
    /// changes: a narrow window becomes a wide one by going full screen.
    fn on_top_of_the_window(&self) -> bool {
        self.inline()
            .is_some_and(|main| crate::window::inline_host::top_id(&main) == Some("viewer"))
    }

    fn set_header_shown(window: &LcmdWindow, shown: bool) {
        if let Some(view) = window
            .header_bar()
            .ancestor(adw::ToolbarView::static_type())
            .and_downcast::<adw::ToolbarView>()
        {
            view.set_reveal_top_bars(shown);
        }
    }

    pub(crate) fn enter(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if self.is_active() {
            return;
        }
        let before = Before {
            fullscreen: window.is_fullscreen(),
            maximized: window.is_maximized(),
        };
        self.before.set(Some(before));
        if let Some(main) = self.inline() {
            crate::window::window_state::set_viewer_full_screen(
                &main,
                Some(before.fullscreen || before.maximized),
            );
            Self::set_header_shown(&main, false);
        }
        self.container.add_css_class(CLASS);
        self.container.set_focusable(true);
        (self.apply)(true);
        window.fullscreen();
        self.show_pointer_for_a_moment();
    }

    pub(crate) fn leave(&self) {
        self.finish(LeftBy::Viewer);
    }

    fn finish(&self, left_by: LeftBy) {
        let Some(before) = self.before.take() else {
            return;
        };
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        self.container.set_cursor(None);
        self.container.remove_css_class(CLASS);
        self.container.set_focusable(false);
        if let Some(main) = self.inline() {
            Self::set_header_shown(&main, true);
            crate::window::window_state::set_viewer_full_screen(&main, None);
        }
        if let Some(window) = self.window.upgrade() {
            if before.unfullscreen(left_by) {
                window.unfullscreen();
            }
            if before.maximized {
                window.maximize();
            }
        }
        (self.apply)(false);
    }

    /// Leaves and lets go of the window, when the viewer closes.
    pub(crate) fn dispose(&self) {
        self.leave();
        if let (Some(watch), Some(window)) = (self.watch.take(), self.window.upgrade()) {
            window.disconnect(watch);
        }
    }

    fn show_pointer_for_a_moment(self: &Rc<Self>) {
        self.container.set_cursor(None);
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        let weak = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(POINTER_TIME, move || {
            if let Some(this) = weak.upgrade() {
                // The source is gone once it has run.
                this.timer.take();
                this.container.set_cursor_from_name(Some("none"));
            }
        });
        self.timer.replace(Some(timer));
    }
}

#[cfg(test)]
mod tests {
    use super::{Before, LeftBy};

    #[test]
    fn a_window_that_left_full_screen_itself_is_not_asked_to_leave_again() {
        let normal = Before {
            fullscreen: false,
            maximized: false,
        };
        assert!(normal.unfullscreen(LeftBy::Viewer));
        assert!(!normal.unfullscreen(LeftBy::Window));
        let was_full = Before {
            fullscreen: true,
            maximized: false,
        };
        assert!(!was_full.unfullscreen(LeftBy::Viewer));
    }
}
