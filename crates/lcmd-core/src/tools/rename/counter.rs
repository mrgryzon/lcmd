//! The rename counter: the defined counter of a spec and the inline forms of the
//! `[C…]` placeholder.
//!
//! Numeric counters count `start + step * index` (the step may be negative) written
//! with at least `digits` digits, zero padded. Alphabetic counters (`[Caa+1]`) are
//! positional base-26 numbers whose digits are the letters `a`..`z` (`a` is zero):
//! `a`, `b`, … `z`, `ba`, `bb`, … The width is the length of the start text (or the
//! `:n` override) and the number grows beyond it instead of wrapping, so with width 2
//! `az` + 1 = `ba` and `zz` + 1 = `baa`. Upper-case start letters give upper-case
//! output. A counter that would drop below zero stays at `a`.

/// The defined counter of a rename step (used by `[C]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameCounter {
    pub start: i64,
    pub step: i64,
    /// Minimum number of digits (zero padded).
    pub digits: usize,
}

impl Default for RenameCounter {
    fn default() -> Self {
        Self {
            start: 1,
            step: 1,
            digits: 3,
        }
    }
}

impl RenameCounter {
    /// The value of the numeric counter for the item at `index` (0-based).
    pub fn value(&self, index: usize) -> i64 {
        value_at(self.start, self.step, index)
    }
}

fn value_at(start: i64, step: i64, index: usize) -> i64 {
    start.saturating_add(step.saturating_mul(i64::try_from(index).unwrap_or(i64::MAX)))
}

/// Largest width of a counter; longer values are still written in full.
const MAX_DIGITS: usize = 20;
/// Longest alphabetic start (26^12 fits in a `u64`).
const MAX_LETTERS: usize = 12;

/// The start of an inline counter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CounterStart {
    Number(i64),
    Letters(String),
}

/// An inline counter `[C<start><+|-step>:<digits>]`; every part is optional and
/// defaults to the defined counter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CounterRef {
    pub start: Option<CounterStart>,
    pub step: Option<i64>,
    pub digits: Option<usize>,
}

impl CounterRef {
    /// Parses the text after the `C` of a placeholder; `None` when malformed.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let mut rest = text;
        let mut result = Self::default();
        let first = rest.chars().next();
        if first.is_some_and(|ch| ch.is_ascii_digit()) {
            let (number, tail) = split_digits(rest);
            result.start = Some(CounterStart::Number(number.parse().ok()?));
            rest = tail;
        } else if first.is_some_and(|ch| ch.is_ascii_alphabetic()) {
            let end = rest
                .find(|ch: char| !ch.is_ascii_alphabetic())
                .unwrap_or(rest.len());
            let letters = &rest[..end];
            if letters.len() > MAX_LETTERS {
                return None;
            }
            result.start = Some(CounterStart::Letters(letters.to_owned()));
            rest = &rest[end..];
        }
        if let Some(sign @ ('+' | '-')) = rest.chars().next() {
            let (number, tail) = split_digits(&rest[1..]);
            let step: i64 = number.parse().ok()?;
            result.step = Some(if sign == '-' { -step } else { step });
            rest = tail;
        }
        if let Some(tail) = rest.strip_prefix(':') {
            let (number, tail) = split_digits(tail);
            result.digits = Some(number.parse().ok()?);
            rest = tail;
        }
        rest.is_empty().then_some(result)
    }

    /// The counter text for the item at `index`.
    pub(crate) fn render(&self, defaults: &RenameCounter, index: usize) -> String {
        let step = self.step.unwrap_or(defaults.step);
        match &self.start {
            Some(CounterStart::Letters(letters)) => {
                let width = self.digits.unwrap_or(letters.len()).min(MAX_DIGITS);
                let value = i128::from(letters_value(letters))
                    + i128::from(step) * i128::try_from(index).unwrap_or(i128::MAX);
                let upper = letters.chars().all(|ch| ch.is_ascii_uppercase());
                letters_text(u128::try_from(value).unwrap_or(0), width, upper)
            }
            other => {
                let start = match other {
                    Some(CounterStart::Number(start)) => *start,
                    _ => defaults.start,
                };
                let digits = self.digits.unwrap_or(defaults.digits).min(MAX_DIGITS);
                format!("{:0digits$}", value_at(start, step, index))
            }
        }
    }

    /// The numeric value (for the `counter` variable of expressions).
    pub(crate) fn numeric(defaults: &RenameCounter, index: usize) -> i64 {
        defaults.value(index)
    }
}

fn split_digits(text: &str) -> (&str, &str) {
    let end = text
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(text.len());
    text.split_at(end)
}

fn letters_value(letters: &str) -> u64 {
    letters.chars().fold(0_u64, |value, ch| {
        value * 26 + u64::from(ch.to_ascii_lowercase()) - u64::from(b'a')
    })
}

fn letters_text(mut value: u128, width: usize, upper: bool) -> String {
    let base = if upper { b'A' } else { b'a' };
    let mut letters = Vec::new();
    while value > 0 {
        // `value % 26` is below 26.
        letters.push(base + u8::try_from(value % 26).unwrap_or(0));
        value /= 26;
    }
    while letters.len() < width {
        letters.push(base);
    }
    letters.reverse();
    String::from_utf8(letters).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> RenameCounter {
        RenameCounter::default()
    }

    fn render(spec: &str, index: usize) -> String {
        CounterRef::parse(spec)
            .unwrap_or_else(|| panic!("{spec} should parse"))
            .render(&defaults(), index)
    }

    #[test]
    fn defined_counter_pads_and_steps() {
        assert_eq!(render("", 0), "001");
        assert_eq!(render("", 9), "010");
        let negative = RenameCounter {
            start: 10,
            step: -3,
            digits: 2,
        };
        assert_eq!(CounterRef::default().render(&negative, 2), "04");
        assert_eq!(CounterRef::default().render(&negative, 4), "-2");
    }

    #[test]
    fn inline_parts_override_the_defined_counter() {
        assert_eq!(render("10+5:3", 2), "020");
        assert_eq!(render("10", 1), "011");
        assert_eq!(render("+5", 2), "011");
        assert_eq!(render(":5", 0), "00001");
        assert_eq!(render("7-2:1", 3), "1");
        assert_eq!(render("0:0", 0), "0");
    }

    #[test]
    fn alphabetic_counters_carry_and_grow() {
        assert_eq!(render("aa+1", 0), "aa");
        assert_eq!(render("aa+1", 25), "az");
        assert_eq!(render("aa+1", 26), "ba");
        assert_eq!(render("zz", 1), "baa");
        assert_eq!(render("a", 0), "a");
        assert_eq!(render("y", 2), "ba");
        assert_eq!(render("AA+2", 13), "BA");
        assert_eq!(render("aa:4", 1), "aaab");
        assert_eq!(render("c-1", 5), "a");
    }

    #[test]
    fn malformed_counters_are_rejected() {
        for bad in [
            "+",
            "1+",
            "1:x",
            "1:",
            "1x",
            "a+b",
            "9999999999999999999999",
            "abcdefghijklmn",
        ] {
            assert!(CounterRef::parse(bad).is_none(), "{bad}");
        }
    }
}
