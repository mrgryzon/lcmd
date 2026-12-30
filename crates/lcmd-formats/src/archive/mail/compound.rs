//! Compound files (MS-CFB, "OLE"): a small file system of storages (folders) and
//! streams (files) in one file, read with limits.
//!
//! What a file says of itself is never followed further than the file is long:
//!
//! - the allocation table is not loaded but looked up in small cached blocks;
//! - [`Compound::open`] walks the chain of every stream once and keeps the length that
//!   can be read. All these walks together take no more steps than the file has sectors,
//!   so chains that loop or share sectors cost nothing, and a stream never gives
//!   another number of bytes than it was measured to have;
//! - an entry of the directory is in one storage only, the first that names it; the
//!   trees are walked with a stack of their own, not by recursion.

use std::borrow::BorrowMut;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};

use tempfile::SpooledTempFile;

use crate::vfs::CancelToken;
use crate::vfs::ReadSeek;

/// What a compound file starts with.
pub(in crate::archive) const MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
pub(super) const HEADER: usize = 512;
/// Entries of the table of allocation sectors that are in the header.
pub(super) const HEADER_TABLES: usize = 109;
pub(super) const ENTRY: usize = 128;
/// Streams shorter than this are in the mini stream.
pub(super) const MINI_LIMIT: u64 = 4096;
pub(super) const MINI_SECTOR: u64 = 64;
/// Sector numbers from here on have a meaning of their own.
const MAX_SECTOR: u32 = 0xFFFF_FFFA;
const NO_ENTRY: u32 = u32::MAX;

/// The most entries of a directory: about 10 MB of memory, and more than a message to
/// thousands of people has.
pub(super) const MAX_ENTRIES: usize = 100_000;
/// The longest mini stream that is used. Its tables take 9 MB then.
const MAX_MINI_STREAM: u64 = 128 << 20;
/// The largest file that is opened. Its table of allocation sectors takes 1 MB (with
/// sectors of 512 bytes; those files end at 2 GiB by the format).
const MAX_FILE: u64 = 16 << 30;
/// How much of a directory is looked at to tell what the file is.
const PROBE_ENTRIES: usize = 8192;
/// What a look at an unknown file may cost. Every step back in a member of an archive
/// decompresses it from its start again, and every block of a file on a server is a
/// request. A directory in the usual order needs one or two steps back in 64 KiB.
const PROBE_COST: Cost = Cost {
    back: 16,
    blocks: 512,
};

/// What reading the properties of a message may cost, for the columns of a folder of
/// messages: at most 4 MiB in blocks.
const SUMMARY_COST: Cost = Cost {
    back: 64,
    blocks: 1024,
};

/// Bytes kept at a time of what is read in small pieces, and how many such blocks.
const BLOCK: usize = 4096;
const BLOCKS: usize = 64;

pub(super) fn u16_at(bytes: &[u8], at: usize) -> u16 {
    bytes
        .get(at..)
        .and_then(<[u8]>::first_chunk)
        .map_or(0, |bytes| u16::from_le_bytes(*bytes))
}

pub(super) fn u32_at(bytes: &[u8], at: usize) -> u32 {
    bytes
        .get(at..)
        .and_then(<[u8]>::first_chunk)
        .map_or(0, |bytes| u32::from_le_bytes(*bytes))
}

pub(super) fn u64_at(bytes: &[u8], at: usize) -> u64 {
    bytes
        .get(at..)
        .and_then(<[u8]>::first_chunk)
        .map_or(0, |bytes| u64::from_le_bytes(*bytes))
}

fn numbers(bytes: &[u8]) -> impl Iterator<Item = u32> {
    let (numbers, _) = bytes.as_chunks();
    numbers.iter().map(|number| u32::from_le_bytes(*number))
}

/// What may still be spent on reading.
#[derive(Clone, Copy)]
struct Cost {
    /// Seeks to a place before the one reached.
    back: u32,
    /// Blocks that are not in the cache.
    blocks: u32,
}

