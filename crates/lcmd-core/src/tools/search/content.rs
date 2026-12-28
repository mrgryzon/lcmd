use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use encoding_rs::{CoderResult, Encoding, UTF_8, UTF_16BE, UTF_16LE};
use regex::{Regex, RegexBuilder};

use super::walk::{ArchiveBackend, archive_diagnostic, check_cancel};
use super::{
    ContentQuery, MAX_TEXT_BYTES, MatchSnippet, READ_CHUNK, REGEX_SIZE_LIMIT, SearchDiagnostic,
    SearchDiagnosticKind, SearchEncoding, SearchError, SearchEvent,
};
use crate::{CancelToken, Location};

pub(super) struct ContentMatcher {
    pub(super) mode: ContentMatcherMode,
}

pub(super) enum ContentMatcherMode {
    Literal {
        regex: Regex,
        max_match_bytes: usize,
        whole_word: bool,
        encoding: SearchEncoding,
    },
    Text {
        regex: Regex,
        whole_word: bool,
        encoding: SearchEncoding,
    },
    Hex(Vec<u8>),
}

impl ContentMatcher {
    pub(super) fn new(query: Option<&ContentQuery>) -> Result<Option<Self>, SearchError> {
        let Some(query) = query else {
            return Ok(None);
        };
        let mode = match query {
            ContentQuery::Text {
                needle,
                case_sensitive,
                whole_word,
                encoding,
            } => ContentMatcherMode::Literal {
                regex: RegexBuilder::new(&regex::escape(needle))
                    .case_insensitive(!case_sensitive)
                    .size_limit(REGEX_SIZE_LIMIT)
                    .dfa_size_limit(REGEX_SIZE_LIMIT)
                    .build()
                    .map_err(SearchError::InvalidContentRegex)?,
                max_match_bytes: needle.chars().count().saturating_mul(4),
                whole_word: *whole_word,
                encoding: *encoding,
            },
            ContentQuery::Regex {
                pattern,
                case_sensitive,
                whole_word,
                encoding,
            } => ContentMatcherMode::Text {
                regex: RegexBuilder::new(pattern)
                    .case_insensitive(!case_sensitive)
                    .size_limit(REGEX_SIZE_LIMIT)
                    .dfa_size_limit(REGEX_SIZE_LIMIT)
                    .build()
                    .map_err(SearchError::InvalidContentRegex)?,
                whole_word: *whole_word,
                encoding: *encoding,
            },
            ContentQuery::Hex { pattern } => {
                let bytes = pattern
                    .split_whitespace()
                    .map(|pair| {
                        if pair.len() != 2 || !pair.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                            return Err(SearchError::InvalidHexPattern);
                        }
                        u8::from_str_radix(pair, 16).map_err(|_| SearchError::InvalidHexPattern)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                if bytes.is_empty() {
                    return Err(SearchError::InvalidHexPattern);
                }
                ContentMatcherMode::Hex(bytes)
            }
        };
        Ok(Some(Self { mode }))
    }
}

pub(super) fn location_content_matches(
    location: &Location,
    matcher: &ContentMatcher,
    follow_symlinks: bool,
    cancel: &CancelToken,
    archives: &ArchiveBackend<'_>,
    snippet: &mut Option<MatchSnippet>,
    sink: &mut impl FnMut(SearchEvent),
) -> Result<bool, SearchError> {
    if let Location::Local(path) = location
        && !archives.elevated()
    {
        return content_matches(path, matcher, follow_symlinks, cancel, snippet, sink);
    }
    check_cancel(cancel)?;
    let mut reader = match archives
        .resolve(location)
        .open_read_with_cancel(location, cancel)
    {
        Ok(reader) => reader,
        Err(error) => {
            archive_diagnostic(location, &error, cancel, sink)?;
            return Ok(false);
        }
    };
    check_cancel(cancel)?;
    scan_content_snippet(location, &mut reader, matcher, cancel, snippet, sink)
}

pub(super) fn content_matches(
    path: &Path,
    matcher: &ContentMatcher,
    follow_symlinks: bool,
    cancel: &CancelToken,
    snippet: &mut Option<MatchSnippet>,
    sink: &mut impl FnMut(SearchEvent),
) -> Result<bool, SearchError> {
    check_cancel(cancel)?;
    let mut file = match open_regular_file(path, follow_symlinks) {
        Ok(file) => file,
        Err(error) => {
            emit_io_diagnostic(path, &error, sink);
            return Ok(false);
        }
    };
    scan_content_snippet(
        &Location::local(path),
        &mut file,
        matcher,
        cancel,
        snippet,
        sink,
    )
}

pub(super) fn open_regular_file(path: &Path, follow_symlinks: bool) -> io::Result<fs::File> {
    let metadata = if follow_symlinks {
        fs::metadata(path)?
    } else {
        fs::symlink_metadata(path)?
    };
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::i18n::gettext("content search only opens regular files"),
        ));
    }

    #[cfg(target_os = "linux")]
    let file = {
        use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
        use std::os::fd::AsRawFd;

        // Pin the inode without opening it for I/O. A concurrent replacement
        // with a FIFO/device must not even trigger that object's open handler.
        let flags = OFlags::PATH | OFlags::CLOEXEC;
        let pinned = fs::File::from(openat2(
            CWD,
            path,
            if follow_symlinks {
                flags
            } else {
                flags | OFlags::NOFOLLOW
            },
            Mode::empty(),
            ResolveFlags::empty(),
        )?);
        ensure_regular(&pinned)?;
        // This kernel-owned link reopens the pinned inode, not the mutable
        // pathname. A missing procfs is an explicit I/O diagnostic.
        fs::File::open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))?
    };
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

        fs::OpenOptions::new()
            .read(true)
            .custom_flags(if follow_symlinks {
                0
            } else {
                FILE_FLAG_OPEN_REPARSE_POINT
            })
            .open(path)?
    };
    #[cfg(not(any(target_os = "linux", windows)))]
    let file: fs::File = {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            crate::i18n::gettext(
                "race-safe regular-file content search is unsupported on this platform",
            ),
        ));
    };
    ensure_regular(&file)?;
    Ok(file)
}

