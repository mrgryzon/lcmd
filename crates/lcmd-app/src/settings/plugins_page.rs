//! The Plugins page of Preferences: every plugin found, what it is, whether it
//! is on and why it cannot be used. Nothing here starts a plugin.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::plugins::{
    FoundPlugin, Origin, PluginError, Problem, Status, clean_text, program_problem,
    standard_folders,
};
use lcmd_core::{Location, Msg, PluginsConfig};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::{Section, SettingsGroup, plugin_settings_page};
use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill as _, gettext, pgettext};
use crate::window::LcmdWindow;

/// The most characters of the list of suffixes of one type.
const MAX_SUFFIXES: usize = 200;

struct Page {
    window: glib::WeakRef<LcmdWindow>,
    list: SettingsGroup,
    rows: RefCell<Vec<Shown>>,
    /// An update is under way or waiting.
    scheduled: Cell<bool>,
}

/// The row of a plugin.
struct Shown {
    plugin: FoundPlugin,
    row: adw::ExpanderRow,
    switch: gtk::Switch,
    /// "Forget trust", for a plugin that was allowed.
    forget: adw::ButtonRow,
    /// Set while the switch is changed to show what is, not by the user.
    showing: Rc<Cell<bool>>,
    /// What the rows inside say about the last runs of the plugin.
    status: Status,
    /// Those rows, at the end.
    status_rows: Vec<gtk::Widget>,
}

pub(super) fn add_plugins_page(window: &LcmdWindow, section: &Section, close: Rc<dyn Fn()>) {
    let actions = section.new_group(None);
    actions.widget.set_description(Some(&gettext(
        "A plugin is a program in a folder of its own that adds types of archives, \
         kinds of servers or places, fields of files, views of files or commands to lcmd. \
         Plugins are off until you turn them on.",
    )));
    let open = button_row(&gettext("Open plugin folder"), "folder-open-symbolic");
    open.connect_activated({
        let weak = window.downgrade();
        move |_| {
            if let Some(window) = weak.upgrade() {
                open_folder(&window, &close);
            }
        }
    });
    actions.add_row(&open);
    let page = Rc::new(Page {
        window: window.downgrade(),
        list: section.new_group(None),
        rows: RefCell::default(),
        scheduled: Cell::new(false),
    });
    let again = button_row(&gettext("Look for plugins again"), "view-refresh-symbolic");
    // The button, which is not inside the list the page holds, keeps the page
    // alive as long as Preferences shows it.
    again.connect_activated({
        let page = Rc::clone(&page);
        move |_| {
            if let Some(window) = page.window.upgrade() {
                crate::plugins::rescan(&window.config_snapshot().plugins);
            }
        }
    });
    actions.add_row(&again);
    let saved = button_row(&gettext("Remove saved settings…"), "user-trash-symbolic");
    saved.connect_activated({
        let weak = window.downgrade();
        move |row| {
            if let Some(window) = weak.upgrade() {
                plugin_settings_page::open_saved(&window, row);
            }
        }
    });
    actions.add_row(&saved);
    saved.set_sensitive(!window.config_snapshot().saved_for_plugins().is_empty());
    let (weak_row, weak_window) = (saved.downgrade(), window.downgrade());
    crate::plugins::watch_settings(Rc::new(move |_| {
        let (Some(row), Some(window)) = (weak_row.upgrade(), weak_window.upgrade()) else {
            return false;
        };
        row.set_sensitive(!window.config_snapshot().saved_for_plugins().is_empty());
        true
    }));

    // What was added to the folder since the last time shows at once.
    crate::plugins::rescan(&window.config_snapshot().plugins);
    fill(&page);
    let weak = Rc::downgrade(&page);
    crate::plugins::watch(Rc::new(move || {
        let Some(page) = weak.upgrade() else {
            return false;
        };
        // Later: a change may come from a signal of a row that goes away.
        if !page.scheduled.replace(true) {
            glib::idle_add_local_once(move || {
                page.scheduled.set(false);
                fill(&page);
            });
        }
        true
    }));
}

