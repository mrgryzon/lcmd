pub(crate) mod arrow_navigation_smoke;
mod delta_perf;
pub(crate) mod doc_shots;
pub(crate) mod layout_smoke;
mod memory_perf;
pub(crate) mod multi_rename_smoke;
pub(crate) mod perf_scenario;
pub(crate) mod quick_filter_smoke;

use gtk::gdk::prelude::PaintableExt;
use gtk::prelude::*;
use lcmd_core::Location;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::panel::entry_object::EntryObject;
use crate::window::LcmdWindow;

#[derive(Default)]
pub struct ThumbnailSmoke {
    stage: u8,
    started: Option<Instant>,
}

impl ThumbnailSmoke {
    pub fn stage(&self) -> u8 {
        self.stage
    }

    pub fn step(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        let panel = window.panel(lcmd_core::Side::Left);
        match self.stage {
            0 => {
                let count = panel
                    .entries()
                    .iter()
                    .filter(|entry| entry.name.to_string_lossy().ends_with(".png"))
                    .count();
                if count != 50 {
                    return Err(format!("Expected 50 PNGs, found {count}"));
                }
                window.dispatch(lcmd_core::Msg::SwitchActiveTo(lcmd_core::Side::Left));
                window.dispatch(lcmd_core::Msg::SetViewMode("thumbnails".into()));
                self.started = Some(Instant::now());
                eprintln!("thumbnail-smoke: mode-start");
                self.stage = 1;
            }
            1 if self
                .started
                .is_some_and(|time| time.elapsed() >= Duration::from_millis(800)) =>
            {
                if !panel.is_thumbnail_mode() || !panel.is_brief() {
                    return Err("Thumbnail grid was not displayed".into());
                }
                let style = libadwaita::StyleManager::default();
                let dark = style.is_dark();
                let contrast = style.is_high_contrast();
                eprintln!("thumbnail-smoke: dark={dark} high-contrast={contrast}");
                if let Ok(theme) = std::env::var("LCMD_THUMBNAIL_THEME")
                    && dark != (theme == "dark")
                {
                    return Err(format!("Requested {theme} theme, dark={dark}"));
                }
                if std::env::var("ADW_DEBUG_HIGH_CONTRAST").as_deref() == Ok("1") && !contrast {
                    return Err("High contrast was requested but not enabled".into());
                }
                panel.selection().set_selected(0);
                if !panel.grid().grab_focus() {
                    return Err("Thumbnail grid could not receive focus".into());
                }
                self.stage = 2;
                eprintln!("thumbnail-smoke: Down");
            }
            2 if panel.selection().selected() == 1 => {
                self.stage = 3;
                eprintln!("thumbnail-smoke: Tab-right");
            }
            3 if window.active() == lcmd_core::Side::Right => {
                let focus = gtk::prelude::GtkWindowExt::focus(window)
                    .ok_or("No GTK focus after switching panels")?;
                let left_grid = panel.grid();
                let right_view = window.panel(lcmd_core::Side::Right).view();
                let in_left = focus == left_grid || focus.is_ancestor(&left_grid);
                let in_right = focus == right_view || focus.is_ancestor(&right_view);
                eprintln!("thumbnail-smoke: after Tab focus-left={in_left} focus-right={in_right}");
                if !in_right {
                    return Err("Tab switched the active panel without moving focus to it".into());
                }
                self.stage = 4;
                eprintln!("thumbnail-smoke: Tab-left");
            }
            4 if window.active() == lcmd_core::Side::Left => {
                self.stage = 5;
                eprintln!("thumbnail-smoke: browse");
            }
            5 if panel.selection().selected() + 1 == panel.selection().n_items() => {
                self.stage = 6;
                self.started = Some(Instant::now());
                eprintln!("thumbnail-smoke: reached last item");
            }
            6 if self
                .started
                .is_some_and(|time| time.elapsed() >= Duration::from_secs(1)) =>
            {
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }
}

#[allow(clippy::too_many_lines)]
pub fn tabs_test(window: &LcmdWindow) -> Result<(), String> {
    let side = window.active();
    let initial = window.state_snapshot();
    let first_id = initial.panel(side).tabs[0].id;
    let original_view = initial.panel(side).tabs[0].view_mode.clone();
    let initial_count = initial.panel(side).tabs.len();

    gio::prelude::ActionGroupExt::activate_action(window, "new-tab", None);
    if window.state_snapshot().panel(side).tabs.len() != initial_count + 1 {
        return Err("Ctrl+T did not create a duplicate tab".into());
    }
    gio::prelude::ActionGroupExt::activate_action(window, "close-tab", None);
    gio::prelude::ActionGroupExt::activate_action(window, "reopen-tab", None);
    if window.state_snapshot().panel(side).tabs.len() != initial_count + 1 {
        return Err("Ctrl+Shift+T did not reopen the closed tab".into());
    }
    gio::prelude::ActionGroupExt::activate_action(window, "close-tab", None);
    gio::prelude::ActionGroupExt::activate_action(window, "tab-1", None);
    gio::prelude::ActionGroupExt::activate_action(window, "next-tab", None);
    if window.state_snapshot().panel(side).active_tab != 1 {
        return Err("Ctrl+Tab did not switch to the next tab".into());
    }
    gio::prelude::ActionGroupExt::activate_action(window, "previous-tab", None);
    if window.state_snapshot().panel(side).active_tab != 0 {
        return Err("Ctrl+Shift+Tab did not switch to the previous tab".into());
    }

    window.dispatch(lcmd_core::Msg::SelectTab { side, index: 0 });
    window.dispatch(lcmd_core::Msg::SetSort(lcmd_core::SortSpec {
        key: lcmd_core::SortKey::Size,
        ascending: false,
        ..lcmd_core::SortSpec::default()
    }));
    let first_sort = window.state_snapshot().panel(side).tabs[0].sort.clone();

    window.dispatch(lcmd_core::Msg::SwitchActiveTo(side));
    let temp = std::env::temp_dir();
    window.dispatch(lcmd_core::Msg::OpenTabAt(Location::local(&temp)));
    window.dispatch(lcmd_core::Msg::SetSort(lcmd_core::SortSpec {
        key: lcmd_core::SortKey::Name,
        ascending: false,
        ..lcmd_core::SortSpec::default()
    }));
    window.dispatch(lcmd_core::Msg::SetViewMode("brief".into()));
    let state = window.state_snapshot();
    let panel_state = state.panel(side);
    let background_tab = panel_state.active_tab();
    let background_tab_id = background_tab.id;
    if panel_state.tabs.len() < 2
        || panel_state.tabs[0].sort != first_sort
        || panel_state.tabs[0].view_mode != original_view
        || panel_state.active_tab().location != Location::local(&temp)
    {
        return Err("Tabs did not retain independent locations, sort, and view state".into());
    }
    window.dispatch(lcmd_core::Msg::Refresh);
    let generation = window
        .state_snapshot()
        .panel(side)
        .active_tab()
        .listing
        .generation;
    window.dispatch(lcmd_core::Msg::SelectTab { side, index: 0 });
    window.dispatch(lcmd_core::Msg::ListingChunk {
        side,
        tab_id: background_tab_id,
        r#gen: generation,
        entries: vec![lcmd_core::Entry {
            name: "step12-render-check".into(),
            location: Location::local(temp.join("step12-render-check")),
            kind: lcmd_core::EntryKind::File,
            size: Some(1),
            modified: None,
            created: None,
            attrs: lcmd_core::Attrs::default(),
            content_type: None,
            extra: lcmd_core::Properties::default(),
        }],
    });
    if window
        .panel(side)
        .tab_content(background_tab_id)
        .is_none_or(|content| {
            content
                .entries()
                .iter()
                .all(|entry| entry.name != "step12-render-check")
        })
    {
        return Err("A background tab listing update rendered into the wrong tab".into());
    }

    let background_index = window
        .state_snapshot()
        .panel(side)
        .tabs
        .iter()
        .position(|tab| tab.id == background_tab_id)
        .ok_or("The background tab disappeared before navigation")?;
    window.dispatch(lcmd_core::Msg::SelectTab {
        side,
        index: background_index,
    });
    window.dispatch(lcmd_core::Msg::SwitchActiveTo(side));
    window.dispatch(lcmd_core::Msg::Navigate(Location::local("/")));
    let state = window.state_snapshot();
    if state.panel(side).tabs.len() != initial_count + 1
        || state.panel(side).active_tab().id != background_tab_id
        || state.panel(side).active_tab().location != Location::local("/")
    {
        return Err(format!(
            "Navigation did not stay in the selected tab (tabs: {}, active: {}, locations: {:?})",
            state.panel(side).tabs.len(),
            state.panel(side).active_tab,
            state
                .panel(side)
                .tabs
                .iter()
                .map(|tab| tab.location.to_string())
                .collect::<Vec<_>>(),
        ));
    }
    let new_tab_id = state.panel(side).active_tab().id;
    window.dispatch(lcmd_core::Msg::CloseTab {
        side,
        tab_id: new_tab_id,
    });
    window.dispatch(lcmd_core::Msg::ReopenClosedTab);
    if window.state_snapshot().panel(side).active_tab().location != Location::local("/") {
        return Err("Reopening a closed tab did not restore its location".into());
    }
    let tab_count = window.state_snapshot().panel(side).tabs.len();
    if usize::try_from(window.panel(side).tab_view().n_pages()).ok() != Some(tab_count) {
        return Err("The AdwTabView pages do not match reducer tabs".into());
    }
    if window
        .panel(side)
        .tab_pages()
        .iter()
        .all(|(content, _)| content.tab_id() != first_id)
    {
        return Err("The first tab page was not retained".into());
    }
    let moved_id = window.state_snapshot().panel(side).active_tab().id;
    let target_side = side.other();
    let target_position = window.state_snapshot().panel(target_side).tabs.len();
    window.dispatch(lcmd_core::Msg::MoveTab {
        from: side,
        to: target_side,
        tab_id: moved_id,
        position: target_position,
    });
    let state = window.state_snapshot();
    if state
        .panel(target_side)
        .tabs
        .iter()
        .all(|tab| tab.id != moved_id)
        || usize::try_from(window.panel(target_side).tab_view().n_pages()).ok()
            != Some(state.panel(target_side).tabs.len())
    {
        return Err("Moving a tab between panels did not update its AdwTabView".into());
    }
    Ok(())
}

/// Decodes every picture of the active panel's folder as the viewer does: a
/// package that lacks a decoder or its library fails here (the `AppImage`'s
/// smoke test runs it).
pub fn pictures_test(window: &LcmdWindow) -> Result<(), String> {
    let mut decoded = 0;
    for entry in window.panel(window.active()).entries() {
        let lcmd_core::Location::Local(path) = &entry.location else {
            continue;
        };
        if !lcmd_core::image::is_picture_name(&entry.name) {
            continue;
        }
        let name = entry.name.to_string_lossy();
        let bytes = std::fs::read(path).map_err(|error| format!("{name}: {error}"))?;
        let picture =
            crate::viewer::pictures::load(bytes, &entry.name, &lcmd_core::CancelToken::default())
                .map_err(|error| format!("{name}: {error}"))?;
        println!("{name}: {} × {}", picture.size.0, picture.size.1);
        decoded += 1;
    }
    if decoded == 0 {
        return Err("no picture in the folder".to_owned());
    }
    Ok(())
}

pub fn marking_test(window: &LcmdWindow) -> Result<(), String> {
    let panel = window.panel(window.active());
    let selection = panel.selection();
    let first = (0..selection.n_items())
        .find(|&index| {
            selection
                .item(index)
                .and_downcast::<EntryObject>()
                .and_then(|object| object.entry())
                .is_some()
        })
        .ok_or("Missing entries")?;
    selection.set_selected(first);
    for _ in 0..3 {
        gio::prelude::ActionGroupExt::activate_action(window, "mark", None);
    }
    let count = (0..selection.n_items())
        .filter(|&index| {
            selection
                .item(index)
                .and_downcast::<EntryObject>()
                .is_some_and(|object| object.marked())
        })
        .count();
    if count != 3 {
        return Err(format!("Expected three marks, got {count}"));
    }
    let column = panel
        .view()
        .columns()
        .item(2)
        .and_downcast::<gtk::ColumnViewColumn>()
        .ok_or("Missing size column")?;
    panel
        .view()
        .sort_by_column(Some(&column), gtk::SortType::Descending);
    let sizes: Vec<_> = (0..selection.n_items())
        .filter_map(|index| {
            selection
                .item(index)
                .and_downcast::<EntryObject>()
                .and_then(|object| object.entry())
                .filter(|entry| !entry.is_dir())
                .and_then(|entry| entry.size)
        })
        .collect();
    if !sizes.windows(2).all(|pair| pair[0] >= pair[1]) {
        return Err("Size sorting failed".into());
    }
    window.dispatch(lcmd_core::Msg::QuickSearch("rep".into()));
    if panel
        .selected_entry()
        .is_none_or(|entry| entry.name != "report.txt")
    {
        return Err("Quick search did not select report.txt".into());
    }
    window.dispatch(lcmd_core::Msg::SetViewMode("brief".into()));
    if !panel.is_brief() {
        return Err("Brief view not selected".into());
    }
    test_keyboard_marks(window)?;
    test_mouse_marks(window)?;
    test_custom_columns(window)?;
    Ok(())
}

fn test_keyboard_marks(window: &LcmdWindow) -> Result<(), String> {
    let panel = window.panel(window.active());
    let selection = panel.selection();
    let entries: Vec<_> = (0..selection.n_items())
        .filter_map(|index| {
            selection
                .item(index)
                .and_downcast::<EntryObject>()
                .and_then(|object| object.entry())
                .map(|entry| (index, entry.key()))
        })
        .take(3)
        .collect();
    if entries.len() != 3 {
        return Err("Keyboard mark test needs three entries".into());
    }

    // The list table needs one item per step; the grid's steps depend on its
    // column count and are covered by the GUI tests in `grid_navigation_tests`.
    for mode in ["full", "brief", "thumbnails"] {
        window.dispatch(lcmd_core::Msg::SetViewMode(mode.into()));
        window.dispatch(lcmd_core::Msg::ClearMarks);
        selection.set_selected(entries[0].0);
        window.dispatch(lcmd_core::Msg::ToggleMarkEntry(entries[1].1.clone()));

        let list_steps: &[(&str, usize, [bool; 3])] = if mode == "full" {
            &[
                ("range-down", 1, [true, true, false]),
                ("range-down", 2, [true, false, false]),
                ("range-up", 1, [true, false, true]),
                ("range-up", 0, [true, true, true]),
                ("range-down", 1, [false, true, true]),
                ("range-up", 0, [false, false, true]),
                ("down", 1, [false, false, true]),
                ("up", 0, [false, false, true]),
            ]
        } else {
            &[]
        };
        for &(action, selected, expected) in list_steps {
            gio::prelude::ActionGroupExt::activate_action(window, action, None);
            let state = window.state_snapshot();
            let marks = &state.active_tab().marks;
            let actual = entries
                .iter()
                .map(|(_, key)| marks.contains(key))
                .collect::<Vec<_>>();
            if selection.selected() != entries[selected].0 || actual != expected {
                return Err(format!(
                    "{action} in {mode}: selected {}, marks {actual:?}; expected {}, {expected:?}",
                    selection.selected(),
                    entries[selected].0
                ));
            }
        }

        // At an edge Shift+arrow toggles the cursor item and the cursor stays.
        window.dispatch(lcmd_core::Msg::ClearMarks);
        let last = selection.n_items() - 1;
        let last_key = selection
            .item(last)
            .and_downcast::<EntryObject>()
            .and_then(|object| object.entry())
            .map(|entry| entry.key());
        for (action, position, key) in [
            ("range-down", last, last_key),
            (
                "range-up",
                0,
                (entries[0].0 == 0).then(|| entries[0].1.clone()),
            ),
        ] {
            selection.set_selected(position);
            for expected in [true, false] {
                gio::prelude::ActionGroupExt::activate_action(window, action, None);
                let marked = key
                    .as_ref()
                    .is_some_and(|key| window.state_snapshot().active_tab().marks.contains(key));
                if selection.selected() != position || (key.is_some() && marked != expected) {
                    return Err(format!(
                        "{action} at the edge in {mode}: selected {}, marked {marked}",
                        selection.selected()
                    ));
                }
            }
        }
    }
    Ok(())
}

fn test_mouse_marks(window: &LcmdWindow) -> Result<(), String> {
    let panel = window.panel(window.active());
    let selection = panel.selection();
    let entries: Vec<_> = (0..selection.n_items())
        .filter_map(|index| {
            selection
                .item(index)
                .and_downcast::<EntryObject>()
                .and_then(|object| object.entry())
                .map(|entry| (index, entry.key()))
        })
        .take(3)
        .collect();
    if entries.len() != 3 {
        return Err("Mouse mark test needs three entries".into());
    }
    for mode in ["full", "brief"] {
        window.dispatch(lcmd_core::Msg::SetViewMode(mode.into()));
        window.dispatch(lcmd_core::Msg::ClearMarks);
        selection.set_selected(entries[0].0);
        panel.mark_click(entries[0].1.clone(), gtk::gdk::ModifierType::CONTROL_MASK);
        panel.mark_click(entries[0].1.clone(), gtk::gdk::ModifierType::CONTROL_MASK);
        if selection
            .item(entries[0].0)
            .and_downcast::<EntryObject>()
            .is_none_or(|entry| entry.marked())
        {
            return Err(format!(
                "Ctrl-click did not toggle the current row in {mode}"
            ));
        }
        window.dispatch(lcmd_core::Msg::ToggleMarkEntry(entries[1].1.clone()));
        panel.mark_click(entries[2].1.clone(), gtk::gdk::ModifierType::SHIFT_MASK);
        for (index, _) in &entries {
            if selection
                .item(*index)
                .and_downcast::<EntryObject>()
                .is_none_or(|entry| !entry.marked())
            {
                return Err(format!("Shift-click did not mark the range in {mode}"));
            }
        }
        if panel
            .selected_entry()
            .is_none_or(|entry| entry.key() != entries[2].1)
        {
            return Err(format!("Shift-click did not move the cursor in {mode}"));
        }
        panel.mark_click(entries[0].1.clone(), gtk::gdk::ModifierType::SHIFT_MASK);
        if entries.iter().any(|(index, _)| {
            selection
                .item(*index)
                .and_downcast::<EntryObject>()
                .is_none_or(|entry| !entry.marked())
        }) || selection.selected() != entries[0].0
        {
            return Err(format!(
                "Reverse Shift-click did not retain marks in {mode}"
            ));
        }
    }
    Ok(())
}

fn test_custom_columns(window: &LcmdWindow) -> Result<(), String> {
    let saved = window.view_modes();
    let mut custom = lcmd_core::ViewModeConfig {
        id: "test-custom".into(),
        name: "Test custom".into(),
        ..lcmd_core::ViewModeConfig::default()
    };
    custom.columns = [("size", 137, true), ("name", 220, true), ("ext", 70, false)]
        .into_iter()
        .map(|(id, width, visible)| lcmd_core::ColumnConfig {
            id: id.into(),
            width,
            visible,
            ..lcmd_core::ColumnConfig::default()
        })
        .collect();
    window.set_view_modes(vec![lcmd_core::ViewModeConfig::default(), custom]);
    window.dispatch(lcmd_core::Msg::SetViewMode("full".into()));
    let panel = window.panel(window.active());
    let full_size = panel
        .view()
        .columns()
        .item(2)
        .and_downcast::<gtk::ColumnViewColumn>()
        .ok_or("Missing full size column")?;
    full_size.set_fixed_width(151);
    window.dispatch(lcmd_core::Msg::SetViewMode("test-custom".into()));
    if window
        .view_modes()
        .iter()
        .find(|mode| mode.id == "full")
        .and_then(|mode| mode.columns.iter().find(|column| column.id == "size"))
        .is_none_or(|column| column.width != 151)
    {
        return Err("An unchanged panel overwrote the resized Full width".into());
    }
    let panel = window.panel(window.active());
    let columns = panel.view().columns();
    let first = columns
        .item(0)
        .and_downcast::<gtk::ColumnViewColumn>()
        .ok_or("Missing custom size column")?;
    let second = columns
        .item(1)
        .and_downcast::<gtk::ColumnViewColumn>()
        .ok_or("Missing custom name column")?;
    let third = columns
        .item(2)
        .and_downcast::<gtk::ColumnViewColumn>()
        .ok_or("Missing custom ext column")?;
    if panel.column_id(&first).as_deref() != Some("size")
        || first.fixed_width() != 137
        || panel.column_id(&second).as_deref() != Some("name")
        || second.fixed_width() != 220
        || panel.column_id(&third).as_deref() != Some("ext")
        || third.is_visible()
    {
        return Err("Custom column ordering, widths or visibility not applied".into());
    }
    panel
        .view()
        .sort_by_column(Some(&first), gtk::SortType::Descending);
    if window.tab_settings(window.active()).0.key != lcmd_core::SortKey::Size {
        return Err("Reordered column sorts by the wrong key".into());
    }
    first.set_fixed_width(189);
    window.dispatch(lcmd_core::Msg::SetViewMode("full".into()));
    window.dispatch(lcmd_core::Msg::SetViewMode("test-custom".into()));
    if first.fixed_width() != 189 {
        return Err("Custom width was not remembered after switching modes".into());
    }
    let modes = window.view_modes();
    if modes
        .iter()
        .find(|mode| mode.id == "test-custom")
        .and_then(|mode| mode.columns.iter().find(|column| column.id == "size"))
        .is_none_or(|column| column.width != 189)
    {
        return Err("Custom width was not saved to configuration".into());
    }
    window.set_view_modes(saved);
    window.dispatch(lcmd_core::Msg::SetViewMode("brief".into()));
    Ok(())
}

#[derive(Default)]
pub struct SelfTest {
    stage: u8,
    original: Option<Location>,
    child: Option<Location>,
    navigation: bool,
    watched_file: Option<PathBuf>,
    watch_started: Option<Instant>,
    selected: Option<Location>,
}

impl SelfTest {
    pub fn navigation() -> Self {
        let mut test = Self::default();
        test.navigation = true;
        test
    }

    #[allow(clippy::too_many_lines)]
    pub fn step(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        if window.is_loading() {
            return Ok(false);
        }
        if let Some(error) = window.listing_error() {
            return Err(error);
        }
        match self.stage {
            0 => {
                let active = window.active();
                gio::prelude::ActionGroupExt::activate_action(window, "switch-panel", None);
                if window.active() != active.other() {
                    return Err("Tab did not switch panels".into());
                }
                gio::prelude::ActionGroupExt::activate_action(window, "switch-panel", None);
                let panel = window.panel(active);
                let selection = panel.selection();
                let target = (0..selection.n_items()).find(|&index| {
                    selection
                        .item(index)
                        .and_downcast::<EntryObject>()
                        .and_then(|object| object.entry())
                        .is_some_and(|entry| entry.is_dir())
                });
                let Some(target) = target else {
                    self.stage = 5;
                    return Ok(!self.navigation);
                };
                gio::prelude::ActionGroupExt::activate_action(window, "home", None);
                for _ in 0..target {
                    gio::prelude::ActionGroupExt::activate_action(window, "down", None);
                }
                let child = panel.selected_entry().ok_or("Could not select directory")?;
                self.original = Some(window.location(active));
                self.child = Some(child.location.clone());
                gio::prelude::ActionGroupExt::activate_action(window, "open", None);
                self.stage = 1;
                Ok(false)
            }
            1 => {
                if Some(window.location(window.active())) != self.child {
                    return Err("Enter did not navigate".into());
                }
                gio::prelude::ActionGroupExt::activate_action(window, "parent", None);
                self.stage = 2;
                Ok(false)
            }
            2 => {
                if Some(window.location(window.active())) != self.original {
                    return Err("Backspace did not navigate to parent".into());
                }
                let selected = window
                    .panel(window.active())
                    .selected_entry()
                    .map(|entry| entry.location.clone());
                if selected != self.child {
                    return Err("Backspace did not restore the cursor".into());
                }
                self.stage = 3;
                Ok(!self.navigation)
            }
            3 => {
                gio::prelude::ActionGroupExt::activate_action(window, "edit-path", None);
                let entry = window.path_entry();
                entry.set_text("/lcmd-nonexistent-directory-for-navigation-test");
                entry.emit_by_name::<()>("activate", &[]);
                if !entry.has_css_class("error") {
                    return Err("Invalid path did not show an error".into());
                }
                entry.set_text(&self.child.as_ref().unwrap().to_string());
                entry.emit_by_name::<()>("activate", &[]);
                self.stage = 4;
                Ok(false)
            }
            4 => {
                if Some(window.location(window.active())) != self.child {
                    return Err("Path entry did not navigate".into());
                }
                gio::prelude::ActionGroupExt::activate_action(window, "parent", None);
                self.stage = 5;
                Ok(false)
            }
            5 => {
                if self.original.is_some()
                    && Some(window.location(window.active())) != self.original
                {
                    return Err("Parent navigation did not navigate".into());
                }
                let panel = window.panel(window.active());
                let selection = panel.selection();
                let index = (0..selection.n_items())
                    .find(|&index| {
                        selection
                            .item(index)
                            .and_downcast::<EntryObject>()
                            .and_then(|object| object.entry())
                            .is_some()
                    })
                    .ok_or("Watcher test needs an existing entry")?;
                selection.set_selected(index);
                self.selected = panel.selected_entry().map(|entry| entry.location.clone());
                let Location::Local(directory) = window.location(window.active()) else {
                    return Err("Watcher test needs a local directory".into());
                };
                let path = directory.join(format!(".lcmd-watch-test-{}", std::process::id()));
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .map_err(|error| error.to_string())?;
                self.watched_file = Some(path);
                self.watch_started = Some(Instant::now());
                self.stage = 6;
                Ok(false)
            }
            6 => {
                let path = self.watched_file.as_ref().unwrap();
                let panel = window.panel(window.active());
                let position = (0..panel.selection().n_items()).find(|&index| {
                    panel
                        .selection()
                        .item(index)
                        .and_downcast::<EntryObject>()
                        .and_then(|object| object.entry())
                        .is_some_and(|entry| entry.location == Location::local(path))
                });
                if let Some(position) = position {
                    if panel.selected_entry().map(|entry| entry.location.clone()) != self.selected {
                        return Err("Watcher changed cursor on insertion".into());
                    }
                    panel.selection().set_selected(position);
                    std::fs::remove_file(path).map_err(|error| error.to_string())?;
                    self.watch_started = Some(Instant::now());
                    self.stage = 7;
                } else if self.watch_started.unwrap().elapsed() >= Duration::from_secs(1) {
                    return Err("Watcher did not insert file within one second".into());
                }
                Ok(false)
            }
            _ => {
                let panel = window.panel(window.active());
                let path = self.watched_file.as_ref().unwrap();
                let found = (0..panel.selection().n_items()).any(|index| {
                    panel
                        .selection()
                        .item(index)
                        .and_downcast::<EntryObject>()
                        .and_then(|object| object.entry())
                        .is_some_and(|entry| entry.location == Location::local(path))
                });
                if !found {
                    if panel.selected_entry().is_none() {
                        return Err("Watcher did not select a neighbour after removal".into());
                    }
                    self.watched_file = None;
                    return Ok(true);
                }
                if self.watch_started.unwrap().elapsed() >= Duration::from_secs(1) {
                    return Err("Watcher did not remove file within one second".into());
                }
                Ok(false)
            }
        }
    }
}

impl Drop for SelfTest {
    fn drop(&mut self) {
        if let Some(path) = &self.watched_file {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[derive(Default)]
pub struct ViewerSmoke {
    stage: u8,
    restored_at: Option<Instant>,
}

fn smoke_widgets(root: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    let mut result = vec![root.as_ref().clone()];
    let mut index = 0;
    while index < result.len() {
        let mut child = result[index].first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            result.push(widget);
        }
        index += 1;
    }
    result
}

fn smoke_select(window: &LcmdWindow, name: &str) -> Result<(), String> {
    let selection = window.panel(window.active()).selection();
    let index = (0..selection.n_items())
        .find(|&index| {
            selection
                .item(index)
                .and_downcast::<EntryObject>()
                .and_then(|object| object.entry())
                .is_some_and(|entry| entry.name == name)
        })
        .ok_or_else(|| format!("Missing fixture {name}"))?;
    selection.set_selected(index);
    Ok(())
}

fn smoke_viewer() -> Option<gtk::Window> {
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
        .find(|window| {
            window
                .title()
                .is_some_and(|title| title.starts_with("Viewer — "))
        })
}

/// Closes the viewer shown by `smoke_viewer`: the inline viewer lives in the
/// main window itself, a separate viewer is a window of its own.
fn smoke_close(window: &LcmdWindow, viewer: &gtk::Window) {
    if viewer == window.upcast_ref::<gtk::Window>() {
        crate::viewer::viewer_integration::close_inline(window);
    } else {
        viewer.close();
    }
}

fn smoke_stack(root: &impl IsA<gtk::Widget>, mode: &str) -> Option<gtk::Stack> {
    smoke_widgets(root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Stack>().ok())
        .find(|stack| stack.visible_child_name().as_deref() == Some(mode))
}

fn smoke_text(root: &impl IsA<gtk::Widget>, text: &str) -> bool {
    smoke_widgets(root).into_iter().any(|widget| {
        widget
            .downcast::<gtk::ListView>()
            .ok()
            .and_then(|list| list.model())
            .is_some_and(|model| {
                (0..model.n_items()).any(|index| {
                    model
                        .item(index)
                        .and_downcast::<gtk::StringObject>()
                        .is_some_and(|item| item.string().contains(text))
                })
            })
    })
}

fn smoke_image(root: &impl IsA<gtk::Widget>) -> bool {
    smoke_stack(root, "image").is_some()
        && smoke_widgets(root).into_iter().any(|widget| {
            widget
                .downcast::<gtk::Picture>()
                .is_ok_and(|picture| picture.paintable().is_some())
        })
}

fn smoke_visible_area(widget: &gtk::Widget, min_width: f32, min_height: f32) -> bool {
    if !widget.is_mapped() {
        return false;
    }
    let Some(window) = widget.root().and_downcast::<gtk::Window>() else {
        return false;
    };
    let Some(bounds) = widget.compute_bounds(&window) else {
        return false;
    };
    let (mut left, mut top) = (bounds.x(), bounds.y());
    let (mut right, mut bottom) = (left + bounds.width(), top + bounds.height());
    let mut parent = widget.parent();
    while let Some(ancestor) = parent {
        let Some(bounds) = ancestor.compute_bounds(&window) else {
            return false;
        };
        left = left.max(bounds.x());
        top = top.max(bounds.y());
        right = right.min(bounds.x() + bounds.width());
        bottom = bottom.min(bounds.y() + bounds.height());
        parent = ancestor.parent();
    }
    right - left >= min_width && bottom - top >= min_height
}

fn smoke_visible_text(root: &impl IsA<gtk::Widget>, text: &str) -> bool {
    smoke_stack(root, "text").is_some()
        && smoke_widgets(root).into_iter().any(|widget| {
            widget.downcast_ref::<gtk::Label>().is_some_and(|label| {
                label.text().contains(text) && smoke_visible_area(&widget, 80.0, 12.0)
            })
        })
}

fn smoke_visible_image(root: &impl IsA<gtk::Widget>) -> bool {
    smoke_stack(root, "image").is_some()
        && smoke_widgets(root).into_iter().any(|widget| {
            widget
                .downcast_ref::<gtk::Picture>()
                .is_some_and(|picture| {
                    picture.paintable().is_some() && smoke_visible_area(&widget, 20.0, 20.0)
                })
        })
}

fn smoke_visible_hex(root: &impl IsA<gtk::Widget>, text: &str) -> bool {
    smoke_stack(root, "hex").is_some()
        && smoke_widgets(root).into_iter().any(|widget| {
            widget.downcast_ref::<gtk::TextView>().is_some_and(|view| {
                let buffer = view.buffer();
                buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), true)
                    .contains(text)
                    && smoke_visible_area(&widget, 80.0, 20.0)
            })
        })
}

fn smoke_highlight(root: &impl IsA<gtk::Widget>, text: &str) -> bool {
    smoke_widgets(root).into_iter().any(|widget| {
        widget
            .downcast::<gtk::Label>()
            .is_ok_and(|label| label.text().contains(text) && label.attributes().is_some())
    })
}

fn smoke_hex(root: &impl IsA<gtk::Widget>, text: &str) -> bool {
    smoke_stack(root, "hex").is_some()
        && smoke_widgets(root).into_iter().any(|widget| {
            widget.downcast::<gtk::TextView>().is_ok_and(|view| {
                let buffer = view.buffer();
                buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), true)
                    .contains(text)
            })
        })
}

