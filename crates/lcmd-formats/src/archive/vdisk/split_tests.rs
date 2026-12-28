//! Split raw images on disk: names, reads like the disk they were split
//! from, writes in place into the parts (split at part boundaries, never
//! growing a part), the refusals (a gap, a part of the wrong size, too many
//! parts, a part that is a link, FIFO, folder or another part, a later part
//! opened by itself), parts that change after the image was opened, and the
//! bounded number of parts kept open. Interrupted writes and the byte-for-byte
//! comparison of FAT changes are in `write_tests.rs`.
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::super::container::ContainerKind;
use super::super::device::{DiskWriter, MAX_OPEN_FILES};
use super::super::test_fixtures as fixtures;
use super::super::{DiskImage, FILE_SYSTEMS, open_disk_with};
use super::*;

const MIB: usize = 1 << 20;

/// Writes `bytes` cut into parts of `part` bytes into `dir`: `stem.NNN`
/// numbered from `first`; the paths, the first part's first.
fn write_parts(dir: &Path, stem: &str, bytes: &[u8], part: usize, first: u64) -> Vec<PathBuf> {
    bytes
        .chunks(part)
        .zip(first..)
        .map(|(chunk, number)| {
            let path = dir.join(part_name(stem, 3, number));
            fs::write(&path, chunk).unwrap();
            path
        })
        .collect()
}

fn open_image(path: &Path) -> Result<Disk, DiskError> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    open_disk_with(
        &mut file,
        len,
        ContainerKind::RAW,
        Siblings::of(path).as_ref(),
    )
}

fn read_disk(path: &Path) -> io::Result<Vec<u8>> {
    let disk = open_image(path).map_err(io::Error::other)?;
    let mut bytes = Vec::new();
    disk.reader(File::open(path)?).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn refused(result: Result<Disk, DiskError>) -> Refusal {
    match result {
        Err(DiskError::Refused(refusal)) => *refusal,
        Err(error) => panic!("not a refusal: {error}"),
        Ok(disk) => panic!("opened: {} bytes", disk.size),
    }
}

fn item<'a>(refusal: &'a Refusal, name: &str) -> Option<&'a str> {
    refusal
        .items
        .iter()
        .find(|item| item.name == name)
        .and_then(|item| item.value.as_deref())
}

/// The bytes of the files at `paths`, joined.
fn joined(paths: &[PathBuf]) -> Vec<u8> {
    paths
        .iter()
        .flat_map(|path| fs::read(path).unwrap())
        .collect()
}

#[test]
fn part_names_end_with_three_to_nine_digits() {
    assert_eq!(
        parse("disk.img.001"),
        Some(PartName {
            stem: "disk.img",
            width: 3,
            number: 1
        })
    );
    assert_eq!(parse("disk.0000").map(|part| part.number), Some(0));
    assert_eq!(parse("disk.123456789").map(|part| part.width), Some(9));
    for name in [
        "disk.01",
        ".001",
        "disk.1234567890",
        "disk.00a",
        "disk",
        "disk.",
        "disk.+01",
    ] {
        assert_eq!(parse(name), None, "{name}");
        assert!(!is_part_name(name), "{name}");
    }
    let part = parse("a.b.001").unwrap();
    assert_eq!(part.with_number(2), "a.b.002");
    assert_eq!(part.with_number(1000), "a.b.1000");
}

#[test]
fn split_images_read_like_their_source() {
    let source = fixtures::vdisk("gpt-fat.img");
    for (part, first) in [(MIB, 1), (1_000_000, 1), (65_537, 1), (MIB, 0)] {
        let dir = tempfile::tempdir().unwrap();
        let paths = write_parts(dir.path(), "disk.img", &source, part, first);
        let disk = open_image(&paths[0]).unwrap();
        assert_eq!(disk.size, source.len() as u64, "{part}");
        assert!(read_disk(&paths[0]).unwrap() == source, "{part}");
        // Read backwards in small pieces across the part boundaries.
        let mut reader = disk.reader(File::open(&paths[0]).unwrap());
        let mut at = source.len();
        while at > 0 {
            let start = at.saturating_sub(300_007);
            let mut piece = vec![0; at - start];
            reader.seek(SeekFrom::Start(start as u64)).unwrap();
            reader.read_exact(&mut piece).unwrap();
            assert!(piece == source[start..at], "{part}: {start}");
            at = start;
        }
        // The partition table and the FAT volume behind it.
        let file = File::open(&paths[0]).unwrap();
        let len = file.metadata().unwrap().len();
        let (image, _) = DiskImage::open_with(
            file,
            len,
            ContainerKind::RAW,
            Siblings::of(&paths[0]).as_ref(),
            FILE_SYSTEMS,
        )
        .unwrap();
        assert!(
            image
                .volumes
                .iter()
                .any(|volume| volume.file_system.name() == Some("FAT12")),
            "{part}"
        );
    }
}

