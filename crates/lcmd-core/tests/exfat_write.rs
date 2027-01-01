//! Writing into exFAT volumes of disk images through `ArchiveVfs` and the
//! jobs: bare exFAT volume images (an SD card dump made by mkfs.exfat), and
//! exFAT partitions of raw GPT and MBR disks, fixed and dynamic VHDs, VDI,
//! VHDX and sparse VMDK images and a QCOW2 image (each also made by qemu-img),
//! and `TexFAT` volumes (two FATs and bitmaps, from the test builder). The volume
//! stays a consistent exFAT volume (the exFAT writer's own check: every cluster
//! in the bitmap held by exactly one owner; on `TexFAT` volumes, for each copy),
//! QCOW2 images stay consistent (`support/qcow2_check.rs`, like `qemu-img
//! check`), and exFAT volumes that cannot be changed say why.
//!
//! Set `LCMD_KEEP_IMAGES=DIR` to keep the changed images in `DIR` (to check
//! them with `fsck.exfat -n`, after `qemu-img convert -O raw` for QCOW2, VHD,
//! VDI, VHDX and VMDK).
#![allow(clippy::cast_possible_truncation)]

#[path = "../../lcmd-formats/tests/support/exfat_builder.rs"]
mod exfat_builder;
#[path = "../../lcmd-formats/tests/support/fat_builder.rs"]
mod fat_builder;
#[path = "../../lcmd-formats/tests/support/fixtures.rs"]
mod fixtures;
#[path = "../../lcmd-formats/tests/support/qcow2_check.rs"]
mod qcow2_check;
#[path = "../../lcmd-formats/tests/support/vdisk_builder.rs"]
mod vdisk_builder;
#[path = "../../lcmd-formats/tests/support/vhdx_vmdk_builder.rs"]
mod vhdx_vmdk_builder;

use std::fs;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use exfat_builder::ExFatBuilder;
use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::vfs::archive::exfat::write::ExFatWriter;
use lcmd_core::vfs::archive::exfat::{Limits, Region};
use lcmd_core::vfs::archive::vdisk::{self, DiskImage};
use lcmd_core::{
    Answer, BasicPlatform, CancelToken, Copy, Delete, Entry, JobEvent, JobManager, JobQuestion,
    JobState, Location, Move, Operation, Outcome, ReadOnlyReason, Vfs, VfsCaps, VfsRegistry,
    WriteOpts,
};

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &dyn Vfs, location: &Location) -> Vec<String> {
    let mut entries: Vec<Entry> = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        entries.extend(chunk);
    })
    .unwrap_or_else(|error| panic!("{location}: {error}"));
    let mut names: Vec<String> = entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn read(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut data = Vec::new();
    vfs.open_read(location)
        .unwrap_or_else(|error| panic!("{location}: {error}"))
        .read_to_end(&mut data)
        .unwrap();
    data
}

fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + seed) % 251) as u8).collect()
}

fn store(vfs: &dyn Vfs, location: &Location, data: &[u8]) {
    let mut writer = vfs
        .open_write(location, WriteOpts)
        .unwrap_or_else(|error| panic!("{location}: {error}"));
    writer.write_all(data).unwrap();
    writer.flush().unwrap();
}

/// A disk image file in a temporary folder.
struct Image {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Image {
    fn bytes(name: &str, bytes: &[u8]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        Self { _dir: dir, path }
    }

    fn fixture(name: &str) -> Self {
        Self::bytes(name, &fixtures::vdisk(name))
    }

    fn container(&self) -> Location {
        Location::local(&self.path)
    }

    fn at(&self, inner: &str) -> Location {
        at(&self.container(), inner)
    }

    /// The folder of the exFAT partition ("" for a bare volume).
    fn exfat_folder(&self, vfs: &dyn Vfs) -> String {
        let image = fs::read(&self.path).unwrap();
        if image[3..11] == *b"EXFAT   " {
            return String::new();
        }
        list(vfs, &self.at(""))
            .into_iter()
            .find(|name| name.contains("exFAT"))
            .unwrap_or_else(|| panic!("{}: no exFAT partition", self.path.display()))
    }

