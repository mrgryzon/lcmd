//! Differencing VHDX images through `ArchiveVfs`: a two-level chain over a
//! dynamic VHDX made by qemu-img (`gpt-fat-dynamic.vhdx`, FAT12) lists and
//! reads the files of the newest image, takes changes that land in the
//! newest image only, and the parents refuse changes. The children are
//! built by `support/vhdx_vmdk_builder.rs`: no tool in the dev container
//! writes them.
//!
//! Set `LCMD_KEEP_IMAGES=DIR` to keep the changed chain and its flattened
//! disk (`vhdx-chain-flat.img`, to check its partition at 1 MiB with
//! `fsck.fat -n`).

#[path = "support/fixtures.rs"]
mod fixtures;
#[path = "support/vhdx_vmdk_builder.rs"]
mod vhdx_vmdk_builder;

use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::vdisk;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::{CancelToken, Entry, Location, Vfs, WriteOpts};
use vhdx_vmdk_builder::{VhdxParent, vhdx_differencing};

fn at(container: &Path, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(Location::local(container)),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &dyn Vfs, location: &Location) -> Result<Vec<String>, String> {
    let mut entries: Vec<Entry> = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        entries.extend(chunk);
    })
    .map_err(|error| error.to_string())?;
    let mut names: Vec<String> = entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

fn read(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut data = Vec::new();
    vfs.open_read(location)
        .unwrap_or_else(|error| panic!("{location}: {error}"))
        .read_to_end(&mut data)
        .unwrap();
    data
}

fn store(vfs: &dyn Vfs, location: &Location, data: &[u8]) -> Result<(), String> {
    let mut writer = vfs
        .open_write(location, WriteOpts)
        .map_err(|error| error.to_string())?;
    writer.write_all(data).map_err(|error| error.to_string())?;
    writer.flush().map_err(|error| error.to_string())
}

fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from((i * 31 + seed) % 251).unwrap())
        .collect()
}

/// `base.vhdx` (the fixture), `mid.vhdx` over it and `top.vhdx` over that
/// (naming it by a volume path), the children with copies of some sectors
/// of the base (its partition's boot sector and FATs), in `dir`.
fn chain(dir: &Path) {
    let base = fixtures::vdisk("gpt-fat-dynamic.vhdx");
    let disk = flat(&base, None);
    let size = disk.len() as u64;
    let copy = |at: usize, count: usize| (at, disk[at..at + count * 512].to_vec());
    let mid = vhdx_differencing(
        size,
        1 << 20,
        [0x22; 16],
        &VhdxParent::of(&base, "base.vhdx"),
        &[copy(1 << 20, 4), copy((1 << 20) + 0x1_0000, 2)],
        &[],
    );
    let mut parent = VhdxParent::of(&mid.built.bytes, "mid.vhdx");
    parent.entries.retain(|(key, _)| key == "parent_linkage");
    parent.entries.push((
        "volume_path".into(),
        "\\\\?\\Volume{26a21bda-a627-11d7-9931-806e6f6e6963}\\VMs\\mid.vhdx".into(),
    ));
    let top = vhdx_differencing(
        size,
        1 << 20,
        [0x33; 16],
        &parent,
        &[copy((1 << 20) + 512, 6)],
        &[],
    );
    fs::write(dir.join("base.vhdx"), &base).unwrap();
    fs::write(dir.join("mid.vhdx"), &mid.built.bytes).unwrap();
    fs::write(dir.join("top.vhdx"), &top.built.bytes).unwrap();
}

/// The logical bytes of the VHDX `bytes` (at `path`, with its chain).
fn flat(bytes: &[u8], path: Option<&Path>) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(bytes);
    let disk =
        vdisk::open_disk(&mut cursor, bytes.len() as u64, vdisk::ContainerKind::VHDX).unwrap();
    let chain =
        vdisk::parent::resolve(&disk, path, vdisk::CONTAINERS, &CancelToken::default()).unwrap();
    let disk = vdisk::parent::assemble(disk, chain);
    let mut out = Vec::new();
    disk.reader(std::io::Cursor::new(bytes))
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn fat_folder(vfs: &dyn Vfs, image: &Path) -> String {
    list(vfs, &at(image, ""))
        .unwrap()
        .into_iter()
        .find(|name| name.contains("FAT"))
        .unwrap()
}

