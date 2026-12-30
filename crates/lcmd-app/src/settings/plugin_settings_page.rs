//! The settings of one plugin, and the removal of what is saved for plugins:
//! dialogs over Preferences. A change counts at once. Nothing here starts a
//! plugin, and a plugin that is off or not installed is served the same.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::network::{CredentialStorage, Secret};
use lcmd_core::plugins::protocol::form::{Field, FieldKind, SettingProblem, Values, default_value};
use lcmd_core::plugins::{FoundPlugin, clean_text};
use lcmd_core::{Config, PluginSettingError, SavedForPlugin};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill as _, gettext};
use crate::network::credentials;
use crate::plugins::form::{FieldForm, FormContent, Look, problem_text};
use crate::window::LcmdWindow;

/// How long typing pauses before a text or number is saved.
const PAUSE: Duration = Duration::from_millis(800);

/// The line under a password field: whether one is saved.
struct Password {
    key: String,
    state: gtk::Label,
    remove: gtk::Button,
}

struct Page {
    window: glib::WeakRef<LcmdWindow>,
    plugin: String,
    name: String,
    fields: Vec<Field>,
    labels: Vec<String>,
    form: FieldForm,
    /// The texts and numbers typed but not yet saved.
    pending: RefCell<BTreeMap<String, glib::SourceId>>,
    passwords: Vec<Password>,
    /// The passwords being saved.
    saving: RefCell<BTreeSet<String>>,
    toasts: adw::ToastOverlay,
}

/// The saved values that fit their fields; the default shows for the others,
/// which stay in the file until their field is changed.
fn shown_values(config: &Config, plugin: &str, fields: &[Field]) -> Values {
    let mut values = config.plugin_values(plugin, fields);
    values.retain(|key, value| {
        fields
            .iter()
            .any(|field| field.key == *key && field.accepts(value))
    });
    values
}

/// Saves the sections of the settings of plugins that differ in `config`.
fn save(window: &LcmdWindow, config: &Config) {
    let current = window.config_snapshot();
    let mut result = Ok(());
    if current.plugin_settings != config.plugin_settings {
        result = window.save_config_setting("plugin_settings", &config.plugin_settings);
    }
    if result.is_ok() && current.plugin_settings_here != config.plugin_settings_here {
        result = window.save_config_setting("plugin_settings_here", &config.plugin_settings_here);
    }
    if let Err(message) = result {
        window.show_setting_error(&message);
    }
}

/// A dialog with a header and scrolling content.
fn dialog_of(title: &str, subtitle: &str, content: &impl IsA<gtk::Widget>) -> adw::Dialog {
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(title, subtitle)));
    content.set_margin_top(12);
    content.set_margin_bottom(18);
    content.set_margin_start(12);
    content.set_margin_end(12);
    let clamp = adw::Clamp::builder()
        .maximum_size(600)
        .child(content)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&clamp)
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&scrolled));
    adw::Dialog::builder()
        .title(title)
        .content_width(560)
        .child(&view)
        .build()
}