    fn is_qcow2(&self) -> bool {
        fs::read(&self.path).unwrap().starts_with(b"QFI\xfb")
    }

    /// The image is a consistent QCOW2 image without leaks (when it is one),
    /// and every exFAT volume on it is safe to change and loses no cluster.
    /// Returns the number of exFAT volumes.
    fn assert_consistent(&self, label: &str) -> usize {
        let bytes = fs::read(&self.path).unwrap();
        if self.is_qcow2() {
            let check = qcow2_check::check(&bytes);
            assert_eq!(check, qcow2_check::Check::default(), "{label}");
        }
        let kind = vdisk::probe_file(&self.path).unwrap();
        let len = bytes.len() as u64;
        let (image, mut disk) = DiskImage::open(Cursor::new(bytes), len, kind).unwrap();
        let mut checked = 0;
        for volume in image.volumes {
            if volume.file_system.name() != Some("exFAT") {
                continue;
            }
            assert!(
                volume.region.len <= 64 << 20,
                "{label}: test volumes are small"
            );
            let mut bytes = vec![0; volume.region.len as usize];
            disk.seek(SeekFrom::Start(volume.region.offset)).unwrap();
            disk.read_exact(&mut bytes).unwrap();
            // TexFAT: each FAT and bitmap, read as the active one (the
            // `ActiveFat` bit is outside the boot checksum).
            let copies = if bytes[110] == 2 { 2 } else { 1 };
            for copy in 0..copies {
                let mut bytes = bytes.clone();
                if copies == 2 {
                    bytes[106] = (bytes[106] & !1) | copy;
                }
                let cancel = CancelToken::default();
                let mut writer = ExFatWriter::open(
                    Cursor::new(bytes),
                    Region::whole(volume.region.len),
                    Limits::default(),
                    &cancel,
                )
                .unwrap_or_else(|error| panic!("{label}: copy {copy}: {error}"));
                assert_eq!(writer.check(&cancel).unwrap().lost, 0, "{label}");
            }
            checked += 1;
        }
        checked
    }

