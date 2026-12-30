//! MIME messages (RFC 5322, RFC 2045–2047, RFC 2231): every part with a file
//! name is decoded (base64, quoted-printable, 7bit, 8bit, binary), and
//! files are encoded as a `multipart/mixed` message with base64 parts.
//!
//! The decoder is a line state machine: the boundaries of the open
//! multiparts are a stack (at most [`MAX_MIME_DEPTH`] deep, attached
//! messages count as a level), the header of a part is kept up to
//! [`MAX_HEADER_BYTES`], and the body of a part is streamed to the sink.

use std::fmt::Write as _;

use crate::charset::Charset;

use super::{
    Base64Decoder, Base64Encoder, Damage, Fatal, FileStart, Format, LineOut, LineReader,
    MAX_HEADER_BYTES, MAX_MIME_DEPTH, Problem, QuotedPrintableDecoder, Tracker,
};

/// The most header fields of one part that are kept.
const MAX_FIELDS: usize = 512;

/// The most parameters of one header field that are read.
const MAX_PARAMETERS: usize = 64;

/// The highest RFC 2231 continuation number accepted (`name*99`).
const MAX_SECTION: usize = 99;

/// The boundary of the messages the encoder writes. Base64 lines never
/// start with `-`, so it cannot occur in a part.
const BOUNDARY: &str = "----=_lcmd_part_boundary";

fn is_field_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name
            .iter()
            .all(|&byte| (33..=126).contains(&byte) && byte != b':')
}

/// Whether `line` begins a header field (`Name: value`).
fn is_field_line(line: &[u8]) -> bool {
    line.iter()
        .position(|&byte| byte == b':')
        .is_some_and(|colon| is_field_name(line[..colon].trim_ascii_end()))
}

/// Whether the first lines are the header of a MIME message: header fields
/// (after an optional mbox `From ` line) up to an empty line or the end of
/// what was read, among them `MIME-Version` or `Content-Type`.
pub(super) fn looks_like_message(lines: &[&[u8]]) -> bool {
    let mut lines = lines.iter().skip_while(|line| line.is_empty()).peekable();
    if lines.peek().is_some_and(|line| line.starts_with(b"From ")) {
        lines.next();
    }
    let mut fields = 0;
    let mut mime = false;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if line[0] == b' ' || line[0] == b'\t' {
            if fields == 0 {
                return false;
            }
            continue;
        }
        if !is_field_line(line) {
            return false;
        }
        fields += 1;
        let lower = line.to_ascii_lowercase();
        mime |= lower.starts_with(b"mime-version:") || lower.starts_with(b"content-type:");
    }
    fields > 0 && mime
}

// ----------------------------------------------------------------------------
// Header values

/// Text in `charset`; for an unknown one what [`Charset::Guess`] makes of it.
fn decode_charset(charset: &str, bytes: &[u8]) -> String {
    Charset::named(charset)
        .unwrap_or(Charset::Guess)
        .decode(bytes)
}

fn hex_digit(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}

/// The bytes of a percent-encoded RFC 2231 value (`%E2%82%AC`); a `%` that
/// is not an escape stays.
fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let (Some(high), Some(low)) = (
                bytes.get(index + 1).copied().and_then(hex_digit),
                bytes.get(index + 2).copied().and_then(hex_digit),
            )
        {
            out.push((high << 4) | low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

/// The bytes of the text of an RFC 2047 encoded word.
fn word_bytes(base64: bool, text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    if base64 {
        let mut decoder = Base64Decoder::new();
        decoder.feed(bytes, &mut out);
        let _ = decoder.finish(&mut out);
        return out;
    }
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'_' => out.push(b' '),
            b'=' => {
                if let (Some(high), Some(low)) = (
                    bytes.get(index + 1).copied().and_then(hex_digit),
                    bytes.get(index + 2).copied().and_then(hex_digit),
                ) {
                    out.push((high << 4) | low);
                    index += 3;
                    continue;
                }
                out.push(b'=');
            }
            byte => out.push(byte),
        }
        index += 1;
    }
    out
}

/// What an encoded word starts with: its character set, whether its text is
/// Base64, and what comes after `=?charset?encoding?`. `from` starts with `=?`.
fn word_start(from: &str) -> Option<(&str, bool, &str)> {
    let mut fields = from.strip_prefix("=?")?.splitn(3, '?');
    let (charset, encoding, rest) = (fields.next()?, fields.next()?, fields.next()?);
    let base64 = encoding.eq_ignore_ascii_case("b");
    (!charset.is_empty() && (base64 || encoding.eq_ignore_ascii_case("q")))
        .then_some((charset, base64, rest))
}

