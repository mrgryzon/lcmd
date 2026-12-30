//! Many members of an archive from one run of the tool that reads it.
//!
//! In a solid archive the data of a member can only be decoded after that of
//! all before it, so running the tool once per member costs the square of the
//! work. Told to print everything, 7-Zip and `unrar` print the data of all
//! files one after the other in the order they list them, without a name
//! between them. [`ToolPass`] splits that by the listed sizes.
//!
//! The tool writes nothing to the disk this way, so names it could not be
//! trusted with do no harm. What is printed is untrusted all the same: no
//! member gets more than its listed size, its CRC-32 has to be the listed one
//! (the split would be wrong otherwise), and the last file in the archive is
//! complete only when the output ends there and the tool reports success. The
//! end of a member that fails any of this is never returned.
//!
//! A job that reads the members in an order of its own
//! ([`ToolPasses::start_keeping`]) gets the same from a solid archive: what it
//! wants of the printed data is kept in an unnamed temporary file, up to a
//! limit, so that the tool never has to go back. What did not fit is read
//! alone.
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use tempfile::SpooledTempFile;

use super::tool::ToolStream;
use crate::Password;
use crate::vfs::CancelToken;

/// The most data kept in the temporary folder for one job.
const KEPT_BYTES: u64 = 1 << 30;
/// The most data kept in memory: all of it for encrypted files, whose data is
/// not to be written to the temporary folder.
const KEPT_IN_MEMORY: u64 = 64 << 20;

/// A file of the archive, in the order the tool listed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PassFile {
    pub(crate) size: u64,
    pub(crate) crc32: Option<u32>,
    pub(crate) encrypted: bool,
}

/// The files of an archive and the passes over it under way: what a format
/// keeps with its index.
#[derive(Default)]
pub(crate) struct ToolPasses {
    files: Arc<[PassFile]>,
    /// Files share compressed blocks: the data of one is decoded after that
    /// of others.
    solid: bool,
    active: Mutex<Vec<Weak<ToolPass>>>,
}

impl ToolPasses {
    pub(crate) fn new(files: Vec<PassFile>) -> Self {
        Self {
            files: files.into(),
            solid: false,
            active: Mutex::default(),
        }
    }

    /// Says whether the archive is solid.
    pub(crate) fn solid(mut self, solid: bool) -> Self {
        self.solid = solid;
        self
    }

    /// Whether any file is encrypted.
    pub(crate) fn encrypted(&self) -> bool {
        self.files.iter().any(|file| file.encrypted)
    }

    /// A pass for reading the files at `places` with `cancel`, one after the
    /// other in the order of the archive. `None` when it would decode more
    /// than it saves (most of the data is not wanted), and for a file without
    /// a CRC-32, which could not be told from another.
    pub(crate) fn start(
        &self,
        places: impl IntoIterator<Item = u64>,
        cancel: &CancelToken,
    ) -> Option<Arc<ToolPass>> {
        let (mut wanted, mut bytes) = (Vec::new(), 0_u64);
        for place in places {
            let (place, file) = self.wanted(place)?;
            wanted.push(place);
            bytes = bytes.saturating_add(file.size);
        }
        if bytes < total(&self.files) / 2 {
            return None;
        }
        Some(self.add(None, cancel))
    }

    /// A pass for reading the files at `places` with `cancel` in any order.
    /// `None` unless the archive is solid and two or more of the files have
    /// data: else reading each alone costs no more.
    pub(crate) fn start_keeping(
        &self,
        places: impl IntoIterator<Item = u64>,
        cancel: &CancelToken,
    ) -> Option<Arc<ToolPass>> {
        if !self.solid {
            return None;
        }
        let (mut wanted, mut with_data, mut encrypted) = (HashSet::new(), 0_usize, false);
        for place in places {
            let (place, file) = self.wanted(place)?;
            wanted.insert(place);
            with_data += usize::from(file.size > 0);
            encrypted |= file.encrypted;
        }
        if with_data < 2 {
            return None;
        }
        Some(self.add(Some(Kept::new(wanted, encrypted)), cancel))
    }

