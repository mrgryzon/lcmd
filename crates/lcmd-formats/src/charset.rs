//! Character sets as messages name them, decoded in pieces of any size.
//!
//! What is claimed is often wrong: text without a character set, or called
//! ASCII, is mostly UTF-8 or Windows-1252, and text called UTF-8 may hold bytes
//! that are not. [`Charset::Guess`] reads all of these: what is UTF-8 as UTF-8,
//! every other byte as Windows-1252, so nothing is lost.

use encoding_rs::{CoderResult, Encoding, REPLACEMENT, UTF_8, WINDOWS_1252};

use crate::code_page::CodePage;

/// How the bytes of a text become characters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Charset {
    /// UTF-8, and the bytes that are not as Windows-1252.
    Guess,
    /// A DOS code page.
    Dos(CodePage),
    Known(&'static Encoding),
}

impl Charset {
    /// The character set called `label` in a header or a web page; `None` when
    /// it is not known.
    pub(crate) fn named(label: &str) -> Option<Self> {
        // RFC 2231 allows a language after `*` in an encoded word.
        let label = label.split('*').next().unwrap_or(label);
        let label = label
            .trim_matches(|ch: char| ch.is_whitespace() || ch == '"' || ch == '\'')
            .to_ascii_lowercase();
        let known = match label.as_str() {
            // The encoding standard takes ASCII for Windows-1252.
            "us-ascii" | "ascii" | "ansi_x3.4-1968" | "utf-8" | "utf8" => {
                return Some(Self::Guess);
            }
            "latin-1" => "latin1",
            "cp932" => "shift_jis",
            "cp936" => "gbk",
            "cp949" => "euc-kr",
            "cp950" => "big5",
            other => other,
        };
        // Some old sets are only names for "nothing can be read" there.
        let encoding = Encoding::for_label(known.as_bytes()).filter(|&found| found != REPLACEMENT);
        if let Some(encoding) = encoding {
            return Some(if encoding == UTF_8 {
                Self::Guess
            } else {
                Self::Known(encoding)
            });
        }
        let digits = known
            .strip_prefix("cp")
            .or_else(|| known.strip_prefix("ibm"))
            .or_else(|| known.strip_prefix("dos"))?
            .trim_start_matches(['-', '_']);
        let number: u16 = digits.parse().ok()?;
        CodePage::ALL
            .into_iter()
            .find(|page| page.number() == number)
            .map(Self::Dos)
    }

    /// The character set with this number in Windows; `None` when it is not known, or
    /// says no more than that the text is ASCII.
    pub(crate) fn of_code_page(number: u32) -> Option<Self> {
        let name = match number {
            874 => "windows-874",
            932 => "shift_jis",
            936 => "gbk",
            949 | 51_949 => "euc-kr",
            950 => "big5",
            1200 => "utf-16le",
            1201 => "utf-16be",
            10_000 => "macintosh",
            10_007 => "x-mac-cyrillic",
            20_866 => "koi8-r",
            21_866 => "koi8-u",
            20_932 | 51_932 => "euc-jp",
            50_220..=50_222 => "iso-2022-jp",
            52_936 | 54_936 => "gb18030",
            65_001 => "utf-8",
            1250..=1258 => return Self::named(&format!("windows-{number}")),
            28_591..=28_606 => return Self::named(&format!("iso-8859-{}", number - 28_590)),
            _ => return Self::named(&format!("cp{number}")),
        };
        Self::named(name)
    }

    /// `bytes` as text; what cannot be read becomes U+FFFD.
    pub(crate) fn decode(self, bytes: &[u8]) -> String {
        let mut text = String::new();
        let mut decoder = CharsetDecoder::new(self);
        decoder.feed(bytes, &mut text);
        decoder.finish(&mut text);
        text
    }
}

/// Decodes one text given in pieces: how it is cut makes no difference.
pub(crate) struct CharsetDecoder {
    state: State,
}

enum State {
    Guess {
        /// The start of a character that the next piece may go on with (up to
        /// three bytes).
        open: Vec<u8>,
    },
    Dos(CodePage),
    Known(encoding_rs::Decoder),
}

impl CharsetDecoder {
    pub(crate) fn new(charset: Charset) -> Self {
        Self {
            state: match charset {
                Charset::Guess => State::Guess { open: Vec::new() },
                Charset::Dos(page) => State::Dos(page),
                Charset::Known(encoding) => State::Known(encoding.new_decoder()),
            },
        }
    }

    pub(crate) fn feed(&mut self, bytes: &[u8], out: &mut String) {
        match &mut self.state {
            State::Guess { open } => {
                if open.is_empty() {
                    let rest = guess(bytes, out);
                    open.extend_from_slice(rest);
                } else {
                    let mut joined = std::mem::take(open);
                    joined.extend_from_slice(bytes);
                    let rest = guess(&joined, out);
                    open.extend_from_slice(rest);
                }
            }
            State::Dos(page) => out.push_str(&page.decode_lossy(bytes)),
            State::Known(decoder) => known(decoder, bytes, out, false),
        }
    }

