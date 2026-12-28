//! Differencing (snapshot) and undo VDIs: the header's UUIDs, reads through
//! a chain (free blocks from the parent, zero blocks as zeros), parents found
//! through the machine file and by their UUID, the refusals of the parent
//! chain, the note on a changed parent, writes that copy the parent's bytes
//! first, interrupted writes, and corrupted headers and block maps. The
//! children are built by `tests/support/vdisk_builder.rs` (`vdi_child`) over
//! `qcow2-mbr.vdi` (made by qemu-img): no tool in the dev container writes
//! them.
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use super::super::container::{ContainerKind, Siblings};
use super::super::device::{
    ChainEntry, Disk, DiskWriter, ImageFile, ParentDisk, ParentImage, PartitionDevice,
};
use super::super::diagnosis::{Category, ParentProblem, Refusal};
use super::super::filesystem::{FsDriver, ScanLimits};
use super::super::parent::{Resolved, assemble, child_of, resolve};
use super::super::test_builder::{
    BuiltContainer, VDI_DIFFERENCING, VDI_NORMAL, VDI_UNDO, VDI_UUID_CREATE, VDI_UUID_LINKAGE,
    VDI_UUID_MODIFY, VDI_UUID_PARENT_MODIFY, VboxMedium, set_vdi_uuid, uuid_text, vbox_file, vdi,
    vdi_child, vdi_uuid,
};
use super::super::test_fixtures as fixtures;
use super::super::{CONTAINERS, DiskError, DiskImage, FILE_SYSTEMS, Volume};
use super::*;
use crate::archive::fat::write::{FatWriteError, FatWriter, UnsafeVolume};
use crate::archive::fat::{FatError, FatVolume, Limits, Region};
use crate::archive::writable::FileWrite;
use crate::vfs::{CancelToken, ReadSeek};

const KIND: ContainerKind = ContainerKind::VDI;
/// The blocks of the children (`VirtualBox` writes 1 MiB; small ones make
/// more blocks to mix).
const BLOCK: usize = 64 << 10;
/// The base: 4 MiB, MBR, FAT12 from 1 MiB on; 1 MiB blocks, the first two
/// allocated (qemu-img).
const BASE: &str = "qcow2-mbr.vdi";

fn open_bytes(bytes: &[u8]) -> Result<Disk, DiskError> {
    open_with_header(&mut Cursor::new(bytes), bytes.len() as u64, None).map(|(disk, _)| disk)
}

fn id(byte: u8) -> [u8; 16] {
    [byte; 16]
}

fn sectors(count: usize, byte: u8) -> Vec<u8> {
    vec![byte; count * 512]
}

/// A parent image in memory.
#[derive(Debug)]
struct MemImage(Vec<u8>);

impl ParentImage for MemImage {
    fn open(&self) -> io::Result<Box<dyn ReadSeek + Send>> {
        Ok(Box::new(Cursor::new(self.0.clone())))
    }
}

/// `disk` with the image `parent` (whose disk is `parent_disk`, with its
/// own parent if it has one) as its parent.
fn with_parent(disk: Disk, parent: &[u8], parent_disk: Disk) -> Disk {
    disk.with_parent(ParentDisk {
        disk: Arc::new(parent_disk),
        image: Arc::new(MemImage(parent.to_vec())),
        entry: Arc::new(ChainEntry {
            format: "VDI disk image",
            kind: "archive/vdi",
            path: PathBuf::from("parent.vdi"),
            file_size: parent.len() as u64,
            disk_size: 0,
            identity: None,
        }),
    })
}

