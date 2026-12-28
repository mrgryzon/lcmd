//! RAID and mirror segments (the kernel's `dm-raid` and `dm-mirror` targets,
//! Linux md's RAID layouts): read-only.
//!
//! - **dm-raid superblock** (`drivers/md/dm-raid.c`, packed little-endian,
//!   at the start of each leg's `_rmeta` volume): magic `DmRd`
//!   (`0x64526D44`), compat features (bit 0: the v1.9.0 fields), the number
//!   of devices, this leg's position, the event counter, a bitmap of failed
//!   legs, this leg's recovery offset (all ones: in sync), the level, the md
//!   layout, the chunk size in sectors, flags (bit 0: a reshape is running),
//!   and with v1.9.0 the leg's data offset. A leg is read only when it is
//!   present, not marked `REBUILD` in the metadata, and, when any leg has a
//!   valid superblock, its own superblock is valid, has the newest event
//!   count, is not failed in the newest superblock and is fully recovered. A
//!   superblock that disagrees with the metadata (devices, level, layout,
//!   chunk size) refuses the volume.
//! - **raid1**: the first leg that can be read; the next one when a read
//!   fails. **raid0**: chunks round-robin over the legs. **raid10**: md's
//!   "near" layout, each chunk on `copies` consecutive legs; a copy that
//!   cannot be read is read from the next.
//! - **raid4/5/6**: data and parity chunks in md's layout of the variant
//!   (`drivers/md/raid5.c`, `raid5_compute_sector`); a chunk on a missing or
//!   failing leg is reconstructed from the row: XOR parity P, and for raid6
//!   the Reed–Solomon syndrome Q over GF(2^8) with the polynomial `0x11d`
//!   and generator 2, the data legs weighted in md's syndrome order (from
//!   the leg after Q; by leg number for the rotating "DDF" layouts). One leg
//!   may be missing (two for raid6).
//! - **mirror**: the first leg (the one the kernel synchronises the others
//!   from); another leg only for regions its disk log (`_mlog`: magic
//!   `MiRr`, the number of regions, a bitmap of in-sync regions after 1 KiB)
//!   marks in sync, or for any region when there is no log.
use std::io;
use std::sync::Arc;

use super::super::diagnosis::{Category, Item, Refusal};
use super::super::le32;
use super::super::le64;
use super::super::parity::{Block, rebuild};
use super::compose::{Builder, Fail, Io, Node, bad_map, damaged_fail};
use super::segment::{ParityLayout, RaidLeg, RaidLevel};
use crate::i18n::gettext;

/// The magic of a dm-raid superblock (`DmRd`).
const RAID_MAGIC: u32 = 0x6452_6D44;
/// Compat feature: the superblock has the v1.9.0 fields.
const V190: u32 = 1;
/// Superblock flag (v1.9.0): a reshape is running.
const RESHAPE_ACTIVE: u32 = 1;
/// The magic of a dm-mirror disk log (`MiRr`).
const MIRROR_MAGIC: u32 = 0x4D69_5272;
/// Where the in-sync bitmap of a disk log starts.
const LOG_BITS_AT: u64 = 1024;
/// Most bytes of a disk log's bitmap read (8 million regions).
const MAX_LOG_BYTES: u64 = 1 << 20;
/// Most bytes of a row reconstructed at once.
const MAX_RUN: usize = 64 * 1024;

/// A dm-raid superblock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Superblock {
    pub devices: u32,
    pub position: u32,
    pub events: u64,
    pub failed: u64,
    pub recovery: u64,
    pub level: u32,
    pub layout: u32,
    pub stripe_sectors: u32,
    pub flags: u32,
    /// Bytes before the data of the leg (v1.9.0; else 0).
    pub data_offset: u64,
}

