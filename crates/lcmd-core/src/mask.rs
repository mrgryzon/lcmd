use regex::{Regex, RegexBuilder};

/// Marker that makes a whole mask case-insensitive, e.g. `(?i)*.JPG`.
const CASE_INSENSITIVE_PREFIX: &str = "(?i)";
/// Marker of a regular-expression part. The regex extends to the end of the
/// mask, so it may contain `;`.
const REGEX_PREFIX: &str = "regex:";

#[derive(Clone, Debug)]
pub struct Mask {
    include: Vec<Glob>,
    exclude: Vec<Glob>,
    regexes: Vec<Regex>,
    case_sensitive: bool,
    source: String,
}

impl Mask {
    /// Parses a mask: `;`-separated globs (`*`, `?`, `[abc]`, `[a-z]`, `[!x]`),
    /// `|glob` exclusions and a trailing `regex:<expression>`. A leading
    /// `(?i)` makes the whole mask case-insensitive. Matching is
    /// case-sensitive otherwise.
    pub fn parse(input: &str) -> Result<Self, regex::Error> {
        let (case_sensitive, body) = match input.strip_prefix(CASE_INSENSITIVE_PREFIX) {
            Some(rest) => (false, rest),
            None => (true, input),
        };
        let mut include = Vec::new();
        let mut exclude = Vec::new();
        let mut regexes = Vec::new();

        let mut rest = body;
        while !rest.is_empty() {
            let (part, tail) = if rest.trim_start().starts_with(REGEX_PREFIX) {
                (rest, "")
            } else {
                rest.split_once(';').unwrap_or((rest, ""))
            };
            rest = tail;
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if let Some(pattern) = part.strip_prefix(REGEX_PREFIX) {
                regexes.push(
                    RegexBuilder::new(pattern)
                        .case_insensitive(!case_sensitive)
                        .build()?,
                );
            } else if let Some(pattern) = part.strip_prefix('|') {
                exclude.push(Glob::new(pattern));
            } else {
                include.push(Glob::new(part));
            }
        }

        if include.is_empty() && exclude.is_empty() && regexes.is_empty() {
            include.push(Glob::new("*"));
        }
        Ok(Self {
            include,
            exclude,
            regexes,
            case_sensitive,
            source: input.to_owned(),
        })
    }

    /// The mask text; parsing it again yields an equivalent mask.
    pub fn pattern(&self) -> &str {
        &self.source
    }

    pub fn is_case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    /// Whether every name matches (the default mask): callers can skip matching.
    pub fn matches_everything(&self) -> bool {
        self.exclude.is_empty()
            && self.regexes.is_empty()
            && self.include.iter().any(|glob| glob.tokens == [Token::Star])
    }

    pub fn matches(&self, name: &str) -> bool {
        let fold = !self.case_sensitive;
        if self.exclude.iter().any(|glob| glob.matches(name, fold)) {
            return false;
        }
        if self.regexes.iter().any(|regex| regex.is_match(name)) {
            return true;
        }
        if !self.regexes.is_empty() {
            return false;
        }
        self.include.is_empty() || self.include.iter().any(|glob| glob.matches(name, fold))
    }
}