    /// The file at `place`, unless it is one that could not be checked.
    fn wanted(&self, place: u64) -> Option<(usize, PassFile)> {
        let place = usize::try_from(place).ok()?;
        let file = *self.files.get(place)?;
        (file.size == 0 || file.crc32.is_some()).then_some((place, file))
    }

    fn add(&self, kept: Option<Kept>, cancel: &CancelToken) -> Arc<ToolPass> {
        let pass = Arc::new(ToolPass {
            files: self.files.clone(),
            cancel: cancel.clone(),
            running: Mutex::default(),
            kept: kept.map(Mutex::new),
        });
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        active.retain(|pass| pass.strong_count() > 0);
        active.push(Arc::downgrade(&pass));
        pass
    }

    /// The pass that reads for the work `cancel` cancels.
    pub(crate) fn find(&self, cancel: &CancelToken) -> Option<Arc<ToolPass>> {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(Weak::upgrade)
            .find(|pass| pass.cancel.is_same(cancel))
    }
}

/// One run of the tool over the archive, for files read in its order.
pub(crate) struct ToolPass {
    files: Arc<[PassFile]>,
    cancel: CancelToken,
    /// `None` before the first file, while one is read, and after a failure or
    /// a file left half read: the next one starts the tool again.
    running: Mutex<Option<Running>>,
    /// The data kept for reading out of order, for a pass that does.
    kept: Option<Mutex<Kept>>,
}

/// Where [`Kept`] puts the data: a [`SpooledTempFile`].
trait Store: Read + Write + Seek + Send {}

impl<T: Read + Write + Seek + Send> Store for T {}

/// Data of wanted files the tool has printed.
struct Kept {
    wanted: HashSet<usize>,
    data: Box<dyn Store>,
    /// Where each file that is complete and checked lies in `data`.
    complete: HashMap<usize, u64>,
    end: u64,
    limit: u64,
}

impl Kept {
    fn new(wanted: HashSet<usize>, encrypted: bool) -> Self {
        let (in_memory, limit) = if encrypted {
            (KEPT_IN_MEMORY, KEPT_IN_MEMORY)
        } else {
            (8 << 20, temporary_room().min(KEPT_BYTES))
        };
        Self {
            wanted,
            // Never written to disk while the limit is not above this size.
            data: Box::new(SpooledTempFile::new(
                usize::try_from(in_memory).unwrap_or(usize::MAX),
            )),
            complete: HashMap::new(),
            end: 0,
            limit,
        }
    }

    /// Room for the file at `place`, if it is wanted, not kept yet and fits.
    fn reserve(&mut self, place: usize, size: u64) -> Option<u64> {
        let fits = self
            .end
            .checked_add(size)
            .filter(|end| *end <= self.limit)?;
        if !self.wanted.contains(&place) || self.complete.contains_key(&place) {
            return None;
        }
        Some(std::mem::replace(&mut self.end, fits))
    }

    /// Writes `bytes` at `offset`. A failure (the folder is full) ends the
    /// keeping of further files.
    fn write(&mut self, offset: u64, bytes: &[u8]) -> bool {
        let written = self
            .data
            .seek(SeekFrom::Start(offset))
            .and_then(|_| self.data.write_all(bytes));
        if written.is_err() {
            self.limit = 0;
        }
        written.is_ok()
    }
}

/// Half of what is free in the temporary folder.
#[cfg(target_os = "linux")]
fn temporary_room() -> u64 {
    rustix::fs::statvfs(std::env::temp_dir()).map_or(KEPT_BYTES, |info| {
        info.f_bavail.saturating_mul(info.f_frsize) / 2
    })
}

#[cfg(not(target_os = "linux"))]
fn temporary_room() -> u64 {
    KEPT_BYTES
}

/// The file being printed, on its way into [`Kept`].
struct Keeping {
    place: usize,
    offset: u64,
    written: u64,
}