impl Superblock {
    /// The superblock in `bytes` (the first sector of an `_rmeta` volume),
    /// or `None` when there is none.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 512 || le32(bytes, 0) != RAID_MAGIC {
            return None;
        }
        let v190 = le32(bytes, 4) & V190 != 0;
        Some(Self {
            devices: le32(bytes, 8),
            position: le32(bytes, 12),
            events: le64(bytes, 16),
            failed: le64(bytes, 24),
            recovery: le64(bytes, 32),
            level: le32(bytes, 48),
            layout: le32(bytes, 52),
            stripe_sectors: le32(bytes, 56),
            flags: if v190 { le32(bytes, 60) } else { 0 },
            data_offset: if v190 {
                le64(bytes, 96).checked_mul(512)?
            } else {
                0
            },
        })
    }
}

/// A leg that is read: its data volume and where its data starts there.
#[derive(Debug)]
struct Leg {
    node: Arc<Node>,
    offset: u64,
}

impl Leg {
    fn read(&self, io: &mut Io<'_>, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.node.read(
            io,
            self.offset.checked_add(offset).ok_or_else(bad_map)?,
            buffer,
        )
    }
}

/// A RAID segment.
#[derive(Debug)]
pub struct Raid {
    level: RaidLevel,
    stripe_bytes: u64,
    /// The legs in order; `None`: missing, failed or out of sync.
    legs: Vec<Option<Leg>>,
}

/// The refusal of a RAID volume that is damaged in another way than its
/// metadata.
fn raid_refusal(message: String) -> Fail {
    Fail::Refused(Refusal {
        category: Category::Damaged,
        message,
        items: Vec::new(),
        facts: Vec::new(),
    })
}

impl Raid {
    /// The segment of `len` bytes over `legs`, its superblocks read and
    /// checked.
    pub fn build(
        builder: &mut Builder<'_>,
        (level, legs, stripe_bytes): (RaidLevel, &[RaidLeg], u64),
        len: u64,
        depth: usize,
    ) -> Result<Self, Fail> {
        let count = legs.len() as u64;
        if count == 0 {
            return Err(damaged_fail());
        }
        let leg_len = match level {
            RaidLevel::Raid1 => Some(len),
            RaidLevel::Raid0 => len.is_multiple_of(count).then(|| len / count),
            RaidLevel::Raid10 { copies } => len
                .checked_mul(copies)
                .filter(|total| total.is_multiple_of(count))
                .map(|total| total / count),
            RaidLevel::Parity { parity, .. } => {
                let data = count.saturating_sub(parity as u64);
                (data > 0 && len.is_multiple_of(data)).then(|| len / data)
            }
        }
        .ok_or_else(damaged_fail)?;
        if level != RaidLevel::Raid1
            && (stripe_bytes == 0
                || !leg_len.is_multiple_of(stripe_bytes)
                || !len.is_multiple_of(stripe_bytes))
        {
            return Err(damaged_fail());
        }
        let mut missing = Vec::new();
        let mut images = Vec::with_capacity(legs.len());
        let mut supers = Vec::with_capacity(legs.len());
        for leg in legs {
            let image = match builder.volume(leg.image, depth + 1) {
                Ok(node) => Some((node, builder.size(leg.image)?)),
                Err(Fail::Missing(members)) => {
                    missing.extend(members);
                    None
                }
                Err(other) => return Err(other),
            };
            let superblock = match leg.meta {
                Some(meta) => match builder.volume(meta, depth + 1) {
                    Ok(node) => {
                        let mut sector = [0; 512];
                        let read = builder.size(meta)? >= 512
                            && node.read(&mut builder.io(), 0, &mut sector).is_ok();
                        read.then(|| Superblock::parse(&sector)).flatten()
                    }
                    Err(Fail::Missing(members)) => {
                        missing.extend(members);
                        None
                    }
                    Err(other) => return Err(other),
                },
                None => None,
            };
            images.push(image);
            supers.push(superblock);
        }
        // The newest superblock speaks for the array.
        let newest = supers
            .iter()
            .flatten()
            .max_by_key(|superblock| superblock.events)
            .copied();
        if let Some(newest) = newest {
            let geometry = u64::from(newest.devices) == count
                && newest.level == level.md_level()
                && match level {
                    RaidLevel::Raid1 => true,
                    RaidLevel::Raid0 => u64::from(newest.stripe_sectors) * 512 == stripe_bytes,
                    RaidLevel::Raid10 { copies } => {
                        u64::from(newest.stripe_sectors) * 512 == stripe_bytes
                            && u64::from(newest.layout & 0xFF) == copies
                    }
                    RaidLevel::Parity { layout, .. } => {
                        u64::from(newest.stripe_sectors) * 512 == stripe_bytes
                            && newest.layout == layout.md_number()
                    }
                };
            if !geometry {
                return Err(raid_refusal(gettext(
                    "the RAID superblocks of this logical volume do not match its LVM2 metadata",
                )));
            }
            if newest.flags & RESHAPE_ACTIVE != 0 {
                return Err(Fail::Refused(Refusal::features(
                    gettext("this RAID logical volume is being reshaped, which is not supported"),
                    vec![Item::named("RAID reshape")],
                )));
            }
        }
        let mut read_legs = Vec::with_capacity(legs.len());
        for (index, ((leg, image), superblock)) in legs.iter().zip(images).zip(&supers).enumerate()
        {
            let Some((node, image_len)) = image else {
                read_legs.push(None);
                continue;
            };
            let in_sync = match (newest, superblock) {
                _ if leg.rebuild => false,
                (None, _) => true,
                (Some(_), None) => false,
                (Some(newest), Some(own)) => {
                    own.events == newest.events
                        && own.position as usize == index
                        && own.recovery == u64::MAX
                        && (index >= 64 || newest.failed & (1 << index) == 0)
                }
            };
            let offset = superblock.map_or(0, |own| own.data_offset);
            if offset
                .checked_add(leg_len)
                .is_none_or(|end| end > image_len)
            {
                return Err(damaged_fail());
            }
            read_legs.push(in_sync.then_some(Leg { node, offset }));
        }
        let absent = read_legs.iter().filter(|leg| leg.is_none()).count();
        let tolerated = match level {
            RaidLevel::Raid0 => 0,
            RaidLevel::Raid1 => read_legs.len() - 1,
            RaidLevel::Raid10 { copies } => usize::try_from(copies - 1).unwrap_or(0),
            RaidLevel::Parity { parity, .. } => parity,
        };
        if absent > tolerated {
            if !missing.is_empty() {
                missing.sort_unstable();
                missing.dedup();
                return Err(Fail::Missing(missing));
            }
            return Err(raid_refusal(gettext(
                "too many legs of this RAID logical volume are failed or out of sync",
            )));
        }
        Ok(Self {
            level,
            stripe_bytes,
            legs: read_legs,
        })
    }

