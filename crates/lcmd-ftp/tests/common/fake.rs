//! An FTP server with a file system in memory, that can be told to answer
//! and to misbehave as real ones do. It listens on 127.0.0.1 only.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::{
    HandshakeKind, ServerConfig, ServerConnection, StreamOwned, SupportedProtocolVersion,
};

use super::certificate::Certificate;

/// How the server lists folders and what it can do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    /// `FEAT`, `MLSD`, `MFMT` (like `ProFTPD`: links look like their target).
    #[default]
    Facts,
    /// `LIST` as `ls -l`, no `FEAT`; like vsftpd.
    Unix,
    /// `LIST` as `dir`, names without case; like IIS.
    Windows,
}

#[derive(Clone, Default)]
pub struct Tls {
    pub certificate: Option<Arc<Certificate>>,
    /// TLS from the first byte.
    pub implicit: bool,
    pub only_13: bool,
    /// Data connections must resume the session of the control connection.
    pub need_resumption: bool,
    /// Data connections show this one.
    pub data_certificate: Option<Arc<Certificate>>,
}

/// How the server goes away at a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Die {
    /// The command is not done; the connection closes and no other is served.
    Stops,
    /// The command is done and not answered; then like [`Die::Stops`].
    LosesReply,
    /// The connection closes and the password is not accepted any more.
    RefusesLogin,
}

/// What happens to a download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// Only so many bytes, then "226 done".
    Lie(usize),
    /// Only so many bytes, then both connections close.
    Break(usize),
    /// Only so many bytes, then silence.
    Hang(usize),
}

/// What happens in the middle of a listing, after so many bytes of it.
#[derive(Clone, Debug)]
pub enum Halt {
    /// Both connections close.
    Break(usize),
    /// Nothing until the flag is set, then the rest.
    Pause(usize, Arc<AtomicBool>),
}

#[derive(Clone)]
pub struct Rules {
    pub style: Style,
    pub tls: Option<Tls>,
    pub login: Option<(&'static str, &'static str)>,
    pub greeting: &'static str,
    /// How many connections are served, and the refusal of the next one.
    pub most: usize,
    /// Refuse the one too many at the login (`530`), not at the greeting.
    pub refuse_at_login: bool,
    /// So many of the next connections are refused at the greeting, whatever
    /// is open.
    pub refusals: usize,
    /// A connection that was closed, a refused one as well, counts for so much
    /// longer.
    pub linger: Duration,
    /// How long a connection waits for its greeting or its refusal.
    pub greeting_delay: Duration,
    /// Raw answers instead of doing the command, by its verb: `(verb, answer,
    /// how often)`.
    pub answers: Vec<(&'static str, Vec<u8>, usize)>,
    /// Name another host in `PASV` answers.
    pub lying_pasv: bool,
    /// Listen on `::1` (where there is no `PASV`).
    pub v6: bool,
    pub epsv: bool,
    pub rest: bool,
    pub size: bool,
    pub utf8: bool,
    /// What happens to the next download.
    pub cut: Option<Cut>,
    /// Sent instead of any listing.
    pub listing: Option<Vec<u8>>,
    /// What happens to the next listings, one each.
    pub halts: VecDeque<Option<Halt>>,
    /// Answers leave one byte at a time.
    pub dribble: bool,
    /// Close the control connection after an upload instead of answering.
    pub no_final_reply: bool,
    /// Uploads lose their last byte.
    pub lossy: bool,
    /// Uploads are accepted and then neither read nor answered.
    pub stuck_upload: bool,
    /// So many `MLST` are answered; the next and what follows on its
    /// connection are read and not answered.
    pub silent_after_mlst: Option<usize>,
    /// A command with this verb, and what follows on its connection, is read
    /// and not answered.
    pub silent: Option<&'static str>,
    /// The server goes away when it gets this verb.
    pub die: Option<(&'static str, Die)>,
    /// No connection is served.
    pub down: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            style: Style::Facts,
            tls: None,
            login: None,
            greeting: "220 Ready",
            most: 10,
            refuse_at_login: false,
            refusals: 0,
            linger: Duration::ZERO,
            greeting_delay: Duration::ZERO,
            answers: Vec::new(),
            lying_pasv: false,
            v6: false,
            epsv: true,
            rest: true,
            size: true,
            utf8: true,
            cut: None,
            listing: None,
            halts: VecDeque::new(),
            dribble: false,
            no_final_reply: false,
            lossy: false,
            stuck_upload: false,
            silent_after_mlst: None,
            silent: None,
            die: None,
            down: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    File(Vec<u8>),
    Folder,
    /// A link and where it leads.
    Link(Vec<u8>),
}

#[derive(Clone, Debug)]
pub struct Node {
    pub what: What,
    /// `YYYYMMDDhhmmss`
    pub time: String,
    pub mode: u32,
}

#[derive(Default)]
pub struct State {
    /// By absolute path; the root is not in it.
    pub nodes: BTreeMap<Vec<u8>, Node>,
    pub commands: Vec<String>,
    pub open: usize,
    pub peak: usize,
    pub total: usize,
}

pub struct Server {
    pub port: u16,
    pub rules: Arc<Mutex<Rules>>,
    pub state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

enum Wire {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ServerConnection, TcpStream>>),
    Gone,
}

impl Wire {
    fn tcp(&self) -> Option<&TcpStream> {
        match self {
            Self::Plain(stream) => Some(stream),
            Self::Tls(stream) => Some(&stream.sock),
            Self::Gone => None,
        }
    }

    fn close(&mut self) {
        if let Self::Tls(stream) = self {
            stream.conn.send_close_notify();
            let _ = stream.flush();
        }
        if let Some(tcp) = self.tcp() {
            let _ = tcp.shutdown(Shutdown::Write);
        }
    }
}

impl Read for Wire {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(buffer),
            Self::Tls(stream) => stream.read(buffer),
            Self::Gone => Ok(0),
        }
    }
}

