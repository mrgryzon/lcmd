//! Tests of deduplicated files: the reparse point of a file Windows Server
//! 2025 deduplicated, and chunk stores built in memory in the same layout
//! (containers, redirection tables, chunks compressed with the test plain
//! LZ77 compressor or stored, stream maps), read back, damaged and fuzzed.
#![allow(clippy::cast_possible_truncation)]

use std::collections::HashMap;

use proptest::prelude::*;

use super::super::lz77::tests::compress;
use super::*;

pub(crate) const GUID: [u8; 16] = [
    0x78, 0x56, 0x34, 0x12, 0xBC, 0x9A, 0xF0, 0xDE, 0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF,
];
/// Where the chunks of a container start.
const CHUNKS: usize = 0x5000;
/// The stream container of the maps (Windows numbers them from 0x10000).
const MAPS: Container = Container {
    id: 0x1_0000,
    generation: 0x1_0000,
};
const DATA1: Container = Container {
    id: 1,
    generation: 1,
};
/// The bytes of a data chunk header (before its stored bytes).
const DATA_HEADER: usize = 0x58;

/// The reparse point of `text1.txt` of the Windows Server 2025 sample
/// (3968895 bytes, its stream map the first chunk of stream container
/// 0x10000, generation 0x10000).
const WINDOWS_POINTER: [&str; 13] = [
    "13000080800100000301800146655270bf55efdd78010000000009000a000400",
    "5c0000000a000400580000000c001000600000000b0008007000000006000800",
    "78000000050004008000000009000400840000000d007c00880000000d007400",
    "040100000000000001000000f5c8d852b4640744aa1b1d905129102637d98665",
    "e78add017f8f3c00000000000100000000000000526252706e53599c7c000000",
    "000008000a000400500000000900040054000000090004005800000006000800",
    "5c00000006000800640000000c0010006c000000000000000000000000000000",
    "00000000010000000c0000000000000000000000000000000100000000000100",
    "53a9b00c79e30f4ace36347743bf3b15446452705dfe0ea47400000000000300",
    "0a000400280000000e0008002c0000000d004000340000000100000001000000",
    "000001000100000000000100005000000000010001000000881e0000c80a0000",
    "0000000004ab9f5239593959889f09589b0d5db27f8f3c000000000000000000",
    "00000000f9800055",
];

fn windows_pointer() -> Vec<u8> {
    let hex: String = WINDOWS_POINTER.concat();
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect()
}

/// The hash of a chunk: the first 32 bytes of its SHA-512.
pub(crate) fn chunk_hash(data: &[u8]) -> [u8; 32] {
    let mut hash = [0; 32];
    hash.copy_from_slice(&Sha512::digest(data)[..32]);
    hash
}

/// A record of tagged fields: `magic`, then `fields` (type, value), the
/// values after the table, each at a multiple of 4.
pub(crate) fn record(magic: [u8; 4], fields: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut values = Vec::new();
    let mut table = Vec::new();
    let start = RECORD_HEADER + FIELD * fields.len();
    for (kind, value) in fields {
        table.extend_from_slice(&kind.to_le_bytes());
        table.extend_from_slice(&(value.len() as u16).to_le_bytes());
        table.extend_from_slice(&((start + values.len()) as u32).to_le_bytes());
        values.extend_from_slice(value);
        values.resize(values.len().next_multiple_of(4), 0);
    }
    let mut out = magic.to_vec();
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&((start + values.len()) as u32).to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&(fields.len() as u16).to_le_bytes());
    out.extend(table);
    out.extend(values);
    seal(&mut out);
    out
}

/// Sets the CRC-32 of a record.
fn seal(record: &mut [u8]) {
    let crc = crc32fast::hash(&record[8..]);
    record[4..8].copy_from_slice(&crc.to_le_bytes());
}

/// A chunk reference.
fn reference(container: Container, number: u32, offset: u32) -> Vec<u8> {
    [number, container.id, offset, container.generation]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

/// Where a stream map lies, for a reparse point.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MapPlace {
    pub(crate) container: Container,
    pub(crate) number: u32,
    pub(crate) offset: u32,
    pub(crate) stored: u32,
    pub(crate) hash: [u8; 16],
}

