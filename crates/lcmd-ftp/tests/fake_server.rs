//! The FTP client against a scripted server: the shared VFS conformance suite
//! in every style of server, logins, certificates, the pool, transfers that
//! break, and answers no server should give.

mod common;
#[allow(unused_macros, unused_imports)]
#[path = "../../lcmd-core/tests/support/vfs_conformance.rs"]
mod support;

use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::certificate::Certificate;
use common::fake::{Cut, Halt, Rules, Server, Style, Tls, What};
use common::{
    Scripted, TempFolder, connect, login, names, options, pattern, read, registry, remote, run_job,
    write,
};
use lcmd_core::code_page::CodePage;
use lcmd_core::jobs::{JobEvent, JobManager, JobState, Outcome};
use lcmd_core::network::Secret;
use lcmd_core::{
    BasicPlatform, CancelToken, ConflictPolicy, Copy, CopyOptions, EntryKind, Location, Move,
    ReadOnlyFolders, Vfs, VfsCaps, VfsError, WriteOpts,
};
use lcmd_ftp::{Answer, ConnectError, FtpVfs, Login, NameEncoding, Options, Prompt};

const STYLES: [Style; 3] = [Style::Facts, Style::Unix, Style::Windows];

fn server(style: Style) -> Server {
    Server::start(Rules {
        style,
        ..Rules::default()
    })
}

fn client() -> FtpVfs {
    FtpVfs::new(options()).unwrap()
}

/// A server with TLS and a client that trusts it.
fn with_tls(tls: Tls) -> (Server, FtpVfs, Arc<Certificate>) {
    let certificate = Arc::new(Certificate::new("Test"));
    let server = Server::start(Rules {
        tls: Some(Tls {
            certificate: Some(certificate.clone()),
            need_resumption: true,
            ..tls
        }),
        ..Rules::default()
    });
    let vfs = FtpVfs::with_roots(options(), vec![certificate.der.clone()]).unwrap();
    (server, vfs, certificate)
}

fn kind(error: &VfsError) -> ErrorKind {
    match error {
        VfsError::Io { source, .. } => source.kind(),
        other => panic!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Conformance

struct Folder(String);

impl support::Root for Folder {
    fn location(&self, name: &str) -> Location {
        remote(format!("{}/{name}", self.0))
    }

    fn root_location(&self) -> Location {
        remote(self.0.clone())
    }
}

fn conformance(test: fn(&dyn Vfs, &dyn support::Root)) {
    for style in STYLES {
        for most in [1, 10] {
            let server = server(style);
            server.rule(|rules| rules.most = most);
            server.put("/a folder", What::Folder);
            let vfs = client();
            test(&vfs, &Folder(server.uri("ftp", "/a%20folder")));
        }
    }
    let (server, vfs, _) = with_tls(Tls::default());
    server.put("/a", What::Folder);
    test(&vfs, &Folder(server.uri("ftps", "/a")));
}

#[test]
fn conformance_capabilities_and_directory_operations() {
    conformance(support::capabilities_and_directory_operations);
}

#[test]
fn conformance_file_io_and_listing() {
    conformance(support::file_io_and_listing);
}

#[test]
fn conformance_rename_and_remove() {
    conformance(support::rename_and_remove);
}

#[test]
fn conformance_info_and_properties() {
    conformance(support::info_and_properties);
}

#[test]
fn conformance_errors_and_cancellation() {
    conformance(support::errors_and_cancellation);
}

// ---------------------------------------------------------------------------
// Login

#[test]
fn an_anonymous_login_needs_nothing() {
    let server = server(Style::Facts);
    let vfs = client();
    let prompter = Scripted::new(Vec::new());
    let uri = server.uri("ftp", "/");
    let connected = connect(&vfs, &uri, Login::default(), &prompter).unwrap();
    assert_eq!(connected.user, "anonymous");
    assert!(!connected.encrypted && !connected.tls_offered);
    assert_eq!(connected.home, Some(uri.clone()));
    assert!(vfs.is_connected(&uri));
    assert!(prompter.questions().is_empty());
    vfs.disconnect(&uri);
    assert!(!vfs.is_connected(&uri));
}

#[test]
fn a_password_is_asked_for_until_it_is_right() {
    let server = server(Style::Unix);
    server.rule(|rules| rules.login = Some(("me", "right")));
    let vfs = client();
    let prompter = Scripted::new(vec![
        Answer::Secret(Secret::new("wrong")),
        Answer::Secret(Secret::new("right")),
    ]);
    let uri = server.uri("ftp", "/").replace("//", "//me@");
    let connected = connect(&vfs, &uri, Login::default(), &prompter).unwrap();
    assert_eq!(connected.user, "me");
    let questions = prompter.questions();
    assert_eq!(questions.len(), 2);
    let Prompt::Password {
        user,
        retry,
        encrypted,
        message,
        ..
    } = &questions[1]
    else {
        panic!("{questions:?}");
    };
    assert_eq!(user, "me");
    assert!(*retry && !*encrypted);
    // The server repeated the password; lcmd does not.
    assert_eq!(message.as_deref(), Some("Login incorrect (***)"));
    // Kept for more connections.
    vfs.break_connection(&uri);
    vfs.stat(&remote(uri.clone())).unwrap();
    assert!(!format!("{vfs:?}").contains("right"));
    // And forgotten.
    vfs.disconnect(&uri);
    let error = vfs.stat(&remote(uri)).unwrap_err();
    assert_eq!(kind(&error), ErrorKind::NotConnected);
}

#[test]
fn a_refused_login_tells_that_the_server_offers_encryption() {
    let certificate = Arc::new(Certificate::new("Test"));
    let server = Server::start(Rules {
        tls: Some(Tls {
            certificate: Some(certificate),
            ..Tls::default()
        }),
        login: Some(("me", "right")),
        ..Rules::default()
    });
    let vfs = client();
    let prompter = Scripted::new(vec![Answer::Cancel]);
    let uri = server.uri("ftp", "/");
    let error = vfs
        .connect(
            &uri,
            login("me", "wrong"),
            Arc::new(lcmd_ftp::NoPrompter),
            &CancelToken::default(),
        )
        .unwrap_err();
    let ConnectError::LoginRefused {
        encrypted,
        tls_offered,
        message,
        ..
    } = error
    else {
        panic!("{error:?}");
    };
    assert!(!encrypted && tls_offered);
    assert!(!message.contains("wrong"));
    let connected = connect(&vfs, &uri, login("me", "right"), &prompter).unwrap();
    assert!(!connected.encrypted && connected.tls_offered);
}

#[test]
fn odd_logins_are_clear_errors() {
    let vfs = client();
    let quiet = Scripted::new(Vec::new());
    let attempt = |answer: (&'static str, &str), login: Login| {
        let server = server(Style::Facts);
        server.rule(|rules| rules.answers = vec![(answer.0, answer.1.into(), 9)]);
        connect(&vfs, &server.uri("ftp", "/"), login, &quiet).unwrap_err()
    };
    let me = || login("me", "x");
    assert!(matches!(
        attempt(("PASS", "332 Need account\r\n"), me()),
        ConnectError::AccountNeeded { .. }
    ));
    assert!(matches!(
        attempt(("USER", "332 Need account\r\n"), me()),
        ConnectError::AccountNeeded { .. }
    ));
    assert!(matches!(
        attempt(("USER", ""), me()),
        ConnectError::Closed { .. }
    ));
    assert!(matches!(
        attempt(("USER", "hello\r\n"), me()),
        ConnectError::Protocol { .. }
    ));
    for bad in ["a\r\nDELE x", "a\nb", "a\0"] {
        assert!(matches!(
            attempt(("NONE", ""), login("me", bad)),
            ConnectError::InvalidLogin
        ));
        assert!(matches!(
            attempt(("NONE", ""), login(bad, "x")),
            ConnectError::InvalidLogin
        ));
    }
    assert!(matches!(
        connect(&vfs, "sftp://host/", Login::default(), &quiet),
        Err(ConnectError::NotAnAddress)
    ));
}

#[test]
fn a_name_that_cannot_be_looked_up_is_said() {
    // `.invalid` never has an address, with or without a network.
    let error = connect(
        &client(),
        "ftp://lcmd-nonexistent.invalid/",
        Login::default(),
        &Scripted::new(Vec::new()),
    )
    .unwrap_err();
    assert!(matches!(error, ConnectError::Unreachable { .. }), "{error}");
    let expected = lcmd_core::network::name_lookup_failed();
    assert!(error.to_string().ends_with(&expected), "{error}");
}

#[test]
fn a_name_lookup_that_takes_too_long_is_said() {
    // No time at all: as with a name server that does not answer.
    let vfs = FtpVfs::new(Options {
        connect_timeout: Duration::ZERO,
        ..options()
    })
    .unwrap();
    let error = connect(
        &vfs,
        "ftp://lcmd-nonexistent.invalid/",
        Login::default(),
        &Scripted::new(Vec::new()),
    )
    .unwrap_err();
    assert!(matches!(error, ConnectError::Unreachable { .. }), "{error}");
    let expected = lcmd_core::network::name_lookup_failed();
    assert!(error.to_string().ends_with(&expected), "{error}");
}

#[test]
fn a_server_that_says_nothing_times_out() {
    let vfs = FtpVfs::new(Options {
        connect_timeout: Duration::from_millis(300),
        ..options()
    })
    .unwrap();
    // Accepted by the system, never answered.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let uri = format!("ftp://{}/", listener.local_addr().unwrap());
    let quiet = Scripted::new(Vec::new());
    let start = Instant::now();
    assert!(matches!(
        connect(&vfs, &uri, Login::default(), &quiet),
        Err(ConnectError::TimedOut)
    ));
    assert!(start.elapsed() < Duration::from_secs(5));
    // A cancel does not wait for that.
    let cancel = CancelToken::default();
    let vfs = client();
    let start = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            cancel.cancel();
        });
        assert!(matches!(
            vfs.connect(&uri, Login::default(), quiet, &cancel),
            Err(ConnectError::Cancelled)
        ));
    });
    assert!(start.elapsed() < Duration::from_secs(3));
}

