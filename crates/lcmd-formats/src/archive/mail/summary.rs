//! Sender, subject and date of a message, for lists of messages: only the start of
//! the file is read, or in a file of Outlook the properties of the message.
//!
//! The file was written by a stranger. What is given is one line of text without
//! control characters or characters that turn the direction of text, and short.

use std::io::{self, Read, Seek, SeekFrom};
use std::time::SystemTime;

use super::compound::Compound;
use super::header;
use super::names::{MessageName, holds_message};
use super::outlook;
use super::stored::Storage;
use crate::vfs::{CancelToken, ReadSeek};

/// The most read of the header of a message. What comes later is not seen.
pub(super) const HEADER_LIMIT: usize = 64 * 1024;
/// The most read of a compressed message: more than a block of any codec, before
/// whose end nothing can be decompressed.
const PACKED_LIMIT: u64 = 1024 * 1024;
/// The most characters of a sender or subject.
pub(super) const MAX_FIELD: usize = 250;

/// What a list of messages shows of one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageFields {
    /// The name of the sender, or the address without one.
    pub sender: Option<String>,
    pub subject: Option<String>,
    pub date: Option<SystemTime>,
}

/// Whether a file called `name` in the folder called `folder` may be a message, by
/// these names alone ([`super::names::MessageName`]). For any other file
/// [`message_fields`] reads nothing.
#[must_use]
pub fn may_be_message(name: &str, folder: Option<&str>) -> bool {
    MessageName::of(name).is_some_and(|named| named.fits(folder))
}

/// Sender, subject and date of the message in the file `reader`, called `name` in the
/// folder called `folder`; `None` when it is no message, by the rule that opens
/// messages like folders. A field that the message does not have, or that cannot be
/// read (an encrypted or damaged file), is `None`.
///
/// # Errors
///
/// When `reader` cannot be read, or `cancel` is cancelled.
pub fn message_fields(
    name: &str,
    folder: Option<&str>,
    mut reader: Box<dyn ReadSeek + Send>,
    cancel: &CancelToken,
) -> io::Result<Option<MessageFields>> {
    let Some(named) = MessageName::of(name).filter(|named| named.fits(folder)) else {
        return Ok(None);
    };
    if named == MessageName::Outlook {
        return of_outlook(reader, cancel);
    }
    if !holds_message(named, reader.as_mut(), cancel)? {
        return Ok(None);
    }
    reader.rewind()?;
    let mut start = Vec::new();
    (&mut reader).take(16).read_to_end(&mut start)?;
    reader.rewind()?;
    let mut raw = Vec::new();
    match Storage::of(&start) {
        Storage::Encrypted => {}
        Storage::Plain => header_of(&mut reader, cancel, &mut raw)?,
        storage @ (Storage::Compressed(_) | Storage::Lz4) => {
            let packed = Bounded {
                reader,
                left: PACKED_LIMIT,
            };
            // Of damaged compressed data what comes before the damage counts, and it
            // is not asked for again.
            let read = storage
                .open(Box::new(packed))
                .and_then(|mut text| header_of(&mut text, cancel, &mut raw));
            if let Err(error) = read
                && cancel.is_cancelled()
            {
                return Err(error);
            }
        }
    }
    Ok(Some(of_header(&raw)))
}

fn of_outlook(
    reader: Box<dyn ReadSeek + Send>,
    cancel: &CancelToken,
) -> io::Result<Option<MessageFields>> {
    let found =
        Compound::open_limited(reader, cancel).and_then(|mut file| outlook::summary(&mut file));
    match found {
        Ok(found) => Ok(found.map(|(sender, subject, date)| MessageFields {
            sender: clean(&sender),
            subject: clean(&subject),
            date,
        })),
        // No compound file, or one too strangely ordered to look into.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Ok(None)
        }
        Err(error) if error.kind() == io::ErrorKind::QuotaExceeded => {
            Ok(Some(MessageFields::default()))
        }
        Err(error) => Err(error),
    }
}

