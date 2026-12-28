//! Level words and their colours: errors are removed text, warnings changed
//! text, information added text, debugging and tracing tags.

use super::super::TokenKind;

/// The longest level word.
const LONGEST: usize = 13;

/// The kind of a level word in any case.
pub(crate) fn any_case(word: &[u8]) -> Option<TokenKind> {
    if word.len() < 3 || word.len() > LONGEST {
        return None;
    }
    // One comparison for all the words instead of one for each.
    let mut lower = [0; LONGEST];
    let lower = &mut lower[..word.len()];
    for (to, from) in lower.iter_mut().zip(word) {
        *to = from.to_ascii_lowercase();
    }
    Some(match &*lower {
        b"error" | b"err" | b"eror" | b"fatal" | b"fata" | b"ftl" | b"crit" | b"critical"
        | b"alert" | b"emerg" | b"emergency" | b"severe" | b"panic" | b"fail" => TokenKind::Removed,
        b"warn" | b"warning" | b"wrn" | b"wran" | b"deprecated" => TokenKind::Changed,
        b"info" | b"inf" | b"notice" | b"success" | b"information" | b"informational" => {
            TokenKind::Added
        }
        b"debug" | b"dbg" | b"dbug" | b"subdebug" | b"trace" | b"trce" | b"verbose" | b"vrb" => {
            TokenKind::Tag
        }
        _ => return None,
    })
}

/// The kind of a level word in a line of text. Upper-case words are levels;
/// any case counts when `loose` (followed by a colon or in brackets).
pub(crate) fn level_of(word: &[u8], loose: bool) -> Option<TokenKind> {
    if loose {
        return any_case(word);
    }
    if !word.first().is_some_and(u8::is_ascii_uppercase) || !word.iter().all(u8::is_ascii_uppercase)
    {
        return None;
    }
    if word == b"FAILED" {
        return Some(TokenKind::Removed);
    }
    any_case(word)
}

/// The severity letter of klog, Android, CUPS and apt lines.
pub(crate) fn letter(letter: u8) -> Option<TokenKind> {
    Some(match letter {
        b'E' | b'F' => TokenKind::Removed,
        b'W' => TokenKind::Changed,
        b'I' | b'N' => TokenKind::Added,
        b'D' | b'V' => TokenKind::Tag,
        _ => return None,
    })
}

/// The colour of a syslog priority (`<34>`): the severity is its remainder.
pub(crate) fn priority(value: u32) -> TokenKind {
    match value % 8 {
        0..=3 => TokenKind::Removed,
        4 => TokenKind::Changed,
        5 | 6 => TokenKind::Added,
        _ => TokenKind::Tag,
    }
}

/// How the values of a level key of a JSON line or of logfmt are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    /// A level word or a number of pino and bunyan.
    Level,
    /// `MongoDB`'s `"s"`: one letter.
    Severity,
}

/// Whether `key` (without quotes) names a level.
pub(crate) fn json_key(key: &[u8]) -> Option<Key> {
    const NAMES: [&[u8]; 10] = [
        b"level",
        b"severity",
        b"lvl",
        b"loglevel",
        b"log_level",
        b"log.level",
        b"levelname",
        b"level_name",
        b"@l",
        b"severity_text",
    ];
    if key == b"s" {
        return Some(Key::Severity);
    }
    NAMES
        .iter()
        .any(|name| key.eq_ignore_ascii_case(name))
        .then_some(Key::Level)
}

pub(crate) fn json_string(key: Key, value: &[u8]) -> Option<TokenKind> {
    match key {
        Key::Level => any_case(value),
        Key::Severity => match value {
            [first] => letter(*first),
            [b'D', b'1'..=b'5'] => Some(TokenKind::Tag),
            _ => None,
        },
    }
}

/// The levels of pino and bunyan: 10 trace to 60 fatal.
pub(crate) fn json_number(key: Key, value: &[u8]) -> Option<TokenKind> {
    if key != Key::Level {
        return None;
    }
    match value {
        b"10" | b"20" => Some(TokenKind::Tag),
        b"30" => Some(TokenKind::Added),
        b"40" => Some(TokenKind::Changed),
        b"50" | b"60" => Some(TokenKind::Removed),
        _ => None,
    }
}
