use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{Msg, Side};
use libadwaita as adw;

use super::COMPACT_LAYOUT_CLASS;
use super::COMPACT_ROW_HEIGHT_REDUCTION;
use super::HIDE_INACTIVE_CURSOR_CLASS;
use super::LcmdWindow;
use super::is_compact_layout;

thread_local! {
    /// The provider of the chosen mark colour. One for the display, so that
    /// none of a closed window stays behind.
    static MARK_CSS: std::cell::RefCell<Option<gtk::CssProvider>> =
        const { std::cell::RefCell::new(None) };
}

/// Gives marked files the colour `mark` of the settings or of the skin; without
/// one they keep the accent of state.css.
fn apply_mark_color(display: &gtk::gdk::Display, mark: Option<gtk::gdk::RGBA>) {
    let provider = mark.map(|rgba| {
        let provider = gtk::CssProvider::new();
        provider.load_from_string(&format!(".entry-row.marked {{ color: {rgba}; }}"));
        // Above state.css wherever that is: it is loaded again with the skin
        // (on a change of the accent, say), and among providers of one
        // priority the one added last wins.
        gtk::style_context_add_provider_for_display(
            display,
            &provider,
            crate::appearance::skins::OVERRIDE,
        );
        provider
    });
    if let Some(previous) = MARK_CSS.with(|current| current.replace(provider)) {
        gtk::style_context_remove_provider_for_display(display, &previous);
    }
}

impl LcmdWindow {
    /// Applies every setting the skin takes part in.
    pub(crate) fn apply_appearance(&self) {
        for key in [
            "appearance.theme",
            "appearance.accent_color",
            "appearance.mark_color",
            "appearance.layout_density",
        ] {
            self.apply_settings_update_here(key);
        }
        self.apply_font_settings();
        #[cfg(embedded_terminal)]
        self.apply_settings_update_here("terminal.color_scheme");
    }

    /// The mark colour again, which a skin gives for light and for dark.
    pub(crate) fn apply_mark_appearance(&self) {
        self.apply_settings_update_here("appearance.mark_color");
    }

    pub(super) fn apply_font_settings(&self) {
        for target in crate::appearance::font_settings::FontTarget::ALL {
            self.apply_settings_update_here(target.key());
        }
    }

    /// Applies the changed setting `key` in every main window of the
    /// application: the configuration is shared, so each window follows it.
    pub(crate) fn apply_settings_update(&self, key: &str) {
        if key == "network.locations" {
            // The shown hosts and lcmd's ssh_config file of the locations
            // with a key file (once, for every window).
            crate::network::ssh_alias::locations_changed(self);
            crate::network::ftp::set_locations(&self.config_snapshot().network.locations);
        }
        if matches!(
            key,
            "network.locations"
                | "archives.max_entry_bytes"
                | "plugin_settings"
                | "plugin_settings_here"
                | "plugin_passwords"
                | "plugin_answers"
        ) {
            // The places of plugins (their connections and names) and what is saved
            // for plugins.
            crate::plugins::configure(&self.config_snapshot());
        }
        if key == "plugins.trusted" {
            // Once for every window: the plugins are the application's.
            crate::plugins::apply(&self.config_snapshot().plugins);
        }
        let windows = self
            .application()
            .map(|application| application.windows())
            .unwrap_or_default();
        let mut reached_self = false;
        for window in windows
            .iter()
            .filter_map(|window| window.downcast_ref::<LcmdWindow>())
        {
            reached_self |= window == self;
            window.apply_settings_update_here(key);
        }
        if !reached_self {
            self.apply_settings_update_here(key);
        }
        if key == "custom_columns" {
            crate::settings::custom_columns_changed();
        }
    }

