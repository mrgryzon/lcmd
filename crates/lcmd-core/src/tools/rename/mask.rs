//! Rename masks: the placeholder language of the name and extension masks.
//!
//! A mask is text with `[…]` placeholders; everything else is copied. The syntax
//! follows Total Commander's multi-rename tool, plus `[=expression]` (Rhai); see
//! `docs/MULTI_RENAME.md` for the user reference. Positions count characters (Unicode
//! scalar values), not graphemes.
//!
//! [`Mask::compile`] parses and compiles a mask once; [`Mask::render`] evaluates it
//! for one file. A `[` that does not start a placeholder must be written `[[]` (and a
//! `]` as `[]]`); bracket text that is neither a placeholder nor looks like one
//! (`[2020]`, `[Final]`) is copied unchanged.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use rhai::{Dynamic, ImmutableString};
use thiserror::Error;

use super::counter::{CounterRef, RenameCounter};
use super::media::MediaOutcome;
use crate::Entry;
use crate::i18n::{Fill, gettext};
use crate::metadata::{MediaDetails, MediaField, MetadataDateTime};
use crate::script::{
    Expression, NAIVE_DATE_PATTERN, ScriptEngine, ScriptError, ScriptMedia, SourcePosition,
    TimeFormatter, find_closing, format_civil, naive_civil,
};

/// Variables of `[=expression]` on top of the entry API: the current counter value,
/// the 0-based position of the item and the original file name.
pub(crate) const MASK_VARIABLES: &[&str] = &["counter", "index", "original", "media"];

/// A mask that does not parse or compile; positions are 1-based character columns.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum MaskError {
    /// A `[` without a closing `]` (write `[[]` for a literal `[`).
    #[error("{}", self.text())]
    Unterminated { column: usize },
    /// A placeholder that starts like a known one but is malformed.
    #[error("{}", self.text())]
    InvalidPlaceholder { text: String, column: usize },
    /// A `[=expression]` that does not compile; `source` positions are in the mask.
    #[error("{}", self.text())]
    Expression {
        column: usize,
        #[source]
        source: ScriptError,
    },
}

impl MaskError {
    /// The user-facing message (translated through [`crate::i18n`]).
    fn text(&self) -> String {
        match self {
            // Translators: the quoted brackets are literal characters and must stay.
            // {column} is a character position in the mask.
            Self::Unterminated { column } => {
                gettext("unterminated '[' at column {column} (write '[[]' for a literal '[')")
                    .fill(&[("column", column)])
            }
            // Translators: {text} is the placeholder the user wrote, {column} a character
            // position in the mask.
            Self::InvalidPlaceholder { text, column } => {
                gettext("invalid placeholder [{text}] at column {column}")
                    .fill(&[("text", text), ("column", column)])
            }
            // Translators: {column} is a character position in the mask, {error} the
            // reason the expression is invalid.
            Self::Expression { column, source } => {
                gettext("invalid expression in the mask (placeholder at column {column}): {error}")
                    .fill(&[("column", column), ("error", source)])
            }
        }
    }

    /// Column (1-based, in characters) of the placeholder's `[`.
    pub fn column(&self) -> usize {
        match self {
            Self::Unterminated { column }
            | Self::InvalidPlaceholder { column, .. }
            | Self::Expression { column, .. } => *column,
        }
    }
}

/// A position in a range: the `n`-th character, counting from the end when
/// `from_end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pos {
    n: usize,
    from_end: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RangeEnd {
    To(Pos),
    Length(usize),
    Rest,
}

/// A character range `[N2-5]`, `[N2,5]`, `[N2-]`, `[N-8,5]`, `[N-8-5]`, `[N2--5]`,
/// `[N-5-]`; counting starts at 1, out-of-range values are clamped. After a start
/// counted from the end (`-8`) a plain end number (`-8-5`) counts from the end too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    start: Pos,
    end: RangeEnd,
}

fn parse_pos(text: &str) -> Option<(Pos, &str)> {
    let (from_end, text) = text
        .strip_prefix('-')
        .map_or((false, text), |rest| (true, rest));
    let end = text
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(text.len());
    if end == 0 {
        return None;
    }
    let n = text[..end].parse().ok()?;
    Some((Pos { n, from_end }, &text[end..]))
}

impl Range {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (start, rest) = parse_pos(text)?;
        let end = if let Some(length) = rest.strip_prefix(',') {
            let (pos, tail) = parse_pos(length)?;
            if pos.from_end || !tail.is_empty() {
                return None;
            }
            RangeEnd::Length(pos.n)
        } else {
            let tail = rest.strip_prefix('-')?;
            if tail.is_empty() {
                RangeEnd::Rest
            } else {
                let (mut pos, tail) = parse_pos(tail)?;
                if !tail.is_empty() {
                    return None;
                }
                // `-8-5` runs from the 8th-last to the 5th-last character.
                pos.from_end |= start.from_end;
                RangeEnd::To(pos)
            }
        };
        Some(Self { start, end })
    }

    pub(crate) fn apply(&self, text: &str) -> String {
        let chars = text.chars().collect::<Vec<_>>();
        let len = chars.len();
        let start = if self.start.from_end {
            len.saturating_sub(self.start.n.max(1))
        } else {
            (self.start.n.max(1) - 1).min(len)
        };
        let end = match self.end {
            RangeEnd::Rest => len,
            RangeEnd::Length(count) => start.saturating_add(count),
            RangeEnd::To(pos) if pos.from_end => (len + 1).saturating_sub(pos.n.max(1)),
            RangeEnd::To(pos) => pos.n,
        }
        .min(len);
        if end <= start {
            String::new()
        } else {
            chars[start..end].iter().collect()
        }
    }
}

