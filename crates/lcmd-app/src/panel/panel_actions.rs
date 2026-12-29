use gio::prelude::*;
use lcmd_core::{Msg, Side, SortKey};

use crate::window::LcmdWindow;

fn sort_key(key: &SortKey) -> &'static str {
    match key {
        SortKey::Name => "name",
        SortKey::Ext => "ext",
        SortKey::Size => "size",
        SortKey::Date => "date",
        SortKey::Attrs => "attrs",
        // The sort menu has no entry for custom columns, the Git, Comment and Owner columns.
        SortKey::Git | SortKey::Comment | SortKey::Owner | SortKey::Custom(_) => "",
    }
}

impl LcmdWindow {
    pub(crate) fn install_panel_actions(&self) {
        for (prefix, side) in [("left", Side::Left), ("right", Side::Right)] {
            for (suffix, initial) in [("hidden", false), ("quick-view", false)] {
                let action = gio::SimpleAction::new_stateful(
                    &format!("{prefix}-{suffix}"),
                    None,
                    &initial.to_variant(),
                );
                let weak = self.downgrade();
                action.connect_activate(move |_, _| {
                    let Some(window) = weak.upgrade() else { return };
                    if suffix == "hidden" {
                        window.dispatch(Msg::TogglePanelHidden(side));
                    } else {
                        crate::viewer::viewer_integration::toggle_panel_quick_view(&window, side);
                    }
                });
                self.add_action(&action);
            }
            for (suffix, initial) in [
                ("view", "full"),
                ("sort", "name"),
                ("sort-order", "ascending"),
            ] {
                let action = gio::SimpleAction::new_stateful(
                    &format!("{prefix}-{suffix}"),
                    Some(glib::VariantTy::STRING),
                    &initial.to_variant(),
                );
                let weak = self.downgrade();
                action.connect_activate(move |_, target| {
                    let Some(window) = weak.upgrade() else { return };
                    let Some(target) = target.and_then(glib::Variant::str) else {
                        eprintln!("Missing {prefix}-{suffix} target");
                        return;
                    };
                    match (suffix, target) {
                        ("view", mode)
                            if !lcmd_core::is_custom_view(mode) || window.has_view_mode(mode) =>
                        {
                            window.dispatch(Msg::SetPanelViewMode {
                                side,
                                mode: target.to_owned(),
                            });
                        }
                        ("view", "custom") => window.custom_view_for(side),
                        ("sort", "name") => window.select_panel_sort_key(side, SortKey::Name),
                        ("sort", "ext") => window.select_panel_sort_key(side, SortKey::Ext),
                        ("sort", "size") => window.select_panel_sort_key(side, SortKey::Size),
                        ("sort", "date") => window.select_panel_sort_key(side, SortKey::Date),
                        ("sort-order", "ascending") => window.set_panel_sort_order(side, true),
                        ("sort-order", "descending") => window.set_panel_sort_order(side, false),
                        _ => eprintln!("Unknown {prefix}-{suffix} target {target:?}"),
                    }
                });
                self.add_action(&action);
            }
        }
        self.refresh_panel_actions();
    }

