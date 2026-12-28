//! Text encodings of binary files, as Total Commander's "Encode file" and
//! "Decode file" write and read them: Base64 (plain, wrapped or not, and the
//! `begin-base64` variant of uuencode), UUE, XXE, yEnc and MIME messages
//! (`.eml`).
//!
//! Everything here streams: [`decode`] reads a [`BufRead`] (the inputs one
//! after another, so parts given in order are simply joined) and hands the
//! decoded files to a [`DecodeSink`]; the encoders turn chunks of a file into
//! complete lines for a [`LineOut`]. Nothing is allocated from a size an
//! input declares, a line longer than [`MAX_LINE`] ends the decoding with an
//! error, and MIME nesting stops at [`MAX_MIME_DEPTH`].
//!
//! The input is untrusted: file names from headers are handed to the sink as
//! they are (decoded to text); the caller checks them like archive member
//! names before anything is written (`lcmd-core`, `fileops/coding.rs`).
//! Damage inside a file (bad characters, a CRC mismatch, a missing end line)
//! is reported with the file ([`Damage`]); the data that could be decoded is
//! kept.

use std::io::{self, BufRead, Read};

use serde::{Deserialize, Serialize};

use crate::i18n::{Fill, gettext};

mod base64;
mod lines;
mod mime;
mod qp;
mod uu;
mod yenc;

#[cfg(test)]
mod tests;

pub use base64::{Base64Decoder, Base64Encoder};
pub use lines::{Line, LineReader};
pub use mime::{MimeEncoder, decode_header_words, parse_parameters};
pub use qp::QuotedPrintableDecoder;
pub use uu::{UuAlphabet, UuDecoder, UuEncoder};
pub use yenc::{YencEncoder, YencPartSpec};

/// The longest line read (without its line end): longer is an error.
pub const MAX_LINE: usize = 1 << 20;

/// How much of the input is looked at to recognise the format.
pub const DETECT_BYTES: usize = 64 * 1024;

/// The deepest nesting of MIME multiparts and attached messages that is
/// followed; deeper parts are skipped and reported.
pub const MAX_MIME_DEPTH: usize = 16;

/// The most header bytes of one MIME entity that are kept (the rest of a
/// longer header is ignored).
pub const MAX_HEADER_BYTES: usize = 64 * 1024;

/// The most files one decoding produces; further files are skipped and
/// reported.
pub const MAX_FILES: usize = 10_000;

/// The most damage entries kept for one file.
pub const MAX_DAMAGE: usize = 16;

/// The most problems outside files reported for one input (the rest are
/// counted in the last one).
pub const MAX_PROBLEMS: usize = 100;

/// The longest line length the encoders write.
pub const MAX_LINE_LENGTH: usize = 998;

/// The text encodings. An unknown name in a configuration file is Base64.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Format {
    Uue,
    Xxe,
    Yenc,
    Mime,
    // Last: `serde(other)` must be.
    #[default]
    #[serde(other)]
    Base64,
}

impl Format {
    pub const ALL: [Self; 5] = [Self::Base64, Self::Uue, Self::Xxe, Self::Yenc, Self::Mime];

    /// The name shown in the dialog (a proper name, not translated).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Base64 => "Base64",
            Self::Uue => "UUE",
            Self::Xxe => "XXE",
            Self::Yenc => "yEnc",
            Self::Mime => "MIME",
        }
    }

    /// The extension of an encoded file.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Base64 => "b64",
            Self::Uue => "uue",
            Self::Xxe => "xxe",
            Self::Yenc => "yenc",
            Self::Mime => "eml",
        }
    }

    /// The usual line length (characters per line, without the line end).
    #[must_use]
    pub fn default_line_length(self) -> usize {
        match self {
            Self::Base64 | Self::Mime => 76,
            Self::Uue | Self::Xxe => 61,
            Self::Yenc => 128,
        }
    }

    /// Whether the line length can be chosen (UUE and XXE lines always hold
    /// 45 bytes).
    #[must_use]
    pub fn has_line_length(self) -> bool {
        matches!(self, Self::Base64 | Self::Yenc | Self::Mime)
    }

    /// The line length actually used for `wanted`: clamped to what the
    /// format allows (MIME at most 76, RFC 2045), a multiple of four for
    /// Base64. `None` for unwrapped Base64.
    #[must_use]
    pub fn line_length(self, wanted: Option<usize>) -> Option<usize> {
        match self {
            Self::Uue | Self::Xxe => Some(61),
            Self::Base64 => wanted.map(|length| (length.clamp(4, MAX_LINE_LENGTH) / 4) * 4),
            Self::Mime => Some((wanted.unwrap_or(76).clamp(4, 76) / 4) * 4),
            Self::Yenc => Some(wanted.unwrap_or(128).clamp(16, MAX_LINE_LENGTH)),
        }
    }
}