pub(super) fn ensure_regular(file: &fs::File) -> io::Result<()> {
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::i18n::gettext("content search target changed to a non-regular file"),
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn scan_content(
    location: &Location,
    reader: &mut (impl Read + Seek),
    matcher: &ContentMatcher,
    cancel: &CancelToken,
    sink: &mut impl FnMut(SearchEvent),
) -> Result<bool, SearchError> {
    scan_content_snippet(location, reader, matcher, cancel, &mut None, sink)
}

/// Whether the content matches; the first match's line goes to `snippet`.
pub(super) fn scan_content_snippet(
    location: &Location,
    reader: &mut (impl Read + Seek),
    matcher: &ContentMatcher,
    cancel: &CancelToken,
    snippet: &mut Option<MatchSnippet>,
    sink: &mut impl FnMut(SearchEvent),
) -> Result<bool, SearchError> {
    if let ContentMatcherMode::Hex(pattern) = &matcher.mode {
        return scan_hex(location, reader, pattern, cancel, snippet, sink);
    }
    if let ContentMatcherMode::Literal {
        regex,
        max_match_bytes,
        whole_word,
        encoding,
    } = &matcher.mode
    {
        return scan_literal(
            location,
            reader,
            regex,
            *max_match_bytes,
            *whole_word,
            *encoding,
            cancel,
            snippet,
            sink,
        );
    }
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; READ_CHUNK];
    loop {
        check_cancel(cancel)?;
        // One extra byte distinguishes an exact-limit input from a truncated
        // input, including files that grow after metadata was obtained.
        let remaining = (MAX_TEXT_BYTES + 1 - bytes.len()).min(buffer.len());
        let read = match reader.read(&mut buffer[..remaining]) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                emit_location_io_diagnostic(location, &error, sink);
                return Ok(false);
            }
        };
        check_cancel(cancel)?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..read]);
        if bytes.len() > MAX_TEXT_BYTES {
            sink(SearchEvent::Diagnostic(SearchDiagnostic {
                location: location.clone(),
                kind: SearchDiagnosticKind::ContentLimit,
                message: format!(
                    "regex content search is limited to {MAX_TEXT_BYTES} input bytes; \
                     file was not searched (literal and hex searches stream without this limit)"
                ),
            }));
            return Ok(false);
        }
    }
    let ContentMatcherMode::Text {
        regex,
        whole_word,
        encoding,
    } = &matcher.mode
    else {
        unreachable!("literal and hex searches return above");
    };
    check_cancel(cancel)?;
    let text = decode(&bytes, *encoding);
    check_cancel(cancel)?;
    // Bound the decoded haystack as well: legacy encodings can expand to UTF-8.
    if text.len() > MAX_TEXT_BYTES {
        sink(SearchEvent::Diagnostic(SearchDiagnostic {
            location: location.clone(),
            kind: SearchDiagnosticKind::ContentLimit,
            message: format!("decoded text exceeds the {MAX_TEXT_BYTES}-byte search limit"),
        }));
        return Ok(false);
    }
    for matched in regex.find_iter(&text) {
        check_cancel(cancel)?;
        if !whole_word || is_word_boundary(&text, matched.start(), matched.end() - matched.start())
        {
            *snippet = Some(snippet_around(&text, matched.start(), matched.end()));
            return Ok(true);
        }
    }
    check_cancel(cancel)?;
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scan_literal(
    location: &Location,
    reader: &mut (impl Read + Seek),
    regex: &Regex,
    max_match_bytes: usize,
    whole_word: bool,
    encoding: SearchEncoding,
    cancel: &CancelToken,
    snippet: &mut Option<MatchSnippet>,
    sink: &mut impl FnMut(SearchEvent),
) -> Result<bool, SearchError> {
    let (encoding, preserve_bom) = if encoding == SearchEncoding::Auto {
        let Some(detected) = detect_stream_encoding(location, reader, cancel, sink)? else {
            return Ok(false);
        };
        detected
    } else {
        (
            match encoding {
                SearchEncoding::Utf8 => UTF_8,
                SearchEncoding::Utf16Le => UTF_16LE,
                SearchEncoding::Utf16Be => UTF_16BE,
                SearchEncoding::Auto => unreachable!(),
            },
            false,
        )
    };
    let mut decoder = if preserve_bom {
        encoding.new_decoder_without_bom_handling()
    } else {
        encoding.new_decoder()
    };
    let mut bytes = [0; READ_CHUNK];
    let mut output = vec![0; READ_CHUNK * 3 + 16];
    let mut text = String::new();
    let mut cursor = 0;
    loop {
        check_cancel(cancel)?;
        let read = match reader.read(&mut bytes) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                emit_location_io_diagnostic(location, &error, sink);
                return Ok(false);
            }
        };
        check_cancel(cancel)?;
        let eof = read == 0;
        let mut input = &bytes[..read];
        loop {
            let (result, consumed, written, _) = decoder.decode_to_utf8(input, &mut output, eof);
            text.push_str(std::str::from_utf8(&output[..written]).expect("decoder emits UTF-8"));
            input = &input[consumed..];
            check_cancel(cancel)?;

            loop {
                check_cancel(cancel)?;
                let Some(found) = regex.find_at(&text, cursor) else {
                    let mut safe = text.len().saturating_sub(max_match_bytes);
                    while !text.is_char_boundary(safe) {
                        safe -= 1;
                    }
                    cursor = cursor.max(safe);
                    break;
                };
                // A whole-word candidate at the end needs its next character.
                if whole_word
                    && found.end() == text.len()
                    && !(eof && result == CoderResult::InputEmpty)
                {
                    cursor = found.start();
                    break;
                }
                if !whole_word || is_literal_word_boundary(&text, found.start(), found.end()) {
                    *snippet = Some(snippet_around(&text, found.start(), found.end()));
                    return Ok(true);
                }
                if found.start() == text.len() {
                    break;
                }
                // A rejected whole-word match may overlap a valid one.
                cursor = found.start() + text[found.start()..].chars().next().unwrap().len_utf8();
            }

            if eof && result == CoderResult::InputEmpty {
                return Ok(false);
            }
            // Keep every possible partial match and its preceding character.
            let mut cutoff = text.len().saturating_sub(max_match_bytes).min(cursor);
            while !text.is_char_boundary(cutoff) {
                cutoff -= 1;
            }
            if let Some((previous, _)) = text[..cutoff].char_indices().next_back() {
                text.drain(..previous);
                cursor -= previous;
            }
            if result == CoderResult::InputEmpty {
                break;
            }
        }
    }
}

