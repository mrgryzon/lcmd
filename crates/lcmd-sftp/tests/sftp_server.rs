//! The built-in SFTP client against a throwaway OpenSSH server: the shared
//! VFS conformance suite, logins (agent, key files, `IdentitiesOnly`,
//! passphrases), host keys (unknown, accepted, hashed, changed),
//! cancellation of transfers and of folder removal, and reconnection.
//!
//! On Windows the server is Windows' own `sshd.exe` (see `common`).

mod common;
// The suite's test macro is not used: the server may be missing, so each
// test calls the suite's functions itself (and skips without a server).
#[allow(unused_macros, unused_imports)]
#[path = "../../lcmd-core/tests/support/vfs_conformance.rs"]
mod support;

use std::fs;
use std::io::{Read as _, Write as _};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{PASSPHRASE, Scripted, ServerFolder, Sshd, backend, connect, public_key, secret};
use lcmd_core::jobs::{JobEvent, JobManager, JobState, Outcome};
use lcmd_core::{
    BasicPlatform, CancelToken, ConflictPolicy, Copy, CopyOptions, Location, ReadOnlyFolders, Vfs,
    VfsError, VfsRegistry, WriteOpts,
};
use lcmd_sftp::{Answer, ConnectError, LoggedIn, Login, Prompt, SftpUri, SftpVfs};

impl support::Root for ServerFolder {
    fn location(&self, name: &str) -> Location {
        self.location_of(name)
    }

    fn root_location(&self) -> Location {
        Location::Remote {
            uri: self.uri.to_uri(),
        }
    }
}

/// A connected backend and an empty folder on a fresh server.
fn connected(name: &str) -> Option<(SftpVfs, Arc<Sshd>)> {
    let server = Sshd::start(name)?;
    server.trust();
    let vfs = backend(server.settings());
    connect(
        &vfs,
        &server.uri(&server.root()),
        Login::default(),
        &Scripted::new(Vec::new()),
    )
    .expect("login with the user key");
    Some((vfs, Arc::new(server)))
}

fn conformance(name: &str, test: fn(&dyn Vfs, &dyn support::Root)) {
    let Some((vfs, server)) = connected(name) else {
        return;
    };
    let folder = ServerFolder {
        uri: SftpUri::parse(&server.uri(&server.root())).unwrap(),
        server: server.clone(),
    };
    test(&vfs, &folder);
    // Log out before the server goes: on Windows the process serving the
    // connection would otherwise keep the server's folder open for a while.
    drop(vfs);
}

#[test]
fn conformance_capabilities_and_directory_operations() {
    conformance("caps", support::capabilities_and_directory_operations);
}

#[test]
fn conformance_file_io_and_listing() {
    conformance("io", support::file_io_and_listing);
}

#[test]
fn conformance_rename_and_remove() {
    conformance("rename", support::rename_and_remove);
}

#[test]
fn conformance_info_and_properties() {
    conformance("info", support::info_and_properties);
}

#[test]
fn conformance_errors_and_cancellation() {
    conformance("errors", support::errors_and_cancellation);
}

#[test]
fn files_keep_their_bytes_times_permissions_and_links() {
    let Some((vfs, server)) = connected("attributes") else {
        return;
    };
    let root = server.root();
    let data: Vec<u8> = (0..1_000_000_u32)
        .map(|index| (index % 251) as u8)
        .collect();
    let file = server.location(&root.join("data.bin"));
    {
        let mut writer = vfs.open_write(&file, WriteOpts).unwrap();
        for chunk in data.chunks(70_000) {
            writer.write_all(chunk).unwrap();
        }
        writer.flush().unwrap();
    }
    assert_eq!(fs::read(root.join("data.bin")).unwrap(), data);

    // Reads in big, concurrent chunks, and seeks.
    let mut read = Vec::new();
    vfs.open_read(&file)
        .unwrap()
        .read_to_end(&mut read)
        .unwrap();
    assert_eq!(read, data);
    let mut reader = vfs.open_read(&file).unwrap();
    std::io::Seek::seek(&mut reader, std::io::SeekFrom::Start(999_990)).unwrap();
    let mut tail = Vec::new();
    reader.read_to_end(&mut tail).unwrap();
    assert_eq!(tail, &data[999_990..]);
    // A Windows server does not open a file for writing while it is open
    // for reading.
    drop(reader);

    // Appends.
    assert!(vfs.supports_append(&file));
    {
        let mut writer = vfs.open_append(&file, 1_000_000).unwrap();
        writer.write_all(b"tail").unwrap();
        writer.flush().unwrap();
    }
    assert_eq!(
        fs::metadata(root.join("data.bin")).unwrap().len(),
        1_000_004
    );

    // Times and permissions.
    let time = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    vfs.set_modified(&file, time).unwrap();
    assert_eq!(
        fs::metadata(root.join("data.bin"))
            .unwrap()
            .modified()
            .unwrap(),
        time
    );
    assert_eq!(vfs.stat(&file).unwrap().modified, Some(time));
    #[cfg(unix)]
    unix_attributes(&vfs, &server, &file);

    // Appending at an offset before the end cuts the rest first (a copy
    // being resumed).
    {
        let mut writer = vfs.open_append(&file, 10).unwrap();
        writer.write_all(b"!").unwrap();
        writer.flush().unwrap();
    }
    assert_eq!(
        fs::read(root.join("data.bin")).unwrap(),
        [&data[..10], b"!"].concat()
    );

    // Creating what exists fails; a folder is not read as a file.
    assert!(
        vfs.create_dir(&server.location(&root))
            .unwrap_err()
            .is_already_exists()
    );
    assert!(vfs.open_read(&server.location(&root)).is_err());
    drop(vfs);
}

