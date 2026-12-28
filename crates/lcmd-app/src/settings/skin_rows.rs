//! The "Skin" rows of Preferences: the skin to use, the buttons that add and
//! remove your own ones and open their folder, and what is wrong with the one
//! in use.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::appearance::skin;
use lcmd_core::appearance::skin::desktop::Desktop;
use lcmd_core::{Location, Msg, Setting};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::{SettingsGroup, description_text, save, window_weak};
use crate::appearance::{skin_add, skins};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

/// The values of the drop-down and their labels; `current` stays listed when
/// there is no such skin, so that the row shows what is saved.
fn choices(window: &LcmdWindow, current: &str) -> Vec<(String, String)> {
    let mut choices = vec![
        (skin::DESKTOP.to_owned(), gettext("Follow desktop")),
        // Translators: the name of the plain GNOME look; do not translate
        // "Adwaita".
        (skin::ADWAITA.to_owned(), gettext("Adwaita")),
    ];
    choices.extend(
        skins::builtins()
            .iter()
            .map(|builtin| (builtin.id.to_owned(), gettext(builtin.name))),
    );
    choices.extend(skin::custom_skins(
        &skins::folder(window),
        skins::builtins(),
    ));
    if !choices.iter().any(|(id, _)| id == current) {
        choices.push((
            current.to_owned(),
            // Translators: a skin chosen in Preferences whose folder is gone;
            // {name} is its name.
            gettext("{name} (not found)").fill(&[("name", &current)]),
        ));
    }
    choices
}

pub(super) fn add_skin_rows(window: &LcmdWindow, group: &SettingsGroup, setting: &Setting) {
    let current = window.config_snapshot().appearance.skin;
    let choices = Rc::new(RefCell::new(choices(window, &current)));
    let combo = adw::ComboRow::builder()
        .title(gettext(setting.label))
        .build();
    let key = setting.key;
    // Set while the list is filled again, which is not a choice of the user.
    let filling = Rc::new(Cell::new(false));
    fill(&combo, &choices.borrow(), &current);
    show_followed(&combo, key);
    let weak_combo = combo.downgrade();
    skins::on_change(move || {
        let Some(combo) = weak_combo.upgrade() else {
            return false;
        };
        show_followed(&combo, key);
        true
    });
    let weak = window.downgrade();
    let (chosen, ignore) = (Rc::clone(&choices), Rc::clone(&filling));
    combo.connect_selected_notify(move |row| {
        if ignore.get() {
            return;
        }
        let id = chosen
            .borrow()
            .get(row.selected() as usize)
            .map(|(id, _)| id.clone());
        if let Some(id) = id {
            save(window_weak(&weak), key, id.as_str());
        }
    });
    group.add_row(&combo);
    let weak = window.downgrade();
    let weak_combo = combo.downgrade();
    skin_add::on_list_change(move || {
        let (Some(window), Some(combo)) = (weak.upgrade(), weak_combo.upgrade()) else {
            return false;
        };
        let current = window.config_snapshot().appearance.skin;
        let new = self::choices(&window, &current);
        filling.set(true);
        fill(&combo, &new, &current);
        choices.replace(new);
        filling.set(false);
        show_followed(&combo, key);
        true
    });

    let folder = adw::ActionRow::builder()
        .title(gettext("Your own skins"))
        .subtitle(gettext("Each skin is a folder in the skins folder."))
        .build();
    let add = gtk::Button::with_label(&gettext("Add skin…"));
    add.set_widget_name("skin-add");
    add.set_valign(gtk::Align::Center);
    let weak = window.downgrade();
    add.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            skin_add::add_skin(&window);
        }
    });
    folder.add_suffix(&add);
    let open = gtk::Button::with_label(&gettext("Open skins folder"));
    open.set_valign(gtk::Align::Center);
    let weak = window.downgrade();
    open.connect_clicked(move |button| {
        if let Some(window) = weak.upgrade() {
            open_folder(&window, button.upcast_ref());
        }
    });
    folder.add_suffix(&open);
    folder.set_activatable_widget(Some(&add));
    group.add_row(&folder);
    add_remove_row(window, group);

    let problems = adw::ActionRow::builder()
        .title(gettext("Problems in the skin"))
        // The messages quote the files of the skin.
        .use_markup(false)
        .subtitle_selectable(true)
        .build();
    let icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
    icon.set_accessible_role(gtk::AccessibleRole::Presentation);
    problems.add_prefix(&icon);
    show_problems(&problems);
    // Shown with the group (the search does not hide it) while there are problems.
    group.add(&problems);
    let weak = problems.downgrade();
    skins::on_change(move || {
        let Some(row) = weak.upgrade() else {
            return false;
        };
        show_problems(&row);
        true
    });
}