struct Running {
    output: Box<dyn Read + Send>,
    /// The file whose data the tool prints next.
    next: usize,
    password: Option<Password>,
}

impl ToolPass {
    /// The data of the file at `place`; `start` runs the tool for the whole
    /// archive. `None` when the tool is past the file already and its data was
    /// not kept: it has to be read alone.
    pub(crate) fn open<E>(
        self: &Arc<Self>,
        place: u64,
        password: Option<&Password>,
        start: impl FnOnce() -> Result<ToolStream, E>,
    ) -> Result<Option<PassReader>, E>
    where
        E: From<io::Error>,
    {
        self.open_output(place, password, || {
            start().map(|output| Box::new(output) as Box<dyn Read + Send>)
        })
    }

    fn open_output<E>(
        self: &Arc<Self>,
        place: u64,
        password: Option<&Password>,
        start: impl FnOnce() -> Result<Box<dyn Read + Send>, E>,
    ) -> Result<Option<PassReader>, E>
    where
        E: From<io::Error>,
    {
        let Some((place, file)) = usize::try_from(place)
            .ok()
            .and_then(|place| Some((place, *self.files.get(place)?)))
        else {
            return Ok(None);
        };
        if let Some(kept) = &self.kept {
            let kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
            let offset = if file.size == 0 && kept.wanted.contains(&place) {
                Some(0)
            } else {
                kept.complete.get(&place).copied()
            };
            if let Some(offset) = offset {
                return Ok(Some(PassReader::Kept {
                    pass: self.clone(),
                    offset,
                    remaining: file.size,
                }));
            }
        }
        let mut slot = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = slot
            .take()
            .filter(|running| running.password.as_ref() == password);
        let mut running = match kept {
            Some(running) if running.next > place => {
                *slot = Some(running);
                return Ok(None);
            }
            Some(running) => running,
            None => Running {
                output: start()?,
                next: 0,
                password: password.cloned(),
            },
        };
        drop(slot);
        while running.next < place {
            self.skip(&mut running)?;
        }
        Ok(Some(PassReader::Printed(Printed {
            pass: self.clone(),
            keeping: self.keep(place, file.size),
            running: Some(running),
            file,
            remaining: file.size,
            hasher: crc32fast::Hasher::new(),
        })))
    }

