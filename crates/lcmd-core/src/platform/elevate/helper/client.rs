//! lcmd's side of the helper: [`HelperConnection`] and [`HelperVfs`].
//!
//! A connection sends requests from any thread and routes the responses, read by
//! a thread of its own, back to the caller by id. When the helper's output ends
//! (it exited, was killed, or sent something invalid) every waiting call and
//! every later one fails with [`HelperError`] instead of waiting forever.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::HelperError;
use super::protocol::{
    self, Given, MAX_CHUNK, PROTOCOL_VERSION, Request, RequestFrame, Response, ResponseFrame,
    WireChange, WireName, WireSeek, WireTime,
};
use crate::perms::{AttributeFailure, NativeChange, Recursion};
use crate::vfs::{ReadOnlyFolders, ReadSeek};
use crate::{
    AdminCopyOwner, CancelToken, Entry, FsInfo, LocalVfs, Location, Vfs, VfsCaps, VfsError,
    WriteOpts,
};

/// How often a call that can be cancelled looks at its token.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// The most bytes of paths in one [`Request::MakeDurable`]: a frame holds them also
/// when each byte is written as an escape of six.
const MAX_DURABLE_BYTES: usize = protocol::MAX_HEADER / 8;

type Message = (Response, Vec<u8>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Routes {
    waiting: HashMap<u64, Sender<Message>>,
    /// Set once the helper is gone; no request is sent after that.
    dead: Option<HelperError>,
    /// Told once when the helper is gone ([`HelperConnection::on_closed`]).
    closed: Vec<Box<dyn FnOnce() + Send>>,
}

struct Shared {
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    routes: Mutex<Routes>,
    next_id: AtomicU64,
    /// The helper process, when the connection started it.
    child: Mutex<Option<Child>>,
    /// Requests sent so far, by name ([`HelperConnection::request_counts`]).
    sent: Mutex<BTreeMap<&'static str, u64>>,
}

impl Shared {
    /// Marks the connection dead and wakes every waiting call.
    fn die(&self, reason: HelperError) {
        let mut routes = lock(&self.routes);
        if routes.dead.is_none() {
            routes.dead = Some(reason);
        }
        routes.waiting.clear();
        let callbacks = std::mem::take(&mut routes.closed);
        drop(routes);
        for callback in callbacks {
            callback();
        }
    }

    fn dead_reason(&self) -> HelperError {
        lock(&self.routes)
            .dead
            .clone()
            .unwrap_or(HelperError::Exited)
    }

    /// Why the helper process ended: pkexec exits with 126 when the user dismissed
    /// the authentication dialog and 127 when authentication failed.
    fn exit_reason(&self) -> HelperError {
        let mut child = lock(&self.child);
        let Some(process) = child.as_mut() else {
            return HelperError::Exited;
        };
        // Its output ended, so it is exiting: wait a moment for the status.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match process.try_wait() {
                Ok(Some(status)) => {
                    *child = None;
                    return match status.code() {
                        Some(126) => HelperError::AuthenticationCancelled,
                        Some(127) => HelperError::NotAuthorized,
                        _ => HelperError::Exited,
                    };
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => return HelperError::Exited,
            }
        }
    }

    fn read_loop(&self, mut reader: Box<dyn Read + Send>) {
        let reason = loop {
            let (header, payload) = match protocol::read_frame(&mut reader) {
                Ok(Some(frame)) => frame,
                Ok(None) | Err(protocol::FrameError::Io(_)) => break self.exit_reason(),
                Err(error) => break HelperError::Protocol(error.to_string()),
            };
            let frame: ResponseFrame = match protocol::decode(&header) {
                Ok(frame) => frame,
                Err(error) => break HelperError::Protocol(error.to_string()),
            };
            let mut routes = lock(&self.routes);
            let last = frame.response.is_final();
            let sender = if last {
                routes.waiting.remove(&frame.id)
            } else {
                routes.waiting.get(&frame.id).cloned()
            };
            drop(routes);
            if let Some(sender) = sender {
                // A caller that stopped waiting dropped its receiver: ignore.
                let _ = sender.send((frame.response, payload));
            }
        };
        self.die(reason);
        // Reap a helper that is still exiting.
        if let Some(mut child) = lock(&self.child).take() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

/// A connection to a running helper: thread-safe, cheap to share in an `Arc`.
/// Dropping it closes the helper's input, which makes the helper exit.
pub struct HelperConnection {
    shared: Arc<Shared>,
    caps: VfsCaps,
}

impl std::fmt::Debug for HelperConnection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HelperConnection")
            .field("caps", &self.caps)
            .field("dead", &lock(&self.shared.routes).dead)
            .finish_non_exhaustive()
    }
}

