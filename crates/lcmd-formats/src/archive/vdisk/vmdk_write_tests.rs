//! Writing into streamOptimized VMDK images (both layouts: the grain
//! directory in the header, as qemu-img writes them, and at the end after a
//! footer, as `VMware` writes them) and into descriptors with flat and sparse
//! extent files (monolithicFlat, twoGbMaxExtentFlat, twoGbMaxExtentSparse,
//! several extents in one file, flat and sparse ones mixed, a delta image):
//! the FAT change gives the same disk as on the raw disk, an interruption at
//! every write leaves an image that opens, reads and whose FAT volume is safe
//! to change, images that cannot be written say why, and damaged images
//! never make the writer panic.
#![allow(clippy::cast_possible_truncation)]

use std::fs;
use std::path::Path;

use super::super::container::ContainerInput;
use super::super::parent::{assemble, resolve};
use super::super::vmdk::{
    EXTENT_ACCESS_WRITE_MESSAGE, EXTENT_LINK_WRITE_MESSAGE, STREAM_EXTENT_WRITE_MESSAGE,
};
use super::super::vmdk_stream_write::MAX_STAGED_BYTES;
use super::super::{CONTAINERS, ContainerKind, Siblings};
use super::*;

const KIND: ContainerKind = ContainerKind::VMDK;
const MIB: usize = 1 << 20;
/// Bytes of the file the FAT change writes.
const SIZE: usize = 150_000;

/// `data` compressed as VMDK grains are (zlib).
fn zlib(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// `gpt-fat.img` as a streamOptimized image as `VMware` writes it: grain
/// tables and directory at the end, after their markers, then the footer.
fn footer_stream() -> Vec<u8> {
    let descriptor = vm_builder::vmdk_descriptor(
        "streamOptimized",
        "ffffffff",
        &["RW 8192 SPARSE \"footer-stream.vmdk\""],
    );
    vm_builder::vmdk_sparse(
        &fixtures::vdisk("gpt-fat.img"),
        &vm_builder::VmdkOptions {
            grain: 128,
            version: 3,
            compress: Some(&zlib),
            descriptor: Some(&descriptor),
            ..vm_builder::VmdkOptions::default()
        },
    )
    .bytes
}

/// The streamOptimized images: name and bytes.
fn streams() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        (
            "gpt-fat-stream.vmdk",
            fixtures::vdisk("gpt-fat-stream.vmdk"),
        ),
        ("footer-stream.vmdk", footer_stream()),
    ]
}

/// The logical bytes of `gpt-fat.img` after the FAT change.
fn changed_raw() -> Vec<u8> {
    let (bytes, result, _) = changed(&fixtures::vdisk("gpt-fat.img"), SIZE, usize::MAX);
    result.unwrap();
    bytes
}

/// The logical bytes of the single-file image `bytes`.
fn disk_bytes(bytes: &[u8]) -> Vec<u8> {
    let (image, _) = open(bytes);
    let mut all = Vec::new();
    image
        .disk
        .reader(Cursor::new(bytes.to_vec()))
        .read_to_end(&mut all)
        .unwrap();
    all
}

/// Checks a streamOptimized image as an interruption may leave it: a
/// header with compressed grains and markers; with the directory at the end,
/// a footer marker, footer and end-of-stream marker at the end of the file;
/// every grain table inside the file and every grain it refers to after a
/// grain marker of its own sector, inside the file. Returns the grains.
fn check_stream(bytes: &[u8], label: &str) -> usize {
    let len = bytes.len();
    assert!(bytes.starts_with(b"KDMV"), "{label}");
    let flags = le32(bytes, 8);
    assert_eq!(flags & 0x3_0000, 0x3_0000, "{label}: compressed, markers");
    let capacity = le64(bytes, 12);
    let grain_sectors = le64(bytes, 20);
    let gt_entries = le32(bytes, 44) as usize;
    let mut gd = le64(bytes, 56);
    if gd == u64::MAX {
        assert_eq!(len % 512, 0, "{label}");
        assert_eq!(le32(bytes, len - 1536 + 12), 3, "{label}: footer marker");
        assert!(bytes[len - 1024..].starts_with(b"KDMV"), "{label}: footer");
        assert!(
            bytes[len - 512..len - 496].iter().all(|b| *b == 0),
            "{label}"
        );
        gd = le64(bytes, len - 1024 + 56);
    }
    let gd = gd as usize * 512;
    let tables = (capacity.div_ceil(grain_sectors) as usize).div_ceil(gt_entries);
    let mut grains = 0;
    for table in 0..tables {
        let at = le32(bytes, gd + table * 4) as usize * 512;
        if at == 0 {
            continue;
        }
        assert!(at + gt_entries * 4 <= len, "{label}: table {table}");
        for index in 0..gt_entries {
            let entry = le32(bytes, at + index * 4) as usize;
            if entry == 0 || (entry == 1 && flags & 4 != 0) {
                continue;
            }
            let marker = entry * 512;
            let grain = (table * gt_entries + index) as u64;
            assert_eq!(
                le64(bytes, marker),
                grain * grain_sectors,
                "{label}: the marker of grain {grain}"
            );
            let size = le32(bytes, marker + 8) as usize;
            assert!(
                size > 0 && marker + 12 + size <= len,
                "{label}: grain {grain}"
            );
            grains += 1;
        }
    }
    grains
}