/// Nobody else can open a private file while it is uploaded.
#[cfg(unix)]
#[test]
fn a_private_file_is_private_while_it_is_uploaded() {
    use std::os::unix::fs::PermissionsExt as _;
    let Some((vfs, server)) = connected("private") else {
        return;
    };
    let path = server.root().join("key");
    let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
    let file = server.location(&path);
    for wanted in [0o600, 0o4500, 0o640] {
        let mut writer = vfs
            .open_new_with_mode(&file, Some(wanted), &CancelToken::default())
            .unwrap();
        assert_eq!(mode() & !(wanted & 0o666 | 0o600), 0, "{:o}", mode());
        writer.write_all(b"content").unwrap();
        writer.flush().unwrap();
        drop(writer);
        assert_eq!(fs::read(&path).unwrap(), b"content");
        // The next one finds a file that is open to all.
        vfs.set_permissions(&file, 0o644).unwrap();
    }
}

/// Permissions, symbolic links and names that are not UTF-8, which a
/// Windows server does not have.
#[cfg(unix)]
fn unix_attributes(vfs: &SftpVfs, server: &Sshd, file: &Location) {
    use std::os::unix::ffi::OsStrExt as _;
    let root = server.root();
    vfs.set_permissions(file, 0o640).unwrap();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(
            &fs::metadata(root.join("data.bin")).unwrap().permissions()
        ) & 0o777,
        0o640
    );

    // A symbolic link is listed as one and read through.
    std::os::unix::fs::symlink("data.bin", root.join("link")).unwrap();
    let link = vfs.stat(&server.location(&root.join("link"))).unwrap();
    assert!(link.is_link());
    assert_eq!(link.size, Some(1_000_004));

    // Names that are not UTF-8 survive a listing.
    let odd = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
    fs::write(root.join(odd), b"odd").unwrap();
    let mut names = Vec::new();
    vfs.read_dir(
        &server.location(&root),
        &CancelToken::default(),
        &mut |batch| names.extend(batch.into_iter().map(|entry| entry.name)),
    )
    .unwrap();
    assert!(names.iter().any(|name| name == odd), "{names:?}");
}

#[test]
fn the_agent_logs_in_first() {
    let Some(server) = Sshd::start("agent") else {
        return;
    };
    server.trust();
    let Some(agent) = server.agent_with("user_key") else {
        return;
    };
    let settings = lcmd_sftp::SshSettings {
        identity_files: Vec::new(),
        agent,
        ..server.settings()
    };
    let vfs = backend(settings);
    let prompter = Scripted::new(Vec::new());
    let connected = connect(
        &vfs,
        &server.uri(&server.root()),
        Login::default(),
        &prompter,
    )
    .unwrap();
    assert_eq!(connected.logged_in, LoggedIn::Agent);
    assert!(prompter.asked().is_empty());
}

/// The built-in "add the key to the agent" (Windows has no `ssh-add`
/// prompt to run): the key, unlocked once, then logs in through the OpenSSH
/// agent service without a question.
#[cfg(windows)]
#[test]
fn a_key_added_to_the_agent_logs_in_without_asking() {
    let Some(server) = Sshd::start("agent-add") else {
        return;
    };
    // Only to check that the agent may be used; the key goes in below.
    let Some(agent) = server.agent_with("user_key") else {
        return;
    };
    server.trust();
    let vfs = backend(lcmd_sftp::SshSettings {
        identity_files: Vec::new(),
        agent,
        ..server.settings()
    });
    let passphrase = lcmd_core::network::Secret::new(PASSPHRASE);
    // Windows' agent takes no time limit or confirmation: said so.
    let refused = vfs
        .add_key_to_agent(&server.key("encrypted_key"), &passphrase, Some(300), false)
        .unwrap_err();
    assert!(refused.contains("limited time"), "{refused}");
    vfs.add_key_to_agent(&server.key("encrypted_key"), &passphrase, None, false)
        .unwrap();
    server.forget_from_system_agent("encrypted_key");
    // Only the added key is accepted: user_key leaves the agent first.
    common::run("ssh-add", &["-d", server.key("user_key").to_str().unwrap()]);
    let prompter = Scripted::new(Vec::new());
    let connected = connect(
        &vfs,
        &server.uri(&server.root()),
        Login::default(),
        &prompter,
    )
    .unwrap();
    assert_eq!(connected.logged_in, LoggedIn::Agent);
    assert!(prompter.asked().is_empty());
}