/// A file read at any place, small pieces through a cache.
struct Blocks<R> {
    reader: R,
    len: u64,
    /// Where `reader` is.
    reached: u64,
    /// No limit when `None`.
    cost: Option<Cost>,
    /// The blocks used last, the latest first.
    kept: Vec<(u64, Vec<u8>)>,
    cancel: CancelToken,
}

impl<R: Read + Seek> Blocks<R> {
    fn new(mut reader: R, cancel: CancelToken) -> io::Result<Self> {
        Ok(Self {
            len: reader.seek(SeekFrom::End(0))?,
            reader,
            // The first step back is the way to the start.
            reached: 0,
            cost: None,
            kept: Vec::new(),
            cancel,
        })
    }

    /// Goes to `position`, if that is not too much by now.
    fn seek(&mut self, position: u64) -> io::Result<()> {
        if let Some(cost) = &mut self.cost {
            let back = u32::from(position < self.reached);
            let left = cost.back.checked_sub(back).zip(cost.blocks.checked_sub(1));
            let (back, blocks) = left.ok_or(io::ErrorKind::QuotaExceeded)?;
            *cost = Cost { back, blocks };
        }
        self.reader.seek(SeekFrom::Start(position))?;
        Ok(())
    }

    /// Fills `buffer` with what is at `position`.
    fn read_at(&mut self, mut position: u64, mut buffer: &mut [u8]) -> io::Result<()> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        if buffer.len() > BLOCK {
            self.seek(position)?;
            self.reader.read_exact(buffer)?;
            self.reached = position + buffer.len() as u64;
            return Ok(());
        }
        while !buffer.is_empty() {
            let number = position / BLOCK as u64;
            let block = self.block(number)?;
            // Below the size of a block.
            #[allow(clippy::cast_possible_truncation)]
            let within = (position % BLOCK as u64) as usize;
            let found = block.get(within..).unwrap_or_default();
            let count = found.len().min(buffer.len());
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let (now, rest) = buffer.split_at_mut(count);
            now.copy_from_slice(&found[..count]);
            buffer = rest;
            position += count as u64;
        }
        Ok(())
    }

    fn block(&mut self, number: u64) -> io::Result<&[u8]> {
        let kept = self.kept.iter().position(|(kept, _)| *kept == number);
        let block = if let Some(at) = kept {
            self.kept.remove(at)
        } else {
            let start = number * BLOCK as u64;
            self.seek(start)?;
            let mut block = Vec::with_capacity(BLOCK);
            (&mut self.reader)
                .take(BLOCK as u64)
                .read_to_end(&mut block)?;
            self.reached = start + block.len() as u64;
            self.kept.truncate(BLOCKS - 1);
            (number, block)
        };
        self.kept.insert(0, block);
        Ok(&self.kept[0].1)
    }
}

/// A copy of a file where going to another place is slow: a member of another archive is
/// read from its start again for every step back, and a file on a server is asked for
/// every piece. Kept in memory while it is small.
#[derive(Clone)]
pub(in crate::archive) struct SharedCopy {
    file: Arc<Mutex<SpooledTempFile>>,
    len: u64,
    position: u64,
}

impl SharedCopy {
    /// Kept in memory up to this size.
    const IN_MEMORY: usize = 1 << 20;
    /// The largest copy: Outlook writes no larger files. A small archive must not fill
    /// the disk.
    pub(in crate::archive) const MAX: u64 = 2 << 30;

    /// A copy of all of `reader`; `None` when that is more than `max` bytes.
    pub(in crate::archive) fn of(
        reader: &mut dyn Read,
        max: u64,
        cancel: &CancelToken,
    ) -> io::Result<Option<Self>> {
        let mut file = lcmd_vfs::temp::spooled(Self::IN_MEMORY);
        let mut len = 0;
        // In pieces, to notice a cancel.
        while len <= max {
            if cancel.is_cancelled() {
                return Err(io::Error::other("cancelled"));
            }
            let piece = (max + 1 - len).min(1 << 20);
            let copied = io::copy(&mut (&mut *reader).take(piece), &mut file)?;
            if copied == 0 {
                break;
            }
            len += copied;
        }
        Ok((len <= max).then(|| Self {
            file: Arc::new(Mutex::new(file)),
            len,
            position: 0,
        }))
    }
}

