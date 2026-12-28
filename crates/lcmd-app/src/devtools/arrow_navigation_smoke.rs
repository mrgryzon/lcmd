use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{Location, Msg, Side};

use crate::window::LcmdWindow;

#[derive(Default)]
pub struct Smoke {
    stage: u8,
    started: Option<Instant>,
    base: Option<std::path::PathBuf>,
    filter_mode: usize,
    click_stage: u8,
}

impl Smoke {
    fn request(&mut self, stage: u8, key: &str) {
        self.stage = stage;
        self.started = Some(Instant::now());
        eprintln!("arrow-navigation-smoke: key {key}");
    }

    fn select(window: &LcmdWindow, name: &str) -> Result<(), String> {
        let Location::Local(base) = window.location(Side::Left) else {
            return Err("Expected local fixture".into());
        };
        if !window
            .panel(Side::Left)
            .select_location(&Location::local(base.join(name)))
        {
            return Err(format!("Missing fixture entry {name}"));
        }
        Ok(())
    }

    fn focus_list(window: &LcmdWindow) {
        let panel = window.panel(Side::Left);
        if panel.is_brief() {
            panel.grid().grab_focus();
        } else {
            panel.view().grab_focus();
        }
    }

    fn click_selected(window: &LcmdWindow) -> Result<(), String> {
        let panel = window.panel(Side::Left);
        let name = panel
            .selected_entry()
            .ok_or("Missing selection")?
            .name
            .to_string_lossy()
            .into_owned();
        let view: gtk::Widget = if panel.is_brief() {
            panel.grid().upcast()
        } else {
            panel.view().upcast()
        };
        let mut widgets = vec![view];
        while let Some(widget) = widgets.pop() {
            if widget
                .downcast_ref::<gtk::Label>()
                .is_some_and(|label| label.text() == name)
                && let Some(bounds) = widget.compute_bounds(window)
            {
                eprintln!(
                    "arrow-navigation-smoke: click {} {}",
                    bounds.x() + bounds.width() / 2.0,
                    bounds.y() + bounds.height() / 2.0
                );
                return Ok(());
            }
            let mut child = widget.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                widgets.push(widget);
            }
        }
        Err("Selected row not allocated".into())
    }

    #[allow(clippy::too_many_lines, deprecated)]
    pub fn step(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        if self
            .started
            .is_some_and(|t| t.elapsed() < Duration::from_millis(400))
        {
            return Ok(false);
        }
        if self.stage == 0 {
            let Location::Local(base) = window.location(Side::Left) else {
                return Err("Expected local fixture".into());
            };
            self.base = Some(base);
            window.dispatch(Msg::SwitchActiveTo(Side::Left));
            if std::env::var_os("LCMD_ARROW_CONFIGURED").is_some() {
                Self::select(window, "folder")?;
                self.request(30, "Right");
                return Ok(false);
            }
            window.dispatch(Msg::SetViewMode("full".into()));
            Self::select(window, "folder")?;
            self.click_stage = 1;
            self.stage = 60;
            self.started = Some(Instant::now());
            return Ok(false);
        }
        let base = self.base.as_ref().expect("fixture initialized");
        let location = window.location(Side::Left);
        if self.stage == 30 {
            if location != Location::local(base) || !window.panel(Side::Left).is_brief() {
                return Err("Configured Right shortcut did not take priority".into());
            }
            return Ok(true);
        }
        match self.stage {
            60 => {
                // At startup the focus is in the file list (older layouts: the
                // navigation bar); Right must work from both.
                let panel = window.panel(Side::Left);
                let view: gtk::Widget = panel.view().upcast();
                if !gtk::prelude::GtkWindowExt::focus(window).is_some_and(|focus| {
                    focus.is_ancestor(panel.navigation())
                        || focus == view
                        || focus.is_ancestor(&view)
                }) {
                    return Err(format!(
                        "Expected initial focus in the file list or navigation bar, got {:?}",
                        gtk::prelude::GtkWindowExt::focus(window)
                    ));
                }
                eprintln!(
                    "arrow-navigation-smoke: initial focus {:?}",
                    gtk::prelude::GtkWindowExt::focus(window)
                );
                self.request(61, "Right");
            }
            61 => {
                if location != Location::local(base.join("folder")) {
                    return Err(format!(
                        "Initial Right did not navigate; focus {:?}",
                        gtk::prelude::GtkWindowExt::focus(window)
                    ));
                }
                self.request(62, "Left");
            }
            62 => {
                if location != Location::local(base) {
                    return Err("Initial Left did not navigate".into());
                }
                self.stage = 40;
                self.started = Some(Instant::now());
            }
            40 => {
                Self::click_selected(window)?;
                self.stage = 41;
                self.started = Some(Instant::now());
            }
            41 => {
                let panel = window.panel(Side::Left);
                let view: gtk::Widget = if panel.is_brief() {
                    panel.grid().upcast()
                } else {
                    panel.view().upcast()
                };
                let focus =
                    gtk::prelude::GtkWindowExt::focus(window).ok_or("Click did not focus row")?;
                if focus == view || !focus.is_ancestor(&view) {
                    return Err("Physical click did not focus a GTK child cell".into());
                }
                eprintln!(
                    "arrow-navigation-smoke: row focus {:?}",
                    gtk::prelude::GtkWindowExt::focus(window)
                );
                // In the grids the cursor stays in its row and stops at the
                // edges: "folder" follows ".." in the first row, so Left
                // (whatever the number of columns) has a neighbour to go to.
                let grid = matches!(self.click_stage, 4 | 7);
                self.request(self.click_stage, if grid { "Left" } else { "Right" });
            }
            1 => {
                if location != Location::local(base.join("folder")) {
                    return Err("Right did not enter folder in Full".into());
                }
                eprintln!(
                    "arrow-navigation-smoke: after navigation focus {:?}",
                    gtk::prelude::GtkWindowExt::focus(window)
                );
                self.request(2, "Left");
            }
            4 | 7 => {
                // Brief and Thumbnails: Left moves the cursor (to ".."), never
                // the location.
                let panel = window.panel(Side::Left);
                if location != Location::local(base)
                    || panel.selected_entry().is_some_and(|e| e.name == "folder")
                {
                    return Err(format!(
                        "Left did not move the grid cursor at stage {}",
                        self.stage
                    ));
                }
                self.request(self.stage + 1, "Right");
            }
            2 => {
                if location != Location::local(base) {
                    return Err("Left did not go to parent in Full".into());
                }
                Self::select(window, "file.txt")?;
                Self::focus_list(window);
                self.request(3, "Right");
            }
            5 | 8 => {
                let panel = window.panel(Side::Left);
                if location != Location::local(base)
                    || panel.selected_entry().is_none_or(|e| e.name != "folder")
                {
                    return Err(format!(
                        "Right did not move the grid cursor back at stage {}",
                        self.stage
                    ));
                }
                Self::select(window, "file.txt")?;
                Self::focus_list(window);
                self.request(self.stage + 1, "Right");
            }
            3 | 6 | 9 => {
                if location != Location::local(base) {
                    return Err("Right navigated from a file".into());
                }
                let panel = window.panel(Side::Left);
                let view: gtk::Widget = if panel.is_brief() {
                    panel.grid().upcast()
                } else {
                    panel.view().upcast()
                };
                if !gtk::prelude::GtkWindowExt::focus(window)
                    .is_some_and(|focus| focus == view || focus.is_ancestor(&view))
                {
                    return Err("Right moved focus out of the file view".into());
                }
                if self.stage < 9 {
                    let mode = if self.stage == 3 {
                        "brief"
                    } else {
                        "thumbnails"
                    };
                    window.dispatch(Msg::SetViewMode(mode.into()));
                    Self::select(window, "folder")?;
                    self.click_stage = self.stage + 1;
                    self.stage = 40;
                    self.started = Some(Instant::now());
                } else {
                    window.dispatch(Msg::SetViewMode("full".into()));
                    Self::select(window, "archive.zip")?;
                    Self::focus_list(window);
                    self.request(10, "Right");
                }
            }
            10 => {
                // Right browses an archive like a folder; Left leaves it.
                if !matches!(&location, Location::Archive { container, .. }
                    if **container == Location::local(base.join("archive.zip")))
                {
                    return Err("Right did not open the archive like a folder".into());
                }
                self.request(32, "Left");
            }
            32 => {
                if location != Location::local(base) {
                    return Err("Left did not leave the archive".into());
                }
                Self::select(window, "link")?;
                Self::focus_list(window);
                self.request(11, "Right");
            }
            11 => {
                if location != Location::local(base.join("link")) {
                    return Err("Right did not follow a directory symlink".into());
                }
                Self::focus_list(window);
                self.request(12, "Left");
            }
            12 => {
                if location != Location::local(base) {
                    return Err("Left did not leave symlink directory".into());
                }
                window.dispatch(Msg::SetViewMode("full".into()));
                Self::select(window, "file.txt")?;
                if !window.panel(Side::Left).begin_rename() {
                    return Err("Could not start inline rename".into());
                }
                let editor = window
                    .panel(Side::Left)
                    .editing_name_cell()
                    .ok_or("Missing editor")?;
                editor.set_position(4);
                self.request(13, "Left");
            }
            13 => {
                let editor = window
                    .panel(Side::Left)
                    .editing_name_cell()
                    .ok_or("Rename lost focus")?;
                if location != Location::local(base) || editor.position() != 3 {
                    return Err("Left did not edit the filename".into());
                }
                Self::focus_list(window);
                Self::select(window, "folder")?;
                self.request(14, "Shift+Left");
            }
            14 => {
                if location != Location::local(base) {
                    return Err("Modified Left navigated".into());
                }
                window.edit_path();
                let entry = window.path_entry();
                entry.set_position(4);
                self.request(15, "Left");
            }
            15 => {
                if location != Location::local(base) || window.path_entry().position() != 3 {
                    return Err("Left did not edit the path".into());
                }
                window.open_quick_filter();
                let entry = window.panel(Side::Left).quick_filter_entry();
                entry.set_text("file");
                entry.set_position(4);
                self.request(16, "Left");
            }
            16 => {
                if location != Location::local(base)
                    || window.panel(Side::Left).quick_filter_entry().position() != 3
                {
                    return Err("Left did not edit the Quick filter".into());
                }
                self.request(64, "Right");
            }
            64 => {
                if location != Location::local(base)
                    || window.panel(Side::Left).quick_filter_entry().position() != 4
                {
                    return Err("Right did not edit the Quick filter".into());
                }
                window.close_quick_filter();
                window.edit_path();
                let entry = window.path_entry();
                entry.set_text(&format!("{}/fo", base.display()));
                entry.set_position(2);
                self.stage = 22;
                self.started = Some(Instant::now());
            }
            22 => {
                let mut child = window.path_entry().first_child();
                let mut completion_visible = false;
                while let Some(widget) = child {
                    if widget.is::<gtk::Popover>() && widget.is_visible() {
                        completion_visible = true;
                    }
                    child = widget.next_sibling();
                }
                if !completion_visible {
                    return Err("Path completion did not appear".into());
                }
                self.request(17, "Right");
            }
            17 => {
                if location != Location::local(base) || window.path_entry().position() != 3 {
                    return Err("Right did not edit the path during completion".into());
                }
                Self::focus_list(window);
                window.panel(Side::Left).selection().set_selected(0);
                self.request(18, "Right");
            }
            18 => {
                // The ".." row: Right is the same as Left (the parent folder).
                if Some(location.clone()) != base.parent().map(Location::local) {
                    return Err("Right on the synthetic parent row did not go to the parent".into());
                }
                window.dispatch(Msg::Navigate(Location::local(base)));
                self.stage = 72;
                self.started = Some(Instant::now());
            }
            72 => {
                if location != Location::local(base) {
                    return Err("Could not return to the fixture folder".into());
                }
                Self::focus_list(window);
                window
                    .panel(Side::Left)
                    .selection()
                    .set_selected(gtk::INVALID_LIST_POSITION);
                self.request(19, "Right");
            }
            19 => {
                if location != Location::local(base) {
                    return Err("Right navigated without a selection".into());
                }
                window.dispatch(Msg::SwitchActiveTo(Side::Right));
                let panel = window.panel(Side::Right);
                if !panel.select_location(&Location::local(base.join("folder"))) {
                    return Err("Missing right panel folder".into());
                }
                panel.view().grab_focus();
                self.request(20, "Right");
            }
            20 => {
                if window.location(Side::Right) != Location::local(base.join("folder"))
                    || window.location(Side::Left) != Location::local(base)
                {
                    return Err("Right panel navigation affected the wrong panel".into());
                }
                window.show_main_menu();
                if !window.main_menu_has_focus() {
                    return Err("Main menu did not receive focus".into());
                }
                self.request(21, "Left");
            }
            21 => {
                if window.location(Side::Right) != Location::local(base.join("folder")) {
                    return Err("Menu arrow navigated the panel".into());
                }
                self.request(23, "Escape");
            }
            23 => {
                window.text_dialog("Filter by pattern", "filter");
                self.stage = 25;
                self.started = Some(Instant::now());
            }
            25 => {
                let entry = crate::dialogs::pattern_dialog::find_pattern_entry(window)
                    .ok_or("Dialog entry missing")?;
                entry.grab_focus();
                entry.set_text("abcd");
                entry.set_position(4);
                self.request(24, "Dialog+Left");
            }
            24 => {
                let entry = crate::dialogs::pattern_dialog::find_pattern_entry(window)
                    .ok_or("Dialog entry missing")?;
                if window.location(Side::Right) != Location::local(base.join("folder"))
                    || entry.position() != 3
                {
                    return Err(format!(
                        "Left did not edit the dialog (position {})",
                        entry.position()
                    ));
                }
                self.request(26, "Dialog+Escape");
            }
            26 => {
                window.dispatch(Msg::SwitchActiveTo(Side::Left));
                window.dispatch(Msg::Navigate(Location::Archive {
                    container: Box::new(Location::local(base.join("archive.zip"))),
                    inner: lcmd_core::location::ArchivePath(std::path::PathBuf::new()),
                }));
                self.stage = 27;
                self.started = Some(Instant::now());
            }
            27 => {
                let target = Location::Archive {
                    container: Box::new(Location::local(base.join("archive.zip"))),
                    inner: lcmd_core::location::ArchivePath("nested".into()),
                };
                if !window.panel(Side::Left).select_location(&target) {
                    return Err("Missing archive directory".into());
                }
                Self::focus_list(window);
                self.request(28, "Right");
            }
            28 => {
                let Location::Archive { inner, .. } = location else {
                    return Err("Right left the archive".into());
                };
                if inner.0 != std::path::Path::new("nested") {
                    return Err("Right did not enter the archive directory".into());
                }
                Self::focus_list(window);
                self.request(29, "Left");
            }
            29 => {
                let Location::Archive { inner, .. } = location else {
                    return Err("Left unexpectedly left the archive".into());
                };
                if !inner.0.as_os_str().is_empty() {
                    return Err("Left did not navigate to the archive root".into());
                }
                Self::focus_list(window);
                self.request(31, "Left");
            }
            31 => {
                if location != Location::local(base) {
                    return Err("Left did not leave the archive root".into());
                }
                self.stage = 50;
            }
            50 => {
                let mode = ["full", "brief", "thumbnails"][self.filter_mode];
                window.dispatch(Msg::SetViewMode(mode.into()));
                Self::focus_list(window);
                self.request(51, "Control_L+s");
            }
            51 => {
                if !window.quick_filter_has_focus() {
                    return Err("Quick filter shortcut did not focus editor".into());
                }
                self.request(52, "f");
            }
            52 => {
                if window
                    .state_snapshot()
                    .active_tab()
                    .filter
                    .quick_filter
                    .query()
                    != "f"
                {
                    return Err("Real filter typing failed".into());
                }
                if window.panel(Side::Left).selection().selected() != 1 {
                    return Err("Unexpected initial filtered selection".into());
                }
                self.request(53, "Down");
            }
            53 => {
                if window.panel(Side::Left).selection().selected() != 2 {
                    return Err(format!(
                        "First filter Down selected {}, expected 2; focus {:?}",
                        window.panel(Side::Left).selection().selected(),
                        gtk::prelude::GtkWindowExt::focus(window)
                    ));
                }
                if !window.quick_filter_has_focus() {
                    return Err("First Down moved focus out of filter".into());
                }
                self.request(58, "Return");
            }
            58 => {
                if location != Location::local(base) {
                    return Err("Filter Enter on file navigated or opened archive".into());
                }
                if !window.quick_filter_has_focus() {
                    return Err("Filter Enter on file lost editor focus".into());
                }
                let state = window.state_snapshot();
                if !state.active_tab().filter.quick_filter.enabled()
                    || state.active_tab().filter.quick_filter.query() != "f"
                {
                    return Err("Filter Enter on file cleared the filter".into());
                }
                self.request(65, "Control_L+s");
            }
            65 => {
                if !window.quick_filter_has_focus() {
                    return Err("Reentry did not focus filter before first Up".into());
                }
                self.request(54, "Up");
            }
            54 => {
                if window.panel(Side::Left).selection().selected() != 1 {
                    return Err("First filter Up did not select index 1".into());
                }
                if !window.quick_filter_has_focus() {
                    return Err("First Up moved focus out of filter".into());
                }
                self.request(56, "Return");
            }
            56 => {
                if location != Location::local(base.join("folder")) {
                    return Err("Filter Enter did not enter selected directory".into());
                }
                let state = window.state_snapshot();
                if state.active_tab().filter.quick_filter.enabled()
                    || !state.active_tab().filter.quick_filter.query().is_empty()
                    || window.panel(Side::Left).quick_filter_entry().is_mapped()
                    || window.quick_filter_has_focus()
                {
                    return Err("Directory Enter did not clear and hide the filter".into());
                }
                if state.active_tab().visible_entries().count() != 2
                    || window.panel(Side::Left).entries().len() != 2
                {
                    return Err("Directory Enter did not show all new entries".into());
                }
                self.request(59, "Control_L+s");
            }
            59 => {
                if !window.quick_filter_has_focus()
                    || window
                        .state_snapshot()
                        .active_tab()
                        .filter
                        .quick_filter
                        .query()
                        != ""
                {
                    return Err("Filter reentry did not start with an empty query".into());
                }
                self.request(63, "Escape");
            }
            63 => {
                if window
                    .state_snapshot()
                    .active_tab()
                    .filter
                    .quick_filter
                    .enabled()
                {
                    return Err("Physical Escape did not close filter".into());
                }
                self.request(57, "Left");
            }
            57 => {
                if self.filter_mode == 0 {
                    if location != Location::local(base) {
                        return Err("Ordinary Left after filter did not go to the parent".into());
                    }
                } else {
                    // Brief and Thumbnails: Left moves in the grid; leave with Backspace.
                    if location != Location::local(base.join("folder")) {
                        return Err("Left after filter changed the directory in the grid".into());
                    }
                    self.request(70, "BackSpace");
                    return Ok(false);
                }
                self.stage = 71;
            }
            70 => {
                if location != Location::local(base) {
                    return Err("Backspace after filter did not go to the parent".into());
                }
                self.stage = 71;
            }
            71 => {
                self.filter_mode += 1;
                if self.filter_mode < 3 {
                    self.stage = 50;
                    return Ok(false);
                }
                let button = window
                    .panel(Side::Left)
                    .navigation()
                    .first_child()
                    .ok_or("Missing History button")?;
                let bounds = button
                    .compute_bounds(window)
                    .ok_or("History button unallocated")?;
                eprintln!(
                    "arrow-navigation-smoke: click {} {}",
                    bounds.x() + bounds.width() / 2.0,
                    bounds.y() + bounds.height() / 2.0
                );
                self.stage = 66;
                self.started = Some(Instant::now());
            }
            66 => {
                let button = window
                    .panel(Side::Left)
                    .navigation()
                    .first_child()
                    .and_downcast::<gtk::MenuButton>()
                    .ok_or("Missing History button")?;
                if !button.popover().is_some_and(|popover| popover.is_visible()) {
                    return Err("Physical click did not open History menu".into());
                }
                self.request(67, "Right");
            }
            67 => {
                if location != Location::local(base) {
                    return Err("Right in History menu navigated the panel".into());
                }
                self.request(68, "Escape");
            }
            68 => {
                return Ok(true);
            }
            _ => return Err(format!("Unexpected stage {}", self.stage)),
        }
        Ok(false)
    }
}
