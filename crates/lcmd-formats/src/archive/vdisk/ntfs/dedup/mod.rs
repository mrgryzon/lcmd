//! Files of volumes deduplicated by Windows Server (Data Deduplication), read
//! one chunk at a time from the chunk store of the volume.
//!
//! There is no public specification. The layout below is what a volume
//! deduplicated by Windows Server 2025 holds (optimized, then garbage
//! collected), worked out from its bytes and checked by reading every file
//! of it with the SHA-256 Windows gave (`ntfs-dedup-win.img` is a part of
//! it; volumes of other Windows versions have not been tried). The design
//! paper of Microsoft's primary data deduplication
//! (El-Shimi et al., USENIX ATC 2012: variable-size chunks of 32 to 128 KiB
//! compressed on their own, kept in container files of a chunk store; a
//! stream map per file listing its chunks) names the parts. All numbers are
//! little-endian.
//!
//! - A deduplicated file carries the reparse tag `IO_REPARSE_TAG_DEDUP`; its
//!   unnamed data stream is sparse and gives only its size. The reparse data
//!   ([`Pointer`]) is a 16-bit version (0x0103) and its own length, a record
//!   `FeRp` of tagged fields, and a CRC-32 of all of that. A record is its
//!   magic, the CRC-32 of the rest of it, its length, 2 reserved bytes, the
//!   number of its fields and, per field, a type (16 bits), a length (16
//!   bits) and where its value lies in the record (32 bits). `FeRp` holds the
//!   chunk store (a GUID, type 0x0C), the size of the file (type 6), a time,
//!   and two records as values of type 0x0D: `RbRp` (an identifier, unused
//!   here) and `DdRp`, whose 64-byte value says where the stream map of the
//!   file lies (a chunk reference, below), how many bytes it stores, the
//!   first 16 bytes of its hash and the size of the file.
//! - The chunk store is the folder `System Volume
//!   Information\Dedup\ChunkStore\{GUID}.ddp` of the volume; its `Data`
//!   folder holds the data containers, its `Stream` folder the stream
//!   containers, each named `IIIIIIII.GGGGGGGG.ccc` (container number and
//!   generation in hex; the `.cd` files beside them list the offsets of the
//!   chunks and are not needed).
//! - A chunk reference is 16 bytes: the number of the chunk in its container
//!   (from 1), the container number, the offset of the chunk in the
//!   container (32 bits) and the container generation.
//! - A container starts with its header (`Cthr`: version, a sequence number,
//!   4 reserved bytes, its number and generation, the number of its chunks;
//!   copies at 0x1000 and 0x2000), two copies of its redirection table
//!   (`Rrtl` at 0x3000 and 0x4000: version, number of entries, entry length
//!   8, 16 bytes not needed, then per entry a chunk number and where that
//!   chunk lies now, by chunk number), then its chunks from 0x5000. A chunk
//!   whose reference points elsewhere (it moved when the container was
//!   compacted) is found through the redirection table; a reference to a
//!   generation that is gone reads the newest generation of the container.
//! - A chunk is a header (`Ckhr`: version, its number, its stored length,
//!   its kind (16 bits: 1 data, 2 stream map, 4 padding) and the length of
//!   the kind's part (16 bits), 12 bytes not needed, the kind's part, a
//!   16-byte checksum lcmd does not check) and its stored bytes, padded to 8
//!   bytes. The part of a data chunk is its compression (two 32-bit words:
//!   0 and 0 stored, 2 and 2 plain LZ77 of [MS-XCA], [`super::lz77`]) and the
//!   hash of its data; that of a stream map has the first 16 bytes of the
//!   map's hash at 0x18.
//! - The hash of a chunk is the first 32 bytes of the SHA-512 of its data.
//! - A stream map is a chunk of a stream container, stored as it is: `Smap`,
//!   a version, then 64 bytes per chunk of the file, in order: its chunk
//!   reference, where it ends in the file (64 bits), its hash, and its stored
//!   length (64 bits).
//!
//! The chunk store is hostile input. The stream map is read an entry at a
//! time (found by a binary search on where the entries end, checked against
//! their neighbours) and is never held in memory. Chunks hold at most
//! [`MAX_DATA`] bytes, redirection tables at most [`MAX_REDIRECTS`] entries
//! and stream maps [`MAX_ENTRIES`]; every offset is checked, and every chunk
//! must match the hash its header and its entry in the stream map store (the
//! hash of a stream map itself is not one lcmd can compute: its length, kind,
//! the hash its header and the reparse point give and its entries are
//! checked instead). A missing or damaged chunk store makes the file fail to
//! read with a message; the listing and other files are not touched.
use std::io;

