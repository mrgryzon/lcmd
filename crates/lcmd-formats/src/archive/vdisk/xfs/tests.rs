//! Tests of the XFS reader on small synthetic volumes: what `mkfs.xfs` does
//! not make (sockets, realtime files, blocks of 64 KiB, links in two blocks)
//! and hostile or damaged metadata. Volumes made by the real tools are in
//! `lcmd-core/tests/xfs.rs`, random damage in `vdisk_corruption.rs`.
#![allow(clippy::cast_possible_truncation)]

use std::io::Cursor;

use super::super::btrfs::checksum::crc32c_update;
use super::*;

const UUID: [u8; 16] = *b"lcmd test volume";
/// The first block of inodes; the root is the first inode in it.
const INODES: u64 = 8;
const LOG: u64 = 4;
/// The blocks of a volume.
const BLOCKS: u64 = 256;
/// `di_format` values.
const DEVICE: u8 = 0;
const LOCAL: u8 = 1;
const EXTENTS: u8 = 2;
const TREE: u8 = 3;

/// An XFS volume of one allocation group.
#[derive(Clone)]
struct Builder {
    bytes: Vec<u8>,
    block: usize,
    inode_size: usize,
    v5: bool,
    inodes: u64,
}

fn crc32c(bytes: &[u8]) -> u32 {
    !crc32c_update(!0, bytes)
}

/// An extent record.
fn extent(start: u64, block: u64, len: u64, unwritten: bool) -> [u8; 16] {
    let high = u64::from(unwritten) << 63 | start << 9 | block >> 43;
    let mut out = [0; 16];
    out[..8].copy_from_slice(&high.to_be_bytes());
    out[8..].copy_from_slice(&(block << 21 | len).to_be_bytes());
    out
}

impl Builder {
    /// A volume with blocks of `1 << block_log` bytes and an empty root.
    fn new(block_log: u8, v5: bool) -> Self {
        let block = 1 << block_log;
        let inode_log = if v5 { 9 } else { 8 };
        let mut this = Self {
            bytes: vec![0; block * BLOCKS as usize],
            block,
            inode_size: 1 << inode_log,
            v5,
            inodes: 0,
        };
        let version: u16 = if v5 { 0xB4A5 } else { 0xB4A4 };
        this.put(0, MAGIC);
        this.put(4, &(block as u32).to_be_bytes());
        this.put(8, &BLOCKS.to_be_bytes());
        this.put(32, &UUID);
        this.put(48, &LOG.to_be_bytes());
        let root = this.number(0);
        this.put(56, &root.to_be_bytes());
        this.put(84, &(BLOCKS as u32).to_be_bytes());
        this.put(88, &1_u32.to_be_bytes());
        this.put(96, &2_u32.to_be_bytes());
        this.put(100, &version.to_be_bytes());
        this.put(102, &512_u16.to_be_bytes());
        this.put(104, &(this.inode_size as u16).to_be_bytes());
        this.put(106, &((block / this.inode_size) as u16).to_be_bytes());
        this.put(108, b"test");
        this.put(120, &[block_log, 9, inode_log, block_log - inode_log, 8]);
        // attr2, projid32bit and file types; the last one a feature of its
        // own in version 5.
        this.put(200, &0x28A_u32.to_be_bytes());
        if v5 {
            this.put(216, &1_u32.to_be_bytes());
        }
        this.sign_superblock();
        this.inode(S_IFDIR | 0o755, LOCAL, 0, &[]);
        this.folder(0, &[]);
        this
    }

