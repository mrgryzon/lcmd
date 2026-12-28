//! LVM2 volume groups (`fixtures/vdisk/lvm-*`, see its README) browsed
//! through `ArchiveVfs`: a partition holding a physical volume lists the
//! group's logical volumes, each a folder whose file system is read when it
//! is entered; striped volumes read across their PVs; refused volumes say
//! why; a LUKS partition holding a PV (Ubuntu's encrypted LVM) opens after
//! one password; a LUKS volume inside a logical volume asks for its own; and
//! Unpack extracts the logical volumes' files. FAT and exFAT on linear and
//! striped logical volumes take changes (copy, rename, delete) through the
//! segment map, never changing a byte of the image outside the volume's
//! extents; the group's folder and logical volumes inside LUKS stay
//! read-only.
//!
//! Set `LCMD_KEEP_IMAGES=DIR` to keep the changed images (`<name>.img`) and
//! their logical volumes (the bytes read through the segment map,
//! `<name>.lv`) in `DIR`, to check them with `fsck.fat -n` or
//! `fsck.exfat -n` (and to compare with the volume extracted with `dd`).
#![allow(clippy::cast_possible_truncation)]

#[path = "support/fixtures.rs"]
mod fixtures;

use std::io::{Cursor, Read, Write};
use std::path::Path;

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::exfat::write::ExFatWriter;
use lcmd_formats::archive::fat::write::FatWriter;
use lcmd_formats::archive::keys;
use lcmd_formats::archive::vdisk::{Category, ContainerKind, DiskImage, Layer, RegionMap};
use lcmd_formats::archive::{exfat, fat};
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::property::PropertyValue;
use lcmd_vfs::secret::Password;
use lcmd_vfs::{CancelToken, Location, ReadOnlyReason, Vfs, VfsCaps, VfsError, WriteOpts};

const PV: &str = "Partition 2 – LVM2 (vg0)";
const ROOT: &str = "Partition 2 – LVM2 (vg0)/root – ext4 – 1 MiB";
const DATA: &str = "Partition 2 – LVM2 (vg0)/data – FAT12 – 512 KiB";
const POOL: &str = "Partition 2 – LVM2 (vg0)/pool – thin-pool – 64 KiB";

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn names(vfs: &dyn Vfs, location: &Location) -> Result<Vec<String>, VfsError> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })?;
    let mut names: Vec<String> = all
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut out = Vec::new();
    vfs.open_read(location)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> Location {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    Location::Local(path)
}

fn password_problem<T: std::fmt::Debug>(result: Result<T, VfsError>) -> (Location, bool) {
    let error = result.unwrap_err();
    let problem = error
        .password()
        .unwrap_or_else(|| panic!("not a password error: {error}"));
    (problem.archive.clone(), problem.wrong)
}

fn check(vfs: &ArchiveVfs, location: &Location, password: &str) -> Result<(), VfsError> {
    vfs.check_password(location, &Password::new(password), &CancelToken::default())
}

