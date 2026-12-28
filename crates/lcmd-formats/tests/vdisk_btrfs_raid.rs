//! Btrfs file systems on several devices (`fixtures/vdisk/btrfs-raid*` and
//! `btrfs-mkfs-raid*`, see its README): images of the devices copied
//! together into one folder open like one folder, through any of them, for
//! every RAID profile lcmd reads (RAID0, RAID1, RAID10, RAID1C3, RAID1C4,
//! RAID5, RAID6), and every file reads back as the source tree
//! (`btrfs-raid.sha256`). Mirrored copies, and for RAID5 and RAID6 the
//! rebuild from parity, stand in for missing devices and for copies whose
//! checksum fails; files on a missing device fail naming it, and a file
//! system missing more devices than its parity covers is refused naming
//! them; two devices partitions of one disk list the file system once. Device images are
//! matched by their superblocks and found only among the regular files of
//! the folder: copies of one device refuse the volume, links to the same file
//! count once, symbolic links and stale devices are left out.

#[path = "support/fixtures.rs"]
mod fixtures;
#[path = "support/vhdx_vmdk_builder.rs"]
mod vhdx_vmdk_builder;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::vdisk::Category;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::{CancelToken, Entry, Location, Vfs, VfsError};

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn entries(vfs: &dyn Vfs, location: &Location) -> Result<Vec<Entry>, VfsError> {
    let mut all: Vec<Entry> = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })?;
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

fn names(vfs: &dyn Vfs, location: &Location) -> Result<Vec<String>, VfsError> {
    Ok(entries(vfs, location)?
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect())
}

fn read(vfs: &dyn Vfs, location: &Location) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    vfs.open_read(location)
        .map_err(|error| std::io::Error::other(error.to_string()))?
        .read_to_end(&mut out)?;
    Ok(out)
}

/// Writes the fixture `name` as `dir/name`.
fn write(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, fixtures::vdisk(name)).unwrap();
    path
}

/// Writes the `count` device images `prefix-1.img`... into `dir`; returns
/// their paths.
fn set(dir: &Path, prefix: &str, count: usize) -> Vec<PathBuf> {
    (1..=count)
        .map(|devid| write(dir, &format!("{prefix}-{devid}.img")))
        .collect()
}

/// The SHA-256 of every file of the source tree (`btrfs-raid.sha256`).
fn sums() -> Vec<(String, String)> {
    let text = fs::read_to_string(fixtures::path("vdisk", "btrfs-raid.sha256")).unwrap();
    text.lines()
        .map(|line| {
            let (sum, name) = line.split_once("  ").unwrap();
            (name.to_owned(), sum.to_owned())
        })
        .collect()
}