fn smoke_snapshot(window: &impl IsA<gtk::Window>, name: &str) -> Result<bool, String> {
    if let Some(directory) = std::env::var_os("LCMD_VIEWER_SMOKE_SCREENSHOTS") {
        let path = PathBuf::from(directory).join(format!("{name}.png"));
        let Some(texture) = window_texture(window) else {
            return Ok(false);
        };
        texture
            .save_to_png(&path)
            .map_err(|error| error.to_string())?;
    }
    Ok(true)
}

impl ViewerSmoke {
    pub fn stage(&self) -> u8 {
        self.stage
    }

    #[allow(clippy::too_many_lines)]
    pub fn step(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        let active = window.active();
        let other = active.other();
        match self.stage {
            0 => {
                smoke_select(window, "a-text.txt")?;
                eprintln!("viewer-smoke: F3-text");
                self.stage = 1;
            }
            1 => {
                let Some(viewer) = smoke_viewer() else {
                    return Ok(false);
                };
                if smoke_stack(&viewer, "text").is_none() || !smoke_text(&viewer, "needle target") {
                    return Ok(false);
                }
                let search = smoke_widgets(&viewer)
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
                    .find(|entry| {
                        entry.placeholder_text().as_deref() == Some("Find text or hex bytes")
                    })
                    .ok_or("Missing viewer search entry")?;
                search.set_text("needle");
                search.emit_activate();
                self.stage = 2;
            }
            2 => {
                let viewer = smoke_viewer().ok_or("Viewer closed during search")?;
                let offset = smoke_widgets(&viewer)
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
                    .find(|entry| {
                        entry.placeholder_text().as_deref() == Some("Go to offset (decimal or 0x…)")
                    })
                    .ok_or("Missing viewer offset entry")?;
                if offset.text() != "0x6" || !smoke_highlight(&viewer, "needle target") {
                    return Ok(false);
                }
                if !smoke_snapshot(&viewer, "text-search")? {
                    return Ok(false);
                }
                // A real Escape key press closes the viewer in either mode.
                eprintln!("viewer-smoke: Esc-text");
                self.stage = 15;
            }
            15 => {
                if smoke_viewer().is_some() {
                    return Ok(false);
                }
                smoke_select(window, "b-image.png")?;
                eprintln!("viewer-smoke: F3-image");
                self.stage = 3;
            }
            3 => {
                let Some(viewer) = smoke_viewer() else {
                    return Ok(false);
                };
                if !viewer
                    .title()
                    .is_some_and(|title| title.ends_with("b-image.png"))
                    || !smoke_image(&viewer)
                {
                    return Ok(false);
                }
                if !smoke_snapshot(&viewer, "image")? {
                    return Ok(false);
                }
                // Q closes it as well.
                eprintln!("viewer-smoke: Esc-q-image");
                self.stage = 16;
            }
            16 => {
                if smoke_viewer().is_some() {
                    return Ok(false);
                }
                smoke_select(window, "a-text.txt")?;
                eprintln!("viewer-smoke: F3-hex");
                self.stage = 4;
            }
            4 => {
                let Some(viewer) = smoke_viewer() else {
                    return Ok(false);
                };
                if smoke_stack(&viewer, "text").is_none() || !smoke_text(&viewer, "needle target") {
                    return Ok(false);
                }
                let hex = smoke_widgets(&viewer)
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::ToggleButton>().ok())
                    .find(|button| button.widget_name() == "viewer-mode-hex")
                    .ok_or("Missing viewer hex mode button")?;
                hex.emit_clicked();
                self.stage = 5;
            }
            5 => {
                let viewer = smoke_viewer().ok_or("Viewer closed before hex rendering")?;
                if !smoke_hex(&viewer, "0000000000000000  61 6C 70 68 61 0A") {
                    return Ok(false);
                }
                if !smoke_snapshot(&viewer, "hex")? {
                    return Ok(false);
                }
                let offset = smoke_widgets(&viewer)
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
                    .find(|entry| {
                        entry.placeholder_text().as_deref() == Some("Go to offset (decimal or 0x…)")
                    })
                    .ok_or("Missing viewer offset entry")?;
                offset.set_text("0x6");
                let go = smoke_widgets(&viewer)
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
                    .find(|button| button.label().as_deref() == Some("Go"))
                    .ok_or("Missing viewer go-to button")?;
                go.emit_clicked();
                self.stage = 6;
            }
            6 => {
                let viewer = smoke_viewer().ok_or("Viewer closed during hex offset navigation")?;
                let offset = smoke_widgets(&viewer)
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
                    .find(|entry| {
                        entry.placeholder_text().as_deref() == Some("Go to offset (decimal or 0x…)")
                    })
                    .ok_or("Missing viewer offset entry")?;
                if offset.text() != "0x6"
                    || !smoke_hex(&viewer, "0000000000000006  6E 65 65 64 6C 65")
                {
                    return Ok(false);
                }
                if !smoke_snapshot(&viewer, "hex-offset")? {
                    return Ok(false);
                }
                offset.set_text("0x0");
                let go = smoke_widgets(&viewer)
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
                    .find(|button| button.label().as_deref() == Some("Go"))
                    .ok_or("Missing viewer go-to button")?;
                go.emit_clicked();
                self.stage = 7;
            }
            7 => {
                let viewer = smoke_viewer().ok_or("Viewer closed during hex search setup")?;
                let offset = smoke_widgets(&viewer)
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
                    .find(|entry| {
                        entry.placeholder_text().as_deref() == Some("Go to offset (decimal or 0x…)")
                    })
                    .ok_or("Missing viewer offset entry")?;
                if offset.text() != "0x0"
                    || !smoke_hex(&viewer, "0000000000000000  61 6C 70 68 61 0A")
                {
                    return Ok(false);
                }
                let search = smoke_widgets(&viewer)
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
                    .find(|entry| {
                        entry.placeholder_text().as_deref() == Some("Find text or hex bytes")
                    })
                    .ok_or("Missing viewer search entry")?;
                search.set_text("6E 65 65 64 6C 65");
                search.emit_activate();
                self.stage = 8;
            }
            8 => {
                let viewer = smoke_viewer().ok_or("Viewer closed during hex search")?;
                let offset = smoke_widgets(&viewer)
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
                    .find(|entry| {
                        entry.placeholder_text().as_deref() == Some("Go to offset (decimal or 0x…)")
                    })
                    .ok_or("Missing viewer offset entry")?;
                if offset.text() != "0x6"
                    || !smoke_hex(&viewer, "0000000000000006  6E 65 65 64 6C 65")
                {
                    return Ok(false);
                }
                if !smoke_snapshot(&viewer, "hex-search")? {
                    return Ok(false);
                }
                smoke_close(window, &viewer);
                self.stage = 17;
            }
            17 => {
                // A binary file opens as hex; real 1 / 2 key presses switch to
                // text and back, which used to abort on the NUL bytes.
                if smoke_viewer().is_some() {
                    return Ok(false);
                }
                smoke_select(window, "d-binary.bin")?;
                eprintln!("viewer-smoke: F3-binary");
                self.stage = 18;
            }
            18 => {
                let Some(viewer) = smoke_viewer() else {
                    return Ok(false);
                };
                if !smoke_hex(&viewer, "0000000000000000  00 FF FE") {
                    return Ok(false);
                }
                eprintln!("viewer-smoke: Key1-binary-text");
                self.stage = 19;
            }
            19 => {
                let viewer = smoke_viewer().ok_or("Viewer closed on binary text switch")?;
                if smoke_stack(&viewer, "text").is_none() || !smoke_text(&viewer, "second\u{2400}")
                {
                    return Ok(false);
                }
                if !smoke_snapshot(&viewer, "binary-text")? {
                    return Ok(false);
                }
                eprintln!("viewer-smoke: Key2-binary-hex");
                self.stage = 20;
            }
            20 => {
                let viewer = smoke_viewer().ok_or("Viewer closed on binary hex switch")?;
                if !smoke_hex(&viewer, "0000000000000000  00 FF FE") {
                    return Ok(false);
                }
                smoke_close(window, &viewer);
                self.stage = 21;
            }
            21 => {
                if smoke_viewer().is_some() {
                    return Ok(false);
                }
                smoke_select(window, "a-text.txt")?;
                eprintln!("viewer-smoke: CtrlQ-open");
                self.stage = 9;
            }
            9 => {
                if window.width() > 700
                    || window.height() > 500
                    || window.panels().orientation() != gtk::Orientation::Vertical
                {
                    return Ok(false);
                }
                let child = if other == lcmd_core::Side::Left {
                    window.panels().start_child()
                } else {
                    window.panels().end_child()
                };
                let Some(child) = child else { return Ok(false) };
                if child == *window.panel(other).upcast_ref::<gtk::Widget>()
                    || !smoke_visible_text(&child, "needle target")
                {
                    return Ok(false);
                }
                if !smoke_snapshot(window, "quick-text")? {
                    return Ok(false);
                }
                // Both changes happen before the debounce timer can fire.
                smoke_select(window, "b-image.png")?;
                smoke_select(window, "a-text.txt")?;
                if smoke_text(&child, "needle target") {
                    return Err("Rapid selection did not clear the old preview".into());
                }
                self.stage = 10;
            }
            10 => {
                let child = if other == lcmd_core::Side::Left {
                    window.panels().start_child()
                } else {
                    window.panels().end_child()
                }
                .ok_or("Preview pane disappeared")?;
                if !smoke_visible_text(&child, "needle target") {
                    return Ok(false);
                }
                smoke_select(window, "b-image.png")?;
                self.stage = 11;
            }
            11 => {
                let child = if other == lcmd_core::Side::Left {
                    window.panels().start_child()
                } else {
                    window.panels().end_child()
                }
                .ok_or("Preview pane disappeared")?;
                if !smoke_visible_image(&child) {
                    return Ok(false);
                }
                if !smoke_snapshot(window, "quick-image")? {
                    return Ok(false);
                }
                smoke_select(window, "c-binary.bin")?;
                self.stage = 12;
            }
            12 => {
                let child = if other == lcmd_core::Side::Left {
                    window.panels().start_child()
                } else {
                    window.panels().end_child()
                }
                .ok_or("Preview pane disappeared")?;
                if !smoke_visible_hex(&child, "0000000000000000  00 01 02") {
                    return Ok(false);
                }
                if !smoke_snapshot(window, "quick-hex")? {
                    return Ok(false);
                }
                smoke_select(window, "a-text.txt")?;
                eprintln!("viewer-smoke: CtrlQ-close");
                self.stage = 13;
            }
            13 => {
                let child = if other == lcmd_core::Side::Left {
                    window.panels().start_child()
                } else {
                    window.panels().end_child()
                };
                if child.as_ref() != Some(window.panel(other).upcast_ref::<gtk::Widget>()) {
                    return Ok(false);
                }
                self.restored_at = Some(Instant::now());
                self.stage = 14;
            }
            _ => {
                if self
                    .restored_at
                    .is_some_and(|at| at.elapsed() < Duration::from_millis(300))
                {
                    return Ok(false);
                }
                let child = if other == lcmd_core::Side::Left {
                    window.panels().start_child()
                } else {
                    window.panels().end_child()
                };
                if child.as_ref() != Some(window.panel(other).upcast_ref::<gtk::Widget>()) {
                    return Err("A cancelled preview replaced the restored panel".into());
                }
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub fn window_texture(window: &impl IsA<gtk::Window>) -> Option<gtk::gdk::Texture> {
    let window = window.as_ref();
    let renderer = window.native()?.renderer()?;
    let snapshot = gtk::Snapshot::new();
    gtk::WidgetPaintable::new(Some(window)).snapshot(
        &snapshot,
        f64::from(window.width()),
        f64::from(window.height()),
    );
    Some(renderer.render_texture(&snapshot.to_node()?, None))
}

pub fn capture_screenshot(
    window: &LcmdWindow,
    output: &Path,
    places: bool,
    background: Option<&gtk::gdk::Texture>,
    progress: Option<&gtk::gdk::Texture>,
) -> bool {
    if let Some(native) = window.native()
        && let Some(renderer) = native.renderer()
    {
        let snapshot = gtk::Snapshot::new();
        if let Some(background) = background {
            let width = f32::from(i16::try_from(window.width()).unwrap_or(i16::MAX));
            let height = f32::from(i16::try_from(window.height()).unwrap_or(i16::MAX));
            snapshot.append_texture(
                background,
                &gtk::graphene::Rect::new(0.0, 0.0, width, height),
            );
        } else {
            let paintable = gtk::WidgetPaintable::new(Some(window));
            paintable.snapshot(
                &snapshot,
                f64::from(window.width()),
                f64::from(window.height()),
            );
        }
        if let Some(progress) = progress {
            let width = f32::from(i16::try_from(progress.width()).unwrap_or(i16::MAX));
            let height = f32::from(i16::try_from(progress.height()).unwrap_or(i16::MAX));
            let parent_width = f32::from(i16::try_from(window.width()).unwrap_or(i16::MAX));
            let parent_height = f32::from(i16::try_from(window.height()).unwrap_or(i16::MAX));
            snapshot.append_texture(
                progress,
                &gtk::graphene::Rect::new(
                    ((parent_width - width) / 2.0).max(0.0),
                    ((parent_height - height) / 2.0).max(0.0),
                    width,
                    height,
                ),
            );
        }
        if places {
            let popover = if window.operation_widgets().1.is_visible() {
                window.operation_widgets().1.popover().unwrap()
            } else {
                window.places_popover()
            };
            let bounds = popover.compute_bounds(window);
            let max_x =
                i16::try_from((window.width() - popover.width() - 4).max(4)).unwrap_or(i16::MAX);
            let (x, y) = bounds.map_or((48.0, 90.0), |bounds| {
                (bounds.x().clamp(4.0, f32::from(max_x)), bounds.y().max(0.0))
            });
            snapshot.save();
            snapshot.translate(&gtk::graphene::Point::new(x, y));
            let popup = gtk::WidgetPaintable::new(Some(&popover));
            popup.snapshot(
                &snapshot,
                f64::from(popover.width()),
                f64::from(popover.height()),
            );
            snapshot.restore();
        }
        if let Some(node) = snapshot.to_node() {
            let texture = renderer.render_texture(&node, None);
            return texture.save_to_png(output).is_ok();
        }
    }
    eprintln!("Could not capture screenshot: {}", output.display());
    false
}
