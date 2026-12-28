use gtk::prelude::*;
use lcmd_core::{Msg, Side};

use crate::window::LcmdWindow;

fn descendants(widget: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    let mut widgets = vec![widget.as_ref().clone()];
    let mut child = widget.first_child();
    while let Some(current) = child {
        widgets.extend(descendants(&current));
        child = current.next_sibling();
    }
    widgets
}

fn check_header(window: &LcmdWindow, toolbar_visible: bool) -> Result<(), String> {
    let header = descendants(window)
        .into_iter()
        .find_map(|widget| widget.downcast::<libadwaita::HeaderBar>().ok())
        .ok_or("Missing header bar")?;
    let toolbar = window.toolbar_slot().clone();
    if toolbar.parent().is_none() {
        return Err("The navigation toolbar must be packed in the header bar".into());
    }
    if toolbar.is_visible() != toolbar_visible {
        return Err("Header toolbar visibility does not match the Show setting".into());
    }
    if window.title().is_none_or(|title| title.is_empty()) {
        return Err("The underlying window title must remain available".into());
    }
    let widgets = descendants(&header);
    if widgets.iter().any(|widget| {
        widget.is_visible() && widget.has_css_class("title") && widget.is::<gtk::Label>()
    }) {
        return Err("The header contains a visible window title".into());
    }
    let menu = widgets
        .iter()
        .find(|widget| widget.tooltip_text().as_deref() == Some("Main menu"))
        .ok_or("Missing main menu button")?;
    let close = widgets
        .iter()
        .find(|widget| widget.is::<gtk::Button>() && widget.has_css_class("close"))
        .ok_or("Missing close button")?;
    let bounds = |widget: &gtk::Widget| {
        widget
            .compute_bounds(window)
            .ok_or("Header control is not allocated")
    };
    let menu_bounds = bounds(menu)?;
    let close_bounds = bounds(close)?;
    if (menu_bounds.center().y() - close_bounds.center().y()).abs() > 2.0
        || menu_bounds.x() + menu_bounds.width() > close_bounds.x()
        || f64::from(close_bounds.x() + close_bounds.width()) > f64::from(window.width())
    {
        return Err("Menu and close must remain on the same line, left and right".into());
    }
    if toolbar_visible {
        let toolbar_bounds = bounds(toolbar.upcast_ref())?;
        if (menu_bounds.center().y() - toolbar_bounds.center().y()).abs() > 2.0
            || menu_bounds.x() + menu_bounds.width() > toolbar_bounds.x()
            || toolbar_bounds.x() + toolbar_bounds.width() > close_bounds.x()
        {
            return Err(format!(
                "Navigation must fit between menu and close on the same line: menu={menu_bounds:?}, toolbar={toolbar_bounds:?}, close={close_bounds:?}"
            ));
        }
        if toolbar.hscrollbar_policy() != gtk::PolicyType::Automatic
            || toolbar.vscrollbar_policy() != gtk::PolicyType::Never
        {
            return Err("Navigation must preserve horizontal overflow".into());
        }
        let adjustment = toolbar.hadjustment();
        let overflow = adjustment.upper() - adjustment.page_size();
        if overflow > 1.0 {
            let original = adjustment.value();
            adjustment.set_value(overflow);
            if (adjustment.value() - overflow).abs() > 1.0 {
                return Err("Overflowing navigation cannot scroll to its final command".into());
            }
            adjustment.set_value(original);
            eprintln!("layout-smoke: header horizontal overflow={overflow:.0}px");
        }
    }
    eprintln!(
        "layout-smoke: header width={} toolbar={toolbar_visible} menu={menu_bounds:?} close={close_bounds:?}",
        window.width()
    );
    Ok(())
}

fn action_state(window: &LcmdWindow, name: &str) -> Result<bool, String> {
    window
        .lookup_action(name)
        .and_then(|action| action.state())
        .and_then(|state| state.get::<bool>())
        .ok_or_else(|| format!("Missing state for {name}"))
}

#[allow(clippy::struct_excessive_bools)]
pub struct Smoke {
    stage: u8,
    tabs: Vec<(Side, u64, lcmd_core::Location)>,
    expected_button_bar: bool,
    expected_toolbar: bool,
    resize: bool,
    menu_key_test: bool,
    menu_focus: Option<gtk::Widget>,
}

