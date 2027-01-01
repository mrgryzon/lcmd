//! Parent chains with a synthetic differencing container (tests only: no
//! real format returns a parent link yet): reads through one and three
//! levels, refusals (missing, changed, loop, too long, special files), the
//! parent's bytes in newly allocated blocks (append and QCOW2 writers), and
//! the refusal to write an image another one names as its parent.
use std::collections::BTreeSet;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::super::append::{AppendFormat, AppendMap, write_zeros};
use super::super::container::{Container, ContainerInput, ContainerKind, ContainerProbe};
use super::super::device::{
    Backing, BlockMap, ChainEntry, Disk, DiskWriter, Extent, FileAccess, Identity, ImageFile,
    OneFile, ParentDisk, ParentImage, ParentLink, WritableMap, WriteSupport,
};
use super::super::diagnosis::{Category, ParentProblem, Refusal};
use super::super::{DiskError, DiskImage, FILE_SYSTEMS, invalid, read_at};
use super::*;
use crate::vfs::{CancelToken, ReadSeek};

#[path = "../../../tests/support/qcow2_check.rs"]
mod qcow2_check;

const MAGIC: &[u8; 8] = b"LCMDTDIF";
const HEADER: usize = 512;
const ABSENT: u32 = u32::MAX;
const MAX_TEST_BLOCKS: u64 = 4096;

/// A test differencing image (`.tdif`): a 512-byte header (magic, disk
/// size, block size, block count, own id, parent id, parent format hint,
/// parent path), a table of 32-bit block numbers (`ABSENT`: the block reads
/// through the parent, or as zeros without one) and the blocks.
#[derive(Debug)]
pub(crate) struct TdifContainer;

pub(crate) static TDIF: ContainerKind = ContainerKind::new(&TdifContainer);
/// The containers parents are probed as in these tests.
pub(crate) static TEST_CONTAINERS: [ContainerKind; 2] = [TDIF, ContainerKind::RAW];

#[derive(Clone, Debug)]
struct Layout {
    size: u64,
    block: u64,
    base: u64,
    own: [u8; 16],
    parent_id: [u8; 16],
    hint: u8,
    path: Option<String>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        use std::fmt::Write as _;
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn layout(image: &mut dyn ReadSeek, len: u64) -> Result<(Layout, Vec<u32>), DiskError> {
    let mut header = [0; HEADER];
    read_at(image, len, 0, &mut header)?;
    if &header[..8] != MAGIC {
        return Err(invalid("not a test image"));
    }
    let size = u64::from_le_bytes(header[8..16].try_into().unwrap());
    let block = u64::from(u32::from_le_bytes(header[16..20].try_into().unwrap()));
    let count = u64::from(u32::from_le_bytes(header[20..24].try_into().unwrap()));
    if !block.is_power_of_two()
        || !(512..=1 << 20).contains(&block)
        || count > MAX_TEST_BLOCKS
        || count != size.div_ceil(block)
    {
        return Err(invalid("bad test image header"));
    }
    let path_len = usize::from(u16::from_le_bytes([header[58], header[59]]));
    if path_len > 400 {
        return Err(invalid("bad test image header"));
    }
    let path = (path_len > 0)
        .then(|| String::from_utf8(header[60..60 + path_len].to_vec()))
        .transpose()
        .map_err(|_| invalid("bad test image header"))?;
    let base = (HEADER as u64 + count * 4).next_multiple_of(512);
    let mut table = vec![0; usize::try_from(count * 4).unwrap()];
    read_at(image, len, HEADER as u64, &mut table)?;
    let entries: Vec<u32> = table
        .as_chunks::<4>()
        .0
        .iter()
        .map(|raw| u32::from_le_bytes(*raw))
        .collect();
    for entry in &entries {
        if *entry != ABSENT && base + (u64::from(*entry) + 1) * block > len {
            return Err(invalid("a test image block lies outside the image"));
        }
    }
    Ok((
        Layout {
            size,
            block,
            base,
            own: header[24..40].try_into().unwrap(),
            parent_id: header[40..56].try_into().unwrap(),
            hint: header[56],
            path,
        },
        entries,
    ))
}

#[derive(Debug)]
struct TdifMap {
    block: u64,
    base: u64,
    entries: Arc<[u32]>,
    absent: Backing,
}

impl BlockMap for TdifMap {
    fn extent(&self, offset: u64, _: &mut dyn FileAccess) -> io::Result<Extent> {
        let index = usize::try_from(offset / self.block).unwrap();
        let within = offset % self.block;
        let entry = self.entries.get(index).copied().unwrap_or(ABSENT);
        let backing = if entry == ABSENT {
            self.absent
        } else {
            Backing::Image {
                file: 0,
                offset: self.base + u64::from(entry) * self.block + within,
            }
        };
        Ok(Extent {
            len: self.block - within,
            backing,
        })
    }
}

#[derive(Debug)]
struct TdifWriter {
    block: u64,
    base: u64,
    entries: Vec<u32>,
    dirty: BTreeSet<usize>,
    next: u32,
    absent: Backing,
}

impl AppendFormat for TdifWriter {
    fn block_bytes(&self) -> u64 {
        self.block
    }

    fn absent(&self) -> Backing {
        self.absent
    }

