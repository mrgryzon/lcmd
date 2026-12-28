//! TOML: tables, keys (bare, quoted, dotted), strings (basic, literal and the
//! multi-line forms), numbers and dates, booleans, arrays and inline tables.
//!
//! The state holds a multi-line string (`"""` or `'''`) and the brackets of an
//! array or inline table that is still open at the end of the line (up to 16
//! levels are told apart; deeper ones count as arrays).

use super::scan::{is_word, is_ws, scan_quoted, scan_triple, skip_ws};
use super::{Carry, LexState, Sink, TokenKind};

/// Brackets whose kind is remembered in [`LexState::braces`].
const TRACKED_DEPTH: u8 = 16;

pub(crate) fn lex(line: &str, mut state: LexState, out: &mut Sink<'_>) -> LexState {
    let bytes = line.as_bytes();
    let end = bytes.len();
    let mut at = 0;
    if state.carry == Carry::String {
        let (stop, closed) = scan_triple(bytes, 0, state.quote, state.quote == b'"');
        out.push(0, stop, TokenKind::String);
        if !closed {
            return state;
        }
        state.carry = Carry::None;
        state.quote = 0;
        at = stop;
    }
    // Where a key may start: at the start of a statement, or after `{` and `,`
    // inside an inline table.
    let mut expect_key = state.depth == 0 || innermost_is_brace(state);
    let statement_start = state.depth == 0 && at == 0;
    while at < end {
        let byte = bytes[at];
        match byte {
            _ if is_ws(byte) => at += 1,
            b'#' => {
                out.push(at, end, TokenKind::Comment);
                at = end;
            }
            b'[' if statement_start && skip_ws(bytes, 0) == at => {
                at = table_header(bytes, at, out);
                expect_key = false;
            }
            b'[' | b'{' => {
                out.push(at, at + 1, TokenKind::Punctuation);
                push_bracket(&mut state, byte == b'{');
                expect_key = byte == b'{';
                at += 1;
            }
            b']' | b'}' => {
                out.push(at, at + 1, TokenKind::Punctuation);
                pop_bracket(&mut state);
                expect_key = false;
                at += 1;
            }
            b',' => {
                out.push(at, at + 1, TokenKind::Punctuation);
                expect_key = state.depth > 0 && innermost_is_brace(state);
                at += 1;
            }
            b'=' => {
                out.push(at, at + 1, TokenKind::Punctuation);
                expect_key = false;
                at += 1;
            }
            b'.' => {
                out.push(at, at + 1, TokenKind::Punctuation);
                at += 1;
            }
            b'"' | b'\'' => {
                if bytes[at..].starts_with(&[byte, byte, byte]) {
                    let (stop, closed) = scan_triple(bytes, at + 3, byte, byte == b'"');
                    out.push(at, stop, TokenKind::String);
                    if !closed {
                        state.carry = Carry::String;
                        state.quote = byte;
                        return state;
                    }
                    at = stop;
                } else {
                    let (stop, _) = scan_quoted(bytes, at, byte == b'"');
                    let kind = if expect_key {
                        TokenKind::Key
                    } else {
                        TokenKind::String
                    };
                    out.push(at, stop, kind);
                    at = stop;
                }
            }
            _ if expect_key && (is_word(byte) || byte == b'-') => {
                let stop = bare_end(bytes, at);
                out.push(at, stop, TokenKind::Key);
                at = stop;
            }
            b'0'..=b'9' | b'+' | b'-' => {
                let stop = value_word_end(bytes, at);
                out.push(at, stop, TokenKind::Number);
                at = stop;
            }
            _ if is_word(byte) => {
                let stop = bare_end(bytes, at);
                match &bytes[at..stop] {
                    b"true" | b"false" => out.push(at, stop, TokenKind::Keyword),
                    b"inf" | b"nan" => out.push(at, stop, TokenKind::Number),
                    _ => {}
                }
                at = stop;
            }
            _ => at += 1,
        }
    }
    state
}

/// `[table]` or `[[array]]` starting at `open`: brackets are punctuation, the
/// dotted name a tag. Returns the index after the closing bracket(s).
fn table_header(bytes: &[u8], open: usize, out: &mut Sink<'_>) -> usize {
    let end = bytes.len();
    let double = bytes.get(open + 1) == Some(&b'[');
    let name_start = open + if double { 2 } else { 1 };
    out.push(open, name_start, TokenKind::Punctuation);
    let mut at = name_start;
    while at < end && bytes[at] != b']' {
        if matches!(bytes[at], b'"' | b'\'') {
            at = scan_quoted(bytes, at, bytes[at] == b'"').0;
        } else {
            at += 1;
        }
    }
    out.push(name_start, at, TokenKind::Tag);
    let close = if double && bytes.get(at + 1) == Some(&b']') {
        2
    } else {
        1
    };
    let close_end = (at + close).min(end);
    out.push(at, close_end, TokenKind::Punctuation);
    close_end
}

fn bare_end(bytes: &[u8], from: usize) -> usize {
    let mut at = from;
    while at < bytes.len() && (is_word(bytes[at]) || bytes[at] == b'-') {
        at += 1;
    }
    at
}

/// A number or date-time: digits, letters, and `: . + - _`; a space between
/// a date and a time is left to the next token.
fn value_word_end(bytes: &[u8], from: usize) -> usize {
    let mut at = from + 1;
    while at < bytes.len()
        && (bytes[at].is_ascii_alphanumeric()
            || matches!(bytes[at], b':' | b'.' | b'+' | b'-' | b'_'))
    {
        at += 1;
    }
    at
}

fn innermost_is_brace(state: LexState) -> bool {
    state.depth > 0 && state.depth <= TRACKED_DEPTH && state.braces & 1 == 1
}

fn push_bracket(state: &mut LexState, brace: bool) {
    state.depth = state.depth.saturating_add(1);
    if state.depth <= TRACKED_DEPTH {
        state.braces = (state.braces << 1) | u16::from(brace);
    }
}

fn pop_bracket(state: &mut LexState) {
    if state.depth == 0 {
        return;
    }
    if state.depth <= TRACKED_DEPTH {
        state.braces >>= 1;
    }
    state.depth -= 1;
}
