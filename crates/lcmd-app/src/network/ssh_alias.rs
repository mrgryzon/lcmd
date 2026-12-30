//! The key file of a saved SFTP location, from the app's side: lcmd's
//! generated `ssh_config` file, the offer (in the location form) and the
//! one-time question (at login) before `Include` goes into `~/.ssh/config`, and the real host shown wherever an alias would
//! appear (panels, address bar, tabs, history, bookmarks, mounts). The
//! logic is in `lcmd_core::network::ssh_alias`.

use std::sync::{Mutex, MutexGuard, PoisonError};

use gtk::prelude::*;
use lcmd_core::Location;
use lcmd_core::network::NetworkLocation;
use lcmd_core::network::ssh::{self as core_ssh, SshTarget};
use lcmd_core::network::ssh_alias::{self as core_alias, SshAlias};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill, gettext};
use crate::network::MountFailure;
use crate::window::LcmdWindow;

/// Takes the aliases of `locations` (at start-up and whenever the saved
/// locations change) as the core registry, which the session and bookmarks
/// use to save real hosts. None while the built-in SFTP client serves
/// `sftp://`: it reads a location's key file itself, and an alias names a
/// host only OpenSSH's configuration knows.
pub(crate) fn set_locations(locations: &[NetworkLocation]) {
    if crate::network::sftp::active() {
        core_alias::set_registry(&[]);
    } else {
        core_alias::set_registry(locations);
    }
}

/// `text` with every alias replaced by its real host.
pub(crate) fn shown(text: &str) -> String {
    // A place of a plugin is shown with the name of its connection.
    if let Some(shown) = crate::plugins::places::shown(text) {
        return shown;
    }
    core_alias::shown_text(text, &core_alias::registry()).into_owned()
}

/// The text of `location` as lcmd shows it (an alias replaced).
pub(crate) fn shown_location(location: &Location) -> String {
    match location {
        Location::Remote { uri } => shown(uri),
        other => {
            let text = other.to_string();
            crate::plugins::places::shown(&text).unwrap_or(text)
        }
    }
}

/// The alias URI of a typed real address of a location with a key file.
pub(crate) fn aliased(uri: &str) -> Option<String> {
    core_alias::aliased_uri(uri, &core_alias::registry())
}

/// The saved location whose alias `uri` uses, if any.
pub(crate) fn location_of(locations: &[NetworkLocation], uri: &str) -> Option<NetworkLocation> {
    let aliases = core_alias::aliases(locations);
    let alias = core_alias::alias_of_uri(uri, &aliases)?;
    locations
        .iter()
        .find(|location| core_alias::alias_host(&location.id) == alias.alias)
        .cloned()
}

/// One writer of lcmd's `ssh_config` file at a time: the check of the location
/// form writes it for a moment and puts it back.
fn file_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Writes lcmd's `ssh_config` file for `locations`, or removes it when no
/// location has a key file (call off the main thread).
fn write_config(locations: &[NetworkLocation]) -> Result<(), String> {
    let _lock = file_lock();
    write_config_locked(locations)
}

fn write_config_locked(locations: &[NetworkLocation]) -> Result<(), String> {
    let Some(home) = core_ssh::ssh_home() else {
        return Err(gettext("The home folder is unknown."));
    };
    let aliases = core_alias::aliases(locations);
    let path = core_alias::generated_config_path(&home);
    // Without blocks it is kept while it exists: ~/.ssh/config may include it.
    if aliases.is_empty() && !path.exists() {
        return Ok(());
    }
    let result = core_alias::write_generated_config(&home, &core_alias::generated_config(&aliases));
    result.map(|_| ()).map_err(|error| {
        // Translators: {path} is a file name, {error} the reason.
        gettext("The SSH settings file {path} cannot be written: {error}").fill(&[
            ("path", &path.display().to_string()),
            ("error", &error.to_string()),
        ])
    })
}

