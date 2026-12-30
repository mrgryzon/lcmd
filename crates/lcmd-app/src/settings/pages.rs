use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::{
    Capabilities, CapabilityRequirement, Setting, SettingKind, SettingsPage, SettingsSchema, n_,
};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::{
    CaptureSlot, LAYOUT_WAIT, PAGE_ID, Preferences, PreferencesHost, SECTION_ICONS, SPY_THRESHOLD,
    Section, SettingsGroup, View, add_associations_editor, add_bookmark_editor,
    add_color_rule_editor, add_keyboard_groups, add_panel_view_editor, add_saved_patterns_editor,
    add_setting, close_inline, columns_editor, plugins_page, programs_editor, reset_page, save,
    toolbar_editor, user_commands_editor, window_weak,
};
use crate::i18n::{Fill, gettext, pgettext};
use crate::window::LcmdWindow;

/// Builds and shows Preferences, scrolled to the section `page` or, when
/// given, restoring a scroll `position`.
#[allow(clippy::too_many_lines)]
pub(super) fn open_preferences(
    window: &LcmdWindow,
    page: Option<&str>,
    position: Option<f64>,
) -> Preferences {
    let mut capabilities = crate::network::capabilities();
    capabilities.archive_support = true;
    capabilities.terminal_embedded = cfg!(embedded_terminal);
    capabilities.accent_colors = true;
    capabilities.update_check = lcmd_app::command_surfaces::update_check_offered();
    capabilities.system_menu = lcmd_app::command_surfaces::system_menu_offered();
    let inline = crate::window::inline_host::inline_wanted(
        window.config_snapshot().tool_windows.preferences,
    );
    let dialog = adw::Dialog::new();
    dialog.set_title(&gettext("Preferences"));
    dialog.set_width_request(360);
    dialog.set_height_request(300);
    dialog.set_content_width(960);
    dialog.set_content_height(700);
    let capture = CaptureSlot::default();
    let scrolled = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.add_css_class("preferences-content");
    let sidebar = gtk::ListBox::new();
    sidebar.add_css_class("navigation-sidebar");
    sidebar.set_selection_mode(gtk::SelectionMode::Single);
    crate::a11y::label(&sidebar, &gettext("Settings sections"));
    let mut sections = Vec::new();
    for page in SettingsSchema::visible_pages(&capabilities) {
        let section = new_section(page, &sidebar);
        let main = SettingsGroup::new(None);
        if page.id == "general" && capabilities.flatpak_sandbox {
            let banner = adw::Banner::new(&gettext(
                "The Flatpak sandbox may limit access to files and devices.",
            ));
            banner.set_revealed(true);
            main.add(&banner);
        }
        // The log setting has a group of its own at the end of General.
        let diagnostics = SettingsGroup::new(Some(&gettext("Diagnostics")));
        // So have those of the update check, before it.
        let updates = SettingsGroup::new(Some(&gettext("Updates")));
        for setting in page.settings {
            if setting.visible_if.allows(&capabilities) {
                let group = if setting.key == "general.diagnostic_log" {
                    &diagnostics
                } else if setting.key.starts_with("updates.") {
                    &updates
                } else {
                    &main
                };
                add_setting(window, group, setting);
                if setting.key == "viewer.remember_view" {
                    group.add_row(&crate::viewer::view_memory::forget_row(window));
                }
            }
        }
        if page.id == "tool-windows" {
            main.widget.set_title(&gettext("Tool windows"));
            main.widget
                .set_description(Some(&gettext("Where larger tools open")));
        }
        if !main.items.borrow().is_empty() || page.id == "general" {
            section.push_group(&main);
        }
        match page.id {
            "panels" => {
                add_panel_view_editor(window, &section);
                columns_editor::add_columns_editor(window, &section);
                add_saved_patterns_editor(window, &section);
            }
            "appearance" => {
                add_font_rows(window, &section);
                add_color_rule_editor(window, &section);
            }
            "places" => add_bookmark_editor(window, &section),
            "toolbar" => toolbar_editor::add_toolbar_editor(window, &section),
            "user-commands" => {
                user_commands_editor::add_user_commands_editor(window, &section);
            }
            "keyboard" => add_keyboard_groups(window, &section, &capture),
            "general" => {
                add_associations_editor(window, &section);
                programs_editor::add_programs_editor(window, &section);
                if !updates.items.borrow().is_empty() {
                    section.push_group(&updates);
                }
                section.push_group(&diagnostics);
            }
            "terminal" if capabilities.terminal_embedded => add_terminal_fields(window, &main),
            "plugins" => {
                let close: Rc<dyn Fn()> = if inline {
                    let weak = window.downgrade();
                    Rc::new(move || {
                        if let Some(window) = weak.upgrade() {
                            close_inline(&window);
                        }
                    })
                } else {
                    let weak = dialog.downgrade();
                    Rc::new(move || {
                        if let Some(dialog) = weak.upgrade() {
                            dialog.close();
                        }
                    })
                };
                plugins_page::add_plugins_page(window, &section, close);
            }
            _ => {}
        }
        // The Toolbar page also has "Restore default buttons", which leaves its
        // settings alone.
        let reset = gtk::Button::with_label(&if page.id == "toolbar" {
            gettext("Reset toolbar settings")
        } else {
            gettext("Reset to defaults")
        });
        reset.add_css_class("flat");
        reset.set_valign(gtk::Align::Center);
        let heading = section
            .root
            .first_child()
            .and_downcast::<gtk::Box>()
            .expect("section heading");
        // The plugins are not settings with defaults.
        if page.id != "plugins" {
            heading.append(&reset);
        }
        let weak = window.downgrade();
        let page_copy = *page;
        // Weak: the button is in both of them.
        let dialog_for_reset = (!inline).then(|| dialog.downgrade());
        let scrolled_for_reset = scrolled.downgrade();
        reset.connect_clicked(move |_| {
            if let (Some(window), Some(scrolled)) = (weak.upgrade(), scrolled_for_reset.upgrade()) {
                let position = scrolled.vadjustment().value();
                reset_page(&window, page_copy);
                // Inline, the page is replaced in place.
                if let Some(dialog) = dialog_for_reset.as_ref().and_then(glib::WeakRef::upgrade) {
                    dialog.close();
                }
                open_preferences(&window, Some(page_copy.id), Some(position));
            }
        });
        content.append(&section.root);
        sections.push(section);
    }

    show_choices_in_full(content.upcast_ref());

    let clamp = adw::Clamp::builder()
        .maximum_size(680)
        .tightening_threshold(520)
        .child(&content)
        .build();
    scrolled.set_child(Some(&clamp));
    let search = gtk::SearchEntry::new();
    // Translators: placeholder of the Preferences search field: "search in the
    // settings" (a verb), not "the settings of the search".
    search.set_placeholder_text(Some(&gettext("Search settings")));
    crate::a11y::label(&search, &gettext("Search settings"));
    search.set_hexpand(true);
    let status = adw::StatusPage::builder()
        .title(gettext("No matching settings"))
        .description(gettext("Try a different search."))
        .icon_name("edit-find-symbolic")
        .vexpand(true)
        .visible(false)
        .build();
    let split = adw::NavigationSplitView::new();
    split.set_min_sidebar_width(210.0);
    split.set_max_sidebar_width(260.0);
    let view = Rc::new(View {
        split: split.clone(),
        scrolled: scrolled.clone(),
        clamp,
        sidebar: sidebar.clone(),
        search: search.clone(),
        status: status.clone(),
        sections,
        programmatic: Cell::new(false),
        pinned: Cell::new(None),
        animation: RefCell::new(None),
    });

    let sidebar_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&sidebar)
        .build();
    let sidebar_bar = adw::ToolbarView::new();
    let sidebar_header = adw::HeaderBar::new();
    if !inline {
        sidebar_bar.add_top_bar(&sidebar_header);
    }
    sidebar_bar.set_content(Some(&sidebar_scroll));
    split.set_sidebar(Some(
        &adw::NavigationPage::builder()
            .title(gettext("Preferences"))
            .tag("sidebar")
            .child(&sidebar_bar)
            .build(),
    ));
    let search_bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    search_bar.add_css_class("preferences-search");
    search_bar.append(&search);
    let content_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content_box.append(&scrolled);
    content_box.append(&status);
    let content_bar = adw::ToolbarView::new();
    let content_header = adw::HeaderBar::new();
    if inline {
        // The window's own header bar carries the title and the controls, so
        // no inner header row. Only the collapsed (narrow) layout needs one,
        // for the button that leads back from the settings to the section list.
        content_header.set_show_start_title_buttons(false);
        content_header.set_show_end_title_buttons(false);
        content_header.set_visible(false);
        split
            .bind_property("collapsed", &content_header, "visible")
            .sync_create()
            .build();
    }
    content_bar.add_top_bar(&content_header);
    content_bar.add_top_bar(&search_bar);
    content_bar.set_content(Some(&content_box));
    split.set_content(Some(
        &adw::NavigationPage::builder()
            .title(pgettext("page title", "Settings"))
            .tag("content")
            .child(&content_bar)
            .build(),
    ));
    // Narrow windows show either the section list or the settings.
    let breakpoint = adw::BreakpointCondition::parse(if inline {
        // The sidebar and the settings need more room than a dialog gives them.
        "max-width: 760sp"
    } else {
        "max-width: 640sp"
    })
    .ok()
    .map(|condition| {
        let breakpoint = adw::Breakpoint::new(condition);
        breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
        breakpoint
    });
    let root: gtk::Widget = if inline {
        let bin = adw::BreakpointBin::new();
        bin.set_width_request(360);
        bin.set_height_request(300);
        bin.set_child(Some(&split));
        if let Some(breakpoint) = breakpoint {
            bin.add_breakpoint(breakpoint);
        }
        bin.upcast()
    } else {
        dialog.set_child(Some(&split));
        window.host_toasts_in(&dialog);
        if let Some(breakpoint) = breakpoint {
            dialog.add_breakpoint(breakpoint);
        }
        split.clone().upcast()
    };

    // What is removed here can be taken back with the key of Undo, which
    // does not reach the file operations from Preferences.
    crate::window::removal::accept_undo_key(window, &root);

    // The view holds the widgets of the page: the page keeps it, their
    // handlers hold it weakly.
    if inline {
        crate::dialogs::dialog_defaults::keep_in(&root, view.clone());
    } else {
        crate::dialogs::dialog_defaults::keep_in(&dialog, view.clone());
    }
    sidebar.connect_row_activated({
        let view = Rc::downgrade(&view);
        move |_, row| {
            let Some(view) = view.upgrade() else {
                return;
            };
            if let Some(index) = usize::try_from(row.index())
                .ok()
                .filter(|i| *i < view.sections.len())
            {
                view.scroll_to_section(index, true);
            }
        }
    });
    search.connect_search_changed({
        let view = Rc::downgrade(&view);
        move |search| {
            if let Some(view) = view.upgrade() {
                view.apply_filter(&search.text());
            }
        }
    });
    scrolled.vadjustment().connect_value_changed({
        let view = Rc::downgrade(&view);
        move |_| {
            if let Some(view) = view.upgrade()
                && !view.programmatic.get()
            {
                view.pinned.set(None);
                view.update_current();
            }
        }
    });
    // The size of the list changes when it is laid out and when filtered.
    scrolled.vadjustment().connect_changed({
        let view = Rc::downgrade(&view);
        move |_| {
            if let Some(view) = view.upgrade()
                && !view.programmatic.get()
            {
                view.update_current();
            }
        }
    });
    view.update_current();
    add_agent_rows_when_found(window, &view, capabilities);

    let target = page.and_then(|page| view.sections.iter().position(|section| section.id == page));
    if let Some(position) = position {
        let view = view.clone();
        let began = std::time::Instant::now();
        scrolled.add_tick_callback(move |_, _| {
            let adjustment = view.scrolled.vadjustment();
            if adjustment.page_size() <= 0.0 || adjustment.upper() <= adjustment.page_size() {
                return if began.elapsed() > LAYOUT_WAIT {
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                };
            }
            view.animate_to(position, false);
            view.update_current();
            glib::ControlFlow::Break
        });
    } else if let Some(index) = target {
        view.scroll_to_section(index, false);
    }
    let host = if inline {
        let weak = window.downgrade();
        search.connect_stop_search(move |search| {
            // Esc clears a non-empty search first; in an empty field it
            // goes back.
            if !search.text().is_empty() {
                search.set_text("");
            } else if let Some(window) = weak.upgrade() {
                crate::window::inline_host::request_close(&window, PAGE_ID);
            }
        });
        let focus_search = search.clone();
        crate::window::inline_host::push(
            window,
            crate::window::inline_host::InlinePage {
                id: PAGE_ID,
                name: "Preferences",
                title: crate::window::inline_host::PageTitle::simple(&gettext("Preferences")),
                content: root.clone(),
                on_close: Rc::new(|| {}),
                confirm_close: None,
                on_focus: Some(Rc::new(move || {
                    focus_search.grab_focus();
                })),
                default_widget: None,
                close_keys: crate::window::inline_host::escape_key,
                escape_anywhere: true,
                alt_left_back: true,
            },
        );
        PreferencesHost::Inline(window.downgrade())
    } else {
        let weak_dialog = dialog.downgrade();
        search.connect_stop_search(move |search| {
            // The entry consumes Esc: clear the text first, then close.
            if !search.text().is_empty() {
                search.set_text("");
            } else if let Some(dialog) = weak_dialog.upgrade() {
                dialog.close();
            }
        });
        dialog.present(Some(window));
        PreferencesHost::Dialog(dialog)
    };
    if position.is_none() && target.is_none() {
        search.grab_focus();
    }
    Preferences {
        host,
        root,
        view,
        capture,
    }
}

