use super::*;
use proptest::prelude::*;

fn location(uri: &str, key: Option<&str>) -> NetworkLocation {
    NetworkLocation {
        id: "0123456789abcdef0123456789abcdef".to_owned(),
        name: "NAS".to_owned(),
        uri: uri.to_owned(),
        username: Some("alice".to_owned()),
        key_file: key.map(ToOwned::to_owned),
        ..NetworkLocation::default()
    }
}

const ALIAS: &str = "lcmd-0123456789abcdef0123456789abcdef";

#[test]
fn aliases_are_valid_host_names_named_after_the_location() {
    assert_eq!(alias_host("0123456789abcdef0123456789abcdef"), ALIAS);
    for id in ["", "Hand Edited!", "../x", "ABC"] {
        let alias = alias_host(id);
        assert!(alias.starts_with(ALIAS_PREFIX), "{alias}");
        assert!(
            alias
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
            "{alias}"
        );
        assert_eq!(alias, alias_host(id), "stable");
    }
    assert_ne!(alias_host("a b"), alias_host("a c"));
}

#[test]
fn only_sftp_locations_with_a_key_get_an_alias() {
    assert_eq!(
        SshAlias::for_location(&location("sftp://nas:2222/home", Some("~/.ssh/nas"))),
        Some(SshAlias {
            alias: ALIAS.to_owned(),
            host: "nas".to_owned(),
            port: Some(2222),
            user: Some("alice".to_owned()),
            key_file: "~/.ssh/nas".to_owned(),
            identities_only: false,
        })
    );
    assert_eq!(SshAlias::for_location(&location("sftp://nas/", None)), None);
    assert_eq!(
        SshAlias::for_location(&location("sftp://nas/", Some("  "))),
        None
    );
    assert_eq!(
        SshAlias::for_location(&location("smb://nas/share", Some("/k"))),
        None
    );
    assert_eq!(
        SshAlias::for_location(&location("sftp://nas/", Some("relative/key"))),
        None
    );
}

#[test]
fn the_generated_block_names_the_key_and_leaves_the_agent_to_the_user() {
    let mut alias = SshAlias::for_location(&location(
        "sftp://nas.example.org:2222/",
        Some("/home/me/my keys/100%"),
    ))
    .unwrap();
    assert_eq!(
        alias.block(),
        format!(
            "Host {ALIAS}\n  HostName nas.example.org\n  Port 2222\n  User alice\n  \
             IdentityFile \"/home/me/my keys/100%%\"\n"
        )
    );
    // IdentitiesOnly only when asked; a user name ssh_config cannot hold plainly is left to GVfs's `-l`.
    alias.identities_only = true;
    alias.port = None;
    alias.user = Some("a b".to_owned());
    assert_eq!(
        alias.block(),
        format!(
            "Host {ALIAS}\n  HostName nas.example.org\n  \
             IdentityFile \"/home/me/my keys/100%%\"\n  IdentitiesOnly yes\n"
        )
    );
    let text = generated_config(&[alias.clone(), alias]);
    assert!(text.starts_with("# Written by lcmd"), "{text}");
    assert_eq!(text.matches("\nHost ").count(), 2);
}