    fn lookup(&mut self, index: u64, _: &mut dyn FileAccess) -> io::Result<Option<u64>> {
        let entry = self
            .entries
            .get(usize::try_from(index).unwrap())
            .copied()
            .unwrap_or(ABSENT);
        Ok((entry != ABSENT).then(|| self.base + u64::from(entry) * self.block))
    }

    fn append(&mut self, index: u64, image: &mut dyn ImageFile) -> io::Result<u64> {
        let at = self.base + u64::from(self.next) * self.block;
        write_zeros(image, at, self.block)?;
        let index = usize::try_from(index).unwrap();
        self.entries[index] = self.next;
        self.dirty.insert(index);
        self.next += 1;
        Ok(at)
    }

    fn commit(&mut self, image: &mut dyn ImageFile) -> io::Result<()> {
        for index in std::mem::take(&mut self.dirty) {
            image.seek(SeekFrom::Start(HEADER as u64 + index as u64 * 4))?;
            image.write_all(&self.entries[index].to_le_bytes())?;
        }
        image.sync()
    }

    fn snapshot(&self) -> Arc<dyn BlockMap> {
        Arc::new(TdifMap {
            block: self.block,
            base: self.base,
            entries: Arc::from(self.entries.as_slice()),
            absent: self.absent,
        })
    }
}

fn absent_of(layout: &Layout) -> Backing {
    if layout.path.is_some() {
        Backing::Parent
    } else {
        Backing::Zero
    }
}

fn open_writable(
    image: &mut dyn ReadSeek,
    len: u64,
    _: &Disk,
) -> Result<Arc<dyn WritableMap>, DiskError> {
    let (layout, entries) = layout(image, len)?;
    let next = entries
        .iter()
        .filter(|entry| **entry != ABSENT)
        .map(|entry| entry + 1)
        .max()
        .unwrap_or(0);
    Ok(Arc::new(AppendMap::new(TdifWriter {
        block: layout.block,
        base: layout.base,
        entries,
        dirty: BTreeSet::new(),
        next,
        absent: absent_of(&layout),
    })))
}

impl Container for TdifContainer {
    fn kind(&self) -> &'static str {
        "archive/tdif"
    }

    fn label(&self) -> &'static str {
        "Test differencing image"
    }

    fn suffixes(&self) -> &'static [&'static str] {
        &[".tdif"]
    }

    fn probe(&self, probe: &ContainerProbe<'_>) -> bool {
        probe.head.starts_with(MAGIC)
    }

    fn open(&self, input: &mut ContainerInput<'_>) -> Result<Disk, DiskError> {
        let (layout, entries) = layout(input.image, input.len)?;
        let map = TdifMap {
            block: layout.block,
            base: layout.base,
            entries: Arc::from(entries),
            absent: absent_of(&layout),
        };
        let mut disk =
            Disk::new(layout.size, Arc::new(map)).writable(WriteSupport::Writable(open_writable));
        if layout.own != [0; 16] {
            disk = disk.with_identities(vec![Identity::new("test id", hex(&layout.own))]);
        }
        if let Some(path) = layout.path {
            disk = disk.with_parent_link(ParentLink {
                paths: vec![path],
                identities: if layout.parent_id == [0; 16] {
                    Vec::new()
                } else {
                    vec![Identity::new("test id", hex(&layout.parent_id))]
                },
                format: match layout.hint {
                    1 => Some(ContainerKind::RAW),
                    2 => Some(TDIF),
                    _ => None,
                },
            });
        }
        Ok(disk)
    }
}

/// A test image to build.
#[derive(Clone, Debug)]
pub(crate) struct Tdif {
    size: u64,
    block: u64,
    own: u8,
    parent_id: u8,
    hint: u8,
    path: Option<String>,
    blocks: Vec<(usize, Vec<u8>)>,
}

impl Tdif {
    pub(crate) fn new(size: u64, block: u64) -> Self {
        Self {
            size,
            block,
            own: 0,
            parent_id: 0,
            hint: 0,
            path: None,
            blocks: Vec::new(),
        }
    }

    /// Identified by sixteen bytes `id`.
    pub(crate) fn id(mut self, id: u8) -> Self {
        self.own = id;
        self
    }

    /// With the parent `path` (whose id must be `id`, 0: not checked).
    pub(crate) fn parent(mut self, path: &str, id: u8) -> Self {
        self.path = Some(path.to_owned());
        self.parent_id = id;
        self
    }

    fn hint(mut self, hint: u8) -> Self {
        self.hint = hint;
        self
    }

    /// With block `index` holding `bytes` (the rest of it zeros).
    pub(crate) fn block(mut self, index: usize, bytes: &[u8]) -> Self {
        self.blocks.push((index, bytes.to_vec()));
        self
    }