#[test]
fn logical_volumes_are_folders_of_their_physical_volume() {
    let dir = tempfile::tempdir().unwrap();
    let image = write(dir.path(), "disk.img", &fixtures::vdisk("lvm-gpt.img"));
    let vfs = ArchiveVfs::default();
    assert_eq!(
        names(&vfs, &at(&image, "")).unwrap(),
        ["Partition 1 – FAT12 – 512 KiB", PV]
    );
    let mut entries = Vec::new();
    vfs.read_dir(&at(&image, PV), &CancelToken::default(), &mut |chunk| {
        entries.extend(chunk);
    })
    .unwrap();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let listed: Vec<String> = entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        listed,
        [
            "data – FAT12 – 512 KiB",
            "pool – thin-pool – 64 KiB",
            "root – ext4 – 1 MiB"
        ]
    );
    assert_eq!(
        entries[2].property(keys::FILE_SYSTEM),
        Some(PropertyValue::Text("ext4".into()))
    );
    assert_eq!(
        entries[2].property(keys::PARTITION_SIZE),
        Some(PropertyValue::Size(1 << 20))
    );
    assert_eq!(
        names(&vfs, &at(&image, ROOT)).unwrap(),
        ["Docs", "README.TXT", "lost+found"]
    );
    assert_eq!(
        read_all(&vfs, &at(&image, &format!("{ROOT}/README.TXT"))),
        b"hello from LVM\n"
    );
    assert_eq!(
        read_all(&vfs, &at(&image, &format!("{ROOT}/Docs/notes.txt"))),
        b"a note on a logical volume\n"
    );
    assert_eq!(
        read_all(&vfs, &at(&image, &format!("{DATA}/DATA.TXT"))),
        b"data on a logical volume in two segments\n"
    );
    // The group's folder cannot be changed (no new, renamed or deleted
    // logical volumes); the files of a FAT logical volume can.
    let info = vfs.info(&at(&image, PV));
    assert_eq!(
        info.read_only,
        Some(ReadOnlyReason::Image(
            "Logical volumes cannot be created, renamed or deleted here; open a logical volume to see the files in it"
        ))
    );
    assert!(vfs.create_dir(&at(&image, &format!("{PV}/new"))).is_err());
    assert!(
        vfs.rename(&at(&image, DATA), &at(&image, &format!("{PV}/renamed")))
            .is_err()
    );
    assert!(vfs.remove(&at(&image, DATA), true).is_err());
    let info = vfs.info(&at(&image, DATA));
    assert_eq!(info.read_only, None);
    assert!(info.caps.contains(VfsCaps::WRITE | VfsCaps::CREATE_DIR));
    // ext4 cannot be written.
    let info = vfs.info(&at(&image, ROOT));
    assert_eq!(
        info.read_only,
        Some(ReadOnlyReason::Image(
            "This file system cannot be changed yet"
        ))
    );
    // The FAT partition next to it still can be changed.
    let info = vfs.info(&at(&image, "Partition 1 – FAT12 – 512 KiB"));
    assert_eq!(info.read_only, None);
}

#[test]
fn thin_pools_say_they_hold_no_files() {
    let dir = tempfile::tempdir().unwrap();
    let image = write(dir.path(), "disk.img", &fixtures::vdisk("lvm-gpt.img"));
    let vfs = ArchiveVfs::default();
    let error = names(&vfs, &at(&image, POOL)).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("this logical volume is a thin pool: it holds thin volumes"),
        "{error}"
    );
    let diagnosis = error.diagnosis().expect("a diagnosis");
    assert_eq!(diagnosis.category, Category::NoFiles);
    assert_eq!(diagnosis.items[0].value.as_deref(), Some("thin-pool"));
}

#[test]
fn striped_logical_volumes_read_across_their_physical_volumes() {
    let dir = tempfile::tempdir().unwrap();
    let image = write(
        dir.path(),
        "striped.img",
        &fixtures::vdisk("lvm-striped.img"),
    );
    let vfs = ArchiveVfs::default();
    assert_eq!(
        names(&vfs, &at(&image, "")).unwrap(),
        ["Partition 1 – LVM2 (vg1)", "Partition 2 – LVM2 (vg1)"]
    );
    let numbers: Vec<u8> = (1..=20_000_u32)
        .flat_map(|n| format!("{n}\n").into_bytes())
        .collect();
    // Both PVs list the group.
    for pv in ["Partition 1 – LVM2 (vg1)", "Partition 2 – LVM2 (vg1)"] {
        assert_eq!(
            names(&vfs, &at(&image, pv)).unwrap(),
            ["spanned – FAT12 – 512 KiB", "stripes – FAT12 – 1 MiB"]
        );
        let stripes = format!("{pv}/stripes – FAT12 – 1 MiB");
        assert_eq!(
            read_all(&vfs, &at(&image, &format!("{stripes}/NUMBERS.TXT"))),
            numbers
        );
        let spanned = format!("{pv}/spanned – FAT12 – 512 KiB/SPANNED.TXT");
        assert_eq!(
            read_all(&vfs, &at(&image, &spanned)),
            b"one segment on each physical volume\n"
        );
    }
}