/// Damage found in a decoded file. The data that could be decoded was kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Damage {
    /// Characters that do not belong to the encoding were skipped.
    BadCharacters(u64),
    /// The input ended before the end line of the file (`end`, `=yend`, the
    /// closing MIME boundary).
    MissingEnd,
    /// The CRC-32 of the data differs from the one in the input.
    CrcMismatch { expected: u32, actual: u32 },
    /// The size of the data differs from the one in the input.
    SizeMismatch { expected: u64, actual: u64 },
    /// A yEnc part is missing: the next part found is not the expected one.
    MissingPart { expected: u64, found: u64 },
    /// The decoding stopped inside this file (a fatal error of the input).
    Incomplete,
    /// A MIME part uses a transfer encoding that is not known; its body was
    /// kept as it is.
    UnknownEncoding(String),
}

impl Damage {
    /// The message for the user.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::BadCharacters(count) => crate::i18n::ngettext(
                "1 character that does not belong to the encoding was skipped",
                "{n} characters that do not belong to the encoding were skipped",
                *count,
            ),
            Self::MissingEnd => gettext("the end of the encoded file is missing"),
            Self::CrcMismatch { expected, actual } => {
                // Translators: {expected} and {actual} are CRC-32 values such as "0A1B2C3D".
                gettext("the CRC-32 is {actual} but should be {expected}").fill(&[
                    ("expected", &format!("{expected:08X}")),
                    ("actual", &format!("{actual:08X}")),
                ])
            }
            Self::SizeMismatch { expected, actual } => {
                // Translators: {expected} and {actual} are byte counts.
                gettext("the size is {actual} bytes but should be {expected} bytes")
                    .fill(&[("expected", expected), ("actual", actual)])
            }
            Self::MissingPart { expected, found } => {
                // Translators: {expected} and {found} are part numbers of a yEnc file.
                gettext("part {expected} is missing (found part {found})")
                    .fill(&[("expected", expected), ("found", found)])
            }
            Self::Incomplete => gettext("the decoding stopped inside this file"),
            Self::UnknownEncoding(name) => {
                // Translators: {name} is a MIME transfer encoding such as "x-binhex".
                gettext("the transfer encoding {name} is not known; the data was kept as it is")
                    .fill(&[("name", name)])
            }
        }
    }
}

/// A problem of the input that does not belong to one decoded file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// MIME parts nested deeper than [`MAX_MIME_DEPTH`] were skipped.
    TooDeep,
    /// More than [`MAX_FILES`] files: the rest were skipped.
    TooManyFiles,
    /// A yEnc part of a file whose first part is missing was skipped.
    OrphanPart { name: String, part: u64 },
    /// A MIME multipart ended without its closing boundary.
    UnclosedMultipart,
    /// More than [`MAX_PROBLEMS`] problems: the rest are not listed.
    TooManyProblems,
}

impl Problem {
    /// The message for the user.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::TooDeep => {
                // Translators: {n} is a number such as 16.
                gettext("message parts nested deeper than {n} levels were skipped")
                    .fill(&[("n", &MAX_MIME_DEPTH)])
            }
            Self::TooManyFiles => {
                // Translators: {n} is a number such as 10000.
                gettext("the input holds more than {n} files; the rest were skipped")
                    .fill(&[("n", &MAX_FILES)])
            }
            Self::OrphanPart { name, part } => {
                // Translators: {part} is a part number, {name} a file name.
                gettext("part {part} of {name} was skipped: the parts before it are missing")
                    .fill(&[("part", part), ("name", name)])
            }
            Self::UnclosedMultipart => gettext("the message ends without its closing boundary"),
            Self::TooManyProblems => {
                gettext("the input has many more problems; they are not listed")
            }
        }
    }
}