/// The reparse point (`REPARSE_DATA_BUFFER`) of a deduplicated file of
/// `size` bytes whose stream map lies at `map`, laid out as Windows Server
/// 2025 writes it.
pub(crate) fn pointer_bytes(size: u64, map: MapPlace) -> Vec<u8> {
    let u32_value = |value: u32| value.to_le_bytes().to_vec();
    let id = || {
        let mut id = map.number.to_le_bytes().to_vec();
        id.extend_from_slice(&map.container.id.to_le_bytes());
        id
    };
    let mut place = reference(map.container, map.number, map.offset);
    place.extend_from_slice(&1_u32.to_le_bytes());
    place.extend_from_slice(&0x1000_u32.to_le_bytes());
    place.extend_from_slice(&map.stored.to_le_bytes());
    place.extend_from_slice(&[0; 4]);
    place.extend_from_slice(&map.hash);
    place.extend_from_slice(&size.to_le_bytes());
    place.extend_from_slice(&[0; 8]);
    let dd = record(
        *b"DdRp",
        &[(0x0A, u32_value(1)), (0x0E, id()), (TYPE_RECORD, place)],
    );
    let rb = record(
        *b"RbRp",
        &[
            (0x0A, u32_value(1)),
            (0x09, u32_value(12)),
            (0x09, u32_value(0)),
            (TYPE_U64, vec![0; 8]),
            (TYPE_U64, id()),
            (TYPE_GUID, vec![0x5A; 16]),
        ],
    );
    let fe = record(
        *b"FeRp",
        &[
            (0x0A, u32_value(1)),
            (0x0A, u32_value(0)),
            (TYPE_GUID, GUID.to_vec()),
            (0x0B, vec![0x11; 8]),
            (TYPE_U64, size.to_le_bytes().to_vec()),
            (0x05, u32_value(1)),
            (0x09, u32_value(0)),
            (TYPE_RECORD, rb),
            (TYPE_RECORD, dd),
        ],
    );
    let mut body = 0x0103_u16.to_le_bytes().to_vec();
    body.extend_from_slice(&((4 + fe.len() + 4) as u16).to_le_bytes());
    body.extend(fe);
    let crc = crc32fast::hash(&body);
    body.extend_from_slice(&crc.to_le_bytes());
    let mut out = 0x8000_0013_u32.to_le_bytes().to_vec();
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.extend_from_slice(&[0; 2]);
    out.extend(body);
    out
}

/// A chunk: its header (the kind's part `part`) and its stored bytes,
/// padded to 8 bytes.
fn chunk_bytes(number: u32, kind: u16, part: &[u8], stored: &[u8]) -> Vec<u8> {
    let mut out = b"Ckhr".to_vec();
    out.extend_from_slice(&0x0103_0301_u32.to_le_bytes());
    out.extend_from_slice(&number.to_le_bytes());
    out.extend_from_slice(&(stored.len() as u32).to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&(part.len() as u16).to_le_bytes());
    for _ in 0..3 {
        out.extend_from_slice(&8_u32.to_le_bytes());
    }
    out.extend_from_slice(part);
    out.extend_from_slice(&[0x77; 16]);
    out.extend_from_slice(stored);
    out.resize(out.len().next_multiple_of(8), 0);
    out
}

/// A data chunk: compressed when `compress` and the data shrinks.
pub(crate) fn data_chunk(number: u32, data: &[u8], compressed: bool) -> Vec<u8> {
    let packed = compressed
        .then(|| compress(data))
        .filter(|packed| packed.len() < data.len());
    let mut part = Vec::new();
    let code: u32 = if packed.is_some() { 2 } else { 0 };
    part.extend_from_slice(&code.to_le_bytes());
    part.extend_from_slice(&code.to_le_bytes());
    part.extend_from_slice(&chunk_hash(data));
    chunk_bytes(number, KIND_DATA, &part, packed.as_deref().unwrap_or(data))
}

/// A stream map chunk holding `map`, and the start of its hash.
fn map_chunk(number: u32, map: &[u8]) -> (Vec<u8>, [u8; 16]) {
    let mut hash = [0; 16];
    hash.copy_from_slice(&Sha512::digest(map)[..16]);
    let mut part = vec![0; 0x18];
    part.extend_from_slice(&hash);
    part.extend_from_slice(&[0; 16]);
    (chunk_bytes(number, KIND_MAP, &part, map), hash)
}

/// A container: header, redirection tables (`redirects`, by number) and
/// `chunks` from 0x5000.
pub(crate) fn container_bytes(
    container: Container,
    chunks: &[u8],
    count: u32,
    redirects: &[(u32, u32)],
) -> Vec<u8> {
    let mut out = vec![0; CHUNKS];
    let mut header = b"Cthr".to_vec();
    header.extend_from_slice(&0x0104_0401_u32.to_le_bytes());
    header.extend_from_slice(&1_u32.to_le_bytes());
    header.extend_from_slice(&[0; 4]);
    header.extend_from_slice(&container.id.to_le_bytes());
    header.extend_from_slice(&container.generation.to_le_bytes());
    header.extend_from_slice(&count.to_le_bytes());
    header.extend_from_slice(&(count + 1).to_le_bytes());
    for at in [0, 0x1000, 0x2000] {
        out[at..at + header.len()].copy_from_slice(&header);
    }
    let mut table = b"Rrtl".to_vec();
    table.extend_from_slice(&0x0103_0301_u32.to_le_bytes());
    table.extend_from_slice(&(redirects.len() as u32).to_le_bytes());
    table.extend_from_slice(&8_u32.to_le_bytes());
    table.extend_from_slice(&[0xFF; 16]);
    for &(number, at) in redirects {
        table.extend_from_slice(&number.to_le_bytes());
        table.extend_from_slice(&at.to_le_bytes());
    }
    for at in [0x3000, 0x4000] {
        out[at..at + table.len()].copy_from_slice(&table);
    }
    out.extend_from_slice(chunks);
    out
}

