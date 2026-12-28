//! The helper's request loop ([`serve`]).
//!
//! The calling thread reads frames; each request (except [`Request::Cancel`],
//! handled at once) runs on a thread of its own, so a cancel or a read can arrive
//! while a long copy runs. Responses are written whole under a lock. When the
//! input ends (lcmd closed the pipe or exited), running requests are cancelled and
//! the loop returns once they stopped (or after [`SHUTDOWN_WAIT`]).
//!
//! Every request finds its files through [`Trust`] and works with the semantics
//! of [`LocalVfs`]; copies are made by [`crate::ops::native_copy`] (with
//! [`Response::Copied`] progress), attributes are changed as
//! [`crate::perms::apply_native`] does. See [`super`] for the security model.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::created::Created;
use super::place::{Place, Trust};
use super::protocol::{
    self, COPY_PROGRESS_INTERVAL, ENTRIES_PER_MESSAGE, FrameError, IdOnly, MAX_CHUNK, MAX_PATHS,
    PROTOCOL_VERSION, Request, RequestFrame, Response, ResponseFrame, WireEntry, WireError,
    WireFailure, WireFsInfo, WireIoError, WireName,
};
use crate::fileops::ops::durable;
use crate::ops::native_copy;
use crate::perms::NativeChange;
use crate::vfs::{ReadOnlyFolders, ReadSeek};
use crate::{CancelToken, LocalVfs, Location, Vfs, VfsError};

/// The most files the helper keeps open for lcmd at once.
pub const MAX_HANDLES: usize = 256;
/// The most requests that run at once; more are answered [`WireError::Busy`].
pub const MAX_IN_FLIGHT: usize = 64;
/// How long the helper waits for cancelled requests when its input ends.
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(10);

/// Why [`serve`] stopped early.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The input could not be read or carried an oversized frame.
    #[error("reading a request failed: {0}")]
    Frame(#[from] FrameError),
    /// The first request was not a handshake of this protocol version.
    #[error("no valid handshake")]
    Handshake,
    /// A response could not be written.
    #[error("writing a response failed: {0}")]
    Write(#[from] io::Error),
}

/// Adjustments for tests.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Tuning {
    /// A pause after every chunk of a userspace copy (so a test can cancel it).
    pub copy_delay: Option<Duration>,
    /// The chunk of a userspace copy (default 1 MiB).
    pub copy_chunk: Option<usize>,
    /// Takes every user for a stranger, also the one the tests run as.
    #[cfg(all(test, target_os = "linux"))]
    pub trust_nobody: bool,
}

/// Serves requests from `input` until it ends, answering on `output`.
///
/// The first request must be [`Request::Hello`] with [`PROTOCOL_VERSION`];
/// otherwise the helper answers with its version and stops.
///
/// # Errors
///
/// When the input fails or is not a valid stream of frames, when the handshake
/// fails, or when the output cannot be written.
pub fn serve<R, W>(input: R, output: W) -> Result<(), ServeError>
where
    R: Read,
    W: Write + Send + 'static,
{
    serve_with(input, output, Tuning::default())
}

pub(crate) fn serve_with<R, W>(mut input: R, output: W, tuning: Tuning) -> Result<(), ServeError>
where
    R: Read,
    W: Write + Send + 'static,
{
    #[cfg(all(test, target_os = "linux"))]
    let trust = if tuning.trust_nobody {
        Trust::nobody()
    } else {
        Trust::new()
    };
    #[cfg(not(all(test, target_os = "linux")))]
    let trust = Trust::new();
    let server = Arc::new(Server {
        output: Mutex::new(Box::new(output)),
        handles: Mutex::new(Handles::default()),
        running: Mutex::new(HashMap::new()),
        idle: Condvar::new(),
        tuning,
        next_temp: AtomicU64::new(0),
        created: Created::default(),
        trust,
    });
    handshake(&server, &mut input)?;
    let result = loop {
        let (header, payload) = match protocol::read_frame(&mut input) {
            Ok(Some(frame)) => frame,
            Ok(None) => break Ok(()),
            Err(error) => break Err(ServeError::Frame(error)),
        };
        let frame: RequestFrame = match protocol::decode(&header) {
            Ok(frame) => frame,
            Err(error) => {
                // A well-framed message that is not a request: refuse it, keep going.
                let id = protocol::decode::<IdOnly>(&header).map_or(0, |only| only.id);
                server.send(
                    id,
                    &Response::Error(invalid(&format!("not a request: {error}"))),
                    &[],
                );
                continue;
            }
        };
        server.dispatch(frame, payload);
    };
    server.shut_down();
    result
}