/// Opens the settings page of `plugin` over the widget `over`.
pub(super) fn open(window: &LcmdWindow, plugin: &FoundPlugin, over: &impl IsA<gtk::Widget>) {
    let Ok(manifest) = &plugin.manifest else {
        return;
    };
    let language = crate::plugins::language();
    let name = clean_text(&plugin.name(&language));
    let fields = manifest.settings.fields.clone();
    let labels = fields
        .iter()
        .map(|field| clean_text(field.label_in(&language)))
        .collect();
    let config = window.config_snapshot();
    let form = FieldForm::new(&FormContent {
        look: Look::Labelled,
        plugin: &name,
        language: &language,
        fields: &fields,
        groups: &manifest.settings.groups,
        values: &shown_values(&config, &plugin.id, &fields),
        errors: &BTreeMap::new(),
    });

    let passwords = fields
        .iter()
        .filter(|field| field.kind == FieldKind::Secret)
        .map(|field| password_line(&form, &field.key))
        .collect();

    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.append(form.widget());
    let reset = gtk::Button::with_label(&gettext("Reset to defaults"));
    reset.set_halign(gtk::Align::Center);
    content.append(&reset);
    let dialog = dialog_of(
        &gettext("Settings"),
        // Translators: {plugin} is the name of a plugin.
        &gettext("Plugin “{plugin}”").fill(&[("plugin", &name)]),
        &content,
    );
    dialog.set_widget_name("plugin-settings");
    let toasts = adw::ToastOverlay::new();
    let inside = dialog.child();
    dialog.set_child(None::<&gtk::Widget>);
    toasts.set_child(inside.as_ref());
    dialog.set_child(Some(&toasts));

    let page = Rc::new(Page {
        window: window.downgrade(),
        plugin: plugin.id.clone(),
        name,
        fields,
        labels,
        form,
        pending: RefCell::default(),
        passwords,
        saving: RefCell::default(),
        toasts,
    });
    connect(&page);
    reset.connect_clicked({
        let page = Rc::downgrade(&page);
        move |_| {
            if let Some(page) = page.upgrade() {
                page.reset();
            }
        }
    });
    dialog.connect_closed({
        let page = Rc::downgrade(&page);
        move |_| {
            if let Some(page) = page.upgrade() {
                page.flush();
            }
        }
    });
    page.show_saved_passwords();
    crate::dialogs::dialog_defaults::keep_in(&dialog, page);
    dialog.present(Some(over));
}

/// Adds under the password field `key` what is saved for it.
fn password_line(form: &FieldForm, key: &str) -> Password {
    let state = gtk::Label::new(None);
    state.set_xalign(0.0);
    state.set_wrap(true);
    state.set_hexpand(true);
    state.add_css_class("caption");
    state.set_widget_name("plugin-password-state");
    let remove = gtk::Button::with_label(&gettext("Remove password"));
    remove.set_visible(false);
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    line.append(&state);
    line.append(&remove);
    form.append_below(key, &line);
    Password {
        key: key.to_owned(),
        state,
        remove,
    }
}

/// Saves what the user changes, and follows changes made elsewhere.
fn connect(page: &Rc<Page>) {
    let weak = Rc::downgrade(page);
    page.form.connect_changed(move |key| {
        if let Some(page) = weak.upgrade() {
            page.changed(key);
        }
    });
    let weak = Rc::downgrade(page);
    page.form.connect_activate(move || {
        if let Some(page) = weak.upgrade() {
            page.flush();
        }
    });
    for field in &page.fields {
        if !matches!(
            field.kind,
            FieldKind::Text { .. } | FieldKind::Number { .. } | FieldKind::Secret
        ) {
            continue;
        }
        let Some(target) = page.form.target(&field.key) else {
            continue;
        };
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(page);
        let key = field.key.clone();
        focus.connect_leave(move |_| {
            if let Some(page) = weak.upgrade() {
                if page.pending.borrow().contains_key(&key) {
                    page.commit(&key);
                }
                page.save_password(&key);
            }
        });
        target.add_controller(focus);
    }
    for password in &page.passwords {
        let weak = Rc::downgrade(page);
        let key = password.key.clone();
        password.remove.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.remove_password(key.clone());
            }
        });
    }
    let weak = Rc::downgrade(page);
    crate::plugins::watch_settings(Rc::new(move |changed| {
        let Some(page) = weak.upgrade() else {
            return false;
        };
        if changed.contains(&page.plugin) {
            // Later: the change may come from a signal of this page.
            glib::idle_add_local_once(move || {
                page.follow();
                page.show_saved_passwords();
            });
        }
        true
    }));
}

impl Page {
    fn field(&self, key: &str) -> Option<&Field> {
        self.fields.iter().find(|field| field.key == key)
    }

