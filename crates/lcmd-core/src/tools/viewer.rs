//! A headless, local-file viewer model.
//!
//! Opening samples at most 64 KiB and starts a cancellable indexing thread.
//! Line positions are sparse checkpoints, not one allocation per line. Files
//! should not be modified while open; truncate/replace the model when they are
//! ([`ViewerFile::grown`] keeps what was indexed of one that only grew).
//! The file is read through safe buffered I/O rather than a memory map: mapping
//! mutable external files requires unsafe code and is forbidden by this crate.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{Encoding, UTF_16BE, UTF_16LE};
use memchr::memchr_iter;

use crate::CancelToken;
use crate::i18n::gettext;
use crate::vfs::archive::{Codec, VIEW_DECODER_MEMORY};

pub mod ansi;
mod copy;
pub mod format;
pub mod markdown;
pub mod navigation;
pub mod preview;
pub mod search;
pub mod selection;
mod source;
pub mod syntax;

use source::Source;
use syntax::{Highlighter, Language, LexState, Span};

const CHUNK: usize = 64 * 1024;
const CHECKPOINT_LINES: u64 = 2048;
const MAX_LINE_BYTES: usize = 64 * 1024;
const MAX_ROWS: usize = 1024;
const MAX_READ: usize = 1024 * 1024;
/// How much of the start and of the end of a file is kept to tell a file that
/// only grew from one that was written again.
const SEAM_BYTES: usize = 4096;

pub use copy::{COPY_LIMIT, HEX_COPY_LIMIT};

/// Longest piece of a line shown as one row while lines are wrapped. Laying
/// out one huge wrapped paragraph (a megabyte line) is slow whatever the Pango
/// version (quadratic before Pango 1.54), so the viewer splits long lines into
/// rows of at most this many bytes (they join seamlessly: a row ends after
/// whitespace where it can).
pub const WRAP_CHUNK_BYTES: usize = 4096;

/// Text volume of one page of wrapped lines: a page ends before the line that
/// would exceed it (but always holds at least one line).
pub const WRAP_PAGE_BYTES: usize = 32 * 1024;

/// Splits `text` into byte ranges of at most `max` bytes (`max` is raised to
/// the width of one character) that cover it completely and fall on character
/// boundaries. A piece ends after a whitespace character when one lies in its
/// second half, so words stay whole. Empty text gives one empty range.
#[must_use]
pub fn wrap_chunks(text: &str, max: usize) -> Vec<std::ops::Range<usize>> {
    let max = max.max(4);
    let mut ranges = Vec::new();
    let mut start = 0;
    while text.len() - start > max {
        let mut end = start + max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let window = &text[start..end];
        if let Some(space) = window.rfind(char::is_whitespace) {
            let after = start + space + window[space..].chars().next().map_or(1, char::len_utf8);
            if after - start >= max / 2 {
                end = after;
            }
        }
        ranges.push(start..end);
        start = end;
    }
    ranges.push(start..text.len());
    ranges
}

/// The lines of a page that fit `max_bytes` of text, counted from the start
/// (or from the end when `from_end`); at least one line when there is any.
#[must_use]
pub fn volume_window(
    lines: &[ViewerLine],
    max_bytes: usize,
    from_end: bool,
) -> std::ops::Range<usize> {
    let mut total = 0_usize;
    let mut count = 0;
    for index in 0..lines.len() {
        let line = &lines[if from_end {
            lines.len() - 1 - index
        } else {
            index
        }];
        total = total.saturating_add(line.text.len());
        if count > 0 && total > max_bytes {
            break;
        }
        count += 1;
    }
    if from_end {
        lines.len() - count..lines.len()
    } else {
        0..count
    }
}

/// A point-in-time snapshot. The final visible line may still be indexing.
#[derive(Clone, Debug, Default)]
pub struct IndexProgress {
    pub indexed_bytes: u64,
    pub line_count: u64,
    pub complete: bool,
    pub cancelled: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewerLine {
    /// Zero-based line number.
    pub number: u64,
    /// Byte offset in the file, after a BOM if present.
    pub offset: u64,
    pub text: String,
    /// Extremely long lines are capped to keep a viewport bounded.
    pub truncated: bool,
    /// More bytes may be appended to this line while indexing continues.
    pub partial: bool,
    /// Syntax highlighting of `text` (byte ranges), empty without a language
    /// set by [`ViewerFile::set_syntax`].
    pub spans: Vec<Span>,
}

struct Index {
    progress: IndexProgress,
    checkpoints: Vec<u64>,
    last_line_start: u64,
}

/// The highlighting of a file: its language and the lexer state at the start
/// of every checkpoint line (`states[k]` is the state at line
/// `k * CHECKPOINT_LINES`), computed by a background thread that follows the
/// index.
struct SyntaxIndex {
    language: Option<&'static Language>,
    /// Counts the changes of language, so an old thread stops.
    generation: u64,
    states: Vec<LexState>,
}

/// Owns the indexing task; dropping it requests cancellation.
pub struct ViewerFile {
    file: Arc<Source>,
    index: Arc<Mutex<Index>>,
    syntax: Arc<Mutex<SyntaxIndex>>,
    cancel: CancelToken,
    encoding: &'static Encoding,
    len: u64,
    /// The first and the last bytes as they were when opened.
    seams: (Vec<u8>, Vec<u8>),
    /// The temporary file of a formatted view, removed with the viewer file.
    #[allow(dead_code)] // Held for its drop.
    temp: Option<tempfile::TempPath>,
    /// Terminal colour codes are left out of the lines and the text search.
    hide_sgr: AtomicBool,
}

impl ViewerFile {
    /// Auto-detects encoding unless `encoding` is supplied. The file's BOM is
    /// skipped only when it matches the selected encoding.
    ///
    pub fn open(path: impl AsRef<Path>, encoding: Option<&'static Encoding>) -> io::Result<Self> {
        let mut file = File::open(path.as_ref())?;
        let len = file.metadata()?.len();
        let mut sample = vec![0; bounded_len(len, CHUNK)];
        file.read_exact(&mut sample)?;
        let bom = Encoding::for_bom(&sample);
        let encoding = encoding.unwrap_or_else(|| {
            bom.map_or_else(
                || {
                    let mut detector = EncodingDetector::new(Iso2022JpDetection::Allow);
                    detector.feed(&sample, len <= CHUNK as u64);
                    detector.guess(None, Utf8Detection::Allow)
                },
                |(encoding, _)| encoding,
            )
        });
        let start = bom
            .filter(|(found, _)| *found == encoding)
            .map_or(0, |(_, n)| n as u64);
        drop(file);
        let file = Arc::new(Source::open(path.as_ref())?);
        let seams = read_seams(&file, len)?;
        let index = Index {
            progress: IndexProgress {
                indexed_bytes: start,
                ..IndexProgress::default()
            },
            checkpoints: vec![start],
            last_line_start: start,
        };
        Self::indexing(file, index, encoding, len, seams, (start, 0))
    }

    /// Starts indexing `file` from the line start `from`, before which there
    /// are the given number of lines, as `index` already says.
    fn indexing(
        file: Arc<Source>,
        index: Index,
        encoding: &'static Encoding,
        len: u64,
        seams: (Vec<u8>, Vec<u8>),
        (from, lines): (u64, u64),
    ) -> io::Result<Self> {
        let index = Arc::new(Mutex::new(index));
        let cancel = CancelToken::default();
        let worker_file = Arc::clone(&file);
        let worker_index = Arc::clone(&index);
        let worker_cancel = cancel.clone();
        thread::Builder::new()
            .name("viewer-index".into())
            .spawn(move || {
                build_index(
                    &worker_file,
                    &worker_index,
                    &worker_cancel,
                    encoding,
                    (from, lines),
                    len,
                );
            })?;
        Ok(Self {
            file,
            index,
            syntax: Arc::new(Mutex::new(SyntaxIndex {
                language: None,
                generation: 0,
                states: vec![LexState::default()],
            })),
            cancel,
            encoding,
            len,
            seams,
            temp: None,
            hide_sgr: AtomicBool::new(false),
        })
    }