    pub(crate) fn build(&self) -> Vec<u8> {
        let count = self.size.div_ceil(self.block);
        let base = (HEADER as u64 + count * 4).next_multiple_of(512);
        let mut bytes = vec![0; usize::try_from(base).unwrap()];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..16].copy_from_slice(&self.size.to_le_bytes());
        bytes[16..20].copy_from_slice(&u32::try_from(self.block).unwrap().to_le_bytes());
        bytes[20..24].copy_from_slice(&u32::try_from(count).unwrap().to_le_bytes());
        bytes[24..40].fill(self.own);
        bytes[40..56].fill(self.parent_id);
        bytes[56] = self.hint;
        if let Some(path) = &self.path {
            bytes[58..60].copy_from_slice(&u16::try_from(path.len()).unwrap().to_le_bytes());
            bytes[60..60 + path.len()].copy_from_slice(path.as_bytes());
        }
        let mut entries = vec![ABSENT; usize::try_from(count).unwrap()];
        for (number, (index, data)) in self.blocks.iter().enumerate() {
            entries[*index] = u32::try_from(number).unwrap();
            let mut block = data.clone();
            block.resize(usize::try_from(self.block).unwrap(), 0);
            bytes.extend_from_slice(&block);
        }
        for (index, entry) in entries.iter().enumerate() {
            let at = HEADER + index * 4;
            bytes[at..at + 4].copy_from_slice(&entry.to_le_bytes());
        }
        bytes
    }

    pub(crate) fn write(&self, path: &Path) {
        std::fs::write(path, self.build()).unwrap();
    }
}

/// Opens the local image at `path` with its chain.
fn open_chain(path: &Path) -> Result<Disk, DiskError> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let disk = TDIF.container().open(&mut ContainerInput {
        image: &mut file,
        len,
        siblings: None,
    })?;
    let chain = resolve(&disk, Some(path), &TEST_CONTAINERS, &CancelToken::default())?;
    Ok(assemble(disk, chain))
}

/// The logical bytes of the image at `path`, read through its chain.
fn read_all(path: &Path) -> Vec<u8> {
    let disk = open_chain(path).unwrap();
    let mut bytes = Vec::new();
    disk.reader(std::fs::File::open(path).unwrap())
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

fn refused(result: Result<Disk, DiskError>) -> Refusal {
    match result {
        Err(DiskError::Refused(refusal)) => *refusal,
        Err(other) => panic!("not a refusal: {other}"),
        Ok(_) => panic!("opened"),
    }
}

fn filled(len: usize, byte: u8) -> Vec<u8> {
    vec![byte; len]
}

/// The bytes 0, 1, 2 … (mod 251) of a pattern disk.
fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|n| u8::try_from(n % 251).unwrap()).collect()
}

fn diagnosis_of(refusal: Refusal) -> super::super::VolumeDiagnosis {
    super::super::diagnose_image(
        super::super::image_facts(TDIF, &mut Cursor::new(Vec::new()), 0),
        &DiskError::Refused(Box::new(refusal)),
    )
}

#[test]
fn reads_fall_through_one_level_to_a_raw_parent() {
    let dir = tempfile::tempdir().unwrap();
    let base = pattern(8 * 1024);
    std::fs::write(dir.path().join("base.img"), &base).unwrap();
    // A raw disk without a partition table probes as nothing: the hint says.
    Tdif::new(8 * 1024, 1024)
        .parent("base.img", 0)
        .hint(1)
        .block(2, &filled(1024, 0xCC))
        .write(&dir.path().join("child.tdif"));
    let mut expected = base;
    expected[2048..3072].fill(0xCC);
    assert_eq!(read_all(&dir.path().join("child.tdif")), expected);
    // The chain is listed, the nearest parent first.
    let disk = open_chain(&dir.path().join("child.tdif")).unwrap();
    let chain = disk.chain();
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0].kind, "archive/disk");
    assert_eq!(chain[0].path, dir.path().join("base.img"));
    assert_eq!(chain[0].file_size, 8 * 1024);
}

