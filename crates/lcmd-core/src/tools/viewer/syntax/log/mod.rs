//! Log files: web servers, syslog and the journal, the kernel, applications,
//! containers, Windows servicing logs, stack traces and JSON lines.
//!
//! One lexer for all of them, as one file often mixes shapes: it looks at the
//! start of each line for the shapes it knows ([`formats`], [`web`],
//! [`trace`]) and then goes on token by token: timestamps ([`time`]), levels
//! ([`level`]), processes and components ([`head`]), `key=value` pairs,
//! addresses ([`net`]), quoted text, bracketed tags and exception names. Only
//! tokens are coloured, never whole lines by their level.
//!
//! The only state between lines is the columns of the `#Fields:` line of the
//! W3C extended format (IIS). Every look ahead is bounded, so a line is lexed
//! in time linear in its length.

mod formats;
mod head;
pub(crate) mod level;
pub(crate) mod names;
mod net;
mod time;
mod trace;
mod web;

use super::json;
use super::scan::{is_word, is_ws, skip_ws, trim_end};
use super::{LexState, Sink, TokenKind};

pub(crate) fn lex(line: &str, state: LexState, out: &mut Sink<'_>) -> LexState {
    let bytes = line.as_bytes();
    if is_object(bytes) {
        json::lex_log(line, LexState::default(), out);
        return state;
    }
    if bytes.first() == Some(&b'#')
        && let Some(next) = web::directive(bytes, state, out)
    {
        return next;
    }
    if web::data_line(bytes, state, out).is_some() {
        return state;
    }
    if formats::separator(bytes) {
        out.push(0, bytes.len(), TokenKind::Comment);
        return state;
    }
    let mut at = 0;
    if let Some(stop) = formats::compose(bytes, out) {
        at = stop;
    }
    if at == 0
        && let Some((stop, _)) = time::timestamp(bytes, 0)
        && let Some(after) = formats::container(bytes, stop, out)
    {
        at = after;
    }
    // What is left after a container's prefix is a line of its own.
    if at > 0 {
        let rest = &line[at..];
        if is_object(rest.as_bytes()) {
            json::lex_log(rest, LexState::default(), &mut out.part(at));
        } else {
            plain(rest.as_bytes(), &mut out.part(at));
        }
    } else {
        plain(bytes, out);
    }
    state
}

/// Whether the line is a JSON object: `{"` at its start.
fn is_object(bytes: &[u8]) -> bool {
    let at = skip_ws(bytes, 0);
    bytes.get(at) == Some(&b'{') && bytes.get(skip_ws(bytes, at + 1)) == Some(&b'"')
}

/// What the scan of a line knows about its earlier tokens.
#[derive(Default)]
struct Line {
    /// Still before the message: only times, levels and names came.
    header: bool,
    /// An access log line whose request is still to come.
    access: bool,
    /// A time was seen.
    timed: bool,
}

/// A line that is not JSON and has no prefix any more.
fn plain(bytes: &[u8], out: &mut Sink<'_>) {
    let end = bytes.len();
    if trace::line(bytes, out) {
        return;
    }
    let mut line = Line::default();
    let mut at = start(bytes, &mut line, out);
    // Only the first tokens of a line are its time.
    let mut first_time = true;
    while at < end {
        let byte = bytes[at];
        if is_ws(byte) {
            at += 1;
            continue;
        }
        if let Some((stop, stamp)) = time::timestamp(bytes, at) {
            out.push(at, stop, TokenKind::Comment);
            at = stop;
            line.timed = true;
            if first_time && at < 80 {
                line.header = true;
                at = head::after_time(bytes, at, stamp, out);
            }
            first_time = false;
            continue;
        }
        at = token(bytes, at, &mut line, out);
    }
}

