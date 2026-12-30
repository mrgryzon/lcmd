use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::shells::Shell;
use lcmd_core::{Setting, SettingKind};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::{
    SettingsGroup, bool_setting, choice_index, description_text, number_setting, save,
    text_setting, window_weak,
};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

/// Widget name of the switch that the width row below it depends on.
pub(super) const AUTO_PANELS_SWITCH: &str = "layout.auto_single_panel";

#[allow(clippy::too_many_lines)]
pub(super) fn add_setting(window: &LcmdWindow, group: &SettingsGroup, setting: &Setting) {
    let config = window.config_snapshot();
    match setting.kind {
        SettingKind::Toggle => {
            let active = match bool_setting(&config, setting.key) {
                Ok(value) => value,
                Err(error) => {
                    window.show_setting_error(&error);
                    return;
                }
            };
            let row = adw::SwitchRow::builder()
                .title(gettext(setting.label))
                .active(active)
                .build();
            row.set_subtitle(&description_text(setting.key));
            if setting.key == AUTO_PANELS_SWITCH {
                row.set_widget_name(AUTO_PANELS_SWITCH);
            }
            let weak = window.downgrade();
            let key = setting.key;
            row.connect_active_notify(move |row| {
                save(window_weak(&weak), key, row.is_active());
            });
            group.add_row(&row);
        }
        SettingKind::Text => {
            let text = match text_setting(&config, setting.key) {
                Ok(value) => value,
                Err(error) => {
                    window.show_setting_error(&error);
                    return;
                }
            };
            let row = adw::EntryRow::builder()
                .title(gettext(setting.label))
                .text(text)
                // Without the apply button the row never emits `apply`, and
                // an edited value was silently never saved.
                .show_apply_button(true)
                .build();
            let weak = window.downgrade();
            let key = setting.key;
            row.connect_apply(move |row| {
                if key == "general.date_format"
                    && !crate::appearance::date_format::is_valid(row.text().as_str())
                {
                    if let Some(window) = window_weak(&weak) {
                        window.show_setting_error(&gettext(
                            "Invalid date format. Use strftime codes such as %Y-%m-%d %H:%M.",
                        ));
                    }
                    return;
                }
                save(window_weak(&weak), key, row.text().as_str());
            });
            group.add_row(&row);
        }
        SettingKind::Color => {
            let text = match text_setting(&config, setting.key) {
                Ok(value) => value,
                Err(error) => {
                    window.show_setting_error(&error);
                    return;
                }
            };
            add_skin_color(window, group, setting, &text);
        }
        SettingKind::TextOrChoice => add_shell_picker(window, group, setting),
        SettingKind::Skin => super::skin_rows::add_skin_rows(window, group, setting),
        SettingKind::Choice(all_choices) => {
            let no_keyring = setting.key == "network.credential_storage"
                && !crate::network::credentials::keyring_possible();
            // Without a keyring (portable mode, Windows) the automatic choice is
            // not offered and a stored "automatic" is shown (and works) as
            // encrypted.
            let choices: Vec<(&'static str, &'static str)> = all_choices
                .iter()
                .copied()
                .filter(|(value, _)| !(no_keyring && *value == "automatic"))
                .collect();
            let selected = match choice_index(&config, setting.key, &choices) {
                Ok(value) => value,
                Err(_) if no_keyring => choices
                    .iter()
                    .position(|(value, _)| *value == "encrypted")
                    .and_then(|index| u32::try_from(index).ok())
                    .unwrap_or(0),
                Err(error) => {
                    window.show_setting_error(&error);
                    return;
                }
            };
            let subtitle = if no_keyring && lcmd_core::portable::is_active() {
                gettext(
                    "This portable copy does not use the system keyring: passwords are \
                     kept in the settings, encrypted, with the key file in the data \
                     folder. The encrypted file protects against casual reading, not \
                     against programs running as you. Changing this applies to \
                     passwords saved from now on.",
                )
            } else if no_keyring {
                gettext(
                    "There is no system keyring here: passwords are kept in the \
                     settings, encrypted, with the key file in the data folder. The \
                     encrypted file protects against casual reading, not against \
                     programs running as you. Changing this applies to passwords \
                     saved from now on.",
                )
            } else {
                description_text(setting.key)
            };
            let labels = choices
                .iter()
                .map(|(_, label)| gettext(label))
                .collect::<Vec<_>>();
            let model =
                gtk::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>());
            let row = adw::ComboRow::builder()
                .title(gettext(setting.label))
                .model(&model)
                .selected(selected)
                .subtitle(subtitle)
                .build();
            let weak = window.downgrade();
            let key = setting.key;
            row.connect_selected_notify(move |row| {
                if let Some((value, _)) = choices.get(row.selected() as usize) {
                    save(window_weak(&weak), key, *value);
                }
            });
            group.add_row(&row);
        }
        SettingKind::Language => {
            let choices = crate::i18n::language_choices();
            let selected = choices
                .iter()
                .position(|(code, _)| *code == config.interface.language)
                .and_then(|index| u32::try_from(index).ok())
                .unwrap_or(0);
            let labels = choices
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>();
            let model = gtk::StringList::new(&labels);
            let row = adw::ComboRow::builder()
                .title(gettext(setting.label))
                .model(&model)
                .selected(selected)
                .subtitle(description_text(setting.key))
                .build();
            let weak = window.downgrade();
            let key = setting.key;
            row.connect_selected_notify(move |row| {
                if let Some((code, _)) = choices.get(row.selected() as usize) {
                    save(window_weak(&weak), key, code.as_str());
                }
            });
            group.add_row(&row);
        }
        SettingKind::FileIconTheme | SettingKind::InterfaceIconTheme => {
            add_icon_theme_picker(window, group, setting);
        }
        SettingKind::Number { min, max } => {
            let number = match number_setting(&config, setting.key) {
                Ok(value) => value,
                Err(error) => {
                    window.show_setting_error(&error);
                    return;
                }
            };
            let row = adw::ActionRow::builder()
                .title(gettext(setting.label))
                .build();
            let min = i32::try_from(min).unwrap_or(i32::MAX);
            let max = i32::try_from(max).unwrap_or(i32::MAX);
            let spin = gtk::SpinButton::with_range(f64::from(min), f64::from(max), 1.0);
            spin.set_value(f64::from(
                i32::try_from(number).unwrap_or(i32::MAX).clamp(min, max),
            ));
            let weak = window.downgrade();
            let key = setting.key;
            let wide_integer = setting.key == "archives.max_preview_bytes";
            spin.connect_value_changed(move |spin| {
                let value = u64::from(spin.value_as_int().max(0).cast_unsigned());
                if wide_integer {
                    save(window_weak(&weak), key, value);
                } else {
                    save(
                        window_weak(&weak),
                        key,
                        u32::try_from(value).unwrap_or(u32::MAX),
                    );
                }
            });
            // The row's title is read with the row, not with the spin button.
            crate::a11y::label(&spin, &gettext(setting.label));
            row.add_suffix(&spin);
            row.set_activatable_widget(Some(&spin));
            row.set_subtitle(&description_text(setting.key));
            if setting.key == "layout.auto_single_panel_width" {
                // The width only applies while the switch above is on.
                let switch = group
                    .items
                    .borrow()
                    .iter()
                    .find(|item| item.widget_name() == AUTO_PANELS_SWITCH)
                    .cloned();
                if let Some(switch) = switch {
                    switch
                        .bind_property("active", &row, "sensitive")
                        .sync_create()
                        .build();
                }
            }
            group.add_row(&row);
        }
        SettingKind::Steps(steps) => {
            let current = match number_setting(&config, setting.key) {
                Ok(value) => value,
                Err(error) => {
                    window.show_setting_error(&error);
                    return;
                }
            };
            let selected = steps
                .iter()
                .position(|step| *step == current)
                .and_then(|index| u32::try_from(index).ok())
                .unwrap_or(0);
            let labels = steps
                .iter()
                .map(|step| {
                    // Translators: a size in pixels; {size} is a number.
                    gettext("{size} px").fill(&[("size", &step.to_string())])
                })
                .collect::<Vec<_>>();
            let model =
                gtk::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>());
            let row = adw::ComboRow::builder()
                .title(gettext(setting.label))
                .model(&model)
                .selected(selected)
                .subtitle(description_text(setting.key))
                .build();
            let weak = window.downgrade();
            let key = setting.key;
            row.connect_selected_notify(move |row| {
                if let Some(step) = steps.get(row.selected() as usize) {
                    save(
                        window_weak(&weak),
                        key,
                        u32::try_from(*step).unwrap_or(u32::MAX),
                    );
                }
            });
            group.add_row(&row);
        }
        SettingKind::Custom => {}
    }
}

