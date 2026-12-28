//! Search and replace on the names produced by the masks.
//!
//! Plain mode (`regex: false`): `?` matches one character and `*` any number
//! (including none); every other character is literal. Several pairs are separated
//! by `|` (`ä|ö|ü` → `ae|oe|ue`): the pairs are applied one after the other, each to
//! the result of the previous. With fewer replacements than searches the missing
//! ones are empty, except that a single replacement without `|` serves for every
//! search; extra replacements are ignored. Empty searches are skipped, empty matches
//! (`*` on an empty name) never replace anything, and the replacement is literal
//! text.
//!
//! `RegEx` mode: `search` is one regular expression (`|` is alternation) and the
//! replacement may use `$1`, `${1}` and `${name}` (write `$$` for a dollar sign;
//! `$1a` means the group named `1a`, use `${1}a`).
//!
//! Matching ignores case unless `case_sensitive`. In "Subst." mode the whole name
//! becomes the replacement (with the match's groups in `RegEx` mode) when the search
//! matches; an empty search always matches and pairs are tried in order, the first
//! that matches wins.

use regex::Regex;

use crate::i18n::{Fill, gettext};
use thiserror::Error;

/// One search-and-replace rule of a rename step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchReplace {
    pub search: String,
    pub replace: String,
    pub regex: bool,
    pub case_sensitive: bool,
}

