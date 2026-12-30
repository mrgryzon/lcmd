//! The contents of one part, decoded in pieces.

use std::io::{self, Read};

use super::text::TextWriter;
use super::{Part, PartKind};
use crate::charset::Charset;
use crate::coding::Base64Decoder;

/// Encoded bytes read at a time.
const BUFFER: usize = 64 * 1024;
/// The longest run of white space that is held back; a longer one is kept.
const MAX_SPACE: usize = 4096;

/// How a part is encoded (`Content-Transfer-Encoding`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::archive) enum Transfer {
    /// 7bit, 8bit, binary, and everything unknown.
    Raw,
    Base64,
    QuotedPrintable,
}

impl Transfer {
    pub(super) fn named(name: &str) -> Self {
        let name = name.trim();
        if name.eq_ignore_ascii_case("base64") {
            Self::Base64
        } else if name.eq_ignore_ascii_case("quoted-printable") {
            Self::QuotedPrintable
        } else {
            Self::Raw
        }
    }
}

/// Decodes the contents of a part given in pieces. The listing and every read get the
/// same bytes, however the pieces are cut. Damaged encodings give what can be read.
pub(super) struct BodyDecoder {
    transfer: TransferDecoder,
    text: Option<TextWriter>,
    decoded: Vec<u8>,
}

enum TransferDecoder {
    Raw,
    Base64(Base64Decoder),
    QuotedPrintable(QuotedPrintable),
}

impl BodyDecoder {
    pub(super) fn new(kind: PartKind, transfer: Transfer, charset: Option<&str>) -> Self {
        Self::of(kind, transfer, charset.and_then(Charset::named))
    }

    fn of(kind: PartKind, transfer: Transfer, charset: Option<Charset>) -> Self {
        Self {
            transfer: match transfer {
                Transfer::Raw => TransferDecoder::Raw,
                Transfer::Base64 => TransferDecoder::Base64(Base64Decoder::new()),
                Transfer::QuotedPrintable => {
                    TransferDecoder::QuotedPrintable(QuotedPrintable::default())
                }
            },
            text: match kind {
                PartKind::Text => Some(TextWriter::new(charset, false)),
                PartKind::Html => Some(TextWriter::new(charset, true)),
                PartKind::File => None,
            },
            decoded: Vec::new(),
        }
    }

    /// Decodes `raw` and appends the result to `out`.
    pub(super) fn feed(&mut self, raw: &[u8], out: &mut Vec<u8>) {
        let Some(text) = &mut self.text else {
            self.transfer.feed(raw, out);
            return;
        };
        if matches!(self.transfer, TransferDecoder::Raw) {
            text.feed(raw, out);
            return;
        }
        self.decoded.clear();
        self.transfer.feed(raw, &mut self.decoded);
        text.feed(&self.decoded, out);
    }

    pub(super) fn finish(&mut self, out: &mut Vec<u8>) {
        let Some(text) = &mut self.text else {
            self.transfer.finish(out);
            return;
        };
        self.decoded.clear();
        self.transfer.finish(&mut self.decoded);
        text.feed(&self.decoded, out);
        text.finish(out);
    }
}

impl TransferDecoder {
    fn feed(&mut self, raw: &[u8], out: &mut Vec<u8>) {
        match self {
            Self::Raw => out.extend_from_slice(raw),
            Self::Base64(decoder) => decoder.feed(raw, out),
            Self::QuotedPrintable(decoder) => decoder.feed(raw, out),
        }
    }

    fn finish(&mut self, out: &mut Vec<u8>) {
        match self {
            Self::Raw => {}
            Self::Base64(decoder) => {
                let _ = decoder.finish(out);
            }
            Self::QuotedPrintable(decoder) => decoder.finish(out),
        }
    }
}

