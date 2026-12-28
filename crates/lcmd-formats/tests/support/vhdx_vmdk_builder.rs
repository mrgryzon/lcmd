//! Minimal VHDX and VMDK writers for tests, around a raw disk (e.g. from
//! `vdisk_builder.rs`): dynamic, fixed and differencing VHDX images, hosted sparse VMDK
//! extents (plain, zero grains, compressed with markers and a footer as
//! streamOptimized images have them), `ESXi` snapshot extents (vmfsSparse and
//! seSparse) and VMDK text descriptors. The writers
//! record where they put each structure, so tests can corrupt specific fields
//! (then fix checksums with [`fix_vhdx_checksum`]).
//!
//! Only std is used (compressed grains take a compressor from the caller): the
//! file is included by the core unit tests, the core integration tests and the
//! app's GUI tests.
#![allow(dead_code, clippy::all, clippy::pedantic)]

const MIB: usize = 1 << 20;
const SECTOR: usize = 512;

/// CRC-32C (Castagnoli), as VHDX uses it.
pub fn crc32c(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0x82F6_3B78 & mask);
        }
    }
    !crc
}

/// Rewrites the CRC-32C at bytes 4..8 of the `len` bytes at `at`.
pub fn fix_vhdx_checksum(bytes: &mut [u8], at: usize, len: usize) {
    bytes[at + 4..at + 8].fill(0);
    let crc = crc32c(&bytes[at..at + len]);
    bytes[at + 4..at + 8].copy_from_slice(&crc.to_le_bytes());
}

fn guid(text: &str) -> [u8; 16] {
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    let mut bytes = [0_u8; 16];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
    }
    bytes[0..4].reverse();
    bytes[4..6].reverse();
    bytes[6..8].reverse();
    bytes
}

pub const VHDX_BAT: &str = "2DC27766-F623-4200-9D64-115E9BFD4A08";
pub const VHDX_METADATA: &str = "8B7CA206-4790-4B9A-B8FE-575F050F886E";
pub const VHDX_FILE_PARAMETERS: &str = "CAA16737-FA36-4D43-B3B6-33F0AA44E76B";
pub const VHDX_DISK_SIZE: &str = "2FA54224-CD1B-4876-B211-5DBED83BF4B8";
pub const VHDX_LOGICAL_SECTOR: &str = "8141BF1D-A96F-4709-BA47-F233A8FAAB5F";

pub const HEADER_1: usize = 64 * 1024;
pub const HEADER_2: usize = 128 * 1024;
pub const HEADER_BYTES: usize = 4096;
pub const REGION_1: usize = 192 * 1024;
pub const REGION_2: usize = 256 * 1024;
pub const REGION_BYTES: usize = 64 * 1024;

/// How to write a VHDX image.
#[derive(Clone, Debug)]
pub struct VhdxOptions {
    /// The disk size (the length of the disk passed, when 0).
    pub size: u64,
    pub block: u32,
    /// Fixed: every block present.
    pub fixed: bool,
    pub has_parent: bool,
    /// A non-zero log GUID in both headers.
    pub dirty_log: bool,
    pub logical_sector: u32,
}

impl Default for VhdxOptions {
    fn default() -> Self {
        Self {
            size: 0,
            block: MIB as u32,
            fixed: false,
            has_parent: false,
            dirty_log: false,
            logical_sector: 512,
        }
    }
}

/// A written VHDX image and where its structures are.
#[derive(Clone, Debug)]
pub struct BuiltVhdx {
    pub bytes: Vec<u8>,
    /// The BAT region (entries of 8 bytes).
    pub bat: usize,
    /// The metadata region (table at its start, items 64 KiB in).
    pub metadata: usize,
    /// Where the file parameters item is (block size, then flags).
    pub file_parameters: usize,
    /// Where each payload block starts (0 when not present).
    pub blocks: Vec<usize>,
    /// The number of payload entries per sector bitmap entry.
    pub chunk_ratio: usize,
}

impl BuiltVhdx {
    /// Rewrites the checksums of both headers and region tables.
    pub fn fix_checksums(&mut self) {
        for at in [HEADER_1, HEADER_2] {
            fix_vhdx_checksum(&mut self.bytes, at, HEADER_BYTES);
        }
        for at in [REGION_1, REGION_2] {
            fix_vhdx_checksum(&mut self.bytes, at, REGION_BYTES);
        }
    }

    /// The offset of the BAT entry of payload block `block`.
    pub fn bat_entry(&self, block: usize) -> usize {
        self.bat + 8 * (block + block / self.chunk_ratio)
    }
}

/// A VHDX image of `disk` with blocks of `block` bytes (dynamic: blocks of
/// zeros are not present).
pub fn vhdx(disk: &[u8], block: u32, fixed: bool) -> BuiltVhdx {
    vhdx_with(
        disk,
        &VhdxOptions {
            block,
            fixed,
            ..VhdxOptions::default()
        },
    )
}

