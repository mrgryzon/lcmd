//! Terminal colour codes (ANSI "select graphic rendition": `ESC [ … m`) that
//! a program wrote into its log. The text views of a log leave them out and
//! colour what they said to; every other control sequence stays what it was.

use std::borrow::Cow;

use super::syntax::{MAX_SPANS_PER_LINE, Span, TokenKind, without_range};

/// Longest code that is taken for one.
pub(super) const MAX_SGR: usize = 32;

/// What starts with the escape at the start of some bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sgr {
    /// A colour code of this many bytes.
    Code(usize),
    /// The bytes end before it can be told.
    Partial,
    /// Something else.
    No,
}

pub(super) fn sgr(bytes: &[u8]) -> Sgr {
    if bytes.first() != Some(&0x1b) {
        return Sgr::No;
    }
    match bytes.get(1) {
        None => return Sgr::Partial,
        Some(b'[') => {}
        Some(_) => return Sgr::No,
    }
    for (at, &byte) in bytes.iter().enumerate().take(MAX_SGR).skip(2) {
        match byte {
            b'0'..=b'9' | b';' | b':' => {}
            b'm' => return Sgr::Code(at + 1),
            _ => return Sgr::No,
        }
    }
    if bytes.len() < MAX_SGR {
        Sgr::Partial
    } else {
        Sgr::No
    }
}

/// `text` (one line) without its colour codes, and the colours they gave to
/// ranges of what is left. `cut`: the line goes on, so a code broken off at
/// its end is left out too.
#[must_use]
pub fn strip_sgr(text: &str, cut: bool) -> (Cow<'_, str>, Vec<Span>) {
    if !text.contains('\x1b') {
        return (Cow::Borrowed(text), Vec::new());
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut spans = Vec::new();
    let mut colour: Option<(TokenKind, usize)> = None;
    let (mut copied, mut at) = (0, 0);
    let mut end = bytes.len();
    let mut close = |colour: &mut Option<(TokenKind, usize)>, to: usize| {
        if let Some((kind, from)) = colour.take()
            && from < to
            && spans.len() < MAX_SPANS_PER_LINE
            && let (Ok(start), Ok(end)) = (u32::try_from(from), u32::try_from(to))
        {
            spans.push(Span { start, end, kind });
        }
    };
    while let Some(found) = memchr::memchr(0x1b, &bytes[at..]) {
        let escape = at + found;
        match sgr(&bytes[escape..]) {
            Sgr::Code(length) => {
                out.push_str(&text[copied..escape]);
                let mut next = colour.map(|(kind, _)| kind);
                apply(&text[escape + 2..escape + length - 1], &mut next);
                if next != colour.map(|(kind, _)| kind) {
                    close(&mut colour, out.len());
                    colour = next.map(|kind| (kind, out.len()));
                }
                copied = escape + length;
                at = copied;
            }
            Sgr::Partial if cut => {
                end = escape;
                break;
            }
            _ => at = escape + 1,
        }
    }
    out.push_str(&text[copied..end]);
    close(&mut colour, out.len());
    (Cow::Owned(out), spans)
}

/// Follows the parameters of a code. Only the foreground colours that the
/// viewer's palette has are kept.
fn apply(parameters: &str, colour: &mut Option<TokenKind>) {
    let mut numbers = parameters
        .split([';', ':'])
        .map(|number| number.parse::<u32>().unwrap_or(0));
    while let Some(number) = numbers.next() {
        match number {
            31 | 91 => *colour = Some(TokenKind::Removed),
            32 | 92 => *colour = Some(TokenKind::Added),
            33 | 93 => *colour = Some(TokenKind::Changed),
            34 | 36 | 94 | 96 => *colour = Some(TokenKind::Key),
            35 | 95 => *colour = Some(TokenKind::Keyword),
            0 | 30 | 37 | 39 | 90 | 97 => *colour = None,
            // 256 colours and true colours: their numbers are not codes.
            38 | 48 => {
                let skip = match numbers.next() {
                    Some(5) => 1,
                    Some(2) => 3,
                    _ => 0,
                };
                for _ in 0..skip {
                    numbers.next();
                }
                if number == 38 {
                    *colour = None;
                }
            }
            _ => {}
        }
    }
}

/// Puts the colours of the codes on top of the syntax colours of a line.
pub(super) fn overlay(spans: &mut Vec<Span>, colours: &[Span]) {
    if colours.is_empty() {
        return;
    }
    for colour in colours {
        *spans = without_range(spans, colour.start..colour.end);
    }
    spans.extend_from_slice(colours);
    spans.sort_unstable_by_key(|span| span.start);
    spans.truncate(MAX_SPANS_PER_LINE);
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn colour_codes_go_and_their_colours_stay() {
        let (text, spans) = strip_sgr(
            "[\x1b[0;32m  OK  \x1b[0m] Started \x1b[0;1;39mx\x1b[m.",
            false,
        );
        assert_eq!(text, "[  OK  ] Started x.");
        assert_eq!(
            spans,
            [Span {
                start: 1,
                end: 7,
                kind: TokenKind::Added
            }]
        );
        let (text, spans) = strip_sgr("\x1b[1;38;5;31mgrey\x1b[91mred", false);
        assert_eq!(text, "greyred");
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].start, spans[0].end), (4, 7));
    }

    #[test]
    fn other_sequences_stay_as_they_are() {
        for text in [
            "\x1b[2J",
            "\x1b]0;title\x07",
            "\x1b[?25l",
            "\x1b",
            "a\x1b[31",
            "\x1b(B",
            "\x1b[1111111111111111111111111111111111111111m",
        ] {
            assert_eq!(strip_sgr(text, false).0, text, "{text:?}");
        }
        // Cut off with the line.
        assert_eq!(strip_sgr("a\x1b[31", true).0, "a");
        assert_eq!(strip_sgr("a\x1b", true).0, "a");
    }

    proptest! {
        #[test]
        fn any_line_keeps_its_spans_inside_it(text in "(\x1b|\\[|[0-9;]|m|é|x){0,80}", cut in any::<bool>()) {
            let (out, spans) = strip_sgr(&text, cut);
            let mut last = 0;
            for span in spans {
                prop_assert!(span.start >= last && span.start < span.end);
                prop_assert!(out.is_char_boundary(span.start as usize));
                prop_assert!(out.is_char_boundary(span.end as usize));
                last = span.end;
            }
        }
    }
}
