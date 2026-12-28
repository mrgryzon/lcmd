//! RAID, mirror, thin and snapshot volumes and PVs in sibling images: the
//! fixtures `lvm-raid.img` and `lvm-thin.img` written by `lvm_make.py`
//! (independently of this reader; thin metadata by `thin_restore`, checked
//! by `thin_check`), degraded and damaged copies of them, and refusals.
use std::io::{Cursor, Read};
use std::sync::Arc;

use super::label;
use super::thin::{BLOCK, NODE_XOR, checksum};
use super::{layout, text};
use crate::archive::vdisk::diagnosis::Category;
use crate::archive::vdisk::volume_manager::{GroupLayout, LogicalFacts, write_refusal};
use crate::archive::vdisk::{
    ContainerKind, DiskImage, FILE_SYSTEMS, FileSystem, Group, ScanLimits, Siblings, Volume,
    VolumeEntry, test_fixtures,
};
use crate::vfs::CancelToken;

/// The PVs of `lvm-raid.img` (partitions 1 to 4).
const RAID_PV: usize = 1_605_632;
fn raid_pv(number: usize) -> usize {
    (1 << 20) + number * RAID_PV
}
/// The PV of `lvm-thin.img`.
const THIN_PV: usize = 1 << 20;

fn open(bytes: &[u8]) -> DiskImage {
    DiskImage::open(Cursor::new(bytes), bytes.len() as u64, ContainerKind::RAW)
        .unwrap()
        .0
}

fn group(image: &DiskImage) -> Arc<Group> {
    image
        .volumes
        .iter()
        .find_map(|volume| volume.group.clone())
        .unwrap()
}

fn volume<'a>(group: &'a Group, name: &str) -> &'a Volume {
    group
        .volumes
        .iter()
        .find(|volume| {
            volume
                .logical
                .as_ref()
                .is_some_and(|facts| facts.name == name)
        })
        .unwrap_or_else(|| panic!("no volume {name}"))
}

/// The logical volume `name` of the group of `image`.
fn lv(image: &DiskImage, name: &str) -> Volume {
    volume(&group(image), name).clone()
}

/// The bytes of a logical volume of the image `bytes`.
fn lv_bytes(bytes: &[u8], image: &DiskImage, volume: &Volume) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    volume
        .reader(image.disk.reader(Cursor::new(bytes)))
        .read_to_end(&mut out)?;
    Ok(out)
}

/// Every file of a logical volume with its bytes, sorted by path.
fn files(bytes: &[u8], image: &DiskImage, volume: &Volume) -> Vec<(String, Vec<u8>)> {
    let mut disk = image.disk.reader(Cursor::new(bytes));
    let fs = volume.open_fs(&mut disk).unwrap().unwrap();
    let mut entries: Vec<VolumeEntry> = Vec::new();
    fs.scan(
        &mut volume.reader(&mut disk),
        ScanLimits {
            max_entries: 1000,
            max_depth: 8,
        },
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok(())
        },
    )
    .unwrap();
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries
        .into_iter()
        .filter(|entry| !entry.is_dir())
        .map(|entry| {
            let mut data = Vec::new();
            let reader = volume.reader_send(image.disk.reader(Cursor::new(bytes)));
            fs.open_file(Box::new(reader), entry.file, entry.size)
                .unwrap()
                .read_to_end(&mut data)
                .unwrap();
            (entry.path, data)
        })
        .collect()
}

/// `lvm_make.py`'s pattern: 4096-byte units starting "<name> <unit>\n",
/// filled with byte `(unit * 37 + 11) % 251 + 1`.
fn pattern(name: &str, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut unit = 0_usize;
    while out.len() < len {
        let head = format!("{name} {unit}\n");
        out.extend_from_slice(head.as_bytes());
        let fill = u8::try_from((unit * 37 + 11) % 251 + 1).unwrap();
        out.resize(out.len() + 4096 - head.len(), fill);
        unit += 1;
    }
    out.truncate(len);
    out
}

fn numbers() -> Vec<u8> {
    (1..=2000_u32)
        .flat_map(|n| format!("{n}\n").into_bytes())
        .collect()
}

/// The group layout of the PV at `start` of `bytes`.
fn pv_layout(bytes: &[u8], start: usize) -> GroupLayout {
    let mut pv = Cursor::new(&bytes[start..]);
    let len = (bytes.len() - start) as u64;
    let header = label::read_header(&mut pv, len).unwrap();
    let text = label::read_area(&mut pv, len, header.metadata[0], text::MAX_TEXT)
        .unwrap()
        .unwrap();
    layout(&text.text).unwrap()
}

/// Where the first byte of the linear volume `name` lies in `bytes` (whose
/// PVs start at `pvs`).
fn linear_at(bytes: &[u8], pvs: &[usize], name: &str) -> usize {
    let layout = pv_layout(bytes, pvs[0]);
    let lv = layout.volumes.iter().find(|lv| lv.name == name).unwrap();
    let segment = &lv.segments.as_ref().unwrap()[0];
    let (member, first) = segment.stripes[0];
    let data_start = layout.members[member].data_start;
    pvs[member] + usize::try_from(data_start + first * layout.extent_bytes).unwrap()
}

/// Asserts that `volume` was assembled: nothing refused it (a volume of
/// pattern bytes holds no file system, which is all it may say).
fn assert_assembled(volume: &Volume, what: &str) {
    assert!(volume.refusal.is_none(), "{what}: {:?}", volume.refusal);
    if volume.file_system == FileSystem::Unknown {
        assert_eq!(
            volume.unreadable.as_deref(),
            Some("the file system of this partition is not recognized"),
            "{what}"
        );
    } else {
        assert_eq!(volume.unreadable, None, "{what}");
    }
}

/// A damage case: what it is, how to damage the image at an offset, and the
/// expected message.
type Damage<'a> = (&'a str, fn(&mut [u8], usize), &'a str);
/// Damage to an image.
type DamageImage = dyn Fn(&mut [u8]);

fn raid_pvs() -> Vec<usize> {
    (0..4).map(raid_pv).collect()
}

