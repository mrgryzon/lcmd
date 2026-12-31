//! Tabs that are locked, and tabs that move to another main window.
//!
//! The navigation rule of locked tabs and the moves are in the reducer
//! (`lcmd_core::Msg::ToggleTabLock`, `AdoptTab`, `DetachTab`); this file is the
//! window side: the commands, the refusal to close a locked tab, the tab's
//! context menu and the drag of a tab between tab bars (also of other windows
//! and out of every window).

use std::cell::RefCell;

use adw::prelude::*;
use lcmd_core::{Msg, Side, TabId, TabLock};
use libadwaita as adw;

use crate::i18n::gettext;
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

thread_local! {
    /// The page that was taken out of a tab bar last (and whose tab the window
    /// still has): what the tab bar that receives a page next needs to know
    /// to find the window the tab comes from.
    static DETACHED: RefCell<Option<(glib::WeakRef<LcmdWindow>, Side, TabId)>> =
        const { RefCell::new(None) };
}

/// Notes that the tab `tab_id` of `window` was taken out of its tab bar.
pub(super) fn remember_detached(window: &LcmdWindow, side: Side, tab_id: TabId) {
    DETACHED.with_borrow_mut(|detached| *detached = Some((window.downgrade(), side, tab_id)));
}

/// The window and tab last taken out of a tab bar, if it is another window
/// than `window`.
pub(super) fn take_foreign_detached(window: &LcmdWindow) -> Option<(LcmdWindow, Side, TabId)> {
    let detached = DETACHED.with_borrow_mut(Option::take)?;
    let source = detached.0.upgrade()?;
    (source != *window).then_some((source, detached.1, detached.2))
}

/// The tab last taken out of the tab bar of `side` of `window`.
fn take_own_detached(window: &LcmdWindow, side: Side) -> Option<TabId> {
    DETACHED.with_borrow_mut(|detached| {
        let own = detached.as_ref().is_some_and(|(source, detached_side, _)| {
            *detached_side == side && source.upgrade().as_ref() == Some(window)
        });
        if own { detached.take() } else { None }.map(|(_, _, tab_id)| tab_id)
    })
}

/// The tab context menu and its dragging, wired to a panel's tab view.
impl LcmdWindow {
    /// Locks or unlocks the active tab of the active panel (see
    /// [`TabLock`]): choosing the lock it has unlocks it.
    pub(crate) fn toggle_tab_lock(&self, lock: TabLock) {
        self.dispatch(Msg::ToggleTabLock(lock));
    }

    /// Whether the tab is locked (it cannot be closed).
    pub(crate) fn tab_is_locked(&self, side: Side, tab_id: TabId) -> bool {
        self.controller()
            .store
            .borrow()
            .state()
            .panel(side)
            .tabs
            .iter()
            .any(|tab| tab.id == tab_id && tab.lock.is_locked())
    }

    /// Closes a tab, or says why it stays when it is locked. Returns whether
    /// the tab was closed.
    pub(crate) fn close_tab_or_explain(&self, side: Side, tab_id: TabId) -> bool {
        if self.tab_is_locked(side, tab_id) {
            self.notify(Notice::new(gettext(
                "This tab is locked. Unlock it to close it.",
            )));
            return false;
        }
        self.dispatch(Msg::CloseTab { side, tab_id });
        true
    }

    /// The context menu of a tab: lock, unlock and move.
    #[cfg(test)]
    pub(super) fn tab_menu(&self, side: Side, tab_id: TabId) -> gio::Menu {
        menu_of(self.lock_of_tab(side, tab_id))
    }

    fn lock_of_tab(&self, side: Side, tab_id: TabId) -> TabLock {
        self.controller()
            .store
            .borrow()
            .state()
            .panel(side)
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map_or(TabLock::Unlocked, |tab| tab.lock)
    }

    /// Moves the tab `tab_id` of `side` into `target` (another window), as the
    /// tab `position` of its `target_side` panel. `replace`: the tab replaces
    /// the panel's tabs (a window opened for it). The tab keeps its folder,
    /// history, sort, view mode, marks and lock. Does nothing when the tab is
    /// gone.
    pub(crate) fn move_tab_to_window(
        &self,
        side: Side,
        tab_id: TabId,
        target: &Self,
        target_side: Side,
        position: usize,
        replace: bool,
    ) {
        let tab = self
            .controller()
            .store
            .borrow()
            .state()
            .panel(side)
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .cloned();
        let Some(tab) = tab else { return };
        if target == self {
            return;
        }
        self.dispatch(Msg::DetachTab { side, tab_id });
        target.dispatch(Msg::AdoptTab {
            side: target_side,
            tab: Box::new(tab),
            position,
            replace,
        });
        let new_id = target.with_active_tab(target_side, |tab| tab.id);
        crate::tools::usage_view::tab_moved(self, tab_id, target, new_id);
        target.present();
        target.panel(target_side).focus_list();
    }

    /// Moves the tab into a new main window (also where a tab is dropped
    /// outside every window). Returns the new window.
    pub(crate) fn move_tab_to_new_window(&self, side: Side, tab_id: TabId) -> Option<Self> {
        let target =
            crate::window::new_window::open(self, &crate::launch::open::Initial::default())?;
        self.move_tab_to_window(side, tab_id, &target, side, 0, true);
        Some(target)
    }

