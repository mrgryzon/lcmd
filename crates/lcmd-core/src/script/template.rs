//! Compiled entry expressions, text templates and their sort values.

use std::cmp::Ordering;
use std::fmt;
use std::str::Chars;
use std::sync::Arc;
use std::time::SystemTime;

use rhai::{AST, Dynamic, ImmutableString, Scope};

use super::api::{self, EntryArg, ScriptTime, UsedVariables};
use super::error::{ScriptError, SourcePosition};
use super::{EngineInner, ScriptEngine};
use crate::i18n::gettext;

/// One compiled expression (a Rhai script whose last expression is its value),
/// evaluated for an entry. Compile once, evaluate many times; `Send + Sync`.
#[derive(Clone)]
pub struct Expression {
    engine: Arc<EngineInner>,
    ast: AST,
    used: UsedVariables,
    origin: SourcePosition,
    /// Extra variables the host binds on top of the entry API (see `compile_with`).
    extra: &'static [&'static str],
}

impl Expression {
    /// Compiles `source`. Errors carry positions in `source`.
    pub fn compile(engine: &ScriptEngine, source: &str) -> Result<Self, ScriptError> {
        Self::compile_at(engine, source, SourcePosition::new(1, 1))
    }

    /// Compiles `source`, a snippet that starts at `origin` of an outer text.
    fn compile_at(
        engine: &ScriptEngine,
        source: &str,
        origin: SourcePosition,
    ) -> Result<Self, ScriptError> {
        Self::compile_with(engine, source, origin, &[])
    }

    /// Compiles `source` (starting at `origin` of an outer text) with the extra
    /// variables `extra` declared; they are bound after the entry variables, so they
    /// shadow an entry variable of the same name. Evaluate with [`Self::eval_with`].
    pub(crate) fn compile_with(
        engine: &ScriptEngine,
        source: &str,
        origin: SourcePosition,
        extra: &'static [&'static str],
    ) -> Result<Self, ScriptError> {
        let inner = &engine.inner;
        let mut scope = api::compile_scope();
        for name in extra {
            scope.push_dynamic(*name, Dynamic::UNIT);
        }
        let ast = inner
            .engine
            .compile_with_scope(&scope, source)
            .map_err(|error| {
                // A clear message where `media` does not exist (custom columns,
                // filters, other templates): every file would have to be opened.
                if !extra.contains(&"media")
                    && matches!(&*error.0, rhai::ParseErrorType::VariableUndefined(name) if name == "media")
                {
                    return ScriptError::Syntax {
                        message: gettext(
                            "media (photo, music and video details) is only available in Multi-rename",
                        ),
                        position: origin.offset(error.1),
                    };
                }
                ScriptError::from_parse(&error, origin)
            })?;
        Ok(Self {
            engine: Arc::clone(inner),
            ast,
            used: UsedVariables::scan(source),
            origin,
            extra,
        })
    }

    /// Evaluates for `entry` with the extra variables `vars` (the names declared at
    /// compile time).
    pub(crate) fn eval_with<'a>(
        &self,
        entry: impl Into<EntryArg<'a>>,
        vars: &[Dynamic],
    ) -> Result<Dynamic, ScriptError> {
        let mut scope = Scope::new();
        api::bind_entry(&mut scope, entry.into(), self.used);
        for (name, value) in self.extra.iter().zip(vars) {
            scope.push_constant_dynamic(*name, value.clone());
        }
        self.eval_in(&mut scope)
    }

    /// `value` as template text.
    pub(crate) fn display(&self, value: &Dynamic) -> String {
        api::display(value, &*self.engine.formatter)
    }

    fn eval_in(&self, scope: &mut Scope<'_>) -> Result<Dynamic, ScriptError> {
        let base = scope.len();
        let result = self
            .engine
            .engine
            .eval_ast_with_scope::<Dynamic>(scope, &self.ast)
            .map_err(|error| ScriptError::from_eval(*error, self.origin));
        scope.rewind(base);
        result
    }

    fn eval<'a>(&self, entry: impl Into<EntryArg<'a>>) -> Result<Dynamic, ScriptError> {
        let mut scope = Scope::new();
        api::bind_entry(&mut scope, entry.into(), self.used);
        self.eval_in(&mut scope)
    }

    /// The value as template text (`()` is empty, times use the default pattern).
    pub fn eval_text<'a>(&self, entry: impl Into<EntryArg<'a>>) -> Result<String, ScriptError> {
        let value = self.eval(entry)?;
        Ok(api::display(&value, &*self.engine.formatter))
    }

    /// The value as a condition; anything but a `bool` is an error.
    pub fn eval_bool<'a>(&self, entry: impl Into<EntryArg<'a>>) -> Result<bool, ScriptError> {
        let value = self.eval(entry)?;
        value.as_bool().map_err(|type_name| ScriptError::Runtime {
            message: format!("expected a bool, got {type_name}"),
            position: Some(self.origin),
        })
    }

    /// The typed value as a sort key.
    pub fn sort_value<'a>(&self, entry: impl Into<EntryArg<'a>>) -> Result<SortValue, ScriptError> {
        let value = self.eval(entry)?;
        Ok(SortValue::from_dynamic(&value, &*self.engine.formatter))
    }
}

