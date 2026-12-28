//! The names of a server and the names lcmd uses.
//!
//! FTP sends names as bytes. A server that offers `UTF8` (`FEAT`) sends UTF-8;
//! an older one sends whatever its disk holds, in an encoding it does not say,
//! which the user can choose per connection ([`NameEncoding`]).
//!
//! In addresses a name is text in UTF-8 whatever the server uses, so that a
//! name typed, copied from a local folder or listed by the server is the same
//! name. A legacy code page is therefore applied where bytes go to and come
//! from the server ([`Names`]), as a mapping that loses nothing: every byte
//! has its own character (a byte the page leaves undefined becomes one of the
//! private use characters U+F780 to U+F7FF), so each listed name leads back to
//! the bytes it came from. Without a code page the bytes are taken as they
//! are: names that are not UTF-8 are kept, shown as well as the system can.

use std::ffi::OsString;

use lcmd_core::code_page::CodePage;

/// Which encoding the names of a connection are in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameEncoding {
    /// UTF-8 when the server offers it; else the code page, or without one
    /// the bytes as they are.
    Automatic { legacy: Option<CodePage> },
    /// This code page even when the server claims UTF-8.
    Always(CodePage),
}

impl Default for NameEncoding {
    fn default() -> Self {
        Self::Automatic { legacy: None }
    }
}

impl NameEncoding {
    /// Whether to ask for UTF-8 (`OPTS UTF8 ON`).
    pub(crate) fn wants_utf8(self) -> bool {
        matches!(self, Self::Automatic { .. })
    }

    /// The mapping for a server that offers UTF-8 or not.
    pub(crate) fn names(self, utf8: bool) -> Names {
        match self {
            Self::Always(page) => Names::Page(page),
            Self::Automatic { legacy: Some(page) } if !utf8 => Names::Page(page),
            Self::Automatic { .. } => Names::Bytes,
        }
    }
}

/// A character of a name that the server's code page does not have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NotEncodable(pub(crate) char);

/// Maps names between the server's bytes and addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Names {
    /// The same bytes.
    Bytes,
    Page(CodePage),
}

fn character(page: CodePage, byte: u8) -> char {
    page.char(byte)
        .or_else(|| char::from_u32(0xF700 + u32::from(byte)))
        .unwrap_or(char::REPLACEMENT_CHARACTER)
}

impl Names {
    /// A name (or path) of the server as the bytes of an address.
    pub(crate) fn of_server(self, bytes: &[u8]) -> Vec<u8> {
        match self {
            Self::Bytes => bytes.to_vec(),
            Self::Page(page) => bytes
                .iter()
                .map(|&byte| character(page, byte))
                .collect::<String>()
                .into_bytes(),
        }
    }

    /// The path of an address as the server's bytes. A segment that is not
    /// UTF-8 is sent as it is.
    pub(crate) fn to_server(self, path: &[u8]) -> Result<Vec<u8>, NotEncodable> {
        let Self::Page(page) = self else {
            return Ok(path.to_vec());
        };
        let mut out = Vec::with_capacity(path.len());
        for (index, segment) in path.split(|byte| *byte == b'/').enumerate() {
            if index > 0 {
                out.push(b'/');
            }
            let Ok(text) = std::str::from_utf8(segment) else {
                out.extend_from_slice(segment);
                continue;
            };
            for wanted in text.chars() {
                out.push(if wanted.is_ascii() {
                    u8::try_from(wanted).unwrap_or(b'?')
                } else {
                    (0x80..=0xFF)
                        .find(|&byte| character(page, byte) == wanted)
                        .ok_or(NotEncodable(wanted))?
                });
            }
        }
        Ok(out)
    }
}

/// The name of an entry from the bytes of its address.
pub(crate) fn os_name(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt as _;
        OsString::from_vec(bytes.to_vec())
    }
    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_byte_has_its_own_character_in_every_page() {
        for page in CodePage::ALL.into_iter().chain(CodePage::ANSI) {
            let names = Names::Page(page);
            for byte in 1..=255_u8 {
                let text = names.of_server(&[byte]);
                assert_eq!(names.to_server(&text), Ok(vec![byte]), "{page} {byte:#x}");
            }
        }
    }

    #[test]
    fn the_server_decides_unless_the_user_did() {
        let page = CodePage::Cp1250;
        let legacy = NameEncoding::Automatic { legacy: Some(page) };
        assert_eq!(legacy.names(true), Names::Bytes);
        assert_eq!(legacy.names(false), Names::Page(page));
        assert_eq!(NameEncoding::default().names(false), Names::Bytes);
        assert_eq!(NameEncoding::Always(page).names(true), Names::Page(page));
    }

    #[test]
    fn text_becomes_the_bytes_of_the_page() {
        let names = Names::Page(CodePage::Cp1250);
        assert_eq!(
            names.to_server("/zażółć".as_bytes()).unwrap(),
            b"/za\xbf\xf3\xb3\xe6"
        );
        assert_eq!(names.of_server(b"za\xbf\xf3\xb3\xe6"), "zażółć".as_bytes());
        assert_eq!(names.to_server("/я".as_bytes()), Err(NotEncodable('я')));
        // Bytes that are not text go as they are, next to a segment that is.
        assert_eq!(
            names.to_server(b"/\xff\xfe/\xc3\xb3").unwrap(),
            b"/\xff\xfe/\xf3"
        );
    }

    proptest::proptest! {
        #[test]
        fn names_round_trip(name in proptest::collection::vec(1_u8..=255, 0..40)) {
            for names in [Names::Bytes, Names::Page(CodePage::Cp866), Names::Page(CodePage::Cp1252)] {
                proptest::prop_assert_eq!(names.to_server(&names.of_server(&name)).unwrap(), name.clone());
            }
        }
    }
}
