pub(crate) mod color_setting;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;
pub(crate) mod pattern_prefs;
mod skin_rows;

mod column_chooser;
mod columns_editor;
mod editors;
mod keyboard;
mod pages;
mod panel_view;
mod plugin_settings_page;
mod plugins_page;
mod rows;
#[cfg(test)]
#[path = "tests/unit_tests.rs"]
mod tests;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::{Config, SettingsSchema};
use libadwaita as adw;
use libadwaita::prelude::*;

use self::editors::{
    add_associations_editor, add_bookmark_editor, add_color_rule_editor, add_saved_patterns_editor,
    icon_button, reset_page,
};
use self::keyboard::add_keyboard_groups;
pub(crate) use self::keyboard::smoke;
use self::pages::open_preferences;
use self::panel_view::{CaptureMode, CaptureSlot, add_panel_view_editor};
use self::rows::add_setting;
use crate::i18n::gettext;
use crate::window::LcmdWindow;

mod programs_editor;
mod toolbar_editor;
mod user_commands_editor;

/// Id of the in-window page.
const PAGE_ID: &str = "preferences";

pub fn install(window: &LcmdWindow) {
    let action = gio::SimpleAction::new("preferences", None);
    let weak = window.downgrade();
    action.connect_activate(move |_, _| {
        if let Some(window) = weak.upgrade() {
            present(&window);
        }
    });
    window.add_action(&action);
    // Opens Preferences on a named page (used by the self-test scenarios).
    let action = gio::SimpleAction::new("preferences-page", Some(glib::VariantTy::STRING));
    let weak = window.downgrade();
    action.connect_activate(move |_, parameter| {
        if let (Some(window), Some(page)) = (
            weak.upgrade(),
            parameter.and_then(|page| page.str().map(str::to_owned)),
        ) {
            present_page(&window, Some(&page));
        }
    });
    window.add_action(&action);
}

fn present(window: &LcmdWindow) {
    // One Preferences page inside the window: asking again takes the focus.
    if crate::window::inline_host::is_active(window, PAGE_ID) {
        crate::window::inline_host::focus_page(window, PAGE_ID);
        return;
    }
    present_page(window, None);
}

/// A preferences group whose rows take part in the Preferences search.
#[derive(Clone)]
struct SettingsGroup {
    widget: adw::PreferencesGroup,
    /// Rows hidden individually by the search.
    items: Rc<RefCell<Vec<gtk::Widget>>>,
    /// Search text of a group that is shown or hidden as a whole (editors
    /// made of several widgets).
    block_text: Rc<RefCell<Option<String>>>,
    /// Further search text of rows, such as of what they hold inside.
    keywords: Rc<RefCell<Vec<(gtk::Widget, String)>>>,
}

impl SettingsGroup {
    fn new(title: Option<&str>) -> Self {
        let widget = adw::PreferencesGroup::new();
        if let Some(title) = title {
            widget.set_title(title);
        }
        Self {
            widget,
            items: Rc::default(),
            block_text: Rc::default(),
            keywords: Rc::default(),
        }
    }

    /// Adds a row that the search can hide on its own.
    fn add_row(&self, row: &impl IsA<gtk::Widget>) {
        self.widget.add(row);
        self.items.borrow_mut().push(row.clone().upcast());
    }

    /// Makes the search find `row` by `text` too.
    fn add_keywords(&self, row: &impl IsA<gtk::Widget>, text: &str) {
        let row = row.clone().upcast();
        self.keywords.borrow_mut().push((row, text.to_lowercase()));
    }

    /// Adds a widget that is always shown with the group.
    fn add(&self, widget: &impl IsA<gtk::Widget>) {
        self.widget.add(widget);
    }
}

/// The subtitle of the row of `key`: its translated description, or nothing.
/// A setting without a description must not reach the translator with an empty
/// message (see `lcmd_core::i18n::gettext`).
pub(crate) fn description_text(key: &str) -> String {
    SettingsSchema::description(key).map_or_else(String::new, gettext)
}

/// Title and subtitle of a preferences row, lower-cased for matching.
fn row_text(widget: &gtk::Widget) -> String {
    let mut text = String::new();
    if let Some(row) = widget.downcast_ref::<adw::PreferencesRow>() {
        text.push_str(&row.title());
    }
    if let Some(row) = widget.downcast_ref::<adw::ActionRow>() {
        text.push(' ');
        text.push_str(&row.subtitle().unwrap_or_default());
    }
    text.to_lowercase()
}