    /// Fills `buffer` from `offset`.
    pub fn read(&self, io: &mut Io<'_>, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        if self.level == RaidLevel::Raid1 {
            return self.read_mirrored(io, offset, buffer);
        }
        let stripe = self.stripe_bytes;
        let mut done = 0;
        while done < buffer.len() {
            let at = offset.checked_add(done as u64).ok_or_else(bad_map)?;
            let chunk = at / stripe;
            let within = at % stripe;
            let run = usize::try_from(stripe - within)
                .unwrap_or(usize::MAX)
                .min(buffer.len() - done)
                .min(MAX_RUN);
            let part = &mut buffer[done..done + run];
            match self.level {
                RaidLevel::Raid0 => self.read_raid0(io, chunk, within, part)?,
                RaidLevel::Raid10 { copies } => {
                    self.read_raid10(io, copies, chunk, within, part)?;
                }
                RaidLevel::Parity { layout, parity } => {
                    self.read_parity(io, (layout, parity), chunk, within, part)?;
                }
                RaidLevel::Raid1 => return Err(bad_map()),
            }
            done += run;
        }
        Ok(())
    }

    /// raid1: the first leg that reads.
    fn read_mirrored(&self, io: &mut Io<'_>, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let mut last = None;
        for leg in self.legs.iter().flatten() {
            match leg.read(io, offset, buffer) {
                Ok(()) => return Ok(()),
                Err(error) => last = Some(error),
            }
        }
        Err(last.unwrap_or_else(no_leg))
    }

    fn leg(&self, index: usize) -> io::Result<&Leg> {
        self.legs
            .get(index)
            .and_then(Option::as_ref)
            .ok_or_else(no_leg)
    }

    fn read_raid0(
        &self,
        io: &mut Io<'_>,
        chunk: u64,
        within: u64,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        let count = self.legs.len() as u64;
        let leg = usize::try_from(chunk % count).map_err(|_| bad_map())?;
        let inside = row_offset(chunk / count, self.stripe_bytes, within)?;
        self.leg(leg)?.read(io, inside, buffer)
    }

    fn read_raid10(
        &self,
        io: &mut Io<'_>,
        copies: u64,
        chunk: u64,
        within: u64,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        let count = self.legs.len() as u64;
        let mut last = None;
        for copy in 0..copies {
            let place = chunk
                .checked_mul(copies)
                .and_then(|first| first.checked_add(copy))
                .ok_or_else(bad_map)?;
            let leg = usize::try_from(place % count).map_err(|_| bad_map())?;
            let Some(leg) = self.legs.get(leg).and_then(Option::as_ref) else {
                continue;
            };
            let inside = row_offset(place / count, self.stripe_bytes, within)?;
            match leg.read(io, inside, buffer) {
                Ok(()) => return Ok(()),
                Err(error) => last = Some(error),
            }
        }
        Err(last.unwrap_or_else(no_leg))
    }

    fn read_parity(
        &self,
        io: &mut Io<'_>,
        (layout, parity): (ParityLayout, usize),
        chunk: u64,
        within: u64,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        let count = self.legs.len();
        let data = count - parity;
        let row = chunk / data as u64;
        let index = usize::try_from(chunk % data as u64).map_err(|_| bad_map())?;
        let place = place(layout, parity, count, row).ok_or_else(bad_map)?;
        let inside = row_offset(row, self.stripe_bytes, within)?;
        let target = place.data[index];
        if let Some(leg) = self.legs.get(target).and_then(Option::as_ref)
            && leg.read(io, inside, buffer).is_ok()
        {
            return Ok(());
        }
        self.reconstruct(io, &place, target, inside, buffer)
    }

    /// Rebuilds the chunk part of leg `target` (`inside` its leg, as long as
    /// `buffer`) from the rest of its row.
    fn reconstruct(
        &self,
        io: &mut Io<'_>,
        place: &Place,
        target: usize,
        inside: u64,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        let len = buffer.len();
        let mut row: Vec<Option<Vec<u8>>> = Vec::with_capacity(self.legs.len());
        for (index, leg) in self.legs.iter().enumerate() {
            let bytes = match leg {
                Some(leg) if index != target => {
                    let mut bytes = vec![0; len];
                    leg.read(io, inside, &mut bytes).ok().map(|()| bytes)
                }
                _ => None,
            };
            row.push(bytes);
        }
        let blocks: Vec<Block<'_>> = place
            .data
            .iter()
            .map(|&leg| Block {
                weight: place.slots[leg],
                bytes: row[leg].as_deref(),
            })
            .collect();
        let p = row[place.p].as_deref();
        let q = place.q.and_then(|q| row[q].as_deref());
        let index = place.data.iter().position(|&leg| leg == target);
        if index.is_some_and(|index| rebuild(&blocks, p, q, index, buffer)) {
            return Ok(());
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            gettext("a chunk of this RAID logical volume cannot be read or reconstructed"),
        ))
    }
}

