use super::*;
use proptest::prelude::*;

const FINGERPRINT: &str = "SHA256:Umo5OSPLU7exL/Zfh5EGpsx9bDTMbOYPgzCiDQxy39Q";

fn choices() -> Vec<String> {
    vec!["Log In Anyway".to_owned(), "Cancel Login".to_owned()]
}

fn unknown_host_message(host: &str, fingerprint: &str) -> String {
    UNKNOWN_HOST_FORMAT
        .replacen("%s", host, 1)
        .replacen("%s", fingerprint, 1)
}

#[test]
fn formats_give_back_their_arguments() {
    assert_eq!(
        match_format(
            "Enter passphrase for “alice” on “nas”:",
            "Enter passphrase for “%s” on “%s”:"
        ),
        Some(vec!["alice".to_owned(), "nas".to_owned()])
    );
    // Translations may reorder the arguments.
    assert_eq!(
        match_format("Auf “nas” für “alice”", "Auf “%2$s” für “%1$s”"),
        Some(vec!["alice".to_owned(), "nas".to_owned()])
    );
    assert_eq!(match_format("100% done", "100%% done"), Some(vec![]));
    assert_eq!(match_format("Something else", "Enter “%s”"), None);
    assert_eq!(match_format("Enter “x” and more", "Enter “%s”"), None);
    assert_eq!(match_format("ab", "%s%s"), None, "touching conversions");
    assert_eq!(match_format("x", "%d"), None, "other conversions");
}

#[test]
fn a_key_passphrase_request_is_told_from_a_password_request() {
    let texts = GvfsTexts::english();
    let passphrase =
        "Authentication Required\nEnter passphrase for secure key for “alice” on “nas”:";
    assert_eq!(
        classify_password_request(passphrase, false, &texts),
        PasswordRequest::KeyPassphrase {
            host: Some("nas".to_owned())
        }
    );
    let host_only = "Authentication Required\nEnter passphrase for secure key for “nas”:";
    assert_eq!(
        classify_password_request(host_only, false, &texts),
        PasswordRequest::KeyPassphrase {
            host: Some("nas".to_owned())
        }
    );
    for login in [
        "Authentication Required\nEnter password for “alice” on “nas”:",
        "Authentication Required\nEnter user and password for “nas”:",
        "Enter verification code for alice on nas",
        "Password for build",
    ] {
        assert_eq!(
            classify_password_request(login, false, &texts),
            PasswordRequest::Login,
            "{login}"
        );
    }
    // GVfs never asks for a user name with a passphrase.
    assert_eq!(
        classify_password_request(passphrase, true, &texts),
        PasswordRequest::Login
    );
}

#[test]
fn translated_gvfs_messages_are_recognised() {
    let texts = GvfsTexts::with_translations(|text| match text {
        PASSPHRASE_FORMAT => {
            "Authentifizierung erforderlich\nSchlüssel-Kennwort für “%s”:".to_owned()
        }
        CANCEL_CHOICE => "Anmeldung abbrechen".to_owned(),
        HOST_KEY_FAILED => "Überprüfung des Rechnerschlüssels schlug fehl".to_owned(),
        other => other.to_owned(),
    });
    assert_eq!(
        texts.passphrase.len(),
        3,
        "no duplicates of untranslated texts"
    );
    assert_eq!(
        classify_password_request(
            "Authentifizierung erforderlich\nSchlüssel-Kennwort für “nas”:",
            false,
            &texts
        ),
        PasswordRequest::KeyPassphrase {
            host: Some("nas".to_owned())
        }
    );
    let question = classify_question(
        &unknown_host_message("nas", FINGERPRINT),
        &[
            "Trotzdem anmelden".to_owned(),
            "Anmeldung abbrechen".to_owned(),
        ],
        &texts,
    );
    assert_eq!(question.safe_choice, Some(1));
    assert_eq!(
        classify_failure("Überprüfung des Rechnerschlüssels schlug fehl", &texts),
        FailureKind::HostKeyChanged
    );
}