    fn put(&mut self, at: usize, bytes: &[u8]) {
        self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// The checksum at `crc` of the `len` bytes at `at`.
    fn sign(&mut self, at: usize, len: usize, crc: usize) {
        if self.v5 {
            self.put(at + crc, &[0; 4]);
            let sum = crc32c(&self.bytes[at..at + len]);
            self.put(at + crc, &sum.to_le_bytes());
        }
    }

    fn sign_superblock(&mut self) {
        self.sign(0, 512, 224);
    }

    /// A changed superblock.
    fn superblock(mut self, at: usize, bytes: &[u8]) -> Self {
        self.put(at, bytes);
        self.sign_superblock();
        self
    }

    fn number(&self, index: u64) -> u64 {
        INODES * (self.block / self.inode_size) as u64 + index
    }

    fn inode_at(&self, index: u64) -> usize {
        self.block * INODES as usize + index as usize * self.inode_size
    }

    fn sign_inode(&mut self, index: u64) {
        self.sign(self.inode_at(index), self.inode_size, 100);
    }

    /// Changes the inode `index`.
    fn patch(&mut self, index: u64, at: usize, bytes: &[u8]) {
        self.put(self.inode_at(index) + at, bytes);
        self.sign_inode(index);
    }

    fn core(&self) -> usize {
        if self.v5 { 176 } else { 100 }
    }

    /// The next inode, whose data fork is `fork`: its index.
    fn inode(&mut self, mode: u16, format: u8, size: u64, fork: &[u8]) -> u64 {
        let index = self.inodes;
        self.inodes += 1;
        let at = self.inode_at(index);
        self.put(at, b"IN");
        self.put(at + 2, &mode.to_be_bytes());
        self.put(at + 4, &[if self.v5 { 3 } else { 2 }, format]);
        self.put(at + 16, &1_u32.to_be_bytes());
        self.put(at + 56, &size.to_be_bytes());
        if format == EXTENTS {
            self.put(at + 76, &((fork.len() / 16) as u32).to_be_bytes());
        }
        self.put(at + self.core(), fork);
        if self.v5 {
            let number = self.number(index);
            self.put(at + 152, &number.to_be_bytes());
            self.put(at + 160, &UUID);
        }
        self.sign_inode(index);
        index
    }

    /// Gives the inode `index` an attribute fork with one extent.
    fn attributes(&mut self, index: u64, block: u64, len: u64) {
        let split = 64;
        let at = self.core() + split;
        self.patch(index, at, &extent(0, block, len, false));
        self.patch(index, 80, &1_u16.to_be_bytes());
        self.patch(index, 82, &[(split / 8) as u8, EXTENTS]);
    }

    /// Makes the folder `index` hold `entries` in its inode.
    fn folder(&mut self, index: u64, entries: &[(&[u8], u64)]) {
        let mut data = vec![entries.len() as u8, 0];
        data.extend((self.number(0) as u32).to_be_bytes());
        for (name, inode) in entries {
            data.push(name.len() as u8);
            data.extend([0, 0]);
            data.extend(*name);
            data.push(0);
            data.extend((self.number(*inode) as u32).to_be_bytes());
        }
        self.patch(index, 56, &(data.len() as u64).to_be_bytes());
        self.patch(index, self.core(), &data);
    }

    /// Writes what a metadata block says of itself and its checksum;
    /// `fields` are the places of the checksum, block, UUID and owner.
    fn describe(&mut self, block: u64, len: usize, owner: u64, fields: [usize; 4]) {
        let at = block as usize * self.block;
        if self.v5 {
            let sector = block * (self.block / 512) as u64;
            self.put(at + fields[1], &sector.to_be_bytes());
            self.put(at + fields[2], &UUID);
            self.put(at + fields[3], &self.number(owner).to_be_bytes());
            self.sign(at, len, fields[0]);
        }
    }

    /// A folder block of the folder `owner`, not its only one.
    fn folder_block(&mut self, block: u64, owner: u64, entries: &[(&[u8], u64)]) {
        let at = block as usize * self.block;
        self.put(at, if self.v5 { b"XDD3" } else { b"XD2D" });
        let mut inside = if self.v5 { 64 } else { 16 };
        for (name, inode) in entries {
            let len = (9 + name.len() + 1 + 2).next_multiple_of(8);
            self.put(at + inside, &self.number(*inode).to_be_bytes());
            self.put(at + inside + 8, &[name.len() as u8]);
            self.put(at + inside + 9, name);
            self.put(at + inside + len - 2, &(inside as u16).to_be_bytes());
            inside += len;
        }
        if inside < self.block {
            // The length of free space of a whole block of 64 KiB fits.
            let left = (self.block - inside) as u16;
            self.put(at + inside, &[0xFF, 0xFF]);
            self.put(at + inside + 2, &left.to_be_bytes());
            self.put(at + self.block - 2, &(inside as u16).to_be_bytes());
        }
        self.describe(block, self.block, owner, [4, 8, 24, 40]);
    }

    /// A block of the extent tree of the inode `owner`.
    fn tree_block(&mut self, block: u64, owner: u64, level: u16, count: u16, body: &[u8]) {
        let at = block as usize * self.block;
        self.put(at, if self.v5 { b"BMA3" } else { b"BMAP" });
        self.put(at + 4, &level.to_be_bytes());
        self.put(at + 6, &count.to_be_bytes());
        self.put(at + if self.v5 { 72 } else { 24 }, body);
        self.describe(block, self.block, owner, [64, 24, 40, 56]);
    }

    /// The fork of a tree whose root has the level `level` and one child.
    fn tree_root(&self, level: u16, child: u64) -> Vec<u8> {
        let len = self.inode_size - self.core();
        let mut fork = vec![0; len];
        fork[..2].copy_from_slice(&level.to_be_bytes());
        fork[2..4].copy_from_slice(&1_u16.to_be_bytes());
        let pointers = 4 + (len - 4) / 16 * 8;
        fork[pointers..pointers + 8].copy_from_slice(&child.to_be_bytes());
        fork
    }

    /// Makes the log say that the volume is in use: a record that does not
    /// end with an unmount.
    fn dirty(mut self) -> Self {
        let at = LOG as usize * self.block;
        self.put(at, &0xFEED_BABE_u32.to_be_bytes());
        self.put(at + 4, &1_u32.to_be_bytes());
        self.put(at + 8, &2_u32.to_be_bytes());
        self.put(at + 12, &512_u32.to_be_bytes());
        self.put(at + 40, &5_u32.to_be_bytes());
        self.put(at + 512, &1_u32.to_be_bytes());
        self
    }

    fn open(&self) -> Result<XfsFs, DiskError> {
        XfsFs::open(&mut Cursor::new(&self.bytes), self.bytes.len() as u64)
    }

    fn scan_within(&self, limits: ScanLimits) -> Result<Vec<VolumeEntry>, DiskError> {
        let fs = self.open()?;
        let mut found = Vec::new();
        fs.scan(
            &mut Cursor::new(&self.bytes),
            limits,
            &CancelToken::default(),
            &mut |entry| {
                found.push(entry);
                Ok(())
            },
        )?;
        found.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(found)
    }

    fn scan(&self) -> Result<Vec<VolumeEntry>, DiskError> {
        self.scan_within(ScanLimits {
            max_entries: 1000,
            max_depth: 16,
        })
    }

    fn paths(&self) -> Vec<String> {
        let entries = self.scan().unwrap();
        entries.into_iter().map(|entry| entry.path).collect()
    }

    /// The message of the refusal to list the volume.
    fn refusal(&self) -> String {
        self.scan().unwrap_err().to_string()
    }

    /// The contents of the file `path`.
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        let entries = self.scan().unwrap();
        let entry = entries.iter().find(|entry| entry.path == path).unwrap();
        let mut bytes = Vec::new();
        self.open()
            .unwrap()
            .open_file(
                Box::new(Cursor::new(self.bytes.clone())),
                entry.file,
                entry.size,
            )?
            // No test reads more.
            .take(4 << 20)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn extended(&self, index: u64) -> Result<Extended, DiskError> {
        self.open()?.extended(
            &mut Cursor::new(&self.bytes),
            FileRef {
                offset: self.number(index),
                aux: 0,
            },
        )
    }
}

/// The versions and block sizes most tests use.
fn volumes() -> [Builder; 4] {
    [
        Builder::new(9, false),
        Builder::new(12, false),
        Builder::new(10, true),
        Builder::new(12, true),
    ]
}

const FILE: u16 = S_IFREG | 0o644;
const DIR: u16 = S_IFDIR | 0o755;

fn target(entry: &VolumeEntry) -> &str {
    match &entry.kind {
        VolumeEntryKind::Symlink(target) => target,
        other => panic!("{other:?}"),
    }
}

#[test]
fn features_that_are_not_read_are_refused_by_name() {
    let v4 = || Builder::new(12, false);
    let v5 = || Builder::new(12, true);
    let incompat = |bits: u32| v5().superblock(216, &(bits | 1).to_be_bytes());
    for (volume, text) in [
        (incompat(0x100), "metadir"),
        (incompat(0x300), "metadir, zoned"),
        (incompat(0x700), "metadir, zoned, zone_gaps"),
        (incompat(0x8000_0000), "0x80000000"),
        (v4().superblock(100, &0xB6A4_u16.to_be_bytes()), "shared"),
        (
            v4().superblock(100, &0x94A4_u16.to_be_bytes()),
            "version 1 directories",
        ),
        (
            v4().superblock(100, &0xA4A4_u16.to_be_bytes()),
            "extents without flags",
        ),
        (v4().superblock(200, &0x1000_u32.to_be_bytes()), "0x1000"),
        (
            v4().superblock(100, &0xB4A3_u16.to_be_bytes()),
            "version 3 of XFS",
        ),
        (
            v4().superblock(100, &0xB4A6_u16.to_be_bytes()),
            "version 6 of XFS",
        ),
    ] {
        let error = volume.open().unwrap_err();
        let DiskError::Refused(refusal) = &error else {
            panic!("{text}: {error}");
        };
        assert_eq!(refusal.category, Category::Features, "{text}");
        assert!(!refusal.items.is_empty() && !refusal.facts.is_empty());
        assert!(error.to_string().contains(text), "{text}: {error}");
        // Without a partition table it is still a volume, which says why.
        let len = volume.bytes.len() as u64;
        assert!(XfsDriver.bare_volume(&volume.bytes[..512], len), "{text}");
    }
    let damaged = incompat(0x10).open().unwrap_err();
    assert!(
        matches!(&damaged, DiskError::Refused(refusal) if refusal.category == Category::Damaged)
    );
    assert!(damaged.to_string().contains("xfs_repair"), "{damaged}");
    // Unknown read-only compatible and compatible features do not matter.
    let volume = v5().superblock(208, &[0xFF; 8]);
    assert!(volume.open().is_ok());
}

#[test]
fn a_damaged_superblock_is_damage() {
    for volume in [Builder::new(12, true), Builder::new(12, false)] {
        for (at, bytes) in [
            // Block size and its logarithm.
            (4, &[0, 0, 0, 0][..]),
            (4, &[0, 0, 8, 0]),
            (4, &[0xFF; 4]),
            (120, &[0]),
            (120, &[17]),
            (120, &[255]),
            // Blocks, groups.
            (8, &[0xFF; 8]),
            (8, &[0; 8]),
            (84, &[0; 4]),
            (84, &[0xFF; 4]),
            (88, &[0; 4]),
            (88, &[0xFF; 4]),
            (124, &[0]),
            (124, &[32]),
            (124, &[255]),
            // Sector and inode size.
            (102, &[0, 0]),
            (102, &[0xFF, 0xFF]),
            (121, &[8]),
            (104, &[0, 0]),
            (104, &[0x10, 0]),
            (106, &[0, 0]),
            (122, &[40]),
            (123, &[255]),
            // Folder blocks over 64 KiB.
            (192, &[5]),
            (192, &[255]),
            // The root and the log.
            (56, &[0; 8]),
            (56, &[0xFF; 8]),
            (48, &[0xFF; 8]),
            (96, &[0; 4]),
            (96, &[0xFF; 4]),
            // Never finished.
            (126, &[1]),
        ] {
            let volume = volume.clone().superblock(at, bytes);
            let error = volume.open().unwrap_err();
            assert!(is_damage(&error), "{at}: {bytes:?}: {error:?}");
            let len = volume.bytes.len() as u64;
            assert!(!XfsDriver.bare_volume(&volume.bytes[..512], len));
        }
        // Larger than what holds it, and cut short.
        let len = volume.bytes.len() as u64;
        assert!(XfsFs::open(&mut Cursor::new(&volume.bytes), len - 1).is_err());
        assert!(XfsFs::open(&mut Cursor::new(&volume.bytes[..100]), 100).is_err());
        assert!(!XfsDriver.bare_volume(&volume.bytes[..100], len));
    }
    let mut volume = Builder::new(12, true);
    volume.put(108, b"other");
    let error = volume.open().unwrap_err().to_string();
    assert!(error.contains("checksum of the XFS superblock"), "{error}");
}

#[test]
fn metadata_of_a_volume_with_a_changed_uuid_keeps_the_old_one() {
    // `xfs_admin -U`: the new UUID in the superblock, the old one in
    // `sb_meta_uuid` and in the metadata.
    let volume = Builder::new(12, true).superblock(32, &[7; 16]);
    assert!(volume.refusal().contains("UUID"));
    let volume = volume
        .superblock(216, &5_u32.to_be_bytes())
        .superblock(248, &UUID);
    assert_eq!(volume.paths(), [""; 0]);
}

#[test]
fn every_kind_of_file_is_listed_and_read() {
    for mut volume in volumes() {
        let block = volume.block as u64;
        volume.bytes[40 * volume.block..42 * volume.block].fill(b'a');
        volume.bytes[50 * volume.block..51 * volume.block].fill(b'b');
        let fork = [
            extent(0, 40, 2, false),
            extent(3, 50, 1, false),
            extent(4, 60, 2, true),
        ]
        .concat();
        volume.inode(FILE, EXTENTS, block * 7 - 5, &fork);
        volume.inode(0o140_600, DEVICE, 0, &[]);
        volume.inode(0o020_600, DEVICE, 0, &(4_u32 << 18 | 0x41).to_be_bytes());
        volume.inode(S_IFLNK | 0o777, LOCAL, 4, b"file");
        volume.inode(DIR, LOCAL, 0, &[]);
        volume.folder(5, &[(b"inside", 1)]);
        volume.folder(
            0,
            &[
                (b"file", 1),
                (b"socket", 2),
                (b"tty", 3),
                (b"link", 4),
                (b"dir", 5),
                (b"not \xFF UTF-8", 1),
            ],
        );
        let entries = volume.scan().unwrap();
        let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "dir",
                "dir/inside",
                "file",
                "link",
                "not \u{FFFD} UTF-8",
                "socket",
                "tty"
            ]
        );
        assert_eq!(target(&entries[3]), "file");
        let VolumeEntryKind::Special(socket) = &entries[5].kind else {
            panic!("{:?}", entries[5]);
        };
        assert_eq!(Some(*socket), SpecialFile::from_mode(0o140_000, None));
        let VolumeEntryKind::Special(tty) = &entries[6].kind else {
            panic!("{:?}", entries[6]);
        };
        let device = Some(crate::archive::DeviceNumber {
            major: 4,
            minor: 65,
        });
        assert_eq!(Some(*tty), SpecialFile::from_mode(0o020_000, device));
        let mut expected = vec![b'a'; volume.block * 2];
        expected.resize(volume.block * 3, 0);
        expected.resize(volume.block * 4, b'b');
        expected.resize(volume.block * 7 - 5, 0);
        assert!(volume.read("file").unwrap() == expected);
    }
}