// ---------------------------------------------------------------------------
// Encryption

#[test]
fn explicit_and_implicit_tls_and_both_versions() {
    for implicit in [false, true] {
        for only_13 in [false, true] {
            let (server, vfs, _) = with_tls(Tls {
                implicit,
                only_13,
                ..Tls::default()
            });
            let scheme = if implicit { "ftpis" } else { "ftps" };
            let uri = server.uri(scheme, "/");
            let quiet = Scripted::new(Vec::new());
            let connected = connect(&vfs, &uri, login("me", "secret"), &quiet).unwrap();
            assert!(connected.encrypted);
            // More transfers than a server gives TLS 1.3 tickets.
            let data = pattern(100_000);
            for index in 0..8 {
                let file = remote(format!("{uri}file{index}"));
                write(&vfs, &file, &data).unwrap();
                assert_eq!(read(&vfs, &file).unwrap(), data);
            }
            assert_eq!(names(&vfs, &remote(uri)).len(), 8);
            assert!(quiet.questions().is_empty());
        }
    }
}

#[test]
fn a_server_without_tls_gets_no_login() {
    let vfs = client();
    let quiet = Scripted::new(Vec::new());
    let plain = server(Style::Facts);
    let error = connect(&vfs, &plain.uri("ftps", "/"), login("me", "x"), &quiet).unwrap_err();
    assert!(matches!(error, ConnectError::TlsNotOffered { .. }));
    assert_eq!(plain.commands(), ["AUTH TLS"]);
    // Data in the clear is not accepted either.
    let (server, vfs, _) = with_tls(Tls::default());
    server.rule(|rules| rules.answers = vec![("PROT", b"534 No\r\n".to_vec(), 9)]);
    let error = connect(&vfs, &server.uri("ftps", "/"), login("me", "x"), &quiet).unwrap_err();
    assert!(matches!(error, ConnectError::DataNotEncrypted { .. }));
}

#[test]
fn replies_smuggled_in_before_the_encryption_are_noticed() {
    let (server, vfs, _) = with_tls(Tls::default());
    server.rule(|rules| {
        rules.answers = vec![("AUTH", b"234 Go\r\n230 You are in\r\n".to_vec(), 9)];
    });
    let quiet = Scripted::new(Vec::new());
    let error = connect(&vfs, &server.uri("ftps", "/"), login("me", "x"), &quiet).unwrap_err();
    assert!(matches!(error, ConnectError::Tls { .. }), "{error:?}");
    assert_eq!(server.commands(), ["AUTH TLS"]);
}

#[test]
fn an_unknown_certificate_is_shown_and_remembered() {
    let (server, _, certificate) = with_tls(Tls::default());
    // This client does not know it.
    let vfs = client();
    let uri = server.uri("ftps", "/");
    let me = || login("me", "secret");
    let error = vfs
        .connect(
            &uri,
            me(),
            Arc::new(lcmd_ftp::NoPrompter),
            &CancelToken::default(),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        ConnectError::CertificateUntrusted {
            changed_from: None,
            ..
        }
    ));
    let refusing = Scripted::new(vec![Answer::Cancel]);
    assert!(matches!(
        connect(&vfs, &uri, me(), &refusing),
        Err(ConnectError::CertificateRefused)
    ));
    // Nothing secret was sent so far.
    assert!(
        server
            .commands()
            .iter()
            .all(|command| command == "AUTH TLS")
    );

    let trusting = Scripted::new(vec![Answer::Trust]);
    connect(&vfs, &uri, me(), &trusting).unwrap();
    let questions = trusting.questions();
    let [
        Prompt::Certificate {
            certificate: info,
            changed_from: None,
            host,
        },
    ] = &questions[..]
    else {
        panic!("{questions:?}");
    };
    assert_eq!(*host, format!("127.0.0.1:{}", server.port));
    let digest = ring::digest::digest(&ring::digest::SHA256, &certificate.der);
    assert_eq!(info.fingerprint.0, digest.as_ref());
    assert!(info.subject.contains("Test") && info.issuer.contains("Test"));
    assert!(
        info.names.iter().any(|name| name == "localhost"),
        "{info:?}"
    );
    assert!(
        info.names.iter().any(|name| name == "127.0.0.1"),
        "{info:?}"
    );
    assert_eq!(
        info.not_before,
        Some(UNIX_EPOCH + Duration::from_hours(438_288))
    );
    assert_ne!(info.problems, []);
    // Data connections and more connections work without a question.
    write(&vfs, &remote(format!("{uri}a")), b"a").unwrap();
    vfs.break_connection(&uri);
    assert_eq!(names(&vfs, &remote(uri.clone())), ["a"]);

    // The next time lcmd runs, with the stored fingerprint.
    let vfs = client();
    let quiet = Scripted::new(Vec::new());
    let known = Login {
        trusted_certificate: Some(info.fingerprint),
        ..me()
    };
    connect(&vfs, &uri, known.clone(), &quiet).unwrap();
    // Another certificate is another question, and says so.
    let (other, _, _) = with_tls(Tls::default());
    let once = Scripted::new(vec![Answer::Trust]);
    let vfs = client();
    connect(&vfs, &other.uri("ftps", "/"), known, &once).unwrap();
    assert!(matches!(
        &once.questions()[..],
        [Prompt::Certificate { changed_from: Some(old), .. }] if *old == info.fingerprint
    ));
}

#[test]
fn an_expired_certificate_is_not_trusted() {
    let certificate = Arc::new(Certificate::valid("Old", "200101000000Z", "210101000000Z"));
    let server = Server::start(Rules {
        tls: Some(Tls {
            certificate: Some(certificate.clone()),
            ..Tls::default()
        }),
        ..Rules::default()
    });
    let vfs = FtpVfs::with_roots(options(), vec![certificate.der.clone()]).unwrap();
    let asked = Scripted::new(vec![Answer::Cancel]);
    let error = connect(&vfs, &server.uri("ftps", "/"), login("me", "x"), &asked).unwrap_err();
    assert!(matches!(error, ConnectError::CertificateRefused));
    let questions = asked.questions();
    let [Prompt::Certificate { certificate, .. }] = &questions[..] else {
        panic!("{questions:?}");
    };
    assert!(
        certificate
            .problems
            .contains(&lcmd_ftp::CertificateProblem::Expired),
        "{certificate:?}"
    );
}