/// A chunk store in memory.
#[derive(Clone, Default)]
pub(crate) struct MemoryStore {
    pub(crate) files: HashMap<(Kind, Container), Vec<u8>>,
}

impl Store for MemoryStore {
    fn locate(&mut self, kind: Kind, container: Container) -> io::Result<Container> {
        if self.files.contains_key(&(kind, container)) {
            return Ok(container);
        }
        self.files
            .keys()
            .filter(|(found_kind, found)| {
                *found_kind == kind
                    && found.id == container.id
                    && found.generation > container.generation
            })
            .map(|&(_, found)| found)
            .max_by_key(|found| found.generation)
            .ok_or_else(|| invalid_data(MISSING_CONTAINER))
    }

    fn size(&mut self, kind: Kind, container: Container) -> io::Result<u64> {
        self.files
            .get(&(kind, container))
            .map(|bytes| bytes.len() as u64)
            .ok_or_else(|| invalid_data(MISSING_CONTAINER))
    }

    fn read(
        &mut self,
        kind: Kind,
        container: Container,
        at: u64,
        out: &mut [u8],
    ) -> io::Result<()> {
        let bytes = self
            .files
            .get(&(kind, container))
            .ok_or_else(|| invalid_data(MISSING_CONTAINER))?;
        let at = usize::try_from(at).map_err(|_| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        let from = bytes
            .get(at..at.saturating_add(out.len()))
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        out.copy_from_slice(from);
        Ok(())
    }
}

/// The lengths chunks are cut into, in turn.
const CUTS: [usize; 5] = [40_000, 70_000, 32_768, 100_000, 5_000];

/// A stream map entry.
fn entry_bytes(container: Container, number: u32, offset: u32, end: u64, data: &[u8]) -> Vec<u8> {
    let mut out = reference(container, number, offset);
    out.extend_from_slice(&end.to_le_bytes());
    out.extend_from_slice(&chunk_hash(data));
    out.extend_from_slice(&[0; 8]);
    out
}

/// Text that compresses.
pub(crate) fn text(len: usize) -> Vec<u8> {
    (0..)
        .flat_map(|n: u32| format!("line {n:05} of some text\n").into_bytes())
        .take(len)
        .collect()
}

/// A chunk store holding `files` (each chunk once; data containers of at
/// most two chunks, so files span several), and the reparse points of the
/// files. Chunks are compressed in turns (every third one stored).
pub(crate) fn build(files: &[Vec<u8>]) -> (MemoryStore, Vec<Vec<u8>>) {
    let mut store = MemoryStore::default();
    // Chunk: its container, number and offset, and its stored length.
    let mut known: HashMap<[u8; 32], (Container, u32, u32, u64)> = HashMap::new();
    let mut chunks: Vec<u8> = Vec::new();
    let mut id = 1;
    let mut in_container = 0;
    let mut maps = Vec::new();
    let flush = |store: &mut MemoryStore, chunks: &mut Vec<u8>, id: u32, count: u32| {
        let container = Container { id, generation: 1 };
        store.files.insert(
            (Kind::Data, container),
            container_bytes(container, chunks, count, &[]),
        );
        chunks.clear();
    };
    let mut count = 0;
    for data in files {
        let mut entries = Vec::new();
        let mut start = 0;
        let mut cut = 0;
        while start < data.len() {
            let len = CUTS[cut % CUTS.len()].min(data.len() - start);
            cut += 1;
            let piece = &data[start..start + len];
            let (container, number, offset, stored) =
                *known.entry(chunk_hash(piece)).or_insert_with(|| {
                    if in_container == 2 {
                        flush(&mut store, &mut chunks, id, in_container);
                        id += 1;
                        in_container = 0;
                    }
                    in_container += 1;
                    count += 1;
                    let offset = (CHUNKS + chunks.len()) as u32;
                    let chunk = data_chunk(in_container, piece, count % 3 != 0);
                    let stored = le32(&chunk, 0x0C);
                    chunks.extend(chunk);
                    (
                        Container { id, generation: 1 },
                        in_container,
                        offset,
                        u64::from(stored),
                    )
                });
            start += len;
            let mut entry = entry_bytes(container, number, offset, start as u64, piece);
            entry[0x38..].copy_from_slice(&stored.to_le_bytes());
            entries.push(entry);
        }
        maps.push((data.len() as u64, entries));
    }
    flush(&mut store, &mut chunks, id, in_container);
    let mut maps_bytes = Vec::new();
    let mut pointers = Vec::new();
    for (index, (size, entries)) in maps.iter().enumerate() {
        let mut map = b"Smap".to_vec();
        map.extend_from_slice(&0x0104_0401_u32.to_le_bytes());
        map.extend(entries.concat());
        let number = index as u32 + 1;
        let offset = (CHUNKS + maps_bytes.len()) as u32;
        let (chunk, hash) = map_chunk(number, &map);
        maps_bytes.extend(chunk);
        pointers.push(pointer_bytes(
            *size,
            MapPlace {
                container: MAPS,
                number,
                offset,
                stored: map.len() as u32,
                hash,
            },
        ));
    }
    store.files.insert(
        (Kind::Stream, MAPS),
        container_bytes(MAPS, &maps_bytes, maps.len() as u32, &[]),
    );
    (store, pointers)
}

/// Reads the whole file of `pointer` (`size` bytes) through `store`.
pub(crate) fn read_all(store: &mut dyn Store, pointer: &[u8], size: u64) -> io::Result<Vec<u8>> {
    let mut stream = DedupStream::open(Pointer::parse(pointer)?, size, store)?;
    let mut out = Vec::new();
    let mut buffer = vec![0; 50_000];
    loop {
        let count = stream.read_at(store, out.len() as u64, &mut buffer)?;
        if count == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buffer[..count]);
    }
}

