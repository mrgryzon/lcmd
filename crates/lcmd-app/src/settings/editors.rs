use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::{Config, SettingsPage, removal};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::{Section, save, window_weak};
use crate::i18n::{Fill, gettext, pgettext};
use crate::panel::ENTRY_COLOR_CLASSES;
use crate::window::LcmdWindow;
use crate::window::removal::{focus_nth, on_undone};

pub(super) fn add_associations_editor(window: &LcmdWindow, section: &Section) {
    let associations = window.config_snapshot().associations;
    let editor = section.new_block_group(
        &gettext("File associations"),
        &gettext(
            "Commands that open files by mask. They are used when no launch rule below \
             matches the file; a launch rule with “Open with…” comes first.",
        ),
        // Translators: search keywords of the File associations group in Preferences,
        // separated by spaces.
        &gettext("association mask application command open with"),
    );
    let editor = editor.widget;
    let values = Rc::new(RefCell::new(associations));
    for (index, association) in values.borrow().iter().enumerate() {
        association_row(
            Some(window),
            &editor,
            &values,
            index,
            &association.mask,
            &association.command,
        );
    }
    let add = gtk::Button::with_label(&gettext("Add association"));
    let weak = window.downgrade();
    let values_for_add = values.clone();
    let editor_for_add = editor.downgrade();
    add.connect_clicked(move |_| {
        let Some(editor) = editor_for_add.upgrade() else {
            return;
        };
        let index = values_for_add.borrow().len();
        values_for_add
            .borrow_mut()
            .push(lcmd_core::AssociationConfig::default());
        association_row(
            window_weak(&weak).as_ref(),
            &editor,
            &values_for_add,
            index,
            "",
            "",
        );
    });
    editor.add(&add);
}

pub(super) fn add_bookmark_editor(window: &LcmdWindow, page: &Section) {
    let section = page
        .new_block_group(
            &gettext("Bookmarks"),
            &gettext(
                "Folders and remote locations listed in the Places menu. Ctrl+Shift+D bookmarks the current folder.",
            ),
            // Translators: search keywords of the Bookmarks group in Preferences,
            // separated by spaces.
            &gettext("bookmarks places folder location label favorites"),
        )
        .widget;
    // Plain box: see `add_color_rule_editor`.
    let editor = gtk::Box::new(gtk::Orientation::Vertical, 12);
    rebuild_bookmark_editor(window, &editor);
    section.add(&editor);
    let (weak_window, weak_editor) = (window.downgrade(), editor.downgrade());
    on_undone(move |undone_in, removal, restored| {
        let (Some(window), Some(editor)) = (weak_window.upgrade(), weak_editor.upgrade()) else {
            return false;
        };
        if matches!(removal.item, removal::Removed::Bookmark(_)) {
            rebuild_bookmark_editor(&window, &editor);
            if window == *undone_in {
                focus_nth(&editor, BOOKMARK_REMOVE, restored.index);
            }
        }
        true
    });
}

const BOOKMARK_REMOVE: &str = "bookmark-remove";
const BOOKMARK_LOCATION: &str = "bookmark-location";
const COLOR_RULE_REMOVE: &str = "color-rule-remove";

/// Saves the bookmark list and rebuilds the editor from the stored value.
pub(super) fn commit_bookmarks(
    window: &LcmdWindow,
    editor: &gtk::Box,
    bookmarks: &[lcmd_core::BookmarkConfig],
) -> bool {
    match window.save_config_setting("places.bookmarks", &bookmarks.to_vec()) {
        Ok(()) => {
            rebuild_bookmark_editor(window, editor);
            true
        }
        Err(error) => {
            window.show_setting_error(&error);
            false
        }
    }
}

/// The controls of a bookmark's row: they wrap onto more lines in a narrow
/// window instead of widening the page.
fn wrapping(widgets: &[&gtk::Widget]) -> adw::WrapBox {
    let controls = adw::WrapBox::builder()
        .natural_line_length(520)
        .child_spacing(6)
        .line_spacing(6)
        .align(1.0)
        .valign(gtk::Align::Center)
        .margin_top(6)
        .margin_bottom(6)
        .build();
    for widget in widgets {
        controls.append(*widget);
    }
    controls
}

