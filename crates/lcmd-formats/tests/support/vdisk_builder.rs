//! Minimal disk image writers for tests: raw disks with an MBR (primary and
//! logical partitions) or a GPT, VHD (fixed, dynamic) and VDI (normal,
//! fixed) containers around a raw disk, differencing VHDs over a parent
//! VHD and differencing and undo VDIs over a parent VDI, with the machine
//! file (`.vbox`) that registers them (no tool in the dev container writes
//! them). Volumes are byte vectors, e.g. FAT
//! images from `fat_builder.rs`. The writers record where they put each
//! structure, so tests can corrupt specific fields.
//!
//! Only std is used: the file is included by the core unit tests, the core
//! integration tests and the app's GUI tests.
#![allow(dead_code, clippy::all, clippy::pedantic)]

pub const SECTOR: usize = 512;

/// CRC-32 (IEEE), as GPT uses it.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// A GUID from its text form, stored mixed-endian as GPT does.
pub fn guid(text: &str) -> [u8; 16] {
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

pub const EFI_SYSTEM: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";
pub const BASIC_DATA: &str = "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7";
pub const LINUX_FS: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";

/// One MBR partition entry.
#[derive(Clone, Copy, Debug)]
pub struct MbrEntry {
    pub status: u8,
    pub kind: u8,
    pub start: u32,
    pub count: u32,
}

/// Writes `entries` (up to four) into a sector with the boot signature.
pub fn mbr_sector(entries: &[MbrEntry]) -> [u8; SECTOR] {
    let mut sector = [0_u8; SECTOR];
    for (slot, entry) in entries.iter().enumerate() {
        let at = 446 + slot * 16;
        sector[at] = entry.status;
        sector[at + 4] = entry.kind;
        sector[at + 8..at + 12].copy_from_slice(&entry.start.to_le_bytes());
        sector[at + 12..at + 16].copy_from_slice(&entry.count.to_le_bytes());
    }
    sector[510] = 0x55;
    sector[511] = 0xAA;
    sector
}

fn sectors(bytes: usize) -> u32 {
    bytes.div_ceil(SECTOR) as u32
}

/// A raw disk with an MBR: primary partitions (type, start sector, volume) and
/// logical partitions in one extended partition after them.
#[derive(Clone, Debug, Default)]
pub struct MbrDisk {
    primary: Vec<(u8, u32, Vec<u8>)>,
    logical: Vec<(u8, Vec<u8>)>,
    /// Sectors after the last partition.
    pub trailing: u32,
}

/// A built disk and where its structures are.
#[derive(Clone, Debug)]
pub struct BuiltDisk {
    pub bytes: Vec<u8>,
    /// Byte offset of each partition's volume, in table order.
    pub partitions: Vec<usize>,
    /// Byte offsets of the extended boot records (MBR disks).
    pub ebrs: Vec<usize>,
    /// Byte offsets of the primary and backup GPT headers and entry arrays.
    pub gpt_primary: usize,
    pub gpt_backup: usize,
    pub gpt_entries: usize,
    pub gpt_backup_entries: usize,
}

impl MbrDisk {
    pub fn new() -> Self {
        Self::default()
    }

    /// A primary partition of type `kind` holding `volume`, at sector `start`.
    pub fn primary(mut self, kind: u8, start: u32, volume: &[u8]) -> Self {
        self.primary.push((kind, start, volume.to_vec()));
        self
    }

    /// A logical partition in the extended partition after the primary ones.
    pub fn logical(mut self, kind: u8, volume: &[u8]) -> Self {
        self.logical.push((kind, volume.to_vec()));
        self
    }

    pub fn build(&self) -> BuiltDisk {
        let mut entries = Vec::new();
        let mut end = 1_u32;
        for (kind, start, volume) in &self.primary {
            entries.push(MbrEntry {
                status: 0,
                kind: *kind,
                start: *start,
                count: sectors(volume.len()),
            });
            end = end.max(start + sectors(volume.len()));
        }
        // Logical partitions: an EBR, a gap of one sector, the volume.
        let extended_start = end.next_multiple_of(64);
        let mut layout = Vec::new();
        let mut at = extended_start;
        for (kind, volume) in &self.logical {
            layout.push((at, *kind, volume));
            at += 2 + sectors(volume.len());
        }
        if !self.logical.is_empty() {
            entries.push(MbrEntry {
                status: 0,
                kind: 0x0F,
                start: extended_start,
                count: at - extended_start,
            });
            end = at;
        }
        let total = (end + self.trailing) as usize * SECTOR;
        let mut bytes = vec![0_u8; total];
        bytes[..SECTOR].copy_from_slice(&mbr_sector(&entries));
        let mut partitions = Vec::new();
        for (_, start, volume) in &self.primary {
            let offset = *start as usize * SECTOR;
            bytes[offset..offset + volume.len()].copy_from_slice(volume);
            partitions.push(offset);
        }
        let mut ebrs = Vec::new();
        for (index, (record, kind, volume)) in layout.iter().enumerate() {
            let mut ebr = vec![MbrEntry {
                status: 0,
                kind: *kind,
                start: 2,
                count: sectors(volume.len()),
            }];
            if let Some((next, _, _)) = layout.get(index + 1) {
                ebr.push(MbrEntry {
                    status: 0,
                    kind: 0x05,
                    start: next - extended_start,
                    count: 2 + sectors(layout[index + 1].2.len()),
                });
            }
            let offset = *record as usize * SECTOR;
            bytes[offset..offset + SECTOR].copy_from_slice(&mbr_sector(&ebr));
            ebrs.push(offset);
            let data = offset + 2 * SECTOR;
            bytes[data..data + volume.len()].copy_from_slice(volume);
            partitions.push(data);
        }
        BuiltDisk {
            bytes,
            partitions,
            ebrs,
            gpt_primary: 0,
            gpt_backup: 0,
            gpt_entries: 0,
            gpt_backup_entries: 0,
        }
    }
}

/// A raw disk with a GPT (512-byte sectors, 128 entries of 128 bytes) and a
/// protective MBR.
#[derive(Clone, Debug, Default)]
pub struct GptDisk {
    partitions: Vec<(String, String, Vec<u8>)>,
}

const GPT_ENTRIES: usize = 128;
const GPT_ENTRY: usize = 128;
const GPT_TABLE_SECTORS: usize = GPT_ENTRIES * GPT_ENTRY / SECTOR;

impl GptDisk {
    pub fn new() -> Self {
        Self::default()
    }

    /// A partition of type `type_guid` named `name` holding `volume`.
    pub fn partition(mut self, type_guid: &str, name: &str, volume: &[u8]) -> Self {
        self.partitions
            .push((type_guid.to_owned(), name.to_owned(), volume.to_vec()));
        self
    }

    pub fn build(&self) -> BuiltDisk {
        let first_usable = 2 + GPT_TABLE_SECTORS;
        let mut layout = Vec::new();
        let mut at = 64_usize.max(first_usable);
        for (_, _, volume) in &self.partitions {
            layout.push(at);
            at = (at + volume.len().div_ceil(SECTOR)).next_multiple_of(8);
        }
        let last_usable = at + 7;
        let total_sectors = last_usable + 1 + GPT_TABLE_SECTORS + 1;
        let mut bytes = vec![0_u8; total_sectors * SECTOR];
        bytes[..SECTOR].copy_from_slice(&mbr_sector(&[MbrEntry {
            status: 0,
            kind: 0xEE,
            start: 1,
            count: (total_sectors - 1) as u32,
        }]));
        let mut table = vec![0_u8; GPT_ENTRIES * GPT_ENTRY];
        let mut partitions = Vec::new();
        for (index, ((type_guid, name, volume), start)) in
            self.partitions.iter().zip(&layout).enumerate()
        {
            let entry = &mut table[index * GPT_ENTRY..(index + 1) * GPT_ENTRY];
            entry[..16].copy_from_slice(&guid(type_guid));
            entry[16] = index as u8 + 1;
            let last = start + volume.len().div_ceil(SECTOR) - 1;
            entry[32..40].copy_from_slice(&(*start as u64).to_le_bytes());
            entry[40..48].copy_from_slice(&(last as u64).to_le_bytes());
            for (i, unit) in name.encode_utf16().take(36).enumerate() {
                entry[56 + i * 2..58 + i * 2].copy_from_slice(&unit.to_le_bytes());
            }
            let offset = start * SECTOR;
            bytes[offset..offset + volume.len()].copy_from_slice(volume);
            partitions.push(offset);
        }
        let table_crc = crc32(&table);
        let backup_lba = total_sectors - 1;
        let backup_entries = backup_lba - GPT_TABLE_SECTORS;
        for (lba, other, entries) in [(1, backup_lba, 2), (backup_lba, 1, backup_entries)] {
            let mut header = [0_u8; 92];
            header[..8].copy_from_slice(b"EFI PART");
            header[8..12].copy_from_slice(&0x0001_0000_u32.to_le_bytes());
            header[12..16].copy_from_slice(&92_u32.to_le_bytes());
            header[24..32].copy_from_slice(&(lba as u64).to_le_bytes());
            header[32..40].copy_from_slice(&(other as u64).to_le_bytes());
            header[40..48].copy_from_slice(&(first_usable as u64).to_le_bytes());
            header[48..56].copy_from_slice(&(last_usable as u64).to_le_bytes());
            header[56] = 0x42;
            header[72..80].copy_from_slice(&(entries as u64).to_le_bytes());
            header[80..84].copy_from_slice(&(GPT_ENTRIES as u32).to_le_bytes());
            header[84..88].copy_from_slice(&(GPT_ENTRY as u32).to_le_bytes());
            header[88..92].copy_from_slice(&table_crc.to_le_bytes());
            let crc = crc32(&header);
            header[16..20].copy_from_slice(&crc.to_le_bytes());
            bytes[lba * SECTOR..lba * SECTOR + 92].copy_from_slice(&header);
            bytes[entries * SECTOR..entries * SECTOR + table.len()].copy_from_slice(&table);
        }
        BuiltDisk {
            bytes,
            partitions,
            ebrs: Vec::new(),
            gpt_primary: SECTOR,
            gpt_backup: backup_lba * SECTOR,
            gpt_entries: 2 * SECTOR,
            gpt_backup_entries: backup_entries * SECTOR,
        }
    }
}

/// Recomputes the header CRC of the GPT header at `offset` (after a test changed it).
pub fn fix_gpt_header_crc(bytes: &mut [u8], offset: usize) {
    bytes[offset + 16..offset + 20].fill(0);
    let crc = crc32(&bytes[offset..offset + 92]);
    bytes[offset + 16..offset + 20].copy_from_slice(&crc.to_le_bytes());
}

fn vhd_checksum(bytes: &[u8]) -> u32 {
    !bytes
        .iter()
        .fold(0_u32, |sum, byte| sum.wrapping_add(u32::from(*byte)))
}

/// VHD disk types.
pub const VHD_FIXED: u32 = 2;
pub const VHD_DYNAMIC: u32 = 3;
pub const VHD_DIFFERENCING: u32 = 4;

/// A VHD footer for a disk of `size` bytes.
pub fn vhd_footer(size: u64, disk_type: u32, data_offset: u64) -> [u8; 512] {
    let mut footer = [0_u8; 512];
    footer[..8].copy_from_slice(b"conectix");
    footer[8..12].copy_from_slice(&2_u32.to_be_bytes());
    footer[12..16].copy_from_slice(&0x0001_0000_u32.to_be_bytes());
    footer[16..24].copy_from_slice(&data_offset.to_be_bytes());
    footer[28..32].copy_from_slice(b"lcmd");
    footer[40..48].copy_from_slice(&size.to_be_bytes());
    footer[48..56].copy_from_slice(&size.to_be_bytes());
    footer[60..64].copy_from_slice(&disk_type.to_be_bytes());
    footer[68] = 0x11;
    fix_vhd_checksum(&mut footer, 64);
    footer
}

/// Recomputes the checksum at `field` of a VHD footer (512 bytes) or dynamic
/// header (1024 bytes) `bytes`.
pub fn fix_vhd_checksum(bytes: &mut [u8], field: usize) {
    bytes[field..field + 4].fill(0);
    let sum = vhd_checksum(bytes);
    bytes[field..field + 4].copy_from_slice(&sum.to_be_bytes());
}

/// A fixed VHD: the disk and a footer.
pub fn vhd_fixed(disk: &[u8]) -> Vec<u8> {
    let mut bytes = disk.to_vec();
    bytes.extend_from_slice(&vhd_footer(disk.len() as u64, VHD_FIXED, u64::MAX));
    bytes
}

/// A built container and where its structures are.
#[derive(Clone, Debug)]
pub struct BuiltContainer {
    pub bytes: Vec<u8>,
    pub header: usize,
    pub table: usize,
    /// Byte offset of the data of each allocated block, by block number.
    pub blocks: Vec<Option<usize>>,
}

/// A dynamic VHD of `disk` with blocks of `block` bytes; blocks of zeros are
/// left unallocated.
pub fn vhd_dynamic(disk: &[u8], block: usize) -> BuiltContainer {
    let size = disk.len() as u64;
    let count = disk.len().div_ceil(block);
    let header_at = 512;
    let table_at = 1536;
    let table_bytes = (count * 4).next_multiple_of(512);
    let bitmap = (block / 512).div_ceil(8).next_multiple_of(512);
    let mut bytes = vec![0_u8; table_at + table_bytes];
    bytes[..512].copy_from_slice(&vhd_footer(size, VHD_DYNAMIC, header_at as u64));
    let mut header = [0_u8; 1024];
    header[..8].copy_from_slice(b"cxsparse");
    header[8..16].copy_from_slice(&u64::MAX.to_be_bytes());
    header[16..24].copy_from_slice(&(table_at as u64).to_be_bytes());
    header[24..28].copy_from_slice(&0x0001_0000_u32.to_be_bytes());
    header[28..32].copy_from_slice(&(count as u32).to_be_bytes());
    header[32..36].copy_from_slice(&(block as u32).to_be_bytes());
    fix_vhd_checksum(&mut header, 36);
    bytes[header_at..header_at + 1024].copy_from_slice(&header);
    let mut blocks = Vec::new();
    for index in 0..count {
        let data = &disk[index * block..disk.len().min((index + 1) * block)];
        let entry = if data.iter().all(|byte| *byte == 0) {
            blocks.push(None);
            u32::MAX
        } else {
            let start = bytes.len();
            bytes.extend(std::iter::repeat_n(0xFF, bitmap));
            blocks.push(Some(bytes.len()));
            bytes.extend_from_slice(data);
            bytes.resize(start + bitmap + block, 0);
            (start / 512) as u32
        };
        bytes[table_at + index * 4..table_at + index * 4 + 4].copy_from_slice(&entry.to_be_bytes());
    }
    for slot in count..table_bytes / 4 {
        bytes[table_at + slot * 4..table_at + slot * 4 + 4]
            .copy_from_slice(&u32::MAX.to_be_bytes());
    }
    bytes.extend_from_slice(&vhd_footer(size, VHD_DYNAMIC, header_at as u64));
    BuiltContainer {
        bytes,
        header: header_at,
        table: table_at,
        blocks,
    }
}

/// The Unique ID in the footer of the VHD image `bytes`.
pub fn vhd_unique_id(bytes: &[u8]) -> [u8; 16] {
    let footer = &bytes[bytes.len() - 512..];
    footer[68..84].try_into().unwrap()
}

/// Sets the Unique ID `id` in the footer of the VHD image `bytes` (and in
/// its copy at the start, if it has one).
pub fn set_vhd_unique_id(bytes: &mut [u8], id: [u8; 16]) {
    let len = bytes.len();
    let mut footers = vec![len - 512];
    if bytes.starts_with(b"conectix") {
        footers.push(0);
    }
    for at in footers {
        bytes[at + 68..at + 84].copy_from_slice(&id);
        fix_vhd_checksum(&mut bytes[at..at + 512], 64);
    }
}

/// `text` in UTF-16LE (the data of `W2ru`/`W2ku` parent locators).
pub fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// What a differencing VHD says about its parent.
#[derive(Clone, Debug)]
pub struct VhdParent {
    /// The parent's Unique ID (by default the one of the parent image).
    pub id: [u8; 16],
    /// The parent time stamp (seconds since 2000-01-01 UTC; 0: none).
    pub time_stamp: u32,
    /// The parent's file name (stored UTF-16BE).
    pub name: String,
    /// Parent locators: platform code and data.
    pub locators: Vec<([u8; 4], Vec<u8>)>,
}

impl VhdParent {
    /// The parent `parent` (a VHD image) named `name` with a `W2ru` locator
    /// `.\name`.
    pub fn of(parent: &[u8], name: &str) -> Self {
        Self {
            id: vhd_unique_id(parent),
            time_stamp: 0,
            name: name.to_owned(),
            locators: vec![(*b"W2ru", utf16le(&format!(".\\{name}")))],
        }
    }
}

/// A built differencing VHD and where its structures are.
#[derive(Clone, Debug)]
pub struct BuiltVhdChild {
    pub bytes: Vec<u8>,
    pub header: usize,
    pub table: usize,
    /// Byte offset of the data of each allocated block, by block number.
    pub blocks: Vec<Option<usize>>,
    /// Byte offset of each parent locator's data.
    pub locators: Vec<usize>,
}

/// A differencing VHD of a disk of `size` bytes with blocks of `block`
/// bytes over `parent`, holding the sectors `writes` (byte offset and data,
/// whole sectors): blocks without them are left out, and their sector
/// bitmaps mark only the sectors written. `id` is its own Unique ID.
pub fn vhd_differencing(
    size: u64,
    block: usize,
    id: [u8; 16],
    parent: &VhdParent,
    writes: &[(usize, Vec<u8>)],
) -> BuiltVhdChild {
    let count = (size as usize).div_ceil(block);
    let header_at = 512;
    let table_at = 1536;
    let table_bytes = (count * 4).next_multiple_of(512);
    let bitmap = (block / 512).div_ceil(8).next_multiple_of(512);
    let mut bytes = vec![0_u8; table_at + table_bytes];
    let mut footer = vhd_footer(size, VHD_DIFFERENCING, header_at as u64);
    footer[68..84].copy_from_slice(&id);
    fix_vhd_checksum(&mut footer, 64);
    bytes[..512].copy_from_slice(&footer);
    let mut header = [0_u8; 1024];
    header[..8].copy_from_slice(b"cxsparse");
    header[8..16].copy_from_slice(&u64::MAX.to_be_bytes());
    header[16..24].copy_from_slice(&(table_at as u64).to_be_bytes());
    header[24..28].copy_from_slice(&0x0001_0000_u32.to_be_bytes());
    header[28..32].copy_from_slice(&(count as u32).to_be_bytes());
    header[32..36].copy_from_slice(&(block as u32).to_be_bytes());
    header[40..56].copy_from_slice(&parent.id);
    header[56..60].copy_from_slice(&parent.time_stamp.to_be_bytes());
    for (i, unit) in parent.name.encode_utf16().take(256).enumerate() {
        header[64 + i * 2..66 + i * 2].copy_from_slice(&unit.to_be_bytes());
    }
    // The locators' data after the table, a sector each at least.
    let mut locators = Vec::new();
    for (index, (code, data)) in parent.locators.iter().enumerate() {
        let at = bytes.len();
        let space = data.len().max(1).next_multiple_of(512);
        bytes.resize(at + space, 0);
        bytes[at..at + data.len()].copy_from_slice(data);
        let entry = &mut header[576 + index * 24..600 + index * 24];
        entry[..4].copy_from_slice(code);
        entry[4..8].copy_from_slice(&((space / 512) as u32).to_be_bytes());
        entry[8..12].copy_from_slice(&(data.len() as u32).to_be_bytes());
        entry[16..24].copy_from_slice(&(at as u64).to_be_bytes());
        locators.push(at);
    }
    fix_vhd_checksum(&mut header, 36);
    bytes[header_at..header_at + 1024].copy_from_slice(&header);
    let mut blocks = vec![None; count];
    for slot in 0..table_bytes / 4 {
        bytes[table_at + slot * 4..table_at + slot * 4 + 4]
            .copy_from_slice(&u32::MAX.to_be_bytes());
    }
    for (offset, data) in writes {
        assert!(offset % 512 == 0 && data.len() % 512 == 0, "whole sectors");
        for (n, sector) in data.chunks(512).enumerate() {
            let at = offset + n * 512;
            let index = at / block;
            let data_at = match blocks[index] {
                Some(data_at) => data_at,
                None => {
                    let start = bytes.len();
                    bytes.resize(start + bitmap + block, 0);
                    bytes[table_at + index * 4..table_at + index * 4 + 4]
                        .copy_from_slice(&((start / 512) as u32).to_be_bytes());
                    blocks[index] = Some(start + bitmap);
                    start + bitmap
                }
            };
            let within = at % block;
            bytes[data_at + within..data_at + within + 512].copy_from_slice(sector);
            let sector_number = within / 512;
            bytes[data_at - bitmap + sector_number / 8] |= 0x80 >> (sector_number % 8);
        }
    }
    bytes.extend_from_slice(&footer);
    BuiltVhdChild {
        bytes,
        header: header_at,
        table: table_at,
        blocks,
        locators,
    }
}

/// VDI image types.
pub const VDI_NORMAL: u32 = 1;
pub const VDI_FIXED: u32 = 2;
pub const VDI_UNDO: u32 = 3;
pub const VDI_DIFFERENCING: u32 = 4;

/// A VDI image (version 1.1) of `disk` with blocks of `block` bytes. Normal
/// images leave blocks of zeros unallocated; fixed images store every block.
pub fn vdi(disk: &[u8], block: usize, image_type: u32) -> BuiltContainer {
    let count = disk.len().div_ceil(block);
    let map_at = 512;
    let data_at = (map_at + count * 4).next_multiple_of(512);
    let mut bytes = vec![0_u8; data_at];
    let text = b"<<< Oracle VM VirtualBox Disk Image >>>\n";
    bytes[..text.len()].copy_from_slice(text);
    bytes[0x40..0x44].copy_from_slice(&0xBEDA_107F_u32.to_le_bytes());
    bytes[0x44..0x48].copy_from_slice(&0x0001_0001_u32.to_le_bytes());
    bytes[0x48..0x4C].copy_from_slice(&0x190_u32.to_le_bytes());
    bytes[0x4C..0x50].copy_from_slice(&image_type.to_le_bytes());
    bytes[0x154..0x158].copy_from_slice(&(map_at as u32).to_le_bytes());
    bytes[0x158..0x15C].copy_from_slice(&(data_at as u32).to_le_bytes());
    bytes[0x168..0x16C].copy_from_slice(&512_u32.to_le_bytes());
    bytes[0x170..0x178].copy_from_slice(&(disk.len() as u64).to_le_bytes());
    bytes[0x178..0x17C].copy_from_slice(&(block as u32).to_le_bytes());
    bytes[0x180..0x184].copy_from_slice(&(count as u32).to_le_bytes());
    let mut blocks = Vec::new();
    let mut allocated = 0_u32;
    for index in 0..count {
        let data = &disk[index * block..disk.len().min((index + 1) * block)];
        let entry = if image_type != VDI_FIXED && data.iter().all(|byte| *byte == 0) {
            blocks.push(None);
            u32::MAX
        } else {
            let start = bytes.len();
            blocks.push(Some(start));
            bytes.extend_from_slice(data);
            bytes.resize(start + block, 0);
            allocated += 1;
            allocated - 1
        };
        bytes[map_at + index * 4..map_at + index * 4 + 4].copy_from_slice(&entry.to_le_bytes());
    }
    bytes[0x184..0x188].copy_from_slice(&allocated.to_le_bytes());
    BuiltContainer {
        bytes,
        header: 0,
        table: map_at,
        blocks,
    }
}

/// The header of a VDI image of `size` bytes whose blocks are all unallocated:
/// a sparse disk that takes almost no space (for "huge disks open instantly").
pub fn vdi_sparse(size: u64, block: u32) -> Vec<u8> {
    let count = size.div_ceil(u64::from(block)) as usize;
    let probe = vdi(&[], block as usize, VDI_NORMAL);
    let map_at = 512;
    let data_at = (map_at + count * 4).next_multiple_of(512);
    let mut bytes = probe.bytes;
    bytes.resize(data_at, 0xFF);
    bytes[0x158..0x15C].copy_from_slice(&(data_at as u32).to_le_bytes());
    bytes[0x170..0x178].copy_from_slice(&size.to_le_bytes());
    bytes[0x180..0x184].copy_from_slice(&(count as u32).to_le_bytes());
    bytes
}

/// Where the UUIDs lie in a VDI header (`VDIHEADER1PLUS`).
pub const VDI_UUID_CREATE: usize = 0x188;
pub const VDI_UUID_MODIFY: usize = 0x198;
pub const VDI_UUID_LINKAGE: usize = 0x1A8;
pub const VDI_UUID_PARENT_MODIFY: usize = 0x1B8;

/// The UUID at `at` of the VDI `bytes`.
pub fn vdi_uuid(bytes: &[u8], at: usize) -> [u8; 16] {
    bytes[at..at + 16].try_into().unwrap()
}

/// Sets the UUID at `at` of the VDI `bytes`.
pub fn set_vdi_uuid(bytes: &mut [u8], at: usize, uuid: [u8; 16]) {
    bytes[at..at + 16].copy_from_slice(&uuid);
}

/// A UUID as `RTUuidToStr` writes it (lowercase, mixed-endian as stored),
/// without braces.
pub fn uuid_text(uuid: &[u8; 16]) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        u32::from_le_bytes(uuid[0..4].try_into().unwrap()),
        u16::from_le_bytes(uuid[4..6].try_into().unwrap()),
        u16::from_le_bytes(uuid[6..8].try_into().unwrap()),
        uuid[8],
        uuid[9],
        uuid[10],
        uuid[11],
        uuid[12],
        uuid[13],
        uuid[14],
        uuid[15]
    )
}

