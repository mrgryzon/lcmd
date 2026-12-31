//! Saved passwords of network locations, from the app's side.
//!
//! The keyring is detected once, on a worker thread, the first time a
//! password is needed: where there is no Secret Service (or secret portal),
//! passwords go to the settings file instead (encrypted, see
//! `lcmd_core::network::encrypted`). Detecting asks the user nothing; a
//! keyring that does not exist yet is created when the first password is
//! saved. One that does not answer within `lcmd_gio::keyring::PROBE_TIMEOUT`
//! is asked again the next time. Keyring calls always run on worker threads;
//! the GTK main loop only awaits them.
//!
//! Secrets are only ever passed along: never logged, shown, or put in an
//! error message.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use lcmd_core::PluginPasswords;
use lcmd_core::network::{
    Backend, CredentialError, CredentialMode, CredentialStore, EncryptedSettingsStore, Lookup,
    NetworkLocation, Secret, credential_key_path, forget_keyed, forget_secret, lookup_password,
    lookup_secret, plugin_passwords, store_secret,
};
use lcmd_gio::keyring::KeyringStore;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

pub(crate) mod settings;

/// Set by [`disable_keyring`], for the lookups of other threads.
static NO_KEYRING: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
enum KeyringState {
    Unknown,
    Available(KeyringStore),
    /// None is there, or it failed.
    Unavailable,
}

