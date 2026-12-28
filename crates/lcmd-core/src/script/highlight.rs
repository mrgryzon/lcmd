//! A small Rhai tokenizer for syntax highlighting.
//!
//! [`highlight`] never fails: any text, however broken, gives ordered,
//! non-overlapping byte ranges on character boundaries. Text between the tokens
//! (white space, brackets, commas) is not reported. Unterminated strings and
//! comments become [`TokenKind::Error`] tokens.

use std::ops::Range;

use super::registry;

/// What a token is, for colouring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// A reserved word: `let`, `if`, `true`, ...
    Keyword,
    /// A string, character or raw string, or a piece of an interpolated string.
    String,
    Number,
    /// A `//` or `/* */` comment.
    Comment,
    Operator,
    /// A name followed by `(`: a function of the app or of Rhai.
    Function,
    /// The `entry` object.
    AppObject,
    /// A variable of the entry API or of a rename (`name`, `size`, `index`, ...), or a
    /// method name after a `.`.
    AppProperty,
    /// Any other name (a local variable, a map field).
    Identifier,
    /// An unterminated string or comment.
    Error,
}

/// A highlighted range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub range: Range<usize>,
    pub kind: TokenKind,
}

/// Splits `src` into highlighted tokens.
pub fn highlight(src: &str) -> Vec<Token> {
    let mut lexer = Lexer {
        src,
        pos: 0,
        tokens: Vec::new(),
        interpolation: Vec::new(),
    };
    lexer.run();
    lexer.tokens
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    tokens: Vec<Token>,
    /// One entry per open `${` of an interpolated string: the depth of `{` inside it.
    interpolation: Vec<usize>,
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn is_ident_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

const OPERATOR_CHARS: &str = "+-*/%=<>!&|^~";

impl Lexer<'_> {
    fn rest(&self) -> &str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.rest().chars().nth(offset)
    }

    fn push(&mut self, start: usize, kind: TokenKind) {
        if start < self.pos {
            self.tokens.push(Token {
                range: start..self.pos,
                kind,
            });
        }
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn eat_while(&mut self, accept: impl Fn(char) -> bool) {
        while let Some(ch) = self.peek() {
            if !accept(ch) {
                break;
            }
            self.pos += ch.len_utf8();
        }
    }

    fn run(&mut self) {
        if self.src.starts_with("#!") {
            self.line_comment();
        }
        while let Some(ch) = self.peek() {
            let start = self.pos;
            match ch {
                '"' => self.quoted('"'),
                '\'' => self.quoted('\''),
                '`' => {
                    self.pos += 1;
                    self.backtick(start);
                }
                '#' if self.is_raw_string() => self.raw_string(),
                '#' if self.peek_at(1) == Some('{') => {
                    self.pos += 1;
                    self.push(start, TokenKind::Operator);
                }
                '/' if self.peek_at(1) == Some('/') => self.line_comment(),
                '/' if self.peek_at(1) == Some('*') => self.block_comment(),
                '{' => {
                    if let Some(depth) = self.interpolation.last_mut() {
                        *depth += 1;
                    }
                    self.pos += 1;
                }
                '}' => {
                    if self.interpolation.last() == Some(&0) {
                        self.interpolation.pop();
                        self.pos += 1;
                        self.backtick(start);
                    } else {
                        if let Some(depth) = self.interpolation.last_mut() {
                            *depth -= 1;
                        }
                        self.pos += 1;
                    }
                }
                ch if ch.is_ascii_digit() => self.number(),
                ch if is_ident_start(ch) => self.word(),
                '.' if self.peek_at(1) == Some('.') => {
                    self.pos += 2;
                    if self.peek() == Some('=') {
                        self.pos += 1;
                    }
                    self.push(start, TokenKind::Operator);
                }
                ch if OPERATOR_CHARS.contains(ch) => {
                    self.eat_while(|ch| OPERATOR_CHARS.contains(ch));
                    self.push(start, TokenKind::Operator);
                }
                _ => {
                    self.bump();
                }
            }
        }
    }

    fn line_comment(&mut self) {
        let start = self.pos;
        self.eat_while(|ch| ch != '\n');
        self.push(start, TokenKind::Comment);
    }

    /// A `/* */` comment; they nest.
    fn block_comment(&mut self) {
        let start = self.pos;
        self.pos += 2;
        let mut depth = 1_usize;
        while depth > 0 {
            let rest = self.rest();
            if rest.starts_with("/*") {
                depth += 1;
                self.pos += 2;
            } else if rest.starts_with("*/") {
                depth -= 1;
                self.pos += 2;
            } else if self.bump().is_none() {
                self.push(start, TokenKind::Error);
                return;
            }
        }
        self.push(start, TokenKind::Comment);
    }

    /// A `"…"` string or `'…'` character; the opening quote is under the cursor. `\`
    /// escapes the next character. A line break ends an unterminated one.
    fn quoted(&mut self, quote: char) {
        let start = self.pos;
        self.pos += 1;
        loop {
            match self.peek() {
                None | Some('\n') => {
                    self.push(start, TokenKind::Error);
                    return;
                }
                Some('\\') => {
                    self.pos += 1;
                    if self.peek().is_some_and(|ch| ch != '\n') {
                        self.bump();
                    }
                }
                Some(ch) if ch == quote => {
                    self.pos += 1;
                    // A doubled quote is a literal quote in Rhai strings.
                    if self.peek() == Some(quote) && quote == '"' {
                        self.pos += 1;
                        continue;
                    }
                    self.push(start, TokenKind::String);
                    return;
                }
                Some(_) => {
                    self.bump();
                }
            }
        }
    }

    /// The text of a backtick string from `start` (the opening backtick or the `}`
    /// that ended an interpolation) up to the closing backtick or the next `${`.
    fn backtick(&mut self, start: usize) {
        loop {
            let rest = self.rest();
            if rest.starts_with("${") {
                self.pos += 2;
                self.push(start, TokenKind::String);
                self.interpolation.push(0);
                return;
            }
            match self.peek() {
                None => {
                    self.push(start, TokenKind::Error);
                    return;
                }
                Some('`') => {
                    self.pos += 1;
                    self.push(start, TokenKind::String);
                    return;
                }
                Some('\\') => {
                    self.pos += 1;
                    self.bump();
                }
                Some(_) => {
                    self.bump();
                }
            }
        }
    }

    /// Whether `#`, `##`, ... followed by `"` starts here.
    fn is_raw_string(&self) -> bool {
        let rest = self.rest();
        let hashes = rest.chars().take_while(|ch| *ch == '#').count();
        rest[hashes..].starts_with('"')
    }

    fn raw_string(&mut self) {
        let start = self.pos;
        let hashes = self.rest().chars().take_while(|ch| *ch == '#').count();
        self.pos += hashes + 1;
        let closing = format!("\"{}", "#".repeat(hashes));
        if let Some(offset) = self.rest().find(&closing) {
            self.pos += offset + closing.len();
            self.push(start, TokenKind::String);
        } else {
            self.pos = self.src.len();
            self.push(start, TokenKind::Error);
        }
    }

    fn number(&mut self) {
        let start = self.pos;
        let radix_prefix = self.rest().starts_with('0')
            && matches!(self.peek_at(1), Some('x' | 'X' | 'b' | 'B' | 'o' | 'O'));
        if radix_prefix {
            self.pos += 2;
            self.eat_while(|ch| ch.is_ascii_hexdigit() || ch == '_');
        } else {
            self.eat_while(|ch| ch.is_ascii_digit() || ch == '_');
            if self.peek() == Some('.') && self.peek_at(1).is_some_and(|ch| ch.is_ascii_digit()) {
                self.pos += 1;
                self.eat_while(|ch| ch.is_ascii_digit() || ch == '_');
            }
            if matches!(self.peek(), Some('e' | 'E')) {
                let sign = usize::from(matches!(self.peek_at(1), Some('+' | '-')));
                if self.peek_at(1 + sign).is_some_and(|ch| ch.is_ascii_digit()) {
                    self.pos += 1 + sign;
                    self.eat_while(|ch| ch.is_ascii_digit() || ch == '_');
                }
            }
        }
        self.push(start, TokenKind::Number);
    }

    fn word(&mut self) {
        let start = self.pos;
        self.eat_while(is_ident_char);
        let word = &self.src[start..self.pos];
        let after_dot = self.src[..start]
            .trim_end()
            .strip_suffix('.')
            .is_some_and(|before| !before.ends_with('.'));
        let call = self.rest().trim_start().starts_with('(');
        let kind = if !after_dot && registry::is_keyword(word) {
            TokenKind::Keyword
        } else if call {
            TokenKind::Function
        } else if after_dot {
            if registry::is_member(word) {
                TokenKind::AppProperty
            } else {
                TokenKind::Identifier
            }
        } else if word == "entry" {
            TokenKind::AppObject
        } else if registry::is_variable(word) {
            TokenKind::AppProperty
        } else {
            TokenKind::Identifier
        };
        self.push(start, kind);
    }
}

