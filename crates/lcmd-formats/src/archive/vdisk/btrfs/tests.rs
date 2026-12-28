//! Synthetic Btrfs volumes built here: every kind of extent, subvolumes, the
//! limits and refusals, damaged blocks, extended attributes, and random
//! corruption.
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};

use proptest::prelude::*;

use super::checksum::CsumType;
use super::format::{
    CHUNK_ITEM, CSUM_TREE, DIR_INDEX, DIR_ITEM, DIR_LOG_INDEX, DIR_LOG_ITEM, EXTENT_CSUM,
    EXTENT_CSUM_OBJECTID, EXTENT_DATA, FS_TREE, INODE_EXTREF, INODE_ITEM, INODE_REF, Key,
    ROOT_ITEM, ROOT_REF, TREE_LOG, XATTR_ITEM,
};
use super::xattr::{FT_XATTR, name_hash};
use super::{BtrfsDriver, BtrfsFs};
use crate::archive::vdisk::diagnosis::Category;
use crate::archive::vdisk::filesystem::{
    FsDriver, ScanLimits, VolumeEntry, VolumeEntryKind, VolumeFs, VolumeProbe,
};
use crate::archive::vdisk::{DiskError, FileRef};
use crate::archive::{DeviceNumber, SpecialFile};
use crate::vfs::CancelToken;

const NODE: usize = 4096;
const FSID: [u8; 16] = *b"lcmd-btrfs-test!";
/// Where tree blocks go (logical and, without DUP, physical).
const NODES_AT: u64 = 0x10_0000;
/// The logical address of the DUP metadata chunk.
const DUP_AT: u64 = 0x4000_0000;
/// Where file data goes (logical and physical).
pub const DATA_AT: u64 = 0x30_0000;
/// The logical address of the DUP data chunk (64 KiB) and its two copies.
const DUP_DATA_AT: u64 = 0x8000_0000;
const DUP_DATA_COPIES: [u64; 2] = [0x3C_0000, 0x3D_0000];
const ROOT_DIR: u64 = 256;

fn put16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn key_bytes(key: Key) -> [u8; 17] {
    let mut out = [0; 17];
    put64(&mut out, 0, key.objectid);
    out[8] = key.kind;
    put64(&mut out, 9, key.offset);
    out
}

/// An inode item.
pub fn inode(mode: u32, size: u64, mtime: u64) -> Vec<u8> {
    let mut out = vec![0; 160];
    put64(&mut out, 16, size);
    put32(&mut out, 40, 1);
    put32(&mut out, 44, 1000);
    put32(&mut out, 48, 100);
    put32(&mut out, 52, mode);
    put64(&mut out, 136, mtime);
    put32(&mut out, 144, 5);
    out
}

/// An inode reference: the name `name` (number `index`) in its folder.
pub fn inode_ref(index: u64, name: &[u8]) -> Vec<u8> {
    let mut out = vec![0; 10];
    put64(&mut out, 0, index);
    put16(&mut out, 8, u16::try_from(name.len()).unwrap());
    out.extend_from_slice(name);
    out
}

/// An extended inode reference: the name `name` (number `index`) in the
/// folder `parent`.
pub fn inode_extref(parent: u64, index: u64, name: &[u8]) -> Vec<u8> {
    let mut out = vec![0; 18];
    put64(&mut out, 0, parent);
    put64(&mut out, 8, index);
    put16(&mut out, 16, u16::try_from(name.len()).unwrap());
    out.extend_from_slice(name);
    out
}

/// A range of keys a log tree holds in full, up to `end` (inclusive).
pub fn dir_log(end: u64) -> Vec<u8> {
    end.to_le_bytes().to_vec()
}

/// The checksums of the sectors of `data` (padded with zeros to whole
/// sectors).
pub fn sums(csum: CsumType, data: &[u8]) -> Vec<u8> {
    data.chunks(4096)
        .flat_map(|sector| {
            let mut padded = sector.to_vec();
            padded.resize(4096, 0);
            csum.compute(&padded)[..csum.size()].to_vec()
        })
        .collect()
}

/// A folder entry pointing to `location`.
pub fn dir_entry(location: Key, name: &[u8], kind: u8) -> Vec<u8> {
    let mut out = vec![0; 30];
    out[..17].copy_from_slice(&key_bytes(location));
    put16(&mut out, 27, u16::try_from(name.len()).unwrap());
    out[29] = kind;
    out.extend_from_slice(name);
    out
}

/// An extended attribute item holding the attributes `entries` (name,
/// value), keyed by the hash of the first name.
pub fn xattr_item(inode: u64, entries: &[(&[u8], &[u8])]) -> (Key, Vec<u8>) {
    let mut out = Vec::new();
    for (name, value) in entries {
        let mut entry = vec![0; 30];
        put16(&mut entry, 25, u16::try_from(value.len()).unwrap());
        put16(&mut entry, 27, u16::try_from(name.len()).unwrap());
        entry[29] = FT_XATTR;
        entry.extend_from_slice(name);
        entry.extend_from_slice(value);
        out.extend(entry);
    }
    (Key::new(inode, XATTR_ITEM, name_hash(entries[0].0)), out)
}

/// A POSIX ACL in the `getxattr` form: (tag, permissions, id).
pub fn acl(entries: &[(u16, u16, u32)]) -> Vec<u8> {
    let mut out = 2_u32.to_le_bytes().to_vec();
    for (tag, permissions, id) in entries {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&permissions.to_le_bytes());
        out.extend_from_slice(&id.to_le_bytes());
    }
    out
}

/// An inline extent.
pub fn inline(compression: u8, ram_bytes: u64, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0; 21];
    put64(&mut out, 8, ram_bytes);
    out[16] = compression;
    out.extend_from_slice(data);
    out
}

/// A regular (kind 1) or preallocated (kind 2) extent.
pub fn regular(
    kind: u8,
    compression: u8,
    ram_bytes: u64,
    disk: (u64, u64),
    offset: u64,
    num_bytes: u64,
) -> Vec<u8> {
    let mut out = vec![0; 53];
    put64(&mut out, 8, ram_bytes);
    out[16] = compression;
    out[20] = kind;
    put64(&mut out, 21, disk.0);
    put64(&mut out, 29, disk.1);
    put64(&mut out, 37, offset);
    put64(&mut out, 45, num_bytes);
    out
}

fn root_item(bytenr: u64, level: u8, refs: u32) -> Vec<u8> {
    let mut out = vec![0; 439];
    out[..160].copy_from_slice(&inode(0o40_755, 3, 0));
    put64(&mut out, 168, ROOT_DIR);
    put64(&mut out, 176, bytenr);
    put32(&mut out, 216, refs);
    out[238] = level;
    out
}

fn root_ref(dirid: u64, name: &[u8]) -> Vec<u8> {
    let mut out = vec![0; 18];
    put64(&mut out, 0, dirid);
    put16(&mut out, 16, u16::try_from(name.len()).unwrap());
    out.extend_from_slice(name);
    out
}

fn chunk_item(length: u64, kind: u64, stripes: &[u64], devid: u64) -> Vec<u8> {
    let stripes: Vec<(u64, u64)> = stripes.iter().map(|&offset| (devid, offset)).collect();
    chunk_item_on(length, kind, &stripes)
}

/// A chunk item with stripes on any devices: (devid, offset).
pub fn chunk_item_on(length: u64, kind: u64, stripes: &[(u64, u64)]) -> Vec<u8> {
    let mut out = vec![0; 48];
    put64(&mut out, 0, length);
    put64(&mut out, 8, 2);
    put64(&mut out, 16, 65536);
    put64(&mut out, 24, kind);
    put32(&mut out, 32, 4096);
    put32(&mut out, 36, 4096);
    put32(&mut out, 40, 4096);
    put16(&mut out, 44, u16::try_from(stripes.len()).unwrap());
    put16(&mut out, 46, if kind & (1 << 6) != 0 { 2 } else { 1 });
    for &(devid, offset) in stripes {
        let mut stripe = vec![0; 32];
        put64(&mut stripe, 0, devid);
        put64(&mut stripe, 8, offset);
        out.extend(stripe);
    }
    out
}

/// A volume to build.
#[derive(Clone)]
pub struct Fs {
    pub len: usize,
    pub csum: CsumType,
    pub devices: u64,
    pub incompat: u64,
    /// Metadata in a DUP chunk (two copies).
    pub dup: bool,
    /// The block group type of the data chunk.
    pub data_kind: u64,
    /// Items per leaf at most, pointers per node at most (small values make
    /// deep trees).
    pub leaf_items: usize,
    pub fanout: usize,
    /// The items of each subvolume tree (5 and others).
    pub trees: BTreeMap<u64, Vec<(Key, Vec<u8>)>>,
    /// Extra items of the root tree (root references).
    pub root_items: Vec<(Key, Vec<u8>)>,
    /// References of subvolume root items (default 1).
    pub refs: BTreeMap<u64, u32>,
    /// File data: (logical address, bytes).
    pub data: Vec<(u64, Vec<u8>)>,
    /// A DUP data chunk at [`DUP_DATA_AT`] (copies at [`DUP_DATA_COPIES`]).
    pub dup_data: bool,
    /// The items of the log tree of each subvolume (none: no log tree).
    pub log: BTreeMap<u64, Vec<(Key, Vec<u8>)>>,
    /// More chunk items: (logical address, item).
    pub chunks: Vec<(u64, Vec<u8>)>,
}

/// A built volume and where its blocks are.
pub struct Built {
    pub bytes: Vec<u8>,
    /// Physical offsets of every tree block copy.
    pub nodes: Vec<usize>,
    /// Those of the log trees and the log root tree.
    pub log_nodes: Vec<usize>,
    pub csum: CsumType,
}

impl Built {
    /// Recomputes every checksum (after changing blocks on purpose).
    pub fn resign(&mut self) {
        for &at in &self.nodes {
            let sum = self.csum.compute(&self.bytes[at + 32..at + NODE]);
            self.bytes[at..at + 32].copy_from_slice(&sum);
        }
        let sum = self.csum.compute(&self.bytes[0x1_0020..0x1_1000]);
        self.bytes[0x1_0000..0x1_0020].copy_from_slice(&sum);
    }
}