#[test]
fn an_unknown_host_key_question_shows_the_fingerprint_and_defaults_to_cancel() {
    let question = classify_question(
        &unknown_host_message("nas", FINGERPRINT),
        &choices(),
        &GvfsTexts::english(),
    );
    assert_eq!(question.kind, QuestionKind::UnknownHostKey);
    assert_eq!(question.host.as_deref(), Some("nas"));
    assert_eq!(question.fingerprint.as_deref(), Some(FINGERPRINT));
    assert_eq!(question.choices, choices(), "exactly GVfs's choices");
    assert_eq!(question.safe_choice, Some(1));
}

#[test]
fn a_fingerprint_gvfs_could_not_read_is_not_shown() {
    // GVfs cannot parse OpenSSH 10's "key fingerprint is: SHA256:…" line and
    // passes on "???".
    let question = classify_question(
        &unknown_host_message("nas", "???"),
        &choices(),
        &GvfsTexts::english(),
    );
    assert_eq!(question.kind, QuestionKind::UnknownHostKey);
    assert_eq!(question.fingerprint, None);
    assert_eq!(question.safe_choice, Some(1));
}

#[test]
fn a_host_key_mismatch_is_recognised() {
    let message = IP_MISMATCH_FORMAT
        .replacen("%s", "nas", 1)
        .replacen("%s", "192.0.2.7", 1);
    let question = classify_question(&message, &choices(), &GvfsTexts::english());
    assert_eq!(question.kind, QuestionKind::HostKeyMismatch);
    assert_eq!(question.address.as_deref(), Some("192.0.2.7"));
    assert_eq!(question.safe_choice, Some(1));
}

#[test]
fn other_questions_have_a_safe_choice_only_when_one_is_named_cancel() {
    let texts = GvfsTexts::english();
    let question = classify_question("Continue?", &["Yes".to_owned(), "No".to_owned()], &texts);
    assert_eq!(question.kind, QuestionKind::Other);
    assert_eq!(question.safe_choice, None);
    let question = classify_question("The certificate is not trusted.", &choices(), &texts);
    assert_eq!(question.safe_choice, Some(1));
}

#[test]
fn fingerprints_are_found_in_text() {
    assert_eq!(
        find_fingerprint(&format!("key fingerprint is: {FINGERPRINT}\r\n")).as_deref(),
        Some(FINGERPRINT)
    );
    let md5 = "MD5:16:27:ac:a5:76:28:2d:36:63:1b:56:4d:eb:df:a6:48";
    assert_eq!(
        find_fingerprint(&format!("is {md5}.")).as_deref(),
        Some(md5)
    );
    assert_eq!(find_fingerprint("SHA256:short"), None);
    assert_eq!(find_fingerprint("nothing"), None);
}

proptest! {
    /// Whatever `GVfs`'s message and choices, a host key question never makes
    /// the accepting first choice the default.
    #[test]
    fn host_key_questions_never_default_to_the_first_choice(
        host in "[a-z0-9.-]{1,20}",
        fingerprint in "[A-Za-z0-9+/?]{0,50}",
        choices in proptest::collection::vec("[A-Za-z ]{0,15}", 0..4),
        mismatch in any::<bool>(),
    ) {
        let message = if mismatch {
            IP_MISMATCH_FORMAT.replacen("%s", &host, 1).replacen("%s", &fingerprint, 1)
        } else {
            unknown_host_message(&host, &fingerprint)
        };
        let mut choices = choices;
        if !choices.is_empty() {
            choices[0] = CANCEL_CHOICE.to_owned();
        }
        let question = classify_question(&message, &choices, &GvfsTexts::english());
        prop_assert_ne!(question.kind, QuestionKind::Other);
        prop_assert_ne!(question.safe_choice, Some(0));
        if choices.len() > 1 {
            prop_assert!(question.safe_choice.is_some());
        }
    }

    #[test]
    fn matching_never_panics(message in ".{0,80}", format in ".{0,40}") {
        let _ = match_format(&message, &format);
        let _ = classify_question(&message, std::slice::from_ref(&message), &GvfsTexts::english());
        let _ = classify_password_request(&message, false, &GvfsTexts::english());
    }
}

