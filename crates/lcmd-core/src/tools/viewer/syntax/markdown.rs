//! Markdown: headings, emphasis, links, inline code, lists, quotes, tables and
//! fenced code blocks, whose lines are lexed by the language named after the
//! fence when it is known (and shown as a string when not).
//!
//! The state holds the open fence (its byte and length), the language of its
//! lines and that language's own state (`inner` and the other fields), or an
//! open HTML comment ([`Carry::Block`]). Inline markup is found within one
//! line; a span (emphasis, link, tag) is looked for in at most [`WINDOW`]
//! bytes, so a line of unclosed openers stays linear. Code spans use a record
//! of the backtick runs that found no closing run.

use super::language::{LANGUAGES, language_for_info};
use super::scan::{find, is_word, is_ws, next_char, skip_ws, trim_end};
use super::{Carry, LexState, Sink, TokenKind};

/// How far ahead emphasis, a link or an HTML tag is looked for.
const WINDOW: usize = 512;

pub(crate) fn lex(line: &str, state: LexState, out: &mut Sink<'_>) -> LexState {
    let bytes = line.as_bytes();
    match state.carry {
        Carry::Fence => fence_line(bytes, state, out),
        Carry::Block => {
            if let Some(index) = find(bytes, 0, b"-->") {
                out.push(0, index + 3, TokenKind::Comment);
                inline(bytes, index + 3, false, out);
                LexState::default()
            } else {
                out.push(0, bytes.len(), TokenKind::Comment);
                state
            }
        }
        _ => block_line(bytes, out),
    }
}

/// A line inside a fenced code block.
fn fence_line(bytes: &[u8], state: LexState, out: &mut Sink<'_>) -> LexState {
    let start = skip_ws(bytes, 0);
    let run = bytes[start..]
        .iter()
        .take_while(|&&byte| byte == state.fence)
        .count();
    if run >= usize::from(state.fence_len) && skip_ws(bytes, start + run) == bytes.len() {
        out.push(start, start + run, TokenKind::Punctuation);
        return LexState::default();
    }
    let language = usize::from(state.lang)
        .checked_sub(1)
        .and_then(|index| LANGUAGES.get(index));
    let Some(language) = language else {
        out.push(0, bytes.len(), TokenKind::String);
        return state;
    };
    let inner = LexState {
        carry: state.inner,
        quote: state.quote,
        depth: state.depth,
        braces: state.braces,
        indent: state.indent,
        aux: state.aux,
        word: state.word,
        sep: state.sep,
        raw: state.raw,
        embed: state.embed,
        mail: state.mail,
        ..LexState::default()
    };
    let line = std::str::from_utf8(bytes).unwrap_or("");
    let next = language.family.lex(line, inner, out);
    LexState {
        carry: Carry::Fence,
        inner: next.carry,
        quote: next.quote,
        depth: next.depth,
        braces: next.braces,
        indent: next.indent,
        aux: next.aux,
        raw: next.raw,
        embed: next.embed,
        word: next.word,
        fence: state.fence,
        fence_len: state.fence_len,
        lang: state.lang,
        sep: next.sep,
        mail: next.mail,
    }
}

/// A line outside code: block markers first, then inline markup.
fn block_line(bytes: &[u8], out: &mut Sink<'_>) -> LexState {
    let end = bytes.len();
    let mut at = skip_ws(bytes, 0);
    if at == end {
        return LexState::default();
    }
    // Quote markers, possibly several.
    while bytes[at] == b'>' {
        out.push(at, at + 1, TokenKind::Punctuation);
        at = skip_ws(bytes, at + 1);
        if at == end {
            return LexState::default();
        }
    }
    let stop = trim_end(bytes, at, end);
    if is_rule(&bytes[at..stop]) || is_table_rule(&bytes[at..stop]) {
        out.push(at, stop, TokenKind::Punctuation);
        return LexState::default();
    }
    let first = bytes[at];
    if first == b'#' {
        let level = bytes[at..].iter().take_while(|&&byte| byte == b'#').count();
        if level <= 6 && (at + level == end || is_ws(bytes[at + level])) {
            heading(bytes, at, level, out);
            return LexState::default();
        }
    }
    if matches!(first, b'`' | b'~') {
        let run = bytes[at..]
            .iter()
            .take_while(|&&byte| byte == first)
            .count();
        let info_from = skip_ws(bytes, at + run);
        // A backtick fence's info string has no backtick.
        if run >= 3 && !(first == b'`' && bytes[info_from..].contains(&b'`')) {
            return open_fence(bytes, at, run, info_from, out);
        }
    }
    if bytes[at..].starts_with(b"<!--") {
        if let Some(index) = find(bytes, at + 4, b"-->") {
            out.push(at, index + 3, TokenKind::Comment);
            inline(bytes, index + 3, false, out);
            return LexState::default();
        }
        out.push(at, end, TokenKind::Comment);
        return LexState {
            carry: Carry::Block,
            depth: 1,
            ..LexState::default()
        };
    }
    if let Some(marker) = list_marker(bytes, at) {
        out.push(at, at + marker, TokenKind::Punctuation);
        at = skip_ws(bytes, at + marker);
        // A task box.
        if bytes[at..].starts_with(b"[ ] ")
            || bytes[at..].starts_with(b"[x] ")
            || bytes[at..].starts_with(b"[X] ")
        {
            out.push(at, at + 3, TokenKind::Keyword);
            at += 4;
        }
    } else if first == b'[' && reference_definition(bytes, at, out) {
        return LexState::default();
    }
    let table = bytes.get(at) == Some(&b'|');
    inline(bytes, at, table, out);
    LexState::default()
}