#[allow(clippy::too_many_lines)]
pub(super) fn rebuild_bookmark_editor(window: &LcmdWindow, editor: &gtk::Box) {
    use lcmd_core::places;

    while let Some(child) = editor.first_child() {
        editor.remove(&child);
    }
    let bookmarks = window.config_snapshot().places.bookmarks;
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    for (index, bookmark) in bookmarks.iter().enumerate() {
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&places::display_name(bookmark));
        row.set_subtitle(&bookmark.location);
        row.set_subtitle_selectable(true);
        let label = gtk::Entry::builder()
            .placeholder_text(places::default_label(&bookmark.location))
            .text(&bookmark.label)
            .valign(gtk::Align::Center)
            .width_chars(14)
            .tooltip_text(gettext("Label shown in Places (Enter saves)"))
            .build();
        let up = icon_button("go-up-symbolic", &gettext("Move up"));
        up.set_sensitive(index > 0);
        let down = icon_button("go-down-symbolic", &gettext("Move down"));
        down.set_sensitive(index + 1 < bookmarks.len());
        let remove = icon_button("user-trash-symbolic", &gettext("Remove bookmark"));
        remove.set_widget_name(BOOKMARK_REMOVE);
        // The three buttons stay together on a line.
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        for button in [&up, &down, &remove] {
            buttons.append(button);
        }
        row.add_suffix(&wrapping(&[label.upcast_ref(), buttons.upcast_ref()]));
        list.append(&row);

        let apply = {
            let weak = window.downgrade();
            let editor = editor.downgrade();
            move |change: &dyn Fn(&mut Vec<lcmd_core::BookmarkConfig>) -> bool| {
                let (Some(window), Some(editor)) = (weak.upgrade(), editor.upgrade()) else {
                    return;
                };
                let mut updated = window.config_snapshot().places.bookmarks;
                if change(&mut updated) {
                    commit_bookmarks(&window, &editor, &updated);
                }
            }
        };
        // Saving a label does not rebuild the list: that would drop the
        // widget a click on another row is about to reach.
        let save_label = {
            let weak = window.downgrade();
            let location = bookmark.location.clone();
            let row = row.downgrade();
            move |entry: &gtk::Entry| {
                let (Some(window), Some(row)) = (weak.upgrade(), row.upgrade()) else {
                    return;
                };
                let mut bookmarks = window.config_snapshot().places.bookmarks;
                let Some(position) = bookmarks.iter().position(|b| b.location == location) else {
                    return;
                };
                if bookmarks[position].label == entry.text().trim()
                    || places::rename(&mut bookmarks, position, &entry.text()).is_err()
                {
                    return;
                }
                match window.save_config_setting("places.bookmarks", &bookmarks) {
                    Ok(()) => row.set_title(&places::display_name(&bookmarks[position])),
                    Err(error) => window.show_setting_error(&error),
                }
            }
        };
        let activate_label = save_label.clone();
        label.connect_activate(move |entry| activate_label(entry));
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(move |focus| {
            if let Some(label) = focus.widget().and_downcast::<gtk::Entry>() {
                save_label(&label);
            }
        });
        label.add_controller(focus);
        for (button, delta) in [(&up, -1_isize), (&down, 1)] {
            let apply = apply.clone();
            let location = bookmark.location.clone();
            button.connect_clicked(move |_| {
                let location = location.clone();
                apply(&move |bookmarks| {
                    bookmarks
                        .iter()
                        .position(|b| b.location == location)
                        .is_some_and(|position| places::move_by(bookmarks, position, delta).is_ok())
                });
            });
        }
        let location = bookmark.location.clone();
        let (weak, weak_editor) = (window.downgrade(), editor.downgrade());
        remove.connect_clicked(move |_| {
            let (Some(window), Some(editor)) = (weak.upgrade(), weak_editor.upgrade()) else {
                return;
            };
            let removed = window.remove_entry(None, |config| {
                let index = config
                    .places
                    .bookmarks
                    .iter()
                    .position(|b| b.location == location)?;
                removal::remove_bookmark(config, index)
            });
            if let Some(index) = removed {
                rebuild_bookmark_editor(&window, &editor);
                if !focus_nth(&editor, BOOKMARK_REMOVE, index) {
                    focus_nth(&editor, BOOKMARK_LOCATION, 0);
                }
            }
        });
    }
    if list.first_child().is_some() {
        editor.append(&list);
    }

    let add_row = adw::ActionRow::new();
    add_row.set_title(&gettext("New bookmark"));
    let location = gtk::Entry::builder()
        .placeholder_text(gettext("/path or sftp://host/path"))
        .valign(gtk::Align::Center)
        .width_chars(16)
        .max_width_chars(24)
        .build();
    let label = gtk::Entry::builder()
        .placeholder_text(gettext("Label (optional)"))
        .valign(gtk::Align::Center)
        .width_chars(14)
        .build();
    location.set_widget_name(BOOKMARK_LOCATION);
    crate::a11y::label(&location, &gettext("Bookmark location"));
    crate::a11y::label(&label, &gettext("Bookmark label"));
    let add = gtk::Button::with_label(&gettext("Add bookmark"));
    add.set_valign(gtk::Align::Center);
    add_row.add_suffix(&wrapping(&[
        location.upcast_ref(),
        label.upcast_ref(),
        add.upcast_ref(),
    ]));
    let add_list = gtk::ListBox::new();
    add_list.set_selection_mode(gtk::SelectionMode::None);
    add_list.add_css_class("boxed-list");
    add_list.append(&add_row);
    editor.append(&add_list);
    let weak = window.downgrade();
    // Weak: the entries and the button that call this are in the editor.
    let fields = (editor.downgrade(), location.downgrade(), label.downgrade());
    let add_bookmark = move || {
        let (Some(window), Some(editor), Some(location), Some(label)) = (
            weak.upgrade(),
            fields.0.upgrade(),
            fields.1.upgrade(),
            fields.2.upgrade(),
        ) else {
            return;
        };
        let mut updated = window.config_snapshot().places.bookmarks;
        match places::add(&mut updated, &location.text(), &label.text()) {
            Ok(_) => {
                commit_bookmarks(&window, &editor, &updated);
            }
            Err(error) => {
                location.add_css_class("error");
                window.show_setting_error(&error.to_string());
            }
        }
    };
    for entry in [&location, &label] {
        let add_bookmark = add_bookmark.clone();
        entry.connect_activate(move |_| add_bookmark());
    }
    add.connect_clicked(move |_| add_bookmark());
}

