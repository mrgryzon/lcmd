//! Markup: XML in all its forms (SVG, GTK `.ui`, `pom.xml`, project files,
//! plist, XAML, RSS) and HTML. Tags, attributes and their values, comments,
//! CDATA, processing instructions, declarations and entities.
//!
//! What spans lines is kept in the state: a comment or CDATA section
//! ([`Carry::Block`], `quote` 1 or 2), a tag whose attributes go over lines
//! ([`Carry::Tag`], `quote` the open attribute quote, `depth` the kind of tag)
//! and the text of an HTML `<script>` or `<style>` ([`Carry::Raw`]).
//!
//! That text is lexed as JavaScript, JSON or CSS, chosen by the element and
//! its `type` attribute (other types stay plain): [`LexState::raw`] says
//! which, [`LexState::embed`] is that lexer's carry and the other fields are
//! its state. As in a browser, the first `</script` (or `</style`) followed by
//! white space, `/`, `>` or the end of the line ends the text, wherever it is,
//! also inside a string or a comment of the script. The browsers' exception
//! for `<!--<script>` inside a script is not followed.

use super::scan::{find, is_word, is_ws, next_char, scan_string_body, skip_ws};
use super::{Carry, LexState, Sink, TokenKind, clike, json};

/// `quote` of a [`Carry::Block`] that is an XML comment.
const COMMENT: u8 = 1;
/// `quote` of a [`Carry::Block`] that is a CDATA section.
const CDATA: u8 = 2;

/// An element's start or end tag.
const ELEMENT: u8 = 0;
/// The start tag of a `<script>` element.
const SCRIPT: u8 = 1;
/// The start tag of a `<style>` element.
const STYLE: u8 = 2;
/// A processing instruction, such as `<?xml ... ?>`.
const INSTRUCTION: u8 = 3;
/// A declaration, such as `<!DOCTYPE ...>`.
const DECLARATION: u8 = 4;

// What the text of a raw element is ([`LexState::raw`]); 0 in a start tag
// without a `type` attribute so far.
const JAVASCRIPT: u8 = 1;
const JSON: u8 = 2;
const PLAIN_SCRIPT: u8 = 3;
const CSS: u8 = 4;
const PLAIN_STYLE: u8 = 5;
/// The bits of [`LexState::raw`] that hold the values above.
const CONTENT: u8 = 0x0f;
/// In a start tag: the last attribute name was `type`.
const TYPE_NAME: u8 = 0x10;
/// In a start tag: `type=` waits for its value.
const TYPE_EQUALS: u8 = 0x20;

/// Most bytes an entity (`&amp;`) may have.
const ENTITY_LEN: usize = 32;