#[test]
fn a_group_missing_a_physical_volume_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = fixtures::vdisk("lvm-striped.img");
    // The second PV's label is gone.
    bytes[2_162_688 + 512..2_162_688 + 1024].fill(0);
    let image = write(dir.path(), "half.img", &bytes);
    let vfs = ArchiveVfs::default();
    let folders = names(&vfs, &at(&image, "")).unwrap();
    assert_eq!(folders[0], "Partition 1 – LVM2 (vg1)");
    // The group is listed; its volumes need the missing PV.
    let volumes = names(&vfs, &at(&image, &folders[0])).unwrap();
    assert_eq!(volumes.len(), 2);
    let error = names(&vfs, &at(&image, &format!("{}/{}", folders[0], volumes[0]))).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("1 physical volume of the LVM2 volume group vg1 is not in this image"),
        "{error}"
    );
    let diagnosis = error.diagnosis().expect("a diagnosis");
    assert_eq!(diagnosis.category, Category::Incomplete);
    assert_eq!(diagnosis.items.len(), 1);
    assert_eq!(diagnosis.items[0].name, "missing PV");
}

#[test]
fn ubuntu_encrypted_lvm_opens_after_one_password() {
    let dir = tempfile::tempdir().unwrap();
    let image = write(dir.path(), "ubuntu.img", &fixtures::vdisk("lvm-luks.img"));
    let vfs = ArchiveVfs::default();
    let folders = names(&vfs, &at(&image, "")).unwrap();
    assert_eq!(folders, ["Partition 1 – LUKS2 – 592 KiB"]);
    let luks = at(&image, &folders[0]);
    assert_eq!(password_problem(names(&vfs, &luks)), (luks.clone(), false));
    assert_eq!(
        password_problem(check(&vfs, &luks, "wrong")),
        (luks.clone(), true)
    );
    check(&vfs, &luks, "secret").unwrap();
    assert_eq!(names(&vfs, &luks).unwrap(), ["ubuntu-lv – ext4 – 64 KiB"]);
    let lv = format!("{}/ubuntu-lv – ext4 – 64 KiB", folders[0]);
    assert_eq!(
        names(&vfs, &at(&image, &lv)).unwrap(),
        ["Docs", "README.TXT", "lost+found"]
    );
    let readme = at(&image, &format!("{lv}/README.TXT"));
    assert_eq!(read_all(&vfs, &readme), b"hello from LUKS and LVM\n");
    assert_eq!(
        read_all(&vfs, &at(&image, &format!("{lv}/Docs/notes.txt"))),
        b"one password opens both\n"
    );
    assert!(vfs.is_encrypted_member(&readme));
    // Logical volumes inside LUKS stay read-only.
    assert!(vfs.info(&at(&image, &lv)).read_only.is_some());
    assert!(vfs.create_dir(&at(&image, &format!("{lv}/new"))).is_err());
    // Forgetting the password locks it again.
    vfs.forget_passwords();
    assert_eq!(password_problem(names(&vfs, &luks)), (luks.clone(), false));
}

#[test]
fn a_luks_volume_inside_a_logical_volume_asks_for_its_password() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = fixtures::vdisk("lvm-gpt.img");
    // The `root` LV (1 MiB, linear, from extent 0 of the PV: 64 KiB into
    // partition 2) holds a LUKS2 volume instead of ext4.
    let luks = fixtures::vdisk("luks2-pbkdf2.img");
    let start = 1_572_864 + 65_536;
    bytes[start..start + (1 << 20)].fill(0);
    bytes[start..start + luks.len()].copy_from_slice(&luks);
    let image = write(dir.path(), "disk.img", &bytes);
    let vfs = ArchiveVfs::default();
    let lv_name = "root – encrypted (LUKS2) – 1 MiB";
    assert!(
        names(&vfs, &at(&image, PV))
            .unwrap()
            .contains(&lv_name.to_owned())
    );
    let lv = at(&image, &format!("{PV}/{lv_name}"));
    assert_eq!(password_problem(names(&vfs, &lv)), (lv.clone(), false));
    check(&vfs, &lv, "secret").unwrap();
    assert_eq!(names(&vfs, &lv).unwrap(), ["Docs", "README.TXT"]);
    assert_eq!(
        read_all(&vfs, &at(&image, &format!("{PV}/{lv_name}/README.TXT"))),
        b"hello from LUKS\n"
    );
}

