//! One control connection: commands, replies and data connections.
//!
//! **Commands** are built from bytes and refused before they are sent when
//! they contain a line break or NUL ([`Conn::command`] is the only way to
//! send one), so no name, user or password can add a command.
//!
//! **Data connections** are passive only (`EPSV`, else `PASV`). They always go
//! to the address of the control connection: the one in a `PASV` answer is wrong
//! behind address translation, and a hostile server could name another
//! host with it, to make lcmd connect there (FTP bounce).
//!
//! **A transfer counts when the server says so**: the end of the data proves
//! nothing (it looks the same when a connection breaks), so every transfer ends
//! with the final reply ([`Conn::finish`]). A transfer that is given up
//! closes both connections; `ABOR` is not trusted to leave them in step.

use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lcmd_core::i18n::{Fill as _, gettext};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::caps::Caps;
use crate::encoding::Names;
use crate::error::Failure;
use crate::reply::{self, BadReply, MAX_LINE, Reply, ReplyParser};
use crate::stream::Stream;
use crate::tls::{HandshakeError, Rejected, TlsSession};

/// The longest a server may take for the final reply: it may still write to
/// its disk.
const FINAL_REPLY: Duration = Duration::from_secs(120);
/// How long an explanation of a failed data connection is waited for.
const EXPLANATION: Duration = Duration::from_secs(5);
/// How long the server may take to close its side after an upload over TLS.
const DRAIN: Duration = Duration::from_secs(10);

/// The time limits of a connection.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// Reaching the server, and each step of the login.
    pub(crate) connect: Duration,
    /// Waiting for a reply.
    pub(crate) reply: Duration,
    /// Waiting for the next bytes of a transfer.
    pub(crate) data: Duration,
}

/// An open data connection.
pub(crate) struct Data {
    pub(crate) stream: Stream,
    /// The final reply, when it came before the transfer.
    early: Option<Reply>,
}

pub(crate) struct Conn {
    pub(crate) stream: Stream,
    /// Bytes read but not used yet.
    buffer: Vec<u8>,
    parser: ReplyParser,
    peer: SocketAddr,
    pub(crate) tls: Option<Arc<TlsSession>>,
    pub(crate) names: Names,
    /// The server follows Telnet: the byte 0xFF is doubled in commands and
    /// replies. (vsftpd does not.)
    pub(crate) telnet: bool,
    pub(crate) caps: Arc<Mutex<Caps>>,
    pub(crate) limits: Limits,
    /// Out of step or closed: never used again.
    pub(crate) broken: bool,
    /// The server's words when it closed the connection itself (`421`): it has
    /// too many, or this one was idle for too long.
    pub(crate) closing: Option<String>,
    pub(crate) last_used: Instant,
    /// When it was given back to the pool.
    pub(crate) idle_since: Instant,
}

/// Refuses what would end a command and start another one.
fn sendable(bytes: &[u8]) -> Result<(), Failure> {
    if bytes.iter().any(|byte| matches!(byte, b'\r' | b'\n' | 0)) {
        return Err(Failure::Other(
            ErrorKind::InvalidInput,
            gettext("the name contains a line break, which FTP cannot send"),
        ));
    }
    Ok(())
}

impl Conn {
    pub(crate) fn new(
        stream: Stream,
        peer: SocketAddr,
        caps: Arc<Mutex<Caps>>,
        limits: Limits,
    ) -> Self {
        // The control connection is silent while a long transfer runs, and
        // routers forget silent connections.
        let keepalive = socket2::TcpKeepalive::new()
            .with_time(Duration::from_secs(60))
            .with_interval(Duration::from_secs(30));
        let _ = socket2::SockRef::from(stream.tcp()).set_tcp_keepalive(&keepalive);
        let _ = stream.tcp().set_nodelay(true);
        Self {
            stream,
            buffer: Vec::new(),
            parser: ReplyParser::default(),
            peer,
            tls: None,
            names: Names::Bytes,
            telnet: true,
            caps,
            limits,
            broken: false,
            closing: None,
            last_used: Instant::now(),
            idle_since: Instant::now(),
        }
    }

