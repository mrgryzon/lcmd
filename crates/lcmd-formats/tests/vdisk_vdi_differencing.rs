//! VDI snapshots (differencing images) and undo images through `ArchiveVfs`:
//! a `VirtualBox` machine folder (`VM/VM.vbox`, `VM/VM.vdi` made by qemu-img
//! from `qcow2-mbr.img`, `VM/Snapshots/{uuid}.vdi`) with two snapshots shows
//! the newest state, takes changes in its newest image only, and the older
//! images refuse changes; an undo image opens through its parent; a
//! snapshot of an encrypted base asks for the password once and takes
//! changes encrypted with its base's key, while the base refuses them. The
//! children
//! are built by `support/vdisk_builder.rs`: no tool in the dev container
//! writes them.
//!
//! Set `LCMD_KEEP_IMAGES=DIR` to keep the machine folder and the flattened
//! disk of the newest snapshot (`vdi-chain-flat.img`, to check its partition
//! at 1 MiB with `fsck.fat -n`).

#[path = "support/fixtures.rs"]
mod fixtures;
#[path = "support/vdisk_builder.rs"]
mod vdisk_builder;

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::vdisk;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::secret::Password;
use lcmd_vfs::{CancelToken, Entry, Location, Vfs, WriteOpts};
use vdisk_builder::{
    VDI_DIFFERENCING, VDI_UNDO, VDI_UUID_CREATE, VboxMedium, uuid_text, vbox_add_child, vbox_file,
    vdi_child, vdi_uuid,
};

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