/// One section of the continuous Preferences list: a heading, its groups and
/// its entry in the sidebar.
#[derive(Clone)]
struct Section {
    id: &'static str,
    /// The translated page title.
    title: String,
    root: gtk::Box,
    groups: Rc<RefCell<Vec<SettingsGroup>>>,
    sidebar_row: gtk::ListBoxRow,
}

impl Section {
    /// Starts a group in this section (shown in call order).
    fn new_group(&self, title: Option<&str>) -> SettingsGroup {
        let group = SettingsGroup::new(title);
        self.push_group(&group);
        group
    }

    /// Starts a group that the search shows or hides as a whole.
    fn new_block_group(&self, title: &str, description: &str, keywords: &str) -> SettingsGroup {
        let group = self.new_group(Some(title));
        group.widget.set_description(Some(description));
        *group.block_text.borrow_mut() =
            Some(format!("{title} {description} {keywords}").to_lowercase());
        group
    }

    fn push_group(&self, group: &SettingsGroup) {
        self.root.append(&group.widget);
        self.groups.borrow_mut().push(group.clone());
    }

    /// Shows the rows matching `query` (already lower-cased) and reports
    /// whether anything in the section is shown. A match on the section name
    /// shows the whole section.
    fn filter(&self, query: &str) -> bool {
        let whole = query.is_empty() || self.title.to_lowercase().contains(query);
        let mut any = false;
        for group in self.groups.borrow().iter() {
            let mut shown = whole
                || group
                    .block_text
                    .borrow()
                    .as_ref()
                    .is_some_and(|text| text.contains(query));
            for item in group.items.borrow().iter() {
                let matches = whole
                    || row_text(item).contains(query)
                    || group
                        .keywords
                        .borrow()
                        .iter()
                        .any(|(row, text)| row == item && text.contains(query));
                item.set_visible(matches);
                shown |= matches;
            }
            group.widget.set_visible(shown);
            any |= shown;
        }
        self.root.set_visible(any);
        any
    }
}

const SECTION_ICONS: &[(&str, &str)] = &[
    ("general", "preferences-system-symbolic"),
    ("appearance", "applications-graphics-symbolic"),
    ("panels", "view-dual-symbolic"),
    ("places", "user-bookmarks-symbolic"),
    ("toolbar", "view-list-symbolic"),
    ("user-commands", "system-run-symbolic"),
    ("keyboard", "input-keyboard-symbolic"),
    ("file-operations", "folder-symbolic"),
    ("archives", "package-x-generic-symbolic"),
    ("tool-windows", "window-new-symbolic"),
    ("network", "network-workgroup-symbolic"),
    ("terminal", "utilities-terminal-symbolic"),
    ("plugins", "application-x-addon-symbolic"),
];

/// How long a one-shot scroll waits for the page to be laid out; a callback that
/// never became ready (a page shorter than the viewport) would otherwise keep the
/// frame clock running for good.
const LAYOUT_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
/// Gap above a section heading when scrolled to it, and how far a heading
/// may be above the viewport top while its section is still the current one.
const SCROLL_MARGIN: f64 = 12.0;
const SPY_THRESHOLD: f64 = 40.0;

/// The widgets of an open Preferences dialog and the state tying the sidebar
/// to the scrolled list.
struct View {
    split: adw::NavigationSplitView,
    scrolled: gtk::ScrolledWindow,
    clamp: adw::Clamp,
    sidebar: gtk::ListBox,
    search: gtk::SearchEntry,
    status: adw::StatusPage,
    sections: Vec<Section>,
    /// True while an animation or a jump changes the scroll position.
    programmatic: Cell<bool>,
    /// The section the user clicked; shown as current until the user scrolls
    /// (the last sections are too short to reach the top of the viewport).
    pinned: Cell<Option<usize>>,
    animation: RefCell<Option<adw::TimedAnimation>>,
}

impl View {
    fn section_top(&self, index: usize) -> Option<f64> {
        let section = self.sections.get(index)?;
        let point = section
            .root
            .compute_point(&self.clamp, &gtk::graphene::Point::new(0.0, 0.0))?;
        Some(f64::from(point.y()))
    }