pub(super) fn detect_stream_encoding(
    location: &Location,
    reader: &mut (impl Read + Seek),
    cancel: &CancelToken,
    sink: &mut impl FnMut(SearchEvent),
) -> Result<Option<(&'static Encoding, bool)>, SearchError> {
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
    let mut validator = UTF_8.new_decoder_without_bom_handling();
    let mut bytes = [0; READ_CHUNK];
    let mut decoded = vec![0; READ_CHUNK * 3 + 16];
    let mut prefix = [0; 2];
    let mut prefix_len = 0;
    let mut valid_utf8 = true;
    loop {
        check_cancel(cancel)?;
        let read = match reader.read(&mut bytes) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                emit_location_io_diagnostic(location, &error, sink);
                return Ok(None);
            }
        };
        check_cancel(cancel)?;
        let copy = (2 - prefix_len).min(read);
        prefix[prefix_len..prefix_len + copy].copy_from_slice(&bytes[..copy]);
        prefix_len += copy;
        let eof = read == 0;
        detector.feed(&bytes[..read], eof);
        let (result, consumed, _, errors) =
            validator.decode_to_utf8(&bytes[..read], &mut decoded, eof);
        debug_assert_eq!(result, CoderResult::InputEmpty);
        debug_assert_eq!(consumed, read);
        valid_utf8 &= !errors;
        if eof {
            break;
        }
    }
    check_cancel(cancel)?;
    if let Err(error) = reader.seek(SeekFrom::Start(0)) {
        emit_location_io_diagnostic(location, &error, sink);
        return Ok(None);
    }
    let detected = if prefix_len == 2 && prefix == [0xFF, 0xFE] {
        (UTF_16LE, false)
    } else if prefix_len == 2 && prefix == [0xFE, 0xFF] {
        (UTF_16BE, false)
    } else if valid_utf8 {
        (UTF_8, true)
    } else {
        (detector.guess(None, chardetng::Utf8Detection::Allow), false)
    };
    Ok(Some(detected))
}