use sha2::{Digest, Sha512};

use crate::i18n::gettext;

use super::super::{le16, le32, le64};
use super::lz77;

/// A record of tagged fields: its header, and one field.
const RECORD_HEADER: usize = 16;
const FIELD: usize = 8;
/// Types of the fields of a record.
const TYPE_U64: u16 = 0x06;
const TYPE_GUID: u16 = 0x0C;
const TYPE_RECORD: u16 = 0x0D;
/// The bytes of the value in `DdRp` that says where the stream map lies.
const MAP_POINTER: usize = 0x40;
/// The start of a container header that is checked.
const CONTAINER_HEADER: usize = 0x18;
/// Where the copies of the redirection table lie, the length of its header
/// and of an entry.
const REDIRECT_TABLES: [u64; 2] = [0x3000, 0x4000];
const REDIRECT_HEADER_BYTES: usize = 0x20;
const REDIRECT_HEADER: u64 = REDIRECT_HEADER_BYTES as u64;
const REDIRECT: u64 = 8;
/// The start of a chunk header, and the bytes after the kind's part.
const CHUNK_START_BYTES: usize = 0x20;
const CHUNK_START: u64 = CHUNK_START_BYTES as u64;
const CHUNK_CHECKSUM: u64 = 0x10;
/// Chunk kinds and the bytes of their parts that are read.
const KIND_DATA: u16 = 1;
const KIND_MAP: u16 = 2;
const DATA_PART: usize = 0x28;
const MAP_PART: usize = 0x38;
/// The longest part of a chunk header.
const MAX_PART: u16 = 0x1000;
/// The bytes of the header of a stream map and of an entry.
const MAP_HEADER_BYTES: usize = 8;
const MAP_HEADER: u64 = MAP_HEADER_BYTES as u64;
const ENTRY_BYTES: usize = 0x40;
const ENTRY: u64 = ENTRY_BYTES as u64;
/// Most bytes of the data of a chunk (Windows makes chunks of at most
/// 128 KiB; twice that leaves room).
pub(crate) const MAX_DATA: u32 = 256 * 1024;
/// Most entries of a redirection table (512 KiB in memory).
pub(crate) const MAX_REDIRECTS: u32 = 1 << 16;
/// Most entries of a stream map (64 MiB on the disk; files of 64 GiB and
/// more at 64 KiB a chunk).
pub(crate) const MAX_ENTRIES: u64 = 1 << 20;
/// Containers whose header and redirection table are kept.
const KEPT_CONTAINERS: usize = 4;

const BAD_POINTER: &str = crate::n_!("the reparse point of a deduplicated NTFS file is damaged");
pub(crate) const BAD_CONTAINER: &str =
    crate::n_!("a container of the chunk store of a deduplicated NTFS file is damaged");
const BAD_MAP: &str = crate::n_!("the stream map of a deduplicated NTFS file is damaged");
const BAD_CHUNK: &str = crate::n_!("a chunk of a deduplicated NTFS file is damaged");
const BAD_HASH: &str = crate::n_!("a chunk of a deduplicated NTFS file does not match its hash");
/// For the driver: a missing chunk store or container.
pub(crate) const MISSING_STORE: &str =
    crate::n_!("the chunk store of a deduplicated NTFS file is missing");
pub(crate) const MISSING_CONTAINER: &str =
    crate::n_!("a container of the chunk store of a deduplicated NTFS file is missing");

pub(crate) fn invalid_data(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, gettext(reason))
}

/// The two folders of a chunk store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    /// `Data`: the chunks of files.
    Data,
    /// `Stream`: the stream maps.
    Stream,
}

/// A container: its number and generation (its file name).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Container {
    pub(crate) id: u32,
    pub(crate) generation: u32,
}