/// The logical bytes of `disk` read from `image`.
fn logical(disk: &Disk, image: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    disk.reader(Cursor::new(image.to_vec()))
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

/// `current` with `writes` over it and the blocks `zeros` (of `BLOCK`
/// bytes, not written) zeroed: what a child made by `vdi_child` reads.
fn apply(current: &[u8], writes: &[(usize, Vec<u8>)], zeros: &[usize]) -> Vec<u8> {
    let mut disk = current.to_vec();
    for index in zeros {
        disk[index * BLOCK..(index + 1) * BLOCK].fill(0);
    }
    for (at, data) in writes {
        disk[*at..at + data.len()].copy_from_slice(data);
    }
    disk
}

/// The writes of a middle image of a disk of `size` bytes: inside a block,
/// over a block boundary, the last sector.
fn mid_writes(size: usize) -> Vec<(usize, Vec<u8>)> {
    vec![
        (0x1_0000 + 100, vec![0xB1; 3000]),
        (0x2_3000, sectors(16, 0xB3)),
        (0x3_FF00, vec![0xB5; 512]),
        (size - 512, sectors(1, 0xB4)),
    ]
}

/// The writes of a top image: over the middle's data in part, and in a
/// block of its own.
fn top_writes() -> Vec<(usize, Vec<u8>)> {
    vec![
        (0x1_0000 + 512, sectors(1, 0xC1)),
        (0x5_0000, sectors(4, 0xC3)),
    ]
}

/// The last block of `BLOCK` bytes of `disk` (in the FAT partition's data
/// area, after its tables and root folder) that is not all zeros and that
/// `writes` do not touch (a zero block of the middle image over it shows).
fn data_block(disk: &[u8], writes: &[(usize, Vec<u8>)]) -> usize {
    (17..disk.len() / BLOCK)
        .rev()
        .find(|index| {
            let range = index * BLOCK..(index + 1) * BLOCK;
            disk[range.clone()].iter().any(|byte| *byte != 0)
                && writes
                    .iter()
                    .all(|(at, data)| at + data.len() <= range.start || *at >= range.end)
        })
        .expect("a block with data")
}

/// A two-level chain over the VDI `base`: the middle image (with a zero
/// block over the base's data) and the top image (of type `top_type`, with a
/// zero block over the middle's data), the top's disk with its chain, and the
/// logical bytes it must read.
fn chain_over(base: &[u8], top_type: u32) -> (BuiltContainer, BuiltContainer, Disk, Vec<u8>) {
    let base_disk = open_bytes(base).unwrap();
    let base_logical = logical(&base_disk, base);
    let size = base_logical.len();
    let writes = mid_writes(size);
    let zero = data_block(&base_logical, &writes);
    let mid = vdi_child(
        &base_logical,
        BLOCK,
        VDI_DIFFERENCING,
        base,
        id(0x22),
        &writes,
        &[zero],
    );
    let mid_logical = apply(&base_logical, &writes, &[zero]);
    // Block 2 holds the middle's sectors at 0x2_3000.
    let top = vdi_child(
        &mid_logical,
        BLOCK,
        top_type,
        &mid.bytes,
        id(0x33),
        &top_writes(),
        &[2],
    );
    let expected = apply(&mid_logical, &top_writes(), &[2]);
    let mid_disk = with_parent(open_bytes(&mid.bytes).unwrap(), base, base_disk);
    let top_disk = with_parent(open_bytes(&top.bytes).unwrap(), &mid.bytes, mid_disk);
    (mid, top, top_disk, expected)
}

#[test]
fn every_vdi_reports_its_uuid_and_children_name_their_parent_by_its_uuid() {
    let base = fixtures::vdisk(BASE);
    let disk = open_bytes(&base).unwrap();
    let created = vdi_uuid(&base, VDI_UUID_CREATE);
    assert_eq!(
        disk.identities(),
        [Identity::new("UUID", guid_text(&created))]
    );
    assert!(disk.parent_link().is_none());
    assert!(disk.parent_scan().is_none());
    let base_logical = logical(&disk, &base);
    for (image_type, variant) in [(VDI_DIFFERENCING, "Differencing"), (VDI_UNDO, "Undo")] {
        let child = vdi_child(&base_logical, BLOCK, image_type, &base, id(7), &[], &[]);
        let opened = open_bytes(&child.bytes).unwrap();
        assert_eq!(
            opened.identities(),
            [Identity::new("UUID", guid_text(&id(7)))]
        );
        let link = opened.parent_link().expect("a parent link");
        assert_eq!(
            link.identities,
            [Identity::new("UUID", guid_text(&created))]
        );
        assert_eq!(link.format, Some(KIND));
        // No machine file to say where it is.
        assert!(link.paths.is_empty(), "{:?}", link.paths);
        let scan = opened.parent_scan().unwrap();
        assert_eq!((scan.suffix, scan.at), (".vdi", VDI_UUID_CREATE));
        assert_eq!(scan.bytes, created);
        assert_eq!(
            opened.parent_version(),
            Some(&Identity::new(
                "uuidModify",
                guid_text(&vdi_uuid(&base, VDI_UUID_MODIFY))
            ))
        );
        let mut modify = id(7);
        modify[15] ^= 0xFF;
        assert_eq!(
            opened.version(),
            Some(&Identity::new("uuidModify", guid_text(&modify)))
        );
        let info = info(&mut Cursor::new(&child.bytes), child.bytes.len() as u64);
        assert_eq!(info.variant.as_deref(), Some(variant));
        // Not readable before the chain is resolved.
        let Err(DiskError::Refused(refusal)) =
            DiskImage::from_disk(Cursor::new(&child.bytes), KIND, opened, FILE_SYSTEMS)
        else {
            panic!("opened without its parent");
        };
        assert_eq!(
            refusal.category,
            Category::ParentImage(ParentProblem::Missing)
        );
    }
    // A child without uuidLinkage names no parent; images without UUIDs
    // report no identity.
    let mut orphan = vdi_child(
        &base_logical,
        BLOCK,
        VDI_DIFFERENCING,
        &base,
        id(7),
        &[],
        &[],
    );
    set_vdi_uuid(&mut orphan.bytes, VDI_UUID_LINKAGE, [0; 16]);
    let opened = open_bytes(&orphan.bytes).unwrap();
    assert!(
        opened.parent_link().unwrap().identities.is_empty(),
        "{:?}",
        opened.parent_link().unwrap().identities
    );
    assert!(opened.parent_scan().is_none());
    let plain = vdi(&base_logical, 1 << 20, VDI_NORMAL);
    assert!(
        open_bytes(&plain.bytes).unwrap().identities().is_empty(),
        "{:?}",
        open_bytes(&plain.bytes).unwrap().identities()
    );
}

#[test]
fn two_level_chains_read_like_the_flattened_disk() {
    let base = fixtures::vdisk(BASE);
    for top_type in [VDI_DIFFERENCING, VDI_UNDO] {
        let (_, top, disk, expected) = chain_over(&base, top_type);
        let size = expected.len();
        assert_eq!(logical(&disk, &top.bytes), expected, "type {top_type}");
        // The zero blocks read as zeros over data below them.
        assert!(expected[2 * BLOCK..3 * BLOCK].iter().all(|byte| *byte == 0));
        // Reads in pieces that cross blocks of every level.
        let mut reader = disk.reader(Cursor::new(top.bytes.clone()));
        for (start, len) in [
            (0x1_0000 - 100, 3000),
            (0x1_0000 + 1000, 0x3_0000),
            (0x3_FF00 - 10, 600),
            (size - 700, 700),
        ] {
            reader.seek(SeekFrom::Start(start as u64)).unwrap();
            let mut piece = vec![0; len];
            reader.read_exact(&mut piece).unwrap();
            assert_eq!(piece, expected[start..start + len], "at {start}");
        }
        // The FAT volume lists through the chain.
        let (image, _) =
            DiskImage::from_disk(Cursor::new(top.bytes.clone()), KIND, disk, FILE_SYSTEMS).unwrap();
        assert!(image.volumes.iter().any(|volume| {
            volume
                .file_system
                .name()
                .is_some_and(|fs| fs.starts_with("FAT"))
        }));
    }
}

/// The UUIDs of the two snapshots of [`machine_folder`].
const FIRST: [u8; 16] = [0x51; 16];
const SECOND: [u8; 16] = [0x52; 16];

/// A snapshot's file name as `VirtualBox` names it.
fn snapshot_name(uuid: &[u8; 16]) -> String {
    format!("{{{}}}.vdi", uuid_text(uuid))
}

/// A machine folder as `VirtualBox` lays it out, in `dir`: `VM/VM.vbox`,
/// `VM/VM.vdi` (the base) and two snapshots in `VM/Snapshots/`, registered
/// in the machine file. Returns the paths (base, first, second) and the
/// disk the second reads.
fn machine_folder(dir: &Path) -> ([PathBuf; 3], Vec<u8>) {
    let base = fixtures::vdisk(BASE);
    let base_logical = logical(&open_bytes(&base).unwrap(), &base);
    let size = base_logical.len();
    let first = vdi_child(
        &base_logical,
        1 << 20,
        VDI_DIFFERENCING,
        &base,
        FIRST,
        &mid_writes(size),
        &[],
    );
    let first_logical = apply(&base_logical, &mid_writes(size), &[]);
    let second = vdi_child(
        &first_logical,
        1 << 20,
        VDI_DIFFERENCING,
        &first.bytes,
        SECOND,
        &top_writes(),
        &[],
    );
    let expected = apply(&first_logical, &top_writes(), &[]);
    let vm = dir.join("VM");
    std::fs::create_dir_all(vm.join("Snapshots")).unwrap();
    let paths = [
        vm.join("VM.vdi"),
        vm.join("Snapshots").join(snapshot_name(&FIRST)),
        vm.join("Snapshots").join(snapshot_name(&SECOND)),
    ];
    std::fs::write(&paths[0], &base).unwrap();
    std::fs::write(&paths[1], &first.bytes).unwrap();
    std::fs::write(&paths[2], &second.bytes).unwrap();
    let media = [
        VboxMedium {
            uuid: vdi_uuid(&base, VDI_UUID_CREATE),
            location: "VM.vdi".to_owned(),
            ..VboxMedium::default()
        },
        VboxMedium {
            uuid: FIRST,
            location: format!("Snapshots/{}", snapshot_name(&FIRST)),
            parent: Some(0),
            ..VboxMedium::default()
        },
        VboxMedium {
            uuid: SECOND,
            location: format!("Snapshots/{}", snapshot_name(&SECOND)),
            parent: Some(1),
            ..VboxMedium::default()
        },
    ];
    std::fs::write(vm.join("VM.vbox"), vbox_file(&media)).unwrap();
    (paths, expected)
}

/// The image at `path`, opened with the files next to it.
fn open_file(path: &Path) -> Disk {
    let bytes = std::fs::read(path).unwrap();
    let siblings = Siblings::of(path);
    open_with_header(
        &mut Cursor::new(&bytes),
        bytes.len() as u64,
        siblings.as_ref(),
    )
    .unwrap()
    .0
}

fn resolved(path: &Path) -> Result<Vec<Resolved>, DiskError> {
    resolve(
        &open_file(path),
        Some(path),
        CONTAINERS,
        &CancelToken::default(),
    )
}

fn refused(result: Result<Vec<Resolved>, DiskError>) -> Refusal {
    match result {
        Err(DiskError::Refused(refusal)) => *refusal,
        Err(other) => panic!("not a refusal: {other}"),
        Ok(_) => panic!("opened"),
    }
}

/// The canonical paths of the images of `chain`.
fn chain_paths(chain: &[Resolved]) -> Vec<PathBuf> {
    chain
        .iter()
        .map(|found| std::fs::canonicalize(&found.path).unwrap())
        .collect()
}

fn canonical(paths: &[&PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .map(|path| std::fs::canonicalize(path).unwrap())
        .collect()
}

/// The items of `refusal` as `name: value` lines.
fn item_lines(refusal: &Refusal) -> Vec<String> {
    refusal
        .items
        .iter()
        .map(|item| format!("{}: {}", item.name, item.value.clone().unwrap_or_default()))
        .collect()
}

#[test]
fn a_machine_folder_with_two_snapshots_shows_the_newest_state() {
    let dir = tempfile::tempdir().unwrap();
    let ([base, first, second], expected) = machine_folder(dir.path());
    // The machine file one folder up says where the parents are.
    let disk = open_file(&second);
    assert_eq!(
        disk.parent_link().unwrap().paths,
        [format!("../Snapshots/{}", snapshot_name(&FIRST))]
    );
    let chain = resolved(&second).unwrap();
    assert_eq!(chain_paths(&chain), canonical(&[&first, &base]));
    assert!(chain.iter().all(|found| found.notes.is_empty()));
    assert_eq!(
        chain[1].entry().identity,
        Some(Identity::new(
            "UUID",
            guid_text(&vdi_uuid(&std::fs::read(&base).unwrap(), VDI_UUID_CREATE))
        ))
    );
    let disk = assemble(disk, chain);
    assert_eq!(logical(&disk, &std::fs::read(&second).unwrap()), expected);
    // Writing the base or the first snapshot would break its child; the
    // newest image has none.
    let cancel = CancelToken::default();
    assert_eq!(
        child_of(&base, CONTAINERS, &cancel).unwrap(),
        Some(first.clone())
    );
    assert_eq!(
        child_of(&first, CONTAINERS, &cancel).unwrap(),
        Some(second.clone())
    );
    assert_eq!(child_of(&second, CONTAINERS, &cancel).unwrap(), None);
}

#[test]
fn without_a_machine_file_parents_are_found_by_their_uuid() {
    let dir = tempfile::tempdir().unwrap();
    let ([base, first, second], expected) = machine_folder(dir.path());
    std::fs::remove_file(dir.path().join("VM/VM.vbox")).unwrap();
    // Renamed: only the UUIDs tell. A decoy with another UUID, a folder and
    // (on Unix) a FIFO named like images are passed over.
    let renamed = dir.path().join("VM/old disk.VDI");
    std::fs::rename(&base, &renamed).unwrap();
    let moved = dir.path().join("VM/Snapshots/one.vdi");
    std::fs::rename(&first, &moved).unwrap();
    let mut decoy = std::fs::read(&renamed).unwrap();
    set_vdi_uuid(&mut decoy, VDI_UUID_CREATE, id(0x99));
    std::fs::write(dir.path().join("VM/Snapshots/a decoy.vdi"), &decoy).unwrap();
    std::fs::create_dir(dir.path().join("VM/Snapshots/folder.vdi")).unwrap();
    #[cfg(unix)]
    {
        let fifo = dir.path().join("VM/Snapshots/0 fifo.vdi");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
    }
    assert!(
        open_file(&second).parent_link().unwrap().paths.is_empty(),
        "{:?}",
        open_file(&second).parent_link().unwrap().paths
    );
    let chain = resolved(&second).unwrap();
    assert_eq!(chain_paths(&chain), canonical(&[&moved, &renamed]));
    let disk = assemble(open_file(&second), chain);
    assert_eq!(logical(&disk, &std::fs::read(&second).unwrap()), expected);
    // The base finds its child the same way.
    assert_eq!(
        child_of(&renamed, CONTAINERS, &CancelToken::default()).unwrap(),
        Some(moved)
    );
}

#[test]
fn a_stale_machine_file_does_not_hide_the_parent() {
    let dir = tempfile::tempdir().unwrap();
    let ([base, first, second], expected) = machine_folder(dir.path());
    // The machine file names files that are gone or another image.
    let vbox = dir.path().join("VM/VM.vbox");
    let text = std::fs::read_to_string(&vbox)
        .unwrap()
        .replace("location=\"VM.vdi\"", "location=\"gone.vdi\"")
        .replace(&snapshot_name(&FIRST), "../VM.vdi");
    std::fs::write(&vbox, text).unwrap();
    let chain = resolved(&second).unwrap();
    assert_eq!(chain_paths(&chain), canonical(&[&first, &base]));
    let disk = assemble(open_file(&second), chain);
    assert_eq!(logical(&disk, &std::fs::read(&second).unwrap()), expected);
}

#[test]
fn a_missing_parent_lists_where_it_was_looked_for() {
    let dir = tempfile::tempdir().unwrap();
    let ([base, first, _], _) = machine_folder(dir.path());
    std::fs::remove_file(&base).unwrap();
    let refusal = refused(resolved(&first));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Missing)
    );
    assert!(refusal.message.contains("VM.vdi"), "{}", refusal.message);
    let items = item_lines(&refusal);
    let snapshots = dir.path().join("VM").join("Snapshots");
    for expected in [
        "stored reference: ../VM.vdi".to_owned(),
        format!(
            "tried: {}: not found",
            snapshots.join("..").join("VM.vdi").display()
        ),
        format!(
            "tried: {}: 2 files named *.vdi searched for the identity",
            snapshots.display()
        ),
        format!(
            "tried: {}: 0 files named *.vdi searched for the identity",
            dir.path().join("VM").display()
        ),
    ] {
        assert!(items.contains(&expected), "{expected} in {items:#?}");
    }
    assert!(
        items
            .iter()
            .any(|item| item.starts_with("expected identity: UUID "))
    );
    // Without the machine file, the image names its parent by its UUID only.
    std::fs::remove_file(dir.path().join("VM/VM.vbox")).unwrap();
    let refusal = refused(resolved(&first));
    let base_uuid = guid_text(&vdi_uuid(&fixtures::vdisk(BASE), VDI_UUID_CREATE));
    assert_eq!(
        refusal.message,
        format!("The parent image with UUID {base_uuid} of this differencing image was not found")
    );
}

