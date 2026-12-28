//! `ESXi` snapshot extents: the generated chain of the fixtures (vmfsSparse
//! over a flat base, seSparse over that) against the digests of
//! `qemu-img convert -O raw`, images built here with every grain state read
//! through their parents, refused writes and extents opened alone, and
//! damaged headers, directories and tables.
#![allow(clippy::cast_possible_truncation)]

use std::fs;
use std::io::Read;
use std::path::Path;

use proptest::prelude::*;

use super::super::container::ContainerInput;
use super::super::device::{Backing, Extent, FileAccess, WriteSupport};
use super::super::diagnosis::{Category, Item, classify};
use super::super::parent::{assemble, resolve};
use super::super::test_fixtures as fixtures;
use super::super::vm_builder::{self as builder, BuiltEsx, EsxGrain, sesparse_field as field};
use super::super::vmdk::{ESX_EXTENT_MESSAGE, ESX_WRITE_MESSAGE, SECTOR};
use super::super::{CONTAINERS, ContainerKind, Disk, DiskError, Siblings, probe_file};
use super::JOURNAL_MESSAGE;
use crate::vfs::{CancelToken, ReadSeek};

const KIND: ContainerKind = ContainerKind::VMDK;
/// The disks built here: 20 MiB (ten vmfsSparse grain tables of 2 MiB, two
/// seSparse ones of 16 MiB).
const DISK: usize = 20 << 20;
const CAPACITY: u64 = DISK as u64 / SECTOR;

fn open_alone(path: &Path) -> Result<Disk, DiskError> {
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let siblings = Siblings::of(path);
    KIND.container().open(&mut ContainerInput {
        image: &mut file,
        len,
        siblings: siblings.as_ref(),
    })
}

fn open_chain(path: &Path) -> Result<Disk, DiskError> {
    let disk = open_alone(path)?;
    let chain = resolve(&disk, Some(path), CONTAINERS, &CancelToken::default())?;
    Ok(assemble(disk, chain))
}

fn read_chain(path: &Path) -> std::io::Result<Vec<u8>> {
    let disk = open_chain(path).map_err(std::io::Error::other)?;
    let mut bytes = Vec::new();
    disk.reader(fs::File::open(path)?).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn sha256(data: &[u8]) -> String {
    use sha2::Digest;
    use std::fmt::Write as _;
    sha2::Sha256::digest(data)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The SHA-256 of `qemu-img convert -O raw` of the fixture `name`.
fn digest(name: &str) -> &'static str {
    include_str!("../../../tests/fixtures/vdisk/esx-chain.sha256")
        .lines()
        .filter_map(|line| line.split_once("  "))
        .find(|(_, file)| *file == name)
        .map_or_else(|| panic!("no digest of {name}"), |(digest, _)| digest)
}

/// The bytes 0, 1, 2 … (mod 251).
fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|n| (n % 251) as u8).collect()
}

/// A descriptor: CID `own`, parent CID `parent` (with the hint `base.vmdk`
/// unless it is `ffffffff`), `create_type` and one extent line.
fn descriptor(own: &str, parent: &str, create_type: &str, extent: &str) -> String {
    let text = builder::vmdk_descriptor(create_type, parent, &[extent]).replacen(
        "CID=12345678",
        &format!("CID={own}"),
        1,
    );
    if parent == "ffffffff" {
        text
    } else {
        text.replace(
            "createType=",
            "parentFileNameHint=\"base.vmdk\"\ncreateType=",
        )
    }
}

/// Whether a snapshot extent is vmfsSparse or seSparse.
#[derive(Clone, Copy, Debug)]
enum Kind {
    Vmfs,
    Se,
}

impl Kind {
    fn grain(self) -> usize {
        match self {
            Self::Vmfs => 512,
            Self::Se => 4096,
        }
    }

    fn build(self, grains: &[(u64, EsxGrain)]) -> BuiltEsx {
        match self {
            Self::Vmfs => builder::vmdk_cowd(CAPACITY, grains),
            Self::Se => builder::vmdk_sesparse(CAPACITY, grains),
        }
    }