impl Container {
    /// The container a file of a chunk store folder is, by its name
    /// (`IIIIIIII.GGGGGGGG.ccc`, hex digits in any case).
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        let lower = name.to_ascii_lowercase();
        let stem = lower.strip_suffix(".ccc")?;
        let (id, generation) = stem.split_once('.')?;
        let number = |text: &str| {
            (text.len() == 8 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
                .then(|| u32::from_str_radix(text, 16).ok())
                .flatten()
        };
        Some(Self {
            id: number(id)?,
            generation: number(generation)?,
        })
    }
}

/// Reads the containers of a chunk store.
pub(crate) trait Store {
    /// The container to read for `container` of the folder `kind`: itself,
    /// else the newest later generation of its number; an error when there
    /// is none.
    fn locate(&mut self, kind: Kind, container: Container) -> io::Result<Container>;
    /// The bytes of the container `container` of the folder `kind`; an error
    /// when it is missing.
    fn size(&mut self, kind: Kind, container: Container) -> io::Result<u64>;
    /// Copies the bytes at `at` of the container into `out` (inside its
    /// size).
    fn read(&mut self, kind: Kind, container: Container, at: u64, out: &mut [u8])
    -> io::Result<()>;
}

/// Where a chunk lies: its container, its number there and its offset
/// (where it was written; it may have moved since).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChunkRef {
    container: Container,
    number: u32,
    offset: u32,
}

impl ChunkRef {
    /// The 16-byte reference at the start of `bytes`.
    fn parse(bytes: &[u8]) -> Self {
        Self {
            number: le32(bytes, 0),
            container: Container {
                id: le32(bytes, 4),
                generation: le32(bytes, 12),
            },
            offset: le32(bytes, 8),
        }
    }
}

/// A record of tagged fields whose bounds and checksum were checked.
struct Record<'a> {
    bytes: &'a [u8],
    fields: usize,
}

impl<'a> Record<'a> {
    /// The record `magic` at the start of `bytes`: `None` unless it lies
    /// inside, its fields lie inside it and its CRC-32 matches.
    fn parse(bytes: &'a [u8], magic: [u8; 4]) -> Option<Self> {
        if bytes.len() < RECORD_HEADER || bytes[..4] != magic[..] {
            return None;
        }
        let len = usize::try_from(le32(bytes, 8)).ok()?;
        let bytes = bytes.get(..len).filter(|_| len >= RECORD_HEADER)?;
        let fields = usize::from(le16(bytes, 14));
        if crc32fast::hash(&bytes[8..]) != le32(bytes, 4) || fields > (len - RECORD_HEADER) / FIELD
        {
            return None;
        }
        let record = Self { bytes, fields };
        (0..fields)
            .all(|index| record.field(index).is_some())
            .then_some(record)
    }

    /// The type and value of the field `index` (below the number of
    /// fields): `None` when its value lies outside the record.
    fn field(&self, index: usize) -> Option<(u16, &'a [u8])> {
        let at = RECORD_HEADER + index * FIELD;
        let kind = le16(self.bytes, at);
        let len = usize::from(le16(self.bytes, at + 2));
        let start = usize::try_from(le32(self.bytes, at + 4)).ok()?;
        let value = self.bytes.get(start..start.checked_add(len)?)?;
        Some((kind, value))
    }

    /// The values of its fields of type `kind`, in order (checked by
    /// [`Self::parse`]).
    fn values(&self, kind: u16) -> impl Iterator<Item = &'a [u8]> + '_ {
        (0..self.fields)
            .filter_map(|index| self.field(index))
            .filter(move |&(found, _)| found == kind)
            .map(|(_, value)| value)
    }
}

/// What the reparse point of a deduplicated file says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pointer {
    /// The size of the file.
    pub(crate) size: u64,
    /// The chunk store (a GUID, as stored).
    pub(crate) store: [u8; 16],
    /// Where the stream map lies, the bytes it stores and the start of its
    /// hash.
    map: ChunkRef,
    map_len: u32,
    map_hash: [u8; 16],
}

