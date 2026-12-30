//! The commands of the plugins that are on: registered with the commands added
//! at run time (so the palette, the menu, the toolbar, the keyboard editor and
//! shortcuts have them), offered in the context menu for what they are for, run
//! as jobs, and their answers carried out.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Arc;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::plugin_command::{
    self, CommandAnswer, CommandContext, PluginCommand, PluginCommandRun, Refusal,
    RememberedChoices,
};
use lcmd_core::plugins::{PluginHost, Questions};
use lcmd_core::{DynamicCommand, Entry, Location, Msg, Side, n_};
use libadwaita as adw;

use crate::commands::dynamic_run;
use crate::dialogs::dialog_defaults::{LARGE_WIDTH, button_row, form};
use crate::i18n::{Fill as _, gettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

const PREFIX: &str = "plugin.";

thread_local! {
    static COMMANDS: RefCell<Vec<PluginCommand>> = const { RefCell::new(Vec::new()) };
    static REMEMBERED: RememberedChoices = RememberedChoices::default();
}

/// The icon of a command, when the theme has it.
fn icon(command: &PluginCommand) -> String {
    command
        .spec
        .icon
        .clone()
        .filter(|name| {
            gtk::gdk::Display::default()
                .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(name))
        })
        .inspect(|name| crate::appearance::kept_icons::keep_named(name, 16))
        .unwrap_or_default()
}

/// Makes the registry hold the commands of the plugins `on`, and no others.
/// Their shortcuts and toolbar buttons stay in the configuration.
pub(super) fn sync(host: &PluginHost, on: &BTreeSet<String>) {
    let found = plugin_command::commands(host, |id| on.contains(id));
    COMMANDS.set(found.clone());
    let commands = found
        .into_iter()
        .map(|command| {
            let entry = DynamicCommand::new(command.command_id(), command.title.clone())
                .with_icon(icon(&command))
                .with_category(n_!("Plugins"));
            let id = entry.id.clone();
            let handler: dynamic_run::Handler = std::rc::Rc::new(move |window| run(window, &id));
            (entry, handler)
        })
        .collect();
    dynamic_run::replace_prefixed(PREFIX, commands);
}

fn find(id: &str) -> Option<PluginCommand> {
    COMMANDS.with_borrow(|commands| {
        commands
            .iter()
            .find(|command| command.command_id() == id)
            .cloned()
    })
}

fn mime(name: &str) -> Option<String> {
    lcmd_gio::guess_mime_type(name, &[])
}

fn check(
    command: &PluginCommand,
    window: &LcmdWindow,
    side: Side,
    items: &[Arc<Entry>],
) -> Result<(), Refusal> {
    plugin_command::applies(&command.spec, &window.location(side), items, &mime)
}

/// Why the command `id` cannot run on what is marked or focused now; `None`
/// when it can, or is no command of a plugin.
pub(crate) fn denial(window: &LcmdWindow, id: &str) -> Option<String> {
    let command = find(id)?;
    let side = window.active();
    check(&command, window, side, &window.operation_entries(side))
        .err()
        .map(Refusal::message)
}

/// What the keyboard editor says below the title of the command `id`: what it
/// does, and the shortcut its plugin proposes (which lcmd does not take).
pub(crate) fn hint(id: &str) -> Vec<String> {
    let Some(command) = find(id) else {
        return Vec::new();
    };
    let suggested = command.spec.shortcut.as_deref().and_then(|keys| {
        let (key, modifiers) = gtk::accelerator_parse(keys)?;
        let label = gtk::accelerator_get_label(key, modifiers);
        // Translators: {shortcut} is a keyboard shortcut a plugin proposes for its command.
        Some(gettext("Suggested shortcut: {shortcut}").fill(&[("shortcut", &label)]))
    });
    command.description.into_iter().chain(suggested).collect()
}

/// The "Plugins" submenu with the commands for `entry` (and what is marked
/// with it), or for the folder alone when `entry` is `None`; `None` when there
/// is no command for them.
pub(crate) fn context_submenu(
    window: &LcmdWindow,
    side: Side,
    entry: Option<&Entry>,
) -> Option<gio::Menu> {
    let items = entry.map(|_| window.operation_entries(side));
    let submenu = gio::Menu::new();
    COMMANDS.with_borrow(|commands| {
        for command in commands {
            let alone = command.spec.target == lcmd_core::plugins::protocol::command::Target::None;
            if alone != items.is_none()
                || check(command, window, side, items.as_deref().unwrap_or_default()).is_err()
            {
                continue;
            }
            // A single underscore would start a mnemonic.
            let item = gio::MenuItem::new(Some(&command.title.replace('_', "__")), None);
            item.set_action_and_target_value(
                Some(&format!(
                    "win.{}",
                    lcmd_app::command_surfaces::DYNAMIC_ACTION
                )),
                Some(&command.command_id().to_variant()),
            );
            submenu.append_item(&item);
        }
    });
    (submenu.n_items() > 0).then_some(submenu)
}