#[test]
fn failures_are_classified() {
    let texts = GvfsTexts::english();
    assert_eq!(
        classify_failure("Host key verification failed", &texts),
        FailureKind::HostKeyChanged
    );
    assert_eq!(
        classify_failure("Permission denied", &texts),
        FailureKind::PermissionDenied
    );
    assert_eq!(
        classify_failure("Connection refused by server", &texts),
        FailureKind::Other
    );
    assert_eq!(
        classify_failure("Connection failed", &texts),
        FailureKind::ConnectionFailed
    );
    assert_eq!(
        local_problems(vec![
            SshProblem::KeysRefused,
            SshProblem::NoAgent { socket: None },
            SshProblem::KeyTooOpen {
                path: PathBuf::from("/k"),
                mode: 0o644
            },
        ]),
        [SshProblem::KeyTooOpen {
            path: PathBuf::from("/k"),
            mode: 0o644
        }]
    );
    assert!(
        failed_connection_message(&[SshProblem::NoKeys]).starts_with("The connection failed.\n")
    );
}

/// Without a network, the resolver says "Temporary failure in name
/// resolution", which `GVfs` does not know: it reports only that the connection
/// failed.
#[test]
fn a_name_that_cannot_be_looked_up_is_not_a_key_problem() {
    let texts = GvfsTexts::english();
    let failed = classify_failure(CONNECTION_FAILED, &texts);
    let target = SshTarget::from_uri("sftp://nas/").unwrap();
    assert!(name_not_found(failed, &target, None, false, |_| false));
    // The server has an address: the reason is something else.
    assert!(!name_not_found(failed, &target, None, false, |_| true));
    // `ssh` looks up the `HostName` of its configuration, not the alias.
    let mut config = EffectiveConfig {
        hostname: Some("nas.example".to_owned()),
        ..EffectiveConfig::default()
    };
    assert!(!name_not_found(
        failed,
        &target,
        Some(&config),
        false,
        |host| host == "nas.example"
    ));
    // With a network `GVfs` says it itself; no need to ask again.
    let unknown = classify_failure("Hostname not known", &texts);
    assert_eq!(unknown, FailureKind::UnknownName);
    assert!(name_not_found(unknown, &target, None, false, |_| true));
    // A refused login reached the server.
    let refused = classify_failure(PERMISSION_DENIED, &texts);
    assert!(!name_not_found(refused, &target, None, false, |_| false));
    // Behind a proxy, the name may be one only the proxy knows.
    config.proxied = true;
    for kind in [failed, unknown] {
        assert!(!name_not_found(kind, &target, Some(&config), false, |_| {
            false
        }));
    }
    // A Flatpak sandbox has no mDNS, the host's `ssh` has: not finding a
    // `.local` name there decides nothing.
    config.proxied = false;
    for name in ["nas.local", "NAS.Local."] {
        config.hostname = Some(name.to_owned());
        assert!(!name_not_found(
            failed,
            &target,
            Some(&config),
            true,
            |_| false
        ));
        assert!(name_not_found(
            failed,
            &target,
            Some(&config),
            false,
            |_| false
        ));
        // What the host's `ssh` said itself stands.
        assert!(name_not_found(
            unknown,
            &target,
            Some(&config),
            true,
            |_| false
        ));
    }
    let local = SshTarget::from_uri("sftp://nas.local/").unwrap();
    assert!(!name_not_found(failed, &local, None, true, |_| false));
    for name in ["nas.example", "local", "nas.localdomain"] {
        config.hostname = Some(name.to_owned());
        assert!(name_not_found(failed, &target, Some(&config), true, |_| {
            false
        }));
    }
}

