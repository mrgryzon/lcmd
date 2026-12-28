//! yEnc (version 1.3): `=ybegin`, optional `=ypart`, data lines in which
//! every byte is shifted by 42 and critical ones are escaped with `=`, and
//! `=yend` with the size and CRC-32. A file can come in parts (`part=` and
//! `total=`); the parts must follow each other in order.

use super::{Damage, Fatal, FileStart, Format, LineOut, MAX_DAMAGE, Problem, Tracker};

/// The value of `key=` in a keyword line, up to the next space (`name=`
/// runs to the end of the line).
fn field<'a>(line: &'a [u8], key: &str) -> Option<&'a [u8]> {
    let mut rest = line;
    loop {
        let position = rest.windows(key.len() + 1).position(|window| {
            window[..key.len()].eq_ignore_ascii_case(key.as_bytes()) && window[key.len()] == b'='
        })?;
        // A key starts after a space (not inside another value).
        let starts = position == 0 || rest[position - 1] == b' ';
        let value = &rest[position + key.len() + 1..];
        if starts {
            if key == "name" {
                return Some(value);
            }
            let end = value
                .iter()
                .position(|&byte| byte == b' ')
                .unwrap_or(value.len());
            return Some(&value[..end]);
        }
        rest = value;
    }
}

fn number(line: &[u8], key: &str) -> Option<u64> {
    std::str::from_utf8(field(line, key)?)
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn hex(line: &[u8], key: &str) -> Option<u32> {
    let text = std::str::from_utf8(field(line, key)?).ok()?.trim();
    let text = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    if text.is_empty() || text.len() > 8 {
        return None;
    }
    u32::from_str_radix(text, 16).ok()
}

/// A parsed `=ybegin` line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Begin {
    pub name: String,
    pub part: Option<u64>,
    pub total: Option<u64>,
    /// The size of the whole file as declared (never used to allocate).
    pub size: Option<u64>,
}

impl Begin {
    pub(super) fn parse(line: &[u8]) -> Option<Self> {
        let name = field(line, "name")?;
        let name = String::from_utf8_lossy(name).trim().to_owned();
        if name.is_empty() {
            return None;
        }
        Some(Self {
            name,
            part: number(line, "part"),
            total: number(line, "total"),
            size: number(line, "size"),
        })
    }
}

/// What a line of a block did.
pub(super) enum Step {
    Data,
    /// `=yend`: the part (or the file) ended.
    PartEnd,
}

/// Decodes the parts of one yEnc file.
pub(super) struct Decoder {
    name: String,
    /// The part being read (1 for a file without parts).
    part: u64,
    total: Option<u64>,
    multipart: bool,
    size: Option<u64>,
    /// Bytes of the whole file so far, and of the current part.
    written: u64,
    part_written: u64,
    /// `=ypart begin=` (1-based offset) of the current part.
    part_begin: Option<u64>,
    crc: crc32fast::Hasher,
    part_crc: crc32fast::Hasher,
    damage: Vec<Damage>,
    bad: u64,
    /// An `=` ended the previous line.
    escape: bool,
    /// Data of this file is skipped (the sink did not want it).
    skipped: bool,
    ended: bool,
}