thread_local! {
    static KEYRING: RefCell<KeyringState> = const { RefCell::new(KeyringState::Unknown) };
    static CONFIG_DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Stands in for a system that has no keyring at all (Windows).
    static TEST_NO_SYSTEM_KEYRING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Makes [`keyring_possible`] answer as on a system without a keyring.
#[cfg(test)]
pub fn set_no_system_keyring(none: bool) {
    TEST_NO_SYSTEM_KEYRING.set(none);
}

/// Whether passwords can go to a keyring here: not on a system that has none,
/// and not in portable mode, as a system keyring is not portable and the stick
/// must not leave passwords in the host's keyring.
pub fn keyring_possible() -> bool {
    #[cfg(test)]
    if TEST_NO_SYSTEM_KEYRING.get() {
        return false;
    }
    lcmd_gio::keyring::possible() && !lcmd_core::portable::is_active()
}

#[cfg(test)]
thread_local! {
    /// Stands in for the keyring's SSH key passphrases in GUI tests.
    static TEST_KEY_STORE: RefCell<Option<lcmd_core::network::MemoryCredentialStore>> =
        const { RefCell::new(None) };
}

/// Keeps SSH key passphrases in memory instead of the keyring (GUI tests).
#[cfg(test)]
pub fn use_test_key_store() {
    TEST_KEY_STORE.set(Some(lcmd_core::network::MemoryCredentialStore::default()));
}

/// The passphrase the test store holds for `key`.
#[cfg(test)]
pub fn test_key_passphrase(key: &Path) -> Option<Secret> {
    TEST_KEY_STORE.with_borrow(|store| {
        store.as_ref().and_then(|store| {
            store
                .get(&lcmd_core::network::ssh::key_passphrase_id(key))
                .ok()
                .flatten()
        })
    })
}

/// The config directory given with `--config-dir`: the key file then lives
/// there (like the session file), so isolated runs never share a key.
pub fn set_config_dir(directory: Option<PathBuf>) {
    CONFIG_DIR.set(directory);
}

/// Never use a keyring in this process (GUI tests force the encrypted
/// backend this way).
#[cfg(test)]
pub fn disable_keyring() {
    KEYRING.set(KeyringState::Unavailable);
    NO_KEYRING.store(true, Ordering::Relaxed);
}

/// The file of the key for passwords saved in the settings.
pub fn key_path() -> PathBuf {
    CONFIG_DIR
        .with_borrow(|directory| credential_key_path(directory.as_deref()))
        .unwrap_or_else(|| glib::user_data_dir().join("lcmd").join("credentials.key"))
}

/// The keyring, detecting it on a worker thread the first time.
async fn keyring() -> Option<KeyringStore> {
    if !keyring_possible() {
        return None;
    }
    match KEYRING.with_borrow(Clone::clone) {
        KeyringState::Available(store) => return Some(store),
        KeyringState::Unavailable => return None,
        KeyringState::Unknown => {}
    }
    let probe =
        gio::spawn_blocking(|| KeyringStore::connect(lcmd_gio::keyring::PROBE_TIMEOUT)).await;
    let state = match probe {
        Ok(Ok(store)) => KeyringState::Available(store),
        // Not remembered: it may only have been busy starting.
        Ok(Err(CredentialError::Timeout)) => KeyringState::Unknown,
        _ => KeyringState::Unavailable,
    };
    // A concurrent probe may have finished first; either answer is fine.
    KEYRING.with_borrow_mut(|current| {
        if matches!(current, KeyringState::Unknown) {
            *current = state;
        }
        match current {
            KeyringState::Available(store) => Some(store.clone()),
            _ => None,
        }
    })
}

/// Looks up the password of `location`: keyring first, then the settings.
pub async fn lookup(location: &NetworkLocation) -> Lookup {
    let keyring = keyring().await;
    let settings = EncryptedSettingsStore::new(key_path(), std::slice::from_ref(location));
    let id = location.id.clone();
    gio::spawn_blocking(move || {
        lookup_secret(
            keyring.as_ref().map(|store| store as &dyn CredentialStore),
            &settings,
            &id,
        )
    })
    .await
    .unwrap_or(Lookup::Missing)
}

/// [`lookup`] for a thread that may wait (a plugin asks for a password on
/// one, perhaps for one of several by `key`); `key_path` is [`key_path`] of the
/// main thread.
pub fn lookup_blocking(location: &NetworkLocation, key: Option<&str>, key_path: PathBuf) -> Lookup {
    let keyring = keyring_blocking();
    let settings = EncryptedSettingsStore::new(key_path, std::slice::from_ref(location));
    lookup_password(
        keyring.as_ref().map(|store| store as &dyn CredentialStore),
        &settings,
        location,
        key,
    )
}

/// The keyring, for a thread that may wait.
fn keyring_blocking() -> Option<KeyringStore> {
    (!lcmd_core::portable::is_active() && !NO_KEYRING.load(Ordering::Relaxed))
        .then(|| KeyringStore::connect(lcmd_gio::keyring::PROBE_TIMEOUT).ok())
        .flatten()
}

/// The password of the setting `key` of `plugin`, for a thread that may wait.
pub fn lookup_setting_blocking(
    saved: &PluginPasswords,
    plugin: &str,
    key: &str,
    key_path: PathBuf,
) -> Lookup {
    if !saved.keys(plugin).any(|saved| saved == key) {
        return Lookup::Missing;
    }
    let keyring = keyring_blocking();
    plugin_passwords::lookup(
        keyring.as_ref().map(|store| store as &dyn CredentialStore),
        key_path,
        saved,
        plugin,
        key,
    )
}

/// Saves `secret` for the saved location `id` where the setting says and
/// records where it went in the location's entry. The location must already
/// be in the configuration.
pub async fn save(window: &LcmdWindow, id: &str, secret: Secret) -> Result<Backend, String> {
    save_for(window, id, None, secret).await
}

/// [`save`], for the password a plugin asks for with `key`.
pub async fn save_for(
    window: &LcmdWindow,
    id: &str,
    key: Option<&str>,
    secret: Secret,
) -> Result<Backend, String> {
    let config = window.config_snapshot();
    let storage = config.network.credential_storage;
    let Some(location) = config.network.locations.iter().find(|item| item.id == id) else {
        return Err(gettext("The location no longer exists."));
    };
    let name = location.display_name();
    let (uri, fields) = (location.uri.clone(), location.settings.clone());
    let Some(credential) = location.credential_id(key) else {
        return Err(gettext("Too many passwords are saved for this location."));
    };
    let keyring = match storage {
        lcmd_core::network::CredentialStorage::Never => None,
        _ => keyring().await,
    };
    let mut settings = EncryptedSettingsStore::new(key_path(), &config.network.locations);
    let worker_id = credential.clone();
    let label = name.clone();
    let worker_keyring = keyring.clone();
    let (result, settings) = gio::spawn_blocking(move || {
        let mut keyring = worker_keyring;
        let result = store_secret(
            storage,
            keyring
                .as_mut()
                .map(|store| store as &mut dyn CredentialStore),
            &mut settings,
            &worker_id,
            &label,
            &secret,
        );
        (result, settings)
    })
    .await
    .map_err(|_| gettext("Saving the password failed."))?;
    let backend = result.map_err(|error| describe(&error))?;
    let mut locations = window.config_snapshot().network.locations;
    // Meanwhile the location may have been deleted, or lead to another server.
    let kept = locations.iter_mut().find(|item| {
        item.id == id && (key.is_none() || (&item.uri, &item.settings) == (&uri, &fields))
    });
    // "Automatic" did not end up in a keyring (none answers, or it refused):
    // say where the password is instead. Where there can be none, the settings
    // file is the normal place, as Preferences says.
    let in_settings = storage == lcmd_core::network::CredentialStorage::Automatic
        && backend == Backend::EncryptedSettings
        && keyring_possible();
    let result = match kept {
        Some(location) => {
            settings.apply_to(std::slice::from_mut(location));
            location.note_password(&credential, backend);
            window.save_config_setting("network.locations", &locations)
        }
        None => Err(gettext("The location no longer exists.")),
    };
    if result.is_err()
        && key.is_some()
        && let Some(mut keyring) = keyring
    {
        // Nothing would list it, so nothing could remove it later.
        let _ = gio::spawn_blocking(move || keyring.delete(&credential)).await;
    }
    if result.is_ok() && in_settings {
        say_saved_in_settings(window, id, &name);
    }
    result.map(|()| backend)
}

thread_local! {
    /// The location the notice about the settings file is shown for.
    static NOTICE: RefCell<Option<(String, glib::WeakRef<QuestionDialog>)>> =
        const { RefCell::new(None) };
}

/// Says that the keyring did not take the password of the location `id`, which
/// is saved in the settings file, and offers to forget it. One notice per
/// location, however many of its passwords were saved that way.
fn say_saved_in_settings(window: &LcmdWindow, id: &str, name: &str) {
    let shown = NOTICE.with_borrow(|notice| {
        notice.as_ref().is_some_and(|(of, dialog)| {
            of == id && dialog.upgrade().is_some_and(|dialog| dialog.is_mapped())
        })
    });
    if shown {
        return;
    }
    let dialog = QuestionDialog::new(
        Some(&gettext("Password saved in the settings file")),
        // Translators: {name} is the name of a server or cloud storage.
        Some(
            &gettext(
                "The keyring did not save the password of {name}. It was saved \
                 encrypted in lcmd’s settings file instead.",
            )
            .fill(&[("name", &name)]),
        ),
    );
    dialog.set_widget_name("password-in-settings");
    dialog.add_responses(&[
        ("forget", &gettext("Forget password")),
        ("keep", &gettext("Keep")),
    ]);
    dialog.set_response_appearance("keep", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("keep"));
    dialog.set_close_response("keep");
    let weak = window.downgrade();
    let id = id.to_owned();
    let location = id.clone();
    dialog.connect_response(None, move |_, response| {
        if response != "forget" {
            return;
        }
        let Some(window) = weak.upgrade() else {
            return;
        };
        let id = location.clone();
        glib::spawn_future_local(async move {
            if let Err(message) = forget_in_settings(&window, &id).await {
                window.show_setting_error(&message);
            }
            // The notice may be over an open list, which names the place.
            crate::network::net_locations::refresh_open();
        });
    });
    NOTICE.set(Some((id, dialog.downgrade())));
    // Over what the user is looking at, such as the Network locations window.
    let parent = window
        .application()
        .and_then(|application| application.active_window())
        .unwrap_or_else(|| window.clone().upcast());
    dialog.present(Some(&parent));
}

/// Removes what of the location `id` is saved in the settings file, which is
/// not to ask the keyring again; the location asks for the password again.
async fn forget_in_settings(window: &LcmdWindow, id: &str) -> Result<(), String> {
    let config = window.config_snapshot();
    let Some(location) = config.network.locations.iter().find(|item| item.id == id) else {
        return Ok(());
    };
    forget_in(window, location, Forget::All, &BTreeSet::new(), None).await?;
    let mut locations = window.config_snapshot().network.locations;
    if let Some(location) = locations.iter_mut().find(|item| item.id == id)
        && location.credential == CredentialMode::Stored
        && !location.has_own_password()
    {
        location.credential = CredentialMode::Ask;
        window.save_config_setting("network.locations", &locations)?;
    }
    Ok(())
}

/// Which passwords [`forget`] removes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Forget {
    All,
    /// Those a plugin asks for with a key.
    Keyed,
}