/// A request in flight: its id and where its responses arrive.
struct Call {
    id: u64,
    responses: Receiver<Message>,
}

impl HelperConnection {
    /// Connects over `reader` (the helper's output) and `writer` (its input) and
    /// does the handshake. Blocks until the helper answers, which with `pkexec`
    /// includes the user's authentication.
    ///
    /// # Errors
    ///
    /// When the helper ends before answering or speaks another protocol version.
    pub fn connect(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
    ) -> Result<Self, HelperError> {
        Self::connect_with_child(Box::new(reader), Box::new(writer), None)
    }

    pub(super) fn connect_with_child(
        reader: Box<dyn Read + Send>,
        writer: Box<dyn Write + Send>,
        child: Option<Child>,
    ) -> Result<Self, HelperError> {
        let shared = Arc::new(Shared {
            writer: Mutex::new(Some(writer)),
            routes: Mutex::new(Routes::default()),
            next_id: AtomicU64::new(1),
            child: Mutex::new(child),
            sent: Mutex::default(),
        });
        let reading = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("lcmd-helper-reader".to_owned())
            .spawn(move || reading.read_loop(reader))
            .map_err(|error| HelperError::Start(error.to_string()))?;
        let mut connection = Self {
            shared,
            caps: VfsCaps::empty(),
        };
        let hello = Request::Hello {
            version: PROTOCOL_VERSION,
        };
        let answer = connection
            .call(&hello, &[], None)
            .map_err(|error| match error {
                VfsError::Helper(error) => error,
                other => HelperError::Protocol(other.to_string()),
            })?;
        match answer {
            (Response::Hello { version, caps }, _) if version == PROTOCOL_VERSION => {
                connection.caps = VfsCaps::from_bits_truncate(caps);
                Ok(connection)
            }
            (Response::Hello { version, .. }, _) => Err(HelperError::Version {
                helper: version,
                expected: PROTOCOL_VERSION,
            }),
            (other, _) => Err(HelperError::Protocol(format!("{other:?}"))),
        }
    }

    /// Whether the helper is still there (as far as the connection knows).
    #[must_use]
    pub fn is_alive(&self) -> bool {
        lock(&self.shared.routes).dead.is_none()
    }

    /// Calls `callback` once when the helper is gone (its output ended: it exited
    /// or was killed), from the connection's reader thread; at once, on the
    /// calling thread, when it is gone already. Also called when the connection is
    /// dropped (the helper then ends because lcmd closed it), unless the reader
    /// thread is already gone.
    pub fn on_closed(&self, callback: impl FnOnce() + Send + 'static) {
        let mut routes = lock(&self.shared.routes);
        if routes.dead.is_some() {
            drop(routes);
            callback();
        } else {
            routes.closed.push(Box::new(callback));
        }
    }

    /// The capabilities the helper reported for local files.
    #[must_use]
    pub fn capabilities(&self) -> VfsCaps {
        self.caps
    }