impl Read for SharedCopy {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| io::Error::other("copy of a message lock poisoned"))?;
        file.seek(SeekFrom::Start(self.position))?;
        let count = file.read(buffer)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for SharedCopy {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.position = match from {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(by) => self.position.checked_add_signed(by),
            SeekFrom::End(by) => self.len.checked_add_signed(by),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EntryKind {
    Storage,
    Stream,
}

/// An entry of the directory.
#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub name: Box<str>,
    pub kind: EntryKind,
    /// The class of a storage.
    pub class: [u8; 16],
    start: u32,
    /// Bytes of a stream that can be read.
    pub len: u64,
    /// There should be more bytes.
    pub short: bool,
    /// In the mini stream.
    mini: bool,
    /// What is in a storage: a part of [`Layout::order`].
    children: Range<usize>,
}

/// Where everything is in a compound file.
#[derive(Clone, Debug, Default)]
pub(in crate::archive) struct Layout {
    sector: u64,
    /// The sectors of the allocation table.
    tables: Vec<u32>,
    /// The sectors of the mini stream, and its allocation table.
    mini_stream: Vec<u32>,
    mini_table: Vec<u32>,
    pub(super) entries: Vec<Entry>,
    order: Vec<u32>,
    /// The directory has more entries than were read.
    pub(in crate::archive) cut: bool,
    /// What every attached message gets; found once ([`super::rebuild`]).
    pub(super) names: OnceLock<Option<SharedNames>>,
}

/// The names of the named properties of a message, which its attached messages share.
#[derive(Clone, Debug)]
pub(super) struct SharedNames {
    /// The storage.
    pub storage: u32,
    /// The streams in it, sorted as in a directory.
    pub streams: Vec<u32>,
}

/// The entry of the directory that holds the others.
pub(super) const ROOT: u32 = 0;

/// Compares names as the directory sorts them: short ones first.
pub(super) fn sort_key(name: &str) -> (usize, String) {
    (name.encode_utf16().count(), name.to_uppercase())
}

impl Layout {
    pub(super) fn entry(&self, index: u32) -> Option<&Entry> {
        self.entries.get(usize::try_from(index).ok()?)
    }

    /// What is in `storage`, sorted as in a directory.
    pub(super) fn children(&self, storage: u32) -> impl Iterator<Item = (u32, &Entry)> {
        self.entry(storage)
            .and_then(|entry| self.order.get(entry.children.clone()))
            .unwrap_or_default()
            .iter()
            .filter_map(|&index| Some((index, self.entry(index)?)))
    }

    pub(super) fn child(&self, storage: u32, name: &str) -> Option<(u32, &Entry)> {
        self.children(storage)
            .find(|(_, entry)| entry.name.eq_ignore_ascii_case(name))
    }

    pub(super) fn has_stream(&self, storage: u32, name: &str) -> bool {
        self.child(storage, name)
            .is_some_and(|(_, entry)| entry.kind == EntryKind::Stream)
    }

    fn position(&self, sector: u32) -> u64 {
        // The header takes the place of a sector.
        (u64::from(sector) + 1) * self.sector
    }
}

/// How far a stream was read.
#[derive(Clone, Debug)]
pub(in crate::archive) struct Cursor {
    sector: u32,
    /// Bytes of `sector` that were read.
    within: u64,
    left: u64,
    mini: bool,
    /// The end of the stream is missing.
    pub(super) short: bool,
}

/// A compound file of any kind of file.
pub(in crate::archive) type File = Compound<Box<dyn ReadSeek + Send>>;

pub(in crate::archive) struct Compound<R> {
    file: Blocks<R>,
    pub(in crate::archive) layout: Arc<Layout>,
}

/// The sector size of a file with this header; `None` when it is no compound file.
fn sector_size(header: &[u8]) -> Option<u64> {
    (header.starts_with(&MAGIC) && header.len() == HEADER)
        .then(|| match u16_at(header, 30) {
            9 => Some(512),
            12 => Some(4096),
            _ => None,
        })
        .flatten()
}

fn not_compound() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        crate::i18n::gettext("this file is not an e-mail message"),
    )
}

