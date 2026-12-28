use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::removal::{self, Removed};
use lcmd_core::{Config, InputContext, Keymap, SettingsSchema};
use libadwaita as adw;
use libadwaita::glib;
use libadwaita::prelude::*;

use super::{
    CaptureMode, CaptureSlot, Preferences, Section, SettingsGroup, View, add_setting, present_page,
    window_weak,
};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;
use crate::window::removal::on_undone;

/// Adds the Keyboard section's groups: commands grouped by
/// [`lcmd_app::command_surfaces::CATEGORIES`], in registry order, then the
/// categories of commands added at run time. The groups are rebuilt when
/// those commands change while Preferences is open.
pub(super) fn add_keyboard_groups(window: &LcmdWindow, section: &Section, capture: &CaptureSlot) {
    let created = Rc::new(RefCell::new(Vec::new()));
    let handle = SectionHandle {
        root: &section.root,
        groups: &section.groups,
    };
    fill_keyboard_groups(window, &handle, capture, &created);
    let window = window.downgrade();
    let root = section.root.downgrade();
    let groups = Rc::downgrade(&section.groups);
    let capture = capture.clone();
    lcmd_app::dynamic_commands::connect_changed(move || {
        let (Some(window), Some(root), Some(groups)) =
            (window.upgrade(), root.upgrade(), groups.upgrade())
        else {
            return glib::ControlFlow::Break;
        };
        // What is below the section on the page must stay where it is: the
        // plugins page turns plugins with commands on from there.
        let above = ScrolledPast::new(&root);
        // The groups are removed and made again, at the end of the section
        // where they were.
        for group in created.take().iter().filter_map(glib::WeakRef::upgrade) {
            root.remove(&group);
            groups.borrow_mut().retain(|known| known.widget != group);
        }
        let section = SectionHandle {
            root: &root,
            groups: &groups,
        };
        fill_keyboard_groups(&window, &section, &capture, &created);
        if let Some(above) = above {
            above.keep();
        }
        glib::ControlFlow::Continue
    });
}

/// A section that ends inside or above the visible part of its scrolled list
/// and starts above it, so a change of its height moves what follows it.
struct ScrolledPast {
    adjustment: gtk::Adjustment,
    value: f64,
    length: f64,
}

impl ScrolledPast {
    fn new(section: &gtk::Box) -> Option<Self> {
        let scrolled = section
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()?;
        let adjustment = scrolled.vadjustment();
        let top = section.compute_point(&scrolled, &gtk::graphene::Point::new(0.0, 0.0))?;
        let bottom = f64::from(top.y()) + f64::from(section.height());
        (top.y() < 0.0 && bottom <= adjustment.page_size()).then(|| Self {
            value: adjustment.value(),
            length: adjustment.upper(),
            adjustment,
        })
    }

    /// Scrolls by as much as the list has grown, once it is laid out again.
    fn keep(self) {
        let handler = Rc::new(Cell::new(None::<glib::SignalHandlerId>));
        let stop = {
            let handler = Rc::clone(&handler);
            move |adjustment: &gtk::Adjustment| {
                if let Some(handler) = handler.take() {
                    adjustment.disconnect(handler);
                }
            }
        };
        let (value, length) = (self.value, self.length);
        let laid_out = stop.clone();
        handler.set(Some(self.adjustment.connect_changed(move |adjustment| {
            let grown = adjustment.upper() - length;
            if grown.abs() >= 1.0 {
                laid_out(adjustment);
                adjustment.set_value(value + grown);
            }
        })));
        // The rows may be as high as before: do not wait for a later change.
        let adjustment = self.adjustment;
        glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
            stop(&adjustment);
        });
    }
}

/// The parts of a [`Section`] that adding groups needs.
struct SectionHandle<'a> {
    root: &'a gtk::Box,
    groups: &'a Rc<RefCell<Vec<SettingsGroup>>>,
}

