//! Old-style LVM snapshots (the kernel's `dm-snapshot` target with a
//! persistent exception store, `drivers/md/dm-snap-persistent.c`),
//! read-only.
//!
//! The COW store is made of chunks (the snapshot's `chunk_size`). Chunk 0 is
//! the header: magic `SnAp` (`0x70416e53`; 0: a new store without
//! exceptions), a valid flag (0: the snapshot overflowed and was dropped:
//! refused), version 1 and the chunk size in sectors. Metadata areas follow:
//! area `n` is chunk `1 + n × (E + 1)`, where E is the number of 16-byte
//! exceptions a chunk holds, followed by the E data chunks it describes.
//! Each exception is `{old chunk, new chunk}` (the origin chunk and its copy
//! in the store); a new chunk of 0 ends the table, and only a full area is
//! followed by the next. Every exception must point inside the origin and
//! at a data chunk of the store; at most [`MAX_EXCEPTIONS`] are read.
//!
//! The snapshot reads its chunks from the store where an exception exists,
//! the origin's chunk elsewhere.
use std::io;
use std::sync::Arc;

use super::super::diagnosis::{Category, Refusal};
use super::super::{le32, le64};
use super::compose::{Fail, Io, Node, bad_map, damaged_structure};
use crate::i18n::gettext;

/// The magic of a COW store header (`SnAp`).
pub const MAGIC: u32 = 0x7041_6e53;
/// Bytes of one exception.
pub const EXCEPTION: u64 = 16;
/// Most exceptions read (256 MiB of chunks of 64 bytes … 2 TiB of 512 KiB
/// chunks; 64 MiB of table in memory).
pub const MAX_EXCEPTIONS: usize = 1 << 22;
/// Largest chunk read (lvm2 allows 512 KiB).
pub const MAX_CHUNK: u64 = 512 * 1024;

/// Refused: a damaged COW store.
pub const DAMAGED: &str = crate::n_!("the snapshot's copy-on-write store is damaged");

/// An old-style snapshot.
#[derive(Debug)]
pub struct Snapshot {
    origin: Arc<Node>,
    cow: Arc<Node>,
    chunk_bytes: u64,
    /// `(origin chunk, store chunk)`, sorted by origin chunk.
    exceptions: Vec<(u64, u64)>,
}

fn read_err(error: io::Error) -> Fail {
    if error.kind() == io::ErrorKind::InvalidData {
        damaged_structure(DAMAGED)
    } else {
        Fail::from(super::super::DiskError::Io(error))
    }
}

impl Snapshot {
    /// The snapshot of `origin` (`origin_len` bytes) whose store is `cow`
    /// (`cow_len` bytes), in chunks of `chunk_bytes`: its exception table
    /// read.
    pub fn build(
        io: &mut Io<'_>,
        (origin, origin_len): (Arc<Node>, u64),
        (cow, cow_len): (Arc<Node>, u64),
        chunk_bytes: u64,
    ) -> Result<Self, Fail> {
        let damaged = || damaged_structure(DAMAGED);
        if !(512..=MAX_CHUNK).contains(&chunk_bytes) || cow_len < chunk_bytes {
            return Err(damaged());
        }
        let mut header = [0; 16];
        cow.read(io, 0, &mut header).map_err(read_err)?;
        let mut exceptions = Vec::new();
        match le32(&header, 0) {
            // Never written: nothing changed yet.
            0 => {}
            MAGIC => {
                if le32(&header, 4) == 0 {
                    return Err(Fail::Refused(Refusal {
                        category: Category::Damaged,
                        message: gettext(
                            "this snapshot is invalid: it ran out of space and was dropped",
                        ),
                        items: Vec::new(),
                        facts: Vec::new(),
                    }));
                }
                if le32(&header, 8) != 1 || u64::from(le32(&header, 12)) * 512 != chunk_bytes {
                    return Err(damaged());
                }
                exceptions = read_exceptions(io, &cow, (cow_len, origin_len), chunk_bytes)?;
            }
            _ => return Err(damaged()),
        }
        // Later exceptions of the same chunk replace earlier ones.
        exceptions.reverse();
        exceptions.sort_by_key(|(old, _)| *old);
        exceptions.dedup_by_key(|(old, _)| *old);
        Ok(Self {
            origin,
            cow,
            chunk_bytes,
            exceptions,
        })
    }

    pub fn read(&self, io: &mut Io<'_>, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < buffer.len() {
            let at = offset.checked_add(done as u64).ok_or_else(bad_map)?;
            let chunk = at / self.chunk_bytes;
            let within = at % self.chunk_bytes;
            let run = usize::try_from(self.chunk_bytes - within)
                .unwrap_or(usize::MAX)
                .min(buffer.len() - done);
            let part = &mut buffer[done..done + run];
            match self
                .exceptions
                .binary_search_by_key(&chunk, |(old, _)| *old)
            {
                Ok(index) => {
                    let inside = self.exceptions[index]
                        .1
                        .checked_mul(self.chunk_bytes)
                        .and_then(|start| start.checked_add(within))
                        .ok_or_else(bad_map)?;
                    self.cow.read(io, inside, part)?;
                }
                Err(_) => self.origin.read(io, at, part)?,
            }
            done += run;
        }
        Ok(())
    }
}

/// The exceptions of the store `cow` (`cow_len` bytes, over an origin of
/// `origin_len`), in the order of the table.
fn read_exceptions(
    io: &mut Io<'_>,
    cow: &Node,
    (cow_len, origin_len): (u64, u64),
    chunk_bytes: u64,
) -> Result<Vec<(u64, u64)>, Fail> {
    let damaged = || damaged_structure(DAMAGED);
    let per_area = chunk_bytes / EXCEPTION;
    let cow_chunks = cow_len / chunk_bytes;
    let origin_chunks = origin_len.div_ceil(chunk_bytes);
    let mut exceptions = Vec::new();
    let mut area = vec![0; usize::try_from(chunk_bytes).map_err(|_| damaged())?];
    let mut index = 0_u64;
    loop {
        let Some(location) = index
            .checked_mul(per_area + 1)
            .and_then(|start| start.checked_add(1))
            .filter(|location| *location < cow_chunks)
        else {
            // The store ends after a full area.
            return Ok(exceptions);
        };
        cow.read(io, location * chunk_bytes, &mut area)
            .map_err(read_err)?;
        for entry in area.as_chunks::<16>().0 {
            let old = le64(entry, 0);
            let new = le64(entry, 8);
            if new == 0 {
                return Ok(exceptions);
            }
            // A data chunk of the store (not the header or an area), inside
            // it, for a chunk of the origin.
            let is_area = (new - 1).is_multiple_of(per_area + 1);
            if new >= cow_chunks || is_area || old >= origin_chunks {
                return Err(damaged());
            }
            if exceptions.len() >= MAX_EXCEPTIONS {
                return Err(Fail::Refused(Refusal::features(
                    gettext("this snapshot has too many changed chunks to be read"),
                    Vec::new(),
                )));
            }
            exceptions.push((old, new));
        }
        index += 1;
    }
}