impl fmt::Debug for Expression {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Expression")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
enum Segment {
    Literal(String),
    Expression(Expression),
}

/// Text with `{ expression }` placeholders; `{{` and `}}` are literal braces.
///
/// A placeholder ends at the `}` that matches its `{`; braces inside Rhai strings
/// (`"…"`, `` `…${…}…` ``, `#"…"#`), character literals, comments and nested blocks or
/// maps (`#{…}`) do not count. Each placeholder is compiled once.
#[derive(Clone, Debug)]
pub struct Template {
    source: Arc<str>,
    segments: Vec<Segment>,
    used: UsedVariables,
}

impl Template {
    /// Parses `source` and compiles its placeholders. Errors carry positions in
    /// `source`.
    pub fn compile(engine: &ScriptEngine, source: &str) -> Result<Self, ScriptError> {
        let mut segments = Vec::new();
        let mut used = UsedVariables::default();
        for raw in parse(source)? {
            segments.push(match raw {
                RawSegment::Literal(text) => Segment::Literal(text),
                RawSegment::Placeholder { code, origin } => {
                    let expression = Expression::compile_at(engine, code, origin)?;
                    used = used.union(expression.used);
                    Segment::Expression(expression)
                }
            });
        }
        Ok(Self {
            source: source.into(),
            segments,
            used,
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// True when the template is exactly one placeholder without literal text; its
    /// sort value is then the expression's typed value.
    pub fn is_single_expression(&self) -> bool {
        matches!(self.segments.as_slice(), [Segment::Expression(_)])
    }

    /// The rendered text for `entry` (an `&Entry` or `&Arc<Entry>`).
    pub fn render<'a>(&self, entry: impl Into<EntryArg<'a>>) -> Result<String, ScriptError> {
        let mut scope = Scope::new();
        api::bind_entry(&mut scope, entry.into(), self.used);
        let mut text = String::new();
        for segment in &self.segments {
            match segment {
                Segment::Literal(literal) => text.push_str(literal),
                Segment::Expression(expression) => {
                    let value = expression.eval_in(&mut scope)?;
                    text.push_str(&api::display(&value, &*expression.engine.formatter));
                }
            }
        }
        Ok(text)
    }

    /// The sort key for `entry`: the typed value of a single-placeholder template,
    /// otherwise the rendered text (natural order).
    pub fn sort_value<'a>(&self, entry: impl Into<EntryArg<'a>>) -> Result<SortValue, ScriptError> {
        match self.segments.as_slice() {
            [Segment::Expression(expression)] => expression.sort_value(entry),
            _ => self.render(entry).map(SortValue::text),
        }
    }
}

/// An opaque, totally ordered sort key. Order: empty (`()`), booleans, numbers
/// (integers and floats compared exactly, NaN last), times (chronological), text
/// (the order of names, [`crate::name_order`], ties broken by exact comparison).
#[derive(Clone, Debug, Default)]
pub struct SortValue(SortRepr);

#[derive(Clone, Debug, Default)]
enum SortRepr {
    #[default]
    Empty,
    Bool(bool),
    Int(i64),
    Float(f64),
    Time(SystemTime),
    Text(Arc<str>),
}

impl SortValue {
    /// The key that sorts first (also used for rows whose value failed).
    pub fn empty() -> Self {
        Self(SortRepr::Empty)
    }

    pub fn text(text: impl Into<Arc<str>>) -> Self {
        Self(SortRepr::Text(text.into()))
    }

    pub fn is_empty(&self) -> bool {
        matches!(self.0, SortRepr::Empty)
    }