/// The shapes told by how a line starts. Returns where to go on.
fn start(bytes: &[u8], line: &mut Line, out: &mut Sink<'_>) -> usize {
    // Most lines begin with a date: nothing else starts with four digits and
    // a dash.
    if time::digits(bytes, 0, 4) && matches!(bytes.get(4), Some(b'-' | b'/')) {
        return 0;
    }
    if let Some(stop) = formats::priority(bytes, 0, out) {
        line.header = true;
        return stop;
    }
    if let Some(stop) = formats::lettered(bytes, 0, out) {
        line.header = true;
        return stop;
    }
    if let Some(stop) = formats::redis(bytes, out) {
        return stop;
    }
    if let Some(stop) = web::client(bytes, out) {
        line.access = true;
        return stop;
    }
    // `Start-Date: ...` headers of apt's history.log.
    if let Some(colon) = header_key(bytes) {
        out.push(0, colon, TokenKind::Key);
        out.push(colon, colon + 1, TokenKind::Punctuation);
        return colon + 1;
    }
    // .NET's console logger: `info: Name.Space[14]`.
    let word = bytes
        .iter()
        .take(5)
        .take_while(|byte| byte.is_ascii_lowercase())
        .count();
    if bytes.get(word..word + 2) == Some(b": ")
        && let Some(kind) = level::any_case(&bytes[..word])
    {
        out.push(0, word, kind);
        line.header = true;
        return word + 1;
    }
    0
}

/// One token of the message part of a line; returns where to go on.
fn token(bytes: &[u8], at: usize, line: &mut Line, out: &mut Sink<'_>) -> usize {
    let end = bytes.len();
    let byte = bytes[at];
    match byte {
        b'"' => {
            let request = web::request(bytes, at, out);
            let access = std::mem::take(&mut line.access);
            line.header = false;
            // A client that sent no request still got a status.
            let stop = request.unwrap_or_else(|| quoted(bytes, at, b'"', out));
            if (access || request.is_some())
                && let Some(after) = web::status(bytes, stop, out)
            {
                return web::trailing_quotes(bytes, after, out);
            }
            stop
        }
        b'\'' if at == 0 || !is_word(bytes[at - 1]) => {
            line.header = false;
            quoted(bytes, at, b'\'', out)
        }
        b'(' if at + 3 < end && bytes[at + 3] == b')' => xorg_marker(bytes, at, out),
        b'[' => {
            if let Some(stop) = bracket(bytes, at, out) {
                return stop;
            }
            out.push(at, at + 1, TokenKind::Punctuation);
            at + 1
        }
        b'{' if line.header && line.timed && is_object(&bytes[at..]) && bytes.ends_with(b"}") => {
            // A time and a level in front of a JSON object.
            match std::str::from_utf8(&bytes[at..]) {
                Ok(rest) => {
                    json::lex_log(rest, LexState::default(), &mut out.part(at));
                    end
                }
                Err(_) => at + 1,
            }
        }
        b']' | b'(' | b')' | b'<' | b'>' | b'{' | b'}' | b'=' => {
            out.push(at, at + 1, TokenKind::Punctuation);
            at + 1
        }
        // ANSI colour codes that a program wrote into its log file.
        0x1b if bytes.get(at + 1) == Some(&b'[') => {
            let code = bytes[at + 2..]
                .iter()
                .take(24)
                .position(u8::is_ascii_alphabetic);
            let stop = code.map_or(at + 2, |letter| at + 3 + letter);
            out.push(at, stop, TokenKind::Comment);
            stop
        }
        _ if is_word(byte) || byte == b'@' => word(bytes, at, line, out),
        b':' if net::address(bytes, at).is_some() => word(bytes, at, line, out),
        _ => at + 1,
    }
}

