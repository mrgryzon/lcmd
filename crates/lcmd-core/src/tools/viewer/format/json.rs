//! The JSON and JSONC formatter: one character at a time, constant memory.
//!
//! The text is split into the same tokens the highlighter knows (strings,
//! comments, brackets, separators and bare words such as numbers); only the
//! white space between them changes. The nesting is a counter, not a stack,
//! so a hundred thousand `[` cost nothing, and a broken file is shown as far
//! as it goes: a stray closer, a missing comma or an unterminated string
//! never stops the output.
//!
//! The lexer of the highlighter works one line at a time and drops spans
//! beyond a limit per line, which a minified file (one line of megabytes)
//! would exceed at once; this formatter therefore follows the same token
//! rules itself.

use super::{INDENT_WIDTH, MAX_INDENT_LEVELS};

/// Where the scanner is inside a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scan {
    Normal,
    /// In a string; a raw line break ends it (JSON strings have none).
    Str {
        escaped: bool,
    },
    /// In a `//` comment.
    Line,
    /// In a `/* */` comment; `star` is set after a `*`.
    Block {
        star: bool,
    },
    /// After a `/` that may start a comment.
    Slash,
    /// In a bare word: a number, `true`, `null`, or anything else.
    Bare,
}

/// The last thing written, which decides the space before the next token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prev {
    Start,
    Open,
    Comma,
    Colon,
    Value,
    Comment,
}

/// Re-indents JSON (with `comments`: JSONC) fed in pieces.
pub struct JsonFormatter {
    comments: bool,
    scan: Scan,
    prev: Prev,
    depth: usize,
    /// The next token starts a new line (after `{`, `[`, `,` and comments
    /// that must end a line).
    want_break: bool,
    /// The source had a line break since the last token.
    newline_before: bool,
    started: bool,
    /// The comment being written began a line of the source.
    comment_own_line: bool,
}

impl JsonFormatter {
    #[must_use]
    pub fn new(comments: bool) -> Self {
        Self {
            comments,
            scan: Scan::Normal,
            prev: Prev::Start,
            depth: 0,
            want_break: false,
            newline_before: false,
            started: false,
            comment_own_line: false,
        }
    }

    /// Formats `text`, appending to `out`.
    pub fn feed(&mut self, text: &str, out: &mut String) {
        for c in text.chars() {
            self.step(c, out);
        }
    }

    /// Ends the text: closes what is open and ends the last line.
    pub fn finish(&mut self, out: &mut String) {
        if self.scan == Scan::Slash {
            self.scan = Scan::Bare;
            self.lead(out);
            out.push('/');
            self.started = true;
        }
        self.scan = Scan::Normal;
        if self.started {
            out.push('\n');
        }
    }

    fn newline(&mut self, out: &mut String) {
        out.push('\n');
        for _ in 0..self.depth.min(MAX_INDENT_LEVELS) * INDENT_WIDTH {
            out.push(' ');
        }
    }

    /// Writes what goes before a value, key or bracket.
    fn lead(&mut self, out: &mut String) {
        if self.want_break {
            if self.started {
                self.newline(out);
            }
            self.want_break = false;
        } else if self.depth == 0 && self.prev == Prev::Value && self.started {
            // The next document of JSON lines.
            self.newline(out);
        } else if matches!(self.prev, Prev::Colon | Prev::Value | Prev::Comment) {
            out.push(' ');
        }
        self.newline_before = false;
    }

    /// Writes what goes before a comment: on a line of its own when the
    /// source had it so, else after a space.
    fn comment_lead(&mut self, out: &mut String) {
        self.comment_own_line = self.started && self.newline_before;
        if !self.started {
            // Nothing before it.
        } else if self.comment_own_line {
            self.newline(out);
            self.want_break = false;
        } else {
            out.push(' ');
        }
        self.newline_before = false;
    }

    fn step(&mut self, c: char, out: &mut String) {
        match self.scan {
            Scan::Str { escaped } => {
                if c == '\n' {
                    self.scan = Scan::Normal;
                    self.prev = Prev::Value;
                    self.newline_before = true;
                } else {
                    out.push(c);
                    if escaped {
                        self.scan = Scan::Str { escaped: false };
                    } else if c == '\\' {
                        self.scan = Scan::Str { escaped: true };
                    } else if c == '"' {
                        self.scan = Scan::Normal;
                        self.prev = Prev::Value;
                    }
                }
            }
            Scan::Line => {
                if c == '\n' {
                    self.scan = Scan::Normal;
                    self.prev = Prev::Comment;
                    self.want_break = true;
                    self.newline_before = true;
                } else if c != '\r' {
                    out.push(c);
                }
            }
            Scan::Block { star } => {
                out.push(c);
                if star && c == '/' {
                    self.scan = Scan::Normal;
                    self.prev = Prev::Comment;
                    if self.comment_own_line {
                        self.want_break = true;
                    }
                } else {
                    self.scan = Scan::Block { star: c == '*' };
                }
            }
            Scan::Slash => match c {
                '/' | '*' => {
                    self.comment_lead(out);
                    out.push('/');
                    out.push(c);
                    self.started = true;
                    self.scan = if c == '/' {
                        Scan::Line
                    } else {
                        Scan::Block { star: false }
                    };
                }
                _ => {
                    self.scan = Scan::Bare;
                    self.lead(out);
                    out.push('/');
                    self.started = true;
                    self.step(c, out);
                }
            },
            Scan::Bare => {
                if c.is_whitespace()
                    || matches!(c, '{' | '}' | '[' | ']' | ',' | ':' | '"')
                    || (self.comments && c == '/')
                {
                    self.scan = Scan::Normal;
                    self.prev = Prev::Value;
                    self.step(c, out);
                } else {
                    out.push(c);
                }
            }
            Scan::Normal => self.step_normal(c, out),
        }
    }

    fn step_normal(&mut self, c: char, out: &mut String) {
        match c {
            _ if c.is_whitespace() => {
                if c == '\n' {
                    self.newline_before = true;
                }
            }
            '"' => {
                self.lead(out);
                out.push('"');
                self.started = true;
                self.scan = Scan::Str { escaped: false };
            }
            '{' | '[' => {
                self.lead(out);
                out.push(c);
                self.started = true;
                self.depth = self.depth.saturating_add(1);
                self.prev = Prev::Open;
                self.want_break = true;
            }
            '}' | ']' => {
                if self.prev == Prev::Open && self.depth > 0 {
                    self.depth -= 1;
                } else {
                    self.depth = self.depth.saturating_sub(1);
                    if self.started {
                        self.newline(out);
                    }
                }
                out.push(c);
                self.started = true;
                self.prev = Prev::Value;
                self.want_break = false;
                self.newline_before = false;
            }
            ',' => {
                out.push(',');
                self.started = true;
                self.prev = Prev::Comma;
                self.want_break = true;
                self.newline_before = false;
            }
            ':' => {
                out.push(':');
                self.started = true;
                self.prev = Prev::Colon;
                self.want_break = false;
                self.newline_before = false;
            }
            '/' if self.comments => self.scan = Scan::Slash,
            _ => {
                self.lead(out);
                out.push(c);
                self.started = true;
                self.scan = Scan::Bare;
            }
        }
    }
}
