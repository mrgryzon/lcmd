//! A minimal exFAT image writer for tests: a volume with a boot region and its
//! backup, one FAT and allocation bitmap (or two of each with TexFAT), the
//! standard up-case table (as Windows and mkfs.exfat write it), a volume
//! label, folders and files with long Unicode names, attributes, times with 10 ms increments and UTC offsets, FAT-chained,
//! contiguous (`NoFatChain`) and fragmented data, and files whose valid data
//! length is below their size. It records where it put every entry set and
//! cluster, so tests can corrupt specific fields.
//!
//! Only std is used: the file is included by the core unit tests, the core
//! integration tests and the app's GUI tests.
#![allow(dead_code, clippy::all, clippy::pedantic)]

use std::collections::BTreeMap;

pub const ATTR_READ_ONLY: u16 = 0x01;
pub const ATTR_HIDDEN: u16 = 0x02;
pub const ATTR_SYSTEM: u16 = 0x04;
pub const ATTR_DIRECTORY: u16 = 0x10;
pub const ATTR_ARCHIVE: u16 = 0x20;

/// 2024-01-02 03:04:06 UTC, the default modification time.
pub const DEFAULT_MTIME: i64 = 1_704_164_646;
/// Its exFAT timestamp (DOS date in the high half, DOS time in the low half).
pub const DEFAULT_TIMESTAMP: u32 =
    ((((2024 - 1980) << 9) | (1 << 5) | 2) << 16) | ((3 << 11) | (4 << 5) | 3);
/// A valid UTC offset of zero.
pub const UTC: u8 = 0x80;

/// A UTC offset byte for `minutes` east of UTC (a multiple of 15).
pub fn utc_offset(minutes: i32) -> u8 {
    0x80 | ((minutes / 15) as i8 as u8 & 0x7F)
}