/// Decodes the RFC 2047 encoded words in a header value; white space
/// between two encoded words is dropped, as the RFC says. Words of one
/// character set that follow each other are decoded together: some programs cut
/// them inside a character. Takes time in proportion to `text`, whatever is in it.
pub fn decode_header_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    // The words read last, not decoded yet.
    let mut open: Option<(&str, Vec<u8>)> = None;
    while let Some(start) = rest.find("=?") {
        let (before, from) = rest.split_at(start);
        let Some((charset, base64, after)) = word_start(from) else {
            if let Some((charset, bytes)) = open.take() {
                out.push_str(&decode_charset(charset, &bytes));
            }
            out.push_str(before);
            out.push_str("=?");
            rest = &from[2..];
            continue;
        };
        let Some(end) = after.find("?=") else {
            // No word ends after this place.
            break;
        };
        let bytes = word_bytes(base64, &after[..end]);
        let follows = before.trim().is_empty();
        match &mut open {
            Some((known, joined)) if follows && known.eq_ignore_ascii_case(charset) => {
                joined.extend(bytes);
            }
            _ => {
                let after_word = open.is_some();
                if let Some((charset, bytes)) = open.take() {
                    out.push_str(&decode_charset(charset, &bytes));
                }
                if !(after_word && follows) {
                    out.push_str(before);
                }
                open = Some((charset, bytes));
            }
        }
        rest = &after[end + 2..];
    }
    if let Some((charset, bytes)) = open {
        out.push_str(&decode_charset(charset, &bytes));
    }
    out.push_str(rest);
    out
}