/// Starts a block at an `=ybegin` line: a new file, or the next part of the
/// file in `pending`.
pub(super) fn start_block(
    begin: Begin,
    pending: &mut Option<Decoder>,
    tracker: &mut Tracker<'_>,
) -> Result<Option<Decoder>, Fatal> {
    if let Some(mut decoder) = pending.take() {
        if decoder.name == begin.name && begin.part.is_some() {
            let found = begin.part.unwrap_or(0);
            let expected = decoder.part + 1;
            if found == expected {
                decoder.part = found;
                decoder.part_written = 0;
                decoder.part_begin = None;
                decoder.part_crc = crc32fast::Hasher::new();
                decoder.ended = false;
                return Ok(Some(decoder));
            }
            // A part is missing: what was decoded is kept.
            decoder.note(Damage::MissingPart { expected, found });
            decoder.close(tracker)?;
            if found > 1 {
                tracker.problem(Problem::OrphanPart {
                    name: begin.name,
                    part: found,
                });
                return Ok(Some(Decoder::orphan(found)));
            }
        } else {
            // Another file begins: the rest of the parts is missing.
            decoder.input_ended(tracker)?;
        }
    }
    if let Some(part) = begin.part
        && part > 1
    {
        tracker.problem(Problem::OrphanPart {
            name: begin.name,
            part,
        });
        return Ok(Some(Decoder::orphan(part)));
    }
    let wanted = tracker.start(&FileStart {
        name: Some(begin.name.clone()),
        format: Format::Yenc,
    })?;
    Ok(Some(Decoder {
        name: begin.name,
        part: begin.part.unwrap_or(1),
        total: begin.total,
        multipart: begin.part.is_some(),
        size: begin.size,
        written: 0,
        part_written: 0,
        part_begin: None,
        crc: crc32fast::Hasher::new(),
        part_crc: crc32fast::Hasher::new(),
        damage: Vec::new(),
        bad: 0,
        escape: false,
        skipped: !wanted,
        ended: false,
    }))
}

impl Decoder {
    /// A part whose file is not being decoded: its lines are read and
    /// dropped.
    fn orphan(part: u64) -> Self {
        Self {
            name: String::new(),
            part,
            total: None,
            multipart: true,
            size: None,
            written: 0,
            part_written: 0,
            part_begin: None,
            crc: crc32fast::Hasher::new(),
            part_crc: crc32fast::Hasher::new(),
            damage: Vec::new(),
            bad: 0,
            escape: false,
            skipped: true,
            ended: false,
        }
    }

    /// Records damage; a file keeps at most [`MAX_DAMAGE`] entries (a file
    /// of many damaged parts must not grow the list without end).
    fn note(&mut self, damage: Damage) {
        if self.damage.len() < MAX_DAMAGE && !self.damage.contains(&damage) {
            self.damage.push(damage);
        }
    }

    fn is_orphan(&self) -> bool {
        self.name.is_empty()
    }

    /// One line of the block.
    pub(super) fn line(&mut self, line: &[u8], out: &mut Vec<u8>) -> Step {
        if line.starts_with(b"=ypart ") {
            self.part_begin = number(line, "begin");
            if let Some(begin) = self.part_begin
                && begin != self.written + 1
                && !self.is_orphan()
            {
                self.note(Damage::SizeMismatch {
                    expected: begin.saturating_sub(1),
                    actual: self.written,
                });
            }
            return Step::Data;
        }
        if line.starts_with(b"=yend") {
            self.end_line(line);
            return Step::PartEnd;
        }
        // NNTP dot-stuffing.
        let line = if line.starts_with(b"..") {
            &line[1..]
        } else {
            line
        };
        let start = out.len();
        for &byte in line {
            if self.escape {
                self.escape = false;
                out.push(byte.wrapping_sub(64).wrapping_sub(42));
            } else if byte == b'=' {
                self.escape = true;
            } else if byte == b'\r' || byte == b'\n' || byte == 0 {
                self.bad += 1;
            } else {
                out.push(byte.wrapping_sub(42));
            }
        }
        // An escape character cannot end a line.
        if self.escape {
            self.escape = false;
            self.bad += 1;
        }
        let data = &out[start..];
        self.crc.update(data);
        self.part_crc.update(data);
        self.written += data.len() as u64;
        self.part_written += data.len() as u64;
        if self.skipped {
            out.truncate(start);
        }
        Step::Data
    }

