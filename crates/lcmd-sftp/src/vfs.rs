//! [`SftpVfs`]: the [`Vfs`] of `sftp://` locations.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsString;
use std::future::Future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lcmd_core::job_scope::Patience;
use lcmd_core::vfs::listing::{self, Part};
use lcmd_core::vfs::{FsInfo, FsKind, FsTraits, ReadOnlyFolders, ReadSeek};
use lcmd_core::{
    Attrs, CancelToken, Entry, EntryKind, Location, Properties, Vfs, VfsCaps, VfsError, WriteOpts,
};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpString, StatusCode};

use crate::connection::{self, Attempt, Conn, Memory};
use crate::error::{from_connect, from_sftp, is_connection_lost};
use crate::io::{OpenFile, SftpReader, SftpWriter};
use crate::login::{ConnectError, LoggedIn, Login, NoPrompter, Prompter};
use crate::settings::SshSettings;
use crate::uri::{ConnKey, SftpUri};

/// How long closing a file may take after its transfer was cancelled.
const CLOSE_GRACE: Duration = Duration::from_secs(2);

/// How often a blocked call looks at its cancellation token.
const CANCEL_POLL: Duration = Duration::from_millis(50);

const S_IFMT: u32 = 0o170_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFREG: u32 = 0o100_000;
const S_IFLNK: u32 = 0o120_000;

type Resolver = dyn Fn(&ConnKey) -> SshSettings + Send + Sync;

/// One server (user, host and port): its login settings, what the user gave
/// (in memory only) and the connection shared by panels and jobs.
#[derive(Default)]
struct Slot {
    login: Mutex<Login>,
    memory: Mutex<Memory>,
    /// An async lock: one connection attempt at a time per server.
    conn: tokio::sync::Mutex<Option<Arc<Conn>>>,
}

pub(crate) struct Inner {
    runtime: tokio::runtime::Runtime,
    slots: Mutex<HashMap<ConnKey, Arc<Slot>>>,
    connect_timeout: Mutex<Duration>,
    resolver: Arc<Resolver>,
}