    fn from_dynamic(value: &Dynamic, formatter: &dyn super::TimeFormatter) -> Self {
        Self(if value.is_unit() {
            SortRepr::Empty
        } else if let Ok(value) = value.as_bool() {
            SortRepr::Bool(value)
        } else if let Ok(value) = value.as_int() {
            SortRepr::Int(value)
        } else if let Ok(value) = value.as_float() {
            // One zero and one NaN keep the order total and consistent with `==`.
            SortRepr::Float(match value {
                value if value.is_nan() => f64::NAN,
                0.0 => 0.0,
                value => value,
            })
        } else if let Some(time) = value.read_lock::<ScriptTime>() {
            SortRepr::Time(time.0)
        } else if let Some(text) = value.read_lock::<ImmutableString>() {
            SortRepr::Text(Arc::from(text.as_str()))
        } else {
            SortRepr::Text(api::display(value, formatter).into())
        })
    }

    fn rank(&self) -> u8 {
        match self.0 {
            SortRepr::Empty => 0,
            SortRepr::Bool(_) => 1,
            SortRepr::Int(_) | SortRepr::Float(_) => 2,
            SortRepr::Time(_) => 3,
            SortRepr::Text(_) => 4,
        }
    }
}

/// Exact comparison of an integer with a float (NaN is greater than every number).
fn compare_int_float(int: i64, float: f64) -> Ordering {
    // 2^63 as f64; every float at or beyond it is outside i64.
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    if float.is_nan() {
        return Ordering::Less;
    }
    if float >= LIMIT {
        return Ordering::Less;
    }
    if float < -LIMIT {
        return Ordering::Greater;
    }
    let whole = float.trunc();
    // In range and integral, so the conversion is exact.
    #[allow(clippy::cast_possible_truncation)]
    let whole_int = whole as i64;
    int.cmp(&whole_int).then_with(|| {
        let fraction = float - whole;
        0.0_f64.partial_cmp(&fraction).unwrap_or(Ordering::Equal)
    })
}

fn compare_float(left: f64, right: f64) -> Ordering {
    match (left.is_nan(), right.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => left.partial_cmp(&right).unwrap_or(Ordering::Equal),
    }
}

impl Ord for SortValue {
    fn cmp(&self, other: &Self) -> Ordering {
        use SortRepr as R;
        match (&self.0, &other.0) {
            (R::Empty, R::Empty) => Ordering::Equal,
            (R::Bool(left), R::Bool(right)) => left.cmp(right),
            (R::Int(left), R::Int(right)) => left.cmp(right),
            (R::Float(left), R::Float(right)) => compare_float(*left, *right),
            (R::Int(left), R::Float(right)) => compare_int_float(*left, *right),
            (R::Float(left), R::Int(right)) => compare_int_float(*right, *left).reverse(),
            (R::Time(left), R::Time(right)) => left.cmp(right),
            (R::Text(left), R::Text(right)) => crate::name_order::NameOrder::current()
                .compare(left, right, true)
                .then_with(|| left.cmp(right)),
            _ => self.rank().cmp(&other.rank()),
        }
    }
}

impl PartialOrd for SortValue {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for SortValue {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for SortValue {}

// --- Template parsing -------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
enum RawSegment<'a> {
    Literal(String),
    Placeholder {
        code: &'a str,
        origin: SourcePosition,
    },
}

/// A character cursor that tracks the byte offset and the line/column.
#[derive(Clone)]
struct Cursor<'a> {
    chars: Chars<'a>,
    offset: usize,
    line: usize,
    column: usize,
}

impl<'a> Cursor<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            chars: text.chars(),
            offset: 0,
            line: 1,
            column: 1,
        }
    }

    fn position(&self) -> SourcePosition {
        SourcePosition::new(self.line, self.column)
    }

    fn peek(&self) -> Option<char> {
        self.chars.clone().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.chars.next()?;
        self.offset += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(ch)
    }

    fn eat(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.bump();
            true
        } else {
            false
        }
    }
}

/// Unexpected end of the text inside a placeholder.
struct Eof;

fn parse(source: &str) -> Result<Vec<RawSegment<'_>>, ScriptError> {
    let mut segments = Vec::new();
    let mut literal = String::new();
    let mut cursor = Cursor::new(source);
    while let Some(ch) = cursor.peek() {
        let position = cursor.position();
        cursor.bump();
        match ch {
            '{' if cursor.eat('{') => literal.push('{'),
            '}' if cursor.eat('}') => literal.push('}'),
            '}' => return Err(ScriptError::UnmatchedBrace { position }),
            '{' => {
                let origin = cursor.position();
                let start = cursor.offset;
                if scan_code(&mut cursor, '{', '}').is_err() {
                    return Err(ScriptError::UnterminatedPlaceholder { position });
                }
                // `scan_code` consumed the closing brace.
                let code = &source[start..cursor.offset - 1];
                if code.trim().is_empty() {
                    return Err(ScriptError::EmptyPlaceholder { position });
                }
                if !literal.is_empty() {
                    segments.push(RawSegment::Literal(std::mem::take(&mut literal)));
                }
                segments.push(RawSegment::Placeholder { code, origin });
            }
            other => literal.push(other),
        }
    }
    if !literal.is_empty() {
        segments.push(RawSegment::Literal(literal));
    }
    Ok(segments)
}