/// Splits a structured header value at `;` outside quoted strings.
fn split_semicolons(value: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut start = 0;
    for (index, ch) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => {
                pieces.push(&value[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    pieces.push(&value[start..]);
    pieces
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    let Some(inner) = value.strip_prefix('"') else {
        return value.to_owned();
    };
    let inner = inner.strip_suffix('"').unwrap_or(inner);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// One RFC 2231 section of a parameter (`name*1*=…`).
struct Section {
    index: usize,
    encoded: bool,
    value: String,
}

/// Parses a structured header value (`type/subtype; key=value; …`): the
/// value before the first `;` (lower case, trimmed) and the parameters with
/// lower-case keys. RFC 2231 continuations and charsets are joined and
/// decoded; an extended parameter wins over a plain one of the same name.
pub fn parse_parameters(value: &str) -> (String, Vec<(String, String)>) {
    let mut pieces = split_semicolons(value).into_iter();
    let main = pieces
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let mut plain: Vec<(String, String)> = Vec::new();
    let mut extended: Vec<(String, Vec<Section>)> = Vec::new();
    for piece in pieces.take(MAX_PARAMETERS) {
        let Some((key, value)) = piece.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let Some((base, rest)) = key.split_once('*') else {
            plain.push((key, unquote(value)));
            continue;
        };
        // `name*` (encoded, one section), `name*0`, `name*0*`.
        let (index, encoded) = if rest.is_empty() {
            (0, true)
        } else {
            let (digits, encoded) = match rest.strip_suffix('*') {
                Some(digits) => (digits, true),
                None => (rest, false),
            };
            match digits.parse::<usize>() {
                Ok(index) if index <= MAX_SECTION && !digits.starts_with('+') => (index, encoded),
                _ => continue,
            }
        };
        let section = Section {
            index,
            encoded,
            value: unquote(value),
        };
        match extended.iter_mut().find(|(name, _)| *name == base) {
            Some((_, sections)) => sections.push(section),
            None => extended.push((base.to_owned(), vec![section])),
        }
    }
    for (name, mut sections) in extended {
        sections.sort_by_key(|section| section.index);
        sections.dedup_by_key(|section| section.index);
        // The charset is in the first section when it is encoded.
        let mut charset = String::new();
        let mut bytes = Vec::new();
        for (position, section) in sections.iter().enumerate() {
            if section.index != position {
                // A gap: the sections after it are ignored (RFC 2231).
                break;
            }
            if section.encoded {
                let mut text = section.value.as_str();
                if position == 0 {
                    let mut fields = text.splitn(3, '\'');
                    if let (Some(set), Some(_language), Some(rest)) =
                        (fields.next(), fields.next(), fields.next())
                    {
                        set.clone_into(&mut charset);
                        text = rest;
                    }
                }
                bytes.extend(percent_decode(text));
            } else {
                bytes.extend_from_slice(section.value.as_bytes());
            }
        }
        let text = if charset.is_empty() {
            String::from_utf8_lossy(&bytes).into_owned()
        } else {
            decode_charset(&charset, &bytes)
        };
        plain.retain(|(key, _)| *key != name);
        plain.push((name, text));
    }
    (main, plain)
}

fn parameter<'a>(parameters: &'a [(String, String)], key: &str) -> Option<&'a str> {
    parameters
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

// ----------------------------------------------------------------------------
// Headers of one entity

/// The header fields of one part, unfolded.
#[derive(Default)]
struct Header {
    fields: Vec<(String, String)>,
    bytes: usize,
    /// More header than is kept: the rest is ignored.
    full: bool,
}

impl Header {
    fn add_line(&mut self, line: &[u8]) {
        if self.full {
            return;
        }
        self.bytes += line.len();
        if self.bytes > MAX_HEADER_BYTES {
            self.full = true;
            return;
        }
        // Raw 8-bit header text is taken as UTF-8 (RFC 6532).
        let text = String::from_utf8_lossy(line);
        if text.starts_with([' ', '\t']) {
            if let Some((_, value)) = self.fields.last_mut() {
                value.push(' ');
                value.push_str(text.trim());
            }
            return;
        }
        if self.fields.len() >= MAX_FIELDS {
            self.full = true;
            return;
        }
        if let Some((name, value)) = text.split_once(':') {
            self.fields
                .push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, value)| value.as_str())
    }
}

/// What the header says about a part.
struct Entity {
    media_type: String,
    boundary: Option<Vec<u8>>,
    encoding: String,
    file_name: Option<String>,
}

impl Entity {
    fn from_header(header: &Header) -> Self {
        let (media_type, type_parameters) =
            parse_parameters(header.get("content-type").unwrap_or("text/plain"));
        let encoding = header
            .get("content-transfer-encoding")
            .unwrap_or("7bit")
            .trim()
            .to_ascii_lowercase();
        let disposition = header.get("content-disposition").map(parse_parameters);
        let raw_name = disposition
            .as_ref()
            .and_then(|(_, parameters)| parameter(parameters, "filename"))
            .or_else(|| parameter(&type_parameters, "name"));
        let file_name = raw_name
            .map(|name| decode_header_words(name).trim().to_owned())
            .filter(|name| !name.is_empty());
        let boundary = parameter(&type_parameters, "boundary")
            .filter(|boundary| !boundary.is_empty())
            .map(|boundary| boundary.as_bytes().to_vec());
        Self {
            media_type,
            boundary,
            encoding,
            file_name,
        }
    }
}

// ----------------------------------------------------------------------------
// Decoding

/// How the body of a part with a file name is decoded.
enum Body {
    Base64(Base64Decoder),
    QuotedPrintable(QuotedPrintableDecoder),
    /// 7bit, 8bit, binary and unknown encodings: the lines as they are; the
    /// line end of the last line belongs to the boundary.
    Raw {
        pending_end: Option<&'static [u8]>,
    },
}

struct Leaf {
    body: Body,
    damage: Vec<Damage>,
}

impl Leaf {
    fn new(encoding: &str) -> Self {
        let mut damage = Vec::new();
        let body = match encoding {
            "base64" => Body::Base64(Base64Decoder::new()),
            "quoted-printable" => Body::QuotedPrintable(QuotedPrintableDecoder::new()),
            "7bit" | "8bit" | "binary" | "" => Body::Raw { pending_end: None },
            other => {
                damage.push(Damage::UnknownEncoding(other.chars().take(64).collect()));
                Body::Raw { pending_end: None }
            }
        };
        Self { body, damage }
    }

    fn line(&mut self, line: &[u8], ending: &'static [u8], out: &mut Vec<u8>) {
        match &mut self.body {
            Body::Base64(decoder) => decoder.feed(line, out),
            Body::QuotedPrintable(decoder) => decoder.line(line, ending, out),
            Body::Raw { pending_end } => {
                if let Some(end) = pending_end.take() {
                    out.extend_from_slice(end);
                }
                out.extend_from_slice(line);
                *pending_end = Some(ending);
            }
        }
    }

    fn finish(mut self, out: &mut Vec<u8>) -> Vec<Damage> {
        let mut damage = match &mut self.body {
            Body::Base64(decoder) => decoder.finish(out),
            Body::QuotedPrintable(decoder) => decoder.finish(),
            Body::Raw { .. } => Vec::new(),
        };
        damage.append(&mut self.damage);
        damage
    }
}

enum State {
    /// Reading the header of a part at this nesting depth.
    Header {
        depth: usize,
        header: Header,
    },
    /// A body that is not decoded (preamble, epilogue, a part without a
    /// file name).
    Skip,
    Leaf(Leaf),
}

/// An open multipart.
struct Frame {
    boundary: Vec<u8>,
    /// The depth of its parts.
    depth: usize,
}

/// The open multipart whose boundary `line` is: its index and whether it is
/// the closing boundary.
fn boundary_of(stack: &[Frame], line: &[u8]) -> Option<(usize, bool)> {
    let rest = line.strip_prefix(b"--")?;
    stack.iter().enumerate().rev().find_map(|(index, frame)| {
        let after = rest.strip_prefix(frame.boundary.as_slice())?;
        // Transport padding (white space) may follow.
        let after = after.trim_ascii_end();
        if after.is_empty() {
            Some((index, false))
        } else if after == b"--" {
            Some((index, true))
        } else {
            None
        }
    })
}

struct MimeState {
    stack: Vec<Frame>,
    state: State,
    too_deep: bool,
}

impl MimeState {
    fn deeper_than_allowed(&mut self, depth: usize, tracker: &mut Tracker<'_>) -> bool {
        if depth >= MAX_MIME_DEPTH {
            if !self.too_deep {
                self.too_deep = true;
                tracker.problem(Problem::TooDeep);
            }
            return true;
        }
        false
    }

    /// The header of a part ended: what its body is.
    fn open(
        &mut self,
        header: &Header,
        depth: usize,
        tracker: &mut Tracker<'_>,
    ) -> Result<State, Fatal> {
        let entity = Entity::from_header(header);
        if entity.media_type.starts_with("multipart/")
            && let Some(boundary) = entity.boundary
        {
            if !self.deeper_than_allowed(depth, tracker) {
                self.stack.push(Frame {
                    boundary,
                    depth: depth + 1,
                });
            }
            return Ok(State::Skip);
        }
        if entity.media_type == "message/rfc822"
            && entity.file_name.is_none()
            && matches!(entity.encoding.as_str(), "7bit" | "8bit" | "binary")
        {
            // An attached message without a name: its parts are looked at.
            if self.deeper_than_allowed(depth, tracker) {
                return Ok(State::Skip);
            }
            return Ok(State::Header {
                depth: depth + 1,
                header: Header::default(),
            });
        }
        let Some(name) = entity.file_name else {
            return Ok(State::Skip);
        };
        let wanted = tracker.start(&FileStart {
            name: Some(name),
            format: Format::Mime,
        })?;
        Ok(if wanted {
            State::Leaf(Leaf::new(&entity.encoding))
        } else {
            State::Skip
        })
    }
}

/// Decodes a MIME message.
pub(super) fn decode(lines: &mut LineReader<'_>, tracker: &mut Tracker<'_>) -> Result<(), Fatal> {
    let mut mime = MimeState {
        stack: Vec::new(),
        state: State::Header {
            depth: 0,
            header: Header::default(),
        },
        too_deep: false,
    };
    let mut out = Vec::with_capacity(4096);
    let mut first = true;
    while let Some(line) = lines.next_line()? {
        let text = line.bytes.as_slice();
        let ending = line.ending;
        if std::mem::take(&mut first) && text.starts_with(b"From ") {
            // The separator line of an mbox file.
            continue;
        }
        if let Some((index, closing)) = boundary_of(&mime.stack, text) {
            if let State::Leaf(leaf) = std::mem::replace(&mut mime.state, State::Skip) {
                out.clear();
                let damage = leaf.finish(&mut out);
                tracker.data(&out)?;
                tracker.finish(&damage)?;
            }
            if index + 1 < mime.stack.len() {
                tracker.problem(Problem::UnclosedMultipart);
                mime.stack.truncate(index + 1);
            }
            if closing {
                mime.stack.pop();
            } else {
                let depth = mime.stack[index].depth;
                mime.state = State::Header {
                    depth,
                    header: Header::default(),
                };
            }
            continue;
        }
        match &mut mime.state {
            State::Header { depth, header } => {
                if text.is_empty() {
                    if header.fields.is_empty() && *depth == 0 && mime.stack.is_empty() {
                        // Empty lines before the header of the message.
                        continue;
                    }
                    let depth = *depth;
                    let header = std::mem::take(header);
                    mime.state = mime.open(&header, depth, tracker)?;
                } else {
                    header.add_line(text);
                }
            }
            State::Skip => {}
            State::Leaf(leaf) => {
                out.clear();
                leaf.line(text, ending, &mut out);
                tracker.data(&out)?;
            }
        }
    }
    let unclosed = !mime.stack.is_empty();
    match std::mem::replace(&mut mime.state, State::Skip) {
        State::Leaf(leaf) => {
            out.clear();
            let mut damage = leaf.finish(&mut out);
            tracker.data(&out)?;
            if unclosed {
                damage.push(Damage::MissingEnd);
            }
            tracker.finish(&damage)?;
        }
        _ if unclosed => tracker.problem(Problem::UnclosedMultipart),
        _ => {}
    }
    Ok(())
}

// ----------------------------------------------------------------------------
// Encoding

/// Whether `text` can be a quoted parameter value as it is.
fn plain_value(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 60
        && text
            .bytes()
            .all(|byte| (0x20..0x7F).contains(&byte) && byte != b'"' && byte != b'\\')
}

/// A parameter for the header: `key="value"`, or RFC 2231 sections
/// (`key*0*=UTF-8''…`) for names that are not plain ASCII or are long,
/// each on its own folded line.
fn parameter_text(key: &str, value: &str) -> String {
    if plain_value(value) {
        return format!(";\r\n\t{key}=\"{value}\"");
    }
    let mut encoded = String::with_capacity(value.len() * 3);
    let mut sections: Vec<String> = Vec::new();
    for byte in value.bytes() {
        let piece = if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            char::from(byte).to_string()
        } else {
            format!("%{byte:02X}")
        };
        if encoded.len() + piece.len() > 40 {
            sections.push(std::mem::take(&mut encoded));
        }
        encoded.push_str(&piece);
    }
    sections.push(encoded);
    let mut text = String::new();
    for (index, section) in sections.iter().enumerate() {
        let charset = if index == 0 { "UTF-8''" } else { "" };
        let _ = write!(text, ";\r\n\t{key}*{index}*={charset}{section}");
    }
    text
}

/// Encodes files as one `multipart/mixed` message with base64 parts.
pub struct MimeEncoder {
    line_length: usize,
    base64: Option<Base64Encoder>,
}

impl MimeEncoder {
    /// Base64 lines of `line_length` characters (at most 76).
    #[must_use]
    pub fn new(line_length: usize) -> Self {
        Self {
            line_length: (line_length.clamp(4, 76) / 4) * 4,
            base64: None,
        }
    }

    /// The header of the message and the preamble.
    ///
    /// # Errors
    /// What `out` returns.
    pub fn begin(&mut self, out: &mut dyn LineOut) -> std::io::Result<()> {
        let header = format!(
            "MIME-Version: 1.0\r\nContent-Type: multipart/mixed;\r\n\tboundary=\"{BOUNDARY}\"\r\n\r\nThis is a multi-part message in MIME format.\r\n"
        );
        for line in header.split_inclusive("\r\n") {
            out.line(line.as_bytes())?;
        }
        Ok(())
    }

    /// Starts the part of the file `name`.
    ///
    /// # Errors
    /// What `out` returns.
    pub fn begin_file(&mut self, name: &str, out: &mut dyn LineOut) -> std::io::Result<()> {
        let header = format!(
            "\r\n--{BOUNDARY}\r\nContent-Type: application/octet-stream{}\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment{}\r\n\r\n",
            parameter_text("name", name),
            parameter_text("filename", name),
        );
        for line in header.split_inclusive("\r\n") {
            out.line(line.as_bytes())?;
        }
        self.base64 = Some(Base64Encoder::new(Some(self.line_length), b"\r\n"));
        Ok(())
    }

    /// Data of the current file.
    ///
    /// # Errors
    /// What `out` returns.
    pub fn data(&mut self, data: &[u8], out: &mut dyn LineOut) -> std::io::Result<()> {
        match &mut self.base64 {
            Some(encoder) => encoder.data(data, out),
            None => Ok(()),
        }
    }

    /// Ends the part of the current file.
    ///
    /// # Errors
    /// What `out` returns.
    pub fn end_file(&mut self, out: &mut dyn LineOut) -> std::io::Result<()> {
        match self.base64.take() {
            Some(mut encoder) => encoder.finish(out),
            None => Ok(()),
        }
    }

    /// The closing boundary.
    ///
    /// # Errors
    /// What `out` returns.
    pub fn finish(&mut self, out: &mut dyn LineOut) -> std::io::Result<()> {
        self.end_file(out)?;
        out.line(format!("\r\n--{BOUNDARY}--\r\n").as_bytes())
    }
}