impl Inner {
    /// Runs `future` on the runtime and waits for it on the calling thread;
    /// a cancelled `cancel` aborts it.
    pub(crate) fn run<T, F>(&self, cancel: Option<&CancelToken>, future: F) -> Result<T, VfsError>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        self.run_on("sftp", cancel, future)
    }

    /// [`Self::run`] for a call to `server`. A call of a cancelled job is not
    /// waited for when the server says nothing ([`Patience`]), with or without
    /// `cancel`; it goes on by itself.
    fn run_on<T, F>(
        &self,
        server: &str,
        cancel: Option<&CancelToken>,
        future: F,
    ) -> Result<T, VfsError>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(VfsError::Cancelled);
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let task = self.runtime.spawn(async move {
            let _ = sender.send(future.await);
        });
        // Also a call without a token ends when its job is cancelled and
        // the server says nothing.
        let mut patience = Patience::new(server.to_owned());
        loop {
            match receiver.recv_timeout(CANCEL_POLL) {
                Ok(value) => return Ok(value),
                Err(RecvTimeoutError::Timeout) => {
                    if cancel.is_some_and(CancelToken::is_cancelled) {
                        task.abort();
                        return Err(VfsError::Cancelled);
                    }
                    if patience.over() {
                        return Err(VfsError::Cancelled);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(VfsError::Io {
                        location: String::new(),
                        source: io::Error::other(lcmd_core::i18n::gettext(
                            "the SFTP request ended unexpectedly",
                        )),
                    });
                }
            }
        }
    }

    /// Waits for `close` of a file on `conn`. A transfer that was cancelled
    /// does not wait for a server that no longer answers: after
    /// [`CLOSE_GRACE`] the connection is given up for new calls (removing the
    /// partial file would otherwise queue behind the unanswered requests);
    /// what else uses it goes on with it.
    pub(crate) fn wait_for_close(
        &self,
        close: impl Future<Output = ()> + Send + 'static,
        cancel: &CancelToken,
        key: &ConnKey,
        conn: &Arc<Conn>,
    ) {
        let (sender, receiver) = mpsc::sync_channel(1);
        self.runtime.spawn(async move {
            close.await;
            let _ = sender.send(());
        });
        let mut grace = CLOSE_GRACE;
        while matches!(
            receiver.recv_timeout(CANCEL_POLL),
            Err(RecvTimeoutError::Timeout)
        ) {
            if cancel.is_cancelled() {
                grace = grace.saturating_sub(CANCEL_POLL);
                if grace.is_zero() {
                    self.runtime.block_on(self.drop_conn(key, conn));
                    return;
                }
            }
        }
    }

    /// Runs `future` in the background.
    pub(crate) fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) {
        self.runtime.spawn(future);
    }

    fn slot(&self, key: &ConnKey) -> Arc<Slot> {
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.clone())
            .or_default()
            .clone()
    }

    fn timeout(&self) -> Duration {
        *self
            .connect_timeout
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The connection of `key`: the open one, else a new one made without
    /// asking anything (the saved login, the agent, keys without a
    /// passphrase, what the user gave earlier).
    async fn conn(self: &Arc<Self>, key: &ConnKey) -> Result<Arc<Conn>, ConnectError> {
        let slot = self.slot(key);
        let mut current = slot.conn.lock().await;
        if let Some(conn) = current.as_ref()
            && !conn.is_closed()
        {
            return Ok(conn.clone());
        }
        let login = slot
            .login
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let resolver = self.resolver.clone();
        let lookup = key.clone();
        let settings = tokio::task::spawn_blocking(move || resolver(&lookup))
            .await
            .map_err(|error| ConnectError::Protocol(error.to_string()))?;
        let (conn, _) = connection::connect(Attempt {
            key,
            login: &login,
            settings: &settings,
            prompter: Arc::new(NoPrompter),
            memory: &slot.memory,
            timeout: self.timeout(),
        })
        .await?;
        let conn = Arc::new(conn);
        *current = Some(conn.clone());
        Ok(conn)
    }

    /// Forgets `conn` (it was lost) so the next call connects again.
    async fn drop_conn(&self, key: &ConnKey, conn: &Arc<Conn>) {
        let slot = self.slot(key);
        let mut current = slot.conn.lock().await;
        if current.as_ref().is_some_and(|open| Arc::ptr_eq(open, conn)) {
            *current = None;
        }
    }

    /// Opens `uri` for reading again, on a new connection when the old one
    /// was lost.
    pub(crate) fn reopen(
        self: &Arc<Self>,
        uri: &SftpUri,
        cancel: &CancelToken,
    ) -> Result<OpenFile, VfsError> {
        let inner = self.clone();
        let key = uri.key.clone();
        let path = uri.path.clone();
        let location = uri.to_uri();
        let token = cancel.clone();
        self.run(Some(cancel), async move {
            if let Ok(old) = inner.conn(&key).await
                && old.is_closed()
            {
                inner.drop_conn(&key, &old).await;
            }
            let conn = inner
                .conn(&key)
                .await
                .map_err(|error| from_connect(&location, &error))?;
            let handle = conn
                .sftp
                .open(
                    SftpString::from(path),
                    OpenFlags::READ,
                    FileAttributes::empty(),
                )
                .await
                .map_err(|error| from_sftp(&location, error))?
                .handle;
            Ok(OpenFile {
                inner: inner.clone(),
                conn,
                handle,
                cancel: token,
                key,
            })
        })?
    }

    /// Runs `operation` on the connection of `uri`; when the connection was
    /// lost, once more on a new one.
    fn with_conn<T, F, Fut>(
        self: &Arc<Self>,
        uri: &SftpUri,
        cancel: Option<&CancelToken>,
        operation: F,
    ) -> Result<T, VfsError>
    where
        T: Send + 'static,
        F: Fn(Arc<Conn>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, VfsError>> + Send,
    {
        let inner = self.clone();
        let key = uri.key.clone();
        let location = uri.to_uri();
        let server = location
            .strip_suffix(&*String::from_utf8_lossy(&uri.path))
            .unwrap_or(&location)
            .to_owned();
        self.run_on(&server, cancel, async move {
            let conn = inner
                .conn(&key)
                .await
                .map_err(|error| from_connect(&location, &error))?;
            match operation(conn.clone()).await {
                Err(error) if conn.is_closed() || lost(&error) => {
                    inner.drop_conn(&key, &conn).await;
                    let conn = inner
                        .conn(&key)
                        .await
                        .map_err(|retry| from_connect(&location, &retry))
                        .map_err(|_| error)?;
                    operation(conn).await
                }
                result => result,
            }
        })?
    }
}

/// Whether a mapped error came from a lost connection.
fn lost(error: &VfsError) -> bool {
    matches!(error, VfsError::Io { source, .. }
        if source.kind() == io::ErrorKind::ConnectionAborted)
}

/// The built-in SFTP client (see the crate documentation).
///
/// One instance serves every server: connections are made per user, host and
/// port and shared by all panels and jobs. Clones share everything.
#[derive(Clone)]
pub struct SftpVfs {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for SftpVfs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let servers: Vec<ConnKey> = self
            .inner
            .slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        formatter
            .debug_struct("SftpVfs")
            .field("servers", &servers)
            .finish_non_exhaustive()
    }
}

/// How [`SftpVfs::connect`] went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connected {
    pub logged_in: LoggedIn,
}

fn os_name(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt as _;
        OsString::from_vec(bytes.to_vec())
    }
    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn time(seconds: Option<u32>) -> Option<SystemTime> {
    seconds.map(|seconds| UNIX_EPOCH + Duration::from_secs(u64::from(seconds)))
}

fn kind_of(attrs: &FileAttributes) -> EntryKind {
    match attrs.permissions.map(|mode| mode & S_IFMT) {
        Some(S_IFDIR) => EntryKind::Dir,
        Some(S_IFREG | 0) | None => EntryKind::File,
        Some(S_IFLNK) => EntryKind::Symlink {
            target: OsString::new(),
            broken: true,
            to_dir: false,
        },
        Some(_) => EntryKind::Special,
    }
}

fn entry_of(uri: &SftpUri, attrs: &FileAttributes) -> Entry {
    let name = uri.name();
    let kind = kind_of(attrs);
    Entry {
        name: os_name(name),
        location: Location::Remote { uri: uri.to_uri() },
        size: (kind == EntryKind::File).then_some(attrs.size).flatten(),
        kind,
        modified: time(attrs.mtime),
        created: None,
        attrs: Attrs {
            unix_mode: attrs.permissions.map(|mode| mode & 0o7777),
            uid: attrs.uid,
            gid: attrs.gid,
            hidden: name.starts_with(b"."),
            ..Attrs::default()
        },
        content_type: None,
        extra: Properties::default(),
    }
}

