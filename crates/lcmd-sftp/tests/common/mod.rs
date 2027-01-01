//! A throwaway OpenSSH server (`sshd` as the test user, on a free port of
//! 127.0.0.1, with keys made by `ssh-keygen` in a temporary folder), the
//! SSH settings that point the client at that folder only (never `~/.ssh`
//! or the session's agent), and a scripted prompter.
//!
//! The tests skip (printing why) when `sshd` or `ssh-keygen` is not
//! installed; tools/test-in-container.sh has both. On Windows the server is
//! the `sshd.exe` of the "OpenSSH Server" optional feature, run the same way
//! (as the test user, never the system service); the agent tests there use
//! the OpenSSH agent service only when `LCMD_SFTP_TEST_SYSTEM_AGENT` is set
//! (they add a throwaway key to it and remove it again).

#![allow(dead_code)]

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lcmd_core::network::Secret;
use lcmd_core::{CancelToken, Location};
use lcmd_sftp::{
    AgentSource, Answer, ConnectError, Connected, Login, Prompt, Prompter, SftpUri, SftpVfs,
    SshSettings,
};

pub const PASSPHRASE: &str = "correct horse battery staple";

/// OpenSSH's key tool (on `PATH`, also on Windows).
pub const KEYGEN: &str = "ssh-keygen";

static NEXT: AtomicU64 = AtomicU64::new(0);

/// The first of `candidates` that exists.
fn program(candidates: &[&str]) -> Option<PathBuf> {
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|path| path.exists())
}

/// The folder of Windows' own OpenSSH programs.
#[cfg(windows)]
fn windows_openssh(name: &str) -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    format!(r"{root}\System32\OpenSSH\{name}")
}

pub fn sshd_program() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        program(&[&windows_openssh("sshd.exe")])
    }
    #[cfg(not(windows))]
    {
        program(&["/usr/bin/sshd", "/usr/sbin/sshd"])
    }
}

/// The line that turns off `PerSourcePenalties` (OpenSSH 9.8 and newer).
const NO_PENALTIES: &str = "PerSourcePenalties no\n";

/// Adds [`NO_PENALTIES`] to the `sshd` configuration `config` when this
/// `sshd` knows the option (`sshd -t` accepts it; older ones, such as the
/// OpenSSH 9.5 of Windows, refuse to start with it).
///
/// Without it a newer `sshd` penalises 127.0.0.1 for every connection that
/// ends before logging in (the readiness probe of [`wait_for_port`], a test
/// that refuses the host key) and then resets the next connection of the
/// test with "Connection reset by peer".
pub fn allow_unauthenticated_disconnects(config: &Path) {
    static KNOWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let original = fs::read_to_string(config).unwrap();
    let with = format!("{original}{NO_PENALTIES}");
    fs::write(config, &with).unwrap();
    let known = *KNOWN.get_or_init(|| {
        Command::new(sshd_program().unwrap())
            .arg("-t")
            .arg("-f")
            .arg(config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    });
    if !known {
        fs::write(config, original).unwrap();
    }
}

pub fn sftp_server_program() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        program(&[&windows_openssh("sftp-server.exe")])
    }
    #[cfg(not(windows))]
    {
        program(&[
            "/usr/lib/ssh/sftp-server",
            "/usr/lib/openssh/sftp-server",
            "/usr/libexec/openssh/sftp-server",
            "/usr/libexec/sftp-server",
        ])
    }
}

/// How a local path is named on the test server: itself on Unix; on
/// Windows OpenSSH's `/C:/folder/file`.
pub fn remote_path(path: &Path) -> String {
    #[cfg(windows)]
    {
        format!("/{}", path.display().to_string().replace('\\', "/"))
    }
    #[cfg(not(windows))]
    {
        path.display().to_string()
    }
}

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("-?")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

pub fn run(program: &str, args: &[&str]) {
    // Only the status counts: no output handles are passed on (on Windows
    // an inherited console or pipe once kept `ssh-keygen` from finishing).
    let status = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap_or_else(|error| panic!("{program}: {error}"));
    assert!(status.success(), "{program} {args:?} failed");
}

