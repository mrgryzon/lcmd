use super::*;
use crate::network::MemoryCredentialStore;

struct Case {
    folder: tempfile::TempDir,
    keyring: MemoryCredentialStore,
    saved: PluginPasswords,
}

impl Case {
    fn new() -> Self {
        Self {
            folder: tempfile::tempdir().unwrap(),
            keyring: MemoryCredentialStore::default(),
            saved: PluginPasswords::default(),
        }
    }

    fn key_path(&self) -> PathBuf {
        self.folder.path().join("credentials.key")
    }

    fn store(
        &mut self,
        storage: CredentialStorage,
        plugin: &str,
        key: &str,
        text: &str,
    ) -> Result<Backend, CredentialError> {
        let key_path = self.key_path();
        store(
            storage,
            Some(&mut self.keyring),
            key_path,
            &mut self.saved,
            plugin,
            key,
            "Notes: Token",
            &Secret::new(text),
        )
    }

    fn found(&self, plugin: &str, key: &str) -> Option<String> {
        found(self.lookup(plugin, key))
    }

    fn lookup(&self, plugin: &str, key: &str) -> Lookup {
        lookup(
            Some(&self.keyring),
            self.key_path(),
            &self.saved,
            plugin,
            key,
        )
    }
}

fn found(lookup: Lookup) -> Option<String> {
    match lookup {
        Lookup::Found { secret, .. } => Some(secret.expose().to_owned()),
        _ => None,
    }
}

/// Counts reads, to see that none happens.
struct Unread(MemoryCredentialStore);

impl CredentialStore for Unread {
    fn backend(&self) -> Backend {
        self.0.backend()
    }
    fn get(&self, _: &str) -> Result<Option<Secret>, CredentialError> {
        panic!("the password was read")
    }
    fn set(&mut self, id: &str, label: &str, secret: &Secret) -> Result<(), CredentialError> {
        self.0.set(id, label, secret)
    }
    fn delete(&mut self, id: &str) -> Result<(), CredentialError> {
        self.0.delete(id)
    }
    fn contains(&self, id: &str) -> Result<bool, CredentialError> {
        self.0.contains(id)
    }
}

#[test]
fn passwords_go_where_the_setting_says_and_can_be_removed() {
    use CredentialStorage::{Automatic, Encrypted, Never};
    let mut case = Case::new();
    assert!(matches!(
        case.store(Never, "notes", "token", "s3cret"),
        Err(CredentialError::StorageDisabled)
    ));
    assert_eq!(case.saved, PluginPasswords::default());

    case.store(Automatic, "notes", "token", "s3cret").unwrap();
    assert_eq!(case.keyring.len(), 1);
    assert_eq!(case.found("notes", "token").as_deref(), Some("s3cret"));

    // Moved to the settings, and out of the keyring.
    case.store(Encrypted, "notes", "token", "n3w").unwrap();
    assert!(case.keyring.is_empty());
    assert_eq!(case.found("notes", "token").as_deref(), Some("n3w"));

    // No keyring answers.
    case.keyring.unavailable = true;
    let backend = case.store(Automatic, "notes", "other", "0ther").unwrap();
    assert_eq!(backend, Backend::EncryptedSettings);
    assert_eq!(case.found("notes", "other").as_deref(), Some("0ther"));
    let text = toml::to_string(&case.saved).unwrap();
    for secret in ["n3w", "0ther", "s3cret"] {
        assert!(!text.contains(secret), "{text}");
        assert!(!format!("{:?}", case.saved).contains(secret));
    }

    forget(None, &mut case.saved, "notes", "token").unwrap();
    assert_eq!(case.found("notes", "token"), None);
    assert_eq!(case.found("notes", "other").as_deref(), Some("0ther"));
}