#[test]
fn a_data_connection_to_another_server_is_noticed() {
    let (server, vfs, _) = with_tls(Tls::default());
    let uri = server.uri("ftps", "/");
    server.put("/a", What::File(b"a".to_vec()));
    let quiet = Scripted::new(Vec::new());
    connect(&vfs, &uri, login("me", "x"), &quiet).unwrap();
    let other = Arc::new(Certificate::new("Test"));
    server.rule(|rules| {
        let tls = rules.tls.as_mut().unwrap();
        tls.data_certificate = Some(other);
        tls.need_resumption = false;
    });
    let error = vfs
        .read_dir(&remote(uri), &CancelToken::default(), &mut |_| {})
        .unwrap_err();
    assert_eq!(kind(&error), ErrorKind::InvalidData, "{error}");
}

// ---------------------------------------------------------------------------
// Listings and entries

#[test]
fn entries_of_every_style() {
    for style in STYLES {
        let server = server(style);
        server.put("/dir", What::Folder);
        server.put("/dir/a file.txt", What::File(b"12345".to_vec()));
        server.put("/dir/sub", What::Folder);
        if style == Style::Unix {
            server.put("/dir/.hidden", What::File(Vec::new()));
            server.put("/dir/to sub", What::Link(b"/dir/sub".to_vec()));
            server.put("/dir/to file", What::Link(b"/dir/a file.txt".to_vec()));
            server.put("/dir/nowhere", What::Link(b"/gone".to_vec()));
        }
        let vfs = client();
        let mut entries = Vec::new();
        vfs.read_dir(
            &remote(server.uri("ftp", "/dir")),
            &CancelToken::default(),
            &mut |batch| entries.extend(batch),
        )
        .unwrap();
        let find = |name: &str| {
            entries
                .iter()
                .find(|entry| entry.name == name)
                .unwrap_or_else(|| panic!("{style:?}: no {name}"))
        };
        let file = find("a file.txt");
        assert_eq!((file.size, &file.kind), (Some(5), &EntryKind::File));
        assert!(file.modified.is_some());
        assert_eq!(find("sub").kind, EntryKind::Dir);
        // The time of one file is exact in every style.
        let one = vfs.stat(&file.location).unwrap();
        assert_eq!(
            one.modified,
            Some(UNIX_EPOCH + Duration::from_secs(1_714_979_289)),
            "{style:?}"
        );
        let info = vfs.info(&file.location);
        let day = Duration::from_hours(24);
        assert_eq!(info.traits.mtime_resolution == day, style != Style::Facts);
        assert_eq!(
            info.caps.contains(VfsCaps::PERMISSIONS),
            style != Style::Windows
        );
        if style != Style::Unix {
            continue;
        }
        assert!(find(".hidden").attrs.hidden);
        assert_eq!(file.attrs.unix_mode, Some(0o644));
        assert_eq!(file.attrs.uid, Some(1000));
        assert!(matches!(
            find("to sub").kind,
            EntryKind::Symlink {
                to_dir: true,
                broken: false,
                ..
            }
        ));
        assert!(matches!(
            &find("to file").kind,
            EntryKind::Symlink { to_dir: false, broken: false, target } if target == "/dir/a file.txt"
        ));
        assert_eq!(find("to file").size, Some(5));
        assert!(find("nowhere").is_broken_link());
    }
}

#[test]
fn an_unreadable_listing_is_an_error_and_the_connection_goes_on() {
    let server = server(Style::Unix);
    let vfs = client();
    let root = remote(server.uri("ftp", "/"));
    for (listing, shown) in [
        (
            "-rw-r--r-- 1 0 0 1 May 06 2024 a\r\nwhat is this\r\n",
            "what is this",
        ),
        ("-rw-r--r-- 1 0 0 1 May 06 2024 a/b\r\n", "a/b"),
        ("-rw-r--r-- 1 0 0 1 May 06 2024 ../../etc\r\n", "etc"),
    ] {
        server.rule(|rules| rules.listing = Some(listing.into()));
        let error = vfs
            .read_dir(&root, &CancelToken::default(), &mut |_| {
                panic!("nothing is shown");
            })
            .unwrap_err();
        assert_eq!(kind(&error), ErrorKind::InvalidData);
        assert!(error.to_string().contains(shown), "{error}");
    }
    server.rule(|rules| rules.listing = None);
    server.put("/a", What::File(Vec::new()));
    assert_eq!(names(&vfs, &root), ["a"]);
}

#[test]
fn a_hidden_file_is_not_taken_for_missing() {
    // This server ignores `-a` and shows no hidden files.
    let server = server(Style::Unix);
    server.put("/visible", What::File(Vec::new()));
    server.put("/.hidden", What::File(b"123".to_vec()));
    server.rule(|rules| {
        rules.listing = Some(b"-rw-r--r-- 1 0 0 0 May 06 2024 visible\r\n".to_vec());
    });
    let vfs = client();
    let hidden = remote(server.uri("ftp", "/.hidden"));
    assert_eq!(vfs.stat(&hidden).unwrap().size, Some(3));
    assert!(matches!(
        vfs.create_file(&hidden),
        Err(VfsError::Io { source, .. }) if source.kind() == ErrorKind::AlreadyExists
    ));
    assert!(matches!(
        vfs.stat(&remote(server.uri("ftp", "/.other"))),
        Err(VfsError::NotFound(_))
    ));
}

#[test]
fn case_does_not_count_on_windows() {
    let server = server(Style::Windows);
    server.put("/Report.TXT", What::File(b"1".to_vec()));
    let vfs = client();
    let other_case = remote(server.uri("ftp", "/report.txt"));
    assert_eq!(vfs.stat(&other_case).unwrap().size, Some(1));
    // Also right after the listing.
    assert_eq!(names(&vfs, &remote(server.uri("ftp", "/"))), ["Report.TXT"]);
    assert_eq!(vfs.stat(&other_case).unwrap().size, Some(1));
}

#[test]
fn names_in_a_code_page_lead_back_to_the_file() {
    let page = CodePage::ALL
        .into_iter()
        .chain(CodePage::ANSI)
        .find(|page| page.char(0xE9) == Some('é'))
        .expect("a western page");
    let server = server(Style::Unix);
    server.put(b"/caf\xE9", What::File(b"1".to_vec()));
    let uri = server.uri("ftp", "/");
    let quiet = Scripted::new(Vec::new());
    let vfs = client();
    let western = Login {
        encoding: NameEncoding::Automatic { legacy: Some(page) },
        ..Login::default()
    };
    connect(&vfs, &uri, western, &quiet).unwrap();
    assert_eq!(names(&vfs, &remote(uri.clone())), ["café"]);
    let file = remote(format!("{uri}caf%C3%A9"));
    assert_eq!(read(&vfs, &file).unwrap(), b"1");
    write(&vfs, &remote(format!("{uri}%C3%BC")), b"2").unwrap();
    assert!(
        server
            .state
            .lock()
            .unwrap()
            .nodes
            .contains_key(&b"/\xFC"[..])
    );
    let error = vfs
        .create_dir(&remote(format!("{uri}%E6%97%A5")))
        .unwrap_err();
    assert_eq!(kind(&error), ErrorKind::InvalidInput);

    // Without a code page the bytes themselves.
    let vfs = client();
    let mut found = Vec::new();
    vfs.read_dir(&remote(uri), &CancelToken::default(), &mut |batch| {
        found.extend(batch);
    })
    .unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(read(&vfs, &found[0].location).unwrap(), b"1");
}

#[test]
fn a_name_cannot_carry_a_command() {
    let server = server(Style::Facts);
    server.put("/a", What::File(b"1".to_vec()));
    let vfs = client();
    let evil = remote(server.uri("ftp", "/x%0D%0ADELE%20a"));
    assert_eq!(
        kind(&vfs.create_dir(&evil).unwrap_err()),
        ErrorKind::InvalidInput
    );
    assert!(vfs.open_write(&evil, WriteOpts).is_err());
    assert!(vfs.rename(&remote(server.uri("ftp", "/a")), &evil).is_err());
    assert_eq!(server.count("DELE") + server.count("RNFR"), 0);
    assert!(server.file("/a").is_some());
}

// ---------------------------------------------------------------------------
// Listings while they arrive

const MANY: usize = 20_000;