/// Updates the shown hosts and lcmd's `ssh_config` file after the saved
/// locations changed.
pub(crate) fn locations_changed(window: &LcmdWindow) {
    let locations = window.config_snapshot().network.locations;
    set_locations(&locations);
    if !cfg!(unix) {
        return;
    }
    let window = window.downgrade();
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || write_config(&locations)).await;
        if let (Ok(Err(message)), Some(window)) = (result, window.upgrade()) {
            window.show_setting_error(&message);
        }
    });
}

/// Whether `ssh` reads lcmd's block for `alias` (call off the main thread).
fn alias_active(alias: &SshAlias) -> bool {
    let target = SshTarget {
        host: alias.alias.clone(),
        port: None,
        user: None,
    };
    core_ssh::effective_config(&target)
        .is_some_and(|config| core_alias::alias_active(alias, &config))
}

/// Gets an SFTP location with a key file ready to mount: lcmd's
/// `ssh_config` file written and read by `ssh`. When `~/.ssh/config` does not
/// include it yet, asks over `parent` before adding the line; nothing changes
/// when the user refuses (the mount then fails with that explanation).
pub(crate) async fn prepare(
    window: &LcmdWindow,
    parent: &gtk::Widget,
    location: &NetworkLocation,
) -> Result<(), MountFailure> {
    let Some(alias) = SshAlias::for_location(location) else {
        return Ok(());
    };
    let mut locations = window.config_snapshot().network.locations;
    match locations.iter_mut().find(|saved| saved.id == location.id) {
        Some(saved) => *saved = location.clone(),
        None => locations.push(location.clone()),
    }
    set_locations(&locations);
    let checked = alias.clone();
    let active = gio::spawn_blocking(move || {
        let _lock = file_lock();
        write_config_locked(&locations)?;
        Ok::<_, String>(alias_active(&checked))
    })
    .await
    .unwrap_or_else(|_| Err(gettext("The SSH settings could not be checked.")))
    .map_err(MountFailure::Failed)?;
    if active {
        return Ok(());
    }
    if !ask_include(parent, &location.display_name()).await {
        let text = gettext(
            "The key file was not used: SSH reads lcmd's settings only when ~/.ssh/config \
             includes them, and that file was not changed.",
        );
        // Translators: {name} is a location name, {message} the reason.
        window.show_setting_error(
            &gettext("{name}: {message}")
                .fill(&[("name", &location.display_name()), ("message", &text)]),
        );
        return Err(MountFailure::Explained(text));
    }
    add_include(alias).await.map_err(MountFailure::Failed)
}

/// Puts the `Include` line into `~/.ssh/config` (only after the user chose
/// that) and checks that `ssh` then reads the block of `alias`.
async fn add_include(alias: SshAlias) -> Result<(), String> {
    let added = gio::spawn_blocking(move || {
        let home = core_ssh::ssh_home().ok_or_else(|| std::io::Error::other("no home"))?;
        core_alias::add_include(&home)?;
        let _lock = file_lock();
        Ok::<_, std::io::Error>(alias_active(&alias))
    })
    .await;
    match added {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(gettext(
            "SSH still does not read lcmd's settings: check that the Include line is at the \
             top of ~/.ssh/config.",
        )),
        // Translators: {error} is the reason.
        Ok(Err(error)) => Err(gettext("~/.ssh/config cannot be changed: {error}")
            .fill(&[("error", &error.to_string())])),
        Err(_) => Err(gettext("The SSH settings could not be checked.")),
    }
}