fn sha256(bytes: &[u8]) -> String {
    use std::fmt::Write;
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Checks the file system at `folder` of `container` against the source
/// tree.
fn check_tree(vfs: &ArchiveVfs, container: &Location, folder: &str) {
    let path = |inner: &str| {
        if folder.is_empty() {
            inner.to_owned()
        } else {
            format!("{folder}/{inner}")
        }
    };
    assert_eq!(
        names(vfs, &at(container, folder)).unwrap(),
        ["inline.txt", "nested", "readme.txt"],
        "{container:?}"
    );
    for (name, sum) in sums() {
        let data = read(vfs, &at(container, &path(&name)))
            .unwrap_or_else(|error| panic!("{container:?} {name}: {error}"));
        assert_eq!(sha256(&data), sum, "{container:?} {name}");
    }
    assert_eq!(
        read(vfs, &at(container, &path("readme.txt"))).unwrap(),
        b"hello from a Btrfs RAID\n"
    );
}

/// Where `needle` first lies in `bytes`.
fn find(bytes: &[u8], needle: &[u8]) -> usize {
    bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("the needle")
}

#[test]
fn every_raid_profile_reads_through_every_device() {
    let vfs = ArchiveVfs::default();
    for (prefix, count) in [
        ("btrfs-raid1", 2),
        ("btrfs-raid0", 2),
        ("btrfs-raid10", 4),
        ("btrfs-raid1c3", 3),
        ("btrfs-raid1c4", 4),
        ("btrfs-raid5", 3),
        ("btrfs-raid6", 4),
    ] {
        let dir = tempfile::tempdir().unwrap();
        for path in set(dir.path(), prefix, count) {
            check_tree(&vfs, &Location::local(&path), "");
        }
    }
}

#[test]
fn a_file_system_made_by_mkfs_on_four_devices_opens() {
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = (1..=4)
        .map(|devid| write(dir.path(), &format!("btrfs-mkfs-raid10-{devid}.qcow2")))
        .collect();
    let vfs = ArchiveVfs::default();
    for path in &paths {
        assert_eq!(
            names(&vfs, &at(&Location::local(path), "")).unwrap(),
            Vec::<String>::new()
        );
    }
}

/// The device sets of `count` devices without `gone` of them: every
/// combination.
fn without(count: usize, gone: usize) -> Vec<Vec<usize>> {
    let mut all: Vec<Vec<usize>> = vec![Vec::new()];
    for _ in 0..gone {
        all = all
            .into_iter()
            .flat_map(|set| {
                let from = set.last().map_or(1, |last| last + 1);
                (from..=count).map(move |devid| {
                    let mut more = set.clone();
                    more.push(devid);
                    more
                })
            })
            .collect();
    }
    all
}

#[test]
fn parity_profiles_rebuild_missing_devices() {
    let vfs = ArchiveVfs::default();
    // RAID5 without any one device, RAID6 without any one or two.
    for (prefix, count, most) in [("btrfs-raid5", 3, 1), ("btrfs-raid6", 4, 2)] {
        for gone in 1..=most {
            for missing in without(count, gone) {
                let dir = tempfile::tempdir().unwrap();
                let paths = set(dir.path(), prefix, count);
                for &devid in &missing {
                    fs::remove_file(&paths[devid - 1]).unwrap();
                }
                let kept = (1..=count).find(|devid| !missing.contains(devid)).unwrap();
                check_tree(&vfs, &Location::local(&paths[kept - 1]), "");
            }
        }
    }
}

#[test]
fn parity_profiles_made_by_mkfs_open_without_devices() {
    // btrfs-progs's own parity: RAID5 on 4 devices, RAID6 on 5.
    let vfs = ArchiveVfs::default();
    for (prefix, count, most) in [("btrfs-mkfs-raid5", 4, 1), ("btrfs-mkfs-raid6", 5, 2)] {
        for gone in 0..=most {
            for missing in without(count, gone) {
                let dir = tempfile::tempdir().unwrap();
                let paths: Vec<PathBuf> = (1..=count)
                    .filter(|devid| !missing.contains(devid))
                    .map(|devid| write(dir.path(), &format!("{prefix}-{devid}.qcow2")))
                    .collect();
                assert_eq!(
                    names(&vfs, &at(&Location::local(&paths[0]), "")).unwrap(),
                    Vec::<String>::new(),
                    "{prefix} without {missing:?}"
                );
            }
        }
    }
}

#[test]
fn parity_profiles_missing_too_many_devices_are_refused_naming_them() {
    for (prefix, count, missing) in [
        ("btrfs-raid5", 3, vec![1, 2]),
        ("btrfs-raid5", 3, vec![2, 3]),
        ("btrfs-raid6", 4, vec![1, 2, 3]),
        ("btrfs-raid6", 4, vec![2, 3, 4]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let paths = set(dir.path(), prefix, count);
        for &devid in &missing {
            fs::remove_file(&paths[devid - 1]).unwrap();
        }
        let kept = (1..=count).find(|devid| !missing.contains(devid)).unwrap();
        let vfs = ArchiveVfs::default();
        let container = Location::local(&paths[kept - 1]);
        let list = missing
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        // The folders' tree blocks need a missing device, or they all lie on
        // the device left and the data does not.
        if let Err(error) = names(&vfs, &at(&container, "")) {
            let text = error.to_string();
            assert!(
                text.contains(&format!(
                    "devices {list} of this Btrfs file system are missing"
                )),
                "{prefix} without {missing:?}: {text}"
            );
            assert_eq!(error.diagnosis().unwrap().category, Category::Incomplete);
        } else {
            let error = read(&vfs, &at(&container, "nested/stripes.txt")).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!(
                    "The data of stripes.txt needs devices {list} of the Btrfs file system, which are missing"
                ),
                "{prefix} without {missing:?}"
            );
        }
    }
}

#[test]
fn damaged_parity_stripes_are_rebuilt() {
    let first = b"000001 .....";
    let inline = b"line 0001 of a small file";
    for (prefix, count) in [("btrfs-raid5", 3), ("btrfs-raid6", 4)] {
        let dir = tempfile::tempdir().unwrap();
        let paths = set(dir.path(), prefix, count);
        // The data unit with the first line of stripes.txt fails its data
        // checksum; the leaf with inline.txt (and its folder) its tree block
        // checksum. Each lies on one device of the set.
        let mut damaged = Vec::new();
        for needle in [&first[..], &inline[..]] {
            for path in &paths {
                let mut bytes = fs::read(path).unwrap();
                if let Some(place) = bytes.windows(needle.len()).position(|w| w == needle) {
                    bytes[place] ^= 0x55;
                    fs::write(path, &bytes).unwrap();
                    damaged.push((path.clone(), place));
                    break;
                }
            }
        }
        assert_eq!(damaged.len(), 2, "{prefix}");
        let vfs = ArchiveVfs::default();
        check_tree(&vfs, &Location::local(&paths[0]), "");
        if prefix == "btrfs-raid6" {
            // RAID6 rebuilds a unit whose P is damaged too, from Q, and one
            // whose Q is damaged from P; not one whose row has another
            // damaged data unit (both rebuilds use it).
            let unit = 0x1_0000;
            let (data_path, place) = &damaged[0];
            let row = place / unit * unit;
            // The row's other units lie on the other devices at the same
            // offset (every chunk has a stripe on each device, allocated in
            // the same order): spoil each in turn.
            let others: Vec<&PathBuf> = paths.iter().filter(|path| *path != data_path).collect();
            let mut rebuilt = 0;
            for spoiled in &others {
                let copy = tempfile::tempdir().unwrap();
                let copies: Vec<PathBuf> = paths
                    .iter()
                    .map(|path| {
                        let to = copy.path().join(path.file_name().unwrap());
                        fs::copy(path, &to).unwrap();
                        to
                    })
                    .collect();
                let target = copy.path().join(spoiled.file_name().unwrap());
                let mut bytes = fs::read(&target).unwrap();
                for byte in &mut bytes[row..row + unit] {
                    *byte ^= 0xFF;
                }
                fs::write(&target, &bytes).unwrap();
                let vfs = ArchiveVfs::default();
                let data = read(&vfs, &at_path(&copies[0], "nested/stripes.txt"));
                if data.is_ok_and(|data| sha256(&data) == sums()[2].1) {
                    rebuilt += 1;
                }
            }
            // P and Q.
            assert_eq!(rebuilt, 2, "{prefix}");
        }
    }
}

fn at_path(path: &Path, inner: &str) -> Location {
    at(&Location::local(path), inner)
}

#[test]
fn mirrored_profiles_read_without_a_device() {
    let vfs = ArchiveVfs::default();
    for (prefix, count, gone) in [
        ("btrfs-raid1", 2, vec![2]),
        ("btrfs-raid1", 2, vec![1]),
        ("btrfs-raid1c3", 3, vec![1, 3]),
        ("btrfs-raid1c4", 4, vec![2, 3, 4]),
        ("btrfs-raid10", 4, vec![2, 3]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let paths = set(dir.path(), prefix, count);
        for &devid in &gone {
            fs::remove_file(&paths[devid - 1]).unwrap();
        }
        let kept = (1..=count).find(|devid| !gone.contains(devid)).unwrap();
        check_tree(&vfs, &Location::local(&paths[kept - 1]), "");
    }
    // Alone in an archive, without its folder.
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "btrfs-raid1-1.img");
    let tar_path = dir.path().join("images.tar");
    let mut tar = tar::Builder::new(fs::File::create(&tar_path).unwrap());
    tar.append_path_with_name(&path, "device.img").unwrap();
    tar.finish().unwrap();
    drop(tar);
    check_tree(&vfs, &at(&Location::local(&tar_path), "device.img"), "");
}

#[test]
fn files_on_a_missing_device_fail_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    let paths = set(dir.path(), "btrfs-raid0", 2);
    fs::remove_file(&paths[1]).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&paths[0]);
    // The metadata is mirrored: the listing and the inline files are fine.
    assert_eq!(
        names(&vfs, &at(&container, "")).unwrap(),
        ["inline.txt", "nested", "readme.txt"]
    );
    let inline = read(&vfs, &at(&container, "inline.txt")).unwrap();
    assert!(inline.starts_with(b"line 0001 of a small file"));
    // The striped data is not.
    let error = read(&vfs, &at(&container, "nested/stripes.txt")).unwrap_err();
    assert_eq!(
        error.to_string(),
        "The data of stripes.txt lies on device 2 of the Btrfs file system, which is missing"
    );
}