/// Noise that does not compress (xorshift).
pub(crate) fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

fn files() -> Vec<Vec<u8>> {
    let shared = text(150_000);
    let mut second = shared.clone();
    second.extend(noise(80_000, 7));
    vec![shared, second, b"small".to_vec(), text(247_768)]
}

fn reason(error: &io::Error) -> String {
    error.to_string()
}

/// The offsets of the chunks of a container, by number.
fn chunk_offsets(bytes: &[u8]) -> Vec<usize> {
    let mut at = CHUNKS;
    let mut out = Vec::new();
    while at + DATA_HEADER <= bytes.len() && &bytes[at..at + 4] == b"Ckhr" {
        out.push(at);
        let header = 0x30 + usize::from(le16(bytes, at + 0x12));
        at += (header + le32(bytes, at + 0x0C) as usize).next_multiple_of(8);
    }
    out
}

#[test]
fn windows_reparse_points_parse() {
    let data = windows_pointer();
    let pointer = Pointer::parse(&data).unwrap();
    assert_eq!(pointer.size, 3_968_895);
    // {52D8C8F5-64B4-4407-AA1B-1D9051291026}
    assert_eq!(
        pointer.store,
        [
            0xF5, 0xC8, 0xD8, 0x52, 0xB4, 0x64, 0x07, 0x44, 0xAA, 0x1B, 0x1D, 0x90, 0x51, 0x29,
            0x10, 0x26
        ]
    );
    assert_eq!(
        pointer.map,
        ChunkRef {
            container: Container {
                id: 0x1_0000,
                generation: 0x1_0000
            },
            number: 1,
            offset: 0x5000,
        }
    );
    assert_eq!(pointer.map_len, 0xAC8);
    assert_eq!(pointer.map_hash[..4], [0x04, 0xAB, 0x9F, 0x52]);
    // Any changed byte breaks a CRC-32 (or the length, or the magic).
    for at in 8..data.len() {
        let mut damaged = data.clone();
        damaged[at] ^= 0x10;
        let error = Pointer::parse(&damaged).unwrap_err();
        assert!(
            [io::ErrorKind::InvalidData, io::ErrorKind::Unsupported].contains(&error.kind()),
            "{at}"
        );
    }
    // Cut short.
    for len in [0, 8, 12, 100, data.len() - 1] {
        let mut cut = data[..len].to_vec();
        if cut.len() >= 6 {
            let body = (len.max(8) - 8) as u16;
            cut[4..6].copy_from_slice(&body.to_le_bytes());
        }
        assert!(Pointer::parse(&cut).is_err(), "{len}");
    }
    // What the builder writes reads the same way.
    let place = MapPlace {
        container: pointer.map.container,
        number: 1,
        offset: 0x5000,
        stored: 0xAC8,
        hash: pointer.map_hash,
    };
    let built = Pointer::parse(&pointer_bytes(3_968_895, place)).unwrap();
    assert_eq!(built.map, pointer.map);
    assert_eq!(built.map_hash, pointer.map_hash);
}

