//! A path as other programs put it on the clipboard: in quotes (Windows
//! Explorer's "Copy as path", shells and file managers), possibly with a
//! newline or spaces around it.
//!
//! Pure string handling. A name may really contain any of these characters,
//! so the caller looks for the text as typed first and uses [`unquoted`] only
//! when nothing has that name.

/// `text` without surrounding whitespace and one pair of surrounding quotes;
/// `None` when that changes nothing or leaves nothing.
///
/// Inside double quotes everything is literal (Windows paths have
/// backslashes). Inside single quotes the shell spelling of a quote, `'\''`,
/// stands for `'`.
#[must_use]
pub fn unquoted(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let inside = |quote| trimmed.strip_prefix(quote)?.strip_suffix(quote);
    let path = if let Some(path) = inside('"') {
        path.to_owned()
    } else if let Some(path) = inside('\'') {
        path.replace(r"'\''", "'")
    } else {
        trimmed.to_owned()
    };
    (!path.is_empty() && path != text).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::unquoted;
    use crate::platform::winpath::normalize;

    fn check(text: &str, expected: Option<&str>) {
        assert_eq!(unquoted(text).as_deref(), expected, "{text:?}");
    }

    #[test]
    fn quotes_and_surrounding_whitespace_are_removed() {
        check(r#""/a b/c.txt""#, Some("/a b/c.txt"));
        check("'/a b/c.txt'", Some("/a b/c.txt"));
        check("  \"/a\"\r\n", Some("/a"));
        check("/a/c.txt\n", Some("/a/c.txt"));
        check("\t~/x ", Some("~/x"));
        check(r"'/it'\''s here'", Some("/it's here"));
        check(r#""/it's""#, Some("/it's"));
    }

    #[test]
    fn explorer_copy_as_path_gives_a_windows_path() {
        let path = unquoted("\"C:\\a b\\c.txt\"\r\n").unwrap();
        assert_eq!(path, r"C:\a b\c.txt");
        assert_eq!(normalize(&path), r"C:\a b\c.txt");
        let share = unquoted(r#""\\server\share\a b.txt""#).unwrap();
        assert_eq!(share, r"\\server\share\a b.txt");
    }

    #[test]
    fn other_text_is_left_alone() {
        for text in [
            "", "   ", "\"", "'", "\"\"", "''", "/a b", "\"/a", "/a\"", "\"/a'", "/it's",
        ] {
            check(text, None);
        }
        // Only one pair.
        check(r#"""/a"""#, Some(r#""/a""#));
    }
}