#[test]
fn stream_images_take_the_same_changes_as_their_raw_disk() {
    let expected = changed_raw();
    for (name, original) in streams() {
        let (bytes, result, _) = changed(&original, SIZE, usize::MAX);
        result.unwrap();
        check_stream(&bytes, name);
        assert_eq!(assert_fat_safe(&bytes, name), Some(0), "{name}");
        assert!(
            disk_bytes(&bytes) == expected,
            "{name}: reads like the raw disk"
        );
        // The grains replaced stay where they were: only appended to (and,
        // with the directory at the end, the old footer replaced).
        assert!(bytes.len() > original.len(), "{name}");
        if le64(&original, 56) == u64::MAX {
            let data = (1 + le64(&original, 36) as usize) * 512;
            let kept = original.len() - 1536;
            assert!(bytes[data..kept] == original[data..kept], "{name}");
        }
        // The header is unchanged (but for its directory while writing).
        assert_eq!(bytes[..512], original[..512], "{name}");
        // The embedded descriptor has a new CID.
        let text = |bytes: &[u8]| String::from_utf8_lossy(&bytes[512..1024]).into_owned();
        assert_ne!(text(&bytes), text(&original), "{name}");
        // Changed again (up to the removal of README.TXT, which is gone).
        let (again, result, _) = changed(&bytes, 20_000, usize::MAX);
        assert!(result.is_err(), "{name}");
        assert!(again.len() > bytes.len(), "{name}: appended again");
        check_stream(&again, name);
        assert_fat_safe(&again, name);
    }
}

#[test]
fn interrupted_writes_leave_stream_images_readable() {
    for (name, original) in streams() {
        let (_, _, total) = changed(&original, SIZE, usize::MAX);
        assert!(total > 10, "{name}: {total} writes");
        for budget in 0..total {
            let label = format!("{name}: interrupted after {budget} of {total} writes");
            let (bytes, result, _) = changed(&original, SIZE, budget);
            assert!(result.is_err(), "{label}");
            check_stream(&bytes, &label);
            assert_fat_safe(&bytes, &label);
        }
    }
}

/// More grains written before a commit than the staging buffer holds:
/// committed when it is full, the image readable all along.
#[test]
fn full_staging_buffers_are_committed() {
    let grain = 2 * MIB;
    let disk = vec![0; 48 * MIB];
    let descriptor = vm_builder::vmdk_descriptor(
        "streamOptimized",
        "ffffffff",
        &["RW 98304 SPARSE \"big.vmdk\""],
    );
    let original = vm_builder::vmdk_sparse(
        &disk,
        &vm_builder::VmdkOptions {
            grain: (grain / 512) as u64,
            version: 3,
            compress: Some(&zlib),
            descriptor: Some(&descriptor),
            ..vm_builder::VmdkOptions::default()
        },
    )
    .bytes;
    let (image, _) = open_image(&original);
    let file = Failing::new(original.clone(), usize::MAX);
    let mut writer =
        DiskWriter::open(Box::new(file.clone()), original.len() as u64, &image).unwrap();
    let grains = disk.len() / grain;
    assert!((grains * grain) as u64 > MAX_STAGED_BYTES);
    for index in 0..grains {
        writer
            .seek(SeekFrom::Start((index * grain + 7) as u64))
            .unwrap();
        writer
            .write_all(format!("grain {index}").as_bytes())
            .unwrap();
    }
    // Committed once the buffer was full, before any sync.
    let committed = file.contents();
    assert!(committed.len() > original.len());
    check_stream(&committed, "committed");
    // Everything reads back through the writer and after the sync.
    let mut all = Vec::new();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer.read_to_end(&mut all).unwrap();
    writer.sync().unwrap();
    let bytes = file.contents();
    assert_eq!(check_stream(&bytes, "synced"), grains);
    assert!(disk_bytes_of(&image, &bytes) == all);
    for index in 0..grains {
        let text = format!("grain {index}");
        let at = index * grain + 7;
        assert_eq!(&all[at..at + text.len()], text.as_bytes());
    }
}