#[test]
fn a_password_is_known_to_be_saved_without_reading_it() {
    let mut case = Case::new();
    let mut keyring = Unread(std::mem::take(&mut case.keyring));
    let path = case.key_path();
    for (storage, key) in [
        (CredentialStorage::Automatic, "ring"),
        (CredentialStorage::Encrypted, "file"),
    ] {
        store(
            storage,
            Some(&mut keyring),
            path.clone(),
            &mut case.saved,
            "notes",
            key,
            "L",
            &Secret::new("s3cret"),
        )
        .unwrap();
        // Also when the key is gone, which reading would need.
        let _ = std::fs::remove_file(&path);
        assert!(is_saved(Some(&keyring), &case.saved, "notes", key), "{key}");
        assert!(!is_saved(Some(&keyring), &case.saved, "other", key));
    }
    assert!(!is_saved(Some(&keyring), &case.saved, "notes", "none"));
    // The user removed it with another program.
    keyring
        .delete(&credential_id("notes", "ring").unwrap())
        .unwrap();
    assert!(!is_saved(Some(&keyring), &case.saved, "notes", "ring"));
    keyring.0.unavailable = true;
    assert!(is_saved(Some(&keyring), &case.saved, "notes", "ring"));
}

#[test]
fn a_plugin_reaches_no_password_of_another_one_or_of_a_location() {
    for storage in [CredentialStorage::Automatic, CredentialStorage::Encrypted] {
        let mut case = Case::new();
        case.store(storage, "notes", "token", "s3cret").unwrap();
        for (plugin, key) in [
            ("other", "token"),
            ("notes", "token2"),
            ("Notes", "token"),
            ("notes", "TOKEN"),
            ("notes ", "token"),
            ("notes/token", ""),
            ("note", "s.token"),
            ("notes.token", "token"),
            ("", "token"),
            ("notes\0", "token"),
            ("../notes", "token"),
        ] {
            assert_eq!(case.found(plugin, key), None, "{plugin:?} {key:?}");
            // Nor when an entry of the file claims that there is one.
            let entry = case.saved.clone();
            for kept in [
                KeptIn::Keyring,
                entry
                    .find("notes", "token")
                    .expect("a copy of the encrypted text"),
            ] {
                let mut claimed = case.saved.clone();
                claimed.note(plugin, key, kept);
                let result = lookup(Some(&case.keyring), case.key_path(), &claimed, plugin, key);
                assert_eq!(found(result), None, "{plugin:?} {key:?}");
            }
        }
        assert_eq!(case.found("notes", "token").as_deref(), Some("s3cret"));
    }
    // The ids of locations are of another form.
    let id = credential_id("notes", "token").unwrap();
    assert_ne!(Some(&id), credential_id("notes", "token2").as_ref());
    assert!(id.starts_with("plugin-setting/") && !id.contains("notes"));
    for (plugin, key) in [("Notes", "a"), ("notes", ""), ("a/b", "c"), ("a", "b\0")] {
        assert_eq!(credential_id(plugin, key), None);
    }
}

#[test]
fn a_plugin_put_under_the_same_id_has_the_same_password() {
    // Allowed: it runs only after the user has trusted it.
    let mut case = Case::new();
    case.store(CredentialStorage::Automatic, "notes", "token", "s3cret")
        .unwrap();
    let text = toml::to_string(&case.saved).unwrap();
    case.saved = toml::from_str(&text).unwrap();
    assert_eq!(case.found("notes", "token").as_deref(), Some("s3cret"));
}

#[test]
fn all_passwords_of_a_plugin_are_removed_also_when_one_cannot_be() {
    let mut case = Case::new();
    case.store(CredentialStorage::Automatic, "gone", "ring", "a")
        .unwrap();
    case.store(CredentialStorage::Encrypted, "gone", "file", "b")
        .unwrap();
    case.store(CredentialStorage::Automatic, "notes", "token", "c")
        .unwrap();
    case.saved.note("gone", "By Hand", KeptIn::Keyring);
    assert!(forget_all(None, &mut case.saved, "gone").is_err());
    // It is still listed, so that it can be removed later.
    assert_eq!(case.saved.keys("gone").collect::<Vec<_>>(), ["ring"]);
    forget_all(Some(&mut case.keyring), &mut case.saved, "gone").unwrap();
    assert_eq!(case.saved.keys("gone").count(), 0);
    assert_eq!(case.keyring.len(), 1);
    assert_eq!(case.found("notes", "token").as_deref(), Some("c"));
}

#[test]
fn a_keyring_that_does_not_answer_is_no_missing_password() {
    let mut case = Case::new();
    case.store(CredentialStorage::Automatic, "notes", "token", "s3cret")
        .unwrap();
    case.keyring.unavailable = true;
    assert!(matches!(
        case.lookup("notes", "token"),
        Lookup::Unreadable(CredentialError::Unavailable)
    ));
    assert!(matches!(case.lookup("notes", "x"), Lookup::Missing));
}