struct Writer<'a> {
    fs: &'a Fs,
    bytes: Vec<u8>,
    next: u64,
    nodes: Vec<usize>,
}

impl Writer<'_> {
    /// The logical address and physical copies of the next tree block.
    fn allocate(&mut self) -> (u64, Vec<usize>) {
        let index = self.next;
        self.next += 1;
        let physical = usize::try_from(NODES_AT + index * NODE as u64).unwrap();
        if self.fs.dup {
            (
                DUP_AT + index * NODE as u64,
                vec![physical, physical + 0x10_0000],
            )
        } else {
            (NODES_AT + index * NODE as u64, vec![physical])
        }
    }

    fn header(node: &mut [u8], logical: u64, level: u8, count: usize) {
        node[0x20..0x30].copy_from_slice(&FSID);
        put64(node, 0x30, logical);
        put64(node, 0x50, 7);
        put32(node, 0x60, u32::try_from(count).unwrap());
        node[0x64] = level;
    }

    fn place(&mut self, node: &[u8], copies: &[usize]) {
        for &at in copies {
            self.bytes[at..at + NODE].copy_from_slice(node);
            self.nodes.push(at);
        }
    }

    /// Writes the tree of `items` (sorted here); returns its root and level.
    fn tree(&mut self, items: &[(Key, Vec<u8>)]) -> (u64, u8) {
        let mut items = items.to_vec();
        items.sort_by_key(|(key, _)| *key);
        // Leaves.
        let mut level: Vec<(Key, u64)> = Vec::new();
        let mut rest = items.as_slice();
        loop {
            let mut count = 0;
            let mut used = 0;
            while count < rest.len()
                && count < self.fs.leaf_items
                && 101 + used + (count + 1) * 25 + rest[count].1.len() <= NODE
            {
                used += rest[count].1.len();
                count += 1;
            }
            let (logical, copies) = self.allocate();
            let mut node = vec![0; NODE];
            Self::header(&mut node, logical, 0, count);
            let mut end = NODE - 101;
            for (index, (key, data)) in rest[..count].iter().enumerate() {
                end -= data.len();
                let at = 101 + index * 25;
                node[at..at + 17].copy_from_slice(&key_bytes(*key));
                put32(&mut node, at + 17, u32::try_from(end).unwrap());
                put32(&mut node, at + 21, u32::try_from(data.len()).unwrap());
                node[101 + end..101 + end + data.len()].copy_from_slice(data);
            }
            self.place(&node, &copies);
            level.push((
                rest.first().map_or(Key::new(0, 0, 0), |item| item.0),
                logical,
            ));
            rest = &rest[count..];
            if rest.is_empty() {
                break;
            }
        }
        let mut height = 0;
        while level.len() > 1 {
            height += 1;
            let mut parents = Vec::new();
            for group in level.chunks(self.fs.fanout) {
                let (logical, copies) = self.allocate();
                let mut node = vec![0; NODE];
                Self::header(&mut node, logical, height, group.len());
                for (index, (key, child)) in group.iter().enumerate() {
                    let at = 101 + index * 33;
                    node[at..at + 17].copy_from_slice(&key_bytes(*key));
                    put64(&mut node, at + 17, *child);
                    put64(&mut node, at + 25, 7);
                }
                self.place(&node, &copies);
                parents.push((group[0].0, logical));
            }
            level = parents;
        }
        (level[0].1, height)
    }
}

impl Default for Fs {
    fn default() -> Self {
        Self {
            len: 4 << 20,
            csum: CsumType::Crc32c,
            devices: 1,
            incompat: 0x341,
            dup: false,
            data_kind: 1,
            leaf_items: usize::MAX,
            fanout: 100,
            trees: BTreeMap::from([(FS_TREE, Vec::new())]),
            root_items: Vec::new(),
            refs: BTreeMap::new(),
            data: Vec::new(),
            dup_data: false,
            log: BTreeMap::new(),
            chunks: Vec::new(),
        }
    }
}

impl Fs {
    /// Adds the item `key` = `data` to the tree `tree`.
    pub fn item(&mut self, tree: u64, key: Key, data: Vec<u8>) -> &mut Self {
        self.trees.entry(tree).or_default().push((key, data));
        self
    }

    /// Adds the folder `inode` (with its inode item).
    pub fn folder(&mut self, tree: u64, inode: u64) -> &mut Self {
        self.item(
            tree,
            Key::new(inode, INODE_ITEM, 0),
            self::inode(0o40_755, 0, 100),
        )
    }

    /// Adds the entry `name` (number `index`) of the folder `parent`
    /// pointing to `location`.
    pub fn link(
        &mut self,
        tree: u64,
        parent: u64,
        index: u64,
        name: &str,
        location: Key,
    ) -> &mut Self {
        self.item(
            tree,
            Key::new(parent, DIR_INDEX, index),
            dir_entry(location, name.as_bytes(), 1),
        )
    }

    /// Adds the file `inode` named `name` in `parent` with `size` bytes and
    /// the extents `extents` (file offset, item).
    pub fn file(
        &mut self,
        tree: u64,
        parent: u64,
        inode: u64,
        name: &str,
        size: u64,
        extents: Vec<(u64, Vec<u8>)>,
    ) -> &mut Self {
        self.item(
            tree,
            Key::new(inode, INODE_ITEM, 0),
            self::inode(0o100_644, size, 200),
        );
        self.link(tree, parent, inode, name, Key::new(inode, INODE_ITEM, 0));
        self.item(
            tree,
            Key::new(inode, INODE_REF, parent),
            inode_ref(inode, name.as_bytes()),
        );
        for (offset, extent) in extents {
            self.item(tree, Key::new(inode, EXTENT_DATA, offset), extent);
        }
        self
    }

    /// Adds the item `key` = `data` to the log tree of `tree`.
    pub fn logged(&mut self, tree: u64, key: Key, data: Vec<u8>) -> &mut Self {
        self.log.entry(tree).or_default().push((key, data));
        self
    }

    /// Adds data checksum items for every range of [`Fs::data`] to the
    /// checksum tree.
    pub fn checksum_data(&mut self) -> &mut Self {
        for (logical, data) in self.data.clone() {
            let sums = sums(self.csum, &data);
            self.item(
                CSUM_TREE,
                Key::new(EXTENT_CSUM_OBJECTID, EXTENT_CSUM, logical),
                sums,
            );
        }
        self
    }

    pub fn build(&self) -> Built {
        let mut writer = Writer {
            fs: self,
            bytes: vec![0; self.len],
            next: 0,
            nodes: Vec::new(),
        };
        let len = self.len as u64;
        let mut chunks = vec![(0_u64, chunk_item(len, self.data_kind | 2 | 4, &[0], 1))];
        if self.dup_data {
            chunks.push((
                DUP_DATA_AT,
                chunk_item(0x1_0000, 1 | (1 << 5), &DUP_DATA_COPIES, 1),
            ));
        }
        if self.dup {
            chunks.push((
                DUP_AT,
                chunk_item(
                    0x10_0000,
                    2 | 4 | (1 << 5),
                    &[NODES_AT, NODES_AT + 0x10_0000],
                    1,
                ),
            ));
        }
        chunks.extend(self.chunks.iter().cloned());
        let chunk_items: Vec<(Key, Vec<u8>)> = chunks
            .iter()
            .map(|(logical, item)| (Key::new(256, CHUNK_ITEM, *logical), item.clone()))
            .collect();
        let chunk_root = writer.tree(&chunk_items);
        let mut root_items = self.root_items.clone();
        for (id, items) in &self.trees {
            let (bytenr, level) = writer.tree(items);
            let refs = self.refs.get(id).copied().unwrap_or(1);
            root_items.push((Key::new(*id, ROOT_ITEM, 0), root_item(bytenr, level, refs)));
        }
        let root = writer.tree(&root_items);
        let first_log = writer.nodes.len();
        let log_root = (!self.log.is_empty()).then(|| {
            let mut log_roots = Vec::new();
            for (id, items) in &self.log {
                let (bytenr, level) = writer.tree(items);
                log_roots.push((
                    Key::new(TREE_LOG, ROOT_ITEM, *id),
                    root_item(bytenr, level, 0),
                ));
            }
            writer.tree(&log_roots)
        });
        let log_nodes = writer.nodes[first_log..].to_vec();
        for (logical, data) in &self.data {
            let at = usize::try_from(*logical).unwrap();
            writer.bytes[at..at + data.len()].copy_from_slice(data);
        }
        let mut bytes = writer.bytes;
        let superblock = &mut bytes[0x1_0000..0x1_1000];
        superblock[0x20..0x30].copy_from_slice(&FSID);
        put64(superblock, 0x30, 0x1_0000);
        superblock[0x40..0x48].copy_from_slice(b"_BHRfS_M");
        put64(superblock, 0x48, 7);
        put64(superblock, 0x50, root.0);
        put64(superblock, 0x58, chunk_root.0);
        put64(superblock, 0x70, len);
        put64(superblock, 0x88, self.devices);
        put32(superblock, 0x90, 4096);
        put32(superblock, 0x94, u32::try_from(NODE).unwrap());
        put32(superblock, 0x98, u32::try_from(NODE).unwrap());
        put64(superblock, 0xBC, self.incompat);
        put16(
            superblock,
            0xC4,
            match self.csum {
                CsumType::Crc32c => 0,
                CsumType::XxHash64 => 1,
                CsumType::Sha256 => 2,
                CsumType::Blake2b => 3,
            },
        );
        superblock[0xC6] = root.1;
        superblock[0xC7] = chunk_root.1;
        if let Some((bytenr, level)) = log_root {
            put64(superblock, 0x60, bytenr);
            superblock[0xC8] = level;
        }
        put64(superblock, 0xC9, 1);
        superblock[0x12B..0x12F].copy_from_slice(b"TEST");
        let mut array = Vec::new();
        for (key, item) in &chunk_items {
            array.extend(key_bytes(*key));
            array.extend(item);
        }
        put32(superblock, 0xA0, u32::try_from(array.len()).unwrap());
        superblock[0x32B..0x32B + array.len()].copy_from_slice(&array);
        let mut built = Built {
            bytes,
            nodes: writer.nodes,
            log_nodes,
            csum: self.csum,
        };
        built.resign();
        built
    }
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// Btrfs LZO of `data` made of literal runs (the format, not the
/// compression), one segment per 4 KiB, padded like Btrfs.
fn lzo_literals(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0; 4];
    for piece in data.chunks(4096) {
        let mut segment = Vec::new();
        // A literal run: 0 then the length extension (length - 18).
        let mut rest = piece.len() - 18;
        segment.push(0);
        while rest > 255 {
            segment.push(0);
            rest -= 255;
        }
        segment.push(u8::try_from(rest).unwrap());
        segment.extend_from_slice(piece);
        segment.extend([0x11, 0, 0]);
        let left = 4096 - out.len() % 4096;
        if left < 4 {
            out.extend(vec![0; left]);
        }
        out.extend(u32::try_from(segment.len()).unwrap().to_le_bytes());
        out.extend(segment);
    }
    let total = u32::try_from(out.len()).unwrap();
    out[..4].copy_from_slice(&total.to_le_bytes());
    out
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|index| u8::try_from((index * 7 + index / 251) % 251).unwrap() ^ seed)
        .collect()
}

