//! The built-in SFTP client against a scripted SSH server (the server side
//! of `russh`, inside the test) that does what `sshd` cannot be made to do:
//! open channels nobody asked for, and accept only unusual key exchanges.

mod common;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Write as _;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use common::{KEYGEN, Scripted, TempFolder, backend, connect, keygen, public_key};
use lcmd_core::{CancelToken, Location, Vfs as _};
use lcmd_sftp::{AgentSource, Login, SshSettings};
use russh::server::{Auth, ChannelOpenHandle, Handle, Msg, Session};
use russh::{Channel, ChannelId, kex};
use russh_sftp::protocol::{
    self, Attrs, FileAttributes, OpenFlags, SftpHandle, SftpString, Status, StatusCode,
};

/// What the SFTP subsystem does with the attributes of a new file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attributes {
    /// It fails to open the file, and to change it.
    Refused,
    /// It opens the file and keeps its own permissions.
    Ignored,
    /// It takes every byte, and says at the close that it could not store
    /// them.
    NotStored,
}

/// The requests about files, in order.
type Requests = Arc<Mutex<Vec<String>>>;

/// An SFTP subsystem that greets and takes the content of files.
struct Files {
    attributes: Attributes,
    requests: Requests,
}

impl Files {
    fn note(&self, request: String) {
        self.requests.lock().unwrap().push(request);
    }

    fn ok(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        }
    }
}

impl russh_sftp::server::Handler for Files {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    fn open(
        &mut self,
        id: u32,
        _filename: SftpString,
        _flags: OpenFlags,
        attrs: FileAttributes,
    ) -> impl Future<Output = Result<protocol::Handle, Self::Error>> + Send {
        self.note(match attrs.permissions {
            Some(mode) => format!("open {:o}", mode & 0o7777),
            None => "open".to_owned(),
        });
        if attrs.permissions.is_some() && self.attributes == Attributes::Refused {
            return std::future::ready(Err(StatusCode::Failure));
        }
        std::future::ready(Ok(protocol::Handle {
            id,
            handle: "1".to_owned().into(),
        }))
    }

    fn fstat(
        &mut self,
        id: u32,
        _handle: SftpHandle,
    ) -> impl Future<Output = Result<Attrs, Self::Error>> + Send {
        std::future::ready(Ok(Attrs {
            id,
            attrs: FileAttributes {
                permissions: Some(0o100_644),
                ..FileAttributes::empty()
            },
        }))
    }

    fn fsetstat(
        &mut self,
        id: u32,
        _handle: SftpHandle,
        attrs: FileAttributes,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        self.note(format!("set {:o}", attrs.permissions.unwrap() & 0o7777));
        if self.attributes == Attributes::Refused {
            return std::future::ready(Err(StatusCode::OpUnsupported));
        }
        std::future::ready(Ok(Self::ok(id)))
    }

    fn write(
        &mut self,
        id: u32,
        _handle: SftpHandle,
        _offset: u64,
        data: Vec<u8>,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        self.note(format!("write {}", String::from_utf8_lossy(&data)));
        std::future::ready(Ok(Self::ok(id)))
    }

    fn close(
        &mut self,
        id: u32,
        _handle: SftpHandle,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        std::future::ready(if self.attributes == Attributes::NotStored {
            Err(StatusCode::Failure)
        } else {
            Ok(Self::ok(id))
        })
    }
}

struct Server {
    channels: HashMap<ChannelId, Channel<Msg>>,
    files: Option<Files>,
    /// Where the session's handle goes once the SFTP channel is up.
    ready: mpsc::Sender<Handle>,
}

impl russh::server::Handler for Server {
    type Error = russh::Error;

    fn auth_none(&mut self, _user: &str) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        std::future::ready(Ok(Auth::Accept))
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let result = match (self.channels.remove(&id), self.files.take()) {
            (Some(channel), Some(files)) if name == "sftp" => {
                let handle = session.handle();
                tokio::spawn(russh_sftp::server::run(channel.into_stream(), files));
                let _ = self.ready.send(handle);
                session.channel_success(id)
            }
            _ => session.channel_failure(id),
        };
        std::future::ready(result)
    }
}

/// A server for one connection, offering only the key exchanges `only`
/// (all the usual ones when empty).
struct Scripting {
    runtime: tokio::runtime::Runtime,
    folder: TempFolder,
    port: u16,
    ready: mpsc::Receiver<Handle>,
    requests: Requests,
}

impl Scripting {
    fn start(name: &str, only: &'static [kex::Name]) -> Option<Self> {
        Self::with_files(name, only, Attributes::Ignored)
    }