/// Byte offset of the `close` that ends Rhai `code`, which starts just after an `open`
/// (so nested `open`/`close` pairs, strings, characters and comments are skipped).
/// `None` when the code is not closed. Used by the rename masks (`[=expression]`).
pub(crate) fn find_closing(code: &str, open: char, close: char) -> Option<usize> {
    let mut cursor = Cursor::new(code);
    scan_code(&mut cursor, open, close).ok()?;
    // `scan_code` consumed the closing character, which is one byte long.
    Some(cursor.offset - close.len_utf8())
}

/// Consumes Rhai code up to and including the `close` that closes the current
/// `open` ... `close` pair.
fn scan_code(cursor: &mut Cursor<'_>, open: char, close: char) -> Result<(), Eof> {
    let mut depth = 0_usize;
    loop {
        let ch = cursor.bump().ok_or(Eof)?;
        match ch {
            ch if ch == open => depth += 1,
            ch if ch == close && depth == 0 => return Ok(()),
            ch if ch == close => depth -= 1,
            '"' | '\'' => scan_quoted(cursor, ch)?,
            '`' => scan_backtick(cursor)?,
            '#' => {
                let mut hashes = 1;
                while cursor.eat('#') {
                    hashes += 1;
                }
                if cursor.eat('"') {
                    scan_raw(cursor, hashes)?;
                }
            }
            '/' if cursor.eat('/') => while cursor.bump().ok_or(Eof)? != '\n' {},
            '/' if cursor.eat('*') => scan_block_comment(cursor)?,
            _ => {}
        }
    }
}

/// A `"…"` string or `'…'` character after its opening quote: `\` escapes the next
/// character and a doubled quote is a literal quote.
fn scan_quoted(cursor: &mut Cursor<'_>, quote: char) -> Result<(), Eof> {
    loop {
        match cursor.bump().ok_or(Eof)? {
            '\\' => {
                cursor.bump().ok_or(Eof)?;
            }
            // A doubled quote is literal and continues the string.
            ch if ch == quote && !cursor.eat(quote) => return Ok(()),
            _ => {}
        }
    }
}

/// A `` `…` `` string after its opening backtick: no escapes except `\$`, a doubled
/// backtick is literal and `${…}` contains code.
fn scan_backtick(cursor: &mut Cursor<'_>) -> Result<(), Eof> {
    loop {
        match cursor.bump().ok_or(Eof)? {
            '`' if !cursor.eat('`') => return Ok(()),
            '\\' if cursor.peek() == Some('$') => {
                cursor.bump();
            }
            '$' if cursor.eat('{') => scan_code(cursor, '{', '}')?,
            _ => {}
        }
    }
}

/// A raw string after `#…#"`: ends at `"` followed by the same number of `#`.
fn scan_raw(cursor: &mut Cursor<'_>, hashes: usize) -> Result<(), Eof> {
    loop {
        if cursor.bump().ok_or(Eof)? == '"' {
            let mut lookahead = cursor.clone();
            if (0..hashes).all(|_| lookahead.eat('#')) {
                *cursor = lookahead;
                return Ok(());
            }
        }
    }
}