impl Pointer {
    /// The pointer of the reparse point `data` (the whole
    /// `REPARSE_DATA_BUFFER`, its 8-byte header first).
    ///
    /// Reparse data without a `FeRp` record is a layout lcmd does not know
    /// (that of an older Windows): unsupported, not damaged.
    pub(crate) fn parse(data: &[u8]) -> io::Result<Self> {
        let length = data.get(4..6).map_or(0, |bytes| {
            usize::from(u16::from_le_bytes([bytes[0], bytes[1]]))
        });
        let body = data
            .get(8..8 + length)
            .filter(|body| body.get(4..8) == Some(b"FeRp"))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    // Translators: deduplicated by Windows Server's Data
                    // Deduplication; the reparse point says where the data is.
                    gettext(
                        "NTFS deduplicated files whose reparse point has an unknown layout are not supported",
                    ),
                )
            })?;
        Self::parse_body(body).ok_or_else(|| invalid_data(BAD_POINTER))
    }

    /// The pointer of the reparse data `body` that holds a `FeRp` record.
    fn parse_body(body: &[u8]) -> Option<Self> {
        let (head, checksum) = body.split_at(body.len().checked_sub(4)?);
        if usize::from(le16(head, 2)) != body.len() || crc32fast::hash(head) != le32(checksum, 0) {
            return None;
        }
        let outer = Record::parse(&head[4..], *b"FeRp")?;
        let store = outer.values(TYPE_GUID).find(|value| value.len() == 16)?;
        let size = outer.values(TYPE_U64).find(|value| value.len() == 8)?;
        let size = le64(size, 0);
        let inner = outer
            .values(TYPE_RECORD)
            .find_map(|value| Record::parse(value, *b"DdRp"))?;
        let map = inner
            .values(TYPE_RECORD)
            .find(|value| value.len() >= MAP_POINTER)?;
        if le64(map, 0x30) != size {
            return None;
        }
        let mut pointer = Self {
            size,
            store: [0; 16],
            map: ChunkRef::parse(map),
            map_len: le32(map, 0x18),
            map_hash: [0; 16],
        };
        pointer.store.copy_from_slice(store);
        pointer.map_hash.copy_from_slice(&map[0x20..0x30]);
        Some(pointer)
    }
}

/// The header and redirection table of a container.
#[derive(Debug)]
struct ContainerInfo {
    kind: Kind,
    /// The container references name, and the one read for it.
    named: Container,
    file: Container,
    size: u64,
    /// Chunk numbers and where their chunks lie now, by number (read when
    /// first needed).
    redirects: Option<Vec<(u32, u32)>>,
}

impl ContainerInfo {
    /// Where the chunk `number` lies now, by the redirection table.
    fn redirect(&mut self, store: &mut dyn Store, number: u32) -> io::Result<Option<u64>> {
        if self.redirects.is_none() {
            self.redirects = Some(read_redirects(store, self.kind, self.file, self.size)?);
        }
        let redirects = self.redirects.as_deref().unwrap_or_default();
        Ok(redirects
            .binary_search_by_key(&number, |&(found, _)| found)
            .ok()
            .map(|index| u64::from(redirects[index].1)))
    }
}

/// One entry of a stream map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    chunk: ChunkRef,
    /// Where the chunk ends in the file.
    end: u64,
    hash: [u8; 32],
    stored: u64,
}

/// The header of a chunk: where its stored bytes start, how many there
/// are, and the part of its kind that is read.
struct ChunkHeader {
    data_at: u64,
    stored: u32,
    part: [u8; MAP_PART],
}

/// How a data chunk stores its data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Compression {
    Stored,
    Lz77,
}

/// The data of a deduplicated file.
#[derive(Debug)]
pub(crate) struct DedupStream {
    size: u64,
    /// The stream container of the stream map, and where its entries start.
    map: Container,
    entries_at: u64,
    entries: u64,
    /// The entry looked at last, its index and where its chunk starts.
    entry: Option<(u64, Entry, u64)>,
    /// The chunk read last: the index of its entry and its data.
    cached: Option<(u64, Vec<u8>)>,
    /// The stored bytes of the chunk read last (reused).
    input: Vec<u8>,
    containers: Vec<ContainerInfo>,
}

