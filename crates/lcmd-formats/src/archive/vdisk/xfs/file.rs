//! Reading the data of a file run by run ([`super::map`]), holes and
//! unwritten extents as zeros, and the targets of symbolic links, in the
//! inode or in blocks of their own.
use std::io::{self, Read, Seek};
use std::sync::Arc;

use super::super::{DiskError, be32, invalid};
use super::blocks::Blocks;
use super::inode::{Format, Inode};
use super::map::{Mapping, map};
use super::superblock::{SelfFields, Superblock};

/// Most bytes one read asks the volume for.
const MAX_CHUNK: u64 = 1 << 20;
/// The longest target of a symbolic link (`XFS_SYMLINK_MAXLEN`).
const MAX_LINK_TARGET: u64 = 1024;
/// The header of the blocks of a link target in version 5.
const LINK_HEADER: usize = 56;
const LINK_SELF: SelfFields = SelfFields {
    crc: 12,
    block: 40,
    uuid: 16,
    owner: 32,
};

fn link_damaged() -> DiskError {
    invalid(crate::n_!("an XFS symbolic link is damaged"))
}

/// The target of the symbolic link `inode`, as stored.
pub(super) fn link_target<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    inode: &Inode,
) -> Result<Vec<u8>, DiskError> {
    if inode.size == 0 || inode.size > MAX_LINK_TARGET {
        return Err(link_damaged());
    }
    // At most MAX_LINK_TARGET.
    let size = usize::try_from(inode.size).unwrap_or(0);
    if inode.data.format == Format::Local {
        return inode
            .data
            .bytes
            .get(..size)
            .map(<[u8]>::to_vec)
            .ok_or_else(link_damaged);
    }
    let mut target = Vec::with_capacity(size);
    let mut logical = 0;
    while target.len() < size {
        let Mapping::Data { block, len } = map(sb, blocks, inode.number, &inode.data, logical)?
        else {
            return Err(link_damaged());
        };
        // An extent holds a header (version 5) and a part of the target: two
        // blocks of at most 1 KiB, or one larger one.
        let bytes = len
            .checked_mul(sb.block_size)
            .filter(|bytes| *bytes <= (2 * MAX_LINK_TARGET).max(sb.block_size))
            .and_then(|bytes| usize::try_from(bytes).ok())
            .ok_or_else(link_damaged)?;
        let mut data = vec![0; bytes];
        blocks.read(block, &mut data)?;
        let part = if sb.v5 {
            if !data.starts_with(b"XSLM") {
                return Err(link_damaged());
            }
            sb.verify(
                &data,
                &LINK_SELF,
                "symbolic link block",
                block,
                inode.number,
            )?;
            let held = usize::try_from(be32(&data, 8)).map_err(|_| link_damaged())?;
            if be32(&data, 4) as usize != target.len() {
                return Err(link_damaged());
            }
            data.get(LINK_HEADER..)
                .and_then(|data| data.get(..held))
                .filter(|part| !part.is_empty())
                .ok_or_else(link_damaged)?
        } else {
            &data[..]
        };
        target.extend_from_slice(&part[..part.len().min(size - target.len())]);
        logical += len;
    }
    Ok(target)
}

/// The error a file reader returns for `error`.
pub(super) fn io_error(error: DiskError) -> io::Error {
    match error {
        DiskError::Io(error) => error,
        other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
    }
}

/// A file of an XFS volume, streamed.
pub(super) struct FileReader<R> {
    sb: Arc<Superblock>,
    blocks: Blocks<R>,
    inode: Inode,
    position: u64,
    /// The last run: the block of the file it starts at and where it lies.
    run: Option<(u64, Mapping)>,
}

impl<R: Read + Seek> FileReader<R> {
    pub fn new(sb: Arc<Superblock>, blocks: Blocks<R>, inode: Inode) -> Self {
        Self {
            sb,
            blocks,
            inode,
            position: 0,
            run: None,
        }
    }

    /// Reads at most one run and [`MAX_CHUNK`] bytes; 0 at the end.
    fn read_some(&mut self, buffer: &mut [u8]) -> Result<usize, DiskError> {
        let left = self.inode.size.saturating_sub(self.position);
        if left == 0 || buffer.is_empty() {
            return Ok(0);
        }
        let size = self.sb.block_size;
        let logical = self.position / size;
        let (start, mapping) = match self.run {
            Some((start, mapping)) if logical - start < mapping.len() => (start, mapping),
            _ => {
                let mapping = map(
                    &self.sb,
                    &mut self.blocks,
                    self.inode.number,
                    &self.inode.data,
                    logical,
                )?;
                self.run = Some((logical, mapping));
                (logical, mapping)
            }
        };
        let within = self.position - start * size;
        let want = (buffer.len() as u64)
            .min(left)
            .min(mapping.len().saturating_mul(size) - within)
            .min(MAX_CHUNK);
        // At most MAX_CHUNK: fits usize.
        let want = usize::try_from(want).unwrap_or(0);
        match mapping {
            Mapping::Zeros { .. } => buffer[..want].fill(0),
            Mapping::Data { block, .. } => {
                self.blocks
                    .read_within(block, within, &mut buffer[..want])?;
            }
        }
        self.position += want as u64;
        Ok(want)
    }
}

impl<R: Read + Seek> Read for FileReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.read_some(buffer).map_err(io_error)
    }
}
