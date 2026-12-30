//! Finds the parts of a message (RFC 5322, RFC 2045 to 2047, RFC 2231) in one pass.
//!
//! A line state machine without recursion: the open multiparts are a stack of at
//! most [`MAX_DEPTH`], a header is kept up to [`MAX_HEADER`], and a body is decoded only
//! to count its bytes. Every line is compared with the boundaries on the stack and
//! looked at once more at most, so the time is in proportion to the message.
//!
//! Messages are read as far as they make sense: a missing end, a header without an
//! empty line after it, a multipart whose boundary never comes (its contents are
//! then the text).

use std::io::{self, BufRead, BufReader, Read};

use super::body::{BodyDecoder, Transfer};
use super::header::{field_name, readable, value};
use super::{MAX_DEPTH, MAX_HEADER, MAX_PARTS, Part, PartKind, Parts, names};
use crate::coding::parse_parameters;

/// Bytes read at a time.
const BUFFER: usize = 64 * 1024;
/// A longer line is handled in pieces of this size.
const MAX_PIECE: usize = 16 * 1024;
/// How much of an attached message is looked at for its subject.
const MESSAGE_HEAD: usize = 16 * 1024;
/// Longer boundaries are not used (RFC 2046 allows 70 characters).
const MAX_BOUNDARY: usize = 1000;

/// The lines of the message, long ones in pieces.
struct Lines<R: Read> {
    reader: BufReader<R>,
    /// The piece read last, with its line end.
    piece: Vec<u8>,
    /// Where it is in the message.
    offset: u64,
    /// It starts a line.
    starts: bool,
    /// It ends one.
    ends: bool,
}

impl<R: Read> Lines<R> {
    fn new(reader: R) -> Self {
        Self {
            reader: BufReader::with_capacity(BUFFER, reader),
            piece: Vec::new(),
            offset: 0,
            starts: true,
            ends: true,
        }
    }

    /// Reads the next piece; `false` at the end.
    fn next(&mut self) -> io::Result<bool> {
        self.offset += self.piece.len() as u64;
        self.starts = self.ends;
        self.ends = false;
        self.piece.clear();
        while !self.ends && self.piece.len() < MAX_PIECE {
            let buffer = match self.reader.fill_buf() {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                buffer => buffer?,
            };
            if buffer.is_empty() {
                break;
            }
            let room = buffer.len().min(MAX_PIECE - self.piece.len());
            let count = match memchr::memchr(b'\n', &buffer[..room]) {
                Some(end) => {
                    self.ends = true;
                    end + 1
                }
                None => room,
            };
            self.piece.extend_from_slice(&buffer[..count]);
            self.reader.consume(count);
        }
        Ok(!self.piece.is_empty())
    }
}

/// `line` without its line end, and that.
fn split_end(line: &[u8]) -> (&[u8], &'static [u8]) {
    if let Some(line) = line.strip_suffix(b"\r\n") {
        (line, b"\r\n")
    } else if let Some(line) = line.strip_suffix(b"\n") {
        (line, b"\n")
    } else {
        (line, b"")
    }
}

/// An open multipart.
struct Multipart {
    boundary: Vec<u8>,
    /// Its parts are messages unless they say otherwise (`multipart/digest`).
    digest: bool,
}

/// A body that is counted.
struct Leaf {
    part: Part,
    decoder: BodyDecoder,
    /// Ends the body if a boundary follows, else belongs to it.
    line_end: &'static [u8],
    /// The start of an attached message, to name it after its subject.
    head: Option<Vec<u8>>,
    /// What comes before the first boundary of a multipart: only listed if there is
    /// no boundary at all.
    preamble: bool,
    /// The text of the message has no name of its own and is left out when empty.
    unnamed_text: bool,
    blank: bool,
}

enum State {
    /// In the header of a part.
    Header {
        raw: Vec<u8>,
        cut: bool,
        /// The header of the message itself.
        first: bool,
    },
    Body(Box<Leaf>),
    /// In what is not listed.
    Skip,
}

struct Scan {
    parts: Parts,
    stack: Vec<Multipart>,
    /// Decoded bytes, only counted.
    out: Vec<u8>,
}