/// Reparse data of an older layout (no `FeRp` record) is unsupported.
#[test]
fn unknown_reparse_layouts_are_unsupported() {
    let mut old = 0x8000_0013_u32.to_le_bytes().to_vec();
    old.extend_from_slice(&0x50_u16.to_le_bytes());
    old.extend_from_slice(&[0; 2]);
    old.extend_from_slice(&1_u32.to_le_bytes());
    old.resize(8 + 0x50, 0);
    for data in [old.clone(), old[..20].to_vec(), Vec::new()] {
        let error = Pointer::parse(&data).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }
}

#[test]
fn files_read_back() {
    let files = files();
    let (mut store, pointers) = build(&files);
    for (data, pointer) in files.iter().zip(&pointers) {
        let read = read_all(&mut store, pointer, data.len() as u64).unwrap();
        assert!(read == *data, "{} bytes", data.len());
    }
    // The first file's chunks are shared with the second, and the last
    // one's with the first: fewer chunks than cuts.
    let offsets: Vec<(Container, usize)> = store
        .files
        .iter()
        .filter(|((kind, _), _)| *kind == Kind::Data)
        .flat_map(|((_, container), bytes)| {
            chunk_offsets(bytes)
                .into_iter()
                .map(move |at| (*container, at))
        })
        .collect();
    assert!(offsets.len() < 12, "{}", offsets.len());
    // Compressed and stored chunks.
    let codes: Vec<u32> = offsets
        .iter()
        .map(|(container, at)| le32(&store.files[&(Kind::Data, *container)], at + 0x20))
        .collect();
    assert!(codes.contains(&0) && codes.contains(&2), "{codes:?}");
}

#[test]
fn reads_start_anywhere() {
    let files = files();
    let (mut store, pointers) = build(&files);
    let data = &files[1];
    let mut stream = DedupStream::open(
        Pointer::parse(&pointers[1]).unwrap(),
        data.len() as u64,
        &mut store,
    )
    .unwrap();
    for position in [229_999, 0, 110_000, 40_000, 39_999, 150_000, 1, 180_123] {
        let mut out = [0; 10];
        let count = stream.read_at(&mut store, position, &mut out).unwrap();
        assert!(count > 0);
        let position = position as usize;
        assert_eq!(
            &out[..count],
            &data[position..position + count],
            "{position}"
        );
    }
    let mut out = [0; 10];
    assert_eq!(stream.read_at(&mut store, 230_000, &mut out).unwrap(), 0);
}

#[test]
fn moved_chunks_are_found_through_the_redirection_table() {
    let data = text(100_000);
    let (mut store, pointers) = build(std::slice::from_ref(&data));
    // Move the first chunk of container 1 behind the second, its old place
    // overwritten, and say so in the redirection tables; the container is
    // now generation 3 (the references still name generation 1).
    let bytes = store.files.remove(&(Kind::Data, DATA1)).unwrap();
    let offsets = chunk_offsets(&bytes);
    let first = bytes[offsets[0]..offsets[1]].to_vec();
    let mut moved = vec![0xEE; first.len()];
    moved.extend_from_slice(&bytes[offsets[1]..]);
    let new = (CHUNKS + moved.len()) as u32;
    moved.extend_from_slice(&first);
    let newer = Container {
        id: 1,
        generation: 3,
    };
    let mut table = vec![(1, new), (2, offsets[1] as u32)];
    store.files.insert(
        (Kind::Data, newer),
        container_bytes(newer, &moved, 2, &table),
    );
    assert_eq!(read_all(&mut store, &pointers[0], 100_000).unwrap(), data);
    // Only the second copy of the table has the chunk.
    let mut second = store.clone();
    let bytes = second.files.get_mut(&(Kind::Data, newer)).unwrap();
    bytes[0x3000] = b'X';
    assert_eq!(read_all(&mut second, &pointers[0], 100_000).unwrap(), data);
    // Not in the table, or a table out of order: damage.
    for redirects in [vec![(2, offsets[1] as u32)], vec![(2, 0), (1, new)]] {
        store.files.insert(
            (Kind::Data, newer),
            container_bytes(newer, &moved, 2, &redirects),
        );
        let error = read_all(&mut store, &pointers[0], 100_000).unwrap_err();
        assert_eq!(reason(&error), BAD_CONTAINER);
    }
    // A redirection to a place without the chunk.
    table[0].1 = CHUNKS as u32;
    store.files.insert(
        (Kind::Data, newer),
        container_bytes(newer, &moved, 2, &table),
    );
    let error = read_all(&mut store, &pointers[0], 100_000).unwrap_err();
    assert_eq!(reason(&error), BAD_CONTAINER);
    // An older generation does not stand in for a newer one.
    let mut older = store.clone();
    let bytes = older.files.remove(&(Kind::Data, newer)).unwrap();
    older.files.insert(
        (
            Kind::Data,
            Container {
                id: 1,
                generation: 0,
            },
        ),
        bytes,
    );
    let error = read_all(&mut older, &pointers[0], 100_000).unwrap_err();
    assert_eq!(reason(&error), MISSING_CONTAINER);
}