/// The index of the colon of a `Word-Word:` header at the start of a line.
fn header_key(bytes: &[u8]) -> Option<usize> {
    let first = *bytes.first()?;
    if !first.is_ascii_uppercase() {
        return None;
    }
    let mut at = 1;
    while at < bytes.len()
        && (bytes[at].is_ascii_alphanumeric() || matches!(bytes[at], b'-' | b'_'))
    {
        at += 1;
    }
    let name = &bytes[..at];
    (bytes.get(at) == Some(&b':')
        && bytes.get(at + 1).is_none_or(|&byte| is_ws(byte))
        && at > 2
        && level::any_case(name).is_none()
        && !is_fine(name)
        && !trace::is_exception(name))
    .then_some(at)
}

fn quoted(bytes: &[u8], open: usize, quote: u8, out: &mut Sink<'_>) -> usize {
    let mut at = open + 1;
    // A quote that does not close soon is no quote (and bounds the work).
    let limit = bytes.len().min(open + 1 + QUOTE_REACH);
    while at < limit {
        if bytes[at] == b'\\' {
            at += 2;
            continue;
        }
        if bytes[at] == quote {
            let closing = at + 1;
            // An apostrophe inside a word ends no quote.
            if quote == b'\'' && bytes.get(closing).is_some_and(|&byte| is_word(byte)) {
                at += 1;
                continue;
            }
            out.push(open, closing, TokenKind::String);
            return closing;
        }
        at += 1;
    }
    // Not closed: only a quote character.
    open + 1
}

/// How far a quote may reach to its closing quote.
const QUOTE_REACH: usize = 512;

/// Xorg's `(II)`, `(WW)`, `(EE)`, `(**)`, `(==)`, `(++)`, `(--)`, `(!!)`, `(NI)`, `(??)`.
fn xorg_marker(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> usize {
    let kind = match &bytes[at + 1..at + 3] {
        b"II" => TokenKind::Added,
        b"WW" => TokenKind::Changed,
        b"EE" => TokenKind::Removed,
        b"**" | b"==" | b"++" | b"--" | b"!!" => TokenKind::Tag,
        b"NI" | b"??" => TokenKind::Comment,
        _ => {
            out.push(at, at + 1, TokenKind::Punctuation);
            return at + 1;
        }
    };
    out.push(at, at + 4, kind);
    at + 4
}

/// How far a bracket is looked through for its closing one.
const BRACKET_REACH: usize = 48;

/// What a whole bracket says: a time, a tag such as `[ALPM]`, `[core:error]`
/// or `[UFW BLOCK]`. `None` when its content is lexed as text.
fn bracket(bytes: &[u8], open: usize, out: &mut Sink<'_>) -> Option<usize> {
    let limit = (open + BRACKET_REACH).min(bytes.len());
    let close = bytes[open + 1..limit]
        .iter()
        .position(|&byte| byte == b']')?
        + open
        + 1;
    let start = skip_ws(bytes, open + 1);
    let stop = trim_end(bytes, start, close);
    let content = &bytes[start..stop];
    if content.is_empty() {
        return None;
    }
    let mut brackets = |from: usize, to: usize, kind: TokenKind| {
        out.push(open, open + 1, TokenKind::Punctuation);
        out.push(from, to, kind);
        out.push(close, close + 1, TokenKind::Punctuation);
        Some(close + 1)
    };
    // The seconds since boot of the kernel and Xorg, or a time.
    let float = content
        .iter()
        .all(|byte| byte.is_ascii_digit() || *byte == b'.')
        && content.split(|&byte| byte == b'.').take(3).count() == 2;
    if float || time::timestamp(bytes, start).is_some_and(|(end, _)| end == stop) {
        return brackets(start, stop, TokenKind::Comment);
    }
    if let Some(found) = content.strip_prefix(b"UFW ") {
        let kind = match found {
            b"BLOCK" | b"LIMIT BLOCK" => TokenKind::Removed,
            b"ALLOW" => TokenKind::Added,
            _ => TokenKind::Changed,
        };
        return brackets(start, stop, kind);
    }
    // Apache's `[core:error]` and `[:warn]`.
    if let Some(colon) = content.iter().position(|&byte| byte == b':') {
        let kind = level::any_case(&content[colon + 1..]).or_else(|| {
            content[colon + 1..]
                .strip_prefix(b"trace")
                .filter(|rest| matches!(rest, [b'1'..=b'8']))
                .map(|_| TokenKind::Tag)
        })?;
        if !content[..colon]
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return None;
        }
        out.push(open, open + 1, TokenKind::Punctuation);
        out.push(start, start + colon, TokenKind::Tag);
        out.push(start + colon, start + colon + 1, TokenKind::Punctuation);
        out.push(start + colon + 1, stop, kind);
        out.push(close, close + 1, TokenKind::Punctuation);
        return Some(close + 1);
    }
    // `[Warning]`, `[Note]` of MySQL, `[INFO ]` of Elasticsearch.
    if let Some(kind) = level::any_case(content).or(match content {
        b"Note" | b"System" => Some(TokenKind::Added),
        _ => None,
    }) {
        return brackets(start, stop, kind);
    }
    let tag = (2..=14).contains(&content.len())
        && content[0].is_ascii_uppercase()
        && content
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        && content
            .iter()
            .filter(|byte| byte.is_ascii_uppercase())
            .count()
            >= 2;
    if tag {
        return brackets(start, stop, TokenKind::Tag);
    }
    None
}

