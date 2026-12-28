//! Sieve mail filters (RFC 5228) as Dovecot's Pigeonhole reads them: `#` and
//! `/* */` comments, quoted strings (which may span lines), multi-line `text:`
//! strings, numbers with `K`, `M` or `G`, tagged arguments (`:contains`) and
//! the commands and tests of the base language and its extensions.
//!
//! What spans lines lives in the [`LexState`]: a block comment (they do not
//! nest) is [`Carry::Block`], an open quoted string [`Carry::String`], and the
//! body of a `text:` string [`Carry::Heredoc`] with the end word `.` (the line
//! that holds only a dot).

use super::scan::{find, is_word, is_word_start, next_char, skip_ws};
use super::{Carry, LexState, Sink, TokenKind, Word};

/// Commands and tests, compared without regard to case: those of RFC 5228,
/// of the extensions registered by their RFCs (3894 to 9671) and of
/// Pigeonhole's `vnd.dovecot.*` extensions. Tagged arguments are told by
/// their `:`, and capability names only occur inside strings.
const KEYWORDS: &[&str] = &[
    // Controls.
    "break",
    "else",
    "elsif",
    "error",
    "foreverypart",
    "global",
    "if",
    "include",
    "require",
    "return",
    "stop",
    // Actions.
    "addflag",
    "addheader",
    "convert",
    "deleteheader",
    "discard",
    "enclose",
    "ereject",
    "extracttext",
    "fileinto",
    "keep",
    "notify",
    "processcalendar",
    "redirect",
    "reject",
    "removeflag",
    "replace",
    "set",
    "setflag",
    "vacation",
    // Tests.
    "address",
    "allof",
    "anyof",
    "body",
    "currentdate",
    "date",
    "duplicate",
    "envelope",
    "environment",
    "exists",
    "false",
    "hasflag",
    "header",
    "ihave",
    "mailboxexists",
    "mailboxidexists",
    "metadata",
    "metadataexists",
    "not",
    "notify_method_capability",
    "servermetadata",
    "servermetadataexists",
    "size",
    "spamtest",
    "specialuse_exists",
    "string",
    "true",
    "valid_ext_list",
    "valid_notify_method",
    "virustest",
    // Dovecot (`vnd.dovecot.*`).
    "debug_log",
    "execute",
    "filter",
    "pipe",
    "report",
];

