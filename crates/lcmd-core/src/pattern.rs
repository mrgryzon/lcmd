//! User-facing name patterns: a glob or a regular expression, with a case
//! option, compiled to a [`Mask`]. Also the saved (named) patterns kept in the
//! configuration and the most-recently-used pattern list kept in the session.

use serde::{Deserialize, Serialize};

use crate::Mask;
use crate::i18n::gettext;

/// How many recently used patterns are remembered.
pub const RECENT_PATTERN_LIMIT: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternKind {
    /// `*`, `?`, `[abc]`; `;` separates several masks and `|mask` excludes.
    #[default]
    Glob,
    /// One regular expression matched anywhere in the file name.
    Regex,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pattern {
    pub kind: PatternKind,
    pub text: String,
    pub case_sensitive: bool,
}

impl Default for Pattern {
    fn default() -> Self {
        Self {
            kind: PatternKind::Glob,
            text: String::new(),
            case_sensitive: true,
        }
    }
}

impl Pattern {
    pub fn glob(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    pub fn regex(text: impl Into<String>) -> Self {
        Self {
            kind: PatternKind::Regex,
            text: text.into(),
            ..Self::default()
        }
    }

    /// The mask source this pattern compiles from; round-trips through
    /// [`Pattern::from_mask_source`].
    pub fn mask_source(&self) -> String {
        let case = if self.case_sensitive { "" } else { "(?i)" };
        match self.kind {
            PatternKind::Glob => format!("{case}{}", self.text),
            PatternKind::Regex => format!("{case}regex:{}", self.text),
        }
    }

    /// Reads a mask source (as stored in sessions) back into a pattern.
    pub fn from_mask_source(source: &str) -> Self {
        let (case_sensitive, body) = match source.strip_prefix("(?i)") {
            Some(rest) => (false, rest),
            None => (true, source),
        };
        match body.strip_prefix("regex:") {
            Some(text) => Self {
                kind: PatternKind::Regex,
                text: text.to_owned(),
                case_sensitive,
            },
            None => Self {
                kind: PatternKind::Glob,
                text: body.to_owned(),
                case_sensitive,
            },
        }
    }

    /// Compiles the pattern. An invalid regular expression is an error with a
    /// one-line message fit for showing next to the entry.
    pub fn compile(&self) -> Result<Mask, PatternError> {
        Mask::parse(&self.mask_source()).map_err(|error| PatternError::from_regex(&error))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PatternError(String);

/// The one-line reason of a regular-expression compile error.
pub(crate) fn short_regex_error(error: &regex::Error) -> String {
    let text = error.to_string();
    text.lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("error:").map(str::trim))
        .map_or_else(
            || {
                text.lines()
                    .next()
                    .map_or_else(|| gettext("invalid regular expression"), str::to_owned)
            },
            str::to_owned,
        )
}

impl PatternError {
    fn from_regex(error: &regex::Error) -> Self {
        Self(short_regex_error(error))
    }
}

/// A named pattern in `[[patterns.saved]]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedPattern {
    pub name: String,
    pub kind: PatternKind,
    pub text: String,
    pub case_sensitive: bool,
}

impl Default for SavedPattern {
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: PatternKind::Glob,
            text: String::new(),
            case_sensitive: true,
        }
    }
}

impl SavedPattern {
    pub fn new(name: &str, pattern: &Pattern) -> Self {
        Self {
            name: name.to_owned(),
            kind: pattern.kind,
            text: pattern.text.clone(),
            case_sensitive: pattern.case_sensitive,
        }
    }

    pub fn pattern(&self) -> Pattern {
        Pattern {
            kind: self.kind,
            text: self.text.clone(),
            case_sensitive: self.case_sensitive,
        }
    }
}

/// The `[patterns]` configuration table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PatternsConfig {
    pub saved: Vec<SavedPattern>,
}

impl Default for PatternsConfig {
    fn default() -> Self {
        let glob = |name: &str, text: &str| SavedPattern {
            name: name.to_owned(),
            kind: PatternKind::Glob,
            text: text.to_owned(),
            case_sensitive: false,
        };
        Self {
            saved: vec![
                glob(
                    "Images",
                    "*.png;*.jpg;*.jpeg;*.gif;*.webp;*.avif;*.jxl;*.heic;*.heif;*.bmp;*.tif;*.tiff;*.ico;*.svg;*.svgz",
                ),
                glob("Archives", "*.zip;*.tar;*.tar.*;*.tgz;*.7z;*.rar"),
                glob("Source code", "*.rs;*.c;*.h;*.cpp;*.py;*.js;*.ts;*.go"),
                glob("Documents", "*.pdf;*.odt;*.doc;*.docx;*.txt;*.md"),
            ],
        }
    }
}

/// Moves `pattern` to the front of the most-recently-used list, dropping an
/// equal earlier entry and anything beyond `limit`. Empty text is not recorded.
pub fn push_recent(recents: &mut Vec<Pattern>, pattern: Pattern, limit: usize) {
    if pattern.text.trim().is_empty() {
        return;
    }
    recents.retain(|old| *old != pattern);
    recents.insert(0, pattern);
    recents.truncate(limit);
}

/// Appends `pattern` unless an equal or empty one is present or `limit` is reached.
pub fn push_recent_last(recents: &mut Vec<Pattern>, pattern: Pattern, limit: usize) {
    if !pattern.text.trim().is_empty() && recents.len() < limit && !recents.contains(&pattern) {
        recents.push(pattern);
    }
}