/// Finds the parts of the message `reader`.
pub(in crate::archive) fn scan(reader: impl Read) -> io::Result<Parts> {
    let mut lines = Lines::new(reader);
    let mut scan = Scan {
        parts: Parts::default(),
        stack: Vec::new(),
        out: Vec::new(),
    };
    let mut state = State::Header {
        raw: Vec::new(),
        cut: false,
        first: true,
    };
    while lines.next()? {
        let (line, line_end) = split_end(&lines.piece);
        if lines.starts
            && let Some((index, closes)) = scan.boundary(line)
        {
            let own = index + 1 == scan.stack.len();
            scan.leave(state, lines.offset, own);
            scan.stack.truncate(index + usize::from(!closes));
            state = if closes {
                State::Skip
            } else {
                State::Header {
                    raw: Vec::new(),
                    cut: false,
                    first: false,
                }
            };
            continue;
        }
        if let State::Header { raw, cut, first } = &mut state {
            let blank = lines.starts && line.is_empty();
            if *first && raw.is_empty() && lines.starts {
                // Before the message: empty lines, the separator of an mbox file.
                if blank || line.starts_with(b"From ") {
                    continue;
                }
                raw.extend_from_slice(line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line));
                if field_name(raw).is_some() {
                    raw.extend_from_slice(line_end);
                    continue;
                }
                raw.clear();
            } else if !lines.starts
                || !blank
                    && (line.starts_with(b" ")
                        || line.starts_with(b"\t")
                        || line.starts_with(b"From ")
                        || line.starts_with(b">From ")
                        || field_name(line).is_some())
            {
                if raw.len() + lines.piece.len() > MAX_HEADER {
                    *cut = true;
                } else if !*cut {
                    raw.extend_from_slice(&lines.piece);
                }
                continue;
            }
            let start = lines.offset + if blank { lines.piece.len() as u64 } else { 0 };
            state = scan.open(raw, *cut, *first, start);
            if blank {
                continue;
            }
            // No empty line after the header: the body starts here.
        }
        if let State::Body(leaf) = &mut state {
            leaf.feed(line, line_end, &mut scan.out);
        }
    }
    let end = lines.offset;
    if let State::Body(leaf) = &mut state {
        // No boundary comes: the last line end belongs to the body.
        leaf.feed(b"", b"", &mut scan.out);
    }
    scan.leave(state, end, false);
    Ok(scan.parts)
}

impl Leaf {
    fn feed(&mut self, line: &[u8], line_end: &'static [u8], out: &mut Vec<u8>) {
        let before = std::mem::replace(&mut self.line_end, line_end);
        for piece in [before, line] {
            if !piece.is_empty() {
                self.part.len += piece.len() as u64;
                out.clear();
                self.decoder.feed(piece, out);
                self.count(out);
            }
        }
        self.blank &= line.trim_ascii().is_empty();
    }

    fn count(&mut self, out: &[u8]) {
        self.part.size += out.len() as u64;
        if let Some(head) = &mut self.head {
            let room = MESSAGE_HEAD - head.len();
            head.extend_from_slice(&out[..out.len().min(room)]);
        }
    }
}