impl<R: Read + Seek> Compound<R> {
    /// The file with its header and the list of its allocation sectors; nothing of the
    /// directory. Also gives the header.
    fn start(reader: R, cost: Option<Cost>, cancel: &CancelToken) -> io::Result<(Self, Vec<u8>)> {
        let mut file = Blocks::new(reader, cancel.clone())?;
        file.cost = cost;
        if file.len < HEADER as u64 || file.len > MAX_FILE {
            return Err(not_compound());
        }
        let mut header = vec![0; HEADER];
        file.read_at(0, &mut header)?;
        let sector = sector_size(&header).ok_or_else(not_compound)?;
        let mut compound = Self {
            file,
            layout: Arc::new(Layout {
                sector,
                ..Layout::default()
            }),
        };
        let mut tables: Vec<u32> = numbers(&header[76..]).take(HEADER_TABLES).collect();
        // As many as describe the whole file. The list goes on in sectors of its own,
        // each of which ends with the number of the next.
        let needed = compound.sectors().div_ceil(sector / 4);
        let mut next = u32_at(&header, 68);
        let mut list = vec![0; compound.sector_len()];
        while (tables.len() as u64) < needed && compound.whole(next) {
            let position = compound.layout.position(next);
            compound.file.read_at(position, &mut list)?;
            let (entries, following) = list.split_at(list.len() - 4);
            tables.extend(numbers(entries));
            next = u32_at(following, 0);
        }
        tables.truncate(usize::try_from(needed).unwrap_or(usize::MAX));
        compound.layout_mut().tables = tables;
        Ok((compound, header))
    }

    /// Only while the file is opened, when nothing else has the layout.
    fn layout_mut(&mut self) -> &mut Layout {
        Arc::make_mut(&mut self.layout)
    }

    fn sector_len(&self) -> usize {
        // 512 or 4096.
        usize::try_from(self.layout.sector).unwrap_or(HEADER)
    }

    /// The sectors after the header, the last one maybe not whole.
    fn sectors(&self) -> u64 {
        self.file
            .len
            .saturating_sub(self.layout.sector)
            .div_ceil(self.layout.sector)
    }

    /// Whether all of `sector` is in the file.
    fn whole(&self, sector: u32) -> bool {
        sector < MAX_SECTOR && self.layout.position(sector) + self.layout.sector <= self.file.len
    }

    /// The sector after `sector` in its chain; none after the last, and where the
    /// table is damaged.
    fn next(&mut self, sector: u32) -> io::Result<Option<u32>> {
        let in_table = self.layout.sector / 4;
        let (table, entry) = (u64::from(sector) / in_table, u64::from(sector) % in_table);
        let table = usize::try_from(table)
            .ok()
            .and_then(|table| self.layout.tables.get(table))
            .copied();
        let Some(table) = table.filter(|&table| self.whole(table)) else {
            return Ok(None);
        };
        let mut next = [0; 4];
        let position = self.layout.position(table) + entry * 4;
        self.file.read_at(position, &mut next)?;
        let next = u32::from_le_bytes(next);
        Ok((next < MAX_SECTOR).then_some(next))
    }

    /// Calls `each` with the entries of the directory that starts at the sector in
    /// `header`, until it returns `false`.
    fn directory(&mut self, header: &[u8], each: &mut dyn FnMut(&[u8]) -> bool) -> io::Result<()> {
        let mut sector = Some(u32_at(header, 48));
        let mut bytes = vec![0; self.sector_len()];
        // A chain that loops ends here, too.
        let mut steps = self.sectors();
        while let Some(now) = sector.filter(|&now| steps > 0 && self.whole(now)) {
            steps -= 1;
            let position = self.layout.position(now);
            self.file.read_at(position, &mut bytes)?;
            if !bytes.as_chunks::<ENTRY>().0.iter().all(|entry| each(entry)) {
                break;
            }
            sector = self.next(now)?;
        }
        Ok(())
    }

    /// Reads where everything is.
    pub(in crate::archive) fn open(reader: R, cancel: &CancelToken) -> io::Result<Self> {
        Self::open_with(reader, None, cancel)
    }