pub(crate) fn lex(line: &str, mut state: LexState, out: &mut Sink<'_>) -> LexState {
    let bytes = line.as_bytes();
    let end = bytes.len();
    let mut at = 0;
    match state.carry {
        Carry::Heredoc => {
            // Dot-stuffed lines (`..`) belong to the string.
            if matches!(bytes, b"." | b".\r") {
                out.push(0, end, TokenKind::String);
                return LexState::default();
            }
            let mut from = 0;
            let mut at = 0;
            while at < end {
                if let Some(stop) = variable_end(bytes, at) {
                    out.push(from, at, TokenKind::String);
                    out.push(at, stop, TokenKind::Tag);
                    from = stop;
                    at = stop;
                } else {
                    at += 1;
                }
            }
            out.push(from, end, TokenKind::String);
            return state;
        }
        Carry::Block => {
            let Some(index) = find(bytes, 0, b"*/") else {
                out.push(0, end, TokenKind::Comment);
                return state;
            };
            at = index + 2;
            out.push(0, at, TokenKind::Comment);
            state = LexState::default();
        }
        Carry::String => {
            let (stop, closed) = quoted(bytes, 0, 0, out);
            if !closed {
                return state;
            }
            at = stop;
            state = LexState::default();
        }
        _ => {}
    }
    while at < end {
        let byte = bytes[at];
        match byte {
            b'#' => {
                out.push(at, end, TokenKind::Comment);
                break;
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                let Some(index) = find(bytes, at + 2, b"*/") else {
                    out.push(at, end, TokenKind::Comment);
                    return LexState {
                        carry: Carry::Block,
                        depth: 1,
                        ..LexState::default()
                    };
                };
                out.push(at, index + 2, TokenKind::Comment);
                at = index + 2;
            }
            b'"' => {
                let (stop, closed) = quoted(bytes, at, at + 1, out);
                if !closed {
                    return LexState {
                        carry: Carry::String,
                        quote: b'"',
                        ..LexState::default()
                    };
                }
                at = stop;
            }
            b':' if bytes.get(at + 1).copied().is_some_and(is_word_start) => {
                let stop = word_end(bytes, at + 1);
                out.push(at, stop, TokenKind::Key);
                at = stop;
            }
            b'0'..=b'9' => {
                let stop = word_end(bytes, at);
                if is_number(&bytes[at..stop]) {
                    out.push(at, stop, TokenKind::Number);
                }
                at = stop;
            }
            b'(' | b')' | b'[' | b']' | b'{' | b'}' | b',' | b';' => {
                out.push(at, at + 1, TokenKind::Punctuation);
                at += 1;
            }
            _ if is_word_start(byte) => {
                let stop = word_end(bytes, at);
                let word = &bytes[at..stop];
                if word.eq_ignore_ascii_case(b"text") && opens_multiline(bytes, stop) {
                    out.push(at, stop + 1, TokenKind::Keyword);
                    let rest = skip_ws(bytes, stop + 1);
                    out.push(rest, end, TokenKind::Comment);
                    return LexState {
                        carry: Carry::Heredoc,
                        word: Word::new(b"."),
                        ..LexState::default()
                    };
                }
                if KEYWORDS
                    .iter()
                    .any(|keyword| word.eq_ignore_ascii_case(keyword.as_bytes()))
                {
                    out.push(at, stop, TokenKind::Keyword);
                }
                at = stop;
            }
            _ => at = next_char(bytes, at),
        }
    }
    state
}

fn word_end(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len() && is_word(bytes[at]) {
        at += 1;
    }
    at
}

/// Digits, then at most one of `K`, `M` and `G`.
fn is_number(word: &[u8]) -> bool {
    let digits = match word.split_last() {
        Some((b'k' | b'K' | b'm' | b'M' | b'g' | b'G', rest)) => rest,
        _ => word,
    };
    !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
}

/// Whether what follows the word `text`, which ends at `stop`, starts a
/// multi-line string: a colon, then only white space and a `#` comment.
fn opens_multiline(bytes: &[u8], stop: usize) -> bool {
    if bytes.get(stop) != Some(&b':') {
        return false;
    }
    let rest = skip_ws(bytes, stop + 1);
    matches!(bytes.get(rest), None | Some(b'#'))
}

/// Colours a quoted string that starts at `start` and whose body goes on at
/// `from`, with its `${variables}`. Returns the index after the closing quote
/// (or the line length) and whether it closed.
fn quoted(bytes: &[u8], start: usize, from: usize, out: &mut Sink<'_>) -> (usize, bool) {
    let end = bytes.len();
    let mut shown = start;
    let mut at = from;
    while at < end {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => {
                out.push(shown, at + 1, TokenKind::String);
                return (at + 1, true);
            }
            _ => {
                if let Some(stop) = variable_end(bytes, at) {
                    out.push(shown, at, TokenKind::String);
                    out.push(at, stop, TokenKind::Tag);
                    shown = stop;
                    at = stop;
                } else {
                    at += 1;
                }
            }
        }
    }
    out.push(shown, end, TokenKind::String);
    (end, false)
}

/// The end of a `${name}` (also `${1}` and `${namespace.name}`) that starts at
/// `at`. A name has no `$`, so the searches of a line never overlap.
fn variable_end(bytes: &[u8], at: usize) -> Option<usize> {
    if !bytes[at..].starts_with(b"${") {
        return None;
    }
    let name = at + 2;
    let mut stop = name;
    while stop < bytes.len()
        && (bytes[stop].is_ascii_alphanumeric() || matches!(bytes[stop], b'_' | b'.'))
    {
        stop += 1;
    }
    (stop > name && bytes.get(stop) == Some(&b'}')).then_some(stop + 1)
}