#[test]
fn identities_only_keeps_to_the_location_key() {
    let Some(server) = Sshd::start("identities") else {
        return;
    };
    server.trust();
    let uri = server.uri(&server.root());
    // The agent holds the accepted key, the location names a stray one:
    // with IdentitiesOnly neither the agent's key nor the default key
    // (user_key) may be used.
    let Some(agent) = server.agent_with("user_key") else {
        return;
    };
    let settings = lcmd_sftp::SshSettings {
        agent,
        ..server.settings()
    };
    let vfs = backend(settings.clone());
    let stray = Login {
        key_file: Some(server.key("stray_key")),
        identities_only: true,
        ..Login::default()
    };
    let prompter = Scripted::new(Vec::new());
    match connect(&vfs, &uri, stray.clone(), &prompter) {
        Err(ConnectError::LoginRefused { attempts, .. }) => {
            assert_eq!(attempts.refused_keys, [server.key("stray_key")]);
            assert_eq!(attempts.server_methods, ["publickey"]);
        }
        other => panic!("expected a refused login, got {other:?}"),
    }
    // Without IdentitiesOnly the agent's key logs in.
    let connected = connect(
        &vfs,
        &uri,
        Login {
            identities_only: false,
            ..stray
        },
        &prompter,
    )
    .unwrap();
    assert_eq!(connected.logged_in, LoggedIn::Agent);
    // With IdentitiesOnly and the accepted key as the location key, that
    // key file logs in (the agent's copy of it is the same key).
    let vfs = backend(lcmd_sftp::SshSettings {
        agent: lcmd_sftp::AgentSource::None,
        identity_files: vec![server.key("encrypted_key")],
        ..settings
    });
    let connected = connect(
        &vfs,
        &uri,
        Login {
            key_file: Some(server.key("user_key")),
            identities_only: true,
            ..Login::default()
        },
        &prompter,
    )
    .unwrap();
    assert_eq!(
        connected.logged_in,
        LoggedIn::KeyFile {
            path: server.key("user_key"),
            typed: false
        }
    );
    assert!(prompter.asked().is_empty(), "{:?}", prompter.asked());
}

#[test]
fn an_encrypted_key_asks_for_its_passphrase_until_it_is_right() {
    let Some(server) = Sshd::start("passphrase") else {
        return;
    };
    server.trust();
    let vfs = backend(lcmd_sftp::SshSettings {
        identity_files: vec![
            server.key("stray_encrypted_key"),
            server.key("encrypted_key"),
        ],
        ..server.settings()
    });
    let uri = server.uri(&server.root());
    let prompter = Scripted::new(vec![secret("wrong"), secret(PASSPHRASE)]);
    let connected = connect(&vfs, &uri, Login::default(), &prompter).unwrap();
    assert_eq!(
        connected.logged_in,
        LoggedIn::KeyFile {
            path: server.key("encrypted_key"),
            typed: true
        }
    );
    // The stray encrypted key is not accepted by the server: its
    // passphrase is never asked.
    let asked = prompter.asked();
    assert_eq!(asked.len(), 2, "{asked:?}");
    for (index, prompt) in asked.iter().enumerate() {
        match prompt {
            Prompt::KeyPassphrase { key, retry, .. } => {
                assert_eq!(key, &server.key("encrypted_key"));
                assert_eq!(*retry, index > 0);
            }
            other => panic!("unexpected question {other:?}"),
        }
    }
    // A dropped connection is made again with the key unlocked before,
    // without asking.
    vfs.break_connection(&uri);
    vfs.stat(&server.location(&server.root())).unwrap();
    assert_eq!(prompter.asked().len(), 2);

    // Cancelling the question cancels the connection.
    let vfs = backend(lcmd_sftp::SshSettings {
        identity_files: vec![server.key("encrypted_key")],
        ..server.settings()
    });
    let cancelling = Scripted::new(vec![Answer::Cancel]);
    assert!(matches!(
        connect(&vfs, &uri, Login::default(), &cancelling),
        Err(ConnectError::Cancelled)
    ));
    // Without a user (a job reconnecting) nothing is asked.
    assert!(vfs.stat(&server.location(&server.root())).is_err());
}

#[test]
fn an_unknown_host_key_is_refused_by_default() {
    let Some(server) = Sshd::start("unknown") else {
        return;
    };
    let vfs = backend(server.settings());
    let uri = server.uri(&server.root());
    let prompter = Scripted::new(vec![Answer::Cancel]);
    let refused = connect(&vfs, &uri, Login::default(), &prompter);
    assert!(
        matches!(refused, Err(ConnectError::HostKeyRefused)),
        "{refused:?}\n{}",
        fs::read_to_string(server.dir().join("sshd.log")).unwrap_or_default()
    );
    match &prompter.asked()[..] {
        [
            Prompt::UnknownHostKey {
                host,
                key,
                other_types,
                known_hosts,
            },
        ] => {
            assert_eq!(host, &format!("127.0.0.1:{}", server.port));
            assert_eq!(
                format!("{} {}", key.key_type, key.blob),
                public_key(&server.key("host_key"))
            );
            assert_eq!(other_types.as_slice(), &[] as &[String]);
            assert_eq!(known_hosts, &server.known_hosts());
        }
        other => panic!("unexpected questions {other:?}"),
    }
    assert!(!server.known_hosts().exists());
    // Without a user to ask, the key is not trusted either.
    assert!(matches!(
        vfs.stat(&server.location(&server.root())),
        Err(VfsError::Io { .. })
    ));
    assert!(!server.known_hosts().exists());
}

