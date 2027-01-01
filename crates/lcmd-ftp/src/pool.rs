//! The connections to one server.
//!
//! FTP carries one transfer per connection, so a copy would block every
//! panel that shows the server. There is a small pool instead (three
//! connections by default): an operation takes a free connection, makes
//! another one while the limit allows it, or waits for one.
//!
//! - A server that refuses one more connection (`421`, or `530` for a login
//!   that just worked) lowers the limit; the operation waits.
//! - With no connection open, one operation makes the first and the others
//!   wait for what comes of it: together they would refuse each other, and a
//!   wrong password would be tried by each. An error is the answer for all.
//! - A server known to allow few connections may refuse the first one because
//!   it still counts one that is closed already. So may any server with `421`
//!   when one of ours was closed just before ([`CLOSED_LATELY`]). Then nobody
//!   tries for a while, longer after each refusal, and for [`CROWDED_FOR`] in
//!   all ([`Crowd`]).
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
/// How long a refused connection is tried again when the server may still count
/// one of ours that is closed.
const CROWDED_FOR: Duration = Duration::from_secs(5);
/// The pause after the first such refusal. Each one after it is longer by
/// [`CROWDED_GROWTH`], as the refused connection may be counted for as long as
/// the one before it. This makes four tries in [`CROWDED_FOR`]: servers lock out
/// clients that try often.
const CROWDED_PAUSE: Duration = Duration::from_millis(200);
const CROWDED_GROWTH: u32 = 3;
/// For so long after a connection of ours was closed the server may not have
/// noticed.
const CLOSED_LATELY: Duration = Duration::from_secs(3);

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

/// The server refuses connections while none is open: it may still count
/// closed ones.
struct Crowd {
    /// The first refusal.
    since: Instant,
    /// After the last refusal.
    pause: Duration,
    /// Nobody tries before.
    until: Instant,
}

struct Pool {
    idle: Vec<Conn>,
    /// Free, used and being made.
    open: usize,
    /// Those of `open` that are being made.
    making: usize,
    /// An operation makes the first connection.
    first: bool,
    limit: usize,
    /// The limit was lowered by a refused login, not by a refusal before it.
    full_at_login: bool,
    /// When a connection was last closed. Not one that was refused.
    closed: Option<Instant>,
    crowd: Option<Crowd>,
    /// Why the first connection could not be made, and when that was known: the
    /// answer for the operations that waited for it.
    failed: Option<(Instant, ConnectError)>,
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
            pool.closed(1);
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
            pool.closed(1);
            drop(pool);
            self.server.changed.notify_waiters();
        }
    }
}

impl Pool {
    /// Counts `count` connections no more, as they are closed.
    fn closed(&mut self, count: usize) {
        self.open = self.open.saturating_sub(count);
        if count > 0 {
            self.closed = Some(Instant::now());
        }
    }

    /// Counts a connection that is being made.
    fn start_making(&mut self, first: bool) -> Ticket {
        self.open += 1;
        self.making += 1;
        self.first |= first;
        Ticket {
            generation: self.generation,
            first,
        }
    }
}

/// What a connection being made was counted as.
#[derive(Clone, Copy)]
struct Ticket {
    generation: u64,
    /// No other was open, see [`Pool::first`].
    first: bool,
}

/// Counts a connection while it is made.
struct Making<'a> {
    server: &'a Server,
    ticket: Ticket,
    done: bool,
}

impl<'a> Making<'a> {
    fn new(server: &'a Server, ticket: Ticket) -> Self {
        Self {
            server,
            ticket,
            done: false,
        }
    }

    fn end(&mut self, pool: &mut Pool) {
        self.done = true;
        pool.making = pool.making.saturating_sub(1);
        if self.ticket.first {
            pool.first = false;
        }
    }

    /// The connection is there; it stays counted.
    fn made(mut self) {
        let mut pool = lock(&self.server.pool);
        self.end(&mut pool);
        pool.crowd = None;
        pool.failed = None;
        drop(pool);
        self.server.changed.notify_waiters();
    }

    /// The connection could not be made. `None` when the operation should wait
    /// for another chance, else the error to fail with.
    fn failed(mut self, error: ConnectError) -> Option<ConnectError> {
        let mut pool = lock(&self.server.pool);
        self.end(&mut pool);
        pool.open = pool.open.saturating_sub(1);
        let most = self.server.options.max_connections.max(1);
        let result = if is_refusal(&error) && pool.open > 0 {
            // No room for another connection while there are some: then the
            // limit is what there is.
            pool.limit = pool.open.min(pool.limit).max(1);
            pool.full_at_login = is_about_the_login(&error);
            None
        } else if may_be_our_crowd(&pool, &error, most) && crowded(&mut pool) {
            None
        } else {
            pool.crowd = None;
            if self.ticket.first && self.ticket.generation == pool.generation {
                if is_refusal(&error) {
                    // Not for our own connections, so the limit says nothing,
                    // and the next operation need not try several times.
                    pool.limit = most;
                    pool.closed = None;
                }
                pool.failed = Some((Instant::now(), error.clone()));
            }
            Some(error)
        };
        drop(pool);
        self.server.changed.notify_waiters();
        result
    }
}

