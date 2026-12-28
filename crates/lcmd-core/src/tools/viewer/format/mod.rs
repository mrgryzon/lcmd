//! A formatted (human-readable) view of JSON, JSONC and XML for the viewer.
//!
//! The formatters re-indent text without parsing it into a tree: only white
//! space between tokens changes, so the key order, the comments of JSONC, the
//! CDATA sections and the mixed content of XML stay as they are, and a broken
//! or truncated file is shown as far as it goes (there is no error page).
//! They work on pieces of text, so a file is never loaded whole.
//!
//! # Limits (the guarantees the tests check)
//!
//! * Nesting is a counter, never a call stack: a hundred thousand `[` or
//!   `<a>` do not overflow anything, and the memory of JSON is constant (XML
//!   keeps one bit per element and one small record per open element).
//! * The indentation stops growing at [`MAX_INDENT_LEVELS`] levels
//!   ([`INDENT_WIDTH`] spaces each): deeper lines are indented as the
//!   sixteenth. The output is therefore at most [`OUTPUT_FACTOR`] times the
//!   input plus a constant, whatever the input.
//! * [`format_file`] formats at most `limit` bytes of a file (the viewer
//!   passes the size limit of syntax highlighting) and stops writing at
//!   four times that, and says so in the [`FormatReport`].
//!
//! # Where the lexer of the highlighter does not fit
//!
//! The highlighter lexes a line at a time and keeps at most a few thousand
//! spans per line, which a minified file (one line of megabytes) breaks; the
//! formatters scan characters and follow the same token rules.

mod json;
mod xml;

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use encoding_rs::Encoding;

use super::syntax::{Family, Language};
use crate::CancelToken;
use crate::i18n::gettext;

pub use json::JsonFormatter;

/// Spaces per indentation level.
pub const INDENT_WIDTH: usize = 2;

/// Levels after which the indentation stops growing.
pub const MAX_INDENT_LEVELS: usize = 16;

/// The output of the formatters is at most this many times the input, plus
/// [`OUTPUT_SLACK`] bytes (the worst case is one bracket per line at the
/// deepest indentation).
pub const OUTPUT_FACTOR: usize = 40;

/// The constant added to the bound of [`OUTPUT_FACTOR`].
pub const OUTPUT_SLACK: usize = 64;

/// Bytes read and decoded at a time.
const CHUNK: usize = 64 * 1024;

/// What can be formatted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormatKind {
    Json,
    /// JSON with `//` and `/* */` comments.
    Jsonc,
    Xml,
}

impl FormatKind {
    /// The format of a syntax language, when the viewer can reformat it:
    /// JSON, JSONC and XML (not HTML, TOML, YAML or INI, which are already
    /// readable or not reformattable without changing their meaning).
    #[must_use]
    pub fn of_language(language: &Language) -> Option<Self> {
        match language.family {
            Family::Json { comments: false } | Family::JsonLines => Some(Self::Json),
            Family::Json { comments: true } => Some(Self::Jsonc),
            Family::Markup { html: false } => Some(Self::Xml),
            _ => None,
        }
    }
}

/// How a run of [`format_file`] ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FormatReport {
    /// The file is longer than the limit: only its start was formatted.
    pub input_truncated: bool,
    /// The formatted text reached its own limit and was cut.
    pub output_truncated: bool,
    /// Bytes written.
    pub output_bytes: u64,
}

/// Formats a whole text (tests and small inputs; files go through
/// [`format_file`]).
#[must_use]
pub fn format_str(kind: FormatKind, text: &str) -> String {
    let mut out = String::new();
    match kind {
        FormatKind::Json | FormatKind::Jsonc => {
            let mut formatter = JsonFormatter::new(kind == FormatKind::Jsonc);
            formatter.feed(text, &mut out);
            formatter.finish(&mut out);
        }
        FormatKind::Xml => {
            let mut analysis = xml::Analysis::new();
            analysis.feed(text);
            let mut printer = xml::Printer::new(analysis.finish());
            printer.feed(text, &mut out);
            printer.finish(&mut out);
        }
    }
    out
}