#[test]
fn a_part_without_later_parts_is_a_raw_image() {
    let source = fixtures::vdisk("gpt-fat.img");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disk.001");
    fs::write(&path, &source).unwrap();
    // Other files with similar names are no parts.
    fs::write(dir.path().join("disk.02"), b"x").unwrap();
    fs::write(dir.path().join("other.002"), b"x").unwrap();
    fs::write(dir.path().join("disk.0002"), b"x").unwrap();
    assert_eq!(open_image(&path).unwrap().size, source.len() as u64);
}

#[test]
fn writes_go_into_the_part_that_holds_them() {
    let source = fixtures::vdisk("gpt-fat.img");
    let dir = tempfile::tempdir().unwrap();
    let paths = write_parts(dir.path(), "disk.img", &source, 1_000_000, 1);
    let disk = open_image(&paths[0]).unwrap();
    let first = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&paths[0])
        .unwrap();
    let mut writer = DiskWriter::open(Box::new(first), 1_000_000, &disk).unwrap();
    // Across the boundaries of the first and second, and the third and
    // fourth part (a write the device splits), and at the very end.
    let mut expected = source.clone();
    let end = source.len();
    for (at, len) in [(1_000_000 - 700, 4096), (3_000_000 - 1, 2), (end - 5, 5)] {
        let data: Vec<u8> = (0..len)
            .map(|i| u8::try_from(i % 251).unwrap() ^ 0x5A)
            .collect();
        writer.seek(SeekFrom::Start(at as u64)).unwrap();
        writer.write_all(&data).unwrap();
        expected[at..at + len].copy_from_slice(&data);
    }
    writer.sync().unwrap();
    // Past the end of the disk: refused, nothing appended.
    writer.seek(SeekFrom::Start(end as u64)).unwrap();
    assert!(writer.write(b"!").is_err());
    drop(writer);
    let sizes: Vec<u64> = paths
        .iter()
        .map(|path| fs::metadata(path).unwrap().len())
        .collect();
    assert_eq!(sizes, [1_000_000, 1_000_000, 1_000_000, 1_000_000, 194_304]);
    assert!(joined(&paths) == expected);
    assert!(read_disk(&paths[0]).unwrap() == expected);
}

#[test]
fn a_gap_is_refused_naming_the_missing_part() {
    let source = fixtures::vdisk("gpt-fat.img");
    let dir = tempfile::tempdir().unwrap();
    let paths = write_parts(dir.path(), "disk.img", &source, MIB, 1);
    fs::remove_file(&paths[2]).unwrap();
    let refusal = refused(open_image(&paths[0]));
    assert_eq!(
        refusal.category,
        Category::SplitImage(SplitProblem::Missing)
    );
    assert_eq!(item(&refusal, "missing part"), Some("disk.img.003"));
    assert_eq!(item(&refusal, "next part found"), Some("disk.img.004"));
    assert!(
        refusal.message.contains("disk.img.003"),
        "{}",
        refusal.message
    );
    // A missing second part (the first two of three present otherwise).
    fs::remove_file(&paths[1]).unwrap();
    let refusal = refused(open_image(&paths[0]));
    assert_eq!(item(&refusal, "missing part"), Some("disk.img.002"));
}