/// A server with `/many` of [`MANY`] files, and a client whose listing gives
/// up soon when the server says nothing.
fn large(style: Style) -> (Server, FtpVfs, Location) {
    let server = server(style);
    server.put("/many", What::Folder);
    for index in 0..MANY {
        server.put(format!("/many/file{index:05}"), What::File(Vec::new()));
    }
    let folder = remote(server.uri("ftp", "/many"));
    (server, client(), folder)
}

/// The names `folder` lists, and how that ended; `first` is run when the first
/// batch arrives.
fn listed(
    vfs: &FtpVfs,
    folder: &Location,
    cancel: &CancelToken,
    first: impl FnOnce(),
) -> (Vec<String>, Result<(), VfsError>) {
    let mut names = Vec::new();
    let mut first = Some(first);
    let result = vfs.read_dir(folder, cancel, &mut |batch| {
        names.extend(
            batch
                .into_iter()
                .map(|entry| entry.name.to_string_lossy().into_owned()),
        );
        if let Some(first) = first.take() {
            first();
        }
    });
    (names, result)
}

/// Every name is there, each once.
fn assert_all(mut names: Vec<String>, count: usize) {
    assert_eq!(names.len(), count);
    names.sort();
    names.dedup();
    assert_eq!(names.len(), count, "names were given twice");
}

#[test]
fn entries_are_shown_before_the_listing_ends() {
    for style in STYLES {
        let (server, vfs, folder) = large(style);
        let go = Arc::new(AtomicBool::new(false));
        server.rule(|rules| {
            rules.halts = [Some(Halt::Pause(20_000, go.clone()))].into();
        });
        // Without the first batch the server never goes on, and the listing
        // times out.
        let (names, result) = listed(&vfs, &folder, &CancelToken::default(), || {
            go.store(true, Ordering::Relaxed);
        });
        result.unwrap_or_else(|error| panic!("{style:?}: {error}"));
        assert_all(names, MANY);
    }
}

#[test]
fn links_are_given_once_and_looked_at() {
    let server = server(Style::Unix);
    server.put("/dir", What::Folder);
    server.put("/dir/a", What::Folder);
    server.put("/dir/b link", What::Link(b"/dir/a".to_vec()));
    server.put("/dir/c", What::File(b"1".to_vec()));
    let vfs = client();
    let mut entries = Vec::new();
    // The second time the server is known to understand `-a`.
    for _ in 0..2 {
        entries.clear();
        vfs.read_dir(
            &remote(server.uri("ftp", "/dir")),
            &CancelToken::default(),
            &mut |batch| entries.extend(batch),
        )
        .unwrap();
        assert_eq!(entries.len(), 3);
        let link = entries.iter().find(|entry| entry.name == "b link").unwrap();
        assert!(matches!(
            link.kind,
            EntryKind::Symlink {
                to_dir: true,
                broken: false,
                ..
            }
        ));
    }
}

#[test]
fn a_listing_is_cancelled_in_the_middle() {
    for style in [Style::Facts, Style::Unix] {
        let (server, vfs, folder) = large(style);
        let go = Arc::new(AtomicBool::new(false));
        server.rule(|rules| {
            rules.halts = [Some(Halt::Pause(20_000, go.clone()))].into();
        });
        let cancel = CancelToken::default();
        let start = Instant::now();
        let (names, result) = listed(&vfs, &folder, &cancel, || cancel.cancel());
        assert!(matches!(result, Err(VfsError::Cancelled)), "{result:?}");
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(!names.is_empty() && names.len() < MANY);
        go.store(true, Ordering::Relaxed);
        let (names, result) = listed(&vfs, &folder, &CancelToken::default(), || {});
        result.unwrap();
        assert_all(names, MANY);
    }
}

#[test]
fn a_listing_that_breaks_once_gives_each_entry_once() {
    for style in [Style::Facts, Style::Unix] {
        let (server, vfs, folder) = large(style);
        server.rule(|rules| rules.halts = [Some(Halt::Break(200_000))].into());
        let (names, result) = listed(&vfs, &folder, &CancelToken::default(), || {});
        result.unwrap();
        assert_all(names, MANY);
    }
}

#[test]
fn a_listing_that_keeps_breaking_is_an_error() {
    for style in [Style::Facts, Style::Unix] {
        let (server, vfs, folder) = large(style);
        server.rule(|rules| {
            rules.halts = [Some(Halt::Break(200_000)), Some(Halt::Break(200_000))].into();
        });
        let (names, result) = listed(&vfs, &folder, &CancelToken::default(), || {});
        assert_eq!(kind(&result.unwrap_err()), ErrorKind::ConnectionAborted);
        assert!(!names.is_empty() && names.len() < MANY, "{}", names.len());
        // What arrived is not taken for the folder.
        let Location::Remote { uri } = &folder else {
            unreachable!()
        };
        let last = remote(format!("{uri}/file{:05}", MANY - 1));
        vfs.stat(&last).unwrap();
    }
}

#[test]
fn a_server_with_one_connection_can_be_asked_while_it_lists() {
    let (server, _, folder) = large(Style::Facts);
    server.rule(|rules| rules.most = 1);
    let vfs = FtpVfs::new(Options {
        max_connections: 1,
        ..options()
    })
    .unwrap();
    let go = Arc::new(AtomicBool::new(false));
    server.rule(|rules| {
        rules.halts = [Some(Halt::Pause(20_000, go.clone()))].into();
    });
    let Location::Remote { uri } = &folder else {
        unreachable!()
    };
    let file = remote(format!("{uri}/file00000"));
    let mut asked = false;
    vfs.read_dir(&folder, &CancelToken::default(), &mut |_| {
        if !asked {
            asked = true;
            go.store(true, Ordering::Relaxed);
            // Waits for the listing to leave the connection.
            vfs.stat(&file).unwrap();
        }
    })
    .unwrap();
    assert!(asked);
}

#[test]
fn a_move_keeps_a_folder_whose_listing_breaks() {
    let server = server(Style::Facts);
    server.put("/dir", What::Folder);
    for index in 0..2000 {
        server.put(format!("/dir/file{index:04}"), What::File(b"1".to_vec()));
    }
    let vfs = client();
    let local = TempFolder::new("broken-move");
    // The two listings that count before the move see the folder; the copy does
    // not, on either try.
    let broken = || Some(Halt::Break(20_000));
    server.rule(|rules| rules.halts = [None, None, broken(), broken()].into());
    let manager = JobManager::with_services(1, registry(&vfs), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    manager.submit(Move::new(
        vec![remote(server.uri("ftp", "/dir"))],
        Location::local(&local.0),
    ));
    // What the move asks about the folder is answered with "Skip".
    let mut asked = false;
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => break outcome,
            JobEvent::Question { reply, .. } => {
                asked = true;
                reply.send(lcmd_core::jobs::Answer::Skip).unwrap();
            }
            _ => {}
        }
    };
    assert!(asked);
    assert_ne!(outcome, Outcome::Ok);
    let copied = std::fs::read_dir(local.0.join("dir")).unwrap().count();
    assert!(copied > 0 && copied < 2000, "{copied} {outcome:?}");
    for index in 0..2000 {
        assert!(server.file(&format!("/dir/file{index:04}")).is_some());
    }
}

// ---------------------------------------------------------------------------
// Files

#[test]
fn ranges_are_read_from_where_they_are() {
    for rest in [true, false] {
        let server = server(Style::Facts);
        server.rule(|rules| rules.rest = rest);
        let data = pattern(1_000_000);
        server.put("/big", What::File(data.clone()));
        let vfs = client();
        let mut reader = vfs.open_read(&remote(server.uri("ftp", "/big"))).unwrap();
        let mut piece = [0; 1000];
        for at in [0, 900_000, 5, 5_000, 999_000, 300_000] {
            reader.seek(SeekFrom::Start(at)).unwrap();
            reader.read_exact(&mut piece).unwrap();
            let at = usize::try_from(at).unwrap();
            assert_eq!(piece[..], data[at..at + 1000], "{at}");
        }
        assert_eq!(reader.seek(SeekFrom::End(0)).unwrap(), 1_000_000);
        assert_eq!(reader.read(&mut piece).unwrap(), 0);
        assert_eq!(server.count("REST") > 0, rest);
    }
}

