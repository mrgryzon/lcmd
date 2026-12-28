//! JSON and JSONC (comments; trailing commas need no support in a lexer).
//!
//! A string followed by a colon is a key, other strings are values. A string
//! never goes over a line break; only a `/* */` comment (JSONC) does.
//!
//! For logs ([`lex_log`]) the value of a key that names a level (`level`,
//! `severity`, ...) gets the colour of that level.

use super::log::level;
use super::scan::{is_word, is_ws, scan_quoted, skip_ws};
use super::{Carry, LexState, Sink, TokenKind};

pub(crate) fn lex(comments: bool, line: &str, state: LexState, out: &mut Sink<'_>) -> LexState {
    lex_with(comments, false, line, state, out)
}

/// A line of a log that holds a JSON object (JSON lines): as JSON, with the
/// values of level keys in the colours of the levels.
pub(crate) fn lex_log(line: &str, state: LexState, out: &mut Sink<'_>) -> LexState {
    lex_with(false, true, line, state, out)
}

fn lex_with(
    comments: bool,
    levels: bool,
    line: &str,
    state: LexState,
    out: &mut Sink<'_>,
) -> LexState {
    let bytes = line.as_bytes();
    let end = bytes.len();
    let mut at = 0;
    if state.carry == Carry::Block {
        let stop = block_comment_end(bytes, 0);
        out.push(0, stop.unwrap_or(end), TokenKind::Comment);
        match stop {
            Some(stop) => at = stop,
            None => return state,
        }
    }
    // The level key whose value comes next, if the last key was one.
    let mut level_key = None;
    while at < end {
        let byte = bytes[at];
        if levels && matches!(byte, b',' | b'{' | b'[' | b'}' | b']') {
            level_key = None;
        }
        match byte {
            _ if is_ws(byte) => at += 1,
            b'"' => {
                let (stop, _) = scan_quoted(bytes, at, true);
                let next = skip_ws(bytes, stop);
                let inner = bytes
                    .get(at + 1..stop.saturating_sub(1))
                    .unwrap_or_default();
                let kind = if bytes.get(next) == Some(&b':') {
                    if levels {
                        level_key = level::json_key(inner);
                    }
                    TokenKind::Key
                } else {
                    level_key
                        .take()
                        .and_then(|key| level::json_string(key, inner))
                        .unwrap_or(TokenKind::String)
                };
                out.push(at, stop, kind);
                at = stop;
            }
            b'/' if comments && bytes.get(at + 1) == Some(&b'/') => {
                out.push(at, end, TokenKind::Comment);
                at = end;
            }
            b'/' if comments && bytes.get(at + 1) == Some(&b'*') => {
                let stop = block_comment_end(bytes, at + 2);
                out.push(at, stop.unwrap_or(end), TokenKind::Comment);
                match stop {
                    Some(stop) => at = stop,
                    None => {
                        return LexState {
                            carry: Carry::Block,
                            depth: 1,
                            ..LexState::default()
                        };
                    }
                }
            }
            b'{' | b'}' | b'[' | b']' | b',' | b':' => {
                out.push(at, at + 1, TokenKind::Punctuation);
                at += 1;
            }
            b'-' | b'+' | b'0'..=b'9' => {
                let stop = number_end(bytes, at);
                let kind = level_key
                    .take()
                    .and_then(|key| level::json_number(key, &bytes[at..stop]))
                    .unwrap_or(TokenKind::Number);
                out.push(at, stop, kind);
                at = stop;
            }
            _ if is_word(byte) => {
                let stop = word_end(bytes, at);
                let word = &bytes[at..stop];
                let next = skip_ws(bytes, stop);
                if matches!(word, b"true" | b"false" | b"null") {
                    out.push(at, stop, TokenKind::Keyword);
                } else if comments && bytes.get(next) == Some(&b':') {
                    // JSON5-style bare key.
                    out.push(at, stop, TokenKind::Key);
                }
                at = stop;
            }
            _ => at += 1,
        }
    }
    LexState::default()
}

/// The index after `*/` at or after `from`.
fn block_comment_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut at = from;
    while at + 1 < bytes.len() {
        if bytes[at] == b'*' && bytes[at + 1] == b'/' {
            return Some(at + 2);
        }
        at += 1;
    }
    None
}

fn number_end(bytes: &[u8], from: usize) -> usize {
    let mut at = from + 1;
    while at < bytes.len()
        && (bytes[at].is_ascii_alphanumeric() || matches!(bytes[at], b'.' | b'+' | b'-' | b'_'))
    {
        at += 1;
    }
    at
}

fn word_end(bytes: &[u8], from: usize) -> usize {
    let mut at = from;
    while at < bytes.len() && is_word(bytes[at]) {
        at += 1;
    }
    at
}
