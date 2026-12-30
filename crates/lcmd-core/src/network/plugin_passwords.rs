//! The passwords among the settings of plugins (fields of the kind `secret` in
//! `[settings]` of a manifest).
//!
//! They belong to no location but are kept in the same way: in the keyring, or else
//! encrypted in `secrets.toml`, or not at all, as the setting for the passwords of
//! network locations says. The id of a password is a digest of the id of the plugin
//! and the key of the field, so that a plugin reaches only its own, whatever its
//! manifest says; the encrypted text is bound to that id, and copied to another
//! plugin or field it does not decrypt.
//!
//! [`PluginPasswords`] lists which there are, as a keyring cannot be asked for them:
//! only a listed one is looked up, and all can be removed, also those of a plugin
//! that is not installed.

use std::fmt::Write as _;
use std::path::PathBuf;

use lcmd_plugin_host::protocol::manifest::is_valid_id;
use sha2::{Digest, Sha256};

use super::{
    Backend, CredentialError, CredentialStorage, CredentialStore, EncryptedSettingsStore, Lookup,
    Secret, store_secret,
};
use crate::config::PluginPasswords;
use crate::config::plugin_settings::KeptIn;

/// The id under which the password of the setting `key` of `plugin` is kept; `None`
/// when no plugin or no field can be called so.
#[must_use]
pub fn credential_id(plugin: &str, key: &str) -> Option<String> {
    if !is_valid_id(plugin) || !is_valid_id(key) {
        return None;
    }
    let mut digest = Sha256::new();
    for part in ["lcmd-plugin-setting-v1", plugin, key] {
        // With the length, so that no two lists of parts are the same bytes.
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part.as_bytes());
    }
    let mut id = String::from("plugin-setting/");
    for byte in digest.finalize() {
        let _ = write!(id, "{byte:02x}");
    }
    Some(id)
}

/// Finds the password of the setting `key` of `plugin`. Asks the user nothing, but a
/// locked keyring may.
#[must_use]
pub fn lookup(
    keyring: Option<&dyn CredentialStore>,
    key_path: PathBuf,
    saved: &PluginPasswords,
    plugin: &str,
    key: &str,
) -> Lookup {
    let (Some(kept), Some(id)) = (saved.find(plugin, key), credential_id(plugin, key)) else {
        return Lookup::Missing;
    };
    let from = |store: &dyn CredentialStore| match store.get(&id) {
        Ok(Some(secret)) => Lookup::Found {
            secret,
            backend: store.backend(),
        },
        Ok(None) => Lookup::Missing,
        Err(error) => Lookup::Unreadable(error),
    };
    match kept {
        KeptIn::Keyring => match keyring {
            Some(keyring) => from(keyring),
            None => Lookup::Unreadable(CredentialError::Unavailable),
        },
        KeptIn::Settings(sealed) => from(&EncryptedSettingsStore::with_sealed(
            key_path,
            [(id.clone(), sealed.to_owned())],
        )),
    }
}

/// Whether a password is saved for the setting `key` of `plugin`, without reading
/// it. One that is noted as being in a keyring that does not answer counts.
#[must_use]
pub fn is_saved(
    keyring: Option<&dyn CredentialStore>,
    saved: &PluginPasswords,
    plugin: &str,
    key: &str,
) -> bool {
    let (Some(kept), Some(id)) = (saved.find(plugin, key), credential_id(plugin, key)) else {
        return false;
    };
    match (kept, keyring) {
        (KeptIn::Keyring, Some(keyring)) => keyring.contains(&id).unwrap_or(true),
        _ => true,
    }
}

/// Whether the password of the setting `key` of `plugin` is in the settings file.
#[must_use]
pub fn is_in_settings(saved: &PluginPasswords, plugin: &str, key: &str) -> bool {
    matches!(saved.find(plugin, key), Some(KeptIn::Settings(_)))
}

/// Saves `secret` for the setting `key` of `plugin` where `storage` says, and notes it
/// in `saved`, which the caller writes to the configuration
/// ([`PluginPasswords::take_entry`]). `label` is what a keyring shows the user.
///
/// # Errors
/// Nothing is saved: the reason. [`CredentialError::StorageDisabled`] when the user
/// wants no passwords saved.
#[allow(clippy::too_many_arguments)]
pub fn store(
    storage: CredentialStorage,
    keyring: Option<&mut dyn CredentialStore>,
    key_path: PathBuf,
    saved: &mut PluginPasswords,
    plugin: &str,
    key: &str,
    label: &str,
    secret: &Secret,
) -> Result<Backend, CredentialError> {
    // Fields of a manifest have valid names.
    let id = credential_id(plugin, key).ok_or(CredentialError::UnknownFormat)?;
    let mut settings = EncryptedSettingsStore::with_sealed(key_path, []);
    let backend = store_secret(storage, keyring, &mut settings, &id, label, secret)?;
    match settings.sealed(&id) {
        Some(sealed) => saved.note(plugin, key, KeptIn::Settings(sealed)),
        None => saved.note(plugin, key, KeptIn::Keyring),
    }
    Ok(backend)
}

/// Removes the password of the setting `key` of `plugin`.
///
/// # Errors
/// The keyring that has it did not remove it; it stays in `saved` then, for another
/// try.
pub fn forget(
    keyring: Option<&mut dyn CredentialStore>,
    saved: &mut PluginPasswords,
    plugin: &str,
    key: &str,
) -> Result<(), CredentialError> {
    let Some(kept) = saved.find(plugin, key) else {
        return Ok(());
    };
    // An entry no plugin can have was written by hand.
    if let Some(id) = credential_id(plugin, key) {
        match (kept, keyring) {
            (KeptIn::Keyring, Some(keyring)) => keyring.delete(&id)?,
            (KeptIn::Keyring, None) => return Err(CredentialError::Unavailable),
            // One of an earlier choice may have been left there.
            (KeptIn::Settings(_), Some(keyring)) => drop(keyring.delete(&id)),
            (KeptIn::Settings(_), None) => {}
        }
    }
    saved.remove(plugin, key);
    Ok(())
}

/// Removes all passwords among the settings of `plugin`, installed or not.
///
/// # Errors
/// The first failure; the other passwords are removed all the same.
pub fn forget_all(
    mut keyring: Option<&mut dyn CredentialStore>,
    saved: &mut PluginPasswords,
    plugin: &str,
) -> Result<(), CredentialError> {
    let keys: Vec<String> = saved.keys(plugin).map(str::to_owned).collect();
    let mut result = Ok(());
    for key in keys {
        let keyring = keyring.as_mut().map(|keyring| &mut **keyring as _);
        let forgotten = forget(keyring, saved, plugin, &key);
        result = result.and(forgotten);
    }
    result
}

#[cfg(test)]
#[path = "plugin_passwords_tests.rs"]
mod tests;
