//! Reading the data of an inode: inline data, or run by run through its
//! extent tree or block map ([`super::map`]), holes and unwritten extents as
//! zeros, never past the inode's size.
use std::io::{self, Read, Seek};
use std::sync::Arc;

use super::super::DiskError;
use super::blocks::Blocks;
use super::inode::{INLINE_DATA_FL, Inode};
use super::map::{Mapping, inline_data, map};
use super::superblock::Superblock;

/// Most bytes one read asks the volume for.
const MAX_CHUNK: u64 = 1 << 20;

/// A cached mapping: the logical block it starts at and where it lies.
type Run = (u64, Mapping);

/// Reads up to `buffer.len()` bytes of the data of `inode` (not inline) at
/// `offset`, at most one run and [`MAX_CHUNK`] bytes; returns how many (0 at
/// the end). `run` caches the last mapping.
fn read_at<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    inode: &Inode,
    offset: u64,
    buffer: &mut [u8],
    run: &mut Option<Run>,
) -> Result<usize, DiskError> {
    let left = inode.size.saturating_sub(offset);
    if left == 0 || buffer.is_empty() {
        return Ok(0);
    }
    let size = sb.block_size;
    let logical = offset / size;
    let current = match *run {
        Some((start, mapping)) if logical >= start && logical - start < mapping.len() => {
            (start, mapping)
        }
        _ => {
            let mapping = map(sb, blocks, inode, logical)?;
            *run = Some((logical, mapping));
            (logical, mapping)
        }
    };
    let (start, mapping) = current;
    let skip = logical - start;
    let within = offset % size;
    let available = (mapping.len() - skip)
        .saturating_mul(size)
        .saturating_sub(within);
    let want = (buffer.len() as u64)
        .min(left)
        .min(available)
        .min(MAX_CHUNK);
    // At most MAX_CHUNK: fits usize.
    let want = usize::try_from(want).unwrap_or(0);
    match mapping {
        Mapping::Zeros { .. } => buffer[..want].fill(0),
        Mapping::Data { physical, .. } => {
            let first = physical + skip;
            let within = usize::try_from(within).unwrap_or(0);
            let block_bytes = usize::try_from(size).unwrap_or(1);
            let whole = (within + want).div_ceil(block_bytes) * block_bytes;
            let mut data = vec![0; whole];
            blocks.read(first, &mut data)?;
            buffer[..want].copy_from_slice(&data[within..within + want]);
        }
    }
    Ok(want)
}

/// Reads the first `buffer.len()` bytes of the data of `inode` (at most its
/// size; the caller bounds the buffer).
pub(super) fn read_all<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    inode: &Inode,
    buffer: &mut [u8],
) -> Result<(), DiskError> {
    let short = || {
        DiskError::Invalid(std::borrow::Cow::Borrowed(crate::n_!(
            "an ext inode is damaged"
        )))
    };
    if inode.has(INLINE_DATA_FL) {
        let data = inline_data(inode)?;
        let take = data.get(..buffer.len()).ok_or_else(short)?;
        buffer.copy_from_slice(take);
        return Ok(());
    }
    let mut filled = 0;
    let mut run = None;
    while filled < buffer.len() {
        let count = read_at(
            sb,
            blocks,
            inode,
            filled as u64,
            &mut buffer[filled..],
            &mut run,
        )?;
        if count == 0 {
            return Err(short());
        }
        filled += count;
    }
    Ok(())
}

/// The error a file reader returns for `error`.
pub(super) fn io_error(error: DiskError) -> io::Error {
    match error {
        DiskError::Io(error) => error,
        other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
    }
}

/// A file of an ext volume, streamed.
pub(super) struct FileReader<R> {
    sb: Arc<Superblock>,
    blocks: Blocks<R>,
    inode: Inode,
    /// The data of an inline file.
    inline: Option<Vec<u8>>,
    position: u64,
    run: Option<Run>,
}

impl<R: Read + Seek> FileReader<R> {
    pub fn new(sb: Arc<Superblock>, blocks: Blocks<R>, inode: Inode) -> Result<Self, DiskError> {
        let inline = if inode.has(INLINE_DATA_FL) {
            Some(inline_data(&inode)?)
        } else {
            None
        };
        Ok(Self {
            sb,
            blocks,
            inode,
            inline,
            position: 0,
            run: None,
        })
    }
}

impl<R: Read + Seek> Read for FileReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Some(inline) = &self.inline {
            let at = usize::try_from(self.position).unwrap_or(usize::MAX);
            let rest = inline.get(at..).unwrap_or_default();
            let count = rest.len().min(buffer.len());
            buffer[..count].copy_from_slice(&rest[..count]);
            self.position += count as u64;
            return Ok(count);
        }
        let count = read_at(
            &self.sb,
            &mut self.blocks,
            &self.inode,
            self.position,
            buffer,
            &mut self.run,
        )
        .map_err(io_error)?;
        self.position += count as u64;
        Ok(count)
    }
}
