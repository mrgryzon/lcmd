//! Files compressed by NTFS (LZNT1): read one compression unit at a time.
//!
//! The data of a compressed file is cut into compression units of
//! 2^`compression_unit` clusters (16 on every volume Windows makes). How the
//! data runs map a unit says how it is stored:
//!
//! - every cluster of the unit is real: the unit is stored as it is (data
//!   that did not shrink);
//! - real clusters followed by a hole up to the end of the unit: the real
//!   clusters hold the unit compressed with LZNT1 ([`super::lznt1`]);
//! - no real cluster: the unit was never written and reads as zeros.
//!
//! Units are independent, so reading at any offset decompresses only the unit
//! that holds it; the last one read is kept. What lies past the initialized
//! size reads as zeros, as for any file.
use std::io::{self, SeekFrom};

use crate::i18n::gettext;
use crate::vfs::ReadSeek;

use super::lznt1::decompress_unit;
use super::runs::Extent;

/// Largest compression unit read (16 clusters of 64 KiB).
pub(crate) const MAX_UNIT: u64 = 1 << 20;

const DAMAGED: &str = crate::n_!("an NTFS compressed file is damaged");

fn invalid_data(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, gettext(reason))
}

/// The unnamed data stream of a compressed file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CompressedStream {
    /// The data runs of the stream, in order (holes included).
    extents: Vec<Extent>,
    /// Bytes of a compression unit (at most [`MAX_UNIT`]).
    unit: u64,
    /// Bytes from the start that were written; the rest reads as zeros.
    initialized: u64,
    /// The unit read last: its index and its bytes.
    cached: Option<(u64, Vec<u8>)>,
}

impl CompressedStream {
    /// A stream mapped by `extents` (each starting where the one before it
    /// ends), with compression units of `unit` bytes (1 to [`MAX_UNIT`]) and
    /// `initialized` bytes written.
    pub(crate) fn new(extents: Vec<Extent>, unit: u64, initialized: u64) -> Self {
        Self {
            extents,
            unit: unit.clamp(1, MAX_UNIT),
            initialized,
            cached: None,
        }
    }

    /// Copies the bytes at `position` of the stream into `out`, up to the end
    /// of their unit, and returns how many it copied.
    pub(crate) fn read_at(
        &mut self,
        volume: &mut dyn ReadSeek,
        position: u64,
        out: &mut [u8],
    ) -> io::Result<usize> {
        let index = position / self.unit;
        let into = position % self.unit;
        // At most `MAX_UNIT`: fits in usize.
        let count = usize::try_from(self.unit - into).map_or(out.len(), |rest| rest.min(out.len()));
        let out = &mut out[..count];
        // Past the initialized size: zeros, wherever the runs say.
        let written = usize::try_from(self.initialized.saturating_sub(position))
            .map_or(count, |written| written.min(count));
        if written > 0 {
            let unit = self.unit(volume, index)?;
            // Inside the unit (`into` below its size).
            let from = usize::try_from(into).unwrap_or(0);
            out[..written].copy_from_slice(&unit[from..from + written]);
        }
        out[written..].fill(0);
        Ok(count)
    }

    /// The bytes of the unit `index`, read and decompressed unless it is the
    /// one read last.
    fn unit(&mut self, volume: &mut dyn ReadSeek, index: u64) -> io::Result<&[u8]> {
        if self
            .cached
            .as_ref()
            .is_none_or(|(cached, _)| *cached != index)
        {
            let mut bytes = self
                .cached
                .take()
                .map(|(_, bytes)| bytes)
                .unwrap_or_default();
            self.load(volume, index, &mut bytes)?;
            self.cached = Some((index, bytes));
        }
        Ok(self.cached.as_ref().map_or(&[][..], |(_, bytes)| bytes))
    }

    /// Reads the unit `index` into `bytes` (as long as a unit).
    fn load(&self, volume: &mut dyn ReadSeek, index: u64, bytes: &mut Vec<u8>) -> io::Result<()> {
        let mapped = self.extents.last().map_or(0, |last| last.start + last.len);
        let start = index
            .checked_mul(self.unit)
            .filter(|&start| start < mapped)
            .ok_or_else(|| invalid_data(crate::n_!("an NTFS file has invalid data")))?;
        let end = start.saturating_add(self.unit).min(mapped);
        // The real clusters of the unit, in order, and whether a hole
        // follows them.
        let mut real: Vec<(u64, u64)> = Vec::new();
        let mut hole = false;
        let mut at = start;
        let mut next = self
            .extents
            .partition_point(|extent| extent.start + extent.len <= start);
        while at < end {
            // The extents follow each other without a gap up to `mapped`.
            let extent = self
                .extents
                .get(next)
                .filter(|extent| extent.start <= at)
                .ok_or_else(|| invalid_data(DAMAGED))?;
            let len = (extent.start + extent.len).min(end) - at;
            match extent.at {
                Some(_) if hole => return Err(invalid_data(DAMAGED)),
                Some(first) => {
                    let first = first
                        .checked_add(at - extent.start)
                        .ok_or_else(|| invalid_data(DAMAGED))?;
                    match real.last_mut() {
                        Some((last, last_len)) if *last + *last_len == first => *last_len += len,
                        _ => real.push((first, len)),
                    }
                }
                None => hole = true,
            }
            at += len;
            next += 1;
        }
        // At most `MAX_UNIT` bytes each: they fit in usize.
        let unit = usize::try_from(self.unit).unwrap_or(0);
        bytes.clear();
        bytes.resize(unit, 0);
        if real.is_empty() {
            return Ok(());
        }
        let stored: u64 = real.iter().map(|&(_, len)| len).sum();
        let mut input = vec![0; usize::try_from(stored).unwrap_or(0)];
        let mut filled = 0;
        for (first, len) in real {
            let len = usize::try_from(len).unwrap_or(0);
            volume.seek(SeekFrom::Start(first))?;
            volume.read_exact(&mut input[filled..filled + len])?;
            filled += len;
        }
        if hole {
            decompress_unit(&input, bytes).map_err(invalid_data)?;
        } else {
            // Stored as it is (a unit cut short by the end of the runs: the
            // rest stays zeros).
            bytes[..input.len()].copy_from_slice(&input);
        }
        Ok(())
    }
}