/// Whether the location form offers the `Include` line: `ssh` answers and
/// does not read lcmd's file. When that cannot be found out, nothing is
/// offered; the login then asks, as it does without the form.
pub(crate) async fn include_needed(window: &LcmdWindow) -> bool {
    let locations = window.config_snapshot().network.locations;
    gio::spawn_blocking(move || {
        let home = core_ssh::ssh_home()?;
        let _lock = file_lock();
        core_alias::with_probe(&home, &core_alias::aliases(&locations), |probe| {
            let target = SshTarget {
                host: probe.alias.clone(),
                port: None,
                user: None,
            };
            core_ssh::effective_config(&target)
                .map(|config| !core_alias::alias_active(probe, &config))
        })
        .ok()?
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(false)
}

/// Adds the `Include` line for the saved `location`, as chosen in its form.
/// A failure is said; the location stays saved.
pub(crate) async fn include_for_saved(window: &LcmdWindow, location: &NetworkLocation) {
    let Some(alias) = SshAlias::for_location(location) else {
        return;
    };
    let locations = window.config_snapshot().network.locations;
    let written = gio::spawn_blocking(move || write_config(&locations))
        .await
        .unwrap_or_else(|_| Err(gettext("The SSH settings could not be checked.")));
    let result = match written {
        Ok(()) => add_include(alias).await,
        Err(message) => Err(message),
    };
    if let Err(message) = result {
        // Translators: {name} is a location name, {message} the reason.
        window.show_setting_error(
            &gettext("{name}: {message}")
                .fill(&[("name", &location.display_name()), ("message", &message)]),
        );
    }
}

/// Asks before the `Include` line goes into `~/.ssh/config`.
async fn ask_include(parent: &gtk::Widget, name: &str) -> bool {
    let (sender, receiver) = async_channel::bounded(1);
    let dialog = include_dialog(name);
    dialog.connect_response(None, move |_, response| {
        let _ = sender.try_send(response == "add");
    });
    dialog.present(Some(parent));
    receiver.recv().await.unwrap_or(false)
}

/// The question before adding the `Include` line.
pub(crate) fn include_dialog(name: &str) -> QuestionDialog {
    // Translators: {name} is a location name.
    let body = gettext(
        "SSH reads its settings only from ~/.ssh/config. To log in to {name} with its key \
         file, lcmd adds the line below at the top of that file. SSH then also reads \
         ~/.ssh/config.d/lcmd, where lcmd keeps the settings of your locations with a key \
         file (host names starting with “lcmd-”); nothing else changes. A copy of the old \
         file is kept as ~/.ssh/config.lcmd-backup.",
    )
    .fill(&[("name", &name)]);
    let dialog = QuestionDialog::new(Some(&gettext("Let SSH read lcmd's settings?")), Some(&body));
    let line = gtk::Label::new(Some(core_alias::INCLUDE_LINE));
    line.set_xalign(0.0);
    line.set_selectable(true);
    line.set_wrap(true);
    line.set_wrap_mode(gtk::pango::WrapMode::Char);
    line.add_css_class("monospace");
    line.update_property(&[gtk::accessible::Property::Label(&gettext(
        "The line to add",
    ))]);
    dialog.set_extra_child(Some(&line));
    dialog.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("add", &gettext("Add the line")),
    ]);
    dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
    // The file is the user's: Enter and Escape change nothing.
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog
}

/// The rows of the location form for the `Include` line: the offer to add it
/// on saving (a switch, off) with the reason, and the line itself. Hidden
/// until the line is needed.
pub(crate) fn include_rows() -> (adw::SwitchRow, adw::ActionRow) {
    let add = adw::SwitchRow::builder()
        .title(gettext("Add a line to ~/.ssh/config when saving"))
        .subtitle(gettext(
            "SSH uses this key file only when that file includes lcmd's settings, with the \
             line below at its top. A copy of the old file is kept as \
             ~/.ssh/config.lcmd-backup.",
        ))
        .visible(false)
        .build();
    add.set_subtitle_lines(0);
    let line = adw::ActionRow::new();
    line.set_use_markup(false);
    line.set_title(core_alias::INCLUDE_LINE);
    line.set_title_lines(0);
    line.set_title_selectable(true);
    // Tab stops at the line itself, which can be copied, not at its row too.
    line.set_focusable(false);
    line.add_css_class("monospace");
    line.set_visible(false);
    (add, line)
}
