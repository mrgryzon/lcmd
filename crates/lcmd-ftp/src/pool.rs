//! The connections to one server.
//!
//! FTP carries one transfer per connection, so a copy would block every
//! panel that shows the server. There is a small pool instead (three
//! connections by default): an operation takes a free connection, makes
//! another one while the limit allows it, or waits for one.
//!
//! - A server that refuses one more connection (`421`, or `530` for a login
//!   that just worked) lowers the limit; the operation waits.
//! - A reader keeps its connection while its file is read. When it is needed
//!   and the reader is not in use, it is taken away; the reader opens the file
//!   again where it stopped ([`Suspend`]). So a viewer left open does not keep
//!   the others waiting.
//! - When every connection belongs to a file that is open on the waiting
//!   thread itself, or that nobody has touched for a while, waiting would never
//!   end: the operation fails and says so.
//! - Free connections are closed after a while, the last one later and kept
//!   alive with `NOOP` until then.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use lcmd_core::i18n::{Fill as _, ngettext};
use rustls::client::danger::ServerCertVerifier;
use tokio::sync::Notify;

use crate::cache::FolderCache;
use crate::caps::Caps;
use crate::connection::{Conn, Limits};
use crate::error::Failure;
use crate::login::{ConnectError, Login, NoPrompter, Prompter};
use crate::session::{Attempt, Memory, Session};
use crate::uri::ConnKey;
use crate::vfs::Options;

/// A free connection older than this is tried before it is used.
const TRUSTED_IDLE: Duration = Duration::from_secs(5);
/// A reader not used for this long gives its connection away.
const READER_IDLE: Duration = Duration::from_secs(2);
/// A file nobody touched for this long is not waited for.
const STREAM_IDLE: Duration = Duration::from_secs(30);
/// How often a waiting operation looks for a chance.
const WAIT_STEP: Duration = Duration::from_millis(200);
/// How often a refused connection is tried again when the refusal may come
/// from our own attempts made at the same time.
const CROWDED_TRIES: u32 = 3;

/// An open file that can give up its connection.
pub(crate) trait Suspend: Send + Sync {
    /// Closes the connection when the file was not used for `idle`; whether
    /// it did.
    fn suspend(&self, idle: Duration) -> bool;
}

/// What an open file does with its connection.
#[derive(Debug)]
pub(crate) struct StreamUse {
    thread: ThreadId,
    /// Milliseconds since `since`.
    last: AtomicU64,
    since: Instant,
}

impl StreamUse {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            thread: std::thread::current().id(),
            last: AtomicU64::new(0),
            since: Instant::now(),
        })
    }

    pub(crate) fn touch(&self) {
        let now = u64::try_from(self.since.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last.store(now, Ordering::Release);
    }

    pub(crate) fn idle(&self) -> Duration {
        self.since
            .elapsed()
            .saturating_sub(Duration::from_millis(self.last.load(Ordering::Acquire)))
    }
}

struct Pool {
    idle: Vec<Conn>,
    /// Free, used and being made.
    open: usize,
    limit: usize,
    /// Connections of an earlier generation are not used again.
    generation: u64,
    /// The files that hold a connection.
    streams: Vec<Weak<StreamUse>>,
    readers: Vec<Weak<dyn Suspend>>,
    /// The upkeep task runs.
    upkeep: bool,
}

pub(crate) struct Server {
    pub(crate) key: ConnKey,
    pub(crate) login: Mutex<Login>,
    pub(crate) memory: Mutex<Memory>,
    pub(crate) caps: Arc<Mutex<Caps>>,
    /// What the last listings said, for servers without `MLST`.
    pub(crate) folders: Mutex<FolderCache>,
    /// `caps` come from the server.
    known: Mutex<bool>,
    pool: Mutex<Pool>,
    changed: Notify,
    options: Options,
    platform: Option<Arc<dyn ServerCertVerifier>>,
    pub(crate) runtime: tokio::runtime::Handle,
    /// One conversation with the user at a time.
    connecting: tokio::sync::Mutex<()>,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A connection taken from the pool; closed when dropped, unless it is given
/// back ([`Lease::release`]).
pub(crate) struct Lease {
    server: Arc<Server>,
    conn: Option<Conn>,
    generation: u64,
}

impl Lease {
    pub(crate) fn conn(&mut self) -> Result<&mut Conn, Failure> {
        self.conn
            .as_mut()
            .ok_or_else(|| Failure::Lost("closed".to_owned()))
    }

