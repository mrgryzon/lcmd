//! [`FtpVfs`]: the [`Vfs`] of `ftp://`, `ftps://` and `ftpis://` locations.

use std::borrow::Cow;
use std::collections::HashMap;
use std::future::Future;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, SystemTime};

use lcmd_core::job_scope::Patience;
use lcmd_core::vfs::listing::{self, Part};
use lcmd_core::vfs::{
    CaseSensitivity, FsInfo, FsKind, FsTraits, NameRules, PermissionModel, ReadOnlyFolders,
    ReadSeek,
};
use lcmd_core::{CancelToken, Entry, Location, Vfs, VfsCaps, VfsError, WriteOpts};
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::CertificateDer;

use crate::connection::Conn;
use crate::error::Failure;
use crate::io::{FtpReader, FtpWriter};
use crate::login::{ConnectError, Login, Prompter};
use crate::ops;
use crate::pool::{Server, lock};
use crate::session::Memory;
use crate::uri::{ConnKey, FtpUri, Security};

/// How often a blocked call looks at its cancellation token.
pub(crate) const CANCEL_POLL: Duration = Duration::from_millis(50);

/// The limits of the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// The most connections to one server (at least one). A server that allows
    /// fewer is asked for no more than it allows.
    pub max_connections: usize,
    /// Reaching a server, and each step of the login.
    pub connect_timeout: Duration,
    /// Waiting for the answer to a command.
    pub reply_timeout: Duration,
    /// Waiting for the next bytes of a file.
    pub data_timeout: Duration,
    /// How long a free connection is kept when there are others.
    pub idle_timeout: Duration,
    /// How long the last free connection is kept.
    pub last_idle_timeout: Duration,
    /// How long the last free connection may be silent.
    pub keep_alive: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_connections: 3,
            connect_timeout: Duration::from_secs(30),
            reply_timeout: Duration::from_secs(60),
            data_timeout: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(60),
            last_idle_timeout: Duration::from_secs(600),
            keep_alive: Duration::from_secs(30),
        }
    }
}

impl Options {
    /// How often free connections are looked after.
    pub(crate) fn upkeep_period(&self) -> Duration {
        (self.keep_alive.min(self.idle_timeout) / 2)
            .clamp(Duration::from_millis(50), Duration::from_secs(30))
    }
}

pub(crate) struct Inner {
    runtime: tokio::runtime::Runtime,
    servers: Mutex<HashMap<ConnKey, Arc<Server>>>,
    options: Mutex<Options>,
    /// Certificate authorities besides those of the system (tests).
    roots: Vec<CertificateDer<'static>>,
    platform: OnceLock<Option<Arc<dyn ServerCertVerifier>>>,
    logins: OnceLock<Logins>,
}

/// The settings of a server the caller has not connected to with
/// [`FtpVfs::connect`].
type Logins = Box<dyn Fn(&ConnKey) -> Login + Send + Sync>;

impl Inner {
    /// Runs `future` on the calling thread; a cancelled `cancel` drops it,
    /// which closes the connection it used. So does a cancelled job when the
    /// server says nothing ([`Patience`]), also for a call without `cancel`.
    pub(crate) fn run<T>(
        &self,
        cancel: Option<&CancelToken>,
        future: impl Future<Output = T>,
    ) -> Result<T, VfsError> {
        let mut patience = Patience::new("ftp".to_owned());
        let cancelled = async {
            loop {
                if cancel.is_some_and(CancelToken::is_cancelled) {
                    break;
                }
                tokio::time::sleep(CANCEL_POLL).await;
                if patience.over() {
                    break;
                }
            }
        };
        self.runtime.block_on(async {
            tokio::select! {
                biased;
                () = cancelled => Err(VfsError::Cancelled),
                value = future => Ok(value),
            }
        })
    }

    fn server(&self, key: &ConnKey) -> Arc<Server> {
        let mut servers = lock(&self.servers);
        if let Some(server) = servers.get(key) {
            return server.clone();
        }
        let platform = if key.security.is_encrypted() {
            self.platform
                .get_or_init(|| crate::tls::platform_verifier(self.roots.clone()))
                .clone()
        } else {
            None
        };
        let server = Arc::new(Server::new(
            key.clone(),
            *lock(&self.options),
            platform,
            self.runtime.handle().clone(),
        ));
        if let Some(logins) = self.logins.get() {
            *lock(&server.login) = logins(key);
        }
        servers.insert(key.clone(), server.clone());
        server
    }
}

/// The built-in FTP and FTPS client (see the crate documentation).
///
/// One instance serves every server. Clones share everything.
#[derive(Clone)]
pub struct FtpVfs {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for FtpVfs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let servers: Vec<ConnKey> = lock(&self.inner.servers).keys().cloned().collect();
        formatter
            .debug_struct("FtpVfs")
            .field("servers", &servers)
            .finish_non_exhaustive()
    }
}