#[test]
fn an_accepted_host_key_is_written_and_known_afterwards() {
    let Some(server) = Sshd::start("accept") else {
        return;
    };
    let vfs = backend(server.settings());
    let uri = server.uri(&server.root());
    let prompter = Scripted::new(vec![Answer::Accept]);
    connect(&vfs, &uri, Login::default(), &prompter).unwrap();
    assert_eq!(
        fs::read_to_string(server.known_hosts()).unwrap(),
        format!(
            "{} {}\n",
            server.host_name(),
            public_key(&server.key("host_key"))
        )
    );
    // A new connection finds the key and asks nothing.
    let vfs = backend(server.settings());
    let silent = Scripted::new(Vec::new());
    connect(&vfs, &uri, Login::default(), &silent).unwrap();
    assert!(silent.asked().is_empty());
}

#[test]
fn an_accepted_host_key_goes_to_the_known_hosts_of_the_home_folder() {
    let Some(server) = Sshd::start("home") else {
        return;
    };
    // OpenSSH's defaults for a home folder without `.ssh`, as for a user
    // who never used ssh: the folder is made and the key written there.
    let home = common::TempFolder::new("home");
    let settings = lcmd_sftp::SshSettings {
        identity_files: vec![server.key("user_key")],
        ..lcmd_sftp::SshSettings::defaults(Some(&home.0), lcmd_sftp::AgentSource::None)
    };
    let known_hosts = home.0.join(".ssh").join("known_hosts");
    assert_eq!(settings.user_known_hosts.first(), Some(&known_hosts));
    let uri = server.uri(&server.root());
    let prompter = Scripted::new(vec![Answer::Accept]);
    connect(
        &backend(settings.clone()),
        &uri,
        Login::default(),
        &prompter,
    )
    .unwrap();
    match &prompter.asked()[..] {
        [
            Prompt::UnknownHostKey {
                known_hosts: shown, ..
            },
        ] => assert_eq!(shown, &known_hosts),
        other => panic!("unexpected questions {other:?}"),
    }
    assert_eq!(
        fs::read_to_string(&known_hosts).unwrap(),
        format!(
            "{} {}\n",
            server.host_name(),
            public_key(&server.key("host_key"))
        )
    );
    let silent = Scripted::new(Vec::new());
    connect(&backend(settings), &uri, Login::default(), &silent).unwrap();
    assert!(silent.asked().is_empty());
}

/// The user's own SSH setup names `known_hosts` in the user's `.ssh`
/// folder (`%USERPROFILE%` on Windows), through `ssh -G` when it is
/// installed. Nothing is written.
#[test]
fn the_system_settings_use_the_users_ssh_folder() {
    let Some(home) = lcmd_core::network::ssh::ssh_home() else {
        return;
    };
    let key = SftpUri::parse("sftp://someone@127.0.0.1:2222/")
        .unwrap()
        .key;
    let settings = lcmd_sftp::SshSettings::system(&key);
    let expected = home.join(".ssh").join("known_hosts");
    assert_eq!(
        settings
            .user_known_hosts
            .first()
            .map(|path| path.components().collect::<Vec<_>>()),
        Some(expected.components().collect::<Vec<_>>()),
        "{settings:?}"
    );
    assert!(!settings.proxied);
}

#[test]
fn hashed_known_hosts_are_read_and_written() {
    let Some(server) = Sshd::start("hashed") else {
        return;
    };
    let uri = server.uri(&server.root());
    let settings = lcmd_sftp::SshSettings {
        hash_known_hosts: true,
        ..server.settings()
    };
    // Accepted with HashKnownHosts: the name is hashed.
    let prompter = Scripted::new(vec![Answer::Accept]);
    connect(
        &backend(settings.clone()),
        &uri,
        Login::default(),
        &prompter,
    )
    .unwrap();
    let written = fs::read_to_string(server.known_hosts()).unwrap();
    assert!(written.starts_with("|1|"), "{written}");
    assert!(!written.contains("127.0.0.1"), "{written}");
    let silent = Scripted::new(Vec::new());
    connect(&backend(settings.clone()), &uri, Login::default(), &silent).unwrap();
    assert!(silent.asked().is_empty());

    // A file hashed by OpenSSH's own `ssh-keygen -H`.
    server.trust();
    common::run(
        common::KEYGEN,
        &["-q", "-H", "-f", server.known_hosts().to_str().unwrap()],
    );
    let hashed = fs::read_to_string(server.known_hosts()).unwrap();
    assert!(hashed.starts_with("|1|"), "{hashed}");
    connect(&backend(settings), &uri, Login::default(), &silent).unwrap();
    assert!(silent.asked().is_empty());
}