impl Smoke {
    pub fn new(expected_button_bar: bool, resize: bool) -> Self {
        Self {
            stage: 0,
            tabs: Vec::new(),
            expected_button_bar,
            expected_toolbar: true,
            resize,
            menu_key_test: std::env::var_os("LCMD_LAYOUT_MENU_KEYS").is_some(),
            menu_focus: None,
        }
    }

    #[allow(clippy::too_many_lines)]
    pub fn step(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => {
                self.expected_toolbar = action_state(window, "show-toolbar")?;
                check_header(window, self.expected_toolbar)?;
                for command in lcmd_app::command_surfaces::COMMANDS {
                    // Network commands exist only where GVfs has a network
                    // backend or cloud storage is available.
                    let unavailable =
                        matches!(command.action, "connect-server" | "network-locations")
                            && !crate::network::places_available();
                    if window.lookup_action(command.action).is_none() && !unavailable {
                        return Err(format!("Missing action for command {}", command.id));
                    }
                }
                let active = window.active();
                let inactive = if active == Side::Left {
                    Side::Right
                } else {
                    Side::Left
                };
                let active_panel = window.panel(active);
                let active_tab_id = window.state_snapshot().panel(active).active_tab().id;
                let active_content = active_panel
                    .tab_content(active_tab_id)
                    .ok_or("Active panel content is missing")?;
                if !active_panel.has_css_class("active") || active_content.has_css_class("active") {
                    return Err("Active styling must surround the panel, not its file list".into());
                }
                if window.panel(inactive).has_css_class("active") {
                    return Err("Inactive panel has active styling".into());
                }
                let original = window.panel(inactive).clone();
                let mode = window.layout().config().visible_panels;
                window.set_visible_panels(if active == Side::Left {
                    "left"
                } else {
                    "right"
                });
                gio::prelude::ActionGroupExt::activate_action(window, "quick-view", None);
                let child = if inactive == Side::Left {
                    window.panels().start_child()
                } else {
                    window.panels().end_child()
                };
                if child.as_ref().is_none_or(|child| {
                    child == original.upcast_ref::<gtk::Widget>() || !child.is_visible()
                }) {
                    return Err("Quick view did not replace the inactive panel".into());
                }
                window.dispatch(Msg::SwitchActiveTo(inactive));
                let old_pane = if inactive == Side::Left {
                    window.panels().start_child()
                } else {
                    window.panels().end_child()
                };
                if old_pane.as_ref() != Some(original.upcast_ref::<gtk::Widget>()) {
                    return Err("Quick view did not follow the active panel".into());
                }
                window.dispatch(Msg::SwitchActiveTo(active));
                gio::prelude::ActionGroupExt::activate_action(window, "quick-view", None);
                let restored = if inactive == Side::Left {
                    window.panels().start_child()
                } else {
                    window.panels().end_child()
                };
                if restored.as_ref() != Some(original.upcast_ref::<gtk::Widget>()) {
                    return Err("Quick view did not restore the panel".into());
                }
                if restored.as_ref().is_none_or(gtk::Widget::is_visible) {
                    return Err("Quick view did not restore the only-one-panel visibility".into());
                }
                window.set_visible_panels(&mode);
                for action in ["show-toolbar", "show-command-line"] {
                    let state = window
                        .lookup_action(action)
                        .and_then(|action| action.state())
                        .and_then(|state| state.get::<bool>())
                        .ok_or_else(|| format!("Missing state for {action}"))?;
                    gio::prelude::ActionGroupExt::activate_action(window, action, None);
                    let changed = window
                        .lookup_action(action)
                        .and_then(|action| action.state())
                        .and_then(|state| state.get::<bool>());
                    if changed != Some(!state) {
                        return Err(format!("{action} did not toggle"));
                    }
                    gio::prelude::ActionGroupExt::activate_action(window, action, None);
                }
                if window.button_bar_visible() != self.expected_button_bar {
                    return Err("The button bar visibility does not match the configuration".into());
                }
                let configured_button_bar = window.config_snapshot().appearance.show_button_bar;
                window.save_config_setting("appearance.show_button_bar", &false)?;
                if window.button_bar_visible() {
                    return Err("Settings did not immediately hide the button bar".into());
                }
                window.save_config_setting("appearance.show_button_bar", &configured_button_bar)?;
                if window.button_bar_visible() != configured_button_bar {
                    return Err("Settings did not immediately restore the button bar".into());
                }
                if self.expected_button_bar {
                    gio::prelude::ActionGroupExt::activate_action(window, "show-button-bar", None);
                }
                if window.button_bar_visible() {
                    return Err("Show menu did not hide the button bar".into());
                }
                gio::prelude::ActionGroupExt::activate_action(window, "show-button-bar", None);
                if !window.button_bar_visible() {
                    return Err("Show menu did not show the button bar".into());
                }
                gio::prelude::ActionGroupExt::activate_action(window, "show-button-bar", None);
                if window.button_bar_visible() {
                    return Err("Show menu did not hide the button bar".into());
                }
                if self.expected_button_bar {
                    gio::prelude::ActionGroupExt::activate_action(window, "show-button-bar", None);
                }
                let status_visible = action_state(window, "show-status-bars")?;
                let tabs_visible = action_state(window, "show-tab-bars")?;
                if status_visible {
                    gio::prelude::ActionGroupExt::activate_action(window, "show-status-bars", None);
                }
                if tabs_visible {
                    gio::prelude::ActionGroupExt::activate_action(window, "show-tab-bars", None);
                }
                for side in [Side::Left, Side::Right] {
                    if window.panel(side).status_bar_visible()
                        || window.panel(side).tab_bar().is_visible()
                    {
                        return Err("Show menu did not hide panel bars".into());
                    }
                }
                window.dispatch(Msg::OpenTab);
                if window.panel(window.active()).status_bar_visible() {
                    return Err("A new tab ignored hidden status bars".into());
                }
                if status_visible {
                    gio::prelude::ActionGroupExt::activate_action(window, "show-status-bars", None);
                }
                if tabs_visible {
                    gio::prelude::ActionGroupExt::activate_action(window, "show-tab-bars", None);
                }
                let state = window.state_snapshot();
                self.tabs = [Side::Left, Side::Right]
                    .into_iter()
                    .flat_map(|side| {
                        state
                            .panel(side)
                            .tabs
                            .iter()
                            .map(move |tab| (side, tab.id, tab.location.clone()))
                    })
                    .collect();
                gio::prelude::ActionGroupExt::activate_action(
                    window,
                    "layout-orientation",
                    Some(&"vertical".to_variant()),
                );
                if window.panels_orientation() != gtk::Orientation::Vertical {
                    return Err("Explicit vertical layout was not applied".into());
                }

                gio::prelude::ActionGroupExt::activate_action(
                    window,
                    "layout-orientation",
                    Some(&"horizontal".to_variant()),
                );
                if window.panels_orientation() != gtk::Orientation::Horizontal {
                    return Err("Explicit horizontal layout was not applied".into());
                }
                gio::prelude::ActionGroupExt::activate_action(
                    window,
                    "layout-orientation",
                    Some(&"auto".to_variant()),
                );
                if !self.resize {
                    self.check_tabs(window)?;
                    return Self::check_single_panel(window);
                }
                window.set_size_request(700, 800);
                window.set_default_size(700, 800);
                self.stage = 1;
                eprintln!("layout-smoke: resize narrow");
            }
            1 => {
                if window.width() < 680
                    || window.width() >= 800
                    || window.panels_orientation() != gtk::Orientation::Vertical
                {
                    return Ok(false);
                }
                self.check_tabs(window)?;
                check_header(window, action_state(window, "show-toolbar")?)?;
                window.set_size_request(1280, 800);
                window.set_default_size(1280, 800);
                self.stage = 2;
                eprintln!("layout-smoke: resize wide");
            }
            2 => {
                if window.width() < 800
                    || window.panels_orientation() != gtk::Orientation::Horizontal
                {
                    return Ok(false);
                }
                self.check_tabs(window)?;
                check_header(window, action_state(window, "show-toolbar")?)?;
                let old_ratio = window.layout().config().panel_ratio;
                let displayed = window
                    .layout()
                    .displayed_ratio()
                    .ok_or("Panels are not allocated")?;
                if (displayed - old_ratio).abs() > 0.04 {
                    return Ok(false);
                }
                gio::prelude::ActionGroupExt::activate_action(window, "ratio-increase", None);
                if window.layout().config().panel_ratio <= old_ratio {
                    return Err(format!(
                        "Panel ratio shortcut did not increase the ratio: {old_ratio} -> {}",
                        window.layout().config().panel_ratio
                    ));
                }
                window.save_config_setting("appearance.show_toolbar", &false)?;
                self.stage = 3;
            }
            3 => {
                check_header(window, false)?;
                if self.menu_key_test {
                    eprintln!("layout-smoke: send menu key");
                } else {
                    gio::prelude::ActionGroupExt::activate_action(window, "main-menu", None);
                }
                self.stage = 4;
            }
            4 => {
                let menu = descendants(window)
                    .into_iter()
                    .find_map(|widget| {
                        (widget.tooltip_text().as_deref() == Some("Main menu"))
                            .then(|| widget.downcast::<gtk::MenuButton>().ok())
                            .flatten()
                    })
                    .ok_or("Missing main menu button")?;
                let Some(popover) = menu.popover() else {
                    if self.menu_key_test {
                        return Ok(false);
                    }
                    return Err("Missing main menu popover".into());
                };
                if self.menu_key_test && !popover.is_visible() {
                    return Ok(false);
                }
                if !popover.is_visible() {
                    return Err("Main menu is inaccessible with the toolbar hidden".into());
                }
                let focus = gtk::prelude::GtkWindowExt::focus(window)
                    .ok_or("Main menu did not receive keyboard focus")?;
                if !focus.is_ancestor(&popover) {
                    return Err(format!(
                        "Keyboard focus is outside the main menu: {focus:?}"
                    ));
                }
                if self.menu_key_test {
                    self.menu_focus = Some(focus);
                    eprintln!("layout-smoke: send menu down");
                    self.stage = 5;
                    return Ok(false);
                }
                if !popover.child_focus(gtk::DirectionType::Down) {
                    return Err("Main menu does not accept keyboard navigation".into());
                }
                if gtk::prelude::GtkWindowExt::focus(window).as_ref() == Some(&focus) {
                    return Err("Main menu navigation did not move keyboard focus".into());
                }
                menu.popdown();
                window.save_config_setting("appearance.show_toolbar", &self.expected_toolbar)?;
                self.stage = 6;
            }
            5 => {
                let focus = gtk::prelude::GtkWindowExt::focus(window);
                if focus.as_ref() == self.menu_focus.as_ref() {
                    return Ok(false);
                }
                if !window.main_menu_has_focus() {
                    return Err("Arrow key moved focus out of the main menu".into());
                }
                let menu = descendants(window)
                    .into_iter()
                    .find_map(|widget| {
                        (widget.tooltip_text().as_deref() == Some("Main menu"))
                            .then(|| widget.downcast::<gtk::MenuButton>().ok())
                            .flatten()
                    })
                    .ok_or("Missing main menu button")?;
                menu.popdown();
                window.save_config_setting("appearance.show_toolbar", &self.expected_toolbar)?;
                self.stage = 6;
            }
            6 => {
                check_header(window, self.expected_toolbar)?;
                Self::check_single_panel(window)?;
                self.stage = 7;
            }
            _ => {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn check_single_panel(window: &LcmdWindow) -> Result<bool, String> {
        let original = window.layout().config().visible_panels;
        window.set_visible_panels("both");
        let toggle_state = |name: &str| action_state(window, name);
        for (action, side) in [
            ("show-only-left", Side::Left),
            ("show-only-right", Side::Right),
        ] {
            gio::prelude::ActionGroupExt::activate_action(window, action, None);
            if !window.panel(side).is_visible() || window.panel(side.other()).is_visible() {
                return Err(format!("{action} did not hide the other panel"));
            }
            if window.active() != side {
                return Err(format!("{action} did not activate the visible panel"));
            }
            if !toggle_state(action)? || toggle_state(&other_action(action))? {
                return Err(format!("{action} menu state is wrong"));
            }
            // Tab must not reach the hidden panel.
            gio::prelude::ActionGroupExt::activate_action(window, "switch-panel", None);
            if window.active() != side || window.panel(side.other()).is_visible() {
                return Err("Switch panel reached a hidden panel".into());
            }
            gio::prelude::ActionGroupExt::activate_action(window, action, None);
            if !window.panel(Side::Left).is_visible()
                || !window.panel(Side::Right).is_visible()
                || toggle_state(action)?
            {
                return Err(format!("Repeating {action} did not show both panels"));
            }
        }
        window.set_visible_panels(&original);
        Ok(true)
    }

    fn check_tabs(&self, window: &LcmdWindow) -> Result<(), String> {
        let state = window.state_snapshot();
        for (side, id, location) in &self.tabs {
            if !state
                .panel(*side)
                .tabs
                .iter()
                .any(|tab| tab.id == *id && tab.location == *location)
            {
                return Err("Layout change lost panel tab state".into());
            }
        }
        Ok(())
    }
}

fn other_action(action: &str) -> String {
    if action == "show-only-left" {
        "show-only-right".to_owned()
    } else {
        "show-only-left".to_owned()
    }
}