pub(super) fn scan_hex(
    location: &Location,
    reader: &mut impl Read,
    pattern: &[u8],
    cancel: &CancelToken,
    snippet: &mut Option<MatchSnippet>,
    sink: &mut impl FnMut(SearchEvent),
) -> Result<bool, SearchError> {
    // KMP retains only pattern-sized state, including matches across reads.
    let mut prefix = vec![0; pattern.len()];
    let mut matched = 0;
    for index in 1..pattern.len() {
        if index % READ_CHUNK == 0 {
            check_cancel(cancel)?;
        }
        while matched > 0 && pattern[index] != pattern[matched] {
            matched = prefix[matched - 1];
        }
        if pattern[index] == pattern[matched] {
            matched += 1;
        }
        prefix[index] = matched;
    }
    matched = 0;
    let mut offset = 0_u64;
    let mut buffer = [0_u8; READ_CHUNK];
    loop {
        check_cancel(cancel)?;
        let read = match reader.read(&mut buffer) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                emit_location_io_diagnostic(location, &error, sink);
                return Ok(false);
            }
        };
        check_cancel(cancel)?;
        if read == 0 {
            return Ok(false);
        }
        for (index, &byte) in buffer[..read].iter().enumerate() {
            while matched > 0 && byte != pattern[matched] {
                matched = prefix[matched - 1];
            }
            if byte == pattern[matched] {
                matched += 1;
            }
            if matched == pattern.len() {
                check_cancel(cancel)?;
                let start = offset + index as u64 + 1 - pattern.len() as u64;
                *snippet = Some(MatchSnippet {
                    text: format!("0x{start:X}"),
                    range: None,
                });
                return Ok(true);
            }
        }
        offset += read as u64;
    }
}