/// Quoted-printable (RFC 2045, 6.7) in pieces of any size, with lines of any length,
/// which [`crate::coding::QuotedPrintableDecoder`] needs whole.
#[derive(Default)]
struct QuotedPrintable {
    state: Quoted,
    /// White space that is dropped if the line ends after it.
    space: Vec<u8>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Quoted {
    #[default]
    Text,
    /// After `=`.
    Equals,
    /// After `=` and the first digit.
    Digit(u8),
}

impl QuotedPrintable {
    fn feed(&mut self, raw: &[u8], out: &mut Vec<u8>) {
        let digit = |byte: u8| {
            let digit = char::from(byte).to_digit(16)?;
            u8::try_from(digit).ok()
        };
        for &byte in raw {
            // An escape that is none stays as it is, and `byte` is looked at anew.
            match self.state {
                Quoted::Digit(first) => {
                    self.state = Quoted::Text;
                    if let (Some(high), Some(low)) = (digit(first), digit(byte)) {
                        out.push((high << 4) | low);
                        continue;
                    }
                    out.extend([b'=', first]);
                }
                Quoted::Equals if self.space.is_empty() && digit(byte).is_some() => {
                    self.state = Quoted::Digit(byte);
                    continue;
                }
                Quoted::Equals if byte == b'\n' => {
                    // A line that goes on in the next one.
                    self.state = Quoted::Text;
                    self.space.clear();
                    continue;
                }
                Quoted::Equals if !matches!(byte, b' ' | b'\t' | b'\r') => {
                    self.state = Quoted::Text;
                    out.push(b'=');
                    out.append(&mut self.space);
                }
                Quoted::Equals | Quoted::Text => {}
            }
            match byte {
                b'\n' => {
                    // White space at the end of a line was added on the way.
                    if self.space.last() == Some(&b'\r') {
                        out.push(b'\r');
                    }
                    self.space.clear();
                    out.push(b'\n');
                }
                b' ' | b'\t' | b'\r' => {
                    self.space.push(byte);
                    if self.space.len() == MAX_SPACE {
                        self.flush(out);
                    }
                }
                b'=' => {
                    out.append(&mut self.space);
                    self.state = Quoted::Equals;
                }
                _ => {
                    out.append(&mut self.space);
                    out.push(byte);
                }
            }
        }
    }

    /// Writes what is held back as it is.
    fn flush(&mut self, out: &mut Vec<u8>) {
        if self.state == Quoted::Equals {
            out.push(b'=');
            self.state = Quoted::Text;
        }
        out.append(&mut self.space);
    }

    fn finish(&mut self, out: &mut Vec<u8>) {
        if let Quoted::Digit(first) = self.state {
            out.extend([b'=', first]);
        }
        self.state = Quoted::Text;
        self.space.clear();
    }
}

/// The decoded contents of a part.
pub(in crate::archive) struct PartReader<R> {
    /// The encoded contents, `None` after their end.
    raw: Option<R>,
    decoder: BodyDecoder,
    input: Vec<u8>,
    decoded: Vec<u8>,
    at: usize,
}

impl<R: Read> PartReader<io::Take<R>> {
    /// `raw` is the message from the start of `part` on.
    pub(in crate::archive) fn new(raw: R, part: &Part) -> Self {
        Self::with_decoder(
            raw.take(part.len),
            BodyDecoder::new(part.kind, part.transfer, part.charset.as_deref()),
        )
    }
}

impl<R: Read> PartReader<R> {
    /// The text of a message that is stored as it is, all of `raw`, in `charset`.
    pub(super) fn text(raw: R, kind: PartKind, charset: Option<Charset>) -> Self {
        Self::with_decoder(raw, BodyDecoder::of(kind, Transfer::Raw, charset))
    }

    fn with_decoder(raw: R, decoder: BodyDecoder) -> Self {
        Self {
            raw: Some(raw),
            decoder,
            input: vec![0; BUFFER],
            decoded: Vec::new(),
            at: 0,
        }
    }
}

impl<R: Read> Read for PartReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while self.at == self.decoded.len() {
            let Some(raw) = &mut self.raw else {
                return Ok(0);
            };
            self.decoded.clear();
            self.at = 0;
            match raw.read(&mut self.input) {
                Ok(0) => {
                    self.decoder.finish(&mut self.decoded);
                    self.raw = None;
                }
                Ok(count) => self.decoder.feed(&self.input[..count], &mut self.decoded),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        let rest = &self.decoded[self.at..];
        let count = rest.len().min(buffer.len());
        buffer[..count].copy_from_slice(&rest[..count]);
        self.at += count;
        Ok(count)
    }
}
