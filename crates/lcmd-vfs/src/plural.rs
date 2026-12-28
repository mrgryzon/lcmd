//! Choosing between a singular and a plural wording by count.
//!
//! The variants are whole phrases or sentences ("1 item copied" and
//! "{n} items copied"), never a noun with an appended `s`: languages differ in
//! how many forms they need and where the number goes. A template may contain
//! `{n}`, which is replaced by the count. These are `ngettext` with the
//! arguments in the same order (message for one, message for other, count), so
//! the messages are translated, with the plural rules of each language, once
//! the application has registered a translator (see [`crate::i18n`]).

/// Returns `one` for a count of 1 and `other` for every other count, with each
/// `{n}` replaced by the count.
#[must_use]
pub fn plural(count: u64, one: &str, other: &str) -> String {
    crate::i18n::ngettext(one, other, count)
}

/// [`plural`] for a length or other `usize` count.
#[must_use]
pub fn plural_len(count: usize, one: &str, other: &str) -> String {
    plural(u64::try_from(count).unwrap_or(u64::MAX), one, other)
}

#[cfg(test)]
mod tests {
    use super::{plural, plural_len};

    #[test]
    fn one_uses_the_singular_sentence() {
        assert_eq!(
            plural(1, "1 item copied", "{n} items copied"),
            "1 item copied"
        );
    }

    #[test]
    fn zero_and_many_use_the_plural_sentence() {
        assert_eq!(plural(0, "1 item", "{n} items"), "0 items");
        assert_eq!(plural(2, "1 item", "{n} items"), "2 items");
        assert_eq!(plural(1_000_000, "1 item", "{n} items"), "1000000 items");
    }

    #[test]
    fn the_number_may_appear_anywhere_or_repeatedly() {
        assert_eq!(
            plural(3, "One of 1", "{n} of {n}, in {n} steps"),
            "3 of 3, in 3 steps"
        );
        assert_eq!(plural(1, "Only one", "All {n}"), "Only one");
    }

    #[test]
    fn lengths_convert_like_counts() {
        assert_eq!(plural_len(1, "{n} file", "{n} files"), "1 file");
        assert_eq!(plural_len(7, "{n} file", "{n} files"), "7 files");
    }
}
