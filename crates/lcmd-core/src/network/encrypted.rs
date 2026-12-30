//! The "encrypted in settings" password backend.
//!
//! # Threat model
//!
//! This backend is the fallback for systems without a keyring (or when the
//! user picks it). Each password is encrypted with XChaCha20-Poly1305 under a
//! random 256-bit key and stored in its location's entry of the settings file
//! as `secret = "v1:<base64 of nonce ‖ ciphertext ‖ tag>"`. The location id is
//! authenticated as associated data, so a ciphertext copied to another
//! location does not decrypt. Every save uses a fresh random 192-bit nonce.
//!
//! The key lives in a separate file, `$XDG_DATA_HOME/lcmd/credentials.key`
//! (`<config dir>/credentials.key` when a config directory is given with
//! `--config-dir` or `LCMD_CONFIG_DIR`, or in the data folder of portable
//! mode), created atomically with mode 0600 in
//! a directory created with mode 0700. On Windows it is a plain file in the
//! per-user data directory, protected only by the profile's ACLs.
//!
//! This protects passwords against casual reading of the settings file and
//! against sharing it (in a dotfiles repository, a bug report, a backup that
//! leaves out the data directory). It does NOT protect against malware or
//! anyone else running as the same user: they can read the key file as easily
//! as the settings file. The system keyring is the better choice where one is
//! available.
//!
//! A missing or damaged key file makes the saved passwords unreadable: lookups
//! report them as such (the app then asks for the password and offers to
//! forget the saved one); nothing panics and no secret is logged. Saving a
//! password creates the key file when it is missing and replaces a damaged one
//! (moving it aside to `credentials.key.damaged`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

use super::keyed::{is_sealed, slot_id, slot_of};
use super::{Backend, CredentialError, CredentialStore, NetworkLocation, Secret};

const KEY_FILE_NAME: &str = "credentials.key";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const PREFIX: &str = "v1:";
/// Associated data prefix; the location id follows.
const AAD_PREFIX: &[u8] = b"lcmd-network-credential-v1\0";

/// The 256-bit key of the settings backend, wiped on drop.
pub struct CredentialKey(Zeroizing<[u8; KEY_LEN]>);

impl std::fmt::Debug for CredentialKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CredentialKey(<redacted>)")
    }
}

impl CredentialKey {
    /// A fresh random key.
    pub fn generate() -> Result<Self, CredentialError> {
        let mut bytes = Zeroizing::new([0_u8; KEY_LEN]);
        getrandom::fill(bytes.as_mut()).map_err(|_| CredentialError::Random)?;
        Ok(Self(bytes))
    }

    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// Reads the key file: `KeyMissing` when there is none, `KeyCorrupt` when
    /// it is not exactly one key.
    pub fn load(path: &Path) -> Result<Self, CredentialError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(CredentialError::KeyMissing);
            }
            Err(error) => return Err(error.into()),
        };
        let key: [u8; KEY_LEN] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| CredentialError::KeyCorrupt)?;
        Ok(Self::from_bytes(key))
    }

    /// Reads the key file, creating it when it is missing and replacing it
    /// when it is damaged (the damaged file is kept next to it).
    pub fn load_or_create(path: &Path) -> Result<Self, CredentialError> {
        match Self::load(path) {
            Err(CredentialError::KeyMissing) => {}
            Err(CredentialError::KeyCorrupt) => {
                fs::rename(path, path.with_extension("key.damaged"))?;
            }
            other => return other,
        }
        let key = Self::generate()?;
        match write_new_key_file(path, &key) {
            Ok(()) => Ok(key),
            // Another lcmd instance created it first: use that one.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Self::load(path),
            Err(error) => Err(error.into()),
        }
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(&Key::from(*self.0))
    }
}

/// Creates the key file atomically (a private temporary file, then a rename
/// that never replaces an existing file), owner-only on Unix.
fn write_new_key_file(path: &Path, key: &CredentialKey) -> io::Result<()> {
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    create_private_dir(directory)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".credentials-key").suffix(".tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o600));
    }
    let mut temporary = builder.tempfile_in(directory)?;
    temporary.as_file_mut().write_all(key.0.as_ref())?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    if let Ok(directory) = fs::File::open(directory) {
        let _ = directory.sync_all();
    }
    Ok(())
}

fn create_private_dir(directory: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory)
}