/// Bytes of a name such as `c.e.app.Store`, `app::store` or `TypeError`.
fn is_name(byte: u8) -> bool {
    is_word(byte) || matches!(byte, b'-' | b'.' | b'$' | b'@')
}

/// The longest word that is looked at as a name.
const NAME_REACH: usize = 200;

/// A word: a `key=` key, a level, an address, a name, or plain text.
fn word(bytes: &[u8], at: usize, line: &mut Line, out: &mut Sink<'_>) -> usize {
    let end = bytes.len();
    let before = at.checked_sub(1).map(|index| bytes[index]);
    // An address or similar token first: digits, hex letters, dots, colons.
    if let Some(stop) = net::address(bytes, at)
        && !follows_version(bytes, at)
    {
        out.push(at, stop, TokenKind::Number);
        return stop;
    }
    let mut stop = at;
    while stop < end && is_name(bytes[stop]) {
        stop += 1;
    }
    // Rust's paths: `crate::module::name`.
    while bytes.get(stop..stop + 2) == Some(b"::")
        && bytes.get(stop + 2).is_some_and(|&byte| is_word(byte))
        && stop - at < NAME_REACH
    {
        stop += 2;
        while stop < end && is_name(bytes[stop]) {
            stop += 1;
        }
    }
    // Trailing dots and dashes belong to the sentence.
    while stop > at + 1 && matches!(bytes[stop - 1], b'-' | b'.') {
        stop -= 1;
    }
    let text = &bytes[at..stop];
    let after = bytes.get(stop).copied();
    let path = matches!(before, Some(b'/' | b'\\' | b'.' | b'-' | b'_'));
    if after == Some(b'=') && bytes.get(stop + 1) != Some(&b'=') && !text.is_empty() {
        return key_value(bytes, at, stop, out);
    }
    if let Some(next) = formats::return_value(bytes, at, out) {
        return next;
    }
    let colon = after == Some(b':');
    // `msg=audit(1709630130.123:456)`.
    if after == Some(b'(') && text == b"audit" {
        return audit_time(bytes, stop, out);
    }
    if colon && before == Some(b' ') && web::error_field(text) && bytes[..at].ends_with(b", ") {
        out.push(at, stop, TokenKind::Key);
        return stop;
    }
    let wrapped = matches!(before, Some(b'[' | b'(' | b'<' | b'|'))
        && matches!(after, Some(b']' | b')' | b'>' | b'|'));
    // A word that is not in capitals before a colon is a level only where one
    // stands (`gcc: error:`), not in a sentence (`the last error:`).
    // The compiler's `error[E0308]`.
    let coded = at == 0 && after == Some(b'[');
    let loose = wrapped
        || coded
        || (colon
            && (line.header
                || bytes[..at]
                    .iter()
                    .rev()
                    .take(8)
                    .find(|&&byte| !is_ws(byte))
                    .is_none_or(|byte| {
                        matches!(byte, b':' | b']' | b')' | b'-' | b'>' | b'|' | b'*')
                    })));
    if colon && text == b"Trace" && bytes[..at].ends_with(b"Call ") {
        out.push(at - 5, stop + 1, TokenKind::Changed);
        return stop + 1;
    }
    if !path && let Some(kind) = level::level_of(text, loose) {
        out.push(at, stop, kind);
        return stop.max(at + 1);
    }
    if colon && line.timed && level::any_case(text).is_none() {
        if matches!(text, b"LOG") {
            out.push(at, stop, TokenKind::Added);
            return stop;
        }
        if matches!(text, b"DETAIL" | b"HINT" | b"STATEMENT" | b"CONTEXT") {
            out.push(at, stop, TokenKind::Tag);
            return stop;
        }
    }
    // Words of the kernel and of programs that crashed, each only in its
    // usual place.
    let alarm = !path
        && match text {
            b"Oops" | b"BUG" => colon,
            b"segfault" => bytes[stop..].starts_with(b" at "),
            // `avc:  denied  {` of SELinux.
            b"denied" => bytes[..at].ends_with(b"avc:  "),
            _ => false,
        };
    if alarm {
        out.push(at, stop, TokenKind::Removed);
        return stop;
    }
    if text == b"panicked" && !path {
        out.push(at, stop, TokenKind::Removed);
        return panic_place(bytes, stop, out);
    }
    // A symbol of a kernel's call trace: `name+0x34/0x48`.
    if bytes[stop..].starts_with(b"+0x") {
        out.push(at, stop, TokenKind::Tag);
        return stop;
    }
    // Apache's message numbers.
    if colon && text.len() == 7 && text.starts_with(b"AH") && time::digits(bytes, at + 2, 5) {
        out.push(at, stop, TokenKind::Keyword);
        return stop;
    }
    // Java's `FINE` and `CONFIG` at the start of a line.
    if at == 0 && colon && is_fine(text) {
        out.push(at, stop, TokenKind::Tag);
        return stop;
    }
    if matches!(after, None | Some(b':'))
        && !path
        && (colon || at == 0 || is_dotted(text))
        && trace::is_exception(text)
    {
        out.push(at, stop, TokenKind::Removed);
        return stop;
    }
    if line.header && !path && is_component(bytes, at, stop) {
        out.push(at, stop, TokenKind::Tag);
        return stop;
    }
    // A word of the message ends the header; numbers and dashes do not.
    if text.first().is_some_and(u8::is_ascii_alphabetic) && !matches!(after, Some(b']' | b':')) {
        line.header = false;
    }
    stop.max(at + 1)
}

