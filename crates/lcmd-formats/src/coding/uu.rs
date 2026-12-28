//! UUE (uuencode) and XXE (xxencode): `begin 644 name`, lines that start
//! with a length character, a zero-length line and `end`. Both encode three
//! bytes as four characters and differ only in the alphabet.

use super::{Damage, LineOut};

/// The alphabet of a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UuAlphabet {
    /// `` ` `` and the characters from space to `_` (uuencode; `` ` `` is 0).
    Uu,
    /// `+-0-9A-Za-z` (xxencode).
    Xx,
}

const XX: &[u8; 64] = b"+-0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

impl UuAlphabet {
    fn value(self, byte: u8) -> Option<u8> {
        match self {
            // Space and backquote are both zero.
            Self::Uu => (0x20..=0x60).contains(&byte).then(|| (byte - 0x20) & 0x3F),
            Self::Xx => match byte {
                b'+' => Some(0),
                b'-' => Some(1),
                b'0'..=b'9' => Some(byte - b'0' + 2),
                b'A'..=b'Z' => Some(byte - b'A' + 12),
                b'a'..=b'z' => Some(byte - b'a' + 38),
                _ => None,
            },
        }
    }

    fn char(self, value: u8) -> u8 {
        let value = value & 0x3F;
        match self {
            // Zero as a backquote: spaces at the end of lines get lost in mail.
            Self::Uu => {
                if value == 0 {
                    b'`'
                } else {
                    value + 0x20
                }
            }
            Self::Xx => XX[usize::from(value)],
        }
    }

    /// The alphabet of the first data line of a block: lower-case letters
    /// occur only in XXE, punctuation other than `+` and `-` only in UUE;
    /// otherwise the line length tells.
    #[must_use]
    pub fn guess(line: &[u8]) -> Self {
        let line = line.trim_ascii_end();
        if line.iter().any(u8::is_ascii_lowercase) {
            return Self::Xx;
        }
        if line
            .iter()
            .any(|&byte| !(byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'-'))
        {
            return Self::Uu;
        }
        let fits = |alphabet: Self| {
            line.first()
                .and_then(|&first| alphabet.value(first))
                .is_some_and(|count| {
                    let chars = usize::from(count).div_ceil(3) * 4;
                    line.len() > chars && line.len() <= chars + 2
                })
        };
        if fits(Self::Uu) || !fits(Self::Xx) {
            Self::Uu
        } else {
            Self::Xx
        }
    }
}

/// Decodes the data lines of one UUE or XXE block.
#[derive(Clone, Debug)]
pub struct UuDecoder {
    alphabet: Option<UuAlphabet>,
    bad: u64,
    /// The zero-length line was seen: the data ended.
    ended: bool,
}

impl UuDecoder {
    /// A decoder for `alphabet`, or for the alphabet of the first data line.
    #[must_use]
    pub fn new(alphabet: Option<UuAlphabet>) -> Self {
        Self {
            alphabet,
            bad: 0,
            ended: false,
        }
    }

    /// Decodes one data line into `out`.
    pub fn line(&mut self, line: &[u8], out: &mut Vec<u8>) {
        if self.ended {
            // Text between the zero-length line and `end` is ignored.
            return;
        }
        let trimmed = line.trim_ascii_end();
        if trimmed.is_empty() {
            // A zero-length line whose space was lost.
            self.ended = true;
            return;
        }
        let alphabet = *self
            .alphabet
            .get_or_insert_with(|| UuAlphabet::guess(trimmed));
        let Some(count) = alphabet.value(line[0]) else {
            self.bad += line.len() as u64;
            return;
        };
        let count = usize::from(count);
        if count == 0 {
            self.ended = true;
            return;
        }
        let chars = &line[1..];
        let mut values = [0_u8; 4];
        let mut written = 0;
        let mut index = 0;
        while written < count {
            for slot in &mut values {
                // Missing characters at the end of a line are spaces that a
                // mail system dropped: zero.
                let byte = chars.get(index).copied().unwrap_or(match alphabet {
                    UuAlphabet::Uu => b' ',
                    UuAlphabet::Xx => b'+',
                });
                index += 1;
                *slot = alphabet.value(byte).unwrap_or_else(|| {
                    self.bad += 1;
                    0
                });
            }
            let bytes = [
                (values[0] << 2) | (values[1] >> 4),
                (values[1] << 4) | (values[2] >> 2),
                (values[2] << 6) | values[3],
            ];
            let take = (count - written).min(3);
            out.extend_from_slice(&bytes[..take]);
            written += take;
        }
    }

