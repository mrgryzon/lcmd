//! Whether the log (journal) of a volume holds changes that are not in its
//! blocks yet. The log is a ring of records of 512-byte units, each unit
//! starting with the number of the round it was written in (its cycle). A
//! volume that was unmounted cleanly ends with a record that says so; after
//! anything else the log has to be replayed, which the reader does not do.
use super::super::{be32, read_at};
use super::superblock::Superblock;
use crate::vfs::ReadSeek;

/// The state of the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LogState {
    /// Unmounted cleanly: nothing to replay.
    Clean,
    /// Not unmounted cleanly: the last changes may be only in the log.
    Dirty,
    /// On another device: not known.
    External,
}

/// The unit of the log.
const UNIT: u64 = 512;
const UNIT_BYTES: usize = 512;
/// The magic of a record header.
const MAGIC: u32 = 0xFEED_BABE;
/// The most units between the last record header of a clean log and its
/// end: a record of 256 KiB and its headers.
const MAX_RECORD: u64 = 512 + 8;
/// The bytes of record data one header describes.
const HEADER_COVERS: u32 = 32 * 1024;
/// The flag of the operation that ends a clean log, and where the flags lie
/// in the first operation of a record.
const UNMOUNT: u8 = 0x20;
const FLAGS_AT: usize = 9;

struct Log<'a> {
    volume: &'a mut dyn ReadSeek,
    len: u64,
    start: u64,
    /// The units of the log.
    units: u64,
}

impl Log<'_> {
    fn unit(&mut self, index: u64) -> Option<[u8; UNIT_BYTES]> {
        let mut unit = [0; UNIT_BYTES];
        read_at(
            &mut *self.volume,
            self.len,
            self.start + index % self.units * UNIT,
            &mut unit,
        )
        .ok()?;
        Some(unit)
    }

    /// The cycle the unit `index` was written in (0: never).
    fn cycle(&mut self, index: u64) -> Option<u32> {
        let unit = self.unit(index)?;
        Some(match be32(&unit, 0) {
            MAGIC => be32(&unit, 4),
            cycle => cycle,
        })
    }

    /// Whether the last record is the one of an unmount.
    fn is_clean(&mut self) -> Option<bool> {
        let first = self.cycle(0)?;
        if first == 0 {
            // Never written.
            return Some(true);
        }
        // The end of what was written: the first unit of an older round (or
        // never written), after which the ring goes on.
        let mut end = self.units;
        if self.cycle(self.units - 1)? != first {
            let mut inside = 0;
            end = self.units - 1;
            while end - inside > 1 {
                let middle = u64::midpoint(inside, end);
                if self.cycle(middle)? == first {
                    inside = middle;
                } else {
                    end = middle;
                }
            }
        }
        for back in 1..=MAX_RECORD.min(self.units) {
            let at = end + self.units - back;
            let header = self.unit(at)?;
            if be32(&header, 0) != MAGIC {
                continue;
            }
            // Version 2 has more headers for records over 32 KiB.
            let size = be32(&header, 320);
            let headers = if be32(&header, 8) & 2 != 0 && size > HEADER_COVERS {
                u64::from(size.div_ceil(HEADER_COVERS))
            } else {
                1
            };
            let data = u64::from(be32(&header, 12)).div_ceil(UNIT);
            let operations = be32(&header, 40);
            return Some(
                operations == 1
                    && headers + data == back
                    && self.unit(at + headers)?[FLAGS_AT] & UNMOUNT != 0,
            );
        }
        Some(false)
    }
}

/// The state of the log of the volume `volume` (`len` bytes). A log that
/// cannot be read counts as dirty.
pub(super) fn state(sb: &Superblock, volume: &mut dyn ReadSeek, len: u64) -> LogState {
    let Some(start) = sb.log else {
        return LogState::External;
    };
    // Checked with the superblock: inside the volume, not empty.
    let mut log = Log {
        volume,
        len,
        start: start * sb.block_size,
        units: sb.log_blocks * (sb.block_size / UNIT),
    };
    if log.is_clean().unwrap_or(false) {
        LogState::Clean
    } else {
        LogState::Dirty
    }
}
