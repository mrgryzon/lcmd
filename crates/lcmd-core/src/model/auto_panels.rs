//! Automatic single-panel mode: hide the inactive panel while the window is
//! narrow (`layout.auto_single_panel`, `layout.auto_single_panel_width`).
//!
//! The decision is a small state machine fed with the window width. It acts
//! only when the width crosses the threshold, so manual show/hide commands are
//! never undone between crossings, and it remembers whether the panels were
//! hidden by itself, so it never restores a state the user chose by hand. The
//! saved `layout.visible_panels` is not touched by it: the application keeps
//! the automatic state apart from the saved one.

/// What the application should do after a width change or settings change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoPanelsAction {
    /// Nothing.
    None,
    /// Show only the active panel.
    HideInactive,
    /// Show both panels again.
    ShowBoth,
}

/// State of the automatic single-panel mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AutoPanels {
    /// Whether the last evaluated width was below the threshold (`None`
    /// before the first evaluation, or after the mode was switched off).
    below: Option<bool>,
    /// The panels are hidden by this mode and not changed by hand since.
    auto_hidden: bool,
}

impl AutoPanels {
    /// Evaluate the mode. `width` is the window width in logical pixels (0
    /// while the window has no real size yet), `both_shown` whether both
    /// panels are currently shown.
    pub fn evaluate(
        &mut self,
        enabled: bool,
        width: i32,
        threshold: u32,
        both_shown: bool,
    ) -> AutoPanelsAction {
        if !enabled {
            self.below = None;
            return if std::mem::take(&mut self.auto_hidden) {
                AutoPanelsAction::ShowBoth
            } else {
                AutoPanelsAction::None
            };
        }
        if width <= 0 {
            return AutoPanelsAction::None;
        }
        let below = u32::try_from(width).is_ok_and(|width| width < threshold);
        if self.below.replace(below) == Some(below) {
            return AutoPanelsAction::None;
        }
        if below {
            if both_shown {
                self.auto_hidden = true;
                return AutoPanelsAction::HideInactive;
            }
        } else if std::mem::take(&mut self.auto_hidden) {
            return AutoPanelsAction::ShowBoth;
        }
        AutoPanelsAction::None
    }

    /// The user changed the visible panels by hand: the automatic hide no
    /// longer applies, so a later crossing does not undo the choice.
    pub fn manual_change(&mut self) {
        self.auto_hidden = false;
    }

    /// The panels are currently hidden by this mode.
    pub fn is_auto_hidden(&self) -> bool {
        self.auto_hidden
    }
}

#[cfg(test)]
mod tests {
    use super::AutoPanelsAction::{HideInactive, None as Nothing, ShowBoth};
    use super::*;

    const LIMIT: u32 = 1000;

    #[test]
    fn crossing_down_hides_and_crossing_up_restores() {
        let mut auto = AutoPanels::default();
        assert_eq!(auto.evaluate(true, 1200, LIMIT, true), Nothing);
        assert_eq!(auto.evaluate(true, 900, LIMIT, true), HideInactive);
        assert!(auto.is_auto_hidden());
        assert_eq!(auto.evaluate(true, 800, LIMIT, false), Nothing);
        assert_eq!(auto.evaluate(true, 1000, LIMIT, false), ShowBoth);
        assert!(!auto.is_auto_hidden());
        assert_eq!(auto.evaluate(true, 1500, LIMIT, true), Nothing);
    }

    #[test]
    fn the_threshold_itself_is_wide() {
        let mut auto = AutoPanels::default();
        assert_eq!(auto.evaluate(true, 999, LIMIT, true), HideInactive);
        assert_eq!(auto.evaluate(true, 1000, LIMIT, false), ShowBoth);
    }

    #[test]
    fn startup_in_a_narrow_window_hides_once() {
        let mut auto = AutoPanels::default();
        assert_eq!(auto.evaluate(true, 0, LIMIT, true), Nothing);
        assert_eq!(auto.evaluate(true, 700, LIMIT, true), HideInactive);
        auto.manual_change();
        assert_eq!(auto.evaluate(true, 650, LIMIT, true), Nothing);
        assert_eq!(auto.evaluate(true, 700, LIMIT, true), Nothing);
    }

    #[test]
    fn a_manual_change_wins_until_the_next_crossing() {
        let mut auto = AutoPanels::default();
        assert_eq!(auto.evaluate(true, 700, LIMIT, true), HideInactive);
        // The user shows both panels in the narrow window.
        auto.manual_change();
        assert_eq!(auto.evaluate(true, 600, LIMIT, true), Nothing);
        // Growing does not restore anything (the user chose "both").
        assert_eq!(auto.evaluate(true, 1200, LIMIT, true), Nothing);
        // The next crossing down hides again.
        assert_eq!(auto.evaluate(true, 700, LIMIT, true), HideInactive);
    }

    #[test]
    fn a_manual_single_panel_is_kept_when_growing() {
        let mut auto = AutoPanels::default();
        assert_eq!(auto.evaluate(true, 1200, LIMIT, true), Nothing);
        // The user hides a panel in the wide window, then narrows it.
        assert_eq!(auto.evaluate(true, 700, LIMIT, false), Nothing);
        assert_eq!(auto.evaluate(true, 1200, LIMIT, false), Nothing);
    }

    #[test]
    fn manual_hide_while_auto_hidden_is_not_restored() {
        let mut auto = AutoPanels::default();
        assert_eq!(auto.evaluate(true, 700, LIMIT, true), HideInactive);
        // Switching to the other side by hand counts as a manual change.
        auto.manual_change();
        assert_eq!(auto.evaluate(true, 1200, LIMIT, false), Nothing);
    }

    #[test]
    fn disabled_does_nothing_and_turning_it_off_restores() {
        let mut auto = AutoPanels::default();
        assert_eq!(auto.evaluate(false, 500, LIMIT, true), Nothing);
        assert_eq!(auto.evaluate(true, 500, LIMIT, true), HideInactive);
        assert_eq!(auto.evaluate(false, 500, LIMIT, false), ShowBoth);
        assert_eq!(auto.evaluate(false, 500, LIMIT, true), Nothing);
        // Turning it on again evaluates at once.
        assert_eq!(auto.evaluate(true, 500, LIMIT, true), HideInactive);
    }

    #[test]
    fn turning_it_off_after_a_manual_change_keeps_the_choice() {
        let mut auto = AutoPanels::default();
        assert_eq!(auto.evaluate(true, 500, LIMIT, true), HideInactive);
        auto.manual_change();
        assert_eq!(auto.evaluate(false, 500, LIMIT, true), Nothing);
    }

    #[test]
    fn changing_the_threshold_evaluates_at_once() {
        let mut auto = AutoPanels::default();
        assert_eq!(auto.evaluate(true, 900, 800, true), Nothing);
        assert_eq!(auto.evaluate(true, 900, 1000, true), HideInactive);
        assert_eq!(auto.evaluate(true, 900, 800, false), ShowBoth);
    }

    #[test]
    fn jitter_inside_one_side_does_nothing() {
        let mut auto = AutoPanels::default();
        assert_eq!(auto.evaluate(true, 700, LIMIT, true), HideInactive);
        for width in [701, 699, 702, 400] {
            assert_eq!(auto.evaluate(true, width, LIMIT, false), Nothing);
        }
    }
}