#[test]
fn parts_of_the_wrong_size_are_refused_naming_them() {
    let source = fixtures::vdisk("gpt-fat.img");
    // A short middle part, a long middle part, an empty last part, a last
    // part longer than the first.
    let cases: [(usize, u64, &str); 4] = [
        (1, MIB as u64 - 512, "disk.img.002"),
        (2, MIB as u64 + 1, "disk.img.003"),
        (3, 0, "disk.img.004"),
        (3, MIB as u64 + 1, "disk.img.004"),
    ];
    for (index, len, name) in cases {
        let dir = tempfile::tempdir().unwrap();
        let paths = write_parts(dir.path(), "disk.img", &source, MIB, 1);
        File::options()
            .write(true)
            .open(&paths[index])
            .unwrap()
            .set_len(len)
            .unwrap();
        let refusal = refused(open_image(&paths[0]));
        assert_eq!(refusal.category, Category::SplitImage(SplitProblem::Size));
        assert_eq!(item(&refusal, "part"), Some(name), "{index} {len}");
        assert_eq!(
            item(&refusal, "size").map(str::to_owned),
            Some(format!("{len} bytes"))
        );
        assert!(refusal.message.contains(name), "{}", refusal.message);
    }
    // A shorter last part is how split ends.
    let dir = tempfile::tempdir().unwrap();
    let paths = write_parts(dir.path(), "disk.img", &source[..3 * MIB + 7], MIB, 1);
    assert_eq!(open_image(&paths[0]).unwrap().size, 3 * MIB as u64 + 7);
}

#[test]
fn more_than_a_thousand_parts_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    for number in 1..=u64::from(MAX_PARTS) {
        fs::write(dir.path().join(part_name("many", 3, number)), b"x").unwrap();
    }
    let siblings = Siblings::of(&dir.path().join("many.001")).unwrap();
    // A thousand parts open.
    let disk = open(&siblings, 1).unwrap().unwrap();
    assert_eq!(disk.size, u64::from(MAX_PARTS));
    fs::write(dir.path().join("many.1001"), b"x").unwrap();
    let refusal = refused(open(&siblings, 1).map(|disk| disk.unwrap()));
    assert_eq!(
        refusal.category,
        Category::SplitImage(SplitProblem::TooMany)
    );
    assert_eq!(item(&refusal, "most parts"), Some("1000"));
}

#[test]
fn a_thousand_parts_read_with_few_files_open() {
    let dir = tempfile::tempdir().unwrap();
    let bytes: Vec<u8> = (0..1000 * 512_usize)
        .map(|i| u8::try_from(i % 253).unwrap())
        .collect();
    let paths = write_parts(dir.path(), "many", &bytes, 512, 1);
    assert_eq!(paths.len(), 1000);
    assert!(read_disk(&paths[0]).unwrap() == bytes);
}

#[cfg(unix)]
#[test]
fn parts_that_are_no_regular_files_are_refused() {
    let source = fixtures::vdisk("gpt-fat.img");
    let kinds = [
        "symbolic link",
        "folder",
        "special file",
        "hard link",
        "link to a device",
    ];
    for kind in kinds {
        let dir = tempfile::tempdir().unwrap();
        let paths = write_parts(dir.path(), "disk.img", &source, MIB, 1);
        let target = &paths[1];
        let moved = dir.path().join("elsewhere");
        fs::rename(target, &moved).unwrap();
        match kind {
            // Even to a regular file of the right size.
            "symbolic link" => std::os::unix::fs::symlink(&moved, target).unwrap(),
            "folder" => fs::create_dir(target).unwrap(),
            "special file" => {
                let status = std::process::Command::new("mkfifo")
                    .arg(target)
                    .status()
                    .unwrap();
                assert!(status.success());
            }
            "hard link" => fs::hard_link(&paths[0], target).unwrap(),
            _ => std::os::unix::fs::symlink("/dev/zero", target).unwrap(),
        }
        let started = std::time::Instant::now();
        let refusal = refused(open_image(&paths[0]));
        assert!(started.elapsed().as_secs() < 10, "{kind}: blocked");
        assert_eq!(
            refusal.category,
            Category::SplitImage(SplitProblem::NotFile),
            "{kind}"
        );
        assert_eq!(item(&refusal, "part"), Some("disk.img.002"));
        let expected = match kind {
            "folder" => "folder",
            "special file" => "special file",
            "hard link" => "the same file as disk.img.001",
            _ => "symbolic link",
        };
        assert_eq!(item(&refusal, "kind"), Some(expected), "{kind}");
    }
}