pub(crate) fn lex(html: bool, line: &str, mut state: LexState, out: &mut Sink<'_>) -> LexState {
    let bytes = line.as_bytes();
    let end = bytes.len();
    let mut at = 0;
    match state.carry {
        Carry::Block => {
            let (close, kind): (&[u8], _) = if state.quote == CDATA {
                (b"]]>", TokenKind::String)
            } else {
                (b"-->", TokenKind::Comment)
            };
            let Some(index) = find(bytes, 0, close) else {
                out.push(0, end, kind);
                return state;
            };
            out.push(0, index, kind);
            let stop = index + close.len();
            let delimiter = if state.quote == CDATA {
                TokenKind::Keyword
            } else {
                TokenKind::Comment
            };
            out.push(index, stop, delimiter);
            at = stop;
            state = LexState::default();
        }
        Carry::Raw => match raw_text(line, 0, state, out) {
            Ok(index) => {
                at = index;
                state = LexState::default();
            }
            Err(next) => return next,
        },
        Carry::Tag => match tag_body(bytes, 0, state.depth, state.quote, &mut state.raw, out) {
            Tag::Open { quote } => {
                state.quote = quote;
                return state;
            }
            Tag::Closed { at: stop, raw } => {
                at = stop;
                state = LexState::default();
                if raw != 0 {
                    match raw_text(line, at, raw_state(raw), out) {
                        Ok(index) => at = index,
                        Err(next) => return next,
                    }
                }
            }
            Tag::Abandoned { at: stop } => {
                at = stop;
                state = LexState::default();
            }
        },
        _ => {}
    }
    while at < end {
        match bytes[at] {
            b'<' => {
                let rest = &bytes[at..];
                if rest.starts_with(b"<!--") {
                    let Some(index) = find(bytes, at + 4, b"-->") else {
                        out.push(at, end, TokenKind::Comment);
                        return block_state(COMMENT);
                    };
                    out.push(at, index + 3, TokenKind::Comment);
                    at = index + 3;
                    continue;
                }
                if rest.starts_with(b"<![CDATA[") {
                    out.push(at, at + 9, TokenKind::Keyword);
                    let Some(index) = find(bytes, at + 9, b"]]>") else {
                        out.push(at + 9, end, TokenKind::String);
                        return block_state(CDATA);
                    };
                    out.push(at + 9, index, TokenKind::String);
                    out.push(index, index + 3, TokenKind::Keyword);
                    at = index + 3;
                    continue;
                }
                let (kind, name_from, opening) = if rest.starts_with(b"<?") {
                    (INSTRUCTION, at + 2, TokenKind::Keyword)
                } else if rest.starts_with(b"<!") {
                    (DECLARATION, at + 2, TokenKind::Keyword)
                } else if rest.starts_with(b"</") {
                    (ELEMENT, at + 2, TokenKind::Punctuation)
                } else if bytes.get(at + 1).is_some_and(|&b| name_start(b)) {
                    (ELEMENT, at + 1, TokenKind::Punctuation)
                } else {
                    at += 1;
                    continue;
                };
                let name_end = name_end(bytes, name_from);
                let mut kind = kind;
                match kind {
                    INSTRUCTION | DECLARATION => {
                        out.push(at, name_end, TokenKind::Keyword);
                    }
                    _ => {
                        out.push(at, name_from, opening);
                        out.push(name_from, name_end, TokenKind::Tag);
                        if html && !rest.starts_with(b"</") {
                            let name = &bytes[name_from..name_end];
                            if name.eq_ignore_ascii_case(b"script") {
                                kind = SCRIPT;
                            } else if name.eq_ignore_ascii_case(b"style") {
                                kind = STYLE;
                            }
                        }
                    }
                }
                let mut attributes = 0;
                match tag_body(bytes, name_end, kind, 0, &mut attributes, out) {
                    Tag::Open { quote } => {
                        return LexState {
                            carry: Carry::Tag,
                            quote,
                            depth: kind,
                            raw: attributes,
                            ..LexState::default()
                        };
                    }
                    Tag::Closed { at: stop, raw } => {
                        at = stop;
                        if raw != 0 {
                            match raw_text(line, at, raw_state(raw), out) {
                                Ok(index) => at = index,
                                Err(next) => return next,
                            }
                        }
                    }
                    Tag::Abandoned { at: stop } => at = stop,
                }
            }
            b'&' => {
                if let Some(stop) = entity_end(bytes, at) {
                    out.push(at, stop, TokenKind::Keyword);
                    at = stop;
                } else {
                    at += 1;
                }
            }
            _ => {
                while at < end && bytes[at] != b'<' && bytes[at] != b'&' {
                    at += 1;
                }
            }
        }
    }
    state
}

fn block_state(quote: u8) -> LexState {
    LexState {
        carry: Carry::Block,
        quote,
        depth: 1,
        ..LexState::default()
    }
}

fn raw_state(content: u8) -> LexState {
    LexState {
        carry: Carry::Raw,
        raw: content,
        ..LexState::default()
    }
}

/// Lexes the text of a raw element from `from` in `state` (a [`Carry::Raw`]
/// one): `Ok` with the index of the end tag when it is on this line, `Err`
/// with the state for the next line when it is not.
fn raw_text(
    line: &str,
    from: usize,
    state: LexState,
    out: &mut Sink<'_>,
) -> Result<usize, LexState> {
    let end_tag = raw_end(line.as_bytes(), from, state.raw);
    let text = &line[from..end_tag.unwrap_or(line.len())];
    let inner = LexState {
        carry: state.embed,
        raw: 0,
        embed: Carry::None,
        ..state
    };
    let mut part = out.part(from);
    let next = match state.raw {
        JAVASCRIPT => clike::lex(&clike::EMBEDDED_JAVASCRIPT, text, inner, &mut part),
        JSON => json::lex(false, text, inner, &mut part),
        CSS => clike::lex(&clike::CSS, text, inner, &mut part),
        _ => inner,
    };
    end_tag.ok_or(LexState {
        carry: Carry::Raw,
        raw: state.raw,
        embed: next.carry,
        ..next
    })
}