fn no_leg() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        gettext("no leg of this RAID logical volume can be read here"),
    )
}

/// Byte `within` of chunk row `row` in a leg.
fn row_offset(row: u64, stripe: u64, within: u64) -> io::Result<u64> {
    row.checked_mul(stripe)
        .and_then(|start| start.checked_add(within))
        .ok_or_else(bad_map)
}

/// Where the chunks of one row lie: the leg of each data chunk (by its index
/// in the row), P, Q (raid6) and the syndrome weight of each leg.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub data: Vec<usize>,
    pub p: usize,
    pub q: Option<usize>,
    /// The power of 2 each leg's data is weighted with in Q.
    pub slots: Vec<usize>,
}

/// The place of the chunks of row `row` of a RAID 4/5/6 segment with `count`
/// legs in `layout` (`raid5_compute_sector` of Linux md for every data
/// index); `None` for a layout the level does not have.
pub fn place(layout: ParityLayout, parity: usize, count: usize, row: u64) -> Option<Place> {
    use ParityLayout as L;
    let data_count = count.checked_sub(parity).filter(|data| *data > 0)?;
    let turn = |modulus: usize| usize::try_from(row % modulus as u64).ok();
    let mut data = Vec::with_capacity(data_count);
    let (p, q, ddf) = if parity == 1 {
        let s = turn(count)?;
        let p = match layout {
            L::LeftAsymmetric | L::LeftSymmetric => data_count - s,
            L::RightAsymmetric | L::RightSymmetric => s,
            L::Parity0 => 0,
            L::ParityN => data_count,
            _ => return None,
        };
        for index in 0..data_count {
            data.push(match layout {
                L::LeftSymmetric | L::RightSymmetric => (p + 1 + index) % count,
                L::Parity0 => index + 1,
                L::ParityN => index,
                _ if index >= p => index + 1,
                _ => index,
            });
        }
        (p, None, false)
    } else {
        let (p, q) = match layout {
            L::RotatingZeroRestart => {
                let p = turn(count)?;
                (p, if p == count - 1 { 0 } else { p + 1 })
            }
            L::RotatingNRestart => {
                let s = usize::try_from((row % count as u64 + 1) % count as u64).ok()?;
                let p = count - 1 - s;
                (p, if p == count - 1 { 0 } else { p + 1 })
            }
            L::RotatingNContinue => {
                let p = count - 1 - turn(count)?;
                (p, (p + count - 1) % count)
            }
            L::ParityN => (data_count, data_count + 1),
            L::LeftAsymmetric6 | L::LeftSymmetric6 => (data_count - turn(count - 1)?, count - 1),
            L::RightAsymmetric6 | L::RightSymmetric6 => (turn(count - 1)?, count - 1),
            _ => return None,
        };
        for index in 0..data_count {
            data.push(match layout {
                L::RotatingZeroRestart | L::RotatingNRestart => {
                    if p == count - 1 {
                        index + 1
                    } else if index >= p {
                        index + 2
                    } else {
                        index
                    }
                }
                L::RotatingNContinue => (p + 1 + index) % count,
                L::ParityN => index,
                L::LeftSymmetric6 | L::RightSymmetric6 => (p + 1 + index) % (count - 1),
                _ if index >= p => index + 1,
                _ => index,
            });
        }
        let ddf = matches!(
            layout,
            L::RotatingZeroRestart | L::RotatingNRestart | L::RotatingNContinue
        );
        (p, Some(q), ddf)
    };
    let mut slots = vec![0; count];
    if ddf {
        for (leg, slot) in slots.iter_mut().enumerate() {
            *slot = leg;
        }
    } else {
        // From the leg after Q (after P without Q), in leg order.
        let first = (q.unwrap_or(p) + 1) % count;
        let mut slot = 0;
        for step in 0..count {
            let leg = (first + step) % count;
            if leg != p && Some(leg) != q {
                slots[leg] = slot;
                slot += 1;
            }
        }
    }
    Some(Place { data, p, q, slots })
}

