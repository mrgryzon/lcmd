//! How a file name is put into text that is read: a row, a dialog, a job list.

use std::borrow::Cow;

/// `name` with a visible mark for every character that would break the line or
/// show nothing: the control pictures of Unicode (`␊` for a line break, `␉` for
/// a tab). For showing only: the name itself stays as it is, and an ordinary
/// name is returned as it is.
pub fn shown_name(name: &str) -> Cow<'_, str> {
    if !name.chars().any(unseen) {
        return Cow::Borrowed(name);
    }
    Cow::Owned(name.chars().map(mark).collect())
}

fn unseen(character: char) -> bool {
    character.is_control() || matches!(character, '\u{2028}' | '\u{2029}')
}

fn mark(character: char) -> char {
    match character {
        '\0'..='\u{1f}' => {
            char::from_u32(0x2400 + u32::from(character)).unwrap_or(char::REPLACEMENT_CHARACTER)
        }
        '\u{7f}' => '\u{2421}',
        // Next line and the line and paragraph separators break lines too.
        '\u{85}' | '\u{2028}' | '\u{2029}' => '\u{2424}',
        other if other.is_control() => char::REPLACEMENT_CHARACTER,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_get_a_visible_mark() {
        assert_eq!(shown_name("a\nb\r\tc\u{1b}\0"), "a␊b␍␉c␛␀");
        assert_eq!(shown_name("\u{7f}\u{85}\u{2028}\u{9b}"), "␡␤␤\u{fffd}");
    }

    #[test]
    fn an_ordinary_name_is_not_copied() {
        for name in ["", "report (1).txt", "Zażółć 👍\u{200d}.png", "␊"] {
            assert!(matches!(shown_name(name), Cow::Borrowed(same) if same == name));
        }
    }
}
