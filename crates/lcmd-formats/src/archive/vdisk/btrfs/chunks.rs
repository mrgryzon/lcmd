//! The chunk map: logical addresses to places on the devices of the file
//! system, by the profile of each chunk (the Btrfs documentation's
//! "Chunk items" and the stripe math of the kernel's `volumes.c`):
//!
//! - SINGLE: one copy, on its first stripe;
//! - DUP: two copies on one device (its first two stripes);
//! - RAID1, RAID1C3, RAID1C4: a whole copy on each of 2, 3 or 4 stripes;
//! - RAID0: stripe units of `stripe_len` bytes laid round-robin over its
//!   stripes (unit `n` is unit `n / stripes` of stripe `n % stripes`);
//! - RAID10: the same over pairs of stripes that hold the same bytes
//!   (`sub_stripes` = 2): unit `n` lies on the pair `n % (stripes / 2)`;
//! - RAID5 and RAID6: rows ("full stripes") of `stripes - 1` (RAID5) or
//!   `stripes - 2` (RAID6) data units and their parity P (and Q), rotating:
//!   data unit `n` is unit `i = n % data` of row `r = n / data`, on stripe
//!   `(r + i) % stripes` at `r · stripe_len` in it; P of row `r` lies on
//!   stripe `(r + data) % stripes`, Q on the next one (the kernel's
//!   `btrfs_map_block`). Q weights data unit `i` with `2^i`.
//!
//! A chunk is checked when it is added: one profile at most, the stripe count
//! the profile needs (at most [`MAX_STRIPES`]; RAID5 at least 2, RAID6 at
//! least 3), stripes of the mirrored, striped and parity profiles on
//! different devices, a sane stripe unit, and the stripes inside the devices
//! whose sizes are known. Mapping a range gives the places of its first piece
//! (up to the end of its stripe unit; for RAID5 and RAID6 at most
//! [`MAX_PARITY_PIECE`] bytes): every copy, in stripe order, so a reader takes
//! the next copy when one cannot be read or is damaged; for RAID5 and RAID6
//! the one copy and the [`Parity`] of its row to rebuild it from.
use super::super::{DiskError, invalid};
use super::format::ChunkItem;

/// Chunks of a file system at most (a 16 TiB volume of 1 GiB chunks has 16k).
pub const MAX_CHUNKS: usize = 1 << 17;
/// Stripes of one chunk at most (RAID0 and RAID10 put one on each device).
pub const MAX_STRIPES: usize = 64;
/// Stripes of all chunks at most (16 MiB of places).
const MAX_TOTAL_STRIPES: usize = 1 << 20;
/// The largest stripe unit accepted (the kernel uses 64 KiB).
const MAX_STRIPE_LEN: u64 = 1 << 20;
/// The longest piece of a RAID5 or RAID6 chunk mapped at once: a rebuild
/// reads the row of a piece, at most [`MAX_STRIPES`] blocks of this size.
pub const MAX_PARITY_PIECE: u64 = 64 * 1024;

const RAID0: u64 = 1 << 3;
const RAID1: u64 = 1 << 4;
const DUP: u64 = 1 << 5;
const RAID10: u64 = 1 << 6;
const RAID5: u64 = 1 << 7;
const RAID6: u64 = 1 << 8;
const RAID1C3: u64 = 1 << 9;
const RAID1C4: u64 = 1 << 10;
/// Every profile bit of a chunk type.
const PROFILES: u64 = RAID0 | RAID1 | DUP | RAID10 | RAID5 | RAID6 | RAID1C3 | RAID1C4;

/// How a chunk lays its bytes on its stripes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    Single,
    Dup,
    /// A whole copy on each stripe (RAID1, RAID1C3, RAID1C4).
    Mirrored,
    Raid0,
    Raid10,
    /// RAID5 (`parity` 1) and RAID6 (`parity` 2).
    Parity {
        parity: usize,
    },
}

/// What is known of a device when chunks are added: its size, or that it is
/// missing (its stripes are never read).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceSize {
    Known(u64),
    Missing,
}

/// One mapped chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Chunk {
    logical: u64,
    length: u64,
    profile: Profile,
    stripe_len: u64,
    /// (device id, physical offset) of the stripes used.
    stripes: Box<[(u64, u64)]>,
}