    /// How many requests of each kind ([`Request::name`]) were sent to the helper so
    /// far, cancels not included: for diagnostics, and for tests that check which
    /// operations went through the helper.
    #[must_use]
    pub fn request_counts(&self) -> BTreeMap<&'static str, u64> {
        lock(&self.shared.sent).clone()
    }

    /// Sends `request` (with `payload`) and returns where its responses arrive.
    fn start(&self, request: &Request, payload: &[u8]) -> Result<Call, VfsError> {
        *lock(&self.shared.sent).entry(request.name()).or_default() += 1;
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, responses) = mpsc::channel();
        {
            let mut routes = lock(&self.shared.routes);
            if let Some(reason) = &routes.dead {
                return Err(VfsError::Helper(reason.clone()));
            }
            routes.waiting.insert(id, sender);
        }
        if let Err(error) = self.send(id, request, payload) {
            // The helper closed its input, so it is ending: give the reader a
            // moment to learn why (the exit status says whether authentication
            // was cancelled), then report that.
            let reason = match responses.recv_timeout(Duration::from_secs(5)) {
                Err(RecvTimeoutError::Disconnected) => VfsError::Helper(self.shared.dead_reason()),
                _ => error,
            };
            lock(&self.shared.routes).waiting.remove(&id);
            return Err(reason);
        }
        Ok(Call { id, responses })
    }

    fn send(&self, id: u64, request: &Request, payload: &[u8]) -> Result<(), VfsError> {
        let header = protocol::encode(&RequestFrame {
            id,
            request: request.clone(),
        })
        .map_err(|error| VfsError::Helper(HelperError::Protocol(error.to_string())))?;
        let mut writer = lock(&self.shared.writer);
        let Some(output) = writer.as_mut() else {
            return Err(VfsError::Helper(HelperError::Exited));
        };
        protocol::write_frame(&mut **output, &header, payload).map_err(|_| {
            // The helper closed its input: it is gone, or going.
            VfsError::Helper(self.shared.dead_reason())
        })
    }

    /// Waits for the next response of `call`; with `cancel`, asks the helper to
    /// stop once it is cancelled (and still waits for the answer, so whatever the
    /// helper cleans up is done when this returns).
    fn next(
        &self,
        call: &Call,
        cancel: Option<&CancelToken>,
        cancel_sent: &mut bool,
    ) -> Result<Message, VfsError> {
        let gone = || VfsError::Helper(self.shared.dead_reason());
        let Some(cancel) = cancel else {
            return call.responses.recv().map_err(|_| gone());
        };
        loop {
            if !*cancel_sent && cancel.is_cancelled() {
                *cancel_sent = true;
                // A failure means the helper is gone; the wait below notices.
                let _ = self.send(0, &Request::Cancel { target: call.id }, &[]);
            }
            match call.responses.recv_timeout(CANCEL_POLL) {
                Ok(message) => return Ok(message),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(gone()),
            }
        }
    }

    /// Sends a request and waits for its final response; partial responses go to
    /// `partial`. An error response becomes the error.
    fn call_with(
        &self,
        request: &Request,
        payload: &[u8],
        cancel: Option<&CancelToken>,
        partial: &mut dyn FnMut(Response),
    ) -> Result<Message, VfsError> {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(VfsError::Cancelled);
        }
        let call = self.start(request, payload)?;
        let mut cancel_sent = false;
        loop {
            let (response, data) = self.next(&call, cancel, &mut cancel_sent)?;
            match response {
                Response::Error(error) => return Err(error.into_vfs()),
                response if response.is_final() => return Ok((response, data)),
                response => partial(response),
            }
        }
    }

    fn call(
        &self,
        request: &Request,
        payload: &[u8],
        cancel: Option<&CancelToken>,
    ) -> Result<Message, VfsError> {
        self.call_with(request, payload, cancel, &mut |_| {})
    }

    /// Sends a request whose answer is [`Response::Done`].
    fn call_done(&self, request: &Request, cancel: Option<&CancelToken>) -> Result<(), VfsError> {
        match self.call(request, &[], cancel)? {
            (Response::Done, _) => Ok(()),
            (other, _) => Err(unexpected(&other)),
        }
    }
}