/// The logical bytes of the VDI at `path`, through its chain.
fn flat(path: &Path) -> Vec<u8> {
    let bytes = fs::read(path).unwrap();
    let mut cursor = std::io::Cursor::new(&bytes);
    let siblings = vdisk::Siblings::of(path);
    let disk = vdisk::open_disk_with(
        &mut cursor,
        bytes.len() as u64,
        vdisk::ContainerKind::VDI,
        siblings.as_ref(),
    )
    .unwrap();
    let chain = vdisk::parent::resolve(
        &disk,
        Some(path),
        vdisk::CONTAINERS,
        &CancelToken::default(),
    )
    .unwrap();
    let disk = vdisk::parent::assemble(disk, chain);
    let mut out = Vec::new();
    disk.reader(std::io::Cursor::new(&bytes))
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// A snapshot's file name as `VirtualBox` names it.
fn snapshot_name(uuid: &[u8; 16]) -> String {
    format!("{{{}}}.vdi", uuid_text(uuid))
}

/// Takes a snapshot of the image at `parent` (a differencing image with the
/// UUID `uuid`, as `VirtualBox` makes one: no blocks of its own) at `child`.
fn snapshot(parent: &Path, child: &Path, uuid: [u8; 16], image_type: u32) {
    let current = flat(parent);
    let built = vdi_child(
        &current,
        1 << 20,
        image_type,
        &fs::read(parent).unwrap(),
        uuid,
        &[],
        &[],
    );
    fs::write(child, built.bytes).unwrap();
}

/// The machine file of `VM/` with the base and `snapshots` (each the child
/// of the one before).
fn register(vm: &Path, snapshots: &[[u8; 16]]) {
    let base = fs::read(vm.join("VM.vdi")).unwrap();
    let mut media = vec![VboxMedium {
        uuid: vdi_uuid(&base, VDI_UUID_CREATE),
        location: "VM.vdi".to_owned(),
        ..VboxMedium::default()
    }];
    for (index, uuid) in snapshots.iter().enumerate() {
        media.push(VboxMedium {
            uuid: *uuid,
            location: format!("Snapshots/{}", snapshot_name(uuid)),
            parent: Some(index),
            ..VboxMedium::default()
        });
    }
    fs::write(vm.join("VM.vbox"), vbox_file(&media)).unwrap();
}

fn fat_folder(vfs: &dyn Vfs, image: &Path) -> String {
    list(vfs, &at(image, ""))
        .unwrap()
        .into_iter()
        .find(|name| name.contains("FAT"))
        .unwrap()
}

#[test]
fn a_machine_folder_with_two_snapshots_shows_and_changes_the_newest_state() {
    let dir = tempfile::tempdir().unwrap();
    let vm = dir.path().join("VM");
    fs::create_dir_all(vm.join("Snapshots")).unwrap();
    let base = vm.join("VM.vdi");
    fs::write(&base, fixtures::vdisk("qcow2-mbr.vdi")).unwrap();
    let vfs = ArchiveVfs::default();
    let folder = fat_folder(&vfs, &base);
    let base_files = list(&vfs, &at(&base, &folder)).unwrap();
    assert_eq!(base_files, ["Docs", "README.TXT"]);
    // The first snapshot, then a change in the running machine.
    let one: PathBuf = vm.join("Snapshots").join(snapshot_name(&[0x51; 16]));
    snapshot(&base, &one, [0x51; 16], VDI_DIFFERENCING);
    register(&vm, &[[0x51; 16]]);
    let first = pattern(150_000, 1);
    store(
        &ArchiveVfs::default(),
        &at(&one, &format!("{folder}/one.bin")),
        &first,
    )
    .unwrap();
    // The second snapshot, then another change.
    let two: PathBuf = vm.join("Snapshots").join(snapshot_name(&[0x52; 16]));
    snapshot(&one, &two, [0x52; 16], VDI_DIFFERENCING);
    register(&vm, &[[0x51; 16], [0x52; 16]]);
    let parents = (fs::read(&base).unwrap(), fs::read(&one).unwrap());
    let before = fs::metadata(&two).unwrap().len();
    let vfs = ArchiveVfs::default();
    let second = pattern(300_000, 2);
    store(&vfs, &at(&two, &format!("{folder}/two.bin")), &second).unwrap();
    vfs.create_dir(&at(&two, &format!("{folder}/Docs/more")))
        .unwrap();
    // The newest image shows the newest state.
    let vfs = ArchiveVfs::default();
    assert_eq!(
        list(&vfs, &at(&two, &folder)).unwrap(),
        ["Docs", "README.TXT", "one.bin", "two.bin"]
    );
    assert_eq!(read(&vfs, &at(&two, &format!("{folder}/one.bin"))), first);
    assert_eq!(read(&vfs, &at(&two, &format!("{folder}/two.bin"))), second);
    assert_eq!(
        read(&vfs, &at(&two, &format!("{folder}/README.TXT"))),
        read(&vfs, &at(&base, &format!("{folder}/README.TXT")))
    );
    assert_eq!(
        read(&vfs, &at(&two, &format!("{folder}/Docs/Numbers.txt"))),
        read(&vfs, &at(&base, &format!("{folder}/Docs/Numbers.txt")))
    );
    assert!(
        list(&vfs, &at(&two, &format!("{folder}/Docs")))
            .unwrap()
            .contains(&"more".to_owned())
    );
    // Only the newest image changed; the older ones show their own state.
    assert!(
        fs::metadata(&two).unwrap().len() > before,
        "the newest grew"
    );
    assert_eq!(
        (fs::read(&base).unwrap(), fs::read(&one).unwrap()),
        parents,
        "the parents are unchanged"
    );
    assert_eq!(
        list(&vfs, &at(&one, &folder)).unwrap(),
        ["Docs", "README.TXT", "one.bin"]
    );
    assert_eq!(list(&vfs, &at(&base, &folder)).unwrap(), base_files);
    // The older images refuse changes: writing them would break their child.
    // (The writer of the first snapshot, kept open by this process since
    // one.bin was written, is not opened again: its refusal is checked
    // where a new writer checks it.)
    let error = store(&vfs, &at(&base, &format!("{folder}/new.txt")), b"new").unwrap_err();
    assert!(
        error.contains(&format!("parent of {}", snapshot_name(&[0x51; 16]))),
        "{error}"
    );
    assert_eq!(
        vdisk::parent::child_of(&one, vdisk::CONTAINERS, &CancelToken::default()).unwrap(),
        Some(two.clone())
    );
    assert_eq!(
        (fs::read(&base).unwrap(), fs::read(&one).unwrap()),
        parents,
        "the parents are still unchanged"
    );
    if let Some(keep) = std::env::var_os("LCMD_KEEP_IMAGES") {
        let keep = Path::new(&keep);
        fs::create_dir_all(keep.join("VM/Snapshots")).unwrap();
        for path in [&base, &one, &two, &vm.join("VM.vbox")] {
            let relative = path.strip_prefix(dir.path()).unwrap();
            fs::copy(path, keep.join(relative)).unwrap();
        }
        fs::write(keep.join("vdi-chain-flat.img"), flat(&two)).unwrap();
    }
}

#[test]
fn an_undo_image_opens_through_its_parent() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("disk.vdi");
    fs::write(&base, fixtures::vdisk("qcow2-mbr.vdi")).unwrap();
    // No machine file: the parent is found by its UUID.
    let undo = dir.path().join("undo.vdi");
    snapshot(&base, &undo, [0x77; 16], VDI_UNDO);
    let vfs = ArchiveVfs::default();
    let folder = fat_folder(&vfs, &undo);
    assert_eq!(
        list(&vfs, &at(&undo, &folder)).unwrap(),
        ["Docs", "README.TXT"]
    );
    store(&vfs, &at(&undo, &format!("{folder}/new.txt")), b"undo").unwrap();
    let vfs = ArchiveVfs::default();
    assert_eq!(
        read(&vfs, &at(&undo, &format!("{folder}/new.txt"))),
        b"undo"
    );
    assert_eq!(
        list(&vfs, &at(&base, &folder)).unwrap(),
        ["Docs", "README.TXT"]
    );
    // Without its parent it says which one it needs.
    fs::remove_file(&base).unwrap();
    let error = list(&ArchiveVfs::default(), &at(&undo, "")).unwrap_err();
    assert!(
        error.contains("The parent image with UUID") && error.contains("was not found"),
        "{error}"
    );
}