/// Removes the saved passwords of `location` from both backends and marks
/// the location as having none. A location that no longer exists only loses
/// its keyring items: those `location`, as it was, lists.
pub async fn forget(
    window: &LcmdWindow,
    location: &NetworkLocation,
    which: Forget,
) -> Result<(), String> {
    let keyring = keyring().await;
    forget_in(window, location, which, &BTreeSet::new(), keyring).await
}

/// Removes the saved passwords with a key of `location`, but those in the slots
/// `spare`.
pub async fn forget_keyed_except(
    window: &LcmdWindow,
    location: &NetworkLocation,
    spare: &BTreeSet<String>,
) -> Result<(), String> {
    let keyring = keyring().await;
    forget_in(window, location, Forget::Keyed, spare, keyring).await
}

/// [`forget`] with the keyring to remove from (`None`: the settings only).
async fn forget_in(
    window: &LcmdWindow,
    location: &NetworkLocation,
    which: Forget,
    spare: &BTreeSet<String>,
    keyring: Option<KeyringStore>,
) -> Result<(), String> {
    let id = location.id.as_str();
    let config = window.config_snapshot();
    let mut settings = EncryptedSettingsStore::new(key_path(), &config.network.locations);
    let mut slots = location.keyed_passwords.clone();
    if let Some(current) = config.network.locations.iter().find(|item| item.id == id) {
        slots.extend(current.keyed_passwords.clone());
    }
    slots.retain(|slot, _| !spare.contains(slot));
    let asked = slots.clone();
    let worker_id = id.to_owned();
    let (result, settings, left) = gio::spawn_blocking(move || {
        let mut keyring = keyring;
        let mut keyring = keyring
            .as_mut()
            .map(|store| store as &mut dyn CredentialStore);
        let keyed = forget_keyed(
            keyring.as_mut().map(|store| &mut **store as _),
            &mut settings,
            &worker_id,
            &mut slots,
        );
        let own = match which {
            Forget::All => forget_secret(keyring, &mut settings, &worker_id),
            Forget::Keyed => Ok(()),
        };
        // Without a keyring, what only it holds stays, as asked.
        let result = match own.and(keyed) {
            Err(CredentialError::Unavailable) => Ok(()),
            other => other,
        };
        (result, settings, slots)
    })
    .await
    .map_err(|_| gettext("Removing the password failed."))?;
    let mut locations = window.config_snapshot().network.locations;
    let known = locations.iter().any(|item| item.id == id);
    if known {
        settings.apply_to(&mut locations);
        if let Some(location) = locations.iter_mut().find(|item| item.id == id) {
            if which == Forget::All {
                location.in_keyring = false;
            }
            // Those the keyring did not give up can be removed another time.
            location
                .keyed_passwords
                .retain(|slot, _| left.contains_key(slot) || !asked.contains_key(slot));
        }
        window.save_config_setting("network.locations", &locations)?;
    }
    result.map_err(|error| describe(&error))
}