#[cfg(test)]
mod tests {
    use super::TokenKind::{
        AppObject, AppProperty, Comment, Error, Function, Identifier, Keyword, Number, Operator,
        String as Str,
    };
    use super::*;
    use proptest::prelude::*;

    fn kinds(src: &str) -> Vec<(&str, TokenKind)> {
        highlight(src)
            .into_iter()
            .map(|token| (&src[token.range], token.kind))
            .collect()
    }

    #[test]
    fn token_kinds() {
        let table: &[(&str, &[(&str, TokenKind)])] = &[
            ("", &[]),
            ("   \n ", &[]),
            (
                "let x = 1;",
                &[
                    ("let", Keyword),
                    ("x", Identifier),
                    ("=", Operator),
                    ("1", Number),
                ],
            ),
            ("true", &[("true", Keyword)]),
            ("name", &[("name", AppProperty)]),
            ("entry[\"a\"]", &[("entry", AppObject), ("\"a\"", Str)]),
            (
                "fmt_size(size)",
                &[("fmt_size", Function), ("size", AppProperty)],
            ),
            ("f (1)", &[("f", Function), ("1", Number)]),
            ("x.to_upper()", &[("x", Identifier), ("to_upper", Function)]),
            (
                "modified.format",
                &[("modified", AppProperty), ("format", AppProperty)],
            ),
            ("m.other", &[("m", Identifier), ("other", Identifier)]),
            (
                "0x1F + 1_000 + 2.5e-3",
                &[
                    ("0x1F", Number),
                    ("+", Operator),
                    ("1_000", Number),
                    ("+", Operator),
                    ("2.5e-3", Number),
                ],
            ),
            ("1..5", &[("1", Number), ("..", Operator), ("5", Number)]),
            (
                "a >= b && !c",
                &[
                    ("a", Identifier),
                    (">=", Operator),
                    ("b", Identifier),
                    ("&&", Operator),
                    ("!", Operator),
                    ("c", Identifier),
                ],
            ),
            ("'x' \"a\\\"b\"", &[("'x'", Str), ("\"a\\\"b\"", Str)]),
            ("#\"a \" b\"#", &[("#\"a \" b\"#", Str)]),
            (
                "#{ a: 1 }",
                &[("#", Operator), ("a", Identifier), ("1", Number)],
            ),
            ("// note\nx", &[("// note", Comment), ("x", Identifier)]),
            (
                "/* a /* b */ c */ x",
                &[("/* a /* b */ c */", Comment), ("x", Identifier)],
            ),
            ("\"open", &[("\"open", Error)]),
            ("\"open\nx", &[("\"open", Error), ("x", Identifier)]),
            ("/* open", &[("/* open", Error)]),
            ("/* a /* b */", &[("/* a /* b */", Error)]),
            ("`open", &[("`open", Error)]),
            ("#!shebang\nx", &[("#!shebang", Comment), ("x", Identifier)]),
        ];
        for (src, expected) in table {
            assert_eq!(&kinds(src), expected, "{src:?}");
        }
    }

