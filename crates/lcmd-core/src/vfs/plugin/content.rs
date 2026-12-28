//! The contents of files of a plugin. What arrives is compared with what was
//! announced before anybody may take it for the whole file.
//!
//! How a file is read depends on the plugin: in parts ([`Ranged`]), as a stream
//! ([`Streamed`], which turns into a copy when somebody jumps around in it), or
//! whole into a private temporary file before the first byte is handed out
//! ([`Copy`]). The last is for plugins that write to a path, and for those with one
//! request at a time: a stream would keep all others waiting until its reader is
//! done, and a copy within one place would wait for itself.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use lcmd_plugin_host::Event;
use lcmd_plugin_host::protocol::filesystem::{
    Ability, Length, READ, ReadParams, WRITE, WriteParams,
};

use super::listing;
use super::request::{Open, Target};
use crate::VfsError;
use crate::i18n::gettext;
use crate::vfs::{CancelToken, ReadSeek};

/// The part of a file asked for after a jump, and the largest one, which reading
/// on leads to.
const FIRST_PART: u64 = 256 * 1024;
const LAST_PART: u64 = 4 * 1024 * 1024;
/// How much written data is collected before it is sent.
const CHUNK: usize = 64 * 1024;

fn to_io(error: VfsError) -> io::Error {
    match error {
        VfsError::Io { source, .. } => source,
        VfsError::NotFound(_) => io::ErrorKind::NotFound.into(),
        VfsError::PermissionDenied(_) => io::ErrorKind::PermissionDenied.into(),
        // Not `Interrupted`: readers try that again.
        other => io::Error::other(other),
    }
}

/// Opens a file for reading.
pub(super) fn open(
    target: &Target,
    cancel: &CancelToken,
) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
    let is_folder = || {
        target.io(io::Error::new(
            io::ErrorKind::IsADirectory,
            gettext("is a folder"),
        ))
    };
    if target.is_root() {
        return Err(is_folder());
    }
    let entry = listing::stat(target, cancel)?;
    if entry.folder {
        return Err(is_folder());
    }
    let size = entry.size.filter(|_| !entry.estimated);
    let direct = !target.spec.local_path;
    Ok(match size {
        Some(size) if direct && target.can(Ability::Ranges) => Box::new(Ranged {
            target: target.clone(),
            cancel: cancel.clone(),
            size,
            position: 0,
            part: Vec::new(),
            start: 0,
            length: FIRST_PART,
        }),
        _ if direct && !target.takes_turns() => Box::new(Streamed::open(target, size, cancel)?),
        _ => Box::new(Copy::make(target, size, cancel)?),
    })
}

/// Reads `length` bytes from `offset`, or all, into `out`; how many there were.
fn fetch(
    target: &Target,
    offset: u64,
    length: Option<u64>,
    cancel: &CancelToken,
    out: &mut dyn FnMut(&[u8]) -> Result<(), VfsError>,
) -> Result<u64, VfsError> {
    let params = ReadParams {
        place: target.params(),
        path: target.place.request_path(),
        offset,
        length,
        local_path: None,
    };
    let mut request = target.open(READ, &params, cancel)?;
    let mut count = Count {
        size: length,
        received: 0,
    };
    while let Some(event) = request.next_event()? {
        match event {
            Event::Data(bytes) => {
                count.add(target, &bytes)?;
                out(&bytes)?;
            }
            Event::Done(value) => {
                let reply: Length = target.parse(READ, value)?;
                if reply.length != count.received {
                    return Err(target.damaged("a file came with another length than stated"));
                }
            }
            Event::Partial(_) => return Err(target.broken("a partial result of filesystem.read")),
            Event::Progress(_) | Event::DataEnd => {}
        }
    }
    Ok(count.received)
}

/// Bytes that arrive, of `size` at most.
struct Count {
    size: Option<u64>,
    received: u64,
}

impl Count {
    fn add(&mut self, target: &Target, bytes: &[u8]) -> Result<(), VfsError> {
        self.received = self.received.saturating_add(bytes.len() as u64);
        if self.size.is_some_and(|size| self.received > size) {
            return Err(target.damaged("a file is longer than announced"));
        }
        Ok(())
    }
}