/// Adds the rows about the SSH agent to the open page once one is found to
/// run. Finding out takes long with an agent that hangs, so the page does not
/// wait for it.
fn add_agent_rows_when_found(window: &LcmdWindow, view: &Rc<View>, capabilities: Capabilities) {
    let window = window.downgrade();
    let view = Rc::downgrade(view);
    glib::spawn_future_local(async move {
        let found = gio::spawn_blocking(|| {
            let usable = crate::network::ssh::agent_usable();
            (usable, lcmd_core::network::ssh::own_agent_can_confirm())
        })
        .await;
        if let Ok((true, confirms)) = found
            && let (Some(window), Some(view)) = (window.upgrade(), view.upgrade())
        {
            let mut capabilities = capabilities;
            capabilities.ssh_agent_confirm = confirms;
            add_agent_rows(&window, &view, capabilities);
        }
    });
}

/// Appends the rows to the Network page, leaving what the user is looking at,
/// the focus and a search as they are.
fn add_agent_rows(window: &LcmdWindow, view: &Rc<View>, mut capabilities: Capabilities) {
    capabilities.ssh_agent = true;
    let network = SettingsSchema::visible_pages(&capabilities)
        .into_iter()
        .find(|page| page.id == "network");
    let index = view
        .sections
        .iter()
        .position(|section| section.id == "network");
    let (Some(page), Some(index)) = (network, index) else {
        return;
    };
    let Some(group) = view.sections[index].groups.borrow().first().cloned() else {
        return;
    };
    // What follows the new rows moves down by their height: where it is now.
    let after = view.sections.get(index + 1).and_then(|next| {
        let top = view.section_top(index + 1)?;
        (next.root.is_visible() && next.root.height() > 0).then(|| (next.root.clone(), top))
    });
    let shown = group.items.borrow().len();
    for setting in page.settings {
        if matches!(
            setting.visible_if,
            CapabilityRequirement::SshAgent
                | CapabilityRequirement::SshAgentLimits
                | CapabilityRequirement::SshAgentConfirm
        ) && setting.visible_if.allows(&capabilities)
        {
            add_setting(window, &group, setting);
        }
    }
    for row in group.items.borrow().iter().skip(shown) {
        show_choices_in_full(row);
    }
    let query = view.search.text();
    if !query.is_empty() {
        view.apply_filter(&query);
    }
    if let Some((next, top)) = after {
        keep_in_place(view, index + 1, &next, top);
    }
}