/// How [`FtpVfs::connect`] went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connected {
    /// The user that is logged in.
    pub user: String,
    /// The connection is encrypted; else everything, the password too, could
    /// be read on the way.
    pub encrypted: bool,
    /// The connection is not encrypted, but the server offers it.
    pub tls_offered: bool,
    /// The folder the login starts in, as an address.
    pub home: Option<String>,
}

impl FtpVfs {
    /// The backend.
    ///
    /// # Errors
    /// The runtime could not be started.
    pub fn new(options: Options) -> io::Result<Self> {
        Self::with_roots(options, Vec::new())
    }

    /// The backend trusting the certificate authorities `roots` (DER) too
    /// (tests).
    #[doc(hidden)]
    pub fn with_roots(options: Options, roots: Vec<Vec<u8>>) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("lcmd-ftp")
            .enable_all()
            .build()?;
        Ok(Self {
            inner: Arc::new(Inner {
                runtime,
                servers: Mutex::default(),
                options: Mutex::new(options),
                roots: roots.into_iter().map(CertificateDer::from).collect(),
                platform: OnceLock::new(),
                logins: OnceLock::new(),
            }),
        })
    }

    /// The URI schemes this backend serves.
    #[must_use]
    pub fn schemes() -> &'static [&'static str] {
        &["ftp", "ftps", "ftpis"]
    }

    /// Where the settings of a server come from when a listing or a job
    /// reaches it before [`Self::connect`] (a restored tab): without a
    /// password, which is only given to `connect`. Set once.
    pub fn set_login_source(&self, logins: impl Fn(&ConnKey) -> Login + Send + Sync + 'static) {
        let _ = self.inner.logins.set(Box::new(logins));
    }

    /// Changes the limits, for servers not used yet (after [`Self::disconnect`]
    /// also for the others).
    pub fn set_options(&self, options: Options) {
        *lock(&self.inner.options) = options;
    }

    /// Connects to the server of `uri` with `login`, asking `prompter`
    /// whatever needs the user (an untrusted certificate, a password), and
    /// keeps what is needed for every later operation on that server. Blocks:
    /// call from a worker thread.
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
        let parsed = FtpUri::parse(uri).ok_or(ConnectError::NotAnAddress)?;
        let server = self.inner.server(&parsed.key);
        let result = self.inner.run(Some(cancel), async {
            let (lease, session) = server.connect(login, prompter).await?;
            lease.release();
            Ok(session)
        });
        let session = result.map_err(|_| ConnectError::Cancelled)??;
        let encrypted = parsed.key.security != Security::Plain;
        Ok(Connected {
            user: session.user,
            encrypted,
            tls_offered: !encrypted && server.caps().tls,
            home: session
                .home
                .map(|folder| parsed.with_path(&folder).to_uri()),
        })
    }

    /// Whether a connection to the server of `uri` is open.
    #[must_use]
    pub fn is_connected(&self, uri: &str) -> bool {
        FtpUri::parse(uri).is_some_and(|parsed| {
            lock(&self.inner.servers)
                .get(&parsed.key)
                .is_some_and(|server| server.is_connected())
        })
    }

    /// Closes the connections to the server of `uri` (those of open files when
    /// they are done) and forgets the login and what the user gave for it.
    pub fn disconnect(&self, uri: &str) {
        let Some(parsed) = FtpUri::parse(uri) else {
            return;
        };
        let server = lock(&self.inner.servers).remove(&parsed.key);
        if let Some(server) = server {
            self.close(&server);
        }
    }

    /// [`Self::disconnect`] without waiting for the server: everything is
    /// forgotten when this returns, the connections are closed afterwards.
    /// For the main loop.
    pub fn forget(&self, uri: &str) {
        let Some(parsed) = FtpUri::parse(uri) else {
            return;
        };
        let server = lock(&self.inner.servers).remove(&parsed.key);
        if let Some(server) = server {
            *lock(&server.memory) = Memory::default();
            self.inner
                .runtime
                .spawn(async move { server.close().await });
        }
    }

    /// [`Self::disconnect`] for every server.
    pub fn disconnect_all(&self) {
        let servers: Vec<_> = lock(&self.inner.servers).drain().collect();
        for (_, server) in servers {
            self.close(&server);
        }
    }

    fn close(&self, server: &Arc<Server>) {
        *lock(&server.memory) = Memory::default();
        let _ = self.inner.run(None, server.close());
    }

    /// Cuts the free connections to the server of `uri` as a network failure
    /// would (tests of reconnection).
    #[doc(hidden)]
    pub fn break_connection(&self, uri: &str) {
        if let Some(parsed) = FtpUri::parse(uri) {
            self.inner.server(&parsed.key).cut();
        }
    }

    fn parse(location: &Location) -> Result<FtpUri, VfsError> {
        match location {
            Location::Remote { uri } => {
                FtpUri::parse(uri).ok_or_else(|| VfsError::NotFound(uri.clone()))
            }
            _ => Err(VfsError::Unsupported),
        }
    }

    fn all_caps() -> VfsCaps {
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

    // A closure at every call.
    #[allow(clippy::needless_pass_by_value)]
    /// Runs `operation` on a connection to the server of `uri`.
    fn on_server<T>(
        &self,
        uri: &FtpUri,
        cancel: Option<&CancelToken>,
        operation: impl AsyncFn(&mut Conn, &Arc<Server>) -> Result<T, Failure>,
    ) -> Result<T, VfsError> {
        let server = self.inner.server(&uri.key);
        self.inner
            .run(
                cancel,
                server.run(async |conn: &mut Conn| operation(conn, &server).await),
            )?
            .map_err(|failure| failure.into_vfs(&uri.to_uri()))
    }
}