#[test]
fn reads_fall_through_three_levels() {
    let dir = tempfile::tempdir().unwrap();
    let block = 1024;
    let mut base = Tdif::new(6 * 1024, block).id(1);
    for index in 0..6 {
        base = base.block(index, &filled(1024, 0xA0 + u8::try_from(index).unwrap()));
    }
    base.write(&dir.path().join("base.tdif"));
    Tdif::new(6 * 1024, block)
        .id(2)
        .parent("base.tdif", 1)
        .block(1, &filled(1024, 0xB1))
        .write(&dir.path().join("mid.tdif"));
    std::fs::create_dir(dir.path().join("Snapshots")).unwrap();
    // A relative path with a parent folder.
    Tdif::new(6 * 1024, block)
        .id(3)
        .parent("../mid.tdif", 2)
        .block(2, &filled(1024, 0xC2))
        .write(&dir.path().join("Snapshots/upper.tdif"));
    // A Windows path counts by its name; larger than its parent: past the
    // parent's end it reads zeros.
    Tdif::new(8 * 1024, block)
        .id(4)
        .parent("C:\\VMs\\Snapshots\\upper.tdif", 3)
        .block(3, &filled(1024, 0xD3))
        .write(&dir.path().join("Snapshots/top.tdif"));
    let mut expected = Vec::new();
    for byte in [0xA0, 0xB1, 0xC2, 0xD3, 0xA4, 0xA5, 0, 0] {
        expected.extend(filled(1024, byte));
    }
    let top = dir.path().join("Snapshots/top.tdif");
    assert_eq!(read_all(&top), expected);
    let disk = open_chain(&top).unwrap();
    let names: Vec<String> = disk
        .chain()
        .iter()
        .map(|entry| {
            entry
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(names, ["upper.tdif", "mid.tdif", "base.tdif"]);
    assert_eq!(
        disk.chain()[2].identity,
        Some(Identity::new("test id", hex(&[1; 16])))
    );
    // Reads in pieces that cross blocks of different levels.
    let mut reader = disk.reader(std::fs::File::open(&top).unwrap());
    reader.seek(SeekFrom::Start(1000)).unwrap();
    let mut piece = vec![0; 3000];
    reader.read_exact(&mut piece).unwrap();
    assert_eq!(piece, expected[1000..4000]);
    // A bare name is found one folder up (VirtualBox keeps snapshots below
    // the base image).
    Tdif::new(6 * 1024, block)
        .parent("mid.tdif", 2)
        .write(&dir.path().join("Snapshots/named.tdif"));
    let mut middle = Vec::new();
    for byte in [0xA0, 0xB1, 0xA2, 0xA3, 0xA4, 0xA5] {
        middle.extend(filled(1024, byte));
    }
    assert_eq!(read_all(&dir.path().join("Snapshots/named.tdif")), middle);
}

#[test]
fn the_chain_is_listed_in_the_image_facts_child_first() {
    let dir = tempfile::tempdir().unwrap();
    Tdif::new(4096, 1024)
        .id(1)
        .write(&dir.path().join("base.tdif"));
    let child = dir.path().join("child.tdif");
    Tdif::new(4096, 1024)
        .id(2)
        .parent("base.tdif", 1)
        .write(&child);
    let disk = open_chain(&child).unwrap();
    let entry = ChainEntry {
        format: TDIF.container().label(),
        kind: TDIF.kind(),
        path: child.clone(),
        file_size: std::fs::metadata(&child).unwrap().len(),
        disk_size: disk.size,
        identity: disk.identities().first().cloned(),
    };
    let parents: Vec<ChainEntry> = disk.chain().iter().map(|entry| (**entry).clone()).collect();
    let facts = chain_facts(&entry, &parents);
    let values: Vec<&str> = facts.iter().map(|fact| fact.value.as_str()).collect();
    assert_eq!(
        values,
        [
            format!(
                "1. {} – Test differencing image – 1 KiB – test id {}",
                child.display(),
                hex(&[2; 16])
            ),
            format!(
                "2. {} – Test differencing image – 1 KiB – test id {}",
                dir.path().join("base.tdif").display(),
                hex(&[1; 16])
            ),
        ]
    );
    assert!(facts.iter().all(|fact| fact.label == "Image chain"));
}

#[test]
fn a_missing_parent_lists_the_references_and_the_paths_tried() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("vm")).unwrap();
    Tdif::new(4096, 1024)
        .parent("disks/gone.tdif", 9)
        .write(&dir.path().join("vm/child.tdif"));
    let refusal = refused(open_chain(&dir.path().join("vm/child.tdif")));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Missing)
    );
    assert!(refusal.message.contains("gone.tdif"), "{}", refusal.message);
    let items: Vec<String> = refusal
        .items
        .iter()
        .map(|item| format!("{}: {}", item.name, item.value.clone().unwrap_or_default()))
        .collect();
    let vm = dir.path().join("vm");
    for expected in [
        "stored reference: disks/gone.tdif".to_owned(),
        format!(
            "tried: {}: not found",
            vm.join("disks").join("gone.tdif").display()
        ),
        format!("tried: {}: not found", vm.join("gone.tdif").display()),
        format!(
            "tried: {}: not found",
            dir.path().join("gone.tdif").display()
        ),
    ] {
        assert!(items.contains(&expected), "{expected} in {items:#?}");
    }
    // The diagnosis is titled so.
    let diagnosis = diagnosis_of(refusal);
    assert_eq!(diagnosis.title(), "Parent image missing");
    assert!(
        diagnosis
            .report()
            .contains("Blocked by: parent image missing")
    );
    // A disk opened without resolving its chain is refused the same way.
    let mut file = std::fs::File::open(dir.path().join("vm/child.tdif")).unwrap();
    let len = file.metadata().unwrap().len();
    let disk = TDIF
        .container()
        .open(&mut ContainerInput {
            image: &mut file,
            len,
            siblings: None,
        })
        .unwrap();
    let Err(DiskError::Refused(refused)) = DiskImage::from_disk(file, TDIF, disk, FILE_SYSTEMS)
    else {
        panic!("opened without its parent");
    };
    assert_eq!(
        refused.category,
        Category::ParentImage(ParentProblem::Missing)
    );
}

#[test]
fn a_parent_with_another_identity_is_refused_naming_both() {
    let dir = tempfile::tempdir().unwrap();
    Tdif::new(4096, 1024)
        .id(7)
        .write(&dir.path().join("base.tdif"));
    Tdif::new(4096, 1024)
        .parent("base.tdif", 8)
        .write(&dir.path().join("child.tdif"));
    let refusal = refused(open_chain(&dir.path().join("child.tdif")));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Changed)
    );
    assert!(
        refusal.message.contains(&hex(&[7; 16])) && refusal.message.contains(&hex(&[8; 16])),
        "{}",
        refusal.message
    );
    assert_eq!(
        diagnosis_of(refusal).title(),
        "Parent image changed after the snapshot"
    );
}