#[test]
fn targets_come_from_sftp_uris() {
    assert_eq!(
        SshTarget::from_uri("sftp://alice@nas.example:2222/home/alice"),
        Some(SshTarget {
            host: "nas.example".to_owned(),
            port: Some(2222),
            user: Some("alice".to_owned()),
        })
    );
    let plain = SshTarget::from_uri("sftp://nas/").unwrap();
    assert_eq!(plain.user, None);
    assert_eq!(plain.known_hosts_name(), "nas");
    assert_eq!(plain.config_args(), ["-G", "nas"]);
    let target = SshTarget::from_uri("sftp://alice@nas:2222/").unwrap();
    assert_eq!(target.known_hosts_name(), "[nas]:2222");
    assert_eq!(
        target.config_args(),
        ["-G", "-p", "2222", "-l", "alice", "nas"]
    );
    assert_eq!(SshTarget::from_uri("smb://nas/share"), None);
    // Nothing that ssh would read as an option.
    assert_eq!(SshTarget::from_uri("sftp://-oProxyCommand=x/"), None);
}

#[test]
fn the_effective_configuration_lists_the_key_files() {
    let output = "host nas\nhostname 192.0.2.7\nuser alice\nport 22\n\
                  identitiesonly yes\nhostkeyalias nas-key\nidentityfile ~/.ssh/id_rsa\n\
                  identityfile %d/.ssh/%h-%r\nidentityfile /keys/100%%\n\
                  identityfile ~/.ssh/id_rsa\nidentityfile /keys/%u\n";
    let config = parse_effective_config(output, Path::new("/home/me"), "me");
    assert!(config.identities_only);
    assert_eq!(config.host_key_alias.as_deref(), Some("nas-key"));
    let plain = parse_effective_config("hostkeyalias none\n", Path::new("/h"), "me");
    assert_eq!(plain.host_key_alias, None);
    assert_eq!(
        config.identity_files,
        [
            PathBuf::from("/home/me/.ssh/id_rsa"),
            PathBuf::from("/home/me/.ssh/192.0.2.7-alice"),
            PathBuf::from("/keys/100%"),
            PathBuf::from("/keys/me"),
        ]
    );
}

/// An OpenSSH private key file with `cipher` (only the header is real).
fn openssh_key(cipher: &str) -> String {
    use base64::Engine as _;
    let mut bytes = b"openssh-key-v1\0".to_vec();
    bytes.extend(u32::try_from(cipher.len()).unwrap().to_be_bytes());
    bytes.extend(cipher.as_bytes());
    bytes.extend([0; 32]);
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    let lines: Vec<&str> = encoded
        .as_bytes()
        .chunks(70)
        .map(|chunk| std::str::from_utf8(chunk).unwrap())
        .collect();
    format!(
        "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----\n",
        lines.join("\n")
    )
}

#[test]
fn encrypted_keys_are_recognised() {
    assert_eq!(key_is_encrypted(&openssh_key("none")), Some(false));
    assert_eq!(key_is_encrypted(&openssh_key("aes256-ctr")), Some(true));
    assert_eq!(
        key_is_encrypted("-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n"),
        Some(true)
    );
    assert_eq!(
        key_is_encrypted("-----BEGIN RSA PRIVATE KEY-----\nMIIE\n-----END RSA PRIVATE KEY-----"),
        Some(false)
    );
    assert_eq!(
        key_is_encrypted("-----BEGIN ENCRYPTED PRIVATE KEY-----\n"),
        Some(true)
    );
    assert_eq!(key_is_encrypted("ssh-ed25519 AAAA… user@host"), None);
    assert_eq!(
        key_is_encrypted(
            "-----BEGIN OPENSSH PRIVATE KEY-----\n!!!\n-----END OPENSSH PRIVATE KEY-----"
        ),
        None
    );
}