/// Runs the command `id` on what is marked or focused in the active panel.
fn run(window: &LcmdWindow, id: &str) {
    let config = window.config_snapshot().plugins;
    let Some(command) = find(id) else {
        return;
    };
    let side = window.active();
    let items = window.operation_entries(side);
    if let Err(refusal) = check(&command, window, side, &items) {
        window.notify(Notice::new(refusal.message()));
        return;
    }
    let host = Arc::clone(super::archives(&config).host());
    let context = CommandContext {
        folder: window.location(side),
        items,
        other_folder: window.location(side.other()),
    };
    let questions = questions(window, &command);
    let plugin = command.plugin.clone();
    let title = command.title.clone();
    let run = PluginCommandRun::new(
        host,
        command,
        context,
        questions,
        REMEMBERED.with(Arc::clone),
    )
    .with_places(super::systems(&config))
    .with_answers(super::settings::answers());
    window
        .operations()
        .run_plugin_command(run, &plugin, &title, side);
}

/// The dialogs for what the plugin asks while `command` runs.
fn questions(window: &LcmdWindow, command: &PluginCommand) -> Arc<dyn Questions> {
    let values: [(&str, &dyn std::fmt::Display); 2] = [
        ("command", &command.title),
        ("plugin", &command.plugin_name),
    ];
    // Translators: {command} is a command of a plugin, {plugin} the plugin's name.
    let password = gettext("The command “{command}” of the plugin “{plugin}” asks for a password.")
        .fill(&values);
    // Translators: {command} is a command of a plugin, {plugin} the plugin's name.
    let choice =
        gettext("The command “{command}” of the plugin “{plugin}” asks a question.").fill(&values);
    super::places::questions(window, password, choice)
}

/// The entry `name` in the folder `folder`, as far as lcmd can name it without
/// a listing.
fn child(folder: &Location, name: &str) -> Option<Location> {
    match folder {
        Location::Local(path) => Some(Location::local(path.join(name))),
        _ if super::places::is_place(folder) => super::places::child(folder, name),
        _ => None,
    }
}

fn navigate(window: &LcmdWindow, side: Side, folder: &Location, select: Option<&str>) {
    window.dispatch(Msg::SwitchActiveTo(side));
    if super::places::is_place(folder) && window.location(side) != *folder {
        // It may have to be connected first.
        super::places::open(window, side, folder);
    } else {
        window.dispatch(Msg::Navigate(folder.clone()));
        window.panel(side).focus_list();
    }
    if let Some(location) = select.and_then(|name| child(folder, name)) {
        window.select_location_when_loaded(side, location);
    }
}

fn read_again(folders: &[Location]) {
    if folders.is_empty() {
        return;
    }
    for window in crate::window::session_windows::open_windows() {
        let active = window.active();
        for side in [Side::Left, Side::Right] {
            if folders.contains(&window.location(side)) {
                window.dispatch(Msg::SwitchActiveTo(side));
                window.dispatch(Msg::Refresh);
            }
        }
        window.dispatch(Msg::SwitchActiveTo(active));
    }
}

/// Carries out the answer of a command that was started in `directory` on
/// `side`.
pub(crate) fn show_answer(
    window: &LcmdWindow,
    side: Side,
    directory: &Location,
    title: &str,
    answer: CommandAnswer,
) {
    read_again(&answer.refresh);
    let select = answer.select.first().map(String::as_str);
    let stayed = window.location(side) == *directory;
    if let Some(folder) = answer.open {
        if stayed {
            navigate(window, side, &folder, select);
        } else {
            // The user has gone elsewhere meanwhile: do not take them away.
            let select = select.map(str::to_owned);
            window.notify(
                Notice::new(
                    // Translators: {command} is a command of a plugin that has ended.
                    gettext("“{command}” has a folder to show").fill(&[("command", &title)]),
                )
                .action(gettext("Show"), move |window| {
                    navigate(window, window.active(), &folder, select.as_deref());
                }),
            );
        }
    } else if stayed && let Some(location) = select.and_then(|name| child(directory, name)) {
        window.select_location_when_loaded(side, location);
    }
    if let Some(message) = answer.message {
        window.notify(Notice::new(message).anywhere());
    }
    if let Some(text) = answer.text {
        show_text(window, title, &text);
    }
}

/// A longer result, to read and copy.
fn show_text(window: &LcmdWindow, title: &str, text: &str) {
    let (dialog, content) = form(title, None, LARGE_WIDTH);
    content.set_widget_name("plugin-command-output");
    let view = gtk::TextView::new();
    view.set_widget_name("plugin-command-output-text");
    view.set_editable(false);
    view.set_monospace(true);
    view.set_wrap_mode(gtk::WrapMode::WordChar);
    view.set_left_margin(6);
    view.set_right_margin(6);
    view.buffer().set_text(text);
    crate::a11y::label(&view, &gettext("Result of the command"));
    let scroller = gtk::ScrolledWindow::builder()
        .min_content_height(240)
        .vexpand(true)
        .child(&view)
        .build();
    scroller.add_css_class("card");
    content.append(&scroller);
    let row = button_row();
    let close = gtk::Button::with_label(&gettext("Close"));
    let copy = gtk::Button::with_label(&gettext("Copy"));
    copy.set_widget_name("plugin-command-output-copy");
    row.append(&close);
    row.append(&copy);
    content.append(&row);
    let weak = dialog.downgrade();
    close.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let text = text.to_owned();
    copy.connect_clicked(move |button| button.clipboard().set_text(&text));
    crate::dialogs::dialog_defaults::initial_focus(&dialog, &close);
    dialog.present(Some(window));
}