    fn highlight(&self, index: Option<usize>) {
        let row = index.and_then(|index| self.sections.get(index));
        if self.sidebar.selected_row().as_ref() != row.map(|section| &section.sidebar_row) {
            self.sidebar
                .select_row(row.map(|section| &section.sidebar_row));
        }
    }

    /// The section whose heading is at or above the top of the viewport.
    fn current_section(&self) -> Option<usize> {
        let adjustment = self.scrolled.vadjustment();
        let value = adjustment.value();
        let shown = |index: &usize| self.sections[*index].root.is_visible();
        if adjustment.upper() <= 0.0 {
            // Not laid out yet.
            return (0..self.sections.len()).find(shown);
        }
        if value >= adjustment.upper() - adjustment.page_size() - 1.0 && value > 0.0 {
            return (0..self.sections.len()).rfind(shown);
        }
        (0..self.sections.len())
            .filter(shown)
            .rfind(|index| {
                self.section_top(*index)
                    .is_some_and(|top| top - value <= SPY_THRESHOLD)
            })
            .or_else(|| (0..self.sections.len()).find(shown))
    }

    fn update_current(&self) {
        let current = self.pinned.get().or_else(|| self.current_section());
        self.highlight(current);
    }

    /// Scrolls so that the section's heading is at the top.
    fn scroll_to_section(self: &Rc<Self>, index: usize, animate: bool) {
        self.pinned.set(Some(index));
        self.highlight(Some(index));
        if self.split.is_collapsed() {
            self.split.set_show_content(true);
        }
        let view = self.clone();
        // The list may not be laid out yet (just opened, or the content page
        // was hidden): wait for a frame where the heading has a position.
        let began = std::time::Instant::now();
        self.scrolled.add_tick_callback(move |_, _| {
            let adjustment = view.scrolled.vadjustment();
            let ready = view.section_top(index).is_some()
                && adjustment.page_size() > 0.0
                && view.sections[index].root.height() > 0;
            if !ready {
                return if began.elapsed() > LAYOUT_WAIT {
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                };
            }
            let top = view.section_top(index).unwrap_or(0.0);
            let maximum = (adjustment.upper() - adjustment.page_size()).max(0.0);
            let target = (top - SCROLL_MARGIN).clamp(0.0, maximum);
            view.animate_to(target, animate);
            glib::ControlFlow::Break
        });
    }

    fn animate_to(self: &Rc<Self>, target: f64, animate: bool) {
        let adjustment = self.scrolled.vadjustment();
        if let Some(animation) = self.animation.borrow_mut().take() {
            animation.skip();
        }
        if !animate {
            self.programmatic.set(true);
            adjustment.set_value(target);
            self.programmatic.set(false);
            return;
        }
        // Weak: the view holds the animation.
        let view = Rc::downgrade(self);
        let callback = adw::CallbackAnimationTarget::new(move |value| {
            if let Some(view) = view.upgrade() {
                view.programmatic.set(true);
                view.scrolled.vadjustment().set_value(value);
                view.programmatic.set(false);
            }
        });
        let animation =
            adw::TimedAnimation::new(&self.scrolled, adjustment.value(), target, 250, callback);
        animation.set_easing(adw::Easing::EaseOutCubic);
        animation.play();
        *self.animation.borrow_mut() = Some(animation);
    }

    /// Filters the whole list; the sidebar dims sections without matches.
    fn apply_filter(&self, text: &str) {
        let query = text.trim().to_lowercase();
        let mut any = false;
        for section in &self.sections {
            let matches = section.filter(&query);
            section.sidebar_row.set_sensitive(matches);
            if let Some(entry) = section.sidebar_row.child() {
                entry.set_opacity(if matches { 1.0 } else { 0.4 });
            }
            any |= matches;
        }
        self.scrolled.set_visible(any);
        self.status.set_visible(!any);
        self.pinned.set(None);
        self.update_current();
    }
}

/// Where Preferences is shown.
#[derive(Clone)]
enum PreferencesHost {
    Dialog(adw::Dialog),
    /// A page of the main window's in-window host.
    Inline(glib::WeakRef<LcmdWindow>),
}

