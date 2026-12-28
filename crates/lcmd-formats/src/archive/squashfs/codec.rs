//! The compressors of `SquashFS`: every block (metadata, data, fragments) of an
//! image is compressed on its own with the one the superblock names, and
//! decompresses to a size known in advance. Nothing here produces more than the
//! limit it is given, and the memory of the LZMA decoders is bounded
//! ([`LZMA_MEMORY`]).
use std::io::{self, Read};

use liblzma::stream::Stream;

use super::lz4;
use crate::archive::lzo;

/// Memory an xz or LZMA decoder may use: the dictionary is at most a block (1
/// MiB); 16 MiB leaves room for its tables and for odd dictionary sizes.
const LZMA_MEMORY: u64 = 16 << 20;

/// The compressor of an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    /// "gzip": zlib streams.
    Zlib,
    /// The LZMA-alone format of the first images with LZMA.
    Lzma,
    Lzo,
    /// xz streams, also with the BCJ filters of `-Xbcj`.
    Xz,
    Lz4,
    Zstd,
}

/// Compressed data that cannot be decompressed (or to more than its limit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Corrupt;

impl Compression {
    pub fn from_id(id: u16) -> Option<Self> {
        Some(match id {
            1 => Self::Zlib,
            2 => Self::Lzma,
            3 => Self::Lzo,
            4 => Self::Xz,
            5 => Self::Lz4,
            6 => Self::Zstd,
            _ => return None,
        })
    }

    /// The name `mksquashfs -comp` gives it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Zlib => "gzip",
            Self::Lzma => "lzma",
            Self::Lzo => "lzo",
            Self::Xz => "xz",
            Self::Lz4 => "lz4",
            Self::Zstd => "zstd",
        }
    }

    /// Decompresses the block `input` to at most `limit` bytes.
    pub fn decompress(self, input: &[u8], limit: usize) -> Result<Vec<u8>, Corrupt> {
        // Every decoder has something to read (zstd takes no input for no
        // output).
        if input.is_empty() {
            return Err(Corrupt);
        }
        let lzma = |stream: Result<Stream, liblzma::stream::Error>| {
            let stream = stream.map_err(|_| Corrupt)?;
            read_bounded(
                liblzma::bufread::XzDecoder::new_stream(input, stream),
                limit,
            )
        };
        match self {
            Self::Zlib => read_bounded(flate2::bufread::ZlibDecoder::new(input), limit),
            Self::Xz => lzma(Stream::new_stream_decoder(LZMA_MEMORY, 0)),
            Self::Lzma => lzma(Stream::new_lzma_decoder(LZMA_MEMORY)),
            Self::Zstd => zstd::bulk::decompress(input, limit).map_err(|_| Corrupt),
            Self::Lz4 => lz4::decompress(input, limit).map_err(|_| Corrupt),
            Self::Lzo => {
                let mut out = Vec::with_capacity(limit);
                lzo::decompress(input, &mut out, limit).map_err(|_| Corrupt)?;
                Ok(out)
            }
        }
    }
}

/// All `decoder` yields, which must be at most `limit` bytes.
fn read_bounded(mut decoder: impl Read, limit: usize) -> Result<Vec<u8>, Corrupt> {
    // One byte more, to notice data past the limit.
    let mut out = vec![0; limit + 1];
    let mut filled = 0;
    while filled < out.len() {
        match decoder.read(&mut out[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(Corrupt),
        }
    }
    if filled > limit {
        return Err(Corrupt);
    }
    out.truncate(filled);
    Ok(out)
}
