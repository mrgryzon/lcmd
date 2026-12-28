//! Stack traces of Java, .NET, JavaScript, Python, Rust and Go, and the call
//! traces of the Linux kernel: the name of the exception and the places in
//! files stand out.

use super::super::scan::{is_ws, skip_ws, trim_end};
use super::super::{Sink, TokenKind};

/// How long a line may be to be looked at as a line of a trace.
const REACH: usize = 1024;

/// A line of a stack trace starting (after white space) at `at`. True when
/// the whole line was lexed.
pub(crate) fn line(bytes: &[u8], out: &mut Sink<'_>) -> bool {
    if bytes.len() > REACH {
        return false;
    }
    let at = skip_ws(bytes, 0);
    let rest = &bytes[at..];
    let indented = at > 0;
    // PowerShell: the prompt of a transcript and the place of an error.
    if rest.starts_with(b"PS ")
        && let Some(end) = rest.iter().take(260).position(|&byte| byte == b'>')
    {
        out.push(at, at + end + 1, TokenKind::Tag);
        return true;
    }
    if rest.starts_with(b"At line:") {
        out.push(at + 3, bytes.len(), TokenKind::Key);
        return true;
    }
    if indented && rest.starts_with(b"at ") {
        return frame(bytes, at, out);
    }
    if indented && rest.starts_with(b"File \"") {
        return python_frame(bytes, at, out);
    }
    // Go: a tab, a path, a line and an offset.
    if indented && bytes[0] == b'\t' && go_frame(bytes, at, out) {
        return true;
    }
    if rest.starts_with(b"... ") && rest.ends_with(b" more") {
        out.push(at, bytes.len(), TokenKind::Comment);
        return true;
    }
    if rest.starts_with(b"--> ") {
        out.push(at, at + 3, TokenKind::Punctuation);
        out.push(at + 4, bytes.len(), TokenKind::Key);
        return true;
    }
    if rest.starts_with(b"--- ") && rest.ends_with(b" ---") {
        out.push(at, bytes.len(), TokenKind::Comment);
        return true;
    }
    for header in [
        b"Traceback (most recent call last):".as_slice(),
        b"Call Trace:",
        b"stack backtrace:",
    ] {
        if rest.starts_with(header) {
            out.push(at, at + header.len(), TokenKind::Changed);
            return true;
        }
    }
    for note in [
        b"During handling of the above exception".as_slice(),
        b"The above exception was the direct cause",
    ] {
        if rest.starts_with(note) {
            out.push(at, bytes.len(), TokenKind::Keyword);
            return true;
        }
    }
    false
}

/// `at Class.method(File.java:42)`, `at f (/x.js:1:2)`, `at N.M() in
/// C:\x.cs:line 42`, `at ./src/x.rs:1:2`.
fn frame(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> bool {
    let end = trim_end(bytes, at, bytes.len());
    let text = &bytes[at..end];
    // Nothing after the `at`.
    if text.len() <= 3 {
        return false;
    }
    // The last `(` whose matching `)` ends the line holds the place.
    let in_parentheses = text.ends_with(b")")
        && text
            .iter()
            .rposition(|&byte| byte == b'(')
            .is_some_and(|open| is_place(&text[open + 1..text.len() - 1]));
    let dotnet = find(text, b") in ");
    let place = if in_parentheses {
        let open = text.iter().rposition(|&byte| byte == b'(').unwrap_or(0);
        (at + open + 1, end - 1)
    } else if let Some(found) = dotnet {
        (at + found + 5, end)
    } else {
        let start = at
            + text
                .iter()
                .rposition(|&byte| byte == b' ')
                .map_or(3, |space| space + 1);
        if !is_place(&bytes[start..end]) {
            // Java's `(Native Method)` and `(Unknown Source)`.
            if text.ends_with(b"(Native Method)") || text.ends_with(b"(Unknown Source)") {
                out.push(at, at + 2, TokenKind::Keyword);
                return true;
            }
            // .NET without line numbers: `at N.M(String a)`.
            if text.ends_with(b")") && text.contains(&b'.') {
                out.push(at, at + 2, TokenKind::Keyword);
                return true;
            }
            return false;
        }
        (start, end)
    };
    out.push(at, at + 2, TokenKind::Keyword);
    out.push(place.0, place.1, TokenKind::Key);
    true
}

/// Whether `text` is a file with a line: `x.rs:1:2`, `X.java:42`,
/// `C:\x.cs:line 42`.
fn is_place(text: &[u8]) -> bool {
    let digits = text
        .iter()
        .rev()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits == 0 || digits == text.len() {
        return false;
    }
    let before = &text[..text.len() - digits];
    before.ends_with(b":") || before.ends_with(b":line ")
}

fn python_frame(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> bool {
    let name = at + 5;
    let Some(close) = bytes[name + 1..].iter().position(|&byte| byte == b'"') else {
        return false;
    };
    let close = name + 1 + close;
    if !bytes[close + 1..].starts_with(b", line ") {
        return false;
    }
    let number = close + 8;
    let stop = number
        + bytes[number..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
    out.push(at, at + 4, TokenKind::Keyword);
    out.push(name, close + 1, TokenKind::Key);
    out.push(close + 1, close + 2, TokenKind::Punctuation);
    out.push(close + 3, close + 7, TokenKind::Keyword);
    out.push(number, stop, TokenKind::Key);
    if bytes[stop..].starts_with(b", in ") {
        out.push(stop, stop + 1, TokenKind::Punctuation);
        out.push(stop + 2, stop + 4, TokenKind::Keyword);
        out.push(stop + 5, bytes.len(), TokenKind::Tag);
    }
    true
}

fn go_frame(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> bool {
    let end = bytes[at..]
        .iter()
        .position(|&byte| is_ws(byte))
        .map_or(bytes.len(), |found| at + found);
    let place = &bytes[at..end];
    if find(place, b".go:").is_none() || !is_place(place) {
        return false;
    }
    out.push(at, end, TokenKind::Key);
    out.push(skip_ws(bytes, end), bytes.len(), TokenKind::Comment);
    true
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Whether a word is the name of an exception or error class:
/// `java.lang.NullPointerException`, `TypeError`.
pub(crate) fn is_exception(word: &[u8]) -> bool {
    let name = word
        .iter()
        .rposition(|&byte| byte == b'.' || byte == b'$')
        .map_or(word, |dot| &word[dot + 1..]);
    let capital = name.first().is_some_and(u8::is_ascii_uppercase);
    capital
        && [b"Exception".as_slice(), b"Error", b"Throwable"]
            .iter()
            .any(|suffix| name.len() > suffix.len() && name.ends_with(suffix))
}