#[test]
fn loops_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    Tdif::new(4096, 1024)
        .parent("b.tdif", 0)
        .write(&dir.path().join("a.tdif"));
    Tdif::new(4096, 1024)
        .parent("a.tdif", 0)
        .write(&dir.path().join("b.tdif"));
    let refusal = refused(open_chain(&dir.path().join("a.tdif")));
    assert_eq!(refusal.category, Category::ParentImage(ParentProblem::Loop));
    // An image that names itself; and a link to it through a symbolic link.
    Tdif::new(4096, 1024)
        .parent("self.tdif", 0)
        .write(&dir.path().join("self.tdif"));
    let refusal = refused(open_chain(&dir.path().join("self.tdif")));
    assert_eq!(refusal.category, Category::ParentImage(ParentProblem::Loop));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("c.tdif", dir.path().join("alias.tdif")).unwrap();
        Tdif::new(4096, 1024)
            .parent("alias.tdif", 0)
            .write(&dir.path().join("c.tdif"));
        let refusal = refused(open_chain(&dir.path().join("c.tdif")));
        assert_eq!(refusal.category, Category::ParentImage(ParentProblem::Loop));
    }
}

/// A chain of `images` images `img0.tdif` (the top) to the last, which
/// holds the only block.
fn chain_of(dir: &Path, images: usize) {
    for index in 0..images {
        let mut image = Tdif::new(512, 512).id(u8::try_from(index % 250 + 1).unwrap());
        if index + 1 < images {
            image = image.parent(&format!("img{}.tdif", index + 1), 0);
        } else {
            image = image.block(0, b"bottom");
        }
        image.write(&dir.join(format!("img{index}.tdif")));
    }
}

#[test]
fn chains_are_at_most_sixty_four_images_deep() {
    let dir = tempfile::tempdir().unwrap();
    chain_of(dir.path(), MAX_CHAIN);
    let bytes = read_all(&dir.path().join("img0.tdif"));
    assert_eq!(&bytes[..6], b"bottom");
    assert_eq!(
        open_chain(&dir.path().join("img0.tdif"))
            .unwrap()
            .chain()
            .len(),
        MAX_CHAIN - 1
    );
    let deeper = tempfile::tempdir().unwrap();
    chain_of(deeper.path(), MAX_CHAIN + 1);
    let refusal = refused(open_chain(&deeper.path().join("img0.tdif")));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::TooLong)
    );
}

/// Resolves the chain of `path` on another thread: a parent that blocks
/// (a FIFO opened without a writer) fails the test instead of hanging it.
#[cfg(unix)]
fn open_chain_in_time(path: PathBuf) -> Result<Disk, DiskError> {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(open_chain(&path));
    });
    receive
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("resolving the chain blocked")
}

#[cfg(unix)]
#[test]
fn special_files_are_never_parents() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("fifo.tdif");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    Tdif::new(4096, 1024)
        .parent("fifo.tdif", 0)
        .write(&dir.path().join("child.tdif"));
    let refusal = refused(open_chain_in_time(dir.path().join("child.tdif")));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Missing)
    );
    let wanted = format!("{}: not a regular file", fifo.display());
    assert!(
        refusal
            .items
            .iter()
            .any(|item| item.value.as_deref() == Some(wanted.as_str())),
        "{:#?}",
        refusal.items
    );
    // A symbolic link to a device, and the device itself.
    std::os::unix::fs::symlink("/dev/zero", dir.path().join("zero.tdif")).unwrap();
    Tdif::new(4096, 1024)
        .parent("zero.tdif", 0)
        .hint(1)
        .write(&dir.path().join("zero-child.tdif"));
    let refusal = refused(open_chain_in_time(dir.path().join("zero-child.tdif")));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Missing)
    );
    Tdif::new(4096, 1024)
        .parent("/dev/zero", 0)
        .hint(1)
        .write(&dir.path().join("device-child.tdif"));
    let refusal = refused(open_chain_in_time(dir.path().join("device-child.tdif")));
    assert!(
        refusal
            .items
            .iter()
            .any(|item| item.value.as_deref() == Some("/dev/zero: not a regular file")),
        "{:#?}",
        refusal.items
    );
    // A folder is no parent either; nor a file that is no disk image.
    std::fs::create_dir(dir.path().join("folder.tdif")).unwrap();
    std::fs::write(dir.path().join("text.tdif"), b"hello").unwrap();
    for name in ["folder.tdif", "text.tdif"] {
        Tdif::new(4096, 1024)
            .parent(name, 0)
            .write(&dir.path().join("other.tdif"));
        let refusal = refused(open_chain(&dir.path().join("other.tdif")));
        assert_eq!(
            refusal.category,
            Category::ParentImage(ParentProblem::Missing)
        );
    }
}