/// Where the key file lives: next to the configuration when a config
/// directory override is in use (`--config-dir` / `LCMD_CONFIG_DIR`, as the
/// session file does), otherwise in the user's data directory.
pub fn credential_key_path(config_override: Option<&Path>) -> Option<PathBuf> {
    if let Some(directory) = config_override.map(Path::to_path_buf).or_else(|| {
        std::env::var_os("LCMD_CONFIG_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }) {
        return Some(directory.join(KEY_FILE_NAME));
    }
    if let Some(directory) = crate::config::portable::data_dir() {
        return Some(directory.join(KEY_FILE_NAME));
    }
    directories::ProjectDirs::from("io.github", "mrgryzon", "lcmd")
        .map(|directories| directories.data_dir().join(KEY_FILE_NAME))
}

fn associated_data(id: &str) -> Vec<u8> {
    let mut data = AAD_PREFIX.to_vec();
    data.extend_from_slice(id.as_bytes());
    data
}

/// Encrypts `secret` for location `id` with a fresh nonce.
pub fn seal(key: &CredentialKey, id: &str, secret: &Secret) -> Result<String, CredentialError> {
    let mut nonce = [0_u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|_| CredentialError::Random)?;
    let aad = associated_data(id);
    let ciphertext = key
        .cipher()
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: secret.expose().as_bytes(),
                aad: &aad,
            },
        )
        .map_err(|_| CredentialError::Undecryptable)?;
    let mut blob = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&ciphertext);
    Ok(format!("{PREFIX}{}", BASE64.encode(blob)))
}

/// Decrypts a sealed password of location `id`. A wrong key, another
/// location's ciphertext or tampered text all give `Undecryptable`.
pub fn open(key: &CredentialKey, id: &str, sealed: &str) -> Result<Secret, CredentialError> {
    let encoded = sealed
        .strip_prefix(PREFIX)
        .ok_or(CredentialError::UnknownFormat)?;
    let blob = BASE64
        .decode(encoded)
        .map_err(|_| CredentialError::UnknownFormat)?;
    if blob.len() < NONCE_LEN {
        return Err(CredentialError::UnknownFormat);
    }
    let (nonce, ciphertext) = blob.split_at(NONCE_LEN);
    let nonce: [u8; NONCE_LEN] = nonce
        .try_into()
        .map_err(|_| CredentialError::UnknownFormat)?;
    let aad = associated_data(id);
    let plaintext = Zeroizing::new(
        key.cipher()
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| CredentialError::Undecryptable)?,
    );
    let text = std::str::from_utf8(&plaintext).map_err(|_| CredentialError::Undecryptable)?;
    Ok(Secret::new(text))
}

/// Passwords sealed into the settings file's location entries, or (for the settings
/// of plugins) into its `[plugins]` table.
///
/// It works on a copy of the sealed values (`id → v1:…`, also of the passwords with a
/// key, see [`NetworkLocation::credential_id`]); after changes,
/// [`apply_to`](Self::apply_to) writes the values it changed back into the
/// locations, which the caller then saves. The key file is read on every use,
/// so a key that appears or disappears while lcmd runs is noticed.
#[derive(Debug, Clone)]
pub struct EncryptedSettingsStore {
    key_path: PathBuf,
    sealed: BTreeMap<String, String>,
    changed: BTreeSet<String>,
}

impl EncryptedSettingsStore {
    pub fn new(key_path: PathBuf, locations: &[NetworkLocation]) -> Self {
        Self {
            key_path,
            sealed: locations
                .iter()
                .flat_map(|location| {
                    let own = location.secret.iter();
                    let own = own.map(|sealed| (location.id.clone(), sealed.clone()));
                    let keyed = location.keyed_passwords.iter();
                    own.chain(
                        keyed
                            .filter(|(_, value)| is_sealed(value))
                            .map(|(slot, sealed)| (slot_id(&location.id, slot), sealed.clone())),
                    )
                })
                .collect(),
            changed: BTreeSet::new(),
        }
    }

    /// A store of these encrypted passwords by id, which are in no location;
    /// [`Self::sealed`] tells what became of them.
    pub(super) fn with_sealed(
        key_path: PathBuf,
        sealed: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        Self {
            key_path,
            sealed: sealed.into_iter().collect(),
            changed: BTreeSet::new(),
        }
    }

    /// The encrypted password `id`.
    pub(super) fn sealed(&self, id: &str) -> Option<&str> {
        self.sealed.get(id).map(String::as_str)
    }

    /// Whether anything was saved or deleted since this store was made.
    pub fn is_changed(&self) -> bool {
        !self.changed.is_empty()
    }

