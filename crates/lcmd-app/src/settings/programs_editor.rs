//! The Preferences > General "Launch rules" editor: the ordered rules that
//! decide what Enter does with an executable file, and with which application
//! it opens a file (`[[programs.rules]]`). Each row has an optional name mask,
//! the kind of file, the action and, for "Open with…", the application on a
//! button; rules are reordered and removed with buttons. Every change is saved
//! at once.

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::removal::{self, Removed};
use lcmd_core::{LaunchAction, LaunchRule, RuleApplication, RuleKind};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::{Section, icon_button};
use crate::i18n::{Fill, gettext};
use crate::launch::open_with::{find_application, pick_application};
use crate::window::LcmdWindow;
use crate::window::removal::{focus_nth, on_undone};

const KEY: &str = "programs.rules";
const REMOVE: &str = "launch-rule-remove";
const ADD: &str = "launch-rule-add";

fn kind_label(kind: RuleKind) -> String {
    match kind {
        RuleKind::Any => gettext("Any program"),
        RuleKind::AnyFile => gettext("Any file"),
        RuleKind::Script => gettext("Script (starts with #!)"),
        RuleKind::Binary => gettext("Native program"),
        RuleKind::AppImage => gettext("AppImage"),
        RuleKind::Batch => gettext("Batch file (.bat, .cmd)"),
        RuleKind::PowerShell => gettext("PowerShell script (.ps1)"),
        RuleKind::Program => gettext("Windows program (.exe, .com)"),
        RuleKind::Installer => gettext("Windows installer (.msi)"),
    }
}

fn action_label(action: LaunchAction) -> String {
    match action {
        LaunchAction::Terminal => gettext("Run in a terminal window"),
        LaunchAction::Detached => gettext("Run in the background"),
        LaunchAction::Ask => gettext("Ask"),
        LaunchAction::Open => gettext("Open as a document"),
        LaunchAction::OpenWith => gettext("Open with…"),
    }
}

/// The actions a rule of `kind` offers: nothing can be run or asked about for
/// a file that need not be a program.
fn actions_for(kind: RuleKind) -> &'static [LaunchAction] {
    if kind == RuleKind::AnyFile {
        &[LaunchAction::Open, LaunchAction::OpenWith]
    } else {
        &LaunchAction::ALL
    }
}

fn action_model(actions: &[LaunchAction]) -> gtk::StringList {
    let labels: Vec<String> = actions.iter().map(|action| action_label(*action)).collect();
    gtk::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>())
}

pub(super) fn add_programs_editor(window: &LcmdWindow, section: &Section) {
    let group = section
        .new_block_group(
            &gettext("Launch rules"),
            &gettext(
                "What Enter does with an executable file, and with any file that a rule of the \
                 kind “Any file” matches. The first rule whose kind and name mask match is \
                 used. A program without a matching rule asks; any other file opens by the \
                 file associations, then in its default application.",
            ),
            // Translators: search keywords of the Launch rules group in Preferences,
            // separated by spaces.
            &gettext("launch rules run execute program script terminal appimage exe bat open with"),
        )
        .widget;
    // A plain box that can be cleared on rebuild (see `add_color_rule_editor`).
    let editor = gtk::Box::new(gtk::Orientation::Vertical, 12);
    rebuild(window, &editor);
    group.add(&editor);
    let (weak_window, weak_editor) = (window.downgrade(), editor.downgrade());
    on_undone(move |undone_in, removal, restored| {
        let (Some(window), Some(editor)) = (weak_window.upgrade(), weak_editor.upgrade()) else {
            return false;
        };
        if matches!(removal.item, Removed::LaunchRule(_)) {
            rebuild(&window, &editor);
            if window == *undone_in {
                focus_nth(&editor, REMOVE, restored.index);
            }
        }
        true
    });
}

/// Saves `rules` and shows the stored list again; `false` after an error.
fn commit(window: &LcmdWindow, editor: &gtk::Box, rules: &[LaunchRule], rebuild_rows: bool) {
    match window.save_config_setting(KEY, &rules.to_vec()) {
        Ok(()) if rebuild_rows => rebuild(window, editor),
        Ok(()) => {}
        Err(error) => window.show_setting_error(&error),
    }
}

