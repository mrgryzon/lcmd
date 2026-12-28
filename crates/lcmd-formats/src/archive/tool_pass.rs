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
use std::io::{self, Read};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use super::tool::ToolStream;
use crate::Password;
use crate::vfs::CancelToken;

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
    active: Mutex<Vec<Weak<ToolPass>>>,
}

impl ToolPasses {
    pub(crate) fn new(files: Vec<PassFile>) -> Self {
        Self {
            files: files.into(),
            active: Mutex::default(),
        }
    }

    /// Whether any file is encrypted.
    pub(crate) fn encrypted(&self) -> bool {
        self.files.iter().any(|file| file.encrypted)
    }

    /// A pass for reading the files at `places` with `cancel`. `None` when it
    /// would decode more than it saves (most of the data is not wanted), and
    /// for a file without a CRC-32, which could not be told from another.
    pub(crate) fn start(
        &self,
        places: impl IntoIterator<Item = u64>,
        cancel: &CancelToken,
    ) -> Option<Arc<ToolPass>> {
        let mut wanted = 0_u64;
        for place in places {
            let file = self.files.get(usize::try_from(place).ok()?)?;
            if file.size > 0 && file.crc32.is_none() {
                return None;
            }
            wanted = wanted.saturating_add(file.size);
        }
        if wanted < total(&self.files) / 2 {
            return None;
        }
        let pass = Arc::new(ToolPass {
            files: self.files.clone(),
            cancel: cancel.clone(),
            running: Mutex::default(),
        });
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        active.retain(|pass| pass.strong_count() > 0);
        active.push(Arc::downgrade(&pass));
        Some(pass)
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
}

struct Running {
    output: Box<dyn Read + Send>,
    /// The file whose data the tool prints next.
    next: usize,
    password: Option<Password>,
}

impl ToolPass {
    /// The data of the file at `place`; `start` runs the tool for the whole
    /// archive. `None` when the tool is past the file already: it has to be read
    /// alone.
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
        let skipped = total(&self.files[running.next..place]);
        if io::copy(&mut (&mut running.output).take(skipped), &mut io::sink())? != skipped {
            return Err(cut_short().into());
        }
        running.next = place;
        Ok(Some(PassReader {
            pass: self.clone(),
            running: Some(running),
            file,
            remaining: file.size,
            hasher: crc32fast::Hasher::new(),
        }))
    }
}

/// The data of one file of a [`ToolPass`].
pub(crate) struct PassReader {
    pass: Arc<ToolPass>,
    /// `None` once the file was read to its end, or failed.
    running: Option<Running>,
    file: PassFile,
    remaining: u64,
    hasher: crc32fast::Hasher,
}

impl PassReader {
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
