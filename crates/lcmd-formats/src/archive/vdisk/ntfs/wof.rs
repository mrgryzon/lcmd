//! Files compressed by Windows' WOF (Windows Overlay Filter: `compact /exe`,
//! `CompactOS`), read one chunk at a time.
//!
//! Such a file carries a WOF reparse point ([`super::reparse`]) with the
//! provider `FILE` and an algorithm; its unnamed data stream is sparse and
//! only gives the size of the file, and its data lies in the named stream
//! `WofCompressedData` (hidden from the file's streams): a chunk offset
//! table, then the chunks. The file is cut into chunks of the algorithm's
//! size (4, 8 or 16 KiB for XPRESS, 32 KiB for LZX), each compressed on its
//! own; the table has one entry for each chunk but the first, where it
//! starts counted from the end of the table (4 bytes, 8 for files over
//! 4 GiB), and the last chunk ends with the stream. A chunk whose stored
//! size is the size of its data is stored as it is.
//!
//! Reading at any offset reads two table entries and decompresses only the
//! chunk that holds it; the last one is kept. The stream is hostile: the
//! table must fit in the stream before anything is read, every chunk's
//! place is checked against its neighbours and the stream (entries out of
//! order or past the end are errors, not reads), a chunk never stores more
//! than its data, and the output of a chunk is bounded by its size (32 KiB at
//! most): nothing is allocated by a declared size.
use std::io;

use crate::i18n::gettext;

use super::{lzx, xpress};

/// The name of the stream that holds the compressed data.
pub(crate) const STREAM: &str = "WofCompressedData";

const BAD_TABLE: &str =
    crate::n_!("the chunk table of an NTFS file compressed by Windows is damaged");

fn invalid_data(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, gettext(reason))
}

/// The algorithms of WOF's `FILE` provider
/// (`FILE_PROVIDER_COMPRESSION_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WofAlgorithm {
    Xpress4K,
    Lzx,
    Xpress8K,
    Xpress16K,
}

impl WofAlgorithm {
    /// The algorithm of the number a reparse point stores.
    pub(crate) fn from_id(id: u32) -> Option<Self> {
        match id {
            0 => Some(Self::Xpress4K),
            1 => Some(Self::Lzx),
            2 => Some(Self::Xpress8K),
            3 => Some(Self::Xpress16K),
            _ => None,
        }
    }

    /// The name `compact /exe:` gives it (upper case, as Windows shows it).
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Xpress4K => "XPRESS4K",
            Self::Lzx => "LZX",
            Self::Xpress8K => "XPRESS8K",
            Self::Xpress16K => "XPRESS16K",
        }
    }

    /// The bytes of a chunk.
    pub(crate) fn chunk_size(self) -> u64 {
        match self {
            Self::Xpress4K => 4096,
            Self::Xpress8K => 8192,
            Self::Xpress16K => 16384,
            Self::Lzx => 32768,
        }
    }

    fn decompress(self, input: &[u8], out: &mut [u8]) -> Result<(), &'static str> {
        match self {
            Self::Lzx => lzx::decompress(input, out),
            _ => xpress::decompress(input, out),
        }
    }
}

/// Reads `buffer.len()` bytes of the compressed stream at an offset.
pub(crate) type Source<'a> = dyn FnMut(u64, &mut [u8]) -> io::Result<()> + 'a;

/// The data of a WOF-compressed file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WofStream {
    algorithm: WofAlgorithm,
    /// The size of the file.
    size: u64,
    /// The bytes of the compressed stream after the chunk table.
    data: u64,
    /// The chunks, and the bytes of a table entry.
    chunks: u64,
    entry: u64,
    /// The bytes of the chunk table.
    table: u64,
    /// The chunk read last: its index and its bytes.
    cached: Option<(u64, Vec<u8>)>,
    /// The stored bytes of the chunk read last (reused).
    input: Vec<u8>,
}

