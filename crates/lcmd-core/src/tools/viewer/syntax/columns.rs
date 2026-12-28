//! Records of fields: CSV and TSV (each column in its own colour, quoted
//! fields also across lines), `fstab`, `crontab`, `hosts`, `passwd` and
//! `group`. A language is a [`ColumnsRules`] table.
//!
//! The colour of a column is one of the kinds of `kinds`: a table that
//! `cycle`s (CSV) repeats them, the others use the last one for the columns
//! after the table. A quoted CSV field that goes over lines is kept in the
//! state ([`Carry::String`] with the column in `depth`), so the lines after it
//! keep the column's colour and the next fields stay in step.

use super::scan::{is_ws, skip_ws, trim_end};
use super::{Carry, LexState, Sink, TokenKind};

/// What separates the fields of a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Separator {
    /// One byte (a comma, a tab, a colon); fields may be empty.
    Byte(u8),
    /// Runs of white space.
    Space,
}

/// What distinguishes one record format from another.
#[derive(Clone, Copy, Debug)]
pub struct ColumnsRules {
    pub separator: Separator,
    /// A line starting with this byte (after white space) is a comment.
    pub comment: Option<u8>,
    /// Fields in double quotes with `""` inside (CSV).
    pub quotes: bool,
    /// The colour of each column.
    pub kinds: &'static [TokenKind],
    /// The colours repeat (instead of the last one going on).
    pub cycle: bool,
    /// From this column on the rest of the line is one field (the command of
    /// a crontab line).
    pub rest_from: Option<u8>,
    /// A first field starting with `@` (`@reboot`) stands for the time
    /// columns.
    pub at_shortcuts: bool,
    /// `NAME=value` lines (crontab).
    pub assignments: bool,
    /// The separator is found from the file's first line (CSV) instead of
    /// being the one in `separator`, which is then the fallback.
    pub detect: bool,
}

impl ColumnsRules {
    fn kind(&self, column: usize) -> TokenKind {
        let kinds = self.kinds;
        if self.cycle {
            kinds[column % kinds.len()]
        } else {
            kinds[column.min(kinds.len() - 1)]
        }
    }
}

pub(crate) fn lex(
    rules: &ColumnsRules,
    line: &str,
    state: LexState,
    out: &mut Sink<'_>,
) -> LexState {
    match rules.separator {
        Separator::Byte(separator) if rules.detect => {
            // The first line of the file decides; the state keeps the choice.
            let separator = if state.sep == 0 {
                detect_separator(line.as_bytes(), separator)
            } else {
                state.sep
            };
            let mut next = by_byte(rules, separator, line.as_bytes(), state, out);
            next.sep = separator;
            next
        }
        Separator::Byte(separator) => by_byte(rules, separator, line.as_bytes(), state, out),
        Separator::Space => by_space(rules, line.as_bytes(), out),
    }
}

/// The separator of a file from its first line: the most frequent of `,` `;`
/// tab and `|` outside quotes; a tie goes to `fallback` (the comma).
fn detect_separator(bytes: &[u8], fallback: u8) -> u8 {
    const CANDIDATES: [u8; 4] = *b",;\t|";
    let mut counts = [0_usize; 4];
    let mut quoted = false;
    for &byte in bytes {
        if byte == b'"' {
            quoted = !quoted;
        } else if !quoted && let Some(index) = CANDIDATES.iter().position(|&c| c == byte) {
            counts[index] += 1;
        }
    }
    let mut best = fallback;
    let mut best_count = CANDIDATES
        .iter()
        .position(|&c| c == fallback)
        .map_or(0, |index| counts[index]);
    for (index, &count) in counts.iter().enumerate() {
        if count > best_count {
            best = CANDIDATES[index];
            best_count = count;
        }
    }
    best
}

fn by_byte(
    rules: &ColumnsRules,
    separator: u8,
    bytes: &[u8],
    state: LexState,
    out: &mut Sink<'_>,
) -> LexState {
    let end = bytes.len();
    let mut at = 0;
    let mut column = 0;
    if state.carry == Carry::String {
        // The rest of a quoted field of an earlier line.
        column = usize::from(state.depth);
        let (stop, closed) = quoted_end(bytes, 0);
        out.push(0, stop, rules.kind(column));
        if !closed {
            return state;
        }
        at = stop;
    } else if let Some(comment) = rules.comment {
        let first = skip_ws(bytes, 0);
        if bytes.get(first) == Some(&comment) {
            out.push(first, end, TokenKind::Comment);
            return LexState::default();
        }
    }
    let mut in_field = at > 0;
    loop {
        let kind = rules.kind(column);
        if !in_field && rules.quotes && bytes.get(at) == Some(&b'"') {
            let (stop, closed) = quoted_end(bytes, at + 1);
            out.push(at, stop, kind);
            if !closed {
                return LexState {
                    carry: Carry::String,
                    quote: b'"',
                    depth: u8::try_from(column.min(255)).unwrap_or(u8::MAX),
                    ..LexState::default()
                };
            }
            at = stop;
        }
        // The rest of the field, up to the separator.
        let stop = bytes[at..]
            .iter()
            .position(|&byte| byte == separator)
            .map_or(end, |offset| at + offset);
        out.push(at, stop, kind);
        if stop >= end {
            return LexState::default();
        }
        out.push(stop, stop + 1, TokenKind::Punctuation);
        at = stop + 1;
        column += 1;
        in_field = false;
    }
}

