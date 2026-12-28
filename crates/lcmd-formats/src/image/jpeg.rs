//! Takes the APP2 segments, which hold colour profiles, out of a JPEG before a
//! decoder that must not see them (CVE-2026-81893).
//!
//! [`ProfileFilter`] reads the markers as libjpeg does (`jdmarker.c`): what
//! libjpeg would take for an APP2 segment is left out, everything else passes
//! unchanged. It reads the bytes in pieces of any size, keeps none of them and
//! refuses the rest of a file where libjpeg would give up or where the
//! structure cannot be followed.

use memchr::memchr;

/// The markers of the file cannot be followed: it must not go on to a decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the markers of the JPEG cannot be followed")]
pub struct Broken;

const APP2: u8 = 0xE2;

/// Whether the bytes start as libjpeg wants a JPEG to start; it reads nothing
/// else.
#[must_use]
pub fn is_jpeg(start: &[u8]) -> bool {
    start.starts_with(&[0xFF, 0xD8])
}

#[derive(Clone, Copy, Debug)]
enum State {
    Start,
    /// After the first FF of the file.
    Started,
    /// No JPEG, or after its end: libjpeg reads no marker here.
    Unread,
    /// Before a marker: in compressed data, or in bytes between two segments,
    /// which libjpeg skips.
    Data,
    /// After one FF or more.
    Marker,
    /// Before the length of a segment.
    Length,
    /// After its first byte.
    LengthLow(u8),
    /// This much of a segment is left.
    Segment(u16),
    Broken,
}

/// See the module's documentation.
#[derive(Debug)]
pub struct ProfileFilter {
    state: State,
    /// The segment being read is left out.
    dropping: bool,
    /// libjpeg gives up when the length of this segment is below 2; it skips
    /// just the length of the others then.
    strict: bool,
    /// In the compressed data of a scan, where libjpeg can pass over a marker
    /// that does not exist.
    in_scan: bool,
    seen_scan: bool,
    /// So many FFs at the end of the pieces so far are not passed on yet: the
    /// next byte says whether they belong to an APP2.
    held: u64,
}

impl Default for ProfileFilter {
    fn default() -> Self {
        Self {
            state: State::Start,
            dropping: false,
            strict: false,
            in_scan: false,
            seen_scan: false,
            held: 0,
        }
    }
}

impl ProfileFilter {
    /// Reads the next piece of the file and hands what stays of it to `out`,
    /// in as few pieces as possible.
    ///
    /// # Errors
    ///
    /// [`Broken`], also for every piece after it, or an error of `out`.
    pub fn pass<E: From<Broken>>(
        &mut self,
        piece: &[u8],
        mut out: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut at = 0;
        // Where the bytes that stay and were not handed on yet begin.
        let mut kept = 0;
        // Where the FFs before the current marker begin.
        let mut fill = 0;
        while let Some(&byte) = piece.get(at) {
            match self.state {
                State::Start | State::Started => {
                    self.state = match (self.state, byte) {
                        (State::Start, 0xFF) => State::Started,
                        (State::Started, 0xD8) => State::Data,
                        _ => State::Unread,
                    };
                    at += 1;
                }
                State::Unread => at = piece.len(),
                State::Data => match memchr(0xFF, &piece[at..]) {
                    Some(skipped) => {
                        fill = at + skipped;
                        at = fill + 1;
                        self.state = State::Marker;
                    }
                    None => at = piece.len(),
                },
                State::Marker => {
                    at += 1;
                    if byte == 0xFF {
                        continue;
                    }
                    if byte == APP2 {
                        if kept < fill {
                            out(&piece[kept..fill])?;
                        }
                        self.held = 0;
                        self.dropping = true;
                        self.strict = false;
                        self.in_scan = false;
                        self.state = State::Length;
                    } else {
                        self.release(&mut out)?;
                        self.state = self.after(byte);
                    }
                }
                State::Length => {
                    self.state = State::LengthLow(byte);
                    at += 1;
                }
                State::LengthLow(high) => {
                    at += 1;
                    self.state = match u16::from_be_bytes([high, byte]) {
                        0 | 1 if self.strict => State::Broken,
                        length @ 3.. => State::Segment(length - 2),
                        _ => State::Data,
                    };
                    self.end_of_segment(at, &mut kept);
                }
                State::Segment(left) => {
                    let taken = usize::from(left).min(piece.len() - at);
                    at += taken;
                    // At most `left`.
                    let left = left.saturating_sub(u16::try_from(taken).unwrap_or(left));
                    self.state = if left == 0 {
                        State::Data
                    } else {
                        State::Segment(left)
                    };
                    self.end_of_segment(at, &mut kept);
                }
                State::Broken => return Err(Broken.into()),
            }
        }
        // The last byte of the piece may have been the one that breaks it.
        if matches!(self.state, State::Broken) {
            return Err(Broken.into());
        }
        let end = if self.dropping {
            kept
        } else if matches!(self.state, State::Marker) {
            self.held += (piece.len() - fill) as u64;
            fill
        } else {
            piece.len()
        };
        if kept < end {
            out(&piece[kept..end])?;
        }
        Ok(())
    }