    fn with_files(name: &str, only: &'static [kex::Name], attributes: Attributes) -> Option<Self> {
        if std::process::Command::new(KEYGEN)
            .arg("-?")
            .output()
            .is_err()
        {
            eprintln!("skipped: ssh-keygen is not installed");
            return None;
        }
        let folder = TempFolder::new(name);
        let host_key = keygen(&folder.0, "host_key", "");
        let mut config = russh::server::Config::default();
        config.keys = vec![russh::keys::load_secret_key(host_key, None).unwrap()];
        if !only.is_empty() {
            config.preferred.kex = Cow::Borrowed(only);
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, ready) = mpsc::channel();
        let requests = Requests::default();
        let files = Files {
            attributes,
            requests: Arc::clone(&requests),
        };
        runtime.spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let server = Server {
                channels: HashMap::new(),
                files: Some(files),
                ready: sender,
            };
            let session = russh::server::run_stream(Arc::new(config), socket, server)
                .await
                .unwrap();
            let _ = session.await;
        });
        Some(Self {
            runtime,
            folder,
            port,
            ready,
            requests,
        })
    }

    /// Connects the client of lcmd to the server.
    fn connect(&self) -> (lcmd_sftp::SftpVfs, Handle) {
        let known_hosts = self.folder.0.join("known_hosts");
        std::fs::write(
            &known_hosts,
            format!(
                "[127.0.0.1]:{} {}\n",
                self.port,
                public_key(&self.folder.0.join("host_key"))
            ),
        )
        .unwrap();
        let vfs = backend(SshSettings {
            identity_files: Vec::new(),
            user_known_hosts: vec![known_hosts],
            global_known_hosts: Vec::new(),
            ..SshSettings::defaults(None, AgentSource::None)
        });
        connect(
            &vfs,
            &format!("sftp://tester@127.0.0.1:{}/", self.port),
            Login::default(),
            &Scripted::new(Vec::new()),
        )
        .expect("connect to the scripted server");
        let handle = self.ready.recv_timeout(Duration::from_secs(10)).unwrap();
        (vfs, handle)
    }
}

#[test]
fn channels_opened_by_the_server_are_refused() {
    let Some(server) = Scripting::start("channels", &[]) else {
        return;
    };
    let (_vfs, handle) = server.connect();
    server.runtime.block_on(async {
        let open = async {
            [
                ("session", handle.channel_open_session().await),
                (
                    "forwarded-tcpip",
                    handle
                        .channel_open_forwarded_tcpip("127.0.0.1", 80, "127.0.0.1", 1)
                        .await,
                ),
                (
                    "forwarded-streamlocal",
                    handle.channel_open_forwarded_streamlocal("/socket").await,
                ),
                (
                    "direct-tcpip",
                    handle
                        .channel_open_direct_tcpip("127.0.0.1", 80, "127.0.0.1", 1)
                        .await,
                ),
                (
                    "direct-streamlocal",
                    handle.channel_open_direct_streamlocal("/socket").await,
                ),
                ("x11", handle.channel_open_x11("127.0.0.1", 1).await),
                ("agent", handle.channel_open_agent().await),
            ]
        };
        let answers = tokio::time::timeout(Duration::from_secs(20), open)
            .await
            .expect("every request is answered");
        for (kind, answer) in answers {
            assert!(
                matches!(answer, Err(russh::Error::ChannelOpenFailure(_))),
                "a {kind} channel was not refused"
            );
        }
    });
}

#[test]
fn servers_with_only_large_dh_groups_can_be_reached() {
    const GROUPS: [&[kex::Name]; 4] = [
        &[kex::DH_G15_SHA512],
        &[kex::DH_G16_SHA512],
        &[kex::DH_G17_SHA512],
        &[kex::DH_G18_SHA512],
    ];
    for only in GROUPS {
        let Some(server) = Scripting::start("dh", only) else {
            return;
        };
        server.connect();
    }
}

#[test]
fn a_private_file_is_stored_whatever_the_server_does_with_its_permissions() {
    for (attributes, expected) in [
        (
            Attributes::Ignored,
            ["open 600", "set 600", "write content"].as_slice(),
        ),
        (
            Attributes::Refused,
            &["open 600", "open", "set 600", "write content"],
        ),
    ] {
        let Some(server) = Scripting::with_files("private", &[], attributes) else {
            return;
        };
        let (vfs, _handle) = server.connect();
        let file = Location::Remote {
            uri: format!("sftp://tester@127.0.0.1:{}/key", server.port),
        };
        let mut writer = vfs
            .open_new_with_mode(&file, Some(0o600), &CancelToken::default())
            .unwrap();
        writer.write_all(b"content").unwrap();
        writer.flush().unwrap();
        drop(writer);
        assert_eq!(*server.requests.lock().unwrap(), expected, "{attributes:?}");

        // A file that anybody may read is opened as before.
        server.requests.lock().unwrap().clear();
        let writer = vfs
            .open_new_with_mode(&file, Some(0o644), &CancelToken::default())
            .unwrap();
        drop(writer);
        assert_eq!(*server.requests.lock().unwrap(), ["open"], "{attributes:?}");
    }
}

/// A server may report only at the close that it could not store the data (a
/// quota or a full disk behind a network share): that is a failed upload, so
/// that nothing is replaced or removed because of it.
#[test]
fn an_upload_the_server_cannot_close_is_a_failure() {
    let Some(server) = Scripting::with_files("close", &[], Attributes::NotStored) else {
        return;
    };
    let (vfs, _handle) = server.connect();
    let file = Location::Remote {
        uri: format!("sftp://tester@127.0.0.1:{}/file", server.port),
    };
    let mut writer = vfs
        .open_write_with_cancel(&file, lcmd_core::WriteOpts, &CancelToken::default())
        .unwrap();
    writer.write_all(b"content").unwrap();
    assert!(writer.flush().is_err());
}