    /// Keeps a copy in `$LCMD_KEEP_IMAGES` for checks with real tools.
    fn keep(&self, name: &str) {
        if let Some(dir) = std::env::var_os("LCMD_KEEP_IMAGES") {
            fs::create_dir_all(&dir).unwrap();
            fs::copy(&self.path, Path::new(&dir).join(name)).unwrap();
        }
    }
}

/// An exFAT volume with content, from the test builder.
fn content_builder() -> ExFatBuilder {
    ExFatBuilder::new()
        .size(4 << 20)
        .label("CARD")
        .file("README.TXT", b"hello from the builder")
        .file("Docs/Long file name.txt", &pattern(9000, 1))
        .file("DCIM/photo.jpg", &pattern(20_000, 2))
        .no_fat_chain("DCIM/photo.jpg")
}

fn content_volume() -> Vec<u8> {
    content_builder().build().bytes
}

/// Images whose exFAT volume (or partition) can be changed.
fn writable() -> Vec<(&'static str, Vec<u8>)> {
    let volume = content_volume();
    let texfat = content_builder().texfat().build().bytes;
    let texfat_mbr = vdisk_builder::MbrDisk::new()
        .primary(
            0x07,
            2048,
            &content_builder().texfat().active_fat(0).build().bytes,
        )
        .build()
        .bytes;
    let mbr = vdisk_builder::MbrDisk::new()
        .primary(0x07, 2048, &volume)
        .build()
        .bytes;
    let gpt = vdisk_builder::GptDisk::new()
        .partition("EBD0A0A2-B9E5-4433-87C0-68B6B72699C7", "card", &volume)
        .build()
        .bytes;
    vec![
        ("exfat-bare.img", fixtures::vdisk("exfat-bare.img")),
        ("exfat-gpt.img", fixtures::vdisk("exfat-gpt.img")),
        ("exfat-gpt.qcow2", fixtures::vdisk("exfat-gpt.qcow2")),
        ("content.img", volume),
        ("texfat.img", texfat),
        ("texfat-mbr.img", texfat_mbr),
        ("content-mbr.img", mbr.clone()),
        ("content-gpt.img", gpt.clone()),
        ("content-fixed.vhd", vdisk_builder::vhd_fixed(&mbr)),
        ("exfat-gpt.vhd", fixtures::vdisk("exfat-gpt.vhd")),
        ("exfat-gpt.vdi", fixtures::vdisk("exfat-gpt.vdi")),
        (
            "content-dynamic.vhd",
            vdisk_builder::vhd_dynamic(&mbr, 64 << 10).bytes,
        ),
        (
            "content.vdi",
            vdisk_builder::vdi(&gpt, 64 << 10, vdisk_builder::VDI_NORMAL).bytes,
        ),
        ("exfat-gpt.vhdx", fixtures::vdisk("exfat-gpt.vhdx")),
        ("exfat-gpt.vmdk", fixtures::vdisk("exfat-gpt.vmdk")),
        (
            "content.vhdx",
            vhdx_vmdk_builder::vhdx(&gpt, 1 << 20, false).bytes,
        ),
        (
            "content.vmdk",
            vhdx_vmdk_builder::vmdk_sparse(&mbr, &vhdx_vmdk_builder::VmdkOptions::default()).bytes,
        ),
    ]
}

#[test]
fn exfat_volumes_of_bare_raw_vhd_and_qcow2_images_take_changes() {
    for (name, bytes) in writable() {
        let image = Image::bytes(name, &bytes);
        let vfs = ArchiveVfs::default();
        let folder = image.exfat_folder(&vfs);
        let inside = |path: &str| {
            if folder.is_empty() {
                image.at(path)
            } else {
                image.at(&format!("{folder}/{path}"))
            }
        };
        let info = vfs.info(&image.at(&folder));
        assert_eq!(info.read_only, None, "{name}");
        assert!(
            info.caps.contains(VfsCaps::WRITE | VfsCaps::CREATE_DIR),
            "{name}"
        );
        // No trash: deleting is permanent.
        assert!(!info.caps.contains(VfsCaps::TRASH), "{name}");
        let before = list(&vfs, &image.at(&folder));

        vfs.create_dir(&inside("New folder")).unwrap();
        let big = pattern(150_000, name.len());
        store(&vfs, &inside("New folder/data with a long name.bin"), &big);
        store(&vfs, &inside("small.txt"), b"small");
        store(&vfs, &inside("Ünïcödé 😀.txt"), b"unicode");
        vfs.rename(&inside("small.txt"), &inside("Small renamed.txt"))
            .unwrap();
        vfs.rename(
            &inside("Small renamed.txt"),
            &inside("New folder/small.txt"),
        )
        .unwrap();
        let mtime = UNIX_EPOCH + Duration::from_millis(1_700_000_000_120);
        vfs.set_modified(&inside("Ünïcödé 😀.txt"), mtime).unwrap();
        if before.contains(&"Docs".to_owned()) {
            vfs.remove(&inside("Docs"), true).unwrap();
        }
        // Overwriting in place keeps one entry.
        store(&vfs, &inside("New folder/small.txt"), b"replaced");

        let mut expected: Vec<String> = before
            .iter()
            .filter(|name| *name != "Docs")
            .cloned()
            .chain(["New folder".to_owned(), "Ünïcödé 😀.txt".to_owned()])
            .collect();
        expected.sort();
        // The same file system (its index patched) and a new one agree.
        for vfs in [vfs.clone(), ArchiveVfs::default()] {
            assert_eq!(list(&vfs, &image.at(&folder)), expected, "{name}");
            assert_eq!(
                list(&vfs, &inside("New folder")),
                ["data with a long name.bin", "small.txt"],
                "{name}"
            );
            assert_eq!(
                read(&vfs, &inside("New folder/data with a long name.bin")),
                big,
                "{name}"
            );
            assert_eq!(read(&vfs, &inside("New folder/small.txt")), b"replaced");
        }
        let entries = {
            let mut entries: Vec<Entry> = Vec::new();
            ArchiveVfs::default()
                .read_dir(&image.at(&folder), &CancelToken::default(), &mut |chunk| {
                    entries.extend(chunk);
                })
                .unwrap();
            entries
        };
        let unicode = entries
            .iter()
            .find(|entry| entry.name.to_string_lossy() == "Ünïcödé 😀.txt")
            .unwrap();
        assert_eq!(unicode.modified, Some(mtime), "{name}: 10 ms times");
        // The free space shown is the volume's.
        let space = vfs
            .free_space_at(&image.at(&folder), &CancelToken::default())
            .unwrap();
        assert!(
            space.available < space.total && space.total <= 4 << 20,
            "{name}"
        );
        assert_eq!(image.assert_consistent(name), 1, "{name}");
        image.keep(name);
    }
}

fn run<T: Operation + 'static>(operation: T) -> (Vec<String>, Outcome) {
    run_answering(operation, &Answer::Skip)
}