/// The end of a quoted field, from `from` inside the quotes: after the closing
/// quote, or the line's end when the field goes on.
fn quoted_end(bytes: &[u8], from: usize) -> (usize, bool) {
    let mut at = from;
    while at < bytes.len() {
        if bytes[at] == b'"' {
            if bytes.get(at + 1) == Some(&b'"') {
                at += 2;
                continue;
            }
            return (at + 1, true);
        }
        at += 1;
    }
    (bytes.len(), false)
}

fn by_space(rules: &ColumnsRules, bytes: &[u8], out: &mut Sink<'_>) -> LexState {
    let end = bytes.len();
    let mut at = skip_ws(bytes, 0);
    if at == end {
        return LexState::default();
    }
    if rules.comment == Some(bytes[at]) {
        out.push(at, end, TokenKind::Comment);
        return LexState::default();
    }
    let mut column = 0;
    let word_end = |from: usize| {
        bytes[from..]
            .iter()
            .position(|&byte| is_ws(byte))
            .map_or(end, |offset| from + offset)
    };
    if rules.assignments {
        let stop = word_end(at);
        let word = &bytes[at..stop];
        if let Some(equals) = word.iter().position(|&byte| byte == b'=')
            && equals > 0
            && word[0].is_ascii_alphabetic()
        {
            out.push(at, at + equals, TokenKind::Key);
            out.push(at + equals, at + equals + 1, TokenKind::Punctuation);
            out.push(
                at + equals + 1,
                trim_end(bytes, at + equals + 1, end),
                TokenKind::String,
            );
            return LexState::default();
        }
    }
    if rules.at_shortcuts && bytes[at] == b'@' {
        let stop = word_end(at);
        out.push(at, stop, TokenKind::Keyword);
        at = skip_ws(bytes, stop);
        column = rules.rest_from.map_or(1, usize::from);
    }
    while at < end {
        if rules
            .rest_from
            .is_some_and(|from| usize::from(from) == column)
        {
            out.push(at, trim_end(bytes, at, end), rules.kind(column));
            break;
        }
        if rules.comment == Some(bytes[at]) {
            out.push(at, end, TokenKind::Comment);
            break;
        }
        let stop = word_end(at);
        out.push(at, stop, rules.kind(column));
        column += 1;
        at = skip_ws(bytes, stop);
    }
    LexState::default()
}

use TokenKind::{Comment, Key, Keyword, Number, String as Str, Tag};

/// Comma, semicolon, tab or bar separated values (the first line decides);
/// the colours cycle through five kinds.
pub static CSV: ColumnsRules = ColumnsRules {
    detect: true,
    separator: Separator::Byte(b','),
    comment: None,
    quotes: true,
    kinds: &[Key, Str, Number, Tag, Keyword],
    cycle: true,
    rest_from: None,
    at_shortcuts: false,
    assignments: false,
};

/// Tab separated values.
pub static TSV: ColumnsRules = ColumnsRules {
    detect: false,
    separator: Separator::Byte(b'\t'),
    quotes: false,
    ..CSV
};

/// `/etc/fstab`: device, mount point, type, options, dump, pass.
pub static FSTAB: ColumnsRules = ColumnsRules {
    separator: Separator::Space,
    comment: Some(b'#'),
    quotes: false,
    kinds: &[Tag, Key, Keyword, Str, Number, Number],
    cycle: false,
    rest_from: None,
    at_shortcuts: false,
    assignments: false,
    detect: false,
};

/// A crontab: five time fields and the command; `NAME=value` lines.
pub static CRONTAB: ColumnsRules = ColumnsRules {
    separator: Separator::Space,
    comment: Some(b'#'),
    quotes: false,
    kinds: &[Number, Number, Number, Number, Number, Str],
    cycle: false,
    rest_from: Some(5),
    at_shortcuts: true,
    assignments: true,
    detect: false,
};

/// `/etc/hosts`: an address, the name and its aliases.
pub static HOSTS: ColumnsRules = ColumnsRules {
    separator: Separator::Space,
    comment: Some(b'#'),
    quotes: false,
    kinds: &[Number, Key, Tag],
    cycle: false,
    rest_from: None,
    at_shortcuts: false,
    assignments: false,
    detect: false,
};

/// `/etc/passwd`: name, password, uid, gid, comment, home, shell.
pub static PASSWD: ColumnsRules = ColumnsRules {
    separator: Separator::Byte(b':'),
    comment: Some(b'#'),
    quotes: false,
    kinds: &[Key, Comment, Number, Number, Str, Tag, Keyword],
    cycle: false,
    rest_from: None,
    at_shortcuts: false,
    assignments: false,
    detect: false,
};

/// `/etc/group`: name, password, gid, members.
pub static GROUP: ColumnsRules = ColumnsRules {
    separator: Separator::Byte(b':'),
    comment: Some(b'#'),
    quotes: false,
    kinds: &[Key, Comment, Number, Str],
    cycle: false,
    rest_from: None,
    at_shortcuts: false,
    assignments: false,
    detect: false,
};
