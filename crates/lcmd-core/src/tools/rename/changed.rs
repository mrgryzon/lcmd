//! Which part of a new name differs from the old one, for the preview.

use std::ops::Range;

/// The bytes of `new` that differ from `old`: what remains after the common
/// start and the common end. Both are compared by words (runs of letters, runs
/// of digits and single other characters), so that a mark never starts or ends
/// inside a number or a word. When the new name only lost characters nothing of
/// it is new, so all of it is returned; equal names give an empty range.
pub fn changed_span(old: &str, new: &str) -> Range<usize> {
    if old == new {
        return 0..0;
    }
    let (old, new_words) = (words(old), words(new));
    let start = old
        .iter()
        .zip(&new_words)
        .take_while(|(a, b)| a == b)
        .count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new_words[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let length = |words: &[&str]| words.iter().map(|word| word.len()).sum::<usize>();
    let range =
        length(&new_words[..start])..new.len() - length(&new_words[new_words.len() - end..]);
    if range.is_empty() {
        0..new.len()
    } else {
        range
    }
}

fn words(text: &str) -> Vec<&str> {
    let kind = |c: char| {
        if c.is_alphabetic() {
            1
        } else if c.is_numeric() {
            2
        } else {
            0
        }
    };
    let mut words = Vec::new();
    let mut start = 0;
    let mut previous = None;
    for (at, c) in text.char_indices() {
        let kind = kind(c);
        if previous.is_some_and(|previous| previous != kind || kind == 0) {
            words.push(&text[start..at]);
            start = at;
        }
        previous = Some(kind);
    }
    if start < text.len() {
        words.push(&text[start..]);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::changed_span;

    #[test]
    fn only_the_differing_part_is_marked() {
        for (old, new, marked) in [
            ("a.txt", "a.txt", ""),
            ("IMG_1.png", "Alps-001.png", "Alps-001"),
            ("a.txt", "a_1.txt", "_1"),
            ("żółw.txt", "żółć.txt", "żółć"),
            ("IMG_4201.png", "IMG_4202.png", "4202"),
            ("aaa", "aaaa", "aaaa"),
            // Only characters removed: the whole new name.
            ("photo_old.jpg", "photo.jpg", "photo.jpg"),
            ("a.txt", "a.txt.bak", ".bak"),
        ] {
            assert_eq!(&new[changed_span(old, new)], marked, "{old} -> {new}");
        }
    }

    proptest::proptest! {
        #[test]
        fn the_range_is_on_character_boundaries(old in ".{0,12}", new in ".{0,12}") {
            let range = changed_span(&old, &new);
            proptest::prop_assert!(new.get(range).is_some());
        }
    }
}
