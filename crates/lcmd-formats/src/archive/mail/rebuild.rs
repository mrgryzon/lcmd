//! A storage of a compound file as a compound file of its own, made while it is read:
//! an attached message, which then opens like any other, or an embedded object.
//!
//! [`Plan::new`] decides where everything goes from the directory alone, so the size is
//! known without reading a stream. Written one after the other are the header, the
//! allocation tables, the directory, the mini stream and the other streams, each
//! in sectors that follow each other.

use std::io::{self, Read};

use super::compound::{
    Cursor, ENTRY, EntryKind, File, HEADER, HEADER_TABLES, Layout, MAGIC, MINI_LIMIT, MINI_SECTOR,
    ROOT, SharedNames,
};
use super::outlook::{NAMES, PROPERTIES};

const FREE: u32 = 0xFFFF_FFFF;
const END: u32 = 0xFFFF_FFFE;
const TABLE: u32 = 0xFFFF_FFFD;
const TABLE_LIST: u32 = 0xFFFF_FFFC;
/// Files up to this size have sectors of 512 bytes, which every program reads; they may
/// not be larger than 2 GiB.
const SMALL_FILE: u64 = 1 << 30;
/// The names of named properties are copied into an attached message up to this size and
/// number of streams. There are three with the names, and one for each of the 31 groups
/// that the names are sorted into (MS-OXMSG 2.2.3).
const MAX_NAMES: u64 = 1 << 20;
const MAX_NAME_STREAMS: usize = 256;
/// The header of the property stream of an attached message, which is shorter than that
/// of a message in a file: there eight unused bytes follow.
const INNER_HEADER: u64 = 24;
const HEADER_GAP: u64 = 8;

/// A sector number, which [`Plan::place`] checked to fit.
fn narrow(number: u64) -> u32 {
    u32::try_from(number).unwrap_or(FREE)
}

/// The names of named properties in the message `layout`, if attached messages get them.
fn shared_names(layout: &Layout) -> Option<&SharedNames> {
    let find = || {
        let (storage, _) = layout.child(ROOT, NAMES)?;
        let mut streams = Vec::new();
        let mut size = 0;
        // Nothing else belongs there.
        for (index, entry) in layout.children(storage) {
            if entry.kind == EntryKind::Stream {
                size += entry.len;
                streams.push(index);
                if size > MAX_NAMES || streams.len() > MAX_NAME_STREAMS {
                    return None;
                }
            }
        }
        Some(SharedNames { storage, streams })
    };
    layout.names.get_or_init(find).as_ref()
}

/// An entry of the new directory.
struct Entry {
    /// In the old file.
    source: u32,
    len: u64,
    /// Its property stream gets the header of a file.
    longer: bool,
    /// The entries in it.
    children: std::ops::Range<usize>,
    start: u32,
}

/// A storage as a file.
pub(super) struct Plan {
    entries: Vec<Entry>,
    sector: u64,
    /// Sectors of each part.
    lists: u64,
    tables: u64,
    directory: u64,
    mini_tables: u64,
    mini_stream: u64,
    pub(super) size: u64,
    /// Nothing is missing at the end of a stream.
    pub(super) whole: bool,
}