#[test]
fn blocks_of_64_kib_are_read() {
    for v5 in [false, true] {
        let mut volume = Builder::new(16, v5);
        volume.folder_block(30, 0, &[(b"one", 1), (b"two", 1)]);
        volume.patch(0, 5, &[EXTENTS]);
        volume.patch(0, 76, &1_u32.to_be_bytes());
        volume.patch(0, 56, &65536_u64.to_be_bytes());
        let at = volume.core();
        volume.patch(0, at, &extent(0, 30, 1, false));
        volume.bytes[40 << 16..41 << 16].fill(b'x');
        volume.inode(FILE, EXTENTS, 65536, &extent(0, 40, 1, false));
        assert_eq!(volume.paths(), ["one", "two"]);
        assert!(volume.read("two").unwrap() == vec![b'x'; 65536]);
    }
}

#[test]
fn link_targets_in_two_blocks_are_read() {
    let text: String = "abcdefghij".repeat(102);
    // Version 4: two blocks of 512 bytes, next to each other or not.
    for fork in [
        extent(0, 40, 2, false).to_vec(),
        [extent(0, 40, 1, false), extent(1, 41, 1, false)].concat(),
    ] {
        let mut volume = Builder::new(9, false);
        volume.put(40 * 512, text.as_bytes());
        volume.inode(S_IFLNK | 0o777, EXTENTS, 1020, &fork);
        volume.folder(0, &[(b"link", 1)]);
        assert_eq!(target(&volume.scan().unwrap()[0]), text);
    }
    // Version 5: a header for each extent.
    let part = |volume: &mut Builder, block: u64, blocks: usize, offset: usize, len: usize| {
        let at = block as usize * 1024;
        volume.put(at, b"XSLM");
        volume.put(at + 4, &(offset as u32).to_be_bytes());
        volume.put(at + 8, &(len as u32).to_be_bytes());
        volume.put(at + 56, &text.as_bytes()[offset..offset + len]);
        volume.describe(block, blocks * 1024, 1, [12, 40, 16, 32]);
    };
    let link = |volume: &mut Builder, fork: &[u8]| {
        volume.inode(S_IFLNK | 0o777, EXTENTS, 1020, fork);
        volume.folder(0, &[(b"link", 1)]);
    };
    let mut volume = Builder::new(10, true);
    link(&mut volume, &extent(0, 40, 2, false));
    part(&mut volume, 40, 2, 0, 1020);
    assert_eq!(target(&volume.scan().unwrap()[0]), text);
    let mut volume = Builder::new(10, true);
    link(
        &mut volume,
        &[extent(0, 40, 1, false), extent(1, 50, 1, false)].concat(),
    );
    part(&mut volume, 40, 1, 0, 968);
    part(&mut volume, 50, 1, 968, 52);
    assert_eq!(target(&volume.scan().unwrap()[0]), text);
    // The second part says it lies elsewhere in the target.
    part(&mut volume, 50, 1, 900, 52);
    assert!(volume.refusal().contains("symbolic link"));
}