pub(super) fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.add_css_class("flat");
    button.set_valign(gtk::Align::Center);
    button.set_tooltip_text(Some(tooltip));
    button
}

pub(super) fn add_saved_patterns_editor(window: &LcmdWindow, page: &Section) {
    let group = page
        .new_block_group(
            &gettext("Saved patterns"),
            &gettext("Named patterns offered by Select, Unselect and Filter."),
            // Translators: search keywords of the Saved patterns group in Preferences,
            // separated by spaces.
            &gettext("saved pattern glob regex regular expression mask select filter"),
        )
        .widget;
    group.add(&crate::settings::pattern_prefs::build_editor(window));
}

pub(super) fn add_color_rule_editor(window: &LcmdWindow, page: &Section) {
    let section = page
        .new_block_group(
            &gettext("Entry colors"),
            &gettext("The first matching mask sets an entry's color."),
            // Translators: search keywords of the Entry colors group in Preferences,
            // separated by spaces.
            &gettext("color rule mask highlight"),
        )
        .widget;
    // The rows live in a plain box that can be cleared on rebuild: the children
    // of an AdwPreferencesGroup are internal widgets that it refuses to remove.
    let editor = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let values = Rc::new(RefCell::new(window.config_snapshot().color_rules));
    let pending_new = Rc::new(Cell::new(false));
    rebuild_color_rule_editor(window, &editor, values.clone(), pending_new.clone());
    section.add(&editor);
    let (weak_window, weak_editor) = (window.downgrade(), editor.downgrade());
    on_undone(move |undone_in, removal, restored| {
        let (Some(window), Some(editor)) = (weak_window.upgrade(), weak_editor.upgrade()) else {
            return false;
        };
        if matches!(removal.item, removal::Removed::ColorRule(_)) {
            *values.borrow_mut() = window.config_snapshot().color_rules;
            rebuild_color_rule_editor(&window, &editor, values.clone(), pending_new.clone());
            if window == *undone_in {
                focus_nth(&editor, COLOR_RULE_REMOVE, restored.index);
            }
        }
        true
    });
}