    /// The file at `path` when it is this one with more written at its end (a
    /// log): only what was added is indexed, and the encoding, the language and
    /// the saved highlighting states are kept. `None` when it is not (or this
    /// one is not indexed to its end yet): open it anew then. The caller says
    /// that it is the same file; only its start and old end are compared.
    ///
    /// # Errors
    ///
    /// The file cannot be read.
    pub fn grown(&self, path: impl AsRef<Path>) -> io::Result<Option<Self>> {
        let len = File::open(path.as_ref())?.metadata()?.len();
        let (last_line_start, lines, checkpoints) = {
            let index = lock_io(&self.index, "viewer index")?;
            if !index.progress.complete || len <= self.len || self.len == 0 {
                return Ok(None);
            }
            let partial = u64::from(index.last_line_start < self.len);
            (
                index.last_line_start,
                index.progress.line_count.saturating_sub(partial),
                index.checkpoints.clone(),
            )
        };
        let file = Arc::new(Source::open(path.as_ref())?);
        if read_seams(&file, self.len)? != self.seams {
            return Ok(None);
        }
        let seams = read_seams(&file, len)?;
        let index = Index {
            progress: IndexProgress {
                indexed_bytes: last_line_start,
                line_count: lines,
                ..IndexProgress::default()
            },
            checkpoints,
            last_line_start,
        };
        let grown = Self::indexing(
            file,
            index,
            self.encoding,
            len,
            seams,
            (last_line_start, lines),
        )?;
        let (language, states) = self.syntax.lock().map_or((None, Vec::new()), |syntax| {
            (syntax.language, syntax.states.clone())
        });
        grown.set_hide_sgr(self.hides_sgr());
        grown.highlight(language, states);
        Ok(Some(grown))
    }

    /// The formatted (re-indented) text of the file at `path`, read as
    /// `encoding`, as a viewer file of its own (UTF-8, in a temporary file
    /// that goes away with it): the first `limit` bytes of the file, see
    /// [`format::format_file`].
    ///
    /// # Errors
    ///
    /// Reading, writing the temporary file or opening it failed, or `cancel`
    /// was set.
    pub fn open_formatted(
        path: impl AsRef<Path>,
        encoding: &'static Encoding,
        kind: format::FormatKind,
        limit: u64,
        cancel: &CancelToken,
    ) -> io::Result<(Self, format::FormatReport)> {
        let temp = lcmd_vfs::temp::file("lcmd-formatted-", "")?;
        let (file, temp_path) = temp.into_parts();
        let mut writer = io::BufWriter::new(file);
        let report =
            format::format_file(path.as_ref(), encoding, kind, limit, cancel, &mut writer)?;
        writer.flush()?;
        drop(writer);
        let mut viewer = Self::open(&temp_path, Some(encoding_rs::UTF_8))?;
        viewer.temp = Some(temp_path);
        Ok((viewer, report))
    }

    /// Opens a temporary file of UTF-8 text, which is removed with the viewer
    /// file (the text a viewer plugin sent).
    ///
    /// # Errors
    ///
    /// The file cannot be read.
    pub fn open_temporary(path: tempfile::TempPath) -> io::Result<Self> {
        let mut viewer = Self::open(&path, Some(encoding_rs::UTF_8))?;
        viewer.temp = Some(path);
        Ok(viewer)
    }

    /// Leaves the terminal colour codes of a log out of the lines returned
    /// and out of what a text search looks through ([`ansi`]); the bytes
    /// keep them. Returns whether that changed. Not in UTF-16, where the codes
    /// stay. Call it before [`set_syntax`](Self::set_syntax).
    pub fn set_hide_sgr(&self, hide: bool) -> bool {
        let hide = hide && !is_utf16(self.encoding);
        self.hide_sgr.swap(hide, Ordering::Relaxed) != hide
    }

    /// Whether colour codes are left out.
    #[must_use]
    pub fn hides_sgr(&self) -> bool {
        self.hide_sgr.load(Ordering::Relaxed)
    }

    /// Highlights the lines [`read_lines`](Self::read_lines) returns in this
    /// language (`None`: no highlighting). A background thread follows the
    /// index and saves the lexer state at each checkpoint; until it has come
    /// that far, a read computes the state it needs itself.
    pub fn set_syntax(&self, language: Option<&'static Language>) {
        self.highlight(language, Vec::new());
    }

    /// [`Self::set_syntax`] with the states already known (of the start of the
    /// file, one per checkpoint).
    fn highlight(&self, language: Option<&'static Language>, mut states: Vec<LexState>) {
        if states.is_empty() {
            states.push(LexState::default());
        }
        let resume = states.len() - 1;
        let state = states[resume];
        let generation = {
            let Ok(mut syntax) = self.syntax.lock() else {
                return;
            };
            syntax.generation = syntax.generation.wrapping_add(1);
            syntax.language = language;
            syntax.states = states;
            syntax.generation
        };
        let Some(language) = language else {
            return;
        };
        let worker = SyntaxWorker {
            hide_sgr: self.hides_sgr(),
            file: Arc::clone(&self.file),
            index: Arc::clone(&self.index),
            syntax: Arc::clone(&self.syntax),
            cancel: self.cancel.clone(),
            encoding: self.encoding,
            highlighter: language.highlighter(),
            generation,
            from: (resume, state),
        };
        // Failing to start the thread only costs the saved states.
        let _ = thread::Builder::new()
            .name("viewer-syntax".into())
            .spawn(move || worker.run());
    }

    /// The language set by [`set_syntax`](Self::set_syntax).
    pub fn syntax(&self) -> Option<&'static Language> {
        self.syntax.lock().ok().and_then(|syntax| syntax.language)
    }

    /// How many checkpoints have a saved lexer state (for tests and progress).
    pub fn syntax_checkpoints(&self) -> usize {
        self.syntax.lock().map_or(0, |syntax| syntax.states.len())
    }

    /// Opens with an encoding label such as `"utf-8"` or `"windows-1252"`.
    pub fn open_with_label(path: impl AsRef<Path>, label: &str) -> io::Result<Self> {
        let encoding = Encoding::for_label(label.as_bytes())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unknown encoding label"))?;
        Self::open(path, Some(encoding))
    }