/// Whether a key passphrase can be remembered: only in the keyring (one item
/// per key file), and not when saving passwords is turned off.
pub async fn key_store_available(window: &LcmdWindow) -> bool {
    if window.config_snapshot().network.credential_storage
        != lcmd_core::network::CredentialStorage::Automatic
    {
        return false;
    }
    #[cfg(test)]
    if TEST_KEY_STORE.with_borrow(Option::is_some) {
        return true;
    }
    keyring().await.is_some()
}

/// The remembered passphrase of the SSH key file `key`, if any.
pub async fn lookup_key_passphrase(key: &Path) -> Option<Secret> {
    let id = lcmd_core::network::ssh::key_passphrase_id(key);
    #[cfg(test)]
    if TEST_KEY_STORE.with_borrow(Option::is_some) {
        return TEST_KEY_STORE.with_borrow(|store| {
            store
                .as_ref()
                .and_then(|store| store.get(&id).ok().flatten())
        });
    }
    let keyring = keyring().await?;
    gio::spawn_blocking(move || keyring.get(&id).ok().flatten())
        .await
        .ok()
        .flatten()
}

/// Remembers the passphrase of the SSH key file `key` in the keyring.
pub async fn save_key_passphrase(
    window: &LcmdWindow,
    key: &Path,
    secret: Secret,
) -> Result<(), String> {
    if !key_store_available(window).await {
        return Err(gettext("No keyring is available."));
    }
    let id = lcmd_core::network::ssh::key_passphrase_id(key);
    let label =
        lcmd_core::network::keyring_label(&lcmd_core::network::ssh::key_passphrase_label(key));
    #[cfg(test)]
    if TEST_KEY_STORE.with_borrow(Option::is_some) {
        return TEST_KEY_STORE.with_borrow_mut(|store| {
            store
                .as_mut()
                .map_or(Ok(()), |store| store.set(&id, &label, &secret))
                .map_err(|error| describe(&error))
        });
    }
    let Some(mut keyring) = keyring().await else {
        return Err(gettext("No keyring is available."));
    };
    gio::spawn_blocking(move || keyring.set(&id, &label, &secret))
        .await
        .map_err(|_| gettext("Saving the password failed."))?
        .map_err(|error| describe(&error))
}