impl DedupStream {
    /// Opens the deduplicated file `size` bytes long whose reparse point
    /// says `pointer`: reads and checks the header of its stream map and its
    /// last entry.
    pub(crate) fn open(pointer: Pointer, size: u64, store: &mut dyn Store) -> io::Result<Self> {
        if pointer.size != size {
            return Err(invalid_data(BAD_POINTER));
        }
        let mut stream = Self {
            size,
            map: pointer.map.container,
            entries_at: 0,
            entries: 0,
            entry: None,
            cached: None,
            input: Vec::new(),
            containers: Vec::new(),
        };
        let (file, header) = stream.chunk_header(store, Kind::Stream, pointer.map)?;
        if header.stored != pointer.map_len
            || header.part[0x18..0x28] != pointer.map_hash
            || u64::from(header.stored) < MAP_HEADER
        {
            return Err(invalid_data(BAD_MAP));
        }
        let mut magic = [0; MAP_HEADER_BYTES];
        store.read(Kind::Stream, file, header.data_at, &mut magic)?;
        let bytes = u64::from(header.stored) - MAP_HEADER;
        let entries = bytes / ENTRY;
        if magic[..4] != *b"Smap" || !bytes.is_multiple_of(ENTRY) {
            return Err(invalid_data(BAD_MAP));
        }
        if entries > MAX_ENTRIES {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                // Translators: a chunk is a piece of a file (32 to 128 KiB)
                // kept once on a deduplicated NTFS volume.
                gettext("deduplicated NTFS files of more than a million chunks are not supported"),
            ));
        }
        // One entry per chunk, each at least a byte: none for an empty file.
        if entries > size || (entries == 0) != (size == 0) {
            return Err(invalid_data(BAD_MAP));
        }
        stream.map = file;
        stream.entries_at = header.data_at + MAP_HEADER;
        stream.entries = entries;
        if entries > 0 && stream.entry(store, entries - 1)?.end != size {
            return Err(invalid_data(BAD_MAP));
        }
        Ok(stream)
    }

    /// Copies the bytes at `position` of the file into `out`, up to the end
    /// of their chunk, and returns how many it copied (0 at the end).
    pub(crate) fn read_at(
        &mut self,
        store: &mut dyn Store,
        position: u64,
        out: &mut [u8],
    ) -> io::Result<usize> {
        if position >= self.size || out.is_empty() {
            return Ok(0);
        }
        let (index, entry, start) = self.find(store, position)?;
        let data = self.chunk(store, index, entry, start)?;
        // Inside the chunk (checked by `find`), which is at most 256 KiB.
        let into = usize::try_from(position - start).unwrap_or(0);
        let count = data.len().saturating_sub(into).min(out.len());
        out[..count].copy_from_slice(&data[into..into + count]);
        Ok(count)
    }

    /// The entry `index` of the stream map (below the number of entries).
    fn entry(&self, store: &mut dyn Store, index: u64) -> io::Result<Entry> {
        let mut bytes = [0; ENTRY_BYTES];
        // Below `MAX_ENTRIES` entries inside the map: no overflow.
        store.read(
            Kind::Stream,
            self.map,
            self.entries_at + index * ENTRY,
            &mut bytes,
        )?;
        let mut hash = [0; 32];
        hash.copy_from_slice(&bytes[0x18..0x38]);
        Ok(Entry {
            chunk: ChunkRef::parse(&bytes),
            end: le64(&bytes, 0x10),
            hash,
            stored: le64(&bytes, 0x38),
        })
    }

    /// The entry of the chunk that holds `position` (below the size), its
    /// index and where its chunk starts, checked against the entry before
    /// it.
    fn find(&mut self, store: &mut dyn Store, position: u64) -> io::Result<(u64, Entry, u64)> {
        let holds = |start: u64, entry: &Entry| start <= position && position < entry.end;
        if let Some(found) = self.entry.filter(|(_, entry, start)| holds(*start, entry)) {
            return Ok(found);
        }
        // Reading on: the next entry; else the first entry that ends after
        // the position.
        let next = self
            .entry
            .filter(|&(index, entry, _)| index + 1 < self.entries && position >= entry.end)
            .map(|(index, entry, _)| (index + 1, entry.end));
        let (index, start) = match next {
            Some((index, start)) if holds(start, &self.entry(store, index)?) => (index, start),
            _ => {
                let (mut low, mut high) = (0, self.entries);
                while low < high {
                    let middle = low + (high - low) / 2;
                    if self.entry(store, middle)?.end > position {
                        high = middle;
                    } else {
                        low = middle + 1;
                    }
                }
                if low >= self.entries {
                    return Err(invalid_data(BAD_MAP));
                }
                let start = if low == 0 {
                    0
                } else {
                    self.entry(store, low - 1)?.end
                };
                (low, start)
            }
        };
        let entry = self.entry(store, index)?;
        if entry.end > self.size
            || entry.end - start.min(entry.end) > u64::from(MAX_DATA)
            || entry.stored > u64::from(MAX_DATA)
            || !holds(start, &entry)
        {
            return Err(invalid_data(BAD_MAP));
        }
        self.entry = Some((index, entry, start));
        Ok((index, entry, start))
    }

    /// The data of the chunk of the entry `index`, read and checked unless
    /// it is the one read last.
    fn chunk(
        &mut self,
        store: &mut dyn Store,
        index: u64,
        entry: Entry,
        start: u64,
    ) -> io::Result<&[u8]> {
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
            self.load(store, entry, start, &mut bytes)?;
            self.cached = Some((index, bytes));
        }
        Ok(self.cached.as_ref().map_or(&[][..], |(_, bytes)| bytes))
    }

    /// Reads the chunk of `entry` (which starts at `start` of the file) into
    /// `bytes` and checks it.
    fn load(
        &mut self,
        store: &mut dyn Store,
        entry: Entry,
        start: u64,
        bytes: &mut Vec<u8>,
    ) -> io::Result<()> {
        let (file, header) = self.chunk_header(store, Kind::Data, entry.chunk)?;
        let compression = match (le32(&header.part, 0), le32(&header.part, 4)) {
            (0, 0) => Compression::Stored,
            (2, 2) => Compression::Lz77,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    // Translators: a chunk is a piece of a file kept once
                    // on a deduplicated NTFS volume.
                    gettext(
                        "deduplicated NTFS files whose chunks are compressed in an unknown way are not supported",
                    ),
                ));
            }
        };
        if u64::from(header.stored) != entry.stored || header.part[8..0x28] != entry.hash {
            return Err(invalid_data(BAD_CHUNK));
        }
        // At most `MAX_DATA` bytes each (checked by `find`).
        let len = usize::try_from(entry.end - start).unwrap_or(0);
        let stored = usize::try_from(header.stored).unwrap_or(0);
        bytes.clear();
        bytes.resize(len, 0);
        if compression == Compression::Stored {
            if stored != len {
                return Err(invalid_data(BAD_CHUNK));
            }
            store.read(Kind::Data, file, header.data_at, bytes)?;
        } else {
            self.input.clear();
            self.input.resize(stored, 0);
            store.read(Kind::Data, file, header.data_at, &mut self.input)?;
            lz77::decompress(&self.input, bytes).map_err(|_| invalid_data(BAD_CHUNK))?;
        }
        if Sha512::digest(&bytes[..])[..32] != entry.hash {
            return Err(invalid_data(BAD_HASH));
        }
        Ok(())
    }

    /// The header of the chunk `chunk` of the folder `kind`, and the
    /// container it lies in: where the reference says, else where the
    /// redirection table of the container says it moved.
    fn chunk_header(
        &mut self,
        store: &mut dyn Store,
        kind: Kind,
        chunk: ChunkRef,
    ) -> io::Result<(Container, ChunkHeader)> {
        let info = self.container(store, kind, chunk.container)?;
        let (file, size) = (info.file, info.size);
        let mut at = u64::from(chunk.offset);
        if !is_chunk(store, kind, file, size, at, chunk.number)? {
            at = match info.redirect(store, chunk.number)? {
                Some(moved) if is_chunk(store, kind, file, size, moved, chunk.number)? => moved,
                _ => return Err(invalid_data(BAD_CONTAINER)),
            };
        }
        let mut start = [0; CHUNK_START_BYTES];
        store.read(kind, file, at, &mut start)?;
        // Stream maps are bounded by their container (and their number of
        // entries, by `open`).
        let (wanted, part, limit, bad) = if kind == Kind::Stream {
            (KIND_MAP, MAP_PART, u32::MAX, BAD_MAP)
        } else {
            (KIND_DATA, DATA_PART, MAX_DATA, BAD_CHUNK)
        };
        let stored = le32(&start, 0x0C);
        let part_len = le16(&start, 0x12);
        let data_at = at + CHUNK_START + u64::from(part_len) + CHUNK_CHECKSUM;
        if le16(&start, 0x10) != wanted
            || usize::from(part_len) < part
            || part_len > MAX_PART
            || stored > limit
            || data_at
                .checked_add(u64::from(stored))
                .is_none_or(|end| end > size)
        {
            return Err(invalid_data(bad));
        }
        let mut header = ChunkHeader {
            data_at,
            stored,
            part: [0; MAP_PART],
        };
        store.read(kind, file, at + CHUNK_START, &mut header.part[..part])?;
        Ok((file, header))
    }

    /// The header and redirection table of a container, read once (a few
    /// are kept).
    fn container(
        &mut self,
        store: &mut dyn Store,
        kind: Kind,
        container: Container,
    ) -> io::Result<&mut ContainerInfo> {
        if let Some(index) = self
            .containers
            .iter()
            .position(|info| info.kind == kind && info.named == container)
        {
            // The one used last goes to the end.
            let info = self.containers.remove(index);
            self.containers.push(info);
        } else {
            let info = read_container(store, kind, container)?;
            if self.containers.len() >= KEPT_CONTAINERS {
                self.containers.remove(0);
            }
            self.containers.push(info);
        }
        self.containers
            .last_mut()
            .ok_or_else(|| invalid_data(BAD_CONTAINER))
    }
}

