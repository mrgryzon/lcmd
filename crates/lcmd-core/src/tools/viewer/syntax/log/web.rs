//! Web server logs: the request and status of access logs, the virtual host in
//! front, the fields of nginx's error log and the W3C extended format of IIS.

use super::super::scan::{is_ws, skip_ws};
use super::super::{LexState, Sink, TokenKind};
use super::{level, net, time};

const METHODS: [&[u8]; 16] = [
    b"GET",
    b"HEAD",
    b"POST",
    b"PUT",
    b"DELETE",
    b"CONNECT",
    b"OPTIONS",
    b"TRACE",
    b"PATCH",
    b"PROPFIND",
    b"PROPPATCH",
    b"MKCOL",
    b"COPY",
    b"MOVE",
    b"LOCK",
    b"UNLOCK",
];

/// The longest request line looked at.
const REQUEST_REACH: usize = 8192;

/// The colour of an HTTP status.
fn status_kind(status: &[u8]) -> Option<TokenKind> {
    if status.len() != 3 || !status.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(match status[0] {
        b'1' | b'3' => TokenKind::Key,
        b'2' => TokenKind::Added,
        b'4' => TokenKind::Changed,
        b'5' => TokenKind::Removed,
        _ => return None,
    })
}

/// A quoted request (`"GET /path HTTP/1.1"`) opening at `open`: the method,
/// the protocol and the status after it. Returns where to go on; `None` when
/// the quote is no request.
pub(crate) fn request(bytes: &[u8], open: usize, out: &mut Sink<'_>) -> Option<usize> {
    let start = open + 1;
    let method_end = bytes[start..]
        .iter()
        .take(10)
        .position(|&byte| byte == b' ')?
        + start;
    let method = &bytes[start..method_end];
    if !METHODS.contains(&method) {
        return None;
    }
    let limit = bytes.len().min(start + REQUEST_REACH);
    let close = bytes[method_end..limit]
        .iter()
        .position(|&byte| byte == b'"')?
        + method_end;
    out.push(open, start, TokenKind::Punctuation);
    out.push(start, method_end, TokenKind::Keyword);
    if let Some(space) = bytes[method_end..close]
        .iter()
        .rposition(|&byte| byte == b' ')
    {
        let protocol = method_end + space + 1;
        if bytes[protocol..close].starts_with(b"HTTP/") {
            out.push(protocol, close, TokenKind::Comment);
        }
    }
    out.push(close, close + 1, TokenKind::Punctuation);
    Some(close + 1)
}

/// The status and size of an access log line, right after its request.
/// `None` when the line does not go on that way.
pub(crate) fn status(bytes: &[u8], after: usize, out: &mut Sink<'_>) -> Option<usize> {
    if bytes.get(after) != Some(&b' ') {
        return None;
    }
    let from = after + 1;
    let code = bytes.get(from..from + 3)?;
    let kind = status_kind(code)?;
    let stop = from + 3;
    if bytes.get(stop).is_some_and(|&byte| byte != b' ') {
        return None;
    }
    out.push(from, stop, kind);
    // The size: digits or `-`, left as plain text.
    let size = skip_ws(bytes, stop);
    let end = size
        + bytes[size..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit() || **byte == b'-')
            .count();
    Some(end)
}

/// The referrer and the user agent after the size: dimmed, they are long and
/// seldom what one looks for.
pub(crate) fn trailing_quotes(bytes: &[u8], mut at: usize, out: &mut Sink<'_>) -> usize {
    for _ in 0..3 {
        let open = skip_ws(bytes, at);
        if bytes.get(open) != Some(&b'"') {
            break;
        }
        let mut close = open + 1;
        while close < bytes.len() && bytes[close] != b'"' {
            close += 1 + usize::from(bytes[close] == b'\\');
        }
        if close >= bytes.len() {
            break;
        }
        out.push(open, close + 1, TokenKind::Comment);
        at = close + 1;
    }
    at
}