    /// The descriptor of `child.vmdk`, whose extent is `child-extent.vmdk`.
    fn descriptor(self, parent: &str) -> String {
        let (create_type, extent) = match self {
            Self::Vmfs => ("vmfsSparse", "VMFSSPARSE"),
            Self::Se => ("seSparse", "SESPARSE"),
        };
        descriptor(
            "abcdef01",
            parent,
            create_type,
            &format!("RW {CAPACITY} {extent} \"child-extent.vmdk\""),
        )
    }
}

/// A folder with `base.vmdk` (a "vmfs" descriptor of the flat extent
/// `base-flat.vmdk`: the pattern disk, CID 12345678) and the snapshot
/// `child.vmdk` of kind `kind` with `extent`, whose parent CID is `parent`.
fn folder(kind: Kind, extent: &[u8], parent: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let base = descriptor(
        "12345678",
        "ffffffff",
        "vmfs",
        &format!("RW {CAPACITY} VMFS \"base-flat.vmdk\""),
    );
    fs::write(dir.path().join("base.vmdk"), base).unwrap();
    fs::write(dir.path().join("base-flat.vmdk"), pattern(DISK)).unwrap();
    fs::write(dir.path().join("child.vmdk"), kind.descriptor(parent)).unwrap();
    fs::write(dir.path().join("child-extent.vmdk"), extent).unwrap();
    dir
}

/// `grains` applied to the pattern disk.
fn expected(kind: Kind, grains: &[(u64, EsxGrain)]) -> Vec<u8> {
    let mut disk = pattern(DISK);
    let size = kind.grain();
    for (grain, state) in grains {
        let at = *grain as usize * size;
        match state {
            EsxGrain::Data(data) => disk[at..at + size].copy_from_slice(data),
            EsxGrain::Zero | EsxGrain::Unmapped => disk[at..at + size].fill(0),
        }
    }
    disk
}

/// Every image file of a map is this one file.
struct Files<'a>(&'a mut fs::File);

impl FileAccess for Files<'_> {
    fn file(&mut self, _: u32) -> std::io::Result<&mut dyn ReadSeek> {
        Ok(self.0)
    }
}

/// The extent at `offset` of the child in `dir`, opened alone.
fn extent_at(dir: &Path, offset: u64) -> std::io::Result<Extent> {
    let disk = open_alone(&dir.join("child.vmdk")).unwrap();
    let mut file = fs::File::open(dir.join("child-extent.vmdk")).unwrap();
    disk.map().extent(offset, &mut Files(&mut file))
}

#[test]
fn the_generated_esx_chain_reads_like_qemu_img_convert() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "esx-base.vmdk",
        "esx-base-000001.vmdk",
        "esx-base-000001-delta.vmdk",
        "esx-base-000002.vmdk",
        "esx-base-000002-sesparse.vmdk",
    ] {
        fs::write(dir.path().join(name), fixtures::vdisk(name)).unwrap();
    }
    fs::write(
        dir.path().join("esx-base-flat.vmdk"),
        fixtures::vdisk("gpt-fat.img"),
    )
    .unwrap();
    for name in ["esx-base-000001.vmdk", "esx-base-000002.vmdk"] {
        let path = dir.path().join(name);
        assert_eq!(sha256(&read_chain(&path).unwrap()), digest(name), "{name}");
        assert!(matches!(
            open_alone(&path).unwrap().write_support(),
            WriteSupport::ReadOnly(ESX_WRITE_MESSAGE)
        ));
    }
    // The newest snapshot opens at its newest state, through both parents.
    let newest = open_chain(&dir.path().join("esx-base-000002.vmdk")).unwrap();
    let names: Vec<_> = newest
        .chain()
        .iter()
        .map(|entry| entry.path.file_name().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["esx-base-000001.vmdk", "esx-base.vmdk"]);
    let bytes = read_chain(&dir.path().join("esx-base-000002.vmdk")).unwrap();
    // The seSparse zero and unmapped grains over the vmfsSparse ones.
    let mib3 = 3 << 20;
    assert!(bytes[mib3..mib3 + 40 * 1024].iter().all(|b| *b == 0));
    assert!(
        bytes[mib3 + 40 * 1024..mib3 + 64 * 1024]
            .iter()
            .all(|b| *b == 0x22)
    );
    // Part of a grain written: the rest from the parents (zeros), and the
    // grain before it of the vmfsSparse snapshot.
    let at = 3204 * 1024;
    assert!(bytes[at..at + 512].iter().all(|b| *b == 0x55));
    assert!(bytes[at + 512..at + 4096].iter().all(|b| *b == 0));
    assert!(bytes[at - 4096..at].iter().all(|b| *b == 0x33));
    // The extents themselves are not images.
    for name in [
        "esx-base-000001-delta.vmdk",
        "esx-base-000002-sesparse.vmdk",
    ] {
        let path = dir.path().join(name);
        assert_eq!(probe_file(&path), Some(KIND));
        let Err(error) = open_alone(&path) else {
            panic!("{name} opened alone");
        };
        assert_eq!(error.to_string(), ESX_EXTENT_MESSAGE);
        let refusal = classify(&error);
        assert_eq!(refusal.category, Category::Features);
        assert_eq!(
            refusal.items,
            [Item::named(
                "VMDK ESXi snapshot extent (seSparse, vmfsSparse) opened without its descriptor"
            )]
        );
    }
}