/// Completes a symbolic link's entry: its target, and whether it ends at a
/// folder (`stat` follows it). A link that cannot be followed is broken; the
/// error says that the connection is gone, so that the entry may be wrong.
async fn resolve_link(conn: &Conn, uri: &SftpUri, entry: &mut Entry) -> Result<(), SftpError> {
    let path = SftpString::from(uri.path.clone());
    let target = conn
        .sftp
        .readlink(path.clone())
        .await
        .ok()
        .and_then(|name| name.files.into_iter().next())
        .map(|file| os_name(file.filename.as_bytes()))
        .unwrap_or_default();
    let (followed, lost) = match conn.sftp.stat(path).await {
        Ok(attrs) => (Some(attrs.attrs), None),
        Err(error) => {
            let answered = matches!(error, SftpError::Status(_) | SftpError::Timeout)
                && !is_connection_lost(&error)
                && !conn.is_closed();
            (None, (!answered).then_some(error))
        }
    };
    entry.kind = EntryKind::Symlink {
        target,
        broken: followed.is_none(),
        to_dir: followed.as_ref().is_some_and(|attrs| {
            attrs
                .permissions
                .is_some_and(|mode| mode & S_IFMT == S_IFDIR)
        }),
    };
    if let Some(attrs) = followed
        && attrs
            .permissions
            .is_none_or(|mode| mode & S_IFMT == S_IFREG)
    {
        entry.size = attrs.size;
    }
    lost.map_or(Ok(()), Err)
}

async fn stat_entry(conn: &Conn, uri: &SftpUri) -> Result<Entry, VfsError> {
    let location = uri.to_uri();
    let attrs = conn
        .sftp
        .lstat(SftpString::from(uri.path.clone()))
        .await
        .map_err(|error| from_sftp(&location, error))?
        .attrs;
    let mut entry = entry_of(uri, &attrs);
    if matches!(entry.kind, EntryKind::Symlink { .. }) {
        // Shown as broken when the connection is lost.
        let _ = resolve_link(conn, uri, &mut entry).await;
    }
    Ok(entry)
}

/// Whether an SFTP error is the server's "it exists" (SFTP 3 has no code for
/// it: OpenSSH says `Failure`).
async fn exists(conn: &Conn, uri: &SftpUri) -> bool {
    conn.sftp
        .lstat(SftpString::from(uri.path.clone()))
        .await
        .is_ok()
}

/// Removes `uri` and everything in it, depth first, checking `cancel` for
/// every entry and counting the removed ones.
async fn remove_tree(conn: Arc<Conn>, root: SftpUri, cancel: CancelToken) -> Result<(), VfsError> {
    let location = root.to_uri();
    let attrs = conn
        .sftp
        .lstat(SftpString::from(root.path.clone()))
        .await
        .map_err(|error| from_sftp(&location, error))?
        .attrs;
    if kind_of(&attrs) != EntryKind::Dir {
        conn.sftp
            .remove(SftpString::from(root.path.clone()))
            .await
            .map_err(|error| from_sftp(&location, error))?;
        cancel.add_progress(1);
        return Ok(());
    }
    // (folder, listed?) pairs; a folder is removed after its contents.
    let mut stack: Vec<(SftpUri, bool)> = vec![(root, false)];
    // The first entry that could not be removed; the rest is removed.
    let mut first = None;
    while let Some((folder, listed)) = stack.pop() {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let folder_location = folder.to_uri();
        if listed {
            let removed = conn
                .sftp
                .rmdir(SftpString::from(folder.path.clone()))
                .await
                .map(|_| ())
                .map_err(|error| from_sftp(&folder_location, error));
            if removed_entry(removed, &mut first)? {
                cancel.add_progress(1);
            }
            continue;
        }
        let children = match list(&conn, &folder, &cancel).await {
            Ok(children) => children,
            Err(error) => {
                removed_entry(Err(error), &mut first)?;
                continue;
            }
        };
        stack.push((folder.clone(), true));
        for (child, attrs) in children {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            if kind_of(&attrs) == EntryKind::Dir {
                stack.push((child, false));
            } else {
                let removed = conn
                    .sftp
                    .remove(SftpString::from(child.path.clone()))
                    .await
                    .map(|_| ())
                    .map_err(|error| from_sftp(&child.to_uri(), error));
                if removed_entry(removed, &mut first)? {
                    cancel.add_progress(1);
                }
            }
        }
    }
    first.map_or(Ok(()), Err)
}

/// Whether the entry was removed. A failure of the entry itself is kept (the
/// first one) and the walk goes on; a lost connection or a cancel ends it.
fn removed_entry(
    result: Result<(), VfsError>,
    first: &mut Option<VfsError>,
) -> Result<bool, VfsError> {
    use std::io::ErrorKind;

    let Err(error) = result else {
        return Ok(true);
    };
    let ends_the_walk = match &error {
        VfsError::Cancelled => true,
        VfsError::Io { source, .. } => matches!(
            source.kind(),
            ErrorKind::ConnectionAborted | ErrorKind::TimedOut | ErrorKind::NotConnected
        ),
        _ => false,
    };
    if ends_the_walk {
        return Err(error);
    }
    first.get_or_insert(error);
    Ok(false)
}

/// Every entry of the folder `uri` with its attributes (`.` and `..` left
/// out).
async fn list(
    conn: &Conn,
    uri: &SftpUri,
    cancel: &CancelToken,
) -> Result<Vec<(SftpUri, FileAttributes)>, VfsError> {
    let mut entries = Vec::new();
    read_folder(conn, uri, cancel, |batch| entries.extend(batch)).await?;
    Ok(entries)
}