    pub fn encoding(&self) -> &'static Encoding {
        self.encoding
    }
    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// Returns the latest indexing snapshot.
    pub fn progress(&self) -> IndexProgress {
        match self.index.lock() {
            Ok(index) => index.progress.clone(),
            Err(poisoned) => {
                let mut progress = poisoned.into_inner().progress.clone();
                progress.complete = false;
                progress.error = Some("viewer indexing state lock poisoned".into());
                progress
            }
        }
    }
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Returns indexed lines, without line terminators. At most 1024 lines
    /// are returned; the final visible line may be a partial indexed prefix.
    pub fn read_lines(
        &self,
        start: u64,
        count: usize,
        cancel: &CancelToken,
    ) -> io::Result<Vec<ViewerLine>> {
        check_cancel(cancel)?;
        let (progress, last_line_start, mut pos, mut number) = {
            let index = lock_io(&self.index, "viewer index")?;
            if start >= index.progress.line_count {
                return Ok(Vec::new());
            }
            let checkpoint = start / CHECKPOINT_LINES;
            let checkpoint_index = usize::try_from(checkpoint)
                .ok()
                .and_then(|checkpoint| index.checkpoints.get(checkpoint))
                .copied()
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        crate::i18n::gettext("viewer index checkpoint missing"),
                    )
                })?;
            (
                index.progress.clone(),
                index.last_line_start,
                checkpoint_index,
                checkpoint * CHECKPOINT_LINES,
            )
        };
        let _held = self.file.hold();
        let mut reader = Scanner::new(&self.file, progress.indexed_bytes, self.encoding);
        let end_number = start
            .saturating_add(count.min(MAX_ROWS) as u64)
            .min(progress.line_count);
        let highlighter = self
            .syntax
            .lock()
            .ok()
            .and_then(|syntax| syntax.language)
            .map(Language::highlighter);
        let mut lex_state = LexState::default();
        if let Some(highlighter) = highlighter {
            // The state at the checkpoint line, then through the lines up to
            // the first one asked for.
            let checkpoint = number / CHECKPOINT_LINES;
            let (known, from_offset, known_at) = self.known_state(checkpoint, pos);
            let lines_to_lex = start - known_at * CHECKPOINT_LINES;
            let from = if known_at == checkpoint {
                pos
            } else {
                from_offset
            };
            let (state, offset) = lex_lines(
                &self.file,
                (self.encoding, self.hides_sgr()),
                highlighter,
                (from, progress.indexed_bytes),
                lines_to_lex,
                known,
                cancel,
            )?;
            lex_state = state;
            pos = offset;
            number = start;
        }
        let mut lines = Vec::new();
        while number < end_number {
            check_cancel(cancel)?;
            let newline = if pos == last_line_start && pos < progress.indexed_bytes {
                None
            } else {
                reader.next_newline(pos, cancel)?
            };
            let (mut end, next) =
                newline.unwrap_or((progress.indexed_bytes, progress.indexed_bytes));
            if number >= start {
                let (cr_len, cr_len_bytes) = if is_utf16(self.encoding) {
                    (2_u64, 2_usize)
                } else {
                    (1, 1)
                };
                if newline.is_some() && end.saturating_sub(pos) >= cr_len {
                    let bytes = read_at(&self.file, end - cr_len, cr_len_bytes)?;
                    if bytes == cr_bytes(self.encoding) {
                        end -= cr_len;
                    }
                }
                let length = end.saturating_sub(pos);
                let bytes = read_at(&self.file, pos, bounded_len(length, MAX_LINE_BYTES))?;
                let (mut text, _) = self.encoding.decode_without_bom_handling(&bytes);
                let mut colours = Vec::new();
                if self.hides_sgr() {
                    let cut =
                        length > MAX_LINE_BYTES as u64 || (newline.is_none() && !progress.complete);
                    let (shown, found) = ansi::strip_sgr(&text, cut);
                    if let std::borrow::Cow::Owned(shown) = shown {
                        text = shown.into();
                        colours = found;
                    }
                }
                let mut spans = Vec::new();
                if let Some(highlighter) = highlighter {
                    lex_state = highlighter.lex_line(&text, lex_state, &mut spans);
                    ansi::overlay(&mut spans, &colours);
                }
                lines.push(ViewerLine {
                    number,
                    offset: pos,
                    text: text.into_owned(),
                    truncated: length > MAX_LINE_BYTES as u64,
                    partial: newline.is_none() && !progress.complete,
                    spans,
                });
            }
            pos = next;
            number += 1;
        }
        Ok(lines)
    }

    /// The newest saved lexer state at or before `checkpoint`: the state, the
    /// byte offset of its checkpoint line and its checkpoint number. Falls
    /// back to the file start. `offset` is the offset of `checkpoint`.
    fn known_state(&self, checkpoint: u64, offset: u64) -> (LexState, u64, u64) {
        let known = self.syntax.lock().ok().and_then(|syntax| {
            let last = syntax.states.len().checked_sub(1)?;
            let at = usize::try_from(checkpoint).map_or(last, |wanted| wanted.min(last));
            Some((syntax.states[at], at as u64))
        });
        let Some((state, at)) = known else {
            return (LexState::default(), 0, 0);
        };
        if at == checkpoint {
            return (state, offset, at);
        }
        let from = self
            .index
            .lock()
            .ok()
            .and_then(|index| index.checkpoints.get(usize::try_from(at).ok()?).copied());
        match from {
            Some(from) => (state, from, at),
            None => (LexState::default(), 0, 0),
        }
    }

    /// Finds the indexed line containing a byte offset, or `None` if the
    /// offset is not indexed yet. EOF maps to the last line when complete.
    pub fn line_for_offset(&self, offset: u64, cancel: &CancelToken) -> io::Result<Option<u64>> {
        check_cancel(cancel)?;
        let (progress, last_line_start, mut pos, mut number) = {
            let index = lock_io(&self.index, "viewer index")?;
            let progress = index.progress.clone();
            if progress.line_count == 0
                || offset > self.len
                || (offset >= progress.indexed_bytes && !progress.complete)
            {
                return Ok(None);
            }
            let checkpoint = index
                .checkpoints
                .partition_point(|&p| p <= offset)
                .saturating_sub(1)
                .min(
                    usize::try_from((progress.line_count - 1) / CHECKPOINT_LINES)
                        .unwrap_or(usize::MAX),
                );
            let checkpoint_offset =
                index.checkpoints.get(checkpoint).copied().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        crate::i18n::gettext("viewer index checkpoint missing"),
                    )
                })?;
            let line_number = u64::try_from(checkpoint)
                .ok()
                .and_then(|checkpoint| checkpoint.checked_mul(CHECKPOINT_LINES))
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "viewer checkpoint overflow")
                })?;
            (
                progress,
                index.last_line_start,
                checkpoint_offset,
                line_number,
            )
        };
        let _held = self.file.hold();
        let mut reader = Scanner::new(&self.file, progress.indexed_bytes, self.encoding);
        while number + 1 < progress.line_count {
            if pos == last_line_start {
                break;
            }
            match reader.next_newline(pos, cancel)? {
                Some((_, next)) if next <= offset => {
                    pos = next;
                    number += 1;
                }
                _ => break,
            }
        }
        Ok(Some(number))
    }

    /// Reads a bounded byte range for hex or binary rendering.
    pub fn read_bytes(
        &self,
        offset: u64,
        length: usize,
        cancel: &CancelToken,
    ) -> io::Result<Vec<u8>> {
        check_cancel(cancel)?;
        let n = bounded_len(self.len.saturating_sub(offset), length.min(MAX_READ));
        read_at(&self.file, offset, n)
    }

    /// Finds the first exact byte sequence at or after `start`.
    pub fn find_bytes(
        &self,
        needle: &[u8],
        start: u64,
        cancel: &CancelToken,
    ) -> io::Result<Option<u64>> {
        self.find_aligned(needle, start, cancel, false)
    }

    fn find_aligned(
        &self,
        needle: &[u8],
        start: u64,
        cancel: &CancelToken,
        aligned: bool,
    ) -> io::Result<Option<u64>> {
        check_cancel(cancel)?;
        search::check_needle(needle)?;
        let mut found = None;
        let pattern = search::Pattern {
            bytes: needle,
            aligned,
            visible: false,
        };
        self.scan(&pattern, start.min(self.len)..self.len, cancel, &mut |at| {
            found = Some(at);
            false
        })?;
        Ok(found)
    }

    /// The bytes of `text` in the encoding of the file.
    fn encode(&self, text: &str) -> io::Result<Vec<u8>> {
        Ok(if is_utf16(self.encoding) {
            text.encode_utf16()
                .flat_map(|unit| {
                    if self.encoding == UTF_16LE {
                        unit.to_le_bytes()
                    } else {
                        unit.to_be_bytes()
                    }
                })
                .collect()
        } else {
            let (bytes, _, errors) = self.encoding.encode(text);
            if errors {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    gettext("text is not representable in this encoding"),
                ));
            }
            bytes.into_owned()
        })
    }

    /// Case-sensitive text search, returning a byte offset.
    pub fn find_text(
        &self,
        text: &str,
        start: u64,
        cancel: &CancelToken,
    ) -> io::Result<Option<u64>> {
        check_cancel(cancel)?;
        let bytes = self.encode(text)?;
        if self.hides_sgr() {
            return Ok(self
                .search(search::Needle::Text(text), start, false, cancel)?
                .filter(|found| !found.wrapped)
                .map(|found| found.offset));
        }
        self.find_aligned(&bytes, start, cancel, is_utf16(self.encoding))
    }
}

/// The start of a file that is not on the local disk (a member of an archive
/// or disk image, a remote file), copied into a private temporary file so that
/// the viewer can open it like a local one. The file is removed when this
/// value is dropped.
#[derive(Debug)]
pub struct SpooledFile {
    path: tempfile::TempPath,
    truncated: bool,
}