/// A volume with one file of each kind of extent; returns it and the
/// expected contents by name.
fn standard() -> (Fs, Vec<(&'static str, Vec<u8>)>) {
    let mut fs = Fs::default();
    fs.folder(FS_TREE, ROOT_DIR);
    let mut expected = Vec::new();
    // Inline.
    fs.file(
        FS_TREE,
        ROOT_DIR,
        257,
        "inline.txt",
        5,
        vec![(0, inline(0, 5, b"hello"))],
    );
    expected.push(("inline.txt", b"hello".to_vec()));
    // Its extended attributes: an ACL, a text and a binary value.
    for entries in [
        &[(
            b"system.posix_acl_access".as_slice(),
            acl(&[
                (1, 6, u32::MAX),
                (2, 4, 1234),
                (4, 4, u32::MAX),
                (0x10, 4, u32::MAX),
                (0x20, 0, u32::MAX),
            ])
            .as_slice(),
        )][..],
        &[(b"user.comment".as_slice(), b"hi".as_slice())][..],
        &[(
            b"security.selinux".as_slice(),
            b"system_u:object_r:user_home_t:s0\0".as_slice(),
        )][..],
        &[(b"trusted.binary".as_slice(), [0xFF, 0x00].as_slice())][..],
    ] {
        let (key, item) = xattr_item(257, entries);
        fs.item(FS_TREE, key, item);
    }
    // Regular extents: part of a disk extent, then a hole item, an implicit
    // hole (no holes), a preallocated range, and the end past the last extent.
    let disk = pattern(16384, 1);
    fs.data.push((DATA_AT, disk.clone()));
    fs.file(
        FS_TREE,
        ROOT_DIR,
        258,
        "holes.bin",
        40000,
        vec![
            (0, regular(1, 0, 16384, (DATA_AT, 16384), 4096, 8192)),
            (8192, regular(1, 0, 4096, (0, 0), 0, 4096)),
            (16384, regular(1, 0, 8192, (DATA_AT, 16384), 0, 4096)),
            (24576, regular(2, 0, 4096, (DATA_AT + 16384, 4096), 0, 4096)),
        ],
    );
    let mut holes = vec![0; 40000];
    holes[..8192].copy_from_slice(&disk[4096..12288]);
    holes[16384..20480].copy_from_slice(&disk[..4096]);
    expected.push(("holes.bin", holes));
    // Compressed: inline zlib, regular zlib (two extents, the second used
    // from an offset), zstd, LZO.
    let text = pattern(3000, 2);
    let packed = zlib(&text);
    fs.file(
        FS_TREE,
        ROOT_DIR,
        259,
        "inline-zlib.txt",
        3000,
        vec![(0, inline(1, 3000, &packed))],
    );
    expected.push(("inline-zlib.txt", text));
    let first = pattern(131_072, 3);
    let second = pattern(20000, 4);
    let first_packed = zlib(&first);
    let second_packed = zlib(&second);
    let second_at = DATA_AT + 0x4_0000;
    fs.data.push((DATA_AT + 0x1_0000, first_packed.clone()));
    fs.data.push((second_at, second_packed.clone()));
    fs.file(
        FS_TREE,
        ROOT_DIR,
        260,
        "zlib.bin",
        131_072 + 15000,
        vec![
            (
                0,
                regular(1, 1, 131_072, (DATA_AT + 0x1_0000, 4096 * 32), 0, 131_072),
            ),
            (
                131_072,
                regular(
                    1,
                    1,
                    20000,
                    // Whole sectors on disk, as Btrfs writes them.
                    (
                        second_at,
                        (second_packed.len() as u64).next_multiple_of(4096),
                    ),
                    5000,
                    15000,
                ),
            ),
        ],
    );
    let mut zlib_data = first.clone();
    zlib_data.extend_from_slice(&second[5000..]);
    expected.push(("zlib.bin", zlib_data));
    let zstd_data = pattern(70000, 5);
    let zstd_packed = zstd::encode_all(zstd_data.as_slice(), 3).unwrap();
    let zstd_at = DATA_AT + 0x6_0000;
    fs.data.push((zstd_at, zstd_packed.clone()));
    fs.file(
        FS_TREE,
        ROOT_DIR,
        261,
        "zstd.bin",
        70000,
        vec![(0, regular(1, 3, 70000, (zstd_at, 4096 * 20), 0, 70000))],
    );
    expected.push(("zstd.bin", zstd_data));
    let lzo_data = pattern(10000, 6);
    let lzo_packed = lzo_literals(&lzo_data);
    let lzo_at = DATA_AT + 0x8_0000;
    fs.data.push((lzo_at, lzo_packed.clone()));
    fs.file(
        FS_TREE,
        ROOT_DIR,
        262,
        "lzo.bin",
        10000,
        vec![(0, regular(1, 2, 10000, (lzo_at, 4096 * 3), 0, 10000))],
    );
    expected.push(("lzo.bin", lzo_data));
    // A folder with a file, a symbolic link and a FIFO.
    fs.folder(FS_TREE, 263);
    fs.link(
        FS_TREE,
        ROOT_DIR,
        263,
        "folder",
        Key::new(263, INODE_ITEM, 0),
    );
    fs.file(
        FS_TREE,
        263,
        264,
        "inner.txt",
        3,
        vec![(0, inline(0, 3, b"abc"))],
    );
    expected.push(("folder/inner.txt", b"abc".to_vec()));
    fs.item(
        FS_TREE,
        Key::new(265, INODE_ITEM, 0),
        inode(0o120_777, 9, 300),
    );
    fs.link(FS_TREE, 263, 265, "link", Key::new(265, INODE_ITEM, 0));
    fs.item(
        FS_TREE,
        Key::new(265, EXTENT_DATA, 0),
        inline(0, 9, b"inner.txt"),
    );
    fs.item(
        FS_TREE,
        Key::new(266, INODE_ITEM, 0),
        inode(0o10_644, 0, 300),
    );
    fs.link(FS_TREE, 263, 266, "pipe", Key::new(266, INODE_ITEM, 0));
    // A character device 1:3 (the kernel's `dev_t`: major above 20 bits)
    // with access, change and creation times.
    let mut null = inode(0o20_666, 0, 300);
    put64(&mut null, 56, (1 << 20) | 3);
    for (at, seconds, nanos) in [(112, 400, 1), (124, 500, 2), (148, 200, 3)] {
        put64(&mut null, at, seconds);
        put32(&mut null, at + 8, nanos);
    }
    fs.item(FS_TREE, Key::new(267, INODE_ITEM, 0), null);
    fs.link(FS_TREE, 263, 267, "null", Key::new(267, INODE_ITEM, 0));
    (fs, expected)
}

fn limits() -> ScanLimits {
    ScanLimits {
        max_entries: 100_000,
        max_depth: 64,
    }
}

fn open(bytes: &[u8]) -> Result<BtrfsFs, DiskError> {
    BtrfsFs::open(&mut Cursor::new(bytes), bytes.len() as u64)
}

fn scan_with(bytes: &[u8], limits: ScanLimits) -> Result<Vec<VolumeEntry>, DiskError> {
    let fs = open(bytes)?;
    let mut entries = Vec::new();
    fs.scan(
        &mut Cursor::new(bytes),
        limits,
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok(())
        },
    )?;
    Ok(entries)
}

fn scan(bytes: &[u8]) -> Result<Vec<VolumeEntry>, DiskError> {
    scan_with(bytes, limits())
}

fn read(bytes: &[u8], fs: &BtrfsFs, entry: &VolumeEntry) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    fs.open_file(Box::new(Cursor::new(bytes)), entry.file, entry.size)?
        .read_to_end(&mut out)?;
    Ok(out)
}

fn find<'a>(entries: &'a [VolumeEntry], path: &str) -> &'a VolumeEntry {
    entries
        .iter()
        .find(|entry| entry.path == path)
        .unwrap_or_else(|| panic!("no {path} in {entries:?}"))
}

fn unsupported(error: DiskError) -> String {
    match error {
        DiskError::Unsupported(reason) => reason.into_owned(),
        DiskError::Refused(refusal) => refusal.message,
        other => panic!("not unsupported: {other:?}"),
    }
}