impl Default for SearchReplace {
    /// An empty, plain, case-insensitive rule.
    fn default() -> Self {
        Self {
            search: String::new(),
            replace: String::new(),
            regex: false,
            case_sensitive: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum SearchError {
    #[error("{}", self.text())]
    InvalidRegex(String),
}

impl SearchError {
    fn text(&self) -> String {
        match self {
            // Translators: {error} is the regular expression engine's explanation (English).
            Self::InvalidRegex(error) => {
                gettext("invalid search regular expression: {error}").fill(&[("error", error)])
            }
        }
    }
}

/// A `$…` of a replacement that names a group the search does not have: it is
/// replaced with nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingGroup {
    /// As written: `$1_old`, `${year}`.
    pub reference: String,
    /// The name it stands for: `1_old`, `year`.
    pub name: String,
    /// The group that was probably meant, and how to write the reference for it
    /// (`1` and `${1}_old`).
    pub meant: Option<(String, String)>,
}

/// The references of a replacement, as the `regex` crate reads it: what is
/// written, the name and whether it is in braces.
fn references(replace: &str) -> Vec<(&str, &str, bool)> {
    let mut found = Vec::new();
    let mut rest = replace;
    while let Some(start) = rest.find('$') {
        rest = &rest[start..];
        let after = &rest[1..];
        let (length, name, braced) = if after.starts_with('$') {
            // `$$` is a dollar sign.
            rest = &rest[2..];
            continue;
        } else if let Some(inner) = after.strip_prefix('{') {
            match inner.find('}') {
                Some(end) => (end + 3, &inner[..end], true),
                None => (1, "", true),
            }
        } else {
            let end = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            (end + 1, &after[..end], false)
        };
        if length > 1 && (braced || !name.is_empty()) {
            found.push((&rest[..length], name, braced));
        }
        rest = &rest[length..];
    }
    found
}

impl SearchReplace {
    /// The references of the replacement to groups the search does not have.
    /// Empty without the regular expression mode, or while the search is empty
    /// or invalid (that is an error of its own).
    pub fn missing_groups(&self) -> Vec<MissingGroup> {
        if !self.regex || self.search.is_empty() || !self.replace.contains('$') {
            return Vec::new();
        }
        let Ok(pattern) = Regex::new(&self.search) else {
            return Vec::new();
        };
        let numbers = pattern.captures_len();
        let exists = |name: &str| match name.parse::<usize>() {
            Ok(number) => number < numbers,
            Err(_) => pattern.capture_names().flatten().any(|known| known == name),
        };
        references(&self.replace)
            .into_iter()
            .filter(|(_, name, _)| !exists(name))
            .map(|(reference, name, braced)| {
                // The longest start of the name that is a group: `1` of
                // `1_old`, `year` of `year_old`.
                let meant = (!braced)
                    .then(|| {
                        (1..name.len())
                            .rev()
                            .map(|end| name.split_at(end))
                            .find(|(group, after)| {
                                let digits = group.bytes().all(|byte| byte.is_ascii_digit());
                                // Not `1` of `12x`: the number goes on.
                                exists(group)
                                    && !(digits && after.starts_with(|c: char| c.is_ascii_digit()))
                            })
                            .map(|(group, after)| {
                                (group.to_owned(), format!("${{{group}}}{after}"))
                            })
                    })
                    .flatten();
                MissingGroup {
                    reference: reference.to_owned(),
                    name: name.to_owned(),
                    meant,
                }
            })
            .collect()
    }
}

#[derive(Clone, Debug)]
struct Pair {
    pattern: Option<Regex>,
    replace: String,
}

/// A compiled [`SearchReplace`].
#[derive(Clone, Debug)]
pub(crate) struct CompiledSearch {
    pairs: Vec<Pair>,
    regex: bool,
    substitute: bool,
    first_only: bool,
}

fn wildcard_regex(search: &str, case_sensitive: bool) -> Result<Regex, SearchError> {
    let mut pattern = String::from(if case_sensitive { "(?s)" } else { "(?si)" });
    for ch in search.chars() {
        match ch {
            '*' => pattern.push_str(".*"),
            '?' => pattern.push('.'),
            other => pattern.push_str(&regex::escape(other.encode_utf8(&mut [0; 4]))),
        }
    }
    Regex::new(&pattern).map_err(|error| SearchError::InvalidRegex(error.to_string()))
}

impl SearchReplace {
    pub(crate) fn compile(
        &self,
        substitute: bool,
        first_only: bool,
    ) -> Result<CompiledSearch, SearchError> {
        let mut pairs = Vec::new();
        if self.regex {
            let pattern = if self.search.is_empty() {
                None
            } else {
                let flags = if self.case_sensitive { "" } else { "(?i)" };
                Some(
                    Regex::new(&format!("{flags}{}", self.search))
                        .map_err(|error| SearchError::InvalidRegex(error.to_string()))?,
                )
            };
            pairs.push(Pair {
                pattern,
                replace: self.replace.clone(),
            });
        } else {
            let searches = self.search.split('|').collect::<Vec<_>>();
            let replacements = self.replace.split('|').collect::<Vec<_>>();
            for (index, search) in searches.iter().enumerate() {
                let replace = if replacements.len() == 1 {
                    replacements[0]
                } else {
                    replacements.get(index).copied().unwrap_or("")
                };
                // An empty search matches everything in Subst. mode and is skipped
                // otherwise; the single empty search of an empty field is the same.
                let pattern = if search.is_empty() {
                    None
                } else {
                    Some(wildcard_regex(search, self.case_sensitive)?)
                };
                if pattern.is_some() || substitute {
                    pairs.push(Pair {
                        pattern,
                        replace: replace.to_owned(),
                    });
                }
            }
        }
        Ok(CompiledSearch {
            pairs,
            regex: self.regex,
            substitute,
            first_only,
        })
    }
}

impl CompiledSearch {
    pub(crate) fn apply(&self, text: &str) -> String {
        if self.substitute {
            return self.substitute(text);
        }
        let mut current = text.to_owned();
        for pair in &self.pairs {
            let Some(pattern) = &pair.pattern else {
                continue;
            };
            current = if self.regex {
                if self.first_only {
                    pattern
                        .replace(&current, pair.replace.as_str())
                        .into_owned()
                } else {
                    pattern
                        .replace_all(&current, pair.replace.as_str())
                        .into_owned()
                }
            } else {
                replace_non_empty(pattern, &current, &pair.replace, self.first_only)
            };
        }
        current
    }

    fn substitute(&self, text: &str) -> String {
        for pair in &self.pairs {
            let Some(pattern) = &pair.pattern else {
                return pair.replace.clone();
            };
            if self.regex {
                if let Some(captures) = pattern.captures(text) {
                    let mut result = String::new();
                    captures.expand(&pair.replace, &mut result);
                    return result;
                }
            } else if pattern.find_iter(text).any(|found| !found.is_empty()) {
                return pair.replace.clone();
            }
        }
        text.to_owned()
    }
}

fn replace_non_empty(pattern: &Regex, text: &str, replacement: &str, first_only: bool) -> String {
    let mut result = String::with_capacity(text.len());
    let mut last = 0;
    let matches = pattern.find_iter(text).filter(|found| !found.is_empty());
    for found in matches.take(if first_only { 1 } else { usize::MAX }) {
        result.push_str(&text[last..found.start()]);
        result.push_str(replacement);
        last = found.end();
    }
    result.push_str(&text[last..]);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(search: &str, replace: &str, regex: bool, case_sensitive: bool) -> SearchReplace {
        SearchReplace {
            search: search.into(),
            replace: replace.into(),
            regex,
            case_sensitive,
        }
    }

    fn apply(rule: &SearchReplace, substitute: bool, text: &str) -> String {
        rule.compile(substitute, false)
            .expect("compiles")
            .apply(text)
    }

    fn plain(search: &str, replace: &str, text: &str) -> String {
        apply(&rule(search, replace, false, false), false, text)
    }

    #[test]
    fn plain_search_is_case_insensitive_by_default() {
        assert_eq!(plain("old", "new", "Old OLD old"), "new new new");
        let sensitive = rule("old", "new", false, true);
        assert_eq!(apply(&sensitive, false, "Old old"), "Old new");
        assert_eq!(plain("x", "y", "abc"), "abc");
        assert_eq!(plain("", "y", "abc"), "abc");
    }

    #[test]
    fn plain_replacement_is_literal() {
        assert_eq!(plain("a", "$1${x}", "banana"), "b$1${x}n$1${x}n$1${x}");
        assert_eq!(plain(".", "-", "a.b"), "a-b");
        assert_eq!(plain("(", "[", "f(x)"), "f[x)");
    }

    #[test]
    fn wildcards_match_runs_and_single_characters() {
        assert_eq!(plain("img_*_", "", "img_2023_x"), "x");
        assert_eq!(plain("a?c", "-", "abc axc ac"), "- - ac");
        assert_eq!(plain("*", "x", "abc"), "x");
        assert_eq!(plain("*", "x", ""), "");
        assert_eq!(plain("a*", "", "abc"), "");
        assert_eq!(plain("?", "", "ab"), "");
        assert_eq!(plain("ö*", "oe", "Öl"), "oe");
    }

    #[test]
    fn pairs_are_separated_by_a_bar() {
        assert_eq!(plain("ä|ö|ü", "ae|oe|ue", "Bär öl Tür"), "Baer oel Tuer");
        // One replacement serves for all searches.
        assert_eq!(plain("a|b", "-", "aabbc"), "----c");
        // Missing replacements are empty; extra ones are ignored.
        assert_eq!(plain("a|b|c", "1|2", "abcabc"), "1212");
        assert_eq!(plain("a", "1|2", "aa"), "11");
        // Pairs apply one after the other.
        assert_eq!(plain("a|b", "b|c", "a"), "c");
        assert_eq!(plain("a||b", "1|2|3", "ab"), "13");
    }

    #[test]
    fn regex_mode_uses_groups_and_flags() {
        let swap = rule(r"(\w+)-(\w+)", "$2-$1", true, true);
        assert_eq!(apply(&swap, false, "one-two"), "two-one");
        let named = rule(r"(?P<y>\d{4})-(?P<m>\d\d)", "${m}.${y}", true, true);
        assert_eq!(apply(&named, false, "2024-05"), "05.2024");
        let insensitive = rule("abc", "x", true, false);
        assert_eq!(apply(&insensitive, false, "ABC abc"), "x x");
        let sensitive = rule("abc", "x", true, true);
        assert_eq!(apply(&sensitive, false, "ABC abc"), "ABC x");
        let alternation = rule("a|b", "-", true, true);
        assert_eq!(apply(&alternation, false, "abc"), "--c");
        let dollar = rule("a", "$$", true, true);
        assert_eq!(apply(&dollar, false, "a"), "$");
        assert_eq!(apply(&rule("", "x", true, true), false, "a"), "a");
    }

    #[test]
    fn first_only_replaces_one_match_per_search() {
        let first = |rule: &SearchReplace, text: &str| {
            rule.compile(false, true).expect("compiles").apply(text)
        };
        assert_eq!(first(&rule("a", "-", false, false), "banana"), "b-nana");
        assert_eq!(first(&rule("a?", "-", false, false), "banana"), "b-ana");
        assert_eq!(first(&rule("*", "x", false, false), "abc"), "x");
        assert_eq!(
            first(&rule("(a)", "<$1>", true, true), "banana"),
            "b<a>nana"
        );
        // Every search of a pair list changes its own first match.
        assert_eq!(first(&rule("a|n", "1|2", false, false), "banana"), "b12ana");
        assert_eq!(first(&rule("z", "-", false, false), "abc"), "abc");
    }

    #[test]
    fn invalid_regex_is_a_typed_error() {
        let error = rule("[", "", true, true)
            .compile(false, false)
            .expect_err("invalid");
        assert!(matches!(error, SearchError::InvalidRegex(_)));
        assert!(error.to_string().contains("regular expression"));
    }

    #[test]
    fn references_to_missing_groups_are_found() {
        let missing = |search: &str, replace: &str| {
            rule(search, replace, true, false)
                .missing_groups()
                .into_iter()
                .map(|group| (group.reference, group.meant.map(|(_, write)| write)))
                .collect::<Vec<_>>()
        };
        let pair =
            |reference: &str, write: Option<&str>| (reference.to_owned(), write.map(str::to_owned));
        assert_eq!(missing("(a)", "$1_old"), [pair("$1_old", Some("${1}_old"))]);
        assert_eq!(missing("(a)", "x$1a-"), [pair("$1a", Some("${1}a"))]);
        assert_eq!(
            missing(r"(?P<year>\d+)", "$year_x"),
            [pair("$year_x", Some("${year}_x"))]
        );
        assert_eq!(missing("(a)", "$2"), [pair("$2", None)]);
        assert_eq!(
            missing("a", "$1 ${x}"),
            [pair("$1", None), pair("${x}", None)]
        );
        assert_eq!(missing("(a)", "$12"), [pair("$12", None)]);
        // Every group there is, a dollar sign, and a `$` that names nothing.
        let none = Vec::new();
        assert_eq!(missing("(a)", "$0 $1 ${1}_old $$2_x $ ${ $-"), none);
        assert_eq!(missing(r"(?P<y>a)", "$y ${y}1"), none);
        // The replacement is literal or unused: nothing to say.
        assert_eq!(missing("", "$1_old"), none);
        assert_eq!(missing("(", "$1_old"), none);
        assert_eq!(
            rule("a", "$1_old", false, false).missing_groups(),
            Vec::new()
        );
    }

    #[test]
    fn substitute_replaces_the_whole_name() {
        assert_eq!(apply(&rule("b", "new", false, false), true, "abc"), "new");
        assert_eq!(apply(&rule("z", "new", false, false), true, "abc"), "abc");
        assert_eq!(apply(&rule("", "new", false, false), true, "abc"), "new");
        assert_eq!(apply(&rule("B*", "new", false, false), true, "abc"), "new");
        assert_eq!(apply(&rule("x|b", "1|2", false, false), true, "abc"), "2");
        let groups = rule(r"^(\d+)_(\w+)$", "$2 #$1", true, true);
        assert_eq!(apply(&groups, true, "12_name"), "name #12");
        assert_eq!(apply(&groups, true, "other"), "other");
        assert_eq!(apply(&rule("", "all", true, true), true, "abc"), "all");
    }
}