fn slice(text: &str, range: Option<Range>) -> String {
    range.map_or_else(|| text.to_owned(), |range| range.apply(text))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DateKind {
    /// `[d]`: locale date, `/` replaced with `-`.
    Date,
    /// `[t]`: locale time, `:` replaced with `.`.
    Time,
    Year4,
    Year2,
    Month,
    Day,
    Hour,
    Minute,
    Second,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CaseMode {
    #[default]
    Keep,
    Upper,
    Lower,
    /// First letter of each word upper-case, the rest lower-case.
    Words,
}

#[derive(Clone, Debug)]
enum Token {
    Literal(String),
    Name(Option<Range>),
    Extension(Option<Range>),
    Parent(Option<Range>),
    Grandparent(Option<Range>),
    /// `[2-5]`: characters of the whole name including the extension.
    Whole(Range),
    Counter(CounterRef),
    Date(DateKind),
    Case(CaseMode),
    Expression(Expression, MediaUse),
    /// `[=media.field]` with its optional format and fallback text.
    Media {
        field: MediaField,
        spec: MediaSpec,
        fallback: Option<String>,
    },
}

/// The part after `:` of a `[=media.field:…]` placeholder.
#[derive(Clone, Debug)]
enum MediaSpec {
    Plain,
    /// `[=media.track:2]`: zero-padded to this many digits.
    Digits(usize),
    Range(Range),
    /// `[=media.date_taken:Y-M-D]`: the letters of the date placeholders.
    Date(Vec<DatePart>),
}

#[derive(Clone, Debug)]
enum DatePart {
    Text(String),
    Value(DateKind),
}

/// What an expression or script says about `media`.
#[derive(Clone, Debug, Default)]
pub(crate) struct MediaUse {
    /// The word `media` occurs (also in a comment: then the files are read for
    /// nothing, which is harmless).
    pub(crate) used: bool,
    /// The values named as `media.<field>`.
    fields: Vec<MediaField>,
}

impl MediaUse {
    pub(crate) fn scan(source: &str) -> Self {
        let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
        let mut found = Self::default();
        for (at, word) in source.match_indices("media") {
            let rest = &source[at + word.len()..];
            if source[..at].chars().next_back().is_some_and(is_word)
                || rest.chars().next().is_some_and(is_word)
            {
                continue;
            }
            found.used = true;
            if let Some(rest) = rest.strip_prefix('.') {
                let end = rest.find(|ch| !is_word(ch)).unwrap_or(rest.len());
                if let Some(field) = MediaField::from_key(&rest[..end]) {
                    found.fields.push(field);
                }
            }
        }
        found
    }

    /// Why the file is skipped when an expression that uses `media` gave
    /// nothing (`unit`), an empty text or an error (`failed`): the first named
    /// value the file lacks. `None`: the result counts as it is.
    pub(crate) fn skip_reason(&self, media: &MediaOutcome, unit: bool) -> Option<String> {
        if !self.used {
            return None;
        }
        let details = match media {
            Ok(details) => details,
            Err(reason) => return Some(reason.clone()),
        };
        let values = ScriptMedia(Arc::clone(details));
        match self.fields.iter().find(|field| values.is_absent(**field)) {
            Some(field) => Some(gettext(field.missing_message())),
            None if unit && self.fields.is_empty() => {
                Some(gettext("The expression has no value for this file"))
            }
            None => None,
        }
    }
}

/// Why a mask gave no name.
#[derive(Debug, Error)]
pub(crate) enum RenderError {
    #[error("{0}")]
    Script(#[from] ScriptError),
    /// The file lacks a value the mask needs: the file keeps its name.
    #[error("{0}")]
    Missing(String),
    /// The details were not read before the plan was built.
    #[error("{}", gettext("The photo, music and video details have not been read"))]
    NotRead,
}

/// A parsed and compiled mask.
#[derive(Clone, Debug)]
pub struct Mask {
    source: String,
    tokens: Vec<Token>,
}

/// What a mask is evaluated for.
pub(crate) struct MaskContext<'a> {
    /// Name without extension, extension, and the whole name (current step input).
    pub name: &'a str,
    pub extension: &'a str,
    pub full: &'a str,
    /// Names of the parent and the grandparent directory.
    pub parent: &'a str,
    pub grandparent: &'a str,
    pub time: Option<SystemTime>,
    pub index: usize,
    pub counter: &'a RenameCounter,
    pub entry: &'a Entry,
    /// The file name before the first step.
    pub original: &'a str,
    pub formatter: &'a dyn TimeFormatter,
    /// `None`: not read (masks that use `media` then fail).
    pub media: Option<&'a MediaOutcome>,
}

impl Mask {
    /// Parses `source` and compiles its expressions.
    pub fn compile(engine: &ScriptEngine, source: &str) -> Result<Self, MaskError> {
        let chars = source.chars().collect::<Vec<_>>();
        let mut tokens = Vec::new();
        let mut literal = String::new();
        let mut index = 0;
        while index < chars.len() {
            let ch = chars[index];
            if ch != '[' {
                literal.push(ch);
                index += 1;
                continue;
            }
            let column = index + 1;
            let next = chars.get(index + 1).copied();
            let after = chars.get(index + 2).copied();
            if let (Some('[' | ']'), Some(']')) = (next, after) {
                literal.push(next.unwrap_or('['));
                index += 3;
                continue;
            }
            let token = if next == Some('=') {
                let code = chars[index + 2..].iter().collect::<String>();
                let Some(end) = find_closing(&code, '[', ']') else {
                    return Err(MaskError::Unterminated { column });
                };
                let expression = &code[..end];
                if expression.trim().is_empty() {
                    return Err(MaskError::InvalidPlaceholder {
                        text: "=".into(),
                        column,
                    });
                }
                let length = 2 + expression.chars().count() + 1;
                let token = match parse_media(expression) {
                    Some(Ok(token)) => token,
                    Some(Err(())) => {
                        return Err(MaskError::InvalidPlaceholder {
                            text: format!("={expression}"),
                            column,
                        });
                    }
                    None => {
                        let compiled = Expression::compile_with(
                            engine,
                            expression,
                            SourcePosition::new(1, column + 2),
                            MASK_VARIABLES,
                        )
                        .map_err(|source| MaskError::Expression { column, source })?;
                        Token::Expression(compiled, MediaUse::scan(expression))
                    }
                };
                index += length;
                token
            } else {
                let Some(close) = chars[index + 1..].iter().position(|ch| *ch == ']') else {
                    return Err(MaskError::Unterminated { column });
                };
                let body = chars[index + 1..index + 1 + close]
                    .iter()
                    .collect::<String>();
                match parse_placeholder(&body) {
                    Ok(Some(token)) => {
                        index += close + 2;
                        token
                    }
                    Ok(None) => {
                        // Not a placeholder: the `[` is literal; scan on after it.
                        literal.push('[');
                        index += 1;
                        continue;
                    }
                    Err(()) => {
                        return Err(MaskError::InvalidPlaceholder { text: body, column });
                    }
                }
            };
            if !literal.is_empty() {
                tokens.push(Token::Literal(std::mem::take(&mut literal)));
            }
            tokens.push(token);
        }
        if !literal.is_empty() {
            tokens.push(Token::Literal(literal));
        }
        Ok(Self {
            source: source.to_owned(),
            tokens,
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// True when the mask contains `[P]` (with or without a range).
    pub fn uses_parent(&self) -> bool {
        self.tokens
            .iter()
            .any(|token| matches!(token, Token::Parent(_)))
    }

    /// True when the mask contains `[G]`.
    pub fn uses_grandparent(&self) -> bool {
        self.tokens
            .iter()
            .any(|token| matches!(token, Token::Grandparent(_)))
    }

    /// True when the mask contains `[E]` (with or without a range).
    pub fn uses_extension(&self) -> bool {
        self.tokens
            .iter()
            .any(|token| matches!(token, Token::Extension(_)))
    }

    /// True when the mask needs photo, music or video details.
    pub fn uses_media(&self) -> bool {
        self.tokens.iter().any(|token| match token {
            Token::Media { .. } => true,
            Token::Expression(_, media) => media.used,
            _ => false,
        })
    }

    pub(crate) fn render(&self, context: &MaskContext<'_>) -> Result<String, RenderError> {
        let mut out = Output::default();
        for token in &self.tokens {
            match token {
                Token::Literal(text) => out.push(text),
                Token::Name(range) => out.push(&slice(context.name, *range)),
                Token::Extension(range) => out.push(&slice(context.extension, *range)),
                Token::Parent(range) => out.push(&slice(context.parent, *range)),
                Token::Grandparent(range) => out.push(&slice(context.grandparent, *range)),
                Token::Whole(range) => out.push(&range.apply(context.full)),
                Token::Counter(counter) => {
                    out.push(&counter.render(context.counter, context.index));
                }
                Token::Date(kind) => out.push(&date_text(*kind, context)),
                Token::Case(mode) => out.set_mode(*mode),
                Token::Expression(expression, media) => {
                    let outcome = match context.media {
                        _ if !media.used => None,
                        Some(outcome) => Some(outcome),
                        None => return Err(RenderError::NotRead),
                    };
                    let variables = [
                        Dynamic::from_int(CounterRef::numeric(context.counter, context.index)),
                        Dynamic::from_int(i64::try_from(context.index).unwrap_or(i64::MAX)),
                        Dynamic::from(ImmutableString::from(context.original)),
                        media_variable(outcome),
                    ];
                    let result = expression
                        .eval_with(context.entry, &variables)
                        .map(|value| (value.is_unit(), expression.display(&value)));
                    let nothing = result.as_ref().map_or(true, |(_, text)| text.is_empty());
                    if nothing
                        && let Some(outcome) = outcome
                        && let Some(reason) =
                            media.skip_reason(outcome, result.as_ref().is_ok_and(|r| r.0))
                    {
                        return Err(RenderError::Missing(reason));
                    }
                    out.push(&result?.1);
                }
                Token::Media {
                    field,
                    spec,
                    fallback,
                } => {
                    let outcome = context.media.ok_or(RenderError::NotRead)?;
                    let text = outcome
                        .as_ref()
                        .ok()
                        .and_then(|details| media_text(details, *field, spec, context.formatter));
                    match (text, fallback) {
                        (Some(text), _) => out.push(&text),
                        (None, Some(fallback)) => out.push(fallback),
                        (None, None) => {
                            return Err(RenderError::Missing(match outcome {
                                Ok(_) => gettext(field.missing_message()),
                                Err(reason) => reason.clone(),
                            }));
                        }
                    }
                }
            }
        }
        Ok(out.text)
    }
}

fn date_text(kind: DateKind, context: &MaskContext<'_>) -> String {
    let Some(time) = context.time else {
        return String::new();
    };
    let formatter = context.formatter;
    match kind {
        DateKind::Date => formatter.date_text(time).replace('/', "-"),
        DateKind::Time => formatter.time_text(time).replace(':', "."),
        _ => {
            let civil = formatter.civil(time);
            match kind {
                DateKind::Year4 => format!("{:04}", civil.year),
                DateKind::Year2 => format!("{:02}", civil.year.rem_euclid(100)),
                DateKind::Month => format!("{:02}", civil.month),
                DateKind::Day => format!("{:02}", civil.day),
                DateKind::Hour => format!("{:02}", civil.hour),
                DateKind::Minute => format!("{:02}", civil.minute),
                _ => format!("{:02}", civil.second),
            }
        }
    }
}

/// The `media` variable: every value `()` when there are no details.
pub(crate) fn media_variable(outcome: Option<&MediaOutcome>) -> Dynamic {
    Dynamic::from(ScriptMedia(
        outcome
            .and_then(|outcome| outcome.as_ref().ok())
            .map(Arc::clone)
            .unwrap_or_default(),
    ))
}

/// "3.25", or "1.02.03" from an hour on (no colons: the text is for a name).
fn duration_text(duration: Duration) -> String {
    let total = duration.as_secs();
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}.{minutes:02}.{seconds:02}")
    } else {
        format!("{minutes}.{seconds:02}")
    }
}

/// `date` formatted like the date placeholders format a modification time.
fn naive_date_text(
    parts: &[DatePart],
    date: &MetadataDateTime,
    formatter: &dyn TimeFormatter,
) -> String {
    let civil = naive_civil(date);
    parts
        .iter()
        .map(|part| match part {
            DatePart::Text(text) => text.clone(),
            DatePart::Value(DateKind::Date) => formatter.civil_date_text(&civil).replace('/', "-"),
            DatePart::Value(DateKind::Time) => formatter.civil_time_text(&civil).replace(':', "."),
            DatePart::Value(kind) => format_civil(
                &civil,
                0,
                match kind {
                    DateKind::Year4 => "%Y",
                    DateKind::Year2 => "%y",
                    DateKind::Month => "%m",
                    DateKind::Day => "%d",
                    DateKind::Hour => "%H",
                    DateKind::Minute => "%M",
                    _ => "%S",
                },
            ),
        })
        .collect()
}

/// The value of `field` as the placeholder writes it; `None` when absent.
fn media_text(
    details: &MediaDetails,
    field: MediaField,
    spec: &MediaSpec,
    formatter: &dyn TimeFormatter,
) -> Option<String> {
    let text = match field {
        MediaField::DateTaken => {
            let date = details.date_taken.as_ref()?;
            match spec {
                MediaSpec::Date(parts) => return Some(naive_date_text(parts, date, formatter)),
                _ => format_civil(&naive_civil(date), 0, NAIVE_DATE_PATTERN),
            }
        }
        MediaField::CameraMake => details.camera_make.clone()?,
        MediaField::CameraModel => details.camera_model.clone()?,
        MediaField::Width => details.width?.to_string(),
        MediaField::Height => details.height?.to_string(),
        MediaField::Artist => details.artist.clone()?,
        MediaField::Album => details.album.clone()?,
        MediaField::Title => details.title.clone()?,
        MediaField::Track => details.track?.to_string(),
        MediaField::Disc => details.disc?.to_string(),
        MediaField::Year => details.year?.to_string(),
        MediaField::Genre => details.genre.clone()?,
        MediaField::Duration => duration_text(details.duration?),
    };
    Some(match spec {
        MediaSpec::Digits(digits) => format!("{text:0>digits$}"),
        MediaSpec::Range(range) => range.apply(&text),
        MediaSpec::Plain | MediaSpec::Date(_) => text,
    })
}

/// The letters of the date placeholders (also doubled, as in `YYYY-MM-DD`);
/// anything that is not a letter is copied.
fn parse_date_spec(spec: &str) -> Option<Vec<DatePart>> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut chars = spec.chars().peekable();
    while let Some(ch) = chars.next() {
        if !ch.is_alphabetic() {
            text.push(ch);
            continue;
        }
        let mut run = 1;
        while chars.next_if_eq(&ch).is_some() {
            run += 1;
        }
        let kind = match (ch, run) {
            ('Y', 1 | 4) => DateKind::Year4,
            ('Y', 2) => DateKind::Year2,
            ('M', 1 | 2) => DateKind::Month,
            ('D', 1 | 2) => DateKind::Day,
            ('h', 1 | 2) => DateKind::Hour,
            ('m', 1 | 2) => DateKind::Minute,
            ('s', 1 | 2) => DateKind::Second,
            ('d', 1) => DateKind::Date,
            ('t', 1) => DateKind::Time,
            _ => return None,
        };
        if !text.is_empty() {
            parts.push(DatePart::Text(std::mem::take(&mut text)));
        }
        parts.push(DatePart::Value(kind));
    }
    if !text.is_empty() {
        parts.push(DatePart::Text(text));
    }
    (!parts.is_empty()).then_some(parts)
}

/// `media.field[:spec][ ?? "text"]`, the body of a `[=…]`. `None`: something
/// else, a Rhai expression; `Err`: a malformed format after `:`.
fn parse_media(body: &str) -> Option<Result<Token, ()>> {
    let rest = body.trim().strip_prefix("media.")?;
    let end = rest
        .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .unwrap_or(rest.len());
    let field = MediaField::from_key(&rest[..end])?;
    let rest = &rest[end..];
    let (spec, fallback) = rest
        .split_once("??")
        .map_or((rest, None), |(spec, fallback)| (spec, Some(fallback)));
    let spec = spec.trim();
    let formatted = spec.strip_prefix(':');
    if formatted.is_none() && !spec.is_empty() {
        return None;
    }
    let fallback = match fallback.map(str::trim) {
        None => None,
        Some(literal) => {
            let text = ['"', '\''].iter().find_map(|&quote| {
                literal
                    .strip_prefix(quote)?
                    .strip_suffix(quote)
                    .filter(|text| !text.contains([quote, '\\']))
            });
            match text {
                Some(text) => Some(text.to_owned()),
                None if formatted.is_some() => return Some(Err(())),
                None => return None,
            }
        }
    };
    let spec = match formatted {
        None => Some(MediaSpec::Plain),
        Some(spec) if field == MediaField::DateTaken => parse_date_spec(spec).map(MediaSpec::Date),
        Some(spec) if spec.bytes().all(|byte| byte.is_ascii_digit()) => {
            let numeric = matches!(
                field,
                MediaField::Width
                    | MediaField::Height
                    | MediaField::Track
                    | MediaField::Disc
                    | MediaField::Year
            );
            spec.parse()
                .ok()
                .filter(|digits| numeric && (1..=20).contains(digits))
                .map(MediaSpec::Digits)
        }
        Some(spec) => Range::parse(spec).map(MediaSpec::Range),
    };
    Some(
        spec.map(|spec| Token::Media {
            field,
            spec,
            fallback,
        })
        .ok_or(()),
    )
}

/// The result being built; the case mode applies to everything appended after it.
#[derive(Default)]
struct Output {
    text: String,
    mode: CaseMode,
    word_start: bool,
}

impl Output {
    fn set_mode(&mut self, mode: CaseMode) {
        self.mode = mode;
        self.word_start = true;
    }

    fn push(&mut self, text: &str) {
        match self.mode {
            CaseMode::Keep => self.text.push_str(text),
            CaseMode::Upper => self.text.extend(text.chars().flat_map(char::to_uppercase)),
            CaseMode::Lower => self.text.extend(text.chars().flat_map(char::to_lowercase)),
            CaseMode::Words => {
                for ch in text.chars() {
                    if ch.is_alphanumeric() {
                        if self.word_start {
                            self.text.extend(ch.to_uppercase());
                        } else {
                            self.text.extend(ch.to_lowercase());
                        }
                        self.word_start = false;
                    } else {
                        self.text.push(ch);
                        self.word_start = true;
                    }
                }
            }
        }
    }
}

/// `Ok(None)`: not a placeholder (literal text); `Err`: malformed placeholder.
fn parse_placeholder(body: &str) -> Result<Option<Token>, ()> {
    let Some(first) = body.chars().next() else {
        return Ok(None);
    };
    let rest = &body[first.len_utf8()..];
    let ranged = |make: fn(Option<Range>) -> Token| {
        if rest.is_empty() {
            Ok(Some(make(None)))
        } else {
            Range::parse(rest)
                .map(|range| Some(make(Some(range))))
                .ok_or(())
        }
    };
    let exact = |token: Token| {
        if rest.is_empty() {
            Ok(Some(token))
        } else {
            Err(())
        }
    };
    let result = match first {
        'N' => ranged(Token::Name),
        'E' => ranged(Token::Extension),
        'P' => ranged(Token::Parent),
        'G' => ranged(Token::Grandparent),
        'C' => CounterRef::parse(rest)
            .map(|counter| Some(Token::Counter(counter)))
            .ok_or(()),
        'd' => exact(Token::Date(DateKind::Date)),
        't' => exact(Token::Date(DateKind::Time)),
        'Y' => match body {
            "Y" | "YYYY" => Ok(Some(Token::Date(DateKind::Year4))),
            "YY" => Ok(Some(Token::Date(DateKind::Year2))),
            _ => Err(()),
        },
        'M' => exact(Token::Date(DateKind::Month)),
        'D' => exact(Token::Date(DateKind::Day)),
        'h' => exact(Token::Date(DateKind::Hour)),
        'm' => exact(Token::Date(DateKind::Minute)),
        's' => exact(Token::Date(DateKind::Second)),
        'U' => exact(Token::Case(CaseMode::Upper)),
        'L' => exact(Token::Case(CaseMode::Lower)),
        'F' => exact(Token::Case(CaseMode::Words)),
        'n' => exact(Token::Case(CaseMode::Keep)),
        _ => {
            return Ok(Range::parse(body).map(Token::Whole));
        }
    };
    // A plain word such as `[Final]` or `[Mon]` is text, not a mistyped placeholder.
    if result.is_err() && body.chars().all(char::is_alphabetic) && body.chars().count() > 1 {
        return Ok(None);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::script::{CivilTime, Utc};
    use crate::{Attrs, EntryKind, Location};

    fn entry() -> Entry {
        Entry {
            name: "x".into(),
            location: Location::local("/x"),
            kind: EntryKind::File,
            size: Some(1234),
            modified: Some(UNIX_EPOCH),
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        }
    }

    fn engine() -> ScriptEngine {
        ScriptEngine::new()
    }

    /// Renders `mask` for `/grand/parent/<file>` at `index`.
    fn render_with(mask: &str, file: &str, index: usize, time: Option<SystemTime>) -> String {
        let engine = engine();
        let mask = Mask::compile(&engine, mask).unwrap_or_else(|e| panic!("{mask}: {e}"));
        let (name, extension) = super::super::split_name(file);
        let entry = entry();
        mask.render(&MaskContext {
            name,
            extension,
            full: file,
            parent: "parent",
            grandparent: "grand",
            time,
            index,
            counter: &RenameCounter::default(),
            entry: &entry,
            original: file,
            formatter: &Utc,
            media: None,
        })
        .unwrap_or_else(|e| panic!("{e}"))
    }

    fn render(mask: &str, file: &str) -> String {
        render_with(mask, file, 0, Some(UNIX_EPOCH))
    }

    #[test]
    fn name_extension_parent_and_grandparent() {
        assert_eq!(render("[N]", "report.final.pdf"), "report.final");
        assert_eq!(render("[E]", "report.final.pdf"), "pdf");
        assert_eq!(render("[P]", "a.txt"), "parent");
        assert_eq!(render("[G]", "a.txt"), "grand");
        assert_eq!(render("[N].[E]", "a.txt"), "a.txt");
        assert_eq!(render("[N]", ".bashrc"), ".bashrc");
        assert_eq!(render("x[E]", "noext"), "x");
    }

    #[test]
    fn ranges_of_all_forms() {
        let file = "abcdefghij.txt";
        assert_eq!(render("[N2-5]", file), "bcde");
        assert_eq!(render("[N2,5]", file), "bcdef");
        assert_eq!(render("[N2-]", file), "bcdefghij");
        assert_eq!(render("[N-8,5]", file), "cdefg");
        assert_eq!(render("[N-8-5]", file), "cdef");
        assert_eq!(render("[N2--5]", file), "bcdef");
        assert_eq!(render("[N-5-]", file), "fghij");
        assert_eq!(render("[N1-1]", file), "a");
        assert_eq!(render("[N0-2]", file), "ab");
    }

    #[test]
    fn ranges_clamp_and_can_be_empty() {
        let file = "abcde.txt";
        assert_eq!(render("[N3-99]", file), "cde");
        assert_eq!(render("[N9-12]", file), "");
        assert_eq!(render("[N4-2]", file), "");
        assert_eq!(render("[N-99-2]", file), "abcd");
        assert_eq!(render("[N-99,3]", file), "abc");
        assert_eq!(render("[N2,0]", file), "");
        assert_eq!(render("[N-2-99]", file), "");
        assert_eq!(render("[N2--99]", file), "");
        assert_eq!(render("[N-20-]", file), "abcde");
        assert_eq!(render("[N]", ""), "");
    }

    #[test]
    fn ranges_count_unicode_characters() {
        assert_eq!(render("[N2-3]", "äöüß.txt"), "öü");
        assert_eq!(render("[N-1-]", "añb😀.txt"), "😀");
    }

    #[test]
    fn ranges_for_extension_parent_grandparent_and_whole_name() {
        assert_eq!(render("[E1-2]", "a.markdown"), "ma");
        assert_eq!(render("[E-2-]", "a.markdown"), "wn");
        assert_eq!(render("[P1-3]", "a.txt"), "par");
        assert_eq!(render("[G-2,2]", "a.txt"), "nd");
        assert_eq!(render("[2-5]", "abcdef.txt"), "bcde");
        assert_eq!(render("[-5-]", "abcdef.txt"), "f.txt");
        assert_eq!(render("[8,3]", "abcdef.txt"), "txt");
        assert_eq!(render("[2-5]", "ab"), "b");
    }

    #[test]
    fn counters_use_the_defined_and_inline_forms() {
        assert_eq!(render_with("[C]", "a", 4, None), "005");
        assert_eq!(render_with("[C10+5:3]", "a", 2, None), "020");
        assert_eq!(render_with("[C10]", "a", 1, None), "011");
        assert_eq!(render_with("[C+5]", "a", 1, None), "006");
        assert_eq!(render_with("[C:3]", "a", 0, None), "001");
        assert_eq!(render_with("[Caa+1]", "a", 26, None), "ba");
        assert_eq!(render_with("[C]-[C2]", "a", 0, None), "001-002");
    }

    #[test]
    fn date_and_time_placeholders_use_the_formatter() {
        let time = Some(UNIX_EPOCH + Duration::from_hours(473_352) + Duration::from_secs(3_723));
        assert_eq!(render_with("[Y]-[M]-[D]", "a", 0, time), "2024-01-01");
        assert_eq!(render_with("[YY][YYYY]", "a", 0, time), "242024");
        assert_eq!(render_with("[h][m][s]", "a", 0, time), "010203");
        assert_eq!(render_with("[d]", "a", 0, time), "2024-01-01");
        assert_eq!(render_with("[t]", "a", 0, time), "01.02.03");
        assert_eq!(render_with("[d][Y]", "a", 0, None), "");
    }

    #[test]
    fn date_placeholders_follow_an_injected_formatter() {
        struct Locale;
        impl TimeFormatter for Locale {
            fn civil(&self, time: SystemTime) -> CivilTime {
                let mut civil = CivilTime::utc(time);
                civil.hour = (civil.hour + 2) % 24;
                civil
            }
            fn date_text(&self, _: SystemTime) -> String {
                "31/12/2023".into()
            }
            fn time_text(&self, _: SystemTime) -> String {
                "10:11:12 PM".into()
            }
        }
        let engine = engine();
        let mask = Mask::compile(&engine, "[d]_[t]_[h]").expect("mask");
        let entry = entry();
        let text = mask
            .render(&MaskContext {
                name: "a",
                extension: "",
                full: "a",
                parent: "",
                grandparent: "",
                time: Some(UNIX_EPOCH),
                index: 0,
                counter: &RenameCounter::default(),
                entry: &entry,
                original: "a",
                formatter: &Locale,
                media: None,
            })
            .expect("render");
        assert_eq!(text, "31-12-2023_10.11.12 PM_02");
    }

    #[test]
    fn case_modifiers_apply_to_what_follows() {
        assert_eq!(render("[U][N]", "abc.txt"), "ABC");
        assert_eq!(render("[N][U]x", "abc.txt"), "abcX");
        assert_eq!(render("[L][N]", "ABC.TXT"), "abc");
        assert_eq!(render("[F][N]", "hello wORLD-foo.txt"), "Hello World-Foo");
        assert_eq!(render("[U]a[n]b[L]C", "x"), "Abc");
        assert_eq!(render("[N][U][E][n].[E]", "abc.tXt"), "abcTXT.tXt");
        assert_eq!(render("[U]a[L]B[F]c d", "x"), "AbC D");
        assert_eq!(render("[U]straße", "x"), "STRASSE");
    }

    #[test]
    fn literal_brackets_and_non_placeholders() {
        assert_eq!(render("[[]N]", "a.txt"), "[N]");
        assert_eq!(render("[[][N][]]", "a.txt"), "[a]");
        assert_eq!(render("[]]x", "a.txt"), "]x");
        assert_eq!(render("[2020]_[N]", "a.txt"), "[2020]_a");
        assert_eq!(render("[Final]", "a.txt"), "[Final]");
        assert_eq!(render("[]", "a.txt"), "[]");
        assert_eq!(render("a]b", "x"), "a]b");
        assert_eq!(render("[a[N]]", "q.txt"), "[aq]");
    }

    #[test]
    fn invalid_masks_report_positions() {
        let engine = engine();
        for (mask, column) in [
            ("abc[N", 4),
            ("[N][", 4),
            ("ab[N5]", 3),
            ("[N5-2x]", 1),
            ("x[Y2]", 2),
            ("[C1+]", 1),
            ("[U1]", 1),
            ("[d1]", 1),
            ("ab[=1+", 3),
            ("[=]", 1),
            ("a[=  ]", 2),
        ] {
            let error = Mask::compile(&engine, mask).expect_err(mask);
            assert_eq!(error.column(), column, "{mask}: {error}");
        }
    }

    #[test]
    fn expressions_see_entry_counter_index_and_original() {
        assert_eq!(render("[=name]", "a.txt"), "x");
        assert_eq!(render("[=1+2]", "a.txt"), "3");
        assert_eq!(render_with("[=counter * 2]", "a", 2, None), "6");
        assert_eq!(render_with("[=index]", "a", 7, None), "7");
        assert_eq!(render("[=original]", "a.txt"), "a.txt");
        assert_eq!(render("[=size]", "a.txt"), "1234");
        assert_eq!(
            render("[=pad_left(counter, 5, '0')]-[N]", "a.txt"),
            "00001-a"
        );
        assert_eq!(render("[U][=original]", "a.txt"), "A.TXT");
        assert_eq!(render("[=()]x", "a"), "x");
    }

    #[test]
    fn expression_brackets_strings_and_comments_do_not_end_the_placeholder() {
        assert_eq!(render(r#"[="]"]"#, "a"), "]");
        assert_eq!(render(r#"[="a[b" + "]c"]"#, "a"), "a[b]c");
        assert_eq!(render("[=']']", "a"), "]");
        assert_eq!(render("[=[1, 2, 3][1]]", "a"), "2");
        assert_eq!(render("[=[[1], [2]][1][0]]x", "a"), "2x");
        assert_eq!(render("[=#{a: [5]}.a[0] /* ] */]", "a"), "5");
        assert_eq!(render("[=`${[1,2][0]}]`]", "a"), "1]");
        assert_eq!(render("[=if true { \"]\" } else { \"[\" }]!", "a"), "]!");
        assert_eq!(render("[=1 // ]\n + 1]", "a"), "2");
        assert_eq!(render("[=1][=2]", "a"), "12");
    }

    #[test]
    fn expression_errors_carry_positions() {
        let engine = engine();
        let error = Mask::compile(&engine, "ab[=1 +* 2]").expect_err("syntax");
        assert!(matches!(&error, MaskError::Expression { column: 3, .. }));
        let MaskError::Expression { source, .. } = &error else {
            panic!()
        };
        let position = source.position().expect("position");
        assert_eq!(position.line, 1);
        assert!(position.column >= 6, "{position}");
        let error = Mask::compile(&engine, "[=unknown_name]").expect_err("unknown variable");
        assert!(matches!(error, MaskError::Expression { .. }));
        // A runtime error is reported when rendering.
        let mask = Mask::compile(&engine, "[=1 / 0]").expect("compiles");
        let entry = entry();
        let result = mask.render(&MaskContext {
            name: "a",
            extension: "",
            full: "a",
            parent: "",
            grandparent: "",
            time: None,
            index: 0,
            counter: &RenameCounter::default(),
            entry: &entry,
            original: "a",
            formatter: &Utc,
            media: None,
        });
        assert!(matches!(
            result,
            Err(RenderError::Script(ScriptError::Runtime { .. }))
        ));
    }

    #[test]
    fn mask_queries() {
        let engine = engine();
        let mask = Mask::compile(&engine, "[P]_[E2-3]").expect("mask");
        assert!(mask.uses_parent() && mask.uses_extension() && !mask.uses_grandparent());
        assert_eq!(mask.source(), "[P]_[E2-3]");
        assert!(
            Mask::compile(&engine, "[G]")
                .expect("mask")
                .uses_grandparent()
        );
    }

    mod robustness {
        use proptest::prelude::*;

        use super::*;

        proptest! {
            #[test]
            fn arbitrary_masks_never_panic(mask in "[\\[\\]=NEPGCdtYMDhmsULFn0-9+:,\\- a\"'{}()/*\\\\\u{e4}]{0,24}") {
                let engine = engine();
                if let Ok(compiled) = Mask::compile(&engine, &mask) {
                    let entry = entry();
                    let _ = compiled.render(&MaskContext {
                        name: "name",
                        extension: "ext",
                        full: "name.ext",
                        parent: "p",
                        grandparent: "g",
                        time: Some(UNIX_EPOCH),
                        index: 3,
                        counter: &RenameCounter::default(),
                        entry: &entry,
                        original: "name.ext",
                        formatter: &Utc,
                        media: None,
                    });
                }
            }

            #[test]
            fn arbitrary_text_without_brackets_is_literal(text in "[^\\[\\]]{0,30}") {
                let engine = engine();
                let mask = Mask::compile(&engine, &text).expect("literal masks compile");
                prop_assert_eq!(mask.source(), text.as_str());
            }
        }
    }
}