const PATTERNS: [&str; 18] = [
    "pat_raid0",
    "pat_raid0_meta",
    "pat_raid1",
    "pat_raid10",
    "pat_raid4",
    "pat_raid5_n",
    "pat_raid5_ls",
    "pat_raid5_rs",
    "pat_raid5_la",
    "pat_raid5_ra",
    "pat_raid6_zr",
    "pat_raid6_nr",
    "pat_raid6_nc",
    "pat_raid6_n_6",
    "pat_raid6_ls_6",
    "pat_raid6_rs_6",
    "pat_raid6_la_6",
    "pat_raid6_ra_6",
];

#[test]
fn every_raid_and_mirror_type_reads_its_fixture() {
    let bytes = test_fixtures::vdisk("lvm-raid.img");
    let image = open(&bytes);
    let group = group(&image);
    // Legs, metadata volumes and logs are hidden.
    assert_eq!(group.volumes.len(), PATTERNS.len() + 6);
    for name in PATTERNS.iter().chain(&["pat_mirror", "linear3"]) {
        let volume = volume(&group, name);
        assert_assembled(volume, name);
        let data = lv_bytes(&bytes, &image, volume).unwrap();
        assert_eq!(data, pattern(name, data.len()), "{name}");
        assert!(data.len() >= 32 * 1024);
    }
    for name in ["fat_raid1", "fat_raid5", "fat_raid6", "fat_mirror"] {
        let volume = volume(&group, name);
        assert_eq!(
            files(&bytes, &image, volume),
            [("NUMBERS.TXT".to_owned(), numbers())],
            "{name}"
        );
    }
    assert!(
        volume(&group, "fat_raid5")
            .folder
            .starts_with("fat_raid5 – FAT12 – 144 KiB")
    );
}

/// Removes the PV `number` of `lvm-raid.img` (its label).
fn without_pv(bytes: &mut [u8], number: usize) {
    let start = raid_pv(number);
    bytes[start + 512..start + 1024].fill(0);
}

#[test]
fn raid_volumes_read_with_a_leg_missing() {
    let intact = test_fixtures::vdisk("lvm-raid.img");
    let image = open(&intact);
    let group_intact = group(&image);
    let mut bytes = intact.clone();
    without_pv(&mut bytes, 3);
    let degraded = open(&bytes);
    let group_degraded = group(&degraded);
    // raid1 on PVs 0 and 1 and the mirror whose second leg is on PV 3; the
    // FAT volumes with a leg on PV 3 rebuilt from parity.
    for name in [
        "fat_raid1",
        "fat_raid5",
        "fat_raid6",
        "fat_mirror",
        "pat_raid1",
        "pat_raid10",
        "pat_mirror",
        "pat_raid4",
        "pat_raid5_n",
        "pat_raid5_ls",
        "pat_raid5_rs",
        "pat_raid5_la",
        "pat_raid5_ra",
        "pat_raid6_zr",
        "pat_raid6_nc",
        "pat_raid6_ra_6",
    ] {
        let before = lv_bytes(&intact, &image, volume(&group_intact, name)).unwrap();
        let after = volume(&group_degraded, name);
        assert_assembled(after, name);
        assert_eq!(
            lv_bytes(&bytes, &degraded, after).unwrap(),
            before,
            "{name}"
        );
    }
    assert_eq!(
        files(&bytes, &degraded, volume(&group_degraded, "fat_raid5")),
        [("NUMBERS.TXT".to_owned(), numbers())]
    );
    // Striping and a linear volume on the missing PV are refused, naming it.
    let missing = label::parse_header(&intact[raid_pv(3)..raid_pv(3) + 2048])
        .unwrap()
        .uuid;
    for name in ["pat_raid0", "pat_raid0_meta", "linear3"] {
        let refused = volume(&group_degraded, name);
        assert_eq!(
            refused.unreadable.as_deref(),
            Some("1 physical volume of the LVM2 volume group vg3 is not in this image"),
            "{name}"
        );
        let refusal = refused.refusal.as_ref().unwrap();
        assert_eq!(refusal.category, Category::Incomplete);
        assert_eq!(refusal.items[0].name, "missing PV");
        assert_eq!(
            refusal.items[0].value.as_deref(),
            Some(super::dashed(&missing).as_str())
        );
    }
}

#[test]
fn raid6_rebuilds_two_missing_legs_and_raid5_refuses_them() {
    let intact = test_fixtures::vdisk("lvm-raid.img");
    let image = open(&intact);
    let group_intact = group(&image);
    for pair in [[2, 3], [0, 1], [0, 3]] {
        let mut bytes = intact.clone();
        for number in pair {
            without_pv(&mut bytes, number);
        }
        let degraded = open(&bytes);
        // The group is described by a PV that is still there.
        let group_degraded = group(&degraded);
        for name in PATTERNS.iter().filter(|name| name.starts_with("pat_raid6")) {
            let before = lv_bytes(&intact, &image, volume(&group_intact, name)).unwrap();
            let after = volume(&group_degraded, name);
            assert_assembled(after, &format!("{name} without {pair:?}"));
            assert_eq!(
                lv_bytes(&bytes, &degraded, after).unwrap(),
                before,
                "{name} without {pair:?}"
            );
        }
        let five = volume(&group_degraded, "pat_raid5_ls");
        assert_eq!(
            five.refusal.as_ref().map(|refusal| refusal.category),
            Some(Category::Incomplete)
        );
        assert_eq!(five.refusal.as_ref().unwrap().items.len(), 2);
    }
}

/// The dm-raid superblock of leg `leg` of `name` in `bytes`.
fn superblock_at(bytes: &[u8], name: &str, leg: usize) -> usize {
    linear_at(bytes, &raid_pvs(), &format!("{name}_rmeta_{leg}"))
}