impl Drop for HelperConnection {
    fn drop(&mut self) {
        // Closing the helper's input ends it; the reader thread reaps it.
        lock(&self.shared.writer).take();
    }
}

fn unexpected(response: &Response) -> VfsError {
    VfsError::Helper(HelperError::Protocol(format!(
        "unexpected response {response:?}"
    )))
}

fn invalid_entry() -> VfsError {
    VfsError::Helper(HelperError::Protocol("invalid entry".to_owned()))
}

/// Local files through the helper: a [`Vfs`] for absolute [`Location::Local`]
/// paths with the semantics of [`LocalVfs`], run with the helper's rights.
///
/// Its [`FsInfo`] is the helper's [`LocalVfs`] info for the path plus
/// [`VfsCaps::SERVER_SIDE_COPY`]: the copy jobs then copy a file between two
/// locations of this backend with one [`Vfs::copy_file`], done by the kernel in
/// the helper, and move by [`Vfs::rename`]. [`HelperVfs::set_native_copy`]
/// follows the "fast native copy" setting (`file_ops.native_copy`): off, the
/// helper copies with a read/write loop (still without passing the data through
/// lcmd).
pub struct HelperVfs {
    connection: Arc<HelperConnection>,
    native_copy: AtomicBool,
    copy_owner: Mutex<AdminCopyOwner>,
}

impl std::fmt::Debug for HelperVfs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HelperVfs")
            .field("connection", &self.connection)
            .field("native_copy", &self.native_copy.load(Ordering::Relaxed))
            .field("copy_owner", &self.copy_owner())
            .finish()
    }
}

impl HelperVfs {
    #[must_use]
    pub fn new(connection: Arc<HelperConnection>) -> Self {
        Self {
            connection,
            native_copy: AtomicBool::new(true),
            copy_owner: Mutex::default(),
        }
    }

    #[must_use]
    pub fn connection(&self) -> &Arc<HelperConnection> {
        &self.connection
    }

    /// Whether copies may use the kernel's copy (reflink, `copy_file_range`); the
    /// "fast native copy" setting. On by default.
    pub fn set_native_copy(&self, enabled: bool) {
        self.native_copy.store(enabled, Ordering::Relaxed);
    }

    #[must_use]
    pub fn native_copy(&self) -> bool {
        self.native_copy.load(Ordering::Relaxed)
    }

    /// Whom copies are to belong to: the setting `file_ops.admin_copy_owner`.
    /// Read by a job when it plans.
    pub fn set_copy_owner(&self, owner: AdminCopyOwner) {
        *lock(&self.copy_owner) = owner;
    }

    #[must_use]
    pub fn copy_owner(&self) -> AdminCopyOwner {
        *lock(&self.copy_owner)
    }

    /// Gives `location`, which the helper made, its owner and its permission
    /// bits ([`Request::Give`]). The error returned as a value is that of the
    /// owner, when the file system refuses it.
    pub(crate) fn give(
        &self,
        location: &Location,
        owner: Given,
        mode: Option<u32>,
    ) -> Result<Option<io::Error>, VfsError> {
        let path = Self::path(location)?;
        match self
            .connection
            .call(&Request::Give { path, owner, mode }, &[], None)?
        {
            (Response::Given(refused), _) => Ok(refused.map(|error| error.to_io())),
            (other, _) => Err(unexpected(&other)),
        }
    }