#[test]
fn link_targets_have_a_bounded_length() {
    for size in [0, 1025, i64::MAX.unsigned_abs()] {
        for (format, fork) in [
            (LOCAL, vec![b'a'; 100]),
            (EXTENTS, extent(0, 40, 200, false).to_vec()),
        ] {
            let mut volume = Builder::new(12, false);
            volume.inode(S_IFLNK | 0o777, format, size, &fork);
            volume.folder(0, &[(b"link", 1)]);
            assert!(volume.refusal().contains("symbolic link"), "{size}");
        }
    }
    // Longer than the inode, and an extent much longer than the target.
    let mut volume = Builder::new(12, false);
    volume.inode(S_IFLNK | 0o777, LOCAL, 300, b"a");
    volume.inode(S_IFLNK | 0o777, EXTENTS, 300, &extent(0, 40, 200, false));
    for index in [1, 2] {
        volume.folder(0, &[(b"link", index)]);
        assert!(volume.refusal().contains("symbolic link"));
    }
}

#[test]
fn files_on_the_realtime_device_are_listed_and_say_why_they_cannot_be_read() {
    for mut volume in volumes() {
        volume.inode(FILE, EXTENTS, 5000, &extent(0, 1 << 30, 2, false));
        volume.patch(1, 90, &1_u16.to_be_bytes());
        volume.folder(0, &[(b"file", 1)]);
        assert_eq!(volume.paths(), ["file"]);
        let error = volume.read("file").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(error.to_string().contains("realtime device"), "{error}");
    }
}