    /// [`Self::open`] that gives up with [`io::ErrorKind::QuotaExceeded`] once
    /// reading, then and afterwards, costs more than [`SUMMARY_COST`].
    pub(super) fn open_limited(reader: R, cancel: &CancelToken) -> io::Result<Self> {
        Self::open_with(reader, Some(SUMMARY_COST), cancel)
    }

    fn open_with(reader: R, cost: Option<Cost>, cancel: &CancelToken) -> io::Result<Self> {
        let (mut compound, header) = Self::start(reader, cost, cancel)?;
        let old = compound.layout.sector == 512;
        let mut entries = Vec::new();
        let mut links = Vec::new();
        let mut cut = false;
        compound.directory(&header, &mut |bytes| {
            if entries.len() == MAX_ENTRIES {
                cut = true;
                return false;
            }
            let kind = match bytes[66] {
                1 | 5 => EntryKind::Storage,
                _ => EntryKind::Stream,
            };
            // Only entries of a known kind belong to a storage.
            let known = matches!(bytes[66], 1 | 2);
            links.push((
                known,
                [u32_at(bytes, 68), u32_at(bytes, 72), u32_at(bytes, 76)],
            ));
            let len = u64_at(bytes, 120);
            entries.push(Entry {
                name: entry_name(bytes).into(),
                kind,
                class: *bytes[80..].first_chunk().unwrap_or(&[0; 16]),
                start: u32_at(bytes, 116),
                // The upper half may be anything in files with small sectors.
                len: if old { len & 0xFFFF_FFFF } else { len },
                short: false,
                mini: false,
                children: 0..0,
            });
            true
        })?;
        if entries.is_empty() {
            return Err(not_compound());
        }
        let order = sort_into_storages(&mut entries, &links);
        drop(links);
        let mut spare = compound.sectors();
        compound.read_mini_stream(&header, &entries[0], &mut spare)?;
        let mut mini_spare = compound.layout.mini_table.len() as u64;
        for &index in &order {
            // An index of `entries` by how it was made.
            let entry = &mut entries[index as usize];
            if entry.kind == EntryKind::Storage {
                entry.len = 0;
                continue;
            }
            entry.mini = entry.len < MINI_LIMIT;
            let spare = if entry.mini {
                &mut mini_spare
            } else {
                &mut spare
            };
            let found = compound.measure(entry, spare)?;
            entry.short = found < entry.len;
            entry.len = found;
        }
        let layout = compound.layout_mut();
        layout.entries = entries;
        layout.order = order;
        layout.cut = cut;
        Ok(compound)
    }

    /// The file `reader` whose layout is known.
    pub(in crate::archive) fn with_layout(
        reader: R,
        layout: Arc<Layout>,
        cancel: &CancelToken,
    ) -> io::Result<Self> {
        Ok(Self {
            file: Blocks::new(reader, cancel.clone())?,
            layout,
        })
    }

    /// Reads where the mini stream is (the stream of the first entry, `root`) and its
    /// allocation table.
    fn read_mini_stream(&mut self, header: &[u8], root: &Entry, spare: &mut u64) -> io::Result<()> {
        let sectors = root
            .len
            .min(MAX_MINI_STREAM)
            .div_ceil(self.layout.sector)
            .min(*spare);
        let mut stream = Vec::new();
        let mut sector = Some(root.start);
        // The last sector of the file may be cut.
        while let Some(now) = sector.filter(|&now| {
            (stream.len() as u64) < sectors
                && now < MAX_SECTOR
                && self.layout.position(now) < self.file.len
        }) {
            stream.push(now);
            sector = self.next(now)?;
        }
        *spare -= stream.len() as u64;

        let entries = stream.len() as u64 * (self.layout.sector / MINI_SECTOR);
        let mut table = Vec::new();
        let mut bytes = vec![0; self.sector_len()];
        let mut sector = Some(u32_at(header, 60));
        while let Some(now) =
            sector.filter(|&now| (table.len() as u64) < entries && self.whole(now))
        {
            let position = self.layout.position(now);
            self.file.read_at(position, &mut bytes)?;
            table.extend(numbers(&bytes));
            sector = self.next(now)?;
        }
        table.truncate(usize::try_from(entries).unwrap_or(usize::MAX));
        let layout = self.layout_mut();
        layout.mini_stream = stream;
        layout.mini_table = table;
        Ok(())
    }

