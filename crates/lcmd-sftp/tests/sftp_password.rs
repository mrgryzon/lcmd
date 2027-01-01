//! Password and keyboard-interactive logins of the built-in SFTP client.
//!
//! An `sshd` not run as root cannot check passwords, so the server here is a
//! small SSH server built with `russh` that takes one password (or answers
//! to keyboard-interactive questions) and hands the `sftp` subsystem to
//! OpenSSH's `sftp-server`, run as the test user. Windows' `sftp-server.exe`
//! answers only under its `sshd`, so there the channel is relayed to a
//! throwaway `sshd` (see `common`) instead.

mod common;

use std::borrow::Cow;
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use common::{Scripted, Sshd, TempFolder, backend, connect, keygen, public_key, secret};
use lcmd_core::Vfs as _;
use lcmd_core::network::Secret;
use lcmd_sftp::{AgentSource, Answer, ConnectError, LoggedIn, Login, Prompt, SshSettings};
use russh::server::{Auth, ChannelOpenHandle, Msg, Response, Session};
use russh::{Channel, ChannelId, MethodKind, MethodSet};

const PASSWORD: &str = "s3cret password";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    /// The `password` method.
    Password,
    /// Keyboard-interactive with one hidden "Password:" prompt (PAM's).
    KeyboardPassword,
    /// Keyboard-interactive with a visible code and a hidden password.
    KeyboardTwoPrompts,
}

impl Handler {
    fn keyboard(&self, response: Option<Response<'_>>) -> Auth {
        let Some(response) = response else {
            let prompts: Vec<(Cow<'static, str>, bool)> = match self.style {
                Style::Password => return Auth::reject(),
                Style::KeyboardPassword => vec![(Cow::Borrowed("Password: "), false)],
                Style::KeyboardTwoPrompts => vec![
                    (Cow::Borrowed("Code: "), true),
                    (Cow::Borrowed("Password: "), false),
                ],
            };
            return Auth::Partial {
                name: Cow::Borrowed("Test login"),
                instructions: Cow::Borrowed("Answer the questions."),
                prompts: Cow::Owned(prompts),
            };
        };
        let answers: Vec<String> = response
            .map(|answer| String::from_utf8_lossy(&answer).into_owned())
            .collect();
        let expected: Vec<&str> = match self.style {
            Style::Password => return Auth::reject(),
            Style::KeyboardPassword => vec![PASSWORD],
            Style::KeyboardTwoPrompts => vec!["1234", PASSWORD],
        };
        if answers == expected {
            Auth::Accept
        } else {
            Auth::reject()
        }
    }
}

/// What serves the `sftp` subsystem.
#[derive(Clone)]
enum Upstream {
    /// OpenSSH's `sftp-server`, talked to through pipes.
    Program(std::path::PathBuf),
    /// A throwaway `sshd` on this port, logged in to with this key.
    Sshd { port: u16, key: std::path::PathBuf },
}

/// Accepts any host key (the relay's own `sshd`).
struct TrustingClient;

impl russh::client::Handler for TrustingClient {
    type Error = russh::Error;

    fn check_server_key(
        &mut self,
        _key: &russh::keys::PublicKeyOrCertificate,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        std::future::ready(Ok(true))
    }
}

/// Serves `channel` with the `sftp` subsystem of `upstream`.
async fn serve_sftp(channel: Channel<Msg>, upstream: Upstream) {
    let (mut from_client, mut to_client) = tokio::io::split(channel.into_stream());
    match upstream {
        Upstream::Program(program) => {
            let Ok(mut child) = tokio::process::Command::new(program)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
            else {
                return;
            };
            let (Some(mut input), Some(mut output)) = (child.stdin.take(), child.stdout.take())
            else {
                return;
            };
            let upload = tokio::io::copy(&mut from_client, &mut input);
            let download = async {
                let _ = tokio::io::copy(&mut output, &mut to_client).await;
                let _ = tokio::io::AsyncWriteExt::shutdown(&mut to_client).await;
            };
            tokio::select! {
                _ = upload => {}
                () = download => {}
            }
            let _ = child.kill().await;
        }
        Upstream::Sshd { port, key } => {
            let Ok(mut session) = russh::client::connect(
                Arc::new(russh::client::Config::default()),
                ("127.0.0.1", port),
                TrustingClient,
            )
            .await
            else {
                return;
            };
            let Ok(key) = russh::keys::load_secret_key(&key, None) else {
                return;
            };
            let logged_in = session
                .authenticate_publickey(
                    Sshd::user(),
                    russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), None),
                )
                .await;
            if !matches!(logged_in, Ok(russh::client::AuthResult::Success)) {
                return;
            }
            let Ok(upstream) = session.channel_open_session().await else {
                return;
            };
            if upstream.request_subsystem(true, "sftp").await.is_err() {
                return;
            }
            let (mut from_server, mut to_server) = tokio::io::split(upstream.into_stream());
            let upload = async {
                let _ = tokio::io::copy(&mut from_client, &mut to_server).await;
                let _ = tokio::io::AsyncWriteExt::shutdown(&mut to_server).await;
            };
            let download = async {
                let _ = tokio::io::copy(&mut from_server, &mut to_client).await;
                let _ = tokio::io::AsyncWriteExt::shutdown(&mut to_client).await;
            };
            tokio::select! {
                () = upload => {}
                () = download => {}
            }
        }
    }
}

