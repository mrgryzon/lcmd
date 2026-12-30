use std::cell::RefCell;
use std::rc::Rc;

use std::time::Duration;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, CancelToken, Msg, Side};
use libadwaita as adw;

use super::LcmdWindow;
use crate::i18n::{Fill, gettext};
use crate::panel::PanelView;

impl LcmdWindow {
    pub(super) fn save_setting(
        &self,
        store: &RefCell<Option<lcmd_core::ConfigStore>>,
        key: &str,
        value: &glib::Variant,
    ) {
        if let Some(store) = store.borrow_mut().as_mut() {
            let result = if let Some(value) = value.get::<bool>() {
                store.set(key, value)
            } else if let Some(value) = value.str() {
                store.set(key, value)
            } else {
                eprintln!("Unsupported setting value for {key}");
                return;
            };
            if let Err(error) = result.and_then(|()| store.save()) {
                eprintln!("Could not save setting: {error}");
                self.notify(crate::window::notice::Notice::new(
                    gettext("Could not save setting: {error}").fill(&[("error", &error)]),
                ));
            }
        }
    }
    /// The configuration store every window of the application shares.
    pub(crate) fn config_store(&self) -> Rc<std::cell::RefCell<Option<lcmd_core::ConfigStore>>> {
        self.imp().config_store.get().cloned().unwrap_or_default()
    }
    /// The session this window was restored from, the start of its next capture.
    pub(crate) fn session_base(&self) -> lcmd_core::WindowSession {
        self.imp().session_base.borrow().clone()
    }
    pub(crate) fn set_session_base(&self, base: lcmd_core::WindowSession) {
        *self.imp().session_base.borrow_mut() = base;
    }
    pub(crate) fn operations(&self) -> &Rc<crate::operations::Operations> {
        self.imp().operations.get().unwrap()
    }
    /// The operations, once installed (the window starts without them).
    pub(crate) fn try_operations(&self) -> Option<&Rc<crate::operations::Operations>> {
        self.imp().operations.get()
    }
    /// The model of the main menu, whose items can be relabelled.
    pub(crate) fn imp_main_menu_model(&self) -> Option<gio::MenuModel> {
        self.imp().main_menu_button.menu_model()
    }
    pub(crate) fn interactions(&self) -> &Rc<crate::panel::interactions::Interactions> {
        self.imp().interactions.get().unwrap()
    }
    pub(crate) fn operation_widgets(
        &self,
    ) -> (adw::ToastOverlay, gtk::MenuButton, gtk::Label, gtk::Box) {
        (
            self.imp().toast_overlay.get(),
            self.imp().jobs_button.get(),
            self.imp().jobs_count.get(),
            self.imp().jobs_list.get(),
        )
    }
    pub(crate) fn install_operations(&self, operations: Rc<crate::operations::Operations>) {
        self.imp().operations.set(operations).ok();
    }
    /// While an archive read runs, tells the panel how many entries it has found
    /// (after the delay of its loading page, then four times a second); stops with
    /// the read.
    pub(super) fn poll_load_progress(
        &self,
        side: Side,
        tab_id: u64,
        generation: u64,
        token: CancelToken,
    ) {
        let window = self.downgrade();
        glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
            glib::timeout_add_local(std::time::Duration::from_millis(250), {
                let window = window.clone();
                move || {
                    let Some(window) = window.upgrade() else {
                        return glib::ControlFlow::Break;
                    };
                    let running = !token.is_cancelled()
                        && window
                            .controller()
                            .tokens
                            .borrow()
                            .contains_key(&(side, tab_id, generation));
                    if !running {
                        return glib::ControlFlow::Break;
                    }
                    window
                        .panel(side)
                        .set_loading_progress(tab_id, generation, token.progress());
                    glib::ControlFlow::Continue
                }
            });
        });
    }

    pub fn panel(&self, side: Side) -> &PanelView {
        match side {
            Side::Left => &self.imp().left_panel,
            Side::Right => &self.imp().right_panel,
        }
    }
    pub fn select_entry(&self, side: Side, entry: &lcmd_core::Entry) {
        self.dispatch(Msg::SwitchActiveTo(side));
        self.panel(side).select_location(&entry.location);
    }
    /// Open the context menu of `side`: for `entry`, or for the current folder
    /// when `entry` is `None`; `(x, y)` is in the coordinates of `widget`. The
    /// panel becomes active and its cursor moves to the entry first.
    pub(crate) fn open_context_menu(
        &self,
        side: Side,
        entry: Option<&lcmd_core::Entry>,
        widget: &gtk::Widget,
        x: f64,
        y: f64,
    ) -> Option<gtk::PopoverMenu> {
        let point = self.prepare_context_menu(side, entry, widget, x, y);
        self.interactions().show_context_menu(side, entry, point)
    }

    /// Makes `side` active with its cursor on `entry`; `(x, y)` of `widget` in
    /// the coordinates of the panel.
    fn prepare_context_menu(
        &self,
        side: Side,
        entry: Option<&lcmd_core::Entry>,
        widget: &gtk::Widget,
        x: f64,
        y: f64,
    ) -> (f64, f64) {
        self.dispatch(Msg::SwitchActiveTo(side));
        let panel = self.panel(side);
        #[allow(clippy::cast_possible_truncation)]
        let point = widget
            .compute_point(panel, &gtk::graphene::Point::new(x as f32, y as f32))
            .map_or((x, y), |point| (f64::from(point.x()), f64::from(point.y())));
        if let Some(entry) = entry {
            panel.select_location(&entry.location);
        }
        point
    }

    /// A right click on `entry` of `side`, or on its empty space: opens lcmd's
    /// menu or the system's, as `general.right_click` says.
    pub(crate) fn right_click(
        &self,
        side: Side,
        entry: Option<&lcmd_core::Entry>,
        widget: &gtk::Widget,
        (x, y): (f64, f64),
        shift: bool,
    ) {
        let setting = self.config_snapshot().general.right_click;
        // Whether the system has a menu is asked only where it matters.
        if setting.opens_system_menu(shift, true) {
            let point = self.prepare_context_menu(side, entry, widget, x, y);
            if self.interactions().open_system_menu(side, entry, point) {
                return;
            }
        }
        self.open_context_menu(side, entry, widget, x, y);
    }

    /// The `win.context-menu` command: the menu of the cursor row (or of the
    /// folder when the panel is empty), at the cursor row.
    pub(crate) fn show_context_menu_at_cursor(&self) {
        self.show_context_menu_at_cursor_after(10, false);
    }

    /// The `win.system-menu` command: the menu of the system for the cursor row,
    /// at that row. Where the system has none, lcmd's opens.
    pub(crate) fn show_system_menu_at_cursor(&self) {
        self.show_context_menu_at_cursor_after(10, true);
    }

    /// Opens the menu once the cursor row has a place (the first layout of a
    /// listing that just arrived may still be to come: `retries` times 20 ms are
    /// waited for it).
    fn show_context_menu_at_cursor_after(&self, retries: u32, system: bool) {
        let side = self.active();
        let panel = self.panel(side);
        if retries > 0 && !panel.cursor_row_laid_out() {
            let weak = self.downgrade();
            glib::timeout_add_local_once(Duration::from_millis(20), move || {
                if let Some(window) = weak.upgrade() {
                    window.show_context_menu_at_cursor_after(retries - 1, system);
                }
            });
            return;
        }
        let (widget, x, y) = panel.cursor_anchor();
        let entry = panel.selected_entry();
        if system {
            let point = self.prepare_context_menu(side, entry.as_deref(), &widget, x, y);
            if self
                .interactions()
                .open_system_menu(side, entry.as_deref(), point)
            {
                return;
            }
        }
        self.open_context_menu(side, entry.as_deref(), &widget, x, y);
    }

    /// The marks of the active tab of `side`.
    pub(crate) fn marks_of(&self, side: Side) -> lcmd_core::MarkSet {
        self.controller()
            .store
            .borrow()
            .state()
            .panel(side)
            .active_tab()
            .marks
            .clone()
    }

    /// Whether any row of `side` is marked.
    pub(crate) fn operation_marks_of(&self, side: Side) -> Vec<lcmd_core::EntryKey> {
        let store = self.controller().store.borrow();
        store
            .state()
            .panel(side)
            .active_tab()
            .marks
            .iter()
            .cloned()
            .collect()
    }

    pub(crate) fn install_interactions(
        &self,
        interactions: Rc<crate::panel::interactions::Interactions>,
    ) {
        self.imp().interactions.set(interactions).ok();
    }
    pub fn active(&self) -> Side {
        self.controller().store.borrow().state().active
    }
    pub(crate) fn quick_view_state(
        &self,
    ) -> &RefCell<Option<crate::viewer::viewer_integration::QuickView>> {
        &self.imp().quick_view
    }

    pub(crate) fn inline_viewer_state(
        &self,
    ) -> &RefCell<Option<crate::viewer::viewer_integration::InlineViewer>> {
        &self.imp().inline_viewer
    }
    pub(crate) fn inline_host_state(&self) -> &RefCell<crate::window::inline_host::HostState> {
        &self.imp().inline_host
    }
    pub(crate) fn header_bar(&self) -> &adw::HeaderBar {
        &self.imp().header_bar
    }
    pub(crate) fn content_stack(&self) -> &gtk::Stack {
        &self.imp().content_stack
    }
    pub(crate) fn toolbar_slot(&self) -> &gtk::ScrolledWindow {
        &self.imp().toolbar_slot
    }
    pub(crate) fn main_menu_button(&self) -> &gtk::MenuButton {
        &self.imp().main_menu_button
    }
    /// The window title of the panels: "lcmd — <active location>".
    pub(crate) fn restore_main_title(&self) {
        let location = self.state_snapshot().active_tab().location.clone();
        self.set_title(Some(&gettext("lcmd — {location}").fill(&[(
            "location",
            &crate::network::ssh_alias::shown_location(&location),
        )])));
    }

    pub(crate) fn panels(&self) -> &gtk::Paned {
        &self.imp().panels
    }
    pub(crate) fn state_fs_info(&self, side: Side) -> Option<std::sync::Arc<lcmd_core::FsInfo>> {
        self.controller()
            .store
            .borrow()
            .state()
            .panel(side)
            .active_tab()
            .fs_info
            .clone()
    }
    /// Runs `f` on the current state without copying it (the store stays
    /// borrowed, so `f` must not dispatch).
    pub(crate) fn with_state<R>(&self, f: impl FnOnce(&AppState) -> R) -> R {
        f(self.controller().store.borrow().state())
    }

    pub fn state_snapshot(&self) -> AppState {
        self.controller().store.borrow().state().clone()
    }
}