/// Once the rows are laid out: rows that appeared above the view, or above the
/// focused widget, would push it down, so scrolls along by their height.
fn keep_in_place(view: &Rc<View>, index: usize, next: &gtk::Box, top: f64) {
    let focused_below = view
        .clamp
        .root()
        .and_then(|root| root.focus())
        .is_some_and(|focus| focus.is_ancestor(next));
    let value = view.scrolled.vadjustment().value();
    if value <= 0.0 || (top > value + SPY_THRESHOLD && !focused_below) {
        return;
    }
    let weak = Rc::downgrade(view);
    let began = std::time::Instant::now();
    view.scrolled.add_tick_callback(move |_, _| {
        let Some(view) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let added = view.section_top(index).map_or(0.0, |now| now - top);
        if added <= 0.0 && began.elapsed() < LAYOUT_WAIT {
            return glib::ControlFlow::Continue;
        }
        let adjustment = view.scrolled.vadjustment();
        view.programmatic.set(true);
        adjustment.set_value(adjustment.value() + added);
        view.programmatic.set(false);
        view.update_current();
        glib::ControlFlow::Break
    });
}

/// Creates a section (heading and sidebar entry) for a schema page.
pub(super) fn new_section(page: &SettingsPage, sidebar: &gtk::ListBox) -> Section {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("preferences-section");
    let heading = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let page_title = gettext(page.title);
    let title = crate::dialogs::dialog_defaults::heading(&page_title);
    title.set_halign(gtk::Align::Start);
    title.set_hexpand(true);
    heading.append(&title);
    root.append(&heading);
    let entry = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    entry.add_css_class("preferences-sidebar-entry");
    if let Some((_, icon)) = SECTION_ICONS.iter().find(|(id, _)| *id == page.id) {
        entry.append(&gtk::Image::from_icon_name(icon));
    }
    let label = gtk::Label::new(Some(&page_title));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    entry.append(&label);
    let sidebar_row = gtk::ListBoxRow::new();
    sidebar_row.set_child(Some(&entry));
    sidebar.append(&sidebar_row);
    Section {
        id: page.id,
        title: page_title,
        root,
        groups: Rc::default(),
        sidebar_row,
    }
}