    /// Writes the finished `copies` and their folders to their disks, with the
    /// helper's rights.
    ///
    /// # Errors
    /// A file system could not store something, or the helper could not be asked:
    /// then nothing is known about the copies.
    pub(crate) fn make_durable(&self, copies: &[PathBuf]) -> io::Result<()> {
        // Several requests where one would be too large for a frame.
        let mut rest = copies;
        while !rest.is_empty() {
            let mut bytes = 0;
            let count = rest
                .iter()
                .take_while(|copy| {
                    bytes += copy.as_os_str().len();
                    bytes <= MAX_DURABLE_BYTES
                })
                .count()
                .max(1);
            let (now, later) = rest.split_at(count);
            rest = later;
            wire_paths(now)
                .and_then(|paths| {
                    self.connection
                        .call_done(&Request::MakeDurable { paths }, None)
                })
                .map_err(io_error)?;
        }
        Ok(())
    }

    /// [`crate::vfs::refuse_mounted`] with the helper's rights.
    pub(crate) fn refuse_mounted(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        self.connection
            .call_done(&Request::FindMount { path }, Some(cancel))
    }

    /// The path of a location this backend handles.
    fn path(location: &Location) -> Result<WireName, VfsError> {
        match location {
            Location::Local(path) if protocol::valid_path(path) => {
                Ok(WireName::from(path.as_path()))
            }
            _ => Err(VfsError::Unsupported),
        }
    }

    fn entry(response: Response, location: Location) -> Result<Entry, VfsError> {
        match response {
            Response::Entry(entry) => entry.into_entry(location).ok_or_else(invalid_entry),
            other => Err(unexpected(&other)),
        }
    }

    /// The file that `request` opens for writing.
    fn writer(
        &self,
        request: &Request,
        cancel: Option<&CancelToken>,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        match self.connection.call(request, &[], cancel)? {
            (Response::Handle(handle), _) => Ok(Box::new(HelperWriter {
                connection: Arc::clone(&self.connection),
                handle,
                buffer: Vec::with_capacity(MAX_CHUNK),
                closed: false,
            })),
            (other, _) => Err(unexpected(&other)),
        }
    }

    /// How many entries [`HelperVfs::change_attributes`] will visit (as
    /// [`crate::perms::count_native`], with the helper's rights).
    ///
    /// # Errors
    ///
    /// The helper's errors; [`VfsError::Unsupported`] for a path that is not absolute.
    pub fn count_attributes(
        &self,
        paths: &[PathBuf],
        recursion: Recursion,
        cancel: &CancelToken,
    ) -> Result<u64, VfsError> {
        let paths = wire_paths(paths)?;
        match self.connection.call(
            &Request::CountAttributes { paths, recursion },
            &[],
            Some(cancel),
        )? {
            (Response::Count(count), _) => Ok(count),
            (other, _) => Err(unexpected(&other)),
        }
    }

    /// Changes attributes as [`crate::perms::apply_native`] does, with the helper's
    /// rights: `progress` is called per entry done, the failures are returned
    /// (their messages are built here, in the user's language). Pausing is not
    /// passed on: a paused job's change goes on in the helper until it is done or
    /// cancelled.
    ///
    /// # Errors
    ///
    /// [`VfsError::Cancelled`], the helper's errors; [`VfsError::Unsupported`] for a
    /// path that is not absolute.
    pub fn change_attributes(
        &self,
        paths: &[PathBuf],
        change: &NativeChange<'_>,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(&Path),
    ) -> Result<Vec<AttributeFailure>, VfsError> {
        let request = Request::ChangeAttributes {
            paths: wire_paths(paths)?,
            files: WireChange::new(change.files),
            folders: WireChange::new(change.folders),
            recursion: change.recursion,
        };
        let mut partial = |response: Response| {
            if let Response::Progress(path) = response
                && let Some(path) = path.to_path()
            {
                progress(&path);
            }
        };
        match self
            .connection
            .call_with(&request, &[], Some(cancel), &mut partial)?
        {
            (Response::Failures(failures), _) => failures
                .into_iter()
                .map(|failure| {
                    Some(AttributeFailure {
                        path: failure.path.to_path()?,
                        step: failure.step,
                        error: failure.error.to_io(),
                    })
                })
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| VfsError::Helper(HelperError::Protocol("invalid path".into()))),
            (other, _) => Err(unexpected(&other)),
        }
    }
}

