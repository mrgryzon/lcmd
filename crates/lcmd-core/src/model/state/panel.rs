use crate::Location;

use super::TabState;

#[derive(Clone, Debug)]
pub struct PanelState {
    pub tabs: Vec<TabState>,
    pub active_tab: usize,
    pub closed_tabs: Vec<TabState>,
}

impl PanelState {
    pub fn new(location: Location, id: u64) -> Self {
        Self {
            tabs: vec![TabState::new(location, id)],
            active_tab: 0,
            closed_tabs: Vec::new(),
        }
    }

    pub fn active_tab(&self) -> &TabState {
        &self.tabs[self.active_tab]
    }

    pub fn active_tab_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active_tab]
    }
}
