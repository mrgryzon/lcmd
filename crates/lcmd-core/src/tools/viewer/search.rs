//! Searching a [`ViewerFile`]: forwards or backwards from a place, going on
//! from the other end of the file when there is nothing further on.

use std::io;
use std::ops::Range;

use memchr::memmem;

use super::ansi::{MAX_SGR, Sgr, sgr};
use super::{CHUNK, MAX_READ, ViewerFile, bounded_len, check_cancel, is_utf16, read_at};
use crate::CancelToken;

/// How much of the file a backward search reads at a time, from the end.
const BACKWARD_WINDOW: u64 = 1024 * 1024;

/// What to look for.
#[derive(Clone, Copy, Debug)]
pub enum Needle<'a> {
    /// Text, case-sensitive, in the file's encoding.
    Text(&'a str),
    /// The exact bytes.
    Bytes(&'a [u8]),
}

/// A found place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    /// The byte offset of the match in the file.
    pub offset: u64,
    /// The end (or start) of the file was passed to find it.
    pub wrapped: bool,
}

impl ViewerFile {
    /// Finds the next match that starts at or after `from`, or, `backwards`,
    /// the last one that starts before `from`; when there is none, the search
    /// goes on from the other end of the file, up to `from`, so that no part
    /// is searched twice. `None`: the file has no match at all.
    ///
    /// # Errors
    ///
    /// The needle is empty, too long or not representable in the encoding,
    /// reading failed, or `cancel` was set (kind `Interrupted`).
    pub fn search(
        &self,
        needle: Needle<'_>,
        from: u64,
        backwards: bool,
        cancel: &CancelToken,
    ) -> io::Result<Option<Match>> {
        check_cancel(cancel)?;
        let (bytes, text) = match needle {
            Needle::Text(text) => (self.encode(text)?, true),
            Needle::Bytes(bytes) => (bytes.to_vec(), false),
        };
        check_needle(&bytes)?;
        let pattern = Pattern {
            bytes: &bytes,
            aligned: text && is_utf16(self.encoding),
            visible: text && self.hides_sgr(),
        };
        let from = from.min(self.len);
        let (first, second) = if backwards {
            (0..from, from..self.len)
        } else {
            (from..self.len, 0..from)
        };
        for (range, wrapped) in [(first, false), (second, true)] {
            let found = if backwards {
                self.last_in(&pattern, range, cancel)?
            } else {
                self.first_in(&pattern, range, cancel)?
            };
            if let Some(offset) = found {
                return Ok(Some(Match { offset, wrapped }));
            }
        }
        Ok(None)
    }

    /// The first match that starts in `range`.
    fn first_in(
        &self,
        pattern: &Pattern<'_>,
        range: Range<u64>,
        cancel: &CancelToken,
    ) -> io::Result<Option<u64>> {
        let mut found = None;
        self.scan(pattern, range, cancel, &mut |offset| {
            found = Some(offset);
            false
        })?;
        Ok(found)
    }

    /// The last match that starts in `range`, read in pieces from its end.
    fn last_in(
        &self,
        pattern: &Pattern<'_>,
        range: Range<u64>,
        cancel: &CancelToken,
    ) -> io::Result<Option<u64>> {
        let mut end = range.end;
        while end > range.start {
            let start = end.saturating_sub(BACKWARD_WINDOW).max(range.start);
            let mut found = None;
            self.scan(pattern, start..end, cancel, &mut |offset| {
                found = Some(offset);
                true
            })?;
            if found.is_some() {
                return Ok(found);
            }
            end = start;
        }
        Ok(None)
    }

    /// Gives `found` the offset of each match that starts in `range`, in
    /// order, until it answers `false`. For [`Pattern::visible`] the colour
    /// codes are taken out of what is looked through; a match then starts at
    /// the offset of its first byte in the file.
    pub(super) fn scan(
        &self,
        pattern: &Pattern<'_>,
        range: Range<u64>,
        cancel: &CancelToken,
        found: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        if range.start >= range.end {
            return Ok(());
        }
        let _held = self.file.hold();
        let finder = memmem::Finder::new(pattern.bytes);
        // A code around the start is seen whole.
        let before = if pattern.visible { MAX_SGR as u64 } else { 0 };
        let mut offset = range.start.saturating_sub(before).min(self.len);
        let mut shown = Shown::default();
        while offset < self.len {
            check_cancel(cancel)?;
            let bytes = read_at(&self.file, offset, bounded_len(self.len - offset, CHUNK))?;
            if bytes.is_empty() {
                break;
            }
            offset += bytes.len() as u64;
            shown.add(bytes, offset, pattern.visible, offset >= self.len);
            let mut cursor = 0;
            while let Some(at) = finder.find(&shown.bytes[cursor..]) {
                let position = cursor + at;
                let place = shown.offset_of(position);
                if place >= range.end {
                    return Ok(());
                }
                if place >= range.start
                    && (!pattern.aligned || place.is_multiple_of(2))
                    && !found(place)
                {
                    return Ok(());
                }
                cursor = position + 1;
            }
            shown.keep(pattern.bytes.len() - 1);
            // What is still to come starts behind the range.
            let next = if shown.bytes.is_empty() {
                offset - shown.held.len() as u64
            } else {
                shown.offset_of(0)
            };
            if next >= range.end {
                break;
            }
        }
        Ok(())
    }
}