fn wire_paths(paths: &[PathBuf]) -> Result<Vec<WireName>, VfsError> {
    paths
        .iter()
        .map(|path| {
            if protocol::valid_path(path) {
                Ok(WireName::from(path.as_path()))
            } else {
                Err(VfsError::Unsupported)
            }
        })
        .collect()
}

impl HelperVfs {
    /// The copy runs in the helper; it reports the bytes copied at most every
    /// [`protocol::COPY_PROGRESS_INTERVAL`], and a cancel stops it there (the
    /// partial file is removed). `free`: nothing is to be at the target.
    fn copy_in_helper(
        &self,
        (from, to): (&Location, &Location),
        mode: Option<u32>,
        free: bool,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), VfsError> {
        let from = Self::path(from)?;
        let to = Self::path(to)?;
        let request = Request::CopyFile {
            from,
            to,
            native: self.native_copy(),
            mode,
            free,
        };
        let mut partial = |response: Response| {
            if let Response::Copied(bytes) = response {
                progress(bytes);
            }
        };
        match self
            .connection
            .call_with(&request, &[], Some(cancel), &mut partial)?
        {
            (Response::Done, _) => Ok(()),
            (other, _) => Err(unexpected(&other)),
        }
    }
}

impl Vfs for HelperVfs {
    /// [`LocalVfs`]'s, plus [`VfsCaps::SERVER_SIDE_COPY`] and [`VfsCaps::ELEVATED`],
    /// without [`VfsCaps::TRASH`] (the helper would move the files to the
    /// administrator's trash, where the user cannot restore them: deleting is
    /// permanent) and [`VfsCaps::WATCH`] (lcmd's own watcher cannot see into folders
    /// only the administrator may read: folders are refreshed by the user or
    /// periodically).
    fn capabilities(&self) -> VfsCaps {
        (LocalVfs.capabilities() | VfsCaps::SERVER_SIDE_COPY | VfsCaps::ELEVATED)
            - (VfsCaps::TRASH | VfsCaps::WATCH)
    }

    fn info(&self, location: &Location) -> FsInfo {
        let allowed = self.capabilities();
        let mut info = match Self::path(location) {
            Ok(path) => match self.connection.call(&Request::Info { path }, &[], None) {
                Ok((Response::Info(info), _)) => info.into_info(allowed),
                // The helper is gone: describe the path as this process sees it.
                _ => LocalVfs.info(location),
            },
            Err(_) => LocalVfs.info(location),
        };
        info.caps &= allowed;
        info.caps |= VfsCaps::ELEVATED;
        if info.caps.contains(VfsCaps::WRITE) {
            info.caps |= VfsCaps::SERVER_SIDE_COPY;
        }
        info
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        let Location::Local(directory) = location else {
            return Err(VfsError::Unsupported);
        };
        let mut invalid = false;
        let mut partial = |response: Response| {
            let Response::Entries(batch) = response else {
                return;
            };
            let entries: Option<Vec<Entry>> = batch
                .into_iter()
                .map(|entry| {
                    let name = entry.name.to_os()?;
                    entry.into_entry(Location::Local(directory.join(name)))
                })
                .collect();
            match entries {
                Some(entries) if !invalid => sink(entries),
                _ => invalid = true,
            }
        };
        let result =
            self.connection
                .call_with(&Request::ReadDir { path }, &[], Some(cancel), &mut partial);
        if invalid {
            return Err(invalid_entry());
        }
        match result? {
            (Response::Done, _) => Ok(()),
            (other, _) => Err(unexpected(&other)),
        }
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        let path = Self::path(location)?;
        let (response, _) = self.connection.call(&Request::Stat { path }, &[], None)?;
        Self::entry(response, location.clone())
    }

