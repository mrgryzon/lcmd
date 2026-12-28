//! VMDK delta links: children read through their parents (images built
//! here, and the qemu-made chain of the fixtures against the digests of
//! `qemu-img convert -O raw`), the refusals of a missing or changed parent,
//! writes that copy the parent's grains into the child only (also interrupted
//! at every step), and corrupted descriptors and children.
#![allow(clippy::cast_possible_truncation)]

use std::fs::{self, OpenOptions};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use proptest::prelude::*;

use super::super::container::ContainerInput;
use super::super::device::{Backing, DiskWriter, ImageFile, OneFile};
use super::super::diagnosis::{Category, ParentProblem};
use super::super::parent::{assemble, child_of, resolve};
use super::super::test_fixtures as fixtures;
use super::super::vm_builder::{self as builder, VmdkOptions};
use super::super::{CONTAINERS, ContainerKind, Disk, DiskError, DiskImage, FILE_SYSTEMS, Siblings};
use super::*;
use crate::vfs::CancelToken;

const KIND: ContainerKind = ContainerKind::VMDK;
/// The grains of the images built here: 4 KiB.
const GRAIN: usize = 4096;
/// Their disks: 16 grains.
const DISK: usize = 16 * GRAIN;

/// The disk of the VMDK image at `path`, without its chain.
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

/// The disk of the VMDK image at `path` with its chain.
fn open_chain(path: &Path) -> Result<Disk, DiskError> {
    let disk = open_alone(path)?;
    let chain = resolve(&disk, Some(path), CONTAINERS, &CancelToken::default())?;
    Ok(assemble(disk, chain))
}

/// The logical bytes of the image at `path`, read through its chain.
fn read_chain(path: &Path) -> Vec<u8> {
    let disk = open_chain(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut bytes = Vec::new();
    disk.reader(fs::File::open(path).unwrap())
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

fn refusal(result: Result<Disk, DiskError>) -> super::super::Refusal {
    match result {
        Err(DiskError::Refused(refusal)) => *refusal,
        Err(other) => panic!("not a refusal: {other}"),
        Ok(_) => panic!("opened"),
    }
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
    include_str!("../../../tests/fixtures/vdisk/vmdk-chain.sha256")
        .lines()
        .filter_map(|line| line.split_once("  "))
        .find(|(_, file)| *file == name)
        .map_or_else(|| panic!("no digest of {name}"), |(digest, _)| digest)
}

/// The bytes 0, 1, 2 … (mod 251).
fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|n| (n % 251) as u8).collect()
}

/// A descriptor of the sparse extent `file` (16 grains) with CID `own`, a
/// parent CID and a parent file name hint (none: `None`).
fn descriptor(file: &str, own: &str, parent: &str, hint: Option<&str>) -> String {
    let text = builder::vmdk_descriptor(
        "monolithicSparse",
        parent,
        &[&format!("RW {} SPARSE \"{file}\"", DISK / 512)],
    )
    .replacen("CID=12345678", &format!("CID={own}"), 1);
    match hint {
        Some(hint) => text.replace(
            "createType=",
            &format!("parentFileNameHint=\"{hint}\"\ncreateType="),
        ),
        None => text,
    }
}

/// A monolithicSparse image of `disk` with the embedded `descriptor`: 4 KiB
/// grains, tables of 4 entries (grain tables past the data of `disk` are left
/// out), zero grains for grains of zeros.
fn sparse_image(disk: &[u8], descriptor: &str, compress: bool) -> Vec<u8> {
    builder::vmdk_sparse(
        disk,
        &VmdkOptions {
            grain: (GRAIN / 512) as u64,
            gt_entries: 4,
            capacity: (DISK / 512) as u64,
            version: if compress { 3 } else { 1 },
            zero_grains: true,
            compress: compress.then_some(&super::super::tests::zlib as &dyn Fn(&[u8]) -> Vec<u8>),
            descriptor: Some(descriptor),
        },
    )
    .bytes
}