#[test]
fn a_parent_with_another_uuid_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let ([base, _, second], _) = machine_folder(dir.path());
    // The base got another UUID: the first snapshot (registered) is found,
    // its parent is not.
    let mut bytes = std::fs::read(&base).unwrap();
    set_vdi_uuid(&mut bytes, VDI_UUID_CREATE, id(0x77));
    std::fs::write(&base, &bytes).unwrap();
    let refusal = refused(resolved(&second));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Changed)
    );
    assert!(
        refusal.message.contains(&guid_text(&id(0x77))),
        "{}",
        refusal.message
    );
}

#[test]
fn loops_of_differencing_vdis_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    // a.vdi's parent is b.vdi and b.vdi's parent is a.vdi (each by the
    // other's UUID).
    let disk = vec![0; 1 << 20];
    let mut a = vdi_child(&disk, BLOCK, VDI_DIFFERENCING, &[0; 512], id(0xA), &[], &[]);
    let mut b = vdi_child(&disk, BLOCK, VDI_DIFFERENCING, &[0; 512], id(0xB), &[], &[]);
    set_vdi_uuid(&mut a.bytes, VDI_UUID_LINKAGE, id(0xB));
    set_vdi_uuid(&mut b.bytes, VDI_UUID_LINKAGE, id(0xA));
    std::fs::write(dir.path().join("a.vdi"), &a.bytes).unwrap();
    std::fs::write(dir.path().join("b.vdi"), &b.bytes).unwrap();
    let refusal = refused(resolved(&dir.path().join("a.vdi")));
    assert_eq!(refusal.category, Category::ParentImage(ParentProblem::Loop));
}

