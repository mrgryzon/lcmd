//! The detect string of a content plugin: which files the plugin is for, as in
//! `EXT="MP3" & [0]="I"`. It is text of the plugin, so untrusted: long or deeply nested ones,
//! and those that make no sense, are not used, which means "every file".

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::io;

/// The longest text that is read, in characters; Total Commander has room for 2 KiB.
const MAX_LENGTH: usize = 4096;
/// The deepest nesting.
const MAX_DEPTH: usize = 50;
/// How much of a file can be looked at.
pub const HEAD: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Expression {
    Or(Vec<Expression>),
    And(Vec<Expression>),
    Compare(Operator, Box<Expression>, Box<Expression>),
    Not(Box<Expression>),
    /// Text in the first bytes; `true`: in capitals, of a text in any case.
    Find(Vec<u8>, bool),
    /// The byte at this place, from 0.
    Byte(usize),
    Extension,
    Size,
    Number(i64),
    Text(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operator {
    Equal,
    Unequal,
    Smaller,
    Larger,
}

/// A detect string that was understood.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detect(Expression);

/// What is known about a file.
pub struct Subject<'a> {
    /// In capitals, without the dot.
    pub extension: String,
    pub size: Option<u64>,
    /// Reads its first bytes; asked once, and only when they matter.
    pub head: &'a dyn Fn() -> io::Result<Vec<u8>>,
}

/// A value while an expression is worked out.
enum Value<'a> {
    Number(i64),
    Text(&'a str),
    /// The same with wildcards on the other side.
    Extension(&'a str),
    /// There is none, as the byte after the end of a file.
    Nothing,
}

impl Value<'_> {
    fn is_true(&self) -> bool {
        match self {
            Self::Number(number) => *number != 0,
            Self::Text(text) | Self::Extension(text) => !text.is_empty(),
            Self::Nothing => false,
        }
    }

    /// A single character is also a number.
    fn number(&self) -> Option<i64> {
        match self {
            Self::Number(number) => Some(*number),
            Self::Text(text) | Self::Extension(text) => {
                let mut chars = text.chars();
                let first = chars.next().filter(|_| chars.next().is_none())?;
                Some(u32::from(first).into())
            }
            Self::Nothing => None,
        }
    }
}

impl Detect {
    /// `None` when the text is empty or not understood.
    pub fn parse(text: &str) -> Option<Self> {
        if text.chars().count() > MAX_LENGTH {
            return None;
        }
        let mut parser = Parser {
            rest: text,
            depth: 0,
        };
        let expression = parser.any()?;
        parser.skip_spaces();
        parser.rest.is_empty().then_some(Self(expression))
    }

    /// The extensions of all files it can match, in lower case; `None` when others could
    /// match, too.
    pub fn extensions(&self) -> Option<BTreeSet<String>> {
        extensions(&self.0)
    }

    pub fn matches(&self, file: &Subject<'_>) -> io::Result<bool> {
        let mut head = None;
        Ok(evaluate(&self.0, file, &mut head)?.is_true())
    }
}

fn extensions(expression: &Expression) -> Option<BTreeSet<String>> {
    match expression {
        Expression::Or(sides) => {
            let sides: Option<Vec<_>> = sides.iter().map(extensions).collect();
            Some(sides?.into_iter().flatten().collect())
        }
        Expression::And(sides) => sides
            .iter()
            .filter_map(extensions)
            .min_by_key(BTreeSet::len),
        Expression::Compare(Operator::Equal, left, right) => match (&**left, &**right) {
            (Expression::Extension, Expression::Text(text))
            | (Expression::Text(text), Expression::Extension)
                if !text.is_empty() && !text.contains(['*', '?']) =>
            {
                Some(BTreeSet::from([text.to_lowercase()]))
            }
            _ => None,
        },
        // Never true.
        Expression::Number(0) => Some(BTreeSet::new()),
        _ => None,
    }
}

fn evaluate<'a>(
    expression: &'a Expression,
    file: &'a Subject<'_>,
    head: &mut Option<Vec<u8>>,
) -> io::Result<Value<'a>> {
    let truth = |is_true| Ok(Value::Number(i64::from(is_true)));
    match expression {
        Expression::Or(sides) => {
            for side in sides {
                if evaluate(side, file, head)?.is_true() {
                    return truth(true);
                }
            }
            truth(false)
        }
        Expression::And(sides) => {
            for side in sides {
                if !evaluate(side, file, head)?.is_true() {
                    return truth(false);
                }
            }
            truth(true)
        }
        Expression::Compare(operator, left, right) => {
            let (left, right) = (evaluate(left, file, head)?, evaluate(right, file, head)?);
            truth(compare(*operator, &left, &right))
        }
        Expression::Not(inside) => {
            let inside = evaluate(inside, file, head)?.is_true();
            truth(!inside)
        }
        Expression::Find(text, ignores_case) => {
            let start = load(head, file)?;
            let equal = |part: &[u8]| {
                if *ignores_case {
                    part.eq_ignore_ascii_case(text)
                } else {
                    part == text
                }
            };
            truth(text.is_empty() || start.windows(text.len()).any(equal))
        }
        Expression::Byte(place) => {
            let byte = load(head, file)?.get(*place);
            Ok(byte.map_or(Value::Nothing, |byte| Value::Number((*byte).into())))
        }
        Expression::Extension => Ok(Value::Extension(&file.extension)),
        Expression::Size => {
            let size = file.size.and_then(|size| i64::try_from(size).ok());
            Ok(size.map_or(Value::Nothing, Value::Number))
        }
        Expression::Number(number) => Ok(Value::Number(*number)),
        Expression::Text(text) => Ok(Value::Text(text)),
    }
}