/// A VHDX image of `disk` written as `options` say.
pub fn vhdx_with(disk: &[u8], options: &VhdxOptions) -> BuiltVhdx {
    let size = if options.size == 0 {
        disk.len() as u64
    } else {
        options.size
    };
    let block = options.block as usize;
    let payload = (size as usize).div_ceil(block);
    let chunk_ratio = ((options.logical_sector as u64) << 23) as usize / block;
    let entries = if payload == 0 {
        0
    } else {
        payload + (payload - 1) / chunk_ratio
    };
    let bat_len = (entries * 8).div_ceil(MIB).max(1) * MIB;
    let bat = MIB;
    let metadata = bat + bat_len;
    let data = metadata + MIB;
    let mut bytes = vec![0_u8; data];
    bytes[..8].copy_from_slice(b"vhdxfile");
    for (at, sequence) in [(HEADER_1, 1_u64), (HEADER_2, 2)] {
        let header = &mut bytes[at..at + HEADER_BYTES];
        header[..4].copy_from_slice(b"head");
        header[8..16].copy_from_slice(&sequence.to_le_bytes());
        if options.dirty_log {
            header[48..64].copy_from_slice(&[7; 16]);
        }
        header[66..68].copy_from_slice(&1_u16.to_le_bytes());
        header[68..72].copy_from_slice(&(MIB as u32).to_le_bytes());
        header[72..80].copy_from_slice(&(MIB as u64).to_le_bytes());
    }
    for at in [REGION_1, REGION_2] {
        let table = &mut bytes[at..at + REGION_BYTES];
        table[..4].copy_from_slice(b"regi");
        table[8..12].copy_from_slice(&2_u32.to_le_bytes());
        for (index, (id, offset, len)) in [(VHDX_BAT, bat, bat_len), (VHDX_METADATA, metadata, MIB)]
            .into_iter()
            .enumerate()
        {
            let entry = &mut table[16 + index * 32..16 + (index + 1) * 32];
            entry[..16].copy_from_slice(&guid(id));
            entry[16..24].copy_from_slice(&(offset as u64).to_le_bytes());
            entry[24..28].copy_from_slice(&(len as u32).to_le_bytes());
            entry[28..32].copy_from_slice(&1_u32.to_le_bytes());
        }
    }
    // Metadata: table, then the items 64 KiB in.
    bytes[metadata..metadata + 8].copy_from_slice(b"metadata");
    bytes[metadata + 10..metadata + 12].copy_from_slice(&3_u16.to_le_bytes());
    let items = 64 * 1024;
    let file_parameters = metadata + items;
    for (index, (id, offset, len)) in [
        (VHDX_FILE_PARAMETERS, items, 8),
        (VHDX_DISK_SIZE, items + 8, 8),
        (VHDX_LOGICAL_SECTOR, items + 16, 4),
    ]
    .into_iter()
    .enumerate()
    {
        let entry = &mut bytes[metadata + 32 + index * 32..metadata + 32 + (index + 1) * 32];
        entry[..16].copy_from_slice(&guid(id));
        entry[16..20].copy_from_slice(&(offset as u32).to_le_bytes());
        entry[20..24].copy_from_slice(&(len as u32).to_le_bytes());
        entry[24..28].copy_from_slice(&4_u32.to_le_bytes());
    }
    bytes[file_parameters..file_parameters + 4].copy_from_slice(&options.block.to_le_bytes());
    let flags = u32::from(options.fixed) | (u32::from(options.has_parent) << 1);
    bytes[file_parameters + 4..file_parameters + 8].copy_from_slice(&flags.to_le_bytes());
    bytes[file_parameters + 8..file_parameters + 16].copy_from_slice(&size.to_le_bytes());
    bytes[file_parameters + 16..file_parameters + 20]
        .copy_from_slice(&options.logical_sector.to_le_bytes());
    let mut built = BuiltVhdx {
        bytes,
        bat,
        metadata,
        file_parameters,
        blocks: Vec::new(),
        chunk_ratio,
    };
    for index in 0..payload {
        let start = (index * block).min(disk.len());
        let end = ((index + 1) * block).min(disk.len());
        let data = &disk[start..end];
        let entry_at = built.bat_entry(index);
        if !options.fixed && data.iter().all(|byte| *byte == 0) {
            built.blocks.push(0);
            continue;
        }
        let at = built.bytes.len();
        built.bytes.extend_from_slice(data);
        built.bytes.resize(at + block, 0);
        built.blocks.push(at);
        let entry = ((at / MIB) as u64) << 20 | 6;
        built.bytes[entry_at..entry_at + 8].copy_from_slice(&entry.to_le_bytes());
    }
    built.fix_checksums();
    built
}

// Differencing VHDX images ([MS-VHDX] sections 2.5 and 2.6.2.6): no tool in
// the dev container writes them (qemu-img cannot), so tests build them here
// from the specification.

pub const VHDX_PARENT_LOCATOR: &str = "A8D35F2D-B30B-454D-ABF7-D3D84834AB0C";
/// The VHDX parent locator type.
pub const VHDX_LOCATOR_TYPE: &str = "B04AEFB7-D19E-4A81-B789-25B8E9445913";

/// The `DataWriteGuid` of the current header (the higher sequence number)
/// of the VHDX image `bytes`.
pub fn vhdx_data_write_guid(bytes: &[u8]) -> [u8; 16] {
    let sequence = |at: usize| u64::from_le_bytes(bytes[at + 8..at + 16].try_into().unwrap());
    let at = if sequence(HEADER_2) >= sequence(HEADER_1) {
        HEADER_2
    } else {
        HEADER_1
    };
    bytes[at + 32..at + 48].try_into().unwrap()
}

/// Sets the `DataWriteGuid` `guid` in both headers of the VHDX image
/// `bytes` (checksums fixed).
pub fn set_vhdx_data_write_guid(bytes: &mut [u8], guid: [u8; 16]) {
    for at in [HEADER_1, HEADER_2] {
        bytes[at + 32..at + 48].copy_from_slice(&guid);
        fix_vhdx_checksum(bytes, at, HEADER_BYTES);
    }
}

