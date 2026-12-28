//! YAML: comments, document markers, block sequences, keys, anchors, aliases
//! and tags, quoted and plain scalars, block scalars (`|` and `>`, with the
//! indent of their parent node kept in the state) and flow collections.
//!
//! This is a line lexer, not a parser: a plain scalar that continues on the
//! next line is shown unstyled, and a `key:` is recognised by its colon.

use super::scan::{is_bool_word, is_ws, looks_numeric, scan_string_body, skip_ws, trim_end};
use super::{Carry, LexState, Sink, TokenKind};

pub(crate) fn lex(line: &str, mut state: LexState, out: &mut Sink<'_>) -> LexState {
    let bytes = line.as_bytes();
    let end = bytes.len();
    let mut at = 0;
    match state.carry {
        Carry::Scalar => {
            let first = skip_ws(bytes, 0);
            if first == end {
                return state;
            }
            if first > usize::from(state.indent) {
                out.push(first, trim_end(bytes, first, end), TokenKind::String);
                return state;
            }
            state.carry = Carry::None;
        }
        Carry::String => {
            let (stop, closed) = scan_string_body(bytes, 0, state.quote, state.quote == b'"');
            // A single-quoted scalar escapes its quote by doubling it.
            out.push(0, stop, TokenKind::String);
            if !closed {
                return state;
            }
            state.carry = Carry::None;
            at = stop;
        }
        _ => {}
    }
    if at == 0 {
        let first = skip_ws(bytes, 0);
        if first == 0 {
            if bytes.first() == Some(&b'%') {
                out.push(0, trim_end(bytes, 0, end), TokenKind::Keyword);
                return state;
            }
            let marker = bytes.starts_with(b"---") || bytes.starts_with(b"...");
            if marker && bytes.get(3).is_none_or(|&byte| is_ws(byte)) {
                out.push(0, 3, TokenKind::Keyword);
                at = 3;
            }
        }
    }
    let mut node_col = 0;
    let mut in_value = false;
    while at < end {
        let byte = bytes[at];
        let flow = state.depth > 0;
        match byte {
            _ if is_ws(byte) => at += 1,
            b'#' if at == 0 || is_ws(bytes[at - 1]) => {
                out.push(at, end, TokenKind::Comment);
                at = end;
            }
            b'-' if is_indicator(bytes, at) && !flow => {
                out.push(at, at + 1, TokenKind::Punctuation);
                node_col = at;
                in_value = false;
                at += 1;
            }
            b'?' if is_indicator(bytes, at) && !flow => {
                out.push(at, at + 1, TokenKind::Punctuation);
                at += 1;
            }
            b':' if is_indicator(bytes, at) || (flow && at + 1 >= end) => {
                out.push(at, at + 1, TokenKind::Punctuation);
                in_value = true;
                at += 1;
            }
            b'[' | b'{' => {
                out.push(at, at + 1, TokenKind::Punctuation);
                state.depth = state.depth.saturating_add(1);
                in_value = false;
                at += 1;
            }
            b']' | b'}' if flow => {
                out.push(at, at + 1, TokenKind::Punctuation);
                state.depth -= 1;
                in_value = false;
                at += 1;
            }
            b',' if flow => {
                out.push(at, at + 1, TokenKind::Punctuation);
                in_value = false;
                at += 1;
            }
            b'&' | b'*' | b'!' => {
                let stop = token_end(bytes, at + 1, flow);
                out.push(at, stop.max(at + 1), TokenKind::Tag);
                at = stop.max(at + 1);
            }
            b'|' | b'>' if in_value || node_col_is_start(bytes, at) => {
                let stop = header_end(bytes, at);
                if stop > at && rest_is_blank_or_comment(bytes, stop) {
                    out.push(at, stop, TokenKind::Punctuation);
                    state.carry = Carry::Scalar;
                    state.indent = u16::try_from(node_col).unwrap_or(u16::MAX);
                    at = stop;
                } else {
                    at = plain(bytes, at, &mut in_value, &mut node_col, flow, out);
                }
            }
            b'"' | b'\'' => {
                let (stop, closed) = scan_string_body(bytes, at + 1, byte, byte == b'"');
                let after = skip_ws(bytes, stop);
                let is_key = closed
                    && !in_value
                    && bytes.get(after) == Some(&b':')
                    && (after + 1 >= end || is_ws(bytes[after + 1]) || flow);
                if is_key {
                    node_col = at;
                }
                out.push(
                    at,
                    stop,
                    if is_key {
                        TokenKind::Key
                    } else {
                        TokenKind::String
                    },
                );
                if !closed {
                    state.carry = Carry::String;
                    state.quote = byte;
                    return state;
                }
                at = stop;
            }
            _ => at = plain(bytes, at, &mut in_value, &mut node_col, flow, out),
        }
    }
    state
}