/// Whether a chunk header with the magic `Ckhr` and the number `number`
/// lies at `at` of the container `file` (`size` bytes).
fn is_chunk(
    store: &mut dyn Store,
    kind: Kind,
    file: Container,
    size: u64,
    at: u64,
    number: u32,
) -> io::Result<bool> {
    if at.checked_add(CHUNK_START).is_none_or(|end| end > size) {
        return Ok(false);
    }
    let mut start = [0; 12];
    store.read(kind, file, at, &mut start)?;
    Ok(start[..4] == *b"Ckhr" && le32(&start, 8) == number)
}

/// Reads and checks the header of the container `named` of the folder
/// `kind` (or of the newest generation of its number).
fn read_container(
    store: &mut dyn Store,
    kind: Kind,
    named: Container,
) -> io::Result<ContainerInfo> {
    let file = store.locate(kind, named)?;
    let size = store.size(kind, file)?;
    if size < CONTAINER_HEADER as u64 {
        return Err(invalid_data(BAD_CONTAINER));
    }
    let mut raw = [0; CONTAINER_HEADER];
    store.read(kind, file, 0, &mut raw)?;
    if raw[..4] != *b"Cthr" || le32(&raw, 0x10) != file.id || le32(&raw, 0x14) != file.generation {
        return Err(invalid_data(BAD_CONTAINER));
    }
    Ok(ContainerInfo {
        kind,
        named,
        file,
        size,
        redirects: None,
    })
}