#[test]
fn a_changed_host_key_is_refused_without_asking() {
    let Some(server) = Sshd::start("changed") else {
        return;
    };
    server.trust_key("other_host_key");
    let before = fs::read_to_string(server.known_hosts()).unwrap();
    let vfs = backend(server.settings());
    let uri = server.uri(&server.root());
    // Even a user who would accept anything is not asked.
    let prompter = Scripted::new(vec![Answer::Accept]);
    match connect(&vfs, &uri, Login::default(), &prompter) {
        Err(ConnectError::HostKeyChanged {
            file, line, key, ..
        }) => {
            assert_eq!(file, server.known_hosts());
            assert_eq!(line, 1);
            assert_eq!(
                format!("{} {}", key.key_type, key.blob),
                public_key(&server.key("host_key"))
            );
        }
        other => panic!("expected a changed host key, got {other:?}"),
    }
    assert!(prompter.asked().is_empty());
    assert_eq!(fs::read_to_string(server.known_hosts()).unwrap(), before);

    // A reload connects without asking anything: the whole warning, saying
    // where the old key is, not an I/O error.
    let said = vfs
        .stat(&server.location(&server.root()))
        .unwrap_err()
        .to_string();
    assert!(said.starts_with("The host key of "), "{said}");
    assert!(
        said.contains(&format!(
            "The old key is in {}, line 1.",
            server.known_hosts().display()
        )) && said.contains("ssh-keygen -R "),
        "{said}"
    );

    // A revoked key is refused too.
    fs::write(
        server.known_hosts(),
        format!("@revoked * {}\n", public_key(&server.key("host_key"))),
    )
    .unwrap();
    assert!(matches!(
        connect(&vfs, &uri, Login::default(), &prompter),
        Err(ConnectError::HostKeyRevoked { line: 1, .. })
    ));
    assert!(prompter.asked().is_empty());
}

/// Needs the server to drop its connections, which `stop` does by ending
/// its child processes (found in `/proc`).
#[cfg(unix)]
#[test]
fn a_dropped_connection_is_made_again() {
    let Some((vfs, server)) = connected("reconnect") else {
        return;
    };
    let mut server = Arc::try_unwrap(server).ok().unwrap();
    let root = server.location(&server.root());
    fs::write(server.root().join("file.txt"), b"before").unwrap();
    assert_eq!(vfs.stat(&root).unwrap().kind, lcmd_core::EntryKind::Dir);

    // The server goes away and comes back: the next call reconnects.
    server.restart();
    let mut text = String::new();
    vfs.open_read(&server.location(&server.root().join("file.txt")))
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "before");

    // While it is away, calls fail instead of hanging.
    server.stop();
    let started = Instant::now();
    assert!(vfs.stat(&root).is_err());
    assert!(started.elapsed() < Duration::from_secs(15));
}

/// Cancelling a copy ends it at once also when the server has stopped
/// answering: neither a write in flight nor closing the file waits for it.
#[cfg(unix)]
#[test]
fn a_transfer_from_a_hanging_server_can_be_cancelled() {
    let Some((vfs, server)) = connected("hang") else {
        return;
    };
    let target = server.location(&server.root().join("up.bin"));
    let source = server.location(&server.root().join("down.bin"));
    fs::write(server.root().join("down.bin"), vec![7u8; 8 << 20]).unwrap();

    let upload = CancelToken::default();
    let mut writer = vfs
        .open_write_with_cancel(&target, WriteOpts, &upload)
        .unwrap();
    writer.write_all(&vec![1u8; 2 << 20]).unwrap();
    let download = CancelToken::default();
    let mut reader = vfs.open_read_with_cancel(&source, &download).unwrap();
    let mut buffer = vec![0u8; 1 << 16];
    reader.read_exact(&mut buffer).unwrap();

    server.signal_sessions("STOP");
    let cancel_later = |cancel: &CancelToken| {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            cancel.cancel();
        })
    };

    let started = Instant::now();
    let watcher = cancel_later(&upload);
    let written = (0..16).try_for_each(|_| writer.write_all(&vec![2u8; 1 << 20]));
    drop(writer);
    let upload_took = started.elapsed();
    watcher.join().unwrap();

    let started = Instant::now();
    let watcher = cancel_later(&download);
    let read = std::io::copy(&mut reader, &mut std::io::sink());
    drop(reader);
    let download_took = started.elapsed();
    watcher.join().unwrap();

    server.signal_sessions("CONT");
    assert!(written.is_err() && read.is_err(), "{written:?} {read:?}");
    assert!(upload_took < Duration::from_secs(8), "{upload_took:?}");
    assert!(download_took < Duration::from_secs(8), "{download_took:?}");
    // What comes next does not queue behind the dead requests.
    let started = Instant::now();
    vfs.remove(&target, false).unwrap();
    assert!(started.elapsed() < Duration::from_secs(8));
}

/// New folder on a server that stopped answering: cancelling the job ends the
/// call, and the job notes that the folder may or may not be made.
#[cfg(unix)]
#[test]
fn making_a_folder_on_a_hanging_server_can_be_cancelled() {
    let Some((vfs, server)) = connected("hang-mkdir") else {
        return;
    };
    let target = server.location(&server.root().join("new"));
    server.signal_sessions("STOP");
    let cancel = CancelToken::default();
    let token = cancel.clone();
    let watcher = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        token.cancel();
    });
    let job = lcmd_core::job_scope::enter(cancel);
    let started = Instant::now();
    let made = vfs.create_dir(&target);
    let took = started.elapsed();
    watcher.join().unwrap();
    server.signal_sessions("CONT");
    assert!(matches!(made, Err(VfsError::Cancelled)), "{made:?}");
    assert!(took < Duration::from_secs(8), "{took:?}");
    assert_eq!(job.scope().take_unfinished().len(), 1);
}