/// Runs `operation`, giving `answer` to every question.
fn run_answering<T: Operation + 'static>(operation: T, answer: &Answer) -> (Vec<String>, Outcome) {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut questions = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question, reply, ..
            } => {
                questions.push(match question {
                    JobQuestion::Conflict { dst, .. } => format!("conflict {dst}"),
                    JobQuestion::Error { err, .. } => format!("error {err}"),
                    other => format!("{other:?}"),
                });
                let _ = reply.send(answer.clone());
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return (questions, outcome),
            _ => {}
        }
    }
}

/// Names that differ only in case are one entry on exFAT (through
/// the volume's up-case table, beyond ASCII too) and on FAT partitions: the
/// jobs ask about the existing entry before writing, overwriting keeps its
/// name and one entry, and case-only renames rename it.
#[test]
fn names_differing_only_in_case_are_asked_about_in_partitions_and_volumes() {
    let fat16 = fat_builder::FatBuilder::new(fat_builder::Preset::Fat16)
        .file("BIG.BIN", &pattern(9000, 1))
        .file("Été.txt", b"old")
        .build()
        .bytes;
    let exfat = ExFatBuilder::new()
        .size(4 << 20)
        .file("BIG.BIN", &pattern(9000, 1))
        .file("Été.txt", b"old")
        .build()
        .bytes;
    let images = [
        ("exfat.img", exfat.clone()),
        (
            "exfat-mbr.img",
            vdisk_builder::MbrDisk::new()
                .primary(0x07, 2048, &exfat)
                .build()
                .bytes,
        ),
        (
            "fat16-mbr.img",
            vdisk_builder::MbrDisk::new()
                .primary(0x0E, 2048, &fat16)
                .build()
                .bytes,
        ),
    ];
    for (name, bytes) in images {
        let image = Image::bytes(name, &bytes);
        let vfs = ArchiveVfs::default();
        let folder = list(&vfs, &image.at(""))
            .into_iter()
            .find(|entry| entry.contains("FAT"))
            .filter(|_| name.contains("mbr"))
            .unwrap_or_default();
        let inside = |path: &str| {
            if folder.is_empty() {
                image.at(path)
            } else {
                // Joined like the jobs join it: with the platform's separator.
                image.at(Path::new(&folder).join(path).to_str().unwrap())
            }
        };
        let local = tempfile::tempdir().unwrap();
        let big = local.path().join("big.bin");
        fs::write(&big, b"new big").unwrap();
        let ete = local.path().join("éTÉ.TXT");
        fs::write(&ete, b"new").unwrap();
        assert_eq!(
            vfs.stat(&inside("big.bin")).unwrap().location,
            inside("BIG.BIN"),
            "{name}"
        );
        // Skipped, then overwritten.
        let sources = vec![Location::local(&big), Location::local(&ete)];
        let (questions, _) =
            run_answering(Copy::new(sources.clone(), image.at(&folder)), &Answer::Skip);
        assert_eq!(
            questions,
            [
                format!("conflict {}", inside("BIG.BIN")),
                format!("conflict {}", inside("Été.txt"))
            ],
            "{name}"
        );
        assert_eq!(read(&vfs, &inside("BIG.BIN")), pattern(9000, 1), "{name}");
        let (questions, outcome) =
            run_answering(Copy::new(sources, image.at(&folder)), &Answer::Overwrite);
        assert_eq!(questions.len(), 2, "{name}: {questions:?}");
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");
        for vfs in [vfs.clone(), ArchiveVfs::default()] {
            assert_eq!(
                list(&vfs, &image.at(&folder)),
                ["BIG.BIN", "Été.txt"],
                "{name}"
            );
            assert_eq!(read(&vfs, &inside("BIG.BIN")), b"new big", "{name}");
            assert_eq!(read(&vfs, &inside("Été.txt")), b"new", "{name}");
        }
        // A case-only rename (F2).
        let destination = lcmd_core::rename_sibling(&inside("BIG.BIN"), "Big.bin").unwrap();
        let mut rename = Move::new(vec![inside("BIG.BIN")], destination);
        rename.options.copy_options.exact_destination = true;
        let (questions, outcome) = run_answering(rename, &Answer::Abort);
        assert!(questions.is_empty(), "{name}: {questions:?}");
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");
        assert_eq!(
            list(&ArchiveVfs::default(), &image.at(&folder)),
            ["Big.bin", "Été.txt"],
            "{name}"
        );
        if name.starts_with("exfat") {
            assert_eq!(image.assert_consistent(name), 1, "{name}");
        }
    }
}

