//! Syntax highlighting for the viewer and Quick View: small own lexers.
//!
//! A lexer turns **one line** of text, plus the [`LexState`] left by the line
//! before it, into [`Span`]s (byte range and [`TokenKind`]) and the state for
//! the next line. The state is small and `Copy`: it says whether the line
//! starts inside a block comment, a multi-line string, a YAML block scalar, a
//! diff hunk, and so on. A page of the viewer that starts in the middle of a
//! file therefore only needs the state at its first line, which the viewer's
//! indexing keeps next to its line checkpoints.
//!
//! # Structure
//!
//! * **Families** (`keyvalue`, `json`, `toml`, `yaml`, `diff`, `log`, `script`,
//!   `clike`, `markup`, `markdown`, `columns`, `prefix`, `bat`, `sieve`, `mail`) are
//!   the lexers. A family
//!   that serves several languages takes a table of rules (comment markers,
//!   quote characters, separators, ...).
//! * **Languages** ([`Language`], in `language.rs`) are rows of data: a name,
//!   how the file is recognised (file names, extensions, `#!` interpreters,
//!   content types) and the family with its rules.
//! * [`Highlighter`] is a language ready to lex lines.
//!
//! # Adding a language
//!
//! 1. If an existing family fits, add a `static` rules table next to its lexer
//!    (for example a `KeyValueRules` for another INI dialect) and a row in
//!    [`LANGUAGES`](language::LANGUAGES). That is about 20 to 50 lines of data.
//! 2. If it needs a new family, add a module with
//!    `fn lex(rules, line, state, sink) -> LexState`, a variant of [`Family`],
//!    and the match arm in [`Highlighter::lex_line`]. Keep every construct that
//!    spans lines in [`LexState`] (add a [`Carry`] variant if needed).
//! 3. Add a sample file in `samples/` with its expected spans
//!    (`samples/NAME.expected`, see the tests) and make the property tests
//!    cover it (they run every language of the table).
//!
//! # Guarantees
//!
//! Lexing never panics, never loops forever and allocates only the spans of
//! the line (at most [`MAX_SPANS_PER_LINE`]), whatever bytes were decoded into
//! the text. Spans are ordered, do not overlap, lie inside the line on
//! character boundaries and are never empty. Lexing a file line by line from
//! its start gives the same spans as lexing from a saved state.

mod bat;
mod clike;
mod columns;
mod diff;
mod json;
mod keyvalue;
pub mod language;
mod log;
mod mail;
mod markdown;
mod markup;
mod prefix;
mod scan;
mod script;
mod sieve;
mod toml;
mod yaml;

#[cfg(test)]
mod tests;

pub use clike::ClikeRules;
pub use columns::ColumnsRules;
pub use keyvalue::KeyValueRules;
pub use language::{Language, detect, detect_in, detect_json_lines, language_by_id, languages};
pub use mail::MailState;
pub use prefix::PrefixRules;
pub use script::ScriptRules;

/// Longest line the lexers accept; a longer one is returned unstyled with the
/// state unchanged (the viewer cuts lines at 64 KiB long before that).
pub const MAX_LINE_BYTES: usize = 1 << 24;

/// Most spans reported for one line. Lexing goes on after the cap (the state
/// stays exact), the later spans are dropped.
pub const MAX_SPANS_PER_LINE: usize = 4096;

/// What a span is, for colouring. Kept few so the colours stay distinct.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// A reserved or special word: `true`, `null`, `export`, `dword:`.
    Keyword,
    String,
    Number,
    Comment,
    /// A key, a property or an attribute name.
    Key,
    /// A section, table or tag name, a type, an anchor, a process name.
    Tag,
    /// Brackets, separators and operators.
    Punctuation,
    /// Added text: diff `+` lines, the INFO level of a log.
    Added,
    /// Removed text: diff `-` lines, the ERROR level of a log.
    Removed,
    /// Changed text: diff hunk headers, the WARN level of a log.
    Changed,
}