    /// Saves a choice or switch at once, a text or number after a pause.
    fn changed(self: &Rc<Self>, key: &str) {
        match self.field(key).map(|field| &field.kind) {
            Some(FieldKind::Text { .. } | FieldKind::Number { .. }) => {
                let weak = Rc::downgrade(self);
                let owned = key.to_owned();
                let source = glib::timeout_add_local_once(PAUSE, move || {
                    if let Some(page) = weak.upgrade() {
                        // The source is gone: it is not to be removed.
                        page.pending.borrow_mut().remove(&owned);
                        page.commit(&owned);
                    }
                });
                if let Some(old) = self.pending.borrow_mut().insert(key.to_owned(), source) {
                    old.remove();
                }
            }
            Some(FieldKind::Secret) | None => {}
            Some(_) => self.commit(key),
        }
    }

    /// Saves everything typed.
    fn flush(self: &Rc<Self>) {
        let pending: Vec<String> = self.pending.borrow().keys().cloned().collect();
        for key in pending {
            self.commit(&key);
        }
        for password in &self.passwords {
            self.save_password(&password.key);
        }
    }

    /// Saves the value of the field `key`, or says at it why it cannot.
    fn commit(&self, key: &str) {
        if let Some(source) = self.pending.borrow_mut().remove(key) {
            source.remove();
        }
        let (Some(window), Some(field)) = (self.window.upgrade(), self.field(key)) else {
            return;
        };
        let values = self.form.values();
        let value = values.get(key);
        let default = default_value(&self.fields, key, &values);
        let nothing = value.is_none_or(|value| value.as_array().is_some_and(Vec::is_empty));
        if field.required && nothing && default.is_none() {
            self.refuse(field, SettingProblem::Missing);
            return;
        }
        // A default is not written: it may be another in a later version.
        let value = value.filter(|value| Some(*value) != default.as_ref());
        let mut config = window.config_snapshot();
        match config.set_plugin_value(&self.plugin, &self.fields, key, value) {
            Ok(()) => save(&window, &config),
            Err(PluginSettingError::TooLong) => self.form.show_error(
                key,
                &gettext("The settings of this plugin are too long together."),
            ),
            Err(PluginSettingError::Misfit | PluginSettingError::NoSuchField) => {
                self.refuse(field, SettingProblem::Invalid);
            }
        }
    }

    fn refuse(&self, field: &Field, problem: SettingProblem) {
        let message = problem_text(field, problem, &self.fields, &self.labels);
        self.form.show_error(&field.key, &message);
    }