    /// Writes the sealed values of changed ids into `locations` (only those,
    /// so locations edited meanwhile keep their other fields and secrets).
    pub fn apply_to(&self, locations: &mut [NetworkLocation]) {
        for location in locations {
            if self.changed.contains(&location.id) {
                location.secret = self.sealed.get(&location.id).cloned();
            }
            for id in &self.changed {
                let Some(slot) = slot_of(&location.id, id) else {
                    continue;
                };
                let passwords = &mut location.keyed_passwords;
                if let Some(sealed) = self.sealed.get(id) {
                    passwords.insert(slot.to_owned(), sealed.clone());
                } else if passwords.get(slot).is_some_and(|value| is_sealed(value)) {
                    passwords.remove(slot);
                }
            }
        }
    }
}

impl CredentialStore for EncryptedSettingsStore {
    fn backend(&self) -> Backend {
        Backend::EncryptedSettings
    }

    fn get(&self, id: &str) -> Result<Option<Secret>, CredentialError> {
        let Some(sealed) = self.sealed.get(id) else {
            return Ok(None);
        };
        let key = CredentialKey::load(&self.key_path)?;
        open(&key, id, sealed).map(Some)
    }

    fn set(&mut self, id: &str, _label: &str, secret: &Secret) -> Result<(), CredentialError> {
        let key = CredentialKey::load_or_create(&self.key_path)?;
        let sealed = seal(&key, id, secret)?;
        self.sealed.insert(id.to_owned(), sealed);
        self.changed.insert(id.to_owned());
        Ok(())
    }

    fn contains(&self, id: &str) -> Result<bool, CredentialError> {
        Ok(self.sealed.contains_key(id))
    }

