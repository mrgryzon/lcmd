//! XFS volumes made by `mkfs.xfs` (its versions 4 and 5, the defaults of
//! RHEL 8, 9 and 10 and of Debian 13, and volumes with every form of folders,
//! extent maps and attributes): in MBR and GPT partitions, in a QCOW2 image,
//! on a logical volume and without a partition table. The files are compared
//! with the checksums of the sources they were made from (`xfs-small.sha256`,
//! `xfs-forms.sha256`; see `generate.sh`).
#[path = "../../lcmd-formats/tests/support/fixtures.rs"]
mod fixtures;
#[path = "support/read_only_conformance.rs"]
mod support;
#[path = "../../lcmd-formats/tests/support/vdisk_builder.rs"]
mod vdisk_builder;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use lcmd_core::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::property::{PropertyValue, keys as standard_keys};
use lcmd_core::vfs::archive::keys;
use lcmd_core::vfs::archive::summary::{ImageSummary, SummaryInput, VolumeSummary, summarize};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry};
use lcmd_core::{
    BasicPlatform, CancelToken, Copy, Entry, EntryKind, FsKind, Location, TestArchive, Unpack, Vfs,
    VfsError,
};
use sha2::{Digest, Sha256};

/// Volumes that hold the small tree: the fixture and the folder.
const SMALL: [(&str, &str); 7] = [
    ("xfs-mbr.img", "Partition 1 – XFS – 16 MiB"),
    ("xfs-mbr.img", "Partition 2 – XFS – 16 MiB"),
    ("xfs-gpt.qcow2", "rhel9 – XFS – 16 MiB"),
    ("xfs-gpt.qcow2", "rhel10 – XFS – 16 MiB"),
    ("xfs-gpt.qcow2", "debian13 – XFS – 16 MiB"),
    (
        "xfs-lvm.img",
        "Partition 1 – LVM2 (rhel)/root – XFS – 16 MiB",
    ),
    ("xfs-dirty.img", "XFS – 16 MiB"),
];

/// Volumes that hold the tree with every form.
const FORMS: [(&str, &str); 3] = [
    ("xfs-forms.img", "XFS – 44 MiB"),
    ("xfs-large.img", "XFS – 48 MiB"),
    ("xfs-v4.img", "XFS – 40 MiB"),
];

/// What unpacking a disk leaves out of each volume: special files and an
/// absolute link (`Docs/escape` leaves its volume, not the disk).
const SKIPPED: [&str; 4] = ["absolute", "dev/disk", "dev/null", "dev/pipe"];

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(PathBuf::from(inner)),
    }
}

fn list(vfs: &dyn Vfs, location: &Location) -> Result<Vec<Entry>, VfsError> {
    let mut entries = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |batch| {
        entries.extend(batch);
    })?;
    Ok(entries)
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut reader = vfs.open_read(location).map_err(|error| error.to_string())?;
    reader
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

fn store(dir: &Path, name: &str) -> Location {
    let path = dir.join(name);
    std::fs::write(&path, fixtures::vdisk(name)).unwrap();
    Location::local(path)
}