fn short(target: &Target) -> VfsError {
    target.damaged("a file is shorter than announced")
}

fn moved(position: SeekFrom, current: u64, size: u64) -> io::Result<u64> {
    match position {
        SeekFrom::Start(offset) => Some(offset),
        SeekFrom::End(delta) => size.checked_add_signed(delta),
        SeekFrom::Current(delta) => current.checked_add_signed(delta),
    }
    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))
}

/// A file read in parts, each of which arrives whole before it is used.
struct Ranged {
    target: Target,
    cancel: CancelToken,
    size: u64,
    position: u64,
    part: Vec<u8>,
    /// Where `part` is in the file.
    start: u64,
    /// The length of the next part, when reading goes on after this one.
    length: u64,
}

impl Ranged {
    fn end(&self) -> u64 {
        self.start + self.part.len() as u64
    }

    fn fill(&mut self) -> Result<(), VfsError> {
        if self.position != self.end() {
            self.length = FIRST_PART;
        }
        let wanted = self.length.min(self.size - self.position);
        let mut part = std::mem::take(&mut self.part);
        part.clear();
        let position = self.position;
        let got = fetch(
            &self.target,
            position,
            Some(wanted),
            &self.cancel,
            &mut |bytes| {
                part.extend_from_slice(bytes);
                Ok(())
            },
        )?;
        if got < wanted {
            return Err(short(&self.target));
        }
        self.part = part;
        self.start = position;
        self.length = (self.length * 2).min(LAST_PART);
        Ok(())
    }
}