/// Reads the handshake and answers it.
fn handshake(server: &Server, input: &mut dyn Read) -> Result<(), ServeError> {
    let Some((header, payload)) = protocol::read_frame(input)? else {
        return Err(ServeError::Handshake);
    };
    let frame = protocol::decode::<RequestFrame>(&header).map_err(|_| ServeError::Handshake)?;
    let hello = Response::Hello {
        version: PROTOCOL_VERSION,
        caps: LocalVfs.capabilities().bits(),
    };
    server.write(frame.id, &hello, &[])?;
    match frame.request {
        Request::Hello { version } if version == PROTOCOL_VERSION && payload.is_empty() => Ok(()),
        _ => Err(ServeError::Handshake),
    }
}

fn invalid(reason: &str) -> WireError {
    WireError::Invalid(reason.to_owned())
}

fn failed(error: &VfsError) -> WireError {
    WireError::new(error)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

type SharedReader = Arc<Mutex<Box<dyn ReadSeek + Send>>>;
type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

/// An open file of lcmd's, with its path for error messages.
enum Handle {
    Read(String, SharedReader),
    Write(String, SharedWriter),
}

#[derive(Default)]
struct Handles {
    open: HashMap<u64, Handle>,
    next: u64,
}

struct Server {
    output: Mutex<Box<dyn Write + Send>>,
    handles: Mutex<Handles>,
    /// Requests running now, by id.
    running: Mutex<HashMap<u64, CancelToken>>,
    /// Signalled when a request finishes.
    idle: Condvar,
    tuning: Tuning,
    next_temp: AtomicU64,
    created: Created,
    trust: Trust,
}

impl Server {
    fn write(&self, id: u64, response: &Response, payload: &[u8]) -> io::Result<()> {
        let header = protocol::encode(&ResponseFrame {
            id,
            response: response.clone(),
        })?;
        let mut output = lock(&self.output);
        protocol::write_frame(&mut **output, &header, payload)
    }

    /// Sends a response; a failure means lcmd is gone, which the input notices.
    fn send(&self, id: u64, response: &Response, payload: &[u8]) {
        if let Err(error) = self.write(id, response, payload) {
            eprintln!("lcmd-helper: writing a response failed: {error}");
        }
    }

    fn dispatch(self: &Arc<Self>, frame: RequestFrame, payload: Vec<u8>) {
        let RequestFrame { id, request } = frame;
        if let Request::Cancel { target } = request {
            if let Some(token) = lock(&self.running).get(&target) {
                token.cancel();
            }
            return;
        }
        if !payload.is_empty() && !matches!(request, Request::Write { .. }) {
            self.send(id, &Response::Error(invalid("unexpected data")), &[]);
            return;
        }
        let cancel = CancelToken::default();
        {
            let mut running = lock(&self.running);
            if running.contains_key(&id) {
                drop(running);
                self.send(
                    id,
                    &Response::Error(invalid("the request id is in use")),
                    &[],
                );
                return;
            }
            if running.len() >= MAX_IN_FLIGHT {
                drop(running);
                self.send(id, &Response::Error(WireError::Busy), &[]);
                return;
            }
            running.insert(id, cancel.clone());
        }
        let server = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name(format!("lcmd-helper-{}", request.name()))
            .spawn(move || {
                let (response, data) = server.handle(id, request, &payload, &cancel);
                server.send(id, &response, &data);
                server.finish(id);
            });
        if let Err(error) = spawned {
            self.finish(id);
            let error = VfsError::from_io(&"lcmd-helper", error);
            self.send(id, &Response::Error(failed(&error)), &[]);
        }
    }

    fn finish(&self, id: u64) {
        lock(&self.running).remove(&id);
        self.idle.notify_all();
    }

    /// Cancels what still runs and waits for it (at most [`SHUTDOWN_WAIT`]), then
    /// closes the files lcmd left open.
    fn shut_down(&self) {
        let deadline = Instant::now() + SHUTDOWN_WAIT;
        let mut running = lock(&self.running);
        for token in running.values() {
            token.cancel();
        }
        while !running.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            running = self
                .idle
                .wait_timeout(running, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        drop(running);
        lock(&self.handles).open.clear();
    }

    /// Runs one request; the final response and its payload.
    fn handle(
        &self,
        id: u64,
        request: Request,
        payload: &[u8],
        cancel: &CancelToken,
    ) -> (Response, Vec<u8>) {
        match self.run(id, request, payload, cancel) {
            Ok(done) => done,
            Err(error) => (Response::Error(error), Vec::new()),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn run(
        &self,
        id: u64,
        request: Request,
        payload: &[u8],
        cancel: &CancelToken,
    ) -> Result<(Response, Vec<u8>), WireError> {
        let vfs = LocalVfs;
        let done = |result: Result<(), VfsError>| {
            result
                .map(|()| (Response::Done, Vec::new()))
                .map_err(|error| failed(&error))
        };
        // The error names the path lcmd asked for.
        let done_at = |place: &Place, result: Result<(), VfsError>| {
            done(result).map_err(|error| place.named(error))
        };
        match request {
            Request::Hello { .. } => Err(invalid("the handshake is done")),
            Request::Cancel { .. } => Err(invalid("cancel has no response")),
            Request::Info { path } => {
                let path = checked(&path)?;
                let info = match self.trust.target(&path) {
                    Ok(place) => vfs.info(&at(&place)),
                    // Described by its path: nothing is there to be followed.
                    Err(WireError::NotFound(_)) => vfs.info(&Location::Local(path)),
                    // lcmd then asks with the user's own rights.
                    Err(error) => return Err(error),
                };
                Ok((Response::Info(WireFsInfo::new(&info)), Vec::new()))
            }
            Request::ReadDir { path } => {
                let place = self.trust.folder(&checked(&path)?)?;
                let mut write_error = None;
                let result = vfs.read_dir(&at(&place), cancel, &mut |entries| {
                    for chunk in entries.chunks(ENTRIES_PER_MESSAGE) {
                        if write_error.is_some() {
                            return;
                        }
                        let batch = chunk.iter().map(WireEntry::new).collect();
                        if let Err(error) = self.write(id, &Response::Entries(batch), &[]) {
                            // lcmd is gone: stop listing.
                            cancel.cancel();
                            write_error = Some(error);
                        }
                    }
                });
                done_at(&place, result)
            }
            Request::Stat { path } => {
                let place = self.trust.entry(&checked(&path)?)?;
                let mut entry = vfs
                    .stat(&at(&place))
                    .map_err(|error| place.named(failed(&error)))?;
                place
                    .shown()
                    .file_name()
                    .unwrap_or_default()
                    .clone_into(&mut entry.name);
                Ok((Response::Entry(WireEntry::new(&entry)), Vec::new()))
            }
            Request::OpenRead { path } => {
                let path = checked(&path)?;
                let file = self.trust.source(&path)?;
                let handle = self.add_handle(Handle::Read(
                    path.display().to_string(),
                    Arc::new(Mutex::new(Box::new(io::BufReader::new(file)))),
                ))?;
                Ok((Response::Handle(handle), Vec::new()))
            }
            Request::OpenWrite { path } => {
                let path = checked(&path)?;
                let place = self.trust.file(&path)?;
                let file = open_write(place.path())
                    .map_err(|error| failed(&VfsError::from_io(&place.shown().display(), error)))?;
                let handle = self.add_handle(Handle::Write(
                    path.display().to_string(),
                    Arc::new(Mutex::new(Box::new(io::BufWriter::new(file)))),
                ))?;
                Ok((Response::Handle(handle), Vec::new()))
            }
            Request::OpenNew { path, mode } => {
                let path = checked(&path)?;
                let place = self.trust.place(&path, false)?;
                let file = create_new(place.path(), mode)
                    .map_err(|error| failed(&VfsError::from_io(&path.display(), error)))?;
                self.created.note_file(&file, None);
                let handle = self.add_handle(Handle::Write(
                    path.display().to_string(),
                    Arc::new(Mutex::new(Box::new(io::BufWriter::new(file)))),
                ))?;
                Ok((Response::Handle(handle), Vec::new()))
            }
            Request::Read { handle, len } => {
                let len = usize::try_from(len).unwrap_or(usize::MAX);
                if len > MAX_CHUNK {
                    return Err(invalid("the read is too large"));
                }
                let (path, reader) = self.reader(handle)?;
                let mut reader = lock(&reader);
                let mut data = Vec::with_capacity(len);
                (&mut **reader)
                    .take(len as u64)
                    .read_to_end(&mut data)
                    .map_err(|error| failed(&VfsError::from_io(&path, error)))?;
                Ok((Response::Data, data))
            }
            Request::Seek { handle, to } => {
                let (path, reader) = self.reader(handle)?;
                let position = lock(&reader)
                    .seek(to.into())
                    .map_err(|error| failed(&VfsError::from_io(&path, error)))?;
                Ok((Response::Position(position), Vec::new()))
            }
            Request::Write { handle } => {
                if payload.len() > MAX_CHUNK {
                    return Err(invalid("the write is too large"));
                }
                let (path, writer) = self.writer(handle)?;
                let result = lock(&writer).write_all(payload);
                done(result.map_err(|error| VfsError::from_io(&path, error)))
            }
            Request::Flush { handle } => {
                let (path, writer) = self.writer(handle)?;
                let result = lock(&writer).flush();
                done(result.map_err(|error| VfsError::from_io(&path, error)))
            }
            Request::Close { handle } => {
                let removed = lock(&self.handles).open.remove(&handle);
                match removed {
                    Some(Handle::Write(path, writer)) => {
                        let result = lock(&writer).flush();
                        done(result.map_err(|error| VfsError::from_io(&path, error)))
                    }
                    Some(Handle::Read(..)) => done(Ok(())),
                    None => Err(invalid("unknown handle")),
                }
            }
            Request::CreateDir { path } => {
                let place = self.trust.place(&checked(&path)?, true)?;
                done_at(&place, vfs.create_dir(&at(&place)))
            }
            Request::CreateNewDir { path, mode } => {
                let place = self.trust.place(&checked(&path)?, true)?;
                let made = vfs.create_new_dir(&at(&place), mode.map(|mode| mode & 0o7777));
                if made.is_ok() {
                    self.created.note_folder(place.path());
                }
                done_at(&place, made)
            }
            Request::CreateFile { path } => {
                let place = self.trust.place(&checked(&path)?, false)?;
                done_at(&place, vfs.create_file(&at(&place)))
            }
            Request::SetModified { path, modified } => {
                let place = self.trust.file(&checked(&path)?)?;
                let modified = modified
                    .to_system()
                    .ok_or_else(|| invalid("the time is out of range"))?;
                self.trust.set_attributes(&place, None, Some(modified))?;
                done(Ok(()))
            }
            Request::Remove { path, recursive } => {
                let place = self.trust.place(&checked(&path)?, false)?;
                done_at(&place, vfs.remove(&at(&place), recursive))
            }
            Request::RemoveTree {
                path,
                make_writable,
            } => {
                let place = self.trust.place(&checked(&path)?, false)?;
                let location = at(&place);
                // Read-only folders stop nobody but their owner; an administrator
                // removes them as they are, without asking or changing them first.
                if is_administrator() {
                    done_at(&place, vfs.remove(&location, true))
                } else {
                    let read_only = if make_writable {
                        ReadOnlyFolders::MakeWritable
                    } else {
                        ReadOnlyFolders::Ask
                    };
                    done_at(&place, vfs.remove_tree(&location, read_only, cancel))
                }
            }
            Request::Rename { from, to } => {
                let (from, to) = self.trust.places(&checked(&from)?, &checked(&to)?)?;
                let renamed = vfs.rename(&at(&from), &at(&to));
                done(renamed).map_err(|error| to.named(from.named(error)))
            }
            Request::RenameNew { from, to } => {
                let (from, to) = self.trust.places(&checked(&from)?, &checked(&to)?)?;
                let renamed = vfs.rename_new(&at(&from), &at(&to));
                done(renamed).map_err(|error| to.named(from.named(error)))
            }
            Request::CreateSymlink { path, target } => {
                let place = self.trust.place(&checked(&path)?, false)?;
                let target = target
                    .to_os()
                    .map(PathBuf::from)
                    .filter(|target| protocol::valid_target(target))
                    .ok_or_else(|| invalid("the link target is not valid"))?;
                let made = vfs.create_symlink(&at(&place), &target);
                if made.is_ok() {
                    self.created.note_link(place.path());
                }
                done_at(&place, made)
            }
            Request::HardLink { existing, link } => {
                let (existing, link) = self.trust.places(&checked(&existing)?, &checked(&link)?)?;
                let linked = vfs.hard_link(&at(&existing), &at(&link));
                done(linked).map_err(|error| link.named(existing.named(error)))
            }
            Request::SetPermissions { path, mode } => {
                let place = self.trust.file(&checked(&path)?)?;
                self.trust
                    .set_attributes(&place, Some(mode & 0o7777), None)?;
                done(Ok(()))
            }
            Request::SetEntryAttributes {
                path,
                mode,
                modified,
            } => {
                let place = self.trust.place(&checked(&path)?, false)?;
                let modified = modified
                    .map(|modified| {
                        modified
                            .to_system()
                            .ok_or_else(|| invalid("the time is out of range"))
                    })
                    .transpose()?;
                let mode = mode.map(|mode| mode & 0o7777);
                self.trust.set_attributes(&place, mode, modified)?;
                done(Ok(()))
            }
            Request::CopyFile {
                from,
                to,
                native,
                mode,
                free,
            } => {
                let from = checked(&from)?;
                let to = self.trust.place(&checked(&to)?, false)?;
                // Progress at most every `COPY_PROGRESS_INTERVAL`; a failed write
                // means lcmd is gone, which stops the copy.
                let mut last = Instant::now();
                let report = |copied: u64| {
                    if last.elapsed() < COPY_PROGRESS_INTERVAL {
                        return;
                    }
                    last = Instant::now();
                    if self.write(id, &Response::Copied(copied), &[]).is_err() {
                        cancel.cancel();
                    }
                };
                let input = self.trust.source(&from)?;
                let to = (&to, free);
                done(self.copy_file((&input, &from), to, native, mode, cancel, report))
            }
            Request::Give { path, owner, mode } => {
                let refused =
                    self.created
                        .give(&self.trust.place(&checked(&path)?, false)?, owner, mode)?;
                Ok((Response::Given(refused), Vec::new()))
            }
            Request::MakeDurable { paths } => {
                let mut written = HashSet::new();
                for path in checked_all(&paths)? {
                    if cancel.is_cancelled() {
                        return Err(failed(&VfsError::Cancelled));
                    }
                    let place = self.trust.place(&path, false)?;
                    durable::make_durable_in_helper(place.path(), place.shown(), &mut written)
                        .map_err(|error| failed(&VfsError::from_io(&path.display(), error)))?;
                }
                done(Ok(()))
            }
            Request::FindMount { path } => {
                let place = self.trust.place(&checked(&path)?, false)?;
                done_at(&place, crate::vfs::refuse_mounted(place.path(), cancel))
            }
            Request::CountAttributes { paths, recursion } => {
                let paths = checked_all(&paths)?;
                let count = self
                    .trust
                    .count(&paths, recursion, cancel)
                    .map_err(|error| failed(&error))?;
                Ok((Response::Count(count), Vec::new()))
            }
            Request::ChangeAttributes {
                paths,
                files,
                folders,
                recursion,
            } => {
                let paths = checked_all(&paths)?;
                let (Some(files), Some(folders)) = (files.to_change(), folders.to_change()) else {
                    return Err(invalid("the change is not valid"));
                };
                let mut progress = |path: &Path| {
                    if self
                        .write(id, &Response::Progress(WireName::from(path)), &[])
                        .is_err()
                    {
                        cancel.cancel();
                    }
                };
                let failures = self.trust.change(
                    &paths,
                    &NativeChange {
                        files: &files,
                        folders: &folders,
                        recursion,
                    },
                    cancel,
                    &mut progress,
                );
                if cancel.is_cancelled() {
                    return Err(failed(&VfsError::Cancelled));
                }
                let failures = failures
                    .iter()
                    .map(|failure| WireFailure {
                        path: WireName::from(failure.path.as_path()),
                        step: failure.step,
                        error: WireIoError::new(&failure.error),
                    })
                    .collect();
                Ok((Response::Failures(failures), Vec::new()))
            }
        }
    }

    fn add_handle(&self, handle: Handle) -> Result<u64, WireError> {
        let mut handles = lock(&self.handles);
        if handles.open.len() >= MAX_HANDLES {
            return Err(WireError::Busy);
        }
        handles.next = handles.next.wrapping_add(1);
        let id = handles.next;
        handles.open.insert(id, handle);
        Ok(id)
    }

    fn reader(&self, handle: u64) -> Result<(String, SharedReader), WireError> {
        match lock(&self.handles).open.get(&handle) {
            Some(Handle::Read(path, reader)) => Ok((path.clone(), Arc::clone(reader))),
            _ => Err(invalid("unknown read handle")),
        }
    }

    fn writer(&self, handle: u64) -> Result<(String, SharedWriter), WireError> {
        match lock(&self.handles).open.get(&handle) {
            Some(Handle::Write(path, writer)) => Ok((path.clone(), Arc::clone(writer))),
            _ => Err(invalid("unknown write handle")),
        }
    }

    /// Copies the regular file `from` to `to` through a temporary file next to it,
    /// keeping the modification time. What is at `to` is replaced; where the
    /// name is to be `free`, it is kept and the copy fails with "already exists".
    /// With `native`, the
    /// kernel copies the data (reflink, then `copy_file_range`); otherwise, or when
    /// the kernel cannot, a read/write loop. The new file is open to nobody
    /// whom `mode` closes it to.
    fn copy_file(
        &self,
        (input, from): (&File, &Path),
        (to, free): (&Place, bool),
        native: bool,
        mode: Option<u32>,
        cancel: &CancelToken,
        report: impl FnMut(u64),
    ) -> Result<(), VfsError> {
        let metadata = input
            .metadata()
            .map_err(|error| VfsError::from_io(&from.display(), error))?;
        if !metadata.is_file() {
            return Err(VfsError::Unsupported);
        }
        let (place, to) = (to, to.shown());
        let parent = place
            .path()
            .parent()
            .ok_or_else(|| VfsError::from_io(&to.display(), io::ErrorKind::InvalidInput.into()))?;
        let temp = parent.join(format!(
            ".lcmd-helper-{}-{}.part",
            std::process::id(),
            self.next_temp.fetch_add(1, Ordering::Relaxed)
        ));
        let output =
            create_new(&temp, mode).map_err(|error| VfsError::from_io(&to.display(), error))?;
        self.created.note_file(&output, Some(&metadata));
        let result = self
            .copy_data(input, &output, native, cancel, (from, to), report)
            .and_then(|()| {
                if let Ok(modified) = metadata.modified() {
                    output
                        .set_times(fs::FileTimes::new().set_modified(modified))
                        .map_err(|error| VfsError::from_io(&to.display(), error))?;
                }
                drop(output);
                if free {
                    return crate::fileops::ops::in_place::rename_new(&temp, place.path())
                        .map_err(|error| VfsError::from_io(&to.display(), error));
                }
                crate::fileops::ops::replacing::flush_before_replacing(&temp, place.path())
                    .and_then(|held| fs::rename(&temp, place.path()).map(|()| held.done()))
                    .map_err(|error| VfsError::from_io(&to.display(), error))
            });
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    fn copy_data(
        &self,
        input: &File,
        output: &File,
        native: bool,
        cancel: &CancelToken,
        (from, to): (&Path, &Path),
        report: impl FnMut(u64),
    ) -> Result<(), VfsError> {
        let check = || {
            if cancel.is_cancelled() {
                Err(VfsError::Cancelled)
            } else {
                Ok(())
            }
        };
        let report = std::cell::RefCell::new(report);
        if native {
            // The kernel copy reports deltas (negative when it falls back).
            let copied = std::cell::Cell::new(0u64);
            let advance = |delta: i64| {
                let total = if delta >= 0 {
                    copied.get().saturating_add(delta.unsigned_abs())
                } else {
                    copied.get().saturating_sub(delta.unsigned_abs())
                };
                copied.set(total);
                (report.borrow_mut())(total);
            };
            let hooks = native_copy::Hooks {
                check: &check,
                advance: &advance,
            };
            if native_copy::copy_data(input, output, &native_copy::Strategy::default(), &hooks)?
                .is_some()
            {
                return Ok(());
            }
            // The kernel could not copy (another file system without
            // `copy_file_range` support): looking for data and holes moved the
            // input to its end, so start the read/write loop from the beginning.
            let rewind = |mut file: &File, path: &Path| {
                file.seek(io::SeekFrom::Start(0))
                    .map(drop)
                    .map_err(|error| VfsError::from_io(&path.display(), error))
            };
            rewind(input, from)?;
            rewind(output, to)?;
        }
        let mut buffer = vec![0u8; self.tuning.copy_chunk.unwrap_or(MAX_CHUNK)];
        let (mut input, mut output) = (input, output);
        let mut copied = 0u64;
        loop {
            check()?;
            let count = match input.read(&mut buffer) {
                Ok(0) => return Ok(()),
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(VfsError::from_io(&from.display(), error)),
            };
            output
                .write_all(&buffer[..count])
                .map_err(|error| VfsError::from_io(&to.display(), error))?;
            copied = copied.saturating_add(count as u64);
            (report.borrow_mut())(copied);
            if let Some(delay) = self.tuning.copy_delay {
                std::thread::sleep(delay);
            }
        }
    }
}

/// Where the entry of `place` is for [`LocalVfs`].
fn at(place: &Place) -> Location {
    Location::Local(place.path().to_owned())
}

/// Opens the file `path` for writing as `Vfs::open_write` does, but never
/// through a link.
fn open_write(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed());
    }
    options.open(path)
}

/// Creates the file `path`, whose name must be free (also a link there is
/// refused), open to nobody whom `mode` closes it to.
fn create_new(path: &Path, mode: Option<u32>) -> io::Result<File> {
    let mut create = fs::OpenOptions::new();
    create.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::OpenOptionsExt;
        create.mode(crate::vfs::mode_while_written(mode));
    }
    #[cfg(not(unix))]
    let _ = mode;
    create.open(path)
}

/// The path of a request, or the refusal.
fn checked(path: &WireName) -> Result<PathBuf, WireError> {
    path.to_path()
        .ok_or_else(|| invalid("the path is not absolute or not valid"))
}

fn checked_all(paths: &[WireName]) -> Result<Vec<PathBuf>, WireError> {
    if paths.len() > MAX_PATHS {
        return Err(invalid("too many paths"));
    }
    paths.iter().map(checked).collect()
}

/// Whether the helper runs as root (where permission bits stop nothing).
fn is_administrator() -> bool {
    #[cfg(unix)]
    {
        nix::unistd::geteuid().is_root()
    }
    #[cfg(not(unix))]
    {
        false
    }
}
