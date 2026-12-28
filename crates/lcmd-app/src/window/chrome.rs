use std::rc::Rc;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::Side;
use libadwaita as adw;

use super::Controller;
use super::LcmdWindow;
use super::ThumbnailSizeChange;
use super::WindowOptions;
use super::first_focusable_item;
use crate::i18n::gettext;

impl LcmdWindow {
    /// Create the layout controller (migrating the legacy single-panel
    /// setting) and its actions; returns the active side, which is never a
    /// hidden panel.
    pub(super) fn install_layout(&self, options: &WindowOptions, initial_active: Side) -> Side {
        let mut layout_config = options.config.layout.clone();
        let migrated = layout_config.migrate_single_panel(initial_active);
        let layout = crate::window::layout_controller::LayoutController::install(
            self,
            &self.imp().panels,
            layout_config.clone(),
        );
        layout.set_visible_panels(&layout_config.visible_panels);
        let weak = self.downgrade();
        layout.connect_narrow(move || {
            if let Some(window) = weak.upgrade() {
                crate::window::inline_host::refresh(&window);
            }
        });
        // The active panel is never the hidden one.
        let initial_active = layout.configured_side().unwrap_or(initial_active);
        self.imp().layout.set(layout).ok();
        let mut action_config = options.config.clone();
        action_config.layout = layout_config.clone();
        self.install_layout_actions(&action_config, options.config_store.clone());
        if migrated {
            self.save_setting(
                &options.config_store,
                "layout.visible_panels",
                &layout_config.visible_panels.to_variant(),
            );
        }
        initial_active
    }

    pub(super) fn controller(&self) -> &Rc<Controller> {
        self.imp().controller.get().unwrap()
    }
    pub fn layout(&self) -> &Rc<crate::window::layout_controller::LayoutController> {
        // The layout is installed before actions or dispatch can access it.
        self.imp().layout.get().expect("layout is installed")
    }

    pub fn button_bar_visible(&self) -> bool {
        self.imp().button_slot.is_visible()
    }

    pub fn panels_orientation(&self) -> gtk::Orientation {
        self.imp().panels.orientation()
    }

    /// The overlay hosting transient in-window popups such as the command palette.
    pub(crate) fn palette_overlay(&self) -> gtk::Overlay {
        self.imp().palette_overlay.get()
    }

    /// Opens the main menu from the keyboard with its first item focused.
    ///
    /// `popup` may already move the focus into the popover (GTK versions
    /// differ), so a `child_focus(TabForward)` afterwards would step past the
    /// first item onto the second ("Mark"). The first focusable item of the
    /// visible page is therefore focused explicitly.
    pub fn show_main_menu(&self) {
        let button = &self.imp().main_menu_button;
        button.popup();
        if let Some(popover) = button.popover() {
            if let Some(first) = first_focusable_item(popover.upcast_ref()) {
                first.grab_focus();
            } else {
                popover.child_focus(gtk::DirectionType::TabForward);
            }
        }
    }

    /// An in-window dialog (`AdwDialog`) or the quick tour is showing. It is
    /// modal: the window's own capture-phase key handling (shortcuts, quick
    /// search) must leave every key to it (the checks on this stay as a safeguard: Tab, Delete or a
    /// typed letter must never reach the panel underneath).
    pub(crate) fn dialog_is_open(&self) -> bool {
        adw::prelude::AdwApplicationWindowExt::visible_dialog(self).is_some()
            || crate::window::quick_tour::current(self).is_some()
    }

    pub fn main_menu_has_focus(&self) -> bool {
        self.imp()
            .main_menu_button
            .popover()
            .is_some_and(|popover| {
                popover.is_visible()
                    && gtk::prelude::GtkWindowExt::focus(self)
                        .is_some_and(|focus| focus.is_ancestor(&popover))
            })
    }

    pub(crate) fn show_setting_error(&self, message: &str) {
        self.notify(crate::window::notice::Notice::new(message));
    }

    pub(crate) fn replace_shortcut_controller(&self, controller: gtk::ShortcutController) {
        if let Some(previous) = self
            .imp()
            .shortcut_controller
            .borrow_mut()
            .replace(controller.clone())
        {
            self.remove_controller(&previous);
        }
        self.add_controller(controller);
        // GTK runs a widget's controllers last added first: the panel key
        // router must see the keys before the shortcuts (Enter on a page
        // button, Left and Right), so it is added again after them.
        if let Some(router) = self.imp().key_router.borrow().as_ref() {
            self.remove_controller(router);
            self.add_controller(router.clone());
        }
    }