fn rebuild(window: &LcmdWindow, editor: &gtk::Box) {
    while let Some(child) = editor.first_child() {
        editor.remove(&child);
    }
    let rules = window.config_snapshot().programs.rules;
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    for (index, rule) in rules.iter().enumerate() {
        list.append(&rule_row(window, editor, index, rules.len(), rule));
    }
    if !rules.is_empty() {
        editor.append(&list);
    }
    let add = gtk::Button::with_label(&gettext("Add rule"));
    add.set_widget_name(ADD);
    add.set_halign(gtk::Align::Start);
    let weak = window.downgrade();
    let editor_for_add = editor.downgrade();
    add.connect_clicked(move |_| {
        if let (Some(window), Some(editor)) = (weak.upgrade(), editor_for_add.upgrade()) {
            let mut rules = window.config_snapshot().programs.rules;
            rules.push(LaunchRule::default());
            commit(&window, &editor, &rules, true);
        }
    });
    editor.append(&add);
}

/// The widgets of one rule row that follow the stored rule.
struct Row {
    frame: glib::WeakRef<adw::ActionRow>,
    warning: glib::WeakRef<gtk::Image>,
    actions: glib::WeakRef<gtk::DropDown>,
    application: glib::WeakRef<gtk::Button>,
    /// The kind whose actions the drop-down lists.
    listed: Cell<RuleKind>,
    /// Set while the drop-down is changed here.
    updating: Cell<bool>,
}

impl Row {
    /// Makes the action list, the application button and the warning agree
    /// with `rule`.
    fn show(&self, rule: &LaunchRule) {
        let (Some(row), Some(warning), Some(actions), Some(application)) = (
            self.frame.upgrade(),
            self.warning.upgrade(),
            self.actions.upgrade(),
            self.application.upgrade(),
        ) else {
            return;
        };
        let offered = actions_for(rule.kind);
        self.updating.set(true);
        if actions_for(self.listed.replace(rule.kind)) != offered {
            actions.set_model(Some(&action_model(offered)));
        }
        // An action of a hand-edited file that is not offered shows as what it
        // means for a document.
        let position = offered
            .iter()
            .position(|action| *action == rule.action)
            .or_else(|| {
                offered
                    .iter()
                    .position(|action| *action == LaunchAction::Open)
            })
            .and_then(|position| u32::try_from(position).ok())
            .unwrap_or(0);
        actions.set_selected(position);
        self.updating.set(false);
        application.set_visible(rule.action == LaunchAction::OpenWith);
        show_application(&application, rule);
        let catches_all = rule.kind == RuleKind::AnyFile && rule.mask.trim().is_empty();
        warning.set_visible(catches_all);
        row.set_subtitle(&if catches_all {
            gettext("Matches every file, programs too")
        } else {
            String::new()
        });
    }
}

/// Icon and name of the rule's application on its button.
fn show_application(button: &gtk::Button, rule: &LaunchRule) {
    let symbolic = |name: &str| gtk::Image::from_icon_name(name);
    let (icon, name, missing) = match rule.application() {
        Some(RuleApplication::Desktop(id)) => match find_application(id) {
            Some(app) => (
                app.icon().map_or_else(
                    || symbolic("application-x-executable-symbolic"),
                    |icon| {
                        let image = gtk::Image::new();
                        crate::appearance::kept_icons::show(&image, &icon);
                        image
                    },
                ),
                app.display_name().to_string(),
                false,
            ),
            None => (
                symbolic("dialog-warning-symbolic"),
                // Translators: {app} is the identifier of an application that is not installed.
                gettext("{app} (missing)")
                    .fill(&[("app", &id.strip_suffix(".desktop").unwrap_or(id))]),
                true,
            ),
        },
        Some(RuleApplication::Command(command)) => (
            symbolic("utilities-terminal-symbolic"),
            command.to_owned(),
            false,
        ),
        None => (
            symbolic("dialog-warning-symbolic"),
            gettext("Choose application"),
            true,
        ),
    };
    let label = gtk::Label::new(Some(&name));
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_max_width_chars(20);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.append(&icon);
    content.append(&label);
    if missing {
        content.add_css_class("warning");
    }
    button.set_child(Some(&content));
    button.set_tooltip_text(Some(&name));
    // Translators: {app} is the name of the application of a launch rule, or says that it is missing.
    crate::a11y::label(
        button,
        &gettext("Application: {app}").fill(&[("app", &name)]),
    );
}