impl Plan {
    /// `storage` as a file; `message`: it is a message and gets what a message in a
    /// file has. `None` when it is too large for the format.
    pub(super) fn new(layout: &Layout, storage: u32, message: bool) -> Option<Self> {
        let mut entries = vec![Entry {
            source: storage,
            len: 0,
            longer: false,
            children: 0..0,
            start: 0,
        }];
        let names =
            shared_names(layout).filter(|_| message && layout.child(storage, NAMES).is_none());
        let mut at = 0;
        while at < entries.len() {
            let from = entries.len();
            let source = entries[at].source;
            let children: Vec<_> = match names {
                Some(names) if at == 0 => {
                    let entry = layout.entry(names.storage);
                    let more = entry.map(|entry| (names.storage, entry));
                    let mut children: Vec<_> = layout.children(source).chain(more).collect();
                    children
                        .sort_by_cached_key(|(_, entry)| super::compound::sort_key(&entry.name));
                    children
                }
                Some(names) if names.storage == source => names
                    .streams
                    .iter()
                    .filter_map(|&index| Some((index, layout.entry(index)?)))
                    .collect(),
                _ => layout.children(source).collect(),
            };
            for (index, entry) in children {
                let longer = message
                    && at == 0
                    && entry.kind == EntryKind::Stream
                    && entry.len >= INNER_HEADER
                    && entry.name.eq_ignore_ascii_case(PROPERTIES);
                entries.push(Entry {
                    source: index,
                    len: entry.len + if longer { HEADER_GAP } else { 0 },
                    longer,
                    children: 0..0,
                    start: END,
                });
            }
            entries[at].children = from..entries.len();
            at += 1;
        }
        let whole = entries.iter().all(|entry| {
            layout
                .entry(entry.source)
                .is_none_or(|source| !source.short)
        });
        Self::place(entries, whole)
    }

    fn place(mut entries: Vec<Entry>, whole: bool) -> Option<Self> {
        let total: u64 = entries.iter().map(|entry| entry.len).sum();
        let sector = if total < SMALL_FILE { 512 } else { 4096 };
        let is_mini = |entry: &Entry| entry.len > 0 && entry.len < MINI_LIMIT;
        let mut mini = 0;
        for entry in entries.iter_mut().filter(|entry| is_mini(entry)) {
            entry.start = u32::try_from(mini).ok()?;
            mini += entry.len.div_ceil(MINI_SECTOR);
        }
        let directory = (entries.len() as u64 * ENTRY as u64).div_ceil(sector);
        let mini_tables = (mini * 4).div_ceil(sector);
        let mini_stream = (mini * MINI_SECTOR).div_ceil(sector);
        let large: u64 = entries
            .iter()
            .filter(|entry| entry.len >= MINI_LIMIT)
            .map(|entry| entry.len.div_ceil(sector))
            .sum();
        let rest = directory + mini_tables + mini_stream + large;
        // The tables describe themselves, too.
        let (mut tables, mut lists) = (0, 0);
        loop {
            let needed = (rest + tables + lists).div_ceil(sector / 4);
            let needed_lists = needed
                .saturating_sub(HEADER_TABLES as u64)
                .div_ceil(sector / 4 - 1);
            if (needed, needed_lists) == (tables, lists) {
                break;
            }
            (tables, lists) = (needed, needed_lists);
        }
        let mut next = lists + tables + directory + mini_tables + mini_stream;
        for entry in entries.iter_mut().filter(|entry| entry.len >= MINI_LIMIT) {
            entry.start = u32::try_from(next).ok()?;
            next += entry.len.div_ceil(sector);
        }
        let mut plan = Self {
            entries,
            sector,
            lists,
            tables,
            directory,
            mini_tables,
            mini_stream,
            size: (next + 1) * sector,
            whole,
        };
        // The first entry stands for the mini stream.
        plan.entries[0].len = mini * MINI_SECTOR;
        plan.entries[0].start = if mini > 0 {
            u32::try_from(lists + tables + directory + mini_tables).ok()?
        } else {
            END
        };
        (next < u64::from(TABLE_LIST) - 1).then_some(plan)
    }

    fn header(&self) -> Vec<u8> {
        let numbers = |numbers: &[u64]| -> Vec<u8> {
            numbers
                .iter()
                .flat_map(|&number| narrow(number).to_le_bytes())
                .collect()
        };
        let large = self.sector > 512;
        let mut header = MAGIC.to_vec();
        header.extend([0; 16]);
        header.extend([0x3E, 0, if large { 4 } else { 3 }, 0, 0xFE, 0xFF]);
        header.extend([if large { 12 } else { 9 }, 0, 6, 0]);
        header.extend([0; 6]);
        let first = self.lists + self.tables;
        header.extend(numbers(&[
            if large { self.directory } else { 0 },
            self.tables,
            first,
            0,
            MINI_LIMIT,
            if self.mini_tables > 0 {
                first + self.directory
            } else {
                u64::from(END)
            },
            self.mini_tables,
            if self.lists > 0 { 0 } else { u64::from(END) },
            self.lists,
        ]));
        for number in 0..HEADER_TABLES as u64 {
            header.extend(self.table_number(number).to_le_bytes());
        }
        // The header takes a whole sector.
        header.resize(usize::try_from(self.sector).unwrap_or(HEADER), 0);
        header
    }