/// A folder with `base.vmdk` (a pattern disk, CID 12345678) and
/// `child.vmdk` (CID abcdef01, parent `base.vmdk`): grain 0 of 0xA1, grain 1
/// a zero grain, grain 2 of 0xB2, grain 3 entry 0, grains 4 to 15 without
/// grain tables. Returns the folder, the parent's bytes and the child's
/// logical bytes.
fn chain(compress: bool) -> (tempfile::TempDir, Vec<u8>, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let parent = pattern(DISK);
    let base = sparse_image(
        &parent,
        &descriptor("base.vmdk", "12345678", "ffffffff", None),
        false,
    );
    fs::write(dir.path().join("base.vmdk"), &base).unwrap();
    let mut own = vec![0xA1; GRAIN];
    own.extend_from_slice(&[0; GRAIN]);
    own.extend_from_slice(&[0xB2; GRAIN]);
    let child = sparse_image(
        &own,
        &descriptor("child.vmdk", "abcdef01", "12345678", Some("base.vmdk")),
        compress,
    );
    fs::write(dir.path().join("child.vmdk"), &child).unwrap();
    let mut logical = parent.clone();
    logical[..3 * GRAIN].copy_from_slice(&own);
    (dir, base, logical)
}

#[test]
fn delta_links_are_read_from_the_descriptor() {
    let parsed = parse_descriptor(
        descriptor(
            "child.vmdk",
            "ABCDEF01",
            "0badc0de",
            Some("../base dir/base.vmdk"),
        )
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(parsed.cid, Some(0xABCD_EF01));
    assert_eq!(parsed.parent_cid, Some(0x0BAD_C0DE));
    assert_eq!(parsed.parent_hint.as_deref(), Some("../base dir/base.vmdk"));
    let link = parsed.parent_link().unwrap();
    assert_eq!(link.paths, ["../base dir/base.vmdk"]);
    assert_eq!(link.identities, [Identity::new("CID", "0badc0de")]);
    assert_eq!(link.format, Some(KIND));
    assert_eq!(parsed.identities(), [Identity::new("CID", "abcdef01")]);
    // ffffffff (any case) means no parent; a short CID is padded.
    for none in ["ffffffff", "FFFFFFFF"] {
        let parsed = parse_descriptor(descriptor("a.vmdk", "fe", none, None).as_bytes()).unwrap();
        assert_eq!(parsed.parent_cid, None);
        assert!(parsed.parent_link().is_none());
        assert_eq!(parsed.identities(), [Identity::new("CID", "000000fe")]);
    }
    // A child without a hint still has a link (its parent is then missing).
    let parsed = parse_descriptor(descriptor("a.vmdk", "1", "2", None).as_bytes()).unwrap();
    assert_eq!(parsed.parent_link().unwrap().paths, Vec::<String>::new());
    // An own CID that is not one gives no identity.
    for bad in ["", "123456789", "xyz", "-1", "+1"] {
        let text = descriptor("a.vmdk", bad, "ffffffff", None);
        assert_eq!(
            parse_descriptor(text.as_bytes()).unwrap().cid,
            None,
            "{bad:?}"
        );
    }
}

#[test]
fn damaged_parent_fields_are_refused() {
    let damaged = "the VMDK parent CID is damaged";
    let twice = "the VMDK descriptor names its parent twice";
    let long = "x".repeat(MAX_PARENT_HINT + 1);
    let cases = [
        (descriptor("a.vmdk", "1", "", None), damaged),
        (descriptor("a.vmdk", "1", "123456789", None), damaged),
        (descriptor("a.vmdk", "1", "-1", None), damaged),
        (descriptor("a.vmdk", "1", "g0000000", None), damaged),
        (
            descriptor("a.vmdk", "1", "2", None).replace("version=1", "parentCID=3"),
            twice,
        ),
        (
            descriptor("a.vmdk", "1", "2", Some("a")).replace("version=1", "parentFileNameHint=b"),
            twice,
        ),
        (
            descriptor("a.vmdk", "1", "2", Some(&long)),
            "the VMDK parent file name is too long",
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(
            parse_descriptor(text.as_bytes()).unwrap_err().to_string(),
            expected,
            "{text}"
        );
    }
    // The longest hint is kept as it is (parent.rs checks it).
    let longest = "y".repeat(MAX_PARENT_HINT);
    let text = descriptor("a.vmdk", "1", "2", Some(&longest));
    assert_eq!(
        parse_descriptor(text.as_bytes()).unwrap().parent_hint,
        Some(longest)
    );
}

#[test]
fn unallocated_grains_of_a_child_read_through_its_parent_and_zero_grains_stay_zero() {
    for compress in [false, true] {
        let (dir, _, logical) = chain(compress);
        let child = dir.path().join("child.vmdk");
        let disk = open_alone(&child).unwrap();
        assert_eq!(disk.identities(), [Identity::new("CID", "abcdef01")]);
        let link = disk.parent_link().unwrap();
        assert_eq!(link.paths, ["base.vmdk"]);
        assert_eq!(link.identities, [Identity::new("CID", "12345678")]);
        // Grain 0 is the child's, grain 1 a zero grain, grain 3 (entry 0)
        // and grain 8 (no grain table) the parent's.
        let mut file = fs::File::open(&child).unwrap();
        let mut files = OneFile(&mut file);
        let backing = |offset: usize, files: &mut OneFile<'_>| {
            disk.map().extent(offset as u64, files).unwrap().backing
        };
        assert!(!matches!(
            backing(0, &mut files),
            Backing::Parent | Backing::Zero
        ));
        assert_eq!(backing(GRAIN, &mut files), Backing::Zero);
        assert_eq!(backing(3 * GRAIN, &mut files), Backing::Parent);
        let missing = disk.map().extent(8 * GRAIN as u64, &mut files).unwrap();
        assert_eq!(missing.backing, Backing::Parent);
        assert_eq!(missing.len, 4 * GRAIN as u64, "the whole missing table");
        assert!(read_chain(&child) == logical, "compressed: {compress}");
        // The parent has no parent; the chain is listed.
        let opened = open_chain(&child).unwrap();
        let entries = opened.chain();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, dir.path().join("base.vmdk"));
        assert_eq!(entries[0].identity, Some(Identity::new("CID", "12345678")));
        // Without resolving the chain, the disk is refused.
        let Err(DiskError::Refused(refused)) = DiskImage::from_disk(
            fs::File::open(&child).unwrap(),
            KIND,
            open_alone(&child).unwrap(),
            FILE_SYSTEMS,
        ) else {
            panic!("opened without its parent");
        };
        assert_eq!(
            refused.category,
            Category::ParentImage(ParentProblem::Missing)
        );
    }
}