    /// Whether one of the window's shortcuts is bound to exactly the key of
    /// `event` (a binding the user gave Left or Right wins over the panel key
    /// router, which runs first).
    pub(crate) fn shortcut_matches(&self, event: &gtk::gdk::Event) -> bool {
        let Some(controller) = self.imp().shortcut_controller.borrow().clone() else {
            return false;
        };
        (0..controller.n_items())
            .filter_map(|index| controller.item(index).and_downcast::<gtk::Shortcut>())
            .filter_map(|shortcut| shortcut.trigger())
            .any(|trigger| trigger.trigger(event, false) == gtk::gdk::KeyMatch::Exact)
    }

    pub(crate) fn quick_search_installed(&self) -> bool {
        self.imp().quick_search_installed.get()
    }

    pub(crate) fn mark_quick_search_installed(&self) {
        self.imp().quick_search_installed.set(true);
    }

    /// The configured size format (`general.size_units`).
    #[allow(dead_code)]
    pub(crate) fn size_format(&self) -> lcmd_core::SizeFormat {
        self.config_snapshot().general.size_units
    }

    pub(crate) fn config_snapshot(&self) -> lcmd_core::Config {
        self.imp()
            .config_store
            .get()
            .and_then(|store| store.borrow().as_ref().map(|store| store.config().clone()))
            .unwrap_or_default()
    }

    /// The folder of the configuration files.
    pub(crate) fn config_dir(&self) -> Option<std::path::PathBuf> {
        let store = self.imp().config_store.get()?.borrow();
        store.as_ref().map(|store| store.dir().to_path_buf())
    }

    /// The keyboard bindings the user changed (command id to accelerators),
    /// without copying the rest of the configuration.
    pub(crate) fn keymap_bindings(&self) -> std::collections::BTreeMap<String, Vec<String>> {
        self.imp()
            .config_store
            .get()
            .and_then(|store| {
                store
                    .borrow()
                    .as_ref()
                    .map(|store| store.config().keymap.bindings.clone())
            })
            .unwrap_or_default()
    }

    /// The thumbnail size of the Thumbnails view in pixels
    /// (`appearance.thumbnail_size`), without copying the whole configuration:
    /// the grid asks for every tile it binds.
    pub(crate) fn thumbnail_size(&self) -> u32 {
        self.imp()
            .config_store
            .get()
            .and_then(|store| {
                store
                    .borrow()
                    .as_ref()
                    .map(|store| store.config().appearance.thumbnail_size())
            })
            .unwrap_or(lcmd_core::DEFAULT_THUMBNAIL_SIZE)
    }

    /// The thumbnail size commands: steps `appearance.thumbnail_size` (saved, so
    /// Preferences shows it and it survives a restart) while the active panel
    /// shows thumbnails; elsewhere they say where they work.
    pub(crate) fn change_thumbnail_size(&self, change: ThumbnailSizeChange) {
        if !self.panel(self.active()).is_thumbnail_mode() {
            self.notify(
                crate::window::notice::Notice::new(gettext(
                    "The thumbnail size can be changed in the Thumbnails view.",
                ))
                .timeout(3),
            );
            return;
        }
        let current = self.thumbnail_size();
        let new = match change {
            ThumbnailSizeChange::Larger => lcmd_core::step_thumbnail_size(current, true),
            ThumbnailSizeChange::Smaller => lcmd_core::step_thumbnail_size(current, false),
            ThumbnailSizeChange::Reset => Some(lcmd_core::DEFAULT_THUMBNAIL_SIZE),
        };
        // At the end of the list, or already the default: nothing to do.
        let Some(new) = new.filter(|new| *new != current) else {
            return;
        };
        if let Err(error) = self.save_config_setting("appearance.thumbnail_size", &new) {
            self.show_setting_error(&error);
        }
    }

    pub(crate) fn save_config_setting<T: serde::Serialize>(
        &self,
        key: &str,
        value: &T,
    ) -> Result<(), String> {
        let Some(store) = self.imp().config_store.get() else {
            return Err(gettext("Configuration store is unavailable"));
        };
        let mut store_guard = store.borrow_mut();
        let Some(store) = store_guard.as_mut() else {
            return Err(gettext("Configuration store is unavailable"));
        };
        store
            .set(key, value)
            .and_then(|()| store.save())
            .map_err(|error| error.to_string())?;
        drop(store_guard);
        self.apply_settings_update(key);
        Ok(())
    }
}