    /// Ends the block; `complete` when the `end` line was found.
    pub fn finish(&mut self, complete: bool) -> Vec<Damage> {
        let mut damage = Vec::new();
        let bad = std::mem::take(&mut self.bad);
        if bad > 0 {
            damage.push(Damage::BadCharacters(bad));
        }
        if !complete {
            damage.push(Damage::MissingEnd);
        }
        damage
    }
}

/// Encodes a file as UUE or XXE: 45 bytes per line.
#[derive(Clone, Debug)]
pub struct UuEncoder {
    alphabet: UuAlphabet,
    pending: Vec<u8>,
    line: Vec<u8>,
}

/// Bytes per full line.
const LINE_BYTES: usize = 45;

impl UuEncoder {
    #[must_use]
    pub fn new(alphabet: UuAlphabet) -> Self {
        Self {
            alphabet,
            pending: Vec::with_capacity(LINE_BYTES),
            line: Vec::with_capacity(64),
        }
    }

    /// The `begin` line for `name`.
    ///
    /// # Errors
    /// What `out` returns.
    pub fn begin(&self, name: &str, out: &mut dyn LineOut) -> std::io::Result<()> {
        out.line(format!("begin 644 {name}\n").as_bytes())
    }

    fn emit(&mut self, bytes: &[u8], out: &mut dyn LineOut) -> std::io::Result<()> {
        self.line.clear();
        self.line
            .push(self.alphabet.char(u8::try_from(bytes.len()).unwrap_or(0)));
        for group in bytes.chunks(3) {
            let b0 = group[0];
            let b1 = group.get(1).copied().unwrap_or(0);
            let b2 = group.get(2).copied().unwrap_or(0);
            for value in [b0 >> 2, (b0 << 4) | (b1 >> 4), (b1 << 2) | (b2 >> 6), b2] {
                self.line.push(self.alphabet.char(value));
            }
        }
        self.line.push(b'\n');
        out.line(&self.line)
    }

    /// Encodes `data`.
    ///
    /// # Errors
    /// What `out` returns.
    pub fn data(&mut self, mut data: &[u8], out: &mut dyn LineOut) -> std::io::Result<()> {
        if !self.pending.is_empty() {
            let take = (LINE_BYTES - self.pending.len()).min(data.len());
            self.pending.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.pending.len() < LINE_BYTES {
                return Ok(());
            }
            let pending = std::mem::take(&mut self.pending);
            self.emit(&pending, out)?;
            self.pending = pending;
            self.pending.clear();
        }
        let (lines, rest) = data.as_chunks::<LINE_BYTES>();
        for line in lines {
            self.emit(line, out)?;
        }
        self.pending.extend_from_slice(rest);
        Ok(())
    }

    /// Writes the last data line, the zero-length line and `end`.
    ///
    /// # Errors
    /// What `out` returns.
    pub fn finish(&mut self, out: &mut dyn LineOut) -> std::io::Result<()> {
        if !self.pending.is_empty() {
            let pending = std::mem::take(&mut self.pending);
            self.emit(&pending, out)?;
        }
        let zero = [self.alphabet.char(0), b'\n'];
        out.line(&zero)?;
        out.line(b"end\n")
    }
}