impl Write for Wire {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(data),
            Self::Tls(stream) => stream.write(data),
            Self::Gone => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            Self::Tls(stream) => stream.flush(),
            Self::Gone => Ok(()),
        }
    }
}

static TLS12: [&SupportedProtocolVersion; 2] = [&rustls::version::TLS12, &rustls::version::TLS13];
static TLS13: [&SupportedProtocolVersion; 1] = [&rustls::version::TLS13];

#[allow(deprecated)]
fn tls_config(certificate: &Certificate, only_13: bool) -> Arc<ServerConfig> {
    let versions: &[_] = if only_13 { &TLS13 } else { &TLS12 };
    Arc::new(
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(versions)
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certificate.chain(), certificate.key())
            .unwrap(),
    )
}

fn secure(tcp: TcpStream, config: &Arc<ServerConfig>) -> io::Result<Wire> {
    let connection = ServerConnection::new(config.clone()).map_err(io::Error::other)?;
    let mut stream = StreamOwned::new(connection, tcp);
    while stream.conn.is_handshaking() {
        stream.conn.complete_io(&mut stream.sock)?;
    }
    stream.flush()?;
    Ok(Wire::Tls(Box::new(stream)))
}

fn own_address(rules: &Rules) -> &'static str {
    if rules.v6 { "[::1]:0" } else { "127.0.0.1:0" }
}

