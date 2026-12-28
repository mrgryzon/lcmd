//! What a job says about an item that failed, or about itself: the message,
//! and the plain sentence for it when lcmd knows one.

use std::fmt;
use std::ops::Deref;

use crate::VfsError;

/// The message of a failure. It reads as its technical text (`Deref` to
/// `str`); what the user is told first is [`Self::plain`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureText {
    text: String,
    sentence: Option<String>,
}

impl FailureText {
    /// The text of `error`, with its sentence ([`crate::plain_error`]).
    #[must_use]
    pub fn of(error: &VfsError) -> Self {
        Self::worded(error.to_string(), crate::plain_error::sentence(error))
    }

    /// The text of the system's `error`, met on a path.
    #[must_use]
    pub fn of_io(error: &std::io::Error) -> Self {
        Self::worded(error.to_string(), crate::plain_error::path_sentence(error))
    }

    /// `text`, for which `sentence` stands.
    pub(crate) fn worded(text: String, sentence: Option<String>) -> Self {
        let sentence = sentence.filter(|sentence| *sentence != text);
        Self { text, sentence }
    }

    /// What to say first: the sentence, else the text.
    #[must_use]
    pub fn plain(&self) -> &str {
        self.sentence.as_deref().unwrap_or(&self.text)
    }

    /// The technical text behind [`Self::plain`], when that is another one.
    #[must_use]
    pub fn technical(&self) -> Option<&str> {
        self.sentence.is_some().then_some(self.text.as_str())
    }

    /// The same failure with `tell` done to the text and the sentence, such as
    /// other paths put into them.
    #[must_use]
    pub(crate) fn retold(self, tell: impl Fn(String) -> String) -> Self {
        Self {
            text: tell(self.text),
            sentence: self.sentence.map(tell),
        }
    }

    /// The same failure inside a longer message: `wrap` gets the text, and the
    /// sentence without its full stop, as more may follow.
    #[must_use]
    pub fn map(&self, wrap: impl Fn(&str) -> String) -> Self {
        Self {
            text: wrap(&self.text),
            sentence: self
                .sentence
                .as_deref()
                .map(|sentence| wrap(without_stop(sentence))),
        }
    }
}

/// `sentence` without its full stop, to be continued.
#[must_use]
pub fn without_stop(sentence: &str) -> &str {
    sentence.trim_end_matches(['.', '\u{3002}'])
}

impl Deref for FailureText {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

impl From<String> for FailureText {
    fn from(text: String) -> Self {
        Self {
            text,
            sentence: None,
        }
    }
}

impl From<&str> for FailureText {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

impl fmt::Display for FailureText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl PartialEq<str> for FailureText {
    fn eq(&self, other: &str) -> bool {
        self.text == other
    }
}

impl PartialEq<&str> for FailureText {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

impl PartialEq<String> for FailureText {
    fn eq(&self, other: &String) -> bool {
        self.text == *other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_error_has_a_sentence_and_keeps_its_text() {
        let denied = FailureText::of(&VfsError::PermissionDenied("/a".into()));
        assert_eq!(denied.plain(), "You do not have permission to do this.");
        assert_eq!(denied.technical(), Some("permission denied: /a"));
        assert_eq!(denied, "permission denied: /a");

        let unknown = FailureText::of(&VfsError::Unsupported);
        assert_eq!(unknown.plain(), unknown.to_string());
        assert_eq!(unknown.technical(), None);
    }

    #[test]
    fn a_wrapped_failure_keeps_both() {
        let wrap = |error: &str| format!("Not restored ({error})");
        let wrapped = FailureText::of(&VfsError::NotFound("/a".into())).map(wrap);
        assert_eq!(
            wrapped.plain(),
            "Not restored (The file or folder was not found)"
        );
        assert!(wrapped.technical().unwrap().contains("/a"));
        let own = FailureText::from("because").map(wrap);
        assert_eq!(
            (own.plain(), own.technical()),
            ("Not restored (because)", None)
        );
    }
}