/// A line made of one rule character (and spaces): a thematic break or the
/// underline of a heading.
fn is_rule(text: &[u8]) -> bool {
    let Some(&first) = text.first() else {
        return false;
    };
    if !matches!(first, b'-' | b'*' | b'_' | b'=') {
        return false;
    }
    let count = text
        .iter()
        .fold(0, |count, &byte| count + usize::from(byte == first));
    let needed = if first == b'=' { 1 } else { 3 };
    count >= needed && text.iter().all(|&byte| byte == first || is_ws(byte))
}

/// The separator row of a table: `|---|:---:|`.
fn is_table_rule(text: &[u8]) -> bool {
    text.contains(&b'|')
        && text.contains(&b'-')
        && text
            .iter()
            .all(|&byte| matches!(byte, b'|' | b'-' | b':' | b' ' | b'\t'))
}

fn heading(bytes: &[u8], at: usize, level: usize, out: &mut Sink<'_>) {
    out.push(at, at + level, TokenKind::Punctuation);
    let text = skip_ws(bytes, at + level);
    let end = trim_end(bytes, text, bytes.len());
    let mut body_end = end;
    while body_end > text && bytes[body_end - 1] == b'#' {
        body_end -= 1;
    }
    if body_end < end && (body_end == text || is_ws(bytes[body_end - 1])) {
        out.push(text, trim_end(bytes, text, body_end), TokenKind::Tag);
        out.push(body_end, end, TokenKind::Punctuation);
    } else {
        out.push(text, end, TokenKind::Tag);
    }
}

fn open_fence(
    bytes: &[u8],
    at: usize,
    run: usize,
    info_from: usize,
    out: &mut Sink<'_>,
) -> LexState {
    let end = bytes.len();
    out.push(at, at + run, TokenKind::Punctuation);
    let info_end = trim_end(bytes, info_from, end);
    out.push(info_from, info_end, TokenKind::Tag);
    let info = std::str::from_utf8(&bytes[info_from..info_end]).unwrap_or("");
    LexState {
        carry: Carry::Fence,
        fence: bytes[at],
        fence_len: u8::try_from(run).unwrap_or(u8::MAX),
        lang: language_for_info(info),
        ..LexState::default()
    }
}