fn button_row(title: &str, icon: &str) -> adw::ButtonRow {
    let row = adw::ButtonRow::new();
    row.set_title(title);
    row.set_start_icon_name(Some(icon));
    row
}

fn open_folder(window: &LcmdWindow, close: &Rc<dyn Fn()>) {
    let Some(folder) = user_folder() else {
        return;
    };
    if let Err(error) = std::fs::create_dir_all(&folder) {
        window.show_setting_error(
            // Translators: {path} is a folder, {error} why it could not be made.
            &gettext("Could not create the folder {path}: {error}")
                .fill(&[("path", &folder.display()), ("error", &error)]),
        );
        return;
    }
    close();
    window.dispatch(Msg::Navigate(Location::local(folder)));
}

fn user_folder() -> Option<std::path::PathBuf> {
    standard_folders()
        .into_iter()
        .find(|folder| folder.origin == Origin::User)
        .map(|folder| folder.path)
}

/// Shows the plugins as they are now. The rows stay when the plugins are the same,
/// and with them the focus and the scroll position; else they are made anew.
fn fill(page: &Rc<Page>) {
    let Some(window) = page.window.upgrade() else {
        return;
    };
    let config = window.config_snapshot().plugins;
    let found = crate::plugins::found(&config);
    let mut shown = page.rows.take();
    let same = !found.is_empty()
        && shown
            .iter()
            .map(|shown| &shown.plugin)
            .eq(found.iter().map(|(plugin, _)| plugin));
    if same {
        for (shown, (_, status)) in shown.iter_mut().zip(found) {
            shown.update(status, &config);
        }
        page.rows.replace(shown);
        return;
    }
    let open: BTreeSet<&str> = shown
        .iter()
        .filter(|row| row.row.is_expanded())
        .map(|row| row.plugin.id.as_str())
        .collect();
    let focused = shown
        .iter()
        .find(|row| row.switch.has_focus())
        .map(|row| row.plugin.id.clone());
    page.list.keywords.borrow_mut().clear();
    for row in page.list.items.borrow_mut().drain(..) {
        page.list.widget.remove(&row);
    }
    if found.is_empty() {
        page.list.add_row(&empty_row());
        return;
    }
    for (plugin, status) in found {
        let mut shown = plugin_row(page, plugin);
        shown.update(status, &config);
        let id = shown.plugin.id.as_str();
        shown.row.set_expanded(open.contains(id));
        page.list.add_row(&shown.row);
        if let Some(keywords) = settings_keywords(&shown.plugin) {
            page.list.add_keywords(&shown.row, &keywords);
        }
        if focused.as_deref() == Some(id) {
            shown.switch.grab_focus();
        }
        page.rows.borrow_mut().push(shown);
    }
}

fn empty_row() -> adw::ActionRow {
    let folder = user_folder().map_or_else(String::new, |path| path.display().to_string());
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(&gettext("No plugins found"));
    row.set_subtitle(
        // Translators: {folder} is the folder of the user's plugins.
        &gettext(
            "Copy the folder of a plugin into {folder}, then choose “Look for plugins again”.",
        )
        .fill(&[("folder", &folder)]),
    );
    row
}

/// Why `plugin` cannot be used now, if it cannot.
fn problem(name: &str, plugin: &FoundPlugin, status: &Status) -> (Option<PluginError>, bool) {
    let error = |problem| PluginError {
        plugin: name.to_owned(),
        problem,
        output: String::new(),
    };
    let broken = match &plugin.manifest {
        Err(problem) => Some(problem.clone()),
        Ok(manifest) => program_problem(&plugin.folder, manifest),
    };
    if let Some(broken) = broken {
        return (Some(error(broken)), false);
    }
    let gave_up = status.gave_up.then(|| {
        let last = status
            .last_error
            .as_ref()
            .map_or(Problem::Stopped, |last| last.problem.clone());
        error(Problem::GaveUp(Box::new(last)))
    });
    (gave_up, true)
}

/// The name of `plugin` in the user's language.
fn name_of(plugin: &FoundPlugin) -> String {
    // Texts of a manifest: plain text, nothing that could disguise it.
    clean_text(&plugin.name(&crate::plugins::language()))
}

