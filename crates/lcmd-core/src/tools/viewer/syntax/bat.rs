//! Windows batch files (`.bat`, `.cmd`): `REM` and `::` comments, `:label`
//! lines, `%var%`, `%1`, `%%i` and `!var!`, strings, commands and the name
//! after `set`. Nothing spans lines, so the state is always the plain one.

use super::scan::{is_word, is_word_start, is_ws, looks_numeric, next_char, skip_ws};
use super::{LexState, Sink, TokenKind};

const KEYWORDS: &[&str] = &[
    "call",
    "cd",
    "chdir",
    "choice",
    "cls",
    "color",
    "copy",
    "defined",
    "del",
    "dir",
    "do",
    "echo",
    "else",
    "endlocal",
    "equ",
    "erase",
    "errorlevel",
    "exist",
    "exit",
    "for",
    "geq",
    "goto",
    "gtr",
    "if",
    "in",
    "leq",
    "lss",
    "md",
    "mkdir",
    "move",
    "neq",
    "not",
    "path",
    "pause",
    "popd",
    "pushd",
    "rd",
    "ren",
    "rename",
    "rmdir",
    "set",
    "setlocal",
    "shift",
    "start",
    "title",
    "type",
    "xcopy",
    "robocopy",
    "timeout",
];

pub(crate) fn lex(line: &str, _state: LexState, out: &mut Sink<'_>) -> LexState {
    let bytes = line.as_bytes();
    let end = bytes.len();
    let mut at = skip_ws(bytes, 0);
    if at == end {
        return LexState::default();
    }
    if bytes[at] == b'@' {
        out.push(at, at + 1, TokenKind::Punctuation);
        at += 1;
    }
    if bytes[at..].starts_with(b"::") {
        out.push(at, end, TokenKind::Comment);
        return LexState::default();
    }
    // A label (`:name`), but not `:: comment`.
    if bytes.get(at) == Some(&b':') {
        let stop = at
            + 1
            + bytes[at + 1..]
                .iter()
                .take_while(|&&byte| !is_ws(byte))
                .count();
        out.push(at, stop, TokenKind::Tag);
        out.push(stop, end, TokenKind::Comment);
        return LexState::default();
    }
    let mut statement = true;
    let mut after_set = false;
    let mut after_goto = false;
    while at < end {
        let byte = bytes[at];
        let is_statement = statement;
        let was_set = after_set;
        let was_goto = after_goto;
        if is_ws(byte) {
            at += 1;
            continue;
        }
        statement = false;
        after_set = false;
        after_goto = false;
        match byte {
            b'"' => {
                let stop = bytes[at + 1..]
                    .iter()
                    .position(|&b| b == b'"')
                    .map_or(end, |offset| at + offset + 2);
                string_with_variables(bytes, at, stop, out);
                at = stop;
            }
            b'%' | b'!' => {
                at = variable(bytes, at, out);
            }
            b'&' | b'|' | b'(' | b')' | b'<' | b'>' | b'=' | b'^' | b',' => {
                out.push(at, at + 1, TokenKind::Punctuation);
                if matches!(byte, b'&' | b'|' | b'(') {
                    statement = true;
                }
                at += 1;
            }
            b':' if was_goto || at > 0 && bytes[at - 1] == b' ' => {
                let stop = at + 1 + bytes[at + 1..].iter().take_while(|&&b| is_word(b)).count();
                out.push(at, stop, TokenKind::Tag);
                at = stop;
            }
            b'/' if at + 1 < end && bytes[at + 1].is_ascii_alphabetic() => {
                let stop = at
                    + 1
                    + bytes[at + 1..]
                        .iter()
                        .take_while(|&&b| b.is_ascii_alphanumeric())
                        .count();
                out.push(at, stop, TokenKind::Key);
                after_set = was_set;
                at = stop;
            }
            _ if byte.is_ascii_digit() => {
                let stop = at
                    + bytes[at..]
                        .iter()
                        .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'.')
                        .count();
                if looks_numeric(&bytes[at..stop]) {
                    out.push(at, stop, TokenKind::Number);
                }
                at = stop;
            }
            _ if is_word_start(byte) => {
                let stop = at
                    + bytes[at..]
                        .iter()
                        .take_while(|&&b| is_word(b) || b == b'.')
                        .count();
                let word = &bytes[at..stop];
                if is_statement && word.eq_ignore_ascii_case(b"rem") {
                    out.push(at, stop, TokenKind::Keyword);
                    out.push(skip_ws(bytes, stop), end, TokenKind::Comment);
                    return LexState::default();
                }
                if was_goto {
                    out.push(at, stop, TokenKind::Tag);
                } else if was_set {
                    // `set NAME=value`: `/a` and `/p` switches come before.
                    let named = bytes.get(stop) == Some(&b'=');
                    if named {
                        out.push(at, stop, TokenKind::Key);
                    }
                } else if KEYWORDS
                    .iter()
                    .any(|keyword| keyword.as_bytes().eq_ignore_ascii_case(word))
                {
                    out.push(at, stop, TokenKind::Keyword);
                    if word.eq_ignore_ascii_case(b"set") {
                        after_set = true;
                    } else if word.eq_ignore_ascii_case(b"goto") {
                        after_goto = true;
                    } else if word.eq_ignore_ascii_case(b"if")
                        || word.eq_ignore_ascii_case(b"else")
                        || word.eq_ignore_ascii_case(b"do")
                    {
                        statement = true;
                    }
                }
                at = stop;
            }
            _ => at = next_char(bytes, at),
        }
    }
    LexState::default()
}