    /// Takes the next file the tool prints, which nobody reads now, and keeps
    /// it if it is wanted.
    fn skip(&self, running: &mut Running) -> io::Result<()> {
        let place = running.next;
        let file = self.files[place];
        // The last data of the archive is only known to be complete once the
        // tool has ended: not kept.
        let mut keeping = if self.files[place + 1..].iter().any(|file| file.size > 0) {
            self.keep(place, file.size)
        } else {
            None
        };
        let mut hasher = crc32fast::Hasher::new();
        let mut buffer = vec![0; 64 * 1024];
        let mut left = file.size;
        while left > 0 {
            // A wanted file may be far behind.
            if self.cancel.is_cancelled() {
                return Err(io::Error::other(crate::i18n::gettext(
                    "archive read cancelled",
                )));
            }
            let wanted = buffer
                .len()
                .min(usize::try_from(left).unwrap_or(usize::MAX));
            let count = match running.output.read(&mut buffer[..wanted]) {
                Ok(0) => return Err(cut_short()),
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            left -= count as u64;
            if keeping.is_some() {
                hasher.update(&buffer[..count]);
                self.store(&mut keeping, &buffer[..count]);
            }
        }
        if file.crc32 == Some(hasher.finalize()) {
            self.complete(keeping);
        }
        running.next += 1;
        Ok(())
    }

    fn keep(&self, place: usize, size: u64) -> Option<Keeping> {
        let mut kept = self
            .kept
            .as_ref()?
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let offset = kept.reserve(place, size)?;
        Some(Keeping {
            place,
            offset,
            written: 0,
        })
    }

    fn store(&self, keeping: &mut Option<Keeping>, bytes: &[u8]) {
        let (Some(file), Some(kept)) = (keeping.as_mut(), &self.kept) else {
            return;
        };
        let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.write(file.offset + file.written, bytes) {
            file.written += bytes.len() as u64;
        } else {
            *keeping = None;
        }
    }

    /// Offers a file that was written whole and checked to later reads.
    fn complete(&self, keeping: Option<Keeping>) {
        if let (Some(file), Some(kept)) = (keeping, &self.kept) {
            kept.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .complete
                .insert(file.place, file.offset);
        }
    }
}

/// The data of one file of a [`ToolPass`].
pub(crate) enum PassReader {
    /// As the tool prints it.
    Printed(Printed),
    /// From what was kept of the output.
    Kept {
        pass: Arc<ToolPass>,
        offset: u64,
        remaining: u64,
    },
}

/// The file the tool prints now.
pub(crate) struct Printed {
    pass: Arc<ToolPass>,
    keeping: Option<Keeping>,
    /// `None` once the file was read to its end, or failed.
    running: Option<Running>,
    file: PassFile,
    remaining: u64,
    hasher: crc32fast::Hasher,
}

impl Printed {
    /// After the last byte: checks the file, and leaves the tool to the next.
    fn finish(&mut self) -> io::Result<()> {
        let Some(mut running) = self.running.take() else {
            return Ok(());
        };
        if self.file.size > 0
            && self
                .file
                .crc32
                .is_some_and(|crc32| crc32 != self.hasher.clone().finalize())
        {
            // The tool may say why, such as a wrong password, but only at its end.
            let left = total(&self.pass.files[running.next..]);
            io::copy(&mut running.output.take(left), &mut io::sink())?;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                crate::i18n::gettext("archive member CRC mismatch"),
            ));
        }
        running.next += 1;
        if self.pass.files[running.next..]
            .iter()
            .all(|file| file.size == 0)
        {
            // Nothing comes any more, and the tool says whether all was well.
            if running.output.read(&mut [0])? != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    crate::i18n::gettext("the archive tool produced more data than it listed"),
                ));
            }
        }
        // Only now: the last data is complete when the output ends with it.
        self.pass.complete(self.keeping.take());
        *self
            .pass
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(running);
        Ok(())
    }
}

impl Read for PassReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Printed(printed) => printed.read(buffer),
            Self::Kept {
                pass,
                offset,
                remaining,
            } => {
                let Some(kept) = &pass.kept else {
                    return Ok(0);
                };
                let wanted = buffer
                    .len()
                    .min(usize::try_from(*remaining).unwrap_or(usize::MAX));
                if wanted == 0 {
                    return Ok(0);
                }
                let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                kept.data.seek(SeekFrom::Start(*offset))?;
                let count = kept.data.read(&mut buffer[..wanted])?;
                if count == 0 {
                    return Err(cut_short());
                }
                *offset += count as u64;
                *remaining -= count as u64;
                Ok(count)
            }
        }
    }
}

impl Read for Printed {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            self.finish()?;
            return Ok(0);
        }
        let Some(running) = &mut self.running else {
            // Failed before.
            return Err(cut_short());
        };
        let wanted = buffer
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        let count = match running.output.read(&mut buffer[..wanted]) {
            Ok(0) => {
                self.running = None;
                return Err(cut_short());
            }
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
            Err(error) => {
                self.running = None;
                return Err(error);
            }
        };
        self.hasher.update(&buffer[..count]);
        self.pass.store(&mut self.keeping, &buffer[..count]);
        self.remaining -= count as u64;
        if self.remaining == 0
            && let Err(error) = self.finish()
        {
            // The last bytes are not given out.
            self.remaining = 1;
            return Err(error);
        }
        Ok(count)
    }
}

fn total(files: &[PassFile]) -> u64 {
    files
        .iter()
        .fold(0, |total, file| file.size.saturating_add(total))
}

fn cut_short() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        crate::i18n::gettext("the archive tool produced less data than it listed"),
    )
}

#[cfg(test)]
#[path = "tool_pass_tests.rs"]
mod tests;