/// The GUID `guid` (on-disk form) as a parent locator writes it:
/// lowercase, in braces.
pub fn vhdx_guid_text(guid: &[u8; 16]) -> String {
    let mut bytes = *guid;
    bytes[0..4].reverse();
    bytes[4..6].reverse();
    bytes[6..8].reverse();
    let hex: Vec<String> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{{{}-{}-{}-{}-{}}}",
        hex[0..4].concat(),
        hex[4..6].concat(),
        hex[6..8].concat(),
        hex[8..10].concat(),
        hex[10..16].concat()
    )
}

/// What a differencing VHDX says about its parent: the parent locator.
#[derive(Clone, Debug)]
pub struct VhdxParent {
    /// The locator type (a GUID as text).
    pub locator_type: String,
    /// Key-value entries, as written (UTF-16LE).
    pub entries: Vec<(String, String)>,
}

impl VhdxParent {
    /// The parent `parent` (a VHDX image) named `name`: `parent_linkage` its
    /// `DataWriteGuid`, `relative_path` `.\name`.
    pub fn of(parent: &[u8], name: &str) -> Self {
        Self {
            locator_type: VHDX_LOCATOR_TYPE.to_owned(),
            entries: vec![
                (
                    "parent_linkage".to_owned(),
                    vhdx_guid_text(&vhdx_data_write_guid(parent)),
                ),
                ("relative_path".to_owned(), format!(".\\{name}")),
            ],
        }
    }

    /// The parent locator item.
    pub fn item(&self) -> Vec<u8> {
        let utf16 =
            |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let mut item = vec![0_u8; 20 + 12 * self.entries.len()];
        item[..16].copy_from_slice(&guid(&self.locator_type));
        item[18..20].copy_from_slice(&(self.entries.len() as u16).to_le_bytes());
        for (index, (key, value)) in self.entries.iter().enumerate() {
            let (key, value) = (utf16(key), utf16(value));
            let key_at = item.len();
            item.extend_from_slice(&key);
            let value_at = item.len();
            item.extend_from_slice(&value);
            let entry = &mut item[20 + 12 * index..32 + 12 * index];
            entry[0..4].copy_from_slice(&(key_at as u32).to_le_bytes());
            entry[4..8].copy_from_slice(&(value_at as u32).to_le_bytes());
            entry[8..10].copy_from_slice(&(key.len() as u16).to_le_bytes());
            entry[10..12].copy_from_slice(&(value.len() as u16).to_le_bytes());
        }
        item
    }
}

/// A built differencing VHDX and where its structures are.
#[derive(Clone, Debug)]
pub struct BuiltVhdxChild {
    /// The image; `built.blocks` holds where each payload block starts (0:
    /// not present).
    pub built: BuiltVhdx,
    /// Where the parent locator item is, and its length.
    pub locator: usize,
    pub locator_len: usize,
    /// Where each chunk's sector bitmap block is (0: not present).
    pub bitmaps: Vec<usize>,
}

impl BuiltVhdxChild {
    pub fn bytes(&self) -> &[u8] {
        &self.built.bytes
    }

    /// The offset of the BAT entry of the sector bitmap block of chunk
    /// `chunk`.
    pub fn bitmap_entry(&self, chunk: usize) -> usize {
        let ratio = self.built.chunk_ratio;
        self.built.bat + 8 * (chunk * (ratio + 1) + ratio)
    }
}