#[cfg(unix)]
#[test]
fn key_files_are_inspected_like_ssh_does() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let set_mode = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let plain = dir.path().join("plain");
    std::fs::write(&plain, openssh_key("none")).unwrap();
    set_mode(&plain, 0o600);
    assert_eq!(inspect_key_file(&plain), KeyFileState::Unencrypted);
    let encrypted = dir.path().join("encrypted");
    std::fs::write(&encrypted, openssh_key("aes256-ctr")).unwrap();
    set_mode(&encrypted, 0o400);
    assert_eq!(inspect_key_file(&encrypted), KeyFileState::Encrypted);
    set_mode(&encrypted, 0o644);
    assert_eq!(
        inspect_key_file(&encrypted),
        KeyFileState::TooOpen { mode: 0o644 }
    );
    let unreadable = dir.path().join("unreadable");
    std::fs::write(&unreadable, openssh_key("none")).unwrap();
    set_mode(&unreadable, 0o000);
    assert_eq!(inspect_key_file(&unreadable), KeyFileState::Unreadable);
    assert_eq!(inspect_key_file(dir.path()), KeyFileState::Unreadable);
    assert_eq!(
        inspect_key_file(&dir.path().join("missing")),
        KeyFileState::Missing
    );
    let public = dir.path().join("public");
    std::fs::write(&public, "ssh-ed25519 AAAA user").unwrap();
    set_mode(&public, 0o600);
    assert_eq!(inspect_key_file(&public), KeyFileState::NotAKey);
}

#[test]
fn the_service_environment_is_compared_with_lcmds() {
    let environ = b"PATH=/usr/bin\0SSH_AUTH_SOCK=/run/user/1000/ssh-agent\0HOME=/h\0";
    assert_eq!(
        environ_value(environ, AUTH_SOCK).as_deref(),
        Some("/run/user/1000/ssh-agent")
    );
    assert_eq!(environ_value(b"SSH_AUTH_SOCKET=x\0", AUTH_SOCK), None);
    assert_eq!(
        compare_service_agent(Some("/a"), Some("/a")),
        ServiceAgent::Same
    );
    assert_eq!(
        compare_service_agent(Some("/a"), None),
        ServiceAgent::Missing
    );
    assert_eq!(
        compare_service_agent(Some("/a"), Some("")),
        ServiceAgent::Missing
    );
    assert_eq!(
        compare_service_agent(Some("/a"), Some("/b")),
        ServiceAgent::Different("/b".to_owned())
    );
}

fn agent(reachable: bool, keys: Option<usize>, service: ServiceAgent) -> AgentFacts {
    AgentFacts {
        socket: Some("/run/agent".to_owned()),
        reachable,
        service,
        keys,
    }
}

#[test]
fn refused_logins_are_explained() {
    let key = PathBuf::from("/home/me/.ssh/id_ed25519");
    let facts = |agent: AgentFacts, state: KeyFileState| LoginFacts {
        agent,
        keys: vec![(key.clone(), state)],
        explicit_key: None,
        held_keys: Vec::new(),
    };
    let cases: Vec<(LoginFacts, Vec<SshProblem>)> = vec![
        (
            facts(
                agent(true, Some(1), ServiceAgent::Same),
                KeyFileState::Unencrypted,
            ),
            vec![SshProblem::KeysRefused],
        ),
        (
            facts(
                agent(true, Some(1), ServiceAgent::Same),
                KeyFileState::Missing,
            ),
            vec![SshProblem::KeysRefused],
        ),
        (
            facts(
                agent(false, None, ServiceAgent::Unknown),
                KeyFileState::TooOpen { mode: 0o644 },
            ),
            vec![
                SshProblem::KeyTooOpen {
                    path: key.clone(),
                    mode: 0o644,
                },
                SshProblem::NoAgent {
                    socket: Some("/run/agent".to_owned()),
                },
            ],
        ),
        (
            facts(
                agent(true, Some(0), ServiceAgent::Same),
                KeyFileState::Unreadable,
            ),
            vec![
                SshProblem::KeyUnreadable(key.clone()),
                SshProblem::AgentEmpty,
            ],
        ),
        (
            facts(
                agent(false, None, ServiceAgent::Unknown),
                KeyFileState::Missing,
            ),
            vec![
                SshProblem::NoKeys,
                SshProblem::NoAgent {
                    socket: Some("/run/agent".to_owned()),
                },
            ],
        ),
        (
            facts(
                agent(true, Some(2), ServiceAgent::Missing),
                KeyFileState::Missing,
            ),
            vec![SshProblem::AgentHiddenFromService {
                socket: "/run/agent".to_owned(),
            }],
        ),
        (
            LoginFacts {
                explicit_key: Some(key.clone()),
                ..facts(
                    agent(true, Some(1), ServiceAgent::Same),
                    KeyFileState::Missing,
                )
            },
            vec![SshProblem::KeyMissing(key.clone())],
        ),
    ];
    for (facts, expected) in cases {
        assert_eq!(diagnose_refused_login(&facts), expected, "{facts:?}");
    }
}