#[test]
fn missing_and_damaged_stores_fail_with_a_reason() {
    let files = files();
    let (store, pointers) = build(&files);
    let data = &files[0];
    let size = data.len() as u64;
    let check = |store: &mut MemoryStore, pointer: &[u8], expected: &str| {
        let error = read_all(store, pointer, size).unwrap_err();
        assert_eq!(reason(&error), expected);
    };
    // A missing data container, a missing stream container.
    let mut damaged = store.clone();
    damaged.files.remove(&(Kind::Data, DATA1));
    check(&mut damaged, &pointers[0], MISSING_CONTAINER);
    let mut damaged = store.clone();
    damaged.files.remove(&(Kind::Stream, MAPS));
    check(&mut damaged, &pointers[0], MISSING_CONTAINER);
    // A byte of the data of a stored chunk: the hash.
    let mut damaged = store.clone();
    let (stored, bytes) = damaged
        .files
        .iter_mut()
        .filter(|((kind, _), _)| *kind == Kind::Data)
        .find_map(|(_, bytes)| {
            let at = chunk_offsets(bytes)
                .into_iter()
                .find(|&at| le32(bytes, at + 0x20) == 0 && le32(bytes, at + 0x0C) > 1000)?;
            Some((at, bytes))
        })
        .unwrap();
    bytes[stored + DATA_HEADER + 100] ^= 1;
    let mut seen = Vec::new();
    for (pointer, data) in pointers.iter().zip(&files) {
        if let Err(error) = read_all(&mut damaged, pointer, data.len() as u64) {
            seen.push(reason(&error));
        }
    }
    assert!(seen.contains(&BAD_HASH.to_owned()), "{seen:?}");
    // Chunk headers, container headers, the stream map.
    let first_data = CHUNKS;
    let edits: [(Kind, usize, &str); 9] = [
        // Not a chunk where the reference says, nor redirected.
        (Kind::Data, first_data, BAD_CONTAINER),
        (Kind::Data, first_data + 0x08, BAD_CONTAINER),
        // Its kind, its stored length past the container, its hash.
        (Kind::Data, first_data + 0x10, BAD_CHUNK),
        (Kind::Data, first_data + 0x0F, BAD_CHUNK),
        (Kind::Data, first_data + 0x30, BAD_CHUNK),
        (Kind::Data, 0, BAD_CONTAINER),
        (Kind::Data, 0x10, BAD_CONTAINER),
        // The magic of the map, and the hash of its first entry.
        (Kind::Stream, CHUNKS + 0x68, BAD_MAP),
        (Kind::Stream, CHUNKS + 0x68 + 8 + 0x18, BAD_CHUNK),
    ];
    for (kind, at, expected) in edits {
        let mut damaged = store.clone();
        let key = if kind == Kind::Data {
            (kind, DATA1)
        } else {
            (kind, MAPS)
        };
        damaged.files.get_mut(&key).unwrap()[at] ^= 0x40;
        check(&mut damaged, &pointers[0], expected);
    }
    // A compression lcmd does not know.
    let mut damaged = store.clone();
    damaged.files.get_mut(&(Kind::Data, DATA1)).unwrap()[first_data + 0x20] = 3;
    let error = read_all(&mut damaged, &pointers[0], size).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    // The pointer: another size than the file's, another stream map hash,
    // another stored length of the map.
    let mut store = store;
    let error = read_all(&mut store, &pointers[0], size + 1).unwrap_err();
    assert_eq!(reason(&error), BAD_POINTER);
    let place = MapPlace {
        container: MAPS,
        number: 1,
        offset: CHUNKS as u32,
        stored: le32(&store.files[&(Kind::Stream, MAPS)], CHUNKS + 0x0C),
        hash: [0; 16],
    };
    check(&mut store, &pointer_bytes(size, place), BAD_MAP);
    let original = Pointer::parse(&pointers[0]).unwrap();
    let place = MapPlace {
        hash: original.map_hash,
        stored: place.stored + 64,
        ..place
    };
    check(&mut store, &pointer_bytes(size, place), BAD_MAP);
}

