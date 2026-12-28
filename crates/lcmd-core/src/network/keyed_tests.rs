use super::*;
use crate::network::Secret;
use crate::network::{
    CredentialMode, CredentialState, CredentialStorage, EncryptedSettingsStore,
    MemoryCredentialStore, ensure_location_ids, store_secret,
};

fn place(uri: &str) -> NetworkLocation {
    let mut location = NetworkLocation::new("Work", uri).unwrap();
    location.credential = CredentialMode::Stored;
    location
}

fn work() -> NetworkLocation {
    place("lcmd-plugin://files.org.example.box/")
}

/// Saves `password` as the app does.
fn save(
    storage: CredentialStorage,
    keyring: Option<&mut MemoryCredentialStore>,
    settings: &mut EncryptedSettingsStore,
    location: &mut NetworkLocation,
    key: Option<&str>,
    password: &str,
) -> Result<Backend, CredentialError> {
    let id = location.credential_id(key).unwrap();
    let backend = store_secret(
        storage,
        keyring.map(|store| store as &mut dyn CredentialStore),
        settings,
        &id,
        "Work",
        &Secret::new(password),
    )?;
    settings.apply_to(std::slice::from_mut(location));
    location.note_password(&id, backend);
    Ok(backend)
}

fn found(
    keyring: Option<&MemoryCredentialStore>,
    settings: &EncryptedSettingsStore,
    location: &NetworkLocation,
    key: Option<&str>,
) -> Option<String> {
    let keyring = keyring.map(|store| store as &dyn CredentialStore);
    match lookup_password(keyring, settings, location, key) {
        Lookup::Found { secret, .. } => Some(secret.expose().to_owned()),
        _ => None,
    }
}

#[test]
fn a_key_never_reaches_another_password() {
    let first = work();
    let id = first.id.as_str();
    let slot = first.password_slot("server").unwrap();
    let mut all = std::collections::BTreeSet::from([first.id.clone()]);
    for key in [
        "server",
        "server ",
        "Server",
        id,
        &slot,
        &format!("{id}/{slot}"),
        "../../etc/passwd",
        "/",
        "a\0b",
        "ż",
        &"x".repeat(200),
    ] {
        let credential = first.credential_id(Some(key)).unwrap();
        assert_eq!(slot_of(id, &credential).unwrap().len(), SLOT_LEN);
        assert!(all.insert(credential), "{key:?}");
    }
    for key in ["", &"x".repeat(201), &"ż".repeat(101)] {
        assert_eq!(first.credential_id(Some(key)), None);
        assert!(!first.can_keep_password(Some(key)));
    }
    // The same key of another location, plugin or file system.
    for uri in [
        "lcmd-plugin://files.org.example.box/",
        "lcmd-plugin://files.org.example.other/",
        "lcmd-plugin://more.org.example.box/",
        "lcmd-plugin://files.org.example.box/sub",
    ] {
        let other = place(uri);
        assert!(all.insert(other.credential_id(Some("server")).unwrap()));
        // Also when somebody gives it the id of the first one by hand.
        let mut same = other;
        same.id.clone_from(&first.id);
        let is_same_place = uri.starts_with("lcmd-plugin://files.org.example.box/");
        assert_eq!(
            same.password_slot("server").as_ref() == Some(&slot),
            is_same_place,
            "{uri}"
        );
    }
    assert_eq!(place("sftp://nas/").credential_id(Some("server")), None);
}

#[test]
fn passwords_are_kept_one_by_one_in_either_store_and_removed_together() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("credentials.key");
    for storage in [CredentialStorage::Automatic, CredentialStorage::Encrypted] {
        let mut keyring = MemoryCredentialStore::default();
        let mut location = work();
        let mut settings = EncryptedSettingsStore::new(path.clone(), &[]);
        for (key, password) in [(None, "own"), (Some("a"), "pw-a"), (Some("b"), "pw-b")] {
            save(
                storage,
                Some(&mut keyring),
                &mut settings,
                &mut location,
                key,
                password,
            )
            .unwrap();
        }
        let in_keyring = storage == CredentialStorage::Automatic;
        assert_eq!(keyring.len(), if in_keyring { 3 } else { 0 });
        assert_eq!(location.in_keyring, in_keyring);
        assert_eq!(location.secret.is_none(), in_keyring);
        assert_eq!(location.keyed_passwords.len(), 2);
        // Read again from what was saved.
        let text = toml::to_string(&location).unwrap();
        assert!(!text.contains("pw-") && !format!("{location:?}").contains("v1:"));
        let mut location: NetworkLocation = toml::from_str(&text).unwrap();
        let mut settings =
            EncryptedSettingsStore::new(path.clone(), std::slice::from_ref(&location));
        for (key, password) in [
            (None, Some("own")),
            (Some("a"), Some("pw-a")),
            (Some("b"), Some("pw-b")),
            (Some("c"), None),
            (Some(""), None),
            (Some(location.id.clone().as_str()), None),
        ] {
            let found = found(Some(&keyring), &settings, &location, key);
            assert_eq!(found.as_deref(), password, "{key:?}");
        }
        // An encrypted text does not open in another place.
        if !in_keyring {
            let slots: Vec<String> = location.keyed_passwords.keys().cloned().collect();
            let mut swapped = location.clone();
            let moved = swapped.keyed_passwords[&slots[0]].clone();
            swapped.keyed_passwords.insert(slots[1].clone(), moved);
            let settings =
                EncryptedSettingsStore::new(path.clone(), std::slice::from_ref(&swapped));
            let opened = ["a", "b"].map(|key| found(None, &settings, &swapped, Some(key)));
            assert_eq!(opened.iter().flatten().count(), 1);
        }

        let mut slots = location.keyed_passwords.clone();
        let id = location.id.clone();
        forget_keyed(Some(&mut keyring), &mut settings, &id, &mut slots).unwrap();
        settings.apply_to(std::slice::from_mut(&mut location));
        location
            .keyed_passwords
            .retain(|slot, _| slots.contains_key(slot));
        assert!(slots.is_empty() && location.keyed_passwords.is_empty());
        assert_eq!(keyring.len(), usize::from(in_keyring), "its own one stays");
        assert_eq!(
            found(Some(&keyring), &settings, &location, None).as_deref(),
            Some("own")
        );
        assert_eq!(found(Some(&keyring), &settings, &location, Some("a")), None);
    }
}