/// A compressed file that stops being read once `cancel` is set, also while
/// its decoder goes on without giving anything.
struct Cancellable {
    file: File,
    cancel: CancelToken,
}

impl Read for Cancellable {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            // Not `Interrupted`, which readers try again.
            return Err(io::Error::other("cancelled"));
        }
        self.file.read(buffer)
    }
}

impl Seek for Cancellable {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

/// Ends the data where reading it fails and keeps the error.
struct Recording<R> {
    reader: R,
    error: Option<io::Error>,
}

impl<R: Read> Read for Recording<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.error.is_some() {
            return Ok(0);
        }
        match self.reader.read(buffer) {
            Err(error) if error.kind() != io::ErrorKind::Interrupted => {
                self.error = Some(error);
                Ok(0)
            }
            other => other,
        }
    }
}

impl SpooledFile {
    /// The content of the compressed file at `path`, unpacked with `codec`
    /// into a temporary file as [`copy_from`](Self::copy_from) does, up to
    /// `limit` bytes. Damaged data gives what could be read before it, with
    /// the error.
    ///
    /// # Errors
    ///
    /// Nothing could be unpacked, writing the temporary file failed, or
    /// `cancel` was set (kind `Interrupted`).
    pub fn unpack(
        path: &Path,
        codec: Codec,
        limit: u64,
        cancel: &CancelToken,
    ) -> io::Result<(Self, Option<io::Error>)> {
        let packed = Cancellable {
            file: File::open(path)?,
            cancel: cancel.clone(),
        };
        let mut content = Recording {
            reader: codec.decoder_within(Box::new(packed), VIEW_DECODER_MEMORY)?,
            error: None,
        };
        let copy = Self::copy_from(&mut content, cancel, limit, false)?;
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        match content.error {
            Some(error) if copy.path.metadata()?.len() == 0 => Err(error),
            error => Ok((copy, error)),
        }
    }

    /// The header and the text of the message saved by Outlook at `path`, up to `limit`
    /// bytes, in a temporary file as [`copy_from`](Self::copy_from) makes it; `None`
    /// when the file is no such message.
    ///
    /// # Errors
    ///
    /// The file cannot be read, writing the temporary file failed, or `cancel` was
    /// set (kind `Interrupted`).
    pub fn outlook_text(path: &Path, limit: u64, cancel: &CancelToken) -> io::Result<Option<Self>> {
        let text = crate::vfs::archive::outlook_text(Box::new(File::open(path)?), cancel);
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        text?
            .map(|mut text| Self::copy_from(&mut text, cancel, limit, false))
            .transpose()
    }

    /// Copies up to `limit` bytes of `reader` into a new temporary file
    /// (`lcmd-member-…` in the user's temporary folder, in portable mode in
    /// `lcmd-data/temp`, see [`lcmd_vfs::temp`]; created exclusively with
    /// owner-only permissions and a random name, never through a link).
    /// With `verify`, the rest of `reader` is read (and dropped) too, so that
    /// a checksum or a wrong password shows up before anything is displayed.
    ///
    /// # Errors
    ///
    /// Reading `reader` or writing the temporary file failed (an error of
    /// `reader` is passed on unchanged), or `cancel` was set (kind
    /// `Interrupted`). The temporary file is removed then.
    pub fn copy_from(
        reader: &mut impl Read,
        cancel: &CancelToken,
        limit: u64,
        verify: bool,
    ) -> io::Result<Self> {
        let (file, path) = lcmd_vfs::temp::file("lcmd-member-", "")?.into_parts();
        let mut writer = io::BufWriter::new(file);
        let mut chunk = vec![0; CHUNK].into_boxed_slice();
        let mut written = 0_u64;
        let mut truncated = false;
        loop {
            if cancel.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            let count = reader.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            let accepted = count.min(usize::try_from(limit - written).unwrap_or(usize::MAX));
            writer.write_all(&chunk[..accepted])?;
            written += accepted as u64;
            if accepted < count {
                truncated = true;
                if !verify {
                    break;
                }
            }
        }
        writer.flush()?;
        Ok(Self { path, truncated })
    }

    /// The temporary file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the source was longer than the limit, so only its start was
    /// copied.
    #[must_use]
    pub fn truncated(&self) -> bool {
        self.truncated
    }
}

impl Drop for ViewerFile {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn is_utf16(encoding: &'static Encoding) -> bool {
    encoding == UTF_16LE || encoding == UTF_16BE
}

fn cr_bytes(encoding: &'static Encoding) -> &'static [u8] {
    if encoding == UTF_16LE {
        b"\r\0"
    } else if encoding == UTF_16BE {
        b"\0\r"
    } else {
        b"\r"
    }
}

fn check_cancel(cancel: &CancelToken) -> io::Result<()> {
    if cancel.is_cancelled() {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            crate::i18n::gettext("viewer operation cancelled"),
        ))
    } else {
        Ok(())
    }
}

fn bounded_len(value: u64, limit: usize) -> usize {
    usize::try_from(value).map_or(limit, |value| value.min(limit))
}

fn lock_io<'a, T>(mutex: &'a Mutex<T>, name: &str) -> io::Result<MutexGuard<'a, T>> {
    mutex
        .lock()
        .map_err(|_| io::Error::other(format!("{name} lock poisoned")))
}

fn read_at(file: &Source, offset: u64, length: usize) -> io::Result<Vec<u8>> {
    file.read_at(offset, length)
}

fn newline_positions<'a>(
    bytes: &'a [u8],
    base: u64,
    encoding: &'static Encoding,
) -> impl Iterator<Item = (u64, u64)> + 'a {
    let utf16 = is_utf16(encoding);
    memchr_iter(b'\n', bytes).filter_map(move |i| {
        if !utf16 {
            Some((base + i as u64, base + i as u64 + 1))
        } else if encoding == UTF_16LE && i % 2 == 0 && bytes.get(i + 1) == Some(&0) {
            Some((base + i as u64, base + i as u64 + 2))
        } else if encoding == UTF_16BE && i % 2 == 1 && bytes[i - 1] == 0 {
            Some((base + i as u64 - 1, base + i as u64 + 1))
        } else {
            None
        }
    })
}

/// The first and the last [`SEAM_BYTES`] of the first `len` bytes.
fn read_seams(file: &Source, len: u64) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let _held = file.hold();
    let size = bounded_len(len, SEAM_BYTES);
    Ok((
        read_at(file, 0, size)?,
        read_at(file, len - size as u64, size)?,
    ))
}

fn build_index(
    file: &Source,
    index: &Mutex<Index>,
    cancel: &CancelToken,
    encoding: &'static Encoding,
    (start, lines): (u64, u64),
    len: u64,
) {
    let result = (|| -> io::Result<()> {
        let _held = file.hold();
        let mut offset = start;
        let mut line_count = lines;
        let mut last_line_start = start;
        while offset < len {
            check_cancel(cancel)?;
            let bytes = read_at(file, offset, bounded_len(len - offset, CHUNK))?;
            let mut checkpoints = Vec::new();
            for (_, next) in newline_positions(&bytes, offset, encoding) {
                line_count = line_count.checked_add(1).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "viewer line count overflow")
                })?;
                last_line_start = next;
                if line_count.is_multiple_of(CHECKPOINT_LINES) {
                    checkpoints.push(next);
                }
            }
            offset += bytes.len() as u64;
            let mut state = lock_io(index, "viewer index")?;
            state.checkpoints.extend(checkpoints);
            state.progress.indexed_bytes = offset;
            state.progress.line_count = line_count + u64::from(offset > last_line_start);
            state.last_line_start = last_line_start;
        }
        check_cancel(cancel)?;
        if last_line_start < len {
            line_count = line_count.checked_add(1).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "viewer line count overflow")
            })?;
        }
        let mut state = lock_io(index, "viewer index")?;
        state.progress.line_count = line_count;
        state.progress.complete = true;
        Ok(())
    })();
    if let Err(error) = result {
        let mut state = match index.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if error.kind() == io::ErrorKind::Interrupted {
            state.progress.cancelled = true;
        } else {
            state.progress.error = Some(error.to_string());
        }
    }
}

