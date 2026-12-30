//! Saved passwords of network locations.
//!
//! A [`CredentialStore`] keeps one [`Secret`] per location id. Two backends
//! exist: the system keyring (Secret Service, implemented in `lcmd-gio`) and
//! [`EncryptedSettingsStore`](super::EncryptedSettingsStore), which keeps the
//! password encrypted in the location's entry of the settings file. The free
//! functions here choose between them: new passwords go to the backend the
//! `network.credential_storage` setting picks, lookups try the keyring first
//! and then the settings file.
//!
//! Secrets never appear in `Debug` output, error messages, logs, the session
//! file, command lines or URIs.

use crate::i18n::Fill;
use std::fmt;

use thiserror::Error;
use zeroize::Zeroizing;

use super::CredentialStorage;
use crate::i18n::gettext;
use crate::n_;

/// A password, wiped from memory when dropped. `Debug` prints a placeholder;
/// there is no `Display`, so it cannot end up in a formatted message by
/// accident. Read it with [`Secret::expose`] where it is handed over.
#[derive(Clone)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(text: impl Into<String>) -> Self {
        Self(Zeroizing::new(text.into()))
    }

    /// The password, for handing it to the mount operation or a backend.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret(<redacted>)")
    }
}

/// Where a password is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// The system keyring (Secret Service or the Flatpak secret portal).
    Keyring,
    /// Encrypted in the settings file.
    EncryptedSettings,
    /// In memory only (tests).
    Memory,
}

impl Backend {
    /// The credential state shown for a location whose password is here (a message
    /// id: see [`Backend::translated`]).
    pub fn description(self) -> &'static str {
        match self {
            Self::Keyring => n_!("Password in keyring"),
            Self::EncryptedSettings => n_!("Password stored encrypted in settings"),
            Self::Memory => n_!("Password in memory"),
        }
    }

    /// [`Backend::description`] in the user's language.
    #[must_use]
    pub fn translated(self) -> String {
        gettext(self.description())
    }
}

/// A credential operation failed. The messages never contain a secret.
#[derive(Debug, Error)]
pub enum CredentialError {
    #[error("{}", crate::i18n::gettext("the keyring is not available"))]
    Unavailable,
    #[error("{}", crate::i18n::gettext("the keyring did not answer in time"))]
    Timeout,
    /// The user cancelled the question that would have created or unlocked the
    /// keyring.
    #[error("{}", crate::i18n::gettext("the keyring’s question was cancelled"))]
    Cancelled,
    #[error("{}", crate::i18n::gettext("the keyring is locked"))]
    Locked,
    /// A keyring failure; the text comes from the backend's error and never
    /// contains the secret.
    #[error("{}", crate::i18n::gettext("keyring error: {error}").fill(&[("error", .0)]))]
    Keyring(String),
    #[error("{}", crate::i18n::gettext("saving passwords is turned off"))]
    StorageDisabled,
    #[error("{}", crate::i18n::gettext("the credentials key file is missing"))]
    KeyMissing,
    #[error("{}", crate::i18n::gettext("the credentials key file is damaged"))]
    KeyCorrupt,
    #[error("{}", crate::i18n::gettext("the saved password cannot be decrypted"))]
    Undecryptable,
    #[error("{}", crate::i18n::gettext("the saved password has an unknown format"))]
    UnknownFormat,
    #[error("{}", crate::i18n::gettext("no secure random numbers are available"))]
    Random,
    #[error("{}", crate::i18n::gettext("credentials key file: {error}").fill(&[("error", .0)]))]
    Io(#[from] std::io::Error),
}

impl CredentialError {
    /// Whether the password exists but cannot be read (missing or wrong key,
    /// tampered text): the user should enter it again and may forget it.
    pub fn is_unreadable(&self) -> bool {
        matches!(
            self,
            Self::KeyMissing | Self::KeyCorrupt | Self::Undecryptable | Self::UnknownFormat
        )
    }
}

/// One place to keep passwords, keyed by location id.
pub trait CredentialStore {
    fn backend(&self) -> Backend;
    /// The password saved for `id`, if any.
    fn get(&self, id: &str) -> Result<Option<Secret>, CredentialError>;
    /// Saves (or replaces) the password for `id`; `label` is the
    /// user-visible name of the location (used by the keyring).
    fn set(&mut self, id: &str, label: &str, secret: &Secret) -> Result<(), CredentialError>;
    /// Removes the password for `id`; succeeds when there is none.
    fn delete(&mut self, id: &str) -> Result<(), CredentialError>;
    /// Whether a password is saved for `id`. A store that can tell without reading
    /// the password does so.
    fn contains(&self, id: &str) -> Result<bool, CredentialError> {
        self.get(id).map(|found| found.is_some())
    }
}

/// Passwords in memory: a test double and the reference behaviour.
#[derive(Debug, Default)]
pub struct MemoryCredentialStore {
    secrets: std::collections::BTreeMap<String, Secret>,
    /// When set, every operation fails like an absent keyring.
    pub unavailable: bool,
}

impl MemoryCredentialStore {
    pub fn len(&self) -> usize {
        self.secrets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.secrets.is_empty()
    }
}

impl CredentialStore for MemoryCredentialStore {
    fn backend(&self) -> Backend {
        Backend::Memory
    }