/// A differencing VDI (or an undo image, `image_type`) of a disk of
/// `current.len()` bytes over the VDI `parent` (whose disk, through its own
/// parents, reads `current`), as `VirtualBox` writes one (`VDICore.h`,
/// `VDI.cpp`): its `uuidCreate` is `uuid` (and its `uuidModify` `uuid` with
/// the last byte inverted), `uuidLinkage` and `uuidParentModify` are the
/// parent's `uuidCreate` and `uuidModify`. The blocks that `writes` (offset,
/// bytes) touch are stored whole (the parent's bytes with the writes over
/// them, as `VirtualBox` fills a new block of a child); the blocks of
/// `zeros` (not written) are zero blocks (`0xFFFFFFFE`); the others are free
/// (`0xFFFFFFFF`: they read from the parent).
pub fn vdi_child(
    current: &[u8],
    block: usize,
    image_type: u32,
    parent: &[u8],
    uuid: [u8; 16],
    writes: &[(usize, Vec<u8>)],
    zeros: &[usize],
) -> BuiltContainer {
    let mut disk = current.to_vec();
    let mut touched = std::collections::BTreeSet::new();
    for (at, data) in writes {
        disk[*at..at + data.len()].copy_from_slice(data);
        for index in at / block..=(at + data.len() - 1) / block {
            touched.insert(index);
        }
    }
    let count = disk.len().div_ceil(block);
    let map_at = 512;
    let data_at = (map_at + count * 4).next_multiple_of(512);
    let mut built = vdi(&[], block, image_type);
    let mut bytes = built.bytes;
    bytes.resize(data_at, 0);
    bytes[0x154..0x158].copy_from_slice(&(map_at as u32).to_le_bytes());
    bytes[0x158..0x15C].copy_from_slice(&(data_at as u32).to_le_bytes());
    bytes[0x170..0x178].copy_from_slice(&(disk.len() as u64).to_le_bytes());
    bytes[0x180..0x184].copy_from_slice(&(count as u32).to_le_bytes());
    let mut modify = uuid;
    modify[15] ^= 0xFF;
    set_vdi_uuid(&mut bytes, VDI_UUID_CREATE, uuid);
    set_vdi_uuid(&mut bytes, VDI_UUID_MODIFY, modify);
    set_vdi_uuid(
        &mut bytes,
        VDI_UUID_LINKAGE,
        vdi_uuid(parent, VDI_UUID_CREATE),
    );
    set_vdi_uuid(
        &mut bytes,
        VDI_UUID_PARENT_MODIFY,
        vdi_uuid(parent, VDI_UUID_MODIFY),
    );
    let mut blocks = Vec::new();
    let mut allocated = 0_u32;
    for index in 0..count {
        let entry = if touched.contains(&index) {
            let start = bytes.len();
            blocks.push(Some(start));
            bytes.extend_from_slice(&disk[index * block..disk.len().min((index + 1) * block)]);
            bytes.resize(start + block, 0);
            allocated += 1;
            allocated - 1
        } else {
            blocks.push(None);
            if zeros.contains(&index) {
                0xFFFF_FFFE
            } else {
                u32::MAX
            }
        };
        bytes[map_at + index * 4..map_at + index * 4 + 4].copy_from_slice(&entry.to_le_bytes());
    }
    bytes[0x184..0x188].copy_from_slice(&allocated.to_le_bytes());
    built.bytes = bytes;
    built.table = map_at;
    built.blocks = blocks;
    built
}