    pub(crate) fn caps(&self) -> Caps {
        self.caps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn learn(&self, change: impl FnOnce(&mut Caps)) {
        change(&mut self.caps.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// Whether bytes are waiting that no command asked for.
    pub(crate) fn has_unread(&self) -> bool {
        !self.buffer.is_empty()
    }

    /// The next line without its end. Can be dropped and called again.
    async fn line(&mut self) -> Result<Vec<u8>, Failure> {
        loop {
            if let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') {
                let mut line: Vec<u8> = self.buffer.drain(..=end).collect();
                line.pop();
                while line.ends_with(b"\r") {
                    line.pop();
                }
                return Ok(line);
            }
            if self.buffer.len() > MAX_LINE {
                self.broken = true;
                return Err(Failure::Protocol(gettext("a line without an end")));
            }
            let mut piece = [0; 4096];
            match self.stream.read(&mut piece).await {
                Ok(0) => {
                    self.broken = true;
                    return Err(Failure::Lost(gettext("the server closed it")));
                }
                Ok(count) => self.buffer.extend_from_slice(&piece[..count]),
                Err(error) => {
                    self.broken = true;
                    return Err(Failure::Lost(reply::clean(error.to_string().as_bytes())));
                }
            }
        }
    }

    /// The next reply, without a time limit. Can be dropped and called again.
    async fn next_reply(&mut self) -> Result<Reply, Failure> {
        loop {
            let line = self.line().await?;
            match self.parser.push(&line) {
                Ok(Some(reply)) => {
                    if reply.code == 421 {
                        // "Closing the control connection": idle for too long,
                        // shutting down.
                        self.broken = true;
                        self.closing = Some(reply.text());
                        return Err(Failure::Lost(reply.text()));
                    }
                    return Ok(reply);
                }
                Ok(None) => {}
                Err(problem) => {
                    self.broken = true;
                    return Err(Failure::Protocol(match problem {
                        BadReply::NoCode => reply::clean(&line),
                        BadReply::TooLong => gettext("a reply without an end"),
                    }));
                }
            }
        }
    }

    pub(crate) async fn reply_within(&mut self, limit: Duration) -> Result<Reply, Failure> {
        if let Ok(reply) = timeout(limit, self.next_reply()).await {
            reply
        } else {
            self.broken = true;
            Err(Failure::TimedOut)
        }
    }

    /// Sends a command: `verb`, or `verb argument`.
    async fn send(&mut self, verb: &str, argument: Option<&[u8]>) -> Result<(), Failure> {
        let mut line = verb.as_bytes().to_vec();
        if let Some(argument) = argument {
            line.push(b' ');
            for &byte in argument {
                line.push(byte);
                if byte == 0xFF && self.telnet {
                    line.push(byte);
                }
            }
        }
        sendable(&line)?;
        line.extend_from_slice(b"\r\n");
        self.last_used = Instant::now();
        let limit = self.limits.reply;
        let sent = timeout(limit, async {
            self.stream.write_all(&line).await?;
            self.stream.flush().await
        })
        .await;
        match sent {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => {
                self.broken = true;
                // The server may have said why it closed (421).
                match timeout(Duration::from_secs(1), self.next_reply()).await {
                    Ok(Err(Failure::Lost(reason))) => Err(Failure::Lost(reason)),
                    _ => Err(Failure::Lost(reply::clean(error.to_string().as_bytes()))),
                }
            }
            Err(_) => {
                self.broken = true;
                Err(Failure::TimedOut)
            }
        }
    }

    /// Sends a command and waits for its reply, whatever it says.
    pub(crate) async fn command(
        &mut self,
        verb: &str,
        argument: Option<&[u8]>,
    ) -> Result<Reply, Failure> {
        self.send(verb, argument).await?;
        self.reply_within(self.limits.reply).await
    }

    /// The path of an address as this server's bytes.
    pub(crate) fn server_path(&self, path: &[u8]) -> Result<Vec<u8>, Failure> {
        sendable(path)?;
        self.names.to_server(path).map_err(|missing| {
            Failure::Other(
                ErrorKind::InvalidInput,
                // Translators: {character} is one character of a file name.
                gettext("the server's encoding of names has no “{character}”")
                    .fill(&[("character", &missing.0.to_string())]),
            )
        })
    }

    async fn connect_to(&self, port: u16) -> Result<TcpStream, String> {
        let address = SocketAddr::new(self.peer.ip(), port);
        match timeout(self.limits.connect, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => Ok(stream),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err(gettext("no answer")),
        }
    }

    /// Opens the TCP connection for a transfer.
    async fn passive(&mut self) -> Result<TcpStream, Failure> {
        let failed = |reason: String| {
            Failure::Other(
                ErrorKind::Other,
                // Translators: FTP sends files over a second connection. {reason} is a system error message.
                gettext("the data connection could not be opened (perhaps a firewall is in the way): {reason}")
                    .fill(&[("reason", &reason)]),
            )
        };
        let v4 = self.peer.ip().to_canonical().is_ipv4();
        let mut problem = None;
        if self.caps().epsv || !v4 {
            let answer = self.command("EPSV", None).await?;
            if let Some(port) = (answer.code == 229)
                .then(|| reply::extended_passive_port(answer.first()))
                .flatten()
            {
                match self.connect_to(port).await {
                    Ok(stream) => return Ok(stream),
                    // Some firewalls open only the ports of PASV answers.
                    Err(reason) => problem = Some(failed(reason)),
                }
            } else {
                problem = Some(Failure::Refused(answer));
            }
            if !v4 {
                return Err(problem.unwrap_or(Failure::Unsupported));
            }
        }
        let answer = self.command("PASV", None).await?;
        let port = (answer.code == 227)
            .then(|| {
                answer
                    .lines
                    .iter()
                    .find_map(|line| reply::passive_port(line))
            })
            .flatten();
        let Some(port) = port else {
            return Err(problem.unwrap_or(Failure::Refused(answer)));
        };
        let stream = self.connect_to(port).await.map_err(failed)?;
        // PASV works and EPSV did not.
        self.learn(|caps| caps.epsv = false);
        Ok(stream)
    }

    /// Starts a transfer: `verb argument` from byte `offset` on.
    pub(crate) async fn open_data(
        &mut self,
        verb: &str,
        argument: Option<&[u8]>,
        offset: u64,
    ) -> Result<Data, Failure> {
        if self.tls.as_ref().is_some_and(|tls| tls.used_up()) {
            // A new connection has a new session (see `tls`).
            self.broken = true;
            return Err(Failure::Lost(gettext(
                "its TLS session cannot be resumed again",
            )));
        }
        let tcp = self.passive().await?;
        if offset > 0 {
            let reply = self
                .command("REST", Some(offset.to_string().as_bytes()))
                .await?;
            if reply.code != 350 {
                self.learn(|caps| caps.rest = false);
                return Err(Failure::Unsupported);
            }
        }
        self.send(verb, argument).await?;
        let Some(tls) = self.tls.clone() else {
            let early = self.transfer_starts().await?;
            return Ok(Data {
                stream: Stream::Plain(tcp),
                early,
            });
        };
        // Most servers answer first and then start TLS, some the other way
        // round.
        let limit = self.limits.reply;
        let handshake = timeout(limit, tls.handshake(tcp));
        tokio::pin!(handshake);
        let mut started: Option<Option<Reply>> = None;
        let mut secured = None;
        while started.is_none() || secured.is_none() {
            tokio::select! {
                reply = self.transfer_starts(), if started.is_none() => started = Some(reply?),
                result = &mut handshake, if secured.is_none() => match result {
                    Ok(Ok(stream)) => secured = Some(stream),
                    Ok(Err(error)) => return Err(self.data_tls_failed(error, started.is_some()).await),
                    Err(_) => {
                        self.broken = true;
                        return Err(Failure::TimedOut);
                    }
                },
            }
        }
        let Some(stream) = secured else {
            return Err(Failure::TimedOut);
        };
        Ok(Data {
            stream: Stream::Tls(Box::new(stream)),
            early: started.flatten(),
        })
    }

    /// Waits for the reply that starts a transfer. A final "done" at once
    /// (nothing to send) is returned.
    async fn transfer_starts(&mut self) -> Result<Option<Reply>, Failure> {
        let reply = self.reply_within(self.limits.reply).await?;
        if reply.is_preliminary() {
            Ok(None)
        } else if reply.is_ok() {
            Ok(Some(reply))
        } else {
            Err(Failure::Refused(reply))
        }
    }

    /// Why TLS of a data connection failed: the server's words when it says
    /// something ("session reuse required").
    async fn data_tls_failed(&mut self, error: HandshakeError, started: bool) -> Failure {
        self.broken = true;
        let reason = match error {
            HandshakeError::Rejected(Rejected::Another) => {
                return Failure::Other(
                    ErrorKind::InvalidData,
                    gettext(
                        "the data connection leads to another server: its certificate is not that of the connection",
                    ),
                );
            }
            HandshakeError::Rejected(_) => gettext("the certificate was refused"),
            HandshakeError::OtherVersion(text) | HandshakeError::Failed(text) => text,
        };
        for _ in 0..=usize::from(!started) {
            match self.reply_within(EXPLANATION).await {
                Ok(reply) if reply.is_preliminary() => {}
                Ok(reply) if !reply.is_ok() => return Failure::Refused(reply),
                _ => break,
            }
        }
        Failure::Other(
            ErrorKind::Other,
            // Translators: FTP sends files over a second connection. {reason} is a technical error message.
            gettext("the data connection could not be encrypted: {reason}")
                .fill(&[("reason", &reason)]),
        )
    }

    /// Reads the next bytes of a download into `buffer`; 0 at the end of the
    /// connection, which says nothing about the end of the file.
    pub(crate) async fn receive(
        &mut self,
        data: &mut Data,
        buffer: &mut [u8],
    ) -> Result<usize, Failure> {
        match timeout(self.limits.data, data.stream.read(buffer)).await {
            Ok(Ok(count)) => Ok(count),
            // Many servers close TLS connections without saying goodbye; the
            // final reply and the size decide, as for plain ones.
            Ok(Err(error)) if error.kind() == ErrorKind::UnexpectedEof => Ok(0),
            Ok(Err(error)) => {
                self.broken = true;
                Err(Failure::Lost(reply::clean(error.to_string().as_bytes())))
            }
            Err(_) => {
                self.broken = true;
                Err(Failure::TimedOut)
            }
        }
    }

    pub(crate) async fn transmit(&mut self, data: &mut Data, bytes: &[u8]) -> Result<(), Failure> {
        let limit = self.limits.data;
        let mut rest = bytes;
        while !rest.is_empty() {
            let failure = match timeout(limit, data.stream.write(rest)).await {
                Ok(Ok(count)) if count > 0 => {
                    rest = &rest[count..];
                    continue;
                }
                Ok(Ok(_)) => Failure::Lost(gettext("the server closed it")),
                Ok(Err(error)) => Failure::Lost(reply::clean(error.to_string().as_bytes())),
                Err(_) => Failure::TimedOut,
            };
            // The server closed the data connection: it says why (disk full).
            let told = self.reply_within(EXPLANATION).await;
            self.broken = true;
            return Err(match told {
                Ok(reply) if !reply.is_ok() && !reply.is_preliminary() => Failure::Refused(reply),
                _ => failure,
            });
        }
        Ok(())
    }

    /// Ends a download: the final reply decides.
    pub(crate) async fn finish(&mut self, data: Data) -> Result<(), Failure> {
        let Data { stream, early } = data;
        drop(stream);
        self.final_reply(early).await
    }

    /// Ends an upload: everything is sent, then the final reply decides.
    pub(crate) async fn finish_upload(&mut self, data: Data) -> Result<(), Failure> {
        let Data { mut stream, early } = data;
        let limit = self.limits.data;
        let closed = timeout(limit, async {
            stream.flush().await?;
            stream.shutdown().await
        })
        .await;
        if matches!(stream, Stream::Tls(_)) && matches!(closed, Ok(Ok(()))) {
            // Reading to the end takes the session tickets, and a connection
            // closed with unread data is reset, which some servers take for a
            // broken upload.
            let mut rest = [0; 1024];
            let _ = timeout(DRAIN, async {
                while stream.read(&mut rest).await.is_ok_and(|count| count > 0) {}
            })
            .await;
        }
        drop(stream);
        let done = self.final_reply(early).await;
        match closed {
            Ok(Ok(())) => done,
            _ if done.is_err() => done,
            Ok(Err(error)) => Err(Failure::Lost(reply::clean(error.to_string().as_bytes()))),
            Err(_) => Err(Failure::TimedOut),
        }
    }

    async fn final_reply(&mut self, early: Option<Reply>) -> Result<(), Failure> {
        let reply = match early {
            Some(reply) => reply,
            None => {
                self.reply_within(FINAL_REPLY.max(self.limits.reply))
                    .await?
            }
        };
        self.last_used = Instant::now();
        if reply.is_ok() {
            Ok(())
        } else {
            if reply.is_preliminary() {
                self.broken = true;
            }
            Err(Failure::Refused(reply))
        }
    }

    /// Gives a transfer up: the server is given a moment to notice that the
    /// data connection is gone (a Windows server keeps the file open until
    /// then), and this connection is not used again.
    pub(crate) async fn give_up(&mut self, data: Data) {
        drop(data);
        if !self.broken {
            let _ = self.reply_within(Duration::from_secs(2)).await;
        }
        self.quit().await;
    }

    /// Says goodbye, briefly.
    pub(crate) async fn quit(&mut self) {
        let _ = timeout(Duration::from_millis(500), async {
            if !self.broken {
                let _ = self.stream.write_all(b"QUIT\r\n").await;
            }
            let _ = self.stream.shutdown().await;
        })
        .await;
        self.broken = true;
    }
}