impl Shown {
    /// Shows whether the plugin is on, why it cannot be used, and how it ran.
    fn update(&mut self, status: Status, config: &PluginsConfig) {
        let (problem, usable) = problem(&name_of(&self.plugin), &self.plugin, &status);
        let on = config.is_on(&self.plugin);
        self.row.set_subtitle(&problem.as_ref().map_or_else(
            || {
                if on {
                    // Translators: state of a plugin.
                    pgettext("plugin state", "On")
                } else {
                    // Translators: state of a plugin.
                    pgettext("plugin state", "Off")
                }
            },
            ToString::to_string,
        ));
        self.showing.set(true);
        self.switch.set_active(on);
        self.showing.set(false);
        let trusted = config.is_trusted(&self.plugin);
        if !trusted && self.forget.has_focus() {
            self.switch.grab_focus();
        }
        self.forget.set_visible(trusted);
        // A broken plugin can still be turned off.
        self.switch.set_sensitive(usable || on);

        if (status.gave_up, &status.last_error) == (self.status.gave_up, &self.status.last_error) {
            return;
        }
        for row in self.status_rows.drain(..) {
            if row.focus_child().is_some() || row.has_focus() {
                self.switch.grab_focus();
            }
            self.row.remove(&row);
        }
        self.status_rows = status_rows(&self.plugin.id, &status);
        for row in &self.status_rows {
            self.row.add_row(row);
        }
        self.status = status;
    }
}

/// The row of `plugin`, before [`Shown::update`].
fn plugin_row(page: &Rc<Page>, plugin: FoundPlugin) -> Shown {
    let language = crate::plugins::language();
    let name = name_of(&plugin);
    let row = adw::ExpanderRow::new();
    row.set_use_markup(false);
    row.set_title(&name);
    row.set_title_lines(0);
    row.set_subtitle_lines(0);

    let switch = gtk::Switch::new();
    switch.set_valign(gtk::Align::Center);
    crate::a11y::label(
        &switch,
        // Translators: the switch of a plugin, for screen readers.
        &gettext("Use the plugin “{plugin}”").fill(&[("plugin", &name)]),
    );
    row.add_suffix(&switch);
    let showing = Rc::new(Cell::new(false));
    connect_switch(page, &switch, &showing, &plugin, &name);

    if let Ok(manifest) = &plugin.manifest {
        if let Some(description) = manifest.description_in(&language) {
            row.add_row(&detail(&gettext("Description"), &clean_text(description)));
        }
        row.add_row(&detail(&gettext("Version"), &manifest.version));
        if let Some(author) = &manifest.author {
            row.add_row(&detail(&gettext("Author"), &clean_text(author)));
        }
        let provides = provides(&plugin, &language);
        if !provides.is_empty() {
            // Translators: title of the list of what a plugin adds to lcmd.
            row.add_row(&detail(&gettext("Adds"), &provides));
        }
    }
    row.add_row(&detail(
        &gettext("Folder"),
        &plugin.folder.display().to_string(),
    ));
    if settings_keywords(&plugin).is_some() {
        let settings = button_row(&gettext("Settings…"), "preferences-system-symbolic");
        connect_settings(page, &settings, &plugin);
        row.add_row(&settings);
    }
    let forget = button_row(&gettext("Forget trust"), "user-trash-symbolic");
    connect_forget(page, &forget, &plugin);
    row.add_row(&forget);
    Shown {
        plugin,
        row,
        switch,
        forget,
        showing,
        status: Status::default(),
        status_rows: Vec::new(),
    }
}