#[test]
fn metadata_that_belongs_elsewhere_is_refused() {
    let folder = |edit: &dyn Fn(&mut Builder)| {
        let mut volume = Builder::new(12, true);
        volume.inode(FILE, LOCAL, 0, &[]);
        volume.inode(DIR, EXTENTS, 4096, &extent(0, 30, 1, false));
        volume.folder(0, &[(b"dir", 2)]);
        volume.folder_block(30, 2, &[(b"file", 1)]);
        edit(&mut volume);
        volume
    };
    assert_eq!(folder(&|_| {}).paths(), ["dir", "dir/file"]);
    for (edit, text) in [
        (
            // The block of another folder.
            &(|volume: &mut Builder| volume.folder_block(30, 0, &[(b"file", 1)]))
                as &dyn Fn(&mut Builder),
            "its owner differs",
        ),
        (
            // A copy of it in another place.
            &|volume| {
                let copy = volume.bytes[30 * 4096..31 * 4096].to_vec();
                volume.put(31 * 4096, &copy);
                let at = volume.core();
                volume.patch(2, at, &extent(0, 31, 1, false));
            },
            "its block number differs",
        ),
        (
            &|volume| {
                volume.put(30 * 4096 + 24, &[0; 16]);
                volume.sign(30 * 4096, 4096, 4);
            },
            "its UUID differs",
        ),
        (
            &|volume| volume.put(30 * 4096 + 100, &[1]),
            "checksum of the XFS folder block",
        ),
        (
            &|volume| {
                let number = volume.number(1);
                volume.patch(2, 152, &number.to_be_bytes());
            },
            "its inode number differs",
        ),
        (
            &|volume| volume.put(volume.inode_at(2) + 40, &[9]),
            "checksum of the XFS inode",
        ),
    ] {
        let error = folder(edit).refusal();
        assert!(error.contains(text), "{text}: {error}");
    }
}

#[test]
fn damaged_folders_are_refused() {
    let volume = |edit: &dyn Fn(&mut Builder)| {
        let mut volume = Builder::new(12, false);
        volume.inode(FILE, LOCAL, 0, &[]);
        volume.inode(DIR, EXTENTS, 4096, &extent(0, 30, 1, false));
        volume.folder(0, &[(b"dir", 2)]);
        volume.folder_block(30, 2, &[(b"file", 1), (b"other", 1)]);
        edit(&mut volume);
        volume
    };
    assert_eq!(volume(&|_| {}).paths().len(), 3);
    let first = 30 * 4096 + 16;
    let edits: [&dyn Fn(&mut Builder); 13] = [
        // Records: the length of a name, the tag, free space of no, an odd
        // and too great a length.
        &|volume| volume.put(first + 8, &[200]),
        &|volume| volume.put(first + 14, &[0, 0]),
        &|volume| volume.put(first, &[0xFF, 0xFF, 0, 0]),
        &|volume| volume.put(first, &[0xFF, 0xFF, 0, 12]),
        &|volume| volume.put(first, &[0xFF, 0xFF, 0xFF, 0xF8]),
        // Another magic; a block with an index that has too many entries.
        &|volume| volume.put(30 * 4096, b"XXXX"),
        &|volume| {
            volume.put(30 * 4096, b"XD2B");
            volume.put(31 * 4096 - 8, &[0xFF; 4]);
        },
        // Sizes: none, no whole blocks, over the 32 GiB of folder blocks.
        &|volume| volume.patch(2, 56, &0_u64.to_be_bytes()),
        &|volume| volume.patch(2, 56, &4097_u64.to_be_bytes()),
        &|volume| volume.patch(2, 56, &(1_u64 << 36).to_be_bytes()),
        // Short folders: more entries than there are, too short.
        &|volume| volume.patch(0, 100, &[200]),
        &|volume| volume.patch(0, 56, &3_u64.to_be_bytes()),
        &|volume| volume.patch(0, 56, &4000_u64.to_be_bytes()),
    ];
    for (index, edit) in edits.into_iter().enumerate() {
        let error = volume(edit).refusal();
        assert!(error.contains("XFS folder is damaged"), "{index}: {error}");
    }
}