/// Removes the entry at `index`; returns whether there was one.
pub fn remove_recent(recents: &mut Vec<Pattern>, index: usize) -> bool {
    if index < recents.len() {
        recents.remove(index);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &Pattern, name: &str) -> bool {
        pattern.compile().unwrap().matches(name)
    }

    #[test]
    fn glob_mode_keeps_star_question_and_multi_masks() {
        let pattern = Pattern::glob("*.txt;*.md;|draft*");
        assert!(matches(&pattern, "a.txt"));
        assert!(matches(&pattern, "a.md"));
        assert!(!matches(&pattern, "a.rs"));
        assert!(!matches(&pattern, "draft.txt"));
        assert!(matches(&Pattern::glob("f??.rs"), "foo.rs"));
        assert!(!matches(&Pattern::glob("f??.rs"), "fo.rs"));
        assert!(matches(&Pattern::glob(""), "anything"));
    }

    #[test]
    fn glob_character_classes() {
        let pattern = Pattern::glob("file[0-9].txt");
        assert!(matches(&pattern, "file7.txt"));
        assert!(!matches(&pattern, "filex.txt"));
        assert!(matches(&Pattern::glob("[abc]*"), "bob"));
        assert!(!matches(&Pattern::glob("[!abc]*"), "bob"));
        assert!(matches(&Pattern::glob("[!abc]*"), "xob"));
        // An unclosed bracket and a leading `]` are literal.
        assert!(matches(&Pattern::glob("[draft"), "[draft"));
        assert!(matches(&Pattern::glob("[]]"), "]"));
    }

    #[test]
    fn regex_mode_matches_the_whole_text_including_semicolons() {
        let pattern = Pattern::regex(r"^file[0-9]+\.txt$");
        assert!(matches(&pattern, "file12.txt"));
        assert!(!matches(&pattern, "file.txt"));
        assert!(!matches(&pattern, "xfile1.txt"));
        assert!(matches(&Pattern::regex("a;b"), "a;b"));
        assert!(matches(&Pattern::regex("a|b"), "b"));
        assert!(matches(&Pattern::regex(""), "anything"));
    }

    #[test]
    fn case_option_applies_to_glob_and_regex() {
        let mut glob = Pattern::glob("*.JPG");
        assert!(!matches(&glob, "a.jpg"));
        glob.case_sensitive = false;
        assert!(matches(&glob, "a.jpg"));
        let class = Pattern {
            case_sensitive: false,
            ..Pattern::glob("[A-C]x")
        };
        assert!(matches(&class, "bx"));
        let mut regex = Pattern::regex("^readme");
        assert!(!matches(&regex, "README"));
        regex.case_sensitive = false;
        assert!(matches(&regex, "README"));
    }

    #[test]
    fn invalid_regex_is_a_short_error() {
        let error = Pattern::regex("a(").compile().unwrap_err();
        assert!(error.to_string().len() > 3);
        assert!(!error.to_string().contains('\n'));
        assert!(Pattern::regex("[z-a]").compile().is_err());
        // Valid as a glob.
        assert!(Pattern::glob("a(").compile().is_ok());
    }

    #[test]
    fn mask_source_round_trips() {
        for pattern in [
            Pattern::glob("*.txt"),
            Pattern::regex("^a;b$"),
            Pattern {
                case_sensitive: false,
                ..Pattern::glob("*.JPG")
            },
            Pattern {
                case_sensitive: false,
                ..Pattern::regex("x+")
            },
        ] {
            let source = pattern.mask_source();
            assert_eq!(Pattern::from_mask_source(&source), pattern, "{source}");
            assert_eq!(pattern.compile().unwrap().pattern(), source);
        }
    }

    #[test]
    fn recents_are_deduplicated_capped_and_removable() {
        let mut recents = Vec::new();
        push_recent(&mut recents, Pattern::glob("a"), 3);
        push_recent(&mut recents, Pattern::glob("b"), 3);
        push_recent(&mut recents, Pattern::glob("a"), 3);
        assert_eq!(texts(&recents), ["a", "b"]);
        // Same text with another kind is a different pattern.
        push_recent(&mut recents, Pattern::regex("a"), 3);
        push_recent(&mut recents, Pattern::glob("c"), 3);
        assert_eq!(texts(&recents), ["c", "a", "a"]);
        assert_eq!(recents[1].kind, PatternKind::Regex);
        push_recent(&mut recents, Pattern::glob("  "), 3);
        assert_eq!(recents.len(), 3);
        assert!(remove_recent(&mut recents, 1));
        assert!(!remove_recent(&mut recents, 5));
        assert_eq!(texts(&recents), ["c", "a"]);
    }

    fn texts(recents: &[Pattern]) -> Vec<&str> {
        recents.iter().map(|p| p.text.as_str()).collect()
    }

    #[test]
    fn default_saved_patterns_compile() {
        let defaults = PatternsConfig::default();
        assert_eq!(defaults.saved.len(), 4);
        for saved in &defaults.saved {
            assert!(saved.pattern().compile().is_ok(), "{}", saved.name);
        }
        let images = &defaults.saved[0].pattern().compile().unwrap();
        assert!(images.matches("PHOTO.PNG"));
    }
}
