//! The source of an e-mail message (RFC 5322 and MIME): header names and
//! values, quoted lines and the signature of text bodies, the borders between
//! the parts of a multipart message with each part's own headers, and attached
//! messages, which have headers again.
//!
//! The [`MailState`] says where a line stands (headers, text, signature, data
//! that is left plain), what the headers read so far say about the body, and
//! which boundaries are open. Boundaries are kept as hashes, outermost first
//! and at most [`MAX_BOUNDARIES`] of them, so the state has a fixed size; the
//! parts of more deeply nested ones are read as text. Encoded and non-text
//! bodies are only looked at for a border.

use super::scan::{skip_ws, trim_end};
use super::{LexState, Sink, TokenKind};

/// Most boundaries remembered at once (multiparts inside each other).
pub(crate) const MAX_BOUNDARIES: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Phase {
    /// Headers of the message or of a part; a file starts here.
    #[default]
    Headers,
    /// A text body (also the preamble of a multipart).
    Text,
    Signature,
    /// Encoded data, HTML and the like, and what follows the last part.
    Plain,
}

/// The header whose folded lines follow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Field {
    #[default]
    Other,
    ContentType,
    TransferEncoding,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MailState {
    phase: Phase,
    field: Field,
    /// The value of `field` has not started yet (it is on a folded line).
    pending: bool,
    /// What the headers said of the body.
    base64: bool,
    attached: bool,
    other_type: bool,
    /// Hashes of the open boundaries, outermost first; 0 ends the list.
    boundaries: [u32; MAX_BOUNDARIES],
}

pub(crate) fn lex(line: &str, state: LexState, out: &mut Sink<'_>) -> LexState {
    let mut mail = state.mail;
    let line = line.trim_end_matches('\r');
    let bytes = line.as_bytes();
    if !border(bytes, &mut mail, out) {
        match mail.phase {
            Phase::Headers => header(bytes, &mut mail, out),
            Phase::Text => text(bytes, &mut mail, out),
            Phase::Signature => out.push(0, bytes.len(), TokenKind::Comment),
            Phase::Plain => {}
        }
    }
    LexState {
        mail,
        ..LexState::default()
    }
}

/// `--boundary` or `--boundary--` of an open boundary.
fn border(bytes: &[u8], mail: &mut MailState, out: &mut Sink<'_>) -> bool {
    let end = trim_end(bytes, 0, bytes.len());
    let Some(rest) = bytes[..end].strip_prefix(b"--") else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let find = |name: &[u8]| {
        let hash = hash(name);
        mail.boundaries.iter().position(|&known| known == hash)
    };
    // The open ones first: a boundary may itself end in `--`.
    let (keep, phase) = if let Some(at) = find(rest) {
        (at + 1, Phase::Headers)
    } else if let Some(at) = rest.strip_suffix(b"--").and_then(find) {
        (at, Phase::Plain)
    } else {
        return false;
    };
    let mut boundaries = [0; MAX_BOUNDARIES];
    boundaries[..keep].copy_from_slice(&mail.boundaries[..keep]);
    *mail = MailState {
        phase,
        boundaries,
        ..MailState::default()
    };
    out.push(0, end, TokenKind::Changed);
    true
}

/// FNV-1a, never 0.
fn hash(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0x811c_9dc5_u32, |hash, &byte| {
            (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
        })
        .max(1)
}

fn header(bytes: &[u8], mail: &mut MailState, out: &mut Sink<'_>) {
    let end = bytes.len();
    if end == 0 {
        end_of_headers(mail);
        return;
    }
    if matches!(bytes[0], b' ' | b'\t') {
        let start = skip_ws(bytes, 0);
        out.push(start, end, TokenKind::String);
        value(&bytes[start..], mail);
        return;
    }
    mail.field = Field::Other;
    mail.pending = false;
    // The line that starts a message in a mailbox file.
    if bytes.starts_with(b"From ") {
        out.push(0, end, TokenKind::Comment);
        return;
    }
    let colon = bytes
        .iter()
        .position(|&byte| !byte.is_ascii_graphic() || byte == b':');
    let Some(colon) = colon.filter(|&at| at > 0 && bytes[at] == b':') else {
        return;
    };
    let name = &bytes[..colon];
    if name.eq_ignore_ascii_case(b"content-type") {
        mail.field = Field::ContentType;
        mail.pending = true;
    } else if name.eq_ignore_ascii_case(b"content-transfer-encoding") {
        mail.field = Field::TransferEncoding;
        mail.pending = true;
    }
    let start = skip_ws(bytes, colon + 1);
    out.push(0, colon, TokenKind::Key);
    out.push(colon, colon + 1, TokenKind::Punctuation);
    out.push(start, end, TokenKind::String);
    value(&bytes[start..], mail);
}