async fn read_folder(
    conn: &Conn,
    uri: &SftpUri,
    cancel: &CancelToken,
    mut sink: impl FnMut(Vec<(SftpUri, FileAttributes)>),
) -> Result<(), VfsError> {
    let location = uri.to_uri();
    let handle = conn
        .sftp
        .opendir(SftpString::from(uri.path.clone()))
        .await
        .map_err(|error| from_sftp(&location, error))?
        .handle;
    let result = async {
        loop {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            match conn.sftp.readdir(handle.clone()).await {
                Ok(name) => {
                    let batch: Vec<(SftpUri, FileAttributes)> = name
                        .files
                        .into_iter()
                        .filter_map(|file| {
                            let child = uri.child(file.filename.as_bytes())?;
                            Some((child, file.attrs))
                        })
                        .collect();
                    sink(batch);
                }
                Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => {
                    return Ok(());
                }
                Err(error) => return Err(from_sftp(&location, error)),
            }
        }
    }
    .await;
    let _ = conn.sftp.close(handle).await;
    result
}

/// Sends the entries of the folder `uri` as the server names them, looking at
/// its links on the way; several requests go over one connection at once.
async fn send_folder(
    conn: &Conn,
    uri: &SftpUri,
    cancel: &CancelToken,
    parts: &mpsc::Sender<Part>,
) -> Result<(), VfsError> {
    let (found, mut answers) = tokio::sync::mpsc::unbounded_channel();
    let read = read_folder(conn, uri, cancel, move |answer| {
        let _ = found.send(answer);
    });
    let resolve = async {
        while let Some(answer) = answers.recv().await {
            let mut entries = Vec::with_capacity(answer.len());
            for (child, attrs) in answer {
                if cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                let mut entry = entry_of(&child, &attrs);
                if matches!(entry.kind, EntryKind::Symlink { .. }) {
                    resolve_link(conn, &child, &mut entry)
                        .await
                        .map_err(|error| from_sftp(&uri.to_uri(), error))?;
                }
                entries.push(entry);
            }
            // Nobody listens when the caller has given up.
            let _ = parts.send(Part::Entries(entries));
        }
        Ok(())
    };
    let (read, resolved) = tokio::join!(read, resolve);
    read.and(resolved)
}

impl SftpVfs {
    /// The backend with the user's SSH setup (`ssh -G`, `~/.ssh`, the
    /// agent).
    ///
    /// # Errors
    /// The runtime could not be started.
    pub fn new() -> io::Result<Self> {
        Self::with_resolver(Arc::new(SshSettings::system))
    }

