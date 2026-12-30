//! The passwords among the settings of plugins, kept as those of network locations
//! (`lcmd_core::network::plugin_passwords`): under the plugin's id and the key of the
//! field, wherever "Save passwords" in Preferences says.

use lcmd_core::network::plugin_passwords;
use lcmd_core::network::{Backend, CredentialError, CredentialStorage, CredentialStore, Secret};
use lcmd_core::plugins::clean_text;

use super::{describe, key_path, keyring};
use crate::i18n::gettext;
use crate::window::LcmdWindow;

const KEY: &str = "plugin_passwords";

/// Whether a password is saved for the setting `key` of `plugin`. It is not read.
pub(crate) async fn is_saved(window: &LcmdWindow, plugin: &str, key: &str) -> bool {
    let saved = window.config_snapshot().plugin_passwords;
    if !saved.keys(plugin).any(|saved| saved == key) {
        return false;
    }
    let keyring = keyring().await;
    let (plugin, key) = (plugin.to_owned(), key.to_owned());
    gio::spawn_blocking(move || {
        let keyring = keyring.as_ref().map(|store| store as &dyn CredentialStore);
        plugin_passwords::is_saved(keyring, &saved, &plugin, &key)
    })
    .await
    .unwrap_or(true)
}

/// Whether the saved password of the setting `key` of `plugin` is in the settings
/// file although a keyring was to take it.
pub(crate) fn kept_instead(window: &LcmdWindow, plugin: &str, key: &str) -> bool {
    let config = window.config_snapshot();
    config.network.credential_storage == CredentialStorage::Automatic
        && super::keyring_possible()
        && plugin_passwords::is_in_settings(&config.plugin_passwords, plugin, key)
}

/// Saves `secret` for the setting `key` of `plugin`; `label` (the names of the plugin
/// and the field) is what a keyring shows. The error is a sentence.
pub(crate) async fn save(
    window: &LcmdWindow,
    plugin: &str,
    key: &str,
    label: &str,
    secret: Secret,
) -> Result<Backend, String> {
    let config = window.config_snapshot();
    let storage = config.network.credential_storage;
    let keyring = match storage {
        CredentialStorage::Never => None,
        _ => keyring().await,
    };
    let mut worked = config.plugin_passwords;
    let label = clean_text(label);
    let (id, field, path) = (plugin.to_owned(), key.to_owned(), key_path());
    let mut store = keyring.clone();
    let (result, worked) = gio::spawn_blocking(move || {
        let store = store
            .as_mut()
            .map(|store| store as &mut dyn CredentialStore);
        let result = plugin_passwords::store(
            storage,
            store,
            path,
            &mut worked,
            &id,
            &field,
            &label,
            &secret,
        );
        (result, worked)
    })
    .await
    .map_err(|_| gettext("Saving the password failed."))?;
    let backend = result.map_err(|error| describe(&error))?;
    let mut passwords = window.config_snapshot().plugin_passwords;
    passwords.take_entry(&worked, plugin, key);
    let noted = window.save_config_setting(KEY, &passwords);
    if noted.is_err()
        && let Some(mut keyring) = keyring
        && let Some(id) = plugin_passwords::credential_id(plugin, key)
    {
        // Nothing would list it, so nothing could remove it later.
        let _ = gio::spawn_blocking(move || keyring.delete(&id)).await;
    }
    noted.map(|()| backend)
}

/// Removes the password of the setting `key` of `plugin`, or all of the plugin.
pub(crate) async fn forget(
    window: &LcmdWindow,
    plugin: &str,
    key: Option<&str>,
) -> Result<(), String> {
    let mut worked = window.config_snapshot().plugin_passwords;
    let keys: Vec<String> = match key {
        Some(key) => vec![key.to_owned()],
        None => worked.keys(plugin).map(str::to_owned).collect(),
    };
    if keys.is_empty() {
        return Ok(());
    }
    let mut keyring = keyring().await;
    let (id, fields) = (plugin.to_owned(), keys.clone());
    let (result, worked) = gio::spawn_blocking(move || {
        let mut result: Result<(), CredentialError> = Ok(());
        for field in &fields {
            let store = keyring
                .as_mut()
                .map(|store| store as &mut dyn CredentialStore);
            result = result.and(plugin_passwords::forget(store, &mut worked, &id, field));
        }
        (result, worked)
    })
    .await
    .map_err(|_| gettext("Removing the password failed."))?;
    let mut passwords = window.config_snapshot().plugin_passwords;
    for key in &keys {
        passwords.take_entry(&worked, plugin, key);
    }
    window.save_config_setting(KEY, &passwords)?;
    result.map_err(|error| describe(&error))
}

/// Removes everything that is saved for `plugin`, installed or not: its settings, their
/// passwords and the last answers of its commands. Its connections stay. A password
/// that the keyring does not give up stays listed and is the error.
pub(crate) async fn forget_all(window: &LcmdWindow, plugin: &str) -> Result<(), String> {
    let passwords = forget(window, plugin, None).await;
    crate::plugins::settings::answers().forget(plugin);
    let mut config = window.config_snapshot();
    config.forget_plugin_settings(plugin);
    window.save_config_setting("plugin_settings", &config.plugin_settings)?;
    window.save_config_setting("plugin_settings_here", &config.plugin_settings_here)?;
    window.save_config_setting("plugin_answers", &config.plugin_answers)?;
    passwords
}