#[test]
fn folders_on_missing_devices_refuse_the_volume_naming_them() {
    let dir = tempfile::tempdir().unwrap();
    let paths = set(dir.path(), "btrfs-raid10", 4);
    fs::remove_file(&paths[0]).unwrap();
    fs::remove_file(&paths[1]).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&paths[2]);
    // The tree blocks lie in the first stripe unit of the metadata chunk,
    // on devices 1 and 2.
    let error = names(&vfs, &at(&container, "")).unwrap_err();
    let text = error.to_string();
    assert!(text.contains("devices 1, 2"), "{text}");
    assert_eq!(error.diagnosis().unwrap().category, Category::Incomplete);
}

#[test]
fn a_damaged_copy_falls_back_to_another() {
    let dir = tempfile::tempdir().unwrap();
    let paths = set(dir.path(), "btrfs-raid1", 2);
    let first = b"000001 .....";
    let mut damaged = fs::read(&paths[0]).unwrap();
    let place = find(&damaged, first);
    damaged[place] ^= 0x55;
    fs::write(&paths[0], &damaged).unwrap();
    let vfs = ArchiveVfs::default();
    check_tree(&vfs, &Location::local(&paths[0]), "");
    check_tree(&vfs, &Location::local(&paths[1]), "");
    // Both copies damaged: the checksum mismatch is reported.
    let mut other = fs::read(&paths[1]).unwrap();
    let place = find(&other, first);
    other[place] ^= 0x55;
    fs::write(&paths[1], &other).unwrap();
    let error = read(&vfs, &at(&Location::local(&paths[0]), "nested/stripes.txt")).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(
        error.to_string(),
        "The data of stripes.txt is damaged (checksum mismatch at 0)"
    );
}