fn fill_keyboard_groups(
    window: &LcmdWindow,
    section: &SectionHandle<'_>,
    capture: &CaptureSlot,
    created: &RefCell<Vec<glib::WeakRef<adw::PreferencesGroup>>>,
) {
    let registry = lcmd_app::command_surfaces::registry();
    let mut headings: Vec<String> = lcmd_app::command_surfaces::CATEGORIES
        .iter()
        .map(|category| gettext(category))
        .collect();
    for command in registry.iter() {
        if !headings.contains(&command.category) {
            headings.push(command.category.clone());
        }
    }
    for heading in headings {
        let mut commands = registry
            .iter()
            .filter(|command| command.category == heading)
            .peekable();
        if commands.peek().is_none() {
            continue;
        }
        let group = SettingsGroup::new(Some(&heading));
        section.root.append(&group.widget);
        section.groups.borrow_mut().push(group.clone());
        for command in commands {
            group.add_row(&keyboard_row(window, command, capture));
        }
        created.borrow_mut().push(group.widget.downgrade());
    }
}

/// Human-readable form of an accelerator ("Ctrl+C"); the raw text when GTK
/// cannot parse it.
pub(super) fn accelerator_label(accelerator: &str) -> String {
    gtk::accelerator_parse(accelerator).map_or_else(
        || accelerator.to_owned(),
        |(key, modifiers)| gtk::accelerator_get_label(key, modifiers).to_string(),
    )
}

/// Whether the command acts in the panels: the tools shown over them have
/// keys of their own.
fn acts_in_panels(command_id: &str) -> bool {
    !["sync.", "rename.", "viewer.", "search."]
        .iter()
        .any(|prefix| command_id.starts_with(prefix))
}

/// Whether `accelerator` is a key that, typed in a panel, would look for a file
/// by name: a letter, a digit, `.`, `_` or `-` with no modifier but Shift.
pub(super) fn is_typing_key(accelerator: &str) -> bool {
    gtk::accelerator_parse(accelerator).is_some_and(|(key, modifiers)| {
        (modifiers - gtk::gdk::ModifierType::SHIFT_MASK).is_empty()
            && key != gtk::gdk::Key::KP_Subtract
            && key
                .to_unicode()
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-'))
    })
}

#[allow(clippy::too_many_lines)]
pub(super) fn keyboard_row(
    window: &LcmdWindow,
    command: &lcmd_core::CommandSpec,
    capture: &CaptureSlot,
) -> adw::ActionRow {
    // A user command's title is text, not markup.
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title(&command.title)
        .build();
    let flat_button = |label: Option<&str>, icon: Option<&str>, tooltip: &str| {
        let button = match (label, icon) {
            (Some(label), _) => gtk::Button::with_label(label),
            (None, Some(icon)) => gtk::Button::from_icon_name(icon),
            (None, None) => gtk::Button::new(),
        };
        button.add_css_class("flat");
        button.set_valign(gtk::Align::Center);
        button.set_tooltip_text(Some(tooltip));
        button
    };
    let change = flat_button(
        Some(&gettext("Unassigned")),
        None,
        &gettext("Change shortcut"),
    );
    let add = flat_button(
        None,
        Some("list-add-symbolic"),
        &gettext("Add another shortcut"),
    );
    let remove = flat_button(
        None,
        Some("edit-clear-symbolic"),
        &gettext("Remove shortcuts"),
    );
    let reset = flat_button(
        None,
        Some("view-refresh-symbolic"),
        &gettext("Reset to default"),
    );
    for button in [&change, &add, &remove, &reset] {
        row.add_suffix(button);
    }
    row.set_activatable_widget(Some(&change));

    let refresh: Rc<dyn Fn()> = {
        let weak = window.downgrade();
        let id = command.id.clone();
        let defaults = command.default_accels.clone();
        // Weak: the buttons that call this are in the row.
        let row = row.downgrade();
        let buttons = [&change, &remove, &reset].map(gtk::Button::downgrade);
        Rc::new(move || {
            let (Some(window), Some(row)) = (window_weak(&weak), row.upgrade()) else {
                return;
            };
            let [Some(change), Some(remove), Some(reset)] =
                buttons.each_ref().map(glib::WeakRef::upgrade)
            else {
                return;
            };
            let config = window.config_snapshot();
            let configured = config.keymap.bindings.get(&id);
            let effective =
                &lcmd_app::command_surfaces::bindings_of(&id, &defaults, &config.keymap.bindings);
            change.set_label(
                &effective
                    .first()
                    .map_or_else(|| gettext("Unassigned"), |key| accelerator_label(key)),
            );
            let others: Vec<_> = effective
                .iter()
                .skip(1)
                .map(|key| accelerator_label(key))
                .collect();
            let mut lines = crate::plugins::commands::hint(&id);
            if !others.is_empty() {
                lines.push(
                    // Translators: {shortcuts} is a comma-separated list of extra keyboard shortcuts.
                    gettext("Also: {shortcuts}").fill(&[("shortcuts", &others.join(", "))]),
                );
            }
            let typed: Vec<_> = effective
                .iter()
                .filter(|key| acts_in_panels(&id) && is_typing_key(key))
                .map(|key| accelerator_label(key))
                .collect();
            if typed.is_empty() {
                row.remove_css_class("warning");
            } else {
                row.add_css_class("warning");
                lines.push(
                    // Translators: a warning below a command whose shortcut is a
                    // plain letter or digit; {shortcuts} is that key or keys.
                    gettext(
                        "Typing {shortcuts} in a panel now runs this command instead of looking \
                         for a file by name. Text fields, such as the command line, still take it.",
                    )
                    .fill(&[("shortcuts", &typed.join(", "))]),
                );
            }
            row.set_subtitle(&lines.join("\n"));
            remove.set_sensitive(!effective.is_empty());
            reset.set_sensitive(configured.is_some());
        })
    };
    refresh();

    for (button, mode) in [(&change, CaptureMode::Replace), (&add, CaptureMode::Add)] {
        let weak = window.downgrade();
        let (id, title) = (command.id.clone(), command.title.clone());
        let (capture, refresh) = (capture.clone(), refresh.clone());
        button.connect_clicked(move |button| {
            if let Some(window) = window_weak(&weak) {
                open_capture(
                    &window,
                    button.upcast_ref(),
                    (&id, &title),
                    mode,
                    &capture,
                    &refresh,
                );
            }
        });
    }
    connect_remove(window, command, &remove, &change, &refresh);
    let weak = window.downgrade();
    let id = command.id.clone();
    let refresh_after_reset = refresh.clone();
    reset.connect_clicked(move |_| {
        if let Some(window) = window_weak(&weak) {
            let mut updated = window.config_snapshot().keymap.bindings;
            updated.remove(&id);
            if let Err(error) = window.save_config_setting("keymap.bindings", &updated) {
                window.show_setting_error(&error);
            }
            refresh_after_reset();
        }
    });
    row
}