fn sum_of(bytes: &[u8]) -> String {
    let mut text = String::new();
    for byte in Sha256::digest(bytes) {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

fn reference_sums(name: &str) -> BTreeMap<String, String> {
    let mut sums: BTreeMap<_, _> = String::from_utf8(fixtures::vdisk(name))
        .unwrap()
        .lines()
        .map(|line| {
            let (sum, path) = line.split_once("  ./").unwrap();
            (path.to_owned(), sum.to_owned())
        })
        .collect();
    // The second name of a file.
    sums.insert("Docs/hard".into(), sums["README.TXT"].clone());
    sums
}

/// Everything below `root`, by its path.
fn walk(vfs: &dyn Vfs, root: &Location) -> BTreeMap<String, Entry> {
    let mut found = BTreeMap::new();
    let mut folders = vec![(root.clone(), String::new())];
    while let Some((folder, path)) = folders.pop() {
        for entry in list(vfs, &folder).unwrap() {
            let path = format!("{path}{}", entry.name.to_string_lossy());
            if entry.is_dir() {
                folders.push((entry.location.clone(), format!("{path}/")));
            }
            assert!(found.insert(path.clone(), entry).is_none(), "{path} twice");
        }
    }
    found
}

fn sums(vfs: &dyn Vfs, found: &BTreeMap<String, Entry>) -> BTreeMap<String, String> {
    found
        .iter()
        .filter(|(_, entry)| matches!(entry.kind, EntryKind::File))
        .map(|(path, entry)| {
            let bytes = read_all(vfs, &entry.location)
                .unwrap_or_else(|error| panic!("{}: {error}", entry.location));
            assert_eq!(entry.size, Some(bytes.len() as u64), "{path}");
            (path.clone(), sum_of(&bytes))
        })
        .collect()
}

fn number(entry: &Entry, key: &str) -> u64 {
    match entry.property(key) {
        Some(PropertyValue::UInt(value)) => value,
        Some(PropertyValue::Mode(value)) => u64::from(value) & 0o7777,
        other => panic!("{key} of {}: {other:?}", entry.name.display()),
    }
}

/// The kind, mode, owners and link target or device of `entry`.
fn described(entry: &Entry) -> String {
    let kind = match &entry.kind {
        EntryKind::Dir => "dir".to_owned(),
        EntryKind::File => format!("file {}", entry.size.unwrap()),
        EntryKind::Symlink { target, .. } => format!("-> {}", target.to_string_lossy()),
        EntryKind::Special => match entry.property(keys::SPECIAL) {
            Some(PropertyValue::Text(text)) => text.to_string(),
            other => panic!("{other:?}"),
        },
    };
    format!(
        "{:o} {}:{} {kind}",
        number(entry, standard_keys::UNIX_MODE),
        number(entry, standard_keys::UNIX_UID),
        number(entry, standard_keys::UNIX_GID),
    )
}

/// The small tree as [`described`].
fn expected_small() -> BTreeMap<String, String> {
    let long = format!("777 1000:100 -> Docs/{}Numbers.txt", "./".repeat(470));
    [
        ("Docs", "755 1000:100 dir"),
        ("Docs/Deep", "755 1000:100 dir"),
        ("Docs/Deep/Deeper", "755 1000:100 dir"),
        ("Docs/Deep/Deeper/leaf.txt", "644 1000:100 file 5"),
        ("Docs/Long file name.txt", "644 1000:100 file 12"),
        ("Docs/Numbers.txt", "644 1000:100 file 73700"),
        ("Docs/escape", "777 1000:100 -> ../../outside"),
        ("Docs/hard", "600 1000:100 file 20"),
        ("Docs/up", "777 1000:100 -> ../README.TXT"),
        ("Empty folder", "700 1000:100 dir"),
        ("Grüße – ünïcödé.txt", "644 1000:100 file 8"),
        ("README.TXT", "600 1000:100 file 20"),
        ("absolute", "777 1000:100 -> /etc/passwd"),
        ("dev", "755 0:0 dir"),
        ("dev/disk", "660 0:6 Block device 8:300"),
        ("dev/null", "666 0:0 Character device 1:3"),
        ("dev/pipe", "644 0:0 FIFO (named pipe)"),
        ("empty", "644 1000:100 file 0"),
        ("link", "777 1000:100 -> README.TXT"),
        ("long-link", &long),
        ("script.sh", "755 1000:100 file 18"),
        ("sparse.bin", "644 1000:100 file 1200000"),
    ]
    .map(|(path, text)| (path.to_owned(), text.to_owned()))
    .into()
}

fn describe_all(found: &BTreeMap<String, Entry>) -> BTreeMap<String, String> {
    found
        .iter()
        .map(|(path, entry)| (path.clone(), described(entry)))
        .collect()
}

#[test]
fn xfs_volumes_of_every_distribution_read_like_their_sources() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let reference = reference_sums("xfs-small.sha256");
    let stamp = UNIX_EPOCH + Duration::new(1_704_164_646, 123_456_789);
    for (index, (name, folder)) in SMALL.into_iter().enumerate() {
        let container = store(dir.path(), name);
        let folder = if name == "xfs-dirty.img" { "" } else { folder };
        let root = at(&container, folder);
        let found = walk(&vfs, &root);
        assert_eq!(describe_all(&found), expected_small(), "{name}: {folder}");
        assert_eq!(sums(&vfs, &found), reference, "{name}: {folder}");
        for (path, entry) in &found {
            assert_eq!(entry.modified, Some(stamp), "{name}: {path}");
            for key in [
                standard_keys::ACCESSED,
                standard_keys::UNIX_CTIME,
                standard_keys::CREATED,
            ] {
                // Version 4 (the first volume) keeps no creation time.
                let expected = (index != 0 || key != standard_keys::CREATED)
                    .then_some(PropertyValue::Time(stamp));
                assert_eq!(entry.property(key), expected, "{name}: {path}: {key}");
            }
        }
    }
}

/// The sums of the volume `name` with the tree with every form.
fn forms_sums(name: &str) -> BTreeMap<String, String> {
    let mut sums = reference_sums("xfs-forms.sha256");
    let block = match name {
        "xfs-forms.img" => 3072,
        "xfs-large.img" => 4096,
        // Version 4 shares no blocks and keeps the sources.
        _ => return sums,
    };
    // xfs_db made the file of its first blocks again and again, and an extent
    // that was never written of the other file's.
    let mut shared = b"shared blocks\n".repeat(200);
    shared.resize(block, 0);
    sums.insert("shared.bin".into(), sum_of(&shared.repeat(307_200 / block)));
    sums.insert("unwritten.bin".into(), sum_of(&vec![0; 65536]));
    sums
}

#[test]
fn xfs_every_form_of_folders_and_extent_maps_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for (name, _) in FORMS {
        let container = store(dir.path(), name);
        let found = walk(&vfs, &at(&container, ""));
        // Folders in their inode, in one block, with one index block, with
        // several, and in a tree of extents.
        for (folder, count) in [
            ("Docs", 6),
            ("Block", 40),
            ("Leaf", 300),
            ("Node", 1500),
            ("Tree", 2500),
        ] {
            let prefix = format!("{folder}/");
            let inside = found
                .keys()
                .filter_map(|path| path.strip_prefix(&prefix))
                .filter(|path| !path.contains('/'))
                .count();
            assert_eq!(inside, count, "{name}: {folder}");
        }
        assert_eq!(sums(&vfs, &found), forms_sums(name), "{name}");
    }
}