/// The disk of the single-file image `bytes` (no FAT volume needed).
fn open_image(bytes: &[u8]) -> (Disk, u64) {
    let len = bytes.len() as u64;
    let disk = super::super::open_disk(&mut Cursor::new(bytes), len, KIND).unwrap();
    (disk, len)
}

/// The logical bytes of `bytes` as `image` was opened (sizes as before).
fn disk_bytes_of(image: &Disk, bytes: &[u8]) -> Vec<u8> {
    let (disk, _) = open_image(bytes);
    assert_eq!(disk.size, image.size);
    let mut all = Vec::new();
    disk.reader(Cursor::new(bytes.to_vec()))
        .read_to_end(&mut all)
        .unwrap();
    all
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Damaged streamOptimized images (header, descriptor, directory, a
    /// table, grain markers, the footer) never make the writer panic.
    #[test]
    fn damaged_stream_images_never_panic_the_writer(
        footer in any::<bool>(),
        edits in prop::collection::vec((0_usize..16, any::<usize>(), any::<u8>()), 1..12),
        cut in prop::option::of(0_usize..4096),
    ) {
        let mut bytes = if footer {
            footer_stream()
        } else {
            fixtures::vdisk("gpt-fat-stream.vmdk")
        };
        let len = bytes.len();
        let mut gd = le64(&bytes, 56);
        if gd == u64::MAX {
            gd = le64(&bytes, len - 1024 + 56);
        }
        let gd = gd as usize * 512;
        let table = le32(&bytes, gd) as usize * 512;
        let grain = le32(&bytes, table) as usize * 512;
        let areas = [
            (0, 128),
            (512, 512),
            (gd, 16),
            (table, 2048),
            (grain, 16),
            (len - 1536, 1536),
        ];
        for (area, at, value) in edits {
            let (start, size) = areas[area % areas.len()];
            let at = start + at % size;
            if at < bytes.len() {
                bytes[at] = value;
            }
        }
        if let Some(cut) = cut {
            bytes.truncate(len - cut);
        }
        let len = bytes.len() as u64;
        let Ok(disk) = super::super::open_disk(&mut Cursor::new(&bytes), len, KIND) else {
            return Ok(());
        };
        let file = Failing::new(bytes, usize::MAX);
        if let Ok(mut writer) = DiskWriter::open(Box::new(file), len, &disk) {
            for offset in [0, 70_000, (1 << 20) + 5, disk.size.saturating_sub(3)] {
                if writer.seek(SeekFrom::Start(offset)).is_ok() {
                    let _ = writer.write_all(b"abc");
                }
            }
            let _ = writer.sync();
        }
    }
}

// ----- descriptors with extent files ---------------------------------------

/// A VMDK descriptor and its extent files (the descriptor first; the extent
/// files in the order the descriptor first names them).
struct Extents {
    name: &'static str,
    files: Vec<(String, Vec<u8>)>,
}

impl Extents {
    /// The files written into a new folder; the descriptor's path.
    fn folder(&self) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        write_files(dir.path(), &self.files);
        let path = dir.path().join(&self.files[0].0);
        (dir, path)
    }

    /// Whether extent file `index` (1 and up) is a sparse extent.
    fn sparse(&self, index: usize) -> bool {
        self.files[index].1.starts_with(b"KDMV")
    }
}

fn write_files(dir: &Path, files: &[(String, Vec<u8>)]) {
    for (name, bytes) in files {
        fs::write(dir.join(name), bytes).unwrap();
    }
}