#[test]
fn a_folder_of_holes_ends() {
    let mut volume = Builder::new(12, false);
    volume.inode(DIR, EXTENTS, 32 << 30, &[]);
    volume.folder(0, &[(b"dir", 1)]);
    assert_eq!(volume.paths(), ["dir"]);
}

#[test]
fn names_that_lead_elsewhere_are_refused() {
    for name in [&b""[..], b"a/b", b"/", b"a\0b"] {
        let mut volume = Builder::new(12, true);
        volume.inode(FILE, LOCAL, 0, &[]);
        volume.folder(0, &[(name, 1)]);
        assert!(volume.refusal().contains("invalid name"), "{name:?}");
    }
    // The folder itself and its parent are no entries.
    let mut volume = Builder::new(12, true);
    volume.folder(0, &[(b".", 0), (b"..", 0)]);
    assert_eq!(volume.paths(), [""; 0]);
}

#[test]
fn folders_that_loop_are_refused() {
    for mut volume in volumes() {
        volume.inode(DIR, LOCAL, 0, &[]);
        volume.inode(DIR, LOCAL, 0, &[]);
        // In itself, the root in a folder, twice.
        for (first, second) in [
            (vec![(&b"a"[..], 1)], vec![(&b"a"[..], 1)]),
            (vec![(b"a", 1)], vec![(b"root", 0)]),
            (vec![(b"a", 1), (b"b", 1)], vec![]),
        ] {
            volume.folder(0, &first);
            volume.folder(1, &second);
            assert!(volume.refusal().contains("more than once"));
        }
    }
}

#[test]
fn scans_are_bounded() {
    let mut volume = Builder::new(12, true);
    volume.inode(FILE, LOCAL, 0, &[]);
    for index in 2..10 {
        volume.inode(DIR, LOCAL, 0, &[]);
        volume.folder(index, &[(b"d", index + 1)]);
    }
    volume.inode(DIR, LOCAL, 0, &[]);
    volume.folder(10, &[]);
    volume.folder(0, &[(b"d", 2)]);
    let limits = |max_entries, max_depth| ScanLimits {
        max_entries,
        max_depth,
    };
    assert_eq!(volume.scan_within(limits(100, 9)).unwrap().len(), 9);
    let error = volume.scan_within(limits(100, 5)).unwrap_err();
    assert!(error.to_string().contains("too deeply"), "{error}");
    // One folder block mapped again and again.
    let mut volume = Builder::new(12, true);
    volume.inode(FILE, LOCAL, 0, &[]);
    let fork: Vec<u8> = (0..15).flat_map(|at| extent(at, 30, 1, false)).collect();
    volume.inode(DIR, EXTENTS, 15 * 4096, &fork);
    volume.folder_block(30, 2, &[(&b"file"[..], 1); 100]);
    volume.folder(0, &[(b"dir", 2)]);
    let error = volume.scan_within(limits(500, 9)).unwrap_err();
    assert!(error.to_string().contains("entry limit"), "{error}");
    // Cancelled.
    let cancel = CancelToken::default();
    cancel.cancel();
    let result = volume.open().unwrap().scan(
        &mut Cursor::new(&volume.bytes),
        limits(100, 9),
        &cancel,
        &mut |_| Ok(()),
    );
    assert!(matches!(result, Err(DiskError::Cancelled)));
}

#[test]
fn extent_lists_are_checked() {
    for mut volume in volumes() {
        volume.inode(FILE, EXTENTS, 100_000, &extent(0, 40, 1, false));
        volume.folder(0, &[(b"file", 1)]);
        assert!(volume.read("file").is_ok());
        let at = volume.core();
        for (fork, count) in [
            // Past the end of the group, across it, in another one.
            (extent(0, BLOCKS, 1, false).to_vec(), 1),
            (extent(0, BLOCKS - 1, 2, false).to_vec(), 1),
            (extent(0, 1 << 8, 1, false).to_vec(), 1),
            (extent(0, (1 << 52) - 1, 1, false).to_vec(), 1),
            // Empty, not in order, one over another.
            (extent(0, 40, 0, false).to_vec(), 1),
            (
                [extent(2, 40, 1, false), extent(0, 40, 1, false)].concat(),
                2,
            ),
            (
                [extent(0, 40, 2, false), extent(1, 40, 1, false)].concat(),
                2,
            ),
            // More than fit.
            (Vec::new(), u32::MAX),
            (Vec::new(), 1000),
        ] {
            let mut volume = volume.clone();
            volume.patch(1, at, &fork);
            volume.patch(1, 76, &count.to_be_bytes());
            let error = volume.read("file").unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{fork:?}");
        }
    }
}