/// What the search of Preferences finds the settings of `plugin` by; `None`
/// for a plugin without settings.
fn settings_keywords(plugin: &FoundPlugin) -> Option<String> {
    let fields = &plugin.manifest.as_ref().ok()?.settings.fields;
    if fields.is_empty() {
        return None;
    }
    let language = crate::plugins::language();
    let labels = fields
        .iter()
        .map(|field| clean_text(field.label_in(&language)));
    Some(
        std::iter::once(gettext("Settings…"))
            .chain(labels)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn connect_settings(page: &Rc<Page>, row: &adw::ButtonRow, plugin: &FoundPlugin) {
    let weak = page.window.clone();
    let plugin = plugin.clone();
    row.connect_activated(move |row| {
        if let Some(window) = weak.upgrade() {
            plugin_settings_page::open(&window, &plugin, row);
        }
    });
}

/// What the row of the plugin `id` says about its last runs.
fn status_rows(id: &str, status: &Status) -> Vec<gtk::Widget> {
    let mut rows: Vec<gtk::Widget> = Vec::new();
    if let Some(last) = &status.last_error {
        if !status.gave_up {
            rows.push(detail(&gettext("Last error"), &last.to_string()).upcast());
        }
        if !last.output.is_empty() {
            rows.push(output_row(&last.output).upcast());
        }
    }
    if status.gave_up {
        let retry = button_row(&gettext("Try again"), "view-refresh-symbolic");
        let id = id.to_owned();
        retry.connect_activated(move |_| crate::plugins::retry(&id));
        rows.push(retry.upcast());
    }
    rows
}

fn detail(title: &str, value: &str) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.add_css_class("property");
    row.set_use_markup(false);
    row.set_title(title);
    row.set_subtitle(value);
    row.set_subtitle_lines(0);
    row.set_subtitle_selectable(true);
    row
}

/// The last lines a failed plugin wrote to standard error.
fn output_row(output: &str) -> adw::PreferencesRow {
    let title = gettext("Last output");
    let heading = gtk::Label::new(Some(&title));
    heading.set_xalign(0.0);
    heading.add_css_class("dim-label");
    heading.add_css_class("caption");
    let text = gtk::Label::new(Some(output));
    text.set_xalign(0.0);
    text.set_yalign(0.0);
    text.set_wrap(true);
    text.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    text.set_selectable(true);
    text.add_css_class("monospace");
    crate::a11y::label(&text, &title);
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(160)
        .propagate_natural_height(true)
        .child(&text)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.set_margin_top(8);
    content.set_margin_bottom(8);
    content.set_margin_start(12);
    content.set_margin_end(12);
    content.append(&heading);
    content.append(&scrolled);
    let row = adw::PreferencesRow::new();
    row.set_use_markup(false);
    row.set_title(&title);
    row.set_activatable(false);
    row.set_focusable(false);
    row.set_child(Some(&content));
    row
}

/// What the plugin adds, a line each.
fn provides(plugin: &FoundPlugin, language: &str) -> String {
    let Ok(manifest) = &plugin.manifest else {
        return String::new();
    };
    let mut lines: Vec<String> = manifest
        .archive_types()
        .iter()
        .map(|kind| {
            let label = clean_text(kind.label_in(language));
            let mut suffixes = clean_text(&kind.suffixes.join(", "));
            if suffixes.chars().count() > MAX_SUFFIXES {
                suffixes = suffixes.chars().take(MAX_SUFFIXES).collect();
                suffixes.push('…');
            }
            if suffixes.is_empty() {
                // Translators: {label} is what a type of archive is called.
                gettext("Archive type: {label}").fill(&[("label", &label)])
            } else {
                // Translators: {label} is what a type of archive is called,
                // {suffixes} the ends of its file names, such as ".eml, .mbox".
                gettext("Archive type: {label} ({suffixes})")
                    .fill(&[("label", &label), ("suffixes", &suffixes)])
            }
        })
        .collect();
    lines.extend(manifest.file_systems().iter().map(|system| {
        // Translators: {label} is a kind of server or place a plugin adds.
        gettext("File system: {label}").fill(&[("label", &clean_text(system.label_in(language)))])
    }));
    lines.extend(manifest.metadata_types().iter().map(|table| {
        // Translators: {name} is what a plugin calls fields of files it reads.
        gettext("Fields of files: {name}").fill(&[("name", &clean_text(table.name_in(language)))])
    }));
    lines.extend(manifest.commands().iter().map(|command| {
        // Translators: {label} is the name of a command a plugin adds.
        gettext("Command: {label}").fill(&[("label", &clean_text(command.title_in(language)))])
    }));
    lines.extend(manifest.viewer_types().iter().map(|table| {
        // Translators: {name} is what a plugin calls its view of files.
        gettext("Viewer: {name}").fill(&[("name", &clean_text(table.name_in(language)))])
    }));
    for kind in manifest.kinds() {
        if !["archive", "filesystem", "metadata", "command", "viewer"].contains(&kind) {
            lines.push(
                // Translators: {kind} is a technical name from the plugin.
                gettext("{kind}: not supported by this version of lcmd")
                    .fill(&[("kind", &clean_text(kind))]),
            );
        }
    }
    lines.join("\n")
}

fn connect_switch(
    page: &Rc<Page>,
    switch: &gtk::Switch,
    showing: &Rc<Cell<bool>>,
    plugin: &FoundPlugin,
    name: &str,
) {
    let weak = page.window.clone();
    let plugin = plugin.clone();
    let name = name.to_owned();
    let showing = Rc::clone(showing);
    switch.connect_active_notify(move |switch| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if showing.get() {
            return;
        }
        let mut config = window.config_snapshot().plugins;
        if !switch.is_active() {
            config.turn_off(&plugin.id);
            save(&window, &config);
        } else if config.is_trusted(&plugin) {
            turn_on(&window, &plugin);
        } else {
            let weak = switch.downgrade();
            let showing = Rc::clone(&showing);
            ask(&window, &plugin, &name, switch, move || {
                if let Some(switch) = weak.upgrade() {
                    showing.set(true);
                    switch.set_active(false);
                    showing.set(false);
                }
            });
        }
    });
}