/// Follows the index and saves the lexer state at every checkpoint.
struct SyntaxWorker {
    hide_sgr: bool,
    file: Arc<Source>,
    index: Arc<Mutex<Index>>,
    syntax: Arc<Mutex<SyntaxIndex>>,
    cancel: CancelToken,
    encoding: &'static Encoding,
    highlighter: Highlighter,
    generation: u64,
    /// The checkpoint to start at and the state there.
    from: (usize, LexState),
}

impl SyntaxWorker {
    fn run(&self) {
        let (mut checkpoint, mut state) = self.from;
        loop {
            if self.cancel.is_cancelled() || !self.current() {
                return;
            }
            let range = {
                let Ok(index) = self.index.lock() else {
                    return;
                };
                match (
                    index.checkpoints.get(checkpoint),
                    index.checkpoints.get(checkpoint + 1),
                ) {
                    (Some(&from), Some(&to)) => Some((from, to)),
                    _ if index.progress.complete
                        || index.progress.cancelled
                        || index.progress.error.is_some() =>
                    {
                        return;
                    }
                    _ => None,
                }
            };
            let Some((from, to)) = range else {
                thread::sleep(Duration::from_millis(4));
                continue;
            };
            let Ok((next, _)) = lex_lines(
                &self.file,
                (self.encoding, self.hide_sgr),
                self.highlighter,
                (from, to),
                CHECKPOINT_LINES,
                state,
                &self.cancel,
            ) else {
                return;
            };
            state = next;
            let Ok(mut syntax) = self.syntax.lock() else {
                return;
            };
            if syntax.generation != self.generation || syntax.states.len() != checkpoint + 1 {
                return;
            }
            syntax.states.push(state);
            checkpoint += 1;
        }
    }

    /// Whether the language was not changed since this thread started.
    fn current(&self) -> bool {
        self.syntax
            .lock()
            .is_ok_and(|syntax| syntax.generation == self.generation)
    }
}

/// Lexes up to `max_lines` lines of the bytes `range` (start and end offsets,
/// the start at a line start) from `state` and returns the state after them
/// and the offset after the last line lexed. Lines are decoded exactly as
/// [`ViewerFile::read_lines`] does (cut at `MAX_LINE_BYTES`, the carriage
/// return of a CR LF dropped), so both see the same text.
fn lex_lines(
    file: &Source,
    (encoding, hide_sgr): (&'static Encoding, bool),
    highlighter: Highlighter,
    (from, end): (u64, u64),
    max_lines: u64,
    mut state: LexState,
    cancel: &CancelToken,
) -> io::Result<(LexState, u64)> {
    let cr = cr_bytes(encoding);
    let mut line: Vec<u8> = Vec::new();
    let mut line_len = 0_u64;
    let mut lines = 0_u64;
    let mut spans = Vec::new();
    let mut pos = from;
    let _held = file.hold();
    let mut finish = |line: &mut Vec<u8>, line_len: &mut u64, state: &mut LexState| {
        if *line_len <= MAX_LINE_BYTES as u64 && line.ends_with(cr) {
            line.truncate(line.len() - cr.len());
        }
        let (mut text, _) = encoding.decode_without_bom_handling(line);
        if hide_sgr && let std::borrow::Cow::Owned(shown) = ansi::strip_sgr(&text, false).0 {
            text = shown.into();
        }
        spans.clear();
        *state = highlighter.lex_line(&text, *state, &mut spans);
        line.clear();
        *line_len = 0;
    };
    while pos < end && lines < max_lines {
        check_cancel(cancel)?;
        let chunk = read_at(file, pos, bounded_len(end - pos, CHUNK))?;
        let mut cursor = 0_usize;
        for (newline, next) in newline_positions(&chunk, pos, encoding) {
            let (Ok(newline), Ok(next)) =
                (usize::try_from(newline - pos), usize::try_from(next - pos))
            else {
                break;
            };
            if newline < cursor {
                continue;
            }
            append_capped(&mut line, &chunk[cursor..newline]);
            line_len += (newline - cursor) as u64;
            finish(&mut line, &mut line_len, &mut state);
            cursor = next;
            lines += 1;
            if lines == max_lines {
                return Ok((state, pos + next as u64));
            }
        }
        append_capped(&mut line, &chunk[cursor..]);
        line_len += (chunk.len() - cursor) as u64;
        pos += chunk.len() as u64;
    }
    if line_len > 0 && lines < max_lines {
        finish(&mut line, &mut line_len, &mut state);
    }
    Ok((state, pos.min(end)))
}

/// Appends `bytes` to `line` while it holds fewer than `MAX_LINE_BYTES`.
fn append_capped(line: &mut Vec<u8>, bytes: &[u8]) {
    let room = MAX_LINE_BYTES.saturating_sub(line.len());
    line.extend_from_slice(&bytes[..bytes.len().min(room)]);
}

struct Scanner<'a> {
    file: &'a Source,
    end: u64,
    encoding: &'static Encoding,
    base: u64,
    buf: Vec<u8>,
}

impl<'a> Scanner<'a> {
    fn new(file: &'a Source, end: u64, encoding: &'static Encoding) -> Self {
        Self {
            file,
            end,
            encoding,
            base: 0,
            buf: Vec::new(),
        }
    }

    fn next_newline(
        &mut self,
        mut pos: u64,
        cancel: &CancelToken,
    ) -> io::Result<Option<(u64, u64)>> {
        while pos < self.end {
            check_cancel(cancel)?;
            if pos < self.base || pos >= self.base + self.buf.len() as u64 {
                self.base = pos;
                self.buf = read_at(self.file, pos, bounded_len(self.end - pos, CHUNK))?;
            }
            let relative = usize::try_from(pos - self.base).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "viewer scan offset overflow")
            })?;
            // UTF-16 checkpoints and chunk boundaries are code-unit aligned.
            if let Some(found) = newline_positions(&self.buf[relative..], pos, self.encoding).next()
            {
                return Ok(Some(found));
            }
            pos = self.base + self.buf.len() as u64;
        }
        Ok(None)
    }
}

#[cfg(test)]
#[path = "viewer/unpack_tests.rs"]
mod unpack_tests;

#[cfg(test)]
mod tests {

    #[test]
    fn spooled_file_keeps_the_start_and_says_when_it_cut() {
        let cancel = CancelToken::default();
        let data = vec![b'x'; 200_000];
        let whole = SpooledFile::copy_from(&mut &data[..], &cancel, 1 << 20, false).unwrap();
        assert!(!whole.truncated());
        assert_eq!(std::fs::read(whole.path()).unwrap(), data);
        let cut = SpooledFile::copy_from(&mut &data[..], &cancel, 70_000, false).unwrap();
        assert!(cut.truncated());
        assert_eq!(std::fs::read(cut.path()).unwrap().len(), 70_000);
        // Exactly the limit is not a cut.
        let exact = SpooledFile::copy_from(&mut &data[..], &cancel, 200_000, true).unwrap();
        assert!(!exact.truncated());
    }

