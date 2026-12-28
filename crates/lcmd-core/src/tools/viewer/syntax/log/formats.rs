//! Lines told by how they start: klog, Android's logcat, CUPS, apt, syslog
//! priorities and RFC 5424, container prefixes, Windows Installer, Redis.

use super::super::scan::{is_word, is_ws, skip_ws, trim_end};
use super::super::{Sink, TokenKind};
use super::{level, time};

/// The prefix of `docker compose logs` (`web-1  | `) at the start of a line.
pub(crate) fn compose(bytes: &[u8], out: &mut Sink<'_>) -> Option<usize> {
    let name = bytes
        .iter()
        .take(64)
        .take_while(|&&byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
        })
        .count();
    // A container's number ends the name: `web-1`, `db_1`.
    let digits = bytes[..name]
        .iter()
        .rev()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    let numbered =
        digits > 0 && digits + 1 < name && matches!(bytes[name - digits - 1], b'-' | b'_');
    let spaces = bytes[name..]
        .iter()
        .take(40)
        .take_while(|&&byte| byte == b' ')
        .count();
    let bar = name + spaces;
    (numbered && spaces > 0 && bytes.get(bar) == Some(&b'|')).then(|| {
        out.push(0, name, TokenKind::Tag);
        out.push(bar, bar + 1, TokenKind::Punctuation);
        bar + 1 + usize::from(bytes.get(bar + 1) == Some(&b' '))
    })
}

/// The `stdout F ` of a container runtime's log, after the time at the start.
pub(crate) fn container(bytes: &[u8], time_end: usize, out: &mut Sink<'_>) -> Option<usize> {
    let from = time_end;
    let stream = from + 1;
    let tail = bytes.get(stream..stream + 9)?;
    ((tail.starts_with(b"stdout ") || tail.starts_with(b"stderr "))
        && matches!(tail[7], b'F' | b'P')
        && tail[8] == b' '
        && bytes[from] == b' ')
        .then(|| {
            out.push(0, time_end, TokenKind::Comment);
            out.push(stream, stream + 6, TokenKind::Keyword);
            out.push(stream + 7, stream + 8, TokenKind::Punctuation);
            stream + 9
        })
}

