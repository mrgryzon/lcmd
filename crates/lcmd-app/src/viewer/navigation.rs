//! Next and previous file in the viewer and in Quick View.
//!
//! The order, the skipping of folders and the marked-files rule are
//! `lcmd_core::viewer::navigation`; this file holds the keys (the commands
//! `viewer.next-file` and `viewer.previous-file`, configurable like all
//! shortcuts) and the toolbar controls. The key of `viewer.toggle-formatted`
//! (the Formatted view) is looked up here too.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;

use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

pub(crate) const NEXT_ID: &str = "viewer.next-file";
pub(crate) const PREVIOUS_ID: &str = "viewer.previous-file";
pub(crate) const TOGGLE_FORMATTED_ID: &str = "viewer.toggle-formatted";
pub(crate) const FULL_SCREEN_ID: &str = "viewer.full-screen";

/// How long the "first file" / "last file" notice stays in the toolbar.
const NOTICE_TIME: Duration = Duration::from_secs(3);

/// Whether the key event is the accelerator `accelerator` (GTK syntax).
pub(crate) fn accelerator_matches(
    accelerator: &str,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> bool {
    let Some((wanted, wanted_modifiers)) = gtk::accelerator_parse(accelerator) else {
        return false;
    };
    let mask = gtk::accelerator_get_default_mod_mask();
    key.to_lower() == wanted.to_lower() && modifiers & mask == wanted_modifiers & mask
}

/// The direction (`true`: next) the user asked for with this key event, by
/// the effective shortcuts of the two commands.
pub(crate) fn step_for_key(
    window: &LcmdWindow,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> Option<bool> {
    let configured = window.keymap_bindings();
    [(NEXT_ID, true), (PREVIOUS_ID, false)]
        .into_iter()
        .find(|(id, _)| {
            lcmd_app::command_surfaces::shortcut_only_bindings(id, &configured)
                .iter()
                .any(|accelerator| accelerator_matches(accelerator, key, modifiers))
        })
        .map(|(_, forward)| forward)
}

/// Whether the key event is a binding of the command that switches between the
/// Formatted and the Text view (`viewer.toggle-formatted`).
pub(crate) fn is_toggle_formatted_key(
    window: &LcmdWindow,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> bool {
    lcmd_app::command_surfaces::shortcut_only_bindings(
        TOGGLE_FORMATTED_ID,
        &window.keymap_bindings(),
    )
    .iter()
    .any(|accelerator| accelerator_matches(accelerator, key, modifiers))
}

/// Whether the key event is a binding of "Full screen in viewer".
pub(crate) fn is_full_screen_key(
    window: &LcmdWindow,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> bool {
    lcmd_app::command_surfaces::shortcut_only_bindings(FULL_SCREEN_ID, &window.keymap_bindings())
        .iter()
        .any(|accelerator| accelerator_matches(accelerator, key, modifiers))
}

/// The first binding of "Full screen in viewer", for the menu of an image.
pub(crate) fn full_screen_accel(window: &LcmdWindow) -> Option<String> {
    lcmd_app::command_surfaces::shortcut_only_bindings(FULL_SCREEN_ID, &window.keymap_bindings())
        .into_iter()
        .next()
}

/// The tooltip of the full-screen button: "Full screen (F11)".
pub(crate) fn full_screen_tooltip(window: &LcmdWindow) -> String {
    tooltip(
        window,
        FULL_SCREEN_ID,
        gettext("Full screen"),
        // Translators: tooltip of a button; {shortcut} is its keyboard shortcut, such as "F11".
        gettext("Full screen ({shortcut})"),
    )
}

/// The tooltip of the Formatted button: "Formatted view (5)".
pub(crate) fn formatted_tooltip(window: &LcmdWindow) -> String {
    tooltip(
        window,
        TOGGLE_FORMATTED_ID,
        gettext("Formatted view"),
        // Translators: tooltip of a button; {shortcut} is its keyboard shortcut, such as "5".
        gettext("Formatted view ({shortcut})"),
    )
}

/// "Next file (N)": the title with the primary shortcut, when there is one.
fn tooltip(window: &LcmdWindow, id: &str, title: String, with_key: String) -> String {
    lcmd_app::command_surfaces::shortcut_only_bindings(id, &window.keymap_bindings())
        .first()
        .and_then(|accelerator| gtk::accelerator_parse(accelerator.as_str()))
        .map_or(title, |(key, modifiers)| {
            let label = gtk::accelerator_get_label(key, modifiers);
            with_key.fill(&[("shortcut", &label)])
        })
}

/// The Previous and Next buttons of a viewer's toolbar, with a short notice
/// beside them ("This is the last file").
pub(crate) struct NavControls {
    root: gtk::Box,
    previous: gtk::Button,
    next: gtk::Button,
    notice: gtk::Label,
    /// Counts the notices, so that an older one's timer does not hide a newer one.
    shown: Rc<Cell<u32>>,
}

impl NavControls {
    /// `step(forward)` runs when a button is clicked.
    pub(crate) fn new(window: &LcmdWindow, step: impl Fn(bool) + 'static) -> Rc<Self> {
        let step: Rc<dyn Fn(bool)> = Rc::new(step);
        let button = |icon: &str, name: &str, label: String| {
            let button = gtk::Button::from_icon_name(icon);
            button.set_widget_name(name);
            button.add_css_class("flat");
            button.update_property(&[gtk::accessible::Property::Label(&label)]);
            button
        };
        let previous = button(
            "go-previous-symbolic",
            "viewer-previous-file",
            gettext("Previous file"),
        );
        previous.set_tooltip_text(Some(&tooltip(
            window,
            PREVIOUS_ID,
            gettext("Previous file"),
            // Translators: tooltip of a button; {shortcut} is its keyboard shortcut, such as "P".
            gettext("Previous file ({shortcut})"),
        )));
        let next = button("go-next-symbolic", "viewer-next-file", gettext("Next file"));
        next.set_tooltip_text(Some(&tooltip(
            window,
            NEXT_ID,
            gettext("Next file"),
            // Translators: tooltip of a button; {shortcut} is its keyboard shortcut, such as "N".
            gettext("Next file ({shortcut})"),
        )));
        let group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        group.add_css_class("linked");
        group.append(&previous);
        group.append(&next);
        let notice = gtk::Label::new(None);
        notice.set_widget_name("viewer-file-notice");
        notice.add_css_class("dim-label");
        notice.set_ellipsize(gtk::pango::EllipsizeMode::End);
        notice.set_visible(false);
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        root.append(&group);
        root.append(&notice);
        for (button, forward) in [(&previous, false), (&next, true)] {
            let step = step.clone();
            button.connect_clicked(move |_| step(forward));
        }
        Rc::new(Self {
            root,
            previous,
            next,
            notice,
            shown: Rc::new(Cell::new(0)),
        })
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Dims the button of a direction that has no file.
    pub(crate) fn set_available(&self, previous: bool, next: bool) {
        self.previous.set_sensitive(previous);
        self.next.set_sensitive(next);
    }

    /// Says briefly (also to screen readers) that there is no file that way.
    pub(crate) fn say_no_file(&self, forward: bool) {
        let text = if forward {
            gettext("This is the last file")
        } else {
            gettext("This is the first file")
        };
        self.notice.set_text(&text);
        self.notice.set_visible(true);
        crate::a11y::announce(&self.notice, &text);
        let number = self.shown.get().wrapping_add(1);
        self.shown.set(number);
        let (weak, shown) = (self.notice.downgrade(), self.shown.clone());
        glib::timeout_add_local_once(NOTICE_TIME, move || {
            if let Some(notice) = weak.upgrade()
                && shown.get() == number
            {
                notice.set_visible(false);
            }
        });
    }
}
