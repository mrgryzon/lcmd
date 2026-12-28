//! Reading file data: the file extent items of an inode in key (file offset)
//! order, one at a time, with the extents of the log tree on top
//! ([`super::log`]: a logged extent replaces what the committed ones hold in
//! its range). Inline data, uncompressed extents read from the volume
//! [`WINDOW`] bytes at a time, holes and preallocated ranges (zeros), and zlib,
//! LZO and zstd compressed extents (at most [`MAX_COMPRESSED`] bytes each,
//! decoded one at a time).
//!
//! Every data sector read from the volume (for compressed extents, the
//! compressed bytes on disk) is checked against its checksum ([`Csums`]),
//! unless the inode has `NODATASUM` or the sector has none. Bytes are read
//! piece by piece (a stripe unit of RAID0, RAID10, RAID5 and RAID6, else the
//! whole range) from the first copy of the piece that can be read and
//! matches its checksums (DUP, RAID1, RAID1C3, RAID1C4 and RAID10 have more
//! than one; a RAID5 or RAID6 piece is then rebuilt from its row's parity,
//! `raid56.rs`): a copy on a missing device, one that cannot be read and one
//! that does not match are skipped. When no copy is good the read fails with
//! the file's name and the offset of the damage, or the missing devices.
use std::io::{self, Read, Seek};
use std::sync::Arc;

use crate::i18n::{Fill, gettext};

use super::super::DiskError;
use super::csum::Csums;
use super::devices::{devid_list, missing_devids};
use super::format::{
    Compression, EXTENT_DATA, Extent, ExtentError, INODE_EXTREF, INODE_REF, InodeRef, Key, TreeRoot,
};
use super::log::LogExtent;
use super::tree::TreeReader;
use crate::archive::lzo;

/// Largest compressed extent, compressed and decompressed (Btrfs compresses
/// 128 KiB at a time).
pub const MAX_COMPRESSED: u64 = 128 * 1024;
/// Bytes of an uncompressed extent read (and checked) at a time.
const WINDOW: u64 = 128 * 1024;
/// Largest zstd window of Btrfs (128 KiB).
const ZSTD_WINDOW_LOG_MAX: u32 = 17;

fn damaged(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(reason))
}

fn disk_error(error: DiskError) -> io::Error {
    match error {
        DiskError::Io(error) => error,
        DiskError::Cancelled => io::Error::new(
            io::ErrorKind::Interrupted,
            crate::i18n::gettext("cancelled"),
        ),
        DiskError::Invalid(reason) | DiskError::Unsupported(reason) => {
            io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(&reason))
        }
        DiskError::Refused(refusal) => io::Error::new(io::ErrorKind::InvalidData, refusal.message),
    }
}

fn extent_error(error: ExtentError) -> io::Error {
    match error {
        ExtentError::Damaged => damaged(crate::n_!("a Btrfs file extent is damaged")),
        ExtentError::Encrypted => io::Error::new(
            io::ErrorKind::Unsupported,
            gettext("encrypted Btrfs files are not supported"),
        ),
        ExtentError::UnknownCompression => io::Error::new(
            io::ErrorKind::Unsupported,
            gettext("this Btrfs file is compressed with a method that is not supported"),
        ),
    }
}