impl TokenKind {
    /// Every kind, in the order of the palette.
    pub const ALL: [TokenKind; 10] = [
        TokenKind::Keyword,
        TokenKind::String,
        TokenKind::Number,
        TokenKind::Comment,
        TokenKind::Key,
        TokenKind::Tag,
        TokenKind::Punctuation,
        TokenKind::Added,
        TokenKind::Removed,
        TokenKind::Changed,
    ];

    /// A stable lower-case name, used for style classes and in tests.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            TokenKind::Keyword => "keyword",
            TokenKind::String => "string",
            TokenKind::Number => "number",
            TokenKind::Comment => "comment",
            TokenKind::Key => "key",
            TokenKind::Tag => "tag",
            TokenKind::Punctuation => "punctuation",
            TokenKind::Added => "added",
            TokenKind::Removed => "removed",
            TokenKind::Changed => "changed",
        }
    }
}

/// A styled byte range of one line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub kind: TokenKind,
}

impl Span {
    #[must_use]
    pub fn range(&self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }
}

/// What a line leaves open for the next one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Carry {
    /// Nothing: the next line starts in the normal state.
    #[default]
    None,
    /// Inside a block comment (`/* ... */`); `depth` counts nested ones.
    Block,
    /// Inside a string that continues on the next line; `quote` is its
    /// delimiter and `depth` the number of delimiter characters that close it
    /// (3 for TOML's `"""`).
    String,
    /// A value continued by a trailing backslash.
    Continuation,
    /// Inside a YAML block scalar (`|` or `>`) whose parent node is at the
    /// column `indent`.
    Scalar,
    /// Inside a here-document that ends at the line holding `word`.
    Heredoc,
    /// Inside a diff hunk: `indent` old-file lines and `aux` new-file lines
    /// of it are still to come.
    Hunk,
    /// Inside a Markdown fenced code block: `fence` and `fence_len` say how
    /// it closes, `lang` which language its lines have, and `inner` the
    /// carry of that language (the other fields belong to it as well).
    Fence,
    /// Inside a markup tag (XML, HTML) that continues on the next line:
    /// `quote` is the open attribute value's quote (0 for none) and `depth`
    /// the kind of tag (see `markup.rs`).
    Tag,
    /// Inside the text of an HTML `<script>` or `<style>` element, up to its
    /// end tag: `raw` says what the text is and `embed` is the carry of its
    /// language (the other fields belong to it as well).
    Raw,
}

/// A fixed-size word kept in the state (the end word of a here-document).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Word {
    len: u8,
    bytes: [u8; Word::CAPACITY],
}

impl Word {
    pub const CAPACITY: usize = 24;

    /// The word, cut to [`Word::CAPACITY`] bytes.
    #[must_use]
    pub fn new(text: &[u8]) -> Self {
        let len = text.len().min(Self::CAPACITY);
        let mut bytes = [0; Self::CAPACITY];
        bytes[..len].copy_from_slice(&text[..len]);
        Self {
            len: u8::try_from(len).unwrap_or(0),
            bytes,
        }
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

impl Default for Word {
    fn default() -> Self {
        Self::new(b"")
    }
}

/// The lexer state at the start of a line. Small, `Copy` and comparable, so a
/// viewer can keep one per checkpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LexState {
    pub carry: Carry,
    /// The delimiter of a string that continues.
    pub quote: u8,
    /// Nesting: block comment depth, the closing delimiter count of a
    /// multi-line string, or the depth of open brackets (TOML, YAML flow).
    pub depth: u8,
    /// Which of the open brackets are braces (bit 0 is the innermost).
    pub braces: u16,
    /// The parent column of a YAML block scalar; old lines left in a diff hunk.
    pub indent: u16,
    /// New lines left in a diff hunk. In a log, after a `#Fields:` line of the
    /// W3C format, the status column plus one (`indent` and `depth` then hold
    /// the method's and the user agent's).
    pub aux: u16,
    pub word: Word,
    /// Markdown fenced code: the carry of the code's own language (the other
    /// fields above are that language's state while `carry` is `Fence`).
    pub inner: Carry,
    /// Markdown fenced code: the fence byte (a backtick or a tilde) and its
    /// length, and the language of the lines plus one (0 for none).
    pub fence: u8,
    pub fence_len: u8,
    pub lang: u8,
    /// CSV: the separator found in the file's first line (0 before it).
    pub sep: u8,
    /// HTML: what the text of the `<script>` or `<style>` element is, and in
    /// its start tag what the `type` attribute said (see `markup.rs`).
    pub raw: u8,
    /// HTML: the carry of the script's or style sheet's own language while
    /// `carry` is `Raw`.
    pub embed: Carry,
    /// E-mail: headers or body, and the open boundaries (see `mail.rs`).
    pub mail: MailState,
}

/// Collects the spans of one line, merging neighbours of the same kind and
/// dropping empty ones and those past [`MAX_SPANS_PER_LINE`].
pub(crate) struct Sink<'a> {
    spans: &'a mut Vec<Span>,
    first: usize,
    /// Added to every range: where the lexed text starts in the line.
    base: usize,
}