#[test]
fn raid1_skips_legs_that_superblocks_mark_failed_or_stale() {
    let intact = test_fixtures::vdisk("lvm-raid.img");
    let image = open(&intact);
    let expected = lv_bytes(&intact, &image, &lv(&image, "pat_raid1")).unwrap();
    let image_0 = linear_at(&intact, &raid_pvs(), "pat_raid1_rimage_0");
    for case in ["failed", "stale", "recovering"] {
        let mut bytes = intact.clone();
        // Leg 0 holds garbage that must not be read.
        bytes[image_0..image_0 + 32 * 1024].fill(0xEE);
        let first = superblock_at(&bytes, "pat_raid1", 0);
        let second = superblock_at(&bytes, "pat_raid1", 1);
        match case {
            // The newest superblock (leg 1, one event later) fails leg 0.
            "failed" => {
                bytes[second + 16] += 1;
                bytes[second + 24] |= 1;
            }
            // Leg 0 missed the newest event.
            "stale" => bytes[second + 16] += 1,
            // Leg 0 is being recovered.
            _ => bytes[first + 32..first + 40].copy_from_slice(&4096_u64.to_le_bytes()),
        }
        let image = open(&bytes);
        let volume = &lv(&image, "pat_raid1");
        assert_eq!(
            lv_bytes(&bytes, &image, volume).unwrap(),
            expected,
            "{case}"
        );
    }
    // Without any of that, leg 0 is read: its garbage shows.
    let mut bytes = intact.clone();
    bytes[image_0..image_0 + 32 * 1024].fill(0xEE);
    let image = open(&bytes);
    let volume = &lv(&image, "pat_raid1");
    assert_eq!(lv_bytes(&bytes, &image, volume).unwrap()[..4], [0xEE; 4]);
}

#[test]
fn raid5_rebuilds_a_leg_its_superblock_marks_out_of_sync() {
    let intact = test_fixtures::vdisk("lvm-raid.img");
    let image = open(&intact);
    let expected = lv_bytes(&intact, &image, &lv(&image, "pat_raid5_ls")).unwrap();
    let mut bytes = intact.clone();
    let image_2 = linear_at(&bytes, &raid_pvs(), "pat_raid5_ls_rimage_2");
    bytes[image_2..image_2 + 32 * 1024].fill(0xEE);
    let meta = superblock_at(&bytes, "pat_raid5_ls", 2);
    bytes[meta + 32..meta + 40].copy_from_slice(&0_u64.to_le_bytes());
    let image = open(&bytes);
    let volume = &lv(&image, "pat_raid5_ls");
    assert_eq!(lv_bytes(&bytes, &image, volume).unwrap(), expected);
}

#[test]
fn inconsistent_raid_geometry_is_refused() {
    let intact = test_fixtures::vdisk("lvm-raid.img");
    for (field, value, what) in [
        (56, 16_u32, "chunk size"),
        (8, 5, "devices"),
        (48, 6, "level"),
        (52, 3, "layout"),
    ] {
        let mut bytes = intact.clone();
        for leg in 0..4 {
            let at = superblock_at(&bytes, "pat_raid5_ls", leg) + field;
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        let image = open(&bytes);
        let refused = &lv(&image, "pat_raid5_ls");
        assert_eq!(
            refused.unreadable.as_deref(),
            Some("the RAID superblocks of this logical volume do not match its LVM2 metadata"),
            "{what}"
        );
        assert_eq!(
            refused.refusal.as_ref().unwrap().category,
            Category::Damaged
        );
    }
    // A reshape in progress.
    let mut bytes = intact.clone();
    for leg in 0..4 {
        let at = superblock_at(&bytes, "pat_raid5_ls", leg);
        bytes[at + 60] = 1;
    }
    let image = open(&bytes);
    let refused = &lv(&image, "pat_raid5_ls");
    assert_eq!(
        refused.refusal.as_ref().unwrap().category,
        Category::Features
    );
    // A data offset past the end of the leg.
    let mut bytes = intact.clone();
    let at = superblock_at(&bytes, "pat_raid5_ls", 1) + 96;
    bytes[at..at + 8].copy_from_slice(&(1_u64 << 40).to_le_bytes());
    let image = open(&bytes);
    assert_eq!(
        lv(&image, "pat_raid5_ls").unreadable.as_deref(),
        Some("the LVM2 metadata is damaged")
    );
}

#[test]
fn raid_volumes_are_never_written() {
    let bytes = test_fixtures::vdisk("lvm-raid.img");
    let image = open(&bytes);
    let group = group(&image);
    for (name, kind) in [
        ("fat_raid1", "raid1"),
        ("fat_raid5", "raid5_ls"),
        ("fat_mirror", "mirror"),
    ] {
        let volume = volume(&group, name);
        let facts: &LogicalFacts = volume.logical.as_ref().unwrap();
        assert_eq!(
            write_refusal(&volume.layers, facts).as_deref(),
            Some(
                format!("Files on LVM2 logical volumes of type {kind} cannot be changed yet")
                    .as_str()
            )
        );
    }
    // A linear volume beside them still can be.
    let linear = volume(&group, "linear3");
    assert_eq!(
        write_refusal(&linear.layers, linear.logical.as_ref().unwrap()),
        None
    );
}

#[test]
fn thin_volumes_read_through_the_pool_metadata() {
    let bytes = test_fixtures::vdisk("lvm-thin.img");
    let image = open(&bytes);
    let group = group(&image);
    let names: Vec<&str> = group
        .volumes
        .iter()
        .map(|volume| volume.folder.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "pool – thin-pool – 512 KiB",
            "thin1 – FAT12 – 1 MiB",
            "thin2 – FAT12 – 1 MiB",
            "base – FAT12 – 256 KiB",
            "snap – FAT12 – 256 KiB",
            "zeros – Unknown – 64 KiB",
        ]
    );
    let pool = volume(&group, "pool");
    let refusal = pool.refusal.as_ref().unwrap();
    assert_eq!(refusal.category, Category::NoFiles);
    let blocks: Vec<u8> = b"a block of a thin volume\n"
        .iter()
        .copied()
        .cycle()
        .take(200_000)
        .collect();
    assert_eq!(
        files(&bytes, &image, volume(&group, "thin1")),
        [
            ("BLOCKS.TXT".to_owned(), blocks.clone()),
            (
                "README.TXT".to_owned(),
                b"hello from a thin volume\n".to_vec()
            ),
        ]
    );
    let second = files(&bytes, &image, volume(&group, "thin2"));
    assert_eq!(second.len(), 3);
    assert_eq!(second[0], ("BLOCKS.TXT".to_owned(), blocks));
    assert_eq!(second[1].1, b"written to the thin snapshot\n");
    // Blocks never written read as zeros.
    let thin1 = lv_bytes(&bytes, &image, volume(&group, "thin1")).unwrap();
    assert_eq!(thin1.len(), 1 << 20);
    assert!(thin1[768 * 1024..].iter().all(|byte| *byte == 0));
    assert!(
        lv_bytes(&bytes, &image, volume(&group, "zeros"))
            .unwrap()
            .iter()
            .all(|byte| *byte == 0)
    );
    let facts = volume(&group, "thin1").logical.clone().unwrap();
    assert_eq!(
        write_refusal(&volume(&group, "thin1").layers, &facts).as_deref(),
        Some("Files on LVM2 logical volumes of type thin cannot be changed yet")
    );
}