/// The fixtures `names` written into a new folder.
fn fixture_folder(names: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in names {
        fs::write(dir.path().join(name), fixtures::vdisk(name)).unwrap();
    }
    dir
}

const CHAIN: [&str; 3] = [
    "gpt-fat-sparse.vmdk",
    "vmdk-chain-1.vmdk",
    "vmdk-chain-2.vmdk",
];

#[test]
fn qemu_made_children_read_like_qemu_img_convert() {
    let dir = fixture_folder(&[CHAIN[0], CHAIN[1], CHAIN[2], "child.vmdk"]);
    // A child without grains of its own reads like its parent's source.
    assert!(read_chain(&dir.path().join("child.vmdk")) == fixtures::vdisk("gpt-fat.img"));
    for name in &CHAIN[1..] {
        assert_eq!(
            sha256(&read_chain(&dir.path().join(name))),
            digest(name),
            "{name}"
        );
    }
    let two = open_chain(&dir.path().join(CHAIN[2])).unwrap();
    let names: Vec<_> = two
        .chain()
        .iter()
        .map(|entry| entry.path.file_name().unwrap().to_owned())
        .collect();
    assert_eq!(names, [CHAIN[1], CHAIN[0]]);
    // The zero grain over the first child's data reads as zeros.
    let bytes = read_chain(&dir.path().join(CHAIN[2]));
    assert!(
        bytes[3 << 20..(3 << 20) + 65536]
            .iter()
            .all(|byte| *byte == 0)
    );
    assert!(bytes[(3 << 20) + 128 * 1024..][..4096].contains(&0x33));
}