/// Changes the stored rule `index` and shows it in its row.
fn change(window: &LcmdWindow, row: &Row, index: usize, edit: impl FnOnce(&mut LaunchRule)) {
    let mut rules = window.config_snapshot().programs.rules;
    let Some(stored) = rules.get_mut(index) else {
        return;
    };
    edit(stored);
    if let Err(error) = window.save_config_setting(KEY, &rules) {
        window.show_setting_error(&error);
    }
    if let Some(stored) = window.config_snapshot().programs.rules.get(index) {
        row.show(stored);
    }
}

/// Opens the chooser for the application of rule `index`. With `action` the
/// choice also sets the action; cancelling shows the former one again.
fn choose(
    window: &LcmdWindow,
    parent: &gtk::Box,
    row: &Rc<Row>,
    index: usize,
    action: Option<LaunchAction>,
) {
    let Some(rule) = window.config_snapshot().programs.rules.get(index).cloned() else {
        return;
    };
    let weak = window.downgrade();
    let row = row.clone();
    pick_application(window, parent, &rule, move |picked| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let Some(picked) = picked else {
            if let Some(stored) = window.config_snapshot().programs.rules.get(index) {
                row.show(stored);
            }
            return;
        };
        change(&window, &row, index, |stored| {
            picked.store_in(stored);
            if let Some(action) = action {
                stored.action = action;
            }
        });
    });
}