#[test]
fn extent_trees_are_checked() {
    for v5 in [false, true] {
        // The body of a block with one key, and its pointer in the second half.
        let node = |child: u64| {
            let room = (4096 - if v5 { 72 } else { 24 }) / 16;
            let mut body = vec![0; room * 16];
            body[room * 8..room * 8 + 8].copy_from_slice(&child.to_be_bytes());
            body
        };
        let file = |level: u16, edit: &dyn Fn(&mut Builder)| {
            let mut volume = Builder::new(12, v5);
            let fork = volume.tree_root(level, 30);
            volume.inode(FILE, TREE, 8192, &fork);
            volume.folder(0, &[(b"file", 1)]);
            volume.bytes[40 * 4096..42 * 4096].fill(b'y');
            volume.tree_block(31, 1, 0, 1, &extent(0, 40, 2, false));
            volume.tree_block(30, 1, 1, 1, &node(31));
            edit(&mut volume);
            volume.read("file")
        };
        assert_eq!(file(2, &|_| {}).unwrap(), vec![b'y'; 8192]);
        // A root of another level than its child's.
        for level in [0, 1, 3, 12, 13, u16::MAX] {
            assert!(file(level, &|_| {}).is_err(), "{level}");
        }
        let edits: [&dyn Fn(&mut Builder); 8] = [
            // A leaf where a node should be, a node that is its own child, and
            // a child outside the volume.
            &|volume| {
                let fork = volume.tree_root(2, 31);
                let at = volume.core();
                volume.patch(1, at, &fork);
            },
            &|volume| {
                volume.tree_block(30, 1, 1, 1, &node(30));
            },
            &|volume| {
                let fork = volume.tree_root(2, u64::MAX);
                let at = volume.core();
                volume.patch(1, at, &fork);
            },
            // Counts.
            &|volume| volume.tree_block(31, 1, 0, 0, &[]),
            &|volume| volume.tree_block(31, 1, 0, u16::MAX, &[]),
            &|volume| volume.tree_block(30, 1, 1, u16::MAX, &[]),
            // Extents that are not in order.
            &|volume| {
                let body = [extent(1, 40, 1, false), extent(0, 40, 1, false)].concat();
                volume.tree_block(31, 1, 0, 2, &body);
            },
            &|volume| volume.put(31 * 4096, b"XXXX"),
        ];
        for (index, edit) in edits.into_iter().enumerate() {
            assert!(file(2, edit).is_err(), "{v5}: {index}");
        }
        if v5 {
            assert!(
                file(2, &|volume| {
                    volume.tree_block(31, 0, 0, 1, &extent(0, 40, 2, false));
                })
                .is_err()
            );
        }
        // Too many children in the root.
        assert!(
            file(2, &|volume| {
                let at = volume.core() + 2;
                volume.patch(1, at, &[0xFF, 0xFF]);
            })
            .is_err()
        );
    }
}

#[test]
fn a_huge_sparse_file_is_listed() {
    for mut volume in volumes() {
        volume.inode(FILE, EXTENTS, i64::MAX.unsigned_abs(), &[]);
        volume.folder(0, &[(b"file", 1)]);
        assert_eq!(volume.scan().unwrap()[0].size, i64::MAX.unsigned_abs());
        assert!(volume.read("file").unwrap().iter().all(|byte| *byte == 0));
        volume.patch(1, 56, &u64::MAX.to_be_bytes());
        assert!(volume.refusal().contains("inode is damaged"));
    }
}

/// A leaf of attributes in block `block` of the inode 1: entries of flags,
/// name and value, and the number of the next leaf.
fn leaf(volume: &mut Builder, block: u64, next: u32, entries: &[(u8, &[u8], &[u8])]) {
    let (header, count_at) = if volume.v5 { (80, 56) } else { (32, 12) };
    let at = block as usize * volume.block;
    volume.put(at, &next.to_be_bytes());
    volume.put(
        at + 8,
        if volume.v5 {
            &[0x3B, 0xEE]
        } else {
            &[0xFB, 0xEE]
        },
    );
    volume.put(at + count_at, &(entries.len() as u16).to_be_bytes());
    let mut place = volume.block;
    for (index, (flags, name, value)) in entries.iter().enumerate() {
        let mut data = Vec::new();
        if flags & 1 != 0 {
            data.extend((value.len() as u16).to_be_bytes());
            data.push(name.len() as u8);
        } else {
            // The value is a block and a size.
            data.extend(*value);
            data.push(name.len() as u8);
        }
        data.extend(*name);
        if flags & 1 != 0 {
            data.extend(*value);
        }
        place -= data.len().next_multiple_of(4);
        volume.put(at + place, &data);
        let entry = at + header + index * 8;
        volume.put(entry + 4, &(place as u16).to_be_bytes());
        volume.put(entry + 6, &[*flags]);
    }
    volume.describe(block, volume.block, 1, [12, 16, 32, 48]);
}

fn with_attributes(v5: bool, blocks: u64) -> Builder {
    let mut volume = Builder::new(12, v5);
    volume.inode(FILE, EXTENTS, 0, &[]);
    volume.attributes(1, 60, blocks);
    volume
}

#[test]
fn attributes_in_leaves_are_read_within_bounds() {
    for v5 in [false, true] {
        let mut volume = with_attributes(v5, 2);
        leaf(
            &mut volume,
            60,
            1,
            &[
                (1, b"one", b"1"),
                (3, b"two", b"2"),
                (0x81, b"half", b"x"),
                (9, b"parent", b"x"),
            ],
        );
        leaf(
            &mut volume,
            61,
            0,
            &[(5, b"three", b"3"), (1, b"one", b"4")],
        );
        let extended = volume.extended(1).unwrap();
        let names: Vec<_> = extended
            .xattrs()
            .iter()
            .map(|xattr| (xattr.name.as_str(), xattr.value.as_slice()))
            .collect();
        assert_eq!(
            names,
            [
                ("user.one", &b"1"[..]),
                ("trusted.two", b"2"),
                ("security.three", b"3")
            ]
        );
        // The second one of a name.
        assert_eq!(extended.omitted_xattrs(), ["user.one"]);

        // A value larger than any that is read is named, not read.
        leaf(
            &mut volume,
            60,
            0,
            &[(0, b"huge", &[0, 0, 0, 9, 0xFF, 0xFF, 0xFF, 0xFF])],
        );
        let extended = volume.extended(1).unwrap();
        assert_eq!(extended.xattrs(), []);
        assert_eq!(extended.omitted_xattrs(), ["user.huge"]);
    }
}