/// The `at file:line` of Rust's `panicked at`.
fn panic_place(bytes: &[u8], from: usize, out: &mut Sink<'_>) -> usize {
    if !bytes[from..].starts_with(b" at ") {
        return from;
    }
    let start = from + 4;
    let end = start
        + bytes[start..]
            .iter()
            .take(256)
            .take_while(|&&byte| !is_ws(byte))
            .count();
    let place = trim_end_colon(&bytes[start..end]);
    if !place.contains(&b':') {
        return from;
    }
    out.push(from + 1, from + 3, TokenKind::Keyword);
    out.push(start, start + place.len(), TokenKind::Key);
    end
}

fn trim_end_colon(text: &[u8]) -> &[u8] {
    text.strip_suffix(b":")
        .or_else(|| text.strip_suffix(b","))
        .unwrap_or(text)
}

/// The detail levels of `java.util.logging`.
fn is_fine(word: &[u8]) -> bool {
    matches!(word, b"FINE" | b"FINER" | b"FINEST" | b"CONFIG")
}

fn is_dotted(text: &[u8]) -> bool {
    text.contains(&b'.')
}

/// Whether the word at `at` follows "version", so `6.1.0.4` is no address.
fn follows_version(bytes: &[u8], at: usize) -> bool {
    let mut end = at;
    while end > 0 && matches!(bytes[end - 1], b' ' | b'=' | b':' | b'v') && at - end < 3 {
        end -= 1;
    }
    end >= 7 && bytes[end - 7..end].eq_ignore_ascii_case(b"version")
}

