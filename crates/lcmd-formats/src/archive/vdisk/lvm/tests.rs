//! LVM2: the fixtures written by `lvm_make.py` (checked by `pvck`), the text
//! parser and its limits, the segment map, refusals, and random corruption
//! of the label, the metadata area, the text and the map.
use std::io::{Cursor, Read};
use std::sync::Arc;

use proptest::prelude::*;

use super::SegmentKind;
use super::label::{self, INITIAL_CRC, crc};
use super::text::{self, MAX_DEPTH, MAX_TEXT, MAX_VALUES, Node, Value};
use super::{LVM2, dashed, layout};
use crate::archive::fat::Region;
use crate::archive::vdisk::diagnosis::Category;
use crate::archive::vdisk::volume_manager::{
    Found, GroupLayout, GroupMember, LogicalLayout, MappedReader, MemberLayout, Piece, RegionMap,
    SegmentLayout, VolumeManager, assemble,
};
use crate::archive::vdisk::{
    ContainerKind, DiskImage, FILE_SYSTEMS, FileSystem, Group, Layer, Refusal, ScanLimits, Volume,
    VolumeEntry, diagnose, test_fixtures,
};
use crate::vfs::CancelToken;

/// Where the PV of `lvm-gpt.img` lies (partition 2) and its size.
const GPT_PV: (usize, usize) = (1_572_864, 2_097_152);
/// The PVs of `lvm-striped.img`.
const STRIPED_PVS: [(usize, usize); 2] = [(1_048_576, 1_114_112), (2_162_688, 1_114_112)];

fn fixture(name: &str) -> Vec<u8> {
    test_fixtures::vdisk(name)
}

fn open(bytes: &[u8]) -> DiskImage {
    DiskImage::open(Cursor::new(bytes), bytes.len() as u64, ContainerKind::RAW)
        .unwrap()
        .0
}

fn folders(volumes: &[Volume]) -> Vec<&str> {
    volumes
        .iter()
        .map(|volume| volume.folder.as_str())
        .collect()
}

