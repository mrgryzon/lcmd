//! The "Network locations" window: saved servers (FTP, SFTP, `WebDAV`, SMB…)
//! and cloud storage (S3, Azure Blob) with their login, and an edit form for
//! one location.
//!
//! The list shows each location's name, URI and where its password is. Add,
//! Edit, Duplicate, Delete, Test connection and Connect act on the selected
//! row; Enter connects, F2 edits, Delete deletes (after a confirmation).
//! Passwords are written to the credential store and never read back into
//! the form.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::n_;
use lcmd_core::network::{
    CloudProvider, CredentialMode, CredentialStorage, LocationProblem, NAME_ENCODINGS,
    NetworkLocation, Protocol, Secret, ServerAddress, UriProblem,
};
use lcmd_core::removal;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::chooser::TooltipAway;
use crate::dialogs::dialog_defaults::note_group;
use crate::i18n::{Fill, gettext, ngettext};
use crate::network::credentials::Forget;
use crate::window::LcmdWindow;
use crate::window::removal::{accept_undo_key, on_undone};

pub(crate) struct Manager {
    window: glib::WeakRef<LcmdWindow>,
    pub(crate) dialog: adw::Dialog,
    pub(crate) list: gtk::ListBox,
    stack: gtk::Stack,
    pub(crate) status: gtk::Label,
    /// The technical details of a failed cloud test, below `status`.
    pub(crate) status_details: crate::network::cloud_form::FailureDetails,
    edit: gtk::Button,
    duplicate: gtk::Button,
    delete: gtk::Button,
    pub(crate) test: gtk::Button,
    connect: gtk::Button,
    /// Location ids in row order.
    ids: RefCell<Vec<String>>,
    pub(crate) form: RefCell<Option<Rc<EditForm>>>,
    testing: RefCell<Option<gio::Cancellable>>,
}

/// A manager that is open: over which window, and its state.
struct Open {
    window: glib::WeakRef<LcmdWindow>,
    dialog: glib::WeakRef<adw::Dialog>,
    /// Keeps the manager alive while its dialog is open: the dialog's
    /// buttons hold it weakly only.
    manager: Rc<Manager>,
}

thread_local! {
    /// The managers that are open, at most one per main window (the dialog is
    /// shown over the window that asked, so each window can have its own).
    static OPEN: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
}

/// The manager that was opened last and is open, for tests.
#[cfg(test)]
pub(crate) fn current() -> Option<Rc<Manager>> {
    OPEN.with_borrow(|open| open.last().map(|open| open.manager.clone()))
}

/// Rebuilds the list of every open manager, after the locations were changed
/// from outside it.
pub(crate) fn refresh_open() {
    let managers: Vec<_> =
        OPEN.with_borrow(|open| open.iter().map(|open| open.manager.clone()).collect());
    for manager in managers {
        manager.refresh(None);
    }
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(tooltip));
    button.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    button
}

/// Opens the manager (or focuses it when it is open already).
#[allow(clippy::too_many_lines)]
pub fn open(window: &LcmdWindow) {
    if !crate::network::places_available() {
        return;
    }
    // One manager per window: another window's is not this window's.
    let existing = OPEN.with_borrow_mut(|open| {
        open.retain(|open| open.dialog.upgrade().is_some());
        open.iter()
            .find(|open| open.window.upgrade().as_ref() == Some(window))
            .and_then(|open| open.dialog.upgrade())
    });
    if let Some(dialog) = existing {
        dialog.grab_focus();
        return;
    }
    normalize_ids(window);
    let dialog = adw::Dialog::new();
    dialog.set_title(&gettext("Network locations"));
    dialog.set_content_width(crate::dialogs::dialog_defaults::LARGE_WIDTH);
    dialog.set_content_height(480);
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    let add = icon_button("list-add-symbolic", &gettext("Add location"));
    header.pack_start(&add);
    toolbar.add_top_bar(&header);

    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.set_valign(gtk::Align::Start);
    let status = gtk::Label::new(None);
    status.set_wrap(true);
    status.set_xalign(0.0);
    status.set_visible(false);
    let column = gtk::Box::new(gtk::Orientation::Vertical, 12);
    column.add_css_class("dialog-content");
    column.append(&list);
    let status_details = crate::network::cloud_form::FailureDetails::new(&status);
    let clamp = adw::Clamp::new();
    clamp.set_child(Some(&column));
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
    scroller.set_vexpand(true);
    scroller.set_child(Some(&clamp));

    let empty = adw::StatusPage::new();
    empty.set_icon_name(Some("network-server-symbolic"));
    empty.set_title(&gettext("No saved locations"));
    empty.set_description(Some(&gettext(
        "Save FTP, SFTP, WebDAV or SMB servers and S3 or Azure Blob storage to connect to them quickly.",
    )));
    let empty_add = gtk::Button::with_label(&gettext("Add location"));
    empty_add.add_css_class("pill");
    empty_add.add_css_class("suggested-action");
    empty_add.set_halign(gtk::Align::Center);
    empty.set_child(Some(&empty_add));

    let stack = gtk::Stack::new();
    stack.add_named(&empty, Some("empty"));
    stack.add_named(&scroller, Some("list"));
    // The result of a test sits below the list, outside its scrolled area, so
    // a failure and its details are always in view.
    let result = gtk::Box::new(gtk::Orientation::Vertical, 6);
    result.add_css_class("dialog-content-footer");
    status
        .bind_property("visible", &result, "visible")
        .sync_create()
        .build();
    result.append(&status);
    result.append(status_details.widget());
    stack.set_vexpand(true);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.append(&stack);
    body.append(&result);
    toolbar.set_content(Some(&body));

    // A wrap box, not an action bar: in a narrow window "Connect" goes to a
    // second line instead of out of sight.
    let icons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let edit = icon_button("document-edit-symbolic", &gettext("Edit location (F2)"));
    let duplicate = icon_button("edit-copy-symbolic", &gettext("Duplicate location"));
    let delete = icon_button("user-trash-symbolic", &gettext("Delete location (Delete)"));
    icons.append(&edit);
    icons.append(&duplicate);
    icons.append(&delete);
    let connect = gtk::Button::with_label(&gettext("Connect"));
    connect.add_css_class("suggested-action");
    connect.set_tooltip_text(Some(&gettext(
        "Open the location in the active panel (Enter)",
    )));
    let test = gtk::Button::with_label(&gettext("Test connection"));
    test.set_tooltip_text(Some(&gettext(
        "Connect to the server and report the result",
    )));
    let answers = adw::WrapBox::new();
    answers.set_child_spacing(6);
    answers.set_line_spacing(6);
    answers.set_align(1.0);
    answers.set_hexpand(true);
    answers.append(&test);
    answers.append(&connect);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    actions.add_css_class("toolbar");
    actions.append(&icons);
    actions.append(&answers);
    toolbar.add_bottom_bar(&actions);
    dialog.set_child(Some(&toolbar));

    let manager = Rc::new(Manager {
        window: window.downgrade(),
        dialog: dialog.clone(),
        list: list.clone(),
        stack,
        status,
        status_details,
        edit: edit.clone(),
        duplicate: duplicate.clone(),
        delete: delete.clone(),
        test: test.clone(),
        connect: connect.clone(),
        ids: RefCell::new(Vec::new()),
        form: RefCell::new(None),
        testing: RefCell::new(None),
    });
    manager.refresh(None);

    for button in [&add, &empty_add] {
        let manager = Rc::downgrade(&manager);
        button.connect_clicked(move |_| {
            if let Some(manager) = manager.upgrade() {
                EditForm::open(&manager, None);
            }
        });
    }
    let weak = Rc::downgrade(&manager);
    edit.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.edit_selected();
        }
    });
    let weak = Rc::downgrade(&manager);
    duplicate.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.duplicate_selected();
        }
    });
    let weak = Rc::downgrade(&manager);
    delete.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.confirm_delete_selected();
        }
    });
    let weak = Rc::downgrade(&manager);
    test.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.test_selected();
        }
    });
    let weak = Rc::downgrade(&manager);
    connect.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.connect_selected();
        }
    });
    let weak = Rc::downgrade(&manager);
    list.connect_row_activated(move |_, _| {
        if let Some(manager) = weak.upgrade() {
            manager.connect_selected();
        }
    });
    let weak = Rc::downgrade(&manager);
    list.connect_selected_rows_changed(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.update_buttons();
        }
    });
    let keys = gtk::EventControllerKey::new();
    let weak = Rc::downgrade(&manager);
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(manager) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if !modifiers.is_empty() {
            return glib::Propagation::Proceed;
        }
        match key {
            gtk::gdk::Key::Delete | gtk::gdk::Key::KP_Delete => manager.confirm_delete_selected(),
            gtk::gdk::Key::F2 => manager.edit_selected(),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    });
    list.add_controller(keys);

    let weak = Rc::downgrade(&manager);
    dialog.connect_closed(move |_| {
        if let Some(manager) = weak.upgrade()
            && let Some(cancel) = manager.testing.borrow_mut().take()
        {
            cancel.cancel();
        }
    });
    dialog.connect_closed(|dialog| {
        OPEN.with_borrow_mut(|open| {
            open.retain(|open| open.dialog.upgrade().is_some_and(|other| other != *dialog));
        });
    });
    OPEN.with_borrow_mut(|open| {
        open.push(Open {
            window: window.downgrade(),
            dialog: dialog.downgrade(),
            manager: manager.clone(),
        });
    });
    window.host_toasts_in(&dialog);
    accept_undo_key(window, &dialog);
    manager.follow_undo();
    dialog.present(Some(window));
    if let Some(row) = list.row_at_index(0) {
        list.select_row(Some(&row));
        row.grab_focus();
    }
}