#[test]
fn every_kind_of_extent_reads_back() {
    let (fs, expected) = standard();
    let built = fs.build();
    let entries = scan(&built.bytes).unwrap();
    let mut paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            "folder",
            "folder/inner.txt",
            "folder/link",
            "folder/null",
            "folder/pipe",
            "holes.bin",
            "inline-zlib.txt",
            "inline.txt",
            "lzo.bin",
            "zlib.bin",
            "zstd.bin"
        ]
    );
    let volume = open(&built.bytes).unwrap();
    for (path, data) in expected {
        let entry = find(&entries, path);
        assert_eq!(entry.kind, VolumeEntryKind::File, "{path}");
        assert_eq!(entry.size, data.len() as u64, "{path}");
        let read = read(&built.bytes, &volume, entry).unwrap();
        assert!(read == data, "{path}: {} bytes", read.len());
    }
    let link = find(&entries, "folder/link");
    assert_eq!(link.kind, VolumeEntryKind::Symlink("inner.txt".into()));
    // Special files are listed with their kind, device number and times.
    let pipe = find(&entries, "folder/pipe");
    assert_eq!(pipe.kind, VolumeEntryKind::Special(SpecialFile::Fifo));
    assert_eq!(pipe.mode, Some(0o10_644));
    // Not recorded (zero): no creation time.
    assert_eq!(pipe.created, None);
    let null = find(&entries, "folder/null");
    assert_eq!(
        null.kind,
        VolumeEntryKind::Special(SpecialFile::CharDevice(Some(DeviceNumber {
            major: 1,
            minor: 3
        })))
    );
    let at =
        |seconds, nanos| Some(std::time::UNIX_EPOCH + std::time::Duration::new(seconds, nanos));
    assert_eq!(null.accessed, at(400, 1));
    assert_eq!(null.changed, at(500, 2));
    assert_eq!(null.created, at(200, 3));
    assert_eq!(null.modified, at(300, 5));
    assert_eq!(read(&built.bytes, &volume, null).unwrap(), b"");
    assert_eq!(link.mode, Some(0o120_777));
    let folder = find(&entries, "folder");
    assert!(folder.is_dir());
    assert_eq!(folder.mode, Some(0o40_755));
    assert_eq!(
        folder.modified,
        Some(std::time::UNIX_EPOCH + std::time::Duration::new(100, 5))
    );
    let file = find(&entries, "inline.txt");
    assert_eq!((file.uid, file.gid), (Some(1000), Some(100)));
    assert_eq!(
        file.file,
        FileRef {
            offset: 257,
            aux: FS_TREE
        }
    );
    // Parents come before their children.
    let folder_at = entries
        .iter()
        .position(|entry| entry.path == "folder")
        .unwrap();
    let inner_at = entries
        .iter()
        .position(|entry| entry.path == "folder/inner.txt")
        .unwrap();
    assert!(folder_at < inner_at);
}

#[test]
fn the_driver_identifies_and_opens_volumes() {
    let (fs, _) = standard();
    let built = fs.build();
    let head = &built.bytes[..4096];
    let mut volume = Cursor::new(&built.bytes);
    let mut probe = VolumeProbe::new(head, built.bytes.len() as u64, &mut volume);
    assert_eq!(BtrfsDriver.identify(&mut probe).unwrap(), Some("Btrfs"));
    let mut small = Cursor::new(&built.bytes[..0x1_0010]);
    let mut probe = VolumeProbe::new(head, 0x1_0010, &mut small);
    assert_eq!(BtrfsDriver.identify(&mut probe).unwrap(), None);
    let opened = BtrfsDriver
        .open(&mut Cursor::new(&built.bytes), built.bytes.len() as u64)
        .unwrap();
    let summary = opened
        .scan(
            &mut Cursor::new(&built.bytes),
            limits(),
            &CancelToken::default(),
            &mut |_| Ok(()),
        )
        .unwrap();
    assert_eq!(summary.label.as_deref(), Some("TEST"));
}

#[test]
fn checksums_of_every_type_are_checked() {
    for csum in [
        CsumType::Crc32c,
        CsumType::XxHash64,
        CsumType::Sha256,
        CsumType::Blake2b,
    ] {
        let (mut fs, _) = standard();
        fs.csum = csum;
        let mut built = fs.build();
        assert_eq!(scan(&built.bytes).unwrap().len(), 11, "{csum:?}");
        // A changed byte in a tree block.
        let at = *built.nodes.last().unwrap() + 200;
        built.bytes[at] ^= 1;
        let result = scan(&built.bytes);
        assert!(
            matches!(&result, Err(DiskError::Invalid(reason)) if reason.contains("checksum")),
            "{csum:?}: {result:?}"
        );
    }
}

#[test]
fn deep_trees_with_many_entries_are_walked() {
    let mut fs = Fs {
        leaf_items: 7,
        fanout: 3,
        ..Fs::default()
    };
    fs.folder(FS_TREE, ROOT_DIR);
    for index in 0..300_u64 {
        let inode = 1000 + index;
        fs.file(
            FS_TREE,
            ROOT_DIR,
            inode,
            &format!("file {index:03}"),
            1,
            vec![(0, inline(0, 1, &[u8::try_from(index % 256).unwrap()]))],
        );
    }
    let built = fs.build();
    let entries = scan(&built.bytes).unwrap();
    assert_eq!(entries.len(), 300);
    let volume = open(&built.bytes).unwrap();
    for index in [0_u64, 150, 299] {
        let entry = find(&entries, &format!("file {index:03}"));
        assert_eq!(
            read(&built.bytes, &volume, entry).unwrap(),
            [u8::try_from(index % 256).unwrap()]
        );
    }
    // The entry limit.
    let error = scan_with(
        &built.bytes,
        ScanLimits {
            max_entries: 50,
            max_depth: 64,
        },
    )
    .unwrap_err();
    assert!(matches!(error, DiskError::Invalid(_)), "{error:?}");
}

#[test]
fn folders_with_dir_items_only_are_listed() {
    let mut fs = Fs::default();
    fs.folder(FS_TREE, ROOT_DIR);
    fs.item(
        FS_TREE,
        Key::new(257, INODE_ITEM, 0),
        inode(0o100_600, 2, 1),
    );
    fs.item(FS_TREE, Key::new(257, EXTENT_DATA, 0), inline(0, 2, b"ok"));
    // Two names with the same hash in one item.
    let mut both = dir_entry(Key::new(257, INODE_ITEM, 0), b"one", 1);
    both.extend(dir_entry(Key::new(257, INODE_ITEM, 0), b"two", 1));
    fs.item(FS_TREE, Key::new(ROOT_DIR, DIR_ITEM, 12345), both);
    let entries = scan(&fs.build().bytes).unwrap();
    let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, ["one", "two"]);
}

/// A volume whose top level links the subvolume 256 as `sub` (folder entry
/// and root reference unless `unlinked`).
fn with_subvolume(unlinked: bool, refs: u32) -> Fs {
    let mut fs = Fs::default();
    fs.folder(FS_TREE, ROOT_DIR);
    fs.link(
        FS_TREE,
        ROOT_DIR,
        2,
        "sub",
        Key::new(256, ROOT_ITEM, u64::MAX),
    );
    fs.folder(256, ROOT_DIR);
    fs.file(
        256,
        ROOT_DIR,
        257,
        "x.txt",
        1,
        vec![(0, inline(0, 1, b"x"))],
    );
    if !unlinked {
        fs.root_items
            .push((Key::new(FS_TREE, ROOT_REF, 256), root_ref(ROOT_DIR, b"sub")));
    }
    fs.refs.insert(256, refs);
    fs
}

#[test]
fn subvolumes_are_folders_where_they_are_linked() {
    let built = with_subvolume(false, 1).build();
    let entries = scan(&built.bytes).unwrap();
    let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, ["sub", "sub/x.txt"]);
    let file = find(&entries, "sub/x.txt");
    assert_eq!(
        file.file,
        FileRef {
            offset: 257,
            aux: 256
        }
    );
    let volume = open(&built.bytes).unwrap();
    assert_eq!(read(&built.bytes, &volume, file).unwrap(), b"x");
    // In a snapshot, a subvolume nested in its source has no root reference
    // from the snapshot: an empty folder. So is a deleted subvolume.
    for (unlinked, refs) in [(true, 1), (false, 0)] {
        let entries = scan(&with_subvolume(unlinked, refs).build().bytes).unwrap();
        let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, ["sub"], "{unlinked} {refs}");
        assert!(entries[0].is_dir());
    }
    // A missing subvolume tree: also an empty folder; an invalid id: damaged.
    let mut fs = with_subvolume(false, 1);
    fs.link(
        FS_TREE,
        ROOT_DIR,
        3,
        "gone",
        Key::new(300, ROOT_ITEM, u64::MAX),
    );
    assert_eq!(scan(&fs.build().bytes).unwrap().len(), 3);
    let mut fs = with_subvolume(false, 1);
    fs.link(
        FS_TREE,
        ROOT_DIR,
        3,
        "bad",
        Key::new(7, ROOT_ITEM, u64::MAX),
    );
    assert!(matches!(
        scan(&fs.build().bytes),
        Err(DiskError::Invalid(_))
    ));
}

#[test]
fn loops_depth_and_bad_entries_are_refused() {
    // A folder linking the root folder again.
    let mut fs = Fs::default();
    fs.folder(FS_TREE, ROOT_DIR);
    fs.folder(FS_TREE, 257);
    fs.link(FS_TREE, ROOT_DIR, 2, "a", Key::new(257, INODE_ITEM, 0));
    fs.link(FS_TREE, 257, 2, "up", Key::new(ROOT_DIR, INODE_ITEM, 0));
    let error = scan(&fs.build().bytes).unwrap_err();
    assert!(
        matches!(&error, DiskError::Invalid(reason) if reason.contains("more than once")),
        "{error:?}"
    );
    // A subvolume linking itself.
    let mut fs = with_subvolume(false, 1);
    fs.link(
        256,
        ROOT_DIR,
        3,
        "again",
        Key::new(256, ROOT_ITEM, u64::MAX),
    );
    fs.root_items
        .push((Key::new(256, ROOT_REF, 256), root_ref(ROOT_DIR, b"again")));
    assert!(matches!(
        scan(&fs.build().bytes),
        Err(DiskError::Invalid(_))
    ));
    // Nesting.
    let mut fs = Fs::default();
    fs.folder(FS_TREE, ROOT_DIR);
    for depth in 0..5_u64 {
        let inode = 300 + depth;
        let parent = if depth == 0 { ROOT_DIR } else { inode - 1 };
        fs.folder(FS_TREE, inode);
        fs.link(FS_TREE, parent, 2, "d", Key::new(inode, INODE_ITEM, 0));
    }
    let built = fs.build();
    assert_eq!(scan(&built.bytes).unwrap().len(), 5);
    let error = scan_with(
        &built.bytes,
        ScanLimits {
            max_entries: 100,
            max_depth: 3,
        },
    )
    .unwrap_err();
    assert!(matches!(&error, DiskError::Invalid(reason) if reason.contains("nested")));
    // Names with a slash, "..", entries to missing inodes or of other kinds.
    for (name, location) in [
        ("a/b", Key::new(257, INODE_ITEM, 0)),
        ("..", Key::new(257, INODE_ITEM, 0)),
        ("missing", Key::new(999, INODE_ITEM, 0)),
        ("odd", Key::new(257, EXTENT_DATA, 0)),
    ] {
        let mut fs = Fs::default();
        fs.folder(FS_TREE, ROOT_DIR);
        fs.item(
            FS_TREE,
            Key::new(257, INODE_ITEM, 0),
            inode(0o100_644, 0, 0),
        );
        fs.link(FS_TREE, ROOT_DIR, 2, name, location);
        assert!(
            matches!(scan(&fs.build().bytes), Err(DiskError::Invalid(_))),
            "{name}"
        );
    }
}