    fn get(&self, id: &str) -> Result<Option<Secret>, CredentialError> {
        if self.unavailable {
            return Err(CredentialError::Unavailable);
        }
        Ok(self.secrets.get(id).cloned())
    }

    fn set(&mut self, id: &str, _label: &str, secret: &Secret) -> Result<(), CredentialError> {
        if self.unavailable {
            return Err(CredentialError::Unavailable);
        }
        self.secrets.insert(id.to_owned(), secret.clone());
        Ok(())
    }

    fn delete(&mut self, id: &str) -> Result<(), CredentialError> {
        if self.unavailable {
            return Err(CredentialError::Unavailable);
        }
        self.secrets.remove(id);
        Ok(())
    }
}

/// The keyring label of a location's password.
pub fn keyring_label(location_name: &str) -> String {
    format!("lcmd: {location_name}")
}

/// Saves `secret` for location `id` where `storage` says, and removes any
/// older copy from the other backend, so a lookup (keyring first) never finds
/// a stale password. `keyring` is `None` when no keyring answered.
///
/// With [`CredentialStorage::Automatic`] a failing keyring falls back to the
/// settings file. Returns the backend that now holds the password.
pub fn store_secret(
    storage: CredentialStorage,
    keyring: Option<&mut dyn CredentialStore>,
    settings: &mut dyn CredentialStore,
    id: &str,
    label: &str,
    secret: &Secret,
) -> Result<Backend, CredentialError> {
    match storage {
        CredentialStorage::Never => Err(CredentialError::StorageDisabled),
        CredentialStorage::Automatic => {
            if let Some(keyring) = keyring
                && keyring.set(id, &keyring_label(label), secret).is_ok()
            {
                settings.delete(id)?;
                return Ok(keyring.backend());
            }
            // No keyring, or it failed: the settings file holds it.
            settings.set(id, label, secret)?;
            Ok(settings.backend())
        }
        CredentialStorage::Encrypted => {
            settings.set(id, label, secret)?;
            if let Some(keyring) = keyring {
                // Best effort: an unreachable keyring cannot hold a copy we
                // could find later either.
                let _ = keyring.delete(id);
            }
            Ok(settings.backend())
        }
    }
}

/// The result of looking up a location's password.
#[derive(Debug)]
pub enum Lookup {
    Found {
        secret: Secret,
        backend: Backend,
    },
    /// No password is saved (or the keyring holding it does not answer).
    Missing,
    /// A password is saved in the settings file but cannot be decrypted.
    Unreadable(CredentialError),
}

/// Finds the password of location `id`: in the keyring first, then in the
/// settings file. Keyring errors count as "not there".
pub fn lookup_secret(
    keyring: Option<&dyn CredentialStore>,
    settings: &dyn CredentialStore,
    id: &str,
) -> Lookup {
    if let Some(keyring) = keyring
        && let Ok(Some(secret)) = keyring.get(id)
    {
        return Lookup::Found {
            secret,
            backend: keyring.backend(),
        };
    }
    match settings.get(id) {
        Ok(Some(secret)) => Lookup::Found {
            secret,
            backend: settings.backend(),
        },
        Ok(None) => Lookup::Missing,
        Err(error) => Lookup::Unreadable(error),
    }
}

/// Removes the password of location `id` from both backends (when a location
/// is deleted or its password forgotten). The settings copy is always
/// removed; a keyring failure is returned after that.
pub fn forget_secret(
    keyring: Option<&mut dyn CredentialStore>,
    settings: &mut dyn CredentialStore,
    id: &str,
) -> Result<(), CredentialError> {
    settings.delete(id)?;
    match keyring {
        Some(keyring) => keyring.delete(id),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(text: &str) -> Secret {
        Secret::new(text)
    }

    /// A second memory store that reports itself as the settings backend.
    #[derive(Default)]
    struct Settings(MemoryCredentialStore);

    impl CredentialStore for Settings {
        fn backend(&self) -> Backend {
            Backend::EncryptedSettings
        }
        fn get(&self, id: &str) -> Result<Option<Secret>, CredentialError> {
            self.0.get(id)
        }
        fn set(&mut self, id: &str, label: &str, secret: &Secret) -> Result<(), CredentialError> {
            self.0.set(id, label, secret)
        }
        fn delete(&mut self, id: &str) -> Result<(), CredentialError> {
            self.0.delete(id)
        }
    }

    #[test]
    fn secret_debug_is_redacted() {
        let value = secret("hunter2");
        assert_eq!(format!("{value:?}"), "Secret(<redacted>)");
        assert_eq!(
            format!("{:?}", Some(value.clone())),
            "Some(Secret(<redacted>))"
        );
        assert_eq!(value.expose(), "hunter2");
        let lookup = Lookup::Found {
            secret: value,
            backend: Backend::Memory,
        };
        assert!(!format!("{lookup:?}").contains("hunter2"));
    }

    #[test]
    fn automatic_prefers_the_keyring_and_removes_the_settings_copy() {
        let mut keyring = MemoryCredentialStore::default();
        let mut settings = Settings::default();
        settings.set("a", "A", &secret("old")).unwrap();
        let backend = store_secret(
            CredentialStorage::Automatic,
            Some(&mut keyring),
            &mut settings,
            "a",
            "A",
            &secret("new"),
        )
        .unwrap();
        assert_eq!(backend, Backend::Memory);
        assert!(settings.0.is_empty());
        match lookup_secret(Some(&keyring), &settings, "a") {
            Lookup::Found { secret, backend } => {
                assert_eq!(secret.expose(), "new");
                assert_eq!(backend, Backend::Memory);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn automatic_falls_back_to_the_settings_without_a_keyring() {
        let mut settings = Settings::default();
        let backend = store_secret(
            CredentialStorage::Automatic,
            None,
            &mut settings,
            "a",
            "A",
            &secret("pw"),
        )
        .unwrap();
        assert_eq!(backend, Backend::EncryptedSettings);

        // A keyring that is detected but fails also falls back.
        let mut broken = MemoryCredentialStore {
            unavailable: true,
            ..MemoryCredentialStore::default()
        };
        let backend = store_secret(
            CredentialStorage::Automatic,
            Some(&mut broken),
            &mut settings,
            "b",
            "B",
            &secret("pw2"),
        )
        .unwrap();
        assert_eq!(backend, Backend::EncryptedSettings);
        match lookup_secret(Some(&broken), &settings, "b") {
            Lookup::Found { secret, backend } => {
                assert_eq!(secret.expose(), "pw2");
                assert_eq!(backend, Backend::EncryptedSettings);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn encrypted_storage_never_uses_the_keyring_and_clears_it() {
        let mut keyring = MemoryCredentialStore::default();
        keyring.set("a", "A", &secret("stale")).unwrap();
        let mut settings = Settings::default();
        let backend = store_secret(
            CredentialStorage::Encrypted,
            Some(&mut keyring),
            &mut settings,
            "a",
            "A",
            &secret("fresh"),
        )
        .unwrap();
        assert_eq!(backend, Backend::EncryptedSettings);
        assert!(keyring.is_empty(), "the stale keyring copy is removed");
        match lookup_secret(Some(&keyring), &settings, "a") {
            Lookup::Found { secret, .. } => assert_eq!(secret.expose(), "fresh"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn never_storage_refuses_to_save() {
        let mut keyring = MemoryCredentialStore::default();
        let mut settings = Settings::default();
        let result = store_secret(
            CredentialStorage::Never,
            Some(&mut keyring),
            &mut settings,
            "a",
            "A",
            &secret("pw"),
        );
        assert!(matches!(result, Err(CredentialError::StorageDisabled)));
        assert!(keyring.is_empty() && settings.0.is_empty());
    }

    #[test]
    fn forget_removes_both_copies() {
        let mut keyring = MemoryCredentialStore::default();
        let mut settings = Settings::default();
        keyring.set("a", "A", &secret("1")).unwrap();
        settings.set("a", "A", &secret("2")).unwrap();
        keyring.set("b", "B", &secret("3")).unwrap();
        forget_secret(Some(&mut keyring), &mut settings, "a").unwrap();
        assert!(matches!(
            lookup_secret(Some(&keyring), &settings, "a"),
            Lookup::Missing
        ));
        assert_eq!(keyring.len(), 1, "other locations keep their passwords");

        // An unreachable keyring still lets the settings copy go.
        settings.set("c", "C", &secret("4")).unwrap();
        let mut broken = MemoryCredentialStore {
            unavailable: true,
            ..MemoryCredentialStore::default()
        };
        assert!(forget_secret(Some(&mut broken), &mut settings, "c").is_err());
        assert!(matches!(settings.get("c"), Ok(None)));
    }

    #[test]
    fn keyring_labels_name_the_application() {
        assert_eq!(keyring_label("Office NAS"), "lcmd: Office NAS");
    }
}