/// Puts the header at the start of `text` into `found`, without what comes after the
/// first empty line, at most [`HEADER_LIMIT`] bytes.
fn header_of(text: &mut dyn Read, cancel: &CancelToken, found: &mut Vec<u8>) -> io::Result<()> {
    let mut piece = [0; 4096];
    while found.len() < HEADER_LIMIT {
        if cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        let room = piece.len().min(HEADER_LIMIT - found.len());
        let count = text.read(&mut piece[..room])?;
        if count == 0 {
            break;
        }
        // The end may lie across two pieces.
        let from = found.len().saturating_sub(2);
        found.extend_from_slice(&piece[..count]);
        if let Some(end) = end_of_header(found, from) {
            found.truncate(end);
            break;
        }
    }
    Ok(())
}

/// Where the first empty line from `from` on starts, if it is after other lines.
fn end_of_header(text: &[u8], from: usize) -> Option<usize> {
    memchr::memchr_iter(b'\n', &text[from..])
        .map(|at| from + at + 1)
        .find(|&next| {
            let rest = &text[next..];
            (rest.starts_with(b"\n") || rest.starts_with(b"\r\n"))
                && !text[..next].trim_ascii().is_empty()
        })
}

fn of_header(raw: &[u8]) -> MessageFields {
    let raw = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    let (mut from, mut subject, mut date) = (None, None, None);
    for (name, value) in header::fields(raw) {
        let wanted = if name.eq_ignore_ascii_case("from") {
            &mut from
        } else if name.eq_ignore_ascii_case("subject") {
            &mut subject
        } else if name.eq_ignore_ascii_case("date") {
            &mut date
        } else {
            continue;
        };
        wanted.get_or_insert(value);
    }
    MessageFields {
        sender: from.and_then(|from| clean(&mailbox(&from))),
        subject: subject.and_then(|subject| clean(&header::readable(&subject))),
        date: date.and_then(|date| header::date(&date)),
    }
}

/// The name in the first mailbox of a `From` field (`"Ann" <ann@example.org>`,
/// `ann@example.org (Ann)`), decoded; the address when it has no name.
pub(super) fn mailbox(value: &str) -> String {
    // Real addresses are short.
    let value: String = value.chars().take(1000).collect();
    let mut quoted = false;
    let mut escaped = false;
    let mut angle = None;
    for (at, ch) in value.char_indices() {
        match ch {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '<' if !quoted => {
                angle = Some(at);
                break;
            }
            _ => {}
        }
    }
    if let Some(at) = angle {
        let address = value[at + 1..].split('>').next().unwrap_or_default();
        let name = header::readable(&unquoted(&value[..at]));
        if name.is_empty() {
            address.trim().to_owned()
        } else {
            name
        }
    } else if let Some((address, rest)) = value.split_once('(') {
        let name = header::readable(rest.rsplit_once(')').map_or(rest, |(name, _)| name));
        if name.is_empty() {
            header::readable(address)
        } else {
            name
        }
    } else {
        header::readable(&value)
    }
}

/// A name without the quotes around it and the `\` before characters in it.
fn unquoted(name: &str) -> String {
    let name = name.trim();
    let Some(inner) = name
        .strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'))
    else {
        return name.to_owned();
    };
    let mut escaped = false;
    inner
        .chars()
        .filter(|&ch| {
            escaped = !escaped && ch == '\\';
            !escaped
        })
        .collect()
}

/// One line of at most [`MAX_FIELD`] characters, without control characters and
/// characters that turn the direction of text; `None` when nothing is left.
pub(super) fn clean(text: &str) -> Option<String> {
    let mut out = String::new();
    let shown = text.trim().chars().filter(|&ch| {
        !matches!(
            ch,
            '\u{61c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
    });
    for (count, ch) in shown.enumerate() {
        if count == MAX_FIELD {
            out.push('…');
            break;
        }
        out.push(
            if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                ch
            },
        );
    }
    out.truncate(out.trim_end().len());
    (!out.trim_start().is_empty()).then_some(out)
}

/// The first `left` bytes that are read of a file, wherever they are.
struct Bounded {
    reader: Box<dyn ReadSeek + Send>,
    left: u64,
}

impl Read for Bounded {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let room = usize::try_from(self.left).map_or(buffer.len(), |left| left.min(buffer.len()));
        let count = self.reader.read(&mut buffer[..room])?;
        self.left -= count as u64;
        Ok(count)
    }
}

impl Seek for Bounded {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.reader.seek(position)
    }
}