#[test]
fn two_partitions_of_one_disk_list_the_file_system_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "btrfs-raid1-gpt.img");
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let folders = names(&vfs, &at(&container, "")).unwrap();
    assert_eq!(folders.len(), 2, "{folders:?}");
    // Partition 2 holds device 1.
    let primary = folders
        .iter()
        .find(|name| name.starts_with("first"))
        .unwrap();
    let other = folders
        .iter()
        .find(|name| name.starts_with("second"))
        .unwrap();
    check_tree(&vfs, &container, primary);
    let error = names(&vfs, &at(&container, other)).unwrap_err();
    let text = error.to_string();
    assert!(
        text.ends_with(&format!(": Part of Btrfs RAID, see {primary}")),
        "{text}"
    );
}

#[test]
fn another_copy_of_a_device_refuses_the_volume() {
    let dir = tempfile::tempdir().unwrap();
    let paths = set(dir.path(), "btrfs-raid0", 2);
    fs::copy(&paths[1], dir.path().join("copy.img")).unwrap();
    let vfs = ArchiveVfs::default();
    let error = names(&vfs, &at(&Location::local(&paths[0]), "")).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("device 2 of this Btrfs file system is in two places"),
        "{error}"
    );
    assert_eq!(error.diagnosis().unwrap().category, Category::Damaged);
}