/// A (nested) block comment after its opening `/*`.
fn scan_block_comment(cursor: &mut Cursor<'_>) -> Result<(), Eof> {
    let mut depth = 1_usize;
    while depth > 0 {
        match cursor.bump().ok_or(Eof)? {
            '/' if cursor.peek() == Some('*') => {
                cursor.bump();
                depth += 1;
            }
            '*' if cursor.peek() == Some('/') => {
                cursor.bump();
                depth -= 1;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(source: &str) -> Vec<String> {
        parse(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"))
            .into_iter()
            .map(|segment| match segment {
                RawSegment::Literal(text) => format!("L:{text}"),
                RawSegment::Placeholder { code, .. } => format!("P:{code}"),
            })
            .collect()
    }

    #[test]
    fn parses_literals_escapes_and_placeholders() {
        assert_eq!(placeholders(""), Vec::<String>::new());
        assert_eq!(placeholders("plain"), ["L:plain"]);
        assert_eq!(placeholders("{{x}} {{"), ["L:{x} {"]);
        assert_eq!(placeholders("a{size}b"), ["L:a", "P:size", "L:b"]);
        assert_eq!(placeholders("{a}{b}"), ["P:a", "P:b"]);
        assert_eq!(placeholders("{{{x}}}"), ["L:{", "P:x", "L:}"]);
    }

    #[test]
    fn braces_inside_code_do_not_end_a_placeholder() {
        let cases = [
            (r#"{ "}" + name }"#, r#" "}" + name "#),
            (r#"{ "a\"}" }"#, r#" "a\"}" "#),
            (r#"{ "say ""}"" " }"#, r#" "say ""}"" " "#),
            ("{ '}' }", " '}' "),
            (r"{ '\u{7D}' }", r" '\u{7D}' "),
            ("{ `x}${ #{a: 1}.a }}` }", " `x}${ #{a: 1}.a }}` "),
            ("{ `a``}` }", " `a``}` "),
            ("{ `\\${` }", " `\\${` "),
            (r##"{ #"}"# }"##, r##" #"}"# "##),
            (r###"{ ##"}"#}"## }"###, r###" ##"}"#}"## "###),
            (
                "{ if is_dir { 1 } else { 2 } }",
                " if is_dir { 1 } else { 2 } ",
            ),
            ("{ #{ a: #{ b: 1 } }.a.b }", " #{ a: #{ b: 1 } }.a.b "),
            ("{ 1 // } comment\n }", " 1 // } comment\n "),
            ("{ 1 /* } /* } */ } */ }", " 1 /* } /* } */ } */ "),
        ];
        for (source, code) in cases {
            assert_eq!(placeholders(source), [format!("P:{code}")], "{source}");
        }
    }

    #[test]
    fn parse_errors_have_positions() {
        let error = |source| parse(source).err();
        assert_eq!(
            error("ab\ncd{ size"),
            Some(ScriptError::UnterminatedPlaceholder {
                position: SourcePosition::new(2, 3)
            })
        );
        assert_eq!(
            error(r#"{ "}" "#),
            Some(ScriptError::UnterminatedPlaceholder {
                position: SourcePosition::new(1, 1)
            })
        );
        assert_eq!(
            error("{ /* } "),
            Some(ScriptError::UnterminatedPlaceholder {
                position: SourcePosition::new(1, 1)
            })
        );
        assert_eq!(
            error("x}"),
            Some(ScriptError::UnmatchedBrace {
                position: SourcePosition::new(1, 2)
            })
        );
        assert_eq!(
            error("é{ }"),
            Some(ScriptError::EmptyPlaceholder {
                position: SourcePosition::new(1, 2)
            })
        );
    }

    #[test]
    fn sort_values_have_a_total_order() {
        use SortRepr as R;
        let value = SortValue;
        let expected = [
            R::Empty,
            R::Bool(false),
            R::Bool(true),
            R::Float(-1.0e300),
            R::Float(2.5),
            R::Int(3),
            R::Int(i64::MAX),
            R::Float(f64::NAN),
            R::Time(SystemTime::UNIX_EPOCH),
            R::Text("File2".into()),
            R::Text("file2".into()),
            R::Text("file10".into()),
        ];
        let mut values: Vec<SortValue> = expected.iter().rev().cloned().map(value).collect();
        values.swap(0, 5);
        values.swap(3, 9);
        values.sort();
        for (index, (sorted, want)) in values.iter().zip(&expected).enumerate() {
            assert_eq!(sorted.cmp(&value(want.clone())), Ordering::Equal, "{index}");
            assert_eq!(format!("{:?}", sorted.0), format!("{want:?}"), "{index}");
        }
        for left in &values {
            for right in &values {
                assert_eq!(left.cmp(right), right.cmp(left).reverse());
            }
        }
        assert_eq!(value(R::Int(2)), value(R::Float(2.0)));
        assert!(value(R::Int(2)) < value(R::Float(2.5)));
        assert!(value(R::Int(-2)) > value(R::Float(-2.5)));
        assert!(value(R::Int(i64::MAX)) < value(R::Float(9.3e18)));
        assert!(value(R::Int(i64::MIN)) > value(R::Float(-9.3e18)));
        assert!(SortValue::empty().is_empty());
    }
}