/// Decompresses `input` (`compression`) to exactly `ram_bytes` bytes (at most
/// [`MAX_COMPRESSED`]): a stream that ends early is padded with zeros.
pub fn decompress(
    compression: Compression,
    input: &[u8],
    ram_bytes: u64,
    sectorsize: u32,
) -> io::Result<Vec<u8>> {
    if ram_bytes == 0 || ram_bytes > MAX_COMPRESSED {
        return Err(damaged(crate::n_!(
            "a compressed Btrfs extent has a bad size"
        )));
    }
    // At most MAX_COMPRESSED (checked above).
    let size = usize::try_from(ram_bytes).unwrap_or(0);
    let corrupt = |_| damaged(crate::n_!("a compressed Btrfs extent is damaged"));
    let mut out = match compression {
        Compression::None => input.get(..size).map(<[u8]>::to_vec).unwrap_or_default(),
        Compression::Zlib => {
            let mut out = Vec::with_capacity(size);
            flate2::read::ZlibDecoder::new(input)
                .take(ram_bytes)
                .read_to_end(&mut out)
                .map_err(corrupt)?;
            out
        }
        Compression::Zstd => {
            let mut out = Vec::with_capacity(size);
            // One frame, padded with zeros to the end of its sector.
            let mut decoder = zstd::stream::read::Decoder::with_buffer(input)?.single_frame();
            decoder.window_log_max(ZSTD_WINDOW_LOG_MAX)?;
            decoder
                .take(ram_bytes)
                .read_to_end(&mut out)
                .map_err(corrupt)?;
            out
        }
        Compression::Lzo => lzo::decompress_btrfs(input, sectorsize as usize, size)
            .map_err(|_| damaged(crate::n_!("a compressed Btrfs extent is damaged")))?,
    };
    out.resize(size, 0);
    Ok(out)
}

/// What the reader is serving.
enum Segment {
    /// Nothing loaded yet, or the last segment was used up.
    None,
    /// Zeros up to `end` (a hole, a preallocated range, the end of the file).
    Zeros { end: u64 },
    /// Decoded bytes; `data[0]` is the byte at the file offset `start`.
    Memory { start: u64, data: Vec<u8> },
    /// The bytes from the file offset `start` to `end` lie at the logical
    /// address `logical`, inside the disk extent from `low` to `high`
    /// (checked to lie in one chunk).
    Disk {
        start: u64,
        end: u64,
        logical: u64,
        low: u64,
        high: u64,
    },
}

impl Segment {
    fn end(&self) -> u64 {
        match self {
            Self::None => 0,
            Self::Zeros { end } | Self::Disk { end, .. } => *end,
            Self::Memory { start, data } => start + data.len() as u64,
        }
    }
}

/// The data of one file.
pub struct FileReader<R> {
    tree: TreeReader<R>,
    root: TreeRoot,
    inode: u64,
    size: u64,
    position: u64,
    segment: Segment,
    /// Extent items at file offsets below this one are used up.
    search_from: u64,
    /// The extents of the inode in the log tree, by file offset.
    logged: Option<Arc<[LogExtent]>>,
    /// Data checksums (`None`: not verified).
    csums: Option<Csums>,
    /// A name of the inode from the log tree (for messages).
    name: Option<Vec<u8>>,
    /// Checked bytes of the volume from the logical address `window_at`.
    window: Vec<u8>,
    window_at: u64,
}

/// What a [`FileReader`] reads besides the committed extents.
pub struct FileExtras {
    pub logged: Option<Arc<[LogExtent]>>,
    pub csums: Option<Csums>,
    pub name: Option<Vec<u8>>,
}

impl<R: Read + Seek> FileReader<R> {
    /// The `size` bytes of the inode `inode` of the tree `root`.
    pub fn new(
        tree: TreeReader<R>,
        root: TreeRoot,
        inode: u64,
        size: u64,
        extras: FileExtras,
    ) -> Self {
        Self {
            tree,
            root,
            inode,
            size,
            position: 0,
            segment: Segment::None,
            search_from: 0,
            logged: extras.logged,
            csums: extras.csums,
            name: extras.name,
            window: Vec::new(),
            window_at: 0,
        }
    }

    /// A name of the file: from the log, else its first inode reference, else
    /// its inode number.
    fn name(&mut self) -> String {
        if let Some(name) = &self.name {
            return String::from_utf8_lossy(name).into_owned();
        }
        for kind in [INODE_REF, INODE_EXTREF] {
            if let Ok(Some(item)) = self.tree.first_of(self.root, Key::new(self.inode, kind, 0))
                && let Ok(refs) =
                    InodeRef::parse_all(item.data(), item.key.offset, kind == INODE_EXTREF)
                && let Some(found) = refs.first()
            {
                return String::from_utf8_lossy(&found.name).into_owned();
            }
        }
        self.inode.to_string()
    }