/// Why decoding stopped.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// Reading the input failed, or the sink failed (writing, cancelled).
    #[error("{0}")]
    Io(#[from] io::Error),
    /// A line is longer than [`MAX_LINE`].
    #[error("{}", gettext("a line of the input is longer than 1 MiB"))]
    LineTooLong,
}

/// Receives the output of an encoder.
pub trait LineOut {
    /// A complete line, with its line end.
    fn line(&mut self, line: &[u8]) -> io::Result<()>;
    /// A piece of a line that goes on (unwrapped Base64): no line end, and
    /// the output may be cut anywhere inside it.
    fn text(&mut self, text: &[u8]) -> io::Result<()> {
        self.line(text)
    }
    /// What follows is a new part (yEnc parts: each part file is a complete
    /// yEnc block).
    fn new_part(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl LineOut for Vec<u8> {
    fn line(&mut self, line: &[u8]) -> io::Result<()> {
        self.extend_from_slice(line);
        Ok(())
    }
}

/// A decoded file begins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStart {
    /// The name the input gives (untrusted: may hold anything); `None` for
    /// plain Base64, which has no header.
    pub name: Option<String>,
    pub format: Format,
}

/// Receives the decoded files, one after another.
pub trait DecodeSink {
    /// A file begins. `Ok(false)` skips its data (`data` and `finish` are not
    /// called for it).
    fn start(&mut self, file: &FileStart) -> io::Result<bool>;
    /// Data of the current file.
    fn data(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// The current file ended; `damage` is empty when it is intact.
    fn finish(&mut self, damage: &[Damage]) -> io::Result<()>;
    /// A problem of the input outside a file.
    fn problem(&mut self, problem: Problem);
}

/// What [`decode`] found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeSummary {
    /// The format recognised first, `None` when nothing encoded was found.
    pub format: Option<Format>,
    /// How many files began (including skipped ones).
    pub files: usize,
}

/// How the input is read after looking at its start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// An RFC 5322 message with MIME headers.
    Mime,
    /// Plain Base64 without a header (read in chunks, lines of any length).
    Base64,
    /// Blocks with begin and end lines: UUE, XXE, `begin-base64`, yEnc; text
    /// around them is ignored.
    Blocks,
}

/// Recognises the layout from the first bytes of the input.
#[must_use]
pub fn detect(prefix: &[u8], complete: bool) -> Layout {
    let text_lines: Vec<&[u8]> = {
        let mut lines: Vec<&[u8]> = prefix.split(|&byte| byte == b'\n').collect();
        // The last piece is a partial line unless the input ended there.
        if !complete && lines.len() > 1 {
            lines.pop();
        }
        lines
            .into_iter()
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
            .collect()
    };
    if mime::looks_like_message(&text_lines) {
        return Layout::Mime;
    }
    if text_lines.iter().any(|line| block_start(line).is_some()) {
        return Layout::Blocks;
    }
    // Base64 lines hold no spaces: text with words is not Base64.
    let mut any = false;
    let plain = text_lines.iter().all(|line| {
        let line = line.trim_ascii();
        any |= !line.is_empty();
        line.iter().all(|&byte| base64::is_base64_byte(byte))
    });
    if plain && any {
        Layout::Base64
    } else {
        Layout::Blocks
    }
}

/// A begin line of a block.
#[derive(Clone, Debug, PartialEq, Eq)]
enum BlockStart {
    /// `begin 644 name` (UUE or XXE, decided by the first data line).
    Uu { name: String },
    /// `begin-base64 644 name`.
    Base64 { name: String },
    /// `=ybegin …`.
    Yenc(yenc::Begin),
}

/// The name after the mode of a `begin` line.
fn begin_name(rest: &[u8]) -> Option<String> {
    let rest = std::str::from_utf8(rest).map_or_else(
        |_| String::from_utf8_lossy(rest).into_owned(),
        str::to_owned,
    );
    let (mode, name) = rest.split_once(' ')?;
    if mode.is_empty() || mode.len() > 6 || !mode.bytes().all(|byte| (b'0'..=b'7').contains(&byte))
    {
        return None;
    }
    let name = name.trim_matches(|ch: char| ch == ' ' || ch == '\t');
    (!name.is_empty()).then(|| name.to_owned())
}