/// Copy into, move within and out of, and delete in an exFAT volume with the
/// jobs, for a bare volume image and the exFAT partition of a QCOW2 image.
#[test]
fn jobs_copy_move_and_delete_in_exfat_volumes() {
    for name in ["exfat-bare.img", "exfat-gpt.qcow2"] {
        let image = Image::fixture(name);
        let vfs = ArchiveVfs::default();
        let folder = image.exfat_folder(&vfs);
        let inside = |path: &str| {
            if folder.is_empty() {
                image.at(path)
            } else {
                image.at(&format!("{folder}/{path}"))
            }
        };
        let local = tempfile::tempdir().unwrap();
        fs::write(local.path().join("notes.txt"), b"notes").unwrap();
        fs::create_dir(local.path().join("tree")).unwrap();
        fs::write(local.path().join("tree/leaf.txt"), pattern(70_000, 1)).unwrap();
        fs::create_dir(local.path().join("tree/empty")).unwrap();
        let out = tempfile::tempdir().unwrap();

        // Copy in.
        let (questions, outcome) = run(Copy::new(
            vec![
                Location::local(local.path().join("notes.txt")),
                Location::local(local.path().join("tree")),
            ],
            image.at(&folder),
        ));
        assert!(questions.is_empty(), "{name}: {questions:?}");
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");
        assert_eq!(list(&vfs, &image.at(&folder)), ["notes.txt", "tree"]);
        // Copy again: a conflict, skipped.
        let (questions, _) = run(Copy::new(
            vec![Location::local(local.path().join("notes.txt"))],
            image.at(&folder),
        ));
        assert_eq!(questions.len(), 1, "{name}: {questions:?}");
        // Move within the volume: a rename.
        let (_, outcome) = run(Move::new(vec![inside("notes.txt")], inside("tree/empty")));
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");
        // Move out of the volume: a copy and a delete.
        let (questions, outcome) = run(Move::new(
            vec![inside("tree/leaf.txt")],
            Location::local(out.path()),
        ));
        assert!(questions.is_empty(), "{name}: {questions:?}");
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");
        assert_eq!(
            fs::read(out.path().join("leaf.txt")).unwrap(),
            pattern(70_000, 1)
        );
        // Copy in again, then delete a tree.
        let (_, outcome) = run(Copy::new(
            vec![Location::local(out.path().join("leaf.txt"))],
            inside("tree"),
        ));
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");
        let (_, outcome) = run(Delete::new(vec![inside("tree/empty")]));
        assert!(outcome == Outcome::Ok, "{name}: {outcome:?}");

        for vfs in [vfs.clone(), ArchiveVfs::default()] {
            assert_eq!(list(&vfs, &image.at(&folder)), ["tree"], "{name}");
            assert_eq!(list(&vfs, &inside("tree")), ["leaf.txt"], "{name}");
            assert_eq!(read(&vfs, &inside("tree/leaf.txt")), pattern(70_000, 1));
        }
        assert_eq!(image.assert_consistent(name), 1, "{name}");
        image.keep(&format!("jobs-{name}"));
    }
}