    /// Gives the connection back.
    pub(crate) fn release(mut self) {
        if let Some(conn) = &mut self.conn {
            conn.idle_since = Instant::now();
        }
        self.give_back();
    }

    fn give_back(&mut self) {
        let Some(conn) = self.conn.take() else {
            return;
        };
        let mut pool = lock(&self.server.pool);
        let used_up = conn.tls.as_ref().is_some_and(|tls| tls.used_up());
        if conn.broken || used_up || conn.has_unread() || pool.generation != self.generation {
            pool.open = pool.open.saturating_sub(1);
        } else {
            pool.idle.push(conn);
            if !pool.upkeep {
                pool.upkeep = true;
                let server = Arc::downgrade(&self.server);
                let period = self.server.options.upkeep_period();
                self.server.runtime.spawn(upkeep(server, period));
            }
        }
        drop(pool);
        self.server.changed.notify_waiters();
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.conn.take().is_some() {
            let mut pool = lock(&self.server.pool);
            pool.open = pool.open.saturating_sub(1);
            drop(pool);
            self.server.changed.notify_waiters();
        }
    }
}

/// Counts a connection while it is made.
struct Making<'a> {
    server: &'a Server,
    done: bool,
}

impl Drop for Making<'_> {
    fn drop(&mut self) {
        if !self.done {
            let mut pool = lock(&self.server.pool);
            pool.open = pool.open.saturating_sub(1);
            drop(pool);
            self.server.changed.notify_waiters();
        }
    }
}

/// What [`Server::next`] found.
enum Next {
    Free(Box<Conn>, u64),
    Make(u64),
    Wait,
    /// Nobody will give one back.
    Stuck(usize),
}

impl Server {
    pub(crate) fn new(
        key: ConnKey,
        options: Options,
        platform: Option<Arc<dyn ServerCertVerifier>>,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        Self {
            key,
            login: Mutex::default(),
            memory: Mutex::default(),
            caps: Arc::default(),
            folders: Mutex::default(),
            known: Mutex::new(false),
            pool: Mutex::new(Pool {
                idle: Vec::new(),
                open: 0,
                limit: options.max_connections.max(1),
                generation: 0,
                streams: Vec::new(),
                readers: Vec::new(),
                upkeep: false,
            }),
            changed: Notify::new(),
            options,
            platform,
            runtime,
            connecting: tokio::sync::Mutex::default(),
        }
    }

    pub(crate) fn caps(&self) -> Caps {
        lock(&self.caps).clone()
    }

    fn limits(&self) -> Limits {
        Limits {
            connect: self.options.connect_timeout,
            reply: self.options.reply_timeout,
            data: self.options.data_timeout,
        }
    }

    /// Whether a connection is open.
    pub(crate) fn is_connected(&self) -> bool {
        lock(&self.pool).open > 0
    }

    /// Notes that an open file holds a connection.
    pub(crate) fn register(&self, stream: &Arc<StreamUse>) {
        let mut pool = lock(&self.pool);
        pool.streams.retain(|stream| stream.strong_count() > 0);
        pool.streams.push(Arc::downgrade(stream));
    }

    /// Notes a file open for reading.
    pub(crate) fn register_reader(&self, reader: Weak<dyn Suspend>) {
        let mut pool = lock(&self.pool);
        pool.readers.retain(|reader| reader.strong_count() > 0);
        pool.readers.push(reader);
    }

    async fn make(
        &self,
        prompter: Arc<dyn Prompter>,
        learn: bool,
    ) -> Result<(Conn, Session), ConnectError> {
        let login = lock(&self.login).clone();
        let result = Attempt {
            key: &self.key,
            login: &login,
            memory: &self.memory,
            prompter,
            platform: self.platform.clone(),
            caps: &self.caps,
            limits: self.limits(),
            learn,
        }
        .connect()
        .await?;
        *lock(&self.known) = true;
        Ok(result)
    }

    /// Connects with the user at hand and starts the pool anew.
    pub(crate) async fn connect(
        self: &Arc<Self>,
        login: Login,
        prompter: Arc<dyn Prompter>,
    ) -> Result<(Lease, Session), ConnectError> {
        let _one = self.connecting.lock().await;
        *lock(&self.login) = login;
        self.close().await;
        let generation = {
            let mut pool = lock(&self.pool);
            pool.limit = self.options.max_connections.max(1);
            pool.open += 1;
            pool.generation
        };
        let mut making = Making {
            server: self,
            done: false,
        };
        let (conn, session) = self.make(prompter, true).await?;
        making.done = true;
        Ok((
            Lease {
                server: self.clone(),
                conn: Some(conn),
                generation,
            },
            session,
        ))
    }