    /// The error for data that does not match its checksum at the file
    /// offset `offset`.
    fn mismatch(&mut self, offset: u64) -> io::Error {
        let name = self.name();
        io::Error::new(
            io::ErrorKind::InvalidData,
            // Translators: {name} is a file name, {offset} the position of the
            // damaged data in the file, in bytes from its start.
            gettext("The data of {name} is damaged (checksum mismatch at {offset})")
                .fill(&[("name", &name), ("offset", &offset)]),
        )
    }

    /// The error for data that cannot be read without the missing devices
    /// `devids`.
    fn missing(&mut self, devids: &[u64]) -> io::Error {
        let name = self.name();
        io::Error::new(
            io::ErrorKind::NotFound,
            crate::i18n::ngettext(
                // Translators: {name} is a file name, {devids} a list of
                // device numbers (disks or partitions) of a Btrfs file
                // system, such as "2" or "2, 3".
                "The data of {name} lies on device {devids} of the Btrfs file system, which is missing",
                "The data of {name} needs devices {devids} of the Btrfs file system, which are missing",
                devids.len() as u64,
            )
            .fill(&[("name", &name), ("devids", &devid_list(devids))]),
        )
    }

    /// Reads `buffer.len()` bytes at the logical address `logical` (in one
    /// chunk), each piece from the first of its copies that can be read and
    /// matches its checksums. `Ok(Some(at))`: every copy of a piece is
    /// damaged, the first at the logical address `at`.
    fn read_checked(&mut self, logical: u64, buffer: &mut [u8]) -> io::Result<Option<u64>> {
        let mut done = 0;
        while done < buffer.len() {
            let at = logical + done as u64;
            let mapping = self
                .tree
                .chunks()
                .map(at, (buffer.len() - done) as u64)
                .map_err(disk_error)?;
            // At most the rest of the buffer, at least one byte.
            let len = usize::try_from(mapping.len)
                .unwrap_or(0)
                .clamp(1, buffer.len() - done);
            let piece = &mut buffer[done..done + len];
            let (mut bad, mut failed) = (None, None);
            let mut absent: Vec<u64> = Vec::new();
            let mut good = false;
            for attempt in 0..mapping.attempts() {
                if let Err(error) = self.tree.read_piece(&mapping, attempt, piece) {
                    match missing_devids(&error) {
                        Some(devids) => absent.extend_from_slice(devids),
                        None => {
                            failed.get_or_insert(error);
                        }
                    }
                    continue;
                }
                let Some(csums) = &mut self.csums else {
                    good = true;
                    break;
                };
                match csums
                    .first_bad(&mut self.tree, at, piece)
                    .map_err(disk_error)?
                {
                    None => {
                        good = true;
                        break;
                    }
                    Some(damaged) => {
                        bad.get_or_insert(damaged);
                    }
                }
            }
            if !good {
                if let Some(bad) = bad {
                    return Ok(Some(bad));
                }
                if !absent.is_empty() {
                    absent.sort_unstable();
                    absent.dedup();
                    return Err(self.missing(&absent));
                }
                return Err(
                    failed.unwrap_or_else(|| damaged(crate::n_!("a Btrfs file extent is damaged")))
                );
            }
            done += len;
        }
        Ok(None)
    }

