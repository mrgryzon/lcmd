//! The view remembered for each file type: the link between a viewer and the
//! configuration that all windows share.
//!
//! The viewer (F3) and Quick View remember apart. A choice is in the shared
//! configuration at once and written a moment later, so that no view waits
//! for the disk; that a remembered type was used only reorders the list, which
//! is written with the next change or when the application quits.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{ConfigStore, RememberedView, ViewPlace};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::i18n::{gettext, pgettext};
use crate::viewer::viewer_widget::ViewerMode;
use crate::window::LcmdWindow;

/// How long after a choice the file is written; further choices in that time
/// go with it.
const SAVE_DELAY: Duration = Duration::from_secs(1);

/// What is remembered for a file type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Recall {
    /// Views are not remembered (the setting is off).
    Off,
    Nothing,
    View(ViewerMode),
    /// The view of a plugin, by its name (`lcmd_core::plugin_viewer`).
    Plugin(String),
}

/// The memory of one place, as a viewer of `window` sees it.
#[derive(Clone)]
pub(crate) struct ViewMemory {
    window: glib::WeakRef<LcmdWindow>,
    place: ViewPlace,
}

fn recall_of(view: RememberedView) -> Recall {
    Recall::View(match view {
        RememberedView::Text => ViewerMode::Text,
        RememberedView::Formatted => ViewerMode::Formatted,
        RememberedView::Hex => ViewerMode::Hex,
        RememberedView::Preview => ViewerMode::Preview,
        RememberedView::Metadata => ViewerMode::Metadata,
        RememberedView::Plugin(key) => return Recall::Plugin(key),
    })
}

impl ViewMemory {
    pub(crate) fn new(window: &LcmdWindow, place: ViewPlace) -> Self {
        Self {
            window: window.downgrade(),
            place,
        }
    }

    pub(crate) fn recall(&self, key: &str) -> Recall {
        let Some(window) = self.window.upgrade() else {
            return Recall::Off;
        };
        let store = window.config_store();
        let mut store = store.borrow_mut();
        let Some(store) = store.as_mut() else {
            return Recall::Off;
        };
        if !store.config().viewer.remember_view {
            return Recall::Off;
        }
        store
            .config_mut()
            .view_memory
            .recall(self.place, key)
            .map_or(Recall::Nothing, recall_of)
    }

    /// The user chose `view` for a file of the type `key`; `normal` when it is
    /// the view the file opens with anyway.
    pub(crate) fn chosen(&self, key: &str, view: &RememberedView, normal: bool) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let shared = window.config_store();
        let changed = shared.borrow_mut().as_mut().is_some_and(|store| {
            store.config().viewer.remember_view
                && store
                    .config_mut()
                    .view_memory
                    .choose(self.place, key, view, normal)
        });
        if changed {
            save_later(&window, shared);
        }
    }
}

thread_local! {
    static SAVE_PENDING: Cell<bool> = const { Cell::new(false) };
}

fn save_later(window: &LcmdWindow, store: Rc<std::cell::RefCell<Option<ConfigStore>>>) {
    if SAVE_PENDING.replace(true) {
        return;
    }
    let window = window.downgrade();
    glib::timeout_add_local_once(SAVE_DELAY, move || {
        SAVE_PENDING.set(false);
        // No store: the application is quitting and has saved it.
        let result = store.borrow().as_ref().map(ConfigStore::save);
        if let (Some(Err(error)), Some(window)) = (result, window.upgrade()) {
            window.show_setting_error(&error.to_string());
        }
    });
}

/// The "forget" button of Preferences: nothing stays remembered, in either
/// place.
pub(crate) fn forget_all(window: &LcmdWindow) {
    let shared = window.config_store();
    let result = shared.borrow_mut().as_mut().map(|store| {
        store.config_mut().view_memory.clear();
        store.save()
    });
    match result {
        Some(Ok(())) => window.notify(crate::window::notice::Notice::new(gettext(
            "Remembered views forgotten",
        ))),
        Some(Err(error)) => window.show_setting_error(&error.to_string()),
        None => {}
    }
}

/// The row of Preferences with that button, under the switch.
pub(crate) fn forget_row(window: &LcmdWindow) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(gettext("Remembered views"))
        .subtitle(gettext(
            "Forget the views chosen for all file types, in the viewer and in the quick view.",
        ))
        .build();
    // Translators: button that forgets all remembered views.
    let button = gtk::Button::with_label(&pgettext("button", "Forget all"));
    button.set_widget_name("viewer-forget-views");
    button.set_valign(gtk::Align::Center);
    let weak = window.downgrade();
    button.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            forget_all(&window);
        }
    });
    row.add_suffix(&button);
    row.set_activatable_widget(Some(&button));
    row
}
