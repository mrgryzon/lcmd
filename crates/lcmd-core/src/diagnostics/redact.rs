//! Keeps personal details out of diagnostic text.

use std::borrow::Cow;

/// Replaces the home directory in `text` with `~`, in the forms a path takes
/// on the platform (with `/` and, on Windows, `\`), and makes the text one
/// line of at most [`MAX_LINE_CHARS`] characters. `home` is the path as the
/// system gives it; an empty or one-character home (`/`) is not replaced.
pub fn redact(text: &str, home: &str) -> String {
    let mut text: Cow<'_, str> = Cow::Borrowed(text);
    let home = home.trim_end_matches(['/', '\\']);
    if home.len() > 1 {
        let forward = home.replace('\\', "/");
        let backward = home.replace('/', "\\");
        let mut forms = vec![home.to_owned()];
        for form in [forward, backward] {
            if !forms.contains(&form) {
                forms.push(form);
            }
        }
        for form in forms {
            if text.contains(&form) {
                text = Cow::Owned(replace_path(&text, &form));
            }
        }
    }
    one_line(&hide_credentials(&text))
}

/// The message of Rust's panic about a wrong cut of a string quotes the
/// string, which may be the text of a file: what is between the first and the
/// last backtick of such a message is left out.
pub fn hide_quoted_text(message: &str) -> Cow<'_, str> {
    let cut = ["byte index", "when slicing", "char boundary"]
        .iter()
        .any(|words| message.contains(words));
    match (message.find('`'), message.rfind('`')) {
        (Some(first), Some(last)) if cut && last > first => {
            Cow::Owned(format!("{}…{}", &message[..=first], &message[last..]))
        }
        _ => Cow::Borrowed(message),
    }
}

/// `scheme://user:password@host` and `scheme://user@host` become
/// `scheme://***@host`.
pub fn hide_credentials(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("://") {
        let (before, after) = rest.split_at(index + 3);
        result.push_str(before);
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '"' | '\'' | '<' | '>'))
            .unwrap_or(after.len());
        match after[..end].rfind('@') {
            Some(at) => {
                result.push_str("***");
                rest = &after[at..];
            }
            None => rest = after,
        }
    }
    result.push_str(rest);
    result
}

/// Replaces `home` only where it is a whole path prefix: followed by a
/// separator or the end, not by more name (`/home/ann` inside `/home/anna`).
fn replace_path(text: &str, home: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find(home) {
        let after = &rest[index + home.len()..];
        let whole = after
            .chars()
            .next()
            .is_none_or(|next| !(next.is_alphanumeric() || matches!(next, '_' | '-' | '.')));
        result.push_str(&rest[..index]);
        result.push_str(if whole { "~" } else { home });
        rest = after;
    }
    result.push_str(rest);
    result
}

/// The longest line the log holds; the rest of a longer text is cut off.
pub const MAX_LINE_CHARS: usize = 1000;

/// `text` on one line (line breaks and control characters become spaces),
/// cut to [`MAX_LINE_CHARS`].
pub fn one_line(text: &str) -> String {
    let mut line: String = text
        .chars()
        .take(MAX_LINE_CHARS)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if text.chars().nth(MAX_LINE_CHARS).is_some() {
        line.push('…');
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_home_directory_becomes_a_tilde() {
        assert_eq!(
            redact("Cannot open /home/ann/Documents/a.txt", "/home/ann"),
            "Cannot open ~/Documents/a.txt"
        );
        assert_eq!(redact("in /home/ann", "/home/ann"), "in ~");
        assert_eq!(redact("in /home/ann/", "/home/ann/"), "in ~/");
    }

    #[test]
    fn a_longer_name_that_starts_like_home_stays() {
        assert_eq!(
            redact("/home/anna/x and /home/ann/x", "/home/ann"),
            "/home/anna/x and ~/x"
        );
    }

    #[test]
    fn both_separators_are_found_for_a_windows_home() {
        let home = r"C:\Users\ann";
        assert_eq!(
            redact(r"C:\Users\ann\Desktop\a.txt and C:/Users/ann/b", home),
            r"~\Desktop\a.txt and ~/b"
        );
    }

    #[test]
    fn the_root_is_never_replaced() {
        assert_eq!(redact("/etc/hosts", "/"), "/etc/hosts");
        assert_eq!(redact("/etc/hosts", ""), "/etc/hosts");
    }

    #[test]
    fn credentials_of_addresses_are_hidden() {
        assert_eq!(
            hide_credentials("open sftp://ann:s3cret@host.example:22/x failed"),
            "open sftp://***@host.example:22/x failed"
        );
        assert_eq!(
            hide_credentials("smb://bob@nas/share"),
            "smb://***@nas/share"
        );
        assert_eq!(
            hide_credentials("a://u@h and b://x/y@z and file:///tmp"),
            "a://***@h and b://x/y@z and file:///tmp"
        );
        assert_eq!(
            redact("ftp://u:p@h/x in /home/ann/f", "/home/ann"),
            "ftp://***@h/x in ~/f"
        );
    }

    #[test]
    fn the_string_of_a_wrong_cut_is_left_out() {
        let message = "byte index 9 is out of bounds of `my secret\n`x`";
        assert_eq!(
            hide_quoted_text(message),
            "byte index 9 is out of bounds of `…`"
        );
        assert_eq!(hide_quoted_text("no `cut` here"), "no `cut` here");
    }

    #[test]
    fn text_becomes_one_bounded_line() {
        assert_eq!(redact("a\nb\tc\r", "/home/ann"), "a b c ");
        let long = "x".repeat(MAX_LINE_CHARS + 50);
        let line = redact(&long, "");
        assert_eq!(line.chars().count(), MAX_LINE_CHARS + 1);
        assert!(line.ends_with('…'));
    }
}