    /// Where the bytes of `cursor` are, and how many there are in one piece up to
    /// `wanted`; `None` where the chain is damaged or the file ends.
    fn place(&mut self, cursor: &Cursor, wanted: u64) -> Option<(u64, u64)> {
        let (position, size) = if cursor.mini {
            let at = u64::from(cursor.sector) * MINI_SECTOR;
            let holder = usize::try_from(at / self.layout.sector).ok()?;
            let holder = *self.layout.mini_stream.get(holder)?;
            let within = at % self.layout.sector;
            (self.layout.position(holder) + within, MINI_SECTOR)
        } else if cursor.sector < MAX_SECTOR {
            (self.layout.position(cursor.sector), self.layout.sector)
        } else {
            return None;
        };
        let position = position + cursor.within;
        let count = (size - cursor.within)
            .min(wanted)
            .min(self.file.len.saturating_sub(position));
        (count > 0).then_some((position, count))
    }

    /// Moves `cursor` on by `count` bytes, at most to the end of its sector.
    fn advance(&mut self, cursor: &mut Cursor, count: u64) -> io::Result<()> {
        cursor.within += count;
        cursor.left -= count;
        let size = if cursor.mini {
            MINI_SECTOR
        } else {
            self.layout.sector
        };
        if cursor.within < size || cursor.left == 0 {
            return Ok(());
        }
        cursor.within = 0;
        let next = if cursor.mini {
            usize::try_from(cursor.sector)
                .ok()
                .and_then(|sector| self.layout.mini_table.get(sector))
                .copied()
        } else {
            self.next(cursor.sector)?
        };
        cursor.sector = next.unwrap_or(NO_ENTRY);
        Ok(())
    }

    /// How much of the stream `entry` can be read, in at most `spare` sectors, which
    /// are taken off it.
    fn measure(&mut self, entry: &Entry, spare: &mut u64) -> io::Result<u64> {
        let mut cursor = Cursor::of(entry);
        while cursor.left > 0 && *spare > 0 {
            let Some((_, count)) = self.place(&cursor, cursor.left) else {
                break;
            };
            *spare -= 1;
            self.advance(&mut cursor, count)?;
        }
        Ok(entry.len - cursor.left)
    }

    /// Reads on in a stream: at least a byte, or none at its end.
    pub(super) fn read(&mut self, cursor: &mut Cursor, buffer: &mut [u8]) -> io::Result<usize> {
        let room = u64::try_from(buffer.len())
            .unwrap_or(u64::MAX)
            .min(cursor.left);
        if room == 0 {
            return Ok(0);
        }
        // Sectors that follow each other are read together.
        let mut start = None;
        let mut found = 0;
        while found < room {
            let Some((position, count)) = self.place(cursor, room - found) else {
                break;
            };
            if start.is_some_and(|start| start + found != position) {
                break;
            }
            start.get_or_insert(position);
            found += count;
            self.advance(cursor, count)?;
        }
        let Some(start) = start else {
            // Streams were measured: the file is another one now.
            return Err(io::ErrorKind::UnexpectedEof.into());
        };
        let found = usize::try_from(found).unwrap_or(usize::MAX);
        self.file.read_at(start, &mut buffer[..found])?;
        Ok(found)
    }

    /// Shortens `cursor`, at the start of a stream, by a zero of `unit` bytes at the end:
    /// some programs store the end of a text.
    pub(super) fn trim_zero(&mut self, cursor: &mut Cursor, unit: u64) -> io::Result<()> {
        let mut end = cursor.clone();
        while end.left > unit {
            let Some((_, count)) = self.place(&end, end.left - unit) else {
                return Ok(());
            };
            self.advance(&mut end, count)?;
        }
        let mut zero = [1; 2];
        let mut filled = 0;
        while end.left > 0 && filled < zero.len() {
            filled += self.read(&mut end, &mut zero[filled..])?;
        }
        if filled as u64 == unit && zero[..filled].iter().all(|&byte| byte == 0) {
            cursor.left -= unit;
        }
        Ok(())
    }