#[test]
fn missing_and_changed_parents_are_refused() {
    let dir = fixture_folder(&["child.vmdk"]);
    let child = dir.path().join("child.vmdk");
    let missing = refusal(open_chain(&child));
    assert_eq!(
        missing.category,
        Category::ParentImage(ParentProblem::Missing)
    );
    assert!(
        missing.message.contains("gpt-fat-sparse.vmdk"),
        "{}",
        missing.message
    );
    // Another VMDK under the parent's name has another CID.
    fs::write(
        dir.path().join("gpt-fat-sparse.vmdk"),
        fixtures::vdisk("qcow2-mbr.vmdk"),
    )
    .unwrap();
    let changed = refusal(open_chain(&child));
    assert_eq!(
        changed.category,
        Category::ParentImage(ParentProblem::Changed)
    );
    let parent_cid = parse_descriptor(&embedded(&fixtures::vdisk("child.vmdk")))
        .unwrap()
        .parent_cid
        .unwrap();
    assert!(
        changed.message.contains(&format!("{parent_cid:08x}")),
        "{}",
        changed.message
    );
}

/// The embedded descriptor of the sparse extent `bytes`.
fn embedded(bytes: &[u8]) -> Vec<u8> {
    let at = u64::from_le_bytes(bytes[28..36].try_into().unwrap()) as usize * 512;
    let len = u64::from_le_bytes(bytes[36..44].try_into().unwrap()) as usize * 512;
    let text = &bytes[at..at + len];
    let end = text.iter().position(|byte| *byte == 0).unwrap_or(len);
    text[..end].to_vec()
}

fn open_rw(path: &Path) -> fs::File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap()
}

#[test]
fn writes_copy_the_parent_grain_into_the_child_only() {
    let (dir, base, mut logical) = chain(false);
    let child = dir.path().join("child.vmdk");
    let before = fs::read(&child).unwrap();
    let disk = open_chain(&child).unwrap();
    let mut writer =
        DiskWriter::open(Box::new(open_rw(&child)), before.len() as u64, &disk).unwrap();
    // In place (grain 0), into a zero grain (1), an unallocated grain (3)
    // and a grain without a grain table (9).
    for (offset, data) in [
        (10, &b"in place"[..]),
        (GRAIN + 100, b"zero grain"),
        (3 * GRAIN + 200, b"from the parent"),
        (9 * GRAIN + 4000, b"new table"),
    ] {
        writer.seek(SeekFrom::Start(offset as u64)).unwrap();
        writer.write_all(data).unwrap();
        logical[offset..offset + data.len()].copy_from_slice(data);
    }
    writer.sync().unwrap();
    let mut seen = Vec::new();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer.read_to_end(&mut seen).unwrap();
    assert!(seen == logical);
    drop(writer);
    assert!(
        fs::read(dir.path().join("base.vmdk")).unwrap() == base,
        "the parent keeps its bytes"
    );
    assert!(read_chain(&child) == logical);
    // The child has a new CID and keeps its parent's.
    let after = fs::read(&child).unwrap();
    assert!(after.len() > before.len());
    let parsed = parse_descriptor(&embedded(&after)).unwrap();
    assert_ne!(parsed.cid, Some(0xABCD_EF01));
    assert_eq!(parsed.parent_cid, Some(0x1234_5678));
    assert_eq!(parsed.parent_hint.as_deref(), Some("base.vmdk"));
    // The parent cannot be written while the child names it.
    let cancel = CancelToken::default();
    assert_eq!(
        child_of(&dir.path().join("base.vmdk"), CONTAINERS, &cancel).unwrap(),
        Some(child.clone())
    );
    assert_eq!(child_of(&child, CONTAINERS, &cancel).unwrap(), None);
}