fn block_start(line: &[u8]) -> Option<BlockStart> {
    if let Some(rest) = line.strip_prefix(b"begin-base64 ") {
        return begin_name(rest).map(|name| BlockStart::Base64 { name });
    }
    if let Some(rest) = line.strip_prefix(b"begin ") {
        return begin_name(rest).map(|name| BlockStart::Uu { name });
    }
    if line.starts_with(b"=ybegin ") {
        return yenc::Begin::parse(line).map(BlockStart::Yenc);
    }
    None
}

/// Decodes `input` (one or more encoded files, parts joined in order) into
/// `sink`.
///
/// # Errors
/// [`DecodeError`] when the input cannot be read, a line is too long or the
/// sink fails; the files finished before stay finished, the current one is
/// finished with [`Damage::Incomplete`] unless the sink itself failed.
pub fn decode(
    input: &mut dyn BufRead,
    sink: &mut dyn DecodeSink,
) -> Result<DecodeSummary, DecodeError> {
    let mut prefix = Vec::new();
    (&mut *input)
        .take(DETECT_BYTES as u64)
        .read_to_end(&mut prefix)?;
    let complete = prefix.len() < DETECT_BYTES;
    let layout = detect(&prefix, complete);
    let mut chained = io::Cursor::new(prefix).chain(input);
    let mut tracker = Tracker::new(sink);
    let result = match layout {
        Layout::Base64 => base64::decode_plain(&mut chained, &mut tracker),
        Layout::Mime => {
            let mut lines = LineReader::new(&mut chained);
            mime::decode(&mut lines, &mut tracker)
        }
        Layout::Blocks => {
            let mut lines = LineReader::new(&mut chained);
            decode_blocks(&mut lines, &mut tracker)
        }
    };
    match result {
        Ok(()) => Ok(tracker.summary),
        Err(Fatal::Sink(error)) => Err(DecodeError::Io(error)),
        Err(Fatal::Input(error)) => {
            tracker.abandon();
            Err(error)
        }
    }
}

/// Why a decoder stopped: the sink failed (nothing more is sent to it) or
/// the input did.
#[derive(Debug)]
pub(crate) enum Fatal {
    Sink(io::Error),
    Input(DecodeError),
}

impl From<lines::LineError> for Fatal {
    fn from(error: lines::LineError) -> Self {
        Self::Input(match error {
            lines::LineError::Io(error) => DecodeError::Io(error),
            lines::LineError::TooLong => DecodeError::LineTooLong,
        })
    }
}

/// Wraps the sink: counts files, enforces [`MAX_FILES`], remembers whether
/// a file is open (so a fatal error can finish it) and turns sink errors
/// into [`Fatal::Sink`].
pub(crate) struct Tracker<'a> {
    sink: &'a mut dyn DecodeSink,
    open: bool,
    too_many: bool,
    problems: usize,
    summary: DecodeSummary,
}

impl<'a> Tracker<'a> {
    fn new(sink: &'a mut dyn DecodeSink) -> Self {
        Self {
            sink,
            open: false,
            too_many: false,
            problems: 0,
            summary: DecodeSummary::default(),
        }
    }

    /// Starts a file; `Ok(false)` when its data is to be skipped.
    pub(crate) fn start(&mut self, file: &FileStart) -> Result<bool, Fatal> {
        debug_assert!(!self.open, "a file is still open");
        self.summary.format.get_or_insert(file.format);
        if self.summary.files >= MAX_FILES {
            if !self.too_many {
                self.too_many = true;
                self.sink.problem(Problem::TooManyFiles);
            }
            return Ok(false);
        }
        self.summary.files += 1;
        let wanted = self.sink.start(file).map_err(Fatal::Sink)?;
        self.open = wanted;
        Ok(wanted)
    }