    fn stat_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Entry, VfsError> {
        let path = Self::path(location)?;
        let (response, _) = self
            .connection
            .call(&Request::Stat { path }, &[], Some(cancel))?;
        Self::entry(response, location.clone())
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        let path = Self::path(location)?;
        match self
            .connection
            .call(&Request::OpenRead { path }, &[], None)?
        {
            (Response::Handle(handle), _) => Ok(Box::new(HelperReader {
                connection: Arc::clone(&self.connection),
                handle,
                buffer: Vec::new(),
                consumed: 0,
            })),
            (other, _) => Err(unexpected(&other)),
        }
    }

    fn open_write(
        &self,
        location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let path = Self::path(location)?;
        self.writer(&Request::OpenWrite { path }, None)
    }

    fn open_new_with_mode(
        &self,
        location: &Location,
        mode: Option<u32>,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let path = Self::path(location)?;
        self.writer(&Request::OpenNew { path, mode }, Some(cancel))
    }

    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        self.connection
            .call_done(&Request::CreateDir { path }, None)
    }

    fn create_new_dir(&self, location: &Location, mode: Option<u32>) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        self.connection
            .call_done(&Request::CreateNewDir { path, mode }, None)
    }

    fn create_file(&self, location: &Location) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        self.connection
            .call_done(&Request::CreateFile { path }, None)
    }

    fn set_modified(
        &self,
        location: &Location,
        modified: std::time::SystemTime,
    ) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        self.connection.call_done(
            &Request::SetModified {
                path,
                modified: WireTime::new(modified),
            },
            None,
        )
    }

    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        self.connection
            .call_done(&Request::Remove { path, recursive }, None)
    }

    fn remove_tree(
        &self,
        location: &Location,
        read_only: ReadOnlyFolders,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        self.connection.call_done(
            &Request::RemoveTree {
                path,
                make_writable: read_only == ReadOnlyFolders::MakeWritable,
            },
            Some(cancel),
        )
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let from = Self::path(from)?;
        let to = Self::path(to)?;
        self.connection
            .call_done(&Request::Rename { from, to }, None)
    }

    fn rename_new(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let from = Self::path(from)?;
        let to = Self::path(to)?;
        self.connection
            .call_done(&Request::RenameNew { from, to }, None)
    }

    fn copy_file(
        &self,
        from: &Location,
        to: &Location,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        self.copy_file_with_mode(from, to, None, cancel, &mut |_| {})
    }

    fn copy_file_with_progress(
        &self,
        from: &Location,
        to: &Location,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), VfsError> {
        self.copy_file_with_mode(from, to, None, cancel, progress)
    }

    fn copy_file_with_mode(
        &self,
        from: &Location,
        to: &Location,
        mode: Option<u32>,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), VfsError> {
        self.copy_in_helper((from, to), mode, false, cancel, progress)
    }

    fn copy_file_new(
        &self,
        from: &Location,
        to: &Location,
        mode: Option<u32>,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), VfsError> {
        self.copy_in_helper((from, to), mode, true, cancel, progress)
    }

    fn create_symlink(&self, location: &Location, target: &Path) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        if !protocol::valid_target(target) {
            return Err(VfsError::Unsupported);
        }
        self.connection.call_done(
            &Request::CreateSymlink {
                path,
                target: WireName::from(target),
            },
            None,
        )
    }

    fn hard_link(&self, existing: &Location, link: &Location) -> Result<(), VfsError> {
        let existing = Self::path(existing)?;
        let link = Self::path(link)?;
        self.connection
            .call_done(&Request::HardLink { existing, link }, None)
    }

    fn set_permissions(&self, location: &Location, mode: u32) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        self.connection
            .call_done(&Request::SetPermissions { path, mode }, None)
    }

    fn set_entry_attributes(
        &self,
        location: &Location,
        mode: Option<u32>,
        modified: Option<std::time::SystemTime>,
    ) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        self.connection.call_done(
            &Request::SetEntryAttributes {
                path,
                mode,
                modified: modified.map(WireTime::new),
            },
            None,
        )
    }
}