    /// Closes the free connections; those in use are closed when they are
    /// given back.
    pub(crate) async fn close(&self) {
        let idle = {
            let mut pool = lock(&self.pool);
            pool.generation += 1;
            let idle = std::mem::take(&mut pool.idle);
            pool.open = pool.open.saturating_sub(idle.len());
            idle
        };
        lock(&self.folders).clear();
        for mut conn in idle {
            conn.quit().await;
        }
    }

    /// Drops the free connections without a word, as a network failure would.
    pub(crate) fn cut(&self) {
        let mut pool = lock(&self.pool);
        for conn in &mut pool.idle {
            // Kept in the pool, to be found dead.
            let _ = socket2::SockRef::from(conn.stream.tcp()).shutdown(std::net::Shutdown::Both);
        }
    }

    fn next(&self) -> Next {
        let mut pool = lock(&self.pool);
        if let Some(conn) = pool.idle.pop() {
            return Next::Free(Box::new(conn), pool.generation);
        }
        if pool.open < pool.limit {
            pool.open += 1;
            return Next::Make(pool.generation);
        }
        pool.streams.retain(|stream| stream.strong_count() > 0);
        let here = std::thread::current().id();
        let (mut held, mut hopeless) = (0, 0);
        for stream in pool.streams.iter().filter_map(Weak::upgrade) {
            held += 1;
            if stream.thread == here || stream.idle() >= STREAM_IDLE {
                hopeless += 1;
            }
        }
        if held >= pool.open && hopeless == held {
            return Next::Stuck(pool.open);
        }
        Next::Wait
    }

    /// Takes the connection of a reader that is not in use.
    fn suspend_a_reader(&self) -> bool {
        // Without the lock: closing the connection takes it.
        let readers: Vec<_> = {
            let mut pool = lock(&self.pool);
            if !pool.idle.is_empty() || pool.open < pool.limit {
                return false;
            }
            pool.readers.retain(|reader| reader.strong_count() > 0);
            pool.readers.iter().filter_map(Weak::upgrade).collect()
        };
        readers.iter().any(|reader| reader.suspend(READER_IDLE))
    }

    /// A connection to work with.
    pub(crate) async fn checkout(self: &Arc<Self>) -> Result<Lease, Failure> {
        let mut tries = 0;
        loop {
            // Registered before looking, so that no change is missed.
            let changed = self.changed.notified();
            match self.next() {
                Next::Free(conn, generation) => {
                    let mut lease = Lease {
                        server: self.clone(),
                        conn: Some(*conn),
                        generation,
                    };
                    let conn = lease.conn()?;
                    if conn.last_used.elapsed() < TRUSTED_IDLE
                        || conn.command("NOOP", None).await.is_ok()
                    {
                        return Ok(lease);
                    }
                }
                Next::Make(generation) => {
                    let mut making = Making {
                        server: self,
                        done: false,
                    };
                    let learn = !*lock(&self.known);
                    match self.make(Arc::new(NoPrompter), learn).await {
                        Ok((conn, _)) => {
                            making.done = true;
                            return Ok(Lease {
                                server: self.clone(),
                                conn: Some(conn),
                                generation,
                            });
                        }
                        Err(error) => {
                            drop(making);
                            if !self.is_one_too_many(&error) {
                                if tries == CROWDED_TRIES || !self.may_be_our_crowd(&error) {
                                    return Err(error.into());
                                }
                                // The server may not have noticed yet that
                                // the refused ones are closed.
                                tries += 1;
                                tokio::time::sleep(WAIT_STEP).await;
                            }
                        }
                    }
                }
                Next::Stuck(open) if !self.suspend_a_reader() => {
                    return Err(Failure::Other(
                        std::io::ErrorKind::ResourceBusy,
                        ngettext(
                            // Translators: FTP servers limit how many connections one user may have.
                            "The server accepts only one connection at a time, and an open file is using it",
                            "All {n} connections the server accepts are used by open files",
                            u64::try_from(open).unwrap_or(u64::MAX),
                        )
                        .fill(&[("n", &open.to_string())]),
                    ));
                }
                Next::Stuck(_) => {}
                Next::Wait => {
                    if !self.suspend_a_reader() {
                        let _ = tokio::time::timeout(WAIT_STEP, changed).await;
                    }
                }
            }
        }
    }

