//! Replies of the control connection (RFC 959, section 4.2), read with limits:
//! a server can send whatever it likes.

/// The longest line of a reply.
pub(crate) const MAX_LINE: usize = 32 * 1024;
/// The most bytes of all lines of a reply.
const MAX_REPLY: usize = 256 * 1024;
/// The most characters of a server's words in a message.
const MAX_SHOWN: usize = 300;

/// One reply: its code and its lines without the code of the first and last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reply {
    pub(crate) code: u16,
    pub(crate) lines: Vec<Vec<u8>>,
}

impl Reply {
    /// 1xx: more follows.
    pub(crate) fn is_preliminary(&self) -> bool {
        self.code / 100 == 1
    }

    /// 2xx: done.
    pub(crate) fn is_ok(&self) -> bool {
        self.code / 100 == 2
    }

    /// The first line of text, for values (`257 "/home"`).
    pub(crate) fn first(&self) -> &[u8] {
        self.lines.first().map_or(&[], Vec::as_slice)
    }

    /// The server's words for a message: cleaned and of bounded length.
    pub(crate) fn text(&self) -> String {
        let mut joined = Vec::new();
        for line in &self.lines {
            if joined.len() > 4 * MAX_SHOWN {
                break;
            }
            if !joined.is_empty() {
                joined.push(b' ');
            }
            joined.extend_from_slice(&line[..line.len().min(4 * MAX_SHOWN)]);
        }
        let text = clean(&joined);
        if text.is_empty() {
            self.code.to_string()
        } else {
            text
        }
    }

    /// Whether the text has one of `words` (lowercase).
    pub(crate) fn says(&self, words: &[&str]) -> bool {
        let text = self.text().to_lowercase();
        words.iter().any(|word| text.contains(word))
    }
}

/// `bytes` of a server as text for people: no control or direction
/// characters, single spaces, not too long.
pub(crate) fn clean(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(16 * MAX_SHOWN)]).into_owned();
    let mut out = String::new();
    let mut count = 0;
    for word in text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
    {
        if count > 0 {
            out.push(' ');
            count += 1;
        }
        for c in word.chars() {
            if matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
            {
                continue;
            }
            if count >= MAX_SHOWN {
                out.push('…');
                return out;
            }
            out.push(c);
            count += 1;
        }
    }
    out
}

/// What is not a reply of an FTP server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BadReply {
    /// The line does not start with a reply code.
    NoCode,
    TooLong,
}

/// Puts the lines of a reply together.
#[derive(Debug, Default)]
pub(crate) struct ReplyParser {
    code: Option<u16>,
    lines: Vec<Vec<u8>>,
    size: usize,
}

fn code_of(line: &[u8]) -> Option<u16> {
    let digits = line.get(..3)?;
    if !digits.iter().all(u8::is_ascii_digit) || !(b'1'..=b'6').contains(&digits[0]) {
        return None;
    }
    Some(
        digits
            .iter()
            .fold(0, |value, digit| value * 10 + u16::from(digit - b'0')),
    )
}

impl ReplyParser {
    /// Takes the next line (without its line end); the reply when it was the
    /// last one.
    pub(crate) fn push(&mut self, line: &[u8]) -> Result<Option<Reply>, BadReply> {
        self.size = self.size.saturating_add(line.len() + 1);
        if self.size > MAX_REPLY {
            return Err(BadReply::TooLong);
        }
        let code = code_of(line);
        let Some(expected) = self.code else {
            let code = code.ok_or(BadReply::NoCode)?;
            return match line.get(3) {
                None | Some(b' ') => {
                    let text = line.get(4..).unwrap_or_default().to_vec();
                    *self = Self::default();
                    Ok(Some(Reply {
                        code,
                        lines: vec![text],
                    }))
                }
                Some(b'-') => {
                    self.code = Some(code);
                    self.lines.push(line[4..].to_vec());
                    Ok(None)
                }
                Some(_) => Err(BadReply::NoCode),
            };
        };
        if code == Some(expected) && matches!(line.get(3), None | Some(b' ')) {
            self.lines.push(line.get(4..).unwrap_or_default().to_vec());
            let lines = std::mem::take(&mut self.lines);
            *self = Self::default();
            return Ok(Some(Reply {
                code: expected,
                lines,
            }));
        }
        self.lines.push(line.to_vec());
        Ok(None)
    }
}

/// The path in quotes of a `257` reply (`"` inside is doubled).
pub(crate) fn quoted_path(text: &[u8]) -> Option<Vec<u8>> {
    let start = text.iter().position(|byte| *byte == b'"')? + 1;
    let mut path = Vec::new();
    let mut rest = text[start..].iter().copied().peekable();
    while let Some(byte) = rest.next() {
        if byte == b'"' && rest.next_if_eq(&b'"').is_none() {
            return Some(path);
        }
        path.push(byte);
    }
    None
}