    /// Applies the changed setting `key` in this window only.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn apply_settings_update_here(&self, key: &str) {
        let mut config = self.config_snapshot();
        if matches!(
            key,
            "appearance.skin" | "appearance.accent_color" | "appearance.mark_color"
        ) {
            crate::appearance::skins::update(self);
        }
        // "From the skin" is resolved here, once for everything below.
        config.appearance = crate::appearance::skins::effective(&config.appearance);
        if key.starts_with("archives.") {
            self.registry().set_archives_config(config.archives.clone());
        }
        match key {
            "user_commands" => crate::commands::user_commands::sync(&config),
            "file_ops.admin_copy_owner" => {
                if let Some(helper) = self.registry().elevation() {
                    helper.set_copy_owner(config.file_ops.admin_copy_owner);
                }
            }
            "network.sftp_builtin" => crate::network::sftp::apply_setting(&config),
            "network.ftp_builtin" => crate::network::ftp::apply_setting(&config),
            "general.diagnostic_log" => {
                crate::diagnostics::apply_setting(config.general.diagnostic_log);
                crate::diagnostics::refresh_folder_action(self);
            }
            "appearance.skin" => self.apply_appearance(),
            "appearance.theme" => {
                let scheme = match config.appearance.theme.as_str() {
                    "light" => adw::ColorScheme::ForceLight,
                    "dark" => adw::ColorScheme::ForceDark,
                    // What a desktop's look says when the system does not.
                    "prefer-light" => adw::ColorScheme::PreferLight,
                    "prefer-dark" => adw::ColorScheme::PreferDark,
                    _ => adw::ColorScheme::Default,
                };
                adw::StyleManager::default().set_color_scheme(scheme);
            }
            "appearance.file_icon_theme"
            | "appearance.windows_file_icons"
            | "appearance.interface_icon_theme"
            | "appearance.accent_color" => {
                crate::appearance::theming::apply_settings(&config.appearance);
            }
            "appearance.row_density" | "appearance.icon_size" | "appearance.mark_color" => {
                if key == "appearance.icon_size" {
                    crate::appearance::theming::apply_settings(&config.appearance);
                }
                self.apply_visual_appearance(&config);
                self.refresh_column_widths();
            }
            "appearance.thumbnail_size" => {
                for side in [Side::Left, Side::Right] {
                    self.panel(side).refresh_thumbnail_size();
                }
            }
            "appearance.fonts.file_list" => {
                crate::appearance::font_settings::apply(
                    crate::appearance::font_settings::FontTarget::FileList,
                    &config.appearance.fonts.file_list,
                );
                self.refresh_column_widths();
            }
            "viewer.wrap_lines" => crate::viewer::viewer_integration::apply_wrap_setting(self),
            "viewer.highlight_syntax" | "viewer.highlight_limit_mib" => {
                crate::viewer::viewer_integration::apply_highlight_setting(self);
            }
            "viewer.image_scale" => {
                crate::viewer::viewer_integration::apply_image_scale_setting(self);
            }
            "appearance.fonts.viewer" => crate::appearance::font_settings::apply(
                crate::appearance::font_settings::FontTarget::Viewer,
                &config.appearance.fonts.viewer,
            ),
            "appearance.fonts.interface" => crate::appearance::font_settings::apply(
                crate::appearance::font_settings::FontTarget::Interface,
                &config.appearance.fonts.interface,
            ),
            "appearance.fonts.terminal" => {
                crate::appearance::font_settings::apply(
                    crate::appearance::font_settings::FontTarget::Terminal,
                    &config.appearance.fonts.terminal,
                );
                #[cfg(embedded_terminal)]
                self.apply_terminal_font();
            }
            #[cfg(embedded_terminal)]
            "terminal.color_scheme" => {
                if let Some(terminal) = self.imp().terminal.borrow().as_ref() {
                    terminal.set_color_scheme(config.terminal.color_scheme);
                }
            }
            "appearance.layout_density" => {
                self.apply_layout_density(&config);
                self.refresh_column_widths();
            }
            "appearance.hide_inactive_cursor" => self.apply_inactive_cursor(&config),
            "general.date_format" => {
                crate::appearance::date_format::set_active(&config.general.date_format);
                for side in [Side::Left, Side::Right] {
                    self.panel(side).refresh_dates();
                }
                self.refresh_column_widths();
                // The dates of messages are written by their cells.
                let date = lcmd_core::custom_columns::MESSAGE_COLUMNS[2];
                if self
                    .view_modes()
                    .iter()
                    .any(|mode| lcmd_core::view_shows_column(mode, date))
                {
                    self.refresh_field_columns();
                }
            }
            "general.size_units" => {
                crate::appearance::size_format::set_active(config.general.size_units);
                for side in [Side::Left, Side::Right] {
                    self.panel(side).refresh_sizes();
                }
                self.refresh_column_widths();
                crate::tools::usage_view::forget_infos();
                crate::viewer::viewer_integration::refresh_quick_view(self);
                for side in [Side::Left, Side::Right] {
                    let (tab_id, location) = {
                        let store = self.controller().store.borrow();
                        let tab = store.state().panel(side).active_tab();
                        (tab.id, tab.location.clone())
                    };
                    // The status bar texts (marked size, free space).
                    self.rerender_tab(side, tab_id);
                    self.update_space_info(side, &location);
                }
            }
            "general.notifications" => self.sync_system_watch(),
            "general.extension_display" => {
                crate::panel::set_extension_display(config.general.extension_display);
                for side in [Side::Left, Side::Right] {
                    self.panel(side).refresh_extension_column();
                }
                self.refresh_column_widths();
            }
            "color_rules" => {
                for side in [Side::Left, Side::Right] {
                    self.panel(side).set_color_rules(&config.color_rules);
                }
            }
            "appearance.show_toolbar" => self
                .imp()
                .toolbar_slot
                .set_visible(config.appearance.show_toolbar),
            "appearance.show_button_bar" => self
                .imp()
                .button_slot
                .set_visible(config.appearance.show_button_bar && !self.shell_fullscreen()),
            "appearance.show_command_line" => self
                .imp()
                .command_slot
                .set_visible(config.appearance.show_command_line && !self.shell_fullscreen()),
            "appearance.show_status_bars" => {
                self.imp()
                    .status_visible
                    .set(config.appearance.show_status_bars);
                self.update_panel_bars();
            }
            "appearance.show_tab_bars" => {
                let visible = config.appearance.show_tab_bars != "never";
                self.imp().tabs_visible.set(visible);
                for side in [Side::Left, Side::Right] {
                    self.panel(side)
                        .tab_bar()
                        .set_autohide(config.appearance.show_tab_bars != "always");
                }

                self.update_panel_bars();
            }
            "layout.orientation" => self.layout().set_orientation(&config.layout.orientation),
            "layout.visible_panels" => self.set_visible_panels(&config.layout.visible_panels),
            "layout.auto_single_panel" | "layout.auto_single_panel_width" => {
                self.apply_auto_panels();
            }
            "general.show_parent_entry" => {
                for side in [Side::Left, Side::Right] {
                    self.panel(side)
                        .set_show_parent(config.general.show_parent_entry);
                    let tabs: Vec<_> = {
                        let store = self.controller().store.borrow();
                        store
                            .state()
                            .panel(side)
                            .tabs
                            .iter()
                            .map(|t| t.id)
                            .collect()
                    };
                    for tab in tabs {
                        self.rerender_tab(side, tab);
                    }
                }
            }
            "general.show_hidden" => {
                let active = self.active();
                for side in [Side::Left, Side::Right] {
                    let current = self
                        .state_snapshot()
                        .panel(side)
                        .active_tab()
                        .filter
                        .show_hidden;
                    if current != config.general.show_hidden {
                        self.dispatch(Msg::SwitchActiveTo(side));
                        self.dispatch(Msg::ToggleHidden);
                    }
                }
                self.dispatch(Msg::SwitchActiveTo(active));
            }
            "general.quick_filter_mode" => {
                for side in [Side::Left, Side::Right] {
                    let state = self.state_snapshot();
                    let filter = &state.panel(side).active_tab().filter.quick_filter;
                    if filter.enabled() {
                        self.dispatch(Msg::SetQuickFilter {
                            side,
                            query: filter.query().to_owned(),
                            mode: config.general.quick_filter_mode,
                        });
                    }
                }
            }
            "file_ops.max_parallel_jobs" => self
                .operations()
                .apply_parallelism(config.file_ops.max_parallel_jobs),
            "view_modes" => self.set_view_modes(config.view_modes.clone()),
            "panels.git_status" => self.apply_git_setting(config.panels.git_status),
            "panels.sort_ignore_case" | "panels.sort_by_language" => {
                let order = crate::appearance::name_order::apply(&config.panels);
                self.dispatch(lcmd_core::Msg::SetNameOrder(order));
                for side in [Side::Left, Side::Right] {
                    self.panel(side).miller_resort();
                }
            }
            "comments.storage" | "comments.legacy_encoding" => {
                crate::tools::comments_ui::set_storage(config.comments.storage);
                self.comments_setup_changed();
            }
            "custom_columns" => self.apply_custom_columns(&config),
            "toolbar" => self.rebuild_command_surfaces(&config),
            "keymap.bindings" => {
                crate::commands::shortcuts::install(self, &config.keymap.bindings);
                if let Some(model) = self.imp().main_menu_button.menu_model() {
                    lcmd_app::command_surfaces::apply_menu_accels(&model, &config.keymap.bindings);
                }
                if let Some(bar) = self.function_key_bar() {
                    lcmd_app::command_surfaces::update_button_bar(&bar, &config.keymap.bindings);
                }
                // A folder with only hidden files names the key that shows them.
                self.rerender_all_tabs();
            }
            #[cfg(embedded_terminal)]
            "terminal.follow_active_directory" if config.terminal.follow_active_directory => {
                *self.imp().terminal_location.borrow_mut() = None;
                self.follow_terminal_location(&self.location(self.active()));
            }
            _ => {}
        }
        for (action, state) in [
            ("show-toolbar", config.appearance.show_toolbar),
            ("show-button-bar", config.appearance.show_button_bar),
            ("show-command-line", config.appearance.show_command_line),
            ("show-status-bars", config.appearance.show_status_bars),
            ("show-tab-bars", config.appearance.show_tab_bars != "never"),
        ] {
            if let Some(action) = self.lookup_action(action)
                && let Some(action) = action.downcast_ref::<gio::SimpleAction>()
            {
                action.set_state(&state.to_variant());
            }
        }
    }

    /// Recompute the fixed column widths of both panels (font-dependent only).
    pub(super) fn refresh_column_widths(&self) {
        for side in [Side::Left, Side::Right] {
            self.panel(side).refresh_column_widths();
        }
    }

    pub(super) fn apply_visual_appearance(&self, config: &lcmd_core::Config) {
        let display = gtk::prelude::WidgetExt::display(self);
        if let Some(previous) = self.imp().visual_css.borrow_mut().take() {
            gtk::style_context_remove_provider_for_display(&display, &previous);
        }
        let mark = gtk::gdk::RGBA::parse(&config.appearance.mark_color).ok();
        let row_height = match config.appearance.row_density.as_str() {
            "compact" => 24,
            "spacious" => 42,
            _ => 32,
        };
        // Compact layout density trims the row-density minimum as well; the
        // remaining compact spacing rules live in style.css under `.compact`.
        // Without a mark colour, marks have the theme's accent text colour
        // (state.css), which libadwaita keeps readable in the light, dark and
        // high-contrast styles.
        apply_mark_color(&display, mark);
        let css = format!(
            ".entry-row {{ min-height: {}px; }} .compact .entry-row {{ min-height: {}px; }} image.lcmd-file-icon {{ -gtk-icon-size: {}px; }}",
            row_height,
            row_height - COMPACT_ROW_HEIGHT_REDUCTION,
            config.appearance.icon_size.clamp(16, 48)
        );
        let provider = gtk::CssProvider::new();
        provider.load_from_string(&css);
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            crate::appearance::skins::priority(gtk::STYLE_PROVIDER_PRIORITY_APPLICATION),
        );
        *self.imp().visual_css.borrow_mut() = Some(provider);
    }

    /// Switches the whole window between the regular and compact layouts.
    ///
    /// Compact mode only toggles the `.compact` style class on the window;
    /// the reduced margins, paddings and spacing are defined in style.css.
    /// Dialogs and popovers presented inside the window inherit it.
    pub(super) fn apply_inactive_cursor(&self, config: &lcmd_core::Config) {
        if config.appearance.hide_inactive_cursor {
            self.add_css_class(HIDE_INACTIVE_CURSOR_CLASS);
        } else {
            self.remove_css_class(HIDE_INACTIVE_CURSOR_CLASS);
        }
    }

    pub(super) fn apply_layout_density(&self, config: &lcmd_core::Config) {
        if is_compact_layout(config) {
            self.add_css_class(COMPACT_LAYOUT_CLASS);
        } else {
            self.remove_css_class(COMPACT_LAYOUT_CLASS);
        }
    }

    /// GTK leaves the focus on nothing or on the menu button when the main
    /// menu popover closes (Esc from a sub-menu in particular), so the panels
    /// stop reacting to keys. Give it back to the active panel unless something
    /// else (a dialog opened by the chosen item) has taken it. GTK moves the
    /// focus itself after the popover is hidden, so this runs from an idle
    /// callback. Must be installed before the menu model is set, which creates
    /// the popover.
    pub(super) fn restore_focus_when_main_menu_closes(&self) {
        let weak = self.downgrade();
        self.imp()
            .main_menu_button
            .connect_popover_notify(move |button| {
                let Some(popover) = button.popover() else {
                    return;
                };
                let weak = weak.clone();
                popover.connect_closed(move |_| {
                    let weak = weak.clone();
                    glib::idle_add_local_once(move || {
                        let Some(window) = weak.upgrade() else {
                            return;
                        };
                        let button = window.main_menu_button();
                        let focus = gtk::prelude::GtkWindowExt::focus(&window);
                        if !button.is_mapped()
                            || button.popover().is_some_and(|popover| popover.is_visible())
                        {
                            return;
                        }
                        if focus.is_none_or(|focus| focus == *button || focus.is_ancestor(button)) {
                            window.focus_active_panel();
                        }
                    });
                });
            });
    }
}