impl Scan {
    /// Which open multipart has the boundary `line`, and whether it ends with it. The
    /// innermost wins.
    fn boundary(&self, line: &[u8]) -> Option<(usize, bool)> {
        let rest = line.strip_prefix(b"--")?;
        self.stack
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, open)| {
                match rest
                    .strip_prefix(open.boundary.as_slice())?
                    .trim_ascii_end()
                {
                    b"" => Some((index, false)),
                    b"--" => Some((index, true)),
                    _ => None,
                }
            })
    }

    /// Ends what `state` is in at a boundary (of the innermost multipart: `own`) or at
    /// the end of the message.
    fn leave(&mut self, state: State, offset: u64, own: bool) {
        let state = match state {
            // A part that is only a header.
            State::Header { raw, cut, first } if !raw.is_empty() => {
                self.open(&raw, cut, first, offset)
            }
            state => state,
        };
        let State::Body(mut leaf) = state else {
            return;
        };
        self.out.clear();
        leaf.decoder.finish(&mut self.out);
        leaf.count(&self.out);
        if leaf.preamble && (own || leaf.blank) || leaf.unnamed_text && leaf.part.len == 0 {
            return;
        }
        if self.parts.list.len() >= MAX_PARTS {
            self.parts.omitted += 1;
            return;
        }
        if let Some(head) = leaf.head {
            leaf.part.name = names::message(value(header_of(&head), "subject").as_deref());
        }
        self.parts.list.push(leaf.part);
    }

    /// What follows the header `raw`, whose body starts at `start`.
    fn open(&mut self, raw: &[u8], cut: bool, first: bool, start: u64) -> State {
        if first {
            self.parts.header = raw.to_vec();
            self.parts.header_cut = cut;
        }
        let digest = !first && self.stack.last().is_some_and(|open| open.digest);
        let part = PartHeader::read(raw, first, digest);
        if part.media_type.starts_with("multipart/")
            && let Some(boundary) = part.boundary
        {
            if self.stack.len() >= MAX_DEPTH {
                self.parts.omitted += 1;
                return State::Skip;
            }
            self.stack.push(Multipart {
                boundary,
                digest: part.media_type == "multipart/digest",
            });
            return leaf(
                Part {
                    kind: PartKind::Text,
                    name: names::TEXT.to_owned(),
                    start,
                    len: 0,
                    transfer: Transfer::Raw,
                    charset: None,
                    size: 0,
                },
                false,
                true,
            );
        }
        let kind = match part.media_type.as_str() {
            _ if part.name.is_some() || part.attached => PartKind::File,
            // A multipart without a boundary cannot be taken apart.
            media if media == "text/plain" || media.starts_with("multipart/") => PartKind::Text,
            "text/html" => PartKind::Html,
            _ => PartKind::File,
        };
        let message = matches!(
            part.media_type.as_str(),
            "message/rfc822" | "message/global"
        );
        let name = match (kind, &part.name) {
            (PartKind::Text, _) => names::TEXT.to_owned(),
            (PartKind::Html, _) => names::HTML.to_owned(),
            (PartKind::File, Some(name)) => {
                let name = names::file(name, &part.media_type);
                if message { names::with_eml(name) } else { name }
            }
            (PartKind::File, None) => names::unnamed(&part.media_type),
        };
        leaf(
            Part {
                kind,
                name,
                start,
                len: 0,
                transfer: part.transfer,
                charset: part.charset,
                size: 0,
            },
            message && part.name.is_none(),
            false,
        )
    }
}

fn leaf(part: Part, name_by_subject: bool, preamble: bool) -> State {
    State::Body(Box::new(Leaf {
        decoder: BodyDecoder::new(part.kind, part.transfer, part.charset.as_deref()),
        line_end: b"",
        head: name_by_subject.then(Vec::new),
        preamble,
        unnamed_text: part.kind != PartKind::File,
        blank: true,
        part,
    }))
}

/// The header at the start of `message`.
fn header_of(message: &[u8]) -> &[u8] {
    let mut end = 0;
    for line in message.split_inclusive(|&byte| byte == b'\n') {
        if end > 0 && split_end(line).0.is_empty() {
            break;
        }
        end += line.len();
    }
    &message[..end]
}

/// What the header of a part says about it.
struct PartHeader {
    /// Lower case.
    media_type: String,
    boundary: Option<Vec<u8>>,
    transfer: Transfer,
    charset: Option<String>,
    name: Option<String>,
    /// `Content-Disposition: attachment`.
    attached: bool,
}

impl PartHeader {
    fn read(raw: &[u8], first: bool, digest: bool) -> Self {
        let (mut content_type, mut encoding, mut disposition) = (None, None, None);
        for (name, value) in super::header::fields(raw) {
            let field = match name.to_ascii_lowercase().as_str() {
                "content-type" => &mut content_type,
                "content-transfer-encoding" => &mut encoding,
                "content-disposition" => &mut disposition,
                _ => continue,
            };
            field.get_or_insert(value);
        }
        let fallback = if digest {
            "message/rfc822"
        } else {
            "text/plain"
        };
        let (mut media_type, parameters) =
            parse_parameters(content_type.as_deref().unwrap_or(fallback));
        if !media_type.contains('/') {
            fallback.clone_into(&mut media_type);
        }
        let (disposition, details) = disposition
            .as_deref()
            .map(parse_parameters)
            .unwrap_or_default();
        let find = |parameters: &[(String, String)], key: &str| {
            parameters
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
                .filter(|value| !value.is_empty())
        };
        let attached = disposition == "attachment";
        let name = find(&details, "filename")
            // Some programs name the only text of a message, which is no attachment.
            .or_else(|| {
                (!first || attached || !media_type.starts_with("text/"))
                    .then(|| find(&parameters, "name"))
                    .flatten()
            })
            .map(|name| readable(&name))
            .filter(|name| !name.is_empty());
        Self {
            boundary: find(&parameters, "boundary")
                .map(String::into_bytes)
                .filter(|boundary| boundary.len() <= MAX_BOUNDARY),
            charset: find(&parameters, "charset"),
            transfer: Transfer::named(encoding.as_deref().unwrap_or_default()),
            media_type,
            name,
            attached,
        }
    }
}