#[test]
fn network_and_foreign_absolute_paths_count_by_their_name_only() {
    let link = ParentLink {
        paths: vec![
            "\\\\server\\share\\base.vhd".to_owned(),
            "//server/share/other.vhd".to_owned(),
            "D:\\VMs\\disk.vhd".to_owned(),
            "C:relative.vhd".to_owned(),
            "sub/../x.vhd".to_owned(),
        ],
        identities: Vec::new(),
        format: None,
    };
    let dir = Path::new("images").join("vm");
    let found = candidates(&link, &dir);
    let mut expected = vec![dir.join("sub").join("..").join("x.vhd")];
    if cfg!(windows) {
        expected.push(PathBuf::from("D:\\VMs\\disk.vhd"));
    }
    let names = [
        "base.vhd",
        "other.vhd",
        "disk.vhd",
        "C:relative.vhd",
        "x.vhd",
    ];
    for name in names.iter().filter(|name| !name.contains(':')) {
        expected.push(dir.join(name));
    }
    for name in names.iter().filter(|name| !name.contains(':')) {
        expected.push(Path::new("images").join(name));
    }
    assert_eq!(found, expected);
    // Nothing usable in these but the parent folder.
    let empty = ParentLink {
        paths: vec![String::new(), "a\0b".to_owned(), "..".to_owned()],
        identities: Vec::new(),
        format: None,
    };
    assert_eq!(
        candidates(&empty, Path::new("dir")),
        vec![Path::new("dir").join("..")]
    );
}

#[test]
fn images_inside_archives_get_no_parents() {
    let bytes = Tdif::new(4096, 1024).parent("base.tdif", 0).build();
    let disk = TDIF
        .container()
        .open(&mut ContainerInput {
            image: &mut Cursor::new(bytes.clone()),
            len: bytes.len() as u64,
            siblings: None,
        })
        .unwrap();
    let Err(DiskError::Refused(refusal)) =
        resolve(&disk, None, &TEST_CONTAINERS, &CancelToken::default())
    else {
        panic!("resolved");
    };
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Missing)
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

/// A parent image in memory.
#[derive(Debug)]
struct MemImage(Vec<u8>);

impl ParentImage for MemImage {
    fn open(&self) -> io::Result<Box<dyn ReadSeek + Send>> {
        Ok(Box::new(Cursor::new(self.0.clone())))
    }
}

/// `disk` with the raw disk `parent` as its parent.
fn with_raw_parent(disk: Disk, parent: Vec<u8>) -> Disk {
    let len = parent.len() as u64;
    disk.with_parent(ParentDisk {
        disk: Arc::new(Disk::raw(len)),
        image: Arc::new(MemImage(parent)),
        entry: Arc::new(ChainEntry {
            format: "Raw disk image",
            kind: "archive/disk",
            path: PathBuf::from("parent.img"),
            file_size: len,
            disk_size: len,
            identity: None,
        }),
    })
}

/// The `len` bytes of `image` that hold logical byte `offset` on, as `map`
/// places them (in one block).
fn image_bytes(map: &dyn BlockMap, image: &[u8], offset: u64, len: usize) -> Vec<u8> {
    let mut file = Mem::new(image.to_vec());
    let extent = map.extent(offset, &mut OneFile(&mut file)).unwrap();
    let Backing::Image {
        file: 0,
        offset: at,
    } = extent.backing
    else {
        panic!("not in the image: {extent:?}");
    };
    let at = usize::try_from(at).unwrap();
    image[at..at + len].to_vec()
}

#[test]
fn new_blocks_get_the_parent_bytes_before_a_write() {
    let parent = pattern(8 * 1024);
    let bytes = Tdif::new(8 * 1024, 1024)
        .parent("base.img", 0)
        .block(0, &filled(1024, 0x11))
        .build();
    let disk = TDIF
        .container()
        .open(&mut ContainerInput {
            image: &mut Cursor::new(bytes.clone()),
            len: bytes.len() as u64,
            siblings: None,
        })
        .unwrap();
    let disk = with_raw_parent(disk, parent.clone());
    let file = Mem::new(bytes.clone());
    let mut writer = DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &disk).unwrap();
    writer.seek(SeekFrom::Start(3 * 1024 + 100)).unwrap();
    writer.write_all(b"written").unwrap();
    writer.sync().unwrap();
    let after = file.contents();
    assert_eq!(after.len(), bytes.len() + 1024, "one block appended");
    let map = writer.snapshot().unwrap();
    let mut expected = parent[3 * 1024..4 * 1024].to_vec();
    expected[100..107].copy_from_slice(b"written");
    assert_eq!(image_bytes(&*map, &after, 3 * 1024, 1024), expected);
    // The disk reads the parent where the child has nothing, the child's
    // blocks elsewhere.
    let mut all = Vec::new();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer.read_to_end(&mut all).unwrap();
    let mut whole = parent.clone();
    whole[..1024].fill(0x11);
    whole[3 * 1024..4 * 1024].copy_from_slice(&expected);
    assert_eq!(all, whole);
    let mut again = Vec::new();
    disk.with_map(map)
        .reader(Cursor::new(after))
        .read_to_end(&mut again)
        .unwrap();
    assert_eq!(again, whole);
}

/// The disk of the QCOW2 fixture `name`, with a pattern disk as its parent.
fn qcow2_with_parent(name: &str) -> (Vec<u8>, Disk, Vec<u8>) {
    let bytes = super::super::test_fixtures::vdisk(name);
    let (image, _) = DiskImage::open(
        Cursor::new(bytes.clone()),
        bytes.len() as u64,
        super::super::qcow2::QCOW2,
    )
    .unwrap();
    let parent = pattern(usize::try_from(image.disk.size).unwrap());
    let disk = with_raw_parent(image.disk, parent.clone());
    (bytes, disk, parent)
}