    /// Whether `error` says that the server has no room for another
    /// connection while there are some: then the limit is what there is.
    fn is_one_too_many(&self, error: &ConnectError) -> bool {
        if !is_refusal(error) {
            return false;
        }
        let mut pool = lock(&self.pool);
        if pool.open == 0 {
            return false;
        }
        pool.limit = pool.open.min(pool.limit).max(1);
        true
    }

    /// Whether a refusal with no connection open may come from attempts of
    /// ours made at the same time, which the server counted against each
    /// other: one of them has lowered the limit.
    fn may_be_our_crowd(&self, error: &ConnectError) -> bool {
        is_refusal(error) && lock(&self.pool).limit < self.options.max_connections
    }

    /// Runs `operation` on a connection; when the connection was lost, once
    /// more on a new one.
    pub(crate) async fn run<T>(
        self: &Arc<Self>,
        operation: impl AsyncFn(&mut Conn) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let mut again = true;
        loop {
            let mut lease = self.checkout().await?;
            let failure = match operation(lease.conn()?).await {
                Ok(value) => {
                    lease.release();
                    return Ok(value);
                }
                Err(failure) => failure,
            };
            if failure.ends_the_connection() {
                drop(lease);
            } else {
                lease.release();
            }
            if again && matches!(failure, Failure::Lost(_)) {
                again = false;
                self.drop_idle();
                continue;
            }
            return Err(failure);
        }
    }

    /// When one connection is lost, the free ones are likely lost as well.
    pub(crate) fn drop_idle(&self) {
        let mut pool = lock(&self.pool);
        let count = pool.idle.len();
        pool.idle.clear();
        pool.open = pool.open.saturating_sub(count);
        drop(pool);
        self.changed.notify_waiters();
    }

    /// Takes the free connections that were not needed for a while; `None`
    /// when there is nothing left to look after.
    fn due(&self) -> Option<Vec<Conn>> {
        let mut pool = lock(&self.pool);
        if pool.idle.is_empty() {
            pool.upkeep = false;
            return None;
        }
        // The one used last is kept for longer.
        pool.idle.sort_by_key(|conn| conn.idle_since);
        let last = pool.idle.len() - 1;
        let (options, mut index) = (self.options, 0);
        let old: Vec<Conn> = pool
            .idle
            .extract_if(.., |conn| {
                let limit = if index == last {
                    options.last_idle_timeout
                } else {
                    options.idle_timeout
                };
                index += 1;
                conn.idle_since.elapsed() >= limit
            })
            .collect();
        pool.open = pool.open.saturating_sub(old.len());
        Some(old)
    }

    /// Asks the server for nothing on the free connection that will be used
    /// next, so that it is still there then.
    async fn keep_alive(self: &Arc<Self>) {
        let (conn, generation) = {
            let mut pool = lock(&self.pool);
            let silent = pool
                .idle
                .last()
                .is_some_and(|conn| conn.last_used.elapsed() >= self.options.keep_alive);
            if !silent {
                return;
            }
            (pool.idle.pop(), pool.generation)
        };
        let mut lease = Lease {
            server: self.clone(),
            conn,
            generation,
        };
        if let Ok(conn) = lease.conn()
            && conn.command("NOOP", None).await.is_ok()
        {
            lease.give_back();
        }
    }
}

/// Whether a server without room for another connection answers like this.
fn is_refusal(error: &ConnectError) -> bool {
    matches!(
        error,
        ConnectError::TooManyConnections { .. }
            | ConnectError::LoginRefused { .. }
            | ConnectError::Closed { .. }
    )
}

/// Closes free connections that are not needed any more and keeps the last
/// one alive, until none is left.
async fn upkeep(server: Weak<Server>, period: Duration) {
    loop {
        tokio::time::sleep(period).await;
        let Some(server) = server.upgrade() else {
            return;
        };
        let Some(old) = server.due() else {
            return;
        };
        if !old.is_empty() {
            server.changed.notify_waiters();
        }
        for mut conn in old {
            conn.quit().await;
        }
        server.keep_alive().await;
    }
}