    /// The first `limit` bytes of the stream `index`.
    pub(super) fn contents(&mut self, index: u32, limit: usize) -> io::Result<Vec<u8>> {
        let Some(mut cursor) = self.layout.entry(index).map(Cursor::of) else {
            return Ok(Vec::new());
        };
        // Measured, so no more than the file has.
        let len = usize::try_from(cursor.left).unwrap_or(limit).min(limit);
        let mut bytes = vec![0; len];
        let mut filled = 0;
        while filled < len {
            filled += self.read(&mut cursor, &mut bytes[filled..])?;
        }
        Ok(bytes)
    }
}

/// Whether the file `reader` is a compound file with the properties of a message, by
/// its header and the start of its directory. Leaves `reader` anywhere.
///
/// A compound file whose parts are in so strange an order that looking would take more
/// than [`PROBE_COST`] counts as one: opening it tells for certain, from a copy.
pub(in crate::archive) fn holds_message<R: Read + Seek>(
    reader: R,
    cancel: &CancelToken,
) -> io::Result<bool> {
    let looked = Compound::start(reader, Some(PROBE_COST), cancel).and_then(|(file, header)| {
        let (mut file, mut found, mut looked_at) = (file, false, 0);
        file.directory(&header, &mut |bytes| {
            looked_at += 1;
            let name = entry_name(bytes);
            found = bytes[66] == 2 && name.eq_ignore_ascii_case(super::outlook::PROPERTIES);
            !found && looked_at < PROBE_ENTRIES
        })?;
        Ok(found)
    });
    match looked {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::QuotaExceeded => Ok(true),
        looked => looked,
    }
}

/// The name in an entry of the directory.
fn entry_name(entry: &[u8]) -> String {
    // With the zero at its end.
    let len = usize::from(u16_at(entry, 64)).clamp(2, 64) - 2;
    let units = entry[..len]
        .as_chunks()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .take_while(|&unit| unit != 0);
    char::decode_utf16(units)
        .map(|ch| ch.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Finds out which entries are in which storage by their `links`: whether the entry can
/// be in one at all, then the entries before and after it and the first one in it.
/// Gives the entries of each storage together, in the order of a directory.
fn sort_into_storages(entries: &mut [Entry], links: &[(bool, [u32; 3])]) -> Vec<u32> {
    let mut order: Vec<u32> = Vec::new();
    let mut seen = vec![false; entries.len()];
    seen[0] = true;
    let mut storages = vec![0_usize];
    let mut at = 0;
    while let Some(&storage) = storages.get(at) {
        at += 1;
        let from = order.len();
        let mut open = vec![links[storage].1[2]];
        while let Some(number) = open.pop() {
            let Some(index) = usize::try_from(number)
                .ok()
                .filter(|&index| seen.get(index) == Some(&false))
            else {
                continue;
            };
            seen[index] = true;
            let (known, [before, after, _]) = links[index];
            open.extend([before, after]);
            if known {
                order.push(number);
                if entries[index].kind == EntryKind::Storage {
                    storages.push(index);
                }
            }
        }
        order[from..].sort_by_cached_key(|&index| sort_key(&entries[index as usize].name));
        entries[storage].children = from..order.len();
    }
    order
}

impl Cursor {
    pub(super) fn of(entry: &Entry) -> Self {
        Self::part(entry, 0, entry.len)
    }

    /// `len` bytes from `start` on, which is in the first sector of the stream.
    pub(super) fn part(entry: &Entry, start: u64, len: u64) -> Self {
        Self {
            sector: entry.start,
            within: start,
            left: len,
            mini: entry.mini,
            short: entry.short,
        }
    }
}

/// The contents of a stream, of a compound file that this has or borrows.
pub(super) struct StreamReader<C> {
    compound: C,
    cursor: Cursor,
}

impl<C: BorrowMut<File>> StreamReader<C> {
    pub(super) fn new(compound: C, cursor: Cursor) -> Self {
        Self { compound, cursor }
    }
}

impl<C: BorrowMut<File>> Read for StreamReader<C> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.compound.borrow_mut().read(&mut self.cursor, buffer)
    }
}