/// A mirror segment.
#[derive(Debug)]
pub struct Mirror {
    legs: Vec<Option<Arc<Node>>>,
    region_bytes: u64,
    /// The in-sync bitmap of the disk log, if there is one that is valid.
    in_sync: Option<Vec<u8>>,
}

impl Mirror {
    /// The mirror of `len` bytes over `legs` (volumes and their first
    /// extents), with its log.
    pub fn build(
        builder: &mut Builder<'_>,
        (legs, log, region_bytes): (&[(usize, u64)], Option<usize>, u64),
        len: u64,
        depth: usize,
    ) -> Result<Self, Fail> {
        let extent = builder.layout().extent_bytes;
        let mut nodes = Vec::with_capacity(legs.len());
        let mut missing = Vec::new();
        for &(volume, first) in legs {
            let offset = first.checked_mul(extent).ok_or_else(damaged_fail)?;
            if offset
                .checked_add(len)
                .is_none_or(|end| end > builder.size(volume).unwrap_or(0))
            {
                return Err(damaged_fail());
            }
            match builder.volume(volume, depth + 1) {
                Ok(node) => nodes.push(Some(Arc::new(Node::Slice { node, offset }))),
                Err(Fail::Missing(members)) => {
                    missing.extend(members);
                    nodes.push(None);
                }
                Err(other) => return Err(other),
            }
        }
        if nodes.iter().all(Option::is_none) {
            missing.sort_unstable();
            missing.dedup();
            return Err(Fail::Missing(missing));
        }
        let regions = len.div_ceil(region_bytes.max(1));
        let in_sync = match log {
            Some(log) => match builder.volume(log, depth + 1) {
                Ok(node) => read_log(builder, &node, log, regions),
                Err(Fail::Missing(_)) => None,
                Err(other) => return Err(other),
            },
            None => None,
        };
        Ok(Self {
            legs: nodes,
            region_bytes: region_bytes.max(1),
            in_sync,
        })
    }

