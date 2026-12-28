//! The **key = value** family: INI files, Java properties, `.env`, `.gitconfig`,
//! `.editorconfig`, systemd units, `.desktop` files and Windows `.reg` files.
//! A language is a [`KeyValueRules`] table.

use super::scan::{
    ends_with_continuation, is_bool_word, is_word, is_ws, looks_numeric, scan_quoted,
    scan_string_body, skip_ws, trim_end,
};
use super::{Carry, LexState, Sink, TokenKind};

/// What distinguishes one key = value dialect from another.
#[derive(Clone, Copy, Debug)]
pub struct KeyValueRules {
    /// Bytes that start a comment at the start of a line.
    pub comments: &'static [u8],
    /// Whether a comment byte after white space ends a value as well.
    pub inline_comments: bool,
    /// `[section]` headers.
    pub sections: bool,
    /// Bytes that end a key; the first one found is the separator.
    pub separators: &'static [u8],
    /// Whether white space also ends a key (Java properties).
    pub space_separates: bool,
    /// Bytes that open a quoted value (at the start of a word).
    pub quotes: &'static [u8],
    /// A quoted key (`"name"=...` in `.reg` files).
    pub quoted_keys: bool,
    /// A quoted value may go on over several lines.
    pub multiline_quotes: bool,
    /// Backslash escapes inside double quotes.
    pub escapes: bool,
    /// A trailing backslash continues the value on the next line.
    pub continuation: bool,
    /// An optional `export ` before the key (`.env` files).
    pub export_prefix: bool,
    /// `$NAME` and `${NAME}` in values.
    pub variables: bool,
    /// Windows registry files: the `@` key, `dword:`-style value types and
    /// the version header.
    pub registry: bool,
}

impl KeyValueRules {
    /// The shared starting point of the tables.
    pub const BASE: KeyValueRules = KeyValueRules {
        comments: b"#;",
        inline_comments: false,
        sections: false,
        separators: b"=",
        space_separates: false,
        quotes: b"",
        quoted_keys: false,
        multiline_quotes: false,
        escapes: false,
        continuation: false,
        export_prefix: false,
        variables: false,
        registry: false,
    };
}

pub(crate) fn lex(
    rules: &KeyValueRules,
    line: &str,
    state: LexState,
    out: &mut Sink<'_>,
) -> LexState {
    let bytes = line.as_bytes();
    match state.carry {
        Carry::String => {
            let (end, closed) =
                scan_string_body(bytes, 0, state.quote, quote_escapes(rules, state.quote));
            out.push(0, end, TokenKind::String);
            if !closed {
                return state;
            }
            value(rules, bytes, end, end, out)
        }
        Carry::Continuation => value(rules, bytes, 0, 0, out),
        _ => start_of_line(rules, bytes, out),
    }
}

fn quote_escapes(rules: &KeyValueRules, quote: u8) -> bool {
    rules.escapes && quote == b'"'
}

fn start_of_line(rules: &KeyValueRules, bytes: &[u8], out: &mut Sink<'_>) -> LexState {
    let end = bytes.len();
    let mut at = skip_ws(bytes, 0);
    if at == end {
        return LexState::default();
    }
    let first = bytes[at];
    if rules.comments.contains(&first) {
        out.push(at, end, TokenKind::Comment);
        return LexState::default();
    }
    if rules.registry
        && (bytes[at..].starts_with(b"Windows Registry Editor")
            || bytes[at..].starts_with(b"REGEDIT"))
    {
        out.push(at, trim_end(bytes, at, end), TokenKind::Keyword);
        return LexState::default();
    }
    if rules.sections && first == b'[' {
        section(rules, bytes, at, out);
        return LexState::default();
    }
    if rules.export_prefix
        && bytes[at..].starts_with(b"export")
        && bytes.get(at + 6).is_some_and(|&byte| is_ws(byte))
    {
        out.push(at, at + 6, TokenKind::Keyword);
        at = skip_ws(bytes, at + 6);
    }
    let key_start = at;
    let key_end = if rules.quoted_keys && bytes.get(at) == Some(&b'"') {
        scan_quoted(bytes, at, true).0
    } else if rules.registry && bytes.get(at) == Some(&b'@') {
        at + 1
    } else {
        let mut stop = at;
        while stop < end
            && !rules.separators.contains(&bytes[stop])
            && !(rules.space_separates && is_ws(bytes[stop]))
        {
            stop += 1;
        }
        trim_end(bytes, key_start, stop)
    };
    out.push(key_start, key_end, TokenKind::Key);
    let mut at = skip_ws(bytes, key_end);
    if at < end && rules.separators.contains(&bytes[at]) {
        out.push(at, at + 1, TokenKind::Punctuation);
        at += 1;
    }
    let value_start = skip_ws(bytes, at);
    value(rules, bytes, value_start, value_start, out)
}

