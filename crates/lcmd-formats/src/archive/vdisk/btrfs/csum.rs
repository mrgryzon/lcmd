//! Data checksums: the checksum tree holds `EXTENT_CSUM` items keyed by the
//! logical address of the first sector they cover, each an array of one
//! checksum per sector. The log tree may hold more for data written after the
//! last commit ([`super::log`]). A file reader looks up the item that covers a
//! sector and keeps it (a run of sectors), or the gap up to the next item, so
//! reading a file in order looks up each item once. Sectors without a
//! checksum (data of `NODATASUM` inodes, written by tools that leave them
//! out) are read unverified.
use std::io::{Read, Seek};
use std::sync::Arc;

use super::super::{DiskError, invalid};
use super::checksum::CsumType;
use super::format::{EXTENT_CSUM, EXTENT_CSUM_OBJECTID, Key, TreeRoot};
use super::tree::{Item, TreeReader};

/// Checksums of the log tree: an item's address and its checksums.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogCsum {
    pub start: u64,
    pub sums: Arc<[u8]>,
}

/// The checksums of a run of sectors, or none (a gap).
enum Sums {
    None,
    Tree(Item),
    Log(Arc<[u8]>),
}

/// Sectors from `start` to `end` (logical addresses) and their checksums.
struct Run {
    start: u64,
    end: u64,
    sums: Sums,
}

/// Looks up and checks the checksums of data sectors.
pub struct Csums {
    /// The checksum tree, if the file system has one.
    root: Option<TreeRoot>,
    /// The checksums of the log tree, sorted by address.
    log: Arc<[LogCsum]>,
    kind: CsumType,
    sectorsize: u64,
    /// The run looked up last.
    run: Option<Run>,
}

impl Csums {
    pub fn new(
        root: Option<TreeRoot>,
        log: Arc<[LogCsum]>,
        kind: CsumType,
        sectorsize: u32,
    ) -> Self {
        Self {
            root,
            log,
            kind,
            sectorsize: u64::from(sectorsize),
            run: None,
        }
    }

    /// The end of the run of `count` bytes of checksums from `start`.
    fn run_end(&self, start: u64, count: usize) -> Result<u64, DiskError> {
        let size = self.kind.size();
        if count == 0 || !count.is_multiple_of(size) {
            return Err(invalid(crate::n_!("a Btrfs checksum item is damaged")));
        }
        (count / size)
            .try_into()
            .ok()
            .and_then(|sectors: u64| sectors.checked_mul(self.sectorsize))
            .and_then(|bytes| start.checked_add(bytes))
            .ok_or(invalid(crate::n_!("a Btrfs checksum item is damaged")))
    }

    /// The run that holds the sector at `logical`.
    fn find<R: Read + Seek>(
        &self,
        reader: &mut TreeReader<R>,
        logical: u64,
    ) -> Result<Run, DiskError> {
        let at = self.log.partition_point(|run| run.start <= logical);
        let next_logged = self.log.get(at).map_or(u64::MAX, |run| run.start);
        if let Some(found) = at.checked_sub(1).map(|at| &self.log[at]) {
            let end = self.run_end(found.start, found.sums.len())?;
            if logical < end {
                return Ok(Run {
                    start: found.start,
                    end: end.min(next_logged),
                    sums: Sums::Log(found.sums.clone()),
                });
            }
        }
        let Some(root) = self.root else {
            return Ok(Run {
                start: logical,
                end: next_logged,
                sums: Sums::None,
            });
        };
        let key = Key::new(EXTENT_CSUM_OBJECTID, EXTENT_CSUM, logical);
        if let Some(item) = reader.last_at_or_before(root, key)?
            && item.key.objectid == EXTENT_CSUM_OBJECTID
            && item.key.kind == EXTENT_CSUM
        {
            let end = self.run_end(item.key.offset, item.data().len())?;
            if logical < end {
                return Ok(Run {
                    start: item.key.offset,
                    end: end.min(next_logged),
                    sums: Sums::Tree(item),
                });
            }
        }
        // A gap up to the next item.
        let next = match logical.checked_add(1) {
            Some(after) => reader
                .first_of(root, Key::new(EXTENT_CSUM_OBJECTID, EXTENT_CSUM, after))?
                .map_or(u64::MAX, |item| item.key.offset),
            None => u64::MAX,
        };
        Ok(Run {
            start: logical,
            end: next.min(next_logged),
            sums: Sums::None,
        })
    }

    /// Whether the sector `data` (a whole sector) at `logical` matches its
    /// checksum; `true` when it has none.
    pub fn verify<R: Read + Seek>(
        &mut self,
        reader: &mut TreeReader<R>,
        logical: u64,
        data: &[u8],
    ) -> Result<bool, DiskError> {
        let cached = self
            .run
            .as_ref()
            .is_some_and(|run| run.start <= logical && logical < run.end);
        if !cached {
            self.run = Some(self.find(reader, logical)?);
        }
        let Some(run) = &self.run else {
            return Ok(true);
        };
        let sums = match &run.sums {
            Sums::None => return Ok(true),
            Sums::Tree(item) => item.data(),
            Sums::Log(sums) => sums,
        };
        let inside = logical - run.start;
        if !inside.is_multiple_of(self.sectorsize) {
            // Not on a sector of the item (a damaged tree): nothing to compare.
            return Ok(true);
        }
        let size = self.kind.size();
        let stored = usize::try_from(inside / self.sectorsize)
            .ok()
            .and_then(|index| index.checked_mul(size))
            .and_then(|at| sums.get(at..at + size));
        Ok(stored.is_none_or(|stored| self.kind.verify(stored, data)))
    }

    /// The first sector of `data` (read at `logical`; whole sectors from the
    /// first sector boundary are checked) that does not match its checksum.
    pub fn first_bad<R: Read + Seek>(
        &mut self,
        reader: &mut TreeReader<R>,
        logical: u64,
        data: &[u8],
    ) -> Result<Option<u64>, DiskError> {
        let sector = self.sectorsize;
        let skip = (sector - logical % sector) % sector;
        let Some(mut rest) = usize::try_from(skip).ok().and_then(|skip| data.get(skip..)) else {
            return Ok(None);
        };
        let mut at = logical.saturating_add(skip);
        // The sector size is at most 64 KiB.
        let size = usize::try_from(sector).unwrap_or(usize::MAX);
        while rest.len() >= size {
            if !self.verify(reader, at, &rest[..size])? {
                return Ok(Some(at));
            }
            rest = &rest[size..];
            at = at.saturating_add(sector);
        }
        Ok(None)
    }
}