/// A colour that may also come from the skin: a drop-down of "From the skin"
/// and "Custom", and the colour entry shown for the latter.
fn add_skin_color(window: &LcmdWindow, group: &SettingsGroup, setting: &Setting, value: &str) {
    let custom = value != lcmd_core::FROM_SKIN;
    let labels = [gettext("From the skin"), gettext("Custom")];
    let model = gtk::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>());
    let combo = adw::ComboRow::builder()
        .title(gettext(setting.label))
        .model(&model)
        .selected(u32::from(custom))
        .subtitle(description_text(setting.key))
        .build();
    // What "Custom" starts from: the mark colour now in force, else blue.
    let start = if custom {
        value.to_owned()
    } else {
        let effective = crate::appearance::skins::effective(&window.config_snapshot().appearance);
        Some(effective.mark_color)
            .filter(|color| !color.is_empty())
            .unwrap_or_else(|| "#3584e4".to_owned())
    };
    let key = setting.key;
    let weak = window.downgrade();
    let entry = crate::settings::color_setting::color_row(
        window,
        &gettext("Custom mark color"),
        "",
        &start,
        move |value| save(window_weak(&weak), key, value),
    );
    entry.set_visible(custom);
    let weak = window.downgrade();
    combo.connect_selected_notify({
        let entry = entry.clone();
        move |combo| {
            let custom = combo.selected() == 1;
            entry.set_visible(custom);
            let value = if custom {
                entry.text().trim().to_owned()
            } else {
                lcmd_core::FROM_SKIN.to_owned()
            };
            save(window_weak(&weak), key, value);
        }
    });
    group.add_row(&combo);
    // Shown with the group (the search does not hide it) while "Custom" is chosen.
    group.add(&entry);
}