/// How the part of a tag on one line ends.
enum Tag {
    /// The line ends inside the tag (inside an attribute value with `quote`).
    Open { quote: u8 },
    /// The tag ended before `at`; `raw` is what the raw text that follows is
    /// (0 when the element has none).
    Closed { at: usize, raw: u8 },
    /// A new tag starts at `at`: the unfinished tag is given up.
    Abandoned { at: usize },
}

/// What the text of a `<script>` or `<style>` with this `type` is.
fn content_of(kind: u8, mime: &[u8]) -> u8 {
    let essence = mime.split(|&b| b == b';').next().unwrap_or_default();
    let essence = essence.trim_ascii();
    let one_of = |names: &[&str]| {
        names
            .iter()
            .any(|name| essence.eq_ignore_ascii_case(name.as_bytes()))
    };
    if kind == STYLE {
        return if one_of(&["", "text/css"]) {
            CSS
        } else {
            PLAIN_STYLE
        };
    }
    let json_suffix = essence
        .len()
        .checked_sub(5)
        .is_some_and(|at| essence[at..].eq_ignore_ascii_case(b"+json"));
    if one_of(&[
        "",
        "module",
        "text/javascript",
        "application/javascript",
        "application/x-javascript",
        "text/ecmascript",
        "application/ecmascript",
        "text/jscript",
        "text/babel",
        "text/jsx",
    ]) {
        JAVASCRIPT
    } else if json_suffix || one_of(&["application/json", "importmap", "speculationrules"]) {
        JSON
    } else {
        PLAIN_SCRIPT
    }
}

/// An attribute value of a start tag: the first `type` one decides the
/// content.
fn attribute_value(kind: u8, value: &[u8], attributes: &mut u8) {
    if *attributes & TYPE_EQUALS != 0 && *attributes & CONTENT == 0 {
        *attributes = content_of(kind, value);
    }
    *attributes &= CONTENT;
}