    /// "Move tab to new window". The only tab of a panel stays: a new window
    /// would show the same as this one, so it only says why nothing happens.
    /// Dragging the tab out of the window still moves it.
    pub(crate) fn move_active_tab_to_new_window(&self) {
        let side = self.active();
        let state = self.state_snapshot();
        let panel = state.panel(side);
        if panel.tabs.len() < 2 {
            self.notify(Notice::new(gettext(
                "This is the only tab of the panel. Use “New window” for a second window.",
            )));
            return;
        }
        self.move_tab_to_new_window(side, panel.active_tab().id);
    }

    /// Moves the tab into the next open window after this one (the first when
    /// this is the last), at the end of the same panel. Without another window
    /// it does nothing and says so.
    pub(crate) fn move_tab_to_other_window(&self, side: Side, tab_id: TabId) {
        let windows = crate::window::session_windows::open_windows();
        let Some(index) = windows.iter().position(|window| window == self) else {
            return;
        };
        let target = &windows[(index + 1) % windows.len()];
        if target == self {
            self.notify(Notice::new(gettext(
                "There is no other window. Use “Move tab to new window” instead.",
            )));
            return;
        }
        let position = target
            .controller()
            .store
            .borrow()
            .state()
            .panel(side)
            .tabs
            .len();
        self.move_tab_to_window(side, tab_id, target, side, position, false);
    }

    /// A page of another window's tab bar was dropped on a tab bar of this
    /// window as the tab `position` of `side`: moves the tab itself (the page
    /// that came along belongs to the other window and is closed).
    pub(super) fn adopt_dropped_page(
        &self,
        side: Side,
        page: &adw::TabPage,
        source: (Self, Side, TabId),
        position: usize,
    ) {
        let weak = self.downgrade();
        let page = page.clone();
        // After the tab bar is done with the drop.
        glib::idle_add_local_once(move || {
            let Some(window) = weak.upgrade() else { return };
            let panel = window.panel(side);
            panel.set_syncing_pages(true);
            panel.tab_view().close_page(&page);
            panel.set_syncing_pages(false);
            let (source_window, source_side, tab_id) = source;
            source_window.move_tab_to_window(source_side, tab_id, &window, side, position, false);
        });
    }

    /// Wires the context menu and the drop outside every window of a panel's
    /// tab view.
    pub(super) fn setup_tab_menu(&self, side: Side) {
        let view = self.panel(side).tab_view().clone();
        // The tab bar opens a menu only when the view has one before it asks
        // for it (`setup-menu`), so the model stays. Later only the entries of
        // the first section change: the line above a section added while the
        // menu opens comes after the menu was measured, which cut it.
        let menu = menu_of(TabLock::Unlocked);
        let lock = menu
            .item_link(0, "section")
            .and_downcast::<gio::Menu>()
            .expect("the menu begins with the section of the lock");
        view.set_menu_model(Some(&menu));
        let weak = self.downgrade();
        view.connect_setup_menu(move |_, page| {
            // `None`: the menu closed. Its entries stay until the next one.
            let (Some(window), Some(page)) = (weak.upgrade(), page) else {
                return;
            };
            let Ok(slot) = page.child().downcast::<crate::panel::TabSlot>() else {
                return;
            };
            let tab_id = slot.tab_id();
            let index = {
                let store = window.controller().store.borrow();
                store
                    .state()
                    .panel(side)
                    .tabs
                    .iter()
                    .position(|tab| tab.id == tab_id)
            };
            // The menu's commands act on the active tab.
            if let Some(index) = index {
                window.dispatch(Msg::SelectTab { side, index });
            }
            let entries = lock_section(window.lock_of_tab(side, tab_id));
            lock.remove_all();
            for item in 0..entries.n_items() {
                lock.append_item(&gio::MenuItem::from_model(&entries, item));
            }
        });
        let weak = self.downgrade();
        view.connect_create_window(move |_| {
            // Dropped outside every tab bar: the tab gets a window of its own.
            // The move is done by state (the page stays where it is and goes
            // with its tab), after the drag has ended.
            let window = weak.upgrade()?;
            // The drag took the page out of the bar before this signal, which
            // selected another tab: the active tab is not the dragged one.
            let tab_id = take_own_detached(&window, side).unwrap_or_else(|| {
                window
                    .controller()
                    .store
                    .borrow()
                    .state()
                    .panel(side)
                    .active_tab()
                    .id
            });
            let weak = window.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(window) = weak.upgrade() {
                    window.move_tab_to_new_window(side, tab_id);
                }
            });
            None
        });
    }
}

/// The context menu of a tab with the lock `lock`.
fn menu_of(lock: TabLock) -> gio::Menu {
    let menu = gio::Menu::new();
    menu.append_section(None, &lock_section(lock));
    let section = gio::Menu::new();
    section.append(
        Some(&gettext("Move tab to new window")),
        Some("win.move-tab-new-window"),
    );
    section.append(
        Some(&gettext("Move tab to other window")),
        Some("win.move-tab-other-window"),
    );
    menu.append_section(None, &section);
    let section = gio::Menu::new();
    section.append(Some(&gettext("Close tab")), Some("win.close-tab"));
    menu.append_section(None, &section);
    menu
}

/// The entries of a tab's menu that depend on the tab: those of its lock.
fn lock_section(lock: TabLock) -> gio::Menu {
    let section = gio::Menu::new();
    section.append(
        Some(&if lock == TabLock::Fixed {
            gettext("Unlock tab")
        } else {
            gettext("Lock tab")
        }),
        Some("win.lock-tab"),
    );
    section.append(
        Some(&if lock == TabLock::Roaming {
            gettext("Unlock tab")
        } else {
            gettext("Lock tab, allow folder changes")
        }),
        Some("win.lock-tab-roaming"),
    );
    section
}
