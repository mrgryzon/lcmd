//! Writing into file systems on LVM2 logical volumes below the archive
//! layer: writes go through the segment map ([`MappedDevice`]) and never
//! touch a byte outside the volume's extents (labels, metadata areas, other
//! volumes, the partition table), a write that would leave the volume or its
//! members' data areas fails before anything is written, and a FAT write
//! into a striped volume interrupted at every step leaves the volume
//! readable and safe to change (or refused because its FAT copies differ).
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use super::super::device::{DiskWriter, ImageFile};
use super::super::filesystem::{ScanLimits, VolumeWriter};
use super::super::volume_manager::{
    GroupLayout, LogicalFacts, MappedDevice, MappedReader, MemberLayout, Piece, RegionMap,
    SegmentLayout, write_refusal,
};
use super::super::{ContainerKind, DiskImage, Layer, Volume, test_fixtures};
use super::label;
use crate::archive::fat::write::{FatWriteError, FatWriter, UnsafeVolume};
use crate::archive::fat::{FatError, FatVolume, Limits, Region};
use crate::archive::writable::FileWrite;
use crate::vfs::CancelToken;

/// An image in memory whose writes (and syncs) fail once `budget` of them
/// were made: the failing write stores the whole sectors of its first half
/// (a torn write), and everything after it fails (as in
/// `vdisk/write_tests.rs`).
#[derive(Clone)]
struct Failing {
    data: Arc<Mutex<Cursor<Vec<u8>>>>,
    budget: Arc<Mutex<usize>>,
    made: Arc<AtomicUsize>,
    torn: Arc<AtomicBool>,
}

impl Failing {
    fn new(bytes: Vec<u8>, budget: usize) -> Self {
        Self {
            data: Arc::new(Mutex::new(Cursor::new(bytes))),
            budget: Arc::new(Mutex::new(budget)),
            made: Arc::new(AtomicUsize::new(0)),
            torn: Arc::new(AtomicBool::new(false)),
        }
    }

    fn contents(&self) -> Vec<u8> {
        self.data.lock().unwrap().get_ref().clone()
    }

    fn spend(&self) -> bool {
        self.made.fetch_add(1, Ordering::SeqCst);
        let mut budget = self.budget.lock().unwrap();
        match budget.checked_sub(1) {
            Some(left) => {
                *budget = left;
                true
            }
            None => false,
        }
    }
}

impl Read for Failing {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.data.lock().unwrap().read(buffer)
    }
}

impl Seek for Failing {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.data.lock().unwrap().seek(from)
    }
}