#[test]
fn xfs_extended_attributes_are_read_on_demand() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let cancel = CancelToken::default();
    let mut volumes = SMALL.to_vec();
    volumes.extend(FORMS);
    for (name, folder) in volumes {
        let container = store(dir.path(), name);
        let inside = |path: &str| {
            if folder.starts_with("XFS") {
                at(&container, path)
            } else {
                at(&container, &format!("{folder}/{path}"))
            }
        };
        for path in ["README.TXT", "Docs/hard"] {
            let extended = vfs.extended(&inside(path), &cancel).unwrap();
            let mut found: Vec<_> = extended
                .xattrs()
                .iter()
                .map(|xattr| (xattr.name.as_str(), xattr.value.as_slice()))
                .collect();
            found.sort_unstable();
            assert_eq!(
                found,
                [
                    ("security.selinux", &b"unlabeled"[..]),
                    ("trusted.mark", b"yes"),
                    ("user.comment", b"hello"),
                ],
                "{name}: {folder}: {path}"
            );
        }
        let none = vfs.extended(&inside("script.sh"), &cancel).unwrap();
        assert!(none.xattrs().is_empty(), "{name}");
        if !FORMS.contains(&(name, folder)) {
            continue;
        }
        // A value in blocks of its own.
        let extended = vfs.extended(&inside("attributes.txt"), &cancel).unwrap();
        let mut sizes: Vec<_> = extended
            .xattrs()
            .iter()
            .map(|xattr| (xattr.name.as_str(), xattr.value.len()))
            .collect();
        sizes.sort_unstable();
        assert_eq!(
            sizes,
            [("user.large", 5000), ("user.middle", 200)],
            "{name}"
        );
        // Several leaves behind an index; more than is kept.
        let extended = vfs
            .extended(&inside("many-attributes.txt"), &cancel)
            .unwrap();
        let kept = extended.xattrs().len();
        let omitted = extended.omitted_xattrs().len();
        assert!(kept > 50 && omitted > 0, "{name}: {kept}, {omitted}");
        assert!(
            extended
                .xattrs()
                .iter()
                .all(|xattr| xattr.name.starts_with("user.number1") && xattr.value.len() == 1000)
        );
    }
}