    /// Hands on what is still held, at the end of the file.
    ///
    /// # Errors
    ///
    /// [`Broken`] when a piece was refused, or an error of `out`.
    pub fn finish<E: From<Broken>>(
        mut self,
        mut out: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        if matches!(self.state, State::Broken) {
            return Err(Broken.into());
        }
        self.release(&mut out)
    }

    fn release<E>(&mut self, out: &mut impl FnMut(&[u8]) -> Result<(), E>) -> Result<(), E> {
        const FILL: [u8; 256] = [0xFF; 256];
        while self.held > 0 {
            let some = usize::try_from(self.held).map_or(FILL.len(), |held| held.min(FILL.len()));
            out(&FILL[..some])?;
            self.held -= some as u64;
        }
        Ok(())
    }

    fn end_of_segment(&mut self, at: usize, kept: &mut usize) {
        if self.dropping && matches!(self.state, State::Data) {
            self.dropping = false;
            *kept = at;
        }
    }

    /// What follows a marker other than APP2.
    fn after(&mut self, marker: u8) -> State {
        match marker {
            // FF 00 is a byte FF of the data; TEM and the restart markers stand
            // alone.
            0x00 | 0x01 | 0xD0..=0xD7 => return State::Data,
            // No such marker: libjpeg may look for the next one in a scan.
            0x02..=0xBF if self.in_scan => return State::Data,
            // The end of the picture. What follows is not read, such as the
            // second picture of some cameras.
            0xD9 if self.seen_scan => return State::Unread,
            // Frame headers and tables: an error unless the length is that of
            // their content.
            0xC0..=0xC4 | 0xC9..=0xCC | 0xDA | 0xDB | 0xDD => self.strict = true,
            // DNL, APPn, COM.
            0xDC | 0xE0..=0xEF | 0xFE => self.strict = false,
            // libjpeg gives up: a second start, an end without a picture, and
            // what it does not know.
            _ => return State::Broken,
        }
        self.in_scan = marker == 0xDA;
        self.seen_scan |= self.in_scan;
        State::Length
    }
}

/// A whole file without its APP2 segments.
///
/// # Errors
///
/// [`Broken`]
pub fn without_profiles(bytes: &[u8]) -> Result<Vec<u8>, Broken> {
    let mut kept = Vec::with_capacity(bytes.len());
    let mut filter = ProfileFilter::default();
    let mut keep = |piece: &[u8]| {
        kept.extend_from_slice(piece);
        Ok::<_, Broken>(())
    };
    filter.pass(bytes, &mut keep)?;
    filter.finish(&mut keep)?;
    Ok(kept)
}

#[cfg(test)]
#[path = "jpeg_tests.rs"]
mod tests;