/// "Remove shortcuts" of a command's row.
fn connect_remove(
    window: &LcmdWindow,
    command: &lcmd_core::CommandSpec,
    remove: &gtk::Button,
    change: &gtk::Button,
    refresh: &Rc<dyn Fn()>,
) {
    let weak = window.downgrade();
    let (id, defaults) = (command.id.clone(), command.default_accels.clone());
    let (change, refresh) = (change.downgrade(), refresh.clone());
    remove.connect_clicked(move |remove| {
        let Some(window) = window_weak(&weak) else {
            return;
        };
        let keys = lcmd_app::command_surfaces::bindings_of(
            &id,
            &defaults,
            &window.config_snapshot().keymap.bindings,
        );
        let removed =
            window.remove_entry(None, |config| removal::remove_shortcuts(config, &id, &keys));
        if removed.is_none() {
            return;
        }
        refresh();
        // The button is insensitive now.
        if let Some(change) = change.upgrade() {
            change.grab_focus();
        }
        // Only rows that offer something back follow it.
        let (weak, remove, refresh, id) = (
            weak.clone(),
            remove.downgrade(),
            refresh.clone(),
            id.clone(),
        );
        on_undone(move |undone_in, removal, _| {
            let Some(remove) = remove.upgrade() else {
                return false;
            };
            if !matches!(&removal.item, Removed::Shortcuts { command, .. } if *command == id) {
                return true;
            }
            refresh();
            if weak.upgrade().as_ref() == Some(undone_in) {
                remove.grab_focus();
            }
            false
        });
    });
}

pub(super) fn is_modifier_key(key: gtk::gdk::Key) -> bool {
    use gtk::gdk::Key;
    [
        Key::Shift_L,
        Key::Shift_R,
        Key::Control_L,
        Key::Control_R,
        Key::Alt_L,
        Key::Alt_R,
        Key::Meta_L,
        Key::Meta_R,
        Key::Hyper_L,
        Key::Hyper_R,
        Key::Super_L,
        Key::Super_R,
        Key::ISO_Level3_Shift,
        Key::Caps_Lock,
        Key::Num_Lock,
    ]
    .contains(&key)
}

