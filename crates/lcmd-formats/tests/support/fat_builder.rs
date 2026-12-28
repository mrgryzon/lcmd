//! A minimal FAT image writer for tests: FAT12 floppies (1.44 MB, 720 KB, a DOS
//! 1.x 360 KB floppy without a parameter block), a small FAT16 volume and FAT32
//! volumes, with a volume label, folders, VFAT long names (and 8.3 names with the
//! NT lower-case flags), attributes, times and fragmented files. It records where
//! it put every directory entry, cluster and FAT, so tests can corrupt specific
//! fields.
//!
//! Only std is used: the file is included by the core unit tests, the core
//! integration tests and the app's GUI tests.
#![allow(dead_code, clippy::all, clippy::pedantic)]

use std::collections::{BTreeMap, BTreeSet};

pub const SECTOR: usize = 512;
/// 2024-01-02 03:04:06, the default modification time (UTC when no local offset
/// is installed, as in the tests).
pub const DEFAULT_MTIME: i64 = 1_704_164_646;
pub const DEFAULT_DATE: u16 = ((2024 - 1980) << 9) | (1 << 5) | 2;
pub const DEFAULT_TIME: u16 = (3 << 11) | (4 << 5) | 3;

pub const ATTR_READ_ONLY: u8 = 0x01;
pub const ATTR_HIDDEN: u8 = 0x02;
pub const ATTR_SYSTEM: u8 = 0x04;
pub const ATTR_DIRECTORY: u8 = 0x10;
pub const ATTR_ARCHIVE: u8 = 0x20;

/// The kinds of volume the builder writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    /// 1.44 MB 3.5" floppy (FAT12).
    Floppy1440,
    /// 720 KB 3.5" floppy (FAT12, two sectors per cluster).
    Floppy720,
    /// 360 KB 5.25" DOS 1.x floppy without a BIOS parameter block.
    Dos1Floppy360,
    /// A 4.2 MB FAT16 volume.
    Fat16,
    /// A 2 MB FAT32 volume (fewer clusters than the specification wants, as
    /// some tools write; read as FAT32 by its boot sector).
    Fat32Small,
    /// A 35 MB FAT32 volume with more than 65 525 clusters.
    Fat32,
}

#[derive(Clone, Debug)]
enum Kind {
    Dir,
    File(Vec<u8>),
}

#[derive(Clone, Debug)]
struct Node {
    kind: Kind,
    attributes: u8,
    date: u16,
    time: u16,
}

#[derive(Clone, Debug)]
pub struct FatBuilder {
    preset: Preset,
    label: Option<String>,
    nodes: BTreeMap<String, Node>,
    fragmented: BTreeSet<String>,
}

#[derive(Clone, Debug)]
pub struct Built {
    pub bytes: Vec<u8>,
    /// 12, 16 or 32.
    pub fat_bits: u32,
    /// Byte offsets of the FAT copies.
    pub fats: Vec<usize>,
    pub fat_bytes: usize,
    pub root_start: usize,
    pub data_start: usize,
    pub cluster_bytes: usize,
    /// Byte offset of each entry's short (8.3) directory entry by path.
    pub entries: BTreeMap<String, usize>,
    /// Byte offset of the first long-name slot of each entry that has one.
    pub long_names: BTreeMap<String, usize>,
    /// The first cluster of each folder (`""`: the root, 0 unless FAT32).
    pub dirs: BTreeMap<String, u32>,
    /// The first cluster of each non-empty file.
    pub files: BTreeMap<String, u32>,
    /// The short names given to each entry.
    pub short_names: BTreeMap<String, String>,
}

impl Built {
    pub fn cluster_offset(&self, cluster: u32) -> usize {
        self.data_start + (cluster as usize - 2) * self.cluster_bytes
    }

    /// Sets the FAT entry of `cluster` in every copy.
    pub fn set_fat(&mut self, cluster: u32, value: u32) {
        for index in 0..self.fats.len() {
            let start = self.fats[index];
            set_fat_entry(&mut self.bytes[start..], self.fat_bits, cluster, value);
        }
    }

