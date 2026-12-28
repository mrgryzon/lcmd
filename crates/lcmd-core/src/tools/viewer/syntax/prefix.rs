//! Line-oriented formats told by the start of a line: gettext `.po` files,
//! CUE sheets and SRT or `WebVTT` subtitles. A language is a [`PrefixRules`]
//! table. Nothing spans lines, so the state is always the plain one.

use super::scan::{is_word, is_word_start, is_ws, next_char, skip_ws, trim_end};
use super::{LexState, Sink, TokenKind};

/// Which numbers are coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Numbers {
    None,
    /// Time codes (`00:01:02,500`) and a line made only of digits.
    Timecodes,
    /// Every number (CUE sheets: track numbers and indexes).
    All,
}

/// What distinguishes one line-oriented format from another.
#[derive(Clone, Copy, Debug)]
pub struct PrefixRules {
    /// First words of a line that are keywords (`msgid`, `TRACK`).
    pub keywords: &'static [&'static str],
    pub case_insensitive: bool,
    /// First words after which the rest of the line is a comment (`REM`,
    /// `NOTE`).
    pub comment_words: &'static [&'static str],
    /// Line prefixes of comment lines, longest first.
    pub comments: &'static [&'static str],
    /// Line prefixes after which the rest of the line is keywords (`#,`
    /// flags of a `.po` entry).
    pub flags: &'static [&'static str],
    /// `"..."` strings.
    pub quoted: bool,
    pub numbers: Numbers,
    /// `-->` between time codes.
    pub arrow: bool,
    /// `<i>` and `{\an8}` markup in the text.
    pub tags: bool,
}

pub(crate) fn lex(
    rules: &PrefixRules,
    line: &str,
    _state: LexState,
    out: &mut Sink<'_>,
) -> LexState {
    let bytes = line.as_bytes();
    let end = bytes.len();
    let at = skip_ws(bytes, 0);
    if at == end {
        return LexState::default();
    }
    let rest = &bytes[at..];
    for flags in rules.flags {
        if rest.starts_with(flags.as_bytes()) {
            let from = at + flags.len();
            out.push(at, from, TokenKind::Punctuation);
            out.push(
                skip_ws(bytes, from),
                trim_end(bytes, from, end),
                TokenKind::Keyword,
            );
            return LexState::default();
        }
    }
    for comment in rules.comments {
        if rest.starts_with(comment.as_bytes()) {
            out.push(at, end, TokenKind::Comment);
            return LexState::default();
        }
    }
    let mut at = at;
    if rest[0].is_ascii_alphabetic() {
        let stop = at + rest.iter().take_while(|&&byte| is_word(byte)).count();
        let word = &bytes[at..stop];
        let matches = |list: &[&str]| {
            list.iter().any(|candidate| {
                if rules.case_insensitive {
                    candidate.as_bytes().eq_ignore_ascii_case(word)
                } else {
                    candidate.as_bytes() == word
                }
            })
        };
        if matches(rules.comment_words) {
            out.push(at, stop, TokenKind::Keyword);
            out.push(skip_ws(bytes, stop), end, TokenKind::Comment);
            return LexState::default();
        }
        if matches(rules.keywords) {
            out.push(at, stop, TokenKind::Keyword);
            at = stop;
            // `msgstr[0]`.
            if bytes.get(at) == Some(&b'[') {
                let close = bytes[at..].iter().position(|&byte| byte == b']');
                if let Some(close) = close
                    && bytes[at + 1..at + close].iter().all(u8::is_ascii_digit)
                {
                    out.push(at, at + 1, TokenKind::Punctuation);
                    out.push(at + 1, at + close, TokenKind::Number);
                    out.push(at + close, at + close + 1, TokenKind::Punctuation);
                    at += close + 1;
                }
            }
        }
    }
    text(rules, bytes, at, out);
    LexState::default()
}

