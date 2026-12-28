//! Diffs: unified (`git diff`, `diff -u`, patches), context and normal diffs.
//!
//! Inside a hunk the line counts of its `@@ -a,b +c,d @@` header are kept in
//! the state, so that a removed line that starts with `--` is not taken for a
//! file header and the `---` and `+++` lines of the next file are.

use super::scan::trim_end;
use super::{Carry, LexState, Sink, TokenKind};

pub(crate) fn lex(line: &str, state: LexState, out: &mut Sink<'_>) -> LexState {
    let bytes = line.as_bytes();
    let end = bytes.len();
    let mut state = state;
    if state.carry == Carry::Hunk && (state.indent > 0 || state.aux > 0) {
        match bytes.first() {
            Some(b'+') => {
                out.push(0, end, TokenKind::Added);
                state.aux = state.aux.saturating_sub(1);
            }
            Some(b'-') => {
                out.push(0, end, TokenKind::Removed);
                state.indent = state.indent.saturating_sub(1);
            }
            Some(b' ') | None => {
                state.indent = state.indent.saturating_sub(1);
                state.aux = state.aux.saturating_sub(1);
            }
            Some(b'\\') => out.push(0, end, TokenKind::Comment),
            // Not part of the hunk after all (a cut patch): a header line.
            Some(_) => return header(bytes, out),
        }
        if state.indent == 0 && state.aux == 0 {
            return LexState::default();
        }
        return state;
    }
    header(bytes, out)
}

/// A line outside a hunk (or the start of one).
fn header(bytes: &[u8], out: &mut Sink<'_>) -> LexState {
    let end = bytes.len();
    if bytes.starts_with(b"@@") {
        let close = bytes[2..]
            .windows(2)
            .position(|pair| pair == b"@@")
            .map_or(end, |found| found + 4);
        out.push(0, close, TokenKind::Changed);
        let (old, new) = hunk_counts(bytes).unwrap_or((0, 0));
        if old == 0 && new == 0 {
            return LexState::default();
        }
        return LexState {
            carry: Carry::Hunk,
            indent: old,
            aux: new,
            ..LexState::default()
        };
    }
    let starts = |prefix: &[u8]| bytes.starts_with(prefix);
    if starts(b"+++ ") || starts(b"--- ") || starts(b"*** ") {
        out.push(0, trim_end(bytes, 0, end), TokenKind::Tag);
    } else if starts(b"diff ") || starts(b"Index: ") || starts(b"==== ") {
        out.push(0, trim_end(bytes, 0, end), TokenKind::Keyword);
    } else if starts(b"index ")
        || starts(b"new file")
        || starts(b"deleted file")
        || starts(b"old mode")
        || starts(b"new mode")
        || starts(b"similarity")
        || starts(b"dissimilarity")
        || starts(b"rename ")
        || starts(b"copy ")
        || starts(b"Binary files")
        || starts(b"GIT binary patch")
        || starts(b"\\")
        || starts(b"====")
    {
        out.push(0, end, TokenKind::Comment);
    } else if starts(b"+") || starts(b">") {
        out.push(0, end, TokenKind::Added);
    } else if starts(b"-") || starts(b"<") {
        out.push(0, end, TokenKind::Removed);
    } else if starts(b"!") || is_normal_command(bytes) {
        out.push(0, end, TokenKind::Changed);
    }
    LexState::default()
}

/// The two line counts of a unified hunk header `@@ -a,b +c,d @@`
/// (a missing count is 1). `None` for combined diffs and anything odd.
fn hunk_counts(bytes: &[u8]) -> Option<(u16, u16)> {
    let rest = bytes.strip_prefix(b"@@ -")?;
    let (old, rest) = count(rest)?;
    let rest = rest.strip_prefix(b" +")?;
    let (new, rest) = count(rest)?;
    rest.starts_with(b" @@").then_some((old, new))
}

/// `start[,count]` and the bytes after it; the count (or 1) saturates at `u16::MAX`.
fn count(bytes: &[u8]) -> Option<(u16, &[u8])> {
    let digits = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits == 0 {
        return None;
    }
    let rest = &bytes[digits..];
    let Some(rest) = rest.strip_prefix(b",") else {
        return Some((1, rest));
    };
    let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let value = rest[..digits].iter().fold(0_u32, |value, byte| {
        value
            .saturating_mul(10)
            .saturating_add(u32::from(byte - b'0'))
    });
    Some((u16::try_from(value).unwrap_or(u16::MAX), &rest[digits..]))
}

/// A normal-diff command such as `3,4c5` or `12a13,14` or `7d6`.
fn is_normal_command(bytes: &[u8]) -> bool {
    let Some(command) = bytes
        .iter()
        .position(|byte| matches!(byte, b'a' | b'c' | b'd'))
    else {
        return false;
    };
    command > 0
        && bytes[..command]
            .iter()
            .all(|byte| byte.is_ascii_digit() || *byte == b',')
        && bytes.len() > command + 1
        && bytes[command + 1..]
            .iter()
            .all(|byte| byte.is_ascii_digit() || *byte == b',')
}
