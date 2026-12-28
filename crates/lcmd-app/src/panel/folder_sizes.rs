//! Window side of the folder sizes: Space on a folder and the "Calculate folder
//! sizes" command start background measurements whose results the panel shows
//! in the Size column (see `panel::folder_size`).

use std::rc::Rc;
use std::sync::Arc;

use glib::clone::Downgrade;
use lcmd_core::{Entry, Side};

use crate::window::LcmdWindow;

impl LcmdWindow {
    /// Starts measuring `entry` in the active panel when it is a folder whose
    /// size is not known yet (Space keeps toggling the mark either way).
    pub(crate) fn start_folder_size(&self, entry: &Arc<Entry>) -> bool {
        self.start_folder_size_on(self.active(), entry)
    }

    fn start_folder_size_on(&self, side: Side, entry: &Arc<Entry>) -> bool {
        if !entry.is_dir() {
            return false;
        }
        let tab_id = self.with_active_tab(side, |tab| tab.id);
        let weak = self.downgrade();
        let on_done: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(window) = weak.upgrade() {
                window.rerender_tab(side, tab_id);
            }
        });
        self.panel(side)
            .start_folder_size(entry, &self.registry(), on_done)
    }

    /// "Calculate folder sizes": the marked folders of the active panel, or all
    /// its folders when nothing is marked. Known sizes are kept.
    pub(crate) fn calculate_folder_sizes(&self) {
        let side = self.active();
        let folders: Vec<Arc<Entry>> = self.with_active_tab(side, |tab| {
            let any_marked = !tab.marks.is_empty();
            tab.visible_entries()
                .filter(|entry| entry.is_dir() && (!any_marked || tab.marks.contains(&entry.key())))
                .cloned()
                .collect()
        });
        for entry in &folders {
            self.start_folder_size_on(side, entry);
        }
    }
}