/// `[name]`, `[[name]]` and `[remote "origin"]`: the brackets are punctuation,
/// the name a tag, quoted parts strings; a comment may follow.
fn section(rules: &KeyValueRules, bytes: &[u8], open: usize, out: &mut Sink<'_>) {
    let end = bytes.len();
    out.push(open, open + 1, TokenKind::Punctuation);
    let mut at = open + 1;
    let mut name_start = at;
    while at < end && bytes[at] != b']' {
        if bytes[at] == b'"' {
            out.push(name_start, at, TokenKind::Tag);
            let (quote_end, _) = scan_quoted(bytes, at, true);
            // Stay inside the line even for an unclosed quote.
            out.push(at, quote_end, TokenKind::String);
            at = quote_end;
            name_start = at;
        } else {
            at += 1;
        }
    }
    out.push(name_start, at, TokenKind::Tag);
    if at < end {
        out.push(at, at + 1, TokenKind::Punctuation);
        at += 1;
    }
    let at = skip_ws(bytes, at);
    if at < end && rules.comments.contains(&bytes[at]) {
        out.push(at, end, TokenKind::Comment);
    }
}

/// Lexes the value text from `from`; `value_start` is where the value began
/// (a comment byte right there starts a comment). Returns the carried state.
fn value(
    rules: &KeyValueRules,
    bytes: &[u8],
    from: usize,
    value_start: usize,
    out: &mut Sink<'_>,
) -> LexState {
    let end = bytes.len();
    let mut at = from;
    let mut carry = LexState::default();
    while at < end {
        let byte = bytes[at];
        if is_ws(byte) {
            at += 1;
            continue;
        }
        if rules.quotes.contains(&byte) {
            let (stop, closed) = scan_quoted(bytes, at, quote_escapes(rules, byte));
            out.push(at, stop, TokenKind::String);
            if !closed && rules.multiline_quotes {
                carry.carry = Carry::String;
                carry.quote = byte;
                return carry;
            }
            at = stop;
            continue;
        }
        if rules.inline_comments
            && rules.comments.contains(&byte)
            && (at == value_start || is_ws(bytes[at - 1]))
        {
            out.push(at, end, TokenKind::Comment);
            return LexState::default();
        }
        if rules.variables && byte == b'$' {
            at = variable(bytes, at, out);
            continue;
        }
        // A word: up to white space (and a variable).
        let word_start = at;
        while at < end && !is_ws(bytes[at]) && !(rules.variables && bytes[at] == b'$') {
            at += 1;
        }
        let word = &bytes[word_start..at];
        if rules.registry {
            if let Some(colon) = registry_type(word) {
                out.push(word_start, word_start + colon + 1, TokenKind::Keyword);
                out.push(word_start + colon + 1, at, TokenKind::Number);
                continue;
            }
            if word == b"-" {
                out.push(word_start, at, TokenKind::Punctuation);
                continue;
            }
        }
        if looks_numeric(word) {
            out.push(word_start, at, TokenKind::Number);
        } else if is_bool_word(word) {
            out.push(word_start, at, TokenKind::Keyword);
        }
    }
    if rules.continuation && ends_with_continuation(bytes) {
        carry.carry = Carry::Continuation;
    }
    carry
}