fn load<'a>(head: &'a mut Option<Vec<u8>>, file: &Subject<'_>) -> io::Result<&'a [u8]> {
    let bytes = match head.take() {
        Some(bytes) => bytes,
        None => (file.head)()?,
    };
    Ok(head.insert(bytes))
}

fn compare(operator: Operator, left: &Value<'_>, right: &Value<'_>) -> bool {
    let order = match (left, right) {
        (Value::Nothing, _) | (_, Value::Nothing) => return operator == Operator::Unequal,
        (Value::Extension(own), Value::Text(other))
        | (Value::Text(other), Value::Extension(own))
            if matches!(operator, Operator::Equal | Operator::Unequal) =>
        {
            let other: Vec<char> = other.to_uppercase().chars().collect();
            let own: Vec<char> = own.chars().collect();
            return fits(&own, &other) == (operator == Operator::Equal);
        }
        (
            Value::Text(left) | Value::Extension(left),
            Value::Text(right) | Value::Extension(right),
        ) => left.cmp(right),
        _ => match (left.number(), right.number()) {
            (Some(left), Some(right)) => left.cmp(&right),
            // A number and a text: never true, except that they differ.
            _ => return operator == Operator::Unequal,
        },
    };
    match operator {
        Operator::Equal => order == Ordering::Equal,
        Operator::Unequal => order != Ordering::Equal,
        Operator::Smaller => order == Ordering::Less,
        Operator::Larger => order == Ordering::Greater,
    }
}

/// Whether `text` fits `pattern`, with `?` for a character and `*` for any number of them.
fn fits(text: &[char], pattern: &[char]) -> bool {
    let (mut at, mut place) = (0, 0);
    // Where the last star was, and what it stands for so far.
    let mut star = None;
    while at < text.len() {
        match pattern.get(place) {
            Some('*') => {
                star = Some((place, at));
                place += 1;
            }
            Some(c) if *c == '?' || *c == text[at] => {
                at += 1;
                place += 1;
            }
            _ => {
                let Some((star_place, until)) = star else {
                    return false;
                };
                star = Some((star_place, until + 1));
                (place, at) = (star_place + 1, until + 1);
            }
        }
    }
    pattern[place..].iter().all(|c| *c == '*')
}