/// The Preferences dialog or page.
struct Preferences {
    host: PreferencesHost,
    /// The widget tree of the dialog or page.
    root: gtk::Widget,
    view: Rc<View>,
    capture: CaptureSlot,
}

impl Preferences {
    fn close(&self) {
        close_host(&self.host);
    }

    /// Sets the search text and filters immediately (the entry itself
    /// filters after a short delay).
    #[cfg(test)]
    fn search(&self, text: &str) {
        self.view.search.set_text(text);
        self.view.apply_filter(text);
    }
}

/// Test hook: shows Preferences on the Panels page and returns the dialog
/// with the widget tree holding its rows.
#[cfg(test)]
pub(crate) fn test_open_panels(window: &LcmdWindow) -> (Box<dyn Fn()>, gtk::Widget) {
    let preferences = present_page(window, Some("panels"));
    let host = preferences.host.clone();
    (
        Box::new(move || close_host(&host)),
        preferences.view.scrolled.clone().upcast(),
    )
}

/// Test hook: like [`test_open_panels`] for the Archives page.
#[cfg(test)]
pub(crate) fn test_open_archives(window: &LcmdWindow) -> (Box<dyn Fn()>, gtk::Widget) {
    let preferences = present_page(window, Some("archives"));
    let host = preferences.host.clone();
    (
        Box::new(move || close_host(&host)),
        preferences.view.scrolled.clone().upcast(),
    )
}

/// Test hook: like [`test_open_panels`] for the General page.
#[cfg(test)]
pub(crate) fn test_open_general(window: &LcmdWindow) -> (Box<dyn Fn()>, gtk::Widget) {
    let preferences = present_page(window, Some("general"));
    let host = preferences.host.clone();
    (
        Box::new(move || close_host(&host)),
        preferences.view.scrolled.clone().upcast(),
    )
}

/// Test hook: like [`test_open_general`] for the page `id`.
#[cfg(test)]
pub(crate) fn test_open_page(window: &LcmdWindow, id: &str) -> (Box<dyn Fn()>, gtk::Widget) {
    let preferences = present_page(window, Some(id));
    let host = preferences.host.clone();
    (
        Box::new(move || close_host(&host)),
        preferences.view.scrolled.clone().upcast(),
    )
}

fn close_host(host: &PreferencesHost) {
    match host {
        PreferencesHost::Dialog(dialog) => {
            dialog.close();
        }
        PreferencesHost::Inline(window) => {
            if let Some(window) = window.upgrade() {
                crate::window::inline_host::close(&window, PAGE_ID);
            }
        }
    }
}

/// Closes Preferences shown inside the main window.
fn close_inline(window: &LcmdWindow) {
    close_host(&PreferencesHost::Inline(window.downgrade()));
}

fn present_page(window: &LcmdWindow, page: Option<&str>) -> Preferences {
    open_preferences(window, page, None)
}

/// An open Preferences widget that follows changes of columns.
type ColumnsListener = Box<dyn Fn() -> bool>;
type ColumnsListeners = std::thread::LocalKey<RefCell<Vec<ColumnsListener>>>;

thread_local! {
    static COLUMNS_LISTENERS: RefCell<Vec<ColumnsListener>> = RefCell::default();
    static FIT_LISTENERS: RefCell<Vec<ColumnsListener>> = RefCell::default();
}

/// Calls `listener` after each change of the custom columns, until it answers
/// `false` (its widgets are gone).
fn on_custom_columns_changed(listener: impl Fn() -> bool + 'static) {
    COLUMNS_LISTENERS.with(|listeners| listeners.borrow_mut().push(Box::new(listener)));
}

/// The custom columns were saved: every open Preferences shows them again.
pub(crate) fn custom_columns_changed() {
    tell(&COLUMNS_LISTENERS);
}

/// Like [`on_custom_columns_changed`], for the columns the panels have room
/// for.
fn on_columns_fit_changed(listener: impl Fn() -> bool + 'static) {
    FIT_LISTENERS.with(|listeners| listeners.borrow_mut().push(Box::new(listener)));
}

/// The panels showed or hid columns: after a change of a view or of a width.
pub(crate) fn columns_fit_changed() {
    tell(&FIT_LISTENERS);
}

