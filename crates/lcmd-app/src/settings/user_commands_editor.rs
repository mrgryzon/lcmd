//! The Preferences page "User commands": the commands that run an external
//! program or a Rhai script (`[[user_commands]]`). A list with edit,
//! duplicate, reorder and delete, and a form for one command with validation
//! and a test run; scripts are edited with the Rhai editor of Multi-rename
//! (colours, completion of the user command functions). Every change is
//! saved at once; the window follows through the setting key
//! (`commands::user_commands::sync`).

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::removal::{self, Removed};
use lcmd_core::{
    RunMode, UserCommandConfig, UserCommandKind, UserCommandProblem, WorkingFolder,
    check_user_commands, suggest_user_command_id,
};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::{Section, icon_button};
use crate::dialogs::dialog_defaults::{LARGE_WIDTH, button_row, set_dialog_default};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;
use crate::window::removal::{focus_nth, on_undone};

const KEY: &str = "user_commands";
const REMOVE: &str = "user-command-remove";

pub(super) fn add_user_commands_editor(window: &LcmdWindow, section: &Section) {
    let group = section
        .new_block_group(
            &gettext("Commands"),
            &gettext(
                "Commands that run a program or a script on the files of the panels. Each one is \
                 listed in the command palette and can be given a shortcut in Keyboard and a \
                 place in Toolbar and buttons.",
            ),
            // Translators: search keywords of the User commands group in Preferences,
            // separated by spaces.
            &gettext("user commands external program script run tool custom"),
        )
        .widget;
    // A plain box that can be cleared on rebuild (see `add_color_rule_editor`).
    let editor = gtk::Box::new(gtk::Orientation::Vertical, 12);
    editor.set_widget_name("user-commands-editor");
    rebuild(window, &editor);
    group.add(&editor);
    let (weak_window, weak_editor) = (window.downgrade(), editor.downgrade());
    on_undone(move |undone_in, removal, restored| {
        let (Some(window), Some(editor)) = (weak_window.upgrade(), weak_editor.upgrade()) else {
            return false;
        };
        if matches!(removal.item, Removed::UserCommand(_)) {
            rebuild(&window, &editor);
            if window == *undone_in {
                focus_nth(&editor, REMOVE, restored.index);
            }
        }
        true
    });
}

/// Saves `commands` and shows the stored list again.
fn commit(window: &LcmdWindow, editor: &gtk::Box, commands: &[UserCommandConfig]) -> bool {
    match window.save_config_setting(KEY, &commands.to_vec()) {
        Ok(()) => {
            rebuild(window, editor);
            true
        }
        Err(error) => {
            window.show_setting_error(&error);
            false
        }
    }
}

fn run_summary(command: &UserCommandConfig) -> String {
    if command.kind == UserCommandKind::Script {
        let first = command
            .script
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default();
        // Translators: shown in the list of user commands; {line} is the first line of its script.
        return gettext("Script: {line}").fill(&[("line", &first)]);
    }
    let mut text = command.program.clone();
    for argument in &command.arguments {
        text.push(' ');
        text.push_str(argument);
    }
    text
}

fn rebuild(window: &LcmdWindow, editor: &gtk::Box) {
    while let Some(child) = editor.first_child() {
        editor.remove(&child);
    }
    let commands = window.config_snapshot().user_commands;
    let problems = check_user_commands(&commands);
    if !commands.is_empty() {
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("boxed-list");
        list.set_widget_name("user-commands-list");
        for index in 0..commands.len() {
            let problem = problems
                .iter()
                .find(|(at, _)| *at == index)
                .map(|(_, problem)| problem);
            list.append(&command_row(window, editor, &commands, index, problem));
        }
        editor.append(&list);
    }
    let add = gtk::Button::with_label(&gettext("Add command"));
    add.set_widget_name("user-commands-add");
    add.set_halign(gtk::Align::Start);
    let weak = window.downgrade();
    let editor_for_add = editor.downgrade();
    add.connect_clicked(move |_| {
        if let (Some(window), Some(editor)) = (weak.upgrade(), editor_for_add.upgrade()) {
            open_form(&window, &editor, None);
        }
    });
    editor.append(&add);
}