/// Extent tree v2 and the RAID stripe tree are still experimental in Linux
/// and btrfs-progs (task B4 is blocked on that): a volume using either is
/// refused as unsupported features, naming the feature in the message and its
/// specification name and bit in the diagnosis items.
#[test]
fn experimental_formats_are_refused_by_name() {
    let (fs, _) = standard();
    for (bits, message, items) in [
        (
            1 << 13,
            "extent tree v2",
            vec![("extent_tree_v2", "0x2000")],
        ),
        (
            1 << 14,
            "RAID stripe tree",
            vec![("raid_stripe_tree", "0x4000")],
        ),
        (
            (1 << 13) | (1 << 14),
            "extent tree v2, RAID stripe tree",
            vec![("extent_tree_v2", "0x2000"), ("raid_stripe_tree", "0x4000")],
        ),
    ] {
        let mut features = fs.clone();
        // A zoned volume, as the stripe tree is used for RAID on zoned
        // devices; zoned alone is read.
        features.incompat |= (1 << 12) | bits;
        let Err(DiskError::Refused(refusal)) = open(&features.build().bytes) else {
            panic!("{message}: not refused");
        };
        assert_eq!(refusal.category, Category::Features);
        assert_eq!(
            refusal.message,
            format!("this Btrfs file system uses features that are not supported: {message}")
        );
        let found: Vec<(&str, Option<&str>)> = refusal
            .items
            .iter()
            .map(|item| (item.name.as_str(), item.value.as_deref()))
            .collect();
        let expected: Vec<(&str, Option<&str>)> = items
            .iter()
            .map(|(name, value)| (*name, Some(*value)))
            .collect();
        assert_eq!(found, expected, "{message}");
        // The other bits of the superblock are shown as facts.
        assert!(!refusal.facts.is_empty(), "{message}");
    }
}