/// A differencing VHDX of a disk of `size` bytes with blocks of `block`
/// bytes (512-byte sectors) whose own `DataWriteGuid` is `data_write_guid`,
/// over `parent`, holding the sectors `writes` (byte offset and data, whole
/// sectors): blocks without them are `NOT_PRESENT`, blocks with them
/// `PARTIALLY_PRESENT` with their bits set in the chunk's sector bitmap
/// block, or `FULLY_PRESENT` when every sector of theirs is written.
/// `states` sets other states (`ZERO` 2, `UNDEFINED` 1, `UNMAPPED` 3) of
/// blocks without writes.
pub fn vhdx_differencing(
    size: u64,
    block: u32,
    data_write_guid: [u8; 16],
    parent: &VhdxParent,
    writes: &[(usize, Vec<u8>)],
    states: &[(usize, u64)],
) -> BuiltVhdxChild {
    let mut built = vhdx_with(
        &[],
        &VhdxOptions {
            size,
            block,
            has_parent: true,
            ..VhdxOptions::default()
        },
    );
    let block = block as usize;
    let ratio = built.chunk_ratio;
    let payload = (size as usize).div_ceil(block);
    let chunks = payload.div_ceil(ratio);
    assert!(
        chunks * (ratio + 1) * 8 <= built.metadata - built.bat,
        "BAT too small"
    );
    set_vhdx_data_write_guid(&mut built.bytes, data_write_guid);
    // The parent locator: the fourth metadata item, after the others.
    let item = parent.item();
    let items = 64 * 1024;
    let metadata = built.metadata;
    let locator = metadata + items + 64;
    built.bytes[locator..locator + item.len()].copy_from_slice(&item);
    built.bytes[metadata + 10..metadata + 12].copy_from_slice(&4_u16.to_le_bytes());
    let entry = &mut built.bytes[metadata + 32 + 3 * 32..metadata + 32 + 4 * 32];
    entry[..16].copy_from_slice(&guid(VHDX_PARENT_LOCATOR));
    entry[16..20].copy_from_slice(&((items + 64) as u32).to_le_bytes());
    entry[20..24].copy_from_slice(&(item.len() as u32).to_le_bytes());
    entry[24..28].copy_from_slice(&4_u32.to_le_bytes());
    let mut child = BuiltVhdxChild {
        built,
        locator,
        locator_len: item.len(),
        bitmaps: vec![0; chunks],
    };
    let set_entry = |bytes: &mut Vec<u8>, at: usize, offset: usize, state: u64| {
        let value = ((offset / MIB) as u64) << 20 | state;
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    };
    for (offset, data) in writes {
        assert!(
            offset % SECTOR == 0 && data.len() % SECTOR == 0,
            "whole sectors"
        );
        for (n, sector) in data.chunks(SECTOR).enumerate() {
            let at = offset + n * SECTOR;
            let index = at / block;
            if child.built.blocks[index] == 0 {
                let start = child.built.bytes.len();
                child.built.bytes.resize(start + block, 0);
                child.built.blocks[index] = start;
                let entry = child.built.bat_entry(index);
                set_entry(&mut child.built.bytes, entry, start, 7);
            }
            let chunk = index / ratio;
            if child.bitmaps[chunk] == 0 {
                let start = child.built.bytes.len();
                child.built.bytes.resize(start + MIB, 0);
                child.bitmaps[chunk] = start;
                let entry = child.bitmap_entry(chunk);
                set_entry(&mut child.built.bytes, entry, start, 6);
            }
            let data_at = child.built.blocks[index] + at % block;
            child.built.bytes[data_at..data_at + SECTOR].copy_from_slice(sector);
            let bit = (at / SECTOR) % (1 << 23);
            child.built.bytes[child.bitmaps[chunk] + bit / 8] |= 1 << (bit % 8);
        }
    }
    // Blocks whose every sector (on the disk) is written are fully present.
    for index in 0..payload {
        let start = child.built.blocks[index];
        if start == 0 {
            continue;
        }
        let sectors = (size as usize - index * block).min(block) / SECTOR;
        let first = (index * block / SECTOR) % (1 << 23);
        let bitmap = child.bitmaps[index / ratio];
        let all = (first..first + sectors)
            .all(|bit| child.built.bytes[bitmap + bit / 8] & (1 << (bit % 8)) != 0);
        if all {
            let entry = child.built.bat_entry(index);
            set_entry(&mut child.built.bytes, entry, start, 6);
        }
    }
    for &(index, state) in states {
        assert_eq!(child.built.blocks[index], 0, "block {index} has writes");
        let entry = child.built.bat_entry(index);
        child.built.bytes[entry..entry + 8].copy_from_slice(&state.to_le_bytes());
    }
    child.built.fix_checksums();
    child
}

/// How to write a sparse VMDK extent.
#[derive(Clone, Copy)]
pub struct VmdkOptions<'a> {
    /// Grain size in sectors.
    pub grain: u64,
    pub gt_entries: u32,
    /// The disk size in sectors (the disk passed, rounded up, when 0).
    pub capacity: u64,
    pub version: u32,
    /// Grains of zeros are written as zero grain entries (version 2 and up).
    pub zero_grains: bool,
    /// streamOptimized: compressed grains with markers, tables and the footer at
    /// the end (`gdOffset` is GD_AT_END in the header).
    pub compress: Option<&'a dyn Fn(&[u8]) -> Vec<u8>>,
    /// The embedded descriptor.
    pub descriptor: Option<&'a str>,
}

impl Default for VmdkOptions<'_> {
    fn default() -> Self {
        Self {
            grain: 8,
            gt_entries: 512,
            capacity: 0,
            version: 1,
            zero_grains: false,
            compress: None,
            descriptor: None,
        }
    }
}

/// A written sparse VMDK extent and where its structures are.
#[derive(Clone, Debug)]
pub struct BuiltVmdk {
    pub bytes: Vec<u8>,
    /// The grain directory (in the footer's copy for streamOptimized images).
    pub gd: usize,
    /// The grain tables.
    pub gts: Vec<usize>,
    /// Where each allocated grain (or its marker) is, by grain number.
    pub grains: Vec<(usize, usize)>,
    /// The footer header (streamOptimized), else 0.
    pub footer: usize,
}

fn vmdk_header(
    options: &VmdkOptions<'_>,
    capacity: u64,
    gd: u64,
    descriptor: u64,
    overhead: u64,
) -> [u8; 512] {
    let mut header = [0_u8; 512];
    header[..4].copy_from_slice(b"KDMV");
    header[4..8].copy_from_slice(&options.version.to_le_bytes());
    let mut flags = 1_u32 | 2;
    if options.zero_grains {
        flags |= 4;
    }
    if options.compress.is_some() {
        flags |= (1 << 16) | (1 << 17);
    }
    header[8..12].copy_from_slice(&flags.to_le_bytes());
    header[12..20].copy_from_slice(&capacity.to_le_bytes());
    header[20..28].copy_from_slice(&options.grain.to_le_bytes());
    let descriptor_at: u64 = if descriptor > 0 { 1 } else { 0 };
    header[28..36].copy_from_slice(&descriptor_at.to_le_bytes());
    header[36..44].copy_from_slice(&descriptor.to_le_bytes());
    header[44..48].copy_from_slice(&options.gt_entries.to_le_bytes());
    header[56..64].copy_from_slice(&gd.to_le_bytes());
    header[64..72].copy_from_slice(&overhead.to_le_bytes());
    header[73..77].copy_from_slice(b"\n \r\n");
    if options.compress.is_some() {
        header[77..79].copy_from_slice(&1_u16.to_le_bytes());
    }
    header
}

fn pad(bytes: &mut Vec<u8>) {
    bytes.resize(bytes.len().div_ceil(SECTOR) * SECTOR, 0);
}