/// A syslog priority `<34>`, and the header of RFC 5424 when a version
/// follows. Returns where to go on.
pub(crate) fn priority(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> Option<usize> {
    if bytes.get(at) != Some(&b'<') {
        return None;
    }
    let count = bytes[at + 1..]
        .iter()
        .take(4)
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    let close = at + 1 + count;
    if !(1..=3).contains(&count) || bytes.get(close) != Some(&b'>') {
        return None;
    }
    let value = bytes[at + 1..close]
        .iter()
        .fold(0, |value, &digit| value * 10 + u32::from(digit - b'0'));
    if value > 191 {
        return None;
    }
    out.push(at, close + 1, level::priority(value));
    let after = close + 1;
    Some(rfc5424(bytes, after, out).unwrap_or(after))
}

/// `1 2024-03-05T10:15:30Z host app procid msgid [id key="value"] message`
/// after the priority.
fn rfc5424(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> Option<usize> {
    let version = bytes.get(at..at + 2)?;
    (version[0].is_ascii_digit() && version[1] == b' ').then_some(())?;
    let token = |from: usize| {
        from + bytes[from..]
            .iter()
            .take(256)
            .take_while(|&&byte| !is_ws(byte))
            .count()
    };
    let start = at + 2;
    let stamp = if bytes.get(start) == Some(&b'-') {
        start + 1
    } else {
        time::timestamp(bytes, start)?.0
    };
    out.push(start, stamp, TokenKind::Comment);
    let host = skip_ws(bytes, stamp);
    let app = skip_ws(bytes, token(host));
    let app_end = token(app);
    out.push(app, app_end, TokenKind::Tag);
    let process = skip_ws(bytes, app_end);
    let message = skip_ws(bytes, token(process));
    let message_end = token(message);
    if &bytes[message..message_end] != b"-" {
        out.push(message, message_end, TokenKind::Keyword);
    }
    let mut data = skip_ws(bytes, message_end);
    // The structured data: `[id key="value"]`, several in a row.
    while bytes.get(data) == Some(&b'[') {
        out.push(data, data + 1, TokenKind::Punctuation);
        let id = token_until(bytes, data + 1, b"] ");
        out.push(data + 1, id, TokenKind::Tag);
        let mut inner = id;
        loop {
            inner = skip_ws(bytes, inner);
            let key = token_until(bytes, inner, b"=] ");
            if bytes.get(key) != Some(&b'=') || bytes.get(key + 1) != Some(&b'"') {
                break;
            }
            out.push(inner, key, TokenKind::Key);
            out.push(key, key + 1, TokenKind::Punctuation);
            let mut close = key + 2;
            while close < bytes.len() && bytes[close] != b'"' {
                close += 1 + usize::from(bytes[close] == b'\\');
            }
            let stop = (close + 1).min(bytes.len());
            out.push(key + 1, stop, TokenKind::String);
            inner = stop;
        }
        if bytes.get(inner) != Some(&b']') {
            return Some(inner);
        }
        out.push(inner, inner + 1, TokenKind::Punctuation);
        data = inner + 1;
    }
    Some(data)
}

fn token_until(bytes: &[u8], from: usize, stops: &[u8]) -> usize {
    from + bytes
        .get(from..)
        .unwrap_or_default()
        .iter()
        .take_while(|byte| !stops.contains(byte))
        .count()
}

/// The level letter at the start of klog (`E0305 10:15:30.1 1 f.go:1] `),
/// logcat brief (`E/Tag( 1): `), CUPS (`E [05/Mar/2024...`), apt (`E: `) and
/// logcat threadtime (`03-05 10:15:30.123  12  34 E Tag: `). Returns where to
/// go on.
pub(crate) fn lettered(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> Option<usize> {
    let first = *bytes.get(at)?;
    if first.is_ascii_digit() {
        return threadtime(bytes, at, out);
    }
    let kind = level::letter(first)?;
    match *bytes.get(at + 1)? {
        b':' if at == 0 && matches!(first, b'E' | b'W' | b'N') => {
            bytes.get(at + 2).is_none_or(|&b| is_ws(b)).then(|| {
                out.push(at, at + 1, kind);
                out.push(at + 1, at + 2, TokenKind::Punctuation);
                at + 2
            })
        }
        b'0'..=b'9' if matches!(first, b'E' | b'W' | b'I' | b'F') => {
            (time::digits(bytes, at + 1, 4) && bytes.get(at + 5) == Some(&b' ')).then_some(())?;
            let stop = time::time_end(bytes, at + 6)?;
            out.push(at, at + 1, kind);
            out.push(at + 1, stop, TokenKind::Comment);
            Some(klog_place(bytes, stop, out))
        }
        b'/' => {
            let tag = at + 2;
            let open = tag + bytes[tag..].iter().take(64).position(|&b| b == b'(')?;
            let close = open + bytes[open..].iter().take(16).position(|&b| b == b')')?;
            (bytes.get(close + 1) == Some(&b':') && open > tag).then_some(())?;
            out.push(at, at + 1, kind);
            out.push(at + 1, at + 2, TokenKind::Punctuation);
            out.push(tag, open, TokenKind::Tag);
            Some(close + 2)
        }
        b' ' if bytes.get(at + 2) == Some(&b'[') && time::digits(bytes, at + 3, 2) => {
            (bytes.get(at + 5) == Some(&b'/')).then(|| {
                out.push(at, at + 1, kind);
                at + 1
            })
        }
        _ => None,
    }
}

/// The thread number and `file.go:12]` of klog.
fn klog_place(bytes: &[u8], from: usize, out: &mut Sink<'_>) -> usize {
    let number = skip_ws(bytes, from);
    let end = number
        + bytes[number..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
    let place = skip_ws(bytes, end);
    let Some(close) = bytes[place..]
        .iter()
        .take(128)
        .position(|&byte| byte == b']')
    else {
        return from;
    };
    let close = place + close;
    out.push(place, close, TokenKind::Tag);
    out.push(close, close + 1, TokenKind::Punctuation);
    close + 1
}

fn threadtime(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> Option<usize> {
    (bytes.get(at + 2) == Some(&b'-')).then_some(())?;
    let (stop, _) = time::timestamp(bytes, at)?;
    let mut next = stop;
    for _ in 0..2 {
        next = skip_ws(bytes, next);
        let count = bytes[next..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        (count > 0).then_some(())?;
        next += count;
    }
    let letter = skip_ws(bytes, next);
    let kind = level::letter(*bytes.get(letter)?)?;
    (bytes.get(letter + 1) == Some(&b' ')).then_some(())?;
    let tag = skip_ws(bytes, letter + 1);
    let colon = tag
        + bytes[tag..]
            .iter()
            .take(64)
            .position(|&byte| byte == b':')?;
    out.push(at, stop, TokenKind::Comment);
    out.push(letter, letter + 1, kind);
    out.push(tag, trim_end(bytes, tag, colon), TokenKind::Tag);
    Some(colon + 1)
}

/// Redis: `1234:M 05 Mar 2024 10:15:30.123 * Ready`.
pub(crate) fn redis(bytes: &[u8], out: &mut Sink<'_>) -> Option<usize> {
    let pid = bytes
        .iter()
        .take(10)
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    (pid > 0
        && bytes.get(pid) == Some(&b':')
        && matches!(bytes.get(pid + 1), Some(b'M' | b'S' | b'C' | b'X'))
        && bytes.get(pid + 2) == Some(&b' '))
    .then_some(())?;
    let (stop, _) = time::timestamp(bytes, pid + 3)?;
    let mark = skip_ws(bytes, stop);
    let kind = match bytes.get(mark)? {
        b'.' => TokenKind::Tag,
        b'-' => TokenKind::Comment,
        b'*' => TokenKind::Added,
        b'#' => TokenKind::Changed,
        _ => return None,
    };
    out.push(0, pid + 2, TokenKind::Tag);
    out.push(pid + 3, stop, TokenKind::Comment);
    out.push(mark, mark + 1, kind);
    Some(mark + 1)
}

/// `Return value 3` of Windows Installer logs.
pub(crate) fn return_value(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> Option<usize> {
    const PHRASE: &[u8] = b"Return value ";
    bytes[at..].starts_with(PHRASE).then_some(())?;
    let digit = at + PHRASE.len();
    let kind = match bytes.get(digit)? {
        b'1' => TokenKind::Added,
        b'2' => TokenKind::Changed,
        b'3' => TokenKind::Removed,
        _ => return None,
    };
    (!bytes.get(digit + 1).is_some_and(|&byte| is_word(byte))).then_some(())?;
    out.push(at, digit + 1, kind);
    Some(digit + 1)
}

/// The mark of a line that separates: a run of `*`, `-`, `=` or `#`, or
/// journalctl's `-- Boot ... --`.
pub(crate) fn separator(bytes: &[u8]) -> bool {
    let first = bytes.first().copied().unwrap_or(b' ');
    let run = bytes.iter().take_while(|&&byte| byte == first).count();
    (matches!(first, b'*' | b'-' | b'=') && run >= 8 && run == bytes.len())
        || (bytes.starts_with(b"-- ") && bytes.ends_with(b" --"))
}