#[test]
fn a_snapshot_of_an_encrypted_image_asks_for_the_password_once() {
    let dir = tempfile::tempdir().unwrap();
    let vm = dir.path().join("VM");
    fs::create_dir_all(vm.join("Snapshots")).unwrap();
    // The encrypted base (password `secret`) and its machine file, with a
    // snapshot that has no blocks of its own yet (its parent's data reads
    // through it).
    let base_bytes = fixtures::vdisk("vdi-xts256.vdi");
    fs::write(vm.join("vdi-xts256.vdi"), &base_bytes).unwrap();
    let uuid = [0x61; 16];
    let name = snapshot_name(&uuid);
    let child = vdi_child(
        &vec![0; 2 << 20],
        1 << 20,
        VDI_DIFFERENCING,
        &base_bytes,
        uuid,
        &[],
        &[],
    );
    let snapshot = vm.join("Snapshots").join(&name);
    fs::write(&snapshot, child.bytes).unwrap();
    let vbox = String::from_utf8(fixtures::vdisk("vdi-crypt.vbox")).unwrap();
    let vbox = vbox_add_child(
        &vbox,
        &vdi_uuid(&base_bytes, VDI_UUID_CREATE),
        &uuid,
        &format!("Snapshots/{name}"),
    );
    fs::write(vm.join("vdi-crypt.vbox"), vbox).unwrap();
    let vfs = ArchiveVfs::default();
    let image = Location::local(&snapshot);
    // The snapshot asks (with its base's key store), once.
    let error = vfs
        .read_dir(&at(&snapshot, ""), &CancelToken::default(), &mut |_| {})
        .unwrap_err();
    let problem = error
        .password()
        .unwrap_or_else(|| panic!("not a password question: {error}"));
    assert_eq!(
        (problem.archive.clone(), problem.wrong),
        (image.clone(), false)
    );
    vfs.check_password(&image, &Password::new("secret"), &CancelToken::default())
        .unwrap();
    let folder = "secret – FAT12 – 1008 KiB";
    assert_eq!(
        list(&vfs, &at(&snapshot, folder)).unwrap(),
        ["Docs", "README.TXT"]
    );
    assert_eq!(
        read(&vfs, &at(&snapshot, &format!("{folder}/README.TXT"))),
        b"hello from an encrypted VDI\n"
    );
    // The base was never asked for.
    assert!(!vfs.has_password(&Location::local(vm.join("vdi-xts256.vdi"))));

    // The snapshot takes changes: its new blocks hold the base's bytes and
    // the change, encrypted with the base's key; the base stays as it was.
    let data = pattern(70_000, 5);
    store(&vfs, &at(&snapshot, &format!("{folder}/NEW.BIN")), &data).unwrap();
    assert_eq!(fs::read(vm.join("vdi-xts256.vdi")).unwrap(), base_bytes);
    let written = fs::read(&snapshot).unwrap();
    let piece = &data[4096..4096 + 64];
    assert!(
        !written.windows(piece.len()).any(|window| window == piece),
        "written in plain"
    );
    let again = ArchiveVfs::default();
    again
        .check_password(&image, &Password::new("secret"), &CancelToken::default())
        .unwrap();
    assert_eq!(
        list(&again, &at(&snapshot, folder)).unwrap(),
        ["Docs", "NEW.BIN", "README.TXT"]
    );
    assert_eq!(
        read(&again, &at(&snapshot, &format!("{folder}/NEW.BIN"))),
        data
    );
    assert_eq!(
        read(&again, &at(&snapshot, &format!("{folder}/README.TXT"))),
        b"hello from an encrypted VDI\n"
    );
    // The encrypted base is the snapshot's parent: it refuses changes, as
    // every parent does, once unlocked too.
    let base = vm.join("vdi-xts256.vdi");
    again
        .check_password(
            &Location::local(&base),
            &Password::new("secret"),
            &CancelToken::default(),
        )
        .unwrap();
    assert!(store(&again, &at(&base, &format!("{folder}/NEW.BIN")), b"no").is_err());
    assert!(
        again
            .create_dir(&at(&base, &format!("{folder}/New")))
            .is_err()
    );
    assert_eq!(fs::read(&base).unwrap(), base_bytes);
}