#[test]
fn unsupported_volumes_and_files_say_why() {
    let (fs, _) = standard();
    let mut raid = fs.clone();
    // RAID5 is read, but not on one stripe.
    raid.data_kind = 1 | (1 << 7);
    let error = open(&raid.build().bytes).unwrap_err();
    assert!(
        matches!(&error, DiskError::Invalid(reason) if reason.contains("bad stripe count")),
        "{error:?}"
    );
    let mut features = fs.clone();
    features.incompat |= (1 << 13) | (1 << 40);
    let reason = unsupported(open(&features.build().bytes).unwrap_err());
    assert_eq!(
        reason,
        "this Btrfs file system uses features that are not supported: extent tree v2, 0x10000000000"
    );
    // Encrypted extents and unknown compression fail to read, with a reason.
    let mut odd = Fs::default();
    odd.folder(FS_TREE, ROOT_DIR);
    let mut encrypted = inline(0, 3, b"abc");
    encrypted[17] = 1;
    odd.file(FS_TREE, ROOT_DIR, 257, "encrypted", 3, vec![(0, encrypted)]);
    odd.file(
        FS_TREE,
        ROOT_DIR,
        258,
        "unknown",
        3,
        vec![(0, inline(9, 3, b"abc"))],
    );
    let built = odd.build();
    let volume = open(&built.bytes).unwrap();
    let entries = scan(&built.bytes).unwrap();
    for (name, reason) in [
        ("encrypted", "encrypted Btrfs files are not supported"),
        (
            "unknown",
            "this Btrfs file is compressed with a method that is not supported",
        ),
    ] {
        let error = read(&built.bytes, &volume, find(&entries, name)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        assert_eq!(error.to_string(), reason);
    }
}

#[test]
fn damaged_superblocks_fall_back_to_a_mirror() {
    let (mut fs, expected) = standard();
    fs.len = 0x400_0000 + 0x1000;
    let mut built = fs.build();
    // The mirror at 64 MiB: a copy of the primary with its own address.
    let mut mirror = built.bytes[0x1_0000..0x1_1000].to_vec();
    put64(&mut mirror, 0x30, 0x400_0000);
    let sum = CsumType::Crc32c.compute(&mirror[32..]);
    mirror[..32].copy_from_slice(&sum);
    built.bytes[0x400_0000..0x400_1000].copy_from_slice(&mirror);
    built.bytes[0x1_0100] ^= 0xFF;
    let entries = scan(&built.bytes).unwrap();
    let volume = open(&built.bytes).unwrap();
    let (path, data) = &expected[1];
    assert_eq!(
        &read(&built.bytes, &volume, find(&entries, path)).unwrap(),
        data
    );
    // Without a mirror the primary's damage is the reason.
    let (fs, _) = standard();
    let mut built = fs.build();
    built.bytes[0x1_0100] ^= 0xFF;
    let error = open(&built.bytes).unwrap_err();
    assert!(
        matches!(&error, DiskError::Invalid(reason) if reason.contains("superblock checksum")),
        "{error:?}"
    );
}

#[test]
fn dup_metadata_survives_a_damaged_copy() {
    let (mut fs, expected) = standard();
    fs.dup = true;
    let mut built = fs.build();
    assert_eq!(scan(&built.bytes).unwrap().len(), 11);
    // Damage the first copy of every block.
    let firsts: Vec<usize> = built.nodes.iter().copied().step_by(2).collect();
    for at in firsts {
        built.bytes[at + 300] ^= 0x55;
    }
    let entries = scan(&built.bytes).unwrap();
    let volume = open(&built.bytes).unwrap();
    for (path, data) in &expected {
        assert_eq!(
            &read(&built.bytes, &volume, find(&entries, path)).unwrap(),
            data
        );
    }
}

#[test]
fn bad_extents_fail_cleanly() {
    let cases: Vec<Vec<u8>> = vec![
        // Past the disk extent, past the chunks, too large compressed sizes,
        // a compressed extent that does not decode.
        regular(1, 0, 4096, (DATA_AT, 4096), 2048, 4096),
        regular(1, 0, 4096, (u64::MAX - 10, 4096), 0, 4096),
        regular(1, 0, 4096, (1 << 40, 4096), 0, 4096),
        regular(1, 1, 1 << 20, (DATA_AT, 4096), 0, 4096),
        regular(1, 1, 4096, (DATA_AT, 1 << 20), 0, 4096),
        regular(1, 1, 4096, (DATA_AT, 4096), 0, 4096),
        regular(1, 2, 4096, (DATA_AT, 4096), 0, 4096),
        regular(1, 3, 4096, (DATA_AT, 4096), 0, 4096),
        regular(3, 0, 4096, (DATA_AT, 4096), 0, 4096),
        inline(1, 4096, b"not zlib"),
        inline(1, 1 << 30, b"not zlib"),
        vec![0; 10],
    ];
    for (index, extent) in cases.into_iter().enumerate() {
        let mut fs = Fs::default();
        fs.folder(FS_TREE, ROOT_DIR);
        fs.data.push((DATA_AT, vec![0x5A; 4096]));
        fs.file(FS_TREE, ROOT_DIR, 257, "f", 4096, vec![(0, extent)]);
        let built = fs.build();
        let volume = open(&built.bytes).unwrap();
        let entries = scan(&built.bytes).unwrap();
        let result = read(&built.bytes, &volume, find(&entries, "f"));
        assert!(result.is_err(), "case {index}: {result:?}");
    }
}

#[test]
fn cancelling_stops_the_scan() {
    let (fs, _) = standard();
    let built = fs.build();
    let volume = open(&built.bytes).unwrap();
    let cancel = CancelToken::default();
    cancel.cancel();
    let result = volume.scan(
        &mut Cursor::new(&built.bytes),
        limits(),
        &cancel,
        &mut |_| Ok(()),
    );
    assert!(matches!(result, Err(DiskError::Cancelled)));
}

/// The error of reading `path` of `bytes`.
fn read_error(bytes: &[u8], path: &str) -> std::io::Error {
    let volume = open(bytes).unwrap();
    let entries = scan(bytes).unwrap();
    read(bytes, &volume, find(&entries, path)).unwrap_err()
}

fn mismatch(path: &str, offset: u64) -> String {
    format!("The data of {path} is damaged (checksum mismatch at {offset})")
}

#[test]
fn data_checksums_of_every_type_are_verified() {
    for csum in [
        CsumType::Crc32c,
        CsumType::XxHash64,
        CsumType::Sha256,
        CsumType::Blake2b,
    ] {
        let (mut fs, expected) = standard();
        fs.csum = csum;
        fs.checksum_data();
        let built = fs.build();
        let entries = scan(&built.bytes).unwrap();
        let volume = open(&built.bytes).unwrap();
        for (path, data) in &expected {
            let read = read(&built.bytes, &volume, find(&entries, path)).unwrap();
            assert!(read == *data, "{csum:?} {path}");
        }
        // A changed byte in the second sector an uncompressed extent uses, in
        // a compressed extent, and in a disk extent two files share.
        for (at, path, offset) in [
            (DATA_AT + 9000, "holes.bin", 4096),
            (DATA_AT + 0x1_0000 + 10, "zlib.bin", 0),
            (DATA_AT + 0x4_0000 + 10, "zlib.bin", 131_072),
            (DATA_AT + 0x6_0000 + 3, "zstd.bin", 0),
            (DATA_AT + 0x8_0000 + 3, "lzo.bin", 0),
            (DATA_AT + 100, "holes.bin", 16384),
        ] {
            let mut bytes = built.bytes.clone();
            bytes[usize::try_from(at).unwrap()] ^= 1;
            let error = read_error(&bytes, path);
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
            assert_eq!(error.to_string(), mismatch(path, offset), "{csum:?}");
        }
    }
}

#[test]
fn files_without_checksums_are_read_unverified() {
    let (mut fs, _) = standard();
    fs.checksum_data();
    // The inode of holes.bin has NODATASUM.
    for (key, data) in fs.trees.get_mut(&FS_TREE).unwrap() {
        if *key == Key::new(258, INODE_ITEM, 0) {
            put64(data, 64, 1);
        }
    }
    let mut built = fs.build();
    built.bytes[usize::try_from(DATA_AT + 5000).unwrap()] ^= 1;
    let volume = open(&built.bytes).unwrap();
    let entries = scan(&built.bytes).unwrap();
    let read_back = read(&built.bytes, &volume, find(&entries, "holes.bin")).unwrap();
    assert_eq!(read_back[904], pattern(16384, 1)[5000] ^ 1);
    // No checksum tree at all.
    let (fs, _) = standard();
    let mut built = fs.build();
    built.bytes[usize::try_from(DATA_AT + 0x1_0000 + 10).unwrap()] ^= 1;
    let volume = open(&built.bytes).unwrap();
    let entries = scan(&built.bytes).unwrap();
    assert!(read(&built.bytes, &volume, find(&entries, "holes.bin")).is_ok());
    // A checksum item of a bad size fails the read.
    let (mut fs, _) = standard();
    fs.item(
        CSUM_TREE,
        Key::new(EXTENT_CSUM_OBJECTID, EXTENT_CSUM, DATA_AT),
        vec![0; 7],
    );
    let error = read_error(&fs.build().bytes, "holes.bin");
    assert!(error.to_string().contains("checksum item"), "{error}");
}

#[test]
fn a_damaged_dup_data_copy_is_read_from_the_other() {
    let data = pattern(8192, 9);
    let mut fs = Fs {
        dup_data: true,
        ..Fs::default()
    };
    fs.folder(FS_TREE, ROOT_DIR);
    fs.file(
        FS_TREE,
        ROOT_DIR,
        257,
        "dup.bin",
        8192,
        vec![(0, regular(1, 0, 8192, (DUP_DATA_AT, 8192), 0, 8192))],
    );
    fs.item(
        CSUM_TREE,
        Key::new(EXTENT_CSUM_OBJECTID, EXTENT_CSUM, DUP_DATA_AT),
        sums(fs.csum, &data),
    );
    let mut built = fs.build();
    for copy in DUP_DATA_COPIES {
        let at = usize::try_from(copy).unwrap();
        built.bytes[at..at + data.len()].copy_from_slice(&data);
    }
    let first = usize::try_from(DUP_DATA_COPIES[0]).unwrap();
    let second = usize::try_from(DUP_DATA_COPIES[1]).unwrap();
    built.bytes[first + 5000] ^= 1;
    let volume = open(&built.bytes).unwrap();
    let entries = scan(&built.bytes).unwrap();
    assert_eq!(
        read(&built.bytes, &volume, find(&entries, "dup.bin")).unwrap(),
        data
    );
    built.bytes[second + 6000] ^= 1;
    let error = read_error(&built.bytes, "dup.bin");
    assert_eq!(error.to_string(), mismatch("dup.bin", 4096));
}

/// Where the chunks on other devices lie (logical addresses).
const OTHER_AT: u64 = 0x1_0000_0000;
const MIRRORED_AT: u64 = 0x2_0000_0000;

/// A file system of `devices` devices whose volume (device 1) holds every
/// tree: `lost.bin` lies in a SINGLE chunk on device 2, `mirrored.bin` in a
/// RAID1 chunk on devices 2 and 1. Returns it and the data of both.
fn on_two_devices(devices: u64) -> (Fs, Vec<u8>, Vec<u8>) {
    let lost = pattern(5000, 3);
    let mut mirrored = pattern(12288, 4);
    let mut fs = Fs {
        devices,
        ..Fs::default()
    };
    fs.chunks = vec![
        (OTHER_AT, chunk_item_on(0x1_0000, 1, &[(2, 0)])),
        (
            MIRRORED_AT,
            chunk_item_on(0x1_0000, 1 | (1 << 4), &[(2, 0x1_0000), (1, DATA_AT)]),
        ),
    ];
    fs.folder(FS_TREE, ROOT_DIR);
    fs.file(
        FS_TREE,
        ROOT_DIR,
        257,
        "lost.bin",
        5000,
        vec![(0, regular(1, 0, 8192, (OTHER_AT, 8192), 0, 8192))],
    );
    fs.file(
        FS_TREE,
        ROOT_DIR,
        258,
        "mirrored.bin",
        9000,
        vec![(0, regular(1, 0, 12288, (MIRRORED_AT, 12288), 0, 12288))],
    );
    // Device 1 holds the second copy of the RAID1 chunk at DATA_AT.
    fs.data.push((DATA_AT, mirrored.clone()));
    let sums = sums(fs.csum, &mirrored);
    fs.item(
        CSUM_TREE,
        Key::new(EXTENT_CSUM_OBJECTID, EXTENT_CSUM, MIRRORED_AT),
        sums,
    );
    mirrored.truncate(9000);
    (fs, lost, mirrored)
}

#[test]
fn files_on_a_missing_device_fail_and_mirrored_ones_read() {
    let (fs, _, mirrored) = on_two_devices(2);
    let built = fs.build();
    let volume = open(&built.bytes).unwrap();
    let entries = scan(&built.bytes).unwrap();
    assert_eq!(
        read(&built.bytes, &volume, find(&entries, "mirrored.bin")).unwrap(),
        mirrored
    );
    let error = read_error(&built.bytes, "lost.bin");
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(
        error.to_string(),
        "The data of lost.bin lies on device 2 of the Btrfs file system, which is missing"
    );
    // A file system of one device has no chunks elsewhere.
    let (fs, _, _) = on_two_devices(1);
    let error = open(&fs.build().bytes).unwrap_err();
    assert!(
        matches!(&error, DiskError::Invalid(reason) if reason.contains("another device")),
        "{error:?}"
    );
}

#[test]
fn a_superblock_without_devices_is_damaged() {
    let (mut fs, _) = standard();
    fs.devices = 0;
    assert!(open(&fs.build().bytes).is_err());
}

/// New data the log of [`logged`] points to.
const LOGGED_AT: u64 = DATA_AT + 0x2_0000;

/// A volume whose log tree changes the top level: a file rewritten, one
/// deleted, two added (by folder entry and by inode reference only), two
/// renamed (by inode reference and by extended reference), a file grown with
/// a new extent (and its checksums in the log), a folder emptied. Returns it
/// and the listing and contents after the replay.
/// Contents by path.
type Contents = Vec<(&'static str, Vec<u8>)>;

fn logged() -> (Fs, Vec<&'static str>, Contents) {
    let mut fs = Fs::default();
    fs.folder(FS_TREE, ROOT_DIR);
    let old = pattern(8192, 7);
    fs.data.push((DATA_AT, old.clone()));
    fs.file(
        FS_TREE,
        ROOT_DIR,
        257,
        "kept.txt",
        3,
        vec![(0, inline(0, 3, b"old"))],
    );
    fs.file(
        FS_TREE,
        ROOT_DIR,
        258,
        "deleted.txt",
        4,
        vec![(0, inline(0, 4, b"gone"))],
    );
    fs.file(
        FS_TREE,
        ROOT_DIR,
        259,
        "renamed-old.txt",
        5,
        vec![(0, inline(0, 5, b"moved"))],
    );
    fs.file(
        FS_TREE,
        ROOT_DIR,
        260,
        "grown.bin",
        8192,
        vec![(0, regular(1, 0, 8192, (DATA_AT, 8192), 0, 8192))],
    );
    fs.folder(FS_TREE, 261);
    fs.link(FS_TREE, ROOT_DIR, 261, "dir", Key::new(261, INODE_ITEM, 0));
    fs.file(FS_TREE, 261, 262, "a.txt", 1, vec![(0, inline(0, 1, b"a"))]);
    fs.file(
        FS_TREE,
        ROOT_DIR,
        263,
        "ext-old.txt",
        3,
        vec![(0, inline(0, 3, b"ext"))],
    );
    fs.item(
        FS_TREE,
        Key::new(263, INODE_EXTREF, 1),
        inode_extref(ROOT_DIR, 263, b"ext-old.txt"),
    );
    // Extended attributes: kept.txt (logged in full: the log's only) and
    // ext-old.txt (not logged in full: one item replaced by the log).
    for (inode, name, value) in [
        (257, b"user.old".as_slice(), b"committed".as_slice()),
        (263, b"user.a", b"1"),
        (263, b"user.b", b"2"),
    ] {
        let (key, item) = xattr_item(inode, &[(name, value)]);
        fs.item(FS_TREE, key, item);
    }
    for (inode, name, value) in [
        (257, b"user.new".as_slice(), b"logged".as_slice()),
        (263, b"user.b", b"logged"),
    ] {
        let (key, item) = xattr_item(inode, &[(name, value)]);
        fs.logged(FS_TREE, key, item);
    }
    fs.checksum_data();
    // The log.
    let new = pattern(4096, 8);
    let new_sums = sums(fs.csum, &new);
    fs.data.push((LOGGED_AT, new.clone()));
    fs.logged(
        FS_TREE,
        Key::new(257, INODE_ITEM, 0),
        inode(0o100_644, 3, 999),
    )
    .logged(FS_TREE, Key::new(257, EXTENT_DATA, 0), inline(0, 3, b"new"))
    .logged(
        FS_TREE,
        Key::new(ROOT_DIR, DIR_LOG_INDEX, 258),
        dir_log(258),
    )
    .logged(
        FS_TREE,
        Key::new(270, INODE_ITEM, 0),
        inode(0o100_644, 5, 999),
    )
    .logged(
        FS_TREE,
        Key::new(ROOT_DIR, DIR_INDEX, 270),
        dir_entry(Key::new(270, INODE_ITEM, 0), b"new.txt", 1),
    )
    .logged(
        FS_TREE,
        Key::new(270, EXTENT_DATA, 0),
        inline(0, 5, b"fresh"),
    )
    .logged(
        FS_TREE,
        Key::new(271, INODE_ITEM, 0),
        inode(0o100_644, 1, 999),
    )
    .logged(
        FS_TREE,
        Key::new(271, INODE_REF, ROOT_DIR),
        inode_ref(271, b"ref-only.txt"),
    )
    .logged(FS_TREE, Key::new(271, EXTENT_DATA, 0), inline(0, 1, b"r"))
    .logged(
        FS_TREE,
        Key::new(259, INODE_REF, ROOT_DIR),
        inode_ref(280, b"renamed-new.txt"),
    )
    .logged(
        FS_TREE,
        Key::new(260, INODE_ITEM, 0),
        inode(0o100_644, 12288, 999),
    )
    .logged(
        FS_TREE,
        Key::new(260, EXTENT_DATA, 4096),
        regular(1, 0, 4096, (LOGGED_AT, 4096), 0, 4096),
    )
    .logged(
        FS_TREE,
        Key::new(EXTENT_CSUM_OBJECTID, EXTENT_CSUM, LOGGED_AT),
        new_sums,
    )
    .logged(
        FS_TREE,
        Key::new(263, INODE_EXTREF, 99),
        inode_extref(ROOT_DIR, 290, b"ext-new.txt"),
    )
    .logged(FS_TREE, Key::new(261, DIR_LOG_INDEX, 0), dir_log(u64::MAX))
    .logged(FS_TREE, Key::new(261, DIR_LOG_ITEM, 0), dir_log(u64::MAX));
    let mut grown = old[..4096].to_vec();
    grown.extend_from_slice(&new);
    grown.resize(12288, 0);
    let listing = vec![
        "dir",
        "ext-new.txt",
        "grown.bin",
        "kept.txt",
        "new.txt",
        "ref-only.txt",
        "renamed-new.txt",
    ];
    let contents = vec![
        ("kept.txt", b"new".to_vec()),
        ("new.txt", b"fresh".to_vec()),
        ("ref-only.txt", b"r".to_vec()),
        ("renamed-new.txt", b"moved".to_vec()),
        ("ext-new.txt", b"ext".to_vec()),
        ("grown.bin", grown),
    ];
    (fs, listing, contents)
}

fn paths(entries: &[VolumeEntry]) -> Vec<&str> {
    let mut paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    paths.sort_unstable();
    paths
}

#[test]
fn the_log_tree_is_laid_over_the_committed_trees() {
    for (leaf_items, fanout) in [(usize::MAX, 100), (3, 2)] {
        let (mut fs, listing, contents) = logged();
        fs.leaf_items = leaf_items;
        fs.fanout = fanout;
        let built = fs.build();
        let volume = open(&built.bytes).unwrap();
        assert_eq!(volume.log_state, super::LogState::Replayed);
        assert_eq!(
            volume.notes(),
            ["Not cleanly unmounted: the changes in the log tree are shown"]
        );
        assert_eq!(
            BtrfsDriver.notes(&mut Cursor::new(&built.bytes), built.bytes.len() as u64),
            volume.notes()
        );
        let entries = scan(&built.bytes).unwrap();
        assert_eq!(paths(&entries), listing);
        for (path, data) in contents {
            let entry = find(&entries, path);
            assert_eq!(entry.size, data.len() as u64, "{path}");
            assert_eq!(read(&built.bytes, &volume, entry).unwrap(), data, "{path}");
        }
        assert_eq!(
            find(&entries, "kept.txt").modified,
            Some(std::time::UNIX_EPOCH + std::time::Duration::new(999, 5))
        );
        // The checksums of the log are checked.
        let mut bytes = built.bytes.clone();
        bytes[usize::try_from(LOGGED_AT + 10).unwrap()] ^= 1;
        assert_eq!(
            read_error(&bytes, "grown.bin").to_string(),
            mismatch("grown.bin", 4096)
        );
    }
    // Without a log: the committed state, and nothing to note.
    let (mut fs, _, _) = logged();
    fs.log.clear();
    let built = fs.build();
    assert_eq!(open(&built.bytes).unwrap().notes(), Vec::<String>::new());
    assert_eq!(paths(&scan(&built.bytes).unwrap()), COMMITTED,);
}

#[test]
fn the_quick_view_notes_a_replayed_or_ignored_log() {
    use crate::archive::summary::{ImageSummary, SummaryInput, summarize};
    let notes = |bytes: &[u8]| {
        let cancel = CancelToken::default();
        let input = SummaryInput {
            name: "volume.img",
            path: None,
            cancel: &cancel,
            max_contents: 10,
        };
        match summarize(&mut Cursor::new(bytes), bytes.len() as u64, &input) {
            Ok(Some(ImageSummary::Disk(disk))) => disk.volumes[0].notes.clone(),
            other => panic!("{other:?}"),
        }
    };
    let (fs, _, _) = logged();
    assert_eq!(
        notes(&fs.build().bytes),
        ["Not cleanly unmounted: the changes in the log tree are shown"]
    );
    let (mut fs, _, _) = logged();
    fs.logged(FS_TREE, Key::new(ROOT_DIR, DIR_LOG_INDEX, 500), dir_log(10));
    let found = notes(&fs.build().bytes);
    assert!(
        found[0].contains("ignored (a Btrfs log range is damaged)"),
        "{found:?}"
    );
    let (mut fs, _, _) = logged();
    fs.log.clear();
    assert_eq!(notes(&fs.build().bytes), Vec::<String>::new());
}

/// The listing of [`logged`] without its log.
const COMMITTED: [&str; 7] = [
    "deleted.txt",
    "dir",
    "dir/a.txt",
    "ext-old.txt",
    "grown.bin",
    "kept.txt",
    "renamed-old.txt",
];

#[test]
fn a_damaged_log_tree_is_ignored() {
    let damage: Vec<(Key, Vec<u8>)> = vec![
        // A range that ends before it starts, or is truncated.
        (Key::new(ROOT_DIR, DIR_LOG_INDEX, 500), dir_log(10)),
        (Key::new(ROOT_DIR, DIR_LOG_ITEM, 0), vec![1, 2, 3]),
        // Two entries in an index item, a bad name.
        (Key::new(ROOT_DIR, DIR_INDEX, 300), {
            let mut both = dir_entry(Key::new(257, INODE_ITEM, 0), b"x", 1);
            both.extend(dir_entry(Key::new(257, INODE_ITEM, 0), b"y", 1));
            both
        }),
        (Key::new(ROOT_DIR, DIR_ITEM, 300), vec![0; 31]),
        // A truncated inode, inode references and extent.
        (Key::new(300, INODE_ITEM, 0), vec![0; 100]),
        (Key::new(300, INODE_REF, ROOT_DIR), inode_ref(1, b"")),
        (Key::new(300, INODE_EXTREF, 1), vec![0; 12]),
        (Key::new(300, EXTENT_DATA, 0), vec![0; 10]),
        // Checksums of a bad size.
        (
            Key::new(EXTENT_CSUM_OBJECTID, EXTENT_CSUM, LOGGED_AT),
            vec![0; 6],
        ),
    ];
    for (key, data) in damage {
        let (mut fs, _, _) = logged();
        fs.logged(FS_TREE, key, data);
        let built = fs.build();
        let volume = open(&built.bytes).unwrap();
        assert!(
            matches!(volume.log_state, super::LogState::Ignored(_)),
            "{key:?}"
        );
        let notes = volume.notes();
        assert!(notes[0].contains("damaged and was ignored"), "{notes:?}");
        let entries = scan(&built.bytes).unwrap();
        assert_eq!(paths(&entries), COMMITTED, "{key:?}");
        assert_eq!(
            read(&built.bytes, &volume, find(&entries, "kept.txt")).unwrap(),
            b"old"
        );
    }
    // A log root that is no tree block, and a log of a bad subvolume id.
    let (fs, _, _) = logged();
    let mut built = fs.build();
    put64(&mut built.bytes[0x1_0000..], 0x60, NODES_AT + 0x8_0000);
    built.resign();
    assert!(matches!(
        open(&built.bytes).unwrap().log_state,
        super::LogState::Ignored(_)
    ));
    let (mut fs, _, _) = logged();
    fs.logged(7, Key::new(256, INODE_ITEM, 0), inode(0o40_755, 0, 0));
    let built = fs.build();
    assert!(matches!(
        open(&built.bytes).unwrap().log_state,
        super::LogState::Ignored(_)
    ));
    // A log of a subvolume that no longer exists is skipped.
    let (mut fs, listing, _) = logged();
    fs.logged(400, Key::new(256, INODE_ITEM, 0), inode(0o40_755, 0, 0));
    let built = fs.build();
    assert_eq!(
        open(&built.bytes).unwrap().log_state,
        super::LogState::Replayed
    );
    assert_eq!(paths(&scan(&built.bytes).unwrap()), listing);
}

/// The extended attributes of `path` of the volume `bytes`: (name, value
/// as text where it is text), and the extended data.
fn xattrs_of(bytes: &[u8], path: &str) -> Result<Vec<(String, Option<String>)>, DiskError> {
    let volume = open(bytes).unwrap();
    let entries = scan(bytes).unwrap();
    let entry = find(&entries, path);
    let extended = volume.extended(&mut Cursor::new(bytes), entry.file)?;
    Ok(extended
        .xattrs()
        .iter()
        .map(|xattr| {
            (
                xattr.name.clone(),
                super::super::xattr_text(&xattr.name, &xattr.value),
            )
        })
        .collect())
}

fn texts(pairs: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.map(str::to_owned)))
        .collect()
}