/// A `-`, `?` or `:` that is an indicator: followed by white space or the end.
fn is_indicator(bytes: &[u8], at: usize) -> bool {
    bytes.get(at + 1).is_none_or(|&byte| is_ws(byte))
}

/// Whether only white space precedes `at` (a block scalar header may open a
/// line of its own after `- `).
fn node_col_is_start(bytes: &[u8], at: usize) -> bool {
    bytes[..at].iter().all(|&byte| is_ws(byte) || byte == b'-')
}

/// The end of a block scalar header: `|` or `>`, then `+`, `-` and digits.
fn header_end(bytes: &[u8], at: usize) -> usize {
    let mut stop = at + 1;
    while stop < bytes.len() && (matches!(bytes[stop], b'+' | b'-') || bytes[stop].is_ascii_digit())
    {
        stop += 1;
    }
    stop
}

fn rest_is_blank_or_comment(bytes: &[u8], from: usize) -> bool {
    let at = skip_ws(bytes, from);
    at >= bytes.len() || (bytes[at] == b'#' && (at == from || is_ws(bytes[at - 1])))
}

/// The end of an anchor, alias or tag name.
fn token_end(bytes: &[u8], from: usize, flow: bool) -> usize {
    let mut at = from;
    while at < bytes.len()
        && !is_ws(bytes[at])
        && !(flow && matches!(bytes[at], b',' | b']' | b'}' | b'[' | b'{'))
    {
        at += 1;
    }
    at
}

/// A plain scalar starting at `at`: a key when a `:` indicator follows,
/// otherwise a value. Returns the index after it.
fn plain(
    bytes: &[u8],
    at: usize,
    in_value: &mut bool,
    node_col: &mut usize,
    flow: bool,
    out: &mut Sink<'_>,
) -> usize {
    let end = bytes.len();
    let mut stop = at;
    let mut key_end = None;
    while stop < end {
        let byte = bytes[stop];
        if byte == b':'
            && (stop + 1 >= end
                || is_ws(bytes[stop + 1])
                || (flow && matches!(bytes[stop + 1], b',' | b']' | b'}')))
        {
            key_end = Some(stop);
            break;
        }
        if byte == b'#' && stop > at && is_ws(bytes[stop - 1]) {
            break;
        }
        if flow && matches!(byte, b',' | b']' | b'}' | b'[' | b'{') {
            break;
        }
        stop += 1;
    }
    if let Some(colon) = key_end.filter(|_| !*in_value || flow) {
        let key_stop = trim_end(bytes, at, colon);
        out.push(at, key_stop, TokenKind::Key);
        *node_col = at;
        // An empty key (a colon right after a flow indicator): step over it.
        return key_stop.max(at + 1);
    }
    let value_end = trim_end(bytes, at, stop);
    let word = &bytes[at..value_end];
    if looks_numeric(word)
        || matches!(
            word,
            b".inf" | b"-.inf" | b"+.inf" | b".nan" | b".Inf" | b".NaN"
        )
    {
        out.push(at, value_end, TokenKind::Number);
    } else if is_bool_word(word) || word == b"~" {
        out.push(at, value_end, TokenKind::Keyword);
    }
    *in_value = true;
    stop.max(at + 1)
}
