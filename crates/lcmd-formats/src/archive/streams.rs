//! A compressed file as the one stream of bytes it stands for.
//!
//! gzip, bzip2, xz and Zstandard files may hold several compressed streams one
//! after the other (`bgzip`, `pigz -i`, `pbzip2`, `pzstd`, `cat a.gz b.gz`);
//! their contents belong together. [`Streams`] is the only decoder for such
//! files in lcmd, so browsing, Unpack, Test and rewriting an archive all read
//! the same bytes ([`Codec::decoder`]).
//!
//! What may follow a stream: another one, or zero bytes up to the end of the
//! file (padding; in xz files also between streams, in multiples of four). Any
//! other data fails the read ([`is_trailing_data`]), as does a stream that ends
//! early: whether that data matters is for the caller to say (what follows the
//! end marker of a TAR archive does not).
use std::fmt;
use std::io::{self, BufRead, BufReader, Read};

use super::Codec;

/// Compressed bytes read at a time.
const BUFFER: usize = 64 * 1024;
/// The longest signature a stream is told by ([`Codec::magic`]).
const MAGIC_BYTES: usize = 6;

/// The data after a compressed stream is neither another one nor padding.
#[derive(Debug)]
struct TrailingData;

impl fmt::Display for TrailingData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&crate::i18n::gettext(
            "unknown data after the compressed data",
        ))
    }
}

impl std::error::Error for TrailingData {}

/// The most memory a decoder may take for a file that is unpacked unasked
/// (the viewer and Quick View, [`Codec::decoder_within`]): enough for
/// `xz -9` (a 64 MiB dictionary) and `zstd --long=27` (a 128 MiB window).
pub const VIEW_DECODER_MEMORY: u64 = 192 << 20;
/// The largest Zstandard window (as a power of two) taken within a limit:
/// 128 MiB, `--long=27`, which leaves room for the decoder's other buffers.
const ZSTD_WINDOW_LOG: u32 = 27;

/// The data needs a decoder with more memory than it may take.
#[derive(Debug)]
struct TooMuchMemory;

impl fmt::Display for TooMuchMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&crate::i18n::gettext("needs too much memory to show"))
    }
}

impl std::error::Error for TooMuchMemory {}

/// Whether reading a file with [`Codec::decoder_within`] failed because its
/// data needs more memory than the limit.
pub fn is_memory_limit(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync>::is::<TooMuchMemory>)
}

/// Whether a decoder refused data for the memory it asks for.
fn refused_for_memory(error: &io::Error) -> bool {
    use zstd::zstd_safe::zstd_sys::ZSTD_ErrorCode::ZSTD_error_frameParameter_windowTooLarge;
    let Some(inner) = error.get_ref() else {
        return false;
    };
    inner.downcast_ref::<liblzma::stream::Error>() == Some(&liblzma::stream::Error::MemLimit)
        || inner
            .downcast_ref::<zstd::Error>()
            .is_some_and(|error| error.is(ZSTD_error_frameParameter_windowTooLarge))
}

/// Whether reading a compressed file ([`Codec::decoder`]) failed because its
/// last stream ended, complete and with the right checksum, and is followed by
/// something that is no compressed stream.
pub fn is_trailing_data(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync>::is::<TrailingData>)
}

/// A buffered reader whose next bytes can be looked at across the end of its
/// buffer.
struct Input<R> {
    /// Bytes taken out of `reader` and not consumed yet.
    peeked: Vec<u8>,
    reader: BufReader<R>,
}

impl<R: Read> Input<R> {
    /// The next bytes, up to `count`: fewer only at the end of the file.
    fn peek(&mut self, count: usize) -> io::Result<&[u8]> {
        let missing = count.saturating_sub(self.peeked.len()) as u64;
        // `read_to_end` retries interrupted reads.
        (&mut self.reader)
            .take(missing)
            .read_to_end(&mut self.peeked)?;
        Ok(&self.peeked)
    }

    /// Consumes the zero bytes that come next and counts them.
    fn skip_zeros(&mut self) -> io::Result<u64> {
        let mut skipped = 0_u64;
        loop {
            let buffer = match self.fill_buf() {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                buffer => buffer?,
            };
            let len = buffer.len();
            let zeros = buffer.iter().take_while(|&&byte| byte == 0).count();
            self.consume(zeros);
            skipped = skipped.saturating_add(zeros as u64);
            if zeros < len || len == 0 {
                return Ok(skipped);
            }
        }
    }
}

impl<R: Read> Read for Input<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let count = available.len().min(buffer.len());
        buffer[..count].copy_from_slice(&available[..count]);
        self.consume(count);
        Ok(count)
    }
}

impl<R: Read> BufRead for Input<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.peeked.is_empty() {
            self.reader.fill_buf()
        } else {
            Ok(&self.peeked)
        }
    }

    fn consume(&mut self, count: usize) {
        if self.peeked.is_empty() {
            self.reader.consume(count);
        } else {
            self.peeked.drain(..count.min(self.peeked.len()));
        }
    }
}

