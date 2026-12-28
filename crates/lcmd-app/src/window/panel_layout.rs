use std::cell::RefCell;
use std::rc::Rc;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{Msg, Side};

use super::LcmdWindow;
use super::side_name;

impl LcmdWindow {
    pub(super) fn update_panel_bars(&self) {
        for side in [Side::Left, Side::Right] {
            self.panel(side).set_bars_visible(
                self.imp().status_visible.get(),
                self.imp().tabs_visible.get(),
            );
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn install_layout_actions(
        &self,
        config: &lcmd_core::Config,
        store: Rc<RefCell<Option<lcmd_core::ConfigStore>>>,
    ) {
        for (name, initial, widget) in [
            (
                "show-toolbar",
                config.appearance.show_toolbar,
                self.imp().toolbar_slot.clone().upcast::<gtk::Widget>(),
            ),
            (
                "show-button-bar",
                config.appearance.show_button_bar,
                self.imp().button_slot.clone().upcast::<gtk::Widget>(),
            ),
            (
                "show-command-line",
                config.appearance.show_command_line,
                self.imp().command_slot.clone().upcast::<gtk::Widget>(),
            ),
        ] {
            widget.set_visible(initial);
            let action = gio::SimpleAction::new_stateful(name, None, &initial.to_variant());
            let store = store.clone();
            let weak = self.downgrade();
            action.connect_activate(move |action, _| {
                let visible = !action
                    .state()
                    .and_then(|state| state.get::<bool>())
                    .unwrap_or_else(|| widget.is_visible());
                // The full-size shell keeps covering the bars; they return with the panels.
                let covered = name != "show-toolbar"
                    && weak
                        .upgrade()
                        .is_some_and(|window| window.shell_fullscreen());
                widget.set_visible(visible && !covered);
                action.set_state(&visible.to_variant());
                if let Some(window) = weak.upgrade() {
                    window.save_setting(
                        &store,
                        &format!("appearance.{name}").replace('-', "_"),
                        &visible.to_variant(),
                    );
                }
            });
            self.add_action(&action);
        }
        for (name, initial) in [
            ("show-status-bars", config.appearance.show_status_bars),
            ("show-tab-bars", config.appearance.show_tab_bars != "never"),
        ] {
            let action = gio::SimpleAction::new_stateful(name, None, &initial.to_variant());
            let store = store.clone();
            let weak = self.downgrade();
            action.connect_activate(move |action, _| {
                if let Some(window) = weak.upgrade() {
                    let cell = if name == "show-status-bars" {
                        &window.imp().status_visible
                    } else {
                        &window.imp().tabs_visible
                    };
                    let visible = !cell.get();
                    cell.set(visible);
                    window.update_panel_bars();
                    action.set_state(&visible.to_variant());
                    if name == "show-status-bars" {
                        window.save_setting(
                            &store,
                            "appearance.show_status_bars",
                            &visible.to_variant(),
                        );
                    } else {
                        let mode = if visible { "auto" } else { "never" };
                        for side in [Side::Left, Side::Right] {
                            window.panel(side).tab_bar().set_autohide(true);
                        }
                        window.save_setting(&store, "appearance.show_tab_bars", &mode.to_variant());
                    }
                }
            });
            self.add_action(&action);
        }
        // "Show only left/right" are two check items that exclude each other:
        // activating the checked one returns to both panels.
        for (name, side) in [
            ("show-only-left", Side::Left),
            ("show-only-right", Side::Right),
        ] {
            let action = gio::SimpleAction::new_stateful(
                name,
                None,
                &(config.layout.visible_panels == side_name(side)).to_variant(),
            );
            let weak = self.downgrade();
            action.connect_activate(move |_, _| {
                if let Some(window) = weak.upgrade() {
                    window.toggle_only_panel(side);
                }
            });
            self.add_action(&action);
        }
        let action = gio::SimpleAction::new_stateful(
            "layout-orientation",
            Some(glib::VariantTy::STRING),
            &config.layout.orientation.to_variant(),
        );
        let weak = self.downgrade();
        action.connect_activate(move |action, value| {
            let Some(orientation) = value.and_then(glib::Variant::str) else {
                eprintln!("Missing layout orientation");
                return;
            };
            if !matches!(orientation, "auto" | "horizontal" | "vertical") {
                eprintln!("Unknown layout orientation {orientation:?}");
                return;
            }
            if let Some(window) = weak.upgrade() {
                window.layout().set_orientation(orientation);
                action.set_state(&orientation.to_variant());
                window.save_setting(&store, "layout.orientation", &orientation.to_variant());
            }
        });
        self.add_action(&action);
    }

    /// Show both panels or only one (`"both"`, `"left"`, `"right"`), keep the
    /// menu check marks in sync, and move the focus to the visible panel when
    /// the active one was hidden.
    pub(crate) fn set_visible_panels(&self, mode: &str) {
        // A manual change wins over the automatic single-panel mode until the
        // window width crosses its limit again.
        let mut auto = self.imp().auto_panels.get();
        auto.manual_change();
        self.imp().auto_panels.set(auto);
        self.show_panels(mode);
    }

    /// Evaluate the automatic single-panel mode with the current width and
    /// settings; at startup, on a width change and when a setting changes.
    pub(crate) fn apply_auto_panels(&self) {
        let layout = self.config_snapshot().layout;
        let width = match self.imp().allocated_width.get() {
            0 => self.width(),
            width => width,
        };
        let mut auto = self.imp().auto_panels.get();
        let action = auto.evaluate(
            layout.auto_single_panel,
            width,
            layout.auto_single_panel_width,
            self.layout().configured_side().is_none(),
        );
        self.imp().auto_panels.set(auto);
        match action {
            lcmd_core::auto_panels::AutoPanelsAction::None => {}
            lcmd_core::auto_panels::AutoPanelsAction::HideInactive => {
                self.show_panels(side_name(self.active()));
            }
            lcmd_core::auto_panels::AutoPanelsAction::ShowBoth => self.show_panels("both"),
        }
    }

    pub(super) fn show_panels(&self, mode: &str) {
        self.layout().set_visible_panels(mode);
        self.sync_panel_visibility_actions();
        if let Some(side) = self.layout().configured_side() {
            if self.active() != side {
                self.dispatch(Msg::SwitchActiveTo(side));
            }
            self.focus_active_panel();
        }
    }

    /// Show only `side`, or return to both panels when it is already the only
    /// one shown; the choice is saved.
    pub(crate) fn toggle_only_panel(&self, side: Side) {
        let mode = if self.layout().configured_side() == Some(side) {
            "both"
        } else {
            side_name(side)
        };
        self.set_visible_panels(mode);
        if let Some(store) = self.imp().config_store.get() {
            self.save_setting(store, "layout.visible_panels", &mode.to_variant());
        }
    }

    /// After quick view closes: keep the active panel on the visible side.
    pub(crate) fn ensure_active_panel_visible(&self) {
        if let Some(side) = self.layout().shown_side()
            && self.active() != side
        {
            self.dispatch(Msg::SwitchActiveTo(side));
            self.focus_active_panel();
        }
    }

    pub(crate) fn sync_panel_visibility_actions(&self) {
        let configured = self.layout().configured_side();
        for (name, side) in [
            ("show-only-left", Side::Left),
            ("show-only-right", Side::Right),
        ] {
            if let Some(action) = self.lookup_action(name)
                && let Some(action) = action.downcast_ref::<gio::SimpleAction>()
            {
                action.set_state(&(configured == Some(side)).to_variant());
            }
        }
    }
}
