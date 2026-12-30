//! The texts of a message out of their character set into UTF-8.

use std::ops::Range;

use crate::charset::{Charset, CharsetDecoder};

/// How much of a web page is looked at for the character set it names itself.
const HTML_HEAD: usize = 16 * 1024;
const BYTE_ORDER_MARK: char = '\u{feff}';

/// Turns a text given in pieces into UTF-8. How it is cut makes no difference.
///
/// A web page names its character set itself, which is no longer true: the name is
/// replaced. A page that names none gets a byte order mark, or browsers would guess
/// a wrong one for the file.
pub(super) struct TextWriter {
    /// As the header says; `None` when it says nothing of use.
    charset: Option<Charset>,
    /// The start of a web page, until there is enough of it to look at.
    head: Option<Vec<u8>>,
    decoder: CharsetDecoder,
    /// Nothing was written yet.
    first: bool,
    text: String,
}

impl TextWriter {
    pub(super) fn new(label: Option<&str>, html: bool) -> Self {
        let charset = label.and_then(Charset::named);
        Self {
            charset,
            head: html.then(Vec::new),
            decoder: CharsetDecoder::new(charset.unwrap_or(Charset::Guess)),
            first: true,
            text: String::new(),
        }
    }

    pub(super) fn feed(&mut self, mut bytes: &[u8], out: &mut Vec<u8>) {
        if let Some(head) = &mut self.head {
            let (more, rest) = bytes.split_at(bytes.len().min(HTML_HEAD - head.len()));
            head.extend_from_slice(more);
            if head.len() < HTML_HEAD {
                return;
            }
            self.write_head(out);
            bytes = rest;
        }
        self.decoder.feed(bytes, &mut self.text);
        self.write(out);
    }

    pub(super) fn finish(&mut self, out: &mut Vec<u8>) {
        if self.head.as_ref().is_some_and(|head| !head.is_empty()) {
            self.write_head(out);
        }
        self.decoder.finish(&mut self.text);
        self.write(out);
    }

    fn write(&mut self, out: &mut Vec<u8>) {
        if self.text.is_empty() {
            return;
        }
        let text = match self.text.strip_prefix(BYTE_ORDER_MARK) {
            Some(text) if self.first => text,
            _ => &self.text,
        };
        self.first = false;
        out.extend_from_slice(text.as_bytes());
        self.text.clear();
    }

    fn write_head(&mut self, out: &mut Vec<u8>) {
        let head = self.head.take().unwrap_or_default();
        if self.charset.is_none() {
            let named = charset_names(&head)
                .into_iter()
                .find_map(|name| Charset::named(&String::from_utf8_lossy(&head[name])))
                // A page whose names of character sets can be read is not UTF-16.
                .filter(|&named| {
                    named != Charset::Known(encoding_rs::UTF_16LE)
                        && named != Charset::Known(encoding_rs::UTF_16BE)
                });
            if let Some(named) = named {
                self.decoder = CharsetDecoder::new(named);
            }
        }
        self.decoder.feed(&head, &mut self.text);
        let names = charset_names(self.text.as_bytes());
        if names.is_empty() {
            out.extend_from_slice(BYTE_ORDER_MARK.encode_utf8(&mut [0; 3]).as_bytes());
        }
        // From the last, so that the places of the others stay right.
        for name in names.into_iter().rev() {
            self.text.replace_range(name, "utf-8");
        }
        self.write(out);
    }
}

/// Where in the start of a web page character sets are named: in the declaration of
/// XHTML and in `<meta>` tags outside of comments.
fn charset_names(page: &[u8]) -> Vec<Range<usize>> {
    let lower = page.to_ascii_lowercase();
    let mut names = Vec::new();
    let mut at = 0;
    while let Some(found) = memchr::memchr(b'<', &lower[at..]) {
        let start = at + found;
        let rest = &lower[start..];
        let (word, end) = if rest.starts_with(b"<!--") {
            (None, memchr::memmem::find(rest, b"-->"))
        } else if rest.starts_with(b"<?xml") {
            (Some(&b"encoding"[..]), memchr::memchr(b'>', rest))
        } else if rest.starts_with(b"<meta") {
            (Some(&b"charset"[..]), memchr::memchr(b'>', rest))
        } else {
            at = start + 1;
            continue;
        };
        // Cut off where the start of the page ends.
        let Some(end) = end else {
            break;
        };
        if let Some(name) = word.and_then(|word| named_after(&rest[..end], word)) {
            names.push(start + name.start..start + name.end);
        }
        at = start + end;
    }
    names
}

/// Where in `tag` the value of `word` is: `charset="x"`, `charset=x`.
fn named_after(tag: &[u8], word: &[u8]) -> Option<Range<usize>> {
    let is_name = |byte: &u8| byte.is_ascii_alphanumeric() || b"-_.:+".contains(byte);
    memchr::memmem::find_iter(tag, word).find_map(|found| {
        let skip = |at: usize, what: &dyn Fn(&u8) -> bool| {
            at + tag[at..].iter().take_while(|&byte| what(byte)).count()
        };
        let equals = skip(found + word.len(), &u8::is_ascii_whitespace);
        if tag.get(equals) != Some(&b'=') {
            return None;
        }
        let start = skip(equals + 1, &|byte| {
            byte.is_ascii_whitespace() || *byte == b'"' || *byte == b'\''
        });
        let end = skip(start, &is_name);
        (end > start).then_some(start..end)
    })
}