#[test]
fn removing_a_big_folder_can_be_cancelled_at_any_time() {
    let Some((vfs, server)) = connected("remove-tree") else {
        return;
    };
    let tree = server.root().join("tree");
    for folder in 0..20 {
        let path = tree.join(format!("folder-{folder}"));
        fs::create_dir_all(&path).unwrap();
        for file in 0..200 {
            fs::write(path.join(format!("file-{file}")), b"x").unwrap();
        }
    }
    let cancel = CancelToken::default();
    let watcher = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            while cancel.progress() < 50 {
                std::thread::sleep(Duration::from_millis(1));
            }
            cancel.cancel();
        })
    };
    let result = vfs.remove_tree(&server.location(&tree), ReadOnlyFolders::Ask, &cancel);
    watcher.join().unwrap();
    assert!(matches!(result, Err(VfsError::Cancelled)), "{result:?}");
    let left = walkdir_count(&tree);
    assert!(left > 1000, "only {left} entries left");

    // Not cancelled, the rest goes.
    vfs.remove_tree(
        &server.location(&tree),
        ReadOnlyFolders::Ask,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(!tree.exists());
    drop(vfs);
}

fn walkdir_count(path: &std::path::Path) -> usize {
    let mut count = 0;
    let mut stack = vec![path.to_owned()];
    while let Some(folder) = stack.pop() {
        for entry in fs::read_dir(folder).unwrap().flatten() {
            count += 1;
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            }
        }
    }
    count
}