    pub fn fat(&self, cluster: u32) -> u32 {
        let fat = &self.bytes[self.fats[0]..];
        match self.fat_bits {
            12 => {
                let at = cluster as usize * 3 / 2;
                let raw = u16::from_le_bytes([fat[at], fat[at + 1]]) as u32;
                if cluster % 2 == 1 {
                    raw >> 4
                } else {
                    raw & 0xFFF
                }
            }
            16 => {
                let at = cluster as usize * 2;
                u16::from_le_bytes([fat[at], fat[at + 1]]) as u32
            }
            _ => {
                let at = cluster as usize * 4;
                u32::from_le_bytes([fat[at], fat[at + 1], fat[at + 2], fat[at + 3]]) & 0x0FFF_FFFF
            }
        }
    }

    /// The end-of-chain value of this FAT type.
    pub fn end(&self) -> u32 {
        match self.fat_bits {
            12 => 0xFFF,
            16 => 0xFFFF,
            _ => 0x0FFF_FFFF,
        }
    }

    /// Writes a little-endian `u16` into the short entry of `path` at `field`.
    pub fn set_entry_u16(&mut self, path: &str, field: usize, value: u16) {
        let at = self.entries[path] + field;
        self.bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    pub fn set_entry_u32(&mut self, path: &str, field: usize, value: u32) {
        let at = self.entries[path] + field;
        self.bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// Points the entry of `path` at `cluster` (low and, for FAT32, high word).
    pub fn set_entry_cluster(&mut self, path: &str, cluster: u32) {
        self.set_entry_u16(path, 26, cluster as u16);
        if self.fat_bits == 32 {
            self.set_entry_u16(path, 20, (cluster >> 16) as u16);
        }
    }
}

fn set_fat_entry(fat: &mut [u8], bits: u32, cluster: u32, value: u32) {
    match bits {
        12 => {
            let at = cluster as usize * 3 / 2;
            let mut raw = u16::from_le_bytes([fat[at], fat[at + 1]]);
            if cluster % 2 == 1 {
                raw = (raw & 0x000F) | ((value as u16 & 0xFFF) << 4);
            } else {
                raw = (raw & 0xF000) | (value as u16 & 0xFFF);
            }
            fat[at..at + 2].copy_from_slice(&raw.to_le_bytes());
        }
        16 => {
            let at = cluster as usize * 2;
            fat[at..at + 2].copy_from_slice(&(value as u16).to_le_bytes());
        }
        _ => {
            let at = cluster as usize * 4;
            fat[at..at + 4].copy_from_slice(&(value & 0x0FFF_FFFF).to_le_bytes());
        }
    }
}

/// The checksum of an 8.3 name that long-name slots carry.
pub fn short_checksum(short: &[u8]) -> u8 {
    short
        .iter()
        .take(11)
        .fold(0_u8, |sum, &byte| sum.rotate_right(1).wrapping_add(byte))
}

struct Layout {
    bits: u32,
    spc: usize,
    reserved: usize,
    fats: usize,
    root_entries: usize,
    total: usize,
    media: u8,
    bpb: bool,
}

fn layout(preset: Preset) -> Layout {
    let (bits, spc, reserved, root_entries, total, media, bpb) = match preset {
        Preset::Floppy1440 => (12, 1, 1, 224, 2880, 0xF0, true),
        Preset::Floppy720 => (12, 2, 1, 112, 1440, 0xF9, true),
        Preset::Dos1Floppy360 => (12, 2, 1, 112, 720, 0xFD, false),
        Preset::Fat16 => (16, 1, 1, 512, 8400, 0xF8, true),
        Preset::Fat32Small => (32, 1, 32, 0, 4096, 0xF8, true),
        Preset::Fat32 => (32, 1, 32, 0, 70_000, 0xF8, true),
    };
    Layout {
        bits,
        spc,
        reserved,
        fats: 2,
        root_entries,
        total,
        media,
        bpb,
    }
}

const SHORT_CHARS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789!#$%&'()-@^_`{}~";

fn plain_short(name: &str) -> Option<([u8; 11], u8)> {
    let (base, extension) = match name.rsplit_once('.') {
        Some((base, extension)) => (base, extension),
        None => (name, ""),
    };
    if base.is_empty() || base.len() > 8 || extension.len() > 3 {
        return None;
    }
    let mut flags = 0;
    for (part, flag) in [(base, 0x08), (extension, 0x10)] {
        if part.chars().any(|c| c.is_ascii_lowercase()) {
            if part.chars().any(|c| c.is_ascii_uppercase()) {
                return None;
            }
            flags |= flag;
        }
        if !part
            .to_ascii_uppercase()
            .chars()
            .all(|c| SHORT_CHARS.contains(c))
        {
            return None;
        }
    }
    let mut raw = [b' '; 11];
    raw[..base.len()].copy_from_slice(base.to_ascii_uppercase().as_bytes());
    raw[8..8 + extension.len()].copy_from_slice(extension.to_ascii_uppercase().as_bytes());
    Some((raw, flags))
}

fn alias(name: &str, number: usize) -> [u8; 11] {
    let (base, extension) = match name.rsplit_once('.') {
        Some((base, extension)) if !base.is_empty() => (base, extension),
        _ => (name, ""),
    };
    let clean = |text: &str| -> String {
        text.to_ascii_uppercase()
            .chars()
            .filter(|&c| SHORT_CHARS.contains(c))
            .collect()
    };
    let suffix = format!("~{number}");
    let mut base: String = clean(base).chars().take(8 - suffix.len()).collect();
    if base.is_empty() {
        base.push('X');
    }
    base.push_str(&suffix);
    let extension: String = clean(extension).chars().take(3).collect();
    let mut raw = [b' '; 11];
    raw[..base.len()].copy_from_slice(base.as_bytes());
    raw[8..8 + extension.len()].copy_from_slice(extension.as_bytes());
    raw
}

fn short_text(raw: &[u8; 11]) -> String {
    let base = String::from_utf8_lossy(&raw[..8]).trim_end().to_owned();
    let extension = String::from_utf8_lossy(&raw[8..]).trim_end().to_owned();
    if extension.is_empty() {
        base
    } else {
        format!("{base}.{extension}")
    }
}

/// Long-name slots for `name`, in the order they are written (last part first).
fn long_slots(name: &str, checksum: u8) -> Vec<[u8; 32]> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let count = units.len().div_ceil(13);
    let mut padded = units.clone();
    if padded.len() % 13 != 0 {
        padded.push(0);
    }
    padded.resize(count * 13, 0xFFFF);
    let offsets = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
    (1..=count)
        .rev()
        .map(|sequence| {
            let mut slot = [0_u8; 32];
            slot[0] = sequence as u8 | if sequence == count { 0x40 } else { 0 };
            slot[11] = 0x0F;
            slot[13] = checksum;
            for (index, at) in offsets.iter().enumerate() {
                let unit = padded[(sequence - 1) * 13 + index];
                slot[*at..*at + 2].copy_from_slice(&unit.to_le_bytes());
            }
            slot
        })
        .collect()
}

struct Child {
    name: String,
    path: String,
    short: [u8; 11],
    flags: u8,
    long: Vec<[u8; 32]>,
}

impl FatBuilder {
    pub fn new(preset: Preset) -> Self {
        Self {
            preset,
            label: None,
            nodes: BTreeMap::new(),
            fragmented: BTreeSet::new(),
        }
    }