/// "From the skin", "Follow system" and the installed icon themes (a configured theme that is
/// not installed any more stays listed, so the row shows what is saved).
pub(super) fn add_icon_theme_picker(window: &LcmdWindow, group: &SettingsGroup, setting: &Setting) {
    let config = window.config_snapshot();
    let (usage, current) = if setting.kind == SettingKind::FileIconTheme {
        (
            lcmd_core::icon_themes::ThemeUse::Files,
            config.appearance.file_icon_theme.clone(),
        )
    } else {
        (
            lcmd_core::icon_themes::ThemeUse::Interface,
            config.appearance.interface_icon_theme.clone(),
        )
    };
    let mut choices = vec![
        (lcmd_core::FROM_SKIN.to_owned(), gettext("From the skin")),
        (String::new(), gettext("Follow system")),
    ];
    choices.extend(
        crate::appearance::theming::installed_themes(usage)
            .into_iter()
            .map(|theme| (theme.id, theme.name)),
    );
    if !current.is_empty() && !choices.iter().any(|(id, _)| *id == current) {
        choices.push((
            current.clone(),
            // Translators: an icon theme chosen in Preferences that is not
            // installed any more; {name} is the theme's name.
            gettext("{name} (not installed)").fill(&[("name", &current)]),
        ));
    }
    let selected = choices
        .iter()
        .position(|(id, _)| *id == current)
        .and_then(|index| u32::try_from(index).ok())
        .unwrap_or(0);
    let labels = choices
        .iter()
        .map(|(_, name)| name.as_str())
        .collect::<Vec<_>>();
    let row = adw::ComboRow::builder()
        .title(gettext(setting.label))
        .model(&gtk::StringList::new(&labels))
        .selected(selected)
        .subtitle(description_text(setting.key))
        .build();
    let weak = window.downgrade();
    let key = setting.key;
    row.connect_selected_notify(move |row| {
        if let Some((id, _)) = choices.get(row.selected() as usize) {
            save(window_weak(&weak), key, id.as_str());
        }
    });
    group.add_row(&row);
}