#[test]
fn a_file_that_ends_early_is_never_taken_for_whole() {
    let data = pattern(500_000);
    let file = |cuts: Vec<Cut>, resume: bool| {
        let server = server(Style::Facts);
        server.put("/f", What::File(data.clone()));
        let vfs = client();
        let mut cuts = cuts.into_iter();
        server.rule(|rules| rules.cut = cuts.next());
        let mut reader = vfs.open_read(&remote(server.uri("ftp", "/f"))).unwrap();
        let mut first = vec![0; 1000];
        reader.read_exact(&mut first).unwrap();
        server.rule(|rules| rules.cut = cuts.next());
        if !resume {
            // It grew in between: not the same file.
            server.put("/f", What::File(pattern(500_001)));
        }
        let mut rest = first;
        reader.read_to_end(&mut rest).map(|_| rest)
    };
    // Once the download goes on where it stopped.
    assert_eq!(file(vec![Cut::Break(200_000)], true).unwrap(), data);
    assert_eq!(file(vec![Cut::Lie(200_000)], true).unwrap(), data);
    // Not twice.
    let error = file(vec![Cut::Lie(200_000), Cut::Lie(1000)], true).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ConnectionAborted, "{error}");
    // Not with another file.
    let error = file(vec![Cut::Break(200_000)], false).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData, "{error}");
}

#[test]
fn a_transfer_that_hangs_times_out_or_is_cancelled() {
    let server = server(Style::Facts);
    server.put("/f", What::File(pattern(500_000)));
    let vfs = FtpVfs::new(Options {
        data_timeout: Duration::from_millis(500),
        ..options()
    })
    .unwrap();
    let file = remote(server.uri("ftp", "/f"));
    server.rule(|rules| rules.cut = Some(Cut::Hang(100_000)));
    let start = Instant::now();
    let error = read(&vfs, &file).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(4));

    let vfs = client();
    server.rule(|rules| rules.cut = Some(Cut::Hang(100_000)));
    let cancel = CancelToken::default();
    let mut reader = vfs.open_read_with_cancel(&file, &cancel).unwrap();
    let start = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            cancel.cancel();
        });
        reader.read_to_end(&mut Vec::new()).unwrap_err();
    });
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn an_upload_to_a_server_that_stops_reading_is_cancelled() {
    let server = server(Style::Facts);
    let vfs = client();
    let file = remote(server.uri("ftp", "/f"));
    server.rule(|rules| rules.stuck_upload = true);
    let cancel = CancelToken::default();
    let mut writer = vfs
        .open_write_with_cancel(&file, WriteOpts, &cancel)
        .unwrap();
    let data = pattern(1 << 20);
    let start = Instant::now();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(500));
            cancel.cancel();
        });
        // More than the buffers of the connection hold.
        let result = (0..64).try_for_each(|_| writer.write_all(&data));
        drop(writer);
        result
    });
    result.unwrap_err();
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn a_copy_to_a_server_that_stopped_answering_is_cancelled() {
    let server = server(Style::Facts);
    let vfs = client();
    server.put("/other", What::Folder);
    // Connected, but the folder of the copy not listed yet.
    names(&vfs, &remote(server.uri("ftp", "/other")));
    let target = remote(server.uri("ftp", "/"));
    let local = TempFolder::new("silent");
    std::fs::write(local.0.join("f"), b"x").unwrap();
    // The check of the target answers; the upload's own look does not.
    server.rule(|rules| rules.silent_after_mlst = Some(2));
    let manager = JobManager::with_services(1, registry(&vfs), std::sync::Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(Copy::with_options(
        vec![Location::local(local.0.join("f"))],
        target,
        overwrite(),
    ));
    std::thread::sleep(Duration::from_millis(500));
    let start = Instant::now();
    manager.cancel(id);
    loop {
        let event = events.recv_timeout(Duration::from_secs(60)).unwrap();
        if let JobEvent::State {
            state: JobState::Finished(outcome),
            ..
        } = event
        {
            assert_eq!(outcome, Outcome::Cancelled);
            break;
        }
    }
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn an_upload_counts_when_the_server_says_so() {
    let server = server(Style::Facts);
    let vfs = client();
    let file = remote(server.uri("ftp", "/f"));
    let data = pattern(300_000);
    write(&vfs, &file, &data).unwrap();
    assert_eq!(server.file("/f").unwrap(), data);
    server.rule(|rules| rules.no_final_reply = true);
    let error = write(&vfs, &file, &data).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ConnectionAborted);
    server.rule(|rules| {
        rules.no_final_reply = false;
        rules.lossy = true;
    });
    let error = write(&vfs, &file, &data).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::WriteZero);
    server.rule(|rules| rules.lossy = false);
    // A full disk, a folder without permission, no folder.
    server.rule(|rules| rules.answers = vec![("STOR", b"552 Quota\r\n".to_vec(), 1)]);
    let refused = |uri: &str| {
        vfs.open_write(&remote(server.uri("ftp", uri)), WriteOpts)
            .err()
            .unwrap()
    };
    assert_eq!(kind(&refused("/f")), ErrorKind::StorageFull);
    server.rule(|rules| rules.answers = vec![("STOR", b"553 Could not\r\n".to_vec(), 1)]);
    assert!(matches!(refused("/f"), VfsError::PermissionDenied(_)));
    assert!(matches!(refused("/no/f"), VfsError::NotFound(_)));
}

#[test]
fn an_upload_goes_on_where_it_stopped() {
    let server = server(Style::Facts);
    let vfs = client();
    let file = remote(server.uri("ftp", "/f"));
    let data = pattern(200_000);
    {
        let mut writer = vfs.open_write(&file, WriteOpts).unwrap();
        writer.write_all(&data[..150_000]).unwrap();
        writer.flush().unwrap();
        // Writing after a flush goes on as well.
        writer.write_all(&data[150_000..160_000]).unwrap();
        writer.flush().unwrap();
    }
    assert!(vfs.supports_append(&file));
    assert!(matches!(
        vfs.open_append(&file, 100_000),
        Err(VfsError::Unsupported)
    ));
    let mut writer = vfs.open_append(&file, 160_000).unwrap();
    writer.write_all(&data[160_000..]).unwrap();
    writer.flush().unwrap();
    drop(writer);
    assert_eq!(server.file("/f").unwrap(), data);
    assert_eq!(server.count("STOR"), 1);
}

#[test]
fn a_refused_file_is_missing_or_forbidden() {
    for style in STYLES {
        let server = server(style);
        server.put("/secret", What::File(b"1".to_vec()));
        server
            .state
            .lock()
            .unwrap()
            .nodes
            .get_mut(&b"/secret"[..])
            .unwrap()
            .mode = 0;
        let vfs = client();
        let open = |name: &str| {
            vfs.open_read(&remote(server.uri("ftp", name)))
                .err()
                .unwrap()
        };
        assert!(matches!(open("/secret"), VfsError::PermissionDenied(_)));
        assert!(matches!(open("/missing"), VfsError::NotFound(_)));
    }
}

#[test]
fn times_and_permissions_are_set_where_the_server_can() {
    let time = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    for style in STYLES {
        let server = server(style);
        server.put("/f", What::File(Vec::new()));
        let vfs = client();
        let file = remote(server.uri("ftp", "/f"));
        let timed = vfs.set_modified(&file, time);
        let chmod = vfs.set_permissions(&file, 0o600);
        let node = server.node("/f").unwrap();
        if style == Style::Facts {
            timed.unwrap();
            assert_eq!(node.time, "20010909014640");
            assert_eq!(vfs.stat(&file).unwrap().modified, Some(time));
        } else {
            assert!(matches!(timed, Err(VfsError::Unsupported)));
            assert!(!vfs.info(&file).caps.contains(VfsCaps::SET_TIMES));
        }
        if style == Style::Windows {
            assert!(matches!(chmod, Err(VfsError::Unsupported)));
        } else {
            chmod.unwrap();
            assert_eq!(node.mode, 0o600);
        }
    }
}