/// A marker sector: `value`, size 0, `kind`.
fn marker(value: u64, kind: u32) -> [u8; 512] {
    let mut sector = [0_u8; 512];
    sector[..8].copy_from_slice(&value.to_le_bytes());
    sector[12..16].copy_from_slice(&kind.to_le_bytes());
    sector
}

/// A hosted sparse VMDK extent of `disk`.
pub fn vmdk_sparse(disk: &[u8], options: &VmdkOptions<'_>) -> BuiltVmdk {
    let grain_bytes = options.grain as usize * SECTOR;
    let capacity = if options.capacity == 0 {
        disk.len().div_ceil(SECTOR) as u64
    } else {
        options.capacity
    };
    let grains = (capacity as usize).div_ceil(options.grain as usize);
    let gt_entries = options.gt_entries as usize;
    let tables = grains.div_ceil(gt_entries);
    let descriptor_sectors = options
        .descriptor
        .map_or(0, |text| text.len().div_ceil(SECTOR).max(1) as u64);
    let stream = options.compress.is_some();
    let mut bytes = vec![0_u8; SECTOR];
    if let Some(text) = options.descriptor {
        bytes.extend_from_slice(text.as_bytes());
        pad(&mut bytes);
    }
    let mut gd_entries = vec![0_u32; tables];
    let mut gt_data = vec![0_u32; tables * gt_entries];
    let mut built = BuiltVmdk {
        bytes: Vec::new(),
        gd: 0,
        gts: Vec::new(),
        grains: Vec::new(),
        footer: 0,
    };
    // Grain tables past the data of `disk` are left out (their grains read as
    // zeros), so huge sparse disks stay small.
    let used = disk
        .len()
        .div_ceil(grain_bytes)
        .div_ceil(gt_entries)
        .min(tables);
    let (gd_at, gt_at) = if stream {
        (0, 0)
    } else {
        // The grain directory, then the tables, then the grains.
        let gd_at = bytes.len();
        bytes.resize(gd_at + (tables * 4).div_ceil(SECTOR) * SECTOR, 0);
        let gt_at = bytes.len();
        bytes.resize(gt_at + used * (gt_entries * 4).div_ceil(SECTOR) * SECTOR, 0);
        bytes.resize(bytes.len().div_ceil(grain_bytes) * grain_bytes, 0);
        (gd_at, gt_at)
    };
    let overhead = (bytes.len() / SECTOR) as u64;
    // Grains past the data of `disk` read as zeros: not written.
    for grain in 0..grains.min(disk.len().div_ceil(grain_bytes)) {
        let start = (grain * grain_bytes).min(disk.len());
        let end = ((grain + 1) * grain_bytes).min(disk.len());
        let mut data = disk[start..end].to_vec();
        data.resize(grain_bytes, 0);
        if data.iter().all(|byte| *byte == 0) {
            if options.zero_grains {
                gt_data[grain] = 1;
            }
            continue;
        }
        let at = bytes.len();
        match options.compress {
            Some(compress) => {
                let packed = compress(&data);
                bytes.extend_from_slice(&((grain as u64) * options.grain).to_le_bytes());
                bytes.extend_from_slice(&(packed.len() as u32).to_le_bytes());
                bytes.extend_from_slice(&packed);
                pad(&mut bytes);
            }
            None => bytes.extend_from_slice(&data),
        }
        gt_data[grain] = (at / SECTOR) as u32;
        built.grains.push((grain, at));
    }
    let gt_sectors = (gt_entries * 4).div_ceil(SECTOR);
    let write_table = |bytes: &mut Vec<u8>, at: usize, table: usize| {
        for (index, entry) in gt_data[table * gt_entries..(table + 1) * gt_entries]
            .iter()
            .enumerate()
        {
            bytes[at + index * 4..at + index * 4 + 4].copy_from_slice(&entry.to_le_bytes());
        }
    };
    if stream {
        for table in 0..used {
            bytes.extend_from_slice(&marker(gt_sectors as u64, 1));
            let at = bytes.len();
            bytes.resize(at + gt_sectors * SECTOR, 0);
            write_table(&mut bytes, at, table);
            gd_entries[table] = (at / SECTOR) as u32;
            built.gts.push(at);
        }
        bytes.extend_from_slice(&marker((tables * 4).div_ceil(SECTOR) as u64, 2));
        let gd = bytes.len();
        bytes.resize(gd + (tables * 4).div_ceil(SECTOR).max(1) * SECTOR, 0);
        for (index, entry) in gd_entries.iter().enumerate() {
            bytes[gd + index * 4..gd + index * 4 + 4].copy_from_slice(&entry.to_le_bytes());
        }
        built.gd = gd;
        bytes.extend_from_slice(&marker(1, 3));
        built.footer = bytes.len();
        bytes.extend_from_slice(&vmdk_header(
            options,
            capacity,
            (gd / SECTOR) as u64,
            descriptor_sectors,
            overhead,
        ));
        bytes.extend_from_slice(&[0; SECTOR]);
        let header = vmdk_header(options, capacity, u64::MAX, descriptor_sectors, overhead);
        bytes[..SECTOR].copy_from_slice(&header);
    } else {
        for table in 0..used {
            let at = gt_at + table * gt_sectors * SECTOR;
            write_table(&mut bytes, at, table);
            gd_entries[table] = (at / SECTOR) as u32;
            built.gts.push(at);
        }
        for (index, entry) in gd_entries.iter().enumerate() {
            bytes[gd_at + index * 4..gd_at + index * 4 + 4].copy_from_slice(&entry.to_le_bytes());
        }
        built.gd = gd_at;
        let header = vmdk_header(
            options,
            capacity,
            (gd_at / SECTOR) as u64,
            descriptor_sectors,
            overhead,
        );
        bytes[..SECTOR].copy_from_slice(&header);
    }
    built.bytes = bytes;
    built
}