/// The bytes being looked through, and where in the file they are.
#[derive(Default)]
struct Shown {
    bytes: Vec<u8>,
    /// Runs of `bytes` that follow each other in the file: where each starts
    /// in `bytes` and in the file.
    runs: Vec<(usize, u64)>,
    /// The start of what may be a colour code, at the end of the last piece.
    held: Vec<u8>,
}

impl Shown {
    /// Adds a piece of the file, which ends at the offset `end` (`last`: the
    /// end of the file); with `strip`, without its colour codes.
    fn add(&mut self, piece: Vec<u8>, end: u64, strip: bool, last: bool) {
        let mut raw = std::mem::take(&mut self.held);
        let start = end - (raw.len() + piece.len()) as u64;
        if raw.is_empty() {
            raw = piece;
        } else {
            raw.extend_from_slice(&piece);
        }
        let (mut copied, mut at) = (0, 0);
        let mut stop = raw.len();
        while strip && let Some(found) = memchr::memchr(0x1b, &raw[at..]) {
            let escape = at + found;
            match sgr(&raw[escape..]) {
                Sgr::Code(length) => {
                    self.push(&raw[copied..escape], start + copied as u64);
                    copied = escape + length;
                    at = copied;
                }
                Sgr::Partial if !last => {
                    stop = escape;
                    break;
                }
                _ => at = escape + 1,
            }
        }
        self.push(&raw[copied..stop], start + copied as u64);
        self.held = raw.split_off(stop);
    }

    fn push(&mut self, run: &[u8], offset: u64) {
        if !run.is_empty() {
            self.runs.push((self.bytes.len(), offset));
            self.bytes.extend_from_slice(run);
        }
    }

    /// The offset in the file of the byte `index`.
    fn offset_of(&self, index: usize) -> u64 {
        let run = self.runs.partition_point(|&(start, _)| start <= index);
        let (start, offset) = self.runs[run.saturating_sub(1)];
        offset + (index - start) as u64
    }

    /// Keeps the last `count` bytes, where a match may start that the next
    /// piece completes.
    fn keep(&mut self, count: usize) {
        let drop = self.bytes.len().saturating_sub(count);
        if drop == 0 {
            return;
        }
        if drop == self.bytes.len() {
            self.bytes.clear();
            self.runs.clear();
            return;
        }
        let offset = self.offset_of(drop);
        let first = self.runs.partition_point(|&(start, _)| start <= drop);
        self.runs.drain(..first);
        for run in &mut self.runs {
            run.0 -= drop;
        }
        self.runs.insert(0, (0, offset));
        self.bytes.drain(..drop);
    }
}

/// The bytes looked for.
pub(super) struct Pattern<'a> {
    pub(super) bytes: &'a [u8],
    /// Only at even offsets (UTF-16 text).
    pub(super) aligned: bool,
    /// Look through what is shown: the bytes without the colour codes.
    pub(super) visible: bool,
}