    /// Fills the window with the checked bytes around the logical address
    /// `at` of the disk extent from `low` to `high`; the segment starts at
    /// the file offset `start` and the logical address `logical`.
    fn fill(
        &mut self,
        at: u64,
        (low, high): (u64, u64),
        (start, logical): (u64, u64),
    ) -> io::Result<()> {
        let sector = u64::from(self.tree.geometry().sectorsize);
        let from = (at - at % sector).max(low);
        let to = from.saturating_add(WINDOW).min(high);
        let mut window = std::mem::take(&mut self.window);
        // At most WINDOW bytes.
        window.resize(usize::try_from(to - from).unwrap_or(0), 0);
        let result = self.read_checked(from, &mut window);
        match result {
            Ok(None) => {
                self.window = window;
                self.window_at = from;
                Ok(())
            }
            Ok(Some(bad)) => Err(self.mismatch(start + bad.saturating_sub(logical))),
            Err(error) => Err(error),
        }
    }

    /// Loads the segment that holds the byte at `self.position`.
    fn load(&mut self) -> io::Result<()> {
        let position = self.position;
        // A logged extent replaces the committed ones in its range.
        let mut next_logged = u64::MAX;
        if let Some(logged) = self.logged.clone() {
            let at = logged.partition_point(|extent| extent.start <= position);
            next_logged = logged.get(at).map_or(u64::MAX, |extent| extent.start);
            if let Some(found) = at.checked_sub(1).map(|at| &logged[at]) {
                let extent = Extent::parse(&found.item).map_err(extent_error)?;
                let end = found
                    .start
                    .checked_add(extent.len())
                    .ok_or_else(|| damaged(crate::n_!("a Btrfs file extent is damaged")))?
                    .min(self.size)
                    .min(next_logged);
                if end > position {
                    self.segment = self.segment_of(&extent, found.start, end)?;
                    return Ok(());
                }
            }
        }
        // Above `position` (it lies below the size and the next logged
        // extent).
        let limit = self.size.min(next_logged);
        loop {
            let found = self
                .tree
                .first_of(
                    self.root,
                    Key::new(self.inode, EXTENT_DATA, self.search_from),
                )
                .map_err(disk_error)?;
            let Some(item) = found else {
                self.segment = Segment::Zeros { end: limit };
                return Ok(());
            };
            let start = item.key.offset;
            if start < self.search_from {
                // Keys out of order (a damaged tree): never go back.
                return Err(damaged(crate::n_!("a Btrfs file extent is damaged")));
            }
            if start > position {
                // A hole up to the next extent (file systems without hole
                // items).
                self.segment = Segment::Zeros {
                    end: start.min(limit),
                };
                self.search_from = start;
                return Ok(());
            }
            let extent = Extent::parse(item.data()).map_err(extent_error)?;
            let end = start
                .checked_add(extent.len())
                .ok_or_else(|| damaged(crate::n_!("a Btrfs file extent is damaged")))?
                .min(limit);
            self.search_from = start.saturating_add(1);
            if end <= position {
                if start == u64::MAX {
                    self.segment = Segment::Zeros { end: limit };
                    return Ok(());
                }
                continue;
            }
            self.segment = self.segment_of(&extent, start, end)?;
            return Ok(());
        }
    }