/// A VMDK text descriptor with `extents` lines (`RW 8192 FLAT "x.vmdk" 0`).
pub fn vmdk_descriptor(create_type: &str, parent_cid: &str, extents: &[&str]) -> String {
    let mut text = String::from("# Disk DescriptorFile\nversion=1\nCID=12345678\n");
    text.push_str(&format!(
        "parentCID={parent_cid}\ncreateType=\"{create_type}\"\n\n"
    ));
    text.push_str("# Extent description\n");
    for extent in extents {
        text.push_str(extent);
        text.push('\n');
    }
    text.push_str("\n# The Disk Data Base\n#DDB\n\nddb.adapterType = \"ide\"\n");
    text
}

// ESXi snapshot extents: no tool in the dev container writes them. Laid out
// as qemu's block/vmdk.c reads them, like the fixture generator
// `fixtures/vdisk/vmdk_esx_make.py` (whose output generate.sh checks with
// qemu-img), but with a compact seSparse layout.

/// A grain of an ESXi snapshot extent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EsxGrain {
    /// Stored data (one grain: 512 bytes in vmfsSparse, 4 KiB in seSparse).
    Data(Vec<u8>),
    /// A zero grain (seSparse).
    Zero,
    /// An unmapped grain (seSparse): reads as zeros.
    Unmapped,
}

/// A written ESXi snapshot extent and where its structures are.
#[derive(Clone, Debug)]
pub struct BuiltEsx {
    pub bytes: Vec<u8>,
    /// The grain directory.
    pub gd: usize,
    /// The grain tables: (table number, offset), in the order allocated.
    pub gts: Vec<(usize, usize)>,
    /// Where each data grain is: (grain number, offset).
    pub grains: Vec<(u64, usize)>,
}

impl BuiltEsx {
    /// The offset of the grain table entry of grain `grain` (its table must
    /// exist).
    pub fn entry(&self, grain: u64, entry_bytes: usize) -> usize {
        let table = grain as usize / 4096;
        let (_, at) = self
            .gts
            .iter()
            .find(|(number, _)| *number == table)
            .unwrap();
        at + grain as usize % 4096 * entry_bytes
    }
}

/// The grain tables in use by `grains`, in order of first use.
fn esx_tables(grains: &[(u64, EsxGrain)]) -> Vec<usize> {
    let mut tables = Vec::new();
    for (grain, _) in grains {
        let table = *grain as usize / 4096;
        if !tables.contains(&table) {
            tables.push(table);
        }
    }
    tables
}

/// A vmfsSparse (`COWD`) extent of `capacity` sectors with 512-byte grains:
/// `grains` (grain number, data) stored in the order given. The header is
/// 2048 bytes, the grain directory at sector 4, then the tables used, then
/// the grains.
pub fn vmdk_cowd(capacity: u64, grains: &[(u64, EsxGrain)]) -> BuiltEsx {
    let tables = (capacity as usize).div_ceil(4096);
    let gd = 4 * SECTOR;
    let mut bytes = vec![0_u8; gd + (tables * 4).div_ceil(SECTOR) * SECTOR];
    let mut built = BuiltEsx {
        bytes: Vec::new(),
        gd,
        gts: Vec::new(),
        grains: Vec::new(),
    };
    for table in esx_tables(grains) {
        let at = bytes.len();
        bytes.resize(at + 4096 * 4, 0);
        bytes[gd + table * 4..gd + table * 4 + 4]
            .copy_from_slice(&((at / SECTOR) as u32).to_le_bytes());
        built.gts.push((table, at));
    }
    for (grain, data) in grains {
        let EsxGrain::Data(data) = data else {
            panic!("vmfsSparse has no zero grains");
        };
        let at = bytes.len();
        let mut data = data.clone();
        data.resize(SECTOR, 0);
        bytes.extend_from_slice(&data);
        let entry = built.entry(*grain, 4);
        bytes[entry..entry + 4].copy_from_slice(&((at / SECTOR) as u32).to_le_bytes());
        built.grains.push((*grain, at));
    }
    let free = (bytes.len() / SECTOR) as u32;
    let fields = [1_u32, 3, capacity as u32, 1, 4, tables as u32, free];
    bytes[..4].copy_from_slice(b"COWD");
    for (index, value) in fields.iter().enumerate() {
        bytes[4 + index * 4..8 + index * 4].copy_from_slice(&value.to_le_bytes());
    }
    built.bytes = bytes;
    built
}

/// The byte offsets of seSparse constant header fields.
pub mod sesparse_field {
    pub const VERSION: usize = 8;
    pub const CAPACITY: usize = 16;
    pub const GRAIN: usize = 24;
    pub const GT_SIZE: usize = 32;
    pub const FLAGS: usize = 40;
    pub const VOLATILE_AT: usize = 80;
    pub const GD_AT: usize = 128;
    pub const GD_SIZE: usize = 136;
    pub const GT_AT: usize = 144;
    pub const GT_SIZE_SECTORS: usize = 152;
    pub const GRAINS_AT: usize = 192;
}