#[test]
fn an_old_snapshot_shows_the_origin_as_it_was() {
    let bytes = test_fixtures::vdisk("lvm-thin.img");
    let image = open(&bytes);
    let group = group(&image);
    assert_eq!(
        files(&bytes, &image, volume(&group, "base")),
        [
            (
                "NOW.TXT".to_owned(),
                b"written after the snapshot\n".to_vec()
            ),
            (
                "README.TXT".to_owned(),
                b"the origin after the snapshot\n".to_vec()
            ),
        ]
    );
    assert_eq!(
        files(&bytes, &image, volume(&group, "snap")),
        [
            (
                "README.TXT".to_owned(),
                b"the origin as the snapshot keeps it\n".to_vec()
            ),
            ("THEN.TXT".to_owned(), b"only in the snapshot\n".to_vec()),
        ]
    );
    // Neither is written: the origin would change what the snapshot shows.
    for (name, kind) in [("base", "snapshot-origin"), ("snap", "snapshot")] {
        let volume = volume(&group, name);
        assert_eq!(
            write_refusal(&volume.layers, volume.logical.as_ref().unwrap()).as_deref(),
            Some(
                format!("Files on LVM2 logical volumes of type {kind} cannot be changed yet")
                    .as_str()
            )
        );
    }
}

/// Where the COW store of `lvm-thin.img` starts.
fn cow_at(bytes: &[u8]) -> usize {
    linear_at(bytes, &[THIN_PV], "snap")
}

#[test]
fn damaged_cow_stores_are_refused() {
    let intact = test_fixtures::vdisk("lvm-thin.img");
    let cow = cow_at(&intact);
    let cases: [Damage<'_>; 4] = [
        (
            "invalid",
            |bytes, cow| bytes[cow + 4..cow + 8].fill(0),
            "this snapshot is invalid: it ran out of space and was dropped",
        ),
        (
            "chunk past the store",
            |bytes, cow| bytes[cow + 4096 + 8..cow + 4096 + 16].fill(0xFF),
            "the snapshot's copy-on-write store is damaged",
        ),
        (
            "chunk of an area",
            |bytes, cow| {
                bytes[cow + 4096 + 8..cow + 4096 + 16].copy_from_slice(&1_u64.to_le_bytes());
            },
            "the snapshot's copy-on-write store is damaged",
        ),
        (
            "origin chunk past the origin",
            |bytes, cow| {
                bytes[cow + 4096..cow + 4096 + 8].copy_from_slice(&(1_u64 << 50).to_le_bytes());
            },
            "the snapshot's copy-on-write store is damaged",
        ),
    ];
    for (what, damage, message) in cases {
        let mut bytes = intact.clone();
        damage(&mut bytes, cow);
        let image = open(&bytes);
        assert_eq!(
            lv(&image, "snap").unreadable.as_deref(),
            Some(message),
            "{what}"
        );
    }
    // A store without a header yet: the origin as it is.
    let mut bytes = intact.clone();
    bytes[cow..cow + 16].fill(0);
    let image = open(&bytes);
    let group = group(&image);
    assert_eq!(
        lv_bytes(&bytes, &image, volume(&group, "snap")).unwrap(),
        lv_bytes(&bytes, &image, volume(&group, "base")).unwrap()
    );
}

/// The metadata blocks of the pool of `lvm-thin.img`: where they start, the
/// mapping root and the root of thin device 1.
fn thin_meta(bytes: &[u8]) -> (usize, u64, u64) {
    let meta = linear_at(bytes, &[THIN_PV], "pool_tmeta");
    let le = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    let root = le(meta + 320);
    let node = meta + usize::try_from(root * BLOCK).unwrap();
    let count = usize::try_from(le(node + 16) & 0xFFFF_FFFF).unwrap();
    let max = usize::try_from(le(node + 20) & 0xFFFF_FFFF).unwrap();
    let keys: Vec<u64> = (0..count).map(|index| le(node + 32 + 8 * index)).collect();
    let device = keys.iter().position(|key| *key == 1).unwrap();
    let device_root = le(node + 32 + 8 * max + 8 * device);
    (meta, root, device_root)
}

/// Re-signs the B-tree node at `at`.
fn resign_node(bytes: &mut [u8], at: usize) {
    let sum = checksum(&bytes[at + 4..at + 4096], NODE_XOR);
    bytes[at..at + 4].copy_from_slice(&sum.to_le_bytes());
}

#[test]
fn a_thin_btree_that_loops_ends_in_an_error() {
    let mut bytes = test_fixtures::vdisk("lvm-thin.img");
    let (meta, _, device_root) = thin_meta(&bytes);
    let node = meta + usize::try_from(device_root * BLOCK).unwrap();
    // An internal node whose only child is itself.
    bytes[node + 4..node + 8].copy_from_slice(&1_u32.to_le_bytes());
    bytes[node + 16..node + 20].copy_from_slice(&1_u32.to_le_bytes());
    bytes[node + 20..node + 24].copy_from_slice(&1_u32.to_le_bytes());
    bytes[node + 24..node + 28].copy_from_slice(&8_u32.to_le_bytes());
    bytes[node + 32..node + 40].copy_from_slice(&0_u64.to_le_bytes());
    bytes[node + 40..node + 48].copy_from_slice(&device_root.to_le_bytes());
    resign_node(&mut bytes, node);
    let image = open(&bytes);
    let group = group(&image);
    let thin = volume(&group, "thin1");
    assert_eq!(
        thin.unreadable.as_deref(),
        Some("the thin pool metadata is damaged")
    );
    // The other volume of the pool still reads.
    assert_eq!(volume(&group, "thin2").unreadable, None);
}