    /// Whether region `region` is in sync on every leg.
    fn region_in_sync(&self, region: u64) -> bool {
        match &self.in_sync {
            None => true,
            Some(bits) => usize::try_from(region / 8)
                .ok()
                .and_then(|byte| bits.get(byte))
                .is_some_and(|byte| byte & (1 << (region % 8)) != 0),
        }
    }

    pub fn read(&self, io: &mut Io<'_>, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < buffer.len() {
            let at = offset.checked_add(done as u64).ok_or_else(bad_map)?;
            let region = at / self.region_bytes;
            let run = usize::try_from(self.region_bytes - at % self.region_bytes)
                .unwrap_or(usize::MAX)
                .min(buffer.len() - done);
            let part = &mut buffer[done..done + run];
            let mut last = None;
            let mut read = false;
            for (index, leg) in self.legs.iter().enumerate() {
                let Some(leg) = leg else { continue };
                if index > 0 && !self.region_in_sync(region) {
                    continue;
                }
                match leg.read(io, at, part) {
                    Ok(()) => {
                        read = true;
                        break;
                    }
                    Err(error) => last = Some(error),
                }
            }
            if !read {
                return Err(last.unwrap_or_else(no_leg));
            }
            done += run;
        }
        Ok(())
    }
}

/// The in-sync bitmap of the disk log `node` (volume `log`) of a mirror of
/// `regions` regions, or `None` when it holds no valid log.
fn read_log(builder: &mut Builder<'_>, node: &Node, log: usize, regions: u64) -> Option<Vec<u8>> {
    let bytes = regions.div_ceil(8);
    let log_len = builder.size(log).ok()?;
    if bytes > MAX_LOG_BYTES || LOG_BITS_AT.checked_add(bytes)? > log_len {
        return None;
    }
    let mut header = [0; 16];
    node.read(&mut builder.io(), 0, &mut header).ok()?;
    if le32(&header, 0) != MIRROR_MAGIC || le64(&header, 8) != regions {
        return None;
    }
    let mut bits = vec![0; usize::try_from(bytes).ok()?];
    node.read(&mut builder.io(), LOG_BITS_AT, &mut bits).ok()?;
    Some(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// md's RAID5 layouts on 4 legs, rows 0 to 3 (`raid5_compute_sector`).
    #[test]
    fn raid5_layouts_place_parity_and_data_as_md() {
        use ParityLayout as L;
        let rows = |layout| -> Vec<(usize, Vec<usize>)> {
            (0..4)
                .map(|row| {
                    let place = place(layout, 1, 4, row).unwrap();
                    (place.p, place.data)
                })
                .collect()
        };
        assert_eq!(
            rows(L::LeftSymmetric),
            [
                (3, vec![0, 1, 2]),
                (2, vec![3, 0, 1]),
                (1, vec![2, 3, 0]),
                (0, vec![1, 2, 3])
            ]
        );
        assert_eq!(
            rows(L::LeftAsymmetric),
            [
                (3, vec![0, 1, 2]),
                (2, vec![0, 1, 3]),
                (1, vec![0, 2, 3]),
                (0, vec![1, 2, 3])
            ]
        );
        assert_eq!(
            rows(L::RightSymmetric),
            [
                (0, vec![1, 2, 3]),
                (1, vec![2, 3, 0]),
                (2, vec![3, 0, 1]),
                (3, vec![0, 1, 2])
            ]
        );
        assert_eq!(rows(L::RightAsymmetric)[1], (1, vec![0, 2, 3]));
        assert_eq!(rows(L::Parity0)[2], (0, vec![1, 2, 3]));
        assert_eq!(rows(L::ParityN)[2], (3, vec![0, 1, 2]));
        assert!(place(L::RotatingZeroRestart, 1, 4, 0).is_none());
    }

    #[test]
    fn raid6_layouts_place_p_q_and_syndrome_order_as_md() {
        use ParityLayout as L;
        // Zero restart: P rotates from leg 0, Q after it; DDF weights.
        let zr = place(L::RotatingZeroRestart, 2, 5, 0).unwrap();
        assert_eq!((zr.p, zr.q, zr.data.clone()), (0, Some(1), vec![2, 3, 4]));
        assert_eq!(zr.slots, [0, 1, 2, 3, 4]);
        let last = place(L::RotatingZeroRestart, 2, 5, 4).unwrap();
        assert_eq!((last.p, last.q, last.data), (4, Some(0), vec![1, 2, 3]));
        // N restart: the first row is D D D P Q.
        let nr = place(L::RotatingNRestart, 2, 5, 0).unwrap();
        assert_eq!((nr.p, nr.q, nr.data), (3, Some(4), vec![0, 1, 2]));
        // N continue: Q before P.
        let nc = place(L::RotatingNContinue, 2, 5, 0).unwrap();
        assert_eq!((nc.p, nc.q, nc.data), (4, Some(3), vec![0, 1, 2]));
        // Left symmetric with Q last: syndrome order from leg 0.
        let ls6 = place(L::LeftSymmetric6, 2, 5, 1).unwrap();
        assert_eq!(
            (ls6.p, ls6.q, ls6.data.clone()),
            (2, Some(4), vec![3, 0, 1])
        );
        assert_eq!((ls6.slots[0], ls6.slots[1], ls6.slots[3]), (0, 1, 2));
        let n6 = place(L::ParityN, 2, 4, 3).unwrap();
        assert_eq!((n6.p, n6.q, n6.data), (2, Some(3), vec![0, 1]));
    }

    #[test]
    fn superblocks_parse_and_ignore_other_bytes() {
        let mut sector = [0_u8; 512];
        sector[0..4].copy_from_slice(&RAID_MAGIC.to_le_bytes());
        sector[4..8].copy_from_slice(&V190.to_le_bytes());
        sector[8..12].copy_from_slice(&3_u32.to_le_bytes());
        sector[12..16].copy_from_slice(&2_u32.to_le_bytes());
        sector[16..24].copy_from_slice(&7_u64.to_le_bytes());
        sector[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
        sector[48..52].copy_from_slice(&5_u32.to_le_bytes());
        sector[52..56].copy_from_slice(&2_u32.to_le_bytes());
        sector[56..60].copy_from_slice(&16_u32.to_le_bytes());
        sector[96..104].copy_from_slice(&8_u64.to_le_bytes());
        let superblock = Superblock::parse(&sector).unwrap();
        assert_eq!(superblock.devices, 3);
        assert_eq!(superblock.position, 2);
        assert_eq!(superblock.events, 7);
        assert_eq!(superblock.level, 5);
        assert_eq!(superblock.layout, 2);
        assert_eq!(superblock.stripe_sectors, 16);
        assert_eq!(superblock.data_offset, 4096);
        // Without the v1.9.0 flag the extended fields are not read.
        sector[4] = 0;
        assert_eq!(Superblock::parse(&sector).unwrap().data_offset, 0);
        sector[0] = 0;
        assert_eq!(Superblock::parse(&sector), None);
        // A data offset that overflows bytes.
        sector[0..4].copy_from_slice(&RAID_MAGIC.to_le_bytes());
        sector[4] = 1;
        sector[96..104].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(Superblock::parse(&sector), None);
    }
}