/// The length of the list marker at `at` (`-`, `*`, `+`, `1.`, `1)`), if the
/// line has one.
fn list_marker(bytes: &[u8], at: usize) -> Option<usize> {
    let after = |len: usize| bytes.get(at + len).is_none_or(|&byte| is_ws(byte));
    match bytes[at] {
        b'-' | b'*' | b'+' if after(1) => Some(1),
        b'0'..=b'9' => {
            let digits = bytes[at..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            (digits <= 9
                && matches!(bytes.get(at + digits), Some(b'.' | b')'))
                && after(digits + 1))
            .then_some(digits + 1)
        }
        _ => None,
    }
}

/// `[label]: url "title"` at `at`.
fn reference_definition(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> bool {
    let limit = bytes.len().min(at + 128);
    let Some(close) = bytes[at..limit].iter().position(|&byte| byte == b']') else {
        return false;
    };
    let close = at + close;
    if bytes.get(close + 1) != Some(&b':') {
        return false;
    }
    out.push(at, close + 1, TokenKind::Key);
    out.push(close + 1, close + 2, TokenKind::Punctuation);
    let url = skip_ws(bytes, close + 2);
    out.push(url, trim_end(bytes, url, bytes.len()), TokenKind::String);
    true
}

/// Inline markup of the text from `from` to the end of the line.
fn inline(bytes: &[u8], from: usize, table: bool, out: &mut Sink<'_>) {
    let end = bytes.len();
    let mut at = from;
    // Runs of backticks of these lengths have no closing run on the line.
    let mut no_code_close = 0_u32;
    while at < end {
        let byte = bytes[at];
        match byte {
            b'\\' => {
                at = if at + 1 >= end {
                    end
                } else {
                    next_char(bytes, at + 1)
                }
            }
            b'`' => {
                let run = bytes[at..].iter().take_while(|&&b| b == b'`').count();
                if run < 32 && no_code_close & (1 << run) == 0 {
                    if let Some(close) = code_close(bytes, at + run, run) {
                        out.push(at, close + run, TokenKind::String);
                        at = close + run;
                        continue;
                    }
                    no_code_close |= 1 << run;
                }
                at += run;
            }
            b'*' | b'_' => {
                let run = bytes[at..].iter().take_while(|&&b| b == byte).count();
                if let Some(close) = emphasis_close(bytes, at, run) {
                    let kind = if run >= 2 {
                        TokenKind::Keyword
                    } else {
                        TokenKind::Number
                    };
                    out.push(at, at + run, TokenKind::Punctuation);
                    out.push(at + run, close, kind);
                    out.push(close, close + run, TokenKind::Punctuation);
                    at = close + run;
                } else {
                    at += run;
                }
            }
            b'!' if bytes.get(at + 1) == Some(&b'[') => {
                out.push(at, at + 1, TokenKind::Punctuation);
                at += 1;
            }
            b'[' => at = link(bytes, at, out),
            b'<' => at = html_inline(bytes, at, out),
            b'|' if table => {
                out.push(at, at + 1, TokenKind::Punctuation);
                at += 1;
            }
            _ => at = next_char(bytes, at),
        }
    }
}

/// The start of the backtick run of length `run` that closes a code span whose
/// text starts at `from`.
fn code_close(bytes: &[u8], from: usize, run: usize) -> Option<usize> {
    let mut at = from;
    while at < bytes.len() {
        if bytes[at] == b'`' {
            let length = bytes[at..].iter().take_while(|&&b| b == b'`').count();
            if length == run {
                return Some(at);
            }
            at += length;
        } else {
            at += 1;
        }
    }
    None
}

/// The start of the run that closes the emphasis opened by the run of `run`
/// bytes at `at`.
fn emphasis_close(bytes: &[u8], at: usize, run: usize) -> Option<usize> {
    let byte = bytes[at];
    if run > 3 {
        return None;
    }
    let first = at + run;
    if bytes.get(first).is_none_or(|&next| is_ws(next)) {
        return None;
    }
    if byte == b'_' && at > 0 && is_word(bytes[at - 1]) {
        return None;
    }
    let limit = bytes.len().min(first + WINDOW);
    let mut index = first;
    while index < limit {
        let current = bytes[index];
        if current == b'\\' {
            index += 2;
        } else if current == byte {
            let length = bytes[index..].iter().take_while(|&&b| b == byte).count();
            let after = bytes.get(index + length);
            let intraword = byte == b'_' && after.is_some_and(|&next| is_word(next));
            if length == run && index > first && !is_ws(bytes[index - 1]) && !intraword {
                return Some(index);
            }
            index += length;
        } else {
            index += 1;
        }
    }
    None
}

/// `[text](url)` and `[text][ref]` at `at`; returns where lexing goes on.
fn link(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> usize {
    let limit = bytes.len().min(at + 1 + WINDOW);
    let mut close = None;
    let mut index = at + 1;
    while index < limit {
        match bytes[index] {
            b'\\' => index += 2,
            b']' => {
                close = Some(index);
                break;
            }
            _ => index += 1,
        }
    }
    let Some(close) = close else {
        return at + 1;
    };
    let target = match bytes.get(close + 1) {
        Some(b'(') => Some((b')', b"](".len())),
        Some(b'[') => Some((b']', b"][".len())),
        _ => None,
    };
    let Some((closer, opener_len)) = target else {
        return at + 1;
    };
    let from = close + opener_len;
    let limit = bytes.len().min(from + WINDOW);
    let Some(stop) = bytes[from..limit].iter().position(|&byte| byte == closer) else {
        return at + 1;
    };
    let stop = from + stop;
    out.push(at, at + 1, TokenKind::Punctuation);
    out.push(at + 1, close, TokenKind::Key);
    out.push(close, from, TokenKind::Punctuation);
    out.push(from, stop, TokenKind::String);
    out.push(stop, stop + 1, TokenKind::Punctuation);
    stop + 1
}

/// `<https://...>`, `<name@host>` and inline HTML tags at `at`.
fn html_inline(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> usize {
    let Some(&next) = bytes.get(at + 1) else {
        return at + 1;
    };
    if !(next.is_ascii_alphabetic() || matches!(next, b'/' | b'!')) {
        return at + 1;
    }
    let limit = bytes.len().min(at + WINDOW);
    let Some(close) = bytes[at..limit].iter().position(|&byte| byte == b'>') else {
        return at + 1;
    };
    let stop = at + close + 1;
    let inside = &bytes[at + 1..stop - 1];
    let autolink = !inside.iter().any(|&byte| is_ws(byte))
        && inside.iter().any(|&byte| matches!(byte, b':' | b'@'))
        && next != b'/';
    let kind = if autolink {
        TokenKind::String
    } else {
        TokenKind::Tag
    };
    out.push(at, stop, kind);
    stop
}