pub(super) fn rebuild_color_rule_editor(
    window: &LcmdWindow,
    editor: &gtk::Box,
    values: Rc<RefCell<Vec<lcmd_core::ColorRuleConfig>>>,
    pending_new: Rc<Cell<bool>>,
) {
    while let Some(child) = editor.first_child() {
        editor.remove(&child);
    }
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    for index in 0..values.borrow().len() {
        color_rule_row(window, editor, &list, &values, &pending_new, Some(index));
    }
    if pending_new.get() {
        color_rule_row(window, editor, &list, &values, &pending_new, None);
    }
    if list.first_child().is_some() {
        editor.append(&list);
    }
    let add = gtk::Button::with_label(&gettext("Add rule"));
    add.set_widget_name("color-rule-add");
    add.set_sensitive(!pending_new.get());
    let weak = window.downgrade();
    let editor_for_add = editor.downgrade();
    add.connect_clicked(move |_| {
        let (Some(window), Some(editor)) = (weak.upgrade(), editor_for_add.upgrade()) else {
            return;
        };
        pending_new.set(true);
        rebuild_color_rule_editor(&window, &editor, values.clone(), pending_new.clone());
    });
    editor.append(&add);
}

#[allow(clippy::too_many_lines)]
pub(super) fn color_rule_row(
    window: &LcmdWindow,
    group: &gtk::Box,
    list: &gtk::ListBox,
    values: &Rc<RefCell<Vec<lcmd_core::ColorRuleConfig>>>,
    pending_new: &Rc<Cell<bool>>,
    index: Option<usize>,
) {
    let rule = index
        .and_then(|index| values.borrow().get(index).cloned())
        .unwrap_or_default();
    let row = adw::ActionRow::new();
    row.set_title(&if index.is_some() {
        gettext("Entry color rule")
    } else {
        gettext("New entry color rule")
    });
    let mask_entry = gtk::Entry::builder()
        .placeholder_text(gettext("Mask (e.g. *.rs;*.toml)"))
        .text(&rule.mask)
        .width_chars(18)
        .build();
    let classes = gtk::DropDown::from_strings(
        &ENTRY_COLOR_CLASSES
            .iter()
            .map(|(_, label)| gettext(label))
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    let selected_class = ENTRY_COLOR_CLASSES
        .iter()
        .position(|(class, _)| *class == rule.css_class)
        .unwrap_or(0);
    classes.set_selected(u32::try_from(selected_class).unwrap_or_default());
    row.add_suffix(&mask_entry);
    row.add_suffix(&classes);
    let save_button = gtk::Button::with_label(&pgettext("button", "Save"));
    save_button.add_css_class("flat");
    row.add_suffix(&save_button);
    let remove_button = gtk::Button::with_label(&gettext("Remove"));
    remove_button.add_css_class("flat");
    remove_button.set_widget_name(COLOR_RULE_REMOVE);
    row.add_suffix(&remove_button);

    mask_entry.set_widget_name(&format!(
        "color-rule-mask-{}",
        index.unwrap_or(values.borrow().len())
    ));
    let save = save_button.downgrade();
    mask_entry.connect_activate(move |_| {
        if let Some(save) = save.upgrade() {
            save.emit_clicked();
        }
    });

    let weak = window.downgrade();
    let group_for_save = group.downgrade();
    let values_for_save = values.clone();
    let pending_for_save = pending_new.clone();
    let mask_for_save = mask_entry.clone();
    let classes_for_save = classes.clone();
    save_button.connect_clicked(move |_| {
        let (Some(window), Some(group)) = (weak.upgrade(), group_for_save.upgrade()) else {
            return;
        };
        let mask = mask_for_save.text().to_string();
        if mask.trim().is_empty() {
            window.show_setting_error(&gettext("Entry color rules require a mask."));
            mask_for_save.add_css_class("error");
            return;
        }
        if let Err(error) = lcmd_core::Mask::parse(&mask) {
            window.show_setting_error(
                // Translators: {error} is the reason the mask is invalid.
                &gettext("Invalid entry color mask: {error}").fill(&[("error", &error)]),
            );
            mask_for_save.add_css_class("error");
            return;
        }
        mask_for_save.remove_css_class("error");
        let Some((css_class, _)) = ENTRY_COLOR_CLASSES
            .get(classes_for_save.selected() as usize)
            .copied()
        else {
            window.show_setting_error(&gettext("Select a valid entry color."));
            return;
        };
        let rule = lcmd_core::ColorRuleConfig {
            mask,
            css_class: css_class.to_owned(),
        };
        let mut updated = values_for_save.borrow().clone();
        match index {
            Some(index) => {
                let Some(existing) = updated.get_mut(index) else {
                    window.show_setting_error(&gettext("Entry color rule no longer exists."));
                    return;
                };
                *existing = rule;
            }
            None if pending_for_save.get() => updated.push(rule),
            None => {
                window.show_setting_error(&gettext("Entry color rule editor is no longer active."));
                return;
            }
        }
        match window.save_config_setting("color_rules", &updated) {
            Ok(()) => {
                *values_for_save.borrow_mut() = updated;
                if index.is_none() {
                    pending_for_save.set(false);
                }
                let typing = mask_for_save.has_focus() || mask_for_save.focus_child().is_some();
                let saved = mask_for_save.widget_name();
                rebuild_color_rule_editor(
                    &window,
                    &group,
                    values_for_save.clone(),
                    pending_for_save.clone(),
                );
                // Saved with Enter: the field was rebuilt, the focus goes to
                // the new one.
                if typing {
                    focus_named(group.upcast_ref(), &saved);
                }
            }
            Err(error) => window.show_setting_error(&error),
        }
    });

    let weak = window.downgrade();
    let group_for_remove = group.downgrade();
    let values_for_remove = values.clone();
    let pending_for_remove = pending_new.clone();
    remove_button.connect_clicked(move |_| {
        let (Some(window), Some(group)) = (weak.upgrade(), group_for_remove.upgrade()) else {
            return;
        };
        let removed = if let Some(index) = index {
            if index >= values_for_remove.borrow().len() {
                window.show_setting_error(&gettext("Entry color rule no longer exists."));
                return;
            }
            let Some(removed) =
                window.remove_entry(None, |config| removal::remove_color_rule(config, index))
            else {
                return;
            };
            *values_for_remove.borrow_mut() = window.config_snapshot().color_rules;
            removed
        } else {
            pending_for_remove.set(false);
            values_for_remove.borrow().len()
        };
        rebuild_color_rule_editor(
            &window,
            &group,
            values_for_remove.clone(),
            pending_for_remove.clone(),
        );
        if !focus_nth(&group, COLOR_RULE_REMOVE, removed) {
            focus_nth(&group, "color-rule-add", 0);
        }
    });
    list.append(&row);
}

pub(super) fn association_row(
    window: Option<&LcmdWindow>,
    group: &adw::PreferencesGroup,
    values: &Rc<RefCell<Vec<lcmd_core::AssociationConfig>>>,
    index: usize,
    mask: &str,
    command: &str,
) {
    let Some(window) = window else { return };
    let row = adw::ActionRow::new();
    row.set_title(&gettext("Association"));
    let mask_entry = gtk::Entry::builder()
        .placeholder_text(gettext("Mask (e.g. *.txt)"))
        .text(mask)
        .build();
    let command_entry = gtk::Entry::builder()
        .placeholder_text(gettext("Application command"))
        .text(command)
        .build();
    row.add_suffix(&mask_entry);
    row.add_suffix(&command_entry);
    let weak = window.downgrade();
    for entry in [&mask_entry, &command_entry] {
        let values = values.clone();
        let weak = weak.clone();
        let entries = (mask_entry.downgrade(), command_entry.downgrade());
        entry.connect_changed(move |_| {
            let (Some(mask_entry), Some(command_entry)) =
                (entries.0.upgrade(), entries.1.upgrade())
            else {
                return;
            };
            let mut values = values.borrow_mut();
            if let Some(association) = values.get_mut(index) {
                association.mask = mask_entry.text().to_string();
                association.command = command_entry.text().to_string();
            }
            save(window_weak(&weak), "associations", &*values);
        });
    }
    group.add(&row);
}

pub(super) fn reset_page(window: &LcmdWindow, page: SettingsPage) {
    let defaults = Config::default();
    let defaults = match toml::Value::try_from(&defaults) {
        Ok(defaults) => defaults,
        Err(error) => {
            // Translators: {error} is the reason the defaults could not be loaded.
            window.show_setting_error(
                &gettext("Could not load defaults: {error}").fill(&[("error", &error)]),
            );
            return;
        }
    };
    for setting in page.settings {
        let value = setting
            .key
            .split('.')
            .try_fold(defaults.clone(), |value, segment| {
                value.get(segment).cloned().ok_or(())
            });
        match value {
            Ok(value) => reset_setting(window, setting.key, &value),
            Err(()) => window.show_setting_error(
                // Translators: {key} is the internal name of a setting.
                &gettext("Could not find default value for setting {key}")
                    .fill(&[("key", &setting.key)]),
            ),
        }
    }
    match page.id {
        "toolbar" => {
            reset_setting(window, "toolbar", &Config::default().toolbar);
        }
        "keyboard" => {
            reset_setting(
                window,
                "keymap.bindings",
                &BTreeMap::<String, Vec<String>>::new(),
            );
        }
        "terminal" => {
            let terminal = Config::default().terminal;
            reset_setting(window, "terminal.command", &terminal.command);
            reset_setting(window, "terminal.arguments", &terminal.arguments);
            reset_setting(window, "terminal.height", &terminal.height);
            reset_setting(window, "terminal.shell", &terminal.shell);
            reset_setting(window, "terminal.color_scheme", &terminal.color_scheme);
            reset_setting(
                window,
                "terminal.command_line_output",
                &terminal.command_line_output,
            );
            reset_setting(
                window,
                "terminal.external_command",
                &terminal.external_command,
            );
            reset_setting(
                window,
                "terminal.follow_active_directory",
                &terminal.follow_active_directory,
            );
        }
        "panels" => {
            reset_setting(window, "view_modes", &Config::default().view_modes);
        }
        "general" => {
            reset_setting(window, "associations", &Config::default().associations);
        }
        _ => {}
    }
}

pub(super) fn reset_setting<T: serde::Serialize>(window: &LcmdWindow, key: &str, value: &T) {
    if let Err(error) = window.save_config_setting(key, value) {
        // Translators: {key} is the internal name of a setting; {error} the reason.
        window.show_setting_error(
            &gettext("Could not reset {key}: {error}").fill(&[("key", &key), ("error", &error)]),
        );
    }
}

/// Focuses the widget named `name` below `root`.
fn focus_named(root: &gtk::Widget, name: &str) -> bool {
    if root.widget_name() == name {
        return root.grab_focus();
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if focus_named(&current, name) {
            return true;
        }
        child = current.next_sibling();
    }
    false
}
