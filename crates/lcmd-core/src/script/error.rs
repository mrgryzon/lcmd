//! Typed script errors with positions.

use std::fmt;

use crate::i18n::{Fill, gettext};
use rhai::{EvalAltResult, ParseError, ParseErrorType, Position};

/// A 1-based line and column (in characters) in the source the user wrote: the whole
/// template for template placeholders, the expression otherwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourcePosition {
    pub line: usize,
    pub column: usize,
}

impl SourcePosition {
    pub const fn new(line: usize, column: usize) -> Self {
        Self { line, column }
    }

    /// Maps a Rhai position inside a snippet that starts at `self` to the outer source.
    pub(crate) fn offset(self, inner: Position) -> Option<Self> {
        let line = inner.line()?;
        let column = inner.position().unwrap_or(1).max(1);
        Some(if line <= 1 {
            Self::new(self.line, self.column + column - 1)
        } else {
            Self::new(self.line + line - 1, column)
        })
    }
}

impl fmt::Display for SourcePosition {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Translators: a position in the user's script or template; {line} and {column}
        // are numbers.
        formatter.write_str(
            &gettext("line {line}, column {column}")
                .fill(&[("line", &self.line), ("column", &self.column)]),
        )
    }
}

/// A sandbox limit that stopped a script.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ScriptLimit {
    /// Too many operations (e.g. an endless loop).
    Operations,
    StringSize,
    ArraySize,
    MapSize,
    /// Function calls nested too deeply (e.g. endless recursion).
    CallLevels,
    /// Expressions nested too deeply.
    ExpressionDepth,
    Variables,
    Functions,
    /// Another data size limit.
    DataSize,
    /// The script ran longer than its time limit (user command scripts).
    Time,
}

impl fmt::Display for ScriptLimit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Translators: the reason a user script was stopped by a safety limit.
        formatter.write_str(&match self {
            Self::Operations => gettext("too many operations"),
            Self::StringSize => gettext("string too long"),
            Self::ArraySize => gettext("array too large"),
            Self::MapSize => gettext("map too large"),
            Self::CallLevels => gettext("function calls nested too deeply"),
            Self::ExpressionDepth => gettext("expression nested too deeply"),
            Self::Variables => gettext("too many variables"),
            Self::Functions => gettext("too many functions"),
            Self::DataSize => gettext("data too large"),
            Self::Time => gettext("it ran too long"),
        })
    }
}

/// An error compiling or running a script or template.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScriptError {
    /// The expression does not parse (including undefined variables and disabled
    /// symbols such as `eval`).
    Syntax {
        message: String,
        position: Option<SourcePosition>,
    },
    /// A template `{` placeholder without its closing `}` (`position` is the `{`).
    UnterminatedPlaceholder { position: SourcePosition },
    /// A `}` outside a placeholder; literal braces are written `{{` and `}}`.
    UnmatchedBrace { position: SourcePosition },
    /// `{}` or a placeholder with only white space.
    EmptyPlaceholder { position: SourcePosition },
    /// A sandbox limit stopped the script.
    Limit {
        limit: ScriptLimit,
        position: Option<SourcePosition>,
    },
    /// Any other evaluation error (type mismatch, unknown function, …).
    Runtime {
        message: String,
        position: Option<SourcePosition>,
    },
    /// The user cancelled the script (its Cancel button, or a question or a
    /// confirmation it asked).
    Cancelled,
}

impl fmt::Display for ScriptError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            // Translators: {message} is the parser's explanation (in English); the
            // variants with " at {position}" add where the error is, e.g. "line 1, column 5".
            Self::Syntax {
                message,
                position: Some(position),
            } => gettext("syntax error at {position}: {message}")
                .fill(&[("position", position), ("message", message)]),
            Self::Syntax {
                message,
                position: None,
            } => gettext("syntax error: {message}").fill(&[("message", message)]),
            // Translators: {position} is a place such as "line 1, column 5".
            Self::UnterminatedPlaceholder { position } => {
                gettext("unterminated placeholder starting at {position}")
                    .fill(&[("position", position)])
            }
            // Translators: {position} is a place such as "line 1, column 5". The quoted
            // characters are literal braces and must stay unchanged.
            Self::UnmatchedBrace { position } => {
                gettext("unmatched '}' at {position} (write '}}' for a literal brace)")
                    .fill(&[("position", position)])
            }
            // Translators: {position} is a place such as "line 1, column 5". The quoted
            // characters are literal braces and must stay unchanged.
            Self::EmptyPlaceholder { position } => {
                gettext("empty placeholder at {position} (write '{{}}' for literal braces)")
                    .fill(&[("position", position)])
            }
            // Translators: {limit} is a reason such as "too many operations".
            Self::Limit {
                limit,
                position: Some(position),
            } => gettext("script stopped at {position}: {limit}")
                .fill(&[("position", position), ("limit", limit)]),
            Self::Limit {
                limit,
                position: None,
            } => gettext("script stopped: {limit}").fill(&[("limit", limit)]),
            // Translators: {message} is the interpreter's explanation (in English).
            Self::Runtime {
                message,
                position: Some(position),
            } => gettext("script error at {position}: {message}")
                .fill(&[("position", position), ("message", message)]),
            Self::Runtime {
                message,
                position: None,
            } => gettext("script error: {message}").fill(&[("message", message)]),
            Self::Cancelled => gettext("the script was cancelled"),
        };
        formatter.write_str(&text)
    }
}