/// The component or logger of the header of an application's line: a dotted
/// or `::` name before ` - `, ` : ` or `: `.
fn is_component(bytes: &[u8], at: usize, stop: usize) -> bool {
    let text = &bytes[at..stop];
    let named = text.first().is_some_and(u8::is_ascii_alphabetic)
        && (text.contains(&b'.') || text.windows(2).any(|pair| pair == b"::"));
    if !named {
        return false;
    }
    let rest = &bytes[stop..bytes.len().min(stop + 40)];
    let after = &rest[skip_ws(rest, 0)..];
    after.starts_with(b"- ")
        || after.starts_with(b": ")
        || after.starts_with(b"]")
        || (stop < bytes.len() && bytes[stop] == b':' && bytes.get(stop + 1) == Some(&b' '))
}

/// A `key=value` pair. The values that say how something went get its colour.
fn key_value(bytes: &[u8], at: usize, stop: usize, out: &mut Sink<'_>) -> usize {
    out.push(at, stop, TokenKind::Key);
    out.push(stop, stop + 1, TokenKind::Punctuation);
    let key = &bytes[at..stop];
    let value = stop + 1;
    let quoted = bytes.get(value) == Some(&b'"');
    let start = value + usize::from(quoted);
    let end = start
        + bytes[start..]
            .iter()
            .take(16)
            .take_while(|&&byte| byte.is_ascii_alphanumeric())
            .count();
    let word = &bytes[start..end];
    let kind = if let Some(level) = level::json_key(key) {
        level::json_string(level, word)
    } else {
        match (key, word) {
            (b"status" | b"res" | b"result", b"sent" | b"success" | b"ok") => {
                Some(TokenKind::Added)
            }
            (b"status" | b"res" | b"result", b"deferred") => Some(TokenKind::Changed),
            (b"status" | b"res" | b"result", b"bounced" | b"failed" | b"failure" | b"expired") => {
                Some(TokenKind::Removed)
            }
            (b"type", _) if word.len() > 2 && at == 0 => Some(TokenKind::Tag),
            (b"apparmor", b"DENIED") => Some(TokenKind::Removed),
            _ => None,
        }
    };
    let closed = !quoted || bytes.get(end) == Some(&b'"');
    match kind {
        Some(kind) if closed => {
            let kind_end = end + usize::from(quoted);
            // `type=SYSCALL_X`: the whole record type.
            let kind_end = if kind == TokenKind::Tag && key == b"type" {
                kind_end
                    + bytes[kind_end..]
                        .iter()
                        .take_while(|&&byte| is_word(byte))
                        .count()
            } else {
                kind_end
            };
            out.push(value, kind_end, kind);
            kind_end
        }
        _ => stop + 1,
    }
}

/// The time of `audit(1709630130.123:456)` from its `(`.
fn audit_time(bytes: &[u8], open: usize, out: &mut Sink<'_>) -> usize {
    let close = bytes[open..].iter().take(40).position(|&byte| byte == b')');
    let Some(close) = close.map(|found| open + found) else {
        return open;
    };
    out.push(open, open + 1, TokenKind::Punctuation);
    out.push(open + 1, close, TokenKind::Comment);
    out.push(close, close + 1, TokenKind::Punctuation);
    close + 1
}