/// Stream maps whose entries do not end where the file does, are out of
/// order or name chunks that are not there.
#[test]
fn stream_maps_are_checked_entry_by_entry() {
    let data = text(100_000);
    let (store, _) = build(std::slice::from_ref(&data));
    // Rewrites 8 bytes of the entry `entry` of the map (and the start of
    // its hash, in the pointer and the chunk header).
    let edit = |entry: usize, field: usize, value: u64| {
        let mut store = store.clone();
        let bytes = store.files.get_mut(&(Kind::Stream, MAPS)).unwrap();
        let data_at = CHUNKS + 0x68;
        let len = le32(bytes, CHUNKS + 0x0C) as usize;
        let at = data_at + MAP_HEADER_BYTES + entry * ENTRY_BYTES + field;
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
        let (_, hash) = map_chunk(1, &bytes[data_at..data_at + len]);
        bytes[CHUNKS + 0x38..CHUNKS + 0x48].copy_from_slice(&hash);
        let place = MapPlace {
            container: MAPS,
            number: 1,
            offset: CHUNKS as u32,
            stored: len as u32,
            hash,
        };
        (store, pointer_bytes(100_000, place))
    };
    // The last entry ends before the file does: found when it is opened.
    let (mut damaged, pointer) = edit(1, 0x10, 99_999);
    let error = read_all(&mut damaged, &pointer, 100_000).unwrap_err();
    assert_eq!(reason(&error), BAD_MAP);
    // The second entry ends before the first: no chunk is read with the
    // wrong length.
    let (mut damaged, pointer) = edit(0, 0x10, 99_000);
    let error = read_all(&mut damaged, &pointer, 100_000).unwrap_err();
    assert!(
        [BAD_MAP, BAD_CHUNK, BAD_HASH].contains(&reason(&error).as_str()),
        "{error}"
    );
    // The second chunk past the end of its container, and at the place of
    // the first one (another number).
    for offset in [u64::from(u32::MAX), CHUNKS as u64] {
        let value = (offset << 32) | u64::from(le32(&reference(DATA1, 2, 0), 4));
        let (mut damaged, pointer) = edit(1, 0x04, value);
        let error = read_all(&mut damaged, &pointer, 100_000).unwrap_err();
        assert_eq!(reason(&error), BAD_CONTAINER, "{offset}");
    }
    // Its stored length is not its chunk's.
    let (mut damaged, pointer) = edit(1, 0x38, u64::from(MAX_DATA) + 1);
    let error = read_all(&mut damaged, &pointer, 100_000).unwrap_err();
    assert_eq!(reason(&error), BAD_MAP);
    let (mut damaged, pointer) = edit(1, 0x38, 1000);
    let error = read_all(&mut damaged, &pointer, 100_000).unwrap_err();
    assert_eq!(reason(&error), BAD_CHUNK);
}

#[test]
fn container_names_are_parsed() {
    assert_eq!(
        Container::from_name("0000000A.0000000b.CCC"),
        Some(Container {
            id: 10,
            generation: 11
        })
    );
    for name in [
        "0000000A.0000000B",
        "A.B.ccc",
        "0000000A-0000000B.ccc",
        "+000000A.0000000B.ccc",
        "00010000.00010000.01.cd",
    ] {
        assert_eq!(Container::from_name(name), None, "{name}");
    }
}

/// A store whose stream container claims to be huge (zeros past its
/// bytes).
struct Huge(MemoryStore);

impl Store for Huge {
    fn locate(&mut self, kind: Kind, container: Container) -> io::Result<Container> {
        self.0.locate(kind, container)
    }

    fn size(&mut self, kind: Kind, container: Container) -> io::Result<u64> {
        Ok(self.0.size(kind, container)? + (1 << 30))
    }

    fn read(
        &mut self,
        kind: Kind,
        container: Container,
        at: u64,
        out: &mut [u8],
    ) -> io::Result<()> {
        let bytes = &self.0.files[&(kind, container)];
        for (index, byte) in out.iter_mut().enumerate() {
            *byte = usize::try_from(at)
                .ok()
                .and_then(|at| bytes.get(at + index))
                .copied()
                .unwrap_or(0);
        }
        Ok(())
    }
}

#[test]
fn huge_stream_maps_are_refused() {
    let data = text(1000);
    let (store, _) = build(std::slice::from_ref(&data));
    let mut store = Huge(store);
    let map = store.0.files.get_mut(&(Kind::Stream, MAPS)).unwrap();
    let stored = (MAP_HEADER + (MAX_ENTRIES + 1) * ENTRY) as u32;
    map[CHUNKS + 0x0C..CHUNKS + 0x10].copy_from_slice(&stored.to_le_bytes());
    let place = MapPlace {
        container: MAPS,
        number: 1,
        offset: CHUNKS as u32,
        stored,
        hash: map[CHUNKS + 0x38..CHUNKS + 0x48].try_into().unwrap(),
    };
    let error = read_all(&mut store, &pointer_bytes(1000, place), 1000).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
}