#[test]
fn a_parent_changed_after_the_snapshot_is_noted() {
    let dir = tempfile::tempdir().unwrap();
    let ([base, first, _], _) = machine_folder(dir.path());
    let mut bytes = std::fs::read(&base).unwrap();
    let before = vdi_uuid(&bytes, VDI_UUID_MODIFY);
    set_vdi_uuid(&mut bytes, VDI_UUID_MODIFY, id(0x44));
    std::fs::write(&base, &bytes).unwrap();
    let chain = resolved(&first).unwrap();
    assert_eq!(chain.len(), 1, "opened all the same");
    let notes: Vec<(&str, String)> = chain[0]
        .notes
        .iter()
        .map(|fact| (fact.label, fact.value.clone()))
        .collect();
    assert_eq!(
        notes,
        [(
            "Parent version",
            format!(
                "The parent image {} has uuidModify {}, not uuidModify {} as its child image says; it may have changed after the snapshot",
                chain[0].path.display(),
                guid_text(&id(0x44)),
                guid_text(&before)
            )
        )]
    );
    // A child that does not say (uuidParentModify not set): no note.
    let mut child = std::fs::read(&first).unwrap();
    set_vdi_uuid(&mut child, VDI_UUID_PARENT_MODIFY, [0; 16]);
    std::fs::write(&first, &child).unwrap();
    assert!(
        resolved(&first).unwrap()[0].notes.is_empty(),
        "{:?}",
        resolved(&first).unwrap()[0].notes
    );
}

