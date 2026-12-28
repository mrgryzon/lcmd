//! Several passwords of one saved location.
//!
//! A plugin whose place needs more than one password asks for each with a key of
//! its own choice. Such a password is kept like that of the location (in the
//! keyring, or encrypted in the settings), one by one, under
//! `<location id>/<slot>`. The slot is a digest of the plugin, its file system and
//! the key ([`NetworkLocation::password_slot`]): whatever a plugin sends as a key
//! has one length and harmless characters, cannot be the id of a location, and
//! belongs to that plugin alone.
//!
//! The location lists its slots ([`NetworkLocation::keyed_passwords`]), as a
//! keyring cannot be asked for them: only a listed one is looked up, there is a
//! limit to their number, and all can be removed.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use super::{
    Backend, CredentialError, CredentialStore, Lookup, NetworkLocation, forget_secret,
    lookup_secret,
};

/// The most passwords with a key a location keeps.
pub const MAX_KEYED_PASSWORDS: usize = 64;
/// The longest key, in bytes (`docs/PLUGIN_PROTOCOL.md`, `password`).
const MAX_KEY: usize = 200;
/// The hex digits of a slot.
const SLOT_LEN: usize = 64;
/// In place of the encrypted text of a password that is in the keyring.
const IN_KEYRING: &str = "keyring";

/// The id under which the password in `slot` of the location `id` is kept.
pub(super) fn slot_id(id: &str, slot: &str) -> String {
    format!("{id}/{slot}")
}

/// The slot, when `credential` is one of the location `id`.
pub(crate) fn slot_of<'a>(id: &str, credential: &'a str) -> Option<&'a str> {
    credential
        .strip_prefix(id)?
        .strip_prefix('/')
        .filter(|slot| slot.len() == SLOT_LEN && slot.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Whether the value of a slot is an encrypted password.
pub(crate) fn is_sealed(value: &str) -> bool {
    value != IN_KEYRING
}

impl NetworkLocation {
    /// Where the password for `key` of this place of a plugin is listed; `None` for
    /// other locations and for a key that is empty or too long.
    #[must_use]
    pub fn password_slot(&self, key: &str) -> Option<String> {
        if key.is_empty() || key.len() > MAX_KEY {
            return None;
        }
        let place = self.plugin_place()?;
        let mut digest = Sha256::new();
        for part in ["lcmd-keyed-password-v1", &place.plugin, &place.scheme, key] {
            // With the length, so that no two lists of parts are the same bytes.
            digest.update((part.len() as u64).to_le_bytes());
            digest.update(part.as_bytes());
        }
        let mut slot = String::with_capacity(SLOT_LEN);
        for byte in digest.finalize() {
            let _ = write!(slot, "{byte:02x}");
        }
        Some(slot)
    }

    /// Whether the password for `key` (`None`: the location's own) can be kept.
    #[must_use]
    pub fn can_keep_password(&self, key: Option<&str>) -> bool {
        key.is_none_or(|key| {
            self.password_slot(key).is_some_and(|slot| {
                self.keyed_passwords.contains_key(&slot)
                    || self.keyed_passwords.len() < MAX_KEYED_PASSWORDS
            })
        })
    }

    /// The id the password for `key` (`None`: the location's own) is kept under;
    /// `None` when it cannot be kept.
    #[must_use]
    pub fn credential_id(&self, key: Option<&str>) -> Option<String> {
        if !self.can_keep_password(key) {
            return None;
        }
        match key {
            None => Some(self.id.clone()),
            Some(key) => Some(slot_id(&self.id, &self.password_slot(key)?)),
        }
    }

    /// Notes that the password `credential` (see [`Self::credential_id`]) is in
    /// `backend` now. The encrypted text itself comes from
    /// [`EncryptedSettingsStore::apply_to`](super::EncryptedSettingsStore::apply_to).
    pub fn note_password(&mut self, credential: &str, backend: Backend) {
        let in_keyring = backend != Backend::EncryptedSettings;
        if credential == self.id {
            self.in_keyring = in_keyring;
        } else if let Some(slot) = slot_of(&self.id, credential)
            && in_keyring
        {
            self.keyed_passwords
                .insert(slot.to_owned(), IN_KEYRING.to_owned());
        }
    }

    /// Whether the password without a key is saved somewhere.
    #[must_use]
    pub fn has_own_password(&self) -> bool {
        self.secret.is_some() || self.in_keyring
    }

    /// Whether a password with a key is saved in the settings, or else in the
    /// keyring; `None` when there is none.
    pub(super) fn keyed_in_settings(&self) -> Option<bool> {
        (!self.keyed_passwords.is_empty())
            .then(|| self.keyed_passwords.values().any(|value| is_sealed(value)))
    }
}

/// Finds the password of `location` for `key` (`None`: its own), as
/// [`lookup_secret`]. The stores are not asked for one that is not listed.
pub fn lookup_password(
    keyring: Option<&dyn CredentialStore>,
    settings: &dyn CredentialStore,
    location: &NetworkLocation,
    key: Option<&str>,
) -> Lookup {
    if let Some(key) = key
        && location
            .password_slot(key)
            .is_none_or(|slot| !location.keyed_passwords.contains_key(&slot))
    {
        return Lookup::Missing;
    }
    location
        .credential_id(key)
        .map_or(Lookup::Missing, |id| lookup_secret(keyring, settings, &id))
}

/// Removes the passwords in `slots` of the location `id` from both backends. Those
/// that are gone are taken out of `slots`.
///
/// # Errors
/// The first failure of the keyring; the other passwords are removed all the same.
pub fn forget_keyed(
    mut keyring: Option<&mut dyn CredentialStore>,
    settings: &mut dyn CredentialStore,
    id: &str,
    slots: &mut BTreeMap<String, String>,
) -> Result<(), CredentialError> {
    let mut result = Ok(());
    slots.retain(|slot, value| {
        let outcome = match &mut keyring {
            None if !is_sealed(value) => Err(CredentialError::Unavailable),
            Some(keyring) => forget_secret(Some(&mut **keyring), settings, &slot_id(id, slot)),
            None => forget_secret(None, settings, &slot_id(id, slot)),
        };
        match outcome {
            Ok(()) => false,
            Err(error) => {
                if result.is_ok() {
                    result = Err(error);
                }
                true
            }
        }
    });
    result
}

#[cfg(test)]
#[path = "keyed_tests.rs"]
mod tests;