/// Cancels the token when it goes.
struct StopOnDrop<'a>(&'a CancelToken);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.cancel();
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

/// A server that cannot keep a file's time or permissions is no reason for a
/// copy to fail.
fn tolerated(result: Result<(), VfsError>) -> Result<(), VfsError> {
    match result {
        Err(VfsError::PermissionDenied(_)) => Err(VfsError::Unsupported),
        Err(VfsError::Io { source, .. }) if source.kind() == io::ErrorKind::Other => {
            Err(VfsError::Unsupported)
        }
        other => other,
    }
}

impl Vfs for FtpVfs {
    fn capabilities(&self) -> VfsCaps {
        Self::all_caps()
    }

    /// From what the server said about itself; before the first connection,
    /// what most servers can do.
    fn info(&self, location: &Location) -> FsInfo {
        let mut caps = Self::all_caps();
        let mut traits = FsTraits {
            mtime_resolution: Duration::from_secs(1),
            ..FsTraits::posix()
        };
        let mut label = lcmd_core::n_!("FTP");
        if let Ok(uri) = Self::parse(location) {
            if uri.key.security.is_encrypted() {
                label = lcmd_core::n_!("FTPS");
            }
            let server = lock(&self.inner.servers).get(&uri.key).cloned();
            let known = server.map(|server| server.caps()).unwrap_or_default();
            caps.set(VfsCaps::PERMISSIONS, known.chmod);
            caps.set(VfsCaps::SET_TIMES, known.mfmt || known.mdtm_sets);
            caps.set(
                VfsCaps::CHANGE_ATTRIBUTES,
                known.chmod || known.mfmt || known.mdtm_sets,
            );
            if !known.exact_times() {
                // The day is right, whatever the time zone of the server.
                traits.mtime_resolution = Duration::from_hours(24);
            }
            if known.windows {
                traits.case = CaseSensitivity::InsensitivePreserving;
                traits.names = NameRules::windows();
                traits.permissions = PermissionModel::None;
            }
        }
        FsInfo {
            kind: FsKind::from_static("ftp"),
            label: Cow::Borrowed(label),
            caps,
            traits,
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
        // The listing runs on a thread of its own and does not wait for the
        // sink: the sink of a job copies files, which may need the very
        // connection that is listing.
        let (sender, parts) = mpsc::channel();
        let stop = CancelToken::default();
        let mut patience = Patience::new("ftp".to_owned());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let found = ops::Found::new(sender.clone());
                let result = self.on_server(&uri, Some(&stop), async |conn, server| {
                    ops::read_folder(conn, server, &uri, &found).await
                });
                // Nobody listens when the caller has given up.
                let _ = sender.send(Part::Done(result));
            });
            // Ends the thread when the sink panics too.
            let _stop = StopOnDrop(&stop);
            listing::receive(&parts, cancel, sink, || patience.over())
                .unwrap_or(Err(VfsError::Cancelled))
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
        self.on_server(&uri, Some(cancel), async |conn, server| {
            ops::stat(conn, server, &uri).await
        })
    }

    fn stat_fresh(&self, location: &Location, cancel: &CancelToken) -> Result<Entry, VfsError> {
        let uri = Self::parse(location)?;
        self.on_server(&uri, Some(cancel), async |conn, server| {
            ops::stat_fresh(conn, server, &uri).await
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
        let size = self.on_server(&uri, Some(cancel), async |conn, server| {
            let entry = ops::stat(conn, server, &uri).await?;
            if entry.is_dir_like() {
                return Err(Failure::Other(
                    io::ErrorKind::IsADirectory,
                    lcmd_core::i18n::gettext("is a folder"),
                ));
            }
            // What the transfer will be measured with: the number of a
            // listing may be old, or that of a text transfer.
            match ops::size(conn, &uri).await {
                Ok(Some(size)) => Ok(Some(size)),
                Ok(None) | Err(Failure::Refused(_)) => Ok(entry.size),
                Err(failure) => Err(failure),
            }
        })?;
        let server = self.inner.server(&uri.key);
        FtpReader::open(self.inner.clone(), server, uri, size, cancel.clone())
            .map(|reader| Box::new(reader) as Box<dyn ReadSeek + Send>)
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
        let server = self.inner.server(&uri.key);
        Ok(Box::new(FtpWriter::open(
            self.inner.clone(),
            server,
            uri,
            0,
            cancel.clone(),
        )?))
    }

    /// FTP has no permissions for a new file: one that is to be closed to
    /// others is made empty, closed, and then written. Costs a few commands
    /// more, for such files only.
    fn open_new_with_mode(
        &self,
        location: &Location,
        mode: Option<u32>,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let uri = Self::parse(location)?;
        let Some(mode) = mode
            .filter(|mode| lcmd_core::vfs::closes_to_others(*mode))
            .filter(|_| self.inner.server(&uri.key).caps().chmod)
        else {
            return self.open_write_with_cancel(location, WriteOpts, cancel);
        };
        let mut empty = self.open_write_with_cancel(location, WriteOpts, cancel)?;
        empty
            .flush()
            .map_err(|error| VfsError::from_io(location, error))?;
        drop(empty);
        // One that cannot is told of when the copy sets the final permissions.
        let _ = self.set_permissions(location, lcmd_core::vfs::mode_while_written(mode));
        let writer = self.open_write_with_cancel(location, WriteOpts, cancel);
        // Some let nobody write a file that is there.
        if writer.is_ok() || cancel.is_cancelled() || self.remove(location, false).is_err() {
            return writer;
        }
        self.open_write_with_cancel(location, WriteOpts, cancel)
    }

    fn supports_append(&self, location: &Location) -> bool {
        Self::parse(location).is_ok_and(|uri| {
            let caps = self.inner.server(&uri.key).caps();
            caps.append && caps.size
        })
    }

    /// Only at the end of the file: FTP cannot cut a file.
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
        let server = self.inner.server(&uri.key);
        Ok(Box::new(FtpWriter::open(
            self.inner.clone(),
            server,
            uri,
            offset,
            cancel.clone(),
        )?))
    }

    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        let uri = Self::parse(location)?;
        // A job that is cancelled stops waiting for a server that does not
        // answer; the folder may have been made all the same.
        let job = lcmd_core::job_scope::current();
        let cancel = job.as_ref().map(|job| job.cancel());
        let result = self.on_server(&uri, cancel, async |conn, server| {
            ops::create_dir(conn, server, &uri).await
        });
        if matches!(result, Err(VfsError::Cancelled))
            && let Some(job) = &job
        {
            job.leave_unfinished(location, None);
        }
        result
    }

    fn set_modified(&self, location: &Location, modified: SystemTime) -> Result<(), VfsError> {
        let uri = Self::parse(location)?;
        tolerated(self.on_server(&uri, None, async |conn, server| {
            ops::set_modified(conn, server, &uri, modified).await
        }))
    }

    fn set_permissions(&self, location: &Location, mode: u32) -> Result<(), VfsError> {
        let uri = Self::parse(location)?;
        tolerated(self.on_server(&uri, None, async |conn, server| {
            ops::set_permissions(conn, server, &uri, mode).await
        }))
    }

    fn set_entry_attributes(
        &self,
        location: &Location,
        mode: Option<u32>,
        modified: Option<SystemTime>,
    ) -> Result<(), VfsError> {
        let uri = Self::parse(location)?;
        self.on_server(&uri, None, async |conn, server| {
            ops::set_attributes(conn, server, &uri, mode, modified).await
        })
    }

    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        if recursive {
            return self.remove_tree(location, ReadOnlyFolders::Ask, &CancelToken::default());
        }
        let uri = Self::parse(location)?;
        let removed = self.on_server(&uri, None, async |conn, server| {
            ops::remove(conn, server, &uri).await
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
        self.on_server(&uri, Some(cancel), async |conn, server| {
            ops::remove_tree(conn, server, &uri, cancel).await
        })
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let source = Self::parse(from)?;
        let target = Self::parse(to)?;
        if source.key != target.key {
            return Err(VfsError::Unsupported);
        }
        let renamed = self.on_server(&source, None, async |conn, server| {
            ops::rename(conn, server, &source, &target).await
        });
        noting_unfinished(renamed, from, Some(to))
    }
}