/// The redirection table of the container `file` (`size` bytes): the
/// entries of both copies, by chunk number (those of the first copy where
/// both have a number). A copy without its magic is left out; one with it
/// must be whole and in order.
fn read_redirects(
    store: &mut dyn Store,
    kind: Kind,
    file: Container,
    size: u64,
) -> io::Result<Vec<(u32, u32)>> {
    let bad = || invalid_data(BAD_CONTAINER);
    let mut redirects: Vec<(u32, u32)> = Vec::new();
    for table in REDIRECT_TABLES {
        if table + REDIRECT_HEADER > size {
            continue;
        }
        let mut head = [0; REDIRECT_HEADER_BYTES];
        store.read(kind, file, table, &mut head)?;
        if head[..4] != *b"Rrtl" {
            continue;
        }
        let count = le32(&head, 0x08);
        let bytes = u64::from(count) * REDIRECT;
        if count > MAX_REDIRECTS
            || u64::from(le32(&head, 0x0C)) != REDIRECT
            || table + REDIRECT_HEADER + bytes > size
        {
            return Err(bad());
        }
        // At most 512 KiB.
        let mut entries = vec![0; usize::try_from(bytes).map_err(|_| bad())?];
        store.read(kind, file, table + REDIRECT_HEADER, &mut entries)?;
        let mut last = None;
        for pair in entries.as_chunks::<8>().0 {
            let (number, at) = (le32(pair, 0), le32(pair, 4));
            // In order, without repeats.
            if last.is_some_and(|last| last >= number) {
                return Err(bad());
            }
            last = Some(number);
            redirects.push((number, at));
        }
    }
    // Stable: the first copy's entry comes first and stays.
    redirects.sort_by_key(|&(number, _)| number);
    redirects.dedup_by_key(|&mut (number, _)| number);
    Ok(redirects)
}

#[cfg(test)]
pub(crate) mod tests;