impl Read for Ranged {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.size {
            return Ok(0);
        }
        if !(self.start..self.end()).contains(&self.position) {
            self.fill().map_err(to_io)?;
        }
        let at = usize::try_from(self.position - self.start).map_err(io::Error::other)?;
        let rest = &self.part[at..];
        let count = rest.len().min(buffer.len());
        buffer[..count].copy_from_slice(&rest[..count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for Ranged {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.position = moved(position, self.position, self.size)?;
        Ok(self.position)
    }
}

/// A private temporary copy of a file, deleted when dropped.
struct Copy {
    // Closed before its folder is deleted.
    file: File,
    size: u64,
    _folder: Option<Box<dyn Send>>,
}

impl Copy {
    fn make(target: &Target, size: Option<u64>, cancel: &CancelToken) -> Result<Self, VfsError> {
        let limit = target.shared.copy_limit();
        let too_large = || {
            target.io(io::Error::new(
                io::ErrorKind::FileTooLarge,
                gettext("the file is too large for a temporary copy"),
            ))
        };
        if let (Some(size), Some(limit)) = (size, limit)
            && size > limit
        {
            return Err(too_large());
        }
        let copy = if target.spec.local_path {
            Self::through_path(target, size, cancel)?
        } else {
            has_room(target, &std::env::temp_dir(), size)?;
            let mut file = lcmd_vfs::temp::unnamed().map_err(|error| target.io(error))?;
            let mut copied = 0_u64;
            let got = fetch(target, 0, None, cancel, &mut |bytes| {
                copied += bytes.len() as u64;
                if limit.is_some_and(|limit| copied > limit) {
                    return Err(too_large());
                }
                if size.is_some_and(|size| copied > size) {
                    return Err(target.damaged("a file is longer than announced"));
                }
                file.write_all(bytes).map_err(|error| target.io(error))
            })?;
            Self {
                file,
                size: got,
                _folder: None,
            }
        };
        if limit.is_some_and(|limit| copy.size > limit) {
            return Err(too_large());
        }
        match size {
            Some(size) if copy.size < size => return Err(short(target)),
            Some(size) if copy.size > size => {
                return Err(target.damaged("a file is longer than announced"));
            }
            _ => {}
        }
        let mut copy = copy;
        copy.file
            .seek(SeekFrom::Start(0))
            .map_err(|error| target.io(error))?;
        Ok(copy)
    }

    /// The plugin writes the file itself.
    fn through_path(
        target: &Target,
        size: Option<u64>,
        cancel: &CancelToken,
    ) -> Result<Self, VfsError> {
        let folder =
            lcmd_vfs::temp::shared_dir("lcmd-plugin-").map_err(|error| target.io(error))?;
        has_room(target, folder.path(), size)?;
        let (path, text) = file_in(folder.path()).map_err(|error| target.io(error))?;
        let params = ReadParams {
            place: target.params(),
            path: target.place.request_path(),
            offset: 0,
            length: None,
            local_path: Some(text),
        };
        let result = target.call(READ, &params, cancel)?;
        let reply: Length = target.parse(READ, result)?;
        // Not through a link, which would not be the plugin's to give.
        let is_file = std::fs::symlink_metadata(&path).is_ok_and(|found| found.is_file());
        if !is_file {
            return Err(target.broken("no file at the path of filesystem.read"));
        }
        let file = File::open(&path).map_err(|error| target.io(error))?;
        let found = file.metadata().map_err(|error| target.io(error))?.len();
        if found != reply.length {
            return Err(target.damaged("a file came with another length than stated"));
        }
        Ok(Self {
            file,
            size: found,
            _folder: Some(Box::new(folder)),
        })
    }
}

/// The path of the only file in a temporary folder, also as text.
fn file_in(folder: &Path) -> io::Result<(PathBuf, String)> {
    let path = folder.join("file");
    let text = path.to_str().map(str::to_owned).ok_or_else(|| {
        io::Error::other("the folder for temporary files has a name that is not Unicode")
    })?;
    Ok((path, text))
}

fn has_room(target: &Target, folder: &Path, size: Option<u64>) -> Result<(), VfsError> {
    let free = target
        .shared
        .options
        .free_space
        .as_ref()
        .and_then(|free_space| free_space(folder));
    match (size, free) {
        (Some(size), Some(free)) if free < size => Err(target.io(io::Error::new(
            io::ErrorKind::StorageFull,
            gettext("there is no room for a temporary copy of the file"),
        ))),
        _ => Ok(()),
    }
}

impl Read for Copy {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.file.read(buffer)
    }
}

impl Seek for Copy {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

/// A file as it comes, one chunk ahead: the chunk that completes it is only
/// handed out once the plugin has said that this is all.
struct Streamed {
    target: Target,
    cancel: CancelToken,
    size: Option<u64>,
    /// `None` after the end, and after an error.
    request: Option<Open>,
    complete: bool,
    received: u64,
    chunk: Vec<u8>,
    /// Where `chunk` is in the file.
    start: u64,
    position: u64,
    /// Made when somebody jumped.
    copy: Option<Copy>,
}

impl Streamed {
    fn open(target: &Target, size: Option<u64>, cancel: &CancelToken) -> Result<Self, VfsError> {
        let params = ReadParams {
            place: target.params(),
            path: target.place.request_path(),
            offset: 0,
            length: None,
            local_path: None,
        };
        let mut stream = Self {
            target: target.clone(),
            cancel: cancel.clone(),
            size,
            request: Some(target.open(READ, &params, cancel)?),
            complete: false,
            received: 0,
            chunk: Vec::new(),
            start: 0,
            position: 0,
            copy: None,
        };
        // So that opening fails when the file cannot be read at all.
        stream.advance()?;
        Ok(stream)
    }

    /// Goes on to the next chunk; an empty one at the end.
    fn advance(&mut self) -> Result<(), VfsError> {
        self.start += self.chunk.len() as u64;
        self.chunk = Vec::new();
        if self.complete {
            return Ok(());
        }
        let Some(mut request) = self.request.take() else {
            return Err(self.target.io(io::Error::other(gettext(
                "an earlier read of the file failed",
            ))));
        };
        let mut last = Vec::new();
        while let Some(event) = request.next_event()? {
            match event {
                Event::Data(bytes) => {
                    let mut count = Count {
                        size: self.size,
                        received: self.received,
                    };
                    count.add(&self.target, &bytes)?;
                    self.received = count.received;
                    if self.size != Some(self.received) {
                        self.chunk = bytes;
                        self.request = Some(request);
                        return Ok(());
                    }
                    last = bytes;
                }
                Event::Done(value) => {
                    let reply: Length = self.target.parse(READ, value)?;
                    if reply.length != self.received {
                        return Err(self
                            .target
                            .damaged("a file came with another length than stated"));
                    }
                    if self.size.is_some_and(|size| self.received < size) {
                        return Err(short(&self.target));
                    }
                }
                Event::Partial(_) => {
                    return Err(self.target.broken("a partial result of filesystem.read"));
                }
                Event::Progress(_) | Event::DataEnd => {}
            }
        }
        self.complete = true;
        self.chunk = last;
        Ok(())
    }