    /// The sector of the allocation table with this number.
    fn table_number(&self, number: u64) -> u32 {
        if number < self.tables {
            narrow(self.lists + number)
        } else {
            FREE
        }
    }

    /// What is between the header and the directory.
    fn allocation(&self) -> Vec<u8> {
        let in_sector = self.sector / 4;
        let mut numbers: Vec<u32> = Vec::new();
        let mut number = HEADER_TABLES as u64;
        for list in 0..self.lists {
            for _ in 1..in_sector {
                numbers.push(self.table_number(number));
                number += 1;
            }
            let last = list + 1 == self.lists;
            numbers.push(if last { END } else { narrow(list + 1) });
        }
        let before = numbers.len();
        let chain = |numbers: &mut Vec<u32>, count: u64| {
            let at = (numbers.len() - before) as u64;
            numbers.extend((1..count).map(|step| narrow(at + step)));
            if count > 0 {
                numbers.push(END);
            }
        };
        numbers.extend((0..self.lists).map(|_| TABLE_LIST));
        numbers.extend((0..self.tables).map(|_| TABLE));
        chain(&mut numbers, self.directory);
        chain(&mut numbers, self.mini_tables);
        chain(&mut numbers, self.mini_stream);
        for entry in self.entries[1..].iter().filter(|e| e.len >= MINI_LIMIT) {
            chain(&mut numbers, entry.len.div_ceil(self.sector));
        }
        self.sectors_of(&numbers)
    }

    fn mini_table(&self) -> Vec<u8> {
        let mut numbers: Vec<u32> = Vec::new();
        for entry in self.minis() {
            let count = entry.len.div_ceil(MINI_SECTOR);
            numbers.extend((1..count).map(|step| entry.start + narrow(step)));
            numbers.push(END);
        }
        self.sectors_of(&numbers)
    }

    /// `numbers` in whole sectors.
    fn sectors_of(&self, numbers: &[u32]) -> Vec<u8> {
        let mut bytes: Vec<u8> = numbers.iter().flat_map(|n| n.to_le_bytes()).collect();
        let sector = usize::try_from(self.sector).unwrap_or(HEADER);
        bytes.resize(bytes.len().next_multiple_of(sector), 0xFF);
        bytes
    }

    fn minis(&self) -> impl Iterator<Item = &Entry> {
        self.entries[1..]
            .iter()
            .filter(|entry| entry.len > 0 && entry.len < MINI_LIMIT)
    }