#[test]
fn image_summaries_name_the_volume_group() {
    use lcmd_formats::archive::summary::{ImageSummary, SummaryInput, summarize};
    let bytes = fixtures::vdisk("lvm-gpt.img");
    let cancel = CancelToken::default();
    let input = SummaryInput {
        name: "disk.img",
        path: None,
        cancel: &cancel,
        max_contents: 10,
    };
    let Some(ImageSummary::Disk(summary)) = summarize(
        &mut std::io::Cursor::new(&bytes),
        bytes.len() as u64,
        &input,
    )
    .unwrap() else {
        panic!("no disk image");
    };
    assert_eq!(summary.volumes.len(), 2);
    assert_eq!(summary.volumes[1].file_system, "LVM2 (vg0)");
    assert_eq!(summary.volumes[1].unreadable, None);
}

fn store(vfs: &dyn Vfs, location: &Location, data: &[u8]) {
    let mut writer = vfs
        .open_write(location, WriteOpts)
        .unwrap_or_else(|error| panic!("{location}: {error}"));
    writer.write_all(data).unwrap();
    writer.flush().unwrap();
}

fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + seed) % 251) as u8).collect()
}

/// The logical volume `name` of the raw disk `bytes`: its map, and its
/// bytes read through it.
fn logical_volume(bytes: &[u8], name: &str) -> (RegionMap, Vec<u8>) {
    let (image, _) =
        DiskImage::open(Cursor::new(bytes), bytes.len() as u64, ContainerKind::RAW).unwrap();
    let volume = image
        .volumes
        .iter()
        .filter_map(|volume| volume.group.as_ref())
        .flat_map(|group| group.volumes.iter())
        .find(|volume| volume.folder.starts_with(&format!("{name} – ")))
        .unwrap_or_else(|| panic!("no logical volume {name}"));
    let [Layer::Logical(map)] = volume.layers.as_slice() else {
        panic!("{name} is not a logical volume on the disk");
    };
    let mut data = Vec::new();
    volume
        .reader(image.disk.reader(Cursor::new(bytes)))
        .read_to_end(&mut data)
        .unwrap();
    ((**map).clone(), data)
}

/// Every byte of `after` outside the extents of `map` is the byte of
/// `before`: writes never leave the logical volume.
fn assert_unchanged_outside(before: &[u8], after: &[u8], map: &RegionMap, label: &str) {
    let mut extents: Vec<(usize, usize)> = map
        .pieces
        .iter()
        .flat_map(|piece| {
            let area = piece.len / piece.stripes.len() as u64;
            piece
                .stripes
                .iter()
                .map(move |start| (*start as usize, (start + area) as usize))
        })
        .collect();
    extents.sort_unstable();
    assert_eq!(before.len(), after.len(), "{label}");
    let mut at = 0;
    for (start, end) in extents {
        assert!(
            before[at..start] == after[at..start],
            "{label}: bytes between {at} and {start} changed"
        );
        at = at.max(end);
    }
    assert!(
        before[at..] == after[at..],
        "{label}: bytes after {at} changed"
    );
}

/// Keeps the changed image `image` (as `<name>.img`) and the bytes of its
/// logical volume (`<name>.lv`) in `$LCMD_KEEP_IMAGES` for checks with real
/// tools.
fn keep(name: &str, image: &Path, volume: &[u8]) {
    if let Some(dir) = std::env::var_os("LCMD_KEEP_IMAGES") {
        let dir = Path::new(&dir);
        std::fs::create_dir_all(dir).unwrap();
        std::fs::copy(image, dir.join(format!("{name}.img"))).unwrap();
        std::fs::write(dir.join(format!("{name}.lv")), volume).unwrap();
    }
}