    /// Shows the values as they are saved now, but not over what is being typed
    /// or is refused.
    fn follow(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let values = shown_values(&window.config_snapshot(), &self.plugin, &self.fields);
        let typed = self.form.values();
        self.form.refill(&values, |key| {
            // The default does not come back into a field just emptied.
            let emptied = !typed.contains_key(key)
                && self.form.target(key).is_some_and(|target| {
                    target.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN)
                });
            emptied || self.pending.borrow().contains_key(key) || self.form.has_error(key)
        });
    }

    /// Takes the saved settings away, passwords not, and offers them back.
    fn reset(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        for (_, source) in std::mem::take(&mut *self.pending.borrow_mut()) {
            source.remove();
        }
        let before = window.config_snapshot();
        let mut config = before.clone();
        for field in &self.fields {
            // A password is no setting of the file: it has its own button.
            let _ = config.set_plugin_value(&self.plugin, &self.fields, &field.key, None);
        }
        save(&window, &config);
        self.show_all(&config);
        let toast = adw::Toast::new(&gettext("Settings reset to defaults"));
        toast.set_button_label(Some(&gettext("Undo")));
        let weak = Rc::downgrade(self);
        toast.connect_button_clicked(move |_| {
            let Some(page) = weak.upgrade() else {
                return;
            };
            let Some(window) = page.window.upgrade() else {
                return;
            };
            let mut config = window.config_snapshot();
            config.restore_plugin_settings(&page.plugin, &before);
            save(&window, &config);
            page.show_all(&config);
        });
        self.toasts.add_toast(toast);
    }

    fn show_all(&self, config: &Config) {
        let values = shown_values(config, &self.plugin, &self.fields);
        self.form.refill(&values, |_| false);
    }

    /// Says under each password field whether one is saved.
    fn show_saved_passwords(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let never = window.config_snapshot().network.credential_storage == CredentialStorage::Never;
        for password in &self.passwords {
            if let Some(target) = self.form.target(&password.key) {
                target.set_sensitive(!never);
            }
            let (page, window) = (Rc::downgrade(self), window.clone());
            let key = password.key.clone();
            let plugin = self.plugin.clone();
            glib::spawn_future_local(async move {
                let saved = credentials::settings::is_saved(&window, &plugin, &key).await;
                if let Some(page) = page.upgrade() {
                    let in_settings =
                        saved && credentials::settings::kept_instead(&window, &plugin, &key);
                    page.say_password(&key, saved, never, in_settings);
                }
            });
        }
    }

    fn say_password(&self, key: &str, saved: bool, never: bool, in_settings: bool) {
        let Some(password) = self.passwords.iter().find(|password| password.key == key) else {
            return;
        };
        let text = if never {
            gettext(
                "Passwords are not saved: “Save passwords of network locations” is set to \
                 never, so the plugin cannot get one.",
            )
        } else if in_settings {
            gettext(
                "A password is saved, encrypted in lcmd’s settings file: the keyring did \
                 not take it.",
            )
        } else if saved {
            gettext("A password is saved. A new one replaces it.")
        } else {
            gettext("No password is saved.")
        };
        // A change is said; what stands there from the start is read with the
        // field.
        let changed = !password.state.text().is_empty() && password.state.text() != text;
        password.state.set_text(&text);
        password.remove.set_visible(saved);
        self.form.describe_with(key, &password.state);
        if changed {
            crate::a11y::announce(&password.state, &text);
        }
        // A list passes no row that cannot be focused and has nothing that can:
        // Tab would leave it there.
        if let Some(row) = self
            .form
            .target(key)
            .and_then(|target| target.ancestor(adw::PreferencesRow::static_type()))
        {
            row.set_focusable(never && !saved);
        }
    }

    /// Saves what the password field `key` holds, if it holds anything.
    fn save_password(self: &Rc<Self>, key: &str) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let Some(at) = self.fields.iter().position(|field| field.key == key) else {
            return;
        };
        if self.fields[at].kind != FieldKind::Secret {
            return;
        }
        let values = self.form.values();
        let Some(typed) = values.get(key).and_then(|value| value.as_str()) else {
            return;
        };
        if !self.saving.borrow_mut().insert(key.to_owned()) {
            return;
        }
        let secret = Secret::new(typed);
        // Translators: how a keyring names a password of a setting of a plugin.
        let label = gettext("{plugin}: {field}")
            .fill(&[("plugin", &self.name), ("field", &self.labels[at])]);
        let (page, key) = (Rc::clone(self), key.to_owned());
        glib::spawn_future_local(async move {
            let saved =
                credentials::settings::save(&window, &page.plugin, &key, &label, secret).await;
            page.saving.borrow_mut().remove(&key);
            match saved {
                Ok(_) => {
                    page.form.clear(&key);
                    let in_settings =
                        credentials::settings::kept_instead(&window, &page.plugin, &key);
                    page.say_password(&key, true, false, in_settings);
                }
                Err(message) => page.form.show_error(&key, &message),
            }
        });
    }

    fn remove_password(self: &Rc<Self>, key: String) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let page = Rc::clone(self);
        glib::spawn_future_local(async move {
            if let Err(message) =
                credentials::settings::forget(&window, &page.plugin, Some(&key)).await
            {
                page.form.show_error(&key, &message);
            }
            if let Some(target) = page.form.target(&key) {
                target.grab_focus();
            }
            page.show_saved_passwords();
        });
    }
}

/// The name of a plugin, or its id when it is not installed.
fn plugin_name(found: &[FoundPlugin], id: &str) -> String {
    let language = crate::plugins::language();
    found.iter().find(|plugin| plugin.id == id).map_or_else(
        || clean_text(id),
        |plugin| clean_text(&plugin.name(&language)),
    )
}