impl std::error::Error for ScriptError {}

impl ScriptError {
    /// Where the error happened, if known.
    pub fn position(&self) -> Option<SourcePosition> {
        match self {
            Self::Syntax { position, .. }
            | Self::Limit { position, .. }
            | Self::Runtime { position, .. } => *position,
            Self::UnterminatedPlaceholder { position }
            | Self::UnmatchedBrace { position }
            | Self::EmptyPlaceholder { position } => Some(*position),
            Self::Cancelled => None,
        }
    }

    pub(crate) fn from_parse(error: &ParseError, origin: SourcePosition) -> Self {
        let position = origin.offset(error.position());
        match error.err_type() {
            ParseErrorType::ExprTooDeep => Self::Limit {
                limit: ScriptLimit::ExpressionDepth,
                position,
            },
            ParseErrorType::TooManyFunctions => Self::Limit {
                limit: ScriptLimit::Functions,
                position,
            },
            ParseErrorType::LiteralTooLarge(..) => Self::Limit {
                limit: ScriptLimit::DataSize,
                position,
            },
            other => Self::Syntax {
                message: other.to_string(),
                position,
            },
        }
    }

    pub(crate) fn from_eval(error: EvalAltResult, origin: SourcePosition) -> Self {
        let position = origin.offset(error.position());
        if let Some(token) = terminated(&error) {
            return if token == TERMINATED_BY_TIME {
                Self::Limit {
                    limit: ScriptLimit::Time,
                    position,
                }
            } else {
                Self::Cancelled
            };
        }
        let limit = limit_of(&error);
        if let Some(limit) = limit {
            return Self::Limit { limit, position };
        }
        let mut error = error;
        let _ = error.take_position();
        Self::Runtime {
            message: error.to_string(),
            position,
        }
    }
}

/// The token a script stopped with when its time limit ran out (any other token
/// means it was cancelled).
pub(crate) const TERMINATED_BY_TIME: &str = "time";

/// The token of a script stopped by its host (`on_progress` or a function),
/// also when the stop happened inside a function the script defined.
fn terminated(error: &EvalAltResult) -> Option<String> {
    match error {
        EvalAltResult::ErrorTerminated(token, _) => Some(
            token
                .read_lock::<rhai::ImmutableString>()
                .map(|text| text.to_string())
                .unwrap_or_default(),
        ),
        EvalAltResult::ErrorInFunctionCall(_, _, inner, _) => terminated(inner),
        _ => None,
    }
}

fn limit_of(error: &EvalAltResult) -> Option<ScriptLimit> {
    match error {
        EvalAltResult::ErrorTooManyOperations(..) => Some(ScriptLimit::Operations),
        EvalAltResult::ErrorStackOverflow(..) => Some(ScriptLimit::CallLevels),
        EvalAltResult::ErrorTooManyVariables(..) => Some(ScriptLimit::Variables),
        EvalAltResult::ErrorDataTooLarge(what, ..) => {
            let what = what.to_ascii_lowercase();
            Some(if what.contains("string") {
                ScriptLimit::StringSize
            } else if what.contains("array") {
                ScriptLimit::ArraySize
            } else if what.contains("map") {
                ScriptLimit::MapSize
            } else {
                ScriptLimit::DataSize
            })
        }
        // A limit hit inside a function is reported as the limit itself.
        EvalAltResult::ErrorInFunctionCall(_, _, inner, _) => limit_of(inner),
        _ => None,
    }
}