#[test]
fn a_chain_of_differencing_vhdx_images_reads_and_takes_changes_in_its_newest_image() {
    let dir = tempfile::tempdir().unwrap();
    chain(dir.path());
    let base = dir.path().join("base.vhdx");
    let mid = dir.path().join("mid.vhdx");
    let top = dir.path().join("top.vhdx");
    let vfs = ArchiveVfs::default();
    let folder = fat_folder(&vfs, &base);
    // The newest image shows the base's files.
    assert_eq!(fat_folder(&vfs, &top), folder);
    let readme = read(&vfs, &at(&base, &format!("{folder}/README.TXT")));
    assert_eq!(
        read(&vfs, &at(&top, &format!("{folder}/README.TXT"))),
        readme
    );
    assert_eq!(
        list(&vfs, &at(&top, &folder)).unwrap(),
        list(&vfs, &at(&base, &folder)).unwrap()
    );
    let parents = (fs::read(&base).unwrap(), fs::read(&mid).unwrap());
    let before = fs::metadata(&top).unwrap().len();
    // Changes land in the newest image.
    // Past block 1 (1 MiB to 2 MiB), which the top holds in part.
    let big = pattern(1_100_000, 5);
    store(&vfs, &at(&top, &format!("{folder}/big.bin")), &big).unwrap();
    vfs.create_dir(&at(&top, &format!("{folder}/Docs/more")))
        .unwrap();
    let vfs = ArchiveVfs::default();
    assert_eq!(read(&vfs, &at(&top, &format!("{folder}/big.bin"))), big);
    assert!(
        list(&vfs, &at(&top, &format!("{folder}/Docs")))
            .unwrap()
            .contains(&"more".to_owned())
    );
    assert!(fs::metadata(&top).unwrap().len() > before, "the top grew");
    assert_eq!(
        (fs::read(&base).unwrap(), fs::read(&mid).unwrap()),
        parents,
        "the parents are unchanged"
    );
    assert!(
        !list(&vfs, &at(&mid, &folder))
            .unwrap()
            .contains(&"big.bin".to_owned())
    );
    // The parents refuse changes: writing them would break their child.
    for (parent, child) in [(&mid, "top.vhdx"), (&base, "mid.vhdx")] {
        let error = store(&vfs, &at(parent, &format!("{folder}/new.txt")), b"new").unwrap_err();
        assert!(error.contains(&format!("parent of {child}")), "{error}");
    }
    assert_eq!(
        (fs::read(&base).unwrap(), fs::read(&mid).unwrap()),
        parents,
        "the parents are still unchanged"
    );
    if let Some(keep) = std::env::var_os("LCMD_KEEP_IMAGES") {
        let keep = Path::new(&keep);
        fs::create_dir_all(keep).unwrap();
        for name in ["base.vhdx", "mid.vhdx", "top.vhdx"] {
            fs::copy(dir.path().join(name), keep.join(name)).unwrap();
        }
        let flattened = flat(&fs::read(&top).unwrap(), Some(&top));
        fs::write(keep.join("vhdx-chain-flat.img"), flattened).unwrap();
    }
}

#[test]
fn a_differencing_vhdx_without_its_parent_says_which_paths_were_tried() {
    let dir = tempfile::tempdir().unwrap();
    chain(dir.path());
    fs::remove_file(dir.path().join("base.vhdx")).unwrap();
    let error = list(
        &ArchiveVfs::default(),
        &at(&dir.path().join("top.vhdx"), ""),
    )
    .unwrap_err();
    assert!(
        error.contains("The parent image base.vhdx of this differencing image was not found"),
        "{error}"
    );
}