#[test]
fn gnomes_agents_cannot_ask_before_a_use() {
    let runtime = Path::new("/run/user/1000");
    for socket in ["gcr/ssh", "keyring/ssh", "keyring/.ssh"] {
        assert!(
            !agent_can_confirm(&runtime.join(socket), runtime),
            "{socket}"
        );
    }
    for socket in ["openssh_agent", "ssh-agent.socket", "gnupg/S.gpg-agent.ssh"] {
        assert!(
            agent_can_confirm(&runtime.join(socket), runtime),
            "{socket}"
        );
    }
    assert!(agent_can_confirm(Path::new("/tmp/gcr/ssh"), runtime));
    // Also through a link.
    #[cfg(unix)]
    {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("gcr")).unwrap();
        std::fs::write(dir.path().join("gcr/ssh"), "").unwrap();
        let link = dir.path().join("agent");
        std::os::unix::fs::symlink(dir.path().join("gcr/ssh"), &link).unwrap();
        assert!(!agent_can_confirm(&link, dir.path()));
    }
}

#[test]
fn the_keys_an_agent_holds_are_found_without_a_passphrase() {
    use base64::Engine as _;
    let dir = tempfile::tempdir().unwrap();
    let blob = b"\0\0\0\x0bssh-ed25519 a public key";
    let encoded = base64::engine::general_purpose::STANDARD.encode(blob);
    // An OpenSSH key file holds its public key in the clear.
    let mut key = b"openssh-key-v1\0".to_vec();
    for part in [&b"aes256-ctr"[..], b"bcrypt", b"salt"] {
        key.extend(u32::try_from(part.len()).unwrap().to_be_bytes());
        key.extend(part);
    }
    key.extend(1_u32.to_be_bytes());
    key.extend(u32::try_from(blob.len()).unwrap().to_be_bytes());
    key.extend(blob);
    let text = format!(
        "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----\n",
        base64::engine::general_purpose::STANDARD.encode(&key)
    );
    let alone = dir.path().join("alone");
    std::fs::write(&alone, &text).unwrap();
    assert_eq!(public_key_blob(&alone).as_deref(), Some(encoded.as_str()));
    // A .pub file comes first.
    let paired = dir.path().join("paired");
    std::fs::write(&paired, "no key").unwrap();
    std::fs::write(dir.path().join("paired.pub"), "ssh-rsa AAAAother me\n").unwrap();
    // Cut off anywhere, a key file is just not found.
    for end in 0..key.len() {
        let cut = dir.path().join("cut");
        std::fs::write(
            &cut,
            format!(
                "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----\n",
                base64::engine::general_purpose::STANDARD.encode(&key[..end])
            ),
        )
        .unwrap();
        let found = public_key_blob(&cut);
        assert!(found.is_none() || end >= key.len() - blob.len(), "{end}");
    }
    let keys = [alone.clone(), paired.clone(), dir.path().join("missing")];
    let listed = format!("ssh-ed25519 {encoded} me@here\nssh-rsa AAAAunrelated x\n");
    assert_eq!(keys_listed(&keys, &listed), [alone]);
    assert_eq!(keys_listed(&keys, "ssh-rsa AAAAother\n"), [paired]);
    let none: [PathBuf; 0] = [];
    assert_eq!(keys_listed(&keys, "The agent has no identities.\n"), none);
}