#[test]
fn a_password_moves_between_the_stores() {
    let directory = tempfile::tempdir().unwrap();
    let mut keyring = MemoryCredentialStore::default();
    let mut location = work();
    let mut settings = EncryptedSettingsStore::new(directory.path().join("key"), &[]);
    for storage in [
        CredentialStorage::Encrypted,
        CredentialStorage::Automatic,
        CredentialStorage::Encrypted,
    ] {
        save(
            storage,
            Some(&mut keyring),
            &mut settings,
            &mut location,
            Some("a"),
            "pw",
        )
        .unwrap();
        let sealed = storage == CredentialStorage::Encrypted;
        assert_eq!(keyring.is_empty(), sealed);
        assert!(
            location
                .keyed_passwords
                .values()
                .all(|v| is_sealed(v) == sealed)
        );
        assert_eq!(
            location.credential_state(),
            if sealed {
                CredentialState::EncryptedSettings
            } else {
                CredentialState::Keyring
            }
        );
    }
    let refused = save(
        CredentialStorage::Never,
        Some(&mut keyring),
        &mut settings,
        &mut location,
        Some("b"),
        "pw",
    );
    assert!(matches!(refused, Err(CredentialError::StorageDisabled)));
    assert!(keyring.is_empty() && location.keyed_passwords.len() == 1);
}

#[test]
fn a_keyring_that_does_not_answer_leaves_its_passwords_listed() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("key");
    let mut keyring = MemoryCredentialStore::default();
    let mut location = work();
    let mut settings = EncryptedSettingsStore::new(path, &[]);
    save(
        CredentialStorage::Automatic,
        Some(&mut keyring),
        &mut settings,
        &mut location,
        Some("a"),
        "pw",
    )
    .unwrap();
    save(
        CredentialStorage::Automatic,
        None,
        &mut settings,
        &mut location,
        Some("b"),
        "pw",
    )
    .unwrap();
    keyring.unavailable = true;
    for keyring in [None, Some(&mut keyring)] {
        let mut slots = location.keyed_passwords.clone();
        let result = forget_keyed(
            keyring.map(|store| store as &mut dyn CredentialStore),
            &mut settings,
            &location.id,
            &mut slots,
        );
        assert!(matches!(result, Err(CredentialError::Unavailable)));
        assert!(slots.contains_key(&location.password_slot("a").unwrap()));
    }
}

#[test]
fn the_number_of_keys_is_limited() {
    let mut location = work();
    for number in 0..MAX_KEYED_PASSWORDS {
        let id = location.credential_id(Some(&number.to_string())).unwrap();
        location.note_password(&id, Backend::Keyring);
    }
    assert_eq!(location.keyed_passwords.len(), MAX_KEYED_PASSWORDS);
    assert!(!location.can_keep_password(Some("one more")));
    assert!(location.can_keep_password(Some("7")), "one it has");
    assert!(location.can_keep_password(None));
}

#[test]
fn a_copy_and_a_new_id_have_no_passwords() {
    let mut location = work();
    let id = location.credential_id(Some("a")).unwrap();
    location.note_password(&id, Backend::Keyring);
    assert!(location.has_saved_password() && !location.has_own_password());
    assert!(!location.duplicate().unwrap().has_saved_password());
    let mut twice = [location.clone(), location];
    ensure_location_ids(&mut twice).unwrap();
    assert!(twice[0].has_saved_password() && !twice[1].has_saved_password());
}
