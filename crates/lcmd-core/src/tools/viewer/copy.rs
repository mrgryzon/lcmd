//! The selected text of a viewed file, for the clipboard: read from the file
//! and not from the loaded rows, so it has no line numbers, notes or breaks
//! from wrapping, and long lines are complete.

use std::io;

use super::selection::Selection;
use super::{CHUNK, ViewerFile, ansi, bounded_len, check_cancel, lock_io, read_at};
use crate::CancelToken;

/// The most of a file that is copied as text: the clipboard holds all of it in
/// memory, and so does every program that pastes it.
pub const COPY_LIMIT: u64 = 64 * 1024 * 1024;

/// The most of a file that is copied as a hex dump, which is about five times
/// the size of the bytes.
pub const HEX_COPY_LIMIT: u64 = 16 * 1024 * 1024;

impl ViewerFile {
    /// The selected text as the view shows it (in the file's encoding, without
    /// the byte order mark, without terminal colour codes when they are hidden,
    /// NUL as U+2400), with `\n` as the line break. The units of `selection` are
    /// lines. `None` when the lines of the selection hold more than `limit`
    /// bytes.
    ///
    /// # Errors
    ///
    /// Reading the file failed, or `cancel` was set (kind `Interrupted`).
    pub fn text_between(
        &self,
        selection: Selection,
        limit: u64,
        cancel: &CancelToken,
    ) -> io::Result<Option<String>> {
        check_cancel(cancel)?;
        if selection.is_empty() {
            return Ok(Some(String::new()));
        }
        let (first, last) = selection.range();
        let _held = self.file.hold();
        // Where the text starts: after the byte order mark.
        let start = if first.unit == 0 {
            lock_io(&self.index, "viewer index")?
                .checkpoints
                .first()
                .copied()
                .unwrap_or(0)
        } else {
            match self.read_lines(first.unit, 1, cancel)?.first() {
                Some(line) => line.offset,
                None => return Ok(Some(String::new())),
            }
        };
        let end = self
            .read_lines(last.unit.saturating_add(1), 1, cancel)?
            .first()
            .map_or(self.len, |line| line.offset);
        if end.saturating_sub(start) > limit {
            return Ok(None);
        }
        let mut decoder = self.encoding.new_decoder_without_bom_handling();
        let mut text = String::new();
        let mut position = start;
        loop {
            check_cancel(cancel)?;
            let chunk = read_at(
                &self.file,
                position,
                bounded_len(end.saturating_sub(position), CHUNK),
            )?;
            position += chunk.len() as u64;
            let finished = chunk.is_empty() || position >= end;
            text.reserve(
                decoder
                    .max_utf8_buffer_length(chunk.len())
                    .unwrap_or(chunk.len()),
            );
            // The string has room for all of the chunk.
            let _ = decoder.decode_to_string(&chunk, &mut text, finished);
            if finished {
                break;
            }
        }
        let hide = self.hides_sgr();
        let mut selected = String::with_capacity(text.len());
        for (number, line) in (first.unit..).zip(text.split_inclusive('\n')) {
            check_cancel(cancel)?;
            if number > last.unit {
                break;
            }
            let (line, newline) = match line.strip_suffix('\n') {
                Some(line) => (line.strip_suffix('\r').unwrap_or(line), true),
                None => (line, false),
            };
            let line = if hide {
                ansi::strip_sgr(line, false).0
            } else {
                line.into()
            };
            let line = if line.contains('\0') {
                line.replace('\0', "\u{2400}").into()
            } else {
                line
            };
            selected.push_str(selection.cut(number, &line));
            if newline && number < last.unit {
                selected.push('\n');
            }
        }
        Ok(Some(selected))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use encoding_rs::{UTF_8, UTF_16LE, WINDOWS_1250};

    use super::super::selection::Pos;
    use super::*;

    fn open(
        bytes: &[u8],
        encoding: &'static encoding_rs::Encoding,
    ) -> (ViewerFile, tempfile::NamedTempFile) {
        let mut temp = tempfile::NamedTempFile::new().unwrap();
        temp.write_all(bytes).unwrap();
        let file = ViewerFile::open(temp.path(), Some(encoding)).unwrap();
        while !file.progress().complete {
            std::thread::yield_now();
        }
        (file, temp)
    }

    fn between(file: &ViewerFile, selection: Selection) -> String {
        file.text_between(selection, COPY_LIMIT, &CancelToken::default())
            .unwrap()
            .unwrap()
    }

    fn all(file: &ViewerFile) -> String {
        between(file, Selection::ALL)
    }

    #[test]
    fn line_breaks_become_newlines_and_the_mark_goes() {
        let (file, _temp) = open(b"\xEF\xBB\xBFone\r\ntwo\nthree\r\n", UTF_8);
        assert_eq!(all(&file), "one\ntwo\nthree\n");
        let (file, _temp) = open(b"no end", UTF_8);
        assert_eq!(all(&file), "no end");
        let (file, _temp) = open(b"", UTF_8);
        assert_eq!(all(&file), "");
    }

    #[test]
    fn a_part_is_cut_at_both_ends() {
        let mut text = String::new();
        for n in 0..5000 {
            std::fmt::Write::write_fmt(&mut text, format_args!("line {n}\r\n")).unwrap();
        }
        let (file, _temp) = open(text.as_bytes(), UTF_8);
        let selection = Selection {
            anchor: Pos::new(4097, 4),
            head: Pos::new(4095, 5),
        };
        assert_eq!(between(&file, selection), "4095\nline 4096\nline");
        let line = Selection {
            anchor: Pos::new(3000, 0),
            head: Pos::new(3000, usize::MAX),
        };
        assert_eq!(between(&file, line), "line 3000");
        // Only the lines of the selection count towards the limit.
        let cancel = CancelToken::default();
        assert!(file.text_between(line, 11, &cancel).unwrap().is_some());
        assert!(file.text_between(line, 10, &cancel).unwrap().is_none());
    }

    #[test]
    fn the_encoding_of_the_view_is_used() {
        let (file, _temp) = open(b"za\xBF\xF3\xB3\xE6\r\n", WINDOWS_1250);
        assert_eq!(all(&file), "za\u{17c}\u{f3}\u{142}\u{107}\n");
        let bytes: Vec<u8> = "\u{feff}a\r\n\u{105}\0\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let (file, _temp) = open(&bytes, UTF_16LE);
        assert_eq!(all(&file), "a\n\u{105}\u{2400}\n");
    }

    #[test]
    fn a_long_line_is_complete_and_characters_cross_chunks() {
        let long = format!("x{}", "\u{105}".repeat(100_000));
        let (file, _temp) = open(long.as_bytes(), UTF_8);
        assert_eq!(all(&file), long);
    }

    #[test]
    fn hidden_colour_codes_are_left_out() {
        let (file, _temp) = open(b"\x1b[31mred\x1b[0m\r\nplain\n", UTF_8);
        file.set_hide_sgr(true);
        assert_eq!(all(&file), "red\nplain\n");
    }

    #[test]
    fn a_cancelled_read_gives_nothing() {
        let (file, _temp) = open(b"12345", UTF_8);
        let cancel = CancelToken::default();
        cancel.cancel();
        assert!(file.text_between(Selection::ALL, 5, &cancel).is_err());
    }
}
