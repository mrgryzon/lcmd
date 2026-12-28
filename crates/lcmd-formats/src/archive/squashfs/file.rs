//! File data as a stream: the blocks of a file one at a time (each compressed
//! on its own, stored, or a hole), then its tail from a fragment block it
//! shares with other files. Sizes of blocks are read as they are needed, and
//! never more than one block and one fragment block is held.
use std::io::{self, Read};
use std::sync::Arc;

use crate::i18n::gettext;
use crate::n_;
use crate::vfs::ReadSeek;

use super::Shared;
use super::inode::FileData;
use super::metadata::Block;
use super::superblock::SUPERBLOCK_LEN;
use crate::archive::vdisk::{DiskError, invalid, le32, le64, read_at};

/// In the size of a data block: stored uncompressed.
const UNCOMPRESSED: u32 = 1 << 24;

/// `error` as the error of a read.
pub fn io_error(error: DiskError) -> io::Error {
    match error {
        DiskError::Io(error) => error,
        DiskError::Cancelled => io::Error::new(io::ErrorKind::Interrupted, gettext("cancelled")),
        DiskError::Invalid(reason) | DiskError::Unsupported(reason) => {
            io::Error::new(io::ErrorKind::InvalidData, gettext(&reason))
        }
        DiskError::Refused(refusal) => io::Error::new(io::ErrorKind::InvalidData, refusal.message),
    }
}

fn damaged() -> DiskError {
    invalid(n_!("a data block of the SquashFS image is damaged"))
}

impl Shared {
    /// The data block at `at` with the size field `field`, which holds
    /// `expected` bytes at most.
    fn data_block(
        &self,
        image: &mut dyn ReadSeek,
        at: u64,
        field: u32,
        limit: usize,
    ) -> Result<Vec<u8>, DiskError> {
        let size = usize::try_from(field & !UNCOMPRESSED).unwrap_or(usize::MAX);
        if size == 0 || size > self.sb.block_size || at < SUPERBLOCK_LEN as u64 {
            return Err(damaged());
        }
        let mut stored = vec![0; size];
        read_at(image, self.sb.bytes_used, at, &mut stored)?;
        if field & UNCOMPRESSED != 0 {
            return (size <= limit).then_some(stored).ok_or_else(damaged);
        }
        self.sb
            .compression
            .decompress(&stored, limit)
            .map_err(|_| damaged())
    }

    /// The fragment block `index`.
    fn fragment(&self, image: &mut dyn ReadSeek, index: u32) -> Result<Arc<[u8]>, DiskError> {
        if let Some(block) = self.fragments.get(u64::from(index)) {
            return Ok(block.data);
        }
        if index >= self.sb.fragments {
            return Err(damaged());
        }
        let entry: [u8; 16] = self
            .metadata
            .indexed(image, self.sb.fragment_table, index, 16)?
            .take(&self.metadata, image)?;
        let data: Arc<[u8]> = self
            .data_block(image, le64(&entry, 0), le32(&entry, 8), self.sb.block_size)?
            .into();
        self.fragments.insert(
            u64::from(index),
            Block {
                data: data.clone(),
                next: 0,
            },
        );
        Ok(data)
    }
}

/// What a [`FileReader`] hands out next.
enum Piece {
    /// Zeros (a hole), or nothing yet.
    Zeros(usize),
    Data {
        data: Arc<[u8]>,
        at: usize,
        end: usize,
    },
}

/// The data of one file.
pub struct FileReader<R> {
    shared: Arc<Shared>,
    image: R,
    file: FileData,
    /// Where the next block lies.
    position: u64,
    blocks_left: u64,
    /// Bytes of the file not loaded yet.
    left: u64,
    piece: Piece,
    /// After an error every read fails.
    failed: bool,
}

impl<R: ReadSeek> FileReader<R> {
    pub fn new(shared: Arc<Shared>, image: R, file: FileData) -> Self {
        Self {
            shared,
            image,
            position: file.start,
            blocks_left: file.blocks,
            left: file.size,
            file,
            piece: Piece::Zeros(0),
            failed: false,
        }
    }

    /// Loads the next piece (there is one: `left` is not 0).
    fn load(&mut self) -> Result<(), DiskError> {
        // At most a block.
        let expected =
            usize::try_from(self.left.min(self.shared.sb.block_size as u64)).unwrap_or(0);
        if self.blocks_left > 0 {
            self.blocks_left -= 1;
            let field = self
                .file
                .list
                .take::<4>(&self.shared.metadata, &mut self.image)?;
            let field = le32(&field, 0);
            self.piece = if field == 0 {
                Piece::Zeros(expected)
            } else {
                let data =
                    self.shared
                        .data_block(&mut self.image, self.position, field, expected)?;
                if data.len() != expected {
                    return Err(damaged());
                }
                self.position += u64::from(field & !UNCOMPRESSED);
                Piece::Data {
                    data: data.into(),
                    at: 0,
                    end: expected,
                }
            };
        } else {
            let (index, offset) = self.file.fragment.ok_or_else(damaged)?;
            let data = self.shared.fragment(&mut self.image, index)?;
            let at = usize::try_from(offset).map_err(|_| damaged())?;
            let end = at
                .checked_add(expected)
                .filter(|end| *end <= data.len())
                .ok_or_else(damaged)?;
            self.piece = Piece::Data { data, at, end };
        }
        self.left -= expected as u64;
        Ok(())
    }
}

impl<R: ReadSeek> Read for FileReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.failed {
            return Err(io_error(damaged()));
        }
        loop {
            match &mut self.piece {
                Piece::Zeros(count) if *count > 0 => {
                    let len = buffer.len().min(*count);
                    buffer[..len].fill(0);
                    *count -= len;
                    return Ok(len);
                }
                Piece::Data { data, at, end } if *at < *end => {
                    let len = buffer.len().min(*end - *at);
                    buffer[..len].copy_from_slice(&data[*at..*at + len]);
                    *at += len;
                    return Ok(len);
                }
                _ if self.left == 0 => return Ok(0),
                _ => {
                    if let Err(error) = self.load() {
                        self.failed = true;
                        return Err(io_error(error));
                    }
                }
            }
        }
    }
}
