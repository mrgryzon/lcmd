//! Base64 (RFC 4648): a tolerant streaming decoder and a line encoder.

use std::io::Read;

use super::{Damage, Fatal, FileStart, Format, LineOut, Tracker};

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The value of a Base64 character (the URL-safe `-` and `_` too).
fn value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// Whether `byte` may appear in Base64 text (a character or padding).
pub(super) fn is_base64_byte(byte: u8) -> bool {
    byte == b'=' || value(byte).is_some()
}

/// Decodes Base64 text given in pieces of any size. White space is ignored,
/// other characters outside the alphabet are skipped and counted; padding is
/// optional, and text after padding starts a new run (concatenated Base64).
#[derive(Clone, Debug, Default)]
pub struct Base64Decoder {
    quad: [u8; 4],
    filled: usize,
    bad: u64,
}

impl Base64Decoder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn flush_quad(&mut self, out: &mut Vec<u8>) {
        let [a, b, c, d] = self.quad;
        match self.filled {
            // One character holds 6 bits: not even one byte.
            1 => self.bad += 1,
            2 => out.push((a << 2) | (b >> 4)),
            3 => out.extend_from_slice(&[(a << 2) | (b >> 4), (b << 4) | (c >> 2)]),
            4 => out.extend_from_slice(&[(a << 2) | (b >> 4), (b << 4) | (c >> 2), (c << 6) | d]),
            _ => {}
        }
        self.filled = 0;
    }

    /// Decodes `text`, appending the bytes to `out`.
    pub fn feed(&mut self, text: &[u8], out: &mut Vec<u8>) {
        for &byte in text {
            if let Some(value) = value(byte) {
                self.quad[self.filled] = value;
                self.filled += 1;
                if self.filled == 4 {
                    self.flush_quad(out);
                }
            } else if byte == b'=' {
                // Padding ends the current group.
                if self.filled > 0 {
                    self.flush_quad(out);
                }
            } else if !byte.is_ascii_whitespace() {
                self.bad += 1;
            }
        }
    }

    /// Ends the text: decodes a group left without padding and returns the
    /// damage found.
    pub fn finish(&mut self, out: &mut Vec<u8>) -> Vec<Damage> {
        self.flush_quad(out);
        let bad = std::mem::take(&mut self.bad);
        if bad > 0 {
            vec![Damage::BadCharacters(bad)]
        } else {
            Vec::new()
        }
    }
}

/// Decodes plain Base64 (no header): the whole input is one file. Read in
/// chunks, so unwrapped Base64 of any length works.
pub(super) fn decode_plain(input: &mut dyn Read, tracker: &mut Tracker<'_>) -> Result<(), Fatal> {
    tracker.start(&FileStart {
        name: None,
        format: Format::Base64,
    })?;
    let mut decoder = Base64Decoder::new();
    let mut chunk = vec![0_u8; 64 * 1024];
    let mut out = Vec::with_capacity(48 * 1024);
    loop {
        let count = match input.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(Fatal::Input(error.into())),
        };
        out.clear();
        decoder.feed(&chunk[..count], &mut out);
        tracker.data(&out)?;
    }
    out.clear();
    let damage = decoder.finish(&mut out);
    tracker.data(&out)?;
    tracker.finish(&damage)
}

/// Encodes data as Base64 lines of a fixed length (or one line).
#[derive(Clone, Debug)]
pub struct Base64Encoder {
    /// Characters per line (a multiple of 4), `None`: no line breaks.
    line_length: Option<usize>,
    ending: &'static [u8],
    /// Bytes not yet encoded (fewer than 3).
    carry: Vec<u8>,
    line: Vec<u8>,
}

impl Base64Encoder {
    /// `line_length` characters per line (rounded down to a multiple of 4,
    /// at least 4); `None` writes one line.
    #[must_use]
    pub fn new(line_length: Option<usize>, ending: &'static [u8]) -> Self {
        Self {
            line_length: line_length.map(|length| (length / 4).max(1) * 4),
            ending,
            carry: Vec::with_capacity(3),
            line: Vec::new(),
        }
    }

    fn push_group(&mut self, group: &[u8], out: &mut dyn LineOut) -> std::io::Result<()> {
        let b0 = group[0];
        let b1 = group.get(1).copied().unwrap_or(0);
        let b2 = group.get(2).copied().unwrap_or(0);
        let chars = [
            ALPHABET[usize::from(b0 >> 2)],
            ALPHABET[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))],
            if group.len() > 1 {
                ALPHABET[usize::from(((b1 & 0x0F) << 2) | (b2 >> 6))]
            } else {
                b'='
            },
            if group.len() > 2 {
                ALPHABET[usize::from(b2 & 0x3F)]
            } else {
                b'='
            },
        ];
        self.line.extend_from_slice(&chars);
        match self.line_length {
            Some(length) if self.line.len() >= length => self.emit(out)?,
            // One line, written in pieces.
            None if self.line.len() >= 4096 => {
                out.text(&self.line)?;
                self.line.clear();
            }
            _ => {}
        }
        Ok(())
    }

    fn emit(&mut self, out: &mut dyn LineOut) -> std::io::Result<()> {
        self.line.extend_from_slice(self.ending);
        out.line(&self.line)?;
        self.line.clear();
        Ok(())
    }

    /// Encodes `data`, passing complete lines to `out`.
    ///
    /// # Errors
    /// What `out` returns.
    pub fn data(&mut self, mut data: &[u8], out: &mut dyn LineOut) -> std::io::Result<()> {
        if !self.carry.is_empty() {
            let need = 3 - self.carry.len();
            let take = need.min(data.len());
            self.carry.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.carry.len() < 3 {
                return Ok(());
            }
            let group = std::mem::take(&mut self.carry);
            self.push_group(&group, out)?;
            self.carry = group;
            self.carry.clear();
        }
        let (groups, rest) = data.as_chunks::<3>();
        for group in groups {
            self.push_group(group, out)?;
        }
        self.carry.extend_from_slice(rest);
        Ok(())
    }

    /// Writes what is left (with padding) and the last line end.
    ///
    /// # Errors
    /// What `out` returns.
    pub fn finish(&mut self, out: &mut dyn LineOut) -> std::io::Result<()> {
        if !self.carry.is_empty() {
            let group = std::mem::take(&mut self.carry);
            self.push_group(&group, out)?;
        }
        if self.line_length.is_none() {
            self.line.extend_from_slice(self.ending);
            out.text(&self.line)?;
            self.line.clear();
        } else if !self.line.is_empty() {
            self.emit(out)?;
        }
        Ok(())
    }
}