impl<'a> Sink<'a> {
    pub(crate) fn new(spans: &'a mut Vec<Span>) -> Self {
        let first = spans.len();
        Self {
            spans,
            first,
            base: 0,
        }
    }

    /// The same line's spans for a lexer of the text that starts at `base`.
    pub(crate) fn part(&mut self, base: usize) -> Sink<'_> {
        Sink {
            spans: self.spans,
            first: self.first,
            base: self.base + base,
        }
    }

    /// Adds `start..end`. Ranges must come in increasing order.
    pub(crate) fn push(&mut self, start: usize, end: usize, kind: TokenKind) {
        if start >= end {
            return;
        }
        let (Ok(start), Ok(end)) = (
            u32::try_from(self.base + start),
            u32::try_from(self.base + end),
        ) else {
            return;
        };
        if let Some(last) = self.spans[self.first..].last_mut() {
            if last.end > start {
                return;
            }
            if last.end == start && last.kind == kind {
                last.end = end;
                return;
            }
        }
        if self.spans.len() - self.first < MAX_SPANS_PER_LINE {
            self.spans.push(Span { start, end, kind });
        }
    }
}

/// A language ready to lex lines.
#[derive(Clone, Copy, Debug)]
pub struct Highlighter {
    language: &'static Language,
}

impl Highlighter {
    #[must_use]
    pub fn new(language: &'static Language) -> Self {
        Self { language }
    }

    #[must_use]
    pub fn language(&self) -> &'static Language {
        self.language
    }

    /// The state of the first line of a file.
    #[must_use]
    pub fn initial_state() -> LexState {
        LexState::default()
    }

    /// Lexes `line` (without its line terminator) starting in `state`; appends
    /// its spans to `spans` and returns the state for the next line.
    pub fn lex_line(&self, line: &str, state: LexState, spans: &mut Vec<Span>) -> LexState {
        if line.len() > MAX_LINE_BYTES {
            return state;
        }
        let first = spans.len();
        let mut sink = Sink::new(spans);
        let next = self.language.family.lex(line, state, &mut sink);
        // The families keep to ASCII boundaries; make a slip harmless anyway.
        let mut keep = first;
        for index in first..spans.len() {
            let span = spans[index];
            let ok = span.range().end <= line.len()
                && line.is_char_boundary(span.range().start)
                && line.is_char_boundary(span.range().end)
                && (keep == first || spans[keep - 1].end <= span.start);
            if ok {
                spans[keep] = span;
                keep += 1;
            }
        }
        spans.truncate(keep);
        next
    }
}