    pub fn floppy() -> Self {
        Self::new(Preset::Floppy1440)
    }

    /// The volume label (boot sector and root folder), at most 11 characters.
    pub fn label(mut self, label: &str) -> Self {
        self.label = Some(label.to_owned());
        self
    }

    fn parents(&mut self, path: &str) {
        let mut at = 0;
        while let Some(slash) = path[at..].find('/') {
            let parent = &path[..at + slash];
            self.nodes.entry(parent.to_owned()).or_insert(Node {
                kind: Kind::Dir,
                attributes: ATTR_DIRECTORY,
                date: DEFAULT_DATE,
                time: DEFAULT_TIME,
            });
            at += slash + 1;
        }
    }

    pub fn file(mut self, path: &str, data: &[u8]) -> Self {
        self.parents(path);
        self.nodes.insert(
            path.to_owned(),
            Node {
                kind: Kind::File(data.to_vec()),
                attributes: ATTR_ARCHIVE,
                date: DEFAULT_DATE,
                time: DEFAULT_TIME,
            },
        );
        self
    }

    pub fn dir(mut self, path: &str) -> Self {
        self.parents(path);
        self.nodes.insert(
            path.to_owned(),
            Node {
                kind: Kind::Dir,
                attributes: ATTR_DIRECTORY,
                date: DEFAULT_DATE,
                time: DEFAULT_TIME,
            },
        );
        self
    }