pub(super) fn check_needle(bytes: &[u8]) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_READ {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::i18n::gettext("search pattern must contain 1..=1048576 bytes"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn open(content: &[u8]) -> (tempfile::NamedTempFile, ViewerFile) {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), content).unwrap();
        let viewer = ViewerFile::open(file.path(), None).unwrap();
        (file, viewer)
    }

    fn find(file: &ViewerFile, needle: &str, from: u64, backwards: bool) -> Option<(u64, bool)> {
        file.search(
            Needle::Text(needle),
            from,
            backwards,
            &CancelToken::default(),
        )
        .unwrap()
        .map(|found| (found.offset, found.wrapped))
    }

    #[test]
    fn search_goes_round_the_file_in_both_directions() {
        let (_temp, file) = open(b"one needle, two needle.\n");
        assert_eq!(find(&file, "needle", 0, false), Some((4, false)));
        assert_eq!(find(&file, "needle", 5, false), Some((16, false)));
        assert_eq!(find(&file, "needle", 17, false), Some((4, true)));
        assert_eq!(find(&file, "needle", 17, true), Some((16, false)));
        assert_eq!(find(&file, "needle", 16, true), Some((4, false)));
        assert_eq!(find(&file, "needle", 4, true), Some((16, true)));
        // A match that starts before `from` and ends after it.
        assert_eq!(find(&file, "needle", 6, true), Some((4, false)));
        assert_eq!(find(&file, "nothing", 9, false), None);
        assert_eq!(find(&file, "nothing", 9, true), None);
    }

    #[test]
    fn a_backward_search_crosses_the_pieces_it_reads() {
        let mut content = vec![b'.'; 3 * 1024 * 1024];
        // Across the start of the last piece, and at the very start.
        let across = content.len() - 1024 * 1024 - 3;
        content[across..across + 6].copy_from_slice(b"needle");
        content[..6].copy_from_slice(b"needle");
        let (_temp, file) = open(&content);
        let end = content.len() as u64;
        assert_eq!(
            find(&file, "needle", end, true),
            Some((across as u64, false))
        );
        assert_eq!(find(&file, "needle", across as u64, true), Some((0, false)));
        assert_eq!(find(&file, "needle", 0, true), Some((across as u64, true)));
    }

    #[test]
    fn a_cancelled_search_stops() {
        let (_temp, file) = open(b"text\n");
        let cancel = CancelToken::default();
        cancel.cancel();
        for backwards in [false, true] {
            let error = file
                .search(Needle::Text("x"), 2, backwards, &cancel)
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        }
    }

    #[test]
    fn a_text_search_looks_through_what_is_shown() {
        let content = b"a [\x1b[0;32m  OK  \x1b[0m] one\n[\x1b[0;32m  OK  \x1b[0m] two\n";
        let (_temp, file) = open(content);
        assert!(file.set_hide_sgr(true));
        let second = content.len() as u64 - 24;
        assert_eq!(find(&file, "[  OK  ]", 0, false), Some((2, false)));
        assert_eq!(find(&file, "[  OK  ]", 3, false), Some((second, false)));
        assert_eq!(find(&file, "[  OK  ]", second, true), Some((2, false)));
        assert_eq!(find(&file, "[  OK  ]", 2, true), Some((second, true)));
        // The offset of a match is that of its first shown byte.
        assert_eq!(find(&file, "OK", 0, false), Some((12, false)));
        assert_eq!(find(&file, "0;32m", 0, false), None);
        // The bytes are searched as they are.
        let bytes = file
            .search(Needle::Bytes(b"0;32m"), 0, false, &CancelToken::default())
            .unwrap();
        assert_eq!(bytes.map(|found| found.offset), Some(5));
    }

    #[test]
    fn a_code_across_two_pieces_hides_in_both_directions() {
        // Codes across the pieces a search reads, and across the windows of a
        // backward one.
        for boundary in [CHUNK, 1024 * 1024] {
            for before in 0..8 {
                let mut content = vec![b'.'; 2 * 1024 * 1024];
                let at = boundary - before;
                content[at - 3..at + 10].copy_from_slice(b"nee\x1b[0;31mdle");
                let (_temp, file) = open(&content);
                file.set_hide_sgr(true);
                let expected = Some((at as u64 - 3, false));
                assert_eq!(find(&file, "needle", 0, false), expected, "{at}");
                let end = content.len() as u64;
                assert_eq!(find(&file, "needle", end, true), expected, "{at}");
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// Hidden codes: the same as a search of the stripped text.
        #[test]
        fn hidden_codes_agree_with_the_stripped_text(
            content in "(a|b|\n|\x1b\\[3[0-7]m|\x1b\\[m){0,30}",
            needle in "[ab]{1,3}",
        ) {
            let (_temp, file) = open(content.as_bytes());
            file.set_hide_sgr(true);
            let shown = super::super::ansi::strip_sgr(&content, false).0.into_owned();
            let expected = shown.as_bytes().windows(needle.len())
                .filter(|window| *window == needle.as_bytes()).count();
            let mut found = 0;
            let mut from = 0;
            while let Some((at, false)) = find(&file, &needle, from, false) {
                found += 1;
                from = at + 1;
            }
            prop_assert_eq!(found, expected);
        }

        /// The same as a plain search of the bytes.
        #[test]
        fn search_agrees_with_a_plain_one(
            content in "[ab\n]{0,60}",
            needle in "[ab]{1,3}",
            from in 0_u64..70,
            backwards in any::<bool>(),
        ) {
            let (_temp, file) = open(content.as_bytes());
            let all: Vec<u64> = content
                .as_bytes()
                .windows(needle.len())
                .enumerate()
                .filter(|(_, window)| *window == needle.as_bytes())
                .map(|(at, _)| at as u64)
                .collect();
            let from_here = from.min(content.len() as u64);
            let expected = if backwards {
                all.iter()
                    .rfind(|&&at| at < from_here)
                    .map(|&at| (at, false))
                    .or_else(|| all.last().map(|&at| (at, true)))
            } else {
                all.iter()
                    .find(|&&at| at >= from_here)
                    .map(|&at| (at, false))
                    .or_else(|| all.first().map(|&at| (at, true)))
            };
            prop_assert_eq!(find(&file, &needle, from, backwards), expected);
        }
    }
}