#[test]
fn problem_messages_name_the_fix() {
    let too_open = SshProblem::KeyTooOpen {
        path: PathBuf::from("/k"),
        mode: 0o644,
    }
    .message();
    assert!(
        too_open.contains("644") && too_open.contains("chmod 600 /k"),
        "{too_open}"
    );
    let hidden = SshProblem::AgentHiddenFromService {
        socket: "/run/agent".to_owned(),
    }
    .message();
    assert!(
        hidden.contains("systemctl --user import-environment SSH_AUTH_SOCK")
            && hidden.contains("dbus-update-activation-environment SSH_AUTH_SOCK"),
        "{hidden}"
    );
    let text = refused_login_message(&[SshProblem::NoAgent { socket: None }]);
    assert!(
        text.starts_with("The server refused the login.\n"),
        "{text}"
    );
    let target = SshTarget::from_uri("sftp://nas:2222/").unwrap();
    let changed = host_key_changed_message(&target, None, &[]);
    let quoted = if cfg!(windows) {
        "\"[nas]:2222\""
    } else {
        "'[nas]:2222'"
    };
    assert!(
        changed.contains(&format!("ssh-keygen -R {quoted}”")),
        "{changed}"
    );
    let changed = host_key_changed_message(&target, Some("nas-key"), &[]);
    assert!(changed.contains("ssh-keygen -R nas-key"), "{changed}");
    let saved = [
        (std::path::PathBuf::from("/h/.ssh/known_hosts"), 3),
        (std::path::PathBuf::from("/etc/ssh/ssh_known_hosts"), 7),
    ];
    let changed = host_key_changed_message(&target, None, &saved);
    for part in [
        "-f /h/.ssh/known_hosts",
        "The old key is in /h/.ssh/known_hosts, line 3.",
        "The old key is in /etc/ssh/ssh_known_hosts, line 7.",
    ] {
        assert!(changed.contains(part), "{part}: {changed}");
    }
}

#[test]
fn ssh_add_takes_the_agent_options() {
    let key = Path::new("/k");
    assert_eq!(
        ssh_add_args(key, AgentLifetime::AgentDefault, false),
        ["--", "/k"].map(OsString::from)
    );
    assert_eq!(
        ssh_add_args(key, AgentLifetime::Seconds(3600), true),
        ["-t", "3600", "-c", "--", "/k"].map(OsString::from)
    );
}

#[test]
fn the_askpass_helper_prints_only_the_first_line() {
    let mut output = Vec::new();
    run_askpass(&mut &b"secret pass\nrest"[..], &mut output).unwrap();
    assert_eq!(output, b"secret pass\n");
    let mut output = Vec::new();
    run_askpass(&mut &b""[..], &mut output).unwrap();
    assert_eq!(output, b"\n");
}

#[test]
fn key_passphrases_have_their_own_keyring_ids() {
    let id = key_passphrase_id(Path::new("/home/me/.ssh/id_ed25519"));
    assert_eq!(id, "ssh-key:/home/me/.ssh/id_ed25519");
    assert!(key_passphrase_label(Path::new("/k")).contains("/k"));
}