/// Creates a folder, copies a file into it and next to it, renames one and
/// deletes another (and a folder of files) in the logical volume folder
/// `folder` of `image`; the image's bytes outside the logical volume `lv`
/// do not change. Returns the volume's bytes.
fn change_logical_volume(
    image: &Location,
    path: &Path,
    folder: &str,
    lv: &str,
    existing: &str,
) -> Vec<u8> {
    let before = std::fs::read(path).unwrap();
    let vfs = ArchiveVfs::default();
    let inside = |name: &str| at(image, &format!("{folder}/{name}"));
    let listed = names(&vfs, &at(image, folder)).unwrap();
    assert!(listed.contains(&existing.to_owned()), "{listed:?}");
    vfs.create_dir(&inside("New folder")).unwrap();
    let big = pattern(150_000, lv.len());
    store(&vfs, &inside("New folder/data with a long name.bin"), &big);
    store(&vfs, &inside("SMALL.TXT"), b"small");
    vfs.create_dir(&inside("Doomed")).unwrap();
    store(&vfs, &inside("Doomed/one.txt"), b"one");
    vfs.rename(&inside(existing), &inside("Renamed.txt"))
        .unwrap();
    vfs.rename(&inside("SMALL.TXT"), &inside("New folder/small.txt"))
        .unwrap();
    vfs.remove(&inside("Doomed"), true).unwrap();
    let mut expected: Vec<String> = listed
        .into_iter()
        .filter(|name| name != existing)
        .chain(["New folder".to_owned(), "Renamed.txt".to_owned()])
        .collect();
    expected.sort();
    for vfs in [vfs.clone(), ArchiveVfs::default()] {
        assert_eq!(names(&vfs, &at(image, folder)).unwrap(), expected, "{lv}");
        assert_eq!(
            names(&vfs, &inside("New folder")).unwrap(),
            ["data with a long name.bin", "small.txt"]
        );
        assert_eq!(
            read_all(&vfs, &inside("New folder/data with a long name.bin")),
            big
        );
        assert_eq!(read_all(&vfs, &inside("New folder/small.txt")), b"small");
    }
    let after = std::fs::read(path).unwrap();
    let (map, volume) = logical_volume(&after, lv);
    assert_unchanged_outside(&before, &after, &map, lv);
    volume
}

/// FAT on a linear logical volume of two segments, a striped one and one
/// spanning both PVs takes changes; the FAT volume stays consistent.
#[test]
fn fat_on_linear_and_striped_logical_volumes_takes_changes() {
    for (fixture, pv, lv, folder, existing) in [
        (
            "lvm-gpt.img",
            PV,
            "data",
            "data – FAT12 – 512 KiB",
            "DATA.TXT",
        ),
        (
            "lvm-striped.img",
            "Partition 1 – LVM2 (vg1)",
            "stripes",
            "stripes – FAT12 – 1 MiB",
            "README.TXT",
        ),
        (
            "lvm-striped.img",
            "Partition 2 – LVM2 (vg1)",
            "spanned",
            "spanned – FAT12 – 512 KiB",
            "SPANNED.TXT",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let image = write(dir.path(), fixture, &fixtures::vdisk(fixture));
        let path = dir.path().join(fixture);
        let volume = change_logical_volume(&image, &path, &format!("{pv}/{folder}"), lv, existing);
        let cancel = CancelToken::default();
        let len = volume.len() as u64;
        let mut writer = FatWriter::open(
            Cursor::new(volume.clone()),
            fat::Region::whole(len),
            false,
            fat::Limits::default(),
            &cancel,
        )
        .unwrap_or_else(|error| panic!("{lv}: {error}"));
        assert_eq!(writer.check(&cancel).unwrap().lost, 0, "{lv}");
        keep(&format!("{fixture}-{lv}"), &path, &volume);
    }
}

/// exFAT on a striped logical volume takes changes; the volume stays
/// consistent.
#[test]
fn exfat_on_a_striped_logical_volume_takes_changes() {
    let dir = tempfile::tempdir().unwrap();
    let image = write(dir.path(), "exfat.img", &fixtures::vdisk("lvm-exfat.img"));
    let vfs = ArchiveVfs::default();
    let pv = "Partition 1 – LVM2 (vg2)";
    assert_eq!(
        names(&vfs, &at(&image, pv)).unwrap(),
        ["exfat – exFAT – 1 MiB"]
    );
    let folder = format!("{pv}/exfat – exFAT – 1 MiB");
    store(
        &vfs,
        &at(&image, &format!("{folder}/README.TXT")),
        b"exFAT on LVM\n",
    );
    let volume = change_logical_volume(
        &image,
        &dir.path().join("exfat.img"),
        &folder,
        "exfat",
        "README.TXT",
    );
    let cancel = CancelToken::default();
    let len = volume.len() as u64;
    let mut writer = ExFatWriter::open(
        Cursor::new(volume.clone()),
        exfat::Region::whole(len),
        exfat::Limits::default(),
        &cancel,
    )
    .unwrap();
    assert_eq!(writer.check(&cancel).unwrap().lost, 0);
    keep("lvm-exfat-exfat", &dir.path().join("exfat.img"), &volume);
}