/// Lexes the attributes of a tag from `at` on, up to its end. `attributes` is
/// [`LexState::raw`] of a `<script>` or `<style>` start tag.
fn tag_body(
    bytes: &[u8],
    mut at: usize,
    kind: u8,
    mut quote: u8,
    attributes: &mut u8,
    out: &mut Sink<'_>,
) -> Tag {
    let end = bytes.len();
    let raw_element = matches!(kind, SCRIPT | STYLE);
    let mut after_equals = *attributes & TYPE_EQUALS != 0;
    loop {
        if quote != 0 {
            let (stop, closed) = scan_string_body(bytes, at, quote, false);
            out.push(at, stop, TokenKind::String);
            if !closed {
                return Tag::Open { quote };
            }
            quote = 0;
            at = stop;
            after_equals = false;
            continue;
        }
        at = skip_ws(bytes, at);
        if at >= end {
            return Tag::Open { quote: 0 };
        }
        let byte = bytes[at];
        match byte {
            b'>' => {
                let kind_of = if kind == DECLARATION || kind == INSTRUCTION {
                    TokenKind::Keyword
                } else {
                    TokenKind::Punctuation
                };
                out.push(at, at + 1, kind_of);
                let raw = if !raw_element || self_closing(bytes, at) {
                    0
                } else if *attributes & CONTENT != 0 {
                    *attributes & CONTENT
                } else if kind == SCRIPT {
                    JAVASCRIPT
                } else {
                    CSS
                };
                return Tag::Closed { at: at + 1, raw };
            }
            b'/' if bytes.get(at + 1) == Some(&b'>') => {
                out.push(at, at + 2, TokenKind::Punctuation);
                return Tag::Closed { at: at + 2, raw: 0 };
            }
            b'?' if kind == INSTRUCTION && bytes.get(at + 1) == Some(&b'>') => {
                out.push(at, at + 2, TokenKind::Keyword);
                return Tag::Closed { at: at + 2, raw: 0 };
            }
            b'<' if kind != INSTRUCTION => return Tag::Abandoned { at },
            b'"' | b'\'' => {
                quote = byte;
                let (stop, closed) = scan_string_body(bytes, at + 1, quote, false);
                out.push(at, stop, TokenKind::String);
                if !closed {
                    // A `type` over lines is none that is known.
                    attribute_value(kind, b"?", attributes);
                    return Tag::Open { quote };
                }
                attribute_value(kind, &bytes[at + 1..stop - 1], attributes);
                quote = 0;
                at = stop;
                after_equals = false;
            }
            b'=' => {
                if *attributes & TYPE_NAME != 0 {
                    *attributes |= TYPE_EQUALS;
                }
                out.push(at, at + 1, TokenKind::Punctuation);
                after_equals = true;
                at += 1;
            }
            _ if name_start(byte) || (after_equals && byte != b'/') => {
                let stop = name_end(bytes, at).max(next_char(bytes, at));
                let token = if after_equals {
                    TokenKind::String
                } else if kind == DECLARATION {
                    TokenKind::Tag
                } else {
                    TokenKind::Key
                };
                // An unquoted value runs to white space or the end of the tag.
                let stop = if after_equals {
                    let mut stop = stop;
                    while stop < end && !is_ws(bytes[stop]) && !matches!(bytes[stop], b'>' | b'<') {
                        stop += 1;
                    }
                    stop
                } else {
                    stop
                };
                out.push(at, stop, token);
                if after_equals {
                    attribute_value(kind, &bytes[at..stop], attributes);
                } else if raw_element {
                    *attributes &= CONTENT;
                    if bytes[at..stop].eq_ignore_ascii_case(b"type") {
                        *attributes |= TYPE_NAME;
                    }
                }
                at = stop;
                after_equals = false;
            }
            _ => at = next_char(bytes, at),
        }
    }
}

/// Whether the tag whose `>` is at `at` is written `<.../>`.
fn self_closing(bytes: &[u8], at: usize) -> bool {
    at > 0 && bytes[at - 1] == b'/'
}

/// Where the text of a raw element ends: the start of its end tag, searching
/// from `from`.
fn raw_end(bytes: &[u8], from: usize, content: u8) -> Option<usize> {
    let name: &[u8] = if matches!(content, CSS | PLAIN_STYLE) {
        b"style"
    } else {
        b"script"
    };
    let mut at = from;
    while let Some(index) = find(bytes, at, b"</") {
        let tail = &bytes[index + 2..];
        if tail.len() >= name.len()
            && tail[..name.len()].eq_ignore_ascii_case(name)
            && tail
                .get(name.len())
                .is_none_or(|&b| is_ws(b) || matches!(b, b'/' | b'>'))
        {
            return Some(index);
        }
        at = index + 2;
    }
    None
}

fn name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

/// The end of a tag or attribute name: letters, digits, `_`, `-`, `.`, `:`.
fn name_end(bytes: &[u8], from: usize) -> usize {
    let mut at = from;
    while at < bytes.len() && (is_word(bytes[at]) || matches!(bytes[at], b'-' | b'.' | b':')) {
        at += 1;
    }
    at
}

/// The end of the entity at `at` (`&amp;`, `&#38;`, `&#x26;`), if it is one.
fn entity_end(bytes: &[u8], at: usize) -> Option<usize> {
    let limit = bytes.len().min(at + ENTITY_LEN);
    let body = bytes.get(at + 1..limit)?;
    let semicolon = body.iter().position(|&b| b == b';')?;
    let name = &body[..semicolon];
    let valid = match name {
        [] => false,
        [b'#', digits @ ..] => {
            !digits.is_empty()
                && (digits.iter().all(u8::is_ascii_digit)
                    || (matches!(digits[0], b'x' | b'X')
                        && digits.len() > 1
                        && digits[1..].iter().all(u8::is_ascii_hexdigit)))
        }
        _ => name_start(name[0]) && name.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_'),
    };
    valid.then_some(at + 1 + semicolon + 1)
}