/// The disk of the VMDK image at `path`, without its chain.
fn open_alone(path: &Path) -> Disk {
    let mut file = fs::File::open(path).unwrap();
    let len = file.metadata().unwrap().len();
    let siblings = Siblings::of(path);
    KIND.container()
        .open(&mut ContainerInput {
            image: &mut file,
            len,
            siblings: siblings.as_ref(),
        })
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The disk of the VMDK image at `path` with its chain.
fn open_chain(path: &Path) -> Disk {
    let disk = open_alone(path);
    let chain = resolve(&disk, Some(path), CONTAINERS, &CancelToken::default()).unwrap();
    assemble(disk, chain)
}

/// The logical bytes of the VMDK image at `path` (with its chain).
fn read_chain(path: &Path) -> Vec<u8> {
    let mut all = Vec::new();
    open_chain(path)
        .reader(fs::File::open(path).unwrap())
        .read_to_end(&mut all)
        .unwrap();
    all
}

/// The extent files of a descriptor in memory (image files 1 and up),
/// spending one budget with the descriptor.
#[derive(Clone)]
struct MemoryExtents {
    names: Vec<String>,
    files: Vec<Failing>,
}

impl std::fmt::Debug for MemoryExtents {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "MemoryExtents({:?})", self.names)
    }
}

impl ImageFiles for MemoryExtents {
    fn open(&self, file: u32) -> io::Result<Box<dyn crate::vfs::ReadSeek + Send>> {
        Ok(Box::new(MemoryParts(self.files.clone()).part(file)?))
    }

    fn open_writable(&self, file: u32) -> io::Result<Box<dyn ImageFile>> {
        Ok(Box::new(MemoryParts(self.files.clone()).part(file)?))
    }

    fn names(&self) -> Option<&[String]> {
        Some(&self.names)
    }
}

/// The partition of `gpt-fat.img`.
fn fat_volume() -> Volume {
    open(&fixtures::vdisk("gpt-fat.img")).1
}

/// Files: names and bytes.
type Files = Vec<(String, Vec<u8>)>;

/// The files of `extents` after the FAT change with `size` bytes,
/// interrupted after `budget` writes (or not, with `usize::MAX`), and how
/// many writes it made.
fn extents_changed(
    extents: &Extents,
    size: usize,
    budget: usize,
) -> (Files, Result<(), String>, usize) {
    let (_dir, path) = extents.folder();
    let disk = open_alone(&path);
    assert!(
        matches!(disk.write_support(), WriteSupport::Writable(_)),
        "{}",
        extents.name
    );
    let descriptor = &extents.files[0].1;
    let first = Failing::new(descriptor.clone(), budget);
    let later: Vec<Failing> = extents.files[1..]
        .iter()
        .map(|(_, bytes)| first.sharing(bytes.clone()))
        .collect();
    let names = extents.files[1..]
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
    let disk = disk.with_files(Arc::new(MemoryExtents {
        names,
        files: later.clone(),
    }));
    let result = fat_writer_on(first.clone(), descriptor.len() as u64, &disk, &fat_volume())
        .and_then(|mut writer| change(writer.as_mut(), size));
    let files = extents
        .files
        .iter()
        .zip(std::iter::once(&first).chain(&later))
        .map(|((name, _), file)| (name.clone(), file.contents()))
        .collect();
    (files, result, first.made.load(Ordering::SeqCst))
}

/// The logical bytes of the descriptor image `files`.
fn extents_disk(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    write_files(dir.path(), files);
    read_chain(&dir.path().join(&files[0].0))
}

/// `gpt-fat.img` cut into extents of `sectors` each: file names and bytes.
fn pieces(sectors: usize) -> Vec<Vec<u8>> {
    fixtures::vdisk("gpt-fat.img")
        .chunks(sectors * 512)
        .map(<[u8]>::to_vec)
        .collect()
}

/// A sparse extent of `piece` (4 KiB grains, tables of 64 entries) without
/// an embedded descriptor, as twoGbMaxExtentSparse extents are.
fn sparse_piece(piece: &[u8]) -> Vec<u8> {
    vm_builder::vmdk_sparse(
        piece,
        &vm_builder::VmdkOptions {
            gt_entries: 64,
            ..vm_builder::VmdkOptions::default()
        },
    )
    .bytes
}