/// A seSparse extent of `capacity` sectors (4 KiB grains): `grains` (grain
/// number, state) with data grains stored in the order given. Compact
/// layout: the constant header, the volatile header in sector 1, the journal
/// header in sectors 2 and 3, the grain directory at sector 4, the grain
/// table area (a table for every 16 MiB of the disk; only the tables used
/// are in the file), the grain area after it.
pub fn vmdk_sesparse(capacity: u64, grains: &[(u64, EsxGrain)]) -> BuiltEsx {
    let tables = (capacity as usize).div_ceil(8).div_ceil(4096);
    let gd_sectors = (tables * 8).div_ceil(SECTOR);
    let gd = 4 * SECTOR;
    let gt_area = gd + gd_sectors * SECTOR;
    let used = esx_tables(grains);
    let grains_at = gt_area + tables * 32768;
    let mut bytes = vec![0_u8; gt_area + used.len() * 32768];
    let mut built = BuiltEsx {
        bytes: Vec::new(),
        gd,
        gts: Vec::new(),
        grains: Vec::new(),
    };
    for (slot, table) in used.iter().enumerate() {
        let entry = 0x1000_0000_0000_0000_u64 | slot as u64;
        bytes[gd + table * 8..gd + table * 8 + 8].copy_from_slice(&entry.to_le_bytes());
        built.gts.push((*table, gt_area + slot * 32768));
    }
    let mut data_grains = 0_u64;
    let mut area = Vec::new();
    for (grain, state) in grains {
        let entry = match state {
            EsxGrain::Data(data) => {
                let mut data = data.clone();
                data.resize(4096, 0);
                built.grains.push((*grain, grains_at + area.len()));
                area.extend_from_slice(&data);
                let index = data_grains;
                data_grains += 1;
                0x3000_0000_0000_0000 | ((index & 0xFFF) << 48) | (index >> 12)
            }
            EsxGrain::Zero => 0x2000_0000_0000_0000,
            EsxGrain::Unmapped => 0x1000_0000_0000_0000,
        };
        let at = built.entry(*grain, 8);
        bytes[at..at + 8].copy_from_slice(&entry.to_le_bytes());
    }
    if !area.is_empty() {
        bytes.resize(grains_at, 0);
        bytes.extend_from_slice(&area);
    }
    let fields: [u64; 26] = [
        0xCAFE_BABE,
        0x0000_0002_0000_0001,
        capacity,
        8,
        64,
        0,
        0,
        0,
        0,
        0,
        1,
        1,
        2,
        2,
        4,
        0,
        4,
        gd_sectors as u64,
        (gt_area / SECTOR) as u64,
        (tables * 64) as u64,
        0,
        0,
        0,
        0,
        (grains_at / SECTOR) as u64,
        capacity,
    ];
    for (index, value) in fields.iter().enumerate() {
        bytes[index * 8..index * 8 + 8].copy_from_slice(&value.to_le_bytes());
    }
    let volatile = [0xCAFE_CAFE_u64, used.len() as u64, 1, 0];
    for (index, value) in volatile.iter().enumerate() {
        bytes[SECTOR + index * 8..SECTOR + index * 8 + 8].copy_from_slice(&value.to_le_bytes());
    }
    built.bytes = bytes;
    built
}

// VHDX logs ([MS-VHDX] section 2.3): no tool in the dev container writes
// them, so tests build them here from the specification.

const LOG_SECTOR: usize = 4096;

/// A write in a VHDX log entry.
#[derive(Clone, Debug)]
pub enum LogWrite {
    /// One 4 KiB sector at a file offset (a multiple of 4 KiB).
    Data { offset: u64, sector: Vec<u8> },
    /// Zeros over a range (offset and length multiples of 4 KiB).
    Zero { offset: u64, len: u64 },
}

/// A VHDX log entry to write.
#[derive(Clone, Debug, Default)]
pub struct LogEntry {
    pub writes: Vec<LogWrite>,
    /// `FlushedFileOffset` and `LastFileOffset` (multiples of 1 MiB).
    pub flushed: u64,
    pub last: u64,
    /// Torn: its last sector never reached the log (the bytes there stay).
    pub torn: bool,
}

/// Where [`vhdx_log`] put the entries: (file offset of each sector) per entry.
#[derive(Clone, Debug)]
pub struct BuiltLog {
    pub guid: [u8; 16],
    pub entries: Vec<Vec<usize>>,
}

impl BuiltLog {
    /// Rewrites the CRC-32C of every entry (after edits to them).
    pub fn fix_checksums(&self, bytes: &mut [u8]) {
        for sectors in &self.entries {
            let first = sectors[0];
            bytes[first + 4..first + 8].fill(0);
            let mut all = Vec::with_capacity(sectors.len() * LOG_SECTOR);
            for &at in sectors {
                all.extend_from_slice(&bytes[at..at + LOG_SECTOR]);
            }
            let crc = crc32c(&all);
            bytes[first + 4..first + 8].copy_from_slice(&crc.to_le_bytes());
        }
    }
}

/// The log region of the VHDX image `bytes` (its first header): offset and
/// length.
pub fn vhdx_log_region(bytes: &[u8]) -> (usize, usize) {
    let header = &bytes[HEADER_1..HEADER_1 + HEADER_BYTES];
    let len = u32::from_le_bytes(header[68..72].try_into().unwrap()) as usize;
    let offset = u64::from_le_bytes(header[72..80].try_into().unwrap()) as usize;
    (offset, len)
}