#[test]
fn damaged_attributes_are_refused() {
    for v5 in [false, true] {
        let entry: (u8, &[u8], &[u8]) = (1, b"one", b"1");
        let edits: [&dyn Fn(&mut Builder); 7] = [
            // Leaves in a circle: the first one again, the second again.
            &|volume| {
                leaf(volume, 60, 1, &[entry]);
                leaf(volume, 61, 1, &[entry]);
            },
            // The next one is a hole.
            &|volume| leaf(volume, 60, 9, &[entry]),
            // More entries than fit; an entry over the header, and one past
            // the end.
            &|volume| {
                let count = 60 * 4096 + if v5 { 56 } else { 12 };
                volume.put(count, &[0xFF, 0xFF]);
                volume.sign(60 * 4096, 4096, 12);
            },
            &|volume| {
                volume.put(60 * 4096 + if v5 { 84 } else { 36 }, &[0, 1]);
                volume.sign(60 * 4096, 4096, 12);
            },
            &|volume| {
                volume.put(60 * 4096 + if v5 { 84 } else { 36 }, &[0x0F, 0xFE]);
                volume.sign(60 * 4096, 4096, 12);
            },
            // An index node whose first child is itself.
            &|volume| {
                volume.bytes[60 * 4096..61 * 4096].fill(0);
                volume.put(
                    60 * 4096 + 8,
                    if v5 { &[0x3E, 0xBE] } else { &[0xFE, 0xBE] },
                );
                volume.put(60 * 4096 + if v5 { 56 } else { 12 }, &[0, 1]);
                volume.describe(60, 4096, 1, [12, 16, 32, 48]);
            },
            // The value lies in a hole.
            &|volume| leaf(volume, 60, 0, &[(0, b"far", &[0, 0, 0, 9, 0, 0, 0, 5])]),
        ];
        for (index, edit) in edits.into_iter().enumerate() {
            let mut volume = with_attributes(v5, 2);
            leaf(&mut volume, 60, 0, &[entry]);
            assert_eq!(volume.extended(1).unwrap().xattrs().len(), 1);
            edit(&mut volume);
            let error = volume.extended(1).unwrap_err();
            assert!(is_damage(&error), "{v5}: {index}: {error}");
        }
    }
    // Short lists: longer than the inode, entries past the end.
    for head in [[0xFF, 0xFF, 1, 0], [0, 8, 9, 0], [0, 2, 1, 0]] {
        let mut volume = with_attributes(true, 1);
        volume.patch(1, 83, &[LOCAL]);
        volume.patch(1, volume.core() + 64, &head);
        assert!(is_damage(&volume.extended(1).unwrap_err()), "{head:?}");
    }
}

#[test]
fn a_volume_whose_log_was_not_replayed_leaves_out_what_does_not_fit() {
    for mut volume in volumes() {
        volume.inode(FILE, LOCAL, 0, &[]);
        // Deleted, damaged, and a folder in two places.
        volume.inode(0, LOCAL, 0, &[]);
        volume.inode(FILE, 9, 0, &[]);
        volume.inode(DIR, LOCAL, 0, &[]);
        volume.folder(4, &[(b"inside", 1)]);
        // A folder whose block is another one's.
        volume.inode(DIR, EXTENTS, volume.block as u64, &extent(0, 100, 1, false));
        for (name, index) in [
            (&b"deleted"[..], 2),
            (b"damaged", 3),
            (b"never written", 60),
            (b"again", 4),
            (b"broken", 5),
        ] {
            volume.folder(0, &[(b"file", 1), (b"folder", 4), (name, index)]);
            let name = String::from_utf8_lossy(name);
            assert!(volume.scan().is_err(), "{name}");
            let dirty = volume.clone().dirty();
            let mut paths = dirty.paths();
            if name == "again" {
                // One of its two places, with what is in it.
                assert_eq!(paths.len(), 3);
                continue;
            }
            if name == "broken" {
                assert_eq!(paths.remove(0), "broken");
            }
            assert_eq!(paths, ["file", "folder", "folder/inside"], "{name}");
        }
    }
}

#[test]
fn the_state_of_the_log_is_noted() {
    let notes = |volume: &Builder| {
        XfsDriver.notes(&mut Cursor::new(&volume.bytes), volume.bytes.len() as u64)
    };
    for volume in volumes() {
        // Never written.
        assert_eq!(notes(&volume), [""; 0]);
        let mut dirty = volume.clone().dirty();
        let found = notes(&dirty);
        assert!(found[0].starts_with("Not cleanly unmounted"), "{found:?}");
        // An unmount record: one operation with its flag.
        let at = LOG as usize * dirty.block;
        dirty.put(at + 40, &1_u32.to_be_bytes());
        dirty.put(at + 512 + 9, &[0x20]);
        assert_eq!(notes(&dirty), [""; 0]);
        // The end of the log in its second round: the unmount record is
        // followed by a record of the first.
        let units = 2 * dirty.block / 512;
        for unit in 0..units {
            let cycle: u32 = if unit < 2 { 2 } else { 1 };
            let field = if unit == 0 { 4 } else { 0 };
            dirty.put(at + unit * 512 + field, &cycle.to_be_bytes());
        }
        if units > 2 {
            assert_eq!(notes(&dirty), [""; 0]);
        }
        dirty.put(at + 512 + 9, &[0]);
        assert_eq!(notes(&dirty).len(), 1);
        let external = volume.superblock(48, &[0; 8]);
        let found = notes(&external);
        assert!(found[0].contains("another device"), "{found:?}");
    }
}