#[test]
fn extended_attributes_are_read_with_acls_decoded() {
    for (leaf_items, fanout) in [(usize::MAX, 100), (2, 2)] {
        let (mut fs, _) = standard();
        fs.leaf_items = leaf_items;
        fs.fanout = fanout;
        let built = fs.build();
        // In key order (name hashes); every namespace is listed.
        let mut expected = texts(&[
            (
                "system.posix_acl_access",
                Some("user::rw-,user:1234:r--,group::r--,mask::r--,other::---"),
            ),
            ("user.comment", Some("hi")),
            ("security.selinux", Some("system_u:object_r:user_home_t:s0")),
            ("trusted.binary", None),
        ]);
        expected.sort_by_key(|(name, _)| name_hash(name.as_bytes()));
        assert_eq!(xattrs_of(&built.bytes, "inline.txt").unwrap(), expected);
        assert_eq!(xattrs_of(&built.bytes, "holes.bin").unwrap(), []);
        // Only files have them: a folder or a special file is no member.
        for path in ["folder", "folder/pipe"] {
            assert!(xattrs_of(&built.bytes, path).is_err(), "{path}");
        }
    }
}

#[test]
fn logged_extended_attributes_replace_committed_ones() {
    let (fs, _, _) = logged();
    let built = fs.build();
    // kept.txt is logged in full: the replay deletes its other attributes.
    assert_eq!(
        xattrs_of(&built.bytes, "kept.txt").unwrap(),
        texts(&[("user.new", Some("logged"))])
    );
    // ext-new.txt is not: the logged item replaces the committed one of its
    // hash.
    let mut found = xattrs_of(&built.bytes, "ext-new.txt").unwrap();
    found.sort();
    assert_eq!(
        found,
        texts(&[("user.a", Some("1")), ("user.b", Some("logged"))])
    );
    // A damaged attribute item of the log ignores the log as a whole.
    let (mut fs, _, _) = logged();
    let (key, mut item) = xattr_item(263, &[(b"user.c", b"x")]);
    item[27] = 200;
    fs.logged(FS_TREE, key, item);
    let built = fs.build();
    assert!(matches!(
        open(&built.bytes).unwrap().log_state,
        super::LogState::Ignored(_)
    ));
    let mut found = xattrs_of(&built.bytes, "ext-old.txt").unwrap();
    found.sort();
    assert_eq!(
        found,
        texts(&[("user.a", Some("1")), ("user.b", Some("2"))])
    );
}