pub(super) fn decode(bytes: &[u8], encoding: SearchEncoding) -> String {
    let (encoding, bytes) = match encoding {
        SearchEncoding::Utf8 => (UTF_8, bytes),
        SearchEncoding::Utf16Le => (UTF_16LE, bytes),
        SearchEncoding::Utf16Be => (UTF_16BE, bytes),
        SearchEncoding::Auto if bytes.starts_with(&[0xFF, 0xFE]) => (UTF_16LE, &bytes[2..]),
        SearchEncoding::Auto if bytes.starts_with(&[0xFE, 0xFF]) => (UTF_16BE, &bytes[2..]),
        SearchEncoding::Auto => {
            if let Ok(text) = std::str::from_utf8(bytes) {
                return text.to_owned();
            }
            let mut detector =
                chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
            detector.feed(bytes, true);
            (detector.guess(None, chardetng::Utf8Detection::Allow), bytes)
        }
    };
    let (decoded, _, _) = encoding.decode(bytes);
    decoded.into_owned()
}

pub(super) fn is_word_boundary(text: &str, start: usize, length: usize) -> bool {
    let before = text[..start].chars().next_back();
    let after = text[start + length..].chars().next();
    !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char)
}

pub(super) fn is_literal_word_boundary(text: &str, start: usize, end: usize) -> bool {
    static WORD: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let word = WORD.get_or_init(|| Regex::new(r"^\w$").expect("valid Unicode word regex"));
    let is_word = |character: char| word.is_match(character.encode_utf8(&mut [0; 4]));
    !text[..start].chars().next_back().is_some_and(is_word)
        && !text[end..].chars().next().is_some_and(is_word)
}

pub(super) fn is_word_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

pub(super) fn emit_io_diagnostic(
    path: &Path,
    error: &io::Error,
    sink: &mut impl FnMut(SearchEvent),
) {
    emit_location_io_diagnostic(&Location::local(path), error, sink);
}

pub(super) fn emit_location_io_diagnostic(
    location: &Location,
    error: &io::Error,
    sink: &mut impl FnMut(SearchEvent),
) {
    sink(SearchEvent::Diagnostic(SearchDiagnostic {
        location: location.clone(),
        kind: SearchDiagnosticKind::Io,
        message: super::walk::reason(error),
    }));
}

/// The characters kept before and after a match in a [`MatchSnippet`].
const SNIPPET_BEFORE: usize = 60;
const SNIPPET_AFTER: usize = 140;