/// Those of the key files `keys` whose passphrase is remembered. Reads no
/// passphrase.
pub async fn remembered_key_passphrases(keys: Vec<PathBuf>) -> Vec<PathBuf> {
    #[cfg(test)]
    if TEST_KEY_STORE.with_borrow(Option::is_some) {
        return keys
            .into_iter()
            .filter(|key| test_key_passphrase(key).is_some())
            .collect();
    }
    let Some(keyring) = keyring().await else {
        return Vec::new();
    };
    gio::spawn_blocking(move || {
        keys.into_iter()
            .filter(|key| {
                let id = lcmd_core::network::ssh::key_passphrase_id(key);
                keyring.contains(&id).unwrap_or(false)
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// Removes the remembered passphrase of the SSH key file `key`.
pub async fn forget_key_passphrase(key: &Path) -> Result<(), String> {
    let id = lcmd_core::network::ssh::key_passphrase_id(key);
    #[cfg(test)]
    if TEST_KEY_STORE.with_borrow(Option::is_some) {
        return TEST_KEY_STORE.with_borrow_mut(|store| {
            store
                .as_mut()
                .map_or(Ok(()), |store| store.delete(&id))
                .map_err(|error| describe(&error))
        });
    }
    let Some(mut keyring) = keyring().await else {
        return Err(gettext("No keyring is available."));
    };
    gio::spawn_blocking(move || keyring.delete(&id))
        .await
        .map_err(|_| gettext("Removing the password failed."))?
        .map_err(|error| describe(&error))
}

/// A user-facing sentence for a credential failure (never with a secret).
pub fn describe(error: &CredentialError) -> String {
    match error {
        CredentialError::StorageDisabled => {
            gettext("Saving passwords is turned off in Preferences.")
        }
        CredentialError::KeyMissing | CredentialError::KeyCorrupt => {
            gettext("The key for passwords saved in the settings is missing or damaged.")
        }
        CredentialError::Undecryptable | CredentialError::UnknownFormat => {
            gettext("The saved password cannot be decrypted.")
        }
        other => {
            let text = other.to_string();
            let mut chars = text.chars();
            chars.next().map_or_else(String::new, |first| {
                format!("{}{}.", first.to_uppercase(), chars.as_str())
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_read_as_sentences() {
        assert_eq!(
            describe(&CredentialError::Timeout),
            "The keyring did not answer in time."
        );
        assert_eq!(
            describe(&CredentialError::StorageDisabled),
            "Saving passwords is turned off in Preferences."
        );
    }
}