/// A fresh temporary folder (removed on drop).
pub struct TempFolder(pub PathBuf);

impl TempFolder {
    pub fn new(name: &str) -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("lcmd-sftp-{name}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self(path)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        // Windows cannot remove a file a process still has open, and the
        // processes of a stopped server take a moment to end.
        for _ in 0..50 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Makes an ed25519 key `name` in `dir` (encrypted with `passphrase` when
/// not empty).
pub fn keygen(dir: &Path, name: &str, passphrase: &str) -> PathBuf {
    let path = dir.join(name);
    run(
        KEYGEN,
        &[
            "-q",
            "-t",
            "ed25519",
            "-N",
            passphrase,
            "-C",
            name,
            "-f",
            path.to_str().unwrap(),
        ],
    );
    path
}

/// The `type base64` part of a `.pub` file.
pub fn public_key(path: &Path) -> String {
    let text = fs::read_to_string(path.with_extension("pub")).unwrap();
    let mut fields = text.split_whitespace();
    format!("{} {}", fields.next().unwrap(), fields.next().unwrap())
}

/// The processes started by `pid`, at any depth (from `/proc`).
#[cfg(unix)]
fn descendants(pid: u32) -> Vec<u32> {
    let mut parents: Vec<(u32, u32)> = Vec::new();
    for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(child) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // "pid (comm) state ppid ...": the command may contain spaces.
        let Some(parent) = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|ppid| ppid.parse().ok())
        else {
            continue;
        };
        parents.push((child, parent));
    }
    let mut found = vec![pid];
    let mut index = 0;
    while index < found.len() {
        let parent = found[index];
        found.extend(
            parents
                .iter()
                .filter(|(_, of)| *of == parent)
                .map(|(child, _)| *child),
        );
        index += 1;
    }
    found.remove(0);
    found
}

pub fn free_port() -> u16 {
    // The tests run in parallel and a server binds its port a moment after it
    // was chosen here: without the list two tests could get the same port, and
    // one would then talk to the other's server.
    static GIVEN: Mutex<Vec<u16>> = Mutex::new(Vec::new());
    let mut given = GIVEN.lock().unwrap();
    loop {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        if !given.contains(&port) {
            given.push(port);
            return port;
        }
    }
}

pub fn wait_for_port(port: u16) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "the server did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A throwaway `sshd` that takes the keys `user_key` and `encrypted_key`
/// (no passwords: a server not run as root cannot check them).
pub struct Sshd {
    pub folder: TempFolder,
    pub port: u16,
    process: Option<Child>,
    agent: Mutex<Option<Child>>,
    /// Keys this test added to the system agent (Windows), removed on drop.
    system_agent_keys: Mutex<Vec<PathBuf>>,
}

impl Sshd {
    /// Starts the server, or `None` (printing why) when OpenSSH is missing.
    pub fn start(name: &str) -> Option<Self> {
        if sshd_program().is_none() || !have(KEYGEN) {
            eprintln!("skipped: sshd or ssh-keygen is not installed");
            return None;
        }
        let folder = TempFolder::new(name);
        let dir = &folder.0;
        keygen(dir, "host_key", "");
        keygen(dir, "other_host_key", "");
        keygen(dir, "user_key", "");
        keygen(dir, "encrypted_key", PASSPHRASE);
        keygen(dir, "stray_key", "");
        keygen(dir, "stray_encrypted_key", PASSPHRASE);
        let authorized = format!(
            "{}\n{}\n",
            public_key(&dir.join("user_key")),
            public_key(&dir.join("encrypted_key"))
        );
        fs::write(dir.join("authorized_keys"), authorized).unwrap();
        fs::create_dir(dir.join("root")).unwrap();
        let mut server = Self {
            folder,
            port: free_port(),
            process: None,
            agent: Mutex::new(None),
            system_agent_keys: Mutex::new(Vec::new()),
        };
        server.spawn();
        Some(server)
    }

    pub fn dir(&self) -> &Path {
        &self.folder.0
    }

    /// The folder the tests work in (empty at the start).
    pub fn root(&self) -> PathBuf {
        self.dir().join("root")
    }