/// An image file in memory.
#[derive(Clone, Default)]
struct Mem(Arc<Mutex<Cursor<Vec<u8>>>>);

impl Mem {
    fn new(bytes: Vec<u8>) -> Self {
        Self(Arc::new(Mutex::new(Cursor::new(bytes))))
    }

    fn contents(&self) -> Vec<u8> {
        self.0.lock().unwrap().get_ref().clone()
    }
}

impl Read for Mem {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.lock().unwrap().read(buffer)
    }
}

impl Seek for Mem {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.0.lock().unwrap().seek(from)
    }
}

impl Write for Mem {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ImageFile for Mem {
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The block map entry of block `index` of the image `bytes` (map at 512).
fn entry_of(bytes: &[u8], index: usize) -> u32 {
    le32(bytes, 512 + index * 4)
}

#[test]
fn writes_copy_the_parent_first_and_change_only_the_child() {
    let base = fixtures::vdisk(BASE);
    let (_, top, disk, before) = chain_over(&base, VDI_DIFFERENCING);
    let file = Mem::new(top.bytes.clone());
    let mut writer =
        DiskWriter::open(Box::new(file.clone()), top.bytes.len() as u64, &disk).unwrap();
    // Into block 1, which the top holds (in place), block 3 (free in the
    // top, held by the middle), block 6 (free in both: the base's bytes) and
    // block 2 (a zero block of the top).
    let changes: [(usize, &[u8]); 4] = [
        (0x1_0000 + 5 * 512 + 10, b"in place"),
        (0x3_0000 + 100, b"new block over the middle"),
        (0x6_0000 + 700, b"new block over the base"),
        (0x2_0000 + 300, b"new block over zeros"),
    ];
    for (at, data) in changes {
        writer.seek(SeekFrom::Start(at as u64)).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.sync().unwrap();
    let mut expected = before.clone();
    for (at, data) in changes {
        expected[at..at + data.len()].copy_from_slice(data);
    }
    let mut all = Vec::new();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer.read_to_end(&mut all).unwrap();
    assert!(all == expected, "read through the writer");
    let after = file.contents();
    let map = writer.snapshot().unwrap();
    assert!(logical(&disk.with_map(map), &after) == expected, "snapshot");
    // Opened again: the new blocks hold the bytes read before (the
    // parents', zeros for the zero block) with the changes.
    let reopened = open_bytes(&after)
        .unwrap()
        .with_parent(disk.parent().unwrap().clone());
    assert!(logical(&reopened, &after) == expected, "reopened");
    let held = top.blocks.iter().flatten().count();
    for (number, index) in [(held, 3), (held + 1, 6), (held + 2, 2)] {
        assert_eq!(entry_of(&after, index) as usize, number, "block {index}");
        let data = 512 + top.blocks.len() * 4;
        let at = data.next_multiple_of(512) + number * BLOCK;
        assert!(
            after[at..at + BLOCK] == expected[index * BLOCK..(index + 1) * BLOCK],
            "block {index} holds the disk's bytes"
        );
    }
    assert_eq!(le32(&after, ALLOCATED_AT) as usize, held + 3);
    assert_eq!(after.len(), top.bytes.len() + 3 * BLOCK);
    // Only the count of allocated blocks changed in the header.
    let mut header = top.bytes[..512].to_vec();
    header[ALLOCATED_AT..ALLOCATED_AT + 4]
        .copy_from_slice(&(u32::try_from(held).unwrap() + 3).to_le_bytes());
    assert_eq!(after[..512], header[..]);
}

#[test]
fn writers_need_the_parent() {
    let base = fixtures::vdisk(BASE);
    let base_logical = logical(&open_bytes(&base).unwrap(), &base);
    let child = vdi_child(
        &base_logical,
        BLOCK,
        VDI_DIFFERENCING,
        &base,
        id(2),
        &[],
        &[],
    );
    let disk = open_bytes(&child.bytes).unwrap();
    let error = DiskWriter::open(
        Box::new(Mem::new(child.bytes.clone())),
        child.bytes.len() as u64,
        &disk,
    )
    .unwrap_err();
    assert!(error.to_string().contains("parent image"), "{error}");
    // Nor may the image turn into another one under the writer.
    let disk = with_parent(disk, &base, open_bytes(&base).unwrap());
    let mut other = child.bytes.clone();
    set_vdi_uuid(&mut other, VDI_UUID_LINKAGE, id(9));
    let error =
        DiskWriter::open(Box::new(Mem::new(other)), child.bytes.len() as u64, &disk).unwrap_err();
    assert!(error.to_string().contains("changed"), "{error}");
}

/// An image in memory whose writes (and syncs) fail once `budget` of them
/// were made (the failing write stores the whole sectors of its first half:
/// a torn write), like `write_tests.rs`.
#[derive(Clone)]
struct Failing {
    data: Arc<Mutex<Cursor<Vec<u8>>>>,
    budget: Arc<Mutex<usize>>,
    made: Arc<AtomicUsize>,
    torn: Arc<Mutex<bool>>,
}

impl Failing {
    fn new(bytes: Vec<u8>, budget: usize) -> Self {
        Self {
            data: Arc::new(Mutex::new(Cursor::new(bytes))),
            budget: Arc::new(Mutex::new(budget)),
            made: Arc::new(AtomicUsize::new(0)),
            torn: Arc::new(Mutex::new(false)),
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
        let mut torn = self.torn.lock().unwrap();
        if !*torn {
            *torn = true;
            let mut data = self.data.lock().unwrap();
            let start = data.position();
            let half = start + buffer.len() as u64 / 2;
            let end = half - half % 512;
            if end > start {
                data.write_all(&buffer[..usize::try_from(end - start).unwrap()])?;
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

/// The disk image of the child `bytes` over the base VDI `base`, and its
/// FAT volume.
fn fat_volume(bytes: &[u8], base: &[u8]) -> (DiskImage, Volume) {
    let disk = with_parent(open_bytes(bytes).unwrap(), base, open_bytes(base).unwrap());
    let (image, _) =
        DiskImage::from_disk(Cursor::new(bytes.to_vec()), KIND, disk, FILE_SYSTEMS).unwrap();
    let volume = image
        .volumes
        .iter()
        .find(|volume| {
            volume
                .file_system
                .name()
                .is_some_and(|fs| fs.starts_with("FAT"))
        })
        .unwrap()
        .clone();
    (image, volume)
}

/// On the child `bytes` over `base`, written through `file`: creates a
/// folder, writes a file of `size` bytes into it, deletes `README.TXT`,
/// renames the folder and syncs. The first error ends it.
fn change(file: &Failing, bytes: &[u8], base: &[u8], size: usize) -> Result<(), String> {
    let (image, volume) = fat_volume(bytes, base);
    let disk = DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &image.disk)
        .map_err(|error| error.to_string())?;
    let device = PartitionDevice::new(Arc::new(Mutex::new(disk)), volume.region)
        .map_err(|error| error.to_string())?;
    let mut writer = super::super::fat_fs::FatDriver
        .open_writer(
            Box::new(device),
            volume.region.len,
            ScanLimits {
                max_entries: 10_000,
                max_depth: 32,
            },
            &CancelToken::default(),
        )
        .map_err(|error| error.to_string())?;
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

/// The FAT volume of the child `bytes` over `base` reads and is safe to
/// change: the clusters lost (`Some`), or `None` when the writer refuses it
/// because its FAT copies differ (an update interrupted between them).
fn assert_fat_safe(bytes: &[u8], base: &[u8], label: &str) -> Option<u64> {
    let (image, volume) = fat_volume(bytes, base);
    let mut disk = image.disk.reader(Cursor::new(bytes.to_vec()));
    let mut partition = vec![0; usize::try_from(volume.region.len).unwrap()];
    disk.seek(SeekFrom::Start(volume.region.offset)).unwrap();
    disk.read_exact(&mut partition).unwrap();
    let cancel = CancelToken::default();
    let region = Region::whole(volume.region.len);
    let mut reader = Cursor::new(partition);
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

/// Every block map entry of the child `bytes` (map at 512) is free, zero or
/// a block written whole within the image.
fn assert_entries_sound(bytes: &[u8], label: &str) {
    let count = le32(bytes, 0x180) as usize;
    let block = le32(bytes, 0x178) as usize;
    let data = le32(bytes, 0x158) as usize;
    for index in 0..count {
        let entry = entry_of(bytes, index);
        if entry < DISCARDED {
            assert!(
                data + (entry as usize + 1) * block <= bytes.len(),
                "{label}: block {index} is not written"
            );
        }
    }
}

#[test]
fn interrupted_writes_leave_differencing_vdis_sound() {
    let base = fixtures::vdisk(BASE);
    let base_logical = logical(&open_bytes(&base).unwrap(), &base);
    // The child holds copies of some blocks of its parent (the start of the
    // partition with its FATs and root folder), so it holds the disk in
    // part.
    let start = 1 << 20;
    let copies = vec![(start, base_logical[start..start + 512].to_vec())];
    let child = vdi_child(
        &base_logical,
        BLOCK,
        VDI_DIFFERENCING,
        &base,
        id(2),
        &copies,
        &[],
    );
    let original = child.bytes;
    assert_eq!(assert_fat_safe(&original, &base, "original"), Some(0));
    let unlimited = Failing::new(original.clone(), usize::MAX);
    change(&unlimited, &original, &base, 200_000).unwrap();
    let complete = unlimited.contents();
    let total = unlimited.made.load(Ordering::SeqCst);
    assert!(complete.len() > original.len(), "new blocks");
    assert_entries_sound(&complete, "complete");
    assert_eq!(assert_fat_safe(&complete, &base, "complete"), Some(0));
    assert!(total > 10, "{total} writes");
    for budget in 0..total {
        let label = format!("interrupted after {budget} of {total} writes");
        let file = Failing::new(original.clone(), budget);
        assert!(change(&file, &original, &base, 200_000).is_err(), "{label}");
        let bytes = file.contents();
        assert_entries_sound(&bytes, &label);
        assert_fat_safe(&bytes, &base, &label);
    }
}

/// Opens `bytes` as a VDI and, when it opens, reads its disk (at most
/// 4 MiB) over a small parent: no panic, bounded.
fn check_bounded(bytes: &[u8]) {
    let _ = info(&mut Cursor::new(bytes), bytes.len() as u64);
    let Ok(disk) = open_bytes(bytes) else {
        return;
    };
    let disk = if disk.parent_link().is_some() {
        with_parent(disk, &[0x5A; 4096], Disk::raw(4096))
    } else {
        disk
    };
    let mut reader = disk.reader(Cursor::new(bytes.to_vec()));
    let mut sink = vec![0; 65536];
    let mut total = 0_u64;
    while total < 4 << 20 {
        match reader.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(count) => total += count as u64,
        }
    }
    assert!(total <= disk.size);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn corrupted_child_headers_and_block_maps_never_panic(
        edits in prop::collection::vec(
            (0_usize..3, any::<prop::sample::Index>(), any::<u8>()),
            1..24,
        ),
        image_type in prop::sample::select(vec![1_u32, 2, 3, 4, 5, 0xFFFF_FFFF]),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let disk = vec![0x5A; 256 << 10];
        let built = vdi_child(
            &disk,
            4096,
            VDI_DIFFERENCING,
            &[0; 512],
            id(3),
            &[(0, sectors(2, 1)), (4096 + 1024, sectors(1, 2)), (0x2_0000, sectors(9, 3))],
            &[5, 6],
        );
        let mut bytes = built.bytes.clone();
        bytes[0x4C..0x50].copy_from_slice(&image_type.to_le_bytes());
        // The type, flags and sizes; the UUIDs; the block map.
        let ranges = [(0x4C, 0x40), (0x188, 0x40), (512, 64 * 4)];
        for (range, at, value) in edits {
            let (start, length) = ranges[range];
            bytes[start + at.index(length)] = value;
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        check_bounded(&bytes);
    }
}