    #[test]
    fn interpolated_strings_highlight_their_code() {
        assert_eq!(
            kinds("`a${size + 1}b${ {x: 1}.x }c` + 1"),
            [
                ("`a${", Str),
                ("size", AppProperty),
                ("+", Operator),
                ("1", Number),
                ("}b${", Str),
                ("x", Identifier),
                ("1", Number),
                ("x", Identifier),
                ("}c`", Str),
                ("+", Operator),
                ("1", Number),
            ]
        );
    }

    #[test]
    fn unicode_ranges_are_on_character_boundaries() {
        let src = "let größe = \"naïve ✓\"; // ünï\nsize";
        let tokens = kinds(src);
        assert_eq!(tokens[1], ("größe", Identifier));
        assert_eq!(tokens[3], ("\"naïve ✓\"", Str));
        assert_eq!(tokens[4], ("// ünï", Comment));
        assert_eq!(tokens[5], ("size", AppProperty));
    }

    proptest! {
        #[test]
        fn never_panics_and_ranges_are_ordered(src in "\\PC{0,80}|[a-z0-9 \"'`${}()/*#.\\\\\n=+-]{0,80}") {
            let tokens = highlight(&src);
            let mut end = 0;
            for token in tokens {
                prop_assert!(token.range.start >= end);
                prop_assert!(token.range.start < token.range.end);
                prop_assert!(token.range.end <= src.len());
                prop_assert!(src.is_char_boundary(token.range.start));
                prop_assert!(src.is_char_boundary(token.range.end));
                end = token.range.end;
            }
        }
    }
}