/// Gives the VHDX image `bytes` a log region of `len` bytes (a multiple of
/// 1 MiB) appended at its end (the images of [`vhdx_with`] point their log
/// at their BAT).
pub fn vhdx_append_log_region(bytes: &mut Vec<u8>, len: usize) {
    let offset = bytes.len().next_multiple_of(MIB);
    bytes.resize(offset + len, 0);
    for at in [HEADER_1, HEADER_2] {
        bytes[at + 68..at + 72].copy_from_slice(&(len as u32).to_le_bytes());
        bytes[at + 72..at + 80].copy_from_slice(&(offset as u64).to_le_bytes());
        fix_vhdx_checksum(bytes, at, HEADER_BYTES);
    }
}

/// Writes `entries` into the log of the VHDX image `bytes` from log offset
/// `start` on (a multiple of 4 KiB; the log is a ring, entries wrap), with
/// sequence numbers from `first_sequence`; every entry names the first as
/// its tail. Both headers get the log GUID `guid` (checksums fixed).
pub fn vhdx_log(
    bytes: &mut [u8],
    guid: [u8; 16],
    start: usize,
    first_sequence: u64,
    entries: &[LogEntry],
) -> BuiltLog {
    let (log_offset, log_len) = vhdx_log_region(bytes);
    for at in [HEADER_1, HEADER_2] {
        bytes[at + 48..at + 64].copy_from_slice(&guid);
        fix_vhdx_checksum(bytes, at, HEADER_BYTES);
    }
    let mut built = BuiltLog {
        guid,
        entries: Vec::new(),
    };
    let mut position = start;
    for (number, entry) in entries.iter().enumerate() {
        let sequence = first_sequence + number as u64;
        let count = entry.writes.len();
        let descriptor_sectors = (64 + 32 * count).div_ceil(LOG_SECTOR);
        let data: Vec<&Vec<u8>> = entry
            .writes
            .iter()
            .filter_map(|write| match write {
                LogWrite::Data { sector, .. } => Some(sector),
                LogWrite::Zero { .. } => None,
            })
            .collect();
        let sectors = descriptor_sectors + data.len();
        let mut raw = vec![0_u8; sectors * LOG_SECTOR];
        raw[..4].copy_from_slice(b"loge");
        raw[8..12].copy_from_slice(&((sectors * LOG_SECTOR) as u32).to_le_bytes());
        raw[12..16].copy_from_slice(&(start as u32).to_le_bytes());
        raw[16..24].copy_from_slice(&sequence.to_le_bytes());
        raw[24..28].copy_from_slice(&(count as u32).to_le_bytes());
        raw[32..48].copy_from_slice(&guid);
        raw[48..56].copy_from_slice(&entry.flushed.to_le_bytes());
        raw[56..64].copy_from_slice(&entry.last.to_le_bytes());
        for (index, write) in entry.writes.iter().enumerate() {
            let at = 64 + index * 32;
            let descriptor = &mut raw[at..at + 32];
            match write {
                LogWrite::Data { offset, sector } => {
                    descriptor[..4].copy_from_slice(b"desc");
                    descriptor[4..8].copy_from_slice(&sector[LOG_SECTOR - 4..]);
                    descriptor[8..16].copy_from_slice(&sector[..8]);
                    descriptor[16..24].copy_from_slice(&offset.to_le_bytes());
                }
                LogWrite::Zero { offset, len } => {
                    descriptor[..4].copy_from_slice(b"zero");
                    descriptor[8..16].copy_from_slice(&len.to_le_bytes());
                    descriptor[16..24].copy_from_slice(&offset.to_le_bytes());
                }
            }
            descriptor[24..32].copy_from_slice(&sequence.to_le_bytes());
        }
        for (index, sector) in data.iter().enumerate() {
            let at = (descriptor_sectors + index) * LOG_SECTOR;
            let out = &mut raw[at..at + LOG_SECTOR];
            out[..4].copy_from_slice(b"data");
            out[4..8].copy_from_slice(&((sequence >> 32) as u32).to_le_bytes());
            out[8..LOG_SECTOR - 4].copy_from_slice(&sector[8..LOG_SECTOR - 4]);
            out[LOG_SECTOR - 4..].copy_from_slice(&(sequence as u32).to_le_bytes());
        }
        let crc = crc32c(&raw);
        raw[4..8].copy_from_slice(&crc.to_le_bytes());
        let mut places = Vec::new();
        for index in 0..sectors {
            let at = log_offset + (position + index * LOG_SECTOR) % log_len;
            places.push(at);
            if entry.torn && index + 1 == sectors {
                continue;
            }
            bytes[at..at + LOG_SECTOR]
                .copy_from_slice(&raw[index * LOG_SECTOR..(index + 1) * LOG_SECTOR]);
        }
        built.entries.push(places);
        position = (position + sectors * LOG_SECTOR) % log_len;
    }
    built
}

/// The file `bytes` with the writes of `entries` applied in order (the state
/// a VHDX log replay leaves), extended to the last entry's `LastFileOffset`.
pub fn apply_log(bytes: &[u8], entries: &[LogEntry]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    for entry in entries {
        for write in &entry.writes {
            let (offset, len) = match write {
                LogWrite::Data { offset, .. } => (*offset as usize, LOG_SECTOR),
                LogWrite::Zero { offset, len } => (*offset as usize, *len as usize),
            };
            if out.len() < offset + len {
                out.resize(offset + len, 0);
            }
            match write {
                LogWrite::Data { sector, .. } => out[offset..offset + len].copy_from_slice(sector),
                LogWrite::Zero { .. } => out[offset..offset + len].fill(0),
            }
        }
    }
    if let Some(last) = entries.last() {
        if out.len() < last.last as usize {
            out.resize(last.last as usize, 0);
        }
    }
    out
}