/// Every drop-down row of the page shows its chosen value in full.
fn show_choices_in_full(widget: &gtk::Widget) {
    if let Some(row) = widget.downcast_ref::<adw::ComboRow>() {
        crate::dialogs::dialog_defaults::show_whole_choice(row);
        crate::dialogs::dialog_defaults::show_whole_list(row);
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        show_choices_in_full(&current);
        child = current.next_sibling();
    }
}

/// The Fonts group of the Appearance page.
pub(super) fn add_font_rows(window: &LcmdWindow, section: &Section) {
    use crate::appearance::font_settings::FontTarget;
    let group = section.new_group(Some(&gettext("Fonts")));
    let fonts = window.config_snapshot().appearance.fonts;
    for (target, current) in [
        (FontTarget::FileList, fonts.file_list),
        (FontTarget::Viewer, fonts.viewer),
        (FontTarget::Terminal, fonts.terminal),
        (FontTarget::Interface, fonts.interface),
    ] {
        let weak = window.downgrade();
        let row =
            crate::appearance::font_settings::font_row(window, target, &current, move |value| {
                save(window_weak(&weak), target.key(), value);
            });
        group.add_row(&row);
    }
}

pub(super) fn add_terminal_fields(window: &LcmdWindow, group: &SettingsGroup) {
    for setting in [
        Setting {
            key: "terminal.command",
            label: n_!("Shell executable (overrides Shell)"),
            kind: SettingKind::Text,
            visible_if: lcmd_core::CapabilityRequirement::Terminal,
        },
        Setting {
            key: "terminal.height",
            label: n_!("Terminal height"),
            kind: SettingKind::Number { min: 40, max: 4000 },
            visible_if: lcmd_core::CapabilityRequirement::Terminal,
        },
    ] {
        add_setting(window, group, &setting);
    }
    let arguments = toml::Value::Array(
        window
            .config_snapshot()
            .terminal
            .arguments
            .into_iter()
            .map(toml::Value::String)
            .collect(),
    );
    let row = adw::EntryRow::builder()
        .title(gettext("Shell arguments (TOML array)"))
        .text(arguments.to_string())
        // Without the apply button the row never emits `apply`.
        .show_apply_button(true)
        .build();
    let weak = window.downgrade();
    row.connect_apply(move |row| {
        if let Some(window) = weak.upgrade() {
            match parse_terminal_arguments(&row.text()) {
                Ok(arguments) => save(Some(window), "terminal.arguments", arguments),
                Err(error) => window.show_setting_error(&error),
            }
        }
    });
    group.add_row(&row);
}

pub(super) fn parse_terminal_arguments(text: &str) -> Result<Vec<String>, String> {
    let table = format!("arguments = {text}")
        .parse::<toml::Table>()
        .map_err(|error| {
            // Translators: {error} is the TOML parser's error message.
            gettext("Invalid shell arguments: {error}").fill(&[("error", &error.message())])
        })?;
    table
        .get("arguments")
        .and_then(toml::Value::as_array)
        .ok_or_else(|| gettext("Shell arguments must be a TOML array of strings"))?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| gettext("Shell arguments must be a TOML array of strings"))
        })
        .collect()
}