/// The port of a `229` reply: `(|||port|)`, with any delimiter.
pub(crate) fn extended_passive_port(text: &[u8]) -> Option<u16> {
    let start = text.iter().position(|byte| *byte == b'(')? + 1;
    let inner = &text[start..];
    let delimiter = *inner.first()?;
    if delimiter.is_ascii_digit() || inner.get(1..3)? != [delimiter; 2] {
        return None;
    }
    let mut parts = inner.get(3..)?.split(|byte| *byte == delimiter);
    let port = std::str::from_utf8(parts.next()?).ok()?;
    parts.next()?;
    port.parse().ok().filter(|port| *port != 0)
}

/// The port of a `227` reply: the last two of six numbers. The address before
/// them is ignored on purpose (see [`crate::connection`]).
pub(crate) fn passive_port(text: &[u8]) -> Option<u16> {
    let is_part = |byte: &u8| byte.is_ascii_digit() || *byte == b',' || *byte == b' ';
    text.split(|byte| !is_part(byte)).find_map(|run| {
        let numbers: Vec<u8> = run
            .split(|byte| *byte == b',')
            .map(|part| std::str::from_utf8(part).ok()?.trim().parse().ok())
            .collect::<Option<_>>()?;
        let [_, _, _, _, high, low] = numbers[..] else {
            return None;
        };
        Some(u16::from_be_bytes([high, low])).filter(|port| *port != 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &[u8]) -> Result<Vec<Reply>, BadReply> {
        let mut parser = ReplyParser::default();
        let mut replies = Vec::new();
        for line in text.split(|byte| *byte == b'\n') {
            if let Some(reply) = parser.push(line)? {
                replies.push(reply);
            }
        }
        Ok(replies)
    }

    #[test]
    fn replies_of_one_and_of_many_lines() {
        let replies = parse(
            b"220 Hello\n211-Features:\n MDTM\n211 not the code we wait for? yes\n230\n220-a\n221 b\n220-c\n220 d",
        )
        .unwrap();
        assert_eq!(replies.len(), 4);
        assert_eq!(replies[0].code, 220);
        assert_eq!(replies[1].lines[1], b" MDTM");
        assert_eq!(replies[2].text(), "230");
        // Another code inside a reply is text, and so is the same with "-".
        assert_eq!(replies[3].lines, [&b"a"[..], b"221 b", b"220-c", b"d"]);
        assert_eq!(parse(b"SSH-2.0-OpenSSH"), Err(BadReply::NoCode));
        assert_eq!(parse(b"999 x"), Err(BadReply::NoCode));
        assert_eq!(parse(b"2200 x"), Err(BadReply::NoCode));
    }

    #[test]
    fn an_endless_reply_is_refused() {
        let mut parser = ReplyParser::default();
        parser.push(b"220-start").unwrap();
        let mut lines = 0;
        while parser.push(&[b'x'; 1000]).is_ok() {
            lines += 1;
            assert!(lines < 1000);
        }
        assert!(parser.lines.len() * 1000 <= MAX_REPLY);
    }

    #[test]
    fn words_of_a_server_are_cleaned_and_cut() {
        let reply = Reply {
            code: 550,
            lines: vec![
                b"No\x1b[31m\r\t such \xff\xe2\x80\xaefile".to_vec(),
                vec![b'x'; 9000],
            ],
        };
        let text = reply.text();
        assert!(text.starts_with("No [31m such \u{FFFD}file xxx"), "{text}");
        assert!(text.chars().count() <= MAX_SHOWN + 1);
        assert!(reply.says(&["such"]));
    }

    #[test]
    fn ports_and_paths_of_replies() {
        assert_eq!(extended_passive_port(b"Entering (|||6446|)."), Some(6446));
        assert_eq!(extended_passive_port(b"(!!!6446!)"), Some(6446));
        for bad in [
            &b"(|||0|)"[..],
            b"(|||65536|)",
            b"(||6446|)",
            b"|||6446|",
            b"(|||6446",
            b"(",
        ] {
            assert_eq!(extended_passive_port(bad), None);
        }
        assert_eq!(passive_port(b"Entering (10,0,0,1,4,210)."), Some(1234));
        assert_eq!(passive_port(b"=127,0,0,1,4,210"), Some(1234));
        assert_eq!(passive_port(b"2 of them: 10, 0, 0, 1, 4, 210"), Some(1234));
        for bad in [
            &b"(10,0,0,1,4)"[..],
            b"(10,0,0,1,4,256)",
            b"(1,2,3,4,0,0)",
            b"",
            b"(1,2,3,4,5,6,7)",
        ] {
            assert_eq!(passive_port(bad), None);
        }
        assert_eq!(
            quoted_path(b"\"/a \"\"b\"\"\" is current"),
            Some(b"/a \"b\"".to_vec())
        );
        assert_eq!(quoted_path(b"\"/a"), None);
        assert_eq!(quoted_path(b"/a"), None);
    }

    proptest::proptest! {
        #[test]
        fn nothing_a_server_says_breaks_the_parser(
            text in proptest::collection::vec(proptest::num::u8::ANY, 0..300),
        ) {
            let _ = extended_passive_port(&text);
            let _ = passive_port(&text);
            let _ = quoted_path(&text);
            let _ = clean(&text);
            if let Ok(replies) = parse(&text) {
                for reply in replies {
                    let _ = reply.text();
                }
            }
        }
    }
}