/// Decodes the first `limit` bytes of the file in pieces and gives them to
/// `sink` until it says stop (`false`); returns whether the file is longer
/// than the limit.
fn decode_pass(
    path: &Path,
    encoding: &'static Encoding,
    limit: u64,
    cancel: &CancelToken,
    mut sink: impl FnMut(&str) -> io::Result<bool>,
) -> io::Result<bool> {
    let mut file = File::open(path)?;
    let truncated = file.metadata()?.len() > limit;
    let mut decoder = encoding.new_decoder_with_bom_removal();
    let mut buffer = vec![0; CHUNK];
    let mut text = String::new();
    let mut remaining = limit;
    loop {
        if cancel.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                gettext("viewer operation cancelled"),
            ));
        }
        let want = usize::try_from(remaining).map_or(CHUNK, |remaining| remaining.min(CHUNK));
        let read = file.read(&mut buffer[..want])?;
        remaining -= read as u64;
        // A file cut at the limit may end inside a character: the unfinished
        // bytes are dropped rather than shown as a replacement character.
        let last = read == 0 && !truncated;
        text.clear();
        text.reserve(
            decoder
                .max_utf8_buffer_length(read)
                .unwrap_or(read.saturating_mul(4)),
        );
        let _ = decoder.decode_to_string(&buffer[..read], &mut text, last);
        if !text.is_empty() && !sink(&text)? {
            break;
        }
        if read == 0 || remaining == 0 {
            break;
        }
    }
    Ok(truncated)
}

/// Formats the file at `path` (read as `encoding`) into `out` as UTF-8: the
/// first `limit` bytes of it, and at most `limit * 4` bytes of output.
///
/// # Errors
///
/// Reading the file or writing `out` failed, or `cancel` was set (kind
/// `Interrupted`).
pub fn format_file(
    path: &Path,
    encoding: &'static Encoding,
    kind: FormatKind,
    limit: u64,
    cancel: &CancelToken,
    out: &mut impl Write,
) -> io::Result<FormatReport> {
    let max_output = limit.saturating_mul(4);
    let mut report = FormatReport::default();
    let mut buffer = String::new();
    // Writes the buffered output; false once the output limit is reached.
    let mut flush = |buffer: &mut String, report: &mut FormatReport| -> io::Result<bool> {
        let room = max_output.saturating_sub(report.output_bytes);
        let mut take = buffer
            .len()
            .min(usize::try_from(room).unwrap_or(usize::MAX));
        while !buffer.is_char_boundary(take) {
            take -= 1;
        }
        out.write_all(&buffer.as_bytes()[..take])?;
        report.output_bytes += take as u64;
        let whole = take == buffer.len();
        buffer.clear();
        if !whole {
            report.output_truncated = true;
        }
        Ok(whole)
    };
    match kind {
        FormatKind::Json | FormatKind::Jsonc => {
            let mut formatter = JsonFormatter::new(kind == FormatKind::Jsonc);
            let mut report_inner = report;
            let truncated = decode_pass(path, encoding, limit, cancel, |text| {
                formatter.feed(text, &mut buffer);
                flush(&mut buffer, &mut report_inner)
            })?;
            report = report_inner;
            report.input_truncated = truncated;
            if !report.output_truncated {
                formatter.finish(&mut buffer);
                flush(&mut buffer, &mut report)?;
            }
        }
        FormatKind::Xml => {
            let mut analysis = xml::Analysis::new();
            let truncated = decode_pass(path, encoding, limit, cancel, |text| {
                analysis.feed(text);
                Ok(true)
            })?;
            let mut printer = xml::Printer::new(analysis.finish());
            let mut report_inner = report;
            decode_pass(path, encoding, limit, cancel, |text| {
                printer.feed(text, &mut buffer);
                flush(&mut buffer, &mut report_inner)
            })?;
            report = report_inner;
            report.input_truncated = truncated;
            if !report.output_truncated {
                printer.finish(&mut buffer);
                flush(&mut buffer, &mut report)?;
            }
        }
    }
    out.flush()?;
    Ok(report)
}

#[cfg(test)]
mod tests;