    /// Replaces the attribute byte of `path` (the directory bit is kept).
    pub fn attributes(mut self, path: &str, attributes: u8) -> Self {
        let node = self.nodes.get_mut(path).expect("no such entry");
        let dir = node.attributes & ATTR_DIRECTORY;
        node.attributes = attributes | dir;
        self
    }

    pub fn time(mut self, path: &str, date: u16, time: u16) -> Self {
        let node = self.nodes.get_mut(path).expect("no such entry");
        node.date = date;
        node.time = time;
        self
    }

    /// Stores the clusters of `path` in reverse order, so that no two follow each
    /// other.
    pub fn fragmented(mut self, path: &str) -> Self {
        self.fragmented.insert(path.to_owned());
        self
    }

    fn children(&self, dir: &str) -> Vec<Child> {
        let mut numbers = 0;
        let mut children = Vec::new();
        for path in self.nodes.keys() {
            let (parent, name) = match path.rsplit_once('/') {
                Some((parent, name)) => (parent, name),
                None => ("", path.as_str()),
            };
            if parent != dir {
                continue;
            }
            let (short, flags, long) = match plain_short(name) {
                Some((short, flags)) => (short, flags, Vec::new()),
                None => {
                    numbers += 1;
                    let short = alias(name, numbers);
                    (short, 0, long_slots(name, short_checksum(&short)))
                }
            };
            children.push(Child {
                name: name.to_owned(),
                path: path.clone(),
                short,
                flags,
                long,
            });
        }
        children
    }