/// An MBR disk with the exFAT `volume` as partition 1 and a healthy exFAT
/// volume as partition 2.
fn two_partitions(volume: &[u8]) -> Vec<u8> {
    let healthy = ExFatBuilder::new().file("ok.txt", b"ok").build().bytes;
    vdisk_builder::MbrDisk::new()
        .primary(0x07, 2048, volume)
        .primary(0x07, 8192, &healthy)
        .build()
        .bytes
}

#[test]
fn exfat_volumes_that_cannot_be_changed_say_why() {
    let damaged_backup = {
        let mut bytes = ExFatBuilder::new().file("a.txt", b"a").build();
        bytes.bytes[12 * 512 + 100] ^= 1;
        bytes.fix_boot_checksum(1);
        bytes.bytes
    };
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        (
            "dirty",
            ExFatBuilder::new()
                .file("a.txt", b"a")
                .dirty()
                .build()
                .bytes,
            "not cleanly unmounted; run fsck.exfat",
        ),
        ("backup", damaged_backup, "boot region"),
    ];
    for (name, volume, reason) in cases {
        // As a bare volume, and as the first of two partitions.
        let bare = Image::bytes(&format!("{name}.img"), &volume);
        let disk = Image::bytes(&format!("{name}-mbr.img"), &two_partitions(&volume));
        for (image, folder) in [(&bare, None), (&disk, Some(0))] {
            let vfs = ArchiveVfs::default();
            let folder = match folder {
                None => String::new(),
                Some(index) => list(&vfs, &image.at(""))[index].clone(),
            };
            assert_eq!(list(&vfs, &image.at(&folder)), ["a.txt"], "{name}");
            let info = vfs.info(&image.at(&folder));
            let Some(ReadOnlyReason::Image(text)) = info.read_only else {
                panic!("{name}: {:?}", info.read_only);
            };
            assert!(text.contains(reason), "{name}: {text}");
            assert!(!info.caps.contains(VfsCaps::WRITE), "{name}");
            let target = if folder.is_empty() {
                image.at("new")
            } else {
                image.at(&format!("{folder}/new"))
            };
            let error = vfs.create_dir(&target).unwrap_err().to_string();
            assert!(error.contains(reason), "{name}: {error}");
        }
        assert_eq!(fs::read(&bare.path).unwrap(), volume, "{name} unchanged");
        // The healthy partition next to it can be changed.
        let vfs = ArchiveVfs::default();
        let second = list(&vfs, &disk.at(""))[1].clone();
        assert_eq!(vfs.info(&disk.at(&second)).read_only, None);
        vfs.create_dir(&disk.at(&format!("{second}/new"))).unwrap();
        assert_eq!(list(&vfs, &disk.at(&second)), ["new", "ok.txt"]);
    }
}

#[test]
fn writes_stay_inside_their_exfat_partition() {
    let first = ExFatBuilder::new().build().bytes;
    let bytes = two_partitions(&first);
    let image = Image::bytes("two.img", &bytes);
    let vfs = ArchiveVfs::default();
    let partitions = list(&vfs, &image.at(""));
    let folder = &partitions[0];
    let mut index = 0;
    loop {
        let location = image.at(&format!("{folder}/fill{index}.bin"));
        let Ok(mut writer) = vfs.open_write(&location, WriteOpts) else {
            break;
        };
        if writer.write_all(&pattern(200_000, index)).is_err() || writer.flush().is_err() {
            break;
        }
        index += 1;
        assert!(index < 20, "the partition never filled");
    }
    let after = fs::read(&image.path).unwrap();
    assert_eq!(after[8192 * 512..], bytes[8192 * 512..]);
    assert_eq!(after[..2048 * 512], bytes[..2048 * 512]);
    assert_eq!(image.assert_consistent("full partition"), 2);
}