    pub(crate) fn finish(&mut self, out: &mut String) {
        match &mut self.state {
            State::Guess { open } => single_bytes(&std::mem::take(open), out),
            State::Dos(_) => {}
            State::Known(decoder) => known(decoder, &[], out, true),
        }
    }
}

fn single_bytes(bytes: &[u8], out: &mut String) {
    out.push_str(&WINDOWS_1252.decode_without_bom_handling(bytes).0);
}

/// Decodes `bytes` up to a character that is cut at the end, and returns that.
fn guess<'a>(mut bytes: &'a [u8], out: &mut String) -> &'a [u8] {
    loop {
        match std::str::from_utf8(bytes) {
            Ok(text) => {
                out.push_str(text);
                return &[];
            }
            Err(error) => {
                let (valid, rest) = bytes.split_at(error.valid_up_to());
                // Valid, so nothing is replaced.
                out.push_str(&String::from_utf8_lossy(valid));
                let Some(wrong) = error.error_len() else {
                    return rest;
                };
                let (wrong, rest) = rest.split_at(wrong);
                single_bytes(wrong, out);
                bytes = rest;
            }
        }
    }
}

fn known(decoder: &mut encoding_rs::Decoder, mut bytes: &[u8], out: &mut String, last: bool) {
    loop {
        let room = decoder
            .max_utf8_buffer_length(bytes.len())
            .unwrap_or(bytes.len())
            .max(16);
        out.reserve(room);
        let (result, read, _) = decoder.decode_to_string(bytes, out, last);
        bytes = &bytes[read..];
        if result == CoderResult::InputEmpty {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn decoded(label: &str, bytes: &[u8]) -> String {
        Charset::named(label).expect(label).decode(bytes)
    }

    #[test]
    fn names_of_character_sets() {
        for (label, bytes, text) in [
            ("ISO-8859-1", &b"gr\xfc\xdfe"[..], "grüße"),
            ("iso-8859-2", b"\xb1\xea", "ąę"),
            ("\"windows-1250\"", b"\xb9\xea", "ąę"),
            ("koi8-r", b"\xf0\xd2\xc9", "При"),
            ("cp850", b"gr\x81\xe1e", "grüße"),
            ("IBM-852", b"\xa5", "ą"),
            ("latin-1", b"\xe4", "ä"),
            ("iso-8859-1*de", b"\xe4", "ä"),
            ("shift_jis", b"\x93\xfa\x96\x7b", "日本"),
            ("cp932", b"\x93\xfa\x96\x7b", "日本"),
            ("iso-2022-jp", b"\x1b$BF|K\\\x1b(B", "日本"),
            ("gb2312", b"\xd6\xd0", "中"),
            ("big5", b"\xa4\xa4", "中"),
            ("euc-kr", b"\xc7\xd1", "한"),
            ("utf-16le", b"a\0\xe4\0", "aä"),
            ("utf-8", "żółć €".as_bytes(), "żółć €"),
        ] {
            assert_eq!(decoded(label, bytes), text, "{label}");
        }
        for unknown in ["", "x-unknown", "iso-2022-kr", "cp1", "cp99999999", "ibm"] {
            assert_eq!(Charset::named(unknown), None, "{unknown:?}");
        }
    }

    #[test]
    fn wrong_claims_lose_nothing() {
        assert_eq!(decoded("us-ascii", "ü".as_bytes()), "ü");
        assert_eq!(decoded("us-ascii", b"gr\xfc\xdfe \x80"), "grüße €");
        // Cut in the middle of a character.
        assert_eq!(decoded("utf-8", b"a\xe2\x82"), "aâ‚");
        assert_eq!(decoded("utf-8", b"\xe2\x82(\xc3\xa4"), "â‚(ä");
    }

    proptest! {
        #[test]
        fn pieces_make_no_difference(
            bytes in proptest::collection::vec(any::<u8>(), 0..200),
            cut in 1_usize..9,
            label in proptest::sample::select(vec![
                "utf-8", "cp437", "iso-8859-2", "shift_jis", "iso-2022-jp", "gb18030", "utf-16be",
            ]),
        ) {
            let charset = Charset::named(label).unwrap();
            let mut decoder = CharsetDecoder::new(charset);
            let mut text = String::new();
            for piece in bytes.chunks(cut) {
                decoder.feed(piece, &mut text);
            }
            decoder.finish(&mut text);
            prop_assert_eq!(text, charset.decode(&bytes));
        }
    }
}