/// An exFAT timestamp of a wall clock date and time.
pub fn timestamp(year: u32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> u32 {
    let date = ((year - 1980) << 9) | (month << 5) | day;
    let time = (hour << 11) | (minute << 5) | (second / 2);
    (date << 16) | time
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Time {
    pub timestamp: u32,
    pub ten_ms: u8,
    pub utc_offset: u8,
}

impl Default for Time {
    fn default() -> Self {
        Self {
            timestamp: DEFAULT_TIMESTAMP,
            ten_ms: 0,
            utc_offset: UTC,
        }
    }
}

#[derive(Clone, Debug)]
enum Kind {
    Dir,
    File(Vec<u8>),
}

#[derive(Clone, Debug)]
struct Node {
    kind: Kind,
    attributes: u16,
    modified: Time,
    no_fat_chain: bool,
    fragmented: bool,
    /// Valid data length (`None`: the size). Bytes past it are filled with
    /// 0xEE in the image.
    valid: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct ExFatBuilder {
    sector_shift: u8,
    cluster_shift: u8,
    volume_sectors: u64,
    label: Option<String>,
    texfat: bool,
    /// With TexFAT: the active FAT and bitmap (0 or 1).
    active_fat: usize,
    /// With TexFAT: garbage in the inactive FAT, zeros in the inactive bitmap.
    stale_inactive: bool,
    dirty: bool,
    nodes: BTreeMap<String, Node>,
}

#[derive(Clone, Debug)]
pub struct Built {
    pub bytes: Vec<u8>,
    pub sector_bytes: usize,
    pub cluster_bytes: usize,
    /// Byte offsets of the FATs.
    pub fats: Vec<usize>,
    /// The active FAT and allocation bitmap (an index of `fats`, `bitmaps`).
    pub active: usize,
    /// The first cluster of each allocation bitmap (by `BitmapIdentifier`).
    pub bitmaps: Vec<u32>,
    /// Bytes of an allocation bitmap.
    pub bitmap_bytes: usize,
    pub fat_bytes: usize,
    pub heap_start: usize,
    pub clusters: u32,
    pub root_cluster: u32,
    /// Byte offset of the File entry of each entry set, by path.
    pub entries: BTreeMap<String, usize>,
    /// The clusters of each file and folder, in order, by path ("" is the root).
    pub chains: BTreeMap<String, Vec<u32>>,
}

/// The exFAT boot region checksum.
pub fn boot_checksum(region: &[u8]) -> u32 {
    let mut checksum = 0_u32;
    for (index, byte) in region.iter().enumerate() {
        if matches!(index, 106 | 107 | 112) {
            continue;
        }
        checksum = checksum.rotate_right(1).wrapping_add(u32::from(*byte));
    }
    checksum
}

/// The exFAT entry set checksum.
pub fn set_checksum(entries: &[u8]) -> u16 {
    let mut checksum = 0_u16;
    for (index, byte) in entries.iter().enumerate() {
        if index == 2 || index == 3 {
            continue;
        }
        checksum = checksum.rotate_right(1).wrapping_add(u16::from(*byte));
    }
    checksum
}

/// The up-case table Windows and `mkfs.exfat` write (compressed), shared with
/// lcmd's exFAT code, and its checksum.
pub const UPCASE_TABLE: &[u8] = include_bytes!("../../src/archive/exfat/upcase.bin");
pub const UPCASE_CHECKSUM: u32 = 0xE619_D30D;

/// The upper-case unit of `unit` in [`UPCASE_TABLE`].
fn upcase(unit: u16) -> u16 {
    static TABLE: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table: Vec<u16> = (0..=u16::MAX).collect();
        let (mut index, mut skip) = (0_usize, false);
        for raw in UPCASE_TABLE.chunks_exact(2) {
            let unit = u16::from_le_bytes([raw[0], raw[1]]);
            if skip {
                index += usize::from(unit);
                skip = false;
            } else if usize::from(unit) == index {
                index += 1;
            } else if unit == 0xFFFF {
                skip = true;
            } else {
                table[index] = unit;
                index += 1;
            }
        }
        assert_eq!(index, 0x10000, "the up-case table maps every unit");
        table
    });
    table[usize::from(unit)]
}

fn name_hash(units: &[u16]) -> u16 {
    let mut hash = 0_u16;
    for unit in units {
        for byte in upcase(*unit).to_le_bytes() {
            hash = hash.rotate_right(1).wrapping_add(u16::from(byte));
        }
    }
    hash
}

impl Built {
    pub fn cluster_offset(&self, cluster: u32) -> usize {
        self.heap_start + (cluster as usize - 2) * self.cluster_bytes
    }

    /// Sets the FAT entry of `cluster` in every FAT.
    pub fn set_fat(&mut self, cluster: u32, value: u32) {
        for fat in self.fats.clone() {
            let at = fat + cluster as usize * 4;
            self.bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
    }

    /// The FAT entry of `cluster` in the active FAT.
    pub fn fat(&self, cluster: u32) -> u32 {
        let at = self.fats[self.active] + cluster as usize * 4;
        u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap())
    }

    /// The entry set of `path`: its byte offset and its length in bytes.
    pub fn set_range(&self, path: &str) -> (usize, usize) {
        let at = self.entries[path];
        let count = self.bytes[at + 1] as usize + 1;
        (at, count * 32)
    }

    /// Rewrites the checksum of the entry set of `path` (after a test changed it).
    pub fn fix_set_checksum(&mut self, path: &str) {
        let (at, len) = self.set_range(path);
        let checksum = set_checksum(&self.bytes[at..at + len]);
        self.bytes[at + 2..at + 4].copy_from_slice(&checksum.to_le_bytes());
    }

    /// Byte offset of the Stream Extension entry of `path`.
    pub fn stream(&self, path: &str) -> usize {
        self.entries[path] + 32
    }

    /// Rewrites the checksum of the boot region `index` (0 main, 1 backup).
    pub fn fix_boot_checksum(&mut self, index: usize) {
        let sector = self.sector_bytes;
        let start = index * 12 * sector;
        let checksum = boot_checksum(&self.bytes[start..start + 11 * sector]);
        for at in (start + 11 * sector..start + 12 * sector).step_by(4) {
            self.bytes[at..at + 4].copy_from_slice(&checksum.to_le_bytes());
        }
    }
}

impl Default for ExFatBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ExFatBuilder {
    /// A 1 MiB volume of 512-byte sectors and 4 KiB clusters.
    pub fn new() -> Self {
        Self {
            sector_shift: 9,
            cluster_shift: 3,
            volume_sectors: 2048,
            label: None,
            texfat: false,
            active_fat: 1,
            stale_inactive: false,
            dirty: false,
            nodes: BTreeMap::new(),
        }
    }

    pub fn sector_shift(mut self, shift: u8) -> Self {
        self.sector_shift = shift;
        self
    }

    /// Sectors per cluster, as a shift.
    pub fn cluster_shift(mut self, shift: u8) -> Self {
        self.cluster_shift = shift;
        self
    }

    /// The volume size in bytes (a multiple of the sector size).
    pub fn size(mut self, bytes: u64) -> Self {
        self.volume_sectors = bytes >> self.sector_shift;
        self
    }

    pub fn label(mut self, label: &str) -> Self {
        self.label = Some(label.to_owned());
        self
    }

    /// Two FATs and two allocation bitmaps (TexFAT), equal, the second ones
    /// active.
    pub fn texfat(mut self) -> Self {
        self.texfat = true;
        self
    }

    /// With TexFAT: makes the FAT and bitmap `index` (0 or 1) the active ones.
    pub fn active_fat(mut self, index: usize) -> Self {
        self.active_fat = index;
        self
    }

    /// With TexFAT: garbage in the inactive FAT and zeros in the inactive
    /// bitmap (as an implementation leaves them that keeps only the active
    /// copy; the specification calls the inactive copy stale).
    pub fn stale_inactive(mut self) -> Self {
        self.stale_inactive = true;
        self
    }

    /// Sets the `VolumeDirty` flag.
    pub fn dirty(mut self) -> Self {
        self.dirty = true;
        self
    }

    fn add_parents(&mut self, path: &str) {
        let mut prefix = String::new();
        let parts: Vec<&str> = path.split('/').collect();
        for part in &parts[..parts.len() - 1] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            self.nodes.entry(prefix.clone()).or_insert(Node {
                kind: Kind::Dir,
                attributes: ATTR_DIRECTORY,
                modified: Time::default(),
                no_fat_chain: false,
                fragmented: false,
                valid: None,
            });
        }
    }

    pub fn file(mut self, path: &str, data: &[u8]) -> Self {
        self.add_parents(path);
        self.nodes.insert(
            path.to_owned(),
            Node {
                kind: Kind::File(data.to_vec()),
                attributes: ATTR_ARCHIVE,
                modified: Time::default(),
                no_fat_chain: false,
                fragmented: false,
                valid: None,
            },
        );
        self
    }

    pub fn dir(mut self, path: &str) -> Self {
        self.add_parents(path);
        self.nodes.entry(path.to_owned()).or_insert(Node {
            kind: Kind::Dir,
            attributes: ATTR_DIRECTORY,
            modified: Time::default(),
            no_fat_chain: false,
            fragmented: false,
            valid: None,
        });
        self
    }

    fn node(&mut self, path: &str) -> &mut Node {
        self.nodes.get_mut(path).expect("no such entry")
    }

    /// Adds attribute bits (the directory bit stays as it is).
    pub fn attributes(mut self, path: &str, attributes: u16) -> Self {
        self.node(path).attributes |= attributes;
        self
    }

    pub fn modified(mut self, path: &str, time: Time) -> Self {
        self.node(path).modified = time;
        self
    }

    /// Stores the data in consecutive clusters with the `NoFatChain` flag (the
    /// FAT entries stay free).
    pub fn no_fat_chain(mut self, path: &str) -> Self {
        self.node(path).no_fat_chain = true;
        self
    }

    /// Stores the data in clusters with a free cluster between each.
    pub fn fragmented(mut self, path: &str) -> Self {
        self.node(path).fragmented = true;
        self
    }

    /// Declares only `valid` bytes as valid data.
    pub fn valid_length(mut self, path: &str, valid: u64) -> Self {
        self.node(path).valid = Some(valid);
        self
    }

    fn children(&self, dir: &str) -> Vec<String> {
        self.nodes
            .keys()
            .filter(|path| match path.rsplit_once('/') {
                Some((parent, _)) => parent == dir,
                None => dir.is_empty(),
            })
            .cloned()
            .collect()
    }

    fn name_units(path: &str) -> Vec<u16> {
        path.rsplit('/').next().unwrap().encode_utf16().collect()
    }

    fn set_entries(path: &str) -> usize {
        2 + Self::name_units(path).len().div_ceil(15)
    }

    pub fn build(&self) -> Built {
        let sector = 1_usize << self.sector_shift;
        let cluster_bytes = sector << self.cluster_shift;
        let volume_bytes = (self.volume_sectors as usize) << self.sector_shift;
        let fat_count = if self.texfat { 2 } else { 1 };
        let fat_offset_sectors = 24_usize;
        // Clusters, roughly; the FAT is sized for the most there can be.
        let max_clusters = volume_bytes / cluster_bytes;
        let fat_sectors = ((max_clusters + 2) * 4).div_ceil(sector);
        let fats_end = (fat_offset_sectors + fat_sectors * fat_count) * sector;
        let heap_start = fats_end.div_ceil(cluster_bytes) * cluster_bytes;
        let clusters = ((volume_bytes - heap_start) / cluster_bytes) as u32;
        let mut bytes = vec![0_u8; volume_bytes];
        let fat_starts: Vec<usize> = (0..fat_count)
            .map(|index| (fat_offset_sectors + index * fat_sectors) * sector)
            .collect();
        let active_index = if self.texfat { self.active_fat } else { 0 };
        let active = fat_starts[active_index];
        let mut fat = vec![0_u32; clusters as usize + 2];
        fat[0] = 0xFFFF_FFF8;
        fat[1] = 0xFFFF_FFFF;
        let mut used = vec![false; clusters as usize + 2];
        let mut next_free = 2_u32;
        let mut take = |count: usize, gaps: bool, used: &mut Vec<bool>| -> Vec<u32> {
            let mut out = Vec::new();
            while out.len() < count {
                assert!(
                    (next_free as usize) < used.len(),
                    "the test exFAT volume is full"
                );
                if !used[next_free as usize] {
                    used[next_free as usize] = true;
                    out.push(next_free);
                    if gaps {
                        next_free += 1;
                    }
                }
                next_free += 1;
            }
            out
        };
        // Bitmap, up-case table.
        let bitmap_len = (clusters as usize).div_ceil(8);
        let bitmap_chains: Vec<Vec<u32>> = (0..fat_count)
            .map(|_| take(bitmap_len.div_ceil(cluster_bytes), false, &mut used))
            .collect();
        // The standard table, as on volumes made by Windows or mkfs.exfat
        // (the Linux driver refuses a table that does not map every unit).
        let upcase_table: Vec<u8> = UPCASE_TABLE.to_vec();
        let upcase_chain = take(upcase_table.len().div_ceil(cluster_bytes), false, &mut used);
        // Directory sizes, then clusters for everything.
        let dir_size = |builder: &Self, path: &str| -> usize {
            let mut entries: usize = builder
                .children(path)
                .iter()
                .map(|child| Self::set_entries(child))
                .sum();
            if path.is_empty() {
                entries += 2 + fat_count;
            }
            (entries * 32 + 1).div_ceil(cluster_bytes).max(1) * cluster_bytes
        };
        let mut chains: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        let mut sizes: BTreeMap<String, usize> = BTreeMap::new();
        let root_size = dir_size(self, "");
        chains.insert(
            String::new(),
            take(root_size / cluster_bytes, false, &mut used),
        );
        sizes.insert(String::new(), root_size);
        for (path, node) in &self.nodes {
            let size = match &node.kind {
                Kind::Dir => dir_size(self, path),
                Kind::File(data) => data.len(),
            };
            sizes.insert(path.clone(), size);
            let count = size.div_ceil(cluster_bytes);
            chains.insert(path.clone(), take(count, node.fragmented, &mut used));
        }
        let chained = |path: &str| -> bool { path.is_empty() || !self.nodes[path].no_fat_chain };
        let link = |fat: &mut Vec<u32>, chain: &[u32]| {
            for pair in chain.windows(2) {
                fat[pair[0] as usize] = pair[1];
            }
            if let Some(last) = chain.last() {
                fat[*last as usize] = 0xFFFF_FFFF;
            }
        };
        for chain in &bitmap_chains {
            link(&mut fat, chain);
        }
        link(&mut fat, &upcase_chain);
        for (path, chain) in &chains {
            if chained(path) {
                link(&mut fat, chain);
            }
        }
        let offset = |cluster: u32| heap_start + (cluster as usize - 2) * cluster_bytes;
        // Writes `data` along `chain`.
        let write_chain = |bytes: &mut Vec<u8>, chain: &[u32], data: &[u8]| {
            for (index, piece) in data.chunks(cluster_bytes).enumerate() {
                let at = offset(chain[index]);
                bytes[at..at + piece.len()].copy_from_slice(piece);
            }
        };
        // Bitmap.
        let mut bitmap = vec![0_u8; bitmap_len];
        for cluster in 2..used.len() {
            if used[cluster] {
                bitmap[(cluster - 2) / 8] |= 1 << ((cluster - 2) % 8);
            }
        }
        for (index, chain) in bitmap_chains.iter().enumerate() {
            if index == active_index || !self.stale_inactive {
                write_chain(&mut bytes, chain, &bitmap);
            }
        }
        write_chain(&mut bytes, &upcase_chain, &upcase_table);
        // Files.
        for (path, node) in &self.nodes {
            if let Kind::File(data) = &node.kind {
                let mut data = data.clone();
                if let Some(valid) = node.valid {
                    for byte in &mut data[valid as usize..] {
                        *byte = 0xEE;
                    }
                }
                write_chain(&mut bytes, &chains[path], &data);
            }
        }
        // Directories.
        let mut entries_at = BTreeMap::new();
        let mut dirs: Vec<String> = vec![String::new()];
        dirs.extend(
            self.nodes
                .iter()
                .filter(|(_, node)| matches!(node.kind, Kind::Dir))
                .map(|(path, _)| path.clone()),
        );
        for dir in &dirs {
            let mut stream = Vec::new();
            if dir.is_empty() {
                let mut label = [0_u8; 32];
                label[0] = 0x83;
                if let Some(text) = &self.label {
                    let units: Vec<u16> = text.encode_utf16().collect();
                    label[1] = units.len() as u8;
                    for (index, unit) in units.iter().enumerate() {
                        label[2 + index * 2..4 + index * 2].copy_from_slice(&unit.to_le_bytes());
                    }
                } else {
                    label[0] = 0x03;
                }
                stream.extend_from_slice(&label);
                for (index, chain) in bitmap_chains.iter().enumerate() {
                    let mut entry = [0_u8; 32];
                    entry[0] = 0x81;
                    // BitmapFlags: the BitmapIdentifier.
                    entry[1] = index as u8;
                    entry[20..24].copy_from_slice(&chain[0].to_le_bytes());
                    entry[24..32].copy_from_slice(&(bitmap_len as u64).to_le_bytes());
                    stream.extend_from_slice(&entry);
                }
                let mut entry = [0_u8; 32];
                entry[0] = 0x82;
                let mut table_checksum = 0_u32;
                for byte in &upcase_table {
                    table_checksum = table_checksum
                        .rotate_right(1)
                        .wrapping_add(u32::from(*byte));
                }
                entry[4..8].copy_from_slice(&table_checksum.to_le_bytes());
                entry[20..24].copy_from_slice(&upcase_chain[0].to_le_bytes());
                entry[24..32].copy_from_slice(&(upcase_table.len() as u64).to_le_bytes());
                stream.extend_from_slice(&entry);
            }
            for child in self.children(dir) {
                let node = &self.nodes[&child];
                let units = Self::name_units(&child);
                let names = units.len().div_ceil(15);
                let mut set = vec![0_u8; (2 + names) * 32];
                set[0] = 0x85;
                set[1] = (1 + names) as u8;
                set[4..6].copy_from_slice(&node.attributes.to_le_bytes());
                let time = node.modified;
                for at in [8, 12, 16] {
                    set[at..at + 4].copy_from_slice(&time.timestamp.to_le_bytes());
                }
                set[20] = time.ten_ms;
                set[21] = time.ten_ms;
                set[22] = time.utc_offset;
                set[23] = time.utc_offset;
                set[24] = time.utc_offset;
                let size = sizes[&child] as u64;
                let chain = &chains[&child];
                let stream_entry = &mut set[32..64];
                stream_entry[0] = 0xC0;
                let mut flags = 0;
                if size > 0 {
                    flags |= 1;
                }
                if node.no_fat_chain {
                    flags |= 2;
                }
                stream_entry[1] = flags;
                stream_entry[3] = units.len() as u8;
                stream_entry[4..6].copy_from_slice(&name_hash(&units).to_le_bytes());
                let valid = node.valid.unwrap_or(size);
                stream_entry[8..16].copy_from_slice(&valid.to_le_bytes());
                let first = chain.first().copied().unwrap_or(0);
                stream_entry[20..24].copy_from_slice(&first.to_le_bytes());
                stream_entry[24..32].copy_from_slice(&size.to_le_bytes());
                for index in 0..names {
                    let entry = &mut set[(2 + index) * 32..(3 + index) * 32];
                    entry[0] = 0xC1;
                    for (slot, unit) in units[index * 15..units.len().min(index * 15 + 15)]
                        .iter()
                        .enumerate()
                    {
                        entry[2 + slot * 2..4 + slot * 2].copy_from_slice(&unit.to_le_bytes());
                    }
                }
                let checksum = set_checksum(&set);
                set[2..4].copy_from_slice(&checksum.to_le_bytes());
                // Remember where the set starts in the folder stream.
                entries_at.insert(child.clone(), stream.len());
                stream.extend_from_slice(&set);
            }
            let chain = &chains[dir];
            // Positions of the sets in the image.
            for child in self.children(dir) {
                let at = entries_at[&child];
                entries_at.insert(
                    child.clone(),
                    offset(chain[at / cluster_bytes]) + at % cluster_bytes,
                );
            }
            stream.resize(sizes[dir], 0);
            write_chain(&mut bytes, chain, &stream);
        }
        for start in &fat_starts {
            let table: &[u32] = if *start == active || !self.stale_inactive {
                &fat
            } else {
                &[0xFFFF_FFF7; 64]
            };
            for (index, value) in table.iter().enumerate() {
                let at = start + index * 4;
                bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        // Boot regions.
        let mut boot = vec![0_u8; 12 * sector];
        boot[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
        boot[3..11].copy_from_slice(b"EXFAT   ");
        boot[72..80].copy_from_slice(&self.volume_sectors.to_le_bytes());
        boot[80..84].copy_from_slice(&(fat_offset_sectors as u32).to_le_bytes());
        boot[84..88].copy_from_slice(&(fat_sectors as u32).to_le_bytes());
        boot[88..92].copy_from_slice(&((heap_start / sector) as u32).to_le_bytes());
        boot[92..96].copy_from_slice(&clusters.to_le_bytes());
        boot[96..100].copy_from_slice(&chains[""][0].to_le_bytes());
        boot[100..104].copy_from_slice(&0x1234_ABCD_u32.to_le_bytes());
        boot[104..106].copy_from_slice(&0x0100_u16.to_le_bytes());
        let mut flags = 0_u16;
        if self.texfat && self.active_fat == 1 {
            flags |= 1;
        }
        if self.dirty {
            flags |= 2;
        }
        boot[106..108].copy_from_slice(&flags.to_le_bytes());
        boot[108] = self.sector_shift;
        boot[109] = self.cluster_shift;
        boot[110] = fat_count as u8;
        boot[111] = 0x80;
        boot[510] = 0x55;
        boot[511] = 0xAA;
        for index in 1..9 {
            boot[index * sector + sector - 2] = 0x55;
            boot[index * sector + sector - 1] = 0xAA;
        }
        let checksum = boot_checksum(&boot[..11 * sector]);
        for at in (11 * sector..12 * sector).step_by(4) {
            boot[at..at + 4].copy_from_slice(&checksum.to_le_bytes());
        }
        bytes[..12 * sector].copy_from_slice(&boot);
        bytes[12 * sector..24 * sector].copy_from_slice(&boot);
        Built {
            bytes,
            sector_bytes: sector,
            cluster_bytes,
            fats: fat_starts,
            active: active_index,
            bitmaps: bitmap_chains.iter().map(|chain| chain[0]).collect(),
            bitmap_bytes: bitmap_len,
            fat_bytes: fat_sectors * sector,
            heap_start,
            clusters,
            root_cluster: chains[""][0],
            entries: entries_at,
            chains,
        }
    }
}