fn be64(bytes: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// The cluster size, and the L2 entry and bitmap of logical `offset` (0
/// without an L2 table), of a QCOW2 image with `entry` bytes per L2 entry.
fn l2_entry(bytes: &[u8], offset: u64, entry: u64) -> (u64, u64, u64) {
    let cluster = 1_u64 << u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    let entries = cluster / entry;
    let l1 = usize::try_from(be64(bytes, 40)).unwrap();
    let slot = usize::try_from(offset / cluster / entries).unwrap();
    let l2 = be64(bytes, l1 + slot * 8) & 0x00FF_FFFF_FFFF_FE00;
    if l2 == 0 {
        return (cluster, 0, 0);
    }
    let at = usize::try_from(l2 + offset / cluster % entries * entry).unwrap();
    let bitmap = if entry == 16 { be64(bytes, at + 8) } else { 0 };
    (cluster, be64(bytes, at), bitmap)
}

#[test]
fn new_qcow2_clusters_get_the_parent_bytes_before_a_write() {
    let (bytes, disk, parent) = qcow2_with_parent("qcow2-v3.qcow2");
    // The last unallocated cluster.
    let cluster = l2_entry(&bytes, 0, 8).0;
    let offset = (0..disk.size / cluster)
        .rev()
        .map(|index| index * cluster)
        .find(|offset| l2_entry(&bytes, *offset, 8).1 == 0)
        .expect("an unallocated cluster");
    let file = Mem::new(bytes.clone());
    let mut writer = DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &disk).unwrap();
    writer.seek(SeekFrom::Start(offset + 10)).unwrap();
    writer.write_all(b"qcow2").unwrap();
    writer.sync().unwrap();
    let after = file.contents();
    let len = usize::try_from(cluster).unwrap();
    let start = usize::try_from(offset).unwrap();
    let mut expected = parent[start..start + len].to_vec();
    expected[10..15].copy_from_slice(b"qcow2");
    let map = writer.snapshot().unwrap();
    assert_eq!(image_bytes(&*map, &after, offset, len), expected);
    assert_eq!(qcow2_check::check(&after), qcow2_check::Check::default());
}

#[test]
fn unallocated_qcow2_subclusters_get_the_parent_bytes() {
    let (bytes, disk, parent) = qcow2_with_parent("qcow2-subclusters.qcow2");
    let cluster = l2_entry(&bytes, 0, 16).0;
    let sub = cluster / 32;
    // A cluster with allocated and unallocated subclusters.
    let (offset, entry, bitmap) = (0..disk.size / cluster)
        .find_map(|index| {
            let (_, entry, bitmap) = l2_entry(&bytes, index * cluster, 16);
            let allocated = bitmap & 0xFFFF_FFFF;
            (entry >> 63 == 1 && allocated != 0 && allocated != 0xFFFF_FFFF).then_some((
                index * cluster,
                entry,
                bitmap,
            ))
        })
        .expect("a partly allocated cluster");
    let host = usize::try_from(entry & 0x00FF_FFFF_FFFF_FE00).unwrap();
    let free = (0..32).find(|bit| bitmap >> bit & 1 == 0).unwrap();
    let file = Mem::new(bytes.clone());
    let mut writer = DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &disk).unwrap();
    writer
        .seek(SeekFrom::Start(offset + free * sub + 3))
        .unwrap();
    writer.write_all(b"sub").unwrap();
    writer.sync().unwrap();
    let after = file.contents();
    assert_eq!(l2_entry(&after, offset, 16).2, 0xFFFF_FFFF, "all allocated");
    let sub_len = usize::try_from(sub).unwrap();
    for bit in 0..32_u64 {
        let at = host + usize::try_from(bit * sub).unwrap();
        let logical = usize::try_from(offset + bit * sub).unwrap();
        let got = &after[at..at + sub_len];
        if bitmap >> bit & 1 == 1 {
            assert_eq!(got, &bytes[at..at + sub_len], "subcluster {bit} kept");
        } else if bitmap >> (32 + bit) & 1 == 1 {
            assert!(got.iter().all(|byte| *byte == 0), "subcluster {bit} zero");
        } else {
            let mut expected = parent[logical..logical + sub_len].to_vec();
            if bit == free {
                expected[3..6].copy_from_slice(b"sub");
            }
            assert_eq!(got, expected, "subcluster {bit} from the parent");
        }
    }
    assert_eq!(qcow2_check::check(&after), qcow2_check::Check::default());
}