/// The line of `text` holding the match at `start..end`, with leading white
/// space removed and a long line cut around the match (`…` marks a cut).
pub(super) fn snippet_around(text: &str, start: usize, end: usize) -> MatchSnippet {
    let line_start = text[..start]
        .rfind(['\n', '\r'])
        .map_or(0, |index| index + 1);
    let line_end = text[end..]
        .find(['\n', '\r'])
        .map_or(text.len(), |index| end + index);
    // A match spanning lines shows its first line only.
    let end = end.min(line_end);
    let mut from = line_start;
    let mut prefix = "";
    let leading = text[from..start].len() - text[from..start].trim_start().len();
    from += leading;
    if let Some((index, _)) = text[from..start]
        .char_indices()
        .rev()
        .nth(SNIPPET_BEFORE.saturating_sub(1))
        .filter(|_| text[from..start].chars().count() > SNIPPET_BEFORE)
    {
        from += index;
        prefix = "…";
    }
    let mut to = line_end;
    let mut suffix = "";
    if let Some((index, _)) = text[end..line_end].char_indices().nth(SNIPPET_AFTER) {
        to = end + index;
        suffix = "…";
    }
    let body_end = from + text[from..to].trim_end().len();
    let start = start.min(body_end);
    let end = end.clamp(start, body_end);
    let mut shown = String::with_capacity(body_end - from + 6);
    shown.push_str(prefix);
    push_printable(&mut shown, &text[from..start]);
    let begin = shown.len();
    push_printable(&mut shown, &text[start..end]);
    let finish = shown.len();
    push_printable(&mut shown, &text[end..body_end]);
    shown.push_str(suffix);
    MatchSnippet {
        text: shown,
        range: Some(begin..finish),
    }
}

/// Appends `part` with every control character but the tab replaced by `\u{FFFD}`:
/// a matching line of a binary file holds NUL bytes, which no text field of a
/// UI can take.
fn push_printable(shown: &mut String, part: &str) {
    shown.extend(part.chars().map(|c| {
        if c.is_control() && c != '\t' {
            char::REPLACEMENT_CHARACTER
        } else {
            c
        }
    }));
}

#[cfg(test)]
mod snippet_tests {
    use super::snippet_around;

    #[test]
    fn the_line_with_the_match_is_shown() {
        let text = "first\n   second line has needle in it\nthird";
        let start = text.find("needle").unwrap();
        let snippet = snippet_around(text, start, start + 6);
        assert_eq!(snippet.text, "second line has needle in it");
        let range = snippet.range.unwrap();
        assert_eq!(&snippet.text[range], "needle");
    }

    #[test]
    fn a_long_line_is_cut_around_the_match() {
        let text = format!("{}needle{}", "é".repeat(500), "ü".repeat(500));
        let start = text.find("needle").unwrap();
        let snippet = snippet_around(&text, start, start + 6);
        assert!(snippet.text.starts_with('…') && snippet.text.ends_with('…'));
        assert!(snippet.text.chars().count() < 220, "{}", snippet.text.len());
        let range = snippet.range.unwrap();
        assert_eq!(&snippet.text[range], "needle");
    }

    #[test]
    fn control_characters_of_a_binary_line_are_replaced() {
        let text = "\0\u{1}\tneedle\0\0 tail\0";
        let start = text.find("needle").unwrap();
        let snippet = snippet_around(text, start, start + 6);
        assert_eq!(
            snippet.text,
            "\u{FFFD}\u{FFFD}\tneedle\u{FFFD}\u{FFFD} tail\u{FFFD}"
        );
        assert_eq!(&snippet.text[snippet.range.unwrap()], "needle");
        // A match of the NUL itself keeps a range that fits the shown text.
        let start = text.find("needle").unwrap() + 6;
        let snippet = snippet_around(text, start, start + 1);
        assert_eq!(&snippet.text[snippet.range.unwrap()], "\u{FFFD}");
    }

    #[test]
    fn a_match_at_the_edges_has_no_cut_marks() {
        let snippet = snippet_around("needle", 0, 6);
        assert_eq!(snippet.text, "needle");
        assert_eq!(snippet.range, Some(0..6));
        let snippet = snippet_around("a\r\nneedle\r\nb", 3, 9);
        assert_eq!(snippet.text, "needle");
    }
}