/// The rest of a line: strings, numbers, arrows and markup.
fn text(rules: &PrefixRules, bytes: &[u8], from: usize, out: &mut Sink<'_>) {
    let end = bytes.len();
    let mut at = from;
    // A line made only of digits (the index of a subtitle).
    if rules.numbers == Numbers::Timecodes {
        let trimmed = trim_end(bytes, from, end);
        let start = skip_ws(bytes, from);
        if start < trimmed && bytes[start..trimmed].iter().all(u8::is_ascii_digit) {
            out.push(start, trimmed, TokenKind::Number);
            return;
        }
    }
    while at < end {
        let byte = bytes[at];
        match byte {
            b'"' if rules.quoted => {
                let mut stop = at + 1;
                while stop < end {
                    match bytes[stop] {
                        b'\\' => stop = (stop + 2).min(end),
                        b'"' => {
                            stop += 1;
                            break;
                        }
                        _ => stop += 1,
                    }
                }
                out.push(at, stop, TokenKind::String);
                at = stop;
            }
            b'-' if rules.arrow && bytes[at..].starts_with(b"-->") => {
                out.push(at, at + 3, TokenKind::Punctuation);
                at += 3;
            }
            b'<' if rules.tags => at = markup(bytes, at, b'>', out),
            b'{' if rules.tags && bytes.get(at + 1) == Some(&b'\\') => {
                at = markup(bytes, at, b'}', out);
            }
            b'0'..=b'9' if rules.numbers != Numbers::None => {
                let mut stop = at;
                while stop < end
                    && (bytes[stop].is_ascii_alphanumeric()
                        || matches!(bytes[stop], b':' | b'.' | b','))
                {
                    stop += 1;
                }
                let preceded = at > 0 && (is_word(bytes[at - 1]) || bytes[at - 1] == b'.');
                let all_digits = bytes[at..stop].iter().all(u8::is_ascii_digit);
                let timecode = bytes[at..stop].contains(&b':')
                    && bytes[at..stop]
                        .iter()
                        .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.' | b','));
                let wanted = rules.numbers == Numbers::All && (all_digits || timecode)
                    || rules.numbers == Numbers::Timecodes && timecode;
                if wanted && !preceded {
                    out.push(at, stop, TokenKind::Number);
                }
                at = stop;
            }
            _ if is_word_start(byte) => {
                while at < end && is_word(bytes[at]) {
                    at += 1;
                }
            }
            _ if is_ws(byte) => at += 1,
            _ => at = next_char(bytes, at),
        }
    }
}

/// Markup that starts at `at` and ends at `close` on the line (within 64
/// bytes); returns where lexing goes on.
fn markup(bytes: &[u8], at: usize, close: u8, out: &mut Sink<'_>) -> usize {
    let limit = bytes.len().min(at + 64);
    match bytes[at + 1..limit].iter().position(|&byte| byte == close) {
        Some(offset) if offset > 0 => {
            out.push(at, at + offset + 2, TokenKind::Tag);
            at + offset + 2
        }
        _ => at + 1,
    }
}

/// A gettext catalog.
pub static PO: PrefixRules = PrefixRules {
    keywords: &["msgctxt", "msgid_plural", "msgid", "msgstr"],
    case_insensitive: false,
    comment_words: &[],
    comments: &["#"],
    flags: &["#,"],
    quoted: true,
    numbers: Numbers::None,
    arrow: false,
    tags: false,
};

/// A CUE sheet.
pub static CUE: PrefixRules = PrefixRules {
    keywords: &[
        "CATALOG",
        "CDTEXTFILE",
        "FILE",
        "FLAGS",
        "INDEX",
        "ISRC",
        "PERFORMER",
        "POSTGAP",
        "PREGAP",
        "SONGWRITER",
        "TITLE",
        "TRACK",
    ],
    case_insensitive: true,
    comment_words: &["REM"],
    comments: &[],
    flags: &[],
    quoted: true,
    numbers: Numbers::All,
    arrow: false,
    tags: false,
};

/// SRT and `WebVTT` subtitles.
pub static SUBTITLES: PrefixRules = PrefixRules {
    keywords: &["WEBVTT"],
    case_insensitive: false,
    comment_words: &["NOTE"],
    comments: &[],
    flags: &[],
    quoted: false,
    numbers: Numbers::Timecodes,
    arrow: true,
    tags: true,
};