/// What is saved for a plugin, in words.
fn saved_text(saved: &SavedForPlugin, installed: bool) -> String {
    let mut parts = Vec::new();
    if saved.settings {
        parts.push(gettext("Settings"));
    }
    if !saved.passwords.is_empty() {
        parts.push(gettext("Passwords"));
    }
    if saved.answers {
        parts.push(gettext("Last answers"));
    }
    if !installed {
        parts.push(gettext("Plugin not installed"));
    }
    parts.join(" · ")
}

/// Lists the plugins something is saved for, each with a button that removes
/// it, passwords too.
pub(super) fn open_saved(window: &LcmdWindow, over: &impl IsA<gtk::Widget>) {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let dialog = dialog_of(&gettext("Saved settings of plugins"), "", &content);
    dialog.set_widget_name("plugin-saved-settings");
    list_saved(window, &content, &dialog);
    dialog.present(Some(over));
}

fn list_saved(window: &LcmdWindow, content: &gtk::Box, dialog: &adw::Dialog) {
    while let Some(child) = content.first_child() {
        content.remove(&child);
    }
    let config = window.config_snapshot();
    let saved = config.saved_for_plugins();
    if saved.is_empty() {
        dialog.close();
        return;
    }
    let found: Vec<FoundPlugin> = crate::plugins::found(&config.plugins)
        .into_iter()
        .map(|(plugin, _)| plugin)
        .collect();
    let group = adw::PreferencesGroup::new();
    for (id, saved) in saved {
        let name = plugin_name(&found, &id);
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&name);
        row.set_subtitle(&saved_text(
            &saved,
            found.iter().any(|plugin| plugin.id == id),
        ));
        let remove = gtk::Button::from_icon_name("user-trash-symbolic");
        remove.set_valign(gtk::Align::Center);
        remove.add_css_class("flat");
        // Translators: {plugin} is the name of a plugin.
        let label = gettext("Remove the saved settings of “{plugin}”").fill(&[("plugin", &name)]);
        remove.set_tooltip_text(Some(&label));
        crate::a11y::label(&remove, &label);
        let (weak, content, dialog) = (window.downgrade(), content.downgrade(), dialog.downgrade());
        remove.connect_clicked(move |_| {
            let (Some(window), Some(content), Some(dialog)) =
                (weak.upgrade(), content.upgrade(), dialog.upgrade())
            else {
                return;
            };
            ask_to_remove(&window, &id, &name, &content, &dialog);
        });
        row.add_suffix(&remove);
        group.add(&row);
    }
    content.append(&group);
}

fn ask_to_remove(
    window: &LcmdWindow,
    id: &str,
    name: &str,
    content: &gtk::Box,
    dialog: &adw::Dialog,
) {
    let question = QuestionDialog::new(
        // Translators: {plugin} is the name of a plugin.
        Some(&gettext("Remove the saved settings of “{plugin}”?").fill(&[("plugin", &name)])),
        Some(&gettext(
            "Its settings, saved passwords and the last answers of its commands are deleted. \
             This cannot be undone. Saved network locations stay.",
        )),
    );
    question.set_widget_name("plugin-remove-saved-question");
    question.add_response("cancel", &gettext("Cancel"));
    question.add_response("remove", &gettext("Remove"));
    question.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    question.set_default_response(Some("cancel"));
    question.set_close_response("cancel");
    let (window, id) = (window.clone(), id.to_owned());
    let (content, list) = (content.clone(), dialog.clone());
    question.connect_response(None, move |_, answer| {
        if answer != "remove" {
            return;
        }
        let (window, id) = (window.clone(), id.clone());
        let (content, list) = (content.clone(), list.clone());
        glib::spawn_future_local(async move {
            if let Err(message) = credentials::settings::forget_all(&window, &id).await {
                window.show_setting_error(&message);
            }
            list_saved(&window, &content, &list);
        });
    });
    question.present(Some(dialog));
}