impl Default for Mask {
    fn default() -> Self {
        // The empty mask matches all names.
        Self {
            include: vec![Glob::new("*")],
            exclude: Vec::new(),
            regexes: Vec::new(),
            case_sensitive: true,
            source: "*".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Star,
    Any,
    Literal(char),
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

#[derive(Clone, Debug)]
struct Glob {
    tokens: Vec<Token>,
}

impl Glob {
    fn new(pattern: &str) -> Self {
        let chars: Vec<char> = pattern.chars().collect();
        let mut tokens = Vec::new();
        let mut index = 0;
        while index < chars.len() {
            match chars[index] {
                '*' => {
                    if tokens.last() != Some(&Token::Star) {
                        tokens.push(Token::Star);
                    }
                }
                '?' => tokens.push(Token::Any),
                '[' => {
                    if let Some((token, next)) = parse_class(&chars, index) {
                        tokens.push(token);
                        index = next;
                        continue;
                    }
                    tokens.push(Token::Literal('['));
                }
                other => tokens.push(Token::Literal(other)),
            }
            index += 1;
        }
        Self { tokens }
    }

    /// Matches without allocating: tokens and name are walked together, and a
    /// mismatch after a `*` retries with the star taking one more character.
    fn matches(&self, name: &str, fold: bool) -> bool {
        if self.tokens == [Token::Star] {
            return true;
        }
        let tokens = &self.tokens;
        let mut token_index = 0;
        let mut offset = 0;
        // The token after the last `*` and the offset it started matching at.
        let mut star: Option<(usize, usize)> = None;
        loop {
            let Some(character) = name[offset..].chars().next() else {
                return tokens[token_index..]
                    .iter()
                    .all(|token| *token == Token::Star);
            };
            match tokens.get(token_index) {
                Some(Token::Star) => {
                    star = Some((token_index + 1, offset));
                    token_index += 1;
                    continue;
                }
                Some(token) if token_matches(token, character, fold) => {
                    token_index += 1;
                    offset += character.len_utf8();
                    continue;
                }
                _ => {}
            }
            let Some((after_star, start)) = star else {
                return false;
            };
            let skipped = name[start..].chars().next().map_or(0, char::len_utf8);
            star = Some((after_star, start + skipped));
            token_index = after_star;
            offset = start + skipped;
        }
    }
}

/// Parses `[...]` starting at `start`; returns the class and the index after it.
fn parse_class(chars: &[char], start: usize) -> Option<(Token, usize)> {
    let mut index = start + 1;
    let negated = matches!(chars.get(index), Some('!' | '^'));
    if negated {
        index += 1;
    }
    let first = index;
    let mut ranges = Vec::new();
    loop {
        let &current = chars.get(index)?;
        if current == ']' && index > first {
            return Some((Token::Class { negated, ranges }, index + 1));
        }
        if chars.get(index + 1) == Some(&'-') && chars.get(index + 2).is_some_and(|end| *end != ']')
        {
            let end = chars[index + 2];
            ranges.push((current.min(end), current.max(end)));
            index += 3;
        } else {
            ranges.push((current, current));
            index += 1;
        }
    }
}

fn first_char(mut chars: impl Iterator<Item = char>) -> Option<char> {
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

fn token_matches(token: &Token, name: char, fold: bool) -> bool {
    match token {
        Token::Star | Token::Any => true,
        Token::Literal(expected) => {
            *expected == name
                || (fold
                    && (first_char(expected.to_lowercase()) == first_char(name.to_lowercase())
                        && first_char(name.to_lowercase()).is_some()))
        }
        Token::Class { negated, ranges } => {
            let contains = |c: char| ranges.iter().any(|(low, high)| (*low..=*high).contains(&c));
            let mut hit = contains(name);
            if fold && !hit {
                hit = name.to_lowercase().any(contains) || name.to_uppercase().any(contains);
            }
            hit != *negated
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table-driven matcher `Glob::matches` replaced.
    fn reference_matches(glob: &Glob, name: &str, fold: bool) -> bool {
        let name: Vec<char> = name.chars().collect();
        let tokens = &glob.tokens;
        let mut table = vec![vec![false; name.len() + 1]; tokens.len() + 1];
        table[0][0] = true;
        for token_index in 1..=tokens.len() {
            let token = &tokens[token_index - 1];
            if *token == Token::Star {
                table[token_index][0] = table[token_index - 1][0];
            }
            for name_index in 1..=name.len() {
                table[token_index][name_index] = if *token == Token::Star {
                    table[token_index - 1][name_index] || table[token_index][name_index - 1]
                } else {
                    table[token_index - 1][name_index - 1]
                        && token_matches(token, name[name_index - 1], fold)
                };
            }
        }
        table[tokens.len()][name.len()]
    }

    proptest::proptest! {
        #[test]
        fn glob_matching_agrees_with_the_table_matcher(
            pattern in "[a-cA-C*?.\\[\\]!-]{0,10}",
            name in "[a-cA-C.é-]{0,12}",
            fold in proptest::bool::ANY,
        ) {
            let glob = Glob::new(&pattern);
            assert_eq!(glob.matches(&name, fold), reference_matches(&glob, &name, fold));
        }
    }

    #[test]
    fn the_default_mask_matches_everything_and_others_do_not() {
        assert!(Mask::default().matches_everything());
        assert!(Mask::parse("*").unwrap().matches_everything());
        assert!(Mask::parse("").unwrap().matches_everything());
        assert!(!Mask::parse("*.rs").unwrap().matches_everything());
        assert!(!Mask::parse("*;|*.o").unwrap().matches_everything());
        assert!(!Mask::parse("regex:.*").unwrap().matches_everything());
    }

    #[test]
    fn masks_cover_total_commander_patterns() {
        let cases = [
            ("*.txt", "report.txt", true),
            ("*.txt", "report.md", false),
            ("*.*", "report.txt", true),
            ("*.*", "README", false),
            ("?.txt", "a.txt", true),
            ("?.txt", "ab.txt", false),
            ("*.tar.*", "archive.tar.gz", true),
            ("|*.o", "main.o", false),
            ("|*.o", "main.rs", true),
            ("a*", "alpha", true),
            ("a*", "beta", false),
            ("*beta", "alphabetabeta", true),
            ("*beta", "alphabetagamma", false),
            ("a?c", "abc", true),
            ("a?c", "ac", false),
            ("foo", "foo", true),
            ("foo", "bar", false),
            ("foo*", "foobar", true),
            ("f??", "f12", true),
            ("f??", "f1", false),
            ("*.md", "README.MD", false),
            ("*", "", true),
            ("?", "x", true),
            ("?", "xy", false),
            ("x*y*z", "xyz", true),
            ("x*y*z", "xyq", false),
        ];
        for (pattern, name, expected) in cases {
            let mask = Mask::parse(pattern).unwrap();
            assert_eq!(mask.matches(name), expected, "{pattern} vs {name}");
        }

        let combined = Mask::parse("*.txt;*.md").unwrap();
        assert!(combined.matches("notes.txt"));
        assert!(combined.matches("notes.md"));
        assert!(!combined.matches("notes.rs"));

        let exclusion = Mask::parse("*;|*.o").unwrap();
        assert!(!exclusion.matches("main.o"));
        assert!(exclusion.matches("main.rs"));

        let regex = Mask::parse("regex:^[a-z]+[0-9]+\\.log$").unwrap();
        assert!(regex.matches("job42.log"));
        assert!(!regex.matches("Job42.log"));
    }

    #[test]
    fn classes_case_folding_and_trailing_regex() {
        let class = Mask::parse("file[0-9].txt").unwrap();
        assert!(class.matches("file3.txt"));
        assert!(!class.matches("fileX.txt"));
        let folded = Mask::parse("(?i)*.JPG;|SKIP*").unwrap();
        assert!(folded.matches("a.jpg"));
        assert!(!folded.matches("skip.jpg"));
        assert!(!folded.is_case_sensitive());
        let tail = Mask::parse("regex:^a;b$").unwrap();
        assert!(tail.matches("a;b"));
        assert!(Mask::parse("regex:(").is_err());
    }

    /// Search, sync, colour rules and associations all parse their masks with
    /// `Mask::parse`; masks written before character classes keep working.
    #[test]
    fn existing_masks_behave_as_before() {
        let cases = [
            ("*.txt", "a.txt", true),
            ("*.txt", "a.TXT", false),
            ("*.tar.gz;*.tgz", "a.tar.gz", true),
            ("*.tar.gz;*.tgz", "a.tgz", true),
            ("*.tar.gz;*.tgz", "a.gz", false),
            ("|*.bak", "a.txt", true),
            ("|*.bak", "a.bak", false),
            ("*.rs;|test*", "test.rs", false),
            ("*.rs;|test*", "main.rs", true),
            ("regex:^a[0-9]$", "a1", true),
            ("regex:^a[0-9]$", "ab", false),
            ("*.txt;regex:^x", "x.md", true),
            ("file?.txt", "file1.txt", true),
            // Brackets that do not form a class stay literal.
            ("[x", "[x", true),
            ("a[", "a[", true),
            ("[]", "[]", true),
            ("nested", "nested", true),
        ];
        for (mask, name, expected) in cases {
            assert_eq!(
                Mask::parse(mask).unwrap().matches(name),
                expected,
                "{mask} vs {name}"
            );
        }
        // The deliberate change: a closed bracket expression is a class.
        assert!(Mask::parse("[abc].txt").unwrap().matches("a.txt"));
        assert!(!Mask::parse("[abc].txt").unwrap().matches("[abc].txt"));
    }
}