    pub(crate) fn data(&mut self, bytes: &[u8]) -> Result<(), Fatal> {
        if self.open && !bytes.is_empty() {
            self.sink.data(bytes).map_err(Fatal::Sink)?;
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self, damage: &[Damage]) -> Result<(), Fatal> {
        if self.open {
            self.open = false;
            self.sink.finish(damage).map_err(Fatal::Sink)?;
        }
        Ok(())
    }

    pub(crate) fn problem(&mut self, problem: Problem) {
        self.problems += 1;
        match self.problems.cmp(&MAX_PROBLEMS) {
            std::cmp::Ordering::Less => self.sink.problem(problem),
            std::cmp::Ordering::Equal => self.sink.problem(Problem::TooManyProblems),
            std::cmp::Ordering::Greater => {}
        }
    }

    /// After a fatal input error: finishes the open file as incomplete.
    fn abandon(&mut self) {
        if self.open {
            self.open = false;
            let _ = self.sink.finish(&[Damage::Incomplete]);
        }
    }
}

/// The block decoder of a file being decoded in blocks mode.
enum Block {
    Uu(UuDecoder),
    Base64(Base64Decoder),
    Yenc(yenc::Decoder),
}

/// Ends a yEnc file that waits for its next part: another block begins.
fn close_pending(
    pending: &mut Option<yenc::Decoder>,
    tracker: &mut Tracker<'_>,
) -> Result<(), Fatal> {
    match pending.take() {
        Some(decoder) => decoder.input_ended(tracker),
        None => Ok(()),
    }
}

/// Decodes the blocks layout: begin and end lines, text around them ignored.
fn decode_blocks(lines: &mut LineReader<'_>, tracker: &mut Tracker<'_>) -> Result<(), Fatal> {
    let mut block: Option<Block> = None;
    // A yEnc file waits for its next part between blocks.
    let mut yenc_pending: Option<yenc::Decoder> = None;
    let mut out = Vec::with_capacity(4096);
    while let Some(line) = lines.next_line()? {
        let text = line.bytes.as_slice();
        match &mut block {
            None => match block_start(text) {
                Some(BlockStart::Uu { name }) => {
                    close_pending(&mut yenc_pending, tracker)?;
                    // UUE or XXE: the first data line tells.
                    tracker.start(&FileStart {
                        name: Some(name),
                        format: Format::Uue,
                    })?;
                    block = Some(Block::Uu(UuDecoder::new(None)));
                }
                Some(BlockStart::Base64 { name }) => {
                    close_pending(&mut yenc_pending, tracker)?;
                    tracker.start(&FileStart {
                        name: Some(name),
                        format: Format::Base64,
                    })?;
                    block = Some(Block::Base64(Base64Decoder::new()));
                }
                Some(BlockStart::Yenc(begin)) => {
                    block = yenc::start_block(begin, &mut yenc_pending, tracker)?.map(Block::Yenc);
                }
                None => {}
            },
            Some(Block::Uu(decoder)) => {
                if text.trim_ascii_end() == b"end" {
                    out.clear();
                    let damage = decoder.finish(true);
                    tracker.finish(&damage)?;
                    block = None;
                } else {
                    out.clear();
                    decoder.line(text, &mut out);
                    tracker.data(&out)?;
                }
            }
            Some(Block::Base64(decoder)) => {
                out.clear();
                if text.trim_ascii_end() == b"====" {
                    let damage = decoder.finish(&mut out);
                    tracker.data(&out)?;
                    tracker.finish(&damage)?;
                    block = None;
                } else {
                    decoder.feed(text, &mut out);
                    tracker.data(&out)?;
                }
            }
            Some(Block::Yenc(decoder)) => {
                out.clear();
                match decoder.line(text, &mut out) {
                    yenc::Step::Data => tracker.data(&out)?,
                    yenc::Step::PartEnd => {
                        tracker.data(&out)?;
                        let Some(Block::Yenc(decoder)) = block.take() else {
                            unreachable!("the block is a yEnc block");
                        };
                        yenc_pending = decoder.after_part(tracker)?;
                    }
                }
            }
        }
    }
    // The input ended.
    match block {
        Some(Block::Uu(mut decoder)) => {
            let damage = decoder.finish(false);
            tracker.finish(&damage)?;
        }
        Some(Block::Base64(mut decoder)) => {
            out.clear();
            let mut damage = decoder.finish(&mut out);
            tracker.data(&out)?;
            damage.push(Damage::MissingEnd);
            tracker.finish(&damage)?;
        }
        Some(Block::Yenc(decoder)) => decoder.input_ended(tracker)?,
        None => {}
    }
    if let Some(decoder) = yenc_pending {
        decoder.input_ended(tracker)?;
    }
    Ok(())
}