/// `$NAME` or `${NAME}` at `at`; returns the index after it.
fn variable(bytes: &[u8], at: usize, out: &mut Sink<'_>) -> usize {
    let mut stop = at + 1;
    if bytes.get(stop) == Some(&b'{') {
        while stop < bytes.len() && bytes[stop] != b'}' {
            stop += 1;
        }
        stop = (stop + 1).min(bytes.len());
    } else {
        while stop < bytes.len() && is_word(bytes[stop]) {
            stop += 1;
        }
    }
    out.push(at, stop, TokenKind::Tag);
    stop
}

/// The index of the colon of a registry value type (`dword:`, `hex(2):`,
/// `qword:`, `hex:`) at the start of `word`.
fn registry_type(word: &[u8]) -> Option<usize> {
    let colon = word.iter().position(|&byte| byte == b':')?;
    let kind = &word[..colon];
    let name_len = kind
        .iter()
        .position(|&byte| byte == b'(')
        .unwrap_or(kind.len());
    let name = &kind[..name_len];
    let known = [&b"dword"[..], b"qword", b"hex"]
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate));
    let tail_ok = name_len == kind.len()
        || (kind.ends_with(b")")
            && kind[name_len + 1..kind.len() - 1]
                .iter()
                .all(u8::is_ascii_hexdigit));
    (known && tail_ok).then_some(colon)
}

/// INI files: `;` and `#` comments, `[sections]`, `key = value` or `key: value`.
pub static INI: KeyValueRules = KeyValueRules {
    separators: b"=:",
    sections: true,
    inline_comments: true,
    quotes: b"\"'",
    ..KeyValueRules::BASE
};

/// Java `.properties`: `#` and `!` comments, `=`, `:` or white space between
/// key and value, backslash continuation.
pub static PROPERTIES: KeyValueRules = KeyValueRules {
    comments: b"#!",
    separators: b"=:",
    space_separates: true,
    continuation: true,
    ..KeyValueRules::BASE
};

/// `.env` files: `#` comments, an optional `export`, quoted values (double
/// quoted ones may go over several lines), `$VAR` and `${VAR}`.
pub static ENV: KeyValueRules = KeyValueRules {
    comments: b"#",
    inline_comments: true,
    quotes: b"\"'",
    multiline_quotes: true,
    escapes: true,
    export_prefix: true,
    variables: true,
    ..KeyValueRules::BASE
};

/// `.gitconfig` and `.gitmodules`: `[section "subsection"]`, `#` and `;` comments.
pub static GITCONFIG: KeyValueRules = KeyValueRules {
    sections: true,
    inline_comments: true,
    quotes: b"\"",
    escapes: true,
    continuation: true,
    ..KeyValueRules::BASE
};

/// `.editorconfig`: sections are glob patterns, no inline comments.
pub static EDITORCONFIG: KeyValueRules = KeyValueRules {
    sections: true,
    ..KeyValueRules::BASE
};

/// systemd units: `[Unit]`, `Key=value`, `#` and `;` comments, `$VAR`,
/// backslash continuation.
pub static SYSTEMD: KeyValueRules = KeyValueRules {
    sections: true,
    continuation: true,
    variables: true,
    quotes: b"\"'",
    escapes: true,
    ..KeyValueRules::BASE
};

/// `.desktop` entries: `[Desktop Entry]`, `Name[pl]=...`, `#` comments.
pub static DESKTOP: KeyValueRules = KeyValueRules {
    comments: b"#",
    sections: true,
    ..KeyValueRules::BASE
};

/// Windows registry files: `[HKEY_...]`, `"name"=...`, `@=...`, typed values.
pub static REGISTRY: KeyValueRules = KeyValueRules {
    comments: b";",
    sections: true,
    quoted_keys: true,
    quotes: b"\"",
    escapes: true,
    continuation: true,
    registry: true,
    ..KeyValueRules::BASE
};