#[test]
fn damaged_thin_metadata_is_refused() {
    let intact = test_fixtures::vdisk("lvm-thin.img");
    let (meta, root, device_root) = thin_meta(&intact);
    let device = meta + usize::try_from(device_root * BLOCK).unwrap();
    let top = meta + usize::try_from(root * BLOCK).unwrap();
    let cases: [(&str, Box<DamageImage>); 6] = [
        // More entries than the node holds.
        (
            "huge count",
            Box::new(move |bytes| {
                bytes[device + 16..device + 20].copy_from_slice(&u32::MAX.to_le_bytes());
                resign_node(bytes, device);
            }),
        ),
        // A maximum that does not fit the block.
        (
            "huge maximum",
            Box::new(move |bytes| {
                bytes[device + 20..device + 24].copy_from_slice(&0x1000_0000_u32.to_le_bytes());
                resign_node(bytes, device);
            }),
        ),
        // A device root past the metadata.
        (
            "root out of range",
            Box::new(move |bytes| {
                let max = usize::try_from(u32::from_le_bytes(
                    bytes[top + 20..top + 24].try_into().unwrap(),
                ))
                .unwrap();
                let at = top + 32 + 8 * max;
                bytes[at..at + 8].copy_from_slice(&(1_u64 << 40).to_le_bytes());
                bytes[at + 8..at + 16].copy_from_slice(&(1_u64 << 40).to_le_bytes());
                resign_node(bytes, top);
            }),
        ),
        // A node that is not where it says.
        (
            "wrong block number",
            Box::new(move |bytes| {
                bytes[device + 8] ^= 1;
                resign_node(bytes, device);
            }),
        ),
        // A checksum that does not match.
        (
            "bad checksum",
            Box::new(move |bytes| bytes[device + 100] ^= 1),
        ),
        // Keys out of order.
        (
            "unsorted keys",
            Box::new(move |bytes| {
                bytes[device + 32..device + 40].copy_from_slice(&u64::MAX.to_le_bytes());
                resign_node(bytes, device);
            }),
        ),
    ];
    for (what, damage) in cases {
        let mut bytes = intact.clone();
        damage(&mut bytes);
        let image = open(&bytes);
        let thin = &lv(&image, "thin1");
        assert_eq!(
            thin.unreadable.as_deref(),
            Some("the thin pool metadata is damaged"),
            "{what}"
        );
    }
    // A data block past the data volume fails the read of that block only.
    let mut bytes = intact.clone();
    let max = usize::try_from(u32::from_le_bytes(
        bytes[device + 20..device + 24].try_into().unwrap(),
    ))
    .unwrap();
    // The last mapped block (file data, not the boot sector the volume's
    // file system is identified by).
    let count = usize::try_from(u32::from_le_bytes(
        bytes[device + 16..device + 20].try_into().unwrap(),
    ))
    .unwrap();
    let value = device + 32 + 8 * max + 8 * (count - 1);
    bytes[value..value + 8].copy_from_slice(&(1_000_u64 << 24).to_le_bytes());
    resign_node(&mut bytes, device);
    let image = open(&bytes);
    let thin = &lv(&image, "thin1");
    assert_eq!(thin.unreadable, None);
    assert!(lv_bytes(&bytes, &image, thin).is_err());
    // Incompatible features of the superblock.
    let mut bytes = intact.clone();
    bytes[meta + 360] = 1;
    let sum = checksum(&bytes[meta + 4..meta + 4096], super::thin::SUPERBLOCK_XOR);
    bytes[meta..meta + 4].copy_from_slice(&sum.to_le_bytes());
    let image = open(&bytes);
    let thin = &lv(&image, "thin1");
    assert_eq!(
        thin.unreadable.as_deref(),
        Some("this thin pool uses metadata features that are not supported")
    );
}

/// Metadata text of a group `vg` with one PV and the logical volumes
/// `volumes` (their sections).
fn metadata(volumes: &str) -> String {
    format!(
        "vg {{\nid = \"vg\"\nseqno = 1\nextent_size = 8\nphysical_volumes {{\npv0 {{\nid = \"pv0\"\npe_start = 8\npe_count = 64\n}}\n}}\nlogical_volumes {{\n{volumes}\n}}\n}}\n"
    )
}

#[test]
fn cache_vdo_and_integrity_volumes_are_refused_with_their_reason() {
    for (kind, message) in [
        (
            "cache",
            "LVM2 logical volumes with a cache (cache) are not supported: their newest data may lie only in the cache",
        ),
        (
            "writecache",
            "LVM2 logical volumes with a cache (writecache) are not supported: their newest data may lie only in the cache",
        ),
        (
            "vdo",
            "LVM2 VDO volumes (vdo) are not supported: VDO stores their data deduplicated and compressed",
        ),
        (
            "integrity",
            "LVM2 logical volumes with integrity checksums (integrity) are not supported",
        ),
        (
            "raid10_far",
            "LVM2 logical volumes of type raid10_far are not supported yet",
        ),
    ] {
        let text = metadata(&format!(
            "lv {{\nid = \"lv\"\nstatus = [\"VISIBLE\"]\nsegment1 {{\nstart_extent = 0\nextent_count = 1\ntype = \"{kind}\"\n}}\n}}"
        ));
        let layout = layout(text.as_bytes()).unwrap();
        let refusal = layout.volumes[0].segments.as_ref().unwrap_err();
        assert_eq!(refusal.message, message);
        assert_eq!(refusal.items[0].value.as_deref(), Some(kind));
    }
}