fn descriptor_file(name: &str, create_type: &str, lines: &[String]) -> (String, Vec<u8>) {
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    (
        name.to_owned(),
        vm_builder::vmdk_descriptor(create_type, "ffffffff", &lines).into_bytes(),
    )
}

/// The descriptor images: the fixtures made by qemu-img and some with
/// several extents.
fn descriptor_images() -> Vec<Extents> {
    let raw = fixtures::vdisk("gpt-fat.img");
    let fixture = |name: &'static str, extent: &str, bytes: Vec<u8>| Extents {
        name,
        files: vec![
            (name.to_owned(), fixtures::vdisk(name)),
            (extent.to_owned(), bytes),
        ],
    };
    let quarters = pieces(2048);
    // 1 MiB flat extents, two in each file: a.bin holds the first and third.
    let split_flat = Extents {
        name: "split-flat.vmdk",
        files: vec![
            descriptor_file(
                "split-flat.vmdk",
                "twoGbMaxExtentFlat",
                &[
                    "RW 2048 FLAT \"a.bin\" 0".to_owned(),
                    "RW 2048 FLAT \"b.bin\" 0".to_owned(),
                    "RW 2048 FLAT \"a.bin\" 2048".to_owned(),
                    "RW 2048 FLAT \"b.bin\" 2048".to_owned(),
                ],
            ),
            (
                "a.bin".to_owned(),
                [&quarters[0][..], &quarters[2]].concat(),
            ),
            (
                "b.bin".to_owned(),
                [&quarters[1][..], &quarters[3]].concat(),
            ),
        ],
    };
    let split_sparse = Extents {
        name: "split-sparse.vmdk",
        files: std::iter::once(descriptor_file(
            "split-sparse.vmdk",
            "twoGbMaxExtentSparse",
            &(1..=4)
                .map(|number| format!("RW 2048 SPARSE \"s{number:03}.vmdk\""))
                .collect::<Vec<_>>(),
        ))
        .chain(
            quarters
                .iter()
                .enumerate()
                .map(|(index, piece)| (format!("s{:03}.vmdk", index + 1), sparse_piece(piece))),
        )
        .collect(),
    };
    // Sparse, flat, sparse, flat (both flat ones in f.bin).
    let mixed = Extents {
        name: "mixed.vmdk",
        files: vec![
            descriptor_file(
                "mixed.vmdk",
                "custom",
                &[
                    "RW 2048 SPARSE \"m1.vmdk\"".to_owned(),
                    "RW 2048 FLAT \"f.bin\" 0".to_owned(),
                    "RW 2048 SPARSE \"m3.vmdk\"".to_owned(),
                    "RW 2048 FLAT \"f.bin\" 2048".to_owned(),
                ],
            ),
            ("m1.vmdk".to_owned(), sparse_piece(&quarters[0])),
            (
                "f.bin".to_owned(),
                [&quarters[1][..], &quarters[3]].concat(),
            ),
            ("m3.vmdk".to_owned(), sparse_piece(&quarters[2])),
        ],
    };
    vec![
        fixture("gpt-fat-flat.vmdk", "gpt-fat-flat-flat.vmdk", raw.clone()),
        fixture("gpt-fat-2gbflat.vmdk", "gpt-fat-2gbflat-f001.vmdk", raw),
        fixture(
            "gpt-fat-2gbsparse.vmdk",
            "gpt-fat-2gbsparse-s001.vmdk",
            fixtures::vdisk("gpt-fat-2gbsparse-s001.vmdk"),
        ),
        split_flat,
        split_sparse,
        mixed,
    ]
}

/// Checks the files of `extents` after a (maybe interrupted) change: the
/// descriptor changed at most in its CID, flat extent files keep their size,
/// the block tables of sparse ones are sound; the disk reads and its FAT
/// volume is safe to change. Returns the disk.
fn check_extents(
    extents: &Extents,
    files: &[(String, Vec<u8>)],
    label: &str,
) -> (Vec<u8>, Option<u64>) {
    let (before, after) = (&extents.files[0].1, &files[0].1);
    assert_eq!(before.len(), after.len(), "{label}: descriptor");
    let differs: Vec<usize> = (0..before.len())
        .filter(|at| before[*at] != after[*at])
        .collect();
    let digits = before
        .windows(4)
        .position(|window| window == b"CID=")
        .unwrap()
        + 4;
    assert!(
        differs.iter().all(|at| (digits..digits + 8).contains(at)),
        "{label}: more than the CID changed"
    );
    for (index, (name, bytes)) in files.iter().enumerate().skip(1) {
        if extents.sparse(index) {
            check_block_table(bytes, &format!("{label}: {name}")).unwrap();
        } else {
            assert_eq!(bytes.len(), extents.files[index].1.len(), "{label}: {name}");
        }
    }
    let disk = extents_disk(files);
    let safe = assert_fat_safe(&disk, label);
    (disk, safe)
}