#[test]
fn xfs_names_match_without_case_only_where_the_volume_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let folded = store(dir.path(), "xfs-v4.img");
    assert_eq!(
        read_all(&vfs, &at(&folded, "readme.txt")).unwrap(),
        b"hello from mkfs.xfs\n"
    );
    // Only the letters A to Z.
    assert!(vfs.stat(&at(&folded, "GRÜßE – ünïcödé.txt")).is_err());
    assert!(vfs.stat(&at(&folded, "GRüßE – üNïCöDé.TXT")).is_ok());
    let exact = store(dir.path(), "xfs-dirty.img");
    assert!(vfs.stat(&at(&exact, "readme.txt")).is_err());
}

#[test]
fn xfs_read_only_conformance() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for (name, folder) in [SMALL[0], SMALL[2], SMALL[5], ("xfs-dirty.img", "")] {
        let container = store(dir.path(), name);
        let inside = |path: &str| at(&container, format!("{folder}/{path}").trim_matches('/'));
        let (root, file) = (inside(""), inside("README.TXT"));
        support::read_only_file_io(&vfs, &file, b"hello from mkfs.xfs\n");
        support::read_only_refuses_writes(&vfs, &file, &inside("new.txt"));
        support::read_only_errors_and_cancellation(&vfs, &root, &file, &inside("missing"));
        let info = vfs.info(&root);
        assert!(info.read_only.is_some(), "{name}: {info:?}");
        let error = vfs.create_dir(&inside("new")).unwrap_err().to_string();
        assert!(error.contains("cannot be changed yet"), "{name}: {error}");
    }
    let bare = store(dir.path(), "xfs-dirty.img");
    support::read_only_info_and_properties(&vfs, &at(&bare, ""));
}

fn await_job(operation: impl Operation + 'static) -> Outcome {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let receiver = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        if let Ok(JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        }) = receiver.recv_timeout(Duration::from_secs(60))
            && event_id == id
        {
            return outcome;
        }
    }
}

/// The paths a job skipped and the links it left out, sorted; it must have had no errors.
fn skipped(outcome: Outcome) -> Vec<String> {
    let Outcome::Partial {
        errors,
        skipped,
        links,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert!(errors.is_empty(), "{errors:?}");
    let mut names: Vec<String> = skipped
        .iter()
        .chain(links.listed().iter().map(|link| &link.location))
        .map(|location| match location {
            Location::Archive { inner, .. } => inner.0.to_string_lossy().replace('\\', "/"),
            other => panic!("{other:?}"),
        })
        // Links need a privilege on Windows: created or skipped.
        .filter(|name| {
            !cfg!(windows)
                || !["/link", "/up", "/escape", "/long-link"]
                    .iter()
                    .any(|link| format!("/{name}").ends_with(link))
        })
        .collect();
    names.sort();
    names
}

#[test]
fn xfs_partitions_are_unpacked_and_tested() {
    let dir = tempfile::tempdir().unwrap();
    for (name, folders) in [
        ("xfs-mbr.img", &SMALL[..2]),
        ("xfs-gpt.qcow2", &SMALL[2..5]),
        ("xfs-lvm.img", &SMALL[5..6]),
    ] {
        store(dir.path(), name);
        let path = dir.path().join(name);
        let target = dir.path().join(format!("out of {name}"));
        let mut expected: Vec<String> = folders
            .iter()
            .flat_map(|(_, folder)| SKIPPED.map(|path| format!("{folder}/{path}")))
            .collect();
        expected.sort();
        assert_eq!(
            skipped(await_job(Unpack::new(&path, &target))),
            expected,
            "{name}"
        );
        assert_eq!(
            skipped(await_job(TestArchive::new(&path))),
            expected,
            "{name}"
        );
        for (_, folder) in folders {
            let target = target.join(folder);
            for (path, sum) in reference_sums("xfs-small.sha256") {
                let bytes = std::fs::read(target.join(&path)).unwrap();
                assert_eq!(sum_of(&bytes), sum, "{name}: {path}");
            }
            assert!(target.join("Empty folder").is_dir());
            assert!(std::fs::symlink_metadata(target.join("absolute")).is_err());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = |path: &str| {
                    let metadata = std::fs::metadata(target.join(path)).unwrap();
                    metadata.permissions().mode() & 0o777
                };
                assert_eq!(mode("README.TXT"), 0o600);
                assert_eq!(mode("script.sh"), 0o755);
                assert_eq!(
                    std::fs::read_link(target.join("Docs/up")).unwrap(),
                    Path::new("../README.TXT")
                );
            }
        }
    }
}