    fn end_line(&mut self, line: &[u8]) {
        self.ended = true;
        if self.is_orphan() {
            return;
        }
        let part_size = number(line, "size");
        if self.multipart {
            if let Some(expected) = part_size
                && expected != self.part_written
            {
                self.note(Damage::SizeMismatch {
                    expected,
                    actual: self.part_written,
                });
            }
            if let Some(expected) = hex(line, "pcrc32") {
                let actual = self.part_crc.clone().finalize();
                if expected != actual {
                    self.note(Damage::CrcMismatch { expected, actual });
                }
            }
        } else if let Some(expected) = part_size
            && expected != self.written
        {
            self.note(Damage::SizeMismatch {
                expected,
                actual: self.written,
            });
        }
        if let Some(expected) = hex(line, "crc32")
            && self.is_last()
        {
            let actual = self.crc.clone().finalize();
            if expected != actual {
                self.note(Damage::CrcMismatch { expected, actual });
            }
        }
    }

    /// Whether the current part is the last one of the file.
    fn is_last(&self) -> bool {
        if !self.multipart {
            return true;
        }
        match (self.total, self.size) {
            (Some(total), _) => self.part >= total,
            (None, Some(size)) => self.written >= size,
            (None, None) => false,
        }
    }

    /// After `=yend`: the file is done, or it waits for its next part.
    pub(super) fn after_part(self, tracker: &mut Tracker<'_>) -> Result<Option<Self>, Fatal> {
        if self.is_orphan() {
            return Ok(None);
        }
        if self.is_last() {
            self.close(tracker)?;
            Ok(None)
        } else {
            Ok(Some(self))
        }
    }

    /// The input ended (or another file began) while this file was open.
    pub(super) fn input_ended(mut self, tracker: &mut Tracker<'_>) -> Result<(), Fatal> {
        if self.is_orphan() {
            return Ok(());
        }
        if !self.ended || !self.is_last() {
            self.note(Damage::MissingEnd);
        }
        self.close(tracker)
    }

    fn close(mut self, tracker: &mut Tracker<'_>) -> Result<(), Fatal> {
        if let Some(size) = self.size
            && self.is_last()
            && self.ended
            && size != self.written
        {
            self.note(Damage::SizeMismatch {
                expected: size,
                actual: self.written,
            });
        }
        if self.bad > 0 {
            self.damage.insert(0, Damage::BadCharacters(self.bad));
        }
        self.damage.dedup();
        if self.skipped {
            return Ok(());
        }
        tracker.finish(&self.damage)
    }
}

/// How a file is cut into yEnc parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YencPartSpec {
    /// Bytes of the file per part.
    pub part_size: u64,
    /// The size of the whole file (for `total=` and `size=`).
    pub file_size: u64,
}

impl YencPartSpec {
    /// The number of parts.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.file_size.div_ceil(self.part_size.max(1)).max(1)
    }
}

/// Encodes a file as yEnc, in one block or in parts.
pub struct YencEncoder {
    name: String,
    line_length: usize,
    file_size: u64,
    parts: Option<YencPartSpec>,
    part: u64,
    /// Bytes of the file encoded, and of the current part.
    written: u64,
    part_written: u64,
    crc: crc32fast::Hasher,
    part_crc: crc32fast::Hasher,
    line: Vec<u8>,
    /// A part is open (its `=ybegin` was written).
    open: bool,
}

impl YencEncoder {
    /// An encoder for the file `name` of `file_size` bytes with lines of
    /// `line_length` characters (an escaped byte may make a line one longer).
    #[must_use]
    pub fn new(
        name: &str,
        file_size: u64,
        line_length: usize,
        parts: Option<YencPartSpec>,
    ) -> Self {
        Self {
            name: name.to_owned(),
            line_length: line_length.max(2),
            file_size,
            parts: parts.map(|spec| YencPartSpec {
                part_size: spec.part_size.max(1),
                file_size,
            }),
            part: 0,
            written: 0,
            part_written: 0,
            crc: crc32fast::Hasher::new(),
            part_crc: crc32fast::Hasher::new(),
            line: Vec::with_capacity(line_length + 4),
            open: false,
        }
    }