/// The families of lexers; the data of a language selects one.
#[derive(Clone, Copy, Debug)]
pub enum Family {
    /// `key = value` files (INI, properties, `.env`, systemd units, ...).
    KeyValue(&'static KeyValueRules),
    /// JSON; with `comments` also JSONC.
    Json {
        comments: bool,
    },
    Toml,
    Yaml,
    /// Unified, context and normal diffs.
    Diff,
    /// Log files.
    Log,
    /// JSON lines (`.jsonl`): one JSON document per line, lexed as a log with
    /// the levels in their colours; it can be formatted like JSON.
    JsonLines,
    /// Scripts and configuration languages with `#` comments, heredocs and
    /// variables: shell, Python, Ruby, ...
    Script(&'static ScriptRules),
    /// C, C++, Rust, Go, Java, C#, JavaScript, TypeScript, Kotlin, Swift, Dart,
    /// PHP, CSS, SCSS, SQL and Lua: comments, strings (raw, template, long),
    /// numbers, keywords.
    Clike(&'static ClikeRules),
    /// XML; with `html` also HTML (case-insensitive names, `<script>` and
    /// `<style>` lexed as JavaScript, JSON or CSS).
    Markup {
        html: bool,
    },
    Markdown,
    /// Records of fields: CSV, `fstab`, `passwd`, ...
    Columns(&'static ColumnsRules),
    /// Line-oriented formats told by the start of a line: gettext `.po`, CUE
    /// sheets, subtitles.
    Prefix(&'static PrefixRules),
    /// Windows batch files.
    Bat,
    /// Sieve mail filters.
    Sieve,
    /// The source of e-mail messages.
    Mail,
}

impl Family {
    fn lex(self, line: &str, state: LexState, sink: &mut Sink<'_>) -> LexState {
        match self {
            Family::KeyValue(rules) => keyvalue::lex(rules, line, state, sink),
            Family::Json { comments } => json::lex(comments, line, state, sink),
            Family::Toml => toml::lex(line, state, sink),
            Family::Yaml => yaml::lex(line, state, sink),
            Family::Diff => diff::lex(line, state, sink),
            Family::Log | Family::JsonLines => log::lex(line, state, sink),
            Family::Script(rules) => script::lex(rules, line, state, sink),
            Family::Clike(rules) => clike::lex(rules, line, state, sink),
            Family::Markup { html } => markup::lex(html, line, state, sink),
            Family::Markdown => markdown::lex(line, state, sink),
            Family::Columns(rules) => columns::lex(rules, line, state, sink),
            Family::Prefix(rules) => prefix::lex(rules, line, state, sink),
            Family::Bat => bat::lex(line, state, sink),
            Family::Sieve => sieve::lex(line, state, sink),
            Family::Mail => mail::lex(line, state, sink),
        }
    }
}

/// Removes from `spans` the part inside `cut` (a search match drawn on top),
/// splitting a span that contains it. Offsets are bytes of the same text.
#[must_use]
pub fn without_range(spans: &[Span], cut: std::ops::Range<u32>) -> Vec<Span> {
    let mut out = Vec::with_capacity(spans.len() + 1);
    for span in spans {
        if span.end <= cut.start || span.start >= cut.end {
            out.push(*span);
            continue;
        }
        if span.start < cut.start {
            out.push(Span {
                end: cut.start,
                ..*span
            });
        }
        if span.end > cut.end {
            out.push(Span {
                start: cut.end,
                ..*span
            });
        }
    }
    out
}

/// The spans of one row of a line shown in several rows, for the byte range
/// `row` of the line's text: clipped to it and shifted so that offsets count
/// from the row's start.
#[must_use]
pub fn spans_in_row(spans: &[Span], row: std::ops::Range<usize>) -> Vec<Span> {
    let (Ok(from), Ok(to)) = (u32::try_from(row.start), u32::try_from(row.end)) else {
        return Vec::new();
    };
    spans
        .iter()
        .filter(|span| span.end > from && span.start < to)
        .map(|span| Span {
            start: span.start.max(from) - from,
            end: span.end.min(to) - from,
            kind: span.kind,
        })
        .collect()
}

/// Whether a file of `len` bytes is highlighted under the size `limit`.
#[must_use]
pub fn within_limit(len: u64, limit: u64) -> bool {
    len <= limit
}