/// A store, the reparse points of its files and their data.
type Built = (MemoryStore, Vec<Vec<u8>>, Vec<Vec<u8>>);

/// The store of [`files`], built once.
fn built() -> &'static Built {
    static BUILT: std::sync::OnceLock<Built> = std::sync::OnceLock::new();
    BUILT.get_or_init(|| {
        let files = files();
        let (store, pointers) = build(&files);
        (store, pointers, files)
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Random damage to the chunk store never panics, and what reads is
    /// the data: every chunk is checked against its hash.
    #[test]
    fn damaged_stores_read_the_data_or_fail(
        flips in prop::collection::vec((0_usize..4, any::<prop::sample::Index>(), any::<u8>()), 1..8),
        cut in prop::option::of((0_usize..4, any::<prop::sample::Index>())),
    ) {
        let (store, pointers, files) = built();
        let mut store = store.clone();
        let mut keys: Vec<(Kind, Container)> = store.files.keys().copied().collect();
        keys.sort_by_key(|(kind, container)| (*kind == Kind::Data, container.id));
        for (file, index, value) in flips {
            let bytes = store.files.get_mut(&keys[file % keys.len()]).unwrap();
            // Mostly the chunks, sometimes the headers and tables.
            let at = if index.index(4) == 0 {
                index.index(bytes.len())
            } else {
                CHUNKS + index.index(bytes.len() - CHUNKS)
            };
            bytes[at] ^= value | 1;
        }
        if let Some((file, index)) = cut {
            let bytes = store.files.get_mut(&keys[file % keys.len()]).unwrap();
            let len = index.index(bytes.len());
            bytes.truncate(len);
        }
        for (pointer, data) in pointers.iter().zip(files) {
            if let Ok(read) = read_all(&mut store, pointer, data.len() as u64) {
                prop_assert!(read == *data);
            }
        }
    }

    /// Random stream map entries (with a matching hash of the map) never
    /// panic and never read past what they claim.
    #[test]
    fn random_stream_maps_never_panic(
        raw in prop::collection::vec(any::<u8>(), 0..(4 * ENTRY_BYTES)),
        size in 1_u64..300_000,
        position in 0_u64..300_000,
        end in any::<bool>(),
    ) {
        let mut store = built().0.clone();
        let entries = raw.len() / ENTRY_BYTES;
        let mut map = b"Smap".to_vec();
        map.extend_from_slice(&[0; 4]);
        map.extend_from_slice(&raw[..entries * ENTRY_BYTES]);
        // Mostly a last entry that ends where the file does.
        if end && entries > 0 {
            let at = map.len() - ENTRY_BYTES + 0x10;
            map[at..at + 8].copy_from_slice(&size.to_le_bytes());
        }
        let container = Container { id: 9, generation: 9 };
        let (chunk, hash) = map_chunk(1, &map);
        store.files.insert(
            (Kind::Stream, container),
            container_bytes(container, &chunk, 1, &[]),
        );
        let place = MapPlace {
            container,
            number: 1,
            offset: CHUNKS as u32,
            stored: map.len() as u32,
            hash,
        };
        let pointer = pointer_bytes(size, place);
        if let Ok(mut stream) = DedupStream::open(Pointer::parse(&pointer).unwrap(), size, &mut store) {
            let mut out = vec![0; 1000];
            if let Ok(count) = stream.read_at(&mut store, position, &mut out) {
                prop_assert!(count <= out.len());
                prop_assert!(position < size || count == 0);
            }
        }
    }

    /// Random damage to a reparse point, its CRC-32s made to match again
    /// so that the fields are parsed, never panics.
    #[test]
    fn damaged_reparse_points_never_panic(
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..8),
        seal_records in any::<bool>(),
    ) {
        let mut data = windows_pointer();
        for (index, value) in flips {
            let at = 8 + index.index(data.len() - 8);
            data[at] ^= value | 1;
        }
        if seal_records {
            // The inner records, then the outer one, then the whole.
            for magic in [b"RbRp", b"DdRp", b"FeRp"] {
                if let Some(at) = data.windows(4).position(|window| window == magic) {
                    let len = le32(&data, at + 8) as usize;
                    if len >= 8 && at + len <= data.len() {
                        seal(&mut data[at..at + len]);
                    }
                }
            }
            let end = data.len() - 4;
            let crc = crc32fast::hash(&data[8..end]);
            data[end..].copy_from_slice(&crc.to_le_bytes());
        }
        let _ = Pointer::parse(&data);
    }
}