fn tell(registry: &'static ColumnsListeners) {
    let mut current = registry.with(RefCell::take);
    current.retain(|listener| listener());
    registry.with(|listeners| {
        let mut listeners = listeners.borrow_mut();
        current.append(&mut listeners);
        *listeners = current;
    });
}

fn window_weak(weak: &glib::WeakRef<LcmdWindow>) -> Option<LcmdWindow> {
    weak.upgrade()
}

fn save<T: serde::Serialize>(window: Option<LcmdWindow>, key: &str, value: T) {
    if let Some(window) = window
        && let Err(error) = window.save_config_setting(key, &value)
    {
        window.show_setting_error(&error);
    }
}

fn bool_setting(config: &Config, key: &str) -> Result<bool, String> {
    match key {
        "general.confirm_delete" => Ok(config.general.confirm_delete),
        "general.use_trash" => Ok(config.general.use_trash),
        "command_palette.similar_terms" => Ok(config.command_palette.similar_terms),
        "general.show_parent_entry" => Ok(config.general.show_parent_entry),
        "general.restore_all_windows" => Ok(config.general.restore_all_windows),
        "general.automount_removable" => Ok(config.general.automount_removable),
        "general.native_input" => Ok(config.general.native_input),
        "general.diagnostic_log" => Ok(config.general.diagnostic_log),
        "updates.check_automatically" => Ok(config.updates.check_automatically),
        "network.sftp_builtin" => Ok(config.network.sftp_builtin),
        "network.ftp_builtin" => Ok(config.network.ftp_builtin),
        "network.add_key_to_agent" => Ok(config.network.add_key_to_agent),
        "network.agent_key_confirm" => Ok(config.network.agent_key_confirm),
        "general.show_hidden" => Ok(config.general.show_hidden),
        "panels.git_status" => Ok(config.panels.git_status),
        "panels.sort_ignore_case" => Ok(config.panels.sort_ignore_case),
        "panels.sort_by_language" => Ok(config.panels.sort_by_language),
        "layout.auto_single_panel" => Ok(config.layout.auto_single_panel),
        "general.space_moves_cursor" => Ok(config.general.space_moves_cursor),
        "appearance.hide_inactive_cursor" => Ok(config.appearance.hide_inactive_cursor),
        "appearance.windows_file_icons" => Ok(config.appearance.windows_file_icons),
        "appearance.show_toolbar" => Ok(config.appearance.show_toolbar),
        "appearance.show_button_bar" => Ok(config.appearance.show_button_bar),
        "appearance.show_command_line" => Ok(config.appearance.show_command_line),
        "appearance.show_status_bars" => Ok(config.appearance.show_status_bars),
        "file_ops.confirm_copy" => Ok(config.file_ops.confirm_copy),
        "file_ops.confirm_move" => Ok(config.file_ops.confirm_move),
        "file_ops.verify_after_copy" => Ok(config.file_ops.verify_after_copy),
        "file_ops.follow_symlinks" => Ok(config.file_ops.follow_symlinks),
        "file_ops.native_copy" => Ok(config.file_ops.native_copy),
        "comments.keep_in_sync" => Ok(config.comments.keep_in_sync),
        "archives.enabled" => Ok(config.archives.enabled),
        "archives.enter_to_browse" => Ok(config.archives.enter_to_browse),
        "archives.confirm_open" => Ok(config.archives.confirm_open),
        "archives.thumbnails" => Ok(config.archives.thumbnails),
        "programs.run_on_enter" => Ok(config.programs.run_on_enter),
        "viewer.wrap_lines" => Ok(config.viewer.wrap_lines),
        "viewer.highlight_syntax" => Ok(config.viewer.highlight_syntax),
        "viewer.remember_view" => Ok(config.viewer.remember_view),
        "terminal.follow_active_directory" => Ok(config.terminal.follow_active_directory),
        "terminal.keep_command_line_focus" => Ok(config.terminal.keep_command_line_focus),
        _ => Err(format!("Unsupported boolean setting {key}")),
    }
}

fn text_setting(config: &Config, key: &str) -> Result<String, String> {
    match key {
        "general.date_format" => Ok(config.general.date_format.clone()),
        "general.editor_cmd" => Ok(config.general.editor_cmd.clone()),
        "appearance.mark_color" => Ok(config.appearance.mark_color.clone()),
        "terminal.command" => Ok(config.terminal.command.clone()),
        "terminal.shell" => Ok(config.terminal.shell.clone()),
        "terminal.external_command" => Ok(config.terminal.external_command.clone()),
        _ => Err(format!("Unsupported text setting {key}")),
    }
}