struct Parser<'a> {
    rest: &'a str,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn skip_spaces(&mut self) {
        self.rest = self.rest.trim_start();
    }

    fn take(&mut self, token: &str) -> bool {
        self.skip_spaces();
        let rest = self.rest.strip_prefix(token);
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }

    /// One or more of what `part` reads, with `separator` between them.
    fn list(
        &mut self,
        separator: &str,
        part: fn(&mut Self) -> Option<Expression>,
        join: fn(Vec<Expression>) -> Expression,
    ) -> Option<Expression> {
        let first = part(self)?;
        let mut parts = vec![first];
        while self.take(separator) {
            // Some write them twice, as in C.
            self.take(separator);
            parts.push(part(self)?);
        }
        if parts.len() == 1 {
            return parts.pop();
        }
        Some(join(parts))
    }

    fn any(&mut self) -> Option<Expression> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let expression = self.list("|", Self::all, Expression::Or);
        self.depth -= 1;
        expression
    }

    fn all(&mut self) -> Option<Expression> {
        self.list("&", Self::comparison, Expression::And)
    }

    fn comparison(&mut self) -> Option<Expression> {
        let left = self.operand()?;
        for (token, operator) in [
            ("==", Operator::Equal),
            ("=", Operator::Equal),
            ("!=", Operator::Unequal),
            ("<>", Operator::Unequal),
            ("<", Operator::Smaller),
            (">", Operator::Larger),
        ] {
            if self.take(token) {
                let right = self.operand()?;
                return Some(Expression::Compare(
                    operator,
                    Box::new(left),
                    Box::new(right),
                ));
            }
        }
        Some(left)
    }

    fn operand(&mut self) -> Option<Expression> {
        if self.take("(") {
            let inside = self.any()?;
            return self.take(")").then_some(inside);
        }
        if self.take("!") {
            self.take("(").then_some(())?;
            let inside = self.any()?;
            let inside = self.take(")").then_some(inside)?;
            return Some(Expression::Not(Box::new(inside)));
        }
        if self.take("[") {
            let place = self.number()?;
            let place = usize::try_from(place).ok().filter(|place| *place < HEAD)?;
            return self.take("]").then_some(Expression::Byte(place));
        }
        if self.rest.starts_with('"') {
            return Some(Expression::Text(self.text()?.to_owned()));
        }
        if self.rest.starts_with(|c: char| c.is_ascii_digit()) {
            return Some(Expression::Number(self.number()?));
        }
        let word = self.word(char::is_ascii_alphabetic);
        match word.to_ascii_uppercase().as_str() {
            "EXT" => Some(Expression::Extension),
            "SIZE" => Some(Expression::Size),
            // The user never asks for a plugin in this way.
            "FORCE" => Some(Expression::Number(0)),
            "MULTIMEDIA" => Some(Expression::Number(1)),
            word @ ("FIND" | "FINDI") => {
                self.take("(").then_some(())?;
                self.skip_spaces();
                let text = self.text()?.as_bytes().to_vec();
                self.take(")")
                    .then_some(Expression::Find(text, word == "FINDI"))
            }
            _ => None,
        }
    }

    fn word(&mut self, belongs: fn(&char) -> bool) -> &'a str {
        let end = self.rest.find(|c| !belongs(&c)).unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at(end);
        self.rest = rest;
        word
    }

    fn number(&mut self) -> Option<i64> {
        self.skip_spaces();
        self.word(char::is_ascii_digit).parse().ok()
    }

    /// Everything up to the next quotation mark; there is no way to write one inside.
    fn text(&mut self) -> Option<&'a str> {
        let (text, rest) = self.rest.strip_prefix('"')?.split_once('"')?;
        self.rest = rest;
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_for(detect: &str, name: &str, contents: &[u8]) -> bool {
        let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
        let file = Subject {
            extension: extension.to_uppercase(),
            size: Some(contents.len() as u64),
            head: &|| Ok(contents.to_vec()),
        };
        let detect = Detect::parse(detect).unwrap_or_else(|| panic!("{detect}"));
        detect.matches(&file).unwrap()
    }

    fn extensions(detect: &str) -> Option<Vec<String>> {
        let found = Detect::parse(detect).unwrap().extensions()?;
        Some(found.into_iter().collect())
    }

    #[test]
    fn the_examples_of_the_description_mean_what_it_says() {
        let audio = "EXT=\"WAV\" | EXT=\"AVI\"";
        assert!(is_for(audio, "a.wav", b"") && is_for(audio, "a.AVI", b""));
        assert!(!is_for(audio, "a.mp3", b"") && !is_for(audio, "wav", b""));
        let riff =
            "EXT=\"WAV\" & [0]=\"R\" & [1]=\"I\" & [2]=\"F\" & [3]=\"F\" & FIND(\"WAVEfmt\")";
        assert!(is_for(riff, "a.wav", b"RIFF1234WAVEfmt "));
        assert!(!is_for(riff, "a.wav", b"RIFF1234wavefmt "));
        assert!(!is_for(riff, "a.wav", b"RIF") && !is_for(riff, "a.x", b"RIFF1234WAVEfmt "));
        let small = "EXT=\"WAV\" & (SIZE<5 | FORCE)";
        assert!(is_for(small, "a.wav", b"1234") && !is_for(small, "a.wav", b"12345"));
        let zip =
            "([0]=\"P\" & [1]=\"K\" & [2]=3 & [3]=4) | ([0]=\"P\" & [1]=\"K\" & [2]=7 & [3]=8)";
        assert!(is_for(zip, "a", b"PK\x03\x04") && is_for(zip, "a", b"PK\x07\x08"));
        assert!(!is_for(zip, "a", b"PK\x03\x08") && !is_for(zip, "a", b"PK"));
        let text = "EXT=\"TXT\" & !(FINDI(\"<HEAD>\") | FINDI(\"<BODY>\"))";
        assert!(is_for(text, "a.txt", b"head") && !is_for(text, "a.txt", b"x<Head>"));
        let media = "MULTIMEDIA & (EXT=\"WAV\" | EXT=\"MP3\")";
        assert!(is_for(media, "a.mp3", b"") && !is_for(media, "a.ogg", b""));
        // The strength of the operators.
        let mixed = "EXT=\"A\" & SIZE>1 | SIZE<5 & [0]!=\"b\"";
        assert!(is_for(mixed, "x.a", b"bb") && is_for(mixed, "x", b"cccc"));
        assert!(!is_for(mixed, "x", b"bb") && !is_for(mixed, "x.a", b"b"));
    }

    #[test]
    fn values_compare_as_described() {
        for (text, expected) in [
            ("\"A\"=65", true),
            ("65=\"A\"", true),
            ("\"AB\"=65", false),
            ("\"AB\"!=65", true),
            ("\"AB\"<65", false),
            ("\"AB\"<\"AC\"", true),
            ("(1=1)=1", true),
            ("(1=2)=0", true),
            ("[8191]=0", false),
            ("[1]=\"\"", false),
            ("SIZE", true),
            ("0", false),
            ("ext=\"jp?\"", true),
            ("ext=\"j*g\"", true),
            ("EXT=\"*\"", true),
            ("ext=\"jp\"", false),
            ("ext=\"jp??\"", false),
            ("EXT!=\"JPG\"", false),
            ("\"JPG\" = EXT", true),
            (" EXT == \"JPG\" && SIZE > 0 ", true),
            ("FIND(\"\")", true),
        ] {
            assert_eq!(is_for(text, "a.jpg", b"xy"), expected, "{text}");
        }
    }

    #[test]
    fn the_start_of_a_file_is_read_only_when_it_matters() {
        let file = Subject {
            extension: "TXT".into(),
            size: None,
            head: &|| Err(io::Error::other("read")),
        };
        let matches = |text| Detect::parse(text).unwrap().matches(&file);
        assert!(!matches("EXT=\"WAV\" & [0]=1").unwrap());
        assert!(matches("EXT=\"TXT\" | [0]=1").unwrap());
        assert!(!matches("SIZE<5").unwrap() && !matches("SIZE>5").unwrap());
        assert!(matches("EXT=\"TXT\" & [0]=1").is_err());
    }

    #[test]
    fn extensions_are_known_when_no_other_file_can_match() {
        let some = |list: &[&str]| Some(list.iter().map(|text| (*text).to_owned()).collect());
        for (text, expected) in [
            ("EXT=\"JPG\"", some(&["jpg"])),
            (
                "EXT=\"JPG\" | EXT=\"png\" | (\"JPG\"=EXT)",
                some(&["jpg", "png"]),
            ),
            ("EXT=\"WAV\" & [0]=\"R\"", some(&["wav"])),
            ("(EXT=\"A\"|EXT=\"B\") & EXT=\"A\"", some(&["a"])),
            ("MULTIMEDIA & (EXT=\"A\" | FORCE)", some(&["a"])),
            ("EXT=\"JPG\" | [0]=\"R\"", None),
            ("EXT=\"JP?\"", None),
            ("EXT=\"\"", None),
            ("EXT!=\"JPG\"", None),
            ("!(EXT=\"JPG\")", None),
            ("SIZE>5", None),
            ("MULTIMEDIA", None),
            ("FORCE", some(&[])),
        ] {
            assert_eq!(extensions(text), expected, "{text}");
        }
    }

    #[test]
    fn what_makes_no_sense_is_not_used() {
        for text in [
            "",
            " ",
            "EXT",
            "(",
            ")",
            "EXT=",
            "EXT=\"JPG",
            "EXT=\"JPG\" |",
            "EXT=\"JPG\" EXT=\"PNG\"",
            "EXT=JPG",
            "| EXT=\"JPG\"",
            "!EXT",
            "[8192]=1",
            "[-1]=1",
            "[x]=1",
            "[1",
            "99999999999999999999",
            "FIND(EXT)",
            "FIND(\"x\"",
            "żółw",
            "\u{0}",
        ] {
            let parsed = Detect::parse(text);
            assert_eq!(parsed.is_none(), text != "EXT", "{text:?}: {parsed:?}");
        }
        let deep = |depth: usize| format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
        assert!(Detect::parse(&deep(MAX_DEPTH - 1)).is_some());
        assert!(Detect::parse(&deep(MAX_DEPTH)).is_none());
        assert!(Detect::parse(&"(".repeat(MAX_LENGTH)).is_none());
        assert!(Detect::parse(&format!("1{}", " ".repeat(MAX_LENGTH))).is_none());
        let long = format!("1{}", "|1".repeat(MAX_LENGTH / 2 - 1));
        assert!(Detect::parse(&long).is_some());
    }

    #[test]
    fn damage_never_causes_a_panic() {
        let good = "MULTIMEDIA & (EXT=\"Ż?*\" | [10]!=3) & !(FINDI(\"ab\") | SIZE<1000)";
        let places: Vec<usize> = good.char_indices().map(|(at, _)| at).collect();
        for at in &places {
            for part in [
                "", "(", ")", "\"", "!", "[", "]", "|", "&", "=", "9", "ż", "\0",
            ] {
                let rest: String = good[*at..].chars().skip(1).collect();
                let text = format!("{}{part}{rest}", &good[..*at]);
                if let Some(detect) = Detect::parse(&text) {
                    let _ = detect.extensions();
                    let _ = is_for(&text, "a.ŻX", b"abc");
                }
            }
            let _ = Detect::parse(&good[..*at]);
        }
        // A pattern that is slow when done carelessly.
        let stars: Vec<char> = "*a".repeat(1000).chars().collect();
        assert!(!fits(&vec!['a'; 999], &stars));
    }
}