    /// The segment of the extent `extent` that covers the file from `start` to
    /// `end`.
    fn segment_of(&mut self, extent: &Extent<'_>, start: u64, end: u64) -> io::Result<Segment> {
        let sectorsize = self.tree.geometry().sectorsize;
        match *extent {
            Extent::Inline {
                compression: Compression::None,
                data,
                ..
            } => Ok(Segment::Memory {
                start,
                data: data[..data.len().min(usize::try_from(end - start).unwrap_or(0))].to_vec(),
            }),
            Extent::Inline {
                compression,
                ram_bytes,
                data,
            } => {
                let mut data = decompress(compression, data, ram_bytes, sectorsize)?;
                data.truncate(usize::try_from(end - start).unwrap_or(0));
                Ok(Segment::Memory { start, data })
            }
            Extent::Prealloc { .. } | Extent::Regular { disk_bytenr: 0, .. } => {
                Ok(Segment::Zeros { end })
            }
            Extent::Regular {
                compression: Compression::None,
                disk_bytenr,
                disk_num_bytes,
                offset,
                num_bytes,
                ..
            } => {
                if offset
                    .checked_add(num_bytes)
                    .is_none_or(|used| used > disk_num_bytes)
                {
                    return Err(damaged(crate::n_!("a Btrfs file extent is damaged")));
                }
                self.tree
                    .chunks()
                    .contains(disk_bytenr, disk_num_bytes)
                    .map_err(disk_error)?;
                // Inside the disk extent (checked above and by the chunks).
                Ok(Segment::Disk {
                    start,
                    end,
                    logical: disk_bytenr + offset,
                    low: disk_bytenr,
                    high: disk_bytenr + disk_num_bytes,
                })
            }
            Extent::Regular {
                compression,
                ram_bytes,
                disk_bytenr,
                disk_num_bytes,
                offset,
                num_bytes,
            } => {
                if disk_num_bytes == 0
                    || disk_num_bytes > MAX_COMPRESSED
                    || ram_bytes > MAX_COMPRESSED
                    || offset
                        .checked_add(num_bytes)
                        .is_none_or(|used| used > ram_bytes)
                {
                    return Err(damaged(crate::n_!(
                        "a compressed Btrfs extent has a bad size"
                    )));
                }
                self.tree
                    .chunks()
                    .contains(disk_bytenr, disk_num_bytes)
                    .map_err(disk_error)?;
                // At most MAX_COMPRESSED (checked above).
                let mut input = vec![0; usize::try_from(disk_num_bytes).unwrap_or(0)];
                // The checksums cover the compressed bytes on disk.
                if self.read_checked(disk_bytenr, &mut input)?.is_some() {
                    return Err(self.mismatch(start));
                }
                let data = decompress(compression, &input, ram_bytes, sectorsize)?;
                // Offsets inside `data` (checked above).
                let from = usize::try_from(offset).unwrap_or(0);
                let to = from + usize::try_from(end - start).unwrap_or(0);
                Ok(Segment::Memory {
                    start,
                    data: data[from..to].to_vec(),
                })
            }
        }
    }
}

impl<R: Read + Seek> Read for FileReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.size {
            return Ok(0);
        }
        if self.position >= self.segment.end() {
            self.load()?;
            if self.position >= self.segment.end() {
                return Err(damaged(crate::n_!("a Btrfs file extent is damaged")));
            }
        }
        let position = self.position;
        let wanted = (self.segment.end() - position).min(buffer.len() as u64);
        // At most the buffer's length.
        let mut count = usize::try_from(wanted).unwrap_or(0);
        match &self.segment {
            Segment::None => return Ok(0),
            Segment::Zeros { .. } => buffer[..count].fill(0),
            Segment::Memory { start, data } => {
                let from = usize::try_from(position - start).unwrap_or(0);
                buffer[..count].copy_from_slice(&data[from..from + count]);
            }
            Segment::Disk {
                start,
                logical,
                low,
                high,
                ..
            } => {
                // Below `high` (the segment ends inside the disk extent).
                let at = logical + (position - start);
                let inside = at
                    .checked_sub(self.window_at)
                    .filter(|inside| *inside < self.window.len() as u64);
                if inside.is_none() {
                    let (start, logical, low, high) = (*start, *logical, *low, *high);
                    self.window.clear();
                    self.fill(at, (low, high), (start, logical))?;
                }
                // Inside the window (filled around `at` above).
                let from = usize::try_from(at - self.window_at).unwrap_or(0);
                count = count.min(self.window.len().saturating_sub(from));
                if count == 0 {
                    return Err(damaged(crate::n_!("a Btrfs file extent is damaged")));
                }
                buffer[..count].copy_from_slice(&self.window[from..from + count]);
            }
        }
        self.position += count as u64;
        Ok(count)
    }
}
