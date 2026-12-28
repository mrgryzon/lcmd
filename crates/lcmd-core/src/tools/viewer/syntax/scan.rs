//! Byte-level helpers shared by the lexers. They work on the bytes of a line
//! and only ever stop at ASCII bytes or at the end, so every index they return
//! is a character boundary of the line.

/// Space, tab, carriage return, vertical tab, form feed.
pub(crate) fn is_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | 0x0b | 0x0c)
}

/// Index of the first non-white-space byte at or after `from`.
pub(crate) fn skip_ws(bytes: &[u8], mut from: usize) -> usize {
    while from < bytes.len() && is_ws(bytes[from]) {
        from += 1;
    }
    from
}

/// `end` moved back over trailing white space, but not before `start`.
pub(crate) fn trim_end(bytes: &[u8], start: usize, mut end: usize) -> usize {
    while end > start && is_ws(bytes[end - 1]) {
        end -= 1;
    }
    end
}

/// Letters, digits and underscore (and any non-ASCII byte).
pub(crate) fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// Scans a string that starts at `open` (the opening quote) and returns the
/// index after the closing quote, or the line length when it does not close.
/// With `escapes` a backslash skips the next byte.
pub(crate) fn scan_quoted(bytes: &[u8], open: usize, escapes: bool) -> (usize, bool) {
    let Some(&quote) = bytes.get(open) else {
        return (open, false);
    };
    scan_string_body(bytes, open + 1, quote, escapes)
}

/// Like [`scan_quoted`], starting inside the string at `from`.
pub(crate) fn scan_string_body(
    bytes: &[u8],
    mut from: usize,
    quote: u8,
    escapes: bool,
) -> (usize, bool) {
    while from < bytes.len() {
        let byte = bytes[from];
        if escapes && byte == b'\\' {
            from += 2;
            continue;
        }
        from += 1;
        if byte == quote {
            return (from, true);
        }
    }
    (bytes.len(), false)
}

/// Scans a multi-line string body for `quote` repeated three times, starting
/// inside the string at `from`. Returns the index after the closing delimiter
/// (up to five quotes at the end are all part of it, as in TOML) and whether
/// it closed.
pub(crate) fn scan_triple(
    bytes: &[u8],
    mut from: usize,
    quote: u8,
    escapes: bool,
) -> (usize, bool) {
    while from < bytes.len() {
        let byte = bytes[from];
        if escapes && byte == b'\\' {
            from += 2;
            continue;
        }
        if byte == quote && bytes[from..].starts_with(&[quote, quote, quote]) {
            let mut end = from + 3;
            while end < bytes.len() && bytes[end] == quote && end < from + 5 {
                end += 1;
            }
            return (end, true);
        }
        from += 1;
    }
    (bytes.len(), false)
}

/// Whether the line (ignoring trailing white space) ends in an odd number of
/// backslashes: the last one escapes the line break.
pub(crate) fn ends_with_continuation(bytes: &[u8]) -> bool {
    let end = trim_end(bytes, 0, bytes.len());
    let slashes = bytes[..end]
        .iter()
        .rev()
        .take_while(|&&byte| byte == b'\\')
        .count();
    slashes % 2 == 1
}

/// Whether `word` reads as a number: optional sign, digits with `_ , .`
/// inside, an exponent, `0x` hexadecimal, a time or date made of digits and
/// `: -`, and a short unit such as `ms` or `MiB` after it.
pub(crate) fn looks_numeric(word: &[u8]) -> bool {
    let body = match word.first() {
        Some(b'-' | b'+') => &word[1..],
        _ => word,
    };
    let Some(&first) = body.first() else {
        return false;
    };
    if !(first.is_ascii_digit() || (first == b'.' && body.get(1).is_some_and(u8::is_ascii_digit))) {
        return false;
    }
    if body.len() > 2
        && body[0] == b'0'
        && matches!(body[1], b'x' | b'X' | b'o' | b'O' | b'b' | b'B')
    {
        return body[2..]
            .iter()
            .all(|byte| byte.is_ascii_hexdigit() || *byte == b'_');
    }
    let digits_end = body
        .iter()
        .position(|byte| {
            !(byte.is_ascii_digit() || matches!(byte, b'_' | b',' | b'.' | b':' | b'-' | b'/'))
        })
        .unwrap_or(body.len());
    let rest = &body[digits_end..];
    if rest.is_empty() {
        return true;
    }
    // An exponent: 1e10, 2.5E-3.
    if matches!(rest[0], b'e' | b'E') {
        let tail = rest[1..]
            .strip_prefix(b"-")
            .or_else(|| rest[1..].strip_prefix(b"+"))
            .unwrap_or(&rest[1..]);
        return !tail.is_empty() && tail.iter().all(u8::is_ascii_digit);
    }
    rest.len() <= 3 && rest.iter().all(u8::is_ascii_alphabetic)
}

/// Whether `word` is a boolean-like keyword (case-insensitive).
pub(crate) fn is_bool_word(word: &[u8]) -> bool {
    [
        &b"true"[..],
        b"false",
        b"yes",
        b"no",
        b"on",
        b"off",
        b"null",
        b"none",
    ]
    .iter()
    .any(|candidate| word.eq_ignore_ascii_case(candidate))
}

/// The index of the character after the one that starts at or contains `at`
/// (never past the end, always a character boundary of valid UTF-8).
pub(crate) fn next_char(bytes: &[u8], at: usize) -> usize {
    let mut next = at + 1;
    while next < bytes.len() && (bytes[next] & 0xC0) == 0x80 {
        next += 1;
    }
    next.min(bytes.len())
}

/// The index of the first occurrence of `needle` in `bytes` at or after
/// `from`.
pub(crate) fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || from >= bytes.len() {
        return None;
    }
    let first = needle[0];
    let mut at = from;
    while at + needle.len() <= bytes.len() {
        if bytes[at] == first && bytes[at..].starts_with(needle) {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// Whether a word may start with `byte`: a letter, an underscore or a byte of a
/// non-ASCII character.
pub(crate) fn is_word_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}