/// Every file of `volume` (a volume of the disk image `bytes`) with its
/// bytes, sorted by path.
fn files(bytes: &[u8], volume: &Volume) -> Vec<(String, Vec<u8>)> {
    let (image, _) =
        DiskImage::open(Cursor::new(bytes), bytes.len() as u64, ContainerKind::RAW).unwrap();
    let mut disk = image.disk.reader(Cursor::new(bytes));
    let fs = volume.open_fs(&mut disk).unwrap().unwrap();
    let mut entries: Vec<VolumeEntry> = Vec::new();
    fs.scan(
        &mut volume.reader(&mut disk),
        ScanLimits {
            max_entries: 10_000,
            max_depth: 32,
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

fn numbers() -> Vec<u8> {
    (1..=20_000_u32)
        .flat_map(|n| format!("{n}\n").into_bytes())
        .collect()
}

#[test]
fn a_gpt_disk_lists_its_volume_group_and_logical_volumes() {
    let bytes = fixture("lvm-gpt.img");
    let image = open(&bytes);
    assert_eq!(
        folders(&image.volumes),
        ["Partition 1 – FAT12 – 512 KiB", "Partition 2 – LVM2 (vg0)"]
    );
    let pv = &image.volumes[1];
    assert_eq!(pv.unreadable, None);
    assert_eq!(
        pv.file_system,
        FileSystem::Group {
            manager: &LVM2,
            name: "LVM2"
        }
    );
    assert_eq!(pv.file_system_text(), "LVM2 (vg0)");
    let group = pv.group.as_ref().unwrap();
    assert_eq!(group.name, "vg0");
    // Hidden LVs (pool data and metadata) are not listed.
    assert_eq!(
        folders(&group.volumes),
        [
            "root – ext4 – 1 MiB",
            "data – FAT12 – 512 KiB",
            "pool – thin-pool – 64 KiB"
        ]
    );
    assert_eq!(
        files(&bytes, &group.volumes[0]),
        [
            (
                "Docs/notes.txt".to_owned(),
                b"a note on a logical volume\n".to_vec()
            ),
            ("README.TXT".to_owned(), b"hello from LVM\n".to_vec()),
        ]
    );
    // Two segments, the second after a gap on the PV.
    assert_eq!(
        files(&bytes, &group.volumes[1]),
        [(
            "DATA.TXT".to_owned(),
            b"data on a logical volume in two segments\n".to_vec()
        )]
    );
}

#[test]
fn a_thin_pool_is_listed_and_holds_no_files() {
    let bytes = fixture("lvm-gpt.img");
    let (image, mut disk) =
        DiskImage::open(Cursor::new(&bytes), bytes.len() as u64, ContainerKind::RAW).unwrap();
    let pool = &image.volumes[1].group.as_ref().unwrap().volumes[2];
    assert_eq!(
        pool.unreadable.as_deref(),
        Some(
            "this logical volume is a thin pool: it holds thin volumes, which are listed beside it"
        )
    );
    assert!(pool.driver().is_none());
    let diagnosis = diagnose(&mut disk, pool, None);
    assert_eq!(diagnosis.category, Category::NoFiles);
    assert_eq!(diagnosis.items[0].name, "segment type");
    assert_eq!(diagnosis.items[0].value.as_deref(), Some("thin-pool"));
    let report = diagnosis.report();
    assert!(report.contains("Volume: logical volume pool of LVM2 volume group vg0"));
    assert!(report.contains("Volume group: vg0"));
}

#[test]
fn unsupported_segment_types_are_refused_by_name() {
    let text = b"vg {\nid = \"vg\"\nseqno = 1\nextent_size = 8\nphysical_volumes {\npv0 {\nid = \"pv0\"\npe_start = 8\npe_count = 4\n}\n}\nlogical_volumes {\nlv {\nid = \"lv\"\nstatus = [\"VISIBLE\"]\nsegment1 {\nstart_extent = 0\nextent_count = 1\ntype = \"something-new\"\n}\n}\n}\n}\n";
    let layout = layout(text).unwrap();
    let refusal = layout.volumes[0].segments.as_ref().unwrap_err();
    assert_eq!(
        refusal.message,
        "LVM2 logical volumes of type something-new are not supported yet"
    );
    assert_eq!(refusal.category, Category::Features);
    assert_eq!(refusal.items[0].value.as_deref(), Some("something-new"));
}

#[test]
fn striped_and_spanned_logical_volumes_read_across_both_pvs() {
    let bytes = fixture("lvm-striped.img");
    let image = open(&bytes);
    assert_eq!(
        folders(&image.volumes),
        ["Partition 1 – LVM2 (vg1)", "Partition 2 – LVM2 (vg1)"]
    );
    // Every PV's folder lists the same LVs.
    let first = image.volumes[0].group.as_ref().unwrap();
    let second = image.volumes[1].group.as_ref().unwrap();
    assert_eq!(first, second);
    assert_eq!(
        folders(&first.volumes),
        ["stripes – FAT12 – 1 MiB", "spanned – FAT12 – 512 KiB"]
    );
    assert_eq!(
        files(&bytes, &first.volumes[0]),
        [
            ("NUMBERS.TXT".to_owned(), numbers()),
            (
                "README.TXT".to_owned(),
                b"hello from a striped LV\n".to_vec()
            ),
        ]
    );
    assert_eq!(
        files(&bytes, &first.volumes[1]),
        [(
            "SPANNED.TXT".to_owned(),
            b"one segment on each physical volume\n".to_vec()
        )]
    );
}

#[test]
fn volumes_on_a_missing_pv_are_refused_naming_it() {
    let mut bytes = fixture("lvm-striped.img");
    let (second, _) = STRIPED_PVS[1];
    let missing = dashed(
        &label::parse_header(&bytes[second..second + 2048])
            .unwrap()
            .uuid,
    );
    bytes[second + 512..second + 1024].fill(0);
    let (image, mut disk) =
        DiskImage::open(Cursor::new(&bytes), bytes.len() as u64, ContainerKind::RAW).unwrap();
    // The group is listed from the PV that is there; its volumes, which
    // both need the other PV, say which is missing.
    let pv = &image.volumes[0];
    assert_eq!(pv.unreadable, None);
    let group = pv.group.as_ref().unwrap();
    assert_eq!(group.volumes.len(), 2);
    for volume in &group.volumes {
        assert_eq!(
            volume.unreadable.as_deref(),
            Some("1 physical volume of the LVM2 volume group vg1 is not in this image")
        );
        let refusal = volume.refusal.as_ref().unwrap();
        assert_eq!(refusal.category, Category::Incomplete);
        assert_eq!(refusal.items.len(), 1);
        assert_eq!(refusal.items[0].name, "missing PV");
        assert_eq!(refusal.items[0].value.as_deref(), Some(missing.as_str()));
        let diagnosis = diagnose(&mut disk, volume, None);
        assert_eq!(diagnosis.title(), "Incomplete LVM2 volume group");
        assert!(diagnosis.report().contains(&missing));
    }
}

#[test]
fn a_bare_pv_lists_its_logical_volumes_at_the_root() {
    let bytes = fixture("lvm-gpt.img");
    let (start, len) = GPT_PV;
    let pv = bytes[start..start + len].to_vec();
    let image = open(&pv);
    assert_eq!(folders(&image.volumes), [""]);
    let group = image.volumes[0].group.as_ref().unwrap();
    assert_eq!(group.volumes.len(), 3);
    assert_eq!(files(&pv, &group.volumes[1]).len(), 1);
}

#[test]
fn the_label_header_and_metadata_area_are_read_as_pvck_reads_them() {
    let bytes = fixture("lvm-gpt.img");
    let (start, len) = GPT_PV;
    let pv = &bytes[start..start + len];
    let header = label::parse_header(&pv[..2048]).unwrap();
    assert_eq!(header.sector, 1);
    assert_eq!(header.device_size, len as u64);
    assert_eq!(header.data[0].offset, 65_536);
    assert_eq!(header.metadata.len(), 1);
    let area = header.metadata[0];
    assert_eq!((area.offset, area.size), (4096, 61_440));
    let text = label::read_area(&mut Cursor::new(pv), len as u64, area, MAX_TEXT)
        .unwrap()
        .unwrap();
    // The newest copy wraps around the end of the area.
    assert!(text.at + text.text.len() as u64 > area.offset + area.size);
    let group = layout(&text.text).unwrap();
    assert_eq!(group.name, "vg0");
    assert_eq!(group.generation, 2);
    assert_eq!(group.extent_bytes, 65_536);
    assert_eq!(group.members.len(), 1);
    assert_eq!(group.members[0].id, header.uuid);
    assert_eq!(group.members[0].extents, 31);
    let names: Vec<(&str, bool)> = group
        .volumes
        .iter()
        .map(|volume| (volume.name.as_str(), volume.visible))
        .collect();
    assert_eq!(
        names,
        [
            ("root", true),
            ("data", true),
            ("pool", true),
            ("pool_tmeta", false),
            ("pool_tdata", false)
        ]
    );
    let member = LVM2.open(&mut Cursor::new(pv), len as u64).unwrap();
    assert_eq!(member.id, header.uuid);
    assert_eq!(member.layout.unwrap().generation, 2);
}

#[test]
fn the_crc_is_lvm2s() {
    // As pvck says for an all-zero label sector (the CRC after byte 20).
    assert_eq!(crc(INITIAL_CRC, &[0; 492]), 0x02c8_1f10);
}

#[test]
fn damaged_labels_and_areas_are_refused() {
    let bytes = fixture("lvm-gpt.img");
    let (start, len) = GPT_PV;
    let mut pv = bytes[start..start + len].to_vec();
    // A changed label byte fails its CRC.
    pv[512 + 40] ^= 1;
    let error = LVM2.open(&mut Cursor::new(&pv), len as u64).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the LVM2 physical volume label is damaged"
    );
    pv[512 + 40] ^= 1;
    // A changed text byte fails the metadata CRC.
    let text = text_bytes(&pv, 0);
    pv[text[100]] ^= 0x20;
    let error = LVM2.open(&mut Cursor::new(&pv), len as u64).unwrap_err();
    assert_eq!(error.to_string(), "the LVM2 metadata area is damaged");
    // The partition says so, and lists nothing.
    let mut disk = bytes.clone();
    disk[start + 512 + 40] ^= 1;
    let image = open(&disk);
    assert_eq!(
        image.volumes[1].unreadable.as_deref(),
        Some("the LVM2 physical volume label is damaged")
    );
    assert!(image.volumes[1].group.is_none());
}

#[test]
fn the_text_parser_reads_lvm_metadata() {
    let parsed = text::parse(
        b"# comment\nvg { id = \"a-b\" # trailing\n seqno = 3\n neg = -2\n ratio = 1.5\n\
          list = [\"x\", 1, 'q\\'s']\n empty = []\n inner { k = \"\\\\\" }\n}\n\
          contents = \"x\"\0junk",
    )
    .unwrap();
    let (name, vg) = parsed.sections().next().unwrap();
    assert_eq!(name, "vg");
    assert_eq!(vg.str("id"), Some("a-b"));
    assert_eq!(vg.int("seqno"), Some(3));
    assert_eq!(vg.int("neg"), Some(-2));
    assert_eq!(vg.value("ratio"), Some(&Value::Number("1.5".into())));
    assert_eq!(
        vg.value("list"),
        Some(&Value::Array(vec![
            Value::Str("x".into()),
            Value::Int(1),
            Value::Str("q's".into())
        ]))
    );
    assert_eq!(vg.value("empty"), Some(&Value::Array(Vec::new())));
    assert_eq!(vg.section("inner").unwrap().str("k"), Some("\\"));
    assert_eq!(parsed.str("contents"), Some("x"));
    assert!(matches!(&parsed.entries[0].1, Node::Section(_)));
    for bad in [
        &b"vg {"[..],
        b"vg { a = }",
        b"vg { a = \"open }",
        b"= 1",
        b"a = [1, 2",
        b"a = 99999999999999999999",
        b"a b",
        b"}",
    ] {
        assert!(
            text::parse(bad).is_err(),
            "{}",
            String::from_utf8_lossy(bad)
        );
    }
}

/// Names become folder names: anything lvm2 would not write is refused, so
/// crafted metadata cannot put a `/` or `..` into a path.
#[test]
fn group_and_volume_names_are_checked() {
    let metadata = |group: &str, volume: &str| {
        format!(
            "{group} {{ id = \"a\" seqno = 1 extent_size = 8 physical_volumes {{ \
             pv0 {{ id = \"b\" pe_start = 8 pe_count = 4 }} }} logical_volumes {{ \
             {volume} {{ id = \"c\" status = [\"VISIBLE\"] segment1 {{ start_extent = 0 \
             extent_count = 1 type = \"striped\" stripe_count = 1 stripes = [\"pv0\", 0] }} }} }} }}"
        )
    };
    let layout_of = |group: &str, volume: &str| layout(metadata(group, volume).as_bytes());
    let good = layout_of("vg0", "root_1.x+y-z").unwrap();
    assert_eq!(good.volumes[0].name, "root_1.x+y-z");
    for (group, volume) in [
        ("vg0", "a/b"),
        ("vg0", ".."),
        ("vg0", "."),
        ("vg0", "-x"),
        ("vg0", "a\\b"),
        ("vg/0", "root"),
        ("..", "root"),
    ] {
        assert!(layout_of(group, volume).is_err(), "{group} {volume}");
    }
    assert!(layout_of("vg0", &"x".repeat(128)).is_err());
    assert!(layout_of("vg0", &"x".repeat(127)).is_ok());
}

#[test]
fn the_text_parser_is_bounded() {
    let deep = format!(
        "{}{}",
        "a {".repeat(MAX_DEPTH + 2),
        "}".repeat(MAX_DEPTH + 2)
    );
    assert_eq!(
        text::parse(deep.as_bytes()).unwrap_err().to_string(),
        "the LVM2 metadata is too large"
    );
    let nested = format!(
        "a = {}1{}",
        "[".repeat(MAX_DEPTH + 2),
        "]".repeat(MAX_DEPTH + 2)
    );
    assert!(text::parse(nested.as_bytes()).is_err());
    let many = format!("a = [{}]", vec!["1"; MAX_VALUES + 1].join(","));
    assert_eq!(
        text::parse(many.as_bytes()).unwrap_err().to_string(),
        "the LVM2 metadata is too large"
    );
    let large = vec![b' '; MAX_TEXT + 1];
    assert!(text::parse(&large).is_err());
    assert!(text::parse(&large[..MAX_TEXT]).is_ok());
}

/// A group layout of `members` members of `extents` extents each (1 KiB
/// extents, data from 1 KiB) and one volume of `segments`.
fn small_layout(members: usize, extents: u64, segments: Vec<SegmentLayout>) -> GroupLayout {
    let total = segments.iter().map(|segment| segment.extent_count).sum();
    GroupLayout {
        id: "vg".into(),
        name: "vg".into(),
        generation: 1,
        extent_bytes: 1024,
        members: (0..members)
            .map(|index| MemberLayout {
                id: format!("pv{index}"),
                display_id: format!("pv{index}"),
                name: format!("pv{index}"),
                data_start: 1024,
                extents,
            })
            .collect(),
        volumes: vec![LogicalLayout {
            name: "lv".into(),
            id: "lv".into(),
            visible: true,
            extents: total,
            segments: Ok(segments),
            types: vec!["striped".into()],
        }],
    }
}

#[test]
fn region_maps_stripe_in_chunks() {
    let map = RegionMap {
        size: 8192,
        pieces: vec![Piece {
            start: 0,
            len: 8192,
            stripe_bytes: 1024,
            stripes: vec![10_000, 20_000],
        }],
        bounds: vec![Region {
            offset: 10_000,
            len: 15_000,
        }],
    };
    assert_eq!(map.locate(0), Some((10_000, 1024)));
    assert_eq!(map.locate(1024), Some((20_000, 1024)));
    assert_eq!(map.locate(2048 + 5), Some((11_029, 1019)));
    assert_eq!(map.locate(8191), Some((24_095, 1)));
    assert_eq!(map.locate(8192), None);
    let mut disk = vec![0_u8; 30_000];
    disk[11_024..11_034].copy_from_slice(b"0123456789");
    let mut reader = MappedReader::new(Cursor::new(disk), Arc::new(map));
    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    assert_eq!(out.len(), 8192);
    assert_eq!(&out[2048..2058], b"0123456789");
}

/// Assembles `layout` with its members one after another, `member_len`
/// bytes each, on a disk of zeros.
fn assemble_small(layout: &GroupLayout, member_len: u64) -> Result<Arc<Group>, Refusal> {
    let members: Vec<GroupMember> = layout
        .members
        .iter()
        .map(|member| GroupMember {
            manager: &LVM2,
            id: member.id.clone(),
            layout: Some(Arc::new(layout.clone())),
            facts: Vec::new(),
            // The label: the first KiB, before the data area.
            reserved: vec![Region {
                offset: 0,
                len: 1024,
            }],
        })
        .collect();
    let found: Vec<Found<'_>> = members
        .iter()
        .zip(0_u64..)
        .map(|(member, index)| Found {
            region: Region {
                offset: index * member_len,
                len: member_len,
            },
            member,
        })
        .collect();
    let len = usize::try_from(member_len).unwrap() * members.len();
    let mut disk = Cursor::new(vec![0; len]);
    assemble(&mut disk, &[], &found, FILE_SYSTEMS)
        .unwrap()
        .remove(0)
}

#[test]
fn segment_maps_must_stay_on_their_members() {
    let linear = |first: u64, count: u64| SegmentLayout {
        start_extent: 0,
        extent_count: count,
        stripe_bytes: 0,
        stripes: vec![(0, first)],
        kind: SegmentKind::Striped,
    };
    // Fits: 8 extents from 2 on a PV of 10.
    let group = assemble_small(&small_layout(1, 10, vec![linear(2, 8)]), 11 * 1024).unwrap();
    assert_eq!(group.volumes[0].region.len, 8 * 1024);
    assert_eq!(group.volumes[0].file_system, FileSystem::Unknown);
    // Past the PV's extents, or past the region the PV lies in.
    for (layout, len) in [
        (small_layout(1, 10, vec![linear(3, 8)]), 11 * 1024),
        (small_layout(1, 10, vec![linear(2, 8)]), 10 * 1024),
        (
            small_layout(1, 10, vec![linear(u64::MAX - 2, 8)]),
            11 * 1024,
        ),
    ] {
        let group = assemble_small(&layout, len).unwrap();
        assert_eq!(
            group.volumes[0].unreadable.as_deref(),
            Some("the LVM2 metadata is damaged")
        );
    }
    // Striped areas must be whole chunks.
    let striped = SegmentLayout {
        start_extent: 0,
        extent_count: 2,
        stripe_bytes: 4096,
        stripes: vec![(0, 0), (1, 0)],
        kind: SegmentKind::Striped,
    };
    let group = assemble_small(&small_layout(2, 4, vec![striped]), 5 * 1024).unwrap();
    assert_eq!(
        group.volumes[0].unreadable.as_deref(),
        Some("the LVM2 metadata is damaged")
    );
}

/// Opens `bytes` as a raw disk and touches every logical volume found:
/// never panics.
fn exercise(bytes: &[u8]) {
    let Ok((image, mut disk)) =
        DiskImage::open(Cursor::new(bytes), bytes.len() as u64, ContainerKind::RAW)
    else {
        return;
    };
    for volume in &image.volumes {
        let _ = diagnose(&mut disk, volume, None);
        for logical in volume.group.iter().flat_map(|group| group.volumes.iter()) {
            let _ = diagnose(&mut disk, logical, None);
            let mut head = vec![0; 4096];
            let _ = logical.reader(&mut disk).read(&mut head);
            if let Ok(Some(fs)) = logical.open_fs(&mut disk) {
                let _ = fs.scan(
                    &mut logical.reader(&mut disk),
                    ScanLimits {
                        max_entries: 1000,
                        max_depth: 16,
                    },
                    &CancelToken::default(),
                    &mut |_| Ok(()),
                );
            }
        }
    }
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// Where the bytes of the current metadata text of the PV at `start` lie
/// (offsets in `bytes`, in order; empty when the header points nowhere
/// sensible).
fn text_bytes(bytes: &[u8], start: usize) -> Vec<usize> {
    let area = start + 4096;
    let (size, offset, len) = (
        le64(bytes, area + 32),
        le64(bytes, area + 40),
        le64(bytes, area + 48),
    );
    if size <= 512 || size > 1 << 20 || offset < 512 || offset >= size || len > size - 512 {
        return Vec::new();
    }
    let (Ok(size), Ok(offset), Ok(len)) = (
        usize::try_from(size),
        usize::try_from(offset),
        usize::try_from(len),
    ) else {
        return Vec::new();
    };
    (0..len)
        .map(|index| {
            let at = offset + index;
            if at < size {
                area + at
            } else {
                area + 512 + at - size
            }
        })
        .filter(|at| *at < bytes.len())
        .collect()
}

/// Re-signs the label, the metadata area header and the current metadata
/// text of the PV at `start` of `bytes` (after changes).
fn resign(bytes: &mut [u8], start: usize) {
    let label = start + 512;
    let sum = crc(INITIAL_CRC, &bytes[label + 20..label + 512]);
    bytes[label + 16..label + 20].copy_from_slice(&sum.to_le_bytes());
    let area = start + 4096;
    let text: Vec<u8> = text_bytes(bytes, start)
        .into_iter()
        .map(|at| bytes[at])
        .collect();
    let sum = crc(INITIAL_CRC, &text);
    bytes[area + 56..area + 60].copy_from_slice(&sum.to_le_bytes());
    let sum = crc(INITIAL_CRC, &bytes[area + 4..area + 512]);
    bytes[area..area + 4].copy_from_slice(&sum.to_le_bytes());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Random changes to the label, the PV header and the metadata area
    /// header (CRCs recomputed, so the readers see them) never panic.
    #[test]
    fn corrupted_headers_never_panic(
        flips in proptest::collection::vec((0..512_usize, any::<u8>()), 1..8),
        area in proptest::collection::vec((0..512_usize, any::<u8>()), 0..4),
        sign in any::<bool>(),
    ) {
        let mut bytes = fixture("lvm-gpt.img");
        let (start, _) = GPT_PV;
        for (at, value) in flips {
            bytes[start + 512 + at] = value;
        }
        for (at, value) in area {
            bytes[start + 4096 + at] = value;
        }
        if sign {
            resign(&mut bytes, start);
        }
        exercise(&bytes);
    }

    /// Random changes to the metadata text (its CRC recomputed) give an error
    /// or a group, never a panic or a read outside the PVs.
    #[test]
    fn corrupted_metadata_text_never_panics(
        flips in proptest::collection::vec((any::<proptest::sample::Index>(), any::<u8>()), 1..12),
        striped in any::<bool>(),
    ) {
        let (name, start) = if striped {
            ("lvm-striped.img", STRIPED_PVS[0].0)
        } else {
            ("lvm-gpt.img", GPT_PV.0)
        };
        let mut bytes = fixture(name);
        let text = text_bytes(&bytes, start);
        for (index, value) in flips {
            bytes[text[index.index(text.len())]] = value;
        }
        resign(&mut bytes, start);
        exercise(&bytes);
    }

    /// Damaged or truncated images never panic.
    #[test]
    fn truncated_and_flipped_images_never_panic(
        cut in 0..4_194_304_usize,
        flips in proptest::collection::vec((0..4_194_304_usize, any::<u8>()), 0..16),
        luks in any::<bool>(),
    ) {
        let mut bytes = fixture(if luks { "lvm-luks.img" } else { "lvm-striped.img" });
        for (at, value) in flips {
            let len = bytes.len();
            bytes[at % len] = value;
        }
        bytes.truncate(cut.min(bytes.len()));
        exercise(&bytes);
    }

    /// The text parser returns a value or an error for any input.
    #[test]
    fn any_text_parses_or_fails(text in proptest::collection::vec(any::<u8>(), 0..2048)) {
        let _ = text::parse(&text);
        let _ = layout(&text);
    }

    /// Random segment layouts give a map whose every byte lies inside the
    /// data area of one member, or a refusal.
    #[test]
    fn random_segment_maps_stay_inside_their_members(
        segments in proptest::collection::vec(
            (1..6_u64, proptest::collection::vec((0..3_usize, 0..12_u64), 1..4), 0..3_u32),
            1..4,
        ),
    ) {
        let mut start = 0;
        let layouts: Vec<SegmentLayout> = segments
            .into_iter()
            .map(|(count, stripes, chunk)| {
                let segment = SegmentLayout {
                    start_extent: start,
                    extent_count: count * stripes.len() as u64,
                    stripe_bytes: 512 << chunk,
                    stripes,
                    kind: SegmentKind::Striped,
                };
                start += segment.extent_count;
                segment
            })
            .collect();
        let member_len = 9 * 1024;
        let Ok(group) = assemble_small(&small_layout(3, 8, layouts), member_len) else {
            return Ok(());
        };
        for volume in &group.volumes {
            let Some(Layer::Logical(map)) = volume.layers.last() else {
                continue;
            };
            let mut offset = 0;
            while offset < map.size {
                let (at, run) = map.locate(offset).unwrap();
                prop_assert!(run > 0);
                // Inside one member's data area.
                let member = at / member_len;
                prop_assert!(member < 3);
                prop_assert!(at % member_len >= 1024);
                prop_assert!((at + run - 1) / member_len == member);
                offset += run;
            }
            prop_assert_eq!(offset, map.size);
            // Writable, and every write maps inside one member's data area.
            prop_assert!(map.writable());
            for (start, len) in [(0, map.size), (map.size / 3, map.size / 2 + 1)] {
                let targets = map.targets(start, len.min(map.size - start)).unwrap();
                prop_assert_eq!(
                    targets.iter().map(|target| target.len).sum::<u64>(),
                    len.min(map.size - start)
                );
                for target in targets {
                    let member = target.offset / member_len;
                    prop_assert!(target.offset % member_len >= 1024);
                    prop_assert!((target.offset + target.len - 1) / member_len == member);
                }
            }
            prop_assert!(map.targets(map.size - 1, 2).is_none());
        }
    }
}