/// The default shell's name for the first row of the shell picker.
pub(super) fn default_shell_name() -> String {
    #[cfg(embedded_terminal)]
    {
        lcmd_app::terminal::default_shell_name()
    }
    #[cfg(not(embedded_terminal))]
    {
        String::new()
    }
}

/// What the shell picker offers: the labels in order (default, the installed
/// shells, "Other…") and the index selected for the configured `value`. An
/// empty value is the default; a value that is not an installed shell is
/// "Other…" (the last index).
pub(super) fn shell_picker_rows(
    value: &str,
    shells: &[Shell],
    default_name: &str,
) -> (Vec<String>, u32) {
    let default = if default_name.is_empty() {
        gettext("Default")
    } else {
        // Translators: {shell} is the name of the shell used when none is chosen, e.g. bash.
        gettext("Default ({shell})").fill(&[("shell", &default_name)])
    };
    let mut labels = vec![default];
    labels.extend(shells.iter().map(|shell| shell.label.clone()));
    labels.push(gettext("Other…"));
    let selected = if value.is_empty() {
        0
    } else {
        shells
            .iter()
            .position(|shell| shell.command == value)
            .map_or(labels.len() - 1, |index| index + 1)
    };
    (labels, u32::try_from(selected).unwrap_or(0))
}

/// The "Shell" row: a drop-down of the default, the installed shells and
/// "Other…", which reveals an entry for any other command.
pub(super) fn add_shell_picker(window: &LcmdWindow, group: &SettingsGroup, setting: &Setting) {
    let config = window.config_snapshot();
    let value = match text_setting(&config, setting.key) {
        Ok(value) => value,
        Err(error) => {
            window.show_setting_error(&error);
            return;
        }
    };
    let mut shells = lcmd_core::shells::installed_shells();
    // A distribution that is gone keeps its row, so that the choice stays
    // readable.
    if let Some(name) = lcmd_core::wsl::distribution_in(&value)
        && !shells.iter().any(|shell| shell.command == value)
    {
        shells.push(Shell {
            command: value.clone(),
            // Translators: {name} is a Linux distribution of WSL.
            label: gettext("{name} (WSL, not installed)").fill(&[("name", &name)]),
        });
    }
    let shells = Rc::new(shells);
    let (labels, selected) = shell_picker_rows(&value, &shells, &default_shell_name());
    let other = u32::try_from(labels.len() - 1).unwrap_or(0);
    let model = gtk::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>());
    let combo = adw::ComboRow::builder()
        .title(gettext(setting.label))
        .model(&model)
        .selected(selected)
        .subtitle(description_text(setting.key))
        .build();
    let entry = adw::EntryRow::builder()
        .title(gettext("Shell command"))
        .text(if selected == other {
            value.as_str()
        } else {
            ""
        })
        .visible(selected == other)
        // Without the apply button the row never emits `apply`, and the
        // command typed here was silently never saved.
        .show_apply_button(true)
        .build();
    let key = setting.key;
    let weak = window.downgrade();
    combo.connect_selected_notify({
        let entry = entry.clone();
        move |combo| {
            let index = combo.selected();
            entry.set_visible(index == other);
            if index == other {
                entry.grab_focus();
                return;
            }
            let value = match index.checked_sub(1) {
                None => "",
                Some(shell) => shells
                    .get(shell as usize)
                    .map_or("", |shell| shell.command.as_str()),
            };
            save(window_weak(&weak), key, value);
        }
    });
    let weak = window.downgrade();
    entry.connect_apply(move |entry| {
        save(window_weak(&weak), key, entry.text().trim());
    });
    group.add_row(&combo);
    // Shown with the group (the search does not hide it) while "Other…" is chosen.
    group.add(&entry);
}