    fn copy(&mut self) -> io::Result<&mut Copy> {
        if self.copy.is_none() {
            self.request = None;
            let mut copy = Copy::make(&self.target, self.size, &self.cancel).map_err(to_io)?;
            copy.seek(SeekFrom::Start(self.position))?;
            self.copy = Some(copy);
        }
        self.copy
            .as_mut()
            .ok_or_else(|| io::Error::other("no temporary copy"))
    }
}

impl Read for Streamed {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty()
            || self
                .size
                .is_some_and(|size| self.position >= size && size > 0)
        {
            // The last chunk was handed out only after everything was right.
            return Ok(0);
        }
        let end = self.start + self.chunk.len() as u64;
        if self.copy.is_some() || !(self.start..=end).contains(&self.position) {
            let count = self.copy()?.read(buffer)?;
            self.position += count as u64;
            return Ok(count);
        }
        if self.position == end {
            self.advance().map_err(to_io)?;
        }
        let at = usize::try_from(self.position - self.start).map_err(io::Error::other)?;
        let rest = &self.chunk[at..];
        let count = rest.len().min(buffer.len());
        buffer[..count].copy_from_slice(&rest[..count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for Streamed {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let size = match (position, self.size) {
            (SeekFrom::End(_), None) => self.copy()?.size,
            (_, size) => size.unwrap_or(0),
        };
        self.position = moved(position, self.position, size)?;
        if let Some(copy) = &mut self.copy {
            copy.seek(SeekFrom::Start(self.position))?;
        }
        Ok(self.position)
    }
}

/// Opens a file for writing: from the start, or (`offset`) after that many bytes
/// which stay. The flush completes it.
pub(super) fn create(
    target: &Target,
    offset: Option<u64>,
    cancel: &CancelToken,
) -> Result<Box<dyn Write + Send>, VfsError> {
    if target.is_root() {
        return Err(VfsError::Unsupported);
    }
    let to = if target.spec.local_path || target.takes_turns() {
        To::File(Staged::new(target)?)
    } else {
        let params = write_params(target, offset);
        To::Plugin(Box::new(target.open(WRITE, &params, cancel)?))
    };
    Ok(Box::new(Writer {
        target: target.clone(),
        cancel: cancel.clone(),
        offset,
        buffer: Vec::with_capacity(CHUNK),
        written: 0,
        state: State::Open(to),
    }))
}

/// Creates an empty file; the name must be free.
pub(super) fn create_new(target: &Target) -> Result<(), VfsError> {
    let mut params = write_params(target, None);
    params.new = true;
    if target.spec.local_path {
        let staged = Staged::new(target)?;
        return staged.send(target, params, 0, &CancelToken::default());
    }
    params.size = Some(0);
    let request = target.open(WRITE, &params, &CancelToken::default())?;
    finish(target, request, 0)
}

fn write_params(target: &Target, offset: Option<u64>) -> WriteParams {
    WriteParams {
        place: target.params(),
        path: target.place.request_path(),
        offset,
        new: false,
        size: None,
        local_path: None,
    }
}

/// Ends the input and waits until the plugin has stored it.
fn finish(target: &Target, mut request: Open, written: u64) -> Result<(), VfsError> {
    request.finish_input()?;
    stored(target, request, written)
}

fn stored(target: &Target, request: Open, written: u64) -> Result<(), VfsError> {
    let reply: Length = target.parse(WRITE, request.result()?)?;
    if reply.length == written {
        Ok(())
    } else {
        Err(target.damaged("a file was stored with another length than it was sent with"))
    }
}

/// A file collected before the plugin gets it.
struct Staged {
    file: File,
    /// Only when the plugin gets the path.
    path: Option<(PathBuf, String)>,
    // Deleted after the file was closed.
    _folder: Option<Box<dyn Send>>,
}

impl Staged {
    fn new(target: &Target) -> Result<Self, VfsError> {
        let make = || -> io::Result<Self> {
            if !target.spec.local_path {
                return Ok(Self {
                    file: lcmd_vfs::temp::unnamed()?,
                    path: None,
                    _folder: None,
                });
            }
            let folder = lcmd_vfs::temp::shared_dir("lcmd-plugin-")?;
            let path = file_in(folder.path())?;
            Ok(Self {
                file: File::create_new(&path.0)?,
                path: Some(path),
                _folder: Some(Box::new(folder)),
            })
        };
        make().map_err(|error| target.io(error))
    }

    fn send(
        self,
        target: &Target,
        mut params: WriteParams,
        written: u64,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        let Self {
            mut file,
            path,
            _folder,
        } = self;
        params.size = Some(written);
        if let Some((_, text)) = path {
            drop(file);
            params.local_path = Some(text);
            return stored(target, target.open(WRITE, &params, cancel)?, written);
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|error| target.io(error))?;
        let mut request = target.open(WRITE, &params, cancel)?;
        let mut buffer = vec![0; CHUNK];
        let mut sent = 0;
        while sent < written && !request.is_answered() {
            let count = file.read(&mut buffer).map_err(|error| target.io(error))?;
            if count == 0 {
                return Err(short(target));
            }
            request.send(&buffer[..count])?;
            sent += count as u64;
        }
        finish(target, request, written)
    }
}

enum To {
    Plugin(Box<Open>),
    File(Staged),
}

enum State {
    Open(To),
    Committed,
    Failed,
}

/// Dropped without a flush, it cancels the request: the plugin does not store the
/// file, or only a part under the temporary name the jobs use.
struct Writer {
    target: Target,
    cancel: CancelToken,
    offset: Option<u64>,
    buffer: Vec<u8>,
    written: u64,
    state: State,
}

impl Writer {
    fn send_buffer(&mut self) -> Result<(), VfsError> {
        match &mut self.state {
            State::Open(To::File(staged)) => staged
                .file
                .write_all(&self.buffer)
                .map_err(|error| self.target.io(error))?,
            State::Open(To::Plugin(request)) => {
                if request.is_answered() {
                    // An error, normally.
                    while let Some(event) = request.next_event()? {
                        if matches!(event, Event::Done(_)) {
                            break;
                        }
                    }
                    return Err(self
                        .target
                        .broken("filesystem.write was answered before all of the file was sent"));
                }
                request.send(&self.buffer)?;
            }
            State::Committed | State::Failed => {
                return Err(self.target.io(io::Error::other(gettext(
                    "the file was already closed; it cannot be written to again",
                ))));
            }
        }
        self.written += self.buffer.len() as u64;
        self.buffer.clear();
        Ok(())
    }

    fn commit(&mut self) -> Result<(), VfsError> {
        if !self.buffer.is_empty() {
            self.send_buffer()?;
        }
        match std::mem::replace(&mut self.state, State::Failed) {
            State::Open(To::Plugin(request)) => finish(&self.target, *request, self.written)?,
            State::Open(To::File(staged)) => {
                let params = write_params(&self.target, self.offset);
                staged.send(&self.target, params, self.written, &self.cancel)?;
            }
            State::Committed => {}
            State::Failed => {
                return Err(self.target.io(io::Error::other(gettext(
                    "an earlier write of the file failed",
                ))));
            }
        }
        self.state = State::Committed;
        Ok(())
    }

    fn failed(&mut self, error: VfsError) -> io::Error {
        self.state = State::Failed;
        self.buffer.clear();
        to_io(error)
    }
}

impl Write for Writer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if !matches!(self.state, State::Open(_)) || self.buffer.len() + data.len() >= CHUNK {
            self.send_buffer().map_err(|error| self.failed(error))?;
        }
        let count = data.len().min(CHUNK);
        self.buffer.extend_from_slice(&data[..count]);
        Ok(count)
    }

    /// Completes the file, once; later ones do nothing.
    fn flush(&mut self) -> io::Result<()> {
        self.commit().map_err(|error| self.failed(error))
    }
}