#[test]
fn descriptor_images_take_the_same_changes_as_their_raw_disk() {
    let expected = changed_raw();
    for extents in descriptor_images() {
        let name = extents.name;
        let (files, result, _) = extents_changed(&extents, SIZE, usize::MAX);
        result.unwrap();
        let (disk, safe) = check_extents(&extents, &files, name);
        assert_eq!(safe, Some(0), "{name}");
        assert!(disk == expected, "{name}: reads like the raw disk");
        assert_ne!(files[0].1, extents.files[0].1, "{name}: a new CID");
        // Sparse extents grew new grains, flat ones were written in place.
        assert!(
            files
                .iter()
                .zip(&extents.files)
                .skip(1)
                .any(|(after, before)| after.1 != before.1),
            "{name}"
        );
    }
}

#[test]
fn interrupted_writes_leave_descriptor_images_readable() {
    for extents in descriptor_images() {
        let name = extents.name;
        let (_, result, total) = extents_changed(&extents, SIZE, usize::MAX);
        result.unwrap();
        assert!(total > 10, "{name}: {total} writes");
        for budget in 0..total {
            let label = format!("{name}: interrupted after {budget} of {total} writes");
            let (files, result, _) = extents_changed(&extents, SIZE, budget);
            assert!(result.is_err(), "{label}");
            check_extents(&extents, &files, &label);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Damaged sparse extents of a descriptor (headers, directories, tables)
    /// never make the writer panic.
    #[test]
    fn damaged_sparse_extents_never_panic_the_writer(
        edits in prop::collection::vec((1_usize..5, 0_usize..4096, any::<u8>()), 1..12),
    ) {
        let mut extents = descriptor_images().remove(4);
        for (file, at, value) in edits {
            let bytes = &mut extents.files[file].1;
            let at = at % bytes.len();
            bytes[at] = value;
        }
        let (dir, path) = extents.folder();
        let mut file = fs::File::open(&path).unwrap();
        let len = file.metadata().unwrap().len();
        let siblings = Siblings::of(&path);
        let Ok(disk) = KIND.container().open(&mut ContainerInput {
            image: &mut file,
            len,
            siblings: siblings.as_ref(),
        }) else {
            return Ok(());
        };
        let image = fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        if let Ok(mut writer) = DiskWriter::open(Box::new(image), len, &disk) {
            for offset in [0, 70_000, (2 << 20) + 5, disk.size.saturating_sub(3)] {
                if writer.seek(SeekFrom::Start(offset)).is_ok() {
                    let _ = writer.write_all(b"abc");
                }
            }
            let _ = writer.sync();
        }
        drop(dir);
    }
}

/// The CID of the VMDK image `bytes` (embedded descriptor or descriptor).
fn cid(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let line = text
        .lines()
        .find(|line| line.starts_with("CID="))
        .unwrap()
        .to_owned();
    line[4..12].to_owned()
}

/// A twoGbMaxExtentSparse delta image of `gpt-fat-sparse.vmdk` with two
/// empty sparse extents takes writes in both: new grains get the parent's
/// bytes at their place in the disk (not in the extent), the parent keeps
/// its bytes.
#[test]
fn delta_descriptors_copy_the_parent_bytes_of_their_extents() {
    let parent = fixtures::vdisk("gpt-fat-sparse.vmdk");
    let empty = || {
        vm_builder::vmdk_sparse(
            &[],
            &vm_builder::VmdkOptions {
                grain: 128,
                capacity: 4096,
                ..vm_builder::VmdkOptions::default()
            },
        )
        .bytes
    };
    let text = format!(
        "# Disk DescriptorFile\nversion=1\nCID=0badc0de\nparentCID={}\n\
         createType=\"twoGbMaxExtentSparse\"\nparentFileNameHint=\"gpt-fat-sparse.vmdk\"\n\
         RW 4096 SPARSE \"child-s001.vmdk\"\nRW 4096 SPARSE \"child-s002.vmdk\"\n",
        cid(&parent[512..1024])
    );
    let dir = tempfile::tempdir().unwrap();
    let files = vec![
        ("gpt-fat-sparse.vmdk".to_owned(), parent.clone()),
        ("child.vmdk".to_owned(), text.clone().into_bytes()),
        ("child-s001.vmdk".to_owned(), empty()),
        ("child-s002.vmdk".to_owned(), empty()),
    ];
    write_files(dir.path(), &files);
    let path = dir.path().join("child.vmdk");
    let mut expected = read_chain(&path);
    assert!(expected == fixtures::vdisk("gpt-fat.img"));
    let disk = open_chain(&path);
    let image = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut writer = DiskWriter::open(Box::new(image), text.len() as u64, &disk).unwrap();
    for (offset, data) in [
        (100_usize, &b"first extent"[..]),
        ((2 << 20) + 70_000, b"second extent"),
        ((3 << 20) + 5, b"partition"),
    ] {
        writer.seek(SeekFrom::Start(offset as u64)).unwrap();
        writer.write_all(data).unwrap();
        expected[offset..offset + data.len()].copy_from_slice(data);
    }
    writer.sync().unwrap();
    drop(writer);
    assert!(read_chain(&path) == expected);
    assert!(fs::read(dir.path().join("gpt-fat-sparse.vmdk")).unwrap() == parent);
    let after = fs::read(&path).unwrap();
    assert_ne!(cid(&after), "0badc0de");
    assert_eq!(after.len(), text.len());
    for name in ["child-s001.vmdk", "child-s002.vmdk"] {
        let bytes = fs::read(dir.path().join(name)).unwrap();
        let (grains, _) = check_block_table(&bytes, name).unwrap();
        assert!(grains > 0, "{name}");
    }
}

/// Descriptors whose extents cannot be written safely are read-only with
/// the reason.
#[test]
fn descriptor_images_that_cannot_be_written_say_why() {
    type Case<'a> = (&'a str, Vec<String>, Vec<(&'a str, Vec<u8>)>, &'a str);
    let raw = fixtures::vdisk("gpt-fat.img");
    let stream = fixtures::vdisk("gpt-fat-stream.vmdk");
    let line = |text: &str| text.to_owned();
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut cases: Vec<Case<'_>> = vec![
        (
            "read-only extent",
            vec![line("RDONLY 8192 FLAT \"a.bin\" 0")],
            vec![("a.bin", raw.clone())],
            EXTENT_ACCESS_WRITE_MESSAGE,
        ),
        (
            "inaccessible extent",
            vec![
                line("RW 4096 FLAT \"a.bin\" 0"),
                line("NOACCESS 4096 FLAT \"a.bin\" 4096"),
            ],
            vec![("a.bin", raw.clone())],
            EXTENT_ACCESS_WRITE_MESSAGE,
        ),
        (
            "zero extent",
            vec![line("RW 4096 FLAT \"a.bin\" 0"), line("RW 4096 ZERO")],
            vec![("a.bin", raw.clone())],
            EXTENT_ACCESS_WRITE_MESSAGE,
        ),
        (
            "overlapping flat extents",
            vec![
                line("RW 4096 FLAT \"a.bin\" 0"),
                line("RW 4096 FLAT \"a.bin\" 4095"),
            ],
            vec![("a.bin", raw.clone())],
            EXTENT_LINK_WRITE_MESSAGE,
        ),
        (
            "a sparse extent twice",
            vec![
                line("RW 4096 SPARSE \"s.vmdk\""),
                line("RW 4096 SPARSE \"s.vmdk\""),
            ],
            vec![("s.vmdk", fixtures::vdisk("gpt-fat-2gbsparse-s001.vmdk"))],
            EXTENT_LINK_WRITE_MESSAGE,
        ),
        (
            "the descriptor itself",
            vec![
                line("RW 4096 FLAT \"a.bin\" 0"),
                line("RW 1 FLAT \"d.vmdk\" 0"),
            ],
            vec![("a.bin", raw.clone())],
            EXTENT_LINK_WRITE_MESSAGE,
        ),
        (
            "a compressed extent",
            vec![line("RW 8192 SPARSE \"c.vmdk\"")],
            vec![("c.vmdk", stream)],
            STREAM_EXTENT_WRITE_MESSAGE,
        ),
    ];
    #[cfg(unix)]
    cases.push((
        "a symbolic link",
        vec![line("RW 8192 FLAT \"link.bin\" 0")],
        vec![("a.bin", raw.clone())],
        EXTENT_LINK_WRITE_MESSAGE,
    ));
    #[cfg(unix)]
    cases.push((
        "a hard link to another extent",
        vec![
            line("RW 4096 FLAT \"a.bin\" 0"),
            line("RW 4096 FLAT \"hard.bin\" 4096"),
        ],
        vec![("a.bin", raw.clone())],
        EXTENT_LINK_WRITE_MESSAGE,
    ));
    for (label, lines, files, reason) in cases {
        let dir = tempfile::tempdir().unwrap();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        // Padded: the descriptor holds a sector.
        let mut text = vm_builder::vmdk_descriptor("custom", "ffffffff", &lines);
        text.push_str(&"#".repeat(600));
        text.push('\n');
        fs::write(dir.path().join("d.vmdk"), &text).unwrap();
        for (name, bytes) in &files {
            fs::write(dir.path().join(name), bytes).unwrap();
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("a.bin", dir.path().join("link.bin")).unwrap();
            fs::hard_link(dir.path().join("a.bin"), dir.path().join("hard.bin")).ok();
        }
        let disk = open_alone(&dir.path().join("d.vmdk"));
        assert!(
            matches!(disk.write_support(), WriteSupport::ReadOnly(found) if found == reason),
            "{label}: {:?}",
            disk.write_support()
        );
    }
}

/// An extent file replaced, grown or shrunk after the image was opened, or a
/// descriptor that names other files now, refuses the writer before
/// anything is written.
#[test]
fn extent_files_changed_after_opening_refuse_the_writer() {
    type Change = fn(&Path);
    let extents = &descriptor_images()[3];
    let changes: [(&str, Change); 4] = [
        ("replaced", |dir| {
            // Another file (written before the old one goes: another inode).
            fs::copy(dir.join("a.bin"), dir.join("a.tmp")).unwrap();
            fs::rename(dir.join("a.tmp"), dir.join("a.bin")).unwrap();
        }),
        ("grown", |dir| {
            let mut bytes = fs::read(dir.join("b.bin")).unwrap();
            bytes.extend_from_slice(&[0; 512]);
            fs::write(dir.join("b.bin"), bytes).unwrap();
        }),
        ("shrunk", |dir| {
            let bytes = fs::read(dir.join("b.bin")).unwrap();
            fs::write(dir.join("b.bin"), &bytes[..bytes.len() - 512]).unwrap();
        }),
        ("names swapped", |dir| {
            let text = fs::read_to_string(dir.join("split-flat.vmdk")).unwrap();
            let text = text
                .replace("\"a.bin\"", "\"x.bin\"")
                .replace("\"b.bin\"", "\"a.bin\"")
                .replace("\"x.bin\"", "\"b.bin\"");
            fs::write(dir.join("split-flat.vmdk"), text).unwrap();
        }),
    ];
    for (label, change) in changes {
        let (dir, path) = extents.folder();
        let disk = open_alone(&path);
        change(dir.path());
        let before: Vec<Vec<u8>> = ["split-flat.vmdk", "a.bin", "b.bin"]
            .iter()
            .map(|name| fs::read(dir.path().join(name)).unwrap())
            .collect();
        let image = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let len = image.metadata().unwrap().len();
        let error = DiskWriter::open(Box::new(image), len, &disk).unwrap_err();
        // Shrunk: the extent no longer fits in its file.
        let text = error.to_string();
        assert!(
            text.contains("changed") || text.contains("outside its file"),
            "{label}: {text}"
        );
        let after: Vec<Vec<u8>> = ["split-flat.vmdk", "a.bin", "b.bin"]
            .iter()
            .map(|name| fs::read(dir.path().join(name)).unwrap())
            .collect();
        assert!(before == after, "{label}: nothing written");
    }
}