    /// The backend with the SSH setup `resolver` gives per server (tests use
    /// throwaway files and agents).
    ///
    /// # Errors
    /// The runtime could not be started.
    pub fn with_resolver(
        resolver: Arc<dyn Fn(&ConnKey) -> SshSettings + Send + Sync>,
    ) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("lcmd-sftp")
            .enable_all()
            .build()?;
        Ok(Self {
            inner: Arc::new(Inner {
                runtime,
                slots: Mutex::new(HashMap::new()),
                connect_timeout: Mutex::new(Duration::from_secs(30)),
                resolver,
            }),
        })
    }

    /// The URI schemes this backend serves.
    #[must_use]
    pub fn schemes() -> &'static [&'static str] {
        &["sftp"]
    }

    /// How long reaching a server and the key exchange may take.
    pub fn set_connect_timeout(&self, timeout: Duration) {
        *self
            .inner
            .connect_timeout
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = timeout.max(Duration::from_secs(1));
    }

    /// Connects to the server of `uri` with `login`, asking `prompter`
    /// whatever needs the user (an unknown host key, a passphrase, a
    /// password), and keeps the connection for every later operation on
    /// that server. An open connection is replaced. Blocks: call from a
    /// worker thread.
    ///
    /// # Errors
    /// Why the connection could not be made.
    pub fn connect(
        &self,
        uri: &str,
        login: Login,
        prompter: Arc<dyn Prompter>,
        cancel: &CancelToken,
    ) -> Result<Connected, ConnectError> {
        let Some(parsed) = SftpUri::parse(uri) else {
            return Err(ConnectError::Protocol(lcmd_core::i18n::gettext(
                "not an SFTP address",
            )));
        };
        let inner = self.inner.clone();
        let key = parsed.key;
        let result = self.inner.run(Some(cancel), async move {
            let slot = inner.slot(&key);
            *slot.login.lock().unwrap_or_else(PoisonError::into_inner) = login.clone();
            let mut current = slot.conn.lock().await;
            if let Some(old) = current.take() {
                old.close().await;
            }
            let resolver = inner.resolver.clone();
            let lookup = key.clone();
            let settings = tokio::task::spawn_blocking(move || resolver(&lookup))
                .await
                .map_err(|error| ConnectError::Protocol(error.to_string()))?;
            let (conn, logged_in) = connection::connect(Attempt {
                key: &key,
                login: &login,
                settings: &settings,
                prompter,
                memory: &slot.memory,
                timeout: inner.timeout(),
            })
            .await?;
            *current = Some(Arc::new(conn));
            Ok(Connected { logged_in })
        });
        match result {
            Ok(result) => result,
            Err(VfsError::Cancelled) => Err(ConnectError::Cancelled),
            Err(error) => Err(ConnectError::Protocol(error.to_string())),
        }
    }

    /// Whether a connection to the server of `uri` is open.
    #[must_use]
    pub fn is_connected(&self, uri: &str) -> bool {
        let Some(parsed) = SftpUri::parse(uri) else {
            return false;
        };
        let slot = self.inner.slot(&parsed.key);
        slot.conn
            .try_lock()
            .is_ok_and(|conn| conn.as_ref().is_some_and(|conn| !conn.is_closed()))
    }

    /// Closes the connection to the server of `uri` and forgets the
    /// passphrases and passwords given for it.
    pub fn disconnect(&self, uri: &str) {
        let Some(parsed) = SftpUri::parse(uri) else {
            return;
        };
        let slot = self.inner.slot(&parsed.key);
        *slot.memory.lock().unwrap_or_else(PoisonError::into_inner) = Memory::default();
        let _ = self.inner.run(None, async move {
            if let Some(conn) = slot.conn.lock().await.take() {
                conn.close().await;
            }
        });
    }

    /// Forgets the key file `key` where it was unlocked with a typed
    /// passphrase, so that the next connection asks again. Open connections
    /// stay open.
    pub fn forget_key(&self, key: &Path) {
        let slots: Vec<Arc<Slot>> = self
            .inner
            .slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        for slot in slots {
            slot.memory
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .keys
                .retain(|(path, _)| path != key);
        }
    }

    /// Closes every connection and forgets what the user gave (the client
    /// is no longer used).
    pub fn disconnect_all(&self) {
        let slots: Vec<Arc<Slot>> = self
            .inner
            .slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .map(|(_, slot)| slot)
            .collect();
        let _ = self.inner.run(None, async move {
            for slot in slots {
                if let Some(conn) = slot.conn.lock().await.take() {
                    conn.close().await;
                }
            }
        });
    }

    /// Drops the connection to the server of `uri` without logging out, as
    /// a network failure would (tests of reconnection).
    #[doc(hidden)]
    pub fn break_connection(&self, uri: &str) {
        let Some(parsed) = SftpUri::parse(uri) else {
            return;
        };
        let slot = self.inner.slot(&parsed.key);
        let _ = self.inner.run(None, async move {
            if let Some(conn) = slot.conn.lock().await.as_ref() {
                conn.close().await;
            }
        });
    }

    /// Adds the key file `key`, decrypted with `passphrase`, to the SSH
    /// agent (as `ssh-add` would): for `lifetime` seconds (`None`: as long
    /// as the agent keeps keys), asking before each use when `confirm`.
    ///
    /// # Errors
    /// The key cannot be decrypted or the agent refused it (a sentence).
    pub fn add_key_to_agent(
        &self,
        key: &Path,
        passphrase: &lcmd_core::network::Secret,
        lifetime: Option<u32>,
        confirm: bool,
    ) -> Result<(), String> {
        let private = connection::decrypt_key(key, passphrase)?;
        let source = crate::settings::AgentSource::system();
        self.inner
            .run(None, async move {
                crate::agent::add(&source, &private, lifetime, confirm).await
            })
            .map_err(|error| error.to_string())?
    }

    /// Whether an SSH agent answers (blocks briefly).
    #[must_use]
    pub fn agent_running(&self) -> bool {
        let source = crate::settings::AgentSource::system();
        self.inner
            .run(None, async move { crate::agent::running(&source).await })
            .unwrap_or(false)
    }

    fn parse(location: &Location) -> Result<SftpUri, VfsError> {
        match location {
            Location::Remote { uri } => {
                SftpUri::parse(uri).ok_or_else(|| VfsError::NotFound(uri.clone()))
            }
            _ => Err(VfsError::Unsupported),
        }
    }

    fn caps() -> VfsCaps {
        VfsCaps::READ
            | VfsCaps::WRITE
            | VfsCaps::RENAME
            | VfsCaps::MOVE
            | VfsCaps::CREATE_DIR
            | VfsCaps::REMOVE
            | VfsCaps::PERMISSIONS
            | VfsCaps::SET_TIMES
            | VfsCaps::CHANGE_ATTRIBUTES
            | VfsCaps::SEEK
    }

    fn open_file(
        &self,
        uri: &SftpUri,
        flags: OpenFlags,
        cancel: Option<&CancelToken>,
    ) -> Result<OpenFile, VfsError> {
        let path = uri.path.clone();
        let location = uri.to_uri();
        let inner = self.inner.clone();
        let token = cancel.cloned().unwrap_or_default();
        let key = uri.key.clone();
        self.inner.with_conn(uri, cancel, move |conn| {
            let path = path.clone();
            let location = location.clone();
            let inner = inner.clone();
            let token = token.clone();
            let key = key.clone();
            async move {
                let handle = conn
                    .sftp
                    .open(SftpString::from(path), flags, FileAttributes::empty())
                    .await
                    .map_err(|error| from_sftp(&location, error))?
                    .handle;
                Ok(OpenFile {
                    inner,
                    conn,
                    handle,
                    cancel: token,
                    key,
                })
            }
        })
    }

    /// Opens the new file `uri` for writing, readable for nobody whom the
    /// permission bits `mode` close it to from the first moment. A server that
    /// does not take permissions with a new file gets them right after, and one
    /// that takes none at all stores the file all the same.
    fn open_private(
        &self,
        uri: &SftpUri,
        mode: u32,
        cancel: &CancelToken,
    ) -> Result<OpenFile, VfsError> {
        let path = uri.path.clone();
        let location = uri.to_uri();
        let inner = self.inner.clone();
        let token = cancel.clone();
        let key = uri.key.clone();
        self.inner.with_conn(uri, Some(cancel), move |conn| {
            let path = SftpString::from(path.clone());
            let location = location.clone();
            let inner = inner.clone();
            let token = token.clone();
            let key = key.clone();
            async move {
                let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE;
                let attrs = FileAttributes {
                    permissions: Some(mode),
                    ..FileAttributes::empty()
                };
                let opened = match conn.sftp.open(path.clone(), flags, attrs.clone()).await {
                    Err(SftpError::Status(status))
                        if status.status_code != StatusCode::NoSuchFile =>
                    {
                        // It may be the attributes that it refuses.
                        conn.sftp.open(path, flags, FileAttributes::empty()).await
                    }
                    opened => opened,
                };
                let handle = opened.map_err(|error| from_sftp(&location, error))?.handle;
                // Closed when it is dropped.
                let file = OpenFile {
                    inner,
                    conn,
                    handle,
                    cancel: token,
                    key,
                };
                let sftp = &file.conn.sftp;
                let is_open = match sftp.fstat(file.handle.clone()).await {
                    Ok(created) => created
                        .attrs
                        .permissions
                        .is_some_and(|bits| bits & 0o777 & !mode != 0),
                    Err(error) if is_connection_lost(&error) => {
                        return Err(from_sftp(&location, error));
                    }
                    Err(_) => true,
                };
                if is_open {
                    // One that cannot is told of when the copy sets the final
                    // permissions.
                    let _ = sftp.fsetstat(file.handle.clone(), attrs).await;
                }
                Ok(file)
            }
        })
    }

    /// Creates the folder `location`, with the permission bits `mode` at most
    /// when given (the server's umask may take some away).
    fn make_dir(&self, location: &Location, mode: Option<u32>) -> Result<(), VfsError> {
        let uri = Self::parse(location)?;
        let target = uri.clone();
        // A job that is cancelled stops waiting for a server that does not
        // answer; the folder may have been made all the same.
        let job = lcmd_core::job_scope::current();
        let cancel = job.as_ref().map(|job| job.cancel());
        let result = self.inner.with_conn(&uri, cancel, move |conn| {
            let target = target.clone();
            async move {
                let location = target.to_uri();
                let path = SftpString::from(target.path.clone());
                let attrs = FileAttributes {
                    permissions: mode,
                    ..FileAttributes::empty()
                };
                if let Err(error) = conn.sftp.mkdir(path.clone(), attrs.clone()).await {
                    return if !is_connection_lost(&error) && exists(&conn, &target).await {
                        Err(VfsError::already_exists(&location))
                    } else {
                        Err(from_sftp(&location, error))
                    };
                }
                // Not every server looks at the attributes of a new folder.
                if let Some(mode) = mode
                    && let Ok(made) = conn.sftp.lstat(path.clone()).await
                    && kind_of(&made.attrs) == EntryKind::Dir
                    && made
                        .attrs
                        .permissions
                        .is_some_and(|made| made & 0o777 & !mode != 0)
                {
                    // One that cannot is told of when the copy sets the
                    // final permissions.
                    let _ = conn.sftp.setstat(path, attrs).await;
                }
                Ok(())
            }
        });
        if matches!(result, Err(VfsError::Cancelled))
            && let Some(job) = &job
        {
            job.leave_unfinished(location, None);
        }
        result
    }

    fn setstat(&self, uri: &SftpUri, attrs: FileAttributes) -> Result<(), VfsError> {
        let path = uri.path.clone();
        let location = uri.to_uri();
        self.inner.with_conn(uri, None, move |conn| {
            let path = path.clone();
            let location = location.clone();
            let attrs = attrs.clone();
            async move {
                conn.sftp
                    .setstat(SftpString::from(path), attrs)
                    .await
                    .map(|_| ())
                    .map_err(|error| from_sftp(&location, error))
            }
        })
    }
}