/// Hand-edited files may lack ids or repeat one: fix that before anything
/// keys a password by them.
fn normalize_ids(window: &LcmdWindow) {
    let mut locations = window.config_snapshot().network.locations;
    if lcmd_core::network::ensure_location_ids(&mut locations).unwrap_or(false)
        && let Err(message) = window.save_config_setting("network.locations", &locations)
    {
        window.show_setting_error(&message);
    }
}

impl Manager {
    fn window(&self) -> Option<LcmdWindow> {
        self.window.upgrade()
    }

    fn locations(&self) -> Vec<NetworkLocation> {
        self.window()
            .map(|window| window.config_snapshot().network.locations)
            .unwrap_or_default()
    }

    pub(crate) fn selected(&self) -> Option<NetworkLocation> {
        let index = usize::try_from(self.list.selected_row()?.index()).ok()?;
        let id = self.ids.borrow().get(index)?.clone();
        self.locations()
            .into_iter()
            .find(|location| location.id == id)
    }

    /// Rebuilds the rows from the configuration, selecting `select` (an id)
    /// or keeping the selected row's position.
    pub(crate) fn refresh(&self, select: Option<&str>) {
        let previous = self
            .list
            .selected_row()
            .map(|row| row.index())
            .unwrap_or_default();
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let locations = self.locations();
        let plugins = self
            .window()
            .map(|window| window.config_snapshot().plugins)
            .unwrap_or_default();
        let mut ids = Vec::with_capacity(locations.len());
        for location in &locations {
            self.list.append(&location_row(location, &plugins));
            ids.push(location.id.clone());
        }
        let index = select
            .and_then(|id| ids.iter().position(|item| item == id))
            .and_then(|index| i32::try_from(index).ok())
            .unwrap_or(previous)
            .min(i32::try_from(ids.len()).unwrap_or(i32::MAX) - 1);
        *self.ids.borrow_mut() = ids;
        self.stack.set_visible_child_name(if locations.is_empty() {
            "empty"
        } else {
            "list"
        });
        if let Some(row) = self.list.row_at_index(index) {
            self.list.select_row(Some(&row));
        }
        self.update_buttons();
    }

    fn update_buttons(&self) {
        let selected = self.list.selected_row().is_some();
        for button in [
            &self.edit,
            &self.duplicate,
            &self.delete,
            &self.test,
            &self.connect,
        ] {
            button.set_sensitive(selected);
        }
        if self.testing.borrow().is_some() {
            self.test.set_sensitive(false);
        }
    }

    fn show_status(&self, text: &str, error: bool) {
        self.status.set_text(text);
        self.status.set_visible(!text.is_empty());
        if error {
            self.status.add_css_class("error");
            self.status.remove_css_class("success");
        } else {
            self.status.remove_css_class("error");
            self.status.add_css_class("success");
        }
    }

    fn edit_selected(self: &Rc<Self>) {
        if let Some(location) = self.selected() {
            EditForm::open(self, Some(location));
        }
    }

    fn duplicate_selected(&self) {
        let (Some(window), Some(location)) = (self.window(), self.selected()) else {
            return;
        };
        let copy = match location.duplicate() {
            Ok(copy) => copy,
            Err(error) => {
                self.show_status(&crate::network::credentials::describe(&error), true);
                return;
            }
        };
        let mut locations = window.config_snapshot().network.locations;
        let index = locations
            .iter()
            .position(|item| item.id == location.id)
            .map_or(locations.len(), |index| index + 1);
        locations.insert(index, copy.clone());
        if let Err(message) = window.save_config_setting("network.locations", &locations) {
            self.show_status(&message, true);
            return;
        }
        self.refresh(Some(&copy.id));
    }

    /// Removes the selected location. One whose password is saved is asked
    /// about, as the password cannot be offered back.
    fn confirm_delete_selected(self: &Rc<Self>) {
        let Some(location) = self.selected() else {
            return;
        };
        if !keeps_password(&location) {
            self.delete_location(&location.id);
            return;
        }
        let alert = crate::dialogs::question_dialog::QuestionDialog::new(
            // Translators: {name} is the name of a saved network location.
            Some(&gettext("Delete “{name}”?").fill(&[("name", &location.display_name())])),
            Some(&gettext("The location and its saved password are removed.")),
        );
        alert.add_responses(&[
            ("cancel", &gettext("Cancel")),
            ("delete", &gettext("Delete")),
        ]);
        alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        let id = location.id.clone();
        alert.connect_response(None, move |_, response| {
            if response == "delete"
                && let Some(manager) = weak.upgrade()
            {
                manager.delete_location(&id);
            }
        });
        alert.present(Some(&self.dialog));
    }

    /// Deletes a location: with its saved password (keyring and settings) if
    /// it has one, else offering it back.
    pub(crate) fn delete_location(self: &Rc<Self>, id: &str) {
        let Some(window) = self.window() else {
            return;
        };
        let mut locations = window.config_snapshot().network.locations;
        let Some(index) = locations.iter().position(|item| item.id == id) else {
            return;
        };
        if !keeps_password(&locations[index]) {
            crate::network::ftp::forget(&locations[index]);
            if window
                .remove_entry(None, |config| removal::remove_network_location(config, id))
                .is_some()
            {
                self.refresh(None);
                self.focus_selected();
            }
            return;
        }
        let removed = locations.remove(index);
        crate::network::ftp::forget(&removed);
        if let Err(message) = window.save_config_setting("network.locations", &locations) {
            self.show_status(&message, true);
            return;
        }
        self.refresh(None);
        self.focus_selected();
        glib::spawn_future_local(async move {
            if let Err(message) =
                crate::network::credentials::forget(&window, &removed, Forget::All).await
            {
                // Translators: {message} is the reason, a sentence.
                window.show_setting_error(
                    &gettext("The saved password was not removed from the keyring: {message}")
                        .fill(&[("message", &message)]),
                );
            }
        });
    }

    fn focus_selected(&self) {
        if let Some(row) = self.list.selected_row() {
            row.grab_focus();
        }
    }

    /// Lists a location again when its removal is undone.
    fn follow_undo(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        on_undone(move |_, removal, restored| {
            let Some(manager) = weak.upgrade() else {
                return false;
            };
            if matches!(removal.item, removal::Removed::NetworkLocation(_)) {
                manager.refresh(Some(&restored.name));
                if manager.dialog.is_mapped() {
                    manager.focus_selected();
                }
            }
            true
        });
    }