#[test]
fn key_paths_must_be_host_paths() {
    assert_eq!(check_key_path("/home/me/.ssh/id_ed25519"), Ok(()));
    assert_eq!(check_key_path("~/.ssh/id_ed25519"), Ok(()));
    assert_eq!(
        check_key_path(".ssh/id_ed25519"),
        Err(KeyPathProblem::NotAbsolute)
    );
    assert_eq!(
        check_key_path("/home/me/\"key\""),
        Err(KeyPathProblem::InvalidCharacters)
    );
    assert_eq!(
        check_key_path("/home/me/key\nIdentityFile /x"),
        Err(KeyPathProblem::InvalidCharacters)
    );
    // The Flatpak's file chooser gives document portal paths for files
    // outside the sandbox's reach: ssh on the host cannot read them.
    for path in [
        "/run/user/1000/doc/7a3f12c4/id_ed25519",
        "/run/flatpak/doc/7a3f12c4/id_ed25519",
    ] {
        assert!(is_document_portal_path(Path::new(path)), "{path}");
        assert_eq!(check_key_path(path), Err(KeyPathProblem::DocumentPortal));
    }
    for path in [
        "/run/user/1000/gvfs/x",
        "/run/user/me/doc/x",
        "/home/me/run/user/1000/doc/x",
        "/run/user/1000/document",
    ] {
        assert!(!is_document_portal_path(Path::new(path)), "{path}");
    }
    assert_ne!(KeyPathProblem::DocumentPortal.message(), "");
    assert_eq!(
        expand_key_path("~/.ssh/k", Path::new("/home/me")),
        Path::new("/home/me/.ssh/k")
    );
    assert_eq!(
        expand_key_path("/k", Path::new("/home/me")),
        Path::new("/k")
    );
}

#[cfg(windows)]
#[test]
fn windows_key_paths_have_a_drive_or_start_at_home() {
    for path in [
        r"C:\Users\me\.ssh\id_ed25519",
        "C:/Users/me/.ssh/id_ed25519",
        r"\\server\share\id_ed25519",
        r"~\.ssh\id_ed25519",
        "~/.ssh/id_ed25519",
    ] {
        assert_eq!(check_key_path(path), Ok(()), "{path}");
    }
    assert_eq!(
        check_key_path(r".ssh\id_ed25519"),
        Err(KeyPathProblem::NotAbsolute)
    );
    assert_eq!(
        check_key_path(r"C:.ssh\id_ed25519"),
        Err(KeyPathProblem::NotAbsolute)
    );
    assert_eq!(
        expand_key_path(r"~\.ssh\k", Path::new(r"C:\Users\me")),
        Path::new(r"C:\Users\me\.ssh\k")
    );
}

#[test]
fn the_include_goes_on_top_once() {
    assert_eq!(
        with_include("").as_deref(),
        Some("Include ~/.ssh/config.d/lcmd\n")
    );
    let user = "Host *\n  ServerAliveInterval 30\n";
    let added = with_include(user).unwrap();
    assert_eq!(added, format!("{INCLUDE_LINE}\n\n{user}"));
    assert_eq!(with_include(&added), None, "idempotent");
    assert!(has_include("  include   \"config.d/lcmd\"\n"));
    assert!(!has_include("# Include ~/.ssh/config.d/lcmd-other\n"));
}

#[test]
fn adding_the_include_keeps_a_backup_and_creates_private_files() {
    let home = tempfile::tempdir().unwrap();
    // No ~/.ssh at all: created private.
    add_include(home.path()).unwrap();
    let config = user_config_path(home.path());
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        format!("{INCLUDE_LINE}\n")
    );
    assert!(!backup_path(home.path()).exists(), "nothing to back up");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&config), 0o600);
        assert_eq!(mode(config.parent().unwrap()), 0o700);
        // An existing file keeps its mode.
        std::fs::write(&config, "Host x\n").unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o640)).unwrap();
        add_include(home.path()).unwrap();
        assert_eq!(mode(&config), 0o640);
        assert_eq!(
            std::fs::read_to_string(backup_path(home.path())).unwrap(),
            "Host x\n"
        );
        assert_eq!(mode(&backup_path(home.path())), 0o600);
        let before = std::fs::read_to_string(&config).unwrap();
        add_include(home.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
    }

    // A file of lcmd 0.5.0, whose blocks had AddKeysToAgent, is rewritten.
    let alias = SshAlias::for_location(&location("sftp://nas/", Some("~/.ssh/nas"))).unwrap();
    let current = generated_config(&[alias]);
    let old = format!("{current}  AddKeysToAgent yes\n");
    assert!(write_generated_config(home.path(), &old).unwrap());
    assert!(write_generated_config(home.path(), &current).unwrap());
    let written = std::fs::read_to_string(generated_config_path(home.path())).unwrap();
    assert!(!written.contains("AddKeysToAgent"), "{written}");

    // The generated file is written only when it changes.
    assert!(write_generated_config(home.path(), "a\n").unwrap());
    assert!(!write_generated_config(home.path(), "a\n").unwrap());
    assert!(write_generated_config(home.path(), "b\n").unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = generated_config_path(home.path());
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    remove_generated_config(home.path()).unwrap();
    remove_generated_config(home.path()).unwrap();
}