/// The decoder of one stream, which reads nothing behind it.
enum Stream<R: Read> {
    Gzip(Box<flate2::bufread::GzDecoder<Input<R>>>),
    Bzip2(bzip2::bufread::BzDecoder<Input<R>>),
    Xz(liblzma::bufread::XzDecoder<Input<R>>),
    Zstd(zstd::stream::read::Decoder<'static, Input<R>>),
}

impl<R: Read> Stream<R> {
    /// `None` for [`Codec::None`]. `memory`: the most an xz or Zstandard
    /// decoder may take (gzip and bzip2 need under 4 MiB whatever the data
    /// says).
    fn new(codec: Codec, input: Input<R>, memory: Option<u64>) -> io::Result<Option<Self>> {
        Ok(Some(match codec {
            Codec::None => return Ok(None),
            Codec::Gzip => Self::Gzip(Box::new(flate2::bufread::GzDecoder::new(input))),
            Codec::Bzip2 => Self::Bzip2(bzip2::bufread::BzDecoder::new(input)),
            Codec::Xz => {
                let stream =
                    liblzma::stream::Stream::new_stream_decoder(memory.unwrap_or(u64::MAX), 0)?;
                Self::Xz(liblzma::bufread::XzDecoder::new_stream(input, stream))
            }
            Codec::Zstd => {
                let mut decoder = zstd::stream::read::Decoder::with_buffer(input)?.single_frame();
                if memory.is_some() {
                    decoder.window_log_max(ZSTD_WINDOW_LOG)?;
                }
                Self::Zstd(decoder)
            }
        }))
    }

    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Gzip(decoder) => decoder.read(buffer),
            Self::Bzip2(decoder) => decoder.read(buffer),
            Self::Xz(decoder) => decoder.read(buffer),
            Self::Zstd(decoder) => decoder.read(buffer),
        }
    }

    fn into_input(self) -> Input<R> {
        match self {
            Self::Gzip(decoder) => decoder.into_inner(),
            Self::Bzip2(decoder) => decoder.into_inner(),
            Self::Xz(decoder) => decoder.into_inner(),
            Self::Zstd(decoder) => decoder.into_inner(),
        }
    }
}

/// Whether `next`, the bytes after a stream, start another one.
fn starts_stream(codec: Codec, next: &[u8]) -> bool {
    // Zstandard: also a skippable frame (`pzstd` and seekable files hold them),
    // 0x184D2A50 to 0x184D2A5F.
    let skippable = codec == Codec::Zstd
        && matches!(next, [first, 0x2A, 0x4D, 0x18, ..] if first & 0xF0 == 0x50);
    skippable || next.starts_with(codec.magic())
}

/// The contents of all streams of a compressed file (see the module).
pub(super) struct Streams<R: Read> {
    codec: Codec,
    /// `None` after the last stream or a failure behind one.
    stream: Option<Stream<R>>,
    complete: bool,
    memory: Option<u64>,
}

impl<R: Read> Streams<R> {
    /// The contents of `reader`, compressed with `codec` (not [`Codec::None`],
    /// which gives nothing).
    pub(super) fn new(codec: Codec, reader: R, memory: Option<u64>) -> io::Result<Self> {
        let input = Input {
            peeked: Vec::new(),
            reader: BufReader::with_capacity(BUFFER, reader),
        };
        let stream = Stream::new(codec, input, memory)?;
        Ok(Self {
            codec,
            memory,
            complete: stream.is_none(),
            stream,
        })
    }

    /// The stream after the one that ended before `input`; `None` when the
    /// file is complete.
    fn next_stream(&self, mut input: Input<R>) -> io::Result<Option<Stream<R>>> {
        let zeros = input.skip_zeros()?;
        let next = input.peek(MAGIC_BYTES)?;
        if next.is_empty() {
            return Ok(None);
        }
        let padding_allowed = zeros == 0 || (self.codec == Codec::Xz && zeros % 4 == 0);
        if !padding_allowed || !starts_stream(self.codec, next) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, TrailingData));
        }
        Stream::new(self.codec, input, self.memory)
    }
}

impl<R: Read> Read for Streams<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.complete {
            return Ok(0);
        }
        loop {
            // Failed before: never taken for the end.
            let Some(stream) = self.stream.as_mut() else {
                return Err(io::Error::new(io::ErrorKind::InvalidData, TrailingData));
            };
            let count = stream.read(buffer).map_err(|error| {
                if self.memory.is_some() && refused_for_memory(&error) {
                    io::Error::other(TooMuchMemory)
                } else {
                    error
                }
            })?;
            if count > 0 {
                return Ok(count);
            }
            if let Some(ended) = self.stream.take() {
                self.stream = self.next_stream(ended.into_input())?;
                if self.stream.is_none() {
                    self.complete = true;
                    return Ok(0);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "streams_tests.rs"]
mod tests;
