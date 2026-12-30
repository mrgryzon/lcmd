//! How a mail server stores a message: as it is, compressed or encrypted. Dovecot
//! compresses with gzip, bzip2, xz, Zstandard or LZ4 and says so only in the first
//! bytes; for LZ4 it has a format of its own.

use std::io::{self, Read};

use super::super::squashfs::lz4;
use super::super::{Codec, VIEW_DECODER_MEMORY};
use crate::i18n::gettext;
use crate::vfs::ReadSeek;

/// What a file of the `mail_crypt` plugin of Dovecot starts with.
const ENCRYPTED: &[u8] = b"CRYPTED\x03\x07";
/// What a file Dovecot compressed with LZ4 starts with. After it come the largest
/// size of a decompressed chunk (32 bits, big-endian) and the chunks, each after its
/// compressed size.
const LZ4: &[u8] = b"Dovecot-LZ4\x0d\x2a\x9b\xc5";
/// The largest chunk, compressed or not, that Dovecot itself reads.
const MAX_CHUNK: usize = 1024 * 1024;

/// How a message is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::archive) enum Storage {
    Plain,
    Compressed(Codec),
    Lz4,
    Encrypted,
}

impl Storage {
    /// By the first bytes of the file.
    pub(in crate::archive) fn of(head: &[u8]) -> Self {
        if head.starts_with(ENCRYPTED) {
            Self::Encrypted
        } else if head.starts_with(LZ4) {
            Self::Lz4
        } else {
            Codec::COMPRESSED
                .into_iter()
                .find(|codec| codec.matches(head))
                .map_or(Self::Plain, Self::Compressed)
        }
    }

    /// The message in the file `reader`, from its start.
    pub(in crate::archive) fn open(
        self,
        mut reader: Box<dyn ReadSeek + Send>,
    ) -> io::Result<Box<dyn Read + Send>> {
        Ok(match self {
            Self::Plain | Self::Encrypted => reader,
            // A message is opened by moving the cursor, too: it may not ask for any
            // amount of memory.
            Self::Compressed(codec) => codec.decoder_within(reader, VIEW_DECODER_MEMORY)?,
            Self::Lz4 => {
                let mut start = [0; LZ4.len()];
                reader.read_exact(&mut start)?;
                let limit = number(&mut reader)?.ok_or(io::ErrorKind::UnexpectedEof)?;
                if limit == 0 || limit > MAX_CHUNK {
                    return Err(damaged());
                }
                Box::new(Lz4Reader {
                    reader,
                    limit,
                    chunk: Vec::new(),
                    at: 0,
                })
            }
        })
    }
}

fn damaged() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        gettext("the compressed data is damaged"),
    )
}

/// The next 32 bits; `None` at the end of the file.
fn number(reader: &mut dyn Read) -> io::Result<Option<usize>> {
    let mut bytes = Vec::with_capacity(4);
    reader.take(4).read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    let bytes: [u8; 4] = bytes
        .try_into()
        .map_err(|_| io::Error::from(io::ErrorKind::UnexpectedEof))?;
    usize::try_from(u32::from_be_bytes(bytes))
        .map(Some)
        .map_err(|_| damaged())
}

struct Lz4Reader {
    reader: Box<dyn ReadSeek + Send>,
    /// The most bytes a chunk gives.
    limit: usize,
    chunk: Vec<u8>,
    at: usize,
}

impl Read for Lz4Reader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // A chunk may be empty.
        while self.at == self.chunk.len() {
            let Some(size) = number(&mut self.reader)? else {
                return Ok(0);
            };
            if size == 0 || size > MAX_CHUNK {
                return Err(damaged());
            }
            let mut packed = Vec::new();
            (&mut self.reader)
                .take(size as u64)
                .read_to_end(&mut packed)?;
            if packed.len() < size {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.chunk = lz4::decompress(&packed, self.limit).map_err(|_| damaged())?;
            self.at = 0;
        }
        let rest = &self.chunk[self.at..];
        let count = rest.len().min(buffer.len());
        buffer[..count].copy_from_slice(&rest[..count]);
        self.at += count;
        Ok(count)
    }
}