    fn delete(&mut self, id: &str) -> Result<(), CredentialError> {
        if self.sealed.remove(id).is_some() {
            self.changed.insert(id.to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::{CredentialMode, CredentialStorage, Lookup, lookup_secret, store_secret};

    fn key() -> CredentialKey {
        CredentialKey::generate().unwrap()
    }

    #[test]
    fn seal_and_open_round_trip() {
        let key = key();
        let sealed = seal(&key, "id-1", &Secret::new("pässwörd 🔑")).unwrap();
        assert!(sealed.starts_with("v1:"));
        assert!(!sealed.contains("pässwörd"));
        assert_eq!(open(&key, "id-1", &sealed).unwrap().expose(), "pässwörd 🔑");
        let empty = seal(&key, "id-1", &Secret::new("")).unwrap();
        assert_eq!(open(&key, "id-1", &empty).unwrap().expose(), "");
    }

    #[test]
    fn wrong_key_is_an_error_not_a_panic() {
        let sealed = seal(&key(), "id", &Secret::new("secret")).unwrap();
        assert!(matches!(
            open(&key(), "id", &sealed),
            Err(CredentialError::Undecryptable)
        ));
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        let key = key();
        let sealed = seal(&key, "id", &Secret::new("secret")).unwrap();
        let mut blob = BASE64.decode(&sealed[3..]).unwrap();
        for index in [0, NONCE_LEN, blob.len() - 1] {
            let mut tampered = blob.clone();
            tampered[index] ^= 1;
            let text = format!("v1:{}", BASE64.encode(&tampered));
            assert!(
                matches!(open(&key, "id", &text), Err(CredentialError::Undecryptable)),
                "byte {index}"
            );
        }
        blob.truncate(NONCE_LEN + 3);
        let text = format!("v1:{}", BASE64.encode(&blob));
        assert!(open(&key, "id", &text).is_err());
        for broken in ["", "v1:", "v1:!!!", "v2:AAAA", "plain text", "v1:AAAA"] {
            assert!(open(&key, "id", broken).is_err(), "{broken}");
        }
    }

    #[test]
    fn ciphertext_is_bound_to_the_location_id() {
        let key = key();
        let sealed = seal(&key, "first", &Secret::new("secret")).unwrap();
        assert!(matches!(
            open(&key, "second", &sealed),
            Err(CredentialError::Undecryptable)
        ));
    }

    #[test]
    fn every_save_uses_a_new_nonce() {
        let key = key();
        let secret = Secret::new("same");
        let sealed: BTreeSet<_> = (0..32)
            .map(|_| seal(&key, "id", &secret).unwrap())
            .collect();
        assert_eq!(sealed.len(), 32);
        let nonces: BTreeSet<_> = sealed
            .iter()
            .map(|text| BASE64.decode(&text[3..]).unwrap()[..NONCE_LEN].to_vec())
            .collect();
        assert_eq!(nonces.len(), 32);
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn key_file_is_created_private_and_reused() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join("data")
            .join("lcmd")
            .join(KEY_FILE_NAME);
        assert!(matches!(
            CredentialKey::load(&path),
            Err(CredentialError::KeyMissing)
        ));
        let created = CredentialKey::load_or_create(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap().len(), KEY_LEN);
        #[cfg(unix)]
        {
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
        let reused = CredentialKey::load_or_create(&path).unwrap();
        assert_eq!(*created.0, *reused.0);
        let sealed = seal(&created, "id", &Secret::new("x")).unwrap();
        assert_eq!(open(&reused, "id", &sealed).unwrap().expose(), "x");
        // No temporary files are left behind.
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        assert_eq!(format!("{created:?}"), "CredentialKey(<redacted>)");
    }

    #[test]
    fn damaged_key_file_is_reported_then_replaced_on_save() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(KEY_FILE_NAME);
        fs::write(&path, b"short").unwrap();
        assert!(matches!(
            CredentialKey::load(&path),
            Err(CredentialError::KeyCorrupt)
        ));
        let key = CredentialKey::load_or_create(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), key.0.to_vec());
        assert_eq!(
            fs::read(directory.path().join("credentials.key.damaged")).unwrap(),
            b"short"
        );
    }

    fn location(id: &str) -> NetworkLocation {
        NetworkLocation {
            id: id.to_owned(),
            name: id.to_owned(),
            uri: "sftp://host/".to_owned(),
            credential: CredentialMode::Stored,
            ..NetworkLocation::default()
        }
    }

    #[test]
    fn settings_store_seals_into_locations_and_never_writes_plaintext() {
        let directory = tempfile::tempdir().unwrap();
        let key_path = directory.path().join(KEY_FILE_NAME);
        let mut config = crate::Config::default();
        config.network.locations = vec![location("aaa"), location("bbb")];
        let mut store = EncryptedSettingsStore::new(key_path.clone(), &config.network.locations);
        store
            .set("aaa", "aaa", &Secret::new("plaintext-password-1"))
            .unwrap();
        assert!(store.is_changed());
        store.apply_to(&mut config.network.locations);
        assert!(config.network.locations[0].secret.is_some());
        assert_eq!(config.network.locations[1].secret, None);

        let text = toml::to_string_pretty(&config).unwrap();
        assert!(!text.contains("plaintext-password-1"), "{text}");
        assert!(text.contains("secret = \"v1:"), "{text}");
        assert!(!format!("{config:?}").contains("plaintext-password-1"));

        let reloaded: crate::Config = toml::from_str(&text).unwrap();
        let store = EncryptedSettingsStore::new(key_path.clone(), &reloaded.network.locations);
        assert_eq!(
            store.get("aaa").unwrap().unwrap().expose(),
            "plaintext-password-1"
        );
        assert!(store.get("bbb").unwrap().is_none());

        // Without the key file the password is unreadable, not a crash.
        fs::remove_file(&key_path).unwrap();
        assert!(matches!(
            lookup_secret(None, &store, "aaa"),
            Lookup::Unreadable(CredentialError::KeyMissing)
        ));
    }

    #[test]
    fn deleting_a_location_secret_clears_only_that_entry() {
        let directory = tempfile::tempdir().unwrap();
        let key_path = directory.path().join(KEY_FILE_NAME);
        let mut locations = vec![location("aaa"), location("bbb")];
        let mut store = EncryptedSettingsStore::new(key_path.clone(), &locations);
        for id in ["aaa", "bbb"] {
            store_secret(
                CredentialStorage::Encrypted,
                None,
                &mut store,
                id,
                id,
                &Secret::new(id),
            )
            .unwrap();
        }
        store.apply_to(&mut locations);
        let mut store = EncryptedSettingsStore::new(key_path, &locations);
        // Meanwhile the other location was renamed: applying keeps that.
        locations[1].name = "renamed".to_owned();
        store.delete("aaa").unwrap();
        store.apply_to(&mut locations);
        assert_eq!(locations[0].secret, None);
        assert!(locations[1].secret.is_some());
        assert_eq!(locations[1].name, "renamed");
        assert_eq!(store.get("bbb").unwrap().unwrap().expose(), "bbb");
    }

    #[test]
    fn key_path_follows_the_config_override() {
        let path = credential_key_path(Some(Path::new("/tmp/lcmd-config"))).unwrap();
        assert_eq!(path, Path::new("/tmp/lcmd-config/credentials.key"));
    }
}