/// FTP cannot create a file with permissions: a private one is closed before
/// anything is in it, and others cost no extra command.
#[cfg(unix)]
#[test]
fn a_private_file_is_closed_before_its_content_is_sent() {
    use std::os::unix::fs::PermissionsExt as _;
    for style in STYLES {
        let server = server(style);
        server.put("/up", What::Folder);
        let vfs = client();
        let registry = registry(&vfs);
        let local = TempFolder::new("private");
        for (name, mode) in [("key", 0o600), ("page", 0o644)] {
            let file = local.0.join(name);
            std::fs::write(&file, b"content").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
            let before = server.commands().len();
            let copy = Copy::with_options(
                vec![Location::local(file)],
                remote(server.uri("ftp", "/up")),
                CopyOptions {
                    preserve_permissions: true,
                    ..CopyOptions::default()
                },
            );
            assert_eq!(run_job(&registry, copy), Outcome::Ok, "{style:?} {name}");
            let sent: Vec<String> = server.commands()[before..]
                .iter()
                .filter_map(|command| {
                    let words: Vec<&str> = command.split(' ').take(3).collect();
                    match words[..] {
                        ["STOR", ..] => Some("STOR".to_owned()),
                        ["SITE", "CHMOD", mode] => Some(format!("CHMOD {mode}")),
                        _ => None,
                    }
                })
                .collect();
            let expected: &[&str] = match (style, mode) {
                (_, 0o644) if style != Style::Windows => &["STOR", "CHMOD 644"],
                (Style::Windows, _) => &["STOR"],
                _ => &["STOR", "CHMOD 600", "STOR", "CHMOD 600"],
            };
            // A server without the command is asked once.
            let sent: Vec<&str> = sent
                .iter()
                .map(String::as_str)
                .filter(|_| style != Style::Windows)
                .collect();
            if style != Style::Windows {
                assert_eq!(sent, expected, "{style:?} {name}");
                assert_eq!(server.node(&format!("/up/{name}")).unwrap().mode, mode);
            }
            assert_eq!(server.file(&format!("/up/{name}")).unwrap(), b"content");
        }
    }
}

#[test]
fn a_tree_is_removed_without_following_links() {
    for style in [Style::Facts, Style::Unix] {
        let server = server(style);
        for folder in ["/keep", "/tree", "/tree/a", "/tree/a/b"] {
            server.put(folder, What::Folder);
        }
        server.put("/keep/precious", What::File(Vec::new()));
        server.put("/tree/a/b/f", What::File(Vec::new()));
        server.put("/tree/a/link", What::Link(b"/keep".to_vec()));
        server.put("/tree/to file", What::Link(b"/keep/precious".to_vec()));
        let vfs = client();
        let cancel = CancelToken::default();
        vfs.remove_tree(
            &remote(server.uri("ftp", "/tree")),
            ReadOnlyFolders::Ask,
            &cancel,
        )
        .unwrap();
        let left: Vec<_> = server.state.lock().unwrap().nodes.keys().cloned().collect();
        assert_eq!(left, [&b"/keep"[..], b"/keep/precious"], "{style:?}");
        assert_eq!(cancel.progress(), 6);
    }
}

#[test]
fn a_tree_with_an_entry_that_stays_loses_the_rest() {
    let server = server(Style::Unix);
    server.put("/tree", What::Folder);
    for name in ["a", "b", "c"] {
        server.put(format!("/tree/{name}"), What::File(Vec::new()));
    }
    server.rule(|rules| rules.answers = vec![("DELE", b"550 Permission denied\r\n".to_vec(), 1)]);
    let vfs = client();
    let tree = remote(server.uri("ftp", "/tree"));
    assert!(matches!(
        vfs.remove(&tree, true),
        Err(VfsError::PermissionDenied(path)) if path.ends_with("/tree/a")
    ));
    assert_eq!(names(&vfs, &tree), ["a"]);
    // A folder with something in it is not removed otherwise.
    assert!(vfs.remove(&tree, false).is_err());
    assert!(server.node("/tree").is_some());
}

// ---------------------------------------------------------------------------
// Connections

#[test]
fn a_lost_connection_is_made_again() {
    let server = server(Style::Facts);
    server.put("/a", What::File(b"1".to_vec()));
    let vfs = client();
    let uri = server.uri("ftp", "/");
    let root = remote(uri.clone());
    assert_eq!(names(&vfs, &root), ["a"]);
    vfs.break_connection(&uri);
    assert_eq!(names(&vfs, &root), ["a"]);
    vfs.break_connection(&uri);
    assert_eq!(read(&vfs, &remote(format!("{uri}a"))).unwrap(), b"1");
    vfs.break_connection(&uri);
    write(&vfs, &remote(format!("{uri}b")), b"2").unwrap();
    // Closed by the server for being idle.
    server.rule(|rules| rules.answers = vec![("MLSD", b"421 Idle\r\n".to_vec(), 1)]);
    assert_eq!(names(&vfs, &root), ["a", "b"]);
    // Once, not for ever.
    server.rule(|rules| rules.answers = vec![("MLSD", Vec::new(), 100)]);
    let before = server.connections().2;
    let error = vfs
        .read_dir(&root, &CancelToken::default(), &mut |_| {})
        .unwrap_err();
    assert_eq!(kind(&error), ErrorKind::ConnectionAborted);
    assert!(server.connections().2 - before <= 2);
}

#[test]
fn browsing_goes_on_while_files_are_open() {
    let server = server(Style::Facts);
    server.put("/big", What::File(pattern(5_000_000)));
    let vfs = client();
    let uri = server.uri("ftp", "/");
    let big = remote(format!("{uri}big"));
    let mut readers: Vec<_> = (0..2).map(|_| vfs.open_read(&big).unwrap()).collect();
    let mut start = [0; 100];
    for reader in &mut readers {
        reader.read_exact(&mut start).unwrap();
    }
    assert_eq!(names(&vfs, &remote(uri)), ["big"]);
    assert_eq!(server.connections().1, 3);
    // One more than there are connections: the oldest reader gives its own
    // away and takes one again when it is read.
    let mut more: Vec<_> = (0..4).map(|_| vfs.open_read(&big).unwrap()).collect();
    readers.append(&mut more);
    let data = pattern(5_000_000);
    for reader in &mut readers {
        let mut piece = vec![0; 200_000];
        let at = usize::try_from(reader.stream_position().unwrap()).unwrap();
        reader.read_exact(&mut piece).unwrap();
        assert_eq!(piece, data[at..at + 200_000]);
    }
    assert!(server.connections().1 <= 4, "{:?}", server.connections());
}

#[test]
fn a_server_with_room_for_one_connection_gets_one() {
    for refuse_at_login in [false, true] {
        let server = server(Style::Facts);
        server.rule(|rules| {
            rules.most = 1;
            rules.refuse_at_login = refuse_at_login;
        });
        server.put("/f", What::File(pattern(300_000)));
        let vfs = client();
        let uri = server.uri("ftp", "/");
        let file = remote(format!("{uri}f"));
        std::thread::scope(|scope| {
            for index in 0..4 {
                let (vfs, uri, file) = (&vfs, &uri, &file);
                scope.spawn(move || {
                    for round in 0..5 {
                        assert_eq!(read(vfs, file).unwrap().len(), 300_000);
                        let own = remote(format!("{uri}{index}-{round}"));
                        write(vfs, &own, b"x").unwrap();
                        vfs.remove(&own, false).unwrap();
                    }
                });
            }
        });
        // Refused connections do not repeat for ever.
        assert!(server.connections().2 < 30, "{:?}", server.connections());

        // An upload cannot be put aside: an error, not a wait for ever.
        let mut writer = vfs
            .open_write(&remote(format!("{uri}new")), WriteOpts)
            .unwrap();
        writer.write_all(b"1").unwrap();
        let start = Instant::now();
        let error = vfs.stat(&file).unwrap_err();
        assert_eq!(kind(&error), ErrorKind::ResourceBusy, "{error}");
        assert!(start.elapsed() < Duration::from_secs(2));
        writer.flush().unwrap();
        vfs.stat(&file).unwrap();
    }
}

/// Opens a file on the only connection `server` allows, calls `then`, starts
/// `count` operations, which have to wait, and closes the file when the server
/// has refused a second connection; what the operations came to.
fn crowd(
    server: &Server,
    vfs: &FtpVfs,
    count: usize,
    then: impl FnOnce(),
) -> Vec<Result<(), VfsError>> {
    let file = remote(server.uri("ftp", "/f"));
    let mut reader = vfs.open_read(&file).unwrap();
    reader.read_exact(&mut [0; 1000]).unwrap();
    then();
    let before = server.connections().2;
    std::thread::scope(|scope| {
        let waiting: Vec<_> = (0..count)
            .map(|_| scope.spawn(|| vfs.stat(&file).map(drop)))
            .collect();
        wait_for("a second connection", || server.connections().2 > before);
        std::thread::sleep(Duration::from_millis(200));
        drop(reader);
        waiting
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect()
    })
}

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < limit, "{what} did not come");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The most connections of a [`crowd`]: the file's, two that were too many, and
/// four tries for all operations together.
const CROWD: usize = 7;