/// Where a piece of a range lies: its length, the device and offset of each
/// copy, and for RAID5 and RAID6 the parity of its row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub len: u64,
    pub copies: Vec<(u64, u64)>,
    pub parity: Option<Parity>,
}

impl Mapping {
    /// The ways to read the piece: each copy, then for RAID5 and RAID6 its
    /// rebuild from P, and for RAID6 its rebuild from Q alone.
    pub fn attempts(&self) -> usize {
        self.copies.len()
            + self
                .parity
                .as_ref()
                .map_or(0, |parity| if parity.q.is_some() { 2 } else { 1 })
    }
}

/// The row of a RAID5 or RAID6 piece: the device and offset of the same
/// bytes of every data unit of the row (in data order: Q weights unit `i`
/// with `2^i`), of P and of Q; the piece is data unit `target`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parity {
    pub data: Vec<(u64, u64)>,
    pub target: usize,
    pub p: (u64, u64),
    pub q: Option<(u64, u64)>,
}

/// The chunks of a file system, sorted, not overlapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkMap {
    chunks: Vec<Chunk>,
    /// Stripes of all chunks.
    stripes: usize,
    sectorsize: u64,
}

fn bad_stripes() -> DiskError {
    invalid(crate::n_!("a Btrfs chunk has a bad stripe count"))
}

impl ChunkMap {
    /// An empty map of a file system with sectors of `sectorsize` bytes.
    pub fn new(sectorsize: u32) -> Self {
        Self {
            chunks: Vec::new(),
            stripes: 0,
            sectorsize: u64::from(sectorsize),
        }
    }

    /// Adds the chunk `item` at `logical`, unless a chunk at `logical` is
    /// already there; `device` says what is known of each device (an error
    /// for a device that cannot be one of the file system).
    pub fn insert(
        &mut self,
        logical: u64,
        item: &ChunkItem,
        device: &dyn Fn(u64) -> Result<DeviceSize, DiskError>,
    ) -> Result<(), DiskError> {
        let bits = item.kind & PROFILES;
        if bits.count_ones() > 1 {
            return Err(invalid(crate::n_!("a Btrfs chunk has several profiles")));
        }
        let count = item.stripes.len();
        if count > MAX_STRIPES {
            return Err(invalid(crate::n_!("a Btrfs chunk has too many stripes")));
        }
        let (profile, used) = match bits {
            0 => (Profile::Single, 1),
            DUP => (Profile::Dup, 2),
            RAID1 => (Profile::Mirrored, 2),
            RAID1C3 => (Profile::Mirrored, 3),
            RAID1C4 => (Profile::Mirrored, 4),
            RAID0 => (Profile::Raid0, count),
            RAID5 | RAID6 => {
                let parity = if bits == RAID5 { 1 } else { 2 };
                // At least one data stripe besides the parity.
                if count <= parity {
                    return Err(bad_stripes());
                }
                (Profile::Parity { parity }, count)
            }
            // RAID10 (the only bit left).
            _ => {
                if item.sub_stripes != 2 || !count.is_multiple_of(2) {
                    return Err(bad_stripes());
                }
                (Profile::Raid10, count)
            }
        };
        let exact = matches!(profile, Profile::Mirrored);
        if used == 0 || count < used || (exact && count != used) {
            return Err(bad_stripes());
        }
        let stripes = &item.stripes[..used];
        if !matches!(profile, Profile::Single | Profile::Dup)
            && stripes
                .iter()
                .enumerate()
                .any(|(at, (devid, _))| stripes[..at].iter().any(|(other, _)| other == devid))
        {
            return Err(invalid(crate::n_!(
                "the stripes of a Btrfs chunk share a device"
            )));
        }
        let sector = self.sectorsize;
        if item.length == 0
            || !item.length.is_multiple_of(sector)
            || !logical.is_multiple_of(sector)
        {
            return Err(invalid(crate::n_!("a Btrfs chunk is invalid")));
        }
        let end = logical
            .checked_add(item.length)
            .ok_or(invalid(crate::n_!("a Btrfs chunk is invalid")))?;
        let by_units = matches!(
            profile,
            Profile::Raid0 | Profile::Raid10 | Profile::Parity { .. }
        );
        if by_units
            && (!item.stripe_len.is_power_of_two()
                || item.stripe_len < sector
                || item.stripe_len > MAX_STRIPE_LEN)
        {
            return Err(invalid(crate::n_!("a Btrfs chunk has a bad stripe size")));
        }
        // The bytes of the chunk on each of its stripes.
        let per_device = if by_units {
            let groups = match profile {
                Profile::Raid10 => used / 2,
                Profile::Parity { parity } => used - parity,
                _ => used,
            } as u64;
            // Both at least 1 (checked above).
            item.length
                .div_ceil(item.stripe_len)
                .div_ceil(groups)
                .saturating_mul(item.stripe_len)
        } else {
            item.length
        };
        for &(devid, offset) in stripes {
            // Every stripe end fits in a u64, also on missing devices (the
            // mapping adds offsets inside the stripe to it).
            let size = match device(devid)? {
                DeviceSize::Known(size) => size,
                DeviceSize::Missing => u64::MAX,
            };
            if offset
                .checked_add(per_device)
                .is_none_or(|stripe_end| stripe_end > size)
            {
                return Err(invalid(crate::n_!("a Btrfs chunk lies outside the volume")));
            }
        }
        let at = self.chunks.partition_point(|chunk| chunk.logical < logical);
        if self
            .chunks
            .get(at)
            .is_some_and(|chunk| chunk.logical == logical)
        {
            return Ok(());
        }
        let overlaps_before = at > 0 && {
            let before = &self.chunks[at - 1];
            before.logical + before.length > logical
        };
        let overlaps_after = self.chunks.get(at).is_some_and(|after| after.logical < end);
        if overlaps_before || overlaps_after {
            return Err(invalid(crate::n_!("Btrfs chunks overlap")));
        }
        if self.chunks.len() >= MAX_CHUNKS || self.stripes + used > MAX_TOTAL_STRIPES {
            return Err(invalid(crate::n_!(
                "the Btrfs file system has too many chunks"
            )));
        }
        self.stripes += used;
        self.chunks.insert(
            at,
            Chunk {
                logical,
                length: item.length,
                profile,
                stripe_len: item.stripe_len,
                stripes: stripes.into(),
            },
        );
        Ok(())
    }