    pub fn build(&self) -> Built {
        let layout = layout(self.preset);
        let cluster_bytes = layout.spc * SECTOR;
        let root_sectors = (layout.root_entries * 32).div_ceil(SECTOR);
        let mut fat_sectors = 1;
        loop {
            let data = layout.total - layout.reserved - layout.fats * fat_sectors - root_sectors;
            let entries = data / layout.spc + 2;
            if entries * layout.bits as usize <= fat_sectors * SECTOR * 8 {
                break;
            }
            fat_sectors += 1;
        }
        let data_sector = layout.reserved + layout.fats * fat_sectors + root_sectors;
        let clusters = (layout.total - data_sector) / layout.spc;
        match layout.bits {
            12 => assert!(clusters < 4085),
            16 => assert!((4085..65525).contains(&clusters)),
            _ => {}
        }
        let mut bytes = vec![0_u8; layout.total * SECTOR];
        let fats: Vec<usize> = (0..layout.fats)
            .map(|index| (layout.reserved + index * fat_sectors) * SECTOR)
            .collect();
        let root_start = (layout.reserved + layout.fats * fat_sectors) * SECTOR;
        let data_start = data_sector * SECTOR;
        let mut built = Built {
            bytes: Vec::new(),
            fat_bits: layout.bits,
            fats: fats.clone(),
            fat_bytes: fat_sectors * SECTOR,
            root_start,
            data_start,
            cluster_bytes,
            entries: BTreeMap::new(),
            long_names: BTreeMap::new(),
            dirs: BTreeMap::new(),
            files: BTreeMap::new(),
            short_names: BTreeMap::new(),
        };

        // Allocate clusters: folders first (root first on FAT32), then files.
        let mut next = 2_u32;
        let mut chains: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        let allocate = |count: usize, next: &mut u32| -> Vec<u32> {
            let chain: Vec<u32> = (0..count as u32).map(|i| *next + i).collect();
            *next += count as u32;
            chain
        };
        let mut dirs: Vec<String> = vec![String::new()];
        dirs.extend(
            self.nodes
                .iter()
                .filter(|(_, node)| matches!(node.kind, Kind::Dir))
                .map(|(path, _)| path.clone()),
        );
        let mut children = BTreeMap::new();
        for dir in &dirs {
            let list = self.children(dir);
            let mut slots: usize = list.iter().map(|child| 1 + child.long.len()).sum();
            if dir.is_empty() {
                slots += usize::from(self.label.is_some());
                if layout.bits != 32 {
                    assert!(slots <= layout.root_entries, "root folder full");
                    built.dirs.insert(String::new(), 0);
                    children.insert(dir.clone(), list);
                    continue;
                }
            } else {
                slots += 2;
            }
            let count = (slots * 32).div_ceil(cluster_bytes).max(1);
            let chain = allocate(count, &mut next);
            built.dirs.insert(dir.clone(), chain[0]);
            chains.insert(dir.clone(), chain);
            children.insert(dir.clone(), list);
        }
        for (path, node) in &self.nodes {
            if let Kind::File(data) = &node.kind {
                if data.is_empty() {
                    continue;
                }
                let mut chain = allocate(data.len().div_ceil(cluster_bytes), &mut next);
                if self.fragmented.contains(path) {
                    chain.reverse();
                }
                built.files.insert(path.clone(), chain[0]);
                chains.insert(path.clone(), chain);
            }
        }
        assert!((next as usize) <= clusters + 2, "volume full");

        // Boot sector.
        if layout.bpb {
            let boot = &mut bytes[..SECTOR];
            boot[..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
            boot[3..11].copy_from_slice(b"LCMDTEST");
            boot[11..13].copy_from_slice(&(SECTOR as u16).to_le_bytes());
            boot[13] = layout.spc as u8;
            boot[14..16].copy_from_slice(&(layout.reserved as u16).to_le_bytes());
            boot[16] = layout.fats as u8;
            boot[17..19].copy_from_slice(&(layout.root_entries as u16).to_le_bytes());
            if layout.total < 65536 && layout.bits != 32 {
                boot[19..21].copy_from_slice(&(layout.total as u16).to_le_bytes());
            } else {
                boot[32..36].copy_from_slice(&(layout.total as u32).to_le_bytes());
            }
            boot[21] = layout.media;
            boot[24..26].copy_from_slice(&18_u16.to_le_bytes());
            boot[26..28].copy_from_slice(&2_u16.to_le_bytes());
            let mut label = [b' '; 11];
            match &self.label {
                Some(text) => label[..text.len()].copy_from_slice(text.as_bytes()),
                None => label.copy_from_slice(b"NO NAME    "),
            }
            let extended = if layout.bits == 32 {
                boot[36..40].copy_from_slice(&(fat_sectors as u32).to_le_bytes());
                boot[44..48].copy_from_slice(&built.dirs[""].to_le_bytes());
                boot[48..50].copy_from_slice(&1_u16.to_le_bytes());
                0x40
            } else {
                boot[22..24].copy_from_slice(&(fat_sectors as u16).to_le_bytes());
                0x24
            };
            boot[extended] = 0x80;
            boot[extended + 2] = 0x29;
            boot[extended + 3..extended + 7].copy_from_slice(&0x1234_5678_u32.to_le_bytes());
            boot[extended + 7..extended + 18].copy_from_slice(&label);
            let kind = match layout.bits {
                12 => b"FAT12   ",
                16 => b"FAT16   ",
                _ => b"FAT32   ",
            };
            boot[extended + 18..extended + 26].copy_from_slice(kind);
            boot[510..512].copy_from_slice(&[0x55, 0xAA]);
        }

        // FATs.
        let end = match layout.bits {
            12 => 0xFFF,
            16 => 0xFFFF,
            _ => 0x0FFF_FFFF,
        };
        for &start in &fats {
            let fat = &mut bytes[start..];
            let first = match layout.bits {
                12 => 0xF00 | u32::from(layout.media),
                16 => 0xFF00 | u32::from(layout.media),
                _ => 0x0FFF_FF00 | u32::from(layout.media),
            };
            set_fat_entry(fat, layout.bits, 0, first);
            set_fat_entry(fat, layout.bits, 1, end);
            for chain in chains.values() {
                for pair in chain.windows(2) {
                    set_fat_entry(fat, layout.bits, pair[0], pair[1]);
                }
                set_fat_entry(fat, layout.bits, *chain.last().unwrap(), end);
            }
        }

        // Folders.
        for dir in &dirs {
            let mut records: Vec<([u8; 32], Option<(String, bool)>)> = Vec::new();
            let entry = |short: &[u8; 11],
                         attributes: u8,
                         flags: u8,
                         node: Option<&Node>,
                         cluster: u32,
                         size: u32| {
                let mut record = [0_u8; 32];
                record[..11].copy_from_slice(short);
                record[11] = attributes;
                record[12] = flags;
                let (date, time) =
                    node.map_or((DEFAULT_DATE, DEFAULT_TIME), |node| (node.date, node.time));
                record[14..16].copy_from_slice(&time.to_le_bytes());
                record[16..18].copy_from_slice(&date.to_le_bytes());
                record[18..20].copy_from_slice(&date.to_le_bytes());
                record[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
                record[22..24].copy_from_slice(&time.to_le_bytes());
                record[24..26].copy_from_slice(&date.to_le_bytes());
                record[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
                record[28..32].copy_from_slice(&size.to_le_bytes());
                record
            };
            if dir.is_empty() {
                if let Some(label) = &self.label {
                    let mut raw = [b' '; 11];
                    raw[..label.len()].copy_from_slice(label.as_bytes());
                    records.push((entry(&raw, 0x08, 0, None, 0, 0), None));
                }
            } else {
                let own = built.dirs[dir];
                let parent = dir.rsplit_once('/').map_or("", |(parent, _)| parent);
                // `..` of a folder in the root holds 0, also on FAT32.
                let parent_cluster = if parent.is_empty() {
                    0
                } else {
                    built.dirs[parent]
                };
                records.push((entry(b".          ", ATTR_DIRECTORY, 0, None, own, 0), None));
                records.push((
                    entry(b"..         ", ATTR_DIRECTORY, 0, None, parent_cluster, 0),
                    None,
                ));
            }
            for child in &children[dir] {
                let node = &self.nodes[&child.path];
                for (index, slot) in child.long.iter().enumerate() {
                    records.push((*slot, (index == 0).then(|| (child.path.clone(), true))));
                }
                let (cluster, size) = match &node.kind {
                    Kind::Dir => (built.dirs[&child.path], 0),
                    Kind::File(data) => (
                        built.files.get(&child.path).copied().unwrap_or(0),
                        data.len() as u32,
                    ),
                };
                let cluster = if layout.bits == 32 {
                    cluster
                } else {
                    cluster & 0xFFFF
                };
                records.push((
                    entry(
                        &child.short,
                        node.attributes,
                        child.flags,
                        Some(node),
                        cluster,
                        size,
                    ),
                    Some((child.path.clone(), false)),
                ));
                built
                    .short_names
                    .insert(child.path.clone(), short_text(&child.short));
                let _ = &child.name;
            }
            // Where the records go: the fixed root, or the folder's chain.
            let places: Vec<usize> = if dir.is_empty() && layout.bits != 32 {
                (0..layout.root_entries)
                    .map(|i| root_start + i * 32)
                    .collect()
            } else {
                chains[dir]
                    .iter()
                    .flat_map(|&cluster| {
                        let start = data_start + (cluster as usize - 2) * cluster_bytes;
                        (0..cluster_bytes / 32).map(move |i| start + i * 32)
                    })
                    .collect()
            };
            for ((record, mark), at) in records.iter().zip(places) {
                bytes[at..at + 32].copy_from_slice(record);
                match mark {
                    Some((path, true)) => {
                        built.long_names.insert(path.clone(), at);
                    }
                    Some((path, false)) => {
                        built.entries.insert(path.clone(), at);
                    }
                    None => {}
                }
            }
        }

        // File data.
        for (path, node) in &self.nodes {
            if let Kind::File(data) = &node.kind {
                if let Some(chain) = chains.get(path) {
                    for (index, &cluster) in chain.iter().enumerate() {
                        let start = data_start + (cluster as usize - 2) * cluster_bytes;
                        let piece = &data
                            [index * cluster_bytes..data.len().min((index + 1) * cluster_bytes)];
                        bytes[start..start + piece.len()].copy_from_slice(piece);
                    }
                }
            }
        }
        if !layout.bpb {
            // DOS 1.x: no parameter block, only the media byte in the FAT.
            assert_eq!(bytes[512], layout.media);
        }
        built.bytes = bytes;
        built
    }
}