#[test]
fn segments_naming_unknown_or_impossible_volumes_are_damaged() {
    for (segment, kind) in [
        // A leg that does not exist.
        (
            "type = \"raid1\"\ndevice_count = 2\nraids = [\"a\", \"b\", \"c\", \"d\"]",
            Some("raid1"),
        ),
        // A leg count that does not match.
        (
            "type = \"raid1\"\ndevice_count = 3\nraids = [\"lv\", \"lv\"]",
            Some("raid1"),
        ),
        (
            "type = \"raid5_ls\"\ndevice_count = 0\nstripe_size = 8\nraids = []",
            Some("raid5_ls"),
        ),
        // Too many legs.
        (
            &format!(
                "type = \"raid0\"\nstripe_count = 65\nstripe_size = 8\nraid0_lvs = [{}]",
                vec!["\"lv\""; 65].join(", ")
            ),
            Some("raid0"),
        ),
        // A chunk size that is not a power of two.
        (
            "type = \"raid0\"\nstripe_count = 1\nstripe_size = 3\nraid0_lvs = [\"lv\"]",
            Some("raid0"),
        ),
        // Both leg counts, or neither (lvm2 refuses both).
        (
            "type = \"raid0\"\nstripe_count = 1\ndevice_count = 1\nstripe_size = 8\nraid0_lvs = [\"lv\"]",
            Some("raid0"),
        ),
        (
            "type = \"raid0\"\nstripe_size = 8\nraid0_lvs = [\"lv\"]",
            Some("raid0"),
        ),
        // raid0_lvs lists images only; raid0_meta needs its pairs in raids.
        (
            "type = \"raid0\"\nstripe_count = 1\nstripe_size = 8\nraid0_lvs = [\"lv\", \"lv\"]",
            Some("raid0"),
        ),
        (
            "type = \"raid0_meta\"\nstripe_count = 1\nstripe_size = 8\nraid0_lvs = [\"lv\"]",
            Some("raid0_meta"),
        ),
        (
            "type = \"raid0_meta\"\nstripe_count = 1\nstripe_size = 8\nraids = [\"lv\"]",
            Some("raid0_meta"),
        ),
        // A thin pool block that is not a multiple of 64 KiB.
        (
            "type = \"thin-pool\"\nmetadata = \"lv\"\npool = \"lv\"\nchunk_size = 100",
            Some("thin-pool"),
        ),
        (
            "type = \"thin\"\nthin_pool = \"nothing\"\ndevice_id = 1",
            Some("thin"),
        ),
        (
            "type = \"snapshot\"\norigin = \"lv\"\ncow_store = \"lv\"\nchunk_size = 0",
            Some("snapshot"),
        ),
        (
            "type = \"mirror\"\nmirror_count = 2\nmirrors = [\"lv\", 0]",
            Some("mirror"),
        ),
        (
            "type = \"striped\"\nstripe_count = 1\nstripes = [\"pv9\", 0]",
            Some("striped"),
        ),
        // No type at all.
        ("stripe_count = 1\nstripes = [\"pv0\", 0]", None),
    ] {
        let text = metadata(&format!(
            "lv {{\nid = \"lv\"\nstatus = [\"VISIBLE\"]\nsegment1 {{\nstart_extent = 0\nextent_count = 2\n{segment}\n}}\n}}\n\
             ok {{\nid = \"ok\"\nstatus = [\"VISIBLE\"]\nsegment1 {{\nstart_extent = 0\nextent_count = 2\ntype = \"striped\"\nstripe_count = 1\nstripes = [\"pv0\", 0]\n}}\n}}"
        ));
        // Only the volume is unreadable, not the group.
        let layout = layout(text.as_bytes()).unwrap_or_else(|error| panic!("{segment}: {error}"));
        let refusal = layout.volumes[0].segments.as_ref().unwrap_err();
        assert_eq!(refusal.category, Category::Damaged, "{segment}");
        let message = match kind {
            Some(kind) => format!(
                "the LVM2 metadata of this logical volume is damaged: its {kind} segment cannot be read"
            ),
            None => "the LVM2 metadata is damaged".to_owned(),
        };
        assert_eq!(refusal.message, message, "{segment}");
        assert!(layout.volumes[1].segments.is_ok(), "{segment}");
    }
}

/// `vgcfgbackup` of a group with a raid0 volume `z0` and a `raid0_meta`
/// volume `z0m` over three PVs, as lvm2 2.03.31 wrote it (`stripe_count`
/// and no `device_count`; `raid0_lvs` for plain raid0).
const REAL_RAID0: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/vdisk/lvm2-raid0.cfg"
));
/// `vgcfgbackup` of a group with an old-style snapshot `snap` of `base`, as
/// lvm2 2.03.31 wrote it: `snap` is the hidden COW store, the visible
/// `snapshot0` the snapshot segment over it.
const REAL_SNAPSHOT: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/vdisk/lvm2-oldsnapshot.cfg"
));

/// The metadata `text` with extents of 4 KiB from 4 KiB into each PV and
/// RAID chunks of 4 KiB (instead of lvm2's 4 MiB from 1 MiB and 64 KiB),
/// assembled over PVs of `pv_len`
/// bytes of zeros, one after the other.
fn assemble_text(text: &str, pv_len: u64) -> Arc<Group> {
    try_assemble_text(text, pv_len).unwrap()
}

/// [`assemble_text`], `None` when the text or the group is refused.
fn try_assemble_text(text: &str, pv_len: u64) -> Option<Arc<Group>> {
    let text = text
        .replace("extent_size = 8192", "extent_size = 8")
        .replace("pe_start = 2048", "pe_start = 8")
        .replace("stripe_size = 128", "stripe_size = 8");
    let layout = Arc::new(layout(text.as_bytes()).ok()?);
    let members: Vec<_> = layout
        .members
        .iter()
        .map(|member| super::super::volume_manager::GroupMember {
            manager: &super::LVM2,
            id: member.id.clone(),
            layout: Some(layout.clone()),
            facts: Vec::new(),
            reserved: Vec::new(),
        })
        .collect();
    let found: Vec<_> = members
        .iter()
        .zip(0..)
        .map(|(member, index)| super::super::volume_manager::Found {
            region: crate::archive::fat::Region {
                offset: index * pv_len,
                len: pv_len,
            },
            member,
        })
        .collect();
    let mut disk = Cursor::new(vec![0_u8; usize::try_from(pv_len).unwrap() * members.len()]);
    super::super::volume_manager::assemble(&mut disk, &[], &found, FILE_SYSTEMS)
        .ok()?
        .into_iter()
        .next()?
        .ok()
}