#[test]
fn a_connection_the_server_still_counts_is_waited_for() {
    for refuse_at_login in [false, true] {
        let server = server(Style::Facts);
        server.rule(|rules| {
            rules.most = 1;
            rules.refuse_at_login = refuse_at_login;
            rules.linger = Duration::from_secs(1);
        });
        server.put("/f", What::File(pattern(5_000_000)));
        for result in crowd(&server, &client(), 4, || ()) {
            result.unwrap();
        }
        let total = server.connections().2;
        assert!(total <= CROWD, "{total}");
    }
}

#[test]
fn a_server_that_stays_full_is_asked_a_few_times_for_all() {
    let server = server(Style::Facts);
    server.rule(|rules| rules.most = 1);
    server.put("/f", What::File(pattern(5_000_000)));
    let vfs = client();
    let file = remote(server.uri("ftp", "/f"));
    let start = Instant::now();
    let results = crowd(&server, &vfs, 6, || server.rule(|rules| rules.most = 0));
    assert!(start.elapsed() < Duration::from_secs(10));
    let full = "accepts no more connections now: Too many connections";
    for result in results {
        let error = result.unwrap_err().to_string();
        assert!(error.contains(full), "{error}");
    }
    let total = server.connections().2;
    assert!(total <= CROWD, "{total}");
    // Others fill it: one try says so.
    let error = vfs.stat(&file).unwrap_err().to_string();
    assert!(error.contains(full), "{error}");
    assert_eq!(server.connections().2, total + 1);
    wait_for("the end of the refused one", || server.connections().0 == 0);
    server.rule(|rules| rules.most = 1);
    vfs.stat(&file).unwrap();
}

#[test]
fn an_operation_that_waits_for_the_server_to_forget_can_be_cancelled() {
    let server = server(Style::Facts);
    server.rule(|rules| rules.most = 1);
    server.put("/f", What::File(pattern(5_000_000)));
    let vfs = client();
    let file = remote(server.uri("ftp", "/f"));
    let mut reader = vfs.open_read(&file).unwrap();
    reader.read_exact(&mut [0; 1000]).unwrap();
    server.rule(|rules| rules.most = 0);
    let cancel = CancelToken::default();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| vfs.stat_with_cancel(&file, &cancel));
        wait_for("a second connection", || server.connections().2 > 1);
        let second = scope.spawn(|| vfs.stat(&file));
        std::thread::sleep(Duration::from_millis(200));
        let before = server.connections().2;
        drop(reader);
        wait_for("another try", || server.connections().2 > before);
        cancel.cancel();
        let error = first.join().unwrap().unwrap_err();
        assert!(matches!(error, VfsError::Cancelled), "{error}");
        // The other one does not wait for it.
        server.rule(|rules| rules.most = 1);
        second.join().unwrap().unwrap();
    });
}

/// A server and a client whose only connection was just lost; the server is
/// not known to allow few.
fn just_closed() -> (Server, FtpVfs, Location) {
    let server = server(Style::Facts);
    server.put("/f", What::File(pattern(1000)));
    let vfs = client();
    let file = remote(server.uri("ftp", "/f"));
    vfs.stat(&file).unwrap();
    assert_eq!(server.connections().2, 1);
    vfs.break_connection(&server.uri("ftp", "/"));
    (server, vfs, file)
}

const FULL: &str = "accepts no more connections now: Too many connections";

#[test]
fn a_refusal_just_after_a_close_is_tried_again() {
    let (server, vfs, file) = just_closed();
    server.rule(|rules| rules.refusals = 2);
    vfs.stat(&file).unwrap();
    assert_eq!(server.connections().2, 4);
}

#[test]
fn a_server_that_refuses_for_good_after_a_close_is_asked_a_few_times() {
    let (server, vfs, file) = just_closed();
    server.rule(|rules| rules.refusals = usize::MAX);
    let start = Instant::now();
    let error = vfs.stat(&file).unwrap_err().to_string();
    assert!(error.contains(FULL), "{error}");
    assert!(start.elapsed() > Duration::from_secs(2));
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(server.connections().2, 5);
    // That close is waited out: one try says so now.
    let error = vfs.stat(&file).unwrap_err().to_string();
    assert!(error.contains(FULL), "{error}");
    assert_eq!(server.connections().2, 6);
}

#[test]
fn a_refusal_without_a_close_just_before_is_reported_at_once() {
    let server = server(Style::Facts);
    server.put("/f", What::File(pattern(1000)));
    let file = remote(server.uri("ftp", "/f"));
    let refused_once = |vfs: &FtpVfs| {
        let before = server.connections().2;
        server.rule(|rules| rules.refusals = usize::MAX);
        let error = vfs.stat(&file).unwrap_err().to_string();
        assert!(error.contains(FULL), "{error}");
        assert_eq!(server.connections().2, before + 1);
        server.rule(|rules| rules.refusals = 0);
    };
    // Nothing was ever open.
    refused_once(&client());
    // The last one was closed some time ago.
    let vfs = FtpVfs::new(Options {
        idle_timeout: Duration::from_millis(100),
        last_idle_timeout: Duration::from_millis(100),
        ..options()
    })
    .unwrap();
    vfs.stat(&file).unwrap();
    wait_for("the close", || server.connections().0 == 0);
    std::thread::sleep(Duration::from_millis(3200));
    refused_once(&vfs);
}

#[test]
fn a_refused_password_just_after_a_close_is_not_tried_again() {
    let (server, vfs, file) = just_closed();
    server.rule(|rules| rules.login = Some(("me", "secret")));
    let error = vfs.stat(&file).unwrap_err().to_string();
    assert!(error.contains("refused the login"), "{error}");
    assert_eq!(server.connections().2, 2);
}

#[test]
fn the_wait_after_a_close_can_be_cancelled() {
    let (server, vfs, file) = just_closed();
    server.rule(|rules| rules.refusals = usize::MAX);
    let cancel = CancelToken::default();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| vfs.stat_with_cancel(&file, &cancel));
        // The third refusal is followed by the longest pause.
        wait_for("three refusals", || server.connections().2 == 4);
        std::thread::sleep(Duration::from_millis(100));
        let second = scope.spawn(|| vfs.stat(&file));
        cancel.cancel();
        let start = Instant::now();
        let error = first.join().unwrap().unwrap_err();
        assert!(matches!(error, VfsError::Cancelled), "{error}");
        assert!(start.elapsed() < Duration::from_secs(1));
        // The other one goes on.
        server.rule(|rules| rules.refusals = 0);
        second.join().unwrap().unwrap();
    });
}

#[test]
fn a_refused_password_is_not_tried_by_each_operation() {
    let count = 6;
    let refused = |result: Result<(), VfsError>| {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("refused the login"), "{error}");
    };
    // Never accepted, and all start with no connection open.
    let server = server(Style::Facts);
    server.rule(|rules| {
        rules.login = Some(("me", "secret"));
        rules.greeting_delay = Duration::from_millis(300);
    });
    server.put("/f", What::File(pattern(5_000_000)));
    let vfs = client();
    let file = remote(server.uri("ftp", "/f"));
    std::thread::scope(|scope| {
        for _ in 0..count {
            scope.spawn(|| refused(vfs.stat(&file).map(drop)));
        }
    });
    // One for all; one more for each that started late.
    let tried = server.count("PASS");
    assert!(tried < count, "{tried}");

    // Not accepted any more, by a server that refuses a connection too many
    // before the login: this is about the password.
    let server = self::server(Style::Facts);
    server.rule(|rules| rules.most = 1);
    server.put("/f", What::File(pattern(5_000_000)));
    let results = crowd(&server, &client(), count, || {
        server.rule(|rules| rules.login = Some(("me", "secret")));
    });
    results.into_iter().for_each(refused);
    assert_eq!(server.count("PASS"), 2);
}