#[test]
fn later_parts_opened_by_themselves_name_the_first_part() {
    let source = fixtures::vdisk("gpt-fat.img");
    let dir = tempfile::tempdir().unwrap();
    let paths = write_parts(dir.path(), "disk.img", &source, MIB, 1);
    let refusal = refused(open_image(&paths[2]));
    assert_eq!(
        refusal.category,
        Category::SplitImage(SplitProblem::NotFirst)
    );
    assert_eq!(item(&refusal, "first part"), Some("disk.img.001"));
    assert!(
        refusal.message.contains("disk.img.003") && refusal.message.contains("disk.img.001"),
        "{}",
        refusal.message
    );
    // Numbered from 000: the part 001 is a later part.
    let dir = tempfile::tempdir().unwrap();
    let paths = write_parts(dir.path(), "disk.img", &source, MIB, 0);
    let refusal = refused(open_image(&paths[1]));
    assert_eq!(item(&refusal, "first part"), Some("disk.img.000"));
    assert_eq!(open_image(&paths[0]).unwrap().size, source.len() as u64);
    // A later part copied alone is its own (raw) image.
    let dir = tempfile::tempdir().unwrap();
    let alone = dir.path().join("disk.img.002");
    fs::write(&alone, &source).unwrap();
    assert_eq!(open_image(&alone).unwrap().size, source.len() as u64);
}

#[test]
fn parts_that_change_after_the_image_was_opened_fail_to_read() {
    let source = fixtures::vdisk("gpt-fat.img");
    let dir = tempfile::tempdir().unwrap();
    let paths = write_parts(dir.path(), "disk.img", &source, MIB, 1);
    let disk = open_image(&paths[0]).unwrap();
    // Another file under the name of part 3 (same size), then a shorter
    // part 4.
    let replacement = dir.path().join("new");
    fs::write(&replacement, vec![0xEE; MIB]).unwrap();
    fs::rename(&replacement, &paths[2]).unwrap();
    let mut reader = disk.reader(File::open(&paths[0]).unwrap());
    let mut buffer = vec![0; 4096];
    reader.seek(SeekFrom::Start(2 * MIB as u64)).unwrap();
    let error = reader.read(&mut buffer).unwrap_err();
    assert!(error.to_string().contains("changed"), "{error}");
    File::options()
        .write(true)
        .open(&paths[3])
        .unwrap()
        .set_len(1000)
        .unwrap();
    let mut reader = disk.reader(File::open(&paths[0]).unwrap());
    reader.seek(SeekFrom::Start(3 * MIB as u64)).unwrap();
    assert!(reader.read(&mut buffer).is_err());
}

#[cfg(unix)]
#[test]
fn a_part_that_cannot_be_written_refuses_the_writer_before_any_change() {
    use std::os::unix::fs::PermissionsExt;
    let source = fixtures::vdisk("gpt-fat.img");
    let dir = tempfile::tempdir().unwrap();
    let paths = write_parts(dir.path(), "disk.img", &source, MIB, 1);
    fs::set_permissions(&paths[3], fs::Permissions::from_mode(0o444)).unwrap();
    let disk = open_image(&paths[0]).unwrap();
    let first = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&paths[0])
        .unwrap();
    let error = DiskWriter::open(Box::new(first), MIB as u64, &disk).unwrap_err();
    assert!(
        matches!(&error, DiskError::Io(error) if error.kind() == io::ErrorKind::PermissionDenied),
        "{error}"
    );
    assert!(joined(&paths) == source);
}