    fn test_selected(self: &Rc<Self>) {
        let (Some(window), Some(location)) = (self.window(), self.selected()) else {
            return;
        };
        // Translators: {name} is the name of a saved network location.
        self.show_status(
            &gettext("Connecting to {name}…").fill(&[("name", &location.display_name())]),
            false,
        );
        self.status.remove_css_class("success");
        let weak = Rc::downgrade(self);
        let name = location.display_name();
        if location.plugin_place().is_some() {
            *self.testing.borrow_mut() = Some(gio::Cancellable::new());
            self.update_buttons();
            let uri = location.mount_uri();
            crate::plugins::places::connect(
                &window,
                &self.dialog,
                lcmd_core::Location::Remote { uri },
                move |result| {
                    let Some(manager) = weak.upgrade() else {
                        return;
                    };
                    manager.testing.borrow_mut().take();
                    match result {
                        Ok(_) => manager.show_status(
                            // Translators: {name} is the name of a saved network location.
                            &gettext("Connected to {name}.").fill(&[("name", &name)]),
                            false,
                        ),
                        Err(None) => manager.show_status("", false),
                        Err(Some(message)) => manager.show_status(&message, true),
                    }
                    manager.refresh(None);
                },
            );
            return;
        }
        if location.is_cloud() {
            // The check cannot be interrupted from here; it ends with its timeout.
            *self.testing.borrow_mut() = Some(gio::Cancellable::new());
            self.update_buttons();
            crate::network::cloud::test(&window, &location, None, move |result| {
                let Some(manager) = weak.upgrade() else {
                    return;
                };
                manager.testing.borrow_mut().take();
                match result {
                    Ok(()) => manager.show_status(
                        // Translators: {name} is the name of a saved network location.
                        &gettext("Connected to {name}.").fill(&[("name", &name)]),
                        false,
                    ),
                    Err(None) => manager.show_status("", false),
                    Err(Some(failure)) => {
                        manager.show_status(&failure.summary, true);
                        manager.status_details.set(failure.detail.as_deref());
                    }
                }
                manager.refresh(None);
            });
            return;
        }
        let cancel =
            crate::network::mount_location(&window, &self.dialog, &location, move |result| {
                let Some(manager) = weak.upgrade() else {
                    return;
                };
                manager.testing.borrow_mut().take();
                match result {
                    Ok(()) => manager.show_status(
                        // Translators: {name} is the name of a saved network location.
                        &gettext("Connected to {name}.").fill(&[("name", &name)]),
                        false,
                    ),
                    Err(failure) => manager.show_status(&failure.message(), true),
                }
                manager.refresh(None);
            });
        *self.testing.borrow_mut() = Some(cancel);
        self.update_buttons();
    }

    fn connect_selected(&self) {
        let (Some(window), Some(location)) = (self.window(), self.selected()) else {
            return;
        };
        self.dialog.close();
        crate::network::connect_location(&window, window.active(), &location);
    }
}

/// What saving a location does to its passwords, once it is in the configuration.
struct PasswordChange {
    id: String,
    /// The location as it was, when some of its passwords go.
    old: Option<NetworkLocation>,
    /// All of them go: it remembers none any more.
    forget_old: bool,
    /// Else those with a key go, but these.
    spare: BTreeSet<String>,
    /// The typed ones, each with its key.
    new: Vec<(Option<String>, Secret)>,
}

impl PasswordChange {
    async fn apply(self, window: &LcmdWindow) {
        if let Some(old) = self.old {
            let forgotten = if self.forget_old {
                crate::network::credentials::forget(window, &old, Forget::All).await
            } else {
                crate::network::credentials::forget_keyed_except(window, &old, &self.spare).await
            };
            if let Err(message) = forgotten {
                // Translators: {message} is the reason, a sentence.
                window.show_setting_error(
                    &gettext("The saved password was not removed from the keyring: {message}")
                        .fill(&[("message", &message)]),
                );
            }
        }
        // One after the other: each changes the location.
        for (key, secret) in self.new {
            let saved =
                crate::network::credentials::save_for(window, &self.id, key.as_deref(), secret)
                    .await;
            if let Err(message) = saved {
                // Translators: {message} is the reason, a sentence.
                window.show_setting_error(
                    &gettext("The password was not saved: {message}")
                        .fill(&[("message", &message)]),
                );
            }
        }
    }
}

/// Whether deleting `location` also deletes a password.
fn keeps_password(location: &NetworkLocation) -> bool {
    location.has_saved_password() || location.credential == CredentialMode::Stored
}

/// The button of a row that takes back something lcmd keeps.
fn forget_button(label: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name("user-trash-symbolic");
    button.set_valign(gtk::Align::Center);
    button.add_css_class("flat");
    button.set_tooltip_text(Some(label));
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    button
}

/// The key files `ssh` or the built-in client may log in to `location` with,
/// as lcmd names them when it remembers a passphrase. Runs `ssh -G`.
fn keys_of(location: &NetworkLocation) -> Vec<PathBuf> {
    let chosen = lcmd_core::network::ssh_alias::SshAlias::for_location(location)
        .and_then(|alias| lcmd_core::network::ssh::ssh_home().map(|home| alias.key_path(&home)));
    let mut keys: Vec<PathBuf> = chosen.iter().cloned().collect();
    if !(location.identities_only && chosen.is_some())
        && let Some(target) = lcmd_core::network::ssh::SshTarget::from_uri(&location.mount_uri())
    {
        for (key, _) in lcmd_core::network::ssh::key_files(&target) {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    keys
}

fn location_row(location: &NetworkLocation, plugins: &lcmd_core::PluginsConfig) -> adw::ActionRow {
    // A place of a plugin: what it is, and why it cannot be used.
    let (uri, state) = if location.plugin_place().is_some() {
        let kind = crate::plugins::places::kind_text(location, plugins);
        let state = crate::plugins::places::problem(location, plugins);
        (
            kind,
            state.or_else(|| Some(gettext(location.credential_state().description()))),
        )
    } else {
        (
            Some(location.uri.clone()),
            Some(gettext(location.credential_state().description())),
        )
    };
    let state = state.unwrap_or_default();
    // Translators: row subtitle; {uri} is the server address, {state} says where the password is kept.
    let subtitle = match uri {
        Some(uri) => gettext("{uri} · {state}").fill(&[("uri", &uri), ("state", &state)]),
        None => state,
    };
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&location.display_name()))
        .subtitle(glib::markup_escape_text(&subtitle))
        .activatable(true)
        .build();
    let icon = gtk::Image::from_icon_name(match location.credential_state() {
        lcmd_core::network::CredentialState::Keyring
        | lcmd_core::network::CredentialState::EncryptedSettings => "dialog-password-symbolic",
        _ => "network-server-symbolic",
    });
    icon.set_tooltip_text(Some(&gettext(location.credential_state().description())));
    row.add_prefix(&icon);
    row
}

/// Has a screen reader say the text of `note` with `row`: a row that only
/// informs is no Tab stop, so the keyboard does not come to it.
fn describe_with(row: &impl IsA<gtk::Widget>, note: Option<&adw::ActionRow>) {
    let row = row.upcast_ref::<gtk::Widget>();
    match note {
        Some(note) => {
            let title = note.title();
            let text = match note.subtitle() {
                Some(subtitle) => format!("{title}\n{subtitle}"),
                None => title.to_string(),
            };
            row.update_property(&[gtk::accessible::Property::Description(&text)]);
        }
        None => row.reset_property(gtk::AccessibleProperty::Description),
    }
}

/// The add/edit form of one location.
pub(crate) struct EditForm {
    manager: std::rc::Weak<Manager>,
    pub(crate) dialog: adw::Dialog,
    /// The location being edited; `None` when adding.
    existing: Option<NetworkLocation>,
    kinds: Vec<Kind>,
    pub(crate) name: adw::EntryRow,
    pub(crate) protocol: adw::ComboRow,
    pub(crate) host: adw::EntryRow,
    pub(crate) port: adw::EntryRow,
    pub(crate) path: adw::EntryRow,
    pub(crate) username: adw::EntryRow,
    pub(crate) mode: adw::ComboRow,
    pub(crate) password: adw::PasswordEntryRow,
    pub(crate) saved: adw::ActionRow,
    pub(crate) remove_saved: gtk::Button,
    /// SFTP: the private key file (a path; typed or chosen).
    pub(crate) key_file: adw::EntryRow,
    /// SFTP: use only that key (OpenSSH `IdentitiesOnly`).
    pub(crate) identities_only: adw::SwitchRow,
    /// SFTP through `GVfs`: the offer to add the `Include` line for the key
    /// file, a switch and the line, shown while that is needed.
    pub(crate) include_add: adw::SwitchRow,
    pub(crate) include_line: adw::ActionRow,
    /// Whether the line is needed; `None` until a key file asked for it.
    include_needed: Cell<Option<bool>>,
    include_checked: Cell<bool>,
    pub(crate) storage_off: adw::ActionRow,
    /// Plain FTP: that nothing is encrypted.
    pub(crate) unencrypted: adw::ActionRow,
    /// The built-in FTP client: the settings few need, and in them the
    /// encoding of file names (automatic first, then [`NAME_ENCODINGS`]).
    pub(crate) advanced: adw::ExpanderRow,
    pub(crate) encoding: adw::ComboRow,
    /// FTPS: the certificate trusted for this location, and its removal.
    pub(crate) certificate: adw::ActionRow,
    pub(crate) forget_certificate: gtk::Button,
    /// SFTP: the group of the login, to which the remembered passphrases of
    /// its keys are added once the keyring has answered.
    login: adw::PreferencesGroup,
    pub(crate) passphrases: RefCell<Vec<adw::ActionRow>>,
    /// Places of plugins: the answers lcmd keeps for the plugin, and their
    /// removal.
    pub(crate) answers: adw::ActionRow,
    pub(crate) forget_answers: gtk::Button,
    answers_group: adw::PreferencesGroup,
    pub(crate) error: gtk::Label,
    /// The rows of a cloud storage location (shown instead of host, port, user
    /// name and password).
    pub(crate) cloud: crate::network::cloud_form::CloudFields,
    cloud_group: adw::PreferencesGroup,
    /// The forms of the file systems of the plugins that are on.
    pub(crate) plugins: Vec<crate::plugins::form::PluginForm>,
}