/// The modifiers of a captured key press that count for a binding. The
/// Windows key is reported as Super, often together with Meta (and Hyper on
/// some layouts); they collapse into a single Super so the stored accelerator
/// is `<Super>e`, never a `<Super><Meta>e` that cannot match. Where Meta
/// shares the Alt modifier (the usual X11 map: `Alt_L` and `Meta_L` on Mod1), a
/// Meta next to Alt is just Alt and is dropped instead of becoming Super.
pub(super) fn captured_modifiers(state: gtk::gdk::ModifierType) -> gtk::gdk::ModifierType {
    use gtk::gdk::ModifierType as M;
    let extra = M::META_MASK | M::HYPER_MASK;
    let mut modifiers =
        state & (M::CONTROL_MASK | M::SHIFT_MASK | M::ALT_MASK | M::SUPER_MASK | extra);
    if modifiers.contains(M::ALT_MASK) && !modifiers.contains(M::SUPER_MASK) {
        modifiers.remove(M::META_MASK);
    }
    if modifiers.intersects(M::SUPER_MASK | extra) {
        modifiers.remove(extra);
        modifiers.insert(M::SUPER_MASK);
    }
    modifiers
}

/// Opens the capture dialog: the next full key combination is applied to the
/// command. A conflict is reported in the dialog, which stays open so
/// another key can be tried; Escape cancels.
pub(super) fn open_capture(
    window: &LcmdWindow,
    parent: &gtk::Widget,
    (command_id, title): (&str, &str),
    mode: CaptureMode,
    slot: &CaptureSlot,
    refresh: &Rc<dyn Fn()>,
) {
    let heading = match mode {
        // Translators: {command} is the name of a command.
        CaptureMode::Replace => gettext("Shortcut for {command}").fill(&[("command", &title)]),
        // Translators: {command} is the name of a command.
        CaptureMode::Add => {
            gettext("Additional shortcut for {command}").fill(&[("command", &title)])
        }
    };
    let dialog = crate::dialogs::question_dialog::QuestionDialog::new(
        Some(&heading),
        Some(&gettext(
            "Press the key combination to use, or Escape to cancel.",
        )),
    );
    dialog.set_widget_name(crate::window::quit::CAPTURE_DIALOG);
    dialog.add_response("cancel", &gettext("Cancel"));
    dialog.set_close_response("cancel");
    let controller = gtk::EventControllerKey::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak_window = window.downgrade();
    let weak_dialog = dialog.downgrade();
    let command_id = command_id.to_owned();
    let refresh = refresh.clone();
    controller.connect_key_pressed(move |_, key, _, modifiers| {
        if is_modifier_key(key) {
            return glib::Propagation::Proceed;
        }
        let (Some(window), Some(dialog)) = (window_weak(&weak_window), weak_dialog.upgrade())
        else {
            return glib::Propagation::Proceed;
        };
        let modifiers = captured_modifiers(modifiers);
        if key == gtk::gdk::Key::Escape && modifiers.is_empty() {
            dialog.close();
            return glib::Propagation::Stop;
        }
        let accelerator = gtk::accelerator_name(key.to_lower(), modifiers);
        match set_shortcut(&window, &command_id, &accelerator, mode) {
            Ok(_) => {
                refresh();
                dialog.close();
            }
            Err(owner) => dialog.set_body(
                // Translators: {shortcut} is a key combination such as "Ctrl+C"; {command}
                // is the name of the command that already uses it.
                &gettext(
                    "{shortcut} is already used by {command}. Press another shortcut, or Escape to cancel.",
                )
                .fill(&[
                    ("shortcut", &accelerator_label(&accelerator)),
                    ("command", &owner),
                ]),
            ),
        }
        glib::Propagation::Stop
    });
    dialog.add_controller(controller.clone());
    *slot.borrow_mut() = Some((dialog.clone(), controller));
    dialog.present(Some(parent));
}

