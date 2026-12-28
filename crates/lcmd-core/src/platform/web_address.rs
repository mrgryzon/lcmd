//! Which web and mail addresses may be handed to the Windows shell.
//!
//! `ShellExecuteExW` opens whatever it is given: programs, UNC paths, `file:`,
//! `search-ms:`, `ms-…:`. The addresses come from documents nobody vouches for,
//! so [`shell_address`] parses them and lets only `http`, `https` and `mailto`
//! through, in a spelling that has one meaning for the shell and for the
//! command line of the program it starts.

use std::fmt::Write as _;

use crate::i18n::gettext;

/// The longest address handed to the shell, in characters. Windows documents
/// 2083 with the closing NUL as the longest URL (`INTERNET_MAX_URL_LENGTH`);
/// beyond it the shell and the registered programs may cut the address off or
/// fail without saying why.
pub const MAX_LENGTH: usize = 2082;

/// Why an address is not handed to the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebAddressError {
    /// Not a complete `http`, `https` or `mailto` address.
    NotAnAddress,
    /// White space, a control character, a quote, a backslash or a `%` that
    /// does not start an escape.
    Characters,
    /// Longer than [`MAX_LENGTH`].
    TooLong,
    /// A mail address that asks for a file to be attached ([`mail_attaches`]).
    Attachment,
}

impl std::fmt::Display for WebAddressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&match self {
            Self::NotAnAddress => gettext("It is not a web or mail address"),
            Self::Characters => gettext("The address has characters that are not allowed"),
            Self::TooLong => gettext("The address is too long"),
            Self::Attachment => gettext("The address asks to attach a file to the message"),
        })
    }
}

impl std::error::Error for WebAddressError {}

/// `address` as it may be handed to the shell: ASCII, starting with `http://`,
/// `https://` or `mailto:`.
///
/// Characters an address may not hold as they are but that cannot do harm once
/// escaped are written as `%XX`: letters beyond ASCII (Windows turns some of
/// them, such as `＂`, into quotes for programs without Unicode support), the
/// apostrophe, and `<>^{|}`. White space, control characters, double quotes,
/// backticks and backslashes are refused: they do not belong into an address.
/// So is a `%` without two hexadecimal digits, which once made the shell take
/// the address for a path (CVE-2007-3896), and `%00`.
///
/// # Errors
/// Says what is wrong with an address that must not reach the shell.
pub fn shell_address(address: &str) -> Result<String, WebAddressError> {
    // Escaping never shortens an address.
    if address.len() > MAX_LENGTH {
        return Err(WebAddressError::TooLong);
    }
    let (scheme, rest) = address
        .split_once(':')
        .ok_or(WebAddressError::NotAnAddress)?;
    let scheme = ["http", "https", "mailto"]
        .into_iter()
        .find(|known| scheme.eq_ignore_ascii_case(known))
        .ok_or(WebAddressError::NotAnAddress)?;
    let rest = escaped(rest)?;
    if scheme == "mailto" {
        if rest.is_empty() || rest.starts_with('/') {
            return Err(WebAddressError::NotAnAddress);
        }
        if mail_attaches(&rest) {
            return Err(WebAddressError::Attachment);
        }
    } else if !rest.strip_prefix("//").is_some_and(has_host) {
        return Err(WebAddressError::NotAnAddress);
    }
    let address = format!("{scheme}:{rest}");
    if address.len() > MAX_LENGTH {
        return Err(WebAddressError::TooLong);
    }
    Ok(address)
}

fn escaped(text: &str) -> Result<String, WebAddressError> {
    let mut result = String::with_capacity(text.len());
    for (at, character) in text.char_indices() {
        match character {
            '%' => {
                let digits = text.as_bytes().get(at + 1..at + 3);
                if !digits.is_some_and(|digits| {
                    digits.iter().all(u8::is_ascii_hexdigit) && digits != b"00"
                }) {
                    return Err(WebAddressError::Characters);
                }
                result.push('%');
            }
            '"' | '`' | '\\' => return Err(WebAddressError::Characters),
            _ if character.is_control() || character.is_whitespace() => {
                return Err(WebAddressError::Characters);
            }
            // The characters of RFC 3986, without the apostrophe.
            _ if character.is_ascii_alphanumeric()
                || "-._~:/?#[]@!$&()*+,;=".contains(character) =>
            {
                result.push(character);
            }
            _ => {
                for byte in character.encode_utf8(&mut [0; 4]).bytes() {
                    let _ = write!(result, "%{byte:02X}");
                }
            }
        }
    }
    Ok(result)
}