fn command_row(
    window: &LcmdWindow,
    editor: &gtk::Box,
    commands: &[UserCommandConfig],
    index: usize,
    problem: Option<&UserCommandProblem>,
) -> adw::ActionRow {
    let command = &commands[index];
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(command.display_title());
    row.set_widget_name(&format!("user-command-row-{}", command.id));
    let editable = matches!(
        command.kind,
        UserCommandKind::Program | UserCommandKind::Script
    );
    if let Some(problem) = problem {
        row.set_subtitle(&crate::commands::user_commands::describe_problem(problem));
        row.add_css_class("error");
    } else if editable {
        row.set_subtitle(&format!("user.{} · {}", command.id, run_summary(command)));
    } else {
        // Translators: {id} is the id of a user command.
        row.set_subtitle(
            &gettext("user.{id} · this kind of command is not available in this version")
                .fill(&[("id", &command.id)]),
        );
    }
    row.set_subtitle_lines(1);

    let edit = icon_button("document-edit-symbolic", &gettext("Edit command"));
    edit.set_widget_name("user-command-edit");
    edit.set_sensitive(editable);
    let remove = icon_button("user-trash-symbolic", &gettext("Delete command"));
    remove.set_widget_name(REMOVE);
    let more = more_button(command.display_title());
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    buttons.append(&edit);
    buttons.append(&remove);
    buttons.append(&more);
    row.add_suffix(&buttons);
    if editable {
        row.set_activatable_widget(Some(&edit));
    }

    let weak = window.downgrade();
    let editor_for_edit = editor.downgrade();
    edit.connect_clicked(move |_| {
        if let (Some(window), Some(editor)) = (weak.upgrade(), editor_for_edit.upgrade()) {
            open_form(&window, &editor, Some(index));
        }
    });
    add_row_actions(window, editor, &row, &remove, index, commands.len());
    row
}

/// What the row's menu does (the actions `command.*`) and its Delete button.
fn add_row_actions(
    window: &LcmdWindow,
    editor: &gtk::Box,
    row: &adw::ActionRow,
    remove: &gtk::Button,
    index: usize,
    count: usize,
) {
    let actions = gio::SimpleActionGroup::new();
    // `act` returns the command to go back to the menu of.
    let change = |name: &str, enabled: bool, act: Change| {
        let action = gio::SimpleAction::new(name, None);
        action.set_enabled(enabled);
        let weak = window.downgrade();
        let editor = editor.downgrade();
        action.connect_activate(move |_, _| {
            let (weak, editor) = (weak.clone(), editor.clone());
            // After the menu has closed: the list is built anew.
            glib::idle_add_local_once(move || {
                let (Some(window), Some(editor)) = (weak.upgrade(), editor.upgrade()) else {
                    return;
                };
                let mut commands = window.config_snapshot().user_commands;
                if index < commands.len() {
                    let focus = act(&mut commands, index);
                    if commit(&window, &editor, &commands)
                        && let Some(id) = focus
                    {
                        focus_row(
                            editor.upcast_ref(),
                            &format!("user-command-row-{id}"),
                            "user-command-more",
                        );
                    }
                }
            });
        });
        actions.add_action(&action);
    };
    change("duplicate", true, |commands, index| {
        let mut copy = commands[index].clone();
        copy.id = suggest_user_command_id(&copy.id, |id| commands.iter().any(|c| c.id == id));
        // Translators: {title} is the name of a user command; the copy gets this name.
        copy.title = gettext("{title} (copy)").fill(&[("title", &copy.display_title())]);
        let id = copy.id.clone();
        commands.insert(index + 1, copy);
        Some(id)
    });
    change("up", index > 0, |commands, index| {
        let id = commands[index].id.clone();
        if index > 0 {
            commands.swap(index, index - 1);
        }
        Some(id)
    });
    change("down", index + 1 < count, |commands, index| {
        let id = commands[index].id.clone();
        if index + 1 < commands.len() {
            commands.swap(index, index + 1);
        }
        Some(id)
    });
    row.insert_action_group("command", Some(&actions));
    let weak = window.downgrade();
    let editor_for_remove = editor.downgrade();
    remove.connect_clicked(move |_| {
        let (Some(window), Some(editor)) = (weak.upgrade(), editor_for_remove.upgrade()) else {
            return;
        };
        let removed =
            window.remove_entry(None, |config| removal::remove_user_command(config, index));
        if let Some(index) = removed {
            rebuild(&window, &editor);
            if !focus_nth(&editor, REMOVE, index) {
                focus_nth(&editor, "user-commands-add", 0);
            }
        }
    });
}

