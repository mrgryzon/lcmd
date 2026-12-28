//! Lines of an input, each at most [`MAX_LINE`] bytes long.

use std::io::{self, BufRead};

use super::MAX_LINE;

/// One line without its line end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub bytes: Vec<u8>,
    /// The line end as it was: `\r\n`, `\n` or nothing at the end of the input.
    pub ending: &'static [u8],
}

/// Why a line could not be read.
#[derive(Debug)]
pub enum LineError {
    Io(io::Error),
    /// A line is longer than [`MAX_LINE`].
    TooLong,
}

impl From<io::Error> for LineError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Reads lines from a [`BufRead`], refusing lines longer than [`MAX_LINE`]
/// (a file without line ends is never held whole).
pub struct LineReader<'a> {
    input: &'a mut dyn BufRead,
    limit: usize,
    line: Line,
}

impl<'a> LineReader<'a> {
    pub fn new(input: &'a mut dyn BufRead) -> Self {
        Self::with_limit(input, MAX_LINE)
    }

    /// A reader with another line limit (tests).
    pub fn with_limit(input: &'a mut dyn BufRead, limit: usize) -> Self {
        Self {
            input,
            limit,
            line: Line::default(),
        }
    }

    /// The next line, `None` at the end of the input. The line is reused by
    /// the next call.
    ///
    /// # Errors
    /// [`LineError::TooLong`] for a line over the limit, [`LineError::Io`]
    /// when reading fails.
    pub fn next_line(&mut self) -> Result<Option<&Line>, LineError> {
        self.line.bytes.clear();
        self.line.ending = b"";
        let mut any = false;
        loop {
            let buffer = match self.input.fill_buf() {
                Ok(buffer) => buffer,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(LineError::Io(error)),
            };
            if buffer.is_empty() {
                break;
            }
            any = true;
            let (take, done) = match buffer.iter().position(|&byte| byte == b'\n') {
                Some(index) => (index + 1, true),
                None => (buffer.len(), false),
            };
            let content = if done { take - 1 } else { take };
            if self.line.bytes.len() + content > self.limit + 1 {
                return Err(LineError::TooLong);
            }
            self.line.bytes.extend_from_slice(&buffer[..content]);
            self.input.consume(take);
            if done {
                self.line.ending = b"\n";
                break;
            }
        }
        if !any {
            return Ok(None);
        }
        if self.line.bytes.last() == Some(&b'\r') {
            self.line.bytes.pop();
            if !self.line.ending.is_empty() {
                self.line.ending = b"\r\n";
            }
        }
        if self.line.bytes.len() > self.limit {
            return Err(LineError::TooLong);
        }
        Ok(Some(&self.line))
    }
}