#[test]
fn images_named_as_parents_are_found_before_they_are_written() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancelToken::default();
    Tdif::new(4096, 1024)
        .id(1)
        .write(&dir.path().join("base.tdif"));
    Tdif::new(4096, 1024)
        .id(5)
        .write(&dir.path().join("lonely.tdif"));
    // A child in a subfolder, and one whose link names another identity
    // (broken already: it does not count).
    std::fs::create_dir(dir.path().join("Snapshots")).unwrap();
    Tdif::new(4096, 1024)
        .id(2)
        .parent("../base.tdif", 1)
        .write(&dir.path().join("Snapshots/child.tdif"));
    Tdif::new(4096, 1024)
        .parent("lonely.tdif", 6)
        .write(&dir.path().join("stale.tdif"));
    let found = child_of(&dir.path().join("base.tdif"), &TEST_CONTAINERS, &cancel).unwrap();
    assert_eq!(found, Some(dir.path().join("Snapshots/child.tdif")));
    assert_eq!(
        child_of(
            &dir.path().join("Snapshots/child.tdif"),
            &TEST_CONTAINERS,
            &cancel
        )
        .unwrap(),
        None
    );
    assert_eq!(
        child_of(&dir.path().join("lonely.tdif"), &TEST_CONTAINERS, &cancel).unwrap(),
        None
    );
    let DiskError::Refused(refusal) = parent_refusal(&dir.path().join("Snapshots/child.tdif"))
    else {
        panic!("not a refusal");
    };
    assert_eq!(
        refusal.message,
        "This image is the parent of child.tdif; change the newest image of the chain instead"
    );
}

/// Identities of one kind are alternatives; every kind present is needed.
#[test]
fn identities_of_one_kind_are_alternatives() {
    let disk = |identities: Vec<Identity>| {
        let map = TdifMap {
            block: 512,
            base: 0,
            entries: Arc::from(Vec::new()),
            absent: Backing::Zero,
        };
        Disk::new(512, Arc::new(map)).with_identities(identities)
    };
    let link = |identities: Vec<Identity>| ParentLink {
        paths: Vec::new(),
        identities,
        format: None,
    };
    let guid = |value: &str| Identity::new("DataWriteGuid", value);
    let uuid = |value: &str| Identity::new("UUID", value);
    let two = link(vec![guid("a"), guid("b")]);
    assert!(identities_match(&two, &disk(vec![guid("a")])));
    assert!(identities_match(&two, &disk(vec![guid("b")])));
    assert!(!identities_match(&two, &disk(vec![guid("c")])));
    assert!(!identities_match(&two, &disk(Vec::new())));
    let mixed = link(vec![guid("a"), guid("b"), uuid("x")]);
    assert!(identities_match(&mixed, &disk(vec![guid("b"), uuid("x")])));
    assert!(!identities_match(&mixed, &disk(vec![guid("b")])));
    assert!(!identities_match(&mixed, &disk(vec![uuid("x")])));
    assert!(identities_match(&link(Vec::new()), &disk(Vec::new())));
}

/// The `tried` items of `refusal`, as text.
fn tried(refusal: &Refusal) -> Vec<String> {
    refusal
        .items
        .iter()
        .filter(|item| item.name == "tried")
        .filter_map(|item| item.value.clone())
        .collect()
}

/// A link without identities (a raw parent: nothing to verify) takes only
/// files named like disk images: a hostile image cannot name a key or any
/// other readable file as its parent (and have it copied into the image on a
/// write), not by an absolute path nor by one with `..`.
#[test]
fn parents_without_an_identity_must_be_named_like_disk_images() {
    let dir = tempfile::tempdir().unwrap();
    let images = dir.path().join("images");
    let secrets = dir.path().join("x");
    std::fs::create_dir(&images).unwrap();
    std::fs::create_dir(&secrets).unwrap();
    // Valid raw disk content: an MBR with a partition, and a pattern.
    let mut disk = pattern(8 * 1024);
    disk[510] = 0x55;
    disk[511] = 0xAA;
    for name in ["id_ed25519", "secret", "secret.txt"] {
        std::fs::write(secrets.join(name), &disk).unwrap();
    }
    std::fs::write(dir.path().join("base.raw"), &disk).unwrap();
    std::fs::write(images.join("base.img"), &disk).unwrap();
    let child = images.join("child.tdif");
    let refused_for = |stored: &str| {
        Tdif::new(8 * 1024, 1024)
            .parent(stored, 0)
            .hint(1)
            .write(&child);
        refused(open_chain(&child))
    };
    for (stored, path) in [
        (
            secrets.join("id_ed25519").display().to_string(),
            secrets.join("id_ed25519"),
        ),
        (
            "../x/secret".to_owned(),
            images.join("..").join("x").join("secret"),
        ),
        (
            secrets.join("secret.txt").display().to_string(),
            secrets.join("secret.txt"),
        ),
    ] {
        let refusal = refused_for(&stored);
        assert_eq!(
            refusal.category,
            Category::ParentImage(ParentProblem::Missing)
        );
        let wanted = format!("{}: {NAME_RULE}", path.display());
        assert!(
            tried(&refusal).contains(&wanted),
            "{wanted} in {:#?}",
            refusal.items
        );
    }
    // Disk image names are taken: by name, absolute, and with `..`.
    for stored in [
        "base.img".to_owned(),
        images.join("base.img").display().to_string(),
        "../base.raw".to_owned(),
    ] {
        Tdif::new(8 * 1024, 1024)
            .parent(&stored, 0)
            .hint(1)
            .write(&child);
        assert_eq!(read_all(&child), disk, "{stored}");
    }
    // A link with an identity keeps the usual rules (the identity is
    // checked): a test image without a disk image name is found.
    Tdif::new(4096, 1024)
        .id(3)
        .write(&secrets.join("named-oddly"));
    Tdif::new(4096, 1024)
        .parent("../x/named-oddly", 3)
        .write(&child);
    assert_eq!(open_chain(&child).unwrap().chain().len(), 1);
}
