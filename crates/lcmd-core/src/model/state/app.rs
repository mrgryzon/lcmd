use std::sync::Arc;

use crate::{
    CustomColumns, Location,
    state::{ListingCache, PanelState},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[must_use]
pub enum Side {
    #[default]
    Left,
    Right,
}

impl Side {
    pub const fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Right => 1,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AppState {
    pub panels: [PanelState; 2],
    pub active: Side,
    /// The compiled custom columns listings are sorted with (`Msg::SetCustomColumns`).
    pub custom_columns: Arc<CustomColumns>,
    /// The accounts looked up for the Owner column ([`crate::owner`]).
    pub account_names: Arc<crate::owner::AccountNames>,
    /// Recently shown listings of local folders ([`ListingCache`]).
    pub listing_cache: ListingCache,
}

impl AppState {
    pub fn new(left: Location, right: Location) -> Self {
        Self {
            panels: [PanelState::new(left, 0), PanelState::new(right, 1)],
            active: Side::Left,
            custom_columns: Arc::new(CustomColumns::default()),
            account_names: Arc::default(),
            listing_cache: ListingCache::default(),
        }
    }

    pub fn active_panel(&self) -> &PanelState {
        &self.panels[self.active.index()]
    }

    pub fn active_panel_mut(&mut self) -> &mut PanelState {
        &mut self.panels[self.active.index()]
    }

    pub fn active_tab(&self) -> &super::TabState {
        self.active_panel().active_tab()
    }

    pub fn active_tab_mut(&mut self) -> &mut super::TabState {
        self.active_panel_mut().active_tab_mut()
    }

    pub fn panel(&self, side: Side) -> &PanelState {
        &self.panels[side.index()]
    }

    pub fn panel_mut(&mut self, side: Side) -> &mut PanelState {
        &mut self.panels[side.index()]
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new(Location::local("/"), Location::local("/"))
    }
}
