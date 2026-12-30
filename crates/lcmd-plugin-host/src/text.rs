//! Text a plugin wrote, made safe to show.

use std::collections::VecDeque;

use lcmd_plugin_protocol::form::FormParams;

/// The longest message of a plugin that is shown, in characters.
pub(crate) const MAX_TEXT: usize = 500;
/// How much of the standard error of a plugin is kept, in bytes.
const TAIL: usize = 8 * 1024;

/// Characters that could change how the text around them looks.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// Removes terminal escape sequences and control characters except line breaks;
/// a tab becomes a space.
fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: up to a final byte.
                Some('[') => {
                    while let Some(&next) = chars.peek() {
                        if next == '\n' {
                            break;
                        }
                        chars.next();
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                // OSC (a window title): up to BEL or ESC \.
                Some(']') => {
                    while let Some(&next) = chars.peek() {
                        if next == '\n' {
                            break;
                        }
                        chars.next();
                        if next == '\u{7}' {
                            break;
                        }
                        if next == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                Some('\n') => out.push('\n'),
                _ => {}
            },
            '\n' => out.push('\n'),
            '\t' => out.push(' '),
            c if is_hidden(c) => {}
            c => out.push(c),
        }
    }
    out
}

/// One line of at most [`MAX_TEXT`] characters.
pub fn clean(text: &str) -> String {
    // A character of the result needs at most a few of the input; do not work
    // through a megabyte for it.
    let start: String = text.chars().take(8 * MAX_TEXT).collect();
    let line = printable(&start).replace('\n', " ");
    let line = line.trim();
    if line.chars().count() <= MAX_TEXT {
        return line.to_owned();
    }
    let mut cut: String = line.chars().take(MAX_TEXT - 1).collect();
    cut.push('…');
    cut
}

/// Up to 2000 characters in lines, without empty ones at the ends.
pub(crate) fn clean_lines(text: &str) -> String {
    const MAX: usize = 2000;
    let start: String = text.chars().take(8 * MAX).collect();
    let clean = printable(&start);
    let clean = clean.trim();
    if clean.chars().count() <= MAX {
        return clean.to_owned();
    }
    let mut cut: String = clean.chars().take(MAX - 1).collect();
    cut.push('…');
    cut
}

/// Makes every text of a form that is shown safe to show. What is too long
/// afterwards is refused by the check of the form.
pub(crate) fn clean_form(params: &mut FormParams) {
    let line = |text: &mut String| *text = clean(text);
    params.text = clean_lines(&params.text);
    params.ok.iter_mut().for_each(line);
    params.errors.values_mut().for_each(line);
    for group in &mut params.groups {
        line(&mut group.label);
        group.labels.values_mut().for_each(line);
    }
    for field in &mut params.fields {
        line(&mut field.label);
        field.labels.values_mut().for_each(line);
        field.help.iter_mut().for_each(line);
        field.helps.values_mut().for_each(line);
        field.suggest.iter_mut().flatten().for_each(line);
        for choice in field.choices.iter_mut().flatten() {
            line(&mut choice.label);
            choice.labels.values_mut().for_each(line);
        }
    }
}

/// `text` without `secret`. A very short one would be given away by the gaps it
/// leaves, so nothing is left of a text that has it.
pub(crate) fn without(text: String, secret: &str) -> String {
    if secret.is_empty() || !text.contains(secret) {
        text
    } else if secret.chars().count() < 4 {
        String::new()
    } else {
        text.replace(secret, "•••")
    }
}

/// The last bytes written to standard error.
#[derive(Default)]
pub(crate) struct Tail {
    bytes: VecDeque<u8>,
    cut: bool,
}

impl Tail {
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        let bytes = if bytes.len() > TAIL {
            self.cut = true;
            &bytes[bytes.len() - TAIL..]
        } else {
            bytes
        };
        let excess = (self.bytes.len() + bytes.len()).saturating_sub(TAIL);
        if excess > 0 {
            self.cut = true;
            self.bytes.drain(..excess);
        }
        self.bytes.extend(bytes);
    }

    /// The kept text, without a line whose beginning is lost.
    pub(crate) fn text(&self) -> String {
        let bytes: Vec<u8> = self.bytes.iter().copied().collect();
        let text = String::from_utf8_lossy(&bytes);
        let text = match text.split_once('\n') {
            Some((_, rest)) if self.cut && !rest.trim().is_empty() => rest,
            _ => &text,
        };
        printable(text).trim_end().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_and_control_characters_are_removed() {
        assert_eq!(
            clean("\u{1b}[31mred\u{1b}[0m\ta\u{202e}b\r\n\u{1b}]0;title\u{7}c\0"),
            "red ab c"
        );
        assert_eq!(clean("\u{1b}"), "");
        assert_eq!(clean("\u{1b}[12"), "");
        let long = clean(&"ż".repeat(2000));
        assert_eq!(long.chars().count(), MAX_TEXT);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn lines_stay_and_secrets_go() {
        assert_eq!(clean_lines("\n a\u{1b}[1mb\r\nc\n\n"), "ab\nc");
        assert_eq!(clean_lines(&"x\n".repeat(5000)).chars().count(), 2000);
        assert_eq!(
            without("LOGIN me hunter2".into(), "hunter2"),
            "LOGIN me •••"
        );
        assert_eq!(without("a cat".into(), "a"), "");
        assert_eq!(without("a cat".into(), ""), "a cat");
    }

    #[test]
    fn the_tail_is_bounded_and_starts_at_a_line() {
        let mut tail = Tail::default();
        tail.push(b"first\n");
        assert_eq!(tail.text(), "first");
        for number in 0..5000 {
            tail.push(format!("line {number}\n").as_bytes());
        }
        assert!(tail.bytes.len() <= TAIL);
        let text = tail.text();
        assert!(text.starts_with("line "));
        assert!(text.ends_with("line 4999"));
        tail.push(&vec![b'x'; 3 * TAIL]);
        assert_eq!(tail.text().len(), TAIL);
    }
}