    /// The chunk that holds the `len` bytes at `logical`.
    fn chunk(&self, logical: u64, len: u64) -> Result<&Chunk, DiskError> {
        let at = self
            .chunks
            .partition_point(|chunk| chunk.logical <= logical);
        at.checked_sub(1)
            .map(|at| &self.chunks[at])
            .filter(|chunk| {
                let inside = logical - chunk.logical;
                inside
                    .checked_add(len)
                    .is_some_and(|end| end <= chunk.length)
            })
            .ok_or(invalid(crate::n_!(
                "a Btrfs address lies outside its chunks"
            )))
    }

    /// Checks that the `len` bytes at `logical` lie in one chunk.
    pub fn contains(&self, logical: u64, len: u64) -> Result<(), DiskError> {
        self.chunk(logical, len).map(|_| ())
    }

    /// Where the first piece of the `len` bytes (at least one) at `logical`
    /// lies: the bytes up to the end of its stripe unit (RAID0, RAID10) or
    /// all of them, on every copy. The range must lie in one chunk.
    pub fn map(&self, logical: u64, len: u64) -> Result<Mapping, DiskError> {
        let len = len.max(1);
        let chunk = self.chunk(logical, len)?;
        let inside = logical - chunk.logical;
        // Inside the chunk, whose stripes lie inside their devices (checked
        // when it was added, for the devices present).
        Ok(match chunk.profile {
            Profile::Single | Profile::Dup | Profile::Mirrored => Mapping {
                len,
                copies: chunk
                    .stripes
                    .iter()
                    .map(|&(devid, offset)| (devid, offset + inside))
                    .collect(),
                parity: None,
            },
            Profile::Parity { parity } => {
                let count = chunk.stripes.len();
                // At least 1 (checked when added).
                let data = count - parity;
                let unit = inside / chunk.stripe_len;
                let within = inside % chunk.stripe_len;
                let row = unit / data as u64;
                // Both below the stripe count, so inside the stripes.
                let target = usize::try_from(unit % data as u64).unwrap_or(0);
                let turn = usize::try_from(row % count as u64).unwrap_or(0);
                // Inside the stripe (the chunk's bytes on each stripe).
                let at = row * chunk.stripe_len + within;
                let place = |index: usize| {
                    let (devid, offset) = chunk.stripes[(turn + index) % count];
                    (devid, offset + at)
                };
                let row = Parity {
                    data: (0..data).map(place).collect(),
                    target,
                    p: place(data),
                    q: (parity == 2).then(|| place(data + 1)),
                };
                Mapping {
                    len: len.min(chunk.stripe_len - within).min(MAX_PARITY_PIECE),
                    copies: vec![row.data[target]],
                    parity: Some(row),
                }
            }
            Profile::Raid0 | Profile::Raid10 => {
                let width = if chunk.profile == Profile::Raid10 {
                    2
                } else {
                    1
                };
                // At least 1 group of `width` stripes (checked when added).
                let groups = (chunk.stripes.len() / width) as u64;
                let unit = inside / chunk.stripe_len;
                let within = inside % chunk.stripe_len;
                // Below the number of groups, so inside the stripes.
                let first = usize::try_from(unit % groups).unwrap_or(0) * width;
                let at = (unit / groups) * chunk.stripe_len + within;
                Mapping {
                    len: len.min(chunk.stripe_len - within),
                    copies: chunk.stripes[first..first + width]
                        .iter()
                        .map(|&(devid, offset)| (devid, offset + at))
                        .collect(),
                    parity: None,
                }
            }
        })
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.chunks.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(length: u64, kind: u64, stripes: &[(u64, u64)]) -> ChunkItem {
        ChunkItem {
            length,
            stripe_len: 0x1_0000,
            kind,
            sub_stripes: if kind & RAID10 != 0 { 2 } else { 1 },
            stripes: stripes.to_vec(),
        }
    }

    /// Devices 1 to 4 of 8 MiB; device 5 is missing; others are not of the
    /// file system.
    #[allow(clippy::unnecessary_wraps)]
    fn devices(devid: u64) -> Result<DeviceSize, DiskError> {
        match devid {
            1..=4 => Ok(DeviceSize::Known(8 << 20)),
            5 => Ok(DeviceSize::Missing),
            _ => Err(invalid(crate::n_!("a Btrfs chunk lies on another device"))),
        }
    }

    fn map(chunks: &ChunkMap, logical: u64, len: u64) -> (u64, Vec<(u64, u64)>) {
        let mapping = chunks.map(logical, len).unwrap();
        (mapping.len, mapping.copies)
    }

    #[test]
    fn single_and_dup_chunks_map() {
        let mut chunks = ChunkMap::new(4096);
        chunks
            .insert(1 << 20, &item(1 << 20, 2, &[(1, 0)]), &devices)
            .unwrap();
        chunks
            .insert(
                4 << 20,
                &item(1 << 20, 4 | DUP, &[(1, 2 << 20), (1, 3 << 20)]),
                &devices,
            )
            .unwrap();
        // The chunk tree repeats the bootstrap chunks.
        chunks
            .insert(1 << 20, &item(1 << 20, 2, &[(1, 0)]), &devices)
            .unwrap();
        assert_eq!(chunks.len(), 2);
        assert_eq!(map(&chunks, (1 << 20) + 4096, 10), (10, vec![(1, 4096)]));
        assert_eq!(
            map(&chunks, (4 << 20) + 4096, 1),
            (1, vec![(1, (2 << 20) + 4096), (1, (3 << 20) + 4096)])
        );
        assert!(chunks.map((2 << 20) - 1, 2).is_err());
        assert!(chunks.map(0, 1).is_err());
        assert!(chunks.map(u64::MAX, 1).is_err());
        assert!(chunks.contains(1 << 20, 1 << 20).is_ok());
        assert!(chunks.contains(1 << 20, (1 << 20) + 1).is_err());
        // Overlaps, other devices, outside the device, unaligned, empty.
        let mut copy = chunks.clone();
        for (logical, bad) in [
            ((1 << 20) + 4096, item(4096, 1, &[(1, 0)])),
            (0, item((1 << 20) + 4096, 1, &[(1, 0)])),
            (6 << 20, item(4096, 1, &[(9, 0)])),
            (6 << 20, item(4096, 1, &[(1, 8 << 20)])),
            (6 << 20, item(0, 1, &[(1, 0)])),
            (6 << 20, item(100, 1, &[(1, 0)])),
            ((6 << 20) + 1, item(4096, 1, &[(1, 0)])),
            (u64::MAX - 4095, item(8192, 1, &[(1, 0)])),
            (6 << 20, item(4096, 4 | DUP, &[(1, 0)])),
            (6 << 20, item(4096, 1, &[])),
        ] {
            assert!(copy.insert(logical, &bad, &devices).is_err(), "{bad:?}");
        }
        assert_eq!(copy, chunks);
    }

    #[test]
    fn mirrored_chunks_give_every_copy() {
        let mut chunks = ChunkMap::new(4096);
        for (logical, kind, stripes) in [
            (1_u64 << 20, RAID1, vec![(1, 0), (2, 1 << 20)]),
            (2 << 20, RAID1C3, vec![(3, 0), (1, 1 << 20), (2, 0)]),
            (
                4 << 20,
                RAID1C4,
                vec![(4, 0), (3, 1 << 20), (2, 2 << 20), (5, 0)],
            ),
        ] {
            chunks
                .insert(logical, &item(1 << 20, 1 | kind, &stripes), &devices)
                .unwrap();
        }
        assert_eq!(
            map(&chunks, (1 << 20) + 5, 1 << 19),
            (1 << 19, vec![(1, 5), (2, (1 << 20) + 5)])
        );
        assert_eq!(map(&chunks, 2 << 20, 3).1, [(3, 0), (1, 1 << 20), (2, 0)]);
        // A missing device keeps its place: the reader skips it.
        assert_eq!(
            map(&chunks, (4 << 20) + 7, 1).1,
            [(4, 7), (3, (1 << 20) + 7), (2, (2 << 20) + 7), (5, 7)]
        );
    }

    #[test]
    fn striped_chunks_map_stripe_units_round_robin() {
        let unit = 0x1_0000;
        let mut chunks = ChunkMap::new(4096);
        // RAID0 over 3 devices: 6 units, 2 on each device.
        chunks
            .insert(
                1 << 20,
                &item(6 * unit, 1 | RAID0, &[(1, 0), (2, unit), (3, 2 * unit)]),
                &devices,
            )
            .unwrap();
        // RAID10 over 4 devices: pairs (1, 2) and (3, 4).
        chunks
            .insert(
                4 << 20,
                &item(
                    4 * unit,
                    1 | RAID10,
                    &[(1, 1 << 20), (2, 1 << 20), (3, 0), (4, 0)],
                ),
                &devices,
            )
            .unwrap();
        let round_robin = 1 << 20;
        assert_eq!(
            map(&chunks, round_robin + 10, 2 * unit),
            (unit - 10, vec![(1, 10)])
        );
        assert_eq!(map(&chunks, round_robin + unit, 5), (5, vec![(2, unit)]));
        assert_eq!(
            map(&chunks, round_robin + 2 * unit + 3, unit),
            (unit - 3, vec![(3, 2 * unit + 3)])
        );
        assert_eq!(
            map(&chunks, round_robin + 3 * unit, 1),
            (1, vec![(1, unit)])
        );
        assert_eq!(
            map(&chunks, round_robin + 5 * unit + 1, 4),
            (4, vec![(3, 3 * unit + 1)])
        );
        let pairs = 4 << 20;
        assert_eq!(
            map(&chunks, pairs, 2 * unit),
            (unit, vec![(1, 1 << 20), (2, 1 << 20)])
        );
        assert_eq!(map(&chunks, pairs + unit + 9, 1).1, [(3, 9), (4, 9)]);
        assert_eq!(
            map(&chunks, pairs + 2 * unit, 1).1,
            [(1, (1 << 20) + unit), (2, (1 << 20) + unit)]
        );
        assert_eq!(map(&chunks, pairs + 3 * unit, 1).1, [(3, unit), (4, unit)]);
    }

    #[test]
    fn parity_chunks_rotate_data_p_and_q_over_rows() {
        let unit = 0x1_0000;
        let mut chunks = ChunkMap::new(4096);
        // RAID5 over 3 devices: rows of 2 data units and P.
        chunks
            .insert(
                1 << 20,
                &item(8 * unit, 1 | RAID5, &[(1, 0), (2, unit), (3, 2 * unit)]),
                &devices,
            )
            .unwrap();
        // RAID6 over 4 devices: rows of 2 data units, P and Q.
        chunks
            .insert(
                4 << 20,
                &item(8 * unit, 1 | RAID6, &[(1, 1 << 20), (2, 0), (3, 0), (5, 0)]),
                &devices,
            )
            .unwrap();
        let raid5 = |n: u64, within: u64| chunks.map((1 << 20) + n * unit + within, 2 * unit);
        // Row 0: D0 on stripe 0, D1 on 1, P on 2.
        let first = raid5(0, 10).unwrap();
        assert_eq!(first.len, unit - 10);
        assert_eq!(first.copies, [(1, 10)]);
        assert_eq!(first.attempts(), 2);
        assert_eq!(
            first.parity,
            Some(Parity {
                data: vec![(1, 10), (2, unit + 10)],
                target: 0,
                p: (3, 2 * unit + 10),
                q: None,
            })
        );
        // Row 1 turns by one stripe: D0 on stripe 1, D1 on 2, P on 0.
        let row1 = raid5(3, 5).unwrap();
        assert_eq!(row1.copies, [(3, 3 * unit + 5)]);
        let parity = row1.parity.unwrap();
        assert_eq!(parity.target, 1);
        assert_eq!(parity.data, [(2, 2 * unit + 5), (3, 3 * unit + 5)]);
        assert_eq!(parity.p, (1, unit + 5));
        // Row 3 turns back to row 0's places.
        let row3 = raid5(6, 0).unwrap().parity.unwrap();
        assert_eq!(row3.data, [(1, 3 * unit), (2, 4 * unit)]);
        assert_eq!(row3.p, (3, 5 * unit));
        let raid6 = |n: u64| chunks.map((4 << 20) + n * unit, 1).unwrap();
        // Row 0: D0, D1, P, Q on stripes 0 to 3; row 1 from stripe 1.
        let row0 = raid6(1);
        assert_eq!(row0.attempts(), 3);
        assert_eq!(
            row0.parity,
            Some(Parity {
                data: vec![(1, 1 << 20), (2, 0)],
                target: 1,
                p: (3, 0),
                q: Some((5, 0)),
            })
        );
        let row1 = raid6(2).parity.unwrap();
        assert_eq!(row1.data, [(2, unit), (3, unit)]);
        assert_eq!((row1.p, row1.q), ((5, unit), Some((1, (1 << 20) + unit))));
        let row3 = raid6(7).parity.unwrap();
        assert_eq!(row3.target, 1);
        assert_eq!(row3.data, [(5, 3 * unit), (1, (1 << 20) + 3 * unit)]);
        assert_eq!((row3.p, row3.q), ((2, 3 * unit), Some((3, 3 * unit))));
        // Pieces are at most MAX_PARITY_PIECE long.
        let mut wide = ChunkMap::new(4096);
        let mut big = item(8 << 20, 1 | RAID5, &[(1, 0), (2, 0)]);
        big.stripe_len = 1 << 20;
        wide.insert(1 << 20, &big, &devices).unwrap();
        assert_eq!(wide.map(1 << 20, 1 << 20).unwrap().len, MAX_PARITY_PIECE);
        // Too few stripes, a shared device, a stripe outside its device.
        for bad in [
            item(unit, 1 | RAID5, &[(1, 0)]),
            item(unit, 1 | RAID6, &[(1, 0), (2, 0)]),
            item(unit, 1 | RAID5, &[(1, 0), (1, unit)]),
            item(
                2 * unit,
                1 | RAID6,
                &[(1, 0), (2, 0), (3, 0), (4, (8 << 20) - unit / 2)],
            ),
            item(unit, 1 | RAID5 | RAID6, &[(1, 0), (2, 0), (3, 0)]),
        ] {
            assert!(wide.insert(64 << 20, &bad, &devices).is_err(), "{bad:?}");
        }
        // Missing devices: their stripes must still end inside a u64.
        let mut far = item(2 * unit, 1 | RAID5, &[(1, 0), (5, u64::MAX - unit)]);
        assert!(wide.insert(64 << 20, &far, &devices).is_err());
        far.stripes[1].1 = u64::MAX - 2 * unit;
        wide.insert(64 << 20, &far, &devices).unwrap();
    }

    #[test]
    fn inconsistent_stripes_are_refused() {
        let unit = 0x1_0000;
        let mut chunks = ChunkMap::new(4096);
        let mut bad = vec![
            // RAID1 with three stripes, RAID1C3 with two.
            item(unit, 1 | RAID1, &[(1, 0), (2, 0), (3, 0)]),
            item(unit, 1 | RAID1C3, &[(1, 0), (2, 0)]),
            // Copies on one device.
            item(unit, 1 | RAID1, &[(1, 0), (1, unit)]),
            item(unit, 1 | RAID0, &[(2, 0), (2, unit)]),
            item(2 * unit, 1 | RAID10, &[(1, 0), (2, 0), (3, 0), (1, unit)]),
            // RAID10 with an odd stripe count.
            item(unit, 1 | RAID10, &[(1, 0), (2, 0), (3, 0)]),
            // Two profiles.
            item(unit, 1 | RAID1 | RAID0, &[(1, 0), (2, 0)]),
            // A stripe outside its device.
            item(unit, 1 | RAID1, &[(1, 0), (2, 8 << 20)]),
            item(8 * unit, 1 | RAID0, &[(1, 0), (2, (8 << 20) - 3 * unit)]),
        ];
        let mut sub = item(2 * unit, 1 | RAID10, &[(1, 0), (2, 0), (3, 0), (4, 0)]);
        sub.sub_stripes = 1;
        bad.push(sub);
        for stripe_len in [0, 1000, 2048, 2 << 20] {
            let mut odd = item(2 * unit, 1 | RAID0, &[(1, 0), (2, 0)]);
            odd.stripe_len = stripe_len;
            bad.push(odd);
        }
        for bad in bad {
            assert!(chunks.insert(1 << 20, &bad, &devices).is_err(), "{bad:?}");
        }
        assert_eq!(chunks.len(), 0);
        // The stripe size of mirrored chunks is not used.
        let mut mirrored = item(unit, 1 | RAID1, &[(1, 0), (2, 0)]);
        mirrored.stripe_len = 0;
        chunks.insert(1 << 20, &mirrored, &devices).unwrap();
    }

    #[test]
    fn stripe_counts_are_bounded() {
        let stripes: Vec<(u64, u64)> = (1..=(MAX_STRIPES as u64 + 1))
            .map(|devid| (devid, 0))
            .collect();
        let many = |count: usize| item(count as u64 * 0x1_0000, 1 | RAID0, &stripes[..count]);
        let any_device = |_| Ok(DeviceSize::Missing);
        let mut chunks = ChunkMap::new(4096);
        chunks
            .insert(1 << 30, &many(MAX_STRIPES), &any_device)
            .unwrap();
        let error = chunks.insert(1 << 40, &many(MAX_STRIPES + 1), &any_device);
        assert!(
            matches!(&error, Err(DiskError::Invalid(reason)) if reason.contains("too many stripes")),
            "{error:?}"
        );
        // Every chunk's stripes count against one budget.
        let mut chunks = ChunkMap::new(4096);
        let mut added: u64 = 0;
        let error = loop {
            let logical = (added + 1) << 30;
            match chunks.insert(logical, &many(MAX_STRIPES), &any_device) {
                Ok(()) => added += 1,
                Err(error) => break error,
            }
        };
        assert_eq!(added, (MAX_TOTAL_STRIPES / MAX_STRIPES) as u64);
        assert!(matches!(error, DiskError::Invalid(reason) if reason.contains("too many chunks")));
    }
}