impl Vfs for SftpVfs {
    fn capabilities(&self) -> VfsCaps {
        Self::caps()
    }

    fn info(&self, _location: &Location) -> FsInfo {
        FsInfo {
            kind: FsKind::from_static("sftp"),
            label: Cow::Borrowed(lcmd_core::n_!("SFTP")),
            caps: Self::caps(),
            traits: FsTraits {
                mtime_resolution: Duration::from_secs(1),
                ..FsTraits::posix()
            },
            properties: lcmd_core::property::no_descriptors(),
            read_only: None,
        }
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        let uri = Self::parse(location)?;
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let (sender, parts) = mpsc::channel();
        let inner = self.inner.clone();
        let worker_cancel = cancel.clone();
        let task = self.inner.runtime.spawn(async move {
            let location = uri.to_uri();
            let result = async {
                let conn = inner
                    .conn(&uri.key)
                    .await
                    .map_err(|error| from_connect(&location, &error))?;
                let conn = if conn.is_closed() {
                    inner.drop_conn(&uri.key, &conn).await;
                    inner
                        .conn(&uri.key)
                        .await
                        .map_err(|error| from_connect(&location, &error))?
                } else {
                    conn
                };
                send_folder(&conn, &uri, &worker_cancel, &sender).await
            }
            .await;
            let _ = sender.send(Part::Done(result));
        });
        let result = listing::receive(&parts, cancel, sink, || false);
        if !task.is_finished() {
            // The worker closes the folder when it sees the token; what hangs,
            // a login or a silent server, is ended after a while.
            self.inner.runtime.spawn(async move {
                tokio::time::sleep(CLOSE_GRACE).await;
                task.abort();
            });
        }
        result.unwrap_or_else(|| {
            Err(VfsError::Io {
                location: location.to_string(),
                source: io::Error::other(lcmd_core::i18n::gettext(
                    "the SFTP request ended unexpectedly",
                )),
            })
        })
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.stat_with_cancel(location, &CancelToken::default())
    }