/// What a location connects to: a server through `GVfs`, or cloud storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Server(Protocol),
    Cloud(CloudProvider),
    /// An index into the plugin forms.
    Plugin(usize),
    /// A saved place whose plugin cannot be used now: only its name is edited.
    Missing,
}

impl Kind {
    fn label(self, plugins: &[crate::plugins::form::PluginForm]) -> String {
        match self {
            Self::Server(protocol) => gettext(protocol.label()),
            Self::Cloud(provider) => gettext(provider.label()),
            Self::Plugin(index) => plugins.get(index).map_or_else(String::new, |form| {
                crate::plugins::places::system_title(&form.system)
            }),
            Self::Missing => gettext("Place of a plugin"),
        }
    }
}

/// The credential choices of the form, in order.
const MODES: [(CredentialMode, &str); 3] = [
    (CredentialMode::Ask, n_!("Ask every time")),
    (CredentialMode::Stored, n_!("Remember password")),
    (CredentialMode::Anonymous, n_!("Anonymous")),
];

impl EditForm {
    #[allow(clippy::too_many_lines)]
    pub(crate) fn open(manager: &Rc<Manager>, existing: Option<NetworkLocation>) {
        let Some(window) = manager.window() else {
            return;
        };
        let storage = window.config_snapshot().network.credential_storage;
        let address = existing
            .as_ref()
            .and_then(|location| ServerAddress::parse(&location.uri).ok());
        let cloud_uri = existing.as_ref().and_then(NetworkLocation::cloud);
        let mut protocols = crate::network::available_protocols();
        if let Some(address) = &address
            && !protocols.contains(&address.protocol)
        {
            protocols.push(address.protocol);
        }
        if protocols.is_empty() && !crate::network::cloud::available() {
            protocols = Protocol::ALL.to_vec();
        }
        let mut kinds: Vec<Kind> = protocols.into_iter().map(Kind::Server).collect();
        if crate::network::cloud::available() {
            kinds.extend(CloudProvider::ALL.map(Kind::Cloud));
        } else if let Some(uri) = &cloud_uri {
            kinds.push(Kind::Cloud(uri.provider));
        }

        // The forms of the plugins: of all file systems for a new location, of
        // its own for a place of a plugin.
        let place = existing.as_ref().and_then(NetworkLocation::plugin_place);
        let language = crate::plugins::language();
        let mut plugins = Vec::new();
        if existing.is_none() || place.is_some() {
            for system in crate::plugins::available(&window.config_snapshot().plugins) {
                let own = place.as_ref().is_some_and(|place| {
                    place.plugin == system.plugin && place.scheme == system.spec.scheme
                });
                if place.is_none() || own {
                    plugins.push(crate::plugins::form::PluginForm::new(
                        system,
                        existing.as_ref().filter(|_| own),
                        &language,
                    ));
                }
            }
        }
        if place.is_some() {
            kinds = if plugins.is_empty() {
                vec![Kind::Missing]
            } else {
                vec![Kind::Plugin(0)]
            };
        } else {
            kinds.extend((0..plugins.len()).map(Kind::Plugin));
        }

        let dialog = adw::Dialog::new();
        dialog.set_title(&if existing.is_some() {
            gettext("Edit location")
        } else {
            gettext("Add location")
        });
        dialog.set_content_width(crate::dialogs::dialog_defaults::WIDE_FORM_WIDTH);
        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        header.set_show_end_title_buttons(false);
        header.set_show_start_title_buttons(false);
        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        let save = gtk::Button::with_label(&gettext("Save"));
        save.add_css_class("suggested-action");
        header.pack_start(&cancel);
        header.pack_end(&save);
        toolbar.add_top_bar(&header);

        let server = adw::PreferencesGroup::new();
        server.set_title(&gettext("Server"));
        let name = adw::EntryRow::builder().title(gettext("Name")).build();
        let labels: Vec<String> = kinds.iter().map(|kind| kind.label(&plugins)).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let protocol = adw::ComboRow::builder()
            .title(gettext("Protocol"))
            .model(&gtk::StringList::new(&labels))
            .build();
        let host = adw::EntryRow::builder().title(gettext("Host")).build();
        let port = adw::EntryRow::builder()
            .title(gettext("Port (optional)"))
            .build();
        port.set_input_purpose(gtk::InputPurpose::Digits);
        let path = adw::EntryRow::builder()
            .title(gettext("Folder (optional)"))
            .build();
        server.add(&name);
        server.add(&protocol);
        server.add(&host);
        server.add(&port);
        server.add(&path);
        let mut encodings = vec![gettext("Automatic")];
        encodings.extend(NAME_ENCODINGS.iter().map(|(_, label)| gettext(label)));
        let encodings: Vec<&str> = encodings.iter().map(String::as_str).collect();
        let encoding = adw::ComboRow::builder()
            .title(gettext("Encoding of file names"))
            .model(&gtk::StringList::new(&encodings))
            // Below the title: the names of the code pages are long.
            .use_subtitle(true)
            .build();
        let advanced = adw::ExpanderRow::builder()
            .title(gettext("Advanced"))
            .build();
        advanced.add_row(&encoding);
        server.add(&advanced);
        protocol.set_use_markup(false);
        // Names such as those of plugins are long.
        crate::dialogs::dialog_defaults::show_whole_choice(&protocol);
        crate::dialogs::dialog_defaults::show_whole_list(&protocol);
        // What a saved place of a plugin is cannot be changed.
        protocol.set_sensitive(place.is_none());
        let mut missing = None;
        if place.is_some()
            && plugins.is_empty()
            && let Some(location) = &existing
        {
            let note = adw::ActionRow::new();
            note.set_use_markup(false);
            note.set_title(
                &crate::plugins::places::problem(location, &window.config_snapshot().plugins)
                    .unwrap_or_default(),
            );
            note.set_title_lines(0);
            note.set_subtitle(&gettext("Only its name can be changed."));
            describe_with(&name, Some(&note));
            missing = Some(note_group(&note));
        }
        let cloud =
            crate::network::cloud_form::CloudFields::new(&crate::network::cloud_form::SAVED_MODES);
        let cloud_group = adw::PreferencesGroup::new();
        cloud_group.set_title(&gettext("Storage"));
        for row in cloud.storage_rows() {
            cloud_group.add(&row);
        }

        let login = adw::PreferencesGroup::new();
        login.set_title(&gettext("Login"));
        let username = adw::EntryRow::builder().title(gettext("User name")).build();
        let mode_labels: Vec<String> = MODES.iter().map(|(_, label)| gettext(label)).collect();
        let mode_labels: Vec<&str> = mode_labels.iter().map(String::as_str).collect();
        let mode = adw::ComboRow::builder()
            .title(gettext("Password"))
            .model(&gtk::StringList::new(&mode_labels))
            .build();
        let password = adw::PasswordEntryRow::builder()
            .title(
                if existing
                    .as_ref()
                    .is_some_and(NetworkLocation::has_saved_password)
                {
                    gettext("New password (empty keeps the saved one)")
                } else {
                    gettext("Password")
                },
            )
            .build();
        let saved = adw::ActionRow::builder()
            .title(gettext("Saved password"))
            .subtitle(gettext("••••• saved"))
            .build();
        let remove_saved = gtk::Button::with_label(&gettext("Remove saved password"));
        remove_saved.set_valign(gtk::Align::Center);
        remove_saved.add_css_class("destructive-action");
        saved.add_suffix(&remove_saved);
        let storage_off = adw::ActionRow::builder()
            .title(gettext("Saving passwords is turned off"))
            .subtitle(gettext(
                "Change it in Preferences, Network. The password is asked for when connecting.",
            ))
            .build();
        let key_file = adw::EntryRow::builder()
            .title(gettext("Key file (optional)"))
            .build();
        let choose_key = gtk::Button::from_icon_name("document-open-symbolic");
        choose_key.set_valign(gtk::Align::Center);
        choose_key.add_css_class("flat");
        choose_key.set_tooltip_text(Some(&gettext("Choose key file")));
        key_file.add_suffix(&choose_key);
        let identities_only = adw::SwitchRow::builder()
            .title(gettext("Use only this key"))
            .subtitle(gettext(
                "SSH then tries no other key, also none of the other keys in the SSH agent",
            ))
            .build();
        let unencrypted = adw::ActionRow::new();
        unencrypted.set_title(&crate::network::ftp::unencrypted_note());
        unencrypted.set_title_lines(0);
        unencrypted.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        unencrypted.add_css_class("warning");
        let certificate = adw::ActionRow::builder()
            .title(gtk::glib::markup_escape_text(&gettext(
                "Trusted certificate",
            )))
            .subtitle_selectable(true)
            .build();
        certificate.set_subtitle_lines(0);
        let forget_certificate = forget_button(&gettext("Forget the trusted certificate"));
        certificate.add_suffix(&forget_certificate);
        login.add(&username);
        login.add(&key_file);
        let (include_add, include_line) = crate::network::ssh_alias::include_rows();
        login.add(&include_add);
        login.add(&include_line);
        login.add(&identities_only);
        login.add(&mode);
        login.add(&password);
        login.add(&cloud.key_id);
        login.add(&cloud.mode);
        login.add(&cloud.secret);
        login.add(&saved);
        login.add(&certificate);

        let answers = adw::ActionRow::builder()
            .title(gettext("Remembered answers"))
            .build();
        let kept = existing
            .as_ref()
            .map_or(0, |location| location.answers.len());
        answers.set_subtitle(
            // Translators: {count} is a number.
            &ngettext(
                "{count} answer to the plugin’s questions, such as to trust a certificate",
                "{count} answers to the plugin’s questions, such as to trust a certificate",
                u64::try_from(kept).unwrap_or(u64::MAX),
            )
            .fill(&[("count", &kept.to_string())]),
        );
        answers.set_subtitle_lines(0);
        let forget_answers = forget_button(&gettext("Forget the remembered answers"));
        answers.add_suffix(&forget_answers);
        let answers_group = adw::PreferencesGroup::new();
        answers_group.add(&answers);

        let error = gtk::Label::new(None);
        error.set_wrap(true);
        error.set_xalign(0.0);
        error.add_css_class("error");
        error.set_visible(false);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.add_css_class("dialog-content");
        column.append(&server);
        if let Some(missing) = &missing {
            column.append(missing);
        }
        column.append(&cloud_group);
        column.append(&note_group(&unencrypted));
        column.append(&login);
        column.append(&note_group(&storage_off));
        for form in &plugins {
            column.append(form.widget());
        }
        column.append(&answers_group);
        column.append(&error);
        let clamp = adw::Clamp::new();
        clamp.set_child(Some(&column));
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        scroller.set_propagate_natural_height(true);
        scroller.set_child(Some(&clamp));
        toolbar.set_content(Some(&scroller));
        dialog.set_child(Some(&toolbar));

        if let Some(location) = &existing {
            name.set_text(&location.name);
            username.set_text(location.username.as_deref().unwrap_or_default());
            key_file.set_text(location.key_file.as_deref().unwrap_or_default());
            identities_only.set_active(location.identities_only);
            let index = MODES
                .iter()
                .position(|(mode, _)| *mode == location.credential)
                .unwrap_or_default();
            mode.set_selected(u32::try_from(index).unwrap_or_default());
            let page = location
                .name_encoding
                .as_deref()
                .and_then(|value| NAME_ENCODINGS.iter().position(|(known, _)| *known == value));
            encoding.set_selected(page.and_then(|at| u32::try_from(at + 1).ok()).unwrap_or(0));
            advanced.set_expanded(page.is_some());
            // A hyphen at a line break would look like a part of the
            // fingerprint.
            let fingerprint = location.trusted_certificate.as_deref().unwrap_or_default();
            certificate.set_subtitle(&format!(
                "<span insert_hyphens=\"false\">{}</span>",
                gtk::glib::markup_escape_text(fingerprint)
            ));
        }
        let select_kind = |wanted: Kind| {
            let index = kinds
                .iter()
                .position(|kind| *kind == wanted)
                .unwrap_or_default();
            protocol.set_selected(u32::try_from(index).unwrap_or_default());
        };
        if let (Some(location), Some(uri)) = (&existing, &cloud_uri) {
            select_kind(Kind::Cloud(uri.provider));
            cloud.fill(location);
            if location.has_saved_password() {
                cloud
                    .secret
                    .set_title(&gettext("New secret (empty keeps the saved one)"));
            }
        } else if let Some(address) = &address {
            let index = kinds
                .iter()
                .position(|kind| *kind == Kind::Server(address.protocol))
                .unwrap_or_default();
            protocol.set_selected(u32::try_from(index).unwrap_or_default());
            host.set_text(&address.host);
            if let Some(number) = address.port {
                port.set_text(&number.to_string());
            }
            path.set_text(&address.path);
        } else if let Some(location) = &existing {
            // A URI the form cannot split (hand-edited): start from its text.
            host.set_text(&location.uri);
        }

        let form = Rc::new(Self {
            manager: Rc::downgrade(manager),
            dialog: dialog.clone(),
            existing,
            kinds,
            name,
            protocol,
            host,
            port,
            path,
            username,
            mode,
            password,
            saved,
            remove_saved: remove_saved.clone(),
            key_file,
            identities_only,
            include_add,
            include_line,
            include_needed: Cell::default(),
            include_checked: Cell::default(),
            storage_off,
            unencrypted,
            advanced,
            encoding,
            certificate,
            forget_certificate: forget_certificate.clone(),
            login,
            passphrases: RefCell::default(),
            answers,
            forget_answers: forget_answers.clone(),
            answers_group,
            error,
            cloud,
            cloud_group,
            plugins,
        });
        for plugin in &form.plugins {
            if let Some(location) = &form.existing {
                let stored = location.credential == CredentialMode::Stored;
                plugin.mode.set_selected(u32::from(stored));
            }
            let weak = Rc::downgrade(&form);
            plugin.connect_activate(move || {
                if let Some(form) = weak.upgrade() {
                    form.submit();
                }
            });
            let error = form.error.clone();
            plugin.connect_fixed(move || {
                error.set_text("");
                error.set_visible(false);
            });
            let weak = Rc::downgrade(&form);
            plugin.mode.connect_selected_notify(move |_| {
                if let Some(form) = weak.upgrade() {
                    form.update_login_rows(storage);
                }
            });
        }
        form.update_kind(storage);
        let weak = Rc::downgrade(&form);
        form.protocol.connect_selected_notify(move |_| {
            if let Some(form) = weak.upgrade() {
                form.update_kind(storage);
            }
        });
        for mode in [&form.mode, &form.cloud.mode] {
            let weak = Rc::downgrade(&form);
            mode.connect_selected_notify(move |_| {
                if let Some(form) = weak.upgrade() {
                    form.update_login_rows(storage);
                }
            });
        }
        let weak = Rc::downgrade(&form);
        forget_certificate.connect_clicked(move |_| {
            if let Some(form) = weak.upgrade() {
                form.forget_trusted_certificate();
            }
        });
        let weak = Rc::downgrade(&form);
        forget_answers.connect_clicked(move |_| {
            if let Some(form) = weak.upgrade() {
                form.forget_remembered_answers();
            }
        });
        let weak = Rc::downgrade(&form);
        remove_saved.connect_clicked(move |_| {
            if let Some(form) = weak.upgrade() {
                form.remove_saved_password();
            }
        });
        for row in [
            &form.name,
            &form.host,
            &form.port,
            &form.path,
            &form.key_file,
        ] {
            // The message about a marked field goes once it is edited.
            let error = form.error.clone();
            row.connect_changed(move |row| {
                if row.has_css_class("error") {
                    row.remove_css_class("error");
                    error.set_text("");
                    error.set_visible(false);
                }
            });
        }
        let weak = Rc::downgrade(&form);
        form.key_file.connect_changed(move |_| {
            if let Some(form) = weak.upgrade() {
                form.update_include();
            }
        });
        let weak = Rc::downgrade(&form);
        choose_key.connect_clicked(move |button| {
            if let Some(form) = weak.upgrade() {
                form.choose_key_file(button);
            }
        });
        let weak = Rc::downgrade(&form);
        save.connect_clicked(move |_| {
            if let Some(form) = weak.upgrade() {
                form.submit();
            }
        });
        let weak = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = weak.upgrade() {
                dialog.close();
            }
        });
        for row in [
            &form.name,
            &form.host,
            &form.port,
            &form.path,
            &form.username,
            &form.key_file,
        ] {
            let save = save.clone();
            row.connect_entry_activated(move |_| {
                save.emit_clicked();
            });
        }
        for row in form.cloud.entries() {
            let save = save.clone();
            row.connect_entry_activated(move |_| save.emit_clicked());
        }
        for row in [&form.password, &form.cloud.secret] {
            let save_on_enter = save.clone();
            row.connect_entry_activated(move |_| save_on_enter.emit_clicked());
        }
        let manager_weak = Rc::downgrade(manager);
        dialog.connect_closed(move |_| {
            if let Some(manager) = manager_weak.upgrade() {
                manager.form.borrow_mut().take();
            }
        });
        *manager.form.borrow_mut() = Some(form.clone());
        dialog.present(Some(&manager.dialog));
        form.name.grab_focus();
        form.show_fault();
        form.show_remembered_passphrases();
    }

    /// Marks the field the plugin blamed when the location was last connected.
    fn show_fault(&self) {
        let (Some(existing), Some(plugin)) = (&self.existing, self.plugin_form()) else {
            return;
        };
        if let Some((field, message)) = crate::plugins::places::fault(&existing.id) {
            let (message, row) = plugin.mark(&field, message);
            self.show_error(&message, row.as_ref());
        }
    }

    fn kind(&self) -> Kind {
        self.kinds
            .get(self.protocol.selected() as usize)
            .copied()
            .unwrap_or(Kind::Server(Protocol::Sftp))
    }

    fn is_cloud(&self) -> bool {
        matches!(self.kind(), Kind::Cloud(_))
    }

    /// The form of the selected plugin file system.
    pub(crate) fn plugin_form(&self) -> Option<&crate::plugins::form::PluginForm> {
        match self.kind() {
            Kind::Plugin(index) => self.plugins.get(index),
            _ => None,
        }
    }

    fn selected_mode(&self) -> CredentialMode {
        match self.kind() {
            Kind::Plugin(_) => {
                return match self.plugin_form() {
                    Some(form) if form.has_secret() && form.mode.selected() == 1 => {
                        CredentialMode::Stored
                    }
                    _ => CredentialMode::Ask,
                };
            }
            Kind::Missing => {
                return self
                    .existing
                    .as_ref()
                    .map_or(CredentialMode::Ask, |location| location.credential);
            }
            _ => {}
        }
        if self.is_cloud() {
            return self.cloud.selected_mode();
        }
        MODES
            .get(self.mode.selected() as usize)
            .map_or(CredentialMode::Ask, |(mode, _)| *mode)
    }

    /// The secret row of the selected kind.
    fn secret_row(&self) -> &adw::PasswordEntryRow {
        if let Some(form) = self.plugin_form() {
            &form.password
        } else if self.is_cloud() {
            &self.cloud.secret
        } else {
            &self.password
        }
    }

    /// Shows the rows of the selected kind (server or cloud storage).
    fn update_kind(&self, storage: CredentialStorage) {
        let cloud = match self.kind() {
            Kind::Cloud(provider) => {
                self.cloud.set_provider(provider);
                true
            }
            _ => false,
        };
        let server = matches!(self.kind(), Kind::Server(_));
        for row in [&self.host, &self.port, &self.path] {
            row.set_visible(server);
        }
        for (index, form) in self.plugins.iter().enumerate() {
            form.widget()
                .set_visible(self.kind() == Kind::Plugin(index));
        }
        // A key file reaches ssh through GVfs, or the built-in SFTP client
        // reads it.
        let sftp = self.kind() == Kind::Server(Protocol::Sftp);
        self.key_file.set_visible(sftp);
        self.identities_only.set_visible(sftp);
        self.cloud_group.set_visible(cloud);
        for row in self.passphrases.borrow().iter() {
            row.set_visible(sftp);
        }
        self.answers_group.set_visible(
            matches!(self.kind(), Kind::Plugin(_) | Kind::Missing)
                && self
                    .current()
                    .is_some_and(|location| !location.answers.is_empty()),
        );
        let kind = self.kind();
        let ftp = matches!(
            kind,
            Kind::Server(Protocol::Ftp | Protocol::Ftps | Protocol::Ftpis)
        );
        self.advanced
            .set_visible(matches!(kind, Kind::Server(protocol) if ftp
                && crate::network::ftp::handles(&format!("{}://", protocol.scheme()))));
        let unencrypted = kind == Kind::Server(Protocol::Ftp);
        self.unencrypted.set_visible(unencrypted);
        describe_with(&self.protocol, unencrypted.then_some(&self.unencrypted));
        self.certificate.set_visible(
            matches!(kind, Kind::Server(Protocol::Ftps | Protocol::Ftpis))
                && self
                    .current()
                    .is_some_and(|location| location.trusted_certificate.is_some()),
        );
        // Translators: the user name field of an FTP server.
        self.username.set_title(&if ftp {
            gettext("User name (empty: anonymous)")
        } else {
            gettext("User name")
        });
        self.update_login_rows(storage);
        self.update_include();
    }

    /// Whether the form is of an SFTP location with a key file that `GVfs`
    /// would mount.
    fn key_file_goes_to_gvfs(&self) -> bool {
        let key = self.key_file.text();
        let key = key.trim();
        cfg!(unix)
            && self.kind() == Kind::Server(Protocol::Sftp)
            && !crate::network::sftp::active()
            && !key.is_empty()
            && lcmd_core::network::ssh_alias::check_key_path(key).is_ok()
    }

    /// Shows or hides the offer of the `Include` line; the first key file
    /// finds out (off the main thread) whether the line is needed.
    fn update_include(&self) {
        let wanted = self.key_file_goes_to_gvfs();
        let offered = wanted && self.include_needed.get() == Some(true);
        self.include_add.set_visible(offered);
        self.include_line.set_visible(offered);
        if !wanted || self.include_checked.replace(true) {
            return;
        }
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let Some(window) = manager.window() else {
            return;
        };
        let dialog = self.dialog.downgrade();
        let manager = Rc::downgrade(&manager);
        glib::spawn_future_local(async move {
            let needed = crate::network::ssh_alias::include_needed(&window).await;
            let form = manager
                .upgrade()
                .and_then(|manager| manager.form.borrow().clone())
                .filter(|form| dialog.upgrade().is_some_and(|dialog| dialog == form.dialog));
            if let Some(form) = form {
                form.include_needed.set(Some(needed));
                form.update_include();
            }
        });
    }

    /// The location being edited as it is saved now (a password or a
    /// certificate can be removed while the form is open).
    fn current(&self) -> Option<NetworkLocation> {
        let existing = self.existing.as_ref()?;
        let window = self.manager.upgrade()?.window()?;
        window
            .config_snapshot()
            .network
            .locations
            .into_iter()
            .find(|location| location.id == existing.id)
    }

    fn forget_trusted_certificate(&self) {
        let (Some(manager), Some(mut location)) = (self.manager.upgrade(), self.current()) else {
            return;
        };
        let Some(window) = manager.window() else {
            return;
        };
        crate::network::ftp::forget(&location);
        location.trusted_certificate = None;
        let mut locations = window.config_snapshot().network.locations;
        if let Some(item) = locations.iter_mut().find(|item| item.id == location.id) {
            *item = location;
        }
        if let Err(message) = window.save_config_setting("network.locations", &locations) {
            self.show_error(&message, None);
            return;
        }
        self.forget_certificate.set_sensitive(false);
        self.certificate.set_subtitle(&gettext("Removed"));
        self.host.grab_focus();
    }

    fn forget_remembered_answers(&self) {
        let (Some(manager), Some(location)) = (self.manager.upgrade(), self.current()) else {
            return;
        };
        let Some(window) = manager.window() else {
            return;
        };
        let mut locations = window.config_snapshot().network.locations;
        if let Some(item) = locations.iter_mut().find(|item| item.id == location.id) {
            item.answers.clear();
        }
        if let Err(message) = window.save_config_setting("network.locations", &locations) {
            self.show_error(&message, None);
            return;
        }
        crate::plugins::places::forget_choices(&location);
        self.forget_answers.set_sensitive(false);
        self.answers.set_subtitle(&gettext("Removed"));
        self.name.grab_focus();
    }

    /// Adds a row for each key of an SFTP location whose passphrase the
    /// keyring holds, with its removal.
    fn show_remembered_passphrases(self: &Rc<Self>) {
        let Some(location) = self.existing.clone().filter(|location| {
            ServerAddress::parse(&location.uri)
                .is_ok_and(|address| address.protocol == Protocol::Sftp)
        }) else {
            return;
        };
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let keys = gio::spawn_blocking(move || keys_of(&location))
                .await
                .unwrap_or_default();
            let keys = crate::network::credentials::remembered_key_passphrases(keys).await;
            let Some(form) = weak.upgrade() else {
                return;
            };
            for key in keys {
                form.add_passphrase_row(key);
            }
        });
    }

    fn add_passphrase_row(self: &Rc<Self>, key: PathBuf) {
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&gettext("Remembered key passphrase"));
        row.set_subtitle(&key.display().to_string());
        row.set_subtitle_lines(0);
        let forget = forget_button(&gettext("Forget the remembered passphrase"));
        row.add_suffix(&forget);
        row.set_visible(self.kind() == Kind::Server(Protocol::Sftp));
        self.login.add(&row);
        self.passphrases.borrow_mut().push(row.clone());
        let weak = Rc::downgrade(self);
        forget.connect_clicked(move |forget| {
            forget.set_sensitive(false);
            let (weak, row, forget, key) = (weak.clone(), row.clone(), forget.clone(), key.clone());
            glib::spawn_future_local(async move {
                let result = crate::network::credentials::forget_key_passphrase(&key).await;
                let Some(form) = weak.upgrade() else {
                    return;
                };
                match result {
                    Ok(()) => {
                        form.show_error("", None);
                        crate::network::sftp::forget_key(&key);
                        row.set_subtitle(&gettext("Removed"));
                        form.host.grab_focus();
                    }
                    Err(message) => {
                        forget.set_sensitive(true);
                        form.show_error(&message, None);
                    }
                }
            });
        });
    }

    fn has_saved_password(&self) -> bool {
        self.existing
            .as_ref()
            .is_some_and(NetworkLocation::has_saved_password)
    }

    fn update_login_rows(&self, storage: CredentialStorage) {
        let stored = self.selected_mode() == CredentialMode::Stored;
        let storage_on = storage != CredentialStorage::Never;
        let cloud = self.is_cloud();
        let plugin = matches!(self.kind(), Kind::Plugin(_) | Kind::Missing);
        if let Some(login) = self.username.ancestor(adw::PreferencesGroup::static_type()) {
            login.set_visible(!plugin);
        }
        if let Some(form) = self.plugin_form() {
            form.show_passwords(stored && storage_on);
        }
        self.username.set_visible(!cloud);
        self.mode.set_visible(!cloud);
        self.cloud.mode.set_visible(cloud);
        self.cloud.update_key_id();
        if !cloud {
            self.cloud.key_id.set_visible(false);
        }
        self.password.set_visible(!cloud && stored && storage_on);
        self.cloud.secret.set_visible(cloud && stored && storage_on);
        self.saved.set_visible(stored && self.has_saved_password());
        // Not in the login group, which a plugin's form hides.
        let off = stored && !storage_on && !plugin;
        self.storage_off.set_visible(off);
        describe_with(&self.mode, off.then_some(&self.storage_off));
        self.username
            .set_sensitive(self.selected_mode() != CredentialMode::Anonymous);
    }

    /// Chooses the key file with the file chooser. In the Flatpak a file
    /// outside the app's reach comes as a document portal path, which `ssh`
    /// (on the host) cannot read: refused with an explanation.
    fn choose_key_file(self: &Rc<Self>, button: &gtk::Button) {
        let chooser = gtk::FileDialog::builder()
            .title(gettext("Choose a key file"))
            .modal(true)
            .build();
        let typed = self.key_file.text();
        let home = lcmd_core::network::ssh::ssh_home();
        let start = if typed.trim().is_empty() {
            home.map(|home| home.join(".ssh"))
        } else {
            home.map(|home| lcmd_core::network::ssh_alias::expand_key_path(typed.trim(), &home))
                .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
        };
        if let Some(folder) = start.filter(|folder| folder.is_dir()) {
            chooser.set_initial_folder(Some(&gio::File::for_path(folder)));
        }
        let parent = self.dialog.root().and_downcast::<gtk::Window>();
        let weak = Rc::downgrade(self);
        let quiet = TooltipAway::of(button);
        chooser.open(parent.as_ref(), None::<&gio::Cancellable>, move |result| {
            drop(quiet);
            let (Some(form), Ok(file)) = (weak.upgrade(), result) else {
                return;
            };
            let Some(path) = file.path() else {
                return;
            };
            form.set_chosen_key(&path);
        });
    }

    /// Puts a chosen key file into the form, or says why it cannot be used.
    pub(crate) fn set_chosen_key(&self, path: &std::path::Path) {
        let text = path.display().to_string();
        match lcmd_core::network::ssh_alias::check_key_path(&text) {
            Ok(()) => {
                self.key_file.set_text(&text);
                self.show_error("", None);
                self.key_file.grab_focus();
            }
            Err(problem) => self.show_error(&problem.message(), Some(&self.key_file)),
        }
    }

    fn show_error(&self, message: &str, row: Option<&adw::EntryRow>) {
        self.error.set_text(message);
        self.error.set_visible(!message.is_empty());
        if let Some(row) = row {
            row.add_css_class("error");
            row.grab_focus();
        } else if !message.is_empty() {
            // The message is below everything else: scroll to it once it has
            // its place.
            self.error.add_tick_callback(|error, _| {
                if error.height() == 0 {
                    return glib::ControlFlow::Continue;
                }
                if let Some(viewport) = error
                    .ancestor(gtk::Viewport::static_type())
                    .and_downcast::<gtk::Viewport>()
                {
                    viewport.scroll_to(error, None);
                }
                glib::ControlFlow::Break
            });
        }
    }

    fn remove_saved_password(self: &Rc<Self>) {
        let (Some(manager), Some(existing)) = (self.manager.upgrade(), self.existing.as_ref())
        else {
            return;
        };
        let Some(window) = manager.window() else {
            return;
        };
        self.remove_saved.set_sensitive(false);
        crate::plugins::places::forget(existing);
        crate::network::ftp::forget(existing);
        let existing = existing.clone();
        let form = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = crate::network::credentials::forget(&window, &existing, Forget::All).await;
            if let Some(form) = form.upgrade() {
                match result {
                    Ok(()) => {
                        form.show_error("", None);
                        form.saved.set_subtitle(&gettext("Removed"));
                        for plugin in &form.plugins {
                            plugin.forget_saved_titles(&crate::plugins::language());
                        }
                        form.password.set_title(&gettext("Password"));
                        form.cloud.secret.set_title(
                            &if form.cloud.provider() == CloudProvider::S3 {
                                gettext("Secret access key")
                            } else {
                                gettext("Account key or SAS token")
                            },
                        );
                    }
                    Err(message) => {
                        form.remove_saved.set_sensitive(true);
                        form.show_error(&message, None);
                    }
                }
            }
            if let Some(manager) = form.upgrade().and_then(|form| form.manager.upgrade()) {
                manager.refresh(None);
            }
        });
    }

    /// The location as entered, or the first problem with the row to mark.
    fn entered_location(&self) -> Result<NetworkLocation, (String, Option<adw::EntryRow>)> {
        if matches!(self.kind(), Kind::Plugin(_) | Kind::Missing) {
            return self.entered_plugin_location();
        }
        if self.is_cloud() {
            let base = match &self.existing {
                Some(existing) => existing.clone(),
                None => NetworkLocation::new("", "")
                    .map_err(|error| (crate::network::credentials::describe(&error), None))?,
            };
            return self.cloud.entered_location(base, &self.name.text());
        }
        let protocol = match self.kind() {
            Kind::Server(protocol) => protocol,
            _ => Protocol::Sftp,
        };
        let port_text = self.port.text().trim().to_owned();
        let port = if port_text.is_empty() {
            None
        } else {
            Some(
                port_text
                    .parse::<u16>()
                    .ok()
                    .filter(|port| *port != 0)
                    .ok_or_else(|| {
                        (UriProblem::InvalidPort.to_string(), Some(self.port.clone()))
                    })?,
            )
        };
        let mut path = self.path.text().trim().to_owned();
        if !path.is_empty() && !path.starts_with('/') {
            path.insert(0, '/');
        }
        let address = ServerAddress {
            protocol,
            host: self.host.text().trim().to_owned(),
            port,
            path,
        };
        address.validate().map_err(|problem| {
            let row = match problem {
                UriProblem::InvalidPort => &self.port,
                UriProblem::InvalidPath => &self.path,
                _ => &self.host,
            };
            (problem.to_string(), Some(row.clone()))
        })?;
        let uri = address.to_uri();
        if !crate::network::valid_uri(&uri) {
            return Err((UriProblem::InvalidHost.to_string(), Some(self.host.clone())));
        }
        let mut location = match &self.existing {
            Some(existing) => existing.clone(),
            None => NetworkLocation::new("", &uri)
                .map_err(|error| (crate::network::credentials::describe(&error), None))?,
        };
        let name = self.name.text().trim().to_owned();
        location.name = if name.is_empty() {
            address.default_name()
        } else {
            name
        };
        location.uri = uri;
        let user = self.username.text().trim().to_owned();
        location.username = (!user.is_empty()).then_some(user);
        if self.key_file.is_visible() {
            let key = self.key_file.text().trim().to_owned();
            if !key.is_empty()
                && let Err(problem) = lcmd_core::network::ssh_alias::check_key_path(&key)
            {
                return Err((problem.message(), Some(self.key_file.clone())));
            }
            location.identities_only = !key.is_empty() && self.identities_only.is_active();
            location.key_file = (!key.is_empty()).then_some(key);
        } else {
            location.key_file = None;
            location.identities_only = false;
        }
        location.credential = self.selected_mode();
        self.enter_ftp_settings(&mut location, protocol);
        location.validate().map_err(|problem| {
            let row = match problem {
                LocationProblem::MissingName => Some(self.name.clone()),
                LocationProblem::InvalidUsername => Some(self.username.clone()),
                LocationProblem::Uri(_) => Some(self.host.clone()),
            };
            (problem.to_string(), row)
        })?;
        Ok(location)
    }

    /// The settings of the built-in FTP client: the encoding of names, and
    /// the certificate, which holds for one host and port only.
    fn enter_ftp_settings(&self, location: &mut NetworkLocation, protocol: Protocol) {
        let ftp = matches!(protocol, Protocol::Ftp | Protocol::Ftps | Protocol::Ftpis);
        if !ftp {
            location.name_encoding = None;
        } else if self.advanced.is_visible() {
            location.name_encoding = (self.encoding.selected() as usize)
                .checked_sub(1)
                .and_then(|index| NAME_ENCODINGS.get(index))
                .map(|(value, _)| (*value).to_owned());
        }
        let server = |uri: &str| {
            lcmd_ftp::FtpUri::parse(uri)
                .filter(|uri| uri.key.security.is_encrypted())
                .map(|uri| {
                    (
                        uri.key.host.clone(),
                        uri.key.port_or_default(),
                        uri.key.security,
                    )
                })
        };
        location.trusted_certificate = self.current().and_then(|saved| {
            saved
                .trusted_certificate
                .filter(|_| server(&saved.uri) == server(&location.uri))
        });
    }

    fn entered_plugin_location(&self) -> Result<NetworkLocation, (String, Option<adw::EntryRow>)> {
        let form = self.plugin_form();
        let mut location = if let Some(existing) = &self.existing {
            existing.clone()
        } else {
            let system = &form.ok_or_else(|| (String::new(), None))?.system;
            let uri =
                lcmd_core::plugins::PluginPlace::root(&system.plugin, &system.spec.scheme, None)
                    .to_uri();
            NetworkLocation::new("", &uri)
                .map_err(|error| (crate::network::credentials::describe(&error), None))?
        };
        let name = self.name.text().trim().to_owned();
        location.name = match (name.is_empty(), form) {
            (false, _) => name,
            (true, Some(form)) => lcmd_core::plugins::clean_text(&form.system.label),
            (true, None) => location.display_name(),
        };
        if let Some(form) = form {
            location.settings = form.settings(&crate::plugins::language())?;
            location.credential = self.selected_mode();
        }
        location.validate().map_err(|problem| {
            let row = matches!(problem, LocationProblem::MissingName).then(|| self.name.clone());
            (problem.to_string(), row)
        })?;
        Ok(location)
    }

    /// Whether the line is needed, once that was found out.
    #[cfg(test)]
    pub(crate) fn include_needed(&self) -> Option<bool> {
        self.include_needed.get()
    }

    /// Adds the `Include` line for the saved `location` when the shown offer
    /// is switched on, and only then.
    fn add_include_line(&self, window: &LcmdWindow, location: &NetworkLocation) {
        // The row's own visibility: whether the offer is shown in the form.
        if !(self.include_add.get_visible() && self.include_add.is_active()) {
            return;
        }
        let (window, location) = (window.clone(), location.clone());
        glib::spawn_future_local(async move {
            crate::network::ssh_alias::include_for_saved(&window, &location).await;
        });
    }

    /// Gives `location` those of the passwords with a key of `saved` that still
    /// count. Passwords a plugin asked for with a key of its own go when the
    /// settings change, as they may be for another server; those of the form's
    /// fields (their slots go into `spare`) stay. Returns the location to
    /// forget the others of.
    fn keep_keyed_passwords(
        &self,
        location: &mut NetworkLocation,
        saved: &NetworkLocation,
        spare: &mut BTreeSet<String>,
    ) -> Option<NetworkLocation> {
        let same = self.plugin_form().map_or_else(
            || saved.settings == location.settings,
            |form| form.same_place(&saved.settings, &location.settings),
        );
        location.keyed_passwords.clone_from(&saved.keyed_passwords);
        if same && saved.uri == location.uri {
            return None;
        }
        if let Some(form) = self.plugin_form().filter(|_| saved.uri == location.uri) {
            *spare = form.password_slots(location);
        }
        location
            .keyed_passwords
            .retain(|slot, _| spare.contains(slot));
        Some(saved.clone()).filter(|saved| {
            saved
                .keyed_passwords
                .keys()
                .any(|slot| !spare.contains(slot))
        })
    }

    /// The typed passwords to keep, when the location remembers them.
    fn typed_secrets(
        &self,
        location: &NetworkLocation,
        storage: CredentialStorage,
    ) -> Vec<(Option<String>, Secret)> {
        if location.credential != CredentialMode::Stored || storage == CredentialStorage::Never {
            return Vec::new();
        }
        if let Some(form) = self.plugin_form() {
            return form.typed_passwords();
        }
        let typed = self.secret_row().text();
        (!typed.is_empty())
            .then(|| (None, Secret::new(typed.as_str())))
            .into_iter()
            .collect()
    }

    /// Saves the location, then (off the main loop) its password.
    pub(crate) fn submit(self: &Rc<Self>) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let Some(window) = manager.window() else {
            return;
        };
        let mut location = match self.entered_location() {
            Ok(location) => location,
            Err((message, row)) => {
                self.show_error(&message, row.as_ref());
                return;
            }
        };
        self.show_error("", None);
        let storage = window.config_snapshot().network.credential_storage;
        // Each with its key; only the fields of a plugin have keys.
        let new_secrets = self.typed_secrets(&location, storage);
        self.password.set_text("");
        self.cloud.secret.set_text("");
        for form in &self.plugins {
            form.clear_passwords();
        }
        crate::plugins::places::forget(&location);
        crate::plugins::places::forget_fault(&location.id);
        let saved = self.current();
        // As it was, when the passwords for keys of the plugin are of no use now:
        // they may be for another server.
        let mut stale = None;
        let mut spare = BTreeSet::new();
        if let Some(saved) = &saved {
            // Not those of when the form opened: the password may be removed.
            location.secret.clone_from(&saved.secret);
            location.in_keyring = saved.in_keyring;
            location.answers.clone_from(&saved.answers);
            stale = self.keep_keyed_passwords(&mut location, saved, &mut spare);
            // The built-in FTP client connects anew when its login changed.
            if !new_secrets.is_empty()
                || saved.uri != location.uri
                || saved.username != location.username
                || saved.credential != location.credential
                || saved.name_encoding != location.name_encoding
                || saved.trusted_certificate != location.trusted_certificate
            {
                crate::network::ftp::forget(saved);
                crate::network::ftp::forget(&location);
            }
        }
        // A password is only kept while the location remembers it.
        let forget_old = location.credential != CredentialMode::Stored
            && saved
                .as_ref()
                .is_some_and(NetworkLocation::has_saved_password);

        let mut locations = window.config_snapshot().network.locations;
        match locations.iter_mut().find(|item| item.id == location.id) {
            Some(item) => *item = location.clone(),
            None => locations.push(location.clone()),
        }
        if let Err(message) = window.save_config_setting("network.locations", &locations) {
            self.show_error(&message, None);
            return;
        }
        manager.refresh(Some(&location.id));
        self.add_include_line(&window, &location);
        self.dialog.close();
        if new_secrets.is_empty() && !forget_old && stale.is_none() {
            return;
        }
        let old = stale.or(saved.filter(|_| forget_old));
        let manager = Rc::downgrade(&manager);
        let change = PasswordChange {
            id: location.id,
            old,
            forget_old,
            spare,
            new: new_secrets,
        };
        glib::spawn_future_local(async move {
            let id = change.id.clone();
            change.apply(&window).await;
            if let Some(manager) = manager.upgrade() {
                manager.refresh(Some(&id));
            }
        });
    }
}