fn listed(group: &Group) -> Vec<&str> {
    group
        .volumes
        .iter()
        .map(|volume| volume.logical.as_ref().unwrap().name.as_str())
        .collect()
}

#[test]
fn raid0_and_raid0_meta_read_as_lvm2_writes_them() {
    use super::segment::{RaidLeg, RaidLevel, SegmentKind};
    let layout = layout(REAL_RAID0.as_bytes()).unwrap();
    let index = |name: &str| {
        layout
            .volumes
            .iter()
            .position(|volume| volume.name == name)
            .unwrap()
    };
    for (name, meta) in [("z0", false), ("z0m", true)] {
        let segments = layout.volumes[index(name)].segments.as_ref().unwrap();
        let expected: Vec<RaidLeg> = (0..3)
            .map(|n| RaidLeg {
                meta: meta.then(|| index(&format!("{name}_rmeta_{n}"))),
                image: index(&format!("{name}_rimage_{n}")),
                rebuild: false,
            })
            .collect();
        assert_eq!(
            segments[0].kind,
            SegmentKind::Raid {
                level: RaidLevel::Raid0,
                legs: expected,
                stripe_bytes: 64 * 1024,
            },
            "{name}"
        );
    }
    // Both list and read (zeros: no file system); the images are hidden.
    let group = assemble_text(REAL_RAID0, 10 * 4096);
    assert_eq!(listed(&group), ["z0", "z0m"]);
    for name in ["z0", "z0m"] {
        let volume = volume(&group, name);
        assert_assembled(volume, name);
        assert_eq!(volume.region.len, 3 * 4096, "{name}");
    }
}

#[test]
fn a_damaged_segment_makes_only_its_volume_and_those_on_it_unreadable() {
    // z0's own segment, and the segment of an image z0 is made of.
    for (damage, kind) in [
        (
            "stripe_count = 3\n\t\t\t\tstripe_size = 128\n\n\t\t\t\traid0_lvs",
            "raid0",
        ),
        ("\"pv1\", 0\n", "striped"),
    ] {
        let replaced = match kind {
            "raid0" => "stripe_size = 128\n\n\t\t\t\traid0_lvs",
            _ => "\"pv9\", 0\n",
        };
        assert!(REAL_RAID0.contains(damage), "{damage}");
        let text = REAL_RAID0.replacen(damage, replaced, 1);
        let group = assemble_text(&text, 10 * 4096);
        assert_eq!(listed(&group), ["z0", "z0m"]);
        let z0 = volume(&group, "z0");
        let refusal = z0.refusal.as_ref().unwrap();
        assert_eq!(refusal.category, Category::Damaged, "{kind}");
        assert_eq!(
            refusal.message,
            format!(
                "the LVM2 metadata of this logical volume is damaged: its {kind} segment cannot be read"
            )
        );
        assert_assembled(volume(&group, "z0m"), kind);
    }
    // A segment type that is not read leaves the others readable too.
    let text = REAL_RAID0.replacen("type = \"raid0\"", "type = \"cache\"", 1);
    let group = assemble_text(&text, 10 * 4096);
    assert_eq!(
        volume(&group, "z0").refusal.as_ref().unwrap().category,
        Category::Features
    );
    assert_assembled(volume(&group, "z0m"), "cache");
}

#[test]
fn an_old_snapshot_is_listed_under_its_name_as_lvm2_writes_it() {
    let group = assemble_text(REAL_SNAPSHOT, 16 * 4096);
    // `snapshot0` is not listed; the hidden COW store `snap` is, as the
    // snapshot (of the origin's size).
    assert_eq!(listed(&group), ["base", "snap"]);
    let snap = volume(&group, "snap");
    assert_assembled(snap, "snap");
    assert_eq!(snap.region.len, 4 * 4096);
    let facts = snap.logical.as_ref().unwrap();
    assert_eq!(facts.types, ["snapshot"]);
    assert_eq!(facts.size, 4 * 4096);
    // An invisible snapshot is not listed, nor its store.
    let at = REAL_SNAPSHOT.find("snapshot0 {").unwrap();
    let (head, tail) = REAL_SNAPSHOT.split_at(at);
    let text = format!("{head}{}", tail.replacen(", \"VISIBLE\"]", "]", 1));
    assert_ne!(text, REAL_SNAPSHOT);
    assert_eq!(listed(&assemble_text(&text, 16 * 4096)), ["base"]);
    // A snapshot segment that cannot be read is listed, refused.
    let text = REAL_SNAPSHOT.replacen("chunk_size = 8", "chunk_size = 3", 1);
    let group = assemble_text(&text, 16 * 4096);
    assert_eq!(listed(&group), ["base", "snapshot0"]);
    assert_eq!(
        volume(&group, "snapshot0")
            .refusal
            .as_ref()
            .unwrap()
            .message,
        "the LVM2 metadata of this logical volume is damaged: its snapshot segment cannot be read"
    );
}

#[test]
fn volumes_made_of_themselves_are_damaged() {
    let text = metadata(
        "a {\nid = \"a\"\nstatus = [\"VISIBLE\"]\nsegment1 {\nstart_extent = 0\nextent_count = 1\ntype = \"mirror\"\nmirror_count = 1\nmirrors = [\"b\", 0]\n}\n}\n\
         b {\nid = \"b\"\nstatus = []\nsegment1 {\nstart_extent = 0\nextent_count = 1\ntype = \"mirror\"\nmirror_count = 1\nmirrors = [\"a\", 0]\n}\n}\n\
         t {\nid = \"t\"\nstatus = [\"VISIBLE\"]\nsegment1 {\nstart_extent = 0\nextent_count = 1\ntype = \"thin\"\nthin_pool = \"p\"\ndevice_id = 1\n}\n}\n\
         p {\nid = \"p\"\nstatus = []\nsegment1 {\nstart_extent = 0\nextent_count = 1\ntype = \"thin-pool\"\nmetadata = \"t\"\npool = \"p\"\nchunk_size = 128\n}\n}",
    );
    let layout = Arc::new(layout(text.as_bytes()).unwrap());
    let member = super::super::volume_manager::GroupMember {
        manager: &super::LVM2,
        id: "pv0".into(),
        layout: Some(layout),
        facts: Vec::new(),
        reserved: Vec::new(),
    };
    let found = [super::super::volume_manager::Found {
        region: crate::archive::fat::Region::whole(40 * 4096),
        member: &member,
    }];
    let mut disk = Cursor::new(vec![0_u8; 40 * 4096]);
    let group = super::super::volume_manager::assemble(&mut disk, &[], &found, FILE_SYSTEMS)
        .unwrap()
        .remove(0)
        .unwrap();
    for name in ["a", "t"] {
        assert_eq!(
            volume(&group, name).unreadable.as_deref(),
            Some("the LVM2 metadata is damaged"),
            "{name}"
        );
    }
}