/// Takes back that `plugin` was allowed: it stops, is off, and turning it on
/// asks again.
fn connect_forget(page: &Rc<Page>, row: &adw::ButtonRow, plugin: &FoundPlugin) {
    let weak = page.window.clone();
    let id = plugin.id.clone();
    row.connect_activated(move |_| {
        if let Some(window) = weak.upgrade() {
            let mut config = window.config_snapshot().plugins;
            config.forget(&id);
            save(&window, &config);
        }
    });
}

/// Asks before a plugin is turned on for the first time.
fn ask(
    window: &LcmdWindow,
    plugin: &FoundPlugin,
    name: &str,
    over: &gtk::Switch,
    declined: impl Fn() + 'static,
) {
    let body = gettext(
        "A plugin is a program of its own. Turned on, it runs with all your rights: it \
         can read, change and delete your files and use the network. lcmd does not \
         check plugins. Turn on only plugins you trust.",
    );
    // Translators: {folder} is the folder of a plugin.
    let folder = gettext("Folder: {folder}").fill(&[("folder", &plugin.folder.display())]);
    let dialog = QuestionDialog::new(
        // Translators: {plugin} is the name of a plugin.
        Some(&gettext("Turn on “{plugin}”?").fill(&[("plugin", &name)])),
        Some(&format!("{body}\n\n{folder}")),
    );
    dialog.set_widget_name("plugin-trust-question");
    dialog.add_response("cancel", &gettext("Cancel"));
    dialog.add_response("on", &gettext("Turn on"));
    dialog.set_response_appearance("on", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let weak = window.downgrade();
    let plugin = plugin.clone();
    dialog.connect_response(None, move |_, answer| match weak.upgrade() {
        Some(window) if answer == "on" => turn_on(&window, &plugin),
        _ => declined(),
    });
    dialog.present(Some(over));
}

fn turn_on(window: &LcmdWindow, plugin: &FoundPlugin) {
    let mut config = window.config_snapshot().plugins;
    if config.turn_on(plugin) {
        save(window, &config);
    } else {
        window.show_setting_error(&gettext(
            "The name of the plugin's folder cannot be saved: it is not valid Unicode.",
        ));
        crate::plugins::rescan(&window.config_snapshot().plugins);
    }
}

fn save(window: &LcmdWindow, config: &PluginsConfig) {
    if let Err(error) = window.save_config_setting("plugins.trusted", &config.trusted) {
        window.show_setting_error(&error);
    }
}