/// `ssh-keygen` and `ssh-add` get the passphrase through the askpass
/// helper (a shell stand-in for lcmd's own askpass mode here). Needs
/// OpenSSH's tools (the test container has them); skipped without them.
#[cfg(unix)]
#[test]
fn passphrases_reach_ssh_keygen_and_ssh_add_through_askpass() {
    use std::os::unix::fs::PermissionsExt;
    if Command::new("ssh-keygen").arg("-?").output().is_err() {
        eprintln!("skipped: ssh-keygen is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let askpass = dir.path().join("askpass");
    std::fs::write(&askpass, "#!/bin/sh\nhead -n 1\n").unwrap();
    std::fs::set_permissions(&askpass, std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = dir.path().join("key");
    let status = Command::new("ssh-keygen")
        .args([
            "-q",
            "-t",
            "ed25519",
            "-N",
            "right horse",
            "-C",
            "test",
            "-f",
        ])
        .arg(&key)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(inspect_key_file(&key), KeyFileState::Encrypted);
    assert!(key_accepts_passphrase(
        &key,
        &Secret::new("right horse"),
        &askpass
    ));
    assert!(!key_accepts_passphrase(
        &key,
        &Secret::new("wrong"),
        &askpass
    ));
    let other = dir.path().join("other");
    assert_eq!(
        key_for_passphrase(&[other, key.clone()], &Secret::new("right horse"), &askpass),
        Some(key.clone())
    );

    // A private agent of this test, never the session's.
    let socket = dir.path().join("agent.sock");
    let Ok(mut agent) = Command::new("ssh-agent")
        .arg("-D")
        .arg("-a")
        .arg(&socket)
        .stdout(Stdio::null())
        .spawn()
    else {
        eprintln!("skipped: ssh-agent is not installed");
        return;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !agent_reachable(&socket.to_string_lossy()) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let output = Command::new("ssh-add")
        .args(ssh_add_args(&key, AgentLifetime::Seconds(60), false))
        .env(AUTH_SOCK, &socket)
        .env("SSH_ASKPASS", &askpass)
        .env("SSH_ASKPASS_REQUIRE", "force")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .and_then(|mut child| {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(b"right horse\n")?;
            }
            child.wait_with_output()
        })
        .unwrap();
    let listed = Command::new("ssh-add")
        .arg("-l")
        .env(AUTH_SOCK, &socket)
        .output()
        .unwrap();
    let _ = agent.kill();
    let _ = agent.wait();
    assert!(output.status.success());
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("test (ED25519)"),
        "{listed:?}"
    );
}

#[test]
fn the_effective_configuration_names_the_user() {
    let config = parse_effective_config("user alice\n", Path::new("/home/me"), "me");
    assert_eq!(config.user.as_deref(), Some("alice"));
    let none = parse_effective_config("hostname nas\n", Path::new("/home/me"), "me");
    assert_eq!(none.user, None);
}

/// A stopped agent with a full queue: `connect` alone would wait for good.
#[cfg(target_os = "linux")]
#[test]
fn an_agent_that_accepts_nobody_is_given_up() {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.sock");
    let address = SocketAddrUnix::new(&path).unwrap();
    let socket = |flags| {
        rustix::net::socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None).unwrap()
    };
    let server = socket(SocketFlags::CLOEXEC);
    rustix::net::bind(&server, &address).unwrap();
    rustix::net::listen(&server, 0).unwrap();
    let mut waiting = Vec::new();
    loop {
        let client = socket(SocketFlags::CLOEXEC | SocketFlags::NONBLOCK);
        let connected = rustix::net::connect(&client, &address);
        waiting.push(client);
        if connected.is_err() {
            break;
        }
        assert!(waiting.len() < 64, "the queue never filled");
    }
    let started = std::time::Instant::now();
    assert!(!agent_reachable(&path.to_string_lossy()));
    assert!(started.elapsed() >= AGENT_CONNECT_TIMEOUT / 2);
    assert!(started.elapsed() < AGENT_CONNECT_TIMEOUT * 3);
}

/// Takes the connection, as one whose program hangs, and says nothing.
#[cfg(unix)]
#[test]
fn an_agent_that_never_answers_is_given_up() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    assert!(agent_reachable(&path.to_string_lossy()));
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for option in ["-l", "-L"] {
            let answer = ask_agent(option, Some(&path)).map(|output| output.status);
            sender.send(answer.map_err(|error| error.kind())).unwrap();
        }
    });
    for _ in 0..2 {
        let answer = receiver
            .recv_timeout(AGENT_ANSWER_TIMEOUT * 5)
            .expect("waited for the agent");
        assert_eq!(answer.unwrap_err(), ErrorKind::TimedOut);
    }
}

/// More than a pipe holds comes whole, and a program that hangs is ended.
#[cfg(unix)]
#[test]
fn a_program_is_read_to_its_end_or_ended() {
    let mut long = Command::new("sh");
    long.args(["-c", "head -c 300000 /dev/zero"]);
    let output = output_within(&mut long, Duration::from_mins(1)).unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout.len(), 300_000);

    let started = Instant::now();
    let error =
        output_within(Command::new("sleep").arg("60"), Duration::from_millis(100)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(30));
}
