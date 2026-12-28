use std::fs::{self};
use std::io::{self, Read};
use std::path::Path;

use crate::file_id::FileId;
use crate::jobs::JobCtx;
use crate::{Location, VfsError};

use super::names::invalid;

pub(super) const COPY_BUFFER: usize = 1024 * 1024;
pub(super) const MAX_ARCHIVE_ENTRIES: usize = 1_000_000;
/// The most bytes one byte of an archive may unpack to (see [`Limits`]).
pub(super) const MAX_RATIO: u64 = 1000;

/// The zip-bomb limits of Unpack and Test. None of them is an absolute size: an
/// archive (a Windows installation image with a 7 GB member, a 10 GB TAR) may
/// unpack to as much as the destination has room for ([`ensure_free_space`]).
/// What an archive may unpack to is bounded by its own size instead: every
/// byte of it may become at most `max_ratio` bytes, for the declared sizes of
/// the members (checked before anything is written) and for a decompressed
/// stream (counted while reading it, [`Budgeted`]), and no member is written
/// past its declared size ([`write_extracted`]). Stored data (ISO, UDF and disk
/// images, plain TAR, stored ZIP members) has a ratio of about 1 and never
/// reaches the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Limits {
    pub(super) max_ratio: u64,
}

impl Limits {
    pub(super) const DEFAULT: Self = Self {
        max_ratio: MAX_RATIO,
    };

    /// The most bytes `compressed` bytes of an archive may unpack to.
    pub(super) fn budget(self, compressed: u64) -> u64 {
        compressed.saturating_mul(self.max_ratio).max(1)
    }

    /// Refuses `unpacked` bytes (a member, or all members together) made from
    /// `compressed` bytes of the archive `archive` when the ratio is too high.
    pub(super) fn check(
        self,
        archive: &Path,
        unpacked: u64,
        compressed: u64,
    ) -> Result<(), VfsError> {
        if unpacked > self.budget(compressed) {
            return Err(ratio_exceeded(archive));
        }
        Ok(())
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The refusal of an archive that unpacks to more than [`Limits`] allow.
pub(super) fn ratio_exceeded(archive: &Path) -> VfsError {
    invalid(
        archive,
        crate::i18n::gettext("archive compression ratio limit exceeded"),
    )
}

/// A decompressed stream that yields at most a budget of bytes ([`Limits::budget`]
/// of the compressed size): what no declared size bounds (TAR headers, members
/// that are not selected, data after the end of the archive) still cannot run
/// on. Reading past the budget fails and sets the shared flag, which tells the
/// caller to report [`ratio_exceeded`].
pub(super) struct Budgeted<R> {
    inner: R,
    left: u64,
    exceeded: std::rc::Rc<std::cell::Cell<bool>>,
}

impl<R> Budgeted<R> {
    pub(super) fn new(inner: R, budget: u64) -> (Self, std::rc::Rc<std::cell::Cell<bool>>) {
        let exceeded = std::rc::Rc::new(std::cell::Cell::new(false));
        (
            Self {
                inner,
                left: budget,
                exceeded: exceeded.clone(),
            },
            exceeded,
        )
    }
}

impl<R: Read> Read for Budgeted<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        // One byte more than the budget allows tells a stream that ends exactly
        // at the budget from one that goes on.
        let wanted = buffer
            .len()
            .min(usize::try_from(self.left.saturating_add(1)).unwrap_or(usize::MAX));
        let count = self.inner.read(&mut buffer[..wanted])?;
        if count as u64 > self.left {
            self.exceeded.set(true);
            return Err(io::Error::other(crate::i18n::gettext(
                "archive compression ratio limit exceeded",
            )));
        }
        self.left -= count as u64;
        Ok(count)
    }
}

/// Refuses to unpack `needed` bytes into `destination` (which need not exist
/// yet: its nearest existing folder decides) when its volume has less space
/// free. A volume whose free space cannot be read (or that reports a size of
/// zero, as some network file systems do) is not checked: writing stops with
/// the file system's own error when it is full.
pub(super) fn ensure_free_space(
    ctx: &JobCtx,
    destination: &Path,
    needed: u64,
) -> Result<(), VfsError> {
    if needed == 0 {
        return Ok(());
    }
    let Some(existing) = destination
        .ancestors()
        .find(|folder| fs::symlink_metadata(folder).is_ok())
    else {
        return Ok(());
    };
    match ctx.platform.free_space(&Location::local(existing)) {
        Ok(space) if space.total > 0 && space.available < needed => Err(VfsError::NoSpace {
            location: destination.display().to_string(),
            needed,
            available: space.available,
        }),
        _ => Ok(()),
    }
}

/// The device of the volume holding `path` (or its nearest existing folder).
pub(super) fn volume_of(path: &Path) -> Option<u64> {
    let existing = path
        .ancestors()
        .find(|folder| fs::symlink_metadata(folder).is_ok())?;
    let metadata = fs::metadata(existing).ok()?;
    FileId::of(existing, &metadata).ok().map(FileId::device)
}