#[test]
fn xfs_files_on_the_realtime_device_are_skipped_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let mut bytes = fixtures::vdisk("xfs-mbr.img")[1 << 20..17 << 20].to_vec();
    // The inode of script.sh (18 bytes, mode 0755): no checksum in version 4.
    let inode = (0..bytes.len())
        .step_by(256)
        .find(|&at| {
            bytes[at..at + 4] == [b'I', b'N', 0x81, 0xED]
                && bytes[at + 56..at + 64] == 18_u64.to_be_bytes()
        })
        .unwrap();
    bytes[inode + 91] |= 1;
    let path = dir.path().join("realtime.img");
    std::fs::write(&path, bytes).unwrap();
    let error = read_all(&vfs, &at(&Location::local(&path), "script.sh")).unwrap_err();
    assert!(error.contains("realtime device"), "{error}");
    let target = dir.path().join("target");
    for outcome in [
        await_job(Unpack::new(&path, &target)),
        await_job(TestArchive::new(&path)),
    ] {
        let left_out = skipped(outcome);
        assert!(left_out.contains(&"script.sh".to_owned()), "{left_out:?}");
    }
    assert!(target.join("README.TXT").exists());
    assert!(!target.join("script.sh").exists());
}

#[test]
fn xfs_files_and_folders_are_copied_out() {
    let dir = tempfile::tempdir().unwrap();
    let container = store(dir.path(), "xfs-forms.img");
    let target = dir.path().join("target");
    std::fs::create_dir(&target).unwrap();
    let outcome = await_job(Copy::new(
        vec![at(&container, "pieces.bin"), at(&container, "Leaf")],
        Location::local(&target),
    ));
    assert_eq!(outcome, Outcome::Ok);
    let sums = forms_sums("xfs-forms.img");
    assert_eq!(std::fs::read_dir(target.join("Leaf")).unwrap().count(), 300);
    for path in ["pieces.bin", "Leaf/leaf 0100.txt"] {
        assert_eq!(
            sum_of(&std::fs::read(target.join(path)).unwrap()),
            sums[path],
            "{path}"
        );
    }
}

#[test]
fn xfs_bare_volumes_are_unpacked_without_links_out_of_them() {
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), "xfs-dirty.img");
    let path = dir.path().join("xfs-dirty.img");
    let target = dir.path().join("target");
    let mut expected = SKIPPED.map(str::to_owned).to_vec();
    if !cfg!(windows) {
        expected.insert(0, "Docs/escape".into());
    }
    assert_eq!(skipped(await_job(Unpack::new(&path, &target))), expected);
    assert_eq!(skipped(await_job(TestArchive::new(&path))), expected);
    assert!(std::fs::symlink_metadata(target.join("Docs/escape")).is_err());
    assert!(std::fs::symlink_metadata(target.join("absolute")).is_err());
}

/// The volumes of the image `bytes`, as Quick View and the properties show
/// them.
fn summary(bytes: &[u8]) -> Vec<VolumeSummary> {
    let cancel = CancelToken::default();
    let input = SummaryInput {
        name: "disk.img",
        path: None,
        cancel: &cancel,
        max_contents: 10,
    };
    let size = bytes.len() as u64;
    match summarize(&mut std::io::Cursor::new(bytes), size, &input).unwrap() {
        Some(ImageSummary::Disk(summary)) => summary.volumes,
        other => panic!("{other:?}"),
    }
}

#[test]
fn xfs_summaries_show_the_label_the_space_and_a_log_that_was_not_replayed() {
    let clean = summary(&fixtures::vdisk("xfs-gpt.qcow2"));
    assert_eq!(clean.len(), 3);
    for volume in clean {
        assert_eq!(volume.file_system, "XFS");
        assert_eq!(volume.label.as_deref(), Some("LCMD"));
        assert_eq!(volume.unreadable, None);
        assert!(volume.diagnosis.is_none());
        assert!(volume.notes.is_empty(), "{:?}", volume.notes);
        let (used, total) = volume.used.unwrap();
        assert!(used > 0 && used < total && total < volume.size);
    }
    let dirty = summary(&fixtures::vdisk("xfs-dirty.img"));
    assert_eq!(dirty.len(), 1);
    assert_eq!(dirty[0].notes.len(), 1);
    assert!(dirty[0].notes[0].starts_with("Not cleanly unmounted"));
}