#[derive(Clone)]
struct Handler {
    style: Style,
    upstream: Upstream,
    channels: Arc<tokio::sync::Mutex<HashMap<ChannelId, Channel<Msg>>>>,
}

impl russh::server::Handler for Handler {
    type Error = russh::Error;

    fn auth_password(
        &mut self,
        _user: &str,
        password: &str,
    ) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        std::future::ready(Ok(
            if self.style == Style::Password && password == PASSWORD {
                Auth::Accept
            } else {
                // Like OpenSSH, let the client try again (russh would drop
                // the method after one wrong password).
                let mut methods = MethodSet::empty();
                methods.push(MethodKind::Password);
                Auth::Reject {
                    proceed_with_methods: Some(methods),
                    partial_success: false,
                }
            },
        ))
    }

    fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _user: &str,
        _submethods: &str,
        response: Option<Response<'a>>,
    ) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        std::future::ready(Ok(self.keyboard(response)))
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.lock().await.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let channel = self.channels.lock().await.remove(&channel_id);
        let (Some(channel), "sftp") = (channel, name) else {
            session.channel_failure(channel_id)?;
            return Ok(());
        };
        session.channel_success(channel_id)?;
        tokio::spawn(serve_sftp(channel, self.upstream.clone()));
        Ok(())
    }
}

/// The test server: listens on a free port of 127.0.0.1 until dropped.
struct Server {
    folder: TempFolder,
    /// The folder the tests work in.
    root: std::path::PathBuf,
    /// The `sshd` the channels are relayed to (Windows).
    _sshd: Option<Sshd>,
    port: u16,
    /// Serves the connections; dropped with the server.
    _runtime: tokio::runtime::Runtime,
}

impl Server {
    fn start(name: &str, style: Style) -> Option<Self> {
        let folder = TempFolder::new(name);
        let (upstream, root, sshd) = if cfg!(windows) {
            let sshd = Sshd::start(&format!("{name}-upstream"))?;
            let upstream = Upstream::Sshd {
                port: sshd.port,
                key: sshd.key("user_key"),
            };
            (upstream, sshd.root(), Some(sshd))
        } else {
            let Some(sftp_server) = common::sftp_server_program() else {
                eprintln!("skipped: OpenSSH's sftp-server is not installed");
                return None;
            };
            let root = folder.0.join("root");
            std::fs::create_dir(&root).unwrap();
            (Upstream::Program(sftp_server), root, None)
        };
        let host_key = keygen(&folder.0, "host_key", "");
        let mut methods = MethodSet::empty();
        methods.push(match style {
            Style::Password => MethodKind::Password,
            Style::KeyboardPassword | Style::KeyboardTwoPrompts => MethodKind::KeyboardInteractive,
        });
        let mut config = russh::server::Config::default();
        config.methods = methods;
        config.auth_rejection_time = Duration::ZERO;
        config.auth_rejection_time_initial = Some(Duration::ZERO);
        config.keys = vec![russh::keys::load_secret_key(&host_key, None).unwrap()];
        let config = Arc::new(config);
        let handler = Handler {
            style,
            upstream,
            channels: Arc::default(),
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        runtime.spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let config = config.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    if let Ok(session) = russh::server::run_stream(config, socket, handler).await {
                        let _ = session.await;
                    }
                });
            }
        });
        std::fs::write(
            folder.0.join("known_hosts"),
            format!("[127.0.0.1]:{port} {}\n", public_key(&host_key)),
        )
        .unwrap();
        Some(Self {
            folder,
            root,
            _sshd: sshd,
            port,
            _runtime: runtime,
        })
    }

    fn uri(&self) -> String {
        format!(
            "sftp://tester@127.0.0.1:{}{}",
            self.port,
            common::remote_path(&self.root)
        )
    }

    fn settings(&self) -> SshSettings {
        SshSettings {
            identity_files: Vec::new(),
            user_known_hosts: vec![self.folder.0.join("known_hosts")],
            global_known_hosts: Vec::new(),
            ..SshSettings::defaults(None, AgentSource::None)
        }
    }
}

fn root(server: &Server) -> lcmd_core::Location {
    lcmd_core::Location::Remote { uri: server.uri() }
}

#[test]
fn a_name_that_cannot_be_looked_up_is_said() {
    let prompter = Scripted::new(Vec::new());
    // `.invalid` never has an address, with or without a network.
    let error = connect(
        &backend(SshSettings::defaults(None, AgentSource::None)),
        "sftp://me@lcmd-nonexistent.invalid/",
        Login::default(),
        &prompter,
    )
    .unwrap_err();
    assert!(matches!(error, ConnectError::Unreachable { .. }), "{error}");
    let expected = lcmd_core::network::name_lookup_failed();
    assert!(error.to_string().ends_with(&expected), "{error}");
    assert!(prompter.asked().is_empty());
}