impl Write for Failing {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.spend() {
            return self.data.lock().unwrap().write(buffer);
        }
        if !self.torn.swap(true, Ordering::SeqCst) {
            let mut data = self.data.lock().unwrap();
            let start = data.position();
            let half = start + buffer.len() as u64 / 2;
            let end = half - half % 512;
            if end > start {
                let len = usize::try_from(end - start).unwrap();
                data.write_all(&buffer[..len])?;
            }
        }
        Err(io::Error::other("interrupted"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ImageFile for Failing {
    fn sync(&mut self) -> io::Result<()> {
        if self.spend() {
            Ok(())
        } else {
            Err(io::Error::other("interrupted"))
        }
    }
}

/// The opened image `bytes` and its logical volume `name`.
fn logical(bytes: &[u8], name: &str) -> (DiskImage, Volume) {
    let (image, _) = DiskImage::open(
        Cursor::new(bytes.to_vec()),
        bytes.len() as u64,
        ContainerKind::RAW,
    )
    .unwrap();
    let volume = image
        .volumes
        .iter()
        .filter_map(|volume| volume.group.as_ref())
        .flat_map(|group| group.volumes.iter())
        .find(|volume| volume.folder.starts_with(&format!("{name} – ")))
        .unwrap()
        .clone();
    (image, volume)
}

fn map_of(volume: &Volume) -> Arc<RegionMap> {
    match volume.layers.as_slice() {
        [Layer::Logical(map)] => map.clone(),
        other => panic!("not a logical volume on the disk: {other:?}"),
    }
}

/// The ranges of the disk that the logical volume's extents cover.
fn extents(map: &RegionMap) -> Vec<(u64, u64)> {
    let mut ranges: Vec<(u64, u64)> = map
        .pieces
        .iter()
        .flat_map(|piece| {
            let area = piece.len / piece.stripes.len() as u64;
            piece
                .stripes
                .iter()
                .map(move |start| (*start, start + area))
        })
        .collect();
    ranges.sort_unstable();
    ranges
}

/// Every byte of `after` outside `ranges` is the byte of `before`.
fn assert_unchanged_outside(before: &[u8], after: &[u8], ranges: &[(u64, u64)], label: &str) {
    assert_eq!(before.len(), after.len(), "{label}");
    let mut at = 0_usize;
    for &(start, end) in ranges {
        let start = usize::try_from(start).unwrap();
        assert!(
            before[at..start] == after[at..start],
            "{label}: changed between {at} and {start}"
        );
        at = at.max(usize::try_from(end).unwrap());
    }
    assert!(before[at..] == after[at..], "{label}: changed after {at}");
}

/// The bytes of the logical volume `map` of the disk `bytes`.
fn volume_bytes(bytes: &[u8], map: &Arc<RegionMap>) -> Vec<u8> {
    let mut out = Vec::new();
    MappedReader::new(Cursor::new(bytes), map.clone())
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// The FAT volume of the logical volume `map` of `bytes` is readable, and
/// the FAT writer finds it safe to change (the clusters lost) or refuses it
/// because its FAT copies differ (`None`).
fn assert_fat_safe(bytes: &[u8], map: &Arc<RegionMap>, label: &str) -> Option<u64> {
    let volume = volume_bytes(bytes, map);
    let region = Region::whole(volume.len() as u64);
    let cancel = CancelToken::default();
    let mut reader = Cursor::new(volume);
    let fat = FatVolume::open(&mut reader, region, false)
        .unwrap_or_else(|error| panic!("{label}: {error}"));
    fat.scan(&mut reader, Limits::default(), &cancel, &mut |_| {
        Ok::<(), FatError>(())
    })
    .unwrap_or_else(|error| panic!("{label}: {error}"));
    match FatWriter::open(reader, region, false, Limits::default(), &cancel) {
        Ok(mut writer) => Some(u64::from(
            writer
                .check(&cancel)
                .unwrap_or_else(|error| panic!("{label}: {error}"))
                .lost,
        )),
        Err(FatWriteError::Unsafe(UnsafeVolume::FatCopiesDiffer)) => None,
        Err(error) => panic!("{label}: {error}"),
    }
}

/// The writer of the file system of `volume` on the image `file`.
fn writer(
    file: Failing,
    len: u64,
    image: &DiskImage,
    volume: &Volume,
) -> Result<Box<dyn VolumeWriter>, String> {
    let disk = DiskWriter::open(Box::new(file), len, &image.disk).map_err(|e| e.to_string())?;
    let device = MappedDevice::new(Arc::new(Mutex::new(disk)), map_of(volume), volume.region)
        .map_err(|e| e.to_string())?;
    volume
        .driver()
        .ok_or("no file system")?
        .open_writer(
            Box::new(device),
            volume.region.len,
            ScanLimits {
                max_entries: 10_000,
                max_depth: 32,
            },
            &CancelToken::default(),
        )
        .map_err(|error| error.to_string())
}

/// Creates a folder, writes a file of `size` bytes into it (across many
/// stripe chunks), deletes `README.TXT`, renames the folder and syncs.
fn change(writer: &mut dyn VolumeWriter, size: usize) -> Result<(), String> {
    let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let data: Vec<u8> = (0..size).map(|i| u8::try_from(i % 251).unwrap()).collect();
    writer
        .create_dir("Folder", now)
        .map_err(|e| e.to_string())?;
    writer
        .write_file(
            "Folder/data with a long name.bin",
            &mut data.as_slice(),
            Some(size as u64),
            FileWrite {
                now,
                overwrite: false,
            },
            &CancelToken::default(),
        )
        .map_err(|e| e.to_string())?;
    writer
        .remove_file("README.TXT")
        .map_err(|e| e.to_string())?;
    writer
        .rename("Folder", "Renamed")
        .map_err(|e| e.to_string())?;
    writer.sync().map_err(|e| e.to_string())
}

/// The image `original` after the change to its LV `name`, interrupted after
/// `budget` writes, and how many writes it made.
fn changed(
    original: &[u8],
    name: &str,
    size: usize,
    budget: usize,
) -> (Vec<u8>, Result<(), String>, usize) {
    let (image, volume) = logical(original, name);
    let file = Failing::new(original.to_vec(), budget);
    let result = writer(file.clone(), original.len() as u64, &image, &volume)
        .and_then(|mut writer| change(writer.as_mut(), size));
    (file.contents(), result, file.made.load(Ordering::SeqCst))
}

#[test]
fn interrupted_writes_into_a_striped_logical_volume_leave_its_fat_safe() {
    const SIZE: usize = 120_000;
    let original = test_fixtures::vdisk("lvm-striped.img");
    let (_, volume) = logical(&original, "stripes");
    let map = map_of(&volume);
    assert_eq!(map.pieces[0].stripes.len(), 2);
    let covered = extents(&map);
    let (complete, result, total) = changed(&original, "stripes", SIZE, usize::MAX);
    result.unwrap();
    assert_eq!(assert_fat_safe(&complete, &map, "complete"), Some(0));
    assert_unchanged_outside(&original, &complete, &covered, "complete");
    // The other LV of the group is untouched.
    let (_, spanned) = logical(&complete, "spanned");
    assert_eq!(
        volume_bytes(&complete, &map_of(&spanned)),
        volume_bytes(&original, &map_of(&spanned))
    );
    assert!(total > 10, "{total} writes");
    for budget in 0..total {
        let label = format!("interrupted after {budget} of {total} writes");
        let (bytes, result, _) = changed(&original, "stripes", SIZE, budget);
        assert!(result.is_err(), "{label}");
        assert_unchanged_outside(&original, &bytes, &covered, &label);
        assert_fat_safe(&bytes, &map, &label);
    }
}

#[test]
fn linear_logical_volumes_in_two_segments_take_changes() {
    let original = test_fixtures::vdisk("lvm-gpt.img");
    let (image, volume) = logical(&original, "data");
    let map = map_of(&volume);
    assert_eq!(map.pieces.len(), 2);
    let file = Failing::new(original.clone(), usize::MAX);
    let mut writer = writer(file.clone(), original.len() as u64, &image, &volume).unwrap();
    // DATA.TXT stands in for README.TXT.
    writer.rename("DATA.TXT", "README.TXT").unwrap();
    change(writer.as_mut(), 300_000).unwrap();
    let after = file.contents();
    assert_eq!(assert_fat_safe(&after, &map, "linear"), Some(0));
    assert_unchanged_outside(&original, &after, &extents(&map), "linear");
}

#[test]
fn mapped_devices_never_write_outside_their_volume() {
    let original = test_fixtures::vdisk("lvm-striped.img");
    let (image, volume) = logical(&original, "stripes");
    let map = map_of(&volume);
    let file = Failing::new(original.clone(), usize::MAX);
    let disk = DiskWriter::open(Box::new(file.clone()), original.len() as u64, &image.disk)
        .map(|disk| Arc::new(Mutex::new(disk)))
        .unwrap();
    let mut device = MappedDevice::new(disk.clone(), map.clone(), volume.region).unwrap();
    // Past the end, and across it: refused before anything is written.
    device.seek(SeekFrom::Start(volume.region.len)).unwrap();
    assert!(device.write(b"x").is_err());
    device.seek(SeekFrom::End(-2)).unwrap();
    assert_eq!(
        device.write(b"abcd").unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    // A region past the end of the volume cannot be opened.
    let beyond = Region {
        offset: 512,
        len: volume.region.len,
    };
    assert!(MappedDevice::new(disk.clone(), map.clone(), beyond).is_err());
    // A map reaching outside its bounds cannot be opened, and a write that
    // would reach outside them fails whole: with the second PV's data area
    // out of bounds, a write across a chunk boundary from the first PV into
    // the second writes neither.
    let mut narrow = (*map).clone();
    narrow.bounds.truncate(1);
    assert!(!narrow.writable());
    assert!(MappedDevice::new(disk.clone(), Arc::new(narrow.clone()), volume.region).is_err());
    let chunk = map.pieces[0].stripe_bytes;
    assert!(narrow.targets(0, chunk).is_some());
    assert!(narrow.targets(chunk - 1, 2).is_none());
    assert_eq!(file.contents(), original);
    // Reads stop at the end of the volume and match the reader's.
    device.seek(SeekFrom::End(-3)).unwrap();
    let mut tail = Vec::new();
    device.read_to_end(&mut tail).unwrap();
    assert_eq!(tail.len(), 3);
    device.seek(SeekFrom::Start(0)).unwrap();
    let mut all = Vec::new();
    device.read_to_end(&mut all).unwrap();
    assert_eq!(all, volume_bytes(&original, &map));
    // A write across a chunk boundary lands in both stripes.
    device.seek(SeekFrom::Start(chunk - 2)).unwrap();
    device.write_all(b"abcd").unwrap();
    device.sync().unwrap();
    let after = file.contents();
    let first = usize::try_from(map.pieces[0].stripes[0] + chunk).unwrap();
    let second = usize::try_from(map.pieces[0].stripes[1]).unwrap();
    assert_eq!(&after[first - 2..first], b"ab");
    assert_eq!(&after[second..second + 2], b"cd");
    assert_unchanged_outside(&original, &after, &extents(&map), "two bytes");
}

/// The label sectors and metadata areas of every PV are kept out of the
/// bounds of the maps.
#[test]
fn labels_and_metadata_areas_are_never_inside_the_bounds() {
    let bytes = test_fixtures::vdisk("lvm-striped.img");
    let (_, volume) = logical(&bytes, "stripes");
    let map = map_of(&volume);
    // One bound per PV: from pe_start (64 KiB) to the end of its extents.
    assert_eq!(
        map.bounds,
        [
            Region {
                offset: 1_048_576 + 65_536,
                len: 16 * 65_536,
            },
            Region {
                offset: 2_162_688 + 65_536,
                len: 16 * 65_536,
            },
        ]
    );
    let header = label::parse_header(&bytes[1_048_576..1_048_576 + 2048]).unwrap();
    for area in &header.metadata {
        let start = 1_048_576 + area.offset;
        assert!(start + area.size <= map.bounds[0].offset);
    }
}

fn facts(types: &[&str], unwritable: Option<&str>) -> LogicalFacts {
    LogicalFacts {
        manager: "LVM2",
        group: "vg".into(),
        name: "lv".into(),
        id: "id".into(),
        size: 1024,
        types: types.iter().map(|kind| (*kind).to_owned()).collect(),
        segments: Vec::new(),
        unwritable: unwritable.map(str::to_owned),
    }
}

#[test]
fn only_striped_volumes_straight_on_the_disk_are_writable() {
    let map = Arc::new(RegionMap {
        size: 1024,
        pieces: vec![Piece {
            start: 0,
            len: 1024,
            stripe_bytes: 1024,
            stripes: vec![4096],
        }],
        bounds: vec![Region {
            offset: 4096,
            len: 1024,
        }],
    });
    let striped = facts(&["striped"], None);
    assert_eq!(
        write_refusal(&[Layer::Logical(map.clone())], &striped),
        None
    );
    // Other segment types are named.
    assert_eq!(
        write_refusal(
            &[Layer::Logical(map.clone())],
            &facts(&["striped", "raid1"], Some("raid1"))
        )
        .as_deref(),
        Some("Files on LVM2 logical volumes of type raid1 cannot be changed yet")
    );
    // Inside another volume.
    let nested = [
        Layer::Region(Region::whole(8192)),
        Layer::Logical(map.clone()),
    ];
    assert_eq!(
        write_refusal(&nested, &striped).as_deref(),
        Some("Files on logical volumes inside other volumes cannot be changed yet")
    );
    // A map outside its bounds.
    let mut outside = (*map).clone();
    outside.bounds[0].offset += 512;
    assert!(
        write_refusal(&[Layer::Logical(Arc::new(outside))], &striped)
            .is_some_and(|reason| reason.contains("data areas"))
    );
    // The LVM2 manager writes only `striped` volumes.
    let manager: &dyn super::super::volume_manager::VolumeManager = &super::LVM2;
    assert!(manager.writes("striped"));
    for kind in ["raid1", "mirror", "thin", "thin-pool", "snapshot", "cache"] {
        assert!(!manager.writes(kind), "{kind}");
    }
}

/// A member whose data area overlaps a range its manager keeps (here: data
/// from byte 0, over the label) has no bounds: its volumes are refused.
#[test]
fn data_areas_over_a_label_are_not_writable() {
    use super::super::volume_manager::{Found, GroupMember, LogicalLayout, assemble};
    use super::super::{FILE_SYSTEMS, FileSystem};
    let layout = GroupLayout {
        id: "vg".into(),
        name: "vg".into(),
        generation: 1,
        extent_bytes: 1024,
        members: vec![MemberLayout {
            id: "pv0".into(),
            display_id: "pv0".into(),
            name: "pv0".into(),
            data_start: 0,
            extents: 4,
        }],
        volumes: vec![LogicalLayout {
            name: "lv".into(),
            id: "lv".into(),
            visible: true,
            extents: 4,
            segments: Ok(vec![SegmentLayout {
                start_extent: 0,
                extent_count: 4,
                stripe_bytes: 0,
                stripes: vec![(0, 0)],
                kind: super::SegmentKind::Striped,
            }]),
            types: vec!["striped".into()],
        }],
    };
    let member = GroupMember {
        manager: &super::LVM2,
        id: "pv0".into(),
        layout: Some(Arc::new(layout)),
        facts: Vec::new(),
        reserved: vec![Region {
            offset: 512,
            len: 512,
        }],
    };
    let found = [Found {
        region: Region {
            offset: 0,
            len: 4096,
        },
        member: &member,
    }];
    let group = assemble(&mut Cursor::new(vec![0; 4096]), &[], &found, FILE_SYSTEMS)
        .unwrap()
        .remove(0)
        .unwrap();
    let volume = &group.volumes[0];
    assert_eq!(volume.file_system, FileSystem::Unknown);
    let map = map_of(volume);
    assert_eq!(map.bounds, []);
    assert!(!map.writable());
    assert!(write_refusal(&volume.layers, volume.logical.as_ref().unwrap()).is_some());
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

    /// A FAT volume on a striped logical volume damaged anywhere (the boot
    /// sector, the FATs, the directories, the data): writing into it fails
    /// or succeeds, never panics, and never changes a byte outside the
    /// volume's extents.
    #[test]
    fn damaged_volumes_on_logical_volumes_never_leave_their_extents(
        edits in proptest::collection::vec((0..1_048_576_u64, proptest::prelude::any::<u8>()), 1..24),
    ) {
        let mut original = test_fixtures::vdisk("lvm-striped.img");
        let (_, volume) = logical(&original, "stripes");
        let map = map_of(&volume);
        for (offset, value) in edits {
            // Edits within the first 64 KiB hit the boot sector and FATs
            // more often.
            let offset = if value % 2 == 0 { offset % 65_536 } else { offset };
            let (at, _) = map.locate(offset).unwrap();
            original[usize::try_from(at).unwrap()] = value;
        }
        let (image, volume) = logical(&original, "stripes");
        let file = Failing::new(original.clone(), usize::MAX);
        if let Ok(mut writer) = writer(file.clone(), original.len() as u64, &image, &volume) {
            let _ = change(writer.as_mut(), 40_000);
        }
        assert_unchanged_outside(&original, &file.contents(), &extents(&map), "damaged");
    }
}