/// Regression: damaged attribute items (lengths past the item, a name of no
/// length or longer than any, another entry type, a name whose hash is not
/// the key's) fail the attributes of their file, not the scan or the data.
#[test]
fn damaged_extended_attribute_items_fail_cleanly() {
    type Damage = fn(&mut Key, &mut Vec<u8>);
    let damage: [(&str, Damage); 9] = [
        ("value past the item", |_, item| put16(item, 25, 100)),
        ("value of the largest length", |_, item| {
            put16(item, 25, u16::MAX);
        }),
        ("name past the item", |_, item| put16(item, 27, 40)),
        ("name of the largest length", |_, item| {
            put16(item, 27, u16::MAX);
        }),
        ("no name", |_, item| put16(item, 27, 0)),
        ("another type", |_, item| item[29] = 1),
        ("another hash", |key, _| key.offset ^= 1),
        ("cut head", |_, item| item.truncate(20)),
        ("a second entry cut short", |_, item| {
            let copy = item.clone();
            item.extend_from_slice(&copy[..31]);
        }),
    ];
    for (what, change) in damage {
        let (mut fs, expected) = standard();
        let (mut key, mut item) = xattr_item(258, &[(b"user.comment", b"hello")]);
        change(&mut key, &mut item);
        fs.item(FS_TREE, key, item);
        let built = fs.build();
        let error = xattrs_of(&built.bytes, "holes.bin").unwrap_err();
        assert!(error.to_string().contains("damaged"), "{what}: {error}");
        let volume = open(&built.bytes).unwrap();
        let entries = scan(&built.bytes).unwrap();
        let holes = find(&entries, "holes.bin");
        let data = &expected
            .iter()
            .find(|(name, _)| *name == "holes.bin")
            .unwrap()
            .1;
        assert!(
            read(&built.bytes, &volume, holes).unwrap() == *data,
            "{what}"
        );
    }
}

/// Regression: attributes past the bound of a file (64 KiB of names and
/// values) and a second attribute of one name are left out and named, never
/// failing the file.
#[test]
fn too_many_and_duplicate_extended_attributes_are_left_out() {
    let (mut fs, _) = standard();
    let value = vec![b'v'; 3000];
    let names: Vec<String> = (0..30).map(|index| format!("user.n{index:02}")).collect();
    for name in &names {
        let (key, item) = xattr_item(258, &[(name.as_bytes(), &value)]);
        fs.item(FS_TREE, key, item);
    }
    // Two entries of one name in one item.
    let (key, item) = xattr_item(
        259,
        &[(b"user.twice", b"first"), (b"user.twice", b"second")],
    );
    fs.item(FS_TREE, key, item);
    let built = fs.build();
    let volume = open(&built.bytes).unwrap();
    let entries = scan(&built.bytes).unwrap();
    let extended = volume
        .extended(
            &mut Cursor::new(&built.bytes),
            find(&entries, "holes.bin").file,
        )
        .unwrap();
    let kept = extended.xattrs().len();
    // 21 of 3008 bytes fit in 64 KiB.
    assert_eq!(kept, 21);
    assert_eq!(extended.omitted_xattr_count(), 30 - kept);
    assert_eq!(extended.omitted_xattrs().len(), 30 - kept);
    let mut all: Vec<&str> = extended
        .xattrs()
        .iter()
        .map(|xattr| xattr.name.as_str())
        .chain(extended.omitted_xattrs().iter().map(String::as_str))
        .collect();
    all.sort_unstable();
    assert_eq!(all, names);
    let extended = volume
        .extended(
            &mut Cursor::new(&built.bytes),
            find(&entries, "inline-zlib.txt").file,
        )
        .unwrap();
    assert_eq!(extended.xattrs().len(), 1);
    assert_eq!(extended.xattrs()[0].value, b"first");
    assert_eq!(extended.omitted_xattrs(), ["user.twice"]);
}

#[test]
fn sockets_and_block_devices_are_listed_with_their_kind() {
    let mut fs = Fs::default();
    fs.folder(FS_TREE, ROOT_DIR);
    let mut disk = inode(0o60_660, 0, 300);
    put64(&mut disk, 56, (8 << 20) | 1);
    let mut unknown = inode(0o20_600, 0, 300);
    // Past the kernel's 32-bit `dev_t`: no number.
    put64(&mut unknown, 56, 1 << 40);
    for (number, name, item) in [
        (257, "socket", inode(0o140_755, 0, 300)),
        (258, "disk", disk),
        (259, "unknown", unknown),
    ] {
        fs.item(FS_TREE, Key::new(number, INODE_ITEM, 0), item);
        fs.link(
            FS_TREE,
            ROOT_DIR,
            number,
            name,
            Key::new(number, INODE_ITEM, 0),
        );
    }
    let entries = scan(&fs.build().bytes).unwrap();
    assert_eq!(
        find(&entries, "socket").kind,
        VolumeEntryKind::Special(SpecialFile::Socket)
    );
    assert_eq!(
        find(&entries, "disk").kind,
        VolumeEntryKind::Special(SpecialFile::BlockDevice(Some(DeviceNumber {
            major: 8,
            minor: 1
        })))
    );
    assert_eq!(
        find(&entries, "unknown").kind,
        VolumeEntryKind::Special(SpecialFile::CharDevice(None))
    );
}

/// Opens, scans and reads every file of `bytes`, ignoring errors.
fn exercise(bytes: &[u8]) {
    let Ok(volume) = open(bytes) else {
        return;
    };
    let mut entries = Vec::new();
    let _ = volume.scan(
        &mut Cursor::new(bytes),
        ScanLimits {
            max_entries: 1000,
            max_depth: 16,
        },
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok(())
        },
    );
    for entry in entries {
        if entry.kind == VolumeEntryKind::File {
            let _ = volume.extended(&mut Cursor::new(bytes), entry.file);
        }
        if entry.kind == VolumeEntryKind::File
            && let Ok(mut reader) = volume.open_file(
                Box::new(Cursor::new(bytes)),
                entry.file,
                entry.size.min(1 << 22),
            )
        {
            let mut sink = Vec::new();
            let _ = reader.by_ref().take(1 << 22).read_to_end(&mut sink);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Random changes to tree blocks (checksums recomputed, so the parsers
    /// see them) and to the superblock never panic.
    #[test]
    fn corrupted_blocks_never_panic(
        flips in proptest::collection::vec((any::<proptest::sample::Index>(), 0..NODE, any::<u8>()), 1..12),
        superblock in proptest::collection::vec((0x20..0x1000_usize, any::<u8>()), 0..3),
        dup in any::<bool>(),
    ) {
        let (mut fs, _) = standard();
        fs.dup = dup;
        fs.leaf_items = 6;
        fs.fanout = 3;
        let mut built = fs.build();
        for (node, at, value) in flips {
            let node = built.nodes[node.index(built.nodes.len())];
            built.bytes[node + at] = value;
        }
        for (at, value) in superblock {
            built.bytes[0x1_0000 + at] = value;
        }
        built.resign();
        exercise(&built.bytes);
    }

    /// Random changes to the blocks of the log tree (checksums recomputed)
    /// never panic, and never keep the volume from opening.
    #[test]
    fn corrupted_log_items_never_panic(
        flips in proptest::collection::vec((any::<proptest::sample::Index>(), 101..NODE, any::<u8>()), 1..12),
    ) {
        let (mut fs, _, _) = logged();
        fs.leaf_items = 5;
        fs.fanout = 3;
        let mut built = fs.build();
        for (node, at, value) in flips {
            let node = built.log_nodes[node.index(built.log_nodes.len())];
            built.bytes[node + at] = value;
        }
        built.resign();
        prop_assert!(open(&built.bytes).is_ok());
        exercise(&built.bytes);
    }

    /// Truncated volumes and changed bytes anywhere (checksums not
    /// recomputed) never panic.
    #[test]
    fn truncated_or_changed_volumes_never_panic(
        len in 0..(4_usize << 20),
        flips in proptest::collection::vec((0..(4_usize << 20), any::<u8>()), 0..8),
    ) {
        let (fs, _) = standard();
        let mut built = fs.build();
        for (at, value) in flips {
            built.bytes[at] = value;
        }
        built.bytes.truncate(len);
        exercise(&built.bytes);
    }

    /// Random LZO input never panics and never exceeds its bound.
    #[test]
    fn random_lzo_never_panics(input in proptest::collection::vec(any::<u8>(), 0..600)) {
        let mut out = Vec::new();
        let _ = crate::archive::lzo::decompress(&input, &mut out, 4096);
        prop_assert!(out.len() <= 4096);
        if let Ok(out) = crate::archive::lzo::decompress_btrfs(&input, 4096, 8192) {
            prop_assert!(out.len() <= 8192);
        }
    }
}