/// A quoted string from `from` to `stop` with the variables in it.
fn string_with_variables(bytes: &[u8], from: usize, stop: usize, out: &mut Sink<'_>) {
    let mut at = from;
    let mut seg = from;
    while at < stop {
        if matches!(bytes[at], b'%' | b'!')
            && let Some(var_end) = variable_end(bytes, at)
            && var_end <= stop
        {
            out.push(seg, at, TokenKind::String);
            out.push(at, var_end, TokenKind::Tag);
            at = var_end;
            seg = var_end;
        } else {
            at += 1;
        }
    }
    out.push(seg, stop, TokenKind::String);
}

/// The end of the variable at `at`: `%name%`, `%1`, `%~dp0`, `%%i`, `!name!`.
fn variable_end(bytes: &[u8], at: usize) -> Option<usize> {
    let delimiter = bytes[at];
    let next = *bytes.get(at + 1)?;
    if delimiter == b'%' {
        if next == b'%' {
            // `%%i` in a `for` loop (and `%%` as a literal percent sign).
            return bytes
                .get(at + 2)
                .filter(|byte| byte.is_ascii_alphanumeric())
                .map(|_| at + 3);
        }
        if next.is_ascii_digit() || next == b'*' {
            return Some(at + 2);
        }
        if next == b'~' {
            let stop = at
                + 2
                + bytes[at + 2..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_alphanumeric())
                    .count();
            return (stop > at + 2).then_some(stop);
        }
    }
    // `%name%` or `!name!`, the name within 64 bytes.
    let limit = bytes.len().min(at + 66);
    let close = bytes[at + 1..limit]
        .iter()
        .position(|&byte| byte == delimiter)?;
    let name = &bytes[at + 1..at + 1 + close];
    (close > 0
        && name.iter().all(|&byte| {
            is_word(byte) || matches!(byte, b':' | b'~' | b'=' | b',' | b'-' | b'*' | b'.')
        }))
    .then_some(at + close + 2)
}

fn variable(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> usize {
    match variable_end(bytes, at) {
        Some(stop) => {
            out.push(at, stop, TokenKind::Tag);
            stop
        }
        None => at + 1,
    }
}