/// A change of the list made from a row's menu.
type Change = fn(&mut Vec<UserCommandConfig>, usize) -> Option<String>;

/// The menu of a row with what is used less: the row keeps room for its
/// title. `title` is the name of the command, for screen readers.
fn more_button(title: &str) -> gtk::MenuButton {
    let menu = gio::Menu::new();
    for (label, action) in [
        (gettext("Duplicate command"), "command.duplicate"),
        (gettext("Move command up"), "command.up"),
        (gettext("Move command down"), "command.down"),
    ] {
        menu.append(Some(&label), Some(action));
    }
    let more = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .menu_model(&menu)
        .valign(gtk::Align::Center)
        .tooltip_text(gettext("More actions"))
        .build();
    more.add_css_class("flat");
    more.set_widget_name("user-command-more");
    crate::a11y::label(
        &more,
        // Translators: accessible label; {title} is the name of a user command.
        &gettext("More actions for {title}").fill(&[("title", &title)]),
    );
    more
}

/// Focuses the widget named `button` of the row named `row` below `root`.
fn focus_row(root: &gtk::Widget, row: &str, button: &str) {
    fn find(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
        if widget.widget_name() == name {
            return Some(widget.clone());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(found) = find(&current, name) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }
    if let Some(button) = find(root, row).and_then(|row| find(&row, button)) {
        button.grab_focus();
    }
}

fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.add_css_class("dim-label");
    label
}

fn drop_down(name: &str, label: &str, items: &[String]) -> adw::ComboRow {
    let row = adw::ComboRow::new();
    row.set_title(label);
    row.set_widget_name(name);
    let strings: Vec<&str> = items.iter().map(String::as_str).collect();
    row.set_model(Some(&gtk::StringList::new(&strings)));
    crate::dialogs::dialog_defaults::show_whole_choice(&row);
    row
}

fn entry_row(name: &str, title: &str) -> adw::EntryRow {
    let row = adw::EntryRow::new();
    row.set_title(title);
    row.set_widget_name(name);
    row
}

fn switch_row(name: &str, title: &str, subtitle: &str) -> adw::SwitchRow {
    let row = adw::SwitchRow::new();
    row.set_title(title);
    row.set_subtitle(subtitle);
    row.set_widget_name(name);
    row
}

/// What a command runs, in the order of the "Runs" list.
const KINDS: [UserCommandKind; 2] = [UserCommandKind::Program, UserCommandKind::Script];

/// The form widgets of one command.
#[derive(Clone)]
struct Form {
    kind: adw::ComboRow,
    script: gtk::TextView,
    title: adw::EntryRow,
    id: adw::EntryRow,
    icon: adw::EntryRow,
    category: adw::EntryRow,
    program: adw::EntryRow,
    arguments: gtk::TextView,
    folder_kind: adw::ComboRow,
    folder: adw::EntryRow,
    run: adw::ComboRow,
    show_output: adw::SwitchRow,
    refresh: adw::SwitchRow,
    confirm: adw::SwitchRow,
    shell: adw::SwitchRow,
    /// The command being edited, to keep what the form does not show.
    original: UserCommandConfig,
}