impl WofStream {
    /// The data of a file of `size` bytes compressed with `algorithm` into a
    /// stream of `stored` bytes; an error when its chunk table does not fit
    /// in the stream.
    pub(crate) fn new(algorithm: WofAlgorithm, size: u64, stored: u64) -> io::Result<Self> {
        let chunk = algorithm.chunk_size();
        let chunks = size.div_ceil(chunk);
        let entry = if size > u64::from(u32::MAX) { 8 } else { 4 };
        let table = chunks
            .saturating_sub(1)
            .checked_mul(entry)
            .filter(|&table| table <= stored)
            .ok_or_else(|| invalid_data(BAD_TABLE))?;
        // A file with data has at least one stored byte per chunk.
        if stored - table < chunks {
            return Err(invalid_data(BAD_TABLE));
        }
        Ok(Self {
            algorithm,
            size,
            data: stored - table,
            chunks,
            entry,
            table,
            cached: None,
            input: Vec::new(),
        })
    }

    /// Copies the bytes at `position` of the file into `out`, up to the end
    /// of their chunk, and returns how many it copied (0 at the end).
    pub(crate) fn read_at(
        &mut self,
        source: &mut Source<'_>,
        position: u64,
        out: &mut [u8],
    ) -> io::Result<usize> {
        if position >= self.size || out.is_empty() {
            return Ok(0);
        }
        let chunk = self.algorithm.chunk_size();
        let index = position / chunk;
        // Below the chunk size (32 KiB at most).
        let into = usize::try_from(position % chunk).unwrap_or(0);
        let data = self.chunk(source, index)?;
        let count = (data.len() - into).min(out.len());
        out[..count].copy_from_slice(&data[into..into + count]);
        Ok(count)
    }

    /// Where the stored chunk `index` starts, counted from the end of the
    /// table.
    fn start(&self, source: &mut Source<'_>, index: u64) -> io::Result<u64> {
        if index == 0 {
            return Ok(0);
        }
        if index >= self.chunks {
            return Ok(self.data);
        }
        let mut bytes = [0; 8];
        let at = (index - 1) * self.entry;
        if self.entry == 8 {
            source(at, &mut bytes)?;
        } else {
            source(at, &mut bytes[..4])?;
        }
        Ok(u64::from_le_bytes(bytes))
    }

    /// The bytes of the chunk `index`, read and decompressed unless it is
    /// the one read last.
    fn chunk(&mut self, source: &mut Source<'_>, index: u64) -> io::Result<&[u8]> {
        if self
            .cached
            .as_ref()
            .is_none_or(|(cached, _)| *cached != index)
        {
            let mut bytes = self
                .cached
                .take()
                .map(|(_, bytes)| bytes)
                .unwrap_or_default();
            self.load(source, index, &mut bytes)?;
            self.cached = Some((index, bytes));
        }
        Ok(self.cached.as_ref().map_or(&[][..], |(_, bytes)| bytes))
    }

    /// Reads the chunk `index` (below the chunk count) into `bytes`.
    fn load(&mut self, source: &mut Source<'_>, index: u64, bytes: &mut Vec<u8>) -> io::Result<()> {
        let chunk = self.algorithm.chunk_size();
        let start = self.start(source, index)?;
        let end = self.start(source, index + 1)?;
        if start >= end || end > self.data {
            return Err(invalid_data(BAD_TABLE));
        }
        // At most a chunk (32 KiB): fits in usize.
        let expected = usize::try_from((self.size - index * chunk).min(chunk)).unwrap_or(0);
        let stored = usize::try_from(end - start)
            .ok()
            .filter(|&stored| stored <= expected)
            .ok_or_else(|| invalid_data(BAD_TABLE))?;
        bytes.clear();
        bytes.resize(expected, 0);
        let at = self.table + start;
        if stored == expected {
            return source(at, bytes);
        }
        self.input.clear();
        self.input.resize(stored, 0);
        source(at, &mut self.input)?;
        self.algorithm
            .decompress(&self.input, bytes)
            .map_err(invalid_data)
    }
}

#[cfg(test)]
#[path = "wof_tests.rs"]
pub(crate) mod tests;
