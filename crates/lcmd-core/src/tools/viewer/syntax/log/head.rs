//! What follows the timestamp of a line: a zone name, a level, a component, or
//! the host and process of a syslog line.

use super::super::scan::{is_word, is_ws, skip_ws};
use super::super::{Sink, TokenKind};
use super::level;
use super::time::Stamp;

const ZONES: [&[u8]; 12] = [
    b"UTC", b"GMT", b"CET", b"CEST", b"EET", b"EEST", b"BST", b"EST", b"EDT", b"PST", b"PDT",
    b"JST",
];

/// Components of the Windows servicing logs.
const COMPONENTS: [&[u8]; 4] = [b"CBS", b"CSI", b"DISM", b"SMI"];

/// The actions of zypper's `history`, between bars.
const ACTIONS: [&[u8]; 6] = [
    b"command", b"install", b"remove", b"radd", b"rremove", b"patch",
];

/// Lexes the words that have their place right after a timestamp. Returns
/// where to go on.
pub(crate) fn after_time(bytes: &[u8], from: usize, stamp: Stamp, out: &mut Sink<'_>) -> usize {
    let mut at = from;
    let mut word = skip_ws(bytes, at);
    let mut stop = word_end(bytes, word);
    if ZONES.contains(&&bytes[word..stop]) {
        out.push(word, stop, TokenKind::Comment);
        at = stop;
        word = skip_ws(bytes, at);
        stop = word_end(bytes, word);
    }
    // CBS and DISM: `, Info   CBS   message`; zypper: `|install|`.
    if let Some(&b',' | &b'|') = bytes.get(word) {
        return fields(bytes, word, out);
    }
    // The level may stand where the host name would: `10:15:30 Error: x`.
    let next = bytes.get(stop);
    let text = &bytes[word..stop];
    if let Some(kind) = level::any_case(text) {
        let spaced = matches!(next, Some(b'\t')) || bytes.get(stop..stop + 2) == Some(b"  ");
        let capital = text.first().is_some_and(u8::is_ascii_uppercase);
        let ends = next.is_none_or(|&byte| is_ws(byte) || byte == b':');
        if ends && (capital || spaced || next == Some(&b':')) {
            out.push(word, stop, kind);
            return stop;
        }
    }
    // A journal line has no host of its own when `--no-hostname` was asked.
    let journal = matches!(stamp, Stamp::Syslog | Stamp::Iso);
    if let Some(end) = process(bytes, word, journal, out) {
        return end;
    }
    let host_end = token_end(bytes, word);
    if host_end == word {
        return at;
    }
    let after = skip_ws(bytes, host_end);
    process(bytes, after, journal, out).unwrap_or(at)
}

/// The process before a colon at `at` (`sshd[123]:`, `kernel:`), as a tag.
/// Without a number in brackets only syslog and journal lines have one.
fn process(bytes: &[u8], at: usize, journal: bool, out: &mut Sink<'_>) -> Option<usize> {
    let first = *bytes.get(at)?;
    if !(first.is_ascii_alphabetic() || first == b'(') {
        return None;
    }
    let mut stop = at + 1;
    while stop < bytes.len()
        && (bytes[stop].is_ascii_alphanumeric()
            || matches!(bytes[stop], b'_' | b'-' | b'.' | b'/' | b'@' | b'\\' | b')'))
    {
        stop += 1;
    }
    let name_end = stop;
    let mut numbered = false;
    if bytes.get(stop) == Some(&b'[') {
        let count = bytes[stop + 1..]
            .iter()
            .take(12)
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if count > 0 && bytes.get(stop + 1 + count) == Some(&b']') {
            stop += count + 2;
            numbered = true;
        }
    }
    let colon = bytes.get(stop) == Some(&b':') && bytes.get(stop + 1).is_none_or(|&b| is_ws(b));
    let name = &bytes[at..name_end];
    (colon && (numbered || journal) && level::any_case(name).is_none()).then(|| {
        out.push(at, stop, TokenKind::Tag);
        stop
    })
}

/// The fields after a comma (CBS, DISM, setupact) or between bars (zypper).
fn fields(bytes: &[u8], separator: usize, out: &mut Sink<'_>) -> usize {
    let bar = bytes[separator] == b'|';
    let word = skip_ws(bytes, separator + 1);
    let stop = word_end(bytes, word);
    if bar {
        out.push(separator, separator + 1, TokenKind::Punctuation);
        if ACTIONS.contains(&&bytes[word..stop]) {
            out.push(word, stop, TokenKind::Keyword);
            return stop;
        }
        return separator + 1;
    }
    let Some(kind) = level::any_case(&bytes[word..stop]) else {
        return separator;
    };
    out.push(word, stop, kind);
    let mut at = skip_ws(bytes, stop);
    // setupact.log: `[0x090009] PANTHR message`.
    if bytes[at..].starts_with(b"[0x") {
        let close = bytes[at..]
            .iter()
            .take(16)
            .position(|&byte| byte == b']')
            .map(|found| at + found);
        if let Some(close) = close {
            out.push(at, at + 1, TokenKind::Punctuation);
            out.push(at + 1, close, TokenKind::Comment);
            out.push(close, close + 1, TokenKind::Punctuation);
            at = skip_ws(bytes, close + 1);
        }
    }
    let end = word_end(bytes, at);
    let name = &bytes[at..end];
    let component = COMPONENTS.contains(&name)
        || (name.len() > 2
            && name.iter().all(u8::is_ascii_uppercase)
            && bytes.get(end..end + 2) == Some(b"  ")
            && level::any_case(name).is_none());
    if component {
        out.push(at, end, TokenKind::Tag);
        return end;
    }
    stop
}

fn word_end(bytes: &[u8], from: usize) -> usize {
    let mut at = from;
    while at < bytes.len() && is_word(bytes[at]) {
        at += 1;
    }
    at
}

fn token_end(bytes: &[u8], from: usize) -> usize {
    let mut at = from;
    while at < bytes.len() && !is_ws(bytes[at]) {
        at += 1;
    }
    at
}