impl Drop for Making<'_> {
    /// Given up (cancelled).
    fn drop(&mut self) {
        if !self.done {
            let mut pool = lock(&self.server.pool);
            self.end(&mut pool);
            pool.open = pool.open.saturating_sub(1);
            drop(pool);
            self.server.changed.notify_waiters();
        }
    }
}

/// Whether a refusal with no connection open may come from connections of ours
/// that are closed: the server is known to have room for few, or says that it
/// has none just after one was closed. One that refuses those too many before
/// the login means the password when it refuses a login.
fn may_be_our_crowd(pool: &Pool, error: &ConnectError, most: usize) -> bool {
    let room_for_few = pool.limit < most && (pool.full_at_login || !is_about_the_login(error));
    // Once it is waited for, how long ago the close was no longer counts.
    let closed_lately = matches!(error, ConnectError::TooManyConnections { .. })
        && (pool.crowd.is_some()
            || pool
                .closed
                .is_some_and(|closed| closed.elapsed() < CLOSED_LATELY));
    is_refusal(error) && (room_for_few || closed_lately)
}

/// Notes a refusal that may come from closed connections of ours; whether
/// there is time for another try.
fn crowded(pool: &mut Pool) -> bool {
    let now = Instant::now();
    let (since, pause) = match &pool.crowd {
        Some(crowd) => (crowd.since, crowd.pause * CROWDED_GROWTH),
        None => (now, CROWDED_PAUSE),
    };
    let until = now + pause;
    if until.duration_since(since) > CROWDED_FOR {
        return false;
    }
    pool.crowd = Some(Crowd {
        since,
        pause,
        until,
    });
    true
}

/// What [`Server::next`] found.
enum Next {
    Free(Box<Conn>, u64),
    Make(Ticket),
    /// For a change, this long at most.
    Wait(Duration),
    /// The connection this operation waited for could not be made.
    Failed(ConnectError),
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
                making: 0,
                first: false,
                limit: options.max_connections.max(1),
                full_at_login: false,
                closed: None,
                crowd: None,
                failed: None,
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
        let ticket = {
            let mut pool = lock(&self.pool);
            pool.limit = self.options.max_connections.max(1);
            pool.crowd = None;
            pool.failed = None;
            // Not as the first one: nobody waits for the user's answers.
            pool.start_making(false)
        };
        let making = Making::new(self, ticket);
        let (conn, session) = self.make(prompter, true).await?;
        making.made();
        Ok((
            Lease {
                server: self.clone(),
                conn: Some(conn),
                generation: ticket.generation,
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
            pool.closed(idle.len());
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

    /// What an operation that waits since `start` can do.
    fn next(&self, start: Instant) -> Next {
        let mut pool = lock(&self.pool);
        if let Some(conn) = pool.idle.pop() {
            return Next::Free(Box::new(conn), pool.generation);
        }
        if let Some((at, error)) = &pool.failed
            && start <= *at
        {
            return Next::Failed(error.clone());
        }
        if pool.open < pool.limit {
            let first = pool.open == pool.making;
            if first && pool.first {
                return Next::Wait(WAIT_STEP);
            }
            if let Some(crowd) = &pool.crowd {
                let now = Instant::now();
                if now < crowd.until {
                    return Next::Wait(WAIT_STEP.min(crowd.until - now));
                }
                if now.duration_since(crowd.until) > CROWDED_FOR {
                    // From operations that were cancelled.
                    pool.crowd = None;
                }
            }
            return Next::Make(pool.start_making(first));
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
        Next::Wait(WAIT_STEP)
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
        let start = Instant::now();
        loop {
            // Registered before looking, so that no change is missed.
            let changed = self.changed.notified();
            match self.next(start) {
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
                Next::Make(ticket) => {
                    let making = Making::new(self, ticket);
                    let learn = !*lock(&self.known);
                    match self.make(Arc::new(NoPrompter), learn).await {
                        Ok((conn, _)) => {
                            making.made();
                            return Ok(Lease {
                                server: self.clone(),
                                conn: Some(conn),
                                generation: ticket.generation,
                            });
                        }
                        Err(error) => {
                            if let Some(error) = making.failed(error) {
                                return Err(error.into());
                            }
                        }
                    }
                }
                Next::Failed(error) => return Err(error.into()),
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
                Next::Wait(time) => {
                    if !self.suspend_a_reader() {
                        let _ = tokio::time::timeout(time, changed).await;
                    }
                }
            }
        }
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
        pool.closed(count);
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
        pool.closed(old.len());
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

fn is_about_the_login(error: &ConnectError) -> bool {
    matches!(error, ConnectError::LoginRefused { .. })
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