/// Takes note of what a line of the current header's value says.
fn value(bytes: &[u8], mail: &mut MailState) {
    if bytes.is_empty() {
        return;
    }
    let first = std::mem::take(&mut mail.pending);
    let token = bytes
        .split(|&byte| matches!(byte, b';' | b' ' | b'\t' | b'('))
        .next()
        .unwrap_or_default();
    match mail.field {
        Field::Other => {}
        Field::TransferEncoding => {
            if first {
                mail.base64 = token.eq_ignore_ascii_case(b"base64");
            }
        }
        Field::ContentType => {
            if first {
                let starts = |prefix: &[u8]| {
                    token
                        .get(..prefix.len())
                        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
                };
                mail.attached = token.eq_ignore_ascii_case(b"message/rfc822")
                    || token.eq_ignore_ascii_case(b"message/global");
                mail.other_type =
                    !(token.eq_ignore_ascii_case(b"text/plain") || starts(b"multipart/"));
            }
            if let Some(name) = boundary(bytes) {
                remember(&mut mail.boundaries, hash(name));
            }
        }
    }
}

/// The value of the first `boundary=` parameter in a line of a `Content-Type`
/// value, quoted or not.
fn boundary(bytes: &[u8]) -> Option<&[u8]> {
    let mut at = 0;
    while at < bytes.len() {
        let start = skip_ws(bytes, at);
        let name = bytes.get(start..start + 8);
        if name.is_some_and(|name| name.eq_ignore_ascii_case(b"boundary")) {
            let equals = skip_ws(bytes, start + 8);
            if bytes.get(equals) == Some(&b'=') {
                let from = skip_ws(bytes, equals + 1);
                let rest = &bytes[from..];
                let (rest, quoted) = match rest.strip_prefix(b"\"") {
                    Some(rest) => (rest, true),
                    None => (rest, false),
                };
                let length = rest
                    .iter()
                    .position(|&byte| {
                        if quoted {
                            byte == b'"'
                        } else {
                            matches!(byte, b';' | b' ' | b'\t')
                        }
                    })
                    .unwrap_or(rest.len());
                let found = &rest[..trim_end(rest, 0, length)];
                return (!found.is_empty()).then_some(found);
            }
        }
        // To the parameter after the next `;` outside quotes.
        let mut quoted = false;
        at = start;
        while at < bytes.len() {
            let byte = bytes[at];
            at += 1;
            match byte {
                b'"' => quoted = !quoted,
                b'\\' if quoted => at += 1,
                b';' if !quoted => break,
                _ => {}
            }
        }
    }
    None
}

fn remember(boundaries: &mut [u32; MAX_BOUNDARIES], hash: u32) {
    if let Some(slot) = boundaries
        .iter_mut()
        .find(|slot| **slot == 0 || **slot == hash)
    {
        *slot = hash;
    }
}

/// The empty line: what the body is, by what the headers said.
fn end_of_headers(mail: &mut MailState) {
    let phase = if mail.base64 {
        Phase::Plain
    } else if mail.attached {
        Phase::Headers
    } else if mail.other_type {
        Phase::Plain
    } else {
        Phase::Text
    };
    *mail = MailState {
        phase,
        boundaries: mail.boundaries,
        ..MailState::default()
    };
}

/// A line of a text body: quotes by their depth, and the signature.
fn text(bytes: &[u8], mail: &mut MailState, out: &mut Sink<'_>) {
    if bytes == b"-- " {
        mail.phase = Phase::Signature;
        out.push(0, bytes.len(), TokenKind::Comment);
        return;
    }
    if bytes.first() != Some(&b'>') {
        return;
    }
    let depth = bytes
        .iter()
        .take_while(|&&byte| byte == b'>' || byte == b' ')
        .filter(|&&byte| byte == b'>')
        .count();
    let kind = if depth == 1 {
        TokenKind::Keyword
    } else {
        TokenKind::Tag
    };
    out.push(0, bytes.len(), kind);
}