#[cfg(unix)]
#[test]
fn links_count_once_and_symbolic_links_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let paths = set(dir.path(), "btrfs-raid0", 2);
    // A hard link of each image is the same file, not a second device.
    fs::hard_link(&paths[0], dir.path().join("a-link-of-1.img")).unwrap();
    fs::hard_link(&paths[1], dir.path().join("a-link-of-2.img")).unwrap();
    let vfs = ArchiveVfs::default();
    check_tree(&vfs, &Location::local(&paths[0]), "");
    // A symbolic link does not stand in for a device, nor does a folder or
    // a FIFO.
    let away = tempfile::tempdir().unwrap();
    let moved = away.path().join("btrfs-raid0-2.img");
    fs::rename(&paths[1], &moved).unwrap();
    fs::remove_file(dir.path().join("a-link-of-2.img")).unwrap();
    std::os::unix::fs::symlink(&moved, &paths[1]).unwrap();
    fs::create_dir(dir.path().join("folder.img")).unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(dir.path().join("pipe.img"))
        .status();
    assert!(status.is_ok_and(|status| status.success()));
    // A new VFS: the first one keeps the disk it opened.
    let vfs = ArchiveVfs::default();
    let error = read(&vfs, &at(&Location::local(&paths[0]), "nested/stripes.txt")).unwrap_err();
    assert!(error.to_string().contains("device 2"), "{error}");
}

#[test]
fn stale_devices_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let paths = set(dir.path(), "btrfs-raid0", 2);
    // Device 2 from an older generation.
    let mut stale = fs::read(&paths[1]).unwrap();
    let superblock = 0x1_0000;
    let generation = u64::from_le_bytes(
        stale[superblock + 0x48..superblock + 0x50]
            .try_into()
            .unwrap(),
    );
    stale[superblock + 0x48..superblock + 0x50].copy_from_slice(&(generation - 1).to_le_bytes());
    let crc = vhdx_vmdk_builder::crc32c(&stale[superblock + 0x20..superblock + 0x1000]);
    stale[superblock..superblock + 4].copy_from_slice(&crc.to_le_bytes());
    fs::write(&paths[1], &stale).unwrap();
    let vfs = ArchiveVfs::default();
    let error = read(&vfs, &at(&Location::local(&paths[0]), "nested/stripes.txt")).unwrap_err();
    assert!(error.to_string().contains("device 2"), "{error}");
}

#[test]
fn btrfs_on_several_devices_stays_read_only() {
    for (prefix, count) in [("btrfs-raid1", 2), ("btrfs-raid5", 3), ("btrfs-raid6", 4)] {
        let dir = tempfile::tempdir().unwrap();
        let paths = set(dir.path(), prefix, count);
        let vfs = ArchiveVfs::default();
        let info = vfs.info(&at(&Location::local(&paths[0]), ""));
        assert!(info.read_only.is_some(), "{prefix}: {info:?}");
    }
}

#[test]
fn one_device_in_two_partitions_refuses_the_volume() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = fixtures::vdisk("btrfs-raid1-gpt.img");
    // Partition 1 (device 2) claims to be device 1 as well.
    let superblock = find(&bytes, b"_BHRfS_M") - 0x40;
    let devid = superblock + 0xC9;
    assert_eq!(
        u64::from_le_bytes(bytes[devid..devid + 8].try_into().unwrap()),
        2
    );
    bytes[devid..devid + 8].copy_from_slice(&1_u64.to_le_bytes());
    let crc = vhdx_vmdk_builder::crc32c(&bytes[superblock + 0x20..superblock + 0x1000]);
    bytes[superblock..superblock + 4].copy_from_slice(&crc.to_le_bytes());
    let path = dir.path().join("disk.img");
    fs::write(&path, bytes).unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let folders = names(&vfs, &at(&container, "")).unwrap();
    let errors: Vec<VfsError> = folders
        .iter()
        .filter_map(|folder| names(&vfs, &at(&container, folder)).err())
        .collect();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("device 1 of this Btrfs file system is in two places")),
        "{errors:?}"
    );
}