/// Runs `operation` as a job and cancels it once it moved some bytes;
/// returns its outcome and how long the cancellation took.
fn run_and_cancel(
    registry: &Arc<VfsRegistry>,
    operation: impl lcmd_core::jobs::Operation + 'static,
) -> (Outcome, Duration) {
    let manager = JobManager::with_services(1, registry.clone(), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut cancelled_at = None;
    loop {
        match events
            .recv_timeout(Duration::from_secs(60))
            .expect("job events")
        {
            JobEvent::Progress {
                id: event,
                progress,
            } if event == id && progress.bytes_done > 0 && cancelled_at.is_none() => {
                manager.cancel(id);
                cancelled_at = Some(Instant::now());
            }
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => {
                let took = cancelled_at.map_or(Duration::ZERO, |at| at.elapsed());
                return (outcome, took);
            }
            JobEvent::Question { reply, .. } => panic!("unexpected question {reply:?}"),
            _ => {}
        }
    }
}

fn run_job(
    registry: &Arc<VfsRegistry>,
    operation: impl lcmd_core::jobs::Operation + 'static,
) -> Outcome {
    let manager = JobManager::with_services(1, registry.clone(), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        match events
            .recv_timeout(Duration::from_secs(60))
            .expect("job events")
        {
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return outcome,
            JobEvent::Question { reply, .. } => panic!("unexpected question {reply:?}"),
            _ => {}
        }
    }
}

fn options() -> CopyOptions {
    CopyOptions {
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    }
}

#[test]
fn jobs_copy_both_ways_and_between_servers_and_stop_when_cancelled() {
    let Some((vfs, server)) = connected("jobs") else {
        return;
    };
    let registry = Arc::new(VfsRegistry::default());
    for scheme in SftpVfs::schemes() {
        registry.register_scheme(scheme, Arc::new(vfs.clone()));
    }
    let local = common::TempFolder::new("jobs-local");
    let big: Vec<u8> = (0..64 * 1024 * 1024_u32)
        .map(|index| (index % 249) as u8)
        .collect();
    fs::write(local.0.join("big.bin"), &big).unwrap();
    fs::create_dir(local.0.join("folder")).unwrap();
    fs::write(local.0.join("folder/small.txt"), b"small").unwrap();
    let remote = server.location(&server.root());

    // Upload, download, and a copy on the server (two connections' worth
    // of SFTP: read from one location, written to another).
    assert_eq!(
        run_job(
            &registry,
            Copy::with_options(
                vec![Location::local(local.0.join("folder"))],
                remote.clone(),
                options()
            )
        ),
        Outcome::Ok
    );
    assert_eq!(
        fs::read(server.root().join("folder/small.txt")).unwrap(),
        b"small"
    );
    fs::create_dir(local.0.join("down")).unwrap();
    assert_eq!(
        run_job(
            &registry,
            Copy::with_options(
                vec![server.location(&server.root().join("folder"))],
                Location::local(local.0.join("down")),
                options()
            )
        ),
        Outcome::Ok
    );
    assert_eq!(
        fs::read(local.0.join("down/folder/small.txt")).unwrap(),
        b"small"
    );
    fs::create_dir(server.root().join("copies")).unwrap();
    assert_eq!(
        run_job(
            &registry,
            Copy::with_options(
                vec![server.location(&server.root().join("folder"))],
                server.location(&server.root().join("copies")),
                options()
            )
        ),
        Outcome::Ok
    );
    assert_eq!(
        fs::read(server.root().join("copies/folder/small.txt")).unwrap(),
        b"small"
    );

    // A big upload stops soon after it is cancelled.
    let (outcome, took) = run_and_cancel(
        &registry,
        Copy::with_options(
            vec![Location::local(local.0.join("big.bin"))],
            remote.clone(),
            options(),
        ),
    );
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(took < Duration::from_secs(5), "cancelling took {took:?}");

    // So does a big download.
    fs::write(server.root().join("big.bin"), &big).unwrap();
    fs::create_dir(local.0.join("big-down")).unwrap();
    let (outcome, took) = run_and_cancel(
        &registry,
        Copy::with_options(
            vec![server.location(&server.root().join("big.bin"))],
            Location::local(local.0.join("big-down")),
            options(),
        ),
    );
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(took < Duration::from_secs(5), "cancelling took {took:?}");
    drop(vfs);
}

/// The attribute job of Properties on a server: `ChangeAttributes` through
/// this backend.
#[cfg(unix)]
mod change_attributes {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::sync::Arc;
    use std::time::{Duration, UNIX_EPOCH};

    use lcmd_core::jobs::Outcome;
    use lcmd_core::perms::{BitChange, ChangeAttributes, PermissionChange, Recursion};
    use lcmd_core::{Location, VfsRegistry};
    use lcmd_sftp::SftpVfs;

    use super::{Sshd, connected, run_job};

    fn registry(vfs: &SftpVfs) -> Arc<VfsRegistry> {
        let registry = Arc::new(VfsRegistry::default());
        registry.register_scheme("sftp", Arc::new(vfs.clone()));
        registry
    }

    fn mode_change(change: BitChange) -> PermissionChange {
        PermissionChange {
            mode: change,
            ..PermissionChange::default()
        }
    }

    fn make(server: &Sshd, name: &str, mode: u32) -> Location {
        let path = server.root().join(name);
        if name.ends_with('/') {
            fs::create_dir_all(&path).unwrap();
        } else {
            fs::write(&path, b"x").unwrap();
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        server.location(&server.root().join(name.trim_end_matches('/')))
    }

    fn mode(server: &Sshd, name: &str) -> u32 {
        fs::metadata(server.root().join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    }

    fn errors(outcome: Outcome) -> Vec<String> {
        match outcome {
            Outcome::Partial { errors, .. } => errors
                .iter()
                .map(|error| error.message.to_string())
                .collect(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn one_and_several_files_change_their_mode_and_time() {
        let Some((vfs, server)) = connected("chmod") else {
            return;
        };
        let a = make(&server, "a", 0o644);
        let b = make(&server, "b", 0o600);
        let job = ChangeAttributes::new(vec![a.clone()], mode_change(BitChange::set(0o111)));
        assert_eq!(run_job(&registry(&vfs), job), Outcome::Ok);
        assert_eq!(mode(&server, "a"), 0o755);
        assert_eq!(mode(&server, "b"), 0o600);

        let time = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        let change = PermissionChange {
            mode: BitChange::set(0o040),
            modified: Some(time),
            ..PermissionChange::default()
        };
        let job = ChangeAttributes::new(vec![a.clone(), b], change);
        assert_eq!(run_job(&registry(&vfs), job), Outcome::Ok);
        assert_eq!(mode(&server, "a"), 0o755);
        assert_eq!(mode(&server, "b"), 0o640);
        for name in ["a", "b"] {
            let modified = fs::metadata(server.root().join(name)).unwrap().modified();
            assert_eq!(modified.unwrap(), time);
        }
        // Special bits are set and shown as they are.
        let job = ChangeAttributes::new(vec![a.clone()], mode_change(BitChange::set(0o1000)));
        assert_eq!(run_job(&registry(&vfs), job), Outcome::Ok);
        assert_eq!(mode(&server, "a"), 0o1755);
        assert_eq!(
            lcmd_core::Vfs::stat(&vfs, &a).unwrap().attrs.unix_mode,
            Some(0o1755)
        );
        drop(vfs);
    }

    #[test]
    fn a_folder_changes_recursively_and_never_through_a_link() {
        let Some((vfs, server)) = connected("chmod-tree") else {
            return;
        };
        make(&server, "outside/", 0o755);
        make(&server, "outside/kept", 0o644);
        make(&server, "secret", 0o644);
        let tree = make(&server, "tree/", 0o755);
        make(&server, "tree/sub/", 0o755);
        make(&server, "tree/sub/f", 0o644);
        let root = server.root();
        symlink(root.join("outside"), root.join("tree/to-folder")).unwrap();
        symlink(root.join("secret"), root.join("tree/sub/to-file")).unwrap();
        let job = ChangeAttributes::new(vec![tree], mode_change(BitChange::clear(0o055)))
            .with_recursion(Recursion::All);
        assert_eq!(run_job(&registry(&vfs), job), Outcome::Ok);
        assert_eq!(mode(&server, "tree"), 0o700);
        assert_eq!(mode(&server, "tree/sub"), 0o700);
        assert_eq!(mode(&server, "tree/sub/f"), 0o600);
        assert_eq!(mode(&server, "outside"), 0o755);
        assert_eq!(mode(&server, "outside/kept"), 0o644);
        assert_eq!(mode(&server, "secret"), 0o644);

        // A selected link: its target keeps its mode, its own time changes.
        let link = server.location(&root.join("tree/sub/to-file"));
        let time = UNIX_EPOCH + Duration::from_secs(1_500_000_001);
        let change = PermissionChange {
            mode: BitChange::set(0o007),
            modified: Some(time),
            ..PermissionChange::default()
        };
        let target_time = fs::metadata(root.join("secret"))
            .unwrap()
            .modified()
            .unwrap();
        let job = ChangeAttributes::new(vec![link], change);
        assert_eq!(run_job(&registry(&vfs), job), Outcome::Ok);
        assert_eq!(mode(&server, "secret"), 0o644);
        assert_eq!(
            fs::metadata(root.join("secret"))
                .unwrap()
                .modified()
                .unwrap(),
            target_time
        );
        assert_eq!(
            fs::symlink_metadata(root.join("tree/sub/to-file"))
                .unwrap()
                .modified()
                .unwrap(),
            time
        );
        drop(vfs);
    }

    #[test]
    fn a_refusal_is_reported_and_the_rest_is_changed() {
        let Some((vfs, server)) = connected("chmod-refused") else {
            return;
        };
        // A file of root's (not group- or world-writable): the tests never
        // run as root.
        let foreign = server.location(std::path::Path::new("/usr/bin/env"));
        let own = make(&server, "own", 0o600);
        let job = ChangeAttributes::new(vec![foreign, own], mode_change(BitChange::set(0o002)));
        assert_eq!(
            errors(run_job(&registry(&vfs), job)),
            ["Only the owner or an administrator can change permissions"]
        );
        assert_eq!(mode(&server, "own"), 0o602);
        drop(vfs);
    }

    #[test]
    fn a_server_that_is_gone_fails_the_job_once() {
        let Some(mut server) = Sshd::start("chmod-gone") else {
            return;
        };
        server.trust();
        let vfs = super::backend(server.settings());
        super::connect(
            &vfs,
            &server.uri(&server.root()),
            lcmd_sftp::Login::default(),
            &super::Scripted::new(Vec::new()),
        )
        .unwrap();
        let a = make(&server, "a", 0o600);
        let b = make(&server, "b", 0o600);
        server.stop();
        let job = ChangeAttributes::new(vec![a, b], mode_change(BitChange::set(0o040)));
        let outcome = run_job(&registry(&vfs), job);
        assert_eq!(errors(outcome).len(), 1);
        assert_eq!(mode(&server, "a"), 0o600);
        drop(vfs);
    }
}

/// Deleting a folder removes what it can and reports the first failure, like
/// the delete of a local folder.
#[cfg(unix)]
#[test]
fn deleting_a_folder_goes_on_past_what_cannot_be_removed() {
    use std::os::unix::fs::PermissionsExt;

    let Some((vfs, server)) = connected("delete-rest") else {
        return;
    };
    let root = server.root().join("tree");
    let mode = |path: &std::path::Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    for index in 0..8 {
        for kind in ["locked", "open"] {
            let folder = root.join(format!("{kind}{index}"));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("file"), b"data").unwrap();
        }
        mode(&root.join(format!("locked{index}")), 0o555);
    }
    let result = vfs.remove(&server.location(&root), true);
    let left: Vec<_> = (0..8)
        .map(|index| root.join(format!("open{index}")).exists())
        .collect();
    let kept = (0..8).all(|index| root.join(format!("locked{index}/file")).exists());
    for index in 0..8 {
        mode(&root.join(format!("locked{index}")), 0o755);
    }
    assert!(
        matches!(result, Err(VfsError::PermissionDenied(_))),
        "{result:?}"
    );
    assert_eq!(left, [false; 8], "everything else is removed");
    assert!(kept);
}

/// The calls without a cancel token (rename, remove, times) end soon after
/// their job is cancelled, too, when the server has stopped answering; the job
/// then says what may or may not be done.
#[cfg(unix)]
#[test]
fn a_change_on_a_hanging_server_does_not_hold_up_a_cancelled_job() {
    let Some((vfs, server)) = connected("hang-change") else {
        return;
    };
    let file = server.root().join("file");
    fs::write(&file, b"data").unwrap();
    let file = server.location(&file);
    let other = server.location(&server.root().join("other"));
    vfs.stat(&file).unwrap();
    server.signal_sessions("STOP");
    let cancel = CancelToken::default();
    let token = cancel.clone();
    let watcher = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        token.cancel();
    });
    let job = lcmd_core::job_scope::enter(cancel);
    let started = Instant::now();
    let renamed = vfs.rename(&file, &other);
    let removed = vfs.remove(&file, false);
    let timed = vfs.set_modified(&file, std::time::SystemTime::now());
    let looked = vfs.stat(&file);
    let took = started.elapsed();
    watcher.join().unwrap();
    server.signal_sessions("CONT");
    for result in [renamed, removed, timed] {
        assert!(matches!(result, Err(VfsError::Cancelled)), "{result:?}");
    }
    assert!(looked.is_err(), "{looked:?}");
    assert!(took < Duration::from_secs(8), "{took:?}");
    assert_eq!(job.scope().take_unfinished().len(), 2);
}