    fn begin_part(&mut self, out: &mut dyn LineOut) -> std::io::Result<()> {
        self.part += 1;
        self.part_written = 0;
        self.part_crc = crc32fast::Hasher::new();
        if self.part > 1 {
            out.new_part()?;
        }
        let header = match self.parts {
            Some(spec) => {
                let begin = self.written + 1;
                let end = (self.written + spec.part_size).min(self.file_size.max(begin));
                format!(
                    "=ybegin part={} total={} line={} size={} name={}\n=ypart begin={begin} end={end}\n",
                    self.part,
                    spec.total(),
                    self.line_length,
                    self.file_size,
                    self.name
                )
            }
            None => format!(
                "=ybegin line={} size={} name={}\n",
                self.line_length, self.file_size, self.name
            ),
        };
        for line in header.split_inclusive('\n') {
            out.line(line.as_bytes())?;
        }
        self.open = true;
        Ok(())
    }

    fn flush_line(&mut self, out: &mut dyn LineOut) -> std::io::Result<()> {
        if !self.line.is_empty() {
            self.line.push(b'\n');
            out.line(&self.line)?;
            self.line.clear();
        }
        Ok(())
    }

    fn end_part(&mut self, out: &mut dyn LineOut) -> std::io::Result<()> {
        self.flush_line(out)?;
        let crc = self.crc.clone().finalize();
        let text = if self.parts.is_some() {
            let pcrc = self.part_crc.clone().finalize();
            let last = self.parts.is_some_and(|spec| self.part >= spec.total());
            if last {
                format!(
                    "=yend size={} part={} pcrc32={pcrc:08x} crc32={crc:08x}\n",
                    self.part_written, self.part
                )
            } else {
                format!(
                    "=yend size={} part={} pcrc32={pcrc:08x}\n",
                    self.part_written, self.part
                )
            }
        } else {
            format!("=yend size={} crc32={crc:08x}\n", self.written)
        };
        out.line(text.as_bytes())?;
        self.open = false;
        Ok(())
    }

    fn encode_byte(&mut self, byte: u8) {
        let encoded = byte.wrapping_add(42);
        let column = self.line.len();
        let critical = matches!(encoded, 0 | b'\n' | b'\r' | b'=')
            // Tab and space at the start or end of a line, a dot at the start.
            || ((encoded == b'\t' || encoded == b' ')
                && (column == 0 || column + 1 >= self.line_length))
            || (encoded == b'.' && column == 0);
        if critical {
            self.line.push(b'=');
            self.line.push(encoded.wrapping_add(64));
        } else {
            self.line.push(encoded);
        }
    }

    /// Encodes `data`.
    ///
    /// # Errors
    /// What `out` returns.
    pub fn data(&mut self, mut data: &[u8], out: &mut dyn LineOut) -> std::io::Result<()> {
        while !data.is_empty() {
            if !self.open {
                self.begin_part(out)?;
            }
            let room = self.parts.map_or(data.len(), |spec| {
                usize::try_from(spec.part_size.saturating_sub(self.part_written))
                    .unwrap_or(usize::MAX)
                    .clamp(1, data.len())
            });
            let (now, rest) = data.split_at(room);
            self.crc.update(now);
            self.part_crc.update(now);
            for &byte in now {
                self.encode_byte(byte);
                if self.line.len() >= self.line_length {
                    self.flush_line(out)?;
                }
            }
            self.written += now.len() as u64;
            self.part_written += now.len() as u64;
            if let Some(spec) = self.parts
                && self.part_written >= spec.part_size
            {
                self.end_part(out)?;
            }
            data = rest;
        }
        Ok(())
    }

    /// Ends the last part.
    ///
    /// # Errors
    /// What `out` returns; an error when the file was not as long as
    /// declared (it changed while it was encoded).
    pub fn finish(&mut self, out: &mut dyn LineOut) -> std::io::Result<()> {
        if !self.open && self.part == 0 {
            // An empty file: one empty block.
            self.begin_part(out)?;
        }
        if self.open {
            self.end_part(out)?;
        }
        if self.written != self.file_size {
            return Err(std::io::Error::other(crate::i18n::gettext(
                "the file changed while it was encoded",
            )));
        }
        Ok(())
    }
}