fn is_image_at(extent: &Extent, at: usize) -> bool {
    matches!(extent.backing, Backing::Image { offset, .. } if offset == at as u64)
}

#[test]
fn vmfs_sparse_grains_read_through_the_parent() {
    let data = |byte: u8| EsxGrain::Data(vec![byte; 512]);
    // Stored in this order: grains 3 and 4 follow each other in the file.
    let grains = [
        (5, data(0xA1)),
        (3, data(0xB2)),
        (4, data(0xC3)),
        (4096 + 7, data(0xD4)),
    ];
    let built = Kind::Vmfs.build(&grains);
    let dir = folder(Kind::Vmfs, &built.bytes, "12345678");
    let at = |grain: u64| grain * 512;
    let extent = extent_at(dir.path(), 0).unwrap();
    assert_eq!((extent.len, extent.backing), (3 * 512, Backing::Parent));
    let extent = extent_at(dir.path(), at(3) + 10).unwrap();
    assert_eq!(extent.len, 2 * 512 - 10, "grains 3 and 4 in one run");
    assert!(is_image_at(&extent, built.grains[1].1 + 10));
    let extent = extent_at(dir.path(), at(5)).unwrap();
    assert_eq!(extent.len, 512, "grain 6 is unallocated");
    assert!(is_image_at(&extent, built.grains[0].1));
    // A table without grains: the parent's, to the end of the table.
    let extent = extent_at(dir.path(), at(2 * 4096 + 1)).unwrap();
    assert_eq!((extent.len, extent.backing), (4095 * 512, Backing::Parent));
    let child = dir.path().join("child.vmdk");
    assert!(read_chain(&child).unwrap() == expected(Kind::Vmfs, &grains));
    // Without a parent, unallocated grains are zeros.
    let alone = folder(Kind::Vmfs, &built.bytes, "ffffffff");
    let bytes = read_chain(&alone.path().join("child.vmdk")).unwrap();
    assert!(bytes[..3 * 512].iter().all(|b| *b == 0));
    assert!(bytes[3 * 512..4 * 512].iter().all(|b| *b == 0xB2));
}

#[test]
fn sesparse_grain_states_read_like_qemu_reads_them() {
    let data = |byte: u8| EsxGrain::Data(vec![byte; 4096]);
    let grains = [
        (9, data(0xA1)),
        (2, EsxGrain::Zero),
        (3, EsxGrain::Unmapped),
        (4, EsxGrain::Zero),
        (7, data(0xB2)),
        (8, data(0xC3)),
        (4096 + 1, data(0xD4)),
    ];
    let built = Kind::Se.build(&grains);
    let dir = folder(Kind::Se, &built.bytes, "12345678");
    let at = |grain: u64| grain * 4096;
    let extent = extent_at(dir.path(), 0).unwrap();
    assert_eq!((extent.len, extent.backing), (2 * 4096, Backing::Parent));
    // Zero and unmapped grains read as zeros, in one run.
    let extent = extent_at(dir.path(), at(2) + 1).unwrap();
    assert_eq!((extent.len, extent.backing), (3 * 4096 - 1, Backing::Zero));
    let extent = extent_at(dir.path(), at(7)).unwrap();
    assert_eq!(extent.len, 2 * 4096, "grains 7 and 8 in one run");
    assert!(is_image_at(&extent, built.grains[1].1));
    let extent = extent_at(dir.path(), at(9)).unwrap();
    assert!(is_image_at(&extent, built.grains[0].1));
    // The second table: its grain 0 unallocated.
    let extent = extent_at(dir.path(), at(4096)).unwrap();
    assert_eq!((extent.len, extent.backing), (4096, Backing::Parent));
    let child = dir.path().join("child.vmdk");
    assert!(read_chain(&child).unwrap() == expected(Kind::Se, &grains));
    assert!(matches!(
        open_alone(&child).unwrap().write_support(),
        WriteSupport::ReadOnly(ESX_WRITE_MESSAGE)
    ));
    // An extent without tables reads through to the end of each table.
    let empty = Kind::Se.build(&[]);
    let dir = folder(Kind::Se, &empty.bytes, "12345678");
    let extent = extent_at(dir.path(), at(5)).unwrap();
    assert_eq!((extent.len, extent.backing), (at(4091), Backing::Parent));
    assert!(read_chain(&dir.path().join("child.vmdk")).unwrap() == pattern(DISK));
}