fn number_setting(config: &Config, key: &str) -> Result<u64, String> {
    match key {
        "file_ops.buffer_size_kib" => Ok(u64::from(config.file_ops.buffer_size_kib)),
        "file_ops.max_parallel_jobs" => Ok(u64::from(config.file_ops.max_parallel_jobs)),
        "appearance.icon_size" => Ok(u64::from(config.appearance.icon_size)),
        "appearance.thumbnail_size" => Ok(u64::from(config.appearance.thumbnail_size())),
        "archives.max_preview_bytes" => Ok(config.archives.max_preview_bytes),
        "network.connect_timeout_seconds" => Ok(u64::from(config.network.connect_timeout_seconds)),
        "terminal.height" => Ok(u64::from(config.terminal.height)),
        "layout.auto_single_panel_width" => Ok(u64::from(config.layout.auto_single_panel_width)),
        "viewer.highlight_limit_mib" => Ok(u64::from(config.viewer.highlight_limit_mib)),
        _ => Err(format!("Unsupported numeric setting {key}")),
    }
}

fn choice_value<'a>(config: &'a Config, key: &str) -> Result<&'a str, String> {
    match key {
        "general.size_units" => Ok(config.general.size_units.as_str()),
        "general.quick_filter_mode" => Ok(config.general.quick_filter_mode.as_str()),
        "general.extension_display" => Ok(config.general.extension_display.as_str()),
        "general.space_action" => Ok(config.general.space_action.as_str()),
        "general.right_click" => Ok(config.general.right_click.as_str()),
        "general.notifications" => Ok(config.general.notifications.as_str()),
        "updates.channel" => Ok(config.updates.channel_for(lcmd_core::VERSION).as_str()),
        "appearance.theme" => Ok(&config.appearance.theme),
        "appearance.accent_color" => Ok(&config.appearance.accent_color),
        "appearance.row_density" => Ok(&config.appearance.row_density),
        "appearance.layout_density" => Ok(&config.appearance.layout_density),
        "appearance.show_tab_bars" => Ok(&config.appearance.show_tab_bars),
        "layout.orientation" => Ok(&config.layout.orientation),
        "layout.visible_panels" => Ok(&config.layout.visible_panels),
        "file_ops.conflict_policy" => Ok(&config.file_ops.conflict_policy),
        "file_ops.admin_copy_owner" => Ok(config.file_ops.admin_copy_owner.as_str()),
        "viewer.open_in" => Ok(config.viewer.open_in.as_str()),
        "viewer.image_scale" => Ok(config.viewer.image_scale.as_str()),
        "search.open_in" => Ok(config.search.open_in.as_str()),
        "tool_windows.preferences" => Ok(config.tool_windows.preferences.as_str()),
        "tool_windows.multi_rename" => Ok(config.tool_windows.multi_rename.as_str()),
        "tool_windows.sync" => Ok(config.tool_windows.sync.as_str()),
        "network.credential_storage" => Ok(config.network.credential_storage.as_str()),
        "network.agent_key_lifetime" => Ok(config.network.key_lifetime()),
        "terminal.color_scheme" => Ok(config.terminal.color_scheme.as_str()),
        "terminal.command_line_output" => Ok(config.terminal.command_line_output.as_str()),
        "archives.zip_name_encoding" => Ok(config.archives.zip_name_encoding.as_str()),
        "comments.storage" => Ok(config.comments.storage.as_str()),
        "comments.legacy_encoding" => Ok(config.comments.legacy_encoding.as_str()),
        _ => Err(format!("Unsupported choice setting {key}")),
    }
}

fn choice_index(config: &Config, key: &str, choices: &[(&str, &str)]) -> Result<u32, String> {
    let value = choice_value(config, key)?;
    let index = choices
        .iter()
        .position(|(candidate, _)| *candidate == value)
        .ok_or_else(|| format!("Unsupported value {value:?} for setting {key}"))?;
    u32::try_from(index).map_err(|error| format!("Setting {key} has too many choices: {error}"))
}