/// A medium of a `VirtualBox` machine file: its UUID, location (relative to
/// the machine folder or absolute), its parent (an index into the list,
/// before it) and its properties (name, value as written in the XML).
#[derive(Clone, Debug, Default)]
pub struct VboxMedium {
    pub uuid: [u8; 16],
    pub location: String,
    pub parent: Option<usize>,
    pub properties: Vec<(String, String)>,
}

/// A machine file (`VM.vbox`) of `VirtualBox` 7 with `media` in its media
/// registry: the children of a medium (snapshots) are nested `<HardDisk>`
/// elements, as `Settings.cpp` writes them; the newest is attached.
pub fn vbox_file(media: &[VboxMedium]) -> String {
    fn write(media: &[VboxMedium], index: usize, depth: usize, out: &mut String) {
        let medium = &media[index];
        let indent = "  ".repeat(depth);
        let kind = if medium.parent.is_none() {
            " type=\"Normal\""
        } else {
            ""
        };
        out.push_str(&format!(
            "{indent}<HardDisk uuid=\"{{{}}}\" location=\"{}\" format=\"VDI\"{kind}>\n",
            uuid_text(&medium.uuid),
            medium.location
        ));
        for (name, value) in &medium.properties {
            out.push_str(&format!(
                "{indent}  <Property name=\"{name}\" value=\"{value}\"/>\n"
            ));
        }
        for child in (0..media.len()).filter(|child| media[*child].parent == Some(index)) {
            write(media, child, depth + 1, out);
        }
        out.push_str(&format!("{indent}</HardDisk>\n"));
    }
    let mut disks = String::new();
    for root in (0..media.len()).filter(|index| media[*index].parent.is_none()) {
        write(media, root, 4, &mut disks);
    }
    let attached = media
        .last()
        .map(|medium| uuid_text(&medium.uuid))
        .unwrap_or_default();
    format!(
        r#"<?xml version="1.0"?>
<!--
** DO NOT EDIT THIS FILE.
-->
<VirtualBox xmlns="http://www.virtualbox.org/" version="1.19-linux">
  <Machine uuid="{{0b6b3d8c-35a4-4d5e-9f1e-2f6a0c7e1d42}}" name="VM" OSType="Other_64" snapshotFolder="Snapshots">
    <MediaRegistry>
      <HardDisks>
{disks}      </HardDisks>
    </MediaRegistry>
    <Hardware>
      <StorageControllers>
        <StorageController name="SATA" type="AHCI" PortCount="1">
          <AttachedDevice type="HardDisk" port="0" device="0">
            <Image uuid="{{{attached}}}"/>
          </AttachedDevice>
        </StorageController>
      </StorageControllers>
    </Hardware>
  </Machine>
</VirtualBox>
"#
    )
}

/// The machine file `vbox` with a snapshot of the medium `parent`: a
/// `<HardDisk>` with the UUID `uuid` at `location` nested at the end of the
/// parent's element (which must have an end tag), as `VirtualBox` registers a
/// differencing image.
pub fn vbox_add_child(vbox: &str, parent: &[u8; 16], uuid: &[u8; 16], location: &str) -> String {
    let start = vbox
        .find(&format!("uuid=\"{{{}}}\"", uuid_text(parent)))
        .expect("the parent is registered");
    let end = start + vbox[start..].find("</HardDisk>").expect("an end tag");
    format!(
        "{}  <HardDisk uuid=\"{{{}}}\" location=\"{location}\" format=\"VDI\"/>\n        {}",
        &vbox[..end],
        uuid_text(uuid),
        &vbox[end..]
    )
}