    fn directory(&self, layout: &Layout) -> Vec<u8> {
        // Each storage as a balanced tree: its middle entry on top.
        let mut links = vec![[FREE; 3]; self.entries.len()];
        let mut red = vec![false; self.entries.len()];
        for (index, entry) in self.entries.iter().enumerate() {
            let count = entry.children.len();
            // The entries of the last level are red when it is not full.
            let full = (count + 1).is_power_of_two();
            let last = count.checked_ilog2().unwrap_or(0);
            let mut open = vec![(entry.children.clone(), index, 2, 0)];
            while let Some((range, parent, side, level)) = open.pop() {
                if range.is_empty() {
                    continue;
                }
                let middle = range.start + range.len() / 2;
                links[parent][side] = narrow(middle as u64);
                red[middle] = level == last && !full;
                open.push((range.start..middle, middle, 0, level + 1));
                open.push((middle + 1..range.end, middle, 1, level + 1));
            }
        }
        let mut bytes = Vec::with_capacity(self.entries.len() * ENTRY);
        for (index, entry) in self.entries.iter().enumerate() {
            let source = layout.entry(entry.source);
            let name = match source {
                Some(source) if index > 0 => &source.name,
                _ => "Root Entry",
            };
            let mut units: Vec<u16> = name.encode_utf16().take(31).collect();
            units.push(0);
            let len = units.len() * 2;
            units.resize(32, 0);
            bytes.extend(units.iter().flat_map(|unit| unit.to_le_bytes()));
            bytes.extend(u16::try_from(len).unwrap_or(64).to_le_bytes());
            let is_stream = source.is_some_and(|source| source.kind == EntryKind::Stream);
            bytes.push(match (index, is_stream) {
                (0, _) => 5,
                (_, true) => 2,
                (_, false) => 1,
            });
            bytes.push(u8::from(!red[index]));
            bytes.extend(links[index].iter().flat_map(|link| link.to_le_bytes()));
            bytes.extend(source.map_or([0; 16], |source| source.class));
            // No flags and times.
            bytes.extend([0; 20]);
            let start = if is_stream || index == 0 {
                entry.start
            } else {
                0
            };
            bytes.extend(start.to_le_bytes());
            bytes.extend(entry.len.to_le_bytes());
        }
        // What is left of the last sector are unused entries.
        let whole = usize::try_from(self.directory * self.sector).unwrap_or(bytes.len());
        while bytes.len() < whole {
            let at = bytes.len();
            bytes.resize(at + ENTRY, 0);
            bytes[at + 68..at + 80].fill(0xFF);
        }
        bytes
    }

    /// Everything in the order of the file.
    fn pieces(&self, layout: &Layout) -> Vec<Piece> {
        let mut pieces = vec![
            Piece::Bytes(self.header()),
            Piece::Bytes(self.allocation()),
            Piece::Bytes(self.directory(layout)),
            Piece::Bytes(self.mini_table()),
        ];
        for entry in self.minis() {
            entry.add_to(&mut pieces, layout, MINI_SECTOR);
        }
        let minis = self.entries[0].len;
        pieces.push(Piece::Zeros(minis.next_multiple_of(self.sector) - minis));
        for entry in &self.entries[1..] {
            if entry.len >= MINI_LIMIT {
                entry.add_to(&mut pieces, layout, self.sector);
            }
        }
        // Taken from the end.
        pieces.reverse();
        pieces
    }

    /// The new file, whose streams are read from `source`.
    pub(super) fn open(&self, source: File) -> Rebuilt {
        Rebuilt {
            pieces: self.pieces(&source.layout),
            given: 0,
            source,
        }
    }
}

impl Entry {
    /// Adds its stream, in whole sectors of `unit` bytes.
    fn add_to(&self, pieces: &mut Vec<Piece>, layout: &Layout, unit: u64) {
        let Some(source) = layout.entry(self.source) else {
            return;
        };
        let head = if self.longer { INNER_HEADER } else { 0 };
        if self.longer {
            pieces.push(Piece::Stream(Cursor::part(source, 0, head)));
            pieces.push(Piece::Zeros(HEADER_GAP));
        }
        pieces.push(Piece::Stream(Cursor::part(source, head, source.len - head)));
        pieces.push(Piece::Zeros(self.len.next_multiple_of(unit) - self.len));
    }
}

enum Piece {
    Bytes(Vec<u8>),
    Zeros(u64),
    Stream(Cursor),
}

/// Reads the file of a [`Plan`].
pub(super) struct Rebuilt {
    source: File,
    /// What is still to be read, the next one last.
    pieces: Vec<Piece>,
    /// How much of the next one was read, where it is bytes.
    given: usize,
}

impl Read for Rebuilt {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while let Some(piece) = self.pieces.last_mut() {
            let count = match piece {
                Piece::Bytes(bytes) => super::rtf::give(bytes, &mut self.given, buffer),
                Piece::Zeros(left) => {
                    let count = usize::try_from(*left)
                        .unwrap_or(usize::MAX)
                        .min(buffer.len());
                    buffer[..count].fill(0);
                    *left -= count as u64;
                    count
                }
                Piece::Stream(cursor) => self.source.read(cursor, buffer)?,
            };
            if count > 0 {
                return Ok(count);
            }
            self.pieces.pop();
            self.given = 0;
        }
        Ok(0)
    }
}