/// An image in memory whose writes and syncs fail once `budget` were made;
/// the failing write stores the whole sectors of its first half (torn).
#[derive(Clone)]
struct Failing(Arc<Mutex<FailingState>>);

/// The bytes, the writes left, the writes made, and whether the torn write
/// happened.
type FailingState = (Cursor<Vec<u8>>, usize, usize, bool);

impl Failing {
    fn new(bytes: Vec<u8>, budget: usize) -> Self {
        Self(Arc::new(Mutex::new((Cursor::new(bytes), budget, 0, false))))
    }

    fn contents(&self) -> Vec<u8> {
        self.0.lock().unwrap().0.get_ref().clone()
    }

    fn made(&self) -> usize {
        self.0.lock().unwrap().2
    }
}

impl Read for Failing {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.lock().unwrap().0.read(buffer)
    }
}

impl Seek for Failing {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.0.lock().unwrap().0.seek(from)
    }
}

impl Write for Failing {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let mut state = self.0.lock().unwrap();
        state.2 += 1;
        if state.1 > 0 {
            state.1 -= 1;
            return state.0.write(buffer);
        }
        if !state.3 {
            state.3 = true;
            let start = state.0.position();
            let half = start + buffer.len() as u64 / 2;
            let end = half - half % 512;
            if end > start {
                let len = (end - start) as usize;
                state.0.write_all(&buffer[..len])?;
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
        let mut state = self.0.lock().unwrap();
        state.2 += 1;
        if state.1 > 0 {
            state.1 -= 1;
            Ok(())
        } else {
            Err(io::Error::other("interrupted"))
        }
    }
}

/// Writes into newly allocated grains of the second child of the fixture
/// chain (64 KiB grains): one its parents have (FAT data), the zero grain,
/// one the first child has (partly), and one nobody has.
const CHANGES: [(usize, &[u8]); 4] = [
    ((1 << 20) + 65536 + 300, b"over the base"),
    ((3 << 20) + 1000, b"over the zero grain"),
    ((3 << 20) + 128 * 1024 + 8000, b"over the first child"),
    ((3 << 20) + 512 * 1024, b"over nothing"),
];

/// Runs [`CHANGES`] on the image `original` of `disk`, failing after
/// `budget` writes; returns the image and how many writes were made.
fn change(disk: &Disk, original: &[u8], budget: usize) -> (Vec<u8>, io::Result<()>, usize) {
    let file = Failing::new(original.to_vec(), budget);
    let result = DiskWriter::open(Box::new(file.clone()), original.len() as u64, disk)
        .map_err(|error| io::Error::other(error.to_string()))
        .and_then(|mut writer| {
            for (offset, data) in CHANGES {
                writer.seek(SeekFrom::Start(offset as u64))?;
                writer.write_all(data)?;
            }
            writer.sync()
        });
    (file.contents(), result, file.made())
}

#[test]
fn interrupted_writes_into_a_child_leave_every_grain_as_it_was_or_as_written() {
    let dir = fixture_folder(&CHAIN);
    let path = dir.path().join(CHAIN[2]);
    let original = fs::read(&path).unwrap();
    let parents: Vec<Vec<u8>> = CHAIN[..2]
        .iter()
        .map(|name| fs::read(dir.path().join(name)).unwrap())
        .collect();
    let disk = open_chain(&path).unwrap();
    let before = read_chain(&path);
    let mut after = before.clone();
    for (offset, data) in CHANGES {
        after[offset..offset + data.len()].copy_from_slice(data);
    }
    let (complete, result, total) = change(&disk, &original, usize::MAX);
    result.unwrap();
    assert!(total > 10, "{total} writes");
    fs::write(&path, &complete).unwrap();
    assert!(read_chain(&path) == after);
    let grain = 65536;
    for budget in 0..total {
        let (bytes, result, _) = change(&disk, &original, budget);
        assert!(result.is_err(), "{budget} of {total}");
        fs::write(&path, &bytes).unwrap();
        let read = read_chain(&path);
        for (index, (now, (old, new))) in read
            .chunks(grain)
            .zip(before.chunks(grain).zip(after.chunks(grain)))
            .enumerate()
        {
            assert!(
                now == old || now == new,
                "grain {index} after {budget} of {total} writes"
            );
        }
        for (name, bytes) in CHAIN[..2].iter().zip(&parents) {
            assert!(fs::read(dir.path().join(name)).unwrap() == *bytes, "{name}");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Random parent fields never make the parser panic, and what it
    /// accepts is bounded.
    #[test]
    fn random_parent_fields_never_panic(
        fields in prop::collection::vec(
            (
                prop::sample::select(vec![
                    "CID", "parentCID", "parentFileNameHint", " parentCID ", "CID ",
                ]),
                prop::sample::select(vec![
                    "", "ffffffff", "FFFFFFFF", "0", "fffffffe", "123456789", "zz", "\"",
                    "\"../../etc/passwd\"", "\"C:\\\\vm\\\\base.vmdk\"", "\"\\\\\\\\srv\\\\x\"",
                    "\"a\u{0}b\"", "\"base.vmdk\"", "-1", "0x10",
                ]),
            ),
            0..8,
        ),
    ) {
        let mut text = String::from("# Disk DescriptorFile\nversion=1\n");
        for (key, value) in fields {
            text.push_str(key);
            text.push('=');
            text.push_str(value);
            text.push('\n');
        }
        text.push_str("RW 16 ZERO\n");
        if let Ok(parsed) = parse_descriptor(text.as_bytes()) {
            if let Some(hint) = &parsed.parent_hint {
                prop_assert!(hint.len() <= MAX_PARENT_HINT);
            }
            if let Some(link) = parsed.parent_link() {
                prop_assert!(link.paths.len() <= 1);
                prop_assert_eq!(link.identities.len(), 1);
            }
        }
    }

    /// Corrupted headers, descriptors and tables of a child never make
    /// opening or reading it through its chain panic.
    #[test]
    fn corrupted_children_never_panic(
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..16,
        ),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let dir = fixture_folder(&CHAIN);
        let path = dir.path().join(CHAIN[2]);
        let mut bytes = fs::read(&path).unwrap();
        // The header, the descriptor, the grain directory and table.
        let at = |field: usize| {
            u64::from_le_bytes(bytes[field..field + 8].try_into().unwrap()) as usize * 512
        };
        let gd = at(56);
        let gt = u32::from_le_bytes(bytes[gd..gd + 4].try_into().unwrap()) as usize * 512;
        let ranges = [(0, 96), (at(28), 512), (gd, 64), (at(48), 64), (gt, 256)];
        for (range, offset, value) in edits {
            let (start, len) = ranges[range.index(ranges.len())];
            let at = start + offset.index(len);
            if at < bytes.len() {
                bytes[at] = value;
            }
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        fs::write(&path, &bytes).unwrap();
        if let Ok(disk) = open_chain(&path) {
            let mut sink = Vec::new();
            let _ = disk
                .reader(fs::File::open(&path).unwrap())
                .take(8 << 20)
                .read_to_end(&mut sink);
            prop_assert!(sink.len() as u64 <= disk.size);
        }
    }
}
