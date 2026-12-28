use gtk::prelude::*;
use lcmd_core::{Msg, Side};

use crate::window::LcmdWindow;

#[derive(Default)]
pub struct Smoke {
    stage: u8,
}

impl Smoke {
    #[allow(clippy::too_many_lines)]
    pub fn step(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        let state = window.state_snapshot();
        let left = &state.panel(Side::Left).active_tab().filter.quick_filter;
        match self.stage {
            0 => {
                window.dispatch(Msg::SwitchActiveTo(Side::Left));
                window.panel(Side::Left).view().grab_focus();
                self.stage = 1;
                eprintln!("quick-filter-smoke: open");
            }
            1 if left.query() == "al" && left.enabled() => {
                if !window.quick_filter_has_focus()
                    || state
                        .panel(Side::Left)
                        .active_tab()
                        .visible_entries()
                        .count()
                        != 1
                    || state
                        .panel(Side::Right)
                        .active_tab()
                        .visible_entries()
                        .count()
                        != 2
                {
                    return Err("Filtering, focus or panel isolation failed".into());
                }
                let panel = window.panel(Side::Left);
                let entry_bounds = panel
                    .quick_filter_entry()
                    .compute_bounds(window)
                    .ok_or("Quick filter entry has no bounds")?;
                let status_bounds = panel
                    .status_bar()
                    .compute_bounds(window)
                    .ok_or("Status bar has no bounds")?;
                if entry_bounds.y() + entry_bounds.height() > status_bounds.y() {
                    return Err("Quick filter must be above the status bar".into());
                }
                for mode in ["brief", "thumbnails", "full"] {
                    window.dispatch(Msg::SetViewMode(mode.into()));
                    if window.panel(Side::Left).entries().len() != 1 {
                        return Err(format!("Filter not applied in {mode}"));
                    }
                }
                window.dispatch(Msg::OpenTab);
                let state = window.state_snapshot();
                if state.active_tab().filter.quick_filter.query() != "al" {
                    return Err("New tab lost panel filter".into());
                }
                window.dispatch(Msg::SelectTab {
                    side: Side::Left,
                    index: 0,
                });
                window.panel(Side::Left).view().grab_focus();
                self.stage = 2;
                eprintln!("quick-filter-smoke: reenter");
            }
            2 if window.quick_filter_has_focus() => {
                if left.query() != "al" || !left.enabled() {
                    return Err("Reentry did not retain the filter".into());
                }
                self.stage = 3;
                eprintln!("quick-filter-smoke: reenter-focused");
            }
            3 if left.query().contains('x') && window.quick_filter_has_focus() => {
                self.stage = 4;
                eprintln!("quick-filter-smoke: escape");
            }
            4 if !left.enabled() => {
                if !left.query().is_empty()
                    || state
                        .panel(Side::Left)
                        .active_tab()
                        .visible_entries()
                        .count()
                        != 2
                {
                    return Err("Escape did not clear the filter".into());
                }
                window.save_config_setting("general.quick_filter_mode", &"regex")?;
                window.open_quick_filter();
                window.panel(Side::Left).quick_filter_entry().set_text("[");
                let state = window.state_snapshot();
                if state.active_tab().filter.quick_filter.error().is_none()
                    || !window
                        .panel(Side::Left)
                        .quick_filter_entry()
                        .has_css_class("error")
                    || !window.panel(Side::Left).quick_filter_error().is_visible()
                    || !window
                        .panel(Side::Left)
                        .quick_filter_error()
                        .label()
                        .contains("Invalid regular expression")
                {
                    return Err("Invalid regex was not visibly reported".into());
                }
                window.close_quick_filter();
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }
}