    struct Failing;
    impl Read for Failing {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("boom"))
        }
    }

    #[test]
    fn spooled_file_is_private_and_removed_on_drop_and_on_errors() {
        let cancel = CancelToken::default();
        let spooled = SpooledFile::copy_from(&mut &b"abc"[..], &cancel, 10, false).unwrap();
        let path = spooled.path().to_owned();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        assert!(meta.is_file(), "a regular file, not a link");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                meta.permissions().mode() & 0o177,
                0,
                "owner-only, not executable"
            );
        }
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("lcmd-member-")
        );
        drop(spooled);
        assert!(!path.exists());
        // A failing reader and a cancelled copy leave nothing behind.
        assert!(SpooledFile::copy_from(&mut Failing, &cancel, 10, false).is_err());
        let stopped = CancelToken::default();
        stopped.cancel();
        let error = SpooledFile::copy_from(&mut &b"abc"[..], &stopped, 10, false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }

    struct Counting<'a>(&'a [u8], usize);
    impl Read for Counting<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(out)?;
            self.1 += n;
            Ok(n)
        }
    }

    #[test]
    fn spooled_file_with_verify_reads_past_the_limit() {
        let data = vec![1_u8; 300_000];
        let cancel = CancelToken::default();
        let mut reader = Counting(&data, 0);
        let spooled = SpooledFile::copy_from(&mut reader, &cancel, 10, true).unwrap();
        assert!(spooled.truncated());
        assert_eq!(reader.1, data.len());
    }

    #[test]
    fn wrap_chunks_cover_the_text_on_character_boundaries() {
        assert_eq!(wrap_chunks("", 10), vec![0..0]);
        assert_eq!(wrap_chunks("short", 10), vec![0..5]);
        let text = "word ".repeat(100);
        let ranges = wrap_chunks(&text, 64);
        assert!(ranges.len() > 5);
        let mut next = 0;
        for range in &ranges {
            assert_eq!(range.start, next);
            assert!(range.len() <= 64);
            next = range.end;
        }
        assert_eq!(next, text.len());
        // Pieces end after a space, so words stay whole.
        assert!(
            ranges
                .iter()
                .all(|range| text[range.clone()].ends_with(' '))
        );
        // No whitespace and multi-byte characters: cut on character boundaries.
        let text = "żółć".repeat(50);
        let ranges = wrap_chunks(&text, 7);
        assert!(ranges.iter().all(|range| range.len() <= 7));
        assert_eq!(
            ranges
                .iter()
                .map(|range| &text[range.clone()])
                .collect::<String>(),
            text
        );
    }

    #[test]
    fn volume_window_caps_text_but_keeps_one_line() {
        let line = |number, size| ViewerLine {
            number,
            offset: 0,
            text: "x".repeat(size),
            truncated: false,
            partial: false,
            spans: Vec::new(),
        };
        let lines = [line(0, 10), line(1, 10), line(2, 10), line(3, 10)];
        assert_eq!(volume_window(&lines, 25, false), 0..2);
        assert_eq!(volume_window(&lines, 25, true), 2..4);
        assert_eq!(volume_window(&lines, 1000, false), 0..4);
        let huge = [line(0, 100), line(1, 100)];
        assert_eq!(volume_window(&huge, 25, false), 0..1);
        assert_eq!(volume_window(&huge, 25, true), 1..2);
        assert_eq!(volume_window(&[], 25, true), 0..0);
    }
    use super::*;
    use encoding_rs::{UTF_8, WINDOWS_1252};
    use std::io::Write;
    use std::time::{Duration, Instant};
    use tempfile::NamedTempFile;

    fn model(bytes: &[u8], encoding: Option<&'static Encoding>) -> (NamedTempFile, ViewerFile) {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        let viewer = ViewerFile::open(file.path(), encoding).unwrap();
        (file, viewer)
    }

    fn wait(viewer: &ViewerFile) -> IndexProgress {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let progress = viewer.progress();
            if progress.complete || progress.cancelled || progress.error.is_some() {
                return progress;
            }
            assert!(Instant::now() < deadline, "index timed out: {progress:?}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn mixed_line_endings_bom_and_unterminated_line() {
        let (_file, viewer) = model(b"\xef\xbb\xbfone\r\ntwo\nthree\rlast", None);
        assert_eq!(viewer.encoding(), UTF_8);
        assert_eq!(wait(&viewer).line_count, 3);
        let lines = viewer.read_lines(0, 10, &CancelToken::default()).unwrap();
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["one", "two", "three\rlast"]
        );
        assert_eq!(
            lines.iter().map(|line| line.offset).collect::<Vec<_>>(),
            [3, 8, 12]
        );
    }

    #[test]
    fn utf16_logs_of_windows_are_coloured() {
        // As `setupact.log` and PowerShell transcripts are often written.
        let text = "2024-03-05 10:15:30, Error                 CBS    Failed\r\n";
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let (_file, viewer) = model(&bytes, None);
        wait(&viewer);
        viewer.set_syntax(syntax::language_by_id("log"));
        let lines = viewer.read_lines(0, 1, &CancelToken::default()).unwrap();
        let word = |kind| {
            let span = lines[0].spans.iter().find(|span| span.kind == kind)?;
            Some(&lines[0].text[span.range()])
        };
        assert_eq!(word(syntax::TokenKind::Removed), Some("Error"));
        assert_eq!(word(syntax::TokenKind::Tag), Some("CBS"));
    }

    #[test]
    fn utf16_endianness_and_boundary() {
        for encoding in [UTF_16LE, UTF_16BE] {
            let mut bytes = if encoding == UTF_16LE {
                vec![0xff, 0xfe]
            } else {
                vec![0xfe, 0xff]
            };
            let text = format!("{}\r\nnext\nlast", "x".repeat(CHUNK / 2 - 1));
            for unit in text.encode_utf16() {
                bytes.extend_from_slice(&if encoding == UTF_16LE {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            let (_file, viewer) = model(&bytes, None);
            assert_eq!(viewer.encoding(), encoding);
            assert_eq!(wait(&viewer).line_count, 3);
            let lines = viewer.read_lines(1, 2, &CancelToken::default()).unwrap();
            assert_eq!(
                lines
                    .iter()
                    .map(|line| line.text.as_str())
                    .collect::<Vec<_>>(),
                ["next", "last"]
            );
            assert_eq!(
                viewer
                    .find_text("next", 0, &CancelToken::default())
                    .unwrap(),
                Some((CHUNK + 4) as u64)
            );
        }
    }

    #[test]
    fn empty_trailing_newline_and_sparse_checkpoints() {
        let (_file, viewer) = model(b"", None);
        assert_eq!(wait(&viewer).line_count, 0);
        let bytes = b"x\n".repeat(5000);
        let (_file, viewer) = model(&bytes, Some(UTF_8));
        assert_eq!(wait(&viewer).line_count, 5000);
        let lines = viewer.read_lines(4095, 3, &CancelToken::default()).unwrap();
        assert_eq!(
            lines
                .iter()
                .map(|line| (line.number, line.offset, line.text.as_str()))
                .collect::<Vec<_>>(),
            [(4095, 8190, "x"), (4096, 8192, "x"), (4097, 8194, "x")]
        );
        let cancel = CancelToken::default();
        assert_eq!(viewer.line_for_offset(8191, &cancel).unwrap(), Some(4095));
        assert_eq!(viewer.line_for_offset(8192, &cancel).unwrap(), Some(4096));
        assert_eq!(
            viewer.line_for_offset(bytes.len() as u64, &cancel).unwrap(),
            Some(4999)
        );
        assert_eq!(
            viewer
                .line_for_offset(bytes.len() as u64 + 1, &cancel)
                .unwrap(),
            None
        );
    }

    #[test]
    fn unterminated_carriage_return_is_content() {
        let (_file, viewer) = model(b"first\r\nlast\r", Some(UTF_8));
        assert_eq!(wait(&viewer).line_count, 2);
        let lines = viewer.read_lines(0, 2, &CancelToken::default()).unwrap();
        assert_eq!(lines[0].text, "first");
        assert_eq!(lines[1].text, "last\r");
    }

    #[test]
    fn utf16_search_ignores_unaligned_matches() {
        let (_file, viewer) = model(b"\xff\xfeA\0A\0B\0", None);
        assert!(wait(&viewer).complete);
        assert_eq!(
            viewer.find_text("A", 3, &CancelToken::default()).unwrap(),
            Some(4)
        );
        let (_file, viewer) = model(b"\xff\xfe\0A\0", None);
        assert!(wait(&viewer).complete);
        assert_eq!(
            viewer.find_text("A", 0, &CancelToken::default()).unwrap(),
            None
        );
    }

    #[test]
    fn manual_labels_and_encoding_detection() {
        let (_file, viewer) = model(b"\xe2\x82\xac utf-8", None);
        assert_eq!(viewer.encoding(), UTF_8);
        let file = NamedTempFile::new().unwrap();
        assert!(ViewerFile::open_with_label(file.path(), "windows-1252").is_ok());
        assert!(ViewerFile::open_with_label(file.path(), "not-an-encoding").is_err());
    }

    #[test]
    fn encoding_override_and_search_across_chunks() {
        let mut bytes = vec![b'a'; CHUNK - 2];
        bytes.extend_from_slice(b"caf\xe9\n");
        let (_file, viewer) = model(&bytes, Some(WINDOWS_1252));
        assert!(wait(&viewer).complete);
        let cancel = CancelToken::default();
        assert_eq!(
            viewer.find_text("café", 0, &cancel).unwrap(),
            Some((CHUNK - 2) as u64)
        );
        assert_eq!(
            viewer.find_bytes(b"caf\xe9", 0, &cancel).unwrap(),
            Some((CHUNK - 2) as u64)
        );
        assert_eq!(
            viewer.read_bytes((CHUNK - 2) as u64, 4, &cancel).unwrap(),
            b"caf\xe9"
        );
        assert!(viewer.read_lines(0, 1, &cancel).unwrap()[0].truncated);
        let (_file, short) = model(b"caf\xe9\n", Some(WINDOWS_1252));
        assert!(wait(&short).complete);
        assert_eq!(short.read_lines(0, 1, &cancel).unwrap()[0].text, "café");
    }

    #[test]
    fn long_lines_are_bounded_and_cancelled_operations_stop() {
        let (_file, viewer) = model(&vec![b'a'; MAX_LINE_BYTES * 3], Some(UTF_8));
        assert!(wait(&viewer).complete);
        let line = viewer
            .read_lines(0, 1, &CancelToken::default())
            .unwrap()
            .remove(0);
        assert!(line.truncated);
        assert_eq!(line.text.len(), MAX_LINE_BYTES);
        let cancel = CancelToken::default();
        cancel.cancel();
        assert_eq!(
            viewer.find_bytes(b"z", 0, &cancel).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(
            viewer.read_lines(0, 1, &cancel).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(
            viewer.read_bytes(0, 1, &cancel).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn cancelled_empty_operations_stop_immediately() {
        let (_file, viewer) = model(b"", Some(UTF_8));
        assert!(wait(&viewer).complete);
        let cancel = CancelToken::default();
        cancel.cancel();
        assert_eq!(
            viewer.find_bytes(b"x", 0, &cancel).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(
            viewer.read_lines(0, 0, &cancel).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn poisoned_index_lock_is_reported() {
        let file = NamedTempFile::new().unwrap();
        let index = Arc::new(Mutex::new(Index {
            progress: IndexProgress {
                line_count: 1,
                ..IndexProgress::default()
            },
            checkpoints: vec![0],
            last_line_start: 0,
        }));
        let poisoned = Arc::clone(&index);
        let _ = thread::spawn(move || {
            let _guard = poisoned.lock().unwrap();
            panic!("poison index lock");
        })
        .join();
        let viewer = ViewerFile {
            file: Arc::new(Source::open(file.path()).unwrap()),
            index,
            syntax: Arc::new(Mutex::new(SyntaxIndex {
                language: None,
                generation: 0,
                states: vec![LexState::default()],
            })),
            cancel: CancelToken::default(),
            encoding: UTF_8,
            len: 1,
            seams: (Vec::new(), Vec::new()),
            temp: None,
            hide_sgr: AtomicBool::new(false),
        };
        assert!(viewer.progress().error.is_some());
        assert_eq!(
            viewer
                .read_lines(0, 1, &CancelToken::default())
                .unwrap_err()
                .kind(),
            io::ErrorKind::Other
        );
    }

    /// Waits until the syntax thread has saved the state of every checkpoint.
    fn wait_for_syntax(viewer: &ViewerFile, lines: u64) {
        let wanted = usize::try_from(lines / CHECKPOINT_LINES).unwrap() + 1;
        let deadline = Instant::now() + Duration::from_secs(60);
        while viewer.syntax_checkpoints() < wanted {
            assert!(
                Instant::now() < deadline,
                "syntax thread timed out at {} of {wanted}",
                viewer.syntax_checkpoints()
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// A TOML text whose multi-line string runs across the checkpoint line 2048
    /// and another one that ends exactly on line 4096.
    fn toml_with_strings() -> String {
        use std::fmt::Write as _;
        let mut text = String::new();
        for line in 0..6000_u32 {
            match line {
                2040 | 4000 => text.push_str("text = \"\"\"\n"),
                2041..=2059 | 4001..=4095 => {
                    let _ = writeln!(text, "  key{line} = not a key");
                }
                2060 | 4096 => text.push_str("\"\"\"\n"),
                _ => {
                    let _ = writeln!(text, "key{line} = {line}");
                }
            }
        }
        text
    }

    fn lexed_lines(viewer: &ViewerFile, start: u64, count: usize) -> Vec<(String, Vec<Span>)> {
        viewer
            .read_lines(start, count, &CancelToken::default())
            .unwrap()
            .into_iter()
            .map(|line| (line.text, line.spans))
            .collect()
    }

    #[test]
    fn highlighting_from_a_checkpoint_equals_highlighting_from_the_start() {
        let text = toml_with_strings();
        let (_file, viewer) = model(text.as_bytes(), Some(UTF_8));
        let language = syntax::language_by_id("toml").unwrap();
        // Lines lexed in one go from the start of the text: the reference.
        let highlighter = language.highlighter();
        let mut state = Highlighter::initial_state();
        let reference: Vec<(String, Vec<Span>)> = text
            .lines()
            .map(|line| {
                let mut spans = Vec::new();
                state = highlighter.lex_line(line, state, &mut spans);
                (line.to_owned(), spans)
            })
            .collect();
        assert!(
            reference[2050]
                .1
                .iter()
                .all(|span| span.kind == syntax::TokenKind::String),
            "the reference sees line 2050 inside the string"
        );
        wait(&viewer);
        // Before the syntax thread has run, the read lexes up to its page itself.
        viewer.set_syntax(Some(language));
        let early = lexed_lines(&viewer, 4090, 10);
        assert_eq!(early, reference[4090..4100]);
        wait_for_syntax(&viewer, 6000);
        assert_eq!(viewer.syntax_checkpoints(), 6000 / 2048 + 1);
        // With saved states: pages that start at a checkpoint, just after one,
        // inside the string and at the very end, in any order.
        for (start, count) in [
            (4096, 20),
            (2050, 30),
            (2047, 3),
            (5990, 50),
            (0, 20),
            (2048, 1),
        ] {
            let end = (start + count).min(6000);
            assert_eq!(
                lexed_lines(&viewer, start as u64, count),
                reference[start..end],
                "page at line {start}"
            );
        }
        // No highlighting: the same lines without spans.
        viewer.set_syntax(None);
        assert!(
            lexed_lines(&viewer, 2050, 5)
                .iter()
                .all(|(_, spans)| spans.is_empty())
        );
        // Another language restarts the saved states.
        viewer.set_syntax(syntax::language_by_id("log"));
        assert_eq!(viewer.syntax_checkpoints(), 1);
        assert_eq!(viewer.syntax().unwrap().id, "log");
    }

    #[test]
    fn highlighting_follows_the_encoding_and_line_endings() {
        // CR LF lines and a UTF-16 file: the spans belong to the decoded text.
        let language = syntax::language_by_id("ini").unwrap();
        let text = "[a]\r\nname = \"żółć\" ; x\r\nlast = 1";
        let (_file, viewer) = model(text.as_bytes(), Some(UTF_8));
        wait(&viewer);
        viewer.set_syntax(Some(language));
        let lines = viewer.read_lines(0, 10, &CancelToken::default()).unwrap();
        assert_eq!(lines[1].text, "name = \"żółć\" ; x");
        let kinds: Vec<_> = lines[1]
            .spans
            .iter()
            .map(|span| (&lines[1].text[span.range()], span.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                ("name", syntax::TokenKind::Key),
                ("=", syntax::TokenKind::Punctuation),
                ("\"żółć\"", syntax::TokenKind::String),
                ("; x", syntax::TokenKind::Comment),
            ]
        );
        let mut utf16: Vec<u8> = vec![0xff, 0xfe];
        for unit in text.replace("\r\n", "\n").encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        let (_file, viewer) = model(&utf16, None);
        assert_eq!(viewer.encoding(), UTF_16LE);
        wait(&viewer);
        viewer.set_syntax(Some(language));
        let wide = viewer.read_lines(0, 10, &CancelToken::default()).unwrap();
        assert_eq!(wide[1].text, "name = \"żółć\" ; x");
        assert_eq!(wide[1].spans, lines[1].spans);
    }

    #[test]
    fn highlighting_state_ignores_long_lines_beyond_the_cut() {
        // A 70 KB line that opens a JSONC comment is cut at 64 KiB when read;
        // its state is the one of the cut text, in the page and in the index.
        let language = syntax::language_by_id("jsonc").unwrap();
        let mut text = String::from("{\n");
        text.push_str(&"1, ".repeat(25_000));
        text.push_str("/* open\n");
        text.push_str(&"x\n".repeat(5000));
        let (_file, viewer) = model(text.as_bytes(), Some(UTF_8));
        wait(&viewer);
        viewer.set_syntax(Some(language));
        wait_for_syntax(&viewer, 5002);
        let early = lexed_lines(&viewer, 4096, 3);
        let late = lexed_lines(&viewer, 4096, 3);
        assert_eq!(early, late);
        // The cut line never reaches the comment opener, so line 4096 is not a comment.
        assert_eq!(early[0].1.len(), 0);
    }

    /// Measures indexing and page reads of a big log with and without
    /// highlighting (`--ignored --filter highlighting_benchmark`; the numbers
    /// are printed, they depend on the build profile).
    #[test]
    #[ignore = "benchmark"]
    fn highlighting_benchmark() {
        use std::fmt::Write as _;
        let mut text = String::new();
        let mut index = 0_u64;
        while text.len() < 50 * 1024 * 1024 {
            let level = ["INFO", "WARNING", "ERROR", "DEBUG"][usize::try_from(index % 4).unwrap()];
            let _ = writeln!(
                text,
                "Mar  5 10:15:{:02} myhost sshd[{}]: {level} login {index} from 192.168.1.{} port {} \"quoted {index}\" key=value",
                index % 60,
                1000 + index % 9000,
                index % 250,
                20_000 + index % 4000,
            );
            index += 1;
        }
        let (_file, viewer) = model(text.as_bytes(), Some(UTF_8));
        let started = Instant::now();
        let progress = wait(&viewer);
        eprintln!(
            "index of {} MiB, {} lines: {:?}",
            text.len() / (1024 * 1024),
            progress.line_count,
            started.elapsed()
        );
        let cancel = CancelToken::default();
        let pages = |label: &str| {
            let started = Instant::now();
            let mut checksum = 0_usize;
            for page in 0..200_u64 {
                let start = (page * 7919) % (progress.line_count - 400);
                checksum += viewer.read_lines(start, 300, &cancel).unwrap().len();
            }
            eprintln!(
                "{label}: 200 pages of 300 lines: {:?} ({checksum} lines)",
                started.elapsed() / 200
            );
        };
        pages("pages, plain, per page");
        let started = Instant::now();
        viewer.set_syntax(syntax::language_by_id("log"));
        wait_for_syntax(&viewer, progress.line_count);
        eprintln!("syntax states of the whole file: {:?}", started.elapsed());
        pages("pages, highlighted (states saved), per page");
        viewer.set_syntax(syntax::language_by_id("log"));
        pages("pages, highlighted (states computed on demand), per page");
    }

    #[test]
    fn sparse_large_file_opens_without_indexing_synchronously() {
        let file = NamedTempFile::new().unwrap();
        file.as_file().set_len(4 * 1024 * 1024 * 1024).unwrap();
        let viewer = ViewerFile::open(file.path(), Some(UTF_8)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while viewer.progress().line_count == 0 {
            assert!(Instant::now() < deadline, "partial line was not published");
            thread::yield_now();
        }
        let line = viewer
            .read_lines(0, 1, &CancelToken::default())
            .unwrap()
            .remove(0);
        assert!(line.partial);
        assert!(line.text.len() <= MAX_LINE_BYTES);
        viewer.cancel();
        assert!(wait(&viewer).cancelled);
    }

    /// Run separately on Linux with:
    /// `cargo test -p lcmd-core viewer::tests::sparse_open_benchmark -- --ignored --exact --nocapture`
    ///
    /// A fresh test process isolates its peak RSS from the rest of the suite.
    /// The timing covers auto-detection and worker startup, not indexing the
    /// entire file; RSS includes startup, opening, and cancellation.
    /// Observed on Linux, debug test profile, 2026-11-30:
    /// `4 GiB sparse open: elapsed=0.222 ms, process peak RSS=8152 KiB (8347648 bytes)`
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "environment-sensitive performance benchmark; run explicitly"]
    fn sparse_open_benchmark() {
        use std::os::linux::fs::MetadataExt;

        const CHILD_ENV: &str = "LCMD_VIEWER_SPARSE_BENCHMARK_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "viewer::tests::sparse_open_benchmark",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(CHILD_ENV, "1")
                .output()
                .unwrap();
            print!("{}", String::from_utf8_lossy(&output.stdout));
            eprint!("{}", String::from_utf8_lossy(&output.stderr));
            assert!(output.status.success(), "benchmark child failed");
            return;
        }

        let file = NamedTempFile::new().unwrap();
        let size = 4_u64 * 1024 * 1024 * 1024;
        file.as_file().set_len(size).unwrap();
        let metadata = file.as_file().metadata().unwrap();
        assert_eq!(metadata.len(), size);
        assert!(
            metadata.st_blocks() * 512 < 1024 * 1024,
            "file is not sparse"
        );

        let before = Instant::now();
        let viewer = ViewerFile::open(file.path(), None).unwrap();
        let elapsed = before.elapsed();
        assert_eq!(viewer.len(), size);
        viewer.cancel();
        assert!(wait(&viewer).cancelled);

        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let peak_kib: u64 = status
            .lines()
            .find_map(|line| line.strip_prefix("VmHWM:"))
            .and_then(|value| value.split_whitespace().next())
            .unwrap()
            .parse()
            .unwrap();
        println!(
            "4 GiB sparse open: elapsed={:.3} ms, process peak RSS={peak_kib} KiB ({} bytes)",
            elapsed.as_secs_f64() * 1000.0,
            peak_kib * 1024
        );
        assert!(elapsed < Duration::from_millis(300), "open exceeded 300 ms");
        assert!(peak_kib * 1024 < 100_000_000, "peak RSS exceeded 100 MB");
    }

    #[test]
    fn a_file_that_grew_is_indexed_on_from_where_it_ended() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let wait = |file: &ViewerFile| {
            while !file.progress().complete {
                std::thread::sleep(Duration::from_millis(2));
            }
            file.progress().line_count
        };
        let text = |file: &ViewerFile, start| -> Vec<String> {
            file.read_lines(start, 3, &CancelToken::default())
                .unwrap()
                .into_iter()
                .map(|line| line.text)
                .collect()
        };
        // Past a checkpoint, ending in the middle of a line.
        let mut content = String::new();
        for n in 0..3000 {
            content.push_str("line ");
            content.push_str(&n.to_string());
            content.push('\n');
        }
        content.push_str("half");
        std::fs::write(&path, &content).unwrap();
        let old = ViewerFile::open(&path, None).unwrap();
        assert_eq!(wait(&old), 3001);
        content.push_str(" done\nnext\n");
        std::fs::write(&path, &content).unwrap();
        let grown = old.grown(&path).unwrap().expect("appended");
        assert_eq!(wait(&grown), 3002);
        assert_eq!(text(&grown, 2999), ["line 2999", "half done", "next"]);
        // Written again, longer: not an appended file.
        std::fs::write(&path, format!("other\n{content}")).unwrap();
        assert!(grown.grown(&path).unwrap().is_none());
        // Shorter.
        std::fs::write(&path, "short").unwrap();
        assert!(grown.grown(&path).unwrap().is_none());
    }
}