fn io_error(error: VfsError) -> io::Error {
    match error {
        VfsError::Io { source, .. } => source,
        VfsError::NotFound(_) => io::ErrorKind::NotFound.into(),
        VfsError::PermissionDenied(_) => io::ErrorKind::PermissionDenied.into(),
        other => io::Error::other(other),
    }
}

/// A file opened for reading in the helper; reads ahead in chunks.
struct HelperReader {
    connection: Arc<HelperConnection>,
    handle: u64,
    buffer: Vec<u8>,
    consumed: usize,
}

/// Bytes a reader asks for at a time.
const READ_AHEAD: u32 = 256 * 1024;

impl Read for HelperReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.consumed == self.buffer.len() {
            // Large reads skip the buffer.
            let want = u32::try_from(out.len().min(MAX_CHUNK))
                .unwrap_or(READ_AHEAD)
                .max(READ_AHEAD);
            let request = Request::Read {
                handle: self.handle,
                len: want,
            };
            match self.connection.call(&request, &[], None) {
                Ok((Response::Data, data)) => {
                    self.buffer = data;
                    self.consumed = 0;
                }
                Ok((other, _)) => return Err(io_error(unexpected(&other))),
                Err(error) => return Err(io_error(error)),
            }
        }
        let available = &self.buffer[self.consumed..];
        let count = available.len().min(out.len());
        out[..count].copy_from_slice(&available[..count]);
        self.consumed += count;
        Ok(count)
    }
}

impl Seek for HelperReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        // The helper's position is past the buffered bytes not read yet.
        let unread = i64::try_from(self.buffer.len() - self.consumed)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let to = match to {
            SeekFrom::Current(offset) => SeekFrom::Current(
                offset
                    .checked_sub(unread)
                    .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
            ),
            other => other,
        };
        let request = Request::Seek {
            handle: self.handle,
            to: WireSeek::from(to),
        };
        match self.connection.call(&request, &[], None) {
            Ok((Response::Position(position), _)) => {
                self.buffer.clear();
                self.consumed = 0;
                Ok(position)
            }
            Ok((other, _)) => Err(io_error(unexpected(&other))),
            Err(error) => Err(io_error(error)),
        }
    }
}

impl Drop for HelperReader {
    fn drop(&mut self) {
        let _ = self.connection.call(
            &Request::Close {
                handle: self.handle,
            },
            &[],
            None,
        );
    }
}

/// A file opened for writing in the helper; sends the data in chunks.
struct HelperWriter {
    connection: Arc<HelperConnection>,
    handle: u64,
    buffer: Vec<u8>,
    closed: bool,
}

impl HelperWriter {
    fn send_buffer(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let request = Request::Write {
            handle: self.handle,
        };
        let result = match self.connection.call(&request, &self.buffer, None) {
            Ok((Response::Done, _)) => Ok(()),
            Ok((other, _)) => Err(unexpected(&other)),
            Err(error) => Err(error),
        };
        self.buffer.clear();
        result.map_err(io_error)
    }
}

impl Write for HelperWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.closed {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let room = MAX_CHUNK - self.buffer.len();
        let count = data.len().min(room);
        self.buffer.extend_from_slice(&data[..count]);
        if self.buffer.len() == MAX_CHUNK {
            self.send_buffer()?;
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send_buffer()?;
        self.connection
            .call_done(
                &Request::Flush {
                    handle: self.handle,
                },
                None,
            )
            .map_err(io_error)
    }
}

impl Drop for HelperWriter {
    fn drop(&mut self) {
        // As a `BufWriter`: what is left is written, errors are lost (callers that
        // care flush first).
        let _ = self.send_buffer();
        self.closed = true;
        let _ = self.connection.call_done(
            &Request::Close {
                handle: self.handle,
            },
            None,
        );
    }
}