/// Writes the PVs of `lvm-raid.img` as bare PV images `pv0.img` … into
/// `dir`, leaving out `skip`.
fn split(dir: &std::path::Path, bytes: &[u8], skip: &[usize]) {
    for number in (0..4).filter(|number| !skip.contains(number)) {
        let start = raid_pv(number);
        std::fs::write(
            dir.join(format!("pv{number}.img")),
            &bytes[start..start + RAID_PV],
        )
        .unwrap();
    }
}

fn open_file(path: &std::path::Path) -> DiskImage {
    let file = std::fs::File::open(path).unwrap();
    let len = file.metadata().unwrap().len();
    let siblings = Siblings::of(path);
    DiskImage::open_with(
        file,
        len,
        ContainerKind::RAW,
        siblings.as_ref(),
        FILE_SYSTEMS,
    )
    .unwrap()
    .0
}

#[test]
fn physical_volumes_in_sibling_images_are_found() {
    let bytes = test_fixtures::vdisk("lvm-raid.img");
    let intact = open(&bytes);
    let expected = lv_bytes(&bytes, &intact, volume(&group(&intact), "fat_raid5")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    split(dir.path(), &bytes, &[]);
    // Unrelated files beside them are not a problem.
    std::fs::write(dir.path().join("notes.img"), b"not a disk").unwrap();
    std::fs::create_dir(dir.path().join("folder.img")).unwrap();
    let path = dir.path().join("pv1.img");
    let image = open_file(&path);
    let group = group(&image);
    let read = |volume: &Volume| {
        let mut out = Vec::new();
        volume
            .reader(image.disk.reader(std::fs::File::open(&path).unwrap()))
            .read_to_end(&mut out)
            .unwrap();
        out
    };
    for name in PATTERNS.iter().chain(&["linear3"]) {
        let volume = volume(&group, name);
        assert_assembled(volume, name);
        let data = read(volume);
        assert_eq!(data, pattern(name, data.len()), "{name}");
    }
    assert_eq!(read(volume(&group, "fat_raid5")), expected);
    // Facts name the other images; such volumes are not written.
    let linear = volume(&group, "linear3");
    let facts = linear.logical.as_ref().unwrap();
    assert!(
        facts
            .segments
            .iter()
            .any(|line| line == "physical volumes in other images: pv3.img"),
        "{:?}",
        facts.segments
    );
    assert_eq!(
        write_refusal(&linear.layers, facts).as_deref(),
        Some(
            "Files on logical volumes whose physical volumes lie in other image files cannot be changed"
        )
    );
    // One image fewer: the RAID volumes do without it.
    let fewer = tempfile::tempdir().unwrap();
    split(fewer.path(), &bytes, &[3]);
    let path = fewer.path().join("pv0.img");
    let image = open_file(&path);
    let group = self::group(&image);
    assert_eq!(volume(&group, "fat_raid5").unreadable, None);
    assert_eq!(
        volume(&group, "linear3").refusal.as_ref().unwrap().category,
        Category::Incomplete
    );
}

#[test]
fn sibling_images_are_not_looked_for_without_a_folder() {
    // Opened from bytes (an image inside an archive): no folder to look in.
    let bytes = test_fixtures::vdisk("lvm-raid.img");
    let pv = &bytes[raid_pv(0)..raid_pv(0) + RAID_PV];
    let image = open(pv);
    let group = group(&image);
    // raid1 does without its second leg; striping cannot.
    assert_eq!(volume(&group, "fat_raid1").unreadable, None);
    assert_eq!(
        volume(&group, "pat_raid0")
            .refusal
            .as_ref()
            .unwrap()
            .category,
        Category::Incomplete
    );
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

    /// The metadata lvm2 writes for raid0, `raid0_meta` and old-style
    /// snapshots with random bytes changed and lines left out (keys, list
    /// items, whole sections) gives volumes that read or are refused, never
    /// a panic.
    #[test]
    fn damaged_raid0_and_snapshot_metadata_never_panics(
        snapshot in proptest::prelude::any::<bool>(),
        drops in proptest::collection::vec(proptest::prelude::any::<proptest::sample::Index>(), 0..4),
        flips in proptest::collection::vec(
            (proptest::prelude::any::<proptest::sample::Index>(), proptest::prelude::any::<u8>()),
            0..8,
        ),
    ) {
        let (text, pv_len) = if snapshot {
            (REAL_SNAPSHOT, 16 * 4096)
        } else {
            (REAL_RAID0, 10 * 4096)
        };
        let mut lines: Vec<&str> = text.lines().collect();
        for drop in drops {
            lines.remove(drop.index(lines.len()));
        }
        let mut bytes = lines.join("\n").into_bytes();
        for (at, value) in flips {
            let at = at.index(bytes.len());
            bytes[at] = value;
        }
        let text = String::from_utf8_lossy(&bytes);
        if let Some(group) = try_assemble_text(&text, pv_len) {
            let disk = vec![0_u8; usize::try_from(pv_len).unwrap() * 3];
            for volume in &group.volumes {
                let mut head = vec![0; 8192];
                let _ = volume.reader(Cursor::new(&disk)).read(&mut head);
            }
        }
    }
}