    pub(crate) fn refresh_panel_actions(&self) {
        let preview = crate::viewer::viewer_integration::quick_view_side(self);
        // Read under the borrow, set after it: a changed state can reach
        // handlers that dispatch (and the state used to be cloned here, which
        // copied every mark on every cursor move).
        let values: Vec<(String, glib::Variant)> = self.with_state(|state| {
            let mut values = Vec::with_capacity(10);
            for (prefix, side) in [("left", Side::Left), ("right", Side::Right)] {
                let tab = state.panel(side).active_tab();
                let view = tab.view_mode.as_str();
                for (suffix, value) in [
                    ("hidden", tab.filter.show_hidden.to_variant()),
                    ("quick-view", (preview == Some(side)).to_variant()),
                    ("view", view.to_variant()),
                    ("sort", sort_key(&tab.sort.key).to_variant()),
                    (
                        "sort-order",
                        if tab.sort.ascending {
                            "ascending"
                        } else {
                            "descending"
                        }
                        .to_variant(),
                    ),
                ] {
                    values.push((format!("{prefix}-{suffix}"), value));
                }
            }
            values
        });
        for (name, value) in values {
            if let Some(action) = self
                .lookup_action(&name)
                .and_then(|action| action.downcast::<gio::SimpleAction>().ok())
            {
                action.set_state(&value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::patience::PATIENCE;
    use glib::subclass::prelude::*;
    use gtk::prelude::*;
    use lcmd_core::{AppState, Config, ConfigStore, Location};
    use libadwaita as adw;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    fn activate(window: &LcmdWindow, action: &str, target: Option<&str>) {
        gio::prelude::ActionGroupExt::activate_action(
            window,
            action,
            target.map(ToVariant::to_variant).as_ref(),
        );
    }

    fn checked(window: &LcmdWindow, action: &str) -> glib::Variant {
        window.action_state(action).unwrap()
    }

    fn labels(window: &LcmdWindow) -> Vec<String> {
        let menu = window.imp().main_menu_button.menu_model().unwrap();
        (0..menu.n_items())
            .filter_map(|index| {
                menu.item_attribute_value(index, "label", None)
                    .and_then(|label| label.str().map(str::to_owned))
            })
            .collect()
    }

    /// Labels of the "Show only ..." items, found anywhere in the main menu.
    fn only_labels(model: &gio::MenuModel, found: &mut Vec<String>) {
        for index in 0..model.n_items() {
            if model
                .item_attribute_value(index, "only-side", None)
                .is_some()
                && let Some(label) = model.item_attribute_value(index, "label", None)
            {
                found.push(label.str().unwrap().to_owned());
            }
            for link in ["submenu", "section"] {
                if let Some(child) = model.item_link(index, link) {
                    only_labels(&child, found);
                }
            }
        }
    }

    fn show_only_labels(window: &LcmdWindow) -> Vec<String> {
        let mut found = Vec::new();
        only_labels(
            &window.imp().main_menu_button.menu_model().unwrap(),
            &mut found,
        );
        found
    }

    fn wait_until(predicate: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !predicate() && Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(predicate(), "timed out waiting for responsive layout");
    }

    #[test]
    #[ignore = "requires isolated X11 and a dedicated GTK thread"]
    #[allow(clippy::too_many_lines)]
    fn panel_menus_target_tabs_and_track_actual_orientation() {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.panelmenutest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::current_dir()
            .unwrap()
            .join(format!("target/panel-menu-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(".hidden"), "hidden").unwrap();
        // Only the hidden attribute hides a file on Windows.
        #[cfg(windows)]
        assert!(
            std::process::Command::new("attrib")
                .arg("+h")
                .arg(directory.join(".hidden"))
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(directory.join("visible"), "visible").unwrap();
        let store = ConfigStore::open(Some(&directory)).unwrap();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&directory), Location::local(&directory)),
            crate::window::WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: Config::default(),
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_view_modes(vec![lcmd_core::ViewModeConfig {
            id: "test-custom".into(),
            ..lcmd_core::ViewModeConfig::default()
        }]);
        window.present();
        wait_until(|| !window.is_loading());
        let initial = window.state_snapshot();
        for (prefix, side) in [("left", Side::Left), ("right", Side::Right)] {
            window.dispatch(Msg::SwitchActiveTo(side.other()));
            let other = window
                .state_snapshot()
                .panel(side.other())
                .active_tab()
                .clone();
            activate(&window, &format!("{prefix}-hidden"), None);
            assert_eq!(window.active(), side.other());
            assert_eq!(
                checked(&window, &format!("{prefix}-hidden")),
                (!initial.panel(side).active_tab().filter.show_hidden).to_variant()
            );
            assert_eq!(
                window
                    .panel(side)
                    .entries()
                    .iter()
                    .any(|entry| entry.name == ".hidden"),
                !initial.panel(side).active_tab().filter.show_hidden
            );
            assert_eq!(
                window
                    .state_snapshot()
                    .panel(side.other())
                    .active_tab()
                    .view_mode,
                other.view_mode
            );
            for view in ["brief", "full", "thumbnails", "miller", "custom"] {
                activate(&window, &format!("{prefix}-view"), Some(view));
                assert_eq!(window.active(), side.other());
                // The "Custom view" item shows the first custom view, whose
                // own menu item is then the checked one.
                let shown = if view == "custom" {
                    "test-custom"
                } else {
                    view
                };
                assert_eq!(
                    checked(&window, &format!("{prefix}-view")),
                    shown.to_variant()
                );
                assert_eq!(window.tab_settings(side).1, shown);
            }
            for key in ["ext", "size", "date", "name"] {
                activate(&window, &format!("{prefix}-sort"), Some(key));
                assert_eq!(
                    checked(&window, &format!("{prefix}-sort")),
                    key.to_variant()
                );
                assert!(window.tab_settings(side).0.ascending);
                assert_eq!(
                    checked(&window, &format!("{prefix}-sort-order")),
                    "ascending".to_variant()
                );
                // Re-selecting the active column from the menu keeps the order.
                activate(&window, &format!("{prefix}-sort"), Some(key));
                assert!(window.tab_settings(side).0.ascending);
                activate(&window, &format!("{prefix}-sort-order"), Some("descending"));
                assert!(!window.tab_settings(side).0.ascending);
                assert_eq!(
                    checked(&window, &format!("{prefix}-sort-order")),
                    "descending".to_variant()
                );
                assert_eq!(
                    checked(&window, &format!("{prefix}-sort")),
                    key.to_variant()
                );
                // The shortcut path toggles and the action state follows.
                window.sort_panel_by(side, window.tab_settings(side).0.key);
                assert!(window.tab_settings(side).0.ascending);
                assert_eq!(
                    checked(&window, &format!("{prefix}-sort-order")),
                    "ascending".to_variant()
                );
                assert_eq!(window.active(), side.other());
            }
            let after = window.state_snapshot();
            assert_eq!(
                after.panel(side.other()).active_tab().view_mode,
                other.view_mode
            );
            assert_eq!(after.panel(side.other()).active_tab().sort, other.sort);
            assert_eq!(
                after.panel(side.other()).active_tab().filter.show_hidden,
                other.filter.show_hidden
            );
            let before = window.state_snapshot();
            activate(&window, &format!("{prefix}-view"), Some("invalid"));
            activate(&window, &format!("{prefix}-sort"), Some("invalid"));
            activate(&window, &format!("{prefix}-sort-order"), Some("invalid"));
            assert_eq!(
                window.tab_settings(side).1,
                before.panel(side).active_tab().view_mode
            );
            assert_eq!(
                window.tab_settings(side).0,
                before.panel(side).active_tab().sort
            );
            activate(&window, &format!("{prefix}-quick-view"), None);
            assert_eq!(
                crate::viewer::viewer_integration::quick_view_side(&window),
                Some(side)
            );
            window.dispatch(Msg::SwitchActiveTo(side));
            assert_eq!(
                crate::viewer::viewer_integration::quick_view_side(&window),
                Some(side)
            );
            assert_eq!(
                checked(&window, &format!("{prefix}-quick-view")),
                true.to_variant()
            );
            assert_eq!(
                checked(
                    &window,
                    &format!(
                        "{}-quick-view",
                        if prefix == "left" { "right" } else { "left" }
                    )
                ),
                false.to_variant()
            );
            activate(&window, &format!("{prefix}-quick-view"), None);
            assert_eq!(
                crate::viewer::viewer_integration::quick_view_side(&window),
                None
            );
        }
        window.dispatch(Msg::SwitchActiveTo(Side::Right));
        activate(&window, "left-quick-view", None);
        activate(&window, "right-quick-view", None);
        assert_eq!(window.active(), Side::Right);
        assert_eq!(checked(&window, "left-quick-view"), false.to_variant());
        assert_eq!(checked(&window, "right-quick-view"), true.to_variant());
        activate(&window, "right-quick-view", None);
        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        window.dispatch(Msg::OpenTab);
        activate(&window, "left-view", Some("brief"));
        activate(&window, "left-sort", Some("size"));
        activate(&window, "left-sort-order", Some("descending"));
        activate(&window, "left-hidden", None);
        let new_tab = window.state_snapshot().panel(Side::Left).active_tab;
        window.dispatch(Msg::SelectTab {
            side: Side::Left,
            index: 0,
        });
        assert_eq!(checked(&window, "left-view"), "test-custom".to_variant());
        assert_eq!(checked(&window, "left-sort"), "name".to_variant());
        assert_eq!(
            checked(&window, "left-sort-order"),
            "ascending".to_variant()
        );
        let old_hidden = checked(&window, "left-hidden");
        window.dispatch(Msg::SwitchActiveTo(Side::Right));
        window.dispatch(Msg::SelectTab {
            side: Side::Left,
            index: new_tab,
        });
        assert_eq!(checked(&window, "left-view"), "brief".to_variant());
        assert_eq!(checked(&window, "left-sort"), "size".to_variant());
        assert_eq!(
            checked(&window, "left-sort-order"),
            "descending".to_variant()
        );
        assert_ne!(checked(&window, "left-hidden"), old_hidden);
        window.dispatch(Msg::SwitchActiveTo(Side::Right));
        activate(&window, "brief", None);
        assert_eq!(window.tab_settings(Side::Right).1, "brief");
        activate(&window, "quick-view", None);
        assert_eq!(
            crate::viewer::viewer_integration::quick_view_side(&window),
            Some(Side::Left)
        );
        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        assert_eq!(
            crate::viewer::viewer_integration::quick_view_side(&window),
            Some(Side::Right)
        );
        assert_eq!(checked(&window, "right-quick-view"), true.to_variant());
        activate(&window, "quick-view", None);

        for (orientation, expected) in [
            ("vertical", ["Top", "Bottom"]),
            ("horizontal", ["Left", "Right"]),
        ] {
            window.layout().set_orientation(orientation);
            assert_eq!(&labels(&window)[4..6], expected);
            let only = if orientation == "vertical" {
                ["Show only top", "Show only bottom"]
            } else {
                ["Show only left", "Show only right"]
            };
            assert_eq!(show_only_labels(&window), only);
        }
        window.layout().set_orientation("auto");
        window.set_size_request(700, 800);
        window.set_default_size(700, 800);
        // A window that does not fit the screen opens maximized on Windows and
        // keeps its size until it is restored.
        window.unmaximize();
        window.set_default_size(700, 800);
        let settled = Instant::now() + Duration::from_secs(2);
        while Instant::now() < settled {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        wait_until(|| window.panels_orientation() == gtk::Orientation::Vertical);
        assert_eq!(&labels(&window)[4..6], ["Top", "Bottom"]);
        window.apply_settings_update("toolbar");
        assert_eq!(&labels(&window)[4..6], ["Top", "Bottom"]);
        // A window of 1280 pixels needs a screen that wide (the Windows test
        // VM has 1024); a narrower one would keep the panels stacked.
        let screen_width = gtk::gdk::Display::default()
            .and_then(|display| display.monitors().item(0))
            .and_downcast::<gtk::gdk::Monitor>()
            .map_or(i32::MAX, |monitor| monitor.geometry().width());
        if screen_width >= 1280 {
            window.set_size_request(1280, 800);
            window.set_default_size(1280, 800);
            wait_until(|| window.panels_orientation() == gtk::Orientation::Horizontal);
            assert_eq!(&labels(&window)[4..6], ["Left", "Right"]);
        } else {
            eprintln!("skipped the wide layout: the screen is {screen_width} pixels wide");
        }
        window.close();
        std::fs::remove_dir_all(directory).unwrap();
    }
}