#[test]
fn free_connections_are_closed_and_the_last_one_kept_alive() {
    let server = server(Style::Facts);
    server.put("/f", What::File(pattern(100_000)));
    let vfs = FtpVfs::new(Options {
        idle_timeout: Duration::from_millis(300),
        last_idle_timeout: Duration::from_millis(1500),
        keep_alive: Duration::from_millis(200),
        ..options()
    })
    .unwrap();
    let file = remote(server.uri("ftp", "/f"));
    let readers: Vec<_> = (0..3).map(|_| vfs.open_read(&file).unwrap()).collect();
    assert_eq!(server.connections().0, 3);
    drop(readers);
    let wait = |open: usize| {
        let limit = Instant::now() + Duration::from_secs(60);
        while server.connections().0 != open {
            assert!(Instant::now() < limit, "{:?}", server.connections());
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    vfs.stat(&file).unwrap();
    wait(1);
    wait(0);
    assert!(server.count("NOOP") > 1);
    vfs.stat(&file).unwrap();
}

#[test]
fn ipv6_works() {
    if std::net::TcpListener::bind("[::1]:0").is_err() {
        println!("skipped: no IPv6 here");
        return;
    }
    let server = Server::start(Rules {
        v6: true,
        ..Rules::default()
    });
    let vfs = client();
    let file = remote(format!("ftp://[::1]:{}/f", server.port));
    write(&vfs, &file, b"six").unwrap();
    assert_eq!(read(&vfs, &file).unwrap(), b"six");
    assert_eq!(server.count("PASV"), 0);
    server.rule(|rules| rules.epsv = false);
    assert!(vfs.open_write(&file, WriteOpts).is_err());
}

// ---------------------------------------------------------------------------
// Answers

#[test]
fn odd_answers_are_understood_or_refused() {
    let server = server(Style::Facts);
    server.put("/a", What::File(b"1".to_vec()));
    server.rule(|rules| {
        rules.dribble = true;
        rules.lying_pasv = true;
        rules.epsv = false;
        rules.greeting = "220-Hello\r\n 220 indented\r\n220-more\r\n220 Ready";
    });
    let vfs = client();
    let uri = server.uri("ftp", "/");
    let file = remote(format!("{uri}a"));
    // The address in the PASV answer is not where the data comes from.
    assert_eq!(read(&vfs, &file).unwrap(), b"1");
    assert!(server.count("PASV") > 0);
    let endless = [b"250-".to_vec(), vec![b'x'; 300_000]].concat();
    let many = b"250-x\r\n".repeat(100_000);
    for garbage in [
        b"\r\n\r\n".to_vec(),
        b"hello\r\n".to_vec(),
        b"99 no\r\n".to_vec(),
        b"\xFF\xFB\x01\0\0\r\n".to_vec(),
        endless,
        many,
        b"250-Start\r\n nonsense\r\n250 End\r\n".to_vec(),
        b"250 End\r\n".to_vec(),
    ] {
        server.rule(|rules| {
            rules.dribble = false;
            rules.answers = vec![("MLST", garbage, 1)];
        });
        let error = vfs.stat(&file).unwrap_err();
        assert!(error.to_string().len() < 2000);
        assert_eq!(kind(&error), ErrorKind::InvalidData, "{error}");
        assert_eq!(vfs.stat(&file).unwrap().size, Some(1));
    }
}

#[test]
fn data_connections_nobody_offers_are_errors() {
    let server = server(Style::Facts);
    let vfs = client();
    let root = remote(server.uri("ftp", "/"));
    for answer in [
        &b"229 Extended (|||0|)\r\n"[..],
        b"229 Extended (|||99999|)\r\n",
        b"229 Extended\r\n",
        b"425 No\r\n",
    ] {
        server.rule(|rules| {
            rules.answers = vec![
                ("EPSV", answer.to_vec(), 9),
                ("PASV", b"227 (1,2,3)\r\n".to_vec(), 9),
            ];
        });
        vfs.read_dir(&root, &CancelToken::default(), &mut |_| {})
            .unwrap_err();
    }
    server.rule(|rules| rules.answers.clear());
    assert_eq!(names(&vfs, &root), Vec::<String>::new());
}

// ---------------------------------------------------------------------------
// Jobs

fn overwrite() -> CopyOptions {
    CopyOptions {
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    }
}

#[test]
fn jobs_copy_up_down_and_on_the_server() {
    for style in STYLES {
        for most in [2, 10] {
            let server = server(style);
            server.rule(|rules| rules.most = most);
            server.put("/up", What::Folder);
            server.put("/again", What::Folder);
            let vfs = client();
            let registry = registry(&vfs);
            let local = TempFolder::new("jobs");
            let tree = local.0.join("tree");
            std::fs::create_dir_all(tree.join("sub folder")).unwrap();
            let data = pattern(700_000);
            std::fs::write(tree.join("big"), &data).unwrap();
            std::fs::write(tree.join("empty"), b"").unwrap();
            std::fs::write(tree.join("sub folder/ü"), b"small").unwrap();
            let up = remote(server.uri("ftp", "/up"));
            for _ in 0..2 {
                let copy = Copy::with_options(
                    vec![Location::local(tree.clone())],
                    up.clone(),
                    overwrite(),
                );
                assert_eq!(run_job(&registry, copy), Outcome::Ok, "{style:?}");
            }
            assert_eq!(server.file("/up/tree/big").unwrap(), data);
            assert_eq!(server.file("/up/tree/sub folder/ü").unwrap(), b"small");
            assert_eq!(server.state.lock().unwrap().nodes.len(), 7, "no parts left");

            let on_server = Copy::with_options(
                vec![remote(server.uri("ftp", "/up/tree"))],
                remote(server.uri("ftp", "/again")),
                overwrite(),
            );
            assert_eq!(run_job(&registry, on_server), Outcome::Ok, "{style:?}");
            assert_eq!(server.file("/again/tree/big").unwrap(), data);

            let down = local.0.join("down");
            std::fs::create_dir(&down).unwrap();
            let copy = Copy::with_options(
                vec![remote(server.uri("ftp", "/up/tree"))],
                Location::local(down.clone()),
                overwrite(),
            );
            assert_eq!(run_job(&registry, copy), Outcome::Ok, "{style:?}");
            assert_eq!(std::fs::read(down.join("tree/big")).unwrap(), data);
            assert_eq!(std::fs::read(down.join("tree/empty")).unwrap(), b"");
            assert_eq!(
                std::fs::read(down.join("tree/sub folder/ü")).unwrap(),
                b"small"
            );
        }
    }
}

#[test]
fn a_download_keeps_the_time_of_the_file() {
    let server = server(Style::Unix);
    server.put("/f", What::File(b"1".to_vec()));
    let vfs = client();
    let modified = vfs
        .stat(&remote(server.uri("ftp", "/f")))
        .unwrap()
        .modified
        .unwrap();
    let local = TempFolder::new("time");
    let copy = Copy::with_options(
        vec![remote(server.uri("ftp", "/f"))],
        Location::local(local.0.clone()),
        overwrite(),
    );
    assert_eq!(run_job(&registry(&vfs), copy), Outcome::Ok);
    let copied: SystemTime = std::fs::metadata(local.0.join("f"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(copied, modified);
}

/// Removing and renaming on a server that stopped answering end soon after
/// the job is cancelled, which then says what may or may not be done.
#[test]
fn a_change_on_a_silent_server_does_not_hold_up_a_cancelled_job() {
    for verb in ["RNTO", "DELE"] {
        let server = server(Style::Facts);
        server.put("/f", What::File(b"1".to_vec()));
        let vfs = client();
        let file = remote(server.uri("ftp", "/f"));
        vfs.stat(&file).unwrap();
        server.rule(|rules| rules.silent = Some(verb));
        let cancel = CancelToken::default();
        let token = cancel.clone();
        let watcher = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            token.cancel();
        });
        let job = lcmd_core::job_scope::enter(cancel);
        let started = Instant::now();
        let result = if verb == "DELE" {
            vfs.remove(&file, false)
        } else {
            vfs.rename(&file, &remote(server.uri("ftp", "/g")))
        };
        let took = started.elapsed();
        watcher.join().unwrap();
        assert!(
            matches!(result, Err(VfsError::Cancelled)),
            "{verb}: {result:?}"
        );
        assert!(took < Duration::from_secs(4), "{verb}: {took:?}");
        assert_eq!(job.scope().take_unfinished().len(), 1, "{verb}");
    }
}