    fn stat_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Entry, VfsError> {
        let uri = Self::parse(location)?;
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let target = uri.clone();
        self.inner.with_conn(&uri, Some(cancel), move |conn| {
            let target = target.clone();
            async move { stat_entry(&conn, &target).await }
        })
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.open_read_with_cancel(location, &CancelToken::default())
    }

    fn open_read_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        let uri = Self::parse(location)?;
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let entry = self.stat_with_cancel(location, cancel)?;
        if entry.is_dir() {
            return Err(VfsError::Io {
                location: uri.to_uri(),
                source: io::Error::new(
                    io::ErrorKind::IsADirectory,
                    lcmd_core::i18n::gettext("is a folder"),
                ),
            });
        }
        let file = self.open_file(&uri, OpenFlags::READ, Some(cancel))?;
        Ok(Box::new(SftpReader::new(
            file,
            uri,
            entry.size.unwrap_or(0),
            cancel.clone(),
        )))
    }

    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        self.open_write_with_cancel(location, opts, &CancelToken::default())
    }

    fn open_write_with_cancel(
        &self,
        location: &Location,
        _opts: WriteOpts,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let uri = Self::parse(location)?;
        let file = self.open_file(
            &uri,
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE,
            Some(cancel),
        )?;
        Ok(Box::new(SftpWriter::new(file, &uri, 0)))
    }

    fn open_new_with_mode(
        &self,
        location: &Location,
        mode: Option<u32>,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let Some(mode) = mode.filter(|mode| lcmd_core::vfs::closes_to_others(*mode)) else {
            return self.open_write_with_cancel(location, WriteOpts, cancel);
        };
        let uri = Self::parse(location)?;
        let file = self.open_private(&uri, lcmd_core::vfs::mode_while_written(mode), cancel)?;
        Ok(Box::new(SftpWriter::new(file, &uri, 0)))
    }

    fn supports_append(&self, location: &Location) -> bool {
        Self::parse(location).is_ok()
    }

    fn open_append(
        &self,
        location: &Location,
        offset: u64,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        self.open_append_with_cancel(location, offset, &CancelToken::default())
    }

    fn open_append_with_cancel(
        &self,
        location: &Location,
        offset: u64,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let uri = Self::parse(location)?;
        let file = self.open_file(&uri, OpenFlags::WRITE, Some(cancel))?;
        let sftp = file.conn.sftp.clone();
        let handle = file.handle.clone();
        let location_text = uri.to_uri();
        let path = uri.path.clone();
        self.inner.run(Some(cancel), async move {
            // Cut what lies past `offset` (a partial copy being resumed);
            // nothing to do when the file ends there. A server that does
            // not change the size through the handle is asked by path.
            let size = sftp
                .fstat(handle.clone())
                .await
                .ok()
                .and_then(|attrs| attrs.attrs.size);
            if size == Some(offset) {
                return Ok(());
            }
            let attrs = FileAttributes {
                size: Some(offset),
                ..FileAttributes::empty()
            };
            match sftp.fsetstat(handle, attrs.clone()).await {
                Ok(_) => Ok(()),
                Err(_) => sftp
                    .setstat(SftpString::from(path), attrs)
                    .await
                    .map(|_| ())
                    .map_err(|error| from_sftp(&location_text, error)),
            }
        })??;
        Ok(Box::new(SftpWriter::new(file, &uri, offset)))
    }

    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.make_dir(location, None)
    }

    fn create_new_dir(&self, location: &Location, mode: Option<u32>) -> Result<(), VfsError> {
        self.make_dir(location, mode.map(|mode| mode & 0o7777))
    }

    fn create_file(&self, location: &Location) -> Result<(), VfsError> {
        let uri = Self::parse(location)?;
        let target = uri.clone();
        self.inner.with_conn(&uri, None, move |conn| {
            let target = target.clone();
            async move {
                let location = target.to_uri();
                match conn
                    .sftp
                    .open(
                        SftpString::from(target.path.clone()),
                        OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                        FileAttributes::empty(),
                    )
                    .await
                {
                    Ok(handle) => {
                        let _ = conn.sftp.close(handle.handle).await;
                        Ok(())
                    }
                    Err(error) => {
                        if !is_connection_lost(&error) && exists(&conn, &target).await {
                            Err(VfsError::already_exists(&location))
                        } else {
                            Err(from_sftp(&location, error))
                        }
                    }
                }
            }
        })
    }

    fn set_modified(&self, location: &Location, modified: SystemTime) -> Result<(), VfsError> {
        let uri = Self::parse(location)?;
        let seconds = modified
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|duration| u32::try_from(duration.as_secs()).ok())
            .ok_or(VfsError::Unsupported)?;
        let target = uri.clone();
        self.inner.with_conn(&uri, None, move |conn| {
            let target = target.clone();
            async move {
                let location = target.to_uri();
                let path = SftpString::from(target.path.clone());
                // SFTP sets both times: the access time stays.
                let accessed = conn
                    .sftp
                    .lstat(path.clone())
                    .await
                    .map_err(|error| from_sftp(&location, error))?
                    .attrs
                    .atime
                    .unwrap_or(seconds);
                let attrs = FileAttributes {
                    atime: Some(accessed),
                    mtime: Some(seconds),
                    ..FileAttributes::empty()
                };
                conn.sftp
                    .setstat(path, attrs)
                    .await
                    .map(|_| ())
                    .map_err(|error| from_sftp(&location, error))
            }
        })
    }

    fn set_permissions(&self, location: &Location, mode: u32) -> Result<(), VfsError> {
        let uri = Self::parse(location)?;
        self.setstat(
            &uri,
            FileAttributes {
                permissions: Some(mode & 0o7777),
                ..FileAttributes::empty()
            },
        )
    }

    fn set_entry_attributes(
        &self,
        location: &Location,
        mode: Option<u32>,
        modified: Option<SystemTime>,
    ) -> Result<(), VfsError> {
        let uri = Self::parse(location)?;
        let seconds = modified
            .map(|time| {
                time.duration_since(UNIX_EPOCH)
                    .ok()
                    .and_then(|duration| u32::try_from(duration.as_secs()).ok())
                    .ok_or(VfsError::Unsupported)
            })
            .transpose()?;
        let target = uri.clone();
        self.inner.with_conn(&uri, None, move |conn| {
            let target = target.clone();
            async move { crate::lsetstat::set(&conn, &target, mode, seconds).await }
        })
    }

    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        let uri = Self::parse(location)?;
        if recursive {
            return self.remove_tree(location, ReadOnlyFolders::Ask, &CancelToken::default());
        }
        let target = uri.clone();
        let removed = self.inner.with_conn(&uri, None, move |conn| {
            let target = target.clone();
            async move {
                let location = target.to_uri();
                let path = SftpString::from(target.path.clone());
                let attrs = conn
                    .sftp
                    .lstat(path.clone())
                    .await
                    .map_err(|error| from_sftp(&location, error))?
                    .attrs;
                let removed = if kind_of(&attrs) == EntryKind::Dir {
                    conn.sftp.rmdir(path).await
                } else {
                    conn.sftp.remove(path).await
                };
                removed
                    .map(|_| ())
                    .map_err(|error| from_sftp(&location, error))
            }
        });
        noting_unfinished(removed, location, None)
    }

    fn remove_tree(
        &self,
        location: &Location,
        _read_only: ReadOnlyFolders,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        let uri = Self::parse(location)?;
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let target = uri.clone();
        let worker_cancel = cancel.clone();
        self.inner.with_conn(&uri, Some(cancel), move |conn| {
            remove_tree(conn, target.clone(), worker_cancel.clone())
        })
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let source = Self::parse(from)?;
        let target = Self::parse(to)?;
        if source.key != target.key {
            return Err(VfsError::Unsupported);
        }
        let (old, new) = (source.path.clone(), target.path.clone());
        let location = source.to_uri();
        let renamed = self.inner.with_conn(&source, None, move |conn| {
            let (old, new) = (SftpString::from(old.clone()), SftpString::from(new.clone()));
            let location = location.clone();
            async move {
                let renamed = if conn.posix_rename {
                    conn.sftp.posix_rename(old, new).await
                } else {
                    conn.sftp.rename(old, new).await
                };
                renamed
                    .map(|_| ())
                    .map_err(|error| from_sftp(&location, error))
            }
        });
        noting_unfinished(renamed, from, Some(to))
    }
}