/// Lists `choices` in the "Skin" row, with `current` selected.
fn fill(combo: &adw::ComboRow, choices: &[(String, String)], current: &str) {
    let labels: Vec<&str> = choices.iter().map(|(_, name)| name.as_str()).collect();
    combo.set_model(Some(&gtk::StringList::new(&labels)));
    let selected = choices
        .iter()
        .position(|(id, _)| id == current)
        .and_then(|index| u32::try_from(index).ok())
        .unwrap_or(0);
    combo.set_selected(selected);
}

/// The row that removes one of your own skins, usable while there are any.
fn add_remove_row(window: &LcmdWindow, group: &SettingsGroup) {
    let row = adw::ActionRow::builder()
        .title(gettext("Remove one of your skins"))
        .build();
    let remove = gtk::Button::with_label(&gettext("Remove skin…"));
    remove.set_widget_name("skin-remove-button");
    remove.set_valign(gtk::Align::Center);
    let weak = window.downgrade();
    remove.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            skin_add::remove_skin(&window);
        }
    });
    row.add_suffix(&remove);
    row.set_activatable_widget(Some(&remove));
    group.add_row(&row);
    // Not hidden: the search shows the rows of its matches again.
    row.set_sensitive(!skin_add::custom(window).is_empty());
    let weak = window.downgrade();
    let weak_row = row.downgrade();
    skin_add::on_list_change(move || {
        let (Some(window), Some(row)) = (weak.upgrade(), weak_row.upgrade()) else {
            return false;
        };
        row.set_sensitive(!skin_add::custom(&window).is_empty());
        true
    });
}

/// The subtitle of the "Skin" row: what "Follow desktop" follows at the
/// moment, when it reads the desktop's look.
fn show_followed(row: &adw::ComboRow, key: &str) {
    // "Follow desktop" is the first choice.
    let chosen_desktop = row.selected() == 0;
    let text = match skins::followed().filter(|_| chosen_desktop) {
        Some(Desktop::Plasma) => {
            // Translators: "From the skin" is a value of other settings.
            gettext("Follows KDE Plasma. Settings below that say \"From the skin\" follow it.")
        }
        Some(Desktop::DankMaterialShell) => gettext(
            // Translators: "From the skin" is a value of other settings;
            // Dux and DankMaterialShell are the new and the old name of a program.
            "Follows Dux (DankMaterialShell). Settings below that say \"From the skin\" follow it.",
        ),
        Some(Desktop::Windows) => {
            // Translators: "From the skin" is a value of other settings.
            gettext("Follows Windows. Settings below that say \"From the skin\" follow it.")
        }
        None => description_text(key),
    };
    row.set_subtitle(&text);
}

fn show_problems(row: &adw::ActionRow) {
    let messages = skins::messages();
    row.set_subtitle(&messages.join("\n"));
    row.set_visible(!messages.is_empty());
}

/// Closes Preferences and shows the skins folder in a new tab of the active
/// panel, creating it first.
fn open_folder(window: &LcmdWindow, button: &gtk::Widget) {
    let folder = skins::folder(window);
    if let Err(error) = std::fs::create_dir_all(&folder) {
        // Translators: {error} is the reason, as reported by the system.
        window.show_setting_error(
            &gettext("Could not create the skins folder: {error}").fill(&[("error", &error)]),
        );
        return;
    }
    if let Some(dialog) = button
        .ancestor(adw::Dialog::static_type())
        .and_downcast::<adw::Dialog>()
    {
        dialog.close();
    } else {
        super::close_inline(window);
    }
    window.dispatch(Msg::OpenTabAt(Location::local(folder)));
}