pub fn smoke(window: &LcmdWindow) -> Result<(), String> {
    let original_bindings = window.config_snapshot().keymap.bindings;
    let setting = SettingsSchema::pages()
        .iter()
        .flat_map(|page| page.settings)
        .find(|setting| setting.key == "appearance.show_button_bar")
        .ok_or("Button-bar visibility is missing from settings schema")?;
    let group = SettingsGroup::new(None);
    add_setting(window, &group, setting);
    let row = find_switch_row(&group.widget.clone().upcast())
        .ok_or("Button-bar visibility is not a switch row")?;
    let original_visibility = window.button_bar_visible();
    row.set_active(!original_visibility);
    if window.button_bar_visible() == original_visibility {
        return Err("Settings switch did not immediately change the button bar".into());
    }
    row.set_active(original_visibility);
    if window.button_bar_visible() != original_visibility {
        return Err("Settings switch did not restore the button bar".into());
    }

    let preferences = present_page(window, Some("keyboard"));
    let result = search_smoke(&preferences).and_then(|()| keyboard_smoke(window, &preferences));
    preferences.close();
    window.save_config_setting("keymap.bindings", &original_bindings)?;
    result
}

/// Checks the sidebar, the continuous list and the search filter.
pub(super) fn search_smoke(preferences: &Preferences) -> Result<(), String> {
    let view = &preferences.view;
    if view.sidebar.selected_row().map(|row| row.index()) != Some(5) {
        return Err("Sidebar does not highlight the Keyboard section it opened on".into());
    }
    let shown = |view: &View| {
        view.sections
            .iter()
            .filter(|section| section.root.is_visible())
            .map(|section| section.id)
            .collect::<Vec<_>>()
    };
    view.search.set_text("verify");
    view.apply_filter("verify");
    if shown(view) != ["file-operations"] {
        return Err(format!("Search 'verify' shows {:?}", shown(view)));
    }
    view.search.set_text("zzzz-no-such-setting");
    view.apply_filter("zzzz-no-such-setting");
    if !shown(view).is_empty() || !view.status.is_visible() || view.scrolled.is_visible() {
        return Err("No-results status is not shown".into());
    }
    view.search.set_text("");
    view.apply_filter("");
    if shown(view).len() != view.sections.len() || !view.scrolled.is_visible() {
        return Err("Clearing the search did not restore every section".into());
    }
    Ok(())
}

/// Drives the Keyboard section: capture, conflicts, add, remove and reset.
pub(super) fn keyboard_smoke(window: &LcmdWindow, preferences: &Preferences) -> Result<(), String> {
    let root: gtk::Widget = preferences.root.clone();
    let press = |key: gtk::gdk::Key| -> Result<(), String> {
        let controller = preferences
            .capture
            .borrow()
            .as_ref()
            .map(|(_, controller)| controller.clone())
            .ok_or("Shortcut capture dialog did not open")?;
        controller.emit_by_name::<bool>(
            "key-pressed",
            &[&key, &0_u32, &gtk::gdk::ModifierType::empty()],
        );
        Ok(())
    };
    let bound = || {
        window
            .config_snapshot()
            .keymap
            .bindings
            .get("file.copy")
            .cloned()
    };
    let copy_button = find_button(&root, "F5").ok_or("Copy shortcut button is missing")?;
    // F12 is free in the default keymap; F9 is the main menu key.
    copy_button.emit_clicked();
    // Quit leaves its keys to the recording dialog.
    if !crate::window::quit::recording_shortcut(window) {
        return Err("The capture dialog is not known as recording a shortcut".into());
    }
    press(gtk::gdk::Key::F12)?;
    if copy_button.label().as_deref() != Some("F12") || bound() != Some(vec!["F12".to_owned()]) {
        return Err("Captured F12 shortcut was not applied and persisted".into());
    }
    // Keys used by another command are refused and name that command; the
    // saved binding stays unchanged and the dialog stays open.
    for (key, owner) in [(gtk::gdk::Key::F6, "Move"), (gtk::gdk::Key::F9, "Menu")] {
        copy_button.emit_clicked();
        press(key)?;
        let body = preferences
            .capture
            .borrow()
            .as_ref()
            .map(|(dialog, _)| dialog.body())
            .unwrap_or_default();
        if !body.contains("already used by") || !body.contains(owner) {
            return Err(format!("Conflict with {owner} was not reported: {body:?}"));
        }
        if bound() != Some(vec!["F12".to_owned()]) {
            return Err("A refused shortcut changed the saved binding".into());
        }
        press(gtk::gdk::Key::Escape)?;
    }
    Ok(())
}