#[test]
fn the_alias_is_active_when_ssh_resolves_it() {
    let alias = SshAlias::for_location(&location("sftp://nas:2222/", Some("/k"))).unwrap();
    let config = |output: &str| {
        super::super::ssh::parse_effective_config(output, Path::new("/home/me"), "me")
    };
    assert!(alias_active(&alias, &config("hostname NAS\nport 2222\n")));
    // Without the Include, ssh takes the alias for a host name.
    assert!(!alias_active(
        &alias,
        &config(&format!("hostname {ALIAS}\nport 22\n"))
    ));
    assert!(!alias_active(&alias, &config("hostname nas\nport 22\n")));
}

#[test]
fn panels_show_the_real_host_and_typed_addresses_use_the_alias() {
    let saved = location("sftp://nas:2222/home/alice", Some("/k"));
    let aliases = aliases(std::slice::from_ref(&saved));
    assert_eq!(
        location_mount_uri(&saved),
        format!("sftp://alice@{ALIAS}/home/alice")
    );
    assert_eq!(
        location_mount_uri(&location("sftp://nas:2222/", None)),
        "sftp://alice@nas:2222/"
    );
    assert_eq!(
        shown_uri(&format!("sftp://alice@{ALIAS}/home/alice/a%20b"), &aliases).as_deref(),
        Some("sftp://alice@nas:2222/home/alice/a%20b")
    );
    assert_eq!(
        shown_uri(&format!("sftp://{ALIAS}"), &aliases).as_deref(),
        Some("sftp://nas:2222")
    );
    assert_eq!(shown_uri("sftp://alice@nas:2222/", &aliases), None);
    assert_eq!(shown_uri("sftp://lcmd-unknown/", &aliases), None);
    assert_eq!(shown_uri(&format!("smb://{ALIAS}/"), &aliases), None);

    assert_eq!(
        aliased_uri("sftp://alice@nas:2222/tmp", &aliases).as_deref(),
        Some(format!("sftp://alice@{ALIAS}/tmp").as_str())
    );
    assert_eq!(
        aliased_uri("sftp://nas:2222/tmp", &aliases).as_deref(),
        Some(format!("sftp://alice@{ALIAS}/tmp").as_str())
    );
    assert_eq!(aliased_uri("sftp://bob@nas:2222/tmp", &aliases), None);
    assert_eq!(aliased_uri("sftp://alice@nas/tmp", &aliases), None);
    assert_eq!(
        alias_of_uri(&format!("sftp://alice@{ALIAS}/x"), &aliases),
        aliases.first()
    );

    assert_eq!(
        shown_text(&format!("alice on {ALIAS}"), &aliases),
        "alice on nas:2222"
    );
    assert_eq!(
        shown_text(&format!("sftp://alice@{ALIAS}/x"), &aliases),
        "sftp://alice@nas:2222/x"
    );
    assert!(matches!(
        shown_text("/home/me", &aliases),
        std::borrow::Cow::Borrowed("/home/me")
    ));

    // IPv6 hosts keep their brackets.
    let six = location("sftp://[::1]:2222/", Some("/k"));
    let aliases = super::aliases(&[six]);
    assert_eq!(
        shown_uri(&format!("sftp://{ALIAS}/x"), &aliases).as_deref(),
        Some("sftp://[::1]:2222/x")
    );
}

