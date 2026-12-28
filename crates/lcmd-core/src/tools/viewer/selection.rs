//! The selection of a viewed document: two positions in the document itself,
//! not in the widgets that show it, so it holds also for the parts that are not
//! loaded. A position is a unit of the view (a line of text, a block of a
//! rendered document, a row of a table or of the hex dump) and a byte offset in
//! the text of that unit as shown.

/// A place in a document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub unit: u64,
    pub col: usize,
}

impl Pos {
    /// After everything.
    pub const END: Pos = Pos {
        unit: u64::MAX,
        col: usize::MAX,
    };

    #[must_use]
    pub fn new(unit: u64, col: usize) -> Self {
        Self { unit, col }
    }
}

/// What lies between where a selection started (`anchor`) and where it was
/// taken to (`head`), in either order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Pos,
    pub head: Pos,
}

impl Selection {
    /// The whole document.
    pub const ALL: Selection = Selection {
        anchor: Pos { unit: 0, col: 0 },
        head: Pos::END,
    };

    /// Nothing selected, at `pos`: where the last click was.
    #[must_use]
    pub fn caret(pos: Pos) -> Self {
        Self {
            anchor: pos,
            head: pos,
        }
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.anchor == self.head
    }

    /// The two positions in the order of the document.
    #[must_use]
    pub fn range(self) -> (Pos, Pos) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    /// The part of a piece of a unit that is selected: the piece starts at byte
    /// `base` of the unit and holds `len` bytes (a row of a wrapped line, a
    /// cell of a table row). Gives the offsets within the piece.
    #[must_use]
    pub fn piece(self, unit: u64, base: usize, len: usize) -> Option<(usize, usize)> {
        let (start, end) = self.range();
        if self.is_empty() || unit < start.unit || unit > end.unit {
            return None;
        }
        let from = if unit == start.unit { start.col } else { 0 };
        let to = if unit == end.unit {
            end.col
        } else {
            usize::MAX
        };
        if to < base || from > base.saturating_add(len) {
            return None;
        }
        Some((
            from.saturating_sub(base).min(len),
            to.saturating_sub(base).min(len),
        ))
    }

    /// The selected part of the text of a unit.
    #[must_use]
    pub fn cut(self, unit: u64, text: &str) -> &str {
        match self.piece(unit, 0, text.len()) {
            Some((from, to)) => &text[floor_boundary(text, from)..floor_boundary(text, to)],
            None => "",
        }
    }

    /// The selected text of a document whose units are lines of their own. The
    /// whole document ends with a line break.
    #[must_use]
    pub fn of_units(self, units: &[impl AsRef<str>]) -> String {
        let (start, end) = self.range();
        let count = units.len() as u64;
        let mut text = String::new();
        if self.is_empty() {
            return text;
        }
        for unit in start.unit..count.min(end.unit.saturating_add(1)) {
            let Ok(index) = usize::try_from(unit) else {
                break;
            };
            text.push_str(self.cut(unit, units[index].as_ref()));
            if unit < end.unit {
                text.push('\n');
            }
        }
        text
    }
}

/// What a double click takes: letters, digits and `_` together, or blanks, or
/// other signs.
fn class(character: char) -> u8 {
    if character.is_alphanumeric() || character == '_' {
        2
    } else {
        u8::from(!character.is_whitespace())
    }
}

/// The byte range of the word (or run of blanks or signs) at `at`.
#[must_use]
pub fn word_at(text: &str, at: usize) -> (usize, usize) {
    let mut at = floor_boundary(text, at);
    if at == text.len() {
        at = floor_boundary(text, at.saturating_sub(1));
    }
    let Some(kind) = text[at..].chars().next().map(class) else {
        return (0, 0);
    };
    let start = text[..at]
        .char_indices()
        .rev()
        .take_while(|(_, c)| class(*c) == kind)
        .last()
        .map_or(at, |(start, _)| start);
    let end = text[at..]
        .char_indices()
        .find(|(_, c)| class(*c) != kind)
        .map_or(text.len(), |(end, _)| at + end);
    (start, end)
}

/// Where Ctrl+Right (`forward`) or Ctrl+Left goes from `at`: the end of the
/// next word, or the start of the one before.
#[must_use]
pub fn word_step(text: &str, at: usize, forward: bool) -> usize {
    let at = floor_boundary(text, at);
    let word = |c: char| class(c) == 2;
    if forward {
        let rest = &text[at..];
        let start = rest.find(word).unwrap_or(rest.len());
        let end = rest[start..]
            .find(|c| !word(c))
            .map_or(rest.len(), |end| start + end);
        at + end
    } else {
        let before = text[..at].trim_end_matches(|c| !word(c));
        before.trim_end_matches(word).len()
    }
}

/// The last character boundary of `text` at or before `at`.
#[must_use]
pub fn floor_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selection_cuts_the_units_in_either_direction() {
        let units = ["alpha", "", "żółw"];
        let selection = Selection {
            anchor: Pos::new(2, 3),
            head: Pos::new(0, 2),
        };
        assert_eq!(selection.of_units(&units), "pha\n\nż");
        assert_eq!(Selection::ALL.of_units(&units), "alpha\n\nżółw\n");
        assert_eq!(Selection::caret(Pos::new(1, 0)).of_units(&units), "");
    }

    #[test]
    fn words_are_runs_of_one_kind() {
        let text = "one  two_2, żółw";
        assert_eq!(word_at(text, 1), (0, 3));
        assert_eq!(word_at(text, 3), (3, 5));
        assert_eq!(word_at(text, 7), (5, 10));
        assert_eq!(word_at(text, 10), (10, 11));
        assert_eq!(word_at(text, text.len()), (12, text.len()));
        assert_eq!(word_at("", 4), (0, 0));
        assert_eq!(word_step(text, 0, true), 3);
        assert_eq!(word_step(text, 3, true), 10);
        assert_eq!(word_step(text, 10, false), 5);
        assert_eq!(word_step(text, 5, false), 0);
    }

    #[test]
    fn a_piece_gets_its_part() {
        let selection = Selection {
            anchor: Pos::new(1, 4),
            head: Pos::new(1, 12),
        };
        assert_eq!(selection.piece(1, 0, 10), Some((4, 10)));
        assert_eq!(selection.piece(1, 10, 10), Some((0, 2)));
        assert_eq!(selection.piece(1, 20, 10), None);
        assert_eq!(selection.piece(0, 0, 10), None);
        assert_eq!(Selection::ALL.piece(7, 3, 5), Some((0, 5)));
    }
}