/// The preview of a disk whose logical volume was not cleanly unmounted says
/// so, naming the volume.
#[test]
fn xfs_summaries_of_volume_groups_say_what_their_volumes_need() {
    const EXTENT: usize = 64 << 10;
    let mut disk = fixtures::vdisk("xfs-lvm.img");
    let clean = summary(&disk);
    assert_eq!(clean.len(), 1);
    assert_eq!(clean[0].file_system, "LVM2 (rhel)");
    assert!(clean[0].notes.is_empty(), "{:?}", clean[0].notes);
    // The dirty volume in the place of `root`, which lies in two segments
    // (`fixture_xfs_lvm` in generate.sh): 100 extents from the 160th on, the
    // rest from the first on, after 64 KiB of metadata.
    for (number, extent) in fixtures::vdisk("xfs-dirty.img").chunks(EXTENT).enumerate() {
        let place = if number < 100 {
            160 + number
        } else {
            number - 100
        };
        let at = (1 << 20) + (64 << 10) + place * EXTENT;
        disk[at..at + extent.len()].copy_from_slice(extent);
    }
    let dirty = summary(&disk);
    assert_eq!(dirty.len(), 1);
    assert_eq!(dirty[0].unreadable, None);
    assert_eq!(dirty[0].notes.len(), 1, "{:?}", dirty[0].notes);
    assert!(
        dirty[0].notes[0].starts_with("root: Not cleanly unmounted"),
        "{:?}",
        dirty[0].notes
    );
    // Two volumes in a group on two partitions, and nothing to say.
    for volume in summary(&fixtures::vdisk("lvm-striped.img")) {
        assert!(volume.notes.is_empty(), "{:?}", volume.notes);
    }
}

#[test]
fn xfs_bare_volume_opens_whatever_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let bytes = fixtures::vdisk("xfs-dirty.img");
    for name in ["root.img", "root.raw", "volume.xfs"] {
        let path = dir.path().join(name);
        std::fs::write(&path, &bytes).unwrap();
        let container = Location::local(&path);
        assert!(
            vfs.recognises(&container, &CancelToken::default()).unwrap(),
            "{name}"
        );
        let root = at(&container, "");
        assert_eq!(
            vfs.info(&root).kind,
            FsKind::from_static("archive/disk"),
            "{name}"
        );
        assert_eq!(list(&vfs, &root).unwrap().len(), 11, "{name}");
    }
}

#[test]
fn xfs_neighbouring_formats_keep_theirs() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    // A TAR archive whose first member is called like the magic.
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "XFSB", &b"hi"[..]).unwrap();
    let path = dir.path().join("a.tar");
    std::fs::write(&path, tar.into_inner().unwrap()).unwrap();
    let container = Location::local(&path);
    assert_eq!(read_all(&vfs, &at(&container, "XFSB")).unwrap(), b"hi");
    // A text that starts like it, with the name of a disk image.
    let path = dir.path().join("text.img");
    std::fs::write(&path, "XFSB is the magic of XFS\n".repeat(400)).unwrap();
    assert!(
        !vfs.recognises(&Location::local(&path), &CancelToken::default())
            .unwrap()
    );
    // The other file systems of disk images.
    for (name, system) in [("btrfs-bare.img", "Btrfs"), ("exfat-bare.img", "exFAT")] {
        for volume in summary(&fixtures::vdisk(name)) {
            assert_eq!(volume.file_system, system, "{name}");
        }
    }
}

#[test]
fn xfs_damaged_volume_says_so_and_leaves_its_neighbour_alone() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let mut bytes = fixtures::vdisk("xfs-mbr.img");
    // The label of the second volume: the superblock's checksum.
    bytes[(17 << 20) + 108] ^= 0x20;
    let path = dir.path().join("damaged.img");
    std::fs::write(&path, bytes).unwrap();
    let container = Location::local(&path);
    let error = list(&vfs, &at(&container, SMALL[1].1))
        .unwrap_err()
        .to_string();
    assert!(error.contains("checksum of the XFS superblock"), "{error}");
    assert_eq!(list(&vfs, &at(&container, SMALL[0].1)).unwrap().len(), 11);
}