/// The child in a folder with `extent`, opened alone.
fn open_extent(kind: Kind, extent: &[u8]) -> Result<Disk, DiskError> {
    let dir = folder(kind, extent, "12345678");
    open_alone(&dir.path().join("child.vmdk"))
}

fn put(bytes: &mut [u8], at: usize, value: u64, width: usize) {
    bytes[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
}

type Damage = Box<dyn Fn(&mut Vec<u8>)>;

fn check_refusals(kind: Kind, built: &BuiltEsx, cases: Vec<(&str, Damage)>) {
    for (expected, damage) in cases {
        let mut bytes = built.bytes.clone();
        damage(&mut bytes);
        let error = open_extent(kind, &bytes).map(|_| ()).unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
}

#[test]
fn damaged_vmfs_sparse_headers_are_refused() {
    let built = Kind::Vmfs.build(&[(1, EsxGrain::Data(vec![1; 512]))]);
    let gt = built.gts[0].1;
    let max = u64::from(u32::MAX);
    let cases: Vec<(&str, Damage)> = vec![
        (
            "unsupported vmfsSparse version",
            Box::new(|b| put(b, 4, 2, 4)),
        ),
        (
            "unsupported vmfsSparse grain size",
            Box::new(|b| put(b, 16, 3, 4)),
        ),
        (
            "unsupported vmfsSparse grain size",
            Box::new(|b| put(b, 16, 0, 4)),
        ),
        (
            "unsupported vmfsSparse grain size",
            Box::new(|b| put(b, 16, 1 << 30, 4)),
        ),
        (
            "the vmfsSparse grain directory is too small for the disk",
            Box::new(|b| put(b, 24, 9, 4)),
        ),
        (
            "the vmfsSparse grain directory overlaps its header",
            Box::new(|b| put(b, 20, 3, 4)),
        ),
        (
            "the VMDK grain directory lies outside the image",
            Box::new(move |b| put(b, 20, max, 4)),
        ),
        // The largest disk with grains of one sector: a grain directory of
        // 4 MiB that the file does not hold (and that is not allocated).
        (
            "the VMDK grain directory lies outside the image",
            Box::new(move |b| {
                put(b, 12, max, 4);
                put(b, 24, max, 4);
            }),
        ),
        (
            "a VMDK grain table lies outside the image",
            Box::new(move |b| put(b, 4 * 512, max, 4)),
        ),
        (
            "a VMDK grain table lies outside the image",
            Box::new(move |b| b.truncate(gt + 100)),
        ),
        (
            "a VMDK grain table overlaps the grain directory",
            Box::new(|b| put(b, 4 * 512, 4, 4)),
        ),
        (
            "disk image data lies outside the image",
            Box::new(|b| b.truncate(100)),
        ),
        (
            "a VMDK extent is smaller than its descriptor says",
            Box::new(|b| put(b, 12, CAPACITY - 1, 4)),
        ),
        (
            "not a VMDK sparse extent",
            Box::new(|b| b[..4].copy_from_slice(b"KDMW")),
        ),
    ];
    check_refusals(Kind::Vmfs, &built, cases);
    // A larger declared directory is read only as far as the disk needs it.
    let mut bytes = built.bytes.clone();
    put(&mut bytes, 24, max, 4);
    assert!(open_extent(Kind::Vmfs, &bytes).is_ok());
}

#[test]
fn damaged_vmfs_sparse_grains_fail_to_read() {
    let built = Kind::Vmfs.build(&[(1, EsxGrain::Data(vec![1; 512]))]);
    let entry = built.entry(1, 4);
    for (sector, expected) in [
        (1, "a VMDK grain lies in the headers of the image"),
        (4, "a VMDK grain lies in the headers of the image"),
        (u64::from(u32::MAX), "a VMDK grain lies outside the image"),
    ] {
        let mut bytes = built.bytes.clone();
        put(&mut bytes, entry, sector, 4);
        let dir = folder(Kind::Vmfs, &bytes, "12345678");
        let error = extent_at(dir.path(), 512).unwrap_err();
        assert_eq!(error.to_string(), expected);
        assert!(read_chain(&dir.path().join("child.vmdk")).is_err());
    }
}

#[test]
fn damaged_sesparse_headers_are_refused() {
    let built = Kind::Se.build(&[(1, EsxGrain::Data(vec![1; 4096]))]);
    let gt = built.gts[0].1;
    let gd = built.gd;
    let gd_sector = (gd / 512) as u64;
    let cases: Vec<(&str, Damage)> = vec![
        (
            "not a seSparse extent",
            Box::new(|b| put(b, 0, 0xCAFE_BABF, 8)),
        ),
        (
            "unsupported seSparse version",
            Box::new(|b| put(b, field::VERSION, 0x1_0000_0001, 8)),
        ),
        (
            "unsupported seSparse grain size",
            Box::new(|b| put(b, field::GRAIN, 16, 8)),
        ),
        (
            "unsupported seSparse grain table size",
            Box::new(|b| put(b, field::GT_SIZE, 128, 8)),
        ),
        (
            "unsupported seSparse header flags",
            Box::new(|b| put(b, field::FLAGS, 1, 8)),
        ),
        (
            "unsupported seSparse header flags",
            Box::new(|b| put(b, 56, 1, 8)),
        ),
        (
            "unsupported seSparse header flags",
            Box::new(|b| b[511] = 1),
        ),
        (
            "the seSparse volatile header is damaged",
            Box::new(|b| put(b, 512, 0xCAFE_BABE, 8)),
        ),
        (JOURNAL_MESSAGE, Box::new(|b| put(b, 512 + 24, 1, 8))),
        (
            "the seSparse header is damaged",
            Box::new(|b| put(b, field::VOLATILE_AT, 0, 8)),
        ),
        (
            "disk image data lies outside the image",
            Box::new(|b| put(b, field::VOLATILE_AT, 1 << 40, 8)),
        ),
        (
            "the seSparse header is damaged",
            Box::new(|b| put(b, field::GD_SIZE, u64::MAX, 8)),
        ),
        (
            "the VMDK disk is too large",
            Box::new(|b| put(b, field::CAPACITY, u64::MAX, 8)),
        ),
        (
            "the disk image block table is too large",
            Box::new(|b| put(b, field::CAPACITY, (1 << 50) - 1, 8)),
        ),
        // A disk of 2^36 sectors needs a grain directory of 16 MiB, more
        // than its declared size and the file.
        (
            "the seSparse grain directory is too small for the disk",
            Box::new(|b| put(b, field::CAPACITY, 1 << 36, 8)),
        ),
        (
            "the VMDK grain directory lies outside the image",
            Box::new(|b| {
                put(b, field::CAPACITY, 1 << 36, 8);
                put(b, field::GD_SIZE, 1 << 20, 8);
                put(b, field::GT_AT, (1 << 20) + 4, 8);
                put(b, field::GRAINS_AT, 1 << 40, 8);
            }),
        ),
        (
            "the seSparse grain directory, grain tables and grains overlap",
            Box::new(move |b| put(b, field::GT_AT, gd_sector, 8)),
        ),
        (
            "the seSparse grain directory, grain tables and grains overlap",
            Box::new(|b| put(b, field::GD_AT, 1, 8)),
        ),
        (
            "the seSparse grain directory, grain tables and grains overlap",
            Box::new(move |b| put(b, field::GRAINS_AT, gd_sector + 1, 8)),
        ),
        (
            "a seSparse grain directory entry is damaged",
            Box::new(move |b| put(b, gd, 0x2000_0000_0000_0000, 8)),
        ),
        (
            "a VMDK grain table lies outside the grain table area",
            Box::new(move |b| put(b, gd, 0x1000_0000_0000_0002, 8)),
        ),
        (
            "a VMDK grain table lies outside the image",
            Box::new(move |b| b.truncate(gt + 32767)),
        ),
        (
            "disk image data lies outside the image",
            Box::new(|b| b.truncate(511)),
        ),
        (
            "a VMDK extent is smaller than its descriptor says",
            Box::new(|b| put(b, field::CAPACITY, CAPACITY - 8, 8)),
        ),
    ];
    check_refusals(Kind::Se, &built, cases);
    // A dirty journal is an unsupported feature, not damage.
    let mut bytes = built.bytes.clone();
    put(&mut bytes, 512 + 24, 1, 8);
    let refusal = classify(&open_extent(Kind::Se, &bytes).map(|_| ()).unwrap_err());
    assert_eq!(refusal.category, Category::Features);
    assert_eq!(
        refusal.items,
        [Item::named("VMDK seSparse journal not replayed")]
    );
}

#[test]
fn damaged_sesparse_grain_entries_fail_to_read() {
    let built = Kind::Se.build(&[(1, EsxGrain::Data(vec![1; 4096]))]);
    let entry = built.entry(1, 8);
    for (value, expected) in [
        (
            0x4000_0000_0000_0000,
            "a seSparse grain table entry is damaged",
        ),
        (
            0xF000_0000_0000_0000,
            "a seSparse grain table entry is damaged",
        ),
        (
            0x0000_0000_0000_0001,
            "a seSparse grain table entry is damaged",
        ),
        (0x3000_0000_0000_0001, "a VMDK grain lies outside the image"),
        (0x3FFF_FFFF_FFFF_FFFF, "a VMDK grain lies outside the image"),
    ] {
        let mut bytes = built.bytes.clone();
        put(&mut bytes, entry, value, 8);
        let dir = folder(Kind::Se, &bytes, "12345678");
        let error = extent_at(dir.path(), 4096).unwrap_err();
        assert_eq!(error.to_string(), expected, "{value:x}");
        assert!(read_chain(&dir.path().join("child.vmdk")).is_err());
    }
    // A damaged entry after a grain ends a run only when it is reached.
    let mut bytes = built.bytes.clone();
    put(&mut bytes, entry + 8, 0x4000_0000_0000_0000, 8);
    let dir = folder(Kind::Se, &bytes, "12345678");
    assert!(extent_at(dir.path(), 4096).is_err());
    assert!(extent_at(dir.path(), 0).is_ok());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Random bytes in the headers, directories and tables of both kinds
    /// give an error or a disk that reads (through its parent) without
    /// panicking.
    #[test]
    fn damaged_esx_extents_are_contained(
        se in any::<bool>(),
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), 0_usize..4, any::<u64>()),
            1..6,
        ),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let kind = if se { Kind::Se } else { Kind::Vmfs };
        let size = kind.grain();
        let grains = [
            (1, EsxGrain::Data(vec![1; size])),
            (2, EsxGrain::Data(vec![2; size])),
            (4096 + 3, EsxGrain::Data(vec![3; size])),
        ];
        let built = kind.build(&grains);
        let mut bytes = built.bytes.clone();
        // The headers, the grain directory and the start of each table.
        let mut places = vec![(0, 64), (512, 64), (built.gd, 64)];
        places.extend(built.gts.iter().map(|(_, at)| (*at, 64)));
        for (place, which, value) in edits {
            let (start, len) = places[which % places.len()];
            let at = start + place.index(len);
            let end = (at + 8).min(bytes.len());
            let count = end.saturating_sub(at);
            bytes[at..end].copy_from_slice(&value.to_le_bytes()[..count]);
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len() + 1));
        }
        let dir = folder(kind, &bytes, "12345678");
        let child = dir.path().join("child.vmdk");
        if let Ok(disk) = open_chain(&child) {
            let mut reader = disk.reader(fs::File::open(&child).unwrap());
            let mut sink = vec![0; 1 << 20];
            let mut total = 0;
            while let Ok(count) = reader.read(&mut sink) {
                if count == 0 || total > DISK {
                    break;
                }
                total += count;
            }
            prop_assert!(total <= DISK);
        }
    }
}