    fn spawn(&mut self) {
        let dir = self.dir().to_owned();
        // Windows' sshd takes forward slashes and has no PAM.
        let dir_text = dir.display().to_string().replace('\\', "/");
        let pam = if cfg!(windows) { "" } else { "UsePAM no\n" };
        let config = format!(
            "Port {port}\nListenAddress 127.0.0.1\nHostKey {dir_text}/host_key\n\
             AuthorizedKeysFile {dir_text}/authorized_keys\nPasswordAuthentication no\n\
             KbdInteractiveAuthentication no\n{pam}StrictModes no\nPidFile none\n\
             Subsystem sftp internal-sftp\n",
            port = self.port,
        );
        fs::write(dir.join("sshd_config"), config).unwrap();
        allow_unauthenticated_disconnects(&dir.join("sshd_config"));
        let child = Command::new(sshd_program().unwrap())
            .arg("-D")
            .arg("-E")
            .arg(dir.join("sshd.log"))
            .arg("-f")
            .arg(dir.join("sshd_config"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.process = Some(child);
        wait_for_port(self.port);
    }

    /// Stops the server and drops its connections, as a server going away
    /// would: the processes serving them are children of the `sshd` this
    /// test started.
    #[cfg(unix)]
    pub fn stop(&mut self) {
        if let Some(mut child) = self.process.take() {
            let descendants = descendants(child.id());
            let _ = child.kill();
            let _ = child.wait();
            for pid in descendants {
                let _ = Command::new("kill")
                    .arg("-9")
                    .arg(pid.to_string())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }

    /// Stops (`STOP`) or continues (`CONT`) the processes serving the
    /// connections: they stay open but nothing answers, as with a server or
    /// a link that hangs. The listener goes on.
    #[cfg(unix)]
    pub fn signal_sessions(&self, signal: &str) {
        let Some(child) = &self.process else {
            return;
        };
        for pid in descendants(child.id()) {
            let _ = Command::new("kill")
                .arg(format!("-{signal}"))
                .arg(pid.to_string())
                .stderr(Stdio::null())
                .status();
        }
    }

    /// Starts the server again on the same port.
    #[cfg(unix)]
    pub fn restart(&mut self) {
        self.stop();
        self.spawn();
    }

    pub fn key(&self, name: &str) -> PathBuf {
        self.dir().join(name)
    }

    pub fn known_hosts(&self) -> PathBuf {
        self.dir().join("known_hosts")
    }

    /// The `known_hosts` name of the server.
    pub fn host_name(&self) -> String {
        format!("[127.0.0.1]:{}", self.port)
    }

    /// Writes the server's real host key into `known_hosts`.
    pub fn trust(&self) {
        self.trust_key("host_key");
    }

    /// Writes the key `name` into `known_hosts` as the server's.
    pub fn trust_key(&self, name: &str) {
        fs::write(
            self.known_hosts(),
            format!("{} {}\n", self.host_name(), public_key(&self.key(name))),
        )
        .unwrap();
    }

    pub fn user() -> String {
        lcmd_core::network::ssh::local_user_name()
    }

    /// The URI of `path` on the server.
    pub fn uri(&self, path: &Path) -> String {
        format!(
            "sftp://{}@127.0.0.1:{}{}",
            Self::user(),
            self.port,
            remote_path(path)
        )
    }

    pub fn location(&self, path: &Path) -> Location {
        Location::Remote {
            uri: self.uri(path),
        }
    }

    /// The SSH settings of the tests: `user_key` as the only default key,
    /// this folder's `known_hosts`, no agent.
    pub fn settings(&self) -> SshSettings {
        SshSettings {
            identity_files: vec![self.key("user_key")],
            user_known_hosts: vec![self.known_hosts()],
            global_known_hosts: Vec::new(),
            ..SshSettings::defaults(None, AgentSource::None)
        }
    }

    /// An agent that holds the key `name`, or `None` (printing why) when
    /// the tests may not use one.
    ///
    /// On Unix: a private `ssh-agent` with its socket in this folder. On
    /// Windows the OpenSSH agent is a service with one pipe per user, so it
    /// is used only when `LCMD_SFTP_TEST_SYSTEM_AGENT` is set: the key is
    /// added with `ssh-add` and removed again when the server is dropped.
    #[cfg(windows)]
    pub fn agent_with(&self, name: &str) -> Option<AgentSource> {
        if std::env::var_os("LCMD_SFTP_TEST_SYSTEM_AGENT").is_none() {
            eprintln!("skipped: set LCMD_SFTP_TEST_SYSTEM_AGENT to use the OpenSSH agent service");
            return None;
        }
        let key = self.key(name);
        let status = Command::new("ssh-add")
            .arg("-q")
            .arg(&key)
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(
            status.success(),
            "ssh-add failed (is the ssh-agent service running?)"
        );
        self.system_agent_keys.lock().unwrap().push(key);
        Some(AgentSource::Windows {
            pipe: lcmd_sftp::WINDOWS_AGENT_PIPE.to_owned(),
        })
    }

    /// Removes the key `name` from the system agent when the server is
    /// dropped (a key the test added another way).
    #[cfg(windows)]
    pub fn forget_from_system_agent(&self, name: &str) {
        self.system_agent_keys.lock().unwrap().push(self.key(name));
    }

    /// See the Windows variant (which may have none).
    #[cfg(not(windows))]
    #[allow(clippy::unnecessary_wraps)]
    pub fn agent_with(&self, name: &str) -> Option<AgentSource> {
        let socket = self.dir().join("agent.sock");
        let child = Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("ssh-agent is installed");
        *self.agent.lock().unwrap() = Some(child);
        let deadline = Instant::now() + Duration::from_secs(60);
        while !socket.exists() {
            assert!(Instant::now() < deadline, "ssh-agent did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        let status = Command::new("ssh-add")
            .arg("-q")
            .arg(self.key(name))
            .env("SSH_AUTH_SOCK", &socket)
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "ssh-add failed");
        Some(AgentSource::Socket(socket))
    }
}

impl Drop for Sshd {
    fn drop(&mut self) {
        if let Some(mut child) = self.process.take() {
            // Windows' sshd serves each connection in child processes that
            // outlive the listener and keep its log and files open: end
            // the whole tree this test started.
            #[cfg(windows)]
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &child.id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(mut child) = self.agent.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        for key in self.system_agent_keys.lock().unwrap().drain(..) {
            let _ = Command::new("ssh-add")
                .arg("-q")
                .arg("-d")
                .arg(&key)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// A backend that uses `settings` for every server.
pub fn backend(settings: SshSettings) -> SftpVfs {
    let vfs = SftpVfs::with_resolver(Arc::new(move |_| settings.clone())).unwrap();
    vfs.set_connect_timeout(Duration::from_secs(60));
    vfs
}

/// Answers the questions with a script and records them.
#[derive(Default)]
pub struct Scripted {
    answers: Mutex<VecDeque<Answer>>,
    pub asked: Mutex<Vec<Prompt>>,
}

impl Scripted {
    pub fn new(answers: Vec<Answer>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into()),
            asked: Mutex::new(Vec::new()),
        })
    }

    pub fn asked(&self) -> Vec<Prompt> {
        self.asked.lock().unwrap().clone()
    }
}

impl Prompter for Scripted {
    fn ask(&self, prompt: Prompt) -> Answer {
        self.asked.lock().unwrap().push(prompt);
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Answer::Cancel)
    }
}

pub fn secret(text: &str) -> Answer {
    Answer::Secret(Secret::new(text))
}

/// Connects `vfs` to the server of `uri` with `login`.
pub fn connect(
    vfs: &SftpVfs,
    uri: &str,
    login: Login,
    prompter: &Arc<Scripted>,
) -> Result<Connected, ConnectError> {
    vfs.connect(uri, login, prompter.clone(), &CancelToken::default())
}

/// A folder on the server for the VFS conformance suite.
pub struct ServerFolder {
    pub server: Arc<Sshd>,
    pub uri: SftpUri,
}

impl ServerFolder {
    pub fn location_of(&self, name: &str) -> Location {
        let mut uri = self.uri.clone();
        for part in name.split('/') {
            uri = uri.child(part.as_bytes()).expect("a plain name");
        }
        Location::Remote { uri: uri.to_uri() }
    }
}