/// Whether the part of a web address after `//` names a host.
fn has_host(rest: &str) -> bool {
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let (name, port) = if let Some(literal) = host.strip_prefix('[') {
        let Some((name, after)) = literal.split_once(']') else {
            return false;
        };
        match after.strip_prefix(':') {
            Some(port) => (name, port),
            None if after.is_empty() => (name, ""),
            None => return false,
        }
    } else {
        host.split_once(':').unwrap_or((host, ""))
    };
    !name.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether a mail address (what follows `mailto:`) has a field that asks the
/// mail program to attach a file, as in `?attach=/home/me/.ssh/id_ed25519`.
///
/// RFC 6068 knows no such field and tells programs to act only on fields they
/// consider safe, but some follow `attach` or `attachment`; a document could
/// so have a private file sent. Names are compared decoded and without case,
/// and fields are also looked for after separators that only sloppy programs
/// accept (`;`, which also covers `&amp;`, and a second `?`).
#[must_use]
pub fn mail_attaches(rest: &str) -> bool {
    let Some((_, fields)) = rest.split_once('?') else {
        return false;
    };
    fields.split(['&', ';', '?', '#']).any(|field| {
        let field = decoded(field);
        field.contains(&b'=') && field.trim_ascii_start().starts_with(b"attach")
    })
}

/// The bytes of `text` with `%XX` decoded and ASCII letters in lower case.
fn decoded(text: &str) -> Vec<u8> {
    let hex = |digit: u8| char::from(digit).to_digit(16);
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        let escape = match after {
            [high, low, ..] if byte == b'%' => hex(*high)
                .zip(hex(*low))
                .and_then(|(high, low)| u8::try_from(high * 16 + low).ok()),
            _ => None,
        };
        bytes.push(escape.unwrap_or(byte).to_ascii_lowercase());
        rest = if escape.is_some() { &after[2..] } else { after };
    }
    bytes
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn web_and_mail_addresses_pass() {
        for (address, expected) in [
            ("http://example.org", "http://example.org"),
            (
                "HTTPS://example.org/A?b=1&c=%22d%22#e",
                "https://example.org/A?b=1&c=%22d%22#e",
            ),
            (
                "https://me@example.org:8080/",
                "https://me@example.org:8080/",
            ),
            ("http://[::1]:80/a", "http://[::1]:80/a"),
            ("http://[::1]", "http://[::1]"),
            (
                "https://example.org/Rubik's_Cube",
                "https://example.org/Rubik%27s_Cube",
            ),
            ("https://example.org/ż", "https://example.org/%C5%BC"),
            // A full-width quote becomes a real one in an ANSI program.
            (
                "https://example.org/\u{ff02}",
                "https://example.org/%EF%BC%82",
            ),
            (
                "https://example.org/a|{b}",
                "https://example.org/a%7C%7Bb%7D",
            ),
            ("MailTo:a@example.org", "mailto:a@example.org"),
            (
                "mailto:?subject=a%20b&body=c%0D%0Ad",
                "mailto:?subject=a%20b&body=c%0D%0Ad",
            ),
            (
                "mailto:attachments@example.org",
                "mailto:attachments@example.org",
            ),
        ] {
            assert_eq!(shell_address(address).as_deref(), Ok(expected), "{address}");
        }
    }

    #[test]
    fn everything_else_is_refused() {
        use WebAddressError::{Attachment, Characters, NotAnAddress};
        for (address, expected) in [
            ("", NotAnAddress),
            ("calc.exe", NotAnAddress),
            (r"C:\Windows\System32\calc.exe", NotAnAddress),
            ("C:/Windows/System32/calc.exe", NotAnAddress),
            (r"\\host\share\a.exe", NotAnAddress),
            ("//host/share/a.exe", NotAnAddress),
            ("file:///C:/a.exe", NotAnAddress),
            ("file://host/share/a.exe", NotAnAddress),
            ("ftp://example.org", NotAnAddress),
            ("javascript:alert(1)", NotAnAddress),
            ("ms-settings:", NotAnAddress),
            ("ms-word:ofe|u|https://example.org/a.docx", NotAnAddress),
            (
                "search-ms:query=a&crumb=location:http://example.org",
                NotAnAddress,
            ),
            ("shell:startup", NotAnAddress),
            ("httpx://example.org", NotAnAddress),
            ("view-source:http://example.org", NotAnAddress),
            ("url:http://example.org", NotAnAddress),
            ("%68ttp://example.org", NotAnAddress),
            (" http://example.org", NotAnAddress),
            ("\0http://example.org", NotAnAddress),
            ("http", NotAnAddress),
            ("http:", NotAnAddress),
            ("http:example.org", NotAnAddress),
            ("http:/example.org", NotAnAddress),
            ("http://", NotAnAddress),
            ("http:///a", NotAnAddress),
            ("http://?a", NotAnAddress),
            ("http://:80/", NotAnAddress),
            ("http://me@/", NotAnAddress),
            ("http://example.org:a/", NotAnAddress),
            ("http://[::1/", NotAnAddress),
            ("http://[::1]a/", NotAnAddress),
            ("mailto:", NotAnAddress),
            ("mailto://host/share", NotAnAddress),
            (r"http:\\host\share", Characters),
            (r"mailto:\\host\share", Characters),
            (r"https://example.org\..\a", Characters),
            ("https://example.org/ --flag", Characters),
            ("https://example.org/\u{a0}a", Characters),
            ("https://example.org/\" /c calc", Characters),
            ("https://example.org/`a`", Characters),
            ("https://example.org/\0", Characters),
            ("https://example.org/a\r\nb", Characters),
            ("https://example.org/\u{85}", Characters),
            ("https://example.org/%00", Characters),
            ("https://example.org/100%", Characters),
            ("https://example.org/%4", Characters),
            ("https://example.org/%ż", Characters),
            ("mailto:a%../../calc.exe", Characters),
            ("mailto:a@example.org?attach=/etc/passwd", Attachment),
        ] {
            assert_eq!(shell_address(address), Err(expected), "{address:?}");
        }
    }

    #[test]
    fn the_length_is_limited_as_written_and_as_escaped() {
        let address = |tail: &str| format!("http://example.org/{tail}");
        let room = MAX_LENGTH - address("").len();
        assert!(shell_address(&address(&"a".repeat(room))).is_ok());
        for tail in ["a".repeat(room + 1), "ż".repeat(room / 2)] {
            assert_eq!(
                shell_address(&address(&tail)),
                Err(WebAddressError::TooLong)
            );
        }
    }

    #[test]
    fn mail_fields_that_attach_files_are_found() {
        for (rest, expected) in [
            ("a@example.org?attach=/a", true),
            ("?subject=b&Attachment=/a", true),
            ("?%61ttach=/a", true),
            ("?ATT%41CH%3D/a", true),
            ("?subject=b&amp;attach=/a", true),
            ("?subject=b?attachments=/a", true),
            ("?%20attach=/a", true),
            ("attach=@example.org", false),
            ("attachments@example.org", false),
            ("a@example.org?subject=attach=b", false),
            ("a@example.org?body=please%20attach%20it", false),
            ("?to=a@example.org;attachments@example.org", false),
            ("", false),
        ] {
            assert_eq!(mail_attaches(rest), expected, "{rest}");
        }
    }

    proptest! {
        /// Whatever a document holds: what passes is a plain web or mail address.
        #[test]
        fn what_passes_is_plain(
            address in prop_oneof![
                any::<String>(),
                "(?i:https?://|mailto:|file:|ms-word:|//)\\PC{0,40}",
                "(?i:https?://|mailto:)[ -~]{0,40}",
                "(?i:https?://|mailto:)[a-z%0-9?&=/@:.']{0,40}",
            ],
        ) {
            if let Ok(shell) = shell_address(&address) {
                prop_assert!(shell.len() <= MAX_LENGTH);
                prop_assert!(
                    ["http://", "https://", "mailto:"].iter().any(|start| shell.starts_with(start))
                );
                prop_assert!(shell.bytes().all(|byte| byte.is_ascii_graphic()));
                prop_assert!(!shell.contains(['"', '\'', '`', '\\', '<', '>', '|', '^']));
                // Nothing is left to change, so both sides read the same address.
                prop_assert_eq!(shell_address(&shell), Ok(shell.clone()));
                let (scheme, _) = address.split_once(':').unwrap();
                prop_assert!(shell[..scheme.len()].eq_ignore_ascii_case(scheme));
            }
        }

        /// A refused character is refused anywhere.
        #[test]
        fn refused_characters_never_pass(
            before in "[a-z0-9/]{0,10}",
            bad in prop_oneof![Just('"'), Just('`'), Just('\\'), Just('\0'), Just(' '),
                               Just('\n'), Just('\t'), Just('\u{3000}'), Just('\u{7f}')],
            after in "[a-z0-9/]{0,10}",
            scheme in prop_oneof![Just("http://h"), Just("https://h/"), Just("mailto:a")],
        ) {
            prop_assert_eq!(
                shell_address(&format!("{scheme}{before}{bad}{after}")),
                Err(WebAddressError::Characters)
            );
        }
    }
}