/// The start of an access log line: an optional virtual host, then the client
/// address before `ident user [date]`. Returns where to go on.
pub(crate) fn client(bytes: &[u8], out: &mut Sink<'_>) -> Option<usize> {
    let token = |from: usize| {
        from + bytes[from..]
            .iter()
            .take(256)
            .take_while(|&&byte| !is_ws(byte))
            .count()
    };
    // The date in brackets must follow, else this is no access log.
    let head = &bytes[..bytes.len().min(512)];
    let date = head.iter().position(|&byte| byte == b'[')? + 1;
    (date >= 2 && bytes[date - 2] == b' ').then_some(())?;
    (time::digits(bytes, date, 2) && bytes.get(date + 2) == Some(&b'/')).then_some(())?;
    let first = token(0);
    let second = skip_ws(bytes, first);
    let second_end = token(second);
    let is_address = |from: usize, to: usize| net::address(bytes, from) == Some(to);
    // `ident` is `-` almost always.
    let vhost = second_end < date && is_address(second, second_end);
    let (address, address_end) = if vhost {
        out.push(0, first, TokenKind::Tag);
        (second, second_end)
    } else {
        (0, first)
    };
    (address_end < date).then_some(())?;
    let ident = skip_ws(bytes, address_end);
    (vhost || is_address(address, address_end) || bytes.get(ident) == Some(&b'-')).then_some(())?;
    out.push(address, address_end, TokenKind::Key);
    Some(address_end)
}

/// The fields of nginx's error log that follow the message, as keys.
pub(crate) fn error_field(word: &[u8]) -> bool {
    matches!(
        word,
        b"client" | b"server" | b"request" | b"upstream" | b"host" | b"referrer" | b"subrequest"
    )
}

/// A `#Fields:` or another directive of the W3C extended format. Returns the
/// state for the lines after it, `None` when the line is no directive.
pub(crate) fn directive(bytes: &[u8], state: LexState, out: &mut Sink<'_>) -> Option<LexState> {
    const DIRECTIVES: [&[u8]; 7] = [
        b"#Software:",
        b"#Version:",
        b"#Date:",
        b"#Fields:",
        b"#Start-Date:",
        b"#End-Date:",
        b"#Remark:",
    ];
    let name = DIRECTIVES.iter().find(|name| bytes.starts_with(name))?;
    out.push(0, name.len() - 1, TokenKind::Key);
    out.push(name.len() - 1, name.len(), TokenKind::Punctuation);
    if *name != b"#Fields:" {
        out.push(skip_ws(bytes, name.len()), bytes.len(), TokenKind::Comment);
        return Some(state);
    }
    let mut next = LexState::default();
    let mut at = skip_ws(bytes, name.len());
    let mut column: u16 = 0;
    while at < bytes.len() && column < u16::from(u8::MAX) - 1 {
        let stop = at + bytes[at..].iter().take_while(|&&byte| !is_ws(byte)).count();
        match &bytes[at..stop] {
            b"sc-status" => next.aux = column + 1,
            b"cs-method" => next.indent = column + 1,
            b"cs(User-Agent)" => next.depth = u8::try_from(column + 1).unwrap_or(0),
            _ => {}
        }
        out.push(at, stop, TokenKind::Tag);
        at = skip_ws(bytes, stop);
        column += 1;
    }
    Some(next)
}

/// A data line under `#Fields:`, told by columns. `None` when the line does
/// not look like one (it does not start with a date or a time).
pub(crate) fn data_line(bytes: &[u8], state: LexState, out: &mut Sink<'_>) -> Option<()> {
    if state.aux == 0 {
        return None;
    }
    time::timestamp(bytes, 0)?;
    let mut at = 0;
    let mut column: u16 = 0;
    while at < bytes.len() {
        let stop = at + bytes[at..].iter().take_while(|&&byte| !is_ws(byte)).count();
        let text = &bytes[at..stop];
        column = column.saturating_add(1);
        if text == b"-" {
            out.push(at, stop, TokenKind::Punctuation);
        } else if column == state.aux {
            if let Some(kind) = status_kind(text) {
                out.push(at, stop, kind);
            }
        } else if column == state.indent {
            out.push(at, stop, TokenKind::Keyword);
        } else if column == u16::from(state.depth)
            || time::timestamp(&bytes[..stop], at).is_some_and(|(end, _)| end == stop)
        {
            out.push(at, stop, TokenKind::Comment);
        } else if net::address(bytes, at) == Some(stop) {
            out.push(at, stop, TokenKind::Number);
        } else if let Some(kind) = level::level_of(text, false) {
            out.push(at, stop, kind);
        }
        at = skip_ws(bytes, stop.max(at + 1));
    }
    Some(())
}