#[test]
fn parts_opened_for_writing_never_grow() {
    let source = fixtures::vdisk("gpt-fat.img");
    let dir = tempfile::tempdir().unwrap();
    let paths = write_parts(dir.path(), "disk.img", &source, MIB, 1);
    let disk = open_image(&paths[0]).unwrap();
    let files = SplitParts {
        dir: dir.path().to_path_buf(),
        parts: (1..4)
            .map(|index| {
                let metadata = fs::metadata(&paths[index]).unwrap();
                Part {
                    name: part_name("disk.img", 3, index as u64 + 1),
                    len: metadata.len(),
                    id: FileId::of(&paths[index], &metadata).unwrap(),
                }
            })
            .collect(),
    };
    let mut part = files.open_writable(3).unwrap();
    part.seek(SeekFrom::Start(MIB as u64 - 2)).unwrap();
    assert!(part.write(b"abc").is_err());
    part.write_all(b"ab").unwrap();
    assert!(part.write(b"c").is_err());
    part.sync().unwrap();
    assert_eq!(fs::metadata(&paths[3]).unwrap().len(), MIB as u64);
    // A writer whose first part changed size (the image was opened with
    // larger parts) cannot append to a later part either.
    let first = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&paths[0])
        .unwrap();
    first.set_len(2 * MIB as u64).unwrap();
    let mut writer = DiskWriter::open(Box::new(first), 2 * MIB as u64, &disk).unwrap();
    writer.seek(SeekFrom::Start(3 * MIB as u64)).unwrap();
    assert!(writer.write(b"x").is_err());
    assert_eq!(fs::metadata(&paths[1]).unwrap().len(), MIB as u64);
}

/// Image files in memory that count how many are open, and how many
/// writable ones were synced.
#[derive(Debug, Default)]
struct Counting {
    open: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
    synced: Arc<Mutex<Vec<u32>>>,
}

#[derive(Debug)]
struct Counted {
    data: io::Cursor<Vec<u8>>,
    file: u32,
    open: Arc<AtomicUsize>,
    synced: Arc<Mutex<Vec<u32>>>,
}

impl Counting {
    fn counted(&self, file: u32) -> Counted {
        let now = self.open.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        Counted {
            data: io::Cursor::new(vec![u8::try_from(file % 251).unwrap(); 512]),
            file,
            open: self.open.clone(),
            synced: self.synced.clone(),
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.data.read(buffer)
    }
}

impl Seek for Counted {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.data.seek(from)
    }
}

impl Write for Counted {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.data.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ImageFile for Counted {
    fn sync(&mut self) -> io::Result<()> {
        self.synced.lock().unwrap().push(self.file);
        Ok(())
    }
}

impl ImageFiles for Counting {
    fn open(&self, file: u32) -> io::Result<Box<dyn ReadSeek + Send>> {
        Ok(Box::new(self.counted(file)))
    }

    fn open_writable(&self, file: u32) -> io::Result<Box<dyn ImageFile>> {
        Ok(Box::new(self.counted(file)))
    }
}

#[test]
fn readers_and_writers_keep_few_parts_open_and_sync_those_they_close() {
    let parts = 64_u32;
    let files = Counting::default();
    let (open, most, synced) = (files.open.clone(), files.most.clone(), files.synced.clone());
    let disk = Disk::new(
        u64::from(parts) * 512,
        Arc::new(SplitMap { part_bytes: 512 }),
    )
    .with_files(Arc::new(files))
    .writable(WriteSupport::Writable(open_split));
    let mut bytes = Vec::new();
    disk.reader(io::Cursor::new(vec![0; 512]))
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes.len(), 64 * 512);
    assert_eq!(bytes[100 * 512 / 2], 50);
    assert!(most.load(Ordering::SeqCst) <= MAX_OPEN_FILES);
    assert_eq!(open.load(Ordering::SeqCst), 0);
    // A write into every part: parts closed to make room are synced first,
    // the rest when the writer syncs.
    most.store(0, Ordering::SeqCst);
    let image = tempfile::tempfile().unwrap();
    image.set_len(512).unwrap();
    let mut writer = DiskWriter::open(Box::new(image), 512, &disk).unwrap();
    writer.write_all(&vec![7; 64 * 512]).unwrap();
    assert!(most.load(Ordering::SeqCst) <= MAX_OPEN_FILES);
    let closed = synced.lock().unwrap().len();
    assert_eq!(closed, 63 - MAX_OPEN_FILES);
    writer.sync().unwrap();
    let mut all = synced.lock().unwrap().clone();
    all.sort_unstable();
    assert_eq!(all, (1..64).collect::<Vec<u32>>());
}