pub(super) fn find_button(root: &gtk::Widget, label: &str) -> Option<gtk::Button> {
    if let Ok(button) = root.clone().downcast::<gtk::Button>()
        && button.label().as_deref() == Some(label)
    {
        return Some(button);
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Some(button) = find_button(&widget, label) {
            return Some(button);
        }
    }
    None
}

pub(super) fn find_switch_row(root: &gtk::Widget) -> Option<adw::SwitchRow> {
    if let Ok(row) = root.clone().downcast::<adw::SwitchRow>() {
        return Some(row);
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Some(row) = find_switch_row(&widget) {
            return Some(row);
        }
    }
    None
}

/// Bindings the keyboard editor shows and checks conflicts against: the
/// effective keymap of registered commands (as installed in the window, shown
/// in menus and on the Shortcuts screen), plus the fixed keys of preset
/// commands outside the registry (Tab, Space, Insert, …) so they cannot be
/// taken by accident.
pub(super) fn configured_accelerators(config: &Config) -> BTreeMap<String, Vec<String>> {
    let registry = lcmd_app::command_surfaces::registry();
    let mut result = BTreeMap::<String, Vec<String>>::new();
    for binding in Keymap::total_commander().bindings() {
        if registry.get(&binding.command).is_none() {
            result
                .entry(binding.command.clone())
                .or_default()
                .push(binding.accelerator.to_string());
        }
    }
    for (command, accelerators) in &config.keymap.bindings {
        // A removed user or plugin command keeps its keys in the file but
        // does not hold them.
        if lcmd_core::is_dynamic_id(command) && registry.get(command).is_none() {
            continue;
        }
        result.insert(command.clone(), accelerators.clone());
    }
    result.extend(lcmd_app::command_surfaces::effective_accels(
        &config.keymap.bindings,
    ));
    result
}

/// Binds `accelerator` to `command_id` (replacing or extending its
/// bindings), refusing keys used by another command. `Err` carries the name
/// of the conflicting command. The change is saved and applied live.
pub(super) fn set_shortcut(
    window: &LcmdWindow,
    command_id: &str,
    accelerator: &str,
    mode: CaptureMode,
) -> Result<String, String> {
    let config = window.config_snapshot();
    let all = configured_accelerators(&config);
    let existing = match mode {
        CaptureMode::Replace => Vec::new(),
        CaptureMode::Add => all.get(command_id).cloned().unwrap_or_default(),
    };
    // Keys are only taken within the command's own group (a tool's keys and
    // the panels' are never active together).
    let scope = lcmd_app::command_surfaces::shortcut_scope;
    let mut candidate = Keymap::default();
    for (id, keys) in &all {
        if id != command_id && scope(id) == scope(command_id) {
            for key in keys {
                candidate
                    .bind(InputContext::Panel, key, id.clone())
                    .map_err(|error| format!("{error:?}"))?;
            }
        }
    }
    for key in &existing {
        candidate
            .bind(InputContext::Panel, key, command_id)
            .map_err(|error| format!("{error:?}"))?;
    }
    let registry = lcmd_app::command_surfaces::registry();
    let canonical = match candidate.bind(InputContext::Panel, accelerator, command_id) {
        Ok(()) => candidate
            .bindings()
            .iter()
            .rfind(|binding| binding.command == command_id)
            .map(|binding| binding.accelerator.to_string())
            .ok_or_else(|| gettext("Shortcut could not be parsed"))?,
        // Already one of this command's own bindings: nothing to change.
        Err(lcmd_core::KeymapError::Conflict {
            existing_command, ..
        }) if existing_command == command_id => return Ok(accelerator.to_owned()),
        Err(lcmd_core::KeymapError::Conflict {
            existing_command, ..
        }) => {
            return Err(registry
                .get(&existing_command)
                .map_or(existing_command, |command| command.title.clone()));
        }
        Err(other) => return Err(format!("{other:?}")),
    };
    let mut keys = existing;
    keys.push(canonical.clone());
    let mut updated = config.keymap.bindings;
    updated.insert(command_id.to_owned(), keys);
    window
        .save_config_setting("keymap.bindings", &updated)
        .inspect_err(|error| window.show_setting_error(error))?;
    Ok(canonical)
}