impl Server {
    pub fn start(rules: Rules) -> Self {
        let listener = TcpListener::bind(own_address(&rules)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let rules = Arc::new(Mutex::new(rules));
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::spawn({
            let (rules, state, stop) = (rules.clone(), state.clone(), stop.clone());
            let configs = Configs::default();
            move || {
                while !stop.load(Ordering::Relaxed) {
                    let Ok((tcp, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    };
                    if rules.lock().unwrap().down {
                        continue;
                    }
                    tcp.set_nonblocking(false).unwrap();
                    tcp.set_nodelay(true).unwrap();
                    tcp.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
                    let mut session = Session {
                        control: Wire::Plain(tcp),
                        rules: rules.clone(),
                        state: state.clone(),
                        stop: stop.clone(),
                        configs: configs.clone(),
                        folder: b"/".to_vec(),
                        listener: None,
                        offset: 0,
                        rename: None,
                        user: String::new(),
                        logged_in: false,
                        protected: false,
                        muted: false,
                    };
                    std::thread::spawn(move || {
                        {
                            let mut state = session.state.lock().unwrap();
                            state.open += 1;
                            state.total += 1;
                            state.peak = state.peak.max(state.open);
                        }
                        let _ = session.serve();
                        session.control.close();
                        let linger = session.rules().linger;
                        if !linger.is_zero() {
                            session.control = Wire::Gone;
                            std::thread::sleep(linger);
                        }
                        session.state.lock().unwrap().open -= 1;
                    });
                }
            }
        });
        Self {
            port,
            rules,
            state,
            stop,
            thread: Some(thread),
        }
    }

    pub fn uri(&self, scheme: &str, path: &str) -> String {
        format!("{scheme}://127.0.0.1:{}{path}", self.port)
    }

    pub fn rule(&self, change: impl FnOnce(&mut Rules)) {
        change(&mut self.rules.lock().unwrap());
    }

    pub fn put(&self, path: impl AsRef<[u8]>, what: What) {
        self.state.lock().unwrap().nodes.insert(
            path.as_ref().to_vec(),
            Node {
                what,
                time: "20240506070809".to_owned(),
                mode: 0o644,
            },
        );
    }

    pub fn file(&self, path: &str) -> Option<Vec<u8>> {
        match self.node(path)?.what {
            What::File(data) => Some(data),
            _ => None,
        }
    }

    pub fn node(&self, path: &str) -> Option<Node> {
        self.state
            .lock()
            .unwrap()
            .nodes
            .get(path.as_bytes())
            .cloned()
    }

    /// The commands so far, passwords included.
    pub fn commands(&self) -> Vec<String> {
        self.state.lock().unwrap().commands.clone()
    }

    pub fn count(&self, verb: &str) -> usize {
        self.commands()
            .iter()
            .filter(|command| command.split(' ').next() == Some(verb))
            .count()
    }

    /// (now, at most, in all) connections.
    pub fn connections(&self) -> (usize, usize, usize) {
        let state = self.state.lock().unwrap();
        (state.open, state.peak, state.total)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// By the certificate.
type Configs = Arc<Mutex<Vec<(Vec<u8>, Arc<ServerConfig>)>>>;

struct Session {
    control: Wire,
    rules: Arc<Mutex<Rules>>,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    configs: Configs,
    folder: Vec<u8>,
    listener: Option<TcpListener>,
    offset: usize,
    rename: Option<Vec<u8>>,
    user: String,
    logged_in: bool,
    protected: bool,
    muted: bool,
}

const MISSING: &str = "550 No such file or directory";

impl Session {
    fn rules(&self) -> Rules {
        self.rules.lock().unwrap().clone()
    }

    fn say(&mut self, reply: &str) -> io::Result<()> {
        self.say_raw(format!("{reply}\r\n").as_bytes())
    }

    fn say_raw(&mut self, reply: &[u8]) -> io::Result<()> {
        if self.muted {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if self.rules().dribble {
            for byte in reply {
                self.control.write_all(&[*byte])?;
                self.control.flush()?;
                std::thread::sleep(Duration::from_micros(200));
            }
            return Ok(());
        }
        self.control.write_all(reply)?;
        self.control.flush()
    }

    fn line(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut line = Vec::new();
        let mut byte = [0];
        loop {
            if self.control.read(&mut byte)? == 0 {
                return Ok(None);
            }
            if byte[0] == b'\n' {
                line.pop();
                return Ok(Some(line));
            }
            line.push(byte[0]);
        }
    }

    /// The same config for a certificate each time: it holds the sessions.
    fn config(&self, certificate: &Arc<Certificate>, only_13: bool) -> Arc<ServerConfig> {
        let mut configs = self.configs.lock().unwrap();
        if let Some((_, config)) = configs.iter().find(|(der, _)| *der == certificate.der) {
            return config.clone();
        }
        let config = tls_config(certificate, only_13);
        configs.push((certificate.der.clone(), config.clone()));
        config
    }

    fn start_tls(&mut self, tls: &Tls) -> io::Result<()> {
        let certificate = tls.certificate.as_ref().unwrap();
        let config = self.config(certificate, tls.only_13);
        if let Wire::Plain(tcp) = std::mem::replace(&mut self.control, Wire::Gone) {
            self.control = secure(tcp, &config)?;
        }
        Ok(())
    }

    /// An absolute path without a trailing slash (`/` for the root).
    fn path(&self, argument: &[u8]) -> Vec<u8> {
        let mut path = if argument.starts_with(b"/") {
            argument.to_vec()
        } else {
            [&self.folder[..], b"/", argument].concat()
        };
        while path.len() > 1 && path.ends_with(b"/") {
            path.pop();
        }
        while path.starts_with(b"//") {
            path.remove(0);
        }
        self.known_case(path)
    }

    /// The path as it was made, where case does not count.
    fn known_case(&self, path: Vec<u8>) -> Vec<u8> {
        if self.rules().style != Style::Windows {
            return path;
        }
        let state = self.state.lock().unwrap();
        state
            .nodes
            .keys()
            .find(|known| known.eq_ignore_ascii_case(&path))
            .cloned()
            .unwrap_or(path)
    }

    /// The node at `path`, following a link.
    fn node(&self, path: &[u8]) -> Option<Node> {
        let state = self.state.lock().unwrap();
        let node = state.nodes.get(path)?.clone();
        match &node.what {
            What::Link(target) => {
                if target == b"/" {
                    return Some(folder());
                }
                state.nodes.get(target).cloned()
            }
            _ => Some(node),
        }
    }

    fn is_folder(&self, path: &[u8]) -> bool {
        path == b"/"
            || self
                .node(path)
                .is_some_and(|node| node.what == What::Folder)
    }

    fn parent_exists(&self, path: &[u8]) -> bool {
        let at = path.iter().rposition(|byte| *byte == b'/').unwrap();
        self.is_folder(&path[..at.max(1)])
    }

    /// Where the entries of a folder are (through a link).
    fn real(&self, path: &[u8]) -> Vec<u8> {
        match self.state.lock().unwrap().nodes.get(path) {
            Some(Node {
                what: What::Link(target),
                ..
            }) => target.clone(),
            _ => path.to_vec(),
        }
    }

    fn children(&self, folder: &[u8]) -> Vec<(Vec<u8>, Node)> {
        let mut prefix = self.real(folder);
        if prefix != b"/" {
            prefix.push(b'/');
        }
        let state = self.state.lock().unwrap();
        state
            .nodes
            .iter()
            .filter_map(|(path, node)| {
                let name = path.strip_prefix(&prefix[..])?;
                (!name.is_empty() && !name.contains(&b'/')).then(|| (name.to_vec(), node.clone()))
            })
            .collect()
    }

    fn facts(&self, path: &[u8], own: &Node) -> Vec<u8> {
        let node = self.node(path).unwrap_or_else(|| own.clone());
        let (kind, size) = match &node.what {
            What::Folder => ("dir", String::new()),
            What::File(data) => ("file", format!("size={};", data.len())),
            What::Link(_) => ("OS.unix=symlink", String::new()),
        };
        format!(
            "type={kind};{size}modify={};UNIX.mode=0{:o}; ",
            node.time, node.mode
        )
        .into_bytes()
    }

    fn listing(&self, folder: &[u8], hidden: bool) -> Vec<u8> {
        let style = self.rules().style;
        let mut out = Vec::new();
        if style == Style::Unix {
            out.extend(b"total 8\r\n");
            if hidden {
                for name in [".", ".."] {
                    out.extend(format!("drwxr-xr-x 2 0 0 4096 May 06 2024 {name}\r\n").bytes());
                }
            }
        }
        for (name, node) in self.children(folder) {
            let (letter, size, suffix) = match &node.what {
                What::Folder => ('d', 4096, Vec::new()),
                What::File(data) => ('-', data.len(), Vec::new()),
                What::Link(target) => ('l', target.len(), [b" -> ", &target[..]].concat()),
            };
            let time = &node.time;
            match style {
                Style::Facts => {
                    let path = [folder, b"/", &name].concat();
                    let path = self.path(&path);
                    out.extend(self.facts(&path, &node));
                    out.extend(&name);
                }
                Style::Unix if name.starts_with(b".") && !hidden => continue,
                Style::Unix => {
                    let rights = if node.mode == 0o600 {
                        "rw-------"
                    } else {
                        "rw-r--r--"
                    };
                    out.extend(
                        format!("{letter}{rights} 1 1000 1000 {size:>8} May 06 2024 ").bytes(),
                    );
                    out.extend(&name);
                    out.extend(suffix);
                }
                Style::Windows => {
                    let what = if letter == 'd' {
                        "       <DIR>         ".to_owned()
                    } else {
                        format!("{size:>20} ")
                    };
                    out.extend(
                        format!(
                            "{}-{}-{}  07:08AM {what}",
                            &time[4..6],
                            &time[6..8],
                            &time[2..4]
                        )
                        .bytes(),
                    );
                    out.extend(&name);
                }
            }
            out.extend(b"\r\n");
        }
        out
    }

    /// The data connection, after the reply that starts the transfer.
    fn data(&mut self) -> io::Result<Option<Wire>> {
        let Some(listener) = self.listener.take() else {
            self.say("425 Use PASV first")?;
            return Ok(None);
        };
        self.say("150 Here it comes")?;
        listener.set_nonblocking(true)?;
        let limit = Instant::now() + Duration::from_secs(60);
        let tcp = loop {
            match listener.accept() {
                Ok((tcp, _)) => break tcp,
                Err(_) if Instant::now() < limit => std::thread::sleep(Duration::from_millis(1)),
                Err(_) => {
                    self.say("425 Nobody came")?;
                    return Ok(None);
                }
            }
        };
        tcp.set_nonblocking(false)?;
        tcp.set_read_timeout(Some(Duration::from_secs(30)))?;
        let tls = match self.rules().tls {
            Some(tls) if self.protected => tls,
            _ => return Ok(Some(Wire::Plain(tcp))),
        };
        let certificate = tls
            .data_certificate
            .clone()
            .unwrap_or_else(|| tls.certificate.clone().unwrap());
        let config = self.config(&certificate, tls.only_13);
        let wire = match secure(tcp, &config) {
            Ok(wire) => wire,
            Err(error) => {
                self.say(&format!("425 TLS failed: {error}"))?;
                return Ok(None);
            }
        };
        if let Wire::Tls(stream) = &wire
            && tls.need_resumption
            && stream.conn.handshake_kind() != Some(HandshakeKind::Resumed)
        {
            drop(wire);
            self.say("522 SSL connection failed: session reuse required")?;
            return Ok(None);
        }
        Ok(Some(wire))
    }

    fn send(&mut self, content: &[u8]) -> io::Result<()> {
        let Some(mut wire) = self.data()? else {
            return Ok(());
        };
        if wire.write_all(content).is_ok() {
            wire.close();
        }
        drop(wire);
        self.say("226 Transfer complete")
    }

    /// [`Self::send`] that stops in the middle. `false`: the control
    /// connection is to close too.
    fn send_halting(&mut self, content: &[u8], halt: &Halt) -> io::Result<bool> {
        let Some(mut wire) = self.data()? else {
            return Ok(true);
        };
        let (Halt::Break(count) | Halt::Pause(count, _)) = halt;
        let (first, rest) = content.split_at((*count).min(content.len()));
        wire.write_all(first)?;
        wire.flush()?;
        match halt {
            Halt::Break(_) => {
                wire.close();
                Ok(false)
            }
            Halt::Pause(_, go) => {
                while !go.load(Ordering::Relaxed) && !self.stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if wire.write_all(rest).is_ok() {
                    wire.close();
                }
                drop(wire);
                self.say("226 Transfer complete")?;
                Ok(true)
            }
        }
    }

    fn serve(&mut self) -> io::Result<()> {
        let rules = self.rules();
        if let Some(tls) = rules.tls.as_ref().filter(|tls| tls.implicit) {
            self.start_tls(tls)?;
            self.protected = true;
        }
        let too_many = self.state.lock().unwrap().open > rules.most;
        std::thread::sleep(rules.greeting_delay);
        if (too_many && !rules.refuse_at_login) || self.refuses() {
            return self.say("421 Too many connections");
        }
        self.say(rules.greeting)?;
        while let Some(line) = self.line()? {
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            let space = line.iter().position(|byte| *byte == b' ');
            let verb = String::from_utf8_lossy(&line[..space.unwrap_or(line.len())]).to_uppercase();
            let argument = space.map_or(&b""[..], |at| &line[at + 1..]);
            self.state
                .lock()
                .unwrap()
                .commands
                .push(String::from_utf8_lossy(&line).into_owned());
            if let Some(answer) = self.scripted(&verb) {
                if answer.is_empty() {
                    return Ok(());
                }
                self.say_raw(&answer)?;
                continue;
            }
            if verb == "QUIT" {
                return self.say("221 Bye");
            }
            if !self.obey(&verb, argument, too_many)? {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Whether this connection is one of [`Rules::refusals`].
    fn refuses(&self) -> bool {
        let mut rules = self.rules.lock().unwrap();
        let refused = rules.refusals > 0;
        rules.refusals = rules.refusals.saturating_sub(1);
        refused
    }

    fn scripted(&self, verb: &str) -> Option<Vec<u8>> {
        let mut rules = self.rules.lock().unwrap();
        let (_, answer, left) = rules
            .answers
            .iter_mut()
            .find(|(wanted, _, left)| *wanted == verb && *left > 0)?;
        *left -= 1;
        Some(answer.clone())
    }

    /// Does one command; `false` ends the connection.
    #[allow(clippy::too_many_lines)]
    fn obey(&mut self, verb: &str, argument: &[u8], too_many: bool) -> io::Result<bool> {
        let rules = self.rules();
        let facts = rules.style == Style::Facts;
        if rules.down {
            return Ok(false);
        }
        if let Some((_, die)) = rules.die.filter(|(wanted, _)| *wanted == verb) {
            let mut change = self.rules.lock().unwrap();
            change.die = None;
            match die {
                Die::Stops => {
                    change.down = true;
                    return Ok(false);
                }
                Die::LosesReply => {
                    change.down = true;
                    self.muted = true;
                }
                Die::RefusesLogin => {
                    change.login = Some(("nobody", "nothing"));
                    return Ok(false);
                }
            }
        }
        if !self.logged_in && !matches!(verb, "USER" | "PASS" | "AUTH" | "FEAT" | "PBSZ" | "PROT") {
            self.say("530 Please login")?;
            return Ok(true);
        }
        let silent = rules.silent == Some(verb)
            || verb == "MLST"
                && rules.silent_after_mlst.is_some_and(|answered| {
                    let state = self.state.lock().unwrap();
                    let asked = state.commands.iter();
                    asked.filter(|c| c.starts_with("MLST ")).count() > answered
                });
        if silent {
            while !self.stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(10));
            }
            return Ok(false);
        }
        match verb {
            "AUTH" => match rules.tls.filter(|tls| !tls.implicit) {
                Some(tls) => {
                    self.say("234 Go ahead")?;
                    self.start_tls(&tls)?;
                }
                None => self.say("500 AUTH not understood")?,
            },
            "PBSZ" => self.say("200 PBSZ=0")?,
            "PROT" => {
                self.protected = argument == b"P";
                self.say("200 Protected")?;
            }
            "USER" => {
                self.user = String::from_utf8_lossy(argument).into_owned();
                self.say("331 Password required")?;
            }
            "PASS" => {
                let password = String::from_utf8_lossy(argument).into_owned();
                let right = rules
                    .login
                    .is_none_or(|(user, secret)| user == self.user && secret == password);
                if too_many {
                    self.say("530 Sorry, the maximum number of clients for this user is reached")?;
                } else if right {
                    self.logged_in = true;
                    self.say("230-Welcome\r\n 230 is not the end\r\n230 Logged in")?;
                } else {
                    self.say(&format!("530 Login incorrect ({password})"))?;
                }
            }
            "FEAT" if rules.style == Style::Unix => self.say("500 Unknown command")?,
            "FEAT" => {
                let mut lines = String::new();
                if rules.tls.is_some() {
                    lines.push_str(" AUTH TLS\r\n");
                }
                if facts {
                    lines.push_str(" MLST type*;size*;modify*;UNIX.mode*;\r\n MFMT\r\n");
                }
                if rules.rest {
                    lines.push_str(" REST STREAM\r\n");
                }
                if rules.utf8 {
                    lines.push_str(" UTF8\r\n");
                }
                if rules.size {
                    lines.push_str(" SIZE\r\n");
                }
                self.say(&format!("211-Features:\r\n{lines} MDTM\r\n211 End"))?;
            }
            "SYST" if rules.style == Style::Windows => self.say("215 Windows_NT")?,
            "SYST" => self.say("215 UNIX Type: L8")?,
            "OPTS" | "TYPE" | "NOOP" => self.say("200 OK")?,
            "PWD" => self.say("257 \"/\" is the current folder")?,
            "CWD" => {
                let path = self.path(argument);
                if self.is_folder(&path) {
                    self.folder = path;
                    self.say("250 OK")?;
                } else {
                    self.say("550 Failed to change directory")?;
                }
            }
            "EPSV" if !rules.epsv => self.say("500 EPSV not understood")?,
            "PASV" if rules.v6 => self.say("425 Not with IPv6")?,
            "EPSV" | "PASV" => {
                let listener = TcpListener::bind(own_address(&rules))?;
                let port = listener.local_addr()?.port();
                self.listener = Some(listener);
                let host = if rules.lying_pasv {
                    "203,0,113,7"
                } else {
                    "127,0,0,1"
                };
                if verb == "EPSV" {
                    self.say(&format!("229 Extended (|||{port}|)"))?;
                } else {
                    self.say(&format!(
                        "227 Entering ({host},{},{})",
                        port >> 8,
                        port & 255
                    ))?;
                }
            }
            "REST" if rules.rest => {
                self.offset = std::str::from_utf8(argument).unwrap().parse().unwrap();
                self.say("350 Continue")?;
            }
            "MLSD" | "LIST" if facts == (verb == "MLSD") => {
                let hidden = argument == b"-a" && rules.style == Style::Unix;
                if argument == b"-a" && rules.style == Style::Windows {
                    self.say("550 The system cannot find the file specified.")?;
                    return Ok(true);
                }
                let folder = self.path(if hidden { b"" } else { argument });
                if !self.is_folder(&folder) {
                    self.say(MISSING)?;
                    return Ok(true);
                }
                let content = rules
                    .listing
                    .unwrap_or_else(|| self.listing(&folder, hidden));
                let halt = self.rules.lock().unwrap().halts.pop_front().flatten();
                match halt {
                    Some(halt) => return self.send_halting(&content, &halt),
                    None => self.send(&content)?,
                }
            }
            "MLST" if facts => {
                let path = self.path(argument);
                let own = if path == b"/" {
                    Some(folder())
                } else {
                    self.state.lock().unwrap().nodes.get(&path).cloned()
                };
                match own {
                    Some(own) => {
                        let line = self.facts(&path, &own);
                        let reply = [b"250-Start\r\n ", &line[..], &path, b"\r\n250 End\r\n"];
                        self.say_raw(&reply.concat())?;
                    }
                    None => self.say(MISSING)?,
                }
            }
            "SIZE" if rules.size => match self.node(&self.path(argument)) {
                Some(Node {
                    what: What::File(data),
                    ..
                }) => self.say(&format!("213 {}", data.len()))?,
                _ => self.say("550 Could not get file size.")?,
            },
            "MDTM" => match self.node(&self.path(argument)) {
                Some(node) => self.say(&format!("213 {}", node.time))?,
                None => self.say("550 Could not get file modification time.")?,
            },
            "MFMT" if facts => {
                let (time, name) = argument.split_at(14);
                let path = self.path(&name[1..]);
                let time = String::from_utf8_lossy(time).into_owned();
                let done = self.change(&path, |node| node.time.clone_from(&time));
                self.say(if done { "213 Modify=0; x" } else { MISSING })?;
            }
            "SITE" if argument.starts_with(b"CHMOD ") && rules.style != Style::Windows => {
                let rest = &argument[6..];
                let at = rest.iter().position(|byte| *byte == b' ').unwrap();
                let mode =
                    u32::from_str_radix(std::str::from_utf8(&rest[..at]).unwrap(), 8).unwrap();
                let path = self.path(&rest[at + 1..]);
                let done = self.change(&path, |node| node.mode = mode);
                self.say(if done { "200 OK" } else { MISSING })?;
            }
            "RETR" => return self.retrieve(argument, &rules),
            "STOR" | "APPE" => return self.store(argument, verb == "APPE", &rules),
            "MKD" => {
                let path = self.path(argument);
                let known = self.state.lock().unwrap().nodes.contains_key(&path);
                if known || !self.parent_exists(&path) {
                    self.say("550 Create directory operation failed.")?;
                } else {
                    self.state.lock().unwrap().nodes.insert(path, folder());
                    self.say("257 Created")?;
                }
            }
            "RMD" => {
                let path = self.path(argument);
                let real = self.state.lock().unwrap().nodes.get(&path).cloned();
                if real.is_some_and(|node| node.what == What::Folder)
                    && self.children(&path).is_empty()
                {
                    self.state.lock().unwrap().nodes.remove(&path);
                    self.say("250 Gone")?;
                } else {
                    self.say("550 Remove directory operation failed.")?;
                }
            }
            "DELE" => {
                let path = self.path(argument);
                let mut state = self.state.lock().unwrap();
                let file = state
                    .nodes
                    .get(&path)
                    .is_some_and(|node| node.what != What::Folder);
                if file {
                    state.nodes.remove(&path);
                }
                drop(state);
                self.say(if file {
                    "250 Gone"
                } else {
                    "550 Delete operation failed."
                })?;
            }
            "RNFR" => {
                let path = self.path(argument);
                if self.state.lock().unwrap().nodes.contains_key(&path) {
                    self.rename = Some(path);
                    self.say("350 And now?")?;
                } else {
                    self.say("550 RNFR command failed.")?;
                }
            }
            "RNTO" => {
                let to = self.path(argument);
                let Some(from) = self.rename.take() else {
                    self.say("503 RNFR first")?;
                    return Ok(true);
                };
                if !self.parent_exists(&to) {
                    self.say("550 Rename failed.")?;
                    return Ok(true);
                }
                let mut state = self.state.lock().unwrap();
                let moved: Vec<_> = state
                    .nodes
                    .keys()
                    .filter(|path| {
                        path.strip_prefix(&from[..])
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
                    })
                    .cloned()
                    .collect();
                for path in moved {
                    let node = state.nodes.remove(&path).unwrap();
                    let new = [&to[..], &path[from.len()..]].concat();
                    state.nodes.insert(new, node);
                }
                drop(state);
                self.say("250 Renamed")?;
            }
            _ => self.say(&format!("500 {verb} not understood"))?,
        }
        Ok(true)
    }

    fn change(&self, path: &[u8], change: impl FnOnce(&mut Node)) -> bool {
        let mut state = self.state.lock().unwrap();
        state.nodes.get_mut(path).map(change).is_some()
    }

    fn retrieve(&mut self, argument: &[u8], rules: &Rules) -> io::Result<bool> {
        let offset = std::mem::take(&mut self.offset);
        let Some(Node {
            what: What::File(data),
            mode,
            ..
        }) = self.node(&self.path(argument))
        else {
            self.say("550 Failed to open file.")?;
            return Ok(true);
        };
        if mode == 0 {
            self.say("550 Failed to open file.")?;
            return Ok(true);
        }
        let rest = &data[offset.min(data.len())..];
        let Some(cut) = self.rules.lock().unwrap().cut.take() else {
            self.send(rest)?;
            return Ok(true);
        };
        let (Cut::Lie(count) | Cut::Break(count) | Cut::Hang(count)) = cut;
        let Some(mut wire) = self.data()? else {
            return Ok(true);
        };
        wire.write_all(&rest[..count.min(rest.len())])?;
        wire.flush()?;
        match cut {
            Cut::Lie(_) => {
                wire.close();
                drop(wire);
                self.say("226 Transfer complete")?;
                Ok(true)
            }
            Cut::Break(_) => {
                wire.close();
                Ok(false)
            }
            Cut::Hang(_) => {
                while !self.stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(rules.dribble)
            }
        }
    }

    fn store(&mut self, argument: &[u8], append: bool, rules: &Rules) -> io::Result<bool> {
        let path = self.path(argument);
        if !self.parent_exists(&path) || self.is_folder(&path) {
            self.say("553 Could not create file.")?;
            return Ok(true);
        }
        let offset = std::mem::take(&mut self.offset);
        let mut content = match self.node(&path) {
            Some(Node {
                what: What::File(data),
                ..
            }) if append => data,
            Some(Node {
                what: What::File(data),
                ..
            }) => data[..offset.min(data.len())].to_vec(),
            _ => Vec::new(),
        };
        let Some(mut wire) = self.data()? else {
            return Ok(true);
        };
        if rules.stuck_upload {
            while !self.stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(10));
            }
            return Ok(false);
        }
        let whole = wire.read_to_end(&mut content).is_ok();
        wire.close();
        drop(wire);
        if rules.lossy {
            content.pop();
        }
        self.state.lock().unwrap().nodes.insert(
            path,
            Node {
                what: What::File(content),
                time: "20260102030405".to_owned(),
                mode: 0o644,
            },
        );
        if rules.no_final_reply {
            return Ok(false);
        }
        self.say(if whole {
            "226 Transfer complete"
        } else {
            "426 Broken off"
        })?;
        Ok(true)
    }
}

fn folder() -> Node {
    Node {
        what: What::Folder,
        time: "20240506070809".to_owned(),
        mode: 0o755,
    }
}