proptest! {
    /// Whatever the path, the generated block is one `Host` block whose
    /// `IdentityFile` line cannot end early or start another option.
    #[test]
    fn key_paths_cannot_inject_options(path in "[/~][ -~\\n\\t\"]{0,40}") {
        let mut saved = location("sftp://nas/", Some(&path));
        saved.identities_only = false;
        if let Some(alias) = SshAlias::for_location(&saved) {
            let block = alias.block();
            prop_assert_eq!(block.lines().count(), 4);
            prop_assert_eq!(block.matches('"').count(), 2);
            prop_assert!(!block.contains("IdentitiesOnly"));
        }
    }

    /// Mapping an alias URI to the real host and back gives the alias URI.
    #[test]
    fn shown_and_aliased_uris_round_trip(path in "(/[a-z0-9%]{0,8}){0,3}", port in 1_u16..) {
        let saved = location(&format!("sftp://nas:{port}/"), Some("/k"));
        let aliases = aliases(&[saved]);
        let uri = format!("sftp://alice@{ALIAS}{path}");
        let shown = shown_uri(&uri, &aliases).unwrap();
        prop_assert_eq!(aliased_uri(&shown, &aliases), Some(uri));
    }
}

#[test]
fn saved_uris_name_the_real_host_and_mounted_ones_the_alias() {
    let aliases = aliases(&[location("sftp://nas:2222/home", Some("~/.ssh/nas"))]);
    let alias_uri = format!("sftp://alice@{ALIAS}/home/alice/docs");
    let real = "sftp://alice@nas:2222/home/alice/docs";
    assert_eq!(real_uri(&alias_uri, &aliases), real);
    assert_eq!(mount_uri(real, &aliases), alias_uri);
    // Without the user, the location's user is added.
    assert_eq!(
        mount_uri("sftp://nas:2222/x", &aliases),
        format!("sftp://alice@{ALIAS}/x")
    );
    // Anything else is unchanged.
    for other in [
        "sftp://alice@other:2222/x",
        "sftp://alice@nas/x",
        "smb://nas/share",
        "/home/alice",
    ] {
        assert_eq!(real_uri(other, &aliases), other);
        assert_eq!(mount_uri(other, &aliases), other);
    }
    // A removed key file or location: the real URI mounts directly, and an
    // unknown alias stays as it is.
    assert_eq!(mount_uri(real, &[]), real);
    assert_eq!(real_uri(&alias_uri, &[]), alias_uri);
}

#[test]
fn the_registry_maps_both_ways() {
    let (alias, real) = set_test_registry();
    assert_eq!(
        to_real_uri(&format!("{alias}/srv/data")),
        format!("{real}/srv/data")
    );
    assert_eq!(
        to_mount_uri(&format!("{real}/srv/data")),
        format!("{alias}/srv/data")
    );
    assert_eq!(to_mount_uri("SFTP://elsewhere/x"), "SFTP://elsewhere/x");
    assert_eq!(to_real_uri("/local/path"), "/local/path");
}

#[test]
fn a_probe_leaves_the_generated_file_as_it_was() {
    let home = tempfile::tempdir().unwrap();
    let path = generated_config_path(home.path());
    let seen = |probe: &SshAlias| {
        let text = std::fs::read_to_string(generated_config_path(home.path())).unwrap();
        assert!(text.contains(&probe.block()), "{text}");
        text
    };
    // Nothing there before: nothing there afterwards.
    with_probe(home.path(), &[], seen).unwrap();
    assert!(!home.path().join(".ssh").exists());
    // A file of another content is back as it was, and the saved aliases are
    // there while the probe runs.
    write_generated_config(home.path(), "old\n").unwrap();
    let saved = SshAlias::for_location(&location("sftp://nas", Some("~/.ssh/nas"))).unwrap();
    let during = with_probe(home.path(), std::slice::from_ref(&saved), seen).unwrap();
    assert!(during.contains(&saved.block()), "{during}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "old\n");
    assert!(!user_config_path(home.path()).exists(), "never touched");
}