#[test]
fn a_name_lookup_that_takes_too_long_is_said() {
    let vfs = backend(SshSettings::defaults(None, AgentSource::None));
    // No time at all: as with a name server that does not answer.
    vfs.set_connect_timeout(Duration::ZERO);
    let error = connect(
        &vfs,
        "sftp://me@lcmd-nonexistent.invalid/",
        Login::default(),
        &Scripted::new(Vec::new()),
    )
    .unwrap_err();
    assert!(matches!(error, ConnectError::Unreachable { .. }), "{error}");
    let expected = lcmd_core::network::name_lookup_failed();
    assert!(error.to_string().ends_with(&expected), "{error}");
}

#[test]
fn a_password_is_asked_until_it_is_right_and_kept_for_reconnecting() {
    let Some(server) = Server::start("password", Style::Password) else {
        return;
    };
    let vfs = backend(server.settings());
    let prompter = Scripted::new(vec![secret("wrong"), secret(PASSWORD)]);
    let connected = connect(&vfs, &server.uri(), Login::default(), &prompter).unwrap();
    assert_eq!(connected.logged_in, LoggedIn::Password);
    let asked = prompter.asked();
    assert_eq!(asked.len(), 2, "{asked:?}");
    for (index, prompt) in asked.iter().enumerate() {
        match prompt {
            Prompt::Password { user, retry, .. } => {
                assert_eq!(user, "tester");
                assert_eq!(*retry, index > 0);
            }
            other => panic!("unexpected question {other:?}"),
        }
    }
    std::fs::write(server.root.join("file.txt"), b"over a password").unwrap();
    assert_eq!(
        vfs.stat(&root(&server)).unwrap().kind,
        lcmd_core::EntryKind::Dir
    );

    // Reconnecting uses the password given, without asking.
    vfs.break_connection(&server.uri());
    assert_eq!(
        vfs.stat(&root(&server)).unwrap().kind,
        lcmd_core::EntryKind::Dir
    );
    assert_eq!(prompter.asked().len(), 2);

    // A saved password is tried first.
    let vfs = backend(server.settings());
    let silent = Scripted::new(Vec::new());
    let saved = Login {
        password: Some(Secret::new(PASSWORD)),
        ..Login::default()
    };
    connect(&vfs, &server.uri(), saved, &silent).unwrap();
    assert!(silent.asked().is_empty());
}

#[test]
fn wrong_passwords_end_in_a_refused_login() {
    let Some(server) = Server::start("refused", Style::Password) else {
        return;
    };
    let vfs = backend(server.settings());
    let prompter = Scripted::new(vec![secret("a"), secret("b"), secret("c")]);
    match connect(&vfs, &server.uri(), Login::default(), &prompter) {
        Err(ConnectError::LoginRefused { user, attempts, .. }) => {
            assert_eq!(user, "tester");
            assert!(attempts.password_refused);
            assert_eq!(attempts.server_methods, ["password"]);
        }
        other => panic!("expected a refused login, got {other:?}"),
    }
    assert_eq!(prompter.asked().len(), 3);
    // Cancelling the question cancels the connection.
    let cancelling = Scripted::new(vec![Answer::Cancel]);
    assert!(matches!(
        connect(&vfs, &server.uri(), Login::default(), &cancelling),
        Err(ConnectError::Cancelled)
    ));
}

#[test]
fn keyboard_interactive_takes_the_password_or_asks_its_questions() {
    let Some(server) = Server::start("kbd", Style::KeyboardPassword) else {
        return;
    };
    let vfs = backend(server.settings());
    let prompter = Scripted::new(vec![secret("wrong"), secret(PASSWORD)]);
    let connected = connect(&vfs, &server.uri(), Login::default(), &prompter).unwrap();
    assert_eq!(connected.logged_in, LoggedIn::KeyboardInteractive);
    assert!(matches!(
        &prompter.asked()[..],
        [
            Prompt::Password { retry: false, .. },
            Prompt::Password { retry: true, .. }
        ]
    ));
    vfs.break_connection(&server.uri());
    vfs.stat(&root(&server)).unwrap();
    assert_eq!(prompter.asked().len(), 2);

    let Some(server) = Server::start("kbd-two", Style::KeyboardTwoPrompts) else {
        return;
    };
    let vfs = backend(server.settings());
    let prompter = Scripted::new(vec![Answer::Responses(vec![
        Secret::new("1234"),
        Secret::new(PASSWORD),
    ])]);
    let connected = connect(&vfs, &server.uri(), Login::default(), &prompter).unwrap();
    assert_eq!(connected.logged_in, LoggedIn::KeyboardInteractive);
    match &prompter.asked()[..] {
        [
            Prompt::KeyboardInteractive {
                name,
                instructions,
                prompts,
                ..
            },
        ] => {
            assert_eq!(name, "Test login");
            assert_eq!(instructions, "Answer the questions.");
            assert_eq!(
                prompts,
                &[
                    ("Code: ".to_owned(), true),
                    ("Password: ".to_owned(), false)
                ]
            );
        }
        other => panic!("unexpected questions {other:?}"),
    }
}