impl Form {
    fn text(&self) -> String {
        let buffer = self.arguments.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    fn script_text(&self) -> String {
        let buffer = self.script.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    fn kind(&self) -> UserCommandKind {
        KINDS
            .get(self.kind.selected() as usize)
            .cloned()
            .unwrap_or_default()
    }

    /// The command as the form shows it.
    fn command(&self) -> UserCommandConfig {
        let text = self.text();
        let mut arguments: Vec<String> = text.split('\n').map(str::to_owned).collect();
        while arguments.last().is_some_and(String::is_empty) {
            arguments.pop();
        }
        UserCommandConfig {
            id: self.id.text().trim().to_owned(),
            title: self.title.text().trim().to_owned(),
            icon: self.icon.text().trim().to_owned(),
            category: self.category.text().trim().to_owned(),
            kind: self.kind(),
            program: self.program.text().trim().to_owned(),
            arguments,
            script: self.script_text(),
            working_folder: WorkingFolder::ALL
                .get(self.folder_kind.selected() as usize)
                .copied()
                .unwrap_or_default(),
            folder: self.folder.text().trim().to_owned(),
            run: RunMode::ALL
                .get(self.run.selected() as usize)
                .copied()
                .unwrap_or_default(),
            show_output: self.show_output.is_active(),
            refresh_after: self.refresh.is_active(),
            confirm: self.confirm.is_active(),
            shell: self.shell.is_active(),
            extra: self.original.extra.clone(),
        }
    }

    fn fill(&self, command: &UserCommandConfig) {
        self.kind.set_selected(
            KINDS
                .iter()
                .position(|kind| *kind == command.kind)
                .and_then(|at| u32::try_from(at).ok())
                .unwrap_or(0),
        );
        self.script.buffer().set_text(&command.script);
        self.title.set_text(&command.title);
        self.id.set_text(&command.id);
        self.icon.set_text(&command.icon);
        self.category.set_text(&command.category);
        self.program.set_text(&command.program);
        self.arguments
            .buffer()
            .set_text(&command.arguments.join("\n"));
        let position = |all: &[WorkingFolder]| {
            all.iter()
                .position(|kind| *kind == command.working_folder)
                .and_then(|at| u32::try_from(at).ok())
                .unwrap_or(0)
        };
        self.folder_kind.set_selected(position(&WorkingFolder::ALL));
        self.folder.set_text(&command.folder);
        self.run.set_selected(
            RunMode::ALL
                .iter()
                .position(|mode| *mode == command.run)
                .and_then(|at| u32::try_from(at).ok())
                .unwrap_or(0),
        );
        self.show_output.set_active(command.show_output);
        self.refresh.set_active(command.refresh_after);
        self.confirm.set_active(command.confirm);
        self.shell.set_active(command.shell);
    }
}

/// The add and edit form of one command. `index` is its place in the list.
#[allow(clippy::too_many_lines)]
fn open_form(window: &LcmdWindow, editor: &gtk::Box, index: Option<usize>) {
    let commands = window.config_snapshot().user_commands;
    let original = match index.and_then(|at| commands.get(at)) {
        Some(command) => command.clone(),
        None => UserCommandConfig {
            id: suggest_user_command_id("", |id| commands.iter().any(|c| c.id == id)),
            ..UserCommandConfig::default()
        },
    };
    let heading_text = if index.is_some() {
        gettext("Edit user command")
    } else {
        gettext("New user command")
    };
    // Longer than most windows: the fields scroll, the buttons stay in view.
    let (dialog, content, footer) =
        crate::dialogs::dialog_defaults::scrolled_form(&heading_text, LARGE_WIDTH);
    content.set_widget_name("user-command-form");

    let form = Form {
        kind: drop_down(
            "user-command-kind",
            &gettext("Runs"),
            &[gettext("A program"), gettext("A script")],
        ),
        script: gtk::TextView::new(),
        title: entry_row("user-command-title", &gettext("Title")),
        id: entry_row("user-command-id", &gettext("Id")),
        icon: entry_row("user-command-icon", &gettext("Icon name")),
        category: entry_row("user-command-category", &gettext("Category")),
        program: entry_row("user-command-program", &gettext("Program")),
        arguments: gtk::TextView::new(),
        folder_kind: drop_down(
            "user-command-folder-kind",
            &gettext("Run in"),
            &[
                gettext("Folder of the active panel"),
                gettext("Folder of the other panel"),
                gettext("A chosen folder"),
            ],
        ),
        folder: entry_row("user-command-folder", &gettext("Folder")),
        run: drop_down(
            "user-command-run",
            &gettext("Run"),
            &[
                gettext("In the background"),
                gettext("In the embedded terminal"),
                gettext("In an external terminal"),
            ],
        ),
        show_output: switch_row(
            "user-command-show-output",
            &gettext("Show the output"),
            &gettext("Waits for the program and shows what it printed in a window"),
        ),
        refresh: switch_row(
            "user-command-refresh",
            &gettext("Refresh the panels afterward"),
            &gettext("Not for programs in an external terminal window"),
        ),
        confirm: switch_row(
            "user-command-confirm",
            &gettext("Ask before running"),
            &gettext("Shows the command line first"),
        ),
        shell: switch_row(
            "user-command-shell",
            &gettext("Run through the shell"),
            &gettext("The program text goes into a shell line as typed; every argument is quoted"),
        ),
        original: original.clone(),
    };
    form.title
        .set_tooltip_text(Some(&gettext("The name shown in the palette and menus")));
    form.id.set_tooltip_text(Some(&gettext(
        "The command is user.<id>: letters, digits, “.”, “-” and “_”",
    )));
    form.icon.set_tooltip_text(Some(&gettext(
        "A symbolic icon name such as system-run-symbolic; empty for the default",
    )));
    form.category
        .set_tooltip_text(Some(&gettext("The group in the palette and the editors")));
    form.program
        .set_tooltip_text(Some(&gettext("A program name or a path")));
    form.arguments.set_widget_name("user-command-arguments");
    form.arguments.set_monospace(true);
    // Tab moves on, as in the other fields: a text view that takes it keeps the
    // keyboard focus for good.
    form.arguments.set_accepts_tab(false);
    form.arguments.set_wrap_mode(gtk::WrapMode::None);
    form.arguments.set_left_margin(6);
    form.arguments.set_top_margin(6);
    form.arguments.set_bottom_margin(6);
    crate::a11y::label(&form.arguments, &gettext("Arguments, one per line"));

    // The form scrolls when the window is low.
    let fields = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let identity = adw::PreferencesGroup::new();
    for row in [&form.title, &form.id, &form.icon, &form.category] {
        identity.add(row);
    }
    fields.append(&identity);

    let what = adw::PreferencesGroup::new();
    what.add(&form.kind);
    what.add(&form.program);
    fields.append(&what);

    // A script: the Rhai editor of Multi-rename, with the user command API.
    form.script.set_widget_name("user-command-script");
    form.script.set_accepts_tab(false);
    form.script.set_monospace(true);
    form.script.set_wrap_mode(gtk::WrapMode::None);
    form.script.set_left_margin(6);
    form.script.set_top_margin(6);
    form.script.set_bottom_margin(6);
    crate::a11y::label(&form.script, &gettext("Script"));
    let script_scroll = gtk::ScrolledWindow::builder()
        .min_content_height(200)
        .max_content_height(360)
        .propagate_natural_height(true)
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .child(&form.script)
        .build();
    script_scroll.add_css_class("card");
    let completion = crate::dialogs::script_editor::attach_script(
        &form.script,
        lcmd_core::script::Context::UserCommand,
    );
    let script_caption = caption(&gettext("Script"));
    let script_help = caption(&gettext(
        "A Rhai script. It sees the panels as cursor, marked, selection, files and folder \
         (other_cursor, other_marked, other_files and other_folder for the other panel) and acts \
         only through lcmd: navigate, open_tab, mark, unmark, set_marks, copy_files, \
         move_files, delete_files, set_clipboard, message, ask, choose, confirm, run_command, \
         refresh, and start, run and run_shell for programs. Ctrl+Space completes. See \
         docs/SCRIPTING.md.",
    ));
    script_help.set_selectable(true);
    let script_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    script_box.append(&script_caption);
    script_box.append(&script_scroll);
    script_box.append(&script_help);
    fields.append(&script_box);
    // The completion popover lives as long as the form.
    script_box.connect_destroy(move |_| {
        let _ = &completion;
    });

    let program_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    program_box.append(&caption(&gettext("Arguments, one per line")));
    let args_scroll = gtk::ScrolledWindow::builder()
        .min_content_height(96)
        .max_content_height(200)
        .propagate_natural_height(true)
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .child(&form.arguments)
        .build();
    args_scroll.add_css_class("card");
    program_box.append(&args_scroll);
    let help = caption(&gettext(
        "Placeholders: {path}, {name} and {stem} for the file under the cursor; {marked} and \
         {marked_names} for each marked file as its own argument (the file under the cursor \
         when nothing is marked); {marked_list} for a file that lists the marked files; {dir} \
         and {other_dir} for the folders of the panels; {other_path}, {other_name} and \
         {other_stem} for the file under the cursor of the other panel; {ask:Prompt} for a \
         value asked when the command runs. Write {{ and }} for braces. A name that starts with \
         “-” is passed as it is: write ./{name} to avoid an option.",
    ));
    help.set_selectable(true);
    program_box.append(&help);
    fields.append(&program_box);

    let options = adw::PreferencesGroup::new();
    for row in [
        form.folder_kind.upcast_ref::<gtk::Widget>(),
        form.folder.upcast_ref(),
        form.run.upcast_ref(),
        form.show_output.upcast_ref(),
        form.refresh.upcast_ref(),
        form.confirm.upcast_ref(),
        form.shell.upcast_ref(),
    ] {
        options.add(row);
    }
    fields.append(&options);
    if !cfg!(embedded_terminal) {
        form.run.set_selected(0);
    }

    content.append(&fields);

    let error = gtk::Label::new(None);
    error.set_widget_name("user-command-error");
    error.set_xalign(0.0);
    error.set_wrap(true);
    error.add_css_class("error");
    error.set_visible(false);
    footer.append(&error);

    let row = button_row();
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    let test = gtk::Button::with_label(&gettext("Test run"));
    test.set_widget_name("user-command-test");
    test.set_tooltip_text(Some(&gettext(
        "Runs the command now on the files of the panels, as it is in this form",
    )));
    let save = gtk::Button::with_label(&gettext("Save"));
    save.set_widget_name("user-command-save");
    save.add_css_class("suggested-action");
    for button in [&cancel, &test, &save] {
        row.append(button);
    }
    footer.append(&row);

    form.fill(&original);
    let others: Rc<Vec<UserCommandConfig>> = Rc::new(
        commands
            .iter()
            .enumerate()
            .filter(|(at, _)| Some(*at) != index)
            .map(|(_, command)| command.clone())
            .collect(),
    );

    // The id follows the title until the user edits it.
    let id_touched = Rc::new(Cell::new(index.is_some()));
    let setting_id = Rc::new(Cell::new(false));
    {
        let id_touched = id_touched.clone();
        let setting_id = setting_id.clone();
        form.id.connect_changed(move |_| {
            if !setting_id.get() {
                id_touched.set(true);
            }
        });
    }
    {
        let id = form.id.clone();
        let others = others.clone();
        form.title.connect_changed(move |title| {
            if id_touched.get() {
                return;
            }
            setting_id.set(true);
            id.set_text(&suggest_user_command_id(&title.text(), |candidate| {
                others.iter().any(|command| command.id == candidate)
            }));
            setting_id.set(false);
        });
    }

    // Validation: the message, and Save and Test run only for a usable command.
    let validate = {
        let form = form.clone();
        let others = others.clone();
        let error = error.clone();
        let save = save.clone();
        let test = test.clone();
        let program_box = program_box.clone();
        let script_box = script_box.clone();
        move || {
            form.folder
                .set_visible(form.folder_kind.selected() as usize == 2);
            form.show_output.set_sensitive(form.run.selected() == 0);
            let script = form.kind() == UserCommandKind::Script;
            for widget in [
                form.program.upcast_ref::<gtk::Widget>(),
                program_box.upcast_ref(),
                form.run.upcast_ref(),
                form.show_output.upcast_ref(),
                form.refresh.upcast_ref(),
                form.shell.upcast_ref(),
            ] {
                widget.set_visible(!script);
            }
            script_box.set_visible(script);
            form.confirm.set_subtitle(&if script {
                gettext("Shows each program the script starts, with its arguments, first")
            } else {
                gettext("Shows the command line first")
            });
            let candidate = form.command();
            let mut list: Vec<UserCommandConfig> = others.iter().cloned().collect();
            list.push(candidate);
            let problem = check_user_commands(&list)
                .into_iter()
                .find(|(at, _)| *at == list.len() - 1)
                .map(|(_, problem)| problem);
            match &problem {
                Some(problem) => {
                    error.set_label(&crate::commands::user_commands::describe_problem(problem));
                    error.set_visible(true);
                }
                None => error.set_visible(false),
            }
            save.set_sensitive(problem.is_none());
            test.set_sensitive(problem.is_none());
        }
    };
    let validate = crate::dialogs::dialog_defaults::while_open(&dialog, validate);
    for row in [
        &form.title,
        &form.id,
        &form.icon,
        &form.category,
        &form.program,
        &form.folder,
    ] {
        let validate = validate.clone();
        row.connect_changed(move |_| validate());
    }
    for combo in [&form.kind, &form.folder_kind, &form.run] {
        let validate = validate.clone();
        combo.connect_selected_notify(move |_| validate());
    }
    {
        let validate = validate.clone();
        form.arguments.buffer().connect_changed(move |_| validate());
    }
    {
        let validate = validate.clone();
        form.script.buffer().connect_changed(move |_| validate());
    }
    validate();

    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let form_for_test = form.clone();
    let weak_window = window.downgrade();
    test.connect_clicked(move |_| {
        if let Some(window) = weak_window.upgrade() {
            crate::commands::user_commands::test_run(&window, &form_for_test.command());
        }
    });
    let weak_window = window.downgrade();
    let editor = editor.clone();
    let weak = dialog.downgrade();
    save.connect_clicked(move |_| {
        let Some(window) = weak_window.upgrade() else {
            return;
        };
        let mut command = form.command();
        if command.id.is_empty() {
            command.id = suggest_user_command_id(command.display_title(), |candidate| {
                others.iter().any(|other| other.id == candidate)
            });
        }
        let mut list = window.config_snapshot().user_commands;
        match index {
            Some(at) if at < list.len() => list[at] = command,
            _ => list.push(command),
        }
        let position = index
            .filter(|at| *at + 1 < list.len())
            .unwrap_or(list.len() - 1);
        let row = format!("user-command-row-{}", list[position].id);
        if commit(&window, &editor, &list)
            && let Some(dialog) = weak.upgrade()
        {
            dialog.close();
            // The row and the button that opened the form were rebuilt.
            let editor = editor.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(editor) = editor.upgrade() {
                    focus_row(editor.upcast_ref(), &row, "user-command-edit");
                }
            });
        }
    });
    set_dialog_default(&dialog, &save);
    window.host_toasts_in(&dialog);
    dialog.present(Some(window));
}