/// Notes a change the job stopped waiting for: it may or may not happen.
fn noting_unfinished(
    result: Result<(), VfsError>,
    location: &Location,
    to: Option<&Location>,
) -> Result<(), VfsError> {
    if matches!(result, Err(VfsError::Cancelled))
        && let Some(job) = lcmd_core::job_scope::current()
    {
        job.leave_unfinished(location, to);
    }
    result
}

/// The default `known_hosts` file of the user, for messages.
#[must_use]
pub fn user_known_hosts() -> Option<PathBuf> {
    lcmd_core::network::ssh::ssh_home().map(|home| home.join(".ssh").join("known_hosts"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_give_entry_kinds() {
        let with = |mode: Option<u32>| FileAttributes {
            permissions: mode,
            ..FileAttributes::empty()
        };
        assert_eq!(kind_of(&with(Some(0o040_755))), EntryKind::Dir);
        assert_eq!(kind_of(&with(Some(0o100_644))), EntryKind::File);
        assert_eq!(kind_of(&with(None)), EntryKind::File);
        assert_eq!(kind_of(&with(Some(0o020_644))), EntryKind::Special);
        assert!(matches!(
            kind_of(&with(Some(0o120_777))),
            EntryKind::Symlink { .. }
        ));
    }

    #[test]
    fn entries_carry_name_mode_and_times() {
        let uri = SftpUri::parse("sftp://host/dir/.hidden").unwrap();
        let entry = entry_of(
            &uri,
            &FileAttributes {
                size: Some(42),
                permissions: Some(0o100_640),
                mtime: Some(1_000),
                uid: Some(5),
                ..FileAttributes::empty()
            },
        );
        assert_eq!(entry.name, OsString::from(".hidden"));
        assert_eq!(entry.size, Some(42));
        assert!(entry.attrs.hidden);
        assert_eq!(entry.attrs.unix_mode, Some(0o640));
        assert_eq!(entry.attrs.uid, Some(5));
        assert_eq!(
            entry.modified,
            Some(UNIX_EPOCH + Duration::from_secs(1_000))
        );
        assert_eq!(
            entry.location,
            Location::Remote {
                uri: "sftp://host/dir/.hidden".to_owned()
            }
        );
    }
}