#[allow(clippy::too_many_lines)]
fn rule_row(
    window: &LcmdWindow,
    editor: &gtk::Box,
    index: usize,
    count: usize,
    rule: &LaunchRule,
) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    // Translators: {number} is the position of a launch rule in the list, from 1.
    row.set_title(&gettext("Rule {number}").fill(&[("number", &(index + 1))]));
    let warning = gtk::Image::from_icon_name("dialog-warning-symbolic");
    warning.add_css_class("warning");
    row.add_prefix(&warning);

    let mask = gtk::Entry::builder()
        .placeholder_text(gettext("Name mask (optional)"))
        .tooltip_text(gettext("Name mask, e.g. *.sh; empty matches every name"))
        .text(&rule.mask)
        .valign(gtk::Align::Center)
        .width_chars(14)
        .build();
    mask.update_property(&[gtk::accessible::Property::Label(&gettext(
        "Name mask of the launch rule",
    ))]);
    let kinds = gtk::DropDown::from_strings(
        &RuleKind::ALL
            .iter()
            .map(|kind| kind_label(*kind))
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    kinds.set_valign(gtk::Align::Center);
    kinds.set_tooltip_text(Some(&gettext("Kind of file")));
    crate::a11y::label(&kinds, &gettext("Kind of file"));
    kinds.set_selected(
        RuleKind::ALL
            .iter()
            .position(|kind| *kind == rule.kind)
            .and_then(|position| u32::try_from(position).ok())
            .unwrap_or(0),
    );
    let actions = gtk::DropDown::builder()
        .model(&action_model(actions_for(rule.kind)))
        .valign(gtk::Align::Center)
        .tooltip_text(gettext("What Enter does"))
        .build();
    crate::a11y::label(&actions, &gettext("What Enter does"));
    let application = gtk::Button::new();
    application.set_valign(gtk::Align::Center);
    application.set_widget_name("launch-rule-application");
    let up = icon_button("go-up-symbolic", &gettext("Move rule up"));
    up.set_sensitive(index > 0);
    let down = icon_button("go-down-symbolic", &gettext("Move rule down"));
    down.set_sensitive(index + 1 < count);
    let remove = icon_button("user-trash-symbolic", &gettext("Remove rule"));
    remove.set_widget_name(REMOVE);
    // The controls side by side need about 700 px. They wrap onto more lines
    // instead of widening the page, and ask for no more than leaves the
    // row's title its width: asking for all of it broke "Rule 9" into pieces
    // where the controls happened to fit on one line.
    let controls = adw::WrapBox::builder()
        .natural_line_length(480)
        .child_spacing(6)
        .line_spacing(6)
        .align(1.0)
        .valign(gtk::Align::Center)
        .build();
    // The three buttons stay together on a line.
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    for button in [&up, &down, &remove] {
        buttons.append(button);
    }
    for widget in [
        mask.upcast_ref::<gtk::Widget>(),
        kinds.upcast_ref(),
        actions.upcast_ref(),
        application.upcast_ref(),
        buttons.upcast_ref(),
    ] {
        controls.append(widget);
    }
    row.add_suffix(&controls);

    let shown = Rc::new(Row {
        frame: row.downgrade(),
        warning: warning.downgrade(),
        actions: actions.downgrade(),
        application: application.downgrade(),
        listed: Cell::new(rule.kind),
        updating: Cell::new(false),
    });
    shown.show(rule);

    // Edits of the row change the stored rule in place.
    let weak = window.downgrade();
    let row_state = shown.clone();
    mask.connect_changed(move |mask| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let text = mask.text().to_string();
        if !text.trim().is_empty() && lcmd_core::Mask::parse(&text).is_err() {
            mask.add_css_class("error");
            return;
        }
        mask.remove_css_class("error");
        change(&window, &row_state, index, |stored| stored.mask = text);
    });
    let weak = window.downgrade();
    let row_state = shown.clone();
    kinds.connect_selected_notify(move |kinds| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let kind = RuleKind::ALL
            .get(kinds.selected() as usize)
            .copied()
            .unwrap_or_default();
        change(&window, &row_state, index, |stored| {
            stored.kind = kind;
            if !actions_for(kind).contains(&stored.action) {
                stored.action = LaunchAction::Open;
            }
        });
    });
    let weak = window.downgrade();
    let row_state = shown.clone();
    let weak_editor = editor.downgrade();
    actions.connect_selected_notify(move |actions| {
        if row_state.updating.get() {
            return;
        }
        let (Some(window), Some(editor)) = (weak.upgrade(), weak_editor.upgrade()) else {
            return;
        };
        let Some(action) = actions_for(row_state.listed.get())
            .get(actions.selected() as usize)
            .copied()
        else {
            return;
        };
        let without_application = window
            .config_snapshot()
            .programs
            .rules
            .get(index)
            .is_some_and(|rule| rule.application().is_none());
        // Without an application the action is stored once one is chosen.
        if action == LaunchAction::OpenWith && without_application {
            choose(&window, &editor, &row_state, index, Some(action));
        } else {
            change(&window, &row_state, index, |stored| stored.action = action);
        }
    });
    let weak = window.downgrade();
    let weak_editor = editor.downgrade();
    application.connect_clicked(move |_| {
        if let (Some(window), Some(editor)) = (weak.upgrade(), weak_editor.upgrade()) {
            choose(&window, &editor, &shown, index, None);
        }
    });

    let reorder = |button: &gtk::Button, target: usize| {
        let weak = window.downgrade();
        let editor = editor.downgrade();
        button.connect_clicked(move |_| {
            let (Some(window), Some(editor)) = (weak.upgrade(), editor.upgrade()) else {
                return;
            };
            let mut rules = window.config_snapshot().programs.rules;
            if index < rules.len() && target < rules.len() {
                rules.swap(index, target);
                commit(&window, &editor, &rules, true);
            }
        });
    };
    if let Some(above) = index.checked_sub(1) {
        reorder(&up, above);
    }
    reorder(&down, index + 1);
    let weak = window.downgrade();
    let weak_editor = editor.downgrade();
    remove.connect_clicked(move |_| {
        let (Some(window), Some(editor)) = (weak.upgrade(), weak_editor.upgrade()) else {
            return;
        };
        let removed =
            window.remove_entry(None, |config| removal::remove_launch_rule(config, index));
        if let Some(index) = removed {
            rebuild(&window, &editor);
            if !focus_nth(&editor, REMOVE, index) {
                focus_nth(&editor, ADD, 0);
            }
        }
    });
    row
}
